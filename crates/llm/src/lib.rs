//! LLM-written media captions and in-character replies via `OpenRouter`.
//!
//! Media waits a bounded time for a [`Captioner`] result. A late caption
//! replaces the `comments.txt` caption the media went out with, and failures
//! keep that static caption, so captioning never blocks delivery for long.

mod error;
pub mod learned_lines;
mod media;
pub mod memory;
mod openrouter;
mod prompt;
pub mod prompt_store;
mod recent_chat;
pub mod reply_threads;
mod verdict;

pub use crate::{
    error::{LlmError, Result},
    media::LocalMedia,
    prompt::ReplyAnswer,
    recent_chat::RecentChatMessage,
};

use crate::{
    learned_lines::LearnedLines,
    media::{LabeledPart, MediaTools},
    memory::{add_memories, notes_system_prompt, parse_changes, render_batch},
    openrouter::{ContentPart, OpenRouterClient},
    prompt::{
        PromptContext, ReplyContext, STYLE_EXAMPLE_COUNT, caption_system_prompt, parse_reply,
        reply_system_prompt, sanitize_caption,
    },
    prompt_store::PromptStore,
    verdict::{VerdictContext, contains_figures, verdict_system_prompt},
};
use chrono::Utc;
use guenther_chat_messages::{Memories, MemoryBatch, MemoryStore, NoteChange};
use guenther_core::{
    comments::Comments,
    config::{OpenRouterConfig, Platform},
    ffmpeg::Ffmpeg,
    telemetry::{
        ErrorChain,
        posthog::{self, AiTrace},
    },
    utils::{MediaKind, one_line},
};
use guenther_web_page::WebPage;
use guenther_wrapped::PersonReport;
use rand::{RngExt, rng};
use std::{sync::Arc, time::Duration};
use teloxide::types::{ChatId, UserId};
use tracing::{debug, warn};
use url::Url;

/// Share of replies in which Guenther may also react, so reactions stay
/// occasional however often the model would add one
const REACTION_CHANCE: f64 = 0.15;

/// Number of media items behind `parts`, which are in item order. A video
/// sent as frames has several parts.
fn count_items(parts: &[LabeledPart]) -> usize {
    parts
        .chunk_by(|left, right| left.item_index == right.item_index)
        .count()
}

/// Start the AI Observability trace of one model turn for `user`, grouped by
/// `chat_id` into one session.
fn ai_trace(name: &'static str, user: Option<UserId>, chat_id: Option<i64>) -> AiTrace {
    AiTrace::new(
        name,
        user.map(|user| user.0.to_string()),
        chat_id.map(|chat_id| format!("chat-{chat_id}")),
    )
}

/// Everything the model sees about one shared link.
#[derive(Debug, Clone)]
pub struct CaptionRequest {
    pub chat_id: ChatId,
    pub platform: Platform,
    pub sender_id: Option<UserId>,
    pub sender_name: Option<String>,
    pub message_text: Option<String>,
    pub source_text: Option<String>,
    pub media: Vec<LocalMedia>,
}

/// Who wrote a message in a reply thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Speaker {
    Guenther,
    /// A chat member, by first name.
    Member(String),
}

impl Speaker {
    /// The speaker's name on one line, as prompts show it.
    fn label(&self) -> String {
        match self {
            Self::Guenther => "Guenther".to_owned(),
            Self::Member(name) => one_line(name),
        }
    }
}

/// One earlier message of a reply thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadMessage {
    pub speaker: Speaker,
    /// Text or caption; `None` for media sent without one.
    pub text: Option<String>,
}

/// A web page linked in the conversation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkedPage {
    pub url: Url,
    /// `None` when the page could not be read.
    pub page: Option<WebPage>,
}

/// What a chat member's message to Guenther responds to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Conversation {
    /// Earlier messages of the thread, oldest first, ending with Guenther's
    /// message that was replied to.
    Thread(Vec<ThreadMessage>),
    /// A mention of Guenther outside of a thread.
    Mention,
    /// A chat message the member asked Guenther to analyse with `/analysis`.
    Analysis(ThreadMessage),
}

/// Everything the model sees about a chat member's reply to Guenther.
#[derive(Debug, Clone)]
pub struct ReplyRequest {
    pub chat_id: ChatId,
    pub conversation: Conversation,
    /// Media of the member's message itself
    pub reply_media: Vec<LocalMedia>,
    /// Media Guenther posted when the thread started, or the media of the
    /// analysed message.
    pub media: Vec<LocalMedia>,
    pub replier_id: Option<UserId>,
    pub replier_name: Option<String>,
    /// The member's message, or the question asked with `/analysis`.
    pub reply_text: String,
    /// Whether the member replied with a sticker, which `reply_text` names
    /// by its emoji
    pub reply_is_sticker: bool,
    /// Recent messages in the chat, oldest first, as background
    pub recent_chat: Vec<RecentChatMessage>,
    /// The page the chat member linked, if any.
    pub linked_page: Option<LinkedPage>,
    /// Emoji of the stickers the answer may add; empty for no stickers.
    pub sticker_emoji: Vec<String>,
}

/// Writes captions in Guenther's voice from post context and media.
#[derive(Debug, Clone)]
pub struct Captioner {
    client: OpenRouterClient,
    tools: MediaTools,
    comments: Arc<Comments>,
    prompts: PromptStore,
    learned_lines: LearnedLines,
    memory: MemoryStore,
    initial_wait: Duration,
    /// The bot owner, whom Guenther does not insult.
    owner: Option<UserId>,
}

impl Captioner {
    /// Build a captioner that takes its style examples from `comments` and
    /// `learned_lines`, its system prompts from `prompts`, and its notes on
    /// chats and members from `memory`, and goes easy on `owner`.
    ///
    /// # Errors
    ///
    /// Returns an error if the HTTP client cannot be built.
    pub fn new(
        config: &OpenRouterConfig,
        ffmpeg: Ffmpeg,
        comments: Arc<Comments>,
        prompts: PromptStore,
        learned_lines: LearnedLines,
        memory: MemoryStore,
        owner: Option<UserId>,
    ) -> Result<Self> {
        Ok(Self {
            client: OpenRouterClient::new(&config.api_key, &config.model)?,
            tools: MediaTools::new(ffmpeg, config.video_input),
            comments,
            prompts,
            learned_lines,
            memory,
            initial_wait: config.caption_wait,
            owner,
        })
    }

    fn is_owner(&self, user: Option<UserId>) -> bool {
        user.is_some() && user == self.owner
    }

    /// Report every model call to `posthog` as AI Observability events, when
    /// there is a client.
    #[must_use]
    pub fn with_posthog(mut self, posthog: Option<Arc<posthog::Client>>) -> Self {
        self.client = self.client.with_posthog(posthog);
        self
    }

    /// The store the system prompts come from.
    pub const fn prompts(&self) -> &PromptStore {
        &self.prompts
    }

    /// The store of Guenther's answers that the chats' reactions rate.
    pub const fn learned_lines(&self) -> &LearnedLines {
        &self.learned_lines
    }

    /// Well-received answers from `chat_id` and enough `comments.txt` lines to
    /// make `STYLE_EXAMPLE_COUNT` style examples. Without learned lines, or
    /// when they cannot be read, all of them come from `comments.txt`.
    async fn style_examples(&self, chat_id: ChatId) -> (Vec<String>, Vec<&str>) {
        let learned = self
            .learned_lines
            .sample(chat_id)
            .await
            .unwrap_or_else(|err| {
                warn!(error = %ErrorChain(&err), "Failed to load the learned style examples");
                Vec::new()
            });
        let comments = self
            .comments
            .sample(STYLE_EXAMPLE_COUNT.saturating_sub(learned.len()));
        (learned, comments)
    }

    /// The `OpenRouter` model id that writes the captions.
    pub fn model(&self) -> &str {
        self.client.model()
    }

    /// How long media waits for a caption before it is sent with a static one.
    pub const fn initial_wait(&self) -> Duration {
        self.initial_wait
    }

    /// Number of leading media items the model will look at, so callers only
    /// fetch those.
    pub fn visual_item_count(&self, kinds: impl IntoIterator<Item = MediaKind>) -> usize {
        self.tools.plan(kinds).len()
    }

    /// Ask the model for one caption line.
    ///
    /// Media items that cannot be prepared are skipped; the request still
    /// goes out with the remaining context.
    ///
    /// # Errors
    ///
    /// Returns an error if the prompts cannot be loaded, the request fails,
    /// or the reply is not a usable caption.
    pub async fn caption(&self, request: &CaptionRequest) -> Result<String> {
        let (visuals, (learned_lines, style_examples), active_prompts, memories) = tokio::join!(
            self.tools.prepare(&request.media),
            self.style_examples(request.chat_id),
            self.prompts.active_set(),
            self.recall(request.chat_id, request.sender_id),
        );
        let active_prompts = active_prompts?;
        let context = PromptContext {
            platform: request.platform,
            sender_name: request.sender_name.as_deref(),
            sender_is_owner: self.is_owner(request.sender_id),
            message_text: request.message_text.as_deref(),
            source_text: request.source_text.as_deref(),
            style_examples: &style_examples,
            learned_lines: &learned_lines,
            visual_count: count_items(&visuals),
        };

        let mut system = caption_system_prompt(&active_prompts);
        let mut context = context.render();
        add_memories(&mut system, &mut context, &memories, "sender");
        let trace = ai_trace("caption", request.sender_id, Some(request.chat_id.0));
        self.complete(&system, context, visuals, &trace).await
    }

    /// Ask the model for Guenther's one-line answer to a reply, with an
    /// optional sticker and reaction.
    ///
    /// Media items that cannot be prepared are skipped; the request still
    /// goes out with the remaining context.
    ///
    /// # Errors
    ///
    /// Returns an error if the prompts cannot be loaded, the request fails,
    /// or the answer is not usable.
    pub async fn reply(&self, request: &ReplyRequest) -> Result<ReplyAnswer> {
        // The member's own media comes first, so it is what the visual budget
        // covers in full.
        let media = request.reply_media.iter().chain(&request.media);
        let (visuals, (learned_lines, style_examples), active_prompts, memories) = tokio::join!(
            self.tools.prepare(media),
            self.style_examples(request.chat_id),
            self.prompts.active_set(),
            self.recall(request.chat_id, request.replier_id),
        );
        let active_prompts = active_prompts?;
        let split = visuals.partition_point(|visual| visual.item_index < request.reply_media.len());
        let (reply_visuals, thread_visuals) = visuals.split_at(split);
        let context = ReplyContext {
            conversation: &request.conversation,
            replier_name: request.replier_name.as_deref(),
            replier_is_owner: self.is_owner(request.replier_id),
            reply_text: &request.reply_text,
            reply_is_sticker: request.reply_is_sticker,
            recent_chat: &request.recent_chat,
            linked_page: request.linked_page.as_ref(),
            style_examples: &style_examples,
            learned_lines: &learned_lines,
            reply_visual_count: count_items(reply_visuals),
            visual_count: count_items(thread_visuals),
        };
        let may_react = rng().random_bool(REACTION_CHANCE);
        let mut system = reply_system_prompt(&active_prompts, &request.sticker_emoji, may_react);
        let mut context = context.render();
        add_memories(&mut system, &mut context, &memories, "chat member");
        let trace = ai_trace("reply", request.replier_id, Some(request.chat_id.0));
        let answer = self.request(&system, context, visuals, &trace).await?;
        let mut reply = parse_reply(&answer, &request.sticker_emoji)
            .ok_or(LlmError::UnusableCaption(answer))?;
        // The model can copy the tag from earlier answers without the offer
        if !may_react {
            reply.reaction = None;
        }
        Ok(reply)
    }

    /// Ask the model for Guenther's verdict on `person`'s `season`, from
    /// their stats alone.
    ///
    /// # Errors
    ///
    /// Returns an error if the prompts cannot be loaded, the request fails,
    /// or the verdict is not usable, such as when it states a figure.
    pub async fn verdict(&self, season: u32, person: &PersonReport) -> Result<String> {
        let style_examples = self.comments.sample(STYLE_EXAMPLE_COUNT);
        let user = u64::try_from(person.user_id).ok().map(UserId);
        let context = VerdictContext {
            season,
            person,
            member_is_owner: self.is_owner(user),
            style_examples: &style_examples,
        };
        let system = verdict_system_prompt(&self.prompts.active_set().await?);
        let trace = ai_trace("verdict", user, None);
        let verdict = self
            .complete(&system, context.render(), Vec::new(), &trace)
            .await?;
        if contains_figures(&verdict) {
            return Err(LlmError::UnusableVerdict(verdict));
        }
        Ok(verdict)
    }

    /// Ask the model which notes on the chat and its members to change after
    /// the messages of `batch`.
    ///
    /// # Errors
    ///
    /// Returns an error if the request fails or the answer has no changes.
    pub async fn take_notes(&self, batch: &MemoryBatch) -> Result<Vec<NoteChange>> {
        let trace = ai_trace("take_notes", None, Some(batch.chat_id));
        let answer = self
            .client
            .complete_notes(
                &notes_system_prompt(),
                render_batch(batch, Utc::now()),
                &trace,
            )
            .await?;
        parse_changes(&answer, batch).ok_or(LlmError::UnusableNotes)
    }

    /// The notes on `chat_id` and on `member` there; none when they cannot be
    /// read, since a caption or reply works without them.
    async fn recall(&self, chat_id: ChatId, member: Option<UserId>) -> Memories {
        self.memory
            .recall(chat_id, member)
            .await
            .unwrap_or_else(|err| {
                warn!(error = %ErrorChain(&err), "Failed to load Guenther's notes");
                Memories::default()
            })
    }

    /// Ask the model for one line of text.
    async fn complete(
        &self,
        system: &str,
        context: String,
        visuals: Vec<LabeledPart>,
        trace: &AiTrace,
    ) -> Result<String> {
        let reply = self.request(system, context, visuals, trace).await?;
        sanitize_caption(&reply).ok_or(LlmError::UnusableCaption(reply))
    }

    /// The model's raw output for `context` and `visuals`.
    async fn request(
        &self,
        system: &str,
        context: String,
        visuals: Vec<LabeledPart>,
        trace: &AiTrace,
    ) -> Result<String> {
        let mut parts = vec![ContentPart::text(context)];
        for visual in visuals {
            parts.push(ContentPart::text(visual.label));
            parts.push(visual.part);
        }

        debug!(
            model = self.client.model(),
            part_count = parts.len(),
            "Requesting LLM completion"
        );
        self.client.complete(system, parts, trace).await
    }
}
