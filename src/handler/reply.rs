use crate::{
    handler::{
        caption::fetch_cached,
        delivery::extract_cached_media,
        recent_chat::{RecentChat, Trigger},
    },
    stickers::Stickers,
};
use chrono::{DateTime, Utc};
use guenther_core::{
    telegram_file::TelegramFiles,
    telemetry::ErrorChain,
    utils::{MediaKind, normalize_emoji, replied_to, text_or_caption},
};
use guenther_llm::{
    Captioner, Conversation, LinkedPage, LlmError, ReplyAnswer, ReplyRequest, Speaker,
    ThreadMessage,
    prompt_store::PromptStore,
    reply_threads::{BotMessage, Exchange, Parent, ReplyThreads, Thread},
};
use guenther_media::cache::CachedMedia;
use guenther_web_page::PageFetcher;
use std::{
    collections::{HashMap, hash_map::Entry},
    io,
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant},
};
use teloxide::{
    Bot, RequestError,
    prelude::*,
    types::{
        ChatId, InputFile, MessageEntityKind, MessageId, ReactionType, ReplyParameters, Sticker,
        StickerFormat, User, UserId,
    },
};
use tempfile::tempdir;
use thiserror::Error;
use tracing::{Instrument, debug, info, warn};
use url::Url;

#[derive(Debug, Error)]
enum ReplyError {
    #[error(transparent)]
    Llm(#[from] LlmError),

    #[error("I/O error: {0}")]
    Io(#[from] io::Error),

    #[error("Telegram request failed: {0}")]
    Telegram(#[from] RequestError),

    #[error("The answer is a sticker that the set does not have")]
    MissingSticker,
}

/// A person's message addressed to the bot, by replying to one of its
/// messages, by mentioning its `@username`, or with `/analysis`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotReply {
    chat_id: ChatId,
    /// The message the bot's answer replies to.
    message_id: MessageId,
    /// When the person's message was sent
    sent_at: DateTime<Utc>,
    replier_id: UserId,
    replier_name: String,
    reply_text: String,
    /// The GIF the person replied with
    reply_media: Option<CachedMedia>,
    target: ReplyTarget,
    /// Web page to read before answering.
    link: Option<Url>,
}

/// What a [`BotReply`] responds to.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ReplyTarget {
    /// The bot's message that was replied to.
    Thread(BotMessage),
    Mention,
    Analysis {
        /// The message that `/analysis` replied to.
        subject: AnalysedMessage,
        /// The `/analysis` message itself.
        request_id: MessageId,
        /// The request as remembered in the thread, with its question.
        request_text: String,
    },
}

/// A chat message the bot is asked to analyse.
#[derive(Debug, Clone, PartialEq, Eq)]
struct AnalysedMessage {
    message_id: MessageId,
    /// Its sender; `None` for Guenther's messages and channel posts
    member_id: Option<UserId>,
    message: ThreadMessage,
    media: Option<CachedMedia>,
}

impl BotReply {
    /// Detect a non-bot user's text, sticker, or GIF reply to a message sent
    /// by `bot_id`, or a text message that mentions `@bot_name`. A reply to
    /// the bot wins over a mention in the same message. A sticker reads as
    /// its emoji, and a GIF as `(GIF)` with its caption.
    ///
    /// Only the immediate parent is available, since Telegram does not nest
    /// `reply_to_message`; [`ReplyThreads`] recovers the rest of the thread.
    ///
    /// A mention in reply to someone else's message asks for an analysis of
    /// that message, like `/analysis`, but the answer replies to the mention.
    ///
    /// The first link of the message is read before answering. An analysis
    /// without one falls back to the analysed message, so `@bot thoughts?`
    /// on someone else's link reads that link.
    pub fn detect(msg: &Message, bot_id: UserId, bot_name: &str) -> Option<Self> {
        let sender = human_sender(msg)?;
        let replied_to = replied_to(msg);
        let bot_parent =
            replied_to.filter(|parent| parent.from.as_ref().is_some_and(|user| user.id == bot_id));
        let reply_text = if let Some(text) = msg.text().filter(|text| !text.trim().is_empty()) {
            text.to_owned()
        } else {
            bot_parent?;
            msg.sticker()
                .map(sticker_label)
                .or_else(|| gif_label(msg))?
        };
        let target = match (bot_parent, replied_to) {
            (Some(parent), _) => ReplyTarget::Thread(BotMessage {
                message_id: parent.id,
                text: text_or_caption(parent).map(str::to_owned).or_else(|| {
                    let emoji = parent.sticker()?.emoji.as_deref()?;
                    Some(sticker_text(emoji))
                }),
                media: extract_cached_media(parent, MediaKind::Video)
                    .or_else(|| extract_cached_media(parent, MediaKind::Image)),
            }),
            (None, _) if !mentions(msg, bot_name) => return None,
            (None, Some(subject)) => ReplyTarget::Analysis {
                subject: AnalysedMessage::new(subject, bot_id),
                request_id: msg.id,
                request_text: reply_text.clone(),
            },
            (None, None) => ReplyTarget::Mention,
        };
        let link = first_link(msg).or_else(|| {
            replied_to
                .filter(|_| matches!(target, ReplyTarget::Analysis { .. }))
                .and_then(first_link)
        });
        Some(Self {
            chat_id: msg.chat.id,
            message_id: msg.id,
            sent_at: msg.date,
            replier_id: sender.id,
            replier_name: sender.first_name.clone(),
            reply_text,
            reply_media: gif_media(msg),
            target,
            link,
        })
    }

    /// Build the `/analysis` request in `msg` with `question`, or `None`
    /// when `msg` does not reply to a message or comes from a bot.
    ///
    /// The answer replies to the analysed message. The first link of `msg`,
    /// or else of the analysed message, is read before answering.
    pub fn analysis(msg: &Message, bot_id: UserId, question: &str) -> Option<Self> {
        let sender = human_sender(msg)?;
        let subject = replied_to(msg)?;
        Some(Self {
            chat_id: msg.chat.id,
            message_id: subject.id,
            sent_at: msg.date,
            replier_id: sender.id,
            replier_name: sender.first_name.clone(),
            reply_text: question.trim().to_owned(),
            reply_media: None,
            target: ReplyTarget::Analysis {
                subject: AnalysedMessage::new(subject, bot_id),
                request_id: msg.id,
                request_text: format!("/analysis {}", question.trim())
                    .trim_end()
                    .to_owned(),
            },
            link: first_link(msg).or_else(|| first_link(subject)),
        })
    }

    /// The person's message, which is not the one an `/analysis` answer
    /// replies to.
    const fn trigger(&self) -> Trigger {
        let message_id = match &self.target {
            ReplyTarget::Analysis { request_id, .. } => *request_id,
            ReplyTarget::Thread(_) | ReplyTarget::Mention => self.message_id,
        };
        Trigger {
            chat_id: self.chat_id,
            message_id,
            sent_at: self.sent_at,
        }
    }

    /// The exchange to remember once `answer` was sent with `text`, so
    /// replies to the answer keep its context. An analysis is remembered as
    /// the analysed message, the `/analysis` request, and the answer.
    fn exchange<'a>(
        &'a self,
        answer: &'a Message,
        text: &'a str,
        media: Option<&'a CachedMedia>,
    ) -> Exchange<'a> {
        let (parent, member_message_id, member_text) = match &self.target {
            ReplyTarget::Thread(parent) => (
                Some(Parent::from(parent)),
                self.message_id,
                self.reply_text.as_str(),
            ),
            ReplyTarget::Mention => (None, self.message_id, self.reply_text.as_str()),
            ReplyTarget::Analysis {
                subject,
                request_id,
                request_text,
            } => (
                Some(Parent {
                    message_id: subject.message_id,
                    member_name: match &subject.message.speaker {
                        Speaker::Guenther => None,
                        Speaker::Member(name) => Some(name),
                    },
                    member_id: subject.member_id,
                    text: subject.message.text.as_deref(),
                    media: subject.media.as_ref(),
                }),
                *request_id,
                request_text.as_str(),
            ),
        };
        Exchange {
            chat_id: self.chat_id,
            parent,
            member_message_id,
            member_id: self.replier_id,
            member_name: &self.replier_name,
            member_text,
            answer_message_id: answer.id,
            answer_text: text,
            follow_up: None,
            media,
            at: Utc::now(),
        }
    }
}

impl AnalysedMessage {
    /// `msg` with its text and media, attributed to Guenther when `bot_id`
    /// sent it. A sticker reads as its emoji.
    fn new(msg: &Message, bot_id: UserId) -> Self {
        let speaker = match &msg.from {
            Some(user) if user.id == bot_id => Speaker::Guenther,
            Some(user) => Speaker::Member(user.first_name.clone()),
            None => Speaker::Member(
                msg.sender_chat
                    .as_ref()
                    .and_then(|chat| chat.title())
                    .unwrap_or("Someone")
                    .to_owned(),
            ),
        };
        Self {
            message_id: msg.id,
            member_id: msg
                .from
                .as_ref()
                .map(|user| user.id)
                .filter(|&user_id| user_id != bot_id),
            message: ThreadMessage {
                speaker,
                text: text_or_caption(msg)
                    .map(str::to_owned)
                    .or_else(|| msg.sticker().map(sticker_label)),
            },
            media: analysed_media(msg),
        }
    }
}

/// The person who sent `msg`, or `None` for bots and channels.
fn human_sender(msg: &Message) -> Option<&User> {
    msg.from.as_ref().filter(|user| !user.is_bot)
}

/// The GIF of `msg`, which Telegram sends as a silent MP4
fn gif_media(msg: &Message) -> Option<CachedMedia> {
    msg.animation().map(|animation| CachedMedia {
        kind: MediaKind::Video,
        file_id: animation.file.id.0.clone(),
    })
}

/// The photo, video, GIF, or sticker of `msg`
fn analysed_media(msg: &Message) -> Option<CachedMedia> {
    extract_cached_media(msg, MediaKind::Video)
        .or_else(|| gif_media(msg))
        .or_else(|| extract_cached_media(msg, MediaKind::Image))
        .or_else(|| msg.sticker().and_then(sticker_media))
}

/// The media the model sees for `sticker`: the sticker itself, or the
/// thumbnail of an animated (Lottie) sticker, which the model cannot read
fn sticker_media(sticker: &Sticker) -> Option<CachedMedia> {
    let (kind, file) = match sticker.format() {
        StickerFormat::Static => (MediaKind::Image, &sticker.file),
        StickerFormat::Video => (MediaKind::Video, &sticker.file),
        StickerFormat::Animated => (MediaKind::Image, &sticker.thumbnail.as_ref()?.file),
    };
    Some(CachedMedia {
        kind,
        file_id: file.id.0.clone(),
    })
}

/// The first http(s) link in the text or caption of `msg`, including bare
/// domains Telegram recognizes and links hidden behind text.
fn first_link(msg: &Message) -> Option<Url> {
    msg.parse_entities()
        .or_else(|| msg.parse_caption_entities())
        .into_iter()
        .flatten()
        .find_map(|entity| {
            let url = match entity.kind() {
                MessageEntityKind::Url if entity.text().contains("://") => {
                    Url::parse(entity.text()).ok()?
                }
                MessageEntityKind::Url => Url::parse(&format!("https://{}", entity.text())).ok()?,
                MessageEntityKind::TextLink { url } => url.clone(),
                _ => return None,
            };
            matches!(url.scheme(), "http" | "https").then_some(url)
        })
}

/// Whether the text of `msg` mentions `@bot_name`. Telegram usernames are
/// case-insensitive.
fn mentions(msg: &Message, bot_name: &str) -> bool {
    msg.parse_entities().into_iter().flatten().any(|entity| {
        matches!(entity.kind(), MessageEntityKind::Mention)
            && entity
                .text()
                .strip_prefix('@')
                .is_some_and(|name| name.eq_ignore_ascii_case(bot_name))
    })
}

/// Answers replies to and mentions of the bot in character, at most once per
/// cooldown in each chat, keeping the context of earlier replies.
#[derive(Debug, Clone)]
pub struct ReplyResponder {
    captioner: Captioner,
    files: TelegramFiles,
    threads: ReplyThreads,
    pages: PageFetcher,
    bot_id: UserId,
    bot_name: Arc<str>,
    cooldown: ChatCooldown,
    /// Stickers the answers may add.
    stickers: Option<Stickers>,
    /// Source of the recent chat sent as background
    recent_chat: Option<RecentChat>,
}

impl ReplyResponder {
    pub fn new(
        captioner: Captioner,
        files: TelegramFiles,
        threads: ReplyThreads,
        pages: PageFetcher,
        bot_id: UserId,
        bot_name: Arc<str>,
        cooldown: Duration,
    ) -> Self {
        Self {
            captioner,
            files,
            threads,
            pages,
            bot_id,
            bot_name,
            cooldown: ChatCooldown::new(cooldown),
            stickers: None,
            recent_chat: None,
        }
    }

    /// Let the model add a sticker from `stickers` to its answers; `None`
    /// offers no stickers.
    #[must_use]
    pub fn with_stickers(self, stickers: Option<Stickers>) -> Self {
        Self { stickers, ..self }
    }

    /// Show the model the recent messages from `recent_chat` with every
    /// message it answers.
    #[must_use]
    pub fn with_recent_chat(self, recent_chat: RecentChat) -> Self {
        Self {
            recent_chat: Some(recent_chat),
            ..self
        }
    }

    /// The message in `msg` when it replies to one of this bot's messages or
    /// mentions the bot.
    pub fn detect(&self, msg: &Message) -> Option<BotReply> {
        BotReply::detect(msg, self.bot_id, &self.bot_name)
    }

    /// The store of the system prompts, edited with `/prompt`.
    pub const fn prompts(&self) -> &PromptStore {
        self.captioner.prompts()
    }

    /// The `/analysis` request in `msg`; see [`BotReply::analysis`].
    pub fn analysis(&self, msg: &Message, question: &str) -> Option<BotReply> {
        BotReply::analysis(msg, self.bot_id, question)
    }

    /// Answer `reply` in the background. Replies and analyses during the
    /// chat's cooldown are dropped, and failures are only logged.
    pub fn answer(&self, bot: &Bot, reply: BotReply) {
        if !self.cooldown.try_start(reply.chat_id, Instant::now()) {
            debug!("Skipping in-character reply; the chat is cooling down");
            return;
        }
        let responder = self.clone();
        let bot = bot.clone();
        tokio::spawn(
            async move {
                let started_at = Instant::now();
                match responder.send_answer(&bot, reply).await {
                    Ok(()) => info!(elapsed = ?started_at.elapsed(), "Sent in-character reply"),
                    Err(err) => warn!(
                        error = %ErrorChain(&err),
                        elapsed = ?started_at.elapsed(),
                        "In-character reply failed"
                    ),
                }
            }
            .in_current_span(),
        );
    }

    async fn send_answer(&self, bot: &Bot, reply: BotReply) -> Result<(), ReplyError> {
        let ((conversation, media, recent_chat), linked_page) =
            tokio::join!(self.chat_context(&reply), self.linked_page(&reply));
        // Separate directories, since each fetch names its files from 1.
        let (reply_dir, thread_dir) = (tempdir()?, tempdir()?);
        let (reply_media, thread_media) = tokio::join!(
            fetch_cached(
                bot,
                &self.files,
                reply.reply_media.clone(),
                reply_dir.path()
            ),
            fetch_cached(bot, &self.files, media.clone(), thread_dir.path()),
        );
        let request = ReplyRequest {
            chat_id: reply.chat_id,
            conversation,
            reply_media,
            media: thread_media,
            replier_id: Some(reply.replier_id),
            replier_name: Some(reply.replier_name.clone()),
            reply_text: reply.reply_text.clone(),
            recent_chat,
            linked_page,
            sticker_emoji: self.stickers.as_ref().map_or_default(Stickers::emoji),
        };
        let answer = self.captioner.reply(&request).await?;
        if let Some(reaction) = answer.reaction {
            react(bot, &reply, reaction).await;
        }
        let answer_text = answer.text.clone();
        let sent = send(bot, self.stickers.as_ref(), &reply, answer).await?;

        let mut exchange = reply.exchange(&sent.message, &sent.text, media.as_ref());
        exchange.follow_up = sent
            .sticker
            .as_ref()
            .map(|(message_id, text)| (*message_id, text.as_str()));
        if let Err(err) = self.threads.record(&exchange).await {
            warn!(error = %ErrorChain(&err), "Failed to remember the reply thread");
        }
        // Sticker-only answers have no line to learn from.
        if let Some(text) = answer_text
            && let Err(err) = self
                .captioner
                .learned_lines()
                .record(reply.chat_id, sent.message.id, &text)
                .await
        {
            warn!(error = %ErrorChain(&err), "Failed to keep the answer as a style example");
        }
        Ok(())
    }

    /// The page `reply` links, with what could be read from it.
    async fn linked_page(&self, reply: &BotReply) -> Option<LinkedPage> {
        let url = reply.link.clone()?;
        let page = self
            .pages
            .fetch(&url)
            .await
            .inspect_err(
                |err| info!(error = %ErrorChain(err), %url, "Could not read the linked page"),
            )
            .ok();
        Some(LinkedPage { url, page })
    }

    /// The conversation `reply` continues, with its media, and the other
    /// recent messages of the chat.
    async fn chat_context(
        &self,
        reply: &BotReply,
    ) -> (Conversation, Option<CachedMedia>, Vec<ThreadMessage>) {
        let (conversation, media, shown) = self.conversation(reply).await;
        let recent_chat = match &self.recent_chat {
            Some(recent_chat) => recent_chat.before(reply.trigger(), &shown).await,
            None => Vec::new(),
        };
        (conversation, media, recent_chat)
    }

    /// The conversation `reply` continues, with its media and the ids of its
    /// messages. A thread falls back to the replied-to message alone when the
    /// stored thread cannot be read.
    async fn conversation(
        &self,
        reply: &BotReply,
    ) -> (Conversation, Option<CachedMedia>, Vec<MessageId>) {
        match &reply.target {
            ReplyTarget::Thread(parent) => {
                let thread = self
                    .threads
                    .thread(reply.chat_id, parent, Utc::now())
                    .await
                    .unwrap_or_else(|err| {
                        warn!(error = %ErrorChain(&err), "Failed to load the reply thread");
                        Thread::opening(parent)
                    });
                (
                    Conversation::Thread(thread.messages),
                    thread.media,
                    thread.message_ids,
                )
            }
            ReplyTarget::Mention => (Conversation::Mention, None, Vec::new()),
            ReplyTarget::Analysis { subject, .. } => (
                Conversation::Analysis(subject.message.clone()),
                subject.media.clone(),
                vec![subject.message_id],
            ),
        }
    }
}

/// Guenther's messages for one answer, as remembered in its thread.
#[derive(Debug)]
struct SentAnswer {
    message: Message,
    text: String,
    /// The sticker that followed a text answer, with its text.
    sticker: Option<(MessageId, String)>,
}

/// How a sticker tagged with `emoji` is remembered in a thread.
pub fn sticker_text(emoji: &str) -> String {
    format!("(sticker {})", normalize_emoji(emoji))
}

/// How a member's `sticker` reads, by its emoji when it has one
fn sticker_label(sticker: &Sticker) -> String {
    sticker
        .emoji
        .as_deref()
        .map_or_else(|| "(sticker)".to_owned(), sticker_text)
}

/// How a member's GIF in `msg` reads, with its caption when it has one
fn gif_label(msg: &Message) -> Option<String> {
    msg.animation()?;
    Some(
        format!("(GIF) {}", msg.caption().unwrap_or_default())
            .trim_end()
            .to_owned(),
    )
}

/// Send `answer` as a reply to `reply`, with its sticker from `stickers`. A
/// sticker after a text answer only follows it.
async fn send(
    bot: &Bot,
    stickers: Option<&Stickers>,
    reply: &BotReply,
    answer: ReplyAnswer,
) -> Result<SentAnswer, ReplyError> {
    let sticker = answer.sticker.and_then(|emoji| {
        let file_id = stickers?.for_emoji(&emoji);
        if file_id.is_none() {
            warn!(%emoji, "The answer's sticker is not in the set");
        }
        Some((emoji, file_id?))
    });
    let reply_to = ReplyParameters::new(reply.message_id);
    match (answer.text, sticker) {
        (Some(text), sticker) => {
            let sent = bot
                .send_message(reply.chat_id, &text)
                .reply_parameters(reply_to)
                .await?;
            let sticker = match sticker {
                Some((emoji, file_id)) => bot
                    .send_sticker(reply.chat_id, InputFile::file_id(file_id))
                    .await
                    .inspect_err(|err| {
                        warn!(error = %ErrorChain(err), "Failed to send the answer's sticker");
                    })
                    .ok()
                    .map(|sticker| (sticker.id, sticker_text(&emoji))),
                None => None,
            };
            Ok(SentAnswer {
                message: sent,
                text,
                sticker,
            })
        }
        (None, Some((emoji, file_id))) => {
            let sent = bot
                .send_sticker(reply.chat_id, InputFile::file_id(file_id))
                .reply_parameters(reply_to)
                .await?;
            Ok(SentAnswer {
                message: sent,
                text: sticker_text(&emoji),
                sticker: None,
            })
        }
        (None, None) => Err(ReplyError::MissingSticker),
    }
}

/// React to the message `reply` answers with `emoji`. Failures, such as a
/// chat that does not allow the reaction, are only logged.
async fn react(bot: &Bot, reply: &BotReply, emoji: &str) {
    let reaction = ReactionType::Emoji {
        emoji: emoji.to_owned(),
    };
    if let Err(err) = bot
        .set_message_reaction(reply.chat_id, reply.message_id)
        .reaction([reaction])
        .await
    {
        info!(error = %ErrorChain(&err), emoji, "Could not react to the message");
    }
}

/// Allows one start per chat in every `interval`.
#[derive(Debug, Clone)]
struct ChatCooldown {
    interval: Duration,
    last_started: Arc<Mutex<HashMap<ChatId, Instant>>>,
}

impl ChatCooldown {
    fn new(interval: Duration) -> Self {
        Self {
            interval,
            last_started: Arc::default(),
        }
    }

    /// Record a start in `chat_id` at `now`, or return `false` while the
    /// chat's previous start is less than `interval` ago.
    fn try_start(&self, chat_id: ChatId, now: Instant) -> bool {
        let mut last_started = self
            .last_started
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        // Keeps the map limited to chats that are still cooling down.
        last_started.retain(|_, started| now.saturating_duration_since(*started) < self.interval);
        match last_started.entry(chat_id) {
            Entry::Occupied(_) => false,
            Entry::Vacant(entry) => {
                entry.insert(now);
                true
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use claims::{assert_matches, assert_none, assert_ok, assert_some, assert_some_eq};
    use rstest::rstest;
    use serde_json::{Value, json};

    const BOT_ID: UserId = UserId(42);
    const BOT_NAME: &str = "guenther_steiner_bot";
    const CHAT_ID: ChatId = ChatId(-100_123);

    fn user(id: u64, is_bot: bool) -> Value {
        json!({ "id": id, "is_bot": is_bot, "first_name": "Kristofers" })
    }

    fn person() -> Value {
        user(7, false)
    }

    fn bot_message(content: &Value) -> Value {
        let mut message = json!({
            "message_id": 1,
            "date": 1_700_000_000,
            "chat": { "id": CHAT_ID.0, "type": "supergroup", "title": "Pit wall" },
            "from": user(BOT_ID.0, true),
        });
        extend(&mut message, content);
        message
    }

    fn message(from: &Value, content: &Value) -> Message {
        let mut message = json!({
            "message_id": 2,
            "date": 1_700_000_060,
            "chat": { "id": CHAT_ID.0, "type": "supergroup", "title": "Pit wall" },
            "from": from,
        });
        extend(&mut message, content);
        assert_ok!(serde_json::from_value(message))
    }

    fn extend(message: &mut Value, content: &Value) {
        let fields = assert_some!(message.as_object_mut());
        fields.extend(assert_some!(content.as_object()).clone());
    }

    fn expected_reply(bot_message: Option<&str>, bot_media: Option<CachedMedia>) -> BotReply {
        BotReply {
            chat_id: CHAT_ID,
            message_id: MessageId(2),
            sent_at: assert_some!(DateTime::from_timestamp(1_700_000_060, 0)),
            replier_id: UserId(7),
            replier_name: "Kristofers".to_owned(),
            reply_text: "why box now?".to_owned(),
            reply_media: None,
            target: ReplyTarget::Thread(BotMessage {
                message_id: MessageId(1),
                text: bot_message.map(str::to_owned),
                media: bot_media,
            }),
            link: None,
        }
    }

    fn detect(content: &Value) -> Option<BotReply> {
        BotReply::detect(&message(&person(), content), BOT_ID, BOT_NAME)
    }

    fn sticker_json(file_id: &str, emoji: &str) -> Value {
        json!({
            "file_id": file_id, "file_unique_id": file_id, "type": "regular",
            "width": 512, "height": 512, "is_animated": false, "is_video": false,
            "emoji": emoji,
        })
    }

    /// The fields of a GIF message; Telegram also sets `document` on them
    fn gif_json() -> Value {
        json!({
            "animation": {
                "file_id": "gif", "file_unique_id": "g", "file_size": 4,
                "width": 480, "height": 270, "duration": 2, "mime_type": "video/mp4",
            },
            "document": { "file_id": "gif", "file_unique_id": "g", "file_size": 4 },
        })
    }

    fn photo_json(file_id: &str, width: u32, height: u32) -> Value {
        json!({ "file_id": file_id, "file_unique_id": file_id, "file_size": 1, "width": width, "height": height })
    }

    fn topic_fields() -> Value {
        json!({
            "message_thread_id": 5,
            "is_topic_message": true,
            "reply_to_message": bot_message(&json!({
                "message_id": 5,
                "message_thread_id": 5,
                "is_topic_message": true,
                "forum_topic_created": { "name": "Race day", "icon_color": 7_322_096 },
            })),
        })
    }

    #[rstest]
    #[case::text(
        json!({ "text": "why box now?" }),
        json!({ "text": "Box. Now." }),
        "why box now?",
        Some("Box. Now."),
        None,
    )]
    #[case::bot_sticker(
        json!({ "text": "why box now?" }),
        json!({ "sticker": sticker_json("angry-sticker", "😡\u{FE0F}") }),
        "why box now?",
        Some("(sticker 😡)"),
        None,
    )]
    #[case::member_sticker(
        json!({ "sticker": sticker_json("scream-sticker", "😱") }),
        json!({ "text": "Box. Now." }),
        "(sticker 😱)",
        Some("Box. Now."),
        None,
    )]
    #[case::member_gif(gif_json(), json!({ "text": "Box. Now." }), "(GIF)", Some("Box. Now."), None)]
    #[case::member_gif_with_caption(
        {
            let mut content = gif_json();
            extend(&mut content, &json!({ "caption": "why box now?" }));
            content
        },
        json!({ "text": "Box. Now." }),
        "(GIF) why box now?",
        Some("Box. Now."),
        None,
    )]
    #[case::photo_largest_size(
        json!({ "text": "why box now?" }),
        json!({
            "caption": "We look like wankers.",
            "photo": [photo_json("small", 90, 60), photo_json("large", 1280, 853)],
        }),
        "why box now?",
        Some("We look like wankers."),
        Some(CachedMedia { kind: MediaKind::Image, file_id: "large".to_owned() }),
    )]
    #[case::video(
        json!({ "text": "why box now?" }),
        json!({
            "video": {
                "file_id": "clip", "file_unique_id": "c", "file_size": 3,
                "width": 720, "height": 1280, "duration": 12, "mime_type": "video/mp4",
            },
        }),
        "why box now?",
        None,
        Some(CachedMedia { kind: MediaKind::Video, file_id: "clip".to_owned() }),
    )]
    fn detects_reply_to_bot_message(
        #[case] mut content: Value,
        #[case] bot_content: Value,
        #[case] reply_text: &str,
        #[case] bot_text: Option<&str>,
        #[case] bot_media: Option<CachedMedia>,
    ) {
        extend(
            &mut content,
            &json!({ "reply_to_message": bot_message(&bot_content) }),
        );
        let reply_media = content.get("animation").map(|_| CachedMedia {
            kind: MediaKind::Video,
            file_id: "gif".to_owned(),
        });
        assert_some_eq!(
            detect(&content),
            BotReply {
                reply_text: reply_text.to_owned(),
                reply_media,
                ..expected_reply(bot_text, bot_media)
            }
        );
    }

    #[rstest]
    #[case::standalone("u here @guenther_steiner_bot ?", 7, json!({}))]
    #[case::any_case("@Guenther_Steiner_Bot box?", 0, json!({}))]
    #[case::plain_message_in_a_topic("@guenther_steiner_bot box?", 0, topic_fields())]
    fn detects_mention_of_the_bot(#[case] text: &str, #[case] offset: usize, #[case] extra: Value) {
        let mut content = json!({
            "text": text,
            "entities": [{ "type": "mention", "offset": offset, "length": 21 }],
        });
        extend(&mut content, &extra);

        let reply = assert_some!(detect(&content));
        assert_eq!(reply.target, ReplyTarget::Mention);
    }

    #[test]
    fn mention_in_reply_to_a_members_photo_analyses_it() {
        let reply = assert_some!(detect(&json!({
            "text": "@guenther_steiner_bot thoughts?",
            "entities": [mention_entity()],
            "reply_to_message": bot_message(&json!({
                "from": { "id": 8, "is_bot": false, "first_name": "Janis" },
                "photo": [photo_json("p", 90, 60)],
            })),
        })));

        assert_eq!(reply.message_id, MessageId(2));
        assert_eq!(
            reply.target,
            ReplyTarget::Analysis {
                subject: AnalysedMessage {
                    message_id: MessageId(1),
                    member_id: Some(UserId(8)),
                    message: ThreadMessage {
                        speaker: Speaker::Member("Janis".to_owned()),
                        text: None,
                    },
                    media: Some(CachedMedia {
                        kind: MediaKind::Image,
                        file_id: "p".to_owned(),
                    }),
                },
                request_id: MessageId(2),
                request_text: "@guenther_steiner_bot thoughts?".to_owned(),
            }
        );
    }

    fn url_entity(offset: usize, length: usize) -> Value {
        json!({ "type": "url", "offset": offset, "length": length })
    }

    fn mention_entity() -> Value {
        json!({ "type": "mention", "offset": 0, "length": 21 })
    }

    #[rstest]
    #[case::url_in_reply(json!({
        "text": "seen https://example.com/haas ?",
        "entities": [url_entity(5, 24)],
        "reply_to_message": bot_message(&json!({ "text": "Box. Now." })),
    }), Some("https://example.com/haas"))]
    #[case::bare_domain_in_mention(json!({
        "text": "@guenther_steiner_bot example.com/haas",
        "entities": [mention_entity(), url_entity(22, 16)],
    }), Some("https://example.com/haas"))]
    #[case::hidden_text_link(json!({
        "text": "@guenther_steiner_bot read this",
        "entities": [
            mention_entity(),
            { "type": "text_link", "offset": 22, "length": 9, "url": "https://example.com/haas" },
        ],
    }), Some("https://example.com/haas"))]
    #[case::mention_on_another_members_link(json!({
        "text": "@guenther_steiner_bot thoughts?",
        "entities": [mention_entity()],
        "reply_to_message": bot_message(&json!({
            "from": user(8, false),
            "caption": "look https://example.com/haas",
            "caption_entities": [url_entity(5, 24)],
            "photo": [photo_json("p", 90, 60)],
        })),
    }), Some("https://example.com/haas"))]
    #[case::own_link_wins(json!({
        "text": "@guenther_steiner_bot https://example.com/haas",
        "entities": [mention_entity(), url_entity(22, 24)],
        "reply_to_message": bot_message(&json!({
            "from": user(8, false),
            "text": "https://example.com/other",
            "entities": [url_entity(0, 25)],
        })),
    }), Some("https://example.com/haas"))]
    #[case::no_link(json!({
        "text": "@guenther_steiner_bot box?",
        "entities": [mention_entity()],
    }), None)]
    #[case::non_web_text_link(json!({
        "text": "@guenther_steiner_bot ask Kristofers",
        "entities": [
            mention_entity(),
            { "type": "text_link", "offset": 26, "length": 10, "url": "tg://user?id=7" },
        ],
    }), None)]
    #[case::link_in_the_bots_message(json!({
        "text": "why?",
        "reply_to_message": bot_message(&json!({
            "text": "https://example.com/haas",
            "entities": [url_entity(0, 24)],
        })),
    }), None)]
    fn detects_linked_page(#[case] content: Value, #[case] expected: Option<&str>) {
        let reply = assert_some!(detect(&content));
        assert_eq!(reply.link.as_ref().map(Url::as_str), expected);
    }

    #[rstest]
    #[case::not_a_reply(person(), json!({ "text": "why box now?" }))]
    #[case::reply_from_a_bot(user(9, true), json!({
        "text": "why box now?",
        "reply_to_message": bot_message(&json!({ "text": "Box. Now." })),
    }))]
    #[case::reply_to_another_user(person(), json!({
        "text": "why box now?",
        "reply_to_message": bot_message(&json!({ "from": user(8, false), "text": "Box. Now." })),
    }))]
    #[case::plain_message_in_a_bot_created_topic(person(), {
        let mut content = topic_fields();
        extend(&mut content, &json!({ "text": "why box now?" }));
        content
    })]
    #[case::blank_text(person(), json!({
        "text": "   ",
        "reply_to_message": bot_message(&json!({ "text": "Box. Now." })),
    }))]
    #[case::mention_of_another_user(person(), json!({
        "text": "@someone_else box?",
        "entities": [{ "type": "mention", "offset": 0, "length": 13 }],
    }))]
    #[case::name_without_mention_entity(person(), json!({ "text": "@guenther_steiner_bot box?" }))]
    #[case::media_without_text(person(), json!({
        "caption": "why box now?",
        "photo": [photo_json("p", 90, 60)],
        "reply_to_message": bot_message(&json!({ "text": "Box. Now." })),
    }))]
    #[case::sticker_not_a_reply(person(), json!({ "sticker": sticker_json("scream-sticker", "😱") }))]
    #[case::gif_not_a_reply(person(), gif_json())]
    #[case::gif_reply_to_another_user(person(), {
        let mut content = gif_json();
        extend(&mut content, &json!({
            "reply_to_message": bot_message(&json!({ "from": user(8, false), "text": "Box. Now." })),
        }));
        content
    })]
    #[case::sticker_reply_to_another_user(person(), json!({
        "sticker": sticker_json("scream-sticker", "😱"),
        "reply_to_message": bot_message(&json!({ "from": user(8, false), "text": "Box. Now." })),
    }))]
    fn ignores_messages_not_addressed_to_the_bot(#[case] from: Value, #[case] content: Value) {
        assert_none!(BotReply::detect(
            &message(&from, &content),
            BOT_ID,
            BOT_NAME
        ));
    }

    fn analysis_command(content: &Value) -> Message {
        let mut command = json!({
            "text": "/analysis",
            "entities": [{ "type": "bot_command", "offset": 0, "length": 9 }],
        });
        extend(&mut command, content);
        message(&person(), &command)
    }

    #[test]
    fn analysis_reads_another_members_gif() {
        let mut gif = gif_json();
        extend(
            &mut gif,
            &json!({ "from": user(8, false), "caption": "Kowalski, analysis" }),
        );
        let msg = analysis_command(&json!({ "reply_to_message": bot_message(&gif) }));

        let reply = assert_some!(BotReply::analysis(&msg, BOT_ID, "  is he right? "));

        assert_eq!(reply.message_id, MessageId(1));
        assert_eq!(reply.trigger().message_id, MessageId(2));
        assert_eq!(reply.reply_text, "is he right?");
        assert_eq!(
            reply.target,
            ReplyTarget::Analysis {
                subject: AnalysedMessage {
                    message_id: MessageId(1),
                    member_id: Some(UserId(8)),
                    message: ThreadMessage {
                        speaker: Speaker::Member("Kristofers".to_owned()),
                        text: Some("Kowalski, analysis".to_owned()),
                    },
                    media: Some(CachedMedia {
                        kind: MediaKind::Video,
                        file_id: "gif".to_owned(),
                    }),
                },
                request_id: MessageId(2),
                request_text: "/analysis is he right?".to_owned(),
            }
        );
    }

    #[rstest]
    #[case::static_sticker(false, false, MediaKind::Image, "sticker")]
    #[case::video_sticker(false, true, MediaKind::Video, "sticker")]
    #[case::animated_sticker_thumbnail(true, false, MediaKind::Image, "thumb")]
    fn analysis_reads_another_members_sticker(
        #[case] is_animated: bool,
        #[case] is_video: bool,
        #[case] kind: MediaKind,
        #[case] file_id: &str,
    ) {
        let mut sticker = sticker_json("sticker", "🚬");
        extend(
            &mut sticker,
            &json!({
                "is_animated": is_animated,
                "is_video": is_video,
                "thumbnail": photo_json("thumb", 128, 128),
            }),
        );
        let msg = analysis_command(&json!({
            "reply_to_message": bot_message(&json!({
                "from": user(8, false),
                "sticker": sticker,
            })),
        }));

        let reply = assert_some!(BotReply::analysis(&msg, BOT_ID, ""));

        assert_eq!(
            reply.target,
            ReplyTarget::Analysis {
                subject: AnalysedMessage {
                    message_id: MessageId(1),
                    member_id: Some(UserId(8)),
                    message: ThreadMessage {
                        speaker: Speaker::Member("Kristofers".to_owned()),
                        text: Some("(sticker 🚬)".to_owned()),
                    },
                    media: Some(CachedMedia {
                        kind,
                        file_id: file_id.to_owned(),
                    }),
                },
                request_id: MessageId(2),
                request_text: "/analysis".to_owned(),
            }
        );
    }

    #[rstest]
    #[case::own_link(json!({
        "text": "/analysis https://example.com/haas",
        "entities": [
            { "type": "bot_command", "offset": 0, "length": 9 },
            url_entity(10, 24),
        ],
        "reply_to_message": bot_message(&json!({
            "text": "https://example.com/other",
            "entities": [url_entity(0, 25)],
        })),
    }), "https://example.com/haas")]
    #[case::analysed_link(json!({
        "reply_to_message": bot_message(&json!({
            "text": "https://example.com/other",
            "entities": [url_entity(0, 25)],
        })),
    }), "https://example.com/other")]
    fn analysis_reads_the_first_link(#[case] content: Value, #[case] expected: &str) {
        let reply = assert_some!(BotReply::analysis(&analysis_command(&content), BOT_ID, ""));

        assert_some_eq!(reply.link.as_ref().map(Url::as_str), expected);
    }

    #[test]
    fn analysis_is_remembered_after_the_analysed_message() {
        let msg = analysis_command(&json!({
            "reply_to_message": bot_message(&json!({ "text": "Box. Now." })),
        }));
        let reply = assert_some!(BotReply::analysis(&msg, BOT_ID, ""));
        let answer = message(&user(BOT_ID.0, true), &json!({ "text": "Fok." }));

        let exchange = reply.exchange(&answer, "Fok.", None);
        let parent = assert_some!(exchange.parent);
        assert_eq!(parent.message_id, MessageId(1));
        assert_none!(parent.member_name);
        assert_none!(parent.member_id);
        assert_some_eq!(parent.text, "Box. Now.");
        assert_eq!(exchange.member_message_id, MessageId(2));
        assert_eq!(exchange.member_text, "/analysis");
    }

    #[rstest]
    #[case::not_a_reply(person(), json!({}))]
    #[case::from_a_bot(user(9, true), json!({
        "reply_to_message": bot_message(&json!({ "text": "Box. Now." })),
    }))]
    #[case::plain_message_in_a_topic(person(), topic_fields())]
    fn analysis_needs_a_replied_to_message(#[case] from: Value, #[case] content: Value) {
        let mut command = json!({ "text": "/analysis" });
        extend(&mut command, &content);

        assert_none!(BotReply::analysis(&message(&from, &command), BOT_ID, ""));
    }

    #[test]
    fn cooldown_limits_each_chat_separately() {
        let cooldown = ChatCooldown::new(Duration::from_secs(30));
        let start = Instant::now();
        let during = assert_some!(start.checked_add(Duration::from_secs(29)));
        let after = assert_some!(start.checked_add(Duration::from_secs(30)));

        assert!(cooldown.try_start(CHAT_ID, start));
        assert!(!cooldown.try_start(CHAT_ID, start));
        assert!(!cooldown.try_start(CHAT_ID, during));
        assert!(cooldown.try_start(ChatId(1), during));
        assert!(cooldown.try_start(CHAT_ID, after));
        assert!(!cooldown.try_start(CHAT_ID, after));
    }

    #[test]
    fn zero_cooldown_never_limits() {
        let cooldown = ChatCooldown::new(Duration::ZERO);
        let now = Instant::now();

        assert!(cooldown.try_start(CHAT_ID, now));
        assert!(cooldown.try_start(CHAT_ID, now));
    }

    /// A bot whose Bot API records every `(method, body)` call and answers with
    /// a message numbered from 9 by call, or `true` for `setMessageReaction`.
    async fn fake_bot_api() -> (Bot, Arc<Mutex<Vec<(String, String)>>>) {
        let listener = assert_ok!(tokio::net::TcpListener::bind("127.0.0.1:0").await);
        let addr = assert_ok!(listener.local_addr());
        let calls = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&calls);
        let app =
            axum::Router::new().fallback(move |uri: axum::http::Uri, body: axum::body::Bytes| {
                let recorded = Arc::clone(&recorded);
                async move {
                    let method = uri
                        .path()
                        .rsplit('/')
                        .next()
                        .unwrap_or_default()
                        .to_ascii_lowercase();
                    let result = if method == "setmessagereaction" {
                        json!(true)
                    } else {
                        let message_id = assert_ok!(recorded.lock()).len().saturating_add(9);
                        let mut sent = bot_message(&json!({ "text": "sent" }));
                        extend(&mut sent, &json!({ "message_id": message_id }));
                        sent
                    };
                    assert_ok!(recorded.lock())
                        .push((method, String::from_utf8_lossy(&body).into_owned()));
                    axum::Json(json!({ "ok": true, "result": result }))
                }
            });
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let api_url = assert_ok!(Url::parse(&format!("http://{addr}")));
        (Bot::new("1:token").set_api_url(api_url), calls)
    }

    fn mention() -> BotReply {
        BotReply {
            reply_text: "@guenther_steiner_bot box?".to_owned(),
            target: ReplyTarget::Mention,
            ..expected_reply(None, None)
        }
    }

    fn stickers() -> Stickers {
        let set = assert_ok!(serde_json::from_value(json!({
            "name": "Guenther_Steiner",
            "title": "Guenther Steiner",
            "sticker_type": "regular",
            "stickers": [sticker_json("angry-sticker", "😡")],
        })));
        Stickers::new(set, 0.0)
    }

    fn answer(text: Option<&str>, sticker: Option<&str>) -> ReplyAnswer {
        ReplyAnswer {
            text: text.map(str::to_owned),
            sticker: sticker.map(str::to_owned),
            reaction: None,
        }
    }

    #[tokio::test]
    async fn sticker_alone_replies_and_is_remembered_by_emoji() {
        let (bot, api) = fake_bot_api().await;

        let sent = assert_ok!(
            send(
                &bot,
                Some(&stickers()),
                &mention(),
                answer(None, Some("😡"))
            )
            .await
        );

        assert_eq!(sent.message.id, MessageId(9));
        assert_eq!(sent.text, "(sticker 😡)");
        assert_none!(sent.sticker);
        let [(method, body)] = assert_ok!(<[_; 1]>::try_from(assert_ok!(api.lock()).clone()));
        assert_eq!(method, "sendsticker");
        assert!(body.contains("angry-sticker"), "{body}");
        assert!(body.contains("reply_parameters"), "{body}");
    }

    #[tokio::test]
    async fn sticker_follows_a_text_answer_without_replying() {
        let (bot, api) = fake_bot_api().await;

        let sent = assert_ok!(
            send(
                &bot,
                Some(&stickers()),
                &mention(),
                answer(Some("Box. Now."), Some("😡"))
            )
            .await
        );

        assert_eq!(sent.message.id, MessageId(9));
        assert_eq!(sent.text, "Box. Now.");
        assert_some_eq!(sent.sticker, (MessageId(10), "(sticker 😡)".to_owned()));
        let [(first, text_body), (second, sticker_body)] =
            assert_ok!(<[_; 2]>::try_from(assert_ok!(api.lock()).clone()));
        assert_eq!(
            (first.as_str(), second.as_str()),
            ("sendmessage", "sendsticker")
        );
        assert!(text_body.contains("Box. Now."), "{text_body}");
        assert!(text_body.contains("reply_parameters"), "{text_body}");
        assert!(sticker_body.contains("angry-sticker"), "{sticker_body}");
        assert!(!sticker_body.contains("reply_parameters"), "{sticker_body}");
    }

    #[tokio::test]
    async fn sticker_outside_the_set_sends_only_the_text() {
        let (bot, api) = fake_bot_api().await;

        assert_ok!(send(&bot, None, &mention(), answer(Some("Box."), Some("😡"))).await);
        assert_matches!(
            send(&bot, None, &mention(), answer(None, Some("😡"))).await,
            Err(ReplyError::MissingSticker)
        );

        let methods = assert_ok!(api.lock())
            .iter()
            .map(|(method, _)| method.clone())
            .collect::<Vec<_>>();
        assert_eq!(methods, ["sendmessage"]);
    }

    #[tokio::test]
    async fn react_sets_the_emoji_on_the_answered_message() {
        let (bot, api) = fake_bot_api().await;

        react(&bot, &mention(), "🤡").await;

        let [(method, body)] = assert_ok!(<[_; 1]>::try_from(assert_ok!(api.lock()).clone()));
        assert_eq!(method, "setmessagereaction");
        let body: Value = assert_ok!(serde_json::from_str(&body));
        assert_some_eq!(body.get("message_id"), &json!(2));
        assert_some_eq!(
            body.get("reaction"),
            &json!([{ "type": "emoji", "emoji": "🤡" }])
        );
    }
}
