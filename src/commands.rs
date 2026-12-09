#[cfg(feature = "bingo")]
use crate::{
    bingo::{AdminCache, BingoError, BingoStore, answer_bingo},
    telegram_file::TelegramFiles,
};
use crate::{
    cache::MediaCache,
    chat_messages::{ChatMessages, is_recorded_chat},
    comments::Comments,
    f1::{F1, PredictionUser, ScheduleView},
    handler::MediaHandlers,
    media_posts::{MediaPosts, StatsPeriod},
    purge::purge,
    status::BotStatus,
    telemetry::ErrorChain,
    utils::{NO_LINK_PREVIEW, split_first_word, split_message},
    wrapped::{FinalePost, Wrapped, WrappedReport, album},
};
#[cfg(feature = "llm-captions")]
use crate::{handler::ReplyResponder, prompt_store::answer_prompt};
use chrono::{DateTime, Utc};
use strum::{EnumString, IntoStaticStr};
#[cfg(feature = "llm-captions")]
use teloxide::types::ParseMode;
use teloxide::{
    RequestError,
    prelude::*,
    types::{InputFile, InputMedia, InputMediaPhoto, ReplyParameters},
    utils::command::{BotCommands, ParseError},
};
use thiserror::Error;
use tracing::{debug, warn};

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
    #[command()]
    Curse,
    /// Show the next F1 weekend schedule
    #[command(aliases = ["f1"])]
    Weekend,
    /// Show the next F1 qualifying schedule
    #[command()]
    Quali,
    /// Show the next F1 race schedule
    #[command()]
    Race,
    /// Show time until the next F1 session
    #[command()]
    Countdown,
    /// Show the current F1 driver and constructor standings
    #[command()]
    Standings,
    /// Predict the next F1 podium or show your pick: /predict [P1 P2 P3]
    #[command(parse_with = whole_argument)]
    Predict(String),
    /// Show this chat's F1 prediction standings
    #[command()]
    Predictions,
    /// Show link stats for this chat: /stats [week|month|year|all]
    #[command(parse_with = whole_argument)]
    Stats(String),
    /// Get your Wrapped album, or stop or resume recording your messages and reactions for Wrapped: /wrapped album|optout|optin
    #[command(parse_with = whole_argument)]
    Wrapped(String),
    /// Reply to a message for Guenther's analysis: /analysis [your question]
    #[cfg(feature = "llm-captions")]
    #[command(parse_with = whole_argument)]
    Analysis(String),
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
    pub admin: AdminContext<'a>,
    /// In-character replies; `None` when `OpenRouter` is not configured.
    #[cfg(feature = "llm-captions")]
    pub replies: Option<&'a ReplyResponder>,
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
        chat_messages: _,
        wrapped: _,
        finale_post: _,
        admin,
        #[cfg(feature = "llm-captions")]
        replies,
        #[cfg(feature = "bingo")]
        bingo_store,
        #[cfg(feature = "bingo")]
        admin_cache,
        #[cfg(feature = "bingo")]
        telegram_files,
    } = context;
    let chat_id = message.chat.id;
    match cmd {
        Command::Help => {
            bot.send_message(chat_id, Command::descriptions().to_string())
                .await?
        }
        Command::Curse => {
            let comment = comments.build_caption();
            bot.send_message(chat_id, comment).await?
        }
        Command::Weekend => send_f1_schedule(bot, chat_id, ScheduleView::Weekend, f1).await?,
        Command::Quali => send_f1_schedule(bot, chat_id, ScheduleView::Qualifying, f1).await?,
        Command::Race => send_f1_schedule(bot, chat_id, ScheduleView::Race, f1).await?,
        Command::Countdown => send_f1_countdown(bot, chat_id, f1).await?,
        Command::Standings => send_f1_standings(bot, chat_id, f1).await?,
        Command::Predict(input) => send_f1_predict(bot, message, f1, &input).await?,
        Command::Predictions => {
            send_f1_predictions(bot, chat_id, f1).await?;
            return Ok(());
        }
        Command::Stats(input) => send_link_stats(bot, chat_id, media_posts, &input).await?,
        Command::Wrapped(input) => return Ok(answer_wrapped(bot, message, context, &input).await?),
        #[cfg(feature = "llm-captions")]
        Command::Analysis(question) => {
            let Some(replies) = replies else {
                bot.send_message(
                    chat_id,
                    "Analysis needs OpenRouter, which is not configured.",
                )
                .await?;
                return Ok(());
            };
            let Some(analysis) = replies.analysis(message, &question) else {
                bot.send_message(
                    chat_id,
                    "Usage: reply to a message with /analysis [your question]",
                )
                .await?;
                return Ok(());
            };
            replies.answer(bot, analysis);
            return Ok(());
        }
        Command::Status => {
            if !is_admin_chat(chat_id, admin.chat_id) {
                debug!("Ignoring /status outside the admin chat");
                return Ok(());
            }
            bot.send_message(chat_id, admin.status.report().await)
                .await?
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
            return Ok(());
        }
        Command::Purge(input) => {
            if !is_admin_chat(chat_id, admin.chat_id) {
                debug!("Ignoring /purge outside the admin chat");
                return Ok(());
            }
            let reply = purge(&input, admin.handlers.links(), admin.cache)
                .await
                .unwrap_or_else(|err| err.to_string());
            bot.send_message(chat_id, reply).await?
        }
        #[cfg(feature = "llm-captions")]
        Command::Prompt(input) => {
            send_prompt(bot, chat_id, admin.chat_id, replies, &input).await?;
            return Ok(());
        }
    };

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

async fn send_f1_schedule(
    bot: &Bot,
    chat_id: ChatId,
    view: ScheduleView,
    f1: &F1,
) -> ResponseResult<Message> {
    let message = f1
        .schedule(view)
        .await
        .unwrap_or_else(|e| format!("Failed to load F1 schedule: {e}"));

    bot.send_message(chat_id, message).await
}

async fn send_f1_countdown(bot: &Bot, chat_id: ChatId, f1: &F1) -> ResponseResult<Message> {
    let message = f1
        .countdown()
        .await
        .unwrap_or_else(|e| format!("Failed to load F1 schedule: {e}"));

    bot.send_message(chat_id, message).await
}

async fn send_f1_standings(bot: &Bot, chat_id: ChatId, f1: &F1) -> ResponseResult<Message> {
    let message = f1
        .standings()
        .await
        .unwrap_or_else(|e| format!("Failed to load F1 standings: {e}"));

    bot.send_message(chat_id, message).await
}

async fn send_f1_predict(
    bot: &Bot,
    message: &Message,
    f1: &F1,
    input: &str,
) -> ResponseResult<Message> {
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
    bot.send_message(chat_id, reply).await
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
) -> ResponseResult<Message> {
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
        .await
}

/// Answer `/wrapped optout|optin`, `/wrapped album [season]`, or
/// `/wrapped preview [season]` and `/wrapped post`, which only work in the
/// admin chat.
async fn answer_wrapped(
    bot: &Bot,
    message: &Message,
    context: CommandContext<'_>,
    input: &str,
) -> ResponseResult<()> {
    let (argument, season) = split_first_word(input);
    if argument.eq_ignore_ascii_case("album") {
        return send_wrapped_album(bot, message, context, season).await;
    }
    let is_preview = argument.eq_ignore_ascii_case("preview");
    let is_post = argument.eq_ignore_ascii_case("post");
    if !is_preview && !is_post {
        send_wrapped_setting(bot, message, context.chat_messages, input).await?;
        return Ok(());
    }
    let chat_id = message.chat.id;
    if !is_admin_chat(chat_id, context.admin.chat_id) {
        debug!(
            argument,
            "Ignoring an admin /wrapped command outside the admin chat"
        );
        return Ok(());
    }
    if is_post {
        return send_wrapped_post(bot, chat_id, context).await;
    }
    let preview = wrapped_preview(context.f1, context.wrapped, season, Utc::now()).await;
    for chunk in split_message(&preview) {
        bot.send_message(chat_id, chunk)
            .link_preview_options(NO_LINK_PREVIEW)
            .await?;
    }
    Ok(())
}

/// Answer `/wrapped post` with the season finale post for the current season,
/// for trying the button before the finale. It is not recorded, so the group
/// still gets its own post after the finale.
async fn send_wrapped_post(
    bot: &Bot,
    chat_id: ChatId,
    context: CommandContext<'_>,
) -> ResponseResult<()> {
    let year = match context.wrapped.current_year(Utc::now()) {
        Ok(year) => year,
        Err(err) => {
            warn!(error = %ErrorChain(&err), "Failed to get the current Wrapped season");
            bot.send_message(chat_id, format!("Failed to get the current season: {err}"))
                .await?;
            return Ok(());
        }
    };
    context.finale_post.send(bot, chat_id, year).await?;
    Ok(())
}

/// Describe `/wrapped preview [season]` with the season's report for the chat
/// with the most recorded messages; the season defaults to the current year.
async fn wrapped_preview(f1: &F1, wrapped: &Wrapped, input: &str, now: DateTime<Utc>) -> String {
    let Some(year) = wrapped_season(wrapped, input, now) else {
        return "Usage: /wrapped preview [season]".to_owned();
    };
    match busiest_chat_report(f1, wrapped, year, now).await {
        Ok(report) => wrapped.preview(&report),
        Err(reply) => reply,
    }
}

/// The `[season]` argument of a `/wrapped` command; the current year when
/// it is empty.
fn wrapped_season(wrapped: &Wrapped, input: &str, now: DateTime<Utc>) -> Option<u32> {
    match input.trim() {
        "" => wrapped.current_year(now).ok(),
        raw => raw.parse().ok(),
    }
}

/// The `year` report of the chat with the most recorded messages, or a reply
/// saying why there is none.
async fn busiest_chat_report(
    f1: &F1,
    wrapped: &Wrapped,
    year: u32,
    now: DateTime<Utc>,
) -> Result<WrappedReport, String> {
    let races = f1.season_races(year).await.map_err(|err| {
        warn!(error = %ErrorChain(&err), year, "Failed to load the season schedule");
        format!("Failed to load the {year} F1 schedule: {err}")
    })?;
    match wrapped.busiest_chat_report(f1, year, &races, now).await {
        Ok(Some(report)) => Ok(report),
        Ok(None) => Err(format!("No messages recorded in the {year} season.")),
        Err(err) => {
            warn!(error = %ErrorChain(&err), year, "Failed to compute Wrapped");
            Err(format!("Failed to compute Wrapped: {err}"))
        }
    }
}

/// Answer `/wrapped album [season]` with the sender's album, or the reason
/// they get none.
///
/// The album names other members, so it is only sent in the Wrapped chat
/// itself or in a private chat with the bot.
async fn send_wrapped_album(
    bot: &Bot,
    message: &Message,
    context: CommandContext<'_>,
    input: &str,
) -> ResponseResult<()> {
    let reply_to = ReplyParameters::new(message.id);
    let chat_id = message.chat.id;
    let album = match wrapped_album(message, context, input, Utc::now()).await {
        Ok(album) => album,
        Err(reply) => {
            bot.send_message(chat_id, reply)
                .reply_parameters(reply_to)
                .await?;
            return Ok(());
        }
    };
    let mut photos: Vec<InputFile> = album
        .slides
        .into_iter()
        .zip(1_u32..)
        .map(|(png, number)| InputFile::memory(png).file_name(format!("wrapped-{number}.png")))
        .collect();
    // A media group needs at least two items; the short summary is one slide.
    if photos.len() == 1
        && let Some(photo) = photos.pop()
    {
        bot.send_photo(chat_id, photo)
            .caption(album.caption)
            .reply_parameters(reply_to)
            .await?;
        return Ok(());
    }
    let mut caption = Some(album.caption);
    let media = photos.into_iter().map(|photo| {
        let photo = InputMediaPhoto::new(photo);
        InputMedia::Photo(match caption.take() {
            Some(caption) => photo.caption(caption),
            None => photo,
        })
    });
    bot.send_media_group(chat_id, media)
        .reply_parameters(reply_to)
        .await?;
    Ok(())
}

/// The album of the sender of `message` for the `[season]` in `input`, or a
/// reply saying why there is none.
async fn wrapped_album(
    message: &Message,
    context: CommandContext<'_>,
    input: &str,
    now: DateTime<Utc>,
) -> Result<album::Album, String> {
    // Anonymous admins and channels send with a placeholder `from` user.
    let user_id = message
        .from
        .as_ref()
        .filter(|_| message.sender_chat.is_none())
        .and_then(|user| i64::try_from(user.id.0).ok())
        .ok_or("Send /wrapped album from your own account.")?;
    let year =
        wrapped_season(context.wrapped, input, now).ok_or("Usage: /wrapped album [season]")?;
    let report = busiest_chat_report(context.f1, context.wrapped, year, now).await?;
    if !message.chat.is_private() && message.chat.id.0 != report.chat_id {
        return Err(
            "Wrapped albums are sent in the Wrapped chat or in a private chat with me.".to_owned(),
        );
    }
    let rendered = tokio::task::spawn_blocking(move || {
        let person = report
            .people
            .iter()
            .find(|person| person.user_id == user_id)?;
        Some(album::render(&report, person))
    })
    .await;
    match rendered {
        Ok(Some(Ok(album))) => Ok(album),
        Ok(None) => Err(format!(
            "Nothing of yours was recorded in the {year} season."
        )),
        Ok(Some(Err(err))) => {
            warn!(error = %ErrorChain(&err), "Failed to render a Wrapped album");
            Err("Failed to render your Wrapped album.".to_owned())
        }
        Err(err) => {
            warn!(error = %ErrorChain(&err), "Wrapped album rendering stopped");
            Err("Failed to render your Wrapped album.".to_owned())
        }
    }
}

/// `/wrapped` arguments that change whether the sender is recorded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, EnumString)]
#[strum(serialize_all = "lowercase", ascii_case_insensitive)]
enum WrappedSetting {
    OptOut,
    OptIn,
}

/// Answer `/wrapped` with a reply to the command.
async fn send_wrapped_setting(
    bot: &Bot,
    message: &Message,
    chat_messages: &ChatMessages,
    input: &str,
) -> ResponseResult<Message> {
    let reply = wrapped_setting_reply(message, chat_messages, input).await;
    bot.send_message(message.chat.id, reply)
        .reply_parameters(ReplyParameters::new(message.id))
        .await
}

/// Apply `/wrapped optout` or `/wrapped optin` for the sender of `message`
/// in its chat, and describe the outcome.
async fn wrapped_setting_reply(
    message: &Message,
    chat_messages: &ChatMessages,
    input: &str,
) -> &'static str {
    let Ok(setting) = input.trim().parse::<WrappedSetting>() else {
        return "Usage: /wrapped album|optout|optin";
    };
    if !is_recorded_chat(&message.chat) {
        return "Wrapped only records group chats.";
    }
    // A forward carries the forwarder as `from`, who did not send the command.
    if message.forward_origin().is_some() {
        return "Send /wrapped yourself instead of forwarding it.";
    }
    // Anonymous admins and channels send with a placeholder `from` user.
    let Some(user) = message
        .from
        .as_ref()
        .filter(|_| message.sender_chat.is_none())
    else {
        return "Send /wrapped from your own account.";
    };
    let chat_id = message.chat.id;
    let (updated, reply) = match setting {
        WrappedSetting::OptOut => (
            chat_messages.opt_out(chat_id, user.id, message.id).await,
            "Opted out of Wrapped here. Your recorded messages and reactions in this chat are deleted.",
        ),
        WrappedSetting::OptIn => (
            chat_messages
                .opt_in(chat_id, user.id, message.date, message.id)
                .await,
            "Opted back into Wrapped here.",
        ),
    };
    if let Err(err) = updated {
        warn!(error = %ErrorChain(&err), ?setting, "Failed to update the Wrapped setting");
        return "Failed to update your Wrapped setting.";
    }
    reply
}

#[cfg(test)]
mod tests {
    use super::*;
    use claims::assert_ok;
    use serde_json::json;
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

    #[tokio::test]
    async fn forwarded_wrapped_commands_change_nothing() {
        let chat_messages =
            ChatMessages::new(assert_ok!(crate::db::connect("sqlite::memory:").await));
        let message = |message_id: i32, content: serde_json::Value| -> Message {
            let mut value = json!({
                "message_id": message_id,
                "date": 1_763_035_200,
                "chat": { "id": -100, "type": "supergroup", "title": "Group" },
                "from": { "id": 7, "is_bot": false, "first_name": "Alice" },
            });
            if let (Some(base), serde_json::Value::Object(content)) =
                (value.as_object_mut(), content)
            {
                base.extend(content);
            }
            assert_ok!(serde_json::from_value(value))
        };
        let forwarded = message(
            1,
            json!({
                "text": "/wrapped optout",
                "forward_origin": {
                    "type": "user",
                    "date": 1_763_035_100,
                    "sender_user": { "id": 7, "is_bot": false, "first_name": "Alice" },
                },
            }),
        );

        let reply = wrapped_setting_reply(&forwarded, &chat_messages, "optout").await;

        assert_eq!(reply, "Send /wrapped yourself instead of forwarding it.");
        let next = message(2, json!({ "text": "still here" }));
        assert!(assert_ok!(chat_messages.record_message(&next).await));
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
