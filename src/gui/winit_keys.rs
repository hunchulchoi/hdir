//! winit key types to the window-independent ones in [`super::input`].

use ratatui::crossterm::event::MouseButton;
use winit::event::{ElementState, Ime, Modifiers, MouseButton as WinitButton, MouseScrollDelta};
use winit::keyboard::{Key, KeyLocation, ModifiersKeyState, ModifiersState, NamedKey, PhysicalKey};

use super::grid::Zoom;
use super::input::{GuiKey, GuiMods, KeyState};
use super::mouse::Turn;
use super::syllable::Plain;
use crate::hangul;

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

/// The key hdir gets for a key press. `base` is the key without any modifier,
/// `cmd` whether Cmd (Super) is held, `mac` whether this is macOS. Elsewhere
/// the typed character stands (AltGr is Ctrl+Alt on Windows and types with it).
///
/// On macOS a key with Cmd is never text (hdir has no Cmd shortcuts; the menu
/// takes its own before the window sees them), and with Alt (the left Option,
/// see [`held_mods`]) the key on the keyboard counts, not the symbol Option
/// would type.
pub fn typed_key(
    logical: &Key,
    base: &Key,
    physical: PhysicalKey,
    cmd: bool,
    mods: GuiMods,
    mac: bool,
) -> GuiKey {
    let key = gui_key(logical);
    if !mac {
        return key;
    }
    if cmd && matches!(key, GuiKey::Text(_)) {
        return GuiKey::Other;
    }
    match base {
        Key::Character(base) if mods.alt => {
            GuiKey::Text(alt_text(logical, base, physical, mods.shift))
        }
        _ => key,
    }
}

/// The character of an Alt chord.
fn alt_text(logical: &Key, base: &str, physical: PhysicalKey, shift: bool) -> String {
    // a layout of another script: the Latin letter or digit printed on the
    // key. Hangul jamo stay, the app reads them itself (and users bind them)
    let latin = base
        .chars()
        .all(|c| c.is_ascii() || crate::hangul::is_hangul(c));
    let mut text = match key_cap(physical) {
        Some(cap) if !latin => cap.to_string(),
        _ => base.to_string(),
    };
    if shift {
        if text.chars().all(char::is_alphabetic) {
            // not when the capital is longer (ß is SS): that is two presses
            let upper = text.to_uppercase();
            if upper.chars().count() == text.chars().count() {
                text = upper;
            }
        } else if let Key::Character(s) = logical
            && s.chars().all(|c| c.is_ascii_graphic())
        {
            // Alt+Shift+= is Alt++, as in a terminal
            text = s.to_string();
        }
    }
    text
}

/// The letter or digit on a key of a US keyboard.
fn key_cap(physical: PhysicalKey) -> Option<char> {
    use winit::keyboard::KeyCode as K;
    const KEYS: [K; 36] = [
        K::KeyA,
        K::KeyB,
        K::KeyC,
        K::KeyD,
        K::KeyE,
        K::KeyF,
        K::KeyG,
        K::KeyH,
        K::KeyI,
        K::KeyJ,
        K::KeyK,
        K::KeyL,
        K::KeyM,
        K::KeyN,
        K::KeyO,
        K::KeyP,
        K::KeyQ,
        K::KeyR,
        K::KeyS,
        K::KeyT,
        K::KeyU,
        K::KeyV,
        K::KeyW,
        K::KeyX,
        K::KeyY,
        K::KeyZ,
        K::Digit0,
        K::Digit1,
        K::Digit2,
        K::Digit3,
        K::Digit4,
        K::Digit5,
        K::Digit6,
        K::Digit7,
        K::Digit8,
        K::Digit9,
    ];
    let PhysicalKey::Code(code) = physical else {
        return None;
    };
    let i = KEYS.iter().position(|&k| k == code)?;
    "abcdefghijklmnopqrstuvwxyz0123456789".chars().nth(i)
}

/// winit sends press events for keys already held when the window gains
/// focus, flagged synthetic. They are not the user pressing anything now
/// (a held Enter must not confirm a dialog), so they are dropped.
pub fn is_real_key(is_synthetic: bool) -> bool {
    !is_synthetic
}

/// On Windows Alt held with a numpad digit is an Alt code (Alt+0233 types an
/// accented e), not a command: crossterm ignores it too. Elsewhere it is an
/// ordinary chord.
pub fn is_alt_code_digit(key: &Key, location: KeyLocation, mods: GuiMods, windows: bool) -> bool {
    let only_alt = mods.alt && !mods.ctrl && !mods.shift;
    windows
        && only_alt
        && location == KeyLocation::Numpad
        && matches!(key, Key::Character(s) if s.len() == 1 && s.as_bytes()[0].is_ascii_digit())
}

/// The window's paste key: Cmd+V on macOS, Ctrl+Shift+V or Shift+Insert
/// elsewhere. A key that types no Latin letter (the Korean input source is on)
/// counts by its place on the keyboard.
pub fn is_paste(key: &Key, physical: PhysicalKey, cmd: bool, mods: GuiMods, mac: bool) -> bool {
    let shift = GuiMods {
        shift: true,
        ..GuiMods::default()
    };
    is_clip_key('v', shift, key, physical, cmd, mods, mac)
}

/// The window's copy key: Cmd+C on macOS, Ctrl+Shift+C or Ctrl+Insert
/// elsewhere. It is one only while text is chosen on the screen.
pub fn is_copy(key: &Key, physical: PhysicalKey, cmd: bool, mods: GuiMods, mac: bool) -> bool {
    let ctrl = GuiMods {
        ctrl: true,
        ..GuiMods::default()
    };
    is_clip_key('c', ctrl, key, physical, cmd, mods, mac)
}

/// `letter` with what goes with it on this system, or Insert with `insert`.
fn is_clip_key(
    letter: char,
    insert: GuiMods,
    key: &Key,
    physical: PhysicalKey,
    cmd: bool,
    mods: GuiMods,
    mac: bool,
) -> bool {
    let typed = match key {
        // (with Ctrl some systems give the control character)
        Key::Character(s) if s.chars().all(|c| c.is_ascii_graphic()) => {
            s.eq_ignore_ascii_case(letter.encode_utf8(&mut [0; 4]))
        }
        Key::Character(_) | Key::Unidentified(_) => key_cap(physical) == Some(letter),
        _ => false,
    };
    let held = (cmd, mods.ctrl, mods.shift, mods.alt);
    if mac {
        return typed && held == (true, false, false, false);
    }
    let named = *key == Key::Named(NamedKey::Insert);
    typed && held == (false, true, true, false) || named && !cmd && mods == insert
}

/// The window's keys for the size of the letters: Cmd (macOS) or Ctrl with
/// `+` (or `=`, the same key without Shift), `-` and `0`.
pub fn zoom_of(key: &Key, cmd: bool, mods: GuiMods, mac: bool) -> Option<Zoom> {
    let held = match mac {
        true => cmd && !mods.ctrl,
        false => mods.ctrl && !cmd,
    };
    if !held || mods.alt {
        return None;
    }
    let Key::Character(s) = key else { return None };
    match (s.as_str(), mods.shift) {
        ("+" | "=", _) => Some(Zoom::In),
        ("-", false) => Some(Zoom::Out),
        ("0", false) => Some(Zoom::Reset),
        _ => None,
    }
}

/// What a key pressed where text is typed is to a syllable that is not
/// finished yet.
pub fn plain_key(key: &Key, cmd: bool, mods: GuiMods) -> Plain {
    use NamedKey as N;
    let chord = cmd || mods.ctrl || mods.alt;
    match key {
        Key::Character(s) if !chord => {
            let mut chars = s.chars();
            match (chars.next(), chars.next()) {
                (Some(c), None) if hangul::latin(c).is_some() => {
                    Plain::Jamo(hangul::compatibility(c))
                }
                _ => Plain::Other,
            }
        }
        Key::Named(N::Backspace) if !chord => Plain::Backspace,
        Key::Named(
            N::Shift | N::Control | N::Alt | N::AltGraph | N::Super | N::Meta | N::Fn | N::CapsLock,
        ) => Plain::Modifier,
        _ => Plain::Other,
    }
}

/// Which Option winit takes the symbols and dead keys away from, giving the
/// key on the keyboard instead: the one that is Alt (see [`held_mods`]).
#[cfg(target_os = "macos")]
pub const OPTION_AS_ALT: winit::platform::macos::OptionAsAlt =
    winit::platform::macos::OptionAsAlt::OnlyLeft;

/// Whether the input method may see the keys: only where text is typed. A
/// letter that is a command would stay with it as a preedit, and hdir would
/// hear of it with the next key only.
///
/// On macOS winit hands it Option chords too, and what it keeps never comes
/// back: it is off while Alt (the left Option) is held as well. A syllable
/// that is being composed then is typed first, see [`ImeGate::finished_by`].
#[derive(Debug)]
pub struct ImeGate {
    /// What is being composed.
    made: String,
    /// What is being composed was handed over already (see
    /// [`ImeGate::held_back`]).
    given: bool,
    /// What the window was last told.
    allowed: bool,
}

impl Default for ImeGate {
    /// The window is made with the input method on.
    fn default() -> Self {
        Self {
            made: String::new(),
            given: false,
            allowed: true,
        }
    }
}

impl ImeGate {
    pub fn heard(&mut self, ime: &Ime) {
        match ime {
            Ime::Preedit(text, _) => self.made.clone_from(text),
            Ime::Commit(_) | Ime::Disabled => self.made.clear(),
            Ime::Enabled => {}
        }
        if matches!(ime, Ime::Enabled | Ime::Disabled) {
            self.given = false;
        }
    }

    /// Where a letter is a command (`text` false) and the input method is
    /// about to be switched off for it, the letters it has begun to compose
    /// are a key already: `Some` of them, once. What else comes of the same
    /// syllable is `Some("")`. `None`: an event like any other.
    pub fn held_back<'a>(&mut self, ime: &'a Ime, text: bool) -> Option<&'a str> {
        match ime {
            Ime::Preedit(_, _) | Ime::Commit(_) if self.given => Some(""),
            Ime::Preedit(made, _) if !text && !made.is_empty() => {
                self.given = true;
                Some(made)
            }
            _ => None,
        }
    }

    /// The window has lost the focus: what was being composed is no longer
    /// known. The input method commits it, or it is gone.
    pub fn left(&mut self) {
        self.made.clear();
    }

    /// A syllable is being composed.
    pub fn composing(&self) -> bool {
        !self.made.is_empty()
    }

    /// Alt goes down over a syllable that is being composed: what to type of
    /// it, once, before the input method is switched off.
    pub fn finished_by(&mut self, alt: bool, text: bool) -> Option<String> {
        (alt && text && self.composing()).then(|| std::mem::take(&mut self.made))
    }

    /// What to tell the window now that `alt` is held or not, and that text is
    /// typed or not; `None` when it was told that already.
    pub fn switch(&mut self, alt: bool, text: bool) -> Option<bool> {
        let allowed = text && !alt;
        (std::mem::replace(&mut self.allowed, allowed) != allowed).then_some(allowed)
    }
}

pub fn gui_mods(m: ModifiersState) -> GuiMods {
    GuiMods {
        ctrl: m.control_key(),
        alt: m.alt_key(),
        shift: m.shift_key(),
    }
}

/// The modifiers hdir sees, `lalt` and `ralt` being the sides of Alt that are
/// down. On macOS the right Option alone is not Alt: it types what the layout
/// gives (winit leaves its events alone under [`OPTION_AS_ALT`]). So it is no
/// Alt for anything else either: no chord with arrows or F keys, no key list,
/// and the input method stays on for its dead keys. With the left one down
/// too, or neither side reported (a remapper), it is Alt.
/// Ctrl changes nothing: Ctrl with the right Option is Ctrl alone.
pub fn held_mods(state: ModifiersState, lalt: bool, ralt: bool, mac: bool) -> GuiMods {
    let mods = gui_mods(state);
    let right_only = ralt && !lalt;
    GuiMods {
        alt: mods.alt && !(mac && right_only),
        ..mods
    }
}

/// What [`Held`] reads of winit's `Modifiers`, which tests cannot build
/// with a side down.
pub trait ModifierSides {
    fn state(&self) -> ModifiersState;
    fn lalt_state(&self) -> ModifiersKeyState;
    fn ralt_state(&self) -> ModifiersKeyState;
}

impl ModifierSides for Modifiers {
    fn state(&self) -> ModifiersState {
        Modifiers::state(self)
    }
    fn lalt_state(&self) -> ModifiersKeyState {
        Modifiers::lalt_state(self)
    }
    fn ralt_state(&self) -> ModifiersKeyState {
        Modifiers::ralt_state(self)
    }
}

/// The modifiers that are down in the window.
#[derive(Debug, Default)]
pub struct Held {
    state: ModifiersState,
    /// The sides of Alt that are down.
    left: bool,
    right: bool,
    /// The left Option, or one of no known side, was down as the window got
    /// the focus: winit has not said so, and does not say when it is let go.
    before: bool,
}

impl Held {
    pub fn state(&self) -> ModifiersState {
        self.state
    }

    /// What hdir sees, see [`held_mods`].
    pub fn mods(&self, mac: bool) -> GuiMods {
        held_mods(self.state, self.left, self.right, mac)
    }

    /// winit reports a change.
    pub fn changed(&mut self, m: &impl ModifierSides) {
        let down = |s| s == ModifiersKeyState::Pressed;
        let (left, right) = (down(m.lalt_state()), down(m.ralt_state()));
        // the flags of a mouse event may leave the side out: it is the same
        let untold = m.state().alt_key() && !left && !right;
        if !(untold && self.state.alt_key()) {
            (self.left, self.right) = (left, right);
        }
        self.state = m.state();
        self.before = false;
    }

    /// The window has lost the focus: what is let go now is never reported.
    pub fn left(&mut self) {
        *self = Self::default();
    }

    /// The window has the focus, with an Option of these (left, right) sides
    /// down already or with none.
    pub fn returned(&mut self, option: Option<(bool, bool)>) {
        self.before = option.is_some_and(|(left, right)| left || !right);
    }

    /// `option` is what is down of it now; asked only while winit would not
    /// tell that it is let go.
    pub fn asked_again(&mut self, option: impl FnOnce() -> Option<(bool, bool)>) {
        if self.before {
            self.returned(option());
        }
    }

    /// The input method stays out of the keys, see [`ImeGate`].
    pub fn keeps_ime_off(&self, mac: bool) -> bool {
        mac && (self.before || self.mods(mac).alt)
    }
}

pub fn key_state(state: ElementState, repeat: bool) -> KeyState {
    match (state, repeat) {
        (ElementState::Released, _) => KeyState::Released,
        (ElementState::Pressed, true) => KeyState::Repeat,
        (ElementState::Pressed, false) => KeyState::Pressed,
    }
}

/// The buttons hdir knows.
pub fn button_of(button: WinitButton) -> Option<MouseButton> {
    match button {
        WinitButton::Left => Some(MouseButton::Left),
        WinitButton::Right => Some(MouseButton::Right),
        _ => None,
    }
}

pub fn turn_of(delta: MouseScrollDelta) -> Turn {
    match delta {
        MouseScrollDelta::LineDelta(_, y) => Turn::Notches(y.into()),
        MouseScrollDelta::PixelDelta(by) => Turn::Pixels(by.y),
    }
}

#[cfg(test)]
mod tests {
    use super::super::input::key_events;
    use super::*;
    use ratatui::crossterm::event::{
        Event, KeyCode as CtCode, KeyEvent, KeyEventKind, KeyModifiers,
    };
    use winit::keyboard::KeyCode;

    #[test]
    fn a_wheel_turned_away_from_the_user_goes_up() {
        let line = MouseScrollDelta::LineDelta(2.0, 1.5);
        assert_eq!(turn_of(line), Turn::Notches(1.5));
        let px = MouseScrollDelta::PixelDelta((3.0, -7.0).into());
        assert_eq!(turn_of(px), Turn::Pixels(-7.0));
        assert_eq!(button_of(WinitButton::Left), Some(MouseButton::Left));
        assert_eq!(button_of(WinitButton::Right), Some(MouseButton::Right));
        assert_eq!(button_of(WinitButton::Back), None);
    }

    #[test]
    fn the_keys_for_the_letters_are_the_systems_own() {
        let key = |s: &str| Key::Character(s.into());
        let none = GuiMods::default();
        let ctrl = GuiMods { ctrl: true, ..none };
        let ctrl_shift = GuiMods {
            shift: true,
            ..ctrl
        };
        let shift = GuiMods {
            shift: true,
            ..none
        };
        for (text, shifted, want) in [
            ("=", false, Some(Zoom::In)),
            ("+", true, Some(Zoom::In)),
            ("+", false, Some(Zoom::In)),
            ("-", false, Some(Zoom::Out)),
            ("0", false, Some(Zoom::Reset)),
            ("_", true, None),
            ("1", false, None),
        ] {
            let (on_mac, elsewhere) = match shifted {
                true => (shift, ctrl_shift),
                false => (none, ctrl),
            };
            assert_eq!(zoom_of(&key(text), true, on_mac, true), want, "{text}");
            assert_eq!(zoom_of(&key(text), false, elsewhere, false), want, "{text}");
            // hdir's own keys: + and - select, Ctrl is a key on a Mac too
            assert_eq!(zoom_of(&key(text), false, on_mac, true), None);
            assert_eq!(zoom_of(&key(text), false, on_mac, false), None);
            assert_eq!(zoom_of(&key(text), false, elsewhere, true), None);
        }
        let alt = GuiMods { alt: true, ..ctrl };
        assert_eq!(zoom_of(&key("="), false, alt, false), None);
        assert_eq!(zoom_of(&Key::Named(NamedKey::F8), false, ctrl, false), None);
    }

    #[test]
    fn a_plain_hangul_letter_is_part_of_a_syllable_and_a_chord_is_not() {
        let of = |key: Key, mods: GuiMods| plain_key(&key, false, mods);
        let ch = |s: &str| Key::Character(s.into());
        let none = GuiMods::default();
        let (mut shift, mut ctrl, mut alt) = (none, none, none);
        (shift.shift, ctrl.ctrl, alt.alt) = (true, true, true);
        assert_eq!(of(ch("ㅎ"), none), Plain::Jamo('ㅎ'));
        assert_eq!(of(ch("ㄲ"), shift), Plain::Jamo('ㄲ'));
        assert_eq!(of(ch("\u{1112}"), none), Plain::Jamo('ㅎ'));
        for key in [ch("a"), ch(" "), ch("한"), ch("ㅎㅏ"), Key::Dead(None)] {
            assert_eq!(of(key.clone(), none), Plain::Other, "{key:?}");
        }
        for key in [ch("ㅎ"), Key::Named(NamedKey::Backspace)] {
            assert_eq!(of(key.clone(), ctrl), Plain::Other, "{key:?}");
            assert_eq!(of(key.clone(), alt), Plain::Other, "{key:?}");
            assert_eq!(plain_key(&key, true, none), Plain::Other, "{key:?}");
        }
        assert_eq!(of(Key::Named(NamedKey::Backspace), none), Plain::Backspace);
        assert_eq!(of(Key::Named(NamedKey::Shift), shift), Plain::Modifier);
        assert_eq!(of(Key::Named(NamedKey::Enter), none), Plain::Other);
    }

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
    fn the_copy_key_is_that_of_the_system_in_every_layout() {
        let at = PhysicalKey::Code;
        let mods = |ctrl, shift, alt| GuiMods { ctrl, alt, shift };
        let text = |s: &str| Key::Character(s.into());
        let c = at(KeyCode::KeyC);
        let (none, ctrl) = (mods(false, false, false), mods(true, false, false));
        let both = mods(true, true, false);
        assert!(is_copy(&text("c"), c, true, none, true));
        assert!(is_copy(&text("ㅊ"), c, true, none, true));
        assert!(!is_copy(&text("c"), c, false, none, true));
        // Ctrl+C alone stops a program, everywhere
        assert!(!is_copy(&text("c"), c, false, ctrl, true));
        assert!(!is_copy(&text("c"), c, false, ctrl, false));
        assert!(!is_copy(&text("\u{3}"), c, false, ctrl, false));
        assert!(is_copy(&text("C"), c, false, both, false));
        assert!(is_copy(&text("\u{3}"), c, false, both, false));
        assert!(!is_copy(&text("v"), at(KeyCode::KeyV), false, both, false));
        let insert = Key::Named(NamedKey::Insert);
        assert!(is_copy(&insert, at(KeyCode::Insert), false, ctrl, false));
        let shift = mods(false, true, false);
        assert!(!is_copy(&insert, at(KeyCode::Insert), false, shift, false));
        assert!(!is_copy(&insert, at(KeyCode::Insert), false, ctrl, true));
    }

    #[test]
    fn the_paste_key_is_that_of_the_system_in_every_layout() {
        let at = PhysicalKey::Code;
        let mods = |ctrl, shift, alt| GuiMods { ctrl, alt, shift };
        let text = |s: &str| Key::Character(s.into());
        let (v, k) = (at(KeyCode::KeyV), at(KeyCode::KeyK));
        let none = mods(false, false, false);
        let both = mods(true, true, false);
        // macOS, also with Korean input, and Dvorak's `v` on another key
        assert!(is_paste(&text("v"), v, true, none, true));
        assert!(is_paste(&text("ㅍ"), v, true, none, true));
        assert!(is_paste(&text("v"), k, true, none, true));
        assert!(!is_paste(&text("k"), v, true, none, true));
        assert!(!is_paste(&text("v"), v, false, none, true));
        assert!(!is_paste(&text("v"), v, false, both, true));
        assert!(!is_paste(
            &text("v"),
            v,
            true,
            mods(false, false, true),
            true
        ));
        // elsewhere
        assert!(is_paste(&text("V"), v, false, both, false));
        assert!(is_paste(&text("ㅍ"), v, false, both, false));
        assert!(is_paste(&text("\u{16}"), v, false, both, false));
        assert!(!is_paste(
            &text("v"),
            v,
            false,
            mods(true, false, false),
            false
        ));
        assert!(!is_paste(&text("v"), v, true, none, false));
        let insert = Key::Named(NamedKey::Insert);
        let shift = mods(false, true, false);
        assert!(is_paste(&insert, at(KeyCode::Insert), false, shift, false));
        assert!(!is_paste(&insert, at(KeyCode::Insert), false, none, false));
        assert!(!is_paste(&insert, at(KeyCode::Insert), false, shift, true));
    }

    #[test]
    fn synthetic_key_events_are_ignored() {
        assert!(is_real_key(false));
        assert!(!is_real_key(true));
    }

    #[test]
    fn on_windows_alt_with_a_numpad_digit_is_an_alt_code() {
        let alt = GuiMods {
            alt: true,
            ..GuiMods::default()
        };
        let digit = |c: &str| Key::Character(c.into());
        for d in "0123456789".chars() {
            let d = d.to_string();
            assert!(
                is_alt_code_digit(&digit(&d), KeyLocation::Numpad, alt, true),
                "{d}"
            );
            // the row above the letters is a real key
            assert!(
                !is_alt_code_digit(&digit(&d), KeyLocation::Standard, alt, true),
                "{d}"
            );
        }
        let none = GuiMods::default();
        assert!(!is_alt_code_digit(
            &digit("1"),
            KeyLocation::Numpad,
            none,
            true
        ));
        let alt_ctrl = GuiMods { ctrl: true, ..alt };
        assert!(!is_alt_code_digit(
            &digit("1"),
            KeyLocation::Numpad,
            alt_ctrl,
            true
        ));
        let alt_shift = GuiMods { shift: true, ..alt };
        assert!(!is_alt_code_digit(
            &digit("1"),
            KeyLocation::Numpad,
            alt_shift,
            true
        ));
        // other numpad keys are not digits
        assert!(!is_alt_code_digit(
            &digit("+"),
            KeyLocation::Numpad,
            alt,
            true
        ));
        assert!(!is_alt_code_digit(
            &Key::Named(NamedKey::Enter),
            KeyLocation::Numpad,
            alt,
            true
        ));
    }

    #[test]
    fn elsewhere_alt_with_a_numpad_digit_is_a_key() {
        // macOS Option+keypad digit is Alt+digit, and Linux has no Alt codes
        for d in "0123456789".chars() {
            let key = ch(&d.to_string());
            assert!(
                !is_alt_code_digit(&key, KeyLocation::Numpad, ALT, false),
                "{d}"
            );
        }
    }

    fn preedit(s: &str) -> Ime {
        Ime::Preedit(s.into(), None)
    }

    #[test]
    fn option_takes_the_input_method_out_of_the_way() {
        let mut gate = ImeGate::default();
        assert_eq!(gate.switch(true, true), Some(false), "an Option chord");
        assert_eq!(gate.switch(false, true), Some(true));
        // a cancelled composition does not keep it on: the empty preedit alone
        gate.heard(&preedit("ㅓ"));
        gate.heard(&preedit(""));
        assert_eq!(gate.switch(true, true), Some(false));
    }

    #[test]
    fn the_input_method_is_switched_only_on_a_change() {
        // the window is made with it on
        let mut gate = ImeGate::default();
        assert_eq!(gate.switch(false, true), None);
        assert_eq!(gate.switch(true, true), Some(false));
        assert_eq!(gate.switch(true, true), None);
        gate.heard(&Ime::Disabled);
        assert_eq!(gate.switch(true, true), None);
        assert_eq!(gate.switch(false, true), Some(true));
        assert_eq!(gate.switch(false, true), None);
    }

    /// Left to it, the input method would keep the chord's key as well: the
    /// syllable is typed as it stands, and the chord comes as a key.
    #[test]
    fn option_finishes_the_syllable_that_is_being_composed() {
        let mut gate = ImeGate::default();
        assert_eq!(gate.finished_by(true, true), None, "nothing begun");
        gate.heard(&preedit("하"));
        assert_eq!(gate.finished_by(false, true), None, "no Option");
        assert_eq!(gate.finished_by(true, true).as_deref(), Some("하"));
        assert_eq!(gate.switch(true, true), Some(false));
        // once, and what winit says of its end adds nothing
        assert_eq!(gate.finished_by(true, true), None);
        gate.heard(&Ime::Disabled);
        assert_eq!(gate.switch(false, true), Some(true), "Option is let go");
        // an accent begun with the right Option, then the left one
        gate.heard(&preedit("´"));
        assert_eq!(gate.finished_by(right().alt, true), None);
        assert_eq!(gate.finished_by(left().alt, true).as_deref(), Some("´"));
        // where a letter is a command it was one already
        gate.heard(&preedit("하"));
        assert_eq!(gate.finished_by(true, false), None);
    }

    /// What becomes of it is the input method's to say, by a commit: Option
    /// after the return must not type it late.
    #[test]
    fn a_syllable_left_behind_with_the_window_is_not_typed_later() {
        let mut gate = ImeGate::default();
        gate.heard(&preedit("하"));
        gate.left();
        assert!(!gate.composing());
        assert_eq!(gate.finished_by(true, true), None);
        // one that was a command already is still not one twice
        gate.heard(&preedit("ㅌ"));
        assert_eq!(gate.held_back(&preedit("ㅌ"), false), Some("ㅌ"));
        gate.left();
        assert_eq!(gate.held_back(&Ime::Commit("ㅌ".into()), true), Some(""));
    }

    #[test]
    fn a_syllable_that_is_cut_off_is_known_to_be_one() {
        let mut gate = ImeGate::default();
        assert!(!gate.composing());
        gate.heard(&preedit("하"));
        assert!(gate.composing());
        assert!(gate.finished_by(true, true).is_some());
        assert!(!gate.composing());
    }

    #[test]
    fn a_letter_that_is_a_command_never_waits_in_the_input_method() {
        let mut gate = ImeGate::default();
        assert_eq!(gate.switch(false, false), Some(false));
        // one that came before it was off is not held back either
        assert_eq!(gate.held_back(&preedit("ㅌ"), true), None, "text");
        assert_eq!(gate.held_back(&preedit(""), false), None);
        assert_eq!(gate.held_back(&Ime::Commit("ㅌ".into()), false), None);
        assert_eq!(gate.held_back(&preedit("ㅌ"), false), Some("ㅌ"));
        // the next key was there before it was off: no letter comes twice
        for more in [preedit("타"), preedit(""), Ime::Commit("타".into())] {
            gate.heard(&more);
            assert_eq!(gate.held_back(&more, false), Some(""), "{more:?}");
            assert_eq!(gate.held_back(&more, true), Some(""), "{more:?}");
        }
        gate.heard(&Ime::Disabled);
        assert_eq!(gate.held_back(&preedit("ㅌ"), true), None, "a new one");
        assert_eq!(gate.switch(true, false), None);
        assert_eq!(gate.switch(false, false), None);
        assert_eq!(gate.switch(false, true), Some(true));
        // a question over a half made syllable: its answer comes first
        gate.heard(&preedit("하"));
        assert_eq!(gate.switch(false, false), Some(false));
    }

    #[test]
    fn a_commit_or_a_disabled_input_method_ends_the_composition() {
        for end in [Ime::Commit("하".into()), Ime::Disabled] {
            let mut gate = ImeGate::default();
            gate.heard(&preedit("하"));
            gate.heard(&end);
            assert_eq!(gate.switch(true, true), Some(false), "{end:?}");
        }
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

    fn ch(s: &str) -> Key {
        Key::Character(s.into())
    }

    const ALT: GuiMods = GuiMods {
        ctrl: false,
        alt: true,
        shift: false,
    };

    /// The events for a key on macOS.
    fn mac(logical: Key, base: Key, code: KeyCode, cmd: bool, mods: GuiMods) -> Vec<Event> {
        let key = typed_key(&logical, &base, PhysicalKey::Code(code), cmd, mods, true);
        key_events(&key, mods, KeyState::Pressed)
    }

    fn pressed(c: char, m: KeyModifiers) -> Vec<Event> {
        vec![Event::Key(KeyEvent::new_with_kind(
            CtCode::Char(c),
            m,
            KeyEventKind::Press,
        ))]
    }

    /// What winit reports for the left Option: the logical key has no
    /// Option in it, only Shift.
    #[test]
    fn with_option_as_alt_the_base_key_arrives_and_is_alt() {
        let alt = KeyModifiers::ALT;
        assert_eq!(
            mac(ch("j"), ch("j"), KeyCode::KeyJ, false, ALT),
            pressed('j', alt)
        );
        let shift = GuiMods { shift: true, ..ALT };
        assert_eq!(
            mac(ch("F"), ch("f"), KeyCode::KeyF, false, shift),
            pressed('F', alt | KeyModifiers::SHIFT)
        );
    }

    /// Not what winit reports with option-as-alt (see above): the base key
    /// decides even if a symbol or a dead key came through.
    #[test]
    fn an_option_symbol_still_gives_the_base_key() {
        let alt = KeyModifiers::ALT;
        assert_eq!(
            mac(ch("∆"), ch("j"), KeyCode::KeyJ, false, ALT),
            pressed('j', alt)
        );
        assert_eq!(
            mac(ch("ƒ"), ch("f"), KeyCode::KeyF, false, ALT),
            pressed('f', alt)
        );
        // Option+e starts an accent: a dead key
        assert_eq!(
            mac(Key::Dead(Some('´')), ch("e"), KeyCode::KeyE, false, ALT),
            pressed('e', alt)
        );
        // symbols too (Alt+= selects the same extension)
        assert_eq!(
            mac(ch("≠"), ch("="), KeyCode::Equal, false, ALT),
            pressed('=', alt)
        );
    }

    #[test]
    fn option_shift_capitalizes_the_base_letter_and_keeps_a_shifted_symbol() {
        let mods = GuiMods { shift: true, ..ALT };
        let both = KeyModifiers::ALT | KeyModifiers::SHIFT;
        assert_eq!(
            mac(ch("Ï"), ch("f"), KeyCode::KeyF, false, mods),
            pressed('F', both)
        );
        // winit's option-as-alt gives the shifted symbol
        assert_eq!(
            mac(ch("+"), ch("="), KeyCode::Equal, false, mods),
            pressed('+', both)
        );
    }

    #[test]
    fn option_shift_on_a_letter_without_one_capital_stays_one_press() {
        // German ß: its uppercase is the two letters SS
        let mods = GuiMods { shift: true, ..ALT };
        let both = KeyModifiers::ALT | KeyModifiers::SHIFT;
        assert_eq!(
            mac(ch("¿"), ch("ß"), KeyCode::Minus, false, mods),
            pressed('ß', both)
        );
    }

    #[test]
    fn option_on_another_script_uses_the_key_on_the_keyboard() {
        let alt = KeyModifiers::ALT;
        assert_eq!(
            mac(ch("ф"), ch("ф"), KeyCode::KeyA, false, ALT),
            pressed('a', alt)
        );
        assert_eq!(
            mac(ch("é"), ch("é"), KeyCode::Digit2, false, ALT),
            pressed('2', alt)
        );
        // Korean jamo stay: the app reads them as the Latin chord, unless the
        // user bound the jamo
        assert_eq!(
            mac(ch("ㅓ"), ch("ㅓ"), KeyCode::KeyJ, false, ALT),
            pressed('ㅓ', alt)
        );
        // not a letter or digit key: what the layout says
        assert_eq!(
            mac(ch("ö"), ch("ö"), KeyCode::Semicolon, false, ALT),
            pressed('ö', alt)
        );
    }

    #[test]
    fn command_keys_are_not_text() {
        let none = GuiMods::default();
        for (s, code) in [
            ("c", KeyCode::KeyC),
            ("q", KeyCode::KeyQ),
            ("v", KeyCode::KeyV),
        ] {
            assert!(mac(ch(s), ch(s), code, true, none).is_empty(), "Cmd+{s}");
            assert!(
                mac(ch(s), ch(s), code, true, ALT).is_empty(),
                "Cmd+Option+{s}"
            );
        }
        let space = Key::Named(NamedKey::Space);
        assert!(mac(space.clone(), space, KeyCode::Space, true, none).is_empty());
    }

    #[test]
    fn plain_keys_and_named_keys_are_unchanged() {
        let none = GuiMods::default();
        let n = KeyModifiers::NONE;
        assert_eq!(
            mac(ch("f"), ch("f"), KeyCode::KeyF, false, none),
            pressed('f', n)
        );
        assert_eq!(
            mac(ch("한"), ch("ㅎ"), KeyCode::KeyG, false, none),
            pressed('한', n)
        );
        let f7 = Key::Named(NamedKey::F7);
        assert_eq!(
            mac(f7.clone(), f7, KeyCode::F7, false, ALT),
            vec![Event::Key(KeyEvent::new_with_kind(
                CtCode::F(7),
                KeyModifiers::ALT,
                KeyEventKind::Press
            ))]
        );
    }

    #[test]
    fn other_systems_keep_the_typed_character() {
        // AltGr is Ctrl+Alt on Windows: AltGr+q types @ on a German keyboard
        let altgr = GuiMods { ctrl: true, ..ALT };
        let q = PhysicalKey::Code(KeyCode::KeyQ);
        assert_eq!(
            typed_key(&ch("@"), &ch("q"), q, false, altgr, false),
            GuiKey::Text("@".into())
        );
        // the Super key is not Cmd there
        assert_eq!(
            typed_key(&ch("q"), &ch("q"), q, true, GuiMods::default(), false),
            GuiKey::Text("q".into())
        );
    }

    /// The modifiers with Option down on the left, the right or both.
    fn option(state: ModifiersState, left: bool, right: bool) -> GuiMods {
        held_mods(state | ModifiersState::ALT, left, right, true)
    }

    fn left() -> GuiMods {
        option(ModifiersState::empty(), true, false)
    }

    fn right() -> GuiMods {
        option(ModifiersState::empty(), false, true)
    }

    fn typed(events: &[Event]) -> String {
        let (mut value, mut cursor) = (String::new(), 0);
        for ev in events {
            if let Event::Key(k) = ev {
                crate::dialog::input_key(&mut value, &mut cursor, *k);
            }
        }
        value
    }

    #[test]
    fn the_left_option_is_alt() {
        assert_eq!(
            mac(ch("j"), ch("j"), KeyCode::KeyJ, false, left()),
            pressed('j', KeyModifiers::ALT)
        );
    }

    /// Under `OptionAsAlt::OnlyLeft` winit leaves the right Option's event as
    /// macOS made it: the logical key is what the layout types.
    #[test]
    fn the_right_option_types_the_layouts_character_into_a_text_field() {
        // German Option+L
        let events = mac(ch("@"), ch("l"), KeyCode::KeyL, false, right());
        assert_eq!(events, pressed('@', KeyModifiers::NONE));
        assert_eq!(typed(&events), "@");
        // German Option+Shift+7
        let shifted = option(ModifiersState::SHIFT, false, true);
        let events = mac(ch("\\"), ch("7"), KeyCode::Digit7, false, shifted);
        assert_eq!(events, pressed('\\', KeyModifiers::SHIFT));
        assert_eq!(typed(&events), "\\");
        // a space typed before the key is let go
        let space = Key::Named(NamedKey::Space);
        let events = mac(space.clone(), space, KeyCode::Space, false, right());
        assert_eq!(typed(&events), " ");
    }

    /// The left Option on a key that would start an accent: winit has put
    /// the key on the keyboard in its place, so it is a chord like any other.
    #[test]
    fn a_left_option_on_a_dead_key_position_is_a_chord() {
        assert_eq!(
            mac(ch("e"), ch("e"), KeyCode::KeyE, false, left()),
            pressed('e', KeyModifiers::ALT)
        );
    }

    /// The right Option's dead key gives no key event at all: with the input
    /// method on (the gate keeps it so) winit queues none while composing.
    /// The accent and its letter come as a composition, with no chord.
    #[test]
    fn a_right_option_accent_is_composed_and_committed() {
        let mut gate = ImeGate::default();
        assert_eq!(gate.switch(right().alt, true), None, "stays on");
        gate.heard(&preedit("´"));
        gate.heard(&preedit(""));
        gate.heard(&Ime::Commit("é".into()));
        assert_eq!(gate.switch(right().alt, true), None);
        assert_eq!(typed(&super::super::input::ime_commit_events("é")), "é");
    }

    #[test]
    fn only_the_left_option_turns_the_input_method_off() {
        let mut gate = ImeGate::default();
        assert_eq!(gate.switch(right().alt, true), None);
        let both = option(ModifiersState::empty(), true, true);
        assert_eq!(gate.switch(both.alt, true), Some(false));
        // the left one let go, the right one still down
        assert_eq!(gate.switch(right().alt, true), Some(true));
    }

    #[test]
    fn both_options_are_alt() {
        let both = option(ModifiersState::empty(), true, true);
        assert_eq!(
            mac(ch("l"), ch("l"), KeyCode::KeyL, false, both),
            pressed('l', KeyModifiers::ALT)
        );
    }

    /// A remapper or a synthetic event may set neither side.
    #[test]
    fn an_option_of_unknown_side_is_alt() {
        assert!(option(ModifiersState::empty(), false, false).alt);
    }

    #[test]
    fn ctrl_with_the_right_option_is_ctrl_alone() {
        let m = option(ModifiersState::CONTROL, false, true);
        assert!(m.ctrl && !m.alt);
    }

    #[test]
    fn the_right_option_raises_no_alt_key_list() {
        use super::super::input::modifier_events;
        let none = GuiMods::default();
        assert!(modifier_events(none, right()).is_empty());
        // pressing the left one too is Alt going down, letting it go up
        assert_eq!(
            modifier_events(right(), option(ModifiersState::empty(), true, true)),
            modifier_events(none, ALT)
        );
        assert_eq!(modifier_events(left(), right()), modifier_events(ALT, none));
    }

    #[test]
    fn other_systems_have_alt_on_either_side() {
        for (l, r) in [(true, false), (false, true), (true, true)] {
            let m = held_mods(ModifiersState::ALT, l, r, false);
            assert!(m.alt, "{l} {r}");
        }
        // AltGr on Windows: Ctrl+Alt, as it was
        let altgr = ModifiersState::ALT | ModifiersState::CONTROL;
        assert_eq!(held_mods(altgr, false, true, false), gui_mods(altgr));
    }

    /// winit's `Modifiers` cannot be built with a side down here.
    struct Sides(ModifiersKeyState, ModifiersKeyState);

    impl ModifierSides for Sides {
        fn state(&self) -> ModifiersState {
            ModifiersState::ALT
        }
        fn lalt_state(&self) -> ModifiersKeyState {
            self.0
        }
        fn ralt_state(&self) -> ModifiersKeyState {
            self.1
        }
    }

    const UP: ModifiersKeyState = ModifiersKeyState::Unknown;
    const DOWN: ModifiersKeyState = ModifiersKeyState::Pressed;

    /// Nothing is down.
    struct Nothing;

    impl ModifierSides for Nothing {
        fn state(&self) -> ModifiersState {
            ModifiersState::empty()
        }
        fn lalt_state(&self) -> ModifiersKeyState {
            UP
        }
        fn ralt_state(&self) -> ModifiersKeyState {
            UP
        }
    }

    /// The flags of a mouse event may name no side.
    #[test]
    fn the_side_of_option_is_kept_while_it_is_not_told() {
        let mut held = Held::default();
        held.changed(&Sides(UP, DOWN));
        assert!(!held.mods(true).alt, "the right one");
        held.changed(&Sides(UP, UP));
        assert!(!held.mods(true).alt, "the mouse moved");
        assert!(!held.keeps_ime_off(true));
        held.changed(&Sides(DOWN, DOWN));
        held.changed(&Sides(UP, UP));
        assert!(held.mods(true).alt, "both");
        // let go: the next one is of no known side again
        held.changed(&Nothing);
        held.changed(&Sides(UP, UP));
        assert!(held.mods(true).alt, "a remapper");
        // and one side for the other
        held.changed(&Sides(UP, DOWN));
        held.changed(&Sides(DOWN, UP));
        assert!(held.mods(true).alt, "left");
        assert!(held.state().alt_key());
    }

    /// winit says nothing of a key that was down before the window had the
    /// focus: the first letter with it would stay with the input method.
    #[test]
    fn an_option_down_as_the_window_comes_back_keeps_the_input_method_off() {
        let mut held = Held::default();
        held.returned(Some((true, false)));
        assert!(held.keeps_ime_off(true));
        assert!(!held.mods(true).alt, "no key list for it");
        assert!(!held.keeps_ime_off(false), "elsewhere it is never off");
        // still down when it is asked again, then let go: winit is silent
        held.asked_again(|| Some((true, false)));
        assert!(held.keeps_ime_off(true));
        held.asked_again(|| None);
        assert!(!held.keeps_ime_off(true));
        // the left one is let go, the right one is still down
        held.returned(Some((true, true)));
        held.asked_again(|| Some((false, true)));
        assert!(!held.keeps_ime_off(true));
        // what winit tells counts from then on, and nobody is asked
        for (told, off) in [(&Sides(DOWN, UP), true), (&Sides(UP, DOWN), false)] {
            held.returned(Some((true, false)));
            held.changed(told);
            assert_eq!(held.keeps_ime_off(true), off);
            held.asked_again(|| panic!("asked"));
        }
        // the right one types accents; none, and one of no known side
        for (option, off) in [
            (Some((false, true)), false),
            (Some((true, true)), true),
            (Some((false, false)), true),
            (None, false),
        ] {
            held.left();
            held.returned(option);
            assert_eq!(held.keeps_ime_off(true), off, "{option:?}");
        }
    }

    #[test]
    fn nothing_is_held_once_the_window_has_lost_the_focus() {
        let mut held = Held::default();
        held.changed(&Sides(DOWN, UP));
        held.left();
        assert_eq!(held.mods(true), GuiMods::default());
        assert!(!held.keeps_ime_off(true) && held.state().is_empty());
        held.returned(Some((true, false)));
        held.left();
        assert!(!held.keeps_ime_off(true));
    }

    #[test]
    fn the_held_sides_are_read_the_right_way_round() {
        use ModifiersKeyState::{Pressed, Unknown};
        for (left, right, alt) in [(Pressed, Unknown, true), (Unknown, Pressed, false)] {
            let mut held = Held::default();
            held.changed(&Sides(left, right));
            assert_eq!(held.mods(true).alt, alt, "{left:?} {right:?}");
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn winit_treats_only_the_left_option_as_alt() {
        use winit::platform::macos::OptionAsAlt;
        assert_eq!(OPTION_AS_ALT, OptionAsAlt::OnlyLeft);
    }
}
