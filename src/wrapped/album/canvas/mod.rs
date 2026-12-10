//! One slide being drawn: a frame, then blocks stacked top to bottom.

mod charts;

pub use crate::wrapped::album::canvas::charts::TableRow;

use crate::{
    raster::{Font, Rect, Size, Weight, draw_line, fill_rect, wrap_text},
    wrapped::album::theme::{Color, Theme},
};
use image::{
    Rgba, RgbaImage,
    imageops::{self, FilterType},
};

pub const WIDTH: u32 = 1_080;
pub const HEIGHT: u32 = 1_350;
const MARGIN: u32 = 72;
const CONTENT_WIDTH: u32 = WIDTH - 2 * MARGIN;
const RIGHT: u32 = WIDTH - MARGIN;
const TOP: u32 = 120;
/// Blocks are clipped above the footer rule.
const BOTTOM: u32 = HEIGHT - 110;
const CONTENT: Rect = Rect::new(0, TOP, WIDTH, BOTTOM - TOP);
const FULL: Rect = Rect::new(0, 0, WIDTH, HEIGHT);

pub const BODY: Font = Font::new(Size::Medium, Weight::Regular);
pub const BODY_BOLD: Font = Font::new(Size::Medium, Weight::Bold);
pub const SMALL: Font = Font::new(Size::Small, Weight::Regular);
pub const SMALL_BOLD: Font = Font::new(Size::Small, Weight::Bold);
pub const HEADING: Font = Font::new(Size::Large, Weight::Bold);
/// Body rows step by this much.
const ROW: u32 = 44;
/// The box a sticker or GIF still is scaled to fit.
const STILL_WIDTH: u32 = 420;
const STILL_HEIGHT: u32 = 300;
/// Between a still and the text beside it.
const STILL_GAP: u32 = 40;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Align {
    Left,
    Right,
    Center,
}

/// Where the masthead says the slide sits in its album.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Position {
    pub index: usize,
    pub count: usize,
}

pub struct Slide {
    image: RgbaImage,
    pub theme: Theme,
    /// Top of the next block.
    y: u32,
    /// Every text drawn, in order, for tests to check against the report.
    #[cfg(test)]
    pub texts: Vec<String>,
}

impl Slide {
    /// A slide with the masthead, its `position` in the album, and a footer.
    pub fn new(theme: Theme, season: u32, position: Position, footer: (&str, &str)) -> Self {
        let mut slide = Self {
            image: RgbaImage::from_pixel(WIDTH, HEIGHT, Rgba(theme.background)),
            theme,
            y: TOP,
            #[cfg(test)]
            texts: Vec::new(),
        };
        let ink = theme.ink;
        let dim = theme.dim;
        slide.draw(
            &format!("GUENTHER WRAPPED {season}"),
            (MARGIN, 48),
            BODY_BOLD,
            ink,
            Align::Left,
            FULL,
        );
        slide.draw(
            &format!("{}/{}", position.index, position.count),
            (RIGHT, 48),
            BODY,
            ink,
            Align::Right,
            FULL,
        );
        slide.fill(Rect::new(MARGIN, 87, CONTENT_WIDTH, 4), theme.mast);
        slide.fill(Rect::new(MARGIN, HEIGHT - 96, CONTENT_WIDTH, 1), theme.rule);
        let footer_left = ellipsize(
            footer.0,
            BODY,
            CONTENT_WIDTH
                .saturating_sub(BODY.text_width(footer.1))
                .saturating_sub(24),
        );
        slide.draw(
            &footer_left,
            (MARGIN, HEIGHT - 78),
            BODY,
            dim,
            Align::Left,
            FULL,
        );
        slide.draw(
            footer.1,
            (RIGHT, HEIGHT - 78),
            BODY,
            dim,
            Align::Right,
            FULL,
        );
        slide
    }

    pub fn finish(self) -> RgbaImage {
        self.image
    }

    pub const fn gap(&mut self, height: u32) {
        self.y = self.y.saturating_add(height);
    }

    /// A section title.
    pub fn heading(&mut self, text: &str) {
        let ink = self.theme.ink;
        self.text(text, MARGIN, HEADING, ink, Align::Left);
        self.gap(52);
    }

    /// A section title with a large figure at the right.
    pub fn heading_with_figure(&mut self, text: &str, figure: &str, max_scale: u32) {
        let ink = self.theme.ink;
        let font = fitted(figure, HEADING, max_scale, CONTENT_WIDTH / 2);
        let figure_top = self.y;
        let title_top = figure_top.saturating_add(font.height().saturating_sub(HEADING.height()));
        self.y = title_top;
        self.text(text, MARGIN, HEADING, ink, Align::Left);
        self.y = figure_top;
        self.text(figure, RIGHT, font, ink, Align::Right);
        self.gap(font.height().saturating_add(24));
    }

    /// One line of bold text, as large as fits up to `max_scale` times the
    /// heading size.
    pub fn hero(&mut self, text: &str, max_scale: u32, color: Color) {
        let font = fitted(text, HEADING, max_scale, CONTENT_WIDTH);
        let text = ellipsize(text, font, CONTENT_WIDTH);
        self.text(&text, MARGIN, font, color, Align::Left);
        self.gap(font.height().saturating_add(24));
    }

    /// Two large figures on one line, at the left and the right.
    pub fn hero_pair(&mut self, left: &str, right: &str, max_scale: u32) {
        let ink = self.theme.ink;
        let half = CONTENT_WIDTH / 2;
        let scale = fitted(left, HEADING, max_scale, half)
            .scale
            .min(fitted(right, HEADING, max_scale, half).scale);
        let font = HEADING.scaled(scale);
        self.text(left, MARGIN, font, ink, Align::Left);
        self.text(right, RIGHT, font, ink, Align::Right);
        self.gap(font.height().saturating_add(16));
    }

    /// `still` scaled to fit a box at the left, with a large `figure` and a
    /// dim `note` to the right of the box, centred on the still. The still
    /// shrinks to the space left above the footer.
    pub fn still(&mut self, still: &RgbaImage, figure: &str, note: Option<&str>) {
        let (width, height) = fit(
            still.dimensions(),
            (STILL_WIDTH, STILL_HEIGHT.min(BOTTOM.saturating_sub(self.y))),
        );
        if width == 0 || height == 0 {
            return;
        }
        let top = self.y;
        let scaled = imageops::resize(still, width, height, FilterType::CatmullRom);
        imageops::overlay(&mut self.image, &scaled, MARGIN.into(), top.into());

        // A fixed column keeps the figures of stills of any width aligned.
        let left = MARGIN.saturating_add(STILL_WIDTH).saturating_add(STILL_GAP);
        let text_width = RIGHT.saturating_sub(left);
        let font = fitted(figure, HEADING, 2, text_width);
        let note_gap = 16;
        let mut text_height = font.height();
        if note.is_some() {
            text_height = text_height
                .saturating_add(note_gap)
                .saturating_add(BODY.height());
        }
        self.y = top.saturating_add(height.saturating_sub(text_height) / 2);
        let ink = self.theme.ink;
        self.text(
            &ellipsize(figure, font, text_width),
            left,
            font,
            ink,
            Align::Left,
        );
        if let Some(note) = note {
            self.gap(font.height().saturating_add(note_gap));
            let dim = self.theme.dim;
            self.text(
                &ellipsize(note, BODY, text_width),
                left,
                BODY,
                dim,
                Align::Left,
            );
        }
        self.y = top.saturating_add(height.max(text_height));
        self.gap(24);
    }

    /// Body text, wrapped to the content width.
    pub fn paragraph(&mut self, text: &str, font: Font, color: Color) {
        let columns =
            usize::try_from(div(CONTENT_WIDTH, font.character_width())).unwrap_or(usize::MAX);
        for line in wrap_text(text, columns) {
            self.text(&line, MARGIN, font, color, Align::Left);
            self.gap(font.line_height().saturating_add(6));
        }
    }

    /// Two body texts on one line, at the left and the right.
    pub fn split_line(&mut self, left: &str, right: &str, colors: (Color, Color)) {
        let right_width = BODY.text_width(right);
        let left = ellipsize(
            left,
            BODY,
            CONTENT_WIDTH.saturating_sub(right_width).saturating_sub(24),
        );
        self.text(&left, MARGIN, BODY, colors.0, Align::Left);
        self.text(right, RIGHT, BODY, colors.1, Align::Right);
        self.gap(ROW);
    }

    /// Labelled values: dim labels at the left, bold values at the right.
    pub fn rows(&mut self, rows: &[(String, String)]) {
        let dim = self.theme.dim;
        let ink = self.theme.ink;
        for (label, value) in rows {
            let value_width = BODY_BOLD.text_width(value);
            let label = ellipsize(
                label,
                BODY,
                CONTENT_WIDTH.saturating_sub(value_width).saturating_sub(24),
            );
            self.text(&label, MARGIN, BODY, dim, Align::Left);
            self.text(value, RIGHT, BODY_BOLD, ink, Align::Right);
            self.gap(ROW);
        }
    }

    /// Two columns of labelled values under their titles.
    pub fn columns(&mut self, columns: [(&str, Option<(String, String)>); 2]) {
        let ink = self.theme.ink;
        let half = CONTENT_WIDTH / 2;
        let top = self.y;
        let mut bottom = top;
        for (index, (title, row)) in columns.into_iter().enumerate() {
            let left = if index == 0 {
                MARGIN
            } else {
                MARGIN.saturating_add(half).saturating_add(12)
            };
            let right = if index == 0 {
                MARGIN.saturating_add(half).saturating_sub(24)
            } else {
                RIGHT
            };
            self.y = top;
            self.text(title, left, BODY_BOLD, ink, Align::Left);
            self.gap(ROW);
            if let Some((name, value)) = row {
                let width = right
                    .saturating_sub(left)
                    .saturating_sub(BODY_BOLD.text_width(&value))
                    .saturating_sub(16);
                self.text(&ellipsize(&name, BODY, width), left, BODY, ink, Align::Left);
                self.text(&value, right, BODY_BOLD, ink, Align::Right);
                self.gap(ROW);
            }
            bottom = bottom.max(self.y);
        }
        self.y = bottom;
    }

    /// A full-width rule, then space.
    pub fn rule(&mut self, thickness: u32, color: Color) {
        self.fill_block(MARGIN, 0, CONTENT_WIDTH, thickness, color);
        self.gap(thickness.saturating_add(28));
    }

    /// Fill a block `offset` below the current line, clipped to the content.
    fn fill_block(&mut self, x: u32, offset: u32, width: u32, height: u32, color: Color) {
        let top = self.y.saturating_add(offset);
        let bottom = top.saturating_add(height).min(BOTTOM);
        self.fill(Rect::new(x, top, width, bottom.saturating_sub(top)), color);
    }

    fn fill(&mut self, bounds: Rect, color: Color) {
        fill_rect(&mut self.image, bounds, color);
    }

    /// Draw `text` on the current line, clipped to the content area.
    fn text(&mut self, text: &str, x: u32, font: Font, color: Color, align: Align) {
        let y = self.y;
        self.draw(text, (x, y), font, color, align, CONTENT);
    }

    fn draw(
        &mut self,
        text: &str,
        (x, y): (u32, u32),
        font: Font,
        color: Color,
        align: Align,
        clip: Rect,
    ) {
        let width = font.text_width(text);
        let left = match align {
            Align::Left => x,
            Align::Right => x.saturating_sub(width),
            Align::Center => x.saturating_sub(width / 2),
        };
        draw_line(&mut self.image, clip, (left, y), text, font, color);
        #[cfg(test)]
        self.texts.push(text.to_owned());
    }
}

/// `font` at the largest scale up to `max_scale` that fits `text` in
/// `width`; at least the unscaled font.
fn fitted(text: &str, font: Font, max_scale: u32, width: u32) -> Font {
    let unscaled = font.text_width(text).max(1);
    font.scaled(div(width, unscaled).clamp(1, max_scale.max(1)))
}

/// The size of `(width, height)` scaled up or down to fit `bounds`, keeping
/// its aspect ratio and at least a pixel thin; `(0, 0)` for an empty size.
fn fit((width, height): (u32, u32), (max_width, max_height): (u32, u32)) -> (u32, u32) {
    if width == 0 || height == 0 {
        return (0, 0);
    }
    // Products of two `u32`s fit in a `u64`.
    let product = |left: u32, right: u32| u64::from(left).saturating_mul(u64::from(right));
    let scale = |length: u32, max: u32, by: u32| {
        let scaled = product(length, max).checked_div(u64::from(by)).unwrap_or(0);
        u32::try_from(scaled).unwrap_or(u32::MAX)
    };
    if product(width, max_height) > product(height, max_width) {
        (
            max_width,
            scale(height, max_width, width).max(1).min(max_height),
        )
    } else {
        (
            scale(width, max_height, height).max(1).min(max_width),
            max_height,
        )
    }
}

/// `text` cut with `...` to fit `width` in `font`.
pub fn ellipsize(text: &str, font: Font, width: u32) -> String {
    if font.text_width(text) <= width {
        return text.to_owned();
    }
    let columns = usize::try_from(div(width, font.character_width())).unwrap_or(usize::MAX);
    let kept: String = text.chars().take(columns.saturating_sub(3)).collect();
    format!("{}...", kept.trim_end())
}

/// `value / divisor`, or 0 when `divisor` is 0.
const fn div(value: u32, divisor: u32) -> u32 {
    match value.checked_div(divisor) {
        Some(quotient) => quotient,
        None => 0,
    }
}

/// `value` with comma thousands separators, such as `4,812`.
pub fn thousands(value: u32) -> String {
    let digits = value.to_string();
    let mut out = String::with_capacity(digits.len().saturating_add(digits.len() / 3));
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && digits.len().saturating_sub(index) % 3 == 0 {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    #[rstest]
    #[case(0, "0")]
    #[case(999, "999")]
    #[case(4_812, "4,812")]
    #[case(1_234_567, "1,234,567")]
    fn groups_thousands(#[case] value: u32, #[case] expected: &str) {
        assert_eq!(thousands(value), expected);
    }

    #[rstest]
    #[case::square_sticker((512, 512), (300, 300))]
    #[case::wide_gif((480, 270), (420, 236))]
    #[case::small_gif_scales_up((64, 48), (400, 300))]
    #[case::thin_sticker((512, 1), (420, 1))]
    #[case::empty((0, 10), (0, 0))]
    fn stills_fit_their_box(#[case] size: (u32, u32), #[case] expected: (u32, u32)) {
        assert_eq!(fit(size, (420, 300)), expected);
    }

    #[test]
    fn ellipsizes_text_wider_than_its_space() {
        let width = BODY.character_width() * 8;
        assert_eq!(ellipsize("Verstappen", BODY, width), "Verst...");
        assert_eq!(ellipsize("Norris", BODY, width), "Norris");
    }
}
