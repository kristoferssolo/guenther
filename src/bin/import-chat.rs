use color_eyre::eyre::{Result, bail, eyre};
use dotenvy::dotenv;
use guenther::{
    chat_messages::{ChatMessages, StoredMedia, import_chat_export_file},
    config::DEFAULT_STORED_MEDIA_DIR,
    db,
    telemetry::setup_logger,
};
use std::{env, ffi::OsString, path::PathBuf};

const USAGE: &str = "Usage: import-chat [--bot-user-id <id>]... <path-to-result.json>";

#[tokio::main]
async fn main() -> Result<()> {
    dotenv().ok();
    color_eyre::install()?;
    setup_logger();

    let Some(args) = parse_args(env::args_os().skip(1))? else {
        println!("{USAGE}");
        println!(
            "  --bot-user-id <id>  Mark this sender's messages as sent by a bot, also in \
             earlier imports; repeatable"
        );
        return Ok(());
    };

    let database_url =
        env_value("DATABASE_URL").unwrap_or_else(|| db::DEFAULT_DATABASE_URL.to_owned());
    let media_dir =
        env_value("WRAPPED_MEDIA_DIR").unwrap_or_else(|| DEFAULT_STORED_MEDIA_DIR.to_owned());

    let pool = db::connect(&database_url).await?;
    let store = ChatMessages::new(pool);
    let media = StoredMedia::new(media_dir);
    let summary = import_chat_export_file(&store, &args.path, &media, &args.bot_user_ids).await?;
    println!("{summary}");
    Ok(())
}

/// The trimmed value of `key`, or `None` when it is unset or empty
fn env_value(key: &str) -> Option<String> {
    env::var(key)
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

#[derive(Debug, PartialEq, Eq)]
struct Args {
    path: PathBuf,
    bot_user_ids: Vec<i64>,
}

/// The arguments, or `None` for `--help`.
fn parse_args(mut args: impl Iterator<Item = OsString>) -> Result<Option<Args>> {
    let mut path = None;
    let mut bot_user_ids = Vec::new();
    while let Some(arg) = args.next() {
        if arg == "-h" || arg == "--help" {
            return Ok(None);
        }
        if arg == "--bot-user-id" {
            let value = args
                .next()
                .ok_or_else(|| eyre!("--bot-user-id needs a user id. {USAGE}"))?;
            bot_user_ids.push(parse_user_id(&value)?);
            continue;
        }
        if path.replace(PathBuf::from(arg)).is_some() {
            bail!("Expected a single export file path. {USAGE}");
        }
    }
    let Some(path) = path else {
        bail!("Missing export file path. {USAGE}");
    };
    Ok(Some(Args { path, bot_user_ids }))
}

fn parse_user_id(value: &OsString) -> Result<i64> {
    value
        .to_str()
        .and_then(|value| value.parse::<i64>().ok())
        .filter(|id| *id > 0)
        .ok_or_else(|| eyre!("Invalid bot user id `{}`. {USAGE}", value.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use claims::{assert_ok, assert_some};

    fn parse(args: &[&str]) -> Result<Option<Args>> {
        parse_args(args.iter().map(OsString::from))
    }

    #[test]
    fn parses_repeated_bot_user_ids_around_the_path() {
        let args = assert_some!(assert_ok!(parse(&[
            "--bot-user-id",
            "8665335800",
            "result.json",
            "--bot-user-id",
            "8139966274",
        ])));
        assert_eq!(
            args,
            Args {
                path: PathBuf::from("result.json"),
                bot_user_ids: vec![8_665_335_800, 8_139_966_274],
            }
        );
    }

    #[test]
    fn rejects_bad_arguments() {
        for args in [
            &[][..],
            &["a.json", "b.json"],
            &["a.json", "--bot-user-id"],
            &["a.json", "--bot-user-id", "guenther"],
            &["a.json", "--bot-user-id", "0"],
        ] {
            assert!(parse(args).is_err(), "{args:?}");
        }
    }
}
