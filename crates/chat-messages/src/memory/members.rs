//! What a member can do with the notes on them: look, delete, and opt out.

use crate::{
    Result,
    memory::{MemoryStore, bump_revision, delete_note},
};
use chrono::{DateTime, Utc};
use guenther_core::{db, utils::user_id_to_i64};
use sqlx::SqliteConnection;
use std::collections::HashMap;
use teloxide::types::{ChatId, UserId};

impl MemoryStore {
    /// The newest recorded name of `user_id` in `chat_id`.
    ///
    /// # Errors
    ///
    /// Returns an error when the query fails.
    pub async fn member_name(&self, chat_id: ChatId, user_id: i64) -> Result<Option<String>> {
        let name = sqlx::query_scalar!(
            r#"
            SELECT
                sender_name
            FROM
                chat_messages
            WHERE
                chat_id = ?
                AND sender_id = ?
            ORDER BY
                created_at DESC,
                message_id DESC
            LIMIT
                1
            "#,
            chat_id.0,
            user_id,
        )
        .fetch_optional(&self.pool)
        .await?;
        Ok(name)
    }

    /// The newest recorded name of every member who has a note in `chat_id`.
    ///
    /// # Errors
    ///
    /// Returns an error when the query fails.
    pub async fn member_names(&self, chat_id: ChatId) -> Result<HashMap<i64, String>> {
        let rows = sqlx::query!(
            r#"
            SELECT
                sender_id AS "sender_id!: i64",
                sender_name AS "sender_name!: String"
            FROM
                (
                    SELECT
                        m.sender_id,
                        m.sender_name,
                        ROW_NUMBER() OVER (
                            PARTITION BY m.sender_id
                            ORDER BY
                                m.created_at DESC,
                                m.message_id DESC
                        ) AS rn
                    FROM
                        chat_messages AS m
                    WHERE
                        m.chat_id = ?1
                        AND m.sender_id IN (
                            SELECT
                                DISTINCT user_id
                            FROM
                                memory_notes
                            WHERE
                                chat_id = ?1
                                AND user_id IS NOT NULL
                        )
                )
            WHERE
                rn = 1
            "#,
            chat_id.0,
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|row| (row.sender_id, row.sender_name))
            .collect())
    }

    /// Delete the notes on `user_id` in `chat_id`, and never read their
    /// messages sent up to `at` for notes again. Notes being written from
    /// earlier messages are not saved.
    ///
    /// Returns how many notes were deleted.
    ///
    /// # Errors
    ///
    /// Returns an error when the user id does not fit in SQLite or a query
    /// fails.
    pub async fn forget(&self, chat_id: ChatId, user_id: UserId, at: DateTime<Utc>) -> Result<u64> {
        let user_id = user_id_to_i64(user_id)?;
        let forgotten_at = db::timestamp(at);
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        sqlx::query!(
            r#"
            INSERT INTO
                memory_forgets (chat_id, user_id, forgotten_at)
            VALUES
                (?, ?, ?) ON CONFLICT (chat_id, user_id) DO
            UPDATE
            SET
                forgotten_at = MAX(forgotten_at, excluded.forgotten_at)
            "#,
            chat_id.0,
            user_id,
            forgotten_at,
        )
        .execute(&mut *transaction)
        .await?;
        let deleted = delete_member_notes(&mut transaction, chat_id.0, user_id).await?;
        bump_revision(&mut transaction, chat_id.0).await?;
        transaction.commit().await?;
        Ok(deleted)
    }
}

/// Delete what the notes of `chat_id` say about `user_id`, who is opting out:
/// the notes on them, other members' notes that name them, and every note on
/// the chat itself, since those are not attributed to anyone. Notes being
/// written from messages read before are not saved.
///
/// Must run before the member's messages are deleted, which hold their names.
pub async fn delete_for_opt_out(
    connection: &mut SqliteConnection,
    chat_id: i64,
    user_id: i64,
) -> sqlx::Result<()> {
    let names = sqlx::query_scalar!(
        r#"
        SELECT
            DISTINCT sender_name
        FROM
            chat_messages
        WHERE
            chat_id = ?
            AND sender_id = ?
        "#,
        chat_id,
        user_id,
    )
    .fetch_all(&mut *connection)
    .await?;
    let others = sqlx::query!(
        r#"
        SELECT
            id,
            text
        FROM
            memory_notes
        WHERE
            chat_id = ?
            AND user_id <> ?
        "#,
        chat_id,
        user_id,
    )
    .fetch_all(&mut *connection)
    .await?;
    for note in others {
        if names.iter().any(|name| mentions_name(&note.text, name)) {
            delete_note(&mut *connection, chat_id, note.id).await?;
        }
    }
    delete_member_notes(&mut *connection, chat_id, user_id).await?;
    sqlx::query!(
        r#"
        DELETE FROM
            memory_notes
        WHERE
            chat_id = ?
            AND user_id IS NULL
        "#,
        chat_id,
    )
    .execute(&mut *connection)
    .await?;
    bump_revision(connection, chat_id).await
}

/// Whether `note` contains any word of `name`. Longer words match without
/// their last letter and inside other words, so inflected names count; a false
/// match only costs a note.
fn mentions_name(note: &str, name: &str) -> bool {
    const MIN_SUBSTRING_CHARS: usize = 3;
    const MIN_STEM_CHARS: usize = 4;
    let note = note.to_lowercase();
    name.to_lowercase().split_whitespace().any(|part| {
        let length = part.chars().count();
        if length < MIN_SUBSTRING_CHARS {
            return note
                .split(|c: char| !c.is_alphanumeric())
                .any(|word| word == part);
        }
        let stem: String = part
            .chars()
            .take(length.saturating_sub(1).max(MIN_STEM_CHARS))
            .collect();
        note.contains(&stem)
    })
}

async fn delete_member_notes(
    connection: &mut SqliteConnection,
    chat_id: i64,
    user_id: i64,
) -> sqlx::Result<u64> {
    let deleted = sqlx::query!(
        r#"
        DELETE FROM
            memory_notes
        WHERE
            chat_id = ?
            AND user_id = ?
        "#,
        chat_id,
        user_id,
    )
    .execute(connection)
    .await?;
    Ok(deleted.rows_affected())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ChatMessages,
        memory::Memories,
        test_support::{ALICE, BOB, CHAT, OTHER_CHAT, store},
    };
    use claims::assert_ok;
    use rstest::rstest;
    use teloxide::types::{Message, MessageId};

    async fn add_note(memory: &MemoryStore, chat_id: ChatId, user_id: Option<u64>, text: &str) {
        let user_id = user_id.map(|id| assert_ok!(i64::try_from(id)));
        assert_ok!(
            sqlx::query!(
                r#"
                INSERT INTO
                    memory_notes (chat_id, user_id, text, as_of)
                VALUES
                    (?, ?, ?, '2025-11-13 12:00:00')
                "#,
                chat_id.0,
                user_id,
                text,
            )
            .execute(&memory.pool)
            .await
        );
    }

    async fn texts(memory: &MemoryStore, chat_id: ChatId) -> Vec<String> {
        assert_ok!(memory.notes(chat_id).await)
            .into_iter()
            .map(|note| note.text)
            .collect()
    }

    /// A message from Alice, so that her name is known.
    async fn record_alice(messages: &ChatMessages) {
        let message: Message = assert_ok!(serde_json::from_value(serde_json::json!({
            "message_id": 1,
            "date": 1_763_035_200,
            "chat": { "id": CHAT.0, "type": "supergroup", "title": "Group" },
            "from": { "id": ALICE, "is_bot": false, "first_name": "Alise", "last_name": "B" },
            "text": "hi",
        })));
        assert!(assert_ok!(messages.record_message(&message).await));
    }

    #[tokio::test]
    async fn opting_out_deletes_every_note_that_may_be_about_the_member() {
        let messages = store().await;
        let memory = MemoryStore::new(messages.pool.clone());
        record_alice(&messages).await;
        add_note(&memory, CHAT, Some(ALICE), "Loves Alonso").await;
        add_note(&memory, CHAT, None, "Everyone shouts GP2 engine").await;
        add_note(&memory, CHAT, Some(BOB), "Argues with alises friends").await;
        add_note(&memory, CHAT, Some(BOB), "Picks Haas to win").await;
        add_note(&memory, OTHER_CHAT, Some(ALICE), "Loves Haas").await;

        assert_ok!(messages.opt_out(CHAT, UserId(ALICE), MessageId(2)).await);

        assert_eq!(texts(&memory, CHAT).await, ["Picks Haas to win"]);
        assert_eq!(texts(&memory, OTHER_CHAT).await, ["Loves Haas"]);
    }

    #[tokio::test]
    async fn recalling_and_forgetting_touch_only_the_members_own_notes() {
        let messages = store().await;
        let memory = MemoryStore::new(messages.pool.clone());
        add_note(&memory, CHAT, Some(ALICE), "Loves Alonso").await;
        add_note(&memory, CHAT, Some(BOB), "Loves Haas").await;
        add_note(&memory, CHAT, None, "GP2 engine").await;
        add_note(&memory, OTHER_CHAT, Some(ALICE), "Elsewhere").await;

        let recalled = assert_ok!(memory.recall(CHAT, Some(UserId(ALICE))).await);
        assert_eq!(
            recalled,
            Memories {
                chat: vec!["GP2 engine".to_owned()],
                member: vec!["Loves Alonso".to_owned()],
            }
        );
        let nobody = assert_ok!(memory.recall(CHAT, None).await);
        assert_eq!(nobody.member, Vec::<String>::new());

        assert_eq!(
            assert_ok!(memory.forget(CHAT, UserId(ALICE), Utc::now()).await),
            1
        );
        assert_eq!(texts(&memory, CHAT).await, ["GP2 engine", "Loves Haas"]);
        assert_eq!(texts(&memory, OTHER_CHAT).await, ["Elsewhere"]);
    }

    #[rstest]
    #[case::inflected("Strīdas ar Kristoferu", "Kristofers Solo", true)]
    #[case::surname("Hates Solos", "Kristofers Solo", true)]
    #[case::case("ĒRIKS is always late", "Ēriks", true)]
    #[case::short_name_as_a_word("Copies Al's picks", "Al", true)]
    #[case::short_name_inside_a_word("Loves Alonso", "Al", false)]
    fn names_are_found_in_notes(#[case] note: &str, #[case] name: &str, #[case] found: bool) {
        assert_eq!(mentions_name(note, name), found);
    }
}
