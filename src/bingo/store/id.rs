use crate::bingo::error::{BingoError, Result};
use teloxide::types::UserId;

pub fn db_user_id(user_id: UserId) -> Result<i64> {
    i64::try_from(user_id.0).map_err(|_| BingoError::UserIdOutOfRange(user_id.0))
}

pub fn user_id_from_db(user_id: i64) -> Result<UserId> {
    u64::try_from(user_id)
        .map(UserId)
        .map_err(|_| BingoError::InvalidStoredUserId(user_id))
}
