use guenther_core::config::PlatformConfig;
use guenther_media::link::LinkExtractor;
use regex::{Error as RegexError, Regex};
use std::{borrow::Cow, collections::HashSet};
use url::{Url, form_urlencoded::Serializer};

/// Query parameters that only track the share, so links differing in them
/// are the same link.
const TRACKING_PARAMS: [&str; 6] = ["si", "igsh", "igshid", "feature", "fbclid", "gclid"];

/// Platform labels by domain; subdomains share their domain's label. Other
/// hosts are their own label.
const PLATFORMS: [(&str, &str); 11] = [
    ("youtube.com", "YouTube"),
    ("youtu.be", "YouTube"),
    ("x.com", "X"),
    ("twitter.com", "X"),
    ("instagram.com", "Instagram"),
    ("instagr.am", "Instagram"),
    ("tiktok.com", "TikTok"),
    ("reddit.com", "Reddit"),
    ("redd.it", "Reddit"),
    ("spotify.com", "Spotify"),
    ("spotify.link", "Spotify"),
];

/// One http(s) link in a message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Link {
    /// The host's platform, such as `YouTube`, or the normalized host.
    pub platform: String,
    /// Equal for links to the same thing.
    pub key: String,
    /// The link as written.
    pub url: String,
}

/// Finds and normalizes every http(s) link in message text.
#[derive(Debug, Clone)]
pub struct LinkFinder {
    urls: Regex,
    /// Every platform, so supported links get their canonical cache key.
    media: LinkExtractor,
}

impl LinkFinder {
    /// # Errors
    ///
    /// Returns an error when a URL pattern fails to compile.
    pub fn new() -> Result<Self, RegexError> {
        Ok(Self {
            urls: Regex::new(r#"(?i)\bhttps?://[^\s<>"]+"#)?,
            media: LinkExtractor::new(&PlatformConfig::default())?,
        })
    }

    /// The links in `text`, in order, without repeats of a key.
    pub fn find(&self, text: &str) -> Vec<Link> {
        let mut links: Vec<_> = self
            .urls
            .find_iter(text)
            .filter_map(|found| self.normalize(trim_url(found.as_str())))
            .collect();
        if links.len() > 1 {
            let mut keys = HashSet::with_capacity(links.len());
            links.retain(|link| keys.insert(link.key.clone()));
        }
        links
    }

    /// Label and key `url`. The host is lowercased without `www.` or `m.`.
    /// Supported platforms take Guenther's cache key, `youtu.be` and `/watch`
    /// links their video id, and other links drop the scheme, fragment,
    /// trailing slashes, and tracking parameters.
    fn normalize(&self, url: &str) -> Option<Link> {
        let parsed = Url::parse(url).ok()?;
        let host = parsed.host_str()?;
        let host = host
            .strip_prefix("www.")
            .or_else(|| host.strip_prefix("m."))
            .unwrap_or(host);
        let platform = PLATFORMS
            .iter()
            .find(|(domain, _)| {
                host.strip_suffix(domain)
                    .is_some_and(|prefix| prefix.is_empty() || prefix.ends_with('.'))
            })
            .map_or(host, |(_, label)| *label);
        let path = parsed.path().trim_end_matches('/');

        let youtube_video = match (host, path) {
            ("youtu.be", id) => id
                .strip_prefix('/')
                .filter(|id| !id.is_empty())
                .map(Cow::Borrowed),
            ("youtube.com", "/watch") => parsed
                .query_pairs()
                .find(|(name, _)| name == "v")
                .map(|(_, id)| id),
            _ => None,
        };
        let key = youtube_video.map_or_else(
            || self.canonical_key(&parsed, host, path),
            |id| format!("youtube:video:{id}"),
        );
        Some(Link {
            platform: platform.to_owned(),
            key,
            url: url.to_owned(),
        })
    }

    fn canonical_key(&self, parsed: &Url, host: &str, path: &str) -> String {
        let mut canonical = format!("{host}{path}");
        let mut query = parsed
            .query_pairs()
            .filter(|(name, _)| !is_tracking_param(name))
            .peekable();
        if query.peek().is_some() {
            canonical.push('?');
            let start = canonical.len();
            Serializer::for_suffix(&mut canonical, start).extend_pairs(query);
        }
        self.media
            .extract(Some(&format!("https://{canonical}")), None)
            .into_iter()
            .find(|link| link.source_position == 0)
            .map_or(canonical, |link| link.cache_key)
    }
}

fn is_tracking_param(name: &str) -> bool {
    name.get(..4)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("utm_"))
        || TRACKING_PARAMS
            .iter()
            .any(|param| name.eq_ignore_ascii_case(param))
}

/// Drop punctuation that ends the sentence rather than the URL, keeping
/// closing brackets that close one opened inside it.
fn trim_url(mut url: &str) -> &str {
    while let Some(last) = url.chars().next_back() {
        let keep = match last {
            ')' => url.matches('(').count() >= url.matches(')').count(),
            ']' => url.matches('[').count() >= url.matches(']').count(),
            '.' | ',' | ';' | ':' | '!' | '?' | '\'' | '*' => false,
            _ => true,
        };
        if keep {
            break;
        }
        url = url.strip_suffix(last).unwrap_or_default();
    }
    url
}

#[cfg(test)]
mod tests {
    use super::*;
    use claims::{assert_ok, assert_some};
    use rstest::rstest;

    fn finder() -> LinkFinder {
        assert_ok!(LinkFinder::new())
    }

    fn normalize(url: &str) -> Link {
        assert_some!(finder().normalize(url))
    }

    #[rstest]
    #[case::youtu_be("https://youtu.be/abc123?si=share", "YouTube", "youtube:video:abc123")]
    #[case::watch(
        "https://m.youtube.com/watch?v=abc123&feature=share",
        "YouTube",
        "youtube:video:abc123"
    )]
    #[case::shorts(
        "https://youtube.com/shorts/abc123?si=x",
        "YouTube",
        "youtube:shorts:abc123"
    )]
    #[case::music(
        "https://music.youtube.com/playlist?list=PL1",
        "YouTube",
        "music.youtube.com/playlist?list=PL1"
    )]
    #[case::x("https://x.com/driver/status/42?s=20", "X", "twitter:status:42")]
    #[case::twitter("https://twitter.com/other/status/42", "X", "twitter:status:42")]
    #[case::instagram(
        "https://www.instagram.com/reel/ABC/?igsh=tracking",
        "Instagram",
        "instagram:post:ABC"
    )]
    #[case::tiktok_short("https://vm.tiktok.com/ZM123/", "TikTok", "tiktok:short:ZM123")]
    #[case::reddit_video("https://v.redd.it/abc", "Reddit", "reddit:video:abc")]
    #[case::spotify(
        "https://open.spotify.com/track/xyz?si=abc",
        "Spotify",
        "open.spotify.com/track/xyz"
    )]
    #[case::other_host(
        "HTTP://WWW.Formula1.com/en/latest/?utm_source=x&id=7#top",
        "formula1.com",
        "formula1.com/en/latest?id=7"
    )]
    #[case::mixed_query(
        "https://Example.org/path/?UtM_medium=url&x=two%20words&FbClId=a&x=%2B&v=",
        "example.org",
        "example.org/path?x=two+words&x=%2B&v="
    )]
    #[case::lookalike_host("https://notx.com/a", "notx.com", "notx.com/a")]
    #[case::root("https://example.com/", "example.com", "example.com")]
    fn labels_and_keys_links(#[case] url: &str, #[case] platform: &str, #[case] key: &str) {
        let link = normalize(url);
        assert_eq!((link.platform.as_str(), link.key.as_str()), (platform, key));
        assert_eq!(link.url, url);
    }

    #[test]
    fn finds_every_link_in_order_once_per_key() {
        let links = finder().find(
            "see https://youtu.be/a, (https://example.com/x_(y)) and \
             https://youtube.com/watch?v=a. HTTPS://Example.com/x_(y)! ftp://no",
        );
        let found: Vec<(&str, &str)> = links
            .iter()
            .map(|link| (link.url.as_str(), link.key.as_str()))
            .collect();
        assert_eq!(
            found,
            [
                ("https://youtu.be/a", "youtube:video:a"),
                ("https://example.com/x_(y)", "example.com/x_(y)"),
            ]
        );
    }

    #[test]
    fn text_without_links_has_none() {
        assert_eq!(finder().find("no links, just example.com"), Vec::new());
    }
}
