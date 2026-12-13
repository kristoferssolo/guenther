use crate::error::{BingoError, Result};
use std::{fmt, num::ParseIntError, str::FromStr};
use strum::{AsRefStr, Display, EnumString};
use teloxide::types::{ChatId, User, UserId};

pub const GRID_SIDE: usize = 5;
pub const CELL_COUNT: usize = GRID_SIDE * GRID_SIDE;
pub const REQUIRED_ENTRIES: usize = CELL_COUNT - 1;
pub const MAX_ENTRY_CHARS: usize = 128;
pub const MAX_GAME_DESCRIPTION_CHARS: usize = 256;
// `as_conversions` forbids deriving this from `GRID_SIDE` in a const.
const GRID_SIDE_U8: u8 = 5;
const CELL_COUNT_U8: u8 = GRID_SIDE_U8 * GRID_SIDE_U8;

macro_rules! define_id {
    ($name:ident) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub struct $name(i64);

        impl $name {
            pub const fn get(self) -> i64 {
                self.0
            }
        }

        impl From<i64> for $name {
            fn from(value: i64) -> Self {
                Self(value)
            }
        }

        impl FromStr for $name {
            type Err = ParseIntError;

            fn from_str(value: &str) -> std::result::Result<Self, Self::Err> {
                value.parse().map(Self)
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                self.0.fmt(formatter)
            }
        }
    };
}

define_id!(CardId);
define_id!(EntryId);
define_id!(GameId);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct EntryNumber(i64);

impl EntryNumber {
    pub const fn get(self) -> i64 {
        self.0
    }
}

impl TryFrom<i64> for EntryNumber {
    type Error = BingoError;

    fn try_from(value: i64) -> Result<Self> {
        if value.is_positive() {
            Ok(Self(value))
        } else {
            Err(BingoError::invalid_stored("bingo entry number", &value))
        }
    }
}

impl FromStr for EntryNumber {
    type Err = BingoError;

    fn from_str(value: &str) -> Result<Self> {
        value
            .parse::<i64>()
            .ok()
            .and_then(|number| Self::try_from(number).ok())
            .ok_or_else(|| {
                BingoError::InvalidCommand("Entry numbers must be positive integers".to_owned())
            })
    }
}

impl fmt::Display for EntryNumber {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Position(u8);

impl Position {
    pub const FREE: Self = Self(CELL_COUNT_U8 / 2);

    pub fn index(self) -> usize {
        usize::from(self.0)
    }

    pub fn iter() -> impl ExactSizeIterator<Item = Self> {
        (0..CELL_COUNT_U8).map(Self)
    }
}

impl TryFrom<i64> for Position {
    type Error = BingoError;

    fn try_from(index: i64) -> Result<Self> {
        usize::try_from(index)
            .map_err(|_| BingoError::InvalidCommand(format!("Invalid cell position `{index}`")))?
            .try_into()
    }
}

impl TryFrom<usize> for Position {
    type Error = BingoError;

    fn try_from(index: usize) -> Result<Self> {
        u8::try_from(index)
            .ok()
            .filter(|index| *index < CELL_COUNT_U8)
            .map(Self)
            .ok_or_else(|| BingoError::InvalidCommand(format!("Invalid cell position `{index}`")))
    }
}

impl From<Position> for i64 {
    fn from(position: Position) -> Self {
        Self::from(position.0)
    }
}

impl FromStr for Position {
    type Err = BingoError;

    fn from_str(raw: &str) -> Result<Self> {
        let normalized = raw.trim().to_ascii_uppercase();
        let mut bytes = normalized.bytes();
        let (Some(row @ b'A'..=b'E'), Some(column @ b'1'..=b'5'), None) =
            (bytes.next(), bytes.next(), bytes.next())
        else {
            return Err(BingoError::InvalidCommand(format!(
                "Invalid cell `{raw}`; expected A1 through E5"
            )));
        };

        Ok(Self(
            row.saturating_sub(b'A')
                .saturating_mul(GRID_SIDE_U8)
                .saturating_add(column.saturating_sub(b'1')),
        ))
    }
}

impl fmt::Display for Position {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let row = char::from(b'A'.saturating_add(self.0 / GRID_SIDE_U8));
        let column = (self.0 % GRID_SIDE_U8).saturating_add(1);
        write!(formatter, "{row}{column}")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnownUser {
    pub user_id: UserId,
    pub username: Option<String>,
    pub display_name: String,
}

impl From<&User> for KnownUser {
    fn from(user: &User) -> Self {
        Self {
            user_id: user.id,
            username: user.username.clone(),
            display_name: user.full_name(),
        }
    }
}

impl fmt::Display for KnownUser {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.username {
            Some(name) => write!(formatter, "@{name}"),
            None => formatter.write_str(&self.display_name),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub id: EntryId,
    pub number: EntryNumber,
    pub game_id: GameId,
    pub text: String,
}

pub fn normalize_entry(text: &str) -> String {
    let mut normalized = String::with_capacity(text.len());
    for (index, word) in text.split_whitespace().enumerate() {
        if index > 0 {
            normalized.push(' ');
        }
        normalized.extend(word.chars().flat_map(char::to_lowercase));
    }
    normalized
}

/// Lifecycle of a game; the lowercase names are stored in `bingo_games.state`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, AsRefStr, Display, EnumString)]
#[strum(
    serialize_all = "lowercase",
    parse_err_ty = BingoError,
    parse_err_fn = invalid_stored_game_state
)]
pub enum GameState {
    Draft,
    Active,
    Closed,
}

fn invalid_stored_game_state(value: &str) -> BingoError {
    BingoError::invalid_stored("game state", value)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Game {
    pub id: GameId,
    pub chat_id: ChatId,
    pub slug: String,
    pub name: String,
    pub description: String,
    pub center_text: String,
    pub state: GameState,
    pub is_default: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CardCell {
    pub position: Position,
    pub text: String,
    pub marked: bool,
    pub is_free: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Card {
    pub id: CardId,
    pub game: Game,
    pub owner: KnownUser,
    pub bingo_announced: bool,
    pub cells: [CardCell; CELL_COUNT],
}

impl Card {
    pub fn has_bingo(&self) -> bool {
        has_bingo(&self.cells)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImportedCell {
    Free,
    Entry { number: EntryNumber, marked: bool },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToggleResult {
    pub card: Card,
    pub newly_completed: bool,
}

pub fn has_bingo(cells: &[CardCell; CELL_COUNT]) -> bool {
    let (rows, _) = cells.as_chunks::<GRID_SIDE>();
    rows.iter().any(|row| row.iter().all(|cell| cell.marked))
        || (0..GRID_SIDE).any(|column| {
            rows.iter()
                .all(|row| row.get(column).is_some_and(|cell| cell.marked))
        })
        || rows
            .iter()
            .enumerate()
            .all(|(row, cells)| cells.get(row).is_some_and(|cell| cell.marked))
        || rows
            .iter()
            .zip((0..GRID_SIDE).rev())
            .all(|(cells, column)| cells.get(column).is_some_and(|cell| cell.marked))
}

#[cfg(test)]
mod tests {
    use super::*;
    use claims::{assert_err, assert_ok, assert_ok_eq};
    use std::assert_matches;

    #[test]
    fn identifiers_parse_and_display() {
        assert_ok_eq!("42".parse::<CardId>(), CardId::from(42));
        assert_ok_eq!("42".parse::<EntryId>(), EntryId::from(42));
        let entry_number = assert_ok!(EntryNumber::try_from(42));
        assert_ok_eq!("42".parse::<EntryNumber>(), entry_number);
        assert_err!("0".parse::<EntryNumber>());
        assert_err!("-1".parse::<EntryNumber>());
        assert_ok_eq!("42".parse::<GameId>(), GameId::from(42));
        assert_eq!(CardId::from(42).to_string(), "42");
    }

    #[test]
    fn coordinates_round_trip() {
        assert_ok_eq!("a1".parse::<Position>(), Position(0));
        assert_ok_eq!("E5".parse::<Position>(), Position(24));
        assert_err!("F1".parse::<Position>());
    }

    #[test]
    fn normalizes_whitespace_and_case() {
        assert_eq!(normalize_entry("  Safety\tCAR  "), "safety car");
        assert_eq!(normalize_entry(""), "");
    }

    #[test]
    fn game_state_parse_is_case_sensitive() {
        assert_matches!(
            "Active".parse::<GameState>(),
            Err(BingoError::InvalidStored { field: "game state", value }) if value == "Active"
        );
    }

    #[test]
    fn detects_rows_columns_and_diagonals() {
        let cells = |marked: &[usize]| -> [CardCell; CELL_COUNT] {
            std::array::from_fn(|index| {
                let position = assert_ok!(Position::try_from(index));
                CardCell {
                    position,
                    text: position.to_string(),
                    marked: marked.contains(&index),
                    is_free: position == Position::FREE,
                }
            })
        };
        assert!(has_bingo(&cells(&[0, 1, 2, 3, 4])));
        assert!(has_bingo(&cells(&[2, 7, 12, 17, 22])));
        assert!(has_bingo(&cells(&[0, 6, 12, 18, 24])));
        assert!(has_bingo(&cells(&[4, 8, 12, 16, 20])));
        assert!(!has_bingo(&cells(&[0, 1, 2, 3])));
    }
}
