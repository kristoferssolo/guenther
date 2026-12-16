use color_eyre::eyre::WrapErr;
use dotenvy::dotenv;
use guenther::{
    commands::{AdminContext, CommandContext, RouteAction, answer, route_message},
    handler::{HandlerError, MediaFitter, MediaHandlers, UploadLimits},
    status::BotStatus,
    stickers::Stickers,
};
use guenther_chat_messages::{ChatMessages, StoredMedia};
use guenther_core::{
    comments::{Comments, failure_comment},
    config::Config,
    db,
    ffmpeg::Ffmpeg,
    telemetry::{ErrorChain, setup_logger},
    utils::{NO_LINK_PREVIEW, text_or_caption},
};
use guenther_f1::F1;
use guenther_media::{
    cache::MediaCache, download::platform::Downloader, link::MediaLink, media_posts::MediaPosts,
};
use guenther_mini_app::{MediaFiles, MiniApp};
use guenther_voice_lines::{VoiceLines, answer_inline_query};
use guenther_wrapped::{FinalePost, VerdictStore, Wrapped};
use std::{net::SocketAddr, sync::Arc, time::Instant};
use teloxide::{
    dispatching::{UpdateFilterExt, UpdateHandler},
    dptree,
    prelude::*,
    types::{ChatId, InlineQuery, MessageReactionUpdated},
};
use tokio::net::TcpListener;
use tracing::{Instrument, Span, debug, error, error_span, info, warn};

#[cfg(feature = "llm-captions")]
use guenther::handler::{RecentChat, ReplyResponder};
#[cfg(feature = "llm-captions")]
use guenther_chat_messages::MemoryStore;
use guenther_core::telegram_file::TelegramFiles;
#[cfg(feature = "llm-captions")]
use guenther_llm::{
    Captioner, learned_lines::LearnedLines, memory::MemoryJob, prompt_store::PromptStore,
    reply_threads::ReplyThreads,
};
#[cfg(feature = "llm-captions")]
use guenther_mini_app::Verdicts;
#[cfg(feature = "llm-captions")]
use guenther_web_page::PageFetcher;
#[cfg(feature = "llm-captions")]
use sqlx::SqlitePool;
#[cfg(feature = "llm-captions")]
use teloxide::types::Me;

#[cfg(feature = "bingo")]
use guenther_bingo::{AdminCache, BingoStore, answer_callback, observe_message_users};

#[derive(Clone)]
struct AppState {
    bot_name: Arc<str>,
    comments: Arc<Comments>,
    f1: F1,
    admin_chat_id: Option<ChatId>,
    voice_lines: VoiceLines,
    media_posts: MediaPosts,
    chat_messages: ChatMessages,
    wrapped: Wrapped,
    finale_post: FinalePost,
    wrapped_verdicts: VerdictStore,
    wrapped_media: MediaFiles,
    #[cfg(feature = "bingo")]
    telegram_files: TelegramFiles,
    /// In-character replies; `None` when `OpenRouter` is not configured.
    #[cfg(feature = "llm-captions")]
    replies: Option<ReplyResponder>,
    #[cfg(feature = "llm-captions")]
    memory: MemoryStore,
    status: Arc<BotStatus>,
}

#[tokio::main]
async fn main() -> color_eyre::Result<()> {
    dotenv().ok();
    color_eyre::install()?;
    setup_logger();

    let comments = load_comments().await;
    let config = Config::from_env();
    let telegram_files = TelegramFiles::from_config(&config.telegram);
    let voice_lines = VoiceLines::from_env();
    #[cfg(feature = "voice-line-capture")]
    let voice_lines = voice_lines.with_telegram_files(telegram_files.clone());

    let mut bot = Bot::from_env();
    if let Some(api_url) = config.telegram.api_url.clone() {
        bot = bot.set_api_url(api_url);
    }
    let upload_limits = UploadLimits::for_telegram(&config.telegram);
    let me = bot.get_me().await?;
    let bot_name: Arc<str> = me.username().into();

    info!(
        name = %bot_name,
        version = env!("CARGO_PKG_VERSION"),
        api_host = bot.api_url().host_str(),
        local_api = config.telegram.is_local(),
        upload_limit = upload_limits.file,
        "Bot starting"
    );

    let pool = db::connect(&config.database_url).await?;
    let f1 = F1::new(config.f1, pool.clone())?;
    let media_cache = MediaCache::new(pool.clone());
    let media_posts = MediaPosts::new(pool.clone());
    let chat_messages = ChatMessages::new(pool.clone());
    let wrapped = Wrapped::new(pool.clone(), config.time_zone.clone())?;
    info!("Database ready");

    let finale_post = FinalePost::new(pool.clone(), &bot_name, &config.mini_app_short_name)
        .wrap_err("Failed to build the Wrapped Mini App link")?;
    finale_post.start(&bot, &f1, &wrapped);

    let ffmpeg = Ffmpeg::new(&config.ffmpeg);
    let handlers = MediaHandlers::new(
        &config.platforms,
        Downloader::new(config.cobalt.clone())?,
        MediaFitter::new(ffmpeg.clone(), upload_limits),
        comments.clone(),
    )?
    .with_stickers(load_stickers(&bot, &config).await);
    #[cfg(feature = "llm-captions")]
    let (handlers, replies, verdicts) = enable_llm(
        handlers,
        &config,
        &ffmpeg,
        &comments,
        &telegram_files,
        &pool,
        &me,
    )?;
    log_enabled_platforms(&handlers);

    let mini_app = MiniApp::new(
        bot.clone(),
        telegram_files.clone(),
        StoredMedia::new(&config.wrapped_media_dir),
        ffmpeg,
        wrapped.clone(),
        f1.clone(),
    )?;
    #[cfg(feature = "llm-captions")]
    let mini_app = mini_app.with_verdicts(verdicts);
    let wrapped_media = mini_app.media().clone();
    start_mini_app(config.http_addr, mini_app).await?;

    let state = AppState {
        bot_name,
        comments,
        f1,
        admin_chat_id: config.chat_id.map(ChatId),
        voice_lines,
        media_posts,
        chat_messages,
        wrapped,
        finale_post,
        wrapped_verdicts: VerdictStore::new(pool.clone()),
        wrapped_media,
        #[cfg(feature = "bingo")]
        telegram_files,
        #[cfg(feature = "llm-captions")]
        replies,
        #[cfg(feature = "llm-captions")]
        memory: MemoryStore::new(pool.clone()),
        status: Arc::new(BotStatus::new(handlers.clone(), media_cache.clone())),
    };

    #[cfg_attr(not(feature = "bingo"), allow(unused_mut))]
    let mut deps = dptree::deps![handlers, state, media_cache];
    #[cfg(feature = "bingo")]
    {
        deps.insert(BingoStore::new(pool));
        deps.insert(AdminCache::default());
    }

    Dispatcher::builder(bot, schema())
        .dependencies(deps)
        .enable_ctrlc_handler()
        .build()
        .dispatch()
        .await;
    info!("Bot stopped");

    Ok(())
}

/// The comments in `comments.txt`, or the fallback comments when it cannot
/// be read.
async fn load_comments() -> Arc<Comments> {
    let comments = Comments::load_from_file("comments.txt")
        .await
        .unwrap_or_else(|err| {
            warn!(
                error = %ErrorChain(&err),
                path = "comments.txt",
                "Failed to load comments; using fallback comments"
            );
            Comments::default()
        });
    Arc::new(comments)
}

/// The configured sticker set, or `None` when none is configured or it
/// cannot be loaded, so a missing set never stops the bot.
async fn load_stickers(bot: &Bot, config: &Config) -> Option<Stickers> {
    let sticker_config = config.stickers.as_ref()?;
    let set_name = &sticker_config.set_name;
    match Stickers::load(bot, sticker_config).await {
        Ok(stickers) if stickers.is_empty() => {
            warn!(set_name, "Sticker set is empty; stickers disabled");
            None
        }
        Ok(stickers) => {
            info!(
                set_name,
                sticker_count = stickers.len(),
                media_chance = sticker_config.media_chance,
                "Stickers enabled"
            );
            Some(stickers)
        }
        Err(err) => {
            warn!(error = %ErrorChain(&err), set_name, "Failed to load the sticker set; stickers disabled");
            None
        }
    }
}

fn log_enabled_platforms(handlers: &MediaHandlers) {
    let enabled_platforms = handlers
        .enabled_platforms()
        .map(|platform| platform.to_string())
        .collect::<Vec<_>>();
    info!(?enabled_platforms, "Platform handlers configured");
}

/// Bind the Mini App server to `addr` and serve `mini_app` in the background.
async fn start_mini_app(addr: SocketAddr, mini_app: MiniApp) -> color_eyre::Result<()> {
    let listener = TcpListener::bind(addr)
        .await
        .wrap_err_with(|| format!("Failed to bind the Mini App server to {addr}"))?;
    info!(%addr, "Mini App server listening");
    tokio::spawn(async move {
        if let Err(err) = guenther_mini_app::serve(listener, mini_app).await {
            error!(error = %ErrorChain(&err), "Mini App server stopped");
        }
    });
    Ok(())
}

fn schema() -> UpdateHandler<color_eyre::Report> {
    let schema = dptree::entry()
        .branch(Update::filter_message().endpoint(message_handler))
        .branch(Update::filter_edited_message().endpoint(edited_message_handler))
        .branch(Update::filter_message_reaction_updated().endpoint(message_reaction_handler));
    #[cfg(feature = "bingo")]
    let schema = schema.branch(Update::filter_callback_query().endpoint(bingo_callback_handler));
    schema.branch(Update::filter_inline_query().endpoint(inline_query_handler))
}

/// Attach LLM captions to `handlers`, build in-character replies and Wrapped
/// verdicts, and start the memory job when `OpenRouter` is configured.
#[cfg(feature = "llm-captions")]
fn enable_llm(
    handlers: MediaHandlers,
    config: &Config,
    ffmpeg: &Ffmpeg,
    comments: &Arc<Comments>,
    files: &TelegramFiles,
    pool: &SqlitePool,
    me: &Me,
) -> color_eyre::Result<(MediaHandlers, Option<ReplyResponder>, Option<Verdicts>)> {
    let Some(openrouter) = &config.openrouter else {
        info!("LLM captions, replies, and verdicts disabled; OpenRouter is not configured");
        return Ok((handlers, None, None));
    };
    info!(
        model = %openrouter.model,
        video_input = openrouter.video_input,
        reply_cooldown = ?openrouter.reply_cooldown,
        "LLM captions, replies, and verdicts enabled"
    );
    // `CHAT_ID` is the owner's private chat when it is a user id.
    let owner = config.chat_id.map(ChatId).and_then(ChatId::as_user);
    let memory = MemoryStore::new(pool.clone());
    let captioner = Captioner::new(
        openrouter,
        ffmpeg.clone(),
        comments.clone(),
        PromptStore::new(pool.clone()),
        LearnedLines::new(pool.clone()),
        memory.clone(),
        owner,
    )?;
    MemoryJob::new(memory, captioner.clone()).start();
    let threads = ReplyThreads::new(pool.clone());
    let recent_chat = RecentChat::new(ChatMessages::new(pool.clone()), threads.clone());
    let replies = ReplyResponder::new(
        captioner.clone(),
        files.clone(),
        threads,
        PageFetcher::new()?,
        me.id,
        me.username().into(),
        openrouter.reply_cooldown,
    )
    .with_stickers(handlers.stickers().cloned())
    .with_recent_chat(recent_chat);
    let verdicts = Verdicts::new(pool.clone(), captioner.clone());
    Ok((
        handlers.with_captioner(captioner, files.clone()),
        Some(replies),
        Some(verdicts),
    ))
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
            span.record("command", <&'static str>::from(&cmd));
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
                Ok(()) => info!(elapsed = ?started_at.elapsed(), "Handled command"),
                Err(err) => error!(error = %ErrorChain(&err), "Failed to answer command"),
            }
        }
        action @ (RouteAction::HandleMessage | RouteAction::Ignore) => {
            // Supported links take precedence over an in-character reply.
            // Messages without text can still be sticker or GIF replies.
            #[cfg(feature = "llm-captions")]
            if let Some(replies) = &state.replies
                && let Some(reply) = replies.detect(&msg)
                && handlers.extract(msg.text(), msg.caption()).is_empty()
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
            process_message(
                &bot,
                &msg,
                &handlers,
                &cache,
                &state.media_posts,
                state.admin_chat_id,
            )
            .await;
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
    query: teloxide::types::CallbackQuery,
    bingo_store: BingoStore,
    admin_cache: AdminCache,
) -> color_eyre::Result<()> {
    if let Err(err) = answer_callback(&bot, &query, &bingo_store, &admin_cache).await {
        error!(error = %ErrorChain(&err), "Failed to answer bingo callback");
    }
    Ok(())
}

async fn process_message(
    bot: &Bot,
    msg: &Message,
    handlers: &MediaHandlers,
    cache: &MediaCache,
    media_posts: &MediaPosts,
    admin_chat_id: Option<ChatId>,
) {
    for link in handlers.extract(msg.text(), msg.caption()) {
        let span = error_span!("media", platform = %link.platform, url = %link.original_url);
        let handled = handlers
            .handle(bot, msg, &link, cache, media_posts)
            .instrument(span.clone())
            .await;
        if let Err(err) = handled {
            handlers.stats().record_failure(link.platform);
            report_media_failure(bot, msg.chat.id, admin_chat_id, &link, &err)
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
    // Rendered up front: the borrowed `dyn Error` is not `Send` across awaits.
    let err = ErrorChain(err).to_string();
    error!(error = %err, "Media handler failed");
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
    use guenther_core::config::{
        CobaltConfig, F1Config, FfmpegConfig, PlatformConfig, TelegramConfig,
    };
    use std::{convert::Infallible, sync::Mutex};
    use teloxide::{
        dptree::di::DependencyMap,
        stop::{StopToken, mk_stop_token},
        types::AllowedUpdate,
        update_listeners::{AsUpdateStream, UpdateListener},
    };
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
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
            StoredMedia::new(guenther_core::config::DEFAULT_STORED_MEDIA_DIR),
            Ffmpeg::new(&FfmpegConfig::default()),
        );
        let wrapped = assert_ok!(Wrapped::new(pool, jiff::tz::TimeZone::UTC));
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
