use crate::{config::env_string, telemetry::ErrorChain};
use opentelemetry::logs::{AnyValue, LogRecord, Logger, LoggerProvider, Severity};
use opentelemetry_otlp::{LogExporter, Protocol, WithExportConfig, WithHttpConfig};
use opentelemetry_sdk::{
    Resource,
    logs::{SdkLogger, SdkLoggerProvider},
};
use std::{
    collections::HashMap,
    error::Error,
    sync::OnceLock,
    time::{Duration, SystemTime},
};
use tracing::warn;

/// Dedicated `PostHog` Logs exporter. Only lines sent through
/// [`posthog_log_info`] and [`posthog_log_warn`] are exported; the app's
/// `tracing` output is not attached to it.
struct PostHogLogs {
    provider: SdkLoggerProvider,
    logger: SdkLogger,
}

static POSTHOG_LOGS: OnceLock<PostHogLogs> = OnceLock::new();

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
/// [`crate::telemetry::setup_posthog`]). Failures are logged and never stop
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

fn emit_posthog_log(
    severity: Severity,
    severity_text: &'static str,
    body: &'static str,
    attributes: &[(&'static str, &str)],
) {
    let Some(logs) = POSTHOG_LOGS.get() else {
        return;
    };
    emit_to_logger(&logs.logger, severity, severity_text, body, attributes);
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

#[cfg(test)]
mod tests {
    use super::*;
    use claims::{assert_ok, assert_some};
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };

    #[tokio::test]
    async fn otlp_exporter_posts_bearer_authorized_logs_to_posthog_endpoint() {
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

        let host = format!("http://{addr}");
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
            body.windows("Media link processed".len())
                .any(|window| window == b"Media link processed"),
            "expected log body in protobuf payload"
        );
    }
}
