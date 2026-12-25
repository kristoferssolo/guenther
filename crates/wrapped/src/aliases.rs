use serde::Deserialize;
use std::collections::{BTreeSet, HashMap};
use thiserror::Error;

/// The editable alias list for the current grid.
const BUILTIN_ALIASES: &str = include_str!("aliases.toml");

#[derive(Debug, Error)]
pub enum AliasError {
    #[error("Failed to parse the driver aliases: {0}")]
    Parse(#[from] toml::de::Error),

    #[error("Driver {driver} names unknown team `{team}`")]
    UnknownTeam { driver: String, team: String },

    #[error("Alias `{alias}` has no words")]
    EmptyAlias { alias: String },

    #[error("Alias `{alias}` names two drivers or teams")]
    Ambiguous { alias: String },
}

#[derive(Debug, Deserialize)]
struct AliasFile {
    teams: Vec<TeamEntry>,
    drivers: Vec<DriverEntry>,
}

#[derive(Debug, Deserialize)]
struct TeamEntry {
    id: String,
    name: String,
    aliases: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct DriverEntry {
    code: String,
    name: String,
    team: String,
    aliases: Vec<String>,
}

/// A team on the grid.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Team {
    /// Stable id, such as `red_bull`.
    pub id: String,
    pub name: String,
}

/// A driver on the grid.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Driver {
    /// Three-letter code, such as `VER`.
    pub code: String,
    pub name: String,
    /// Index into [`Aliases::teams`].
    team: usize,
}

/// What an alias refers to, as an index into the drivers or teams.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Target {
    Driver(usize),
    Team(usize),
}

/// A lowercase alias split into words, after its first word.
#[derive(Debug)]
struct Phrase {
    rest: Vec<String>,
    target: Target,
}

/// The drivers and teams one message mentions, as indexes into
/// [`Aliases::drivers`] and [`Aliases::teams`].
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Mentions {
    pub drivers: BTreeSet<usize>,
    pub teams: BTreeSet<usize>,
}

/// Driver and team aliases, matched against message text.
#[derive(Debug, Default)]
pub struct Aliases {
    teams: Vec<Team>,
    drivers: Vec<Driver>,
    /// Aliases keyed by their first lowercase word.
    phrases: HashMap<String, Vec<Phrase>>,
    /// Driver codes, which match only in capitals.
    codes: HashMap<String, usize>,
}

impl Aliases {
    /// The aliases in `crates/wrapped/src/aliases.toml`.
    ///
    /// # Errors
    ///
    /// Returns an error when the file is invalid; a test keeps it valid.
    pub fn builtin() -> Result<Self, AliasError> {
        Self::parse(BUILTIN_ALIASES)
    }

    fn parse(source: &str) -> Result<Self, AliasError> {
        let file: AliasFile = toml::from_str(source)?;
        let mut aliases = Self::default();
        let mut team_ids = HashMap::new();
        for (index, team) in file.teams.into_iter().enumerate() {
            team_ids.insert(team.id.clone(), index);
            for alias in &team.aliases {
                aliases.add_phrase(alias, Target::Team(index))?;
            }
            aliases.teams.push(Team {
                id: team.id,
                name: team.name,
            });
        }
        for (index, driver) in file.drivers.into_iter().enumerate() {
            let Some(&team) = team_ids.get(&driver.team) else {
                return Err(AliasError::UnknownTeam {
                    driver: driver.name,
                    team: driver.team,
                });
            };
            for alias in &driver.aliases {
                aliases.add_phrase(alias, Target::Driver(index))?;
            }
            if aliases.codes.insert(driver.code.clone(), index).is_some() {
                return Err(AliasError::Ambiguous { alias: driver.code });
            }
            aliases.drivers.push(Driver {
                code: driver.code,
                name: driver.name,
                team,
            });
        }
        Ok(aliases)
    }

    fn add_phrase(&mut self, alias: &str, target: Target) -> Result<(), AliasError> {
        let mut words = words(alias).map(str::to_lowercase);
        let Some(first) = words.next() else {
            return Err(AliasError::EmptyAlias {
                alias: alias.to_owned(),
            });
        };
        let rest: Vec<String> = words.collect();
        let phrases = self.phrases.entry(first).or_default();
        if let Some(existing) = phrases.iter().find(|phrase| phrase.rest == rest) {
            if existing.target == target {
                return Ok(());
            }
            return Err(AliasError::Ambiguous {
                alias: alias.to_owned(),
            });
        }
        phrases.push(Phrase { rest, target });
        Ok(())
    }

    pub fn teams(&self) -> &[Team] {
        &self.teams
    }

    pub fn drivers(&self) -> &[Driver] {
        &self.drivers
    }

    /// The drivers and teams `text` mentions. A driver mention also
    /// mentions their team.
    pub fn mentions(&self, text: &str) -> Mentions {
        let mut mentions = Mentions::default();
        self.visit_targets(text, |target| match target {
            Target::Driver(driver) => {
                mentions.drivers.insert(driver);
                if let Some(driver) = self.drivers.get(driver) {
                    mentions.teams.insert(driver.team);
                }
            }
            Target::Team(team) => {
                mentions.teams.insert(team);
            }
        });
        mentions
    }

    /// Increment `driver_counts` and `team_counts` once for each distinct
    /// driver and team mentioned in `text`. A driver mention also counts their
    /// team.
    pub fn count_mentions(&self, text: &str, driver_counts: &mut [u32], team_counts: &mut [u32]) {
        let mentions = self.mentions(text);
        for driver in mentions.drivers {
            if let Some(count) = driver_counts.get_mut(driver) {
                *count = count.saturating_add(1);
            }
        }
        for team in mentions.teams {
            if let Some(count) = team_counts.get_mut(team) {
                *count = count.saturating_add(1);
            }
        }
    }

    fn visit_targets(&self, text: &str, mut record: impl FnMut(Target)) {
        let mut remaining = words(text);
        while let Some(word) = remaining.next() {
            if let Some(&driver) = self.codes.get(word) {
                record(Target::Driver(driver));
            }
            for phrase in self.phrases.get(&word.to_lowercase()).into_iter().flatten() {
                let mut following = remaining.clone();
                let matches = phrase.rest.iter().all(|expected| {
                    following
                        .next()
                        .is_some_and(|next| next.to_lowercase() == *expected)
                });
                if matches {
                    record(phrase.target);
                }
            }
        }
    }
}

/// The words of `text`: runs of letters and digits.
fn words(text: &str) -> impl Iterator<Item = &str> + Clone {
    text.split(|character: char| !character.is_alphanumeric())
        .filter(|word| !word.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use claims::assert_ok;
    use rstest::rstest;
    use std::assert_matches;

    fn builtin() -> Aliases {
        assert_ok!(Aliases::builtin())
    }

    /// Driver codes and team ids that `text` mentions.
    fn mentioned(text: &str) -> (Vec<String>, Vec<String>) {
        let aliases = builtin();
        let mentions = aliases.mentions(text);
        let drivers = mentions
            .drivers
            .iter()
            .filter_map(|&index| aliases.drivers().get(index))
            .map(|driver| driver.code.clone())
            .collect();
        let teams = mentions
            .teams
            .iter()
            .filter_map(|&index| aliases.teams().get(index))
            .map(|team| team.id.clone())
            .collect();
        (drivers, teams)
    }

    #[test]
    fn builtin_aliases_cover_the_2026_grid() {
        let aliases = builtin();
        assert_eq!(aliases.teams().len(), 11);
        assert_eq!(aliases.drivers().len(), 22);
        for team in 0..aliases.teams().len() {
            let seats = aliases
                .drivers()
                .iter()
                .filter(|driver| driver.team == team)
                .count();
            assert_eq!(seats, 2, "{:?}", aliases.teams().get(team));
        }
    }

    #[rstest]
    #[case::surname("Verstappen again", &["VER"], &["red_bull"])]
    #[case::code("VER into T1", &["VER"], &["red_bull"])]
    #[case::possessive("Leclerc's pole", &["LEC"], &["ferrari"])]
    #[case::accent("Hülkenberg podium", &["HUL"], &["audi"])]
    #[case::team("Ferrari strategy", &[], &["ferrari"])]
    #[case::two_words("Red Bull upgrade", &[], &["red_bull"])]
    #[case::hyphen("red-bull upgrade", &[], &["red_bull"])]
    #[case::several("NOR and Piastri, papaya rules", &["NOR", "PIA"], &["mclaren"])]
    #[case::unicode_quotes("“Verstappen” / Pérez!", &["VER", "PER"], &["red_bull", "cadillac"])]
    #[case::overlap("Red Bull Racing Bulls", &[], &["red_bull", "racing_bulls"])]
    #[case::repeated_mentions("VER Verstappen max Red Bull", &["VER"], &["red_bull"])]
    fn matches_aliases(#[case] text: &str, #[case] drivers: &[&str], #[case] teams: &[&str]) {
        let (found_drivers, found_teams) = mentioned(text);
        assert_eq!(found_drivers, drivers);
        assert_eq!(found_teams, teams);
    }

    #[rstest]
    #[case::lowercase_code("nor did he")]
    #[case::code_inside_word("VERY good")]
    #[case::partial_phrase("red flag")]
    #[case::alias_inside_word("maximum attack")]
    fn ignores_non_mentions(#[case] text: &str) {
        assert_eq!(mentioned(text), (Vec::new(), Vec::new()));
    }

    #[test]
    fn rejects_unknown_teams() {
        let source = r#"
            teams = []
            [[drivers]]
            code = "VER"
            name = "Max Verstappen"
            team = "red_bull"
            aliases = []
        "#;
        assert_matches!(Aliases::parse(source), Err(AliasError::UnknownTeam { .. }));
    }

    #[test]
    fn rejects_an_alias_for_two_targets() {
        let source = r#"
            drivers = []
            [[teams]]
            id = "red_bull"
            name = "Red Bull"
            aliases = ["bulls"]
            [[teams]]
            id = "racing_bulls"
            name = "Racing Bulls"
            aliases = ["Bulls"]
        "#;
        assert_matches!(Aliases::parse(source), Err(AliasError::Ambiguous { .. }));
    }
}
