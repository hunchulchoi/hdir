//! What is where on the screen, for the mouse (docs/mouse.md). The code that
//! draws a thing notes its place; so the two cannot differ. What is noted
//! later lies on top.

use ratatui::crossterm::event::KeyCode;
use ratatui::layout::{Position, Rect};
use std::cell::RefCell;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::time::{Duration, Instant};

/// What comes up under the pointer cannot be pressed for this long: the press
/// may have been meant for what was there before.
pub(crate) const FRESH: Duration = Duration::from_millis(500);

/// A thing that can be pressed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Spot {
    /// The list of a panel; its first row shows entry `first`.
    Rows { side: usize, first: usize },
    /// Something else of a panel.
    Side(usize),
    /// A slot of the key bar: the key as it is written there.
    Bar(String),
    /// The same as this key. `of` tells the window it is in from others.
    Key { code: KeyCode, of: u64 },
    /// A button of a question.
    Button { index: usize, of: u64 },
    /// A row of a menu.
    Item { index: usize, of: u64 },
    /// Nothing to press, and nothing below it either.
    Wall,
}

/// For `of`: what makes a window another one than that before it.
pub(crate) fn name_of(window: impl Hash) -> u64 {
    let mut hasher = DefaultHasher::new();
    window.hash(&mut hasher);
    hasher.finish()
}

/// The places of one picture, and since when each is there.
#[derive(Debug, Default)]
pub(crate) struct Spots(Vec<(Rect, Spot, Option<Instant>)>);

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
    let noted = NOTED.with(RefCell::take);
    Spots(noted.into_iter().map(|(r, s)| (r, s, None)).collect())
}

impl Spots {
    /// These come after `before`, `now`: what was there already is as old as
    /// it was.
    pub(crate) fn following(mut self, before: &Spots, now: Instant) -> Spots {
        for (area, spot, since) in &mut self.0 {
            let old = before.0.iter().find(|(a, s, _)| (a, s) == (area, spot));
            *since = Some(old.and_then(|o| o.2).unwrap_or(now));
        }
        self
    }

    /// The topmost at this cell, and how many rows below its top.
    pub(crate) fn at(&self, col: u16, row: u16) -> Option<(&Spot, usize)> {
        let (area, spot, _) = self.top(col, row)?;
        Some((spot, usize::from(row - area.y)))
    }

    /// Has the topmost there been on the screen for a while?
    pub(crate) fn settled(&self, col: u16, row: u16, now: Instant) -> bool {
        self.top(col, row)
            .and_then(|top| top.2)
            .is_some_and(|since| now.saturating_duration_since(since) >= FRESH)
    }

    fn top(&self, col: u16, row: u16) -> Option<&(Rect, Spot, Option<Instant>)> {
        let at = Position::new(col, row);
        self.0.iter().rev().find(|(area, ..)| area.contains(at))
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
