//! The album's slides, following the approved album mock. Every number on a
//! slide comes from the report.

mod championship;

use crate::{
    album::{
        PitWall,
        canvas::{BODY, Slide, thousands},
        theme::{Theme, livery},
    },
    report::{
        ChampionshipEntry, DriverStats, PersonReport, ReplyPartner, RoundSummary, TopFile,
        WrappedReport,
    },
};
use image::RgbaImage;
use std::{
    cmp::Reverse,
    sync::{Mutex, PoisonError},
    thread,
};

/// Slides in a full album.
pub const FULL_ALBUM: usize = 5;
/// Platforms shown in a link split before the rest count as `Other`.
const PLATFORMS: usize = 4;

const TEAMMATE_NONE: &str = "Nobody stayed in your slipstream long enough to be a teammate.";
const PIT_WALL_NONE: &str = "No stickers, no GIFs, just dry text like a stewards bulletin.";
const PARTS_SUPPLIER_NONE: &str = "You skipped link duty and left the pasting to everyone else.";
const DRIVER_NONE: &str = "Never mentioned a driver this season, so what are we watching?";
const RESERVE_QUIP: &str = "Barely warmed the tyres this year, so speak up next season.";

/// What the slides of one person share.
struct Context<'a> {
    report: &'a WrappedReport,
    person: &'a PersonReport,
    /// The person's livery.
    livery: [u8; 4],
    count: usize,
}

impl<'a> Context<'a> {
    fn new(report: &'a WrappedReport, person: &'a PersonReport, count: usize) -> Self {
        Self {
            report,
            person,
            livery: livery(person.livery.as_ref()),
            count,
        }
    }

    fn slide(&self, theme: Theme, index: usize) -> Slide {
        let rounds = format!("{} rounds, Fri-Sun", self.report.completed_rounds);
        Slide::new(
            theme,
            self.report.season,
            (index, self.count),
            (&self.person.name, &rounds),
        )
    }

    fn member_livery(&self, user_id: i64) -> [u8; 4] {
        livery(
            self.report
                .person(user_id)
                .and_then(|person| person.livery.as_ref()),
        )
    }

    /// The person's place in the championship, from 1, and their entry.
    fn standing(&self) -> Option<(usize, &'a ChampionshipEntry)> {
        self.report
            .group
            .championship
            .standings
            .iter()
            .enumerate()
            .find(|(_, entry)| entry.user_id == self.person.user_id)
            .map(|(index, entry)| (index.saturating_add(1), entry))
    }

    /// Each completed round with the person's messages that weekend.
    fn my_rounds(&self) -> Vec<(&'a RoundSummary, u32)> {
        let championship = &self.report.group.championship;
        championship
            .results
            .iter()
            .filter_map(|result| {
                let round = self
                    .report
                    .rounds
                    .iter()
                    .find(|round| round.round == result.round)?;
                let messages = result
                    .finishers
                    .iter()
                    .find(|finisher| finisher.user_id == self.person.user_id)
                    .map_or(0, |finisher| finisher.messages);
                Some((round, messages))
            })
            .collect()
    }
}

/// Draw and encode each slide independently, returning them in album order
pub fn full_album<T: Send>(
    report: &WrappedReport,
    person: &PersonReport,
    stats: &DriverStats,
    pit_wall: &PitWall,
    workers: usize,
    encode: impl Fn(Slide) -> T + Sync,
) -> Vec<T> {
    let context = Context::new(report, person, FULL_ALBUM);
    let slides: [&(dyn Fn() -> Slide + Sync); FULL_ALBUM] = [
        &|| identity(&context, stats),
        &|| grand_prix(&context, stats),
        &|| teammate(&context, stats, pit_wall),
        &|| links_and_driver(&context, stats),
        &|| championship::championship(&context),
    ];
    if workers <= 1 {
        return slides.into_iter().map(|draw| encode(draw())).collect();
    }

    let mut output = [const { None }; FULL_ALBUM];
    let jobs = Mutex::new(slides.into_iter().zip(&mut output));
    // Release the queue lock before drawing. Each worker owns its output slot
    let next = || jobs.lock().unwrap_or_else(PoisonError::into_inner).next();
    let work = || {
        while let Some((draw, slot)) = next() {
            *slot = Some(encode(draw()));
        }
    };
    thread::scope(|scope| {
        for _ in 1..workers.min(FULL_ALBUM) {
            if thread::Builder::new().spawn_scoped(scope, work).is_err() {
                break;
            }
        }
        // The caller drains any work left if the OS refused a thread
        work();
    });
    output.into_iter().flatten().collect()
}

/// The first slide of the full album.
pub fn full_cover(report: &WrappedReport, person: &PersonReport, stats: &DriverStats) -> Slide {
    identity(&Context::new(report, person, FULL_ALBUM), stats)
}

/// The short summary of `person`, below the activity thresholds.
pub fn reserve(report: &WrappedReport, person: &PersonReport) -> Slide {
    let context = Context::new(report, person, 1);
    let mut slide = context.slide(Theme::livery(context.livery), 1);
    let ink = slide.theme.ink;
    slide.heading("RESERVE DRIVER");
    slide.hero(&person.name.to_uppercase(), 4, ink);
    slide.hero(&format!("{} MESSAGES", thousands(person.messages)), 2, ink);
    slide.paragraph(RESERVE_QUIP, BODY, ink);
    slide.gap(24);
    let rule = slide.theme.rule;
    slide.rule(1, rule);
    let mut rows = vec![(
        "Rounds attended".to_owned(),
        format!(
            "{}/{}",
            person.attendance.weekends, person.attendance.rounds
        ),
    )];
    if let Some(driver) = &person.driver {
        rows.push((
            format!("Driver: {}", driver.name),
            thousands(driver.messages),
        ));
    }
    if let Some(team) = &person.team {
        rows.push((format!("Team: {}", team.name), thousands(team.messages)));
    }
    slide.rows(&rows);
    slide
}

/// Who they are: messages by kind and their season at a glance.
fn identity(context: &Context, stats: &DriverStats) -> Slide {
    let person = context.person;
    let mut slide = context.slide(Theme::livery(context.livery), 1);
    let ink = slide.theme.ink;
    slide.hero(&person.name.to_uppercase(), 4, ink);
    slide.hero(&format!("{} MESSAGES", thousands(person.messages)), 2, ink);
    let kinds = stats.kinds;
    let mut rows: Vec<(String, u32)> = [
        ("Text", kinds.text),
        ("Photos", kinds.photos),
        ("GIFs", kinds.gifs),
        ("Stickers", kinds.stickers),
        ("Videos", kinds.videos),
        ("Voice", kinds.voice),
        ("Video notes", kinds.video_notes),
        ("Other", kinds.other),
    ]
    .into_iter()
    .filter(|&(_, count)| count > 0)
    .map(|(label, count)| (label.to_owned(), count))
    .collect();
    rows.sort_by_key(|&(_, count)| Reverse(count));
    slide.bars(&rows);
    slide.gap(8);
    let rule = slide.theme.rule;
    slide.rule(1, rule);

    let mut figures = Vec::new();
    if stats.voice_seconds > 0 {
        figures.push(("Voice time".to_owned(), duration(stats.voice_seconds)));
    }
    let weekend_messages: u32 = context
        .my_rounds()
        .iter()
        .fold(0, |sum, &(_, messages)| sum.saturating_add(messages));
    figures.push(("On race weekends".to_owned(), thousands(weekend_messages)));
    figures.push((
        "Rounds attended".to_owned(),
        format!(
            "{}/{}",
            person.attendance.weekends, person.attendance.rounds
        ),
    ));
    if let Some((place, entry)) = context.standing() {
        figures.push((
            "Chat championship".to_owned(),
            format!("P{place}, {} pts", thousands(entry.points)),
        ));
        figures.push(("Weekend wins".to_owned(), thousands(entry.wins)));
    }
    slide.rows(&figures);
    slide
}

/// Their busiest race weekend and attendance.
fn grand_prix(context: &Context, stats: &DriverStats) -> Slide {
    let mut slide = context.slide(Theme::carbon(context.livery), 2);
    let theme = slide.theme;
    slide.heading("YOUR GRAND PRIX");
    let rounds = context.my_rounds();
    if let Some(grand_prix) = &stats.grand_prix {
        slide.hero(&short(&grand_prix.name).to_uppercase(), 4, theme.accent);
        slide.split_line(
            &format!("Round {}", grand_prix.round),
            &format!("{} msgs", thousands(grand_prix.messages)),
            (theme.ink, theme.accent),
        );
    } else {
        slide.paragraph("No messages on a race weekend yet.", BODY, theme.ink);
    }
    slide.gap(24);
    let best = stats.grand_prix.as_ref().map(|round| round.round);
    let columns: Vec<_> = rounds
        .iter()
        .map(|&(round, messages)| {
            let color = if Some(round.round) == best {
                theme.accent
            } else if messages == 0 {
                theme.dns
            } else {
                theme.ink
            };
            (round.round.to_string(), messages, color)
        })
        .collect();
    if !columns.is_empty() {
        slide.column_chart(&columns, 220);
    }

    let attendance = context.person.attendance;
    slide.heading_with_figure(
        "GRID ATTENDANCE",
        &format!("{}/{}", attendance.weekends, attendance.rounds),
        3,
    );
    let cells: Vec<_> = rounds
        .iter()
        .map(|&(round, messages)| {
            if messages == 0 {
                (short(&round.name).to_owned(), "DNS".to_owned(), theme.dns)
            } else {
                (
                    short(&round.name).to_owned(),
                    thousands(messages),
                    theme.ink,
                )
            }
        })
        .collect();
    slide.grid(&cells, 6, 76);
    slide
}

/// Their reply partners and favourite sticker and GIF.
fn teammate(context: &Context, stats: &DriverStats, pit_wall: &PitWall) -> Slide {
    let mate = &stats.teammate;
    let partner = mate.replies_to.as_ref().or(mate.replied_by.as_ref());
    let theme = partner.map_or_else(
        || Theme::carbon(context.livery),
        |partner| Theme::livery(context.member_livery(partner.user_id)),
    );
    let mut slide = context.slide(theme, 3);
    let ink = theme.ink;
    slide.heading("TEAMMATE");
    if let Some(partner) = partner {
        slide.hero(&partner.name.to_uppercase(), 4, ink);
        let row = |partner: Option<&ReplyPartner>| {
            partner.map(|partner| (partner.name.clone(), thousands(partner.replies)))
        };
        slide.columns([
            ("You reply to", row(mate.replies_to.as_ref())),
            ("Replies to you", row(mate.replied_by.as_ref())),
        ]);
    } else {
        slide.paragraph(TEAMMATE_NONE, BODY, ink);
    }
    slide.gap(16);
    slide.rule(1, theme.rule);

    slide.heading("PIT WALL");
    let kinds = &stats.kinds;
    if kinds.stickers == 0 && kinds.gifs == 0 {
        slide.paragraph(PIT_WALL_NONE, BODY, ink);
        return slide;
    }
    // Without a favourite, such as when no sticker reached the minimum uses,
    // the count still shows.
    draw_pit_item(
        &mut slide,
        stats.top_sticker.as_ref(),
        pit_wall.sticker.as_ref(),
        kinds.stickers,
        "STICKER",
        true,
    );
    draw_pit_item(
        &mut slide,
        stats.top_gif.as_ref(),
        pit_wall.gif.as_ref(),
        kinds.gifs,
        "GIF",
        false,
    );
    slide
}

fn draw_pit_item(
    slide: &mut Slide,
    top: Option<&TopFile>,
    still: Option<&RgbaImage>,
    total: u32,
    noun: &str,
    gap_after: bool,
) {
    let theme = slide.theme;
    if let Some(file) = top {
        let figure = format!("x{} {noun}", thousands(file.uses));
        let set = file
            .sticker_set_name
            .as_ref()
            .map(|set| format!("From {set}"));
        if let Some(still) = still {
            slide.still(still, &figure, set.as_deref());
            return;
        }
        slide.hero(&figure, 2, theme.ink);
        if let Some(set) = &set {
            slide.paragraph(set, BODY, theme.dim);
        }
    } else if total > 0 {
        slide.hero(&sent(total, noun), 2, theme.ink);
    } else {
        return;
    }
    if gap_after {
        slide.gap(16);
    }
}

/// `count` of `noun`, such as "312 STICKERS"
fn sent(count: u32, noun: &str) -> String {
    let plural = if count == 1 { "" } else { "S" };
    format!("{} {noun}{plural}", thousands(count))
}

/// Their links and most-mentioned driver and team.
fn links_and_driver(context: &Context, stats: &DriverStats) -> Slide {
    let person = context.person;
    let mut slide = context.slide(Theme::carbon(context.livery), 4);
    let theme = slide.theme;
    let supplier = &stats.parts_supplier;
    slide.heading_with_figure(
        "PARTS SUPPLIER",
        &format!("{} LINKS", thousands(supplier.links)),
        2,
    );
    if supplier.links == 0 {
        slide.paragraph(PARTS_SUPPLIER_NONE, BODY, theme.ink);
    } else {
        let mut parts: Vec<(String, u32)> = supplier
            .platforms
            .iter()
            .take(PLATFORMS)
            .map(|platform| (platform.platform.clone(), platform.links))
            .collect();
        let shown = parts
            .iter()
            .fold(0_u32, |sum, (_, links)| sum.saturating_add(*links));
        let rest = supplier.links.saturating_sub(shown);
        if rest > 0 {
            parts.push(("Other".to_owned(), rest));
        }
        slide.stacked(&parts, supplier.links);
    }
    slide.rows(&[("Reposts".to_owned(), thousands(supplier.reposts))]);
    slide.gap(8);
    slide.rule(1, theme.rule);

    slide.heading("YOUR DRIVER");
    if let Some(driver) = &person.driver {
        slide.hero_pair(&driver.id, &thousands(driver.messages), 4);
        slide.split_line(&driver.name, "mentions", (theme.ink, theme.dim));
    } else {
        slide.paragraph(DRIVER_NONE, BODY, theme.ink);
    }
    slide.gap(12);
    let mut rows = Vec::new();
    if let Some(team) = &person.team {
        rows.push((format!("Team: {}", team.name), thousands(team.messages)));
    }
    if let Some(predictions) = stats.predictions {
        rows.push((
            "Predictions league".to_owned(),
            format!(
                "P{} of {}, {} pts",
                predictions.position,
                predictions.players,
                thousands(predictions.points)
            ),
        ));
    }
    slide.rows(&rows);
    slide
}

/// A round name without ` Grand Prix`, such as `Australian`.
fn short(name: &str) -> &str {
    name.strip_suffix(" Grand Prix").unwrap_or(name)
}

/// `seconds` as `m:ss`, or `h:mm:ss` from an hour.
fn duration(seconds: u32) -> String {
    let hours = seconds / 3_600;
    let minutes = seconds % 3_600 / 60;
    let seconds = seconds % 60;
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_voice_time() {
        assert_eq!(duration(2_832), "47:12");
        assert_eq!(duration(3_723), "1:02:03");
    }
}
