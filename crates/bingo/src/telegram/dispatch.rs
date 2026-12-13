use crate::{
    command::{BingoCommand, CardAdmin, EntryAdmin, GameAdmin},
    error::{BingoError, Result},
    model::{Card, KnownUser},
    store::BingoStore,
    telegram::{
        admin::{AdminCache, is_chat_admin},
        render::{HELP, send_card, send_cards, send_entries, send_games, send_text},
    },
};
use guenther_core::{telegram_file::TelegramFiles, utils::replied_to};
use teloxide::{
    prelude::{Bot, Requester},
    types::{Message, UserId},
};
use tracing::{Span, debug, info};

const MAX_ENTRY_FILE_BYTES: u32 = 64 * 1_024;
const MAX_ENTRY_FILE_LINES: usize = 1_000;

#[tracing::instrument(
    name = "bingo.command",
    level = "error",
    skip_all,
    fields(
        chat_id = message.chat.id.0,
        message_id = message.id.0,
        user_id = ?message.from.as_ref().map(|user| user.id.0),
        action = tracing::field::Empty,
    )
)]
pub async fn execute_bingo(
    bot: &Bot,
    message: &Message,
    store: &BingoStore,
    admin_cache: &AdminCache,
    files: &TelegramFiles,
    input: &str,
) -> Result<()> {
    let command = BingoCommand::parse(input)?;
    Span::current().record("action", command.name());
    if command.requires_admin() && !is_chat_admin(bot, message, admin_cache).await? {
        return Err(BingoError::PermissionDenied);
    }
    let chat_id = message.chat.id;

    match command {
        BingoCommand::Help => send_text(bot, chat_id, HELP).await,
        BingoCommand::Games => send_games(bot, chat_id, store).await,
        BingoCommand::Entries { slug } => send_entries(bot, chat_id, store, slug).await,
        BingoCommand::Get { slug, target } => {
            let owner = resolve_target(store, message, target.as_deref(), true).await?;
            let card = store.card(chat_id, slug.as_deref(), owner.user_id).await?;
            send_card(bot, chat_id, &card).await
        }
        BingoCommand::GetAll => {
            let cards = store.cards(chat_id).await?;
            send_cards(bot, chat_id, &cards).await
        }
        BingoCommand::Add { slug, text } => {
            let entry = store.add_entry(chat_id, slug.as_deref(), &text).await?;
            debug!(game_id = %entry.game_id, entry_number = %entry.number, "Added bingo entry");
            send_text(
                bot,
                chat_id,
                &format!("Added entry #{}: {}", entry.number, entry.text),
            )
            .await
        }
        BingoCommand::Game(command) => {
            let reply = execute_game_admin(message, store, command).await?;
            send_text(bot, chat_id, &reply).await
        }
        BingoCommand::Entry(command) => {
            let reply = execute_entry_admin(bot, message, store, files, command).await?;
            send_text(bot, chat_id, &reply).await
        }
        BingoCommand::Card(command) => {
            let card = execute_card_admin(bot, message, store, admin_cache, command).await?;
            send_card(bot, chat_id, &card).await
        }
    }
}

async fn execute_game_admin(
    message: &Message,
    store: &BingoStore,
    command: GameAdmin,
) -> Result<String> {
    let chat_id = message.chat.id;
    match command {
        GameAdmin::Create { slug, name } => {
            let actor_id = message
                .from
                .as_ref()
                .ok_or(BingoError::PermissionDenied)?
                .id;
            let game = store.create_game(chat_id, &slug, &name, actor_id).await?;
            info!(game_id = %game.id, game_slug = %game.slug, "Created bingo game");
            Ok(format!(
                "Created draft bingo game `{}` – {}.",
                game.slug, game.name
            ))
        }
        GameAdmin::Delete { slug } => {
            store.delete_game(chat_id, &slug).await?;
            info!(game_slug = %slug, "Deleted bingo game");
            Ok(format!(
                "Deleted game `{slug}` and all of its cards and entries."
            ))
        }
        GameAdmin::SetState { slug, state } => {
            let game = store.set_game_state(chat_id, &slug, state).await?;
            info!(game_id = %game.id, game_slug = %game.slug, state = %game.state, "Changed bingo game state");
            Ok(format!("Game `{}` is now {}.", game.slug, game.state))
        }
        GameAdmin::SetDefault { slug } => {
            let game = store.set_default_game(chat_id, &slug).await?;
            info!(game_id = %game.id, game_slug = %game.slug, "Changed default bingo game");
            Ok(format!("Game `{}` is now the chat default.", game.slug))
        }
        GameAdmin::SetCenter { slug, text } => {
            let game = store.set_center_text(chat_id, &slug, &text).await?;
            debug!(game_id = %game.id, game_slug = %game.slug, "Changed bingo center cell");
            Ok(format!(
                "The `{}` center cell is now “{}”.",
                game.slug, game.center_text
            ))
        }
        GameAdmin::SetDescription { slug, description } => {
            let game = store
                .set_game_description(chat_id, &slug, &description)
                .await?;
            debug!(game_id = %game.id, game_slug = %game.slug, "Changed bingo game description");
            let verb = if game.description.is_empty() {
                "Cleared"
            } else {
                "Updated"
            };
            Ok(format!("{verb} the `{}` game description.", game.slug))
        }
    }
}

async fn execute_entry_admin(
    bot: &Bot,
    message: &Message,
    store: &BingoStore,
    files: &TelegramFiles,
    command: EntryAdmin,
) -> Result<String> {
    let chat_id = message.chat.id;
    match command {
        EntryAdmin::Import { slug } => {
            let entries = read_entry_file(bot, files, message).await?;
            let imported = store.import_entries(chat_id, &slug, &entries).await?;
            info!(game_slug = %slug, imported, "Imported bingo entries");
            Ok(format!("Imported {imported} entries into `{slug}`."))
        }
        EntryAdmin::Edit {
            slug,
            entry_number,
            text,
        } => {
            let entry = store
                .edit_entry(chat_id, slug.as_deref(), entry_number, &text)
                .await?;
            debug!(game_id = %entry.game_id, entry_number = %entry.number, "Edited bingo entry");
            Ok(format!("Updated entry #{}: {}", entry.number, entry.text))
        }
        EntryAdmin::Delete { slug, entry_number } => {
            store
                .delete_entry(chat_id, slug.as_deref(), entry_number)
                .await?;
            debug!(%entry_number, "Deleted bingo entry");
            Ok(format!("Deleted entry #{entry_number} from future cards."))
        }
    }
}

async fn execute_card_admin(
    bot: &Bot,
    message: &Message,
    store: &BingoStore,
    admin_cache: &AdminCache,
    command: CardAdmin,
) -> Result<Card> {
    let chat_id = message.chat.id;
    match command {
        CardAdmin::Generate {
            slug,
            target,
            replace,
        } => {
            let owner = resolve_target(store, message, target.as_deref(), true).await?;
            let actor_id = message
                .from
                .as_ref()
                .ok_or(BingoError::PermissionDenied)?
                .id;
            if owner.user_id != actor_id && !is_chat_admin(bot, message, admin_cache).await? {
                return Err(BingoError::PermissionDenied);
            }
            let card = store
                .generate_card(chat_id, slug.as_deref(), &owner, replace)
                .await?;
            info!(card_id = %card.id, game_slug = %card.game.slug, owner_user_id = card.owner.user_id.0, replaced = replace, "Generated bingo card");
            Ok(card)
        }
        CardAdmin::Import {
            slug,
            target,
            cells,
            replace,
        } => {
            let owner = resolve_target(store, message, target.as_deref(), false).await?;
            let card = store
                .import_card(chat_id, &slug, &owner, &cells, replace)
                .await?;
            info!(card_id = %card.id, game_slug = %card.game.slug, owner_user_id = card.owner.user_id.0, replaced = replace, "Imported bingo card");
            Ok(card)
        }
        CardAdmin::Set {
            slug,
            target,
            position,
            entry_number,
        } => {
            let owner = resolve_target(store, message, target.as_deref(), false).await?;
            let card = store
                .set_card_cell(chat_id, &slug, owner.user_id, position, entry_number)
                .await?;
            debug!(card_id = %card.id, game_slug = %card.game.slug, owner_user_id = card.owner.user_id.0, %position, %entry_number, "Changed bingo card cell");
            Ok(card)
        }
        CardAdmin::Reset { slug, target } => {
            let owner = resolve_target(store, message, target.as_deref(), false).await?;
            let card = store
                .reset_card(chat_id, slug.as_deref(), owner.user_id)
                .await?;
            info!(card_id = %card.id, game_slug = %card.game.slug, owner_user_id = card.owner.user_id.0, "Reset bingo card");
            Ok(card)
        }
    }
}

async fn resolve_target(
    store: &BingoStore,
    message: &Message,
    target: Option<&str>,
    default_to_actor: bool,
) -> Result<KnownUser> {
    let chat_id = message.chat.id;
    if let Some(target) = target {
        if let Ok(user_id) = target.parse::<u64>() {
            return store.user_by_id(chat_id, UserId(user_id)).await;
        }
        if !target.starts_with('@') {
            return Err(BingoError::InvalidCommand(
                "Usernames must start with `@`".to_owned(),
            ));
        }
        return store.user_by_username(chat_id, target).await;
    }
    if let Some(user) = replied_to(message).and_then(|reply| reply.from.as_ref()) {
        let user = KnownUser::from(user);
        store.observe_user(chat_id, &user).await?;
        return Ok(user);
    }
    if default_to_actor {
        let user = message.from.as_ref().ok_or(BingoError::PermissionDenied)?;
        return Ok(KnownUser::from(user));
    }
    Err(BingoError::InvalidCommand(
        "Mention a user or reply to one of their messages".to_owned(),
    ))
}

async fn read_entry_file(
    bot: &Bot,
    files: &TelegramFiles,
    message: &Message,
) -> Result<Vec<String>> {
    let document = message.document().ok_or_else(|| {
        BingoError::InvalidCommand(
            "Attach a UTF-8 text file and set its caption to `/bingo entries import <game>`"
                .to_owned(),
        )
    })?;
    if document.file.size > MAX_ENTRY_FILE_BYTES {
        return Err(BingoError::InvalidCommand(format!(
            "Entry files must be no larger than {MAX_ENTRY_FILE_BYTES} bytes"
        )));
    }

    let file = bot.get_file(document.file.id.clone()).await?;
    let bytes = files.read(bot, &file.path).await?;
    let text = String::from_utf8(bytes).map_err(|_| {
        BingoError::InvalidCommand("Entry files must use UTF-8 text encoding".to_owned())
    })?;
    parse_entry_lines(&text)
}

fn parse_entry_lines(text: &str) -> Result<Vec<String>> {
    let entries: Vec<String> = text
        .strip_prefix('\u{feff}')
        .unwrap_or(text)
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect();
    if entries.is_empty() {
        return Err(BingoError::InvalidCommand(
            "The entry file does not contain any entries".to_owned(),
        ));
    }
    if entries.len() > MAX_ENTRY_FILE_LINES {
        return Err(BingoError::InvalidCommand(format!(
            "Entry files may contain at most {MAX_ENTRY_FILE_LINES} non-empty lines"
        )));
    }
    Ok(entries)
}

#[cfg(test)]
mod tests {
    use super::*;
    use claims::{assert_err, assert_ok, assert_ok_eq};
    use rstest::rstest;
    use serde_json::{Value, json};

    fn message(reply_to_message: &Value) -> Message {
        assert_ok!(serde_json::from_value(json!({
            "message_id": 6,
            "message_thread_id": 5,
            "is_topic_message": true,
            "date": 1_700_000_060,
            "chat": { "id": -100_123, "type": "supergroup", "title": "Pit wall", "is_forum": true },
            "from": { "id": 7, "is_bot": false, "first_name": "Kristofers" },
            "text": "/bingo get",
            "reply_to_message": reply_to_message,
        })))
    }

    fn parent(extra: &Value) -> Value {
        let mut parent = json!({
            "message_id": 5,
            "message_thread_id": 5,
            "is_topic_message": true,
            "date": 1_700_000_000,
            "chat": { "id": -100_123, "type": "supergroup", "title": "Pit wall", "is_forum": true },
            "from": { "id": 8, "is_bot": false, "first_name": "Janis" },
        });
        if let (Some(fields), Some(extra)) = (parent.as_object_mut(), extra.as_object()) {
            fields.extend(extra.clone());
        }
        parent
    }

    #[rstest]
    #[case::topic_parent_is_not_a_reply(
        json!({ "forum_topic_created": { "name": "Race day", "icon_color": 7_322_096 } }),
        7
    )]
    #[case::reply_names_the_replied_user(json!({ "text": "my card?" }), 8)]
    #[tokio::test]
    async fn target_defaults_to_the_replied_user_or_the_sender(
        #[case] parent_fields: Value,
        #[case] expected: u64,
    ) {
        let store = BingoStore::new(assert_ok!(
            guenther_core::db::connect("sqlite::memory:").await
        ));
        let msg = message(&parent(&parent_fields));

        assert_ok_eq!(
            resolve_target(&store, &msg, None, true)
                .await
                .map(|user| user.user_id),
            UserId(expected)
        );
    }

    #[test]
    fn parses_one_trimmed_entry_per_nonempty_line_and_rejects_empty() {
        assert_ok_eq!(
            parse_entry_lines("\u{feff} Safety car \n\nWet race\r\n"),
            vec!["Safety car".to_owned(), "Wet race".to_owned()]
        );
        assert_err!(parse_entry_lines("\n \r\n"));
    }
}
