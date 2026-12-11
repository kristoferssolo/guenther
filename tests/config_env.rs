use guenther::handler::UploadLimits;
use guenther_core::{
    config::{Config, Platform, StickerConfig},
    db::DEFAULT_DATABASE_URL,
};
use rstest::rstest;
use std::path::Path;
use strum::VariantArray;
use temp_env::with_vars;
use url::Url;

const DEFAULT_COBALT_API_URL: &str = "http://127.0.0.1:9000/";

fn with_clean_config_env<T>(f: impl FnOnce() -> T) -> T {
    with_vars(
        [
            ("CHAT_ID", None::<&str>),
            ("COBALT_API_URL", None),
            ("COBALT_API_KEY", None),
            ("ENABLED_PLATFORMS", None),
            ("F1_UTC_OFFSET", None),
            ("TIME_ZONE", None),
            ("HTTP_ADDR", None),
            ("MINI_APP_SHORT_NAME", None),
            ("DATABASE_URL", None),
            ("OPENROUTER_API_KEY", None),
            ("OPENROUTER_MODEL", None),
            ("OPENROUTER_VIDEO_INPUT", None),
            ("OPENROUTER_CAPTION_WAIT_SECS", None),
            ("FFMPEG_BIN", None),
            ("FFPROBE_BIN", None),
            ("TELEGRAM_API_URL", None),
            ("TELEGRAM_API_LOCAL", None),
            ("TELEGRAM_API_DIR", None),
            ("STICKER_SET", None),
            ("STICKER_CHANCE", None),
        ],
        f,
    )
}

fn config_with(vars: &[(&str, Option<&str>)]) -> Config {
    with_clean_config_env(|| with_vars(vars, Config::from_env))
}

#[rstest]
#[case::padded(Some(" 123 "), Some(123))]
#[case::invalid(Some("invalid"), None)]
#[case::empty(Some(""), None)]
#[case::missing(None, None)]
fn chat_id(#[case] raw: Option<&str>, #[case] expected: Option<i64>) {
    assert_eq!(config_with(&[("CHAT_ID", raw)]).chat_id, expected);
}

#[rstest]
#[case::set(
    Some("https://cobalt.example/"),
    Some("secret-key"),
    "https://cobalt.example/",
    Some("secret-key")
)]
#[case::defaults(None, None, DEFAULT_COBALT_API_URL, None)]
#[case::whitespace_key(None, Some("  "), DEFAULT_COBALT_API_URL, None)]
fn cobalt(
    #[case] url: Option<&str>,
    #[case] key: Option<&str>,
    #[case] expected_url: &str,
    #[case] expected_key: Option<&str>,
) {
    let cobalt = config_with(&[("COBALT_API_URL", url), ("COBALT_API_KEY", key)]).cobalt;
    assert_eq!(cobalt.api_url, expected_url);
    assert_eq!(cobalt.api_key.as_deref(), expected_key);
}

#[rstest]
#[case::set(Some("sqlite://custom.sqlite3"), "sqlite://custom.sqlite3")]
#[case::default(None, DEFAULT_DATABASE_URL)]
fn database_url(#[case] raw: Option<&str>, #[case] expected: &str) {
    assert_eq!(config_with(&[("DATABASE_URL", raw)]).database_url, expected);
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
    let time_zone = config_with(&[("TIME_ZONE", raw)]).time_zone;
    assert_eq!(time_zone.iana_name(), Some(expected));
}

#[rstest]
#[case::set(Some(" 127.0.0.1:3000 "), "127.0.0.1:3000")]
#[case::invalid(Some("localhost"), "0.0.0.0:8080")]
#[case::missing(None, "0.0.0.0:8080")]
fn http_addr(#[case] raw: Option<&str>, #[case] expected: &str) {
    let http_addr = config_with(&[("HTTP_ADDR", raw)]).http_addr;
    assert_eq!(http_addr.to_string(), expected);
}

#[rstest]
#[case::set(Some(" season_wrapped "), "season_wrapped")]
#[case::blank(Some(" "), "wrapped")]
#[case::missing(None, "wrapped")]
fn mini_app_short_name(#[case] raw: Option<&str>, #[case] expected: &str) {
    let config = config_with(&[("MINI_APP_SHORT_NAME", raw)]);
    assert_eq!(config.mini_app_short_name, expected);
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
#[case::defaults(None, None, "ffmpeg", "ffprobe")]
#[case::set(
    Some("/opt/ffmpeg"),
    Some(" /opt/ffprobe "),
    "/opt/ffmpeg",
    "/opt/ffprobe"
)]
#[case::blank(Some(""), Some("  "), "ffmpeg", "ffprobe")]
fn ffmpeg_binaries(
    #[case] ffmpeg: Option<&str>,
    #[case] ffprobe: Option<&str>,
    #[case] expected_ffmpeg: &str,
    #[case] expected_ffprobe: &str,
) {
    let config = config_with(&[("FFMPEG_BIN", ffmpeg), ("FFPROBE_BIN", ffprobe)]).ffmpeg;
    assert_eq!(config.ffmpeg, Path::new(expected_ffmpeg));
    assert_eq!(config.ffprobe, Path::new(expected_ffprobe));
}

#[rstest]
#[case::unset(None, None)]
#[case::local_server(
    Some("http://telegram-bot-api:8081/"),
    Some("http://telegram-bot-api:8081/")
)]
#[case::invalid(Some("not a url"), None)]
#[case::empty(Some(" "), None)]
fn telegram_api_url(#[case] raw: Option<&str>, #[case] expected: Option<&str>) {
    let api_url = config_with(&[("TELEGRAM_API_URL", raw)]).telegram.api_url;
    assert_eq!(api_url.as_ref().map(Url::as_str), expected);
}

#[rstest]
#[case::cloud(None, None, UploadLimits::CLOUD)]
#[case::proxy_or_cloud_mode_server(Some("http://telegram-bot-api:8081"), None, UploadLimits::CLOUD)]
#[case::local_server(
    Some("http://telegram-bot-api:8081"),
    Some("true"),
    UploadLimits::LOCAL
)]
#[case::local_flag_off(
    Some("http://telegram-bot-api:8081"),
    Some("false"),
    UploadLimits::CLOUD
)]
#[case::local_flag_without_url(None, Some("true"), UploadLimits::CLOUD)]
fn upload_limits_need_an_explicit_local_server(
    #[case] api_url: Option<&str>,
    #[case] local: Option<&str>,
    #[case] expected: UploadLimits,
) {
    let telegram =
        config_with(&[("TELEGRAM_API_URL", api_url), ("TELEGRAM_API_LOCAL", local)]).telegram;
    assert_eq!(telegram.is_local(), expected == UploadLimits::LOCAL);
    assert_eq!(UploadLimits::for_telegram(&telegram), expected);
}

#[rstest]
#[case::default(Some("true"), None, Some("/var/lib/telegram-bot-api"))]
#[case::custom(Some("true"), Some("/srv/bot-api"), Some("/srv/bot-api"))]
#[case::blank(Some("true"), Some(" "), Some("/var/lib/telegram-bot-api"))]
#[case::cloud_mode_server(Some("false"), Some("/srv/bot-api"), None)]
fn local_dir_is_set_only_in_local_mode(
    #[case] local: Option<&str>,
    #[case] dir: Option<&str>,
    #[case] expected: Option<&str>,
) {
    let telegram = config_with(&[
        ("TELEGRAM_API_URL", Some("http://telegram-bot-api:8081")),
        ("TELEGRAM_API_LOCAL", local),
        ("TELEGRAM_API_DIR", dir),
    ])
    .telegram;
    assert_eq!(telegram.local_dir.as_deref(), expected.map(Path::new));
}

#[test]
fn local_dir_needs_an_api_url() {
    let telegram = config_with(&[
        ("TELEGRAM_API_LOCAL", Some("true")),
        ("TELEGRAM_API_DIR", Some("/srv/bot-api")),
    ])
    .telegram;
    assert_eq!(telegram.local_dir, None);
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
    let openrouter = config_with(&[
        ("OPENROUTER_API_KEY", Some("sk-or-key")),
        ("OPENROUTER_MODEL", Some("z-ai/glm-5.3-flash")),
        ("OPENROUTER_VIDEO_INPUT", raw),
    ])
    .openrouter;
    assert_eq!(openrouter.map(|config| config.video_input), Some(expected));
}

#[cfg(feature = "llm-captions")]
#[test]
fn openrouter_debug_redacts_api_key() {
    let openrouter = config_with(&[
        ("OPENROUTER_API_KEY", Some("sk-or-secret")),
        ("OPENROUTER_MODEL", Some("z-ai/glm-5.3-flash")),
    ])
    .openrouter;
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
    let openrouter = config_with(&[
        ("OPENROUTER_API_KEY", Some("sk-or-key")),
        ("OPENROUTER_MODEL", Some("z-ai/glm-5.3-flash")),
        ("OPENROUTER_CAPTION_WAIT_SECS", raw),
    ])
    .openrouter;
    assert_eq!(
        openrouter.map(|config| config.caption_wait),
        Some(std::time::Duration::from_secs(expected_secs))
    );
}
