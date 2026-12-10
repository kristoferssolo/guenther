use crate::Result;
use chrono::{DateTime, Utc};
use guenther_core::db;
use sqlx::SqlitePool;

/// Whose verdict: one person in one chat's season.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct VerdictKey {
    pub chat_id: i64,
    pub season: u32,
    pub user_id: i64,
}

/// Guenther's stored verdicts on people's Wrapped, so each is written once.
#[derive(Debug, Clone)]
pub struct VerdictStore {
    pool: SqlitePool,
}

impl VerdictStore {
    pub const fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    /// The stored verdict for `key`, if any.
    ///
    /// # Errors
    ///
    /// Returns an error when the query fails.
    pub async fn get(&self, key: VerdictKey) -> Result<Option<String>> {
        let season = i64::from(key.season);
        let verdict = sqlx::query_scalar!(
            r#"
            SELECT
                verdict
            FROM
                wrapped_verdicts
            WHERE
                chat_id = ?
                AND season = ?
                AND user_id = ?
            "#,
            key.chat_id,
            season,
            key.user_id,
        )
        .fetch_optional(&self.pool)
        .await?;
        Ok(verdict)
    }

    /// Store `verdict`, written from the stats as of `as_of`, for `key`, and
    /// return the stored verdict. A verdict already stored wins, so
    /// concurrent writers agree on the first. Nothing is stored, and `None`
    /// returned, when the user has opted out of the chat since `as_of`, so a
    /// verdict finished after an opt-out does not bring their stats back.
    /// Timestamps have whole seconds, so an opt-in in the second of `as_of`
    /// also counts.
    ///
    /// # Errors
    ///
    /// Returns an error when the query fails.
    pub async fn insert(
        &self,
        key: VerdictKey,
        verdict: &str,
        as_of: DateTime<Utc>,
        now: DateTime<Utc>,
    ) -> Result<Option<String>> {
        let season = i64::from(key.season);
        let as_of = db::timestamp(as_of);
        let created_at = db::timestamp(now);
        let stored = sqlx::query_scalar!(
            r#"
            INSERT INTO
                wrapped_verdicts (chat_id, season, user_id, verdict, created_at)
            SELECT
                ?1,
                ?2,
                ?3,
                ?4,
                ?5
            WHERE
                NOT EXISTS (
                    SELECT
                        1
                    FROM
                        chat_message_optouts AS o
                    WHERE
                        o.chat_id = ?1
                        AND o.user_id = ?3
                        AND (
                            o.recorded_since IS NULL
                            OR o.recorded_since >= ?6
                        )
                ) ON CONFLICT (chat_id, season, user_id) DO
            UPDATE
            SET
                verdict = wrapped_verdicts.verdict
            RETURNING
                verdict
            "#,
            key.chat_id,
            season,
            key.user_id,
            verdict,
            created_at,
            as_of,
        )
        .fetch_optional(&self.pool)
        .await?;
        Ok(stored)
    }

    /// Delete the verdicts on `chat_id`'s `season`, so each is written again
    /// from the current stats on its next request; how many were deleted.
    ///
    /// # Errors
    ///
    /// Returns an error when the query fails.
    pub async fn delete_season(&self, chat_id: i64, season: u32) -> Result<u64> {
        let season = i64::from(season);
        let deleted = sqlx::query!(
            r#"
            DELETE FROM
                wrapped_verdicts
            WHERE
                chat_id = ?
                AND season = ?
            "#,
            chat_id,
            season,
        )
        .execute(&self.pool)
        .await?
        .rows_affected();
        Ok(deleted)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use claims::{assert_none, assert_ok, assert_some, assert_some_eq};
    use guenther_chat_messages::ChatMessages;
    use teloxide::types::{ChatId, MessageId, UserId};

    const KEY: VerdictKey = VerdictKey {
        chat_id: -100,
        season: 2026,
        user_id: 7,
    };

    async fn pool() -> SqlitePool {
        assert_ok!(db::connect("sqlite::memory:").await)
    }

    #[tokio::test]
    async fn the_first_stored_verdict_wins() {
        let store = VerdictStore::new(pool().await);
        assert_none!(assert_ok!(store.get(KEY).await));

        let first = assert_ok!(store.insert(KEY, "Box. Now.", Utc::now(), Utc::now()).await);
        let second = assert_ok!(store.insert(KEY, "Fok off.", Utc::now(), Utc::now()).await);

        assert_some_eq!(first, "Box. Now.");
        assert_some_eq!(second, "Box. Now.");
        assert_some_eq!(assert_ok!(store.get(KEY).await), "Box. Now.");
    }

    #[tokio::test]
    async fn deleting_a_season_keeps_other_chats_and_seasons() {
        let store = VerdictStore::new(pool().await);
        let other_chat = VerdictKey {
            chat_id: -200,
            ..KEY
        };
        let other_season = VerdictKey {
            season: 2025,
            ..KEY
        };
        for key in [KEY, other_chat, other_season] {
            assert_ok!(store.insert(key, "Box. Now.", Utc::now(), Utc::now()).await);
        }

        assert_eq!(
            assert_ok!(store.delete_season(KEY.chat_id, KEY.season).await),
            1
        );

        assert_none!(assert_ok!(store.get(KEY).await));
        assert_some!(assert_ok!(store.get(other_chat).await));
        assert_some!(assert_ok!(store.get(other_season).await));
        let rewritten = store.insert(KEY, "Fok off.", Utc::now(), Utc::now()).await;
        assert_some_eq!(assert_ok!(rewritten), "Fok off.");
    }

    #[tokio::test]
    async fn opting_out_deletes_the_verdict() {
        let pool = pool().await;
        let store = VerdictStore::new(pool.clone());
        let other_season = VerdictKey {
            season: 2025,
            ..KEY
        };
        assert_ok!(store.insert(KEY, "Box. Now.", Utc::now(), Utc::now()).await);
        assert_ok!(
            store
                .insert(other_season, "Fok off.", Utc::now(), Utc::now())
                .await
        );

        assert_ok!(
            ChatMessages::new(pool)
                .opt_out(ChatId(KEY.chat_id), UserId(7), MessageId(1))
                .await
        );

        assert_none!(assert_ok!(store.get(KEY).await));
        assert_none!(assert_ok!(store.get(other_season).await));
    }

    #[tokio::test]
    async fn a_verdict_from_before_an_opt_out_is_not_stored() {
        let pool = pool().await;
        let store = VerdictStore::new(pool.clone());
        let messages = ChatMessages::new(pool);
        let as_of = assert_some!(DateTime::from_timestamp(1_000, 0));
        let opted_in = assert_some!(DateTime::from_timestamp(2_000, 0));
        let later = assert_some!(DateTime::from_timestamp(3_000, 0));
        let user = UserId(7);
        let chat = ChatId(KEY.chat_id);

        assert_ok!(messages.opt_out(chat, user, MessageId(1)).await);
        assert_none!(assert_ok!(
            store.insert(KEY, "Box. Now.", as_of, later).await
        ));

        assert_ok!(messages.opt_in(chat, user, opted_in, MessageId(2)).await);
        assert_none!(assert_ok!(
            store.insert(KEY, "Box. Now.", as_of, later).await
        ));
        assert_none!(assert_ok!(store.get(KEY).await));

        assert_some_eq!(
            assert_ok!(store.insert(KEY, "Box. Now.", later, later).await),
            "Box. Now."
        );
    }

    #[tokio::test]
    async fn an_opt_in_in_the_second_of_the_stats_still_counts() {
        let pool = pool().await;
        let store = VerdictStore::new(pool.clone());
        let messages = ChatMessages::new(pool);
        let as_of = assert_some!(DateTime::from_timestamp(1_000, 0));
        let user = UserId(7);
        let chat = ChatId(KEY.chat_id);

        assert_ok!(messages.opt_out(chat, user, MessageId(1)).await);
        assert_ok!(messages.opt_in(chat, user, as_of, MessageId(2)).await);

        assert_none!(assert_ok!(
            store.insert(KEY, "Box. Now.", as_of, as_of).await
        ));
    }
}
