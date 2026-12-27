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
    /// The computer's load in front of the key bar.
    Load,
    /// The same as this key. `of` tells the window it is in from others.
    Key { code: KeyCode, of: u64 },
    /// A button of a question.
    Button { index: usize, of: u64 },
    /// A row of a menu.
    Item { index: usize, of: u64 },
    /// A row of a list, `steps` presses of the arrow down from its cursor
    /// (up, when negative).
    Line { steps: i32 },
    /// Row `0` of a list in several boxes, whichever has the cursor.
    Pick(usize),
    /// What the arrows move in; the wheel turns it.
    Turns,
    /// What stands beside the files (the log, the monitor or the shell).
    Beside,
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

/// What is drawn next has the keys: nothing else on the screen is pressed.
pub(crate) fn note_modal() {
    note(Rect::new(0, 0, u16::MAX, u16::MAX), Spot::Wall);
}

/// `count` rows of `area`, below its first `above`.
pub(crate) fn rows(area: Rect, above: usize, count: usize) -> Rect {
    let above = above.min(area.height.into()) as u16;
    Rect {
        y: area.y + above,
        height: count.min(usize::from(area.height - above)) as u16,
        ..area
    }
}

/// The rows of a list, one below the other from the top of `area`: entry
/// `first` and what follows it, of `len` with the cursor on `cursor`.
pub(crate) fn note_lines(area: Rect, first: usize, cursor: usize, len: usize) {
    note_stops(area, first, cursor, len, |_| true);
}

/// As [`note_lines`], where the cursor passes over what does not `stop` it.
pub(crate) fn note_stops(
    area: Rect,
    first: usize,
    cursor: usize,
    len: usize,
    stop: impl Fn(usize) -> bool,
) {
    note(area, Spot::Turns);
    let stops = |rows: std::ops::Range<usize>| rows.filter(|i| stop(*i)).count() as i32;
    for (y, i) in (area.y..area.bottom()).zip(first..len) {
        if stop(i) {
            // (the cursor itself may be on a heading)
            let steps = match i <= cursor {
                true => -stops(i..cursor),
                false => stops(cursor + 1..i + 1),
            };
            note_line(area, y, steps);
        }
    }
}

/// Row `y` of the list in `area`.
pub(crate) fn note_line(area: Rect, y: u16, steps: i32) {
    let row = Rect {
        y,
        height: 1,
        ..area
    };
    note(row.intersection(area), Spot::Line { steps });
}

/// The row of entry `index` of panel `side`, as it is drawn in this picture.
pub(crate) fn row_of(side: usize, index: usize) -> Option<Rect> {
    NOTED.with(|n| {
        let noted = n.borrow();
        let mut lists = noted.iter().rev().filter_map(|(area, spot)| match spot {
            Spot::Rows { side: s, first } if *s == side => Some((*area, *first)),
            _ => None,
        });
        let (area, first) = lists.next()?;
        let row = rows(area, index.checked_sub(first)?, 1);
        (!row.is_empty()).then_some(row)
    })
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
        // (the row of a list is the same one wherever the cursor is)
        let same = |a: &Spot, b: &Spot| match (a, b) {
            (Spot::Line { .. }, Spot::Line { .. }) => true,
            _ => a == b,
        };
        for (area, spot, since) in &mut self.0 {
            let old = (before.0.iter()).find(|(a, s, _)| a == area && same(s, spot));
            *since = Some(old.and_then(|o| o.2).unwrap_or(now));
        }
        self
    }

    /// The topmost at this cell, and how many rows below its top.
    pub(crate) fn at(&self, col: u16, row: u16) -> Option<(&Spot, usize)> {
        let (area, spot, _) = self.top(col, row)?;
        Some((spot, usize::from(row - area.y)))
    }

    /// Is this cell in what stands beside the files, with nothing over it?
    pub(crate) fn beside(&self, col: u16, row: u16) -> bool {
        let at = Position::new(col, row);
        let mut here = self.0.iter().rev().filter(|(area, ..)| area.contains(at));
        let found = here.find(|(_, spot, _)| matches!(spot, Spot::Beside | Spot::Wall));
        found.is_some_and(|(_, spot, _)| *spot == Spot::Beside)
    }

    /// Has the topmost there been on the screen for a while?
    pub(crate) fn settled(&self, col: u16, row: u16, now: Instant) -> bool {
        self.top(col, row)
            .and_then(|top| top.2)
            .is_some_and(|since| now.saturating_duration_since(since) >= FRESH)
    }

    /// The rows of lists that can be pressed.
    #[cfg(test)]
    pub(crate) fn lines(&self) -> Vec<Rect> {
        let line = |s: &Spot| matches!(s, Spot::Line { .. } | Spot::Pick(_));
        let shown = |r: &Rect| self.at(r.x, r.y).is_some_and(|(s, _)| line(s));
        let all = self.0.iter().filter(|(_, s, _)| line(s));
        all.map(|(r, ..)| *r).filter(shown).collect()
    }

    /// The place whose text a cell belongs to. `None`: what is there is
    /// pressed, or it is outside the window that has the keys.
    pub(crate) fn place(&self, col: u16, row: u16) -> Option<Rect> {
        let at = Position::new(col, row);
        let mut here = self.0.iter().rev().filter(|(area, ..)| area.contains(at));
        // (a row of a list: the list)
        let (area, spot, _) =
            here.find(|(_, s, _)| !matches!(s, Spot::Line { .. } | Spot::Pick(_)))?;
        let pressed = matches!(
            spot,
            Spot::Bar(_) | Spot::Key { .. } | Spot::Button { .. } | Spot::Item { .. }
        );
        (!pressed && area.width < u16::MAX).then_some(*area)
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

    #[test]
    fn the_rows_of_a_list_know_how_far_the_cursor_is() {
        let steps = |first, cursor, stop: fn(usize) -> bool| {
            take();
            note_stops(Rect::new(0, 2, 10, 4), first, cursor, 9, stop);
            let spots = take();
            let step = |y| match spots.at(0, y) {
                Some((Spot::Line { steps }, _)) => Some(*steps),
                _ => None,
            };
            [step(2), step(3), step(4), step(5)]
        };
        let all = |_| true;
        assert_eq!(steps(0, 0, all), [Some(0), Some(1), Some(2), Some(3)]);
        assert_eq!(steps(3, 5, all), [Some(-2), Some(-1), Some(0), Some(1)]);
        // the list ends before its place does
        assert_eq!(steps(7, 8, all), [Some(-1), Some(0), None, None]);
        // looked at without the cursor
        assert_eq!(steps(3, 1, all), [Some(2), Some(3), Some(4), Some(5)]);
        assert_eq!(steps(0, 6, all), [Some(-6), Some(-5), Some(-4), Some(-3)]);
        // a heading is passed over
        let odd = |i| i % 2 == 1;
        assert_eq!(steps(2, 5, odd), [None, Some(-1), None, Some(0)]);
        assert_eq!(steps(4, 1, odd), [None, Some(2), None, Some(3)]);
        // the cursor on one: either way the next row is one arrow away
        assert_eq!(steps(2, 4, odd), [None, Some(-1), None, Some(1)]);
        assert_eq!(steps(4, 2, odd), [None, Some(2), None, Some(3)]);
    }
}
