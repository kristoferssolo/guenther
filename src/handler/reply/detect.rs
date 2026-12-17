use crate::handler::{
    delivery::extract_cached_media,
    recent_chat::Trigger,
    reply::extract::{
        analysed_media, first_link, mentions, poll_label, sticker_label, sticker_text,
        visual_label, visual_media,
    },
};
use chrono::{DateTime, Utc};
use guenther_core::utils::{MediaKind, replied_to, text_or_caption};
use guenther_llm::{
    Speaker, ThreadMessage,
    reply_threads::{BotMessage, Exchange, Parent},
};
use guenther_media::cache::CachedMedia;
use teloxide::types::{ChatId, Message, MessageId, User, UserId};
use url::Url;

/// A person's message addressed to the bot, by replying to one of its
/// messages, by mentioning its `@username`, or with `/analysis`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotReply {
    pub(super) chat_id: ChatId,
    /// The message the bot's answer replies to.
    pub(super) message_id: MessageId,
    /// When the person's message was sent
    pub(super) sent_at: DateTime<Utc>,
    pub(super) replier_id: UserId,
    pub(super) replier_name: String,
    pub(super) reply_text: String,
    /// The photo, video, or GIF the person replied with
    pub(super) reply_media: Option<CachedMedia>,
    pub(super) target: ReplyTarget,
    /// Web page to read before answering.
    pub(super) link: Option<Url>,
}

/// What a [`BotReply`] responds to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ReplyTarget {
    /// The bot's message that was replied to.
    Thread(BotMessage),
    Mention,
    Analysis {
        /// The message that `/analysis` replied to.
        subject: AnalysedMessage,
        /// The `/analysis` message itself.
        request_id: MessageId,
        /// The request as remembered in the thread, with its question.
        request_text: String,
    },
}

/// A chat message the bot is asked to analyse.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct AnalysedMessage {
    pub(super) message_id: MessageId,
    /// Its sender; `None` for Guenther's messages and channel posts
    pub(super) member_id: Option<UserId>,
    pub(super) message: ThreadMessage,
    pub(super) media: Option<CachedMedia>,
}

impl BotReply {
    /// Detect a non-bot user's text, sticker, photo, video, or GIF reply to a
    /// message sent by `bot_id`, or a text message that mentions `@bot_name`.
    /// A reply to the bot wins over a mention in the same message. A sticker
    /// reads as its emoji, and other media as a label such as `(photo)` with
    /// its caption.
    ///
    /// Only the immediate parent is available, since Telegram does not nest
    /// `reply_to_message`; `ReplyThreads` recovers the rest of the thread.
    ///
    /// A mention in reply to someone else's message asks for an analysis of
    /// that message, like `/analysis`, but the answer replies to the mention.
    ///
    /// The first link of the message is read before answering. An analysis
    /// without one falls back to the analysed message, so `@bot thoughts?`
    /// on someone else's link reads that link.
    pub fn detect(msg: &Message, bot_id: UserId, bot_name: &str) -> Option<Self> {
        let sender = human_sender(msg)?;
        let replied_to = replied_to(msg);
        let bot_parent =
            replied_to.filter(|parent| parent.from.as_ref().is_some_and(|user| user.id == bot_id));
        let reply_text = if let Some(text) = msg.text().filter(|text| !text.trim().is_empty()) {
            text.to_owned()
        } else {
            bot_parent?;
            msg.sticker()
                .map(sticker_label)
                .or_else(|| visual_label(msg))?
        };
        let target = match (bot_parent, replied_to) {
            (Some(parent), _) => ReplyTarget::Thread(BotMessage {
                message_id: parent.id,
                text: text_or_caption(parent).map(str::to_owned).or_else(|| {
                    let emoji = parent.sticker()?.emoji.as_deref()?;
                    Some(sticker_text(emoji))
                }),
                media: extract_cached_media(parent, MediaKind::Video)
                    .or_else(|| extract_cached_media(parent, MediaKind::Image)),
            }),
            (None, _) if !mentions(msg, bot_name) => return None,
            (None, Some(subject)) => ReplyTarget::Analysis {
                subject: AnalysedMessage::new(subject, bot_id),
                request_id: msg.id,
                request_text: reply_text.clone(),
            },
            (None, None) => ReplyTarget::Mention,
        };
        let link = first_link(msg).or_else(|| {
            replied_to
                .filter(|_| matches!(target, ReplyTarget::Analysis { .. }))
                .and_then(first_link)
        });
        Some(Self {
            chat_id: msg.chat.id,
            message_id: msg.id,
            sent_at: msg.date,
            replier_id: sender.id,
            replier_name: sender.first_name.clone(),
            reply_text,
            reply_media: visual_media(msg),
            target,
            link,
        })
    }

    /// Build the `/analysis` request in `msg` with `question`, or `None`
    /// when `msg` does not reply to a message or comes from a bot.
    ///
    /// The answer replies to the analysed message. The first link of `msg`,
    /// or else of the analysed message, is read before answering.
    pub fn analysis(msg: &Message, bot_id: UserId, question: &str) -> Option<Self> {
        let sender = human_sender(msg)?;
        let subject = replied_to(msg)?;
        Some(Self {
            chat_id: msg.chat.id,
            message_id: subject.id,
            sent_at: msg.date,
            replier_id: sender.id,
            replier_name: sender.first_name.clone(),
            reply_text: question.trim().to_owned(),
            reply_media: None,
            target: ReplyTarget::Analysis {
                subject: AnalysedMessage::new(subject, bot_id),
                request_id: msg.id,
                request_text: format!("/analysis {}", question.trim())
                    .trim_end()
                    .to_owned(),
            },
            link: first_link(msg).or_else(|| first_link(subject)),
        })
    }

    /// The person's message, which is not the one an `/analysis` answer
    /// replies to.
    pub(super) const fn trigger(&self) -> Trigger {
        let message_id = match &self.target {
            ReplyTarget::Analysis { request_id, .. } => *request_id,
            ReplyTarget::Thread(_) | ReplyTarget::Mention => self.message_id,
        };
        Trigger {
            chat_id: self.chat_id,
            message_id,
            sent_at: self.sent_at,
        }
    }

    /// The exchange to remember once `answer` was sent with `text`, so
    /// replies to the answer keep its context. An analysis is remembered as
    /// the analysed message, the `/analysis` request, and the answer.
    pub(super) fn exchange<'a>(
        &'a self,
        answer: &'a Message,
        text: &'a str,
        media: Option<&'a CachedMedia>,
    ) -> Exchange<'a> {
        let (parent, member_message_id, member_text) = match &self.target {
            ReplyTarget::Thread(parent) => (
                Some(Parent::from(parent)),
                self.message_id,
                self.reply_text.as_str(),
            ),
            ReplyTarget::Mention => (None, self.message_id, self.reply_text.as_str()),
            ReplyTarget::Analysis {
                subject,
                request_id,
                request_text,
            } => (
                Some(Parent {
                    message_id: subject.message_id,
                    member_name: match &subject.message.speaker {
                        Speaker::Guenther => None,
                        Speaker::Member(name) => Some(name),
                    },
                    member_id: subject.member_id,
                    text: subject.message.text.as_deref(),
                    media: subject.media.as_ref(),
                }),
                *request_id,
                request_text.as_str(),
            ),
        };
        Exchange {
            chat_id: self.chat_id,
            parent,
            member_message_id,
            member_id: self.replier_id,
            member_name: &self.replier_name,
            member_text,
            answer_message_id: answer.id,
            answer_text: text,
            follow_up: None,
            media,
            at: Utc::now(),
        }
    }
}

impl AnalysedMessage {
    /// `msg` with its text and media, attributed to Guenther when `bot_id`
    /// sent it. A sticker reads as its emoji, and a poll as its question and
    /// options.
    fn new(msg: &Message, bot_id: UserId) -> Self {
        let speaker = match &msg.from {
            Some(user) if user.id == bot_id => Speaker::Guenther,
            Some(user) => Speaker::Member(user.first_name.clone()),
            None => Speaker::Member(
                msg.sender_chat
                    .as_ref()
                    .and_then(|chat| chat.title())
                    .unwrap_or("Someone")
                    .to_owned(),
            ),
        };
        Self {
            message_id: msg.id,
            member_id: msg
                .from
                .as_ref()
                .map(|user| user.id)
                .filter(|&user_id| user_id != bot_id),
            message: ThreadMessage {
                speaker,
                text: text_or_caption(msg)
                    .map(str::to_owned)
                    .or_else(|| msg.sticker().map(sticker_label))
                    .or_else(|| msg.poll().map(poll_label)),
            },
            media: analysed_media(msg),
        }
    }
}

/// The person who sent `msg`, or `None` for bots and channels.
fn human_sender(msg: &Message) -> Option<&User> {
    msg.from.as_ref().filter(|user| !user.is_bot)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handler::reply::test_support::{
        BOT_ID, BOT_NAME, bot_message, expected_reply, extend, gif_json, message, person,
        photo_json, sticker_json, user, video_json,
    };
    use claims::{assert_none, assert_some, assert_some_eq};
    use rstest::rstest;
    use serde_json::{Value, json};

    fn detect(content: &Value) -> Option<BotReply> {
        BotReply::detect(&message(&person(), content), BOT_ID, BOT_NAME)
    }

    fn topic_fields() -> Value {
        json!({
            "message_thread_id": 5,
            "is_topic_message": true,
            "reply_to_message": bot_message(&json!({
                "message_id": 5,
                "message_thread_id": 5,
                "is_topic_message": true,
                "forum_topic_created": { "name": "Race day", "icon_color": 7_322_096 },
            })),
        })
    }

    fn mention_entity() -> Value {
        json!({ "type": "mention", "offset": 0, "length": 21 })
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
    #[case::text(
        json!({ "text": "why box now?" }),
        json!({ "text": "Box. Now." }),
        "why box now?",
        Some("Box. Now."),
        None,
    )]
    #[case::bot_sticker(
        json!({ "text": "why box now?" }),
        json!({ "sticker": sticker_json("angry-sticker", "😡\u{FE0F}") }),
        "why box now?",
        Some("(sticker 😡)"),
        None,
    )]
    #[case::member_sticker(
        json!({ "sticker": sticker_json("scream-sticker", "😱") }),
        json!({ "text": "Box. Now." }),
        "(sticker 😱)",
        Some("Box. Now."),
        None,
    )]
    #[case::photo_largest_size(
        json!({ "text": "why box now?" }),
        json!({
            "caption": "We look like wankers.",
            "photo": [photo_json("small", 90, 60), photo_json("large", 1280, 853)],
        }),
        "why box now?",
        Some("We look like wankers."),
        Some(CachedMedia { kind: MediaKind::Image, file_id: "large".to_owned() }),
    )]
    #[case::video(
        json!({ "text": "why box now?" }),
        json!({ "video": video_json("clip") }),
        "why box now?",
        None,
        Some(CachedMedia { kind: MediaKind::Video, file_id: "clip".to_owned() }),
    )]
    fn detects_reply_to_bot_message(
        #[case] mut content: Value,
        #[case] bot_content: Value,
        #[case] reply_text: &str,
        #[case] bot_text: Option<&str>,
        #[case] bot_media: Option<CachedMedia>,
    ) {
        extend(
            &mut content,
            &json!({ "reply_to_message": bot_message(&bot_content) }),
        );
        assert_some_eq!(
            detect(&content),
            BotReply {
                reply_text: reply_text.to_owned(),
                ..expected_reply(bot_text, bot_media)
            }
        );
    }

    #[rstest]
    #[case::photo(
        json!({ "photo": [photo_json("small", 90, 60), photo_json("large", 1280, 853)] }),
        "(photo)",
        MediaKind::Image,
        "large",
    )]
    #[case::photo_with_caption(
        json!({ "caption": "why box now?", "photo": [photo_json("large", 1280, 853)] }),
        "(photo) why box now?",
        MediaKind::Image,
        "large",
    )]
    #[case::video_with_caption(
        json!({ "caption": "why box now?", "video": video_json("clip") }),
        "(video) why box now?",
        MediaKind::Video,
        "clip",
    )]
    #[case::gif(gif_json(), "(GIF)", MediaKind::Video, "gif")]
    #[case::gif_with_caption(
        {
            let mut content = gif_json();
            extend(&mut content, &json!({ "caption": "why box now?" }));
            content
        },
        "(GIF) why box now?",
        MediaKind::Video,
        "gif",
    )]
    fn detects_media_reply_to_bot_message(
        #[case] mut content: Value,
        #[case] reply_text: &str,
        #[case] kind: MediaKind,
        #[case] file_id: &str,
    ) {
        extend(
            &mut content,
            &json!({ "reply_to_message": bot_message(&json!({ "text": "Box. Now." })) }),
        );
        assert_some_eq!(
            detect(&content),
            BotReply {
                reply_text: reply_text.to_owned(),
                reply_media: Some(CachedMedia {
                    kind,
                    file_id: file_id.to_owned(),
                }),
                ..expected_reply(Some("Box. Now."), None)
            }
        );
    }

    #[rstest]
    #[case::standalone("u here @guenther_steiner_bot ?", 7, json!({}))]
    #[case::any_case("@Guenther_Steiner_Bot box?", 0, json!({}))]
    #[case::plain_message_in_a_topic("@guenther_steiner_bot box?", 0, topic_fields())]
    fn detects_mention_of_the_bot(#[case] text: &str, #[case] offset: usize, #[case] extra: Value) {
        let mut content = json!({
            "text": text,
            "entities": [{ "type": "mention", "offset": offset, "length": 21 }],
        });
        extend(&mut content, &extra);

        let reply = assert_some!(detect(&content));
        assert_eq!(reply.target, ReplyTarget::Mention);
    }

    #[test]
    fn mention_in_reply_to_a_members_photo_analyses_it() {
        let reply = assert_some!(detect(&json!({
            "text": "@guenther_steiner_bot thoughts?",
            "entities": [mention_entity()],
            "reply_to_message": bot_message(&json!({
                "from": { "id": 8, "is_bot": false, "first_name": "Janis" },
                "photo": [photo_json("p", 90, 60)],
            })),
        })));

        assert_eq!(reply.message_id, MessageId(2));
        assert_eq!(
            reply.target,
            ReplyTarget::Analysis {
                subject: AnalysedMessage {
                    message_id: MessageId(1),
                    member_id: Some(UserId(8)),
                    message: ThreadMessage {
                        speaker: Speaker::Member("Janis".to_owned()),
                        text: None,
                    },
                    media: Some(CachedMedia {
                        kind: MediaKind::Image,
                        file_id: "p".to_owned(),
                    }),
                },
                request_id: MessageId(2),
                request_text: "@guenther_steiner_bot thoughts?".to_owned(),
            }
        );
    }

    #[rstest]
    #[case::not_a_reply(person(), json!({ "text": "why box now?" }))]
    #[case::reply_from_a_bot(user(9, true), json!({
        "text": "why box now?",
        "reply_to_message": bot_message(&json!({ "text": "Box. Now." })),
    }))]
    #[case::reply_to_another_user(person(), json!({
        "text": "why box now?",
        "reply_to_message": bot_message(&json!({ "from": user(8, false), "text": "Box. Now." })),
    }))]
    #[case::plain_message_in_a_bot_created_topic(person(), {
        let mut content = topic_fields();
        extend(&mut content, &json!({ "text": "why box now?" }));
        content
    })]
    #[case::blank_text(person(), json!({
        "text": "   ",
        "reply_to_message": bot_message(&json!({ "text": "Box. Now." })),
    }))]
    #[case::mention_of_another_user(person(), json!({
        "text": "@someone_else box?",
        "entities": [{ "type": "mention", "offset": 0, "length": 13 }],
    }))]
    #[case::name_without_mention_entity(person(), json!({ "text": "@guenther_steiner_bot box?" }))]
    #[case::photo_not_a_reply(person(), json!({ "photo": [photo_json("p", 90, 60)] }))]
    #[case::photo_reply_to_another_user(person(), json!({
        "caption": "why box now?",
        "photo": [photo_json("p", 90, 60)],
        "reply_to_message": bot_message(&json!({ "from": user(8, false), "text": "Box. Now." })),
    }))]
    #[case::sticker_not_a_reply(person(), json!({ "sticker": sticker_json("scream-sticker", "😱") }))]
    #[case::gif_not_a_reply(person(), gif_json())]
    #[case::gif_reply_to_another_user(person(), {
        let mut content = gif_json();
        extend(&mut content, &json!({
            "reply_to_message": bot_message(&json!({ "from": user(8, false), "text": "Box. Now." })),
        }));
        content
    })]
    #[case::sticker_reply_to_another_user(person(), json!({
        "sticker": sticker_json("scream-sticker", "😱"),
        "reply_to_message": bot_message(&json!({ "from": user(8, false), "text": "Box. Now." })),
    }))]
    fn ignores_messages_not_addressed_to_the_bot(#[case] from: Value, #[case] content: Value) {
        assert_none!(BotReply::detect(
            &message(&from, &content),
            BOT_ID,
            BOT_NAME
        ));
    }

    #[test]
    fn analysis_reads_another_members_gif() {
        let mut gif = gif_json();
        extend(
            &mut gif,
            &json!({ "from": user(8, false), "caption": "Kowalski, analysis" }),
        );
        let msg = analysis_command(&json!({ "reply_to_message": bot_message(&gif) }));

        let reply = assert_some!(BotReply::analysis(&msg, BOT_ID, "  is he right? "));

        assert_eq!(reply.message_id, MessageId(1));
        assert_eq!(reply.trigger().message_id, MessageId(2));
        assert_eq!(reply.reply_text, "is he right?");
        assert_eq!(
            reply.target,
            ReplyTarget::Analysis {
                subject: AnalysedMessage {
                    message_id: MessageId(1),
                    member_id: Some(UserId(8)),
                    message: ThreadMessage {
                        speaker: Speaker::Member("Kristofers".to_owned()),
                        text: Some("Kowalski, analysis".to_owned()),
                    },
                    media: Some(CachedMedia {
                        kind: MediaKind::Video,
                        file_id: "gif".to_owned(),
                    }),
                },
                request_id: MessageId(2),
                request_text: "/analysis is he right?".to_owned(),
            }
        );
    }

    #[test]
    fn analysis_is_remembered_after_the_analysed_message() {
        let msg = analysis_command(&json!({
            "reply_to_message": bot_message(&json!({ "text": "Box. Now." })),
        }));
        let reply = assert_some!(BotReply::analysis(&msg, BOT_ID, ""));
        let answer = message(&user(BOT_ID.0, true), &json!({ "text": "Fok." }));

        let exchange = reply.exchange(&answer, "Fok.", None);
        let parent = assert_some!(exchange.parent);
        assert_eq!(parent.message_id, MessageId(1));
        assert_none!(parent.member_name);
        assert_none!(parent.member_id);
        assert_some_eq!(parent.text, "Box. Now.");
        assert_eq!(exchange.member_message_id, MessageId(2));
        assert_eq!(exchange.member_text, "/analysis");
    }

    #[rstest]
    #[case::not_a_reply(person(), json!({}))]
    #[case::from_a_bot(user(9, true), json!({
        "reply_to_message": bot_message(&json!({ "text": "Box. Now." })),
    }))]
    #[case::plain_message_in_a_topic(person(), topic_fields())]
    fn analysis_needs_a_replied_to_message(#[case] from: Value, #[case] content: Value) {
        let mut command = json!({ "text": "/analysis" });
        extend(&mut command, &content);

        assert_none!(BotReply::analysis(&message(&from, &command), BOT_ID, ""));
    }
}
