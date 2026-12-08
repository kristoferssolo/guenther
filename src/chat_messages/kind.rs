use strum::{Display, EnumString, IntoStaticStr};
use teloxide::types::{MediaKind, Message, MessageKind};

/// What a chat message contains, stored in `chat_messages.kind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Display, EnumString, IntoStaticStr)]
#[strum(serialize_all = "snake_case")]
pub enum ChatMessageKind {
    Text,
    Photo,
    Video,
    /// A GIF, which Telegram sends as a silent MP4.
    Animation,
    Sticker,
    Voice,
    VideoNote,
    Audio,
    Document,
    Poll,
    Other,
}

impl ChatMessageKind {
    /// The kind of `msg`, or `None` for service messages such as joins,
    /// pins, and title changes.
    pub const fn of(msg: &Message) -> Option<Self> {
        let media = match &msg.kind {
            MessageKind::Common(common) => &common.media_kind,
            MessageKind::Dice(_) => return Some(Self::Other),
            _ => return None,
        };
        let kind = match media {
            MediaKind::Text(_) => Self::Text,
            MediaKind::Photo(_) => Self::Photo,
            MediaKind::Video(_) => Self::Video,
            MediaKind::Animation(_) => Self::Animation,
            MediaKind::Sticker(_) => Self::Sticker,
            MediaKind::Voice(_) => Self::Voice,
            MediaKind::VideoNote(_) => Self::VideoNote,
            MediaKind::Audio(_) => Self::Audio,
            MediaKind::Document(_) => Self::Document,
            MediaKind::Poll(_) => Self::Poll,
            MediaKind::Contact(_)
            | MediaKind::PaidMedia(_)
            | MediaKind::Game(_)
            | MediaKind::Venue(_)
            | MediaKind::Location(_)
            | MediaKind::Checklist(_)
            | MediaKind::Story(_) => Self::Other,
            MediaKind::Migration(_) => return None,
        };
        Some(kind)
    }
}

/// Where a stored chat message came from, stored in `chat_messages.source`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Display, EnumString, IntoStaticStr)]
#[strum(serialize_all = "snake_case")]
pub enum MessageSource {
    /// Recorded by the bot as the message arrived.
    Live,
    /// Read from a Telegram Desktop chat export.
    Import,
}
