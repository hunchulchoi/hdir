//! Symbols that an old Windows console draws two cells wide (HDIR-378).
//!
//! hdir lays its screen out with one cell for each of its symbols (`·`, `…`,
//! `→`). The old console (conhost) gives some of them two with an East Asian
//! font, and the letter after such a symbol is hidden. Which ones depends on
//! the font and not on the code page, so the console is asked. Those are
//! replaced by plain ones in the finished frame. Windows Terminal draws all
//! of them one cell wide, and nothing is replaced there.

use ratatui::Frame;
use ratatui::buffer::Buffer;

use crate::app::App;

/// The symbols hdir draws, and the plain one for each: one cell in every
/// font. A name on the screen is replaced too (`a·b` is shown as `a|b`), so
/// the plain one is, where one reads well, a character that no file name of
/// Windows can have.
pub const PLAIN: [(char, char); 61] = [
    ('·', '|'),
    ('…', '>'),
    ('⋯', '>'),
    ('→', '>'),
    ('←', '<'),
    ('↑', '^'),
    ('↓', 'v'),
    // ahead of and behind the upstream, in a panel's title
    ('⇡', '^'),
    ('⇣', 'v'),
    ('⇧', 'S'),
    ('⇄', ':'),
    ('↔', ':'),
    ('↻', '@'),
    ('⏎', '<'),
    ('›', '>'),
    ('▸', '>'),
    ('▲', '^'),
    ('▼', 'v'),
    // (`*` before a name is a selected row)
    ('★', ':'),
    ('■', '#'),
    ('●', '*'),
    ('○', 'o'),
    ('•', '*'),
    ('✓', 'v'),
    ('✗', 'x'),
    ('×', '*'),
    ('≠', '*'),
    ('−', '-'),
    ('—', '-'),
    // for a byte that is no text
    ('\u{fffd}', '?'),
    // the same key
    ('₩', '\\'),
    ('─', '-'),
    ('│', '|'),
    ('┌', '+'),
    ('┐', '+'),
    ('└', '+'),
    ('┘', '+'),
    ('├', '+'),
    ('┤', '+'),
    ('┬', '+'),
    ('┴', '+'),
    ('┼', '+'),
    ('═', '='),
    ('║', '|'),
    ('╔', '+'),
    ('╗', '+'),
    ('╚', '+'),
    ('╝', '+'),
    ('╠', '+'),
    ('╣', '+'),
    ('╦', '+'),
    ('╩', '+'),
    ('╬', '+'),
    ('█', '#'),
    ('▀', '"'),
    ('▄', '_'),
    ('░', '.'),
    ('▒', ':'),
    ('▓', '%'),
    ('▏', '|'),
    ('▌', '|'),
];

/// The symbols to replace, with their plain ones: those for which `width`
/// says another width than one cell. None at all when it cannot say.
#[cfg_attr(not(windows), allow(dead_code))]
fn wide_by(mut width: impl FnMut(char) -> Option<u16>) -> Vec<(char, char)> {
    let mut wide = Vec::new();
    for pair in PLAIN {
        match width(pair.0) {
            Some(1) => {}
            Some(_) => wide.push(pair),
            None => return Vec::new(),
        }
    }
    wide
}

/// The symbols to replace on the console that is the standard output. Empty
/// where that is no console, and on other systems. (Windows Terminal is
/// asked too: an old console opened from it has its `WT_SESSION`.)
pub fn wide_here() -> Vec<(char, char)> {
    #[cfg(windows)]
    if let Some(screen) = windows::Hidden::new() {
        return wide_by(|c| screen.width(c));
    }
    Vec::new()
}

/// Draw the app with the symbols of `wide` replaced: every frame that goes
/// to the terminal.
pub fn draw(app: &mut App, frame: &mut Frame, wide: &[(char, char)]) {
    app.draw(frame);
    replace(frame.buffer_mut(), wide);
}

/// Replace the symbols of `wide` in the finished frame.
fn replace(buffer: &mut Buffer, wide: &[(char, char)]) {
    if wide.is_empty() {
        return;
    }
    for cell in &mut buffer.content {
        let mut chars = cell.symbol().chars();
        let (Some(c), None) = (chars.next(), chars.next()) else {
            continue;
        };
        if !c.is_ascii()
            && let Some((_, plain)) = wide.iter().find(|(w, _)| *w == c)
        {
            cell.set_char(*plain);
        }
    }
}

#[cfg(windows)]
mod windows {
    use windows_sys::Win32::Foundation::{
        CloseHandle, GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::System::Console::{
        CONSOLE_SCREEN_BUFFER_INFO, CONSOLE_TEXTMODE_BUFFER, COORD, CreateConsoleScreenBuffer,
        GetConsoleMode, GetConsoleScreenBufferInfo, GetStdHandle, STD_OUTPUT_HANDLE,
        SetConsoleCursorPosition, WriteConsoleW,
    };

    /// A screen buffer of the console that is never shown: what is written to
    /// it, its cursor and its mode are its own.
    pub struct Hidden(HANDLE);

    impl Hidden {
        /// `None`: the standard output is no console.
        pub fn new() -> Option<Hidden> {
            let mut mode = 0;
            // SAFETY: a standard handle, or one that is an error to use; the
            // mode is written to a local.
            let console = unsafe { GetConsoleMode(GetStdHandle(STD_OUTPUT_HANDLE), &mut mode) };
            if console == 0 {
                return None;
            }
            // SAFETY: no security attributes and no data; the handle is closed
            // on drop.
            let screen = unsafe {
                CreateConsoleScreenBuffer(
                    GENERIC_READ | GENERIC_WRITE,
                    0,
                    std::ptr::null(),
                    CONSOLE_TEXTMODE_BUFFER,
                    std::ptr::null(),
                )
            };
            (screen != INVALID_HANDLE_VALUE && !screen.is_null()).then_some(Hidden(screen))
        }

        /// How far the cursor goes for `c`.
        pub fn width(&self, c: char) -> Option<u16> {
            let mut units = [0; 2];
            let units = c.encode_utf16(&mut units);
            let mut written = 0;
            // SAFETY: plain data, for which zeros are valid.
            let mut info: CONSOLE_SCREEN_BUFFER_INFO = unsafe { std::mem::zeroed() };
            // SAFETY: an open screen buffer, and pointers to locals that
            // outlive the calls, with the length of `units`.
            let done = unsafe {
                SetConsoleCursorPosition(self.0, COORD { X: 0, Y: 0 }) != 0
                    && WriteConsoleW(
                        self.0,
                        units.as_ptr(),
                        units.len() as u32,
                        &mut written,
                        std::ptr::null(),
                    ) != 0
                    && GetConsoleScreenBufferInfo(self.0, &mut info) != 0
            };
            let at = info.dwCursorPosition;
            (done && at.Y == 0)
                .then(|| u16::try_from(at.X).ok())
                .flatten()
        }
    }

    impl Drop for Hidden {
        fn drop(&mut self) {
            // SAFETY: the handle made in `new`, closed once.
            unsafe { CloseHandle(self.0) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::layout::Rect;
    use std::collections::HashSet;
    use unicode_width::UnicodeWidthChar;

    #[test]
    fn every_symbol_and_its_plain_one_take_the_cell_hdir_counts() {
        let mut seen = HashSet::new();
        for (symbol, plain) in PLAIN {
            assert!(seen.insert(symbol), "{symbol} twice");
            assert_eq!(symbol.width(), Some(1), "{symbol}");
            assert!(plain.is_ascii_graphic(), "{symbol}");
        }
    }

    #[test]
    fn only_what_the_console_draws_wide_is_replaced() {
        assert!(wide_by(|_| Some(1)).is_empty());
        let wide = wide_by(|c| Some(if "·→".contains(c) { 2 } else { 1 }));
        assert_eq!(wide, [('·', '|'), ('→', '>')]);
    }

    #[test]
    fn the_arrows_of_the_git_title_have_plain_ones() {
        let wide = wide_by(|c| Some(if "⇡⇣".contains(c) { 2 } else { 1 }));
        assert_eq!(wide, [('⇡', '^'), ('⇣', 'v')]);
    }

    #[test]
    fn a_console_that_does_not_answer_changes_nothing() {
        assert!(wide_by(|_| None).is_empty());
        // nor one that stops answering
        let mut left = 3;
        let wide = wide_by(|_| {
            left -= 1;
            (left > 0).then_some(2)
        });
        assert!(wide.is_empty());
    }

    fn buffer(text: &str) -> Buffer {
        let mut b = Buffer::empty(Rect::new(0, 0, 24, 1));
        b.set_string(0, 0, text, ratatui::style::Style::new().bold());
        b
    }

    #[test]
    fn a_frame_keeps_its_cells_and_styles() {
        let mut b = buffer("3개 · 업데이트 → a…");
        replace(&mut b, &[('·', '|'), ('…', '>')]);
        assert_eq!(b, buffer("3개 | 업데이트 → a>"));
    }

    /// The marks of one column stay apart: of the folder comparison, of git, a
    /// favorite and a selected row, of the sorting and of lists that go on;
    /// and Shift is no Ctrl in a hint (`⇧Tab`, `^Tab`).
    #[test]
    fn marks_at_the_same_place_stay_different() {
        for marks in ["→←=≠!?·", "M+R?!·●", "★* ", "↑↓", "▲▼", "✓✗", "⇧^"]
        {
            let shown = |c| PLAIN.iter().find(|(s, _)| *s == c).map_or(c, |(_, p)| *p);
            let all: HashSet<char> = marks.chars().map(shown).collect();
            assert_eq!(all.len(), marks.chars().count(), "{marks}");
        }
    }

    #[test]
    fn a_symbol_in_a_longer_cluster_stays() {
        let mut b = buffer("a·\u{301}b");
        let before = b.clone();
        replace(&mut b, &PLAIN);
        assert_eq!(b, before);
    }

    #[test]
    fn nothing_wide_leaves_the_frame_alone() {
        let mut b = buffer("· … → e\u{301}");
        let before = b.clone();
        replace(&mut b, &[]);
        assert_eq!(b, before);
    }
}
