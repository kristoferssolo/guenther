use crate::font::Font;
use image::RgbaImage;
use noto_sans_mono_bitmap::get_raster;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl Rect {
    pub const fn new(x: u32, y: u32, width: u32, height: u32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    /// Shrink by `amount` on every side
    #[must_use]
    pub const fn inset(self, amount: u32) -> Self {
        let inset = amount.saturating_mul(2);
        Self {
            x: self.x.saturating_add(amount),
            y: self.y.saturating_add(amount),
            width: self.width.saturating_sub(inset),
            height: self.height.saturating_sub(inset),
        }
    }
}

/// Half-open bounds clipped to the image
#[derive(Debug, Clone, Copy)]
struct ClipBounds {
    x0: u32,
    y0: u32,
    x1: u32,
    y1: u32,
}

impl ClipBounds {
    fn of(image: &RgbaImage, clip: Rect) -> Option<Self> {
        let x1 = clip.x.saturating_add(clip.width).min(image.width());
        let y1 = clip.y.saturating_add(clip.height).min(image.height());
        (clip.x < x1 && clip.y < y1).then_some(Self {
            x0: clip.x,
            y0: clip.y,
            x1,
            y1,
        })
    }
}

/// Fill `bounds`, clipped to the image, with the opaque `color`.
pub fn fill_rect(image: &mut RgbaImage, bounds: Rect, color: [u8; 4]) {
    let Some(clip) = ClipBounds::of(image, bounds) else {
        return;
    };
    let (Ok(width), Ok(x0), Ok(x1), Ok(y0), Ok(y1)) = (
        usize::try_from(image.width()),
        usize::try_from(clip.x0),
        usize::try_from(clip.x1),
        usize::try_from(clip.y0),
        usize::try_from(clip.y1),
    ) else {
        return;
    };
    let (pixels, _) = image.as_chunks_mut::<4>();
    for row in pixels.chunks_exact_mut(width).take(y1).skip(y0) {
        if let Some(span) = row.get_mut(x0..x1) {
            span.fill(color);
        }
    }
}

/// Draw `text` on one line from its top-left corner at `x`, `y` in the opaque
/// `color`, keeping pixels inside `clip`. Characters the font lacks are drawn
/// as `?`.
pub fn draw_line(
    image: &mut RgbaImage,
    clip: Rect,
    (x, y): (u32, u32),
    text: &str,
    font: Font,
    color: [u8; 4],
) {
    let Some(bounds) = ClipBounds::of(image, clip) else {
        return;
    };
    let mut cursor = x;
    for character in text.chars() {
        draw_character(image, bounds, (cursor, y), character, font, color);
        cursor = cursor.saturating_add(font.character_width());
    }
}

fn draw_character(
    image: &mut RgbaImage,
    clip: ClipBounds,
    (origin_x, origin_y): (u32, u32),
    character: char,
    font: Font,
    [red, green, blue, _]: [u8; 4],
) {
    let Some(raster) = get_raster(character, font.weight, font.size)
        .or_else(|| get_raster('?', font.weight, font.size))
    else {
        return;
    };
    let Ok(image_width) = usize::try_from(image.width()) else {
        return;
    };
    let (pixels, _) = image.as_chunks_mut::<4>();
    let scale = font.scale;
    for (row_index, row) in (0_u32..).zip(raster.rows()) {
        let y = origin_y.saturating_add(row_index.saturating_mul(scale));
        if y >= clip.y1 {
            break;
        }
        let y0 = y.max(clip.y0);
        let y1 = y.saturating_add(scale).min(clip.y1);
        if y0 >= y1 {
            continue;
        }
        let (Ok(y0), Ok(y1)) = (usize::try_from(y0), usize::try_from(y1)) else {
            continue;
        };
        for (column, &coverage) in (0_u32..).zip(row) {
            if coverage == 0 {
                continue;
            }
            let x = origin_x.saturating_add(column.saturating_mul(scale));
            if x >= clip.x1 {
                break;
            }
            let x0 = x.max(clip.x0);
            let x1 = x.saturating_add(scale).min(clip.x1);
            if x0 >= x1 {
                continue;
            }
            let (Ok(x0), Ok(x1)) = (usize::try_from(x0), usize::try_from(x1)) else {
                continue;
            };
            for target_row in pixels.chunks_exact_mut(image_width).take(y1).skip(y0) {
                for [r, g, b, _] in target_row.get_mut(x0..x1).into_iter().flatten() {
                    [*r, *g, *b] = blend_rgb([*r, *g, *b], [red, green, blue], coverage);
                }
            }
        }
    }
}

/// Blend `foreground` over `background` at `alpha` out of 255.
pub fn blend_rgb([br, bg, bb]: [u8; 3], [fr, fg, fb]: [u8; 3], alpha: u8) -> [u8; 3] {
    if alpha == 255 {
        return [fr, fg, fb];
    }
    let alpha = u16::from(alpha);
    let inverse = 255_u16.saturating_sub(alpha);
    let channel = |back: u8, fore: u8| {
        let blended = u16::from(back)
            .saturating_mul(inverse)
            .saturating_add(u16::from(fore).saturating_mul(alpha))
            / 255;
        u8::try_from(blended).unwrap_or(u8::MAX)
    };
    [channel(br, fr), channel(bg, fg), channel(bb, fb)]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::font::{Size, Weight};
    use image::Rgba;

    #[test]
    fn blending_respects_foreground_alpha() {
        assert_eq!(blend_rgb([255, 255, 255], [0, 0, 0], 255), [0, 0, 0]);
        assert_eq!(blend_rgb([255, 255, 255], [0, 0, 0], 0), [255, 255, 255]);
    }

    #[test]
    fn clipped_scaled_text_keeps_the_background_alpha() {
        let font = Font::new(Size::Size24, Weight::Bold);
        let paper = Rgba([220, 210, 200, 91]);
        let mut original = RgbaImage::from_pixel(80, 32, paper);
        let mut scaled = RgbaImage::from_pixel(150, 64, paper);
        let ink = [20, 40, 60, 255];
        draw_line(
            &mut original,
            Rect::new(0, 0, 80, 32),
            (0, 0),
            "VER ?",
            font,
            ink,
        );
        draw_line(
            &mut scaled,
            Rect::new(9, 7, 120, 35),
            (0, 0),
            "VER 🚀",
            font.scaled(2),
            ink,
        );
        for (x, y, pixel) in scaled.enumerate_pixels() {
            let expected = if (9..129).contains(&x) && (7..42).contains(&y) {
                original.get_pixel(x / 2, y / 2)
            } else {
                &paper
            };
            assert_eq!(pixel, expected, "at ({x}, {y})");
            assert_eq!(pixel.0[3], 91);
        }
    }

    #[test]
    fn rectangle_fill_clips_overflowing_bounds_to_each_row() {
        let mut image = RgbaImage::new(3, 3);
        let color = [10, 20, 30, 40];
        fill_rect(&mut image, Rect::new(1, 1, u32::MAX, u32::MAX), color);
        for (x, y, pixel) in image.enumerate_pixels() {
            assert_eq!(pixel.0, if x > 0 && y > 0 { color } else { [0; 4] });
        }
    }
}
