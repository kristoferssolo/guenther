mod load;

use crate::{
    error::{BingoError, Result},
    model::{
        CELL_COUNT, Card, CardId, EntryId, EntryNumber, GameId, ImportedCell, KnownUser, Position,
        REQUIRED_ENTRIES, ToggleResult,
    },
    store::{
        BingoStore,
        card::load::{card_not_found, fetch_card},
        db_user_id, ensure_active, ensure_editable,
    },
};
use rand::seq::SliceRandom;
use sqlx::{Sqlite, SqliteExecutor, Transaction};
use teloxide::types::{ChatId, UserId};

struct NewCell<'a> {
    position: Position,
    entry_id: Option<EntryId>,
    text: &'a str,
    marked: bool,
    is_free: bool,
}

impl<'a> NewCell<'a> {
    const fn free(position: Position, text: &'a str) -> Self {
        Self {
            position,
            entry_id: None,
            text,
            marked: true,
            is_free: true,
        }
    }
}

impl BingoStore {
    pub(crate) async fn generate_card(
        &self,
        chat_id: ChatId,
        slug: Option<&str>,
        owner: &KnownUser,
        replace: bool,
    ) -> Result<Card> {
        let (game, mut entries) = self.list_entries(chat_id, slug).await?;
        ensure_active(&game)?;
        if entries.len() < REQUIRED_ENTRIES {
            return Err(BingoError::Conflict(format!(
                "Game `{}` needs {REQUIRED_ENTRIES} active entries but only has {}",
                game.slug,
                entries.len()
            )));
        }
        let (entries, _) = entries.partial_shuffle(&mut rand::rng(), REQUIRED_ENTRIES);
        let mut transaction = self.pool.begin().await?;
        let card_id = create_card_row(&mut transaction, game.id, owner, replace).await?;
        insert_cell(
            &mut transaction,
            card_id,
            NewCell::free(Position::FREE, &game.center_text),
        )
        .await?;
        for (position, entry) in Position::iter()
            .filter(|position| *position != Position::FREE)
            .zip(entries)
        {
            insert_cell(
                &mut transaction,
                card_id,
                NewCell {
                    position,
                    entry_id: Some(entry.id),
                    text: &entry.text,
                    marked: false,
                    is_free: false,
                },
            )
            .await?;
        }
        let card = fetch_card(&mut transaction, card_id).await?;
        transaction.commit().await?;
        Ok(card)
    }

    /// Import a card while its game is draft or active.
    ///
    /// Draft imports are supported so administrators can stage paper cards before activating a
    /// game.
    pub(crate) async fn import_card(
        &self,
        chat_id: ChatId,
        slug: &str,
        owner: &KnownUser,
        imported: &[ImportedCell; CELL_COUNT],
        replace: bool,
    ) -> Result<Card> {
        let game = self.game(chat_id, Some(slug)).await?;
        ensure_editable(&game)?;
        let mut transaction = self.pool.begin().await?;
        let card_id = create_card_row(&mut transaction, game.id, owner, replace).await?;
        for (position, cell) in Position::iter().zip(imported) {
            match (position == Position::FREE, cell) {
                (true, _) => {
                    insert_cell(
                        &mut transaction,
                        card_id,
                        NewCell::free(position, &game.center_text),
                    )
                    .await?;
                }
                (false, ImportedCell::Free) => {
                    return Err(BingoError::InvalidCommand(
                        "Non-free imported cells must contain entry numbers".to_owned(),
                    ));
                }
                (false, ImportedCell::Entry { number, marked }) => {
                    let (entry_id, text) =
                        fetch_active_entry(&mut transaction, game.id, *number, slug).await?;
                    insert_cell(
                        &mut transaction,
                        card_id,
                        NewCell {
                            position,
                            entry_id: Some(entry_id),
                            text: &text,
                            marked: *marked,
                            is_free: false,
                        },
                    )
                    .await?;
                }
            }
        }
        let card = fetch_card(&mut transaction, card_id).await?;
        transaction.commit().await?;
        Ok(card)
    }

    pub(crate) async fn card(
        &self,
        chat_id: ChatId,
        slug: Option<&str>,
        user_id: UserId,
    ) -> Result<Card> {
        let game = self.game(chat_id, slug).await?;
        let card_id = find_card_id(&self.pool, game.id, user_id)
            .await?
            .ok_or_else(|| {
                BingoError::NotFound(format!(
                    "No card is assigned to that user for game `{}`",
                    game.slug
                ))
            })?;
        fetch_card(&mut *self.pool.acquire().await?, card_id).await
    }

    pub(crate) async fn cards(&self, chat_id: ChatId) -> Result<Vec<Card>> {
        let game = self.game(chat_id, None).await?;
        ensure_active(&game)?;
        let card_ids = sqlx::query_scalar!(
            r#"
            SELECT
                id
            FROM
                bingo_cards
            WHERE
                game_id = ?
            ORDER BY
                id
            "#,
            game.id.get(),
        )
        .fetch_all(&self.pool)
        .await?;

        let mut connection = self.pool.acquire().await?;
        let mut cards = Vec::with_capacity(card_ids.len());
        for card_id in card_ids {
            cards.push(fetch_card(&mut connection, card_id.into()).await?);
        }
        Ok(cards)
    }

    pub(crate) async fn set_card_cell(
        &self,
        chat_id: ChatId,
        slug: &str,
        user_id: UserId,
        position: Position,
        entry_number: EntryNumber,
    ) -> Result<Card> {
        if position == Position::FREE {
            return Err(BingoError::FreeCell);
        }
        let game = self.game(chat_id, Some(slug)).await?;
        ensure_editable(&game)?;
        let mut transaction = self.pool.begin().await?;
        let card_id = card_id_in(&mut transaction, game.id, user_id).await?;
        let (entry_id, text) =
            fetch_active_entry(&mut transaction, game.id, entry_number, slug).await?;
        let pos = i64::from(position);
        sqlx::query!(
            r#"
            UPDATE
                bingo_card_cells
            SET
                entry_id = ?,
                text = ?
            WHERE
                card_id = ?
                AND position = ?
            "#,
            entry_id.get(),
            text,
            card_id.get(),
            pos,
        )
        .execute(&mut *transaction)
        .await?;
        let card = fetch_card(&mut transaction, card_id).await?;
        transaction.commit().await?;
        Ok(card)
    }

    pub(crate) async fn reset_card(
        &self,
        chat_id: ChatId,
        slug: Option<&str>,
        user_id: UserId,
    ) -> Result<Card> {
        let game = self.game(chat_id, slug).await?;
        ensure_editable(&game)?;
        let mut transaction = self.pool.begin().await?;
        let card_id = card_id_in(&mut transaction, game.id, user_id).await?;
        sqlx::query!(
            r#"
            UPDATE
                bingo_card_cells
            SET
                marked = is_free
            WHERE
                card_id = ?
            "#,
            card_id.get(),
        )
        .execute(&mut *transaction)
        .await?;
        sqlx::query!(
            r#"
            UPDATE
                bingo_cards
            SET
                bingo_announced = 0
            WHERE
                id = ?
            "#,
            card_id.get(),
        )
        .execute(&mut *transaction)
        .await?;
        let card = fetch_card(&mut transaction, card_id).await?;
        transaction.commit().await?;
        Ok(card)
    }

    pub(crate) async fn toggle_cell(
        &self,
        chat_id: ChatId,
        card_id: CardId,
        user_id: UserId,
        position: Position,
        can_edit_any_card: bool,
    ) -> Result<ToggleResult> {
        if position == Position::FREE {
            return Err(BingoError::FreeCell);
        }
        let mut transaction = self.pool.begin().await?;
        let mut card = fetch_card(&mut transaction, card_id).await?;
        if card.game.chat_id != chat_id {
            return Err(card_not_found());
        }
        if card.owner.user_id != user_id && !can_edit_any_card {
            return Err(BingoError::NotCardOwner);
        }
        ensure_active(&card.game)?;
        let cell = card
            .cells
            .get_mut(position.index())
            .filter(|cell| !cell.is_free)
            .ok_or_else(|| BingoError::NotFound("That card cell was not found".to_owned()))?;
        let pos = i64::from(position);
        sqlx::query!(
            r#"
            UPDATE
                bingo_card_cells
            SET
                marked = NOT marked
            WHERE
                card_id = ?
                AND position = ?
                AND is_free = 0
            "#,
            card_id.get(),
            pos,
        )
        .execute(&mut *transaction)
        .await?;
        cell.marked = !cell.marked;
        let newly_completed = !card.bingo_announced && card.has_bingo();
        if newly_completed {
            sqlx::query!(
                r#"
                UPDATE
                    bingo_cards
                SET
                    bingo_announced = 1
                WHERE
                    id = ?
                "#,
                card_id.get(),
            )
            .execute(&mut *transaction)
            .await?;
            card.bingo_announced = true;
        }
        transaction.commit().await?;
        Ok(ToggleResult {
            card,
            newly_completed,
        })
    }
}

async fn create_card_row(
    transaction: &mut Transaction<'_, Sqlite>,
    game_id: GameId,
    owner: &KnownUser,
    replace: bool,
) -> Result<CardId> {
    if let Some(card_id) = find_card_id(&mut **transaction, game_id, owner.user_id).await? {
        if !replace {
            return Err(BingoError::Conflict(
                "That user already has a card; use `/bingo regenerate` or `/bingo reimport` to replace it"
                    .to_owned(),
            ));
        }
        sqlx::query!(
            r#"
            DELETE FROM
                bingo_cards
            WHERE
                id = ?
            "#,
            card_id.get()
        )
        .execute(&mut **transaction)
        .await?;
    }
    let owner_name = owner.to_string();
    let user_id = db_user_id(owner.user_id)?;
    let result = sqlx::query!(
        r#"
        INSERT INTO
            bingo_cards (game_id, user_id, owner_name)
        VALUES
            (?, ?, ?)
        "#,
        game_id.get(),
        user_id,
        owner_name,
    )
    .execute(&mut **transaction)
    .await?;
    Ok(result.last_insert_rowid().into())
}

async fn find_card_id<'e>(
    executor: impl SqliteExecutor<'e>,
    game_id: GameId,
    user_id: UserId,
) -> Result<Option<CardId>> {
    let user_id = db_user_id(user_id)?;
    Ok(sqlx::query_scalar!(
        r#"
        SELECT
            id
        FROM
            bingo_cards
        WHERE
            game_id = ?
            AND user_id = ?
        "#,
        game_id.get(),
        user_id,
    )
    .fetch_optional(executor)
    .await?
    .map(CardId::from))
}

async fn card_id_in(
    transaction: &mut Transaction<'_, Sqlite>,
    game_id: GameId,
    user_id: UserId,
) -> Result<CardId> {
    find_card_id(&mut **transaction, game_id, user_id)
        .await?
        .ok_or_else(|| {
            BingoError::NotFound("That user does not have a card for this game".to_owned())
        })
}

async fn fetch_active_entry(
    transaction: &mut Transaction<'_, Sqlite>,
    game_id: GameId,
    entry_number: EntryNumber,
    slug: &str,
) -> Result<(EntryId, String)> {
    sqlx::query!(
        r#"
        SELECT
            id,
            text
        FROM
            bingo_entries
        WHERE
            number = ?
            AND game_id = ?
            AND active = 1
        "#,
        entry_number.get(),
        game_id.get(),
    )
    .fetch_optional(&mut **transaction)
    .await?
    .map(|row| (row.id.into(), row.text))
    .ok_or_else(|| {
        BingoError::NotFound(format!(
            "Active entry `{entry_number}` was not found in game `{slug}`"
        ))
    })
}

async fn insert_cell(
    transaction: &mut Transaction<'_, Sqlite>,
    card_id: CardId,
    cell: NewCell<'_>,
) -> Result<()> {
    let position = i64::from(cell.position);
    let entry_id = cell.entry_id.map(EntryId::get);
    let text = cell.text.trim();
    sqlx::query!(
        r#"
        INSERT INTO
            bingo_card_cells (
                card_id,
                position,
                entry_id,
                text,
                marked,
                is_free
            )
        VALUES
            (?, ?, ?, ?, ?, ?)
        "#,
        card_id.get(),
        position,
        entry_id,
        text,
        cell.marked,
        cell.is_free,
    )
    .execute(&mut **transaction)
    .await?;
    Ok(())
}
