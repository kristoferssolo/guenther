//! `/wrapped` commands that only work in the admin chat: `preview`, `post`,
//! and `refresh`.

use crate::commands::{
    CommandContext, is_admin_chat,
    wrapped::{busiest_chat_report, no_messages, season_races, wrapped_season},
};
use chrono::{DateTime, Utc};
use guenther_core::{
    telemetry::ErrorChain,
    utils::{NO_LINK_PREVIEW, split_message},
};
use guenther_f1::F1;
use guenther_mini_app::MediaFiles;
use guenther_wrapped::{FinalePost, VerdictStore, Wrapped};
use teloxide::prelude::*;
use tracing::{debug, info, warn};
use url::Url;

/// Answer `command`, sent in `chat_id`, with what `context` provides, unless
/// that is not the admin chat.
pub(super) async fn answer(
    bot: &Bot,
    chat_id: ChatId,
    command: WrappedAdminCommand<'_>,
    context: CommandContext<'_>,
) -> ResponseResult<()> {
    let admin = WrappedAdmin {
        chat_id: context.admin.chat_id,
        f1: context.f1,
        wrapped: context.wrapped,
        finale_post: context.finale_post,
        verdicts: context.wrapped_verdicts,
        media: context.wrapped_media,
    };
    answer_wrapped_admin(bot, chat_id, command, admin, Utc::now()).await
}

const USAGE_POST: &str = "Usage: /wrapped post [group]";
const USAGE_REFRESH: &str = "Usage: /wrapped refresh [season]";

/// `/wrapped` commands that only work in the admin chat
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum WrappedAdminCommand<'a> {
    /// `/wrapped preview [season]`
    Preview { season: &'a str },
    /// `/wrapped post [group]`; `target` is the argument after `post`
    Post { target: &'a str },
    /// `/wrapped refresh [season]`
    Refresh { season: &'a str },
}

impl<'a> WrappedAdminCommand<'a> {
    /// The command named by the first `/wrapped` word `argument`, with the
    /// `rest` of the input as its argument.
    pub(super) fn parse(argument: &str, rest: &'a str) -> Option<Self> {
        let rest = rest.trim();
        if argument.eq_ignore_ascii_case("preview") {
            Some(Self::Preview { season: rest })
        } else if argument.eq_ignore_ascii_case("post") {
            Some(Self::Post { target: rest })
        } else if argument.eq_ignore_ascii_case("refresh") {
            Some(Self::Refresh { season: rest })
        } else {
            None
        }
    }
}

/// What the admin `/wrapped` commands use
#[derive(Debug, Clone, Copy)]
struct WrappedAdmin<'a> {
    /// The `CHAT_ID` admin chat; `None` disables the commands
    chat_id: Option<ChatId>,
    f1: &'a F1,
    wrapped: &'a Wrapped,
    finale_post: &'a FinalePost,
    verdicts: &'a VerdictStore,
    media: &'a MediaFiles,
}

/// Answer `command`, sent in `chat_id`, unless that is not the admin chat
async fn answer_wrapped_admin(
    bot: &Bot,
    chat_id: ChatId,
    command: WrappedAdminCommand<'_>,
    admin: WrappedAdmin<'_>,
    now: DateTime<Utc>,
) -> ResponseResult<()> {
    if !is_admin_chat(chat_id, admin.chat_id) {
        debug!(
            ?command,
            "Ignoring an admin /wrapped command outside the admin chat"
        );
        return Ok(());
    }
    let reply = match command {
        WrappedAdminCommand::Preview { season } => {
            wrapped_preview(admin.f1, admin.wrapped, season, now).await
        }
        WrappedAdminCommand::Post { target: "" } => {
            return send_wrapped_post(bot, chat_id, admin, now).await;
        }
        WrappedAdminCommand::Post { target } if target.eq_ignore_ascii_case("group") => {
            post_wrapped_to_group(bot, admin, now).await
        }
        WrappedAdminCommand::Post { .. } => USAGE_POST.to_owned(),
        WrappedAdminCommand::Refresh { season } => refresh_wrapped(admin, season, now).await,
    };
    for chunk in split_message(&reply) {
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
    admin: WrappedAdmin<'_>,
    now: DateTime<Utc>,
) -> ResponseResult<()> {
    let year = match admin.wrapped.current_year(now) {
        Ok(year) => year,
        Err(err) => {
            warn!(error = %ErrorChain(&err), "Failed to get the current Wrapped season");
            bot.send_message(chat_id, format!("Failed to get the current season: {err}"))
                .await?;
            return Ok(());
        }
    };
    admin.finale_post.send(bot, chat_id, year).await?;
    Ok(())
}

/// Send the current season's finale post to the Wrapped chat, without
/// recording it, and describe where it went.
async fn post_wrapped_to_group(bot: &Bot, admin: WrappedAdmin<'_>, now: DateTime<Utc>) -> String {
    let year = match admin.wrapped.current_year(now) {
        Ok(year) => year,
        Err(err) => {
            warn!(error = %ErrorChain(&err), "Failed to get the current Wrapped season");
            return format!("Failed to get the current season: {err}");
        }
    };
    let chat_id = match wrapped_chat(admin.f1, admin.wrapped, year, now).await {
        Ok(chat_id) => chat_id,
        Err(reply) => return reply,
    };
    match admin.finale_post.send(bot, chat_id, year).await {
        Ok(sent) => posted_reply(year, chat_id, sent.chat.title(), sent.url().as_ref()),
        Err(err) => {
            warn!(error = %ErrorChain(&err), chat_id = chat_id.0, "Failed to send the Wrapped post");
            format!("Failed to send the Wrapped post to chat {chat_id}: {err}")
        }
    }
}

/// Where `/wrapped post group` sent the `year` post: the chat's `title` and
/// the message `link`, when Telegram has them.
fn posted_reply(year: u32, chat_id: ChatId, title: Option<&str>, link: Option<&Url>) -> String {
    match (title, link) {
        (Some(title), Some(link)) => {
            format!("Sent the {year} Wrapped post to \"{title}\", chat {chat_id}: {link}")
        }
        (None, Some(link)) => format!("Sent the {year} Wrapped post to chat {chat_id}: {link}"),
        (Some(title), None) => {
            format!("Sent the {year} Wrapped post to \"{title}\", chat {chat_id}.")
        }
        (None, None) => format!("Sent the {year} Wrapped post to chat {chat_id}."),
    }
}

/// Answer `/wrapped refresh [season]`: delete the Wrapped chat's verdicts on
/// the season, so they are written again from the current stats, and clear
/// the media cache; describe what was cleared.
async fn refresh_wrapped(admin: WrappedAdmin<'_>, input: &str, now: DateTime<Utc>) -> String {
    let Some(year) = wrapped_season(admin.wrapped, input, now) else {
        return USAGE_REFRESH.to_owned();
    };
    let chat_id = match wrapped_chat(admin.f1, admin.wrapped, year, now).await {
        Ok(chat_id) => chat_id,
        Err(reply) => return reply,
    };
    let verdicts = match admin.verdicts.delete_season(chat_id.0, year).await {
        Ok(deleted) => deleted,
        Err(err) => {
            warn!(error = %ErrorChain(&err), year, "Failed to delete the Wrapped verdicts");
            return format!("Failed to delete stored {year} verdicts: {err}");
        }
    };
    let media = admin.media.clear();
    info!(
        chat_id = chat_id.0,
        year, verdicts, media, "Refreshed Wrapped"
    );
    format!(
        "Cleared stored {year} verdicts for chat {chat_id} and the sticker and GIF cache. Verdicts deleted: {verdicts}. Cached files cleared: {media}."
    )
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

/// The Wrapped chat of the `year` season, the chat with the most recorded
/// messages, which also gets the finale post; or a reply saying why there is
/// none.
async fn wrapped_chat(
    f1: &F1,
    wrapped: &Wrapped,
    year: u32,
    now: DateTime<Utc>,
) -> Result<ChatId, String> {
    let races = season_races(f1, year).await?;
    let busiest = match wrapped.season(year, &races, now) {
        Ok(season) => wrapped.busiest_chat(&season).await,
        Err(err) => Err(err),
    };
    match busiest {
        Ok(Some(chat_id)) => Ok(chat_id),
        Ok(None) => Err(no_messages(year)),
        Err(err) => {
            warn!(error = %ErrorChain(&err), year, "Failed to find the Wrapped chat");
            Err(format!("Failed to find the Wrapped chat: {err}"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use claims::{assert_ok, assert_some};
    use guenther_chat_messages::StoredMedia;
    use guenther_core::{
        config::{DEFAULT_STORED_MEDIA_DIR, F1Config, FfmpegConfig},
        db,
        ffmpeg::Ffmpeg,
        telegram_file::TelegramFiles,
    };
    use guenther_wrapped::VerdictKey;
    use jiff::tz::TimeZone;
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn admin_wrapped_commands_do_nothing_outside_the_admin_chat() {
        let pool = assert_ok!(db::connect("sqlite::memory:").await);
        let f1 = assert_ok!(F1::new(F1Config::default(), pool.clone()));
        let wrapped = assert_ok!(Wrapped::new(pool.clone(), TimeZone::UTC));
        let finale_post = assert_ok!(FinalePost::new(pool.clone(), "guenther_bot", "wrapped"));
        let verdicts = VerdictStore::new(pool);
        let key = VerdictKey {
            chat_id: -100,
            season: 2026,
            user_id: 7,
        };
        assert_ok!(
            verdicts
                .insert(key, "Box. Now.", Utc::now(), Utc::now())
                .await
        );
        // Any Bot API request fails, so a command that answers returns an error
        let listener = assert_ok!(TcpListener::bind("127.0.0.1:0").await);
        let api_url = assert_ok!(Url::parse(&format!(
            "http://{}",
            assert_ok!(listener.local_addr())
        )));
        drop(listener);
        let bot = Bot::new("1:token").set_api_url(api_url);
        let media = MediaFiles::new(
            bot.clone(),
            TelegramFiles::default(),
            StoredMedia::new(DEFAULT_STORED_MEDIA_DIR),
            Ffmpeg::new(&FfmpegConfig::default()),
        );
        let admin = WrappedAdmin {
            chat_id: Some(ChatId(1)),
            f1: &f1,
            wrapped: &wrapped,
            finale_post: &finale_post,
            verdicts: &verdicts,
            media: &media,
        };

        for command in [
            WrappedAdminCommand::Preview { season: "" },
            WrappedAdminCommand::Post { target: "" },
            WrappedAdminCommand::Post { target: "group" },
            WrappedAdminCommand::Refresh { season: "2026" },
        ] {
            assert_ok!(answer_wrapped_admin(&bot, ChatId(-100), command, admin, Utc::now()).await);
        }

        assert_some!(assert_ok!(verdicts.get(key).await));
    }
}
