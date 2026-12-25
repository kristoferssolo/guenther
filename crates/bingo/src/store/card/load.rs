use crate::{
    error::{BingoError, Result},
    model::{CELL_COUNT, Card, CardCell, CardId, Game, KnownUser, Position},
    store::user_id_from_db,
};
use sqlx::SqliteConnection;
use teloxide::types::ChatId;

#[derive(Debug)]
struct CardRow {
    card_id: i64,
    user_id: i64,
    owner_name: String,
    bingo_announced: bool,
    game_id: i64,
    chat_id: i64,
    slug: String,
    game_name: String,
    description: String,
    center_text: String,
    state: String,
    is_default: bool,
    known_username: Option<String>,
    known_display_name: Option<String>,
}

impl CardRow {
    fn into_card(self, cells: [CardCell; CELL_COUNT]) -> Result<Card> {
        let (username, display_name) = self.known_display_name.map_or_else(
            || (None, self.owner_name),
            |display_name| (self.known_username, display_name),
        );
        let owner = KnownUser {
            user_id: user_id_from_db(self.user_id)?,
            username,
            display_name,
        };

        Ok(Card {
            id: self.card_id.into(),
            game: Game {
                id: self.game_id.into(),
                chat_id: ChatId(self.chat_id),
                slug: self.slug,
                name: self.game_name,
                description: self.description,
                center_text: self.center_text,
                state: self.state.parse()?,
                is_default: self.is_default,
            },
            owner,
            bingo_announced: self.bingo_announced,
            cells,
        })
    }
}

#[derive(Debug)]
struct CellRow {
    text: String,
    marked: bool,
    is_free: bool,
}

/// The error for a card that does not exist, also used for cards outside the caller's chat so
/// their ids are not revealed.
pub fn card_not_found() -> BingoError {
    BingoError::NotFound("That bingo card no longer exists".to_owned())
}

pub async fn fetch_card(connection: &mut SqliteConnection, card_id: CardId) -> Result<Card> {
    let row = sqlx::query_as!(
        CardRow,
        r#"
        SELECT
            c.id AS card_id,
            c.user_id,
            c.owner_name,
            c.bingo_announced AS `bingo_announced: bool`,
            g.id AS game_id,
            g.chat_id,
            g.slug,
            g.name AS game_name,
            g.description,
            g.center_text,
            g.state,
            g.is_default AS `is_default: bool`,
            u.username AS `known_username?`,
            u.display_name AS `known_display_name?`
        FROM
            bingo_cards c
            JOIN bingo_games g ON g.id = c.game_id
            LEFT JOIN bingo_users u ON u.chat_id = g.chat_id
            AND u.user_id = c.user_id
        WHERE
            c.id = ?
        "#,
        card_id.get(),
    )
    .fetch_optional(&mut *connection)
    .await?
    .ok_or_else(card_not_found)?;
    let cells = fetch_cells(connection, card_id).await?;
    row.into_card(cells)
}

async fn fetch_cells(
    connection: &mut SqliteConnection,
    card_id: CardId,
) -> Result<[CardCell; CELL_COUNT]> {
    let rows = sqlx::query_as!(
        CellRow,
        r#"
        SELECT
            text,
            marked AS `marked: bool`,
            is_free AS `is_free: bool`
        FROM
            bingo_card_cells
        WHERE
            card_id = ?
        ORDER BY
            position
        "#,
        card_id.get(),
    )
    .fetch_all(connection)
    .await?;
    convert_cells(rows)
}

/// Converts the rows of a card, sorted by their unique position, into its cells
fn convert_cells(rows: Vec<CellRow>) -> Result<[CardCell; CELL_COUNT]> {
    let found = rows.len();
    let cells: Vec<CardCell> = Position::iter()
        .zip(rows)
        .map(|(position, row)| CardCell {
            position,
            text: row.text,
            marked: row.marked,
            is_free: row.is_free,
        })
        .collect();
    cells.try_into().map_err(|_| {
        BingoError::InvalidCardLayout(format!("Expected {CELL_COUNT} cells, found {found}"))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::assert_matches;

    #[test]
    fn rejects_missing_cells() {
        let rows = (1..CELL_COUNT)
            .map(|index| CellRow {
                text: format!("Cell {index}"),
                marked: false,
                is_free: false,
            })
            .collect();
        assert_matches!(convert_cells(rows), Err(BingoError::InvalidCardLayout(_)));
    }
}
