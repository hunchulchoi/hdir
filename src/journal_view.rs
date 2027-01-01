//! The window of the journal (HDIR-568): what was done, newest first under its
//! day, one operation in full, and where `o` goes. The file is read and changed
//! on a worker; `app/journal_glue.rs` puts it in the app, `journal` has the
//! file.

use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicUsize;
use std::time::{Instant, SystemTime};

use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::{Block, Borders, Paragraph};
use unicode_width::UnicodeWidthStr;

use crate::compare_view::sanitize;
use crate::i18n::t;
use crate::journal::{self, Entry, Item, Op, Place, Report};
use crate::journal_undo::{self, State};
use crate::keymap::{Action, Context, Keymap};
use crate::record_file::Snapshot;
use crate::record_reads::Reads;
use crate::spots;
use crate::theme::Theme;
use crate::ui::fit_width;

/// What a key asks of the app.
#[derive(Debug)]
pub enum Outcome {
    None,
    Close,
    /// Put this text on the clipboard.
    Copy(String),
    /// Go to where this is now.
    Go(Goto),
    /// Ask before all that was read is thrown away.
    AskClear {
        seen: Snapshot,
        total: usize,
        /// A filter or the period shows only some of them.
        filtered: bool,
    },
    AskRemove(Box<Entry>),
    Reload,
    /// Undo the record with this id.
    Undo(String),
}

/// Where the item of a record is now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Goto {
    /// In the folder `dir` of this computer or of the server `host`.
    Folder {
        host: Option<String>,
        dir: PathBuf,
        name: OsString,
    },
    Trash,
    /// Deleted for good.
    Deleted,
    /// The record does not say: a server's without its name, or no folder.
    Unknown,
}

/// Where `item` of `entry` is now, as far as the record tells.
pub fn goto_of(entry: &Entry, item: &Item) -> Goto {
    match entry.op {
        // (what was not deleted is still where it was)
        Op::Delete | Op::Purge if item.ok() => return Goto::Deleted,
        Op::Trash if item.ok() => return Goto::Trash,
        _ => {}
    }
    let renames = matches!(entry.op, Op::Rename | Op::BatchRename) && item.did();
    let arrived = item.did() && entry.dst.is_some();
    let (place, dir) = if arrived {
        (entry.dst.as_ref(), item.to_dir.as_ref())
    } else if renames {
        (
            entry.src.as_ref(),
            item.to_dir.as_ref().or(item.dir.as_ref()),
        )
    } else {
        (entry.src.as_ref().or(entry.dst.as_ref()), item.dir.as_ref())
    };
    if place.is_some_and(|p| p.kind == "remote" && p.host.is_none()) {
        return Goto::Unknown;
    }
    let name = match &item.to {
        // (a plugin may have renamed what it moved)
        Some(to) if renames || entry.op == Op::Move && arrived => to,
        _ => &item.name,
    };
    match dir.or(place.map(|p| &p.dir)).map(journal::Stored::os) {
        Some(dir) if !dir.is_empty() => Goto::Folder {
            host: place.and_then(|p| p.host.clone()),
            dir: dir.into(),
            name: name.os(),
        },
        _ => Goto::Unknown,
    }
}

/// Which records are listed.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum Period {
    #[default]
    All,
    Today,
    Week,
}

/// What a worker is to do to the file before it reads it.
pub enum Change {
    None,
    Remove(String),
    Clear(Snapshot),
}

/// What was read, with the text of each entry in lower case, to filter by:
/// made by the worker, the file may be megabytes.
#[derive(Default)]
pub(crate) struct Listed {
    report: Report,
    texts: Vec<String>,
    /// The state of each entry, worked out once: not on every redraw.
    states: Option<Vec<State>>,
}

impl Listed {
    fn read(report: Report, trash_view: bool) -> Self {
        let states = states(&report, trash_view);
        Listed {
            states: Some(states),
            ..report.into()
        }
    }
}

fn states(report: &Report, trash_view: bool) -> Vec<State> {
    let state = |e| journal_undo::state(e, trash_view);
    report.entries.iter().map(state).collect()
}

impl From<Report> for Listed {
    fn from(report: Report) -> Self {
        let text = |e: &Entry| search_text(e).to_lowercase();
        let texts = report.entries.iter().map(text).collect();
        Listed {
            report,
            texts,
            states: None,
        }
    }
}

pub struct Done {
    listed: Listed,
    failed: Option<String>,
}

/// The day of a stamp, counted from 1970-01-01, as it was written.
pub fn day_of(ts: &str) -> Option<i64> {
    let number = |at: std::ops::Range<usize>| ts.get(at)?.parse::<i64>().ok();
    let secs = crate::clock::civil_to_unix(number(0..4)?, number(5..7)?, number(8..10)?, 0, 0, 0);
    Some(secs.div_euclid(86_400))
}

/// Today, where this computer is.
pub fn today() -> i64 {
    let ts = crate::clock::unix_secs(SystemTime::now());
    day_of(&crate::failure_log::stamp(ts, crate::clock::local(ts))).unwrap_or(0)
}

/// The Monday of the week of `day` (1970-01-01 was a Thursday).
fn week_start(day: i64) -> i64 {
    day - (day + 3).rem_euclid(7)
}

fn date(day: i64) -> String {
    let (y, m, d) = crate::cron_schedule::civil_from_days(day);
    format!("{y:04}-{m:02}-{d:02}")
}

/// A line of the list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Row {
    /// The heading of a day.
    Day(Option<i64>),
    /// A position among the entries shown.
    Entry(usize),
}

#[derive(Default)]
pub struct JournalPane {
    dir: Option<PathBuf>,
    report: Report,
    /// The text of each entry, lower case, to filter.
    texts: Vec<String>,
    /// The entries the filter and the period let through.
    shown: Vec<usize>,
    reads: Reads<Done>,
    /// A position among the entries shown.
    cursor: usize,
    /// The first line of the list shown.
    top: usize,
    page: usize,
    filter: String,
    typing: bool,
    period: Period,
    today: i64,
    /// The entry under the cursor is shown in full.
    inside: bool,
    /// The item the cursor is on, inside.
    item: usize,
    scroll: usize,
    /// The file was read.
    read: bool,
    pub full: bool,
    /// The trash of this computer can be listed and restored here.
    pub trash_view: bool,
    /// Of each entry of the report, in order.
    states: Vec<State>,
}

impl JournalPane {
    /// A pane on the journal of `config_dir`; [`Self::load`] reads it.
    pub fn new(config_dir: Option<PathBuf>, threads: Arc<AtomicUsize>) -> Self {
        let mut pane = JournalPane {
            dir: config_dir,
            reads: Reads::new(threads),
            page: 10,
            today: today(),
            ..JournalPane::default()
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
        keep_days: u32,
        wait: impl FnOnce() + Send + 'static,
        now: Instant,
    ) -> bool {
        let Some(dir) = self.dir.clone() else {
            return true;
        };
        let writes = !matches!(change, Change::None);
        let trash_view = self.trash_view;
        let work = move || {
            wait();
            let failed = match change {
                Change::None => None,
                Change::Remove(id) => journal::remove(&dir, &id)
                    .err()
                    .map(|e| sanitize(&e.to_string())),
                Change::Clear(seen) => match journal::clear_seen(&dir, &seen) {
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
            let now = crate::clock::unix_secs(SystemTime::now());
            let report = journal::read_report(&dir, keep_days, now);
            Done {
                listed: Listed::read(report, trash_view),
                failed,
            }
        };
        match self
            .reads
            .start("hdir-journal-view", writes, self.read, now, work)
        {
            Ok(started) => started,
            Err(e) => {
                self.report.problem = Some(e);
                true
            }
        }
    }

    pub fn loading(&self) -> bool {
        self.reads.loading()
    }

    pub fn turned_slow(&mut self, now: Instant) -> bool {
        self.reads.turned_slow(now)
    }

    pub fn waits_for_a_worker(&self) -> bool {
        self.reads.waits_for_a_worker()
    }

    pub fn take_stale(&mut self) -> bool {
        self.reads.take_stale()
    }

    /// Take what the worker sent: `None` nothing yet, else why a change
    /// failed, if it did.
    pub fn tick(&mut self) -> Option<Option<String>> {
        let done = self.reads.take()?.unwrap_or_else(|| {
            let why: String = t("읽기 중단", "Reading stopped").into();
            let report = Report {
                problem: Some(why.clone()),
                ..Report::default()
            };
            Done {
                listed: report.into(),
                failed: Some(why),
            }
        });
        self.today = today();
        self.show(done.listed);
        Some(done.failed)
    }

    /// List what was read; the cursor stays on its record.
    pub(crate) fn show(&mut self, listed: impl Into<Listed>) {
        let Listed {
            report,
            texts,
            states: read,
        } = listed.into();
        self.states = read.unwrap_or_else(|| states(&report, self.trash_view));
        let on = self.current().map(|e| e.id.clone());
        self.read = report.problem.is_none();
        (self.report, self.texts) = (report, texts);
        self.refilter();
        let at = on.and_then(|on| {
            let entries = &self.report.entries;
            self.shown.iter().position(|&i| entries[i].id == on)
        });
        match at {
            Some(at) => self.cursor = at,
            None => {
                self.cursor = self.cursor.min(self.shown.len().saturating_sub(1));
                self.inside = false;
            }
        }
    }

    pub(crate) fn set_today(&mut self, today: i64) {
        if self.today != today {
            self.today = today;
            self.refilter();
            self.cursor = self.cursor.min(self.shown.len().saturating_sub(1));
        }
    }

    fn in_period(&self, e: &Entry, period: Period) -> bool {
        let day = day_of(&e.ts);
        match period {
            Period::All => true,
            Period::Today => day == Some(self.today),
            Period::Week => day.is_some_and(|d| d >= week_start(self.today) && d <= self.today),
        }
    }

    fn refilter(&mut self) {
        let needle = self.filter.to_lowercase();
        self.shown = (0..self.texts.len())
            .filter(|&i| needle.is_empty() || self.texts[i].contains(&needle))
            .filter(|&i| self.in_period(&self.report.entries[i], self.period))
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

    /// The item `o` is about: the one under the cursor inside, else the first
    /// that was done.
    fn goto(&self) -> Option<Goto> {
        let e = self.current()?;
        let item = match self.inside {
            true => e.items.get(self.item),
            false => e.items.iter().find(|i| i.did()).or(e.items.first()),
        };
        item.map(|item| goto_of(e, item))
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
            if let Some(to) = step(self.item) {
                let items = self.current().map_or(0, |e| e.items.len());
                self.item = to.min(items.saturating_sub(1));
                return Outcome::None;
            }
        } else if let Some(to) = step(self.cursor) {
            self.cursor = to.min(self.shown.len().saturating_sub(1));
            return Outcome::None;
        }
        match key.code {
            KeyCode::Char('y') if !chord => match self.current() {
                Some(e) if self.inside => {
                    Outcome::Copy(detail(e, self.today, self.trash_view).join("\n"))
                }
                Some(e) => Outcome::Copy(one_line(e, self.trash_view)),
                None => Outcome::None,
            },
            KeyCode::Char('Y') if !chord => {
                let all: Vec<String> = self
                    .shown
                    .iter()
                    .map(|&i| one_line(&self.report.entries[i], self.trash_view))
                    .collect();
                if all.is_empty() {
                    Outcome::None
                } else {
                    Outcome::Copy(all.join("\n"))
                }
            }
            KeyCode::Char('o') if !chord => self.goto().map_or(Outcome::None, Outcome::Go),
            KeyCode::Char('u') if !chord => self
                .current()
                .map_or(Outcome::None, |e| Outcome::Undo(e.id.clone())),
            // (the tabs of the other windows)
            KeyCode::Char(c @ ('[' | ']')) if !chord && !self.inside => {
                self.period = match (self.period, c) {
                    (Period::All, ']') | (Period::Week, '[') => Period::Today,
                    (Period::Today, ']') | (Period::All, '[') => Period::Week,
                    _ => Period::All,
                };
                self.refilter();
                (self.cursor, self.top) = (0, 0);
                Outcome::None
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
            KeyCode::Char('q') if !chord => Outcome::Close,
            KeyCode::Char('/') if !chord && !self.inside => {
                self.typing = true;
                Outcome::None
            }
            KeyCode::Char('c') if !chord && !self.inside => {
                let total = self.report.entries.len();
                if total == 0 && self.report.damaged == 0 {
                    Outcome::None
                } else {
                    Outcome::AskClear {
                        seen: self.report.seen,
                        total,
                        filtered: self.shown.len() != total,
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
                (self.item, self.scroll) = (0, 0);
                Outcome::None
            }
            _ if matches!(action, Some(Action::Quit | Action::Journal)) => Outcome::Close,
            _ => Outcome::None,
        }
    }
}

pub fn op_word(op: Op) -> &'static str {
    match op {
        Op::Copy => t("복사", "Copy"),
        Op::Move => t("이동", "Move"),
        Op::Trash => t("휴지통", "Trash"),
        Op::Delete => t("삭제", "Delete"),
        Op::Rename => t("이름 변경", "Rename"),
        Op::BatchRename => t("일괄 이름 변경", "Batch rename"),
        Op::Mkdir => t("새 폴더", "New folder"),
        Op::NewFile => t("새 파일", "New file"),
        Op::Recipe => t("레시피", "Recipe"),
        Op::Chmod => t("권한 변경", "Permissions"),
        Op::Chown => t("소유자 변경", "Owner"),
        Op::Restore => t("복원", "Restore"),
        Op::Purge => t("휴지통에서 삭제", "Delete from trash"),
        Op::Plugin => t("플러그인", "Plugin"),
    }
}

/// Whether a record can be undone and how it ended, in words.
fn state(e: &Entry, undo: State) -> String {
    let words: Vec<_> = (forever(e).into_iter())
        .chain([undo.word()])
        .chain(failure(e))
        .collect();
    words.join(" · ")
}

fn forever(e: &Entry) -> Option<&'static str> {
    matches!(e.op, Op::Delete | Op::Purge).then(|| t("영구 삭제", "deleted for good"))
}

/// Said of a step that nothing takes back.
fn no_undo() -> &'static str {
    t("되돌릴 수 없음", "cannot undo")
}

fn failure(e: &Entry) -> Option<&'static str> {
    if e.op == Op::Plugin {
        return match e.items.first().map(|i| i.result.as_str()) {
            Some(journal::FAILED) => Some(t("실패", "failed")),
            Some(journal::PARTIAL) => Some(t("일부", "partly")),
            _ => None,
        };
    }
    e.failed_some().then(|| t("일부 실패", "partly failed"))
}

fn count(n: usize) -> String {
    match n {
        1 => crate::tr!("1개", "1 item"),
        n => crate::tr!("{n}개", "{n} items"),
    }
}

fn steps(n: usize) -> String {
    match n {
        1 => t("단계 1개", "1 step").into(),
        n => crate::tr!("단계 {n}개", "{n} steps"),
    }
}

/// The name of an item: of a step its number and kind.
fn name_of(i: &Item) -> String {
    let name = i.name.shown();
    match i.step {
        Some(n) => {
            let word = crate::recipe_text::key_word(&name).unwrap_or(&name);
            crate::tr!("{n}단계 {word}", "step {n}, {word}")
        }
        None => name,
    }
}

fn folder(place: &Place, dir: Option<&journal::Stored>) -> String {
    // (what a plugin made has no folder it came from)
    if place.kind == "plugin" {
        return sanitize(place.host.as_deref().unwrap_or_default());
    }
    let dir = dir.unwrap_or(&place.dir).shown();
    match &place.host {
        Some(host) if dir.is_empty() => sanitize(host),
        Some(host) => format!("{}:{dir}", sanitize(host)),
        None => dir,
    }
}

/// What it was done to: the first item, and how many more there are.
fn what(e: &Entry) -> (String, String) {
    if let Some(title) = &e.title {
        return (title.shown(), format!(" · {}", steps(e.count())));
    }
    let Some(first) = e.items.first() else {
        return (count(e.count()), String::new());
    };
    // (a run is one thing, whatever it says it did)
    let n = match e.op {
        Op::Plugin => 0,
        _ => e.count() - 1,
    };
    let more = match n {
        0 => String::new(),
        n => crate::tr!(" 외 {n}개", " and {n} more"),
    };
    let name = match &e.by {
        Some(by) => format!("{}: {}", by.title.shown(), first.name.shown()),
        None => first.name.shown(),
    };
    (name, more)
}

/// Where it led: the new name, the folder it went to, or the one it was in;
/// with what stands before it.
fn whither(e: &Entry) -> (&'static str, String) {
    let first = e.items.first();
    if let (Op::Rename | Op::BatchRename, Some(to)) = (e.op, first.and_then(|i| i.to.as_ref())) {
        return (" → ", to.shown());
    }
    let to_dir = first.and_then(|i| i.to_dir.as_ref());
    match (e.op, &e.dst, &e.src) {
        (Op::Copy | Op::Move | Op::Recipe, Some(dst), _) => (" → ", folder(dst, to_dir)),
        (_, Some(at), _) | (_, None, Some(at)) => (" · ", folder(at, None)),
        _ => ("", String::new()),
    }
}

/// The columns below which a folder says nothing.
const PLACE_MIN: usize = 8;

/// The columns [`story`] needs to say what a record is about.
fn story_needs(e: &Entry) -> usize {
    let ((name, more), (sign, place)) = (what(e), whither(e));
    // (the number of a recipe's steps is left out first: it asks for no room)
    let more = match e.title {
        Some(_) => 0,
        None => more.width(),
    };
    name.width().min(24) + more + sign.width() + place.width().min(PLACE_MIN)
}

/// [`what`] and [`whither`] in at most `room` columns, as far as that goes:
/// both are cut in their middle, the name is given the better half, and the
/// place is left out where next to nothing of it would be seen.
fn story(e: &Entry, room: usize) -> String {
    let ((name, mut more), (sign, place)) = (what(e), whither(e));
    // (which recipe it was, and where, says more than its number of steps)
    let beside = sign.width() + place.width().min(PLACE_MIN);
    if e.title.is_some() && name.width() + more.width() + beside > room {
        more.clear();
    }
    // (of several renamed ones the first is shown with its new name)
    let (more, tail) = match e.op {
        Op::BatchRename => (String::new(), more),
        _ => (more, String::new()),
    };
    let left = room.saturating_sub(more.width() + sign.width() + tail.width());
    let for_name = left.saturating_sub(place.width()).max(left - left / 2);
    let cut = crate::dialog::middle(&name, for_name.max(1));
    let for_place = left.saturating_sub(cut.width());
    if for_place < place.width().min(PLACE_MIN) {
        let left = room.saturating_sub(more.width() + tail.width());
        let name = crate::dialog::middle(&name, left.max(1));
        return format!("{name}{more}{tail}");
    }
    let place = crate::dialog::middle(&place, for_place);
    format!("{cut}{more}{sign}{place}{tail}")
}

/// `HH:MM` of the time as it was written.
fn clock(ts: &str) -> &str {
    ts.get(11..16).unwrap_or("")
}

/// A record as one line of text, to copy.
pub fn one_line(e: &Entry, trash_view: bool) -> String {
    let mut out = format!(
        "{} {} {}",
        e.ts.replacen('T', " ", 1),
        op_word(e.op),
        match (e.op, &e.src, &e.dst) {
            // where from as well: there is room for it
            (Op::Copy | Op::Move, Some(src), Some(_)) => {
                let ((name, more), (sign, place)) = (what(e), whither(e));
                format!("{name}{more} {}{sign}{place}", folder(src, None))
            }
            _ => story(e, usize::MAX),
        }
    );
    let undo = journal_undo::state(e, trash_view);
    out.push_str(&format!(" [{}]", state(e, undo)));
    out
}

#[cfg(test)]
thread_local! {
    /// How many texts this thread made.
    pub(crate) static TEXTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn search_text(e: &Entry) -> String {
    #[cfg(test)]
    TEXTS.with(|n| n.set(n.get() + 1));
    let mut out = vec![op_word(e.op).to_string()];
    out.extend(e.title.as_ref().map(journal::Stored::shown));
    if let Some(by) = &e.by {
        out.extend([sanitize(&by.name), by.title.shown()]);
    }
    for place in [&e.src, &e.dst].into_iter().flatten() {
        out.push(folder(place, None));
    }
    for i in &e.items {
        out.push(name_of(i));
        for s in [&i.to, &i.dir, &i.to_dir].into_iter().flatten() {
            out.push(s.shown());
        }
    }
    out.join("\n")
}

fn day_heading(day: Option<i64>, today: i64) -> String {
    match day {
        Some(d) if d == today => t("오늘", "Today").to_string(),
        Some(d) if d == today - 1 => t("어제", "Yesterday").to_string(),
        Some(d) => date(d),
        None => "?".to_string(),
    }
}

/// How one item ended.
fn item_line(e: &Entry, i: &Item) -> String {
    let remote = e.src.as_ref().is_some_and(|p| p.kind == "remote");
    let mut name = i.dir.as_ref().map_or_else(
        || name_of(i),
        |d| {
            let dir: PathBuf = d.os().into();
            let path = crate::clipboard::full_path(&dir, &i.name.os(), remote);
            journal::Stored::of(path).shown()
        },
    );
    if let Some(to) = &i.to {
        name.push_str(&format!(" → {}", to.shown()));
    } else if let (Some(to), Op::Copy | Op::Move) = (&i.to_dir, e.op) {
        name.push_str(&format!(" → {}", to.shown()));
    }
    let result = if i.ok() {
        t("됨  ", "ok    ")
    } else if i.did() {
        t("일부", "partly")
    } else {
        t("실패", "failed")
    };
    let mut out = format!("{result}  {name}");
    if let Some(size) = i.size.or(i.bytes) {
        out.push_str(&format!("  {}", crate::ui::human_size(size)));
    }
    if let Some(files) = i.files {
        out.push_str(&crate::tr!("  파일 {files}개", "  {files} files"));
    }
    if let (Some(was), Some(now)) = (i.mode_was, i.mode_now) {
        out.push_str(&format!("  {was:04o} → {now:04o}"));
    }
    if let (Some((u, g)), Some((nu, ng))) = (i.owner_was, i.owner_now) {
        out.push_str(&format!("  {u}:{g} → {nu}:{ng}"));
    }
    if i.recursive {
        out.push_str(t("  하위 폴더까지", "  and all below"));
    }
    if i.overwritten {
        out.push_str(t("  있던 파일을 덮어씀", "  replaced a file"));
    }
    if i.merged {
        out.push_str(t("  있던 폴더에 합침", "  merged into a folder"));
    }
    if i.no_undo {
        out.push_str(&format!("  {}", no_undo()));
    }
    if let Some(reason) = &i.reason {
        out.push_str(&format!(
            "  {}",
            sanitize(&reason.replace(['\r', '\n'], " "))
        ));
    }
    out
}

/// What is said above the items of a record.
fn head(e: &Entry, today: i64, undo: State) -> Vec<String> {
    let at = e.ts.get(11..19).unwrap_or("");
    let mut out = vec![format!(
        "{} {at} · {} · {}",
        day_heading(day_of(&e.ts), today),
        op_word(e.op),
        match &e.title {
            Some(title) => format!("{} · {}", title.shown(), steps(e.count())),
            None => count(e.count()),
        }
    )];
    if let Some(by) = &e.by {
        out.push(format!(
            "{}: {} ({})",
            t("플러그인", "Plugin"),
            by.title.shown(),
            sanitize(&by.name)
        ));
    }
    if e.malformed > 0 {
        out.push(crate::tr!(
            "잘못 적은 줄: {}",
            "Lines that could not be read: {}",
            e.malformed
        ));
    }
    if let Some(src) = &e.src {
        out.push(format!("{}: {}", t("원래", "From"), folder(src, None)));
    }
    if let Some(dst) = &e.dst {
        out.push(format!("{}: {}", t("대상", "To"), folder(dst, None)));
    }
    let state = state(e, undo);
    out.push(format!("{}: {state}", t("상태", "State")));
    out
}

fn more_line(n: usize) -> String {
    crate::tr!(
        "외 {n}개 (이름은 기록하지 않음)",
        "and {n} more (not named)"
    )
}

/// A record in full, as it is copied.
fn detail(e: &Entry, today: i64, trash_view: bool) -> Vec<String> {
    let mut out = head(e, today, journal_undo::state(e, trash_view));
    out.push(String::new());
    out.extend(e.items.iter().map(|i| item_line(e, i)));
    if e.items_truncated > 0 {
        out.push(more_line(e.items_truncated));
    }
    out
}

fn row(e: &Entry, width: usize, undo: State) -> String {
    let head = format!(" {} {} ", clock(&e.ts), op_word(e.op));
    let in_brackets = |words: String| format!("  [{words}]");
    let room_beside = |state: &str| width.saturating_sub(head.width() + state.width());
    let fits = |state: &String| room_beside(state) >= story_needs(e);
    // the failure goes first, then that a delete is for good (the word for it
    // says so): whether it can be undone is always told
    let without_failure: Vec<_> = forever(e).into_iter().chain([undo.word()]).collect();
    let state = [state(e, undo), without_failure.join(" · ")]
        .into_iter()
        .map(in_brackets)
        .find(fits)
        .unwrap_or_else(|| in_brackets(undo.word().to_string()));
    let room = room_beside(&state);
    let story = fit_width(&story(e, room), room);
    fit_width(&format!("{head}{}{state}", story.trim_end()), width)
}

/// The lines above the list: what the user should know of the file.
fn notices(pane: &JournalPane, off: bool, now: Instant) -> Vec<String> {
    let mut out = Vec::new();
    if pane.reads.slow(now) {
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
                "기록이 꺼져 있음: config.toml에 journal = true",
                "Recording is off: set journal = true in config.toml",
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

/// How many were recorded today and this week.
fn counts(pane: &JournalPane) -> String {
    let of = |period| {
        let entries = &pane.report.entries;
        entries.iter().filter(|e| pane.in_period(e, period)).count()
    };
    let (today, week) = (of(Period::Today), of(Period::Week));
    let mut out = crate::tr!(
        " 오늘 {today}건 · 이번 주 {week}건",
        " Today {today} · this week {week}"
    );
    match pane.period {
        Period::All => {}
        Period::Today => out.push_str(t("  [오늘만]", "  [today only]")),
        Period::Week => out.push_str(t("  [이번 주만]", "  [this week only]")),
    }
    out
}

/// The keys, as many as `width` columns hold.
pub fn hint(width: usize, inside: bool) -> String {
    let items = if inside {
        vec![
            (1, "o", t("가기", "go")),
            (1, "u", t("되돌리기", "undo")),
            (2, "y", t("복사", "copy")),
            (3, "f", t("전체", "full")),
            (4, "↑↓", t("항목", "item")),
            (0, "Esc", t("위로", "up")),
        ]
    } else {
        vec![
            (2, "Enter", t("보기", "view")),
            (1, "o", t("가기", "go")),
            (1, "u", t("되돌리기", "undo")),
            (3, "/", t("거르기", "filter")),
            (4, "[ ]", t("기간", "period")),
            (5, "y", t("복사", "copy")),
            (8, "Y", t("전부", "all")),
            (6, "d", t("지우기", "remove")),
            (7, "c", t("비우기", "clear")),
            (9, "r", t("새로고침", "refresh")),
            (10, "f", t("전체", "full")),
            (0, "Esc", t("닫기", "close")),
        ]
    };
    let items: Vec<_> = (items.into_iter())
        .map(|(rank, key, what)| (rank, key.to_string(), what))
        .collect();
    crate::toolwin::hint_line(&items, width, true)
}

/// `off`: the settings keep nothing new. `today`: see [`today`].
#[allow(clippy::too_many_arguments)]
pub fn render(
    frame: &mut Frame,
    area: Rect,
    pane: &mut JournalPane,
    theme: &Theme,
    hint: &str,
    off: bool,
    now: Instant,
    today: i64,
) {
    let area = area.intersection(frame.area());
    if area.width == 0 || area.height == 0 {
        return;
    }
    pane.set_today(today);
    let base = Style::default().fg(theme.fg).bg(theme.preview_bg);
    let border_style = Style::default()
        .fg(theme.border_active)
        .bg(theme.preview_bg)
        .add_modifier(Modifier::BOLD);
    let shown = pane.shown.len();
    let mut title = format!(" {}", t("작업 저널", "Journal"));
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
    let strong = Style::default()
        .fg(theme.title)
        .bg(theme.preview_bg)
        .add_modifier(Modifier::BOLD);
    let on_cursor = Style::default().fg(theme.cursor_fg).bg(theme.cursor_bg);
    let mut lines: Vec<Line> = Vec::new();
    if !pane.inside {
        lines.push(Line::styled(fit_width(&counts(pane), w), strong));
    }
    lines.extend(
        notices(pane, off, now)
            .iter()
            .flat_map(|n| crate::dialog::wrap(&sanitize(n), w.saturating_sub(2).max(2)))
            .map(|l| Line::styled(fit_width(&format!(" {l}"), w), strong)),
    );
    // at least one line is left for the entries
    lines.truncate(rows.saturating_sub(1));
    let body = rows.saturating_sub(lines.len());
    pane.page = body.max(1);
    if pane.inside
        && let Some(e) = pane.current()
    {
        // each line, and whether the cursor is on it
        let mut all: Vec<(String, bool)> = Vec::new();
        let wrap = |all: &mut Vec<(String, bool)>, l: &str, on: bool| {
            let width = w.saturating_sub(2).max(2);
            for part in crate::dialog::wrap(&sanitize(l), width) {
                all.push((part, on));
            }
        };
        for l in head(e, today, pane.states[pane.shown[pane.cursor]]) {
            wrap(&mut all, &l, false);
        }
        all.push((String::new(), false));
        let item = pane.item.min(e.items.len().saturating_sub(1));
        let (mut from, mut to) = (0, 0);
        for (at, i) in e.items.iter().enumerate() {
            if at == item {
                from = all.len();
            }
            wrap(&mut all, &item_line(e, i), at == item);
            if at == item {
                to = all.len();
            }
        }
        if e.items_truncated > 0 {
            wrap(&mut all, &more_line(e.items_truncated), false);
        }
        // the first item shows what stands above it too
        let mut scroll = pane.scroll;
        if item == 0 {
            scroll = 0;
        }
        if to > scroll + body {
            scroll = to - body;
        }
        if from < scroll || (item > 0 && from >= scroll + body) {
            scroll = from;
        }
        scroll = scroll.min(all.len().saturating_sub(body));
        spots::note(inner, spots::Spot::Turns);
        lines.extend(all.iter().skip(scroll).take(body).map(|(l, on)| {
            let style = if *on { on_cursor } else { base };
            Line::styled(fit_width(&format!(" {l}"), w), style)
        }));
        pane.item = item;
        pane.scroll = scroll;
    } else {
        let mut list = Vec::new();
        let mut last = None;
        let mut at_cursor = 0;
        for (at, &i) in pane.shown.iter().enumerate() {
            let day = day_of(&pane.report.entries[i].ts);
            if last != Some(day) {
                list.push(Row::Day(day));
                last = Some(day);
            }
            if at == pane.cursor {
                at_cursor = list.len();
            }
            list.push(Row::Entry(at));
        }
        // (the heading above the cursor stays in sight where there is room)
        let above =
            at_cursor > 0 && body > 1 && matches!(list.get(at_cursor - 1), Some(Row::Day(_)));
        let highest = at_cursor - usize::from(above);
        if highest < pane.top {
            pane.top = highest;
        } else if body > 0 && at_cursor >= pane.top + body {
            pane.top = at_cursor + 1 - body;
        }
        pane.top = pane.top.min(list.len().saturating_sub(body));
        let area = spots::rows(inner, lines.len(), body);
        spots::note_stops(area, pane.top, at_cursor, list.len(), |i| {
            matches!(list[i], Row::Entry(_))
        });
        for row_at in list.iter().skip(pane.top).take(body) {
            lines.push(match *row_at {
                Row::Day(day) => Line::styled(
                    fit_width(&format!(" ── {} ──", day_heading(day, today)), w),
                    strong,
                ),
                Row::Entry(at) => {
                    let e = &pane.report.entries[pane.shown[at]];
                    let undo = pane.states[pane.shown[at]];
                    let grey = undo == State::Cannot;
                    let style = match (at == pane.cursor, grey) {
                        (true, _) => on_cursor,
                        (false, true) => base.add_modifier(Modifier::DIM),
                        (false, false) => base,
                    };
                    Line::styled(row(e, w, undo), style)
                }
            });
        }
        if shown == 0 {
            let empty = if pane.loading() {
                t("읽는 중…", "Loading…")
            } else if !pane.read {
                t(
                    "아직 읽지 못함 (r: 다시 읽기)",
                    "Not read yet (r: read again)",
                )
            } else if !pane.filter.is_empty() || pane.period != Period::All {
                t("일치하는 항목 없음", "Nothing matches")
            } else {
                t("기록된 작업이 없음", "Nothing recorded")
            };
            lines.push(Line::styled(fit_width(&format!(" {empty}"), w), base));
        }
    }
    lines.truncate(rows);
    while lines.len() < rows {
        lines.push(Line::styled(" ".repeat(w), base));
    }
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
#[path = "journal_view_tests.rs"]
mod journal_view_tests;
