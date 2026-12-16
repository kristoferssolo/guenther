mod format;
mod race;

pub use crate::schedule::format::{format_offset, format_start};
pub use crate::schedule::race::ScheduledRace;

use crate::{
    API_BASE_URL,
    error::{F1Error, Result},
    fetch_races,
    schedule::{
        format::format_duration,
        race::{Race, SessionKind, next_session},
    },
};
use chrono::{FixedOffset, Utc};
use reqwest::Client;

/// Which sessions of the upcoming race weekend to list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScheduleView {
    Weekend,
    Qualifying,
    Race,
}

impl ScheduleView {
    const fn includes(self, kind: SessionKind) -> bool {
        match self {
            Self::Weekend => true,
            Self::Qualifying => matches!(
                kind,
                SessionKind::SprintQualifying | SessionKind::Qualifying
            ),
            Self::Race => matches!(kind, SessionKind::Sprint | SessionKind::Race),
        }
    }
}

/// Fetch and format the next F1 race schedule.
///
/// # Errors
///
/// Returns an error if the API request fails, no race is available, or the API returns invalid
/// session date/time data.
pub async fn next_race_message(
    client: &Client,
    view: ScheduleView,
    offset: FixedOffset,
) -> Result<String> {
    let race = next_race(client).await?;

    let lines: Vec<String> = race
        .sessions()?
        .into_iter()
        .filter(|&(kind, _)| view.includes(kind))
        .map(|(kind, start)| {
            format!(
                "{} {}: {}",
                kind.emoji(),
                kind.name(),
                format_start(start, offset)
            )
        })
        .collect();

    if lines.is_empty() {
        return Err(F1Error::MissingSessions);
    }

    Ok(format!("{}\n\n{}", race.header(offset), lines.join("\n")))
}

/// Fetch and format a countdown to the next F1 session of the upcoming race weekend.
///
/// # Errors
///
/// Returns an error if the API request fails, no race is available, the API returns invalid
/// session date/time data, or every session of the weekend has already started.
pub async fn countdown_message(client: &Client, offset: FixedOffset) -> Result<String> {
    let race = next_race(client).await?;
    let now = Utc::now();

    let sessions = race.sessions()?;
    let Some((kind, start)) = next_session(&sessions, now) else {
        return Err(F1Error::MissingSessions);
    };

    Ok(format!(
        "{}\n\n{} Next session: {} – in {}\n🕒 Starts: {}",
        race.header(offset),
        kind.emoji(),
        kind.name(),
        format_duration(start.signed_duration_since(now)),
        format_start(start, offset),
    ))
}

/// Fetch the next race's season, round, name, and scheduled start time
///
/// # Errors
///
/// Returns an error if the API request fails, no race is available, or the race
/// metadata cannot be parsed.
pub async fn upcoming_race(client: &Client) -> Result<ScheduledRace> {
    next_race(client).await?.into_scheduled()
}

/// Fetch every race of `season` with its scheduled start time, in round order
///
/// # Errors
///
/// Returns an error if the API request fails or any race's metadata cannot be parsed.
pub async fn season_races(client: &Client, season: u32) -> Result<Vec<ScheduledRace>> {
    // Jolpica pages 30 results by default; a season has about 24 races.
    let url = format!("{API_BASE_URL}/{season}.json?limit=100");
    fetch_races::<Race>(client, &url, "the F1 schedule")
        .await?
        .into_iter()
        .map(Race::into_scheduled)
        .collect()
}

async fn next_race(client: &Client) -> Result<Race> {
    let url = format!("{API_BASE_URL}/current/next.json");
    fetch_races::<Race>(client, &url, "the F1 schedule")
        .await?
        .into_iter()
        .next()
        .ok_or(F1Error::MissingRace)
}
