mod delivery;
mod detect;
mod extract;

pub use crate::handler::reply::{detect::BotReply, extract::sticker_text};

use crate::{
    handler::{
        caption::fetch_cached,
        recent_chat::RecentChat,
        reply::{
            delivery::{react, send},
            detect::ReplyTarget,
        },
    },
    stickers::Stickers,
};
use chrono::Utc;
use guenther_core::{telegram_file::TelegramFiles, telemetry::ErrorChain};
use guenther_llm::{
    Captioner, Conversation, LinkedPage, LlmError, LocalMedia, RecentChatMessage, ReplyRequest,
    prompt_store::PromptStore,
    reply_threads::{ReplyThreads, Thread},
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
    types::{ChatId, Me, Message, UserId},
};
use tempfile::{TempDir, tempdir};
use thiserror::Error;
use tracing::{Instrument, debug, info, warn};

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
    /// Source of the recent chat sent as background for bare mentions
    recent_chat: RecentChat,
}

impl ReplyResponder {
    pub fn new(
        captioner: Captioner,
        files: TelegramFiles,
        threads: ReplyThreads,
        pages: PageFetcher,
        me: &Me,
        cooldown: Duration,
        recent_chat: RecentChat,
    ) -> Self {
        Self {
            captioner,
            files,
            threads,
            pages,
            bot_id: me.id,
            bot_name: me.username().into(),
            cooldown: ChatCooldown::new(cooldown),
            stickers: None,
            recent_chat,
        }
    }

    /// Let the model add a sticker from `stickers` to its answers; `None`
    /// offers no stickers.
    #[must_use]
    pub fn with_stickers(self, stickers: Option<Stickers>) -> Self {
        Self { stickers, ..self }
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
        let ((conversation, media), recent_chat, linked_page) = tokio::join!(
            self.conversation(&reply),
            background(&self.recent_chat, &reply),
            self.linked_page(&reply),
        );
        // Separate directories only when media is present, since each fetch
        // names its files from 1.
        let ((_reply_dir, reply_media), (_thread_dir, thread_media)) = tokio::join!(
            fetch_optional_media(bot, &self.files, reply.reply_media.as_ref()),
            fetch_optional_media(bot, &self.files, media.as_ref()),
        );
        let (reply_media, thread_media) = (reply_media?, thread_media?);
        let request = ReplyRequest {
            chat_id: reply.chat_id,
            conversation,
            reply_media,
            media: thread_media,
            replier_id: Some(reply.replier_id),
            replier_name: Some(reply.replier_name.clone()),
            reply_text: reply.reply_text.clone(),
            reply_is_sticker: reply.reply_is_sticker,
            recent_chat,
            linked_page,
            sticker_emoji: self
                .stickers
                .as_ref()
                .map_or_default(|stickers| stickers.emoji().to_vec()),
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

    /// The conversation `reply` continues, with its media. A thread falls back
    /// to the replied-to message alone when the stored thread cannot be read.
    async fn conversation(&self, reply: &BotReply) -> (Conversation, Option<CachedMedia>) {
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
                (Conversation::Thread(thread.messages), thread.media)
            }
            ReplyTarget::Mention => (Conversation::Mention, None),
            ReplyTarget::Analysis { subject, .. } => (
                Conversation::Analysis(subject.message.clone()),
                subject.media.clone(),
            ),
        }
    }
}

/// The recent messages of the chat when `reply` is a bare mention. Replies
/// and analyses already have a subject, and unrelated messages would distract
/// the model from it.
async fn background(recent_chat: &RecentChat, reply: &BotReply) -> Vec<RecentChatMessage> {
    match reply.target {
        ReplyTarget::Mention => {
            recent_chat
                .before(reply.chat_id, reply.message_id, reply.sent_at)
                .await
        }
        ReplyTarget::Thread(_) | ReplyTarget::Analysis { .. } => Vec::new(),
    }
}

async fn fetch_optional_media(
    bot: &Bot,
    files: &TelegramFiles,
    item: Option<&CachedMedia>,
) -> (Option<TempDir>, io::Result<Vec<LocalMedia>>) {
    let Some(item) = item else {
        return (None, Ok(Vec::new()));
    };
    let dir = match tempdir() {
        Ok(dir) => dir,
        Err(err) => return (None, Err(err)),
    };
    let media = fetch_cached(bot, files, [item], dir.path()).await;
    (Some(dir), Ok(media))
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
pub mod test_support {
    use super::*;
    use crate::handler::reply::detect::BotReply;
    use chrono::DateTime;
    use claims::{assert_ok, assert_some};
    use guenther_llm::reply_threads::BotMessage;
    use serde_json::{Value, json};
    use teloxide::types::MessageId;

    pub const BOT_ID: UserId = UserId(42);
    pub const BOT_NAME: &str = "guenther_steiner_bot";
    pub const CHAT_ID: ChatId = ChatId(-100_123);

    pub fn user(id: u64, is_bot: bool) -> Value {
        json!({ "id": id, "is_bot": is_bot, "first_name": "Kristofers" })
    }

    pub fn person() -> Value {
        user(7, false)
    }

    pub fn bot_message(content: &Value) -> Value {
        let mut message = json!({
            "message_id": 1,
            "date": 1_700_000_000,
            "chat": { "id": CHAT_ID.0, "type": "supergroup", "title": "Pit wall" },
            "from": user(BOT_ID.0, true),
        });
        extend(&mut message, content);
        message
    }

    pub fn message(from: &Value, content: &Value) -> Message {
        let mut message = json!({
            "message_id": 2,
            "date": 1_700_000_060,
            "chat": { "id": CHAT_ID.0, "type": "supergroup", "title": "Pit wall" },
            "from": from,
        });
        extend(&mut message, content);
        assert_ok!(serde_json::from_value(message))
    }

    pub fn extend(message: &mut Value, content: &Value) {
        let fields = assert_some!(message.as_object_mut());
        fields.extend(assert_some!(content.as_object()).clone());
    }

    pub fn detect(content: &Value) -> Option<BotReply> {
        BotReply::detect(&message(&person(), content), BOT_ID, BOT_NAME)
    }

    pub fn mention_entity() -> Value {
        json!({ "type": "mention", "offset": 0, "length": 21 })
    }

    pub fn analysis_command(content: &Value) -> Message {
        let mut command = json!({
            "text": "/analysis",
            "entities": [{ "type": "bot_command", "offset": 0, "length": 9 }],
        });
        extend(&mut command, content);
        message(&person(), &command)
    }

    pub fn expected_reply(bot_message: Option<&str>, bot_media: Option<CachedMedia>) -> BotReply {
        BotReply {
            chat_id: CHAT_ID,
            message_id: MessageId(2),
            sent_at: assert_some!(DateTime::from_timestamp(1_700_000_060, 0)),
            replier_id: UserId(7),
            replier_name: "Kristofers".to_owned(),
            reply_text: "why box now?".to_owned(),
            reply_is_sticker: false,
            reply_media: None,
            target: ReplyTarget::Thread(BotMessage {
                message_id: MessageId(1),
                text: bot_message.map(str::to_owned),
                media: bot_media,
            }),
            link: None,
        }
    }

    pub fn sticker_json(file_id: &str, emoji: &str) -> Value {
        json!({
            "file_id": file_id, "file_unique_id": file_id, "type": "regular",
            "width": 512, "height": 512, "is_animated": false, "is_video": false,
            "emoji": emoji,
        })
    }

    /// The fields of a GIF message; Telegram also sets `document` on them
    pub fn gif_json() -> Value {
        json!({
            "animation": {
                "file_id": "gif", "file_unique_id": "g", "file_size": 4,
                "width": 480, "height": 270, "duration": 2, "mime_type": "video/mp4",
            },
            "document": { "file_id": "gif", "file_unique_id": "g", "file_size": 4 },
        })
    }

    pub fn photo_json(file_id: &str, width: u32, height: u32) -> Value {
        json!({ "file_id": file_id, "file_unique_id": file_id, "file_size": 1, "width": width, "height": height })
    }

    pub fn video_json(file_id: &str) -> Value {
        json!({
            "file_id": file_id, "file_unique_id": file_id, "file_size": 3,
            "width": 720, "height": 1280, "duration": 12, "mime_type": "video/mp4",
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handler::reply::test_support::{
        BOT_ID, BOT_NAME, CHAT_ID, bot_message, message, person, user,
    };
    use claims::{assert_ok, assert_some};
    use guenther_chat_messages::ChatMessages;
    use guenther_core::db;
    use guenther_llm::Speaker;
    use serde_json::json;

    /// Only a bare mention lacks a subject of its own
    #[tokio::test]
    async fn recent_chat_is_sent_only_for_bare_mentions() {
        let pool = assert_ok!(db::connect("sqlite::memory:").await);
        let messages = ChatMessages::new(pool.clone());
        let burger = json!({ "message_id": 1, "text": "that burger was ass" });
        assert!(assert_ok!(
            messages.record_message(&message(&person(), &burger)).await
        ));
        let recent_chat = RecentChat::new(messages, ReplyThreads::new(pool));
        let link = bot_message(&json!({ "from": user(8, false), "text": "https://foodbox.lv" }));
        let entities = json!([{ "type": "mention", "offset": 0, "length": 21 }]);
        let detect = |content| {
            let msg = message(&person(), &content);
            assert_some!(BotReply::detect(&msg, BOT_ID, BOT_NAME))
        };

        let mention = detect(json!({
            "text": "@guenther_steiner_bot who's right?",
            "entities": entities,
        }));
        assert_eq!(
            background(&recent_chat, &mention).await,
            [RecentChatMessage {
                speaker: Speaker::Member("Kristofers".to_owned()),
                reply_to: None,
                text: "that burger was ass".to_owned(),
            }]
        );

        let thread = detect(json!({
            "text": "wrong spot",
            "reply_to_message": bot_message(&json!({ "text": "Box. Now." })),
        }));
        let mention_of_message = detect(json!({
            "text": "@guenther_steiner_bot thoughts?",
            "entities": entities,
            "reply_to_message": link,
        }));
        let command = json!({ "text": "/analysis", "reply_to_message": link });
        let analysis = assert_some!(BotReply::analysis(
            &message(&person(), &command),
            BOT_ID,
            ""
        ));
        for reply in [thread, mention_of_message, analysis] {
            assert_eq!(background(&recent_chat, &reply).await, []);
        }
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
}
