//! winit's mouse in pixels -> crossterm's in cells. Pure.

use super::grid::{CellSize, grid_size};
use super::input::GuiMods;
use ratatui::crossterm::event::{Event, MouseButton, MouseEvent, MouseEventKind};

/// Rows for one notch of a wheel.
const NOTCH: f64 = 3.0;

/// Where the pointer is, and what of a turned wheel is less than a row.
#[derive(Debug, Default)]
pub struct Mouse {
    at: Option<(f64, f64)>,
    rest: f64,
}

/// How far a wheel was turned; up is positive.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Turn {
    Notches(f64),
    Pixels(f64),
}

impl Mouse {
    pub fn moved(&mut self, x: f64, y: f64) {
        self.at = Some((x, y));
    }

    pub fn left(&mut self) {
        self.at = None;
        self.rest = 0.0;
    }

    /// The cell under the pointer; `None` beside the grid.
    fn cell(&self, window: (u32, u32), cell: CellSize) -> Option<(u16, u16)> {
        let (x, y) = self.at.filter(|(x, y)| *x >= 0.0 && *y >= 0.0)?;
        let (cols, rows) = grid_size(window.0, window.1, cell);
        if cols == 0 || rows == 0 {
            return None;
        }
        let (col, row) = (x / f64::from(cell.w), y / f64::from(cell.h));
        (col < f64::from(cols) && row < f64::from(rows)).then_some((col as u16, row as u16))
    }

    pub fn pressed(
        &self,
        button: MouseButton,
        mods: GuiMods,
        window: (u32, u32),
        cell: CellSize,
    ) -> Option<Event> {
        let at = self.cell(window, cell)?;
        Some(event(MouseEventKind::Down(button), at, mods))
    }

    /// One event for each row.
    pub fn turned(
        &mut self,
        turn: Turn,
        mods: GuiMods,
        window: (u32, u32),
        cell: CellSize,
    ) -> Vec<Event> {
        let Some(at) = self.cell(window, cell) else {
            return Vec::new();
        };
        let rows = match turn {
            Turn::Notches(n) => n * NOTCH,
            Turn::Pixels(px) => px / f64::from(cell.h),
        };
        if !rows.is_finite() {
            return Vec::new();
        }
        // the other way: what was left over is not taken off
        if rows * self.rest < 0.0 {
            self.rest = 0.0;
        }
        self.rest += rows;
        let whole = self.rest.trunc();
        self.rest -= whole;
        let kind = match whole > 0.0 {
            true => MouseEventKind::ScrollUp,
            false => MouseEventKind::ScrollDown,
        };
        // (never more than the screen has)
        let count = (whole.abs() as usize).min(usize::from(u8::MAX));
        vec![event(kind, at, mods); count]
    }
}

fn event(kind: MouseEventKind, (column, row): (u16, u16), mods: GuiMods) -> Event {
    Event::Mouse(MouseEvent {
        kind,
        column,
        row,
        modifiers: mods.to_crossterm(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const CELL: CellSize = CellSize { w: 10, h: 20 };
    const WINDOW: (u32, u32) = (805, 610);

    fn at(events: &[Event]) -> Vec<(MouseEventKind, u16, u16)> {
        let one = |e: &Event| match e {
            Event::Mouse(m) => (m.kind, m.column, m.row),
            other => panic!("{other:?}"),
        };
        events.iter().map(one).collect()
    }

    fn click(x: f64, y: f64) -> Option<(u16, u16)> {
        let mut mouse = Mouse::default();
        mouse.moved(x, y);
        let event = mouse.pressed(MouseButton::Left, GuiMods::default(), WINDOW, CELL)?;
        let (kind, col, row) = at(&[event])[0];
        assert_eq!(kind, MouseEventKind::Down(MouseButton::Left));
        Some((col, row))
    }

    #[test]
    fn a_press_is_in_the_cell_under_the_pointer() {
        assert_eq!(click(0.0, 0.0), Some((0, 0)));
        assert_eq!(click(9.9, 19.9), Some((0, 0)));
        assert_eq!(click(10.0, 20.0), Some((1, 1)));
        assert_eq!(click(799.0, 599.0), Some((79, 29)));
        // the strip beside the last cell, and outside
        assert_eq!(click(801.0, 5.0), None);
        assert_eq!(click(5.0, 603.0), None);
        assert_eq!(click(-0.5, 5.0), None);
        let mouse = Mouse::default();
        let none = mouse.pressed(MouseButton::Left, GuiMods::default(), WINDOW, CELL);
        assert_eq!(none, None, "never seen");
        let mut mouse = Mouse::default();
        mouse.moved(5.0, 5.0);
        let zero = CellSize { w: 0, h: 0 };
        let none = mouse.pressed(MouseButton::Left, GuiMods::default(), WINDOW, zero);
        assert_eq!(none, None);
    }

    #[test]
    fn a_wheel_gives_whole_rows_and_keeps_the_rest() {
        let mut mouse = Mouse::default();
        let mods = GuiMods::default();
        let mut turn = |t| at(&mouse.turned(t, mods, WINDOW, CELL));
        assert_eq!(turn(Turn::Notches(1.0)), [], "the pointer is elsewhere");
        mouse.moved(15.0, 45.0);
        let mut turn = |t| at(&mouse.turned(t, mods, WINDOW, CELL));
        let (up, down) = (MouseEventKind::ScrollUp, MouseEventKind::ScrollDown);
        assert_eq!(turn(Turn::Notches(1.0)), [(up, 1, 2); 3]);
        assert_eq!(turn(Turn::Notches(-1.0)), [(down, 1, 2); 3]);
        assert_eq!(turn(Turn::Pixels(-15.0)), []);
        assert_eq!(turn(Turn::Pixels(-15.0)), [(down, 1, 2)]);
        // half a row was left: the other way begins anew
        assert_eq!(turn(Turn::Pixels(20.0)), [(up, 1, 2)]);
        assert_eq!(turn(Turn::Pixels(-1e12)).len(), 255);
        // (no number: nothing, and the next turn is as ever)
        assert_eq!(turn(Turn::Pixels(f64::NAN)), []);
        assert_eq!(turn(Turn::Pixels(f64::INFINITY)), []);
        assert_eq!(turn(Turn::Notches(1.0)).len(), 3);
    }
}
