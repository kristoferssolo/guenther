//! Sticker and GIF files from chat exports, stored by the SHA-256 of their
//! contents. Exports carry no Telegram file ids, so these copies are what the
//! Mini App shows for imported messages.

use sha2::{Digest, Sha256};
use std::{
    io,
    path::{Path, PathBuf},
    process,
};

/// Larger files are hashed but not stored. Stickers are at most 512 KB, and
/// the Mini App shows no file above this size.
const MAX_STORED_MEDIA_BYTES: usize = 8 * 1024 * 1024;

/// The hex SHA-256 of `bytes`, which groups repeats of a file
pub fn content_hash(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// Files in one directory, each named by its [`content_hash`]
#[derive(Debug, Clone)]
pub struct StoredMedia {
    dir: PathBuf,
}

impl StoredMedia {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Whether a file is already stored under `hash`.
    ///
    /// # Errors
    ///
    /// Returns an error when the filesystem check fails.
    pub async fn exists(&self, hash: &str) -> io::Result<bool> {
        tokio::fs::try_exists(self.dir.join(hash)).await
    }

    /// Store `bytes`, whose [`content_hash`] is `hash`, unless a file is
    /// already stored under it or it is larger than
    /// `MAX_STORED_MEDIA_BYTES`. Returns whether the file is stored.
    ///
    /// # Errors
    ///
    /// Returns an error when the directory or file cannot be written.
    pub async fn store(&self, hash: &str, bytes: &[u8]) -> io::Result<bool> {
        if bytes.len() > MAX_STORED_MEDIA_BYTES {
            return Ok(false);
        }
        let path = self.dir.join(hash);
        if tokio::fs::try_exists(&path).await? {
            return Ok(true);
        }
        tokio::fs::create_dir_all(&self.dir).await?;
        // Written aside and renamed, so a reader never sees a partial file;
        // the process id keeps concurrent imports apart
        let partial = self.dir.join(format!(".{hash}.{}.part", process::id()));
        tokio::fs::write(&partial, bytes).await?;
        tokio::fs::rename(&partial, &path).await?;
        Ok(true)
    }

    /// The file stored under `hash`, or `None` when there is none or `hash`
    /// is not a hex SHA-256.
    ///
    /// # Errors
    ///
    /// Returns an error when the file exists but cannot be read.
    pub async fn read(&self, hash: &str) -> io::Result<Option<Vec<u8>>> {
        if !is_content_hash(hash) {
            return Ok(None);
        }
        match tokio::fs::read(self.dir.join(hash)).await {
            Ok(bytes) => Ok(Some(bytes)),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err),
        }
    }
}

/// Whether `value` looks like a [`content_hash`], so it is safe as a file
/// name.
fn is_content_hash(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

#[cfg(test)]
mod tests {
    use super::*;
    use claims::{assert_none, assert_ok, assert_some_eq};

    #[tokio::test]
    async fn stores_files_by_hash_and_reads_them_back() {
        let dir = assert_ok!(tempfile::tempdir());
        let media = StoredMedia::new(dir.path().join("media"));
        let hash = content_hash(b"sticker");

        assert!(assert_ok!(media.store(&hash, b"sticker").await));
        assert!(assert_ok!(media.store(&hash, b"sticker").await));
        assert_some_eq!(assert_ok!(media.read(&hash).await), b"sticker".to_vec());
        assert_none!(assert_ok!(media.read(&content_hash(b"other")).await));
    }

    #[tokio::test]
    async fn skips_files_above_the_limit() {
        let dir = assert_ok!(tempfile::tempdir());
        let media = StoredMedia::new(dir.path());
        let bytes = vec![0; MAX_STORED_MEDIA_BYTES + 1];
        let hash = content_hash(&bytes);

        assert!(!assert_ok!(media.store(&hash, &bytes).await));
        assert_none!(assert_ok!(media.read(&hash).await));
    }

    #[tokio::test]
    async fn reads_only_hash_names() {
        let dir = assert_ok!(tempfile::tempdir());
        assert_ok!(std::fs::write(dir.path().join("secret"), b"x"));
        let media = StoredMedia::new(dir.path().join("media"));

        assert_none!(assert_ok!(media.read("../secret").await));
        assert_none!(assert_ok!(media.read(&"A".repeat(64)).await));
    }
}
