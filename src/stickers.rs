//! Stickers from the configured set, picked by the emoji they are tagged
//! with or at random.

use guenther_core::{config::StickerConfig, utils::normalize_emoji};
use rand::{RngExt, rng, seq::IndexedRandom};
use std::sync::Arc;
use teloxide::{
    Bot, RequestError,
    prelude::*,
    types::{FileId, StickerSet},
};

#[derive(Debug, PartialEq, Eq)]
struct SetSticker {
    /// Normalized with [`normalize_emoji`]; `None` for untagged stickers.
    emoji: Option<String>,
    file_id: FileId,
}

/// The stickers of one set.
#[derive(Debug, Clone)]
pub struct Stickers {
    items: Arc<[SetSticker]>,
    emoji: Arc<[String]>,
    media_chance: f64,
}

impl Stickers {
    /// Fetch the set named in `config` from Telegram.
    ///
    /// # Errors
    ///
    /// Returns an error if Telegram does not return the set.
    pub async fn load(bot: &Bot, config: &StickerConfig) -> Result<Self, RequestError> {
        let set = bot.get_sticker_set(&config.set_name).await?;
        Ok(Self::new(set, config.media_chance))
    }

    /// The stickers of `set`, sent after media with `media_chance`.
    pub fn new(set: StickerSet, media_chance: f64) -> Self {
        let items: Arc<[SetSticker]> = set
            .stickers
            .into_iter()
            .map(|sticker| SetSticker {
                emoji: sticker.emoji.as_deref().map(normalize_emoji),
                file_id: sticker.file.id,
            })
            .collect();
        let mut emoji = Vec::new();
        for tag in items.iter().filter_map(|sticker| sticker.emoji.as_ref()) {
            if !emoji.contains(tag) {
                emoji.push(tag.clone());
            }
        }
        Self {
            items,
            emoji: emoji.into(),
            media_chance: media_chance.clamp(0.0, 1.0),
        }
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// The distinct emoji the stickers are tagged with, in set order.
    pub fn emoji(&self) -> &[String] {
        &self.emoji
    }

    /// A random sticker tagged with `emoji`, or `None` when no sticker is.
    pub fn for_emoji(&self, emoji: &str) -> Option<FileId> {
        let emoji = normalize_emoji(emoji);
        let matching = self
            .items
            .iter()
            .filter(|sticker| sticker.emoji.as_ref() == Some(&emoji))
            .collect::<Vec<_>>();
        matching
            .choose(&mut rng())
            .map(|sticker| sticker.file_id.clone())
    }

    /// A random sticker to follow delivered media, or `None` when the
    /// configured chance says no sticker this time.
    pub fn after_media(&self) -> Option<FileId> {
        if !rng().random_bool(self.media_chance) {
            return None;
        }
        self.items
            .choose(&mut rng())
            .map(|sticker| sticker.file_id.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use claims::{assert_none, assert_ok, assert_some, assert_some_eq};
    use serde_json::{Value, json};

    fn sticker(file_id: &str, emoji: Option<&str>) -> Value {
        json!({
            "file_id": file_id,
            "file_unique_id": format!("unique-{file_id}"),
            "type": "regular",
            "width": 512,
            "height": 512,
            "is_animated": false,
            "is_video": false,
            "emoji": emoji,
        })
    }

    fn stickers(media_chance: f64) -> Stickers {
        let set: StickerSet = assert_ok!(serde_json::from_value(json!({
            "name": "Guenther_Steiner",
            "title": "Guenther Steiner",
            "sticker_type": "regular",
            "stickers": [
                sticker("angry-1", Some("😡")),
                sticker("heart", Some("❤️")),
                sticker("angry-2", Some("😡")),
                sticker("untagged", None),
            ],
        })));
        Stickers::new(set, media_chance)
    }

    #[test]
    fn emoji_lists_each_tag_once_in_set_order() {
        assert_eq!(stickers(0.0).emoji(), ["😡", "❤"]);
    }

    #[test]
    fn for_emoji_ignores_the_variation_selector() {
        let stickers = stickers(0.0);

        assert_some_eq!(stickers.for_emoji("❤"), FileId("heart".to_owned()));
        assert_some_eq!(stickers.for_emoji(" ❤️ "), FileId("heart".to_owned()));
    }

    #[test]
    fn for_emoji_picks_among_matching_stickers_only() {
        let stickers = stickers(0.0);

        for _ in 0..20 {
            let picked = assert_some!(stickers.for_emoji("😡"));
            assert!(picked.0.starts_with("angry-"), "picked {picked}");
        }
        assert_none!(stickers.for_emoji("🍌"));
    }

    #[test]
    fn after_media_follows_the_chance() {
        assert_none!(stickers(0.0).after_media());
        assert_some!(stickers(1.0).after_media());
    }
}
