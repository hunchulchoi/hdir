//! What a press or a turn of the mouse does (docs/mouse.md). Only the window
//! version sends them: a terminal keeps its mouse to itself.

use super::*;
use crate::spots::{Spot, Spots};
use ratatui::crossterm::event::MouseButton;

/// Two presses within this are one double click.
const TWICE: Duration = Duration::from_millis(400);

#[derive(Default)]
pub(super) struct Mouse {
    /// Of the last picture.
    pub(super) spots: Spots,
    /// The last press, unless it was the second of two.
    pressed: Option<Pressed>,
}

/// Which entry of which panel was pressed, and when.
#[derive(PartialEq)]
struct Pressed {
    at: Instant,
    side: usize,
    entry: OsString,
}

impl App {
    /// Returns true when the screen changes.
    pub(super) fn mouse(&mut self, event: MouseEvent) -> bool {
        let before = self.mouse.pressed.take();
        if matches!(event.kind, MouseEventKind::Down(_)) && self.splash.take().is_some() {
            return true;
        }
        let left = event.kind == MouseEventKind::Down(MouseButton::Left);
        let now = (self.mono)();
        let settled = || self.mouse.spots.settled(event.column, event.row, now);
        let (side, index) = match self.mouse.spots.at(event.column, event.row) {
            Some((Spot::Rows { side, first }, row)) => (*side, Some(first + row)),
            Some((Spot::Side(side), _)) => (*side, None),
            Some((Spot::Bar(text), _)) if left && self.files_take_presses() => {
                // (after a tapped Ctrl or Alt the bar shows what goes with it)
                let held = event.modifiers | self.hints.bar_mods();
                let Some(key) = crate::key_hints::bar_key(text, held) else {
                    return false;
                };
                self.press_key(key);
                return true;
            }
            // (another window may have come since the picture was drawn)
            Some((&Spot::Key { code, of }, _)) if left && settled() => {
                let there = if self.fail_box_visible() {
                    self.fail_box.id() == Some(of)
                } else if let Some((dialog, _)) = &self.dialog {
                    dialog.id() == of
                } else {
                    self.leader.is_some()
                };
                if there {
                    self.press_key(KeyEvent::from(code));
                }
                return there;
            }
            Some((Spot::Button { .. }, _)) => {
                let Some((index, of)) = self.button_pressed(&event) else {
                    return false;
                };
                let before = (self.dialog.as_mut()).and_then(|(d, _)| d.choose(index, of));
                let Some(before) = before else {
                    return false;
                };
                self.press_key(KeyEvent::from(KeyCode::Enter));
                if let Some((dialog, _)) = &mut self.dialog {
                    dialog.refused(before, of);
                }
                return true;
            }
            Some((&Spot::Item { index, of }, _)) if left && settled() => {
                let open = self.menu.as_mut().map(|m| &mut m.menu);
                let Some(menu) = open.filter(|m| crate::spots::name_of(&m.title) == of) else {
                    return false;
                };
                menu.cursor = index;
                self.press_key(KeyEvent::from(KeyCode::Enter));
                return true;
            }
            _ => return false,
        };
        if !self.files_take_presses() {
            return false;
        }
        let selects = match event.kind {
            MouseEventKind::ScrollUp => return index.is_some() && self.roll(side, false),
            MouseEventKind::ScrollDown => return index.is_some() && self.roll(side, true),
            MouseEventKind::Down(MouseButton::Left) => {
                event.modifiers.contains(KeyModifiers::CONTROL)
            }
            MouseEventKind::Down(MouseButton::Right) => true,
            _ => return false,
        };
        self.focus_panel(side);
        let entry = index.and_then(|index| Some((index, self.entry_id(side, index)?)));
        if let Some((index, entry)) = entry {
            *self.list_place(side).0 = index;
            self.status = None;
            if selects {
                self.select_pressed(side, entry);
            } else {
                let at = now;
                let twice = before.is_some_and(|b| {
                    (b.side, &b.entry) == (side, &entry)
                        && at.saturating_duration_since(b.at) <= TWICE
                });
                if twice {
                    self.handle_key(KeyEvent::from(KeyCode::Enter));
                    return true;
                }
                self.mouse.pressed = Some(Pressed { at, side, entry });
            }
        }
        // as after a key
        self.sync_filter();
        self.sync_leader();
        true
    }

    /// What was pressed is `key`. The picture is of the time before it: what
    /// comes now is new, also where it looks the same.
    fn press_key(&mut self, key: KeyEvent) {
        self.forget_places();
        self.handle_key(key);
    }

    /// Nothing can be pressed until the next picture, and then all of it is new.
    pub(super) fn forget_places(&mut self) {
        self.mouse.spots = Spots::default();
    }

    /// The button of a question that was pressed, and which question's.
    pub(super) fn button_pressed(&self, event: &MouseEvent) -> Option<(usize, u64)> {
        let (col, row) = (event.column, event.row);
        let left = event.kind == MouseEventKind::Down(MouseButton::Left);
        match self.mouse.spots.at(col, row) {
            Some((&Spot::Button { index, of }, _))
                if left && self.mouse.spots.settled(col, row, (self.mono)()) =>
            {
                Some((index, of))
            }
            _ => None,
        }
    }

    /// Do the panels have the keys? Then a press is for them too.
    fn files_take_presses(&self) -> bool {
        self.hint_context()
            .is_some_and(|c| matches!(c, Context::Panel | Context::Trash))
            && self.leader.is_none()
            && !self.jobwin.is_open()
            && !self.quit_block.is_open()
            && !self.fail_box_visible()
    }

    /// The cursor, the first row shown and the number of the entries.
    fn list_place(&mut self, side: usize) -> (&mut usize, &mut usize, usize) {
        match self.trash_views[side].as_mut() {
            Some(v) => (&mut v.cursor, &mut v.scroll, v.entries.len()),
            None => {
                let p = &mut self.panels[side];
                (&mut p.cursor, &mut p.scroll, p.entries.len())
            }
        }
    }

    /// What tells entry `index` from the others.
    fn entry_id(&self, side: usize, index: usize) -> Option<OsString> {
        match &self.trash_views[side] {
            Some(v) => Some(v.entries.get(index)?.id().to_os_string()),
            None => Some(self.panels[side].entries.get(index)?.os_name.clone()),
        }
    }

    /// The list moves a row; the cursor only as it would leave the screen.
    fn roll(&mut self, side: usize, down: bool) -> bool {
        let rows = self.page_height;
        let (cursor, scroll, len) = self.list_place(side);
        let was = *scroll;
        *scroll = match down {
            true => (was + 1).min(len.saturating_sub(rows)).max(was),
            false => was.saturating_sub(1),
        };
        *cursor = (*cursor).clamp(*scroll, *scroll + rows - 1);
        *scroll != was
    }

    fn select_pressed(&mut self, side: usize, entry: OsString) {
        let selected = match self.trash_views[side].as_mut() {
            Some(v) => &mut v.selected,
            None => {
                let p = &mut self.panels[side];
                if p.current().is_none_or(|e| e.kind == EntryKind::Parent) {
                    return;
                }
                &mut p.selected
            }
        };
        if !selected.remove(&entry) {
            selected.insert(entry);
        }
    }
}
