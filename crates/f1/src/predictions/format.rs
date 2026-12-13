use crate::{
    position_medal,
    predictions::scoring::{PickRejection, Podium, SeasonStandings, check_lock},
    schedule::{ScheduledRace, format_offset, format_start},
};
use chrono::{DateTime, FixedOffset, Utc};
use guenther_core::utils::truncate_with_ellipsis;
use std::fmt;

/// Longest player name rendered per line so chat standings stay compact
const MAX_PLAYER_NAME_CHARS: usize = 64;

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
    race: Option<&ScheduledRace>,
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
    race: &ScheduledRace,
    pick: Option<&Podium>,
    now: DateTime<Utc>,
    offset: FixedOffset,
) -> String {
    let lock_time = format_lock_time(race.start, offset);
    let locked = check_lock(now, race.start).is_err();
    let lock_label = if locked { "Locked" } else { "Locks" };
    let pick_line = pick.map_or_else(|| "No pick set.".to_owned(), |p| format!("Your pick: {p}"));
    let hint = if pick.is_none() && !locked {
        "\nUse /predict VER NOR LEC to set your podium."
    } else {
        ""
    };
    format!(
        "🏁 Round {} – {}\n{pick_line}\n🔒 {lock_label}: {lock_time}{hint}",
        race.round, race.name
    )
}

/// Format confirmation after saving or replacing a podium pick
pub fn format_saved_pick(
    race: &ScheduledRace,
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::predictions::scoring::{ScoredRecord, build_standings};
    use claims::assert_ok;
    use guenther_core::utils::{TELEGRAM_MESSAGE_BUDGET, split_message};

    fn podium(p1: &str, p2: &str, p3: &str) -> Podium {
        assert_ok!(Podium::new(p1, p2, p3))
    }

    fn record(
        round: u32,
        race_name: &str,
        user_id: i64,
        user_name: &str,
        pick: [&str; 3],
        result: [&str; 3],
    ) -> ScoredRecord {
        ScoredRecord {
            round,
            race_name: race_name.to_owned(),
            user_id,
            user_name: user_name.to_owned(),
            pick: podium(pick[0], pick[1], pick[2]),
            result: podium(result[0], result[1], result[2]),
        }
    }

    #[test]
    fn formats_standings_with_medals_and_last_scored_race() {
        let aus = ["VER", "PIA", "RUS"];
        let chn = ["NOR", "VER", "LEC"];
        let records = vec![
            record(
                1,
                "Australian Grand Prix",
                1,
                "Al",
                ["VER", "NOR", "LEC"],
                aus,
            ),
            record(
                1,
                "Australian Grand Prix",
                2,
                "Bob",
                ["PIA", "RUS", "VER"],
                aus,
            ),
            record(
                2,
                "Chinese Grand Prix",
                1,
                "Alice",
                ["NOR", "VER", "LEC"],
                chn,
            ),
            record(
                2,
                "Chinese Grand Prix",
                2,
                "Bob",
                ["NOR", "LEC", "VER"],
                chn,
            ),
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
