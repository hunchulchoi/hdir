//! winit key types to the window-independent ones in [`super::input`].

use winit::event::ElementState;
use winit::keyboard::{Key, KeyLocation, ModifiersState, NamedKey};

use super::input::{GuiKey, GuiMods, KeyState};

pub fn gui_key(key: &Key) -> GuiKey {
    match key {
        Key::Character(s) => GuiKey::Text(s.to_string()),
        Key::Named(named) => match named {
            NamedKey::Space => GuiKey::Text(" ".into()),
            NamedKey::Enter => GuiKey::Enter,
            NamedKey::Escape => GuiKey::Escape,
            NamedKey::Tab => GuiKey::Tab,
            NamedKey::Backspace => GuiKey::Backspace,
            NamedKey::Delete => GuiKey::Delete,
            NamedKey::Insert => GuiKey::Insert,
            NamedKey::Home => GuiKey::Home,
            NamedKey::End => GuiKey::End,
            NamedKey::PageUp => GuiKey::PageUp,
            NamedKey::PageDown => GuiKey::PageDown,
            NamedKey::ArrowUp => GuiKey::Up,
            NamedKey::ArrowDown => GuiKey::Down,
            NamedKey::ArrowLeft => GuiKey::Left,
            NamedKey::ArrowRight => GuiKey::Right,
            NamedKey::F1 => GuiKey::F(1),
            NamedKey::F2 => GuiKey::F(2),
            NamedKey::F3 => GuiKey::F(3),
            NamedKey::F4 => GuiKey::F(4),
            NamedKey::F5 => GuiKey::F(5),
            NamedKey::F6 => GuiKey::F(6),
            NamedKey::F7 => GuiKey::F(7),
            NamedKey::F8 => GuiKey::F(8),
            NamedKey::F9 => GuiKey::F(9),
            NamedKey::F10 => GuiKey::F(10),
            NamedKey::F11 => GuiKey::F(11),
            NamedKey::F12 => GuiKey::F(12),
            _ => GuiKey::Other,
        },
        _ => GuiKey::Other,
    }
}

/// winit sends press events for keys already held when the window gains
/// focus, flagged synthetic. They are not the user pressing anything now
/// (a held Enter must not confirm a dialog), so they are dropped.
pub fn is_real_key(is_synthetic: bool) -> bool {
    !is_synthetic
}

/// Alt held with a numpad digit is a Windows Alt code (Alt+0233 types an
/// accented e), not a command: crossterm ignores it too.
pub fn is_alt_code_digit(key: &Key, location: KeyLocation, mods: GuiMods) -> bool {
    let only_alt = mods.alt && !mods.ctrl && !mods.shift;
    only_alt
        && location == KeyLocation::Numpad
        && matches!(key, Key::Character(s) if s.len() == 1 && s.as_bytes()[0].is_ascii_digit())
}

pub fn gui_mods(m: ModifiersState) -> GuiMods {
    GuiMods {
        ctrl: m.control_key(),
        alt: m.alt_key(),
        shift: m.shift_key(),
    }
}

pub fn key_state(state: ElementState, repeat: bool) -> KeyState {
    match (state, repeat) {
        (ElementState::Released, _) => KeyState::Released,
        (ElementState::Pressed, true) => KeyState::Repeat,
        (ElementState::Pressed, false) => KeyState::Pressed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn characters_keep_korean_text() {
        assert_eq!(
            gui_key(&Key::Character("한".into())),
            GuiKey::Text("한".into())
        );
        assert_eq!(
            gui_key(&Key::Character("q".into())),
            GuiKey::Text("q".into())
        );
    }

    #[test]
    fn named_keys() {
        let table = [
            (NamedKey::Space, GuiKey::Text(" ".into())),
            (NamedKey::Enter, GuiKey::Enter),
            (NamedKey::Escape, GuiKey::Escape),
            (NamedKey::Tab, GuiKey::Tab),
            (NamedKey::Backspace, GuiKey::Backspace),
            (NamedKey::Delete, GuiKey::Delete),
            (NamedKey::Insert, GuiKey::Insert),
            (NamedKey::Home, GuiKey::Home),
            (NamedKey::End, GuiKey::End),
            (NamedKey::PageUp, GuiKey::PageUp),
            (NamedKey::PageDown, GuiKey::PageDown),
            (NamedKey::ArrowUp, GuiKey::Up),
            (NamedKey::ArrowDown, GuiKey::Down),
            (NamedKey::ArrowLeft, GuiKey::Left),
            (NamedKey::ArrowRight, GuiKey::Right),
            (NamedKey::F1, GuiKey::F(1)),
            (NamedKey::F10, GuiKey::F(10)),
            (NamedKey::F12, GuiKey::F(12)),
            (NamedKey::Shift, GuiKey::Other),
            (NamedKey::Control, GuiKey::Other),
            (NamedKey::Process, GuiKey::Other),
        ];
        for (named, want) in table {
            assert_eq!(gui_key(&Key::Named(named)), want, "{named:?}");
        }
        assert_eq!(gui_key(&Key::Dead(Some('a'))), GuiKey::Other);
    }

    #[test]
    fn synthetic_key_events_are_ignored() {
        assert!(is_real_key(false));
        assert!(!is_real_key(true));
    }

    #[test]
    fn alt_with_a_numpad_digit_is_an_alt_code() {
        let alt = GuiMods {
            alt: true,
            ..GuiMods::default()
        };
        let digit = |c: &str| Key::Character(c.into());
        for d in "0123456789".chars() {
            let d = d.to_string();
            assert!(
                is_alt_code_digit(&digit(&d), KeyLocation::Numpad, alt),
                "{d}"
            );
            // the row above the letters is a real key
            assert!(
                !is_alt_code_digit(&digit(&d), KeyLocation::Standard, alt),
                "{d}"
            );
        }
        let none = GuiMods::default();
        assert!(!is_alt_code_digit(&digit("1"), KeyLocation::Numpad, none));
        let alt_ctrl = GuiMods { ctrl: true, ..alt };
        assert!(!is_alt_code_digit(
            &digit("1"),
            KeyLocation::Numpad,
            alt_ctrl
        ));
        let alt_shift = GuiMods { shift: true, ..alt };
        assert!(!is_alt_code_digit(
            &digit("1"),
            KeyLocation::Numpad,
            alt_shift
        ));
        // other numpad keys are not digits
        assert!(!is_alt_code_digit(&digit("+"), KeyLocation::Numpad, alt));
        assert!(!is_alt_code_digit(
            &Key::Named(NamedKey::Enter),
            KeyLocation::Numpad,
            alt
        ));
    }

    #[test]
    fn modifier_state() {
        let m = ModifiersState::CONTROL | ModifiersState::SHIFT;
        assert_eq!(
            gui_mods(m),
            GuiMods {
                ctrl: true,
                alt: false,
                shift: true
            }
        );
        assert_eq!(gui_mods(ModifiersState::empty()), GuiMods::default());
        assert!(gui_mods(ModifiersState::ALT).alt);
    }

    #[test]
    fn press_repeat_release() {
        assert_eq!(key_state(ElementState::Pressed, false), KeyState::Pressed);
        assert_eq!(key_state(ElementState::Pressed, true), KeyState::Repeat);
        assert_eq!(key_state(ElementState::Released, false), KeyState::Released);
        assert_eq!(key_state(ElementState::Released, true), KeyState::Released);
    }
}
