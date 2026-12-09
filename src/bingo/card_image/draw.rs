use crate::{
    bingo::card_image::{
        layout::{BLACK, CELL_SIZE, CIRCLE_DIAMETER, GRID, GRID_LINE_WIDTH},
        text::TextBlock,
    },
    raster::{Rect, draw_line, fill_rect},
};
use image::{Rgba, RgbaImage};

pub fn draw_circle(image: &mut RgbaImage, bounds: Rect, color: [u8; 4]) {
    if image.width() == 0 || image.height() == 0 {
        return;
    }

    let radius = i64::from(CIRCLE_DIAMETER / 2);
    let center_x = i64::from(bounds.x.saturating_add(bounds.width / 2));
    let center_y = i64::from(bounds.y.saturating_add(bounds.height / 2));
    let start_x = center_x.saturating_sub(radius).max(0);
    let start_y = center_y.saturating_sub(radius).max(0);
    let end_x = center_x
        .saturating_add(radius)
        .min(i64::from(image.width().saturating_sub(1)));
    let end_y = center_y
        .saturating_add(radius)
        .min(i64::from(image.height().saturating_sub(1)));

    for y in start_y..=end_y {
        for x in start_x..=end_x {
            let dx = x.saturating_sub(center_x);
            let dy = y.saturating_sub(center_y);
            if dx.saturating_mul(dx).saturating_add(dy.saturating_mul(dy))
                <= radius.saturating_mul(radius)
                && let (Ok(x), Ok(y)) = (u32::try_from(x), u32::try_from(y))
            {
                image.put_pixel(x, y, Rgba(color));
            }
        }
    }
}

pub fn draw_grid(image: &mut RgbaImage) {
    for offset in 0..=5_u32 {
        let x = GRID.x.saturating_add(offset.saturating_mul(CELL_SIZE));
        let y = GRID.y.saturating_add(offset.saturating_mul(CELL_SIZE));
        fill_rect(
            image,
            Rect::new(
                x.saturating_sub(GRID_LINE_WIDTH / 2),
                GRID.y,
                GRID_LINE_WIDTH,
                GRID.height,
            ),
            BLACK,
        );
        fill_rect(
            image,
            Rect::new(
                GRID.x,
                y.saturating_sub(GRID_LINE_WIDTH / 2),
                GRID.width,
                GRID_LINE_WIDTH,
            ),
            BLACK,
        );
    }
}

pub fn draw_text_block(image: &mut RgbaImage, bounds: Rect, block: &TextBlock, color: [u8; 4]) {
    let total_height = block.height();
    let mut y = bounds
        .y
        .saturating_add(bounds.height.saturating_sub(total_height) / 2);
    for line in &block.lines {
        let x = bounds
            .x
            .saturating_add(bounds.width.saturating_sub(block.font.text_width(line)) / 2);
        draw_line(image, bounds, (x, y), line, block.font, color);
        y = y.saturating_add(block.font.line_height());
    }
}
