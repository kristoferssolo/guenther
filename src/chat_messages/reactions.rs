use crate::{
    chat_messages::{ChatMessages, Result, is_recorded_chat},
    db,
    utils::UserIdOutOfRange,
};
use chrono::{DateTime, Utc};
use teloxide::types::{
    ChatId, MaybeAnonymousUser, MessageId, MessageReactionUpdated, ReactionType,
};

/// One user's full current reaction set on a message, as stored for chat
/// Wrapped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageReactionSet {
    pub chat_id: ChatId,
    pub message_id: MessageId,
    /// Telegram user id, or the (negative) chat id for reactions made on
    /// behalf of a chat.
    pub user_id: i64,
    /// Encoded reactions: standard emoji as-is, `custom:<id>` for custom
    /// emoji, and `paid` for Telegram Stars paid reactions.
    pub reactions: Vec<String>,
    pub created_at: DateTime<Utc>,
}

impl MessageReactionSet {
    /// Describe a live Telegram reaction update, or `None` when it is not in
    /// a recorded group chat.
    ///
    /// # Errors
    ///
    /// Returns an error when the reacting user's id does not fit in SQLite.
    pub fn live(update: &MessageReactionUpdated) -> Result<Option<Self>> {
        if !is_recorded_chat(&update.chat) {
            return Ok(None);
        }
        let user_id = match &update.actor {
            MaybeAnonymousUser::User(user) => {
                i64::try_from(user.id.0).map_err(|_| UserIdOutOfRange(user.id.0))?
            }
            MaybeAnonymousUser::Chat(chat) => chat.id.0,
        };
        let reactions = update.new_reaction.iter().map(encode_reaction).collect();
        Ok(Some(Self {
            chat_id: update.chat.id,
            message_id: update.message_id,
            user_id,
            reactions,
            created_at: update.date,
        }))
    }
}

/// Encode a Telegram reaction for `message_reactions.reaction`.
///
/// Standard emoji are stored as-is, custom emoji as `custom:<id>`, and
/// Telegram Stars paid reactions as `paid`.
fn encode_reaction(reaction: &ReactionType) -> String {
    match reaction {
        ReactionType::Emoji { emoji } => emoji.clone(),
        ReactionType::CustomEmoji { custom_emoji_id } => format!("custom:{}", custom_emoji_id.0),
        ReactionType::Paid => "paid".to_owned(),
    }
}

impl ChatMessages {
    /// Replace one user's stored reactions on a message with `set`, unless
    /// that user is opted out of the chat or `set.created_at` precedes their
    /// opt-in time.
    ///
    /// Returns whether the reaction set was applied.
    ///
    /// # Errors
    ///
    /// Returns an error when a query or transaction fails.
    pub async fn replace_reactions(&self, set: &MessageReactionSet) -> Result<bool> {
        let chat_id = set.chat_id.0;
        let message_id = i64::from(set.message_id.0);
        let created_at = db::timestamp(set.created_at);
        // Acquire the write lock up front so the opt-out check and writes stay
        // atomic under concurrent writers without WAL upgrade failures.
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let excluded = sqlx::query_scalar!(
            r#"
            SELECT
                EXISTS(
                    SELECT
                        1
                    FROM
                        chat_message_optouts
                    WHERE
                        chat_id = ?
                        AND user_id = ?
                        AND (
                            recorded_since IS NULL
                            OR ? < recorded_since
                        )
                ) AS "excluded!: bool"
            "#,
            chat_id,
            set.user_id,
            created_at,
        )
        .fetch_one(&mut *transaction)
        .await?;
        if excluded {
            return Ok(false);
        }
        sqlx::query!(
            r#"
            DELETE FROM
                message_reactions
            WHERE
                chat_id = ?
                AND message_id = ?
                AND user_id = ?
            "#,
            chat_id,
            message_id,
            set.user_id,
        )
        .execute(&mut *transaction)
        .await?;
        for reaction in &set.reactions {
            sqlx::query!(
                r#"
                INSERT INTO
                    message_reactions (
                        chat_id,
                        message_id,
                        user_id,
                        reaction,
                        created_at
                    )
                VALUES
                    (?, ?, ?, ?, ?) ON CONFLICT (chat_id, message_id, user_id, reaction) DO NOTHING
                "#,
                chat_id,
                message_id,
                set.user_id,
                reaction,
                created_at,
            )
            .execute(&mut *transaction)
            .await?;
        }
        transaction.commit().await?;
        Ok(true)
    }

    /// Apply a live `message_reaction` update, replacing that user's stored
    /// reactions on the message unless the chat is not a group or the user is
    /// opted out.
    ///
    /// Returns whether the update was applied.
    ///
    /// # Errors
    ///
    /// Returns an error when the actor's user id does not fit in SQLite or a
    /// query fails.
    pub async fn record_reaction(&self, update: &MessageReactionUpdated) -> Result<bool> {
        let Some(set) = MessageReactionSet::live(update)? else {
            return Ok(false);
        };
        self.replace_reactions(&set).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use claims::{assert_ok, assert_some};
    use serde_json::{Value, json};
    use teloxide::types::UserId;

    const CHAT: ChatId = ChatId(-100);
    const OTHER_CHAT: ChatId = ChatId(-200);
    const ALICE: u64 = 7;
    const BOB: u64 = 8;
    /// 2025-11-13 12:00:00 UTC
    const REACTED_AT: i64 = 1_763_035_200;

    #[derive(Debug, PartialEq, Eq)]
    struct ReactionRow {
        message_id: i64,
        user_id: i64,
        reaction: String,
        created_at: String,
    }

    async fn store() -> ChatMessages {
        ChatMessages::new(assert_ok!(db::connect("sqlite::memory:").await))
    }

    async fn reaction_rows(store: &ChatMessages, chat_id: ChatId) -> Vec<ReactionRow> {
        assert_ok!(
            sqlx::query_as!(
                ReactionRow,
                r#"
                SELECT
                    message_id,
                    user_id,
                    reaction,
                    created_at
                FROM
                    message_reactions
                WHERE
                    chat_id = ?
                ORDER BY
                    message_id,
                    user_id,
                    reaction
                "#,
                chat_id.0,
            )
            .fetch_all(&store.pool)
            .await
        )
    }

    fn timestamp_at(offset: i64) -> DateTime<Utc> {
        let seconds = assert_some!(REACTED_AT.checked_add(offset));
        assert_some!(DateTime::from_timestamp(seconds, 0))
    }

    fn emoji(value: &str) -> Value {
        json!({ "type": "emoji", "emoji": value })
    }

    fn custom_emoji(id: &str) -> Value {
        json!({ "type": "custom_emoji", "custom_emoji_id": id })
    }

    fn paid() -> Value {
        json!({ "type": "paid" })
    }

    fn reaction_update(
        chat_id: ChatId,
        message_id: i32,
        user_id: u64,
        offset: i64,
        new_reaction: &[Value],
    ) -> MessageReactionUpdated {
        let seconds = assert_some!(REACTED_AT.checked_add(offset));
        assert_ok!(serde_json::from_value(json!({
            "chat": { "id": chat_id.0, "type": "supergroup", "title": "Group" },
            "message_id": message_id,
            "user": { "id": user_id, "is_bot": false, "first_name": "User" },
            "date": seconds,
            "old_reaction": [],
            "new_reaction": new_reaction,
        })))
    }

    fn row(message_id: i64, user_id: i64, reaction: &str, created_at: &str) -> ReactionRow {
        ReactionRow {
            message_id,
            user_id,
            reaction: reaction.to_owned(),
            created_at: created_at.to_owned(),
        }
    }

    #[tokio::test]
    async fn adds_changes_and_removes_reactions() {
        let store = store().await;

        assert!(assert_ok!(
            store
                .record_reaction(&reaction_update(CHAT, 1, ALICE, 0, &[emoji("👍")]))
                .await
        ));
        assert_eq!(
            reaction_rows(&store, CHAT).await,
            vec![row(1, 7, "👍", "2025-11-13 12:00:00")]
        );

        assert!(assert_ok!(
            store
                .record_reaction(&reaction_update(CHAT, 1, BOB, 10, &[emoji("👍")]))
                .await
        ));
        assert!(assert_ok!(
            store
                .record_reaction(&reaction_update(
                    CHAT,
                    1,
                    ALICE,
                    30,
                    &[emoji("🔥"), custom_emoji("5368324170671202286"), paid()],
                ))
                .await
        ));
        assert_eq!(
            reaction_rows(&store, CHAT).await,
            vec![
                row(1, 7, "custom:5368324170671202286", "2025-11-13 12:00:30"),
                row(1, 7, "paid", "2025-11-13 12:00:30"),
                row(1, 7, "🔥", "2025-11-13 12:00:30"),
                row(1, 8, "👍", "2025-11-13 12:00:10"),
            ]
        );

        assert!(assert_ok!(
            store
                .record_reaction(&reaction_update(CHAT, 1, ALICE, 60, &[]))
                .await
        ));
        assert_eq!(
            reaction_rows(&store, CHAT).await,
            vec![row(1, 8, "👍", "2025-11-13 12:00:10")]
        );
    }

    #[tokio::test]
    async fn replaces_only_target_message_and_deduplicates_redeliveries() {
        let store = store().await;
        let first = reaction_update(CHAT, 1, ALICE, 0, &[emoji("👍"), emoji("👍")]);
        let second = reaction_update(CHAT, 2, ALICE, 0, &[emoji("❤")]);

        assert!(assert_ok!(store.record_reaction(&first).await));
        assert!(assert_ok!(store.record_reaction(&first).await));
        assert!(assert_ok!(store.record_reaction(&second).await));
        assert!(assert_ok!(
            store
                .record_reaction(&reaction_update(CHAT, 1, ALICE, 15, &[emoji("😂")]))
                .await
        ));

        assert_eq!(
            reaction_rows(&store, CHAT).await,
            vec![
                row(1, 7, "😂", "2025-11-13 12:00:15"),
                row(2, 7, "❤", "2025-11-13 12:00:00"),
            ]
        );
    }

    #[tokio::test]
    async fn records_anonymous_chat_actor_and_skips_private_chats() {
        let store = store().await;
        let anonymous: MessageReactionUpdated = assert_ok!(serde_json::from_value(json!({
            "chat": { "id": CHAT.0, "type": "supergroup", "title": "Group" },
            "message_id": 1,
            "actor_chat": { "id": CHAT.0, "type": "supergroup", "title": "Group" },
            "date": REACTED_AT,
            "old_reaction": [],
            "new_reaction": [emoji("🎉")],
        })));
        assert!(assert_ok!(store.record_reaction(&anonymous).await));
        assert_eq!(
            reaction_rows(&store, CHAT).await,
            vec![row(1, CHAT.0, "🎉", "2025-11-13 12:00:00")]
        );

        let private_chat = ChatId(7);
        let private: MessageReactionUpdated = assert_ok!(serde_json::from_value(json!({
            "chat": { "id": private_chat.0, "type": "private", "first_name": "Alice" },
            "message_id": 1,
            "user": { "id": ALICE, "is_bot": false, "first_name": "Alice" },
            "date": REACTED_AT,
            "old_reaction": [],
            "new_reaction": [emoji("👍")],
        })));
        assert!(!assert_ok!(store.record_reaction(&private).await));
        assert_eq!(reaction_rows(&store, private_chat).await, []);
    }

    #[tokio::test]
    async fn opting_out_deletes_and_stops_recording_reactions_until_opt_in() {
        let store = store().await;
        assert_ok!(
            store
                .record_reaction(&reaction_update(CHAT, 1, ALICE, 0, &[emoji("👍")]))
                .await
        );
        assert_ok!(
            store
                .record_reaction(&reaction_update(CHAT, 1, BOB, 0, &[emoji("🔥")]))
                .await
        );

        assert_ok!(store.opt_out(CHAT, UserId(ALICE), MessageId(10)).await);
        assert_eq!(
            reaction_rows(&store, CHAT).await,
            vec![row(1, 8, "🔥", "2025-11-13 12:00:00")]
        );
        assert!(!assert_ok!(
            store
                .record_reaction(&reaction_update(CHAT, 1, ALICE, 30, &[emoji("😂")]))
                .await
        ));

        assert_ok!(
            store
                .opt_in(CHAT, UserId(ALICE), timestamp_at(120), MessageId(50))
                .await
        );
        // Reactions from before opt-in stay excluded.
        assert!(!assert_ok!(
            store
                .record_reaction(&reaction_update(CHAT, 1, ALICE, 60, &[emoji("😂")]))
                .await
        ));
        // Reacting after opt-in works even when the target message predates opt-in.
        assert!(assert_ok!(
            store
                .record_reaction(&reaction_update(CHAT, 1, ALICE, 120, &[emoji("🏆")]))
                .await
        ));
        assert_eq!(
            reaction_rows(&store, CHAT).await,
            vec![
                row(1, 7, "🏆", "2025-11-13 12:02:00"),
                row(1, 8, "🔥", "2025-11-13 12:00:00"),
            ]
        );
    }

    #[tokio::test]
    async fn replayed_optout_keeps_reactions_after_opt_in() {
        let store = store().await;
        assert_ok!(store.opt_out(CHAT, UserId(ALICE), MessageId(10)).await);
        assert_ok!(
            store
                .opt_in(CHAT, UserId(ALICE), timestamp_at(0), MessageId(11))
                .await
        );
        assert_ok!(
            store
                .record_reaction(&reaction_update(CHAT, 1, ALICE, 10, &[emoji("👍")]))
                .await
        );

        // Redelivering the older opt-out command must not delete the newer reaction.
        assert_ok!(store.opt_out(CHAT, UserId(ALICE), MessageId(10)).await);
        assert_eq!(reaction_rows(&store, CHAT).await.len(), 1);
    }

    #[tokio::test]
    async fn opting_out_affects_only_its_chat_for_reactions() {
        let store = store().await;
        assert_ok!(
            store
                .record_reaction(&reaction_update(CHAT, 1, ALICE, 0, &[emoji("👍")]))
                .await
        );
        assert_ok!(
            store
                .record_reaction(&reaction_update(OTHER_CHAT, 1, ALICE, 0, &[emoji("🔥")]))
                .await
        );

        assert_ok!(store.opt_out(CHAT, UserId(ALICE), MessageId(10)).await);
        assert!(assert_ok!(
            store
                .record_reaction(&reaction_update(OTHER_CHAT, 2, ALICE, 10, &[emoji("🎉")],))
                .await
        ));

        assert_eq!(reaction_rows(&store, CHAT).await, []);
        assert_eq!(reaction_rows(&store, OTHER_CHAT).await.len(), 2);
    }
}
