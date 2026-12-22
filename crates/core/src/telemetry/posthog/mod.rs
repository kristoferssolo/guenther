mod ai;
mod client;
pub mod logs;

pub use crate::telemetry::posthog::{
    ai::{AiGeneration, AiTrace, capture_generation},
    client::{Client, ErrorHandler, Event, distinct_id, identify_user, setup, shutdown},
};
