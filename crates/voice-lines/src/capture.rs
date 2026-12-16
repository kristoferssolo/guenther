use crate::{
    Result, VoiceLine, VoiceLines, VoiceLinesError, VoiceLinesFile, load_voice_lines_file,
    save_voice_lines_file,
};
use guenther_core::{ffmpeg::Ffmpeg, telegram_file::TelegramFiles};
use std::{ffi::OsStr, path::Path, time::Duration};
use teloxide::{
    prelude::*,
    types::{FileId, InputFile, Message, Voice},
};
use tempfile::tempdir;
use tokio::{task, time::timeout};

const TRANSCODE_TIMEOUT: Duration = Duration::from_mins(2);

impl VoiceLines {
    /// Record an incoming voice or audio message as a new voice line.
    ///
    /// # Errors
    ///
    /// Returns an error if the voice lines file cannot be read or written, or if converting an
    /// audio message through Telegram and ffmpeg fails.
    pub async fn capture(&self, bot: &Bot, msg: &Message) -> Result<()> {
        let Some(capture) = capture_candidate(msg) else {
            return Ok(());
        };

        let line = match capture {
            CapturedLine::Voice(line) => line,
            CapturedLine::Audio(audio) => {
                let existing = load_voice_lines_file(&self.path).await?;
                if contains_audio_source(&existing, &audio) {
                    return Ok(());
                }
                convert_audio_to_voice_line(
                    bot,
                    &self.telegram_files,
                    msg.chat.id,
                    audio,
                    &self.ffmpeg,
                )
                .await?
            }
        };

        let _save_guard = self.save_lock.lock().await;
        let mut file = load_voice_lines_file(&self.path).await?;
        if contains_line(&file, &line) {
            return Ok(());
        }

        tracing::info!(
            file_id = %line.file_id,
            unique_file_id = line.unique_file_id.as_deref(),
            source_unique_file_id = line.source_unique_file_id.as_deref(),
            path = %self.path.display(),
            "capturing incoming voice line metadata"
        );

        file.voice_lines.push(line);
        save_voice_lines_file(&self.path, &file).await?;
        *self.cache.write().await = None;
        Ok(())
    }
}

enum CapturedLine {
    Voice(VoiceLine),
    Audio(AudioCapture),
}

struct AudioCapture {
    file_id: FileId,
    unique_file_id: String,
    title: String,
}

fn capture_candidate(msg: &Message) -> Option<CapturedLine> {
    if let Some(voice) = msg.voice() {
        let unique = voice.file.unique_id.to_string();
        let title = first_non_empty([msg.caption()])
            .map_or_else(|| format!("voice_{unique}"), str::to_owned);
        return Some(CapturedLine::Voice(voice_line_from_voice(
            voice, title, None,
        )));
    }

    msg.audio().map(|audio| {
        CapturedLine::Audio(AudioCapture {
            file_id: audio.file.id.clone(),
            unique_file_id: audio.file.unique_id.to_string(),
            title: pick_audio_title(
                msg.caption(),
                audio.title.as_deref(),
                audio.file_name.as_deref(),
            ),
        })
    })
}

fn voice_line_from_voice(
    voice: &Voice,
    title: String,
    source: Option<(String, String)>,
) -> VoiceLine {
    let unique_file_id = voice.file.unique_id.to_string();
    let (source_file_id, source_unique_file_id) = source.unzip();
    VoiceLine {
        id: unique_file_id.clone(),
        title,
        file_id: voice.file.id.to_string(),
        unique_file_id: Some(unique_file_id),
        tags: Vec::new(),
        source_file_id,
        source_unique_file_id,
    }
}

fn first_non_empty<'a>(candidates: impl IntoIterator<Item = Option<&'a str>>) -> Option<&'a str> {
    candidates
        .into_iter()
        .flatten()
        .map(str::trim)
        .find(|value| !value.is_empty())
}

fn pick_audio_title(caption: Option<&str>, title: Option<&str>, file_name: Option<&str>) -> String {
    first_non_empty([caption, title, file_name])
        .unwrap_or("untitled audio")
        .to_owned()
}

fn contains_line(file: &VoiceLinesFile, candidate: &VoiceLine) -> bool {
    file.voice_lines.iter().any(|line| {
        (line.unique_file_id.is_some() && line.unique_file_id == candidate.unique_file_id)
            || line.file_id == candidate.file_id
    })
}

fn contains_audio_source(file: &VoiceLinesFile, audio: &AudioCapture) -> bool {
    file.voice_lines.iter().any(|line| {
        line.source_unique_file_id.as_deref() == Some(audio.unique_file_id.as_str())
            || line.source_file_id.as_deref() == Some(audio.file_id.0.as_str())
    })
}

async fn convert_audio_to_voice_line(
    bot: &Bot,
    files: &TelegramFiles,
    chat_id: ChatId,
    audio: AudioCapture,
    ffmpeg: &Ffmpeg,
) -> Result<VoiceLine> {
    let source_file = bot
        .get_file(audio.file_id.clone())
        .await
        .map_err(|source| VoiceLinesError::Telegram {
            context: "fetch Telegram file metadata for incoming audio",
            source,
        })?;

    let tempdir = task::spawn_blocking(tempdir)
        .await?
        .map_err(|source| VoiceLinesError::Io {
            context: "prepare a temporary file for audio conversion",
            source,
        })?;
    let input_path = tempdir.path().join("input");
    let output_path = tempdir.path().join("voice.ogg");

    files.save(bot, &source_file.path, &input_path).await?;
    transcode_audio_to_voice(ffmpeg, &input_path, &output_path).await?;

    let sent_message = bot
        .send_voice(chat_id, InputFile::file(output_path))
        .await
        .map_err(|source| VoiceLinesError::Telegram {
            context: "upload the converted voice message to Telegram",
            source,
        })?;

    let voice = sent_message.voice().ok_or(VoiceLinesError::MissingVoice)?;
    Ok(voice_line_from_voice(
        voice,
        audio.title,
        Some((audio.file_id.0, audio.unique_file_id)),
    ))
}

async fn transcode_audio_to_voice(
    ffmpeg: &Ffmpeg,
    input_path: &Path,
    output_path: &Path,
) -> Result<()> {
    timeout(
        TRANSCODE_TIMEOUT,
        ffmpeg.run([
            OsStr::new("-i"),
            input_path.as_os_str(),
            OsStr::new("-vn"),
            OsStr::new("-c:a"),
            OsStr::new("libopus"),
            OsStr::new("-b:a"),
            OsStr::new("48k"),
            output_path.as_os_str(),
        ]),
    )
    .await
    .map_err(|_| VoiceLinesError::FfmpegTimeout)?
    .map_err(VoiceLinesError::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pick_audio_title_prefers_caption_then_metadata() {
        assert_eq!(
            pick_audio_title(
                Some("  Box box  "),
                Some("Fallback title"),
                Some("fallback.mp3")
            ),
            "Box box"
        );
        assert_eq!(
            pick_audio_title(Some("   "), Some("Fallback title"), Some("fallback.mp3")),
            "Fallback title"
        );
    }

    #[test]
    fn contains_audio_source_ignores_lines_without_source_ids() {
        let file = VoiceLinesFile {
            voice_lines: vec![VoiceLine {
                id: "line_1".to_owned(),
                title: "Box box".to_owned(),
                file_id: "voice-file".to_owned(),
                unique_file_id: Some("voice-unique".to_owned()),
                tags: Vec::new(),
                source_file_id: None,
                source_unique_file_id: None,
            }],
        };
        let audio = AudioCapture {
            file_id: FileId("audio-file".to_owned()),
            unique_file_id: "audio-unique".to_owned(),
            title: "Box box".to_owned(),
        };

        assert!(!contains_audio_source(&file, &audio));
    }
}
