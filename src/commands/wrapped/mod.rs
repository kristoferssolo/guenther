//! `/wrapped`: recording opt-outs and the admin commands.

use crate::commands::{
    CommandContext, is_admin_chat, sender,
    wrapped::admin::{WrappedAdminCommand, answer as answer_admin},
};
use chrono::{DateTime, Utc};
use guenther_chat_messages::{ChatMessages, is_recorded_chat};
use guenther_core::{telemetry::ErrorChain, utils::split_first_word};
use guenther_f1::{F1, ScheduledRace};
use guenther_wrapped::{Wrapped, WrappedReport};
use strum::EnumString;
use teloxide::{prelude::*, types::ReplyParameters};
use tracing::warn;

mod admin;

/// Answer `/wrapped optout|optin`, or one of the [`WrappedAdminCommand`]s,
/// which only work in the admin chat.
pub async fn answer_wrapped(
    bot: &Bot,
    message: &Message,
    context: CommandContext<'_>,
    input: &str,
) -> ResponseResult<()> {
    let (argument, rest) = split_first_word(input);
    let Ok(command) = argument.parse::<WrappedAdminCommand>() else {
        let usage = if is_admin_chat(message.chat.id, context.admin.chat_id) {
            USAGE_ADMIN
        } else {
            USAGE
        };
        let reply = wrapped_setting_reply(message, context.chat_messages, input, usage).await;
        bot.send_message(message.chat.id, reply)
            .reply_parameters(ReplyParameters::new(message.id))
            .await?;
        return Ok(());
    };
    answer_admin(bot, message.chat.id, command, rest, context).await
}

const USAGE: &str = "Usage: /wrapped optout|optin";
const USAGE_ADMIN: &str = "Usage: /wrapped optout | optin\nAdmin: /wrapped preview [season] | post [group] | refresh [season]";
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

/// `/wrapped` arguments that change whether the sender is recorded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, EnumString)]
#[strum(serialize_all = "lowercase", ascii_case_insensitive)]
enum WrappedSetting {
    OptOut,
    OptIn,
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
    let Some(user) = sender(message) else {
        return "Send /wrapped from your own account.";
    };
    let chat_id = message.chat.id;
    let (updated, reply) = match setting {
        WrappedSetting::OptOut => (
            chat_messages.opt_out(chat_id, user.id, message.id).await,
            "Opted out of Wrapped here. Your recorded messages and reactions in this chat are deleted, and so are Guenther's notes on you.",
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
