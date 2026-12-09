//! Chat Wrapped: per-person and group stats of a chat's F1 season, computed
//! from `chat_messages`, race predictions, and the season's schedule.

pub mod album;
mod aliases;
mod finale;
mod links;
mod livery;
mod preview;
mod report;
mod season;
mod stats;
mod store;
mod verdict;

pub use crate::wrapped::{
    aliases::AliasError,
    finale::{FinalePost, FinalePostError},
    report::{
        Attendance, Championship, ChampionshipEntry, DriverStats, Finisher, GroupReport,
        KindCounts, LinkEconomy, Livery, LoudestMinute, Mention, PartsSupplier, PersonReport,
        PlatformCount, PredictionResult, ReactedPost, ReplyPartner, ResharedLink, RoundCount,
        RoundResult, RoundSummary, Seat, Teammate, TopFile, WrappedReport,
    },
    season::{Season, Weekend},
    stats::Thresholds,
    verdict::{VerdictKey, VerdictStore},
};

use crate::{
    f1::{F1, ScheduledRace, StandingRow},
    telemetry::ErrorChain,
    wrapped::{
        aliases::Aliases,
        links::LinkFinder,
        stats::{LinkRow, Tally},
        store::WrappedStore,
    },
};
use chrono::{DateTime, Utc};
use jiff::tz::TimeZone;
use sqlx::SqlitePool;
use std::sync::Arc;
use teloxide::types::ChatId;
use thiserror::Error;
use tracing::warn;

#[derive(Debug, Error)]
pub enum WrappedError {
    #[error("Database error: {0}")]
    Database(#[from] sqlx::Error),

    #[error("Time zone error: {0}")]
    Time(#[from] jiff::Error),

    #[error("Season {0} is out of range")]
    SeasonOutOfRange(u32),

    #[error("Time is out of range")]
    TimeOutOfRange,
}

pub type Result<T> = std::result::Result<T, WrappedError>;

#[derive(Debug, Error)]
pub enum WrappedSetupError {
    #[error(transparent)]
    Aliases(#[from] AliasError),

    #[error("Failed to compile the link patterns: {0}")]
    Links(#[from] regex::Error),
}

/// Computes Wrapped reports in the chats' time zone.
#[derive(Debug, Clone)]
pub struct Wrapped {
    store: WrappedStore,
    aliases: Arc<Aliases>,
    links: LinkFinder,
    time_zone: TimeZone,
    thresholds: Thresholds,
}

impl Wrapped {
    /// # Errors
    ///
    /// Returns an error when the built-in driver aliases are invalid or a
    /// link pattern fails to compile.
    pub fn new(
        pool: SqlitePool,
        time_zone: TimeZone,
    ) -> std::result::Result<Self, WrappedSetupError> {
        Ok(Self {
            store: WrappedStore::new(pool),
            aliases: Arc::new(Aliases::builtin()?),
            links: LinkFinder::new()?,
            time_zone,
            thresholds: Thresholds::default(),
        })
    }

    /// The year of `now` in the chats' time zone.
    ///
    /// # Errors
    ///
    /// Returns an error when `now` is out of range.
    pub fn current_year(&self, now: DateTime<Utc>) -> Result<u32> {
        season::current_year(&self.time_zone, now)
    }

    /// The `year` season with its race weekends, as of `now`.
    ///
    /// # Errors
    ///
    /// Returns an error when a date is out of range.
    pub fn season(&self, year: u32, races: &[ScheduledRace], now: DateTime<Utc>) -> Result<Season> {
        Season::new(year, races, &self.time_zone, now)
    }

    /// The chat with the most recorded messages in `season`.
    ///
    /// # Errors
    ///
    /// Returns an error when the query fails.
    pub async fn busiest_chat(&self, season: &Season) -> Result<Option<ChatId>> {
        self.store.busiest_chat(season).await
    }

    /// Compute `chat_id`'s Wrapped for `season`, with `predictions`, the
    /// chat's prediction standings for the season, leader first.
    ///
    /// # Errors
    ///
    /// Returns an error when a query fails.
    pub async fn report(
        &self,
        chat_id: ChatId,
        season: &Season,
        predictions: &[StandingRow],
    ) -> Result<WrappedReport> {
        let mut tally = Tally::new(season, &self.aliases, self.thresholds);
        self.store.add_messages(chat_id, season, &mut tally).await?;
        for message in self.store.link_messages(chat_id, season).await? {
            tally.add_links(
                self.links
                    .find(&message.text)
                    .into_iter()
                    .map(|link| LinkRow {
                        sender_id: message.sender_id,
                        platform: link.platform,
                        key: link.key,
                        url: link.url,
                        created_at: message.created_at,
                    }),
            );
        }
        Ok(tally.finish(chat_id.0, self.time_zone_name(), predictions))
    }

    /// Compute the Wrapped of the chat with the most recorded messages in the
    /// `year` season, scheduled as `races`; `None` when the season has no
    /// recorded messages.
    ///
    /// Race predictions are optional in the report, so a failure to load them
    /// is logged and leaves them out.
    ///
    /// # Errors
    ///
    /// Returns an error when `year` is out of range or a query fails.
    pub async fn busiest_chat_report(
        &self,
        f1: &F1,
        year: u32,
        races: &[ScheduledRace],
        now: DateTime<Utc>,
    ) -> Result<Option<WrappedReport>> {
        let season = self.season(year, races, now)?;
        let Some(chat_id) = self.busiest_chat(&season).await? else {
            return Ok(None);
        };
        let predictions = f1
            .prediction_standings(chat_id, year, now)
            .await
            .unwrap_or_else(|err| {
                warn!(error = %ErrorChain(&err), "Failed to load race predictions for Wrapped");
                Vec::new()
            });
        self.report(chat_id, &season, &predictions).await.map(Some)
    }

    /// The report as plain text, for checking the numbers.
    pub fn preview(&self, report: &WrappedReport) -> String {
        preview::render(report, &self.time_zone)
    }

    fn time_zone_name(&self) -> &str {
        self.time_zone.iana_name().unwrap_or("UTC")
    }
}
