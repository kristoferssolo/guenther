# Configuration

Guenther reads configuration from environment variables. Compose loads them from `.env`.

## Core

| Variable           | Default                       | Description                                                                                                                                                                                            |
| ------------------ | ----------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `TELOXIDE_TOKEN`   | Required                      | Telegram bot token.                                                                                                                                                                                    |
| `CHAT_ID`          | Unset                         | Admin/debug chat ID for internal errors and [admin commands](commands.md#admin-commands). A positive user ID (private chat) marks the bot owner, whom LLM captions and replies tease but never insult. |
| `DATABASE_URL`     | `sqlite://data/bingo.sqlite3` | SQLx SQLite URL for the media `file_id` cache, `/stats` log, Wrapped history, and F1 bingo.                                                                                                            |
| `TIME_ZONE`        | `UTC`                         | IANA time zone (for example `Europe/Riga`) used for [Wrapped](wrapped.md) seasons and race weekends.                                                                                                   |
| `F1_UTC_OFFSET`    | `+00:00`                      | Fixed UTC offset for F1 schedule output, for example `+3` or `+03:00`.                                                                                                                                 |
| `VOICE_LINES_PATH` | `voice_lines.toml`            | Path to the inline voice lines file.                                                                                                                                                                   |

## Media and Cobalt

| Variable            | Default                  | Description                                                                                                                                                   |
| ------------------- | ------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `COBALT_API_URL`    | `http://127.0.0.1:9000/` | Cobalt endpoint (`http://cobalt:9000/` in Compose). Do not point at `api.cobalt.tools`; hosted instances are not for third-party projects without permission. |
| `COBALT_API_KEY`    | Unset                    | API key for a protected external Cobalt instance. Omit for Compose.                                                                                           |
| `COBALT_PROXY_URL`  | Unset                    | HTTP(S) proxy used only by the Compose Cobalt service for outbound requests.                                                                                  |
| `ENABLED_PLATFORMS` | All platforms            | Comma-separated list: `instagram`, `reddit`, `tiktok`, `twitter` (or `x`), `youtube`, or `all`. Empty disables all media handlers. Takes effect on restart.   |
| `FFMPEG_BIN`        | `ffmpeg`                 | Override the `ffmpeg` executable.                                                                                                                             |
| `FFPROBE_BIN`       | `ffprobe`                | Override the `ffprobe` executable.                                                                                                                            |

## Telegram API

| Variable             | Default                     | Description                                                                                                                                                             |
| -------------------- | --------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `TELEGRAM_API_URL`   | `https://api.telegram.org`  | Alternate Bot API server (proxy or [local Bot API server](deployment.md#local-bot-api-server)). Upload limits stay at cloud values unless `TELEGRAM_API_LOCAL` is true. |
| `TELEGRAM_API_LOCAL` | `false`                     | Set `true` for `telegram-bot-api --local`. Raises the upload limit to 2000 MB and reads files from `TELEGRAM_API_DIR`. Ignored without `TELEGRAM_API_URL`.              |
| `TELEGRAM_API_DIR`   | `/var/lib/telegram-bot-api` | Local server `--dir`, mounted at the same path (`TELEGRAM_API_LOCAL` only). Paths outside it, and all local paths when local mode is off, are refused.                  |
| `TELEGRAM_API_ID`    | Unset                       | API ID from <https://my.telegram.org> for the Compose `telegram-bot-api` service.                                                                                       |
| `TELEGRAM_API_HASH`  | Unset                       | API hash from <https://my.telegram.org> for the Compose `telegram-bot-api` service.                                                                                     |

## Wrapped

| Variable              | Default              | Description                                                                                                                                                 |
| --------------------- | -------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `HTTP_ADDR`           | `0.0.0.0:8080`       | Listen address of the Wrapped Mini App HTTP server, which serves the Mini App, its Telegram-authenticated stats/media/preview API, and signed cover images. |
| `MINI_APP_SHORT_NAME` | `wrapped`            | BotFather short name for the `t.me/<bot>/<short name>` link in the season finale post.                                                                      |
| `WRAPPED_MEDIA_DIR`   | `data/wrapped-media` | Where `import-chat` stores exported stickers and GIFs and where the Mini App reads them.                                                                    |

## Stickers

| Variable         | Default | Description                                                                                                                                                       |
| ---------------- | ------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `STICKER_SET`    | Unset   | Sticker set name from `t.me/addstickers/<name>`, for example `Guenther_Steiner`. Unset disables stickers. Loaded at startup; load failure only disables stickers. |
| `STICKER_CHANCE` | `0.1`   | Chance from `0` to `1` of sending a random sticker after delivered media. `0` turns media stickers off.                                                           |

## LLM captions and replies

Used only when built with the `llm-captions` feature.

| Variable                         | Default | Description                                                                                                                            |
| -------------------------------- | ------- | -------------------------------------------------------------------------------------------------------------------------------------- |
| `OPENROUTER_API_KEY`             | Unset   | OpenRouter API key. LLM captions and replies stay off unless both this and `OPENROUTER_MODEL` are set.                                 |
| `OPENROUTER_MODEL`               | Unset   | OpenRouter model ID with image input, for example `deepseek/deepseek-v4.1-flash` or `z-ai/glm-5.3-flash`.                              |
| `OPENROUTER_CAPTION_WAIT_SECS`   | `8`     | Seconds media waits for an LLM caption before falling back to a static caption (edited once the model answers). `0` sends immediately. |
| `OPENROUTER_REPLY_COOLDOWN_SECS` | `30`    | Minimum seconds between two in-character replies or `/analysis` calls in one chat. `0` disables the cooldown.                          |
| `OPENROUTER_VIDEO_INPUT`         | `false` | Set `true` to send videos up to 20 MiB directly instead of extracted frames. Needs a video-capable model such as `z-ai/glm-5.3-flash`. |

## PostHog

PostHog Logs receive info, warning and error lines from Guenther's own code. Lines logged while handling an update carry its chat, message, person, command and platform, so you can filter by `chat_id`, `user_id`, `command` or `platform`. Error text, URLs, paths, hostnames and raw config values are left out; the container output keeps the full lines. `error_cause` names the failure instead, for example `Telegram.Api.BotBlocked` or `Download.Http: Error.Status.503`. When Cobalt rejects a link, the `Media link failed` line and the `media_link_failed` event carry its error code as `cobalt_code`, for example `error.api.fetch.empty`.

| Variable                | Default | Description                                                                                                                               |
| ----------------------- | ------- | ----------------------------------------------------------------------------------------------------------------------------------------- |
| `POSTHOG_PROJECT_TOKEN` | Unset   | PostHog project token. Analytics, error tracking, AI observability, and OTLP log export stay off when unset.                              |
| `POSTHOG_HOST`          | Unset   | PostHog ingestion host, for example `https://eu.i.posthog.com` or `https://us.i.posthog.com`. Required alongside the token for OTLP logs. |

AI observability reports the model, token counts, cost, latency and failure kind of each LLM call. Prompt and reply text are never sent.

PostHog people carry the member's Telegram name, username and language. This includes members who used `/wrapped optout`, which covers only Guenther's own database.

If Logs stay empty, check that the running image is up to date, that `POSTHOG_HOST` matches one of the hosts above, and that the time range includes the last restart: Guenther sends `Bot dispatcher started` each time it starts. Failed exports show up in the container output.
