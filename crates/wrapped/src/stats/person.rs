use crate::{
    report::{Attendance, KindCounts, Mention, ReplyPartner, RoundCount, TopFile},
    stats::{Tally, count, increment},
};
use chrono::{DateTime, Utc};
use guenther_chat_messages::ChatMessageKind;
use std::{
    cmp::Reverse,
    collections::{HashMap, HashSet, hash_map::Entry},
};

/// One stored chat message, as Wrapped reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageRow {
    pub sender_id: i64,
    pub sender_name: String,
    pub created_at: DateTime<Utc>,
    pub kind: ChatMessageKind,
    pub text: Option<String>,
    pub reply_to_sender_id: Option<i64>,
    pub duration_secs: Option<u32>,
    pub file_unique_id: Option<String>,
    pub file_id: Option<String>,
    /// Hash of the file's contents, from an import that read it
    pub file_hash: Option<String>,
    pub sticker_emoji: Option<String>,
    pub sticker_set_name: Option<String>,
}

#[derive(Debug)]
pub struct PersonTally {
    pub(super) name: String,
    name_at: DateTime<Utc>,
    pub(super) messages: u32,
    pub(super) kinds: KindCounts,
    pub(super) voice_seconds: u32,
    /// Messages and the latest message time, per weekend.
    pub(super) weekends: Vec<WeekendTally>,
    pub(super) replies_to: HashMap<i64, u32>,
    /// Keyed by content hash when known, otherwise by `file_unique_id`
    pub(super) stickers: HashMap<String, FileTally>,
    pub(super) gifs: HashMap<String, FileTally>,
    drivers: Vec<u32>,
    teams: Vec<u32>,
}

#[derive(Debug, Clone, Copy, Default)]
pub(super) struct WeekendTally {
    pub(super) messages: u32,
    pub(super) latest: Option<DateTime<Utc>>,
}

#[derive(Debug)]
pub(super) struct FileTally {
    uses: u32,
    latest: DateTime<Utc>,
    /// Whether the key is a content hash
    stored: bool,
    file_id: Option<String>,
    sticker_emoji: Option<String>,
    sticker_set_name: Option<String>,
}

impl Tally<'_> {
    /// Count `message`, unless it was sent outside the season. The caller
    /// leaves out bots and opted-out users.
    pub fn add_message(&mut self, message: MessageRow) {
        if !self.season.contains(message.created_at) {
            return;
        }
        let weekend_count = self.season.weekends.len();
        let weekend = self.season.weekend_at(message.created_at);
        let minute = message.created_at.timestamp().div_euclid(60);
        increment(&mut self.minutes, minute);

        let person = match self.people.entry(message.sender_id) {
            Entry::Occupied(entry) => {
                let person = entry.into_mut();
                if message.created_at >= person.name_at {
                    person.name_at = message.created_at;
                    person.name = message.sender_name;
                }
                person
            }
            Entry::Vacant(entry) => entry.insert(PersonTally {
                name: message.sender_name,
                name_at: message.created_at,
                messages: 0,
                kinds: KindCounts::default(),
                voice_seconds: 0,
                weekends: vec![WeekendTally::default(); weekend_count],
                replies_to: HashMap::new(),
                stickers: HashMap::new(),
                gifs: HashMap::new(),
                drivers: vec![0; self.aliases.drivers().len()],
                teams: vec![0; self.aliases.teams().len()],
            }),
        };
        person.messages = person.messages.saturating_add(1);
        count_kind(&mut person.kinds, message.kind);
        if message.kind == ChatMessageKind::Voice {
            let seconds = message.duration_secs.unwrap_or(0);
            person.voice_seconds = person.voice_seconds.saturating_add(seconds);
        }
        if let Some(tally) = weekend.and_then(|index| person.weekends.get_mut(index)) {
            tally.messages = tally.messages.saturating_add(1);
            tally.latest = tally.latest.max(Some(message.created_at));
        }
        if let Some(partner) = message
            .reply_to_sender_id
            .filter(|&partner| partner != message.sender_id)
        {
            increment(&mut person.replies_to, partner);
        }
        let files = match message.kind {
            ChatMessageKind::Sticker => Some(&mut person.stickers),
            ChatMessageKind::Animation => Some(&mut person.gifs),
            _ => None,
        };
        let stored = message.file_hash.is_some();
        // Imported rows have only the hash; live rows the export also
        // covered have both, and join the imported uses.
        let key = message.file_hash.or(message.file_unique_id);
        if let (Some(files), Some(key)) = (files, key) {
            count_file(
                files,
                key,
                stored,
                message.created_at,
                message.file_id,
                message.sticker_emoji,
                message.sticker_set_name,
            );
        }
        if let Some(text) = message.text.as_deref() {
            self.aliases
                .count_mentions(text, &mut person.drivers, &mut person.teams);
        }
    }

    /// People with the most messages first.
    pub(super) fn ranked_people(&self) -> Vec<(i64, &PersonTally)> {
        let mut people: Vec<(i64, &PersonTally)> = self
            .people
            .iter()
            .map(|(&user_id, person)| (user_id, person))
            .collect();
        people.sort_by(|(left_id, left), (right_id, right)| {
            right
                .messages
                .cmp(&left.messages)
                .then_with(|| left.name.cmp(&right.name))
                .then_with(|| left_id.cmp(right_id))
        });
        people
    }

    /// People above the activity thresholds.
    pub(super) fn eligible(
        &self,
        people: &[(i64, &PersonTally)],
        completed: &[usize],
    ) -> HashSet<i64> {
        let required_weekends = self.thresholds.weekends.min(count(completed.iter()));
        people
            .iter()
            .filter(|(_, person)| {
                person.messages >= self.thresholds.messages
                    && attendance(person, completed).weekends >= required_weekends
            })
            .map(|(user_id, _)| *user_id)
            .collect()
    }

    pub(super) fn top_driver(&self, person: &PersonTally) -> Option<Mention> {
        let (driver, messages) = top_indexed(&person.drivers)?;
        let driver = self.aliases.drivers().get(driver)?;
        Some(Mention {
            id: driver.code.clone(),
            name: driver.name.clone(),
            messages,
        })
    }

    pub(super) fn top_team(&self, person: &PersonTally) -> Option<Mention> {
        let (team, messages) = top_indexed(&person.teams)?;
        let team = self.aliases.teams().get(team)?;
        Some(Mention {
            id: team.id.clone(),
            name: team.name.clone(),
            messages,
        })
    }

    /// For each person, how often each other person replies to them.
    pub(super) fn replied_by(&self) -> HashMap<i64, HashMap<i64, u32>> {
        let mut replied_by: HashMap<i64, HashMap<i64, u32>> = HashMap::new();
        for (&sender, person) in &self.people {
            for (&partner, &replies) in &person.replies_to {
                let count = replied_by
                    .entry(partner)
                    .or_default()
                    .entry(sender)
                    .or_insert(0);
                *count = count.saturating_add(replies);
            }
        }
        replied_by
    }

    /// The person with the most replies, if they reach the threshold. Only
    /// people in the report count, which leaves out bots and opted-out users.
    pub(super) fn top_partner(&self, partners: &HashMap<i64, u32>) -> Option<ReplyPartner> {
        let (&user_id, &replies) = partners
            .iter()
            .filter(|(partner, _)| self.people.contains_key(partner))
            .max_by_key(|&(&partner, &replies)| (replies, Reverse(partner)))?;
        let person = self.people.get(&user_id)?;
        (replies >= self.thresholds.replies).then(|| ReplyPartner {
            user_id,
            name: person.name.clone(),
            replies,
        })
    }

    pub(super) fn top_file(&self, files: &HashMap<String, FileTally>) -> Option<TopFile> {
        let (unique_id, file) = files.iter().max_by(|(left_id, left), (right_id, right)| {
            left.uses
                .cmp(&right.uses)
                .then_with(|| left.latest.cmp(&right.latest))
                .then_with(|| right_id.cmp(left_id))
        })?;
        (file.uses >= self.thresholds.file_uses).then(|| TopFile {
            id: unique_id.clone(),
            file_id: file.file_id.clone(),
            stored: file.stored,
            sticker_emoji: file.sticker_emoji.clone(),
            sticker_set_name: file.sticker_set_name.clone(),
            uses: file.uses,
        })
    }

    /// The person's weekend with the most messages, the earliest on a tie.
    pub(super) fn grand_prix(&self, person: &PersonTally) -> Option<RoundCount> {
        let (weekend, tally) = self
            .season
            .weekends
            .iter()
            .zip(&person.weekends)
            .rev()
            .max_by_key(|(_, tally)| tally.messages)?;
        (tally.messages > 0).then(|| RoundCount {
            round: weekend.round,
            name: weekend.name.clone(),
            messages: tally.messages,
        })
    }
}

/// Completed weekends with at least one message from `person`.
pub(super) fn attendance(person: &PersonTally, completed: &[usize]) -> Attendance {
    Attendance {
        weekends: count(
            completed
                .iter()
                .filter_map(|&index| person.weekends.get(index))
                .filter(|tally| tally.messages > 0),
        ),
        rounds: count(completed.iter()),
    }
}

const fn count_kind(kinds: &mut KindCounts, kind: ChatMessageKind) {
    let counter = match kind {
        ChatMessageKind::Text => &mut kinds.text,
        ChatMessageKind::Photo => &mut kinds.photos,
        ChatMessageKind::Video => &mut kinds.videos,
        ChatMessageKind::Animation => &mut kinds.gifs,
        ChatMessageKind::Sticker => &mut kinds.stickers,
        ChatMessageKind::Voice => &mut kinds.voice,
        ChatMessageKind::VideoNote => &mut kinds.video_notes,
        ChatMessageKind::Audio
        | ChatMessageKind::Document
        | ChatMessageKind::Poll
        | ChatMessageKind::Other => &mut kinds.other,
    };
    *counter = counter.saturating_add(1);
}

/// Count a use of the file `key`, which is a content hash when `stored`
fn count_file(
    files: &mut HashMap<String, FileTally>,
    key: String,
    stored: bool,
    at: DateTime<Utc>,
    file_id: Option<String>,
    sticker_emoji: Option<String>,
    sticker_set_name: Option<String>,
) {
    let file = files.entry(key).or_insert_with(|| FileTally {
        uses: 0,
        latest: at,
        stored,
        file_id: None,
        sticker_emoji: None,
        sticker_set_name: None,
    });
    file.uses = file.uses.saturating_add(1);
    if at >= file.latest {
        file.latest = at;
        file.file_id = file_id.or_else(|| file.file_id.take());
        file.sticker_emoji = sticker_emoji.or_else(|| file.sticker_emoji.take());
        file.sticker_set_name = sticker_set_name.or_else(|| file.sticker_set_name.take());
    }
}

/// The index with the highest non-zero count; the lowest index on a tie, which
/// for drivers and teams is the first in the alias file.
fn top_indexed(counts: &[u32]) -> Option<(usize, u32)> {
    counts
        .iter()
        .enumerate()
        .filter(|&(_, &count)| count > 0)
        .max_by_key(|&(index, &count)| (count, Reverse(index)))
        .map(|(index, &count)| (index, count))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        report::Seat,
        season::Season,
        stats::test_helpers::{
            ALICE, BOB, CARL, GHOST, THRESHOLDS, aliases, compute, kind, person, regulars, stats,
            text,
        },
        test_support::utc,
    };
    use claims::{assert_ok, assert_some};
    use jiff::tz::TimeZone;

    fn reply(sender_id: i64, at: &str, to: i64) -> MessageRow {
        MessageRow {
            reply_to_sender_id: Some(to),
            ..text(sender_id, at, "re")
        }
    }

    fn sticker(sender_id: i64, at: &str, unique_id: &str, file_id: &str) -> MessageRow {
        MessageRow {
            file_unique_id: Some(unique_id.to_owned()),
            file_id: Some(file_id.to_owned()),
            sticker_emoji: Some("😂".to_owned()),
            sticker_set_name: Some("Memes".to_owned()),
            ..kind(sender_id, at, ChatMessageKind::Sticker)
        }
    }

    #[test]
    fn counts_messages_by_kind_and_voice_seconds() {
        let voice = |at, seconds| MessageRow {
            duration_secs: Some(seconds),
            ..kind(ALICE, at, ChatMessageKind::Voice)
        };
        let mut messages = regulars();
        messages.extend([
            kind(ALICE, "2026-02-01T10:00:00Z", ChatMessageKind::Photo),
            kind(ALICE, "2026-02-01T10:00:01Z", ChatMessageKind::Animation),
            kind(ALICE, "2026-02-01T10:00:02Z", ChatMessageKind::Poll),
            voice("2026-02-01T10:00:03Z", 30),
            voice("2026-02-01T10:00:04Z", 45),
        ]);
        let report = compute(messages, Vec::new(), &[]);

        let alice = person(&report, ALICE);
        assert_eq!(alice.messages, 8);
        let stats = stats(&report, ALICE);
        assert_eq!(
            stats.kinds,
            KindCounts {
                text: 3,
                photos: 1,
                gifs: 1,
                voice: 2,
                other: 1,
                ..KindCounts::default()
            }
        );
        assert_eq!(stats.voice_seconds, 75);
        assert_eq!(report.group.messages, 12);
    }

    #[test]
    fn grand_prix_is_the_busiest_weekend_and_the_earliest_on_a_tie() {
        let mut messages = regulars();
        messages.push(text(BOB, "2026-03-20T09:00:00Z", "a"));
        messages.push(text(BOB, "2026-03-20T09:00:01Z", "b"));
        messages.push(text(BOB, "2026-03-20T09:00:02Z", "c"));
        let report = compute(messages, Vec::new(), &[]);

        let alice = assert_some!(stats(&report, ALICE).grand_prix.clone());
        assert_eq!((alice.round, alice.messages), (2, 2));
        // Bob's in-progress third weekend already counts.
        let bob = assert_some!(stats(&report, BOB).grand_prix.clone());
        assert_eq!((bob.round, bob.messages), (3, 3));

        let tied = compute(
            [
                text(ALICE, "2026-03-06T10:00:00Z", "a"),
                text(ALICE, "2026-03-13T10:00:00Z", "b"),
                text(ALICE, "2026-03-13T10:00:01Z", "c"),
                text(ALICE, "2026-03-06T10:00:01Z", "d"),
            ],
            Vec::new(),
            &[],
        );
        let alice = assert_some!(stats(&tied, ALICE).grand_prix.clone());
        assert_eq!(alice.round, 1);
    }

    #[test]
    fn attendance_counts_completed_weekends_only() {
        let mut messages = regulars();
        messages.push(text(CARL, "2026-03-20T09:00:00Z", "here"));
        let report = compute(messages, Vec::new(), &[]);

        assert_eq!(
            person(&report, ALICE).attendance,
            Attendance {
                weekends: 2,
                rounds: 2
            }
        );
        assert_eq!(person(&report, CARL).attendance.weekends, 1);
    }

    #[test]
    fn members_below_the_thresholds_are_reserve_drivers() {
        let mut messages = regulars();
        // Enough messages, but on one weekend only.
        messages.extend([
            text(CARL, "2026-03-07T11:01:00Z", "a"),
            text(CARL, "2026-03-07T11:02:00Z", "b"),
        ]);
        let report = compute(messages, Vec::new(), &[]);

        assert_eq!(person(&report, CARL).seat, Seat::Reserve);
        assert_eq!(person(&report, CARL).messages, 3);
        assert!(matches!(person(&report, ALICE).seat, Seat::Race(_)));
    }

    #[test]
    fn the_weekend_threshold_is_capped_by_the_rounds_run() {
        let early = assert_ok!(Season::new(
            2026,
            &[],
            &TimeZone::UTC,
            utc("2026-03-01T00:00:00Z")
        ));
        let aliases = aliases();
        let mut tally = Tally::new(&early, &aliases, THRESHOLDS);
        for at in [
            "2026-02-01T10:00:00Z",
            "2026-02-02T10:00:00Z",
            "2026-02-03T10:00:00Z",
        ] {
            tally.add_message(text(ALICE, at, "pre-season"));
        }
        let report = tally.finish(-100, "UTC", &[]);

        assert!(matches!(person(&report, ALICE).seat, Seat::Race(_)));
    }

    #[test]
    fn teammates_are_the_top_reply_partners_in_each_direction() {
        let mut messages = regulars();
        messages.extend([
            reply(ALICE, "2026-02-01T10:00:00Z", BOB),
            reply(ALICE, "2026-02-01T10:00:01Z", BOB),
            reply(ALICE, "2026-02-01T10:00:02Z", CARL),
            // Self-replies and replies to people outside the report.
            reply(ALICE, "2026-02-01T10:00:03Z", ALICE),
            reply(ALICE, "2026-02-01T10:00:04Z", ALICE),
            reply(ALICE, "2026-02-01T10:00:05Z", ALICE),
            reply(ALICE, "2026-02-01T10:00:06Z", GHOST),
            reply(ALICE, "2026-02-01T10:00:07Z", GHOST),
            reply(ALICE, "2026-02-01T10:00:08Z", GHOST),
            reply(CARL, "2026-02-01T10:00:09Z", ALICE),
            reply(CARL, "2026-02-01T10:00:10Z", ALICE),
            reply(BOB, "2026-02-01T10:00:11Z", ALICE),
        ]);
        let report = compute(messages, Vec::new(), &[]);

        let alice = &stats(&report, ALICE).teammate;
        let replies_to = assert_some!(alice.replies_to.clone());
        assert_eq!(
            (
                replies_to.user_id,
                replies_to.name.as_str(),
                replies_to.replies
            ),
            (BOB, "Bob", 2)
        );
        let replied_by = assert_some!(alice.replied_by.clone());
        assert_eq!((replied_by.user_id, replied_by.replies), (CARL, 2));
        // One reply is below the threshold.
        assert_eq!(stats(&report, BOB).teammate.replies_to, None);
    }

    #[test]
    fn top_sticker_and_gif_group_by_unique_id() {
        let gif = |at, unique_id: &str| MessageRow {
            file_unique_id: Some(unique_id.to_owned()),
            file_id: Some(format!("id-{unique_id}")),
            ..kind(ALICE, at, ChatMessageKind::Animation)
        };
        let mut messages = regulars();
        messages.extend([
            sticker(ALICE, "2026-02-01T10:00:00Z", "laugh", "old-id"),
            sticker(ALICE, "2026-02-01T10:00:01Z", "laugh", "new-id"),
            sticker(ALICE, "2026-02-01T10:00:02Z", "cry", "cry-id"),
            sticker(BOB, "2026-02-01T10:00:03Z", "cry", "cry-id"),
            gif("2026-02-01T10:00:04Z", "dance"),
        ]);
        let report = compute(messages, Vec::new(), &[]);

        let top = assert_some!(stats(&report, ALICE).top_sticker.clone());
        assert_eq!(
            top,
            TopFile {
                id: "laugh".to_owned(),
                file_id: Some("new-id".to_owned()),
                stored: false,
                sticker_emoji: Some("😂".to_owned()),
                sticker_set_name: Some("Memes".to_owned()),
                uses: 2,
            }
        );
        // One use of a GIF or sticker is below the threshold.
        assert_eq!(stats(&report, ALICE).top_gif, None);
        assert_eq!(stats(&report, BOB).top_sticker, None);
    }

    #[test]
    fn imported_stickers_group_by_content_hash() {
        let imported = |at, hash: &str| MessageRow {
            file_hash: Some(hash.to_owned()),
            sticker_emoji: Some("😂".to_owned()),
            ..kind(ALICE, at, ChatMessageKind::Sticker)
        };
        let mut messages = regulars();
        messages.extend([
            imported("2026-02-01T10:00:00Z", "laugh-hash"),
            imported("2026-02-01T10:00:01Z", "cry-hash"),
            // Recorded live and covered by the export too
            MessageRow {
                file_hash: Some("laugh-hash".to_owned()),
                ..sticker(ALICE, "2026-02-01T10:00:02Z", "laugh", "live-id")
            },
            imported("2026-02-01T10:00:03Z", "laugh-hash"),
        ]);
        let report = compute(messages, Vec::new(), &[]);

        let top = assert_some!(stats(&report, ALICE).top_sticker.clone());
        assert_eq!(
            top,
            TopFile {
                id: "laugh-hash".to_owned(),
                file_id: Some("live-id".to_owned()),
                stored: true,
                sticker_emoji: Some("😂".to_owned()),
                sticker_set_name: Some("Memes".to_owned()),
                uses: 3,
            }
        );
    }

    #[test]
    fn your_driver_and_team_come_from_mentions() {
        let mut messages = regulars();
        messages.extend([
            text(ALICE, "2026-02-01T10:00:00Z", "Max Max Max, Verstappen"),
            text(ALICE, "2026-02-01T10:00:01Z", "VER again"),
            text(ALICE, "2026-02-01T10:00:02Z", "Leclerc and Ferrari"),
            text(ALICE, "2026-02-01T10:00:03Z", "Hamilton too"),
            text(ALICE, "2026-02-01T10:00:04Z", "and the Scuderia"),
        ]);
        let report = compute(messages, Vec::new(), &[]);

        let alice = person(&report, ALICE);
        // Each message counts once per driver.
        let driver = assert_some!(alice.driver.clone());
        assert_eq!((driver.id.as_str(), driver.messages), ("VER", 2));
        // Ferrari's drivers count for Ferrari.
        let team = assert_some!(alice.team.clone());
        assert_eq!(
            (team.id.as_str(), team.name.as_str(), team.messages),
            ("ferrari", "Ferrari", 3)
        );
        assert_eq!(person(&report, BOB).team, None);
        assert_eq!(person(&report, BOB).driver, None);
    }

    #[test]
    fn people_take_the_name_of_their_latest_message() {
        let mut messages = regulars();
        messages.push(MessageRow {
            sender_name: "Alice Renamed".to_owned(),
            ..text(ALICE, "2026-03-01T10:00:00Z", "hi")
        });
        messages.push(text(ALICE, "2026-02-01T10:00:00Z", "older"));
        let report = compute(messages, Vec::new(), &[]);
        assert_eq!(person(&report, ALICE).name, "Alice");
    }
}
