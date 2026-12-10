use crate::font::Font;
use image::{Rgba, RgbaImage};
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

/// Fill `bounds`, clipped to the image, with the opaque `color`.
pub fn fill_rect(image: &mut RgbaImage, bounds: Rect, color: [u8; 4]) {
    let end_x = bounds.x.saturating_add(bounds.width).min(image.width());
    let end_y = bounds.y.saturating_add(bounds.height).min(image.height());
    for y in bounds.y.min(end_y)..end_y {
        for x in bounds.x.min(end_x)..end_x {
            image.put_pixel(x, y, Rgba(color));
        }
    }
}

/// Draw `text` on one line from its top-left corner at `x`, `y`, keeping
/// pixels inside `clip`, and return the line's width. Characters the font
/// lacks are drawn as `?`.
pub fn draw_line(
    image: &mut RgbaImage,
    clip: Rect,
    (x, y): (u32, u32),
    text: &str,
    font: Font,
    color: [u8; 4],
) -> u32 {
    let mut cursor = x;
    for character in text.chars() {
        draw_character(image, clip, cursor, y, character, font, color);
        cursor = cursor.saturating_add(font.character_width());
    }
    cursor.saturating_sub(x)
}

fn draw_character(
    image: &mut RgbaImage,
    clip: Rect,
    x: u32,
    y: u32,
    character: char,
    font: Font,
    color: [u8; 4],
) {
    let Some(raster) = get_raster(character, font.weight.into(), font.size.into())
        .or_else(|| get_raster('?', font.weight.into(), font.size.into()))
    else {
        return;
    };
    for (source_y, row) in raster.rows().enumerate() {
        for (source_x, &coverage) in row.iter().enumerate() {
            let Ok(source_x) = u32::try_from(source_x) else {
                continue;
            };
            let Ok(source_y) = u32::try_from(source_y) else {
                continue;
            };
            for scale_y in 0..font.scale {
                for scale_x in 0..font.scale {
                    let target_x = x
                        .saturating_add(source_x.saturating_mul(font.scale))
                        .saturating_add(scale_x);
                    let target_y = y
                        .saturating_add(source_y.saturating_mul(font.scale))
                        .saturating_add(scale_y);
                    if target_x < clip.x
                        || target_y < clip.y
                        || target_x >= clip.x.saturating_add(clip.width)
                        || target_y >= clip.y.saturating_add(clip.height)
                        || target_x >= image.width()
                        || target_y >= image.height()
                    {
                        continue;
                    }
                    blend_pixel(image.get_pixel_mut(target_x, target_y), color, coverage);
                }
            }
        }
    }
}

fn blend_pixel(background: &mut Rgba<u8>, foreground: [u8; 4], coverage: u8) {
    let [red, green, blue, alpha] = foreground;
    let coverage = u16::from(coverage).saturating_mul(u16::from(alpha)) / 255;
    let inverse = 255_u16.saturating_sub(coverage);
    for (background, foreground) in background.0.iter_mut().take(3).zip([red, green, blue]) {
        let blended = u16::from(*background)
            .saturating_mul(inverse)
            .saturating_add(u16::from(foreground).saturating_mul(coverage))
            / 255;
        *background = u8::try_from(blended).unwrap_or(u8::MAX);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blending_respects_foreground_alpha() {
        let mut transparent = Rgba([255, 255, 255, 255]);
        blend_pixel(&mut transparent, [0, 0, 0, 0], 255);
        assert_eq!(transparent, Rgba([255, 255, 255, 255]));

        let mut opaque = Rgba([255, 255, 255, 255]);
        blend_pixel(&mut opaque, [0, 0, 0, 255], 255);
        assert_eq!(opaque, Rgba([0, 0, 0, 255]));
    }
}
