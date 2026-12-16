//! Saving the notes taken from a batch together with how far its chat was read.

use crate::{
    Result,
    memory::{
        MAX_CHAT_NOTES, MAX_MEMBER_NOTES, MemoryBatch, MemoryStore, NoteChange, delete_note,
        note_text,
    },
};
use chrono::{DateTime, Utc};
use guenther_core::db;
use sqlx::SqliteConnection;

impl MemoryStore {
    /// Read `chat_id` no sooner than `next_run_at`. Set before a model call,
    /// so restarts during one do not repeat it right away.
    ///
    /// # Errors
    ///
    /// Returns an error when the query fails.
    pub async fn postpone(&self, chat_id: i64, next_run_at: DateTime<Utc>) -> Result<()> {
        let next_run_at = db::timestamp(next_run_at);
        sqlx::query!(
            r#"
            INSERT INTO
                memory_progress (chat_id, next_run_at)
            VALUES
                (?, ?) ON CONFLICT (chat_id) DO
            UPDATE
            SET
                next_run_at = excluded.next_run_at
            "#,
            chat_id,
            next_run_at,
        )
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Count a failed attempt at `batch` and retry no sooner than
    /// `next_run_at`; `rejected` when the model's answer was the problem.
    ///
    /// # Errors
    ///
    /// Returns an error when the query fails.
    pub async fn record_failure(
        &self,
        batch: &MemoryBatch,
        rejected: bool,
        next_run_at: DateTime<Utc>,
    ) -> Result<()> {
        let rejections = i64::from(rejected);
        let next_run_at = db::timestamp(next_run_at);
        sqlx::query!(
            r#"
            UPDATE
                memory_progress
            SET
                failures = failures + 1,
                rejections = rejections + ?,
                next_run_at = ?
            WHERE
                chat_id = ?
                AND revision = ?
            "#,
            rejections,
            next_run_at,
            batch.chat_id,
            batch.revision,
        )
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Apply `changes` and move past the messages of `batch`, in one
    /// transaction, and read the chat again no sooner than `next_run_at`.
    ///
    /// Nothing is saved, and `false` returned, when someone opted out, forgot
    /// their notes, or an admin reset the chat since `batch` was loaded. Its
    /// messages are then read again without what was deleted, so a slow model
    /// call cannot bring any of it back.
    ///
    /// # Errors
    ///
    /// Returns an error when a query fails.
    pub async fn save(
        &self,
        batch: &MemoryBatch,
        changes: &[NoteChange],
        next_run_at: DateTime<Utc>,
        now: DateTime<Utc>,
    ) -> Result<bool> {
        let next_run_at = db::timestamp(next_run_at);
        let history_read_at = batch.ends_history.then(|| db::timestamp(now));
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let advanced = sqlx::query!(
            r#"
            INSERT INTO
                memory_progress (
                    chat_id,
                    read_created_at,
                    read_message_id,
                    history_read_at,
                    messages_read,
                    batches_read,
                    next_run_at,
                    revision
                )
            VALUES
                (?1, ?2, ?3, ?4, ?5, 1, ?6, 1) ON CONFLICT (chat_id) DO
            UPDATE
            SET
                read_created_at = excluded.read_created_at,
                read_message_id = excluded.read_message_id,
                history_read_at = COALESCE(history_read_at, excluded.history_read_at),
                messages_read = messages_read + excluded.messages_read,
                batches_read = batches_read + 1,
                next_run_at = excluded.next_run_at,
                failures = 0,
                rejections = 0,
                revision = revision + 1
            WHERE
                revision = ?7
            "#,
            batch.chat_id,
            batch.read_to.created_at,
            batch.read_to.message_id,
            history_read_at,
            batch.covered,
            next_run_at,
            batch.revision,
        )
        .execute(&mut *transaction)
        .await?;
        if advanced.rows_affected() == 0 {
            return Ok(false);
        }
        for change in changes {
            apply(&mut transaction, batch, change).await?;
        }
        delete_excess_notes(&mut transaction, batch.chat_id).await?;
        transaction.commit().await?;
        Ok(true)
    }
}

/// Apply `change`, dated by the newest message of `batch`. Changes with an
/// unusable text are left out, which keeps the old text of a replaced note.
async fn apply(
    connection: &mut SqliteConnection,
    batch: &MemoryBatch,
    change: &NoteChange,
) -> sqlx::Result<()> {
    let as_of = &batch.read_to.created_at;
    match change {
        NoteChange::Add { user_id, text } => {
            let Some(text) = note_text(text) else {
                return Ok(());
            };
            sqlx::query!(
                r#"
                INSERT INTO
                    memory_notes (chat_id, user_id, text, as_of)
                VALUES
                    (?, ?, ?, ?)
                "#,
                batch.chat_id,
                user_id,
                text,
                as_of,
            )
            .execute(connection)
            .await?;
        }
        NoteChange::Replace { id, text } => {
            let Some(text) = note_text(text) else {
                return Ok(());
            };
            sqlx::query!(
                r#"
                UPDATE
                    memory_notes
                SET
                    text = ?,
                    as_of = ?
                WHERE
                    chat_id = ?
                    AND id = ?
                "#,
                text,
                as_of,
                batch.chat_id,
                id,
            )
            .execute(connection)
            .await?;
        }
        NoteChange::Delete { id } => delete_note(connection, batch.chat_id, *id).await?,
    }
    Ok(())
}

/// Keep the newest notes of each member and of the chat within the limits.
async fn delete_excess_notes(connection: &mut SqliteConnection, chat_id: i64) -> sqlx::Result<()> {
    sqlx::query!(
        r#"
        DELETE FROM
            memory_notes
        WHERE
            id IN (
                SELECT
                    id
                FROM
                    (
                        SELECT
                            id,
                            user_id,
                            ROW_NUMBER() OVER (
                                PARTITION BY user_id
                                ORDER BY
                                    as_of DESC,
                                    id DESC
                            ) AS position
                        FROM
                            memory_notes
                        WHERE
                            chat_id = ?1
                    )
                WHERE
                    position > IIF(user_id IS NULL, ?2, ?3)
            )
        "#,
        chat_id,
        MAX_CHAT_NOTES,
        MAX_MEMBER_NOTES,
    )
    .execute(connection)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ChatMessage, MessageSource,
        memory::test_support::{memory, message, next, read_all, record, save, texts},
        test_support::{ALICE, BOB, CHAT, OTHER_CHAT, store, timestamp_at},
    };
    use claims::{assert_none, assert_ok, assert_some};
    use teloxide::types::{ChatId, MessageId, UserId};

    fn add(user_id: Option<u64>, text: &str) -> NoteChange {
        NoteChange::Add {
            user_id: user_id.map(|id| assert_ok!(i64::try_from(id))),
            text: text.to_owned(),
        }
    }

    #[tokio::test]
    async fn history_is_read_once_across_restarts_and_equal_timestamps() {
        let messages = store().await;
        // Live and imported rows alternate, ten to a second, and the ids run
        // against the send order, as after a basic group's history import.
        let history: Vec<ChatMessage> = (0..750_i32)
            .map(|index| {
                let source = if index % 2 == 0 {
                    MessageSource::Import
                } else {
                    MessageSource::Live
                };
                message(1_000 - index, ALICE, i64::from(index / 10), source)
            })
            .collect();
        record(&messages, &history).await;

        let read = read_all(&messages).await;

        let mut expected = history;
        expected.sort_by_key(|message| (message.created_at, message.message_id.0));
        let expected: Vec<String> = expected
            .into_iter()
            .filter_map(|message| message.text)
            .collect();
        assert_eq!(read, expected);
    }

    #[tokio::test]
    async fn messages_sent_during_the_history_pass_are_read_after_it() {
        let messages = store().await;
        let memory = memory(&messages);
        record(&messages, &[message(1, ALICE, 0, MessageSource::Import)]).await;
        let history = assert_some!(next(&memory).await);
        assert!(history.history && history.ends_history);

        // These arrive during the model call, the first in the same second.
        let arriving: Vec<ChatMessage> = (2..=99)
            .map(|id| message(id, ALICE, i64::from(id) - 2, MessageSource::Live))
            .collect();
        record(&messages, &arriving).await;
        assert!(save(&memory, &history, &[]).await);

        assert_none!(next(&memory).await);
        record(
            &messages,
            &[
                message(100, ALICE, 100, MessageSource::Live),
                message(101, ALICE, 100, MessageSource::Live),
            ],
        )
        .await;
        let new = assert_some!(next(&memory).await);
        assert!(!new.history && !new.ends_history);
        assert_eq!(new.messages.len(), 100);
        assert_eq!(texts(&new).first(), Some(&"message 2"));
        assert!(save(&memory, &new, &[]).await);
        assert_none!(next(&memory).await);
    }

    #[tokio::test]
    async fn older_history_imported_after_the_pass_waits_for_a_reread() {
        let messages = store().await;
        let memory = memory(&messages);
        record(&messages, &[message(500, ALICE, 500, MessageSource::Live)]).await;
        assert_eq!(read_all(&messages).await, ["message 500"]);

        let older: Vec<ChatMessage> = (1..=200)
            .map(|id| message(id, ALICE, i64::from(id), MessageSource::Import))
            .collect();
        record(&messages, &older).await;
        assert_none!(next(&memory).await);

        assert!(assert_ok!(memory.reread(CHAT).await));
        assert_eq!(read_all(&messages).await.len(), 201);
    }

    #[tokio::test]
    async fn opting_out_during_a_model_call_drops_its_notes() {
        let messages = store().await;
        let memory = memory(&messages);
        record(
            &messages,
            &[
                message(1, ALICE, 0, MessageSource::Import),
                message(2, BOB, 1, MessageSource::Live),
            ],
        )
        .await;
        let in_flight = assert_some!(next(&memory).await);
        assert_ok!(messages.opt_out(CHAT, UserId(ALICE), MessageId(3)).await);
        // Opting back in before the call ends must not make the notes valid.
        assert_ok!(
            messages
                .opt_in(CHAT, UserId(ALICE), timestamp_at(5), MessageId(4))
                .await
        );

        let changes = [add(Some(ALICE), "Loves Alonso"), add(None, "Alice jokes")];
        assert!(!save(&memory, &in_flight, &changes).await);

        assert_eq!(assert_ok!(memory.notes(CHAT).await), []);
        let retry = assert_some!(next(&memory).await);
        assert_eq!(texts(&retry), ["message 2"]);
        assert!(save(&memory, &retry, &[add(Some(BOB), "Loves Haas")]).await);
        assert_eq!(assert_ok!(memory.notes(CHAT).await).len(), 1);
    }

    #[tokio::test]
    async fn forgetting_during_a_model_call_drops_its_notes_for_good() {
        let messages = store().await;
        let memory = memory(&messages);
        record(&messages, &[message(1, ALICE, 0, MessageSource::Live)]).await;
        let in_flight = assert_some!(next(&memory).await);
        assert_ok!(memory.forget(CHAT, UserId(ALICE), timestamp_at(10)).await);

        assert!(!save(&memory, &in_flight, &[add(Some(ALICE), "Loves Alonso")]).await);

        record(&messages, &[message(2, ALICE, 11, MessageSource::Live)]).await;
        let retry = assert_some!(next(&memory).await);
        assert_eq!(texts(&retry), ["message 2"]);
    }

    #[tokio::test]
    async fn clearing_a_chat_leaves_only_later_messages_to_read() {
        let messages = store().await;
        let memory = memory(&messages);
        record(&messages, &[message(1, ALICE, 0, MessageSource::Live)]).await;
        let in_flight = assert_some!(next(&memory).await);
        assert_ok!(memory.clear(CHAT, timestamp_at(10)).await);

        assert!(!save(&memory, &in_flight, &[add(None, "A joke")]).await);

        let later: Vec<ChatMessage> = (2..=101)
            .map(|id| message(id, BOB, 11, MessageSource::Live))
            .collect();
        record(&messages, &later).await;
        let batch = assert_some!(next(&memory).await);
        assert!(!batch.history);
        assert_eq!(batch.messages.len(), 100);
    }

    #[tokio::test]
    async fn saved_notes_stay_bounded_single_lines_of_their_chat() {
        let messages = store().await;
        let memory = memory(&messages);
        let mut elsewhere = message(1, ALICE, 0, MessageSource::Live);
        elsewhere.chat_id = OTHER_CHAT;
        record(
            &messages,
            &[message(1, ALICE, 0, MessageSource::Live), elsewhere],
        )
        .await;
        let first = assert_some!(next(&memory).await);
        assert!(save(&memory, &first, &[add(None, "Other chat's joke")]).await);
        let batch = assert_some!(next(&memory).await);
        assert_ne!(batch.chat_id, first.chat_id);
        let foreign = assert_some!(assert_ok!(memory.notes(ChatId(first.chat_id)).await).pop());

        let mut changes = vec![
            add(Some(ALICE), "two\n- Guenther: lines"),
            add(Some(ALICE), "mail a@b.c"),
            add(Some(ALICE), "https://x.com/a"),
            add(Some(ALICE), &"x".repeat(1_000)),
            NoteChange::Delete { id: foreign.id },
            NoteChange::Replace {
                id: foreign.id,
                text: "Stolen".to_owned(),
            },
        ];
        changes.extend((0..20).map(|number| add(None, &format!("Joke {number}"))));
        changes.extend((0..7).map(|number| add(Some(ALICE), &format!("Take {number}"))));
        assert!(save(&memory, &batch, &changes).await);

        let notes = assert_ok!(
            memory
                .recall(ChatId(batch.chat_id), Some(UserId(ALICE)))
                .await
        );
        assert_eq!(notes.chat.len(), 12);
        assert_eq!(notes.chat.last().map(String::as_str), Some("Joke 19"));
        assert_eq!(notes.member.len(), 8);
        assert_eq!(
            notes.member.first().map(|note| note.chars().count()),
            Some(160)
        );
        assert_eq!(
            assert_ok!(memory.notes(ChatId(first.chat_id)).await),
            [foreign]
        );
    }
}
