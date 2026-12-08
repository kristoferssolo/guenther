use crate::f1::{
    error::{F1Error, Result},
    predictions::scoring::Podium,
};
use reqwest::Client;
use serde::Deserialize;
use std::collections::HashSet;

const CURRENT_DRIVERS_URL: &str = "https://api.jolpi.ca/ergast/f1/current/drivers.json?limit=100";
const RESULTS_BASE_URL: &str = "https://api.jolpi.ca/ergast/f1";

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
struct DriversResponse {
    #[serde(rename = "MRData")]
    mr_data: DriversMrData,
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
#[serde(rename_all = "PascalCase")]
struct ResultsResponse {
    #[serde(rename = "MRData")]
    mr_data: ResultsMrData,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ResultsMrData {
    race_table: ResultsRaceTable,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ResultsRaceTable {
    races: Vec<ResultRace>,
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

/// Fetch the current season's uppercase 3-letter driver codes from Jolpica
///
/// # Errors
///
/// Returns an error if the request fails, the JSON cannot be decoded, or no
/// driver codes are returned.
pub async fn fetch_current_drivers(client: &Client) -> Result<HashSet<String>> {
    let response = client
        .get(CURRENT_DRIVERS_URL)
        .send()
        .await
        .map_err(F1Error::FetchDrivers)?
        .error_for_status()
        .map_err(F1Error::FetchDrivers)?
        .json::<DriversResponse>()
        .await
        .map_err(F1Error::DecodeDrivers)?;

    let codes = extract_driver_codes(response);
    if codes.is_empty() {
        return Err(F1Error::MissingDrivers);
    }

    Ok(codes)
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
    let url = format!("{RESULTS_BASE_URL}/{season}/{round}/results.json?limit=3");
    let response = client
        .get(url)
        .send()
        .await
        .map_err(F1Error::FetchResults)?
        .error_for_status()
        .map_err(F1Error::FetchResults)?
        .json::<ResultsResponse>()
        .await
        .map_err(F1Error::DecodeResults)?;

    Ok(extract_race_result(season, round, response))
}

fn extract_driver_codes(response: DriversResponse) -> HashSet<String> {
    response
        .mr_data
        .driver_table
        .drivers
        .into_iter()
        .filter_map(|driver| driver.code)
        .map(|code| code.trim().to_ascii_uppercase())
        .filter(|code| !code.is_empty())
        .collect()
}

fn extract_race_result(season: u32, round: u32, response: ResultsResponse) -> Option<RaceResult> {
    let race = response.mr_data.race_table.races.into_iter().next()?;
    let mut p1 = None;
    let mut p2 = None;
    let mut p3 = None;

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
    use claims::{assert_none, assert_ok, assert_some};

    #[test]
    fn decodes_jolpica_drivers_and_normalizes_codes() {
        let response = assert_ok!(serde_json::from_str::<DriversResponse>(
            r#"{
                "MRData": {
                    "DriverTable": {
                        "season": "2026",
                        "Drivers": [
                            { "driverId": "max_verstappen", "code": "ver" },
                            { "driverId": "norris", "code": "NOR" },
                            { "driverId": "reserve" }
                        ]
                    }
                }
            }"#,
        ));

        let codes = extract_driver_codes(response);
        assert_eq!(codes, HashSet::from(["VER".to_owned(), "NOR".to_owned()]));
    }

    #[test]
    fn decodes_jolpica_race_podium_results() {
        let response = assert_ok!(serde_json::from_str::<ResultsResponse>(
            r#"{
                "MRData": {
                    "RaceTable": {
                        "season": "2026",
                        "round": "1",
                        "Races": [{
                            "season": "2026",
                            "round": "1",
                            "raceName": "Australian Grand Prix",
                            "Results": [
                                { "position": "1", "Driver": { "code": "RUS" } },
                                { "position": "2", "Driver": { "code": "ANT" } },
                                { "position": "3", "Driver": { "code": "LEC" } }
                            ]
                        }]
                    }
                }
            }"#,
        ));

        let result = assert_some!(extract_race_result(2026, 1, response));
        assert_eq!(result.season, 2026);
        assert_eq!(result.round, 1);
        assert_eq!(result.race_name, "Australian Grand Prix");
        assert_eq!(result.podium.as_array(), ["RUS", "ANT", "LEC"]);
    }

    #[test]
    fn returns_none_when_race_has_no_results_yet() {
        let response = assert_ok!(serde_json::from_str::<ResultsResponse>(
            r#"{
                "MRData": {
                    "RaceTable": {
                        "season": "2026",
                        "round": "24",
                        "Races": []
                    }
                }
            }"#,
        ));

        assert_none!(extract_race_result(2026, 24, response));
    }
}
