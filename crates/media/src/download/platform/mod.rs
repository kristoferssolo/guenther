mod cobalt;
mod reddit;
mod twitter;

use crate::download::{
    DownloadError, DownloadResult, Result,
    platform::{cobalt::CobaltClient, reddit::RedditClient, twitter::TwitterClient},
};
use guenther_core::config::{CobaltConfig, Platform};
use reqwest::{RequestBuilder, Response};

pub use crate::download::platform::twitter::status_id as twitter_status_id;

pub(super) const USER_AGENT: &str = concat!("guenther/", env!("CARGO_PKG_VERSION"));

pub(super) async fn send_ok(request: RequestBuilder, context: &'static str) -> Result<Response> {
    request
        .send()
        .await
        .and_then(Response::error_for_status)
        .map_err(|source| DownloadError::http(context, source))
}

/// Downloads media for every supported platform using reusable HTTP clients.
#[derive(Debug, Clone)]
pub struct Downloader {
    cobalt: CobaltClient,
    reddit: RedditClient,
    twitter: TwitterClient,
}

impl Downloader {
    /// Build the platform clients from the application configuration.
    ///
    /// # Errors
    ///
    /// Returns an error if an HTTP client cannot be built.
    pub fn new(cobalt: CobaltConfig) -> Result<Self> {
        Ok(Self {
            cobalt: CobaltClient::new(cobalt)?,
            reddit: RedditClient::new()?,
            twitter: TwitterClient::new()?,
        })
    }

    /// Download media from a supported platform URL.
    ///
    /// # Errors
    ///
    /// Returns errors from the selected platform downloader.
    pub async fn download(&self, platform: Platform, url: &str) -> Result<DownloadResult> {
        match platform {
            Platform::Reddit => self.reddit.download(&self.cobalt, url).await,
            Platform::Twitter => self.twitter.download(&self.cobalt, url).await,
            Platform::Instagram | Platform::Tiktok | Platform::Youtube => {
                self.cobalt.download(url).await
            }
        }
    }

    /// Ask the configured Cobalt instance for its version.
    ///
    /// # Errors
    ///
    /// Returns an error if Cobalt is unreachable, times out, or replies with
    /// something other than instance info.
    pub async fn cobalt_version(&self) -> Result<String> {
        self.cobalt.instance_version().await
    }
}
