use chrono::{FixedOffset, Offset, Utc};
use jiff::tz::TimeZone;
use std::{
    collections::HashSet,
    env,
    net::{Ipv4Addr, SocketAddr, SocketAddrV4},
    path::PathBuf,
};
#[cfg(feature = "openrouter")]
use std::{fmt, time::Duration};
use strum::{Display, EnumString, IntoStaticStr, VariantArray};
use thiserror::Error;
use tracing::warn;
use url::Url;

const DEFAULT_HTTP_ADDR: SocketAddr =
    SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 8080));
const DEFAULT_MINI_APP_SHORT_NAME: &str = "wrapped";
const DEFAULT_COBALT_API_URL: &str = "http://127.0.0.1:9000/";
const DEFAULT_FFMPEG_BIN: &str = "ffmpeg";
const DEFAULT_FFPROBE_BIN: &str = "ffprobe";
const DEFAULT_MEDIA_CHANCE: f64 = 0.1;
const DEFAULT_LOCAL_DIR: &str = "/var/lib/telegram-bot-api";
#[cfg(feature = "openrouter")]
const DEFAULT_CAPTION_WAIT: Duration = Duration::from_secs(8);
#[cfg(feature = "openrouter")]
const DEFAULT_REPLY_COOLDOWN: Duration = Duration::from_secs(30);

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
        Self {
            chat_id: env_parse("CHAT_ID", "i64", |raw| raw.parse().ok()),
            database_url: env_or("DATABASE_URL", crate::db::DEFAULT_DATABASE_URL),
            time_zone: env_parse("TIME_ZONE", "an IANA name such as Europe/Riga", |raw| {
                TimeZone::get(raw).ok()
            })
            .unwrap_or(TimeZone::UTC),
            http_addr: env_parse("HTTP_ADDR", "an address such as 0.0.0.0:8080", |raw| {
                raw.parse().ok()
            })
            .unwrap_or(DEFAULT_HTTP_ADDR),
            mini_app_short_name: env_or("MINI_APP_SHORT_NAME", DEFAULT_MINI_APP_SHORT_NAME),
            wrapped_media_dir: env_or("WRAPPED_MEDIA_DIR", DEFAULT_STORED_MEDIA_DIR),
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

#[derive(Debug, Clone)]
pub struct CobaltConfig {
    pub api_url: String,
    pub api_key: Option<String>,
}

impl CobaltConfig {
    fn from_env() -> Self {
        Self {
            api_url: env_or("COBALT_API_URL", DEFAULT_COBALT_API_URL),
            api_key: env_string("COBALT_API_KEY"),
        }
    }
}

impl Default for CobaltConfig {
    fn default() -> Self {
        Self {
            api_url: DEFAULT_COBALT_API_URL.to_owned(),
            api_key: None,
        }
    }
}

/// Executables used to shrink oversized media, to extract LLM caption frames,
/// and to convert Wrapped GIFs to `WebM`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FfmpegConfig {
    pub ffmpeg: PathBuf,
    pub ffprobe: PathBuf,
}

impl FfmpegConfig {
    fn from_env() -> Self {
        Self {
            ffmpeg: env_or("FFMPEG_BIN", DEFAULT_FFMPEG_BIN),
            ffprobe: env_or("FFPROBE_BIN", DEFAULT_FFPROBE_BIN),
        }
    }
}

impl Default for FfmpegConfig {
    fn default() -> Self {
        Self {
            ffmpeg: PathBuf::from(DEFAULT_FFMPEG_BIN),
            ffprobe: PathBuf::from(DEFAULT_FFPROBE_BIN),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct F1Config {
    pub utc_offset: FixedOffset,
}

impl F1Config {
    fn from_env() -> Self {
        let utc_offset = env_parse("F1_UTC_OFFSET", "+3, +03, or +03:00", parse_utc_offset)
            .unwrap_or_else(|| Utc.fix());
        Self { utc_offset }
    }
}

impl Default for F1Config {
    fn default() -> Self {
        Self {
            utc_offset: Utc.fix(),
        }
    }
}

fn parse_utc_offset(raw: &str) -> Option<FixedOffset> {
    let trimmed = raw.trim();
    let (is_negative, offset) = trimmed
        .strip_prefix('+')
        .map(|s| (false, s))
        .or_else(|| trimmed.strip_prefix('-').map(|s| (true, s)))
        .unwrap_or((false, trimmed));

    let mut parts = offset.split(':');
    let hours = parts
        .next()
        .filter(|value| !value.is_empty())?
        .parse::<i32>()
        .ok()?;
    let minutes = parts.next().unwrap_or("0").parse::<i32>().ok()?;
    if parts.next().is_some() {
        return None;
    }

    let seconds = hours
        .checked_mul(3_600)?
        .checked_add(minutes.checked_mul(60)?)?;
    FixedOffset::east_opt(if is_negative {
        seconds.checked_neg()?
    } else {
        seconds
    })
}

#[derive(Debug, Clone)]
pub struct PlatformConfig {
    enabled: HashSet<Platform>,
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, Display, EnumString, IntoStaticStr, VariantArray,
)]
#[strum(
    serialize_all = "lowercase",
    ascii_case_insensitive,
    parse_err_ty = ParsePlatformError,
    parse_err_fn = ParsePlatformError::new
)]
pub enum Platform {
    Instagram,
    Reddit,
    Tiktok,
    #[strum(to_string = "twitter", serialize = "x")]
    Twitter,
    Youtube,
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("Unknown platform `{0}`")]
pub struct ParsePlatformError(String);

impl ParsePlatformError {
    fn new(value: &str) -> Self {
        Self(value.to_owned())
    }
}

impl PlatformConfig {
    fn from_env() -> Self {
        let Some(raw) = env_var("ENABLED_PLATFORMS") else {
            return Self::default();
        };
        let mut enabled = HashSet::new();
        for name in raw
            .split(',')
            .map(str::trim)
            .filter(|name| !name.is_empty())
        {
            if name.eq_ignore_ascii_case("all") {
                return Self::default();
            }
            match name.parse() {
                Ok(platform) => {
                    enabled.insert(platform);
                }
                Err(error) => warn!(%error, "Unknown platform in ENABLED_PLATFORMS"),
            }
        }
        Self { enabled }
    }

    pub fn is_enabled(&self, platform: Platform) -> bool {
        self.enabled.contains(&platform)
    }
}

impl Default for PlatformConfig {
    fn default() -> Self {
        Self {
            enabled: Platform::VARIANTS.iter().copied().collect(),
        }
    }
}

/// The sticker set Guenther sends stickers from.
#[derive(Debug, Clone, PartialEq)]
pub struct StickerConfig {
    /// The set's name, as in `t.me/addstickers/<name>`, from `STICKER_SET`.
    pub set_name: String,
    /// Chance of a random sticker after delivered media, from 0 to 1, from
    /// `STICKER_CHANCE`.
    pub media_chance: f64,
}

impl StickerConfig {
    /// Read the settings, or `None` unless `STICKER_SET` is set.
    fn from_env() -> Option<Self> {
        let set_name = env_string("STICKER_SET")?;
        let media_chance = env_parse("STICKER_CHANCE", "a number from 0 to 1", |raw| {
            raw.parse().ok().filter(|c| (0.0..=1.0).contains(c))
        })
        .unwrap_or(DEFAULT_MEDIA_CHANCE);
        Some(Self {
            set_name,
            media_chance,
        })
    }
}

/// Telegram Bot API settings.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TelegramConfig {
    /// Bot API server to use instead of the cloud API, such as a proxy or a
    /// self-hosted `telegram-bot-api`.
    pub api_url: Option<Url>,
    /// Data directory of a `telegram-bot-api --local` server at `api_url`,
    /// mounted at the same path. Set only in local mode, which accepts larger
    /// uploads; always `None` without `api_url`.
    pub local_dir: Option<PathBuf>,
}

impl TelegramConfig {
    fn from_env() -> Self {
        let api_url = env_parse("TELEGRAM_API_URL", "a valid URL", |raw| {
            Url::parse(raw.trim_end_matches('/')).ok()
        });
        let local = env_flag("TELEGRAM_API_LOCAL");
        if local && api_url.is_none() {
            warn!("TELEGRAM_API_LOCAL is set without TELEGRAM_API_URL; using cloud upload limits");
        }
        let local_dir =
            (local && api_url.is_some()).then(|| env_or("TELEGRAM_API_DIR", DEFAULT_LOCAL_DIR));
        Self { api_url, local_dir }
    }

    /// Whether `api_url` runs `telegram-bot-api --local`.
    #[must_use]
    pub const fn is_local(&self) -> bool {
        self.local_dir.is_some()
    }
}

/// `OpenRouter` settings for LLM-written media captions and replies.
#[cfg(feature = "openrouter")]
#[derive(Clone)]
pub struct OpenRouterConfig {
    pub api_key: String,
    pub model: String,
    /// Send videos as video input instead of extracted frames. Needs a model
    /// that accepts video.
    pub video_input: bool,
    /// How long media waits for the LLM caption before going out with a
    /// static caption that is edited later.
    pub caption_wait: Duration,
    /// Minimum time between two in-character replies in one chat.
    pub reply_cooldown: Duration,
}

#[cfg(feature = "openrouter")]
impl OpenRouterConfig {
    /// Read the settings, or `None` unless both `OPENROUTER_API_KEY` and
    /// `OPENROUTER_MODEL` are set.
    fn from_env() -> Option<Self> {
        let (api_key, model) = match (
            env_string("OPENROUTER_API_KEY"),
            env_string("OPENROUTER_MODEL"),
        ) {
            (Some(api_key), Some(model)) => (api_key, model),
            (None, None) => return None,
            (key, _) => {
                let (set, missing) = if key.is_some() {
                    ("OPENROUTER_API_KEY", "OPENROUTER_MODEL")
                } else {
                    ("OPENROUTER_MODEL", "OPENROUTER_API_KEY")
                };
                warn!("{set} is set without {missing}; LLM captions are disabled");
                return None;
            }
        };

        Some(Self {
            api_key,
            model,
            video_input: env_flag("OPENROUTER_VIDEO_INPUT"),
            caption_wait: env_secs("OPENROUTER_CAPTION_WAIT_SECS", DEFAULT_CAPTION_WAIT),
            reply_cooldown: env_secs("OPENROUTER_REPLY_COOLDOWN_SECS", DEFAULT_REPLY_COOLDOWN),
        })
    }
}

#[cfg(feature = "openrouter")]
impl fmt::Debug for OpenRouterConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OpenRouterConfig")
            .field("api_key", &"<redacted>")
            .field("model", &self.model)
            .field("video_input", &self.video_input)
            .field("caption_wait", &self.caption_wait)
            .field("reply_cooldown", &self.reply_cooldown)
            .finish()
    }
}

#[cfg(feature = "openrouter")]
fn env_secs(key: &str, default: Duration) -> Duration {
    env_parse(key, "a whole number of seconds", |raw| {
        raw.parse().ok().map(Duration::from_secs)
    })
    .unwrap_or(default)
}

/// The trimmed value of `key`, or `None` when unset, blank, or non-Unicode.
pub fn env_string(key: &str) -> Option<String> {
    let raw = env_var(key)?;
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn env_or<T: From<String>>(key: &str, default: &str) -> T {
    env_string(key).unwrap_or_else(|| default.to_owned()).into()
}

fn env_parse<T>(key: &str, expected: &str, parse: impl FnOnce(&str) -> Option<T>) -> Option<T> {
    let raw = env_string(key)?;
    parse(&raw).or_else(|| {
        warn!(key, raw = %raw, expected, "Environment variable is set but invalid");
        None
    })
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

fn env_flag(key: &str) -> bool {
    let Some(raw) = env_string(key) else {
        return false;
    };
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
