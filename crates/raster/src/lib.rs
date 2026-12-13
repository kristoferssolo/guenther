//! Bitmap drawing shared by the bingo card and the Wrapped album: solid
//! rectangles and Noto Sans Mono glyphs at integer scales.

mod draw;
mod font;
mod wrap;

pub use crate::font::LINE_GAP;
pub use crate::{
    draw::{Rect, blend_rgb, draw_line, fill_rect},
    font::{Font, Size, Weight},
    wrap::wrap_text,
};
