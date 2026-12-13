//! The Wrapped report: plain data for delivery to render.
//!
//! Counts include only people: bots, messages sent on behalf of a chat, and
//! users who opted out are left out.

use chrono::{DateTime, Utc};
use serde::Serialize;

/// Wrapped stats of one chat for one season.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct WrappedReport {
    pub chat_id: i64,
    pub season: u32,
    /// IANA name of the time zone that race weekends follow.
    pub time_zone: String,
    /// Messages sent from `start` until `end` count.
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
    pub generated_at: DateTime<Utc>,
    /// Every scheduled round, in order.
    pub rounds: Vec<RoundSummary>,
    /// Rounds whose weekend has ended; attendance counts out of these.
    pub completed_rounds: u32,
    /// Most messages first.
    pub people: Vec<PersonReport>,
    pub group: GroupReport,
}

impl WrappedReport {
    /// The report entry for `user_id`, if they appear in this report.
    pub fn person(&self, user_id: i64) -> Option<&PersonReport> {
        self.people.iter().find(|person| person.user_id == user_id)
    }
}

/// One race weekend and the chat's messages during it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RoundSummary {
    pub round: u32,
    pub name: String,
    pub weekend_start: DateTime<Utc>,
    pub weekend_end: DateTime<Utc>,
    /// Whether the weekend has ended.
    pub completed: bool,
    pub messages: u32,
}

/// A round and a message count, such as a person's busiest weekend.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RoundCount {
    pub round: u32,
    pub name: String,
    pub messages: u32,
}

/// One person's Wrapped.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct PersonReport {
    pub user_id: i64,
    /// Their name on their latest message.
    pub name: String,
    pub messages: u32,
    pub attendance: Attendance,
    /// Most-mentioned driver.
    pub driver: Option<Mention>,
    /// Most-mentioned team, counting mentions of its drivers; `None` when
    /// they never mention one.
    pub team: Option<Mention>,
    /// The team whose colours they wear, distinct from other members' while
    /// teams last; `None` only without any teams.
    pub livery: Option<Livery>,
    pub seat: Seat,
}

/// A team whose colours a person wears
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Livery {
    /// Team id, such as `red_bull`
    pub id: String,
    pub name: String,
}

/// Race weekends with at least one message, out of the completed rounds.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Attendance {
    pub weekends: u32,
    pub rounds: u32,
}

/// Whether a person gets the full Wrapped.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Seat {
    /// Above the activity thresholds, with the full stats.
    Race(Box<DriverStats>),
    /// Below the activity thresholds; delivery shows a short summary.
    #[default]
    Reserve,
}

/// The full stats of a person above the activity thresholds.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct DriverStats {
    pub kinds: KindCounts,
    /// Total length of voice messages.
    pub voice_seconds: u32,
    /// The race weekend with the most messages.
    pub grand_prix: Option<RoundCount>,
    pub teammate: Teammate,
    pub top_sticker: Option<TopFile>,
    pub top_gif: Option<TopFile>,
    pub parts_supplier: PartsSupplier,
    /// This person's place in the chat's race predictions.
    pub predictions: Option<PredictionResult>,
    /// Always `None` until reactions are recorded (#62).
    pub most_reacted: Option<ReactedPost>,
}

/// Messages by content.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct KindCounts {
    pub text: u32,
    pub photos: u32,
    pub videos: u32,
    pub gifs: u32,
    pub stickers: u32,
    pub voice: u32,
    pub video_notes: u32,
    /// Audio, documents, polls, and anything else.
    pub other: u32,
}

/// Reply partners in each direction.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Teammate {
    /// Whom this person replies to most.
    pub replies_to: Option<ReplyPartner>,
    /// Who replies to this person most.
    pub replied_by: Option<ReplyPartner>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReplyPartner {
    pub user_id: i64,
    pub name: String,
    pub replies: u32,
}

/// A sticker or GIF and its uses
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct TopFile {
    /// Equal for every use of the file, and how the Mini App asks for it:
    /// the hash of its contents when an import read the file, otherwise
    /// Telegram's `file_unique_id`.
    pub id: String,
    /// The bot's id for fetching the file from Telegram, from the latest live
    /// use.
    pub file_id: Option<String>,
    /// Whether `id` is a content hash, so an import may have stored the file
    pub stored: bool,
    pub sticker_emoji: Option<String>,
    pub sticker_set_name: Option<String>,
    pub uses: u32,
}

/// Links in this person's messages.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct PartsSupplier {
    /// Links nobody had posted in the chat before.
    pub links: u32,
    /// Most links first.
    pub platforms: Vec<PlatformCount>,
    /// Posts of links someone, maybe this person, had already posted.
    pub reposts: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PlatformCount {
    /// A platform name, such as `YouTube` or `X`, or else the link's host
    /// without `www.`, such as `formula1.com`.
    pub platform: String,
    pub links: u32,
}

/// A driver or team and how many messages mention it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Mention {
    /// Driver code, such as `VER`, or team id, such as `red_bull`.
    pub id: String,
    pub name: String,
    pub messages: u32,
}

/// A person's season in the chat's race predictions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct PredictionResult {
    pub position: u32,
    pub players: u32,
    pub points: u32,
    pub exact_hits: u32,
    pub scored_races: u32,
}

/// A person's message with the most reactions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct ReactedPost {
    pub message_id: i32,
    pub reactions: u32,
}

/// Stats of the whole chat.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct GroupReport {
    pub messages: u32,
    pub championship: Championship,
    /// Among completed rounds.
    pub busiest_round: Option<RoundCount>,
    /// Among completed rounds.
    pub quietest_round: Option<RoundCount>,
    pub loudest_minute: Option<LoudestMinute>,
    pub links: LinkEconomy,
}

/// The Chat Constructors' Championship: points by messages per completed
/// race weekend, among people above the activity thresholds.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Championship {
    /// Completed rounds, in order; `progression` follows this order.
    pub rounds: Vec<u32>,
    /// Final standings, leader first.
    pub standings: Vec<ChampionshipEntry>,
    /// Each completed round's classification.
    pub results: Vec<RoundResult>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ChampionshipEntry {
    pub user_id: i64,
    pub name: String,
    pub points: u32,
    pub wins: u32,
    /// Points after each round in [`Championship::rounds`].
    pub progression: Vec<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RoundResult {
    pub round: u32,
    /// Everyone who posted that weekend, winner first.
    pub finishers: Vec<Finisher>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Finisher {
    pub user_id: i64,
    pub position: u32,
    pub messages: u32,
    pub points: u32,
}

/// The minute with the most messages.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LoudestMinute {
    pub start: DateTime<Utc>,
    pub messages: u32,
    /// The race weekend it fell in, if any.
    pub round: Option<u32>,
}

/// Links posted in the chat. Variants of one link, such as `youtu.be` and
/// `youtube.com` or with tracking parameters, count as the same link.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct LinkEconomy {
    /// Links first posted this season.
    pub links: u32,
    /// Most links first.
    pub platforms: Vec<PlatformCount>,
    /// Later posts of a link.
    pub reposts: u32,
    /// The link posted most often this season, if any was posted twice.
    pub most_reshared: Option<ResharedLink>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ResharedLink {
    /// The latest shared URL of the link.
    pub url: String,
    pub shares: u32,
}
