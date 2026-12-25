mod cause;
pub mod posthog;

use std::{
    error::Error,
    fmt::{self, Display, Formatter},
    io::{self, IsTerminal},
};
use tracing_subscriber::{EnvFilter, layer::SubscriberExt, util::SubscriberInitExt};

/// Initialise tracing, printing to stdout and, once
/// [`posthog::logs::setup`] has run, exporting to `PostHog` Logs.
pub fn setup_logger() {
    let env_filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into());
    let formatter = tracing_subscriber::fmt::Layer::default().with_ansi(io::stdout().is_terminal());

    tracing_subscriber::registry()
        .with(env_filter)
        .with(formatter)
        .with(posthog::logs::ExportLayer::default())
        .init();
}

/// Starts the text-free form of an [`ErrorChain`], so the log exporter can
/// tell it from values that may hold error text
const CAUSE_MARKER: &str = "\u{0}cause:";

/// Displays an error followed by its `source()` chain, so log lines keep
/// causes such as `Connection refused` that reqwest and teloxide only expose
/// as sources.
///
/// Sources whose message the text so far already contains are skipped, since
/// `#[error("...: {0}")]` variants embed their source.
///
/// ```
/// # use guenther_core::telemetry::ErrorChain;
/// # let err = std::io::Error::other("boom");
/// tracing::warn!(error = %ErrorChain(&err), "Something failed");
/// ```
///
/// The alternate form, `{:#}`, is what `PostHog` Logs get: a marker and the
/// names of the errors, without their text.
pub struct ErrorChain<'a>(pub &'a (dyn Error + 'static));

impl Display for ErrorChain<'_> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        if f.alternate() {
            return write!(f, "{CAUSE_MARKER}{}", cause::describe(self.0));
        }
        let mut text = self.0.to_string();
        let mut source = self.0.source();
        while let Some(err) = source {
            let message = err.to_string();
            if !text.contains(&message) {
                text.push_str(": ");
                text.push_str(&message);
            }
            source = err.source();
        }
        f.write_str(&text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use thiserror::Error;

    #[derive(Debug, Error)]
    #[error("connection refused")]
    struct Refused;

    #[derive(Debug, Error)]
    #[error("error sending request")]
    struct Transport(#[source] Refused);

    #[derive(Debug, Error)]
    enum Outer {
        #[error("Cobalt request failed: {0}")]
        Embedded(#[source] Transport),
    }

    #[test]
    fn appends_causes_the_message_does_not_embed() {
        let err = Outer::Embedded(Transport(Refused));
        assert_eq!(
            ErrorChain(&err).to_string(),
            "Cobalt request failed: error sending request: connection refused"
        );
    }
}
