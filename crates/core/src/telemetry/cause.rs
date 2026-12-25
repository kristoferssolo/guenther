use sqlx::Error as SqlxError;
use std::{error::Error, iter::successors};

/// Name what failed without quoting any error text.
///
/// Error text can hold chat text, shared links or the bot token, so only the
/// names in each error's `Debug` output are kept, such as
/// `Download.Http: Error.Request: ConnectionRefused`, with HTTP status codes
/// and the messages of database errors, which name tables but hold no values.
pub fn describe(err: &(dyn Error + 'static)) -> String {
    let mut causes: Vec<String> = Vec::new();
    for err in successors(Some(err), |&err| err.source()) {
        let names = variant_names(&format!("{err:?}"));
        // A `#[from]` variant already names the error it wraps
        if !names.is_empty() && !causes.last().is_some_and(|last| last.ends_with(&names)) {
            causes.push(names);
        }
        if let Some(SqlxError::Database(err)) = err.downcast_ref() {
            causes.push(err.message().to_owned());
        }
    }
    causes.join(": ")
}

/// The leading type and variant names of `Debug` output, joined by dots.
///
/// Strings are quoted there, so the walk stops before any of them. It enters
/// only the fields that say what kind of failure it was.
fn variant_names(debug: &str) -> String {
    let mut names = Vec::new();
    let mut rest = debug;
    loop {
        let end = rest
            .find(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '-')
            .unwrap_or(rest.len());
        let (name, after) = rest.split_at(end);
        if let Some(after) = after.strip_prefix("::") {
            rest = after;
            continue;
        }
        if name.is_empty() {
            break;
        }
        names.push(name);
        let Some(inner) = after.strip_prefix('(').or_else(|| kind_field(after)) else {
            break;
        };
        rest = inner;
    }
    names.join(".")
}

/// The value of a leading `kind` or `status` field. OS errors list their
/// `code` first.
fn kind_field(after_name: &str) -> Option<&str> {
    let mut fields = after_name.strip_prefix(" { ")?;
    if let Some((_, after_code)) = fields
        .strip_prefix("code: ")
        .and_then(|code| code.split_once(", "))
    {
        fields = after_code;
    }
    fields
        .strip_prefix("kind: ")
        .or_else(|| fields.strip_prefix("status: "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;
    use std::io;
    use thiserror::Error;

    #[derive(Debug, Error)]
    enum Failure {
        #[error("rejected: {0}")]
        Rejected(String),
        #[error("returned {status}: {message}")]
        Api { status: u16, message: String },
        #[error(transparent)]
        Nested(Box<Self>),
        #[error("I/O error: {0}")]
        Io(#[from] io::Error),
        #[error("database error: {0}")]
        Database(#[from] SqlxError),
    }

    fn chat_text() -> String {
        "chat text".to_owned()
    }

    #[rstest]
    #[case::text_is_dropped(Failure::Rejected(chat_text()), "Rejected")]
    #[case::status_is_kept(Failure::Api { status: 429, message: chat_text() }, "Api.429")]
    #[case::transparent(
        Failure::Nested(Box::new(Failure::Rejected(chat_text()))),
        "Nested.Rejected"
    )]
    #[case::os_error(Failure::Io(io::Error::from_raw_os_error(2)), "Io.Os.NotFound")]
    #[case::custom_io_error(
        Failure::Io(io::Error::new(io::ErrorKind::TimedOut, "chat text")),
        "Io.Custom.TimedOut"
    )]
    #[case::sqlx(Failure::Database(SqlxError::RowNotFound), "Database.RowNotFound")]
    fn names_the_failure_without_its_text(#[case] err: Failure, #[case] expected: &str) {
        assert_eq!(describe(&err), expected);
    }

    #[rstest]
    #[case::request(
        r#"reqwest::Error { kind: Request, url: "https://api.telegram.org/bot1:x" }"#,
        "Error.Request"
    )]
    #[case::status(
        r#"reqwest::Error { kind: Status(503, None), url: "https://a.b" }"#,
        "Error.Status.503"
    )]
    #[case::bare_text(r#""chat text""#, "")]
    fn reads_names_from_debug_output(#[case] debug: &str, #[case] expected: &str) {
        assert_eq!(variant_names(debug), expected);
    }
}
