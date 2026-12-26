//! Window key input to crossterm events, as pure functions.
//!
//! The window code describes a key with the own types below (winit types stay
//! out of here); [`key_events`] turns that into what [`crate::app::App`]
//! already understands.

use ratatui::crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, ModifierKeyCode,
};

/// What the window reported for a key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyState {
    Pressed,
    /// Auto-repeat while the key is held.
    Repeat,
    Released,
}

/// The logical key, independent of the windowing library.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GuiKey {
    /// Typed text (a space is `" "`). Usually one char, but a composed or
    /// dead-key result can be longer.
    Text(String),
    Enter,
    Escape,
    Tab,
    Backspace,
    Delete,
    Insert,
    Home,
    End,
    PageUp,
    PageDown,
    Up,
    Down,
    Left,
    Right,
    F(u8),
    /// Anything hdir has no use for (modifier keys alone, media keys, ...).
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct GuiMods {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
}

impl GuiMods {
    pub(super) fn to_crossterm(self) -> KeyModifiers {
        let mut m = KeyModifiers::NONE;
        m.set(KeyModifiers::CONTROL, self.ctrl);
        m.set(KeyModifiers::ALT, self.alt);
        m.set(KeyModifiers::SHIFT, self.shift);
        m
    }
}

fn press(code: KeyCode, mods: KeyModifiers) -> Event {
    Event::Key(KeyEvent::new_with_kind(code, mods, KeyEventKind::Press))
}

/// The crossterm key events for one window key event. Releases give none
/// (hdir ignores them); a held key gives `Repeat` events, which hdir handles
/// like presses except where holding a key must not count as an answer.
pub fn key_events(key: &GuiKey, mods: GuiMods, state: KeyState) -> Vec<Event> {
    if state == KeyState::Released {
        return Vec::new();
    }
    let m = mods.to_crossterm();
    let kind = if state == KeyState::Repeat {
        KeyEventKind::Repeat
    } else {
        KeyEventKind::Press
    };
    let event = |code| Event::Key(KeyEvent::new_with_kind(code, m, kind));
    let code = match key {
        GuiKey::Text(text) => {
            return text
                .chars()
                .filter_map(|c| text_char(c, mods.ctrl))
                .map(|c| event(KeyCode::Char(c)))
                .collect();
        }
        GuiKey::Enter => KeyCode::Enter,
        GuiKey::Escape => KeyCode::Esc,
        GuiKey::Tab if mods.shift => KeyCode::BackTab,
        GuiKey::Tab => KeyCode::Tab,
        GuiKey::Backspace => KeyCode::Backspace,
        GuiKey::Delete => KeyCode::Delete,
        GuiKey::Insert => KeyCode::Insert,
        GuiKey::Home => KeyCode::Home,
        GuiKey::End => KeyCode::End,
        GuiKey::PageUp => KeyCode::PageUp,
        GuiKey::PageDown => KeyCode::PageDown,
        GuiKey::Up => KeyCode::Up,
        GuiKey::Down => KeyCode::Down,
        GuiKey::Left => KeyCode::Left,
        GuiKey::Right => KeyCode::Right,
        GuiKey::F(n @ 1..=24) => KeyCode::F(*n),
        GuiKey::F(_) | GuiKey::Other => return Vec::new(),
    };
    vec![event(code)]
}

/// The events for Alt or Ctrl going down or up between two modifier states:
/// the window reports them as a state, the app wants them as keys (the key
/// list of a held modifier). Shift has no list but the function-key bar follows it; which side is unknown.
pub fn modifier_events(old: GuiMods, new: GuiMods) -> Vec<Event> {
    let now = new.to_crossterm();
    let key = |code, down| {
        let kind = if down {
            KeyEventKind::Press
        } else {
            KeyEventKind::Release
        };
        Event::Key(KeyEvent::new_with_kind(KeyCode::Modifier(code), now, kind))
    };
    let mut out = Vec::new();
    if old.shift != new.shift {
        out.push(key(ModifierKeyCode::LeftShift, new.shift));
    }
    if old.alt != new.alt {
        out.push(key(ModifierKeyCode::LeftAlt, new.alt));
    }
    if old.ctrl != new.ctrl {
        out.push(key(ModifierKeyCode::LeftControl, new.ctrl));
    }
    out
}

/// Is this a modifier key being let go?
pub fn is_modifier_release(ev: &Event) -> bool {
    matches!(
        ev,
        Event::Key(k) if matches!(k.code, KeyCode::Modifier(_)) && k.kind == KeyEventKind::Release
    )
}

/// The char a typed character stands for. With Ctrl held some layouts report
/// the control code (Ctrl+X as U+0018): that is the letter again. A control
/// char otherwise is not text.
fn text_char(c: char, ctrl: bool) -> Option<char> {
    if !c.is_control() {
        return Some(c);
    }
    match c as u32 {
        code @ 1..=26 if ctrl => char::from_u32(u32::from(b'a') + code - 1),
        _ => None,
    }
}

/// Text committed by an input method (e.g. a Hangul syllable) as key presses.
pub fn ime_commit_events(text: &str) -> Vec<Event> {
    text.chars()
        .filter(|c| !c.is_control())
        .map(|c| press(KeyCode::Char(c), KeyModifiers::NONE))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const NONE: GuiMods = GuiMods {
        ctrl: false,
        alt: false,
        shift: false,
    };
    const CTRL: GuiMods = GuiMods { ctrl: true, ..NONE };
    const ALT: GuiMods = GuiMods { alt: true, ..NONE };
    const SHIFT: GuiMods = GuiMods {
        shift: true,
        ..NONE
    };

    fn press(code: KeyCode, mods: KeyModifiers) -> Event {
        Event::Key(KeyEvent::new_with_kind(code, mods, KeyEventKind::Press))
    }

    fn text(s: &str) -> GuiKey {
        GuiKey::Text(s.to_string())
    }

    fn one(key: GuiKey, mods: GuiMods) -> Vec<Event> {
        key_events(&key, mods, KeyState::Pressed)
    }

    #[test]
    fn plain_keys_map_one_to_one() {
        let n = KeyModifiers::NONE;
        let table = [
            (GuiKey::Enter, KeyCode::Enter),
            (GuiKey::Escape, KeyCode::Esc),
            (GuiKey::Tab, KeyCode::Tab),
            (GuiKey::Backspace, KeyCode::Backspace),
            (GuiKey::Delete, KeyCode::Delete),
            (GuiKey::Insert, KeyCode::Insert),
            (GuiKey::Home, KeyCode::Home),
            (GuiKey::End, KeyCode::End),
            (GuiKey::PageUp, KeyCode::PageUp),
            (GuiKey::PageDown, KeyCode::PageDown),
            (GuiKey::Up, KeyCode::Up),
            (GuiKey::Down, KeyCode::Down),
            (GuiKey::Left, KeyCode::Left),
            (GuiKey::Right, KeyCode::Right),
        ];
        for (key, code) in table {
            assert_eq!(one(key.clone(), NONE), vec![press(code, n)], "{key:?}");
        }
    }

    #[test]
    fn function_keys_f1_to_f12() {
        for n in 1..=12u8 {
            assert_eq!(
                one(GuiKey::F(n), NONE),
                vec![press(KeyCode::F(n), KeyModifiers::NONE)]
            );
        }
        assert!(one(GuiKey::F(0), NONE).is_empty());
        assert!(one(GuiKey::F(25), NONE).is_empty());
    }

    #[test]
    fn characters_including_korean_and_space() {
        for s in ["a", "Z", "7", "한", "ㅂ", " ", "é", "+", "*"] {
            let c = s.chars().next().unwrap();
            assert_eq!(
                one(text(s), NONE),
                vec![press(KeyCode::Char(c), KeyModifiers::NONE)],
                "{s}"
            );
        }
    }

    #[test]
    fn multi_char_text_gives_one_press_per_char() {
        assert_eq!(
            one(text("한글"), NONE),
            vec![
                press(KeyCode::Char('한'), KeyModifiers::NONE),
                press(KeyCode::Char('글'), KeyModifiers::NONE),
            ]
        );
        assert!(one(text(""), NONE).is_empty());
    }

    #[test]
    fn modifiers_are_carried() {
        assert_eq!(
            one(text("x"), CTRL),
            vec![press(KeyCode::Char('x'), KeyModifiers::CONTROL)]
        );
        assert_eq!(
            one(text("x"), ALT),
            vec![press(KeyCode::Char('x'), KeyModifiers::ALT)]
        );
        assert_eq!(
            one(text("X"), SHIFT),
            vec![press(KeyCode::Char('X'), KeyModifiers::SHIFT)]
        );
        let all = GuiMods {
            ctrl: true,
            alt: true,
            shift: true,
        };
        assert_eq!(
            one(GuiKey::Up, all),
            vec![press(
                KeyCode::Up,
                KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SHIFT
            )]
        );
    }

    #[test]
    fn mdir_style_function_key_chords() {
        assert_eq!(
            one(GuiKey::F(1), ALT),
            vec![press(KeyCode::F(1), KeyModifiers::ALT)]
        );
        assert_eq!(
            one(GuiKey::F(2), ALT),
            vec![press(KeyCode::F(2), KeyModifiers::ALT)]
        );
        assert_eq!(
            one(GuiKey::F(10), SHIFT),
            vec![press(KeyCode::F(10), KeyModifiers::SHIFT)]
        );
        assert_eq!(
            one(text("x"), CTRL),
            vec![press(KeyCode::Char('x'), KeyModifiers::CONTROL)]
        );
    }

    #[test]
    fn shift_tab_is_back_tab() {
        assert_eq!(
            one(GuiKey::Tab, SHIFT),
            vec![press(KeyCode::BackTab, KeyModifiers::SHIFT)]
        );
    }

    #[test]
    fn control_characters_under_ctrl_become_the_letter() {
        // Some layouts report Ctrl+X as U+0018.
        assert_eq!(
            one(text("\u{18}"), CTRL),
            vec![press(KeyCode::Char('x'), KeyModifiers::CONTROL)]
        );
        assert_eq!(
            one(text("\u{1}"), CTRL),
            vec![press(KeyCode::Char('a'), KeyModifiers::CONTROL)]
        );
        // without Ctrl a control char is not text
        assert!(one(text("\u{18}"), NONE).is_empty());
    }

    #[test]
    fn a_held_key_is_a_repeat_and_a_release_is_nothing() {
        let k = GuiKey::Down;
        let want = vec![press(KeyCode::Down, KeyModifiers::NONE)];
        assert_eq!(key_events(&k, NONE, KeyState::Pressed), want);
        // told apart, so that holding F10 does not answer its own question
        let held = KeyEvent::new_with_kind(KeyCode::Down, KeyModifiers::NONE, KeyEventKind::Repeat);
        assert_eq!(key_events(&k, NONE, KeyState::Repeat), [Event::Key(held)]);
        let typed = key_events(&text("ab"), NONE, KeyState::Repeat);
        assert_eq!(typed.len(), 2);
        assert!(
            typed
                .iter()
                .all(|e| matches!(e, Event::Key(k) if k.kind == KeyEventKind::Repeat))
        );
        assert!(key_events(&k, NONE, KeyState::Released).is_empty());
    }

    #[test]
    fn unknown_keys_give_nothing() {
        assert!(one(GuiKey::Other, NONE).is_empty());
    }

    #[test]
    fn ime_commit_types_each_char() {
        assert_eq!(
            ime_commit_events("한글 a"),
            vec![
                press(KeyCode::Char('한'), KeyModifiers::NONE),
                press(KeyCode::Char('글'), KeyModifiers::NONE),
                press(KeyCode::Char(' '), KeyModifiers::NONE),
                press(KeyCode::Char('a'), KeyModifiers::NONE),
            ]
        );
        assert!(ime_commit_events("").is_empty());
        assert!(ime_commit_events("\n\u{7}").is_empty());
    }

    fn modifier(code: ModifierKeyCode, mods: KeyModifiers, kind: KeyEventKind) -> Event {
        Event::Key(KeyEvent::new_with_kind(KeyCode::Modifier(code), mods, kind))
    }

    #[test]
    fn alt_and_ctrl_going_down_and_up_are_modifier_key_events() {
        let down = modifier_events(NONE, ALT);
        assert_eq!(
            down,
            vec![modifier(
                ModifierKeyCode::LeftAlt,
                KeyModifiers::ALT,
                KeyEventKind::Press
            )]
        );
        let up = modifier_events(ALT, NONE);
        assert_eq!(
            up,
            vec![modifier(
                ModifierKeyCode::LeftAlt,
                KeyModifiers::NONE,
                KeyEventKind::Release
            )]
        );
        assert_eq!(
            modifier_events(NONE, CTRL),
            vec![modifier(
                ModifierKeyCode::LeftControl,
                KeyModifiers::CONTROL,
                KeyEventKind::Press
            )]
        );
        assert_eq!(
            modifier_events(CTRL, NONE),
            vec![modifier(
                ModifierKeyCode::LeftControl,
                KeyModifiers::NONE,
                KeyEventKind::Release
            )]
        );
    }

    #[test]
    fn a_change_of_both_gives_both_and_no_change_gives_none() {
        let both = GuiMods {
            ctrl: true,
            alt: true,
            shift: false,
        };
        assert_eq!(modifier_events(NONE, both).len(), 2);
        assert_eq!(modifier_events(both, NONE).len(), 2);
        assert!(modifier_events(ALT, ALT).is_empty());
        assert!(modifier_events(NONE, NONE).is_empty());
    }

    #[test]
    fn only_a_modifier_release_is_told_apart() {
        let down = modifier_events(NONE, ALT).remove(0);
        let up = modifier_events(ALT, NONE).remove(0);
        assert!(!is_modifier_release(&down));
        assert!(is_modifier_release(&up));
        assert!(!is_modifier_release(&press(
            KeyCode::Char('a'),
            KeyModifiers::NONE
        )));
    }

    #[test]
    fn shift_has_a_modifier_event_for_the_function_key_bar() {
        assert_eq!(
            modifier_events(NONE, SHIFT),
            vec![modifier(
                ModifierKeyCode::LeftShift,
                KeyModifiers::SHIFT,
                KeyEventKind::Press
            )]
        );
        assert_eq!(
            modifier_events(SHIFT, NONE),
            vec![modifier(
                ModifierKeyCode::LeftShift,
                KeyModifiers::NONE,
                KeyEventKind::Release
            )]
        );
        // Alt joining Shift is still Alt going down, with Shift in the mods
        let both = GuiMods {
            shift: true,
            alt: true,
            ctrl: false,
        };
        assert_eq!(
            modifier_events(SHIFT, both),
            vec![modifier(
                ModifierKeyCode::LeftAlt,
                KeyModifiers::ALT | KeyModifiers::SHIFT,
                KeyEventKind::Press
            )]
        );
    }
}
