//! Characters no key stands for. The console of Windows gives a pasted `–` or
//! `✔` as if it was typed with Alt and the number pad: the character comes
//! with the release of Alt, which is never pressed as far as crossterm tells,
//! and releases type nothing. (Letters of other languages come as keys, and
//! what is outside the first 65536 characters is put together by crossterm.)

use ratatui::crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

#[derive(Debug, Default)]
pub struct AltCodes {
    /// Characters pressed and not let go yet.
    down: Vec<char>,
}

impl AltCodes {
    /// `event` as it is to be handled: such a release is a press.
    pub fn read(&mut self, event: Event) -> Event {
        let key = match &event {
            Event::Key(key) => key,
            // (what is let go elsewhere is not told)
            Event::FocusGained | Event::FocusLost => {
                self.forget();
                return event;
            }
            _ => return event,
        };
        let KeyCode::Char(c) = key.code else {
            return event;
        };
        // (pressed only, never let go)
        if u32::from(c) > 0xffff {
            return event;
        }
        let at = self.down.iter().position(|&d| d == c);
        if key.kind != KeyEventKind::Release {
            if at.is_none() {
                self.down.push(c);
            }
            return event;
        }
        // (Shift let go first: another character than was pressed)
        if let Some(at) = at.or_else(|| self.down.len().checked_sub(1)) {
            self.down.remove(at);
            return event;
        }
        // (as measured: of the letters only `Ⓐ` to `ⓩ` come this way)
        let letter = c.is_alphabetic() && !('Ⓐ'..='ⓩ').contains(&c);
        if c.is_ascii() || letter || !key.modifiers.is_empty() {
            return event;
        }
        Event::Key(KeyEvent::new(key.code, KeyModifiers::NONE))
    }

    /// Another program had the terminal: it saw the keys let go.
    pub fn forget(&mut self) {
        self.down.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(c: char, kind: KeyEventKind) -> Event {
        Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char(c),
            KeyModifiers::NONE,
            kind,
        ))
    }

    /// The characters that act, of keys pressed (`+x`) and let go (`-x`).
    fn acts(keys: &str) -> String {
        let mut codes = AltCodes::default();
        let keys: Vec<char> = keys.chars().collect();
        let read = keys.chunks(2).map(|k| match k[0] {
            '+' => codes.read(key(k[1], KeyEventKind::Press)),
            _ => codes.read(key(k[1], KeyEventKind::Release)),
        });
        read.filter_map(|e| match e {
            Event::Key(k) if k.kind == KeyEventKind::Press => k.code.as_char(),
            _ => None,
        })
        .collect()
    }

    #[test]
    fn a_character_that_is_only_let_go_was_typed() {
        // as measured: `a–b`, `c😀d`, `✔` with its selector
        assert_eq!(acts("+a-a-–+b-b"), "a–b");
        assert_eq!(acts("+c-c+😀-–+d-d"), "c😀–d");
        assert_eq!(acts("-✔-\u{fe0f}-①-Ⓐ"), "✔\u{fe0f}①Ⓐ");
    }

    #[test]
    fn a_key_let_go_types_nothing() {
        assert_eq!(acts("+a-a-b+한-한-한"), "a한");
        assert_eq!(acts("+§-§+§+§-§"), "§§§");
        // Shift went first, and with another key between
        assert_eq!(acts("+½-§"), "½");
        assert_eq!(acts("+§+x-§-x-–"), "§x–");
        let mut codes = AltCodes::default();
        let shifted = Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char('°'),
            KeyModifiers::SHIFT,
            KeyEventKind::Release,
        ));
        assert_eq!(codes.read(shifted.clone()), shifted);
    }

    #[test]
    fn a_key_let_go_in_another_window_hides_no_symbol() {
        let mut codes = AltCodes::default();
        codes.read(key('e', KeyEventKind::Press));
        codes.read(Event::FocusLost);
        let typed = codes.read(key('–', KeyEventKind::Release));
        assert_eq!(typed, key('–', KeyEventKind::Press));
    }
}
