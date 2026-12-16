use crate::{
    Result,
    links::LinkFinder,
    season::Season,
    stats::{LinkRow, MessageRow, Tally},
};
use futures::TryStreamExt;
use guenther_chat_messages::ChatMessageKind;
use guenther_core::db;
use sqlx::SqlitePool;
use teloxide::types::ChatId;

// The message queries leave out what `ChatMessages::record` would not store
// now: messages of users who are opted out, or that predate their opt-in.
// They also leave out bots and messages sent on behalf of a chat (negative
// ids).

/// Reads a chat's season from the database.
#[derive(Debug, Clone)]
pub struct WrappedStore {
    pool: SqlitePool,
}

impl WrappedStore {
    pub const fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    /// Feed `chat_id`'s messages and in-season links in `season` into `tally`.
    ///
    /// # Errors
    ///
    /// Returns an error when the query fails.
    pub async fn add_messages(
        &self,
        chat_id: ChatId,
        season: &Season,
        links: &LinkFinder,
        tally: &mut Tally<'_>,
    ) -> Result<()> {
        let start = db::timestamp(season.start);
        let end = db::timestamp(season.end);
        let mut rows = sqlx::query!(
            r#"
            SELECT
                m.message_id,
                m.sender_id,
                m.sender_name,
                m.created_at,
                m.kind,
                m.text,
                m.reply_to_sender_id,
                m.duration_secs,
                m.file_unique_id,
                m.file_id,
                m.file_hash,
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
            if let Some(text) = row.text.as_deref()
                && text.contains("://")
            {
                tally.add_links(links.find(text).into_iter().map(|link| LinkRow {
                    sender_id: row.sender_id,
                    message_id: row.message_id,
                    platform: link.platform,
                    key: link.key,
                    url: link.url,
                    created_at,
                }));
            }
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
                file_hash: row.file_hash,
                sticker_emoji: row.sticker_emoji,
                sticker_set_name: row.sticker_set_name,
            });
        }
        Ok(())
    }

    /// Feed canonical link keys posted before `season` into `tally` so later
    /// posts of the same links count as reposts.
    ///
    /// # Errors
    ///
    /// Returns an error when the query fails.
    pub async fn add_prior_links(
        &self,
        chat_id: ChatId,
        season: &Season,
        links: &LinkFinder,
        tally: &mut Tally<'_>,
    ) -> Result<()> {
        let start = db::timestamp(season.start);
        let mut rows = sqlx::query!(
            r#"
            SELECT
                m.text AS "text!"
            FROM
                chat_messages AS m
            WHERE
                m.chat_id = ?1
                AND m.created_at < ?2
                AND m.text LIKE '%http%'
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
        )
        .fetch(&self.pool);
        while let Some(row) = rows.try_next().await? {
            tally.add_prior_link_keys(links.find(&row.text).into_iter().map(|link| link.key));
        }
        Ok(())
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
    use crate::{Seat, Wrapped, test_support::utc};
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

    async fn insert_text(
        pool: &SqlitePool,
        chat_id: ChatId,
        message_id: i64,
        sender_id: i64,
        is_bot: bool,
        created_at: &str,
        text: &str,
    ) {
        assert_ok!(
            sqlx::query(
                "INSERT INTO chat_messages (chat_id, message_id, sender_id, sender_name, \
                 sender_is_bot, created_at, kind, text, char_len, is_forward, source) \
                 VALUES (?, ?, ?, 'Name', ?, ?, 'text', ?, 2, 0, 'import')",
            )
            .bind(chat_id.0)
            .bind(message_id)
            .bind(sender_id)
            .bind(is_bot)
            .bind(created_at)
            .bind(text)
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
        let pool = assert_ok!(guenther_core::db::connect("sqlite::memory:").await);
        // Stored before the opt-out command, which deletes rows like Dave's and Eve's earlier ones.
        for (chat, id, sender, is_bot, at, text) in [
            (CHAT, 1, ALICE, false, "2026-02-01 10:00:00", "hi"),
            (CHAT, 2, BOT, true, "2026-02-01 10:00:01", "hi"),
            (CHAT, 3, CHAT.0, false, "2026-02-01 10:00:02", "hi"),
            (CHAT, 4, DAVE, false, "2026-02-01 10:00:03", "hi"),
            (CHAT, 5, EVE, false, "2026-02-05 10:00:00", "hi"),
            (CHAT, 49, EVE, false, "2026-02-10 12:00:00", "hi"),
            (CHAT, 51, EVE, false, "2026-02-10 12:00:00", "hi"),
            (CHAT, 60, ALICE, false, "2027-01-01 00:00:00", "hi"),
            (OTHER_CHAT, 1, ALICE, false, "2026-02-01 10:00:00", "hi"),
            // Last season's post makes this season's post of the video a repost.
            (
                CHAT,
                70,
                ALICE,
                false,
                "2025-12-01 10:00:00",
                "https://youtu.be/a",
            ),
            (
                CHAT,
                71,
                ALICE,
                false,
                "2026-02-02 10:00:00",
                "https://www.youtube.com/watch?v=a and https://formula1.com/x",
            ),
            (
                CHAT,
                72,
                BOT,
                true,
                "2026-02-02 10:00:01",
                "https://bot.example",
            ),
            (
                CHAT,
                73,
                DAVE,
                false,
                "2026-02-02 10:00:02",
                "https://dave.example",
            ),
            (
                CHAT,
                74,
                EVE,
                false,
                "2026-02-02 10:00:03",
                "https://eve.example",
            ),
            (
                CHAT,
                75,
                EVE,
                false,
                "2026-02-11 10:00:00",
                "https://eve.example/a",
            ),
        ] {
            insert_text(&pool, chat, id, sender, is_bot, at, text).await;
        }
        opt_out(&pool, DAVE, None).await;
        opt_out(&pool, EVE, Some("2026-02-10 12:00:00")).await;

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
        assert_eq!(people, [(ALICE, 2), (EVE, 2)]);
        assert_eq!(report.group.messages, 4);
        let links = &report.group.links;
        assert_eq!((links.links, links.reposts), (2, 1));
        let platforms: Vec<&str> = links
            .platforms
            .iter()
            .map(|platform| platform.platform.as_str())
            .collect();
        assert_eq!(platforms, ["eve.example", "formula1.com"]);
        assert_eq!(report.time_zone, "UTC");
        assert!(
            report
                .people
                .iter()
                .all(|person| person.seat == Seat::Reserve)
        );
    }
}
