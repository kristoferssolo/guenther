//! The last slide: the Chat Constructors' Championship.

use crate::{
    album::{
        canvas::{BODY, BODY_BOLD, Slide, TableRow, thousands},
        slides::Context,
        theme::{Theme, ink_on},
    },
    report::{Championship, ChampionshipEntry},
    stats::countback,
};
use std::collections::HashMap;

/// Rows shown in the standings table; the reader's row is kept if lower.
const STANDINGS_ROWS: usize = 10;

/// The Chat Constructors' Championship and who led after each round.
pub fn championship(context: &Context) -> Slide {
    let mut slide = context.slide(Theme::carbon(context.livery), 5);
    let theme = slide.theme;
    let championship = &context.report.group.championship;
    let standings = &championship.standings;
    slide.heading("CHAT CONSTRUCTORS' CHAMPIONSHIP");
    let Some(leader) = standings.first() else {
        slide.paragraph("No completed rounds yet.", BODY, theme.ink);
        return slide;
    };

    let mine = context.standing().map(|(place, _)| place);
    let mut shown: Vec<usize> = (1..=standings.len().min(STANDINGS_ROWS)).collect();
    if let Some(place) = mine.filter(|&place| place > STANDINGS_ROWS) {
        shown.pop();
        shown.push(place);
    }
    let rows: Vec<TableRow> = shown
        .iter()
        .filter_map(|&place| {
            let entry = standings.get(place.saturating_sub(1))?;
            let gap = leader.points.saturating_sub(entry.points);
            let me = entry.user_id == context.person.user_id;
            Some(TableRow {
                cells: vec![
                    place.to_string(),
                    entry.name.clone(),
                    thousands(entry.wins),
                    thousands(entry.points),
                    if place == 1 {
                        String::new()
                    } else {
                        format!("-{}", thousands(gap))
                    },
                ],
                tick: Some(context.member_livery(entry.user_id)),
                color: if me { theme.you } else { theme.ink },
                bold: me,
            })
        })
        .collect();
    slide.table(
        &["Pos", "Name", "Wins", "Pts", "Gap"],
        &rows,
        &[72, 162, 748, 878, 1_008],
    );
    slide.gap(16);

    let leaders = leaders(championship);
    let changes = leaders
        .windows(2)
        .filter(|pair| {
            pair.first().map(|entry| entry.user_id) != pair.get(1).map(|entry| entry.user_id)
        })
        .count();
    let summary = standings.get(1).map_or_else(
        || format!("{} leads the chat.", leader.name),
        |second| {
            format!(
                "{} beat {} by {}. Lead changed {} times.",
                leader.name,
                second.name,
                thousands(leader.points.saturating_sub(second.points)),
                changes
            )
        },
    );
    slide.paragraph(&summary, BODY, theme.dim);
    slide.gap(16);
    slide.rule(2, theme.ink);

    slide.paragraph("LEADER AFTER EACH ROUND", BODY_BOLD, theme.ink);
    let cells: Vec<_> = leaders
        .iter()
        .map(|entry| {
            let fill = context.member_livery(entry.user_id);
            let initial = entry.name.chars().next().unwrap_or('?').to_string();
            (initial, fill, ink_on(fill))
        })
        .collect();
    slide.strip(&cells, 48);
    slide
}

/// The championship leader after each completed round, ranked like the final
/// standings on results so far: points, then countback on weekend positions,
/// then name, then user id. Matches the Mini App's leader row.
fn leaders(championship: &Championship) -> Vec<&ChampionshipEntry> {
    let standings = &championship.standings;
    let index_by_user: HashMap<i64, usize> = standings
        .iter()
        .enumerate()
        .map(|(index, entry)| (entry.user_id, index))
        .collect();
    let results_by_round: HashMap<u32, usize> = championship
        .results
        .iter()
        .enumerate()
        .map(|(index, result)| (result.round, index))
        .collect();
    let mut finishes: Vec<Vec<u32>> = vec![Vec::new(); standings.len()];
    let mut leaders = Vec::with_capacity(championship.rounds.len());
    for (index, round) in championship.rounds.iter().enumerate() {
        if let Some(result) = results_by_round
            .get(round)
            .and_then(|&result_index| championship.results.get(result_index))
        {
            for finisher in &result.finishers {
                if let Some(&driver_index) = index_by_user.get(&finisher.user_id)
                    && let Some(positions) = finishes.get_mut(driver_index)
                {
                    let insert_at = positions.partition_point(|&pos| pos < finisher.position);
                    positions.insert(insert_at, finisher.position);
                }
            }
        }
        let points = |entry: &ChampionshipEntry| entry.progression.get(index).copied().unwrap_or(0);
        let leader = standings.iter().zip(&finishes).min_by(
            |(left, left_finishes), (right, right_finishes)| {
                points(right)
                    .cmp(&points(left))
                    .then_with(|| countback(left_finishes, right_finishes))
                    .then_with(|| left.name.cmp(&right.name))
                    .then_with(|| left.user_id.cmp(&right.user_id))
            },
        );
        if let Some((entry, _)) = leader {
            leaders.push(entry);
        }
    }
    leaders
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::report::{Finisher, RoundResult};

    fn entry(user_id: i64, name: &str, progression: &[u32]) -> ChampionshipEntry {
        ChampionshipEntry {
            user_id,
            name: name.to_owned(),
            points: progression.last().copied().unwrap_or(0),
            wins: 0,
            progression: progression.to_vec(),
        }
    }

    fn result(round: u32, finishers: &[i64]) -> RoundResult {
        RoundResult {
            round,
            finishers: finishers
                .iter()
                .zip(1..)
                .map(|(&user_id, position)| Finisher {
                    user_id,
                    position,
                    messages: 1,
                    points: 0,
                })
                .collect(),
        }
    }

    #[test]
    fn leaders_break_ties_on_results_so_far() {
        // Level after round 1, where Bob finished ahead; Ann leads the final
        // standings after round 2.
        let championship = Championship {
            rounds: vec![1, 2],
            standings: vec![entry(1, "Ann", &[18, 43]), entry(2, "Bob", &[18, 36])],
            results: vec![result(1, &[2, 1]), result(2, &[1, 2])],
        };

        let leaders: Vec<_> = leaders(&championship)
            .iter()
            .map(|entry| entry.name.as_str())
            .collect();
        assert_eq!(leaders, ["Bob", "Ann"]);
    }
}
