use crate::reply_threads::{Exchange, ReplyThreads, Result, cached_media, retention_cutoff};
use guenther_core::{db, utils::user_id_to_i64};
use guenther_media::cache::CachedMedia;
use sqlx::SqliteConnection;

impl ReplyThreads {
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

#[cfg(test)]
mod tests {
    use crate::reply_threads::{
        BotMessage, Parent,
        test_support::{
            ANNA, CHAT, TestThreads, at, bot_message, guenther, member, member_id, video,
        },
    };
    use claims::assert_ok;
    use guenther_chat_messages::ChatMessages;
    use teloxide::types::MessageId;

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
}
