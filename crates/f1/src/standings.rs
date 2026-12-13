use crate::{
    API_BASE_URL,
    error::{F1Error, Result},
    fetch_jolpica, position_medal,
};
use reqwest::Client;
use serde::Deserialize;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct StandingsMrData<T> {
    standings_table: StandingsTable<T>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct StandingsTable<T> {
    standings_lists: Vec<StandingsList<T>>,
}

#[derive(Debug, Deserialize)]
struct StandingsList<T> {
    season: String,
    round: String,
    #[serde(alias = "DriverStandings", rename = "ConstructorStandings")]
    standings: Vec<T>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DriverStanding {
    position: String,
    points: String,
    #[serde(rename = "Driver")]
    driver: Driver,
    #[serde(rename = "Constructors")]
    constructors: Vec<Constructor>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Driver {
    family_name: String,
    code: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConstructorStanding {
    position: String,
    points: String,
    #[serde(rename = "Constructor")]
    constructor: Constructor,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Constructor {
    name: String,
}

/// Fetch and format the current F1 driver and constructor standings.
///
/// # Errors
///
/// Returns an error if either API request fails or no standings are available.
pub async fn standings_message(client: &Client) -> Result<String> {
    let (drivers, constructors) = tokio::try_join!(
        fetch_standings::<DriverStanding>(client, "driverStandings"),
        fetch_standings::<ConstructorStanding>(client, "constructorStandings"),
    )?;

    if drivers.standings.is_empty() || constructors.standings.is_empty() {
        return Err(F1Error::MissingStandings);
    }

    Ok(format!(
        "{}\n\n{}",
        format_driver_standings(&drivers),
        format_constructor_standings(&constructors.standings),
    ))
}

async fn fetch_standings<T>(client: &Client, endpoint: &str) -> Result<StandingsList<T>>
where
    T: for<'de> Deserialize<'de>,
{
    let url = format!("{API_BASE_URL}/current/{endpoint}.json?limit=40");
    fetch_jolpica::<StandingsMrData<T>>(client, &url, "the F1 standings")
        .await?
        .standings_table
        .standings_lists
        .into_iter()
        .next()
        .ok_or(F1Error::MissingStandings)
}

fn format_standing_line(position: &str, label: &str, points: &str) -> String {
    let medal = position.parse().map_or("", position_medal);
    format!("{medal}{position}. {label} – {points} pts")
}

fn format_standings_section<T>(
    header: String,
    items: &[T],
    format_row: impl Fn(&T) -> String,
) -> String {
    let mut lines = Vec::with_capacity(items.len().saturating_add(1));
    lines.push(header);
    lines.extend(items.iter().map(format_row));
    lines.join("\n")
}

fn format_driver_standings(list: &StandingsList<DriverStanding>) -> String {
    format_standings_section(
        format!("🏆 F1 Standings – {}, round {}", list.season, list.round),
        &list.standings,
        |standing| {
            let name = standing
                .driver
                .code
                .as_deref()
                .unwrap_or(&standing.driver.family_name);
            let label = standing
                .constructors
                .first()
                .map_or_else(|| name.to_owned(), |c| format!("{name} ({})", c.name));
            format_standing_line(&standing.position, &label, &standing.points)
        },
    )
}

fn format_constructor_standings(standings: &[ConstructorStanding]) -> String {
    format_standings_section("🏗️ Constructors".to_owned(), standings, |standing| {
        format_standing_line(
            &standing.position,
            &standing.constructor.name,
            &standing.points,
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use claims::{assert_none, assert_ok, assert_some};

    #[test]
    fn decodes_jolpica_driver_standings_response() {
        let list = assert_ok!(serde_json::from_str::<StandingsList<DriverStanding>>(
            r#"{
                "season": "2026",
                "round": "12",
                "DriverStandings": [
                    {
                        "position": "1",
                        "points": "242",
                        "wins": "8",
                        "Driver": { "driverId": "antonelli", "givenName": "Kimi", "familyName": "Antonelli", "code": "ANT" },
                        "Constructors": [{"constructorId": "mercedes", "name": "Mercedes"}]
                    },
                    {
                        "position": "2",
                        "points": "183",
                        "wins": "3",
                        "Driver": { "driverId": "russell", "givenName": "George", "familyName": "Russell" },
                        "Constructors": [{"constructorId": "mercedes", "name": "Mercedes"}]
                    }
                ]
            }"#,
        ));

        assert_eq!((list.season.as_str(), list.round.as_str()), ("2026", "12"));
        let first = assert_some!(list.standings.first());
        assert_eq!(
            (first.position.as_str(), first.points.as_str()),
            ("1", "242")
        );
        assert_eq!(first.driver.code.as_deref(), Some("ANT"));
        assert_eq!(
            first.constructors.first().map(|c| c.name.as_str()),
            Some("Mercedes")
        );
        assert_none!(assert_some!(list.standings.get(1)).driver.code.as_ref());
    }

    #[test]
    fn decodes_jolpica_constructor_standings_response() {
        let list = assert_ok!(serde_json::from_str::<StandingsList<ConstructorStanding>>(
            r#"{
                "season": "2026",
                "round": "12",
                "ConstructorStandings": [
                    {
                        "position": "1",
                        "points": "425",
                        "wins": "11",
                        "Constructor": {"constructorId": "mercedes", "name": "Mercedes"}
                    }
                ]
            }"#,
        ));

        assert_eq!((list.season.as_str(), list.round.as_str()), ("2026", "12"));
        let first = assert_some!(list.standings.first());
        assert_eq!(
            (
                first.position.as_str(),
                first.points.as_str(),
                first.constructor.name.as_str()
            ),
            ("1", "425", "Mercedes")
        );
    }

    #[test]
    fn format_driver_standings_uses_medals_codes_and_header() {
        let driver = |position: &str, points: &str, code: Option<&str>| DriverStanding {
            position: position.to_owned(),
            points: points.to_owned(),
            driver: Driver {
                family_name: "Antonelli".to_owned(),
                code: code.map(str::to_owned),
            },
            constructors: vec![Constructor {
                name: "Mercedes".to_owned(),
            }],
        };
        let list = StandingsList {
            season: "2026".to_owned(),
            round: "12".to_owned(),
            standings: vec![
                driver("1", "242", Some("ANT")),
                driver("2", "183", Some("RUS")),
                driver("3", "183", None),
                driver("4", "170", None),
            ],
        };

        assert_eq!(
            format_driver_standings(&list),
            "🏆 F1 Standings – 2026, round 12\n\
             🥇 1. ANT (Mercedes) – 242 pts\n\
             🥈 2. RUS (Mercedes) – 183 pts\n\
             🥉 3. Antonelli (Mercedes) – 183 pts\n\
             4. Antonelli (Mercedes) – 170 pts"
        );
    }

    #[test]
    fn format_constructor_standings_uses_medals() {
        let standings = vec![
            ConstructorStanding {
                position: "1".to_owned(),
                points: "425".to_owned(),
                constructor: Constructor {
                    name: "Mercedes".to_owned(),
                },
            },
            ConstructorStanding {
                position: "2".to_owned(),
                points: "338".to_owned(),
                constructor: Constructor {
                    name: "Ferrari".to_owned(),
                },
            },
        ];

        assert_eq!(
            format_constructor_standings(&standings),
            "🏗️ Constructors\n\
             🥇 1. Mercedes – 425 pts\n\
             🥈 2. Ferrari – 338 pts"
        );
    }
}
