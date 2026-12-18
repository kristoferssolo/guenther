//! The recent group messages Guenther sees as background for a mention

use crate::handler::reply::sticker_text;
use chrono::{DateTime, TimeDelta, Utc};
use guenther_chat_messages::{ChatMessageKind, ChatMessages, RecentMessage};
use guenther_core::telemetry::ErrorChain;
use guenther_llm::{RecentChatMessage, Speaker, reply_threads::ReplyThreads};
use std::collections::HashMap;
use teloxide::types::{ChatId, MessageId};
use tracing::warn;

/// Most messages sent to the model, counting back from the one it answers
const MAX_MESSAGES: u32 = 15;
/// How far back messages count as recent, short enough to leave out topics
/// the chat has moved on from
const WINDOW: TimeDelta = TimeDelta::hours(1);

/// Reads the recent chat from the recorded group messages, which respect
/// `/wrapped optout`, and Guenther's own answers, which Telegram does not
/// deliver to the bot.
#[derive(Debug, Clone)]
pub struct RecentChat {
    messages: ChatMessages,
    threads: ReplyThreads,
}

impl RecentChat {
    pub const fn new(messages: ChatMessages, threads: ReplyThreads) -> Self {
        Self { messages, threads }
    }

    /// The messages sent to `chat_id` before the message `before`, which was
    /// sent at `sent_at`, oldest first. Empty in private chats, which are not
    /// recorded.
    ///
    /// A reply names its target only when that message was loaded too, so
    /// members who opted out are never named. A failed query only leaves out
    /// its messages, so the answer still goes out.
    pub async fn before(
        &self,
        chat_id: ChatId,
        before: MessageId,
        sent_at: DateTime<Utc>,
    ) -> Vec<RecentChatMessage> {
        if chat_id.is_user() {
            return Vec::new();
        }
        let since = sent_at
            .checked_sub_signed(WINDOW)
            .unwrap_or(DateTime::UNIX_EPOCH);
        let (members, answers) = tokio::join!(
            self.messages.recent(chat_id, before, since, MAX_MESSAGES),
            self.threads
                .recent_answers(chat_id, before, since, MAX_MESSAGES),
        );
        let members = members.unwrap_or_else(|err| {
            warn!(error = %ErrorChain(&err), "Failed to load the recent chat messages");
            Vec::new()
        });
        let answers = answers.unwrap_or_else(|err| {
            warn!(error = %ErrorChain(&err), "Failed to load Guenther's recent answers");
            Vec::new()
        });

        let members = members.into_iter().map(|message| Entry {
            message_id: message.message_id,
            reply_to: message.reply_to,
            text: message_text(&message),
            speaker: Speaker::Member(message.sender_name),
        });
        let answers = answers.into_iter().map(|answer| Entry {
            message_id: answer.message_id,
            reply_to: Some(answer.reply_to),
            text: answer.text,
            speaker: Speaker::Guenther,
        });
        let mut recent = members.chain(answers).collect::<Vec<_>>();
        recent.sort_unstable_by_key(|entry| entry.message_id.0);
        let speakers = recent
            .iter()
            .map(|entry| (entry.message_id, entry.speaker.clone()))
            .collect::<HashMap<_, _>>();
        let max_messages = usize::try_from(MAX_MESSAGES).unwrap_or(usize::MAX);
        let excess = recent.len().saturating_sub(max_messages);
        recent
            .into_iter()
            .skip(excess)
            .map(|entry| RecentChatMessage {
                // Replies to oneself, such as a sticker after an answer, read
                // better without a name
                reply_to: entry
                    .reply_to
                    .and_then(|target| speakers.get(&target))
                    .filter(|&target| *target != entry.speaker)
                    .cloned(),
                speaker: entry.speaker,
                text: entry.text,
            })
            .collect()
    }
}

/// A loaded message before its reply target is resolved to a name
#[derive(Debug)]
struct Entry {
    message_id: MessageId,
    reply_to: Option<MessageId>,
    speaker: Speaker,
    text: String,
}

/// How `message` reads: its text, after a label when it has media
fn message_text(message: &RecentMessage) -> String {
    let label = match message.kind {
        ChatMessageKind::Text => None,
        ChatMessageKind::Photo => Some("(photo)"),
        ChatMessageKind::Video => Some("(video)"),
        ChatMessageKind::Animation => Some("(GIF)"),
        ChatMessageKind::Sticker => {
            return message
                .sticker_emoji
                .as_deref()
                .map_or_else(|| "(sticker)".to_owned(), sticker_text);
        }
        ChatMessageKind::Voice => Some("(voice message)"),
        ChatMessageKind::VideoNote => Some("(video message)"),
        ChatMessageKind::Audio => Some("(audio)"),
        ChatMessageKind::Document => Some("(file)"),
        ChatMessageKind::Poll => Some("(poll)"),
        ChatMessageKind::Other => Some("(attachment)"),
    };
    let text = message.text.as_deref().filter(|text| !text.is_empty());
    match (label, text) {
        (Some(label), Some(text)) => format!("{label} {text}"),
        (Some(label), None) => label.to_owned(),
        (None, Some(text)) => text.to_owned(),
        (None, None) => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use claims::{assert_ok, assert_some};
    use guenther_core::db;
    use guenther_llm::reply_threads::Exchange;
    use rstest::rstest;
    use serde_json::{Value, json};
    use sqlx::SqlitePool;
    use teloxide::types::{Message, UserId};

    const CHAT: ChatId = ChatId(-100);
    const SENT_AT: i64 = 1_763_035_200;

    fn at(message_id: i32) -> DateTime<Utc> {
        let seconds = assert_some!(SENT_AT.checked_add(i64::from(message_id)));
        assert_some!(DateTime::from_timestamp(seconds, 0))
    }

    fn speaker(name: &str) -> Speaker {
        match name {
            "Guenther" => Speaker::Guenther,
            name => Speaker::Member(name.to_owned()),
        }
    }

    fn line(name: &str, reply_to: Option<&str>, text: &str) -> RecentChatMessage {
        RecentChatMessage {
            speaker: speaker(name),
            reply_to: reply_to.map(speaker),
            text: text.to_owned(),
        }
    }

    struct TestChat {
        recent: RecentChat,
        pool: SqlitePool,
    }

    impl TestChat {
        async fn new() -> Self {
            let pool = assert_ok!(db::connect("sqlite::memory:").await);
            let recent = RecentChat::new(
                ChatMessages::new(pool.clone()),
                ReplyThreads::new(pool.clone()),
            );
            Self { recent, pool }
        }

        async fn before(&self, message_id: i32) -> Vec<RecentChatMessage> {
            self.recent
                .before(CHAT, MessageId(message_id), at(message_id))
                .await
        }

        /// Record a message of `name` with `content` fields
        async fn record(&self, message_id: i32, name: &str, content: &Value) {
            let mut message = json!({
                "message_id": message_id,
                "date": at(message_id).timestamp(),
                "chat": { "id": CHAT.0, "type": "supergroup", "title": "Group" },
                "from": { "id": user_id(name).0, "is_bot": false, "first_name": name },
            });
            let fields = assert_some!(message.as_object_mut());
            fields.extend(assert_some!(content.as_object()).clone());
            let message: Message = assert_ok!(serde_json::from_value(message));
            assert!(assert_ok!(
                self.recent.messages.record_message(&message).await
            ));
        }

        async fn record_text(&self, message_id: i32, name: &str, text: &str) {
            self.record(message_id, name, &json!({ "text": text }))
                .await;
        }

        /// Record `text` in reply to the message `target` of `target_name`
        async fn record_reply(&self, message_id: i32, name: &str, text: &str, target: (i32, &str)) {
            let (target_id, target_name) = target;
            let content = json!({
                "text": text,
                "reply_to_message": {
                    "message_id": target_id,
                    "date": at(target_id).timestamp(),
                    "chat": { "id": CHAT.0, "type": "supergroup", "title": "Group" },
                    "from": {
                        "id": user_id(target_name).0,
                        "is_bot": target_name == "Guenther",
                        "first_name": target_name,
                    },
                    "text": "target",
                },
            });
            self.record(message_id, name, &content).await;
        }

        /// Record Anna's mention of Guenther, and his answer with a sticker
        async fn record_exchange(&self, member_id: i32, text: &str, answer_id: i32, answer: &str) {
            self.record_text(member_id, "Anna", text).await;
            let sticker_id = assert_some!(answer_id.checked_add(1));
            assert_ok!(
                self.recent
                    .threads
                    .record(&Exchange {
                        chat_id: CHAT,
                        parent: None,
                        member_message_id: MessageId(member_id),
                        member_id: user_id("Anna"),
                        member_name: "Anna",
                        member_text: text,
                        answer_message_id: MessageId(answer_id),
                        answer_text: answer,
                        follow_up: Some((MessageId(sticker_id), "(sticker 😡)")),
                        media: None,
                        at: at(answer_id),
                    })
                    .await
            );
        }
    }

    fn user_id(name: &str) -> UserId {
        match name {
            "Anna" => UserId(7),
            "Ben" => UserId(8),
            _ => UserId(42),
        }
    }

    #[tokio::test]
    async fn guenthers_answers_are_interleaved_and_replies_name_their_target() {
        let chat = TestChat::new().await;
        chat.record_text(1, "Ben", "Ferrari wins").await;
        chat.record_exchange(2, "@guenther really?", 4, "No.").await;
        chat.record_reply(3, "Anna", "no, Haas", (1, "Ben")).await;
        chat.record_reply(6, "Ben", "fok you", (4, "Guenther"))
            .await;
        chat.record_reply(7, "Ben", "and Haas is last", (6, "Ben"))
            .await;
        chat.record_text(8, "Anna", "@guenther who's right?").await;
        chat.record_text(9, "Ben", "sent later").await;

        assert_eq!(
            chat.before(8).await,
            [
                line("Ben", None, "Ferrari wins"),
                line("Anna", None, "@guenther really?"),
                line("Anna", Some("Ben"), "no, Haas"),
                line("Guenther", Some("Anna"), "No."),
                line("Guenther", None, "(sticker 😡)"),
                line("Ben", Some("Guenther"), "fok you"),
                line("Ben", None, "and Haas is last"),
            ]
        );
    }

    #[tokio::test]
    async fn replies_do_not_name_members_who_opted_out() {
        let chat = TestChat::new().await;
        chat.record_text(1, "Ben", "Ferrari wins").await;
        chat.record_reply(2, "Anna", "no, Haas", (1, "Ben")).await;
        assert_ok!(
            chat.recent
                .messages
                .opt_out(CHAT, user_id("Ben"), MessageId(3))
                .await
        );

        assert_eq!(chat.before(4).await, [line("Anna", None, "no, Haas")]);
    }

    #[tokio::test]
    async fn only_the_newest_messages_of_the_last_hour_are_kept() {
        let chat = TestChat::new().await;
        for id in 1..=20 {
            chat.record_text(id, "Ben", &id.to_string()).await;
        }

        let recent = chat.before(21).await;
        assert_eq!(assert_ok!(u32::try_from(recent.len())), MAX_MESSAGES);
        assert_eq!(recent.first(), Some(&line("Ben", None, "6")));
        assert_eq!(recent.last(), Some(&line("Ben", None, "20")));

        // An hour after message 19, which is still recent
        assert_eq!(
            chat.before(3619).await,
            [line("Ben", None, "19"), line("Ben", None, "20")]
        );
    }

    #[tokio::test]
    async fn a_failed_query_leaves_the_other_messages() {
        let chat = TestChat::new().await;
        chat.record_exchange(1, "@guenther box?", 2, "No.").await;
        assert_ok!(
            sqlx::raw_sql("ALTER TABLE chat_messages RENAME TO broken")
                .execute(&chat.pool)
                .await
        );

        assert_eq!(
            chat.before(4).await,
            [
                line("Guenther", None, "No."),
                line("Guenther", None, "(sticker 😡)"),
            ]
        );
    }

    #[rstest]
    #[case::text(json!({ "text": "Box. Now." }), "Box. Now.")]
    #[case::photo(json!({ "photo": [] }), "(photo)")]
    #[case::photo_with_caption(json!({ "photo": [], "caption": "look" }), "(photo) look")]
    #[case::sticker(json!({ "sticker": {
        "file_id": "s", "file_unique_id": "s", "type": "regular", "width": 512,
        "height": 512, "is_animated": false, "is_video": false, "emoji": "😡\u{FE0F}",
    } }), "(sticker 😡)")]
    #[tokio::test]
    async fn media_reads_as_its_label(#[case] content: Value, #[case] expected: &str) {
        let chat = TestChat::new().await;
        chat.record(1, "Ben", &content).await;

        assert_eq!(chat.before(2).await, [line("Ben", None, expected)]);
    }
}
