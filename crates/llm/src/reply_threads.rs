//! Memory of in-character reply threads.
//!
//! Telegram only attaches the immediate parent to a reply, so every exchange
//! is stored with a link to its parent. A reply to any of Guenther's answers
//! then recovers the conversation that led to it.

use crate::{Speaker, ThreadMessage};
use chrono::{DateTime, TimeDelta, Utc};
use guenther_core::{
    db,
    utils::{MediaKind, UserIdOutOfRange, user_id_to_i64},
};
use guenther_media::cache::CachedMedia;
use sqlx::{SqliteConnection, SqlitePool};
use teloxide::types::{ChatId, MessageId, UserId};
use thiserror::Error;

/// Most messages of a thread sent to the model, counting back from the one
/// being replied to.
const MAX_THREAD_MESSAGES: i64 = 12;
/// How long stored messages are kept.
const RETENTION: TimeDelta = TimeDelta::days(14);

#[derive(Debug, Error)]
pub enum ReplyThreadsError {
    #[error("Database error: {0}")]
    Database(#[from] sqlx::Error),

    #[error("Database contains invalid media kind `{0}`")]
    InvalidMediaKind(String),

    #[error(transparent)]
    UserIdOutOfRange(#[from] UserIdOutOfRange),
}

pub type Result<T> = std::result::Result<T, ReplyThreadsError>;

/// One of Guenther's messages that a chat member replied to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotMessage {
    pub message_id: MessageId,
    /// Text or caption; `None` for media sent without one.
    pub text: Option<String>,
    /// Photo or video of the message, fetched back by `file_id`.
    pub media: Option<CachedMedia>,
}

/// The conversation that led to one of Guenther's messages.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Thread {
    /// Oldest first, ending with Guenther's message.
    pub messages: Vec<ThreadMessage>,
    /// Media Guenther posted when the thread started.
    pub media: Option<CachedMedia>,
    /// The ids of `messages`
    pub message_ids: Vec<MessageId>,
}

impl Thread {
    /// A thread made of `parent` alone, for messages sent before the bot
    /// remembered threads or outside of one, such as media captions.
    pub fn opening(parent: &BotMessage) -> Self {
        Self {
            messages: vec![ThreadMessage {
                speaker: Speaker::Guenther,
                text: parent.text.clone(),
            }],
            media: parent.media.clone(),
            message_ids: vec![parent.message_id],
        }
    }
}

/// The message an [`Exchange`] continues.
#[derive(Debug, Clone, Copy)]
pub struct Parent<'a> {
    pub message_id: MessageId,
    /// Sender of a chat member's message; `None` for Guenther's.
    pub member_name: Option<&'a str>,
    /// User id of that sender; `None` for Guenther's messages and channels
    pub member_id: Option<UserId>,
    pub text: Option<&'a str>,
    pub media: Option<&'a CachedMedia>,
}

impl<'a> From<&'a BotMessage> for Parent<'a> {
    fn from(message: &'a BotMessage) -> Self {
        Self {
            message_id: message.message_id,
            member_name: None,
            member_id: None,
            text: message.text.as_deref(),
            media: message.media.as_ref(),
        }
    }
}

/// A chat member's message to Guenther and his answer.
#[derive(Debug, Clone, Copy)]
pub struct Exchange<'a> {
    pub chat_id: ChatId,
    /// Guenther's message that was replied to, or the message analysed with
    /// `/analysis`; `None` for a mention.
    pub parent: Option<Parent<'a>>,
    pub member_message_id: MessageId,
    pub member_id: UserId,
    pub member_name: &'a str,
    pub member_text: &'a str,
    pub answer_message_id: MessageId,
    pub answer_text: &'a str,
    /// Guenther's message that followed the answer, such as a sticker, with
    /// its text.
    pub follow_up: Option<(MessageId, &'a str)>,
    /// Media of the thread, carried over to the answer.
    pub media: Option<&'a CachedMedia>,
    pub at: DateTime<Utc>,
}

/// Persistent store of reply threads, one row per message.
#[derive(Debug, Clone)]
pub struct ReplyThreads {
    pool: SqlitePool,
}

impl ReplyThreads {
    pub const fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    /// The thread that `parent` belongs to as of `now`, or
    /// [`Thread::opening`] when it is not stored. Messages older than
    /// `RETENTION` are left out even before they are pruned.
    ///
    /// `parent` keeps its current text, since Guenther's captions can be
    /// edited after a reply was stored.
    ///
    /// # Errors
    ///
    /// Returns an error when the query fails or a stored row has an invalid
    /// media kind.
    pub async fn thread(
        &self,
        chat_id: ChatId,
        parent: &BotMessage,
        now: DateTime<Utc>,
    ) -> Result<Thread> {
        let mut thread = self.load(chat_id, parent.message_id, now).await?;
        let Some(last) = thread.messages.last_mut() else {
            return Ok(Thread::opening(parent));
        };
        last.text.clone_from(&parent.text);
        Ok(thread)
    }

    /// The stored messages ending with `message_id`, oldest first, at most
    /// `MAX_THREAD_MESSAGES` and none older than `RETENTION` before `now`.
    /// The thread's media is the one stored with `message_id`.
    async fn load(
        &self,
        chat_id: ChatId,
        message_id: MessageId,
        now: DateTime<Utc>,
    ) -> Result<Thread> {
        let message_id = i64::from(message_id.0);
        let cutoff = retention_cutoff(now);
        let rows = sqlx::query!(
            r#"
            WITH RECURSIVE thread (
                message_id,
                parent_message_id,
                member_name,
                text,
                media_kind,
                media_file_id,
                depth
            ) AS (
                SELECT
                    message_id,
                    parent_message_id,
                    member_name,
                    text,
                    media_kind,
                    media_file_id,
                    1
                FROM
                    reply_messages
                WHERE
                    chat_id = ?1
                    AND message_id = ?2
                    AND (
                        ?4 IS NULL
                        OR created_at >= ?4
                    )
                UNION
                ALL
                SELECT
                    parent.message_id,
                    parent.parent_message_id,
                    parent.member_name,
                    parent.text,
                    parent.media_kind,
                    parent.media_file_id,
                    thread.depth + 1
                FROM
                    reply_messages AS parent
                    INNER JOIN thread ON parent.message_id = thread.parent_message_id
                WHERE
                    parent.chat_id = ?1
                    AND thread.depth < ?3
                    AND (
                        ?4 IS NULL
                        OR parent.created_at >= ?4
                    )
            )
            SELECT
                message_id AS "message_id!: i32",
                member_name AS "member_name?: String",
                text AS "text?: String",
                media_kind AS "media_kind?: String",
                media_file_id AS "media_file_id?: String"
            FROM
                thread
            ORDER BY
                depth DESC
            "#,
            chat_id.0,
            message_id,
            MAX_THREAD_MESSAGES,
            cutoff,
        )
        .fetch_all(&self.pool)
        .await?;

        let media = match rows.last() {
            Some(row) => cached_media(row.media_kind.as_deref(), row.media_file_id.as_deref())?,
            None => None,
        };
        let message_ids = rows.iter().map(|row| MessageId(row.message_id)).collect();
        let messages = rows
            .into_iter()
            .map(|row| ThreadMessage {
                speaker: row.member_name.map_or(Speaker::Guenther, Speaker::Member),
                text: row.text,
            })
            .collect();
        Ok(Thread {
            messages,
            media,
            message_ids,
        })
    }

    /// Guenther's newest `limit` answers in `chat_id` from `since` on and
    /// before the message `before`, newest first, with the stickers that
    /// followed them.
    ///
    /// Members' messages are never returned, since this store ignores
    /// `/wrapped optout`. Neither are messages of Guenther's that only
    /// started a thread, whose stored time is that of the first reply.
    ///
    /// # Errors
    ///
    /// Returns an error when the query fails.
    pub async fn recent_answers(
        &self,
        chat_id: ChatId,
        before: MessageId,
        since: DateTime<Utc>,
        limit: u32,
    ) -> Result<Vec<(MessageId, String)>> {
        let before = i64::from(before.0);
        let since = db::timestamp(since);
        let rows = sqlx::query!(
            r#"
            SELECT
                message_id AS "message_id: i32",
                text AS "text!"
            FROM
                reply_messages
            WHERE
                chat_id = ?
                AND created_at >= ?
                AND message_id < ?
                AND member_name IS NULL
                AND parent_message_id IS NOT NULL
                AND text IS NOT NULL
            ORDER BY
                message_id DESC
            LIMIT
                ?
            "#,
            chat_id.0,
            since,
            before,
            limit,
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|row| (MessageId(row.message_id), row.text))
            .collect())
    }

    /// Store `exchange`, and its parent when it starts a thread or its text
    /// changed, then drop messages older than `RETENTION`.
    ///
    /// Messages of members who opted out with `/wrapped optout` are not
    /// stored, nor is the media of such a parent, so a later thread starts
    /// after them. That includes members who opted out while the model
    /// answered, and messages sent before they opted back in.
    ///
    /// # Errors
    ///
    /// Returns an error when a user id does not fit in SQLite, a statement
    /// fails, or the parent has an invalid media kind.
    pub async fn record(&self, exchange: &Exchange<'_>) -> Result<()> {
        let chat_id = exchange.chat_id.0;
        let created_at = db::timestamp(exchange.at);
        let parent_id = exchange.parent.map(|parent| i64::from(parent.message_id.0));
        let member_message_id = i64::from(exchange.member_message_id.0);
        let answer_id = i64::from(exchange.answer_message_id.0);
        let mut media = exchange.media.cloned();
        let mut media_owner_id = None;

        let mut transaction = self.pool.begin().await?;
        if let Some(parent) = exchange.parent {
            media_owner_id = parent.member_id.map(user_id_to_i64).transpose()?;
            let row = Row {
                message_id: i64::from(parent.message_id.0),
                parent_message_id: None,
                member_id: media_owner_id,
                member_name: parent.member_name,
                text: parent.text,
                media: parent.media,
                media_owner_id,
            };
            if !insert(&mut transaction, chat_id, &created_at, row).await? {
                media = None;
            } else if parent.media != exchange.media {
                // Media from earlier in the thread may have been cleared by an
                // opt-out since the thread was loaded
                (media, media_owner_id) =
                    stored_media(&mut transaction, chat_id, row.message_id).await?;
            }
        }
        let member = Row {
            message_id: member_message_id,
            parent_message_id: parent_id,
            member_id: Some(user_id_to_i64(exchange.member_id)?),
            member_name: Some(exchange.member_name),
            text: Some(exchange.member_text),
            media: None,
            media_owner_id: None,
        };
        insert(&mut transaction, chat_id, &created_at, member).await?;
        let answer = Row {
            message_id: answer_id,
            parent_message_id: Some(member_message_id),
            member_id: None,
            member_name: None,
            text: Some(exchange.answer_text),
            media: media.as_ref(),
            media_owner_id,
        };
        insert(&mut transaction, chat_id, &created_at, answer).await?;
        if let Some((follow_up_id, follow_up_text)) = exchange.follow_up {
            let follow_up = Row {
                message_id: i64::from(follow_up_id.0),
                parent_message_id: Some(answer_id),
                text: Some(follow_up_text),
                ..answer
            };
            insert(&mut transaction, chat_id, &created_at, follow_up).await?;
        }

        let cutoff = retention_cutoff(exchange.at);
        sqlx::query!(
            r#"
            DELETE FROM
                reply_messages
            WHERE
                created_at < ?
            "#,
            cutoff,
        )
        .execute(&mut *transaction)
        .await?;

        transaction.commit().await?;
        Ok(())
    }
}

#[derive(Debug, Clone, Copy)]
struct Row<'a> {
    message_id: i64,
    parent_message_id: Option<i64>,
    member_id: Option<i64>,
    member_name: Option<&'a str>,
    text: Option<&'a str>,
    media: Option<&'a CachedMedia>,
    /// The member who sent `media`, which answers carry on after that
    /// member's message expires; `None` for Guenther's media
    media_owner_id: Option<i64>,
}

/// Insert `row` unless its member opted out, and return whether it is stored.
/// When its message is already stored, as when a second
/// member replies to the same message of Guenther's, only its text is
/// updated, keeping its place in the thread and its media.
async fn insert(
    connection: &mut SqliteConnection,
    chat_id: i64,
    created_at: &str,
    row: Row<'_>,
) -> Result<bool> {
    let media_kind = row.media.map(|media| <&str>::from(media.kind));
    let media_file_id = row.media.map(|media| media.file_id.as_str());
    let media_owner_id = row.media.and(row.media_owner_id);
    let stored = sqlx::query!(
        r#"
        INSERT INTO
            reply_messages (
                chat_id,
                message_id,
                parent_message_id,
                member_name,
                text,
                media_kind,
                media_file_id,
                created_at,
                member_id,
                media_owner_id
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
            ?10
        WHERE
            NOT EXISTS (
                SELECT
                    1
                FROM
                    chat_message_optouts
                WHERE
                    chat_id = ?1
                    AND user_id = ?9
                    AND (
                        recorded_since IS NULL
                        OR ?2 < recorded_from_message_id
                    )
            ) ON CONFLICT (chat_id, message_id) DO
        UPDATE
        SET
            text = excluded.text
        "#,
        chat_id,
        row.message_id,
        row.parent_message_id,
        row.member_name,
        row.text,
        media_kind,
        media_file_id,
        created_at,
        row.member_id,
        media_owner_id,
    )
    .execute(connection)
    .await?;
    Ok(stored.rows_affected() > 0)
}

/// The media stored with `message_id`, and the member who sent it
async fn stored_media(
    connection: &mut SqliteConnection,
    chat_id: i64,
    message_id: i64,
) -> Result<(Option<CachedMedia>, Option<i64>)> {
    let row = sqlx::query!(
        r#"
        SELECT
            media_kind,
            media_file_id,
            media_owner_id
        FROM
            reply_messages
        WHERE
            chat_id = ?
            AND message_id = ?
        "#,
        chat_id,
        message_id,
    )
    .fetch_one(connection)
    .await?;
    let media = cached_media(row.media_kind.as_deref(), row.media_file_id.as_deref())?;
    Ok((media, row.media_owner_id))
}

/// The oldest timestamp still kept at `now`.
fn retention_cutoff(now: DateTime<Utc>) -> Option<String> {
    now.checked_sub_signed(RETENTION).map(db::timestamp)
}

fn cached_media(kind: Option<&str>, file_id: Option<&str>) -> Result<Option<CachedMedia>> {
    let (Some(kind), Some(file_id)) = (kind, file_id) else {
        return Ok(None);
    };
    let kind = kind
        .parse::<MediaKind>()
        .map_err(|_| ReplyThreadsError::InvalidMediaKind(kind.to_owned()))?;
    Ok(Some(CachedMedia {
        kind,
        file_id: file_id.to_owned(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use claims::{assert_ok, assert_ok_eq, assert_some};
    use guenther_chat_messages::ChatMessages;

    const CHAT: ChatId = ChatId(-100);

    fn at(day: u32) -> DateTime<Utc> {
        assert_some!(Utc.with_ymd_and_hms(2026, 11, day, 12, 0, 0).single())
    }

    fn video() -> CachedMedia {
        CachedMedia {
            kind: MediaKind::Video,
            file_id: "clip".to_owned(),
        }
    }

    fn bot_message(id: i32, text: &str, media: Option<CachedMedia>) -> BotMessage {
        BotMessage {
            message_id: MessageId(id),
            text: Some(text.to_owned()),
            media,
        }
    }

    fn guenther(text: &str) -> ThreadMessage {
        ThreadMessage {
            speaker: Speaker::Guenther,
            text: Some(text.to_owned()),
        }
    }

    fn member(name: &str, text: &str) -> ThreadMessage {
        ThreadMessage {
            speaker: Speaker::Member(name.to_owned()),
            text: Some(text.to_owned()),
        }
    }

    const ANNA: UserId = UserId(7);

    /// The user id of the member called `name`
    fn member_id(name: &str) -> UserId {
        if name == "Anna" { ANNA } else { UserId(8) }
    }

    struct TestThreads(ReplyThreads);

    impl TestThreads {
        async fn new() -> Self {
            Self(ReplyThreads::new(assert_ok!(
                db::connect("sqlite::memory:").await
            )))
        }

        async fn reply(
            &self,
            parent: Option<&BotMessage>,
            (member_id, name, text): (i32, &str, &str),
            (answer_id, answer): (i32, &str),
            day: u32,
        ) -> BotMessage {
            let thread = match parent {
                Some(parent) => assert_ok!(self.0.thread(CHAT, parent, at(day)).await),
                None => Thread::default(),
            };
            self.record_raw(
                parent.map(Parent::from),
                (member_id, name, text),
                (answer_id, answer),
                None,
                thread.media.as_ref(),
                day,
            )
            .await
        }

        async fn record_raw(
            &self,
            parent: Option<Parent<'_>>,
            (message_id, name, text): (i32, &str, &str),
            (answer_id, answer): (i32, &str),
            follow_up: Option<(i32, &str)>,
            media: Option<&CachedMedia>,
            day: u32,
        ) -> BotMessage {
            assert_ok!(
                self.0
                    .record(&Exchange {
                        chat_id: CHAT,
                        parent,
                        member_message_id: MessageId(message_id),
                        member_id: member_id(name),
                        member_name: name,
                        member_text: text,
                        answer_message_id: MessageId(answer_id),
                        answer_text: answer,
                        follow_up: follow_up.map(|(id, text)| (MessageId(id), text)),
                        media,
                        at: at(day),
                    })
                    .await
            );
            bot_message(answer_id, answer, None)
        }

        async fn assert_thread(
            &self,
            parent: &BotMessage,
            day: u32,
            messages: Vec<ThreadMessage>,
            media: Option<CachedMedia>,
        ) {
            let thread = assert_ok!(self.0.thread(CHAT, parent, at(day)).await);
            assert_eq!(thread.messages, messages);
            assert_eq!(thread.media, media);
        }
    }

    #[tokio::test]
    async fn unknown_parent_opens_a_thread() {
        let t = TestThreads::new().await;
        let parent = bot_message(1, "Box. Now.", Some(video()));
        t.assert_thread(&parent, 10, vec![guenther("Box. Now.")], Some(video()))
            .await;
    }

    #[tokio::test]
    async fn follows_the_thread_back_to_its_opening_media() {
        let t = TestThreads::new().await;
        let caption = bot_message(1, "Box. Now.", Some(video()));
        let a = t
            .reply(
                Some(&caption),
                (2, "Kristofers", "why?"),
                (3, "Tyres are foked."),
                10,
            )
            .await;
        let a = t
            .reply(
                Some(&a),
                (4, "Kristofers", "they look fine"),
                (5, "You look fine."),
                10,
            )
            .await;

        t.assert_thread(
            &a,
            10,
            vec![
                guenther("Box. Now."),
                member("Kristofers", "why?"),
                guenther("Tyres are foked."),
                member("Kristofers", "they look fine"),
                guenther("You look fine."),
            ],
            Some(video()),
        )
        .await;
    }

    #[tokio::test]
    async fn a_follow_up_continues_the_answer() {
        let t = TestThreads::new().await;
        let caption = bot_message(1, "Box. Now.", Some(video()));
        let media = video();
        t.record_raw(
            Some(Parent::from(&caption)),
            (2, "Kristofers", "why?"),
            (3, "Tyres are foked."),
            Some((4, "(sticker 😡)")),
            Some(&media),
            10,
        )
        .await;
        let sticker = bot_message(4, "(sticker 😡)", None);

        t.assert_thread(
            &sticker,
            10,
            vec![
                guenther("Box. Now."),
                member("Kristofers", "why?"),
                guenther("Tyres are foked."),
                guenther("(sticker 😡)"),
            ],
            Some(video()),
        )
        .await;
    }

    #[tokio::test]
    async fn mention_starts_a_thread_with_the_member() {
        let t = TestThreads::new().await;
        let answer = t
            .reply(None, (1, "Kristofers", "u here?"), (2, "No."), 10)
            .await;
        t.assert_thread(
            &answer,
            10,
            vec![member("Kristofers", "u here?"), guenther("No.")],
            None,
        )
        .await;
    }

    #[tokio::test]
    async fn analysis_keeps_the_analysed_message_and_the_question() {
        let t = TestThreads::new().await;
        let media = video();
        let parent = Parent {
            message_id: MessageId(1),
            member_name: Some("Yorens"),
            member_id: Some(member_id("Yorens")),
            text: Some("Ferrari or Haas?"),
            media: Some(&media),
        };
        let answer = t
            .record_raw(
                Some(parent),
                (2, "Kristofers", "/analysis which one?"),
                (3, "Haas, obviously."),
                None,
                Some(&media),
                10,
            )
            .await;

        t.assert_thread(
            &answer,
            10,
            vec![
                member("Yorens", "Ferrari or Haas?"),
                member("Kristofers", "/analysis which one?"),
                guenther("Haas, obviously."),
            ],
            Some(video()),
        )
        .await;
    }

    /// Ben's analysis of the video Anna sent as message 1
    async fn analyse_annas_video(t: &TestThreads) -> BotMessage {
        let media = video();
        let parent = Parent {
            message_id: MessageId(1),
            member_name: Some("Anna"),
            member_id: Some(ANNA),
            text: Some("my lap"),
            media: Some(&media),
        };
        t.record_raw(
            Some(parent),
            (2, "Ben", "/analysis"),
            (3, "Slow."),
            None,
            Some(&media),
            10,
        )
        .await
    }

    #[tokio::test]
    async fn opting_out_clears_the_members_messages_and_media_from_threads() {
        let t = TestThreads::new().await;
        let messages = ChatMessages::new(t.0.pool.clone());
        let analysis = analyse_annas_video(&t).await;
        let answer = t
            .reply(Some(&analysis), (4, "Anna", "rude"), (5, "True."), 10)
            .await;

        assert_ok!(messages.opt_out(CHAT, ANNA, MessageId(6)).await);

        t.assert_thread(&answer, 10, vec![guenther("True.")], None)
            .await;
        t.assert_thread(
            &analysis,
            10,
            vec![member("Ben", "/analysis"), guenther("Slow.")],
            None,
        )
        .await;
    }

    #[tokio::test]
    async fn opting_out_clears_media_that_outlived_the_members_message() {
        let t = TestThreads::new().await;
        let messages = ChatMessages::new(t.0.pool.clone());
        let analysis = analyse_annas_video(&t).await;
        let answer = t
            .reply(Some(&analysis), (4, "Ben", "really?"), (5, "Really."), 20)
            .await;
        // Day 26 prunes Anna's message of day 10
        let answer = t
            .reply(Some(&answer), (6, "Ben", "still?"), (7, "Still."), 26)
            .await;
        let thread = assert_ok!(t.0.thread(CHAT, &answer, at(26)).await);
        assert_eq!(thread.media, Some(video()));

        assert_ok!(messages.opt_out(CHAT, ANNA, MessageId(8)).await);

        let thread = assert_ok!(t.0.thread(CHAT, &answer, at(26)).await);
        assert_eq!(thread.media, None);
    }

    #[tokio::test]
    async fn opting_out_during_a_later_reply_does_not_bring_the_media_back() {
        let t = TestThreads::new().await;
        let messages = ChatMessages::new(t.0.pool.clone());
        let analysis = analyse_annas_video(&t).await;
        // Ben's reply loads the thread, then Anna opts out while the model writes
        let thread = assert_ok!(t.0.thread(CHAT, &analysis, at(10)).await);
        assert_eq!(thread.media, Some(video()));
        assert_ok!(messages.opt_out(CHAT, ANNA, MessageId(5)).await);
        let answer = t
            .record_raw(
                Some(Parent::from(&analysis)),
                (4, "Ben", "really?"),
                (6, "Really."),
                Some((7, "(sticker 😡)")),
                thread.media.as_ref(),
                10,
            )
            .await;

        for message in [answer, bot_message(7, "(sticker 😡)", None)] {
            let thread = assert_ok!(t.0.thread(CHAT, &message, at(10)).await);
            assert_eq!(thread.media, None);
        }
    }

    #[tokio::test]
    async fn messages_from_before_an_opt_out_are_not_stored_after_it() {
        let t = TestThreads::new().await;
        let messages = ChatMessages::new(t.0.pool.clone());
        let without_anna = vec![member("Ben", "/analysis"), guenther("Slow.")];

        // Anna opts out while the model writes the analysis
        assert_ok!(messages.opt_out(CHAT, ANNA, MessageId(4)).await);
        let analysis = analyse_annas_video(&t).await;
        t.assert_thread(&analysis, 10, without_anna.clone(), None)
            .await;

        assert_ok!(messages.opt_in(CHAT, ANNA, at(10), MessageId(6)).await);
        let analysis = analyse_annas_video(&t).await;
        t.assert_thread(&analysis, 10, without_anna, None).await;
        let answer = t.reply(None, (7, "Anna", "u here?"), (8, "No."), 10).await;
        t.assert_thread(
            &answer,
            10,
            vec![member("Anna", "u here?"), guenther("No.")],
            None,
        )
        .await;
    }

    #[tokio::test]
    async fn thread_names_the_messages_it_shows() {
        let t = TestThreads::new().await;
        let caption = bot_message(1, "Box. Now.", None);
        let answer = t
            .reply(Some(&caption), (4, "Anna", "why?"), (6, "Tyres."), 10)
            .await;

        let thread = assert_ok!(t.0.thread(CHAT, &answer, at(10)).await);
        assert_eq!(thread.message_ids, [1, 4, 6].map(MessageId));
        let opening = assert_ok!(t.0.thread(CHAT, &caption, at(30)).await);
        assert_eq!(opening.message_ids, [MessageId(1)]);
    }

    #[tokio::test]
    async fn recent_answers_are_only_guenthers_and_dated() {
        let t = TestThreads::new().await;
        t.reply(None, (1, "Anna", "u here?"), (2, "No."), 1).await;
        let caption = bot_message(3, "An old caption.", None);
        t.record_raw(
            Some(Parent::from(&caption)),
            (4, "Anna", "why?"),
            (5, "Tyres."),
            Some((6, "(sticker 😡)")),
            None,
            10,
        )
        .await;
        t.reply(None, (7, "Ben", "and now?"), (9, "Still no."), 10)
            .await;

        let answers = t.0.recent_answers(CHAT, MessageId(9), at(10), 10).await;
        assert_ok_eq!(
            answers,
            vec![
                (MessageId(6), "(sticker 😡)".to_owned()),
                (MessageId(5), "Tyres.".to_owned()),
            ]
        );
    }

    #[tokio::test]
    async fn branches_keep_their_own_history() {
        let t = TestThreads::new().await;
        let caption = bot_message(1, "Box. Now.", None);
        t.reply(Some(&caption), (2, "Anna", "why?"), (3, "Tyres."), 10)
            .await;
        let other = t
            .reply(Some(&caption), (4, "Ben", "lol"), (5, "Fok off."), 10)
            .await;

        t.assert_thread(
            &other,
            10,
            vec![
                guenther("Box. Now."),
                member("Ben", "lol"),
                guenther("Fok off."),
            ],
            None,
        )
        .await;
    }

    #[tokio::test]
    async fn keeps_only_the_latest_messages() {
        let t = TestThreads::new().await;
        let mut parent = bot_message(1, "0", None);
        for (turn, (member_id, answer_id)) in (1..=10).zip((2..).step_by(2).zip((3..).step_by(2))) {
            parent = t
                .reply(
                    Some(&parent),
                    (member_id, "Kristofers", "again"),
                    (answer_id, &turn.to_string()),
                    10,
                )
                .await;
        }

        let thread = assert_ok!(t.0.thread(CHAT, &parent, at(10)).await);
        assert_ok_eq!(i64::try_from(thread.messages.len()), MAX_THREAD_MESSAGES);
        assert_eq!(thread.messages.last(), Some(&guenther("10")));
    }

    #[tokio::test]
    async fn prunes_and_ignores_expired_messages() {
        let t = TestThreads::new().await;
        let old = t
            .reply(None, (1, "Kristofers", "u here?"), (2, "No."), 1)
            .await;
        t.reply(None, (3, "Kristofers", "now?"), (4, "Still no."), 16)
            .await;
        assert_ok_eq!(t.0.thread(CHAT, &old, at(1)).await, Thread::opening(&old));

        let caption = bot_message(10, "Box. Now.", None);
        let unpruned = t
            .reply(Some(&caption), (11, "Anna", "why?"), (12, "Tyres."), 1)
            .await;
        assert_ok_eq!(
            t.0.thread(CHAT, &unpruned, at(16)).await,
            Thread::opening(&unpruned)
        );
    }

    #[tokio::test]
    async fn uses_the_current_text_of_an_edited_caption() {
        let t = TestThreads::new().await;
        let caption = bot_message(1, "Static caption.", Some(video()));
        let answer = t
            .reply(Some(&caption), (2, "Anna", "why?"), (3, "Tyres."), 10)
            .await;
        let edited = bot_message(1, "LLM caption.", Some(video()));

        t.assert_thread(&edited, 10, vec![guenther("LLM caption.")], Some(video()))
            .await;
        t.reply(Some(&edited), (4, "Ben", "lol"), (5, "Fok off."), 10)
            .await;
        t.assert_thread(
            &answer,
            10,
            vec![
                guenther("LLM caption."),
                member("Anna", "why?"),
                guenther("Tyres."),
            ],
            Some(video()),
        )
        .await;
    }

    #[tokio::test]
    async fn threads_are_kept_per_chat() {
        let t = TestThreads::new().await;
        let answer = t
            .reply(None, (1, "Kristofers", "u here?"), (2, "No."), 10)
            .await;
        assert_ok_eq!(
            t.0.thread(ChatId(-200), &answer, at(10)).await,
            Thread::opening(&answer)
        );
    }
}
