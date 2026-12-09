//! Slide blocks that draw data: bars, charts, grids, and tables.

use crate::{
    raster::{Font, Rect, Size, Weight},
    wrapped::album::{
        canvas::{
            Align, BODY, BODY_BOLD, CONTENT_WIDTH, HEADING, MARGIN, RIGHT, ROW, SMALL, SMALL_BOLD,
            Slide, div, ellipsize, thousands,
        },
        theme::Color,
    },
};

impl Slide {
    /// Horizontal bars scaled to the largest value, with labels and values.
    pub fn bars(&mut self, rows: &[(String, u32)]) {
        const LABEL: u32 = 200;
        const VALUE: u32 = 140;
        let ink = self.theme.ink;
        let span = CONTENT_WIDTH.saturating_sub(LABEL).saturating_sub(VALUE);
        let max = rows.iter().map(|&(_, value)| value).max().unwrap_or(0);
        for (label, value) in rows {
            self.text(
                &ellipsize(label, BODY, LABEL.saturating_sub(12)),
                MARGIN,
                BODY,
                ink,
                Align::Left,
            );
            let width = proportion(*value, max, span).max(3);
            self.fill_block(MARGIN.saturating_add(LABEL), 6, width, 14, ink);
            self.text(&thousands(*value), RIGHT, BODY_BOLD, ink, Align::Right);
            self.gap(52);
        }
    }

    /// Parts of `total` as one stacked bar, then a legend with shares.
    pub fn stacked(&mut self, parts: &[(String, u32)], total: u32) {
        let ink = self.theme.ink;
        let dim = self.theme.dim;
        let mut x = MARGIN;
        for (index, (_, value)) in parts.iter().enumerate() {
            let width = proportion(*value, total, CONTENT_WIDTH);
            let color = self.theme.shade(index);
            self.fill_block(x, 0, width.saturating_sub(3), 24, color);
            x = x.saturating_add(width);
        }
        self.gap(48);
        for (index, (label, value)) in parts.iter().enumerate() {
            let color = self.theme.shade(index);
            self.fill_block(MARGIN, 6, 14, 14, color);
            self.text(
                &ellipsize(label, BODY, CONTENT_WIDTH.saturating_sub(300)),
                MARGIN.saturating_add(28),
                BODY,
                ink,
                Align::Left,
            );
            self.text(
                &format!("{}%", percent(*value, total)),
                RIGHT.saturating_sub(140),
                BODY,
                dim,
                Align::Right,
            );
            self.text(&thousands(*value), RIGHT, BODY_BOLD, ink, Align::Right);
            self.gap(ROW);
        }
    }

    /// One column per value with a label under it.
    pub fn column_chart(&mut self, columns: &[(String, u32, Color)], height: u32) {
        let count = u32::try_from(columns.len()).unwrap_or(u32::MAX).max(1);
        let slot = div(CONTENT_WIDTH, count);
        let max = columns
            .iter()
            .map(|&(_, value, _)| value)
            .max()
            .unwrap_or(0);
        let mut x = MARGIN;
        for (label, value, color) in columns {
            let bar = if *value == 0 {
                4
            } else {
                proportion(*value, max, height).max(4)
            };
            self.fill_block(
                x.saturating_add(4),
                height.saturating_sub(bar),
                slot.saturating_sub(8),
                bar,
                *color,
            );
            let center = x.saturating_add(slot / 2);
            let top = self.y;
            self.y = top.saturating_add(height).saturating_add(10);
            self.text(label, center, SMALL, *color, Align::Center);
            self.y = top;
            x = x.saturating_add(slot);
        }
        self.gap(height.saturating_add(40));
    }

    /// Cells in rows of `per_row`, each with a small label over a value.
    pub fn grid(&mut self, cells: &[(String, String, Color)], per_row: u32, cell_height: u32) {
        let rule = self.theme.rule;
        let width = div(CONTENT_WIDTH, per_row);
        let top = self.y;
        let mut rows = 0_u32;
        for (index, (label, value, color)) in cells.iter().enumerate() {
            let index = u32::try_from(index).unwrap_or(u32::MAX);
            let row = div(index, per_row);
            let column = index.checked_rem(per_row).unwrap_or(0);
            rows = rows.max(row.saturating_add(1));
            let x = MARGIN.saturating_add(column.saturating_mul(width));
            let y = top.saturating_add(row.saturating_mul(cell_height));
            // Each cell draws its own frame so a short last row stays closed.
            let bottom = y.saturating_add(cell_height);
            let right = x.saturating_add(width);
            self.fill(Rect::new(x, y, width, 1), rule);
            self.fill(Rect::new(x, bottom, width.saturating_add(1), 1), rule);
            self.fill(Rect::new(x, y, 1, cell_height), rule);
            self.fill(Rect::new(right, y, 1, cell_height), rule);
            self.y = y.saturating_add(12);
            let inner = width.saturating_sub(24);
            self.text(
                &ellipsize(label, SMALL_BOLD, inner),
                x.saturating_add(12),
                SMALL_BOLD,
                *color,
                Align::Left,
            );
            self.y = y.saturating_add(38);
            self.text(
                &ellipsize(value, BODY_BOLD, inner),
                x.saturating_add(12),
                BODY_BOLD,
                *color,
                Align::Left,
            );
        }
        self.y = top
            .saturating_add(rows.saturating_mul(cell_height))
            .saturating_add(28);
    }

    /// A table whose first column is left-aligned and the rest right-aligned
    /// at `stops`, the right edge of each column. A row may carry a livery
    /// tick before its second column and its own text colour and weight.
    pub fn table(&mut self, header: &[&str], rows: &[TableRow], stops: &[u32]) {
        let dim = self.theme.dim;
        for (index, title) in header.iter().enumerate() {
            let (x, align) = column_at(index, stops);
            self.text(title, x, BODY, dim, align);
        }
        self.gap(40);
        for row in rows {
            if let Some(tick) = row.tick {
                let x = stops.first().copied().unwrap_or(MARGIN);
                self.fill_block(x.saturating_sub(18), 2, 6, 30, tick);
            }
            let font = if row.bold {
                HEADING
            } else {
                Font::new(Size::Large, Weight::Regular)
            };
            for (index, cell) in row.cells.iter().enumerate() {
                let (x, align) = column_at(index, stops);
                let text = if index == 1 {
                    // Leave room for the right-aligned column that follows.
                    let end = stops.get(2).copied().unwrap_or(RIGHT);
                    ellipsize(cell, font, end.saturating_sub(x).saturating_sub(110))
                } else {
                    cell.clone()
                };
                self.text(&text, x, font, row.color, align);
            }
            self.gap(52);
        }
    }

    /// One cell per value, filled with its colour and labelled in the ink
    /// that contrasts with it.
    pub fn strip(&mut self, cells: &[(String, Color, Color)], height: u32) {
        let count = u32::try_from(cells.len()).unwrap_or(u32::MAX).max(1);
        let slot = div(CONTENT_WIDTH, count);
        let top = self.y;
        let mut x = MARGIN;
        for (label, fill, ink) in cells {
            self.fill_block(
                x.saturating_add(1),
                0,
                slot.saturating_sub(2),
                height,
                *fill,
            );
            self.y = top.saturating_add(height.saturating_sub(BODY_BOLD.height()) / 2);
            self.text(
                label,
                x.saturating_add(slot / 2),
                BODY_BOLD,
                *ink,
                Align::Center,
            );
            self.y = top;
            x = x.saturating_add(slot);
        }
        self.gap(height.saturating_add(20));
    }
}

/// A row of [`Slide::table`].
pub struct TableRow {
    pub cells: Vec<String>,
    pub tick: Option<Color>,
    pub color: Color,
    pub bold: bool,
}

fn column_at(index: usize, stops: &[u32]) -> (u32, Align) {
    let x = stops.get(index).copied().unwrap_or(RIGHT);
    let align = if index <= 1 {
        Align::Left
    } else {
        Align::Right
    };
    (x, align)
}

/// `value` out of `max` as a share of `span`, rounded down.
fn proportion(value: u32, max: u32, span: u32) -> u32 {
    u64::from(value)
        .saturating_mul(u64::from(span))
        .checked_div(u64::from(max))
        .and_then(|share| u32::try_from(share).ok())
        .unwrap_or(0)
}

/// `value` out of `total` in whole percent, rounded to nearest.
pub fn percent(value: u32, total: u32) -> u32 {
    u64::from(value)
        .saturating_mul(200)
        .saturating_add(u64::from(total))
        .checked_div(u64::from(total).saturating_mul(2))
        .and_then(|share| u32::try_from(share).ok())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rounds_percentages_to_nearest() {
        assert_eq!(percent(1, 3), 33);
        assert_eq!(percent(2, 3), 67);
        assert_eq!(percent(5, 0), 0);
    }
}
