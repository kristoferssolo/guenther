//! Media links from supported platforms: extraction, downloads, the Telegram
//! file id cache, and the record of shared posts.

pub mod cache;
pub mod download;
pub mod link;
pub mod media_posts;
pub mod purge;
pub mod stats;

#[cfg(test)]
pub(crate) mod test_support {
    use crate::{
        cache::{CachedMedia, MediaCache},
        link::LinkExtractor,
    };
    use chrono::{DateTime, TimeZone, Utc};
    use claims::{assert_ok, assert_some};
    use guenther_core::{config::PlatformConfig, db, utils::MediaKind};

    pub fn links() -> LinkExtractor {
        assert_ok!(LinkExtractor::new(&PlatformConfig::default()))
    }

    pub async fn cache() -> MediaCache {
        MediaCache::new(assert_ok!(db::connect("sqlite::memory:").await))
    }

    pub fn media(file_id: &str, kind: MediaKind) -> CachedMedia {
        CachedMedia {
            kind,
            file_id: file_id.to_owned(),
        }
    }

    pub fn utc(year: i32, month: u32, day: u32) -> DateTime<Utc> {
        assert_some!(Utc.with_ymd_and_hms(year, month, day, 12, 0, 0).single())
    }
}
