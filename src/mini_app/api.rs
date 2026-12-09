//! `GET /api/wrapped`: the caller's Wrapped and the group's, for the season's
//! busiest chat, and `GET /api/wrapped/media/{id}`: the caller's top sticker
//! or GIF

use crate::{
    mini_app::{
        MiniApp,
        init_data::TelegramUser,
        media::{Media, MediaError, Videos},
    },
    telemetry::ErrorChain,
    wrapped::{
        GroupReport, Livery, PersonReport, RoundSummary, Seat, TopFile, WrappedError, WrappedReport,
    },
};
use axum::{
    Json,
    extract::{Path, RawQuery, State},
    http::{
        HeaderMap, HeaderValue, StatusCode,
        header::{AUTHORIZATION, CACHE_CONTROL, CONTENT_TYPE, X_CONTENT_TYPE_OPTIONS},
    },
    response::{IntoResponse, Response},
};
use chrono::{DateTime, Utc};
use serde::Serialize;
use std::borrow::Cow;
use tracing::{error, info, warn};
use url::form_urlencoded;

/// Answer `GET /api/wrapped[?season=YYYY]` for the user signed into the
/// `Authorization: tma <initData>` header.
pub async fn wrapped(
    State(app): State<MiniApp>,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
) -> Response {
    let mut response = respond(&app, &headers, query.as_deref(), Utc::now())
        .await
        .unwrap_or_else(IntoResponse::into_response);
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

async fn respond(
    app: &MiniApp,
    headers: &HeaderMap,
    query: Option<&str>,
    now: DateTime<Utc>,
) -> Result<Response, ApiError> {
    let (report, user) = caller_report(app, headers, query, now).await?;
    #[cfg_attr(not(feature = "llm-captions"), allow(unused_mut))]
    let mut body = WrappedResponse::new(&report, user.id).ok_or(ApiError::NotAMember)?;
    #[cfg(feature = "llm-captions")]
    if let Some(verdicts) = &app.verdicts {
        body.verdict = verdicts.verdict(&report, body.me).await;
    }
    Ok(Json(body).into_response())
}

/// Answer `GET /api/wrapped/media/{id}[?season=YYYY][&video=webm]` with the
/// top sticker or GIF of the user signed into the `Authorization: tma
/// <initData>` header, where `id` is its [`TopFile::id`]. Files are fetched
/// through the bot or read from the files an import stored, and served only
/// when they are the caller's own top sticker or GIF in that season.
/// `video=webm` converts MP4 GIFs to `WebM` for webviews that cannot play
/// H.264.
pub async fn media(
    State(app): State<MiniApp>,
    Path(id): Path<String>,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
) -> Response {
    let mut response = media_response(&app, &id, &headers, query.as_deref(), Utc::now())
        .await
        .map_or_else(IntoResponse::into_response, |media| {
            (
                [
                    (CONTENT_TYPE, media.media_type.mime_type()),
                    (X_CONTENT_TYPE_OPTIONS, "nosniff"),
                ],
                media.bytes,
            )
                .into_response()
        });
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

async fn media_response(
    app: &MiniApp,
    id: &str,
    headers: &HeaderMap,
    query: Option<&str>,
    now: DateTime<Utc>,
) -> Result<Media, ApiError> {
    let (report, user) = caller_report(app, headers, query, now).await?;
    let file = top_file(&report, user.id, id).ok_or(ApiError::NoMedia)?;
    let videos = if query_value(query, "video").is_some_and(|video| video == "webm") {
        Videos::WebmOnly
    } else {
        Videos::Any
    };
    app.media.get(file, videos).await.map_err(|err| match err {
        MediaError::Unsupported => ApiError::NoMedia,
        err => {
            warn!(error = %ErrorChain(&err), id, "Failed to fetch Wrapped media");
            ApiError::MediaUnavailable
        }
    })
}

/// `user_id`'s top sticker or GIF whose [`TopFile::id`] is `id`
fn top_file<'a>(report: &'a WrappedReport, user_id: i64, id: &str) -> Option<&'a TopFile> {
    let person = report
        .people
        .iter()
        .find(|person| person.user_id == user_id)?;
    let Seat::Race(stats) = &person.seat else {
        return None;
    };
    [&stats.top_sticker, &stats.top_gif]
        .into_iter()
        .flatten()
        .find(|file| file.id == id)
}

/// The season's report and the caller it is for
pub async fn caller_report(
    app: &MiniApp,
    headers: &HeaderMap,
    query: Option<&str>,
    now: DateTime<Utc>,
) -> Result<(WrappedReport, TelegramUser), ApiError> {
    let user = authenticate(app, headers, now)?;
    let year = season_year(app, query, now)?;
    let report = busiest_chat_report(app, year, now).await?;
    Ok((report, user))
}

/// The user signed into the `Authorization: tma <initData>` header
pub fn authenticate(
    app: &MiniApp,
    headers: &HeaderMap,
    now: DateTime<Utc>,
) -> Result<TelegramUser, ApiError> {
    let init_data = headers
        .get(AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("tma "))
        .ok_or_else(|| {
            info!("Rejected a Wrapped request without Telegram initData");
            ApiError::Unauthorized
        })?;
    app.verifier.verify(init_data, now).map_err(|err| {
        info!(error = %ErrorChain(&err), "Rejected Telegram initData");
        ApiError::Unauthorized
    })
}

/// The `season` query parameter, or the current year when it is absent.
fn season_year(app: &MiniApp, query: Option<&str>, now: DateTime<Utc>) -> Result<u32, ApiError> {
    if let Some(season) = query_value(query, "season") {
        return season.parse().map_err(|_| ApiError::BadSeason);
    }
    app.wrapped.current_year(now).map_err(|err| {
        error!(error = %ErrorChain(&err), "Failed to get the current Wrapped season");
        ApiError::Internal
    })
}

/// The value of the first `name` parameter in `query`
fn query_value<'a>(query: Option<&'a str>, name: &str) -> Option<Cow<'a, str>> {
    form_urlencoded::parse(query?.as_bytes())
        .find_map(|(key, value)| (key == name).then_some(value))
}

pub async fn busiest_chat_report(
    app: &MiniApp,
    year: u32,
    now: DateTime<Utc>,
) -> Result<WrappedReport, ApiError> {
    let races = app.f1.season_races(year).await.map_err(|err| {
        error!(error = %ErrorChain(&err), year, "Failed to load the season schedule");
        ApiError::Internal
    })?;
    match app
        .wrapped
        .busiest_chat_report(&app.f1, year, &races, now)
        .await
    {
        Ok(Some(report)) => Ok(report),
        Ok(None) => Err(ApiError::NoSeason),
        Err(WrappedError::SeasonOutOfRange(_)) => Err(ApiError::BadSeason),
        Err(err) => {
            error!(error = %ErrorChain(&err), year, "Failed to compute Wrapped");
            Err(ApiError::Internal)
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApiError {
    BadRequest,
    BadSeason,
    Unauthorized,
    NotAMember,
    NoSeason,
    /// The caller has no such file, or it cannot be shown
    NoMedia,
    /// Telegram did not deliver the file, or the stored copy is unreadable
    MediaUnavailable,
    Internal,
}

impl ApiError {
    const fn status(self) -> StatusCode {
        match self {
            Self::BadRequest | Self::BadSeason => StatusCode::BAD_REQUEST,
            Self::Unauthorized => StatusCode::UNAUTHORIZED,
            Self::NotAMember => StatusCode::FORBIDDEN,
            Self::NoSeason | Self::NoMedia => StatusCode::NOT_FOUND,
            Self::MediaUnavailable => StatusCode::BAD_GATEWAY,
            Self::Internal => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }

    const fn code(self) -> &'static str {
        match self {
            Self::BadRequest => "bad_request",
            Self::BadSeason => "bad_season",
            Self::Unauthorized => "unauthorized",
            Self::NotAMember => "not_a_member",
            Self::NoSeason => "no_season",
            Self::NoMedia => "no_media",
            Self::MediaUnavailable => "media_unavailable",
            Self::Internal => "internal",
        }
    }
}

#[derive(Serialize)]
struct ErrorBody {
    error: &'static str,
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.status(), Json(ErrorBody { error: self.code() })).into_response()
    }
}

/// The report as the caller may see it: their own full stats, and only
/// group-level facts about everyone else.
#[derive(Debug, Serialize)]
struct WrappedResponse<'a> {
    season: u32,
    time_zone: &'a str,
    start: DateTime<Utc>,
    end: DateTime<Utc>,
    generated_at: DateTime<Utc>,
    completed_rounds: u32,
    rounds: &'a [RoundSummary],
    me: &'a PersonReport,
    /// Guenther's verdict on the caller's season, never a source of numbers;
    /// `None` without one.
    verdict: Option<String>,
    /// Most messages first.
    members: Vec<MemberSummary<'a>>,
    group: &'a GroupReport,
}

impl<'a> WrappedResponse<'a> {
    /// `None` when `user_id` is not among the report's people.
    fn new(report: &'a WrappedReport, user_id: i64) -> Option<Self> {
        let me = report
            .people
            .iter()
            .find(|person| person.user_id == user_id)?;
        Some(Self {
            season: report.season,
            time_zone: &report.time_zone,
            start: report.start,
            end: report.end,
            generated_at: report.generated_at,
            completed_rounds: report.completed_rounds,
            rounds: &report.rounds,
            me,
            verdict: None,
            members: report.people.iter().map(MemberSummary::from).collect(),
            group: &report.group,
        })
    }
}

#[derive(Debug, Serialize)]
struct MemberSummary<'a> {
    user_id: i64,
    name: &'a str,
    messages: u32,
    livery: Option<&'a Livery>,
    reserve: bool,
    /// New links posted; `None` for reserves.
    links: Option<u32>,
}

impl<'a> From<&'a PersonReport> for MemberSummary<'a> {
    fn from(person: &'a PersonReport) -> Self {
        let (reserve, links) = match &person.seat {
            Seat::Race(stats) => (false, Some(stats.parts_supplier.links)),
            Seat::Reserve => (true, None),
        };
        Self {
            user_id: person.user_id,
            name: &person.name,
            messages: person.messages,
            livery: person.livery.as_ref(),
            reserve,
            links,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wrapped::{
        Attendance, Championship, DriverStats, KindCounts, LinkEconomy, PartsSupplier, Teammate,
        TopFile,
    };
    use claims::{assert_none, assert_ok, assert_some};
    use serde_json::{Value, json};

    fn person(user_id: i64, name: &str, seat: Seat) -> PersonReport {
        PersonReport {
            user_id,
            name: name.to_owned(),
            messages: 120,
            attendance: Attendance {
                weekends: 3,
                rounds: 3,
            },
            driver: None,
            team: None,
            livery: None,
            seat,
        }
    }

    fn report() -> WrappedReport {
        let stats = DriverStats {
            kinds: KindCounts::default(),
            voice_seconds: 0,
            grand_prix: None,
            teammate: Teammate {
                replies_to: None,
                replied_by: None,
            },
            top_sticker: Some(TopFile {
                id: "laugh".to_owned(),
                file_id: Some("laugh-id".to_owned()),
                stored: false,
                sticker_emoji: Some("😂".to_owned()),
                sticker_set_name: None,
                uses: 9,
            }),
            top_gif: None,
            parts_supplier: PartsSupplier {
                links: 4,
                platforms: Vec::new(),
                reposts: 0,
            },
            predictions: None,
            most_reacted: None,
        };
        WrappedReport {
            chat_id: -100,
            season: 2026,
            time_zone: "UTC".to_owned(),
            start: DateTime::UNIX_EPOCH,
            end: DateTime::UNIX_EPOCH,
            generated_at: DateTime::UNIX_EPOCH,
            rounds: Vec::new(),
            completed_rounds: 0,
            people: vec![
                PersonReport {
                    livery: Some(Livery {
                        id: "ferrari".to_owned(),
                        name: "Ferrari".to_owned(),
                    }),
                    ..person(1, "Alice", Seat::Race(Box::new(stats)))
                },
                person(2, "Bob", Seat::Reserve),
            ],
            group: GroupReport {
                messages: 240,
                championship: Championship {
                    rounds: Vec::new(),
                    standings: Vec::new(),
                    results: Vec::new(),
                },
                busiest_round: None,
                quietest_round: None,
                loudest_minute: None,
                links: LinkEconomy {
                    links: 4,
                    platforms: Vec::new(),
                    reposts: 0,
                    most_reshared: None,
                },
            },
        }
    }

    #[test]
    fn only_the_owner_of_a_top_file_may_fetch_it() {
        let report = report();
        let file = assert_some!(top_file(&report, 1, "laugh"));
        assert_eq!(file.file_id.as_deref(), Some("laugh-id"));
        assert_none!(top_file(&report, 1, "other"));
        assert_none!(top_file(&report, 2, "laugh"));
        assert_none!(top_file(&report, 3, "laugh"));
    }

    #[test]
    fn only_people_in_the_report_get_a_response() {
        assert_none!(WrappedResponse::new(&report(), 3));
    }

    #[test]
    fn the_caller_sees_only_summaries_of_others() {
        let report = report();
        let response = assert_some!(WrappedResponse::new(&report, 2));
        let body: Value = assert_ok!(serde_json::to_value(&response));

        assert_eq!(body.pointer("/me/name"), Some(&json!("Bob")));
        assert_eq!(body.get("verdict"), Some(&Value::Null));
        assert_eq!(
            body.pointer("/me/seat"),
            Some(&json!({ "kind": "reserve" }))
        );
        assert_eq!(
            body.get("members"),
            Some(&json!([
                {
                    "user_id": 1,
                    "name": "Alice",
                    "messages": 120,
                    "livery": { "id": "ferrari", "name": "Ferrari" },
                    "reserve": false,
                    "links": 4,
                },
                { "user_id": 2, "name": "Bob", "messages": 120, "livery": null, "reserve": true, "links": null },
            ]))
        );
    }
}
