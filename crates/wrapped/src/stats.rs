use crate::{
    aliases::Aliases,
    livery,
    report::{
        Attendance, Championship, ChampionshipEntry, DriverStats, Finisher, GroupReport,
        KindCounts, LinkEconomy, LoudestMinute, Mention, PartsSupplier, PersonReport,
        PlatformCount, PredictionResult, ReplyPartner, ResharedLink, RoundCount, RoundResult,
        RoundSummary, Seat, Teammate, TopFile, WrappedReport,
    },
    season::Season,
};
use chrono::{DateTime, Utc};
use guenther_chat_messages::ChatMessageKind;
use guenther_f1::StandingRow;
use std::{
    cmp::{Ordering, Reverse},
    collections::{HashMap, HashSet, hash_map::Entry},
    hash::Hash,
};

/// Championship points for first to tenth place in a race weekend.
const POINTS: [u32; 10] = [25, 18, 15, 12, 10, 8, 6, 4, 2, 1];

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

/// One link posted in a message, as Wrapped reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkRow {
    pub sender_id: i64,
    pub platform: String,
    /// Equal for links to the same thing.
    pub key: String,
    pub url: String,
    pub created_at: DateTime<Utc>,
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
    links: Vec<LinkRow>,
}

#[derive(Debug)]
struct PersonTally {
    name: String,
    name_at: DateTime<Utc>,
    messages: u32,
    kinds: KindCounts,
    voice_seconds: u32,
    /// Messages and the latest message time, per weekend.
    weekends: Vec<WeekendTally>,
    replies_to: HashMap<i64, u32>,
    /// Keyed by content hash when known, otherwise by `file_unique_id`
    stickers: HashMap<String, FileTally>,
    gifs: HashMap<String, FileTally>,
    drivers: Vec<u32>,
    teams: Vec<u32>,
}

#[derive(Debug, Clone, Copy, Default)]
struct WeekendTally {
    messages: u32,
    latest: Option<DateTime<Utc>>,
}

#[derive(Debug)]
struct FileTally {
    uses: u32,
    latest: DateTime<Utc>,
    /// Whether the key is a content hash
    stored: bool,
    file_id: Option<String>,
    sticker_emoji: Option<String>,
    sticker_set_name: Option<String>,
}

impl<'a> Tally<'a> {
    pub fn new(season: &'a Season, aliases: &'a Aliases, thresholds: Thresholds) -> Self {
        Self {
            season,
            aliases,
            thresholds,
            people: HashMap::new(),
            minutes: HashMap::new(),
            links: Vec::new(),
        }
    }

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
            let mentions = self.aliases.mentions(text);
            for driver in mentions.drivers {
                if let Some(count) = person.drivers.get_mut(driver) {
                    *count = count.saturating_add(1);
                }
            }
            for team in mentions.teams {
                if let Some(count) = person.teams.get_mut(team) {
                    *count = count.saturating_add(1);
                }
            }
        }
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
        let link_tallies = self.link_tallies();
        let mut reports: Vec<PersonReport> = people
            .iter()
            .map(|&(user_id, person)| {
                let seat = if eligible.contains(&user_id) {
                    let stats = DriverStats {
                        teammate: Teammate {
                            replies_to: self.top_partner(&person.replies_to),
                            replied_by: replied_by
                                .get(&user_id)
                                .and_then(|partners| self.top_partner(partners)),
                        },
                        parts_supplier: link_tallies
                            .people
                            .get(&user_id)
                            .map_or_else(PartsSupplier::empty, LinkTally::parts_supplier),
                        predictions: prediction_result(user_id, predictions),
                        ..self.driver_stats(person)
                    };
                    Seat::Race(Box::new(stats))
                } else {
                    Seat::Reserve
                };
                PersonReport {
                    user_id,
                    name: person.name.clone(),
                    messages: person.messages,
                    attendance: attendance(person, &completed),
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
            links: link_tallies.economy,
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

    /// People with the most messages first.
    fn ranked_people(&self) -> Vec<(i64, &PersonTally)> {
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
    fn eligible(&self, people: &[(i64, &PersonTally)], completed: &[usize]) -> HashSet<i64> {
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

    /// The stats that depend on this person's messages alone.
    fn driver_stats(&self, person: &PersonTally) -> DriverStats {
        DriverStats {
            kinds: person.kinds,
            voice_seconds: person.voice_seconds,
            grand_prix: self.grand_prix(person),
            teammate: Teammate {
                replies_to: None,
                replied_by: None,
            },
            top_sticker: self.top_file(&person.stickers),
            top_gif: self.top_file(&person.gifs),
            parts_supplier: PartsSupplier::empty(),
            predictions: None,
            most_reacted: None,
        }
    }

    fn top_driver(&self, person: &PersonTally) -> Option<Mention> {
        let (driver, messages) = top_indexed(&person.drivers)?;
        let driver = self.aliases.drivers().get(driver)?;
        Some(Mention {
            id: driver.code.clone(),
            name: driver.name.clone(),
            messages,
        })
    }

    fn top_team(&self, person: &PersonTally) -> Option<Mention> {
        let (team, messages) = top_indexed(&person.teams)?;
        let team = self.aliases.teams().get(team)?;
        Some(Mention {
            id: team.id.clone(),
            name: team.name.clone(),
            messages,
        })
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
        let counts: Vec<RoundCount> = completed
            .iter()
            .filter_map(|&index| {
                let weekend = self.season.weekends.get(index)?;
                Some(RoundCount {
                    round: weekend.round,
                    name: weekend.name.clone(),
                    messages: round_messages.get(index).copied().unwrap_or(0),
                })
            })
            .collect();
        // `max_by_key` keeps the last of equal elements and `min_by_key` the
        // first, so iterate in reverse for the maximum.
        let busiest = counts
            .iter()
            .rev()
            .max_by_key(|round| round.messages)
            .cloned();
        let quietest = counts.iter().min_by_key(|round| round.messages).cloned();
        (busiest, quietest)
    }

    /// For each person, how often each other person replies to them.
    fn replied_by(&self) -> HashMap<i64, HashMap<i64, u32>> {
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
    fn top_partner(&self, partners: &HashMap<i64, u32>) -> Option<ReplyPartner> {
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

    fn top_file(&self, files: &HashMap<String, FileTally>) -> Option<TopFile> {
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
    fn grand_prix(&self, person: &PersonTally) -> Option<RoundCount> {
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

    /// Score each completed weekend among the eligible people. More messages
    /// place higher; on a tie, whoever reached the count first does.
    fn championship(
        &self,
        completed: &[usize],
        people: &[(i64, &PersonTally)],
        eligible: &HashSet<i64>,
    ) -> Championship {
        let drivers: Vec<(i64, &PersonTally)> = people
            .iter()
            .filter(|(user_id, _)| eligible.contains(user_id))
            .copied()
            .collect();
        let mut points: HashMap<i64, Vec<u32>> = HashMap::new();
        let mut positions_by_user: HashMap<i64, Vec<u32>> = HashMap::new();
        let mut results = Vec::new();
        let mut rounds = Vec::new();
        for &index in completed {
            let Some(weekend) = self.season.weekends.get(index) else {
                continue;
            };
            let mut field: Vec<(i64, WeekendTally)> = drivers
                .iter()
                .filter_map(|(user_id, person)| Some((*user_id, *person.weekends.get(index)?)))
                .filter(|(_, tally)| tally.messages > 0)
                .collect();
            field.sort_by(|(left_id, left), (right_id, right)| {
                right
                    .messages
                    .cmp(&left.messages)
                    .then_with(|| left.latest.cmp(&right.latest))
                    .then_with(|| left_id.cmp(right_id))
            });
            let finishers: Vec<Finisher> = field
                .iter()
                .enumerate()
                .map(|(place, (user_id, tally))| Finisher {
                    user_id: *user_id,
                    position: u32::try_from(place).unwrap_or(u32::MAX).saturating_add(1),
                    messages: tally.messages,
                    points: POINTS.get(place).copied().unwrap_or(0),
                })
                .collect();
            for (user_id, _) in &drivers {
                let scored = finishers
                    .iter()
                    .find(|finisher| finisher.user_id == *user_id)
                    .map_or(0, |finisher| finisher.points);
                let totals = points.entry(*user_id).or_default();
                let previous = totals.last().copied().unwrap_or(0);
                totals.push(previous.saturating_add(scored));
            }
            for finisher in &finishers {
                positions_by_user
                    .entry(finisher.user_id)
                    .or_default()
                    .push(finisher.position);
            }
            rounds.push(weekend.round);
            results.push(RoundResult {
                round: weekend.round,
                finishers,
            });
        }

        let mut standings: Vec<(ChampionshipEntry, Vec<u32>)> = drivers
            .iter()
            .map(|(user_id, person)| {
                let progression = points.remove(user_id).unwrap_or_default();
                let mut positions = positions_by_user.remove(user_id).unwrap_or_default();
                positions.sort_unstable();
                let entry = ChampionshipEntry {
                    user_id: *user_id,
                    name: person.name.clone(),
                    points: progression.last().copied().unwrap_or(0),
                    wins: count(positions.iter().filter(|&&position| position == 1)),
                    progression,
                };
                (entry, positions)
            })
            .collect();
        standings.sort_by(|(left, left_positions), (right, right_positions)| {
            right
                .points
                .cmp(&left.points)
                .then_with(|| countback(left_positions, right_positions))
                .then_with(|| left.name.cmp(&right.name))
                .then_with(|| left.user_id.cmp(&right.user_id))
        });
        Championship {
            rounds,
            standings: standings.into_iter().map(|(entry, _)| entry).collect(),
            results,
        }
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

    fn link_tallies(&self) -> LinkTallies {
        let mut links: Vec<&LinkRow> = self.links.iter().collect();
        links.sort_by_key(|link| link.created_at);
        let mut seen = HashSet::new();
        let mut people: HashMap<i64, LinkTally> = HashMap::new();
        let mut group = LinkTally::default();
        let mut shares: HashMap<&str, (u32, &LinkRow)> = HashMap::new();
        for link in links {
            let repost = !seen.insert(link.key.as_str());
            if !self.season.contains(link.created_at) {
                continue;
            }
            group.add(link, repost);
            people.entry(link.sender_id).or_default().add(link, repost);
            let (count, latest) = shares.entry(&link.key).or_insert((0, link));
            *count = count.saturating_add(1);
            *latest = link;
        }
        let most_reshared = shares
            .values()
            .filter(|(shares, _)| *shares > 1)
            .max_by_key(|(shares, latest)| (*shares, latest.created_at))
            .map(|(shares, latest)| ResharedLink {
                url: latest.url.clone(),
                shares: *shares,
            });
        let supplier = group.parts_supplier();
        LinkTallies {
            people,
            economy: LinkEconomy {
                links: supplier.links,
                platforms: supplier.platforms,
                reposts: supplier.reposts,
                most_reshared,
            },
        }
    }
}

#[derive(Debug)]
struct LinkTallies {
    people: HashMap<i64, LinkTally>,
    economy: LinkEconomy,
}

#[derive(Debug, Default)]
struct LinkTally {
    links: u32,
    platforms: HashMap<String, u32>,
    reposts: u32,
}

impl LinkTally {
    fn add(&mut self, link: &LinkRow, repost: bool) {
        if repost {
            self.reposts = self.reposts.saturating_add(1);
        } else {
            self.links = self.links.saturating_add(1);
            if let Some(count) = self.platforms.get_mut(&link.platform) {
                *count = count.saturating_add(1);
            } else {
                self.platforms.insert(link.platform.clone(), 1);
            }
        }
    }

    fn parts_supplier(&self) -> PartsSupplier {
        let mut platforms: Vec<PlatformCount> = self
            .platforms
            .iter()
            .map(|(platform, &links)| PlatformCount {
                platform: platform.clone(),
                links,
            })
            .collect();
        platforms.sort_by(|left, right| {
            right
                .links
                .cmp(&left.links)
                .then_with(|| left.platform.cmp(&right.platform))
        });
        PartsSupplier {
            links: self.links,
            platforms,
            reposts: self.reposts,
        }
    }
}

impl PartsSupplier {
    const fn empty() -> Self {
        Self {
            links: 0,
            platforms: Vec::new(),
            reposts: 0,
        }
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

/// Completed weekends with at least one message from `person`.
fn attendance(person: &PersonTally, completed: &[usize]) -> Attendance {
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

fn count<T>(items: impl Iterator<Item = T>) -> u32 {
    u32::try_from(items.count()).unwrap_or(u32::MAX)
}

/// F1 countback on sorted finishing positions: more wins first, then more
/// second places, and so on.
pub fn countback(left: &[u32], right: &[u32]) -> Ordering {
    for (left, right) in left.iter().zip(right) {
        match left.cmp(right) {
            Ordering::Equal => {}
            unequal => return unequal,
        }
    }
    right.len().cmp(&left.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use claims::{assert_ok, assert_some};
    use guenther_f1::ScheduledRace;
    use jiff::tz::TimeZone;

    const ALICE: i64 = 1;
    const BOB: i64 = 2;
    const CARL: i64 = 3;
    /// A bot or opted-out user, whose messages the store leaves out.
    const GHOST: i64 = 99;

    fn utc(rfc3339: &str) -> DateTime<Utc> {
        assert_ok!(DateTime::parse_from_rfc3339(rfc3339)).with_timezone(&Utc)
    }

    /// Weekends 6-9, 13-16, and 20-23 March 2026 in UTC. The report is made
    /// during the third, so only the first two are complete.
    fn season() -> Season {
        let races = [
            ("Australian Grand Prix", "2026-03-08T05:00:00Z"),
            ("Chinese Grand Prix", "2026-03-15T07:00:00Z"),
            ("Japanese Grand Prix", "2026-03-22T05:00:00Z"),
        ]
        .into_iter()
        .zip(1..)
        .map(|((name, start), round)| ScheduledRace {
            season: 2026,
            round,
            name: name.to_owned(),
            start: utc(start),
        })
        .collect::<Vec<_>>();
        assert_ok!(Season::new(
            2026,
            &races,
            &TimeZone::UTC,
            utc("2026-03-21T12:00:00Z")
        ))
    }

    const THRESHOLDS: Thresholds = Thresholds {
        messages: 3,
        weekends: 2,
        replies: 2,
        file_uses: 2,
    };

    fn aliases() -> Aliases {
        assert_ok!(Aliases::builtin())
    }

    fn name(sender_id: i64) -> String {
        match sender_id {
            ALICE => "Alice",
            BOB => "Bob",
            CARL => "Carl",
            _ => "Ghost",
        }
        .to_owned()
    }

    fn text(sender_id: i64, at: &str, text: &str) -> MessageRow {
        MessageRow {
            sender_id,
            sender_name: name(sender_id),
            created_at: utc(at),
            kind: ChatMessageKind::Text,
            text: Some(text.to_owned()),
            reply_to_sender_id: None,
            duration_secs: None,
            file_unique_id: None,
            file_id: None,
            file_hash: None,
            sticker_emoji: None,
            sticker_set_name: None,
        }
    }

    fn kind(sender_id: i64, at: &str, kind: ChatMessageKind) -> MessageRow {
        MessageRow {
            kind,
            text: None,
            ..text(sender_id, at, "")
        }
    }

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

    fn link(sender_id: i64, at: &str, platform: &str, key: &str) -> LinkRow {
        LinkRow {
            sender_id,
            platform: platform.to_owned(),
            key: key.to_owned(),
            url: format!("https://example.com/{key}?at={at}"),
            created_at: utc(at),
        }
    }

    /// Alice and Bob each post on the first two weekends; Carl once.
    fn regulars() -> Vec<MessageRow> {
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

    fn compute(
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

    fn person(report: &WrappedReport, user_id: i64) -> &PersonReport {
        assert_some!(
            report
                .people
                .iter()
                .find(|person| person.user_id == user_id)
        )
    }

    fn stats(report: &WrappedReport, user_id: i64) -> &DriverStats {
        let stats = match &person(report, user_id).seat {
            Seat::Race(stats) => Some(stats.as_ref()),
            Seat::Reserve => None,
        };
        assert_some!(stats)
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
    fn reserve_drivers_keep_their_livery() {
        let report = compute(
            [text(CARL, "2026-03-07T11:00:00Z", "forza Ferrari")],
            Vec::new(),
            &[],
        );
        let carl = person(&report, CARL);
        assert_eq!(carl.seat, Seat::Reserve);
        assert_eq!(assert_some!(carl.team.clone()).id, "ferrari");
        assert_eq!(assert_some!(carl.livery.clone()).id, "ferrari");
    }

    #[test]
    fn the_championship_leader_keeps_a_shared_livery() {
        let mut messages = regulars();
        messages.extend([
            // Alice wins both weekends; Bob mentions Ferrari more often
            text(ALICE, "2026-03-06T10:01:00Z", "Ferrari"),
            text(ALICE, "2026-03-13T10:02:00Z", "a"),
            text(BOB, "2026-02-01T10:00:00Z", "Ferrari"),
            text(BOB, "2026-02-01T10:00:01Z", "Ferrari"),
            text(BOB, "2026-02-01T10:00:02Z", "Ferrari"),
        ]);
        let report = compute(messages, Vec::new(), &[]);

        let leader = assert_some!(report.group.championship.standings.first());
        assert_eq!(leader.user_id, ALICE);
        let alice = person(&report, ALICE);
        let bob = person(&report, BOB);
        assert_eq!(assert_some!(bob.team.clone()).id, "ferrari");
        assert_eq!(assert_some!(alice.livery.clone()).id, "ferrari");
        assert_ne!(assert_some!(bob.livery.clone()).id, "ferrari");
    }

    #[test]
    fn the_championship_scores_messages_per_completed_weekend() {
        let mut messages = regulars();
        messages.extend([
            // Round 1: Bob 3, Alice 1, and Carl is a reserve.
            text(BOB, "2026-03-07T12:00:00Z", "a"),
            text(BOB, "2026-03-07T12:01:00Z", "b"),
            text(CARL, "2026-03-07T12:02:00Z", "c"),
            text(CARL, "2026-03-07T12:03:00Z", "d"),
            text(CARL, "2026-03-07T12:04:00Z", "e"),
            // Round 2: Alice and Bob tie on 2; Alice got there first.
            // Round 3 is in progress and does not score.
            text(BOB, "2026-03-20T12:00:00Z", "f"),
            text(BOB, "2026-03-20T12:00:01Z", "g"),
            text(BOB, "2026-03-20T12:00:02Z", "h"),
        ]);
        let report = compute(messages, Vec::new(), &[]);
        let championship = &report.group.championship;

        assert_eq!(championship.rounds, [1, 2]);
        let classification = |round: usize| -> Vec<(i64, u32, u32, u32)> {
            championship
                .results
                .get(round)
                .map_or_else(Vec::new, |result| {
                    result
                        .finishers
                        .iter()
                        .map(|finisher| {
                            (
                                finisher.user_id,
                                finisher.position,
                                finisher.messages,
                                finisher.points,
                            )
                        })
                        .collect()
                })
        };
        assert_eq!(classification(0), [(BOB, 1, 3, 25), (ALICE, 2, 1, 18)]);
        assert_eq!(classification(1), [(ALICE, 1, 2, 25), (BOB, 2, 2, 18)]);
        let standings: Vec<(i64, u32, u32, Vec<u32>)> = championship
            .standings
            .iter()
            .map(|entry| {
                (
                    entry.user_id,
                    entry.points,
                    entry.wins,
                    entry.progression.clone(),
                )
            })
            .collect();
        // Level on points and on countback, so the name decides.
        assert_eq!(
            standings,
            [(ALICE, 43, 1, vec![18, 43]), (BOB, 43, 1, vec![25, 43])]
        );
    }

    #[test]
    fn countback_ranks_more_wins_first() {
        assert_eq!(countback(&[1, 3], &[2, 2]), Ordering::Less);
        assert_eq!(countback(&[1, 3], &[1, 2]), Ordering::Greater);
        assert_eq!(countback(&[1], &[1, 9]), Ordering::Greater);
        assert_eq!(countback(&[1, 2], &[1, 2]), Ordering::Equal);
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
    fn the_first_sender_of_a_link_gets_it_and_later_posts_are_reposts() {
        let links = vec![
            link(BOB, "2025-12-01T10:00:00Z", "Instagram", "reel-1"),
            link(ALICE, "2026-02-01T10:00:00Z", "Instagram", "reel-1"),
            link(ALICE, "2026-02-01T11:00:00Z", "TikTok", "clip-1"),
            link(ALICE, "2026-02-01T12:00:00Z", "Instagram", "reel-2"),
            link(ALICE, "2026-02-01T12:30:00Z", "YouTube", "video-1"),
            link(BOB, "2026-02-02T10:00:00Z", "TikTok", "clip-1"),
            link(CARL, "2026-02-03T10:00:00Z", "TikTok", "clip-1"),
            link(ALICE, "2026-02-04T10:00:00Z", "Instagram", "reel-2"),
            link(ALICE, "2026-03-21T12:00:00Z", "Instagram", "reel-3"),
        ];
        let report = compute(regulars(), links, &[]);

        let supplier = &stats(&report, ALICE).parts_supplier;
        assert_eq!(supplier.links, 3);
        // Her post of Bob's pre-season reel-1 and her second reel-2.
        assert_eq!(supplier.reposts, 2);
        let platforms: Vec<(&str, u32)> = supplier
            .platforms
            .iter()
            .map(|platform| (platform.platform.as_str(), platform.links))
            .collect();
        assert_eq!(platforms, [("Instagram", 1), ("TikTok", 1), ("YouTube", 1)]);
        let bob = &stats(&report, BOB).parts_supplier;
        assert_eq!((bob.links, bob.reposts), (0, 1));

        let economy = &report.group.links;
        assert_eq!((economy.links, economy.reposts), (3, 4));
        assert_eq!(
            economy.most_reshared,
            Some(ResharedLink {
                url: "https://example.com/clip-1?at=2026-02-03T10:00:00Z".to_owned(),
                shares: 3,
            })
        );
    }

    #[test]
    fn predictions_give_the_standings_position() {
        let row = |user_id, points| StandingRow {
            user_id,
            user_name: name(user_id),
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
