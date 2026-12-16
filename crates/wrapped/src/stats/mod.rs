mod championship;
mod links;
mod person;

pub use crate::stats::{
    championship::countback,
    links::LinkRow,
    person::{MessageRow, PersonTally},
};

use crate::{
    aliases::Aliases,
    livery,
    report::{
        DriverStats, GroupReport, LoudestMinute, PartsSupplier, PersonReport, PredictionResult,
        RoundCount, RoundSummary, Seat, Teammate, WrappedReport,
    },
    season::Season,
    stats::links::LinkTally,
};
use chrono::DateTime;
use guenther_f1::StandingRow;
use std::{
    cmp::Reverse,
    collections::{HashMap, HashSet},
    hash::Hash,
};

/// Minimums below which a stat is left out, so a handful of messages does
/// not produce a ranking or a favourite.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Thresholds {
    /// Messages in the season for the full Wrapped; fewer gets the Reserve
    /// Driver summary.
    pub messages: u32,
    /// Race weekends attended for the full Wrapped, or every completed round
    /// when fewer have been run.
    pub weekends: u32,
    /// Replies to or from one person to name them as teammate.
    pub replies: u32,
    /// Uses of one sticker or GIF to name it as the favourite.
    pub file_uses: u32,
}

impl Default for Thresholds {
    fn default() -> Self {
        Self {
            messages: 100,
            weekends: 3,
            replies: 5,
            file_uses: 3,
        }
    }
}

/// Accumulates a chat's season, one message at a time, into a
/// [`WrappedReport`].
#[derive(Debug)]
pub struct Tally<'a> {
    season: &'a Season,
    aliases: &'a Aliases,
    thresholds: Thresholds,
    people: HashMap<i64, PersonTally>,
    /// Messages per minute since the Unix epoch.
    minutes: HashMap<i64, u32>,
    /// Canonical link keys posted before the season started.
    prior_links: HashSet<String>,
    links: Vec<LinkRow>,
}

impl<'a> Tally<'a> {
    pub fn new(season: &'a Season, aliases: &'a Aliases, thresholds: Thresholds) -> Self {
        Self {
            season,
            aliases,
            thresholds,
            people: HashMap::new(),
            minutes: HashMap::new(),
            prior_links: HashSet::new(),
            links: Vec::new(),
        }
    }

    /// Record link keys seen before the season so later posts count as reposts.
    pub fn add_prior_link_keys(&mut self, keys: impl IntoIterator<Item = String>) {
        self.prior_links.extend(keys);
    }

    /// Count the chat's posted links. The first post of a key is a link of
    /// its sender; later posts are reposts of theirs. Links posted before the
    /// season only mark later posts as reposts.
    pub fn add_links(&mut self, links: impl IntoIterator<Item = LinkRow>) {
        self.links.extend(links);
    }

    /// The report, with each person's place in `predictions`, the chat's
    /// prediction standings for the season, leader first.
    pub fn finish(
        self,
        chat_id: i64,
        time_zone: &str,
        predictions: &[StandingRow],
    ) -> WrappedReport {
        let season = self.season;
        let completed: Vec<usize> = season
            .weekends
            .iter()
            .enumerate()
            .filter(|(_, weekend)| season.is_complete(weekend))
            .map(|(index, _)| index)
            .collect();
        let people = self.ranked_people();
        let eligible = self.eligible(&people, &completed);
        let replied_by = self.replied_by();
        let (person_links, link_economy) = self.link_tallies();
        let mut reports: Vec<PersonReport> = people
            .iter()
            .map(|&(user_id, person)| {
                let seat = if eligible.contains(&user_id) {
                    Seat::Race(Box::new(DriverStats {
                        kinds: person.kinds,
                        voice_seconds: person.voice_seconds,
                        grand_prix: self.grand_prix(person),
                        teammate: Teammate {
                            replies_to: self.top_partner(&person.replies_to),
                            replied_by: replied_by
                                .get(&user_id)
                                .and_then(|partners| self.top_partner(partners)),
                        },
                        top_sticker: self.top_file(&person.stickers),
                        top_gif: self.top_file(&person.gifs),
                        parts_supplier: person_links
                            .get(&user_id)
                            .map_or_else(PartsSupplier::default, LinkTally::parts_supplier),
                        predictions: prediction_result(user_id, predictions),
                        most_reacted: None,
                    }))
                } else {
                    Seat::Reserve
                };
                PersonReport {
                    user_id,
                    name: person.name.clone(),
                    messages: person.messages,
                    attendance: person::attendance(person, &completed),
                    driver: self.top_driver(person),
                    team: self.top_team(person),
                    livery: None,
                    seat,
                }
            })
            .collect();

        let round_messages = self.round_messages();
        let (busiest_round, quietest_round) =
            self.busiest_and_quietest(&completed, &round_messages);
        let group = GroupReport {
            messages: self
                .people
                .values()
                .fold(0_u32, |total, person| total.saturating_add(person.messages)),
            championship: self.championship(&completed, &people, &eligible),
            busiest_round,
            quietest_round,
            loudest_minute: self.loudest_minute(),
            links: link_economy,
        };
        livery::assign(
            &mut reports,
            &group.championship.standings,
            self.aliases.teams(),
        );
        WrappedReport {
            chat_id,
            season: season.year,
            time_zone: time_zone.to_owned(),
            start: season.start,
            end: season.end,
            generated_at: season.now,
            rounds: self.round_summaries(&round_messages),
            completed_rounds: count(completed.iter()),
            people: reports,
            group,
        }
    }

    /// Everyone's messages per weekend.
    fn round_messages(&self) -> Vec<u32> {
        (0..self.season.weekends.len())
            .map(|index| {
                self.people
                    .values()
                    .filter_map(|person| person.weekends.get(index))
                    .fold(0_u32, |total, tally| total.saturating_add(tally.messages))
            })
            .collect()
    }

    fn round_summaries(&self, round_messages: &[u32]) -> Vec<RoundSummary> {
        self.season
            .weekends
            .iter()
            .zip(round_messages)
            .map(|(weekend, &messages)| RoundSummary {
                round: weekend.round,
                name: weekend.name.clone(),
                weekend_start: weekend.start,
                weekend_end: weekend.end,
                completed: self.season.is_complete(weekend),
                messages,
            })
            .collect()
    }

    /// The completed rounds with the most and the fewest messages, the
    /// earlier round on a tie.
    fn busiest_and_quietest(
        &self,
        completed: &[usize],
        round_messages: &[u32],
    ) -> (Option<RoundCount>, Option<RoundCount>) {
        let to_round_count = |index: usize| {
            let weekend = self.season.weekends.get(index)?;
            Some(RoundCount {
                round: weekend.round,
                name: weekend.name.clone(),
                messages: round_messages.get(index).copied().unwrap_or(0),
            })
        };
        let messages_of = |index: usize| round_messages.get(index).copied().unwrap_or(0);
        // `max_by_key` keeps the last of equal elements and `min_by_key` the
        // first, so iterate in reverse for the maximum.
        let busiest = completed
            .iter()
            .copied()
            .rev()
            .filter(|&index| self.season.weekends.get(index).is_some())
            .max_by_key(|&index| messages_of(index))
            .and_then(to_round_count);
        let quietest = completed
            .iter()
            .copied()
            .filter(|&index| self.season.weekends.get(index).is_some())
            .min_by_key(|&index| messages_of(index))
            .and_then(to_round_count);
        (busiest, quietest)
    }

    fn loudest_minute(&self) -> Option<LoudestMinute> {
        let (&minute, &messages) = self
            .minutes
            .iter()
            .max_by_key(|&(&minute, &messages)| (messages, Reverse(minute)))?;
        let start = DateTime::from_timestamp(minute.saturating_mul(60), 0)?;
        let round = self
            .season
            .weekend_at(start)
            .and_then(|index| self.season.weekends.get(index))
            .map(|weekend| weekend.round);
        Some(LoudestMinute {
            start,
            messages,
            round,
        })
    }
}

fn prediction_result(user_id: i64, predictions: &[StandingRow]) -> Option<PredictionResult> {
    let (index, row) = predictions
        .iter()
        .enumerate()
        .find(|(_, row)| row.user_id == user_id)?;
    Some(PredictionResult {
        position: count(0..index).saturating_add(1),
        players: count(predictions.iter()),
        points: row.points,
        exact_hits: row.exact_hits,
        scored_races: row.scored_races,
    })
}

fn increment<K: Eq + Hash>(counts: &mut HashMap<K, u32>, key: K) {
    let count = counts.entry(key).or_insert(0);
    *count = count.saturating_add(1);
}

fn count<T>(items: impl Iterator<Item = T>) -> u32 {
    u32::try_from(items.count()).unwrap_or(u32::MAX)
}

#[cfg(test)]
pub mod test_helpers {
    use super::*;
    use crate::test_support::{message_row, race, utc};
    use claims::{assert_ok, assert_some};
    use guenther_chat_messages::ChatMessageKind;
    use jiff::tz::TimeZone;

    pub const ALICE: i64 = 1;
    pub const BOB: i64 = 2;
    pub const CARL: i64 = 3;
    /// A bot or opted-out user, whose messages the store leaves out.
    pub const GHOST: i64 = 99;

    pub const THRESHOLDS: Thresholds = Thresholds {
        messages: 3,
        weekends: 2,
        replies: 2,
        file_uses: 2,
    };

    /// Weekends 6-9, 13-16, and 20-23 March 2026 in UTC. The report is made
    /// during the third, so only the first two are complete.
    pub fn season() -> Season {
        let races = [
            race(1, "Australian Grand Prix", "2026-03-08T05:00:00Z"),
            race(2, "Chinese Grand Prix", "2026-03-15T07:00:00Z"),
            race(3, "Japanese Grand Prix", "2026-03-22T05:00:00Z"),
        ];
        assert_ok!(Season::new(
            2026,
            &races,
            &TimeZone::UTC,
            utc("2026-03-21T12:00:00Z")
        ))
    }

    pub fn aliases() -> Aliases {
        assert_ok!(Aliases::builtin())
    }

    pub fn name(sender_id: i64) -> &'static str {
        match sender_id {
            ALICE => "Alice",
            BOB => "Bob",
            CARL => "Carl",
            _ => "Ghost",
        }
    }

    pub fn text(sender_id: i64, at: &str, text: &str) -> MessageRow {
        message_row(sender_id, name(sender_id), at, text)
    }

    pub fn kind(sender_id: i64, at: &str, kind: ChatMessageKind) -> MessageRow {
        MessageRow {
            kind,
            text: None,
            ..text(sender_id, at, "")
        }
    }

    /// Alice and Bob each post on the first two weekends; Carl once.
    pub fn regulars() -> Vec<MessageRow> {
        vec![
            text(ALICE, "2026-03-06T10:00:00Z", "hi"),
            text(ALICE, "2026-03-13T10:00:00Z", "hi"),
            text(ALICE, "2026-03-13T10:01:00Z", "hi"),
            text(BOB, "2026-03-07T10:00:00Z", "hi"),
            text(BOB, "2026-03-14T10:00:00Z", "hi"),
            text(BOB, "2026-03-14T10:01:00Z", "hi"),
            text(CARL, "2026-03-07T11:00:00Z", "hi"),
        ]
    }

    pub fn compute(
        messages: impl IntoIterator<Item = MessageRow>,
        links: Vec<LinkRow>,
        predictions: &[StandingRow],
    ) -> WrappedReport {
        let season = season();
        let aliases = aliases();
        let mut tally = Tally::new(&season, &aliases, THRESHOLDS);
        for message in messages {
            tally.add_message(message);
        }
        tally.add_links(links);
        tally.finish(-100, "UTC", predictions)
    }

    pub fn person(report: &WrappedReport, user_id: i64) -> &PersonReport {
        assert_some!(report.person(user_id))
    }

    pub fn stats(report: &WrappedReport, user_id: i64) -> &DriverStats {
        let stats = match &person(report, user_id).seat {
            Seat::Race(stats) => Some(stats.as_ref()),
            Seat::Reserve => None,
        };
        assert_some!(stats)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        stats::test_helpers::{ALICE, BOB, CARL, compute, name, person, regulars, stats, text},
        test_support::utc,
    };
    use claims::assert_some;

    #[test]
    fn counts_only_messages_within_the_season() {
        let mut messages = regulars();
        messages.extend([
            text(ALICE, "2025-12-31T23:59:59Z", "last year"),
            text(ALICE, "2026-01-01T00:00:00Z", "new year"),
            text(ALICE, "2026-03-21T12:00:00Z", "after the report"),
        ]);
        let report = compute(messages, Vec::new(), &[]);

        assert_eq!(person(&report, ALICE).messages, 4);
        assert_eq!(report.start, utc("2026-01-01T00:00:00Z"));
        assert_eq!(report.end, utc("2026-03-21T12:00:00Z"));
    }

    #[test]
    fn rounds_count_weekend_messages_and_mark_completed_weekends() {
        let mut messages = regulars();
        messages.extend([
            // Thursday before the first weekend, and Monday after it.
            text(ALICE, "2026-03-05T23:59:59Z", "early"),
            text(ALICE, "2026-03-09T00:00:00Z", "late"),
            text(ALICE, "2026-03-20T09:00:00Z", "quali soon"),
        ]);
        let report = compute(messages, Vec::new(), &[]);

        let rounds: Vec<(u32, u32, bool)> = report
            .rounds
            .iter()
            .map(|round| (round.round, round.messages, round.completed))
            .collect();
        assert_eq!(rounds, [(1, 3, true), (2, 4, true), (3, 1, false)]);
        assert_eq!(report.completed_rounds, 2);
    }

    #[test]
    fn busiest_and_quietest_rounds_are_among_completed_weekends() {
        let mut messages = regulars();
        for second in 0..5 {
            messages.push(text(BOB, &format!("2026-03-20T12:00:0{second}Z"), "live"));
        }
        let report = compute(messages, Vec::new(), &[]);

        let busiest = assert_some!(report.group.busiest_round.clone());
        assert_eq!((busiest.round, busiest.messages), (2, 4));
        let quietest = assert_some!(report.group.quietest_round.as_ref());
        assert_eq!((quietest.round, quietest.messages), (1, 3));
    }

    #[test]
    fn the_loudest_minute_is_the_earliest_busiest_minute() {
        let mut messages = regulars();
        messages.extend([
            text(BOB, "2026-03-07T10:00:59Z", "same minute"),
            text(CARL, "2026-03-07T10:00:30Z", "same minute"),
            text(ALICE, "2026-02-01T10:00:00Z", "a"),
            text(ALICE, "2026-02-01T10:00:01Z", "b"),
            text(ALICE, "2026-02-01T10:00:02Z", "c"),
        ]);
        let report = compute(messages, Vec::new(), &[]);

        let loudest = assert_some!(report.group.loudest_minute.as_ref());
        assert_eq!(
            *loudest,
            LoudestMinute {
                start: utc("2026-02-01T10:00:00Z"),
                messages: 3,
                round: None,
            }
        );

        let tied = compute(regulars(), Vec::new(), &[]);
        let loudest = assert_some!(tied.group.loudest_minute.as_ref());
        assert_eq!(
            (loudest.start, loudest.round),
            (utc("2026-03-06T10:00:00Z"), Some(1))
        );
    }

    #[test]
    fn predictions_give_the_standings_position() {
        let row = |user_id, points| StandingRow {
            user_id,
            user_name: name(user_id).to_owned(),
            points,
            exact_hits: 1,
            scored_races: 2,
        };
        let report = compute(regulars(), Vec::new(), &[row(BOB, 12), row(ALICE, 7)]);

        assert_eq!(
            stats(&report, ALICE).predictions,
            Some(PredictionResult {
                position: 2,
                players: 2,
                points: 7,
                exact_hits: 1,
                scored_races: 2,
            })
        );
        assert_eq!(stats(&report, ALICE).most_reacted, None);
    }
}
