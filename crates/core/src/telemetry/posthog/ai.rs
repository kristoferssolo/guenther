use crate::telemetry::ErrorChain;
use posthog::{Client, Event};
use std::{
    collections::HashMap,
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};
use tracing::debug;

/// Distinct id of LLM calls that no chat member triggered, such as the
/// background job that takes notes. Their events carry no person profile.
const ANONYMOUS_AI_DISTINCT_ID: &str = "guenther";

/// Counter that keeps trace ids unique within the same nanosecond
static TRACE_COUNTER: AtomicU64 = AtomicU64::new(0);

/// One LLM turn: its generations share the trace, and the chat is the session
#[derive(Debug, Clone)]
pub struct AiTrace {
    /// `$ai_span_name` of the generation, such as `caption`
    pub name: &'static str,
    /// Telegram user id of the member the call is for, if any
    pub distinct_id: Option<String>,
    /// `$ai_session_id`: the conversation the turn belongs to
    pub session_id: Option<String>,
    /// `$ai_trace_id`: new for every turn
    pub trace_id: String,
}

impl AiTrace {
    /// Start a new trace for one turn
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

/// One LLM call to report as an `$ai_generation` event
#[derive(Debug)]
pub struct AiGeneration<'a> {
    pub trace: &'a AiTrace,
    pub provider: &'static str,
    pub base_url: &'static str,
    pub model: &'a str,
    /// Messages sent, as `(role, text)`; media is replaced by a placeholder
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
        .as_deref()
        .unwrap_or(ANONYMOUS_AI_DISTINCT_ID);
    let mut event = Event::new("$ai_generation", distinct_id);
    macro_rules! set {
        ($key:expr, $value:expr) => {
            if let Err(err) = event.insert_prop($key, $value) {
                debug!(error = %ErrorChain(&err), key = $key, "Failed to set an AI event property");
            }
        };
    }
    if trace.distinct_id.is_none()
        && let Err(err) = event.insert_option("process_person_profile", false)
    {
        debug!(
            error = %ErrorChain(&err),
            option = "process_person_profile",
            "Failed to set an AI event option"
        );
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
    client.capture_ai(event);
}

#[cfg(test)]
mod tests {
    use super::*;
    use claims::{assert_ok, assert_some};
    use posthog::ClientOptions;
    use serde_json::{Value, json};
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };

    #[tokio::test]
    async fn capture_generation_uses_ai_lane_and_personless_option_for_anonymous_calls() {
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
            let head = String::from_utf8_lossy(raw.get(..end).unwrap_or_default());
            let path = head
                .lines()
                .next()
                .and_then(|line| line.split_whitespace().nth(1))
                .unwrap_or_default()
                .to_owned();
            let body: Value =
                assert_ok!(serde_json::from_slice(raw.get(end..).unwrap_or_default()));

            let response = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 12\r\nConnection: close\r\n\r\n{\"status\":1}";
            assert_ok!(socket.write_all(response.as_bytes()).await);
            (path, body)
        });

        let host = format!("http://{addr}");
        let client = posthog::client(ClientOptions::from(("phc_test_token", host.as_str()))).await;

        let trace = AiTrace::new("take_notes", None, Some("chat-42".to_owned()));
        let generation = AiGeneration {
            trace: &trace,
            provider: "openrouter",
            base_url: "https://openrouter.ai/api/v1",
            model: "test/model",
            input: vec![("user", "hello".to_owned())],
            output: Some("reply"),
            input_tokens: Some(12),
            output_tokens: Some(5),
            total_cost_usd: Some(0.001),
            latency_secs: 0.42,
            http_status: Some(200),
            error: None,
        };
        capture_generation(&client, &generation);
        client.shutdown().await;

        let (path, body) = assert_ok!(server.await);
        assert!(path.contains("ai"), "expected AI endpoint, got {path}");
        let batch = assert_some!(body.get("batch").and_then(Value::as_array));
        assert_eq!(batch.len(), 1);
        let event = assert_some!(batch.first());
        assert_eq!(event.pointer("/event"), Some(&json!("$ai_generation")));
        assert_eq!(event.pointer("/distinct_id"), Some(&json!("guenther")));
        assert_eq!(
            event.pointer("/properties/$ai_model"),
            Some(&json!("test/model"))
        );
        assert_eq!(
            event.pointer("/properties/$ai_session_id"),
            Some(&json!("chat-42"))
        );
        assert_eq!(
            event.pointer("/properties/$ai_http_status"),
            Some(&json!(200))
        );
        assert_eq!(
            event.pointer("/options/process_person_profile"),
            Some(&json!(false))
        );
    }
}
