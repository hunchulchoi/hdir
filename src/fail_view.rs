//! The window of the failure log (HDIR-342): the entries, newest first, one
//! of them in full, and what is copied. The file is read and changed on a
//! worker; `app/faillog_glue.rs` puts it in the app, `failure_log` has the
//! file.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::{Block, Borders, Paragraph};
use unicode_width::UnicodeWidthStr;

use crate::compare_view::sanitize;
use crate::failure_log::{self, Entry, Report, Snapshot};
use crate::i18n::t;
use crate::keymap::{Action, Context, Keymap};
use crate::theme::Theme;
use crate::ui::fit_width;

/// A read that takes this long is said to be slow, and `r` starts another.
pub const SLOW_AFTER: Duration = Duration::from_secs(3);
/// Workers on the file at once, hung ones included.
pub const MAX_THREADS: usize = 3;

/// What a key asks of the app.
#[derive(Debug)]
pub enum Outcome {
    None,
    Close,
    /// Put this text on the clipboard.
    Copy(String),
    /// Ask before all that was read is thrown away.
    AskClear {
        seen: Snapshot,
        total: usize,
        damaged: usize,
        /// A filter shows only some of them.
        filtered: bool,
    },
    AskRemove(Box<Entry>),
    Reload,
}

/// What a worker is to do to the file before it reads it.
pub enum Change {
    None,
    Remove(Box<Entry>),
    Clear(Snapshot),
}

struct Done {
    report: Report,
    failed: Option<String>,
}

/// What the worker in `slot` sent, if it did: the slot is free then.
fn received(slot: &mut Option<(Receiver<Done>, Instant)>) -> Option<Done> {
    let done = match slot.as_ref()?.0.try_recv() {
        Ok(done) => done,
        Err(TryRecvError::Empty) => return None,
        Err(TryRecvError::Disconnected) => {
            let why: String = t("읽기 중단", "Reading stopped").into();
            Done {
                report: Report {
                    problem: Some(why.clone()),
                    ..Report::default()
                },
                failed: Some(why),
            }
        }
    };
    *slot = None;
    Some(done)
}

#[derive(Default)]
pub struct FailPane {
    dir: Option<PathBuf>,
    report: Report,
    /// The text of each entry, lower case, to filter.
    texts: Vec<String>,
    /// The entries the filter lets through.
    shown: Vec<usize>,
    /// Workers alive, of all panes.
    threads: Arc<AtomicUsize>,
    told_slow: bool,
    /// A position among the entries shown.
    cursor: usize,
    top: usize,
    page: usize,
    filter: String,
    typing: bool,
    /// The entry under the cursor is shown in full.
    inside: bool,
    scroll: usize,
    /// The read awaited, and when it was started.
    rx: Option<(Receiver<Done>, Instant)>,
    /// The change awaited: no other until it is done or slow.
    write: Option<(Receiver<Done>, Instant)>,
    /// The file was read.
    read: bool,
    /// Nothing was read yet: no worker was free.
    refused: bool,
    /// More was written while reading.
    stale: bool,
    pub full: bool,
}

impl FailPane {
    /// A pane on the log of `config_dir`; [`Self::load`] reads it.
    pub fn new(config_dir: Option<PathBuf>, threads: Arc<AtomicUsize>) -> Self {
        let mut pane = FailPane {
            dir: config_dir,
            threads,
            page: 10,
            ..FailPane::default()
        };
        if pane.dir.is_none() {
            pane.report.problem = Some(t("설정 폴더를 알 수 없음", "No config folder").into());
        }
        pane
    }

    /// Change and read the file on a worker, after `wait` (what hdir itself
    /// still has to write). `false`: it was not started, another one is at it.
    pub fn load(
        &mut self,
        change: Change,
        wait: impl FnOnce() + Send + 'static,
        now: Instant,
    ) -> bool {
        let Some(dir) = self.dir.clone() else {
            return true;
        };
        let writes = !matches!(change, Change::None);
        let slow = self.slow(now);
        if self.write.is_some() && !slow {
            self.stale = true;
            return !writes;
        }
        if self.rx.is_some() && !writes && !slow {
            self.stale = true;
            return true;
        }
        if self.threads.load(Ordering::SeqCst) >= MAX_THREADS {
            self.refused = !self.read;
            return false;
        }
        let (send, receive) = mpsc::channel();
        let alive = Alive::new(&self.threads);
        let work = move || {
            let _alive = alive;
            wait();
            let failed = match change {
                Change::None => None,
                Change::Remove(entry) => failure_log::remove(&dir, &entry)
                    .err()
                    .map(|e| sanitize(&e.to_string())),
                Change::Clear(seen) => match failure_log::clear_seen(&dir, &seen) {
                    Ok(true) => None,
                    Ok(false) => Some(
                        t(
                            "그사이 파일이 다시 쓰임, 확인하고 다시 지우세요",
                            "it was rewritten meanwhile, look and clear again",
                        )
                        .into(),
                    ),
                    Err(e) => Some(sanitize(&e.to_string())),
                },
            };
            let _ = send.send(Done {
                report: failure_log::read_report(&dir),
                failed,
            });
        };
        match std::thread::Builder::new()
            .name("hdir-failure-view".into())
            .spawn(work)
        {
            Ok(_) => {
                if writes {
                    // (a read under way would tell of what was before)
                    self.write = Some((receive, now));
                    self.rx = None;
                } else {
                    self.rx = Some((receive, now));
                }
                self.refused = false;
                self.told_slow = false;
            }
            Err(e) => self.report.problem = Some(e.to_string()),
        }
        true
    }

    pub fn loading(&self) -> bool {
        self.rx.is_some() || self.write.is_some()
    }

    /// Is a worker awaited for longer than it should take?
    fn slow(&self, now: Instant) -> bool {
        [&self.rx, &self.write]
            .into_iter()
            .flatten()
            .any(|(_, since)| now.saturating_duration_since(*since) >= SLOW_AFTER)
    }

    /// Nothing was read yet for want of a worker, and one is free now.
    pub fn waits_for_a_worker(&self) -> bool {
        self.refused && self.threads.load(Ordering::SeqCst) < MAX_THREADS
    }

    /// `true` once, when a worker becomes slow: the screen changes.
    pub fn turned_slow(&mut self, now: Instant) -> bool {
        let turned = self.slow(now) && !self.told_slow;
        self.told_slow |= turned;
        turned
    }

    /// Something was written since the last read began.
    pub fn take_stale(&mut self) -> bool {
        !self.loading() && std::mem::take(&mut self.stale)
    }

    /// Take what the worker sent: `None` nothing yet, else why a change
    /// failed, if it did.
    pub fn tick(&mut self) -> Option<Option<String>> {
        let done = match received(&mut self.write) {
            Some(done) => {
                // (begun before the write ended)
                self.rx = None;
                done
            }
            None => received(&mut self.rx)?,
        };
        // the cursor stays on its entry
        let on = self.current().cloned();
        self.read = done.report.problem.is_none();
        self.report = done.report;
        self.texts = self
            .report
            .entries
            .iter()
            .map(|e| text(e).to_lowercase())
            .collect();
        self.refilter();
        let at = on.and_then(|on| {
            let entries = &self.report.entries;
            self.shown.iter().position(|&i| entries[i] == on)
        });
        match at {
            Some(at) => self.cursor = at,
            None => {
                self.cursor = self.cursor.min(self.shown.len().saturating_sub(1));
                self.inside = false;
            }
        }
        Some(done.failed)
    }

    fn refilter(&mut self) {
        let needle = self.filter.to_lowercase();
        self.shown = (0..self.texts.len())
            .filter(|&i| needle.is_empty() || self.texts[i].contains(&needle))
            .collect();
    }

    pub(crate) fn current(&self) -> Option<&Entry> {
        self.shown
            .get(self.cursor)
            .map(|&i| &self.report.entries[i])
    }

    pub fn filter(&self) -> &str {
        &self.filter
    }

    pub fn typing(&self) -> bool {
        self.typing
    }

    pub fn inside(&self) -> bool {
        self.inside
    }

    fn set_filter(&mut self, change: impl FnOnce(&mut String)) {
        change(&mut self.filter);
        self.refilter();
        (self.cursor, self.top) = (0, 0);
    }

    pub fn key(&mut self, key: KeyEvent, km: &Keymap) -> Outcome {
        if crate::toolwin::end_typing(&mut self.typing, key.code) {
            return Outcome::None;
        }
        let chord = key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        if self.typing {
            match key.code {
                KeyCode::Enter => self.typing = false,
                KeyCode::Esc => {
                    self.typing = false;
                    self.set_filter(String::clear);
                }
                KeyCode::Backspace => self.set_filter(|f| {
                    f.pop();
                }),
                KeyCode::Char(c) if !chord => self.set_filter(|f| f.push(c)),
                _ => {}
            }
            return Outcome::None;
        }
        let action = km.lookup(Context::Panel, &key);
        let step = |n: usize| match (key.code, action) {
            (KeyCode::Up, _) | (_, Some(Action::CursorUp)) => Some(n.saturating_sub(1)),
            (KeyCode::Down, _) | (_, Some(Action::CursorDown)) => Some(n.saturating_add(1)),
            (KeyCode::PageUp, _) => Some(n.saturating_sub(self.page)),
            (KeyCode::PageDown, _) => Some(n.saturating_add(self.page)),
            (KeyCode::Home, _) => Some(0),
            (KeyCode::End, _) => Some(usize::MAX),
            _ => None,
        };
        if self.inside {
            // the drawing keeps `scroll` within what there is
            if let Some(to) = step(self.scroll) {
                self.scroll = to;
                return Outcome::None;
            }
        } else if let Some(to) = step(self.cursor) {
            self.cursor = to.min(self.shown.len().saturating_sub(1));
            return Outcome::None;
        }
        match key.code {
            KeyCode::Char('y') if !chord => match self.current() {
                Some(e) => Outcome::Copy(text(e)),
                None => Outcome::None,
            },
            KeyCode::Char('Y') if !chord => {
                let all: Vec<String> = self
                    .shown
                    .iter()
                    .map(|&i| text(&self.report.entries[i]))
                    .collect();
                if all.is_empty() {
                    Outcome::None
                } else {
                    Outcome::Copy(all.join("\n\n---\n\n"))
                }
            }
            KeyCode::Char('f') if !chord => {
                self.full = !self.full;
                Outcome::None
            }
            KeyCode::Char('r') if !chord => Outcome::Reload,
            KeyCode::Esc if self.inside => {
                self.inside = false;
                Outcome::None
            }
            KeyCode::Esc if !self.filter.is_empty() => {
                self.set_filter(String::clear);
                Outcome::None
            }
            KeyCode::Esc => Outcome::Close,
            KeyCode::Char('/') if !chord && !self.inside => {
                self.typing = true;
                Outcome::None
            }
            KeyCode::Char('c') if !chord && !self.inside => {
                if self.report.total == 0 && self.report.damaged == 0 {
                    Outcome::None
                } else {
                    Outcome::AskClear {
                        seen: self.report.seen,
                        total: self.report.total,
                        damaged: self.report.damaged,
                        filtered: !self.filter.is_empty(),
                    }
                }
            }
            KeyCode::Char('d') | KeyCode::Delete | KeyCode::F(8) if !chord && !self.inside => {
                match self.current() {
                    Some(e) => Outcome::AskRemove(Box::new(e.clone())),
                    None => Outcome::None,
                }
            }
            KeyCode::Enter if !self.inside => {
                self.inside = self.current().is_some();
                self.scroll = 0;
                Outcome::None
            }
            _ if matches!(action, Some(Action::Quit | Action::FailureLog)) => Outcome::Close,
            _ => Outcome::None,
        }
    }
}

/// An entry as plain text, as it is shown and copied. (Its texts were made
/// harmless as they were read.)
pub fn text(e: &Entry) -> String {
    let mut out = vec![
        format!("{}: {}", t("시각", "Time"), e.at.replacen('T', " ", 1)),
        format!("{}: {} {}", t("프로그램", "Program"), e.program, e.version),
    ];
    if let Some(server) = &e.server {
        out.push(format!("{}: {server}", t("서버", "Server")));
    }
    out.push(format!("{}: {}", t("작업", "Job"), e.title));
    out.push(e.summary.clone());
    if !e.details.is_empty() {
        out.push(String::new());
        out.extend(e.details.iter().cloned());
    }
    if let Some(note) = &e.note {
        out.push(String::new());
        out.push(note.clone());
    }
    out.join("\n")
}

/// `MM-DD HH:MM` of the time as it was written.
pub(crate) fn short_time(at: &str) -> String {
    match (at.get(5..10), at.get(11..16)) {
        (Some(day), Some(time)) => format!("{day} {time}"),
        _ => fit_width(at, 11),
    }
}

fn row(e: &Entry, width: usize) -> String {
    let title = (width / 4).clamp(8, 22);
    let why = e
        .details
        .iter()
        .find(|d| !d.is_empty())
        .unwrap_or(&e.summary);
    let server = e
        .server
        .as_ref()
        .map_or_else(String::new, |s| format!("[{s}] "));
    fit_width(
        &format!(
            " {} {} {server}{why}",
            short_time(&e.at),
            fit_width(&e.title, title)
        ),
        width,
    )
}

/// The lines above the list: what the user should know of the file.
fn notices(pane: &FailPane, off: bool, now: Instant) -> Vec<String> {
    let mut out = Vec::new();
    if pane.slow(now) {
        out.push(
            t(
                "읽기가 오래 걸림 (r: 다시 읽기)",
                "Reading takes long (r: again)",
            )
            .to_string(),
        );
    }
    if off {
        out.push(
            t(
                "기록이 꺼져 있음: config.toml에 failure_log = true",
                "Recording is off: set failure_log = true in config.toml",
            )
            .to_string(),
        );
    }
    if let Some(why) = &pane.report.problem {
        out.push(crate::tr!(
            "기록 파일을 읽을 수 없음: {why}",
            "The log cannot be read: {why}"
        ));
    }
    if pane.report.damaged > 0 {
        let n = pane.report.damaged;
        out.push(crate::tr!(
            "읽을 수 없는 줄 {n}개를 건너뜀",
            "{n} damaged line(s) skipped"
        ));
    }
    out
}

/// The keys, most important first, as many as `width` columns hold.
pub fn hint(width: usize, inside: bool) -> String {
    let mut items: Vec<(&str, &str)> = if inside {
        vec![
            ("Esc", t("위로", "up")),
            ("y", t("복사", "copy")),
            ("f", t("전체", "full")),
            ("↑↓ PgDn", t("스크롤", "scroll")),
        ]
    } else {
        vec![
            ("Esc", t("닫기", "close")),
            ("Enter", t("보기", "view")),
            ("f", t("전체", "full")),
            ("/", t("거르기", "filter")),
            ("y", t("복사", "copy")),
            ("Y", t("모두 복사", "copy all")),
            ("c", t("비우기", "clear")),
            ("F8", t("지우기", "remove")),
            ("r", t("새로고침", "refresh")),
        ]
    };
    loop {
        let join = |sep: &str, glue: &str| {
            let mut shown = items.clone();
            // leaving comes last on the screen
            shown.sort_by_key(|(k, _)| *k == "Esc");
            shown
                .iter()
                .map(|(k, what)| format!("{k}{glue}{what}"))
                .collect::<Vec<_>>()
                .join(sep)
        };
        for s in [join(" · ", " "), join(" ", ":")] {
            if s.width() <= width {
                return s;
            }
        }
        if items.len() == 1 {
            return fit_width(&join(" ", ":"), width);
        }
        items.pop();
    }
}

/// Ends the count of a worker however it ends.
struct Alive(Arc<AtomicUsize>);

impl Alive {
    fn new(count: &Arc<AtomicUsize>) -> Self {
        count.fetch_add(1, Ordering::SeqCst);
        Alive(Arc::clone(count))
    }
}

impl Drop for Alive {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// `off`: the settings keep nothing new.
pub fn render(
    frame: &mut Frame,
    area: Rect,
    pane: &mut FailPane,
    theme: &Theme,
    hint: &str,
    off: bool,
    now: Instant,
) {
    let area = area.intersection(frame.area());
    if area.width == 0 || area.height == 0 {
        return;
    }
    let base = Style::default().fg(theme.fg).bg(theme.preview_bg);
    let border_style = Style::default()
        .fg(theme.border_active)
        .bg(theme.preview_bg)
        .add_modifier(Modifier::BOLD);
    let shown = pane.shown.len();
    let mut title = format!(" {}", t("실패 기록", "Failure log"));
    if shown > 0 {
        title.push_str(&format!(" {}/{shown}", pane.cursor + 1));
    }
    if !pane.filter.is_empty() {
        title.push_str(&format!(" /{}", sanitize(&pane.filter)));
    }
    let title = fit_width(&title, usize::from(area.width).saturating_sub(2));
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(border_style)
        .title(format!("{} ", title.trim_end()))
        .style(base);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    let w = usize::from(inner.width);
    let rows = usize::from(inner.height).saturating_sub(1);
    let warn = Style::default()
        .fg(theme.title)
        .bg(theme.preview_bg)
        .add_modifier(Modifier::BOLD);
    let mut lines: Vec<Line> = notices(pane, off, now)
        .iter()
        .flat_map(|n| crate::dialog::wrap(&sanitize(n), w.saturating_sub(2).max(2)))
        .map(|l| Line::styled(fit_width(&format!(" {l}"), w), warn))
        .collect();
    // at least one line is left for the entries
    lines.truncate(rows.saturating_sub(1));
    let body = rows - lines.len();
    pane.page = body.max(1);
    if pane.inside
        && let Some(e) = pane.current()
    {
        let wrapped: Vec<String> = text(e)
            .split('\n')
            .flat_map(|l| {
                if l.is_empty() {
                    vec![String::new()]
                } else {
                    crate::dialog::wrap(&sanitize(l), w.saturating_sub(2).max(2))
                }
            })
            .collect();
        let scroll = pane.scroll.min(wrapped.len().saturating_sub(body));
        lines.extend(
            wrapped
                .iter()
                .skip(scroll)
                .take(body)
                .map(|l| Line::styled(fit_width(&format!(" {l}"), w), base)),
        );
        pane.scroll = scroll;
    } else {
        if pane.cursor < pane.top {
            pane.top = pane.cursor;
        } else if body > 0 && pane.cursor >= pane.top + body {
            pane.top = pane.cursor + 1 - body;
        }
        for (at, &i) in pane.shown.iter().enumerate().skip(pane.top).take(body) {
            let e = &pane.report.entries[i];
            let style = if at == pane.cursor {
                Style::default().fg(theme.cursor_fg).bg(theme.cursor_bg)
            } else {
                base
            };
            lines.push(Line::styled(row(e, w), style));
        }
        if shown == 0 {
            let empty = if pane.loading() {
                t("읽는 중…", "Loading…")
            } else if !pane.read {
                t(
                    "아직 읽지 못함 (r: 다시 읽기)",
                    "Not read yet (r: read again)",
                )
            } else if !pane.filter.is_empty() {
                t("일치하는 항목 없음", "Nothing matches")
            } else {
                t("기록된 실패가 없음", "No failures recorded")
            };
            lines.push(Line::styled(fit_width(&format!(" {empty}"), w), base));
        }
    }
    while lines.len() < rows {
        lines.push(Line::styled(" ".repeat(w), base));
    }
    let bar = Style::default().fg(theme.status_fg).bg(theme.status_bg);
    let foot = if pane.typing {
        format!(
            " /{}_ · Enter {} · Esc {}",
            sanitize(&pane.filter),
            t("확인", "ok"),
            t("지우기", "clear")
        )
    } else {
        format!(" {hint}")
    };
    lines.push(Line::styled(fit_width(&foot, w), bar));
    frame.render_widget(Paragraph::new(lines), inner);
}
