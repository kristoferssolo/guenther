use crate::{ChatMessageKind, MessageSource, Result};
use chrono::{DateTime, Utc};
use guenther_core::utils::{MessageSender, replied_to, text_or_caption};
use teloxide::types::{Chat, ChatId, Message, MessageId, Seconds};

/// Whether messages of `chat` are recorded: only groups and supergroups.
pub fn is_recorded_chat(chat: &Chat) -> bool {
    chat.is_group() || chat.is_supergroup()
}

/// One group message, as stored for chat Wrapped and Guenther's answers
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatMessage {
    pub chat_id: ChatId,
    pub message_id: MessageId,
    /// The sender, with their name when the message was sent.
    pub sender: MessageSender,
    pub created_at: DateTime<Utc>,
    pub kind: ChatMessageKind,
    /// Message text or media caption.
    pub text: Option<String>,
    pub reply_to_message_id: Option<MessageId>,
    /// Sender id of the replied-to message, or `None` when it is unknown.
    pub reply_to_sender_id: Option<i64>,
    pub media_group_id: Option<String>,
    pub is_forward: bool,
    /// Length of voice messages, video notes, and videos.
    pub duration_secs: Option<u32>,
    /// Stable file id of stickers and animations, the same for every bot.
    pub file_unique_id: Option<String>,
    /// This bot's id for sending the sticker or animation again; unlike
    /// `file_unique_id`, it can change over time.
    pub file_id: Option<String>,
    /// Hex SHA-256 of the sticker or animation file, from an export that
    /// included it; groups repeats where `file_unique_id` is unknown.
    pub file_hash: Option<String>,
    pub sticker_set_name: Option<String>,
    pub sticker_emoji: Option<String>,
    pub source: MessageSource,
    pub edited_at: Option<DateTime<Utc>>,
}

impl ChatMessage {
    /// Describe `msg` as it arrives, or `None` when it is a service message
    /// or was not sent to a group.
    ///
    /// # Errors
    ///
    /// Returns an error when a sender's user id does not fit in SQLite.
    pub fn live(msg: &Message) -> Result<Option<Self>> {
        if !is_recorded_chat(&msg.chat) {
            return Ok(None);
        }
        let Some(kind) = ChatMessageKind::of(msg) else {
            return Ok(None);
        };
        let reply = replied_to(msg);
        let reply_to_sender_id = reply
            .map(MessageSender::of)
            .transpose()?
            .map(|sender| sender.id);
        let duration = msg
            .voice()
            .map(|voice| voice.duration)
            .or_else(|| msg.video_note().map(|note| note.duration))
            .or_else(|| msg.video().map(|video| video.duration));
        let sticker = msg.sticker();
        let file = sticker
            .map(|sticker| &sticker.file)
            .or_else(|| msg.animation().map(|animation| &animation.file));
        Ok(Some(Self {
            chat_id: msg.chat.id,
            message_id: msg.id,
            sender: MessageSender::of(msg)?,
            created_at: msg.date,
            kind,
            text: text_or_caption(msg).map(str::to_owned),
            reply_to_message_id: reply.map(|parent| parent.id),
            reply_to_sender_id,
            media_group_id: msg.media_group_id().map(|id| id.0.clone()),
            is_forward: msg.forward_origin().is_some(),
            duration_secs: duration.map(Seconds::seconds),
            file_unique_id: file.map(|file| file.unique_id.0.clone()),
            file_id: file.map(|file| file.id.0.clone()),
            file_hash: None,
            sticker_set_name: sticker.and_then(|sticker| sticker.set_name.clone()),
            sticker_emoji: sticker.and_then(|sticker| sticker.emoji.clone()),
            source: MessageSource::Live,
            edited_at: msg.edit_date().copied(),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ChatMessages,
        test_support::{
            ALICE, BOB, CHAT, Row, SENT_AT, message, raw_message_in, rows, store, user, with,
        },
    };
    use claims::{assert_ok, assert_some};
    use rstest::rstest;
    use serde_json::{Value, json};

    async fn only_row(store: &ChatMessages) -> Row {
        let mut rows = rows(store, CHAT).await;
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_some!(rows.pop())
    }

    fn text(message_id: i32, text: &str) -> Message {
        message(message_id, json!({ "text": text }))
    }

    fn file(unique_id: &str) -> Value {
        json!({ "file_id": format!("id-{unique_id}"), "file_unique_id": unique_id, "file_size": 1 })
    }

    #[rstest]
    #[case::text(json!({ "text": "hello" }), "text", None, None)]
    #[case::photo(
        json!({ "photo": [with(file("p"), json!({ "width": 1, "height": 1 }))] }),
        "photo", None, None
    )]
    #[case::video(
        json!({ "video": with(file("v"), json!({ "width": 1, "height": 1, "duration": 3, "mime_type": "video/mp4" })) }),
        "video", None, Some(3)
    )]
    #[case::animation(
        json!({ "animation": with(file("a"), json!({ "width": 1, "height": 1, "duration": 2, "mime_type": "video/mp4" })) }),
        "animation", Some("a"), None
    )]
    #[case::sticker(
        json!({ "sticker": with(file("s"), json!({
            "width": 1, "height": 1, "is_animated": false, "is_video": false, "type": "regular",
        })) }),
        "sticker", Some("s"), None
    )]
    #[case::voice(json!({ "voice": with(file("vo"), json!({ "duration": 4, "mime_type": "audio/ogg" })) }), "voice", None, Some(4))]
    #[case::video_note(
        json!({ "video_note": with(file("n"), json!({ "length": 1, "duration": 5 })) }),
        "video_note", None, Some(5)
    )]
    #[case::audio(json!({ "audio": with(file("au"), json!({ "duration": 6, "mime_type": "audio/mpeg" })) }), "audio", None, None)]
    #[case::document(json!({ "document": file("d") }), "document", None, None)]
    #[case::poll(
        json!({ "poll": {
            "id": "1", "question": "Who wins?", "options": [], "total_voter_count": 0,
            "is_closed": false, "is_anonymous": false, "type": "regular",
            "allows_multiple_answers": false,
        } }),
        "poll", None, None
    )]
    #[case::location(json!({ "location": { "latitude": 1.0, "longitude": 2.0 } }), "other", None, None)]
    #[case::dice(json!({ "dice": { "emoji": "🎲", "value": 3 } }), "other", None, None)]
    #[tokio::test]
    async fn records_each_kind_and_duration(
        #[case] content: Value,
        #[case] kind: &str,
        #[case] file_unique_id: Option<&str>,
        #[case] duration: Option<i64>,
    ) {
        let store = store().await;
        assert!(assert_ok!(store.record_message(&message(1, content)).await));
        let row = only_row(&store).await;
        assert_eq!(row.kind, kind);
        assert_eq!(row.file_unique_id.as_deref(), file_unique_id);
        assert_eq!(row.file_id, file_unique_id.map(|id| format!("id-{id}")));
        assert_eq!(row.duration_secs, duration);
    }

    #[tokio::test]
    async fn skips_service_messages() {
        let store = store().await;
        let service = message(1, json!({ "new_chat_members": [user(BOB, "Bob")] }));
        assert!(!assert_ok!(store.record_message(&service).await));
        assert!(rows(&store, CHAT).await.is_empty());
    }

    #[tokio::test]
    async fn skips_private_chats() {
        let store = store().await;
        let private = ChatId(i64::try_from(ALICE).unwrap_or_default());
        let mut msg = text(1, "hi");
        msg.chat = assert_ok!(serde_json::from_value(
            json!({ "id": private.0, "type": "private", "first_name": "Alice" })
        ));
        assert!(!assert_ok!(store.record_message(&msg).await));
        assert!(rows(&store, private).await.is_empty());
    }

    #[tokio::test]
    async fn records_the_message_details() {
        let store = store().await;
        let msg = message(
            5,
            json!({
                "from": { "id": ALICE, "is_bot": true, "first_name": "Alice", "last_name": "Smith" },
                "caption": "größer",
                "video": with(file("v"), json!({ "width": 1, "height": 1, "duration": 12, "mime_type": "video/mp4" })),
                "media_group_id": "album",
                "forward_origin": { "type": "hidden_user", "date": SENT_AT, "sender_user_name": "Eve" },
            }),
        );
        assert_ok!(store.record_message(&msg).await);

        let row = only_row(&store).await;
        assert_eq!(
            (
                row.message_id,
                row.sender_id,
                row.sender_name.as_str(),
                row.sender_is_bot
            ),
            (5, 7, "Alice Smith", true)
        );
        assert_eq!(
            (row.created_at.as_str(), row.text.as_deref(), row.char_len),
            ("2025-11-13 12:00:00", Some("größer"), 6)
        );
        assert_eq!(
            (
                row.media_group_id.as_deref(),
                row.is_forward,
                row.duration_secs
            ),
            (Some("album"), true, Some(12))
        );
        assert_eq!(
            (row.file_unique_id, row.source.as_str(), row.edited_at),
            (None, "live", None)
        );
    }

    #[tokio::test]
    async fn records_sticker_details() {
        let store = store().await;
        let sticker = with(
            file("sticker-1"),
            json!({
                "width": 1, "height": 1, "is_animated": false, "is_video": false,
                "type": "regular", "emoji": "😂", "set_name": "Memes",
            }),
        );
        assert_ok!(
            store
                .record_message(&message(1, json!({ "sticker": sticker })))
                .await
        );

        let row = only_row(&store).await;
        assert_eq!(row.file_unique_id.as_deref(), Some("sticker-1"));
        assert_eq!(row.sticker_set_name.as_deref(), Some("Memes"));
        assert_eq!(row.sticker_emoji.as_deref(), Some("😂"));
        assert_eq!((row.text, row.char_len), (None, 0));
    }

    #[tokio::test]
    async fn records_the_replied_to_sender() {
        let store = store().await;
        let parent = raw_message_in(
            CHAT,
            1,
            json!({ "from": user(BOB, "Bob"), "text": "first" }),
        );
        let reply = message(2, json!({ "text": "second", "reply_to_message": parent }));
        assert_ok!(store.record_message(&reply).await);

        let row = only_row(&store).await;
        assert_eq!(
            (row.reply_to_message_id, row.reply_to_sender_id),
            (Some(1), Some(8))
        );
    }

    #[tokio::test]
    async fn forum_topic_parents_are_not_replies() {
        let store = store().await;
        let topic = raw_message_in(
            CHAT,
            1,
            json!({ "from": user(BOB, "Bob"), "forum_topic_created": { "name": "Race", "icon_color": 0 } }),
        );
        let msg = message(
            2,
            json!({ "text": "hi", "message_thread_id": 1, "reply_to_message": topic }),
        );
        assert_ok!(store.record_message(&msg).await);

        let row = only_row(&store).await;
        assert_eq!(
            (row.reply_to_message_id, row.reply_to_sender_id),
            (None, None)
        );
    }
}
