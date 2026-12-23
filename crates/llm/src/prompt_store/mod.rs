//! The editable parts of Guenther's system prompts, changed from the admin
//! chat with `/prompt`.
//!
//! Every saved version stays in `prompt_versions` and the newest of each name
//! is active, so an edit applies to the next caption or reply without a deploy
//! and can be reverted. The migration seeds generic versions. The guards
//! against instructions in chat messages stay in code, so no edit can drop
//! them.

mod command;

pub use crate::prompt_store::command::{PromptCommand, answer_prompt};

use crate::prompt_store::command::usage;
use chrono::{DateTime, Utc};
use guenther_core::db;
use sqlx::SqlitePool;
use std::collections::HashMap;
use strum::{Display, EnumString, IntoStaticStr, VariantArray};
use thiserror::Error;
use tracing::info;

/// Longest text `/prompt <name> set` accepts, so that `/prompt <name>` can
/// still show it within Telegram's 4096 character message limit.
pub const MAX_PROMPT_CHARS: usize = 3500;

#[derive(Debug, Error)]
pub enum PromptError {
    #[error("Database error: {0}")]
    Database(#[from] sqlx::Error),

    #[error("No `{0}` prompt is saved.")]
    Missing(PromptName),

    #[error("Database contains unknown prompt name `{0}`")]
    UnknownName(String),

    #[error("{}", usage())]
    Usage,

    #[error("Usage: /prompt <name> set <text>")]
    Empty,

    #[error("The text has {0} characters; the limit is {MAX_PROMPT_CHARS}.")]
    TooLong(usize),

    #[error("Version {1} of `{0}` does not exist.")]
    UnknownVersion(PromptName, i64),
}

pub type Result<T> = std::result::Result<T, PromptError>;

/// One editable part of the system prompts.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, Display, EnumString, IntoStaticStr, VariantArray,
)]
#[strum(serialize_all = "snake_case")]
pub enum PromptName {
    /// Who Guenther is; shared by captions and replies.
    Persona,
    /// What a caption is, before the persona.
    CaptionTask,
    /// How to write a caption, after the persona.
    CaptionRules,
    /// What a reply is, before the persona.
    ReplyTask,
    /// How to write a reply, after the persona.
    ReplyRules,
}

impl PromptName {
    pub(super) fn as_str(self) -> &'static str {
        self.into()
    }
}

/// The active version of every prompt, as the model gets them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptSet {
    pub persona: String,
    pub caption_task: String,
    pub caption_rules: String,
    pub reply_task: String,
    pub reply_rules: String,
}

/// One saved version of a prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptVersion {
    pub id: i64,
    pub text: String,
    pub created_at: String,
}

/// The active version of one prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ActiveVersion {
    pub(super) name: PromptName,
    pub(super) version: PromptVersion,
}

/// Persistent store of prompt versions.
#[derive(Debug, Clone)]
pub struct PromptStore {
    pool: SqlitePool,
}

impl PromptStore {
    pub const fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    /// The active version of every prompt, for the next caption or reply.
    ///
    /// # Errors
    ///
    /// Returns an error when the query fails or a prompt has no version.
    pub async fn active_set(&self) -> Result<PromptSet> {
        let mut texts = self
            .active_versions()
            .await?
            .into_iter()
            .map(|active| (active.name, active.version.text))
            .collect::<HashMap<_, _>>();
        let mut take = |name| texts.remove(&name).ok_or(PromptError::Missing(name));
        Ok(PromptSet {
            persona: take(PromptName::Persona)?,
            caption_task: take(PromptName::CaptionTask)?,
            caption_rules: take(PromptName::CaptionRules)?,
            reply_task: take(PromptName::ReplyTask)?,
            reply_rules: take(PromptName::ReplyRules)?,
        })
    }

    /// The newest version of each prompt that has one.
    pub(super) async fn active_versions(&self) -> Result<Vec<ActiveVersion>> {
        let rows = sqlx::query!(
            r#"
            SELECT
                id,
                name,
                text,
                created_at
            FROM
                prompt_versions
            WHERE
                id IN (
                    SELECT
                        MAX(id)
                    FROM
                        prompt_versions
                    GROUP BY
                        name
                )
            "#,
        )
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|row| {
                let name = row
                    .name
                    .parse()
                    .map_err(|_| PromptError::UnknownName(row.name))?;
                Ok(ActiveVersion {
                    name,
                    version: PromptVersion {
                        id: row.id,
                        text: row.text,
                        created_at: row.created_at,
                    },
                })
            })
            .collect()
    }

    /// The newest version of `name`.
    ///
    /// # Errors
    ///
    /// Returns an error when the query fails or `name` has no version.
    pub async fn active(&self, name: PromptName) -> Result<PromptVersion> {
        self.history(name, 1)
            .await?
            .into_iter()
            .next()
            .ok_or(PromptError::Missing(name))
    }

    /// Version `id` of `name`.
    ///
    /// # Errors
    ///
    /// Returns an error when the query fails or `name` has no version `id`.
    pub async fn version(&self, name: PromptName, id: i64) -> Result<PromptVersion> {
        let name_text = name.as_str();
        sqlx::query_as!(
            PromptVersion,
            r#"
            SELECT
                id,
                text,
                created_at
            FROM
                prompt_versions
            WHERE
                name = ?1
                AND id = ?2
            "#,
            name_text,
            id,
        )
        .fetch_optional(&self.pool)
        .await?
        .ok_or(PromptError::UnknownVersion(name, id))
    }

    /// Up to `limit` versions of `name`, newest first.
    ///
    /// # Errors
    ///
    /// Returns an error when the query fails.
    pub async fn history(&self, name: PromptName, limit: i64) -> Result<Vec<PromptVersion>> {
        let name_text = name.as_str();
        let versions = sqlx::query_as!(
            PromptVersion,
            r#"
            SELECT
                id,
                text,
                created_at
            FROM
                prompt_versions
            WHERE
                name = ?1
            ORDER BY
                id DESC
            LIMIT
                ?2
            "#,
            name_text,
            limit,
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(versions)
    }

    /// Save `text` as the active version of `name` and return its id.
    ///
    /// # Errors
    ///
    /// Returns an error when the insert fails.
    pub async fn save(&self, name: PromptName, text: &str, at: DateTime<Utc>) -> Result<i64> {
        let name_text = name.as_str();
        let created_at = db::timestamp(at);
        let id = sqlx::query!(
            r#"
            INSERT INTO
                prompt_versions (name, text, created_at)
            VALUES
                (?1, ?2, ?3)
            "#,
            name_text,
            text,
            created_at,
        )
        .execute(&self.pool)
        .await?
        .last_insert_rowid();
        info!(prompt = %name, version = id, "Saved prompt");
        Ok(id)
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::*;
    use chrono::TimeZone;
    use claims::{assert_ok, assert_some};

    /// A store holding only the migrated versions: the seeded 1 to 5, the
    /// emoji rules 6 and 7, and the contrast-cliché rules 8 and 9.
    pub async fn store() -> PromptStore {
        PromptStore::new(assert_ok!(db::connect("sqlite::memory:").await))
    }

    pub fn at(hour: u32) -> DateTime<Utc> {
        assert_some!(Utc.with_ymd_and_hms(2026, 11, 17, hour, 0, 0).single())
    }

    pub async fn save(store: &PromptStore, name: PromptName, text: &str, hour: u32) -> i64 {
        assert_ok!(store.save(name, text, at(hour)).await)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prompt_store::test_support::{at, store};
    use claims::{assert_ok, assert_ok_eq};
    use rstest::rstest;

    #[tokio::test]
    async fn the_migrations_seed_prompts_and_allow_an_emoji_in_rules() {
        let prompts = assert_ok!(store().await.active_set().await);
        assert!(
            prompts.persona.starts_with("Guenther is"),
            "{}",
            prompts.persona
        );
        assert!(
            prompts.caption_rules.starts_with("- "),
            "{}",
            prompts.caption_rules
        );
        for rules in [&prompts.caption_rules, &prompts.reply_rules] {
            assert!(!rules.contains("emojis"), "{rules}");
            assert!(rules.contains("An emoji is fine"), "{rules}");
            assert!(rules.contains(NO_CONTRAST_CLICHE), "{rules}");
        }
    }

    const NO_EMOJI: &str =
        "- No hashtags, emojis, links, @mentions, or surrounding quotation marks.";
    const ONE_EMOJI: &str = "- No hashtags, links, @mentions, or surrounding quotation marks. An emoji is fine when it adds something, but never more than one.";
    const NO_CONTRAST_CLICHE: &str = "- Never use the \"that's not X, that's Y\" contrast formula (or variants like \"it's not X, it's Y\" or \"this isn't X, it's Y\"). Say what it is directly instead of framing it by what it is not.";

    #[rstest]
    #[case::first_line(format!("{NO_EMOJI}\n- Be calm."), format!("{ONE_EMOJI}\n- Be calm."))]
    #[case::last_line(format!("- Be calm.\n{NO_EMOJI}"), format!("- Be calm.\n{ONE_EMOJI}"))]
    #[case::extended_line(format!("{NO_EMOJI} Except in quotes."), format!("{NO_EMOJI} Except in quotes."))]
    #[case::prefixed_line(format!("- Be calm. {NO_EMOJI}"), format!("- Be calm. {NO_EMOJI}"))]
    #[tokio::test]
    async fn the_emoji_migration_replaces_only_the_whole_seeded_line(
        #[case] saved: String,
        #[case] expected: String,
    ) {
        let store = store().await;
        assert_ok!(store.save(PromptName::ReplyRules, &saved, at(10)).await);

        assert_ok!(
            sqlx::raw_sql(include_str!(
                "../../../../migrations/0013_prompt_rules_allow_emoji.sql"
            ))
            .execute(&store.pool)
            .await
        );

        assert_ok_eq!(
            store
                .active(PromptName::ReplyRules)
                .await
                .map(|version| version.text),
            expected
        );
    }

    #[rstest]
    #[case::custom_rules(
        "- Be calm.",
        format!("- Be calm.\n{NO_CONTRAST_CLICHE}"),
        true
    )]
    #[case::trailing_newline(
        "- Be calm.\n",
        format!("- Be calm.\n{NO_CONTRAST_CLICHE}"),
        true
    )]
    #[case::already_present(
        format!("- Be calm.\n{NO_CONTRAST_CLICHE}"),
        format!("- Be calm.\n{NO_CONTRAST_CLICHE}"),
        false
    )]
    #[case::already_present_crlf(
        format!("- First.\r\n{NO_CONTRAST_CLICHE}\r\n- Last."),
        format!("- First.\r\n{NO_CONTRAST_CLICHE}\r\n- Last."),
        false
    )]
    #[tokio::test]
    async fn the_contrast_cliche_migration_appends_to_custom_rules_once(
        #[case] saved: impl AsRef<str>,
        #[case] expected: String,
        #[case] inserts_new_version: bool,
    ) {
        let store = store().await;
        let before = assert_ok!(
            store
                .save(PromptName::CaptionRules, saved.as_ref(), at(10))
                .await
        );

        assert_ok!(
            sqlx::raw_sql(include_str!(
                "../../../../migrations/0018_prompt_rules_avoid_contrast_cliche.sql"
            ))
            .execute(&store.pool)
            .await
        );

        let active = assert_ok!(store.active(PromptName::CaptionRules).await);
        assert_eq!(active.text, expected);
        assert_eq!(active.id > before, inserts_new_version);
    }
}
