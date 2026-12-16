//! Sticker and GIF files of a Telegram Desktop export, hashed to group
//! repeats and stored for the Mini App.
//!
//! Telegram Desktop writes each file's path relative to the export, or a note
//! when the export left it out. Static and animated stickers land in
//! `stickers/`; GIFs and video stickers, which Telegram stores as videos, in
//! `video_files/`.

use crate::{ChatMessage, ChatMessageKind, StoredMedia, content_hash, import::ImportError};
use std::{
    collections::{HashMap, HashSet},
    io,
    path::{Component, Path, PathBuf},
};
use tracing::warn;

/// The files of an export in `export_dir`, stored in `stored`
pub struct ExportMedia<'a> {
    pub export_dir: &'a Path,
    pub stored: &'a StoredMedia,
}

#[derive(Debug, Default)]
pub struct MediaCounts {
    /// Stickers and GIFs whose file was read
    pub files: usize,
    /// Stickers and GIFs without a file in the export
    pub missing: usize,
}

impl MediaCounts {
    /// Every sticker and GIF in `messages` counted as missing, for an import
    /// without files
    pub fn all_missing(messages: &[ChatMessage]) -> Self {
        Self {
            files: 0,
            missing: messages.iter().filter(|message| is_media(message)).count(),
        }
    }
}

/// Files by their content hash, read but not stored yet
pub struct HashedFiles(HashMap<String, PathBuf>);

impl ExportMedia<'_> {
    /// Set the `file_hash` of each sticker and GIF in `messages` from its file,
    /// the export `file` value at the same index of `files`.
    ///
    /// # Errors
    ///
    /// Returns an error when a file exists but cannot be read.
    pub async fn hash(
        &self,
        messages: &mut [ChatMessage],
        files: &[Option<String>],
    ) -> Result<(MediaCounts, HashedFiles), ImportError> {
        let mut counts = MediaCounts::default();
        // Repeats of one sticker may share a file
        let mut by_path: HashMap<PathBuf, String> = HashMap::new();
        let mut by_hash = HashMap::new();
        for (message, file) in messages.iter_mut().zip(files) {
            if !is_media(message) {
                continue;
            }
            let Some(path) = file
                .as_deref()
                .and_then(|file| export_file_path(self.export_dir, file))
            else {
                counts.missing = counts.missing.saturating_add(1);
                continue;
            };
            let hash = if let Some(hash) = by_path.get(&path) {
                hash.clone()
            } else {
                let Some(bytes) = read_file(&path).await? else {
                    counts.missing = counts.missing.saturating_add(1);
                    continue;
                };
                let hash = content_hash(&bytes);
                by_path.insert(path.clone(), hash.clone());
                by_hash.entry(hash.clone()).or_insert(path);
                hash
            };
            message.file_hash = Some(hash);
            counts.files = counts.files.saturating_add(1);
        }
        Ok((counts, HashedFiles(by_hash)))
    }

    /// Store the files of `hashed` whose hash is in `keep`, the hashes of
    /// stored messages, so files of opted-out members are left out.
    ///
    /// # Errors
    ///
    /// Returns an error when a file cannot be read again or stored.
    pub async fn store(
        &self,
        hashed: &HashedFiles,
        keep: &HashSet<String>,
    ) -> Result<(), ImportError> {
        for (hash, path) in &hashed.0 {
            if !keep.contains(hash) {
                continue;
            }
            if self
                .stored
                .exists(hash)
                .await
                .map_err(|source| ImportError::MediaFile {
                    path: self.stored.dir().join(hash),
                    source,
                })?
            {
                continue;
            }
            let Some(bytes) = read_file(path).await? else {
                continue;
            };
            self.stored
                .store(hash, &bytes)
                .await
                .map_err(|source| ImportError::MediaFile {
                    path: self.stored.dir().join(hash),
                    source,
                })?;
        }
        Ok(())
    }
}

const fn is_media(message: &ChatMessage) -> bool {
    matches!(
        message.kind,
        ChatMessageKind::Sticker | ChatMessageKind::Animation
    )
}

/// The file at `path`, or `None` when it is missing
async fn read_file(path: &Path) -> Result<Option<Vec<u8>>, ImportError> {
    match tokio::fs::read(path).await {
        Ok(bytes) => Ok(Some(bytes)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            warn!(path = %path.display(), "Exported media file is missing; counting it without a file");
            Ok(None)
        }
        Err(source) => Err(ImportError::MediaFile {
            path: path.to_owned(),
            source,
        }),
    }
}

/// `file`, an export's `file` value, as a path inside `export_dir`. `None`
/// for the notes Telegram Desktop writes instead of a path, such as "(File
/// not included. Change data exporting settings to download.)", and for
/// paths that leave the export.
fn export_file_path(export_dir: &Path, file: &str) -> Option<PathBuf> {
    if file.is_empty() || file.starts_with('(') {
        return None;
    }
    let relative = Path::new(file);
    relative
        .components()
        .all(|component| matches!(component, Component::Normal(_)))
        .then(|| export_dir.join(relative))
}

#[cfg(test)]
mod tests {
    use super::*;
    use claims::{assert_none, assert_some_eq};

    #[test]
    fn export_paths_stay_inside_the_export() {
        let dir = Path::new("export");
        assert_some_eq!(
            export_file_path(dir, "stickers/sticker (1).webp"),
            dir.join("stickers/sticker (1).webp")
        );
        for file in [
            "",
            "(File not included. Change data exporting settings to download.)",
            "../result.json",
            "/etc/passwd",
            "stickers/../../x",
        ] {
            assert_none!(export_file_path(dir, file), "{file}");
        }
    }
}
