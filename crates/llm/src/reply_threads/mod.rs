//! Memory of in-character reply threads.
//!
//! Telegram only attaches the immediate parent to a reply, so every exchange
//! is stored with a link to its parent. A reply to any of Guenther's answers
//! then recovers the conversation that led to it.

mod read;
mod record;

use crate::{Speaker, ThreadMessage};
use chrono::{DateTime, TimeDelta, Utc};
use guenther_core::{
    db,
    utils::{MediaKind, UserIdOutOfRange},
};
use guenther_media::cache::CachedMedia;
use sqlx::SqlitePool;
use teloxide::types::{ChatId, MessageId, UserId};
use thiserror::Error;

/// Most messages of a thread sent to the model, counting back from the one
/// being replied to.
const MAX_THREAD_MESSAGES: i64 = 12;
/// How long stored messages are kept.
const RETENTION: TimeDelta = TimeDelta::days(14);

#[derive(Debug, Error)]
pub enum ReplyThreadsError {
    #[error("Database error: {0}")]
    Database(#[from] sqlx::Error),

    #[error("Database contains invalid media kind `{0}`")]
    InvalidMediaKind(String),

    #[error(transparent)]
    UserIdOutOfRange(#[from] UserIdOutOfRange),
}

pub type Result<T> = std::result::Result<T, ReplyThreadsError>;

/// One of Guenther's messages that a chat member replied to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotMessage {
    pub message_id: MessageId,
    /// Text or caption; `None` for media sent without one.
    pub text: Option<String>,
    /// Photo, video, GIF, or sticker of the message, fetched back by `file_id`
    pub media: Option<CachedMedia>,
}

/// The conversation that led to one of Guenther's messages.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Thread {
    /// Oldest first, ending with Guenther's message.
    pub messages: Vec<ThreadMessage>,
    /// Media of the message being replied to, or else the media carried on from
    /// earlier in the thread
    pub media: Option<CachedMedia>,
}

impl Thread {
    /// A thread made of `parent` alone, for messages sent before the bot
    /// remembered threads or outside of one, such as media captions.
    pub fn opening(parent: &BotMessage) -> Self {
        Self {
            messages: vec![ThreadMessage {
                speaker: Speaker::Guenther,
                text: parent.text.clone(),
            }],
            media: parent.media.clone(),
        }
    }
}

/// One of Guenther's answers, as context for a later one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecentAnswer {
    pub message_id: MessageId,
    /// The message he answered, or his own answer that a sticker followed
    pub reply_to: MessageId,
    pub text: String,
}

/// The message an [`Exchange`] continues.
#[derive(Debug, Clone, Copy)]
pub struct Parent<'a> {
    pub message_id: MessageId,
    /// Sender of a chat member's message; `None` for Guenther's.
    pub member_name: Option<&'a str>,
    /// User id of that sender; `None` for Guenther's messages and channels
    pub member_id: Option<UserId>,
    pub text: Option<&'a str>,
    pub media: Option<&'a CachedMedia>,
}

impl<'a> From<&'a BotMessage> for Parent<'a> {
    fn from(message: &'a BotMessage) -> Self {
        Self {
            message_id: message.message_id,
            member_name: None,
            member_id: None,
            text: message.text.as_deref(),
            media: message.media.as_ref(),
        }
    }
}

/// A chat member's message to Guenther and his answer.
#[derive(Debug, Clone, Copy)]
pub struct Exchange<'a> {
    pub chat_id: ChatId,
    /// Guenther's message that was replied to, or the message analysed with
    /// `/analysis`; `None` for a mention.
    pub parent: Option<Parent<'a>>,
    pub member_message_id: MessageId,
    pub member_id: UserId,
    pub member_name: &'a str,
    pub member_text: &'a str,
    pub answer_message_id: MessageId,
    pub answer_text: &'a str,
    /// Guenther's message that followed the answer, such as a sticker, with
    /// its text.
    pub follow_up: Option<(MessageId, &'a str)>,
    /// Media of the thread, carried over to the answer.
    pub media: Option<&'a CachedMedia>,
    pub at: DateTime<Utc>,
}

/// Persistent store of reply threads, one row per message.
#[derive(Debug, Clone)]
pub struct ReplyThreads {
    pool: SqlitePool,
}

impl ReplyThreads {
    pub const fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }
}

/// The oldest timestamp still kept at `now`.
fn retention_cutoff(now: DateTime<Utc>) -> String {
    db::timestamp(now.checked_sub_signed(RETENTION).unwrap_or(now))
}

fn cached_media(kind: Option<&str>, file_id: Option<&str>) -> Result<Option<CachedMedia>> {
    let (Some(kind), Some(file_id)) = (kind, file_id) else {
        return Ok(None);
    };
    let kind = kind
        .parse::<MediaKind>()
        .map_err(|_| ReplyThreadsError::InvalidMediaKind(kind.to_owned()))?;
    Ok(Some(CachedMedia {
        kind,
        file_id: file_id.to_owned(),
    }))
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::*;
    use chrono::TimeZone;
    use claims::{assert_ok, assert_some};

    pub const CHAT: ChatId = ChatId(-100);
    pub const ANNA: UserId = UserId(7);

    pub fn at(day: u32) -> DateTime<Utc> {
        assert_some!(Utc.with_ymd_and_hms(2026, 11, day, 12, 0, 0).single())
    }

    pub fn video() -> CachedMedia {
        CachedMedia {
            kind: MediaKind::Video,
            file_id: "clip".to_owned(),
        }
    }

    pub fn bot_message(id: i32, text: &str, media: Option<CachedMedia>) -> BotMessage {
        BotMessage {
            message_id: MessageId(id),
            text: Some(text.to_owned()),
            media,
        }
    }

    pub fn guenther(text: &str) -> ThreadMessage {
        ThreadMessage {
            speaker: Speaker::Guenther,
            text: Some(text.to_owned()),
        }
    }

    pub fn member(name: &str, text: &str) -> ThreadMessage {
        ThreadMessage {
            speaker: Speaker::Member(name.to_owned()),
            text: Some(text.to_owned()),
        }
    }

    /// The user id of the member called `name`
    pub fn member_id(name: &str) -> UserId {
        if name == "Anna" { ANNA } else { UserId(8) }
    }

    pub struct TestThreads(pub ReplyThreads);

    impl TestThreads {
        pub async fn new() -> Self {
            Self(ReplyThreads::new(assert_ok!(
                db::connect("sqlite::memory:").await
            )))
        }

        pub async fn reply(
            &self,
            parent: Option<&BotMessage>,
            (member_id, name, text): (i32, &str, &str),
            (answer_id, answer): (i32, &str),
            day: u32,
        ) -> BotMessage {
            let thread = match parent {
                Some(parent) => assert_ok!(self.0.thread(CHAT, parent, at(day)).await),
                None => Thread::default(),
            };
            self.record_raw(
                parent.map(Parent::from),
                (member_id, name, text),
                (answer_id, answer),
                None,
                thread.media.as_ref(),
                day,
            )
            .await
        }

        pub async fn record_raw(
            &self,
            parent: Option<Parent<'_>>,
            (message_id, name, text): (i32, &str, &str),
            (answer_id, answer): (i32, &str),
            follow_up: Option<(i32, &str)>,
            media: Option<&CachedMedia>,
            day: u32,
        ) -> BotMessage {
            assert_ok!(
                self.0
                    .record(&Exchange {
                        chat_id: CHAT,
                        parent,
                        member_message_id: MessageId(message_id),
                        member_id: member_id(name),
                        member_name: name,
                        member_text: text,
                        answer_message_id: MessageId(answer_id),
                        answer_text: answer,
                        follow_up: follow_up.map(|(id, text)| (MessageId(id), text)),
                        media,
                        at: at(day),
                    })
                    .await
            );
            bot_message(answer_id, answer, None)
        }

        pub async fn assert_thread(
            &self,
            parent: &BotMessage,
            day: u32,
            messages: Vec<ThreadMessage>,
            media: Option<CachedMedia>,
        ) {
            let thread = assert_ok!(self.0.thread(CHAT, parent, at(day)).await);
            assert_eq!(thread.messages, messages);
            assert_eq!(thread.media, media);
        }
    }
}
