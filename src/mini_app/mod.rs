//! The Wrapped Telegram Mini App: a static app under `/wrapped` and its API
//! under `/api`.

mod api;
mod init_data;
mod media;
mod music;
mod share;
#[cfg(feature = "llm-captions")]
mod verdict;

pub use crate::mini_app::media::MediaFiles;
#[cfg(feature = "llm-captions")]
pub use crate::mini_app::verdict::Verdicts;

use crate::{
    chat_messages::StoredMedia,
    f1::F1,
    ffmpeg::Ffmpeg,
    mini_app::{init_data::InitDataVerifier, music::MusicPreviews, share::CoverSigner},
    telegram_file::TelegramFiles,
    wrapped::Wrapped,
};
use axum::{
    Router,
    http::header::{CACHE_CONTROL, CONTENT_TYPE},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use std::{future, io, sync::Arc};
use teloxide::Bot;
use tokio::net::TcpListener;

const HTML: &str = "text/html; charset=utf-8";
const CSS: &str = "text/css; charset=utf-8";
const JAVASCRIPT: &str = "text/javascript; charset=utf-8";
const SVG: &str = "image/svg+xml";
const MP3: &str = "audio/mpeg";

/// Files of the static app, embedded in the binary.
const ASSETS: &[Asset] = &[
    Asset {
        path: "/wrapped",
        content_type: HTML,
        body: include_bytes!("app/index.html"),
    },
    Asset {
        path: "/wrapped/wrapped.css",
        content_type: CSS,
        body: include_bytes!("app/wrapped.css"),
    },
    Asset {
        path: "/wrapped/wrapped.js",
        content_type: JAVASCRIPT,
        body: include_bytes!("app/wrapped.js"),
    },
    Asset {
        path: "/wrapped/music.js",
        content_type: JAVASCRIPT,
        body: include_bytes!("app/music.js"),
    },
    Asset {
        path: "/wrapped/deezer.svg",
        content_type: SVG,
        body: include_bytes!("app/deezer.svg"),
    },
    Asset {
        path: "/wrapped/grid-rev.mp3",
        content_type: MP3,
        body: include_bytes!("app/grid-rev.mp3"),
    },
    Asset {
        path: "/wrapped/lights-out.mp3",
        content_type: MP3,
        body: include_bytes!("app/lights-out.mp3"),
    },
];

#[derive(Debug)]
struct Asset {
    path: &'static str,
    content_type: &'static str,
    body: &'static [u8],
}

impl Asset {
    fn response(&self) -> Response {
        (
            [
                (CONTENT_TYPE, self.content_type),
                (CACHE_CONTROL, "no-cache"),
            ],
            self.body,
        )
            .into_response()
    }
}

/// Shared state of the Mini App server.
#[derive(Debug, Clone)]
pub struct MiniApp {
    wrapped: Wrapped,
    f1: F1,
    bot: Bot,
    verifier: Arc<InitDataVerifier>,
    covers: Arc<CoverSigner>,
    /// Guenther's verdicts; `None` when `OpenRouter` is not configured.
    #[cfg(feature = "llm-captions")]
    verdicts: Option<Verdicts>,
    media: MediaFiles,
    music: MusicPreviews,
}

impl MiniApp {
    /// Serve Wrapped from `wrapped` and `f1` to users of `bot`, which also
    /// fetches stickers and GIFs through `files`. Imported stickers and GIFs
    /// come from `stored`, and `ffmpeg` converts GIFs for webviews that
    /// cannot play them.
    ///
    /// # Errors
    ///
    /// Returns an error when the HTTP client for music lookups cannot be
    /// built.
    pub fn new(
        bot: Bot,
        files: TelegramFiles,
        stored: StoredMedia,
        ffmpeg: Ffmpeg,
        wrapped: Wrapped,
        f1: F1,
    ) -> Result<Self, reqwest::Error> {
        Ok(Self {
            wrapped,
            f1,
            verifier: Arc::new(InitDataVerifier::new(bot.token())),
            covers: Arc::new(CoverSigner::new(bot.token())),
            media: MediaFiles::new(bot.clone(), files, stored, ffmpeg),
            music: MusicPreviews::deezer()?,
            bot,
            #[cfg(feature = "llm-captions")]
            verdicts: None,
        })
    }

    /// Add Guenther's verdict from `verdicts` to each caller's Wrapped;
    /// `None` leaves it out.
    #[cfg(feature = "llm-captions")]
    #[must_use]
    pub fn with_verdicts(self, verdicts: Option<Verdicts>) -> Self {
        Self { verdicts, ..self }
    }

    /// The stickers and GIFs the app serves; clones share one cache
    pub const fn media(&self) -> &MediaFiles {
        &self.media
    }

    /// The app's routes; any other path is a 404.
    pub fn router(self) -> Router {
        ASSETS
            .iter()
            .fold(Router::new(), |router, asset| {
                router.route(asset.path, get(move || future::ready(asset.response())))
            })
            .route("/api/wrapped", get(api::wrapped))
            .route("/api/wrapped/media/{id}", get(api::media))
            .route("/api/wrapped/music", get(music::music))
            .route("/api/wrapped/share", post(share::share))
            .route(
                "/api/wrapped/cover/{user_id}/{season}/{expires}/{signature}",
                get(share::cover),
            )
            .with_state(self)
    }
}

/// Serve `app` on `listener` until the server fails.
///
/// # Errors
///
/// Returns an error when accepting connections fails.
pub async fn serve(listener: TcpListener, app: MiniApp) -> io::Result<()> {
    axum::serve(listener, app.router()).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        chat_messages::DEFAULT_STORED_MEDIA_DIR,
        config::{F1Config, FfmpegConfig},
        db,
    };
    use axum::http::{Method, StatusCode};
    use claims::assert_ok;
    use jiff::tz::TimeZone;
    use rstest::rstest;
    use std::net::SocketAddr;

    async fn serve_app() -> SocketAddr {
        let pool = assert_ok!(db::connect("sqlite::memory:").await);
        let f1 = assert_ok!(F1::new(F1Config::default(), pool.clone()));
        let wrapped = assert_ok!(Wrapped::new(pool, TimeZone::UTC));
        let listener = assert_ok!(TcpListener::bind("127.0.0.1:0").await);
        let addr = assert_ok!(listener.local_addr());
        let app = assert_ok!(MiniApp::new(
            Bot::new("1:token"),
            TelegramFiles::default(),
            StoredMedia::new(DEFAULT_STORED_MEDIA_DIR),
            Ffmpeg::new(&FfmpegConfig::default()),
            wrapped,
            f1,
        ));
        tokio::spawn(serve(listener, app));
        addr
    }

    #[rstest]
    #[case::app("/wrapped", StatusCode::OK, Some(HTML))]
    #[case::stylesheet("/wrapped/wrapped.css", StatusCode::OK, Some(CSS))]
    #[case::script("/wrapped/wrapped.js", StatusCode::OK, Some(JAVASCRIPT))]
    #[case::sound("/wrapped/lights-out.mp3", StatusCode::OK, Some(MP3))]
    #[case::unknown("/wrapped/missing.js", StatusCode::NOT_FOUND, None)]
    #[tokio::test]
    async fn serves_the_static_app(
        #[case] path: &str,
        #[case] status: StatusCode,
        #[case] content_type: Option<&str>,
    ) {
        let addr = serve_app().await;
        let response = assert_ok!(reqwest::get(format!("http://{addr}{path}")).await);
        assert_eq!(response.status(), status);
        let header = |name| {
            response
                .headers()
                .get(name)
                .and_then(|value| value.to_str().ok())
        };
        assert_eq!(header(CONTENT_TYPE), content_type);
        assert_eq!(header(CACHE_CONTROL), content_type.map(|_| "no-cache"));
    }

    #[rstest]
    #[case::report(Method::GET, "/api/wrapped")]
    #[case::media(Method::GET, "/api/wrapped/media/laugh")]
    #[case::music(Method::GET, "/api/wrapped/music?tracks=1")]
    #[case::share(Method::POST, "/api/wrapped/share")]
    #[tokio::test]
    async fn api_rejects_unsigned_init_data(#[case] method: Method, #[case] path: &str) {
        let addr = serve_app().await;
        let response = assert_ok!(
            reqwest::Client::new()
                .request(method, format!("http://{addr}{path}"))
                .header("Authorization", "tma auth_date=1&hash=00")
                .send()
                .await
        );
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            response
                .headers()
                .get(CACHE_CONTROL)
                .and_then(|value| value.to_str().ok()),
            Some("no-store")
        );
        assert_eq!(
            assert_ok!(response.text().await),
            r#"{"error":"unauthorized"}"#
        );
    }

    #[tokio::test]
    async fn cover_rejects_a_forged_link() {
        let addr = serve_app().await;
        let forged = "0".repeat(64);
        let response = assert_ok!(
            reqwest::get(format!(
                "http://{addr}/api/wrapped/cover/102/2026/99999999999/{forged}"
            ))
            .await
        );
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }
}
