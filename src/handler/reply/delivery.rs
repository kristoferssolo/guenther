use crate::{
    handler::reply::{BotReply, ReplyError, extract::sticker_text},
    stickers::Stickers,
};
use guenther_core::telemetry::ErrorChain;
use guenther_llm::ReplyAnswer;
use teloxide::{
    Bot,
    prelude::*,
    types::{InputFile, Message, MessageId, ReactionType, ReplyParameters},
};
use tracing::{info, warn};

/// Guenther's messages for one answer, as remembered in its thread.
#[derive(Debug)]
pub(super) struct SentAnswer {
    pub(super) message: Message,
    pub(super) text: String,
    /// The sticker that followed a text answer, with its text.
    pub(super) sticker: Option<(MessageId, String)>,
}

/// Send `answer` as a reply to `reply`, with its sticker from `stickers`. A
/// sticker after a text answer only follows it.
pub(super) async fn send(
    bot: &Bot,
    stickers: Option<&Stickers>,
    reply: &BotReply,
    answer: ReplyAnswer,
) -> Result<SentAnswer, ReplyError> {
    let sticker = answer.sticker.and_then(|emoji| {
        let file_id = stickers?.for_emoji(&emoji);
        if file_id.is_none() {
            warn!(%emoji, "The answer's sticker is not in the set");
        }
        Some((emoji, file_id?))
    });
    let reply_to = ReplyParameters::new(reply.message_id);
    match (answer.text, sticker) {
        (Some(text), sticker) => {
            let sent = bot
                .send_message(reply.chat_id, &text)
                .reply_parameters(reply_to)
                .await?;
            let sticker = match sticker {
                Some((emoji, file_id)) => bot
                    .send_sticker(reply.chat_id, InputFile::file_id(file_id))
                    .await
                    .inspect_err(|err| {
                        warn!(error = %ErrorChain(err), "Failed to send the answer's sticker");
                    })
                    .ok()
                    .map(|sticker| (sticker.id, sticker_text(&emoji))),
                None => None,
            };
            Ok(SentAnswer {
                message: sent,
                text,
                sticker,
            })
        }
        (None, Some((emoji, file_id))) => {
            let sent = bot
                .send_sticker(reply.chat_id, InputFile::file_id(file_id))
                .reply_parameters(reply_to)
                .await?;
            Ok(SentAnswer {
                message: sent,
                text: sticker_text(&emoji),
                sticker: None,
            })
        }
        (None, None) => Err(ReplyError::MissingSticker),
    }
}

/// React to the message `reply` answers with `emoji`. Failures, such as a
/// chat that does not allow the reaction, are only logged.
pub(super) async fn react(bot: &Bot, reply: &BotReply, emoji: &str) {
    let reaction = ReactionType::Emoji {
        emoji: emoji.to_owned(),
    };
    if let Err(err) = bot
        .set_message_reaction(reply.chat_id, reply.message_id)
        .reaction([reaction])
        .await
    {
        info!(error = %ErrorChain(&err), emoji, "Could not react to the message");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handler::reply::{
        detect::ReplyTarget,
        test_support::{bot_message, expected_reply, extend, sticker_json},
    };
    use axum::{Json, Router, body::Bytes, http::Uri};
    use claims::{assert_matches, assert_none, assert_ok, assert_some_eq};
    use serde_json::{Value, json};
    use std::sync::{Arc, Mutex};
    use tokio::net::TcpListener;
    use url::Url;

    /// A bot whose Bot API records every `(method, body)` call and answers with
    /// a message numbered from 9 by call, or `true` for `setMessageReaction`.
    async fn fake_bot_api() -> (Bot, Arc<Mutex<Vec<(String, String)>>>) {
        let listener = assert_ok!(TcpListener::bind("127.0.0.1:0").await);
        let addr = assert_ok!(listener.local_addr());
        let calls = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&calls);
        let app = Router::new().fallback(move |uri: Uri, body: Bytes| {
            let recorded = Arc::clone(&recorded);
            async move {
                let method = uri
                    .path()
                    .rsplit('/')
                    .next()
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                let result = if method == "setmessagereaction" {
                    json!(true)
                } else {
                    let message_id = assert_ok!(recorded.lock()).len().saturating_add(9);
                    let mut sent = bot_message(&json!({ "text": "sent" }));
                    extend(&mut sent, &json!({ "message_id": message_id }));
                    sent
                };
                assert_ok!(recorded.lock())
                    .push((method, String::from_utf8_lossy(&body).into_owned()));
                Json(json!({ "ok": true, "result": result }))
            }
        });
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let api_url = assert_ok!(Url::parse(&format!("http://{addr}")));
        (Bot::new("1:token").set_api_url(api_url), calls)
    }

    fn mention() -> BotReply {
        BotReply {
            reply_text: "@guenther_steiner_bot box?".to_owned(),
            target: ReplyTarget::Mention,
            ..expected_reply(None, None)
        }
    }

    fn stickers() -> Stickers {
        let set = assert_ok!(serde_json::from_value(json!({
            "name": "Guenther_Steiner",
            "title": "Guenther Steiner",
            "sticker_type": "regular",
            "stickers": [sticker_json("angry-sticker", "😡")],
        })));
        Stickers::new(set, 0.0)
    }

    fn answer(text: Option<&str>, sticker: Option<&str>) -> ReplyAnswer {
        ReplyAnswer {
            text: text.map(str::to_owned),
            sticker: sticker.map(str::to_owned),
            reaction: None,
        }
    }

    #[tokio::test]
    async fn sticker_alone_replies_and_is_remembered_by_emoji() {
        let (bot, api) = fake_bot_api().await;

        let sent = assert_ok!(
            send(
                &bot,
                Some(&stickers()),
                &mention(),
                answer(None, Some("😡"))
            )
            .await
        );

        assert_eq!(sent.message.id, MessageId(9));
        assert_eq!(sent.text, "(sticker 😡)");
        assert_none!(sent.sticker);
        let [(method, body)] = assert_ok!(<[_; 1]>::try_from(assert_ok!(api.lock()).clone()));
        assert_eq!(method, "sendsticker");
        assert!(body.contains("angry-sticker"), "{body}");
        assert!(body.contains("reply_parameters"), "{body}");
    }

    #[tokio::test]
    async fn sticker_follows_a_text_answer_without_replying() {
        let (bot, api) = fake_bot_api().await;

        let sent = assert_ok!(
            send(
                &bot,
                Some(&stickers()),
                &mention(),
                answer(Some("Box. Now."), Some("😡"))
            )
            .await
        );

        assert_eq!(sent.message.id, MessageId(9));
        assert_eq!(sent.text, "Box. Now.");
        assert_some_eq!(sent.sticker, (MessageId(10), "(sticker 😡)".to_owned()));
        let [(first, text_body), (second, sticker_body)] =
            assert_ok!(<[_; 2]>::try_from(assert_ok!(api.lock()).clone()));
        assert_eq!(
            (first.as_str(), second.as_str()),
            ("sendmessage", "sendsticker")
        );
        assert!(text_body.contains("Box. Now."), "{text_body}");
        assert!(text_body.contains("reply_parameters"), "{text_body}");
        assert!(sticker_body.contains("angry-sticker"), "{sticker_body}");
        assert!(!sticker_body.contains("reply_parameters"), "{sticker_body}");
    }

    #[tokio::test]
    async fn sticker_outside_the_set_sends_only_the_text() {
        let (bot, api) = fake_bot_api().await;

        assert_ok!(send(&bot, None, &mention(), answer(Some("Box."), Some("😡"))).await);
        assert_matches!(
            send(&bot, None, &mention(), answer(None, Some("😡"))).await,
            Err(ReplyError::MissingSticker)
        );

        let methods = assert_ok!(api.lock())
            .iter()
            .map(|(method, _)| method.clone())
            .collect::<Vec<_>>();
        assert_eq!(methods, ["sendmessage"]);
    }

    #[tokio::test]
    async fn react_sets_the_emoji_on_the_answered_message() {
        let (bot, api) = fake_bot_api().await;

        react(&bot, &mention(), "🤡").await;

        let [(method, body)] = assert_ok!(<[_; 1]>::try_from(assert_ok!(api.lock()).clone()));
        assert_eq!(method, "setmessagereaction");
        let body: Value = assert_ok!(serde_json::from_str(&body));
        assert_some_eq!(body.get("message_id"), &json!(2));
        assert_some_eq!(
            body.get("reaction"),
            &json!([{ "type": "emoji", "emoji": "🤡" }])
        );
    }
}
