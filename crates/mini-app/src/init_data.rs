//! Verification of the `initData` that Telegram passes to a Mini App, per
//! <https://core.telegram.org/bots/webapps#validating-data-received-via-the-mini-app>

use chrono::{DateTime, TimeDelta, Utc};
use hmac::{
    Hmac, KeyInit, Mac,
    digest::{Key, MacError},
};
use serde::Deserialize;
use sha2::Sha256;
use std::fmt::{self, Debug, Formatter};
use thiserror::Error;
use url::form_urlencoded;

type HmacSha256 = Hmac<Sha256>;

/// How long signed `initData` stays valid.
const MAX_AGE: TimeDelta = TimeDelta::hours(24);
/// How far `auth_date` may be ahead of the server clock.
const MAX_CLOCK_SKEW: TimeDelta = TimeDelta::seconds(60);

/// Why `initData` was rejected.
#[derive(Debug, Error)]
pub enum InitDataError {
    #[error("initData has no hash")]
    MissingHash,

    #[error("initData has more than one hash")]
    DuplicateHash,

    #[error("initData hash is not 64 hex digits: {0}")]
    MalformedHash(#[from] hex::FromHexError),

    #[error("initData signature does not match: {0}")]
    BadSignature(#[from] MacError),

    #[error("initData has no auth_date")]
    MissingAuthDate,

    #[error("initData auth_date `{0}` is not a Unix time")]
    InvalidAuthDate(String),

    #[error("initData from {0} has expired")]
    Expired(DateTime<Utc>),

    #[error("initData auth_date {0} is in the future")]
    FromFuture(DateTime<Utc>),

    #[error("initData has no user")]
    MissingUser,

    #[error("initData user is invalid: {0}")]
    InvalidUser(#[from] serde_json::Error),
}

/// The Telegram user who opened the Mini App.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub struct TelegramUser {
    pub id: i64,
}

/// An HMAC-SHA256 key derived from a bot token and a fixed domain label,
/// hiding the key material from [`Debug`].
#[derive(Clone)]
pub struct HmacKey(HmacSha256);

impl HmacKey {
    pub fn derive(domain: &[u8], bot_token: &str) -> Self {
        let secret = hmac_sha256(domain)
            .chain_update(bot_token)
            .finalize()
            .into_bytes();
        Self(hmac_sha256(&secret))
    }

    pub fn sign_hex(&self, message: &str) -> String {
        hex::encode(self.0.clone().chain_update(message).finalize().into_bytes())
    }

    pub fn verify(&self, message: &str, tag: &[u8; 32]) -> Result<(), MacError> {
        self.0.clone().chain_update(message).verify_slice(tag)
    }
}

impl Debug for HmacKey {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("HmacKey").finish_non_exhaustive()
    }
}

/// Checks `initData` signatures against one bot token.
#[derive(Debug, Clone)]
pub struct InitDataVerifier {
    key: HmacKey,
}

impl InitDataVerifier {
    /// Verify `initData` signed for the bot with `bot_token`.
    pub fn new(bot_token: &str) -> Self {
        Self {
            key: HmacKey::derive(b"WebAppData", bot_token),
        }
    }

    /// The user of `init_data`, the raw query string of
    /// `Telegram.WebApp.initData`, when its signature matches and it was
    /// signed within 24 hours of `now`.
    ///
    /// # Errors
    ///
    /// Returns an error when the hash is missing or does not match, when
    /// `auth_date` is missing, expired, or in the future, or when `user` is
    /// missing or has no integer `id`.
    pub fn verify(
        &self,
        init_data: &str,
        now: DateTime<Utc>,
    ) -> Result<TelegramUser, InitDataError> {
        let (hash, mut fields): (Vec<_>, Vec<_>) =
            form_urlencoded::parse(init_data.as_bytes()).partition(|(key, _)| key == "hash");
        let hash = match hash.as_slice() {
            [] => return Err(InitDataError::MissingHash),
            [(_, hash)] => hash,
            _ => return Err(InitDataError::DuplicateHash),
        };
        let mut tag = [0; 32];
        hex::decode_to_slice(hash.as_bytes(), &mut tag)?;

        fields.sort_by(|(left, _), (right, _)| left.cmp(right));
        let data_check_string = fields
            .iter()
            .map(|(key, value)| format!("{key}={value}"))
            .collect::<Vec<_>>()
            .join("\n");
        self.key.verify(&data_check_string, &tag)?;

        let field = |name: &str| {
            fields
                .iter()
                .find_map(|(key, value)| (key == name).then_some(value.as_ref()))
        };
        let auth_date = field("auth_date").ok_or(InitDataError::MissingAuthDate)?;
        let auth_date = auth_date
            .parse()
            .ok()
            .and_then(|seconds| DateTime::from_timestamp(seconds, 0))
            .ok_or_else(|| InitDataError::InvalidAuthDate(auth_date.to_owned()))?;
        if now.signed_duration_since(auth_date) > MAX_AGE {
            return Err(InitDataError::Expired(auth_date));
        }
        if auth_date.signed_duration_since(now) > MAX_CLOCK_SKEW {
            return Err(InitDataError::FromFuture(auth_date));
        }

        let user = field("user").ok_or(InitDataError::MissingUser)?;
        Ok(serde_json::from_str(user)?)
    }
}

/// HMAC-SHA256 keyed with `key`, which must fit in one 64-byte SHA-256 block.
///
/// HMAC pads shorter keys with zeros (RFC 2104), so this equals
/// `new_from_slice` without its error, which HMAC never returns.
fn hmac_sha256(key: &[u8]) -> HmacSha256 {
    debug_assert!(key.len() <= 64, "HMAC-SHA256 key longer than a block");
    let mut padded = Key::<HmacSha256>::default();
    padded
        .iter_mut()
        .zip(key)
        .for_each(|(byte, key_byte)| *byte = *key_byte);
    HmacSha256::new(&padded)
}

#[cfg(test)]
mod tests {
    use super::*;
    use claims::{assert_ok_eq, assert_some};
    use rstest::rstest;
    use std::assert_matches;

    const BOT_TOKEN: &str = "1234567890:AAH-test-token-for-wrapped";
    const INIT_DATA: &str = "auth_date=1765195200&chat_instance=-4630297385432551010&chat_type=supergroup&signature=x8bGl1y2EvJjF8nT5UyH0tqCgr5Y3KOd5xa6Sb3S3bJcXJ7Mqm4gZlS0wQ4bk-uEyA2mpD9qO0V8bP2N-Wr0Bg&user=%7B%22id%22%3A102%2C%22first_name%22%3A%22Edgars%22%2C%22language_code%22%3A%22lv%22%2C%22allows_write_to_pm%22%3Atrue%7D&hash=c4e7ef3da7173d1716bd2bbc1fe709a6bbab2126f83af8db505ca5dcc7cdede8";

    fn signed_at() -> DateTime<Utc> {
        assert_some!(DateTime::from_timestamp(1_765_195_200, 0))
    }

    #[test]
    fn accepts_a_valid_signature() {
        let verifier = InitDataVerifier::new(BOT_TOKEN);
        assert_ok_eq!(
            verifier.verify(INIT_DATA, signed_at()),
            TelegramUser { id: 102 }
        );
    }

    #[rstest]
    #[case::tampered_user(INIT_DATA.replace("%22id%22%3A102", "%22id%22%3A103"), BOT_TOKEN)]
    #[case::tampered_chat_type(INIT_DATA.replace("supergroup", "private"), BOT_TOKEN)]
    #[case::other_bot(INIT_DATA.to_owned(), "1234567890:AAH-another-token")]
    fn rejects_a_bad_signature(#[case] init_data: String, #[case] bot_token: &str) {
        let verifier = InitDataVerifier::new(bot_token);
        assert_matches!(
            verifier.verify(&init_data, signed_at()),
            Err(InitDataError::BadSignature(_))
        );
    }

    #[test]
    fn rejects_a_missing_hash() {
        let verifier = InitDataVerifier::new(BOT_TOKEN);
        let (unsigned, _) = assert_some!(INIT_DATA.split_once("&hash="));
        assert_matches!(
            verifier.verify(unsigned, signed_at()),
            Err(InitDataError::MissingHash)
        );
    }

    #[test]
    fn rejects_expired_init_data() {
        let verifier = InitDataVerifier::new(BOT_TOKEN);
        let now = assert_some!(signed_at().checked_add_signed(TimeDelta::seconds(86_401)));
        assert_matches!(
            verifier.verify(INIT_DATA, now),
            Err(InitDataError::Expired(_))
        );
    }
}
