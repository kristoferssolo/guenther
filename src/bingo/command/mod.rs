mod args;
mod parser;

use crate::bingo::{
    error::Result,
    model::{CELL_COUNT, EntryNumber, GameState, ImportedCell, Position},
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BingoCommand {
    Help,
    Games,
    Entries {
        slug: Option<String>,
    },
    Get {
        slug: Option<String>,
        target: Option<String>,
    },
    GetAll,
    Add {
        slug: Option<String>,
        text: String,
    },
    Game(GameAdmin),
    Entry(EntryAdmin),
    Card(CardAdmin),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GameAdmin {
    Create { slug: String, name: String },
    Delete { slug: String },
    SetState { slug: String, state: GameState },
    SetDefault { slug: String },
    SetCenter { slug: String, text: String },
    SetDescription { slug: String, description: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EntryAdmin {
    Import {
        slug: String,
    },
    Edit {
        slug: Option<String>,
        entry_number: EntryNumber,
        text: String,
    },
    Delete {
        slug: Option<String>,
        entry_number: EntryNumber,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CardAdmin {
    Generate {
        slug: Option<String>,
        target: Option<String>,
        replace: bool,
    },
    Import {
        slug: String,
        target: Option<String>,
        cells: Box<[ImportedCell; CELL_COUNT]>,
        replace: bool,
    },
    Set {
        slug: String,
        target: Option<String>,
        position: Position,
        entry_number: EntryNumber,
    },
    Reset {
        slug: Option<String>,
        target: Option<String>,
    },
}

impl BingoCommand {
    pub fn parse(input: &str) -> Result<Self> {
        parser::parse(input)
    }

    pub const fn name(&self) -> &'static str {
        match self {
            Self::Help => "help",
            Self::Games => "games",
            Self::Entries { .. } => "entries.list",
            Self::Get { .. } => "card.get",
            Self::GetAll => "card.get_all",
            Self::Add { .. } => "entry.add",
            Self::Game(command) => command.name(),
            Self::Entry(command) => command.name(),
            Self::Card(command) => command.name(),
        }
    }

    pub const fn requires_admin(&self) -> bool {
        match self {
            Self::Help
            | Self::Games
            | Self::Entries { .. }
            | Self::Get { .. }
            | Self::GetAll
            | Self::Add { .. }
            | Self::Card(CardAdmin::Generate { replace: false, .. }) => false,
            Self::Game(_) | Self::Entry(_) | Self::Card(_) => true,
        }
    }
}

impl GameAdmin {
    const fn name(&self) -> &'static str {
        match self {
            Self::Create { .. } => "game.create",
            Self::Delete { .. } => "game.delete",
            Self::SetState { .. } => "game.set_state",
            Self::SetDefault { .. } => "game.set_default",
            Self::SetCenter { .. } => "game.set_center",
            Self::SetDescription { .. } => "game.set_description",
        }
    }
}

impl EntryAdmin {
    const fn name(&self) -> &'static str {
        match self {
            Self::Import { .. } => "entry.import",
            Self::Edit { .. } => "entry.edit",
            Self::Delete { .. } => "entry.delete",
        }
    }
}

impl CardAdmin {
    const fn name(&self) -> &'static str {
        match self {
            Self::Generate { replace: false, .. } => "card.generate",
            Self::Generate { replace: true, .. } => "card.regenerate",
            Self::Import { replace: false, .. } => "card.import",
            Self::Import { replace: true, .. } => "card.reimport",
            Self::Set { .. } => "card.set_cell",
            Self::Reset { .. } => "card.reset",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use claims::{assert_err, assert_ok, assert_ok_eq, assert_some};
    use std::assert_matches;

    #[test]
    fn parses_entry_add_with_optional_game() {
        assert_ok_eq!(
            BingoCommand::parse("add safety car"),
            BingoCommand::Add {
                slug: None,
                text: "safety car".to_owned()
            }
        );
        assert_ok_eq!(
            BingoCommand::parse("add 2026-season | safety car"),
            BingoCommand::Add {
                slug: Some("2026-season".to_owned()),
                text: "safety car".to_owned()
            }
        );
    }

    #[test]
    fn parses_marked_import_grid() {
        let input = "import 2026-season @driver\n[x] 81 | 60 | 38 | 41 | 39\n66 | 55 | 67 | 77 | 43\n35 | 3 | * | 17 | 1\n24 | 61 | 13 | 28 | 19\n63 | 30 | 37 | 29 | 33";
        let command = assert_ok!(BingoCommand::parse(input));
        assert_matches!(&command, BingoCommand::Card(CardAdmin::Import { .. }));
        let BingoCommand::Card(CardAdmin::Import { cells, .. }) = command else {
            return;
        };
        let first = assert_some!(cells.first());
        let free = assert_some!(cells.get(Position::FREE.index()));
        assert!(first.marked);
        assert_eq!(first.entry_number, Some(assert_ok!("81".parse())));
        assert!(free.marked);
        assert!(free.is_free);
        assert_eq!(free.entry_number, None);
    }

    #[test]
    fn rejects_malformed_import() {
        assert_err!(BingoCommand::parse("import season\nA | B"));
        assert_err!(BingoCommand::parse(
            "import season\nA | 2 | 3 | 4 | 5\n6 | 7 | 8 | 9 | 10\n11 | 12 | * | 14 | 15\n16 | 17 | 18 | 19 | 20\n21 | 22 | 23 | 24 | 25"
        ));
    }

    #[test]
    fn parses_card_targets_with_and_without_game() {
        assert_ok_eq!(
            BingoCommand::parse("generate @driver"),
            BingoCommand::Card(CardAdmin::Generate {
                slug: None,
                target: Some("@driver".to_owned()),
                replace: false,
            })
        );
        assert_ok_eq!(
            BingoCommand::parse("get australian-gp @driver"),
            BingoCommand::Get {
                slug: Some("australian-gp".to_owned()),
                target: Some("@driver".to_owned()),
            }
        );
    }

    #[test]
    fn parses_get_all_without_admin_privileges() {
        let command = assert_ok!(BingoCommand::parse("get all"));
        assert_eq!(command, BingoCommand::GetAll);
        assert!(!command.requires_admin());
        assert_err!(BingoCommand::parse("get all extra"));
    }

    #[test]
    fn rejects_trailing_target_words() {
        assert_err!(BingoCommand::parse("get season @driver extra"));
        assert_err!(BingoCommand::parse("generate season driver"));
    }

    #[test]
    fn validates_card_position_while_parsing() {
        assert_err!(BingoCommand::parse("card set season Z9 42"));
        assert_ok_eq!(
            BingoCommand::parse("card set season C2 42"),
            BingoCommand::Card(CardAdmin::Set {
                slug: "season".to_owned(),
                target: None,
                position: assert_ok!("C2".parse()),
                entry_number: assert_ok!("42".parse()),
            })
        );
        assert_ok_eq!(
            BingoCommand::parse("card set season @driver C2 42"),
            BingoCommand::Card(CardAdmin::Set {
                slug: "season".to_owned(),
                target: Some("@driver".to_owned()),
                position: assert_ok!("C2".parse()),
                entry_number: assert_ok!("42".parse()),
            })
        );
        assert_err!(BingoCommand::parse("card set season C2 incident"));
        assert_err!(BingoCommand::parse("card set season C2 42 trailing"));
    }

    #[test]
    fn adding_entries_does_not_require_an_administrator() {
        let add = assert_ok!(BingoCommand::parse("add safety car"));
        let generate = assert_ok!(BingoCommand::parse("generate season"));
        let regenerate = assert_ok!(BingoCommand::parse("regenerate season"));
        let reset = assert_ok!(BingoCommand::parse("reset season @driver"));
        let edit = assert_ok!(BingoCommand::parse("edit season 1 red flag"));

        assert!(!add.requires_admin());
        assert!(!generate.requires_admin());
        assert!(regenerate.requires_admin());
        assert!(reset.requires_admin());
        assert!(edit.requires_admin());
    }

    #[test]
    fn parses_game_scoped_entry_edits_and_deletions() {
        assert_ok_eq!(
            BingoCommand::parse("edit 1 red flag"),
            BingoCommand::Entry(EntryAdmin::Edit {
                slug: None,
                entry_number: assert_ok!("1".parse()),
                text: "red flag".to_owned(),
            })
        );
        assert_ok_eq!(
            BingoCommand::parse("edit sprint 1 red flag"),
            BingoCommand::Entry(EntryAdmin::Edit {
                slug: Some("sprint".to_owned()),
                entry_number: assert_ok!("1".parse()),
                text: "red flag".to_owned(),
            })
        );
        assert_ok_eq!(
            BingoCommand::parse("delete sprint 1"),
            BingoCommand::Entry(EntryAdmin::Delete {
                slug: Some("sprint".to_owned()),
                entry_number: assert_ok!("1".parse()),
            })
        );
        assert_err!(BingoCommand::parse("delete sprint 0"));
    }

    #[test]
    fn accepts_entries_up_to_128_characters() {
        assert_ok_eq!(
            BingoCommand::parse(&format!("add {}", "x".repeat(128))),
            BingoCommand::Add {
                slug: None,
                text: "x".repeat(128),
            }
        );
    }

    #[test]
    fn list_is_an_alias_for_entries() {
        assert_ok_eq!(
            BingoCommand::parse("list"),
            BingoCommand::Entries { slug: None }
        );
        assert_ok_eq!(
            BingoCommand::parse("list season"),
            BingoCommand::Entries {
                slug: Some("season".to_owned())
            }
        );
        assert_ok_eq!(
            BingoCommand::parse("list import season"),
            BingoCommand::Entry(EntryAdmin::Import {
                slug: "season".to_owned()
            })
        );
    }

    #[test]
    fn parses_admin_entry_file_imports() {
        let command = assert_ok!(BingoCommand::parse("entries import season-2026"));

        assert_eq!(
            command,
            BingoCommand::Entry(EntryAdmin::Import {
                slug: "season-2026".to_owned()
            })
        );
        assert!(command.requires_admin());
        assert_err!(BingoCommand::parse("entries import"));
    }

    #[test]
    fn parses_setting_and_clearing_game_descriptions() {
        assert_ok_eq!(
            BingoCommand::parse("game description season Welcome to 2026"),
            BingoCommand::Game(GameAdmin::SetDescription {
                slug: "season".to_owned(),
                description: "Welcome to 2026".to_owned(),
            })
        );
        assert_ok_eq!(
            BingoCommand::parse("game description season"),
            BingoCommand::Game(GameAdmin::SetDescription {
                slug: "season".to_owned(),
                description: String::new(),
            })
        );
        assert_err!(BingoCommand::parse("game description"));
    }

    #[test]
    fn parses_game_deletion_as_an_admin_command() {
        let command = assert_ok!(BingoCommand::parse("game delete season"));
        assert_eq!(
            command,
            BingoCommand::Game(GameAdmin::Delete {
                slug: "season".to_owned(),
            })
        );
        assert!(command.requires_admin());
        assert_err!(BingoCommand::parse("game delete"));
        assert_err!(BingoCommand::parse("game delete season trailing"));
    }
}
