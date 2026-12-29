//! Which keys are part of a pasted text (HDIR-484). A terminal gives such a
//! text as keys: on Windows always, elsewhere while a question is open. A
//! `y` or an Enter in it is no answer.

use super::*;
use ratatui::crossterm::event::{Event, MouseEventKind};

/// A key this soon after one of a paste is a part of it: a burst ends after
/// some keys, and Windows gives a long text in waves up to 50 ms apart.
pub(super) const TAIL: Duration = Duration::from_millis(100);

#[derive(Default)]
pub(super) struct Pasted {
    /// The key being handled is part of a paste.
    now: bool,
    /// So is one that comes before this.
    until: Option<Instant>,
    /// A text field was open before that key.
    field: bool,
    /// It took an Enter of the paste: one that is open now is another.
    sent: bool,
    /// The paste itself opened the field that is open.
    opened: bool,
    /// One of its keys was refused.
    refused: bool,
}

impl Pasted {
    /// An Enter for the field that the same paste has opened: nobody has seen
    /// it yet. One that was open before takes the Enter of a paste.
    pub(super) fn refuses_enter(&mut self, pasted: bool) -> bool {
        self.sent |= pasted && !self.opened;
        pasted && self.opened
    }
}

/// Said when such a key would have answered a question.
pub(super) fn came_together() -> String {
    crate::i18n::t(
        "글자가 한꺼번에 들어와 답으로 보지 않음 · 다시 누르세요",
        "Key ignored: it came together with others · press it again",
    )
    .into()
}

/// Would `result` answer the question with what nothing but the key stands
/// for? (Also with its Cancel button: the question stays for the user.)
pub(super) fn answers_at_once(dialog: &Dialog, result: &DialogResult) -> bool {
    match dialog {
        Dialog::Confirm { .. } => *result == DialogResult::Confirmed,
        Dialog::Choice { .. } => matches!(result, DialogResult::Chosen(_)),
        _ => false,
    }
}

/// The highlighted button of a question.
pub(super) fn button(dialog: &Dialog) -> Option<usize> {
    match dialog {
        Dialog::Choice { selected, .. } => Some(*selected),
        _ => None,
    }
}

/// A Tab or a `y` of a paste leaves the button that was highlighted (`before`)
/// for the Enter that comes later. (Other letters only go to Cancel; an arrow
/// is in no text.)
pub(super) fn keep_button(dialog: &mut Dialog, before: Option<usize>, key: &KeyEvent) {
    if let (Dialog::Choice { selected, .. }, Some(before)) = (dialog, before)
        && matches!(key.code, KeyCode::Char('y' | 'Y') | KeyCode::Tab)
    {
        *selected = before;
    }
}

impl App {
    /// `event` is handled next.
    pub(super) fn note_pasted(&mut self, event: &Event) {
        match event {
            Event::Key(key)
                if key.kind != KeyEventKind::Release
                    && !matches!(key.code, KeyCode::Modifier(_)) =>
            {
                self.pasted.now = self.burst || self.paste_goes_on();
                if self.pasted.now {
                    self.pasted.field = self.field_is_open();
                    self.pasted.sent = false;
                } else {
                    self.pasted.opened = false;
                    self.pasted.refused = false;
                }
            }
            // (a hand on the mouse: the paste is over)
            Event::Mouse(m) if matches!(m.kind, MouseEventKind::Down(_)) => {
                self.pasted = Pasted::default();
            }
            _ => {}
        }
    }

    /// `keys` came as a paste and are no drop: the loop feeds them back.
    pub(super) fn type_paste(&mut self, keys: Vec<Event>) {
        self.a_paste_came();
        self.incoming.replay.extend(keys);
    }

    /// What comes right after is still of it.
    pub(super) fn a_paste_came(&mut self) {
        self.pasted.until = Some((self.mono)() + TAIL);
    }

    /// A key now belongs to a paste that has begun.
    pub(super) fn paste_goes_on(&self) -> bool {
        (self.pasted.until).is_some_and(|until| (self.mono)() < until)
    }

    pub(super) fn event_is_over(&mut self) {
        let another = !self.pasted.field || self.pasted.sent;
        if self.pasted.now && another && self.field_is_open() {
            self.pasted.opened = true;
        }
        if std::mem::take(&mut self.pasted.now) {
            // a later key of the paste does not take the word away
            let told = self.status.as_deref() == Some(came_together().as_str());
            if self.pasted.refused && self.status.is_none() {
                self.status = Some(came_together());
            }
            self.pasted.refused |= told;
            self.pasted.until = Some((self.mono)() + TAIL);
        }
    }

    /// The screen was drawn in `took`: nothing was read meanwhile, and the
    /// rest of a paste may have come.
    pub fn drawing_took(&mut self, took: Duration) {
        if let Some(until) = &mut self.pasted.until {
            *until += took;
        }
        if let Some(chosen) = &mut self.theme_chosen {
            *chosen += took;
        }
    }

    /// The command line, a question for a text, or the window for many names.
    fn field_is_open(&self) -> bool {
        self.cmdline.is_some()
            || self.rename.is_some()
            || matches!(self.dialog, Some((Dialog::Input { .. }, _)))
    }

    /// [`Pasted::refuses_enter`] for the key being handled, and it is said.
    pub(super) fn enter_is_not_for_field(&mut self) -> bool {
        let pasted = self.key_is_pasted();
        let refused = self.pasted.refuses_enter(pasted);
        if refused {
            self.status = Some(came_together());
        }
        refused
    }

    /// For what a key does at once and without a question: undo, quit, start
    /// a program. A pasted one does not, and it is said. (What is left of the
    /// paste would be typed into that program.)
    pub(super) fn pasted_key_refused(&mut self) -> bool {
        let refused = self.key_is_pasted();
        if refused {
            self.status = Some(came_together());
        }
        refused
    }

    /// The key being handled was not pressed by itself.
    pub(super) fn key_is_pasted(&self) -> bool {
        self.burst || self.pasted.now
    }
}
