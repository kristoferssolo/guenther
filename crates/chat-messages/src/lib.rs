mod import;
mod kind;
mod memory;
mod message;
mod optout;
mod reactions;
mod recent;
mod stored_media;

pub use crate::{
    import::{ImportError, ImportSummary, import_chat_export, import_chat_export_file},
    kind::{ChatMessageKind, MessageSource},
    memory::{
        BatchMessage, MAX_BATCH_MEMBERS, MAX_BATCH_MESSAGES, MAX_CHAT_NOTES, MAX_MEMBER_NOTES,
        MAX_NOTE_CHARS, Memories, MemoryBatch, MemoryStatus, MemoryStore, Note, NoteChange,
    },
    message::{ChatMessage, is_recorded_chat},
    recent::RecentMessage,
    stored_media::{StoredMedia, content_hash},
};

use crate::optout::{OptOutRule, load_opt_outs};
use chrono::Utc;
use guenther_core::{
    db,
    utils::{UserIdOutOfRange, text_or_caption},
};
use sqlx::{SqliteExecutor, SqlitePool};
use std::collections::{HashMap, HashSet, hash_map::Entry};
use teloxide::types::{ChatId, Message, MessageId};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum ChatMessagesError {
    #[error("Database error: {0}")]
    Database(#[from] sqlx::Error),

    #[error(transparent)]
    UserIdOutOfRange(#[from] UserIdOutOfRange),
}

pub type Result<T> = std::result::Result<T, ChatMessagesError>;

/// Counts returned by [`ChatMessages::record_batch`].
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct RecordBatchSummary {
    pub inserted: usize,
    pub duplicates: usize,
    pub opted_out: usize,
}

/// Per-chat message history behind chat Wrapped and the recent chat Guenther
/// answers with, and the users who opted out of it.
#[derive(Debug, Clone)]
pub struct ChatMessages {
    pool: SqlitePool,
}

impl ChatMessages {
    pub const fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    /// Store `message` unless it is already stored or its sender is opted
    /// out of its chat, which covers messages sent before they opted back in.
    /// A reply to an opted-out user keeps no sender id.
    ///
    /// Returns whether a row was inserted.
    ///
    /// # Errors
    ///
    /// Returns an error when the insert fails.
    pub async fn record(&self, message: &ChatMessage) -> Result<bool> {
        insert_row(&self.pool, message).await
    }

    /// Store every message in `messages` inside one transaction using the same
    /// duplicate and opt-out rules as [`Self::record`], reporting how many
    /// rows were inserted, skipped as duplicates, or skipped by opt-out.
    ///
    /// # Errors
    ///
    /// Returns an error when the transaction or any query fails.
    pub async fn record_batch(&self, messages: &[ChatMessage]) -> Result<RecordBatchSummary> {
        // Acquire the write lock up front: reading the opt-outs first would fail
        // the import when the running bot writes in between
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let mut opt_outs: HashMap<i64, HashMap<i64, OptOutRule>> = HashMap::new();
        let mut summary = RecordBatchSummary::default();
        for message in messages {
            let chat_opt_outs = match opt_outs.entry(message.chat_id.0) {
                Entry::Occupied(entry) => entry.into_mut(),
                Entry::Vacant(entry) => {
                    let loaded = load_opt_outs(&mut transaction, message.chat_id.0).await?;
                    entry.insert(loaded)
                }
            };
            if chat_opt_outs
                .get(&message.sender.id)
                .is_some_and(|rule| rule.excludes(message))
            {
                summary.opted_out = summary.opted_out.saturating_add(1);
                continue;
            }
            if insert_row(&mut *transaction, message).await? {
                summary.inserted = summary.inserted.saturating_add(1);
            } else {
                summary.duplicates = summary.duplicates.saturating_add(1);
            }
        }
        transaction.commit().await?;
        Ok(summary)
    }

    /// Store `msg` as it arrives, unless it is a service message or was not
    /// sent to a group.
    ///
    /// Returns whether a row was inserted.
    ///
    /// # Errors
    ///
    /// Returns an error when a sender id does not fit in SQLite or the insert
    /// fails.
    pub async fn record_message(&self, msg: &Message) -> Result<bool> {
        let Some(message) = ChatMessage::live(msg)? else {
            return Ok(false);
        };
        self.record(&message).await
    }

    /// Apply the edit `msg` to its stored row, keeping its `created_at`.
    /// Edits of messages that are not stored are ignored.
    ///
    /// Returns whether a row was updated.
    ///
    /// # Errors
    ///
    /// Returns an error when the update fails.
    pub async fn record_edit(&self, msg: &Message) -> Result<bool> {
        if !is_recorded_chat(&msg.chat) {
            return Ok(false);
        }
        let chat_id = msg.chat.id.0;
        let message_id = i64::from(msg.id.0);
        let text = text_or_caption(msg);
        let char_len = char_len(text);
        let edited_at = db::timestamp(msg.edit_date().copied().unwrap_or_else(Utc::now));
        let updated = sqlx::query!(
            r#"
            UPDATE
                chat_messages
            SET
                text = ?,
                char_len = ?,
                edited_at = ?
            WHERE
                chat_id = ?
                AND message_id = ?
            "#,
            text,
            char_len,
            edited_at,
            chat_id,
            message_id,
        )
        .execute(&self.pool)
        .await?;
        Ok(updated.rows_affected() > 0)
    }

    /// Mark the imported messages of `sender_ids` in `chat_id` as sent by a
    /// bot, since exports do not say. Live rows keep the flag Telegram sent.
    ///
    /// Returns how many rows changed.
    ///
    /// # Errors
    ///
    /// Returns an error when the transaction or an update fails.
    pub async fn mark_imported_bots(&self, chat_id: ChatId, sender_ids: &[i64]) -> Result<u64> {
        let mut transaction = self.pool.begin().await?;
        let mut marked: u64 = 0;
        for sender_id in sender_ids {
            let updated = sqlx::query!(
                r#"
                UPDATE
                    chat_messages
                SET
                    sender_is_bot = 1
                WHERE
                    chat_id = ?
                    AND sender_id = ?
                    AND source = 'import'
                    AND sender_is_bot = 0
                "#,
                chat_id.0,
                sender_id,
            )
            .execute(&mut *transaction)
            .await?;
            marked = marked.saturating_add(updated.rows_affected());
        }
        transaction.commit().await?;
        Ok(marked)
    }

    /// Give stored messages of `chat_id` the sticker or animation file hash
    /// in `hashes`, keyed by message id, where they have none yet. Live rows
    /// get it too, so their uses group with imported ones.
    ///
    /// Returns how many rows changed.
    ///
    /// # Errors
    ///
    /// Returns an error when the transaction or an update fails.
    pub async fn set_file_hashes(
        &self,
        chat_id: ChatId,
        hashes: &[(MessageId, &str)],
    ) -> Result<u64> {
        let mut transaction = self.pool.begin().await?;
        let mut updated: u64 = 0;
        for (message_id, hash) in hashes {
            let message_id = i64::from(message_id.0);
            let result = sqlx::query!(
                r#"
                UPDATE
                    chat_messages
                SET
                    file_hash = ?
                WHERE
                    chat_id = ?
                    AND message_id = ?
                    AND kind IN ('sticker', 'animation')
                    AND file_hash IS NULL
                "#,
                hash,
                chat_id.0,
                message_id,
            )
            .execute(&mut *transaction)
            .await?;
            updated = updated.saturating_add(result.rows_affected());
        }
        transaction.commit().await?;
        Ok(updated)
    }

    /// The sticker and animation file hashes of `chat_id`'s stored messages
    ///
    /// # Errors
    ///
    /// Returns an error when the query fails.
    pub async fn file_hashes(&self, chat_id: ChatId) -> Result<HashSet<String>> {
        let hashes = sqlx::query_scalar!(
            r#"
            SELECT
                DISTINCT file_hash AS "file_hash!"
            FROM
                chat_messages
            WHERE
                chat_id = ?
                AND file_hash IS NOT NULL
            "#,
            chat_id.0,
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(hashes.into_iter().collect())
    }
}

async fn insert_row<'e>(executor: impl SqliteExecutor<'e>, message: &ChatMessage) -> Result<bool> {
    let message_id = i64::from(message.message_id.0);
    let created_at = db::timestamp(message.created_at);
    let char_len = char_len(message.text.as_deref());
    let reply_to_message_id = message.reply_to_message_id.map(|id| i64::from(id.0));
    let edited_at = message.edited_at.map(db::timestamp);
    let inserted = sqlx::query!(
        r#"
        WITH excluded AS (
            SELECT
                user_id
            FROM
                chat_message_optouts
            WHERE
                chat_id = ?1
                AND (
                    recorded_since IS NULL
                    OR ?6 < recorded_since
                    OR (
                        ?6 = recorded_since
                        AND ?2 < recorded_from_message_id
                    )
                )
        )
        INSERT INTO
            chat_messages (
                chat_id,
                message_id,
                sender_id,
                sender_name,
                sender_is_bot,
                created_at,
                kind,
                text,
                char_len,
                reply_to_message_id,
                reply_to_sender_id,
                media_group_id,
                is_forward,
                duration_secs,
                file_unique_id,
                file_id,
                file_hash,
                sticker_set_name,
                sticker_emoji,
                source,
                edited_at
            )
        SELECT
            ?1,
            ?2,
            ?3,
            ?4,
            ?5,
            ?6,
            ?7,
            ?8,
            ?9,
            ?10,
            IIF(?11 IN excluded, NULL, ?11),
            ?12,
            ?13,
            ?14,
            ?15,
            ?20,
            ?21,
            ?16,
            ?17,
            ?18,
            ?19
        WHERE
            ?3 NOT IN excluded ON CONFLICT (chat_id, message_id) DO NOTHING
        "#,
        message.chat_id.0,
        message_id,
        message.sender.id,
        message.sender.name,
        message.sender.is_bot,
        created_at,
        <&str>::from(message.kind),
        message.text,
        char_len,
        reply_to_message_id,
        message.reply_to_sender_id,
        message.media_group_id,
        message.is_forward,
        message.duration_secs.map(i64::from),
        message.file_unique_id,
        message.sticker_set_name,
        message.sticker_emoji,
        <&str>::from(message.source),
        edited_at,
        message.file_id,
        message.file_hash,
    )
    .execute(executor)
    .await?;
    Ok(inserted.rows_affected() > 0)
}

/// Unicode scalar values in `text`, as stored in `chat_messages.char_len`.
fn char_len(text: Option<&str>) -> i64 {
    text.map_or(0, |text| {
        i64::try_from(text.chars().count()).unwrap_or(i64::MAX)
    })
}

#[cfg(test)]
pub(crate) mod test_support {
    use crate::ChatMessages;
    use chrono::{DateTime, Utc};
    use claims::{assert_ok, assert_some};
    use guenther_core::db;
    use serde_json::{Value, json};
    use teloxide::types::{ChatId, Message};

    pub const CHAT: ChatId = ChatId(-100);
    pub const OTHER_CHAT: ChatId = ChatId(-200);
    pub const ALICE: u64 = 7;
    pub const BOB: u64 = 8;
    /// 2025-11-13 12:00:00 UTC
    pub const SENT_AT: i64 = 1_763_035_200;

    #[derive(Debug)]
    pub struct Row {
        pub message_id: i64,
        pub sender_id: i64,
        pub sender_name: String,
        pub sender_is_bot: bool,
        pub created_at: String,
        pub kind: String,
        pub text: Option<String>,
        pub char_len: i64,
        pub reply_to_message_id: Option<i64>,
        pub reply_to_sender_id: Option<i64>,
        pub media_group_id: Option<String>,
        pub is_forward: bool,
        pub duration_secs: Option<i64>,
        pub file_unique_id: Option<String>,
        pub file_id: Option<String>,
        pub sticker_set_name: Option<String>,
        pub sticker_emoji: Option<String>,
        pub source: String,
        pub edited_at: Option<String>,
    }

    pub async fn store() -> ChatMessages {
        ChatMessages::new(assert_ok!(db::connect("sqlite::memory:").await))
    }

    pub fn timestamp_at(offset: i64) -> DateTime<Utc> {
        let seconds = assert_some!(SENT_AT.checked_add(offset));
        assert_some!(DateTime::from_timestamp(seconds, 0))
    }

    pub async fn rows(store: &ChatMessages, chat_id: ChatId) -> Vec<Row> {
        assert_ok!(
            sqlx::query_as!(
                Row,
                r#"
                SELECT
                    message_id,
                    sender_id,
                    sender_name,
                    sender_is_bot AS "sender_is_bot: bool",
                    created_at,
                    kind,
                    text,
                    char_len,
                    reply_to_message_id,
                    reply_to_sender_id,
                    media_group_id,
                    is_forward AS "is_forward: bool",
                    duration_secs,
                    file_unique_id,
                    file_id,
                    sticker_set_name,
                    sticker_emoji,
                    source,
                    edited_at
                FROM
                    chat_messages
                WHERE
                    chat_id = ?
                ORDER BY
                    message_id
                "#,
                chat_id.0,
            )
            .fetch_all(&store.pool)
            .await
        )
    }

    pub async fn row_ids(store: &ChatMessages, chat_id: ChatId) -> Vec<i64> {
        rows(store, chat_id)
            .await
            .into_iter()
            .map(|row| row.message_id)
            .collect()
    }

    pub fn user(id: u64, name: &str) -> Value {
        json!({ "id": id, "is_bot": false, "first_name": name })
    }

    pub fn with(mut base: Value, extra: Value) -> Value {
        if let (Value::Object(base), Value::Object(extra)) = (&mut base, extra) {
            base.extend(extra);
        }
        base
    }

    pub fn raw_message_in(chat_id: ChatId, message_id: i32, content: Value) -> Value {
        with(
            json!({
                "message_id": message_id,
                "date": SENT_AT,
                "chat": { "id": chat_id.0, "type": "supergroup", "title": "Group" },
                "from": user(ALICE, "Alice"),
            }),
            content,
        )
    }

    pub fn message_in(chat_id: ChatId, message_id: i32, content: Value) -> Message {
        assert_ok!(serde_json::from_value(raw_message_in(
            chat_id, message_id, content
        )))
    }

    pub fn message(message_id: i32, content: Value) -> Message {
        message_in(CHAT, message_id, content)
    }

    pub fn from(sender: u64, name: &str, message_id: i32) -> Message {
        message(
            message_id,
            json!({ "from": user(sender, name), "text": "hi" }),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{CHAT, Row, SENT_AT, message, rows, store};
    use claims::{assert_ok, assert_some};
    use serde_json::json;

    async fn only_row(store: &ChatMessages) -> Row {
        let mut rows = rows(store, CHAT).await;
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_some!(rows.pop())
    }

    fn text(message_id: i32, text: &str) -> Message {
        message(message_id, json!({ "text": text }))
    }

    #[tokio::test]
    async fn redelivered_messages_are_recorded_once() {
        let store = store().await;
        assert!(assert_ok!(store.record_message(&text(1, "hi")).await));
        assert!(!assert_ok!(store.record_message(&text(1, "hi")).await));
        assert_eq!(rows(&store, CHAT).await.len(), 1);
    }

    #[tokio::test]
    async fn edits_update_the_text_and_keep_the_send_time() {
        let store = store().await;
        assert_ok!(store.record_message(&text(1, "helo")).await);
        let edit = message(
            1,
            json!({ "text": "hello there", "edit_date": SENT_AT + 90 }),
        );
        assert!(assert_ok!(store.record_edit(&edit).await));

        let row = only_row(&store).await;
        assert_eq!(
            (row.text.as_deref(), row.char_len),
            (Some("hello there"), 11)
        );
        assert_eq!(row.created_at, "2025-11-13 12:00:00");
        assert_eq!(row.edited_at.as_deref(), Some("2025-11-13 12:01:30"));
    }

    #[tokio::test]
    async fn edits_of_unrecorded_messages_are_ignored() {
        let store = store().await;
        let edit = message(1, json!({ "text": "late", "edit_date": SENT_AT + 90 }));
        assert!(!assert_ok!(store.record_edit(&edit).await));
        assert!(rows(&store, CHAT).await.is_empty());
    }
}
