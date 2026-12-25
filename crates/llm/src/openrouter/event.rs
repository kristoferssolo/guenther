use crate::{
    error::{LlmError, Result},
    openrouter::ChatResponse,
};
use guenther_core::telemetry::analytics::Event;
use rand::random;
use serde_json::{Value, json};
use std::time::Duration;
use teloxide::types::UserId;

const BASE_URL: &str = "https://openrouter.ai/api/v1";

/// What a completion is for, as reported to `PostHog` AI Observability.
#[derive(Debug, Clone, Copy)]
pub struct AiCall {
    /// `$ai_span_name`, such as `caption`
    pub name: &'static str,
    /// The member the call is for; `None` for background jobs
    pub user: Option<UserId>,
    /// The chat whose calls form one session
    pub chat_id: Option<i64>,
}

/// The `$ai_generation` event of one completion, which has its trace to itself.
///
/// Only metrics are reported: prompts and replies hold chat messages and notes
/// on members, so they are never sent.
pub fn generation_event(
    call: AiCall,
    requested_model: &str,
    elapsed: Duration,
    result: &Result<ChatResponse>,
) -> Event {
    let response = result.as_ref().ok();
    let usage = response.and_then(|response| response.usage.as_ref());
    let cost = usage.and_then(|usage| usage.cost);
    let http_status = match result {
        Ok(_) => Some(200),
        Err(LlmError::Api { status, .. }) => Some(status.as_u16()),
        Err(_) => None,
    };
    let error = ai_error(result);
    let properties = json!({
        "$ai_trace_id": format!("{:032x}", random::<u128>()),
        "$ai_session_id": call.chat_id.map(|chat_id| format!("chat-{chat_id}")),
        "$ai_span_name": call.name,
        "$ai_provider": "openrouter",
        "$ai_model": response
            .and_then(|response| response.model.as_deref())
            .unwrap_or(requested_model),
        "$ai_base_url": BASE_URL,
        "$ai_input_tokens": usage.and_then(|usage| usage.prompt_tokens),
        "$ai_output_tokens": usage.and_then(|usage| usage.completion_tokens),
        "$ai_total_cost_usd": cost,
        "$ai_cost_passthrough": cost.map(|_| true),
        "$ai_latency": elapsed.as_secs_f64(),
        "$ai_http_status": http_status,
        "$ai_is_error": error.map(|_| true),
        "$ai_error": error,
    });

    let distinct_id = call
        .user
        .map_or_else(|| "guenther".to_owned(), |user| user.0.to_string());
    let mut event = Event::new("$ai_generation", distinct_id.as_str());
    if call.user.is_none() {
        let _ = event.insert_option("process_person_profile", false);
    }
    if let Value::Object(properties) = properties {
        for (key, value) in properties.into_iter().filter(|(_, value)| !value.is_null()) {
            let _ = event.insert_prop(key, value);
        }
    }
    event
}

/// A fixed description of a failed completion for AI Observability.
///
/// Error bodies and provider messages can echo the request, so their text is
/// never sent; the status goes in `$ai_http_status` instead.
fn ai_error(result: &Result<ChatResponse>) -> Option<&'static str> {
    match result {
        Ok(response) => response
            .choices
            .first()
            .and_then(|choice| choice.error.as_ref())
            .map(|_| "OpenRouter provider error"),
        Err(LlmError::Api { .. }) => Some("OpenRouter returned an error status"),
        Err(LlmError::Http(err)) if err.is_timeout() => Some("OpenRouter request timed out"),
        Err(LlmError::Http(err)) if err.is_connect() => Some("Could not connect to OpenRouter"),
        Err(LlmError::Http(err)) if err.is_decode() => {
            Some("OpenRouter response could not be decoded")
        }
        Err(_) => Some("OpenRouter request failed"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use claims::{assert_ok, assert_some};
    use reqwest::StatusCode;

    fn response(body: Value) -> ChatResponse {
        assert_ok!(serde_json::from_value(body))
    }

    /// The properties of `event` without its random trace id
    fn properties(event: &Event) -> Value {
        let mut properties = event.properties().clone();
        assert_some!(properties.remove("$ai_trace_id"));
        json!(properties)
    }

    #[test]
    fn completions_are_reported_with_metrics_only() {
        let answered = Ok(response(json!({
            "choices": [{ "message": { "content": "secret chat text" } }],
            "model": "test/model",
            "usage": { "prompt_tokens": 12, "completion_tokens": 5, "cost": 0.001 },
        })));
        let notes = AiCall {
            name: "take_notes",
            user: None,
            chat_id: Some(42),
        };
        let event = generation_event(notes, "asked/model", Duration::from_millis(500), &answered);
        assert_eq!(event.event_name(), "$ai_generation");
        assert_eq!(event.distinct_id(), "guenther");
        assert_eq!(
            json!(event.options()),
            json!({ "process_person_profile": false })
        );
        assert_eq!(
            properties(&event),
            json!({
                "$ai_session_id": "chat-42",
                "$ai_span_name": "take_notes",
                "$ai_provider": "openrouter",
                "$ai_model": "test/model",
                "$ai_base_url": "https://openrouter.ai/api/v1",
                "$ai_input_tokens": 12,
                "$ai_output_tokens": 5,
                "$ai_total_cost_usd": 0.001,
                "$ai_cost_passthrough": true,
                "$ai_latency": 0.5,
                "$ai_http_status": 200,
            })
        );

        let refused = Err(LlmError::Api {
            status: StatusCode::FORBIDDEN,
            message: "secret chat text".to_owned(),
        });
        let verdict = AiCall {
            name: "verdict",
            user: Some(UserId(7)),
            chat_id: None,
        };
        let event = generation_event(verdict, "asked/model", Duration::from_secs(1), &refused);
        assert_eq!(event.distinct_id(), "7");
        assert!(event.options().is_empty());
        assert_eq!(
            properties(&event),
            json!({
                "$ai_span_name": "verdict",
                "$ai_provider": "openrouter",
                "$ai_model": "asked/model",
                "$ai_base_url": "https://openrouter.ai/api/v1",
                "$ai_latency": 1.0,
                "$ai_http_status": 403,
                "$ai_is_error": true,
                "$ai_error": "OpenRouter returned an error status",
            })
        );
    }

    #[test]
    fn a_provider_error_in_a_successful_response_is_a_failure() {
        let failed = Ok(response(json!({
            "choices": [{ "error": { "code": 502, "message": "upstream died" } }],
        })));
        assert_eq!(ai_error(&failed), Some("OpenRouter provider error"));
    }
}
