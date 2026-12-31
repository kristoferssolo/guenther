# Deployment

## Docker Compose

`Dockerfile` builds a multi-stage image with `ffmpeg` and `ffprobe`. `compose.yml` starts the bot with a private Cobalt sidecar reachable only on the Docker network (no host port exposed).

```bash
docker compose up --build
ENABLED_PLATFORMS=instagram,youtube docker compose up --build
RUST_FEATURES=--features=bingo docker compose up --build
RUST_FEATURES="--features=bingo,llm-captions" docker compose up --build
```

The `bot` service reads `.env` and mounts `comments.txt`, `voice_lines.toml`, the `bingo-data` volume at `/app/data` (SQLite database and imported Wrapped media), and `telegram-bot-api-data` read-only at `/var/lib/telegram-bot-api`. Back up `data/bingo.sqlite3` on local runs or the `bingo-data` volume in Compose.

## Cobalt cookies

Downloads go through Cobalt and support public media only. X/Twitter post text and image-only fallback use its public syndication endpoint.

Compose mounts `../files/cobalt-cookies.json` (relative to `compose.yml`, where Dokploy keeps mounted files) read-write at `/cookies.json`. Create it before starting:

```bash
mkdir -p ../files
cp -n cobalt-cookies.example.json ../files/cobalt-cookies.json
```

The file must exist before `docker compose up`, or Docker creates a directory instead. Cobalt rewrites refreshed cookies in place, so keep the mount read-write.

- **Instagram.** Cookies are optional. For some reels, such as ones Instagram marks as copyright-blocked, Cobalt only gets the cover image without a login, so Guenther reads the video from the public post page. If that fails too, it posts the cover without caching it, and the next link tries again. If `/status` keeps reporting image-only reels, add a logged-in `sessionid` or `instagram_bearer` token. Covers cached by older versions stay until you run `/purge <url>` or `/purge instagram` in the admin chat.
- **Reddit.** Reddit rejects anonymous API requests, so Reddit videos need Reddit API app credentials in `cobalt-cookies.json` (Cobalt refreshes tokens automatically). Cobalt reads posts as that account and Guenther shares them with any chat, so use a dedicated account with no private communities:

  ```json
  "reddit": [
    "client_id=<id>; client_secret=<secret>; refresh_token=<token>"
  ]
  ```

  Reddit image posts work without credentials via Reddit's embed page.

## Cobalt proxy

If YouTube rejects your VPS IP with `error.api.youtube.login`, set `COBALT_PROXY_URL` in `.env` and recreate both services:

```env
COBALT_PROXY_URL=http://username:password@proxy.example:8080
```

```bash
docker compose up -d --force-recreate cobalt bot
```

The proxy carries only Cobalt's outbound traffic. It never receives `TELOXIDE_TOKEN` and needs no YouTube account.

## Large media limits

The cloud Bot API accepts uploads up to 50 MB and photos up to 10 MB. Before uploading:

- Oversized videos up to 10 minutes long are re-encoded with `ffmpeg` at a bitrate computed from `ffprobe` duration. Longer videos are not transcoded. One transcode runs at a time.
- Oversized photos are downscaled to at most 2560 px per side.
- Items that still do not fit are omitted; the chat gets a short notice with the source link while the rest of an album still sends. Partial deliveries are not cached, so repeat links send the notice again.

## Local Bot API server

A self-hosted [`telegram-bot-api`](https://github.com/tdlib/telegram-bot-api) server in `--local` mode raises the upload limit to 2000 MB. In `compose.yml`, it lives behind the `local-bot-api` profile, running as Guenther's uid (`1001`) after a one-off `telegram-bot-api-init` container sets volume ownership. In local mode `getFile` returns filesystem paths that Guenther reads directly from `TELEGRAM_API_DIR`.

### Moving to the local server

1. Stop Guenther so it stops polling the cloud API:

   ```bash
   docker compose stop bot
   ```

2. Log the bot out of the cloud Bot API, or both servers may take updates:

   ```bash
   curl "https://api.telegram.org/bot$TELOXIDE_TOKEN/logOut"
   ```

3. Get `api_id` and `api_hash` from <https://my.telegram.org> and add them to `.env` (set `TELEGRAM_API_DIR` only if you change `--dir`):

   ```env
   TELEGRAM_API_ID=123456
   TELEGRAM_API_HASH=0123456789abcdef0123456789abcdef
   TELEGRAM_API_URL=http://telegram-bot-api:8081
   TELEGRAM_API_LOCAL=true
   ```

4. Start both services with the profile:

   ```bash
   docker compose --profile local-bot-api up -d --build
   ```

### Moving back to the cloud Bot API

The cloud Bot API refuses the bot for 10 minutes after cloud `logOut`, so wait 10 minutes before moving back right after switching to the local server.

1. Stop Guenther, leaving the local server running:

   ```bash
   docker compose stop bot
   ```

2. Log the bot out of the local server:

   ```bash
   docker compose --profile local-bot-api exec telegram-bot-api \
     wget -qO- "http://127.0.0.1:8081/bot$TELOXIDE_TOKEN/logOut"
   ```

3. Remove `TELEGRAM_API_URL`, `TELEGRAM_API_LOCAL`, and `TELEGRAM_API_DIR` from `.env`, or Guenther keeps calling the stopped server and fails to start.
4. Stop the local server and start Guenther without the profile:

   ```bash
   docker compose --profile local-bot-api stop telegram-bot-api
   docker compose up -d
   ```

## Build caching in Dokploy

`Dockerfile` caches Cargo downloads, compiled dependencies, and incremental builds via BuildKit cache mounts. Dokploy's **Daily Docker Cleanup** runs `docker builder prune --all --force` and deletes those caches. Disable it in Docker settings (affects all apps on the instance) and leave Compose cache cleanup disabled.

Inspect usage with `docker system df`. When reclaiming space, filter by age, for example `docker builder prune --filter 'until=168h'`, instead of unfiltered pruning.

## Wrapped Mini App setup

Compose publishes no host port for `HTTP_ADDR` (default `0.0.0.0:8080`).

1. In Dokploy, attach an HTTPS domain (for example `guenther.kristofers.xyz`) to the `bot` service on container port `8080`.
2. In BotFather, run `/newapp`, pick the bot, set the URL to `https://guenther.kristofers.xyz/wrapped`, and set the short name to `wrapped` (or set `MINI_APP_SHORT_NAME` to match). The app opens at `t.me/<bot>/<short name>`.
