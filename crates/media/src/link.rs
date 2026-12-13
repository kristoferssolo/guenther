use crate::download::platform::twitter_status_id;
use guenther_core::config::{Platform, PlatformConfig};
use regex::{Error as RegexError, Regex};
use std::{collections::HashSet, sync::Arc};
use url::Url;

/// `(platform, literal pre-filter needle, URL regex)`.
const URL_PATTERNS: [(Platform, &str, &str); 5] = [
    (
        Platform::Instagram,
        "instagr",
        r"(?P<url>https?://(?:www\.)?(?:instagram\.com|instagr\.am)/(?:reel|tv|(?:[A-Za-z0-9._]+/)?p)/[A-Za-z0-9_-]+/?(?:\?[^\s#]*)?(?:#[^\s]*)?)(?:[^\w/?#-]|$)",
    ),
    (
        Platform::Youtube,
        "youtube.com/shorts/",
        r"https?://(?:www\.)?youtube\.com\/shorts\/[A-Za-z0-9_-]+(?:\?[^\s]*)?",
    ),
    (
        Platform::Twitter,
        "/status/",
        r"https?://(?:www\.)?(?:twitter\.com|x\.com)/([A-Za-z0-9_]+(?:/[A-Za-z0-9_]+)?)/status/(\d{1,20})",
    ),
    (
        Platform::Tiktok,
        "tiktok.com/",
        r"https?://(?:(?:www\.)?tiktok\.com/@[A-Za-z0-9._-]+/video/\d+(?:\?[^\s]*)?|(?:vm|vt|tt|tik)\.tiktok\.com/[A-Za-z0-9_-]+[/?#]?)",
    ),
    (
        Platform::Reddit,
        "redd",
        r"https?://(?:(?:[a-z]+\.)?reddit\.com/(?:(?:r|user)/[A-Za-z0-9_-]+/comments/[A-Za-z0-9]+(?:/[^\s?#]*)?|r/[A-Za-z0-9_-]+/s/[A-Za-z0-9]+)(?:\?[^\s]*)?|v\.redd\.it/[A-Za-z0-9]+)",
    ),
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaLink {
    pub platform: Platform,
    pub original_url: String,
    pub cache_key: String,
    pub source_position: usize,
}

/// Finds supported media links for the enabled platforms.
#[derive(Debug, Clone)]
pub struct LinkExtractor {
    patterns: Arc<[LinkPattern]>,
}

impl LinkExtractor {
    /// Compile the URL patterns of the enabled platforms.
    ///
    /// # Errors
    ///
    /// Returns an error if a platform URL pattern fails to compile.
    pub fn new(platforms: &PlatformConfig) -> Result<Self, RegexError> {
        let patterns = URL_PATTERNS
            .into_iter()
            .filter(|(platform, _, _)| platforms.is_enabled(*platform))
            .map(|(platform, needle, pattern)| {
                Ok(LinkPattern {
                    platform,
                    needle,
                    regex: Regex::new(pattern)?,
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self {
            patterns: patterns.into(),
        })
    }

    pub fn platforms(&self) -> impl Iterator<Item = Platform> + '_ {
        self.patterns.iter().map(|pattern| pattern.platform)
    }

    /// Supported links in `text`, then `caption`, in textual order and
    /// deduplicated by cache key.
    pub fn extract(&self, text: Option<&str>, caption: Option<&str>) -> Vec<MediaLink> {
        let mut links = Vec::new();
        let mut source_offset = 0;

        for source in [text, caption].into_iter().flatten() {
            if source.contains("://") {
                links.extend(
                    self.patterns
                        .iter()
                        .filter(|pattern| source.contains(pattern.needle))
                        .flat_map(|pattern| pattern.find_all(source, source_offset)),
                );
            }
            source_offset = source_offset.saturating_add(source.len()).saturating_add(1);
        }

        if links.len() > 1 {
            links.sort_unstable_by_key(|link| link.source_position);
            let mut seen_cache_keys = HashSet::with_capacity(links.len());
            links.retain(|link| seen_cache_keys.insert(link.cache_key.clone()));
        }
        links
    }
}

#[derive(Debug)]
struct LinkPattern {
    platform: Platform,
    needle: &'static str,
    regex: Regex,
}

impl LinkPattern {
    /// Links matched in `text`, positioned `source_offset` bytes into the
    /// message.
    fn find_all<'a>(
        &'a self,
        text: &'a str,
        source_offset: usize,
    ) -> impl Iterator<Item = MediaLink> + 'a {
        self.regex.captures_iter(text).filter_map(move |captures| {
            let matched = captures.name("url").or_else(|| captures.get(0))?;
            let original_url = matched.as_str().to_owned();
            Some(MediaLink {
                platform: self.platform,
                cache_key: normalize_cache_key(self.platform, &original_url),
                original_url,
                source_position: source_offset.saturating_add(matched.start()),
            })
        })
    }
}

fn normalize_cache_key(platform: Platform, original_url: &str) -> String {
    let Ok(url) = Url::parse(original_url) else {
        return format!(
            "{platform}:url:{}",
            original_url
                .split(['?', '#'])
                .next()
                .unwrap_or(original_url)
                .trim_end_matches('/')
        );
    };

    let stable_key = match platform {
        Platform::Instagram => instagram_media_key(&url),
        Platform::Reddit => reddit_post_key(&url),
        Platform::Tiktok => tiktok_video_key(&url),
        Platform::Twitter => twitter_status_id(&url).map(|id| format!("twitter:status:{id}")),
        Platform::Youtube => youtube_video_key(&url),
    };
    stable_key.unwrap_or_else(|| format!("{platform}:url:{}", canonical_url(&url)))
}

/// Reels, TV posts, and `/p/` posts share one shortcode namespace, so all of
/// them map to the same key.
fn instagram_media_key(url: &Url) -> Option<String> {
    let mut segments = path_segments(url);
    let ((Some("reel" | "tv" | "p"), Some(identifier), _) | (Some(_), Some("p"), Some(identifier))) =
        (segments.next(), segments.next(), segments.next())
    else {
        return None;
    };
    Some(format!("instagram:post:{identifier}"))
}

/// Whether `original_url` is an Instagram reel or TV post, which should
/// arrive as video.
pub fn is_instagram_video_url(original_url: &str) -> bool {
    Url::parse(original_url)
        .is_ok_and(|url| matches!(path_segments(&url).next(), Some("reel" | "tv")))
}

/// Share links resolve to a post only through a redirect, so they get their
/// own key namespace.
fn reddit_post_key(url: &Url) -> Option<String> {
    if url.host_str() == Some("v.redd.it") {
        return path_segments(url)
            .next()
            .map(|identifier| format!("reddit:video:{identifier}"));
    }
    match path_segments(url).collect::<Vec<_>>().as_slice() {
        ["r" | "user", _, "comments", identifier, ..] => Some(format!("reddit:post:{identifier}")),
        ["r", _, "s", identifier, ..] => Some(format!("reddit:share:{identifier}")),
        _ => None,
    }
}

fn tiktok_video_key(url: &Url) -> Option<String> {
    let mut segments = path_segments(url);
    if let (Some(user), Some("video"), Some(identifier)) =
        (segments.next(), segments.next(), segments.next())
        && user.starts_with('@')
    {
        return Some(format!("tiktok:video:{identifier}"));
    }

    let host = url.host_str()?.to_ascii_lowercase();
    matches!(
        host.as_str(),
        "vm.tiktok.com" | "vt.tiktok.com" | "tt.tiktok.com" | "tik.tiktok.com"
    )
    .then(|| {
        path_segments(url)
            .next()
            .map(|identifier| format!("tiktok:short:{identifier}"))
    })
    .flatten()
}

fn youtube_video_key(url: &Url) -> Option<String> {
    let mut segments = path_segments(url);
    (segments.next() == Some("shorts"))
        .then(|| segments.next())
        .flatten()
        .map(|identifier| format!("youtube:shorts:{identifier}"))
}

pub(crate) fn path_segments(url: &Url) -> impl Iterator<Item = &str> {
    url.path_segments().into_iter().flatten()
}

fn canonical_url(url: &Url) -> String {
    let mut url = url.clone();
    url.set_query(None);
    url.set_fragment(None);
    let path = url.path().trim_end_matches('/').to_owned();
    url.set_path(if path.is_empty() { "/" } else { &path });
    url.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::links as extractor;
    use rstest::rstest;

    fn original_urls(text: &str) -> Vec<String> {
        extractor()
            .extract(Some(text), None)
            .into_iter()
            .map(|link| link.original_url)
            .collect()
    }

    #[test]
    fn extracts_supported_urls() {
        for url in [
            "https://www.tiktok.com/@apple/video/7673917526358641950?is_from_webapp=1&sender_device=pc",
            "https://www.reddit.com/r/formuladank/s/TyBtJCUyRz",
            "https://www.reddit.com/r/formuladank/comments/1y23htn/hear_me_out/",
            "https://www.reddit.com/r/formuladank/comments/1y23htn/hear_me_out/?share_id=x&utm_source=share",
            "https://old.reddit.com/r/formula1/comments/abc123",
            "https://www.reddit.com/user/someone/comments/abc123/title/",
            "https://v.redd.it/abc123",
            "https://instagram.com/p/ABC123",
            "https://instagr.am/p/ABC123",
            "https://www.instagram.com/f1/p/DcyZobPjRyI/",
            "https://www.instagram.com/p/Dfevru5oYgb/?xtok=dHpmODA1ampua2lp",
            "https://www.instagram.com/reel/ABC123/?utm_source=share#carousel",
            "https://instagr.am/tv/ABC123?utm_source=share#tv",
        ] {
            assert_eq!(original_urls(url), [url], "failed for {url}");
        }
    }

    #[test]
    fn rejects_unsupported_urls() {
        for url in [
            "https://www.reddit.com/r/formuladank/",
            "https://www.reddit.com/user/someone",
            "https://www.reddit.com/r/formula1/wiki/index",
            "https://notreddit.com/r/formula1/comments/abc123",
            "https://reddit.com/comments/abc123",
            "https://www.instagram.com/photographer",
            "https://www.instagram.com/stories/photographer/123",
            "https://www.instagram.com/accounts/login",
            "https://www.instagram.com/reel/",
            "https://www.instagram.com/tv/ABC123/extra",
        ] {
            assert_eq!(
                original_urls(url),
                Vec::<String>::new(),
                "unexpected match for {url}"
            );
        }
    }

    #[test]
    fn preserves_textual_order_across_platforms() {
        let text = concat!(
            "https://x.com/driver/status/123 before ",
            "https://instagram.com/reel/abc123 after"
        );
        let links = extractor().extract(Some(text), None);
        assert_eq!(
            links.iter().map(|link| link.platform).collect::<Vec<_>>(),
            vec![Platform::Twitter, Platform::Instagram]
        );
    }

    #[test]
    fn deduplicates_tracking_variants_by_cache_key() {
        let text = concat!(
            "https://www.youtube.com/shorts/video-123?si=first ",
            "https://youtube.com/shorts/video-123?feature=share#comments"
        );
        let links = extractor().extract(Some(text), None);
        assert_eq!(links.len(), 1);
        assert_eq!(
            links.first().map(|link| link.original_url.as_str()),
            Some("https://www.youtube.com/shorts/video-123?si=first")
        );
    }

    #[test]
    fn extracts_links_from_captions_and_counts_byte_offsets() {
        let links =
            extractor().extract(None, Some("A caption with https://x.com/driver/status/123"));
        assert_eq!(links.len(), 1);
        assert_eq!(
            links.first().map(|link| link.platform),
            Some(Platform::Twitter)
        );

        let links = extractor().extract(Some("🏁 No link"), Some("🔗 https://instagr.am/p/ABC/"));
        assert_eq!(
            links.first().map(|link| link.source_position),
            Some("🏁 No link 🔗 ".len())
        );
    }

    #[test]
    fn cache_key_normalizes_equivalent_url_variants() {
        for (platform, url, expected) in [
            (
                Platform::Twitter,
                "https://twitter.com/driver/status/123?utm_source=telegram#replies",
                "twitter:status:123",
            ),
            (
                Platform::Twitter,
                "https://x.com/another-name/status/123",
                "twitter:status:123",
            ),
            (
                Platform::Youtube,
                "https://www.youtube.com/shorts/video-123?si=tracking#comments",
                "youtube:shorts:video-123",
            ),
            (
                Platform::Reddit,
                "https://www.reddit.com/r/formuladank/comments/1y23htn/hear_me_out/?share_id=x",
                "reddit:post:1y23htn",
            ),
            (
                Platform::Reddit,
                "https://old.reddit.com/r/formuladank/comments/1y23htn/",
                "reddit:post:1y23htn",
            ),
            (
                Platform::Reddit,
                "https://www.reddit.com/r/formuladank/s/TyBtJCUyRz",
                "reddit:share:TyBtJCUyRz",
            ),
            (
                Platform::Reddit,
                "https://v.redd.it/abc123",
                "reddit:video:abc123",
            ),
            (
                Platform::Instagram,
                "https://www.instagram.com/reel/reel-123?utm_source=share#comments",
                "instagram:post:reel-123",
            ),
            (
                Platform::Instagram,
                "https://www.instagram.com/p/post-123/?xtok=tracking",
                "instagram:post:post-123",
            ),
            (
                Platform::Instagram,
                "https://www.instagram.com/f1/p/post-123",
                "instagram:post:post-123",
            ),
            (
                Platform::Instagram,
                "https://www.instagram.com/reel/post-123",
                "instagram:post:post-123",
            ),
        ] {
            assert_eq!(normalize_cache_key(platform, url), expected);
        }
    }

    #[test]
    fn ignores_messages_without_supported_urls() {
        assert_eq!(
            extractor().extract(
                Some("No media here"),
                Some("https://example.com/not-supported"),
            ),
            Vec::<MediaLink>::new()
        );
    }

    #[rstest]
    #[case::reel("https://www.instagram.com/reel/ABC123/?utm_source=share", true)]
    #[case::tv("https://instagr.am/tv/ABC123", true)]
    #[case::post("https://www.instagram.com/p/ABC123/", false)]
    #[case::not_a_url("reel/ABC123", false)]
    fn detects_instagram_video_urls(#[case] url: &str, #[case] expected: bool) {
        assert_eq!(is_instagram_video_url(url), expected);
    }
}
