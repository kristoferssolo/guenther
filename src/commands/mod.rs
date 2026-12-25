#[cfg(feature = "llm-captions")]
use crate::{commands::memory::answer_memory, handler::ReplyResponder};
use crate::{commands::wrapped::answer_wrapped, handler::MediaHandlers, status::BotStatus};
use chrono::Utc;
#[cfg(feature = "bingo")]
use guenther_bingo::{AdminCache, BingoError, BingoStore, answer_bingo};
use guenther_chat_messages::ChatMessages;
#[cfg(feature = "llm-captions")]
use guenther_chat_messages::MemoryStore;
#[cfg(feature = "bingo")]
use guenther_core::telegram_file::TelegramFiles;
use guenther_core::{
    comments::Comments,
    telemetry::ErrorChain,
    utils::{NO_LINK_PREVIEW, split_message},
};
use guenther_f1::{F1, F1Error, PredictionUser, ScheduleView};
#[cfg(feature = "llm-captions")]
use guenther_llm::prompt_store::answer_prompt;
use guenther_media::{
    cache::MediaCache,
    media_posts::{MediaPosts, StatsPeriod},
    purge::purge,
};
use guenther_mini_app::MediaFiles;
use guenther_wrapped::{FinalePost, VerdictStore, Wrapped};
use strum::IntoStaticStr;
#[cfg(feature = "llm-captions")]
use teloxide::types::ParseMode;
use teloxide::{
    RequestError,
    prelude::*,
    types::User,
    utils::command::{BotCommands, ParseError},
};
use thiserror::Error;
use tracing::{debug, warn};

#[cfg(feature = "llm-captions")]
mod memory;
mod wrapped;

#[derive(Debug, Error)]
pub enum CommandError {
    #[error("Telegram request failed: {0}")]
    Telegram(#[from] RequestError),

    #[cfg(feature = "bingo")]
    #[error(transparent)]
    Bingo(#[from] BingoError),
}

#[derive(Debug, Clone, PartialEq, Eq, BotCommands, IntoStaticStr)]
#[command(rename_rule = "lowercase")]
#[strum(serialize_all = "lowercase")]
pub enum Command {
    /// Display this text.
    #[command(aliases = ["h", "?"])]
    Help,
    /// Send a random comment
    Curse,
    /// Show the next F1 weekend schedule
    #[command(aliases = ["f1"])]
    Weekend,
    /// Show the next F1 qualifying schedule
    Quali,
    /// Show the next F1 race schedule
    Race,
    /// Show time until the next F1 session
    Countdown,
    /// Show the current F1 driver and constructor standings
    Standings,
    /// Predict the next F1 podium or show your pick: /predict [P1 P2 P3]
    #[command(parse_with = whole_argument)]
    Predict(String),
    /// Show this chat's F1 prediction standings
    Predictions,
    /// Show link stats for this chat: /stats [week|month|year|all]
    #[command(parse_with = whole_argument)]
    Stats(String),
    /// Get your Wrapped album, or stop or resume recording your messages and reactions: /wrapped album|optout|optin
    #[command(parse_with = whole_argument)]
    Wrapped(String),
    /// Reply to a message for Guenther's analysis: /analysis [your question]
    #[cfg(feature = "llm-captions")]
    #[command(parse_with = whole_argument)]
    Analysis(String),
    /// Get Guenther's notes on you in private, or delete them: /memory forget
    #[cfg(feature = "llm-captions")]
    #[command(parse_with = whole_argument)]
    Memory(String),
    /// Show bot health; admin chat only
    #[command(hide)]
    Status,
    /// Manage and play F1 bingo
    #[cfg(feature = "bingo")]
    #[command(parse_with = whole_argument)]
    Bingo(String),
    /// Delete media cache entries by link, platform, or `all` (admin chat only)
    #[command(parse_with = whole_argument, hide)]
    Purge(String),
    /// Show, edit, or revert Guenther's system prompts (admin chat only)
    #[cfg(feature = "llm-captions")]
    #[command(parse_with = whole_argument, hide)]
    Prompt(String),
}

/// Pass the whole argument text through, like the default parser.
///
/// The default parser calls `String::from_str` and converts its `Infallible`
/// error, which Rust 1.100 reports as `unreachable_code` inside the
/// `BotCommands` derive.
#[expect(
    clippy::unnecessary_wraps,
    reason = "BotCommands requires parsers to return a Result"
)]
const fn whole_argument(input: String) -> Result<(String,), ParseError> {
    Ok((input,))
}

/// Dependencies of the commands restricted to the admin chat.
#[derive(Debug, Clone, Copy)]
pub struct AdminContext<'a> {
    /// The `CHAT_ID` admin chat; `None` disables admin commands.
    pub chat_id: Option<ChatId>,
    pub handlers: &'a MediaHandlers,
    pub cache: &'a MediaCache,
    pub status: &'a BotStatus,
}

/// Everything commands borrow from the dispatcher.
#[derive(Clone, Copy)]
pub struct CommandContext<'a> {
    pub comments: &'a Comments,
    pub f1: &'a F1,
    pub media_posts: &'a MediaPosts,
    pub chat_messages: &'a ChatMessages,
    pub wrapped: &'a Wrapped,
    pub finale_post: &'a FinalePost,
    /// Guenther's stored verdicts, which `/wrapped refresh` deletes
    pub wrapped_verdicts: &'a VerdictStore,
    /// The Mini App's sticker and GIF cache, which `/wrapped refresh` clears
    pub wrapped_media: &'a MediaFiles,
    pub admin: AdminContext<'a>,
    /// In-character replies; `None` when `OpenRouter` is not configured.
    #[cfg(feature = "llm-captions")]
    pub replies: Option<&'a ReplyResponder>,
    /// Guenther's notes on the chats and their members
    #[cfg(feature = "llm-captions")]
    pub memory: &'a MemoryStore,
    #[cfg(feature = "bingo")]
    pub bingo_store: &'a BingoStore,
    #[cfg(feature = "bingo")]
    pub admin_cache: &'a AdminCache,
    #[cfg(feature = "bingo")]
    pub telegram_files: &'a TelegramFiles,
}

/// Whether `chat_id` is the configured admin chat.
pub fn is_admin_chat(chat_id: ChatId, admin_chat_id: Option<ChatId>) -> bool {
    admin_chat_id == Some(chat_id)
}

/// The personal sender of `message`, excluding anonymous admins and channels
/// whose placeholder `from` user is accompanied by `sender_chat`.
fn sender(message: &Message) -> Option<&User> {
    message
        .from
        .as_ref()
        .filter(|_| message.sender_chat.is_none())
}

/// Send `text` in Telegram-sized chunks without link previews.
async fn send_chunks(bot: &Bot, chat_id: ChatId, text: &str) -> ResponseResult<()> {
    for chunk in split_message(text) {
        bot.send_message(chat_id, chunk)
            .link_preview_options(NO_LINK_PREVIEW)
            .await?;
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RouteAction {
    HandleCommand(Command),
    HandleMessage,
    Ignore,
}

pub fn route_message(text: Option<&str>, bot_name: &str) -> RouteAction {
    let Some(text) = text else {
        return RouteAction::Ignore;
    };
    Command::parse(text, bot_name)
        .map_or_else(|_| RouteAction::HandleMessage, RouteAction::HandleCommand)
}

/// Reply to a parsed bot command.
///
/// Admin commands outside the admin chat are ignored without a reply.
///
/// # Errors
///
/// Returns an error if a Telegram request fails or a bingo command fails.
pub async fn answer(
    bot: &Bot,
    message: &Message,
    cmd: Command,
    context: CommandContext<'_>,
) -> Result<(), CommandError> {
    let CommandContext {
        comments,
        f1,
        media_posts,
        admin,
        #[cfg(feature = "llm-captions")]
        replies,
        #[cfg(feature = "bingo")]
        bingo_store,
        #[cfg(feature = "bingo")]
        admin_cache,
        #[cfg(feature = "bingo")]
        telegram_files,
        ..
    } = context;
    let chat_id = message.chat.id;
    match cmd {
        Command::Help => {
            bot.send_message(chat_id, Command::descriptions().to_string())
                .await?;
        }
        Command::Curse => {
            bot.send_message(chat_id, comments.build_caption()).await?;
        }
        Command::Weekend => {
            send_f1(
                bot,
                chat_id,
                "schedule",
                f1.schedule(ScheduleView::Weekend).await,
            )
            .await?;
        }
        Command::Quali => {
            send_f1(
                bot,
                chat_id,
                "schedule",
                f1.schedule(ScheduleView::Qualifying).await,
            )
            .await?;
        }
        Command::Race => {
            send_f1(
                bot,
                chat_id,
                "schedule",
                f1.schedule(ScheduleView::Race).await,
            )
            .await?;
        }
        Command::Countdown => send_f1(bot, chat_id, "schedule", f1.countdown().await).await?,
        Command::Standings => send_f1(bot, chat_id, "standings", f1.standings().await).await?,
        Command::Predict(input) => send_f1_predict(bot, message, f1, &input).await?,
        Command::Predictions => send_f1_predictions(bot, chat_id, f1).await?,
        Command::Stats(input) => send_link_stats(bot, chat_id, media_posts, &input).await?,
        Command::Wrapped(input) => answer_wrapped(bot, message, context, &input).await?,
        #[cfg(feature = "llm-captions")]
        Command::Analysis(question) => send_analysis(bot, message, replies, &question).await?,
        #[cfg(feature = "llm-captions")]
        Command::Memory(input) => {
            answer_memory(bot, message, admin.chat_id, context.memory, &input).await?;
        }
        Command::Status => {
            if !is_admin_chat(chat_id, admin.chat_id) {
                debug!("Ignoring /status outside the admin chat");
                return Ok(());
            }
            bot.send_message(chat_id, admin.status.report().await)
                .await?;
        }
        #[cfg(feature = "bingo")]
        Command::Bingo(input) => {
            answer_bingo(
                bot,
                message,
                bingo_store,
                admin_cache,
                telegram_files,
                &input,
            )
            .await?;
        }
        Command::Purge(input) => {
            if !is_admin_chat(chat_id, admin.chat_id) {
                debug!("Ignoring /purge outside the admin chat");
                return Ok(());
            }
            let reply = purge(&input, admin.handlers.links(), admin.cache)
                .await
                .unwrap_or_else(|err| err.to_string());
            bot.send_message(chat_id, reply).await?;
        }
        #[cfg(feature = "llm-captions")]
        Command::Prompt(input) => send_prompt(bot, chat_id, admin.chat_id, replies, &input).await?,
    }

    Ok(())
}

#[cfg(feature = "llm-captions")]
async fn send_analysis(
    bot: &Bot,
    message: &Message,
    replies: Option<&ReplyResponder>,
    question: &str,
) -> ResponseResult<()> {
    let Some(replies) = replies else {
        bot.send_message(
            message.chat.id,
            "Analysis needs OpenRouter, which is not configured.",
        )
        .await?;
        return Ok(());
    };
    let Some(analysis) = replies.analysis(message, question) else {
        bot.send_message(
            message.chat.id,
            "Usage: reply to a message with /analysis [your question]",
        )
        .await?;
        return Ok(());
    };
    replies.answer(bot, analysis);
    Ok(())
}

/// Answer `/prompt`, which only works in the admin chat.
#[cfg(feature = "llm-captions")]
async fn send_prompt(
    bot: &Bot,
    chat_id: ChatId,
    admin_chat_id: Option<ChatId>,
    replies: Option<&ReplyResponder>,
    input: &str,
) -> ResponseResult<()> {
    if !is_admin_chat(chat_id, admin_chat_id) {
        debug!("Ignoring /prompt outside the admin chat");
        return Ok(());
    }
    let Some(replies) = replies else {
        bot.send_message(
            chat_id,
            "The prompts need OpenRouter, which is not configured.",
        )
        .await?;
        return Ok(());
    };
    let reply = answer_prompt(input, replies.prompts(), Utc::now()).await;
    bot.send_message(chat_id, reply)
        .parse_mode(ParseMode::Html)
        .link_preview_options(NO_LINK_PREVIEW)
        .await?;
    Ok(())
}

async fn send_f1(
    bot: &Bot,
    chat_id: ChatId,
    label: &str,
    result: Result<String, F1Error>,
) -> ResponseResult<()> {
    let message = result.unwrap_or_else(|err| {
        warn!(error = %ErrorChain(&err), label, "Failed to load F1 data");
        format!("Failed to load F1 {label}: {err}")
    });
    bot.send_message(chat_id, message).await?;
    Ok(())
}

async fn send_f1_predict(bot: &Bot, message: &Message, f1: &F1, input: &str) -> ResponseResult<()> {
    let chat_id = message.chat.id;
    let reply = match PredictionUser::from_message(message) {
        Ok(Some(user)) => f1
            .predict(chat_id, &user, input, Utc::now())
            .await
            .unwrap_or_else(|err| {
                warn!(error = %ErrorChain(&err), "Failed to handle race prediction");
                format!("Failed to handle race prediction: {err}")
            }),
        Ok(None) => "Race predictions can only be submitted by a user account.".to_owned(),
        Err(err) => {
            warn!(error = %ErrorChain(&err), "Failed to identify prediction sender");
            format!("Failed to handle race prediction: {err}")
        }
    };
    bot.send_message(chat_id, reply).await?;
    Ok(())
}

async fn send_f1_predictions(bot: &Bot, chat_id: ChatId, f1: &F1) -> ResponseResult<()> {
    let chunks = f1
        .predictions(chat_id, Utc::now())
        .await
        .unwrap_or_else(|err| {
            warn!(error = %ErrorChain(&err), "Failed to load race predictions");
            vec![format!("Failed to load race predictions: {err}")]
        });
    for chunk in chunks {
        bot.send_message(chat_id, chunk).await?;
    }
    Ok(())
}

async fn send_link_stats(
    bot: &Bot,
    chat_id: ChatId,
    media_posts: &MediaPosts,
    input: &str,
) -> ResponseResult<()> {
    let message = match StatsPeriod::from_argument(input) {
        Ok(period) => match media_posts.stats(chat_id, period, Utc::now()).await {
            Ok(stats) => stats.to_string(),
            Err(err) => {
                warn!(error = %ErrorChain(&err), "Failed to load link stats");
                format!("Failed to load link stats: {err}")
            }
        },
        Err(_) => "Usage: /stats [week|month|year|all]".to_owned(),
    };

    bot.send_message(chat_id, message)
        .link_preview_options(NO_LINK_PREVIEW)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::assert_matches;

    #[test]
    fn routes_commands_plain_messages_and_missing_text() {
        assert_matches!(
            route_message(Some("/help"), "guenther_bot"),
            RouteAction::HandleCommand(Command::Help)
        );
        assert_eq!(
            route_message(Some("hello"), "guenther_bot"),
            RouteAction::HandleMessage
        );
        assert_eq!(route_message(None, "guenther_bot"), RouteAction::Ignore);
    }

    #[cfg(feature = "llm-captions")]
    #[test]
    fn prompt_keeps_the_line_breaks_of_its_argument() {
        assert_eq!(
            route_message(
                Some("/prompt persona set Line one\nLine two"),
                "guenther_bot"
            ),
            RouteAction::HandleCommand(Command::Prompt(
                "persona set Line one\nLine two".to_owned()
            ))
        );
    }

    #[test]
    fn admin_commands_are_hidden_from_help() {
        let descriptions = Command::descriptions().to_string();
        assert!(!descriptions.contains("purge"));
        assert!(!descriptions.contains("status"));
        #[cfg(feature = "llm-captions")]
        assert!(!descriptions.contains("prompt"));
    }
}
