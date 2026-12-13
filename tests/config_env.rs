use guenther::handler::UploadLimits;
use guenther_core::{
    config::{Config, DEFAULT_STORED_MEDIA_DIR, Platform, StickerConfig},
    db::DEFAULT_DATABASE_URL,
};
use rstest::rstest;
use std::path::Path;
use strum::VariantArray;
use temp_env::with_vars;
use url::Url;

const DEFAULT_COBALT_API_URL: &str = "http://127.0.0.1:9000/";

const CONFIG_ENV_KEYS: &[&str] = &[
    "CHAT_ID",
    "COBALT_API_URL",
    "COBALT_API_KEY",
    "ENABLED_PLATFORMS",
    "F1_UTC_OFFSET",
    "TIME_ZONE",
    "HTTP_ADDR",
    "MINI_APP_SHORT_NAME",
    "WRAPPED_MEDIA_DIR",
    "DATABASE_URL",
    "OPENROUTER_API_KEY",
    "OPENROUTER_MODEL",
    "OPENROUTER_VIDEO_INPUT",
    "OPENROUTER_CAPTION_WAIT_SECS",
    "OPENROUTER_REPLY_COOLDOWN_SECS",
    "FFMPEG_BIN",
    "FFPROBE_BIN",
    "TELEGRAM_API_URL",
    "TELEGRAM_API_LOCAL",
    "TELEGRAM_API_DIR",
    "STICKER_SET",
    "STICKER_CHANCE",
];

fn config_with(vars: &[(&str, Option<&str>)]) -> Config {
    let cleared: Vec<_> = CONFIG_ENV_KEYS
        .iter()
        .map(|&key| (key, None::<&str>))
        .collect();
    with_vars(&cleared, || with_vars(vars, Config::from_env))
}

#[rstest]
#[case::padded(Some(" 123 "), Some(123))]
#[case::invalid(Some("invalid"), None)]
#[case::empty(Some(""), None)]
#[case::missing(None, None)]
fn chat_id(#[case] raw: Option<&str>, #[case] expected: Option<i64>) {
    assert_eq!(config_with(&[("CHAT_ID", raw)]).chat_id, expected);
}

#[test]
fn string_and_path_env_defaults_and_overrides() {
    let defaults = config_with(&[]);
    assert_eq!(defaults.cobalt.api_url, DEFAULT_COBALT_API_URL);
    assert_eq!(defaults.cobalt.api_key, None);
    assert_eq!(defaults.database_url, DEFAULT_DATABASE_URL);
    assert_eq!(defaults.mini_app_short_name, "wrapped");
    assert_eq!(
        defaults.wrapped_media_dir,
        Path::new(DEFAULT_STORED_MEDIA_DIR)
    );
    assert_eq!(defaults.ffmpeg.ffmpeg, Path::new("ffmpeg"));
    assert_eq!(defaults.ffmpeg.ffprobe, Path::new("ffprobe"));

    let blank = config_with(&[
        ("COBALT_API_KEY", Some("  ")),
        ("MINI_APP_SHORT_NAME", Some(" ")),
        ("FFMPEG_BIN", Some("")),
        ("FFPROBE_BIN", Some("  ")),
    ]);
    assert_eq!(blank.cobalt.api_url, DEFAULT_COBALT_API_URL);
    assert_eq!(blank.cobalt.api_key, None);
    assert_eq!(blank.mini_app_short_name, "wrapped");
    assert_eq!(blank.ffmpeg.ffmpeg, Path::new("ffmpeg"));
    assert_eq!(blank.ffmpeg.ffprobe, Path::new("ffprobe"));

    let custom = config_with(&[
        ("COBALT_API_URL", Some("https://cobalt.example/")),
        ("COBALT_API_KEY", Some("secret-key")),
        ("DATABASE_URL", Some("sqlite://custom.sqlite3")),
        ("MINI_APP_SHORT_NAME", Some(" season_wrapped ")),
        ("WRAPPED_MEDIA_DIR", Some(" /srv/wrapped ")),
        ("FFMPEG_BIN", Some("/opt/ffmpeg")),
        ("FFPROBE_BIN", Some(" /opt/ffprobe ")),
    ]);
    assert_eq!(custom.cobalt.api_url, "https://cobalt.example/");
    assert_eq!(custom.cobalt.api_key.as_deref(), Some("secret-key"));
    assert_eq!(custom.database_url, "sqlite://custom.sqlite3");
    assert_eq!(custom.mini_app_short_name, "season_wrapped");
    assert_eq!(custom.wrapped_media_dir, Path::new("/srv/wrapped"));
    assert_eq!(custom.ffmpeg.ffmpeg, Path::new("/opt/ffmpeg"));
    assert_eq!(custom.ffmpeg.ffprobe, Path::new("/opt/ffprobe"));
}

#[rstest]
#[case::unset_enables_all(None, Platform::VARIANTS)]
#[case::empty_disables_all(Some(""), &[])]
#[case::selection(Some(" Instagram, X "), &[Platform::Instagram, Platform::Twitter])]
#[case::all(Some("all"), Platform::VARIANTS)]
#[case::unknown_skipped(Some("mastodon, tiktok"), &[Platform::Tiktok])]
fn enabled_platforms(#[case] raw: Option<&str>, #[case] expected: &[Platform]) {
    let platforms = config_with(&[("ENABLED_PLATFORMS", raw)]).platforms;
    let enabled = Platform::VARIANTS
        .iter()
        .copied()
        .filter(|&platform| platforms.is_enabled(platform))
        .collect::<Vec<_>>();
    assert_eq!(enabled, expected);
}

#[rstest]
#[case::padded_hours(Some("+03"), 10_800)]
#[case::hours_minutes(Some("+03:00"), 10_800)]
#[case::negative_minutes(Some("-5:30"), -19_800)]
#[case::invalid(Some("wat"), 0)]
#[case::empty(Some(""), 0)]
#[case::missing(None, 0)]
fn f1_utc_offset(#[case] raw: Option<&str>, #[case] expected_seconds: i32) {
    let offset = config_with(&[("F1_UTC_OFFSET", raw)]).f1.utc_offset;
    assert_eq!(offset.local_minus_utc(), expected_seconds);
}

#[rstest]
#[case::padded(Some(" America/New_York "), "America/New_York")]
#[case::invalid(Some("Mars/Olympus"), "UTC")]
#[case::missing(None, "UTC")]
fn time_zone(#[case] raw: Option<&str>, #[case] expected: &str) {
    assert_eq!(
        config_with(&[("TIME_ZONE", raw)]).time_zone.iana_name(),
        Some(expected)
    );
}

#[rstest]
#[case::set(Some(" 127.0.0.1:3000 "), "127.0.0.1:3000")]
#[case::invalid(Some("localhost"), "0.0.0.0:8080")]
#[case::missing(None, "0.0.0.0:8080")]
fn http_addr(#[case] raw: Option<&str>, #[case] expected: &str) {
    assert_eq!(
        config_with(&[("HTTP_ADDR", raw)]).http_addr.to_string(),
        expected
    );
}

#[rstest]
#[case::unset(None, Some("0.5"), None)]
#[case::blank(Some(" "), None, None)]
#[case::default_chance(Some(" Guenther_Steiner "), None, Some(("Guenther_Steiner", 0.1)))]
#[case::chance(Some("Guenther_Steiner"), Some("0.25"), Some(("Guenther_Steiner", 0.25)))]
#[case::never(Some("Guenther_Steiner"), Some("0"), Some(("Guenther_Steiner", 0.0)))]
#[case::out_of_range(Some("Guenther_Steiner"), Some("1.5"), Some(("Guenther_Steiner", 0.1)))]
#[case::invalid(Some("Guenther_Steiner"), Some("often"), Some(("Guenther_Steiner", 0.1)))]
fn stickers(
    #[case] set: Option<&str>,
    #[case] chance: Option<&str>,
    #[case] expected: Option<(&str, f64)>,
) {
    let stickers = config_with(&[("STICKER_SET", set), ("STICKER_CHANCE", chance)]).stickers;
    let expected = expected.map(|(set_name, media_chance)| StickerConfig {
        set_name: set_name.to_owned(),
        media_chance,
    });
    assert_eq!(stickers, expected);
}

#[rstest]
#[case::cloud(None, None, None, None, None, UploadLimits::CLOUD)]
#[case::invalid_url(Some("not a url"), None, None, None, None, UploadLimits::CLOUD)]
#[case::empty_url(Some(" "), None, None, None, None, UploadLimits::CLOUD)]
#[case::proxy(
    Some("http://telegram-bot-api:8081/"),
    None,
    None,
    Some("http://telegram-bot-api:8081/"),
    None,
    UploadLimits::CLOUD
)]
#[case::local_default_dir(
    Some("http://telegram-bot-api:8081"),
    Some("true"),
    None,
    Some("http://telegram-bot-api:8081/"),
    Some("/var/lib/telegram-bot-api"),
    UploadLimits::LOCAL
)]
#[case::local_custom_dir(
    Some("http://telegram-bot-api:8081"),
    Some("true"),
    Some("/srv/bot-api"),
    Some("http://telegram-bot-api:8081/"),
    Some("/srv/bot-api"),
    UploadLimits::LOCAL
)]
#[case::local_blank_dir(
    Some("http://telegram-bot-api:8081"),
    Some("true"),
    Some(" "),
    Some("http://telegram-bot-api:8081/"),
    Some("/var/lib/telegram-bot-api"),
    UploadLimits::LOCAL
)]
#[case::local_off(
    Some("http://telegram-bot-api:8081"),
    Some("false"),
    Some("/srv/bot-api"),
    Some("http://telegram-bot-api:8081/"),
    None,
    UploadLimits::CLOUD
)]
#[case::local_without_url(
    None,
    Some("true"),
    Some("/srv/bot-api"),
    None,
    None,
    UploadLimits::CLOUD
)]
fn telegram_config(
    #[case] api_url: Option<&str>,
    #[case] local: Option<&str>,
    #[case] dir: Option<&str>,
    #[case] expected_url: Option<&str>,
    #[case] expected_dir: Option<&str>,
    #[case] expected_limits: UploadLimits,
) {
    let telegram = config_with(&[
        ("TELEGRAM_API_URL", api_url),
        ("TELEGRAM_API_LOCAL", local),
        ("TELEGRAM_API_DIR", dir),
    ])
    .telegram;
    assert_eq!(telegram.api_url.as_ref().map(Url::as_str), expected_url);
    assert_eq!(telegram.local_dir.as_deref(), expected_dir.map(Path::new));
    assert_eq!(telegram.is_local(), expected_limits == UploadLimits::LOCAL);
    assert_eq!(UploadLimits::for_telegram(&telegram), expected_limits);
}

#[cfg(feature = "llm-captions")]
fn openrouter_with(
    extra: &[(&str, Option<&str>)],
) -> Option<guenther_core::config::OpenRouterConfig> {
    let mut vars = vec![
        ("OPENROUTER_API_KEY", Some("sk-or-key")),
        ("OPENROUTER_MODEL", Some("z-ai/glm-5.3-flash")),
    ];
    vars.extend_from_slice(extra);
    config_with(&vars).openrouter
}

#[cfg(feature = "llm-captions")]
#[rstest]
#[case::both_set(Some("sk-or-key"), Some(" z-ai/glm-5.3-flash "), true)]
#[case::missing_model(Some("sk-or-key"), None, false)]
#[case::missing_key(None, Some("z-ai/glm-5.3-flash"), false)]
#[case::blank_key(Some("  "), Some("z-ai/glm-5.3-flash"), false)]
#[case::unset(None, None, false)]
fn openrouter_needs_key_and_model(
    #[case] key: Option<&str>,
    #[case] model: Option<&str>,
    #[case] enabled: bool,
) {
    let openrouter =
        config_with(&[("OPENROUTER_API_KEY", key), ("OPENROUTER_MODEL", model)]).openrouter;
    assert_eq!(openrouter.is_some(), enabled);
    if let Some(openrouter) = openrouter {
        assert_eq!(openrouter.api_key, "sk-or-key");
        assert_eq!(openrouter.model, "z-ai/glm-5.3-flash");
        assert!(!openrouter.video_input);
    }
}

#[cfg(feature = "llm-captions")]
#[rstest]
#[case::true_word(Some("true"), true)]
#[case::one(Some("1"), true)]
#[case::upper_on(Some("ON"), true)]
#[case::false_word(Some("false"), false)]
#[case::garbage(Some("maybe"), false)]
#[case::unset(None, false)]
fn openrouter_video_input_flag(#[case] raw: Option<&str>, #[case] expected: bool) {
    let openrouter = openrouter_with(&[("OPENROUTER_VIDEO_INPUT", raw)]);
    assert_eq!(openrouter.map(|config| config.video_input), Some(expected));
}

#[cfg(feature = "llm-captions")]
#[test]
fn openrouter_debug_redacts_api_key() {
    let openrouter = openrouter_with(&[("OPENROUTER_API_KEY", Some("sk-or-secret"))]);
    let debug = format!("{openrouter:?}");
    assert!(!debug.contains("sk-or-secret"));
    assert!(debug.contains("z-ai/glm-5.3-flash"));
}

#[cfg(feature = "llm-captions")]
#[rstest]
#[case::unset(None, 8)]
#[case::padded(Some(" 10 "), 10)]
#[case::zero_sends_immediately(Some("0"), 0)]
#[case::not_a_number(Some("soon"), 8)]
fn openrouter_caption_wait(#[case] raw: Option<&str>, #[case] expected_secs: u64) {
    let openrouter = openrouter_with(&[("OPENROUTER_CAPTION_WAIT_SECS", raw)]);
    assert_eq!(
        openrouter.map(|config| config.caption_wait),
        Some(std::time::Duration::from_secs(expected_secs))
    );
}
