#[cfg(feature = "capture")]
use guenther_core::{
    config::FfmpegConfig,
    ffmpeg::{Ffmpeg, FfmpegError},
    telegram_file::{TelegramFileError, TelegramFiles},
};
use serde::{Deserialize, Serialize};
use std::{
    env, io,
    path::{Path, PathBuf},
    sync::Arc,
    time::SystemTime,
};
#[cfg(feature = "capture")]
use std::{fs::OpenOptions, io::Write};
use teloxide::{
    RequestError,
    prelude::*,
    types::{FileId, InlineQuery, InlineQueryResult, InlineQueryResultCachedVoice},
};
#[cfg(feature = "capture")]
use tempfile::NamedTempFile;
use thiserror::Error;
use tokio::{fs, sync::RwLock};
#[cfg(feature = "capture")]
use tokio::{
    sync::Mutex,
    task::{self, JoinError},
};

const MAX_INLINE_RESULTS: usize = 25;
const DEFAULT_VOICE_LINES_PATH: &str = "voice_lines.toml";

#[cfg(feature = "capture")]
mod capture;

#[derive(Debug, Error)]
pub enum VoiceLinesError {
    #[error("Failed to {context}: {source}")]
    Io {
        context: &'static str,
        #[source]
        source: io::Error,
    },

    #[error("Failed to parse the voice lines file: {0}")]
    Parse(#[from] toml::de::Error),

    #[error("Failed to {context}: {source}")]
    Telegram {
        context: &'static str,
        #[source]
        source: RequestError,
    },

    #[cfg(feature = "capture")]
    #[error("Failed to serialize the voice lines file: {0}")]
    Serialize(#[from] toml::ser::Error),

    #[cfg(feature = "capture")]
    #[error("Voice lines save task failed: {0}")]
    SaveTask(#[from] JoinError),

    #[cfg(feature = "capture")]
    #[error("Failed to download incoming audio from Telegram: {0}")]
    DownloadAudio(#[from] TelegramFileError),

    #[cfg(feature = "capture")]
    #[error("ffmpeg failed to convert audio: {0}")]
    Ffmpeg(#[from] FfmpegError),

    #[cfg(feature = "capture")]
    #[error("ffmpeg timed out while converting audio")]
    FfmpegTimeout,

    #[cfg(feature = "capture")]
    #[error("Telegram did not return a voice message after send_voice")]
    MissingVoice,
}

pub type Result<T> = std::result::Result<T, VoiceLinesError>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VoiceLine {
    pub id: String,
    pub title: String,
    pub file_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unique_file_id: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_file_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_unique_file_id: Option<String>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct VoiceLinesFile {
    #[serde(default)]
    voice_lines: Vec<VoiceLine>,
}

#[derive(Debug)]
struct CachedVoiceLines {
    modified: Option<SystemTime>,
    len: u64,
    lines: Arc<[VoiceLine]>,
}

/// Searches and optionally captures voice lines using startup-bound paths.
#[derive(Debug, Clone)]
pub struct VoiceLines {
    path: Arc<Path>,
    cache: Arc<RwLock<Option<CachedVoiceLines>>>,
    #[cfg(feature = "capture")]
    ffmpeg: Ffmpeg,
    #[cfg(feature = "capture")]
    telegram_files: TelegramFiles,
    #[cfg(feature = "capture")]
    save_lock: Arc<Mutex<()>>,
}

impl VoiceLines {
    pub fn from_env() -> Self {
        #[cfg(feature = "capture")]
        let ffmpeg = {
            let mut config = FfmpegConfig::default();
            if let Ok(bin) = env::var("FFMPEG_BIN")
                && !bin.is_empty()
            {
                config.ffmpeg = PathBuf::from(bin);
            }
            Ffmpeg::new(&config)
        };
        Self {
            path: env_path("VOICE_LINES_PATH", DEFAULT_VOICE_LINES_PATH),
            cache: Arc::default(),
            #[cfg(feature = "capture")]
            ffmpeg,
            #[cfg(feature = "capture")]
            telegram_files: TelegramFiles::default(),
            #[cfg(feature = "capture")]
            save_lock: Arc::default(),
        }
    }

    /// Fetch captured audio with `files`. Without it, audio from a local Bot
    /// API server cannot be captured.
    #[cfg(feature = "capture")]
    #[must_use]
    pub fn with_telegram_files(self, files: TelegramFiles) -> Self {
        Self {
            telegram_files: files,
            ..self
        }
    }

    /// Find voice lines whose title, id or tags contain `query`, ignoring ASCII case.
    ///
    /// # Errors
    ///
    /// Returns an error if the voice lines file cannot be read or parsed.
    pub async fn search(&self, query: &str) -> Result<Vec<VoiceLine>> {
        let voice_lines = self.cached_voice_lines().await?;
        let needle = query.trim();

        Ok(voice_lines
            .iter()
            .filter(|line| needle.is_empty() || matches_query(line, needle))
            .take(MAX_INLINE_RESULTS)
            .cloned()
            .collect())
    }

    async fn cached_voice_lines(&self) -> Result<Arc<[VoiceLine]>> {
        let meta = match fs::metadata(&self.path).await {
            Ok(meta) => Some((meta.modified().ok(), meta.len())),
            Err(err) if err.kind() == io::ErrorKind::NotFound => None,
            Err(source) => {
                return Err(VoiceLinesError::Io {
                    context: "read the voice lines file",
                    source,
                });
            }
        };
        let Some((modified, len)) = meta else {
            return Ok(Arc::from([]));
        };
        {
            let guard = self.cache.read().await;
            if let Some(cached) = guard.as_ref()
                && cached.modified == modified
                && cached.len == len
            {
                return Ok(Arc::clone(&cached.lines));
            }
        }
        let lines: Arc<[VoiceLine]> = load_voice_lines_file(&self.path).await?.voice_lines.into();
        *self.cache.write().await = Some(CachedVoiceLines {
            modified,
            len,
            lines: Arc::clone(&lines),
        });
        Ok(lines)
    }
}

/// Answer an inline query with the voice lines that match its text,
/// returning how many were offered.
///
/// # Errors
///
/// Returns an error if the voice lines cannot be searched or Telegram rejects the answer.
pub async fn answer_inline_query(
    bot: Bot,
    query: InlineQuery,
    voice_lines: &VoiceLines,
) -> Result<usize> {
    let results: Vec<InlineQueryResult> = voice_lines
        .search(&query.query)
        .await?
        .into_iter()
        .map(|line| {
            let trimmed = line.title.trim();
            let title = if trimmed.is_empty() {
                line.id.clone()
            } else {
                trimmed.to_owned()
            };
            InlineQueryResultCachedVoice::new(line.id, FileId(line.file_id), title).into()
        })
        .collect();
    let count = results.len();

    bot.answer_inline_query(query.id, results)
        .cache_time(0)
        .is_personal(true)
        .await
        .map_err(|source| VoiceLinesError::Telegram {
            context: "answer inline query",
            source,
        })?;

    Ok(count)
}

fn env_path(key: &str, default: &str) -> Arc<Path> {
    env::var_os(key)
        .map_or_else(|| PathBuf::from(default), PathBuf::from)
        .into()
}

async fn load_voice_lines_file(path: &Path) -> Result<VoiceLinesFile> {
    match fs::read_to_string(path).await {
        Ok(content) => Ok(toml::from_str(&content)?),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(VoiceLinesFile::default()),
        Err(source) => Err(VoiceLinesError::Io {
            context: "read the voice lines file",
            source,
        }),
    }
}

/// Writes to a temp file and renames it over `path`, so a crash can't leave a truncated file.
#[cfg(feature = "capture")]
async fn save_voice_lines_file(path: &Path, file: &VoiceLinesFile) -> Result<()> {
    let content = toml::to_string_pretty(file)?;
    let directory = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
        .to_owned();
    let write_err = |source| VoiceLinesError::Io {
        context: "write the voice lines file",
        source,
    };
    fs::create_dir_all(&directory).await.map_err(write_err)?;

    let path = path.to_owned();
    task::spawn_blocking(move || -> io::Result<()> {
        let mut temp = NamedTempFile::new_in(&directory)?;
        temp.write_all(content.as_bytes())?;
        // The temp file starts as 0600. Copy the target's mode, creating the target first so a
        // new file gets the default mode, and other readers keep access.
        let target = OpenOptions::new().append(true).create(true).open(&path)?;
        temp.as_file()
            .set_permissions(target.metadata()?.permissions())?;
        temp.as_file().sync_all()?;
        temp.persist(&path)?;
        Ok(())
    })
    .await?
    .map_err(write_err)
}

fn matches_query(line: &VoiceLine, needle: &str) -> bool {
    contains_ignore_ascii_case(&line.title, needle)
        || contains_ignore_ascii_case(&line.id, needle)
        || line
            .tags
            .iter()
            .any(|tag| contains_ignore_ascii_case(tag, needle))
}

fn contains_ignore_ascii_case(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    needle.len() <= haystack.len()
        && haystack
            .as_bytes()
            .windows(needle.len())
            .any(|window| window.eq_ignore_ascii_case(needle.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use claims::{assert_none, assert_ok};
    #[cfg(all(unix, feature = "capture"))]
    use std::os::unix::fs::PermissionsExt;

    fn voice_lines_at(path: PathBuf) -> VoiceLines {
        VoiceLines {
            path: path.into(),
            cache: Arc::default(),
            #[cfg(feature = "capture")]
            ffmpeg: Ffmpeg::new(&FfmpegConfig::default()),
            #[cfg(feature = "capture")]
            telegram_files: TelegramFiles::default(),
            #[cfg(feature = "capture")]
            save_lock: Arc::default(),
        }
    }

    fn sample_line(id: &str, title: &str, tags: &[&str]) -> VoiceLine {
        VoiceLine {
            id: id.to_owned(),
            title: title.to_owned(),
            file_id: format!("file-{id}"),
            unique_file_id: Some(format!("unique-{id}")),
            tags: tags.iter().map(ToString::to_string).collect(),
            source_file_id: None,
            source_unique_file_id: None,
        }
    }

    #[test]
    fn matches_by_title_and_tag() {
        assert!(matches_query(
            &sample_line("line_1", "This is not acceptable", &["angry"]),
            "acceptable"
        ));
        assert!(matches_query(
            &sample_line("line_2", "We look like amateurs", &["team", "mess"]),
            "mess"
        ));
    }

    #[test]
    fn missing_file_ids_load_as_none_and_are_not_serialized() {
        let parsed = assert_ok!(toml::from_str::<VoiceLine>(
            r#"
id = "line_1"
title = "Sample"
file_id = "file-1"
"#,
        ));

        assert_none!(&parsed.unique_file_id);
        assert_none!(&parsed.source_file_id);
        assert_none!(&parsed.source_unique_file_id);

        let serialized = assert_ok!(toml::to_string(&parsed));
        assert!(!serialized.contains("unique_file_id"));
        assert!(!serialized.contains("source_file_id"));
    }

    #[tokio::test]
    async fn search_reads_from_the_bound_path() {
        let directory = assert_ok!(tempfile::tempdir());
        let path = directory.path().join("custom.toml");
        assert_ok!(std::fs::write(
            &path,
            r#"
[[voice_lines]]
id = "box_box"
title = "Box box"
file_id = "telegram-file"
tags = ["pit"]
"#,
        ));

        let matches = assert_ok!(voice_lines_at(path).search("PIT").await);
        assert_eq!(matches.len(), 1);
        assert_eq!(
            matches.first().map(|line| line.id.as_str()),
            Some("box_box")
        );
    }

    #[cfg(feature = "capture")]
    #[tokio::test]
    async fn save_round_trips_without_leaving_temp_files() {
        let directory = assert_ok!(tempfile::tempdir());
        let path = directory.path().join("voice_lines.toml");
        let file = VoiceLinesFile {
            voice_lines: vec![sample_line("box_box", "Box box", &["pit"])],
        };

        assert_ok!(save_voice_lines_file(&path, &file).await);
        let loaded = assert_ok!(load_voice_lines_file(&path).await);

        assert_eq!(loaded.voice_lines, file.voice_lines);
        let entries = assert_ok!(
            assert_ok!(std::fs::read_dir(directory.path()))
                .map(|entry| entry.map(|entry| entry.path()))
                .collect::<io::Result<Vec<_>>>()
        );
        assert_eq!(entries, [path]);
    }

    #[cfg(all(unix, feature = "capture"))]
    #[tokio::test]
    async fn save_keeps_existing_permissions() {
        let directory = assert_ok!(tempfile::tempdir());
        let path = directory.path().join("voice_lines.toml");
        assert_ok!(std::fs::write(&path, ""));
        assert_ok!(std::fs::set_permissions(
            &path,
            std::fs::Permissions::from_mode(0o644)
        ));

        assert_ok!(save_voice_lines_file(&path, &VoiceLinesFile::default()).await);
        assert_eq!(
            assert_ok!(path.metadata()).permissions().mode() & 0o777,
            0o644
        );
    }

    #[cfg(feature = "capture")]
    #[tokio::test]
    async fn save_creates_target_with_default_permissions() {
        let directory = assert_ok!(tempfile::tempdir());
        let path = directory.path().join("voice_lines.toml");
        let reference = directory.path().join("reference");
        assert_ok!(std::fs::write(&reference, ""));

        assert_ok!(save_voice_lines_file(&path, &VoiceLinesFile::default()).await);
        assert_eq!(
            assert_ok!(path.metadata()).permissions(),
            assert_ok!(reference.metadata()).permissions()
        );
    }
}
