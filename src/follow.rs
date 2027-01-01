//! The core of the log follow pane (`tail -f`): turns raw chunks of bytes
//! into clean lines in a bounded ring, with a regex filter, a search and a
//! following / paused view. No IO and no clock here.

use crate::recipe_secret::Secrets;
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
/// newline is dropped. A line that looks like a JSON object gets
/// [`crate::ndjson::MAX_JSON_LINE_BYTES`] instead, so a long record still parses.
pub const MAX_LINE_BYTES: usize = 4096;
/// Lines looked at to tell whether a log is mostly plain text.
const PLAIN_SAMPLE: usize = 200;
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
enum LineFilter {
    Regex(Regex),
    /// Field filter for JSON object lines, with a regex fallback for non-JSON lines
    /// so plain/logfmt filters like `status=500` keep matching plain log lines.
    Json {
        filter: crate::ndjson::FieldFilter,
        fallback: Option<Regex>,
    },
}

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

    filter: Option<(String, LineFilter)>,
    /// Parsed visible lines by number (see `prime_json`).
    json_cache: std::collections::HashMap<u64, Option<crate::ndjson::JsonLine>>,
    /// Tests: leave the cache empty, so the view parses every line itself.
    #[cfg(test)]
    pub no_json_cache: bool,
    /// Render JSON object lines as colored one-line summaries (auto for `.jsonl`/`.ndjson`,
    /// toggled with `ToggleJson`).
    pub json_mode: bool,
    /// A new filter is still going through the older lines: those below this
    /// number have not been looked at (and are not in `shown`).
    scan_low: Option<u64>,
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
    /// The "field filters are for JSON lines" notice was given already.
    plain_notice_done: bool,
    /// While there are any, the line that is being written is not shown.
    secrets: Secrets,
    pub input: Option<Input>,
    /// Lines looked at by the filter (tests: new lines only).
    pub scans: usize,
}

impl Default for Follow {
    fn default() -> Self {
        Self::new()
    }
}

fn passes(filter: &Option<(String, LineFilter)>, line: &Line) -> bool {
    match filter {
        None => true,
        Some(_) if line.kind == LineKind::Marker => true,
        Some((_, LineFilter::Regex(re))) => re.is_match(&line.text),
        Some((_, LineFilter::Json { filter, fallback })) => {
            let parsed = crate::ndjson::parse_line(&line.text);
            filter.matches_or_fallback(&line.text, parsed.as_ref(), fallback.as_ref())
        }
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
    /// These are blotted out of what is fed from now on.
    pub fn hide(&mut self, secrets: Secrets) {
        self.secrets = secrets;
    }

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
            json_cache: std::collections::HashMap::new(),
            #[cfg(test)]
            no_json_cache: false,
            json_mode: false,
            scan_low: None,
            query: None,
            match_seq: None,
            rows: 24,
            following: true,
            anchor: 0,
            mark: 0,
            hscroll: 0,
            notice: None,
            plain_notice_done: false,
            secrets: Secrets::default(),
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
        self.close_open(false);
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

    /// The line that is being written, while it is not to be shown: half a
    /// secret would not be known for one.
    fn held(&self) -> Option<u64> {
        (!self.secrets.is_empty() && self.has_open()).then(|| self.next_seq() - 1)
    }

    fn mount_open(&mut self) {
        if self.held().is_some() {
            return;
        }
        if let Some(line) = self.lines.back()
            && line.open
        {
            let seq = self.next_seq() - 1;
            // an open line the new filter has not got to is left to it
            if self.scan_low.is_some_and(|low| seq < low) {
                return;
            }
            self.scans += 1;
            if passes(&self.filter, line) {
                self.shown.push_back(seq);
            }
        }
    }

    /// The open line (if any) is complete; `whole`: as it was written.
    fn close_open(&mut self, whole: bool) {
        let Some(line) = self.lines.back_mut() else {
            return;
        };
        if !line.open {
            return;
        }
        line.open = false;
        if !self.secrets.is_empty() {
            line.text = match line.text.strip_suffix('…').filter(|_| self.cut) {
                Some(text) => self.secrets.blot_cut(text) + "…",
                None if whole => self.secrets.blot(&line.text),
                None => self.secrets.blot_cut(&line.text),
            };
        }
        self.bytes += line.text.len();
        self.scans += 1;
        let ok = passes(&self.filter, line);
        let seq = self.next_seq() - 1;
        if ok && self.scan_low.is_none_or(|low| seq >= low) {
            self.shown.push_back(seq);
        }
    }

    fn newline(&mut self) {
        self.cr = false;
        self.cur_w = 0;
        if self.has_open() {
            self.close_open(true);
        } else {
            self.lines.push_back(Line {
                text: String::new(),
                kind: LineKind::Text,
                open: true,
            });
            self.close_open(true);
        }
        self.cut = false;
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
        if self.scan_low.is_some_and(|low| low <= self.base) {
            self.scan_low = None;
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
        let used = line.text.len() + piece.len() + '…'.len_utf8();
        if used > MAX_LINE_BYTES
            && (used > crate::ndjson::MAX_JSON_LINE_BYTES
                || !crate::ndjson::looks_like_json_object(&line.text))
        {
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

    /// Parse the visible lines (`count` shown lines from `top`) that are not
    /// parsed yet and forget every other line: a frame then costs no JSON
    /// parsing for the lines it showed before, and the cache never holds more
    /// than the screen. Lines are keyed by their number in the ring (never
    /// reused), a line still being written is left out, so an entry is
    /// valid until the line is evicted, and a follower is replaced as a whole.
    pub fn prime_json(&mut self, top: usize, count: usize) {
        #[cfg(test)]
        if self.no_json_cache {
            self.json_cache.clear();
            return;
        }
        let end = top.saturating_add(count).min(self.shown.len());
        let seqs: Vec<u64> = (top.min(end)..end).map(|i| self.shown[i]).collect();
        self.json_cache.retain(|k, _| seqs.binary_search(k).is_ok());
        for seq in seqs {
            if self.json_cache.contains_key(&seq) {
                continue;
            }
            let Some(line) = seq
                .checked_sub(self.base)
                .and_then(|i| usize::try_from(i).ok())
                .and_then(|i| self.lines.get(i))
            else {
                continue;
            };
            if line.open || line.kind != LineKind::Text {
                continue;
            }
            self.json_cache
                .insert(seq, crate::ndjson::parse_line(&line.text));
        }
    }

    /// What `prime_json` found for the `i`-th shown line: `None` if it was
    /// not looked at, `Some(None)` if it is not a JSON object.
    pub fn json_entry(&self, i: usize) -> Option<Option<&crate::ndjson::JsonLine>> {
        self.json_cache.get(self.shown.get(i)?).map(Option::as_ref)
    }

    /// Whether the line with this number is in the parse cache.
    #[cfg(test)]
    pub fn json_cached_seq(&self, seq: u64) -> bool {
        self.json_cache.contains_key(&seq)
    }

    /// The number the next line will get (tests).
    #[cfg(test)]
    pub fn next_line_seq(&self) -> u64 {
        self.next_seq()
    }

    /// Lines in the parse cache.
    pub fn json_cache_len(&self) -> usize {
        self.json_cache.len()
    }

    /// Whether a JSON filter would look at lines that are not objects too.
    pub fn json_fallback(&self) -> bool {
        matches!(
            self.filter,
            Some((
                _,
                LineFilter::Json {
                    fallback: Some(_),
                    ..
                }
            ))
        )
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

    /// Every line of the ring, shown or not (tests).
    #[cfg(test)]
    pub fn all_lines(&self) -> Vec<(String, LineKind)> {
        self.lines
            .iter()
            .map(|l| (l.text.clone(), l.kind))
            .collect()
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

    /// Left by a step from what is seen (`max` is as far as it can show now).
    pub fn scroll_left(&mut self, max: usize) {
        self.hscroll = self.hscroll.min(max).saturating_sub(HSTEP);
    }

    /// Right by a step, up to `max` (what the screen can show now). A wanted
    /// position beyond it stays: a moment of short lines must not lose it.
    pub fn scroll_right(&mut self, max: usize) {
        self.hscroll = self.hscroll.max((self.hscroll + HSTEP).min(max));
    }

    // -------------------------------------------------------------- filter

    /// A new filter (empty: none). A pattern for a plain filter that does not
    /// compile is refused and the old filter stays. A field filter (`key=value`)
    /// is always taken; when its pattern is no valid regex, plain lines can
    /// never match it and `notice` says so. This only compiles and starts:
    /// [`Follow::refilter`] looks through the lines a little at a time.
    pub fn set_filter(&mut self, pat: &str) -> Result<(), String> {
        if pat.is_empty() {
            self.filter = None;
            self.scan_low = None;
            let held = self.held();
            self.shown = (0..self.lines.len() as u64)
                .map(|i| self.base + i)
                .filter(|seq| Some(*seq) != held)
                .collect();
            return Ok(());
        }
        let compiled = match crate::ndjson::parse_filter(pat) {
            Some(filter) => {
                let fallback = crate::ndjson::compile_plain_fallback(pat);
                self.notice = if fallback.is_none() {
                    Some(crate::tr!(
                        "'{pat}'는 올바른 정규식이 아님: 일반 줄은 걸러지지 않음",
                        "'{pat}' is not a valid regex: plain lines never match"
                    ))
                } else {
                    self.plain_field_notice()
                };
                LineFilter::Json { filter, fallback }
            }
            None => LineFilter::Regex(build(pat)?),
        };
        self.filter = Some((pat.to_string(), compiled));
        self.shown.clear();
        // (one that is held is looked at when it ends)
        self.scan_low = Some(self.held().unwrap_or_else(|| self.next_seq()));
        Ok(())
    }

    /// Once per pane: when a field filter meets a log that is mostly plain
    /// text, say how plain lines are treated.
    fn plain_field_notice(&mut self) -> Option<String> {
        if self.plain_notice_done {
            return None;
        }
        let sample = self
            .lines
            .iter()
            .rev()
            .filter(|l| l.kind == LineKind::Text)
            .take(PLAIN_SAMPLE)
            .map(|l| l.text.as_str());
        if !crate::ndjson::mostly_plain(sample) {
            return None;
        }
        self.plain_notice_done = true;
        Some(
            crate::i18n::t(
                "필드 필터는 JSON 줄에만 적용됨: 일반 줄은 글자 그대로 찾음 (예: level!=debug도 글자로)",
                "Field filters apply to JSON lines: plain lines are matched as text (even level!=debug)",
            )
            .to_string(),
        )
    }

    /// Look at up to `max` more lines for the filter, newest first, so the
    /// bottom is right at once and older matches are added in front. True
    /// when the shown lines changed.
    pub fn refilter(&mut self, max: usize) -> bool {
        let Some(low) = self.scan_low else {
            return false;
        };
        let stop = low.saturating_sub(max as u64).max(self.base);
        let mut found = Vec::new();
        for seq in (stop..low).rev() {
            let Some(line) = usize::try_from(seq - self.base)
                .ok()
                .and_then(|i| self.lines.get(i))
            else {
                continue;
            };
            self.scans += 1;
            if passes(&self.filter, line) {
                found.push(seq);
            }
        }
        // found newest first: each goes in front of the one before
        for seq in &found {
            self.shown.push_front(*seq);
        }
        self.scan_low = (stop > self.base).then_some(stop);
        !found.is_empty()
    }

    /// The filter is still looking through the older lines.
    pub fn filtering(&self) -> bool {
        self.scan_low.is_some()
    }

    pub fn filter(&self) -> Option<&str> {
        self.filter.as_ref().map(|(p, _)| p.as_str())
    }

    pub fn toggle_json(&mut self) {
        self.json_mode = !self.json_mode;
    }

    /// Where the filter matches in `text` (for highlighting).
    pub fn filter_ranges(&self, text: &str) -> Vec<Range<usize>> {
        self.filter_ranges_known(text, None)
    }

    /// Like `filter_ranges`; `is_object` is what the JSON parser said of
    /// `text` already (`None`: not known, parse here).
    pub fn filter_ranges_known(&self, text: &str, is_object: Option<bool>) -> Vec<Range<usize>> {
        match self.filter.as_ref() {
            Some((_, LineFilter::Regex(re))) => ranges(re, text),
            Some((
                _,
                LineFilter::Json {
                    fallback: Some(re), ..
                },
            )) if !crate::ndjson::is_cut_json(text)
                && !is_object.unwrap_or_else(|| crate::ndjson::parse_line(text).is_some()) =>
            {
                ranges(re, text)
            }
            _ => Vec::new(),
        }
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

    /// Forget the search: no hit is marked any more.
    pub fn clear_search(&mut self) {
        self.query = None;
        self.match_seq = None;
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
                    InputKind::Filter => {
                        self.notice = None;
                        if let Err(e) = self.set_filter(&text) {
                            self.notice = Some(crate::tr!(
                                "잘못된 패턴 (이전 필터 유지): {e}",
                                "Bad pattern (old filter kept): {e}"
                            ));
                        }
                    }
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

    /// Set a filter and let it look through everything.
    fn filter(f: &mut Follow, pat: &str) {
        f.set_filter(pat).unwrap();
        while f.filtering() {
            f.refilter(1000);
        }
    }

    fn many(f: &mut Follow, from: usize, to: usize) {
        for i in from..to {
            feed_str(f, &format!("line {i}\n"));
        }
    }

    // ---- bytes to lines

    fn hiding(names: &[(&str, &'static str)]) -> Follow {
        let step = crate::recipes::Step::Run {
            command: String::new(),
            place: crate::recipes::Place::Local,
            timeout: std::time::Duration::ZERO,
            secret: names.iter().map(|(n, _)| n.to_string()).collect(),
        };
        let value = |name: &str| {
            names
                .iter()
                .find(|(n, _)| *n == name)
                .map(|(_, v)| v.into())
        };
        let mut f = Follow::new();
        f.hide(crate::recipe_secret::Secrets::read(&[step], value));
        f
    }

    /// A value may come in two pieces, and one may be the beginning of
    /// another: a line is shown when it is whole.
    #[test]
    fn the_secrets_of_a_recipe_are_on_no_line() {
        let mut f = hiding(&[("A", "q7-secret"), ("B", "q7-secret-two")]);
        f.feed(b"one q7-secret x\ntwo q7-sec");
        assert_eq!(f.texts(), ["one *** x"]);
        f.feed(b"ret");
        assert_eq!(f.texts(), ["one *** x"]);
        f.feed(b"-two\x1b[0m!\nthree");
        assert_eq!(f.texts(), ["one *** x", "two ***!"]);
        assert!(f.all_lines()[..2].iter().all(|(t, _)| !t.contains("q7")));
        // nor by way of a filter, which finds a line that ends later
        f.set_filter("t").unwrap();
        while f.refilter(10) {}
        assert_eq!(f.texts(), ["two ***!"]);
        f.feed(b" q7-secret\n");
        assert_eq!(f.texts(), ["two ***!", "three ***"]);
        f.feed(b"four q7-");
        f.set_filter("").unwrap();
        assert_eq!(f.texts(), ["one *** x", "two ***!", "three ***"]);
        f.set_filter("q7").unwrap();
        while f.refilter(10) {}
        assert!(f.texts().is_empty(), "{:?}", f.texts());
        // the end of the stream
        f.feed(b"sec");
        f.marker("the end");
        f.set_filter("").unwrap();
        assert_eq!(f.texts()[3..], ["four ***", "the end"]);
        f.feed(b"no more q7");
        f.marker("again");
        assert_eq!(f.texts()[5..], ["no more q7", "again"]);
        // one value is how another begins
        f.feed(b"five q7-secret-tw");
        f.marker("cut");
        assert_eq!(f.texts()[7..], ["five ***", "cut"]);
        // one that is too long is cut anywhere
        let room = MAX_LINE_BYTES - '…'.len_utf8() - 6;
        f.feed(format!("{} q7-secret\n", "x".repeat(room - 1)).as_bytes());
        let last = f.texts().pop().unwrap();
        assert!(last.ends_with("x ***…"), "{:?}", &last[last.len() - 20..]);
    }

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
        filter(&mut f, "error");
        f.marker("-- truncated --");
        feed_str(&mut f, "fine again\nerror two\n");
        assert_eq!(lines(&f), ["error one", "-- truncated --", "error two"]);
    }

    // ---- filter

    #[test]
    fn follow_the_filter_narrows_old_lines_and_new_ones_as_they_arrive() {
        let mut f = Follow::new();
        feed_str(&mut f, "alpha\nbeta\nalpha2\n");
        filter(&mut f, "alpha");
        assert_eq!(lines(&f), ["alpha", "alpha2"]);
        let scans = f.scans;
        feed_str(&mut f, "gamma\nalpha3\n");
        assert_eq!(lines(&f), ["alpha", "alpha2", "alpha3"]);
        assert_eq!(f.scans - scans, 2, "only the new lines are looked at");
        filter(&mut f, "");
        assert_eq!(f.shown_len(), 5);
        assert_eq!(f.filter(), None);
    }

    #[test]
    fn follow_the_filter_uses_smart_case() {
        let mut f = Follow::new();
        feed_str(&mut f, "ERROR a\nerror b\nError c\n");
        filter(&mut f, "error");
        assert_eq!(f.shown_len(), 3);
        filter(&mut f, "Error");
        assert_eq!(lines(&f), ["Error c"]);
        filter(&mut f, r"\bERROR\b");
        assert_eq!(lines(&f), ["ERROR a"]);
    }

    #[test]
    fn follow_a_bad_pattern_is_refused_and_keeps_the_old_filter() {
        let mut f = Follow::new();
        feed_str(&mut f, "a1\nb2\n");
        filter(&mut f, "a");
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
        filter(&mut f, "ERROR");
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
        filter(&mut f, "글");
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
        filter(&mut f, "2");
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
        filter(&mut f, "keep");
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
        filter(&mut f, "keep");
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
        while f.filtering() {
            f.refilter(10);
        }
        assert_eq!(lines(&f), ["foo"]);
    }

    #[test]
    fn follow_a_bad_pattern_typed_gives_a_notice_and_keeps_the_filter() {
        let mut f = Follow::new();
        feed_str(&mut f, "foo\nbar\n");
        filter(&mut f, "foo");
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

    // ---- the filter works a little at a time

    /// An unfinished last line judged by a new filter is judged again when it
    /// grows, however far the filter has got, matching or not at first.
    #[test]
    fn follow_an_unfinished_line_survives_a_filter_still_at_work() {
        for (start, rest) in [("ERR", "OR here\n"), ("ERROR", " here\n")] {
            for older in [0, 1, 5] {
                for step in 1..=7 {
                    for before in 0..=3 {
                        let mut f = Follow::new();
                        many(&mut f, 0, older);
                        feed_str(&mut f, start);
                        f.set_filter("ERROR").unwrap();
                        for _ in 0..before {
                            f.refilter(step);
                        }
                        // in pieces, so it is taken out and put back in between
                        let (a, b) = rest.split_at(2);
                        feed_str(&mut f, a);
                        f.refilter(step);
                        feed_str(&mut f, b);
                        while f.filtering() {
                            f.refilter(step);
                        }
                        assert_eq!(
                            lines(&f),
                            ["ERROR here"],
                            "{start:?}, {older} older, step {step}, {before} before"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn follow_set_filter_only_starts_and_the_newest_lines_come_first() {
        let mut f = Follow::new();
        f.set_rows(5);
        many(&mut f, 0, 100);
        let scans = f.scans;
        f.set_filter("line").unwrap();
        assert_eq!(f.scans, scans, "compiling looks at no line");
        assert!(f.filtering());
        assert_eq!(f.shown_len(), 0);
        assert!(f.refilter(10));
        assert_eq!(f.scans - scans, 10);
        assert_eq!(f.texts().first().unwrap(), "line 90");
        assert_eq!(f.texts().last().unwrap(), "line 99");
        assert_eq!(
            visible(&f, 5),
            ["line 95", "line 96", "line 97", "line 98", "line 99"]
        );
        while f.filtering() {
            f.refilter(30);
        }
        assert_eq!(f.shown_len(), 100);
        assert_eq!(f.texts().first().unwrap(), "line 0");
        assert!(!f.refilter(10), "nothing left: nothing changed");
    }

    #[test]
    fn follow_a_bad_pattern_does_not_start_a_refilter_and_clearing_is_at_once() {
        let mut f = Follow::new();
        many(&mut f, 0, 10);
        filter(&mut f, "line 1");
        assert!(f.set_filter("(").is_err());
        assert!(!f.filtering());
        assert_eq!(f.texts(), ["line 1"]);
        f.set_filter("").unwrap();
        assert!(!f.filtering());
        assert_eq!(f.shown_len(), 10);
    }

    /// The lines of the ring that pass `pat`, the way a full filter would.
    fn expected(f: &Follow, pat: &str) -> Vec<String> {
        let re = regex::RegexBuilder::new(pat)
            .case_insensitive(true)
            .build()
            .unwrap();
        f.all_lines()
            .into_iter()
            .filter(|(t, k)| *k == LineKind::Marker || re.is_match(t))
            .map(|(t, _)| t)
            .collect()
    }

    #[test]
    fn follow_a_refilter_with_lines_arriving_and_leaving_equals_a_full_filter() {
        for seed in [1u64, 7, 12345] {
            let mut rng = seed;
            let mut next = move |n: u64| {
                rng = rng
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                (rng >> 33) % n
            };
            let mut f = Follow::new();
            f.set_rows(7);
            many(&mut f, 0, 9_500);
            let mut pat = "7";
            f.set_filter(pat).unwrap();
            let mut n = 9_500;
            for _ in 0..200 {
                match next(8) {
                    0..=2 => {
                        f.refilter(next(400) as usize + 1);
                    }
                    3 => {
                        feed_str(&mut f, &format!("line {n}\n"));
                        n += 1;
                    }
                    4 => feed_str(&mut f, &format!("line {n}")), // unfinished
                    5 => feed_str(&mut f, "7\n"),                // completes it
                    6 => {
                        f.marker("-- marker --");
                    }
                    _ => {
                        let to = n + next(700) as usize;
                        many(&mut f, n, to);
                        n = to;
                    }
                }
                if next(40) == 0 {
                    pat = if pat == "7" { "3" } else { "7" };
                    f.set_filter(pat).unwrap();
                }
                // the lines that are shown are always in order and the right ones
                let t = f.texts();
                let want = expected(&f, pat);
                assert!(
                    t.len() <= want.len() && want.ends_with(&t) || f.filtering(),
                    "seed {seed}: only the old end may be missing"
                );
                if !f.filtering() {
                    assert_eq!(t, want, "seed {seed}");
                }
            }
            while f.filtering() {
                f.refilter(333);
            }
            assert_eq!(f.texts(), expected(&f, pat), "seed {seed}");
        }
    }

    #[test]
    fn follow_scroll_right_keeps_a_wanted_position_that_the_screen_cannot_show_now() {
        let mut f = Follow::new();
        f.hscroll = 40;
        f.scroll_right(10);
        assert_eq!(f.hscroll, 40, "never pulled back by a short screen");
        f.scroll_left(usize::MAX);
        assert_eq!(f.hscroll, 32);
        f.hscroll = 0;
        f.scroll_right(10);
        assert_eq!(f.hscroll, 8);
        f.scroll_right(10);
        assert_eq!(f.hscroll, 10);
    }

    #[test]
    fn follow_a_paused_view_moves_on_once_its_top_line_has_left_the_ring() {
        let mut f = Follow::new();
        f.set_rows(3);
        many(&mut f, 0, MAX_LINES);
        f.home();
        assert_eq!(visible(&f, 3), ["line 0", "line 1", "line 2"]);
        many(&mut f, MAX_LINES, MAX_LINES + 5);
        // line 0 is gone: nothing can keep it, the view starts at what is left
        assert_eq!(visible(&f, 3), ["line 5", "line 6", "line 7"]);
    }

    #[test]
    fn follow_field_like_filter_still_matches_plain_logfmt_lines() {
        let mut f = Follow::new();
        f.feed(
            b"ts=1 status=200 path=/ok\n\
              ts=2 STATUS=500 path=/boom\n\
              {\"status\":500,\"msg\":\"json err\"}\n\
              {\"status\":200,\"note\":\"status=500\"}\n",
        );
        f.set_filter("status=500").unwrap();
        while f.filtering() {
            f.refilter(100);
        }
        assert_eq!(
            f.texts(),
            vec![
                "ts=2 STATUS=500 path=/boom",
                "{\"status\":500,\"msg\":\"json err\"}"
            ]
        );
        assert!(!f.filter_ranges("ts=2 STATUS=500 path=/boom").is_empty());
    }

    #[test]
    fn follow_a_json_record_is_kept_whole_up_to_the_json_limit() {
        let mut f = Follow::new();
        let body = "x".repeat(10_000);
        feed_str(&mut f, &format!("  {{\"req_id\":\"{body}\"}}\n"));
        let t = f.shown(0).unwrap().text.clone();
        assert!(t.len() > MAX_LINE_BYTES && !t.ends_with('…'), "{}", t.len());
        assert!(crate::ndjson::parse_line(&t).is_some());
        // too long even for JSON: cut, visibly, and memory stays bounded
        let mut g = Follow::new();
        feed_str(&mut g, "{\"a\":\"");
        let chunk = vec![b'a'; 64 * 1024];
        for _ in 0..8 {
            g.feed(&chunk);
        }
        let t = g.shown(0).unwrap().text.clone();
        assert!(t.ends_with('…'));
        assert!(t.len() <= crate::ndjson::MAX_JSON_LINE_BYTES, "{}", t.len());
        assert!(g.text_bytes() <= crate::ndjson::MAX_JSON_LINE_BYTES);
        // plain text keeps the old cut
        let mut p = Follow::new();
        feed_str(&mut p, &format!("{}\n", "y".repeat(10_000)));
        assert!(p.shown(0).unwrap().text.len() <= MAX_LINE_BYTES);
        assert!(p.shown(0).unwrap().text.ends_with('…'));
    }

    #[test]
    fn follow_a_cut_json_record_does_not_match_a_field_filter_and_has_no_highlight() {
        let mut f = Follow::new();
        let long = format!("{{\"a\":\"{}\"}}\n", "z".repeat(70_000));
        feed_str(&mut f, &long);
        feed_str(&mut f, "{\"req_id\":null}\nplain req_id\n");
        f.set_filter(".req_id").unwrap();
        while f.filtering() {
            f.refilter(100);
        }
        assert_eq!(f.texts(), vec!["plain req_id"]);
        assert!(f.filter_ranges("{\"msg\":\"req_id…").is_empty());
    }

    #[test]
    fn follow_a_field_filter_that_is_no_valid_regex_says_so() {
        let mut f = Follow::new();
        feed_str(&mut f, "{\"a\":1}\n");
        assert!(f.set_filter("msg~[").is_ok());
        let n = f.notice.clone().expect("notice");
        assert!(n.contains('['), "{n}");
        f.notice = None;
        f.set_filter("msg~ok").unwrap();
        assert!(f.notice.is_none());
    }

    #[test]
    fn follow_a_field_filter_on_mostly_plain_lines_tells_once() {
        let mut f = Follow::new();
        feed_str(&mut f, "a=1\nb=2\n{\"a\":1}\n");
        f.set_filter("level!=debug").unwrap();
        assert!(f.notice.is_some());
        f.notice = None;
        f.set_filter("level=error").unwrap();
        assert!(f.notice.is_none(), "only once");
        // mostly JSON: nothing to say
        let mut g = Follow::new();
        feed_str(&mut g, "{\"a\":1}\n{\"a\":2}\nx\n");
        g.set_filter("a=1").unwrap();
        assert!(g.notice.is_none());
        // a plain regex filter never tells
        let mut h = Follow::new();
        feed_str(&mut h, "a\nb\n");
        h.set_filter("a|b").unwrap();
        assert!(h.notice.is_none());
    }

    #[test]
    fn follow_a_short_plain_line_starting_with_a_brace_is_matched_as_text() {
        let mut f = Follow::new();
        feed_str(&mut f, "{req} failed\n{\"a\":1}\n");
        f.set_filter(".req").unwrap();
        while f.filtering() {
            f.refilter(100);
        }
        assert_eq!(f.texts(), vec!["{req} failed"]);
        assert!(!f.filter_ranges("{req} failed").is_empty());
    }
}
