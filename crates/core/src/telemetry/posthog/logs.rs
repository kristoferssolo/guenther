use crate::{
    config::env_string,
    telemetry::{CAUSE_MARKER, ErrorChain},
};
use opentelemetry::logs::{AnyValue, LogRecord, Logger, LoggerProvider, Severity};
use opentelemetry_otlp::{LogExporter, Protocol, WithExportConfig, WithHttpConfig};
use opentelemetry_sdk::{
    Resource,
    logs::{SdkLogger, SdkLoggerProvider},
};
use std::{
    borrow::Cow,
    collections::HashMap,
    error::Error,
    fmt,
    sync::OnceLock,
    time::{Duration, SystemTime},
};
use tracing::{
    Level, Subscriber,
    field::{Field, Visit},
    span::{Attributes, Id, Record},
};
use tracing_subscriber::{Layer, layer::Context, registry::LookupSpan};

/// Dedicated `PostHog` Logs exporter. It exports lines sent through [`info`]
/// and [`warn`], and Guenther's own `tracing` events through [`ExportLayer`].
struct Logs {
    provider: SdkLoggerProvider,
    logger: SdkLogger,
}

static LOGS: OnceLock<Logs> = OnceLock::new();

/// OTLP/HTTP log provider that batches records and sends them to `PostHog`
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
/// `POSTHOG_HOST`.
///
/// Does nothing when either is unset (the missing token is already reported by
/// [`crate::telemetry::posthog::setup`]). Failures are logged and never stop
/// the bot. Nothing waits on delivery: lines are queued and sent in the
/// background.
pub async fn setup() {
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
            if LOGS.set(Logs { provider, logger }).is_err() {
                tracing::warn!("PostHog log export was already set up");
            }
        }
        Ok(Err(err)) => {
            tracing::warn!(error = %ErrorChain(&*err), "Failed to set up PostHog log export");
        }
        Err(err) => tracing::warn!(error = %err, "Failed to set up PostHog log export"),
    }
}

fn emit_to_logger(
    logger: &SdkLogger,
    severity: Severity,
    severity_text: &'static str,
    body: &'static str,
    attributes: &[(&'static str, &str)],
) {
    let mut record = logger.create_log_record();
    record.set_timestamp(SystemTime::now());
    record.set_severity_number(severity);
    record.set_severity_text(severity_text);
    record.set_body(AnyValue::from(body));
    for (key, value) in attributes {
        record.add_attribute(*key, AnyValue::from((*value).to_owned()));
    }
    logger.emit(record);
}

fn emit(
    severity: Severity,
    severity_text: &'static str,
    body: &'static str,
    attributes: &[(&'static str, &str)],
) {
    let Some(logs) = LOGS.get() else {
        return;
    };
    emit_to_logger(&logs.logger, severity, severity_text, body, attributes);
}

/// Send an info line to `PostHog` Logs. A no-op when log export is not set up.
///
/// `attributes` must hold no secrets, message text or personal data; use
/// `posthogDistinctId` to link the line to a person.
pub fn info(body: &'static str, attributes: &[(&'static str, &str)]) {
    emit(Severity::Info, "INFO", body, attributes);
}

/// Send a warning line to `PostHog` Logs. A no-op when log export is not set
/// up. The same rules as [`info`] apply to `attributes`.
pub fn warn(body: &'static str, attributes: &[(&'static str, &str)]) {
    emit(Severity::Warn, "WARN", body, attributes);
}

/// Crate prefix of the events [`ExportLayer`] exports. Dependencies are left
/// out: their messages are not reviewed, and Telegram API URLs hold the bot
/// token.
const EXPORTED_TARGET: &str = "guenther";

/// Whether a field is left out of exported lines. Errors can hold `OpenRouter`
/// bodies or model replies, URLs are links members shared, `raw` can be a
/// misconfigured secret, and `stderr`, paths and hosts echo local details
/// such as a private Bot API server.
fn is_redacted(field: &str) -> bool {
    matches!(field, "error" | "url" | "raw" | "stderr" | "path" | "host")
        || field.ends_with("_error")
        || field.ends_with("_url")
        || field.ends_with("_path")
        || field.ends_with("_host")
}

/// `tracing` layer that forwards Guenther's own events at info and above to
/// `PostHog` Logs.
///
/// Fields that can hold chat text, links, secrets or local details
/// (`error`, `*_error`, `url`, `*_url`, `raw`, `stderr`, `path`, `*_path`,
/// `host`, `*_host`) are left out, as is any value recorded as an error.
/// For an [`ErrorChain`], the names of its errors are sent as `error_cause`
/// instead, such as `Telegram.Api.BotBlocked`. Messages are sent as written,
/// so they must not interpolate chat text.
///
/// Lines also carry the fields of the spans they were logged in, so they can
/// be searched by chat, person, command or platform.
///
/// Install it with the other layers at startup; it sends nothing until
/// [`setup`] has built the exporter. A global `RUST_LOG` filter still applies
/// first.
#[derive(Default)]
pub struct ExportLayer {
    /// Logger to export to instead of the one [`setup`] builds
    logger: Option<SdkLogger>,
}

impl<S: Subscriber + for<'a> LookupSpan<'a>> Layer<S> for ExportLayer {
    fn on_new_span(&self, attrs: &Attributes<'_>, id: &Id, ctx: Context<'_, S>) {
        if let Some(span) = ctx.span(id) {
            let mut fields = Fields::default();
            attrs.record(&mut fields);
            span.extensions_mut().insert(fields);
        }
    }

    fn on_record(&self, id: &Id, values: &Record<'_>, ctx: Context<'_, S>) {
        if let Some(span) = ctx.span(id)
            && let Some(fields) = span.extensions_mut().get_mut::<Fields>()
        {
            values.record(fields);
        }
    }

    fn on_event(&self, event: &tracing::Event<'_>, ctx: Context<'_, S>) {
        let metadata = event.metadata();
        if *metadata.level() > Level::INFO || !metadata.target().starts_with(EXPORTED_TARGET) {
            return;
        }
        let Some(logger) = self
            .logger
            .as_ref()
            .or_else(|| LOGS.get().map(|logs| &logs.logger))
        else {
            return;
        };
        let mut fields = Fields::default();
        event.record(&mut fields);
        for span in ctx.event_scope(event).into_iter().flatten() {
            if let Some(outer) = span.extensions().get::<Fields>() {
                fields.add_outer(outer);
            }
        }

        let mut record = logger.create_log_record();
        record.set_timestamp(SystemTime::now());
        record.set_severity_number(severity(*metadata.level()));
        record.set_severity_text(metadata.level().as_str());
        // Same id as `distinct_id`, so the line is linked to the person
        if let Some(AnyValue::Int(user_id)) = fields.get("user_id") {
            record.add_attribute("posthogDistinctId", user_id.to_string());
        }
        record.set_body(AnyValue::from(fields.message));
        record.add_attribute("code.namespace", AnyValue::from(metadata.target()));
        for (key, value) in fields.attributes {
            record.add_attribute(key, value);
        }
        logger.emit(record);
    }
}

const fn severity(level: Level) -> Severity {
    match level {
        Level::ERROR => Severity::Error,
        Level::WARN => Severity::Warn,
        Level::INFO => Severity::Info,
        Level::DEBUG => Severity::Debug,
        Level::TRACE => Severity::Trace,
    }
}

/// The message and exported fields of one event, or the fields of one span
#[derive(Default)]
struct Fields {
    message: String,
    attributes: Vec<(Cow<'static, str>, AnyValue)>,
}

impl Fields {
    fn push(&mut self, field: &Field, value: AnyValue) {
        if !is_redacted(field.name()) {
            self.attributes.push((field.name().into(), value));
        }
    }

    fn get(&self, name: &str) -> Option<&AnyValue> {
        self.attributes
            .iter()
            .find_map(|(key, value)| (key == name).then_some(value))
    }

    /// Add the fields of an enclosing span that no inner one has set
    fn add_outer(&mut self, outer: &Self) {
        for (key, value) in &outer.attributes {
            if self.get(key).is_none() {
                self.attributes.push((key.clone(), value.clone()));
            }
        }
    }
}

impl Visit for Fields {
    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        if field.name() == "message" {
            self.message = format!("{value:?}");
        } else if is_redacted(field.name()) {
            // Only an `ErrorChain` has a form that is safe to send
            if let Some(cause) = format!("{value:#?}").strip_prefix(CAUSE_MARKER) {
                let key = format!("{}_cause", field.name());
                self.attributes
                    .push((key.into(), AnyValue::from(cause.to_owned())));
            }
        } else {
            self.push(field, AnyValue::from(format!("{value:?}")));
        }
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "message" {
            value.clone_into(&mut self.message);
        } else {
            self.push(field, AnyValue::from(value.to_owned()));
        }
    }

    fn record_i64(&mut self, field: &Field, value: i64) {
        self.push(field, AnyValue::from(value));
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        let value =
            i64::try_from(value).map_or_else(|_| AnyValue::from(value.to_string()), AnyValue::from);
        self.push(field, value);
    }

    fn record_f64(&mut self, field: &Field, value: f64) {
        self.push(field, AnyValue::from(value));
    }

    fn record_bool(&mut self, field: &Field, value: bool) {
        self.push(field, AnyValue::from(value));
    }

    /// Error values are never exported, whatever the field is called.
    fn record_error(&mut self, _field: &Field, _value: &(dyn Error + 'static)) {}
}

/// Deliver queued log lines and stop the exporter. Call it once at shutdown;
/// it gives up after a few seconds and never fails the caller.
pub async fn shutdown() {
    if LOGS.get().is_none() {
        return;
    }
    let result = tokio::task::spawn_blocking(|| {
        LOGS.get()
            .map(|logs| logs.provider.shutdown_with_timeout(Duration::from_secs(5)))
    })
    .await;
    match result {
        Ok(Some(Err(err))) => tracing::warn!(error = %err, "Failed to flush PostHog logs"),
        Ok(_) => {}
        Err(err) => tracing::warn!(error = %err, "Failed to flush PostHog logs"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use claims::{assert_ok, assert_some};
    use std::io;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };

    /// Accept one OTLP request and return its raw bytes and where the body
    /// starts.
    async fn spawn_log_server() -> (String, tokio::task::JoinHandle<(Vec<u8>, usize)>) {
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
                    let headers = String::from_utf8_lossy(raw.get(..end).unwrap_or_default());
                    for line in headers.lines() {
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

            let response = "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
            assert_ok!(socket.write_all(response.as_bytes()).await);
            (raw, assert_some!(header_end))
        });

        (format!("http://{addr}"), server)
    }

    fn contains(haystack: &[u8], needle: &str) -> bool {
        haystack
            .windows(needle.len())
            .any(|window| window == needle.as_bytes())
    }

    #[tokio::test]
    async fn otlp_exporter_posts_bearer_authorized_logs_to_posthog_endpoint() {
        let (host, server) = spawn_log_server().await;
        let export_result = tokio::task::spawn_blocking(move || {
            let provider = assert_ok!(build_log_provider("phc_log_token", &host));
            let logger = provider.logger("guenther-posthog");
            emit_to_logger(
                &logger,
                Severity::Info,
                "INFO",
                "Media link processed",
                &[("platform", "youtube")],
            );
            assert_ok!(provider.shutdown_with_timeout(Duration::from_secs(5)));
        })
        .await;
        assert_ok!(export_result);

        let (raw, header_end) = assert_ok!(server.await);
        let head = String::from_utf8_lossy(raw.get(..header_end).unwrap_or_default());
        assert!(head.starts_with("POST /i/v1/logs HTTP/1.1"), "{head}");
        assert!(
            head.to_ascii_lowercase()
                .contains("authorization: bearer phc_log_token"),
            "{head}"
        );
        let body = raw.get(header_end..).unwrap_or_default();
        assert!(
            contains(body, "Media link processed"),
            "expected log body in protobuf payload"
        );
    }

    #[tokio::test]
    async fn export_layer_sends_own_events_without_redacted_fields() {
        let (host, server) = spawn_log_server().await;
        let export_result = tokio::task::spawn_blocking(move || {
            use tracing_subscriber::layer::SubscriberExt;

            let provider = assert_ok!(build_log_provider("phc_log_token", &host));
            let layer = ExportLayer {
                logger: Some(provider.logger("guenther-posthog")),
            };
            let subscriber = tracing_subscriber::registry().with(layer);
            tracing::subscriber::with_default(subscriber, || {
                let source = io::Error::other("io chat text");
                let source: &(dyn Error + 'static) = &source;
                let span = tracing::error_span!(
                    "telegram.message",
                    user_id = 7_u64,
                    command = tracing::field::Empty,
                    url = "https://example.com/span-link",
                );
                span.record("command", "wrapped");
                let _entered = span.enter();
                let refused = io::Error::new(io::ErrorKind::ConnectionRefused, "refused chat text");
                tracing::error!(error = %ErrorChain(&refused), "Failed to answer command");
                tracing::warn!(
                    error = "flagged chat text",
                    cause = source,
                    cobalt_error = "cobalt chat text",
                    url = "https://example.com/shared-link",
                    api_host = "bot-api.internal",
                    chat_id = 42_i64,
                    model = "test/model",
                    "Failed to caption media"
                );
                tracing::debug!("Debug line stays local");
                tracing::warn!(target: "teloxide", "Dependency line stays local");
            });
            assert_ok!(provider.shutdown_with_timeout(Duration::from_secs(5)));
        })
        .await;
        assert_ok!(export_result);

        let (raw, header_end) = assert_ok!(server.await);
        let body = raw.get(header_end..).unwrap_or_default();
        for expected in [
            "Failed to caption media",
            "chat_id",
            "test/model",
            "WARN",
            "wrapped",
            "posthogDistinctId",
            "error_cause",
            "Custom.ConnectionRefused",
        ] {
            assert!(
                contains(body, expected),
                "expected {expected:?} in the payload"
            );
        }
        for redacted in [
            "flagged chat text",
            "cobalt chat text",
            "io chat text",
            "refused chat text",
            "shared-link",
            "span-link",
            "bot-api.internal",
            "Debug line stays local",
            "Dependency line stays local",
        ] {
            assert!(
                !contains(body, redacted),
                "{redacted:?} should not be exported"
            );
        }
    }
}
