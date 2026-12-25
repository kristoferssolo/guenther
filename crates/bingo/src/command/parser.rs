use crate::{
    command::{BingoCommand, CardAdmin, EntryAdmin, GameAdmin},
    error::{BingoError, Result},
    model::{EntryNumber, GRID_SIDE, GameState, ImportedCell, Position, REQUIRED_ENTRIES},
};
use guenther_core::utils::split_first_word;

pub fn parse(input: &str) -> Result<BingoCommand> {
    let (head, rest) = split_first_word(input);
    match head.to_ascii_lowercase().as_str() {
        "" | "help" => Ok(BingoCommand::Help),
        "games" => Ok(BingoCommand::Games),
        "game" => parse_game(rest),
        "entries" | "list" => parse_entries(rest),
        "add" => parse_add(rest),
        "edit" => parse_edit(rest),
        "delete" => parse_delete(rest),
        "generate" | "regenerate" => {
            let (slug, target) = parse_slug_and_target(rest, "generate [game] [@user]")?;
            Ok(BingoCommand::Card(CardAdmin::Generate {
                slug,
                target,
                replace: head.eq_ignore_ascii_case("regenerate"),
            }))
        }
        "get" if rest.eq_ignore_ascii_case("all") => Ok(BingoCommand::GetAll),
        "get" => {
            let (slug, target) = parse_slug_and_target(rest, "get [game] [@user]")?;
            Ok(BingoCommand::Get { slug, target })
        }
        "import" => parse_import(rest, false),
        "reimport" => parse_import(rest, true),
        "card" => parse_card(rest),
        "reset" => {
            let (slug, target) = parse_slug_and_target(rest, "reset [game] [@user]")?;
            Ok(BingoCommand::Card(CardAdmin::Reset { slug, target }))
        }
        _ => Err(BingoError::InvalidCommand(format!(
            "Unknown bingo command `{head}`; use /bingo help"
        ))),
    }
}

fn parse_entries(input: &str) -> Result<BingoCommand> {
    let (action, rest) = split_first_word(input);
    if action.eq_ignore_ascii_case("import") {
        return Ok(BingoCommand::Entry(EntryAdmin::Import {
            slug: required_word(rest, "entries import <game>")?.to_owned(),
        }));
    }
    let trimmed = input.trim();
    Ok(BingoCommand::Entries {
        slug: (!trimmed.is_empty()).then(|| trimmed.to_owned()),
    })
}

fn parse_game(input: &str) -> Result<BingoCommand> {
    let (action, rest) = split_first_word(input);
    match action.to_ascii_lowercase().as_str() {
        "create" => {
            let (slug, name) = required_pair(rest, "game create <slug> <name>")?;
            Ok(BingoCommand::Game(GameAdmin::Create {
                slug: slug.to_owned(),
                name: name.to_owned(),
            }))
        }
        "delete" => Ok(BingoCommand::Game(GameAdmin::Delete {
            slug: required_word(rest, "game delete <slug>")?.to_owned(),
        })),
        "activate" => Ok(BingoCommand::Game(GameAdmin::SetState {
            slug: required_word(rest, "game activate <slug>")?.to_owned(),
            state: GameState::Active,
        })),
        "close" => Ok(BingoCommand::Game(GameAdmin::SetState {
            slug: required_word(rest, "game close <slug>")?.to_owned(),
            state: GameState::Closed,
        })),
        "default" => Ok(BingoCommand::Game(GameAdmin::SetDefault {
            slug: required_word(rest, "game default <slug>")?.to_owned(),
        })),
        "center" => {
            let (slug, text) = required_pair(rest, "game center <slug> <text>")?;
            Ok(BingoCommand::Game(GameAdmin::SetCenter {
                slug: slug.to_owned(),
                text: text.to_owned(),
            }))
        }
        "description" => {
            let (slug, description) = split_first_word(rest);
            if slug.is_empty() {
                return Err(usage("game description <slug> [text]"));
            }
            Ok(BingoCommand::Game(GameAdmin::SetDescription {
                slug: slug.to_owned(),
                description: description.to_owned(),
            }))
        }
        _ => Err(usage(
            "game <create|delete|activate|close|default|center|description> ...",
        )),
    }
}

fn parse_add(input: &str) -> Result<BingoCommand> {
    let (slug, text) = if let Some((slug, text)) = input.split_once('|') {
        (
            Some(required_word(slug, "add <slug> | <entry>")?.to_owned()),
            text.trim(),
        )
    } else {
        (None, input.trim())
    };
    Ok(BingoCommand::Add {
        slug,
        text: text.to_owned(),
    })
}

fn parse_edit(input: &str) -> Result<BingoCommand> {
    const USAGE: &str = "edit [game] <entry_number> <text>";
    let (first, rest) = required_pair(input, USAGE)?;
    let (slug, raw_number, text) = if first.chars().all(|character| character.is_ascii_digit()) {
        (None, first, rest)
    } else {
        let (raw_number, text) = required_pair(rest, USAGE)?;
        (Some(first.to_owned()), raw_number, text)
    };
    Ok(BingoCommand::Entry(EntryAdmin::Edit {
        slug,
        entry_number: parse_entry_number(raw_number)?,
        text: text.to_owned(),
    }))
}

fn parse_delete(input: &str) -> Result<BingoCommand> {
    const USAGE: &str = "delete [game] <entry_number>";
    let (first, rest) = split_first_word(input);
    let (slug, raw_number) = if rest.is_empty() {
        (None, required_word(first, USAGE)?)
    } else {
        (Some(first.to_owned()), required_word(rest, USAGE)?)
    };
    Ok(BingoCommand::Entry(EntryAdmin::Delete {
        slug,
        entry_number: parse_entry_number(raw_number)?,
    }))
}

fn parse_import(input: &str, replace: bool) -> Result<BingoCommand> {
    const USAGE: &str = "import <slug> [@user] followed by five grid rows";
    let mut lines = input.lines();
    let header = lines.next().unwrap_or_default();
    let (Some(slug), target) = parse_slug_and_target(header, USAGE)? else {
        return Err(usage(USAGE));
    };
    let grid: Vec<_> = lines.collect();
    if grid.len() != GRID_SIDE {
        return Err(BingoError::InvalidCommand(format!(
            "A card import must contain exactly {GRID_SIDE} grid rows"
        )));
    }

    let mut cells = Vec::with_capacity(REQUIRED_ENTRIES);
    let mut positions = Position::iter();
    for (row_index, row) in grid.into_iter().enumerate() {
        let columns: Vec<_> = row.split('|').collect();
        if columns.len() != GRID_SIDE {
            return Err(BingoError::InvalidCommand(format!(
                "Import row {} must contain exactly {GRID_SIDE} `|`-separated cells",
                row_index.saturating_add(1)
            )));
        }
        for (raw, position) in columns.into_iter().zip(positions.by_ref()) {
            let raw = raw.trim();
            let (marked, value) = raw
                .strip_prefix("[x]")
                .or_else(|| raw.strip_prefix("[X]"))
                .map_or((false, raw), |value| (true, value.trim()));
            if position == Position::FREE {
                if value != "*" {
                    return Err(BingoError::InvalidCommand(
                        "The center import cell (C3) must be `*`".to_owned(),
                    ));
                }
            } else {
                cells.push(ImportedCell {
                    number: parse_entry_number(value)?,
                    marked,
                });
            }
        }
    }

    let cells = Box::<[ImportedCell; REQUIRED_ENTRIES]>::try_from(cells).map_err(|_| {
        BingoError::InvalidCommand(format!(
            "An imported card must contain {REQUIRED_ENTRIES} entries"
        ))
    })?;
    Ok(BingoCommand::Card(CardAdmin::Import {
        slug,
        target,
        cells,
        replace,
    }))
}

fn parse_card(input: &str) -> Result<BingoCommand> {
    const USAGE: &str = "card set <slug> [@user] <cell> <entry_number>";

    let (action, rest) = split_first_word(input);
    if !action.eq_ignore_ascii_case("set") {
        return Err(usage("card set <slug> [@user] <A1-E5> <entry_number>"));
    }

    let mut parts = rest.split_whitespace();
    let slug = parts.next().ok_or_else(|| usage(USAGE))?;
    let next = parts.next().ok_or_else(|| usage(USAGE))?;
    let (target, coordinate) = if is_target_token(next) {
        (
            Some(next.to_owned()),
            parts.next().ok_or_else(|| usage(USAGE))?,
        )
    } else {
        (None, next)
    };
    let position = coordinate.parse()?;
    let raw_entry_number = parts.next().ok_or_else(|| usage(USAGE))?;
    if parts.next().is_some() {
        return Err(usage(USAGE));
    }
    Ok(BingoCommand::Card(CardAdmin::Set {
        slug: slug.to_owned(),
        target,
        position,
        entry_number: parse_entry_number(raw_entry_number)?,
    }))
}

fn parse_entry_number(raw: &str) -> Result<EntryNumber> {
    raw.parse()
        .map_err(|_| BingoError::InvalidCommand(format!("Invalid entry number `{raw}`")))
}

fn parse_slug_and_target(input: &str, expected: &str) -> Result<(Option<String>, Option<String>)> {
    let mut words = input.split_whitespace();
    match (words.next(), words.next(), words.next()) {
        (None, None, None) => Ok((None, None)),
        (Some(target), None, None) if is_target_token(target) => {
            Ok((None, Some(target.to_owned())))
        }
        (Some(slug), None, None) => Ok((Some(slug.to_owned()), None)),
        (Some(slug), Some(target), None) if is_target_token(target) => {
            Ok((Some(slug.to_owned()), Some(target.to_owned())))
        }
        _ => Err(usage(expected)),
    }
}

fn required_pair<'a>(input: &'a str, expected: &str) -> Result<(&'a str, &'a str)> {
    let (first, rest) = split_first_word(input);
    if first.is_empty() || rest.is_empty() {
        return Err(usage(expected));
    }
    Ok((first, rest))
}

fn required_word<'a>(input: &'a str, expected: &str) -> Result<&'a str> {
    let word = input.trim();
    if word.is_empty() || word.contains(char::is_whitespace) {
        return Err(usage(expected));
    }
    Ok(word)
}

fn is_target_token(word: &str) -> bool {
    word.starts_with('@') || (!word.is_empty() && word.chars().all(|value| value.is_ascii_digit()))
}

fn usage(expected: &str) -> BingoError {
    BingoError::InvalidCommand(format!("Usage: /bingo {expected}"))
}
