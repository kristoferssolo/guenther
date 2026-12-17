use crate::handler::delivery::extract_cached_media;
use guenther_core::utils::{MediaKind, normalize_emoji};
use guenther_media::cache::CachedMedia;
use teloxide::types::{Message, MessageEntityKind, Poll, Sticker, StickerFormat};
use url::Url;

/// How a sticker tagged with `emoji` is remembered in a thread.
pub fn sticker_text(emoji: &str) -> String {
    format!("(sticker {})", normalize_emoji(emoji))
}

/// How a member's `sticker` reads, by its emoji when it has one
pub(super) fn sticker_label(sticker: &Sticker) -> String {
    sticker
        .emoji
        .as_deref()
        .map_or_else(|| "(sticker)".to_owned(), sticker_text)
}

/// How `poll` reads: its question and options, with their votes when the bot
/// sees any. Telegram does not update a bot on the votes of other users'
/// polls, so a poll without votes may only look that way
pub(super) fn poll_label(poll: &Poll) -> String {
    let options = poll
        .options
        .iter()
        .map(|option| {
            if poll.total_voter_count == 0 {
                option.text.clone()
            } else {
                format!("{} (votes: {})", option.text, option.voter_count)
            }
        })
        .collect::<Vec<_>>()
        .join("; ");
    format!("(poll) {}; options: {options}", poll.question)
}

/// How a member's photo, video, or GIF in `msg` reads, with its caption when
/// it has one
pub(super) fn visual_label(msg: &Message) -> Option<String> {
    let label = if msg.photo().is_some() {
        "(photo)"
    } else if msg.video().is_some() {
        "(video)"
    } else if msg.animation().is_some() {
        "(GIF)"
    } else {
        return None;
    };
    Some(
        format!("{label} {}", msg.caption().unwrap_or_default())
            .trim_end()
            .to_owned(),
    )
}

/// The photo, video, or GIF of `msg`
pub(super) fn visual_media(msg: &Message) -> Option<CachedMedia> {
    extract_cached_media(msg, MediaKind::Video)
        .or_else(|| gif_media(msg))
        .or_else(|| extract_cached_media(msg, MediaKind::Image))
}

/// The photo, video, GIF, or sticker of `msg`
pub(super) fn analysed_media(msg: &Message) -> Option<CachedMedia> {
    visual_media(msg).or_else(|| msg.sticker().and_then(sticker_media))
}

/// The GIF of `msg`, which Telegram sends as a silent MP4
fn gif_media(msg: &Message) -> Option<CachedMedia> {
    msg.animation().map(|animation| CachedMedia {
        kind: MediaKind::Video,
        file_id: animation.file.id.0.clone(),
    })
}

/// The media the model sees for `sticker`: the sticker itself, or the
/// thumbnail of an animated (Lottie) sticker, which the model cannot read
fn sticker_media(sticker: &Sticker) -> Option<CachedMedia> {
    let (kind, file) = match sticker.format() {
        StickerFormat::Static => (MediaKind::Image, &sticker.file),
        StickerFormat::Video => (MediaKind::Video, &sticker.file),
        StickerFormat::Animated => (MediaKind::Image, &sticker.thumbnail.as_ref()?.file),
    };
    Some(CachedMedia {
        kind,
        file_id: file.id.0.clone(),
    })
}

/// The first http(s) link in the text or caption of `msg`, including bare
/// domains Telegram recognizes and links hidden behind text.
pub(super) fn first_link(msg: &Message) -> Option<Url> {
    msg.parse_entities()
        .or_else(|| msg.parse_caption_entities())
        .into_iter()
        .flatten()
        .find_map(|entity| {
            let url = match entity.kind() {
                MessageEntityKind::Url if entity.text().contains("://") => {
                    Url::parse(entity.text()).ok()?
                }
                MessageEntityKind::Url => Url::parse(&format!("https://{}", entity.text())).ok()?,
                MessageEntityKind::TextLink { url } => url.clone(),
                _ => return None,
            };
            matches!(url.scheme(), "http" | "https").then_some(url)
        })
}

/// Whether the text of `msg` mentions `@bot_name`. Telegram usernames are
/// case-insensitive.
pub(super) fn mentions(msg: &Message, bot_name: &str) -> bool {
    msg.parse_entities().into_iter().flatten().any(|entity| {
        matches!(entity.kind(), MessageEntityKind::Mention)
            && entity
                .text()
                .strip_prefix('@')
                .is_some_and(|name| name.eq_ignore_ascii_case(bot_name))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handler::reply::{
        BotReply,
        detect::{AnalysedMessage, ReplyTarget},
        test_support::{
            BOT_ID, BOT_NAME, bot_message, extend, message, person, photo_json, sticker_json, user,
        },
    };
    use claims::{assert_some, assert_some_eq};
    use guenther_llm::{Speaker, ThreadMessage};
    use rstest::rstest;
    use serde_json::{Value, json};
    use teloxide::types::{MessageId, UserId};

    fn url_entity(offset: usize, length: usize) -> Value {
        json!({ "type": "url", "offset": offset, "length": length })
    }

    fn mention_entity() -> Value {
        json!({ "type": "mention", "offset": 0, "length": 21 })
    }

    fn detect(content: &Value) -> Option<BotReply> {
        BotReply::detect(&message(&person(), content), BOT_ID, BOT_NAME)
    }

    fn analysis_command(content: &Value) -> Message {
        let mut command = json!({
            "text": "/analysis",
            "entities": [{ "type": "bot_command", "offset": 0, "length": 9 }],
        });
        extend(&mut command, content);
        message(&person(), &command)
    }

    #[rstest]
    #[case::url_in_reply(json!({
        "text": "seen https://example.com/haas ?",
        "entities": [url_entity(5, 24)],
        "reply_to_message": bot_message(&json!({ "text": "Box. Now." })),
    }), Some("https://example.com/haas"))]
    #[case::bare_domain_in_mention(json!({
        "text": "@guenther_steiner_bot example.com/haas",
        "entities": [mention_entity(), url_entity(22, 16)],
    }), Some("https://example.com/haas"))]
    #[case::hidden_text_link(json!({
        "text": "@guenther_steiner_bot read this",
        "entities": [
            mention_entity(),
            { "type": "text_link", "offset": 22, "length": 9, "url": "https://example.com/haas" },
        ],
    }), Some("https://example.com/haas"))]
    #[case::mention_on_another_members_link(json!({
        "text": "@guenther_steiner_bot thoughts?",
        "entities": [mention_entity()],
        "reply_to_message": bot_message(&json!({
            "from": user(8, false),
            "caption": "look https://example.com/haas",
            "caption_entities": [url_entity(5, 24)],
            "photo": [photo_json("p", 90, 60)],
        })),
    }), Some("https://example.com/haas"))]
    #[case::own_link_wins(json!({
        "text": "@guenther_steiner_bot https://example.com/haas",
        "entities": [mention_entity(), url_entity(22, 24)],
        "reply_to_message": bot_message(&json!({
            "from": user(8, false),
            "text": "https://example.com/other",
            "entities": [url_entity(0, 25)],
        })),
    }), Some("https://example.com/haas"))]
    #[case::no_link(json!({
        "text": "@guenther_steiner_bot box?",
        "entities": [mention_entity()],
    }), None)]
    #[case::non_web_text_link(json!({
        "text": "@guenther_steiner_bot ask Kristofers",
        "entities": [
            mention_entity(),
            { "type": "text_link", "offset": 26, "length": 10, "url": "tg://user?id=7" },
        ],
    }), None)]
    #[case::link_in_the_bots_message(json!({
        "text": "why?",
        "reply_to_message": bot_message(&json!({
            "text": "https://example.com/haas",
            "entities": [url_entity(0, 24)],
        })),
    }), None)]
    fn detects_linked_page(#[case] content: Value, #[case] expected: Option<&str>) {
        let reply = assert_some!(detect(&content));
        assert_eq!(reply.link.as_ref().map(Url::as_str), expected);
    }

    #[rstest]
    #[case::static_sticker(false, false, MediaKind::Image, "sticker")]
    #[case::video_sticker(false, true, MediaKind::Video, "sticker")]
    #[case::animated_sticker_thumbnail(true, false, MediaKind::Image, "thumb")]
    fn analysis_reads_another_members_sticker(
        #[case] is_animated: bool,
        #[case] is_video: bool,
        #[case] kind: MediaKind,
        #[case] file_id: &str,
    ) {
        let mut sticker = sticker_json("sticker", "🚬");
        extend(
            &mut sticker,
            &json!({
                "is_animated": is_animated,
                "is_video": is_video,
                "thumbnail": photo_json("thumb", 128, 128),
            }),
        );
        let msg = analysis_command(&json!({
            "reply_to_message": bot_message(&json!({
                "from": user(8, false),
                "sticker": sticker,
            })),
        }));

        let reply = assert_some!(BotReply::analysis(&msg, BOT_ID, ""));

        assert_eq!(
            reply.target,
            ReplyTarget::Analysis {
                subject: AnalysedMessage {
                    message_id: MessageId(1),
                    member_id: Some(UserId(8)),
                    message: ThreadMessage {
                        speaker: Speaker::Member("Kristofers".to_owned()),
                        text: Some("(sticker 🚬)".to_owned()),
                    },
                    media: Some(CachedMedia {
                        kind,
                        file_id: file_id.to_owned(),
                    }),
                },
                request_id: MessageId(2),
                request_text: "/analysis".to_owned(),
            }
        );
    }

    #[rstest]
    #[case::without_votes([0, 0], "(poll) Wankers summit; options: Friday; Saturday")]
    #[case::with_votes([1, 0], "(poll) Wankers summit; options: Friday (votes: 1); Saturday (votes: 0)")]
    fn analysis_reads_another_members_poll(#[case] votes: [u32; 2], #[case] expected: &str) {
        let [friday, saturday] = votes;
        let msg = analysis_command(&json!({
            "reply_to_message": bot_message(&json!({
                "from": user(8, false),
                "poll": {
                    "id": "1", "question": "Wankers summit", "type": "regular",
                    "options": [
                        { "text": "Friday", "voter_count": friday },
                        { "text": "Saturday", "voter_count": saturday },
                    ],
                    "total_voter_count": friday.saturating_add(saturday),
                    "is_closed": false, "is_anonymous": false,
                    "allows_multiple_answers": false,
                },
            })),
        }));

        let reply = assert_some!(BotReply::analysis(&msg, BOT_ID, ""));

        let exchange = reply.exchange(&msg, "", None);
        assert_some_eq!(assert_some!(exchange.parent).text, expected);
    }

    #[rstest]
    #[case::own_link(json!({
        "text": "/analysis https://example.com/haas",
        "entities": [
            { "type": "bot_command", "offset": 0, "length": 9 },
            url_entity(10, 24),
        ],
        "reply_to_message": bot_message(&json!({
            "text": "https://example.com/other",
            "entities": [url_entity(0, 25)],
        })),
    }), "https://example.com/haas")]
    #[case::analysed_link(json!({
        "reply_to_message": bot_message(&json!({
            "text": "https://example.com/other",
            "entities": [url_entity(0, 25)],
        })),
    }), "https://example.com/other")]
    fn analysis_reads_the_first_link(#[case] content: Value, #[case] expected: &str) {
        let reply = assert_some!(BotReply::analysis(&analysis_command(&content), BOT_ID, ""));

        assert_some_eq!(reply.link.as_ref().map(Url::as_str), expected);
    }
}
