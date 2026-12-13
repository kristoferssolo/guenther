use crate::{
    API_BASE_URL,
    error::{F1Error, Result},
    fetch_jolpica, fetch_races,
    predictions::scoring::Podium,
};
use reqwest::Client;
use serde::Deserialize;
use std::{collections::HashSet, future::Future};

/// Official podium for one completed Grand Prix
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RaceResult {
    pub season: u32,
    pub round: u32,
    pub race_name: String,
    pub podium: Podium,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct DriversMrData {
    driver_table: DriverTable,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct DriverTable {
    drivers: Vec<ApiDriver>,
}

#[derive(Debug, Deserialize)]
struct ApiDriver {
    code: Option<String>,
}

#[derive(Debug, Deserialize)]
struct QualifyingRace {
    #[serde(rename = "QualifyingResults")]
    qualifying_results: Vec<QualifyingEntry>,
}

#[derive(Debug, Deserialize)]
struct QualifyingEntry {
    #[serde(rename = "Driver")]
    driver: ApiDriver,
}

#[derive(Debug, Deserialize)]
struct ResultRace {
    #[serde(rename = "raceName")]
    race_name: String,
    #[serde(rename = "Results")]
    results: Vec<ClassificationEntry>,
}

#[derive(Debug, Deserialize)]
struct ClassificationEntry {
    position: String,
    #[serde(rename = "Driver")]
    driver: ApiDriver,
}

/// Fetch eligible uppercase 3-letter driver codes for `season` round `round`
///
/// Merges drivers who have participated in `season` with the round's qualifying
/// grid (covering round 1 after qualifying and midseason debutants). Before the
/// season opener has any recorded sessions, falls back to the previous season's
/// roster so predictions stay open before round 1.
///
/// # Errors
///
/// Returns an error if a Jolpica request or JSON decode fails, or if no driver
/// codes are available from either the target season or the fallback season.
pub async fn fetch_driver_roster(
    client: &Client,
    season: u32,
    round: u32,
) -> Result<HashSet<String>> {
    resolve_driver_roster(
        season,
        |year| fetch_season_drivers(client, year),
        || fetch_round_qualifying_drivers(client, season, round),
    )
    .await
}

async fn resolve_driver_roster<SeasonFn, SeasonFut, QualiFn, QualiFut>(
    season: u32,
    fetch_season: SeasonFn,
    fetch_qualifying: QualiFn,
) -> Result<HashSet<String>>
where
    SeasonFn: Fn(u32) -> SeasonFut,
    SeasonFut: Future<Output = Result<HashSet<String>>>,
    QualiFn: FnOnce() -> QualiFut,
    QualiFut: Future<Output = Result<HashSet<String>>>,
{
    let (mut season_drivers, qualifying_drivers) =
        tokio::try_join!(fetch_season(season), fetch_qualifying())?;
    season_drivers.extend(qualifying_drivers);
    if !season_drivers.is_empty() {
        return Ok(season_drivers);
    }

    if let Some(previous_season) = season.checked_sub(1).filter(|&year| year > 0) {
        let fallback = fetch_season(previous_season).await?;
        if !fallback.is_empty() {
            return Ok(fallback);
        }
    }

    Err(F1Error::MissingDrivers)
}

async fn fetch_season_drivers(client: &Client, season: u32) -> Result<HashSet<String>> {
    let url = format!("{API_BASE_URL}/{season}/drivers.json?limit=100");
    let data = fetch_jolpica::<DriversMrData>(client, &url, "the F1 drivers").await?;
    Ok(normalize_driver_codes(data.driver_table.drivers))
}

async fn fetch_round_qualifying_drivers(
    client: &Client,
    season: u32,
    round: u32,
) -> Result<HashSet<String>> {
    let url = format!("{API_BASE_URL}/{season}/{round}/qualifying.json?limit=100");
    let races = fetch_races::<QualifyingRace>(client, &url, "the F1 drivers").await?;
    Ok(normalize_driver_codes(
        races
            .into_iter()
            .flat_map(|race| race.qualifying_results)
            .map(|entry| entry.driver),
    ))
}

/// Fetch the official podium for `season` round `round` from Jolpica
///
/// Returns `Ok(None)` when the race has not finished yet or does not have a
/// complete three-driver podium with codes.
///
/// # Errors
///
/// Returns an error if the HTTP request or JSON decoding fails.
pub async fn fetch_race_result(
    client: &Client,
    season: u32,
    round: u32,
) -> Result<Option<RaceResult>> {
    let url = format!("{API_BASE_URL}/{season}/{round}/results.json?limit=3");
    let races = fetch_races::<ResultRace>(client, &url, "F1 race results").await?;
    Ok(extract_race_result(season, round, races))
}

fn normalize_driver_codes(drivers: impl IntoIterator<Item = ApiDriver>) -> HashSet<String> {
    drivers
        .into_iter()
        .filter_map(|driver| driver.code)
        .map(|code| code.trim().to_ascii_uppercase())
        .filter(|code| !code.is_empty())
        .collect()
}

fn extract_race_result(season: u32, round: u32, races: Vec<ResultRace>) -> Option<RaceResult> {
    let race = races.into_iter().next()?;
    let (mut p1, mut p2, mut p3) = (None, None, None);

    for entry in race.results {
        let Some(code) = entry.driver.code else {
            continue;
        };
        match entry.position.as_str() {
            "1" => p1 = Some(code),
            "2" => p2 = Some(code),
            "3" => p3 = Some(code),
            _ => {}
        }
    }

    let podium = Podium::new(&p1?, &p2?, &p3?).ok()?;
    Some(RaceResult {
        season,
        round,
        race_name: race.race_name,
        podium,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{JolpicaResponse, RaceTableData};
    use claims::{assert_err, assert_none, assert_ok, assert_some};

    fn codes(items: &[&str]) -> HashSet<String> {
        items.iter().map(|&code| code.to_owned()).collect()
    }

    #[test]
    fn decodes_jolpica_drivers_and_normalizes_codes() {
        let response = assert_ok!(serde_json::from_str::<JolpicaResponse<DriversMrData>>(
            r#"{
                "MRData": { "DriverTable": { "season": "2026", "Drivers": [
                    { "driverId": "max_verstappen", "code": "ver" },
                    { "driverId": "norris", "code": "NOR" },
                    { "driverId": "reserve" }
                ] } }
            }"#,
        ));

        assert_eq!(
            normalize_driver_codes(response.mr_data.driver_table.drivers),
            codes(&["VER", "NOR"])
        );
    }

    #[test]
    fn decodes_jolpica_qualifying_drivers() {
        let response = assert_ok!(serde_json::from_str::<
            JolpicaResponse<RaceTableData<QualifyingRace>>,
        >(
            r#"{
                "MRData": { "RaceTable": { "season": "2026", "round": "1", "Races": [{
                    "QualifyingResults": [
                        { "Driver": { "code": "rus" } },
                        { "Driver": { "code": "ANT" } },
                        { "Driver": {} }
                    ]
                }] } }
            }"#,
        ));

        let drivers = response
            .mr_data
            .race_table
            .races
            .into_iter()
            .flat_map(|race| race.qualifying_results)
            .map(|entry| entry.driver);
        assert_eq!(normalize_driver_codes(drivers), codes(&["RUS", "ANT"]));
    }

    #[tokio::test]
    async fn resolve_roster_merges_qualifying_debutant_into_season_drivers() {
        let roster = assert_ok!(
            resolve_driver_roster(
                2026,
                |year| async move {
                    assert_eq!(year, 2026);
                    Ok(codes(&["VER", "NOR"]))
                },
                || async { Ok(codes(&["NOR", "COL"])) },
            )
            .await
        );
        assert_eq!(roster, codes(&["VER", "NOR", "COL"]));
    }

    #[tokio::test]
    async fn resolve_roster_falls_back_to_previous_season_before_opener() {
        let roster = assert_ok!(
            resolve_driver_roster(
                2027,
                |year| async move {
                    Ok(if year == 2026 {
                        codes(&["VER", "LEC"])
                    } else {
                        HashSet::new()
                    })
                },
                || async { Ok(HashSet::new()) },
            )
            .await
        );
        assert_eq!(roster, codes(&["VER", "LEC"]));
    }

    #[tokio::test]
    async fn resolve_roster_errors_when_target_and_fallback_are_both_empty() {
        let err = assert_err!(
            resolve_driver_roster(
                2027,
                |_| async { Ok(HashSet::new()) },
                || async { Ok(HashSet::new()) },
            )
            .await
        );
        assert!(matches!(err, F1Error::MissingDrivers));
    }

    #[test]
    fn decodes_jolpica_race_podium_results() {
        let response = assert_ok!(serde_json::from_str::<
            JolpicaResponse<RaceTableData<ResultRace>>,
        >(
            r#"{
                "MRData": { "RaceTable": { "season": "2026", "round": "1", "Races": [{
                    "season": "2026", "round": "1", "raceName": "Australian Grand Prix",
                    "Results": [
                        { "position": "1", "Driver": { "code": "RUS" } },
                        { "position": "2", "Driver": { "code": "ANT" } },
                        { "position": "3", "Driver": { "code": "LEC" } }
                    ]
                }] } }
            }"#,
        ));

        let result = assert_some!(extract_race_result(
            2026,
            1,
            response.mr_data.race_table.races
        ));
        assert_eq!(result.season, 2026);
        assert_eq!(result.round, 1);
        assert_eq!(result.race_name, "Australian Grand Prix");
        assert_eq!(result.podium.as_array(), ["RUS", "ANT", "LEC"]);
    }

    #[test]
    fn returns_none_when_race_has_no_results_yet() {
        let response = assert_ok!(serde_json::from_str::<
            JolpicaResponse<RaceTableData<ResultRace>>,
        >(
            r#"{ "MRData": { "RaceTable": { "season": "2026", "round": "24", "Races": [] } } }"#,
        ));
        assert_none!(extract_race_result(
            2026,
            24,
            response.mr_data.race_table.races
        ));
    }
}
