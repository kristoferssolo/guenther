//! Stickers and GIFs fetched through the bot for the Mini App, so the client
//! never sees the bot token or a Bot API file URL, and for the stills on the
//! Wrapped album. Imported files without a Telegram file id come from the
//! files the import stored.

use axum::body::Bytes;
use guenther_chat_messages::StoredMedia;
use guenther_core::{
    ffmpeg::{Ffmpeg, FfmpegError},
    telegram_file::{TelegramFileError, TelegramFiles},
};
use guenther_wrapped::TopFile;
use std::{
    collections::{HashMap, VecDeque},
    ffi::OsStr,
    io,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};
use teloxide::{Bot, RequestError, prelude::Requester, types::FileId};
use thiserror::Error;
use tokio::{fs, sync::Mutex as AsyncMutex, time::timeout};

/// Larger files are not fetched. Stickers are at most 512 KB; GIFs are
/// usually a few MB.
const MAX_FILE_BYTES: u32 = 8 * 1024 * 1024;
/// Fetched bytes kept in memory; the oldest files are dropped first
const CACHE_BYTES: usize = 64 * 1024 * 1024;
/// A 24-second GIF converts in about half a second on a desktop; one this
/// slow is stuck.
const CONVERT_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Debug, Error)]
pub enum MediaError {
    #[error("Failed to get the file: {0}")]
    GetFile(#[from] RequestError),

    #[error(transparent)]
    Fetch(#[from] TelegramFileError),

    #[error("Failed to read the stored file: {0}")]
    Stored(#[source] io::Error),

    #[error("Failed to convert the file: {0}")]
    Convert(#[from] FfmpegError),

    #[error("Failed to pass the file to ffmpeg: {0}")]
    ConvertFile(#[source] io::Error),

    #[error("Converting the file took longer than {CONVERT_TIMEOUT:?}")]
    ConvertTimeout,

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
    /// Static stickers in Telegram Desktop exports
    Png,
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
            "image/png" => Some(Self::Png),
            "video/webm" => Some(Self::Webm),
            "video/mp4" => Some(Self::Mp4),
            _ => None,
        }
    }

    pub const fn mime_type(self) -> &'static str {
        match self {
            Self::Webp => "image/webp",
            Self::Png => "image/png",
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

/// The video formats a client plays
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Videos {
    /// MP4 and `WebM`
    Any,
    /// `WebM` only, as in `WebKitGTK` webviews without an H.264 decoder, such as
    /// Telegram Desktop on Linux. MP4 GIFs are converted to VP9 `WebM`.
    WebmOnly,
}

/// Fetches stickers and GIFs by `file_id`, or from `stored` without one, and
/// caches them by [`TopFile::id`], including files that cannot be shown.
///
/// GIFs converted to `WebM` and first-frame stills are cached separately.
#[derive(Debug, Clone)]
pub struct MediaFiles {
    bot: Bot,
    files: TelegramFiles,
    stored: StoredMedia,
    ffmpeg: Ffmpeg,
    cache: Arc<Mutex<Cache>>,
    /// Held while converting, so one ffmpeg runs at a time and concurrent
    /// requests for a file convert it once
    converting: Arc<AsyncMutex<()>>,
}

impl MediaFiles {
    pub fn new(bot: Bot, files: TelegramFiles, stored: StoredMedia, ffmpeg: Ffmpeg) -> Self {
        Self {
            bot,
            files,
            stored,
            ffmpeg,
            cache: Arc::default(),
            converting: Arc::default(),
        }
    }

    /// The contents of `file` in a format a client that plays `videos` can
    /// show.
    ///
    /// # Errors
    ///
    /// Returns an error when the file cannot be fetched, converted or shown.
    pub async fn get(&self, file: &TopFile, videos: Videos) -> Result<Media, MediaError> {
        let media = self.cached(&file.id, || self.fetch(file)).await?;
        if videos == Videos::Any || media.media_type != MediaType::Mp4 {
            return Ok(media);
        }
        let key = format!("{}.webm", file.id);
        let _converting = self.converting.lock().await;
        self.cached(&key, || self.to_webm(&media)).await
    }

    /// The first frame of `file` as a PNG, for drawing on the Wrapped album.
    ///
    /// # Errors
    ///
    /// Returns an error when the file cannot be fetched or converted, or is
    /// not shown, such as an animated (TGS) sticker.
    pub async fn still(&self, file: &TopFile) -> Result<Media, MediaError> {
        let media = self.cached(&file.id, || self.fetch(file)).await?;
        if media.media_type == MediaType::Png {
            return Ok(media);
        }
        let key = format!("{}.png", file.id);
        let _converting = self.converting.lock().await;
        self.cached(&key, || self.to_png(&media)).await
    }

    /// The file cached under `key`, or the result of `load`, cached when it
    /// succeeds
    async fn cached<F>(&self, key: &str, load: impl FnOnce() -> F) -> Result<Media, MediaError>
    where
        F: Future<Output = Result<CachedFile, MediaError>>,
    {
        let cached = self.lock().get(key);
        let file = if let Some(file) = cached {
            file
        } else {
            let file = load().await?;
            self.lock().insert(key, file.clone());
            file
        };
        match file {
            CachedFile::Shown(media) => Ok(media),
            CachedFile::Unsupported => Err(MediaError::Unsupported),
        }
    }

    /// `mp4` as silent VP9 `WebM`. Realtime encoding is fast and good enough
    /// for a GIF shown once.
    async fn to_webm(&self, mp4: &Media) -> Result<CachedFile, MediaError> {
        let output = [
            "-an",
            "-c:v",
            "libvpx-vp9",
            "-pix_fmt",
            "yuv420p",
            "-b:v",
            "0",
            "-crf",
            "34",
            "-deadline",
            "realtime",
            "-cpu-used",
            "8",
            "-row-mt",
            "1",
        ];
        let bytes = self.convert(mp4, &[], &output, "out.webm").await?;
        Ok(CachedFile::Shown(Media {
            media_type: MediaType::Webm,
            bytes,
        }))
    }

    /// The first frame of `media` as a PNG.
    async fn to_png(&self, media: &Media) -> Result<CachedFile, MediaError> {
        // ffmpeg's built-in VP9 decoder drops the alpha channel of video
        // stickers; libvpx keeps it.
        let input: &[&str] = if media.media_type == MediaType::Webm {
            &["-c:v", "libvpx-vp9"]
        } else {
            &[]
        };
        let bytes = self
            .convert(media, input, &["-frames:v", "1"], "out.png")
            .await?;
        Ok(CachedFile::Shown(Media {
            media_type: MediaType::Png,
            bytes,
        }))
    }

    /// `media` run through ffmpeg with `input` options before the input file
    /// and `output` options after it, written to a file named `output_name`.
    async fn convert(
        &self,
        media: &Media,
        input: &[&str],
        output: &[&str],
        output_name: &str,
    ) -> Result<Bytes, MediaError> {
        let dir = tempfile::tempdir().map_err(MediaError::ConvertFile)?;
        let input_path = dir.path().join("input");
        let output_path = dir.path().join(output_name);
        fs::write(&input_path, &media.bytes)
            .await
            .map_err(MediaError::ConvertFile)?;
        let args = input
            .iter()
            .map(OsStr::new)
            .chain([OsStr::new("-i"), input_path.as_os_str()])
            .chain(output.iter().map(OsStr::new))
            .chain([output_path.as_os_str()]);
        timeout(CONVERT_TIMEOUT, self.ffmpeg.run(args))
            .await
            .map_err(|_| MediaError::ConvertTimeout)??;
        let bytes = fs::read(&output_path)
            .await
            .map_err(MediaError::ConvertFile)?;
        Ok(bytes.into())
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
    use axum::{
        Json, Router,
        extract::State,
        routing::{get, post},
    };
    use claims::{assert_matches, assert_none, assert_ok, assert_some};
    use guenther_chat_messages::content_hash;
    use guenther_core::config::FfmpegConfig;
    use serde_json::{Value, json};
    use std::{
        path::Path,
        sync::atomic::{AtomicUsize, Ordering},
    };
    use tokio::net::TcpListener;

    /// A minimal WebP header followed by padding
    const WEBP: &[u8] = b"RIFF\x24\0\0\0WEBPVP8 \x18\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0";
    /// A PNG signature and the start of its header chunk
    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR";
    /// Animated stickers are gzipped Lottie JSON
    const TGS: &[u8] = b"\x1f\x8b\x08\0\0\0\0\0\0\x03";
    /// Half a second of H.264 video, as Telegram stores GIFs
    const H264_GIF: &[u8] = include_bytes!("../../../tests/fixtures/h264-gif.mp4");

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

    /// Media for `bot` with files stored in `dir`, converted with `ffmpeg`
    fn media_files_with(bot: Bot, dir: &Path, ffmpeg: &Path) -> MediaFiles {
        let config = FfmpegConfig {
            ffmpeg: ffmpeg.to_owned(),
            ..FfmpegConfig::default()
        };
        MediaFiles::new(
            bot,
            TelegramFiles::default(),
            StoredMedia::new(dir),
            Ffmpeg::new(&config),
        )
    }

    /// Media for `bot` with files stored in `dir`
    fn media_files(bot: Bot, dir: &Path) -> MediaFiles {
        media_files_with(bot, dir, &FfmpegConfig::default().ffmpeg)
    }

    /// `bytes` stored in `dir`, and the top file that refers to them
    async fn stored_file(dir: &Path, bytes: &[u8]) -> TopFile {
        let hash = content_hash(bytes);
        assert!(assert_ok!(StoredMedia::new(dir).store(&hash, bytes).await));
        top_file(&hash, None, true)
    }

    #[tokio::test]
    async fn fetches_a_sticker_once() {
        let (bot, calls) = fake_bot_api(WEBP).await;
        let dir = assert_ok!(tempfile::tempdir());
        let media = media_files(bot, dir.path());
        let sticker = top_file("unique", Some("file"), false);

        for _ in 0..2 {
            let fetched = assert_ok!(media.get(&sticker, Videos::Any).await);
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
            assert_matches!(
                media.get(&sticker, Videos::Any).await,
                Err(MediaError::Unsupported)
            );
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

        let fetched = assert_ok!(media.get(&top_file(&hash, None, true), Videos::Any).await);
        assert_eq!(fetched.media_type, MediaType::Webp);
        assert_eq!(fetched.bytes, WEBP);
        let missing = content_hash(b"not stored");
        assert_matches!(
            media
                .get(&top_file(&missing, None, true), Videos::Any)
                .await,
            Err(MediaError::Unsupported)
        );
        assert_matches!(
            media
                .get(&top_file("unique", None, false), Videos::Any)
                .await,
            Err(MediaError::Unsupported)
        );
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn exported_png_stickers_are_shown() {
        let (bot, _) = fake_bot_api(TGS).await;
        let dir = assert_ok!(tempfile::tempdir());
        let sticker = stored_file(dir.path(), PNG).await;
        let media = media_files(bot, dir.path());

        let fetched = assert_ok!(media.get(&sticker, Videos::Any).await);
        assert_eq!(fetched.media_type, MediaType::Png);
        assert_eq!(fetched.bytes, PNG);
    }

    #[tokio::test]
    async fn gifs_stay_mp4_for_clients_that_play_it() {
        let (bot, _) = fake_bot_api(TGS).await;
        let dir = assert_ok!(tempfile::tempdir());
        let gif = stored_file(dir.path(), H264_GIF).await;
        // Without ffmpeg, any conversion would fail
        let media = media_files_with(bot, dir.path(), Path::new("/nonexistent/ffmpeg"));

        let fetched = assert_ok!(media.get(&gif, Videos::Any).await);
        assert_eq!(fetched.media_type, MediaType::Mp4);
        assert_eq!(fetched.bytes, H264_GIF);
        assert_matches!(
            media.get(&gif, Videos::WebmOnly).await,
            Err(MediaError::Convert(_))
        );
    }

    /// Needs ffmpeg with libvpx on `PATH`
    #[tokio::test]
    #[ignore = "requires ffmpeg"]
    async fn gifs_are_converted_to_webm_for_clients_without_h264() {
        let (bot, _) = fake_bot_api(TGS).await;
        let dir = assert_ok!(tempfile::tempdir());
        let gif = stored_file(dir.path(), H264_GIF).await;
        let media = media_files(bot, dir.path());

        let webm = assert_ok!(media.get(&gif, Videos::WebmOnly).await);
        assert_eq!(webm.media_type, MediaType::Webm);
        assert_eq!(MediaType::sniff(&webm.bytes), Some(MediaType::Webm));
        let mp4 = assert_ok!(media.get(&gif, Videos::Any).await);
        assert_eq!(mp4.bytes, H264_GIF);
    }

    #[tokio::test]
    async fn png_stickers_are_their_own_still() {
        let (bot, _) = fake_bot_api(TGS).await;
        let dir = assert_ok!(tempfile::tempdir());
        let sticker = stored_file(dir.path(), PNG).await;
        // Without ffmpeg, any conversion would fail
        let media = media_files_with(bot, dir.path(), Path::new("/nonexistent/ffmpeg"));

        let still = assert_ok!(media.still(&sticker).await);
        assert_eq!(still.media_type, MediaType::Png);
        assert_eq!(still.bytes, PNG);
    }

    /// Needs ffmpeg on `PATH`
    #[tokio::test]
    #[ignore = "requires ffmpeg"]
    async fn gif_stills_are_their_first_frame_as_png() {
        let (bot, _) = fake_bot_api(TGS).await;
        let dir = assert_ok!(tempfile::tempdir());
        let gif = stored_file(dir.path(), H264_GIF).await;
        let media = media_files(bot, dir.path());

        let still = assert_ok!(media.still(&gif).await);
        assert_eq!(still.media_type, MediaType::Png);
        let frame = assert_ok!(image::load_from_memory_with_format(
            &still.bytes,
            image::ImageFormat::Png
        ))
        .into_rgba8();
        assert_eq!(frame.dimensions(), (64, 48));
        // This pixel is about (68, 54, 69) in the first frame and about
        // (40, 25, 25) in the four after it.
        let [red, green, blue, _] = frame.get_pixel(58, 34).0;
        for (channel, expected) in [(red, 68), (green, 54), (blue, 69)] {
            assert!(
                channel.abs_diff(expected) <= 8,
                "{:?}",
                frame.get_pixel(58, 34)
            );
        }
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
