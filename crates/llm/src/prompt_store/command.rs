use crate::prompt_store::{
    ActiveVersion, MAX_PROMPT_CHARS, PromptError, PromptName, PromptStore, PromptVersion, Result,
};
use chrono::{DateTime, Utc};
use guenther_core::{
    telemetry::ErrorChain,
    utils::{split_first_word, truncate_with_ellipsis},
};
use std::fmt::Write;
use strum::VariantArray;
use teloxide::utils::html;
use tracing::warn;

const HISTORY_LENGTH: i64 = 10;
const PREVIEW_CHARS: usize = 60;

/// A parsed `/prompt` argument.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PromptCommand {
    /// List every prompt with its active version.
    Overview,
    /// Show the active version, or the one with this id.
    Show(PromptName, Option<i64>),
    Set(PromptName, String),
    History(PromptName),
    /// Save a copy of the version with this id.
    Revert(PromptName, i64),
}

impl PromptCommand {
    /// Parse the text after `/prompt`. The text of `set` keeps its line
    /// breaks.
    ///
    /// # Errors
    ///
    /// Returns an error for an unknown prompt name or subcommand, a missing or
    /// malformed argument, or a text over [`MAX_PROMPT_CHARS`].
    pub fn parse(input: &str) -> Result<Self> {
        let (name, rest) = split_first_word(input);
        if name.is_empty() {
            return Ok(Self::Overview);
        }
        let name = name.parse().map_err(|_| PromptError::Usage)?;
        let (verb, rest) = split_first_word(rest);
        match verb {
            "" => Ok(Self::Show(name, None)),
            "set" => {
                if rest.is_empty() {
                    return Err(PromptError::Empty);
                }
                let length = rest.chars().count();
                if length > MAX_PROMPT_CHARS {
                    return Err(PromptError::TooLong(length));
                }
                Ok(Self::Set(name, rest.to_owned()))
            }
            "history" if rest.is_empty() => Ok(Self::History(name)),
            "revert" => parse_id(rest).map(|id| Self::Revert(name, id)),
            id if rest.is_empty() => parse_id(id).map(|id| Self::Show(name, Some(id))),
            _ => Err(PromptError::Usage),
        }
    }
}

fn parse_id(input: &str) -> Result<i64> {
    input.parse().map_err(|_| PromptError::Usage)
}

pub(super) fn usage() -> String {
    let names = PromptName::VARIANTS
        .iter()
        .map(|name| name.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "Usage:
/prompt: list the prompts and their active versions
/prompt <name> [id]: show the active version or version <id>
/prompt <name> set <text>: save a new version
/prompt <name> history: list recent versions
/prompt <name> revert <id>: save a copy of version <id>
Names: {names}"
    )
}

/// Run a `/prompt` command and render the reply as Telegram HTML.
pub async fn answer_prompt(input: &str, store: &PromptStore, now: DateTime<Utc>) -> String {
    let answered = match PromptCommand::parse(input) {
        Ok(command) => run(command, store, now).await,
        Err(err) => Err(err),
    };
    answered.unwrap_or_else(|err| {
        if matches!(err, PromptError::Database(_) | PromptError::UnknownName(_)) {
            warn!(error = %ErrorChain(&err), "Failed to answer /prompt");
        }
        html::escape(&err.to_string())
    })
}

async fn run(command: PromptCommand, store: &PromptStore, now: DateTime<Utc>) -> Result<String> {
    match command {
        PromptCommand::Overview => Ok(render_overview(&store.active_versions().await?)),
        PromptCommand::Show(name, None) => Ok(render_version(
            &format!("{name}: active version"),
            &store.active(name).await?,
        )),
        PromptCommand::Show(name, Some(id)) => Ok(render_version(
            &format!("{name}: version"),
            &store.version(name, id).await?,
        )),
        PromptCommand::Set(name, text) => {
            let previous = store.active(name).await?;
            let id = store.save(name, &text, now).await?;
            Ok(format!(
                "Saved version {id} of {name}. It applies from the next message.\nUndo: /prompt {name} revert {}",
                previous.id
            ))
        }
        PromptCommand::History(name) => {
            Ok(render_history(&store.history(name, HISTORY_LENGTH).await?))
        }
        PromptCommand::Revert(name, source) => {
            let version = store.version(name, source).await?;
            let id = store.save(name, &version.text, now).await?;
            Ok(format!(
                "Saved version {id} of {name} as a copy of version {source}."
            ))
        }
    }
}

fn render_overview(active: &[ActiveVersion]) -> String {
    let mut text = String::new();
    for name in PromptName::VARIANTS {
        let _ = match active.iter().find(|active| active.name == *name) {
            Some(active) => writeln!(
                text,
                "{name} · version {} · {}",
                active.version.id, active.version.created_at
            ),
            None => writeln!(text, "{name} · missing"),
        };
    }
    text.push_str("Show one with /prompt &lt;name&gt;.");
    text
}

fn render_version(label: &str, version: &PromptVersion) -> String {
    format!(
        "{label} {}, saved {} UTC\n{}",
        version.id,
        version.created_at,
        html::code_block(&version.text)
    )
}

fn render_history(versions: &[PromptVersion]) -> String {
    let mut text = String::new();
    for (index, version) in versions.iter().enumerate() {
        let first_line = version.text.lines().next().unwrap_or_default();
        let preview = html::escape(&truncate_with_ellipsis(first_line, PREVIEW_CHARS));
        let active = if index == 0 { " (active)" } else { "" };
        let _ = writeln!(
            text,
            "{}{active} · {} · {preview}",
            version.id, version.created_at
        );
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prompt_store::test_support::{at, save, store};
    use claims::{assert_ok, assert_ok_eq};
    use rstest::rstest;
    use std::assert_matches;

    #[rstest]
    #[case::overview("", PromptCommand::Overview)]
    #[case::show_active("persona", PromptCommand::Show(PromptName::Persona, None))]
    #[case::show_version(
        " reply_rules 3 ",
        PromptCommand::Show(PromptName::ReplyRules, Some(3))
    )]
    #[case::history(
        "caption_task history",
        PromptCommand::History(PromptName::CaptionTask)
    )]
    #[case::revert("persona revert 2", PromptCommand::Revert(PromptName::Persona, 2))]
    #[case::set_keeps_line_breaks(
        "caption_rules set - Be calm.\n\n- Never swear.\n",
        PromptCommand::Set(PromptName::CaptionRules, "- Be calm.\n\n- Never swear.".to_owned())
    )]
    fn parses_subcommands(#[case] input: &str, #[case] expected: PromptCommand) {
        assert_ok_eq!(PromptCommand::parse(input), expected);
    }

    #[rstest]
    #[case::unknown_name("rules")]
    #[case::unknown_verb("persona reset")]
    #[case::revert_without_target("persona revert")]
    #[case::history_with_argument("persona history 3")]
    fn rejects_malformed_arguments(#[case] input: &str) {
        assert_matches!(PromptCommand::parse(input), Err(PromptError::Usage));
    }

    #[test]
    fn rejects_empty_and_oversized_texts() {
        assert_matches!(
            PromptCommand::parse("persona set  "),
            Err(PromptError::Empty)
        );
        let long = format!("persona set {}", "a".repeat(MAX_PROMPT_CHARS + 1));
        assert_matches!(PromptCommand::parse(&long), Err(PromptError::TooLong(_)));
    }

    #[tokio::test]
    async fn set_activates_the_text_for_its_name_only() {
        let store = store().await;
        let seeded = assert_ok!(store.active_set().await);

        let reply = answer_prompt("persona set Calm Guenther", &store, at(10)).await;

        assert_eq!(
            reply,
            "Saved version 10 of persona. It applies from the next message.\nUndo: /prompt persona revert 3"
        );
        let prompts = assert_ok!(store.active_set().await);
        assert_eq!(prompts.persona, "Calm Guenther");
        assert_eq!(prompts.caption_rules, seeded.caption_rules);
    }

    #[tokio::test]
    async fn revert_saves_a_copy_of_the_old_version() {
        let store = store().await;
        let calm = save(&store, PromptName::Persona, "Calm Guenther", 10).await;
        save(&store, PromptName::Persona, "Angry Guenther", 11).await;

        let reply = answer_prompt(&format!("persona revert {calm}"), &store, at(12)).await;

        assert_eq!(
            reply,
            "Saved version 12 of persona as a copy of version 10."
        );
        assert_ok_eq!(
            store
                .active(PromptName::Persona)
                .await
                .map(|version| version.text),
            "Calm Guenther"
        );
    }

    #[tokio::test]
    async fn versions_of_another_prompt_are_not_found() {
        let store = store().await;
        let rules = save(&store, PromptName::ReplyRules, "- Be calm.", 10).await;

        assert_eq!(
            answer_prompt(&format!("persona revert {rules}"), &store, at(11)).await,
            "Version 10 of `persona` does not exist."
        );
        assert_eq!(
            answer_prompt("persona 99", &store, at(11)).await,
            "Version 99 of `persona` does not exist."
        );
    }

    #[tokio::test]
    async fn show_escapes_the_text_for_telegram_html() {
        let store = store().await;
        save(&store, PromptName::Persona, "He hates <b> & </b>", 10).await;

        assert_eq!(
            answer_prompt("persona", &store, at(11)).await,
            "persona: active version 10, saved 2026-11-17 10:00:00 UTC\n<pre>He hates &lt;b&gt; &amp; &lt;/b&gt;</pre>"
        );
    }

    #[tokio::test]
    async fn history_lists_newest_first_and_marks_the_active_version() {
        let store = store().await;
        save(
            &store,
            PromptName::Persona,
            "Calm Guenther\nSecond line",
            10,
        )
        .await;
        save(&store, PromptName::ReplyRules, "- Be calm.", 10).await;
        save(&store, PromptName::Persona, "Angry Guenther", 11).await;

        let history = answer_prompt("persona history", &store, at(12)).await;

        assert_eq!(
            history.lines().take(2).collect::<Vec<_>>(),
            [
                "12 (active) · 2026-11-17 11:00:00 · Angry Guenther",
                "10 · 2026-11-17 10:00:00 · Calm Guenther",
            ]
        );
        assert_eq!(history.lines().count(), 3);
    }

    #[tokio::test]
    async fn overview_lists_the_active_version_of_every_prompt() {
        let store = store().await;
        save(&store, PromptName::ReplyRules, "- Be calm.", 10).await;

        let overview = answer_prompt("", &store, at(11)).await;

        assert!(
            overview.contains("reply_rules · version 10 · 2026-11-17 10:00:00\n"),
            "{overview}"
        );
        assert_eq!(overview.lines().count(), PromptName::VARIANTS.len() + 1);
        assert!(
            overview.ends_with("Show one with /prompt &lt;name&gt;."),
            "{overview}"
        );
    }
}
