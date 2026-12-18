//! The full-screen file compare (Ctrl+K): the diff runs on a worker thread
//! ([`crate::diff`]); this holds the result, the scroll position and the
//! drawing. Wide windows show the two files side by side, narrow ones one
//! column with `-` / `+` prefixes.

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, TryRecvError};

use unicode_width::UnicodeWidthChar;

use crate::diff::{self, ByteCmp, Kind, LineDiff, Outcome, Why};

/// Below this inner width the unified single-column layout is used.
pub const NARROW: usize = 60;
/// Lines of context kept around a changed block when equal lines are hidden.
pub const CONTEXT: usize = 3;
const TAB: usize = 4;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    Running,
    Done(Outcome),
    Failed(String),
}

/// Which part of a diff row a display line shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Part {
    /// Both sides (side by side), or an equal line (unified).
    Both,
    /// Unified only: the left half of a changed row, drawn as `-`.
    Left,
    /// Unified only: the right half, drawn as `+`.
    Right,
    /// This many equal rows are hidden.
    Gap(usize),
}

/// One screen line: a diff row (or part of one).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Disp {
    pub row: usize,
    pub part: Part,
}

/// The screen lines of `diff` for a layout; with `hide_equal` only changed
/// rows and [`CONTEXT`] rows around them stay, the rest become `Gap`s.
pub fn build_disps(diff: &LineDiff, unified: bool, hide_equal: bool) -> Vec<Disp> {
    let n = diff.rows.len();
    let mut keep = vec![!hide_equal; n];
    if hide_equal {
        for (i, r) in diff.rows.iter().enumerate() {
            if r.kind != Kind::Equal {
                let lo = i.saturating_sub(CONTEXT);
                let hi = (i + CONTEXT + 1).min(n);
                keep[lo..hi].iter_mut().for_each(|k| *k = true);
            }
        }
    }
    let mut out = Vec::new();
    let mut i = 0;
    while i < n {
        if !keep[i] {
            let start = i;
            while i < n && !keep[i] {
                i += 1;
            }
            out.push(Disp {
                row: start,
                part: Part::Gap(i - start),
            });
            continue;
        }
        let row = i;
        match (unified, diff.rows[i].kind) {
            (true, Kind::Replace) => {
                out.push(Disp {
                    row,
                    part: Part::Left,
                });
                out.push(Disp {
                    row,
                    part: Part::Right,
                });
            }
            (true, Kind::Delete) => out.push(Disp {
                row,
                part: Part::Left,
            }),
            (true, Kind::Insert) => out.push(Disp {
                row,
                part: Part::Right,
            }),
            _ => out.push(Disp {
                row,
                part: Part::Both,
            }),
        }
        i += 1;
    }
    out
}

/// Positions in `disps` where a changed block starts.
pub fn hunk_positions(diff: &LineDiff, disps: &[Disp]) -> Vec<usize> {
    let changed =
        |d: &Disp| !matches!(d.part, Part::Gap(_)) && diff.rows[d.row].kind != Kind::Equal;
    let mut out = Vec::new();
    let mut prev = false;
    for (i, d) in disps.iter().enumerate() {
        let c = changed(d);
        if c && !prev {
            out.push(i);
        }
        prev = c;
    }
    out
}

pub struct CompareView {
    pub left: PathBuf,
    pub right: PathBuf,
    pub state: State,
    rx: Receiver<Result<Outcome, String>>,
    /// Index of the first screen line shown.
    pub scroll: usize,
    /// The changed block last jumped to (an index into the hunks).
    pub cur: Option<usize>,
    pub hide_equal: bool,
    unified: bool,
    disps: Vec<Disp>,
    hunk_pos: Vec<usize>,
}

impl CompareView {
    /// Compare on a worker thread.
    pub fn spawn(left: PathBuf, right: PathBuf) -> CompareView {
        Self::spawn_capped(left, right, diff::MAX_BYTES)
    }

    pub fn spawn_capped(left: PathBuf, right: PathBuf, cap: u64) -> CompareView {
        let (tx, rx) = mpsc::channel();
        let (a, b) = (left.clone(), right.clone());
        let started = std::thread::Builder::new()
            .name("hdir-compare".into())
            .spawn(move || {
                // the view may be gone (Esc): then nobody reads the result
                let _ = tx.send(diff::compare_files(&a, &b, cap));
            });
        let mut v = CompareView::new(left, right, rx);
        if let Err(e) = started {
            v.state = State::Failed(e.to_string());
        }
        v
    }

    fn new(left: PathBuf, right: PathBuf, rx: Receiver<Result<Outcome, String>>) -> CompareView {
        CompareView {
            left,
            right,
            state: State::Running,
            rx,
            scroll: 0,
            cur: None,
            hide_equal: false,
            unified: false,
            disps: Vec::new(),
            hunk_pos: Vec::new(),
        }
    }

    /// A finished view (no worker).
    pub fn with_outcome(left: PathBuf, right: PathBuf, outcome: Outcome) -> CompareView {
        let (_tx, rx) = mpsc::channel();
        let mut v = CompareView::new(left, right, rx);
        v.finish(Ok(outcome));
        v
    }

    pub fn running(&self) -> bool {
        self.state == State::Running
    }

    fn lines(&self) -> Option<&LineDiff> {
        match &self.state {
            State::Done(Outcome::Lines(d)) => Some(d),
            _ => None,
        }
    }

    fn finish(&mut self, res: Result<Outcome, String>) {
        match res {
            Ok(o) => {
                self.state = State::Done(o);
                self.relayout();
                self.cur = (self.hunk_pos.first() == Some(&0)).then_some(0);
            }
            Err(e) => self.state = State::Failed(e),
        }
    }

    /// Take the worker's result; true when something changed.
    pub fn poll(&mut self) -> bool {
        if !self.running() {
            return false;
        }
        match self.rx.try_recv() {
            Ok(res) => {
                self.finish(res);
                true
            }
            Err(TryRecvError::Empty) => false,
            Err(TryRecvError::Disconnected) => {
                self.state = State::Failed(
                    crate::i18n::t(
                        "비교 작업이 끝나지 않고 중단됨",
                        "The compare worker stopped",
                    )
                    .into(),
                );
                true
            }
        }
    }

    /// Rebuild the screen lines, keeping the same diff row at the top.
    fn relayout(&mut self) {
        let top = self.disps.get(self.scroll).map(|d| d.row);
        let Some(d) = self.lines() else {
            self.disps.clear();
            self.hunk_pos.clear();
            return;
        };
        let disps = build_disps(d, self.unified, self.hide_equal);
        let pos = hunk_positions(d, &disps);
        self.scroll = match top {
            Some(t) => disps
                .iter()
                .position(|x| x.row >= t)
                .unwrap_or(disps.len().saturating_sub(1)),
            None => 0,
        };
        self.disps = disps;
        self.hunk_pos = pos;
    }

    /// Switch between the side-by-side and the unified layout.
    pub fn set_unified(&mut self, unified: bool) {
        if self.unified != unified {
            self.unified = unified;
            self.relayout();
        }
    }

    pub fn is_unified(&self) -> bool {
        self.unified
    }

    pub fn toggle_equal(&mut self) {
        if self.lines().is_some() {
            self.hide_equal = !self.hide_equal;
            self.relayout();
        }
    }

    /// Number of screen lines.
    pub fn len(&self) -> usize {
        self.disps.len()
    }

    pub fn is_empty(&self) -> bool {
        self.disps.is_empty()
    }

    pub fn scroll_by(&mut self, delta: isize) {
        let last = self.disps.len().saturating_sub(1);
        self.scroll = self.scroll.saturating_add_signed(delta).min(last);
        self.cur = None;
    }

    pub fn home(&mut self) {
        self.scroll = 0;
        self.cur = None;
    }

    /// Down to the last page (the drawing clamps to what fits).
    pub fn end(&mut self) {
        self.scroll = self.disps.len().saturating_sub(1);
        self.cur = None;
    }

    pub fn hunk_count(&self) -> usize {
        self.hunk_pos.len()
    }

    /// Jump to the next changed block; false at the last one.
    pub fn next_hunk(&mut self) -> bool {
        let next = match self.cur {
            Some(c) => c + 1,
            None => match self.hunk_pos.iter().position(|&p| p > self.scroll) {
                Some(i) => i,
                None => return false,
            },
        };
        self.goto_hunk(next)
    }

    /// Jump to the previous changed block; false at the first one.
    pub fn prev_hunk(&mut self) -> bool {
        let prev = match self.cur {
            Some(c) => match c.checked_sub(1) {
                Some(p) => p,
                None => return false,
            },
            None => match self.hunk_pos.iter().rposition(|&p| p < self.scroll) {
                Some(i) => i,
                None => return false,
            },
        };
        self.goto_hunk(prev)
    }

    fn goto_hunk(&mut self, i: usize) -> bool {
        let Some(&pos) = self.hunk_pos.get(i) else {
            return false;
        };
        self.scroll = pos;
        self.cur = Some(i);
        true
    }

    /// The header: "같음" / "3곳 다름 · +4 −2" / ...
    pub fn summary(&self) -> String {
        match &self.state {
            State::Running => crate::tr!("비교 중…", "Comparing…"),
            State::Failed(e) => crate::search_view::clean(e),
            State::Done(Outcome::Same) => crate::tr!("같음", "Identical"),
            State::Done(Outcome::EolOnly) => crate::tr!("줄 끝만 다름", "Only line endings differ"),
            State::Done(Outcome::Lines(d)) => {
                let n = d.hunks.len();
                let at = self.cur.map(|c| c + 1);
                let mut s = match at {
                    Some(c) => crate::tr!("{c}/{n}곳 다름", "{c}/{n} diffs"),
                    None => crate::tr!("{n}곳 다름", "{n} diffs"),
                };
                s.push_str(&format!(" · +{} −{}", d.added, d.removed));
                if d.eol_differs {
                    s.push_str(&crate::tr!(" · 줄 끝도 다름", " · line endings differ too"));
                }
                s
            }
            State::Done(Outcome::Bytes(why, cmp)) => {
                let what = match why {
                    Why::Binary => crate::tr!("이진 파일", "Binary"),
                    Why::Large => crate::tr!("큰 파일", "Large file"),
                    Why::Encoding => crate::tr!("글자 해석 후 같음", "Same after decoding"),
                };
                match cmp {
                    ByteCmp::Same => crate::tr!("{what}: 같음", "{what}: identical"),
                    ByteCmp::DiffersAt(n) => crate::tr!(
                        "{what}: 바이트 {n}에서 다름 (0부터, 0x{n:X})",
                        "{what}: differs at byte {n} (from 0, 0x{n:X})"
                    ),
                }
            }
        }
    }
}

/// Make a line safe to draw: tabs become spaces up to the next tab stop,
/// other control characters become `?`.
pub fn sanitize(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut col = 0;
    for c in s.chars() {
        if c == '\t' {
            let n = TAB - col % TAB;
            out.extend(std::iter::repeat_n(' ', n));
            col += n;
        } else if c.is_control() {
            out.push('?');
            col += 1;
        } else {
            out.push(c);
            col += c.width().unwrap_or(0);
        }
    }
    out
}

fn digits(mut n: usize) -> usize {
    let mut d = 1;
    while n >= 10 {
        n /= 10;
        d += 1;
    }
    d
}

pub fn render(
    frame: &mut ratatui::Frame,
    view: &mut CompareView,
    theme: &crate::theme::Theme,
    hint: &str,
) {
    use ratatui::style::Style;
    use ratatui::text::{Line, Span};
    use ratatui::widgets::{Block, Borders, Paragraph};
    let area = frame.area();
    let base = Style::default().fg(theme.fg).bg(theme.bg);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme.border_active).bg(theme.bg))
        .title(format!(" {} ", view.summary()))
        .title_bottom(format!(" {hint} "))
        .style(base);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let w = inner.width as usize;
    let unified = w < NARROW;
    view.set_unified(unified);
    let (lp, rp) = (
        crate::search_view::clean(&crate::ui::tilde_path(&view.left)),
        crate::search_view::clean(&crate::ui::tilde_path(&view.right)),
    );
    let dim = base.fg(theme.hidden);
    let mut lines: Vec<Line> = Vec::new();
    // header rows: the paths
    if unified {
        lines.push(Line::styled(
            crate::ui::fit_width(
                &format!("--- {}", crate::ui::tail_width(&lp, w.saturating_sub(4))),
                w,
            ),
            base.fg(theme.title),
        ));
        lines.push(Line::styled(
            crate::ui::fit_width(
                &format!("+++ {}", crate::ui::tail_width(&rp, w.saturating_sub(4))),
                w,
            ),
            base.fg(theme.title),
        ));
    } else {
        let lw = w.saturating_sub(1) / 2;
        let rw = w.saturating_sub(1) - lw;
        lines.push(Line::from(vec![
            Span::styled(
                crate::ui::fit_width(&crate::ui::tail_width(&lp, lw), lw),
                base.fg(theme.title),
            ),
            Span::styled("│", dim),
            Span::styled(
                crate::ui::fit_width(&crate::ui::tail_width(&rp, rw), rw),
                base.fg(theme.title),
            ),
        ]));
    }
    let head = lines.len();
    let h = (inner.height as usize).saturating_sub(head);
    view.scroll = view.scroll.min(view.disps.len().saturating_sub(h));
    let State::Done(Outcome::Lines(diff)) = &view.state else {
        lines.push(Line::styled(crate::ui::fit_width(&view.summary(), w), base));
        frame.render_widget(Paragraph::new(lines).style(base), inner);
        return;
    };
    let num_w = digits(
        diff.rows
            .last()
            .map(|r| {
                r.left
                    .iter()
                    .chain(r.right.iter())
                    .map(|c| c.no)
                    .max()
                    .unwrap_or(1)
            })
            .unwrap_or(1),
    );
    let del = base.fg(theme.error);
    let ins = base.fg(theme.exec);
    let cell = |c: &Option<crate::diff::Cell>, width: usize, style: Style| -> Vec<Span<'static>> {
        let Some(c) = c else {
            return vec![Span::styled(" ".repeat(width), base)];
        };
        let text_w = width.saturating_sub(num_w + 1);
        vec![
            Span::styled(
                format!("{:>num_w$} ", c.no)
                    .chars()
                    .take(width)
                    .collect::<String>(),
                dim,
            ),
            Span::styled(crate::ui::fit_width(&sanitize(&c.text), text_w), style),
        ]
    };
    let lw = w.saturating_sub(1) / 2;
    let rw = w.saturating_sub(1) - lw;
    for d in view.disps.iter().skip(view.scroll).take(h) {
        let row = &diff.rows[d.row];
        if let Part::Gap(n) = d.part {
            let msg = crate::tr!("⋯ 같은 {n}줄 ⋯", "⋯ {n} equal lines ⋯");
            lines.push(Line::styled(crate::ui::fit_width(&msg, w), dim));
            continue;
        }
        if unified {
            let (c, sign, style) = match d.part {
                Part::Left => (&row.left, '-', del),
                Part::Right => (&row.right, '+', ins),
                _ => (&row.right, ' ', base),
            };
            let (no, text) = c
                .as_ref()
                .map(|c| (c.no.to_string(), sanitize(&c.text)))
                .unwrap_or_default();
            lines.push(Line::from(vec![
                Span::styled(format!("{no:>num_w$} "), dim),
                Span::styled(format!("{sign} "), style),
                Span::styled(
                    crate::ui::fit_width(&text, w.saturating_sub(num_w + 3)),
                    style,
                ),
            ]));
        } else {
            let (ls, rs) = match row.kind {
                Kind::Equal => (base, base),
                Kind::Delete => (del, base),
                Kind::Insert => (base, ins),
                Kind::Replace => (del, ins),
            };
            let mut spans = cell(&row.left, lw, ls);
            spans.push(Span::styled("│", dim));
            spans.extend(cell(&row.right, rw, rs));
            lines.push(Line::from(spans));
        }
    }
    frame.render_widget(Paragraph::new(lines).style(base), inner);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diff::diff_text;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use std::time::{Duration, Instant};

    fn diff_of(old: &str, new: &str) -> LineDiff {
        match diff_text(old, new) {
            Outcome::Lines(d) => d,
            o => panic!("not lines: {o:?}"),
        }
    }

    fn view(old: &str, new: &str) -> CompareView {
        CompareView::with_outcome("/l/a.txt".into(), "/r/b.txt".into(), diff_text(old, new))
    }

    /// 20 lines, lines 3, 10 and 18 changed (1-based).
    fn three_hunks() -> CompareView {
        let old: String = (1..=20).map(|i| format!("line{i}\n")).collect();
        let new: String = (1..=20)
            .map(|i| match i {
                3 | 10 | 18 => format!("CHANGED{i}\n"),
                _ => format!("line{i}\n"),
            })
            .collect();
        view(&old, &new)
    }

    fn drawn(v: &mut CompareView, w: u16, h: u16) -> Vec<String> {
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        let theme = crate::theme::resolve("mdir", &[]).0;
        t.draw(|f| render(f, v, &theme, "Esc")).unwrap();
        let buf = t.backend().buffer().clone();
        (0..h)
            .map(|y| {
                let mut row = String::new();
                let mut x = 0;
                while x < w {
                    let sym = buf[(x, y)].symbol();
                    row.push_str(sym);
                    x += unicode_width::UnicodeWidthStr::width(sym).max(1) as u16;
                }
                row.trim_end().to_string()
            })
            .collect()
    }

    fn wait(v: &mut CompareView) {
        let t = Instant::now();
        while v.running() {
            v.poll();
            assert!(t.elapsed() < Duration::from_secs(5), "compare timed out");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn side_by_side_has_one_screen_line_per_row() {
        let d = diff_of("a\nb1\nb2\nz\n", "a\nX\nz\n");
        let disps = build_disps(&d, false, false);
        assert_eq!(disps.len(), d.rows.len());
        assert!(disps.iter().all(|x| x.part == Part::Both));
    }

    #[test]
    fn unified_splits_a_replaced_row_into_minus_and_plus() {
        let d = diff_of("a\nb\nz\n", "a\nX\nz\n");
        let disps = build_disps(&d, true, false);
        let parts: Vec<Part> = disps.iter().map(|x| x.part).collect();
        assert_eq!(parts, [Part::Both, Part::Left, Part::Right, Part::Both]);
        assert_eq!(hunk_positions(&d, &disps), [1], "one block, two lines");
    }

    #[test]
    fn hiding_equal_rows_keeps_three_lines_of_context_and_marks_gaps() {
        let old: String = (1..=20).map(|i| format!("l{i}\n")).collect();
        let new = old.replace("l10\n", "X\n");
        let d = diff_of(&old, &new);
        let disps = build_disps(&d, false, true);
        // rows 7..=13 stay (index 6..=12), 0..6 and 13..20 are gaps
        assert_eq!(disps.first().unwrap().part, Part::Gap(6));
        assert_eq!(disps.last().unwrap().part, Part::Gap(7));
        assert_eq!(disps.len(), 7 + 2);
        assert_eq!(hunk_positions(&d, &disps), [1 + 3]);
    }

    #[test]
    fn next_and_previous_hunk_walk_the_blocks_and_stop_at_the_ends() {
        let mut v = three_hunks();
        assert_eq!(v.hunk_count(), 3);
        assert_eq!(v.cur, None);
        assert!(v.next_hunk());
        assert_eq!((v.scroll, v.cur), (2, Some(0)));
        assert!(v.next_hunk());
        assert_eq!((v.scroll, v.cur), (9, Some(1)));
        assert!(v.next_hunk());
        assert_eq!((v.scroll, v.cur), (17, Some(2)));
        assert!(!v.next_hunk(), "no block after the last");
        assert_eq!(v.cur, Some(2));
        assert!(v.prev_hunk());
        assert_eq!((v.scroll, v.cur), (9, Some(1)));
        assert!(v.prev_hunk());
        assert!(!v.prev_hunk(), "no block before the first");
        assert_eq!(v.scroll, 2);
    }

    #[test]
    fn jumping_works_from_a_hand_scrolled_position() {
        let mut v = three_hunks();
        v.scroll_by(11);
        assert!(v.next_hunk());
        assert_eq!(v.scroll, 17, "the first block below the top line");
        v.scroll_by(-1);
        assert!(v.prev_hunk());
        assert_eq!(v.scroll, 9, "the last block above");
    }

    #[test]
    fn jumps_keep_working_when_the_last_page_clamps_the_scroll() {
        let mut v = three_hunks();
        v.next_hunk();
        v.next_hunk();
        v.next_hunk();
        // a 6-line body: the drawing clamps the scroll to 20 - 6
        let _ = drawn(&mut v, 80, 9);
        assert!(v.scroll < 17);
        assert!(
            v.prev_hunk(),
            "previous goes from the block 3, not the scroll"
        );
        assert_eq!(v.cur, Some(1));
        assert!(v.next_hunk());
        assert_eq!(v.cur, Some(2));
    }

    #[test]
    fn a_leading_block_is_the_current_one_and_there_is_no_next_without_more() {
        let mut v = view("a\nb\n", "X\nb\n");
        assert_eq!(v.cur, Some(0));
        assert!(!v.next_hunk());
        assert!(!v.prev_hunk());
    }

    #[test]
    fn scrolling_clamps_at_both_ends() {
        let mut v = three_hunks();
        v.scroll_by(-5);
        assert_eq!(v.scroll, 0);
        v.scroll_by(500);
        assert_eq!(v.scroll, v.len() - 1);
        v.home();
        assert_eq!(v.scroll, 0);
        v.end();
        // drawn: the last page fills the body, nothing scrolls past it
        let rows = drawn(&mut v, 80, 9);
        assert!(rows.iter().any(|r| r.contains("line20")), "{rows:?}");
        assert_eq!(v.scroll, 20 - 6);
        v.scroll_by(1);
        let _ = drawn(&mut v, 80, 9);
        assert_eq!(v.scroll, 20 - 6, "no scrolling past the end");
        let mut empty = view("", "");
        empty.scroll_by(3);
        empty.end();
        assert_eq!(empty.scroll, 0);
    }

    #[test]
    fn toggling_equal_lines_keeps_the_top_row_and_the_hunks() {
        let mut v = three_hunks();
        v.scroll_by(9);
        v.toggle_equal();
        assert!(v.hide_equal);
        assert_eq!(v.hunk_count(), 3);
        let top = v.disps[v.scroll].row;
        assert!(top >= 9, "{top}");
        v.toggle_equal();
        assert_eq!(v.len(), 20);
    }

    #[test]
    fn tabs_and_control_characters_are_drawn_safely() {
        assert_eq!(sanitize("a\tb"), "a   b");
        assert_eq!(sanitize("\tx"), "    x");
        assert_eq!(sanitize("ab\x1b[31m\u{7}c\r"), "ab?[31m?c?");
        // a wide character moves the tab stop by its width
        assert_eq!(sanitize("한\tx"), "한  x");
    }

    #[test]
    fn side_by_side_columns_stay_aligned_with_wide_characters() {
        crate::i18n::set_lang(crate::i18n::Lang::En);
        let mut v = view("가나다\nsame\n끝\n", "가나라\nsame\nend\n");
        let rows = drawn(&mut v, 70, 8);
        let sep = |r: &str| {
            let mut x = 0;
            for c in r.chars() {
                if c == '│' {
                    return x;
                }
                x += unicode_width::UnicodeWidthChar::width(c).unwrap_or(0);
            }
            panic!("no separator in {r:?}");
        };
        // header + three body rows share the separator column
        let cols: Vec<usize> = rows[1..5].iter().map(|r| sep(r)).collect();
        assert!(cols.iter().all(|&c| c == cols[0]), "{cols:?} {rows:?}");
        assert!(rows[2].contains("1 가나다"), "{rows:?}");
        assert!(rows[2].contains("1 가나라"), "{rows:?}");
        assert!(rows[2].find("가나다") < rows[2].find("가나라"));
    }

    #[test]
    fn narrow_windows_fall_back_to_a_unified_column() {
        crate::i18n::set_lang(crate::i18n::Lang::En);
        let mut v = view("a\nb\nc\n", "a\nX\nc\n");
        let rows = drawn(&mut v, 40, 10);
        assert!(v.is_unified());
        assert!(rows.iter().all(|r| !r.contains("│ ") || r.starts_with('│')));
        let body: Vec<&str> = rows.iter().map(|r| r.trim_matches('│').trim()).collect();
        assert!(body.contains(&"--- /l/a.txt"), "{rows:?}");
        assert!(body.contains(&"+++ /r/b.txt"), "{rows:?}");
        assert!(body.contains(&"2 - b"), "{rows:?}");
        assert!(body.contains(&"2 + X"), "{rows:?}");
        assert!(body.contains(&"3   c"), "{rows:?}");
        // widening flips back
        let _ = drawn(&mut v, 100, 10);
        assert!(!v.is_unified());
    }

    #[test]
    fn switching_layout_keeps_the_same_row_on_top() {
        let mut v = three_hunks();
        v.scroll_by(12);
        let _ = drawn(&mut v, 100, 9);
        let top = v.disps[v.scroll].row;
        let _ = drawn(&mut v, 40, 9);
        assert!(v.is_unified());
        assert_eq!(v.disps[v.scroll].row, top);
    }

    const SNAPSHOT: [&str; 8] = [
        "┌ 2 diffs · +2 −1 ─────────────────────────────────────────────┐",
        "│/l/a.txt                      │/r/b.txt                       │",
        "│1 one                         │1 one                          │",
        "│2 two                         │2 2                            │",
        "│3 three                       │3 three                        │",
        "│                              │4 four                         │",
        "│                                                              │",
        "└ Esc ─────────────────────────────────────────────────────────┘",
    ];

    #[test]
    fn snapshot_of_the_side_by_side_view() {
        crate::i18n::set_lang(crate::i18n::Lang::En);
        let mut v = view("one\ntwo\nthree\n", "one\n2\nthree\nfour\n");
        let rows = drawn(&mut v, 64, 8);
        assert_eq!(rows, SNAPSHOT);
    }

    #[test]
    fn changed_lines_use_the_theme_colors() {
        crate::i18n::set_lang(crate::i18n::Lang::En);
        let theme = crate::theme::resolve("mdir", &[]).0;
        let mut v = view("a\nold\n", "a\nnew\n");
        let mut t = Terminal::new(TestBackend::new(80, 8)).unwrap();
        t.draw(|f| render(f, &mut v, &theme, "Esc")).unwrap();
        let buf = t.backend().buffer().clone();
        let find = |word: &str| {
            (0..8u16)
                .find_map(|y| {
                    let row: String = (0..80u16).map(|x| buf[(x, y)].symbol()).collect();
                    row.find(word).map(|x| (x as u16, y))
                })
                .unwrap_or_else(|| panic!("{word} not drawn"))
        };
        let (x, y) = find("old");
        assert_eq!(buf[(x, y)].fg, theme.error, "deleted on the left");
        let (x, y) = find("new");
        assert_eq!(buf[(x, y)].fg, theme.exec, "inserted on the right");
        let (x, y) = find("a  ");
        assert_ne!(buf[(x, y)].fg, theme.error);
        assert_ne!(buf[(x, y)].fg, theme.exec);
    }

    #[test]
    fn the_header_shows_both_paths_with_the_platform_separator() {
        crate::i18n::set_lang(crate::i18n::Lang::En);
        let sep = std::path::MAIN_SEPARATOR;
        let (l, r) = (
            PathBuf::from(format!("{sep}tmp{sep}한글 dir{sep}a b.txt")),
            PathBuf::from(format!("{sep}tmp{sep}it's.txt")),
        );
        let mut v = CompareView::with_outcome(l, r, diff_text("a\n", "b\n"));
        let rows = drawn(&mut v, 80, 6);
        assert!(
            rows[1].contains(&format!("{sep}tmp{sep}한글 dir{sep}a b.txt")),
            "{rows:?}"
        );
        assert!(
            rows[1].contains(&format!("{sep}tmp{sep}it's.txt")),
            "{rows:?}"
        );
    }

    #[test]
    fn summaries_for_every_outcome() {
        crate::i18n::set_lang(crate::i18n::Lang::En);
        let s = |o: Outcome| CompareView::with_outcome("a".into(), "b".into(), o).summary();
        assert_eq!(s(Outcome::Same), "Identical");
        assert_eq!(s(Outcome::EolOnly), "Only line endings differ");
        assert_eq!(
            s(Outcome::Bytes(Why::Binary, ByteCmp::Same)),
            "Binary: identical"
        );
        assert_eq!(
            s(Outcome::Bytes(Why::Large, ByteCmp::DiffersAt(255))),
            "Large file: differs at byte 255 (from 0, 0xFF)"
        );
        assert_eq!(s(diff_text("a\nb\n", "a\nc\nd\n")), "1 diffs · +2 −1");
        let crlf = s(diff_text("a\r\nb\r\n", "a\nc\n"));
        assert!(crlf.ends_with("line endings differ too"), "{crlf}");
        crate::i18n::set_lang(crate::i18n::Lang::Ko);
        assert_eq!(s(Outcome::Same), "같음");
        assert_eq!(s(Outcome::EolOnly), "줄 끝만 다름");
        assert_eq!(s(diff_text("a\nb\n", "a\nc\n")), "1곳 다름 · +1 −1");
        crate::i18n::set_lang(crate::i18n::Lang::En);
    }

    #[test]
    fn non_line_outcomes_draw_their_summary() {
        crate::i18n::set_lang(crate::i18n::Lang::En);
        let mut v = CompareView::with_outcome(
            "a".into(),
            "b".into(),
            Outcome::Bytes(Why::Binary, ByteCmp::DiffersAt(7)),
        );
        let rows = drawn(&mut v, 60, 6);
        assert!(rows[0].contains("Binary: differs at byte 7"), "{rows:?}");
    }

    #[test]
    fn the_worker_delivers_the_diff_and_the_view_shows_comparing_until_then() {
        crate::i18n::set_lang(crate::i18n::Lang::En);
        let t = tempfile::tempdir().unwrap();
        let (a, b) = (t.path().join("a b.txt"), t.path().join("한글.txt"));
        std::fs::write(&a, "1\n2\n").unwrap();
        std::fs::write(&b, "1\n3\n").unwrap();
        let mut v = CompareView::spawn(a, b);
        if v.running() {
            assert_eq!(v.summary(), "Comparing…");
            let rows = drawn(&mut v, 60, 6);
            assert!(rows[0].contains("Comparing…"), "{rows:?}");
        }
        wait(&mut v);
        assert!(matches!(&v.state, State::Done(Outcome::Lines(d)) if d.hunks == [1]));
    }

    #[test]
    fn the_worker_can_force_the_byte_path_with_a_small_cap() {
        let t = tempfile::tempdir().unwrap();
        let (a, b) = (t.path().join("a"), t.path().join("b"));
        std::fs::write(&a, "hello world\n").unwrap();
        std::fs::write(&b, "hello there\n").unwrap();
        let mut v = CompareView::spawn_capped(a, b, 4);
        wait(&mut v);
        assert_eq!(
            v.state,
            State::Done(Outcome::Bytes(Why::Large, ByteCmp::DiffersAt(6)))
        );
    }

    #[test]
    fn a_failed_compare_shows_the_error() {
        let t = tempfile::tempdir().unwrap();
        let mut v = CompareView::spawn(t.path().to_path_buf(), t.path().join("none"));
        wait(&mut v);
        assert!(matches!(v.state, State::Failed(_)));
        assert!(!v.summary().is_empty());
    }

    #[test]
    fn dropping_the_view_while_the_worker_runs_is_harmless() {
        let t = tempfile::tempdir().unwrap();
        let a = t.path().join("a");
        std::fs::write(&a, "x\n").unwrap();
        let v = CompareView::spawn(a.clone(), a);
        drop(v);
    }
}
