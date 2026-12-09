//! Sharing a person's album cover to a chat.
//!
//! `POST /api/wrapped/share` saves a prepared inline message for the Mini App
//! to pass to `Telegram.WebApp.shareMessage`. An inline message holds one
//! photo, so it carries the album's first slide; `/wrapped album` sends the
//! whole album. Telegram fetches the photo from `GET /api/wrapped/cover/...`,
//! a link signed with a key derived from the bot token that expires after a
//! day, so it needs no `initData`.

use crate::{
    mini_app::{
        MiniApp,
        api::{self, ApiError},
        init_data::hmac_sha256,
    },
    telemetry::ErrorChain,
    wrapped::album,
};
use axum::{
    Json,
    extract::{Path, RawQuery, State},
    http::{
        HeaderMap, HeaderValue, StatusCode,
        header::{CACHE_CONTROL, CONTENT_TYPE, HOST},
    },
    response::{IntoResponse, Response},
};
use chrono::{DateTime, TimeDelta, Utc};
use hmac::Mac;
use serde::Serialize;
use sha2::Sha256;
use std::fmt::{self, Debug, Formatter};
use teloxide::{
    prelude::*,
    types::{InlineQueryResult, InlineQueryResultPhoto},
};
use tracing::{error, info};
use url::Url;

type HmacSha256 = hmac::Hmac<Sha256>;

/// How long a cover link works; Telegram fetches it when the message is sent.
const COVER_LINK_AGE: TimeDelta = TimeDelta::hours(24);

/// One person's cover for one season, until `expires` in Unix seconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cover {
    pub user_id: i64,
    pub season: u32,
    pub expires: i64,
}

impl Cover {
    fn message(self) -> String {
        format!("{}:{}:{}", self.user_id, self.season, self.expires)
    }
}

/// Signs and checks cover links.
#[derive(Clone)]
pub struct CoverSigner {
    mac: HmacSha256,
}

impl CoverSigner {
    /// Sign links with a key derived from `bot_token`.
    pub fn new(bot_token: &str) -> Self {
        let key = hmac_sha256(b"WrappedCover")
            .chain_update(bot_token)
            .finalize()
            .into_bytes();
        Self {
            mac: hmac_sha256(&key),
        }
    }

    /// The hex signature of `cover`.
    pub fn sign(&self, cover: Cover) -> String {
        hex::encode(
            self.mac
                .clone()
                .chain_update(cover.message())
                .finalize()
                .into_bytes(),
        )
    }

    /// Whether `signature` signs `cover` and the link has not expired at
    /// `now`.
    pub fn verify(&self, cover: Cover, signature: &str, now: DateTime<Utc>) -> bool {
        let mut tag = [0; 32];
        if cover.expires < now.timestamp() || hex::decode_to_slice(signature, &mut tag).is_err() {
            return false;
        }
        self.mac
            .clone()
            .chain_update(cover.message())
            .verify_slice(&tag)
            .is_ok()
    }
}

impl Debug for CoverSigner {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("CoverSigner").finish_non_exhaustive()
    }
}

#[derive(Debug, Serialize)]
struct Prepared {
    /// The `PreparedInlineMessage` id for `shareMessage`.
    id: String,
}

/// Answer `POST /api/wrapped/share[?season=YYYY]` for the user signed into
/// the `Authorization: tma <initData>` header.
pub async fn share(
    State(app): State<MiniApp>,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
) -> Response {
    let mut response = prepare(&app, &headers, query.as_deref(), Utc::now())
        .await
        .unwrap_or_else(IntoResponse::into_response);
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

async fn prepare(
    app: &MiniApp,
    headers: &HeaderMap,
    query: Option<&str>,
    now: DateTime<Utc>,
) -> Result<Response, ApiError> {
    let (report, user) = api::caller_report(app, headers, query, now).await?;
    let season = report.season;
    let person = report
        .people
        .iter()
        .find(|person| person.user_id == user.id)
        .ok_or(ApiError::NotAMember)?;
    let origin = headers
        .get(HOST)
        .and_then(|host| host.to_str().ok())
        .and_then(public_origin)
        .ok_or_else(|| {
            info!("Rejected a Wrapped share without a valid Host header");
            ApiError::BadRequest
        })?;
    let expires = now
        .checked_add_signed(COVER_LINK_AGE)
        .ok_or(ApiError::Internal)?;
    let cover = Cover {
        user_id: user.id,
        season,
        expires: expires.timestamp(),
    };
    let url = cover_url(&origin, cover, &app.covers.sign(cover));
    let photo = InlineQueryResultPhoto::new(format!("wrapped-{season}"), url.clone(), url)
        .photo_width(album::WIDTH)
        .photo_height(album::HEIGHT)
        .caption(album::caption(&report, person));
    let user_id = UserId(u64::try_from(user.id).map_err(|_| ApiError::Unauthorized)?);
    let prepared = app
        .bot
        .save_prepared_inline_message(user_id, InlineQueryResult::Photo(photo))
        .allow_user_chats(true)
        .allow_group_chats(true)
        .await
        .map_err(|err| {
            error!(error = %ErrorChain(&err), "Failed to prepare a Wrapped share");
            ApiError::Internal
        })?;
    Ok(Json(Prepared { id: prepared.id }).into_response())
}

/// Answer `GET /api/wrapped/cover/{user_id}/{season}/{expires}/{signature}`
/// with the cover as a JPEG, or `404` for a bad or expired link.
pub async fn cover(
    State(app): State<MiniApp>,
    Path((user_id, season, expires, signature)): Path<(i64, u32, i64, String)>,
) -> Response {
    let now = Utc::now();
    let cover = Cover {
        user_id,
        season,
        expires,
    };
    if !app.covers.verify(cover, &signature, now) {
        info!("Rejected a Wrapped cover link with a bad or expired signature");
        return StatusCode::NOT_FOUND.into_response();
    }
    let report = match api::busiest_chat_report(&app, season, now).await {
        Ok(report) => report,
        Err(err) => return err.into_response(),
    };
    let rendered = tokio::task::spawn_blocking(move || {
        let person = report
            .people
            .iter()
            .find(|person| person.user_id == user_id)?;
        Some(album::render_cover_jpeg(&report, person))
    })
    .await;
    match rendered {
        Ok(Some(Ok(jpeg))) => (
            [(CONTENT_TYPE, "image/jpeg"), (CACHE_CONTROL, "no-store")],
            jpeg,
        )
            .into_response(),
        Ok(None) => StatusCode::NOT_FOUND.into_response(),
        Ok(Some(Err(err))) => {
            error!(error = %ErrorChain(&err), "Failed to render a Wrapped cover");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
        Err(err) => {
            error!(error = %ErrorChain(&err), "Wrapped cover rendering stopped");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

/// The HTTPS origin of `host`, the `Host` header of a request from the Mini
/// App, which Telegram only loads over HTTPS; `None` unless it is a bare
/// host and optional port.
fn public_origin(host: &str) -> Option<Url> {
    let url = Url::parse(&format!("https://{host}")).ok()?;
    let bare = url.username().is_empty()
        && url.password().is_none()
        && url.path() == "/"
        && url.query().is_none()
        && url.fragment().is_none();
    bare.then_some(url)
}

/// The signed link to `cover` under `origin`.
fn cover_url(origin: &Url, cover: Cover, signature: &str) -> Url {
    let mut url = origin.clone();
    url.set_path(&format!(
        "/api/wrapped/cover/{}/{}/{}/{signature}",
        cover.user_id, cover.season, cover.expires
    ));
    url
}

#[cfg(test)]
mod tests {
    use super::*;
    use claims::{assert_none, assert_some};
    use rstest::rstest;

    const COVER: Cover = Cover {
        user_id: 102,
        season: 2026,
        expires: 1_765_195_200,
    };

    fn before_expiry() -> DateTime<Utc> {
        assert_some!(DateTime::from_timestamp(1_765_195_000, 0))
    }

    #[test]
    fn accepts_its_own_signature_until_expiry() {
        let signer = CoverSigner::new("1:token");
        let signature = signer.sign(COVER);

        assert!(signer.verify(COVER, &signature, before_expiry()));
        let after = assert_some!(DateTime::from_timestamp(COVER.expires.saturating_add(1), 0));
        assert!(!signer.verify(COVER, &signature, after));
    }

    #[rstest]
    #[case::other_user(Cover { user_id: 103, ..COVER }, "1:token")]
    #[case::other_season(Cover { season: 2025, ..COVER }, "1:token")]
    #[case::later_expiry(Cover { expires: COVER.expires.saturating_add(86_400), ..COVER }, "1:token")]
    #[case::other_bot(COVER, "2:token")]
    fn rejects_a_signature_for_anything_else(#[case] cover: Cover, #[case] bot_token: &str) {
        let signature = CoverSigner::new("1:token").sign(COVER);
        assert!(!CoverSigner::new(bot_token).verify(cover, &signature, before_expiry()));
    }

    #[test]
    fn builds_the_cover_link_on_the_request_host() {
        let origin = assert_some!(public_origin("guenther.kristofers.xyz"));
        assert_eq!(
            cover_url(&origin, COVER, "abc").as_str(),
            "https://guenther.kristofers.xyz/api/wrapped/cover/102/2026/1765195200/abc"
        );
    }

    #[rstest]
    #[case::path("example.com/evil")]
    #[case::user("user@example.com")]
    #[case::query("example.com?x=1")]
    #[case::empty("")]
    fn rejects_a_host_that_is_not_bare(#[case] host: &str) {
        assert_none!(public_origin(host));
    }
}
