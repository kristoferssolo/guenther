//! Bitmap drawing shared by the bingo card and the Wrapped album: solid
//! rectangles and Noto Sans Mono glyphs at integer scales.

mod draw;
mod font;
mod wrap;

#[cfg(feature = "bingo")]
pub use crate::raster::font::LINE_GAP;
pub use crate::raster::{
    draw::{Rect, draw_line, fill_rect},
    font::{Font, Size, Weight},
    wrap::wrap_text,
};
