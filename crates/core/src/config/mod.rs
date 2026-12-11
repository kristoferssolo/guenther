mod cobalt;
mod f1;
mod ffmpeg;
#[cfg(feature = "openrouter")]
mod openrouter;
mod platform;
mod stickers;
mod telegram;

use jiff::tz::TimeZone;
use std::{
    env,
    net::{Ipv4Addr, SocketAddr, SocketAddrV4},
    path::PathBuf,
};
use tracing::warn;

pub use crate::config::cobalt::CobaltConfig;
pub use crate::config::f1::F1Config;
pub use crate::config::ffmpeg::FfmpegConfig;
#[cfg(feature = "openrouter")]
pub use crate::config::openrouter::OpenRouterConfig;
pub use crate::config::platform::{ParsePlatformError, Platform, PlatformConfig};
pub use crate::config::stickers::StickerConfig;
pub use crate::config::telegram::TelegramConfig;

/// Where the Mini App server listens unless `HTTP_ADDR` says otherwise.
const DEFAULT_HTTP_ADDR: SocketAddr =
    SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 8080));

/// The Mini App short name set in `BotFather` unless `MINI_APP_SHORT_NAME`
/// says otherwise.
const DEFAULT_MINI_APP_SHORT_NAME: &str = "wrapped";

/// Where chat imports store sticker and GIF files unless `WRAPPED_MEDIA_DIR`
/// says otherwise; next to the default database, on the bot's data volume
pub const DEFAULT_STORED_MEDIA_DIR: &str = "data/wrapped-media";

#[derive(Debug, Clone)]
pub struct Config {
    pub chat_id: Option<i64>,
    pub database_url: String,
    /// The chats' time zone, from the IANA name in `TIME_ZONE`; UTC by default.
    pub time_zone: TimeZone,
    /// The Mini App server's address, from `HTTP_ADDR`.
    pub http_addr: SocketAddr,
    /// The Wrapped Mini App's `BotFather` short name, from
    /// `MINI_APP_SHORT_NAME`; `wrapped` by default.
    pub mini_app_short_name: String,
    /// Sticker and GIF files stored by chat imports, from
    /// `WRAPPED_MEDIA_DIR`; `data/wrapped-media` by default.
    pub wrapped_media_dir: PathBuf,
    pub cobalt: CobaltConfig,
    pub platforms: PlatformConfig,
    pub f1: F1Config,
    pub telegram: TelegramConfig,
    pub ffmpeg: FfmpegConfig,
    /// The sticker set to send stickers from; `None` sends no stickers.
    pub stickers: Option<StickerConfig>,
    /// LLM caption settings; `None` keeps the `comments.txt` captions.
    #[cfg(feature = "openrouter")]
    pub openrouter: Option<OpenRouterConfig>,
}

impl Config {
    /// Load configuration from environment variables.
    pub fn from_env() -> Self {
        let chat_id = get_string_from_env("CHAT_ID").and_then(|raw| {
            raw.parse::<i64>()
                .inspect_err(|_| warn!(raw = %raw, "CHAT_ID is set but invalid; expected i64"))
                .ok()
        });
        Self {
            chat_id,
            database_url: get_string_from_env("DATABASE_URL")
                .unwrap_or_else(|| crate::db::DEFAULT_DATABASE_URL.to_owned()),
            time_zone: time_zone_from_env(),
            http_addr: http_addr_from_env(),
            mini_app_short_name: get_string_from_env("MINI_APP_SHORT_NAME")
                .unwrap_or_else(|| DEFAULT_MINI_APP_SHORT_NAME.to_owned()),
            wrapped_media_dir: get_string_from_env("WRAPPED_MEDIA_DIR")
                .unwrap_or_else(|| DEFAULT_STORED_MEDIA_DIR.to_owned())
                .into(),
            cobalt: CobaltConfig::from_env(),
            platforms: PlatformConfig::from_env(),
            f1: F1Config::from_env(),
            telegram: TelegramConfig::from_env(),
            ffmpeg: FfmpegConfig::from_env(),
            stickers: StickerConfig::from_env(),
            #[cfg(feature = "openrouter")]
            openrouter: OpenRouterConfig::from_env(),
        }
    }
}

fn time_zone_from_env() -> TimeZone {
    let Some(raw) = get_string_from_env("TIME_ZONE") else {
        return TimeZone::UTC;
    };
    TimeZone::get(&raw).unwrap_or_else(|err| {
        warn!(raw = %raw, error = %err, "TIME_ZONE is set but invalid; expected an IANA name such as Europe/Riga");
        TimeZone::UTC
    })
}

fn http_addr_from_env() -> SocketAddr {
    let Some(raw) = get_string_from_env("HTTP_ADDR") else {
        return DEFAULT_HTTP_ADDR;
    };
    raw.parse().unwrap_or_else(|err| {
        warn!(raw = %raw, error = %err, default = %DEFAULT_HTTP_ADDR, "HTTP_ADDR is set but invalid; expected an address such as 0.0.0.0:8080");
        DEFAULT_HTTP_ADDR
    })
}

fn get_string_from_env(env_key: &str) -> Option<String> {
    let raw = env_var(env_key)?;
    match raw.trim() {
        "" => None,
        value => Some(value.to_owned()),
    }
}

fn env_var(key: &str) -> Option<String> {
    match env::var(key) {
        Ok(value) => Some(value),
        Err(env::VarError::NotPresent) => None,
        Err(env::VarError::NotUnicode(_)) => {
            warn!(key, "Environment variable is not valid Unicode");
            None
        }
    }
}

fn parse_flag(key: &str, raw: &str) -> bool {
    match raw.to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => true,
        "0" | "false" | "no" | "off" => false,
        _ => {
            warn!(
                key,
                raw, "Expected a boolean such as true or false; treating as false"
            );
            false
        }
    }
}
