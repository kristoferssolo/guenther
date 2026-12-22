use crate::error::{LlmError, Result};
use base64::{Engine, encoded_len, engine::general_purpose::STANDARD};
use guenther_core::{
    telemetry::{AiGeneration, AiTrace, PostHogClient, capture_generation},
    utils::truncate_with_ellipsis,
};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use std::{
    fmt,
    sync::Arc,
    time::{Duration, Instant},
};
use tracing::info;

const CHAT_COMPLETIONS_URL: &str = "https://openrouter.ai/api/v1/chat/completions";
const BASE_URL: &str = "https://openrouter.ai/api/v1";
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
    /// Where completions are reported to `PostHog` AI Observability.
    posthog: Option<Arc<PostHogClient>>,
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
            posthog: None,
        })
    }

    /// Report every completion to `posthog`, when there is a client.
    #[must_use]
    pub fn with_posthog(mut self, posthog: Option<Arc<PostHogClient>>) -> Self {
        self.posthog = posthog;
        self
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
        trace: &AiTrace,
    ) -> Result<String> {
        let body = ChatRequest::new(&self.model, system, user);
        self.send(&body, REQUEST_TIMEOUT, trace).await?.into_text()
    }

    /// Like [`Self::complete`] for a text-only request that takes notes, but
    /// an answer cut off at the token limit is an error.
    ///
    /// # Errors
    ///
    /// Returns an error in the same cases, and when the answer was cut off.
    pub async fn complete_notes(
        &self,
        system: &str,
        user: String,
        trace: &AiTrace,
    ) -> Result<String> {
        let body = ChatRequest {
            max_tokens: NOTES_MAX_TOKENS,
            temperature: NOTES_TEMPERATURE,
            ..ChatRequest::new(&self.model, system, vec![ContentPart::text(user)])
        };
        self.send(&body, NOTES_TIMEOUT, trace)
            .await?
            .into_whole_text()
    }

    /// [`Self::request`], reported to `PostHog` whether or not it succeeds.
    async fn send(
        &self,
        body: &ChatRequest<'_>,
        limit: Duration,
        trace: &AiTrace,
    ) -> Result<ChatResponse> {
        let started_at = Instant::now();
        let result = self.request(body, limit).await;
        self.report(body, trace, started_at.elapsed(), &result);
        result
    }

    /// Send the completion to `PostHog` as an `$ai_generation` event.
    fn report(
        &self,
        body: &ChatRequest<'_>,
        trace: &AiTrace,
        elapsed: Duration,
        result: &Result<ChatResponse>,
    ) {
        let Some(posthog) = &self.posthog else {
            return;
        };
        let response = result.as_ref().ok();
        let first_choice = response.and_then(|response| response.choices.first());
        let usage = response.and_then(|response| response.usage.as_ref());
        let error = result.as_ref().err().map_or_else(
            || {
                first_choice
                    .and_then(|choice| choice.error.as_ref())
                    .map(|error| error.message.clone())
            },
            |err| Some(err.to_string()),
        );
        let http_status = match result {
            Ok(_) => Some(200),
            Err(LlmError::Api { status, .. }) => Some(status.as_u16()),
            Err(_) => None,
        };
        let generation = AiGeneration {
            trace,
            provider: "openrouter",
            base_url: BASE_URL,
            model: response
                .and_then(|response| response.model.as_deref())
                .unwrap_or(body.model),
            input: body.messages.iter().map(ChatMessage::describe).collect(),
            output: first_choice
                .and_then(|choice| choice.message.as_ref())
                .and_then(|message| message.content.as_deref()),
            input_tokens: usage.and_then(|usage| usage.prompt_tokens),
            output_tokens: usage.and_then(|usage| usage.completion_tokens),
            total_cost_usd: usage.and_then(|usage| usage.cost),
            latency_secs: elapsed.as_secs_f64(),
            http_status,
            error: error.as_deref(),
        };
        capture_generation(posthog, &generation);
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

    /// The part as text for AI Observability; media is not sent along.
    fn describe(&self) -> &str {
        match self {
            Self::Text { text } => text,
            Self::ImageUrl { .. } => "[image]",
            Self::VideoUrl { .. } => "[video]",
        }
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

impl ChatMessage<'_> {
    /// The message as `(role, text)` for AI Observability.
    fn describe(&self) -> (&'static str, String) {
        match self {
            Self::System { content } => ("system", (*content).to_owned()),
            Self::User { content } => (
                "user",
                content
                    .iter()
                    .map(ContentPart::describe)
                    .collect::<Vec<_>>()
                    .join("\n"),
            ),
        }
    }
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

    fn parse(body: &Value) -> Result<String> {
        assert_ok!(serde_json::from_value::<ChatResponse>(body.clone())).into_text()
    }

    #[test]
    fn response_text_is_first_choice_content() {
        let body = json!({
            "choices": [{ "message": { "role": "assistant", "content": "Box. Now." } }],
        });
        assert_ok_eq!(parse(&body), "Box. Now.");
    }

    #[test]
    fn notes_cut_off_at_the_token_limit_are_an_error() {
        let response = |finish_reason: &str| {
            assert_ok!(serde_json::from_value::<ChatResponse>(json!({
                "choices": [{
                    "message": { "content": "DELETE N1" },
                    "finish_reason": finish_reason,
                }],
            })))
        };
        assert_ok_eq!(response("stop").into_whole_text(), "DELETE N1");
        assert_matches!(
            response("length").into_whole_text(),
            Err(LlmError::Truncated)
        );
    }

    #[test]
    fn response_choice_error_is_reported() {
        let body = json!({
            "choices": [{ "error": { "code": 502, "message": "upstream died" } }],
        });
        assert_matches!(parse(&body), Err(LlmError::Provider(message)) if message == "upstream died");
    }

    #[test]
    fn response_without_text_is_empty() {
        for body in [
            json!({ "choices": [] }),
            json!({ "choices": [{ "message": { "content": null } }] }),
            json!({ "choices": [{ "message": { "content": "  \n" } }] }),
        ] {
            assert_matches!(parse(&body), Err(LlmError::EmptyResponse));
        }
    }
}
