use guenther_core::utils::{normalize_emoji, one_line, truncate_with_ellipsis};

/// Standard reactions that bots may set and that suit Guenther; Telegram
/// rejects emoji outside its reaction list.
pub const REACTION_EMOJI: [&str; 20] = [
    "👍", "👎", "🔥", "🤬", "😡", "🤡", "💩", "🤣", "😭", "🤯", "🤔", "🤨", "🙈", "🗿", "👀", "🏆",
    "💯", "🥱", "🤮", "🫡",
];

/// Longest caption kept from the model, leaving room for appended post text.
const MAX_CAPTION_CHARS: usize = 300;

/// Quote pairs the model sometimes wraps its whole reply in.
const WRAPPING_QUOTES: [(char, char); 4] = [('"', '"'), ('“', '”'), ('«', '»'), ('`', '`')];

/// Guenther's answer to a chat member, without the tags the model may add.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplyAnswer {
    /// The answer line; `None` when the answer is a sticker alone.
    pub text: Option<String>,
    /// The emoji of the sticker to send, normalized with [`normalize_emoji`].
    pub sticker: Option<String>,
    /// The reaction to set on the message the answer replies to.
    pub reaction: Option<&'static str>,
}

/// Split model output into the answer line and its `[sticker: E]` and
/// `[react: E]` tags, or `None` when nothing usable is left.
///
/// Only the first valid tag of each kind counts. Stickers outside
/// `sticker_emoji` and reactions outside [`REACTION_EMOJI`] are dropped, and
/// their tags are removed. Other bracketed text stays in the line.
pub fn parse_reply(raw: &str, sticker_emoji: &[String]) -> Option<ReplyAnswer> {
    let mut line = String::new();
    let mut sticker = None;
    let mut reaction = None;
    let mut rest = raw;
    while let Some((before, after_open)) = rest.split_once('[') {
        line.push_str(before);
        let Some((tag, after)) = after_open
            .split_once(']')
            .and_then(|(inner, after)| Some((ReplyTag::parse(inner)?, after)))
        else {
            line.push('[');
            rest = after_open;
            continue;
        };
        line.push(' ');
        rest = after;
        match tag {
            ReplyTag::Sticker(emoji) if sticker_emoji.contains(&emoji) => {
                sticker.get_or_insert(emoji);
            }
            ReplyTag::Reaction(emoji) => {
                let known = REACTION_EMOJI
                    .into_iter()
                    .find(|&known| normalize_emoji(known) == emoji);
                reaction = reaction.or(known);
            }
            ReplyTag::Sticker(_) => {}
        }
    }
    line.push_str(rest);

    let text = if line.trim().is_empty() {
        None
    } else {
        Some(sanitize_caption(&line)?)
    };
    if text.is_none() && sticker.is_none() {
        return None;
    }
    Some(ReplyAnswer {
        text,
        sticker,
        reaction,
    })
}

/// A tag the model may add to a reply, with its normalized emoji.
enum ReplyTag {
    Sticker(String),
    Reaction(String),
}

impl ReplyTag {
    /// The tag written as `inner` between brackets, such as `sticker: 😡`.
    fn parse(inner: &str) -> Option<Self> {
        let (name, emoji) = inner.split_once(':')?;
        let emoji = normalize_emoji(emoji);
        if emoji.is_empty() {
            return None;
        }
        match name.trim().to_ascii_lowercase().as_str() {
            "sticker" => Some(Self::Sticker(emoji)),
            "react" | "reaction" => Some(Self::Reaction(emoji)),
            _ => None,
        }
    }
}

/// Normalize model output into a single caption line, or `None` when it is
/// empty or contains a link or mention.
pub fn sanitize_caption(raw: &str) -> Option<String> {
    let line = one_line(raw);
    let line = strip_wrapping_quotes(&line);
    if line.is_empty() || line.contains("://") || line.contains('@') {
        return None;
    }
    Some(truncate_with_ellipsis(line, MAX_CAPTION_CHARS))
}

/// Remove one pair of quotes around the whole text. Quotes that open or close
/// only part of it, as in `"Alrighty then"? That is all you got`, stay.
fn strip_wrapping_quotes(text: &str) -> &str {
    WRAPPING_QUOTES
        .iter()
        .find_map(|&(open, close)| {
            text.strip_prefix(open)?
                .strip_suffix(close)
                .filter(|inner| !inner.contains(open) && !inner.contains(close))
        })
        .map_or(text, str::trim)
}

#[cfg(test)]
mod tests {
    use super::*;
    use claims::{assert_none, assert_some_eq};
    use rstest::rstest;

    fn answer(
        text: Option<&str>,
        sticker: Option<&str>,
        reaction: Option<&'static str>,
    ) -> ReplyAnswer {
        ReplyAnswer {
            text: text.map(str::to_owned),
            sticker: sticker.map(str::to_owned),
            reaction,
        }
    }

    #[rstest]
    #[case::text_only("Box. Now.", &["😡", "❤"], answer(Some("Box. Now."), None, None))]
    #[case::both_tags(
        "Box. Now. [sticker: 😡] [react: 🤡]",
        &["😡", "❤"],
        answer(Some("Box. Now."), Some("😡"), Some("🤡"))
    )]
    #[case::sticker_alone("  [Sticker:😡\u{FE0F}]\n", &["😡", "❤"], answer(None, Some("😡"), None))]
    #[case::tag_mid_line("Fok [react: 👍] off.", &["😡", "❤"], answer(Some("Fok off."), None, Some("👍")))]
    #[case::first_tag_of_a_kind_counts(
        "Fine. [react: 👍] [react: 👎] [sticker: ❤️] [sticker: 😡]",
        &["😡", "❤"],
        answer(Some("Fine."), Some("❤"), Some("👍"))
    )]
    #[case::unknown_emoji_are_dropped(
        "Fok off. [sticker: 🍌] [react: 🍓]",
        &["😡", "❤"],
        answer(Some("Fok off."), None, None)
    )]
    #[case::no_sticker_set("Box. [sticker: 😡]", &[], answer(Some("Box."), None, None))]
    #[case::other_brackets_stay(
        "[radio] Box now [weather: rain]",
        &["😡", "❤"],
        answer(Some("[radio] Box now [weather: rain]"), None, None)
    )]
    #[case::unclosed_bracket("Box [now", &["😡", "❤"], answer(Some("Box [now"), None, None))]
    fn parse_reply_splits_off_tags(
        #[case] raw: &str,
        #[case] set: &[&str],
        #[case] expected: ReplyAnswer,
    ) {
        let sticker_emoji: Vec<String> = set.iter().map(|&emoji| emoji.to_owned()).collect();
        assert_some_eq!(parse_reply(raw, &sticker_emoji), expected);
    }

    #[rstest]
    #[case::empty("  ")]
    #[case::reaction_alone("[react: 👍]")]
    #[case::unknown_sticker_alone("[sticker: 🍌]")]
    #[case::link_with_sticker("Watch https://example.com [sticker: 😡]")]
    fn parse_reply_rejects_unusable_answers(#[case] raw: &str) {
        assert_none!(parse_reply(raw, &["😡".to_owned()]));
    }

    #[rstest]
    #[case::plain("Box. Now.", "Box. Now.")]
    #[case::quoted("  \"What a foking mess.\"\n", "What a foking mess.")]
    #[case::smart_quotes("“Fok off.”", "Fok off.")]
    #[case::multiline("First line.\n\nSecond   line.", "First line. Second line.")]
    #[case::leading_quoted_phrase(
        "\"Alrighty then\"? That is all you got.",
        "\"Alrighty then\"? That is all you got."
    )]
    fn sanitize_normalizes_caption(#[case] raw: &str, #[case] expected: &str) {
        assert_some_eq!(sanitize_caption(raw), expected);
    }

    #[rstest]
    #[case::empty("  \n ")]
    #[case::only_quotes("\"\"")]
    #[case::link("Watch https://example.com now")]
    #[case::mention("Ask @someone about it")]
    fn sanitize_rejects_unusable_output(#[case] raw: &str) {
        assert_none!(sanitize_caption(raw));
    }

    #[test]
    fn sanitize_truncates_long_output() {
        let caption = sanitize_caption(&"a".repeat(MAX_CAPTION_CHARS + 50));
        assert_some_eq!(
            caption.map(|caption| caption.chars().count()),
            MAX_CAPTION_CHARS
        );
    }
}
