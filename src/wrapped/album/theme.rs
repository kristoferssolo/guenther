//! Slide colours: the F1 carbon ground and each person's team livery.

use crate::wrapped::report::Livery;

pub type Color = [u8; 4];

pub const CARBON: Color = rgb(0x15, 0x15, 0x1e);
/// The colour of anyone without a livery
pub const NO_TEAM: Color = rgb(0x6e, 0x6e, 0x80);
const WHITE: Color = rgb(0xff, 0xff, 0xff);
const BLACK: Color = rgb(0x00, 0x00, 0x00);

/// Team id from the report to its broadcast hue. Keep in sync with
/// `LIVERIES` in `src/mini_app/app/wrapped.js`.
const LIVERIES: &[(&str, Color)] = &[
    ("mclaren", rgb(0xff, 0x80, 0x00)),
    ("ferrari", rgb(0xe8, 0x00, 0x2d)),
    ("red_bull", rgb(0x36, 0x71, 0xc6)),
    ("mercedes", rgb(0x27, 0xf4, 0xd2)),
    ("aston_martin", rgb(0x22, 0x99, 0x71)),
    ("alpine", rgb(0x00, 0x93, 0xcc)),
    ("williams", rgb(0x64, 0xc4, 0xff)),
    ("racing_bulls", rgb(0x66, 0x92, 0xff)),
    ("audi", rgb(0xf5, 0x05, 0x37)),
    ("haas", rgb(0xb6, 0xba, 0xbd)),
    ("cadillac", rgb(0xc6, 0xa6, 0x64)),
];

const fn rgb(red: u8, green: u8, blue: u8) -> Color {
    [red, green, blue, 255]
}

/// The colour of `livery`
pub fn livery(livery: Option<&Livery>) -> Color {
    livery
        .and_then(|livery| {
            LIVERIES
                .iter()
                .find(|(id, _)| *id == livery.id)
                .map(|&(_, color)| color)
        })
        .unwrap_or(NO_TEAM)
}

/// Solid black or white, whichever contrasts more with `background` by WCAG
/// relative luminance.
pub fn ink_on(background: Color) -> Color {
    let luminance = luminance(background);
    if (luminance + 0.05) / 0.05 > 1.05 / (luminance + 0.05) {
        BLACK
    } else {
        WHITE
    }
}

fn luminance([red, green, blue, _]: Color) -> f64 {
    let linear = |channel: u8| {
        let value = f64::from(channel) / 255.0;
        if value <= 0.039_28 {
            value / 12.92
        } else {
            ((value + 0.055) / 1.055).powf(2.4)
        }
    };
    0.0722_f64.mul_add(
        linear(blue),
        0.2126_f64.mul_add(linear(red), 0.7152 * linear(green)),
    )
}

/// `foreground` laid over `background` at `alpha` out of 255, as an opaque
/// colour.
pub fn mix(background: Color, foreground: Color, alpha: u8) -> Color {
    let alpha = u16::from(alpha);
    let inverse = 255_u16.saturating_sub(alpha);
    let channel = |index: usize| {
        let back = u16::from(background.get(index).copied().unwrap_or_default());
        let fore = u16::from(foreground.get(index).copied().unwrap_or_default());
        let blended = back
            .saturating_mul(inverse)
            .saturating_add(fore.saturating_mul(alpha))
            / 255;
        u8::try_from(blended).unwrap_or(u8::MAX)
    };
    rgb(channel(0), channel(1), channel(2))
}

/// The colours of one slide. Text is always solid: `dim` is a grey on carbon
/// and the ink itself on a livery.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Theme {
    pub background: Color,
    pub ink: Color,
    pub dim: Color,
    pub rule: Color,
    /// Timing purple: the best of something.
    pub accent: Color,
    /// The reader's own row or name.
    pub you: Color,
    /// Did not start: a round without messages.
    pub dns: Color,
    /// The rule under the masthead.
    pub mast: Color,
}

impl Theme {
    /// The carbon ground, with `livery` for the masthead and the reader.
    pub const fn carbon(livery: Color) -> Self {
        Self {
            background: CARBON,
            ink: WHITE,
            dim: rgb(0x9b, 0x9b, 0xab),
            rule: rgb(0x2d, 0x2d, 0x3b),
            accent: rgb(0xb6, 0x5c, 0xff),
            you: livery,
            dns: NO_TEAM,
            mast: livery,
        }
    }

    /// A full-bleed `livery` with solid black or white ink.
    pub fn livery(livery: Color) -> Self {
        let ink = ink_on(livery);
        Self {
            background: livery,
            ink,
            dim: ink,
            rule: mix(livery, ink, 64),
            accent: ink,
            you: ink,
            dns: mix(livery, ink, 120),
            mast: ink,
        }
    }

    /// The `index`th shade for parts of a whole, from the ink towards the
    /// background.
    pub fn shade(self, index: usize) -> Color {
        const ALPHAS: [u8; 5] = [255, 200, 145, 95, 55];
        mix(
            self.background,
            self.ink,
            ALPHAS.get(index).copied().unwrap_or(55),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wrapped::aliases::Aliases;
    use claims::assert_ok;
    use rstest::rstest;

    #[rstest]
    #[case::mclaren(rgb(0xff, 0x80, 0x00), BLACK)]
    #[case::mercedes(rgb(0x27, 0xf4, 0xd2), BLACK)]
    #[case::ferrari(rgb(0xe8, 0x00, 0x2d), WHITE)]
    #[case::red_bull(rgb(0x36, 0x71, 0xc6), WHITE)]
    #[case::no_team(NO_TEAM, WHITE)]
    fn ink_contrasts_with_the_livery(#[case] livery: Color, #[case] ink: Color) {
        assert_eq!(ink_on(livery), ink);
    }

    /// Any team can be assigned as a livery, so each needs a colour
    #[test]
    fn every_team_has_a_colour() {
        let aliases = assert_ok!(Aliases::builtin());
        for team in aliases.teams() {
            assert!(
                LIVERIES.iter().any(|(id, _)| *id == team.id),
                "{} has no livery colour",
                team.id
            );
        }
    }
}
