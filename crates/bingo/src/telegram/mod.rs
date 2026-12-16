mod admin;
mod callback;
mod dispatch;
mod render;

use crate::{error::Result, model::KnownUser, store::BingoStore};
use guenther_core::telegram_file::TelegramFiles;
use teloxide::{prelude::*, types::Message};

pub use crate::telegram::admin::AdminCache;
pub use crate::telegram::callback::answer_callback;

/// Remember the non-bot users a message mentions, so bingo commands can resolve them later.
///
/// # Errors
///
/// Returns an error if a user cannot be stored.
pub async fn observe_message_users(store: &BingoStore, message: &Message) -> Result<()> {
    let users: Vec<KnownUser> = message
        .mentioned_users()
        .filter(|user| !user.is_bot)
        .map(KnownUser::from)
        .collect();
    store.observe_users(message.chat.id, &users).await
}

/// Run a `/bingo` command, replying with user-facing errors instead of returning them.
///
/// # Errors
///
/// Returns an error if the command fails for a reason the user cannot fix, or if sending the
/// error reply fails.
pub async fn answer_bingo(
    bot: &Bot,
    message: &Message,
    store: &BingoStore,
    admin_cache: &AdminCache,
    files: &TelegramFiles,
    input: &str,
) -> Result<()> {
    let result = dispatch::execute_bingo(bot, message, store, admin_cache, files, input).await;
    match result {
        Ok(()) => Ok(()),
        Err(error) if error.is_user_facing() => {
            bot.send_message(message.chat.id, format!("Bingo: {error}"))
                .await?;
            Ok(())
        }
        Err(error) => Err(error),
    }
}
