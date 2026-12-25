//! Events sent to `PostHog` through its SDK's global client. Until [`setup`]
//! has run, or without a token, they are dropped.

use crate::{config::env_string, telemetry::ErrorChain};
use posthog::{ClientOptions, ClientOptionsBuilder, ErrorTrackingOptionsBuilder};
use std::{
    collections::{HashMap, HashSet},
    error::Error,
    sync::{Mutex, OnceLock, PoisonError},
    time::Duration,
};
use teloxide::types::User;
use tokio::time::timeout;
use tracing::warn;

pub use posthog::{Event, capture, capture_ai};

/// Telegram user ids already identified by this process
static IDENTIFIED: OnceLock<Mutex<HashSet<u64>>> = OnceLock::new();

/// Longest that [`shutdown`] waits for queued events
const SHUTDOWN_TIMEOUT_MS: u64 = 3_000;

/// Stable `PostHog` distinct id for a Telegram user: their numeric Telegram id.
///
/// Use it as the distinct id of every event reported on behalf of that user,
/// never a username or name.
#[must_use]
pub fn distinct_id(user: &User) -> String {
    user.id.0.to_string()
}

/// Attach the Telegram user's profile to their `PostHog` person.
///
/// Each user is identified once per process, and bots (including Telegram's
/// anonymous group admin) are skipped, so call it freely at the top of every
/// update handler.
pub fn identify_user(user: Option<&User>) {
    if let Some(event) = user.and_then(identify_event) {
        capture(event);
    }
}

/// The Rust SDK has no `identify`, so this is a `$identify` event whose `$set`
/// carries the person properties. Name, username and language live on the
/// person, never on event properties.
fn identify_event(user: &User) -> Option<Event> {
    if user.is_bot {
        return None;
    }
    let first_time = IDENTIFIED
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(user.id.0);
    if !first_time {
        return None;
    }
    let mut person = HashMap::from([("name", user.full_name())]);
    if let Some(username) = &user.username {
        person.insert("telegram_username", username.clone());
    }
    if let Some(language) = &user.language_code {
        person.insert("language_code", language.clone());
    }
    let mut event = Event::new("$identify", distinct_id(user).as_str());
    event.insert_prop("$set", person).ok()?;
    Some(event)
}

fn client_options(
    token: String,
    host: Option<String>,
) -> Result<ClientOptions, Box<dyn Error + Send + Sync>> {
    let errors = ErrorTrackingOptionsBuilder::default()
        .capture_panics(true)
        .build()?;
    let mut builder = ClientOptionsBuilder::default();
    builder
        .api_key(token)
        .shutdown_timeout_ms(SHUTDOWN_TIMEOUT_MS)
        .error_tracking(errors);
    if let Some(host) = host {
        builder.host(host);
    }
    Ok(builder.build()?)
}

/// Start the global `PostHog` client from `POSTHOG_PROJECT_TOKEN` and
/// `POSTHOG_HOST`.
///
/// Its process-wide panic hook reports a panic anywhere, including inside
/// spawned tasks, as an `$exception` before the previous hook runs.
///
/// A missing token or a failure is only logged and never stops the bot;
/// outside production a missing token is a warning. Call it once at startup.
pub async fn setup() {
    let Some(token) = env_string("POSTHOG_PROJECT_TOKEN") else {
        if cfg!(debug_assertions) || env_string("APP_ENV").as_deref() != Some("production") {
            warn!("POSTHOG_PROJECT_TOKEN is not set, so nothing is sent to PostHog");
        }
        return;
    };
    match client_options(token, env_string("POSTHOG_HOST")) {
        Ok(options) => {
            if let Err(err) = posthog::init_global(options).await {
                warn!(error = %ErrorChain(&err), "Failed to start the PostHog client");
            }
        }
        Err(err) => warn!(error = %ErrorChain(&*err), "Failed to configure the PostHog client"),
    }
}

/// Deliver queued events and stop the client. Call it once at shutdown.
pub async fn shutdown() {
    // The SDK's own limit does not cover a request that is already in flight
    let limit = Duration::from_millis(SHUTDOWN_TIMEOUT_MS);
    if timeout(limit, posthog::shutdown()).await.is_err() {
        warn!("Timed out delivering queued PostHog events");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use claims::{assert_none, assert_some, assert_some_eq};
    use serde_json::json;
    use teloxide::types::UserId;

    #[test]
    fn people_are_identified_once_and_bots_never() {
        let member = User {
            id: UserId(900_002),
            is_bot: false,
            first_name: "Guenther".to_owned(),
            last_name: Some("Steiner".to_owned()),
            username: Some("guenther".to_owned()),
            language_code: Some("en".to_owned()),
            is_premium: false,
            added_to_attachment_menu: false,
        };
        let bot = User {
            id: UserId(900_001),
            is_bot: true,
            ..member.clone()
        };

        assert_none!(identify_event(&bot));
        let event = assert_some!(identify_event(&member));
        assert_none!(identify_event(&member));

        assert_eq!(event.event_name(), "$identify");
        assert_eq!(event.distinct_id(), "900002");
        assert_some_eq!(
            event.properties().get("$set"),
            &json!({
                "name": "Guenther Steiner",
                "telegram_username": "guenther",
                "language_code": "en",
            })
        );
    }
}
