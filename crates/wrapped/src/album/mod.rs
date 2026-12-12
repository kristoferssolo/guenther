//! Wrapped as an album of still slides to send or share in Telegram, drawn
//! with the bingo card's bitmap font and rectangle fills.
//!
//! People with a race seat get the full album; people below the activity
//! thresholds get a one-slide short summary.

mod canvas;
mod slides;
mod theme;

use crate::report::{PersonReport, Seat, WrappedReport};
use image::{
    DynamicImage, ExtendedColorType, ImageEncoder, ImageError, ImageFormat, RgbaImage,
    codecs::{jpeg::JpegEncoder, png::PngEncoder},
};
use std::{num::NonZeroUsize, thread};
use tracing::warn;

pub use crate::album::canvas::{HEIGHT, WIDTH};

/// Quality of the JPEG cover; high enough that text edges stay clean.
const JPEG_QUALITY: u8 = 92;

/// One person's slides as PNGs, with the caption for the first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Album {
    pub caption: String,
    /// PNG files, `WIDTH` by `HEIGHT`, in order.
    pub slides: Vec<Vec<u8>>,
}

/// Stills of a person's favourite sticker and GIF, drawn beside their counts
/// on the Pit wall. Without one, the count shows alone.
#[derive(Debug, Clone, Default)]
pub struct PitWall {
    pub sticker: Option<RgbaImage>,
    pub gif: Option<RgbaImage>,
}

impl PitWall {
    /// Decode the PNG stills `sticker` and `gif`, leaving out any that fail.
    pub fn decode(sticker: Option<&[u8]>, gif: Option<&[u8]>) -> Self {
        let decode = |png: &[u8]| {
            image::load_from_memory_with_format(png, ImageFormat::Png)
                .inspect_err(|err| warn!(error = %err, "Failed to decode a Pit wall still"))
                .ok()
                .map(DynamicImage::into_rgba8)
        };
        Self {
            sticker: sticker.and_then(decode),
            gif: gif.and_then(decode),
        }
    }
}

/// The caption of `person`'s album.
pub fn caption(report: &WrappedReport, person: &PersonReport) -> String {
    match person.seat {
        Seat::Race(_) => format!("{}, your {}.", person.name, report.season),
        Seat::Reserve => format!("{}, your {}: Reserve Driver.", person.name, report.season),
    }
}

/// Render `person`'s album from `report`, with `pit_wall` stills.
///
/// # Errors
///
/// Returns an error when a slide fails to encode.
pub fn render(
    report: &WrappedReport,
    person: &PersonReport,
    pit_wall: &PitWall,
) -> Result<Album, ImageError> {
    let slides = match &person.seat {
        Seat::Race(stats) => {
            let workers = thread::available_parallelism().map_or(1, NonZeroUsize::get);
            slides::full_album(report, person, stats, pit_wall, workers, |slide| {
                encode_png(&slide.finish())
            })
            .into_iter()
            .collect::<Result<_, _>>()?
        }
        Seat::Reserve => vec![encode_png(&slides::reserve(report, person).finish())?],
    };
    Ok(Album {
        caption: caption(report, person),
        slides,
    })
}

/// Render the first slide of `person`'s album as a JPEG, the format Telegram
/// requires for photos shared by URL.
///
/// # Errors
///
/// Returns an error when the slide fails to encode.
pub fn render_cover_jpeg(
    report: &WrappedReport,
    person: &PersonReport,
) -> Result<Vec<u8>, ImageError> {
    let cover = match &person.seat {
        Seat::Race(stats) => slides::full_cover(report, person, stats),
        Seat::Reserve => slides::reserve(report, person),
    };
    let rgb = DynamicImage::ImageRgba8(cover.finish()).into_rgb8();
    let mut output = Vec::with_capacity(128 * 1024);
    JpegEncoder::new_with_quality(&mut output, JPEG_QUALITY).encode_image(&rgb)?;
    Ok(output)
}

fn encode_png(image: &RgbaImage) -> Result<Vec<u8>, ImageError> {
    let mut output = Vec::with_capacity(128 * 1024);
    PngEncoder::new(&mut output).write_image(
        image.as_raw(),
        image.width(),
        image.height(),
        ExtendedColorType::Rgba8,
    )?;
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        album::{
            canvas::Slide,
            theme::{CARBON, Color, NO_TEAM},
        },
        report::{
            Attendance, Championship, ChampionshipEntry, DriverStats, Finisher, GroupReport,
            KindCounts, LinkEconomy, Livery, Mention, PartsSupplier, PlatformCount,
            PredictionResult, ReplyPartner, RoundCount, RoundResult, RoundSummary, Teammate,
            TopFile,
        },
    };
    use chrono::DateTime;
    use claims::{assert_ok, assert_some};
    use image::{GenericImageView, Rgba};
    use rstest::rstest;
    use std::{collections::HashSet, convert::identity};

    const EDGARS: i64 = 2;
    const MARCIS: i64 = 4;
    const MCLAREN: Color = [0xff, 0x80, 0x00, 255];
    const FERRARI: Color = [0xe8, 0x00, 0x2d, 255];
    const BLACK: Rgba<u8> = Rgba([0, 0, 0, 255]);
    const WHITE: Rgba<u8> = Rgba([255, 255, 255, 255]);

    fn team(id: &str, name: &str, messages: u32) -> Mention {
        Mention {
            id: id.to_owned(),
            name: name.to_owned(),
            messages,
        }
    }

    fn partner(user_id: i64, name: &str, replies: u32) -> ReplyPartner {
        ReplyPartner {
            user_id,
            name: name.to_owned(),
            replies,
        }
    }

    fn round(round: u32, name: &str, completed: bool, messages: u32) -> RoundSummary {
        RoundSummary {
            round,
            name: name.to_owned(),
            weekend_start: DateTime::UNIX_EPOCH,
            weekend_end: DateTime::UNIX_EPOCH,
            completed,
            messages,
        }
    }

    fn entry(user_id: i64, name: &str, wins: u32, progression: &[u32]) -> ChampionshipEntry {
        ChampionshipEntry {
            user_id,
            name: name.to_owned(),
            points: progression.last().copied().unwrap_or(0),
            wins,
            progression: progression.to_vec(),
        }
    }

    fn result(round: u32, finishers: &[(i64, u32)]) -> RoundResult {
        const POINTS: [u32; 3] = [25, 18, 15];
        RoundResult {
            round,
            finishers: finishers
                .iter()
                .zip(1..)
                .zip(POINTS)
                .map(|((&(user_id, messages), position), points)| Finisher {
                    user_id,
                    position,
                    messages,
                    points,
                })
                .collect(),
        }
    }

    fn stats() -> DriverStats {
        DriverStats {
            kinds: KindCounts {
                text: 3_904,
                photos: 286,
                videos: 74,
                gifs: 241,
                stickers: 198,
                voice: 61,
                video_notes: 48,
                other: 0,
            },
            voice_seconds: 2_832,
            grand_prix: Some(RoundCount {
                round: 3,
                name: "Japanese Grand Prix".to_owned(),
                messages: 212,
            }),
            teammate: Teammate {
                replies_to: Some(partner(1, "Lauris", 318)),
                replied_by: Some(partner(3, "Anna", 271)),
            },
            top_sticker: Some(TopFile {
                id: "sticker".to_owned(),
                file_id: None,
                stored: false,
                sticker_emoji: None,
                sticker_set_name: Some("CryingCats".to_owned()),
                uses: 142,
            }),
            top_gif: Some(TopFile {
                id: "gif".to_owned(),
                file_id: None,
                stored: false,
                sticker_emoji: None,
                sticker_set_name: None,
                uses: 37,
            }),
            parts_supplier: PartsSupplier {
                links: 96,
                platforms: [
                    ("Reddit", 41),
                    ("YouTube", 22),
                    ("Instagram", 14),
                    ("X", 11),
                    ("TikTok", 8),
                ]
                .into_iter()
                .map(|(platform, links)| PlatformCount {
                    platform: platform.to_owned(),
                    links,
                })
                .collect(),
                reposts: 7,
            },
            predictions: Some(PredictionResult {
                position: 2,
                players: 6,
                points: 118,
                exact_hits: 3,
                scored_races: 3,
            }),
            most_reacted: None,
        }
    }

    fn person(user_id: i64, name: &str, team: Option<Mention>, seat: Seat) -> PersonReport {
        PersonReport {
            user_id,
            name: name.to_owned(),
            messages: if matches!(seat, Seat::Reserve) {
                38
            } else {
                4_812
            },
            attendance: Attendance {
                weekends: 2,
                rounds: 3,
            },
            driver: Some(Mention {
                id: "ALO".to_owned(),
                name: "Fernando Alonso".to_owned(),
                messages: 187,
            }),
            livery: team.as_ref().map(|team| Livery {
                id: team.id.clone(),
                name: team.name.clone(),
            }),
            team,
            seat,
        }
    }

    /// A season of three completed rounds and one to come, with Edgars and
    /// Mārcis on `team`, which is also their livery.
    fn report(team: Option<Mention>) -> WrappedReport {
        let race = || Seat::Race(Box::new(stats()));
        WrappedReport {
            chat_id: -100,
            season: 2026,
            time_zone: "Europe/Riga".to_owned(),
            start: DateTime::UNIX_EPOCH,
            end: DateTime::UNIX_EPOCH,
            generated_at: DateTime::UNIX_EPOCH,
            rounds: vec![
                round(1, "Australian Grand Prix", true, 342),
                round(2, "Chinese Grand Prix", true, 104),
                round(3, "Japanese Grand Prix", true, 452),
                round(4, "Bahrain Grand Prix", false, 0),
            ],
            completed_rounds: 3,
            people: vec![
                person(EDGARS, "Edgars", team.clone(), race()),
                person(
                    1,
                    "Lauris",
                    Some(self::team("ferrari", "Ferrari", 90)),
                    race(),
                ),
                person(3, "Anna", None, race()),
                person(MARCIS, "Mārcis", team, Seat::Reserve),
            ],
            group: GroupReport {
                messages: 27_406,
                championship: Championship {
                    rounds: vec![1, 2, 3],
                    standings: vec![
                        entry(1, "Lauris", 1, &[25, 43, 61]),
                        entry(3, "Anna", 1, &[18, 43, 58]),
                        entry(EDGARS, "Edgars", 1, &[15, 15, 40]),
                    ],
                    results: vec![
                        result(1, &[(1, 130), (3, 120), (EDGARS, 92)]),
                        result(2, &[(3, 54), (1, 50)]),
                        result(3, &[(EDGARS, 212), (1, 140), (3, 100)]),
                    ],
                },
                busiest_round: None,
                quietest_round: None,
                loudest_minute: None,
                links: LinkEconomy {
                    links: 612,
                    platforms: Vec::new(),
                    reposts: 40,
                    most_reshared: None,
                },
            },
        }
    }

    fn find(report: &WrappedReport, user_id: i64) -> &PersonReport {
        assert_some!(
            report
                .people
                .iter()
                .find(|person| person.user_id == user_id)
        )
    }

    /// Decode `png` and check its size.
    fn decode(png: &[u8]) -> image::RgbaImage {
        let image = assert_ok!(image::load_from_memory_with_format(png, ImageFormat::Png));
        assert_eq!(image.dimensions(), (WIDTH, HEIGHT));
        image.into_rgba8()
    }

    fn background(image: &image::RgbaImage) -> Color {
        image.get_pixel(0, 0).0
    }

    fn has_pixel(image: &image::RgbaImage, color: Rgba<u8>) -> bool {
        image.pixels().any(|pixel| *pixel == color)
    }

    #[test]
    fn full_album_on_a_light_livery_uses_black_ink() {
        let report = report(Some(team("mclaren", "McLaren", 141)));
        let album = assert_ok!(render(&report, find(&report, EDGARS), &PitWall::default()));

        assert_eq!(album.caption, "Edgars, your 2026.");
        let slides: Vec<_> = album.slides.iter().map(|png| decode(png)).collect();
        let [identity, grand_prix, teammate, links, championship] =
            assert_ok!(<[_; 5]>::try_from(slides));
        assert_eq!(background(&identity), MCLAREN);
        assert!(has_pixel(&identity, BLACK));
        assert!(!has_pixel(&identity, WHITE));
        // The teammate slide wears the teammate's livery.
        assert_eq!(background(&teammate), FERRARI);
        assert!(has_pixel(&teammate, WHITE));
        for slide in [grand_prix, links, championship] {
            assert_eq!(background(&slide), CARBON);
            // The masthead rule is the reader's livery.
            assert_eq!(slide.get_pixel(WIDTH / 2, 88).0, MCLAREN);
        }
    }

    #[test]
    fn full_album_without_a_livery_is_grey_with_white_ink() {
        let report = report(None);
        let album = assert_ok!(render(&report, find(&report, EDGARS), &PitWall::default()));

        let identity = decode(assert_some!(album.slides.first()));
        assert_eq!(background(&identity), NO_TEAM);
        assert!(has_pixel(&identity, WHITE));
        assert!(!has_pixel(&identity, BLACK));
    }

    #[rstest]
    #[case::ferrari(Some(team("ferrari", "Ferrari", 4)), FERRARI)]
    #[case::no_livery(None, NO_TEAM)]
    fn reserves_get_a_one_slide_summary(#[case] team: Option<Mention>, #[case] livery: Color) {
        let report = report(team);
        let album = assert_ok!(render(&report, find(&report, MARCIS), &PitWall::default()));

        assert_eq!(album.caption, "Mārcis, your 2026: Reserve Driver.");
        assert_eq!(album.slides.len(), 1);
        let summary = decode(assert_some!(album.slides.first()));
        assert_eq!(background(&summary), livery);
        assert!(has_pixel(&summary, WHITE));
    }

    #[test]
    fn slide_numbers_come_from_the_report() {
        let report = report(Some(team("mclaren", "McLaren", 141)));
        let texts: Vec<Vec<String>> = slides::full_album(
            &report,
            find(&report, EDGARS),
            &stats(),
            &PitWall::default(),
            1,
            identity,
        )
        .into_iter()
        .map(|slide| slide.texts)
        .collect();
        let on = |index: usize, expected: &[&str]| {
            let texts = assert_some!(texts.get(index));
            for text in expected {
                assert!(
                    texts.iter().any(|drawn| drawn == text),
                    "slide {} lacks {text:?}: {texts:?}",
                    index.saturating_add(1)
                );
            }
        };

        on(
            0,
            &[
                "1/5",
                "EDGARS",
                "4,812 MESSAGES",
                "3,904",
                "47:12",
                "304",
                "2/3",
                "P3, 40 pts",
            ],
        );
        on(1, &["JAPANESE", "Round 3", "212 msgs", "Chinese", "DNS"]);
        on(
            2,
            &[
                "LAURIS",
                "318",
                "271",
                "x142 STICKER",
                "From CryingCats",
                "x37 GIF",
            ],
        );
        on(
            3,
            &[
                "96 LINKS",
                "Reddit",
                "43%",
                "Other",
                "8",
                "7",
                "ALO",
                "187",
                "141",
                "P2 of 6, 118 pts",
            ],
        );
        on(
            4,
            &[
                "Lauris",
                "61",
                "-3",
                "-21",
                // Level on points after round 2, Anna leads on name.
                "Lauris beat Anna by 3. Lead changed 2 times.",
                "A",
                "L",
            ],
        );
    }

    #[test]
    fn pit_wall_counts_stickers_and_gifs_without_a_favourite() {
        let report = report(None);
        let pit_wall = |stats: &DriverStats| {
            let slides = slides::full_album(
                &report,
                find(&report, EDGARS),
                stats,
                &PitWall::default(),
                1,
                identity,
            );
            assert_some!(slides.into_iter().nth(2)).texts
        };
        let mut stats = DriverStats {
            top_sticker: None,
            top_gif: None,
            ..stats()
        };
        stats.kinds.gifs = 1;

        let texts = pit_wall(&stats);
        assert!(texts.iter().any(|text| text == "198 STICKERS"), "{texts:?}");
        assert!(texts.iter().any(|text| text == "1 GIF"), "{texts:?}");
        assert!(!texts.iter().any(|text| text.starts_with("No stickers")));

        stats.kinds.stickers = 0;
        stats.kinds.gifs = 0;
        let texts = pit_wall(&stats);
        assert!(
            texts.iter().any(|text| text.starts_with("No stickers")),
            "{texts:?}"
        );
    }

    /// A square sticker and a wide GIF still, each a gradient so scaling
    /// shows in previews.
    fn pit_wall() -> PitWall {
        let gradient = |width, height| {
            RgbaImage::from_fn(width, height, |x, y| {
                let shade = |value: u32| u8::try_from(value / 2).unwrap_or(u8::MAX);
                Rgba([shade(x), shade(y), 0x80, 255])
            })
        };
        PitWall {
            sticker: Some(gradient(512, 512)),
            gif: Some(gradient(480, 270)),
        }
    }

    #[test]
    fn pit_wall_draws_stills_beside_their_counts() {
        const STICKER: Rgba<u8> = Rgba([0x12, 0x34, 0x56, 255]);
        const GIF: Rgba<u8> = Rgba([0x65, 0x43, 0x21, 255]);
        let report = report(None);
        let pit_wall = PitWall {
            sticker: Some(RgbaImage::from_pixel(512, 512, STICKER)),
            gif: Some(RgbaImage::from_pixel(64, 48, GIF)),
        };
        let slides = slides::full_album(
            &report,
            find(&report, EDGARS),
            &stats(),
            &pit_wall,
            1,
            identity,
        );
        let slide = assert_some!(slides.into_iter().nth(2));
        let texts = slide.texts.clone();
        let image = slide.finish();

        assert!(has_pixel(&image, STICKER));
        assert!(has_pixel(&image, GIF));
        for text in ["x142 STICKER", "From CryingCats", "x37 GIF"] {
            assert!(texts.iter().any(|drawn| drawn == text), "{texts:?}");
        }
    }

    #[test]
    fn pit_wall_skips_stills_that_fail_to_decode() {
        let pit_wall = PitWall::decode(Some(b"not a png"), None);

        assert!(pit_wall.sticker.is_none());
        assert!(pit_wall.gif.is_none());
    }

    #[test]
    fn full_album_respects_a_two_worker_limit() {
        let report = report(None);
        let workers = slides::full_album(
            &report,
            find(&report, EDGARS),
            &stats(),
            &PitWall::default(),
            2,
            |_| thread::current().id(),
        );

        assert_eq!(workers.len(), slides::FULL_ALBUM);
        assert!(workers.into_iter().collect::<HashSet<_>>().len() <= 2);
    }

    #[test]
    fn render_matches_sequential_slides_pixel_for_pixel() {
        let report = report(Some(team("mclaren", "McLaren", 141)));
        let person = find(&report, EDGARS);
        let pit_wall = pit_wall();
        let album = assert_ok!(render(&report, person, &pit_wall));
        let expected: Vec<RgbaImage> =
            slides::full_album(&report, person, &stats(), &pit_wall, 1, Slide::finish);

        assert_eq!(album.slides.len(), expected.len());
        for (png, expected_image) in album.slides.iter().zip(&expected) {
            assert_eq!(&decode(png), expected_image);
        }
    }

    #[test]
    fn cover_is_a_jpeg_of_the_first_slide() {
        let report = report(Some(team("mclaren", "McLaren", 141)));
        let jpeg = assert_ok!(render_cover_jpeg(&report, find(&report, EDGARS)));

        let cover = assert_ok!(image::load_from_memory_with_format(
            &jpeg,
            ImageFormat::Jpeg
        ));
        assert_eq!(cover.dimensions(), (WIDTH, HEIGHT));
    }

    #[test]
    #[ignore = "writes local visual previews"]
    fn wrapped_album_preview() {
        // Tests run from the crate directory; previews go to the workspace target
        let target = concat!(env!("CARGO_MANIFEST_DIR"), "/../../target");
        assert_ok!(std::fs::create_dir_all(target));
        for (label, team) in [
            ("mclaren", Some(team("mclaren", "McLaren", 141))),
            ("no-team", None),
        ] {
            let report = report(team);
            for (who, user_id) in [("full", EDGARS), ("reserve", MARCIS)] {
                let album = assert_ok!(render(&report, find(&report, user_id), &pit_wall()));
                for (index, png) in album.slides.iter().enumerate() {
                    let path = format!(
                        "{target}/wrapped-album-{label}-{who}-{}.png",
                        index.saturating_add(1)
                    );
                    assert_ok!(std::fs::write(path, png));
                }
            }
        }
    }
}
