//! Guenther's long-term memory: short notes on each chat and its members,
//! taken from the stored messages. Notes never cross chats.

mod batch;
mod members;
mod progress;

pub use crate::memory::{
    batch::{BatchMessage, MAX_BATCH_MEMBERS, MAX_BATCH_MESSAGES, MemoryBatch},
    members::delete_for_opt_out,
};

use crate::Result;
use chrono::{DateTime, Utc};
use guenther_core::{
    db,
    utils::{one_line, truncate_with_ellipsis, user_id_to_i64},
};
use sqlx::{SqliteConnection, SqlitePool};
use teloxide::types::{ChatId, UserId};

/// Most notes kept on one member of a chat
pub const MAX_MEMBER_NOTES: i64 = 8;
/// Most notes kept on a chat as a whole
pub const MAX_CHAT_NOTES: i64 = 12;
/// Longest note kept
pub const MAX_NOTE_CHARS: usize = 160;

/// One stored note.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Note {
    pub id: i64,
    /// The member it is about; `None` for the chat as a whole.
    pub user_id: Option<i64>,
    pub text: String,
    /// When the newest message it was based on was sent.
    pub as_of: String,
}

/// One change to a chat's notes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NoteChange {
    Add {
        /// The member the note is about; `None` for the chat as a whole.
        user_id: Option<i64>,
        text: String,
    },
    Replace {
        id: i64,
        text: String,
    },
    Delete {
        id: i64,
    },
}

/// The notes that go into one prompt.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Memories {
    pub chat: Vec<String>,
    pub member: Vec<String>,
}

/// A chat with how much of it was read, for the admin chat.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryStatus {
    pub chat_id: i64,
    pub notes: i64,
    pub messages_read: i64,
    pub history_read: bool,
}

/// Persistent store of the notes and of how far each chat was read for them.
#[derive(Debug, Clone)]
pub struct MemoryStore {
    pool: SqlitePool,
}

impl MemoryStore {
    pub const fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    /// The notes on `chat_id` as a whole and on `member` there.
    ///
    /// # Errors
    ///
    /// Returns an error when the user id does not fit in SQLite or the query
    /// fails.
    pub async fn recall(&self, chat_id: ChatId, member: Option<UserId>) -> Result<Memories> {
        let user_id = member.map(user_id_to_i64).transpose()?;
        let rows = sqlx::query!(
            r#"
            SELECT
                user_id,
                text
            FROM
                memory_notes
            WHERE
                chat_id = ?1
                AND (
                    user_id IS NULL
                    OR user_id = ?2
                )
            ORDER BY
                as_of,
                id
            "#,
            chat_id.0,
            user_id,
        )
        .fetch_all(&self.pool)
        .await?;
        let mut memories = Memories::default();
        for row in rows {
            if row.user_id.is_some() {
                memories.member.push(row.text);
            } else {
                memories.chat.push(row.text);
            }
        }
        Ok(memories)
    }

    /// Every note of `chat_id`: the chat's own first, then by member.
    ///
    /// # Errors
    ///
    /// Returns an error when the query fails.
    pub async fn notes(&self, chat_id: ChatId) -> Result<Vec<Note>> {
        let notes = sqlx::query_as!(
            Note,
            r#"
            SELECT
                id,
                user_id,
                text,
                as_of
            FROM
                memory_notes
            WHERE
                chat_id = ?
            ORDER BY
                user_id,
                as_of,
                id
            "#,
            chat_id.0,
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(notes)
    }

    /// Every chat whose messages are being read for notes.
    ///
    /// # Errors
    ///
    /// Returns an error when the query fails.
    pub async fn status(&self) -> Result<Vec<MemoryStatus>> {
        let chats = sqlx::query_as!(
            MemoryStatus,
            r#"
            SELECT
                chat_id,
                (
                    SELECT
                        COUNT(*)
                    FROM
                        memory_notes AS n
                    WHERE
                        n.chat_id = p.chat_id
                ) AS "notes!: i64",
                messages_read,
                history_read_at IS NOT NULL AS "history_read!: bool"
            FROM
                memory_progress AS p
            ORDER BY
                chat_id
            "#,
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(chats)
    }

    /// Delete every note of `chat_id` and read only messages sent after `at`
    /// for new ones, also when the first pass had not finished.
    ///
    /// Returns how many notes were deleted.
    ///
    /// # Errors
    ///
    /// Returns an error when a query fails.
    pub async fn clear(&self, chat_id: ChatId, at: DateTime<Utc>) -> Result<u64> {
        let at = db::timestamp(at);
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let deleted = delete_notes(&mut transaction, chat_id.0).await?;
        // The largest id, so no other message of that second is read either.
        sqlx::query!(
            r#"
            INSERT INTO
                memory_progress (
                    chat_id,
                    read_created_at,
                    read_message_id,
                    history_read_at,
                    revision
                )
            SELECT
                ?1,
                ?2,
                ?3,
                ?2,
                1
            WHERE
                EXISTS (
                    SELECT
                        1
                    FROM
                        chat_messages
                    WHERE
                        chat_id = ?1
                ) ON CONFLICT (chat_id) DO
            UPDATE
            SET
                read_created_at = excluded.read_created_at,
                read_message_id = excluded.read_message_id,
                history_read_at = COALESCE(history_read_at, excluded.history_read_at),
                failures = 0,
                rejections = 0,
                revision = revision + 1
            "#,
            chat_id.0,
            at,
            i64::MAX,
        )
        .execute(&mut *transaction)
        .await?;
        transaction.commit().await?;
        Ok(deleted)
    }

    /// Delete every note of `chat_id` and read its stored history again from
    /// the oldest message, such as after importing older history.
    ///
    /// Returns whether the chat was known.
    ///
    /// # Errors
    ///
    /// Returns an error when a query fails.
    pub async fn reread(&self, chat_id: ChatId) -> Result<bool> {
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let restarted = sqlx::query!(
            r#"
            UPDATE
                memory_progress
            SET
                read_created_at = '',
                read_message_id = 0,
                history_read_at = NULL,
                messages_read = 0,
                batches_read = 0,
                failures = 0,
                rejections = 0,
                revision = revision + 1
            WHERE
                chat_id = ?
            "#,
            chat_id.0,
        )
        .execute(&mut *transaction)
        .await?;
        delete_notes(&mut transaction, chat_id.0).await?;
        transaction.commit().await?;
        Ok(restarted.rows_affected() > 0)
    }
}

/// `raw` as a stored note: one line of at most [`MAX_NOTE_CHARS`], or `None`
/// when it is empty or holds a link, mention, or email address.
fn note_text(raw: &str) -> Option<String> {
    let line = one_line(raw);
    if line.is_empty() || line.contains("://") || line.contains('@') {
        return None;
    }
    Some(truncate_with_ellipsis(&line, MAX_NOTE_CHARS))
}

async fn delete_note(connection: &mut SqliteConnection, chat_id: i64, id: i64) -> sqlx::Result<()> {
    sqlx::query!(
        r#"
        DELETE FROM
            memory_notes
        WHERE
            chat_id = ?
            AND id = ?
        "#,
        chat_id,
        id,
    )
    .execute(connection)
    .await?;
    Ok(())
}

async fn delete_notes(connection: &mut SqliteConnection, chat_id: i64) -> sqlx::Result<u64> {
    let deleted = sqlx::query!(
        r#"
        DELETE FROM
            memory_notes
        WHERE
            chat_id = ?
        "#,
        chat_id,
    )
    .execute(connection)
    .await?;
    Ok(deleted.rows_affected())
}

/// Make [`MemoryStore::save`] refuse notes from batches loaded before now.
async fn bump_revision(connection: &mut SqliteConnection, chat_id: i64) -> sqlx::Result<()> {
    sqlx::query!(
        r#"
        INSERT INTO
            memory_progress (chat_id, revision)
        VALUES
            (?, 1) ON CONFLICT (chat_id) DO
        UPDATE
        SET
            revision = revision + 1
        "#,
        chat_id,
    )
    .execute(connection)
    .await?;
    Ok(())
}

#[cfg(test)]
mod test_support {
    use crate::{
        ChatMessage, ChatMessageKind, ChatMessages, MessageSource,
        memory::{MemoryBatch, MemoryStore, NoteChange},
        test_support::{CHAT, timestamp_at},
    };
    use claims::{assert_ok, assert_some};
    use guenther_core::utils::MessageSender;
    use teloxide::types::MessageId;

    /// Long after every message of these tests
    const LATER: i64 = 1_000_000;

    pub fn message(id: i32, sender: u64, offset: i64, source: MessageSource) -> ChatMessage {
        ChatMessage {
            chat_id: CHAT,
            message_id: MessageId(id),
            sender: MessageSender {
                id: assert_ok!(i64::try_from(sender)),
                name: format!("Member {sender}"),
                is_bot: false,
            },
            created_at: timestamp_at(offset),
            kind: ChatMessageKind::Text,
            text: Some(format!("message {id}")),
            reply_to_message_id: None,
            reply_to_sender_id: None,
            media_group_id: None,
            is_forward: false,
            duration_secs: None,
            file_unique_id: None,
            file_id: None,
            file_hash: None,
            sticker_set_name: None,
            sticker_emoji: None,
            source,
            edited_at: None,
        }
    }

    pub async fn record(messages: &ChatMessages, batch: &[ChatMessage]) {
        let summary = assert_ok!(messages.record_batch(batch).await);
        assert_eq!(summary.inserted, batch.len());
    }

    pub fn memory(messages: &ChatMessages) -> MemoryStore {
        MemoryStore::new(messages.pool.clone())
    }

    pub async fn next(memory: &MemoryStore) -> Option<MemoryBatch> {
        assert_ok!(memory.next_batch(timestamp_at(LATER)).await)
    }

    pub async fn save(memory: &MemoryStore, batch: &MemoryBatch, changes: &[NoteChange]) -> bool {
        let now = timestamp_at(LATER);
        assert_ok!(memory.postpone(batch.chat_id, now).await);
        assert_ok!(memory.save(batch, changes, now, now).await)
    }

    pub fn texts(batch: &MemoryBatch) -> Vec<&str> {
        batch
            .messages
            .iter()
            .map(|message| message.text.as_str())
            .collect()
    }

    /// Reads everything the store offers, as if the bot restarted before and
    /// after every batch, with the model call for each batch lost once.
    pub async fn read_all(messages: &ChatMessages) -> Vec<String> {
        let mut read = Vec::new();
        while let Some(lost) = next(&memory(messages)).await {
            let batch = assert_some!(next(&memory(messages)).await);
            assert_eq!(batch, lost);
            assert!(save(&memory(messages), &batch, &[]).await);
            read.extend(batch.messages.into_iter().map(|message| message.text));
        }
        read
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use claims::{assert_none, assert_some_eq};

    #[test]
    fn note_text_is_one_short_line_without_contact_details() {
        assert_some_eq!(note_text("  Loves\n Haas "), "Loves Haas");
        assert_some_eq!(
            note_text(&"x".repeat(500)).map(|note| note.chars().count()),
            MAX_NOTE_CHARS
        );
        for rejected in ["", " \n", "Posts https://x.com/a", "Ask @bob", "a@b.c"] {
            assert_none!(note_text(rejected));
        }
    }
}
