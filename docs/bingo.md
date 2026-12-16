# F1 bingo

Requires building with `--features bingo`. Games are isolated per chat. A chat can run multiple active games at once, for example a full-season game alongside a race-weekend game, with one default game for commands that omit a slug.

Each card has 24 entries and a pre-marked center cell (`LIGHTS OUT!` by default; admins can customize it per game). Games can also have a description shown on every card.

## Commands

Anyone in the chat:

```text
/bingo games
/bingo entries [game] (alias: list)
/bingo add <entry>
/bingo add <game> | <entry>
/bingo generate [game]
/bingo get
/bingo get all
/bingo get [game] @username
```

`/bingo get all` returns every card in the chat's default active game.

Chat administrators only:

```text
/bingo game create <slug> <name>
/bingo game delete <slug>
/bingo game activate <slug>
/bingo game close <slug>
/bingo game default <slug>
/bingo game center <slug> <text>
/bingo game description <slug> [text]

/bingo entries import <game> (alias: list import)
/bingo edit [game] <entry_number> <text>
/bingo delete [game] <entry_number>

/bingo generate [game] @username
/bingo regenerate [game] @username
/bingo reset [game] @username
/bingo card set <game> [@username] <A1-E5> <entry_number>
```

Omitting `text` from `game description` clears it. Deleting a game permanently deletes its entries and cards.

Games start in `draft`. Add at least 24 entries and activate before generating cards. Generation samples without replacement and stores the layout. Editing or deleting an entry affects future cards only; `regenerate` replaces an existing card.

If `@username` has not been seen by the bot or changed, reply to one of that user's messages and omit `@username` from `generate`, `regenerate`, `import`, `reimport`, `reset`, or `card set`.

## Interactive marking

Each card arrives as a portrait PNG with a full-text companion message and a 5x5 button grid (`A1` to `E5`). Only the card owner or a chat administrator can mark or unmark cells.

Tapping a button updates the photo, text, and keyboard. Completing any row, column, or diagonal (including center) is a bingo; the bot announces the first completed line once. Closing a game disables marking while keeping cards viewable via `/bingo get`.

Generate a deterministic local preview at `target/bingo-card-preview.png`:

```bash
just bingo-card-preview
```

## Importing an entry list

Chat administrators can attach a UTF-8 text file (one entry per line, blank lines ignored) as a document with the caption:

```text
/bingo entries import season-2026
```

Limits: 1,000 non-empty lines and 64 KiB. Duplicates are normalized and merged. Imports are transactional: any invalid entry rejects the whole file.

## Importing existing cards

Chat administrators can build a card from active game-local entry numbers (from `/bingo entries <game>`) without shuffling. Rows map to `A`-`E`, columns to `1`-`5`, center `C3` must be `*`, and marked cells take a `[x]` prefix.

Reply to the owner's message and omit `@username`:

```text
/bingo reimport 2026-season
[x] 81 | 60 | 38 | 41 | 39
66 | 55 | 67 | 77 | 43
35 | 3 | * | 17 | 1
24 | 61 | 13 | 28 | 19
63 | 30 | 37 | 29 | 33
```

If the bot already knows the owner, put `/bingo import 2026-season @driver` on the first line instead. Use `import` when no card exists and `reimport` to replace one. Fix single cells with `/bingo card set`, and set custom center text before importing (all cards in a game share it).
