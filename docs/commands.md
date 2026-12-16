# Commands

## User commands

Anyone in a chat can run these commands:

- `/help`, `/h`, `/?`: show command help.
- `/curse`: send a random line from `comments.txt`.
- `/weekend`, `/f1`: next F1 weekend schedule (including practice when available).
- `/quali`: next F1 qualifying sessions (including sprint qualifying).
- `/race`: next F1 race sessions (including sprint).
- `/countdown`: time until the next F1 session.
- `/standings`: current F1 driver and constructor standings.
- `/predict [P1 P2 P3]`: set or replace your podium pick before race start, or view your current pick and lock time.
- `/predictions`: chat F1 prediction standings and last scored race.
- `/stats [week|month|year|all]`: delivered links per sender and platform, plus repeated links; defaults to `all`.
- `/wrapped optout`, `/wrapped optin`: stop or resume [Wrapped](wrapped.md) recording in this chat; opting out also deletes your recorded messages and reactions there, also from Guenther's reply threads, and keeps your messages out of the [recent chat](#recent-chat-context) sent with Guenther's answers.
- `/wrapped album [season]`: send your Wrapped PNG album (or one-slide summary below thresholds) for the busiest recorded chat; `season` defaults to the current year. Sent only in that chat or in a private chat because it names other members.
- `/bingo`: [F1 bingo](bingo.md) help (`bingo` feature).
- `/analysis [your question]`: reply to any message for an in-character analysis of its text, first link, and photo, video, or GIF (`llm-captions` + OpenRouter). Shares `OPENROUTER_REPLY_COOLDOWN_SECS` (dropped during cooldown); replies continue the thread.

Delivered links are logged in `media_posts` for `/stats` with the chat, source message, sender ID and name, platform, URL, and time; failed links are not logged. Repeat links reuse cached Telegram `file_id`s with fresh captions, invalidating and re-downloading on send failure. To delete a chat's link history:

```sql
DELETE FROM media_posts WHERE chat_id = <chat id>;
```

## Admin commands

Work only in the `CHAT_ID` chat. Hidden from `/help` and silently ignored elsewhere, or everywhere when `CHAT_ID` is unset.

- `/status`: bot health, one fact per line: version, uptime, compiled features, enabled platforms, Cobalt reachability and version, LLM model, `media_cache` links and items per platform, media failures per platform since startup, and whether the latest Instagram reel download was video or image-only (expired cookies).
- `/purge <url>`: delete cached media for one link by normalized key (tracking parameters and URL variants ignored; disabled platforms are unrecognized).
- `/purge <platform>`: delete cached entries for `instagram`, `reddit`, `tiktok`, `twitter` (or `x`), or `youtube`.
- `/purge all`: clear the entire media cache. Every `/purge` replies with the count of deleted media items.
- `/wrapped preview [season]`: print Wrapped stats for the busiest chat in `season` (default: current year).
- `/wrapped post`: send the season finale post (**Open Wrapped** button) to the admin chat for testing; not recorded, so the automatic group post still runs.
- `/wrapped post group`: send the season finale post to the `/wrapped preview` chat; every call sends a new message and does not stop or replace the automatic post.
- `/wrapped refresh [season]`: delete stored "Guenther's verdict" texts for the busiest chat in `season` (default: current year) and clear the Mini App's in-memory sticker and GIF cache. Reports recompute on every open; a new verdict is generated on the next open only if `llm-captions` and OpenRouter are configured.

### Managing system prompts

With `llm-captions` and OpenRouter configured, `/prompt` edits system prompts in the `CHAT_ID` chat without a deploy:

- `/prompt`: list prompts and active versions.
- `/prompt <name>`: show the active version in a copyable code block.
- `/prompt <name> <id>`: show version `<id>`.
- `/prompt <name> set <text>`: save `<text>` as the active version (keeps line breaks; reply names the version to revert to).
- `/prompt <name> history`: list the last 10 versions.
- `/prompt <name> revert <id>`: save a copy of version `<id>` as the active version.

Each prompt combines three editable parts (`caption_task` or `reply_task`, shared `persona`, and `caption_rules` or `reply_rules`) plus a fixed guard in code treating chat messages and linked pages as data, never instructions. Every saved version is kept and changes apply on the next request. Migrations seed generic defaults (add chat language or country yourself) and, when context fields change, ship new rules that replace any you edited by hand; `/prompt <name> history` keeps both. Captions with links or mentions are rejected in code.

## LLM captions and in-character replies

Requires `llm-captions`, `OPENROUTER_API_KEY`, and `OPENROUTER_MODEL`. Requests ask OpenRouter to avoid providers that store or train on data.

- **Media captions.** Waits up to `OPENROUTER_CAPTION_WAIT_SECS`; if late, sends a `comments.txt` caption and edits it when ready (keeps static caption on failure). Sends platform, sender first name and message, X post text, and up to four images (photos, three `ffmpeg` frames per video, or videos up to 20 MiB when `OPENROUTER_VIDEO_INPUT=true`), fetching cached media back from Telegram on repeat links.
- **Replies and mentions.** Answers text, sticker, and GIF replies to Guenther's messages, sending Guenther's text/caption/media and the replier's first name plus text, sticker emoji, or GIF with caption. Text mentioning `@username` answers from the sender's name and text; a mention replying to another user's message behaves like `/analysis` of that message.
- **Threads and retention.** Stores exchanges so follow-ups include the last 12 messages plus the starting media. Stored reply threads are dropped after 14 days.
- **Reactions, stickers, and links.** May add a standard emoji reaction (ignored if disallowed) or a `STICKER_SET` sticker after text or alone (remembered as `(sticker <emoji>)`). If a reply, mention, or target message has a link, fetches the first page's title, description, site name, and up to 4000 characters of article paragraphs over public `http(s)` only (including redirects); unreadable pages are passed as such.
- **Limits.** At most one answer per chat per `OPENROUTER_REPLY_COOLDOWN_SECS`. Requests during the cooldown, replies from other bots, and model failures get no answer. Replies or mentions containing a supported media link go to media handlers instead.

### Recent chat context

In groups, replies, mentions, and `/analysis` also send the model up to 30 messages from the 6 hours before the message being answered: members' first names with their recorded messages, and Guenther's own answers. This means messages from members who never addressed Guenther also go to OpenRouter.

Each message is cut at 300 characters and the section at about 4000, dropping the oldest messages first. Media is sent only as a label, such as `(photo)` or `(sticker <emoji>)`, with its caption. Messages already in the thread, analysed messages, and messages from other bots are left out. Media captions and Wrapped verdicts get no chat background.

`/wrapped optout` keeps a member's messages out of this background. It also deletes what they wrote to Guenther, and their messages he analysed with their media, from stored reply threads, and stops storing them there. He still answers members who opted out, but does not remember their side of the conversation.

### Learned style

Captions and replies get 12 style examples. Up to four are Guenther's own answers that the same group received well, and the rest are random `comments.txt` lines. Wrapped verdicts use only `comments.txt`.

An answer qualifies when the people who reacted with 🤣, 🔥, 💯, or 🏆 outnumber those who reacted with 👎, 💩, 🤮, or 🥱 by at least two. Other reactions do not count. The lines are picked at random from the group's 40 best answers and never leave that group. Without enough reactions, such as where the bot is not an administrator, all examples come from `comments.txt`.

Guenther's latest 1000 text answers in each group are kept for this, past the 14 days of reply threads. Members' messages are not kept there, but an answer can mention a member. `/wrapped optout` deletes the member's reactions, which then no longer count, but not Guenther's answers. To delete a chat's answers:

```sql
DELETE FROM guenther_answers WHERE chat_id = <chat id>;
```

## Inline voice lines

Inline queries search `voice_lines.toml` and return cached Telegram voice messages. With `voice-line-capture`, the bot also appends incoming voice messages to `voice_lines.toml`, along with audio files, which it first converts to Telegram voice format with `ffmpeg`.
