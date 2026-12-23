use regex::Regex;
use std::sync::LazyLock;

/// Matches the "that's not X, that's Y" contrast cliché (and variants such as
/// "it's not X, it's Y" or "this isn't X, it's Y") so past answers that used
/// it are not fed back as style examples
static CONTRAST_CLICHE: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)\b(?:that|it|this)",
        r"(?:['’]s\s+(?:(?:still|also|just|even)\s+)*(?:not|no)\b",
        r"|\s+(?:is\s+(?:(?:still|also|just|even)\s+)*(?:not|no)|isn['’]t|ain['’]t)\b)",
        r"[^,:;.?!\n—–]+?",
        r"(?:[,:;—–]|\.\s+|\s+-\s+)\s*",
        r"(?:but\s+)?(?P<second>(?:that|it|this))(?:['’]s|\s+is)\s+",
        r"(?:(?P<neg>(?:(?:still|also|just|even)\s+)*(?:not|no)\b)|\S)",
    ))
    .ok()
});

/// Whether `text` uses the "that's not X, that's Y" contrast formula
pub fn uses_contrast_cliche(text: &str) -> bool {
    let Some(regex) = CONTRAST_CLICHE.as_ref() else {
        return false;
    };
    let mut offset = 0;
    while let Some(caps) = regex.captures_at(text, offset) {
        if caps.name("neg").is_none() {
            return true;
        }
        let Some(next) = caps.name("second").map(|matched| matched.start()) else {
            return false;
        };
        offset = next;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contrast_cliche_matches_variants_without_flagging_plain_negations() {
        for cliche in [
            "That's not cooking, that's a pit stop gone foking wrong.",
            "That's not cooking, but that's a pit stop gone foking wrong.",
            "That's not a meal. That's a cry for help.",
            "That's not cooking - that's a crime.",
            "That's not cooking: it's a foking hazard.",
            "It's not smoke, it's 'unscheduled pyrotechnics'.",
            "This is not a qualifying lap, this is a foking parade lap.",
            "This isn’t racing — it’s a parade.",
            "That is no upgrade; it is a downgrade.",
            "It's not raining. It's not smoke, it's steam.",
            "It's not raining. It's still not smoke, it's steam.",
        ] {
            assert!(uses_contrast_cliche(cliche), "expected match for: {cliche}");
        }
        for plain in [
            "The brakes failed. FOKING BRAKES. That is not a small problem.",
            "This is not a foking kindergarten.",
            "We are not here to be last. But today, we are.",
            "It's not fast, and the driver is asleep.",
            "It's not raining. It's not windy either.",
            "It's not raining. It's still not windy.",
            "It's not raining. It's also still not windy.",
            "It's not fast. It's no Ferrari either.",
            "It's not even funny, he just crashed. That's Haas for you.",
            "Box. Now.",
        ] {
            assert!(
                !uses_contrast_cliche(plain),
                "unexpected match for: {plain}"
            );
        }
    }
}
