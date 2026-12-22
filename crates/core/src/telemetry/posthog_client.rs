use crate::{
    config::env_string,
    telemetry::{ErrorChain, shutdown_posthog_logs},
};
use posthog::{
    CaptureExceptionOptions, Client, ClientOptions, ClientOptionsBuilder,
    ErrorTrackingOptionsBuilder, Event,
};
use std::{
    collections::{HashMap, HashSet},
    error::Error,
    pin::Pin,
    sync::{Arc, Mutex, OnceLock, PoisonError},
    time::Duration,
};
use teloxide::{
    error_handlers::{ErrorHandler, LoggingErrorHandler},
    types::User,
};
use tracing::warn;

pub use posthog::Client as PostHogClient;

/// Telegram user ids already identified by this process
static IDENTIFIED: OnceLock<Mutex<HashSet<u64>>> = OnceLock::new();

/// Shutdown drain budget shared across the `PostHog` clients
const SHUTDOWN_TIMEOUT_MS: u64 = 3_000;

/// Stable `PostHog` distinct id for a Telegram user: their numeric Telegram id.
///
/// Use it as the distinct id of every event and exception reported on behalf
/// of that user, never a username or name.
#[must_use]
pub fn distinct_id(user: &User) -> String {
    user.id.0.to_string()
}

/// Attach the Telegram user's profile to their `PostHog` person.
///
/// The Rust SDK has no `identify`, so this captures a `$identify` event whose
/// `$set` carries the person properties. Name, username and language live on
/// the person, never on event properties. Each user is identified once per
/// process, and bots (including Telegram's anonymous group admin) are skipped,
/// so call it freely at the top of every update handler.
pub fn identify_user(client: &Client, user: &User) {
    if user.is_bot {
        return;
    }
    let first_time = IDENTIFIED
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(user.id.0);
    if !first_time {
        return;
    }
    let mut person = HashMap::from([("name", user.full_name())]);
    if let Some(username) = &user.username {
        person.insert("telegram_username", username.clone());
    }
    if let Some(language) = &user.language_code {
        person.insert("language_code", language.clone());
    }
    let mut event = Event::new("$identify", distinct_id(user).as_str());
    if event.insert_prop("$set", person).is_ok() {
        client.capture(event);
    }
}

fn build_client_options(
    token: &str,
    host: Option<&str>,
    capture_panics: bool,
) -> Result<ClientOptions, Box<dyn Error + Send + Sync>> {
    let mut builder = ClientOptionsBuilder::default();
    builder
        .api_key(token.to_owned())
        .shutdown_timeout_ms(SHUTDOWN_TIMEOUT_MS);
    if let Some(host) = host {
        builder.host(host);
    }
    if capture_panics {
        let errors = ErrorTrackingOptionsBuilder::default()
            .capture_panics(true)
            .build()?;
        builder.error_tracking(errors);
    }
    Ok(builder.build()?)
}

/// Install `PostHog`'s process-wide panic hook, so a panic anywhere (including
/// inside spawned tasks) is reported as an `$exception` before the previous
/// hook runs. Failures are logged and never stop the bot.
async fn setup_panic_capture(token: &str, host: Option<&str>) {
    match build_client_options(token, host, true) {
        Ok(options) => {
            if let Err(err) = posthog::init_global(options).await {
                warn!(error = %ErrorChain(&err), "Failed to install the PostHog panic hook");
            }
        }
        Err(err) => {
            warn!(error = %ErrorChain(&*err), "Failed to configure PostHog panic capture");
        }
    }
}

/// Build the process-wide `PostHog` client from `POSTHOG_PROJECT_TOKEN` and
/// `POSTHOG_HOST`, and install the panic hook that reports panics.
///
/// Returns `None` when the token is unset, so a missing key never stops the
/// bot; outside production that is logged as a warning. Call it once at
/// startup and share the returned handle.
pub async fn setup_posthog() -> Option<Arc<Client>> {
    let Some(token) = env_string("POSTHOG_PROJECT_TOKEN") else {
        if cfg!(debug_assertions) || env_string("APP_ENV").as_deref() != Some("production") {
            warn!(
                "POSTHOG_PROJECT_TOKEN variable required by PostHog is missing or un-configured, this causes events to be silently missed. This error stops appearing once POSTHOG_PROJECT_TOKEN is configured"
            );
        }
        return None;
    };
    let host = env_string("POSTHOG_HOST");
    setup_panic_capture(&token, host.as_deref()).await;
    let options = match build_client_options(&token, host.as_deref(), false) {
        Ok(options) => options,
        Err(err) => {
            warn!(error = %ErrorChain(&*err), "Failed to configure PostHog client");
            return None;
        }
    };
    Some(Arc::new(posthog::client(options).await))
}

/// Flush and stop both `PostHog` event clients and the OTLP log exporter.
///
/// Bounded so shutdown never hangs on an unreachable host.
pub async fn shutdown_posthog(client: Option<&Client>) {
    shutdown_posthog_logs().await;

    // `capture` is fire-and-forget, so deliver queued events before exiting.
    if let Some(client) = client {
        let delivered = tokio::time::timeout(Duration::from_millis(SHUTDOWN_TIMEOUT_MS), async {
            tokio::join!(client.shutdown(), posthog::shutdown());
        })
        .await;
        if delivered.is_err() {
            warn!("Timed out delivering queued PostHog events");
        }
    }
}

/// Dispatcher error handler that reports errors returned by update handlers
/// to `PostHog` as exceptions, then logs them like teloxide's default handler.
pub struct PostHogErrorHandler {
    client: Option<Arc<Client>>,
    logger: Arc<LoggingErrorHandler>,
}

impl PostHogErrorHandler {
    #[must_use]
    pub fn new(client: Option<Arc<Client>>) -> Arc<Self> {
        Arc::new(Self {
            client,
            logger: LoggingErrorHandler::with_custom_text(
                "An error has occurred in the dispatcher",
            ),
        })
    }
}

impl ErrorHandler<color_eyre::Report> for PostHogErrorHandler {
    fn handle_error(
        self: Arc<Self>,
        error: color_eyre::Report,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + 'static>> {
        Box::pin(async move {
            if let Some(client) = &self.client {
                let source: &(dyn Error + Send + Sync + 'static) = &*error;
                let options = CaptureExceptionOptions::new()
                    .property("source", "telegram_dispatcher")
                    .unwrap_or_else(|_| CaptureExceptionOptions::new());
                if let Err(err) = client.capture_exception_with(source, options).await {
                    warn!(error = %ErrorChain(&err), "Failed to report the error to PostHog");
                }
            }
            self.logger.clone().handle_error(error).await;
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use claims::{assert_ok, assert_some};
    use serde_json::{Value, json};
    use teloxide::types::UserId;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };

    async fn spawn_capture_server() -> (String, tokio::task::JoinHandle<Value>) {
        let listener = assert_ok!(TcpListener::bind("127.0.0.1:0").await);
        let addr = assert_ok!(listener.local_addr());
        let server = tokio::spawn(async move {
            let (mut socket, _) = assert_ok!(listener.accept().await);
            let mut raw = Vec::new();
            let mut buf = [0u8; 4096];
            let mut header_end = None;
            let mut content_length = 0usize;

            loop {
                let n = assert_ok!(socket.read(&mut buf).await);
                if n == 0 {
                    break;
                }
                raw.extend_from_slice(buf.get(..n).unwrap_or_default());
                if header_end.is_none()
                    && let Some(pos) = raw.windows(4).position(|window| window == b"\r\n\r\n")
                {
                    let end = pos.saturating_add(4);
                    header_end = Some(end);
                    for line in String::from_utf8_lossy(raw.get(..end).unwrap_or_default()).lines()
                    {
                        if let Some((name, value)) = line.split_once(':')
                            && name.eq_ignore_ascii_case("content-length")
                        {
                            content_length = value.trim().parse().unwrap_or(0);
                        }
                    }
                }
                if let Some(end) = header_end
                    && raw.len().saturating_sub(end) >= content_length
                {
                    break;
                }
            }

            let end = assert_some!(header_end);
            let body = assert_ok!(serde_json::from_slice(raw.get(end..).unwrap_or_default()));

            let response = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 12\r\nConnection: close\r\n\r\n{\"status\":1}";
            assert_ok!(socket.write_all(response.as_bytes()).await);
            body
        });
        (format!("http://{addr}"), server)
    }

    fn first_batch_event(body: &Value) -> &Value {
        let batch = assert_some!(body.get("batch").and_then(Value::as_array));
        assert_eq!(batch.len(), 1);
        assert_some!(batch.first())
    }

    fn test_user(id: u64, is_bot: bool) -> User {
        User {
            id: UserId(id),
            is_bot,
            first_name: "Guenther".to_owned(),
            last_name: Some("Steiner".to_owned()),
            username: Some("guenther".to_owned()),
            language_code: Some("en".to_owned()),
            is_premium: false,
            added_to_attachment_menu: false,
        }
    }

    #[tokio::test]
    async fn identify_user_sends_person_profile_once_and_skips_bots() {
        let (host, server) = spawn_capture_server().await;
        let options = assert_ok!(build_client_options("phc_test_token", Some(&host), false));
        let client = posthog::client(options).await;

        let bot = test_user(900_001, true);
        let member = test_user(900_002, false);
        identify_user(&client, &bot);
        identify_user(&client, &member);
        identify_user(&client, &member);
        client.shutdown().await;

        let request = assert_ok!(server.await);
        let event = first_batch_event(&request);
        assert_eq!(event.pointer("/event"), Some(&json!("$identify")));
        assert_eq!(event.pointer("/distinct_id"), Some(&json!("900002")));
        assert_eq!(
            event.pointer("/properties/$set/name"),
            Some(&json!("Guenther Steiner"))
        );
        assert_eq!(
            event.pointer("/properties/$set/telegram_username"),
            Some(&json!("guenther"))
        );
        assert_eq!(
            event.pointer("/properties/$set/language_code"),
            Some(&json!("en"))
        );
    }

    #[tokio::test]
    async fn error_handler_captures_dispatcher_exception() {
        let (host, server) = spawn_capture_server().await;
        let options = assert_ok!(build_client_options("phc_test_token", Some(&host), false));
        let client = Arc::new(posthog::client(options).await);

        let handler = PostHogErrorHandler::new(Some(Arc::clone(&client)));
        handler
            .handle_error(color_eyre::eyre::eyre!("dispatcher boom"))
            .await;
        client.shutdown().await;

        let request = assert_ok!(server.await);
        let event = first_batch_event(&request);
        assert_eq!(event.pointer("/event"), Some(&json!("$exception")));
        assert_eq!(
            event.pointer("/properties/source"),
            Some(&json!("telegram_dispatcher"))
        );
    }
}
