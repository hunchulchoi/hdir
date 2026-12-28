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
    held: Option<Held>,
}

/// The left button is down.
#[derive(Debug)]
struct Held {
    from: (f64, f64),
    /// The cell last told, once the pointer has gone far enough: a hand that
    /// shakes as it presses chooses no text.
    told: Option<(u16, u16)>,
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
        &mut self,
        button: MouseButton,
        mods: GuiMods,
        window: (u32, u32),
        cell: CellSize,
    ) -> Option<Event> {
        self.held = None;
        let at = self.cell(window, cell)?;
        if button == MouseButton::Left {
            self.held = self.at.map(|from| Held { from, told: None });
        }
        Some(event(MouseEventKind::Down(button), at, mods))
    }

    /// Where the pointer is while it drags: the left button is down, and it
    /// has gone far enough.
    pub fn dragged_to(&self) -> Option<(f64, f64)> {
        let far = self.held.as_ref().is_some_and(|h| h.told.is_some());
        self.at.filter(|_| far)
    }

    /// The pointer went on with the left button down: to another cell than
    /// was told last. Outside the grid it is the nearest one.
    pub fn dragged(&mut self, window: (u32, u32), cell: CellSize) -> Option<Event> {
        let (x, y) = self.at?;
        let (cols, rows) = grid_size(window.0, window.1, cell);
        let held = self.held.as_mut()?;
        let far = (x - held.from.0).hypot(y - held.from.1) >= f64::from(cell.w);
        if cols == 0 || rows == 0 || (held.told.is_none() && !far) {
            return None;
        }
        // (a cast of what is below zero is zero)
        let at = (
            ((x / f64::from(cell.w)) as u16).min(cols - 1),
            ((y / f64::from(cell.h)) as u16).min(rows - 1),
        );
        if held.told.replace(at) == Some(at) {
            return None;
        }
        let kind = MouseEventKind::Drag(MouseButton::Left);
        Some(event(kind, at, GuiMods::default()))
    }

    /// The left button is up again: the end of a drag, if it was one.
    pub fn released(&mut self) -> Option<Event> {
        let at = self.held.take()?.told?;
        let kind = MouseEventKind::Up(MouseButton::Left);
        Some(event(kind, at, GuiMods::default()))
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
        let mut mouse = Mouse::default();
        let none = mouse.pressed(MouseButton::Left, GuiMods::default(), WINDOW, CELL);
        assert_eq!(none, None, "never seen");
        let mut mouse = Mouse::default();
        mouse.moved(5.0, 5.0);
        let zero = CellSize { w: 0, h: 0 };
        let none = mouse.pressed(MouseButton::Left, GuiMods::default(), WINDOW, zero);
        assert_eq!(none, None);
    }

    #[test]
    fn the_pointer_drags_from_cell_to_cell_until_the_button_is_up() {
        let drag = |col, row| Some((MouseEventKind::Drag(MouseButton::Left), col, row));
        let mut mouse = Mouse::default();
        let to = |mouse: &mut Mouse, x: f64, y: f64| {
            mouse.moved(x, y);
            let told: Vec<Event> = mouse.dragged(WINDOW, CELL).into_iter().collect();
            at(&told).first().copied()
        };
        assert_eq!(to(&mut mouse, 15.0, 25.0), None, "no button is down");
        let press = |mouse: &mut Mouse, button| {
            assert!(
                mouse
                    .pressed(button, GuiMods::default(), WINDOW, CELL)
                    .is_some()
            );
        };
        press(&mut mouse, MouseButton::Left);
        // over the edge of a cell, but not far
        assert_eq!(to(&mut mouse, 21.0, 25.0), None);
        assert!(mouse.released().is_none(), "it was a press only");
        assert_eq!(to(&mut mouse, 95.0, 25.0), None, "the button is up");
        mouse.moved(15.0, 25.0);
        press(&mut mouse, MouseButton::Left);
        assert_eq!(to(&mut mouse, 26.0, 25.0), drag(2, 1));
        assert_eq!(to(&mut mouse, 28.0, 30.0), None, "the same cell");
        assert_eq!(to(&mut mouse, 15.0, 25.0), drag(1, 1), "and back");
        // out of the window: the nearest cell
        assert_eq!(to(&mut mouse, -40.0, 9000.0), drag(0, 29));
        mouse.left();
        assert_eq!(mouse.dragged(WINDOW, CELL), None);
        assert_eq!(to(&mut mouse, 9000.0, -3.0), drag(79, 0));
        let up = MouseEventKind::Up(MouseButton::Left);
        let told = mouse.released().expect("the end of it");
        assert_eq!(at(&[told]), [(up, 79, 0)]);
        assert!(mouse.released().is_none());
        // another button drags nothing
        mouse.moved(15.0, 25.0);
        press(&mut mouse, MouseButton::Right);
        assert_eq!(to(&mut mouse, 95.0, 25.0), None);
    }

    #[test]
    fn the_pointer_is_known_while_something_is_dragged() {
        let mut mouse = Mouse::default();
        let go = |mouse: &mut Mouse, x, y| {
            mouse.moved(x, y);
            mouse.dragged(WINDOW, CELL);
            mouse.dragged_to()
        };
        assert_eq!(go(&mut mouse, 15.0, 25.0), None);
        mouse.pressed(MouseButton::Left, GuiMods::default(), WINDOW, CELL);
        assert_eq!(go(&mut mouse, -4.0, 9000.0), Some((-4.0, 9000.0)));
        mouse.released();
        assert_eq!(mouse.dragged_to(), None);
        go(&mut mouse, 15.0, 25.0);
        mouse.pressed(MouseButton::Right, GuiMods::default(), WINDOW, CELL);
        assert_eq!(go(&mut mouse, -4.0, 9000.0), None);
        // a click at the edge by a hand that shakes: off the window, no drag
        go(&mut mouse, 1.0, 25.0);
        mouse.pressed(MouseButton::Left, GuiMods::default(), WINDOW, CELL);
        assert_eq!(go(&mut mouse, -1.0, 25.0), None);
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
