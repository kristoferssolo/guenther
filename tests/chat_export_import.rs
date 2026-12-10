use chrono::DateTime;
use claims::{assert_err, assert_ok, assert_some};
use guenther_chat_messages::{
    ChatMessages, ImportError, ImportSummary, StoredMedia, content_hash, import_chat_export,
    import_chat_export_file,
};
use guenther_core::db;
use guenther_wrapped::{Seat, Wrapped};
use jiff::tz::TimeZone;
use serde_json::{Value, json};
use sqlx::SqlitePool;
use std::{collections::HashMap, path::Path};
use teloxide::types::{ChatId, Message, MessageId, UserId};

const FIXTURE_CHAT: ChatId = ChatId(-1_001_234_567_890);
const ALICE: u64 = 7;
const BOB_ID: i64 = 8;

#[derive(Debug)]
struct Row {
    message_id: i64,
    sender_id: i64,
    sender_name: String,
    sender_is_bot: bool,
    created_at: String,
    kind: String,
    text: Option<String>,
    char_len: i64,
    reply_to_message_id: Option<i64>,
    reply_to_sender_id: Option<i64>,
    is_forward: bool,
    duration_secs: Option<i64>,
    file_unique_id: Option<String>,
    file_id: Option<String>,
    file_hash: Option<String>,
    sticker_set_name: Option<String>,
    sticker_emoji: Option<String>,
    source: String,
    edited_at: Option<String>,
}

async fn setup() -> (SqlitePool, ChatMessages) {
    let pool = assert_ok!(db::connect("sqlite::memory:").await);
    let store = ChatMessages::new(pool.clone());
    (pool, store)
}

async fn rows_by_id(pool: &SqlitePool, chat_id: ChatId) -> HashMap<i64, Row> {
    let rows = assert_ok!(
        sqlx::query_as!(
            Row,
            r#"
            SELECT
                message_id,
                sender_id,
                sender_name,
                sender_is_bot AS "sender_is_bot: bool",
                created_at,
                kind,
                text,
                char_len,
                reply_to_message_id,
                reply_to_sender_id,
                is_forward AS "is_forward: bool",
                duration_secs,
                file_unique_id,
                file_id,
                file_hash,
                sticker_set_name,
                sticker_emoji,
                source,
                edited_at
            FROM
                chat_messages
            WHERE
                chat_id = ?
            ORDER BY
                message_id
            "#,
            chat_id.0,
        )
        .fetch_all(pool)
        .await
    );
    rows.into_iter().map(|row| (row.message_id, row)).collect()
}

fn fixture_path() -> &'static Path {
    Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/telegram_export.json"
    ))
}

/// Import the text fixture, whose sticker and GIF files are missing
async fn import_fixture(store: &ChatMessages, bot_user_ids: &[i64]) -> ImportSummary {
    let media = assert_ok!(tempfile::tempdir());
    let media = StoredMedia::new(media.path());
    assert_ok!(import_chat_export_file(store, fixture_path(), &media, bot_user_ids).await)
}

#[tokio::test]
async fn imports_text_replies_and_is_idempotent() {
    let (pool, store) = setup().await;

    let first = import_fixture(&store, &[]).await;
    assert_eq!(
        first,
        ImportSummary {
            chat_id: FIXTURE_CHAT.0,
            inserted: 18,
            skipped_duplicates: 0,
            skipped_opted_out: 0,
            skipped_service: 2,
            unknown_shapes: 2,
            marked_bots: 0,
            media_files: 0,
            missing_media: 2,
            file_hashes_added: 0,
        }
    );

    let rows = rows_by_id(&pool, FIXTURE_CHAT).await;
    assert_eq!(rows.len(), 18);
    assert!(!rows.contains_key(&1));
    assert!(!rows.contains_key(&2));

    let edited_text = assert_some!(rows.get(&3));
    assert_eq!(edited_text.sender_id, 7);
    assert_eq!(edited_text.sender_name, "Alice");
    assert!(!edited_text.sender_is_bot);
    assert_eq!(edited_text.created_at, "2026-03-01 10:02:00");
    assert_eq!(
        edited_text.edited_at.as_deref(),
        Some("2026-03-01 10:03:30")
    );
    assert_eq!(edited_text.kind, "text");
    assert_eq!(edited_text.text.as_deref(), Some("Lights out!"));
    assert_eq!(edited_text.char_len, 11);
    assert_eq!(edited_text.source, "import");

    let text_parts_reply = assert_some!(rows.get(&4));
    assert_eq!(text_parts_reply.kind, "text");
    assert_eq!(
        text_parts_reply.text.as_deref(),
        Some("Check lap 1 timing @alice")
    );
    assert_eq!(text_parts_reply.reply_to_message_id, Some(3));
    assert_eq!(text_parts_reply.reply_to_sender_id, Some(7));

    let topic_message = assert_some!(rows.get(&5));
    assert_eq!(
        (
            topic_message.reply_to_message_id,
            topic_message.reply_to_sender_id
        ),
        (None, None)
    );

    let external_reply = assert_some!(rows.get(&6));
    assert_eq!(
        (
            external_reply.reply_to_message_id,
            external_reply.reply_to_sender_id
        ),
        (None, None)
    );

    let missing_parent_reply = assert_some!(rows.get(&7));
    assert_eq!(missing_parent_reply.reply_to_message_id, Some(999));
    assert_eq!(missing_parent_reply.reply_to_sender_id, None);

    let channel_sender = assert_some!(rows.get(&18));
    assert_eq!(channel_sender.sender_id, FIXTURE_CHAT.0);
    assert_eq!(channel_sender.sender_name, "Paddock Club");

    let second = import_fixture(&store, &[]).await;
    assert_eq!(
        second,
        ImportSummary {
            chat_id: FIXTURE_CHAT.0,
            inserted: 0,
            skipped_duplicates: 18,
            skipped_opted_out: 0,
            skipped_service: 2,
            unknown_shapes: 2,
            marked_bots: 0,
            media_files: 0,
            missing_media: 2,
            file_hashes_added: 0,
        }
    );
}

#[tokio::test]
async fn imports_media_kinds_and_unknown_shapes() {
    let (pool, store) = setup().await;
    import_fixture(&store, &[]).await;
    let rows = rows_by_id(&pool, FIXTURE_CHAT).await;

    let sticker = assert_some!(rows.get(&8));
    assert_eq!(sticker.kind, "sticker");
    assert_eq!(sticker.text, None);
    assert_eq!(sticker.char_len, 0);
    assert_eq!(sticker.sticker_emoji.as_deref(), Some("😂"));
    assert_eq!(sticker.file_id, None);
    assert_eq!(sticker.file_unique_id, None);
    assert_eq!(sticker.sticker_set_name, None);

    let voice = assert_some!(rows.get(&9));
    assert_eq!(voice.kind, "voice");
    assert_eq!(voice.duration_secs, Some(14));

    let video_note = assert_some!(rows.get(&10));
    assert_eq!(video_note.kind, "video_note");
    assert_eq!(video_note.duration_secs, Some(6));

    let video = assert_some!(rows.get(&11));
    assert_eq!(video.kind, "video");
    assert_eq!(video.duration_secs, Some(30));
    assert!(video.is_forward);
    assert_eq!(video.text.as_deref(), Some("Onboard clip"));

    let animation = assert_some!(rows.get(&12));
    assert_eq!(animation.kind, "animation");
    assert_eq!(animation.duration_secs, None);
    assert_eq!(animation.file_id, None);
    assert_eq!(animation.file_unique_id, None);

    let audio = assert_some!(rows.get(&13));
    assert_eq!(audio.kind, "audio");
    assert_eq!(audio.duration_secs, None);

    let photo = assert_some!(rows.get(&14));
    assert_eq!(photo.kind, "photo");
    assert_eq!(photo.text.as_deref(), Some("Grid walk"));

    let document = assert_some!(rows.get(&15));
    assert_eq!(document.kind, "document");

    let poll_row = assert_some!(rows.get(&16));
    assert_eq!(poll_row.kind, "poll");
    assert_eq!(poll_row.text, None);

    let location = assert_some!(rows.get(&17));
    assert_eq!(location.kind, "other");

    let unknown_media = assert_some!(rows.get(&19));
    assert_eq!(unknown_media.kind, "other");
    assert_eq!(unknown_media.text.as_deref(), Some("Future media"));

    let unknown_empty = assert_some!(rows.get(&20));
    assert_eq!(unknown_empty.kind, "other");
    assert_eq!(unknown_empty.text, None);
}

#[tokio::test]
async fn live_row_wins_over_imported_row() {
    let (pool, store) = setup().await;
    let live: Message = assert_ok!(serde_json::from_value(json!({
        "message_id": 8,
        "date": 1_772_359_680,
        "chat": { "id": FIXTURE_CHAT.0, "type": "supergroup", "title": "Paddock Club" },
        "from": { "id": ALICE, "is_bot": true, "first_name": "Alice Bot" },
        "sticker": {
            "file_id": "live-file-id",
            "file_unique_id": "live-unique-id",
            "file_size": 1,
            "width": 512,
            "height": 512,
            "is_animated": false,
            "is_video": false,
            "type": "regular",
            "emoji": "😂",
            "set_name": "PaddockPack"
        }
    })));
    assert!(assert_ok!(store.record_message(&live).await));

    let summary = import_fixture(&store, &[]).await;
    assert_eq!(summary.inserted, 17);
    assert_eq!(summary.skipped_duplicates, 1);

    let rows = rows_by_id(&pool, FIXTURE_CHAT).await;
    let sticker = assert_some!(rows.get(&8));
    assert_eq!(sticker.source, "live");
    assert!(sticker.sender_is_bot);
    assert_eq!(sticker.file_id.as_deref(), Some("live-file-id"));
    assert_eq!(sticker.file_unique_id.as_deref(), Some("live-unique-id"));
    assert_eq!(sticker.sticker_set_name.as_deref(), Some("PaddockPack"));
}

fn live_alice_sticker() -> Message {
    assert_ok!(serde_json::from_value(json!({
        "message_id": 8,
        "date": 1_772_359_680,
        "chat": { "id": FIXTURE_CHAT.0, "type": "supergroup", "title": "Paddock Club" },
        "from": { "id": ALICE, "is_bot": false, "first_name": "Alice" },
        "sticker": {
            "file_id": "live-file-id",
            "file_unique_id": "live-unique-id",
            "file_size": 1,
            "width": 512,
            "height": 512,
            "is_animated": false,
            "is_video": false,
            "type": "regular",
            "emoji": "😂"
        }
    })))
}

#[tokio::test]
async fn listed_bot_senders_are_stored_as_bots() {
    let (pool, store) = setup().await;
    let summary = import_fixture(&store, &[BOB_ID]).await;
    assert_eq!((summary.inserted, summary.marked_bots), (18, 0));

    let rows = rows_by_id(&pool, FIXTURE_CHAT).await;
    for row in rows.values() {
        assert_eq!(row.sender_is_bot, row.sender_id == BOB_ID, "{row:?}");
    }
}

#[tokio::test]
async fn rerunning_with_bot_senders_marks_earlier_imported_rows() {
    let (pool, store) = setup().await;
    assert!(assert_ok!(
        store.record_message(&live_alice_sticker()).await
    ));
    import_fixture(&store, &[]).await;

    let alice_id = assert_ok!(i64::try_from(ALICE));
    let rerun = import_fixture(&store, &[alice_id]).await;
    // Alice's 7 messages (ids 3, 8, 10, 12, 14, 16, 20), less the live one.
    assert_eq!(
        (rerun.inserted, rerun.skipped_duplicates, rerun.marked_bots),
        (0, 18, 6)
    );

    let rows = rows_by_id(&pool, FIXTURE_CHAT).await;
    for row in rows.values() {
        let imported_alice = row.sender_id == alice_id && row.source == "import";
        assert_eq!(row.sender_is_bot, imported_alice, "{row:?}");
    }
    let live = assert_some!(rows.get(&8));
    assert_eq!(live.source, "live");
    assert_eq!(live.file_id.as_deref(), Some("live-file-id"));

    let again = import_fixture(&store, &[alice_id]).await;
    assert_eq!(again.marked_bots, 0);
}

#[tokio::test]
async fn respects_opt_out_and_opt_in_cutoff() {
    let (pool, store) = setup().await;
    assert_ok!(
        store
            .opt_out(FIXTURE_CHAT, UserId(ALICE), MessageId(13))
            .await
    );

    let summary = import_fixture(&store, &[]).await;
    // Alice sent 7 messages in the fixture (ids 3, 8, 10, 12, 14, 16, 20).
    assert_eq!(summary.skipped_opted_out, 7);
    assert_eq!(summary.inserted, 11);

    let rows = rows_by_id(&pool, FIXTURE_CHAT).await;
    assert!(rows.values().all(|row| row.sender_id != 7));
    // Bob's reply (id 4) to Alice (id 3) drops Alice's sender id.
    let reply = assert_some!(rows.get(&4));
    assert_eq!(reply.reply_to_message_id, Some(3));
    assert_eq!(reply.reply_to_sender_id, None);

    // Opt Alice back in starting at message 14's second and id.
    let cutoff = assert_some!(DateTime::from_timestamp(1_772_360_040, 0));
    assert_ok!(
        store
            .opt_in(FIXTURE_CHAT, UserId(ALICE), cutoff, MessageId(14))
            .await
    );

    let rerun = import_fixture(&store, &[]).await;
    // Earlier Alice messages (3, 8, 10, 12) remain opted out; 14, 16, 20 are inserted.
    assert_eq!(rerun.inserted, 3);
    assert_eq!(rerun.skipped_opted_out, 4);
    assert_eq!(rerun.skipped_duplicates, 11);
}

#[tokio::test]
async fn overlapping_newer_export_inserts_only_new_messages() {
    let (pool, store) = setup().await;
    let first = json!({
        "name": "Group",
        "type": "private_group",
        "id": 555,
        "messages": [
            {
                "id": 1,
                "type": "message",
                "date_unixtime": "1772359320",
                "from": "Alice",
                "from_id": "user7",
                "text": "first"
            }
        ]
    });
    let first_bytes = assert_ok!(serde_json::to_vec(&first));
    let summary = assert_ok!(import_chat_export(&store, &first_bytes, &[]).await);
    assert_eq!(summary.chat_id, -555);
    assert_eq!(summary.inserted, 1);

    let second = json!({
        "name": "Group",
        "type": "private_group",
        "id": 555,
        "messages": [
            {
                "id": 1,
                "type": "message",
                "date_unixtime": "1772359320",
                "from": "Alice",
                "from_id": "user7",
                "text": "changed"
            },
            {
                "id": 2,
                "type": "message",
                "date_unixtime": 1_772_359_380,
                "from": null,
                "from_id": "user42",
                "text": "from deleted account"
            }
        ]
    });
    let second_bytes = assert_ok!(serde_json::to_vec(&second));
    let summary = assert_ok!(import_chat_export(&store, &second_bytes, &[]).await);
    assert_eq!(summary.inserted, 1);
    assert_eq!(summary.skipped_duplicates, 1);

    let rows = rows_by_id(&pool, ChatId(-555)).await;
    assert_eq!(assert_some!(rows.get(&1)).text.as_deref(), Some("first"));
    let deleted_account = assert_some!(rows.get(&2));
    assert_eq!(deleted_account.sender_id, 42);
    assert_eq!(deleted_account.sender_name, "unknown");
}

#[tokio::test]
async fn rejects_personal_chat_exports() {
    let (_pool, store) = setup().await;
    let dm = json!({
        "name": "Alice",
        "type": "personal_chat",
        "id": 7,
        "messages": []
    });
    let bytes = assert_ok!(serde_json::to_vec(&dm));
    let err = assert_err!(import_chat_export(&store, &bytes, &[]).await);
    assert!(matches!(err, ImportError::UnsupportedChatType { .. }));
}

#[tokio::test]
async fn handles_unknown_message_types_without_failing() {
    let (pool, store) = setup().await;
    let export = json!({
        "name": "Group",
        "type": "public_supergroup",
        "id": 42,
        "messages": [
            {
                "id": 1,
                "type": "scheduled",
                "date_unixtime": "1772359320",
                "from": "Alice",
                "from_id": "user7",
                "text": "later"
            },
            {
                "id": 2,
                "type": "synthetic_without_time"
            }
        ]
    });
    let bytes = assert_ok!(serde_json::to_vec(&export));
    let summary = assert_ok!(import_chat_export(&store, &bytes, &[]).await);
    assert_eq!(summary.inserted, 1);
    assert_eq!(summary.unknown_shapes, 2);

    let rows = rows_by_id(&pool, ChatId(-1_000_000_000_042)).await;
    let row = assert_some!(rows.get(&1));
    assert_eq!(row.kind, "other");
    assert_eq!(row.text.as_deref(), Some("later"));
}

const MEDIA_CHAT: ChatId = ChatId(-1_002_233_445_566);

fn media_fixture_dir() -> &'static Path {
    Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/telegram_export_media"
    ))
}

fn media_fixture_bytes() -> Vec<u8> {
    assert_ok!(std::fs::read(media_fixture_dir().join("result.json")))
}

fn media_fixture_file(path: &str) -> Vec<u8> {
    assert_ok!(std::fs::read(media_fixture_dir().join(path)))
}

async fn import_media_fixture(store: &ChatMessages, media: &StoredMedia) -> ImportSummary {
    let path = media_fixture_dir().join("result.json");
    assert_ok!(import_chat_export_file(store, &path, media, &[]).await)
}

/// The file hash of each stored message of the media fixture
async fn file_hashes(pool: &SqlitePool) -> Vec<(i64, Option<String>)> {
    let mut hashes: Vec<_> = rows_by_id(pool, MEDIA_CHAT)
        .await
        .into_values()
        .map(|row| (row.message_id, row.file_hash))
        .collect();
    hashes.sort();
    hashes
}

/// Enough text from Alice in `MEDIA_CHAT` for a full Wrapped
fn alice_regular_messages() -> Vec<u8> {
    let messages: Vec<Value> = (1_000..1_100)
        .map(|id| {
            json!({
                "id": id,
                "type": "message",
                "date_unixtime": "1772400000",
                "from": "Alice",
                "from_id": "user7",
                "text": "Box box"
            })
        })
        .collect();
    let export = json!({
        "name": "Pit Lane",
        "type": "private_supergroup",
        "id": 2_233_445_566_i64,
        "messages": messages
    });
    assert_ok!(serde_json::to_vec(&export))
}

#[tokio::test]
async fn media_export_groups_stickers_and_gifs_by_file_contents() {
    let (pool, store) = setup().await;
    let dir = assert_ok!(tempfile::tempdir());
    let media = StoredMedia::new(dir.path().join("media"));

    let summary = import_media_fixture(&store, &media).await;
    assert_eq!(
        (summary.inserted, summary.media_files, summary.missing_media),
        (8, 7, 1)
    );

    let sticker = content_hash(&media_fixture_file("stickers/sticker.webp"));
    let animated = content_hash(&media_fixture_file("stickers/AnimatedSticker.tgs"));
    let gif = content_hash(&media_fixture_file("video_files/gif.mp4"));
    // Copies under other names share a hash, and Bob's sticker was not exported
    assert_eq!(
        file_hashes(&pool).await,
        [
            (1, Some(sticker.clone())),
            (2, Some(sticker.clone())),
            (3, Some(sticker.clone())),
            (4, Some(animated.clone())),
            (5, Some(gif.clone())),
            (6, Some(gif.clone())),
            (7, Some(gif.clone())),
            (8, None),
        ]
    );
    for hash in [&sticker, &animated, &gif] {
        assert!(assert_ok!(media.read(hash).await).is_some(), "{hash}");
    }

    assert_ok!(import_chat_export(&store, &alice_regular_messages(), &[]).await);
    let wrapped = assert_ok!(Wrapped::new(pool, TimeZone::UTC));
    let now = assert_some!(DateTime::from_timestamp(1_800_000_000, 0));
    let season = assert_ok!(wrapped.season(2026, &[], now));
    let report = assert_ok!(wrapped.report(MEDIA_CHAT, &season, &[]).await);
    let alice = assert_some!(report.people.iter().find(|person| person.user_id == 7));
    let stats = assert_some!(match &alice.seat {
        Seat::Race(stats) => Some(stats),
        Seat::Reserve => None,
    });
    let top_sticker = assert_some!(stats.top_sticker.as_ref());
    assert_eq!(
        (
            top_sticker.id.as_str(),
            top_sticker.uses,
            top_sticker.stored
        ),
        (sticker.as_str(), 3, true)
    );
    assert_eq!(top_sticker.sticker_emoji.as_deref(), Some("😂"));
    let top_gif = assert_some!(stats.top_gif.as_ref());
    assert_eq!(
        (top_gif.id.as_str(), top_gif.uses, top_gif.stored),
        (gif.as_str(), 3, true)
    );
}

#[tokio::test]
async fn media_import_upgrades_earlier_rows_once() {
    let (pool, store) = setup().await;
    let live: Message = assert_ok!(serde_json::from_value(json!({
        "message_id": 1,
        "date": 1_772_359_260,
        "chat": { "id": MEDIA_CHAT.0, "type": "supergroup", "title": "Pit Lane" },
        "from": { "id": ALICE, "is_bot": false, "first_name": "Alice" },
        "sticker": {
            "file_id": "live-file-id",
            "file_unique_id": "live-unique-id",
            "file_size": 1,
            "width": 512,
            "height": 512,
            "is_animated": false,
            "is_video": false,
            "type": "regular",
            "emoji": "😂"
        }
    })));
    assert!(assert_ok!(store.record_message(&live).await));
    let text_only = assert_ok!(import_chat_export(&store, &media_fixture_bytes(), &[]).await);
    assert_eq!(
        (
            text_only.inserted,
            text_only.missing_media,
            text_only.file_hashes_added
        ),
        (7, 8, 0)
    );
    assert!(
        file_hashes(&pool)
            .await
            .iter()
            .all(|(_, hash)| hash.is_none())
    );

    let dir = assert_ok!(tempfile::tempdir());
    let media = StoredMedia::new(dir.path());
    let upgrade = import_media_fixture(&store, &media).await;
    // Six imported rows and the live one; Bob's sticker has no file
    assert_eq!(
        (
            upgrade.inserted,
            upgrade.skipped_duplicates,
            upgrade.file_hashes_added
        ),
        (0, 8, 7)
    );
    let upgraded = file_hashes(&pool).await;
    let rows = rows_by_id(&pool, MEDIA_CHAT).await;
    let live_row = assert_some!(rows.get(&1));
    assert_eq!(live_row.source, "live");
    assert_eq!(live_row.file_id.as_deref(), Some("live-file-id"));
    assert_eq!(
        live_row.file_hash,
        Some(content_hash(&media_fixture_file("stickers/sticker.webp")))
    );

    let again = import_media_fixture(&store, &media).await;
    assert_eq!((again.inserted, again.file_hashes_added), (0, 0));
    assert_eq!(file_hashes(&pool).await, upgraded);
}

#[tokio::test]
async fn files_of_opted_out_members_are_not_stored() {
    let (pool, store) = setup().await;
    assert_ok!(
        store
            .opt_out(MEDIA_CHAT, UserId(ALICE), MessageId(100))
            .await
    );
    let dir = assert_ok!(tempfile::tempdir());
    let media = StoredMedia::new(dir.path());

    let summary = import_media_fixture(&store, &media).await;
    assert_eq!((summary.inserted, summary.skipped_opted_out), (1, 7));
    assert_eq!(file_hashes(&pool).await, [(8, None)]);
    let stored = assert_ok!(std::fs::read_dir(dir.path())).count();
    assert_eq!(stored, 0);
}
