//! A drop onto a terminal that has no word for a paste: the console of
//! Windows gives the path as keys, all at once, and the first of them would
//! run commands. What begins like a path is held back until no more comes,
//! and then taken as a paste is elsewhere (`drop_glue`).

use super::*;
use crate::dropin::{self, Start};
use ratatui::crossterm::event::{Event, MouseEventKind};

/// Nothing came for this long: the text is whole. (A long one comes in
/// pieces, up to 50 ms apart.)
const QUIET: Duration = Duration::from_millis(150);

#[derive(Default)]
pub(super) struct Gathered {
    /// As they came, to be typed after all if it is no drop.
    keys: Vec<Event>,
    text: String,
    /// The first tick after the last key.
    since: Option<Instant>,
    /// The time is over: the loop looks once more for what is waiting, as
    /// hdir itself may have been slow.
    last_look: bool,
}

impl App {
    /// The paths of a drop are read or looked for: the loop looks often.
    pub(super) fn drop_is_awaited(&self) -> bool {
        self.drop_is_checked() || self.incoming.gathered.is_some()
    }

    /// Is `event`, new from the terminal, held back as a part of a path?
    /// `more`: it came with others.
    pub(super) fn gathers(&mut self, event: &Event, more: bool) -> bool {
        let going_on = self.incoming.gathered.is_some();
        let letter = match event {
            Event::Key(key)
                if key.kind != KeyEventKind::Release
                    && !matches!(key.code, KeyCode::Modifier(_)) =>
            {
                dropin::letter(key)
            }
            Event::Mouse(m) if going_on && matches!(m.kind, MouseEventKind::Down(_)) => None,
            _ => return false,
        };
        if !going_on && !letter.is_some_and(|c| more && self.burst && self.path_may_begin(c)) {
            return false;
        }
        self.note_input();
        let g = self.incoming.gathered.get_or_insert_default();
        g.keys.push(event.clone());
        g.since = None;
        g.last_look = false;
        let still = letter.is_some_and(|c| {
            g.text.push(c);
            g.text.len() <= dropin::MAX_TEXT && dropin::start_of(&g.text) != Start::Other
        });
        if !still && let Some(g) = self.incoming.gathered.take() {
            self.type_paste(g.keys);
        }
        true
    }

    /// Several keys at once on a file panel, the first of them `c`. Not in
    /// the middle of a paste: that is typed already.
    fn path_may_begin(&self, c: char) -> bool {
        self.incoming.bare
            && !self.paste_goes_on()
            && dropin::start_of(c.encode_utf8(&mut [0; 4])) != Start::Other
            && self.takes_drop()
            && !self.drop_is_checked()
    }

    /// Is the text whole? Then the paths are looked for, or the keys typed.
    pub(super) fn tick_gathered(&mut self) -> bool {
        let now = (self.mono)();
        let Some(g) = &mut self.incoming.gathered else {
            return false;
        };
        let since = *g.since.get_or_insert(now);
        if now.saturating_duration_since(since) < QUIET
            || !std::mem::replace(&mut g.last_look, true)
        {
            return false;
        }
        let Some(Gathered { keys, text, .. }) = self.incoming.gathered.take() else {
            return false;
        };
        let readings = dropin::readings(&text, true);
        if readings.is_empty() {
            self.type_paste(keys);
            return false;
        }
        self.a_paste_came();
        // (something has opened meanwhile)
        if !self.takes_drop() {
            self.status = Some(drop_glue::not_now());
            return true;
        }
        self.cancel_cd_on_click() | self.check_paths(readings, Some(keys))
    }
}
