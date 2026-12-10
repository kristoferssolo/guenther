//! `/wrapped`: Wrapped albums, recording opt-outs, and the admin commands.

use crate::commands::{CommandContext, is_admin_chat, wrapped::admin::WrappedAdminCommand};
use axum::body::Bytes;
use chrono::{DateTime, Utc};
use guenther_chat_messages::{ChatMessages, is_recorded_chat};
use guenther_core::{telemetry::ErrorChain, utils::split_first_word};
use guenther_f1::{F1, ScheduledRace};
use guenther_mini_app::MediaFiles;
use guenther_wrapped::{Seat, TopFile, Wrapped, WrappedReport, album};
use strum::EnumString;
use teloxide::{
    prelude::*,
    types::{InputFile, InputMedia, InputMediaPhoto, ReplyParameters},
};
use tracing::warn;

mod admin;

/// Answer `/wrapped optout|optin` and `/wrapped album [season]`, or one of
/// the [`WrappedAdminCommand`]s, which only work in the admin chat.
pub(super) async fn answer_wrapped(
    bot: &Bot,
    message: &Message,
    context: CommandContext<'_>,
    input: &str,
) -> ResponseResult<()> {
    let (argument, rest) = split_first_word(input);
    if argument.eq_ignore_ascii_case("album") {
        return send_wrapped_album(bot, message, context, rest).await;
    }
    let Some(command) = WrappedAdminCommand::parse(argument, rest) else {
        let usage = if is_admin_chat(message.chat.id, context.admin.chat_id) {
            USAGE_ADMIN
        } else {
            USAGE
        };
        send_wrapped_setting(bot, message, context.chat_messages, input, usage).await?;
        return Ok(());
    };
    admin::answer(bot, message.chat.id, command, context).await
}

const USAGE: &str = "Usage: /wrapped album|optout|optin";
const USAGE_ADMIN: &str = "Usage: /wrapped album [season] | optout | optin\nAdmin: /wrapped preview [season] | post [group] | refresh [season]";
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
    let races = season_races(f1, year).await?;
    match wrapped.busiest_chat_report(f1, year, &races, now).await {
        Ok(Some(report)) => Ok(report),
        Ok(None) => Err(no_messages(year)),
        Err(err) => {
            warn!(error = %ErrorChain(&err), year, "Failed to compute Wrapped");
            Err(format!("Failed to compute Wrapped: {err}"))
        }
    }
}

/// The `year` F1 schedule, or a reply saying why it is missing
async fn season_races(f1: &F1, year: u32) -> Result<Vec<ScheduledRace>, String> {
    f1.season_races(year).await.map_err(|err| {
        warn!(error = %ErrorChain(&err), year, "Failed to load the season schedule");
        format!("Failed to load the {year} F1 schedule: {err}")
    })
}

fn no_messages(year: u32) -> String {
    format!("No messages recorded in the {year} season.")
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
    let (sticker, gif) = match report
        .people
        .iter()
        .find(|person| person.user_id == user_id)
        .map(|person| &person.seat)
    {
        Some(Seat::Race(stats)) => {
            let media = context.wrapped_media;
            tokio::join!(
                still(media, stats.top_sticker.as_ref()),
                still(media, stats.top_gif.as_ref()),
            )
        }
        _ => (None, None),
    };
    let rendered = tokio::task::spawn_blocking(move || {
        let person = report
            .people
            .iter()
            .find(|person| person.user_id == user_id)?;
        let pit_wall = album::PitWall::decode(sticker.as_deref(), gif.as_deref());
        Some(album::render(&report, person, &pit_wall))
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

/// The PNG still of `file` for the album's Pit wall, or `None` when it has
/// none, such as an animated (TGS) sticker.
async fn still(media: &MediaFiles, file: Option<&TopFile>) -> Option<Bytes> {
    let file = file?;
    media
        .still(file)
        .await
        .inspect_err(|err| warn!(error = %ErrorChain(err), id = file.id, "No Pit wall still"))
        .ok()
        .map(|still| still.bytes)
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
    usage: &'static str,
) -> ResponseResult<Message> {
    let reply = wrapped_setting_reply(message, chat_messages, input, usage).await;
    bot.send_message(message.chat.id, reply)
        .reply_parameters(ReplyParameters::new(message.id))
        .await
}

/// Apply `/wrapped optout` or `/wrapped optin` for the sender of `message`
/// in its chat, and describe the outcome; `usage` for any other `input`.
async fn wrapped_setting_reply(
    message: &Message,
    chat_messages: &ChatMessages,
    input: &str,
    usage: &'static str,
) -> &'static str {
    let Ok(setting) = input.trim().parse::<WrappedSetting>() else {
        return usage;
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
    use guenther_core::db;
    use serde_json::json;

    #[tokio::test]
    async fn forwarded_wrapped_commands_change_nothing() {
        let chat_messages = ChatMessages::new(assert_ok!(db::connect("sqlite::memory:").await));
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

        let reply = wrapped_setting_reply(&forwarded, &chat_messages, "optout", USAGE).await;

        assert_eq!(reply, "Send /wrapped yourself instead of forwarding it.");
        let next = message(2, json!({ "text": "still here" }));
        assert!(assert_ok!(chat_messages.record_message(&next).await));
    }
}
