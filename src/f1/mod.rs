mod error;
mod predictions;
mod schedule;
mod standings;

use crate::{
    config::F1Config,
    f1::{error::Result, predictions::RacePredictions},
};
use chrono::{DateTime, Utc};
use reqwest::Client;
use sqlx::SqlitePool;
use teloxide::types::ChatId;

pub use crate::f1::error::F1Error;
pub use crate::f1::predictions::{PredictionUser, StandingRow};
pub use crate::f1::schedule::{ScheduleView, ScheduledRace};

/// Fetches and formats Formula 1 data using one reusable HTTP client
#[derive(Debug, Clone)]
pub struct F1 {
    http: Client,
    config: F1Config,
    predictions: RacePredictions,
}

impl F1 {
    /// Build the Formula 1 client
    ///
    /// # Errors
    ///
    /// Returns an error if the HTTP client cannot be built.
    pub fn new(config: F1Config, pool: SqlitePool) -> Result<Self> {
        let http = Client::builder()
            .build()
            .map_err(F1Error::BuildHttpClient)?;
        Ok(Self {
            http,
            config,
            predictions: RacePredictions::new(pool, config.utc_offset),
        })
    }

    /// Fetch and format the requested sessions from the next race weekend
    ///
    /// # Errors
    ///
    /// Returns an error for failed requests, missing races, or invalid session data.
    pub async fn schedule(&self, view: ScheduleView) -> Result<String> {
        schedule::next_race_message(&self.http, view, self.config.utc_offset).await
    }

    /// Fetch and format the countdown to the next race-weekend session
    ///
    /// # Errors
    ///
    /// Returns an error for failed requests, missing races, or invalid session data.
    pub async fn countdown(&self) -> Result<String> {
        schedule::countdown_message(&self.http, self.config.utc_offset).await
    }

    /// Fetch and format the current driver and constructor standings
    ///
    /// # Errors
    ///
    /// Returns an error if either request fails or either standings list is empty.
    pub async fn standings(&self) -> Result<String> {
        standings::standings_message(&self.http).await
    }

    /// Fetch every race of `season` with its scheduled start time, in round order
    ///
    /// # Errors
    ///
    /// Returns an error if the request fails or any race's metadata cannot be parsed.
    pub async fn season_races(&self, season: u32) -> Result<Vec<ScheduledRace>> {
        schedule::season_races(&self.http, season).await
    }

    /// Set, replace, or inspect a user's podium prediction for the next race
    ///
    /// # Errors
    ///
    /// Returns an error if Jolpica or SQLite fails.
    pub async fn predict(
        &self,
        chat_id: ChatId,
        user: &PredictionUser,
        input: &str,
        now: DateTime<Utc>,
    ) -> Result<String> {
        self.predictions
            .predict(&self.http, chat_id, user, input, now)
            .await
    }

    /// Fetch any newly available race results and format this chat's prediction standings
    ///
    /// # Errors
    ///
    /// Returns an error if Jolpica or SQLite fails.
    pub async fn predictions(&self, chat_id: ChatId, now: DateTime<Utc>) -> Result<Vec<String>> {
        self.predictions.standings(&self.http, chat_id, now).await
    }

    /// Fetch any newly available race results and rank this chat's predictions for `season`
    ///
    /// # Errors
    ///
    /// Returns an error if Jolpica or SQLite fails.
    pub async fn prediction_standings(
        &self,
        chat_id: ChatId,
        season: u32,
        now: DateTime<Utc>,
    ) -> Result<Vec<StandingRow>> {
        self.predictions
            .season_standings(&self.http, chat_id, season, now)
            .await
    }
}
