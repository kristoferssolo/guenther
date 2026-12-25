mod card;
mod entry;
mod game;
mod user;

use crate::{
    error::{BingoError, Result},
    model::{Game, GameState},
};
use guenther_core::utils::user_id_to_i64;
use sqlx::SqlitePool;
use teloxide::types::UserId;

#[derive(Debug, Clone)]
pub struct BingoStore {
    pool: SqlitePool,
}

impl BingoStore {
    pub const fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }
}

fn db_user_id(user_id: UserId) -> Result<i64> {
    Ok(user_id_to_i64(user_id)?)
}

fn user_id_from_db(user_id: i64) -> Result<UserId> {
    u64::try_from(user_id)
        .map(UserId)
        .map_err(|_| BingoError::invalid_stored("Telegram user ID", &user_id))
}

fn validate_slug(slug: &str) -> Result<()> {
    let valid = (2..=50).contains(&slug.len())
        && !slug.bytes().all(|byte| byte.is_ascii_digit())
        && slug
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-');
    if valid {
        Ok(())
    } else {
        Err(BingoError::InvalidCommand(
            "Game slugs must be 2-50 lowercase letters, numbers, or hyphens and cannot be purely numeric"
                .to_owned(),
        ))
    }
}

fn validate_nonempty(text: &str, label: &str, max_chars: usize) -> Result<()> {
    let length = text.trim().chars().count();
    if length == 0 || length > max_chars {
        Err(BingoError::InvalidCommand(format!(
            "The {label} must contain between 1 and {max_chars} characters"
        )))
    } else {
        Ok(())
    }
}

const fn ensure_active(game: &Game) -> Result<()> {
    if matches!(game.state, GameState::Active) {
        Ok(())
    } else {
        Err(BingoError::GameNotActive)
    }
}

fn ensure_editable(game: &Game) -> Result<()> {
    if game.state == GameState::Closed {
        Err(BingoError::Conflict(
            "Closed games cannot be changed".to_owned(),
        ))
    } else {
        Ok(())
    }
}

fn require_changed(rows_affected: u64, message: impl FnOnce() -> String) -> Result<()> {
    if rows_affected == 0 {
        Err(BingoError::NotFound(message()))
    } else {
        Ok(())
    }
}

fn map_unique(error: sqlx::Error, message: impl FnOnce() -> String) -> BingoError {
    if matches!(&error, sqlx::Error::Database(database) if database.is_unique_violation()) {
        BingoError::Conflict(message())
    } else {
        BingoError::Database(error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{
        Card, EntryNumber, ImportedCell, KnownUser, MAX_GAME_DESCRIPTION_CHARS, Position,
        REQUIRED_ENTRIES,
    };
    use claims::{assert_err, assert_ok, assert_ok_eq, assert_some};
    use std::assert_matches;
    use teloxide::types::ChatId;

    const CHAT_ID: ChatId = ChatId(1);

    fn user(id: u64, username: &str) -> KnownUser {
        KnownUser {
            user_id: UserId(id),
            username: Some(username.to_owned()),
            display_name: username.to_owned(),
        }
    }

    fn position(index: usize) -> Position {
        assert_ok!(Position::try_from(index))
    }

    async fn store() -> BingoStore {
        BingoStore::new(assert_ok!(
            guenther_core::db::connect("sqlite::memory:").await
        ))
    }

    /// Create an active game with enough entries for a card, named `Entry 0` onward
    async fn setup_active_game(store: &BingoStore, slug: &str, created_by: UserId) {
        assert_ok!(store.create_game(CHAT_ID, slug, slug, created_by).await);
        assert_ok!(store.set_game_state(CHAT_ID, slug, GameState::Active).await);
        for index in 0..REQUIRED_ENTRIES {
            assert_ok!(
                store
                    .add_entry(CHAT_ID, Some(slug), &format!("Entry {index}"))
                    .await
            );
        }
    }

    /// Generate a card for `owner` in a new default `season` game
    async fn setup_card(store: &BingoStore, owner: &KnownUser) -> Card {
        assert_ok!(store.observe_user(CHAT_ID, owner).await);
        setup_active_game(store, "season", owner.user_id).await;
        assert_ok!(store.generate_card(CHAT_ID, None, owner, false).await)
    }

    #[tokio::test]
    async fn rejects_numeric_game_slugs() {
        let store = store().await;
        assert_err!(
            store
                .create_game(CHAT_ID, "2026", "Season", UserId(10))
                .await
        );
    }

    #[tokio::test]
    async fn generates_persistent_card_with_free_center() {
        let store = store().await;
        let owner = user(10, "driver");
        let card = setup_card(&store, &owner).await;
        let free = assert_some!(card.cells.get(Position::FREE.index()));
        assert!(free.is_free && free.marked);
        let fetched = assert_ok!(store.card(CHAT_ID, None, owner.user_id).await);
        assert_eq!(fetched.cells, card.cells);
    }

    #[tokio::test]
    async fn lists_cards_for_the_default_active_game_only() {
        let store = store().await;
        let first_owner = user(10, "first");
        let second_owner = user(20, "second");
        assert_ok!(store.observe_user(CHAT_ID, &first_owner).await);
        assert_ok!(store.observe_user(CHAT_ID, &second_owner).await);
        setup_active_game(&store, "season", first_owner.user_id).await;
        let first_card = assert_ok!(
            store
                .generate_card(CHAT_ID, Some("season"), &first_owner, false)
                .await
        );
        setup_active_game(&store, "sprint", first_owner.user_id).await;
        let second_card = assert_ok!(
            store
                .generate_card(CHAT_ID, Some("sprint"), &second_owner, false)
                .await
        );
        assert_ok!(store.set_default_game(CHAT_ID, "season").await);

        let cards = assert_ok!(store.cards(CHAT_ID).await);
        assert_eq!(cards.len(), 1);
        assert_eq!(assert_some!(cards.first()).id, first_card.id);
        assert_ne!(assert_some!(cards.first()).id, second_card.id);
    }

    #[tokio::test]
    async fn listing_cards_requires_an_active_default_game() {
        let store = store().await;
        let owner = user(10, "driver");
        assert_ok!(store.observe_user(CHAT_ID, &owner).await);
        assert_ok!(
            store
                .create_game(CHAT_ID, "season", "Season", owner.user_id)
                .await
        );
        assert_err!(store.cards(CHAT_ID).await);
    }

    #[tokio::test]
    async fn imports_entry_files_atomically_and_deduplicates_entries() {
        let store = store().await;
        assert_ok!(
            store
                .create_game(CHAT_ID, "season", "Season", UserId(10))
                .await
        );
        assert_ok_eq!(
            store
                .import_entries(
                    CHAT_ID,
                    "season",
                    &["Safety car".to_owned(), "safety   car".to_owned()],
                )
                .await,
            1
        );

        let invalid = vec!["Wet race".to_owned(), "x".repeat(129)];
        assert_err!(store.import_entries(CHAT_ID, "season", &invalid).await);
        let (_, entries) = assert_ok!(store.list_entries(CHAT_ID, Some("season")).await);
        assert_eq!(entries.len(), 1);
    }

    #[tokio::test]
    async fn numbers_entries_independently_for_each_game() {
        let store = store().await;
        for slug in ["season", "sprint"] {
            assert_ok!(store.create_game(CHAT_ID, slug, slug, UserId(10)).await);
            let first = assert_ok!(store.add_entry(CHAT_ID, Some(slug), "First").await);
            let second = assert_ok!(store.add_entry(CHAT_ID, Some(slug), "Second").await);
            assert_eq!(first.number, assert_ok!(EntryNumber::try_from(1)));
            assert_eq!(second.number, assert_ok!(EntryNumber::try_from(2)));
        }

        let first = assert_ok!(EntryNumber::try_from(1));
        assert_ok!(store.delete_entry(CHAT_ID, Some("season"), first).await);
        let (_, sprint_entries) = assert_ok!(store.list_entries(CHAT_ID, Some("sprint")).await);
        assert_eq!(sprint_entries.len(), 2);

        let restored = assert_ok!(store.add_entry(CHAT_ID, Some("season"), "First").await);
        assert_eq!(restored.number, first);
    }

    #[tokio::test]
    async fn edits_an_entry_to_the_text_of_a_deleted_one() {
        let store = store().await;
        assert_ok!(
            store
                .create_game(CHAT_ID, "season", "Season", UserId(10))
                .await
        );
        let deleted = assert_ok!(store.add_entry(CHAT_ID, None, "Red flag").await);
        let kept = assert_ok!(store.add_entry(CHAT_ID, None, "Wet race").await);
        assert_ok!(store.delete_entry(CHAT_ID, None, deleted.number).await);

        let edited = assert_ok!(
            store
                .edit_entry(CHAT_ID, None, kept.number, "red flag")
                .await
        );
        assert_eq!(edited.text, "red flag");
        assert_eq!(edited.number, kept.number);
    }

    #[tokio::test]
    async fn deletes_games_with_their_contents_and_promotes_a_new_default() {
        let store = store().await;
        let owner = user(10, "driver");
        let card = setup_card(&store, &owner).await;
        let deleted_game_id = card.game.id.get();
        let card_id = card.id.get();
        assert_ok!(
            store
                .create_game(CHAT_ID, "sprint", "Sprint", owner.user_id)
                .await
        );

        assert_ok!(store.delete_game(CHAT_ID, "season").await);

        assert_err!(store.game(CHAT_ID, Some("season")).await);
        let default = assert_ok!(store.game(CHAT_ID, None).await);
        assert_eq!(default.slug, "sprint");
        assert!(default.is_default);
        let counts = assert_ok!(
            sqlx::query!(
                r#"
                SELECT
                    (
                        SELECT
                            COUNT(*)
                        FROM
                            bingo_entries
                        WHERE
                            game_id = ?1
                    ) AS `entries!: i64`,
                    (
                        SELECT
                            COUNT(*)
                        FROM
                            bingo_cards
                        WHERE
                            game_id = ?1
                    ) AS `cards!: i64`,
                    (
                        SELECT
                            COUNT(*)
                        FROM
                            bingo_card_cells
                        WHERE
                            card_id = ?2
                    ) AS `cells!: i64`
                "#,
                deleted_game_id,
                card_id,
            )
            .fetch_one(&store.pool)
            .await
        );
        assert_eq!((counts.entries, counts.cards, counts.cells), (0, 0, 0));
    }

    #[tokio::test]
    async fn stores_updates_and_clears_game_descriptions() {
        let store = store().await;
        assert_ok!(
            store
                .create_game(CHAT_ID, "season", "Season", UserId(10))
                .await
        );
        let described = assert_ok!(
            store
                .set_game_description(CHAT_ID, "season", "  Welcome to 2026.  ")
                .await
        );
        assert_eq!(described.description, "Welcome to 2026.");
        assert_eq!(
            assert_ok!(store.game(CHAT_ID, Some("season")).await).description,
            "Welcome to 2026."
        );
        assert_err!(
            store
                .set_game_description(
                    CHAT_ID,
                    "season",
                    &"x".repeat(MAX_GAME_DESCRIPTION_CHARS + 1),
                )
                .await
        );
        let cleared = assert_ok!(store.set_game_description(CHAT_ID, "season", "").await);
        assert_eq!(cleared.description, "");
    }

    #[tokio::test]
    async fn rejects_duplicate_generation_without_replace() {
        let store = store().await;
        let owner = user(10, "driver");
        setup_card(&store, &owner).await;
        assert_err!(store.generate_card(CHAT_ID, None, &owner, false).await);
        assert_ok!(store.generate_card(CHAT_ID, None, &owner, true).await);
    }

    #[tokio::test]
    async fn rejects_card_reset_after_game_is_closed() {
        let store = store().await;
        let owner = user(10, "driver");
        let card = setup_card(&store, &owner).await;
        assert_ok!(
            store
                .toggle_cell(CHAT_ID, card.id, owner.user_id, position(0), false)
                .await
        );
        assert_ok!(
            store
                .set_game_state(CHAT_ID, "season", GameState::Closed)
                .await
        );

        assert_err!(store.reset_card(CHAT_ID, None, owner.user_id).await);
        assert_err!(
            store
                .toggle_cell(CHAT_ID, card.id, UserId(99), position(1), true)
                .await
        );
        assert!(assert_ok!(store.card(CHAT_ID, None, owner.user_id).await).cells[0].marked);
    }

    #[tokio::test]
    async fn owners_and_administrators_can_mark_and_first_line_is_announced_once() {
        let store = store().await;
        let owner = user(10, "driver");
        let card = setup_card(&store, &owner).await;
        let toggle = |actor: UserId, index: usize, admin: bool| {
            store.toggle_cell(CHAT_ID, card.id, actor, position(index), admin)
        };

        assert_err!(toggle(UserId(99), 0, false).await);
        assert_ok!(toggle(UserId(99), 0, true).await);
        assert_ok!(toggle(UserId(99), 0, true).await);
        for index in 0..4 {
            assert!(!assert_ok!(toggle(owner.user_id, index, false).await).newly_completed);
        }
        let completed = assert_ok!(toggle(owner.user_id, 4, false).await);
        assert!(completed.newly_completed && completed.card.has_bingo());

        assert_ok!(toggle(owner.user_id, 4, false).await);
        assert!(!assert_ok!(toggle(owner.user_id, 4, false).await).newly_completed);
    }

    #[tokio::test]
    async fn rejects_toggles_from_another_chat() {
        let store = store().await;
        let owner = user(10, "driver");
        let card = setup_card(&store, &owner).await;

        assert_matches!(
            store
                .toggle_cell(ChatId(2), card.id, owner.user_id, position(0), true)
                .await,
            Err(BingoError::NotFound(_))
        );
        assert!(!assert_ok!(store.card(CHAT_ID, None, owner.user_id).await).cells[0].marked);
    }

    #[tokio::test]
    async fn edits_do_not_change_existing_card_snapshots() {
        let store = store().await;
        let owner = user(10, "driver");
        let card = setup_card(&store, &owner).await;
        let original_texts: Vec<_> = card.cells.iter().map(|cell| cell.text.clone()).collect();
        let (_, entries) = assert_ok!(store.list_entries(CHAT_ID, None).await);
        let entry = assert_some!(entries.first());
        assert_ok!(
            store
                .edit_entry(CHAT_ID, Some("season"), entry.number, "Changed entry")
                .await
        );

        let fetched = assert_ok!(store.card(CHAT_ID, None, owner.user_id).await);
        assert_eq!(
            fetched
                .cells
                .iter()
                .map(|cell| cell.text.clone())
                .collect::<Vec<_>>(),
            original_texts
        );
    }

    #[tokio::test]
    async fn sets_card_cells_from_game_scoped_entry_numbers() {
        let store = store().await;
        let owner = user(10, "driver");
        let card = setup_card(&store, &owner).await;
        let (_, entries) = assert_ok!(store.list_entries(CHAT_ID, Some("season")).await);
        let entry = assert_some!(
            entries
                .iter()
                .find(|entry| entry.text != card.cells[0].text)
        );
        let changed = assert_ok!(
            store
                .set_card_cell(CHAT_ID, "season", owner.user_id, position(0), entry.number)
                .await
        );
        assert_eq!(changed.cells[0].text, entry.text);

        assert_ok!(
            store
                .create_game(CHAT_ID, "sprint", "Sprint", owner.user_id)
                .await
        );
        let other = assert_ok!(
            store
                .add_entry(CHAT_ID, Some("sprint"), "Sprint-only entry")
                .await
        );
        assert_eq!(other.number, assert_ok!(EntryNumber::try_from(1)));
        let changed = assert_ok!(
            store
                .set_card_cell(CHAT_ID, "season", owner.user_id, position(1), other.number)
                .await
        );
        assert_eq!(changed.cells[1].text, "Entry 0");
        assert_ne!(changed.cells[1].text, other.text);
    }

    #[tokio::test]
    async fn imports_cards_from_game_scoped_entry_numbers() {
        let store = store().await;
        let owner = user(10, "driver");
        let original = setup_card(&store, &owner).await;
        let (_, entries) = assert_ok!(store.list_entries(CHAT_ID, Some("season")).await);
        let mut entries = entries.iter();
        let imported = std::array::from_fn(|index| {
            let cell_position = position(index);
            if cell_position == Position::FREE {
                ImportedCell::Free
            } else {
                ImportedCell::Entry {
                    number: assert_some!(entries.next()).number,
                    marked: cell_position == position(0),
                }
            }
        });
        let card = assert_ok!(
            store
                .import_card(CHAT_ID, "season", &owner, &imported, true)
                .await
        );
        assert!(card.cells[0].marked);
        assert_eq!(card.cells[0].text, "Entry 0");
        assert!(assert_some!(card.cells.get(Position::FREE.index())).is_free);

        let mut invalid = imported;
        invalid[0] = ImportedCell::Entry {
            number: assert_ok!(EntryNumber::try_from(i64::MAX)),
            marked: true,
        };
        assert_err!(
            store
                .import_card(CHAT_ID, "season", &owner, &invalid, true)
                .await
        );
        assert_ok_eq!(
            store.card(CHAT_ID, Some("season"), owner.user_id).await,
            card
        );
        assert_ne!(card.id, original.id);
    }
}
