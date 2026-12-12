//! Run with `SQLX_OFFLINE=true cargo bench -p guenther-wrapped --bench wrapped_perf`.
//! Fixture creation, output comparisons, and the first call are outside the timings.

use chrono::{DateTime, Duration, Utc};
use guenther_chat_messages::{ChatMessage, ChatMessageKind, ChatMessages, MessageSource};
use guenther_core::{config::PlatformConfig, db, utils::MessageSender};
use guenther_f1::ScheduledRace;
use guenther_media::link::LinkExtractor;
use guenther_wrapped::{
    Seat, Wrapped, WrappedReport,
    album::{self, PitWall},
};
use image::{Rgba, RgbaImage};
use jiff::tz::TimeZone;
use std::{error::Error, hint::black_box, time::Instant};
use teloxide::types::{ChatId, MessageId, UserId};
use tempfile::tempdir;
use tokio::runtime::{Builder, Runtime};

type Result<T> = std::result::Result<T, Box<dyn Error>>;
const CHAT: ChatId = ChatId(-100_123_456);
const PRIOR_LINKS: i32 = 2_000;
const MESSAGES: i32 = 50_000;

fn link(number: i32) -> String {
    let id = number.rem_euclid(1_200);
    match number.rem_euclid(6) {
        0 => format!("Replay https://youtu.be/vid{id}?si=share"),
        1 => format!("Clip https://x.com/fia/status/{id}?s=20"),
        2 => format!("https://www.instagram.com/reel/REEL{id}/?igsh=x"),
        3 => format!("Thread https://reddit.com/r/formula1/comments/post{id}/"),
        4 => format!("https://vm.tiktok.com/ZM{id}/"),
        _ => format!("https://www.formula1.com/article-{id}/?utm_source=chat"),
    }
}

fn messages() -> Result<Vec<ChatMessage>> {
    let start: DateTime<Utc> = "2025-12-31T22:00:00Z".parse()?;
    let mut messages = Vec::new();
    for index in -PRIOR_LINKS..MESSAGES {
        let id = i64::from(index.rem_euclid(17)).saturating_add(1);
        let offset = Duration::seconds(i64::from(index).saturating_mul(550));
        let created_at = start
            .checked_add_signed(offset)
            .ok_or("date out of range")?;
        let (kind, text) = match index % 20 {
            _ if index < 0 => (ChatMessageKind::Text, Some(link(index % 800))),
            0 => (ChatMessageKind::Text, Some(link(index / 20))),
            1 => (ChatMessageKind::Sticker, None),
            2 => (ChatMessageKind::Animation, None),
            3 => (ChatMessageKind::Voice, None),
            4 => (ChatMessageKind::Photo, Some("Look at this".to_owned())),
            _ => {
                let text = match index % 7 {
                    0 => "Verstappen and Red Bull nailed that undercut again",
                    1 => "NOR and Piastri fighting cleanly under papaya rules",
                    2 => "Hülkenberg vs Pérez!",
                    3 => "Sir Lewis vs Max into Eau Rouge",
                    4 => "VER LEC HAM",
                    _ => "Anyone got a live timing link for FP2?",
                };
                (ChatMessageKind::Text, Some(text.to_owned()))
            }
        };
        let file = matches!(kind, ChatMessageKind::Sticker | ChatMessageKind::Animation);
        messages.push(ChatMessage {
            chat_id: CHAT,
            message_id: MessageId(index.saturating_add(PRIOR_LINKS).saturating_add(1)),
            sender: MessageSender {
                id,
                name: format!("Driver {id}"),
                is_bot: id == 17,
            },
            created_at,
            kind,
            text,
            reply_to_message_id: None,
            reply_to_sender_id: (index % 4 == 0).then_some((id % 17).saturating_add(1)),
            media_group_id: None,
            is_forward: false,
            duration_secs: (kind == ChatMessageKind::Voice).then_some(18),
            file_unique_id: None,
            file_id: None,
            file_hash: file.then(|| format!("{kind}-{}", index % 60)),
            sticker_set_name: None,
            sticker_emoji: None,
            source: MessageSource::Import,
            edited_at: None,
        });
    }
    Ok(messages)
}

fn measure<T: PartialEq>(
    label: &str,
    samples: usize,
    mut run: impl FnMut() -> Result<T>,
) -> Result<T> {
    let reference = run()?;
    let mut times = Vec::with_capacity(samples);
    for _ in 0..samples {
        let start = Instant::now();
        let output = black_box(run()?);
        times.push(start.elapsed());
        if output != reference {
            return Err(format!("{label} produced inconsistent results").into());
        }
    }
    times.sort_unstable();
    let median = times.get(samples / 2).ok_or("no samples")?;
    println!("{label} ({samples} runs) median {median:.3?}");
    Ok(reference)
}

fn report(
    runtime: &Runtime,
    label: &str,
    url: &str,
    messages: &[ChatMessage],
) -> Result<WrappedReport> {
    let pool = runtime.block_on(db::connect(url))?;
    let store = ChatMessages::new(pool.clone());
    runtime.block_on(store.opt_out(CHAT, UserId(16), MessageId(1)))?;
    runtime.block_on(store.opt_out(CHAT, UserId(15), MessageId(2)))?;
    runtime.block_on(store.opt_in(
        CHAT,
        UserId(15),
        "2026-06-01T00:00:00Z".parse()?,
        MessageId(25_000),
    ))?;
    runtime.block_on(store.record_batch(messages))?;

    let wrapped = Wrapped::new(pool.clone(), TimeZone::get("Europe/Riga")?)?;
    let first: DateTime<Utc> = "2026-01-04T14:00:00Z".parse()?;
    let mut races = Vec::new();
    for index in 0..24_u32 {
        let offset = Duration::weeks(i64::from(index).saturating_mul(2));
        let round = index.saturating_add(1);
        races.push(ScheduledRace {
            season: 2026,
            round,
            name: format!("Round {round} Grand Prix"),
            start: first
                .checked_add_signed(offset)
                .ok_or("date out of range")?,
        });
    }
    let season = wrapped.season(2026, &races, "2026-12-20T00:00:00Z".parse()?)?;
    let output = measure(label, 15, || {
        Ok(runtime.block_on(wrapped.report(CHAT, &season, &[]))?)
    })?;
    runtime.block_on(pool.close());
    Ok(output)
}

fn main() -> Result<()> {
    let runtime = Builder::new_current_thread().enable_all().build()?;
    let messages = messages()?;
    let extractor = LinkExtractor::new(&PlatformConfig::default())?;
    let current = messages
        .get(usize::try_from(PRIOR_LINKS)?..)
        .ok_or("missing season")?;
    measure("Extract media links from 50,000 messages", 31, || {
        Ok(current
            .iter()
            .map(|message| extractor.extract(message.text.as_deref(), None).len())
            .sum::<usize>())
    })?;

    let memory = report(&runtime, "Wrapped in memory", "sqlite::memory:", &messages)?;
    let dir = tempdir()?;
    let url = format!("sqlite://{}/bench.sqlite3", dir.path().display());
    let disk = report(&runtime, "Wrapped on disk (WAL)", &url, &messages)?;
    if memory != disk {
        return Err("SQLite reports differ".into());
    }
    let person = memory.people.iter().find(|person| {
        matches!(&person.seat, Seat::Race(stats) if stats.top_sticker.is_some() && stats.top_gif.is_some())
    }).ok_or("missing member with sticker and GIF")?;
    let still = |w, h| {
        RgbaImage::from_fn(w, h, |x, y| {
            let shade = |v: u32| u8::try_from(v / 2).unwrap_or(u8::MAX);
            Rgba([shade(x), shade(y), 128, 255])
        })
    };
    let wall = PitWall {
        sticker: Some(still(512, 512)),
        gif: Some(still(480, 270)),
    };
    measure("Five PNG slides", 31, || {
        Ok(album::render(&memory, person, &PitWall::default())?)
    })?;
    measure("Five PNG slides with stills", 31, || {
        Ok(album::render(&memory, person, &wall)?)
    })?;
    measure("JPEG cover", 31, || {
        Ok(album::render_cover_jpeg(&memory, person)?)
    })?;
    Ok(())
}
