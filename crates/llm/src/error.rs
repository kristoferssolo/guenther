use crate::prompt_store::PromptError;
use guenther_core::ffmpeg::FfmpegError;
use reqwest::StatusCode;
use std::io;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum LlmError {
    #[error("OpenRouter request failed: {0}")]
    Http(#[from] reqwest::Error),

    #[error("OpenRouter returned {status}: {message}")]
    Api { status: StatusCode, message: String },

    #[error("OpenRouter provider error: {0}")]
    Provider(String),

    #[error("OpenRouter response contained no text")]
    EmptyResponse,

    #[error("Model output was cut off at the token limit")]
    Truncated,

    #[error("Model output contains no note changes")]
    UnusableNotes,

    #[error("Model output is not a usable caption: {0}")]
    UnusableCaption(String),

    #[error("Model verdict states a figure: {0}")]
    UnusableVerdict(String),

    #[error("I/O error while preparing media: {0}")]
    Io(#[from] io::Error),

    #[error("Failed to extract a frame: {0}")]
    Ffmpeg(#[from] FfmpegError),

    #[error("Unsupported media type `{0}` for the model")]
    UnsupportedMedia(String),

    #[error("Failed to load the system prompts: {0}")]
    Prompt(#[from] PromptError),
}

pub type Result<T> = std::result::Result<T, LlmError>;
