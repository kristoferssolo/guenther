use crate::{
    chat_messages::ChatMessageKind,
    db,
    wrapped::{
        Result,
        season::Season,
        stats::{LinkRow, MessageRow, Tally},
    },
};
use futures::TryStreamExt;
use sqlx::SqlitePool;
use teloxide::types::ChatId;

// Both queries leave out what `ChatMessages::record` would not store now:
// messages of users who are opted out, or that predate their opt-in. Link
// posts are not deleted on opt-out, so this matters most for them. They also
// leave out bots and messages sent on behalf of a chat (negative ids).

/// Reads a chat's season from the database.
#[derive(Debug, Clone)]
pub struct WrappedStore {
    pool: SqlitePool,
}

impl WrappedStore {
    pub const fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    /// Feed `chat_id`'s messages in `season` into `tally`.
    ///
    /// # Errors
    ///
    /// Returns an error when the query fails.
    pub async fn add_messages(
        &self,
        chat_id: ChatId,
        season: &Season,
        tally: &mut Tally<'_>,
    ) -> Result<()> {
        let start = db::timestamp(season.start);
        let end = db::timestamp(season.end);
        let mut rows = sqlx::query!(
            r#"
            SELECT
                m.sender_id,
                m.sender_name,
                m.created_at,
                m.kind,
                m.text,
                m.reply_to_sender_id,
                m.duration_secs,
                m.file_unique_id,
                m.file_id,
                m.sticker_emoji,
                m.sticker_set_name
            FROM
                chat_messages AS m
            WHERE
                m.chat_id = ?1
                AND m.created_at >= ?2
                AND m.created_at < ?3
                AND m.sender_is_bot = 0
                AND m.sender_id > 0
                AND NOT EXISTS (
                    SELECT
                        1
                    FROM
                        chat_message_optouts AS o
                    WHERE
                        o.chat_id = m.chat_id
                        AND o.user_id = m.sender_id
                        AND (
                            o.recorded_since IS NULL
                            OR m.created_at < o.recorded_since
                            OR (
                                m.created_at = o.recorded_since
                                AND m.message_id < o.recorded_from_message_id
                            )
                        )
                )
            "#,
            chat_id.0,
            start,
            end,
        )
        .fetch(&self.pool);
        while let Some(row) = rows.try_next().await? {
            let Some(created_at) = db::parse_timestamp(&row.created_at) else {
                continue;
            };
            tally.add_message(MessageRow {
                sender_id: row.sender_id,
                sender_name: row.sender_name,
                created_at,
                kind: row.kind.parse().unwrap_or(ChatMessageKind::Other),
                text: row.text,
                reply_to_sender_id: row.reply_to_sender_id,
                duration_secs: row
                    .duration_secs
                    .and_then(|seconds| u32::try_from(seconds).ok()),
                file_unique_id: row.file_unique_id,
                file_id: row.file_id,
                sticker_emoji: row.sticker_emoji,
                sticker_set_name: row.sticker_set_name,
            });
        }
        Ok(())
    }

    /// `chat_id`'s delivered links up to the end of `season`, including the
    /// ones before it, which mark later shares as reposts.
    ///
    /// # Errors
    ///
    /// Returns an error when the query fails.
    pub async fn links(&self, chat_id: ChatId, season: &Season) -> Result<Vec<LinkRow>> {
        let end = db::timestamp(season.end);
        let rows = sqlx::query!(
            r#"
            SELECT
                p.sender_id,
                p.platform,
                p.cache_key,
                p.url,
                p.created_at
            FROM
                media_posts AS p
            WHERE
                p.chat_id = ?1
                AND p.created_at < ?2
                AND p.sender_id > 0
                AND NOT EXISTS (
                    SELECT
                        1
                    FROM
                        chat_message_optouts AS o
                    WHERE
                        o.chat_id = p.chat_id
                        AND o.user_id = p.sender_id
                        AND (
                            o.recorded_since IS NULL
                            OR p.created_at < o.recorded_since
                            OR (
                                p.created_at = o.recorded_since
                                AND p.message_id < o.recorded_from_message_id
                            )
                        )
                )
            ORDER BY
                p.id
            "#,
            chat_id.0,
            end,
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .filter_map(|row| {
                Some(LinkRow {
                    sender_id: row.sender_id,
                    platform: row.platform,
                    cache_key: row.cache_key,
                    url: row.url,
                    created_at: db::parse_timestamp(&row.created_at)?,
                })
            })
            .collect())
    }

    /// The chat with the most recorded messages in `season`.
    ///
    /// # Errors
    ///
    /// Returns an error when the query fails.
    pub async fn busiest_chat(&self, season: &Season) -> Result<Option<ChatId>> {
        let start = db::timestamp(season.start);
        let end = db::timestamp(season.end);
        let chat_id = sqlx::query_scalar!(
            r#"
            SELECT
                chat_id
            FROM
                chat_messages
            WHERE
                created_at >= ?1
                AND created_at < ?2
            GROUP BY
                chat_id
            ORDER BY
                COUNT(*) DESC,
                chat_id
            LIMIT
                1
            "#,
            start,
            end,
        )
        .fetch_optional(&self.pool)
        .await?;
        Ok(chat_id.map(ChatId))
    }
}

#[cfg(test)]
mod tests {
    use crate::wrapped::{Seat, Wrapped};
    use chrono::{DateTime, Utc};
    use claims::{assert_ok, assert_some};
    use jiff::tz::TimeZone;
    use sqlx::SqlitePool;
    use teloxide::types::ChatId;

    const CHAT: ChatId = ChatId(-100);
    const OTHER_CHAT: ChatId = ChatId(-200);
    const ALICE: i64 = 1;
    /// Opted out.
    const DAVE: i64 = 4;
    const BOT: i64 = 5;
    /// Opted back in with message 50 at 2026-02-10 12:00:00.
    const EVE: i64 = 6;

    fn utc(rfc3339: &str) -> DateTime<Utc> {
        assert_ok!(DateTime::parse_from_rfc3339(rfc3339)).with_timezone(&Utc)
    }

    async fn insert_message(
        pool: &SqlitePool,
        chat_id: ChatId,
        message_id: i64,
        sender_id: i64,
        is_bot: bool,
        created_at: &str,
    ) {
        assert_ok!(
            sqlx::query(
                "INSERT INTO chat_messages (chat_id, message_id, sender_id, sender_name, \
                 sender_is_bot, created_at, kind, text, char_len, is_forward, source) \
                 VALUES (?, ?, ?, 'Name', ?, ?, 'text', 'hi', 2, 0, 'import')",
            )
            .bind(chat_id.0)
            .bind(message_id)
            .bind(sender_id)
            .bind(is_bot)
            .bind(created_at)
            .execute(pool)
            .await
        );
    }

    async fn insert_link(pool: &SqlitePool, message_id: i64, sender_id: i64, created_at: &str) {
        assert_ok!(
            sqlx::query(
                "INSERT INTO media_posts (chat_id, message_id, sender_id, sender_name, platform, \
                 cache_key, url, cache_hit, created_at) \
                 VALUES (?, ?, ?, 'Name', 'instagram', ?, 'https://example.com', 0, ?)",
            )
            .bind(CHAT.0)
            .bind(message_id)
            .bind(sender_id)
            .bind(format!("key-{message_id}"))
            .bind(created_at)
            .execute(pool)
            .await
        );
    }

    async fn opt_out(pool: &SqlitePool, user_id: i64, since: Option<&str>) {
        assert_ok!(
            sqlx::query(
                "INSERT INTO chat_message_optouts \
                 (chat_id, user_id, recorded_since, recorded_from_message_id, command_message_id) \
                 VALUES (?, ?, ?, ?, 50)",
            )
            .bind(CHAT.0)
            .bind(user_id)
            .bind(since)
            .bind(since.map(|_| 50))
            .execute(pool)
            .await
        );
    }

    #[tokio::test]
    async fn reports_leave_out_bots_chat_senders_and_opted_out_users() {
        let pool = assert_ok!(crate::db::connect("sqlite::memory:").await);
        insert_message(&pool, CHAT, 1, ALICE, false, "2026-02-01 10:00:00").await;
        insert_message(&pool, CHAT, 2, BOT, true, "2026-02-01 10:00:01").await;
        insert_message(&pool, CHAT, 3, CHAT.0, false, "2026-02-01 10:00:02").await;
        // Stored before the opt-out command, which deletes rows like these.
        insert_message(&pool, CHAT, 4, DAVE, false, "2026-02-01 10:00:03").await;
        insert_message(&pool, CHAT, 5, EVE, false, "2026-02-05 10:00:00").await;
        insert_message(&pool, CHAT, 49, EVE, false, "2026-02-10 12:00:00").await;
        insert_message(&pool, CHAT, 51, EVE, false, "2026-02-10 12:00:00").await;
        insert_message(&pool, CHAT, 60, ALICE, false, "2027-01-01 00:00:00").await;
        insert_message(&pool, OTHER_CHAT, 1, ALICE, false, "2026-02-01 10:00:00").await;
        opt_out(&pool, DAVE, None).await;
        opt_out(&pool, EVE, Some("2026-02-10 12:00:00")).await;
        // Link posts are kept on opt-out, so the report must skip them.
        insert_link(&pool, 1, ALICE, "2026-02-01 10:00:00").await;
        insert_link(&pool, 4, DAVE, "2026-02-01 10:00:03").await;
        insert_link(&pool, 5, EVE, "2026-02-05 10:00:00").await;
        insert_link(&pool, 51, EVE, "2026-02-10 12:00:00").await;

        let wrapped = assert_ok!(Wrapped::new(pool, TimeZone::UTC));
        let season = assert_ok!(wrapped.season(2026, &[], utc("2027-02-01T00:00:00Z")));
        let chat_id = assert_some!(assert_ok!(wrapped.busiest_chat(&season).await));
        assert_eq!(chat_id, CHAT);
        let report = assert_ok!(wrapped.report(chat_id, &season, &[]).await);

        let people: Vec<(i64, u32)> = report
            .people
            .iter()
            .map(|person| (person.user_id, person.messages))
            .collect();
        assert_eq!(people, [(ALICE, 1), (EVE, 1)]);
        assert_eq!(report.group.messages, 2);
        assert_eq!(report.group.links.links, 2);
        assert_eq!(report.time_zone, "UTC");
        assert!(
            report
                .people
                .iter()
                .all(|person| person.seat == Seat::Reserve)
        );
    }
}
