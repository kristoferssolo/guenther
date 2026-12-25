mod event;

pub use crate::openrouter::event::AiCall;

use crate::{
    error::{LlmError, Result},
    openrouter::event::generation_event,
};
use base64::{Engine, encoded_len, engine::general_purpose::STANDARD};
use guenther_core::{telemetry::analytics, utils::truncate_with_ellipsis};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use std::{
    fmt,
    sync::Arc,
    time::{Duration, Instant},
};
use tracing::info;

const CHAT_COMPLETIONS_URL: &str = "https://openrouter.ai/api/v1/chat/completions";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(45);
/// Covers low-effort reasoning tokens as well as the short caption itself.
const MAX_TOKENS: u32 = 2048;
const TEMPERATURE: f32 = 1.0;
/// Limits for taking notes in the background, whose answers are longer and
/// which nobody waits for
const NOTES_MAX_TOKENS: u32 = 4096;
const NOTES_TEMPERATURE: f32 = 0.3;
const NOTES_TIMEOUT: Duration = Duration::from_mins(2);
const ERROR_BODY_CHARS: usize = 500;

/// Minimal `OpenRouter` chat completions client.
#[derive(Clone)]
pub struct OpenRouterClient {
    http: Client,
    api_key: Arc<str>,
    model: Arc<str>,
}

impl OpenRouterClient {
    /// # Errors
    ///
    /// Returns an error if the HTTP client cannot be built.
    pub fn new(api_key: &str, model: &str) -> Result<Self> {
        let http = Client::builder().timeout(REQUEST_TIMEOUT).build()?;
        Ok(Self {
            http,
            api_key: api_key.into(),
            model: model.into(),
        })
    }

    pub fn model(&self) -> &str {
        &self.model
    }

    /// Send one system prompt and one multi-part user message, returning the
    /// reply text.
    ///
    /// # Errors
    ///
    /// Returns an error on transport failures, non-success statuses, provider
    /// errors, or replies without text.
    pub async fn complete(
        &self,
        system: &str,
        user: Vec<ContentPart>,
        call: AiCall,
    ) -> Result<String> {
        let body = ChatRequest::new(&self.model, system, user);
        self.send(&body, REQUEST_TIMEOUT, call).await?.into_text()
    }

    /// Like [`Self::complete`] for a text-only request that takes notes, but
    /// an answer cut off at the token limit is an error.
    ///
    /// # Errors
    ///
    /// Returns an error in the same cases, and when the answer was cut off.
    pub async fn complete_notes(&self, system: &str, user: String, call: AiCall) -> Result<String> {
        let body = ChatRequest {
            max_tokens: NOTES_MAX_TOKENS,
            temperature: NOTES_TEMPERATURE,
            ..ChatRequest::new(&self.model, system, vec![ContentPart::text(user)])
        };
        self.send(&body, NOTES_TIMEOUT, call)
            .await?
            .into_whole_text()
    }

    /// [`Self::request`], reported to `PostHog` whether or not it succeeds.
    async fn send(
        &self,
        body: &ChatRequest<'_>,
        limit: Duration,
        call: AiCall,
    ) -> Result<ChatResponse> {
        let started_at = Instant::now();
        let result = self.request(body, limit).await;
        let elapsed = started_at.elapsed();
        analytics::capture_ai(generation_event(call, body.model, elapsed, &result));
        result
    }

    async fn request(&self, body: &ChatRequest<'_>, limit: Duration) -> Result<ChatResponse> {
        let started_at = Instant::now();
        let response = self
            .http
            .post(CHAT_COMPLETIONS_URL)
            .timeout(limit)
            .bearer_auth(&*self.api_key)
            .json(body)
            .send()
            .await?;

        let status = response.status();
        if !status.is_success() {
            let message = response.text().await.unwrap_or_default();
            return Err(LlmError::Api {
                status,
                message: truncate_with_ellipsis(message.trim(), ERROR_BODY_CHARS),
            });
        }

        let response = response.json::<ChatResponse>().await?;
        let usage = response.usage.as_ref();
        info!(
            model = response.model.as_deref(),
            provider = response.provider.as_deref(),
            prompt_tokens = usage.and_then(|usage| usage.prompt_tokens),
            completion_tokens = usage.and_then(|usage| usage.completion_tokens),
            cost = usage.and_then(|usage| usage.cost),
            elapsed = ?started_at.elapsed(),
            "LLM completion finished"
        );
        Ok(response)
    }
}

impl fmt::Debug for OpenRouterClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OpenRouterClient")
            .field("model", &self.model)
            .finish_non_exhaustive()
    }
}

/// One part of a multimodal user message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ContentPart {
    Text { text: String },
    ImageUrl { image_url: MediaUrl },
    VideoUrl { video_url: MediaUrl },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MediaUrl {
    pub url: String,
}

impl ContentPart {
    pub fn text(text: impl Into<String>) -> Self {
        Self::Text { text: text.into() }
    }

    /// Inline image bytes as a base64 data URL.
    pub fn image(mime_type: &str, bytes: &[u8]) -> Self {
        Self::ImageUrl {
            image_url: MediaUrl {
                url: data_url(mime_type, bytes),
            },
        }
    }

    /// Inline video bytes as a base64 data URL.
    pub fn video(mime_type: &str, bytes: &[u8]) -> Self {
        Self::VideoUrl {
            video_url: MediaUrl {
                url: data_url(mime_type, bytes),
            },
        }
    }
}

fn data_url(mime_type: &str, bytes: &[u8]) -> String {
    let encoded = encoded_len(bytes.len(), true).unwrap_or(0);
    let capacity = "data:"
        .len()
        .saturating_add(mime_type.len())
        .saturating_add(";base64,".len())
        .saturating_add(encoded);
    let mut url = String::with_capacity(capacity);
    url.push_str("data:");
    url.push_str(mime_type);
    url.push_str(";base64,");
    STANDARD.encode_string(bytes, &mut url);
    url
}

#[derive(Debug, Serialize)]
struct ChatRequest<'a> {
    model: &'a str,
    messages: [ChatMessage<'a>; 2],
    max_tokens: u32,
    temperature: f32,
    reasoning: Reasoning,
    provider: ProviderPreferences,
}

impl<'a> ChatRequest<'a> {
    const fn new(model: &'a str, system: &'a str, user: Vec<ContentPart>) -> Self {
        Self {
            model,
            messages: [
                ChatMessage::System { content: system },
                ChatMessage::User { content: user },
            ],
            max_tokens: MAX_TOKENS,
            temperature: TEMPERATURE,
            reasoning: Reasoning {
                effort: "low",
                exclude: true,
            },
            provider: ProviderPreferences {
                data_collection: "deny",
            },
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(tag = "role", rename_all = "lowercase")]
enum ChatMessage<'a> {
    System { content: &'a str },
    User { content: Vec<ContentPart> },
}

#[derive(Debug, Serialize)]
struct Reasoning {
    effort: &'static str,
    /// Keep reasoning text out of the reply; it is still billed.
    exclude: bool,
}

/// Route only to providers that do not store or train on request data.
#[derive(Debug, Serialize)]
struct ProviderPreferences {
    data_collection: &'static str,
}

#[derive(Debug, Deserialize)]
struct ChatResponse {
    choices: Vec<Choice>,
    /// The model that answered, which may differ from the requested one.
    model: Option<String>,
    provider: Option<String>,
    usage: Option<Usage>,
}

/// Token counts and the charged cost in credits.
#[derive(Debug, Deserialize)]
struct Usage {
    prompt_tokens: Option<u64>,
    completion_tokens: Option<u64>,
    cost: Option<f64>,
}

#[derive(Debug, Deserialize)]
struct Choice {
    message: Option<ResponseMessage>,
    error: Option<ChoiceError>,
    finish_reason: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ResponseMessage {
    content: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ChoiceError {
    message: String,
}

impl ChatResponse {
    /// [`Self::into_text`], unless the token limit cut the text off.
    fn into_whole_text(self) -> Result<String> {
        let truncated = self
            .choices
            .first()
            .is_some_and(|choice| choice.finish_reason.as_deref() == Some("length"));
        if truncated {
            return Err(LlmError::Truncated);
        }
        self.into_text()
    }

    fn into_text(self) -> Result<String> {
        let choice = self
            .choices
            .into_iter()
            .next()
            .ok_or(LlmError::EmptyResponse)?;
        if let Some(error) = choice.error {
            return Err(LlmError::Provider(error.message));
        }
        choice
            .message
            .and_then(|message| message.content)
            .filter(|content| !content.trim().is_empty())
            .ok_or(LlmError::EmptyResponse)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use claims::{assert_ok, assert_ok_eq};
    use serde_json::{Value, json};
    use std::assert_matches;

    #[test]
    fn request_serializes_to_openrouter_schema() {
        let request = ChatRequest::new(
            "z-ai/glm-5.3-flash",
            "system prompt",
            vec![
                ContentPart::text("context"),
                ContentPart::image("image/jpeg", b"jpg"),
                ContentPart::video("video/mp4", b"mp4"),
            ],
        );

        assert_eq!(
            assert_ok!(serde_json::to_value(&request)),
            json!({
                "model": "z-ai/glm-5.3-flash",
                "messages": [
                    { "role": "system", "content": "system prompt" },
                    {
                        "role": "user",
                        "content": [
                            { "type": "text", "text": "context" },
                            { "type": "image_url", "image_url": { "url": "data:image/jpeg;base64,anBn" } },
                            { "type": "video_url", "video_url": { "url": "data:video/mp4;base64,bXA0" } },
                        ],
                    },
                ],
                "max_tokens": 2048,
                "temperature": 1.0,
                "reasoning": { "effort": "low", "exclude": true },
                "provider": { "data_collection": "deny" },
            })
        );
    }

    fn response(body: Value) -> ChatResponse {
        assert_ok!(serde_json::from_value(body))
    }

    #[test]
    fn notes_cut_off_at_the_token_limit_are_an_error() {
        let notes = |finish_reason: &str| {
            response(json!({
                "choices": [{
                    "message": { "content": "DELETE N1" },
                    "finish_reason": finish_reason,
                }],
            }))
        };
        assert_ok_eq!(notes("stop").into_whole_text(), "DELETE N1");
        assert_matches!(notes("length").into_whole_text(), Err(LlmError::Truncated));
    }

    #[test]
    fn response_choice_error_is_reported() {
        let failed = response(json!({
            "choices": [{ "error": { "code": 502, "message": "upstream died" } }],
        }));
        assert_matches!(
            failed.into_text(),
            Err(LlmError::Provider(message)) if message == "upstream died"
        );
    }

    #[test]
    fn response_without_text_is_empty() {
        for body in [
            json!({ "choices": [] }),
            json!({ "choices": [{ "message": { "content": null } }] }),
            json!({ "choices": [{ "message": { "content": "  \n" } }] }),
        ] {
            assert_matches!(response(body).into_text(), Err(LlmError::EmptyResponse));
        }
    }
}
