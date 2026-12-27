//! The job window (HDIR-336): what a running job did, line by line, the way
//! `docker logs -f` shows a log. The pure part and the drawing;
//! `app/jobwin_glue.rs` puts it in the app.

use crate::theme::Theme;
use crate::ui::{fit_width, tail_width};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line as Text, Span};
use ratatui::widgets::{Block, Borders, Paragraph};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use unicode_width::UnicodeWidthStr;

/// Lines kept, on the worker's side and in the window.
pub const MAX_LINES: usize = 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mark {
    Done,
    Skipped,
    Failed,
    /// A folder whose new files may not be on the disk.
    Unsure,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    pub mark: Mark,
    pub path: PathBuf,
}

/// Lines not taken by the screen yet.
#[derive(Debug, Default)]
pub struct Batch {
    pub lines: VecDeque<Line>,
    /// Failed lines, those pushed out included.
    pub failed: u64,
    /// Lines pushed out before they were taken.
    pub dropped: u64,
}

/// The worker's end: it adds lines, the screen takes them a batch at a time.
#[derive(Debug, Clone, Default)]
pub struct Sink {
    batch: Arc<Mutex<Batch>>,
    off: Arc<AtomicBool>,
}

impl Sink {
    pub fn push(&self, mark: Mark, path: &Path) {
        if self.off.load(Ordering::Relaxed) {
            return;
        }
        let line = Line {
            mark,
            path: path.to_path_buf(),
        };
        let mut b = self.batch.lock().unwrap_or_else(|e| e.into_inner());
        if mark == Mark::Failed {
            b.failed += 1;
        }
        if b.lines.len() >= MAX_LINES {
            b.lines.pop_front();
            b.dropped += 1;
        }
        b.lines.push_back(line);
    }

    pub fn take(&self) -> Batch {
        std::mem::take(&mut *self.batch.lock().unwrap_or_else(|e| e.into_inner()))
    }

    /// Collect nothing from now on.
    #[cfg(test)]
    pub fn stop(&self) {
        self.off.store(true, Ordering::Relaxed);
    }
}

/// The longest time left that is shown: 99 hours.
const MAX_LEFT: f64 = 99.0 * 3600.0;

/// The pace of a job so far: what a byte costs and what a file costs, learned
/// from how long the stretches between drawings took. By bytes alone the time
/// left stood still with thousands of small files to go.
#[derive(Debug, Default)]
pub struct Pace {
    /// `[seconds, bytes, files]` at the last sample.
    last: [f64; 3],
    /// Sums of products over the stretches, of the same three.
    sums: [[f64; 3]; 3],
}

impl Pace {
    /// The job has done `bytes` and `files` after `busy`.
    pub fn note(&mut self, busy: Duration, bytes: u64, files: u64) {
        let now = [busy.as_secs_f64(), bytes as f64, files as f64];
        if now[0] - self.last[0] >= 1.0 {
            self.sums = self.with(now);
            self.last = now;
        }
    }

    /// The sums with the stretch from the last sample to `now`.
    fn with(&self, now: [f64; 3]) -> [[f64; 3]; 3] {
        let mut sums = self.sums;
        for (i, row) in sums.iter_mut().enumerate() {
            for (j, sum) in row.iter_mut().enumerate() {
                *sum += (now[i] - self.last[i]) * (now[j] - self.last[j]);
            }
        }
        sums
    }

    /// Seconds left after `busy`, with `(bytes, files)` done and left.
    ///
    /// Fits `time = a * bytes + b * files` to the stretches, in units of the
    /// whole so far. A weak pull towards "half each" decides when they all
    /// had the same mix and the two cannot be told apart.
    pub fn left(&self, busy: Duration, done: (u64, u64), left: (u64, u64)) -> Option<u64> {
        let now = [busy.as_secs_f64(), done.0 as f64, done.1 as f64];
        let [t, bytes, files] = now;
        if t <= 0.0 || (bytes == 0.0 && files == 0.0) || left == (0, 0) {
            return None;
        }
        let s = self.with(now);
        let unit = |i: usize, j: usize| {
            let scale = now[i] * now[j];
            if scale > 0.0 { s[i][j] / scale } else { 0.0 }
        };
        let (bb, bf, ff) = (unit(1, 1), unit(1, 2), unit(2, 2));
        let (bt, ft) = (unit(1, 0), unit(2, 0));
        let (a, b) = if bytes == 0.0 {
            (0.0, 1.0)
        } else if files == 0.0 {
            (1.0, 0.0)
        } else {
            let pull = 0.001 * (bb + ff) / 2.0;
            let (bb, ff) = (bb + pull, ff + pull);
            let (bt, ft) = (bt + pull / 2.0, ft + pull / 2.0);
            let det = bb * ff - bf * bf;
            let (a, b) = ((bt * ff - ft * bf) / det, (ft * bb - bt * bf) / det);
            // neither costs less than nothing
            if a < 0.0 {
                (0.0, (ft / ff).max(0.0))
            } else if b < 0.0 {
                ((bt / bb).max(0.0), 0.0)
            } else {
                (a, b)
            }
        };
        let part = |left: u64, done: f64| if done > 0.0 { left as f64 / done } else { 0.0 };
        let secs = t * (a * part(left.0, bytes) + b * part(left.1, files));
        // past all reason: nothing is said
        (secs.is_finite() && secs <= MAX_LEFT).then(|| secs.ceil().max(1.0) as u64)
    }
}

/// The lines on screen and where the view is in them.
#[derive(Debug, Default)]
pub struct Log {
    pub lines: VecDeque<Line>,
    /// How many lines went before `lines[0]`.
    first: u64,
    /// The top line of a view that stopped following (its number).
    top: Option<u64>,
    /// Rows the last drawing had.
    page: usize,
    pub failed: u64,
}

impl Log {
    pub fn append(&mut self, mut batch: Batch) {
        self.failed += batch.failed;
        if batch.dropped > 0 {
            // there is a gap: what is here is older than all of the batch
            self.first += self.lines.len() as u64 + batch.dropped;
            self.lines.clear();
        }
        self.lines.append(&mut batch.lines);
        let over = self.lines.len().saturating_sub(MAX_LINES);
        self.lines.drain(..over);
        self.first += over as u64;
    }

    pub fn following(&self) -> bool {
        self.top.is_none()
    }

    pub fn follow(&mut self) {
        self.top = None;
    }

    /// Where the top row is among the lines kept.
    fn top_index(&self) -> usize {
        let last = self.lines.len().saturating_sub(self.page());
        match self.top {
            Some(t) => (t.saturating_sub(self.first) as usize).min(last),
            None => last,
        }
    }

    pub fn up(&mut self, rows: usize) {
        let at = self.top_index();
        // nothing above: it keeps following
        if at > 0 {
            self.top = Some(self.first + at.saturating_sub(rows) as u64);
        }
    }

    pub fn down(&mut self, rows: usize) {
        if self.top.is_some() {
            let last = self.lines.len().saturating_sub(self.page());
            let at = (self.top_index() + rows).min(last);
            self.top = Some(self.first + at as u64);
        }
    }

    pub fn home(&mut self) {
        if self.lines.len() > self.page() {
            self.top = Some(self.first);
        }
    }

    pub fn page(&self) -> usize {
        self.page.max(1)
    }
}

/// What the pinned bottom says; `None` / empty is left blank.
#[derive(Debug, Default, Clone)]
pub struct Face {
    pub title: String,
    pub route: String,
    /// The word of a finished line ("copied").
    pub done_word: String,
    pub count: Option<(u64, u64)>,
    pub percent: Option<u8>,
    /// Bytes per second.
    pub speed: Option<u64>,
    /// Seconds left.
    pub left: Option<u64>,
    pub current: Option<String>,
    pub waiting: Vec<String>,
    pub cancelling: bool,
    /// Said where the current file goes: the job's question waits.
    pub notice: Option<String>,
    /// It cannot be cancelled once started: no key is offered for it.
    pub fixed: bool,
    /// The answer to a key that could not do what it does.
    pub note: Option<String>,
    /// What waits until the window is gone.
    pub behind: Vec<String>,
}

/// Widest the window gets.
const MAX_WIDTH: u16 = 110;
/// Waiting jobs named; the others are counted.
const MAX_WAITING: usize = 3;
/// Cells of the progress bar.
const BAR: usize = 30;

pub fn render(frame: &mut Frame, area: Rect, face: &Face, log: &mut Log, theme: &Theme) {
    let width = area.width.saturating_sub(4).min(MAX_WIDTH);
    // the panels' first and last rows stay in sight
    let height = area.height.saturating_sub(2);
    if width < 20 || height < 5 {
        return;
    }
    let rect = Rect::new(
        area.x + (area.width - width) / 2,
        area.y + (area.height - height) / 2,
        width,
        height,
    );
    let base = Style::default().fg(theme.dialog_fg).bg(theme.dialog_bg);
    let title = base.fg(theme.title);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(title)
        .title(Span::styled(format!(" {} ", clean(&face.title)), title))
        .style(base);
    let inner = block.inner(rect);
    crate::dialog::clear(frame, rect);
    frame.render_widget(block, rect);
    let text = Rect::new(
        inner.x + 1,
        inner.y,
        inner.width.saturating_sub(2),
        inner.height,
    );
    let w = usize::from(text.width);
    let rows = usize::from(text.height);

    // the pinned bottom, the keys last; the waiting jobs give way first
    let mut pinned = bottom(face, log, w);
    let mut keys = key_lines(face, w);
    keys.splice(0..0, note_lines(face, w));
    let waiting = waiting_lines(face, w);
    let keep_for_log = 3;
    let room = rows.saturating_sub(pinned.len() + keys.len() + keep_for_log);
    let shown = waiting.len().min(room);
    pinned.extend(waiting.into_iter().take(shown));
    pinned.extend(keys);
    // on a very low window the upper rows of the bottom go
    let over = pinned.len().saturating_sub(rows.saturating_sub(2));
    pinned.drain(..over);

    let log_rows = rows.saturating_sub(pinned.len() + 1);
    log.page = log_rows;
    let from = log.top_index();
    let mut lines: Vec<Text> = log
        .lines
        .iter()
        .skip(from)
        .take(log_rows)
        .map(|l| log_line(l, &face.done_word, w, base, theme))
        .collect();
    lines.resize(log_rows, Text::raw(""));
    let rule = if log.following() {
        String::new()
    } else {
        crate::tr!(" 따라가기 멈춤 ", " not following ")
    };
    lines.push(Text::styled(
        format!(
            "{}{rule}",
            "─".repeat(w.saturating_sub(UnicodeWidthStr::width(rule.as_str())))
        ),
        title,
    ));
    lines.extend(pinned.into_iter().map(|s| Text::styled(s, base)));
    frame.render_widget(Paragraph::new(lines).style(base), text);
}

/// The window of a refused quit or update: `head`, one line for each job in
/// `rows` (those that do not fit are counted), and the keys. A screen with no
/// room for it gets `short` on its last line.
pub fn render_blockers(
    frame: &mut Frame,
    area: Rect,
    (title, short): (&str, &str),
    head: &[&str],
    rows: &[String],
    keys: &[&str],
    theme: &Theme,
) {
    let width = area.width.saturating_sub(4).min(MAX_WIDTH);
    if width < 20 || area.height < 5 {
        if area.width > 0 && area.height > 0 {
            let row = Rect::new(area.x, area.bottom() - 1, area.width, 1);
            let style = Style::default().fg(theme.dialog_fg).bg(theme.dialog_bg);
            let text = Text::from(fit_width(short, usize::from(area.width)));
            crate::dialog::clear(frame, row);
            frame.render_widget(Paragraph::new(vec![text]).style(style), row);
        }
        return;
    }
    let w = usize::from(width - 4);
    let keys: Vec<String> = keys.iter().map(|k| k.to_string()).collect();
    let keys = wrap(&keys, w);
    // (an empty one stays a row of its own)
    let mut lines: Vec<String> = Vec::new();
    for s in head {
        match crate::dialog::wrap(s, w) {
            rows if rows.is_empty() => lines.push(String::new()),
            rows => lines.extend(rows),
        }
    }
    // two borders and the empty row above the keys
    let fixed = lines.len() + keys.len() + 3;
    let room = usize::from(area.height).saturating_sub(fixed).max(1);
    let shown = if rows.len() > room {
        room - 1
    } else {
        rows.len()
    };
    lines.extend(rows.iter().take(shown).map(|r| fit_width(&clean(r), w)));
    if shown < rows.len() {
        let more = rows.len() - shown;
        lines.push(crate::tr!("외 {more}개", "and {more} more"));
    }
    lines.push(String::new());
    lines.extend(keys);
    let height = u16::try_from(lines.len() + 2)
        .unwrap_or(u16::MAX)
        .min(area.height);
    let rect = Rect::new(
        area.x + (area.width - width) / 2,
        area.y + (area.height - height) / 2,
        width,
        height,
    );
    let base = Style::default().fg(theme.dialog_fg).bg(theme.dialog_bg);
    let title_style = base.fg(theme.title);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(title_style)
        .title(Span::styled(format!(" {title} "), title_style))
        .style(base);
    let inner = block.inner(rect);
    crate::dialog::clear(frame, rect);
    frame.render_widget(block, rect);
    let text = Rect::new(
        inner.x + 1,
        inner.y,
        inner.width.saturating_sub(2),
        inner.height,
    );
    let lines: Vec<Text> = lines.into_iter().map(Text::from).collect();
    frame.render_widget(Paragraph::new(lines).style(base), text);
}

fn clean(s: &str) -> String {
    crate::dialog::clean(s)
}

/// `copied  …/name`: the end of a long path is what tells files apart.
fn log_line(line: &Line, done: &str, width: usize, base: Style, theme: &Theme) -> Text<'static> {
    let (word, style) = match line.mark {
        Mark::Done => (done.to_string(), base),
        Mark::Skipped => (
            crate::i18n::t("건너뜀", "skipped").to_string(),
            base.fg(theme.hidden),
        ),
        Mark::Unsure => (
            crate::i18n::t("디스크에 없을 수 있음", "may not be on disk").to_string(),
            base.fg(theme.error),
        ),
        Mark::Failed => (
            crate::i18n::t("실패", "failed").to_string(),
            base.fg(theme.error),
        ),
    };
    let lead = format!("{word}  ");
    let room = width.saturating_sub(UnicodeWidthStr::width(lead.as_str()));
    let path = tail_width(&clean(&line.path.to_string_lossy()), room);
    Text::styled(format!("{lead}{path}"), style)
}

fn waiting_lines(face: &Face, width: usize) -> Vec<String> {
    let mut lines: Vec<String> = face
        .waiting
        .iter()
        .take(MAX_WAITING)
        .map(|w| crate::tr!("대기 {}", "Waiting {}", clean(w)))
        .collect();
    let more = face.waiting.len().saturating_sub(MAX_WAITING);
    if more > 0 {
        lines.push(crate::tr!("대기 외 {more}개", "and {more} more waiting"));
    }
    lines.iter().map(|l| fit_width(l, width)).collect()
}

/// `items` with ` · ` between them, going on to another row where one is
/// full: none is cut off.
fn wrap(items: &[String], width: usize) -> Vec<String> {
    let mut rows: Vec<String> = Vec::new();
    for item in items {
        match rows.last_mut() {
            Some(row)
                if UnicodeWidthStr::width(row.as_str())
                    + 3
                    + UnicodeWidthStr::width(item.as_str())
                    <= width =>
            {
                row.push_str(" · ");
                row.push_str(item);
            }
            _ => rows.push(item.clone()),
        }
    }
    rows
}

/// The window's own word: why a key did nothing, what waits behind it.
fn note_lines(face: &Face, width: usize) -> Vec<String> {
    let mut rows = Vec::new();
    if let Some(note) = &face.note {
        rows.extend(crate::dialog::wrap(&clean(note), width));
    }
    if !face.behind.is_empty() {
        let what = face.behind.join(", ");
        let waits = crate::tr!("창 뒤에서 기다림: {what}", "Waiting behind: {what}");
        let how = crate::i18n::t("Esc로 숨기면 보임", "Esc to hide");
        let mut waits = crate::dialog::wrap(&clean(&waits), width);
        // what to press is never broken in two
        let last = waits.pop().unwrap_or_default();
        rows.append(&mut waits);
        rows.extend(wrap(&[last, how.to_string()], width));
    }
    rows
}

/// The keys the window has.
fn key_lines(face: &Face, width: usize) -> Vec<String> {
    let t = crate::i18n::t;
    let mut keys = Vec::new();
    if face.cancelling {
        keys.push(t("취소 중…", "Cancelling…"));
    } else if !face.fixed {
        keys.push(t("x·Del 취소", "x/Del cancel"));
    }
    // (a narrow window has no room for the long words; it asks anyway)
    keys.push(if width < 50 {
        t("X 종료", "X quit")
    } else {
        t("X 모두 취소하고 끝내기", "X cancel all and quit")
    });
    keys.extend([
        t("Esc 숨기기", "Esc hide"),
        t("G·End 따라가기", "G/End follow"),
        t("w 작업 목록", "w jobs"),
    ]);
    let keys: Vec<String> = keys.into_iter().map(String::from).collect();
    wrap(&keys, width)
}

/// `from → to` on one row, or on two when it does not fit: each side keeps
/// its end.
fn route_lines(route: &str, width: usize) -> Vec<String> {
    let route = clean(route);
    match route.split_once(" → ") {
        Some((from, to)) if UnicodeWidthStr::width(route.as_str()) > width => vec![
            tail_width(from, width),
            format!("→ {}", tail_width(to, width.saturating_sub(2))),
        ],
        _ => vec![tail_width(&route, width)],
    }
}

/// Route, progress, speed and failures (more rows when narrow), current
/// file. A value nobody knows leaves its place empty.
fn bottom(face: &Face, log: &Log, width: usize) -> Vec<String> {
    let mut progress = String::new();
    if let Some(p) = face.percent {
        let cells = width.saturating_sub(24).min(BAR);
        let full = cells * usize::from(p.min(100)) / 100;
        progress = format!("{}{} {p}%", "█".repeat(full), "░".repeat(cells - full));
    }
    if let Some((done, total)) = face.count {
        if !progress.is_empty() {
            progress.push_str("  ");
        }
        progress.push_str(&format!("{done}/{total}"));
    }
    let mut rates = Vec::new();
    if let Some(s) = face.speed {
        rates.push(format!("{}/s", human(s)));
    }
    if let Some(left) = face.left {
        rates.push(crate::tr!("남은 시간 {}", "{} left", clock(left)));
    }
    if log.failed > 0 {
        rates.push(crate::tr!("실패 {}", "{} failed", log.failed));
    }
    let current = face
        .notice
        .as_deref()
        .or(face.current.as_deref())
        .map_or_else(String::new, |c| {
            tail_width(&clean(c), width.saturating_sub(2))
        });
    let mut rows = route_lines(&face.route, width);
    rows.push(progress);
    let mut rates = wrap(&rates, width);
    if rates.is_empty() {
        rates.push(String::new());
    }
    rows.append(&mut rates);
    rows.push(current);
    rows
}

fn human(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = bytes as f64;
    let mut u = 0;
    while v >= 1024.0 && u + 1 < UNITS.len() {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 {
        format!("{bytes} B")
    } else {
        format!("{v:.1} {}", UNITS[u])
    }
}

fn clock(secs: u64) -> String {
    if secs >= 3600 {
        format!("{}:{:02}:{:02}", secs / 3600, secs / 60 % 60, secs % 60)
    } else {
        format!("{}:{:02}", secs / 60, secs % 60)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use crate::fs_ops::OpOutcome;
    use crate::i18n::{Lang, with_lang};
    use crate::job::{ConflictAnswer, JobEvent, JobHandle, JobKind, JobSpec};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use std::fs;
    use std::time::{Duration, Instant};

    fn secs(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    fn about(got: Option<u64>, want: u64) {
        let got = got.expect("a time");
        assert!(
            got.abs_diff(want) * 5 <= want,
            "{got} s, expected about {want} s"
        );
    }

    #[test]
    fn many_small_files_left_take_their_time_though_their_bytes_are_nothing() {
        let mut p = Pace::default();
        p.note(secs(10), 1 << 30, 1);
        p.note(secs(20), (1 << 30) + 5000, 1001);
        about(
            p.left(secs(20), ((1 << 30) + 5000, 1001), (20_000, 4000)),
            40,
        );
    }

    #[test]
    fn a_big_file_after_many_small_ones_goes_by_its_bytes() {
        let mut p = Pace::default();
        p.note(secs(10), 1 << 20, 1000);
        p.note(secs(20), (1 << 30) + (1 << 20), 1001);
        about(
            p.left(secs(20), ((1 << 30) + (1 << 20), 1001), (1 << 30, 1)),
            10,
        );
    }

    #[test]
    fn the_same_mix_takes_the_same_time() {
        let p = Pace::default();
        about(p.left(secs(10), (100 << 20, 100), (200 << 20, 200)), 20);
        // empty files: by the files alone
        about(p.left(secs(10), (0, 100), (0, 300)), 30);
        about(p.left(secs(10), (1000, 0), (3000, 0)), 30);
    }

    #[test]
    fn a_time_past_all_reason_is_not_shown() {
        let p = Pace::default();
        assert_eq!(p.left(secs(10), (1, 1), (u64::MAX, 0)), None);
        assert_eq!(p.left(secs(3600), (0, 1), (0, 100)), None);
        assert_eq!(p.left(secs(3600), (0, 1), (0, 99)), Some(356_400));
    }

    #[test]
    fn nothing_to_go_by_or_nothing_left_gives_no_time() {
        let p = Pace::default();
        assert_eq!(p.left(secs(10), (0, 0), (5, 5)), None);
        assert_eq!(p.left(secs(10), (5, 5), (0, 0)), None);
        assert_eq!(p.left(secs(0), (5, 5), (5, 5)), None);
    }

    fn run(spec: JobSpec) -> (Batch, crate::fs_ops::OpReport) {
        let h = JobHandle::spawn(spec);
        finish(&h)
    }

    fn finish(h: &JobHandle) -> (Batch, crate::fs_ops::OpReport) {
        let start = Instant::now();
        loop {
            for ev in h.try_events() {
                match ev {
                    JobEvent::Finished { report } => return (h.lines().take(), report),
                    JobEvent::Conflict { .. } => h.answer(ConflictAnswer::Skip),
                    _ => {}
                }
            }
            assert!(start.elapsed() < Duration::from_secs(60), "timeout");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn marks(b: &Batch) -> Vec<(Mark, String)> {
        let mut v: Vec<(Mark, String)> = b
            .lines
            .iter()
            .map(|l| {
                let name = l.path.file_name().unwrap().to_string_lossy().into_owned();
                (l.mark, name)
            })
            .collect();
        v.sort_by(|a, b| a.1.cmp(&b.1));
        v
    }

    fn dirs() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let t = tempfile::tempdir().unwrap();
        let (s, d) = (t.path().join("src"), t.path().join("dst"));
        fs::create_dir(&s).unwrap();
        fs::create_dir(&d).unwrap();
        (t, s, d)
    }

    fn spec(kind: JobKind, sources: Vec<PathBuf>, dest_dir: PathBuf) -> JobSpec {
        JobSpec {
            kind,
            sources,
            dest_dir,
        }
    }

    #[test]
    fn a_copy_gives_one_line_per_file_copied_or_skipped() {
        let (_t, s, d) = dirs();
        let top = s.join("dir 한글");
        fs::create_dir(&top).unwrap();
        fs::write(top.join("a b.txt"), "1").unwrap();
        fs::write(top.join("q'uote.txt"), "2").unwrap();
        fs::write(s.join("there.txt"), "3").unwrap();
        fs::write(d.join("there.txt"), "OLD").unwrap();
        let (b, _) = run(spec(JobKind::Copy, vec![top, s.join("there.txt")], d));
        assert_eq!(
            marks(&b),
            [
                (Mark::Done, "a b.txt".to_string()),
                (Mark::Done, "q'uote.txt".to_string()),
                (Mark::Skipped, "there.txt".to_string()),
            ]
        );
        assert_eq!(b.failed, 0);
    }

    #[test]
    fn lines_of_an_extraction_job_name_each_file_written() {
        use std::io::Write;
        let (t, _, d) = dirs();
        let z = t.path().join("a b.zip");
        let mut w = zip::ZipWriter::new(fs::File::create(&z).unwrap());
        let o = zip::write::SimpleFileOptions::default();
        for name in ["dir/한글 1.txt", "it's.txt"] {
            w.start_file(name, o).unwrap();
            w.write_all(b"12345").unwrap();
        }
        w.finish().unwrap();
        let session = Arc::new(crate::archive_io::ArchiveSession::new(
            z.clone(),
            crate::archive::Kind::Zip,
        ));
        let h = JobHandle::spawn_extract(crate::job::ExtractSpec {
            session,
            take: crate::job::Take::Names {
                inner: vec![],
                names: vec!["dir".into(), "it's.txt".into()],
                src_cwd: z,
            },
            dest_dir: d,
            ask_bytes: u64::MAX,
        });
        let (b, _) = finish(&h);
        assert_eq!(
            marks(&b),
            [
                (Mark::Done, "it's.txt".to_string()),
                (Mark::Done, "한글 1.txt".to_string()),
            ]
        );
    }

    #[test]
    fn a_move_done_by_one_rename_is_one_line() {
        let (_t, s, d) = dirs();
        let top = s.join("dir");
        fs::create_dir(&top).unwrap();
        for i in 0..5 {
            fs::write(top.join(format!("{i}.txt")), "x").unwrap();
        }
        let (b, _) = run(spec(JobKind::Move, vec![top], d));
        assert_eq!(marks(&b), [(Mark::Done, "dir".to_string())]);
    }

    #[cfg(unix)]
    #[test]
    fn a_file_that_cannot_be_read_is_a_failed_line() {
        use std::os::unix::fs::PermissionsExt;
        let (_t, s, d) = dirs();
        let f = s.join("locked.txt");
        fs::write(&f, "x").unwrap();
        fs::set_permissions(&f, fs::Permissions::from_mode(0o000)).unwrap();
        if fs::File::open(&f).is_ok() {
            return; // root
        }
        let (b, r) = run(spec(JobKind::Copy, vec![f], d));
        assert!(matches!(r.outcome, OpOutcome::Failed(_)));
        assert_eq!(marks(&b), [(Mark::Failed, "locked.txt".to_string())]);
        assert_eq!(b.failed, 1);
    }

    #[test]
    fn the_workers_queue_keeps_the_newest_thousand_and_counts_failures() {
        let sink = Sink::default();
        sink.push(Mark::Failed, Path::new("first"));
        for i in 0..1500 {
            sink.push(Mark::Done, Path::new(&format!("f{i}")));
        }
        let b = sink.take();
        assert_eq!(b.lines.len(), MAX_LINES);
        assert_eq!(b.lines.back().unwrap().path, Path::new("f1499"));
        assert_eq!(b.failed, 1, "a failure pushed out still counts");
        assert_eq!(b.dropped, 501);
        assert!(sink.take().lines.is_empty());
        sink.stop();
        sink.push(Mark::Done, Path::new("late"));
        assert!(sink.take().lines.is_empty());
    }

    fn batch(from: usize, to: usize) -> Batch {
        let sink = Sink::default();
        for i in from..to {
            sink.push(Mark::Done, Path::new(&format!("f{i:04}")));
        }
        sink.take()
    }

    fn face() -> Face {
        Face {
            title: "작업 #3: 복사".into(),
            route: "photos → /backup/2026".into(),
            done_word: "복사".into(),
            count: Some((12, 40)),
            percent: Some(30),
            speed: Some(2 * 1024 * 1024),
            left: Some(75),
            current: Some("IMG 0012.jpg".into()),
            waiting: vec!["#4 이동 a.txt → /dst".into()],
            cancelling: false,
            notice: None,
            fixed: false,
            note: None,
            behind: Vec::new(),
        }
    }

    fn shot(w: u16, h: u16, face: &Face, log: &mut Log) -> Vec<String> {
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        let theme = crate::theme::builtin("mdir").unwrap();
        t.draw(|f| render(f, f.area(), face, log, &theme)).unwrap();
        let buf = t.backend().buffer().clone();
        (0..h)
            .map(|y| {
                let mut row = String::new();
                let mut skip = 0;
                for x in 0..w {
                    if skip > 0 {
                        skip -= 1;
                        continue;
                    }
                    let s = buf[(x, y)].symbol();
                    skip = unicode_width::UnicodeWidthStr::width(s).saturating_sub(1);
                    row.push_str(s);
                }
                row.trim_end().to_string()
            })
            .collect()
    }

    fn row_of(rows: &[String], text: &str) -> usize {
        rows.iter()
            .position(|r| r.contains(text))
            .unwrap_or_else(|| panic!("no {text:?} in\n{}", rows.join("\n")))
    }

    #[test]
    fn snapshot_at_80_110_and_on_a_low_screen() {
        with_lang(Lang::Ko, || {
            for (w, h) in [(80, 24), (110, 30), (80, 12)] {
                let mut log = Log::default();
                log.append(batch(0, 30));
                let rows = shot(w, h, &face(), &mut log);
                println!("--- {w}x{h}\n{}", rows.join("\n"));
                let order = [
                    "작업 #3: 복사",
                    "복사  f0029",
                    "photos → /backup/2026",
                    "30%",
                    "2.0 MB/s",
                    "IMG 0012.jpg",
                    "Esc 숨기기",
                ];
                let at: Vec<usize> = order.iter().map(|t| row_of(&rows, t)).collect();
                assert!(at.is_sorted(), "{at:?}\n{}", rows.join("\n"));
                assert!(rows.join("\n").contains("12/40"), "{rows:?}");
                assert!(rows.join("\n").contains("1:15"), "{rows:?}");
                let hint = &rows[at[6]];
                assert!(hint.contains("x·Del 취소"), "{hint}");
                if h >= 24 {
                    row_of(&rows, "#4 이동 a.txt → /dst");
                }
            }
        });
    }

    /// Every field and key is on screen at a wide, a plain and a very narrow
    /// size; what does not fit on one row goes on the next.
    #[test]
    fn fields_and_keys_are_readable_at_163x49_80x24_and_40x15() {
        const NAME: &str = "새 폴더/한글 '따옴표' \"큰\" 파일.txt";
        for (lang, fields, keys) in [
            (
                Lang::Ko,
                ["2.0 MB/s", "남은 시간 1:15", "실패 1", "#4"],
                ["x·Del 취소", "Esc 숨기기", "G·End 따라가기", "w 작업 목록"],
            ),
            (
                Lang::En,
                ["2.0 MB/s", "1:15 left", "1 failed", "#4"],
                ["x/Del cancel", "Esc hide", "G/End follow", "w jobs"],
            ),
        ] {
            with_lang(lang, || {
                for (w, h) in [(163, 49), (80, 24), (40, 15)] {
                    let mut log = Log::default();
                    log.append(batch(0, 60));
                    let sink = Sink::default();
                    sink.push(Mark::Failed, Path::new(NAME));
                    log.append(sink.take());
                    let face = Face {
                        current: Some(NAME.into()),
                        ..face()
                    };
                    let rows = shot(w, h, &face, &mut log);
                    let text = rows.join("\n");
                    println!("--- {lang:?} {w}x{h}\n{text}");
                    for want in fields
                        .iter()
                        .chain(&keys)
                        .chain(&["30%", "12/40", "파일.txt"])
                    {
                        assert!(text.contains(want), "{w}x{h} no {want:?}\n{text}");
                    }
                    // the frame is whole and the log still has rows
                    assert!(text.contains('┌') && text.contains('┘'), "{text}");
                    assert!(text.contains("f0059"), "{text}");
                }
            });
        }
    }

    /// A route too long for one row is given two: where from, then where to.
    /// Large numbers go on to another row and lose nothing.
    #[test]
    fn a_long_route_and_large_numbers_stay_readable_when_narrow() {
        let face = Face {
            route: "…/Users/choi/내 사진 모음/여행 2026 → /Volumes/백업 디스크/보관 '폴더'/올해"
                .into(),
            count: Some((123_456, 999_999)),
            percent: Some(100),
            speed: Some(1023 * 1024 * 1024),
            left: Some(99 * 3600 + 59 * 60 + 59),
            ..face()
        };
        with_lang(Lang::Ko, || {
            for (w, h) in [(163, 49), (80, 24), (40, 15)] {
                let mut log = Log::default();
                log.append(batch(0, 30));
                log.failed = 12_345;
                let text = shot(w, h, &face, &mut log).join("\n");
                println!("--- long {w}x{h}\n{text}");
                for want in [
                    "여행 2026",
                    "→ ",
                    "보관 '폴더'/올해",
                    "100%",
                    "123456/999999",
                    "1023.0 MB/s",
                    "남은 시간 99:59:59",
                    "실패 12345",
                    "x·Del 취소",
                    "w 작업 목록",
                    "f0029",
                ] {
                    assert!(text.contains(want), "{w}x{h} no {want:?}\n{text}");
                }
            }
        });
    }

    #[test]
    fn a_job_that_cannot_be_cancelled_offers_no_cancel_key() {
        with_lang(Lang::Ko, || {
            let face = Face {
                fixed: true,
                ..face()
            };
            let text = shot(80, 24, &face, &mut Log::default()).join("\n");
            assert!(!text.contains("x·Del"), "{text}");
            assert!(text.contains("Esc 숨기기"), "{text}");
        });
    }

    #[test]
    fn what_is_unknown_is_left_blank() {
        with_lang(Lang::En, || {
            let face = Face {
                title: "Archive".into(),
                route: "out.zip".into(),
                done_word: "added".into(),
                ..Face::default()
            };
            let text = shot(80, 20, &face, &mut Log::default()).join("\n");
            assert!(text.contains("out.zip"), "{text}");
            for no in ["%", "/s", "left", "0/0", "█", "░"] {
                assert!(!text.contains(no), "{no}: {text}");
            }
        });
    }

    #[test]
    fn the_view_follows_the_bottom_until_scrolled_up() {
        let mut log = Log::default();
        log.append(batch(0, 100));
        let text = shot(80, 24, &face(), &mut log).join("\n");
        assert!(text.contains("f0099"), "{text}");
        assert!(log.following());
        log.up(5);
        assert!(!log.following());
        let before = shot(80, 24, &face(), &mut log);
        assert!(!before.join("\n").contains("f0099"));
        log.append(batch(100, 120));
        let after = shot(80, 24, &face(), &mut log);
        let lines = |r: &[String]| -> Vec<String> {
            r.iter().filter(|l| l.contains("  f0")).cloned().collect()
        };
        assert_eq!(lines(&before), lines(&after), "stays where it was");
        log.follow();
        assert!(shot(80, 24, &face(), &mut log).join("\n").contains("f0119"));
        log.home();
        assert!(shot(80, 24, &face(), &mut log).join("\n").contains("f0000"));
        log.down(1);
        assert!(!log.following(), "only End or G follows again");
    }

    #[test]
    fn the_log_keeps_a_thousand_lines() {
        let mut log = Log::default();
        log.append(batch(0, 900));
        log.append(batch(900, 1800));
        assert_eq!(log.lines.len(), MAX_LINES);
        assert_eq!(log.lines.front().unwrap().path, Path::new("f0800"));
        assert_eq!(log.lines.back().unwrap().path, Path::new("f1799"));
    }

    #[test]
    fn names_with_control_characters_stay_on_their_line() {
        let sink = Sink::default();
        sink.push(Mark::Failed, Path::new("bad\nname\x1b[2J.txt"));
        let mut log = Log::default();
        log.append(sink.take());
        let rows = shot(80, 20, &face(), &mut log);
        row_of(&rows, "bad?name?[2J.txt");
    }

    /// 10,000 small files through the real copy job, with the lines collected
    /// and taken as the window does, and without. Run by hand:
    /// `cargo test --release --lib bench_ten_thousand -- --ignored --nocapture`
    #[test]
    #[ignore = "a measurement, not a check"]
    fn bench_ten_thousand_small_files() {
        let (t, s, _) = dirs();
        let top = s.join("many");
        fs::create_dir(&top).unwrap();
        for i in 0..10_000 {
            fs::write(top.join(format!("f{i:05}.txt")), "0123456789").unwrap();
        }
        let mut times = [Vec::new(), Vec::new()];
        for round in 0..6 {
            let on = round % 2 == 0;
            let dest = t.path().join(format!("dst{round}"));
            fs::create_dir(&dest).unwrap();
            let start = Instant::now();
            let h = JobHandle::spawn(spec(JobKind::Copy, vec![top.clone()], dest));
            if !on {
                h.lines().stop();
            }
            let (mut log, mut batches, mut done) = (Log::default(), 0, false);
            let mut taken = Instant::now();
            while !done {
                done = h
                    .try_events()
                    .iter()
                    .any(|e| matches!(e, JobEvent::Finished { .. }));
                if done || taken.elapsed() >= Duration::from_millis(100) {
                    taken = Instant::now();
                    let batch = h.lines().take();
                    if !batch.lines.is_empty() {
                        batches += 1;
                        log.append(batch);
                    }
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            let took = start.elapsed();
            println!(
                "lines {on}: {took:?}, {} kept, {batches} batches",
                log.lines.len()
            );
            assert_eq!(log.lines.len(), if on { MAX_LINES } else { 0 });
            times[usize::from(on)].push(took);
        }
        for (name, t) in ["off", "on"].iter().zip(&mut times) {
            t.sort();
            println!("median {name}: {:?}", t[t.len() / 2]);
        }
    }
}
