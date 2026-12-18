use crate::{ChatMessageKind, ChatMessages, Result};
use chrono::{DateTime, Utc};
use guenther_core::{db, utils::first_name};
use teloxide::types::{ChatId, MessageId};

/// One stored group message, as context for a later one
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecentMessage {
    pub message_id: MessageId,
    /// The sender's first name, or the title of the chat that sent it
    pub sender_name: String,
    pub kind: ChatMessageKind,
    /// Message text or media caption
    pub text: Option<String>,
    pub sticker_emoji: Option<String>,
    /// The message this one replies to
    pub reply_to: Option<MessageId>,
}

impl ChatMessages {
    /// The newest `limit` messages that people sent to `chat_id` from `since`
    /// on and before the message `before`, newest first. Messages from bots
    /// are left out.
    ///
    /// # Errors
    ///
    /// Returns an error when the query fails.
    pub async fn recent(
        &self,
        chat_id: ChatId,
        before: MessageId,
        since: DateTime<Utc>,
        limit: u32,
    ) -> Result<Vec<RecentMessage>> {
        let before = i64::from(before.0);
        let since = db::timestamp(since);
        let rows = sqlx::query!(
            r#"
            SELECT
                message_id AS "message_id: i32",
                sender_id,
                sender_name,
                kind,
                text,
                sticker_emoji,
                reply_to_message_id AS "reply_to_message_id: i32"
            FROM
                chat_messages
            WHERE
                chat_id = ?
                AND created_at >= ?
                AND message_id < ?
                AND sender_is_bot = 0
            ORDER BY
                created_at DESC,
                message_id DESC
            LIMIT
                ?
            "#,
            chat_id.0,
            since,
            before,
            limit,
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|row| RecentMessage {
                message_id: MessageId(row.message_id),
                // Messages sent on behalf of a chat carry its negative id
                sender_name: if row.sender_id < 0 {
                    row.sender_name
                } else {
                    first_name(&row.sender_name).to_owned()
                },
                kind: row.kind.parse().unwrap_or(ChatMessageKind::Other),
                text: row.text,
                sticker_emoji: row.sticker_emoji,
                reply_to: row.reply_to_message_id.map(MessageId),
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{ALICE, BOB, CHAT, OTHER_CHAT, SENT_AT, store, timestamp_at};
    use claims::{assert_ok, assert_some};
    use serde_json::json;
    use teloxide::types::{Message, UserId};

    async fn record(store: &ChatMessages, chat: ChatId, id: i32, offset: i64, sender: u64) {
        let date = assert_some!(SENT_AT.checked_add(offset));
        let message: Message = assert_ok!(serde_json::from_value(json!({
            "message_id": id,
            "date": date,
            "chat": { "id": chat.0, "type": "supergroup", "title": "Group" },
            "from": { "id": sender, "is_bot": sender == BOT, "first_name": "Someone" },
            "text": "hi",
        })));
        assert!(assert_ok!(store.record_message(&message).await));
    }

    const BOT: u64 = 9;

    async fn recent_ids(store: &ChatMessages, limit: u32) -> Vec<i32> {
        assert_ok!(
            store
                .recent(CHAT, MessageId(10), timestamp_at(0), limit)
                .await
        )
        .into_iter()
        .map(|message| message.message_id.0)
        .collect()
    }

    #[tokio::test]
    async fn recent_keeps_the_newest_messages_of_people_in_the_window() {
        let store = store().await;
        record(&store, CHAT, 1, -1, ALICE).await;
        record(&store, CHAT, 2, 0, ALICE).await;
        // Sent in the same second, so only the ids order them
        record(&store, CHAT, 4, 5, BOB).await;
        record(&store, CHAT, 3, 5, ALICE).await;
        record(&store, CHAT, 5, 6, BOT).await;
        record(&store, OTHER_CHAT, 6, 7, ALICE).await;
        record(&store, CHAT, 10, 8, ALICE).await;
        record(&store, CHAT, 11, 9, BOB).await;

        assert_eq!(recent_ids(&store, 10).await, [4, 3, 2]);
        assert_eq!(recent_ids(&store, 2).await, [4, 3]);
    }

    #[tokio::test]
    async fn recent_leaves_out_surnames_but_keeps_chat_titles() {
        let store = store().await;
        let chat = json!({ "id": CHAT.0, "type": "supergroup", "title": "Pit Wall" });
        let person = json!({
            "message_id": 1,
            "date": SENT_AT,
            "chat": chat,
            "from": { "id": ALICE, "is_bot": false, "first_name": "Alice", "last_name": "Smith" },
            "text": "hi",
        });
        let anonymous_admin = json!({
            "message_id": 2,
            "date": SENT_AT,
            "chat": chat,
            "sender_chat": chat,
            "text": "hi",
        });
        for message in [person, anonymous_admin] {
            let message: Message = assert_ok!(serde_json::from_value(message));
            assert!(assert_ok!(store.record_message(&message).await));
        }

        let names = assert_ok!(store.recent(CHAT, MessageId(3), timestamp_at(0), 10).await)
            .into_iter()
            .map(|message| message.sender_name)
            .collect::<Vec<_>>();
        assert_eq!(names, ["Pit Wall", "Alice"]);
    }

    #[tokio::test]
    async fn recent_leaves_out_opted_out_members() {
        let store = store().await;
        record(&store, CHAT, 1, 0, ALICE).await;
        record(&store, CHAT, 2, 1, BOB).await;
        assert_ok!(store.opt_out(CHAT, UserId(ALICE), MessageId(3)).await);

        assert_eq!(recent_ids(&store, 10).await, [2]);
    }
}
