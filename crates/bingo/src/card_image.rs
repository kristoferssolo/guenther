use crate::{
    error::Result,
    model::{Card, GRID_SIDE, Position},
};
use guenther_raster::{Font, LINE_GAP, Rect, Size, Weight, draw_line, fill_rect, wrap_text};
use image::{DynamicImage, ImageFormat, Rgba, RgbaImage};
use std::io::Cursor;

const IMAGE_WIDTH: u32 = 1_400;
const IMAGE_HEIGHT: u32 = 2_000;

const WHITE: [u8; 4] = [255, 255, 255, 255];
const BLACK: [u8; 4] = [18, 18, 18, 255];
const MARKED_RED: [u8; 4] = [244, 184, 184, 255];
const FREE_GOLD: [u8; 4] = [244, 222, 164, 255];

const TITLE: Rect = Rect::new(70, 40, 1_260, 150);
const DESCRIPTION: Rect = Rect::new(90, 205, 1_220, 220);
const GRID: Rect = Rect::new(70, 460, 1_260, 1_260);
const FOOTER: Rect = Rect::new(70, 1_800, 1_260, 110);
const CELL_SIZE: u32 = 252;
const CELL_PADDING: u32 = 18;
const GRID_LINE_WIDTH: u32 = 4;
const CIRCLE_DIAMETER: u32 = CELL_SIZE * 3 / 4;

const DEFAULT_FONT: Font = Font::new(Size::Size16, Weight::Regular);
const TITLE_FONTS: [Font; 3] = [
    Font::new(Size::Size32, Weight::Bold).scaled(2),
    Font::new(Size::Size32, Weight::Bold),
    Font::new(Size::Size24, Weight::Bold),
];
const DESCRIPTION_FONTS: [Font; 2] = [
    Font::new(Size::Size32, Weight::Regular),
    Font::new(Size::Size24, Weight::Regular),
];
const CELL_FONTS: [Font; 3] = [
    Font::new(Size::Size32, Weight::Regular),
    Font::new(Size::Size24, Weight::Regular),
    Font::new(Size::Size16, Weight::Regular),
];
const FOOTER_FONTS: [Font; 2] = [
    Font::new(Size::Size24, Weight::Regular),
    Font::new(Size::Size16, Weight::Regular),
];

#[derive(Debug, Clone, PartialEq, Eq)]
struct TextBlock {
    lines: Vec<String>,
    font: Font,
}

impl TextBlock {
    #[cfg(test)]
    fn width(&self) -> u32 {
        let columns = self
            .lines
            .iter()
            .map(|line| line.chars().count())
            .max()
            .unwrap_or_default();
        u32::try_from(columns)
            .unwrap_or(u32::MAX)
            .saturating_mul(self.font.character_width())
    }

    fn height(&self) -> u32 {
        u32::try_from(self.lines.len())
            .unwrap_or(u32::MAX)
            .saturating_mul(self.font.line_height())
            .saturating_sub(LINE_GAP)
    }
}

pub fn render_card_png(card: &Card) -> Result<Vec<u8>> {
    let mut image = RgbaImage::from_pixel(IMAGE_WIDTH, IMAGE_HEIGHT, Rgba(WHITE));

    draw_fitted_text(&mut image, &card.game.name, TITLE, &TITLE_FONTS);
    if !card.game.description.is_empty() {
        draw_fitted_text(
            &mut image,
            &card.game.description,
            DESCRIPTION,
            &DESCRIPTION_FONTS,
        );
    }

    for cell in &card.cells {
        let color = if cell.is_free {
            FREE_GOLD
        } else if cell.marked {
            MARKED_RED
        } else {
            continue;
        };
        draw_circle(&mut image, cell_rect(cell.position), color);
    }
    draw_grid(&mut image);
    for cell in &card.cells {
        let bounds = cell_rect(cell.position).inset(CELL_PADDING);
        draw_fitted_text(&mut image, &cell.text, bounds, &CELL_FONTS);
    }

    let footer_text = format!("{}  ·  Card #{}", card.owner, card.id);
    draw_fitted_text(&mut image, &footer_text, FOOTER, &FOOTER_FONTS);

    let mut output = Cursor::new(Vec::new());
    DynamicImage::ImageRgba8(image).write_to(&mut output, ImageFormat::Png)?;
    Ok(output.into_inner())
}

fn draw_fitted_text(image: &mut RgbaImage, text: &str, bounds: Rect, fonts: &[Font]) {
    let block = fit_text(text, bounds, fonts);
    let mut y = bounds
        .y
        .saturating_add(bounds.height.saturating_sub(block.height()) / 2);
    for line in &block.lines {
        let x = bounds
            .x
            .saturating_add(bounds.width.saturating_sub(block.font.text_width(line)) / 2);
        draw_line(image, bounds, (x, y), line, block.font, BLACK);
        y = y.saturating_add(block.font.line_height());
    }
}

fn cell_rect(position: Position) -> Rect {
    let index = u32::try_from(position.index()).unwrap_or_default();
    let grid_side = u32::try_from(GRID_SIDE).unwrap_or(1);
    let row = index.checked_div(grid_side).unwrap_or_default();
    let column = index.checked_rem(grid_side).unwrap_or_default();
    Rect::new(
        GRID.x.saturating_add(column.saturating_mul(CELL_SIZE)),
        GRID.y.saturating_add(row.saturating_mul(CELL_SIZE)),
        CELL_SIZE,
        CELL_SIZE,
    )
}

fn draw_circle(image: &mut RgbaImage, bounds: Rect, color: [u8; 4]) {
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

fn draw_grid(image: &mut RgbaImage) {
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

fn fit_text(text: &str, bounds: Rect, fonts: &[Font]) -> TextBlock {
    for &font in fonts {
        let columns = column_capacity(font, bounds);
        if columns == 0 {
            continue;
        }
        let block = TextBlock {
            lines: wrap_text(text, columns),
            font,
        };
        if block.height() <= bounds.height {
            return block;
        }
    }

    let font = fonts.last().copied().unwrap_or(DEFAULT_FONT);
    let columns = column_capacity(font, bounds);
    let max_lines = usize::try_from(
        bounds
            .height
            .saturating_add(LINE_GAP)
            .checked_div(font.line_height())
            .unwrap_or_default(),
    )
    .unwrap_or(usize::MAX);
    if columns == 0 || max_lines == 0 {
        return TextBlock {
            lines: Vec::new(),
            font,
        };
    }

    let mut lines = wrap_text(text, columns);
    lines.truncate(max_lines);
    if let Some(last) = lines.last_mut() {
        // The card font has no `…` glyph
        let keep = columns.saturating_sub(3);
        *last = format!("{}...", last.chars().take(keep).collect::<String>());
    }
    TextBlock { lines, font }
}

fn column_capacity(font: Font, bounds: Rect) -> usize {
    usize::try_from(
        bounds
            .width
            .checked_div(font.character_width())
            .unwrap_or_default(),
    )
    .unwrap_or(usize::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{CardCell, CardId, Game, GameId, GameState, KnownUser};
    use claims::assert_ok;
    use image::GenericImageView;
    use teloxide::types::{ChatId, UserId};

    const CELL_BOUNDS: Rect = Rect::new(0, 0, 216, 216);

    fn card(description: &str) -> Card {
        let cells = std::array::from_fn(|index| CardCell {
            position: assert_ok!(Position::try_from(index)),
            text: if index == 0 {
                "A 128-character entry that remains complete in the companion text while the image renderer carefully wraps or truncates it as needed."
                    .to_owned()
            } else {
                format!("Cell {index}")
            },
            marked: index == 1 || index == 12,
            is_free: index == 12,
        });
        Card {
            id: CardId::from(42),
            game: Game {
                id: GameId::from(1),
                chat_id: ChatId(7),
                slug: "season-2026".to_owned(),
                name: "2026 Formula One Bingo".to_owned(),
                description: description.to_owned(),
                center_text: "LIGHTS OUT!".to_owned(),
                state: GameState::Active,
                is_default: true,
            },
            owner: KnownUser {
                user_id: UserId(9),
                username: Some("driver".to_owned()),
                display_name: "Driver".to_owned(),
            },
            bingo_announced: false,
            cells,
        }
    }

    #[test]
    fn encodes_a_png_with_fixed_dimensions() {
        let bytes = assert_ok!(render_card_png(&card("Welcome to the 2026 season.")));
        let decoded = assert_ok!(image::load_from_memory_with_format(
            &bytes,
            ImageFormat::Png
        ));
        assert_eq!(decoded.dimensions(), (IMAGE_WIDTH, IMAGE_HEIGHT));
    }

    #[test]
    fn clips_circles_to_image_bounds() {
        let mut image = RgbaImage::new(8, 8);
        draw_circle(&mut image, Rect::new(0, 0, 4, 4), MARKED_RED);
        assert_eq!(image.get_pixel(0, 0), &Rgba(MARKED_RED));
    }

    #[test]
    fn maps_a1_through_e5_in_row_major_order() {
        for (coord, rect) in [
            ("A1", Rect::new(70, 460, 252, 252)),
            ("A5", Rect::new(1_078, 460, 252, 252)),
            ("C3", Rect::new(574, 964, 252, 252)),
            ("E1", Rect::new(70, 1_468, 252, 252)),
            ("E5", Rect::new(1_078, 1_468, 252, 252)),
        ] {
            assert_eq!(cell_rect(assert_ok!(coord.parse())), rect);
        }
    }

    #[test]
    fn fits_and_truncates_text_within_bounds() {
        let text = "Safety car during a wet race creates an unexpected strategy gamble for every driver on the grid before the restart";
        let fitted = fit_text(format!("{text:<128}").trim(), CELL_BOUNDS, &CELL_FONTS);
        assert!(
            fitted
                .lines
                .last()
                .is_some_and(|line| !line.ends_with("..."))
        );
        assert!(fitted.width() <= CELL_BOUNDS.width && fitted.height() <= CELL_BOUNDS.height);

        let ellipsized = fit_text(&"x\n".repeat(128), CELL_BOUNDS, &CELL_FONTS);
        assert!(
            ellipsized
                .lines
                .last()
                .is_some_and(|line| line.ends_with("..."))
        );
        assert!(
            ellipsized.width() <= CELL_BOUNDS.width && ellipsized.height() <= CELL_BOUNDS.height
        );

        let font = DEFAULT_FONT;
        let tiny = Rect::new(
            0,
            0,
            font.character_width().saturating_sub(1),
            font.height(),
        );
        let empty = fit_text("x", tiny, &[font]);
        assert_eq!(empty.lines, Vec::<String>::new());
        assert!(empty.width() <= tiny.width && empty.height() <= tiny.height);

        let [title_lg, title_md, _] = TITLE_FONTS;
        let title = fit_text(
            "A very long championship bingo game title",
            Rect::new(0, 0, 1_260, 150),
            &[title_lg, title_md],
        );
        let description = fit_text(
            &"Welcome to a long season of racing. ".repeat(8),
            Rect::new(0, 0, 1_220, 220),
            &[Font::new(Size::Size24, Weight::Regular)],
        );
        assert!(title.width() <= 1_260 && title.height() <= 150);
        assert!(description.width() <= 1_220 && description.height() <= 220);
    }

    #[test]
    #[ignore = "writes a local visual preview"]
    fn bingo_card_preview() {
        let preview = card(
            "Welcome to the 2026 season. Mark each event as it happens and complete any row, column, or diagonal.",
        );
        let bytes = assert_ok!(render_card_png(&preview));
        // Tests run from the crate directory; the preview goes to the workspace target
        let target = concat!(env!("CARGO_MANIFEST_DIR"), "/../../target");
        assert_ok!(std::fs::create_dir_all(target));
        assert_ok!(std::fs::write(
            format!("{target}/bingo-card-preview.png"),
            bytes
        ));
    }
}
