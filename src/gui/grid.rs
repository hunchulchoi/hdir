//! Window pixels <-> character cells.

use ratatui::crossterm::event::Event;

/// Pixel size of one character cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CellSize {
    pub w: u32,
    pub h: u32,
}

/// Columns and rows that fit in a `px_w` x `px_h` area.
pub fn grid_size(px_w: u32, px_h: u32, cell: CellSize) -> (u16, u16) {
    if cell.w == 0 || cell.h == 0 {
        return (0, 0);
    }
    let clamp = |n: u32| u16::try_from(n).unwrap_or(u16::MAX);
    (clamp(px_w / cell.w), clamp(px_h / cell.h))
}

/// Pixels needed for `cols` x `rows` cells.
pub fn window_px(cols: u16, rows: u16, cell: CellSize) -> (u32, u32) {
    (u32::from(cols) * cell.w, u32::from(rows) * cell.h)
}

/// The resize event for a new window size; `None` when not even one cell fits
/// (a minimized window) or the cell size is unknown.
pub fn resize_event(px_w: u32, px_h: u32, cell: CellSize) -> Option<Event> {
    match grid_size(px_w, px_h, cell) {
        (0, _) | (_, 0) => None,
        (cols, rows) => Some(Event::Resize(cols, rows)),
    }
}

/// Width in pixels of one cell, the way the renderer computes it: the advance
/// of `m` scaled so the font's full height is `size_px`.
pub fn cell_width_px(advance_units: f32, height_units: f32, size_px: u32) -> u32 {
    if height_units <= 0.0 {
        return 0;
    }
    (advance_units * (size_px as f32 / height_units)) as u32
}

/// The smallest window, in cells. Below this the screen is unusable (and the
/// renderer can panic on a zero-sized grid).
pub const MIN_COLS: u16 = 40;
pub const MIN_ROWS: u16 = 10;

/// The smallest inner window size in pixels.
pub fn min_window_px(cell: CellSize) -> (u32, u32) {
    window_px(MIN_COLS, MIN_ROWS, cell)
}

/// Whether there is a grid to draw into: at least one column and one row.
pub fn can_draw(px_w: u32, px_h: u32, cell: CellSize) -> bool {
    matches!(grid_size(px_w, px_h, cell), (1.., 1..))
}

const BASE_FONT_PX: f64 = 20.0;
/// The smallest and the largest font height, whatever the display scale.
pub const MIN_FONT_PX: u32 = 10;
const MAX_FONT_PX: u32 = 96;

/// Font height in pixels for a display scale factor (1.0 = 96 dpi).
pub fn font_px(scale_factor: f64) -> u32 {
    let scale = if scale_factor.is_finite() {
        scale_factor
    } else {
        1.0
    };
    ((BASE_FONT_PX * scale).round() as u32).clamp(MIN_FONT_PX, MAX_FONT_PX)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CELL: CellSize = CellSize { w: 10, h: 20 };

    #[test]
    fn grid_is_whole_cells_only() {
        assert_eq!(grid_size(1000, 600, CELL), (100, 30));
        assert_eq!(grid_size(1009, 619, CELL), (100, 30));
        assert_eq!(grid_size(1010, 620, CELL), (101, 31));
        assert_eq!(grid_size(9, 19, CELL), (0, 0));
    }

    #[test]
    fn grid_saturates_instead_of_wrapping() {
        let tiny = CellSize { w: 1, h: 1 };
        assert_eq!(grid_size(1_000_000, 70_000, tiny), (u16::MAX, u16::MAX));
    }

    #[test]
    fn unknown_cell_size_gives_empty_grid() {
        assert_eq!(grid_size(800, 600, CellSize { w: 0, h: 20 }), (0, 0));
        assert_eq!(grid_size(800, 600, CellSize { w: 10, h: 0 }), (0, 0));
    }

    #[test]
    fn window_px_is_the_inverse() {
        assert_eq!(window_px(100, 30, CELL), (1000, 600));
        let (w, h) = window_px(100, 30, CELL);
        assert_eq!(grid_size(w, h, CELL), (100, 30));
    }

    #[test]
    fn resize_event_carries_cols_and_rows() {
        assert_eq!(resize_event(1005, 610, CELL), Some(Event::Resize(100, 30)));
    }

    #[test]
    fn resize_event_is_none_for_a_minimized_window() {
        assert_eq!(resize_event(0, 0, CELL), None);
        assert_eq!(resize_event(5, 600, CELL), None);
        assert_eq!(resize_event(800, 600, CellSize { w: 0, h: 0 }), None);
    }

    #[test]
    fn cell_width_follows_the_renderer_formula() {
        // advance 1229 of 2048 em at a 2441-unit-high face, 24 px tall:
        // 1229 * 24 / 2441 = 12.08
        assert_eq!(cell_width_px(1229.0, 2441.0, 24), 12);
        assert_eq!(cell_width_px(500.0, 1000.0, 20), 10);
        assert_eq!(cell_width_px(500.0, 0.0, 20), 0);
    }

    #[test]
    fn the_minimum_window_is_40_by_10_cells() {
        assert_eq!(min_window_px(CELL), (400, 200));
        let (w, h) = min_window_px(CELL);
        assert_eq!(grid_size(w, h, CELL), (MIN_COLS, MIN_ROWS));
        assert_eq!(min_window_px(CellSize { w: 0, h: 0 }), (0, 0));
    }

    #[test]
    fn drawing_needs_at_least_one_whole_cell() {
        assert!(can_draw(10, 20, CELL));
        assert!(can_draw(1000, 600, CELL));
        assert!(!can_draw(0, 0, CELL));
        assert!(!can_draw(9, 600, CELL));
        assert!(!can_draw(1000, 19, CELL));
        assert!(!can_draw(1000, 600, CellSize { w: 0, h: 20 }));
    }

    #[test]
    fn font_px_scales_with_the_display() {
        assert_eq!(font_px(1.0), 20);
        assert_eq!(font_px(1.5), 30);
        assert_eq!(font_px(2.0), 40);
        assert_eq!(font_px(0.0), 10);
        assert_eq!(font_px(f64::NAN), 20);
        assert_eq!(font_px(100.0), 96);
    }
}
