use guenther_core::{telegram_file::TelegramFileError, utils::UserIdOutOfRange};
use std::fmt;
use thiserror::Error;
use tokio::task::JoinError;

pub type Result<T> = std::result::Result<T, BingoError>;

#[derive(Debug, Error)]
pub enum BingoError {
    #[error("Database error: {0}")]
    Database(#[from] sqlx::Error),

    #[error("Telegram request failed: {0}")]
    Telegram(#[from] teloxide::RequestError),

    #[error("Telegram file download failed: {0}")]
    Download(#[from] TelegramFileError),

    #[error("Card image encoding failed: {0}")]
    Image(#[from] image::ImageError),

    #[error("Card image render task failed: {0}")]
    RenderTask(#[from] JoinError),

    #[error("Invalid bingo card layout: {0}")]
    InvalidCardLayout(String),

    #[error("{0}")]
    InvalidCommand(String),

    #[error("{0}")]
    NotFound(String),

    #[error("{0}")]
    Conflict(String),

    #[error("Only chat administrators can perform this action")]
    PermissionDenied,

    #[error("Only the card owner or a chat administrator can mark this card")]
    NotCardOwner,

    #[error("This game is not active, so its cards cannot be marked")]
    GameNotActive,

    #[error("The center cell is marked automatically and cannot be changed")]
    FreeCell,

    #[error(transparent)]
    UserIdOutOfRange(#[from] UserIdOutOfRange),

    #[error("Database contains invalid {field} `{value}`")]
    InvalidStored { field: &'static str, value: String },
}

impl BingoError {
    pub const fn is_user_facing(&self) -> bool {
        matches!(
            self,
            Self::InvalidCommand(_)
                | Self::NotFound(_)
                | Self::Conflict(_)
                | Self::PermissionDenied
                | Self::NotCardOwner
                | Self::GameNotActive
                | Self::FreeCell
                | Self::UserIdOutOfRange(_)
        )
    }

    pub fn invalid_stored(field: &'static str, value: &(impl fmt::Display + ?Sized)) -> Self {
        Self::InvalidStored {
            field,
            value: value.to_string(),
        }
    }
}
