use crate::config::get_string_from_env;
use tracing::warn;

const DEFAULT_MEDIA_CHANCE: f64 = 0.1;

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
    pub(super) fn from_env() -> Option<Self> {
        let set_name = get_string_from_env("STICKER_SET")?;
        Some(Self {
            set_name,
            media_chance: media_chance_from_env(),
        })
    }
}

fn media_chance_from_env() -> f64 {
    let Some(raw) = get_string_from_env("STICKER_CHANCE") else {
        return DEFAULT_MEDIA_CHANCE;
    };
    raw.parse()
        .ok()
        .filter(|chance| (0.0..=1.0).contains(chance))
        .unwrap_or_else(|| {
            warn!(
                raw = %raw,
                default = DEFAULT_MEDIA_CHANCE,
                "STICKER_CHANCE is set but invalid; expected a number from 0 to 1"
            );
            DEFAULT_MEDIA_CHANCE
        })
}
