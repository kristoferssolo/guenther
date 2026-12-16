mod error;
mod predictions;
mod schedule;
mod standings;

use crate::{error::Result, predictions::PredictionStore};
use chrono::{DateTime, Datelike, Utc};
use guenther_core::config::F1Config;
use reqwest::Client;
use serde::Deserialize;
use sqlx::SqlitePool;
use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};
use teloxide::types::ChatId;
use tokio::sync::RwLock;

const HTTP_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const HTTP_TIMEOUT: Duration = Duration::from_secs(15);
const CURRENT_SEASON_CACHE_TTL: Duration = Duration::from_secs(3_600);

pub use crate::error::F1Error;
pub use crate::predictions::{PredictionUser, StandingRow};
pub use crate::schedule::{ScheduleView, ScheduledRace};

pub(crate) const API_BASE_URL: &str = "https://api.jolpi.ca/ergast/f1";

/// Shared outer envelope for Jolpica Ergast JSON responses.
#[derive(Debug, Deserialize)]
pub(crate) struct JolpicaResponse<T> {
    #[serde(rename = "MRData")]
    pub(crate) mr_data: T,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub(crate) struct RaceTableData<T> {
    pub(crate) race_table: RaceTable<T>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub(crate) struct RaceTable<T> {
    pub(crate) races: Vec<T>,
}

pub(crate) async fn fetch_jolpica<T>(
    client: &Client,
    url: &str,
    resource: &'static str,
) -> Result<T>
where
    T: for<'de> Deserialize<'de>,
{
    client
        .get(url)
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|source| F1Error::Fetch { resource, source })?
        .json::<JolpicaResponse<T>>()
        .await
        .map(|response| response.mr_data)
        .map_err(|source| F1Error::Decode { resource, source })
}

pub(crate) async fn fetch_races<T>(
    client: &Client,
    url: &str,
    resource: &'static str,
) -> Result<Vec<T>>
where
    T: for<'de> Deserialize<'de>,
{
    Ok(fetch_jolpica::<RaceTableData<T>>(client, url, resource)
        .await?
        .race_table
        .races)
}

pub(crate) const fn position_medal(position: usize) -> &'static str {
    match position {
        1 => "🥇 ",
        2 => "🥈 ",
        3 => "🥉 ",
        _ => "",
    }
}

#[derive(Debug, Clone)]
struct CachedSeason {
    races: Vec<ScheduledRace>,
    fetched_at: Instant,
}

/// Fetches and formats Formula 1 data using one reusable HTTP client
#[derive(Debug, Clone)]
pub struct F1 {
    http: Client,
    config: F1Config,
    predictions: PredictionStore,
    schedule_cache: Arc<RwLock<HashMap<u32, CachedSeason>>>,
}

impl F1 {
    /// Build the Formula 1 client
    ///
    /// # Errors
    ///
    /// Returns an error if the HTTP client cannot be built.
    pub fn new(config: F1Config, pool: SqlitePool) -> Result<Self> {
        let http = Client::builder()
            .connect_timeout(HTTP_CONNECT_TIMEOUT)
            .timeout(HTTP_TIMEOUT)
            .build()
            .map_err(F1Error::BuildHttpClient)?;
        Ok(Self {
            http,
            config,
            predictions: PredictionStore::new(pool),
            schedule_cache: Arc::default(),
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

    /// Fetch every race of `season` with its scheduled start time, in round order.
    ///
    /// Completed past seasons stay cached in memory; the current or future
    /// season refreshes after an hour.
    ///
    /// # Errors
    ///
    /// Returns an error if the request fails or any race's metadata cannot be parsed.
    pub async fn season_races(&self, season: u32) -> Result<Vec<ScheduledRace>> {
        let current_year = u32::try_from(Utc::now().year()).unwrap_or(0);
        let is_past = season < current_year;
        {
            let cache = self.schedule_cache.read().await;
            if let Some(entry) = cache.get(&season)
                && (is_past || entry.fetched_at.elapsed() < CURRENT_SEASON_CACHE_TTL)
            {
                return Ok(entry.races.clone());
            }
        }
        let races = schedule::season_races(&self.http, season).await?;
        self.schedule_cache.write().await.insert(
            season,
            CachedSeason {
                races: races.clone(),
                fetched_at: Instant::now(),
            },
        );
        Ok(races)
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
        predictions::predict(
            &self.predictions,
            &self.http,
            self.config.utc_offset,
            chat_id,
            user,
            input,
            now,
        )
        .await
    }

    /// Fetch any newly available race results and format this chat's prediction standings
    ///
    /// # Errors
    ///
    /// Returns an error if Jolpica or SQLite fails.
    pub async fn predictions(&self, chat_id: ChatId, now: DateTime<Utc>) -> Result<Vec<String>> {
        predictions::standings(&self.predictions, &self.http, chat_id, now).await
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
        predictions::season_standings(&self.predictions, &self.http, chat_id, season, now).await
    }
}
