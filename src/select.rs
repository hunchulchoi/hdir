//! Text on the screen chosen by dragging the mouse (HDIR-423): from one cell
//! to another as a text runs, but only within the place the drag began in.
//! Pure; see docs/mouse.md.

use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::Modifier;
use unicode_width::UnicodeWidthStr;

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Selection {
    area: Rect,
    from: Position,
    to: Position,
    /// What was there when it was last drawn; `None` after it changed.
    text: Option<String>,
}

impl Selection {
    /// From a cell of `area`, which is cut to the screen later.
    pub(crate) fn new(area: Rect, from: Position) -> Selection {
        Selection {
            area,
            from,
            to: from,
            text: None,
        }
    }

    /// Up to `to`, or as near to it as its place reaches.
    pub(crate) fn reach(&mut self, to: Position) {
        self.to = to;
        self.text = None;
    }

    /// What is chosen, as it was drawn.
    pub(crate) fn text(&self) -> Option<&str> {
        self.text.as_deref().filter(|t| !t.is_empty())
    }

    pub(crate) fn area(&self) -> Rect {
        self.area
    }

    /// Where it began.
    pub(crate) fn from(&self) -> Position {
        self.from
    }

    /// Shows it on `buf`, its colours the other way round. `false`: something
    /// else is there now, so that it is not what was chosen any more. `wraps`:
    /// the text of this row of the screen goes on in the next one.
    pub(crate) fn lay(&mut self, buf: &mut Buffer, wraps: impl Fn(u16) -> bool) -> bool {
        let mut text = String::new();
        let rows = self.rows(buf);
        let last = rows.last().map(|(y, ..)| *y);
        for &(y, left, right) in &rows {
            let mut x = left;
            let line = text.len();
            while x < right {
                // (it may be pasted into a shell)
                let symbol = buf[(x, y)].symbol().chars();
                let seen: String = symbol.filter(|c| !unseen(*c)).collect();
                text.push_str(&seen);
                x = x.saturating_add(seen.width().max(1) as u16);
            }
            if last == Some(y) || !wraps(y) {
                text.truncate(line + text[line..].trim_end_matches(' ').len());
            }
            if last != Some(y) && !wraps(y) {
                text.push('\n');
            }
        }
        if self.text.as_ref().is_some_and(|was| *was != text) {
            return false;
        }
        for (y, left, right) in rows {
            for x in left..right {
                buf[(x, y)].modifier.toggle(Modifier::REVERSED);
            }
        }
        self.text = Some(text);
        true
    }

    /// The cells on `buf`, row by row: `(row, first column, column after the
    /// last)`. Half a wide character is all of it.
    fn rows(&self, buf: &Buffer) -> Vec<(u16, u16, u16)> {
        let area = self.area.intersection(buf.area);
        if area.is_empty() {
            return Vec::new();
        }
        let near = |p: Position| {
            let x = p.x.clamp(area.left(), area.right() - 1);
            (p.y.clamp(area.top(), area.bottom() - 1), x)
        };
        let (a, b) = (near(self.from), near(self.to));
        let (first, last) = (a.min(b), a.max(b));
        let wide = |x: u16, y: u16| buf[(x, y)].symbol().width() > 1;
        let row = |y: u16| {
            let mut left = if y == first.0 { first.1 } else { area.left() };
            let mut right = if y == last.0 {
                last.1 + 1
            } else {
                area.right()
            };
            if left > area.left() && wide(left - 1, y) {
                left -= 1;
            }
            if right < area.right() && wide(right - 1, y) {
                right += 1;
            }
            (y, left, right)
        };
        (first.0..=last.0).map(row).collect()
    }
}

/// What steers a terminal, turns text around, or stands for the cursor.
fn unseen(c: char) -> bool {
    c.is_control() || crate::shellpane::screen::turns_text(c) || c == crate::ui::CARET
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(x: u16, y: u16) -> Position {
        Position::new(x, y)
    }

    /// What is chosen in `rows`, and the rows with its cells as `#`.
    fn drag(rows: &[&str], area: Rect, from: Position, to: Position) -> (String, Vec<String>) {
        let mut buf = Buffer::with_lines(rows.iter().copied());
        let mut chosen = Selection::new(area, from);
        chosen.reach(to);
        assert!(chosen.lay(&mut buf, |_| false));
        let shot = (0..buf.area.height).map(|y| {
            let on = |x: u16| buf[(x, y)].modifier.contains(Modifier::REVERSED);
            let mark = |x| if on(x) { '#' } else { '.' };
            (0..buf.area.width).map(mark).collect()
        });
        (chosen.text().unwrap_or("").to_string(), shot.collect())
    }

    const ROWS: [&str; 4] = ["abcdef", "ghijkl", "mn    ", "stuvwx"];
    const ALL: Rect = Rect::new(0, 0, 6, 4);

    #[test]
    fn it_runs_as_a_text_from_the_first_cell_to_the_last() {
        let (text, shot) = drag(&ROWS, ALL, at(4, 0), at(1, 3));
        assert_eq!(text, "ef\nghijkl\nmn\nst");
        assert_eq!(shot, ["....##", "######", "######", "##...."]);
        // the other way round it is the same
        assert_eq!(drag(&ROWS, ALL, at(1, 3), at(4, 0)).0, text);
        let (text, shot) = drag(&ROWS, ALL, at(4, 1), at(2, 1));
        assert_eq!(text, "ijk");
        assert_eq!(shot[1], "..###.");
    }

    #[test]
    fn it_stays_in_the_place_it_began_in() {
        let right = Rect::new(3, 0, 3, 3);
        let (text, shot) = drag(&ROWS, right, at(4, 0), at(0, 3));
        assert_eq!(text, "ef\njkl\n");
        assert_eq!(shot, ["....##", "...###", "...#..", "......"]);
        let (text, _) = drag(&ROWS, right, at(4, 1), at(90, 1));
        assert_eq!(text, "kl");
        // a place that is larger than the screen, or beside it
        let more = Rect::new(0, 0, u16::MAX, u16::MAX);
        assert_eq!(drag(&ROWS, more, at(4, 2), at(500, 500)).0, "\nstuvwx");
        let beside = Rect::new(20, 20, 5, 5);
        assert_eq!(drag(&ROWS, beside, at(21, 21), at(23, 21)).0, "");
        let none = Rect::new(2, 2, 0, 0);
        assert_eq!(drag(&ROWS, none, at(2, 2), at(3, 3)).0, "");
    }

    #[test]
    fn half_a_wide_letter_is_all_of_it() {
        let rows = ["a한글b", "가나다"];
        let all = Rect::new(0, 0, 6, 2);
        let (text, shot) = drag(&rows, all, at(2, 0), at(3, 0));
        assert_eq!(text, "한글");
        assert_eq!(shot[0], ".####.");
        assert_eq!(drag(&rows, all, at(3, 1), at(5, 1)).0, "나다");
        assert_eq!(drag(&rows, all, at(5, 0), at(0, 1)).0, "b\n가");
    }

    #[test]
    fn a_row_that_goes_on_in_the_next_one_is_one_line() {
        let mut buf = Buffer::with_lines(["abcd  ", "efgh  "]);
        let mut chosen = Selection::new(Rect::new(0, 0, 6, 2), at(0, 0));
        chosen.reach(at(5, 1));
        // (a cell that was the other way round before is seen as well)
        buf[(0, 0)].modifier = Modifier::REVERSED;
        assert!(chosen.lay(&mut buf, |row| row == 0));
        assert_eq!(buf[(0, 0)].modifier, Modifier::empty());
        assert_eq!(chosen.text(), Some("abcd  efgh"));
    }

    /// It may be pasted into a shell.
    #[test]
    fn what_cannot_be_seen_is_not_copied() {
        let mut buf = Buffer::with_lines(["abcd"]);
        for (x, symbol) in [
            (0, "a\u{1b}"),
            (1, "\u{202e}b"),
            (2, "\r"),
            (3, "d\u{200d}"),
        ] {
            buf[(x, 0)].set_symbol(symbol);
        }
        let mut chosen = Selection::new(Rect::new(0, 0, 4, 1), at(0, 0));
        chosen.reach(at(3, 0));
        assert!(chosen.lay(&mut buf, |_| false));
        // (what joins two signs into one belongs to the text)
        assert_eq!(chosen.text(), Some("abd\u{200d}"));
    }

    #[test]
    fn it_ends_when_something_else_is_there() {
        let mut chosen = Selection::new(ALL, at(0, 0));
        assert_eq!(chosen.text(), None, "never drawn");
        chosen.reach(at(2, 0));
        let lay = |chosen: &mut Selection, rows: [&str; 4]| {
            chosen.lay(&mut Buffer::with_lines(rows), |_| false)
        };
        assert!(lay(&mut chosen, ROWS));
        assert!(lay(&mut chosen, ROWS));
        // (beside it anything may change)
        assert!(lay(&mut chosen, ["abcXXX", "", "", ""]));
        assert_eq!(chosen.text(), Some("abc"));
        assert!(!lay(&mut chosen, ["aXcdef", "", "", ""]));
        // farther is another text, and no change
        chosen.reach(at(3, 0));
        assert_eq!(chosen.text(), None);
        assert!(lay(&mut chosen, ROWS));
        assert_eq!(chosen.text(), Some("abcd"));
    }
}
