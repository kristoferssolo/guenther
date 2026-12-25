//! The card being drawn: a frame, then blocks stacked top to bottom.

use crate::card::theme::{Color, Theme};
use guenther_raster::{Font, Rect, Size, Weight, blend_rgb, draw_line, fill_rect, wrap_text};
use image::{
    Rgba, RgbaImage,
    imageops::{self, FilterType},
};
use std::borrow::Cow;

pub const WIDTH: u32 = 1_080;
pub const HEIGHT: u32 = 1_350;
const MARGIN: u32 = 72;
const CONTENT_WIDTH: u32 = WIDTH - 2 * MARGIN;
const RIGHT: u32 = WIDTH - MARGIN;
const TOP: u32 = 132;
/// Blocks are clipped above the footer rule
const BOTTOM: u32 = HEIGHT - 110;
const CONTENT: Rect = Rect::new(0, TOP, WIDTH, BOTTOM - TOP);
const FULL: Rect = Rect::new(0, 0, WIDTH, HEIGHT);

const BODY: Font = Font::new(Size::Size24, Weight::Regular);
const BODY_BOLD: Font = Font::new(Size::Size24, Weight::Bold);
const LARGE: Font = Font::new(Size::Size32, Weight::Regular);
const LARGE_BOLD: Font = Font::new(Size::Size32, Weight::Bold);
/// Larger text shows steps between the font's own pixels, so it is blurred
/// before its edges are sharpened
const MAX_STEPPED_SCALE: u32 = 5;
/// Between the two columns of figures
const COLUMN_GAP: u32 = 36;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Align {
    Left,
    Right,
}

pub struct Canvas {
    image: RgbaImage,
    theme: Theme,
    /// Top of the next block
    y: u32,
    /// Every text drawn, in order, for tests to check against the report
    #[cfg(test)]
    pub texts: Vec<String>,
}

impl Canvas {
    /// A card with the masthead and a footer
    pub fn new(theme: Theme, season: u32, footer: (&str, &str)) -> Self {
        let mut canvas = Self {
            image: RgbaImage::from_pixel(WIDTH, HEIGHT, Rgba(theme.background)),
            theme,
            y: TOP,
            #[cfg(test)]
            texts: Vec::new(),
        };
        let title = format!("GUENTHER WRAPPED {season}");
        canvas.draw(&title, (MARGIN, 48), BODY_BOLD, Align::Left, FULL);
        fill_rect(
            &mut canvas.image,
            Rect::new(MARGIN, 87, CONTENT_WIDTH, 4),
            theme.ink,
        );
        fill_rect(
            &mut canvas.image,
            Rect::new(MARGIN, HEIGHT - 96, CONTENT_WIDTH, 1),
            theme.rule,
        );
        let top = HEIGHT - 78;
        canvas.draw(footer.0, (MARGIN, top), BODY, Align::Left, FULL);
        canvas.draw(footer.1, (RIGHT, top), BODY, Align::Right, FULL);
        canvas
    }

    pub fn finish(self) -> RgbaImage {
        self.image
    }

    pub const fn gap(&mut self, height: u32) {
        self.y = self.y.saturating_add(height);
    }

    /// One line of bold text, as large as fits up to `max_scale` times the
    /// large font
    pub fn hero(&mut self, text: &str, max_scale: u32) {
        let height = self.poster(text, MARGIN, CONTENT_WIDTH, max_scale);
        self.gap(height.saturating_add(36));
    }

    /// Large text, wrapped to the content width
    pub fn paragraph(&mut self, text: &str) {
        let columns =
            usize::try_from(div(CONTENT_WIDTH, LARGE.character_width())).unwrap_or(usize::MAX);
        for line in wrap_text(text, columns) {
            self.text(&line, MARGIN, LARGE, Align::Left);
            self.gap(LARGE.line_height().saturating_add(6));
        }
    }

    /// Labels with large figures under them, two on a line, each under a rule
    pub fn figures(&mut self, figures: &[(&str, String)]) {
        let width = CONTENT_WIDTH.saturating_sub(COLUMN_GAP) / 2;
        for line in figures.chunks(2) {
            let top = self.y;
            let mut left = MARGIN;
            let mut tallest = 0;
            for (label, value) in line {
                self.y = top;
                self.fill(left, width, 3);
                self.gap(20);
                self.text(label, left, LARGE, Align::Left);
                self.gap(LARGE.height().saturating_add(12));
                tallest = tallest.max(self.poster(value, left, width, 3));
                left = left.saturating_add(width).saturating_add(COLUMN_GAP);
            }
            self.gap(tallest.saturating_add(36));
        }
    }

    /// A label at the left and its bold value at the right, under a rule
    pub fn row(&mut self, label: &str, value: &str) {
        self.fill(MARGIN, CONTENT_WIDTH, 3);
        self.gap(24);
        let width = CONTENT_WIDTH
            .saturating_sub(LARGE.text_width(label))
            .saturating_sub(24);
        self.text(label, MARGIN, LARGE, Align::Left);
        let value = ellipsize(value, LARGE_BOLD, width);
        self.text(&value, RIGHT, LARGE_BOLD, Align::Right);
        self.gap(LARGE_BOLD.height().saturating_add(24));
    }

    /// Fill a bar in the ink at the top of the next block
    fn fill(&mut self, x: u32, width: u32, height: u32) {
        let bottom = self.y.saturating_add(height).min(BOTTOM);
        let bounds = Rect::new(x, self.y, width, bottom.saturating_sub(self.y));
        fill_rect(&mut self.image, bounds, self.theme.ink);
    }

    /// Draw `text` on the current line, clipped to the content area
    fn text(&mut self, text: &str, x: u32, font: Font, align: Align) {
        self.draw(text, (x, self.y), font, align, CONTENT);
    }

    /// Draw bold `text` with its ink starting at `x` on the current line, as
    /// large as fits `width` up to `max_scale`; the height of the ink.
    ///
    /// The bitmap font turns blocky when its pixels are enlarged, so the text
    /// is enlarged smoothly and its edges sharpened again.
    fn poster(&mut self, text: &str, x: u32, width: u32, max_scale: u32) -> u32 {
        let text = ellipsize(text, LARGE_BOLD, width);
        let (mask, ink) = ink_mask(&text);
        let scale = div(width, ink.width.max(1)).clamp(1, max_scale.max(1));
        let enlarged = imageops::resize(
            &mask,
            mask.width().saturating_mul(scale),
            mask.height().saturating_mul(scale),
            FilterType::CatmullRom,
        );
        let enlarged = if scale > MAX_STEPPED_SCALE {
            let scale = f32::from(u8::try_from(scale).unwrap_or(u8::MAX));
            imageops::fast_blur(&enlarged, 0.6 * scale)
        } else {
            enlarged
        };
        let [red, green, blue, _] = self.theme.ink;
        let place = |position: u32, start: u32, ink_start: u32| {
            start
                .saturating_add(position)
                .checked_sub(ink_start.saturating_mul(scale))
        };
        for (mask_x, mask_y, &Rgba([value, ..])) in enlarged.enumerate_pixels() {
            let (Some(left), Some(top)) = (place(mask_x, x, ink.x), place(mask_y, self.y, ink.y))
            else {
                continue;
            };
            if top >= BOTTOM {
                break;
            }
            if let Some(pixel) = self.image.get_pixel_mut_checked(left, top) {
                let Rgba([r, g, b, alpha]) = *pixel;
                let [r, g, b] = blend_rgb([r, g, b], [red, green, blue], sharpen(value, scale));
                *pixel = Rgba([r, g, b, alpha]);
            }
        }
        #[cfg(test)]
        self.texts.push(text.into_owned());
        ink.height.saturating_mul(scale)
    }

    fn draw(&mut self, text: &str, (x, y): (u32, u32), font: Font, align: Align, clip: Rect) {
        let left = match align {
            Align::Left => x,
            Align::Right => x.saturating_sub(font.text_width(text)),
        };
        let ink: Color = self.theme.ink;
        draw_line(&mut self.image, clip, (left, y), text, font, ink);
        #[cfg(test)]
        self.texts.push(text.to_owned());
    }
}

/// `text` in the large bold font, white on black with some space around it,
/// and the bounds of its ink
fn ink_mask(text: &str) -> (RgbaImage, Rect) {
    const PADDING: u32 = 2;
    let width = LARGE_BOLD.text_width(text).saturating_add(2 * PADDING);
    let height = LARGE_BOLD.height().saturating_add(2 * PADDING);
    let mut mask = RgbaImage::from_pixel(width, height, Rgba([0, 0, 0, 255]));
    let bounds = Rect::new(0, 0, width, height);
    draw_line(
        &mut mask,
        bounds,
        (PADDING, PADDING),
        text,
        LARGE_BOLD,
        [255; 4],
    );
    let (mut left, mut top, mut right, mut bottom) = (width, height, 0, 0);
    for (x, y, _) in mask
        .enumerate_pixels()
        .filter(|(.., pixel)| pixel.0[0] >= 128)
    {
        left = left.min(x);
        top = top.min(y);
        right = right.max(x.saturating_add(1));
        bottom = bottom.max(y.saturating_add(1));
    }
    let ink = Rect::new(
        left,
        top,
        right.saturating_sub(left),
        bottom.saturating_sub(top),
    );
    (mask, ink)
}

/// The coverage of a pixel enlarged `scale` times: an edge that was spread
/// over `scale` pixels becomes about one pixel wide again
fn sharpen(value: u8, scale: u32) -> u8 {
    let offset = i64::from(value)
        .saturating_sub(128)
        .saturating_mul(scale.into());
    u8::try_from(offset.saturating_add(128).clamp(0, 255)).unwrap_or(u8::MAX)
}

/// `text` cut with `...` to fit `width` in `font`
fn ellipsize(text: &str, font: Font, width: u32) -> Cow<'_, str> {
    if font.text_width(text) <= width {
        return Cow::Borrowed(text);
    }
    let columns = usize::try_from(div(width, font.character_width())).unwrap_or(usize::MAX);
    let kept: String = text.chars().take(columns.saturating_sub(3)).collect();
    Cow::Owned(format!("{}...", kept.trim_end()))
}

/// `value / divisor`, or 0 when `divisor` is 0
const fn div(value: u32, divisor: u32) -> u32 {
    match value.checked_div(divisor) {
        Some(quotient) => quotient,
        None => 0,
    }
}

/// `value` with comma thousands separators, such as `4,812`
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
