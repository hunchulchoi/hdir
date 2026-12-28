//! Paths that came from another program: a drop onto a terminal is pasted
//! there as text. Pure: what the text may mean, and the keys it is when it
//! means nothing of the kind.

use ratatui::crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use std::path::{Path, PathBuf};

/// A longer paste is not a drop.
pub const MAX_TEXT: usize = 64 * 1024;
const MAX_PATHS: usize = 1000;

/// The ways `text` can be read as a list of absolute paths, the likeliest
/// first; none when it is something else. `windows`: paths with a drive
/// letter, where `\` separates and does not escape. Whether the paths exist
/// is for the caller.
pub fn readings(text: &str, windows: bool) -> Vec<Vec<PathBuf>> {
    if text.len() > MAX_TEXT || text.contains(['\0', '\x1b']) {
        return Vec::new();
    }
    let mut found: Vec<Vec<PathBuf>> = Vec::new();
    let mut add = |words: Vec<String>| {
        if words.is_empty() || words.len() > MAX_PATHS {
            return;
        }
        let paths: Option<Vec<PathBuf>> = words.iter().map(|w| path_of(w, windows)).collect();
        if let Some(paths) = paths
            && !found.contains(&paths)
        {
            found.push(paths);
        }
    };
    // as a shell splits it: quoted or escaped, one path after another
    if let Some(words) = split(text, windows) {
        add(words);
    }
    // one path to a line, nothing quoted inside it (spaces and all)
    add(text
        .split(['\r', '\n'])
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(|l| unwrapped(l).to_string())
        .collect());
    found
}

/// `line` without the one pair of quotes around it.
fn unwrapped(line: &str) -> &str {
    ['"', '\'']
        .iter()
        .find_map(|&q| line.strip_prefix(q)?.strip_suffix(q))
        .unwrap_or(line)
}

/// The words of `text`; `None` when a quote or an escape is left open.
fn split(text: &str, windows: bool) -> Option<Vec<String>> {
    let mut words = Vec::new();
    let mut word: Option<String> = None;
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match c {
            ' ' | '\t' | '\r' | '\n' => words.extend(word.take()),
            // a name may hold `'`: there only a quote that starts a word is one
            '"' | '\'' if !windows || word.is_none() => {
                let word = word.get_or_insert_default();
                loop {
                    match chars.next()? {
                        end if end == c => break,
                        '\\' if c == '"' && !windows => match chars.next()? {
                            e @ ('"' | '\\' | '$' | '`') => word.push(e),
                            e => word.extend(['\\', e]),
                        },
                        other => word.push(other),
                    }
                }
            }
            '\\' if !windows => word.get_or_insert_default().push(chars.next()?),
            other => word.get_or_insert_default().push(other),
        }
    }
    words.extend(word);
    Some(words)
}

/// The path a word names, if it is an absolute one of something that has a
/// name (a lone root is nothing to drop).
fn path_of(word: &str, windows: bool) -> Option<PathBuf> {
    let (bytes, uri) = match word.strip_prefix("file://") {
        Some(rest) => {
            let rest = rest.strip_prefix("localhost").unwrap_or(rest);
            if !rest.starts_with('/') {
                return None;
            }
            (decoded(rest, windows)?, true)
        }
        None => (word.as_bytes().to_vec(), false),
    };
    // a name after the root, and no `.` or `..` anywhere: what is copied
    // is what the path says
    let named = |rest: &[u8]| {
        let parts = || rest.split(|&b| b == b'/' || (windows && b == b'\\'));
        parts().any(|part| !part.is_empty()) && !parts().any(|part| matches!(part, b"." | b".."))
    };
    let start = if windows {
        // (`file:///C:/x`: the slash before the drive is the address's)
        let skip = usize::from(uri);
        match bytes.get(skip..)? {
            [drive, b':', b'\\' | b'/', rest @ ..] if drive.is_ascii_alphabetic() => {
                if !named(rest) {
                    return None;
                }
                skip
            }
            [b'\\', b'\\', rest @ ..] if !uri && named(rest) => 0,
            _ => return None,
        }
    } else {
        if bytes.first() != Some(&b'/') || !named(&bytes) {
            return None;
        }
        0
    };
    os_path(bytes[start..].to_vec())
}

fn decoded(text: &str, windows: bool) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len());
    let mut bytes = text.bytes();
    while let Some(b) = bytes.next() {
        if b != b'%' {
            out.push(b);
            continue;
        }
        let mut digit = || char::from(bytes.next()?).to_digit(16);
        let byte = u8::try_from(digit()? * 16 + digit()?).ok()?;
        // (a separator that is written so is part of no name)
        if byte == 0 || byte == b'/' || (windows && byte == b'\\') {
            return None;
        }
        out.push(byte);
    }
    Some(out)
}

#[cfg(unix)]
fn os_path(bytes: Vec<u8>) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    Some(std::ffi::OsString::from_vec(bytes).into())
}

#[cfg(not(unix))]
fn os_path(bytes: Vec<u8>) -> Option<PathBuf> {
    String::from_utf8(bytes).ok().map(PathBuf::from)
}

/// Why dropped files cannot go into a folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Blocked {
    /// One of them lies in it already.
    Here,
    /// It is this dropped folder, or inside it.
    IntoItself(PathBuf),
}

/// `dest` and the dropped `sources` (with: is it a folder), all as the disk
/// spells them: links above them resolved.
pub fn blocked(dest: &Path, sources: &[(PathBuf, bool)]) -> Option<Blocked> {
    let inside = sources
        .iter()
        .find(|(p, folder)| *folder && dest.starts_with(p));
    if let Some((p, _)) = inside {
        return Some(Blocked::IntoItself(p.clone()));
    }
    let here = sources.iter().any(|(p, _)| p.parent() == Some(dest));
    here.then_some(Blocked::Here)
}

/// The keys `text` is to a terminal that does not say what was pasted: as
/// crossterm reads those bytes in raw mode.
pub fn keys(text: &str) -> Vec<Event> {
    let ctrl = |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL);
    let plain = |code| KeyEvent::new(code, KeyModifiers::NONE);
    text.chars()
        .map(|c| {
            Event::Key(match c {
                '\r' => plain(KeyCode::Enter),
                '\t' => plain(KeyCode::Tab),
                '\x7f' => plain(KeyCode::Backspace),
                '\x1b' => plain(KeyCode::Esc),
                '\0' => ctrl(' '),
                '\x01'..='\x1a' => ctrl(char::from(c as u8 - 1 + b'a')),
                '\x1c'..='\x1f' => ctrl(char::from(c as u8 - 0x1c + b'4')),
                c if c.is_uppercase() => KeyEvent::new(KeyCode::Char(c), KeyModifiers::SHIFT),
                c => plain(KeyCode::Char(c)),
            })
        })
        .collect()
}

/// How a text begins that comes letter by letter (on the console of Windows,
/// which has no word for a paste).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Start {
    /// As a path of Windows: a drive or a share, with or without a quote.
    Path,
    /// It may yet be one.
    Unclear,
    Other,
}

pub fn start_of(text: &str) -> Start {
    let slash = |c: char| matches!(c, '\\' | '/');
    let mut chars = text.strip_prefix(['"', '\'']).unwrap_or(text).chars();
    match (chars.next(), chars.next(), chars.next()) {
        (None, ..) => Start::Unclear,
        (Some('\\'), None, _) | (Some('\\'), Some('\\'), None) => Start::Unclear,
        (Some('\\'), Some('\\'), Some(c)) if !slash(c) => Start::Path,
        (Some(drive), None, _) | (Some(drive), Some(':'), None) if drive.is_ascii_alphabetic() => {
            Start::Unclear
        }
        (Some(drive), Some(':'), Some(c)) if drive.is_ascii_alphabetic() && slash(c) => Start::Path,
        _ => Start::Other,
    }
}

/// The character of a text that `key` is, if it is one: the way back from
/// [`keys`].
pub fn letter(key: &KeyEvent) -> Option<char> {
    if key.kind == KeyEventKind::Release {
        return None;
    }
    let plain = key.modifiers.is_empty();
    // (what a layout has on AltGr comes with both)
    let alt_gr = key.modifiers - KeyModifiers::SHIFT == KeyModifiers::CONTROL | KeyModifiers::ALT;
    match key.code {
        KeyCode::Char(c) if plain || alt_gr || key.modifiers == KeyModifiers::SHIFT => Some(c),
        KeyCode::Enter if plain => Some('\r'),
        KeyCode::Tab if plain => Some('\t'),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unix(text: &str) -> Vec<Vec<PathBuf>> {
        readings(text, false)
    }

    fn paths(list: &[&str]) -> Vec<PathBuf> {
        list.iter().map(PathBuf::from).collect()
    }

    #[track_caller]
    fn first(text: &str, want: &[&str]) {
        assert_eq!(unix(text).first(), Some(&paths(want)), "{text:?}");
    }

    #[track_caller]
    fn windows(text: &str, want: &[&str]) {
        let found = readings(text, true);
        assert_eq!(found.first(), Some(&paths(want)), "{text:?}");
    }

    #[test]
    fn paths_apart_by_spaces_or_lines() {
        first("/a/b", &["/a/b"]);
        first("/a/b ", &["/a/b"]);
        first("/a/b /c/d\n", &["/a/b", "/c/d"]);
        first("/a/b\r/c/d\r\n/e", &["/a/b", "/c/d", "/e"]);
    }

    #[test]
    fn quoted_names_keep_spaces_quotes_and_korean() {
        first("'/a/b c' '/한글 파일.txt' ", &["/a/b c", "/한글 파일.txt"]);
        first("\"/a/it's here\"", &["/a/it's here"]);
        first("'/a/it'\\''s here'", &["/a/it's here"]);
        first("\"/a/say \\\"hi\\\"\"", &["/a/say \"hi\""]);
        first("'/a/say \"hi\"'", &["/a/say \"hi\""]);
    }

    #[test]
    fn a_backslash_keeps_a_space_as_macos_terminals_send_it() {
        first(
            "/a/b\\ c.txt /d/\\(1\\)\\ e\\'f ",
            &["/a/b c.txt", "/d/(1) e'f"],
        );
        first("/a/한글\\ 이름", &["/a/한글 이름"]);
    }

    #[test]
    fn a_line_sent_as_it_is_is_one_path_too() {
        // (no reading splits this: "b" is no absolute path)
        assert_eq!(unix("/a/My b\n"), [paths(&["/a/My b"])]);
        assert_eq!(unix("/a/it's"), [paths(&["/a/it's"])]);
        // both can be meant: split first, the whole line after it
        assert_eq!(unix("/a /b"), [paths(&["/a", "/b"]), paths(&["/a /b"])]);
    }

    #[test]
    fn file_addresses_are_decoded() {
        first(
            "file:///a/b%20c\nfile://localhost/%ED%95%9C%EA%B8%80",
            &["/a/b c", "/한글"],
        );
        assert!(unix("file://elsewhere/a").is_empty());
        assert!(unix("file:///a%2").is_empty());
        assert!(unix("file:///a%00b").is_empty());
        assert!(unix("https://example.com/a").is_empty());
    }

    #[test]
    fn windows_paths_keep_their_backslashes() {
        windows(
            r#""C:\Users\me\My Files\a.txt""#,
            &[r"C:\Users\me\My Files\a.txt"],
        );
        windows(
            r#"C:\a\b.txt "D:\c d\한글.txt""#,
            &[r"C:\a\b.txt", r"D:\c d\한글.txt"],
        );
        windows(r"C:\Users\O'Brien\a", &[r"C:\Users\O'Brien\a"]);
        windows(r"\\host\share\a", &[r"\\host\share\a"]);
        windows("file:///C:/x%20y", &["C:/x y"]);
        assert!(readings(r"C:\", true).is_empty());
        assert!(readings(r"C:a", true).is_empty());
        assert!(readings("/a/b", true).is_empty());
    }

    #[test]
    fn anything_else_is_no_list_of_paths() {
        for text in [
            "", "  \n", "q", "ls /tmp", "a/b", "./a", "~/a", "/", "//", "/..", "'/open\n",
            "/a\x1b[A",
        ] {
            assert!(unix(text).is_empty(), "{text:?}");
        }
        assert!(unix(&format!("/{}", "a".repeat(MAX_TEXT))).is_empty());
    }

    #[test]
    fn a_dot_or_two_anywhere_is_no_dropped_path() {
        for text in [
            "/a/./b",
            "/a/../b",
            "/a/b/..",
            "/./a",
            "file:///a/%2E%2E/b",
            "'/a/..'",
        ] {
            assert!(unix(text).is_empty(), "{text:?}");
        }
        assert!(readings(r"C:\a\..\b", true).is_empty());
        assert!(readings(r"C:\a\.", true).is_empty());
        first("/a/..b/.c/d..", &["/a/..b/.c/d.."]);
    }

    #[test]
    fn a_separator_written_as_a_number_is_refused() {
        assert!(unix("file:///a%2Fb").is_empty());
        assert!(unix("file:///a%2fb").is_empty());
        assert!(readings("file:///C:/a%5Cb", true).is_empty());
        assert!(readings("file:///C:/a%2Fb", true).is_empty());
        // (elsewhere `\` is a letter of a name)
        first("file:///a%5Cb", &["/a\\b"]);
    }

    #[test]
    fn the_control_bytes_are_control_keys() {
        let ctrl = |c| Event::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL));
        assert_eq!(
            keys("\0\x1c\x1d\x1e\x1f"),
            [ctrl(' '), ctrl('4'), ctrl('5'), ctrl('6'), ctrl('7')]
        );
    }

    #[test]
    fn a_paste_is_the_keys_it_would_have_been() {
        let key = |code, mods| Event::Key(KeyEvent::new(code, mods));
        let none = KeyModifiers::NONE;
        assert_eq!(
            keys("aB한 \r\n\t\x7f\x01\x1b"),
            [
                key(KeyCode::Char('a'), none),
                key(KeyCode::Char('B'), KeyModifiers::SHIFT),
                key(KeyCode::Char('한'), none),
                key(KeyCode::Char(' '), none),
                key(KeyCode::Enter, none),
                key(KeyCode::Char('j'), KeyModifiers::CONTROL),
                key(KeyCode::Tab, none),
                key(KeyCode::Backspace, none),
                key(KeyCode::Char('a'), KeyModifiers::CONTROL),
                key(KeyCode::Esc, none),
            ]
        );
    }

    #[test]
    fn a_path_of_windows_is_known_by_its_first_letters() {
        for text in [
            "", "\"", "'", "'C:", "C", "\"C", "C:", "\"C:", "\\", "\\\\", "\"\\\\",
        ] {
            assert_eq!(start_of(text), Start::Unclear, "{text:?}");
        }
        for text in [
            "C:\\",
            "'C:\\",
            "c:/",
            "\"D:\\a b\"",
            "\\\\nas\\x",
            "\"\\\\n",
        ] {
            assert_eq!(start_of(text), Start::Path, "{text:?}");
        }
        for text in [
            "jj", "C:x", "\\u", "\\\\\\", "1:", ":", " C", "\"\"", "/a", "한:",
        ] {
            assert_eq!(start_of(text), Start::Other, "{text:?}");
        }
    }

    #[test]
    fn the_letters_of_keys_are_the_text_again() {
        let text = "\"C:\\Users\\한글 A's.txt\" \\\\nas\\b\t\r";
        let back: Option<String> = keys(text)
            .iter()
            .map(|e| match e {
                Event::Key(key) => letter(key),
                _ => None,
            })
            .collect();
        assert_eq!(back.as_deref(), Some(text));
        let key = |code, modifiers| KeyEvent::new(code, modifiers);
        let both = KeyModifiers::CONTROL | KeyModifiers::ALT;
        assert_eq!(letter(&key(KeyCode::Char('@'), both)), Some('@'));
        for no in [
            key(KeyCode::Char('c'), KeyModifiers::CONTROL),
            key(KeyCode::Char('c'), KeyModifiers::ALT),
            key(KeyCode::Esc, KeyModifiers::NONE),
            key(KeyCode::Down, KeyModifiers::NONE),
            KeyEvent::new_with_kind(
                KeyCode::Char('c'),
                KeyModifiers::NONE,
                KeyEventKind::Release,
            ),
        ] {
            assert_eq!(letter(&no), None, "{no:?}");
        }
    }
}
