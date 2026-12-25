use noto_sans_mono_bitmap::get_raster_width;
pub use noto_sans_mono_bitmap::{FontWeight as Weight, RasterHeight as Size};

/// Vertical space between two lines of text.
pub const LINE_GAP: u32 = 5;

/// A raster size and weight, drawn `scale` times larger by repeating pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Font {
    pub size: Size,
    pub weight: Weight,
    pub scale: u32,
}

impl Font {
    pub const fn new(size: Size, weight: Weight) -> Self {
        Self {
            size,
            weight,
            scale: 1,
        }
    }

    #[must_use]
    pub const fn scaled(mut self, scale: u32) -> Self {
        self.scale = scale;
        self
    }

    pub fn height(self) -> u32 {
        u32::try_from(self.size.val())
            .unwrap_or(u32::MAX)
            .saturating_mul(self.scale)
    }

    /// The advance of every glyph; the font is monospaced.
    pub fn character_width(self) -> u32 {
        u32::try_from(get_raster_width(self.weight, self.size))
            .unwrap_or(u32::MAX)
            .saturating_mul(self.scale)
    }

    pub fn line_height(self) -> u32 {
        self.height().saturating_add(LINE_GAP)
    }

    /// The width of `text` on one line.
    pub fn text_width(self, text: &str) -> u32 {
        u32::try_from(text.chars().count())
            .unwrap_or(u32::MAX)
            .saturating_mul(self.character_width())
    }
}
