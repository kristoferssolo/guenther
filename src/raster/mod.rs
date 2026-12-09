//! Bitmap drawing shared by the bingo card and the Wrapped album: solid
//! rectangles and Noto Sans Mono glyphs at integer scales.

mod draw;
mod font;

pub use crate::raster::{
    draw::{Rect, draw_line, fill_rect},
    font::{Font, LINE_GAP, Size, Weight},
};
