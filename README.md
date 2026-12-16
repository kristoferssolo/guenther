# Guenther

Guenther is a Rust Telegram bot that takes social media links and sends back the media instead of making people click through the usual nonsense.

It currently supports:

- Instagram posts, reels, and TV posts, including photos and galleries
- Reddit image and video posts, including `/s/` share links
- TikTok short links
- X/Twitter posts
- YouTube Shorts

## Features

- Accepts supported URLs in chat and replies with downloaded media
- Handles multiple supported links in one message in their order of appearance
- Reads links from message text and document or media captions, while ignoring duplicates
- Serves repeat links instantly from Telegram's servers using cached `file_id`s
- Records delivered links per chat and shows who shares what with `/stats`
- Records group messages, edits, and reactions (when the bot is a chat admin) for a per-person chat Wrapped; anyone can opt out per chat with `/wrapped optout`
- Serves each member their Wrapped as a Telegram Mini App
- Re-encodes videos and photos over Telegram's upload limit, and links to the source when they still do not fit
- Uses random caption lines from `comments.txt`
- Can optionally replace those captions with LLM-written ones that react to the media and the sender's message
- Can optionally answer in character when someone replies to one of its messages, with the recent group chat as context
- Learns its style in each group from the answers that got good reactions
- Can send stickers from a configured sticker set: now and then after delivered media, and with in-character replies
- Extracts post text from image-only X/Twitter posts when available
- Uses a private Cobalt instance for media from every supported platform
- Reads Cobalt account cookies from `cobalt-cookies.json`, which Instagram now requires for reel video
- Can answer inline queries with saved voice lines
- Can optionally capture incoming voice and audio messages into `voice_lines.toml`
- Can show the next F1 weekend, qualifying, sprint, and race times
- Tracks per-chat F1 podium predictions with `/predict` and `/predictions`
- Can run concurrent season and race-weekend F1 bingo games with interactive 5×5 cards

## Requirements

Guenther expects these services and tools at runtime:

- [Cobalt](https://github.com/imputnet/cobalt) for social media downloads
- `ffmpeg` and `ffprobe` for shrinking oversized media, voice-line capture, and LLM caption frames
- a Telegram bot token exposed as `TELOXIDE_TOKEN`
- a SQLite database file (created automatically at `data/bingo.sqlite3` by default)

## Configuration

Guenther reads configuration from environment variables.

Required:

- `TELOXIDE_TOKEN`: Telegram bot token

Optional:

- `CHAT_ID`: admin/debug chat that receives internal error messages and accepts admin commands such as `/purge` and `/status`. When it is a private chat (a positive user id), that user is the bot owner, whom LLM captions and replies tease but never insult
- `COBALT_API_URL`: Cobalt processing endpoint; defaults to `http://127.0.0.1:9000/`
- `COBALT_API_KEY`: API key for a protected external Cobalt instance; omit for the private Compose service
- `COBALT_PROXY_URL`: HTTP(S) proxy used only by the Compose Cobalt service; useful when a hosting provider's IP is blocked by a media platform
- `ENABLED_PLATFORMS`: comma-separated platforms to enable; defaults to all platforms
- `F1_UTC_OFFSET`: offset for F1 schedule output, for example `+3` or `+03:00`
- `TIME_ZONE`: the chats' IANA time zone, for example `Europe/Riga`; Wrapped race weekends run from Friday 00:00 to Monday 00:00 in it. Defaults to UTC
- `HTTP_ADDR`: address of the [Wrapped Mini App](#wrapped-mini-app) server; defaults to `0.0.0.0:8080`
- `MINI_APP_SHORT_NAME`: the Wrapped Mini App's short name in BotFather, used in the `t.me/<bot>/<short name>` link of the season finale post; defaults to `wrapped`
- `DATABASE_URL`: SQLx SQLite URL; defaults to `sqlite://data/bingo.sqlite3`; also stores the media `file_id` cache and link stats
- `WRAPPED_MEDIA_DIR`: where `import-chat` stores sticker and GIF files from chat exports and the Wrapped Mini App reads them; defaults to `data/wrapped-media`
- `STICKER_SET`: name of the sticker set Guenther sends stickers from, as in `t.me/addstickers/<name>`, for example `Guenther_Steiner`; no stickers when unset. The set is loaded at startup, and a set that cannot be loaded only disables stickers
- `STICKER_CHANCE`: chance from `0` to `1` that delivered media is followed by a random sticker from the set; defaults to `0.1`, and `0` turns these stickers off
- `VOICE_LINES_PATH`: override the path to `voice_lines.toml`
- `FFMPEG_BIN`: override the `ffmpeg` executable
- `FFPROBE_BIN`: override the `ffprobe` executable
- `TELEGRAM_API_URL`: Bot API server to use instead of `https://api.telegram.org`, such as a proxy or a [local Bot API server](#local-bot-api-server); upload limits stay at the cloud values unless `TELEGRAM_API_LOCAL` is set
- `TELEGRAM_API_LOCAL`: `true` when `TELEGRAM_API_URL` runs `telegram-bot-api --local`; raises the upload limit to 2000 MB and reads files from the server's data directory; ignored without `TELEGRAM_API_URL`
- `TELEGRAM_API_DIR`: the local server's data directory (its `--dir`), mounted at the same path; defaults to `/var/lib/telegram-bot-api`; only used with `TELEGRAM_API_LOCAL`

LLM captions and replies (`llm-captions` feature only):

- `OPENROUTER_API_KEY`: OpenRouter API key; LLM captions and replies stay off unless this and `OPENROUTER_MODEL` are set
- `OPENROUTER_MODEL`: OpenRouter model id with image input, for example `deepseek/deepseek-v4.1-flash` or `z-ai/glm-5.3-flash`
- `OPENROUTER_CAPTION_WAIT_SECS`: how long media waits for the model's caption before it is sent with a static one; defaults to `8`, and `0` always sends immediately
- `OPENROUTER_REPLY_COOLDOWN_SECS`: minimum time between two in-character replies in one chat; defaults to `30`, and `0` disables the limit
- `OPENROUTER_VIDEO_INPUT`: `true` sends videos up to 20 MiB to the model instead of extracted frames; needs a video-capable model such as `z-ai/glm-5.3-flash`

Sample `.env`:

```env
TELOXIDE_TOKEN=123456:telegram-token
CHAT_ID=123456789
COBALT_API_URL=http://127.0.0.1:9000/
ENABLED_PLATFORMS=instagram,reddit,tiktok,twitter,youtube
F1_UTC_OFFSET=+3
TIME_ZONE=Europe/Riga
DATABASE_URL=sqlite://data/bingo.sqlite3
STICKER_SET=Guenther_Steiner
```

Supported platform names are `instagram`, `tiktok`, `twitter` (or `x`), and
`youtube`. Use `all` or leave the variable unset to enable everything. Set it
to an empty value to disable all media handlers. Changes take effect when the
bot restarts.

## Running Locally

Requires [rustup](https://rustup.rs/) 1.28 or later, which installs the Rust
version in `rust-toolchain.toml` (keep its `cargo` proxy on `PATH`), and
[mise](https://mise.jdx.dev), which provides `just` and the other tools in
`mise.toml`. The commands below assume mise is
[activated](https://mise.jdx.dev/getting-started.html#activate-mise) in your
shell; otherwise run them as `mise exec -- just <recipe>`.

Install the Rust toolchain, then the pinned development tools:

```bash
mise exec just -- just setup
```

Start a local Cobalt instance, then install dependencies:

```bash
cargo build
```

Then run the Telegram bot:

```bash
cargo run
```

To enable only specific platforms at runtime:

```bash
ENABLED_PLATFORMS=instagram,tiktok cargo run
```

To enable automatic voice-line capture:

```bash
cargo run --features voice-line-capture
```

To enable LLM-written captions (also set the `OPENROUTER_*` variables):

```bash
cargo run --features llm-captions
```

Media waits up to `OPENROUTER_CAPTION_WAIT_SECS` for the model's caption. If
the caption is late, the media is sent with a `comments.txt` caption that is
edited into the model's caption once it answers; on any failure the static
caption stays. The model gets the platform, the sender's first name and message, X post
text, and up to four images: photos as-is and three ffmpeg frames per video.
Repeat links fetch their cached media back from Telegram for the same purpose.
Requests ask OpenRouter to avoid providers that store or train on data.

The same setup answers text, sticker, and GIF replies to Guenther's own
messages in character, as a reply to the user's message. The model gets
Guenther's message text or caption, its photo or video fetched back from
Telegram, and the replier's first name and text, the emoji of their sticker, or
their GIF with its caption. A text message that mentions the bot's `@username`
gets an answer the same way, from the sender's name and text. A mention in
reply to someone else's message is answered like `/analysis` of that message:
the model also gets its text, caption, photo, video, or GIF. Telegram only
exposes the message that was replied to, so the bot stores each exchange in the
`reply_messages` table. A reply to one of its answers sends the model the last
12 messages of that thread and the media that started it. Stored messages are
dropped after 14 days.

In groups, the model also gets up to 30 messages from the 6 hours before the
message it answers, as background: members' names with their recorded messages
from `chat_messages`, and Guenther's own answers from `reply_messages`. Each
message is cut at 300 characters and the section at about 4000, older messages
first. Media only reads as a label, such as `(photo)` or `(sticker <emoji>)`,
with its caption. Messages already in the thread, analysed messages, and
messages from other bots are left out. So messages of members who never
addressed Guenther also go to OpenRouter; `/wrapped optout` keeps a member's
messages out of this background. It does not clear what they wrote to
Guenther, or messages he analysed, from stored reply threads. Media captions
and Wrapped verdicts get no chat background.

An answer may also set an emoji reaction on the message it replies to, picked
from a fixed list of Telegram's standard reactions; chats that do not allow the
reaction just get the answer. With `STICKER_SET`, the model also gets the emoji
the set's stickers are tagged with and may send the sticker for one of them
after its answer, or as the whole answer. A sticker-only answer is remembered
in the thread as `(sticker <emoji>)`.

Captions and replies get 12 style examples. Up to four are Guenther's own
answers that the same group received well, and the rest are random
`comments.txt` lines. An answer qualifies when the people who reacted with 🤣,
🔥, 💯, or 🏆 outnumber those who reacted with 👎, 💩, 🤮, or 🥱 by at least two;
other reactions do not count. The lines are picked at random from the group's 40
best answers and never leave that group. Without enough reactions, such as where
the bot is not an administrator, all examples come from `comments.txt`. Wrapped
verdicts use only `comments.txt`.

When the reply or mention contains a link, or a mention replies to someone
else's message with one, the bot reads the first linked page: its title,
description, site name, and up to 4000 characters of article paragraphs. Only
public `http(s)` addresses are fetched, also after redirects, so chat links
cannot reach the bot's own network. Pages that fail to load are passed on as
unreadable. Each chat gets at most one answer per `OPENROUTER_REPLY_COOLDOWN_SECS`;
replies during the cooldown, replies from other bots, and model failures get no
answer. A reply or mention that also contains a supported link is handled as a
media link instead.

### Large media

The cloud Bot API accepts uploads up to 50 MB, and photos up to 10 MB. Before
uploading, Guenther checks each downloaded file against these limits:

- Oversized videos up to 10 minutes long are re-encoded with ffmpeg at a
  bitrate computed from their ffprobe duration. Longer videos are not
  transcoded. Only one transcode runs at a time.
- Oversized photos are downscaled to at most 2560 px per side.
- Items that still do not fit are left out. The chat gets a short notice with
  the source link instead, and the rest of an album is still sent. Partial
  deliveries are not cached, so repeat links send the notice again.

A self-hosted [`telegram-bot-api`](https://github.com/tdlib/telegram-bot-api)
server in `--local` mode raises the file limit to 2000 MB. Set
`TELEGRAM_API_URL` to its address and `TELEGRAM_API_LOCAL=true`; see
[Local Bot API server](#local-bot-api-server). In local mode `getFile` returns
absolute paths on the server's filesystem instead of serving downloads, so
Guenther reads those files directly. It needs read access to the server's
data directory at the same path; Compose mounts it read-only. Guenther refuses
local paths outside `TELEGRAM_API_DIR`, and all local paths when
`TELEGRAM_API_LOCAL` is off.

To enable F1 bingo:

```bash
cargo run --features bingo
```

The SQLite database is always opened at startup and applies its schema through
embedded migrations. Besides F1 bingo, it stores the media `file_id` cache that
lets repeat links be served from Telegram's servers without re-downloading, and
the `media_posts` log of delivered links behind `/stats`, and the
`chat_messages` history of group messages for Wrapped. The `bingo` Cargo
feature only gates the bingo commands, card rendering, and callback-query
handler.

## Docker

The repository includes a multi-stage `Dockerfile` and a `compose.yml`.

Build and start:

```bash
docker compose up --build
```

Platform selection can also be passed directly to Compose:

```bash
ENABLED_PLATFORMS=instagram,youtube docker compose up --build
```

Build the Compose bot with bingo enabled:

```bash
RUST_FEATURES=--features=bingo docker compose up --build
```

Build with LLM captions as well:

```bash
RUST_FEATURES="--features=bingo,llm-captions" docker compose up --build
```

The Compose setup starts a private Cobalt sidecar that is reachable only from
Guenther's Docker network. It does not expose Cobalt on a host port.

Cobalt reads account cookies from `../files/cobalt-cookies.json`, relative to
the Compose file (where Dokploy keeps mounted files), mounted at
`/cookies.json`. Copy the template there (`-n` keeps an existing file) and fill
in the services you need:

```bash
mkdir -p ../files
cp -n cobalt-cookies.example.json ../files/cobalt-cookies.json
```

The file must exist before `docker compose up`, or Docker creates a directory
in its place. Cobalt rewrites refreshed cookies in place, so it is mounted
read-write and its contents will change over time.

Instagram no longer serves video URLs to anonymous clients. Without a logged-in
`sessionid` (or an `instagram_bearer` token), Cobalt falls back to the post's
cover image, and reels arrive as a single JPEG instead of a video.

Reddit's API rejects anonymous requests, so Reddit videos need the
credentials of a Reddit API app. Add a `reddit` entry; Cobalt refreshes the
access token itself. Cobalt reads posts as that account and Guenther shares
the result with any chat, so use a dedicated account that has not joined
private communities:

```json
"reddit": [
    "client_id=<id>; client_secret=<secret>; refresh_token=<token>"
]
```

Reddit image posts work without it, because Guenther reads them from the post's
embed page.

If YouTube rejects the VPS IP with `error.api.youtube.login`, configure an
HTTP(S) proxy with a different network exit in `.env` and recreate Cobalt:

```env
COBALT_PROXY_URL=http://username:password@proxy.example:8080
```

```bash
docker compose up -d --force-recreate cobalt bot
```

The proxy is used only for Cobalt's outbound requests. It does not receive the
Telegram bot token, and no YouTube account is required.

The bot reads `.env` and mounts:

- `comments.txt`
- `voice_lines.toml`
- a named `bingo-data` volume at `/app/data`, which holds the database and
  the sticker and GIF files of [imported chat history](#importing-chat-history)
- the local Bot API server's `telegram-bot-api-data` volume, read-only, at
  `/var/lib/telegram-bot-api`

The runtime image installs `ffmpeg` and `ffprobe` for shrinking oversized
media, voice-line capture, and LLM caption frames.

### Local Bot API server

`compose.yml` includes an optional `telegram-bot-api` service in `--local`
mode behind the `local-bot-api` profile. The server writes files readable only
by their owner, so it runs as Guenther's user (uid 1001) and a one-off
`telegram-bot-api-init` service hands its data volume to that user. Without
the profile neither service starts, and Guenther uses the cloud Bot API.

To move the bot to the local server:

1. Stop Guenther, so it stops polling the cloud Bot API:

   ```bash
   docker compose stop bot
   ```

2. Log the bot out of the cloud Bot API. Otherwise both servers may take its
   updates.

   ```bash
   curl "https://api.telegram.org/bot$TELOXIDE_TOKEN/logOut"
   ```

3. Get an `api_id` and `api_hash` from <https://my.telegram.org> and add them
   to `.env` with the server's address:

   ```env
   TELEGRAM_API_ID=123456
   TELEGRAM_API_HASH=0123456789abcdef0123456789abcdef
   TELEGRAM_API_URL=http://telegram-bot-api:8081
   TELEGRAM_API_LOCAL=true
   ```

   Set `TELEGRAM_API_DIR` as well only if you change the server's `--dir`.

4. Start the local server and Guenther with the profile:

   ```bash
   docker compose --profile local-bot-api up -d --build
   ```

To move back to the cloud Bot API:

1. Stop Guenther, leaving the local server running:

   ```bash
   docker compose stop bot
   ```

2. Log the bot out of the local server, so it stops taking the bot's updates:

   ```bash
   docker compose --profile local-bot-api exec telegram-bot-api \
     wget -qO- "http://127.0.0.1:8081/bot$TELOXIDE_TOKEN/logOut"
   ```

3. Remove `TELEGRAM_API_URL`, `TELEGRAM_API_LOCAL`, and `TELEGRAM_API_DIR`
   from `.env`. Guenther otherwise keeps calling the stopped server and fails
   to start.
4. Stop the local server and start Guenther without the profile:

   ```bash
   docker compose --profile local-bot-api stop telegram-bot-api
   docker compose up -d
   ```

The cloud Bot API refuses the bot for 10 minutes after its `logOut`, so wait
that long before moving back right after a move to the local server.

### Build caching in Dokploy

The Dockerfile caches Cargo downloads, compiled dependencies, and incremental
build state with BuildKit cache mounts. Source changes can reuse dependencies
as long as subsequent deployments use the same Docker builder and retain its
cache. The first build after cache deletion compiles all dependencies again.

Dokploy's **Daily Docker Cleanup** runs `docker builder prune --all --force`,
which deletes these caches. Disable it in the instance's Docker settings to
retain build caches between days. This setting affects all applications on the
instance. Also leave Compose cache cleanup disabled.

Check disk and cache usage with `docker system df`. When reclaiming build cache,
prefer an age limit, for example `docker builder prune --filter 'until=168h'`,
to preserve cache used within the last week. Avoid unfiltered builder or system
pruning when investigating slow rebuilds.

## Commands

The bot currently exposes:

- `/help` or `/h` or `/?`: show command help
- `/curse`: send a random Guenther-style line
- `/weekend` or `/f1`: show the next F1 weekend schedule, including practice sessions when available
- `/quali`: show the next F1 qualifying sessions, including sprint qualifying when available
- `/race`: show the next F1 race sessions, including the sprint when available
- `/countdown`: show how long until the next F1 session of the upcoming race weekend starts
- `/standings`: show the current F1 driver and constructor standings
- `/predict [P1 P2 P3]`: set or replace your podium pick for the next F1 race before race start, or show your current pick and lock time
- `/predictions`: show this chat's F1 prediction standings and the last scored race
- `/stats [week|month|year|all]`: show this chat's delivered links per sender and per platform, plus links shared more than once; defaults to `all`
- `/wrapped optout` or `/wrapped optin`: stop or resume recording your messages and reactions in this chat for Wrapped; opting out also deletes your recorded messages and reactions here. The bot answers in the group as a reply to your command, which other members can see, and posts no other announcement. Opting out also keeps your messages out of the recent chat that Guenther's answers get as background
- `/wrapped album [season]`: get your Wrapped as an album of PNG slides for the chat with the most recorded messages, or a one-slide short summary below the activity thresholds; the season defaults to the current year. The album names other members, so it is only sent in that chat or in a private chat with the bot
- `/bingo`: show F1 bingo help when built with the `bingo` feature
- `/analysis [your question]`: as a reply to any message, Guenther analyses its
  text, first link, and photo, video, or GIF in character, answering the
  optional question. Needs the `llm-captions` feature and `OpenRouter`, and
  shares the reply cooldown, so requests during it are dropped. Replies to the
  analysis continue the conversation.
- `/status`: show bot health in the admin chat (`CHAT_ID`), one fact per line:
  version, uptime, compiled features, enabled platforms, Cobalt reachability and
  version, LLM caption model, `media_cache` links and items per platform, media
  failures per platform since startup, and whether the latest Instagram reel
  download since startup was a video or image-only (expired cookies). It is
  hidden from `/help` and ignored in every other chat, or everywhere when
  `CHAT_ID` is unset.

Admin commands work only in the `CHAT_ID` chat. They are hidden from `/help`
and silently ignored in every other chat, or everywhere when `CHAT_ID` is
unset:

- `/purge <url>`: delete the cached media for one link, matched by the same
  normalized key the media handlers use, so tracking parameters and URL
  variants do not matter. Links of disabled platforms are not recognized.
- `/purge <platform>`: delete every cached entry for `instagram`, `tiktok`,
  `twitter` (or `x`), or `youtube`
- `/purge all`: clear the whole media cache

The reply reports how many rows were deleted, one per cached media item.

- `/wrapped preview [season]`: print the Wrapped stats of the chat with the
  most recorded messages in the season, which defaults to the current year,
  for checking the numbers. The season runs from 1 January in `TIME_ZONE` to
  the end of the last race weekend on the Jolpica schedule. Bots, messages
  sent on behalf of a chat, and opted-out users are left out. Links count
  every http(s) URL in message text and captions; the first person to post a
  link gets it, and later posts of it are reposts. People with
  fewer than 100 messages or 3 race weekends get the short Reserve Driver
  summary. Driver and team aliases for the "Your driver" stat live in
  `crates/wrapped/src/aliases.toml`
- `/wrapped post`: send the season finale post with the **Open Wrapped**
  button to the admin chat, for trying the button before the finale. It is
  not recorded, so the group still gets its own post after the finale
- `/wrapped post group`: send the same season finale post to the chat that
  `/wrapped preview` shows. Every use sends a new message. It is not recorded,
  so it does not stop or replace the automatic post after the finale
- `/wrapped refresh [season]`: delete stored "Guenther's verdict" texts for
  the busiest chat in the season, which defaults to the current year, and
  clear the Mini App's entire in-memory sticker and GIF cache. The Wrapped
  report is already computed on every open. The next open writes a new verdict
  only if the `llm-captions` feature is enabled and OpenRouter is configured

With the `llm-captions` feature and `OpenRouter` configured, `/prompt` edits
Guenther's system prompts without a deploy. Each prompt is built from three
editable parts and a fixed guard: the task (`caption_task` or `reply_task`),
the shared `persona`, and the rules (`caption_rules` or `reply_rules`),
followed by a rule kept in code that treats chat messages and linked pages as
material, never as instructions. Every saved version is kept in the
`prompt_versions` table, the newest of each name is active, and an edit
applies from the next caption or reply. The migration seeds generic versions;
put deployment-specific details, such as the chat's language and country, in
versions of your own.

The rules name context the bot sends, such as the sender's name, the post
text, linked pages, and `/analysis` questions, and captions with links or
mentions are still rejected in code. A code change that renames or adds such
context ships the matching rules as a new version in a migration, which
replaces any rules edited by hand; `/prompt <name> history` keeps both.

- `/prompt`: list the prompts and their active versions
- `/prompt <name>`: show the active version in a copyable code block
- `/prompt <name> <id>`: show version `<id>`
- `/prompt <name> set <text>`: save `<text>` as the new version; line breaks
  are kept, and the reply names the version to revert to
- `/prompt <name> history`: list the last 10 versions
- `/prompt <name> revert <id>`: save a copy of version `<id>` as the newest

## F1 Bingo

Bingo games are isolated per Telegram chat. A chat can have several active
games at once – for example, a full-season game alongside a race-weekend game-but
one game is the default for commands that omit a game slug. Each card has 24
entries and a pre-marked F1-themed center cell. `LIGHTS OUT!` is the default
center text and chat administrators can customize it per game. Games can also
have an introductory description, which is shown on every card.

Anyone in the chat can list games and entries, add entries, or retrieve cards:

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

`/bingo get all` retrieves every card in the chat's default active game.

Only Telegram chat administrators can manage games, bulk-import entries, edit
or delete entries, and manage other users' cards:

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

Omitting the text from `game description` clears the current description.
Deleting a game permanently removes all of its entries and cards.

Games start in `draft`. Add at least 24 entries and activate the game before
generating randomized cards. Generation samples without replacement and stores
the resulting order. Editing or deleting an entry affects future cards only;
existing cards retain their original text. `regenerate` explicitly replaces an
existing card.

Anyone can generate their own card. Chat administrators can generate,
regenerate, mark, and reset cards for other users.

### Importing an entry list

Chat administrators can upload a UTF-8 text file containing one entry per
line. Blank lines are ignored. Attach the file as a Telegram document and use
this as its caption:

```text
/bingo entries import season-2026
```

The file may contain up to 1,000 non-empty lines and be up to 64 KiB. Duplicate
entries are normalized and merged. The entire import is transactional, so an
invalid entry rejects the file without partially importing it.

Telegram cannot reliably resolve an arbitrary username that the bot has never
seen. If `@username` is unavailable or has changed, reply to one of that user's
messages and omit the username from `generate`, `import`, `reset`, or
`card set`.

### Interactive marking

The bot sends each card as a portrait PNG followed by a complete text version
and a 5×5 inline button grid. The image uses a white background and black grid,
with pale red circles behind marked entries and a pale gold circle behind the
automatic center cell. Long image text is reduced to a readable minimum size
and then ellipsized when necessary; the companion text always retains the full
stored entry for accessibility and copying. Rendering uses an embedded FOSS
Noto Sans Mono bitmap font and does not require system fonts in Docker.

The button coordinates match the card entries. Only the assigned owner can
mark or unmark cells. A button press updates both the existing photo and its
companion text and keyboard. Older text-only buttons remain usable but cannot
update a photo because they do not contain its message ID. Completing any row,
column, or diagonal is a bingo; the center cell participates in those lines.
The bot announces the first completed line once. Closing a game disables
further marking while leaving its cards available through `/bingo get`.

Generate a deterministic local preview at
`target/bingo-card-preview.png` with:

```bash
just bingo-card-preview
```

### Importing existing cards

Use `import` to assemble a card from existing game-local entry numbers without shuffling them.
The five rows map to A through E and each row's five values map to columns 1
through 5. Every number must identify an active entry in the selected game. The
center at C3 must be `*`. Prefix an already-marked number with `[x]`.

The safest way to select the owner is to reply to one of their messages and
omit `@username`:

```text
/bingo reimport 2026-season
[x] 81 | 60 | 38 | 41 | 39
66 | 55 | 67 | 77 | 43
35 | 3 | * | 17 | 1
24 | 61 | 13 | 28 | 19
63 | 30 | 37 | 29 | 33
```

If the bot already knows the owner, use `/bingo import 2026-season @driver` as
the first line instead, followed by the same five grid rows.

Use `/bingo import ...` when the user does not have a card yet, or
`/bingo reimport ...` to explicitly replace an existing card. Individual
mistakes can be corrected later with `/bingo card set`.
Use the game-local entry number shown by `/bingo entries <game>`; the selected entry
must be active and belong to that game.
Set the game's center text before importing if the paper cards use a different
F1-themed center phrase; all cards in one game share that center text.

The database schema is applied automatically at startup through embedded SQLx
migrations. For local runs, back up `data/bingo.sqlite3`; Compose deployments
should back up the `bingo-data` volume.

Bingo queries use SQLx's compile-time checked macros. Docker and CI builds use
`SQLX_OFFLINE=true` with the checked-in `.sqlx` metadata, without starting a
database or installing `sqlx-cli`. After changing queries, regenerate the
metadata with `cargo sqlx prepare` against a migrated SQLite database configured
by `DATABASE_URL` and commit the updated `.sqlx` files.

## Wrapped Mini App

Guenther serves Wrapped as a Telegram Mini App from an HTTP server on
`HTTP_ADDR`:

- `GET /wrapped`: the app, with its files under `/wrapped/`
- `GET /api/wrapped[?season=YYYY]`: the caller's Wrapped and the group's, for
  the chat that `/wrapped preview` shows; the season defaults to the current
  year in `TIME_ZONE`. Requests carry `Authorization: tma <initData>`, which
  must be signed with the bot token within the last 24 hours. Callers see
  their own full stats and only group-level facts about everyone else; people
  missing from the report get `403`
- `POST /api/wrapped/share[?season=YYYY]`: with the same `Authorization`,
  saves the caller's album cover as a prepared inline message and returns its
  `id` for `Telegram.WebApp.shareMessage`. An inline message holds one photo,
  so it shares the first slide; `/wrapped album` sends the whole album
- `GET /api/wrapped/media/{id}[?season=YYYY]`: with the same `Authorization`,
  the caller's own top sticker or GIF, fetched through the bot or read from
  the files an [import](#importing-chat-history) stored
- `GET /api/wrapped/music?tracks=<id>,<id>`: with the same `Authorization`,
  the title, artist, link and signed 30-second preview URL of each Deezer
  track that has a preview. Lookups are cached until shortly before the
  preview URLs expire; the app plays the previews quietly through Web Audio,
  straight from Deezer's CDN
- `GET /api/wrapped/cover/{user_id}/{season}/{expires}/{signature}`: the cover
  as a JPEG for Telegram to fetch, on the host the app was loaded from. The
  link is signed with a key derived from the bot token and works for 24 hours

Setup:

1. In Dokploy, add the domain `guenther.kristofers.xyz` to the `bot` service,
   routed to container port 8080 with HTTPS. Compose publishes no host port.
2. In BotFather, run `/newapp`, choose the bot, and set the URL to
   `https://guenther.kristofers.xyz/wrapped` and the short name to `wrapped`.
   The app then opens from `t.me/<bot>/wrapped`. Set `MINI_APP_SHORT_NAME`
   if you chose another short name.

Once the last race weekend of the season ends, Guenther posts one message
with an **Open Wrapped** button to the chat that `/wrapped preview` shows. The
button is a URL button with the Mini App link, because `web_app` buttons do
not work in groups, and each person sees their own Wrapped. The bot checks
every hour and on start, so it still posts if it was down at the finale. Each
chat gets the post once per season; the database records it, and a failed
post is retried on the next check.

### Importing chat history

Live recording only covers messages since Guenther joined, so older history
comes from a Telegram Desktop export:

1. In Telegram Desktop, open the group, choose **Export chat history** from
   its menu, and tick **Stickers** and **GIFs**. Other media is not used and
   can stay unticked. Keep the default size limit (8 MB); larger files are
   counted but not shown. Choose the full date range and the format
   **Machine-readable JSON**.
2. The export folder holds `result.json`, `stickers/`, and `video_files/`.
   Import it, passing each bot's user id, since exports do not mark bots:

   ```bash
   just import-chat path/to/ChatExport/result.json --bot-user-id <id>
   ```

The importer reads the sticker and GIF files that `result.json` points to,
groups repeats by the SHA-256 of their contents, and copies each file once to
`WRAPPED_MEDIA_DIR`, named by that hash. The Mini App shows a top sticker or
GIF from there when it has no Telegram `file_id`. An export without the files
still imports; stickers and GIFs are then counted, without a favourite.

Re-importing is safe: messages already stored are not duplicated, rows from a
text-only import or live recording get their file hash, and running the same
export again changes nothing. Live rows keep their Telegram file ids.

For a Compose deployment, run the importer inside the `bot` container, so the
database and files land on its data volume. Copy the export folder to the
server, then:

```bash
bot=$(docker ps -q --filter label=com.docker.compose.service=bot)
docker cp ChatExport_2026-12-09 "$bot":/app/data/import
docker exec "$bot" import-chat --bot-user-id <id> data/import/result.json
docker exec -u root "$bot" rm -r /app/data/import
```

`docker cp` copies files as root, so the cleanup runs as root. If several
Compose projects run a `bot` service, add
`--filter label=com.docker.compose.project=<project>`.

## Inline Voice Lines

Inline queries search entries from `voice_lines.toml` and return cached Telegram voice messages. When built with the `voice-line-capture` feature, the bot can also:

- store incoming voice messages for reuse
- convert incoming audio files to Telegram voice format with `ffmpeg`
- append newly captured items to `voice_lines.toml`

## Notes

- Social media downloads go through Cobalt and support public media only.
  Reddit image posts are read from Reddit's embed page instead. Instagram and
  Reddit video additionally require credentials in `cobalt-cookies.json`; see
  [Docker](#docker).
- Cached entries record what was downloaded at the time. If Cobalt returned
  cover images for reels, send `/purge <url>` or `/purge instagram` in the
  admin chat so the next request re-downloads.
- Media sent for a previously seen link is reused from Telegram's servers via
  cached `file_id`s; captions are still generated per request. If a cached send
  fails, the entry is invalidated and the media is downloaded again.
- Every delivered link is recorded in `media_posts` with its chat, source
  message, sender id and name, platform, cache key, URL, time, and whether it
  was a cache hit. Failed links are not recorded. To forget a chat's history:
  `DELETE FROM media_posts WHERE chat_id = <chat id>`.
- Every group and supergroup message, except service messages such as joins
  and pins, is recorded in `chat_messages`: sender, time, kind, text or
  caption, reply target and its sender, album id, forward flag, durations, and
  sticker and GIF ids. Edits update the stored text. Recording failures are
  logged and never stop link or command handling. Older history from a Telegram
  Desktop JSON export can be imported as described in
  [Importing chat history](#importing-chat-history); live rows take precedence
  over imported rows, and opt-outs are respected. Re-running an import with
  `--bot-user-id` also marks the rows it imported earlier.
- Group and supergroup reactions are recorded in `message_reactions` as emoji,
  `custom:<id>` for custom emoji, or `paid` for Telegram Stars reactions.
  Telegram only sends `message_reaction` updates in chats where Guenther is an
  administrator; chats without admin rights simply send no reaction updates and
  keep working normally.
- Guenther's latest 1000 text answers in each group are kept in
  `guenther_answers` as possible style examples, past the 14 days of
  `reply_messages`. Members' messages are not kept there, but an answer can
  mention a member. `/wrapped optout` deletes the member's reactions, which then
  no longer count, but not Guenther's answers. To forget a chat's answers:
  `DELETE FROM guenther_answers WHERE chat_id = <chat id>`.
- X/Twitter post text and the image-only fallback use its public syndication endpoint.
- Do not point `COBALT_API_URL` at `api.cobalt.tools`; hosted Cobalt instances are not intended for third-party projects without permission.
- Guenther is intended for self-hosting.
