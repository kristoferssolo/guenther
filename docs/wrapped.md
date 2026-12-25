# Wrapped

Wrapped summarizes a group's year around the F1 calendar in a Telegram Mini App.

## What is recorded

In groups and supergroups, Guenther records messages (except service messages like joins and pins) and updates stored text on edits. Each record holds the sender, time, kind, text or caption, reply target and its sender, album ID, forward flag, durations, and sticker and GIF IDs. Recording failures are logged and never block link or command handling.

Reactions are recorded only where Guenther is a chat administrator, because Telegram sends reaction updates only to admins. Non-admin chats send no reaction updates and keep working normally.

A season runs from 1 January in `TIME_ZONE` to the end of the last race weekend on the Jolpica schedule (race weekends run Friday 00:00 to Monday 00:00 in `TIME_ZONE`). Bots, messages sent on behalf of a chat, and opted-out users are excluded. Links count every `http(s)` URL in text and captions; the first sender gets credit and later posts count as reposts. Members with fewer than 100 messages or 3 race weekends get the short Reserve Driver summary. Driver and team aliases for "Your driver" live in `crates/wrapped/src/aliases.toml`.

Mini App requests verify Telegram `initData` (24-hour window). Callers see their own full stats and only group-level facts about others; people missing from the report cannot open it. **Share your card** on the last slide opens Telegram's chat picker and sends one image that sums up your season: your championship place, messages, points, weekend wins, rounds attended, driver and team. It names no other member.

## Opting out

- `/wrapped optout`: stop recording your messages and reactions in this chat and delete the ones already recorded here, also from [Guenther's reply threads](commands.md#recent-chat-context), with his [notes](commands.md#long-term-memory) on you. This does not touch the [delivered link log](commands.md#user-commands) or [Guenther's saved answers](commands.md#learned-style).
- `/wrapped optin`: resume recording in this chat.

Guenther replies directly to your command in the group (visible to other members) and posts no other announcement.

## Season finale post

After the last race weekend ends, Guenther posts one message with an **Open Wrapped** button to the busiest recorded chat (shown by `/wrapped preview`). The button links to `t.me/<bot>/<MINI_APP_SHORT_NAME>` (URL button, since `web_app` buttons do not work in groups), and each member opens their own Wrapped.

Guenther checks on startup and every hour so downtime at the finale does not skip the post. Each chat receives the automatic post once per season; failed posts retry on the next check. See [Deployment](deployment.md#wrapped-mini-app-setup) for domain and BotFather setup, and [Commands](commands.md#admin-commands) for admin `/wrapped` commands.

## Importing chat history

Live recording covers only messages since Guenther joined. To add older history from Telegram Desktop:

1. Open the group, choose **Export chat history**, tick **Stickers** and **GIFs** only, keep the 8 MB limit (larger files are counted but not shown), choose the full date range, and pick **Machine-readable JSON**.
2. Import `result.json`, passing each bot's user ID (exports do not mark bots):

   ```bash
   just import-chat path/to/ChatExport/result.json --bot-user-id <id>
   ```

Exported stickers and GIFs are copied to `WRAPPED_MEDIA_DIR` for favourites lacking a Telegram `file_id`. Media-less exports still import; stickers and GIFs are counted without showing a favourite.

History imported after Guenther first read the chat does not reach his [memory](commands.md#long-term-memory) by itself.

Re-importing is safe: existing messages are not duplicated, live rows take precedence and keep their Telegram file IDs, opt-outs are respected, and re-running with `--bot-user-id` marks previously imported rows for that bot.

In Compose, run the importer inside the `bot` container so data lands on the `bingo-data` volume:

```bash
bot=$(docker ps -q --filter label=com.docker.compose.service=bot)
docker cp ChatExport_2026-12-09 "$bot":/app/data/import
docker exec "$bot" import-chat --bot-user-id <id> data/import/result.json
docker exec -u root "$bot" rm -r /app/data/import
```

`docker cp` writes as root, so cleanup runs as root. With multiple Compose projects running a `bot` service, add `--filter label=com.docker.compose.project=<project>`.
