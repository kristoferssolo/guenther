use color_eyre::eyre::{Result, bail};
use dotenvy::dotenv;
use guenther::{
    chat_messages::{ChatMessages, import_chat_export_file},
    db,
    telemetry::setup_logger,
};
use std::{env, ffi::OsString, path::PathBuf};

#[tokio::main]
async fn main() -> Result<()> {
    dotenv().ok();
    color_eyre::install()?;
    setup_logger();

    let Some(path) = parse_args(env::args_os().skip(1))? else {
        println!("Usage: import-chat <path-to-result.json>");
        return Ok(());
    };

    let database_url = env::var("DATABASE_URL")
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| db::DEFAULT_DATABASE_URL.to_owned());

    let pool = db::connect(&database_url).await?;
    let store = ChatMessages::new(pool);
    let summary = import_chat_export_file(&store, &path).await?;
    println!("{summary}");
    Ok(())
}

fn parse_args(mut args: impl Iterator<Item = OsString>) -> Result<Option<PathBuf>> {
    let Some(first) = args.next() else {
        bail!("Missing export file path. Usage: import-chat <path-to-result.json>");
    };
    if first == "-h" || first == "--help" {
        return Ok(None);
    }
    if args.next().is_some() {
        bail!("Expected a single export file path. Usage: import-chat <path-to-result.json>");
    }
    Ok(Some(PathBuf::from(first)))
}
