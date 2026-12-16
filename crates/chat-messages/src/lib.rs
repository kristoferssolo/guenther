mod import;
mod kind;
mod memory;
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
    recent::RecentMessage,
    stored_media::{StoredMedia, content_hash},
};

use chrono::{DateTime, Utc};
use guenther_core::{
    db,
    utils::{MessageSender, UserIdOutOfRange, replied_to, text_or_caption, user_id_to_i64},
};
use sqlx::{SqliteConnection, SqliteExecutor, SqlitePool};
use std::collections::HashSet;
use teloxide::types::{Chat, ChatId, Message, MessageId, Seconds, UserId};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum ChatMessagesError {
    #[error("Database error: {0}")]
    Database(#[from] sqlx::Error),

    #[error(transparent)]
    UserIdOutOfRange(#[from] UserIdOutOfRange),
}

pub type Result<T> = std::result::Result<T, ChatMessagesError>;

/// Whether messages of `chat` are recorded: only groups and supergroups.
pub fn is_recorded_chat(chat: &Chat) -> bool {
    chat.is_group() || chat.is_supergroup()
}

/// One group message, as stored for chat Wrapped and Guenther's answers
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatMessage {
    pub chat_id: ChatId,
    pub message_id: MessageId,
    /// The sender, with their name when the message was sent.
    pub sender: MessageSender,
    pub created_at: DateTime<Utc>,
    pub kind: ChatMessageKind,
    /// Message text or media caption.
    pub text: Option<String>,
    pub reply_to_message_id: Option<MessageId>,
    /// Sender id of the replied-to message, or `None` when it is unknown.
    pub reply_to_sender_id: Option<i64>,
    pub media_group_id: Option<String>,
    pub is_forward: bool,
    /// Length of voice messages, video notes, and videos.
    pub duration_secs: Option<u32>,
    /// Stable file id of stickers and animations, the same for every bot.
    pub file_unique_id: Option<String>,
    /// This bot's id for sending the sticker or animation again; unlike
    /// `file_unique_id`, it can change over time.
    pub file_id: Option<String>,
    /// Hex SHA-256 of the sticker or animation file, from an export that
    /// included it; groups repeats where `file_unique_id` is unknown.
    pub file_hash: Option<String>,
    pub sticker_set_name: Option<String>,
    pub sticker_emoji: Option<String>,
    pub source: MessageSource,
    pub edited_at: Option<DateTime<Utc>>,
}

impl ChatMessage {
    /// Describe `msg` as it arrives, or `None` when it is a service message
    /// or was not sent to a group.
    ///
    /// # Errors
    ///
    /// Returns an error when a sender's user id does not fit in SQLite.
    pub fn live(msg: &Message) -> Result<Option<Self>> {
        if !is_recorded_chat(&msg.chat) {
            return Ok(None);
        }
        let Some(kind) = ChatMessageKind::of(msg) else {
            return Ok(None);
        };
        let reply = replied_to(msg);
        let reply_to_sender_id = reply
            .map(MessageSender::of)
            .transpose()?
            .map(|sender| sender.id);
        let duration = msg
            .voice()
            .map(|voice| voice.duration)
            .or_else(|| msg.video_note().map(|note| note.duration))
            .or_else(|| msg.video().map(|video| video.duration));
        let sticker = msg.sticker();
        let file = sticker
            .map(|sticker| &sticker.file)
            .or_else(|| msg.animation().map(|animation| &animation.file));
        Ok(Some(Self {
            chat_id: msg.chat.id,
            message_id: msg.id,
            sender: MessageSender::of(msg)?,
            created_at: msg.date,
            kind,
            text: text_or_caption(msg).map(str::to_owned),
            reply_to_message_id: reply.map(|parent| parent.id),
            reply_to_sender_id,
            media_group_id: msg.media_group_id().map(|id| id.0.clone()),
            is_forward: msg.forward_origin().is_some(),
            duration_secs: duration.map(Seconds::seconds),
            file_unique_id: file.map(|file| file.unique_id.0.clone()),
            file_id: file.map(|file| file.id.0.clone()),
            file_hash: None,
            sticker_set_name: sticker.and_then(|sticker| sticker.set_name.clone()),
            sticker_emoji: sticker.and_then(|sticker| sticker.emoji.clone()),
            source: MessageSource::Live,
            edited_at: msg.edit_date().copied(),
        }))
    }
}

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
        let mut transaction = self.pool.begin().await?;
        let mut summary = RecordBatchSummary::default();
        for message in messages {
            if insert_row(&mut *transaction, message).await? {
                summary.inserted = summary.inserted.saturating_add(1);
            } else if is_sender_excluded(&mut *transaction, message).await? {
                summary.opted_out = summary.opted_out.saturating_add(1);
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

    /// Stop recording `user_id` in `chat_id`, delete their stored messages,
    /// reactions, and Wrapped verdicts there, also from Guenther's reply
    /// threads, and drop their id from replies to them, for the opt-out
    /// command `command_message_id`. Their memory notes, the notes that name
    /// them, and the chat's own notes go too. A command no newer than the
    /// latest applied one changes nothing, so redelivered updates cannot undo a
    /// newer choice.
    ///
    /// # Errors
    ///
    /// Returns an error when the user id does not fit in SQLite or a query
    /// fails.
    pub async fn opt_out(
        &self,
        chat_id: ChatId,
        user_id: UserId,
        command_message_id: MessageId,
    ) -> Result<()> {
        let user_id = user_id_to_i64(user_id)?;
        let command_message_id = i64::from(command_message_id.0);
        let mut transaction = self.pool.begin().await?;
        let applied = sqlx::query!(
            r#"
            INSERT INTO
                chat_message_optouts (
                    chat_id,
                    user_id,
                    recorded_since,
                    recorded_from_message_id,
                    command_message_id
                )
            VALUES
                (?, ?, NULL, NULL, ?) ON CONFLICT (chat_id, user_id) DO
            UPDATE
            SET
                recorded_since = NULL,
                recorded_from_message_id = NULL,
                command_message_id = excluded.command_message_id
            WHERE
                excluded.command_message_id > chat_message_optouts.command_message_id
            "#,
            chat_id.0,
            user_id,
            command_message_id,
        )
        .execute(&mut *transaction)
        .await?;
        if applied.rows_affected() == 0 {
            return Ok(());
        }
        memory::delete_for_opt_out(&mut transaction, chat_id.0, user_id).await?;
        sqlx::query!(
            r#"
            DELETE FROM
                chat_messages
            WHERE
                chat_id = ?
                AND sender_id = ?
            "#,
            chat_id.0,
            user_id,
        )
        .execute(&mut *transaction)
        .await?;
        sqlx::query!(
            r#"
            UPDATE
                chat_messages
            SET
                reply_to_sender_id = NULL
            WHERE
                chat_id = ?
                AND reply_to_sender_id = ?
            "#,
            chat_id.0,
            user_id,
        )
        .execute(&mut *transaction)
        .await?;
        sqlx::query!(
            r#"
            DELETE FROM
                message_reactions
            WHERE
                chat_id = ?
                AND user_id = ?
            "#,
            chat_id.0,
            user_id,
        )
        .execute(&mut *transaction)
        .await?;
        clear_reply_threads(&mut transaction, chat_id, user_id).await?;
        sqlx::query!(
            r#"
            DELETE FROM
                wrapped_verdicts
            WHERE
                chat_id = ?
                AND user_id = ?
            "#,
            chat_id.0,
            user_id,
        )
        .execute(&mut *transaction)
        .await?;
        transaction.commit().await?;
        Ok(())
    }

    /// Resume recording `user_id` in `chat_id` from the opt-in message
    /// `from_message_id`, sent at `since`. Earlier messages stay excluded,
    /// also from imports. Message ids order messages sent in the same second.
    /// Like [`Self::opt_out`], an opt-in that is not newer than the latest
    /// applied command changes nothing.
    ///
    /// # Errors
    ///
    /// Returns an error when the user id does not fit in SQLite or the delete
    /// fails.
    pub async fn opt_in(
        &self,
        chat_id: ChatId,
        user_id: UserId,
        since: DateTime<Utc>,
        from_message_id: MessageId,
    ) -> Result<()> {
        let user_id = user_id_to_i64(user_id)?;
        let since = db::timestamp(since);
        let from_message_id = i64::from(from_message_id.0);
        sqlx::query!(
            r#"
            UPDATE
                chat_message_optouts
            SET
                recorded_since = ?1,
                recorded_from_message_id = ?2,
                command_message_id = ?2
            WHERE
                chat_id = ?3
                AND user_id = ?4
                AND recorded_since IS NULL
                AND command_message_id < ?2
            "#,
            since,
            from_message_id,
            chat_id.0,
            user_id,
        )
        .execute(&self.pool)
        .await?;
        Ok(())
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

/// Delete the messages of `user_id` from Guenther's reply threads in
/// `chat_id`, with their media
async fn clear_reply_threads(
    connection: &mut SqliteConnection,
    chat_id: ChatId,
    user_id: i64,
) -> Result<()> {
    // Guenther's answers carry the media of the message they analysed, also
    // after that message expired
    sqlx::query!(
        r#"
        UPDATE
            reply_messages
        SET
            media_kind = NULL,
            media_file_id = NULL,
            media_owner_id = NULL
        WHERE
            chat_id = ?
            AND media_owner_id = ?
        "#,
        chat_id.0,
        user_id,
    )
    .execute(&mut *connection)
    .await?;
    sqlx::query!(
        r#"
        DELETE FROM
            reply_messages
        WHERE
            chat_id = ?
            AND member_id = ?
        "#,
        chat_id.0,
        user_id,
    )
    .execute(connection)
    .await?;
    Ok(())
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

async fn is_sender_excluded<'e>(
    executor: impl SqliteExecutor<'e>,
    message: &ChatMessage,
) -> Result<bool> {
    let chat_id = message.chat_id.0;
    let message_id = i64::from(message.message_id.0);
    let created_at = db::timestamp(message.created_at);
    let excluded = sqlx::query_scalar!(
        r#"
        SELECT
            EXISTS (
                SELECT
                    1
                FROM
                    chat_message_optouts
                WHERE
                    chat_id = ?1
                    AND user_id = ?2
                    AND (
                        recorded_since IS NULL
                        OR ?3 < recorded_since
                        OR (
                            ?3 = recorded_since
                            AND ?4 < recorded_from_message_id
                        )
                    )
            ) AS "excluded!: bool"
        "#,
        chat_id,
        message.sender.id,
        created_at,
        message_id,
    )
    .fetch_one(executor)
    .await?;
    Ok(excluded)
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
    use teloxide::types::ChatId;

    pub const CHAT: ChatId = ChatId(-100);
    pub const OTHER_CHAT: ChatId = ChatId(-200);
    pub const ALICE: u64 = 7;
    pub const BOB: u64 = 8;
    /// 2025-11-13 12:00:00 UTC
    pub const SENT_AT: i64 = 1_763_035_200;

    pub async fn store() -> ChatMessages {
        ChatMessages::new(assert_ok!(db::connect("sqlite::memory:").await))
    }

    pub fn timestamp_at(offset: i64) -> DateTime<Utc> {
        let seconds = assert_some!(SENT_AT.checked_add(offset));
        assert_some!(DateTime::from_timestamp(seconds, 0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{ALICE, BOB, CHAT, OTHER_CHAT, SENT_AT, store, timestamp_at};
    use claims::{assert_ok, assert_some};
    use rstest::rstest;
    use serde_json::{Value, json};

    #[derive(Debug)]
    struct Row {
        message_id: i64,
        sender_id: i64,
        sender_name: String,
        sender_is_bot: bool,
        created_at: String,
        kind: String,
        text: Option<String>,
        char_len: i64,
        reply_to_message_id: Option<i64>,
        reply_to_sender_id: Option<i64>,
        media_group_id: Option<String>,
        is_forward: bool,
        duration_secs: Option<i64>,
        file_unique_id: Option<String>,
        file_id: Option<String>,
        sticker_set_name: Option<String>,
        sticker_emoji: Option<String>,
        source: String,
        edited_at: Option<String>,
    }

    async fn rows(store: &ChatMessages, chat_id: ChatId) -> Vec<Row> {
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

    async fn row_ids(store: &ChatMessages, chat_id: ChatId) -> Vec<i64> {
        rows(store, chat_id)
            .await
            .into_iter()
            .map(|row| row.message_id)
            .collect()
    }

    async fn only_row(store: &ChatMessages) -> Row {
        let mut rows = rows(store, CHAT).await;
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_some!(rows.pop())
    }

    fn user(id: u64, name: &str) -> Value {
        json!({ "id": id, "is_bot": false, "first_name": name })
    }

    fn with(mut base: Value, extra: Value) -> Value {
        if let (Value::Object(base), Value::Object(extra)) = (&mut base, extra) {
            base.extend(extra);
        }
        base
    }

    fn raw_message_in(chat_id: ChatId, message_id: i32, content: Value) -> Value {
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

    fn message_in(chat_id: ChatId, message_id: i32, content: Value) -> Message {
        assert_ok!(serde_json::from_value(raw_message_in(
            chat_id, message_id, content
        )))
    }

    fn message(message_id: i32, content: Value) -> Message {
        message_in(CHAT, message_id, content)
    }

    fn text(message_id: i32, text: &str) -> Message {
        message(message_id, json!({ "text": text }))
    }

    fn from(sender: u64, name: &str, message_id: i32) -> Message {
        message(
            message_id,
            json!({ "from": user(sender, name), "text": "hi" }),
        )
    }

    fn file(unique_id: &str) -> Value {
        json!({ "file_id": format!("id-{unique_id}"), "file_unique_id": unique_id, "file_size": 1 })
    }

    #[rstest]
    #[case::text(json!({ "text": "hello" }), "text", None, None)]
    #[case::photo(
        json!({ "photo": [with(file("p"), json!({ "width": 1, "height": 1 }))] }),
        "photo", None, None
    )]
    #[case::video(
        json!({ "video": with(file("v"), json!({ "width": 1, "height": 1, "duration": 3, "mime_type": "video/mp4" })) }),
        "video", None, Some(3)
    )]
    #[case::animation(
        json!({ "animation": with(file("a"), json!({ "width": 1, "height": 1, "duration": 2, "mime_type": "video/mp4" })) }),
        "animation", Some("a"), None
    )]
    #[case::sticker(
        json!({ "sticker": with(file("s"), json!({
            "width": 1, "height": 1, "is_animated": false, "is_video": false, "type": "regular",
        })) }),
        "sticker", Some("s"), None
    )]
    #[case::voice(json!({ "voice": with(file("vo"), json!({ "duration": 4, "mime_type": "audio/ogg" })) }), "voice", None, Some(4))]
    #[case::video_note(
        json!({ "video_note": with(file("n"), json!({ "length": 1, "duration": 5 })) }),
        "video_note", None, Some(5)
    )]
    #[case::audio(json!({ "audio": with(file("au"), json!({ "duration": 6, "mime_type": "audio/mpeg" })) }), "audio", None, None)]
    #[case::document(json!({ "document": file("d") }), "document", None, None)]
    #[case::poll(
        json!({ "poll": {
            "id": "1", "question": "Who wins?", "options": [], "total_voter_count": 0,
            "is_closed": false, "is_anonymous": false, "type": "regular",
            "allows_multiple_answers": false,
        } }),
        "poll", None, None
    )]
    #[case::location(json!({ "location": { "latitude": 1.0, "longitude": 2.0 } }), "other", None, None)]
    #[case::dice(json!({ "dice": { "emoji": "🎲", "value": 3 } }), "other", None, None)]
    #[tokio::test]
    async fn records_each_kind_and_duration(
        #[case] content: Value,
        #[case] kind: &str,
        #[case] file_unique_id: Option<&str>,
        #[case] duration: Option<i64>,
    ) {
        let store = store().await;
        assert!(assert_ok!(store.record_message(&message(1, content)).await));
        let row = only_row(&store).await;
        assert_eq!(row.kind, kind);
        assert_eq!(row.file_unique_id.as_deref(), file_unique_id);
        assert_eq!(row.file_id, file_unique_id.map(|id| format!("id-{id}")));
        assert_eq!(row.duration_secs, duration);
    }

    #[tokio::test]
    async fn skips_service_messages() {
        let store = store().await;
        let service = message(1, json!({ "new_chat_members": [user(BOB, "Bob")] }));
        assert!(!assert_ok!(store.record_message(&service).await));
        assert!(rows(&store, CHAT).await.is_empty());
    }

    #[tokio::test]
    async fn skips_private_chats() {
        let store = store().await;
        let private = ChatId(i64::try_from(ALICE).unwrap_or_default());
        let mut msg = text(1, "hi");
        msg.chat = assert_ok!(serde_json::from_value(
            json!({ "id": private.0, "type": "private", "first_name": "Alice" })
        ));
        assert!(!assert_ok!(store.record_message(&msg).await));
        assert!(rows(&store, private).await.is_empty());
    }

    #[tokio::test]
    async fn records_the_message_details() {
        let store = store().await;
        let msg = message(
            5,
            json!({
                "from": { "id": ALICE, "is_bot": true, "first_name": "Alice", "last_name": "Smith" },
                "caption": "größer",
                "video": with(file("v"), json!({ "width": 1, "height": 1, "duration": 12, "mime_type": "video/mp4" })),
                "media_group_id": "album",
                "forward_origin": { "type": "hidden_user", "date": SENT_AT, "sender_user_name": "Eve" },
            }),
        );
        assert_ok!(store.record_message(&msg).await);

        let row = only_row(&store).await;
        assert_eq!(
            (
                row.message_id,
                row.sender_id,
                row.sender_name.as_str(),
                row.sender_is_bot
            ),
            (5, 7, "Alice Smith", true)
        );
        assert_eq!(
            (row.created_at.as_str(), row.text.as_deref(), row.char_len),
            ("2025-11-13 12:00:00", Some("größer"), 6)
        );
        assert_eq!(
            (
                row.media_group_id.as_deref(),
                row.is_forward,
                row.duration_secs
            ),
            (Some("album"), true, Some(12))
        );
        assert_eq!(
            (row.file_unique_id, row.source.as_str(), row.edited_at),
            (None, "live", None)
        );
    }

    #[tokio::test]
    async fn records_sticker_details() {
        let store = store().await;
        let sticker = with(
            file("sticker-1"),
            json!({
                "width": 1, "height": 1, "is_animated": false, "is_video": false,
                "type": "regular", "emoji": "😂", "set_name": "Memes",
            }),
        );
        assert_ok!(
            store
                .record_message(&message(1, json!({ "sticker": sticker })))
                .await
        );

        let row = only_row(&store).await;
        assert_eq!(row.file_unique_id.as_deref(), Some("sticker-1"));
        assert_eq!(row.sticker_set_name.as_deref(), Some("Memes"));
        assert_eq!(row.sticker_emoji.as_deref(), Some("😂"));
        assert_eq!((row.text, row.char_len), (None, 0));
    }

    #[tokio::test]
    async fn records_the_replied_to_sender() {
        let store = store().await;
        let parent = raw_message_in(
            CHAT,
            1,
            json!({ "from": user(BOB, "Bob"), "text": "first" }),
        );
        let reply = message(2, json!({ "text": "second", "reply_to_message": parent }));
        assert_ok!(store.record_message(&reply).await);

        let row = only_row(&store).await;
        assert_eq!(
            (row.reply_to_message_id, row.reply_to_sender_id),
            (Some(1), Some(8))
        );
    }

    #[tokio::test]
    async fn forum_topic_parents_are_not_replies() {
        let store = store().await;
        let topic = raw_message_in(
            CHAT,
            1,
            json!({ "from": user(BOB, "Bob"), "forum_topic_created": { "name": "Race", "icon_color": 0 } }),
        );
        let msg = message(
            2,
            json!({ "text": "hi", "message_thread_id": 1, "reply_to_message": topic }),
        );
        assert_ok!(store.record_message(&msg).await);

        let row = only_row(&store).await;
        assert_eq!(
            (row.reply_to_message_id, row.reply_to_sender_id),
            (None, None)
        );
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

    #[tokio::test]
    async fn opting_out_deletes_and_stops_recording_until_opt_in() {
        let store = store().await;
        assert_ok!(store.record_message(&from(ALICE, "Alice", 1)).await);
        assert_ok!(store.record_message(&from(BOB, "Bob", 2)).await);

        assert_ok!(store.opt_out(CHAT, UserId(ALICE), MessageId(3)).await);
        assert_eq!(
            rows(&store, CHAT)
                .await
                .iter()
                .map(|row| row.sender_id)
                .collect::<Vec<_>>(),
            [8]
        );
        assert!(!assert_ok!(
            store.record_message(&from(ALICE, "Alice", 3)).await
        ));

        assert_ok!(
            store
                .opt_in(CHAT, UserId(ALICE), timestamp_at(0), MessageId(4))
                .await
        );
        assert!(assert_ok!(
            store.record_message(&from(ALICE, "Alice", 4)).await
        ));
        assert_eq!(row_ids(&store, CHAT).await, [2, 4]);
    }

    /// Alice's message `message_id`, sent `offset` seconds after `SENT_AT`, as from a chat export.
    fn imported(message_id: i32, offset: i64) -> ChatMessage {
        let msg = message(
            message_id,
            json!({ "date": timestamp_at(offset).timestamp(), "text": "old" }),
        );
        let mut message = assert_some!(assert_ok!(ChatMessage::live(&msg)));
        message.source = MessageSource::Import;
        message
    }

    #[tokio::test]
    async fn opting_in_does_not_restore_earlier_messages() {
        let store = store().await;
        assert_ok!(store.record(&imported(1, 0)).await);
        assert_ok!(store.opt_out(CHAT, UserId(ALICE), MessageId(2)).await);
        assert_ok!(
            store
                .opt_in(CHAT, UserId(ALICE), timestamp_at(120), MessageId(3))
                .await
        );

        assert!(!assert_ok!(store.record(&imported(1, 0)).await));
        assert!(!assert_ok!(store.record(&imported(2, 60)).await));
        assert!(assert_ok!(store.record(&imported(3, 180)).await));
        assert_eq!(row_ids(&store, CHAT).await, [3]);
    }

    #[tokio::test]
    async fn opting_in_excludes_earlier_messages_from_the_same_second() {
        let store = store().await;
        assert_ok!(store.opt_out(CHAT, UserId(ALICE), MessageId(10)).await);
        assert_ok!(
            store
                .opt_in(CHAT, UserId(ALICE), timestamp_at(120), MessageId(11))
                .await
        );

        assert!(!assert_ok!(store.record(&imported(10, 120)).await));
        assert!(assert_ok!(store.record(&imported(12, 120)).await));
        assert_eq!(row_ids(&store, CHAT).await, [12]);
    }

    #[tokio::test]
    async fn replayed_preference_commands_keep_the_newer_choice() {
        let store = store().await;
        let post = message(12, json!({ "text": "back" }));
        let parent = assert_ok!(serde_json::to_value(&post));
        let reply = message(
            13,
            json!({ "from": user(BOB, "Bob"), "text": "re", "reply_to_message": parent }),
        );
        // Telegram redelivers the whole unconfirmed tail in order.
        for _ in 0..2 {
            assert_ok!(store.opt_out(CHAT, UserId(ALICE), MessageId(10)).await);
            assert_ok!(
                store
                    .opt_in(CHAT, UserId(ALICE), timestamp_at(0), MessageId(11))
                    .await
            );
            assert_ok!(store.record_message(&post).await);
            assert_ok!(store.record_message(&reply).await);
        }

        let replies: Vec<_> = rows(&store, CHAT)
            .await
            .iter()
            .map(|row| (row.message_id, row.reply_to_sender_id))
            .collect();
        assert_eq!(replies, [(12, None), (13, Some(7))]);
    }

    #[tokio::test]
    async fn opting_out_drops_the_user_from_replies() {
        let store = store().await;
        let parent = raw_message_in(CHAT, 1, json!({ "text": "first" }));
        let reply = |id| {
            message(
                id,
                json!({ "from": user(BOB, "Bob"), "text": "re", "reply_to_message": parent }),
            )
        };
        assert_ok!(store.record_message(&reply(2)).await);

        assert_ok!(store.opt_out(CHAT, UserId(ALICE), MessageId(100)).await);
        assert_ok!(store.record_message(&reply(3)).await);

        let rows = rows(&store, CHAT).await;
        assert_eq!(rows.len(), 2);
        for row in rows {
            assert_eq!(
                (row.reply_to_message_id, row.reply_to_sender_id),
                (Some(1), None)
            );
        }
    }

    #[tokio::test]
    async fn opting_out_affects_only_its_chat() {
        let store = store().await;
        let hello = |chat_id, message_id| message_in(chat_id, message_id, json!({ "text": "hi" }));
        assert_ok!(store.record_message(&hello(CHAT, 1)).await);
        assert_ok!(store.record_message(&hello(OTHER_CHAT, 1)).await);

        assert_ok!(store.opt_out(CHAT, UserId(ALICE), MessageId(100)).await);
        assert!(assert_ok!(
            store.record_message(&hello(OTHER_CHAT, 2)).await
        ));

        assert!(rows(&store, CHAT).await.is_empty());
        assert_eq!(rows(&store, OTHER_CHAT).await.len(), 2);
    }
}
