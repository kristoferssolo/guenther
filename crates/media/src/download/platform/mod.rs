mod cobalt;
mod instagram;
mod reddit;
mod twitter;

use crate::download::{
    DownloadError, DownloadResult, Result,
    platform::{
        cobalt::CobaltClient, instagram::InstagramClient, reddit::RedditClient,
        twitter::TwitterClient,
    },
};
use futures::StreamExt;
use guenther_core::config::{CobaltConfig, Platform};
use reqwest::{RequestBuilder, Response};
use std::path::Path;
use tokio::{
    fs::File,
    io::{AsyncWriteExt, BufWriter},
};

pub use crate::download::platform::twitter::status_id as twitter_status_id;

const USER_AGENT: &str = concat!("guenther/", env!("CARGO_PKG_VERSION"));
const FILE_WRITE_BUFFER_BYTES: usize = 64 * 1024;

async fn send_ok(request: RequestBuilder, context: &'static str) -> Result<Response> {
    request
        .send()
        .await
        .and_then(Response::error_for_status)
        .map_err(|source| DownloadError::http(context, source))
}

/// Stream the response to `path`, returning its size in bytes.
async fn save_response(
    request: RequestBuilder,
    path: &Path,
    context: &'static str,
) -> Result<usize> {
    let mut stream = send_ok(request, context).await?.bytes_stream();
    let file = File::create(path).await?;
    let mut writer = BufWriter::with_capacity(FILE_WRITE_BUFFER_BYTES, file);

    let mut bytes = 0_usize;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|source| DownloadError::http(context, source))?;
        bytes = bytes.saturating_add(chunk.len());
        writer.write_all(&chunk).await?;
    }
    writer.flush().await?;
    Ok(bytes)
}

/// Downloads media for every supported platform using reusable HTTP clients.
#[derive(Debug, Clone)]
pub struct Downloader {
    cobalt: CobaltClient,
    instagram: InstagramClient,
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
            instagram: InstagramClient::new()?,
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
            Platform::Instagram => self.instagram.download(&self.cobalt, url).await,
            Platform::Reddit => self.reddit.download(&self.cobalt, url).await,
            Platform::Twitter => self.twitter.download(&self.cobalt, url).await,
            Platform::Tiktok | Platform::Youtube => self.cobalt.download(url).await,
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
