use thiserror::Error;

pub type Result<T> = std::result::Result<T, F1Error>;

#[derive(Debug, Error)]
pub enum F1Error {
    #[error("Failed to build the HTTP client: {0}")]
    BuildHttpClient(#[source] reqwest::Error),

    #[error("Failed to fetch the F1 schedule: {0}")]
    FetchSchedule(#[source] reqwest::Error),

    #[error("Failed to decode the F1 schedule: {0}")]
    DecodeSchedule(#[source] reqwest::Error),

    #[error("No upcoming F1 race was found")]
    MissingRace,

    #[error("No matching F1 sessions were found")]
    MissingSessions,

    #[error("Failed to fetch the F1 standings: {0}")]
    FetchStandings(#[source] reqwest::Error),

    #[error("Failed to decode the F1 standings: {0}")]
    DecodeStandings(#[source] reqwest::Error),

    #[error("No F1 standings were found")]
    MissingStandings,

    #[error("Failed to fetch the F1 drivers: {0}")]
    FetchDrivers(#[source] reqwest::Error),

    #[error("Failed to decode the F1 drivers: {0}")]
    DecodeDrivers(#[source] reqwest::Error),

    #[error("No F1 drivers were found for the current season")]
    MissingDrivers,

    #[error("Failed to fetch F1 race results: {0}")]
    FetchResults(#[source] reqwest::Error),

    #[error("Failed to decode F1 race results: {0}")]
    DecodeResults(#[source] reqwest::Error),

    #[error("Invalid F1 {field} `{raw}`")]
    InvalidRaceNumber { field: &'static str, raw: String },

    #[error("Invalid stored F1 {field} `{value}`")]
    InvalidStoredNumber { field: &'static str, value: i64 },

    #[error("Invalid stored F1 podium `{raw}`")]
    InvalidStoredPodium { raw: String },

    #[error("Telegram user id `{0}` does not fit in the database")]
    UserIdOutOfRange(u64),

    #[error("Database error: {0}")]
    Database(#[from] sqlx::Error),

    #[error("Failed to parse F1 session time `{raw}`")]
    ParseSessionTime {
        raw: String,
        #[source]
        source: chrono::ParseError,
    },
}
