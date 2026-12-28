//! Which keys are part of a pasted text (HDIR-484). A terminal gives such a
//! text as keys: on Windows always, elsewhere while a question is open. A
//! `y` or an Enter in it is no answer.

use super::*;
use ratatui::crossterm::event::{Event, MouseEventKind};

/// A key this soon after one of a paste is a part of it: a burst ends after
/// some keys, and Windows gives a long text in waves up to 50 ms apart.
const TAIL: Duration = Duration::from_millis(100);

#[derive(Default)]
pub(super) struct Pasted {
    /// The key being handled is part of a paste.
    now: bool,
    /// So is one that comes before this.
    until: Option<Instant>,
}

/// Said when such a key would have answered a question.
pub(super) fn came_together() -> String {
    crate::i18n::t(
        "글자가 한꺼번에 들어와 답으로 보지 않음 · 다시 누르세요",
        "Key ignored: it came together with others · press it again",
    )
    .into()
}

/// Would `result` be a yes that nothing but the key stands for? A red or
/// guarded question has its own wait, and its Cancel may be taken.
pub(super) fn answers_at_once(dialog: &Dialog, result: &DialogResult) -> bool {
    match dialog {
        Dialog::Confirm { .. } => *result == DialogResult::Confirmed,
        Dialog::Choice {
            danger: false,
            y_only: false,
            only_y: false,
            guarded: None,
            ..
        } => matches!(result, DialogResult::Chosen(_)),
        _ => false,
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
                let now = (self.mono)();
                self.pasted.now = self.burst || self.pasted.until.is_some_and(|until| now < until);
                if self.pasted.now {
                    self.pasted.until = Some(now + TAIL);
                }
            }
            // (a hand on the mouse: the paste is over)
            Event::Mouse(m) if matches!(m.kind, MouseEventKind::Down(_)) => {
                self.pasted = Pasted::default();
            }
            _ => {}
        }
    }

    /// `text` came as a paste: its keys, for the loop to feed back.
    pub(super) fn keys_of_paste(&mut self, text: &str) -> Vec<Event> {
        self.pasted.until = Some((self.mono)() + TAIL);
        crate::dropin::keys(text)
    }

    pub(super) fn event_is_over(&mut self) {
        self.pasted.now = false;
    }

    /// The key being handled was not pressed by itself.
    pub(super) fn key_is_pasted(&self) -> bool {
        self.burst || self.pasted.now
    }
}
