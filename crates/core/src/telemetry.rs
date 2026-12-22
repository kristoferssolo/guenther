use crate::config::env_string;
use opentelemetry::logs::{AnyValue, LogRecord, Logger, LoggerProvider, Severity};
use opentelemetry_otlp::{LogExporter, Protocol, WithExportConfig, WithHttpConfig};
use opentelemetry_sdk::{
    Resource,
    logs::{SdkLogger, SdkLoggerProvider},
};
use posthog::{
    CaptureExceptionOptions, Client, ClientOptions, ClientOptionsBuilder,
    ErrorTrackingOptionsBuilder, Event,
};
use std::{
    collections::{HashMap, HashSet},
    error::Error,
    fmt::{self, Display, Formatter},
    io::{self, IsTerminal},
    pin::Pin,
    sync::{
        Arc, Mutex, OnceLock, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use teloxide::{
    error_handlers::{ErrorHandler, LoggingErrorHandler},
    types::User,
};
use tracing::{debug, warn};
use tracing_subscriber::{EnvFilter, layer::SubscriberExt, util::SubscriberInitExt};

pub use posthog::Client as PostHogClient;

/// Telegram user ids already identified by this process.
static IDENTIFIED: OnceLock<Mutex<HashSet<u64>>> = OnceLock::new();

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
    let mut event = Event::new("$identify", distinct_id(user));
    if event.insert_prop("$set", person).is_ok() {
        client.capture(event);
    }
}

/// Distinct id of LLM calls that no chat member triggered, such as the
/// background job that takes notes. Their events carry no person profile.
const ANONYMOUS_AI_DISTINCT_ID: &str = "guenther";

/// Counter that keeps trace ids unique within the same nanosecond.
static TRACE_COUNTER: AtomicU64 = AtomicU64::new(0);

/// One LLM turn: its generations share the trace, and the chat is the session.
#[derive(Debug, Clone)]
pub struct AiTrace {
    /// `$ai_span_name` of the generation, such as `caption`.
    pub name: &'static str,
    /// Telegram user id of the member the call is for, if any.
    pub distinct_id: Option<String>,
    /// `$ai_session_id`: the conversation the turn belongs to.
    pub session_id: Option<String>,
    /// `$ai_trace_id`: new for every turn.
    pub trace_id: String,
}

impl AiTrace {
    /// Start a new trace for one turn.
    #[must_use]
    pub fn new(
        name: &'static str,
        distinct_id: Option<String>,
        session_id: Option<String>,
    ) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_nanos());
        let count = TRACE_COUNTER.fetch_add(1, Ordering::Relaxed);
        Self {
            name,
            distinct_id,
            session_id,
            trace_id: format!("{nanos:x}-{count:x}"),
        }
    }
}

/// One LLM call to report as an `$ai_generation` event.
#[derive(Debug)]
pub struct AiGeneration<'a> {
    pub trace: &'a AiTrace,
    pub provider: &'static str,
    pub base_url: &'static str,
    pub model: &'a str,
    /// Messages sent, as `(role, text)`; media is replaced by a placeholder.
    pub input: Vec<(&'static str, String)>,
    pub output: Option<&'a str>,
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub total_cost_usd: Option<f64>,
    pub latency_secs: f64,
    pub http_status: Option<u16>,
    pub error: Option<&'a str>,
}

/// Report one LLM call to `PostHog` as an `$ai_generation` event.
///
/// Fire-and-forget: the call never waits on `PostHog` and a failure to build
/// the event is only logged.
pub fn capture_generation(client: &Client, generation: &AiGeneration<'_>) {
    let trace = generation.trace;
    let distinct_id = trace
        .distinct_id
        .clone()
        .unwrap_or_else(|| ANONYMOUS_AI_DISTINCT_ID.to_owned());
    let mut event = Event::new("$ai_generation", distinct_id);
    macro_rules! set {
        ($key:expr, $value:expr) => {
            if let Err(err) = event.insert_prop($key, $value) {
                debug!(error = %ErrorChain(&err), key = $key, "Failed to set an AI event property");
            }
        };
    }
    if trace.distinct_id.is_none() {
        set!("$process_person_profile", false);
    }
    set!("$ai_trace_id", &trace.trace_id);
    if let Some(session_id) = &trace.session_id {
        set!("$ai_session_id", session_id);
    }
    set!("$ai_span_name", trace.name);
    set!("$ai_provider", generation.provider);
    set!("$ai_model", generation.model);
    set!("$ai_base_url", generation.base_url);
    let input: Vec<HashMap<&str, &str>> = generation
        .input
        .iter()
        .map(|(role, content)| HashMap::from([("role", *role), ("content", content.as_str())]))
        .collect();
    set!("$ai_input", input);
    if let Some(output) = generation.output {
        let choices = [HashMap::from([("role", "assistant"), ("content", output)])];
        set!("$ai_output_choices", choices);
    }
    if let Some(tokens) = generation.input_tokens {
        set!("$ai_input_tokens", tokens);
    }
    if let Some(tokens) = generation.output_tokens {
        set!("$ai_output_tokens", tokens);
    }
    if let Some(cost) = generation.total_cost_usd {
        set!("$ai_total_cost_usd", cost);
        set!("$ai_cost_passthrough", true);
    }
    set!("$ai_latency", generation.latency_secs);
    if let Some(status) = generation.http_status {
        set!("$ai_http_status", status);
    }
    if let Some(error) = generation.error {
        set!("$ai_is_error", true);
        set!("$ai_error", error);
    }
    client.capture(event);
}

/// Install `PostHog`'s process-wide panic hook, so a panic anywhere (including
/// inside spawned tasks) is reported as an `$exception` before the previous
/// hook runs. Failures are logged and never stop the bot.
async fn setup_panic_capture(token: &str, host: Option<&str>) {
    let errors = ErrorTrackingOptionsBuilder::default()
        .capture_panics(true)
        .build();
    let options = match (errors, host) {
        (Ok(errors), Some(host)) => ClientOptionsBuilder::default()
            .api_key(token.to_string())
            .host(host)
            .error_tracking(errors)
            .build(),
        (Ok(errors), None) => ClientOptionsBuilder::default()
            .api_key(token.to_string())
            .error_tracking(errors)
            .build(),
        (Err(err), _) => {
            warn!(error = %ErrorChain(&err), "Failed to configure PostHog panic capture");
            return;
        }
    };
    match options {
        Ok(options) => {
            if let Err(err) = posthog::init_global(options).await {
                warn!(error = %ErrorChain(&err), "Failed to install the PostHog panic hook");
            }
        }
        Err(err) => warn!(error = %ErrorChain(&err), "Failed to configure PostHog panic capture"),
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
    let options = match host {
        Some(host) => ClientOptions::from((token.as_str(), host.as_str())),
        None => ClientOptions::from(token.as_str()),
    };
    Some(Arc::new(posthog::client(options).await))
}

/// Dedicated `PostHog` Logs exporter. Only lines sent through
/// [`posthog_log_info`] and [`posthog_log_warn`] are exported; the app's
/// `tracing` output is not attached to it.
struct PostHogLogs {
    provider: SdkLoggerProvider,
    logger: SdkLogger,
}

static POSTHOG_LOGS: OnceLock<PostHogLogs> = OnceLock::new();

/// OTLP/HTTP log provider that batches records and sends them to `PostHog`.
fn build_log_provider(
    token: &str,
    host: &str,
) -> Result<SdkLoggerProvider, Box<dyn Error + Send + Sync>> {
    let endpoint = format!("{}/i/v1/logs", host.trim_end_matches('/'));
    let headers = HashMap::from([("Authorization".to_owned(), format!("Bearer {token}"))]);
    let exporter = LogExporter::builder()
        .with_http()
        .with_protocol(Protocol::HttpBinary)
        .with_endpoint(endpoint)
        .with_headers(headers)
        .build()?;
    let resource = Resource::builder().with_service_name("guenther").build();
    Ok(SdkLoggerProvider::builder()
        .with_resource(resource)
        .with_batch_exporter(exporter)
        .build())
}

/// Set up log export to `PostHog` from `POSTHOG_PROJECT_TOKEN` and
/// `POSTHOG_HOST`. Does nothing when either is unset (the missing token is
/// already reported by [`setup_posthog`]). Failures are logged and never stop
/// the bot. Nothing waits on delivery: lines are queued and sent in the
/// background.
pub async fn setup_posthog_logs() {
    let (Some(token), Some(host)) = (
        env_string("POSTHOG_PROJECT_TOKEN"),
        env_string("POSTHOG_HOST"),
    ) else {
        return;
    };
    // The exporter uses a blocking HTTP client, which must not be built on an
    // async worker thread.
    match tokio::task::spawn_blocking(move || build_log_provider(&token, &host)).await {
        Ok(Ok(provider)) => {
            let logger = provider.logger("guenther-posthog");
            if POSTHOG_LOGS.set(PostHogLogs { provider, logger }).is_err() {
                warn!("PostHog log export was already set up");
            }
        }
        Ok(Err(err)) => warn!(error = %ErrorChain(&*err), "Failed to set up PostHog log export"),
        Err(err) => warn!(error = %err, "Failed to set up PostHog log export"),
    }
}

fn emit_posthog_log(
    severity: Severity,
    severity_text: &'static str,
    body: &'static str,
    attributes: &[(&'static str, &str)],
) {
    let Some(logs) = POSTHOG_LOGS.get() else {
        return;
    };
    let mut record = logs.logger.create_log_record();
    record.set_timestamp(SystemTime::now());
    record.set_severity_number(severity);
    record.set_severity_text(severity_text);
    record.set_body(AnyValue::from(body));
    for (key, value) in attributes {
        record.add_attribute(*key, AnyValue::from((*value).to_owned()));
    }
    logs.logger.emit(record);
}

/// Send an info line to `PostHog` Logs. A no-op when log export is not set up.
///
/// `attributes` must hold no secrets, message text or personal data; use
/// `posthogDistinctId` to link the line to a person.
pub fn posthog_log_info(body: &'static str, attributes: &[(&'static str, &str)]) {
    emit_posthog_log(Severity::Info, "INFO", body, attributes);
}

/// Send a warning line to `PostHog` Logs. A no-op when log export is not set
/// up. The same rules as [`posthog_log_info`] apply to `attributes`.
pub fn posthog_log_warn(body: &'static str, attributes: &[(&'static str, &str)]) {
    emit_posthog_log(Severity::Warn, "WARN", body, attributes);
}

/// Deliver queued log lines and stop the exporter. Call it once at shutdown;
/// it gives up after a few seconds and never fails the caller.
pub async fn shutdown_posthog_logs() {
    if POSTHOG_LOGS.get().is_none() {
        return;
    }
    let shutdown = tokio::task::spawn_blocking(|| {
        POSTHOG_LOGS
            .get()
            .map(|logs| logs.provider.shutdown_with_timeout(Duration::from_secs(5)))
    })
    .await;
    match shutdown {
        Ok(Some(Err(err))) => warn!(error = %err, "Failed to flush PostHog logs"),
        Ok(_) => {}
        Err(err) => warn!(error = %err, "Failed to flush PostHog logs"),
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
                let options = CaptureExceptionOptions::new();
                let options = options
                    .clone()
                    .property("source", "telegram_dispatcher")
                    .unwrap_or(options);
                if let Err(err) = client.capture_exception_with(source, options).await {
                    warn!(error = %ErrorChain(&err), "Failed to report the error to PostHog");
                }
            }
            self.logger.clone().handle_error(error).await;
        })
    }
}

/// Initialise tracing
pub fn setup_logger() {
    let env_filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into());
    let formatter = tracing_subscriber::fmt::Layer::default().with_ansi(io::stdout().is_terminal());

    tracing_subscriber::registry()
        .with(env_filter)
        .with(formatter)
        .init();
}

/// Displays an error followed by its `source()` chain, so log lines keep
/// causes such as `Connection refused` that reqwest and teloxide only expose
/// as sources.
///
/// Sources whose message the text so far already contains are skipped, since
/// `#[error("...: {0}")]` variants embed their source.
///
/// ```
/// # use guenther_core::telemetry::ErrorChain;
/// # let err = std::io::Error::other("boom");
/// tracing::warn!(error = %ErrorChain(&err), "Something failed");
/// ```
pub struct ErrorChain<'a>(pub &'a (dyn Error + 'static));

impl Display for ErrorChain<'_> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let mut text = self.0.to_string();
        let mut source = self.0.source();
        while let Some(err) = source {
            let message = err.to_string();
            if !text.contains(&message) {
                text.push_str(": ");
                text.push_str(&message);
            }
            source = err.source();
        }
        f.write_str(&text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use thiserror::Error;

    #[derive(Debug, Error)]
    #[error("connection refused")]
    struct Refused;

    #[derive(Debug, Error)]
    #[error("error sending request")]
    struct Transport(#[source] Refused);

    #[derive(Debug, Error)]
    enum Outer {
        #[error("Cobalt request failed: {0}")]
        Embedded(#[source] Transport),
    }

    #[test]
    fn appends_causes_the_message_does_not_embed() {
        let err = Outer::Embedded(Transport(Refused));
        assert_eq!(
            ErrorChain(&err).to_string(),
            "Cobalt request failed: error sending request: connection refused"
        );
    }
}
