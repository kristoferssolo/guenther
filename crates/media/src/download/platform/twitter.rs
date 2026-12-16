use crate::download::{
    DownloadError, DownloadResult, Result,
    platform::{USER_AGENT, cobalt::CobaltClient, send_ok},
};
use futures::{StreamExt, TryStreamExt, stream};
use guenther_core::telemetry::ErrorChain;
use reqwest::Client;
use serde_json::Value;
use std::{collections::HashSet, time::Duration};
use tempfile::tempdir;
use tokio::fs;
use tracing::{debug, warn};
use url::Url;

const IMAGE_CONCURRENCY: usize = 4;

/// Extract the numeric post ID that follows `status` in a Twitter/X URL path,
/// such as `/<user>/status/<id>` or `/i/status/<id>`.
pub fn status_id(url: &Url) -> Option<&str> {
    let mut segments = url.path_segments()?;
    while let Some(segment) = segments.next() {
        if segment == "status"
            && let Some(id) = segments.next()
            && !id.is_empty()
            && id.bytes().all(|byte| byte.is_ascii_digit())
        {
            return Some(id);
        }
    }
    None
}

#[derive(Debug, Clone)]
pub(super) struct TwitterClient {
    http: Client,
}

impl TwitterClient {
    pub(super) fn new() -> Result<Self> {
        Ok(Self {
            http: Client::builder()
                .user_agent(USER_AGENT)
                .connect_timeout(Duration::from_secs(10))
                .timeout(Duration::from_secs(60))
                .build()
                .map_err(DownloadError::BuildHttpClient)?,
        })
    }

    pub(super) async fn download(
        &self,
        cobalt: &CobaltClient,
        url: &str,
    ) -> Result<DownloadResult> {
        let (cobalt_result, tweet) =
            tokio::join!(cobalt.download(url), fetch_tweet(&self.http, url));

        let cobalt_error = match cobalt_result {
            Ok(mut result) => {
                result.source_text = match tweet {
                    Ok(payload) => parse_post_text(&payload),
                    Err(err) => {
                        warn!(
                            error = %ErrorChain(&err),
                            "Could not fetch post text from Twitter syndication"
                        );
                        None
                    }
                };
                return Ok(result);
            }
            Err(err) => err,
        };

        let fallback = match tweet {
            Ok(payload) => download_tweet_images(&self.http, &payload).await,
            Err(err) => Err(err),
        };

        match fallback {
            Ok(result) => {
                warn!(
                    cobalt_error = %ErrorChain(&cobalt_error),
                    "Cobalt could not fetch Twitter media; used image fallback"
                );
                Ok(result)
            }
            Err(fallback_error) => {
                warn!(
                    fallback_error = %ErrorChain(&fallback_error),
                    "Twitter image fallback was not applicable"
                );
                Err(cobalt_error)
            }
        }
    }
}

async fn download_tweet_images(client: &Client, payload: &Value) -> Result<DownloadResult> {
    let image_urls = extract_photo_urls(payload);
    if image_urls.is_empty() {
        return Err(DownloadError::MissingTwitterImages);
    }

    let tempdir = tempdir()?;
    let tempdir_path = tempdir.path();
    let files = stream::iter(image_urls.into_iter().enumerate())
        .map(|(index, image_url)| async move {
            let bytes = send_ok(
                client.get(&image_url),
                "Failed to download the Twitter image",
            )
            .await?
            .bytes()
            .await
            .map_err(|source| {
                DownloadError::http("Failed to download the Twitter image", source)
            })?;

            let path =
                tempdir_path.join(format!("twitter-{index}.{}", image_extension(&image_url)));
            fs::write(&path, &bytes).await?;
            Ok::<_, DownloadError>(path)
        })
        .buffered(IMAGE_CONCURRENCY)
        .try_collect()
        .await?;

    Ok(DownloadResult {
        tempdir,
        files,
        source_text: parse_post_text(payload),
    })
}

async fn fetch_tweet(client: &Client, url: &str) -> Result<Value> {
    let parsed = Url::parse(url).map_err(|_| DownloadError::InvalidTwitterUrl)?;
    let tweet_id = status_id(&parsed).ok_or(DownloadError::InvalidTwitterUrl)?;
    let token = syndication_token(tweet_id);
    let endpoint = format!(
        "https://cdn.syndication.twimg.com/tweet-result?id={tweet_id}&token={token}&lang=en"
    );

    let response = send_ok(
        client.get(endpoint),
        "Failed to fetch Twitter syndication data",
    )
    .await?;
    debug!(status = %response.status(), "Received Twitter syndication response");
    response
        .json::<Value>()
        .await
        .map_err(|source| DownloadError::http("Failed to parse Twitter syndication data", source))
}

/// Build the `token` query parameter for the syndication `tweet-result` endpoint.
///
/// The endpoint requires a non-empty token and answers `{}` to an empty or
/// missing one. It does not check the value (as of 2026-10-16), so any
/// non-empty string works.
fn syndication_token(tweet_id: &str) -> String {
    let id = tweet_id.parse::<f64>().unwrap_or_default();
    ((id / 1e15) * std::f64::consts::PI)
        .to_string()
        .chars()
        .filter(|ch| *ch != '.' && *ch != '0')
        .collect()
}

fn extract_photo_urls(payload: &Value) -> Vec<String> {
    let photos = payload
        .get("photos")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|photo| photo.get("url").and_then(Value::as_str));

    let media_details = payload
        .get("mediaDetails")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|media| media.get("type").and_then(Value::as_str) == Some("photo"))
        .filter_map(|media| {
            media
                .get("media_url_https")
                .or_else(|| media.get("media_url"))
                .and_then(Value::as_str)
        });

    let mut seen = HashSet::new();
    photos
        .chain(media_details)
        .filter(|&url| seen.insert(url))
        .map(str::to_owned)
        .collect()
}

fn parse_post_text(json: &Value) -> Option<String> {
    ["full_text", "text", "description", "title"]
        .into_iter()
        .find_map(|key| json.get(key).and_then(Value::as_str))
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

fn image_extension(url: &str) -> &'static str {
    const SUPPORTED: [&str; 5] = ["jpg", "jpeg", "png", "webp", "gif"];

    Url::parse(url)
        .ok()
        .and_then(|parsed| {
            let (_, ext) = parsed.path_segments()?.next_back()?.rsplit_once('.')?;
            SUPPORTED
                .into_iter()
                .find(|supported| ext.eq_ignore_ascii_case(supported))
        })
        .unwrap_or("jpg")
}

#[cfg(test)]
mod tests {
    use super::*;
    use claims::{assert_ok, assert_some_eq};
    use rstest::rstest;
    use serde_json::json;

    #[test]
    fn extracts_tweet_id_after_status_segment() {
        let parsed = assert_ok!(Url::parse("https://x.com/12345/status/678"));
        assert_some_eq!(status_id(&parsed), "678");
    }

    #[test]
    fn extracts_photo_urls_in_tweet_order_without_duplicates() {
        let payload = json!({
            "photos": [
                { "url": "https://pbs.twimg.com/media/b.jpg" },
                { "url": "https://pbs.twimg.com/media/a.jpg" }
            ],
            "mediaDetails": [
                { "type": "photo", "media_url_https": "https://pbs.twimg.com/media/b.jpg" }
            ]
        });
        assert_eq!(
            extract_photo_urls(&payload),
            vec![
                "https://pbs.twimg.com/media/b.jpg".to_owned(),
                "https://pbs.twimg.com/media/a.jpg".to_owned()
            ]
        );

        let details_only = json!({
            "mediaDetails": [
                { "type": "photo", "media_url_https": "https://pbs.twimg.com/media/one.jpg" },
                { "type": "video", "media_url_https": "https://pbs.twimg.com/media/two.jpg" }
            ]
        });
        assert_eq!(
            extract_photo_urls(&details_only),
            vec!["https://pbs.twimg.com/media/one.jpg".to_owned()]
        );
    }

    #[rstest]
    #[case::full_text(json!({"full_text": "hello world", "description": "fallback"}), Some("hello world"))]
    #[case::text(json!({"text": "tweet body"}), Some("tweet body"))]
    #[case::description(json!({"description": "fallback"}), Some("fallback"))]
    #[case::whitespace_only(json!({"full_text": "   "}), None)]
    fn parses_post_text(#[case] payload: Value, #[case] expected: Option<&str>) {
        assert_eq!(parse_post_text(&payload).as_deref(), expected);
    }

    #[rstest]
    #[case::uppercase("https://pbs.twimg.com/media/one.PNG", "png")]
    #[case::no_extension("https://pbs.twimg.com/media/one", "jpg")]
    #[case::unsupported("https://pbs.twimg.com/media/one.svg", "jpg")]
    fn picks_image_extension(#[case] url: &str, #[case] expected: &str) {
        assert_eq!(image_extension(url), expected);
    }
}
