use std::{ffi::OsStr, mem, path::Path};
use strum::{Display, EnumString, IntoStaticStr};
use teloxide::types::{Chat, LinkPreviewOptions, Message, UserId};
use thiserror::Error;
use tokio::{fs::File, io::AsyncReadExt};
use tracing::warn;

/// Link preview options that suppress the preview, for replies whose links
/// should stay plain text
pub const NO_LINK_PREVIEW: LinkPreviewOptions = LinkPreviewOptions {
    is_disabled: true,
    url: None,
    prefer_small_media: false,
    prefer_large_media: false,
    show_above_text: false,
};

pub const VIDEO_EXTENSIONS: &[&str] = &["mp4", "webm", "mov", "mkv", "avi", "m4v", "3gp"];
pub const IMAGE_EXTENSIONS: &[&str] = &["jpg", "jpeg", "png", "webp", "gif", "bmp"];

/// Media type supported by the Telegram handler.
///
/// The lowercase names are stored in `media_cache.kind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, IntoStaticStr, Display, EnumString)]
#[strum(serialize_all = "lowercase")]
pub enum MediaKind {
    Video,
    Image,
}

fn ext_matches(ext: &str, extensions: &[&str]) -> bool {
    extensions.iter().any(|e| e.eq_ignore_ascii_case(ext))
}

fn detect_from_extension(path: &Path) -> Option<MediaKind> {
    let ext = path.extension().and_then(OsStr::to_str)?;
    if ext_matches(ext, VIDEO_EXTENSIONS) {
        return Some(MediaKind::Video);
    }
    if ext_matches(ext, IMAGE_EXTENSIONS) {
        return Some(MediaKind::Image);
    }
    None
}

fn detect_from_mime(mime_type: &str) -> Option<MediaKind> {
    match mime_type.split('/').next() {
        Some("video") => Some(MediaKind::Video),
        Some("image") => Some(MediaKind::Image),
        _ => None,
    }
}

/// Detect media kind without blocking on file I/O, or `None` when the file is
/// neither a video nor an image.
pub async fn detect_media_kind(path: &Path) -> Option<MediaKind> {
    if let Some(kind) = detect_from_extension(path) {
        return Some(kind);
    }

    let Ok(mut file) = File::open(path).await else {
        warn!(path = ?path.display(), "Failed to open file for media detection");
        return None;
    };

    let mut buffer = vec![0u8; 8192];
    if let Ok(n) = file.read(&mut buffer).await
        && n > 0
    {
        buffer.truncate(n);
        if let Some(k) = infer::get(&buffer) {
            return detect_from_mime(k.mime_type());
        }
    }

    None
}

/// The text of `msg`, or the caption of its media.
pub fn text_or_caption(msg: &Message) -> Option<&str> {
    msg.text().or_else(|| msg.caption())
}

/// The message `msg` replies to. Telegram sets a forum topic's creation
/// message as the parent of every plain message in that topic, which is not
/// a reply.
pub fn replied_to(msg: &Message) -> Option<&Message> {
    msg.reply_to_message()
        .filter(|parent| parent.forum_topic_created().is_none())
}

/// The sender of a message, as stored in the database.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageSender {
    /// Telegram user id, or the (negative) chat id for messages sent on
    /// behalf of a chat, such as channel posts and anonymous admins.
    pub id: i64,
    pub name: String,
    pub is_bot: bool,
}

#[derive(Debug, Error)]
#[error("Telegram user id `{0}` does not fit in the database")]
pub struct UserIdOutOfRange(pub u64);

/// Convert a Telegram [`UserId`] into SQLite's signed 64-bit integer.
///
/// # Errors
///
/// Returns [`UserIdOutOfRange`] when the id exceeds `i64::MAX`.
pub fn user_id_to_i64(id: UserId) -> Result<i64, UserIdOutOfRange> {
    i64::try_from(id.0).map_err(|_| UserIdOutOfRange(id.0))
}

impl MessageSender {
    /// The sender of `msg`.
    ///
    /// # Errors
    ///
    /// Returns an error when the sender's user id does not fit in SQLite.
    pub fn of(msg: &Message) -> Result<Self, UserIdOutOfRange> {
        // Messages sent on behalf of a chat carry a placeholder `from` user.
        let sender = match (&msg.sender_chat, &msg.from) {
            (Some(chat), _) => Self::chat(chat),
            (None, Some(user)) => Self {
                id: user_id_to_i64(user.id)?,
                name: user.full_name(),
                is_bot: user.is_bot,
            },
            (None, None) => Self::chat(&msg.chat),
        };
        Ok(sender)
    }

    fn chat(chat: &Chat) -> Self {
        let name = chat
            .title()
            .or_else(|| chat.username())
            .unwrap_or("unknown")
            .to_owned();
        Self {
            id: chat.id.0,
            name,
            is_bot: false,
        }
    }
}

/// The first word of a person's `full_name`, which leaves out their surname
pub fn first_name(full_name: &str) -> &str {
    full_name.split_whitespace().next().unwrap_or(full_name)
}

/// The first word of `input` and the trimmed rest, which keeps its inner
/// line breaks, for parsing command arguments.
pub fn split_first_word(input: &str) -> (&str, &str) {
    let input = input.trim();
    input
        .split_once(char::is_whitespace)
        .map_or((input, ""), |(word, rest)| (word, rest.trim()))
}

/// Collapse runs of whitespace into single spaces so chat text stays on one line
pub fn one_line(text: &str) -> String {
    join_words(text.split_whitespace())
}

/// Collapse whitespace and drop tokens containing `://`
pub fn strip_urls(text: &str) -> String {
    join_words(text.split_whitespace().filter(|word| !word.contains("://")))
}

fn join_words<'a>(words: impl Iterator<Item = &'a str>) -> String {
    let mut out = String::new();
    for word in words {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    out
}

/// Truncate text by Unicode scalar values and append `...` when needed.
pub fn truncate_with_ellipsis(text: &str, max_chars: usize) -> String {
    let mut indices = text.char_indices();
    if indices.nth(max_chars).is_none() {
        return text.to_owned();
    }
    if max_chars <= 3 {
        return ".".repeat(max_chars);
    }

    let cutoff = text
        .char_indices()
        .nth(max_chars.saturating_sub(3))
        .map_or(text.len(), |(index, _)| index);
    let prefix = text.get(..cutoff).unwrap_or(text);
    let mut out = String::with_capacity(prefix.len().saturating_add(3));
    out.push_str(prefix);
    out.push_str("...");
    out
}

/// `emoji` without surrounding whitespace and the emoji variation selector,
/// which Telegram and LLMs add or leave out inconsistently, as in `❤` and `❤️`.
pub fn normalize_emoji(emoji: &str) -> String {
    emoji.trim().chars().filter(|&c| c != '\u{FE0F}').collect()
}

/// Telegram allows 4096 UTF-16 code units per message; leave conservative headroom
pub const TELEGRAM_MESSAGE_BUDGET: usize = 3_800;

/// Split a multi-line reply on line boundaries so every chunk fits Telegram's limit
pub fn split_message(text: &str) -> Vec<String> {
    split_message_with_budget(text, TELEGRAM_MESSAGE_BUDGET)
}

fn split_message_with_budget(text: &str, max_units: usize) -> Vec<String> {
    let mut chunks = Vec::new();
    let mut current = String::new();
    let mut current_units = 0usize;

    for line in text.split('\n') {
        if current.is_empty() && line.is_empty() {
            continue;
        }
        let line_units = line.encode_utf16().count();
        let added_units = if current.is_empty() {
            line_units
        } else {
            line_units.saturating_add(1)
        };

        if !current.is_empty() && current_units.saturating_add(added_units) > max_units {
            let trimmed_len = current.trim_end_matches('\n').len();
            current.truncate(trimmed_len);
            if !current.is_empty() {
                chunks.push(mem::take(&mut current));
            }
            current_units = 0;
            if line.is_empty() {
                continue;
            }
        }

        if !current.is_empty() {
            current.push('\n');
            current_units = current_units.saturating_add(1);
        }
        current.push_str(line);
        current_units = current_units.saturating_add(line_units);
    }

    let trimmed_len = current.trim_end_matches('\n').len();
    current.truncate(trimmed_len);
    if !current.is_empty() || chunks.is_empty() {
        chunks.push(current);
    }

    chunks
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    #[rstest]
    #[case("video/mp4", Some(MediaKind::Video))]
    #[case("image/png", Some(MediaKind::Image))]
    #[case("text/plain", None)]
    fn detect_media_kind_by_mime(#[case] mime_type: &str, #[case] expected: Option<MediaKind>) {
        assert_eq!(detect_from_mime(mime_type), expected);
    }

    #[rstest]
    #[case("video.mp4", Some(MediaKind::Video))]
    #[case("VIDEO.MP4", Some(MediaKind::Video))]
    #[case("image.jpg", Some(MediaKind::Image))]
    #[case("IMAGE.JPG", Some(MediaKind::Image))]
    #[case("unknown.txt", None)]
    fn detect_media_kind_by_extension(#[case] name: &str, #[case] expected: Option<MediaKind>) {
        assert_eq!(detect_from_extension(Path::new(name)), expected);
    }

    #[test]
    fn truncates_without_splitting_utf8_text() {
        assert_eq!(truncate_with_ellipsis("éclair", 5), "éc...");
        assert_eq!(truncate_with_ellipsis("abcdef", 3), "...");
        assert_eq!(truncate_with_ellipsis("abcdef", 2), "..");
    }

    #[test]
    fn splits_long_messages_between_lines() {
        assert_eq!(split_message("one\n\ntwo"), ["one\n\ntwo"]);
        // 🏎 is two UTF-16 units
        assert_eq!(
            split_message_with_budget("🏎🏎\nab\n\ncd", 7),
            ["🏎🏎\nab", "cd"]
        );
    }
}
