mod api;
mod format;
mod scoring;
mod store;

pub use crate::predictions::scoring::StandingRow;
pub use crate::predictions::store::PredictionStore;

use crate::{
    error::Result,
    predictions::{
        api::{fetch_driver_roster, fetch_race_result},
        format::{format_current_pick, format_rejection, format_saved_pick},
        scoring::{build_season_rows, build_standings, check_lock, parse_pick, validate_drivers},
        store::{NewPrediction, SaveOutcome},
    },
    schedule::upcoming_race,
};
use chrono::{DateTime, FixedOffset, Utc};
use guenther_core::utils::{split_message, user_id_to_i64};
use reqwest::Client;
use teloxide::types::{ChatId, Message};
use tokio::task::JoinSet;

/// Telegram user submitting or viewing a race prediction
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PredictionUser {
    pub id: i64,
    pub name: String,
}

impl PredictionUser {
    /// Extract the user identity from a Telegram message
    ///
    /// Returns `Ok(None)` when the message has no user sender or was sent on
    /// behalf of a chat (such as a channel post or anonymous admin).
    ///
    /// # Errors
    ///
    /// Returns [`crate::F1Error::UserIdOutOfRange`] when the user id does not fit in SQLite.
    pub fn from_message(message: &Message) -> Result<Option<Self>> {
        if message.sender_chat.is_some() {
            return Ok(None);
        }
        let Some(user) = &message.from else {
            return Ok(None);
        };
        Ok(Some(Self {
            id: user_id_to_i64(user.id)?,
            name: user.full_name(),
        }))
    }
}

/// Handle `/predict [P1 P2 P3]` for one user in one chat
///
/// # Errors
///
/// Returns an error if Jolpica or SQLite fails. User input errors and locked
/// races return `Ok` with a user-facing reply.
pub async fn predict(
    store: &PredictionStore,
    client: &Client,
    offset: FixedOffset,
    chat_id: ChatId,
    user: &PredictionUser,
    input: &str,
    now: DateTime<Utc>,
) -> Result<String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        let race = upcoming_race(client).await?;
        let current = store
            .find_pick(chat_id, race.season, race.round, user.id)
            .await?;
        return Ok(format_current_pick(&race, current.as_ref(), now, offset));
    }

    let podium = match parse_pick(trimmed) {
        Ok(podium) => podium,
        Err(rejection) => return Ok(format_rejection(&rejection, None, offset)),
    };

    let race = upcoming_race(client).await?;
    if let Err(rejection) = check_lock(now, race.start) {
        return Ok(format_rejection(&rejection, Some(&race), offset));
    }

    let valid_drivers = fetch_driver_roster(client, race.season, race.round).await?;
    if let Err(rejection) = validate_drivers(&podium, &valid_drivers) {
        return Ok(format_rejection(&rejection, Some(&race), offset));
    }
    let outcome = store
        .save_pick(&NewPrediction {
            chat_id,
            season: race.season,
            round: race.round,
            user_id: user.id,
            user_name: &user.name,
            podium: &podium,
            submitted_at: now,
        })
        .await?;
    Ok(format_saved_pick(
        &race,
        &podium,
        outcome == SaveOutcome::Replaced,
        offset,
    ))
}

/// Handle `/predictions` for one chat, fetching and caching any newly finished rounds
///
/// Returns one or more message chunks that each fit within Telegram's message limit.
///
/// # Errors
///
/// Returns an error if Jolpica or SQLite fails.
pub async fn standings(
    store: &PredictionStore,
    client: &Client,
    chat_id: ChatId,
    now: DateTime<Utc>,
) -> Result<Vec<String>> {
    let Some(season) = store.latest_season(chat_id).await? else {
        return Ok(vec![
            "No race predictions recorded in this chat yet. Use /predict VER NOR LEC to set your podium."
                .to_owned(),
        ]);
    };

    fetch_new_results(store, client, chat_id, None, now).await?;
    let records = store.scored_records(chat_id, season).await?;
    Ok(split_message(
        &build_standings(season, &records).to_string(),
    ))
}

/// Fetch any newly available race results and rank this chat's predictions for `season`
///
/// # Errors
///
/// Returns an error if Jolpica or SQLite fails.
pub async fn season_standings(
    store: &PredictionStore,
    client: &Client,
    chat_id: ChatId,
    season: u32,
    now: DateTime<Utc>,
) -> Result<Vec<StandingRow>> {
    fetch_new_results(store, client, chat_id, Some(season), now).await?;
    let records = store.scored_records(chat_id, season).await?;
    Ok(build_season_rows(&records))
}

async fn fetch_new_results(
    store: &PredictionStore,
    client: &Client,
    chat_id: ChatId,
    season_filter: Option<u32>,
    now: DateTime<Utc>,
) -> Result<()> {
    let mut fetches = JoinSet::new();
    for (unscored_season, round) in store.unscored_races(chat_id).await? {
        if season_filter.is_some_and(|season| unscored_season != season) {
            continue;
        }
        let client = client.clone();
        fetches.spawn(async move { fetch_race_result(&client, unscored_season, round).await });
    }
    while let Some(joined) = fetches.join_next().await {
        if let Ok(result) = joined
            && let Some(race_result) = result?
        {
            store.save_result(&race_result, now).await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        predictions::scoring::{PickRejection, Podium, validate_pick},
        schedule::ScheduledRace,
    };
    use claims::{assert_err, assert_none, assert_ok, assert_some};
    use guenther_core::db;
    use std::collections::HashSet;

    async fn save_validated_pick(
        store: &PredictionStore,
        chat_id: ChatId,
        user: &PredictionUser,
        race: &ScheduledRace,
        input: &str,
        valid_drivers: &HashSet<String>,
        now: DateTime<Utc>,
    ) -> Result<std::result::Result<(Podium, SaveOutcome), PickRejection>> {
        let podium = match validate_pick(input, valid_drivers, now, race.start) {
            Ok(podium) => podium,
            Err(rejection) => return Ok(Err(rejection)),
        };

        let outcome = store
            .save_pick(&NewPrediction {
                chat_id,
                season: race.season,
                round: race.round,
                user_id: user.id,
                user_name: &user.name,
                podium: &podium,
                submitted_at: now,
            })
            .await?;

        Ok(Ok((podium, outcome)))
    }
    use serde_json::json;

    const CHAT: ChatId = ChatId(-100);

    fn utc(rfc3339: &str) -> DateTime<Utc> {
        assert_ok!(DateTime::parse_from_rfc3339(rfc3339)).with_timezone(&Utc)
    }

    #[tokio::test]
    async fn save_validated_pick_rejects_after_lock_without_writing() {
        let offset = assert_some!(FixedOffset::east_opt(3 * 3_600));
        let store = PredictionStore::new(assert_ok!(db::connect("sqlite::memory:").await));
        let start = utc("2026-06-28T13:00:00Z");
        let race = ScheduledRace {
            season: 2026,
            round: 10,
            name: "Austrian Grand Prix".to_owned(),
            start,
        };
        let valid = HashSet::from(["VER".to_owned(), "NOR".to_owned(), "LEC".to_owned()]);
        let user = PredictionUser {
            id: 7,
            name: "Alice".to_owned(),
        };

        let rejection = assert_err!(assert_ok!(
            save_validated_pick(&store, CHAT, &user, &race, "VER NOR LEC", &valid, start).await
        ));

        assert_eq!(
            format_rejection(&rejection, Some(&race), offset),
            "Predictions for Round 10 – Austrian Grand Prix locked at Sun, 28 Jun 16:00 (UTC+3)."
        );
        assert_none!(assert_ok!(store.find_pick(CHAT, 2026, 10, 7).await));
    }

    #[test]
    fn prediction_user_rejects_sender_chat_messages() {
        let user_msg: Message = assert_ok!(serde_json::from_value(json!({
            "message_id": 1,
            "date": 1_763_035_200,
            "chat": { "id": CHAT.0, "type": "supergroup", "title": "Group" },
            "from": { "id": 7, "is_bot": false, "first_name": "Alice", "last_name": "Smith" },
            "text": "/predict VER NOR LEC",
        })));
        let anon_msg: Message = assert_ok!(serde_json::from_value(json!({
            "message_id": 2,
            "date": 1_763_035_200,
            "chat": { "id": CHAT.0, "type": "supergroup", "title": "Group" },
            "from": { "id": 108_796_882, "is_bot": true, "first_name": "Group" },
            "sender_chat": { "id": CHAT.0, "type": "supergroup", "title": "Group" },
            "text": "/predict VER NOR LEC",
        })));

        assert_eq!(
            assert_ok!(PredictionUser::from_message(&user_msg)),
            Some(PredictionUser {
                id: 7,
                name: "Alice Smith".to_owned(),
            })
        );
        assert_none!(assert_ok!(PredictionUser::from_message(&anon_msg)));
    }
}
