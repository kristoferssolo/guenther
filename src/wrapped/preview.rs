use crate::{
    utils::truncate_with_ellipsis,
    wrapped::{
        report::{
            DriverStats, KindCounts, Mention, PersonReport, PlatformCount, ReplyPartner,
            RoundCount, Seat, TopFile, WrappedReport,
        },
        season::zoned,
    },
};
use chrono::{DateTime, Utc};
use jiff::tz::TimeZone;

/// Longest name or URL shown, so a long one cannot fill a message.
const MAX_LABEL_CHARS: usize = 80;

/// The report as plain text for `/wrapped preview`, with times in
/// `time_zone`.
pub fn render(report: &WrappedReport, time_zone: &TimeZone) -> String {
    let mut lines = vec![
        format!(
            "Wrapped {} preview, chat {} ({})",
            report.season, report.chat_id, report.time_zone
        ),
        format!(
            "{} to {}: {} from {} people, {} of {} rounds complete",
            local(report.start, time_zone, "%-d %b %Y"),
            local(report.end, time_zone, "%-d %b %Y %H:%M"),
            counted(report.group.messages, "message"),
            report.people.len(),
            report.completed_rounds,
            report.rounds.len(),
        ),
    ];
    group_lines(report, time_zone, &mut lines);
    for person in &report.people {
        lines.push(String::new());
        person_lines(person, &mut lines);
    }
    lines.join("\n")
}

fn group_lines(report: &WrappedReport, time_zone: &TimeZone, lines: &mut Vec<String>) {
    let group = &report.group;
    if !group.championship.standings.is_empty() {
        lines.push(String::new());
        lines.push("Chat Constructors' Championship".to_owned());
        for (place, entry) in group.championship.standings.iter().enumerate() {
            lines.push(format!(
                "{}. {}: {} pts, {}",
                place.saturating_add(1),
                label(&entry.name),
                entry.points,
                counted(entry.wins, "win")
            ));
        }
    }
    lines.push(String::new());
    if let Some(round) = &group.busiest_round {
        lines.push(format!("Busiest round: {}", round_count(round)));
    }
    if let Some(round) = &group.quietest_round {
        lines.push(format!("Quietest round: {}", round_count(round)));
    }
    if let Some(minute) = &group.loudest_minute {
        let round = minute
            .round
            .map_or_else(String::new, |round| format!(", R{round}"));
        lines.push(format!(
            "Loudest minute: {}, {}{round}",
            local(minute.start, time_zone, "%a %-d %b %Y %H:%M"),
            counted(minute.messages, "message")
        ));
    }
    lines.push(format!(
        "Links: {}{}, {}",
        group.links.links,
        platforms(&group.links.platforms),
        counted(group.links.reposts, "repost")
    ));
    if let Some(link) = &group.links.most_reshared {
        lines.push(format!(
            "Most reshared: {}x {}",
            link.shares,
            label(&link.url)
        ));
    }
}

fn person_lines(person: &PersonReport, lines: &mut Vec<String>) {
    let reserve = match person.seat {
        Seat::Race(_) => "",
        Seat::Reserve => " (Reserve Driver)",
    };
    lines.push(format!(
        "{}{reserve}: {}, {}/{} weekends",
        label(&person.name),
        counted(person.messages, "message"),
        person.attendance.weekends,
        person.attendance.rounds
    ));
    let favourites: Vec<String> = [("Driver", &person.driver), ("Team", &person.team)]
        .into_iter()
        .filter_map(|(title, mention)| {
            Some(format!("{title}: {}", mention_label(mention.as_ref()?)))
        })
        .collect();
    if !favourites.is_empty() {
        lines.push(format!("  {}", favourites.join(", ")));
    }
    if let Seat::Race(stats) = &person.seat {
        stats_lines(stats, lines);
    }
}

fn stats_lines(stats: &DriverStats, lines: &mut Vec<String>) {
    lines.push(format!("  {}", kinds(&stats.kinds, stats.voice_seconds)));
    if let Some(round) = &stats.grand_prix {
        lines.push(format!("  Grand Prix: {}", round_count(round)));
    }
    let teammate: Vec<String> = [
        ("Replies to", &stats.teammate.replies_to),
        ("replied to by", &stats.teammate.replied_by),
    ]
    .into_iter()
    .filter_map(|(title, partner)| Some(format!("{title} {}", partner_label(partner.as_ref()?))))
    .collect();
    if !teammate.is_empty() {
        lines.push(format!("  {}", teammate.join(", ")));
    }
    let files: Vec<String> = [("Sticker", &stats.top_sticker), ("GIF", &stats.top_gif)]
        .into_iter()
        .filter_map(|(title, file)| Some(format!("{title}: {}", file_label(file.as_ref()?))))
        .collect();
    if !files.is_empty() {
        lines.push(format!("  {}", files.join(", ")));
    }
    let supplier = &stats.parts_supplier;
    if supplier.links > 0 || supplier.reposts > 0 {
        lines.push(format!(
            "  Links: {}{}, {}",
            supplier.links,
            platforms(&supplier.platforms),
            counted(supplier.reposts, "repost")
        ));
    }
    if let Some(result) = &stats.predictions {
        lines.push(format!(
            "  Predictions: P{} of {}, {} pts",
            result.position, result.players, result.points
        ));
    }
}

fn kinds(kinds: &KindCounts, voice_seconds: u32) -> String {
    let voice = format!("{} ({} min)", kinds.voice, voice_seconds.div_ceil(60));
    [
        ("text", kinds.text.to_string()),
        ("photos", kinds.photos.to_string()),
        ("videos", kinds.videos.to_string()),
        ("GIFs", kinds.gifs.to_string()),
        ("stickers", kinds.stickers.to_string()),
        ("voice", voice),
        ("video notes", kinds.video_notes.to_string()),
        ("other", kinds.other.to_string()),
    ]
    .into_iter()
    .map(|(name, count)| format!("{name} {count}"))
    .collect::<Vec<_>>()
    .join(", ")
}

fn round_count(round: &RoundCount) -> String {
    format!(
        "R{} {}, {}",
        round.round,
        round.name,
        counted(round.messages, "message")
    )
}

/// `count` and `noun`, plural unless `count` is 1.
fn counted(count: u32, noun: &str) -> String {
    let plural = if count == 1 { "" } else { "s" };
    format!("{count} {noun}{plural}")
}

fn mention_label(mention: &Mention) -> String {
    format!("{} ({})", mention.name, mention.messages)
}

fn partner_label(partner: &ReplyPartner) -> String {
    format!("{} ({})", label(&partner.name), partner.replies)
}

fn file_label(file: &TopFile) -> String {
    let name = file
        .sticker_emoji
        .iter()
        .chain(&file.sticker_set_name)
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(" ");
    let name = if name.is_empty() {
        file.id.as_str()
    } else {
        name.as_str()
    };
    format!("{} ({})", label(name), counted(file.uses, "use"))
}

fn platforms(platforms: &[PlatformCount]) -> String {
    if platforms.is_empty() {
        return String::new();
    }
    let split = platforms
        .iter()
        .map(|platform| format!("{} {}", platform.platform, platform.links))
        .collect::<Vec<_>>()
        .join(", ");
    format!(" ({split})")
}

fn local(time: DateTime<Utc>, time_zone: &TimeZone, format: &str) -> String {
    zoned(time, time_zone).map_or_else(
        |_| time.to_rfc3339(),
        |zoned| zoned.strftime(format).to_string(),
    )
}

fn label(text: &str) -> String {
    truncate_with_ellipsis(text, MAX_LABEL_CHARS)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        chat_messages::ChatMessageKind,
        f1::ScheduledRace,
        wrapped::{
            aliases::Aliases,
            season::Season,
            stats::{LinkRow, MessageRow, Tally, Thresholds},
        },
    };
    use claims::assert_ok;

    fn utc(rfc3339: &str) -> DateTime<Utc> {
        assert_ok!(DateTime::parse_from_rfc3339(rfc3339)).with_timezone(&Utc)
    }

    fn message(sender_id: i64, name: &str, at: &str, text: &str) -> MessageRow {
        MessageRow {
            sender_id,
            sender_name: name.to_owned(),
            created_at: utc(at),
            kind: ChatMessageKind::Text,
            text: Some(text.to_owned()),
            reply_to_sender_id: None,
            duration_secs: None,
            file_unique_id: None,
            file_id: None,
            file_hash: None,
            sticker_emoji: None,
            sticker_set_name: None,
        }
    }

    #[test]
    fn renders_group_and_person_lines_in_the_chat_time_zone() {
        let time_zone = assert_ok!(TimeZone::get("Europe/Riga"));
        let race = ScheduledRace {
            season: 2026,
            round: 1,
            name: "Australian Grand Prix".to_owned(),
            start: utc("2026-03-08T04:00:00Z"),
        };
        let season = assert_ok!(Season::new(
            2026,
            &[race],
            &time_zone,
            utc("2026-12-08T12:00:00Z")
        ));
        let aliases = assert_ok!(Aliases::builtin());
        let thresholds = Thresholds {
            messages: 2,
            weekends: 1,
            ..Thresholds::default()
        };
        let mut tally = Tally::new(&season, &aliases, thresholds);
        tally.add_message(message(1, "Alice", "2026-03-08T04:00:10Z", "Max!"));
        tally.add_message(message(1, "Alice", "2026-03-08T04:00:20Z", "Verstappen"));
        tally.add_message(message(2, "Bob", "2026-03-08T05:00:00Z", "Ferrari"));
        let link = |sender_id, at| LinkRow {
            sender_id,
            platform: "YouTube".to_owned(),
            key: "youtube:video:a".to_owned(),
            url: "https://youtu.be/a".to_owned(),
            created_at: utc(at),
        };
        tally.add_links([
            link(1, "2026-03-08T04:00:10Z"),
            link(2, "2026-03-08T05:00:00Z"),
        ]);
        let report = tally.finish(-100, "Europe/Riga", &[]);

        assert_eq!(
            render(&report, &time_zone),
            "Wrapped 2026 preview, chat -100 (Europe/Riga)\n\
             1 Jan 2026 to 9 Mar 2026 00:00: 3 messages from 2 people, 1 of 1 rounds complete\n\
             \n\
             Chat Constructors' Championship\n\
             1. Alice: 25 pts, 1 win\n\
             \n\
             Busiest round: R1 Australian Grand Prix, 3 messages\n\
             Quietest round: R1 Australian Grand Prix, 3 messages\n\
             Loudest minute: Sun 8 Mar 2026 06:00, 2 messages, R1\n\
             Links: 1 (YouTube 1), 1 repost\n\
             Most reshared: 2x https://youtu.be/a\n\
             \n\
             Alice: 2 messages, 1/1 weekends\n  \
             Driver: Max Verstappen (2), Team: Red Bull Racing (2)\n  \
             text 2, photos 0, videos 0, GIFs 0, stickers 0, voice 0 (0 min), video notes 0, other 0\n  \
             Grand Prix: R1 Australian Grand Prix, 2 messages\n  \
             Links: 1 (YouTube 1), 0 reposts\n\
             \n\
             Bob (Reserve Driver): 1 message, 1/1 weekends\n  \
             Team: Ferrari (1)"
        );
    }
}
