//! Each person's livery: a team's colours, distinct from other members' while
//! teams last.

use crate::wrapped::{
    aliases::Team,
    report::{ChampionshipEntry, Livery, PersonReport},
};
use std::collections::HashMap;

/// Set every person's livery.
///
/// People rank by `standings`, then everyone else in `people` order. A
/// person keeps their most-mentioned team when nobody ranked above them
/// keeps it. Everyone else gets one of the least-worn teams, in an order
/// shuffled by a hash of their user id, so the result is the same for the
/// same report.
pub fn assign(people: &mut [PersonReport], standings: &[ChampionshipEntry], teams: &[Team]) {
    let rank: HashMap<i64, usize> = standings
        .iter()
        .enumerate()
        .map(|(index, entry)| (entry.user_id, index))
        .collect();
    let mut order: Vec<&mut PersonReport> = people.iter_mut().collect();
    order.sort_by_key(|person| rank.get(&person.user_id).copied().unwrap_or(usize::MAX));

    // Each team, its position as a hash input, and how many wear it
    let mut worn: Vec<(&Team, u64, u32)> = teams
        .iter()
        .zip(0_u64..)
        .map(|(team, slot)| (team, slot, 0))
        .collect();
    for person in &mut order {
        let own = person
            .team
            .as_ref()
            .and_then(|mention| worn.iter_mut().find(|(team, ..)| team.id == mention.id));
        if let Some((team, _, count)) = own
            && *count == 0
        {
            *count = 1;
            person.livery = Some(wear(team));
        }
    }
    for person in order.into_iter().filter(|person| person.livery.is_none()) {
        let seed = mix(person.user_id.cast_unsigned());
        let Some((team, _, count)) = worn
            .iter_mut()
            .min_by_key(|(_, slot, count)| (*count, mix(seed ^ *slot)))
        else {
            // No teams to wear
            return;
        };
        *count = count.saturating_add(1);
        person.livery = Some(wear(team));
    }
}

fn wear(team: &Team) -> Livery {
    Livery {
        id: team.id.clone(),
        name: team.name.clone(),
    }
}

/// The `SplitMix64` finalizer: a fixed hash, unlike the standard library's,
/// whose output may change between Rust releases.
const fn mix(value: u64) -> u64 {
    let mut value = value.wrapping_add(0x9e37_79b9_7f4a_7c15);
    value = (value ^ value.wrapping_shr(30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    value = (value ^ value.wrapping_shr(27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    value ^ value.wrapping_shr(31)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wrapped::{
        aliases::Aliases,
        report::{Attendance, Mention, Seat},
    };
    use claims::{assert_ok, assert_some};
    use std::collections::HashSet;

    fn teams() -> Vec<Team> {
        assert_ok!(Aliases::builtin()).teams().to_vec()
    }

    fn person(user_id: i64, team: Option<&str>) -> PersonReport {
        PersonReport {
            user_id,
            name: format!("Member {user_id}"),
            messages: 100,
            attendance: Attendance {
                weekends: 0,
                rounds: 0,
            },
            driver: None,
            team: team.map(|id| Mention {
                id: id.to_owned(),
                name: id.to_owned(),
                messages: 5,
            }),
            livery: None,
            seat: Seat::Reserve,
        }
    }

    fn standing(user_id: i64) -> ChampionshipEntry {
        ChampionshipEntry {
            user_id,
            name: format!("Member {user_id}"),
            points: 0,
            wins: 0,
            progression: Vec::new(),
        }
    }

    fn liveries(people: &[PersonReport]) -> Vec<String> {
        people
            .iter()
            .map(|person| assert_some!(person.livery.as_ref()).id.clone())
            .collect()
    }

    #[test]
    fn the_higher_ranked_member_keeps_a_shared_team() {
        // Listed by messages; the championship ranks 3 above 1 and 2
        let mut people = vec![
            person(1, Some("red_bull")),
            person(2, Some("red_bull")),
            person(3, Some("red_bull")),
            person(4, Some("ferrari")),
        ];
        assign(&mut people, &[standing(3), standing(1)], &teams());

        let ids = liveries(&people);
        let own = |index: usize| ids.get(index).map(String::as_str);
        assert_eq!((own(2), own(3)), (Some("red_bull"), Some("ferrari")));
        assert_eq!(ids.iter().collect::<HashSet<_>>().len(), 4);
        let leader = assert_some!(people.iter().find(|person| person.user_id == 3));
        assert_eq!(assert_some!(leader.livery.as_ref()).name, "Red Bull Racing");
    }

    #[test]
    fn a_random_pick_never_takes_a_lower_ranked_members_own_team() {
        // Picking in one pass would give member 6 Ferrari
        let mut people: Vec<PersonReport> = (1..=10).map(|id| person(id, None)).collect();
        people.push(person(11, Some("ferrari")));
        let standings: Vec<ChampionshipEntry> = (1..=11).map(standing).collect();
        assign(&mut people, &standings, &teams());

        let ids = liveries(&people);
        assert_eq!(ids.last().map(String::as_str), Some("ferrari"));
        assert_eq!(ids.iter().collect::<HashSet<_>>().len(), 11);
    }

    #[test]
    fn members_without_a_team_get_distinct_unused_liveries() {
        let mut people = vec![
            person(1, Some("mclaren")),
            person(2, None),
            person(3, None),
            person(4, Some("unknown_team")),
        ];
        let mut again = people.clone();
        assign(&mut people, &[], &teams());
        assign(&mut again, &[], &teams());

        let ids = liveries(&people);
        assert_eq!(ids.first().map(String::as_str), Some("mclaren"));
        assert_eq!(ids.iter().collect::<HashSet<_>>().len(), 4);
        assert_eq!(liveries(&again), ids);
    }

    #[test]
    fn with_more_members_than_teams_liveries_repeat_evenly() {
        let teams = teams();
        let mut people: Vec<PersonReport> =
            (1..=25).map(|id| person(id, Some("ferrari"))).collect();
        assign(&mut people, &[], &teams);

        let mut worn: HashMap<String, u32> = HashMap::new();
        for id in liveries(&people) {
            *worn.entry(id).or_default() += 1;
        }
        assert_eq!(worn.len(), teams.len());
        let counts: HashSet<u32> = worn.into_values().collect();
        assert!(counts.iter().all(|&count| count == 2 || count == 3));
    }

    #[test]
    fn without_teams_nobody_gets_a_livery() {
        let mut people = [person(1, Some("ferrari"))];
        assign(&mut people, &[], &[]);
        let [alone] = people;
        assert_eq!(alone.livery, None);
    }
}
