//! Stickers and GIFs fetched through the bot for the Mini App, so the client
//! never sees the bot token or a Bot API file URL. Imported files without a
//! Telegram file id come from the files the import stored.

use crate::{
    chat_messages::StoredMedia,
    telegram_file::{TelegramFileError, TelegramFiles},
    wrapped::TopFile,
};
use axum::body::Bytes;
use std::{
    collections::{HashMap, VecDeque},
    io,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};
use teloxide::{Bot, RequestError, prelude::Requester, types::FileId};
use thiserror::Error;

/// Larger files are not fetched. Stickers are at most 512 KB; GIFs are
/// usually a few MB.
const MAX_FILE_BYTES: u32 = 8 * 1024 * 1024;
/// Fetched bytes kept in memory; the oldest files are dropped first
const CACHE_BYTES: usize = 64 * 1024 * 1024;

#[derive(Debug, Error)]
pub enum MediaError {
    #[error("Failed to get the file: {0}")]
    GetFile(#[from] RequestError),

    #[error(transparent)]
    Fetch(#[from] TelegramFileError),

    #[error("Failed to read the stored file: {0}")]
    Stored(#[source] io::Error),

    /// Too large, or a format the page cannot show, such as an animated
    /// (TGS) sticker.
    #[error("The file cannot be shown in the Mini App")]
    Unsupported,
}

/// Formats the page can show as they are
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaType {
    /// Static stickers
    Webp,
    /// Video stickers
    Webm,
    /// GIFs, which Telegram converts to silent MP4
    Mp4,
}

impl MediaType {
    /// The type of `bytes` by their content, not their file name
    fn sniff(bytes: &[u8]) -> Option<Self> {
        match infer::get(bytes)?.mime_type() {
            "image/webp" => Some(Self::Webp),
            "video/webm" => Some(Self::Webm),
            "video/mp4" => Some(Self::Mp4),
            _ => None,
        }
    }

    pub const fn mime_type(self) -> &'static str {
        match self {
            Self::Webp => "image/webp",
            Self::Webm => "video/webm",
            Self::Mp4 => "video/mp4",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Media {
    pub media_type: MediaType,
    pub bytes: Bytes,
}

/// Fetches stickers and GIFs by `file_id`, or from `stored` without one, and
/// caches them by [`TopFile::id`], including files that cannot be shown.
#[derive(Debug, Clone)]
pub struct MediaFiles {
    bot: Bot,
    files: TelegramFiles,
    stored: StoredMedia,
    cache: Arc<Mutex<Cache>>,
}

impl MediaFiles {
    pub fn new(bot: Bot, files: TelegramFiles, stored: StoredMedia) -> Self {
        Self {
            bot,
            files,
            stored,
            cache: Arc::default(),
        }
    }

    /// The contents of `file`.
    ///
    /// # Errors
    ///
    /// Returns an error when the file cannot be fetched or shown.
    pub async fn get(&self, file: &TopFile) -> Result<Media, MediaError> {
        let cached = self.lock().get(&file.id);
        let fetched = if let Some(fetched) = cached {
            fetched
        } else {
            let fetched = self.fetch(file).await?;
            self.lock().insert(&file.id, fetched.clone());
            fetched
        };
        match fetched {
            CachedFile::Shown(media) => Ok(media),
            CachedFile::Unsupported => Err(MediaError::Unsupported),
        }
    }

    async fn fetch(&self, file: &TopFile) -> Result<CachedFile, MediaError> {
        let bytes = if let Some(file_id) = &file.file_id {
            let telegram_file = self.bot.get_file(FileId(file_id.clone())).await?;
            if telegram_file.size > MAX_FILE_BYTES {
                return Ok(CachedFile::Unsupported);
            }
            self.files.read(&self.bot, &telegram_file.path).await?
        } else if file.stored
            && let Some(bytes) = self
                .stored
                .read(&file.id)
                .await
                .map_err(MediaError::Stored)?
        {
            bytes
        } else {
            return Ok(CachedFile::Unsupported);
        };
        Ok(
            MediaType::sniff(&bytes).map_or(CachedFile::Unsupported, |media_type| {
                CachedFile::Shown(Media {
                    media_type,
                    bytes: bytes.into(),
                })
            }),
        )
    }

    /// Forget every cached file, including ones that could not be shown, so
    /// each is fetched again on its next request; how many were cached.
    pub fn clear(&self) -> usize {
        let mut cache = self.lock();
        let cleared = cache.files.len();
        *cache = Cache::default();
        cleared
    }

    fn lock(&self) -> MutexGuard<'_, Cache> {
        self.cache.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[derive(Debug, Clone)]
enum CachedFile {
    Shown(Media),
    /// Too large or in another format; remembered so it is not fetched again
    Unsupported,
}

impl CachedFile {
    const fn len(&self) -> usize {
        match self {
            Self::Shown(media) => media.bytes.len(),
            Self::Unsupported => 0,
        }
    }
}

/// Files by [`TopFile::id`], at most `CACHE_BYTES` in total
#[derive(Debug, Default)]
struct Cache {
    files: HashMap<String, CachedFile>,
    /// Oldest first
    order: VecDeque<String>,
    bytes: usize,
}

impl Cache {
    fn get(&self, id: &str) -> Option<CachedFile> {
        self.files.get(id).cloned()
    }

    fn insert(&mut self, id: &str, file: CachedFile) {
        if self.files.contains_key(id) {
            return;
        }
        self.bytes = self.bytes.saturating_add(file.len());
        self.files.insert(id.to_owned(), file);
        self.order.push_back(id.to_owned());
        while self.bytes > CACHE_BYTES
            && let Some(oldest) = self.order.pop_front()
        {
            let dropped = self.files.remove(&oldest).map_or(0, |file| file.len());
            self.bytes = self.bytes.saturating_sub(dropped);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat_messages::content_hash;
    use axum::{
        Json, Router,
        extract::State,
        routing::{get, post},
    };
    use claims::{assert_matches, assert_none, assert_ok, assert_some};
    use serde_json::{Value, json};
    use std::{
        path::Path,
        sync::atomic::{AtomicUsize, Ordering},
    };
    use tokio::net::TcpListener;

    /// A minimal WebP header followed by padding
    const WEBP: &[u8] = b"RIFF\x24\0\0\0WEBPVP8 \x18\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0";
    /// Animated stickers are gzipped Lottie JSON
    const TGS: &[u8] = b"\x1f\x8b\x08\0\0\0\0\0\0\x03";

    /// A Bot API that serves `body` for every file and counts `getFile` calls
    async fn fake_bot_api(body: &'static [u8]) -> (Bot, Arc<AtomicUsize>) {
        let calls = Arc::new(AtomicUsize::new(0));
        let get_file = move |State(calls): State<Arc<AtomicUsize>>, Json(request): Json<Value>| async move {
            calls.fetch_add(1, Ordering::SeqCst);
            Json(json!({
                "ok": true,
                "result": {
                    "file_id": request.get("file_id"),
                    "file_unique_id": "unique",
                    "file_size": body.len(),
                    "file_path": "stickers/file.webp",
                },
            }))
        };
        let router = Router::new()
            .route("/bot{token}/GetFile", post(get_file))
            .route(
                // teloxide sends the file path as one segment
                "/file/bot{token}/{file_path}",
                get(move || async move { body }),
            )
            .with_state(Arc::clone(&calls));
        let listener = assert_ok!(TcpListener::bind("127.0.0.1:0").await);
        let addr = assert_ok!(listener.local_addr());
        tokio::spawn(async move { axum::serve(listener, router).await });
        let url = assert_ok!(reqwest::Url::parse(&format!("http://{addr}/")));
        (Bot::new("1:token").set_api_url(url), calls)
    }

    fn top_file(id: &str, file_id: Option<&str>, stored: bool) -> TopFile {
        TopFile {
            id: id.to_owned(),
            file_id: file_id.map(str::to_owned),
            stored,
            sticker_emoji: None,
            sticker_set_name: None,
            uses: 3,
        }
    }

    /// Media for `bot` with files stored in `dir`
    fn media_files(bot: Bot, dir: &Path) -> MediaFiles {
        MediaFiles::new(bot, TelegramFiles::default(), StoredMedia::new(dir))
    }

    #[tokio::test]
    async fn fetches_a_sticker_once() {
        let (bot, calls) = fake_bot_api(WEBP).await;
        let dir = assert_ok!(tempfile::tempdir());
        let media = media_files(bot, dir.path());
        let sticker = top_file("unique", Some("file"), false);

        for _ in 0..2 {
            let fetched = assert_ok!(media.get(&sticker).await);
            assert_eq!(fetched.media_type, MediaType::Webp);
            assert_eq!(fetched.bytes, WEBP);
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn animated_stickers_are_unsupported_and_not_refetched() {
        let (bot, calls) = fake_bot_api(TGS).await;
        let dir = assert_ok!(tempfile::tempdir());
        let media = media_files(bot, dir.path());
        let sticker = top_file("unique", Some("file"), false);

        for _ in 0..2 {
            assert_matches!(media.get(&sticker).await, Err(MediaError::Unsupported));
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn imported_files_come_from_the_stored_copy() {
        let (bot, calls) = fake_bot_api(TGS).await;
        let dir = assert_ok!(tempfile::tempdir());
        let stored = StoredMedia::new(dir.path());
        let hash = content_hash(WEBP);
        assert!(assert_ok!(stored.store(&hash, WEBP).await));
        let media = media_files(bot, dir.path());

        let fetched = assert_ok!(media.get(&top_file(&hash, None, true)).await);
        assert_eq!(fetched.media_type, MediaType::Webp);
        assert_eq!(fetched.bytes, WEBP);
        let missing = content_hash(b"not stored");
        assert_matches!(
            media.get(&top_file(&missing, None, true)).await,
            Err(MediaError::Unsupported)
        );
        assert_matches!(
            media.get(&top_file("unique", None, false)).await,
            Err(MediaError::Unsupported)
        );
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn the_cache_drops_the_oldest_files_beyond_its_budget() {
        let file = |len| {
            CachedFile::Shown(Media {
                media_type: MediaType::Mp4,
                bytes: vec![0; len].into(),
            })
        };
        let mut cache = Cache::default();
        cache.insert("old", file(CACHE_BYTES / 2));
        cache.insert("new", file(CACHE_BYTES / 2));
        cache.insert("newest", file(1));

        assert_none!(cache.get("old"));
        assert_some!(cache.get("new"));
        assert_some!(cache.get("newest"));
        assert_eq!(cache.bytes, CACHE_BYTES / 2 + 1);
    }
}
