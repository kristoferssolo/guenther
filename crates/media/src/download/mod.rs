pub mod platform;

use guenther_core::utils::{MediaKind, detect_media_kind};
use std::path::PathBuf;
use tempfile::TempDir;
use thiserror::Error;

pub type Result<T> = std::result::Result<T, DownloadError>;

#[derive(Debug, Error)]
pub enum DownloadError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("Failed to build the HTTP client: {0}")]
    BuildHttpClient(#[source] reqwest::Error),

    #[error("{context}: {source}")]
    Http {
        context: &'static str,
        #[source]
        source: reqwest::Error,
    },

    #[error("Cobalt rejected the download: {0}")]
    CobaltRejected(String),

    #[error("Cobalt returned unsupported local processing instructions")]
    CobaltLocalProcessing,

    #[error("No media found")]
    NoMediaFound,

    #[error("Failed to extract the tweet ID")]
    InvalidTwitterUrl,

    #[error("No downloadable images were found in this post")]
    MissingTwitterImages,

    #[error("No video was found on the Instagram post page")]
    MissingInstagramVideo,

    #[error("Not a Reddit post link")]
    InvalidRedditUrl,

    #[error("No post data on the Reddit embed page")]
    ParseRedditPost,

    #[error("The Reddit post is not an image post")]
    MissingRedditImage,
}

impl DownloadError {
    pub(crate) const fn http(context: &'static str, source: reqwest::Error) -> Self {
        Self::Http { context, source }
    }

    /// The error code Cobalt rejected the download with, such as
    /// `error.api.fetch.empty`.
    ///
    /// Codes hold no chat text or links, so they are safe to export.
    pub const fn cobalt_code(&self) -> Option<&str> {
        match self {
            Self::CobaltRejected(code) => Some(code.as_str()),
            _ => None,
        }
    }
}

/// `TempDir` guard + downloaded files. Keep this value alive until you're
/// done sending files so the temporary directory is not deleted.
#[derive(Debug)]
pub struct DownloadResult {
    pub tempdir: TempDir,
    pub files: Vec<PathBuf>,
    pub source_text: Option<String>,
}

impl DownloadResult {
    /// Classify the downloaded files, keeping non-empty images and videos in
    /// download order.
    ///
    /// The returned paths point into the tempdir owned by `self`, so keep the
    /// `DownloadResult` alive until the files have been sent.
    ///
    /// # Errors
    ///
    /// Returns [`DownloadError::NoMediaFound`] when there are no valid image/video files left after
    /// classification.
    pub async fn supported_media(&self) -> Result<Vec<(PathBuf, MediaKind)>> {
        let mut media_items = Vec::new();
        for path in &self.files {
            let Ok(meta) = tokio::fs::metadata(path).await else {
                continue;
            };
            if !meta.is_file() || meta.len() == 0 {
                continue;
            }
            if let Some(kind) = detect_media_kind(path).await {
                media_items.push((path.clone(), kind));
            }
        }

        if media_items.is_empty() {
            return Err(DownloadError::NoMediaFound);
        }
        Ok(media_items)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use claims::{assert_none, assert_ok, assert_some_eq};

    #[tokio::test]
    async fn supported_media_preserves_download_order_for_mixed_media() {
        let tempdir = assert_ok!(tempfile::tempdir());
        let image = tempdir.path().join("first.jpg");
        let video = tempdir.path().join("second.mp4");
        let second_image = tempdir.path().join("third.png");
        assert_ok!(std::fs::write(&image, b"image"));
        assert_ok!(std::fs::write(&video, b"video"));
        assert_ok!(std::fs::write(&second_image, b"image"));

        let result = DownloadResult {
            tempdir,
            files: vec![image.clone(), video.clone(), second_image.clone()],
            source_text: None,
        };
        assert_eq!(
            assert_ok!(result.supported_media().await),
            vec![
                (image, MediaKind::Image),
                (video, MediaKind::Video),
                (second_image, MediaKind::Image),
            ]
        );
    }

    #[test]
    fn exposes_only_cobalt_rejection_codes() {
        let rejected = DownloadError::CobaltRejected("error.api.fetch.empty".to_owned());
        assert_some_eq!(rejected.cobalt_code(), "error.api.fetch.empty");
        assert_none!(DownloadError::NoMediaFound.cobalt_code());
    }
}
