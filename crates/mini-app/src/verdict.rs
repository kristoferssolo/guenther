//! Guenther's verdict on the caller's Wrapped: written by the LLM from their
//! stats once per chat, season, and person, then served from the database.

use chrono::{DateTime, Utc};
use guenther_core::telemetry::ErrorChain;
use guenther_llm::{Captioner, LlmError};
use guenther_wrapped::{PersonReport, Seat, VerdictKey, VerdictStore, WrappedReport};
use sqlx::SqlitePool;
use std::{
    collections::HashSet,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};
use tokio::time::timeout;
use tracing::{info, warn};

/// How long a Wrapped request waits for a new verdict. A slower one is still
/// stored for the next request.
const VERDICT_WAIT: Duration = Duration::from_secs(10);

/// Writes and caches verdicts.
#[derive(Debug, Clone)]
pub struct Verdicts {
    cache: VerdictCache,
    captioner: Captioner,
}

impl Verdicts {
    pub fn new(pool: SqlitePool, captioner: Captioner) -> Self {
        Self {
            cache: VerdictCache::new(VerdictStore::new(pool)),
            captioner,
        }
    }

    /// The verdict on `person` in `report`; `None` for people below the
    /// activity thresholds, and when no verdict is ready in time.
    pub async fn verdict(&self, report: &WrappedReport, person: &PersonReport) -> Option<String> {
        let key = verdict_key(report.chat_id, report.season, person)?;
        let captioner = self.captioner.clone();
        let season = report.season;
        let person = person.clone();
        self.cache
            .get_or_write(key, report.generated_at, async move {
                captioner.verdict(season, &person).await
            })
            .await
    }
}

/// Where `person`'s verdict on `chat_id`'s `season` is stored; `None` for
/// people below the activity thresholds, who get no verdict.
const fn verdict_key(chat_id: i64, season: u32, person: &PersonReport) -> Option<VerdictKey> {
    if matches!(person.seat, Seat::Reserve) {
        return None;
    }
    Some(VerdictKey {
        chat_id,
        season,
        user_id: person.user_id,
    })
}

/// Stored verdicts, and the ones being written, so each is written once.
#[derive(Debug, Clone)]
struct VerdictCache {
    store: VerdictStore,
    writing: Arc<Mutex<HashSet<VerdictKey>>>,
}

impl VerdictCache {
    fn new(store: VerdictStore) -> Self {
        Self {
            store,
            writing: Arc::default(),
        }
    }

    /// The stored verdict for `key`, or else the one `write` produces from
    /// the stats as of `as_of`, stored for later. `write` runs only when
    /// nothing is stored and no other request is writing the verdict, and
    /// keeps running after [`VERDICT_WAIT`] so a slow verdict is ready next
    /// time.
    async fn get_or_write(
        &self,
        key: VerdictKey,
        as_of: DateTime<Utc>,
        write: impl Future<Output = Result<String, LlmError>> + Send + 'static,
    ) -> Option<String> {
        if let Some(verdict) = self.stored(key).await? {
            return Some(verdict);
        }
        let claim = self.claim(key)?;
        // The previous writer may have stored it since the first look.
        if let Some(verdict) = self.stored(key).await? {
            return Some(verdict);
        }
        let store = self.store.clone();
        let task = tokio::spawn(async move {
            let _claim = claim;
            let verdict = write
                .await
                .inspect_err(|err| {
                    warn!(error = %ErrorChain(err), user_id = key.user_id, "Failed to write the Wrapped verdict");
                })
                .ok()?;
            let stored = store
                .insert(key, &verdict, as_of, Utc::now())
                .await
                .inspect_err(|err| {
                    warn!(error = %ErrorChain(err), user_id = key.user_id, "Failed to store the Wrapped verdict");
                })
                .ok()??;
            info!(user_id = key.user_id, "Wrote a Wrapped verdict");
            Some(stored)
        });
        match timeout(VERDICT_WAIT, task).await {
            Ok(Ok(verdict)) => verdict,
            Ok(Err(err)) => {
                warn!(error = %ErrorChain(&err), "Wrapped verdict task failed");
                None
            }
            Err(_) => {
                info!(
                    user_id = key.user_id,
                    "Wrapped verdict not ready in time; it is kept for the next request"
                );
                None
            }
        }
    }

    /// The stored verdict for `key`; `None` when the query fails.
    async fn stored(&self, key: VerdictKey) -> Option<Option<String>> {
        self.store
            .get(key)
            .await
            .inspect_err(|err| {
                warn!(error = %ErrorChain(err), user_id = key.user_id, "Failed to load the Wrapped verdict");
            })
            .ok()
    }

    /// Mark `key` as being written until the claim drops; `None` while
    /// another request writes it.
    fn claim(&self, key: VerdictKey) -> Option<Claim> {
        let mut writing = self.writing.lock().unwrap_or_else(PoisonError::into_inner);
        writing.insert(key).then(|| Claim {
            writing: Arc::clone(&self.writing),
            key,
        })
    }
}

/// A verdict being written; see [`VerdictCache::claim`].
#[derive(Debug)]
struct Claim {
    writing: Arc<Mutex<HashSet<VerdictKey>>>,
    key: VerdictKey,
}

impl Drop for Claim {
    fn drop(&mut self) {
        self.writing
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use claims::{assert_none, assert_ok, assert_some_eq};
    use guenther_core::db;
    use guenther_wrapped::{Attendance, DriverStats, KindCounts, PartsSupplier, Teammate};
    use std::sync::atomic::{AtomicBool, Ordering};
    use tokio::sync::{Notify, oneshot};

    const KEY: VerdictKey = VerdictKey {
        chat_id: -100,
        season: 2026,
        user_id: 7,
    };

    fn person(seat: Seat) -> PersonReport {
        PersonReport {
            user_id: KEY.user_id,
            name: "Alice".to_owned(),
            messages: 40,
            attendance: Attendance {
                weekends: 1,
                rounds: 3,
            },
            driver: None,
            team: None,
            livery: None,
            seat,
        }
    }

    #[test]
    fn only_people_above_the_thresholds_get_a_verdict() {
        let stats = DriverStats {
            kinds: KindCounts::default(),
            voice_seconds: 0,
            grand_prix: None,
            teammate: Teammate {
                replies_to: None,
                replied_by: None,
            },
            top_sticker: None,
            top_gif: None,
            parts_supplier: PartsSupplier {
                links: 0,
                platforms: Vec::new(),
                reposts: 0,
            },
            predictions: None,
            most_reacted: None,
        };
        let race = person(Seat::Race(Box::new(stats)));

        assert_some_eq!(verdict_key(KEY.chat_id, KEY.season, &race), KEY);
        assert_none!(verdict_key(KEY.chat_id, KEY.season, &person(Seat::Reserve)));
    }

    async fn cache() -> VerdictCache {
        VerdictCache::new(VerdictStore::new(assert_ok!(
            db::connect("sqlite::memory:").await
        )))
    }

    /// A verdict writer that records whether it ran.
    fn writer(
        result: Result<String, LlmError>,
    ) -> (
        Arc<AtomicBool>,
        impl Future<Output = Result<String, LlmError>> + Send + 'static,
    ) {
        let ran = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&ran);
        (ran, async move {
            flag.store(true, Ordering::SeqCst);
            result
        })
    }

    #[tokio::test]
    async fn a_cached_verdict_is_served_without_a_new_call() {
        let cache = cache().await;
        assert_ok!(
            cache
                .store
                .insert(KEY, "Box. Now.", Utc::now(), Utc::now())
                .await
        );

        let (ran, write) = writer(Ok("Fok off.".to_owned()));
        let verdict = cache.get_or_write(KEY, Utc::now(), write).await;

        assert_some_eq!(verdict, "Box. Now.");
        assert!(!ran.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn a_missing_verdict_is_written_once_and_stored() {
        let cache = cache().await;

        let (ran, write) = writer(Ok("Box. Now.".to_owned()));
        assert_some_eq!(
            cache.get_or_write(KEY, Utc::now(), write).await,
            "Box. Now."
        );
        assert!(ran.load(Ordering::SeqCst));

        let (ran, write) = writer(Ok("Fok off.".to_owned()));
        assert_some_eq!(
            cache.get_or_write(KEY, Utc::now(), write).await,
            "Box. Now."
        );
        assert!(!ran.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn a_failed_verdict_is_left_out_and_retried() {
        let cache = cache().await;

        let (_, write) = writer(Err(LlmError::EmptyResponse));
        assert_none!(cache.get_or_write(KEY, Utc::now(), write).await);
        assert_none!(assert_ok!(cache.store.get(KEY).await));

        let (ran, write) = writer(Ok("Box. Now.".to_owned()));
        assert_some_eq!(
            cache.get_or_write(KEY, Utc::now(), write).await,
            "Box. Now."
        );
        assert!(ran.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn a_verdict_being_written_is_not_written_again() {
        let cache = cache().await;
        let started = Arc::new(Notify::new());
        let (release, released) = oneshot::channel();
        let first = tokio::spawn({
            let cache = cache.clone();
            let started = Arc::clone(&started);
            async move {
                let write = async move {
                    started.notify_one();
                    assert_ok!(released.await);
                    Ok("Box. Now.".to_owned())
                };
                cache.get_or_write(KEY, Utc::now(), write).await
            }
        });
        started.notified().await;

        let (ran, write) = writer(Ok("Fok off.".to_owned()));
        assert_none!(cache.get_or_write(KEY, Utc::now(), write).await);
        assert!(!ran.load(Ordering::SeqCst));

        assert_ok!(release.send(()));
        assert_some_eq!(assert_ok!(first.await), "Box. Now.");
    }
}
