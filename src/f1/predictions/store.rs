use crate::{
    db,
    f1::{
        error::{F1Error, Result},
        predictions::{
            api::RaceResult,
            scoring::{Podium, ScoredRecord},
        },
    },
};
use chrono::{DateTime, Utc};
use sqlx::SqlitePool;
use teloxide::types::ChatId;

/// Whether saving a pick created a new row or replaced an existing pick
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaveOutcome {
    Created,
    Replaced,
}

/// Parameters for storing or replacing one user's race prediction
#[derive(Debug, Clone, Copy)]
pub struct NewPrediction<'a> {
    pub chat_id: ChatId,
    pub season: u32,
    pub round: u32,
    pub user_id: i64,
    pub user_name: &'a str,
    pub podium: &'a Podium,
    pub submitted_at: DateTime<Utc>,
}

/// SQLite store for race predictions and cached race podium results
#[derive(Debug, Clone)]
pub struct PredictionStore {
    pool: SqlitePool,
}

impl PredictionStore {
    pub const fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    /// Insert or replace a user's podium prediction for one race in one chat
    ///
    /// Uses write-first statements so SQLite WAL connections acquire the write
    /// lock directly instead of upgrading a deferred read snapshot.
    ///
    /// # Errors
    ///
    /// Returns an error if the database write fails.
    pub async fn save_pick(&self, pick: &NewPrediction<'_>) -> Result<SaveOutcome> {
        let chat_id = pick.chat_id.0;
        let season = i64::from(pick.season);
        let round = i64::from(pick.round);
        let p1 = pick.podium.p1();
        let p2 = pick.podium.p2();
        let p3 = pick.podium.p3();
        let submitted_at = db::timestamp(pick.submitted_at);

        let inserted = sqlx::query!(
            r#"
            INSERT INTO
                race_predictions (
                    chat_id,
                    season,
                    round,
                    user_id,
                    user_name,
                    p1,
                    p2,
                    p3,
                    submitted_at
                )
            VALUES
                (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9) ON CONFLICT (chat_id, season, round, user_id) DO NOTHING
            "#,
            chat_id,
            season,
            round,
            pick.user_id,
            pick.user_name,
            p1,
            p2,
            p3,
            submitted_at,
        )
        .execute(&self.pool)
        .await?;

        if inserted.rows_affected() > 0 {
            return Ok(SaveOutcome::Created);
        }

        sqlx::query!(
            r#"
            UPDATE
                race_predictions
            SET
                user_name = ?5,
                p1 = ?6,
                p2 = ?7,
                p3 = ?8,
                submitted_at = ?9
            WHERE
                chat_id = ?1
                AND season = ?2
                AND round = ?3
                AND user_id = ?4
            "#,
            chat_id,
            season,
            round,
            pick.user_id,
            pick.user_name,
            p1,
            p2,
            p3,
            submitted_at,
        )
        .execute(&self.pool)
        .await?;

        Ok(SaveOutcome::Replaced)
    }

    /// Look up one user's saved podium prediction for a specific race
    ///
    /// # Errors
    ///
    /// Returns an error if the query fails or the stored podium is malformed.
    pub async fn find_pick(
        &self,
        chat_id: ChatId,
        season: u32,
        round: u32,
        user_id: i64,
    ) -> Result<Option<Podium>> {
        let chat_id = chat_id.0;
        let season = i64::from(season);
        let round = i64::from(round);

        let row = sqlx::query!(
            r#"
            SELECT
                p1,
                p2,
                p3
            FROM
                race_predictions
            WHERE
                chat_id = ?1
                AND season = ?2
                AND round = ?3
                AND user_id = ?4
            "#,
            chat_id,
            season,
            round,
            user_id,
        )
        .fetch_optional(&self.pool)
        .await?;

        row.map(|row| decode_podium(&row.p1, &row.p2, &row.p3))
            .transpose()
    }

    /// Return the latest season that has predictions in `chat_id`
    ///
    /// # Errors
    ///
    /// Returns an error if the query fails or the stored season is invalid.
    pub async fn latest_season(&self, chat_id: ChatId) -> Result<Option<u32>> {
        let chat_id = chat_id.0;
        let season = sqlx::query_scalar!(
            r#"
            SELECT
                MAX(season) AS "season: i64"
            FROM
                race_predictions
            WHERE
                chat_id = ?1
            "#,
            chat_id,
        )
        .fetch_one(&self.pool)
        .await?;

        season.map(|value| decode_u32("season", value)).transpose()
    }

    /// Return every predicted `(season, round)` in `chat_id` that lacks a cached result
    ///
    /// # Errors
    ///
    /// Returns an error if the query fails or a stored season or round number is invalid.
    pub async fn unscored_races(&self, chat_id: ChatId) -> Result<Vec<(u32, u32)>> {
        let chat_id = chat_id.0;

        let rows = sqlx::query!(
            r#"
            SELECT
                DISTINCT p.season,
                p.round
            FROM
                race_predictions AS p
                LEFT JOIN race_results AS r ON r.season = p.season
                AND r.round = p.round
            WHERE
                p.chat_id = ?1
                AND r.round IS NULL
            ORDER BY
                p.season ASC,
                p.round ASC
            "#,
            chat_id,
        )
        .fetch_all(&self.pool)
        .await?;

        rows.into_iter()
            .map(|row| {
                Ok((
                    decode_u32("season", row.season)?,
                    decode_u32("round", row.round)?,
                ))
            })
            .collect()
    }

    /// Cache an official race podium so standings do not refetch completed rounds
    ///
    /// # Errors
    ///
    /// Returns an error if the insert fails.
    pub async fn save_result(&self, result: &RaceResult, fetched_at: DateTime<Utc>) -> Result<()> {
        let season = i64::from(result.season);
        let round = i64::from(result.round);
        let p1 = result.podium.p1();
        let p2 = result.podium.p2();
        let p3 = result.podium.p3();
        let fetched_at = db::timestamp(fetched_at);

        sqlx::query!(
            r#"
            INSERT INTO
                race_results (
                    season,
                    round,
                    race_name,
                    p1,
                    p2,
                    p3,
                    fetched_at
                )
            VALUES
                (?1, ?2, ?3, ?4, ?5, ?6, ?7) ON CONFLICT (season, round) DO NOTHING
            "#,
            season,
            round,
            result.race_name,
            p1,
            p2,
            p3,
            fetched_at,
        )
        .execute(&self.pool)
        .await?;

        Ok(())
    }

    /// Load every prediction for `chat_id` and `season` that has a cached race result
    ///
    /// # Errors
    ///
    /// Returns an error if the query fails or any stored row is malformed.
    pub async fn scored_records(&self, chat_id: ChatId, season: u32) -> Result<Vec<ScoredRecord>> {
        let chat_id = chat_id.0;
        let season = i64::from(season);

        let rows = sqlx::query!(
            r#"
            SELECT
                p.round,
                p.user_id,
                p.user_name,
                p.p1 AS pick_p1,
                p.p2 AS pick_p2,
                p.p3 AS pick_p3,
                r.race_name,
                r.p1 AS result_p1,
                r.p2 AS result_p2,
                r.p3 AS result_p3
            FROM
                race_predictions AS p
                INNER JOIN race_results AS r ON r.season = p.season
                AND r.round = p.round
            WHERE
                p.chat_id = ?1
                AND p.season = ?2
            ORDER BY
                p.round ASC,
                p.submitted_at ASC
            "#,
            chat_id,
            season,
        )
        .fetch_all(&self.pool)
        .await?;

        rows.into_iter()
            .map(|row| {
                Ok(ScoredRecord {
                    round: decode_u32("round", row.round)?,
                    race_name: row.race_name,
                    user_id: row.user_id,
                    user_name: row.user_name,
                    pick: decode_podium(&row.pick_p1, &row.pick_p2, &row.pick_p3)?,
                    result: decode_podium(&row.result_p1, &row.result_p2, &row.result_p3)?,
                })
            })
            .collect()
    }
}

fn decode_u32(field: &'static str, value: i64) -> Result<u32> {
    u32::try_from(value)
        .ok()
        .filter(|&number| number > 0)
        .ok_or(F1Error::InvalidStoredNumber { field, value })
}

fn decode_podium(p1: &str, p2: &str, p3: &str) -> Result<Podium> {
    Podium::new(p1, p2, p3).map_err(|_| F1Error::InvalidStoredPodium {
        raw: format!("{p1} {p2} {p3}"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::f1::predictions::scoring::build_standings;
    use chrono::TimeZone;
    use claims::{assert_none, assert_ok, assert_ok_eq, assert_some_eq};

    const CHAT_A: ChatId = ChatId(-100);
    const CHAT_B: ChatId = ChatId(-200);

    async fn store() -> PredictionStore {
        PredictionStore::new(assert_ok!(db::connect("sqlite::memory:").await))
    }

    fn podium(p1: &str, p2: &str, p3: &str) -> Podium {
        assert_ok!(Podium::new(p1, p2, p3))
    }

    fn at(hour: u32) -> DateTime<Utc> {
        assert_ok!(
            Utc.with_ymd_and_hms(2026, 6, 28, hour, 0, 0)
                .single()
                .ok_or(())
        )
    }

    #[tokio::test]
    async fn saves_and_replaces_a_pick_for_the_same_user_and_race() {
        let store = store().await;
        let first = podium("VER", "NOR", "LEC");
        let updated = podium("NOR", "VER", "PIA");

        assert_ok_eq!(
            store
                .save_pick(&NewPrediction {
                    chat_id: CHAT_A,
                    season: 2026,
                    round: 10,
                    user_id: 1,
                    user_name: "Alice",
                    podium: &first,
                    submitted_at: at(10),
                })
                .await,
            SaveOutcome::Created
        );
        assert_some_eq!(
            assert_ok!(store.find_pick(CHAT_A, 2026, 10, 1).await),
            first
        );

        assert_ok_eq!(
            store
                .save_pick(&NewPrediction {
                    chat_id: CHAT_A,
                    season: 2026,
                    round: 10,
                    user_id: 1,
                    user_name: "Alice Renamed",
                    podium: &updated,
                    submitted_at: at(11),
                })
                .await,
            SaveOutcome::Replaced
        );
        assert_some_eq!(
            assert_ok!(store.find_pick(CHAT_A, 2026, 10, 1).await),
            updated
        );
        assert_none!(assert_ok!(store.find_pick(CHAT_B, 2026, 10, 1).await));
    }

    #[tokio::test]
    async fn caches_race_results_and_isolates_standings_per_chat() {
        let store = store().await;
        let alice_pick = podium("VER", "NOR", "LEC");
        let bob_pick = podium("PIA", "RUS", "HAM");
        let result = RaceResult {
            season: 2026,
            round: 10,
            race_name: "Austrian Grand Prix".to_owned(),
            podium: podium("VER", "NOR", "LEC"),
        };

        assert_ok!(
            store
                .save_pick(&NewPrediction {
                    chat_id: CHAT_A,
                    season: 2026,
                    round: 10,
                    user_id: 1,
                    user_name: "Alice",
                    podium: &alice_pick,
                    submitted_at: at(10),
                })
                .await
        );
        assert_ok!(
            store
                .save_pick(&NewPrediction {
                    chat_id: CHAT_B,
                    season: 2026,
                    round: 10,
                    user_id: 2,
                    user_name: "Bob",
                    podium: &bob_pick,
                    submitted_at: at(10),
                })
                .await
        );

        assert_ok_eq!(store.unscored_races(CHAT_A).await, vec![(2026, 10)]);
        assert_ok!(store.save_result(&result, at(16)).await);
        assert_ok_eq!(store.unscored_races(CHAT_A).await, Vec::<(u32, u32)>::new());
        assert_ok_eq!(store.unscored_races(CHAT_B).await, Vec::<(u32, u32)>::new());

        let chat_a = build_standings(2026, &assert_ok!(store.scored_records(CHAT_A, 2026).await));
        let chat_b = build_standings(2026, &assert_ok!(store.scored_records(CHAT_B, 2026).await));

        assert_eq!(chat_a.standings.len(), 1);
        assert_eq!(
            chat_a.standings.first().map(|row| row.user_name.as_str()),
            Some("Alice")
        );
        assert_eq!(chat_a.standings.first().map(|row| row.points), Some(9));

        assert_eq!(chat_b.standings.len(), 1);
        assert_eq!(
            chat_b.standings.first().map(|row| row.user_name.as_str()),
            Some("Bob")
        );
        assert_eq!(chat_b.standings.first().map(|row| row.points), Some(0));
    }

    #[tokio::test]
    async fn unscored_races_retains_previous_season_after_rollover() {
        let store = store().await;
        let pick = podium("VER", "NOR", "LEC");
        for (season, round, hour) in [(2026, 24, 10), (2027, 1, 11)] {
            assert_ok!(
                store
                    .save_pick(&NewPrediction {
                        chat_id: CHAT_A,
                        season,
                        round,
                        user_id: 1,
                        user_name: "Alice",
                        podium: &pick,
                        submitted_at: at(hour),
                    })
                    .await
            );
        }

        assert_ok_eq!(store.latest_season(CHAT_A).await, Some(2027));
        assert_ok_eq!(
            store.unscored_races(CHAT_A).await,
            vec![(2026, 24), (2027, 1)]
        );
    }

    #[tokio::test]
    async fn concurrent_save_pick_on_wal_database_succeeds() {
        let dir = assert_ok!(tempfile::tempdir());
        let url = format!(
            "sqlite://{}",
            dir.path().join("predictions.sqlite3").display()
        );
        let store = PredictionStore::new(assert_ok!(db::connect(&url).await));
        let pick = podium("VER", "NOR", "LEC");

        let tasks: Vec<_> = (1_i64..=12)
            .map(|id| {
                let (store, pick) = (store.clone(), pick.clone());
                tokio::spawn(async move {
                    store
                        .save_pick(&NewPrediction {
                            chat_id: ChatId(-id),
                            season: 2026,
                            round: 10,
                            user_id: id,
                            user_name: "Player",
                            podium: &pick,
                            submitted_at: at(10),
                        })
                        .await
                })
            })
            .collect();

        for task in tasks {
            assert_ok_eq!(assert_ok!(task.await), SaveOutcome::Created);
        }
    }
}
