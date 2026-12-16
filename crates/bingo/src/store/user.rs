use crate::{
    error::{BingoError, Result},
    model::KnownUser,
    store::{BingoStore, db_user_id, user_id_from_db},
};
use teloxide::types::{ChatId, UserId};

impl BingoStore {
    pub(crate) async fn observe_user(&self, chat_id: ChatId, user: &KnownUser) -> Result<()> {
        self.observe_users(chat_id, std::slice::from_ref(user))
            .await
    }

    pub(crate) async fn observe_users(&self, chat_id: ChatId, users: &[KnownUser]) -> Result<()> {
        if users.is_empty() {
            return Ok(());
        }
        let chat_id = chat_id.0;
        let mut transaction = self.pool.begin().await?;
        for user in users {
            let user_id = db_user_id(user.user_id)?;
            if let Some(username) = &user.username {
                sqlx::query!(
                    r#"
                    UPDATE
                        bingo_users
                    SET
                        username = NULL
                    WHERE
                        chat_id = ?
                        AND username = ? COLLATE NOCASE
                        AND user_id != ?
                    "#,
                    chat_id,
                    username,
                    user_id,
                )
                .execute(&mut *transaction)
                .await?;
            }
            sqlx::query!(
                r#"
                INSERT INTO
                    bingo_users (chat_id, user_id, username, display_name)
                VALUES
                    (?, ?, ?, ?) ON CONFLICT(chat_id, user_id) DO
                UPDATE
                SET
                    username = excluded.username,
                    display_name = excluded.display_name,
                    updated_at = CURRENT_TIMESTAMP
                "#,
                chat_id,
                user_id,
                user.username,
                user.display_name,
            )
            .execute(&mut *transaction)
            .await?;
        }
        transaction.commit().await?;
        Ok(())
    }

    pub(crate) async fn user_by_id(&self, chat_id: ChatId, user_id: UserId) -> Result<KnownUser> {
        let chat_id = chat_id.0;
        let db_user_id = db_user_id(user_id)?;
        sqlx::query!(
            r#"
            SELECT
                user_id,
                username,
                display_name
            FROM
                bingo_users
            WHERE
                chat_id = ?
                AND user_id = ?
            "#,
            chat_id,
            db_user_id,
        )
        .fetch_optional(&self.pool)
        .await?
        .map(|row| decode_user(row.user_id, row.username, row.display_name))
        .transpose()?
        .ok_or_else(|| {
            BingoError::NotFound(format!("User `{user_id}` has not been seen in this chat"))
        })
    }

    pub(crate) async fn user_by_username(
        &self,
        chat_id: ChatId,
        username: &str,
    ) -> Result<KnownUser> {
        let username = username.trim_start_matches('@');
        let chat_id = chat_id.0;
        sqlx::query!(
            r#"
            SELECT
                user_id,
                username,
                display_name
            FROM
                bingo_users
            WHERE
                chat_id = ?
                AND username = ? COLLATE NOCASE
            "#,
            chat_id,
            username,
        )
        .fetch_optional(&self.pool)
        .await?
        .map(|row| decode_user(row.user_id, row.username, row.display_name))
        .transpose()?
        .ok_or_else(|| {
            BingoError::NotFound(format!(
                "User `@{username}` has not been seen in this chat; reply to one of their messages instead"
            ))
        })
    }
}

fn decode_user(user_id: i64, username: Option<String>, display_name: String) -> Result<KnownUser> {
    Ok(KnownUser {
        user_id: user_id_from_db(user_id)?,
        username,
        display_name,
    })
}
