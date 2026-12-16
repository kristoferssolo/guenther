//! `/memory`: members see and delete Guenther's notes on them, and the admin
//! chat inspects and resets a chat's notes.

use crate::commands::{is_admin_chat, wrapped::sender};
use chrono::{DateTime, Utc};
use guenther_chat_messages::{MemoryStatus, MemoryStore, Result as StoreResult, is_recorded_chat};
use guenther_core::{
    telemetry::ErrorChain,
    utils::{NO_LINK_PREVIEW, split_first_word, split_message},
};
use std::fmt::Write;
use strum::EnumString;
use teloxide::{
    ApiError, RequestError,
    prelude::*,
    types::{ReplyParameters, User},
};
use tracing::{debug, info, warn};

const USAGE: &str = "Usage: /memory [forget]";
const USAGE_ADMIN: &str =
    "Usage: /memory [forget]\nAdmin: /memory show [chat id] | clear <chat id> | reread <chat id>";

/// `/memory` commands that only work in the admin chat
#[derive(Debug, Clone, Copy, PartialEq, Eq, EnumString)]
#[strum(serialize_all = "lowercase", ascii_case_insensitive)]
enum MemoryAdminCommand {
    /// `/memory show [chat id]`
    Show,
    /// `/memory clear <chat id>`
    Clear,
    /// `/memory reread <chat id>`
    Reread,
}

/// What a member's `/memory` command is answered with.
#[derive(Debug, Clone, PartialEq, Eq)]
enum MemberReply {
    /// Shown in the chat the command was sent in.
    Public(String),
    /// The member's notes, which only they may see.
    Private { user_id: UserId, text: String },
}

/// Answer `/memory` and `/memory forget` for the sender of `message`, or one
/// of the [`MemoryAdminCommand`]s, which only work in the admin chat.
pub(super) async fn answer_memory(
    bot: &Bot,
    message: &Message,
    admin_chat_id: Option<ChatId>,
    memory: &MemoryStore,
    input: &str,
) -> ResponseResult<()> {
    let chat_id = message.chat.id;
    let (argument, rest) = split_first_word(input);
    if let Ok(command) = argument.parse::<MemoryAdminCommand>() {
        if !is_admin_chat(chat_id, admin_chat_id) {
            debug!(
                ?command,
                "Ignoring an admin /memory command outside the admin chat"
            );
            return Ok(());
        }
        let reply = admin_reply(memory, command, rest, Utc::now()).await;
        for chunk in split_message(&reply) {
            bot.send_message(chat_id, chunk)
                .link_preview_options(NO_LINK_PREVIEW)
                .await?;
        }
        return Ok(());
    }
    let usage = if is_admin_chat(chat_id, admin_chat_id) {
        USAGE_ADMIN
    } else {
        USAGE
    };
    let reply = match member_reply(message, memory, input, usage).await {
        MemberReply::Public(text) => text,
        MemberReply::Private { user_id, text } => send_privately(bot, user_id, text).await?.into(),
    };
    bot.send_message(chat_id, reply)
        .reply_parameters(ReplyParameters::new(message.id))
        .await?;
    Ok(())
}

/// Send `text` to the private chat with `user_id`, and return what to tell the
/// group. Bots cannot write first, so this fails until the user starts the bot.
async fn send_privately(bot: &Bot, user_id: UserId, text: String) -> ResponseResult<&'static str> {
    let sent = bot
        .send_message(user_id, text)
        .link_preview_options(NO_LINK_PREVIEW)
        .await;
    match sent {
        Ok(_) => Ok("I sent you my notes on you in private."),
        Err(RequestError::Api(
            ApiError::CantInitiateConversation | ApiError::BotBlocked | ApiError::ChatNotFound,
        )) => Ok(
            "I only show you your notes in private. Open a chat with me, press Start, and send /memory here again.",
        ),
        Err(err) => Err(err),
    }
}

/// Run a member's `/memory` or `/memory forget`; `usage` for any other
/// `input`. Only the sender's own notes are read or deleted.
async fn member_reply(
    message: &Message,
    memory: &MemoryStore,
    input: &str,
    usage: &str,
) -> MemberReply {
    let public = |text: &str| MemberReply::Public(text.to_owned());
    let forget = match input.trim() {
        "" => false,
        argument if argument.eq_ignore_ascii_case("forget") => true,
        _ => return public(usage),
    };
    if !is_recorded_chat(&message.chat) {
        return public("Send /memory in the group whose notes you mean.");
    }
    // A forward carries the forwarder as `from`, who did not send the command.
    if message.forward_origin().is_some() {
        return public("Send /memory yourself instead of forwarding it.");
    }
    let Some(user) = sender(message) else {
        return public("Send /memory from your own account.");
    };
    let answered = if forget {
        forget_notes(message, memory, user).await
    } else {
        own_notes(message, memory, user).await
    };
    answered.unwrap_or_else(|err| {
        warn!(error = %ErrorChain(&err), forget, "Failed to answer /memory");
        public("Failed to read or delete your notes.")
    })
}

async fn forget_notes(
    message: &Message,
    memory: &MemoryStore,
    user: &User,
) -> StoreResult<MemberReply> {
    let deleted = memory
        .forget(message.chat.id, user.id, message.date)
        .await?;
    Ok(MemberReply::Public(format!(
        "Deleted my notes on you in this chat: {deleted}. I will not take notes from your earlier messages again. To stop new ones as well, send /wrapped optout."
    )))
}

async fn own_notes(
    message: &Message,
    memory: &MemoryStore,
    user: &User,
) -> StoreResult<MemberReply> {
    let notes = memory.recall(message.chat.id, Some(user.id)).await?.member;
    if notes.is_empty() {
        return Ok(MemberReply::Public(
            "I have no notes on you in this chat.".to_owned(),
        ));
    }
    let mut text = format!(
        "My notes on you in {}:\n",
        message.chat.title().unwrap_or("the group")
    );
    for note in notes {
        let _ = writeln!(text, "- {note}");
    }
    text.push_str("To delete them, send /memory forget in the group.");
    Ok(MemberReply::Private {
        user_id: user.id,
        text,
    })
}

/// Run an admin `command` with its argument `rest`, and describe the outcome.
async fn admin_reply(
    memory: &MemoryStore,
    command: MemoryAdminCommand,
    rest: &str,
    now: DateTime<Utc>,
) -> String {
    let answered = match (command, rest.parse().map(ChatId)) {
        (MemoryAdminCommand::Show, _) if rest.is_empty() => show_chats(memory).await,
        (_, Err(_)) => return USAGE_ADMIN.to_owned(),
        (MemoryAdminCommand::Show, Ok(chat_id)) => show_chat(memory, chat_id).await,
        (MemoryAdminCommand::Clear, Ok(chat_id)) => clear_chat(memory, chat_id, now).await,
        (MemoryAdminCommand::Reread, Ok(chat_id)) => reread_chat(memory, chat_id).await,
    };
    answered.unwrap_or_else(|err| {
        warn!(error = %ErrorChain(&err), ?command, "Failed to answer an admin /memory command");
        format!("Failed to read or change the notes: {err}")
    })
}

async fn show_chats(memory: &MemoryStore) -> StoreResult<String> {
    let chats = memory.status().await?;
    if chats.is_empty() {
        return Ok("No chat has been read for notes yet.".to_owned());
    }
    let mut text = String::new();
    for MemoryStatus {
        chat_id,
        notes,
        messages_read,
        history_read,
    } in chats
    {
        let history = if history_read {
            "history done"
        } else {
            "reading history"
        };
        let _ = writeln!(
            text,
            "{chat_id}: {notes} notes, {messages_read} messages read, {history}"
        );
    }
    Ok(text)
}

async fn show_chat(memory: &MemoryStore, chat_id: ChatId) -> StoreResult<String> {
    let notes = memory.notes(chat_id).await?;
    if notes.is_empty() {
        return Ok(format!("No notes on chat {chat_id}."));
    }
    let mut text = format!("Notes on chat {chat_id}:\n");
    for note in notes {
        let subject = match note.user_id {
            None => "chat".to_owned(),
            Some(user_id) => memory
                .member_name(chat_id, user_id)
                .await?
                .map_or_else(|| user_id.to_string(), |name| format!("{name} ({user_id})")),
        };
        let _ = writeln!(text, "- {subject}, {}: {}", note.as_of, note.text);
    }
    Ok(text)
}

async fn clear_chat(
    memory: &MemoryStore,
    chat_id: ChatId,
    now: DateTime<Utc>,
) -> StoreResult<String> {
    let deleted = memory.clear(chat_id, now).await?;
    info!(chat_id = chat_id.0, deleted, "Cleared the notes of a chat");
    Ok(format!(
        "Notes deleted on chat {chat_id}: {deleted}. New notes are taken from messages sent from now on."
    ))
}

async fn reread_chat(memory: &MemoryStore, chat_id: ChatId) -> StoreResult<String> {
    if !memory.reread(chat_id).await? {
        return Ok(format!("Chat {chat_id} has not been read for notes yet."));
    }
    info!(chat_id = chat_id.0, "Restarted reading a chat's history");
    Ok(format!(
        "Deleted the notes on chat {chat_id}. Its whole stored history will be read again."
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use claims::{assert_ok, assert_some};
    use guenther_chat_messages::{ChatMessages, NoteChange};
    use guenther_core::db;
    use rstest::rstest;
    use serde_json::{Value, json};
    use std::assert_matches;

    const CHAT: ChatId = ChatId(-100);
    const ALICE: u64 = 7;

    fn message(sender: u64, extra: Value) -> Message {
        let mut value = json!({
            "message_id": 1,
            "date": 1_763_035_200,
            "chat": { "id": CHAT.0, "type": "supergroup", "title": "Group" },
            "from": { "id": sender, "is_bot": false, "first_name": format!("Member {sender}") },
            "text": "Alonso",
        });
        if let (Some(base), Value::Object(extra)) = (value.as_object_mut(), extra) {
            base.extend(extra);
        }
        assert_ok!(serde_json::from_value(value))
    }

    /// A store with one note on Alice, one on user 8, and one on the chat.
    async fn memory() -> MemoryStore {
        let pool = assert_ok!(db::connect("sqlite::memory:").await);
        let messages = ChatMessages::new(pool.clone());
        assert!(assert_ok!(
            messages.record_message(&message(ALICE, json!({}))).await
        ));
        let memory = MemoryStore::new(pool);
        let now = Utc::now();
        let batch = assert_some!(assert_ok!(memory.next_batch(now).await));
        let notes = [
            (Some(7), "Loves Alonso"),
            (Some(8), "Loves Haas"),
            (None, "GP2 engine"),
        ]
        .map(|(user_id, text)| NoteChange::Add {
            user_id,
            text: text.to_owned(),
        });
        assert!(assert_ok!(memory.save(&batch, &notes, now, now).await));
        memory
    }

    #[tokio::test]
    async fn members_get_only_their_own_notes_and_only_in_private() {
        let memory = memory().await;
        let reply = member_reply(&message(ALICE, json!({})), &memory, "", USAGE).await;
        assert_matches!(
            reply,
            MemberReply::Private { user_id: UserId(ALICE), text }
                if text.contains("Loves Alonso") && !text.contains("Haas") && !text.contains("GP2")
        );

        let reply = member_reply(&message(9, json!({})), &memory, "", USAGE).await;
        assert_matches!(reply, MemberReply::Public(text) if text.contains("no notes"));
    }

    #[tokio::test]
    async fn forgetting_deletes_only_the_senders_notes() {
        let memory = memory().await;
        let reply = member_reply(&message(ALICE, json!({})), &memory, "forget", USAGE).await;
        assert_matches!(reply, MemberReply::Public(text) if text.contains("chat: 1."));
        assert_eq!(assert_ok!(memory.notes(CHAT).await).len(), 2);
    }

    #[rstest]
    #[case::forwarded(json!({ "forward_origin": {
        "type": "hidden_user", "date": 1, "sender_user_name": "Eve",
    } }))]
    #[case::anonymous_admin(json!({ "sender_chat": {
        "id": CHAT.0, "type": "supergroup", "title": "Group",
    } }))]
    #[case::private_chat(json!({ "chat": {
        "id": ALICE, "type": "private", "first_name": "Alice",
    } }))]
    #[tokio::test]
    async fn commands_not_sent_by_the_member_in_the_group_change_nothing(#[case] extra: Value) {
        let memory = memory().await;
        for input in ["", "forget", "show"] {
            let reply = member_reply(&message(ALICE, extra.clone()), &memory, input, USAGE).await;
            assert_matches!(reply, MemberReply::Public(text) if !text.contains("Alonso"));
        }
        assert_eq!(assert_ok!(memory.notes(CHAT).await).len(), 3);
    }

    #[tokio::test]
    async fn admin_commands_do_nothing_outside_the_admin_chat() {
        let memory = memory().await;
        // Nothing listens there, so a command that answers returns an error.
        let bot = Bot::new("1:token").set_api_url(assert_ok!("http://127.0.0.1:9".parse()));
        let sent = message(ALICE, json!({}));
        for input in ["show", "show -100", "clear -100", "reread -100"] {
            for admin_chat in [None, Some(ChatId(1))] {
                assert_ok!(answer_memory(&bot, &sent, admin_chat, &memory, input).await);
            }
        }
        assert_eq!(assert_ok!(memory.notes(CHAT).await).len(), 3);
    }

    #[tokio::test]
    async fn the_admin_chat_inspects_and_clears_one_chat() {
        let memory = memory().await;
        let run = |command, rest| admin_reply(&memory, command, rest, Utc::now());

        let chats = run(MemoryAdminCommand::Show, "").await;
        assert!(
            chats.starts_with("-100: 3 notes, 1 messages read"),
            "{chats}"
        );
        let notes = run(MemoryAdminCommand::Show, "-100").await;
        assert!(notes.contains("- Member 7 (7), "), "{notes}");
        assert!(notes.contains(": Loves Haas"), "{notes}");
        assert_eq!(run(MemoryAdminCommand::Clear, "").await, USAGE_ADMIN);
        assert_eq!(assert_ok!(memory.notes(CHAT).await).len(), 3);

        let cleared = run(MemoryAdminCommand::Clear, "-100").await;
        assert!(cleared.contains(": 3."), "{cleared}");
        assert_eq!(assert_ok!(memory.notes(CHAT).await), []);
    }
}
