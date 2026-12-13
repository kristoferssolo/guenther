use guenther_core::utils::UserIdOutOfRange;
use thiserror::Error;

pub type Result<T> = std::result::Result<T, F1Error>;

#[derive(Debug, Error)]
pub enum F1Error {
    #[error("Failed to build the HTTP client: {0}")]
    BuildHttpClient(#[source] reqwest::Error),

    #[error("Failed to fetch {resource}: {source}")]
    Fetch {
        resource: &'static str,
        #[source]
        source: reqwest::Error,
    },

    #[error("Failed to decode {resource}: {source}")]
    Decode {
        resource: &'static str,
        #[source]
        source: reqwest::Error,
    },

    #[error("No upcoming F1 race was found")]
    MissingRace,

    #[error("No matching F1 sessions were found")]
    MissingSessions,

    #[error("No F1 standings were found")]
    MissingStandings,

    #[error("No F1 drivers were found for the current season")]
    MissingDrivers,

    #[error("Invalid F1 {field} `{raw}`")]
    InvalidRaceNumber { field: &'static str, raw: String },

    #[error("Invalid stored F1 {field} `{value}`")]
    InvalidStoredNumber { field: &'static str, value: i64 },

    #[error("Invalid stored F1 podium `{raw}`")]
    InvalidStoredPodium { raw: String },

    #[error(transparent)]
    UserIdOutOfRange(#[from] UserIdOutOfRange),

    #[error("Database error: {0}")]
    Database(#[from] sqlx::Error),

    #[error("Failed to parse F1 session time `{raw}`")]
    ParseSessionTime {
        raw: String,
        #[source]
        source: chrono::ParseError,
    },
}
