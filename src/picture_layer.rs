//! Where a real picture goes over the half-block one (HDIR-183): what is
//! noted while a frame is drawn, and what that means for the terminal.

use std::cell::RefCell;
use std::sync::Arc;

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
    Replace(Rect, Shown),
}

/// What is placed now.
#[derive(Debug, Default)]
pub struct Layer {
    placed: Option<(Shown, Rect)>,
}

impl Layer {
    /// From what is placed to what is wanted on a screen of `screen`. A
    /// screen of another size was cleared: ratatui does that by itself.
    pub fn step(&mut self, wanted: Option<&Shown>, screen: Rect) -> Step {
        if self.placed.as_ref().is_some_and(|(_, on)| *on != screen) {
            self.placed = None;
        }
        let old = self.placed.as_ref().map(|(shown, _)| shown);
        if old == wanted {
            return Step::Nothing;
        }
        let area = old.map(|o| o.area);
        self.placed = wanted.map(|w| (w.clone(), screen));
        match (area, wanted) {
            (Some(old), Some(new)) => Step::Replace(old, new.clone()),
            (Some(old), None) => Step::Remove(old),
            (None, Some(new)) => Step::Place(new.clone()),
            (None, None) => Step::Nothing,
        }
    }

    /// The screen was cleared.
    pub fn forget(&mut self) {
        self.placed = None;
    }
}

#[cfg(test)]
#[path = "picture_layer_tests.rs"]
mod tests;
