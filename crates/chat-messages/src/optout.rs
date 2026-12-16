use crate::{ChatMessage, ChatMessages, Result, memory::delete_for_opt_out};
use chrono::{DateTime, Utc};
use guenther_core::{db, utils::user_id_to_i64};
use sqlx::SqliteConnection;
use std::collections::HashMap;
use teloxide::types::{ChatId, MessageId, UserId};

/// One row from `chat_message_optouts`, cached for a batch import transaction.
pub struct OptOutRule {
    recorded_since: Option<String>,
    recorded_from_message_id: Option<i64>,
}

impl OptOutRule {
    /// Whether `message` is excluded under this rule (matching the SQLite
    /// `chat_message_optouts` predicate).
    pub fn excludes(&self, message: &ChatMessage) -> bool {
        let Some(recorded_since) = &self.recorded_since else {
            return true;
        };
        let created_at = db::timestamp(message.created_at);
        if created_at < *recorded_since {
            return true;
        }
        created_at == *recorded_since
            && self
                .recorded_from_message_id
                .is_some_and(|from_id| i64::from(message.message_id.0) < from_id)
    }
}

/// Load every opt-out rule for `chat_id` in one query.
pub async fn load_opt_outs(
    connection: &mut SqliteConnection,
    chat_id: i64,
) -> Result<HashMap<i64, OptOutRule>> {
    let rows = sqlx::query!(
        r#"
        SELECT
            user_id,
            recorded_since,
            recorded_from_message_id
        FROM
            chat_message_optouts
        WHERE
            chat_id = ?
        "#,
        chat_id,
    )
    .fetch_all(connection)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| {
            (
                row.user_id,
                OptOutRule {
                    recorded_since: row.recorded_since,
                    recorded_from_message_id: row.recorded_from_message_id,
                },
            )
        })
        .collect())
}

impl ChatMessages {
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
        delete_for_opt_out(&mut transaction, chat_id.0, user_id).await?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        MessageSource,
        test_support::{
            ALICE, BOB, CHAT, OTHER_CHAT, from, message, message_in, raw_message_in, row_ids, rows,
            store, timestamp_at, user,
        },
    };
    use claims::{assert_ok, assert_some};
    use serde_json::json;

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
