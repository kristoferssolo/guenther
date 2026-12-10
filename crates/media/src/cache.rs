use guenther_core::{config::Platform, utils::MediaKind};
use sqlx::SqlitePool;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum CacheError {
    #[error("Database error: {0}")]
    Database(#[from] sqlx::Error),

    #[error("Database contains invalid media kind `{0}`")]
    InvalidMediaKind(String),

    #[error("Media position `{0}` does not fit in the database")]
    PositionOutOfRange(usize),
}

pub type Result<T> = std::result::Result<T, CacheError>;

/// A media item Telegram can serve by `file_id` alone, without re-uploading.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedMedia {
    pub kind: MediaKind,
    pub file_id: String,
}

/// Persistent store of Telegram `file_id`s keyed by a normalized media key.
///
/// Rows are ordered by upload position; captions are never cached.
#[derive(Debug, Clone)]
pub struct MediaCache {
    pool: SqlitePool,
}

impl MediaCache {
    pub const fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    /// Return the cached media for `cache_key`, ordered by upload position.
    ///
    /// Unknown keys (and entries stored with no items) map to `None`.
    ///
    /// # Errors
    ///
    /// Returns an error when the database query fails or a stored row has an
    /// invalid `kind`.
    pub async fn get(&self, cache_key: &str) -> Result<Option<Vec<CachedMedia>>> {
        let rows = sqlx::query!(
            r#"
            SELECT
                kind,
                file_id
            FROM
                media_cache
            WHERE
                url = ?
            ORDER BY
                position
            "#,
            cache_key
        )
        .fetch_all(&self.pool)
        .await?;
        let items = rows
            .into_iter()
            .map(|row| {
                Ok(CachedMedia {
                    kind: media_kind_from_db(&row.kind)?,
                    file_id: row.file_id,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        Ok((!items.is_empty()).then_some(items))
    }

    /// Replace the cached media for `cache_key` with `items`, positionally ordered.
    ///
    /// Empty item lists are ignored: an album that produced nothing is not a
    /// cache hit.
    ///
    /// # Errors
    ///
    /// Returns an error when the transaction fails.
    pub async fn put(&self, cache_key: &str, items: &[CachedMedia]) -> Result<()> {
        if items.is_empty() {
            return Ok(());
        }
        let mut transaction = self.pool.begin().await?;
        sqlx::query!(
            r#"
            DELETE FROM
                media_cache
            WHERE
                url = ?
            "#,
            cache_key
        )
        .execute(&mut *transaction)
        .await?;
        for (index, item) in items.iter().enumerate() {
            let position =
                i64::try_from(index).map_err(|_| CacheError::PositionOutOfRange(index))?;
            let kind = <&str>::from(item.kind);
            sqlx::query!(
                r#"
                INSERT INTO
                    media_cache (url, position, kind, file_id)
                VALUES
                    (?, ?, ?, ?)
                "#,
                cache_key,
                position,
                kind,
                item.file_id
            )
            .execute(&mut *transaction)
            .await?;
        }
        transaction.commit().await?;
        Ok(())
    }

    /// Remove the cached media for `cache_key`, if any.
    ///
    /// Returns the number of deleted rows, one per cached media item.
    ///
    /// # Errors
    ///
    /// Returns an error when the database query fails.
    pub async fn invalidate(&self, cache_key: &str) -> Result<u64> {
        let result = sqlx::query!(
            r#"
            DELETE FROM
                media_cache
            WHERE
                url = ?
            "#,
            cache_key
        )
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected())
    }

    /// Remove every cached entry for `platform`.
    ///
    /// Returns the number of deleted rows, one per cached media item.
    ///
    /// # Errors
    ///
    /// Returns an error when the database query fails.
    pub async fn invalidate_platform(&self, platform: Platform) -> Result<u64> {
        // Every cache key starts with `{platform}:`, and platform names
        // contain no `LIKE` wildcards.
        let pattern = format!("{platform}:%");
        let result = sqlx::query!(
            r#"
            DELETE FROM
                media_cache
            WHERE
                url LIKE ?
            "#,
            pattern
        )
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected())
    }

    /// Remove every cached entry.
    ///
    /// Returns the number of deleted rows, one per cached media item.
    ///
    /// # Errors
    ///
    /// Returns an error when the database query fails.
    pub async fn clear(&self) -> Result<u64> {
        let result = sqlx::query!(
            r#"
            DELETE FROM
                media_cache
            "#
        )
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected())
    }

    /// Count cached links and media items per platform, known platforms first.
    ///
    /// Cache keys start with `<platform>:`; keys without a known platform
    /// prefix are grouped under `platform: None`.
    ///
    /// # Errors
    ///
    /// Returns an error when the database query fails.
    pub async fn platform_counts(&self) -> Result<Vec<CacheCount>> {
        let rows = sqlx::query!(
            r#"
            SELECT
                substr(url, 1, instr(url, ':') - 1) AS "prefix!: String",
                COUNT(DISTINCT url) AS "links!: i64",
                COUNT(*) AS "items!: i64"
            FROM
                media_cache
            GROUP BY
                1
            ORDER BY
                1
            "#
        )
        .fetch_all(&self.pool)
        .await?;

        let mut counts = Vec::<CacheCount>::new();
        for row in rows {
            let platform = row.prefix.parse().ok();
            match counts.iter_mut().find(|count| count.platform == platform) {
                Some(count) => {
                    count.links = count.links.saturating_add(row.links);
                    count.items = count.items.saturating_add(row.items);
                }
                None => counts.push(CacheCount {
                    platform,
                    links: row.links,
                    items: row.items,
                }),
            }
        }
        counts.sort_by_key(|count| count.platform.is_none());
        Ok(counts)
    }
}

/// Number of cached links and media items for one platform.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CacheCount {
    /// `None` for keys without a known platform prefix.
    pub platform: Option<Platform>,
    pub links: i64,
    pub items: i64,
}

/// Only `video` and `image` pass the table's `CHECK` constraint; anything else
/// means the stored row is corrupt and should surface as an error.
fn media_kind_from_db(kind: &str) -> Result<MediaKind> {
    kind.parse()
        .map_err(|_| CacheError::InvalidMediaKind(kind.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use claims::{assert_none, assert_ok, assert_ok_eq, assert_some, assert_some_eq};
    use guenther_core::db;

    async fn cache() -> MediaCache {
        let pool = assert_ok!(db::connect("sqlite::memory:").await);
        MediaCache::new(pool)
    }

    fn media(file_id: &str, kind: MediaKind) -> CachedMedia {
        CachedMedia {
            kind,
            file_id: file_id.to_owned(),
        }
    }

    #[tokio::test]
    async fn unknown_url_is_not_cached() {
        let cache = cache().await;
        assert_none!(assert_ok!(cache.get("https://example.com/none").await));
    }

    #[tokio::test]
    async fn roundtrip_preserves_order_and_kinds() {
        let cache = cache().await;
        let items = vec![
            media("video-id", MediaKind::Video),
            media("image-id", MediaKind::Image),
        ];
        assert_ok!(cache.put("https://example.com/a", &items).await);
        assert_some_eq!(assert_ok!(cache.get("https://example.com/a").await), items);
    }

    #[tokio::test]
    async fn put_replaces_previous_items() {
        let cache = cache().await;
        let url = "https://example.com/b";
        assert_ok!(cache.put(url, &[media("old", MediaKind::Video)]).await);
        let items = vec![
            media("new-1", MediaKind::Image),
            media("new-2", MediaKind::Image),
        ];
        assert_ok!(cache.put(url, &items).await);
        assert_some_eq!(assert_ok!(cache.get(url).await), items);
    }

    #[tokio::test]
    async fn invalidate_removes_entry_and_counts_rows() {
        let cache = cache().await;
        let url = "https://example.com/c";
        let items = [media("a", MediaKind::Video), media("b", MediaKind::Image)];
        assert_ok!(cache.put(url, &items).await);
        assert_ok!(cache.put("https://example.com/other", &items).await);

        assert_ok_eq!(cache.invalidate(url).await, 2);
        assert_none!(assert_ok!(cache.get(url).await));
        assert_ok_eq!(cache.invalidate(url).await, 0);
        assert_some!(assert_ok!(cache.get("https://example.com/other").await));
    }

    #[tokio::test]
    async fn invalidate_platform_removes_only_that_platform() {
        let cache = cache().await;
        let item = [media("id", MediaKind::Video)];
        for key in [
            "instagram:post:abc",
            "instagram:url:https://instagram.com/x",
            "tiktok:video:1",
            "twitter:status:2",
            "notinstagram:post:abc",
        ] {
            assert_ok!(cache.put(key, &item).await);
        }

        assert_ok_eq!(cache.invalidate_platform(Platform::Instagram).await, 2);
        assert_none!(assert_ok!(cache.get("instagram:post:abc").await));
        assert_none!(assert_ok!(
            cache.get("instagram:url:https://instagram.com/x").await
        ));
        assert_some!(assert_ok!(cache.get("tiktok:video:1").await));
        assert_some!(assert_ok!(cache.get("twitter:status:2").await));
        assert_some!(assert_ok!(cache.get("notinstagram:post:abc").await));
    }

    #[tokio::test]
    async fn clear_removes_everything() {
        let cache = cache().await;
        let items = [media("a", MediaKind::Video), media("b", MediaKind::Image)];
        assert_ok!(cache.put("tiktok:video:1", &items).await);
        assert_ok!(cache.put("youtube:shorts:2", &items).await);

        assert_ok_eq!(cache.clear().await, 4);
        assert_none!(assert_ok!(cache.get("tiktok:video:1").await));
        assert_none!(assert_ok!(cache.get("youtube:shorts:2").await));
    }

    #[tokio::test]
    async fn counts_links_and_items_per_platform_prefix() {
        let cache = cache().await;
        let two = [media("a", MediaKind::Image), media("b", MediaKind::Video)];
        let one = [media("c", MediaKind::Video)];
        assert_ok!(cache.put("youtube:shorts:1", &one).await);
        assert_ok!(cache.put("instagram:post:1", &two).await);
        assert_ok!(cache.put("instagram:post:2", &one).await);
        assert_ok!(cache.put("https://example.com/legacy", &one).await);
        assert_ok!(cache.put("no-prefix", &one).await);

        let counts = assert_ok!(cache.platform_counts().await);

        assert_eq!(
            counts,
            [
                CacheCount {
                    platform: Some(Platform::Instagram),
                    links: 2,
                    items: 3,
                },
                CacheCount {
                    platform: Some(Platform::Youtube),
                    links: 1,
                    items: 1,
                },
                CacheCount {
                    platform: None,
                    links: 2,
                    items: 2,
                },
            ]
        );
    }

    #[tokio::test]
    async fn empty_item_lists_are_not_stored() {
        let cache = cache().await;
        let url = "https://example.com/d";
        assert_ok!(cache.put(url, &[]).await);
        assert_none!(assert_ok!(cache.get(url).await));
    }
}
