use chrono::{DateTime, NaiveDate, NaiveDateTime, Utc};
use sqlx::{
    SqlitePool,
    sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous},
};
use std::{path::Path, str::FromStr, time::Duration};
use thiserror::Error;

pub const DEFAULT_DATABASE_URL: &str = "sqlite://data/bingo.sqlite3";

const TIMESTAMP_FORMAT: &str = "%Y-%m-%d %H:%M:%S";

#[derive(Debug, Error)]
pub enum DbError {
    #[error("Database error: {0}")]
    Database(#[from] sqlx::Error),

    #[error("Database migration failed: {0}")]
    Migration(#[from] sqlx::migrate::MigrateError),

    #[error("Filesystem error: {0}")]
    Io(#[from] std::io::Error),
}

pub type Result<T> = std::result::Result<T, DbError>;

/// Connect to the SQLite database and apply all embedded migrations.
///
/// The parent directory of the database file is created if missing, so the
/// default `sqlite://data/bingo.sqlite3` URL works on a fresh checkout.
///
/// # Errors
///
/// Returns an error when the database cannot be opened or migrated.
pub async fn connect(database_url: &str) -> Result<SqlitePool> {
    create_database_parent(database_url).await?;
    let options = SqliteConnectOptions::from_str(database_url)?
        .create_if_missing(true)
        .foreign_keys(true)
        .journal_mode(SqliteJournalMode::Wal)
        .synchronous(SqliteSynchronous::Normal)
        .busy_timeout(Duration::from_secs(5));
    let max_connections = if database_url.contains(":memory:") {
        1
    } else {
        5
    };
    let pool = SqlitePoolOptions::new()
        .max_connections(max_connections)
        .connect_with(options)
        .await?;
    sqlx::migrate!("../../migrations").run(&pool).await?;
    Ok(pool)
}

/// Format `time` like SQLite's `CURRENT_TIMESTAMP`, so text comparisons of
/// stored timestamps order by time.
pub fn timestamp(time: DateTime<Utc>) -> String {
    time.format(TIMESTAMP_FORMAT).to_string()
}

/// Parse a timestamp stored by [`timestamp`], or `None` when it is malformed.
pub fn parse_timestamp(stored: &str) -> Option<DateTime<Utc>> {
    parse_standard_timestamp(stored.as_bytes()).or_else(|| {
        NaiveDateTime::parse_from_str(stored, TIMESTAMP_FORMAT)
            .ok()
            .map(|time| time.and_utc())
    })
}

/// Avoid interpreting the format string on every row of a season report.
/// Chrono still handles other accepted forms, including leap seconds.
fn parse_standard_timestamp(bytes: &[u8]) -> Option<DateTime<Utc>> {
    let bytes: &[u8; 19] = bytes.try_into().ok()?;
    if [bytes[4], bytes[7], bytes[10], bytes[13], bytes[16]] != *b"-- ::" {
        return None;
    }
    let digits = |field: &[u8]| {
        field.iter().try_fold(0_u32, |value, &byte| {
            let digit = char::from(byte).to_digit(10)?;
            Some(value.saturating_mul(10).saturating_add(digit))
        })
    };
    let year = i32::try_from(digits(&bytes[..4])?).ok()?;
    let date = NaiveDate::from_ymd_opt(year, digits(&bytes[5..7])?, digits(&bytes[8..10])?)?;
    let time = date.and_hms_opt(
        digits(&bytes[11..13])?,
        digits(&bytes[14..16])?,
        digits(&bytes[17..])?,
    )?;
    Some(time.and_utc())
}

async fn create_database_parent(database_url: &str) -> Result<()> {
    let Some(path) = database_url.strip_prefix("sqlite://") else {
        return Ok(());
    };
    if path == ":memory:" || path.starts_with("file:") {
        return Ok(());
    }
    let path = Path::new(path.split('?').next().unwrap_or(path));
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        tokio::fs::create_dir_all(parent).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use claims::assert_some;

    #[test]
    fn parse_timestamp_matches_chrono_across_valid_and_invalid_inputs() {
        for sample in [
            "2026-03-08 14:00:00",
            "2024-02-29 23:59:59",
            "1970-01-01 00:00:00",
            "2016-12-31 23:59:60",
            "+10000-01-01 00:00:00",
            "2026-01-01 12:3x:56",
            "2026-01-01 12:34:5!",
            "2026-00-01 00:00:00",
            "2026-02-29 12:00:00",
            "2026-13-01 00:00:00",
            "2026-01-01 24:00:00",
            "2026-01-01T00:00:00",
            "2026-1-1 0:0:0",
            "",
            "not-a-timestamp",
        ] {
            let expected = NaiveDateTime::parse_from_str(sample, TIMESTAMP_FORMAT)
                .ok()
                .map(|time| time.and_utc());
            assert_eq!(parse_timestamp(sample), expected, "sample: {sample:?}");
        }

        let sample = assert_some!(parse_timestamp("2026-06-28 13:05:09"));
        assert_eq!(timestamp(sample), "2026-06-28 13:05:09");
    }
}
