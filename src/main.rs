mod dispatcher;

use crate::dispatcher::{AppState, schema};
use color_eyre::eyre::WrapErr;
use dotenvy::dotenv;
use guenther::{
    handler::{MediaFitter, MediaHandlers, UploadLimits},
    status::BotStatus,
    stickers::Stickers,
};
use guenther_chat_messages::{ChatMessages, StoredMedia};
use guenther_core::{
    comments::Comments,
    config::Config,
    db,
    ffmpeg::Ffmpeg,
    telegram_file::TelegramFiles,
    telemetry::{
        ErrorChain, PostHogErrorHandler, posthog_log_info, setup_logger, setup_posthog,
        setup_posthog_logs, shutdown_posthog_logs,
    },
};
use guenther_f1::F1;
use guenther_media::{cache::MediaCache, download::platform::Downloader, media_posts::MediaPosts};
use guenther_mini_app::MiniApp;
use guenther_voice_lines::VoiceLines;
use guenther_wrapped::{FinalePost, VerdictStore, Wrapped};
use std::{net::SocketAddr, sync::Arc, time::Duration};
use teloxide::{
    dptree,
    prelude::*,
    types::{ChatId, Me},
};
use tokio::net::TcpListener;
use tracing::{error, info, warn};

#[cfg(feature = "llm-captions")]
use guenther::handler::{RecentChat, ReplyResponder};
#[cfg(feature = "llm-captions")]
use guenther_chat_messages::MemoryStore;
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

#[cfg(feature = "bingo")]
use guenther_bingo::{AdminCache, BingoStore};

#[tokio::main]
async fn main() -> color_eyre::Result<()> {
    dotenv().ok();
    color_eyre::install()?;
    setup_logger();
    let posthog = setup_posthog().await;
    setup_posthog_logs().await;

    let comments = load_comments().await;
    let config = Config::from_env();
    let telegram_files = TelegramFiles::from_config(&config.telegram);
    let voice_lines = VoiceLines::from_env();
    #[cfg(feature = "voice-line-capture")]
    let voice_lines = voice_lines.with_telegram_files(telegram_files.clone());

    #[cfg_attr(not(feature = "llm-captions"), allow(unused_variables))]
    let (bot, me, bot_name, upload_limits) = connect_bot(&config).await?;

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
    let memory = MemoryStore::new(pool.clone());
    #[cfg(feature = "llm-captions")]
    let (handlers, replies, verdicts) = enable_llm(
        handlers,
        LlmDeps {
            config: &config,
            ffmpeg: &ffmpeg,
            comments: &comments,
            files: &telegram_files,
            chat_messages: &chat_messages,
            memory: &memory,
            pool: &pool,
            me: &me,
            posthog: &posthog,
        },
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
        posthog: posthog.clone(),
        #[cfg(feature = "bingo")]
        telegram_files,
        #[cfg(feature = "llm-captions")]
        replies,
        #[cfg(feature = "llm-captions")]
        memory,
        status: Arc::new(BotStatus::new(handlers.clone(), media_cache.clone())),
    };

    #[cfg_attr(not(feature = "bingo"), allow(unused_mut))]
    let mut deps = dptree::deps![handlers, state, media_cache];
    #[cfg(feature = "bingo")]
    {
        deps.insert(BingoStore::new(pool));
        deps.insert(AdminCache::default());
    }

    posthog_log_info(
        "Bot dispatcher started",
        &[("service.version", env!("CARGO_PKG_VERSION"))],
    );
    Dispatcher::builder(bot, schema())
        .dependencies(deps)
        .error_handler(PostHogErrorHandler::new(posthog.clone()))
        .enable_ctrlc_handler()
        .build()
        .dispatch()
        .await;
    info!("Bot stopped");
    posthog_log_info("Bot dispatcher stopped", &[]);
    shutdown_posthog_logs().await;

    // `capture` is fire-and-forget, so deliver queued events before exiting.
    if let Some(client) = &posthog {
        let delivered = tokio::time::timeout(Duration::from_secs(3), async {
            client.flush().await;
            client.shutdown().await;
        })
        .await;
        if delivered.is_err() {
            warn!("Timed out delivering queued PostHog events");
        }
    }

    Ok(())
}

async fn connect_bot(config: &Config) -> color_eyre::Result<(Bot, Me, Arc<str>, UploadLimits)> {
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
    Ok((bot, me, bot_name, upload_limits))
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

#[cfg(feature = "llm-captions")]
#[derive(Clone, Copy)]
struct LlmDeps<'a> {
    config: &'a Config,
    ffmpeg: &'a Ffmpeg,
    comments: &'a Arc<Comments>,
    files: &'a TelegramFiles,
    chat_messages: &'a ChatMessages,
    memory: &'a MemoryStore,
    pool: &'a SqlitePool,
    me: &'a Me,
    posthog: &'a Option<Arc<posthog::Client>>,
}

/// Attach LLM captions to `handlers`, build in-character replies and Wrapped
/// verdicts, and start the memory job when `OpenRouter` is configured.
#[cfg(feature = "llm-captions")]
fn enable_llm(
    handlers: MediaHandlers,
    deps: LlmDeps<'_>,
) -> color_eyre::Result<(MediaHandlers, Option<ReplyResponder>, Option<Verdicts>)> {
    let Some(openrouter) = &deps.config.openrouter else {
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
    let owner = deps.config.chat_id.map(ChatId).and_then(ChatId::as_user);
    let captioner = Captioner::new(
        openrouter,
        deps.ffmpeg.clone(),
        deps.comments.clone(),
        PromptStore::new(deps.pool.clone()),
        LearnedLines::new(deps.pool.clone()),
        deps.memory.clone(),
        owner,
    )?
    .with_posthog(deps.posthog.clone());
    MemoryJob::new(deps.memory.clone(), captioner.clone()).start();
    let threads = ReplyThreads::new(deps.pool.clone());
    let recent_chat = RecentChat::new(deps.chat_messages.clone(), threads.clone());
    let replies = ReplyResponder::new(
        captioner.clone(),
        deps.files.clone(),
        threads,
        PageFetcher::new()?,
        deps.me.id,
        deps.me.username().into(),
        openrouter.reply_cooldown,
    )
    .with_stickers(handlers.stickers().cloned())
    .with_recent_chat(recent_chat);
    let verdicts = Verdicts::new(deps.pool.clone(), captioner.clone());
    Ok((
        handlers.with_captioner(captioner, deps.files.clone()),
        Some(replies),
        Some(verdicts),
    ))
}
