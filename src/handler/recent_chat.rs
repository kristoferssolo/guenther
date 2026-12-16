//! The recent group messages Guenther sees as background for an answer

use crate::handler::reply::sticker_text;
use chrono::{DateTime, TimeDelta, Utc};
use guenther_chat_messages::{ChatMessageKind, ChatMessages, RecentMessage};
use guenther_core::telemetry::ErrorChain;
use guenther_llm::{Speaker, ThreadMessage, reply_threads::ReplyThreads};
use teloxide::types::{ChatId, MessageId};
use tracing::warn;

/// Most messages sent to the model, counting back from the one it answers
const MAX_MESSAGES: usize = 30;
/// How far back messages count as recent
const WINDOW: TimeDelta = TimeDelta::hours(6);

/// The message that asked for an answer
#[derive(Debug, Clone, Copy)]
pub struct Trigger {
    pub chat_id: ChatId,
    pub message_id: MessageId,
    pub sent_at: DateTime<Utc>,
}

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

    /// The messages sent before `trigger`, oldest first, without the ones in
    /// `shown`, which the model already sees. Empty in private chats, which
    /// are not recorded.
    ///
    /// A failed query only leaves out its messages, so the answer still goes
    /// out.
    pub async fn before(&self, trigger: Trigger, shown: &[MessageId]) -> Vec<ThreadMessage> {
        let Trigger {
            chat_id,
            message_id,
            sent_at,
        } = trigger;
        if chat_id.is_user() {
            return Vec::new();
        }
        let since = sent_at
            .checked_sub_signed(WINDOW)
            .unwrap_or(DateTime::UNIX_EPOCH);
        // Leaves enough messages once the shown ones are dropped
        let limit = u32::try_from(MAX_MESSAGES.saturating_add(shown.len())).unwrap_or(u32::MAX);
        let (members, answers) = tokio::join!(
            self.messages.recent(chat_id, message_id, since, limit),
            self.threads
                .recent_answers(chat_id, message_id, since, limit),
        );
        let members = members.unwrap_or_else(|err| {
            warn!(error = %ErrorChain(&err), "Failed to load the recent chat messages");
            Vec::new()
        });
        let answers = answers.unwrap_or_else(|err| {
            warn!(error = %ErrorChain(&err), "Failed to load Guenther's recent answers");
            Vec::new()
        });

        let members = members.into_iter().map(|message| {
            let text = message_text(&message);
            (
                message.message_id,
                Speaker::Member(message.sender_name),
                text,
            )
        });
        let answers = answers
            .into_iter()
            .map(|(message_id, text)| (message_id, Speaker::Guenther, text));
        let mut recent = members
            .chain(answers)
            .filter(|(message_id, ..)| !shown.contains(message_id))
            .collect::<Vec<_>>();
        recent.sort_unstable_by_key(|(message_id, ..)| message_id.0);
        let excess = recent.len().saturating_sub(MAX_MESSAGES);
        recent
            .into_iter()
            .skip(excess)
            .map(|(_, speaker, text)| ThreadMessage {
                speaker,
                text: Some(text),
            })
            .collect()
    }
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

    fn trigger(message_id: i32) -> Trigger {
        Trigger {
            chat_id: CHAT,
            message_id: MessageId(message_id),
            sent_at: at(message_id),
        }
    }

    fn line(speaker: &Speaker, text: &str) -> ThreadMessage {
        ThreadMessage {
            speaker: speaker.clone(),
            text: Some(text.to_owned()),
        }
    }

    async fn recent_chat() -> (RecentChat, SqlitePool) {
        let pool = assert_ok!(db::connect("sqlite::memory:").await);
        let recent_chat = RecentChat::new(
            ChatMessages::new(pool.clone()),
            ReplyThreads::new(pool.clone()),
        );
        (recent_chat, pool)
    }

    impl RecentChat {
        async fn record(&self, message_id: i32, name: &str, text: &str) {
            let message: Message = assert_ok!(serde_json::from_value(json!({
                "message_id": message_id,
                "date": at(message_id).timestamp(),
                "chat": { "id": CHAT.0, "type": "supergroup", "title": "Group" },
                "from": { "id": 7, "is_bot": false, "first_name": name },
                "text": text,
            })));
            assert_ok!(self.messages.record_message(&message).await);
        }

        /// Record `text` by a member who mentions Guenther, and his answer
        async fn record_exchange(&self, member_id: i32, text: &str, answer_id: i32, answer: &str) {
            self.record(member_id, "Anna", text).await;
            assert_ok!(
                self.threads
                    .record(&Exchange {
                        chat_id: CHAT,
                        parent: None,
                        member_message_id: MessageId(member_id),
                        member_id: UserId(7),
                        member_name: "Anna",
                        member_text: text,
                        answer_message_id: MessageId(answer_id),
                        answer_text: answer,
                        follow_up: None,
                        media: None,
                        at: at(answer_id),
                    })
                    .await
            );
        }
    }

    #[tokio::test]
    async fn guenthers_answers_are_interleaved_and_shown_messages_left_out() {
        let (chat, _pool) = recent_chat().await;
        let anna = Speaker::Member("Anna".to_owned());
        let ben = Speaker::Member("Ben".to_owned());
        chat.record(1, "Ben", "Ferrari wins").await;
        chat.record_exchange(2, "@guenther really?", 4, "No.").await;
        chat.record(3, "Ben", "yes").await;
        chat.record(5, "Anna", "analysed already").await;
        chat.record(6, "Anna", "@guenther who's right?").await;
        chat.record(7, "Ben", "sent later").await;

        let recent = chat.before(trigger(6), &[MessageId(5)]).await;

        assert_eq!(
            recent,
            [
                line(&ben, "Ferrari wins"),
                line(&anna, "@guenther really?"),
                line(&ben, "yes"),
                line(&Speaker::Guenther, "No."),
            ]
        );
    }

    #[tokio::test]
    async fn shown_messages_do_not_use_up_the_limit() {
        let (chat, _pool) = recent_chat().await;
        for id in 1..=40 {
            chat.record(id, "Ben", &id.to_string()).await;
        }

        let recent = chat
            .before(trigger(41), &[MessageId(40), MessageId(39)])
            .await;

        assert_eq!(recent.len(), MAX_MESSAGES);
        let ben = Speaker::Member("Ben".to_owned());
        assert_eq!(recent.first(), Some(&line(&ben, "9")));
        assert_eq!(recent.last(), Some(&line(&ben, "38")));
    }

    #[tokio::test]
    async fn a_failed_query_leaves_the_other_messages() {
        let (chat, pool) = recent_chat().await;
        chat.record_exchange(1, "@guenther box?", 2, "No.").await;
        assert_ok!(
            sqlx::raw_sql("ALTER TABLE chat_messages RENAME TO broken")
                .execute(&pool)
                .await
        );

        let recent = chat.before(trigger(3), &[]).await;

        assert_eq!(recent, [line(&Speaker::Guenther, "No.")]);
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
        let (chat, _pool) = recent_chat().await;
        let mut message = json!({
            "message_id": 1,
            "date": at(1).timestamp(),
            "chat": { "id": CHAT.0, "type": "supergroup", "title": "Group" },
            "from": { "id": 7, "is_bot": false, "first_name": "Ben" },
        });
        let fields = assert_some!(message.as_object_mut());
        fields.extend(assert_some!(content.as_object()).clone());
        let message: Message = assert_ok!(serde_json::from_value(message));
        assert!(assert_ok!(chat.messages.record_message(&message).await));

        let ben = Speaker::Member("Ben".to_owned());
        assert_eq!(chat.before(trigger(2), &[]).await, [line(&ben, expected)]);
    }
}
