//! The settings window (HDIR-492): every setting of `config.toml` with what
//! counts now, below it what the one under the cursor is about. The file is
//! read and changed on a worker; `app/setting_glue.rs` puts it in the app,
//! `setting_table` knows the settings.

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
use toml::Value;
use unicode_width::UnicodeWidthStr;

use crate::compare_view::sanitize;
use crate::i18n::t;
use crate::keymap::{Action, Context, Keymap};
use crate::setting_table::{self as table, GROUPS, Kind, Origin, Report, Row, State};
use crate::setting_text::Key;
use crate::spots;
use crate::theme::Theme;
use crate::ui::fit_width;

/// A file that takes this long is said to be slow.
pub const SLOW_AFTER: Duration = Duration::from_secs(3);
/// Workers on the file at once, hung ones included.
const MAX_THREADS: usize = 3;

/// What a key asks of the app.
pub enum Outcome {
    None,
    Close,
    Reload,
    /// Open the file in the editor.
    Edit,
    /// Let the person pick a value.
    Change(&'static Row),
    /// The other one of on and off.
    Flip(&'static Row),
}

/// One setting to be written.
#[derive(Debug, Clone, PartialEq)]
pub struct Change {
    pub key: Key,
    /// What the window showed there.
    pub shown: Option<Value>,
    /// `None`: back to the default.
    pub value: Option<Value>,
}

impl Change {
    /// What the window shows was picked: it is only to be seen that the file
    /// still says so.
    pub fn stays(&self) -> bool {
        self.value == self.shown
    }
}

/// What a worker sent back.
pub struct Done {
    report: Result<Report, String>,
    /// The change it was to make, and why it did not.
    pub change: Option<(Change, Result<(), String>)>,
}

/// A line of the list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Entry {
    Head(usize),
    /// The number of a setting in [`table::rows`].
    Row(usize),
}

pub struct SettingsPane {
    dir: Option<PathBuf>,
    report: Option<Report>,
    problem: Option<String>,
    /// What each setting is found by.
    texts: Vec<String>,
    shown: Vec<Entry>,
    /// A line of `shown`, a setting unless there is none.
    cursor: usize,
    top: usize,
    page: usize,
    filter: String,
    typing: bool,
    rx: Option<(Receiver<Done>, Instant)>,
    /// What is awaited changes the file.
    writes: bool,
    /// Read again once the worker is done.
    stale: bool,
    /// No worker for this window: too many hang.
    blocked: bool,
    told_slow: bool,
    threads: Arc<AtomicUsize>,
    pub full: bool,
}

impl SettingsPane {
    pub fn new(dir: Option<PathBuf>, threads: Arc<AtomicUsize>) -> Self {
        let problem = dir
            .is_none()
            .then(|| t("설정 폴더를 알 수 없음", "No config folder").into());
        let mut pane = SettingsPane {
            dir,
            report: None,
            problem,
            texts: table::rows().map(Row::searched).collect(),
            shown: Vec::new(),
            cursor: 0,
            top: 0,
            page: 10,
            filter: String::new(),
            typing: false,
            rx: None,
            writes: false,
            stale: false,
            blocked: false,
            told_slow: false,
            threads,
            full: false,
        };
        pane.refilter(None);
        pane
    }

    pub fn loading(&self) -> bool {
        self.rx.is_some()
    }

    /// What it shows may be old: the file is to be read again.
    pub fn stale(&self) -> bool {
        self.stale
    }

    /// A change is being written.
    pub fn saving(&self) -> bool {
        self.writes && self.rx.is_some()
    }

    fn slow(&self, now: Instant) -> bool {
        self.blocked || self.hangs(now)
    }

    fn hangs(&self, now: Instant) -> bool {
        self.rx
            .as_ref()
            .is_some_and(|(_, since)| now.saturating_duration_since(*since) >= SLOW_AFTER)
    }

    /// `true` once, when a worker becomes slow: the screen changes.
    pub fn turned_slow(&mut self, now: Instant) -> bool {
        let turned = self.slow(now) && !self.told_slow;
        self.told_slow |= turned;
        turned
    }

    /// The work that makes `change`, if any, and reads the file: to be run on
    /// a worker. `themes`: the names of the user's themes. `None`: another
    /// one is at it (a read is then done again after it).
    pub fn work(
        &mut self,
        change: Option<Change>,
        themes: Vec<String>,
        now: Instant,
    ) -> Option<impl FnOnce() + Send + 'static> {
        let dir = self.dir.clone()?;
        let hangs = self.hangs(now) && !self.writes && change.is_none();
        let full = self.threads.load(Ordering::SeqCst) >= MAX_THREADS;
        self.blocked = full && self.rx.is_none();
        if (self.rx.is_some() && !hangs) || full {
            self.stale |= change.is_none() || full;
            return None;
        }
        let (send, receive) = mpsc::channel();
        self.rx = Some((receive, now));
        self.writes = change.is_some();
        self.told_slow = false;
        let alive = Alive::new(&self.threads);
        Some(move || {
            let _alive = alive;
            let change = change.map(|c| {
                let saved = crate::config::save_value(&dir, &c);
                (c, saved)
            });
            let report = crate::config::read_text(&dir)
                .and_then(|text| Report::of(&text, themes).map_err(|e| e.to_string()));
            let _ = send.send(Done { report, change });
        })
    }

    /// What the worker sent, if it did.
    pub fn tick(&mut self) -> Option<Done> {
        let done = match self.rx.as_ref()?.0.try_recv() {
            Ok(done) => done,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => Done {
                report: Err(t("읽기 중단", "Reading stopped").into()),
                change: None,
            },
        };
        self.rx = None;
        self.writes = false;
        match &done.report {
            Ok(report) => {
                self.report = Some(report.clone());
                self.problem = None;
            }
            Err(why) => {
                self.report = None;
                self.problem = Some(sanitize(why));
            }
        }
        Some(done)
    }

    /// Something asked for a read while there was one.
    pub fn take_stale(&mut self) -> bool {
        !self.loading()
            && self.threads.load(Ordering::SeqCst) < MAX_THREADS
            && std::mem::take(&mut self.stale)
    }

    pub fn report(&self) -> Option<&Report> {
        self.report.as_ref()
    }

    /// Why nothing can be changed, if so.
    pub fn problem(&self) -> Option<&str> {
        self.problem.as_deref()
    }

    pub fn state(&self, key: Key) -> Option<&State> {
        self.report.as_ref()?.state(key)
    }

    pub fn current(&self) -> Option<&'static Row> {
        match self.shown.get(self.cursor)? {
            Entry::Row(i) => table::rows().nth(*i),
            Entry::Head(_) => None,
        }
    }

    pub fn filter(&self) -> &str {
        &self.filter
    }

    pub fn typing(&self) -> bool {
        self.typing
    }

    /// The settings that match, under their headings; the cursor on `stay`
    /// if that is one of them.
    fn refilter(&mut self, stay: Option<Key>) {
        let needle = self.filter.trim().to_lowercase();
        self.shown.clear();
        let mut i = 0;
        for (g, group) in GROUPS.iter().enumerate() {
            let head = self.shown.len();
            for _ in group.rows {
                if self.texts[i].contains(&needle) {
                    self.shown.push(Entry::Row(i));
                }
                i += 1;
            }
            if self.shown.len() > head {
                self.shown.insert(head, Entry::Head(g));
            }
        }
        let at = |key| {
            let n = table::rows().position(|r| r.key == key)?;
            self.shown.iter().position(|e| *e == Entry::Row(n))
        };
        // (the first line is a heading)
        self.cursor = stay.and_then(at).unwrap_or(1);
        self.top = 0;
    }

    fn set_filter(&mut self, change: impl FnOnce(&mut String)) {
        change(&mut self.filter);
        self.refilter(None);
    }

    /// `by` settings down, or up; past the ends to the last there is.
    fn go(&mut self, by: isize) {
        let stops: Vec<usize> = (0..self.shown.len())
            .filter(|&i| matches!(self.shown[i], Entry::Row(_)))
            .collect();
        let at = stops.partition_point(|&i| i < self.cursor);
        let to = at.saturating_add_signed(by).min(stops.len().max(1) - 1);
        if let Some(&to) = stops.get(to) {
            self.cursor = to;
        }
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
        let page = isize::try_from(self.page).unwrap_or(1);
        let by = match (key.code, action) {
            (KeyCode::Up, _) => Some(-1),
            (KeyCode::Down, _) => Some(1),
            (KeyCode::PageUp, _) => Some(-page),
            (KeyCode::PageDown, _) => Some(page),
            (KeyCode::Home, _) => Some(isize::MIN),
            (KeyCode::End, _) => Some(isize::MAX),
            _ => None,
        };
        if let Some(by) = by {
            self.go(by);
            return Outcome::None;
        }
        let of_current =
            |outcome: fn(&'static Row) -> Outcome| self.current().map_or(Outcome::None, outcome);
        match key.code {
            KeyCode::Enter => of_current(Outcome::Change),
            KeyCode::Char(' ' | 't') if !chord => of_current(Outcome::Flip),
            KeyCode::Char('e') | KeyCode::F(4) if !chord => Outcome::Edit,
            KeyCode::Char('r') if !chord => Outcome::Reload,
            KeyCode::Char('f') if !chord => {
                self.full = !self.full;
                Outcome::None
            }
            KeyCode::Char('/') if !chord => {
                self.typing = true;
                Outcome::None
            }
            KeyCode::Esc if !self.filter.is_empty() => {
                let stay = self.current().map(|r| r.key);
                self.filter.clear();
                self.refilter(stay);
                Outcome::None
            }
            KeyCode::Esc => Outcome::Close,
            KeyCode::Char('q') if !chord => Outcome::Close,
            _ => match action {
                Some(Action::CursorUp) => {
                    self.go(-1);
                    Outcome::None
                }
                Some(Action::CursorDown) => {
                    self.go(1);
                    Outcome::None
                }
                Some(Action::Quit | Action::Settings) => Outcome::Close,
                _ => Outcome::None,
            },
        }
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

/// The value of `row` as the list shows it.
fn value_text(row: &Row, state: &State) -> String {
    if row.kind == Kind::Shown {
        return table::amount(state.raw.as_ref());
    }
    state
        .value
        .as_ref()
        .map_or_else(String::new, |v| shown(row, v))
}

/// `value` in words; a colour that is not set is the theme's.
pub fn shown(row: &Row, value: &Value) -> String {
    let label = row.label(value);
    if label.is_empty() {
        t("테마의 색", "the theme's").into()
    } else {
        label
    }
}

/// The lines below the list on `row`; `now`: what counts instead of what the
/// file says.
fn details(row: &Row, state: Option<&State>, now: Option<&str>) -> Vec<String> {
    let mut out = vec![row.about().to_string()];
    let from = match state.map(|s| &s.from) {
        None => String::new(),
        Some(Origin::Default) => format!(" · {}", t("기본값", "default")),
        Some(Origin::File(line)) => {
            crate::tr!(" · 파일 {line}번째 줄", " · line {line} of the file")
        }
        Some(Origin::Wrong(line, _)) => {
            crate::tr!(
                " · 잘못된 값 (파일 {line}번째 줄)",
                " · wrong value (line {line} of the file)"
            )
        }
    };
    let when = match row.kind {
        Kind::Shown => t("e: 편집기로 고치기", "e: change it in the editor"),
        _ => row.when.text(),
    };
    out.push(format!("{}{from} · {when}", row.key));
    if let Some(Origin::Wrong(_, why)) = state.map(|s| &s.from) {
        out.push(why.clone());
    }
    if let Some(now) = now {
        out.push(crate::tr!("지금은 다름: {now}", "Now it is another: {now}"));
    }
    out
}

/// The keys, as many as `width` columns hold.
pub fn hint(width: usize) -> String {
    let items: Vec<_> = [
        (1, "Enter", t("바꾸기", "change")),
        (4, "Space", t("켬/끔", "on/off")),
        (2, "/", t("거르기", "filter")),
        (3, "e", t("편집기", "editor")),
        (6, "f", t("전체", "full")),
        (5, "r", t("새로고침", "refresh")),
        (0, "Esc", t("닫기", "close")),
    ]
    .into_iter()
    .map(|(rank, key, what)| (rank, key.to_string(), what))
    .collect();
    crate::toolwin::hint_line(&items, width, true)
}

/// `now`: for each of [`table::rows`] what counts where that is not what the
/// file says.
pub fn render(
    frame: &mut Frame,
    area: Rect,
    pane: &mut SettingsPane,
    theme: &Theme,
    hint: &str,
    now: &[Option<String>],
    at: Instant,
) {
    let area = area.intersection(frame.area());
    if area.is_empty() {
        return;
    }
    let base = Style::default().fg(theme.fg).bg(theme.preview_bg);
    let bold = base.add_modifier(Modifier::BOLD);
    let mut title = format!(" {}", t("설정", "Settings"));
    if !pane.filter.is_empty() {
        title.push_str(&format!(" /{}", sanitize(&pane.filter)));
    }
    let title = fit_width(&title, usize::from(area.width).saturating_sub(2));
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(
            Style::default()
                .fg(theme.border_active)
                .bg(theme.preview_bg)
                .add_modifier(Modifier::BOLD),
        )
        .title(format!("{} ", title.trim_end()))
        .style(base);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.is_empty() {
        return;
    }
    let w = usize::from(inner.width);
    let rows = usize::from(inner.height).saturating_sub(1);
    let wrapped = |text: &str| crate::dialog::wrap(&sanitize(text), w.saturating_sub(2).max(2));
    let line = |text: &str, style| Line::styled(fit_width(&format!(" {text}"), w), style);

    let mut notices = Vec::new();
    if pane.slow(at) {
        notices.push(
            t(
                "설정 파일이 답하지 않음 (r: 다시 읽기)",
                "The config file does not answer (r: again)",
            )
            .to_string(),
        );
    }
    if let Some(why) = &pane.problem {
        notices.push(why.clone());
        if pane.dir.is_some() {
            notices.push(
                t(
                    "여기서는 바꿀 수 없음. e: 편집기로 고치기",
                    "Nothing can be changed here. e: mend it in the editor",
                )
                .to_string(),
            );
        }
    }
    let warn = Style::default()
        .fg(theme.title)
        .bg(theme.preview_bg)
        .add_modifier(Modifier::BOLD);
    let mut lines: Vec<Line> = notices
        .iter()
        .flat_map(|n| wrapped(n))
        .map(|l| line(&l, warn))
        .collect();
    lines.truncate(rows.saturating_sub(1));

    let number = match pane.shown.get(pane.cursor) {
        Some(Entry::Row(i)) => Some(*i),
        _ => None,
    };
    let state = |i: usize| pane.report.as_ref().and_then(|r| r.states.get(i));
    let mut below: Vec<String> = match (number, pane.current()) {
        (Some(i), Some(row)) => {
            let now = now.get(i).and_then(|n| n.as_deref());
            details(row, state(i), now)
                .iter()
                .flat_map(|l| wrapped(l))
                .collect()
        }
        _ => Vec::new(),
    };
    // the list keeps more than half
    let left = rows - lines.len();
    below.truncate((left / 2).saturating_sub(1));
    let ruled = usize::from(!below.is_empty());
    let body = left - below.len() - ruled;
    pane.page = body.max(1);
    if pane.cursor < pane.top {
        pane.top = pane.cursor;
    } else if body > 0 && pane.cursor >= pane.top + body {
        pane.top = pane.cursor + 1 - body;
    }
    if pane.cursor == 1 {
        // with the first setting its heading
        pane.top = usize::from(body < 2);
    }
    let list = spots::rows(inner, lines.len(), body);
    let entries = &pane.shown;
    spots::note_stops(list, pane.top, pane.cursor, entries.len(), |i| {
        matches!(entries[i], Entry::Row(_))
    });
    // names in a column of their own, as wide as the widest or half the window
    let widest = table::rows().map(|r| r.name().width()).max().unwrap_or(0);
    let names = widest.min(w / 2);
    let end = lines.len() + body;
    let empty = entries.is_empty();
    for (at, entry) in entries.iter().enumerate().skip(pane.top).take(body) {
        let (text, style) = match entry {
            Entry::Head(g) => (GROUPS[*g].name().to_string(), warn),
            Entry::Row(i) => {
                let Some(row) = table::rows().nth(*i) else {
                    continue;
                };
                let state = state(*i);
                let mut value = state.map_or_else(String::new, |s| value_text(row, s));
                if state.is_some_and(|s| matches!(s.from, Origin::Wrong(..))) {
                    value.push_str(t(" (잘못된 값)", " (wrong value)"));
                }
                if let Some(Some(now)) = now.get(*i) {
                    value.push_str(&crate::tr!(" (지금은 {now})", " (now {now})"));
                }
                let text = format!(" {}  {value}", fit_width(row.name(), names));
                let set = state.is_some_and(|s| s.raw.is_some());
                (text, if set { bold } else { base })
            }
        };
        let style = if at == pane.cursor {
            Style::default().fg(theme.cursor_fg).bg(theme.cursor_bg)
        } else {
            style
        };
        lines.push(line(&text, style));
    }
    if empty {
        lines.push(line(t("일치하는 항목 없음", "Nothing matches"), base));
    }
    while lines.len() < end {
        lines.push(line("", base));
    }
    if ruled > 0 {
        let rule = Style::default().fg(theme.border).bg(theme.preview_bg);
        lines.push(Line::styled("─".repeat(w), rule));
    }
    lines.extend(below.iter().map(|l| line(l, base)));
    let bar = Style::default().fg(theme.status_fg).bg(theme.status_bg);
    let foot = if pane.typing {
        crate::ui::typing_foot(
            " /",
            &sanitize(&pane.filter),
            t(" · Enter 확인 · Esc 지우기", " · Enter ok · Esc clear"),
            w,
        )
    } else {
        format!(" {hint}")
    };
    lines.push(Line::styled(fit_width(&foot, w), bar));
    frame.render_widget(Paragraph::new(lines), inner);
}

#[cfg(test)]
#[path = "setting_view_tests.rs"]
mod tests;
