//! The Wrapped Telegram Mini App: a static app under `/wrapped` and its API
//! under `/api`.

mod api;
mod init_data;
mod media;
mod music;
mod share;
#[cfg(feature = "verdicts")]
mod verdict;

pub use crate::media::MediaFiles;
#[cfg(feature = "verdicts")]
pub use crate::verdict::Verdicts;

use crate::{init_data::InitDataVerifier, music::MusicPreviews, share::CoverSigner};
use axum::{
    Router,
    http::{
        HeaderMap, HeaderValue, StatusCode,
        header::{CACHE_CONTROL, CONTENT_TYPE, ETAG, IF_NONE_MATCH},
    },
    response::{IntoResponse, Response},
    routing::{get, post},
};
use guenther_chat_messages::StoredMedia;
use guenther_core::{ffmpeg::Ffmpeg, telegram_file::TelegramFiles};
use guenther_f1::F1;
use guenther_wrapped::{Wrapped, WrappedReport};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    future, io,
    sync::Arc,
    time::{Duration, Instant},
};
use teloxide::Bot;
use tokio::{net::TcpListener, sync::Mutex};

/// How long a computed Wrapped report is reused across `/api/wrapped`,
/// `/api/wrapped/media`, `/api/wrapped/share`, and `/api/wrapped/cover`
/// requests for the same season
const REPORT_CACHE_TTL: Duration = Duration::from_secs(30);

const HTML: &str = "text/html; charset=utf-8";
const CSS: &str = "text/css; charset=utf-8";
const JAVASCRIPT: &str = "text/javascript; charset=utf-8";
const SVG: &str = "image/svg+xml";
const MP3: &str = "audio/mpeg";

/// Files of the static app, embedded in the binary: `(path, content_type, body)`.
const ASSETS: &[(&str, &str, &[u8])] = &[
    ("/wrapped", HTML, include_bytes!("app/index.html")),
    (
        "/wrapped/wrapped.css",
        CSS,
        include_bytes!("app/wrapped.css"),
    ),
    (
        "/wrapped/wrapped.js",
        JAVASCRIPT,
        include_bytes!("app/wrapped.js"),
    ),
    (
        "/wrapped/music.js",
        JAVASCRIPT,
        include_bytes!("app/music.js"),
    ),
    ("/wrapped/deezer.svg", SVG, include_bytes!("app/deezer.svg")),
    (
        "/wrapped/start-lights.mp3",
        MP3,
        include_bytes!("app/start-lights.mp3"),
    ),
];

#[derive(Debug)]
struct CachedReport {
    report: Arc<WrappedReport>,
    built_at: Instant,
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
    #[cfg(feature = "verdicts")]
    verdicts: Option<Verdicts>,
    media: MediaFiles,
    music: MusicPreviews,
    reports: Arc<Mutex<HashMap<u32, CachedReport>>>,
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
            reports: Arc::default(),
            bot,
            #[cfg(feature = "verdicts")]
            verdicts: None,
        })
    }

    /// Add Guenther's verdict from `verdicts` to each caller's Wrapped;
    /// `None` leaves it out.
    #[cfg(feature = "verdicts")]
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
            .fold(Router::new(), |router, &(path, content_type, body)| {
                let etag = asset_etag(body);
                router.route(
                    path,
                    get(move |headers: HeaderMap| {
                        future::ready(static_asset_response(
                            &headers,
                            content_type,
                            body,
                            etag.as_ref(),
                        ))
                    }),
                )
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

fn asset_etag(body: &[u8]) -> Option<HeaderValue> {
    HeaderValue::from_str(&format!("\"{}\"", hex::encode(Sha256::digest(body)))).ok()
}

fn static_asset_response(
    headers: &HeaderMap,
    content_type: &'static str,
    body: &'static [u8],
    etag: Option<&HeaderValue>,
) -> Response {
    let matches_etag = etag
        .and_then(|value| value.to_str().ok())
        .is_some_and(|tag| {
            headers
                .get(IF_NONE_MATCH)
                .and_then(|value| value.to_str().ok())
                .is_some_and(|header| {
                    header
                        .split(',')
                        .any(|candidate| candidate.trim().trim_start_matches("W/") == tag)
                })
        });
    if matches_etag {
        let mut response =
            (StatusCode::NOT_MODIFIED, [(CACHE_CONTROL, "no-cache")]).into_response();
        if let Some(etag) = etag {
            response.headers_mut().insert(ETAG, etag.clone());
        }
        return response;
    }
    let mut response = (
        [(CONTENT_TYPE, content_type), (CACHE_CONTROL, "no-cache")],
        body,
    )
        .into_response();
    if let Some(etag) = etag {
        response.headers_mut().insert(ETAG, etag.clone());
    }
    response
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
    use axum::http::{Method, StatusCode};
    use claims::{assert_ok, assert_some};
    use guenther_core::{
        config::{DEFAULT_STORED_MEDIA_DIR, F1Config, FfmpegConfig},
        db,
    };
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
    #[case::sound("/wrapped/start-lights.mp3", StatusCode::OK, Some(MP3))]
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
        assert_eq!(header(ETAG).is_some(), content_type.is_some());
    }

    #[tokio::test]
    async fn static_assets_return_not_modified_for_matching_etag() {
        let addr = serve_app().await;
        let url = format!("http://{addr}/wrapped/wrapped.js");
        let first = assert_ok!(reqwest::get(&url).await);
        assert_eq!(first.status(), StatusCode::OK);
        let etag = first
            .headers()
            .get(ETAG)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        let etag = assert_some!(etag);

        let second = assert_ok!(
            reqwest::Client::new()
                .get(&url)
                .header(IF_NONE_MATCH, &etag)
                .send()
                .await
        );
        assert_eq!(second.status(), StatusCode::NOT_MODIFIED);
        assert_eq!(
            second
                .headers()
                .get(ETAG)
                .and_then(|value| value.to_str().ok()),
            Some(etag.as_str())
        );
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
