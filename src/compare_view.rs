//! The full-screen file compare (Ctrl+K): the diff and both screen layouts
//! are built on a worker thread ([`compute`]); this holds the result, the
//! scroll position and the drawing. Wide windows show the two files side by
//! side, narrow ones one column with `-` / `+` prefixes.
//!
//! The UI thread only swaps the finished result in and indexes into it:
//! switching layout or hiding equal lines picks another precomputed
//! [`Layout`] and finds the top row by binary search.

use crate::spots::{self, Spot};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};

use unicode_width::UnicodeWidthChar;

use crate::diff::{self, ByteCmp, Kind, LineDiff, Outcome, Why};

/// Below this inner width the unified single-column layout is used.
pub const NARROW: usize = 60;
/// Lines of context kept around a changed block when equal lines are hidden.
pub const CONTEXT: usize = 3;
const TAB: usize = 4;
/// Colours closer than this (sum of channel differences) to the background
/// are not trusted: the row is drawn reversed instead.
const MIN_CONTRAST: u32 = 300;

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
    Gap(u32),
}

/// One screen line: a diff row (or part of one).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Disp {
    pub row: u32,
    pub part: Part,
}

/// The screen lines of `diff` for a layout; with `hide_equal` only changed
/// rows and [`CONTEXT`] rows around them stay, the rest become `Gap`s.
/// A row or position as the compact `u32` the layouts hold.
fn u(n: usize) -> u32 {
    debug_assert!(n < u32::MAX as usize, "{n} does not fit a u32");
    n as u32
}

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
    let mut out = Vec::with_capacity(n);
    let mut i = 0;
    while i < n {
        if !keep[i] {
            let start = i;
            while i < n && !keep[i] {
                i += 1;
            }
            out.push(Disp {
                row: u(start),
                part: Part::Gap(u(i - start)),
            });
            continue;
        }
        let row = u(i);
        let mut push = |part| out.push(Disp { row, part });
        match (unified, diff.rows[i].kind) {
            (true, Kind::Replace) => {
                push(Part::Left);
                push(Part::Right);
            }
            (true, Kind::Delete) => push(Part::Left),
            (true, Kind::Insert) => push(Part::Right),
            _ => push(Part::Both),
        }
        i += 1;
    }
    out
}

/// Positions in `disps` where a changed block starts.
pub fn hunk_positions(diff: &LineDiff, disps: &[Disp]) -> Vec<u32> {
    let changed =
        |d: &Disp| !matches!(d.part, Part::Gap(_)) && diff.rows[d.row as usize].kind != Kind::Equal;
    let mut out = Vec::new();
    let mut prev = false;
    for (i, d) in disps.iter().enumerate() {
        let c = changed(d);
        if c && !prev {
            out.push(u(i));
        }
        prev = c;
    }
    out
}

/// The screen lines of one layout and where its changed blocks start.
#[derive(Debug, Default)]
pub struct Layout {
    pub disps: Vec<Disp>,
    pub hunk_pos: Vec<u32>,
}

impl Layout {
    fn build(d: &LineDiff, unified: bool, hide_equal: bool) -> Layout {
        let disps = build_disps(d, unified, hide_equal);
        let hunk_pos = hunk_positions(d, &disps);
        Layout { disps, hunk_pos }
    }
}

/// All four layouts (side by side / unified, each with and without the equal
/// lines), so the UI thread never builds one.
#[derive(Debug, Default)]
pub struct Layouts([Layout; 4]);

impl Layouts {
    fn build(d: &LineDiff) -> Layouts {
        let l = |u, h| Layout::build(d, u, h);
        Layouts([
            l(false, false),
            l(false, true),
            l(true, false),
            l(true, true),
        ])
    }

    fn get(&self, unified: bool, hide_equal: bool) -> &Layout {
        &self.0[usize::from(unified) * 2 + usize::from(hide_equal)]
    }
}

/// What the worker hands over.
#[derive(Debug)]
pub struct Computed {
    pub outcome: Outcome,
    layouts: Option<Box<Layouts>>,
}

impl Computed {
    pub fn new(outcome: Outcome) -> Computed {
        let layouts = match &outcome {
            Outcome::Lines(d) => Some(Box::new(Layouts::build(d))),
            _ => None,
        };
        Computed { outcome, layouts }
    }
}

/// The whole job of the worker: compare, then build the layouts. With `mask`
/// the lines of a secret `.env` (by its name, or by where a link leads) are
/// kept with their values hidden.
pub fn compute(
    a: &Path,
    b: &Path,
    cap: u64,
    mask: bool,
    cancel: &AtomicBool,
) -> Result<Computed, String> {
    let mut outcome = diff::compare_files(a, b, cap, cancel)?;
    if mask {
        let secret = [a, b].map(crate::env_guard::is_secret_env_resolved);
        match &mut outcome {
            Outcome::Lines(lines) => lines.mask(secret),
            Outcome::Bytes(_, cmp) if secret.contains(&true) => {
                if matches!(cmp, ByteCmp::DiffersAt(_)) {
                    *cmp = ByteCmp::Differs;
                }
            }
            _ => {}
        }
    }
    if cancel.load(Ordering::Relaxed) {
        return Ok(Computed {
            outcome: Outcome::Cancelled,
            layouts: None,
        });
    }
    Ok(Computed::new(outcome))
}

/// What a view's worker does; the flag is set when nobody waits any more.
pub type Work = Box<dyn FnOnce(&AtomicBool) -> Result<Computed, String> + Send>;

pub struct CompareView {
    pub left: PathBuf,
    pub right: PathBuf,
    /// What the two sides are called, where they are not files.
    names: Option<[String; 2]>,
    pub state: State,
    rx: Receiver<Result<Computed, String>>,
    cancel: Arc<AtomicBool>,
    /// Index of the first screen line shown.
    pub scroll: usize,
    /// The changed block last jumped to (an index into the hunks).
    pub cur: Option<usize>,
    pub hide_equal: bool,
    unified: bool,
    layouts: Option<Box<Layouts>>,
    /// Rows of the body at the last draw (for the page step).
    body_h: usize,
}

impl Drop for CompareView {
    /// Closing stops the worker; its result is never read.
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl CompareView {
    /// Compare on a worker thread.
    pub fn spawn(left: PathBuf, right: PathBuf) -> CompareView {
        Self::spawn_capped(left, right, diff::MAX_BYTES)
    }

    /// [`spawn`](Self::spawn) with the `mask_env` setting: see [`compute`].
    pub fn spawn_masking(left: PathBuf, right: PathBuf, mask: bool) -> CompareView {
        Self::spawn_with(left, right, diff::MAX_BYTES, mask)
    }

    pub fn spawn_capped(left: PathBuf, right: PathBuf, cap: u64) -> CompareView {
        Self::spawn_with(left, right, cap, false)
    }

    fn spawn_with(left: PathBuf, right: PathBuf, cap: u64, mask: bool) -> CompareView {
        let (a, b) = (left.clone(), right.clone());
        let work = Box::new(move |flag: &AtomicBool| compute(&a, &b, cap, mask, flag));
        Self::spawn_work(left, right, work)
    }

    /// Two contents that `work` gets and compares, on a worker thread.
    pub fn spawn_named(names: [String; 2], work: Work) -> CompareView {
        let mut v = Self::spawn_work(PathBuf::new(), PathBuf::new(), work);
        v.names = Some(names);
        v
    }

    fn spawn_work(left: PathBuf, right: PathBuf, work: Work) -> CompareView {
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&cancel);
        let started = std::thread::Builder::new()
            .name("hdir-compare".into())
            .spawn(move || {
                // the view may be gone (Esc): then nobody reads the result
                let _ = tx.send(work(&flag));
            });
        let mut v = CompareView::new(left, right, rx, cancel);
        if let Err(e) = started {
            v.state = State::Failed(e.to_string());
        }
        v
    }

    fn new(
        left: PathBuf,
        right: PathBuf,
        rx: Receiver<Result<Computed, String>>,
        cancel: Arc<AtomicBool>,
    ) -> CompareView {
        CompareView {
            left,
            right,
            names: None,
            state: State::Running,
            rx,
            cancel,
            scroll: 0,
            cur: None,
            hide_equal: false,
            unified: false,
            layouts: None,
            body_h: 0,
        }
    }

    /// A finished view (no worker).
    pub fn with_outcome(left: PathBuf, right: PathBuf, outcome: Outcome) -> CompareView {
        let (_tx, rx) = mpsc::channel();
        let mut v = CompareView::new(left, right, rx, Arc::new(AtomicBool::new(false)));
        v.finish(Ok(Computed::new(outcome)));
        v
    }

    /// The flag the worker watches (set when the view closes).
    pub fn cancel_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.cancel)
    }

    pub fn running(&self) -> bool {
        self.state == State::Running
    }

    /// The screen lines of the current layout (none until a line diff is in).
    pub fn layout(&self) -> Option<&Layout> {
        self.layouts
            .as_ref()
            .map(|l| l.get(self.unified, self.hide_equal))
    }

    /// Swap the worker's result in: no work proportional to its size.
    fn finish(&mut self, res: Result<Computed, String>) {
        match res {
            Ok(c) => {
                self.state = State::Done(c.outcome);
                self.layouts = c.layouts;
                self.scroll = 0;
                self.cur = self
                    .layout()
                    .filter(|l| l.hunk_pos.first() == Some(&0))
                    .map(|_| 0);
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
                    crate::i18n::t("비교 작업이 중단됨", "The compare worker stopped").into(),
                );
                true
            }
        }
    }

    /// Change the layout flags keeping the same diff row on top. The layouts
    /// are ready; only the top row is looked up (binary search).
    fn switch(&mut self, change: impl FnOnce(&mut Self)) {
        let top = self
            .layout()
            .and_then(|l| l.disps.get(self.scroll))
            .map(|d| d.row);
        change(self);
        if let (Some(t), Some(l)) = (top, self.layout()) {
            let pos = l.disps.partition_point(|d| d.row < t);
            // the row itself, or when it is hidden the gap that holds it
            // (the last line at or before it)
            let hit = l.disps.get(pos).is_some_and(|d| d.row == t);
            let pos = if hit { pos } else { pos.saturating_sub(1) };
            self.scroll = pos.min(l.disps.len().saturating_sub(1));
        }
    }

    /// Switch between the side-by-side and the unified layout.
    pub fn set_unified(&mut self, unified: bool) {
        if self.unified != unified {
            self.switch(|v| v.unified = unified);
        }
    }

    pub fn is_unified(&self) -> bool {
        self.unified
    }

    pub fn toggle_equal(&mut self) {
        if self.layouts.is_some() {
            self.switch(|v| v.hide_equal = !v.hide_equal);
        }
    }

    /// Number of screen lines.
    pub fn len(&self) -> usize {
        self.layout().map_or(0, |l| l.disps.len())
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// How far PageUp / PageDown move: the body of the last draw, less one.
    pub fn page(&self) -> isize {
        self.body_h.saturating_sub(1).max(1) as isize
    }

    pub fn scroll_by(&mut self, delta: isize) {
        let last = self.len().saturating_sub(1);
        self.scroll = self.scroll.saturating_add_signed(delta).min(last);
        self.cur = None;
    }

    pub fn home(&mut self) {
        self.scroll = 0;
        self.cur = None;
    }

    /// Down to the last page (the drawing clamps to what fits).
    pub fn end(&mut self) {
        self.scroll = self.len().saturating_sub(1);
        self.cur = None;
    }

    pub fn hunk_count(&self) -> usize {
        self.layout().map_or(0, |l| l.hunk_pos.len())
    }

    fn hunk_at(&self, i: usize) -> Option<usize> {
        self.layout()
            .and_then(|l| l.hunk_pos.get(i))
            .map(|&p| p as usize)
    }

    /// Jump to the next changed block; false at the last one.
    pub fn next_hunk(&mut self) -> bool {
        let next = match self.cur {
            Some(c) => c + 1,
            None => {
                let Some(l) = self.layout() else {
                    return false;
                };
                match l.hunk_pos.iter().position(|&p| p as usize > self.scroll) {
                    Some(i) => i,
                    None => return false,
                }
            }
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
            None => {
                let Some(l) = self.layout() else {
                    return false;
                };
                match l.hunk_pos.iter().rposition(|&p| (p as usize) < self.scroll) {
                    Some(i) => i,
                    None => return false,
                }
            }
        };
        self.goto_hunk(prev)
    }

    fn goto_hunk(&mut self, i: usize) -> bool {
        let Some(pos) = self.hunk_at(i) else {
            return false;
        };
        self.scroll = pos;
        self.cur = Some(i);
        true
    }

    /// The two sides as the header names them (not yet cut to its width).
    fn sides(&self) -> [String; 2] {
        let shown = |p: &Path| crate::search_view::clean(&crate::ui::tilde_path(p));
        match &self.names {
            Some(names) => names.each_ref().map(|n| crate::search_view::clean(n)),
            None => [shown(&self.left), shown(&self.right)],
        }
    }

    /// The header: "같음" / "3곳 다름 · +4 −2" / ...
    pub fn summary(&self) -> String {
        match &self.state {
            State::Running => crate::tr!("비교 중…", "Comparing…"),
            State::Failed(e) => crate::search_view::clean(e),
            State::Done(Outcome::Same) => crate::tr!("같음", "Identical"),
            State::Done(Outcome::EolOnly) => {
                crate::tr!("줄 끝만 다름", "Only line endings differ")
            }
            State::Done(Outcome::Cancelled) => crate::tr!("취소됨", "Cancelled"),
            State::Done(Outcome::Lines(d)) => {
                let n = d.hunks.len();
                let mut s = match self.cur.map(|c| c + 1) {
                    Some(c) if n == 1 => crate::tr!("{c}/{n}곳 다름", "{c}/{n} difference"),
                    Some(c) => crate::tr!("{c}/{n}곳 다름", "{c}/{n} differences"),
                    None if n == 1 => crate::tr!("{n}곳 다름", "{n} difference"),
                    None => crate::tr!("{n}곳 다름", "{n} differences"),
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
                    Why::Encoding => crate::tr!("UTF-8이 아닌 바이트", "Not valid UTF-8"),
                };
                match cmp {
                    ByteCmp::Same => crate::tr!("{what}: 같음", "{what}: identical"),
                    ByteCmp::Unknown => crate::tr!(
                        "{what}: 비교 중 파일이 바뀐 듯함",
                        "{what}: the file seems to have changed while comparing"
                    ),
                    ByteCmp::Differs => crate::tr!("{what}: 다름", "{what}: differs"),
                    ByteCmp::DiffersAt(n) => crate::tr!(
                        "{what}: 바이트 {n}에서 다름 (0부터, 0x{n:X})",
                        "{what}: differs at byte {n} (from 0, 0x{n:X})"
                    ),
                }
            }
        }
    }
}

/// Characters drawn as `?`: control characters and the invisible format
/// characters that reorder or hide text.
pub fn is_unsafe_char(c: char) -> bool {
    crate::search_view::is_unsafe(c)
}

/// Make the start of a line safe to draw, walking it only until `limit`
/// columns are filled (plus the character that crosses it): tabs become
/// spaces up to the next tab stop, unsafe characters become `?`.
pub fn sanitize_upto(s: &str, limit: usize) -> String {
    let mut out = String::new();
    let mut col = 0;
    for c in s.chars() {
        if col > limit {
            break;
        }
        if c == '\t' {
            let n = TAB - col % TAB;
            out.extend(std::iter::repeat_n(' ', n));
            col += n;
        } else if is_unsafe_char(c) {
            out.push('?');
            col += 1;
        } else {
            out.push(c);
            col += c.width().unwrap_or(0);
        }
    }
    out
}

/// A whole line made safe (see [`sanitize_upto`]).
pub fn sanitize(s: &str) -> String {
    sanitize_upto(s, usize::MAX)
}

/// `s` made safe and fitted to exactly `width` columns; a very long line is
/// only walked as far as it shows.
pub fn sanitize_fit(s: &str, width: usize) -> String {
    crate::ui::fit_width(&sanitize_upto(s, width), width)
}

fn digits(mut n: usize) -> usize {
    let mut d = 1;
    while n >= 10 {
        n /= 10;
        d += 1;
    }
    d
}

/// WCAG contrast ratio of two colours (1 to 21); `None` for the terminal's own.
pub fn contrast(a: ratatui::style::Color, b: ratatui::style::Color) -> Option<f64> {
    let lum = |c| {
        let (r, g, b) = rgb_of(c)?;
        let l = |v: u8| {
            let v = f64::from(v) / 255.0;
            if v <= 0.03928 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        Some(0.2126 * l(r) + 0.7152 * l(g) + 0.0722 * l(b))
    };
    let (a, b) = (lum(a)?, lum(b)?);
    Some((a.max(b) + 0.05) / (a.min(b) + 0.05))
}

/// A colour as RGB, whatever way the theme holds it (truecolor, xterm-256
/// index, one of the 16 ANSI colours).
pub(crate) fn rgb_of(c: ratatui::style::Color) -> Option<(u8, u8, u8)> {
    use ratatui::style::Color as C;
    const ANSI: [(u8, u8, u8); 16] = [
        (0, 0, 0),
        (170, 0, 0),
        (0, 170, 0),
        (170, 85, 0),
        (0, 0, 170),
        (170, 0, 170),
        (0, 170, 170),
        (170, 170, 170),
        (85, 85, 85),
        (255, 85, 85),
        (85, 255, 85),
        (255, 255, 85),
        (85, 85, 255),
        (255, 85, 255),
        (85, 255, 255),
        (255, 255, 255),
    ];
    let indexed = |i: u8| match i {
        0..=15 => Some(ANSI[i as usize]),
        16..=231 => {
            const LEVELS: [u8; 6] = [0, 95, 135, 175, 215, 255];
            let n = (i - 16) as usize;
            Some((LEVELS[n / 36], LEVELS[n / 6 % 6], LEVELS[n % 6]))
        }
        _ => {
            let g = 8 + 10 * (i - 232);
            Some((g, g, g))
        }
    };
    match c {
        C::Rgb(r, g, b) => Some((r, g, b)),
        C::Indexed(i) => indexed(i),
        C::Black => indexed(0),
        C::Red => indexed(1),
        C::Green => indexed(2),
        C::Yellow => indexed(3),
        C::Blue => indexed(4),
        C::Magenta => indexed(5),
        C::Cyan => indexed(6),
        C::Gray => indexed(7),
        C::DarkGray => indexed(8),
        C::LightRed => indexed(9),
        C::LightGreen => indexed(10),
        C::LightYellow => indexed(11),
        C::LightBlue => indexed(12),
        C::LightMagenta => indexed(13),
        C::LightCyan => indexed(14),
        C::White => indexed(15),
        C::Reset => None,
    }
}

/// Colours that are the background's own family cannot carry a change.
fn low_contrast(c: ratatui::style::Color, bg: ratatui::style::Color) -> bool {
    match (rgb_of(c), rgb_of(bg)) {
        (Some((a, b, c2)), Some((x, y, z))) => {
            u32::from(a.abs_diff(x)) + u32::from(b.abs_diff(y)) + u32::from(c2.abs_diff(z))
                < MIN_CONTRAST
        }
        _ => c == bg,
    }
}

/// Style of a changed line: the theme colour in bold, or the theme's own
/// foreground / background swapped when that colour would not stand out.
/// The `-` / `+` / `~` gutter marks carry the meaning either way.
fn change_style(
    base: ratatui::style::Style,
    color: ratatui::style::Color,
    bg: ratatui::style::Color,
) -> ratatui::style::Style {
    use ratatui::style::Modifier;
    if low_contrast(color, bg) {
        base.add_modifier(Modifier::REVERSED | Modifier::BOLD)
    } else {
        base.fg(color).add_modifier(Modifier::BOLD)
    }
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
    spots::note(inner, Spot::Turns);
    let [lp, rp] = view.sides();
    let dim = base.fg(theme.hidden);
    let title = base.fg(theme.title);
    let mut lines: Vec<Line> = Vec::new();
    let (lw, rw) = {
        let l = w.saturating_sub(1) / 2;
        (l, w.saturating_sub(1) - l)
    };
    // header rows: the paths (the tail, which holds the file name)
    let path_cell =
        |p: &str, width: usize| crate::ui::fit_width(&crate::ui::tail_width(p, width), width);
    if unified {
        let room = w.saturating_sub(4);
        lines.push(Line::styled(
            crate::ui::fit_width(&format!("--- {}", crate::ui::tail_width(&lp, room)), w),
            title,
        ));
        lines.push(Line::styled(
            crate::ui::fit_width(&format!("+++ {}", crate::ui::tail_width(&rp, room)), w),
            title,
        ));
    } else {
        lines.push(Line::from(vec![
            Span::styled(path_cell(&lp, lw), title),
            Span::styled("│", dim),
            Span::styled(path_cell(&rp, rw), title),
        ]));
    }
    let h = (inner.height as usize).saturating_sub(lines.len());
    view.body_h = h;
    let len = view.len();
    view.scroll = view.scroll.min(len.saturating_sub(h));
    let (State::Done(Outcome::Lines(diff)), Some(layout)) = (&view.state, view.layout()) else {
        lines.push(Line::styled(crate::ui::fit_width(&view.summary(), w), base));
        frame.render_widget(Paragraph::new(lines).style(base), inner);
        return;
    };
    // wide enough for the longer file, so both columns line up
    let num_w = digits(diff.left_len().max(diff.right_len()));
    let del = change_style(base, theme.error, theme.bg);
    let ins = change_style(base, theme.exec, theme.bg);
    let cell = |c: Option<(usize, &str)>, mark: char, width: usize, style: Style, pre: Style| {
        let Some((no, text)) = c else {
            return vec![Span::styled(" ".repeat(width), base)];
        };
        let prefix: String = format!("{mark}{no:>num_w$} ").chars().take(width).collect();
        let text_w = width.saturating_sub(num_w + 2);
        vec![
            Span::styled(prefix, pre),
            Span::styled(sanitize_fit(text, text_w), style),
        ]
    };
    for d in layout.disps.iter().skip(view.scroll).take(h) {
        let row = &diff.rows[d.row as usize];
        if let Part::Gap(n) = d.part {
            let msg = crate::tr!("⋯ 같은 {n}줄 ⋯", "⋯ {n} equal lines ⋯");
            lines.push(Line::styled(crate::ui::fit_width(&msg, w), dim));
            continue;
        }
        if unified {
            let (l, r) = (diff.left(row), diff.right(row));
            let (sign, style, l, r) = match d.part {
                Part::Left => ('-', del, l, None),
                Part::Right => ('+', ins, None, r),
                // an equal line has both numbers
                _ => (' ', base, l, r),
            };
            let no = |c: Option<(usize, &str)>| c.map_or(String::new(), |(n, _)| n.to_string());
            let text = l.or(r).map_or("", |(_, t)| t);
            let prefix = format!("{:>num_w$} {:>num_w$} {sign} ", no(l), no(r));
            let text_w = w.saturating_sub(prefix.chars().count());
            lines.push(Line::from(vec![
                Span::styled(prefix, if sign == ' ' { dim } else { style }),
                Span::styled(sanitize_fit(text, text_w), style),
            ]));
        } else {
            let (ls, rs, lm, rm) = match row.kind {
                Kind::Equal => (base, base, ' ', ' '),
                Kind::Delete => (del, base, '-', ' '),
                Kind::Insert => (base, ins, ' ', '+'),
                Kind::Replace => (del, ins, '~', '~'),
            };
            let (lpre, rpre) = (
                if lm == ' ' { dim } else { ls },
                if rm == ' ' { dim } else { rs },
            );
            let mut spans = cell(diff.left(row), lm, lw, ls, lpre);
            spans.push(Span::styled("│", dim));
            spans.extend(cell(diff.right(row), rm, rw, rs, rpre));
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
            assert!(t.elapsed() < Duration::from_secs(30), "compare timed out");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn a_view_of_two_contents_names_them_and_stops_its_worker() {
        let work: Work = Box::new(|cancel| {
            crate::diff::compare_data(b"a\n".to_vec(), b"b\n".to_vec(), cancel).map(Computed::new)
        });
        let names = ["x.rs (HEAD)".to_string(), "x.rs (\u{1b}index)".to_string()];
        let mut v = CompareView::spawn_named(names, work);
        let start = std::time::Instant::now();
        while !v.poll() {
            assert!(start.elapsed().as_secs() < 30);
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        let mut t = Terminal::new(TestBackend::new(80, 6)).unwrap();
        t.draw(|f| render(f, &mut v, &crate::theme::builtin("mdir").unwrap(), ""))
            .unwrap();
        let text = t.backend().to_string();
        assert!(text.contains("x.rs (HEAD)"), "{text}");
        assert!(
            text.contains("index)") && !text.contains('\u{1b}'),
            "{text}"
        );
        assert_eq!(v.layout().unwrap().hunk_pos, [0]);

        // closing the view tells the worker
        let (tx, rx) = mpsc::channel();
        let v = CompareView::spawn_named(
            [String::new(), String::new()],
            Box::new(move |cancel| {
                let start = std::time::Instant::now();
                while !cancel.load(Ordering::Relaxed) && start.elapsed().as_secs() < 30 {
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
                let _ = tx.send(cancel.load(Ordering::Relaxed));
                Err("late".into())
            }),
        );
        drop(v);
        assert_eq!(rx.recv(), Ok(true));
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
        let top = v.layout().unwrap().disps[v.scroll].row;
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
        // both numbers on an equal line, one on a changed half
        assert!(body.contains(&"2   - b"), "{rows:?}");
        assert!(body.contains(&"2 + X"), "{rows:?}");
        assert!(body.contains(&"3 3   c"), "{rows:?}");
        // widening flips back
        let _ = drawn(&mut v, 100, 10);
        assert!(!v.is_unified());
    }

    #[test]
    fn switching_layout_keeps_the_same_row_on_top() {
        let mut v = three_hunks();
        v.scroll_by(12);
        let _ = drawn(&mut v, 100, 9);
        let top = v.layout().unwrap().disps[v.scroll].row;
        let _ = drawn(&mut v, 40, 9);
        assert!(v.is_unified());
        assert_eq!(v.layout().unwrap().disps[v.scroll].row, top);
    }

    const SNAPSHOT: [&str; 8] = [
        "┌ 2 differences · +2 −1 ───────────────────────────────────────┐",
        "│/l/a.txt                      │/r/b.txt                       │",
        "│ 1 one                        │ 1 one                         │",
        "│~2 two                        │~2 2                           │",
        "│ 3 three                      │ 3 three                       │",
        "│                              │+4 four                        │",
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
        assert_eq!(s(diff_text("a\nb\n", "a\nc\nd\n")), "1 difference · +2 −1");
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

    #[test]
    fn the_line_number_column_fits_the_longer_file() {
        crate::i18n::set_lang(crate::i18n::Lang::En);
        let new: String = (1..=10).map(|i| format!("n{i}\n")).collect::<String>() + "p\n";
        let mut v = view("p\nq\n", &new);
        let rows = drawn(&mut v, 70, 20);
        // display column of `needle` in the right-hand half of its row
        let col = |needle: &str| {
            rows.iter()
                .find_map(|r| {
                    let (_, right) = r.split_once('│').and_then(|(_, t)| t.split_once('│'))?;
                    right.find(needle).map(|_| {
                        let left = r.split('│').nth(1).unwrap();
                        unicode_width::UnicodeWidthStr::width(left)
                            + unicode_width::UnicodeWidthStr::width(
                                &right[..right.find(needle).unwrap()],
                            )
                    })
                })
                .unwrap_or_else(|| panic!("{needle} not drawn: {rows:?}"))
        };
        // text of line 1 (one digit) and line 11 (two digits) starts in the same column
        assert_eq!(col("n1 "), col("p"), "{rows:?}");
        assert!(
            rows.iter()
                .any(|r| r.contains(" 1 p") && r.contains("11 p")),
            "{rows:?}"
        );
    }

    #[test]
    fn changed_halves_carry_a_gutter_mark_besides_the_colour() {
        crate::i18n::set_lang(crate::i18n::Lang::En);
        let mut v = view("keep\ngone\nold\n", "keep\nnew\nadded\n");
        let rows = drawn(&mut v, 70, 8);
        assert!(rows[2].starts_with("│ 1 keep"), "{rows:?}");
        assert!(rows[3].starts_with("│~2 gone"), "{rows:?}");
        assert!(rows[3].contains("│~2 new"), "{rows:?}");
        let mut v = view("a\nb\n", "a\n");
        assert!(drawn(&mut v, 70, 8)[3].starts_with("│-2 b"));
        let mut v = view("a\n", "a\nb\n");
        assert!(drawn(&mut v, 70, 8)[3].contains("│+2 b"));
    }

    #[test]
    fn a_colour_close_to_the_background_falls_back_to_reversed() {
        use ratatui::style::{Color, Modifier};
        let theme = |n: &str| crate::theme::resolve(n, &[]).0;
        let styled = |name: &str| {
            let th = theme(name);
            let base = ratatui::style::Style::default().fg(th.fg).bg(th.bg);
            (
                change_style(base, th.error, th.bg),
                change_style(base, th.exec, th.bg),
            )
        };
        let (del, ins) = styled("mdir");
        assert_eq!(del.fg, Some(theme("mdir").error), "plain colour on mdir");
        assert!(!del.add_modifier.contains(Modifier::REVERSED));
        assert!(ins.add_modifier.contains(Modifier::BOLD));
        // red on red and green on green are not told apart: reversed
        let (del, _) = styled("mdir-red");
        assert!(del.add_modifier.contains(Modifier::REVERSED), "{del:?}");
        let (_, ins) = styled("mdir-green");
        assert!(ins.add_modifier.contains(Modifier::REVERSED), "{ins:?}");
        assert!(low_contrast(Color::Red, Color::Red));
        assert!(!low_contrast(Color::Red, Color::Blue));
        // whatever the theme, a changed row is bold or reversed, never plain
        for n in ["mdir", "mdir-red", "mdir-green", "dark", "light"] {
            let (d, i) = styled(n);
            for st in [d, i] {
                assert!(st.add_modifier.contains(Modifier::BOLD), "{n}");
            }
        }
    }

    #[test]
    fn unsafe_characters_never_reach_the_screen() {
        for c in [
            '\u{200B}',
            '\u{200F}',
            '\u{202A}',
            '\u{202E}',
            '\u{2066}',
            '\u{2069}',
            '\u{FEFF}',
            '\u{1b}',
            '\u{180E}',
            '\u{FFF9}',
            '\u{FFFB}',
            '\u{E0001}',
            '\u{E007F}',
        ] {
            assert_eq!(sanitize(&format!("a{c}b")), "a?b", "{c:?}");
            assert_eq!(crate::search_view::clean(&format!("a{c}b")), "a?b", "{c:?}");
        }
        assert_eq!(sanitize("a한b"), "a한b");
        assert_eq!(crate::search_view::clean("한글 a's"), "한글 a's");
    }

    #[test]
    fn a_huge_line_is_only_walked_as_far_as_it_shows() {
        let long = "가".repeat(10_000_000);
        let t = Instant::now();
        let cell = sanitize_fit(&long, 20);
        assert!(
            t.elapsed() < Duration::from_millis(500),
            "{:?}",
            t.elapsed()
        );
        assert_eq!(unicode_width::UnicodeWidthStr::width(cell.as_str()), 20);
        assert!(cell.trim_end().ends_with('…'), "{cell:?}");
        assert_eq!(sanitize_fit("ab", 5), "ab   ");
        assert_eq!(sanitize_fit("\tx", 10), "    x     ");
        // and in the drawing
        let mut v = CompareView::with_outcome(
            "/l".into(),
            "/r".into(),
            diff_text(&format!("{long}\n"), "short\n"),
        );
        let t = Instant::now();
        let rows = drawn(&mut v, 80, 6);
        assert!(t.elapsed() < Duration::from_secs(2), "{:?}", t.elapsed());
        assert!(rows[2].contains("short"), "{rows:?}");
    }

    #[test]
    fn dropping_the_view_stops_the_worker() {
        let t = tempfile::tempdir().unwrap();
        let a = t.path().join("a");
        std::fs::write(&a, "x\n").unwrap();
        let v = CompareView::spawn(a.clone(), a);
        let flag = v.cancel_flag();
        assert!(!flag.load(Ordering::Relaxed));
        drop(v);
        assert!(flag.load(Ordering::Relaxed));
    }

    #[test]
    fn page_steps_follow_the_drawn_body() {
        let mut v = three_hunks();
        assert_eq!(v.page(), 1, "before any draw");
        let _ = drawn(&mut v, 80, 12);
        // 12 rows - 2 border - 1 header = 9 body rows, step 8
        assert_eq!(v.page(), 8);
    }

    #[test]
    fn plural_forms_in_english() {
        crate::i18n::set_lang(crate::i18n::Lang::En);
        assert_eq!(view("a\nb\n", "a\nc\n").summary(), "1 difference · +1 −1");
        assert_eq!(
            view("a\nb\nc\n", "x\nb\ny\n").summary(),
            "1/2 differences · +2 −2"
        );
        let c = CompareView::with_outcome("a".into(), "b".into(), Outcome::Cancelled);
        assert_eq!(c.summary(), "Cancelled");
    }

    #[test]
    fn a_million_line_compare_finishes_and_the_ui_side_stays_cheap() {
        let t = tempfile::tempdir().unwrap();
        let (a, b) = (t.path().join("a b.txt"), t.path().join("한글.txt"));
        let n = 990_000;
        let old: String = (0..n).map(|i| format!("{i}\n")).collect();
        let new = old.replacen("\n500000\n", "\nCHANGED\n", 1);
        assert!(old.len() < crate::diff::MAX_BYTES as usize);
        std::fs::write(&a, &old).unwrap();
        std::fs::write(&b, &new).unwrap();
        let mut v = CompareView::spawn(a, b);
        let start = Instant::now();
        while v.running() {
            assert!(start.elapsed() < Duration::from_secs(60), "timed out");
            // the worker builds everything; polling only swaps it in
            let t0 = Instant::now();
            v.poll();
            assert!(t0.elapsed() < Duration::from_secs(2), "poll is not O(rows)");
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(matches!(&v.state, State::Done(Outcome::Lines(d)) if d.hunks.len() == 1));
        assert_eq!(v.len(), n);
        v.scroll_by(500_000);
        let t0 = Instant::now();
        v.toggle_equal();
        v.set_unified(true);
        v.set_unified(false);
        v.toggle_equal();
        assert!(
            t0.elapsed() < Duration::from_secs(1),
            "layout switches are lookups"
        );
        let top = v.layout().unwrap().disps[v.scroll].row;
        assert_eq!(top, 500_000);
        assert!(v.next_hunk() || v.cur.is_some() || v.hunk_count() == 1);
        let t0 = Instant::now();
        drop(v);
        assert!(t0.elapsed() < Duration::from_secs(2), "dropping is cheap");
    }

    #[test]
    fn the_reversed_fallback_also_works_in_256_colours() {
        use ratatui::style::Modifier;
        for (name, red) in [("mdir-red", true), ("mdir-green", false)] {
            let th = crate::theme::resolve(name, &[]).0.to_256();
            let base = ratatui::style::Style::default().fg(th.fg).bg(th.bg);
            let st = if red {
                change_style(base, th.error, th.bg)
            } else {
                change_style(base, th.exec, th.bg)
            };
            assert!(
                st.add_modifier.contains(Modifier::REVERSED),
                "{name} in 256 colours: {st:?} on {:?}",
                th.bg
            );
        }
        let th = crate::theme::resolve("mdir", &[]).0.to_256();
        let base = ratatui::style::Style::default().fg(th.fg).bg(th.bg);
        let st = change_style(base, th.error, th.bg);
        assert!(!st.add_modifier.contains(Modifier::REVERSED), "{st:?}");
    }

    #[test]
    fn hiding_equal_lines_keeps_the_top_at_the_gap_that_holds_it() {
        let old: String = (1..=30).map(|i| format!("l{i}\n")).collect();
        let new = old.replace("l3\n", "X\n").replace("l28\n", "Y\n");
        let mut v = view(&old, &new);
        v.scroll_by(12); // a row far from both blocks
        v.toggle_equal();
        let l = v.layout().unwrap();
        assert!(
            matches!(l.disps[v.scroll].part, Part::Gap(_)),
            "the top is the gap, not the next visible line: {:?}",
            l.disps[v.scroll]
        );
        v.toggle_equal();
        assert_eq!(
            v.layout().unwrap().disps[v.scroll].row,
            6,
            "back at the gap's first row"
        );
    }

    #[test]
    fn more_invisible_characters_are_replaced() {
        for c in [
            '\u{2028}', '\u{2029}', '\u{2060}', '\u{2064}', '\u{061C}', '\u{00AD}',
        ] {
            assert_eq!(sanitize(&format!("a{c}b")), "a?b", "{c:?}");
            assert_eq!(crate::search_view::clean(&format!("a{c}b")), "a?b", "{c:?}");
        }
    }

    #[test]
    fn with_masking_a_byte_compare_of_a_secret_env_names_no_place() {
        let t = tempfile::tempdir().unwrap();
        let file = |name: &str, body: &[u8]| {
            let p = t.path().join(name);
            std::fs::write(&p, body).unwrap();
            p
        };
        // binary, over the cap, and bytes that decode to the same characters
        let cases: [(&[u8], &[u8], u64); 3] = [
            (b"A=\0x\n", b"A=\0y\n", 1000),
            (b"A=abcx\n", b"A=abcy\n", 3),
            (b"A=\xfe\n", b"A=\xff\n", 1000),
        ];
        for (i, (l, r, cap)) in cases.into_iter().enumerate() {
            let other = file("b.txt", r);
            for (name, mask, secret) in [
                (".env", true, true),
                (".env", false, false),
                ("a.txt", true, false),
            ] {
                let a = file(name, l);
                for pair in [[&a, &other], [&other, &a]] {
                    let stop = AtomicBool::new(false);
                    let got = compute(pair[0], pair[1], cap, mask, &stop).unwrap();
                    let v = CompareView::with_outcome(a.clone(), other.clone(), got.outcome);
                    let said = v.summary();
                    assert!(said.contains("다름"), "{i} {name}: {said}");
                    assert_eq!(said.contains("바이트 "), !secret, "{i} {name}: {said}");
                }
            }
        }
    }
}
