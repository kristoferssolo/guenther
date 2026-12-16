//! The background job that keeps Guenther's long-term memory.
//!
//! It has the model turn chat messages into notes, first once through each
//! chat's whole stored history and then whenever enough new messages have
//! piled up.

mod prompt;

pub(crate) use crate::memory::prompt::{
    add_memories, notes_system_prompt, parse_changes, render_batch,
};

use crate::{Captioner, LlmError, Result};
use chrono::{DateTime, TimeDelta, Utc};
use guenther_chat_messages::{MemoryBatch, MemoryStore, NoteChange, Result as StoreResult};
use guenther_core::telemetry::ErrorChain;
use reqwest::StatusCode;
use std::time::Duration;
use tokio::time;
use tracing::{info, warn};

/// Pause after each batch, so a long history leaves room for captions and
/// replies within `OpenRouter`'s rate limits
const BATCH_PAUSE: Duration = Duration::from_secs(30);
/// [`BATCH_PAUSE`] as stored with a chat's progress, so a restart does not cut
/// it short
const HISTORY_INTERVAL: TimeDelta = TimeDelta::seconds(30);
/// How often to look for new messages while there is nothing to read
const IDLE_PAUSE: Duration = Duration::from_mins(1);
/// Least time between two calls for one chat once its history is read
const NEW_MESSAGES_INTERVAL: TimeDelta = TimeDelta::minutes(30);
/// Wait before the first retry of a batch of the history
const HISTORY_RETRY_DELAY: TimeDelta = TimeDelta::minutes(2);
const MAX_RETRY_DELAY: TimeDelta = TimeDelta::hours(6);
/// Unusable answers after which a batch is skipped
const MAX_REJECTIONS: i64 = 5;
/// Failures of any kind after which a batch is skipped. With the growing
/// delays this takes more than three days, so an outage does not lose history.
const MAX_FAILURES: i64 = 20;

/// Reads the stored messages for notes, one batch at a time across all chats.
#[derive(Debug, Clone)]
pub struct MemoryJob {
    store: MemoryStore,
    captioner: Captioner,
}

impl MemoryJob {
    pub const fn new(store: MemoryStore, captioner: Captioner) -> Self {
        Self { store, captioner }
    }

    /// Keep the notes up to date in the background, continuing where the last
    /// run of the bot stopped. Failures are only logged.
    pub fn start(self) {
        tokio::spawn(self.run());
    }

    async fn run(self) {
        loop {
            let read = self.read_next().await.unwrap_or_else(|err| {
                warn!(error = %ErrorChain(&err), "Failed to update Guenther's memory");
                false
            });
            time::sleep(if read { BATCH_PAUSE } else { IDLE_PAUSE }).await;
        }
    }

    /// Take notes from the next batch; whether there was one.
    async fn read_next(&self) -> StoreResult<bool> {
        let Some(batch) = start_batch(&self.store, Utc::now()).await? else {
            return Ok(false);
        };
        let changes = if batch.messages.is_empty() {
            Ok(Vec::new())
        } else {
            self.captioner.take_notes(&batch).await
        };
        finish_batch(&self.store, &batch, changes, Utc::now()).await?;
        Ok(true)
    }
}

/// The next batch, with its chat put off until the first retry, so a restart
/// during the model call does not repeat the call right away.
async fn start_batch(store: &MemoryStore, now: DateTime<Utc>) -> StoreResult<Option<MemoryBatch>> {
    let Some(batch) = store.next_batch(now).await? else {
        return Ok(None);
    };
    store
        .postpone(batch.chat_id, after(now, retry_delay(batch.history, 0)))
        .await?;
    if batch.history && batch.batches_read == 0 && batch.failures == 0 {
        let stored_messages = store.stored_messages(batch.chat_id).await?;
        info!(
            chat_id = batch.chat_id,
            stored_messages, "Started reading the chat history for Guenther's memory"
        );
    }
    Ok(Some(batch))
}

/// Save the notes from `batch`, or plan its retry. A batch that failed too
/// often is skipped, so it cannot hold up the chat forever.
async fn finish_batch(
    store: &MemoryStore,
    batch: &MemoryBatch,
    changes: Result<Vec<NoteChange>>,
    now: DateTime<Utc>,
) -> StoreResult<()> {
    let chat_id = batch.chat_id;
    let changes = match changes {
        Ok(changes) => changes,
        Err(err) => {
            let rejected = is_rejection(&err);
            let failures = batch.failures.saturating_add(1);
            let rejections = batch.rejections.saturating_add(i64::from(rejected));
            let skipped = rejections >= MAX_REJECTIONS || failures >= MAX_FAILURES;
            warn!(
                error = %ErrorChain(&err),
                chat_id,
                history = batch.history,
                failures,
                skipped,
                "Failed to take notes from a batch of messages"
            );
            if !skipped {
                let delay = retry_delay(batch.history, batch.failures);
                return store
                    .record_failure(batch, rejected, after(now, delay))
                    .await;
            }
            Vec::new()
        }
    };
    let interval = if batch.history && !batch.ends_history {
        HISTORY_INTERVAL
    } else {
        NEW_MESSAGES_INTERVAL
    };
    if !store
        .save(batch, &changes, after(now, interval), now)
        .await?
    {
        info!(
            chat_id,
            "Dropped notes on messages read before an opt-out or reset"
        );
        return Ok(());
    }
    let messages_read = batch.messages_read.saturating_add(batch.covered);
    let batches_read = batch.batches_read.saturating_add(1);
    info!(
        chat_id,
        history = batch.history,
        messages = batch.covered,
        changes = changes.len(),
        messages_read,
        batches_read,
        "Updated Guenther's memory"
    );
    if batch.ends_history {
        info!(
            chat_id,
            messages_read, batches_read, "Finished reading the chat history for Guenther's memory"
        );
    }
    Ok(())
}

/// Whether `err` is about the batch itself, such as an unusable answer or a
/// refused request, rather than the service or the connection.
const fn is_rejection(err: &LlmError) -> bool {
    match err {
        LlmError::EmptyResponse | LlmError::Truncated | LlmError::UnusableNotes => true,
        LlmError::Api { status, .. } => matches!(
            *status,
            StatusCode::BAD_REQUEST
                | StatusCode::FORBIDDEN
                | StatusCode::PAYLOAD_TOO_LARGE
                | StatusCode::UNPROCESSABLE_ENTITY
        ),
        _ => false,
    }
}

/// How long to wait after `earlier_failures` and one more: doubling each
/// time, up to `MAX_RETRY_DELAY`.
fn retry_delay(history: bool, earlier_failures: i64) -> TimeDelta {
    let first = if history {
        HISTORY_RETRY_DELAY
    } else {
        NEW_MESSAGES_INTERVAL
    };
    u32::try_from(earlier_failures)
        .ok()
        .and_then(|failures| 2_i32.checked_pow(failures))
        .and_then(|factor| first.checked_mul(factor))
        .map_or(MAX_RETRY_DELAY, |delay| delay.min(MAX_RETRY_DELAY))
}

fn after(now: DateTime<Utc>, delay: TimeDelta) -> DateTime<Utc> {
    now.checked_add_signed(delay).unwrap_or(now)
}

#[cfg(test)]
mod tests {
    use super::*;
    use claims::{assert_none, assert_ok, assert_some};
    use guenther_chat_messages::{ChatMessage, ChatMessageKind, ChatMessages, MessageSource};
    use guenther_core::{db, utils::MessageSender};
    use teloxide::types::{ChatId, MessageId};

    const CHAT: ChatId = ChatId(-100);

    fn at(minutes: i64) -> DateTime<Utc> {
        let sent = DateTime::from_timestamp(1_763_035_200, 0);
        assert_some!(assert_some!(sent).checked_add_signed(TimeDelta::minutes(minutes)))
    }

    async fn store_with_messages(count: i32) -> MemoryStore {
        let pool = assert_ok!(db::connect("sqlite::memory:").await);
        let messages: Vec<ChatMessage> = (1..=count)
            .map(|id| ChatMessage {
                chat_id: CHAT,
                message_id: MessageId(id),
                sender: MessageSender {
                    id: 7,
                    name: "Alice".to_owned(),
                    is_bot: false,
                },
                created_at: at(0),
                kind: ChatMessageKind::Text,
                text: Some("Alonso is the best".to_owned()),
                reply_to_message_id: None,
                reply_to_sender_id: None,
                media_group_id: None,
                is_forward: false,
                duration_secs: None,
                file_unique_id: None,
                file_id: None,
                file_hash: None,
                sticker_set_name: None,
                sticker_emoji: None,
                source: MessageSource::Import,
                edited_at: None,
            })
            .collect();
        assert_ok!(
            ChatMessages::new(pool.clone())
                .record_batch(&messages)
                .await
        );
        MemoryStore::new(pool)
    }

    fn note(text: &str) -> NoteChange {
        NoteChange::Add {
            user_id: None,
            text: text.to_owned(),
        }
    }

    fn unavailable() -> LlmError {
        LlmError::Api {
            status: StatusCode::TOO_MANY_REQUESTS,
            message: String::new(),
        }
    }

    /// Fail the chat's batch with `error` until it is skipped, checking that
    /// each retry waits; how many attempts that took, and minutes until the
    /// last one.
    async fn attempts_until_skipped(store: &MemoryStore, error: fn() -> LlmError) -> (u32, i64) {
        let mut now = at(10);
        let mut last_attempt = now;
        let mut attempts = 0_u32;
        let first = assert_some!(assert_ok!(store.next_batch(now).await));
        loop {
            let Some(batch) = assert_ok!(start_batch(store, now).await) else {
                now = after(now, TimeDelta::minutes(1));
                continue;
            };
            if batch.messages != first.messages {
                let waited = last_attempt.signed_duration_since(at(10));
                return (attempts, waited.num_minutes());
            }
            last_attempt = now;
            attempts = attempts.saturating_add(1);
            assert!(attempts <= 100);
            assert_ok!(finish_batch(store, &batch, Err(error()), now).await);
            assert_eq!(assert_ok!(store.notes(CHAT).await), []);
        }
    }

    #[tokio::test]
    async fn a_batch_the_model_keeps_rejecting_is_skipped() {
        let store = store_with_messages(301).await;
        assert_eq!(
            attempts_until_skipped(&store, || LlmError::UnusableNotes).await,
            (5, 2 + 4 + 8 + 16)
        );
    }

    #[tokio::test]
    async fn an_outage_skips_a_batch_only_after_days() {
        let store = store_with_messages(301).await;
        let (attempts, minutes) = attempts_until_skipped(&store, unavailable).await;
        assert_eq!(attempts, 20);
        assert!(minutes > 3 * 24 * 60, "{minutes}");
    }

    #[tokio::test]
    async fn a_failed_batch_is_retried_and_saved_once() {
        let store = store_with_messages(3).await;
        let batch = assert_some!(assert_ok!(start_batch(&store, at(10)).await));
        assert_none!(assert_ok!(start_batch(&store, at(10)).await));
        assert_ok!(finish_batch(&store, &batch, Err(unavailable()), at(10)).await);

        let retry = assert_some!(assert_ok!(start_batch(&store, at(12)).await));
        assert_eq!(retry.messages, batch.messages);
        assert_ok!(finish_batch(&store, &retry, Ok(vec![note("Box box")]), at(12)).await);

        assert_eq!(assert_ok!(store.recall(CHAT, None).await).chat, ["Box box"]);
        assert_none!(assert_ok!(start_batch(&store, at(10_000)).await));
    }

    #[tokio::test]
    async fn a_restart_keeps_the_pause_between_history_batches() {
        let store = store_with_messages(301).await;
        let first = assert_some!(assert_ok!(start_batch(&store, at(10)).await));
        assert!(first.history && !first.ends_history);
        assert_ok!(finish_batch(&store, &first, Ok(Vec::new()), at(10)).await);

        // Only the store survives a restart.
        let seconds_later = |seconds| after(at(10), TimeDelta::seconds(seconds));
        assert_none!(assert_ok!(start_batch(&store, seconds_later(29)).await));
        let second = assert_some!(assert_ok!(start_batch(&store, seconds_later(30)).await));
        assert!(second.ends_history);
    }

    #[test]
    fn retries_wait_longer_each_time_up_to_a_limit() {
        let minutes = |history, failures| retry_delay(history, failures).num_minutes();
        assert_eq!(
            [0, 1, 3].map(|failures| minutes(true, failures)),
            [2, 4, 16]
        );
        assert_eq!([0, 1].map(|failures| minutes(false, failures)), [30, 60]);
        assert_eq!([minutes(true, 19), minutes(false, 1_000)], [360, 360]);
    }
}
