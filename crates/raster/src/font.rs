use noto_sans_mono_bitmap::{FontWeight, RasterHeight, get_raster_width};

/// Vertical space between two lines of text.
pub const LINE_GAP: u32 = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Weight {
    Regular,
    Bold,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Size {
    Small,
    Medium,
    Large,
}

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

    pub const fn height(self) -> u32 {
        self.size.height().saturating_mul(self.scale)
    }

    /// The advance of every glyph; the font is monospaced.
    pub fn character_width(self) -> u32 {
        u32::try_from(get_raster_width(self.weight.into(), self.size.into()))
            .unwrap_or(u32::MAX)
            .saturating_mul(self.scale)
    }

    pub const fn line_height(self) -> u32 {
        self.height().saturating_add(LINE_GAP)
    }

    /// The width of `text` on one line.
    pub fn text_width(self, text: &str) -> u32 {
        u32::try_from(text.chars().count())
            .unwrap_or(u32::MAX)
            .saturating_mul(self.character_width())
    }
}

impl Size {
    const fn height(self) -> u32 {
        match self {
            Self::Small => 16,
            Self::Medium => 24,
            Self::Large => 32,
        }
    }
}

impl From<Size> for RasterHeight {
    fn from(value: Size) -> Self {
        match value {
            Size::Small => Self::Size16,
            Size::Medium => Self::Size24,
            Size::Large => Self::Size32,
        }
    }
}

impl From<Weight> for FontWeight {
    fn from(value: Weight) -> Self {
        match value {
            Weight::Regular => Self::Regular,
            Weight::Bold => Self::Bold,
        }
    }
}
