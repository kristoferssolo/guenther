use crate::{
    f1::{
        predictions::scoring::{PickRejection, Podium, SeasonStandings, check_lock},
        schedule::{UpcomingRace, format_offset, format_start},
    },
    utils::truncate_with_ellipsis,
};
use chrono::{DateTime, FixedOffset, Utc};
use std::fmt;

/// Longest player name rendered per line so chat standings stay compact
const MAX_PLAYER_NAME_CHARS: usize = 64;

/// Telegram allows 4096 UTF-16 code units per message; leave conservative headroom
const TELEGRAM_MESSAGE_BUDGET: usize = 3_800;

impl fmt::Display for SeasonStandings {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.standings.is_empty() {
            return write!(
                formatter,
                "🏆 F1 Predictions – {}\nNo scored races yet.",
                self.season
            );
        }

        let race_word = if self.scored_rounds == 1 {
            "race"
        } else {
            "races"
        };
        write!(
            formatter,
            "🏆 F1 Predictions – {} ({} {race_word})",
            self.season, self.scored_rounds
        )?;

        for (index, row) in self.standings.iter().enumerate() {
            let position = index.saturating_add(1);
            let name = truncate_with_ellipsis(&row.user_name, MAX_PLAYER_NAME_CHARS);
            write!(
                formatter,
                "\n{}{position}. {name} – {} pts",
                position_medal(position),
                row.points
            )?;
        }

        if let Some(last) = &self.last_race {
            write!(
                formatter,
                "\n\n🏁 Last scored: Round {} – {} ({})",
                last.round, last.race_name, last.result
            )?;
            for pick in &last.picks {
                let name = truncate_with_ellipsis(&pick.user_name, MAX_PLAYER_NAME_CHARS);
                write!(
                    formatter,
                    "\n{name}: {} – {} pts",
                    pick.pick, pick.score.points
                )?;
            }
        }

        Ok(())
    }
}

const fn position_medal(position: usize) -> &'static str {
    match position {
        1 => "🥇 ",
        2 => "🥈 ",
        3 => "🥉 ",
        _ => "",
    }
}

/// Format a lock timestamp in the configured UTC offset
pub fn format_lock_time(lock_at: DateTime<Utc>, offset: FixedOffset) -> String {
    format!(
        "{} (UTC{})",
        format_start(lock_at, offset),
        format_offset(offset)
    )
}

/// Format a user-facing rejection message for `/predict`
pub fn format_rejection(
    rejection: &PickRejection,
    race: Option<&UpcomingRace>,
    offset: FixedOffset,
) -> String {
    match rejection {
        PickRejection::Usage => {
            "Usage: /predict <P1> <P2> <P3> (for example, /predict VER NOR LEC)".to_owned()
        }
        PickRejection::DuplicateDriver(code) => {
            format!("Duplicate driver: {code}. Pick three different drivers.")
        }
        PickRejection::UnknownDriver(code) => {
            format!("Unknown driver code: {code}. Use current season 3-letter driver codes.")
        }
        PickRejection::Locked { lock_at } => {
            let formatted = format_lock_time(*lock_at, offset);
            race.map_or_else(
                || format!("Predictions locked at {formatted}."),
                |race| {
                    format!(
                        "Predictions for Round {} – {} locked at {formatted}.",
                        race.round, race.name
                    )
                },
            )
        }
    }
}

/// Format the caller's current pick status for `/predict` with no arguments
pub fn format_current_pick(
    race: &UpcomingRace,
    pick: Option<&Podium>,
    now: DateTime<Utc>,
    offset: FixedOffset,
) -> String {
    let lock_time = format_lock_time(race.start, offset);
    let locked = check_lock(now, race.start).is_err();
    let lock_line = if locked {
        format!("🔒 Locked: {lock_time}")
    } else {
        format!("🔒 Locks: {lock_time}")
    };

    match pick {
        Some(podium) => format!(
            "🏁 Round {} – {}\nYour pick: {podium}\n{lock_line}",
            race.round, race.name
        ),
        None if locked => format!(
            "🏁 Round {} – {}\nNo pick set.\n{lock_line}",
            race.round, race.name
        ),
        None => format!(
            "🏁 Round {} – {}\nNo pick set.\n{lock_line}\nUse /predict VER NOR LEC to set your podium.",
            race.round, race.name
        ),
    }
}

/// Format confirmation after saving or replacing a podium pick
pub fn format_saved_pick(
    race: &UpcomingRace,
    pick: &Podium,
    replaced: bool,
    offset: FixedOffset,
) -> String {
    let verb = if replaced { "Updated" } else { "Saved" };
    format!(
        "🏁 Round {} – {}\n{verb} your pick: {pick}\n🔒 Locks: {}",
        race.round,
        race.name,
        format_lock_time(race.start, offset)
    )
}

/// Split a multi-line reply on line boundaries so every chunk fits Telegram's limit
pub fn split_message(text: &str) -> Vec<String> {
    split_message_with_budget(text, TELEGRAM_MESSAGE_BUDGET)
}

fn split_message_with_budget(text: &str, max_units: usize) -> Vec<String> {
    let mut chunks = Vec::new();
    let mut current = String::new();
    let mut current_units = 0usize;

    for line in text.split('\n') {
        if current.is_empty() && line.is_empty() {
            continue;
        }
        let line_units = line.encode_utf16().count();
        let added_units = if current.is_empty() {
            line_units
        } else {
            line_units.saturating_add(1)
        };

        if !current.is_empty() && current_units.saturating_add(added_units) > max_units {
            let trimmed = current.trim_end_matches('\n').to_owned();
            if !trimmed.is_empty() {
                chunks.push(trimmed);
            }
            current.clear();
            current_units = 0;
            if line.is_empty() {
                continue;
            }
        }

        if !current.is_empty() {
            current.push('\n');
            current_units = current_units.saturating_add(1);
        }
        current.push_str(line);
        current_units = current_units.saturating_add(line_units);
    }

    let trimmed = current.trim_end_matches('\n').to_owned();
    if !trimmed.is_empty() || chunks.is_empty() {
        chunks.push(trimmed);
    }

    chunks
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::f1::predictions::scoring::{ScoredRecord, build_standings};
    use claims::{assert_ok, assert_some};

    fn podium(p1: &str, p2: &str, p3: &str) -> Podium {
        assert_ok!(Podium::new(p1, p2, p3))
    }

    fn utc(rfc3339: &str) -> DateTime<Utc> {
        assert_ok!(DateTime::parse_from_rfc3339(rfc3339)).with_timezone(&Utc)
    }

    #[test]
    fn format_locked_rejection_includes_race_and_lock_time() {
        let offset = assert_some!(FixedOffset::east_opt(3 * 3_600));
        let lock = utc("2026-06-28T13:00:00Z");
        let race = UpcomingRace {
            season: 2026,
            round: 10,
            name: "Austrian Grand Prix".to_owned(),
            start: lock,
        };

        let message = format_rejection(
            &PickRejection::Locked { lock_at: lock },
            Some(&race),
            offset,
        );

        assert_eq!(
            message,
            "Predictions for Round 10 – Austrian Grand Prix locked at Sun, 28 Jun 16:00 (UTC+3)."
        );
    }

    #[test]
    fn formats_standings_with_medals_and_last_scored_race() {
        let records = vec![
            ScoredRecord {
                round: 1,
                race_name: "Australian Grand Prix".to_owned(),
                user_id: 1,
                user_name: "Al".to_owned(),
                pick: podium("VER", "NOR", "LEC"),
                result: podium("VER", "PIA", "RUS"),
            },
            ScoredRecord {
                round: 1,
                race_name: "Australian Grand Prix".to_owned(),
                user_id: 2,
                user_name: "Bob".to_owned(),
                pick: podium("PIA", "RUS", "VER"),
                result: podium("VER", "PIA", "RUS"),
            },
            ScoredRecord {
                round: 2,
                race_name: "Chinese Grand Prix".to_owned(),
                user_id: 1,
                user_name: "Alice".to_owned(),
                pick: podium("NOR", "VER", "LEC"),
                result: podium("NOR", "VER", "LEC"),
            },
            ScoredRecord {
                round: 2,
                race_name: "Chinese Grand Prix".to_owned(),
                user_id: 2,
                user_name: "Bob".to_owned(),
                pick: podium("NOR", "LEC", "VER"),
                result: podium("NOR", "VER", "LEC"),
            },
        ];

        let standings = build_standings(2026, &records);

        assert_eq!(
            standings.to_string(),
            "🏆 F1 Predictions – 2026 (2 races)\n\
             🥇 1. Alice – 12 pts\n\
             🥈 2. Bob – 8 pts\n\
             \n\
             🏁 Last scored: Round 2 – Chinese Grand Prix (NOR VER LEC)\n\
             Alice: NOR VER LEC – 9 pts\n\
             Bob: NOR LEC VER – 5 pts"
        );
    }

    #[test]
    fn formats_empty_standings() {
        let standings = build_standings(2026, &[]);

        assert_eq!(
            standings.to_string(),
            "🏆 F1 Predictions – 2026\nNo scored races yet."
        );
    }

    #[test]
    fn split_message_chunks_large_standings_within_telegram_limit() {
        let result = podium("VER", "NOR", "LEC");
        let records: Vec<ScoredRecord> = (1_i64..=40)
            .map(|id| ScoredRecord {
                round: 1,
                race_name: "Australian Grand Prix".to_owned(),
                user_id: id,
                user_name: format!("Player {id:02} {}", "X".repeat(30)),
                pick: podium("VER", "NOR", "LEC"),
                result: result.clone(),
            })
            .collect();

        let rendered = build_standings(2026, &records).to_string();
        assert!(rendered.encode_utf16().count() > 4_096);

        let chunks = split_message(&rendered);
        assert!(chunks.len() > 1);
        for chunk in &chunks {
            assert!(chunk.encode_utf16().count() <= TELEGRAM_MESSAGE_BUDGET);
            assert!(!chunk.starts_with('\n'));
            assert!(!chunk.ends_with('\n'));
        }
        for id in 1..=40 {
            let needle = format!("Player {id:02}");
            assert!(chunks.iter().any(|chunk| chunk.contains(&needle)));
        }
    }
}
