use serde::{Deserialize, de::IgnoredAny};
use serde_json::Value;
use strum::Display;

/// Root object of a single-chat Telegram Desktop JSON export (`result.json`).
#[derive(Debug, Deserialize)]
pub struct ChatExport {
    pub name: Option<String>,
    #[serde(rename = "type")]
    pub chat_type: String,
    pub id: i64,
    #[serde(default)]
    pub messages: Vec<ExportMessage>,
}

/// One entry in `ChatExport.messages`.
#[derive(Debug, Deserialize)]
pub struct ExportMessage {
    pub id: i32,
    #[serde(rename = "type")]
    pub kind: String,
    pub action: Option<String>,
    pub date_unixtime: Option<UnixTimestamp>,
    pub edited_unixtime: Option<UnixTimestamp>,
    pub from: Option<String>,
    pub from_id: Option<RawPeerId>,
    pub text: Option<ExportText>,
    pub reply_to_message_id: Option<i32>,
    pub reply_to_peer_id: Option<RawPeerId>,
    pub forwarded_from: Option<String>,
    pub forwarded_from_id: Option<IgnoredAny>,
    pub media_group_id: Option<String>,
    pub media_type: Option<String>,
    pub photo: Option<IgnoredAny>,
    pub file: Option<Value>,
    pub file_name: Option<String>,
    pub poll: Option<IgnoredAny>,
    pub duration_seconds: Option<i64>,
    pub sticker_emoji: Option<String>,
    pub location_information: Option<IgnoredAny>,
    pub contact_information: Option<IgnoredAny>,
    pub contact_vcard: Option<IgnoredAny>,
    pub place_name: Option<IgnoredAny>,
    pub live_location_period_seconds: Option<IgnoredAny>,
    pub game_title: Option<IgnoredAny>,
    pub invoice_information: Option<IgnoredAny>,
    pub giveaway_information: Option<IgnoredAny>,
    pub paid_media: Option<IgnoredAny>,
    pub paid_stars_amount: Option<IgnoredAny>,
    pub story_id: Option<IgnoredAny>,
    pub todo_list: Option<IgnoredAny>,
}

impl ExportMessage {
    /// Whether this message carries a known non-media attachment stored as
    /// `ChatMessageKind::Other`.
    pub const fn has_known_other_content(&self) -> bool {
        self.location_information.is_some()
            || self.contact_information.is_some()
            || self.contact_vcard.is_some()
            || self.place_name.is_some()
            || self.live_location_period_seconds.is_some()
            || self.game_title.is_some()
            || self.invoice_information.is_some()
            || self.giveaway_information.is_some()
            || self.paid_media.is_some()
            || self.paid_stars_amount.is_some()
            || self.story_id.is_some()
            || self.todo_list.is_some()
    }
}

/// Telegram Desktop writes `text` either as a plain string or as a mixed list
/// of plain strings and entity objects carrying a `text` string.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub enum ExportText {
    Plain(String),
    Parts(Vec<ExportTextPart>),
}

impl ExportText {
    /// Flatten into plain text, returning `None` when the result is empty.
    pub fn into_plain_text(self) -> Option<String> {
        let plain: String = match self {
            Self::Plain(text) => text,
            Self::Parts(parts) => parts
                .into_iter()
                .map(|part| match part {
                    ExportTextPart::Plain(text) | ExportTextPart::Entity { text } => text,
                })
                .collect(),
        };
        (!plain.is_empty()).then_some(plain)
    }
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub enum ExportTextPart {
    Plain(String),
    Entity { text: String },
}

/// Peer identifier in Telegram Desktop exports, normally a prefixed string
/// (`user123`, `channel123`, `chat123`) or a legacy numeric user id.
#[derive(Debug, Clone, Display, Deserialize)]
#[serde(untagged)]
pub enum RawPeerId {
    #[strum(to_string = "{0}")]
    Prefixed(String),
    #[strum(to_string = "{0}")]
    Numeric(i64),
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RawTimestamp {
    Int(i64),
    Str(String),
}

/// Unix timestamp in seconds, serialized by Telegram Desktop as a decimal
/// string and also accepted as an integer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(try_from = "RawTimestamp")]
pub struct UnixTimestamp(pub i64);

impl TryFrom<RawTimestamp> for UnixTimestamp {
    type Error = String;

    fn try_from(raw: RawTimestamp) -> Result<Self, Self::Error> {
        match raw {
            RawTimestamp::Int(value) => Ok(Self(value)),
            RawTimestamp::Str(value) => value
                .parse::<i64>()
                .map(Self)
                .map_err(|_| format!("invalid unix timestamp: {value}")),
        }
    }
}
