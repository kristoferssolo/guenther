use crate::{
    error::{BingoError, Result},
    model::{CELL_COUNT, Card, CardCell, CardId, Game, GameId, KnownUser, Position},
    store::user_id_from_db,
};
use sqlx::SqliteConnection;
use std::{cmp::Ordering, collections::HashMap};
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
    position: i64,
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

/// Fetch every card in `game_id` with its cells in two SQLite queries.
pub async fn fetch_cards(connection: &mut SqliteConnection, game_id: GameId) -> Result<Vec<Card>> {
    let card_rows = sqlx::query_as!(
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
            c.game_id = ?
        ORDER BY
            c.id
        "#,
        game_id.get(),
    )
    .fetch_all(&mut *connection)
    .await?;
    if card_rows.is_empty() {
        return Ok(Vec::new());
    }
    let cell_rows = sqlx::query!(
        r#"
        SELECT
            cells.card_id,
            cells.position,
            cells.text,
            cells.marked AS `marked: bool`,
            cells.is_free AS `is_free: bool`
        FROM
            bingo_card_cells AS cells
            JOIN bingo_cards AS c ON c.id = cells.card_id
        WHERE
            c.game_id = ?
        ORDER BY
            cells.card_id,
            cells.position
        "#,
        game_id.get(),
    )
    .fetch_all(connection)
    .await?;

    let mut cells_by_card: HashMap<i64, Vec<CellRow>> = HashMap::with_capacity(card_rows.len());
    for row in cell_rows {
        cells_by_card
            .entry(row.card_id)
            .or_insert_with(|| Vec::with_capacity(CELL_COUNT))
            .push(CellRow {
                position: row.position,
                text: row.text,
                marked: row.marked,
                is_free: row.is_free,
            });
    }

    card_rows
        .into_iter()
        .map(|row| {
            let cells = cells_by_card.remove(&row.card_id).unwrap_or_default();
            row.into_card(convert_cells(cells)?)
        })
        .collect()
}

async fn fetch_cells(
    connection: &mut SqliteConnection,
    card_id: CardId,
) -> Result<[CardCell; CELL_COUNT]> {
    let rows = sqlx::query_as!(
        CellRow,
        r#"
        SELECT
            position,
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

/// Converts rows sorted by position into a card's cells, rejecting missing, extra or duplicate
/// cells.
fn convert_cells(rows: Vec<CellRow>) -> Result<[CardCell; CELL_COUNT]> {
    let cells = rows
        .into_iter()
        .enumerate()
        .map(|(index, row)| {
            let position = Position::try_from(row.position)
                .map_err(|_| BingoError::invalid_stored("bingo cell position", &row.position))?;
            match position.index().cmp(&index) {
                Ordering::Less => {
                    return Err(BingoError::InvalidCardLayout(format!(
                        "Cell {position} appears more than once"
                    )));
                }
                Ordering::Greater => {
                    return Err(BingoError::InvalidCardLayout(format!(
                        "Missing cell before {position}"
                    )));
                }
                Ordering::Equal => {}
            }
            Ok(CardCell {
                position,
                text: row.text,
                marked: row.marked,
                is_free: row.is_free,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    <[CardCell; CELL_COUNT]>::try_from(cells).map_err(|cells| {
        BingoError::InvalidCardLayout(format!(
            "Expected {CELL_COUNT} cells, found {}",
            cells.len()
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use claims::{assert_ok, assert_some};
    use std::assert_matches;

    fn rows() -> Vec<CellRow> {
        (0..CELL_COUNT)
            .map(|index| CellRow {
                position: assert_ok!(i64::try_from(index)),
                text: format!("Cell {index}"),
                marked: false,
                is_free: false,
            })
            .collect()
    }

    #[test]
    fn indexes_cells_by_stored_position() {
        let cells = assert_ok!(convert_cells(rows()));
        assert_eq!(cells[0].position.to_string(), "A1");
        assert_eq!(cells[CELL_COUNT - 1].position.to_string(), "E5");
    }

    #[test]
    fn rejects_missing_cells() {
        let mut missing = rows();
        missing.pop();
        assert_matches!(
            convert_cells(missing),
            Err(BingoError::InvalidCardLayout(_))
        );

        let mut gap = rows();
        gap.remove(1);
        assert_matches!(convert_cells(gap), Err(BingoError::InvalidCardLayout(_)));
    }

    #[test]
    fn rejects_duplicate_and_extra_cells() {
        let mut duplicate = rows();
        assert_some!(duplicate.get_mut(1)).position = 0;
        assert_matches!(
            convert_cells(duplicate),
            Err(BingoError::InvalidCardLayout(_))
        );

        let mut extra = rows();
        extra.push(CellRow {
            position: 24,
            text: String::new(),
            marked: false,
            is_free: false,
        });
        assert_matches!(convert_cells(extra), Err(BingoError::InvalidCardLayout(_)));
    }
}
