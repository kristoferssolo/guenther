use crate::{
    Speaker, ThreadMessage,
    reply_threads::{
        BotMessage, MAX_THREAD_MESSAGES, ReplyThreads, Result, Thread, cached_media,
        retention_cutoff,
    },
};
use chrono::{DateTime, Utc};
use guenther_core::db;
use teloxide::types::{ChatId, MessageId};

impl ReplyThreads {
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reply_threads::{
        Parent,
        test_support::{CHAT, TestThreads, at, bot_message, guenther, member, video},
    };
    use claims::{assert_ok, assert_ok_eq};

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
