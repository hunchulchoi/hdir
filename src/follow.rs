//! The core of the log follow pane (`tail -f`): turns raw chunks of bytes
//! into clean lines in a bounded ring, with a regex filter, a search and a
//! following / paused view. No IO and no clock here.

use std::collections::VecDeque;
use std::ops::Range;

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use regex::{Regex, RegexBuilder};
use unicode_width::UnicodeWidthChar;

/// Lines kept; the oldest go first.
pub const MAX_LINES: usize = 10_000;
/// Text kept, over all lines.
pub const MAX_BYTES: usize = 8 * 1024 * 1024;
/// One line is cut here (the cut is marked with `…`); the rest up to the
/// newline is dropped.
pub const MAX_LINE_BYTES: usize = 4096;
const TAB: usize = 8;
/// What a pattern may cost to compile (bytes).
const REGEX_LIMIT: usize = 1 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineKind {
    Text,
    /// Made by the pane (file replaced, truncated, bytes skipped); it always
    /// passes the filter.
    Marker,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    pub text: String,
    pub kind: LineKind,
    /// The last line, still being written.
    open: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputKind {
    Filter,
    Search,
}

/// The text being typed for a filter or a search.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Input {
    pub kind: InputKind,
    pub text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Seq {
    #[default]
    None,
    /// After ESC.
    Esc,
    /// `ESC [` ... up to a final byte.
    Csi,
    /// `ESC ]`, `ESC P`, ... up to BEL or `ESC \`.
    Str,
    /// ESC inside such a string (maybe the end of it).
    StrEsc,
    /// `ESC` + intermediate bytes (`ESC ( 0`).
    Nf,
}

/// Columns moved by one Left/Right press.
const HSTEP: usize = 8;

#[derive(Debug)]
pub struct Follow {
    lines: VecDeque<Line>,
    /// Sequence number of `lines[0]`; the n-th line ever made has number n.
    base: u64,
    /// Sequence numbers of the lines that pass the filter, ascending.
    shown: VecDeque<u64>,
    /// Text bytes of the closed lines.
    bytes: usize,

    // decoder state, kept across chunks
    pending: Vec<u8>,
    esc: Seq,
    cr: bool,
    cut: bool,
    cur_w: usize,

    filter: Option<(String, Regex)>,
    query: Option<(String, Regex)>,
    match_seq: Option<u64>,

    rows: usize,
    following: bool,
    /// Paused: the line at the top.
    anchor: u64,
    /// Paused: lines from this number on are new.
    mark: u64,

    pub hscroll: usize,
    pub notice: Option<String>,
    pub input: Option<Input>,
    /// Lines looked at by the filter (tests: new lines only).
    pub scans: usize,
}

impl Default for Follow {
    fn default() -> Self {
        Self::new()
    }
}

fn passes(filter: &Option<(String, Regex)>, line: &Line) -> bool {
    match filter {
        None => true,
        Some((_, re)) => line.kind == LineKind::Marker || re.is_match(&line.text),
    }
}

/// A pattern: case-insensitive unless it has a capital letter of its own
/// (not one after a backslash: `\S` says nothing about case).
fn smart_case_insensitive(pat: &str) -> bool {
    let mut chars = pat.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            chars.next();
        } else if c.is_uppercase() {
            return false;
        }
    }
    true
}

fn build(pat: &str) -> Result<Regex, String> {
    RegexBuilder::new(pat)
        .case_insensitive(smart_case_insensitive(pat))
        .size_limit(REGEX_LIMIT)
        .dfa_size_limit(REGEX_LIMIT * 2)
        .build()
        .map_err(|e| e.to_string())
}

fn ranges(re: &Regex, text: &str) -> Vec<Range<usize>> {
    re.find_iter(text)
        .filter(|m| !m.is_empty())
        .map(|m| m.range())
        .collect()
}

impl Follow {
    pub fn new() -> Self {
        Self {
            lines: VecDeque::new(),
            base: 0,
            shown: VecDeque::new(),
            bytes: 0,
            pending: Vec::new(),
            esc: Seq::None,
            cr: false,
            cut: false,
            cur_w: 0,
            filter: None,
            query: None,
            match_seq: None,
            rows: 24,
            following: true,
            anchor: 0,
            mark: 0,
            hscroll: 0,
            notice: None,
            input: None,
            scans: 0,
        }
    }

    // ------------------------------------------------------------ bytes in

    /// Take the next chunk of the file. True when what a view of the shown
    /// lines would draw may have changed.
    pub fn feed(&mut self, bytes: &[u8]) -> bool {
        if bytes.is_empty() {
            return false;
        }
        let before = self.signature();
        self.unmount_open();
        let mut buf = std::mem::take(&mut self.pending);
        buf.extend_from_slice(bytes);
        let mut rest: &[u8] = &buf;
        loop {
            match std::str::from_utf8(rest) {
                Ok(s) => {
                    s.chars().for_each(|c| self.step(c));
                    break;
                }
                Err(e) => {
                    let (good, bad) = rest.split_at(e.valid_up_to());
                    if let Ok(s) = std::str::from_utf8(good) {
                        s.chars().for_each(|c| self.step(c));
                    }
                    match e.error_len() {
                        Some(n) => {
                            self.step('\u{FFFD}');
                            rest = &bad[n..];
                        }
                        None => {
                            self.pending = bad.to_vec();
                            break;
                        }
                    }
                }
            }
        }
        self.mount_open();
        self.trim();
        self.signature() != before
    }

    /// A line made by the pane itself. The line being written ends here and
    /// the decoder starts afresh: what follows is another file's bytes.
    pub fn marker(&mut self, text: &str) -> bool {
        let before = self.signature();
        self.unmount_open();
        self.close_open();
        self.pending.clear();
        self.esc = Seq::None;
        self.cr = false;
        self.cut = false;
        self.cur_w = 0;
        let text = crate::compare_view::sanitize(text);
        self.bytes += text.len();
        self.lines.push_back(Line {
            text,
            kind: LineKind::Marker,
            open: false,
        });
        let seq = self.next_seq() - 1;
        self.shown.push_back(seq);
        self.trim();
        self.signature() != before
    }

    /// What a redraw would show of the lines: compared before and after a feed.
    fn signature(&self) -> (usize, Option<u64>, Option<String>) {
        let open = self
            .lines
            .back()
            .filter(|l| l.open)
            .filter(|_| self.shown.back() == Some(&(self.next_seq() - 1)))
            .map(|l| l.text.clone());
        (self.shown.len(), self.shown.back().copied(), open)
    }

    fn next_seq(&self) -> u64 {
        self.base + self.lines.len() as u64
    }

    fn has_open(&self) -> bool {
        self.lines.back().is_some_and(|l| l.open)
    }

    /// The open line is not in `shown` while a chunk is being taken in.
    fn unmount_open(&mut self) {
        if self.has_open() && self.shown.back() == Some(&(self.next_seq() - 1)) {
            self.shown.pop_back();
        }
    }

    fn mount_open(&mut self) {
        if let Some(line) = self.lines.back()
            && line.open
        {
            self.scans += 1;
            if passes(&self.filter, line) {
                let seq = self.next_seq() - 1;
                self.shown.push_back(seq);
            }
        }
    }

    /// The open line (if any) is complete.
    fn close_open(&mut self) {
        let Some(line) = self.lines.back_mut() else {
            return;
        };
        if !line.open {
            return;
        }
        line.open = false;
        self.bytes += line.text.len();
        self.scans += 1;
        let ok = passes(&self.filter, line);
        let seq = self.next_seq() - 1;
        if ok {
            self.shown.push_back(seq);
        }
    }

    fn newline(&mut self) {
        self.cr = false;
        self.cut = false;
        self.cur_w = 0;
        if self.has_open() {
            self.close_open();
        } else {
            self.lines.push_back(Line {
                text: String::new(),
                kind: LineKind::Text,
                open: true,
            });
            self.close_open();
        }
    }

    fn trim(&mut self) {
        loop {
            let open_len = self
                .lines
                .back()
                .filter(|l| l.open)
                .map_or(0, |l| l.text.len());
            if self.lines.len() <= 1
                || (self.lines.len() <= MAX_LINES && self.bytes + open_len <= MAX_BYTES)
            {
                break;
            }
            let Some(old) = self.lines.pop_front() else {
                break;
            };
            if !old.open {
                self.bytes -= old.text.len();
            }
            if self.shown.front() == Some(&self.base) {
                self.shown.pop_front();
            }
            self.base += 1;
        }
    }

    /// One character through the escape-sequence recognizer.
    fn step(&mut self, c: char) {
        match self.esc {
            Seq::None => {}
            Seq::Esc => {
                self.esc = match c {
                    '[' => Seq::Csi,
                    ']' | 'P' | 'X' | '^' | '_' => Seq::Str,
                    '\u{20}'..='\u{2f}' => Seq::Nf,
                    '\x1b' => Seq::Esc,
                    '\n' | '\r' => {
                        self.esc = Seq::None;
                        return self.text_char(c);
                    }
                    _ => Seq::None,
                };
                return;
            }
            Seq::Csi => match c {
                '\u{40}'..='\u{7e}' => {
                    self.esc = Seq::None;
                    return;
                }
                '\u{20}'..='\u{3f}' => return,
                '\x1b' => {
                    self.esc = Seq::Esc;
                    return;
                }
                _ => self.esc = Seq::None, // broken: c is text again
            },
            Seq::Nf => match c {
                '\u{30}'..='\u{7e}' => {
                    self.esc = Seq::None;
                    return;
                }
                '\u{20}'..='\u{2f}' => return,
                '\x1b' => {
                    self.esc = Seq::Esc;
                    return;
                }
                _ => self.esc = Seq::None,
            },
            Seq::Str => match c {
                '\x07' => {
                    self.esc = Seq::None;
                    return;
                }
                '\x1b' => {
                    self.esc = Seq::StrEsc;
                    return;
                }
                '\n' => self.esc = Seq::None, // never ends: not the log's end
                _ => return,
            },
            Seq::StrEsc => match c {
                '\\' => {
                    self.esc = Seq::None;
                    return;
                }
                '\x1b' => return,
                _ => {
                    self.esc = Seq::Esc;
                    return self.step(c);
                }
            },
        }
        if c == '\x1b' {
            self.esc = Seq::Esc;
            return;
        }
        self.text_char(c);
    }

    fn text_char(&mut self, c: char) {
        match c {
            '\n' => self.newline(),
            '\r' => self.cr = true,
            _ => {
                if std::mem::take(&mut self.cr) {
                    // a carriage return alone: the text overwrites the line
                    if let Some(line) = self.lines.back_mut().filter(|l| l.open) {
                        line.text.clear();
                    }
                    self.cut = false;
                    self.cur_w = 0;
                }
                self.add(c);
            }
        }
    }

    fn add(&mut self, c: char) {
        if self.cut {
            return;
        }
        let mut buf = [0u8; 4];
        let spaces;
        let piece: &str = if c == '\t' {
            spaces = " ".repeat(TAB - self.cur_w % TAB);
            &spaces
        } else if crate::search_view::is_unsafe(c) {
            "?"
        } else {
            c.encode_utf8(&mut buf)
        };
        if !self.has_open() {
            self.lines.push_back(Line {
                text: String::new(),
                kind: LineKind::Text,
                open: true,
            });
        }
        let Some(line) = self.lines.back_mut() else {
            return;
        };
        if line.text.len() + piece.len() + '…'.len_utf8() > MAX_LINE_BYTES {
            line.text.push('…');
            self.cut = true;
            return;
        }
        line.text.push_str(piece);
        self.cur_w += piece.chars().map(|p| p.width().unwrap_or(0)).sum::<usize>();
    }

    // ----------------------------------------------------------- the lines

    /// Lines in the ring (shown or not).
    pub fn total(&self) -> usize {
        self.lines.len()
    }

    /// Text bytes in the ring.
    pub fn text_bytes(&self) -> usize {
        self.bytes
            + self
                .lines
                .back()
                .filter(|l| l.open)
                .map_or(0, |l| l.text.len())
    }

    /// Lines that pass the filter.
    pub fn shown_len(&self) -> usize {
        self.shown.len()
    }

    /// The `i`-th line that passes the filter.
    pub fn shown(&self, i: usize) -> Option<&Line> {
        let seq = *self.shown.get(i)?;
        self.lines
            .get(usize::try_from(seq.checked_sub(self.base)?).ok()?)
    }

    pub fn texts(&self) -> Vec<String> {
        (0..self.shown.len())
            .filter_map(|i| self.shown(i))
            .map(|l| l.text.clone())
            .collect()
    }

    // ------------------------------------------------------------ the view

    pub fn set_rows(&mut self, rows: usize) {
        self.rows = rows.max(1);
    }

    fn max_top(&self) -> usize {
        self.shown.len().saturating_sub(self.rows)
    }

    /// Index (among the shown lines) of the first line on screen.
    pub fn top(&self) -> usize {
        if self.following {
            return self.max_top();
        }
        self.shown
            .partition_point(|s| *s < self.anchor)
            .min(self.max_top())
    }

    pub fn following(&self) -> bool {
        self.following
    }

    /// Lines that came while paused (and pass the filter).
    pub fn new_count(&self) -> usize {
        if self.following {
            return 0;
        }
        self.shown.len() - self.shown.partition_point(|s| *s < self.mark)
    }

    fn pause(&mut self) {
        if !self.following {
            return;
        }
        let top = self.top();
        self.anchor = self.shown.get(top).copied().unwrap_or(self.next_seq());
        self.mark = self.next_seq();
        self.following = false;
    }

    fn set_top(&mut self, idx: usize) {
        let idx = idx.min(self.max_top());
        if let Some(seq) = self.shown.get(idx) {
            self.anchor = *seq;
        }
    }

    pub fn scroll_up(&mut self, n: usize) {
        let top = self.top();
        if top == 0 {
            return;
        }
        self.pause();
        self.set_top(top.saturating_sub(n));
    }

    pub fn scroll_down(&mut self, n: usize) {
        if self.following {
            return;
        }
        self.set_top(self.top() + n);
    }

    pub fn page_up(&mut self) {
        self.scroll_up(self.rows);
    }

    pub fn page_down(&mut self) {
        self.scroll_down(self.rows);
    }

    pub fn home(&mut self) {
        if self.shown.is_empty() {
            return;
        }
        self.pause();
        self.set_top(0);
    }

    /// Back to the end, following again.
    pub fn end(&mut self) {
        self.following = true;
    }

    pub fn toggle_pause(&mut self) {
        if self.following {
            self.pause();
        } else {
            self.end();
        }
    }

    pub fn scroll_left(&mut self) {
        self.hscroll = self.hscroll.saturating_sub(HSTEP);
    }

    pub fn scroll_right(&mut self, max: usize) {
        self.hscroll = (self.hscroll + HSTEP).min(max);
    }

    // -------------------------------------------------------------- filter

    /// A new filter (empty: none). A pattern that does not compile is
    /// refused and the old filter stays.
    pub fn set_filter(&mut self, pat: &str) -> Result<(), String> {
        if pat.is_empty() {
            self.filter = None;
        } else {
            self.filter = Some((pat.to_string(), build(pat)?));
        }
        self.shown.clear();
        let mut scans = 0;
        for (i, line) in self.lines.iter().enumerate() {
            scans += 1;
            if passes(&self.filter, line) {
                self.shown.push_back(self.base + i as u64);
            }
        }
        self.scans += scans;
        Ok(())
    }

    pub fn filter(&self) -> Option<&str> {
        self.filter.as_ref().map(|(p, _)| p.as_str())
    }

    /// Where the filter matches in `text` (for highlighting).
    pub fn filter_ranges(&self, text: &str) -> Vec<Range<usize>> {
        self.filter
            .as_ref()
            .map_or_else(Vec::new, |(_, re)| ranges(re, text))
    }

    // ------------------------------------------------------------- search

    /// Look for `q` (plain text, smart case) from the top of the screen.
    pub fn search(&mut self, q: &str) -> bool {
        let re = build(&regex::escape(q));
        let Ok(re) = re else {
            self.notice = Some(crate::tr!("찾을 수 없음: {q}", "Not found: {q}"));
            return false;
        };
        self.query = Some((q.to_string(), re));
        self.match_seq = None;
        let from = self.top();
        self.find_from(from)
    }

    /// The next match after the current one; wraps.
    pub fn search_next(&mut self) -> bool {
        if self.query.is_none() {
            return false;
        }
        let from = match self.match_seq {
            Some(seq) => self.shown.partition_point(|s| *s <= seq),
            None => self.top(),
        };
        self.find_from(from)
    }

    fn find_from(&mut self, from: usize) -> bool {
        let n = self.shown.len();
        let hit = (0..n).map(|i| (from + i) % n.max(1)).find(|&i| {
            self.shown(i)
                .is_some_and(|l| l.kind == LineKind::Text && self.has_hit(&l.text))
        });
        match (hit, self.query.as_ref()) {
            (Some(i), _) => {
                self.match_seq = self.shown.get(i).copied();
                self.notice = None;
                self.pause();
                self.set_top(i);
                true
            }
            (None, q) => {
                let q = q.map(|(q, _)| q.clone()).unwrap_or_default();
                self.notice = Some(crate::tr!("찾을 수 없음: {q}", "Not found: {q}"));
                false
            }
        }
    }

    fn has_hit(&self, text: &str) -> bool {
        self.query.as_ref().is_some_and(|(_, re)| re.is_match(text))
    }

    pub fn query(&self) -> Option<&str> {
        self.query.as_ref().map(|(q, _)| q.as_str())
    }

    pub fn search_ranges(&self, text: &str) -> Vec<Range<usize>> {
        self.query
            .as_ref()
            .map_or_else(Vec::new, |(_, re)| ranges(re, text))
    }

    /// Index (among the shown lines) of the line the search stands on.
    pub fn current_match(&self) -> Option<usize> {
        let seq = self.match_seq?;
        let i = self.shown.partition_point(|s| *s < seq);
        (self.shown.get(i) == Some(&seq)).then_some(i)
    }

    // -------------------------------------------------------- input line

    pub fn open_input(&mut self, kind: InputKind) {
        self.notice = None;
        let text = match kind {
            InputKind::Filter => self.filter().unwrap_or_default().to_string(),
            InputKind::Search => String::new(),
        };
        self.input = Some(Input { kind, text });
    }

    /// A key while the input line is open.
    pub fn input_key(&mut self, key: KeyEvent) {
        let Some(input) = self.input.as_mut() else {
            return;
        };
        match key.code {
            KeyCode::Esc => self.input = None,
            KeyCode::Backspace => {
                input.text.pop();
            }
            KeyCode::Enter => {
                let Input { kind, text } = self.input.take().unwrap_or(Input {
                    kind: InputKind::Search,
                    text: String::new(),
                });
                match kind {
                    InputKind::Filter => match self.set_filter(&text) {
                        Ok(()) => self.notice = None,
                        Err(e) => {
                            self.notice = Some(crate::tr!(
                                "잘못된 패턴 (이전 필터 유지): {e}",
                                "Bad pattern (old filter kept): {e}"
                            ));
                        }
                    },
                    InputKind::Search if !text.is_empty() => {
                        self.search(&text);
                    }
                    InputKind::Search => {}
                }
            }
            KeyCode::Char(c)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                input.text.push(c)
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::crossterm::event::{KeyCode, KeyModifiers};

    fn feed_str(f: &mut Follow, s: &str) {
        f.feed(s.as_bytes());
    }

    fn lines(f: &Follow) -> Vec<String> {
        f.texts()
    }

    fn visible(f: &Follow, rows: usize) -> Vec<String> {
        let t = f.top();
        (t..t + rows)
            .filter_map(|i| f.shown(i))
            .map(|l| l.text.clone())
            .collect()
    }

    fn many(f: &mut Follow, from: usize, to: usize) {
        for i in from..to {
            feed_str(f, &format!("line {i}\n"));
        }
    }

    // ---- bytes to lines

    #[test]
    fn follow_whole_and_split_lines_come_out_as_lines() {
        let mut f = Follow::new();
        feed_str(&mut f, "one\ntwo\nthr");
        feed_str(&mut f, "ee\n");
        assert_eq!(lines(&f), ["one", "two", "three"]);
    }

    #[test]
    fn follow_an_unfinished_last_line_is_shown_and_completed_in_place() {
        let mut f = Follow::new();
        feed_str(&mut f, "done\npart");
        assert_eq!(lines(&f), ["done", "part"]);
        feed_str(&mut f, "ial");
        assert_eq!(lines(&f), ["done", "partial"]);
        feed_str(&mut f, "\nnext\n");
        assert_eq!(lines(&f), ["done", "partial", "next"]);
    }

    #[test]
    fn follow_a_newline_alone_is_an_empty_line_and_nothing_makes_none() {
        let mut f = Follow::new();
        feed_str(&mut f, "a\n\nb\n");
        assert_eq!(lines(&f), ["a", "", "b"]);
        let mut g = Follow::new();
        assert!(!g.feed(b""));
        assert_eq!(g.total(), 0);
    }

    #[test]
    fn follow_utf8_split_at_every_byte_is_put_together() {
        let mut f = Follow::new();
        for b in "한글 로그 😀\n".as_bytes() {
            f.feed(&[*b]);
        }
        assert_eq!(lines(&f), ["한글 로그 😀"]);
    }

    #[test]
    fn follow_invalid_bytes_become_replacement_characters() {
        let mut f = Follow::new();
        f.feed(b"a\xffb\xc3\n");
        f.feed(b"\xe2\x82");
        f.feed(b"x\n");
        assert_eq!(lines(&f), ["a\u{fffd}b\u{fffd}", "\u{fffd}x"]);
    }

    #[test]
    fn follow_crlf_is_one_line_end_even_when_split_between_chunks() {
        let mut f = Follow::new();
        feed_str(&mut f, "one\r\ntwo\r");
        feed_str(&mut f, "\nthree\r\n");
        assert_eq!(lines(&f), ["one", "two", "three"]);
    }

    #[test]
    fn follow_a_lone_carriage_return_lets_the_next_text_overwrite_the_line() {
        let mut f = Follow::new();
        feed_str(&mut f, "10%\r20%\r");
        assert_eq!(lines(&f), ["20%"]);
        feed_str(&mut f, "30%\n");
        assert_eq!(lines(&f), ["30%"]);
    }

    #[test]
    fn follow_ansi_sequences_are_stripped_also_when_split() {
        let mut f = Follow::new();
        feed_str(&mut f, "\x1b[1;31mred\x1b[0m plain\n");
        assert_eq!(lines(&f), ["red plain"]);
        let mut g = Follow::new();
        for b in "\x1b[38;5;196mA\x1b]0;title\x07B\x1b]8;;http://x\x1b\\C\x1b(0D\x1bcE\n".bytes() {
            g.feed(&[b]);
        }
        assert_eq!(lines(&g), ["ABCDE"]);
    }

    #[test]
    fn follow_an_unterminated_escape_does_not_eat_the_next_line() {
        let mut f = Follow::new();
        feed_str(&mut f, "a\x1b]0;never ends\nnext\nb\x1b[12\nc\n");
        assert_eq!(lines(&f), ["a", "next", "b", "c"]);
    }

    #[test]
    fn follow_control_and_bidi_characters_are_made_harmless_and_tabs_expand() {
        let mut f = Follow::new();
        feed_str(&mut f, "a\x07b\u{202e}c\u{200b}d\te\nab\tc\n한\td\n");
        assert_eq!(lines(&f), ["a?b?c?d e", "ab      c", "한      d"]);
    }

    // ---- ring

    #[test]
    fn follow_the_ring_keeps_the_newest_ten_thousand_lines() {
        let mut f = Follow::new();
        many(&mut f, 0, 10_050);
        assert_eq!(f.total(), MAX_LINES);
        assert_eq!(f.shown(0).unwrap().text, "line 50");
        assert_eq!(f.shown(MAX_LINES - 1).unwrap().text, "line 10049");
    }

    #[test]
    fn follow_the_ring_keeps_at_most_eight_mib_of_text() {
        let mut f = Follow::new();
        let row = format!("{}\n", "x".repeat(4000));
        for _ in 0..3000 {
            feed_str(&mut f, &row);
        }
        assert!(f.text_bytes() <= MAX_BYTES, "{}", f.text_bytes());
        assert!(f.total() < 3000 && f.total() > 2000, "{}", f.total());
    }

    #[test]
    fn follow_a_long_line_is_cut_on_a_char_boundary_and_the_rest_dropped() {
        let mut f = Follow::new();
        let long = "한".repeat(3000);
        feed_str(&mut f, &long);
        feed_str(&mut f, &long);
        feed_str(&mut f, "\nshort\n");
        let first = f.shown(0).unwrap().text.clone();
        assert!(first.len() <= MAX_LINE_BYTES, "{}", first.len());
        assert!(first.len() > MAX_LINE_BYTES - 8, "{}", first.len());
        assert!(first.ends_with('…'), "the cut is visible");
        assert_eq!(f.shown(1).unwrap().text, "short");
        assert_eq!(f.total(), 2);
    }

    #[test]
    fn follow_a_line_that_never_ends_does_not_grow_memory() {
        let mut f = Follow::new();
        let chunk = vec![b'a'; 64 * 1024];
        for _ in 0..64 {
            f.feed(&chunk);
        }
        assert_eq!(f.total(), 1);
        assert!(f.text_bytes() <= MAX_LINE_BYTES);
    }

    // ---- markers

    #[test]
    fn follow_a_marker_closes_the_open_line_and_resets_the_decoder() {
        let mut f = Follow::new();
        feed_str(&mut f, "tail");
        f.feed(&[0xea, 0xb0]);
        f.marker("-- replaced --");
        f.feed(&[0xb8]);
        feed_str(&mut f, "\n");
        assert_eq!(lines(&f), ["tail", "-- replaced --", "\u{fffd}"]);
        assert_eq!(f.shown(1).unwrap().kind, LineKind::Marker);
        assert_eq!(f.shown(0).unwrap().kind, LineKind::Text);
        let mut g = Follow::new();
        feed_str(&mut g, "a\x1b[3");
        g.marker("--");
        feed_str(&mut g, "1m\n");
        assert_eq!(lines(&g), ["a", "--", "1m"]);
    }

    #[test]
    fn follow_markers_always_pass_the_filter() {
        let mut f = Follow::new();
        feed_str(&mut f, "error one\nfine\n");
        f.set_filter("error").unwrap();
        f.marker("-- truncated --");
        feed_str(&mut f, "fine again\nerror two\n");
        assert_eq!(lines(&f), ["error one", "-- truncated --", "error two"]);
    }

    // ---- filter

    #[test]
    fn follow_the_filter_narrows_old_lines_and_new_ones_as_they_arrive() {
        let mut f = Follow::new();
        feed_str(&mut f, "alpha\nbeta\nalpha2\n");
        f.set_filter("alpha").unwrap();
        assert_eq!(lines(&f), ["alpha", "alpha2"]);
        let scans = f.scans;
        feed_str(&mut f, "gamma\nalpha3\n");
        assert_eq!(lines(&f), ["alpha", "alpha2", "alpha3"]);
        assert_eq!(f.scans - scans, 2, "only the new lines are looked at");
        f.set_filter("").unwrap();
        assert_eq!(f.shown_len(), 5);
        assert_eq!(f.filter(), None);
    }

    #[test]
    fn follow_the_filter_uses_smart_case() {
        let mut f = Follow::new();
        feed_str(&mut f, "ERROR a\nerror b\nError c\n");
        f.set_filter("error").unwrap();
        assert_eq!(f.shown_len(), 3);
        f.set_filter("Error").unwrap();
        assert_eq!(lines(&f), ["Error c"]);
        f.set_filter(r"\bERROR\b").unwrap();
        assert_eq!(lines(&f), ["ERROR a"]);
    }

    #[test]
    fn follow_a_bad_pattern_is_refused_and_keeps_the_old_filter() {
        let mut f = Follow::new();
        feed_str(&mut f, "a1\nb2\n");
        f.set_filter("a").unwrap();
        assert!(f.set_filter("(").is_err());
        assert_eq!(f.filter(), Some("a"));
        assert_eq!(lines(&f), ["a1"]);
        assert!(
            f.set_filter("((a{1000}){1000}){1000}").is_err(),
            "size limit"
        );
        assert_eq!(f.filter(), Some("a"));
    }

    #[test]
    fn follow_an_unfinished_line_is_looked_at_again_as_it_grows() {
        let mut f = Follow::new();
        f.set_filter("ERROR").unwrap();
        feed_str(&mut f, "ERR");
        assert!(lines(&f).is_empty());
        feed_str(&mut f, "OR here");
        assert_eq!(lines(&f), ["ERROR here"]);
        feed_str(&mut f, "\n");
        assert_eq!(lines(&f), ["ERROR here"]);
    }

    #[test]
    fn follow_filter_and_search_ranges_are_on_char_boundaries() {
        let mut f = Follow::new();
        f.set_filter("글").unwrap();
        let text = "한글 로그 한글";
        let r = f.filter_ranges(text);
        assert_eq!(r.len(), 2);
        for x in &r {
            assert_eq!(&text[x.clone()], "글");
        }
        feed_str(&mut f, text);
        assert!(f.search("로그"));
        let r = f.search_ranges(text);
        assert_eq!(r.len(), 1);
        assert_eq!(&text[r[0].clone()], "로그");
    }

    // ---- search

    #[test]
    fn follow_search_finds_the_next_match_wraps_and_stays_on_the_filtered_lines() {
        let mut f = Follow::new();
        many(&mut f, 0, 30);
        f.set_rows(5);
        assert!(f.search("line 1"));
        let first = f.current_match().unwrap();
        assert_eq!(f.shown(first).unwrap().text, "line 1");
        assert!(f.search_next());
        assert_eq!(f.shown(f.current_match().unwrap()).unwrap().text, "line 10");
        for _ in 0..9 {
            assert!(f.search_next());
        }
        assert_eq!(f.shown(f.current_match().unwrap()).unwrap().text, "line 19");
        assert!(f.search_next());
        assert_eq!(
            f.shown(f.current_match().unwrap()).unwrap().text,
            "line 1",
            "wraps"
        );
        f.set_filter("2").unwrap();
        assert!(f.search("line 2"));
        let m = f.current_match().unwrap();
        assert!(f.shown(m).unwrap().text.contains('2'));
    }

    #[test]
    fn follow_search_that_finds_nothing_says_so_and_keeps_the_place() {
        let mut f = Follow::new();
        many(&mut f, 0, 5);
        assert!(!f.search("zzz"));
        assert_eq!(f.current_match(), None);
        assert!(!f.search_next());
    }

    #[test]
    fn follow_search_is_smart_case_and_highlights_every_hit() {
        let mut f = Follow::new();
        feed_str(&mut f, "Foo foo FOO\n");
        assert!(f.search("foo"));
        assert_eq!(f.search_ranges("Foo foo FOO").len(), 3);
        assert!(f.search("Foo"));
        assert_eq!(f.search_ranges("Foo foo FOO"), vec![0..3]);
    }

    // ---- following and paused

    #[test]
    fn follow_at_the_end_new_lines_scroll_in() {
        let mut f = Follow::new();
        f.set_rows(3);
        many(&mut f, 0, 10);
        assert!(f.following());
        assert_eq!(visible(&f, 3), ["line 7", "line 8", "line 9"]);
        many(&mut f, 10, 12);
        assert_eq!(visible(&f, 3), ["line 9", "line 10", "line 11"]);
    }

    #[test]
    fn follow_scrolling_up_stops_following_and_the_view_stays_put() {
        let mut f = Follow::new();
        f.set_rows(3);
        many(&mut f, 0, 10);
        f.scroll_up(2);
        assert!(!f.following());
        assert_eq!(visible(&f, 3), ["line 5", "line 6", "line 7"]);
        many(&mut f, 10, 15);
        assert_eq!(visible(&f, 3), ["line 5", "line 6", "line 7"]);
        assert_eq!(f.new_count(), 5);
        f.scroll_down(1);
        assert_eq!(visible(&f, 3), ["line 6", "line 7", "line 8"]);
        assert!(!f.following(), "scrolling down alone does not resume");
    }

    #[test]
    fn follow_the_paused_view_stays_put_when_old_lines_fall_out_of_the_ring() {
        let mut f = Follow::new();
        f.set_rows(3);
        many(&mut f, 0, MAX_LINES);
        f.scroll_up(2);
        let before = visible(&f, 3);
        many(&mut f, MAX_LINES, MAX_LINES + 40);
        assert_eq!(visible(&f, 3), before);
        assert_eq!(f.new_count(), 40);
        assert_eq!(f.total(), MAX_LINES);
    }

    #[test]
    fn follow_end_resumes_and_the_pause_key_toggles() {
        let mut f = Follow::new();
        f.set_rows(3);
        many(&mut f, 0, 10);
        f.toggle_pause();
        assert!(!f.following());
        many(&mut f, 10, 13);
        assert_eq!(f.new_count(), 3);
        assert_eq!(visible(&f, 3), ["line 7", "line 8", "line 9"]);
        f.end();
        assert!(f.following());
        assert_eq!(f.new_count(), 0);
        assert_eq!(visible(&f, 3), ["line 10", "line 11", "line 12"]);
        f.toggle_pause();
        f.toggle_pause();
        assert!(f.following());
        f.home();
        assert!(!f.following());
        assert_eq!(visible(&f, 1), ["line 0"]);
    }

    #[test]
    fn follow_pages_and_a_short_log_do_not_pause_or_go_out_of_range() {
        let mut f = Follow::new();
        f.set_rows(10);
        many(&mut f, 0, 3);
        f.scroll_up(5);
        assert!(f.following(), "nothing above: nothing to stop for");
        f.page_down();
        assert_eq!(f.top(), 0);
        many(&mut f, 3, 40);
        f.page_up();
        assert!(!f.following());
        assert_eq!(f.top(), 20);
        f.page_down();
        assert_eq!(f.top(), 30);
        f.page_down();
        assert_eq!(f.top(), 30);
    }

    #[test]
    fn follow_a_filtered_out_line_does_not_count_as_new() {
        let mut f = Follow::new();
        f.set_rows(2);
        many(&mut f, 0, 5);
        f.set_filter("keep").unwrap();
        feed_str(&mut f, "keep a\n");
        f.toggle_pause();
        assert!(!f.following());
        feed_str(&mut f, "drop\n");
        assert_eq!(f.new_count(), 0);
        feed_str(&mut f, "keep b\n");
        assert_eq!(f.new_count(), 1);
    }

    #[test]
    fn follow_feed_says_whether_anything_visible_changed() {
        let mut f = Follow::new();
        f.set_filter("keep").unwrap();
        assert!(!f.feed(b"drop\n"));
        assert!(!f.feed(b"drop more"));
        assert!(f.feed(b"keep\n"));
        assert!(!f.feed(b""));
    }

    // ---- input line

    #[test]
    fn follow_the_input_line_edits_and_applies() {
        let mut f = Follow::new();
        feed_str(&mut f, "foo\nbar\n");
        f.open_input(InputKind::Filter);
        for c in "fo".chars() {
            f.input_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        }
        f.input_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));
        f.input_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));
        f.input_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(f.input.is_none());
        assert_eq!(f.filter(), Some("fo"));
        assert_eq!(lines(&f), ["foo"]);
    }

    #[test]
    fn follow_a_bad_pattern_typed_gives_a_notice_and_keeps_the_filter() {
        let mut f = Follow::new();
        feed_str(&mut f, "foo\nbar\n");
        f.set_filter("foo").unwrap();
        f.open_input(InputKind::Filter);
        assert_eq!(
            f.input.as_ref().unwrap().text,
            "foo",
            "starts from the filter"
        );
        f.input_key(KeyEvent::new(KeyCode::Char('('), KeyModifiers::NONE));
        f.input_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(f.notice.is_some());
        assert_eq!(f.filter(), Some("foo"));
        f.open_input(InputKind::Filter);
        f.input_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(f.input.is_none());
    }
}
