use crate::{
    download::{
        DownloadError, DownloadResult, Result,
        platform::{USER_AGENT, cobalt::CobaltClient, save_response, send_ok},
    },
    link::{instagram_shortcode, is_instagram_video_url},
};
use guenther_core::{telemetry::ErrorChain, utils::MediaKind};
use reqwest::{
    Client,
    header::{ACCEPT, ACCEPT_LANGUAGE},
};
use serde_json::Value;
use std::time::Duration;
use tempfile::tempdir;
use tracing::{debug, warn};
use url::Url;

const PAGE_TIMEOUT: Duration = Duration::from_secs(15);
const VIDEO_TIMEOUT: Duration = Duration::from_mins(5);
const PAGE_ERR: &str = "Failed to fetch the Instagram post page";
const VIDEO_ERR: &str = "Failed to download the Instagram video";

/// Downloads Instagram posts through Cobalt, falling back to the post page
/// for reels that Cobalt returns as a cover image.
///
/// Cobalt reads the embed page, which leaves out the video of reels marked
/// `copyright_blocked`, while the post page still has it (as of 2026-12-31).
#[derive(Debug, Clone)]
pub(super) struct InstagramClient {
    http: Client,
}

impl InstagramClient {
    pub(super) fn new() -> Result<Self> {
        Ok(Self {
            http: Client::builder()
                .user_agent(USER_AGENT)
                .connect_timeout(Duration::from_secs(10))
                .timeout(VIDEO_TIMEOUT)
                .build()
                .map_err(DownloadError::BuildHttpClient)?,
        })
    }

    pub(super) async fn download(
        &self,
        cobalt: &CobaltClient,
        url: &str,
    ) -> Result<DownloadResult> {
        let result = cobalt.download(url).await?;
        if !is_instagram_video_url(url) || has_video(&result).await {
            return Ok(result);
        }

        match self.download_video(url).await {
            Ok(video) => {
                debug!("Cobalt returned only a reel cover; used the post page video");
                Ok(video)
            }
            Err(err) => {
                warn!(
                    fallback_error = %ErrorChain(&err),
                    "Cobalt returned only a reel cover and the post page fallback failed"
                );
                Ok(result)
            }
        }
    }

    async fn download_video(&self, url: &str) -> Result<DownloadResult> {
        let url = Url::parse(url).map_err(|_| DownloadError::MissingInstagramVideo)?;
        let shortcode = instagram_shortcode(&url).ok_or(DownloadError::MissingInstagramVideo)?;
        let video_url = self.video_url(shortcode).await?;

        let tempdir = tempdir()?;
        let path = tempdir.path().join("instagram.mp4");
        let bytes = save_response(self.http.get(video_url), &path, VIDEO_ERR).await?;
        debug!(bytes, "Downloaded Instagram video");

        Ok(DownloadResult {
            tempdir,
            files: vec![path],
            source_text: None,
        })
    }

    /// The video URL on the page of the post `shortcode`.
    async fn video_url(&self, shortcode: &str) -> Result<Url> {
        // Instagram leaves the post data out unless the request looks like a
        // browser navigation
        let request = self
            .http
            .get(format!("https://www.instagram.com/p/{shortcode}/"))
            .timeout(PAGE_TIMEOUT)
            .header(ACCEPT, "text/html,application/xhtml+xml,*/*;q=0.8")
            .header(ACCEPT_LANGUAGE, "en-GB,en;q=0.9")
            .header("sec-fetch-dest", "document")
            .header("sec-fetch-mode", "navigate")
            .header("sec-fetch-site", "none");
        let html = send_ok(request, PAGE_ERR)
            .await?
            .text()
            .await
            .map_err(|source| DownloadError::http(PAGE_ERR, source))?;
        post_video_url(&html, shortcode).ok_or(DownloadError::MissingInstagramVideo)
    }
}

async fn has_video(result: &DownloadResult) -> bool {
    result
        .supported_media()
        .await
        .is_ok_and(|media| media.iter().any(|(_, kind)| *kind == MediaKind::Video))
}

/// The video of the post `shortcode`, read from the JSON scripts in its page.
///
/// Pages can hold several posts, so the shortcode picks the right one.
fn post_video_url(html: &str, shortcode: &str) -> Option<Url> {
    html.split(r#"<script type="application/json""#)
        .skip(1)
        .filter_map(|script| {
            let (_, rest) = script.split_once('>')?;
            let (json, _) = rest.split_once("</script>")?;
            json.contains("video_versions").then_some(json)
        })
        .filter_map(|json| serde_json::from_str::<Value>(json).ok())
        .find_map(|data| find_video_url(&data, shortcode))
}

/// Search `data` for the post, since its place in the JSON is not stable.
fn find_video_url(data: &Value, shortcode: &str) -> Option<Url> {
    if data.get("code").and_then(Value::as_str) == Some(shortcode)
        && let Some(url) = data
            .pointer("/video_versions/0/url")
            .and_then(Value::as_str)
            .and_then(|url| Url::parse(url).ok())
            .filter(is_instagram_cdn)
    {
        return Some(url);
    }
    match data {
        Value::Array(items) => items
            .iter()
            .find_map(|item| find_video_url(item, shortcode)),
        Value::Object(fields) => fields
            .values()
            .find_map(|field| find_video_url(field, shortcode)),
        _ => None,
    }
}

fn is_instagram_cdn(url: &Url) -> bool {
    url.scheme() == "https"
        && url
            .host_str()
            .is_some_and(|host| host.ends_with(".fbcdn.net") || host.ends_with(".cdninstagram.com"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    #[rstest]
    #[case::video("reel", "https://a.fbcdn.net/v.mp4?a=1&b=2", true)]
    #[case::other_post("other", "https://a.fbcdn.net/v.mp4", false)]
    #[case::other_host("reel", "https://example.com/v.mp4", false)]
    #[case::plain_http("reel", "http://a.fbcdn.net/v.mp4", false)]
    fn reads_post_video_from_page(#[case] code: &str, #[case] url: &str, #[case] found: bool) {
        let html = format!(
            concat!(
                r#"<script type="application/json" data-sjs>{{"require":[]}}</script>"#,
                r#"<script type="application/json" data-sjs>{{"require":[{{"media":"#,
                r#"{{"code":"{}","video_versions":[{{"type":101,"url":"{}"}}]}}}}]}}</script>"#,
            ),
            code,
            url.replace('&', r"\u0026"),
        );
        let expected = found.then(|| url.to_owned());
        assert_eq!(post_video_url(&html, "reel").map(String::from), expected);
    }
}
