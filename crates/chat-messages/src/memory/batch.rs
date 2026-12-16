//! Reading a chat's messages in batches, in the order they were sent.

use crate::{
    Result,
    memory::{MemoryStore, Note},
};
use chrono::{DateTime, TimeDelta, Utc};
use guenther_core::{
    db,
    utils::{first_name, truncate_with_ellipsis},
};
use std::collections::HashSet;
use teloxide::types::ChatId;

/// Most messages read for one model call
pub const MAX_BATCH_MESSAGES: usize = 300;
/// Most members whose messages are read for one model call, which bounds the
/// existing notes sent along
pub const MAX_BATCH_MEMBERS: usize = 40;
/// New messages needed for a model call once the history is read
const MIN_NEW_MESSAGES: usize = 100;
const MAX_MESSAGE_CHARS: usize = 300;
const MAX_NAME_CHARS: usize = 64;
/// How old a message must be to be read. Reading goes by send time and never
/// back, so this leaves time for every message of a second to be recorded.
/// It need not cover slow handlers: the dispatcher handles the updates of a
/// chat one at a time in the order they were sent, so a live message is never
/// recorded after a newer one of its chat.
const SETTLE_TIME: TimeDelta = TimeDelta::minutes(1);

/// One message for the model to take notes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchMessage {
    pub sender_id: i64,
    /// First name only. Members can share one, so `sender_id` tells them apart.
    pub sender_name: String,
    /// `YYYY-MM-DD HH:MM:SS` in UTC
    pub created_at: String,
    /// One line, without links.
    pub text: String,
}

/// The next messages of a chat to take notes from, oldest first.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MemoryBatch {
    pub chat_id: i64,
    /// Messages with something to read; may be empty.
    pub messages: Vec<BatchMessage>,
    /// The notes on the chat and on the senders of `messages`
    pub notes: Vec<Note>,
    /// Whether this is part of the first pass over the stored history.
    pub history: bool,
    /// Whether the first pass ends with this batch.
    pub ends_history: bool,
    /// Messages and batches read before this one
    pub messages_read: i64,
    pub batches_read: i64,
    /// Failed attempts at this batch, and how many were the model's answer.
    pub failures: i64,
    pub rejections: i64,
    /// Messages this batch covers, including ones without anything to read.
    pub covered: i64,
    pub(super) read_to: Cursor,
    pub(super) revision: i64,
}

/// The last message read, in `(created_at, message_id)` order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Cursor {
    pub(super) created_at: String,
    pub(super) message_id: i64,
}

/// A chat's row of `memory_progress`; the default is a chat not started yet,
/// like the column defaults
#[derive(Debug, Default)]
struct Progress {
    read_created_at: String,
    read_message_id: i64,
    history_read: bool,
    messages_read: i64,
    batches_read: i64,
    failures: i64,
    rejections: i64,
    revision: i64,
}

#[derive(Debug)]
struct Row {
    message_id: i64,
    sender_id: i64,
    sender_name: String,
    created_at: String,
    text: String,
}

impl MemoryStore {
    /// The next batch to take notes from as of `now`, from the chat that has
    /// waited longest; `None` when no chat has one. During the first pass any
    /// number of messages is a batch, and afterwards a chat needs
    /// `MIN_NEW_MESSAGES`.
    ///
    /// # Errors
    ///
    /// Returns an error when a query fails.
    pub async fn next_batch(&self, now: DateTime<Utc>) -> Result<Option<MemoryBatch>> {
        for chat_id in self.due_chats(now).await? {
            if let Some(batch) = self.chat_batch(chat_id, now).await? {
                return Ok(Some(batch));
            }
        }
        Ok(None)
    }

    /// The chats with stored messages that may be read at `now`.
    async fn due_chats(&self, now: DateTime<Utc>) -> Result<Vec<i64>> {
        let now = db::timestamp(now);
        // Steps from chat to chat through the index instead of reading every
        // message.
        let chats = sqlx::query_scalar!(
            r#"
            WITH RECURSIVE chats (chat_id) AS (
                SELECT
                    MIN(chat_id)
                FROM
                    chat_messages
                UNION
                ALL
                SELECT
                    (
                        SELECT
                            MIN(m.chat_id)
                        FROM
                            chat_messages AS m
                        WHERE
                            m.chat_id > chats.chat_id
                    )
                FROM
                    chats
                WHERE
                    chats.chat_id IS NOT NULL
            )
            SELECT
                c.chat_id AS "chat_id!: i64"
            FROM
                chats AS c
                LEFT JOIN memory_progress AS p ON p.chat_id = c.chat_id
            WHERE
                c.chat_id IS NOT NULL
                AND COALESCE(p.next_run_at, '') <= ?
            ORDER BY
                COALESCE(p.next_run_at, ''),
                c.chat_id
            "#,
            now,
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(chats)
    }

    async fn chat_batch(&self, chat_id: i64, now: DateTime<Utc>) -> Result<Option<MemoryBatch>> {
        // Loaded before the messages and notes, so a change to either since
        // then makes `save` refuse the batch.
        let progress = self.progress(chat_id).await?;
        let rows = self.unread_rows(chat_id, &progress, now).await?;
        if progress.history_read && rows.len() < MIN_NEW_MESSAGES {
            return Ok(None);
        }
        let row_count = rows.len();
        let mut members = HashSet::new();
        let rows: Vec<Row> = rows
            .into_iter()
            .take_while(|row| {
                members.contains(&row.sender_id)
                    || (members.len() < MAX_BATCH_MEMBERS && members.insert(row.sender_id))
            })
            .collect();
        let ends_history =
            !progress.history_read && rows.len() == row_count && row_count < MAX_BATCH_MESSAGES;
        let read_to = rows.last().map_or(
            Cursor {
                created_at: progress.read_created_at,
                message_id: progress.read_message_id,
            },
            |row| Cursor {
                created_at: row.created_at.clone(),
                message_id: row.message_id,
            },
        );
        let covered = i64::try_from(rows.len()).unwrap_or(i64::MAX);
        let messages: Vec<BatchMessage> = rows.into_iter().filter_map(Row::into_message).collect();
        let senders: HashSet<i64> = messages.iter().map(|message| message.sender_id).collect();
        let mut notes = self.notes(ChatId(chat_id)).await?;
        notes.retain(|note| {
            note.user_id
                .is_none_or(|user_id| senders.contains(&user_id))
        });
        Ok(Some(MemoryBatch {
            chat_id,
            messages,
            notes,
            history: !progress.history_read,
            ends_history,
            messages_read: progress.messages_read,
            batches_read: progress.batches_read,
            failures: progress.failures,
            rejections: progress.rejections,
            covered,
            read_to,
            revision: progress.revision,
        }))
    }

    async fn progress(&self, chat_id: i64) -> Result<Progress> {
        let progress = sqlx::query_as!(
            Progress,
            r#"
            SELECT
                read_created_at,
                read_message_id,
                history_read_at IS NOT NULL AS "history_read!: bool",
                messages_read,
                batches_read,
                failures,
                rejections,
                revision
            FROM
                memory_progress
            WHERE
                chat_id = ?
            "#,
            chat_id,
        )
        .fetch_optional(&self.pool)
        .await?;
        Ok(progress.unwrap_or_default())
    }

    /// Members' own messages after the last one read. Left out are bots,
    /// messages on behalf of a chat, forwards, commands, messages without
    /// text, and what a member sent before `/memory forget`.
    async fn unread_rows(
        &self,
        chat_id: i64,
        progress: &Progress,
        now: DateTime<Utc>,
    ) -> Result<Vec<Row>> {
        let settled = db::timestamp(now.checked_sub_signed(SETTLE_TIME).unwrap_or(now));
        let limit = i64::try_from(MAX_BATCH_MESSAGES).unwrap_or(i64::MAX);
        let rows = sqlx::query_as!(
            Row,
            r#"
            SELECT
                m.message_id,
                m.sender_id,
                m.sender_name,
                m.created_at,
                m.text AS "text!"
            FROM
                chat_messages AS m
            WHERE
                m.chat_id = ?1
                AND (m.created_at, m.message_id) > (?2, ?3)
                AND m.created_at <= ?4
                AND m.sender_id > 0
                AND m.sender_is_bot = 0
                AND m.is_forward = 0
                AND m.text IS NOT NULL
                AND m.text NOT LIKE '/%'
                AND NOT EXISTS (
                    SELECT
                        1
                    FROM
                        memory_forgets AS f
                    WHERE
                        f.chat_id = m.chat_id
                        AND f.user_id = m.sender_id
                        AND f.forgotten_at >= m.created_at
                )
            ORDER BY
                m.created_at,
                m.message_id
            LIMIT
                ?5
            "#,
            chat_id,
            progress.read_created_at,
            progress.read_message_id,
            settled,
            limit,
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows)
    }

    /// How many messages of `chat_id` are stored, for the log.
    ///
    /// # Errors
    ///
    /// Returns an error when the query fails.
    pub async fn stored_messages(&self, chat_id: i64) -> Result<i64> {
        let count = sqlx::query_scalar!(
            r#"
            SELECT
                COUNT(*) AS "count!: i64"
            FROM
                chat_messages
            WHERE
                chat_id = ?
            "#,
            chat_id,
        )
        .fetch_one(&self.pool)
        .await?;
        Ok(count)
    }
}

impl Row {
    /// The message for the model, or `None` when nothing is left of it
    /// without its links, such as for a lone link or emoji.
    fn into_message(self) -> Option<BatchMessage> {
        let text = self
            .text
            .split_whitespace()
            .filter(|word| !word.contains("://"))
            .collect::<Vec<_>>()
            .join(" ");
        if !text.chars().any(char::is_alphanumeric) {
            return None;
        }
        Some(BatchMessage {
            sender_id: self.sender_id,
            sender_name: truncate_with_ellipsis(first_name(&self.sender_name), MAX_NAME_CHARS),
            created_at: self.created_at,
            text: truncate_with_ellipsis(&text, MAX_MESSAGE_CHARS),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ChatMessage, MessageSource,
        memory::test_support::{memory, message, next, read_all, record, texts},
        test_support::{ALICE, store},
    };
    use claims::assert_some;

    #[tokio::test]
    async fn only_members_own_readable_messages_are_read() {
        let messages = store().await;
        let changed = |id, change: fn(&mut ChatMessage)| {
            let mut message = message(id, ALICE, i64::from(id), MessageSource::Live);
            change(&mut message);
            message
        };
        record(
            &messages,
            &[
                changed(1, |message| message.sender.is_bot = true),
                changed(2, |message| message.sender.id = -100),
                changed(3, |message| message.is_forward = true),
                changed(4, |message| message.text = None),
                changed(5, |message| message.text = Some("/memory".to_owned())),
                changed(6, |message| {
                    message.text = Some("https://x.com/a".to_owned());
                }),
                changed(7, |message| message.text = Some("😂😂".to_owned())),
                changed(8, |message| {
                    message.text = Some("look\nhttps://x.com/a lol".to_owned());
                }),
            ],
        )
        .await;
        let batch = assert_some!(next(&memory(&messages)).await);
        assert_eq!(texts(&batch), ["look lol"]);
        // Recorded as "Member 7"
        let names = batch.messages.iter().map(|message| &message.sender_name);
        assert_eq!(names.collect::<Vec<_>>(), ["Member"]);
    }

    #[tokio::test]
    async fn a_batch_holds_messages_of_a_limited_number_of_members() {
        let messages = store().await;
        let crowd: Vec<ChatMessage> = (1..=100_i32)
            .map(|id| message(id, u64::from(id.unsigned_abs()), 0, MessageSource::Live))
            .collect();
        record(&messages, &crowd).await;

        let first = assert_some!(next(&memory(&messages)).await);
        assert_eq!(first.messages.len(), MAX_BATCH_MEMBERS);
        assert!(!first.ends_history);
        assert_eq!(read_all(&messages).await.len(), 100);
    }
}
