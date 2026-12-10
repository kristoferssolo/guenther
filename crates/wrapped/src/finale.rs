//! The group post that opens Wrapped after the season finale.

use crate::{Season, Wrapped, WrappedError};
use chrono::{DateTime, Utc};
use guenther_core::telemetry::ErrorChain;
use guenther_f1::{F1, F1Error};
use sqlx::SqlitePool;
use std::time::Duration;
use teloxide::{
    RequestError,
    prelude::*,
    types::{InlineKeyboardButton, InlineKeyboardMarkup},
};
use thiserror::Error;
use tokio::time::{self, MissedTickBehavior};
use tracing::{info, warn};
use url::Url;

/// How often to check whether the finale has ended.
const CHECK_INTERVAL: Duration = Duration::from_hours(1);

#[derive(Debug, Error)]
pub enum FinalePostError {
    #[error(transparent)]
    Wrapped(#[from] WrappedError),

    #[error(transparent)]
    Schedule(#[from] F1Error),

    #[error("Telegram request failed: {0}")]
    Telegram(#[from] RequestError),
}

/// Posts the **Open Wrapped** message to the season's busiest chat once its
/// last race weekend ends, once per chat and season.
#[derive(Debug, Clone)]
pub struct FinalePost {
    pool: SqlitePool,
    link: Url,
}

impl FinalePost {
    /// Post links to the Mini App `app_name` of the bot `bot_username`.
    ///
    /// # Errors
    ///
    /// Returns an error when the names do not form a valid URL.
    pub fn new(
        pool: SqlitePool,
        bot_username: &str,
        app_name: &str,
    ) -> Result<Self, url::ParseError> {
        Ok(Self {
            pool,
            link: mini_app_link(bot_username, app_name)?,
        })
    }

    /// Check for a finished season every hour in the background, starting
    /// now, and post its Wrapped.
    pub fn start(&self, bot: &Bot, f1: &F1, wrapped: &Wrapped) {
        tokio::spawn(self.clone().run(bot.clone(), f1.clone(), wrapped.clone()));
    }

    async fn run(self, bot: Bot, f1: F1, wrapped: Wrapped) {
        let mut interval = time::interval(CHECK_INTERVAL);
        interval.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            interval.tick().await;
            match self.post_if_due(&bot, &f1, &wrapped, Utc::now()).await {
                Ok(Some(chat_id)) => info!(
                    chat_id = chat_id.0,
                    "Posted Wrapped after the season finale"
                ),
                Ok(None) => {}
                Err(err) => {
                    warn!(error = %ErrorChain(&err), "Failed to post Wrapped after the season finale");
                }
            }
        }
    }

    /// Post the current season's Wrapped if its finale has ended and the
    /// busiest chat has not had it yet; the chat it went to, if any.
    ///
    /// # Errors
    ///
    /// Returns an error when the schedule, a query, or the Telegram request
    /// fails. A failed post is not recorded, so the next check retries it.
    pub async fn post_if_due(
        &self,
        bot: &Bot,
        f1: &F1,
        wrapped: &Wrapped,
        now: DateTime<Utc>,
    ) -> Result<Option<ChatId>, FinalePostError> {
        let year = wrapped.current_year(now)?;
        let races = f1.season_races(year).await?;
        let season = wrapped.season(year, &races, now)?;
        self.post_season(bot, wrapped, &season).await
    }

    /// Send the post for the `year` season to `chat_id` without recording it.
    ///
    /// # Errors
    ///
    /// Returns an error when the Telegram request fails.
    pub async fn send(
        &self,
        bot: &Bot,
        chat_id: ChatId,
        year: u32,
    ) -> Result<Message, RequestError> {
        let button = InlineKeyboardButton::url("Open Wrapped", self.link.clone());
        bot.send_message(
            chat_id,
            format!(
                "The {year} season is over, and somebody had to do the foking debrief. Tap the button and face your Wrapped."
            ),
        )
        .reply_markup(InlineKeyboardMarkup::new([[button]]))
        .await
    }

    async fn post_season(
        &self,
        bot: &Bot,
        wrapped: &Wrapped,
        season: &Season,
    ) -> Result<Option<ChatId>, FinalePostError> {
        let Some(chat_id) = self.due_chat(wrapped, season).await? else {
            return Ok(None);
        };
        // Recording after sending means a crash or failed write between the
        // two posts again on the next check instead of never. Telegram cannot
        // rule out a duplicate either way: a timed-out send may have arrived.
        self.send(bot, chat_id, season.year).await?;
        self.record(chat_id, season.year).await?;
        Ok(Some(chat_id))
    }

    /// The chat that should get `season`'s Wrapped now: the busiest chat,
    /// once the finale has ended, unless it already has the post.
    async fn due_chat(
        &self,
        wrapped: &Wrapped,
        season: &Season,
    ) -> Result<Option<ChatId>, WrappedError> {
        if !finale_ended(season) {
            return Ok(None);
        }
        let Some(chat_id) = wrapped.busiest_chat(season).await? else {
            return Ok(None);
        };
        let posted = sqlx::query_scalar!(
            r#"
            SELECT
                EXISTS (
                    SELECT
                        1
                    FROM
                        wrapped_posts
                    WHERE
                        chat_id = ?1
                        AND season = ?2
                ) AS "posted!: bool"
            "#,
            chat_id.0,
            season.year,
        )
        .fetch_one(&self.pool)
        .await?;
        Ok((!posted).then_some(chat_id))
    }

    async fn record(&self, chat_id: ChatId, year: u32) -> Result<(), WrappedError> {
        sqlx::query!(
            r#"
            INSERT INTO
                wrapped_posts (chat_id, season)
            VALUES
                (?1, ?2) ON CONFLICT DO NOTHING
            "#,
            chat_id.0,
            year,
        )
        .execute(&self.pool)
        .await?;
        Ok(())
    }
}

/// The Mini App direct link, which opens from a URL button in groups, where
/// `web_app` buttons do not work.
fn mini_app_link(bot_username: &str, app_name: &str) -> Result<Url, url::ParseError> {
    Url::parse(&format!("https://t.me/{bot_username}/{app_name}"))
}

/// Whether the last race weekend of `season` has ended.
fn finale_ended(season: &Season) -> bool {
    season
        .weekends
        .last()
        .is_some_and(|finale| season.is_complete(finale))
}

#[cfg(test)]
mod tests {
    use super::*;
    use claims::{assert_err, assert_ok, assert_some};
    use guenther_core::db;
    use guenther_f1::ScheduledRace;
    use jiff::tz::TimeZone;
    use std::net::SocketAddr;
    use tokio::{
        io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
        net::TcpListener,
        task::JoinHandle,
    };

    const CHAT: ChatId = ChatId(-100);

    fn utc(rfc3339: &str) -> DateTime<Utc> {
        assert_ok!(DateTime::parse_from_rfc3339(rfc3339)).with_timezone(&Utc)
    }

    /// The 2026 season as of `now`; its finale weekend ends at
    /// 2026-12-07T00:00:00Z.
    fn season_at(wrapped: &Wrapped, now: &str) -> Season {
        let races =
            [(1, "2026-03-08T04:00:00Z"), (2, "2026-12-06T13:00:00Z")].map(|(round, start)| {
                ScheduledRace {
                    season: 2026,
                    round,
                    name: format!("Round {round}"),
                    start: utc(start),
                }
            });
        assert_ok!(wrapped.season(2026, &races, utc(now)))
    }

    async fn setup() -> (SqlitePool, Wrapped) {
        let pool = assert_ok!(db::connect("sqlite::memory:").await);
        assert_ok!(
            sqlx::query!(
                r#"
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
                        is_forward,
                        source
                    )
                VALUES
                    (
                        ?1,
                        1,
                        1,
                        'Name',
                        0,
                        '2026-06-01 12:00:00',
                        'text',
                        'hi',
                        2,
                        0,
                        'import'
                    )
                "#,
                CHAT.0,
            )
            .execute(&pool)
            .await
        );
        let wrapped = assert_ok!(Wrapped::new(pool.clone(), TimeZone::UTC));
        (pool, wrapped)
    }

    fn post(pool: &SqlitePool) -> FinalePost {
        assert_ok!(FinalePost::new(pool.clone(), "guenther_bot", "wrapped"))
    }

    fn bot_at(addr: SocketAddr) -> Bot {
        Bot::new("1:token").set_api_url(assert_ok!(Url::parse(&format!("http://{addr}"))))
    }

    /// A bot whose Bot API accepts one `sendMessage`, and the text it sent
    async fn working_bot() -> (Bot, JoinHandle<String>) {
        let listener = assert_ok!(TcpListener::bind("127.0.0.1:0").await);
        let addr = assert_ok!(listener.local_addr());
        let sent = tokio::spawn(async move {
            let (socket, _) = assert_ok!(listener.accept().await);
            let mut reader = BufReader::new(socket);
            let mut content_length = 0;
            loop {
                let mut line = String::new();
                let read = assert_ok!(reader.read_line(&mut line).await);
                if read == 0 || line == "\r\n" {
                    break;
                }
                if let Some((name, value)) = line.split_once(':')
                    && name.eq_ignore_ascii_case("content-length")
                {
                    content_length = assert_ok!(value.trim().parse());
                }
            }
            let mut request = vec![0u8; content_length];
            assert_ok!(reader.read_exact(&mut request).await);
            let body = r#"{"ok":true,"result":{"message_id":1,"date":0,"chat":{"id":-100,"type":"supergroup","title":"Group"},"text":"Wrapped"}}"#;
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len(),
            );
            assert_ok!(reader.get_mut().write_all(response.as_bytes()).await);
            let request: serde_json::Value = assert_ok!(serde_json::from_slice(&request));
            assert_some!(request.get("text").and_then(serde_json::Value::as_str)).to_owned()
        });
        (bot_at(addr), sent)
    }

    /// A bot whose Bot API refuses connections.
    async fn unreachable_bot() -> Bot {
        let listener = assert_ok!(TcpListener::bind("127.0.0.1:0").await);
        bot_at(assert_ok!(listener.local_addr()))
    }

    #[test]
    fn links_to_the_configured_mini_app() {
        let link = assert_ok!(mini_app_link("guenther_bot", "wrapped"));
        assert_eq!(link.as_str(), "https://t.me/guenther_bot/wrapped");
    }

    #[tokio::test]
    async fn nothing_is_due_before_the_finale_ends() {
        let (pool, wrapped) = setup().await;
        let season = season_at(&wrapped, "2026-12-06T23:59:59Z");

        assert_eq!(
            assert_ok!(post(&pool).due_chat(&wrapped, &season).await),
            None
        );
    }

    #[tokio::test]
    async fn the_busiest_chat_gets_one_post_per_season_across_restarts() {
        let (pool, wrapped) = setup().await;
        let season = season_at(&wrapped, "2026-12-07T00:00:00Z");

        let (bot, sent) = working_bot().await;
        let posted = post(&pool).post_season(&bot, &wrapped, &season).await;
        assert_eq!(assert_ok!(posted), Some(CHAT));
        assert_eq!(
            assert_ok!(sent.await),
            "The 2026 season is over, and somebody had to do the foking debrief. Tap the button and face your Wrapped."
        );

        // A restarted bot only has the database to go by; an unreachable Bot
        // API shows it does not try to send.
        let later = season_at(&wrapped, "2026-12-20T00:00:00Z");
        let reposted = post(&pool)
            .post_season(&unreachable_bot().await, &wrapped, &later)
            .await;
        assert_eq!(assert_ok!(reposted), None);
    }

    #[tokio::test]
    async fn a_failed_post_is_retried() {
        let (pool, wrapped) = setup().await;
        let season = season_at(&wrapped, "2026-12-08T00:00:00Z");
        let post = post(&pool);

        assert_err!(
            post.post_season(&unreachable_bot().await, &wrapped, &season)
                .await
        );

        let (bot, _) = working_bot().await;
        let retried = post.post_season(&bot, &wrapped, &season).await;
        assert_eq!(assert_ok!(retried), Some(CHAT));
    }
}
