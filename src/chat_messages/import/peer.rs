//! Telegram Desktop export peer ids, converted to the Bot API ids live
//! recording uses

use crate::chat_messages::import::{
    ImportError,
    schema::{ExportMessage, RawPeerId},
};
use teloxide::types::ChatId;

/// Offset used by `TDLib` and the Telegram Bot API to turn a positive
/// supergroup/channel id into a negative chat id (`-1_000_000_000_000 - id`).
const SUPERGROUP_ID_OFFSET: i64 = -1_000_000_000_000;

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

pub fn parse_sender_id(msg: &ExportMessage, chat_id: ChatId) -> Result<Option<i64>, ImportError> {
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

pub fn parse_peer_id(raw: &RawPeerId) -> Option<i64> {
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

#[cfg(test)]
mod tests {
    use super::*;
    use claims::{assert_err, assert_ok_eq};
    use rstest::rstest;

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
}
