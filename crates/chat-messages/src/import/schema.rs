use serde::{
    Deserialize, Deserializer,
    de::{self, Visitor},
};
use serde_json::Value;
use std::fmt;

/// Root object of a single-chat Telegram Desktop JSON export (`result.json`).
#[derive(Debug, Deserialize)]
pub struct ChatExport {
    #[serde(default)]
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
    #[serde(default)]
    pub action: Option<String>,
    #[serde(default)]
    pub date_unixtime: Option<UnixTimestamp>,
    #[serde(default)]
    pub edited_unixtime: Option<UnixTimestamp>,
    #[serde(default)]
    pub from: Option<String>,
    #[serde(default)]
    pub from_id: Option<RawPeerId>,
    #[serde(default)]
    pub text: Option<ExportText>,
    #[serde(default)]
    pub reply_to_message_id: Option<i32>,
    #[serde(default)]
    pub reply_to_peer_id: Option<RawPeerId>,
    #[serde(default)]
    pub forwarded_from: Option<String>,
    #[serde(default)]
    pub forwarded_from_id: Option<Value>,
    #[serde(default)]
    pub media_group_id: Option<String>,
    #[serde(default)]
    pub media_type: Option<String>,
    #[serde(default)]
    pub photo: Option<Value>,
    #[serde(default)]
    pub file: Option<Value>,
    #[serde(default)]
    pub file_name: Option<String>,
    #[serde(default)]
    pub poll: Option<Value>,
    #[serde(default)]
    pub duration_seconds: Option<i64>,
    #[serde(default)]
    pub sticker_emoji: Option<String>,
    #[serde(default)]
    pub location_information: Option<Value>,
    #[serde(default)]
    pub contact_information: Option<Value>,
    #[serde(default)]
    pub contact_vcard: Option<Value>,
    #[serde(default)]
    pub place_name: Option<Value>,
    #[serde(default)]
    pub live_location_period_seconds: Option<Value>,
    #[serde(default)]
    pub game_title: Option<Value>,
    #[serde(default)]
    pub invoice_information: Option<Value>,
    #[serde(default)]
    pub giveaway_information: Option<Value>,
    #[serde(default)]
    pub paid_media: Option<Value>,
    #[serde(default)]
    pub paid_stars_amount: Option<Value>,
    #[serde(default)]
    pub story_id: Option<Value>,
    #[serde(default)]
    pub todo_list: Option<Value>,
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
        let plain = match self {
            Self::Plain(text) => text,
            Self::Parts(parts) => {
                let mut combined = String::new();
                for part in parts {
                    match part {
                        ExportTextPart::Plain(text) | ExportTextPart::Entity { text } => {
                            combined.push_str(&text);
                        }
                    }
                }
                combined
            }
        };
        if plain.is_empty() { None } else { Some(plain) }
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
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum RawPeerId {
    Prefixed(String),
    Numeric(i64),
}

impl fmt::Display for RawPeerId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Prefixed(value) => f.write_str(value),
            Self::Numeric(value) => write!(f, "{value}"),
        }
    }
}

/// Unix timestamp in seconds, serialized by Telegram Desktop as a decimal
/// string and also accepted as an integer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UnixTimestamp(pub i64);

impl<'de> Deserialize<'de> for UnixTimestamp {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct TimestampVisitor;

        impl Visitor<'_> for TimestampVisitor {
            type Value = UnixTimestamp;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a unix timestamp as an integer or decimal string")
            }

            fn visit_i64<E>(self, value: i64) -> Result<Self::Value, E> {
                Ok(UnixTimestamp(value))
            }

            fn visit_u64<E>(self, value: u64) -> Result<Self::Value, E>
            where
                E: de::Error,
            {
                i64::try_from(value)
                    .map(UnixTimestamp)
                    .map_err(|_| E::custom(format!("unix timestamp out of range: {value}")))
            }

            fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
            where
                E: de::Error,
            {
                value
                    .parse::<i64>()
                    .map(UnixTimestamp)
                    .map_err(|_| E::custom(format!("invalid unix timestamp: {value}")))
            }
        }

        deserializer.deserialize_any(TimestampVisitor)
    }
}
