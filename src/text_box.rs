//! A field for a text of several lines, as the forms have it (the commit form
//! of the Git pane, what an action of a plugin asks for).

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthChar;

/// Text of several lines with a cursor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextBox {
    pub(crate) text: Vec<char>,
    pub(crate) cursor: usize,
    /// Columns it was drawn with last: up and down go by the rows as drawn.
    pub(crate) width: usize,
}

impl TextBox {
    pub fn new(text: &str) -> TextBox {
        let text: Vec<char> = text.chars().filter(|c| *c != '\r').collect();
        TextBox {
            cursor: text.len(),
            text,
            width: 60,
        }
    }

    pub fn text(&self) -> String {
        self.text.iter().collect()
    }

    /// The rows on the screen, from and to: a long line takes several. The
    /// line break belongs to none.
    pub(crate) fn rows(&self) -> Vec<(usize, usize)> {
        let mut rows = Vec::new();
        let (mut from, mut used) = (0, 0);
        for (i, c) in self.text.iter().enumerate() {
            if *c == '\n' {
                rows.push((from, i));
                (from, used) = (i + 1, 0);
                continue;
            }
            let wide = c.width().unwrap_or(0);
            if used + wide > self.width.max(2) {
                rows.push((from, i));
                (from, used) = (i, 0);
            }
            used += wide;
        }
        rows.push((from, self.text.len()));
        rows
    }

    /// The row the cursor is on, among `rows`.
    fn row(&self, rows: &[(usize, usize)]) -> usize {
        rows.iter()
            .rposition(|(from, _)| *from <= self.cursor)
            .unwrap_or(0)
    }

    /// Columns from `from` to `to`.
    fn columns(&self, from: usize, to: usize) -> usize {
        let wide = |c: &char| c.width().unwrap_or(0);
        self.text[from..to].iter().map(wide).sum()
    }

    /// Move `by` rows, about in the same column; false: there is none.
    pub fn move_rows(&mut self, by: isize) -> bool {
        let rows = self.rows();
        let row = self.row(&rows);
        let Some(&(from, to)) = row.checked_add_signed(by).and_then(|to| rows.get(to)) else {
            return false;
        };
        let column = self.columns(rows[row].0, self.cursor);
        // (at the end of a row that goes on, the cursor is on the next one)
        let goes_on = to < self.text.len() && self.text[to] != '\n';
        let last = if goes_on { to.max(from + 1) - 1 } else { to };
        self.cursor = (from..=last)
            .take_while(|at| self.columns(from, *at) <= column)
            .last()
            .unwrap_or(from);
        true
    }

    pub fn key(&mut self, key: &KeyEvent) {
        let rows = self.rows();
        let (from, to) = rows[self.row(&rows)];
        let chord = KeyModifiers::CONTROL | KeyModifiers::ALT;
        match key.code {
            KeyCode::Enter => self.insert('\n'),
            KeyCode::Char(c) if !key.modifiers.intersects(chord) && !c.is_control() => {
                self.insert(c)
            }
            KeyCode::Backspace if self.cursor > 0 => {
                self.cursor -= 1;
                self.text.remove(self.cursor);
            }
            KeyCode::Delete if self.cursor < self.text.len() => {
                self.text.remove(self.cursor);
            }
            KeyCode::Left => self.cursor = self.cursor.saturating_sub(1),
            KeyCode::Right => self.cursor = (self.cursor + 1).min(self.text.len()),
            KeyCode::Home => self.cursor = from,
            KeyCode::End => self.cursor = to,
            _ => {}
        }
    }

    /// In one piece: a letter at a time would move the rest each time.
    pub fn insert_all(&mut self, text: &str) {
        let at = self.cursor;
        self.text.splice(at..at, text.chars());
        self.cursor = at + text.chars().count();
    }

    fn insert(&mut self, c: char) {
        self.text.insert(self.cursor, c);
        self.cursor += 1;
    }

    /// Its size in UTF-8.
    pub fn bytes(&self) -> usize {
        self.text.iter().map(|c| c.len_utf8()).sum()
    }

    /// Another text, with the cursor at its end.
    pub fn set(&mut self, text: &str) {
        *self = TextBox {
            width: self.width,
            ..TextBox::new(text)
        };
    }

    /// The columns it is to be drawn with.
    pub fn set_width(&mut self, width: usize) {
        self.width = width.max(2);
    }

    /// The `rows` rows around the cursor, each behind ` │ `, and the one of
    /// them that the cursor is on. It is seen where the box has the keys.
    pub fn lines(&self, rows: usize, focused: bool, base: Style) -> (Vec<Line<'static>>, usize) {
        let all = self.rows();
        let at = self.row(&all);
        let rows = rows.max(1);
        let first = (at + 1).saturating_sub(rows);
        let part = |a: usize, b: usize| self.text[a..b].iter().collect::<String>();
        let line = |i: usize| {
            let mut spans = vec![Span::raw(" │ ")];
            match all.get(i) {
                Some(&(from, to)) if i == at && focused => {
                    let next = (self.cursor + 1).min(to).max(self.cursor);
                    let under = part(self.cursor, next);
                    let under = if under.is_empty() { " ".into() } else { under };
                    let (before, after) = (part(from, self.cursor), part(next, to));
                    spans.extend(with_cursor(before, under, after, base));
                }
                Some(&(from, to)) => spans.push(Span::raw(part(from, to))),
                None => {}
            }
            Line::from(spans)
        };
        ((first..first + rows).map(line).collect(), at - first)
    }
}

/// The spans of a line with the cursor on the cell `under`.
pub fn with_cursor(
    before: String,
    under: String,
    after: String,
    base: Style,
) -> Vec<Span<'static>> {
    vec![
        Span::raw(before),
        Span::styled(under, base.add_modifier(crate::dialog::CARET)),
        Span::raw(after),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_is_taken_out_and_put_in_where_the_cursor_is() {
        let mut b = TextBox::new("한글\r\n끝");
        assert_eq!(b.text(), "한글\n끝");
        let mut key = |code: KeyCode| {
            b.key(&code.into());
            b.text()
        };
        key(KeyCode::Home);
        assert_eq!(key(KeyCode::Backspace), "한글끝");
        assert_eq!(key(KeyCode::Delete), "한글");
        assert_eq!(key(KeyCode::Delete), "한글");
        key(KeyCode::Left);
        assert_eq!(key(KeyCode::Enter), "한\n글");
        key(KeyCode::Right);
        assert_eq!(key(KeyCode::Char('!')), "한\n글!");
        // a chord is no text
        b.key(&KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL));
        assert_eq!(b.text(), "한\n글!");
    }

    #[test]
    fn the_rows_around_the_cursor_are_drawn() {
        let mut b = TextBox::new("a\nb\nc한");
        b.set_width(10);
        let texts = |b: &TextBox, rows: usize, focused: bool| {
            let (lines, at) = b.lines(rows, focused, Style::default());
            let text = |l: &Line| {
                l.spans
                    .iter()
                    .map(|s| s.content.as_ref())
                    .collect::<String>()
            };
            (lines.iter().map(text).collect::<Vec<_>>(), at)
        };
        let want = |rows: &[&str], at| (rows.iter().map(|r| r.to_string()).collect::<Vec<_>>(), at);
        assert_eq!(texts(&b, 2, false), want(&[" │ b", " │ c한"], 1));
        // (the cell of the cursor behind the text)
        assert_eq!(texts(&b, 2, true), want(&[" │ b", " │ c한 "], 1));
        assert_eq!(
            texts(&b, 4, false),
            want(&[" │ a", " │ b", " │ c한", " │ "], 2)
        );
        assert_eq!(b.bytes(), 8);
        b.set("다시");
        assert_eq!((b.text().as_str(), b.cursor, b.width), ("다시", 2, 10));
    }
}
