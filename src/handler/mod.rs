#[cfg(feature = "llm-captions")]
mod caption;
mod delivery;
mod fit;
#[cfg(feature = "llm-captions")]
mod recent_chat;
#[cfg(feature = "llm-captions")]
mod reply;

#[cfg(feature = "llm-captions")]
use crate::handler::caption::{CaptionJob, InitialCaption, JobMedia, PendingCaption};
use crate::{
    handler::delivery::{
        Delivery, DeliveryFailure, compose_caption, send_media, should_include_source_text,
        too_large_notice,
    },
    stickers::Stickers,
};
use guenther_core::{
    comments::Comments,
    config::{Platform, PlatformConfig},
    telemetry::ErrorChain,
};
#[cfg(feature = "llm-captions")]
use guenther_core::{telegram_file::TelegramFiles, utils::text_or_caption};
#[cfg(feature = "llm-captions")]
use guenther_llm::Captioner;
use guenther_media::{
    cache::MediaCache,
    download::{DownloadError, platform::Downloader},
    link::{LinkExtractor, MediaLink, is_instagram_video_url},
    media_posts::MediaPosts,
    stats::{MediaStats, ReelOutcome},
};
use regex::Error as RegexError;
use std::{result::Result as StdResult, sync::Arc, time::Instant};
use teloxide::{
    ApiError, Bot, RequestError,
    prelude::*,
    types::{ChatId, FileId, InputFile, Message},
};
use thiserror::Error;
use tracing::{info, warn};

pub use crate::handler::fit::{MediaFitter, UploadLimits};
#[cfg(feature = "llm-captions")]
pub use crate::handler::{
    recent_chat::RecentChat,
    reply::{BotReply, ReplyResponder},
};

#[derive(Debug, Error)]
pub enum HandlerError {
    #[error(transparent)]
    Download(#[from] DownloadError),

    #[error("Telegram request failed: {0}")]
    Telegram(#[from] RequestError),
}

impl HandlerError {
    /// The error code of a download Cobalt rejected
    pub const fn cobalt_code(&self) -> Option<&str> {
        match self {
            Self::Download(err) => err.cobalt_code(),
            Self::Telegram(_) => None,
        }
    }
}

type Result<T> = StdResult<T, HandlerError>;

/// Matches supported URLs and dispatches them to the configured downloader.
#[derive(Debug, Clone)]
pub struct MediaHandlers {
    links: LinkExtractor,
    downloader: Downloader,
    fitter: MediaFitter,
    comments: Arc<Comments>,
    stats: MediaStats,
    /// Stickers that sometimes follow delivered media.
    stickers: Option<Stickers>,
    #[cfg(feature = "llm-captions")]
    captioner: Option<Captioner>,
    #[cfg(feature = "llm-captions")]
    telegram_files: TelegramFiles,
}

impl MediaHandlers {
    /// Build URL matchers for the enabled platforms.
    ///
    /// # Errors
    ///
    /// Returns an error if a platform URL pattern fails to compile.
    pub fn new(
        platforms: &PlatformConfig,
        downloader: Downloader,
        fitter: MediaFitter,
        comments: Arc<Comments>,
    ) -> StdResult<Self, RegexError> {
        Ok(Self {
            links: LinkExtractor::new(platforms)?,
            downloader,
            fitter,
            comments,
            stats: MediaStats::default(),
            stickers: None,
            #[cfg(feature = "llm-captions")]
            captioner: None,
            #[cfg(feature = "llm-captions")]
            telegram_files: TelegramFiles::default(),
        })
    }

    /// Follow delivered media with a random sticker from `stickers`, at
    /// their configured chance; `None` sends no stickers.
    #[must_use]
    pub fn with_stickers(self, stickers: Option<Stickers>) -> Self {
        Self { stickers, ..self }
    }

    /// Caption media with LLM-written lines, waiting a bounded time before
    /// falling back to a static caption that is replaced later. Cached media
    /// is fetched back from Telegram with `files`.
    #[cfg(feature = "llm-captions")]
    #[must_use]
    pub fn with_captioner(self, captioner: Captioner, files: TelegramFiles) -> Self {
        Self {
            captioner: Some(captioner),
            telegram_files: files,
            ..self
        }
    }

    /// The stickers that follow delivered media, if any.
    pub const fn stickers(&self) -> Option<&Stickers> {
        self.stickers.as_ref()
    }

    pub fn enabled_platforms(&self) -> impl Iterator<Item = Platform> + '_ {
        self.links.platforms()
    }

    pub const fn links(&self) -> &LinkExtractor {
        &self.links
    }

    pub const fn downloader(&self) -> &Downloader {
        &self.downloader
    }

    /// Media health counters since startup.
    pub const fn stats(&self) -> &MediaStats {
        &self.stats
    }

    /// The `OpenRouter` model, or `None` when LLM captions are not configured.
    #[cfg(feature = "llm-captions")]
    pub fn llm_model(&self) -> Option<&str> {
        self.captioner.as_ref().map(Captioner::model)
    }

    pub fn extract(&self, text: Option<&str>, caption: Option<&str>) -> Vec<MediaLink> {
        self.links.extract(text, caption)
    }

    /// Reply in the chat of `msg` with the media behind `link`, preferring
    /// cached Telegram file ids, and record the delivery in `posts`.
    ///
    /// Media over the upload limit is shrunk to fit; what still does not fit
    /// is replaced by a notice with the source link. Delivered media may be
    /// followed by a sticker.
    ///
    /// # Errors
    ///
    /// Returns an error if the download fails or Telegram rejects the downloaded media.
    pub async fn handle(
        &self,
        bot: &Bot,
        msg: &Message,
        link: &MediaLink,
        cache: &MediaCache,
        posts: &MediaPosts,
    ) -> Result<()> {
        let Some(cache_hit) = self.deliver(bot, msg, link, cache).await? else {
            return Ok(());
        };
        self.send_sticker_after_media(bot, msg.chat.id).await;
        if let Err(err) = posts.record_delivery(msg, link, cache_hit).await {
            warn!(error = %ErrorChain(&err), "Failed to record the media post");
        }
        Ok(())
    }

    /// Send a random sticker when the chance says so; failures are only
    /// logged, since the media already reached the chat.
    async fn send_sticker_after_media(&self, bot: &Bot, chat_id: ChatId) {
        let Some(sticker) = self.stickers.as_ref().and_then(Stickers::after_media) else {
            return;
        };
        if let Err(err) = bot.send_sticker(chat_id, InputFile::file_id(sticker)).await {
            warn!(error = %ErrorChain(&err), "Failed to send the sticker after media");
        }
    }

    /// Send the media behind `link`, returning whether it came from the cache,
    /// or `None` when all of it was too large to send.
    async fn deliver(
        &self,
        bot: &Bot,
        msg: &Message,
        link: &MediaLink,
        cache: &MediaCache,
    ) -> Result<Option<bool>> {
        let started_at = Instant::now();
        info!("Handling media URL");
        if let Some(Delivery { sent, failure }) = self.send_cached(bot, msg, link, cache).await {
            let Some(DeliveryFailure { unsent, error }) = failure else {
                info!(
                    media_count = sent.cached.len(),
                    cache_hit = true,
                    elapsed = ?started_at.elapsed(),
                    "Handled media URL"
                );
                return Ok(Some(true));
            };
            warn!(
                error = %ErrorChain(&error),
                unsent,
                "Cached media send failed; invalidating entry"
            );
            if let Err(err) = cache.invalidate(&link.cache_key).await {
                warn!(error = %ErrorChain(&err), "Failed to invalidate the cache entry");
            }
            // A download would repeat the albums that already reached the chat
            if !sent.captioned.is_empty() {
                return Err(error);
            }
        }
        let delivered = self
            .send_downloaded(bot, msg, link, cache, started_at)
            .await?;
        Ok(delivered.then_some(false))
    }

    /// Download the media behind `link`, fit it to the upload limits, and
    /// send what fits, returning whether any media was sent.
    async fn send_downloaded(
        &self,
        bot: &Bot,
        msg: &Message,
        link: &MediaLink,
        cache: &MediaCache,
        started_at: Instant,
    ) -> Result<bool> {
        let download = Arc::new(
            self.downloader
                .download(link.platform, &link.original_url)
                .await?,
        );
        let downloaded = download.supported_media().await?;
        info!(
            media_count = downloaded.len(),
            has_source_text = download.source_text.is_some(),
            elapsed = ?started_at.elapsed(),
            "Downloaded media"
        );
        if link.platform == Platform::Instagram && is_instagram_video_url(&link.original_url) {
            self.stats.record_instagram_reel(ReelOutcome::from_kinds(
                downloaded.iter().map(|(_, kind)| *kind),
            ));
        }
        let downloaded_count = downloaded.len();
        let fitted = self.fitter.fit(downloaded, download.tempdir.path()).await;
        if fitted.items.is_empty() {
            info!(
                media_count = downloaded_count,
                "All media is over the upload limit"
            );
            send_too_large(bot, msg, link, downloaded_count, downloaded_count).await?;
            return Ok(false);
        }
        let media_items = fitted.items;
        let source_text = download.source_text.as_deref();
        let media_count = media_items.len();
        let include_source_text =
            should_include_source_text(link.platform, &media_items, source_text);

        #[cfg(feature = "llm-captions")]
        let (base_caption, late_caption) = self
            .initial_caption(
                bot,
                msg,
                link.platform,
                JobMedia::Downloaded {
                    download: Arc::clone(&download),
                    items: media_items.clone(),
                },
            )
            .await;
        #[cfg(not(feature = "llm-captions"))]
        let base_caption = self.comments.build_caption();

        let caption = if include_source_text {
            compose_caption(&base_caption, source_text)
        } else {
            base_caption
        };
        let inputs = media_items
            .iter()
            .map(|(path, kind)| (InputFile::file(path), *kind))
            .collect::<Vec<_>>();
        let Delivery { sent, failure } = send_media(bot, msg.chat.id, inputs, &caption).await;
        let anything_sent = !sent.captioned.is_empty();

        #[cfg(feature = "llm-captions")]
        if let Some(late_caption) = late_caption
            && anything_sent
        {
            late_caption.apply_later(
                bot.clone(),
                msg.chat.id,
                sent.captioned,
                source_text
                    .filter(|_| include_source_text)
                    .map(str::to_owned),
            );
        }

        let too_large = fitted
            .dropped
            .saturating_add(rejected_as_too_large(failure)?);
        // A partial delivery is not cached, so repeat links send the notice again.
        if too_large == 0 {
            if let Err(err) = cache.put(&link.cache_key, &sent.cached).await {
                warn!(error = %ErrorChain(&err), "Failed to persist media file_ids");
            }
        } else {
            let notice = send_too_large(bot, msg, link, too_large, downloaded_count).await;
            if !anything_sent {
                notice?;
                return Ok(false);
            }
            if let Err(err) = notice {
                warn!(error = %ErrorChain(&err), "Failed to send the too-large notice");
            }
        }

        info!(
            media_count,
            too_large,
            cache_hit = false,
            elapsed = ?started_at.elapsed(),
            "Handled media URL"
        );
        Ok(true)
    }

    /// Send media from cached Telegram `file_id`s for a link's cache key, or
    /// return `None` when the key has no cache entry or the lookup fails.
    async fn send_cached(
        &self,
        bot: &Bot,
        msg: &Message,
        link: &MediaLink,
        cache: &MediaCache,
    ) -> Option<Delivery> {
        let cached = match cache.get(&link.cache_key).await {
            Ok(cached) => cached,
            Err(err) => {
                warn!(error = %ErrorChain(&err), "Media cache lookup failed");
                return None;
            }
        }?;

        #[cfg(feature = "llm-captions")]
        let (caption, late_caption) = self
            .initial_caption(bot, msg, link.platform, JobMedia::Cached(cached.clone()))
            .await;
        #[cfg(not(feature = "llm-captions"))]
        let caption = self.comments.build_caption();
        let inputs = cached
            .into_iter()
            .map(|item| (InputFile::file_id(FileId(item.file_id)), item.kind))
            .collect::<Vec<_>>();
        let delivery = send_media(bot, msg.chat.id, inputs, &caption).await;

        #[cfg(feature = "llm-captions")]
        if let Some(late_caption) = late_caption
            && !delivery.sent.captioned.is_empty()
        {
            let captioned = delivery.sent.captioned.clone();
            late_caption.apply_later(bot.clone(), msg.chat.id, captioned, None);
        }
        Some(delivery)
    }

    /// Start an LLM caption for `media` and wait the configured time, falling
    /// back to a static comment (and returning a late handle when still running).
    #[cfg(feature = "llm-captions")]
    async fn initial_caption(
        &self,
        bot: &Bot,
        msg: &Message,
        platform: Platform,
        media: JobMedia,
    ) -> (String, Option<PendingCaption>) {
        let Some(captioner) = &self.captioner else {
            return (self.comments.build_caption(), None);
        };
        let initial = CaptionJob {
            captioner: captioner.clone(),
            bot: bot.clone(),
            files: self.telegram_files.clone(),
            chat_id: msg.chat.id,
            platform,
            sender_id: msg.from.as_ref().map(|user| user.id),
            sender_name: msg.from.as_ref().map(|user| user.first_name.clone()),
            message_text: text_or_caption(msg).map(str::to_owned),
            media,
        }
        .start()
        .wait(captioner.initial_wait())
        .await;
        match initial {
            InitialCaption::Ready(line) => (line, None),
            InitialCaption::Late(pending) => (self.comments.build_caption(), Some(pending)),
            InitialCaption::Unavailable => (self.comments.build_caption(), None),
        }
    }
}

/// Number of items Telegram rejected as too large, or the error that stopped
/// the delivery otherwise.
fn rejected_as_too_large(failure: Option<DeliveryFailure>) -> Result<usize> {
    match failure {
        None => Ok(0),
        Some(DeliveryFailure {
            unsent,
            error: HandlerError::Telegram(RequestError::Api(ApiError::RequestEntityTooLarge)),
        }) => {
            warn!(
                unsent,
                "Telegram rejected media under the expected upload limit"
            );
            Ok(unsent)
        }
        Some(DeliveryFailure { error, .. }) => Err(error),
    }
}

/// Tell the chat that `dropped` of `total` items are too large, keeping the
/// source link.
async fn send_too_large(
    bot: &Bot,
    msg: &Message,
    link: &MediaLink,
    dropped: usize,
    total: usize,
) -> Result<()> {
    bot.send_message(
        msg.chat.id,
        too_large_notice(&link.original_url, dropped, total),
    )
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Json, Router, http::Uri};
    use claims::{assert_matches, assert_none, assert_ok};
    use guenther_core::{
        config::{CobaltConfig, FfmpegConfig},
        db,
        ffmpeg::Ffmpeg,
        utils::MediaKind,
    };
    use guenther_media::cache::CachedMedia;
    use serde_json::{Value, json};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::net::TcpListener;

    fn message_json(message_id: usize) -> Value {
        json!({
            "message_id": message_id,
            "date": 1_700_000_000,
            "chat": { "id": -100, "type": "supergroup", "title": "Pit wall" },
            "text": "sent",
        })
    }

    /// A bot whose Bot API accepts `accepted` albums and rejects later ones,
    /// and the number of albums it was asked to send
    async fn bot_accepting(accepted: usize) -> (Bot, Arc<AtomicUsize>) {
        let listener = assert_ok!(TcpListener::bind("127.0.0.1:0").await);
        let addr = assert_ok!(listener.local_addr());
        let albums = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&albums);
        let app = Router::new().fallback(move |uri: Uri| {
            let sends_album = uri.path().to_ascii_lowercase().ends_with("sendmediagroup");
            let album = if sends_album {
                counter.fetch_add(1, Ordering::SeqCst)
            } else {
                0
            };
            async move {
                Json(if album < accepted {
                    json!({ "ok": true, "result": [message_json(album.saturating_add(9))] })
                } else {
                    json!({ "ok": false, "error_code": 400, "description": "Bad Request: broken" })
                })
            }
        });
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let api_url = assert_ok!(format!("http://{addr}").parse());
        (Bot::new("1:token").set_api_url(api_url), albums)
    }

    #[tokio::test]
    async fn a_partly_sent_cached_gallery_is_not_downloaded_again() {
        let (bot, albums) = bot_accepting(1).await;
        let handlers = assert_ok!(MediaHandlers::new(
            &PlatformConfig::default(),
            assert_ok!(Downloader::new(CobaltConfig {
                api_url: "http://127.0.0.1:1/".to_owned(),
                api_key: None,
            })),
            MediaFitter::new(Ffmpeg::new(&FfmpegConfig::default()), UploadLimits::CLOUD),
            Arc::new(Comments::default()),
        ));
        let cache = MediaCache::new(assert_ok!(db::connect("sqlite::memory:").await));
        let link = MediaLink {
            platform: Platform::Instagram,
            original_url: "https://www.instagram.com/p/abc/".to_owned(),
            cache_key: "instagram:abc".to_owned(),
            source_position: 0,
        };
        let items = (0..12)
            .map(|index| CachedMedia {
                kind: MediaKind::Image,
                file_id: format!("photo-{index}"),
            })
            .collect::<Vec<_>>();
        assert_ok!(cache.put(&link.cache_key, &items).await);
        let msg: Message = assert_ok!(serde_json::from_value(message_json(1)));

        let result = handlers.deliver(&bot, &msg, &link, &cache).await;

        assert_matches!(result, Err(HandlerError::Telegram(_)));
        assert_eq!(albums.load(Ordering::SeqCst), 2);
        assert_none!(assert_ok!(cache.get(&link.cache_key).await));
    }
}
