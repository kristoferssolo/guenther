mod schema;

use crate::{
    chat_messages::{
        ChatMessage, ChatMessageKind, ChatMessages, ChatMessagesError, MessageSource,
        import::schema::{ChatExport, ExportMessage, ExportText, RawPeerId, UnixTimestamp},
    },
    utils::MessageSender,
};
use chrono::{DateTime, Utc};
use std::{
    collections::{HashMap, HashSet},
    fmt::{self, Display, Formatter},
    path::Path,
};
use teloxide::types::{ChatId, MessageId};
use thiserror::Error;
use tracing::warn;

/// Offset used by `TDLib` and the Telegram Bot API to turn a positive
/// supergroup/channel id into a negative chat id (`-1_000_000_000_000 - id`).
const SUPERGROUP_ID_OFFSET: i64 = -1_000_000_000_000;

#[derive(Debug, Error)]
pub enum ImportError {
    #[error("Failed to read export file: {0}")]
    Io(#[from] std::io::Error),

    #[error("Failed to parse Telegram export JSON: {0}")]
    Json(#[from] serde_json::Error),

    #[error(transparent)]
    Store(#[from] ChatMessagesError),

    #[error("Unsupported export chat type `{chat_type}`; only groups and supergroups are recorded")]
    UnsupportedChatType { chat_type: String },

    #[error("Invalid export chat id `{id}` for chat type `{chat_type}`")]
    InvalidChatId { chat_type: String, id: i64 },

    #[error("Invalid peer id `{value}` on message {message_id}")]
    InvalidPeerId { message_id: i32, value: String },

    #[error("Message {message_id} is missing `date_unixtime`")]
    MissingTimestamp { message_id: i32 },

    #[error("Message {message_id} has invalid unix timestamp `{timestamp}`")]
    InvalidTimestamp { message_id: i32, timestamp: i64 },
}

/// Counts produced by importing a Telegram Desktop chat export.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ImportSummary {
    pub chat_id: i64,
    pub inserted: usize,
    pub skipped_duplicates: usize,
    pub skipped_opted_out: usize,
    pub skipped_service: usize,
    pub unknown_shapes: usize,
    /// Previously imported rows newly marked as sent by a bot.
    pub marked_bots: usize,
}

impl Display for ImportSummary {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        writeln!(f, "Imported chat {}:", self.chat_id)?;
        writeln!(f, "  inserted: {}", self.inserted)?;
        writeln!(f, "  skipped (duplicate): {}", self.skipped_duplicates)?;
        writeln!(f, "  skipped (opted out): {}", self.skipped_opted_out)?;
        writeln!(f, "  skipped (service): {}", self.skipped_service)?;
        writeln!(f, "  unknown shapes: {}", self.unknown_shapes)?;
        write!(f, "  existing rows marked as bot: {}", self.marked_bots)
    }
}

struct ParsedExport {
    chat_id: ChatId,
    messages: Vec<ChatMessage>,
    skipped_service: usize,
    unknown_shapes: usize,
}

/// Convert a Telegram Desktop export chat `type` and bare `id` to the Bot API
/// [`ChatId`] used by live recording.
///
/// # Errors
///
/// Returns an error for non-group chats (such as DMs and channels) or
/// non-positive export ids.
pub fn convert_chat_id(chat_type: &str, raw_id: i64) -> Result<ChatId, ImportError> {
    let invalid = || ImportError::InvalidChatId {
        chat_type: chat_type.to_owned(),
        id: raw_id,
    };
    if raw_id <= 0 {
        return Err(invalid());
    }
    let converted = match chat_type {
        "private_supergroup" | "public_supergroup" => SUPERGROUP_ID_OFFSET.checked_sub(raw_id),
        "private_group" => raw_id.checked_neg(),
        _ => {
            return Err(ImportError::UnsupportedChatType {
                chat_type: chat_type.to_owned(),
            });
        }
    };
    converted.map(ChatId).ok_or_else(invalid)
}

/// Parse a Telegram Desktop JSON chat export from `bytes` and import its
/// messages into `store`.
///
/// Exports do not mark bots, so messages from `bot_user_ids` are stored as
/// sent by a bot, and earlier imported rows from them are marked too. Other
/// existing rows are left as they are.
///
/// # Errors
///
/// Returns an error if the JSON is malformed, targets an unsupported chat
/// type, contains invalid sender or timestamp fields, or fails to write to the
/// database.
pub async fn import_chat_export(
    store: &ChatMessages,
    bytes: &[u8],
    bot_user_ids: &[i64],
) -> Result<ImportSummary, ImportError> {
    let export: ChatExport = serde_json::from_slice(bytes)?;
    let mut parsed = convert_export(export)?;
    for message in &mut parsed.messages {
        message.sender.is_bot = bot_user_ids.contains(&message.sender.id);
    }
    let batch = store.record_batch(&parsed.messages).await?;
    let marked_bots = store
        .mark_imported_bots(parsed.chat_id, bot_user_ids)
        .await?;
    Ok(ImportSummary {
        chat_id: parsed.chat_id.0,
        inserted: batch.inserted,
        skipped_duplicates: batch.duplicates,
        skipped_opted_out: batch.opted_out,
        skipped_service: parsed.skipped_service,
        unknown_shapes: parsed.unknown_shapes,
        marked_bots: usize::try_from(marked_bots).unwrap_or(usize::MAX),
    })
}

/// Read a Telegram Desktop JSON chat export at `path` and import its messages
/// into `store`, as [`import_chat_export`] does.
///
/// # Errors
///
/// Returns an error if reading the file, parsing the export, or writing to the
/// database fails.
pub async fn import_chat_export_file(
    store: &ChatMessages,
    path: &Path,
    bot_user_ids: &[i64],
) -> Result<ImportSummary, ImportError> {
    let bytes = tokio::fs::read(path).await?;
    import_chat_export(store, &bytes, bot_user_ids).await
}

fn convert_export(export: ChatExport) -> Result<ParsedExport, ImportError> {
    let chat_id = convert_chat_id(&export.chat_type, export.id)?;
    let chat_name = export
        .name
        .as_deref()
        .filter(|name| !name.is_empty())
        .unwrap_or("unknown");

    let mut topic_created_ids = HashSet::new();
    let mut senders_by_message = HashMap::new();
    for msg in &export.messages {
        if msg.kind == "service" {
            if msg.action.as_deref() == Some("topic_created") {
                topic_created_ids.insert(MessageId(msg.id));
            }
            continue;
        }
        if msg.kind == "message"
            && let Some(sender_id) = parse_sender_id(msg, chat_id)?
        {
            senders_by_message.insert(MessageId(msg.id), sender_id);
        }
    }

    let mut messages = Vec::with_capacity(export.messages.len());
    let mut skipped_service: usize = 0;
    let mut unknown_shapes: usize = 0;

    for msg in export.messages {
        if msg.kind == "service" {
            skipped_service = skipped_service.saturating_add(1);
            continue;
        }
        let Some((converted, is_unknown)) = convert_message(
            msg,
            chat_id,
            chat_name,
            &topic_created_ids,
            &senders_by_message,
        )?
        else {
            unknown_shapes = unknown_shapes.saturating_add(1);
            continue;
        };
        if is_unknown {
            unknown_shapes = unknown_shapes.saturating_add(1);
        }
        messages.push(converted);
    }

    Ok(ParsedExport {
        chat_id,
        messages,
        skipped_service,
        unknown_shapes,
    })
}

fn convert_message(
    mut msg: ExportMessage,
    chat_id: ChatId,
    chat_name: &str,
    topic_created_ids: &HashSet<MessageId>,
    senders_by_message: &HashMap<MessageId, i64>,
) -> Result<Option<(ChatMessage, bool)>, ImportError> {
    let message_id = MessageId(msg.id);
    let unknown_type = msg.kind != "message";
    if unknown_type {
        warn!(
            chat_id = chat_id.0,
            message_id = msg.id,
            message_type = %msg.kind,
            "Unknown exported message type; storing as other"
        );
        if msg.date_unixtime.is_none() {
            return Ok(None);
        }
    }

    let created_at = parse_required_timestamp(msg.id, msg.date_unixtime)?;
    let edited_at = msg
        .edited_unixtime
        .map(|ts| parse_timestamp(msg.id, ts))
        .transpose()?;

    let sender_id = if unknown_type {
        parse_sender_id(&msg, chat_id)
            .ok()
            .flatten()
            .unwrap_or(chat_id.0)
    } else {
        parse_sender_id(&msg, chat_id)?.unwrap_or(chat_id.0)
    };
    let sender_name = match msg.from.as_deref().filter(|name| !name.is_empty()) {
        Some(name) => name.to_owned(),
        None if msg.from_id.is_none() => chat_name.to_owned(),
        None => "unknown".to_owned(),
    };

    let (reply_to_message_id, reply_to_sender_id) =
        resolve_reply(&msg, chat_id, topic_created_ids, senders_by_message);

    let is_forward = msg.forwarded_from.is_some() || msg.forwarded_from_id.is_some();
    let text = msg.text.take().and_then(ExportText::into_plain_text);

    let (kind, unknown_shape) = if unknown_type {
        (ChatMessageKind::Other, true)
    } else {
        derive_kind(chat_id, &msg, text.is_some())
    };

    let duration_secs = matches!(
        kind,
        ChatMessageKind::Voice | ChatMessageKind::VideoNote | ChatMessageKind::Video
    )
    .then_some(msg.duration_seconds)
    .flatten()
    .and_then(|secs| u32::try_from(secs).ok());

    let sticker_emoji = (kind == ChatMessageKind::Sticker)
        .then_some(msg.sticker_emoji)
        .flatten()
        .filter(|emoji| !emoji.is_empty());

    Ok(Some((
        ChatMessage {
            chat_id,
            message_id,
            sender: MessageSender {
                id: sender_id,
                name: sender_name,
                // Set by `import_chat_export`, since exports do not say.
                is_bot: false,
            },
            created_at,
            kind,
            text,
            reply_to_message_id,
            reply_to_sender_id,
            media_group_id: msg.media_group_id,
            is_forward,
            duration_secs,
            file_unique_id: None,
            file_id: None,
            sticker_set_name: None,
            sticker_emoji,
            source: MessageSource::Import,
            edited_at,
        },
        unknown_shape,
    )))
}

fn derive_kind(chat_id: ChatId, msg: &ExportMessage, has_text: bool) -> (ChatMessageKind, bool) {
    if let Some(media_type) = msg.media_type.as_deref() {
        return match media_type {
            "sticker" => (ChatMessageKind::Sticker, false),
            "animation" => (ChatMessageKind::Animation, false),
            "voice_message" => (ChatMessageKind::Voice, false),
            "video_message" => (ChatMessageKind::VideoNote, false),
            "video_file" => (ChatMessageKind::Video, false),
            "audio_file" => (ChatMessageKind::Audio, false),
            other => {
                warn!(
                    chat_id = chat_id.0,
                    message_id = msg.id,
                    media_type = other,
                    "Unknown exported media_type; storing as other"
                );
                (ChatMessageKind::Other, true)
            }
        };
    }
    if msg.photo.is_some() {
        return (ChatMessageKind::Photo, false);
    }
    if msg.poll.is_some() {
        return (ChatMessageKind::Poll, false);
    }
    if msg.file.is_some() || msg.file_name.is_some() {
        return (ChatMessageKind::Document, false);
    }
    if msg.has_known_other_content() {
        return (ChatMessageKind::Other, false);
    }
    if has_text {
        return (ChatMessageKind::Text, false);
    }
    warn!(
        chat_id = chat_id.0,
        message_id = msg.id,
        "Unknown exported message shape; storing as other"
    );
    (ChatMessageKind::Other, true)
}

fn resolve_reply(
    msg: &ExportMessage,
    chat_id: ChatId,
    topic_created_ids: &HashSet<MessageId>,
    senders_by_message: &HashMap<MessageId, i64>,
) -> (Option<MessageId>, Option<i64>) {
    let Some(parent_id) = msg.reply_to_message_id.map(MessageId) else {
        return (None, None);
    };
    if let Some(peer) = &msg.reply_to_peer_id {
        let same_chat = parse_peer_id(peer).is_some_and(|peer_id| peer_id == chat_id.0);
        if !same_chat {
            return (None, None);
        }
    }
    if topic_created_ids.contains(&parent_id) {
        return (None, None);
    }
    let parent_sender = senders_by_message.get(&parent_id).copied();
    (Some(parent_id), parent_sender)
}

fn parse_sender_id(msg: &ExportMessage, chat_id: ChatId) -> Result<Option<i64>, ImportError> {
    let Some(raw) = &msg.from_id else {
        return Ok(Some(chat_id.0));
    };
    parse_peer_id(raw)
        .map(Some)
        .ok_or_else(|| ImportError::InvalidPeerId {
            message_id: msg.id,
            value: raw.to_string(),
        })
}

fn parse_peer_id(raw: &RawPeerId) -> Option<i64> {
    match raw {
        RawPeerId::Numeric(id) => (*id > 0).then_some(*id),
        RawPeerId::Prefixed(value) => {
            if let Some(rest) = value.strip_prefix("user") {
                return rest.parse::<i64>().ok().filter(|id| *id > 0);
            }
            if let Some(rest) = value.strip_prefix("channel") {
                return rest
                    .parse::<i64>()
                    .ok()
                    .filter(|id| *id > 0)
                    .and_then(|id| SUPERGROUP_ID_OFFSET.checked_sub(id));
            }
            if let Some(rest) = value.strip_prefix("chat") {
                return rest
                    .parse::<i64>()
                    .ok()
                    .filter(|id| *id > 0)
                    .and_then(i64::checked_neg);
            }
            None
        }
    }
}

fn parse_required_timestamp(
    message_id: i32,
    timestamp: Option<UnixTimestamp>,
) -> Result<DateTime<Utc>, ImportError> {
    let ts = timestamp.ok_or(ImportError::MissingTimestamp { message_id })?;
    parse_timestamp(message_id, ts)
}

fn parse_timestamp(
    message_id: i32,
    timestamp: UnixTimestamp,
) -> Result<DateTime<Utc>, ImportError> {
    DateTime::from_timestamp(timestamp.0, 0).ok_or(ImportError::InvalidTimestamp {
        message_id,
        timestamp: timestamp.0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use claims::{assert_err, assert_none, assert_ok, assert_ok_eq, assert_some_eq};
    use rstest::rstest;
    use serde_json::json;

    #[rstest]
    #[case::private_supergroup("private_supergroup", 1_234_567_890, -1_001_234_567_890)]
    #[case::public_supergroup("public_supergroup", 2_000_000_001, -1_002_000_000_001)]
    #[case::short_supergroup("private_supergroup", 123_456_789, -1_000_123_456_789)]
    #[case::private_group("private_group", 555_123, -555_123)]
    fn converts_group_chat_ids(
        #[case] chat_type: &str,
        #[case] raw_id: i64,
        #[case] expected: i64,
    ) {
        assert_ok_eq!(convert_chat_id(chat_type, raw_id), ChatId(expected));
    }

    #[rstest]
    #[case::personal("personal_chat", 42)]
    #[case::bot("bot_chat", 42)]
    #[case::public_channel("public_channel", 1_234_567_890)]
    #[case::private_channel("private_channel", 1_234_567_890)]
    #[case::zero_id("private_supergroup", 0)]
    #[case::negative_id("private_supergroup", -100)]
    fn rejects_non_group_or_invalid_chat_ids(#[case] chat_type: &str, #[case] raw_id: i64) {
        assert_err!(convert_chat_id(chat_type, raw_id));
    }

    #[rstest]
    #[case::user(RawPeerId::Prefixed("user42".to_owned()), Some(42))]
    #[case::channel(
        RawPeerId::Prefixed("channel1234567890".to_owned()),
        Some(-1_001_234_567_890)
    )]
    #[case::chat(RawPeerId::Prefixed("chat99".to_owned()), Some(-99))]
    #[case::legacy_numeric(RawPeerId::Numeric(77), Some(77))]
    #[case::unknown_prefix(RawPeerId::Prefixed("peer42".to_owned()), None)]
    #[case::non_numeric(RawPeerId::Prefixed("userabc".to_owned()), None)]
    #[case::zero_user(RawPeerId::Prefixed("user0".to_owned()), None)]
    fn parses_peer_ids(#[case] raw: RawPeerId, #[case] expected: Option<i64>) {
        assert_eq!(parse_peer_id(&raw), expected);
    }

    #[test]
    fn flattens_plain_and_entity_text() {
        let plain: ExportText = assert_ok!(serde_json::from_value(json!("hello")));
        assert_some_eq!(plain.into_plain_text(), "hello");

        let empty: ExportText = assert_ok!(serde_json::from_value(json!("")));
        assert_none!(empty.into_plain_text());

        let parts: ExportText = assert_ok!(serde_json::from_value(json!([
            "Box ",
            { "type": "bold", "text": "now" },
            " ",
            { "type": "text_link", "text": "telemetry", "href": "https://example.com" },
            "!"
        ])));
        assert_some_eq!(parts.into_plain_text(), "Box now telemetry!");
    }

    #[test]
    fn formats_import_summary() {
        let summary = ImportSummary {
            chat_id: -1_001_234_567_890,
            inserted: 10,
            skipped_duplicates: 2,
            skipped_opted_out: 1,
            skipped_service: 3,
            unknown_shapes: 4,
            marked_bots: 5,
        };
        assert_eq!(
            summary.to_string(),
            "Imported chat -1001234567890:\n  inserted: 10\n  skipped (duplicate): 2\n  skipped (opted out): 1\n  skipped (service): 3\n  unknown shapes: 4\n  existing rows marked as bot: 5"
        );
    }
}
