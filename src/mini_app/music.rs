//! `GET /api/wrapped/music?tracks=<id>,<id>`: 30-second Deezer previews of
//! the Wrapped soundtrack.
//!
//! The Deezer API answers no cross-origin requests, so the bot looks tracks up
//! and the page streams each preview from Deezer's CDN, which does allow them.
//! Preview URLs are signed and expire (about 15 minutes after the lookup), so
//! lookups are cached only until shortly before then.

use crate::{
    mini_app::{
        MiniApp,
        api::{self, ApiError},
    },
    telemetry::ErrorChain,
};
use axum::{
    Json,
    extract::{RawQuery, State},
    http::{HeaderMap, HeaderValue, header::CACHE_CONTROL},
    response::{IntoResponse, Response},
};
use chrono::{DateTime, TimeDelta, Utc};
use futures::future::join_all;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};
use thiserror::Error;
use tracing::warn;
use url::{Url, form_urlencoded};

const DEEZER_API: &str = "https://api.deezer.com/";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
/// Most tracks one request may ask for
const MAX_TRACKS: usize = 24;
/// Most lookups kept; the page asks for a fixed list, so this is never
/// reached in normal use.
const CACHE_TRACKS: usize = 128;
/// A cached lookup is served only while its preview stays valid for at least
/// this long, so the page has time to fetch it.
const MIN_VALIDITY: TimeDelta = TimeDelta::minutes(2);
/// Validity assumed for a preview URL without an expiry
const DEFAULT_VALIDITY: TimeDelta = TimeDelta::minutes(10);

#[derive(Debug, Error)]
pub enum MusicError {
    #[error("Failed to reach Deezer: {0}")]
    Request(#[from] reqwest::Error),

    #[error("Deezer has no playable preview of the track")]
    NoPreview,
}

/// A track and its preview, as the page gets it
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Track {
    pub id: u64,
    pub title: String,
    pub artist: String,
    /// The track's page on Deezer
    pub link: String,
    /// The 30-second MP3 preview on Deezer's CDN
    pub preview: String,
    /// When `preview` stops working, in Unix seconds
    pub expires: i64,
}

/// Looks up tracks on Deezer and caches them until their previews expire
#[derive(Debug, Clone)]
pub struct MusicPreviews {
    http: Client,
    /// Base URL of the Deezer API, ending in `/`
    api: String,
    cache: Arc<Mutex<HashMap<u64, Track>>>,
}

impl MusicPreviews {
    /// Look tracks up on the Deezer API at `api`
    ///
    /// # Errors
    ///
    /// Returns an error when the HTTP client cannot be built.
    pub fn new(api: impl Into<String>) -> Result<Self, reqwest::Error> {
        Ok(Self {
            http: Client::builder().timeout(REQUEST_TIMEOUT).build()?,
            api: api.into(),
            cache: Arc::default(),
        })
    }

    /// Look tracks up on Deezer itself
    ///
    /// # Errors
    ///
    /// Returns an error when the HTTP client cannot be built.
    pub fn deezer() -> Result<Self, reqwest::Error> {
        Self::new(DEEZER_API)
    }

    /// The tracks `ids` that have a preview valid at `now`, in the order
    /// asked; tracks that cannot be played are left out.
    pub async fn tracks(&self, ids: &[u64], now: DateTime<Utc>) -> Vec<Track> {
        let fresh_after = now.timestamp().saturating_add(MIN_VALIDITY.num_seconds());
        let cached: HashMap<u64, Track> = {
            let cache = self.lock();
            ids.iter()
                .filter_map(|id| cache.get(id))
                .filter(|track| track.expires > fresh_after)
                .map(|track| (track.id, track.clone()))
                .collect()
        };
        let missing = ids.iter().filter(|id| !cached.contains_key(id));
        let looked_up = join_all(missing.map(|&id| async move {
            self.lookup(id, now)
                .await
                .inspect_err(
                    |err| warn!(error = %ErrorChain(err), id, "Failed to look up a Deezer track"),
                )
                .ok()
        }))
        .await;

        let mut cache = self.lock();
        cache.retain(|_, track| track.expires > fresh_after);
        for track in looked_up.iter().flatten() {
            if cache.len() < CACHE_TRACKS {
                cache.insert(track.id, track.clone());
            }
        }
        drop(cache);
        let looked_up: HashMap<u64, Track> = looked_up
            .into_iter()
            .flatten()
            .map(|track| (track.id, track))
            .collect();
        ids.iter()
            .filter_map(|id| cached.get(id).or_else(|| looked_up.get(id)))
            .cloned()
            .collect()
    }

    async fn lookup(&self, id: u64, now: DateTime<Utc>) -> Result<Track, MusicError> {
        let found: DeezerTrack = self
            .http
            .get(format!("{}track/{id}", self.api))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        found.into_track(id, now).ok_or(MusicError::NoPreview)
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<u64, Track>> {
        self.cache.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The fields used from Deezer's `GET /track/{id}`. Unknown or removed
/// tracks come back as `{"error": ...}`, which has none of them.
#[derive(Debug, Deserialize)]
struct DeezerTrack {
    title: Option<String>,
    title_short: Option<String>,
    link: Option<String>,
    preview: Option<String>,
    readable: Option<bool>,
    artist: Option<DeezerArtist>,
}

#[derive(Debug, Deserialize)]
struct DeezerArtist {
    name: String,
}

impl DeezerTrack {
    /// The track when Deezer has a playable preview of it on its CDN
    fn into_track(self, id: u64, now: DateTime<Utc>) -> Option<Track> {
        if self.readable == Some(false) {
            return None;
        }
        let preview = Url::parse(&self.preview?).ok()?;
        let on_cdn = preview.scheme() == "https"
            && preview
                .host_str()
                .is_some_and(|host| host.ends_with(".dzcdn.net"));
        if !on_cdn {
            return None;
        }
        let expires = preview_expiry(&preview).unwrap_or_else(|| {
            now.timestamp()
                .saturating_add(DEFAULT_VALIDITY.num_seconds())
        });
        Some(Track {
            id,
            title: self.title_short.or(self.title)?,
            artist: self.artist?.name,
            link: self.link?,
            preview: preview.into(),
            expires,
        })
    }
}

/// The expiry in Unix seconds signed into a preview URL as
/// `hdnea=exp=<seconds>~acl=...~hmac=...`.
fn preview_expiry(preview: &Url) -> Option<i64> {
    let (_, token) = preview.query_pairs().find(|(key, _)| key == "hdnea")?;
    token
        .split('~')
        .find_map(|part| part.strip_prefix("exp="))?
        .parse()
        .ok()
}

#[derive(Debug, Serialize)]
struct MusicResponse {
    tracks: Vec<Track>,
}

/// Answer `GET /api/wrapped/music?tracks=<id>,<id>` for a user signed into
/// the `Authorization: tma <initData>` header with the tracks that have a
/// preview; an empty list when Deezer has none or cannot be reached.
pub async fn music(
    State(app): State<MiniApp>,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
) -> Response {
    let now = Utc::now();
    let result =
        match api::authenticate(&app, &headers, now).and_then(|_| track_ids(query.as_deref())) {
            Ok(ids) => Json(MusicResponse {
                tracks: app.music.tracks(&ids, now).await,
            })
            .into_response(),
            Err(err) => err.into_response(),
        };
    let mut response = result;
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// The distinct track ids of the `tracks` query parameter
fn track_ids(query: Option<&str>) -> Result<Vec<u64>, ApiError> {
    let tracks = query
        .and_then(|query| {
            form_urlencoded::parse(query.as_bytes())
                .find_map(|(key, value)| (key == "tracks").then_some(value))
        })
        .ok_or(ApiError::BadRequest)?;
    let mut ids = Vec::new();
    for id in tracks.split(',') {
        let id = id.parse().map_err(|_| ApiError::BadRequest)?;
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    if ids.len() > MAX_TRACKS {
        return Err(ApiError::BadRequest);
    }
    Ok(ids)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, extract::Path, routing::get};
    use claims::{assert_ok, assert_some};
    use rstest::rstest;
    use serde_json::{Value, json};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::net::TcpListener;

    const NOW: i64 = 1_800_000_000;

    fn now() -> DateTime<Utc> {
        assert_some!(DateTime::from_timestamp(NOW, 0))
    }

    fn preview(expires: i64) -> String {
        format!(
            "https://cdnt-preview.dzcdn.net/api/1/1/a/b/c/0/abc.mp3?hdnea=exp={expires}~acl=/api/1/1/a/b/c/0/abc.mp3*~data=user_id=0,application_id=42~hmac=00"
        )
    }

    fn deezer_track(id: u64, preview: &str) -> Value {
        json!({
            "id": id,
            "readable": true,
            "title": "The Chain (2004 Remaster)",
            "title_short": "The Chain",
            "link": format!("https://www.deezer.com/track/{id}"),
            "preview": preview,
            "artist": { "name": "Fleetwood Mac" },
        })
    }

    /// A Deezer API that answers `GET /track/{id}` from `tracks` and counts
    /// the lookups
    async fn fake_deezer(tracks: HashMap<u64, Value>) -> (MusicPreviews, Arc<AtomicUsize>) {
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&calls);
        let tracks = Arc::new(tracks);
        let router = Router::new().route(
            "/track/{id}",
            get(move |Path(id): Path<u64>| {
                let tracks = Arc::clone(&tracks);
                counter.fetch_add(1, Ordering::SeqCst);
                async move {
                    axum::Json(tracks.get(&id).cloned().unwrap_or_else(|| {
                        json!({ "error": { "type": "DataException", "message": "no data", "code": 800 } })
                    }))
                }
            }),
        );
        let listener = assert_ok!(TcpListener::bind("127.0.0.1:0").await);
        let addr = assert_ok!(listener.local_addr());
        tokio::spawn(async move { axum::serve(listener, router).await });
        (
            assert_ok!(MusicPreviews::new(format!("http://{addr}/"))),
            calls,
        )
    }

    #[tokio::test]
    async fn looks_up_tracks_in_order_and_skips_unplayable_ones() {
        let expires = NOW + 900;
        let (music, _) = fake_deezer(HashMap::from([
            (1, deezer_track(1, &preview(expires))),
            (2, deezer_track(2, "https://example.com/preview.mp3")),
            (3, deezer_track(3, "")),
            (4, deezer_track(4, &preview(expires))),
        ]))
        .await;

        let tracks = music.tracks(&[4, 2, 3, 5, 1], now()).await;

        assert_eq!(
            tracks.iter().map(|track| track.id).collect::<Vec<_>>(),
            [4, 1]
        );
        assert_eq!(
            tracks.get(1),
            Some(&Track {
                id: 1,
                title: "The Chain".to_owned(),
                artist: "Fleetwood Mac".to_owned(),
                link: "https://www.deezer.com/track/1".to_owned(),
                preview: preview(expires),
                expires,
            })
        );
    }

    #[tokio::test]
    async fn caches_lookups_until_shortly_before_the_preview_expires() {
        let (music, calls) =
            fake_deezer(HashMap::from([(1, deezer_track(1, &preview(NOW + 900)))])).await;

        music.tracks(&[1], now()).await;
        music.tracks(&[1], now()).await;
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        let near_expiry = assert_some!(DateTime::from_timestamp(NOW + 900 - 60, 0));
        music.tracks(&[1], near_expiry).await;
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[rstest]
    #[case::signed(&preview(NOW + 900), Some(NOW + 900))]
    #[case::unsigned("https://cdnt-preview.dzcdn.net/api/1/1/abc.mp3", None)]
    fn reads_the_signed_expiry(#[case] url: &str, #[case] expected: Option<i64>) {
        let url = assert_ok!(Url::parse(url));
        assert_eq!(preview_expiry(&url), expected);
    }

    #[rstest]
    #[case::list(Some("tracks=3,1,3"), Ok(vec![3, 1]))]
    #[case::missing(None, Err(ApiError::BadRequest))]
    #[case::not_a_number(Some("tracks=1,x"), Err(ApiError::BadRequest))]
    fn parses_track_ids(#[case] query: Option<&str>, #[case] expected: Result<Vec<u64>, ApiError>) {
        assert_eq!(track_ids(query), expected);
    }

    #[test]
    fn rejects_too_many_tracks() {
        let ids: Vec<String> = (0..=MAX_TRACKS).map(|id| id.to_string()).collect();
        let query = format!("tracks={}", ids.join(","));
        assert_eq!(track_ids(Some(&query)), Err(ApiError::BadRequest));
    }
}
