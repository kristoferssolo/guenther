use chrono::{DateTime, Utc};
use std::{
    cmp::Reverse,
    collections::{BTreeSet, HashMap, HashSet},
    fmt,
};

/// Points awarded for predicting a driver in the exact podium position
pub const EXACT_POSITION_POINTS: u32 = 3;

/// Points awarded for predicting a driver who finishes on the podium in another slot
pub const PODIUM_POSITION_POINTS: u32 = 1;

/// Validated top-three podium of distinct uppercase driver codes
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Podium {
    drivers: [String; 3],
}

impl Podium {
    /// Construct a podium from three driver codes, normalizing case and rejecting duplicates
    ///
    /// # Errors
    ///
    /// Returns [`PickRejection::Usage`] if any code is empty or
    /// [`PickRejection::DuplicateDriver`] if any driver appears more than once.
    pub fn new(p1: &str, p2: &str, p3: &str) -> Result<Self, PickRejection> {
        let p1 = p1.trim().to_ascii_uppercase();
        let p2 = p2.trim().to_ascii_uppercase();
        let p3 = p3.trim().to_ascii_uppercase();

        if p1.is_empty() || p2.is_empty() || p3.is_empty() {
            return Err(PickRejection::Usage);
        }
        if p1 == p2 || p1 == p3 {
            return Err(PickRejection::DuplicateDriver(p1));
        }
        if p2 == p3 {
            return Err(PickRejection::DuplicateDriver(p2));
        }

        Ok(Self {
            drivers: [p1, p2, p3],
        })
    }

    pub const fn as_array(&self) -> [&str; 3] {
        let [p1, p2, p3] = &self.drivers;
        [p1.as_str(), p2.as_str(), p3.as_str()]
    }
}

impl fmt::Display for Podium {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let [p1, p2, p3] = self.as_array();
        write!(formatter, "{p1} {p2} {p3}")
    }
}

/// User-facing reason a prediction was rejected
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PickRejection {
    Usage,
    DuplicateDriver(String),
    UnknownDriver(String),
    Locked { lock_at: DateTime<Utc> },
}

/// Parse `/predict` arguments into three distinct uppercase driver codes
///
/// # Errors
///
/// Returns [`PickRejection::Usage`] unless exactly three whitespace-separated codes are
/// given, or [`PickRejection::DuplicateDriver`] if any driver is repeated.
pub fn parse_pick(input: &str) -> Result<Podium, PickRejection> {
    let mut parts = input.split_whitespace();
    let (Some(p1), Some(p2), Some(p3), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(PickRejection::Usage);
    };

    Podium::new(p1, p2, p3)
}

/// Check that the race prediction window has not yet locked
///
/// Picks lock at the scheduled race start time (`now >= lock_at`).
///
/// # Errors
///
/// Returns [`PickRejection::Locked`] when `now` is at or after `lock_at`.
pub fn check_lock(now: DateTime<Utc>, lock_at: DateTime<Utc>) -> Result<(), PickRejection> {
    if now >= lock_at {
        return Err(PickRejection::Locked { lock_at });
    }
    Ok(())
}

/// Verify every driver in `podium` appears in the current season's driver codes
///
/// # Errors
///
/// Returns [`PickRejection::UnknownDriver`] for the first driver code not in `valid_drivers`.
pub fn validate_drivers(
    podium: &Podium,
    valid_drivers: &HashSet<String>,
) -> Result<(), PickRejection> {
    for code in podium.as_array() {
        if !valid_drivers.contains(code) {
            return Err(PickRejection::UnknownDriver(code.to_owned()));
        }
    }
    Ok(())
}

/// Points earned by one podium pick against the official result
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PickScore {
    pub points: u32,
    pub exact: u32,
}

/// Score a predicted podium against the official podium
///
/// Awards 3 points for a driver in the exact position and 1 point for a driver
/// on the podium in a different position.
pub fn score_podium(pick: &Podium, actual: &Podium) -> PickScore {
    let picked = pick.as_array();
    let official = actual.as_array();
    let mut score = PickScore::default();

    for (pick_driver, official_driver) in picked.into_iter().zip(official) {
        if pick_driver == official_driver {
            score.points = score.points.saturating_add(EXACT_POSITION_POINTS);
            score.exact = score.exact.saturating_add(1);
        } else if official.contains(&pick_driver) {
            score.points = score.points.saturating_add(PODIUM_POSITION_POINTS);
        }
    }

    score
}

/// One stored prediction paired with its official race result
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScoredRecord {
    pub round: u32,
    pub race_name: String,
    pub user_id: i64,
    pub user_name: String,
    pub pick: Podium,
    pub result: Podium,
}

/// One player's cumulative season score in a chat
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StandingRow {
    pub user_id: i64,
    pub user_name: String,
    pub points: u32,
    pub exact_hits: u32,
    pub scored_races: u32,
}

/// One player's pick and points for the most recently scored race
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RacePickScore {
    pub user_id: i64,
    pub user_name: String,
    pub pick: Podium,
    pub score: PickScore,
}

/// Breakdown of the latest scored race in a chat's season
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LastScoredRace {
    pub round: u32,
    pub race_name: String,
    pub result: Podium,
    pub picks: Vec<RacePickScore>,
}

/// Season standings and last scored race for one chat
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeasonStandings {
    pub season: u32,
    pub scored_rounds: usize,
    pub standings: Vec<StandingRow>,
    pub last_race: Option<LastScoredRace>,
}

/// Aggregate scored predictions into ranked season rows without last-race details.
pub fn build_season_rows(records: &[ScoredRecord]) -> Vec<StandingRow> {
    let (_, standings) = accumulate_standings(records);
    standings
}

/// Aggregate scored predictions into season standings and the last scored race
///
/// Expects `records` ordered chronologically so each player's latest display name
/// wins when their name changes across rounds.
pub fn build_standings(season: u32, records: &[ScoredRecord]) -> SeasonStandings {
    let (rounds, standings) = accumulate_standings(records);

    let last_race = rounds.iter().next_back().copied().and_then(|last_round| {
        let mut race_meta: Option<(&str, &Podium)> = None;
        let mut picks = Vec::new();
        for record in records {
            if record.round != last_round {
                continue;
            }
            race_meta.get_or_insert((record.race_name.as_str(), &record.result));
            picks.push(RacePickScore {
                user_id: record.user_id,
                user_name: record.user_name.clone(),
                pick: record.pick.clone(),
                score: score_podium(&record.pick, &record.result),
            });
        }
        let (race_name, result) = race_meta?;
        picks.sort_by_cached_key(|pick| {
            rank_key(
                pick.score.points,
                pick.score.exact,
                &pick.user_name,
                pick.user_id,
            )
        });
        Some(LastScoredRace {
            round: last_round,
            race_name: race_name.to_owned(),
            result: result.clone(),
            picks,
        })
    });

    SeasonStandings {
        season,
        scored_rounds: rounds.len(),
        standings,
        last_race,
    }
}

fn accumulate_standings(records: &[ScoredRecord]) -> (BTreeSet<u32>, Vec<StandingRow>) {
    let mut rounds = BTreeSet::new();
    let mut totals: HashMap<i64, StandingRow> = HashMap::new();

    for record in records {
        rounds.insert(record.round);
        let score = score_podium(&record.pick, &record.result);
        let entry = totals.entry(record.user_id).or_insert_with(|| StandingRow {
            user_id: record.user_id,
            user_name: record.user_name.clone(),
            points: 0,
            exact_hits: 0,
            scored_races: 0,
        });
        entry.user_name.clone_from(&record.user_name);
        entry.points = entry.points.saturating_add(score.points);
        entry.exact_hits = entry.exact_hits.saturating_add(score.exact);
        entry.scored_races = entry.scored_races.saturating_add(1);
    }

    let mut standings: Vec<StandingRow> = totals.into_values().collect();
    standings.sort_by_cached_key(|row| {
        rank_key(row.points, row.exact_hits, &row.user_name, row.user_id)
    });
    (rounds, standings)
}

/// Orders players by points, then exact hits, then name
fn rank_key(
    points: u32,
    exact: u32,
    name: &str,
    user_id: i64,
) -> (Reverse<u32>, Reverse<u32>, String, i64) {
    (
        Reverse(points),
        Reverse(exact),
        name.to_lowercase(),
        user_id,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use claims::{assert_err_eq, assert_ok, assert_ok_eq};

    fn podium(p1: &str, p2: &str, p3: &str) -> Podium {
        assert_ok!(Podium::new(p1, p2, p3))
    }

    fn drivers(codes: &[&str]) -> HashSet<String> {
        codes.iter().map(|code| (*code).to_owned()).collect()
    }

    fn utc(rfc3339: &str) -> DateTime<Utc> {
        assert_ok!(DateTime::parse_from_rfc3339(rfc3339)).with_timezone(&Utc)
    }

    #[test]
    fn scores_exact_podium_mixed_and_zero_matches() {
        let actual = podium("VER", "NOR", "LEC");
        for ([p1, p2, p3], points, exact) in [
            (["VER", "NOR", "LEC"], 9, 3),
            (["VER", "LEC", "NOR"], 5, 1),
            (["NOR", "LEC", "VER"], 3, 0),
            (["PIA", "VER", "RUS"], 1, 0),
            (["VER", "PIA", "RUS"], 3, 1),
            (["PIA", "RUS", "HAM"], 0, 0),
        ] {
            assert_eq!(
                score_podium(&podium(p1, p2, p3), &actual),
                PickScore { points, exact }
            );
        }
    }

    #[test]
    fn parse_pick_normalizes_case_and_rejects_wrong_arity() {
        assert_ok_eq!(parse_pick("  ver   nor lec "), podium("VER", "NOR", "LEC"));
        assert_err_eq!(parse_pick("VER NOR"), PickRejection::Usage);
        assert_err_eq!(parse_pick("VER NOR LEC PIA"), PickRejection::Usage);
        assert_err_eq!(parse_pick(""), PickRejection::Usage);
    }

    #[test]
    fn parse_pick_rejects_duplicate_drivers_case_insensitively() {
        assert_err_eq!(
            parse_pick("ver VER nor"),
            PickRejection::DuplicateDriver("VER".to_owned())
        );
        assert_err_eq!(
            parse_pick("VER NOR ver"),
            PickRejection::DuplicateDriver("VER".to_owned())
        );
        assert_err_eq!(
            parse_pick("VER NOR nor"),
            PickRejection::DuplicateDriver("NOR".to_owned())
        );
    }

    #[test]
    fn rejects_unknown_driver_codes() {
        let valid = drivers(&["VER", "NOR", "LEC"]);

        assert_ok!(validate_drivers(&podium("VER", "NOR", "LEC"), &valid));
        assert_err_eq!(
            validate_drivers(&podium("VER", "NOR", "XYZ"), &valid),
            PickRejection::UnknownDriver("XYZ".to_owned())
        );
    }

    #[test]
    fn picks_lock_at_the_race_start() {
        let lock_at = utc("2026-06-28T13:00:00Z");

        assert_ok!(check_lock(utc("2026-06-28T12:59:59Z"), lock_at));
        for now in [lock_at, utc("2026-06-28T13:05:00Z")] {
            assert_err_eq!(check_lock(now, lock_at), PickRejection::Locked { lock_at });
        }
    }

    #[test]
    fn build_standings_breaks_point_ties_by_exact_hits() {
        let result = podium("VER", "PIA", "RUS");
        let records = vec![
            ScoredRecord {
                round: 1,
                race_name: "Australian Grand Prix".to_owned(),
                user_id: 2,
                user_name: "Alice".to_owned(),
                pick: podium("PIA", "RUS", "VER"),
                result: result.clone(),
            },
            ScoredRecord {
                round: 1,
                race_name: "Australian Grand Prix".to_owned(),
                user_id: 1,
                user_name: "Bob".to_owned(),
                pick: podium("VER", "NOR", "LEC"),
                result,
            },
        ];

        let standings = build_standings(2026, &records);

        assert_eq!(
            standings
                .standings
                .iter()
                .map(|row| (row.user_name.as_str(), row.points, row.exact_hits))
                .collect::<Vec<_>>(),
            vec![("Bob", 3, 1), ("Alice", 3, 0)]
        );
    }
}
