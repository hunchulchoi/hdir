//! What a terminal sends to the program in it (xterm): for keys, for pasted
//! text and for the questions a program asks. Pure: nothing is read or
//! written here.

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

const ESC: u8 = 0x1b;
/// Around a paste, so that the shell does not run its lines one by one.
const PASTE_START: &[u8] = b"\x1b[200~";
const PASTE_END: &[u8] = b"\x1b[201~";

/// The bytes a terminal sends for `key`. `application_cursor` is the mode a
/// program such as vim turns on for the arrows. `None`: a key release, a
/// modifier alone, or a key a terminal has no bytes for.
pub fn encode(key: &KeyEvent, application_cursor: bool) -> Option<Vec<u8>> {
    let m = key.modifiers;
    // Cmd and the Windows key belong to the system
    if key.kind == KeyEventKind::Release || m.intersects(KeyModifiers::SUPER | KeyModifiers::HYPER)
    {
        return None;
    }
    let shift = m.contains(KeyModifiers::SHIFT);
    let alt = m.intersects(KeyModifiers::ALT | KeyModifiers::META);
    let ctrl = m.contains(KeyModifiers::CONTROL);
    // xterm's number for a combination of modifiers
    let param = 1 + u8::from(shift) + 2 * u8::from(alt) + 4 * u8::from(ctrl);
    // keys of one or two bytes take Alt as an ESC in front
    let prefixed = |bytes: &[u8]| {
        let mut v = Vec::with_capacity(bytes.len() + 1);
        if alt {
            v.push(ESC);
        }
        v.extend_from_slice(bytes);
        v
    };
    // `CSI n ~`
    let tilde = |n: u8| match param {
        1 => format!("\x1b[{n}~").into_bytes(),
        _ => format!("\x1b[{n};{param}~").into_bytes(),
    };
    // a key named by a letter: `CSI A`, `SS3 A` or `CSI 1;m A`
    let letter = |c: char, ss3: bool| match param {
        1 if ss3 => format!("\x1bO{c}").into_bytes(),
        1 => format!("\x1b[{c}").into_bytes(),
        _ => format!("\x1b[1;{param}{c}").into_bytes(),
    };
    Some(match key.code {
        // Windows names AltGr so: the character is what was typed
        KeyCode::Char(c) if cfg!(windows) && ctrl && alt && !c.is_ascii_alphabetic() => {
            c.encode_utf8(&mut [0; 4]).as_bytes().to_vec()
        }
        KeyCode::Char(c) if ctrl => prefixed(&[control(c)?]),
        KeyCode::Char(c) => prefixed(c.encode_utf8(&mut [0; 4]).as_bytes()),
        KeyCode::Null => prefixed(&[0]),
        KeyCode::Enter => prefixed(b"\r"),
        KeyCode::Backspace if ctrl => prefixed(&[0x08]),
        KeyCode::Backspace => prefixed(&[0x7f]),
        KeyCode::Tab if shift => prefixed(b"\x1b[Z"),
        KeyCode::Tab => prefixed(b"\t"),
        KeyCode::BackTab => prefixed(b"\x1b[Z"),
        KeyCode::Esc => prefixed(&[ESC]),
        KeyCode::Up => letter('A', application_cursor),
        KeyCode::Down => letter('B', application_cursor),
        KeyCode::Right => letter('C', application_cursor),
        KeyCode::Left => letter('D', application_cursor),
        KeyCode::Home => letter('H', application_cursor),
        KeyCode::End => letter('F', application_cursor),
        KeyCode::Insert => tilde(2),
        KeyCode::Delete => tilde(3),
        KeyCode::PageUp => tilde(5),
        KeyCode::PageDown => tilde(6),
        KeyCode::F(n @ 1..=4) => letter(char::from(b'P' + n - 1), true),
        KeyCode::F(n @ 5..=12) => tilde([15, 17, 18, 19, 20, 21, 23, 24][usize::from(n - 5)]),
        _ => return None,
    })
}

/// The byte Ctrl makes of a character.
fn control(c: char) -> Option<u8> {
    Some(match c {
        'a'..='z' | 'A'..='Z' => c.to_ascii_lowercase() as u8 & 0x1f,
        // crossterm reports the bytes 0x1c to 0x1f, which Ctrl+\ ] ^ _ make,
        // as Ctrl+4 to Ctrl+7; the other digits are xterm's
        '@' | ' ' | '2' => 0,
        '[' | '3' => ESC,
        '\\' | '4' => 0x1c,
        ']' | '5' => 0x1d,
        '^' | '6' => 0x1e,
        '_' | '7' | '/' => 0x1f,
        '?' | '8' => 0x7f,
        _ => return None,
    })
}

/// The bytes for pasted `text`. Control characters except tab and newline
/// are removed, so no escape is left in it: a paste cannot end its own
/// brackets and have the rest run as a command. Not `bracketed`, newlines
/// are sent as Enter.
pub fn paste(text: &str, bracketed: bool) -> Vec<u8> {
    let newline = if bracketed { '\n' } else { '\r' };
    let mut out = Vec::with_capacity(text.len() + PASTE_START.len() + PASTE_END.len());
    if bracketed {
        out.extend_from_slice(PASTE_START);
    }
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        let c = match c {
            '\r' => {
                chars.next_if_eq(&'\n');
                newline
            }
            '\n' => newline,
            '\t' => c,
            c if c.is_control() => continue,
            c => c,
        };
        out.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes());
    }
    if bracketed {
        out.extend_from_slice(PASTE_END);
    }
    out
}

/// The answer to a question a program asked with a CSI sequence, which the
/// screen parser leaves to us. `private` and `second` are the bytes between
/// `ESC [` and the parameters; `cursor` is (row, column) from 0.
pub fn answer(
    private: Option<u8>,
    second: Option<u8>,
    params: &[&[u16]],
    action: char,
    cursor: (u16, u16),
) -> Option<Vec<u8>> {
    if second.is_some() {
        return None;
    }
    let first = match params {
        [] => 0,
        [one] => one.first().copied().unwrap_or(0),
        _ => return None,
    };
    let text = match (private, action, first) {
        // "are you all right?"
        (None, 'n', 5) => "\x1b[0n".to_string(),
        // where the cursor is
        (None, 'n', 6) => format!(
            "\x1b[{};{}R",
            u32::from(cursor.0) + 1,
            u32::from(cursor.1) + 1
        ),
        // what kind of terminal: a VT100 with the advanced video option
        (None, 'c', 0) => "\x1b[?1;2c".to_string(),
        (Some(b'>'), 'c', 0) => "\x1b[>0;0;0c".to_string(),
        _ => return None,
    };
    Some(text.into_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::crossterm::event::ModifierKeyCode;

    const NONE: KeyModifiers = KeyModifiers::NONE;
    const CTRL: KeyModifiers = KeyModifiers::CONTROL;
    const ALT: KeyModifiers = KeyModifiers::ALT;
    const SHIFT: KeyModifiers = KeyModifiers::SHIFT;

    fn k(code: KeyCode, m: KeyModifiers) -> Option<Vec<u8>> {
        encode(&KeyEvent::new(code, m), false)
    }

    fn app(code: KeyCode, m: KeyModifiers) -> Option<Vec<u8>> {
        encode(&KeyEvent::new(code, m), true)
    }

    fn b(s: &str) -> Option<Vec<u8>> {
        Some(s.as_bytes().to_vec())
    }

    #[test]
    fn characters_are_sent_as_utf8() {
        for c in ['a', 'Z', ' ', '\\', '"', '\'', '한', 'ㅎ', '₩', '🦀'] {
            assert_eq!(k(KeyCode::Char(c), NONE), b(&c.to_string()), "{c:?}");
        }
        assert_eq!(k(KeyCode::Char('A'), SHIFT), b("A"));
    }

    #[test]
    fn ctrl_letters_and_symbols_are_control_bytes() {
        for (c, byte) in ('a'..='z').zip(1u8..) {
            assert_eq!(k(KeyCode::Char(c), CTRL), Some(vec![byte]), "{c}");
            let upper = c.to_ascii_uppercase();
            assert_eq!(k(KeyCode::Char(upper), CTRL | SHIFT), Some(vec![byte]));
        }
        for (c, byte) in [
            ('@', 0),
            (' ', 0),
            ('[', 27),
            ('\\', 28),
            (']', 29),
            ('^', 30),
            ('_', 31),
            ('?', 127),
        ] {
            assert_eq!(k(KeyCode::Char(c), CTRL), Some(vec![byte]), "{c}");
        }
    }

    #[test]
    fn ctrl_digits_cover_what_crossterm_reports_for_ctrl_backslash_and_friends() {
        // the byte 0x1c arrives as Ctrl+4, 0x1d as Ctrl+5 and so on: without
        // these Ctrl+\ (quit) would never reach the shell
        for (c, byte) in [('4', 28), ('5', 29), ('6', 30), ('7', 31)] {
            assert_eq!(k(KeyCode::Char(c), CTRL), Some(vec![byte]), "{c}");
        }
        assert_eq!(k(KeyCode::Char('/'), CTRL), Some(vec![31]));
    }

    #[test]
    fn ctrl_without_a_form_gives_nothing() {
        for c in ['1', '0', ';', '한'] {
            assert_eq!(k(KeyCode::Char(c), CTRL), None, "{c}");
        }
    }

    #[test]
    fn alt_puts_escape_in_front() {
        assert_eq!(k(KeyCode::Char('b'), ALT), b("\x1bb"));
        assert_eq!(k(KeyCode::Char('한'), ALT), b("\x1b한"));
        assert_eq!(k(KeyCode::Char('c'), ALT | CTRL), Some(vec![27, 3]));
        assert_eq!(k(KeyCode::Enter, ALT), b("\x1b\r"));
        assert_eq!(k(KeyCode::Backspace, ALT), b("\x1b\x7f"));
        assert_eq!(k(KeyCode::Esc, ALT), b("\x1b\x1b"));
    }

    #[test]
    fn enter_backspace_tab_and_escape() {
        assert_eq!(k(KeyCode::Enter, NONE), b("\r"));
        assert_eq!(k(KeyCode::Enter, SHIFT), b("\r"));
        assert_eq!(k(KeyCode::Backspace, NONE), b("\x7f"));
        assert_eq!(k(KeyCode::Backspace, CTRL), b("\x08"));
        assert_eq!(k(KeyCode::Tab, NONE), b("\t"));
        assert_eq!(k(KeyCode::Tab, SHIFT), b("\x1b[Z"));
        assert_eq!(k(KeyCode::BackTab, SHIFT), b("\x1b[Z"));
        assert_eq!(k(KeyCode::Esc, NONE), b("\x1b"));
        assert_eq!(k(KeyCode::Null, NONE), Some(vec![0]));
    }

    #[test]
    fn arrows_follow_the_application_cursor_mode_and_carry_modifiers() {
        for (code, c) in [
            (KeyCode::Up, 'A'),
            (KeyCode::Down, 'B'),
            (KeyCode::Right, 'C'),
            (KeyCode::Left, 'D'),
            (KeyCode::Home, 'H'),
            (KeyCode::End, 'F'),
        ] {
            assert_eq!(k(code, NONE), b(&format!("\x1b[{c}")));
            assert_eq!(app(code, NONE), b(&format!("\x1bO{c}")));
            // with modifiers it is CSI in both modes
            for (m, n) in [
                (SHIFT, 2),
                (ALT, 3),
                (SHIFT | ALT, 4),
                (CTRL, 5),
                (CTRL | SHIFT, 6),
                (CTRL | ALT, 7),
                (CTRL | ALT | SHIFT, 8),
            ] {
                let want = b(&format!("\x1b[1;{n}{c}"));
                assert_eq!(k(code, m), want);
                assert_eq!(app(code, m), want);
            }
        }
    }

    #[test]
    fn editing_keys_are_numbered() {
        for (code, n) in [
            (KeyCode::Insert, 2),
            (KeyCode::Delete, 3),
            (KeyCode::PageUp, 5),
            (KeyCode::PageDown, 6),
        ] {
            assert_eq!(k(code, NONE), b(&format!("\x1b[{n}~")));
            assert_eq!(app(code, NONE), b(&format!("\x1b[{n}~")));
            assert_eq!(k(code, CTRL), b(&format!("\x1b[{n};5~")));
        }
    }

    #[test]
    fn function_keys() {
        let plain = [
            "\x1bOP", "\x1bOQ", "\x1bOR", "\x1bOS", "\x1b[15~", "\x1b[17~", "\x1b[18~", "\x1b[19~",
            "\x1b[20~", "\x1b[21~", "\x1b[23~", "\x1b[24~",
        ];
        for (n, want) in (1u8..).zip(plain) {
            assert_eq!(k(KeyCode::F(n), NONE), b(want), "F{n}");
            assert_eq!(app(KeyCode::F(n), NONE), b(want), "F{n}");
        }
        assert_eq!(k(KeyCode::F(1), SHIFT), b("\x1b[1;2P"));
        assert_eq!(k(KeyCode::F(4), CTRL), b("\x1b[1;5S"));
        assert_eq!(k(KeyCode::F(5), ALT), b("\x1b[15;3~"));
        assert_eq!(k(KeyCode::F(12), CTRL | SHIFT), b("\x1b[24;6~"));
        assert_eq!(k(KeyCode::F(13), NONE), None);
        assert_eq!(k(KeyCode::F(0), NONE), None);
    }

    #[test]
    fn releases_lone_modifiers_and_unknown_keys_give_nothing() {
        let mut up = KeyEvent::new(KeyCode::Char('a'), NONE);
        up.kind = KeyEventKind::Release;
        assert_eq!(encode(&up, false), None);
        up.kind = KeyEventKind::Repeat;
        assert_eq!(encode(&up, false), b("a"));
        for code in [
            KeyCode::Modifier(ModifierKeyCode::LeftShift),
            KeyCode::CapsLock,
            KeyCode::NumLock,
            KeyCode::PrintScreen,
            KeyCode::Menu,
            KeyCode::KeypadBegin,
        ] {
            assert_eq!(k(code, NONE), None, "{code:?}");
        }
        // Cmd and the Windows key belong to the system
        assert_eq!(k(KeyCode::Char('c'), KeyModifiers::SUPER), None);
    }

    #[test]
    fn a_bracketed_paste_is_wrapped() {
        assert_eq!(
            paste("ls 'a b' \"한글\"\n\tx", true),
            "\x1b[200~ls 'a b' \"한글\"\n\tx\x1b[201~".as_bytes()
        );
        assert_eq!(paste("", true), b"\x1b[200~\x1b[201~");
    }

    #[test]
    fn a_pasted_end_mark_cannot_end_the_paste() {
        for text in [
            "a\x1b[201~b",
            // removing the inner mark once would leave a new one
            "a\x1b[20\x1b[201~1~rm -rf x\n",
            "a\x1b\x1b[201~[201~b",
            "\u{9b}201~x",
            "\x1b\x00[201~",
            "\x1b[\r201~",
        ] {
            let got = paste(text, true);
            let inner = &got[6..got.len() - 6];
            assert!(got.starts_with(b"\x1b[200~") && got.ends_with(b"\x1b[201~"));
            let inner = std::str::from_utf8(inner).unwrap();
            assert!(!inner.contains('\x1b'), "{text:?} -> {inner:?}");
            assert!(!inner.contains('\u{9b}'), "{text:?} -> {inner:?}");
        }
    }

    #[test]
    fn a_plain_paste_turns_newlines_into_returns() {
        assert_eq!(paste("a\nb\r\nc\rd", false), b"a\rb\rc\rd");
        assert_eq!(paste("a\nb\r\nc\rd", true), b"\x1b[200~a\nb\nc\nd\x1b[201~");
    }

    #[test]
    fn pasted_control_characters_are_removed() {
        let text = "a\x03\x04\x1a\x00\x7f\u{85}\u{9b}\x1bb\tc";
        assert_eq!(paste(text, false), b"ab\tc");
        assert_eq!(paste(text, true), b"\x1b[200~ab\tc\x1b[201~");
    }

    #[test]
    fn questions_are_answered() {
        let at = (2, 9);
        let ask = |private, params: &[&[u16]], c| answer(private, None, params, c, at);
        assert_eq!(ask(None, &[&[5]], 'n'), b("\x1b[0n"));
        assert_eq!(ask(None, &[&[6]], 'n'), b("\x1b[3;10R"));
        assert_eq!(ask(None, &[&[0]], 'c'), b("\x1b[?1;2c"));
        assert_eq!(ask(None, &[], 'c'), b("\x1b[?1;2c"));
        assert_eq!(ask(Some(b'>'), &[&[0]], 'c'), b("\x1b[>0;0;0c"));
        // an answer echoed back must not be answered again
        assert_eq!(ask(Some(b'?'), &[&[1], &[2]], 'c'), None);
        assert_eq!(ask(None, &[&[1]], 'c'), None);
        assert_eq!(ask(None, &[&[7]], 'n'), None);
        assert_eq!(ask(Some(b'?'), &[&[6]], 'n'), None);
        assert_eq!(answer(Some(b'>'), Some(b'$'), &[&[0]], 'c', at), None);
        assert_eq!(ask(None, &[&[6]], 'x'), None);
    }
}
