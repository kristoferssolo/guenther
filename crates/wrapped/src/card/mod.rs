//! A person's season on one card to share in Telegram, drawn with the bingo
//! card's bitmap font and rectangle fills.
//!
//! It names no other member, since it can be shared outside the chat.

mod canvas;
mod theme;

use crate::{
    card::{
        canvas::{Canvas, thousands},
        theme::{Theme, livery},
    },
    report::{ChampionshipEntry, PersonReport, Seat, WrappedReport},
};
use image::{DynamicImage, ImageError, codecs::jpeg::JpegEncoder};

pub use crate::card::canvas::{HEIGHT, WIDTH};

/// High enough that text edges stay clean
const JPEG_QUALITY: u8 = 92;

const RESERVE_QUIP: &str = "Barely warmed the tyres this year, so speak up next season.";

/// The caption of `person`'s card
pub fn caption(report: &WrappedReport, person: &PersonReport) -> String {
    match person.seat {
        Seat::Race(_) => format!("{}, your {}.", person.name, report.season),
        Seat::Reserve => format!("{}, your {}: Reserve Driver.", person.name, report.season),
    }
}

/// Render `person`'s card as a JPEG, the format Telegram requires for photos
/// shared by URL
///
/// # Errors
///
/// Returns an error when the card fails to encode.
pub fn render_jpeg(report: &WrappedReport, person: &PersonReport) -> Result<Vec<u8>, ImageError> {
    let rgb = DynamicImage::ImageRgba8(draw(report, person).finish()).into_rgb8();
    let mut output = Vec::with_capacity(128 * 1024);
    JpegEncoder::new_with_quality(&mut output, JPEG_QUALITY).encode_image(&rgb)?;
    Ok(output)
}

/// Draw the card: their championship place first, then the season's figures.
///
/// People below the activity thresholds are Reserve Drivers instead of a
/// place, and people without one lead with their messages.
fn draw(report: &WrappedReport, person: &PersonReport) -> Canvas {
    let rounds = format!("{} rounds", report.completed_rounds);
    let mut card = Canvas::new(
        Theme::livery(livery(person.livery.as_ref())),
        report.season,
        (&rounds, "Fri-Sun"),
    );
    card.hero(&person.name.to_uppercase(), 4);
    card.gap(12);

    let messages = thousands(person.messages);
    let attended = format!(
        "{}/{}",
        person.attendance.weekends, person.attendance.rounds
    );
    let standing = match person.seat {
        Seat::Race(_) => standing(report, person.user_id),
        Seat::Reserve => None,
    };
    if let Some((place, entry)) = standing {
        let field = report.group.championship.standings.len();
        card.hero(&format!("P{place}"), 18);
        card.hero(&format!("OF {field} IN THE CHAT"), 2);
        card.figures(&[
            ("Messages", messages),
            ("Points", thousands(entry.points)),
            ("Weekend wins", thousands(entry.wins)),
            ("Rounds attended", attended),
        ]);
    } else if matches!(person.seat, Seat::Reserve) {
        card.hero("RESERVE DRIVER", 5);
        card.paragraph(RESERVE_QUIP);
        card.gap(28);
        card.figures(&[("Messages", messages), ("Rounds attended", attended)]);
    } else {
        card.hero(&messages, 10);
        card.hero("MESSAGES IN THE CHAT", 2);
        card.row("Rounds attended", &attended);
    }
    if let Some(driver) = &person.driver {
        card.row("Driver", &driver.name);
    }
    if let Some(team) = &person.team {
        card.row("Team", &team.name);
    }
    card
}

/// `user_id`'s place in the championship, from 1, and their entry
fn standing(report: &WrappedReport, user_id: i64) -> Option<(usize, &ChampionshipEntry)> {
    (1..)
        .zip(&report.group.championship.standings)
        .find(|(_, entry)| entry.user_id == user_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::report::{
        Attendance, Championship, DriverStats, GroupReport, Livery, Mention, ReplyPartner, Teammate,
    };
    use claims::{assert_ok, assert_some};
    use image::{GenericImageView, ImageFormat, Rgba};
    use rstest::rstest;

    const EDGARS: i64 = 2;
    const MARCIS: i64 = 4;
    const NEWCOMER: i64 = 5;
    const BLACK: Rgba<u8> = Rgba([0, 0, 0, 255]);
    const WHITE: Rgba<u8> = Rgba([255, 255, 255, 255]);

    fn mention(id: &str, name: &str) -> Mention {
        Mention {
            id: id.to_owned(),
            name: name.to_owned(),
            messages: 187,
        }
    }

    fn race() -> Seat {
        Seat::Race(Box::new(DriverStats {
            teammate: Teammate {
                replies_to: Some(ReplyPartner {
                    user_id: 1,
                    name: "Lauris".to_owned(),
                    replies: 318,
                }),
                replied_by: None,
            },
            ..DriverStats::default()
        }))
    }

    fn person(user_id: i64, name: &str, team: Option<Mention>, seat: Seat) -> PersonReport {
        PersonReport {
            user_id,
            name: name.to_owned(),
            messages: 4_812,
            attendance: Attendance {
                weekends: 2,
                rounds: 3,
            },
            driver: Some(mention("ALO", "Fernando Alonso")),
            livery: team.as_ref().map(|team| Livery {
                id: team.id.clone(),
                name: team.name.clone(),
            }),
            team,
            seat,
        }
    }

    /// A season with Edgars third in the championship, Mārcis a Reserve
    /// Driver and a newcomer without a place, all on `team`
    fn report(team: Option<Mention>) -> WrappedReport {
        let entry = |user_id, name: &str, points| ChampionshipEntry {
            user_id,
            name: name.to_owned(),
            points,
            wins: 1,
            progression: vec![points],
        };
        WrappedReport {
            season: 2026,
            completed_rounds: 3,
            people: vec![
                person(EDGARS, "Edgars", team.clone(), race()),
                person(MARCIS, "Mārcis", team.clone(), Seat::Reserve),
                person(NEWCOMER, "Newcomer", team, race()),
            ],
            group: GroupReport {
                championship: Championship {
                    standings: vec![
                        entry(1, "Lauris", 61),
                        entry(3, "Anna", 58),
                        entry(EDGARS, "Edgars", 40),
                        entry(MARCIS, "Mārcis", 2),
                    ],
                    ..Championship::default()
                },
                ..GroupReport::default()
            },
            ..WrappedReport::default()
        }
    }

    fn find(report: &WrappedReport, user_id: i64) -> &PersonReport {
        assert_some!(report.person(user_id))
    }

    #[rstest]
    #[case::place(
        EDGARS,
        &["GUENTHER WRAPPED 2026", "3 rounds", "Fri-Sun", "EDGARS", "P3", "OF 4 IN THE CHAT", "Messages", "4,812", "Points", "40", "Weekend wins", "1", "Rounds attended", "2/3", "Driver", "Fernando Alonso", "Team", "McLaren"]
    )]
    #[case::reserve(
        MARCIS,
        &["GUENTHER WRAPPED 2026", "3 rounds", "Fri-Sun", "MĀRCIS", "RESERVE DRIVER", "Barely warmed the tyres this year, so speak up next season.", "Messages", "4,812", "Rounds attended", "2/3", "Driver", "Fernando Alonso", "Team", "McLaren"]
    )]
    #[case::no_place(
        NEWCOMER,
        &["GUENTHER WRAPPED 2026", "3 rounds", "Fri-Sun", "NEWCOMER", "4,812", "MESSAGES IN THE CHAT", "Rounds attended", "2/3", "Driver", "Fernando Alonso", "Team", "McLaren"]
    )]
    fn shows_the_persons_season_and_nobody_else(#[case] user_id: i64, #[case] expected: &[&str]) {
        let report = report(Some(mention("mclaren", "McLaren")));
        assert_eq!(draw(&report, find(&report, user_id)).texts, expected);
    }

    #[rstest]
    #[case::light(Some(mention("mclaren", "McLaren")), [0xff, 0x80, 0x00, 255], BLACK)]
    #[case::dark(Some(mention("ferrari", "Ferrari")), [0xe8, 0x00, 0x2d, 255], WHITE)]
    #[case::no_livery(None, theme::NO_TEAM, WHITE)]
    fn wears_the_livery_with_readable_ink(
        #[case] team: Option<Mention>,
        #[case] livery: theme::Color,
        #[case] ink: Rgba<u8>,
    ) {
        let report = report(team);
        let image = draw(&report, find(&report, EDGARS)).finish();
        assert_eq!(image.get_pixel(0, 0).0, livery);
        assert!(image.pixels().any(|pixel| *pixel == ink));
    }

    #[test]
    fn renders_a_jpeg_of_the_card_size() {
        let report = report(None);
        let jpeg = assert_ok!(render_jpeg(&report, find(&report, EDGARS)));
        let image = assert_ok!(image::load_from_memory_with_format(
            &jpeg,
            ImageFormat::Jpeg
        ));
        assert_eq!(image.dimensions(), (WIDTH, HEIGHT));
    }

    #[test]
    #[ignore = "writes local visual previews"]
    fn wrapped_card_preview() {
        // Tests run from the crate directory; previews go to the workspace target
        let target = concat!(env!("CARGO_MANIFEST_DIR"), "/../../target");
        assert_ok!(std::fs::create_dir_all(target));
        let report = report(Some(mention("mclaren", "McLaren")));
        for (label, user_id) in [
            ("place", EDGARS),
            ("reserve", MARCIS),
            ("no-place", NEWCOMER),
        ] {
            let jpeg = assert_ok!(render_jpeg(&report, find(&report, user_id)));
            let path = format!("{target}/wrapped-card-{label}.jpg");
            assert_ok!(std::fs::write(path, jpeg));
        }
    }
}
