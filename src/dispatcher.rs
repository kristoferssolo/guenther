use guenther::{
    commands::{AdminContext, CommandContext, RouteAction, answer, route_message},
    handler::{HandlerError, MediaHandlers},
    status::BotStatus,
};
use guenther_chat_messages::ChatMessages;
use guenther_core::{
    comments::{Comments, failure_comment},
    telemetry::{ErrorChain, posthog},
    utils::{NO_LINK_PREVIEW, text_or_caption},
};
use guenther_f1::F1;
use guenther_media::{cache::MediaCache, link::MediaLink, media_posts::MediaPosts};
use guenther_mini_app::MediaFiles;
use guenther_voice_lines::{VoiceLines, answer_inline_query};
use guenther_wrapped::{FinalePost, VerdictStore, Wrapped};
use std::{sync::Arc, time::Instant};
use teloxide::{
    dispatching::{UpdateFilterExt, UpdateHandler},
    dptree,
    prelude::*,
    types::{ChatId, InlineQuery, MessageReactionUpdated, User},
};
use tracing::{Instrument, Span, debug, error, error_span, info, warn};

#[cfg(feature = "llm-captions")]
use guenther::handler::ReplyResponder;
#[cfg(feature = "llm-captions")]
use guenther_chat_messages::MemoryStore;

#[cfg(feature = "bingo")]
use guenther_bingo::{AdminCache, BingoStore, answer_callback, observe_message_users};
#[cfg(feature = "bingo")]
use guenther_core::telegram_file::TelegramFiles;
#[cfg(feature = "bingo")]
use teloxide::types::CallbackQuery;

#[derive(Clone)]
pub struct AppState {
    pub bot_name: Arc<str>,
    pub comments: Arc<Comments>,
    pub f1: F1,
    pub admin_chat_id: Option<ChatId>,
    pub voice_lines: VoiceLines,
    pub media_posts: MediaPosts,
    pub chat_messages: ChatMessages,
    pub wrapped: Wrapped,
    pub finale_post: FinalePost,
    pub wrapped_verdicts: VerdictStore,
    pub wrapped_media: MediaFiles,
    /// Shared `PostHog` client; `None` when `POSTHOG_PROJECT_TOKEN` is not set.
    pub posthog: Option<Arc<posthog::Client>>,
    #[cfg(feature = "bingo")]
    pub telegram_files: TelegramFiles,
    /// In-character replies; `None` when `OpenRouter` is not configured.
    #[cfg(feature = "llm-captions")]
    pub replies: Option<ReplyResponder>,
    #[cfg(feature = "llm-captions")]
    pub memory: MemoryStore,
    pub status: Arc<BotStatus>,
}

impl AppState {
    /// Tie the update's sender to their `PostHog` person. Call it first in
    /// every update handler; calls made later for that user, such as captured
    /// events and exceptions, must use `guenther_core::telemetry::distinct_id`.
    fn identify(&self, user: Option<&User>) {
        if let (Some(client), Some(user)) = (&self.posthog, user) {
            posthog::identify_user(client, user);
        }
    }

    /// Capture an event for the update's sender. Skipped when `PostHog` is
    /// unset or the update has no sender, so nothing is attributed to nobody.
    fn capture(&self, user: Option<&User>, event: &str, props: &[(&str, &str)]) {
        let (Some(client), Some(user)) = (&self.posthog, user) else {
            return;
        };
        let mut event = posthog::Event::new(event, posthog::distinct_id(user).as_str());
        for (key, value) in props {
            if event.insert_prop(*key, *value).is_err() {
                return;
            }
        }
        client.capture(event);
    }
}

pub fn schema() -> UpdateHandler<color_eyre::Report> {
    let schema = dptree::entry()
        .branch(Update::filter_message().endpoint(message_handler))
        .branch(Update::filter_edited_message().endpoint(edited_message_handler))
        .branch(Update::filter_message_reaction_updated().endpoint(message_reaction_handler));
    #[cfg(feature = "bingo")]
    let schema = schema.branch(Update::filter_callback_query().endpoint(bingo_callback_handler));
    schema.branch(Update::filter_inline_query().endpoint(inline_query_handler))
}

// Context spans use the `error` level so their fields stay on warnings and
// errors under any `RUST_LOG` that keeps those events; the formatter does not
// print span levels.
#[tracing::instrument(
    name = "telegram.message",
    level = "error",
    skip_all,
    fields(
        chat_id = msg.chat.id.0,
        message_id = msg.id.0,
        user_id = msg.from.as_ref().map(|user| user.id.0),
        route = tracing::field::Empty,
        command = tracing::field::Empty,
    )
)]
async fn message_handler(
    bot: Bot,
    msg: Message,
    handlers: MediaHandlers,
    state: AppState,
    cache: MediaCache,
    #[cfg(feature = "bingo")] bingo_store: BingoStore,
    #[cfg(feature = "bingo")] admin_cache: AdminCache,
) -> color_eyre::Result<()> {
    let span = Span::current();
    state.identify(msg.from.as_ref());
    // Before commands, so `/wrapped optout` also deletes its own message.
    if let Err(err) = state.chat_messages.record_message(&msg).await {
        warn!(error = %ErrorChain(&err), "Failed to record the chat message");
    }

    #[cfg(feature = "voice-line-capture")]
    if let Err(err) = state.voice_lines.capture(&bot, &msg).await {
        warn!(error = %ErrorChain(&err), "Failed to capture incoming voice line metadata");
    }

    #[cfg(feature = "bingo")]
    if let Err(err) = observe_message_users(&bingo_store, &msg).await {
        warn!(error = %ErrorChain(&err), "Failed to remember Telegram user for bingo");
    }

    match route_message(text_or_caption(&msg), &state.bot_name) {
        RouteAction::HandleCommand(cmd) => {
            span.record("route", "command");
            let command = <&'static str>::from(&cmd);
            span.record("command", command);
            let started_at = Instant::now();
            let answered = answer(
                &bot,
                &msg,
                cmd,
                CommandContext {
                    comments: &state.comments,
                    f1: &state.f1,
                    media_posts: &state.media_posts,
                    chat_messages: &state.chat_messages,
                    wrapped: &state.wrapped,
                    finale_post: &state.finale_post,
                    wrapped_verdicts: &state.wrapped_verdicts,
                    wrapped_media: &state.wrapped_media,
                    admin: AdminContext {
                        chat_id: state.admin_chat_id,
                        handlers: &handlers,
                        cache: &cache,
                        status: &state.status,
                    },
                    #[cfg(feature = "llm-captions")]
                    replies: state.replies.as_ref(),
                    #[cfg(feature = "llm-captions")]
                    memory: &state.memory,
                    #[cfg(feature = "bingo")]
                    bingo_store: &bingo_store,
                    #[cfg(feature = "bingo")]
                    admin_cache: &admin_cache,
                    #[cfg(feature = "bingo")]
                    telegram_files: &state.telegram_files,
                },
            )
            .await;
            match answered {
                Ok(()) => {
                    info!(elapsed = ?started_at.elapsed(), "Handled command");
                    state.capture(
                        msg.from.as_ref(),
                        "bot_command_used",
                        &[("command", command)],
                    );
                }
                Err(err) => error!(error = %ErrorChain(&err), "Failed to answer command"),
            }
        }
        action @ (RouteAction::HandleMessage | RouteAction::Ignore) => {
            let links = handlers.extract(msg.text(), msg.caption());
            // Supported links take precedence over an in-character reply.
            // Messages without text can still be sticker or media replies.
            #[cfg(feature = "llm-captions")]
            if let Some(replies) = &state.replies
                && let Some(reply) = replies.detect(&msg)
                && links.is_empty()
            {
                span.record("route", "reply");
                replies.answer(&bot, reply);
                return Ok(());
            }
            if matches!(action, RouteAction::Ignore) {
                span.record("route", "ignored");
                return Ok(());
            }
            span.record("route", "message");
            process_message(&bot, &msg, &links, &handlers, &cache, &state).await;
        }
    }

    Ok(())
}

#[tracing::instrument(
    name = "telegram.edited_message",
    level = "error",
    skip_all,
    fields(
        chat_id = msg.chat.id.0,
        message_id = msg.id.0,
        user_id = msg.from.as_ref().map(|user| user.id.0),
    )
)]
async fn edited_message_handler(msg: Message, state: AppState) -> color_eyre::Result<()> {
    state.identify(msg.from.as_ref());
    if let Err(err) = state.chat_messages.record_edit(&msg).await {
        warn!(error = %ErrorChain(&err), "Failed to record the message edit");
    }
    Ok(())
}

#[tracing::instrument(
    name = "telegram.message_reaction",
    level = "error",
    skip_all,
    fields(
        chat_id = update.chat.id.0,
        message_id = update.message_id.0,
        user_id = update.user().map(|user| user.id.0),
    )
)]
async fn message_reaction_handler(
    update: MessageReactionUpdated,
    state: AppState,
) -> color_eyre::Result<()> {
    state.identify(update.user());
    if let Err(err) = state.chat_messages.record_reaction(&update).await {
        warn!(error = %ErrorChain(&err), "Failed to record the message reaction");
    }
    Ok(())
}

#[tracing::instrument(
    name = "telegram.inline_query",
    level = "error",
    skip_all,
    fields(user_id = query.from.id.0)
)]
async fn inline_query_handler(
    bot: Bot,
    query: InlineQuery,
    state: AppState,
) -> color_eyre::Result<()> {
    state.identify(Some(&query.from));
    // Telegram sends a query per keystroke, so only failures are worth more
    // than debug.
    match answer_inline_query(bot, query, &state.voice_lines).await {
        Ok(results) => debug!(results, "Answered inline query"),
        Err(err) => warn!(error = %ErrorChain(&err), "Failed to answer inline query"),
    }
    Ok(())
}

#[cfg(feature = "bingo")]
#[tracing::instrument(
    name = "telegram.callback",
    level = "error",
    skip_all,
    fields(
        chat_id = query.regular_message().map(|message| message.chat.id.0),
        message_id = query.regular_message().map(|message| message.id.0),
        user_id = query.from.id.0,
    )
)]
async fn bingo_callback_handler(
    bot: Bot,
    query: CallbackQuery,
    bingo_store: BingoStore,
    admin_cache: AdminCache,
    state: AppState,
) -> color_eyre::Result<()> {
    state.identify(Some(&query.from));
    if let Err(err) = answer_callback(&bot, &query, &bingo_store, &admin_cache).await {
        error!(error = %ErrorChain(&err), "Failed to answer bingo callback");
    }
    Ok(())
}

async fn process_message(
    bot: &Bot,
    msg: &Message,
    links: &[MediaLink],
    handlers: &MediaHandlers,
    cache: &MediaCache,
    state: &AppState,
) {
    let media_posts = &state.media_posts;
    let admin_chat_id = state.admin_chat_id;
    for link in links {
        let span = error_span!("media", platform = %link.platform, url = %link.original_url);
        let handled = handlers
            .handle(bot, msg, link, cache, media_posts)
            .instrument(span.clone())
            .await;
        let platform = link.platform.to_string();
        let event = if handled.is_ok() {
            "media_link_processed"
        } else {
            "media_link_failed"
        };
        let mut attributes = vec![("platform", platform.as_str())];
        if let Err(err) = &handled
            && let Some(code) = err.cobalt_code()
        {
            attributes.push(("cobalt_code", code));
        }
        state.capture(msg.from.as_ref(), event, &attributes);
        let person = msg.from.as_ref().map(posthog::distinct_id);
        if let Some(person) = &person {
            attributes.push(("posthogDistinctId", person.as_str()));
        }
        if handled.is_ok() {
            posthog::logs::info("Media link processed", &attributes);
        } else {
            posthog::logs::warn("Media link failed", &attributes);
        }
        if let Err(err) = &handled {
            handlers.stats().record_failure(link.platform);
            report_media_failure(bot, msg.chat.id, admin_chat_id, link, err)
                .instrument(span)
                .await;
        }
    }
}

async fn report_media_failure(
    bot: &Bot,
    chat_id: ChatId,
    admin_chat_id: Option<ChatId>,
    link: &MediaLink,
    err: &HandlerError,
) {
    error!(error = %ErrorChain(err), "Media handler failed");
    // Rendered up front: the borrowed `dyn Error` is not `Send` across awaits.
    let err = ErrorChain(err).to_string();
    if let Err(err) = bot.send_message(chat_id, failure_comment()).await {
        warn!(error = %ErrorChain(&err), "Failed to send the failure reply");
    }
    let Some(admin_chat_id) = admin_chat_id else {
        return;
    };
    let report = format!("{} failed: {}\n{err}", link.platform, link.original_url);
    if let Err(err) = bot
        .send_message(admin_chat_id, report)
        .link_preview_options(NO_LINK_PREVIEW)
        .await
    {
        warn!(error = %ErrorChain(&err), "Failed to report the failure to the admin chat");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use claims::assert_ok;
    use futures::stream::{self, Empty};
    use guenther::handler::{MediaFitter, UploadLimits};
    use guenther_chat_messages::StoredMedia;
    use guenther_core::{
        config::{
            CobaltConfig, DEFAULT_STORED_MEDIA_DIR, F1Config, FfmpegConfig, PlatformConfig,
            TelegramConfig,
        },
        db,
        ffmpeg::Ffmpeg,
        telegram_file::TelegramFiles,
    };
    use guenther_media::download::platform::Downloader;
    use jiff::tz::TimeZone;
    use std::{convert::Infallible, sync::Mutex};
    use teloxide::{
        dptree::di::DependencyMap,
        stop::{StopToken, mk_stop_token},
        types::AllowedUpdate,
        update_listeners::{AsUpdateStream, UpdateListener},
    };
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };
    use url::Url;

    struct HintRecorder {
        allowed_updates: Arc<Mutex<Vec<AllowedUpdate>>>,
        token: StopToken,
    }

    impl<'a> AsUpdateStream<'a> for HintRecorder {
        type StreamErr = Infallible;
        type Stream = Empty<Result<Update, Infallible>>;

        fn as_stream(&'a mut self) -> Self::Stream {
            stream::empty()
        }
    }

    impl UpdateListener for HintRecorder {
        type Err = Infallible;

        fn stop_token(&mut self) -> StopToken {
            self.token.clone()
        }

        fn hint_allowed_updates(&mut self, hint: &mut dyn Iterator<Item = AllowedUpdate>) {
            let mut recorded = assert_ok!(self.allowed_updates.lock());
            recorded.extend(hint);
        }
    }

    async fn test_deps() -> DependencyMap {
        let pool = assert_ok!(db::connect("sqlite::memory:").await);
        let comments = Arc::new(Comments::default());
        let f1 = assert_ok!(F1::new(F1Config::default(), pool.clone()));
        let media_cache = MediaCache::new(pool.clone());
        let media_posts = MediaPosts::new(pool.clone());
        #[cfg(feature = "bingo")]
        let bingo_store = BingoStore::new(pool.clone());
        let chat_messages = ChatMessages::new(pool.clone());
        let finale_post = assert_ok!(FinalePost::new(pool.clone(), "guenther_bot", "wrapped"));
        let wrapped_verdicts = VerdictStore::new(pool.clone());
        #[cfg(feature = "llm-captions")]
        let memory = MemoryStore::new(pool.clone());
        let wrapped_media = MediaFiles::new(
            Bot::new("1:token"),
            TelegramFiles::default(),
            StoredMedia::new(DEFAULT_STORED_MEDIA_DIR),
            Ffmpeg::new(&FfmpegConfig::default()),
        );
        let wrapped = assert_ok!(Wrapped::new(pool, TimeZone::UTC));
        let downloader = assert_ok!(Downloader::new(CobaltConfig::default()));
        let handlers = assert_ok!(MediaHandlers::new(
            &PlatformConfig::default(),
            downloader,
            MediaFitter::new(
                Ffmpeg::new(&FfmpegConfig::default()),
                UploadLimits::for_telegram(&TelegramConfig::default()),
            ),
            Arc::clone(&comments),
        ));
        let status = Arc::new(BotStatus::new(handlers.clone(), media_cache.clone()));
        let state = AppState {
            bot_name: "guenther_bot".into(),
            comments,
            f1,
            admin_chat_id: None,
            voice_lines: VoiceLines::from_env(),
            media_posts,
            chat_messages,
            wrapped,
            finale_post,
            wrapped_verdicts,
            wrapped_media,
            posthog: None,
            #[cfg(feature = "bingo")]
            telegram_files: TelegramFiles::default(),
            #[cfg(feature = "llm-captions")]
            replies: None,
            #[cfg(feature = "llm-captions")]
            memory,
            status,
        };
        #[cfg_attr(not(feature = "bingo"), allow(unused_mut))]
        let mut deps = dptree::deps![handlers, state, media_cache];
        #[cfg(feature = "bingo")]
        deps.insert(bingo_store);
        #[cfg(feature = "bingo")]
        deps.insert(AdminCache::default());
        deps
    }

    #[tokio::test]
    async fn dispatcher_hints_message_reaction_in_allowed_updates() {
        let listener = assert_ok!(TcpListener::bind("127.0.0.1:0").await);
        let addr = assert_ok!(listener.local_addr());
        let server = tokio::spawn(async move {
            let (mut socket, _) = assert_ok!(listener.accept().await);
            let mut request = [0u8; 1024];
            let _ = assert_ok!(socket.read(&mut request).await);
            let body = r#"{"ok":true,"result":{"id":1,"is_bot":true,"first_name":"Guenther","username":"guenther_bot","can_join_groups":true,"can_read_all_group_messages":true,"supports_inline_queries":true,"can_connect_to_business":false,"has_main_web_app":false}}"#;
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len(),
            );
            assert_ok!(socket.write_all(response.as_bytes()).await);
        });

        let api_url = assert_ok!(Url::parse(&format!("http://{addr}")));
        let bot = Bot::new("test-token").set_api_url(api_url);
        let allowed_updates = Arc::new(Mutex::new(Vec::new()));
        let (token, _flag) = mk_stop_token();
        let recorder = HintRecorder {
            allowed_updates: Arc::clone(&allowed_updates),
            token,
        };

        assert_ok!(
            Dispatcher::builder(bot, schema())
                .dependencies(test_deps().await)
                .build()
                .try_dispatch_with_listener(recorder, LoggingErrorHandler::new())
                .await
        );
        assert_ok!(server.await);

        let hinted = assert_ok!(allowed_updates.lock()).clone();
        assert!(hinted.contains(&AllowedUpdate::Message));
        assert!(hinted.contains(&AllowedUpdate::EditedMessage));
        assert!(hinted.contains(&AllowedUpdate::MessageReaction));
        assert!(hinted.contains(&AllowedUpdate::InlineQuery));
        #[cfg(feature = "bingo")]
        assert!(hinted.contains(&AllowedUpdate::CallbackQuery));
        #[cfg(not(feature = "bingo"))]
        assert!(!hinted.contains(&AllowedUpdate::CallbackQuery));
    }
}
