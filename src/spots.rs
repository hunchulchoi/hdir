//! What is where on the screen, for the mouse (docs/mouse.md). The code that
//! draws a thing notes its place; so the two cannot differ. What is noted
//! later lies on top.

use ratatui::layout::{Position, Rect};
use std::cell::RefCell;

/// A thing that can be pressed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Spot {
    /// The list of a panel; its first row shows entry `first`.
    Rows { side: usize, first: usize },
    /// Something else of a panel.
    Side(usize),
}

/// The places of one picture.
#[derive(Debug, Default)]
pub(crate) struct Spots(Vec<(Rect, Spot)>);

thread_local! {
    /// Of the picture that is being drawn on this thread.
    static NOTED: RefCell<Vec<(Rect, Spot)>> = const { RefCell::new(Vec::new()) };
}

/// `spot` is drawn at `area`.
pub(crate) fn note(area: Rect, spot: Spot) {
    if !area.is_empty() {
        NOTED.with(|n| n.borrow_mut().push((area, spot)));
    }
}

/// What was noted since the last time.
pub(crate) fn take() -> Spots {
    Spots(NOTED.with(RefCell::take))
}

impl Spots {
    /// The topmost at this cell, and how many rows below its top.
    pub(crate) fn at(&self, col: u16, row: u16) -> Option<(&Spot, usize)> {
        let at = Position::new(col, row);
        let (area, spot) = self.0.iter().rev().find(|(area, _)| area.contains(at))?;
        Some((spot, usize::from(row - area.y)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_last_one_noted_is_on_top() {
        take();
        note(Rect::new(0, 0, 10, 10), Spot::Side(0));
        note(Rect::new(2, 3, 4, 5), Spot::Rows { side: 1, first: 7 });
        note(Rect::new(0, 0, 0, 5), Spot::Side(1));
        let spots = take();
        assert_eq!(spots.at(0, 0), Some((&Spot::Side(0), 0)));
        let rows = Spot::Rows { side: 1, first: 7 };
        assert_eq!(spots.at(2, 3), Some((&rows, 0)));
        assert_eq!(spots.at(5, 7), Some((&rows, 4)));
        assert_eq!(spots.at(6, 7), Some((&Spot::Side(0), 7)));
        assert_eq!(spots.at(10, 0), None);
        assert_eq!(take().at(0, 0), None, "taken");
    }
}
