mod media;
mod peer;
mod schema;

pub use crate::chat_messages::import::peer::convert_chat_id;

use crate::{
    chat_messages::{
        ChatMessage, ChatMessageKind, ChatMessages, ChatMessagesError, MessageSource, StoredMedia,
        import::{
            media::{ExportMedia, MediaCounts},
            peer::{parse_peer_id, parse_sender_id},
            schema::{ChatExport, ExportMessage, ExportText, UnixTimestamp},
        },
    },
    utils::MessageSender,
};
use chrono::{DateTime, Utc};
use std::{
    collections::{HashMap, HashSet},
    fmt::{self, Display, Formatter},
    io,
    path::{Path, PathBuf},
};
use teloxide::types::{ChatId, MessageId};
use thiserror::Error;
use tracing::warn;

#[derive(Debug, Error)]
pub enum ImportError {
    #[error("Failed to read export file: {0}")]
    Io(#[from] std::io::Error),

    #[error("Failed to parse Telegram export JSON: {0}")]
    Json(#[from] serde_json::Error),

    #[error("Failed to read or store media file `{}`: {source}", path.display())]
    MediaFile { path: PathBuf, source: io::Error },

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
    /// Stickers and GIFs whose file was read from the export
    pub media_files: usize,
    /// Stickers and GIFs whose file the export did not include
    pub missing_media: usize,
    /// Rows stored earlier, such as by a text-only import, newly given the
    /// hash of their sticker or GIF file.
    pub file_hashes_added: usize,
}

impl Display for ImportSummary {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        writeln!(f, "Imported chat {}:", self.chat_id)?;
        writeln!(f, "  inserted: {}", self.inserted)?;
        writeln!(f, "  skipped (duplicate): {}", self.skipped_duplicates)?;
        writeln!(f, "  skipped (opted out): {}", self.skipped_opted_out)?;
        writeln!(f, "  skipped (service): {}", self.skipped_service)?;
        writeln!(f, "  unknown shapes: {}", self.unknown_shapes)?;
        writeln!(f, "  existing rows marked as bot: {}", self.marked_bots)?;
        writeln!(f, "  sticker and GIF files read: {}", self.media_files)?;
        writeln!(f, "  sticker and GIF files missing: {}", self.missing_media)?;
        write!(
            f,
            "  existing rows given a file hash: {}",
            self.file_hashes_added
        )
    }
}

struct ParsedExport {
    chat_id: ChatId,
    messages: Vec<ChatMessage>,
    /// The export `file` value of each message in `messages`
    files: Vec<Option<String>>,
    skipped_service: usize,
    unknown_shapes: usize,
}

struct ConvertedMessage {
    message: ChatMessage,
    unknown_shape: bool,
    /// The export's `file` value
    file: Option<String>,
}

/// Parse a Telegram Desktop JSON chat export from `bytes` and import its
/// messages into `store`, without sticker and GIF files.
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
    import(store, bytes, None, bot_user_ids).await
}

/// Read a Telegram Desktop JSON chat export at `path` and import its messages
/// into `store`, as [`import_chat_export`] does.
///
/// Sticker and GIF files the export included, at the paths its `file` fields
/// give relative to `path`'s directory, are hashed to group repeats and
/// stored in `media` for the Mini App. Stored messages without a hash yet,
/// such as from a text-only import, get theirs. Without the files, stickers
/// and GIFs are still counted.
///
/// # Errors
///
/// Returns an error if reading the export or one of its files, parsing the
/// export, storing a file, or writing to the database fails.
pub async fn import_chat_export_file(
    store: &ChatMessages,
    path: &Path,
    media: &StoredMedia,
    bot_user_ids: &[i64],
) -> Result<ImportSummary, ImportError> {
    let bytes = tokio::fs::read(path).await?;
    let export_dir = path.parent().unwrap_or_else(|| Path::new("."));
    let media = ExportMedia {
        export_dir,
        stored: media,
    };
    import(store, &bytes, Some(media), bot_user_ids).await
}

async fn import(
    store: &ChatMessages,
    bytes: &[u8],
    media: Option<ExportMedia<'_>>,
    bot_user_ids: &[i64],
) -> Result<ImportSummary, ImportError> {
    let export: ChatExport = serde_json::from_slice(bytes)?;
    let mut parsed = convert_export(export)?;
    for message in &mut parsed.messages {
        message.sender.is_bot = bot_user_ids.contains(&message.sender.id);
    }
    let (media_counts, read_files) = match &media {
        Some(media) => {
            let (counts, files) = media.hash(&mut parsed.messages, &parsed.files).await?;
            (counts, Some(files))
        }
        None => (MediaCounts::all_missing(&parsed.messages), None),
    };
    let batch = store.record_batch(&parsed.messages).await?;
    let marked_bots = store
        .mark_imported_bots(parsed.chat_id, bot_user_ids)
        .await?;
    let hashes: Vec<(MessageId, &str)> = parsed
        .messages
        .iter()
        .filter_map(|message| Some((message.message_id, message.file_hash.as_deref()?)))
        .collect();
    let file_hashes_added = store.set_file_hashes(parsed.chat_id, &hashes).await?;
    if let (Some(media), Some(files)) = (&media, &read_files) {
        let kept = store.file_hashes(parsed.chat_id).await?;
        media.store(files, &kept).await?;
    }
    Ok(ImportSummary {
        chat_id: parsed.chat_id.0,
        inserted: batch.inserted,
        skipped_duplicates: batch.duplicates,
        skipped_opted_out: batch.opted_out,
        skipped_service: parsed.skipped_service,
        unknown_shapes: parsed.unknown_shapes,
        marked_bots: usize::try_from(marked_bots).unwrap_or(usize::MAX),
        media_files: media_counts.files,
        missing_media: media_counts.missing,
        file_hashes_added: usize::try_from(file_hashes_added).unwrap_or(usize::MAX),
    })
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
    let mut files = Vec::with_capacity(export.messages.len());
    let mut skipped_service: usize = 0;
    let mut unknown_shapes: usize = 0;

    for msg in export.messages {
        if msg.kind == "service" {
            skipped_service = skipped_service.saturating_add(1);
            continue;
        }
        let Some(converted) = convert_message(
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
        if converted.unknown_shape {
            unknown_shapes = unknown_shapes.saturating_add(1);
        }
        messages.push(converted.message);
        files.push(converted.file);
    }

    Ok(ParsedExport {
        chat_id,
        messages,
        files,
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
) -> Result<Option<ConvertedMessage>, ImportError> {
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

    let file = match msg.file {
        Some(serde_json::Value::String(file)) => Some(file),
        _ => None,
    };

    Ok(Some(ConvertedMessage {
        message: ChatMessage {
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
            // Set by `ExportMedia::hash` from the file
            file_hash: None,
            sticker_set_name: None,
            sticker_emoji,
            source: MessageSource::Import,
            edited_at,
        },
        unknown_shape,
        file,
    }))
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
