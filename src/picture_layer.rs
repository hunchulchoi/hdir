//! Where a real picture goes over the half-block one (HDIR-183): what is
//! noted while a frame is drawn, and what that means for the terminal.

use std::cell::RefCell;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ratatui::buffer::{Buffer, Cell};
use ratatui::layout::Rect;
use ratatui::style::Color;

use crate::picture::Picture;

/// A half-block picture that is whole on the finished frame.
#[derive(Debug, Clone)]
pub struct Shown {
    /// The cells of the fitted picture.
    pub area: Rect,
    pub picture: Arc<Picture>,
    /// What shows where the picture is clear or does not reach.
    pub background: Color,
    /// Those cells as they were drawn, row by row.
    pub cells: Vec<Cell>,
}

impl PartialEq for Shown {
    fn eq(&self, other: &Shown) -> bool {
        self.area == other.area
            && Arc::ptr_eq(&self.picture, &other.picture)
            && self.background == other.background
            && self.cells == other.cells
    }
}

thread_local! {
    /// The size of a cell, and what was noted, of the frame being drawn on
    /// this thread.
    static FRAME: RefCell<((u32, u32), Vec<Shown>)> = const { RefCell::new(((1, 2), Vec::new())) };
}

/// Start a frame; `cell` is the size of a cell, width and height.
pub fn begin(cell: (u32, u32)) {
    FRAME.with(|f| *f.borrow_mut() = (cell, Vec::new()));
}

/// The size of a cell in the frame being drawn.
pub fn cell() -> (u32, u32) {
    FRAME.with(|f| f.borrow().0)
}

/// A picture was drawn at `area` of `buffer`.
pub fn note(area: Rect, picture: &Arc<Picture>, background: Color, buffer: &Buffer) {
    let area = area.intersection(buffer.area);
    if area.is_empty() {
        return;
    }
    let shown = Shown {
        area,
        picture: Arc::clone(picture),
        background,
        cells: area.positions().map(|p| buffer[p].clone()).collect(),
    };
    FRAME.with(|f| f.borrow_mut().1.push(shown));
}

/// End the frame: the last noted picture that nothing was drawn over.
pub fn finish(buffer: &Buffer) -> Option<Shown> {
    let noted = FRAME.with(|f| std::mem::take(&mut f.borrow_mut().1));
    noted.into_iter().rev().find(|s| {
        let mut cells = s.cells.iter();
        s.area.positions().all(|p| buffer.cell(p) == cells.next())
    })
}

/// What to do about the terminal's picture.
#[derive(Debug, Clone, PartialEq)]
pub enum Step {
    Nothing,
    Remove(Rect),
    Place(Shown),
    /// The screen the picture was placed on is gone (another size).
    Cleared,
}

/// A picture is placed once it has been wanted this long.
pub const SETTLE: Duration = Duration::from_millis(150);

/// How long the input may be waited for: `look`, or up to `due`.
pub fn wait_for(look: Duration, due: Option<Instant>, now: Instant) -> Duration {
    due.map_or(look, |at| look.min(at.saturating_duration_since(now)))
}

/// What is placed now, and what waits to be.
#[derive(Debug, Default)]
pub struct Layer {
    placed: Option<(Shown, Rect)>,
    /// Wanted on a screen of that size since then.
    waiting: Option<(Shown, Rect, Instant)>,
}

impl Layer {
    /// From what is placed to what is wanted at `now` on a screen of
    /// `screen`. What is no longer wanted goes at once; what is wanted is
    /// placed once it has been for [`SETTLE`], so that pictures passed by
    /// are never written. A screen of another size was cleared by ratatui,
    /// and what was placed on it is told as [`Step::Cleared`].
    pub fn step(&mut self, wanted: Option<&Shown>, screen: Rect, now: Instant) -> Step {
        let cleared = self.placed.as_ref().is_some_and(|(_, on)| *on != screen);
        if cleared {
            self.placed = None;
        }
        if !cleared && self.placed.as_ref().map(|(shown, _)| shown) == wanted {
            self.waiting = None;
            return Step::Nothing;
        }
        let gone = self.placed.take().map(|(shown, _)| shown.area);
        match wanted {
            None => self.waiting = None,
            Some(w) => {
                let same = self.waiting.as_ref();
                if !same.is_some_and(|(shown, on, _)| shown == w && *on == screen) {
                    self.waiting = Some((w.clone(), screen, now));
                }
            }
        }
        match gone {
            Some(area) => Step::Remove(area),
            None if cleared => Step::Cleared,
            None => self.ripen(now, screen),
        }
    }

    /// What has been wanted long enough by `now`, on a screen that is still
    /// of size `screen`. One that waited for another size is given up: the
    /// frame of this size says where it goes.
    pub fn ripen(&mut self, now: Instant, screen: Rect) -> Step {
        if self.due().is_none_or(|at| now < at) {
            return Step::Nothing;
        }
        match self.waiting.take() {
            Some((shown, on, _)) if on == screen => {
                self.placed = Some((shown.clone(), screen));
                Step::Place(shown)
            }
            _ => Step::Nothing,
        }
    }

    /// When the picture that waits is to be placed.
    pub fn due(&self) -> Option<Instant> {
        self.waiting.as_ref().map(|(_, _, since)| *since + SETTLE)
    }

    /// The screen was cleared.
    pub fn forget(&mut self) {
        self.placed = None;
        self.waiting = None;
    }
}

#[cfg(test)]
#[path = "picture_layer_tests.rs"]
mod tests;
