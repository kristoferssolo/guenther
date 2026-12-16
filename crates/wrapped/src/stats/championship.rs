use crate::{
    report::{Championship, ChampionshipEntry, Finisher, RoundResult},
    stats::{
        Tally, count,
        person::{PersonTally, WeekendTally},
    },
};
use std::{
    cmp::Ordering,
    collections::{HashMap, HashSet},
};

/// Championship points for first to tenth place in a race weekend.
const POINTS: [u32; 10] = [25, 18, 15, 12, 10, 8, 6, 4, 2, 1];

impl Tally<'_> {
    /// Score each completed weekend among the eligible people. More messages
    /// place higher; on a tie, whoever reached the count first does.
    pub(super) fn championship(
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
        let driver_index_by_user: HashMap<i64, usize> = drivers
            .iter()
            .enumerate()
            .map(|(index, (user_id, _))| (*user_id, index))
            .collect();
        let mut points: Vec<Vec<u32>> = (0..drivers.len())
            .map(|_| Vec::with_capacity(completed.len()))
            .collect();
        let mut positions_by_driver: Vec<Vec<u32>> = vec![Vec::new(); drivers.len()];
        let mut round_points = vec![0_u32; drivers.len()];
        let mut results = Vec::with_capacity(completed.len());
        let mut rounds = Vec::with_capacity(completed.len());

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
            round_points.fill(0);
            for finisher in &finishers {
                if let Some(&driver_index) = driver_index_by_user.get(&finisher.user_id) {
                    if let Some(slot) = round_points.get_mut(driver_index) {
                        *slot = finisher.points;
                    }
                    if let Some(positions) = positions_by_driver.get_mut(driver_index) {
                        positions.push(finisher.position);
                    }
                }
            }
            for (totals, &scored) in points.iter_mut().zip(&round_points) {
                let previous = totals.last().copied().unwrap_or(0);
                totals.push(previous.saturating_add(scored));
            }
            rounds.push(weekend.round);
            results.push(RoundResult {
                round: weekend.round,
                finishers,
            });
        }

        let mut standings: Vec<(ChampionshipEntry, Vec<u32>)> = drivers
            .iter()
            .zip(points)
            .zip(positions_by_driver)
            .map(|(((user_id, person), progression), mut positions)| {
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
    use crate::{
        report::Seat,
        stats::test_helpers::{ALICE, BOB, CARL, compute, person, regulars, text},
    };
    use claims::assert_some;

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
}
