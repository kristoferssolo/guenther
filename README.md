# Guenther

Guenther is a self-hosted Rust Telegram bot that takes social media links and sends back the media instead of making people click through the usual nonsense.

Supported platforms:

- Instagram posts, reels, and TV posts, including photos and galleries
- Reddit image and video posts, including `/s/` share links
- TikTok short links
- X/Twitter posts, including text extraction for image-only posts
- YouTube Shorts

## Features

- Downloads public media from supported links in message text or captions in order, skips duplicates, and serves repeat links from Telegram's servers using cached `file_id`s.
- Shrinks oversized videos and photos to Telegram's upload limit, linking to the source when items still do not fit.
- Captions media from `comments.txt` or an optional LLM, answers replies and `@username` mentions in character, supports `/analysis`, and sends stickers from a configured set.
- Answers bare mentions in groups with the recent chat as context, and learns its style in each group from the answers that got good reactions.
- Optionally keeps [short notes](docs/commands.md#long-term-memory) on each chat and its members, such as favourite drivers and running jokes, for its captions and replies.
- Logs delivered links per chat for `/stats` and records group messages and edits, plus reactions where it is a chat admin, for a per-person chat Wrapped Mini App.
- Reports F1 schedules, countdowns, and standings, and tracks per-chat podium predictions with `/predict` and `/predictions`.
- Runs concurrent season and race-weekend F1 bingo games with interactive 5x5 cards.
- Answers inline queries with cached voice lines from `voice_lines.toml` and can capture incoming voice and audio messages.
- Uses a private Cobalt instance for downloads, with optional cookies for Instagram reels and Reddit video.

## Quick start

### Requirements

- [Cobalt](https://github.com/imputnet/cobalt) for social media downloads
- `ffmpeg` and `ffprobe` for shrinking media, voice-line capture, and LLM video frames
- A Telegram bot token in `TELOXIDE_TOKEN`
- SQLite, created and migrated automatically at `data/bingo.sqlite3` by default

Local builds also need [rustup](https://rustup.rs/) 1.28 or later, with its `cargo` proxy on `PATH`, and [mise](https://mise.jdx.dev). Activate mise in your shell or prefix recipes with `mise exec --`.

### Minimal `.env`

```env
TELOXIDE_TOKEN=123456:telegram-token
CHAT_ID=123456789
COBALT_API_URL=http://127.0.0.1:9000/
TIME_ZONE=Europe/Riga
F1_UTC_OFFSET=+3
```

See [docs/configuration.md](docs/configuration.md) for all environment variables.

### Run locally

Install the toolchain and development tools, start a local Cobalt instance, build, and run:

```bash
mise exec just -- just setup
cargo build
cargo run
```

Restrict platforms or enable optional features:

```bash
ENABLED_PLATFORMS=instagram,tiktok cargo run
cargo run --features bingo
cargo run --features voice-line-capture
cargo run --features llm-captions
```

### Run with Docker

Compose starts the bot alongside a private Cobalt sidecar. The cookies file must exist before starting, or Docker creates a directory in its place:

```bash
mkdir -p ../files
cp -n cobalt-cookies.example.json ../files/cobalt-cookies.json
docker compose up --build
```

See [docs/deployment.md](docs/deployment.md) for cookies, `RUST_FEATURES`, proxies, the local Bot API server, and backups.

## Cargo features

None of these features is enabled by default. The SQLite database always opens at startup for the media cache, `/stats`, and Wrapped.

| Feature              | Enables                                                                                          |
| -------------------- | ------------------------------------------------------------------------------------------------ |
| `bingo`              | F1 bingo commands, card rendering, and inline marking                                            |
| `voice-line-capture` | Saving incoming voice and audio messages into `voice_lines.toml`; inline queries work without it |
| `llm-captions`       | OpenRouter media captions, in-character replies, `/analysis`, `/prompt`, and Wrapped verdicts    |

## Common commands

- `/help`, `/h`, `/?`: command help
- `/curse`: random line from `comments.txt`
- `/weekend`, `/f1`, `/quali`, `/race`, `/countdown`, `/standings`: F1 schedules and standings
- `/predict [P1 P2 P3]`, `/predictions`: F1 podium picks and chat standings
- `/stats [week|month|year|all]`: chat link stats
- `/wrapped album [season]`, `/wrapped optout`, `/wrapped optin`: Wrapped album and recording toggle
- `/analysis [your question]`: reply to a message for in-character analysis with `llm-captions`
- `/bingo`: F1 bingo help with `bingo`

See [docs/commands.md](docs/commands.md) for all user and admin commands.

## Documentation

- [Configuration](docs/configuration.md): environment variables, defaults, and constraints
- [Deployment](docs/deployment.md): Compose, Cobalt cookies and proxy, large media, local Bot API server, Dokploy caching, and Mini App setup
- [Commands](docs/commands.md): user and admin commands, in-character replies, and `/prompt`
- [F1 bingo](docs/bingo.md): games, interactive cards, entry imports, and card imports
- [Wrapped](docs/wrapped.md): recorded data, opt-out, finale posts, and chat history imports

## Development

Docker and CI builds set `SQLX_OFFLINE=true` and read checked-in `.sqlx` metadata without a running database or `sqlx-cli`. After changing SQL queries, run `just prepare`, which runs migrations first, and commit the updated `.sqlx` files.

## License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE).
