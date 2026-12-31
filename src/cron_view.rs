//! The scheduled jobs pane and its add/edit form (HDIR-326). The pane never
//! runs `crontab` on the UI thread: a worker loads, another writes.

use crate::spots;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{self, Receiver, TryRecvError};

use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};
use unicode_width::UnicodeWidthStr;

use crate::clock::LocalTime;
use crate::compare_view::sanitize;
use crate::cron::{Crontab, Draft, Entry, Kind, job_label, kind, percent_raw_split, percent_split};
use crate::cron_run::{Runner, Snapshot, WriteError, Written, load, write};
use crate::cron_schedule::{Dst, Schedule, fixed_local, offset_label};
use crate::cron_sys::{Read, SystemJob, Timer, unwritable};
use crate::i18n::t;
use crate::keymap::{Action, Context, Keymap};
use crate::leader::Cmd;
use crate::theme::Theme;
use crate::ui::fit_width;

/// The wall clock of an instant, where the pane's times are shown.
pub type ZoneFn = fn(i64) -> Option<LocalTime>;

pub type SpawnFn = fn(Box<dyn FnOnce() + Send>) -> std::io::Result<()>;

fn spawn_thread(work: Box<dyn FnOnce() + Send>) -> std::io::Result<()> {
    std::thread::Builder::new()
        .name("hdir-cron-write".into())
        .spawn(work)
        .map(drop)
}

fn system_now() -> i64 {
    crate::clock::unix_secs(std::time::SystemTime::now())
}

/// What a write does, for the status line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verb {
    Add,
    Edit,
    On,
    Off,
    Delete,
}

impl Verb {
    pub fn done(self, label: &str) -> String {
        match self {
            Verb::Add => crate::tr!("예약 작업 추가함: {label}", "Job added: {label}"),
            Verb::Edit => crate::tr!("예약 작업 저장함: {label}", "Job saved: {label}"),
            Verb::On => crate::tr!("예약 작업 켬: {label}", "Job switched on: {label}"),
            Verb::Off => crate::tr!("예약 작업 끔: {label}", "Job switched off: {label}"),
            Verb::Delete => crate::tr!("예약 작업 삭제함: {label}", "Job deleted: {label}"),
        }
    }
}

/// A write to be made: the new crontab, and the one it was made from.
#[derive(Clone, PartialEq, Eq)]
pub struct Change {
    pub base: Read,
    pub new: Vec<u8>,
    pub allow_empty: bool,
    pub verb: Verb,
    /// The job's name (never its command).
    pub label: String,
}

impl std::fmt::Debug for Change {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Change({:?}, {})", self.verb, self.label)
    }
}

/// How a write ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Done {
    pub verb: Verb,
    pub label: String,
    pub result: Result<Written, WriteError>,
}

impl Done {
    /// The status line: the job's name first, however it ended.
    pub fn text(&self) -> String {
        match &self.result {
            Ok(w) => {
                let done = self.verb.done(&self.label);
                match &w.warning {
                    Some(warning) => sanitize(&format!("{done} · {warning}")),
                    None => sanitize(&done),
                }
            }
            Err(e) => sanitize(&format!("{}: {}", self.label, e.message())),
        }
    }
}

/// The question before a delete.
#[derive(Clone, PartialEq, Eq)]
pub struct DeleteAsk {
    pub message: Vec<String>,
    pub change: Change,
}

/// The message shows the command: not for a log.
impl std::fmt::Debug for DeleteAsk {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "DeleteAsk({:?})", self.change)
    }
}

/// What a key asks of the app.
pub enum Outcome {
    None,
    Close,
    Notice(String),
    Form(Box<CronForm>),
    AskDelete(Box<DeleteAsk>),
    Write(Box<Change>),
}

/// The kind, and only what is known to hold no command.
impl std::fmt::Debug for Outcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Outcome::None => f.write_str("None"),
            Outcome::Close => f.write_str("Close"),
            // hdir's own words
            Outcome::Notice(m) => write!(f, "Notice({m:?})"),
            Outcome::Form(form) => write!(f, "Form({form:?})"),
            Outcome::AskDelete(ask) => write!(f, "AskDelete({ask:?})"),
            Outcome::Write(change) => write!(f, "Write({change:?})"),
        }
    }
}

/// A write under way, with what to say if it never answers.
pub struct PendingWrite {
    rx: Receiver<Done>,
    verb: Verb,
    label: String,
}

impl Change {
    /// The edit left everything as it was: what would be installed is what
    /// is there, but for the last newline an install adds.
    pub fn unchanged(&self) -> bool {
        matches!(&self.base, Read::Content(b) if Crontab::parse(b).install_bytes() == self.new)
    }
}

impl PendingWrite {
    /// How it ended, once. A thread that is gone without a word is a failure.
    pub fn poll(&self) -> Option<Done> {
        match self.rx.try_recv() {
            Ok(done) => Some(done),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Done {
                verb: self.verb,
                label: self.label.clone(),
                result: Err(WriteError::Unverified(
                    crate::tr!("쓰기가 중단됨", "the write was interrupted"),
                    None,
                )),
            }),
        }
    }
}

/// A line of the list.
#[derive(Clone)]
pub enum Row {
    Head(String),
    Note(String),
    Job(Entry),
    /// A line hdir cannot read.
    Unreadable(String),
    System(SystemJob),
    Timer(Timer, bool),
}

impl std::fmt::Debug for Row {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Row::Head(h) => write!(f, "Head({h:?})"),
            Row::Note(n) => write!(f, "Note({n:?})"),
            Row::Job(e) => write!(f, "Job({e:?})"),
            Row::Unreadable(line) => write!(f, "Unreadable({} bytes)", line.len()),
            Row::System(j) => write!(f, "System({j:?})"),
            Row::Timer(t, user) => write!(f, "Timer({t:?}, {user})"),
        }
    }
}

impl Row {
    fn selectable(&self) -> bool {
        !matches!(self, Row::Head(_) | Row::Note(_))
    }
}

fn read_only_row() -> Outcome {
    Outcome::Notice(t("읽기 전용 항목", "This row is read-only").into())
}

fn unreadable_note() -> &'static str {
    t(
        "hdir가 읽을 수 없는 줄. cron은 실행할 수 있음",
        "hdir can't read this line, but cron may run it",
    )
}

pub fn busy() -> &'static str {
    t(
        "앞선 요청이 아직 끝나지 않음",
        "The last request has not finished yet",
    )
}

pub struct CronPane {
    runner: Arc<dyn Runner>,
    backups: Option<PathBuf>,
    load_rx: Option<Receiver<Snapshot>>,
    writing: Option<PendingWrite>,
    snapshot: Option<Snapshot>,
    rows: Vec<Row>,
    cursor: usize,
    top: usize,
    page: usize,
    pub now: fn() -> i64,
    /// How the writing thread is started.
    pub spawn: SpawnFn,
    pub zone: ZoneFn,
    pub full: bool,
}

impl CronPane {
    pub fn open(runner: Arc<dyn Runner>, backups: Option<PathBuf>) -> Self {
        let mut pane = Self {
            runner,
            backups,
            load_rx: None,
            writing: None,
            snapshot: None,
            rows: Vec::new(),
            cursor: 0,
            top: 0,
            page: 10,
            now: system_now,
            spawn: spawn_thread,
            zone: crate::clock::local,
            full: false,
        };
        pane.reload();
        pane
    }

    pub fn host(&self) -> Option<String> {
        self.runner.host()
    }

    pub fn loading(&self) -> bool {
        self.load_rx.is_some()
    }

    pub fn busy(&self) -> bool {
        self.writing.is_some()
    }

    pub fn rows(&self) -> &[Row] {
        &self.rows
    }

    pub fn selected(&self) -> Option<&Row> {
        self.rows.get(self.cursor).filter(|r| r.selectable())
    }

    /// Read everything again, on a worker.
    pub fn reload(&mut self) {
        if self.runner.unsupported().is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let runner = Arc::clone(&self.runner);
        // a thread that cannot start leaves `rx` disconnected
        let _ = std::thread::Builder::new()
            .name("hdir-cron".into())
            .spawn(move || {
                let _ = tx.send(load(&*runner, &AtomicBool::new(false)));
            });
        self.load_rx = Some(rx);
    }

    /// Take what the workers sent; true when something visible changed.
    pub fn tick(&mut self) -> bool {
        let Some(rx) = &self.load_rx else {
            return false;
        };
        match rx.try_recv() {
            Ok(snapshot) => {
                self.load_rx = None;
                self.apply(snapshot);
                true
            }
            Err(TryRecvError::Empty) => false,
            Err(TryRecvError::Disconnected) => {
                self.load_rx = None;
                self.snapshot = None;
                self.rows = vec![Row::Note(
                    t("수집이 중단됨", "collection was interrupted").into(),
                )];
                true
            }
        }
    }

    /// How the write ended, if it did; the list is read again then.
    pub fn take_done(&mut self) -> Option<Done> {
        let done = self.writing.as_ref()?.poll()?;
        self.writing = None;
        self.reload();
        Some(done)
    }

    /// The write still under way, for whoever closes the pane to wait for.
    pub fn take_write(&mut self) -> Option<PendingWrite> {
        self.writing.take()
    }

    /// Write `change` on a worker; false while an earlier one has not ended.
    /// Closing the pane does not stop it.
    pub fn start_write(&mut self, change: Change) -> bool {
        if self.writing.is_some() {
            return false;
        }
        let (tx, rx) = mpsc::channel();
        let (runner, backups, now) = (Arc::clone(&self.runner), self.backups.clone(), (self.now)());
        let (verb, label, failed) = (change.verb, change.label.clone(), tx.clone());
        let pending = (verb, label.clone());
        let started = (self.spawn)(Box::new(move || {
            let result = write(
                &*runner,
                backups.as_deref(),
                &change.base,
                &change.new,
                change.allow_empty,
                now,
                &AtomicBool::new(false),
            );
            let _ = tx.send(Done {
                verb: change.verb,
                label: change.label,
                result,
            });
        }));
        if let Err(e) = started {
            let _ = failed.send(Done {
                verb,
                label,
                result: Err(WriteError::NotStarted(e.to_string())),
            });
        }
        let (verb, label) = pending;
        self.writing = Some(PendingWrite { rx, verb, label });
        true
    }

    fn apply(&mut self, snapshot: Snapshot) {
        let mut rows = Vec::new();
        match &snapshot.read {
            Read::Failed(e) => rows.push(Row::Note(e.message())),
            read => {
                let bytes: &[u8] = match read {
                    Read::Content(b) => b,
                    _ => b"",
                };
                if let Some(why) = unwritable(bytes) {
                    rows.push(Row::Note(why.message()));
                }
                let tab = Crontab::parse(bytes);
                let mut user: Vec<(usize, Row)> = tab
                    .entries()
                    .into_iter()
                    .map(|e| (e.line, Row::Job(e)))
                    .collect();
                user.extend(
                    tab.unreadable().into_iter().map(|(i, b)| {
                        (i, Row::Unreadable(String::from_utf8_lossy(b).into_owned()))
                    }),
                );
                user.sort_by_key(|(line, _)| *line);
                if user.is_empty() {
                    rows.push(Row::Note(
                        t(
                            "예약 작업이 없음 · a 추가",
                            "No scheduled jobs · a adds one",
                        )
                        .into(),
                    ));
                }
                rows.extend(user.into_iter().map(|(_, r)| r));
            }
        }
        let system = &snapshot.system;
        if !system.jobs.is_empty() {
            rows.push(Row::Head(
                t("시스템 (읽기 전용)", "System (read-only)").into(),
            ));
            rows.extend(system.jobs.iter().cloned().map(Row::System));
        }
        if !system.timers.is_empty() {
            rows.push(Row::Head(
                t("systemd 타이머 (읽기 전용)", "systemd timers (read-only)").into(),
            ));
            rows.extend(
                system
                    .timers
                    .iter()
                    .cloned()
                    .map(|(timer, user)| Row::Timer(timer, user)),
            );
        }
        rows.extend(system.notes.iter().cloned().map(Row::Note));
        self.rows = rows;
        self.snapshot = Some(snapshot);
        self.cursor = self.cursor.min(self.rows.len().saturating_sub(1));
        self.settle(1);
    }

    /// Put the cursor on a row that can be chosen, looking `toward` first.
    fn settle(&mut self, toward: isize) {
        let ok = |i: usize| self.rows.get(i).is_some_and(Row::selectable);
        if ok(self.cursor) {
            return;
        }
        let after = (self.cursor..self.rows.len()).find(|&i| ok(i));
        let before = (0..self.cursor).rev().find(|&i| ok(i));
        let found = if toward >= 0 {
            after.or(before)
        } else {
            before.or(after)
        };
        if let Some(i) = found {
            self.cursor = i;
        }
    }

    fn move_by(&mut self, d: isize) {
        let at: Vec<usize> = (0..self.rows.len())
            .filter(|&i| self.rows[i].selectable())
            .collect();
        let Some(last) = at.len().checked_sub(1) else {
            return;
        };
        let here = at.iter().position(|&i| i >= self.cursor).unwrap_or(last);
        self.cursor = at[here.saturating_add_signed(d).min(last)];
    }

    /// The crontab a change would be made from, or why none can be.
    fn base(&self) -> Result<Read, Outcome> {
        let notice = |m: String| Err(Outcome::Notice(m));
        if let Some(why) = self.runner.unsupported() {
            return notice(why);
        }
        if self.writing.is_some() {
            return notice(busy().into());
        }
        match &self.snapshot {
            _ if self.load_rx.is_some() => notice(t("읽는 중…", "Loading…").into()),
            Some(Snapshot {
                read: Read::Failed(e),
                ..
            }) => notice(e.message()),
            Some(Snapshot {
                read: Read::Content(b),
                ..
            }) if unwritable(b).is_some() => {
                notice(unwritable(b).map_or_else(String::new, |u| u.message()))
            }
            Some(s) => Ok(s.read.clone()),
            None => notice(t("읽는 중…", "Loading…").into()),
        }
    }

    /// The selected job and its crontab, for a change to it.
    fn job(&self) -> Result<(Read, Entry), Outcome> {
        match self.selected() {
            Some(Row::Job(e)) => Ok((self.base()?, e.clone())),
            Some(Row::Unreadable(_)) => Err(Outcome::Notice(unreadable_note().into())),
            Some(Row::System(_) | Row::Timer(..)) => Err(read_only_row()),
            // no job: why the list has none, if it says so itself
            _ => Err(match self.base() {
                Err(why) => why,
                Ok(_) => Outcome::Notice(
                    t(
                        "고른 작업이 없음: a로 추가",
                        "No job under the cursor: a adds one",
                    )
                    .into(),
                ),
            }),
        }
    }

    fn add(&self) -> Outcome {
        match self.base() {
            Ok(base) => Outcome::Form(Box::new(CronForm::add(base))),
            Err(out) => out,
        }
    }

    fn edit(&self) -> Outcome {
        match self.job() {
            Ok((base, e)) => Outcome::Form(Box::new(CronForm::edit(base, &e))),
            Err(out) => out,
        }
    }

    fn toggle(&self) -> Outcome {
        let (base, e) = match self.job() {
            Ok(j) => j,
            Err(out) => return out,
        };
        let mut tab = parse(&base);
        if let Err(why) = tab.toggle(e.line) {
            return Outcome::Notice(why.message());
        }
        Outcome::Write(Box::new(Change {
            base,
            new: tab.install_bytes(),
            allow_empty: false,
            verb: if e.enabled { Verb::Off } else { Verb::On },
            label: job_label(&e),
        }))
    }

    fn delete(&self) -> Outcome {
        let (base, e) = match self.job() {
            Ok(j) => j,
            Err(out) => return out,
        };
        let mut tab = parse(&base);
        if let Err(why) = tab.delete(e.line) {
            return Outcome::Notice(why.message());
        }
        let new = tab.install_bytes();
        // only a delete may empty the crontab, and only of its last job
        let allow_empty = tab.entries().is_empty() && new.iter().all(u8::is_ascii_whitespace);
        let label = job_label(&e);
        let before = parse(&base);
        let name = before.name_comment(e.line);
        let other_comment = e
            .line
            .checked_sub(1)
            .and_then(|above| before.body(above))
            .is_some_and(|body| kind(body) == Kind::Comment);
        let mut message = vec![
            sanitize(&e.schedule),
            sanitize(&String::from_utf8_lossy(&e.command)),
        ];
        if let Some((_, text)) = name {
            let text = sanitize(&text);
            message.push(crate::tr!(
                "이 주석 줄도 함께 삭제: # {text}",
                "This comment line goes with it: # {text}"
            ));
        } else if other_comment {
            message.push(t("위의 주석 줄은 남음", "The comment line above it stays").into());
        }
        if allow_empty {
            message.push(
                t(
                    "마지막 작업: crontab이 비게 됨",
                    "The last job: the crontab will be empty",
                )
                .into(),
            );
        }
        Outcome::AskDelete(Box::new(DeleteAsk {
            message,
            change: Change {
                base,
                new,
                allow_empty,
                verb: Verb::Delete,
                label,
            },
        }))
    }

    pub fn key(&mut self, key: KeyEvent, km: &Keymap) -> Outcome {
        let plain = !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        if plain && let Some(out) = self.command_key(&key) {
            return out;
        }
        match km.lookup(Context::Panel, &key) {
            Some(action) => self.act(action),
            None => Outcome::None,
        }
    }

    /// The keys of the pane itself.
    fn command_key(&mut self, key: &KeyEvent) -> Option<Outcome> {
        let out = match key.code {
            KeyCode::Char('r') | KeyCode::F(5) => match self.why_no_reload() {
                Some(why) => Outcome::Notice(why),
                None => {
                    self.reload();
                    Outcome::None
                }
            },
            KeyCode::Char('f') => {
                self.full = !self.full;
                Outcome::None
            }
            KeyCode::Char('q') => Outcome::Close,
            KeyCode::Esc => Outcome::Close,
            code => return self.asks(code),
        };
        Some(out)
    }

    /// What a key for the list or a job of it asks for, or why it does
    /// nothing: nothing is changed by finding out.
    fn asks(&self, code: KeyCode) -> Option<Outcome> {
        Some(match code {
            KeyCode::Char('a') | KeyCode::F(7) => self.add(),
            KeyCode::Char('e') | KeyCode::Enter | KeyCode::F(4) => self.edit(),
            KeyCode::Char('t' | ' ') | KeyCode::F(2) => self.toggle(),
            KeyCode::Char('d') | KeyCode::F(8) | KeyCode::Delete => self.delete(),
            _ => return None,
        })
    }

    /// There is no `crontab` to read (Windows).
    fn why_no_reload(&self) -> Option<String> {
        self.runner.unsupported()
    }

    /// Why a command of the leader menu does nothing now.
    pub fn why_not(&self, cmd: Cmd) -> Option<String> {
        let code = match cmd {
            Cmd::Action(Action::Enter) => KeyCode::Enter,
            _ => cmd.key_code()?,
        };
        let why = match code {
            KeyCode::Char('r') | KeyCode::F(5) => self.why_no_reload()?,
            code => match self.asks(code)? {
                Outcome::Notice(why) => why,
                _ => return None,
            },
        };
        // as the app shows it
        Some(sanitize(&why))
    }

    /// A panel-context action (a key's, or a leader menu entry's).
    pub fn act(&mut self, action: Action) -> Outcome {
        match action {
            Action::CursorUp => self.move_by(-1),
            Action::CursorDown => self.move_by(1),
            Action::PageUp => self.move_by(-(self.page.max(1) as isize)),
            Action::PageDown => self.move_by(self.page.max(1) as isize),
            Action::Home => self.move_by(isize::MIN / 2),
            Action::End => self.move_by(isize::MAX / 2),
            Action::Enter => return self.edit(),
            Action::Quit | Action::Cron => return Outcome::Close,
            Action::Cancel => return Outcome::Close,
            _ => {}
        }
        Outcome::None
    }

    /// The zone's offset and daylight rule the next runs are worked out in.
    fn clock(&self) -> (Option<Option<i64>>, Dst) {
        let system = self.snapshot.as_ref().map(|s| &s.system);
        let dst = system.map_or(Dst::CatchUp, |s| s.dst);
        let remote = self.host().map(|_| system.and_then(|s| s.offset));
        (remote, dst)
    }

    /// The next run of a job as the list shows it.
    fn next(&self, schedule: &str) -> String {
        let Ok(schedule) = Schedule::parse(schedule) else {
            return "-".into();
        };
        let (remote, dst) = self.clock();
        let now = (self.now)();
        let local = self.zone;
        let run = match remote {
            // a server's times are in the server's zone, never this one's
            Some(Some(offset)) => {
                let zone = move |ts| fixed_local(ts, offset);
                let ts = schedule.next_runs(now, 1, &zone, dst);
                ts.first().and_then(|&ts| zone(ts))
            }
            Some(None) => None,
            None => {
                let ts = schedule.next_runs(now, 1, &local, dst);
                ts.first().and_then(|&ts| local(ts))
            }
        };
        run.map_or_else(|| "-".into(), |l| format_run(&l))
    }
}

fn parse(read: &Read) -> Crontab {
    match read {
        Read::Content(b) => Crontab::parse(b),
        _ => Crontab::default(),
    }
}

/// `12-24(수) 09:30`.
pub fn format_run(l: &LocalTime) -> String {
    format!(
        "{:02}-{:02}({}) {:02}:{:02}",
        l.month,
        l.day,
        l.weekday_name(),
        l.hour,
        l.minute
    )
}

/// `Wed 2025-12-24 00:00:00 UTC` as `12-24 00:00`; anything else as it is.
fn timer_time(text: &str) -> String {
    let mut w = text.split_whitespace().skip(1);
    match (
        w.next().and_then(|d| d.get(5..)),
        w.next().and_then(|t| t.get(..5)),
    ) {
        (Some(date), Some(time)) => format!("{date} {time}"),
        _ => text.to_string(),
    }
}

fn words(schedule: &str) -> String {
    Schedule::parse(schedule).map_or_else(|_| schedule.to_string(), |s| s.describe())
}

/// `command` and after it `# comment`, in `width` columns: when both do not
/// fit, the comment keeps at least two fifths.
fn with_comment(command: &str, comment: Option<&str>, width: usize) -> (String, String) {
    let comment = comment.map(|c| format!("# {}", sanitize(c)));
    let Some(comment) = comment else {
        return (fit_width(command, width), String::new());
    };
    let room = width.saturating_sub(2);
    let wanted = comment.width();
    let share = room
        .saturating_sub(command.width())
        .max(room * 2 / 5)
        .min(wanted);
    // too narrow to say anything
    if share < wanted.min(4) {
        return (fit_width(command, width), String::new());
    }
    let left = command.width().min(room - share);
    let tail = width - left - 2;
    (
        fit_width(command, left),
        format!("  {}", fit_width(&comment, tail)),
    )
}

/// The columns of one row, `width` wide in all: the row, and the comment at
/// its end.
fn columns(
    state: &str,
    schedule: &str,
    next: &str,
    command: &str,
    comment: Option<&str>,
    width: usize,
) -> (String, String) {
    let sw = (width * 24 / 100).clamp(10, 26);
    let next = if width >= 50 {
        format!(" {}", fit_width(&sanitize(next), 15))
    } else {
        String::new()
    };
    let text = format!(
        " {} {}{next} ",
        fit_width(state, 4),
        fit_width(&sanitize(schedule), sw),
    );
    let room = width.saturating_sub(text.width());
    if room == 0 {
        return (fit_width(&text, width), String::new());
    }
    let (command, comment) = with_comment(&sanitize(command), comment, room);
    (text + &command, comment)
}

impl CronPane {
    /// A row of the list and, apart for its own colour, the comment ending it.
    fn row_line(&self, row: &Row, width: usize) -> (String, String) {
        let alone = |text: String| (fit_width(&text, width), String::new());
        match row {
            Row::Head(h) => alone(format!(" ── {h} ──")),
            Row::Note(n) => alone(format!(" {}", sanitize(n))),
            Row::Job(e) => {
                let state = if e.enabled {
                    t("켬", "on")
                } else {
                    t("끔", "off")
                };
                let next = match (&e.cron_tz, e.enabled) {
                    (_, false) => "-".into(),
                    (Some(_), _) => "CRON_TZ".into(),
                    _ => self.next(&e.schedule),
                };
                let command = String::from_utf8_lossy(&e.command);
                let comment = e.comment.as_deref();
                columns(state, &words(&e.schedule), &next, &command, comment, width)
            }
            // across the columns: the words and the line itself
            Row::Unreadable(line) => {
                alone(format!(" ?    {}: {}", unreadable_note(), sanitize(line)))
            }
            Row::System(j) => columns(
                &j.user,
                &words(&j.schedule),
                &j.cron_tz
                    .as_ref()
                    .map_or_else(|| self.next(&j.schedule), |_| "CRON_TZ".into()),
                &String::from_utf8_lossy(&j.command),
                j.comment.as_deref(),
                width,
            ),
            Row::Timer(timer, user) => columns(
                if *user { t("나", "user") } else { "" },
                &timer.unit,
                &timer.next.as_deref().map_or_else(|| "-".into(), timer_time),
                &timer.activates,
                None,
                width,
            ),
        }
    }

    /// The two lines under the list: about the row under the cursor.
    fn detail(&self) -> [String; 2] {
        match self.selected() {
            Some(Row::Job(e)) => {
                let command = String::from_utf8_lossy(&e.command).into_owned();
                let stdin = if percent_split(&e.command).1.is_some() {
                    t(" · 표준 입력 있음", " · has standard input")
                } else {
                    ""
                };
                let zone = e
                    .cron_tz
                    .as_ref()
                    .map_or_else(String::new, |z| format!(" · CRON_TZ={z}"));
                [
                    e.comment
                        .as_ref()
                        .map_or_else(String::new, |c| format!("# {c}")),
                    format!("{}{zone}{stdin} · {command}", e.schedule),
                ]
            }
            Some(Row::Unreadable(line)) => [unreadable_note().into(), line.clone()],
            Some(Row::System(j)) => {
                let zone = j
                    .cron_tz
                    .as_ref()
                    .map_or_else(String::new, |z| format!(" · CRON_TZ={z}"));
                [
                    format!("{} · {}", j.source, j.user),
                    format!(
                        "{}{zone} · {}",
                        j.schedule,
                        String::from_utf8_lossy(&j.command)
                    ),
                ]
            }
            Some(Row::Timer(timer, _)) => [timer.unit.clone(), timer.activates.clone()],
            _ => [String::new(), String::new()],
        }
    }

    /// The user whose crontab this is, with whether it is root.
    fn user(&self) -> Option<(String, bool)> {
        let user = self.snapshot.as_ref()?.system.user.as_ref()?;
        Some((sanitize(&user.name), user.root))
    }

    /// The title after the pane's name and the user.
    fn title(&self) -> String {
        let host = self
            .host()
            .map_or_else(|| t("이 컴퓨터", "this computer").into(), |h| sanitize(&h));
        let jobs = self
            .rows
            .iter()
            .filter(|r| matches!(r, Row::Job(_)))
            .count();
        let mut title = format!(" · {host} · {jobs}");
        let remote = self.clock().0;
        if let Some(Some(offset)) = remote {
            let label = offset_label(offset);
            title += &crate::tr!(" · 서버 시각({label})", " · server time ({label})");
        }
        if self.writing.is_some() {
            title += t(" · 쓰는 중", " · writing");
        } else if self.load_rx.is_some() {
            title += t(" · 읽는 중", " · loading");
        }
        title + " "
    }
}

/// The key hint for the footer. `menu`: the leader key, when there is one.
pub fn hint(width: usize, menu: Option<char>) -> String {
    let mut items: Vec<String> = vec![
        format!("Esc {}", t("닫기", "close")),
        format!("f {}", t("전체", "full")),
        format!("a {}", t("추가", "add")),
        format!("e {}", t("편집", "edit")),
        format!("t {}", t("켬/끔", "on/off")),
        format!("d {}", t("삭제", "delete")),
        format!("r {}", t("새로고침", "reload")),
    ];
    if let Some(c) = menu {
        items.insert(2, format!("{c} {}", t("메뉴", "menu")));
    }
    for n in (1..=items.len()).rev() {
        // leaving comes last on the screen
        let mut shown: Vec<&String> = items.iter().take(n).collect();
        shown.rotate_left(1);
        let text = shown
            .iter()
            .map(|s| s.as_str())
            .collect::<Vec<_>>()
            .join(" · ");
        if text.width() <= width {
            return text;
        }
    }
    fit_width(&items[0], width)
}

pub fn render(frame: &mut Frame, area: Rect, pane: &mut CronPane, theme: &Theme, hint: &str) {
    let area = area.intersection(frame.area());
    if area.width == 0 || area.height == 0 {
        return;
    }
    let base = Style::default().fg(theme.fg).bg(theme.preview_bg);
    let border = Style::default()
        .fg(theme.border_active)
        .bg(theme.preview_bg)
        .add_modifier(Modifier::BOLD);
    // the user comes early, where a narrow window does not cut it
    let room = usize::from(area.width).saturating_sub(2);
    let name = format!(" {}", t("예약 작업", "Scheduled jobs"));
    let mut used = name.width();
    let mut title = vec![Span::styled(name, border)];
    if let Some((user, root)) = pane.user() {
        let style = if root {
            Style::default()
                .fg(theme.danger_fg)
                .bg(theme.danger_bg)
                .add_modifier(Modifier::BOLD)
        } else {
            border
        };
        used += 3 + user.width();
        title.extend([Span::styled(" · ", border), Span::styled(user, style)]);
    }
    let rest = fit_width(&pane.title(), room.saturating_sub(used));
    title.push(Span::styled(rest.trim_end().to_string(), border));
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(border)
        .title(Line::from(title))
        .style(base);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    let w = usize::from(inner.width);
    let body = usize::from(inner.height).saturating_sub(5);
    pane.page = body.max(1);
    if pane.cursor < pane.top {
        pane.top = pane.cursor;
    } else if body > 0 && pane.cursor >= pane.top + body {
        pane.top = pane.cursor + 1 - body;
    }
    // a heading above the first job stays in view
    if pane.cursor < body {
        pane.top = 0;
    }
    let (header, _) = columns(
        "",
        t("일정", "SCHEDULE"),
        t("다음 실행", "NEXT RUN"),
        t("명령", "COMMAND"),
        None,
        w,
    );
    let mut lines = vec![Line::styled(header, base.add_modifier(Modifier::BOLD))];
    if let Some(why) = pane.runner.unsupported() {
        lines.push(Line::styled(fit_width(&format!(" {why}"), w), base));
    } else if pane.rows.is_empty() {
        let text = t("읽는 중…", "Loading…");
        lines.push(Line::styled(fit_width(&format!(" {text}"), w), base));
    }
    let list = spots::rows(inner, lines.len(), body);
    spots::note_stops(list, pane.top, pane.cursor, pane.rows.len(), |i| {
        pane.rows[i].selectable()
    });
    for i in pane.top..(pane.top + body).min(pane.rows.len()) {
        let row = &pane.rows[i];
        let chosen = i == pane.cursor && row.selectable();
        let style = if chosen {
            Style::default().fg(theme.cursor_fg).bg(theme.cursor_bg)
        } else {
            match row {
                Row::Job(e) if !e.enabled => base.fg(theme.hidden),
                Row::Note(_) => base.fg(theme.symlink),
                Row::Head(_) => base.add_modifier(Modifier::BOLD),
                _ => base,
            }
        };
        let (text, comment) = pane.row_line(row, w);
        let dim = if chosen {
            style
        } else {
            style.fg(theme.hidden)
        };
        lines.push(Line::from(vec![
            Span::styled(text, style),
            Span::styled(comment, dim),
        ]));
    }
    while lines.len() < body + 1 {
        lines.push(Line::styled(" ".repeat(w), base));
    }
    lines.truncate(body + 1);
    lines.push(Line::styled("─".repeat(w), base));
    for text in pane.detail() {
        lines.push(Line::styled(
            fit_width(&format!(" {}", sanitize(&text)), w),
            base,
        ));
    }
    let bar = Style::default().fg(theme.status_fg).bg(theme.status_bg);
    lines.push(Line::styled(fit_width(&format!(" {hint}"), w), bar));
    lines.truncate(inner.height.into());
    frame.render_widget(Paragraph::new(lines), inner);
}

// ---- the form

/// What a key in the form asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormEvent {
    None,
    Save,
    Cancel,
}

const SCHEDULE: usize = 0;
const COMMAND: usize = 1;
const COMMENT: usize = 2;
const FIELDS: usize = 3;

pub struct CronForm {
    /// The crontab the form was opened on: what it changes.
    base: Read,
    /// The job edited; `None`: a new one.
    line: Option<usize>,
    /// The `CRON_TZ` the job is under.
    cron_tz: Option<String>,
    /// The command as it was, byte for byte.
    original: Vec<u8>,
    /// The comment line is not UTF-8: shown with stand-ins, not to be edited.
    comment_locked: bool,
    /// The comment line of the job edited, as written.
    comment_line: Option<String>,
    /// How many comment lines above that one (above the job, when there is
    /// none) are not in the field; they are kept.
    comments_above: usize,
    /// The line that becomes the job's comment once that one is deleted.
    next_comment: Option<String>,
    values: [String; 3],
    cursors: [usize; 3],
    pub field: usize,
    /// Why it was not saved; stays until the text changes.
    pub error: Option<String>,
    /// A save is under way.
    pub saving: bool,
    /// The question before saving (a bare `%`, a comment to delete) is open;
    /// whether the saving button is the one chosen.
    asking: Option<bool>,
}

impl std::fmt::Debug for CronForm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "CronForm(line {:?})", self.line)
    }
}

impl CronForm {
    fn new(base: Read, line: Option<usize>, original: Vec<u8>, values: [String; 3]) -> Self {
        let cursors = std::array::from_fn(|i| values[i].chars().count());
        CronForm {
            base,
            line,
            cron_tz: None,
            original,
            comment_locked: false,
            comment_line: None,
            comments_above: 0,
            next_comment: None,
            values,
            cursors,
            field: SCHEDULE,
            error: None,
            saving: false,
            asking: None,
        }
    }

    pub fn add(base: Read) -> Self {
        let cron_tz = parse(&base).cron_tz_at_end();
        let mut form = Self::new(base, None, Vec::new(), Default::default());
        form.cron_tz = cron_tz;
        form
    }

    pub fn edit(base: Read, e: &Entry) -> Self {
        let command = String::from_utf8_lossy(&e.command).into_owned();
        let mut form = Self::new(
            base,
            Some(e.line),
            e.command.clone(),
            [
                e.schedule.clone(),
                command,
                e.comment.clone().unwrap_or_default(),
            ],
        );
        let tab = parse(&form.base);
        let name = tab.name_comment(e.line).map(|(above, _)| above);
        form.comments_above = (0..name.unwrap_or(e.line))
            .rev()
            .take_while(|&i| tab.body(i).is_some_and(|b| kind(b) == Kind::Comment))
            .count();
        if let Some(above) = name
            && let Some(body) = tab.body(above)
        {
            let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
            form.comment_locked = std::str::from_utf8(body).is_err();
            form.comment_line = Some(text(body));
            form.next_comment = tab
                .name_comment(above)
                .and_then(|(i, _)| tab.body(i))
                .map(text);
        }
        form.cron_tz = e.cron_tz.clone();
        form
    }

    pub fn editing(&self) -> bool {
        self.line.is_some()
    }

    pub fn value(&self, i: usize) -> &str {
        &self.values[i]
    }

    /// Whether Enter would save from here.
    pub fn on_last_field(&self) -> bool {
        self.asking.is_some() || self.field + 1 == FIELDS
    }

    /// The command typed (not one left as it was) has a `%` that starts its
    /// standard input: `date +%F` is the usual slip.
    fn new_bare_percent(&self) -> bool {
        let changed =
            self.line.is_none() || self.values[COMMAND] != String::from_utf8_lossy(&self.original);
        changed
            && !self.command_locked()
            && percent_raw_split(self.values[COMMAND].as_bytes())
                .1
                .is_some()
    }

    /// The line a save would delete: the field of a job's comment emptied.
    fn removed_comment(&self) -> Option<&str> {
        let emptied = !self.comment_locked && self.values[COMMENT].trim().is_empty();
        self.comment_line.as_deref().filter(|_| emptied)
    }

    pub fn key(&mut self, key: KeyEvent) -> FormEvent {
        if let Some(anyway) = self.asking {
            match key.code {
                KeyCode::Esc => self.asking = None,
                KeyCode::Enter => {
                    self.asking = None;
                    if anyway {
                        return FormEvent::Save;
                    }
                }
                KeyCode::Left
                | KeyCode::Right
                | KeyCode::Tab
                | KeyCode::BackTab
                | KeyCode::Up
                | KeyCode::Down => self.asking = Some(!anyway),
                _ => {}
            }
            return FormEvent::None;
        }
        if key.code == KeyCode::Esc {
            return FormEvent::Cancel;
        }
        if self.saving {
            return FormEvent::None;
        }
        match key.code {
            KeyCode::Tab | KeyCode::Down => self.field = (self.field + 1) % FIELDS,
            KeyCode::BackTab | KeyCode::Up => self.field = (self.field + FIELDS - 1) % FIELDS,
            KeyCode::Enter if !self.on_last_field() => self.field += 1,
            KeyCode::Enter if self.new_bare_percent() || self.removed_comment().is_some() => {
                self.asking = Some(false)
            }
            KeyCode::Enter => return FormEvent::Save,
            _ => {
                let i = self.field;
                let (before, at) = (self.values[i].clone(), self.cursors[i]);
                crate::dialog::input_key(&mut self.values[i], &mut self.cursors[i], key);
                if self.values[i] == before {
                } else if i == COMMAND && self.command_locked()
                    || i == COMMENT && self.comment_locked
                {
                    // only the cursor may move in what cannot be edited
                    (self.values[i], self.cursors[i]) = (before, at);
                } else {
                    self.error = None;
                }
            }
        }
        FormEvent::None
    }

    /// The field shows a command that is not UTF-8 with stand-ins: an edit
    /// of that text would save them in place of its bytes.
    fn command_locked(&self) -> bool {
        std::str::from_utf8(&self.original).is_err()
    }

    /// The command to write: untouched, its own bytes.
    fn command(&self) -> Vec<u8> {
        if self.command_locked()
            || self.line.is_some()
                && self.values[COMMAND] == String::from_utf8_lossy(&self.original)
        {
            self.original.clone()
        } else {
            self.values[COMMAND].clone().into_bytes()
        }
    }

    /// The write the form stands for, or why it cannot be made.
    pub fn change(&self) -> Result<Change, String> {
        let comment = &self.values[COMMENT];
        let draft = Draft {
            schedule: self.values[SCHEDULE].clone(),
            command: self.command(),
            // an edit's comment is set on its own: one left as it was is
            // not checked again
            comment: match self.line {
                Some(_) => String::new(),
                None => comment.clone(),
            },
        };
        let mut tab = parse(&self.base);
        let line = match self.line {
            Some(line) => tab.replace(line, &draft).and_then(|()| {
                if self.comment_locked {
                    Ok(line)
                } else {
                    tab.set_comment(line, comment)
                }
            }),
            None => tab.add(&draft),
        }
        .map_err(|e| e.message())?;
        let label = tab
            .entries()
            .iter()
            .find(|e| e.line == line)
            .map(job_label)
            .unwrap_or_default();
        Ok(Change {
            base: self.base.clone(),
            new: tab.install_bytes(),
            allow_empty: false,
            verb: if self.line.is_some() {
                Verb::Edit
            } else {
                Verb::Add
            },
            label,
        })
    }
}

/// What stands under the schedule as it is typed.
pub fn preview(
    schedule: &str,
    cron_tz: Option<&str>,
    now: i64,
    zone: ZoneFn,
    dst: Dst,
) -> Vec<String> {
    if schedule.trim().is_empty() {
        return vec![t("예: 30 9 * * 1-5 · @daily", "e.g. 30 9 * * 1-5 · @daily").into()];
    }
    let schedule = match Schedule::parse(schedule) {
        Ok(s) => s,
        Err(e) => return vec![e.message()],
    };
    let mut lines = vec![schedule.describe()];
    if let Some(zone_name) = cron_tz {
        // the runs would be worked out in the wrong zone: none are shown
        lines.push(format!("CRON_TZ={zone_name}"));
    } else if schedule != Schedule::Reboot {
        let runs: Vec<String> = schedule
            .next_runs(now, 3, &zone, dst)
            .into_iter()
            .filter_map(zone)
            .map(|l| format_run(&l))
            .collect();
        lines.push(if runs.is_empty() {
            t("실행되는 날이 없음", "It never comes").into()
        } else {
            format!("{}: {}", t("다음", "next"), runs.join(", "))
        });
    }
    lines
}

/// What a `%` does to the command typed; `None` when there is no bare one.
fn stdin_note(command: &[u8]) -> Option<String> {
    let (before, after) = percent_raw_split(command);
    let after = after?;
    let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
    // Ubuntu's cron makes one backslash of two, cronie does not: what is run
    // is not claimed, only where it is split
    if command.windows(2).any(|w| w == br"\\") {
        let (before, after) = (text(before), text(after));
        return Some(crate::tr!(
            "%: 명령 '{before}', 표준 입력 '{after}' (적은 그대로. \\\\ 처리는 시스템마다 다름)",
            "%: command '{before}', input '{after}' (as written; what \\\\ becomes differs by system)"
        ));
    }
    let (shell, stdin) = percent_split(command);
    let shell = text(&shell);
    let stdin = text(&stdin?).replace('\n', "⏎");
    Some(crate::tr!(
        "%: 명령 '{shell}', 표준 입력 '{stdin}' (글자 %는 \\%)",
        "%: command '{shell}', input '{stdin}' (write \\% for a %)"
    ))
}

const WIDTH: u16 = 72;

/// A field as drawn: each character that must not reach the screen is one
/// visible cell, so the cursor stays where it is counted. The emoji joiner
/// (U+200D) is left to join.
fn visible(value: &str) -> String {
    value
        .chars()
        .map(|c| {
            if c != '\u{200d}' && crate::search_view::is_unsafe(c) {
                '\u{fffd}'
            } else {
                c
            }
        })
        .collect()
}

fn label(i: usize) -> &'static str {
    match i {
        SCHEDULE => t("일정", "Schedule"),
        COMMAND => t("명령", "Command"),
        _ => t("주석", "Comment"),
    }
}

pub fn render_form(frame: &mut Frame, form: &CronForm, pane: &CronPane, theme: &Theme) {
    let base = Style::default().fg(theme.dialog_fg).bg(theme.dialog_bg);
    let width = frame.area().width.min(WIDTH);
    let inside = usize::from(width).saturating_sub(2);
    let label_w = (0..FIELDS).map(|i| label(i).width()).max().unwrap_or(0);
    let room = inside.saturating_sub(label_w + 3);
    let note = |text: &str| -> Vec<Line<'static>> {
        crate::dialog::wrap_line(&sanitize(text), inside.saturating_sub(label_w + 3))
            .into_iter()
            .take(3)
            .map(|row| Line::from(format!("{}{row}", " ".repeat(label_w + 2))))
            .collect()
    };
    let field = |i: usize| -> Line<'static> {
        let pad = " ".repeat(label_w - label(i).width());
        let mut spans = vec![Span::raw(format!(" {}{pad} ", label(i)))];
        let value = visible(&form.values[i]);
        if i == form.field {
            let (before, under, after) = crate::server_form::window(&value, form.cursors[i], room);
            spans.extend([
                Span::raw(before),
                Span::styled(under, base.add_modifier(crate::dialog::CARET)),
                Span::raw(after),
            ]);
        } else {
            spans.push(Span::raw(crate::ui::tail_width(&value, room)));
        }
        Line::from(spans)
    };
    let dst = pane.clock().1;
    let mut lines = vec![field(SCHEDULE)];
    // where the field typed into is, to keep it in view
    let mut at = 0;
    let cron_tz = form.cron_tz.as_deref();
    for p in preview(
        &form.values[SCHEDULE],
        cron_tz,
        (pane.now)(),
        pane.zone,
        dst,
    ) {
        lines.extend(note(&p));
    }
    for i in 1..FIELDS {
        if i == form.field {
            at = lines.len();
        }
        lines.push(field(i));
        if i == COMMENT && form.comment_locked {
            lines.extend(note(t(
                "주석이 UTF-8이 아니라 hdir에서 고치지 않음",
                "The comment isn't UTF-8, so hdir won't edit it",
            )));
        }
        if i == COMMENT && form.comments_above > 0 {
            let n = form.comments_above;
            let text = if form.comment_line.is_some() {
                crate::tr!(
                    "위에 {n}줄 더 있음(그대로 둠)",
                    "{n} more line(s) above (kept)"
                )
            } else {
                crate::tr!(
                    "바로 위 주석 {n}줄은 이 칸에 넣지 않음(그대로 둠)",
                    "{n} comment line(s) above, not in this field (kept)"
                )
            };
            lines.extend(note(&text));
        }
        if i == COMMAND {
            if form.command_locked() {
                lines.extend(note(t(
                    "명령이 UTF-8이 아니라 hdir에서 고치지 않음",
                    "The command isn't UTF-8, so hdir won't edit it",
                )));
            }
            if let Some(text) = stdin_note(form.values[COMMAND].as_bytes()) {
                lines.extend(note(&text));
            }
        }
    }
    lines.push(Line::default());
    if let Some(anyway) = form.asking {
        if form.new_bare_percent() {
            lines.extend(note(t(
                "%부터는 표준 입력이 됩니다 (글자 %는 \\%). 저장할까요?",
                "From the % on it is standard input (write \\% for a %). Save?",
            )));
        }
        let removed = form.removed_comment();
        if let Some(line) = removed {
            lines.extend(note(t(
                "이 주석 줄을 삭제하고 저장할까요?",
                "Delete this comment line and save?",
            )));
            lines.extend(note(line));
            if let Some(next) = &form.next_comment {
                lines.extend(note(t(
                    "그러면 윗줄이 이 작업의 주석이 됩니다:",
                    "The line above it then becomes the job's comment:",
                )));
                lines.extend(note(next));
            }
        }
        let save = match removed {
            Some(_) => t("삭제하고 저장", "Delete and save"),
            None => t("그대로 저장", "Save anyway"),
        };
        let button = |text: &str, chosen: bool| {
            let style = if chosen {
                base.add_modifier(Modifier::REVERSED)
            } else {
                base
            };
            Span::styled(format!("[ {text} ]"), style)
        };
        lines.push(Line::from(vec![
            Span::raw(" ".repeat(label_w + 2)),
            button(t("취소", "Cancel"), !anyway),
            Span::raw("  "),
            button(save, anyway),
        ]));
        at = lines.len() - 1;
    } else if form.saving {
        lines.extend(note(t("저장 중…", "Saving…")));
    } else if let Some(e) = &form.error {
        lines.extend(note(e));
    }
    let height = (lines.len() + 2).min(usize::from(frame.area().height)) as u16;
    let area = crate::dialog::centered(frame.area(), width, height);
    crate::dialog::clear(frame, area);
    let title = if form.editing() {
        t("예약 작업 편집", "Edit job")
    } else {
        t("예약 작업 추가", "Add job")
    };
    let hint = t(
        "Enter 다음/저장 · Tab 전환 · Esc 취소",
        "Enter next/save · Tab switch · Esc cancel",
    );
    let style = crate::dialog::frame_style(theme);
    let edge =
        |text: &str| Span::styled(crate::ui::tail_width(&format!(" {text} "), inside), style);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(style)
        .title(edge(title))
        .title_bottom(edge(hint))
        .style(base);
    let shown = usize::from(height).saturating_sub(2);
    let skip = (at + 1).saturating_sub(shown.max(1));
    let text = Paragraph::new(lines)
        .block(block)
        .style(base)
        .scroll((skip as u16, 0));
    frame.render_widget(text, area);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cron_run::System;
    use crate::cron_run::fake::{Fake, out};
    use crate::cron_sys::{parse_system_crontab, parse_timers};
    use crate::i18n::{Lang, with_lang};
    use std::time::{Duration, Instant};

    const TAB: &str = "# 야간 백업\n30 2 * * * /bin/backup 'a b' \"한글\"\n\
#hdir-off# 0 9 * * 1-5 report\n@reboot agent\n5-1 * * * * odd\n";

    /// 2025-12-23 (Tuesday) 12:00 UTC.
    fn now() -> i64 {
        crate::clock::civil_to_unix(2025, 12, 23, 12, 0, 0)
    }

    fn utc(ts: i64) -> Option<LocalTime> {
        fixed_local(ts, 0)
    }

    fn km() -> Keymap {
        Keymap::preset("mdir").unwrap()
    }

    fn wait(p: &mut CronPane, what: &str, ok: impl Fn(&mut CronPane) -> bool) {
        let start = Instant::now();
        while !ok(p) {
            assert!(start.elapsed() < Duration::from_secs(30), "{what}");
            p.tick();
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn open(f: &Arc<Fake>, backups: Option<PathBuf>) -> CronPane {
        let mut p = CronPane::open(f.clone(), backups);
        p.now = now;
        p.zone = utc;
        wait(&mut p, "the list", |p| !p.loading());
        p
    }

    fn press(p: &mut CronPane, code: KeyCode) -> Outcome {
        p.key(KeyEvent::new(code, KeyModifiers::NONE), &km())
    }

    fn ch(p: &mut CronPane, c: char) -> Outcome {
        press(p, KeyCode::Char(c))
    }

    fn text_of(t: &ratatui::Terminal<ratatui::backend::TestBackend>) -> String {
        let buf = t.backend().buffer();
        let mut out = String::new();
        for y in 0..buf.area.height {
            let mut x = 0;
            while x < buf.area.width {
                let s = buf[(x, y)].symbol();
                out.push_str(s);
                x += s.width().max(1) as u16;
            }
            out.push('\n');
        }
        out
    }

    fn drawn(p: &mut CronPane, w: u16, h: u16) -> String {
        let theme = crate::theme::builtin("mdir").unwrap();
        let mut t = ratatui::Terminal::new(ratatui::backend::TestBackend::new(w, h)).unwrap();
        let hint = hint(usize::from(w).saturating_sub(3), Some('\\'));
        t.draw(|f| render(f, f.area(), p, &theme, &hint)).unwrap();
        text_of(&t)
    }

    fn form_drawn(form: &CronForm, p: &CronPane, w: u16, h: u16) -> String {
        let theme = crate::theme::builtin("mdir").unwrap();
        let mut t = ratatui::Terminal::new(ratatui::backend::TestBackend::new(w, h)).unwrap();
        t.draw(|f| render_form(f, form, p, &theme)).unwrap();
        text_of(&t)
    }

    fn typed(form: &mut CronForm, s: &str) {
        for c in s.chars() {
            form.key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        }
    }

    fn tab_key(form: &mut CronForm) {
        form.key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
    }

    fn form_of(out: Outcome) -> CronForm {
        match out {
            Outcome::Form(f) => *f,
            other => panic!("{other:?}"),
        }
    }

    fn finish(p: &mut CronPane, change: Change) -> Done {
        assert!(p.start_write(change));
        let start = Instant::now();
        loop {
            if let Some(d) = p.take_done() {
                wait(p, "the reload", |p| !p.loading());
                return d;
            }
            assert!(start.elapsed() < Duration::from_secs(30));
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn with_system(f: &Arc<Fake>) {
        f.state.lock().unwrap().system = System {
            jobs: parse_system_crontab("/etc/crontab", b"17 * * * * root run-parts hourly\n"),
            timers: parse_timers(
                b"Wed 2025-12-24 00:00:00 UTC 12h n/a n/a logrotate.timer logrotate.service\n",
            )
            .into_iter()
            .map(|t| (t, false))
            .collect(),
            notes: vec!["타이머 노트".into()],
            ..System::default()
        };
    }

    #[test]
    fn the_list_shows_words_next_run_command_state_and_the_read_only_parts() {
        let f = Fake::with(TAB);
        with_system(&f);
        let mut p = open(&f, None);
        let shown = drawn(&mut p, 110, 22);
        for want in [
            "예약 작업 · 이 컴퓨터 · 3",
            "켬",
            "매일 02:30",
            "12-24(수) 02:30",
            "/bin/backup 'a b' \"한글\"",
            "끔",
            "평일 09:00",
            "부팅할 때",
            "hdir가 읽을 수 없는 줄",
            "5-1 * * * * odd",
            "시스템 (읽기 전용)",
            "root",
            "매시 17분",
            "systemd 타이머 (읽기 전용)",
            "logrotate.timer",
            "12-24 00:00",
            "타이머 노트",
            "# 야간 백업",
            "30 2 * * *",
            "a 추가",
            "Esc 닫기",
        ] {
            assert!(shown.contains(want), "{want}\n{shown}");
        }
        let en = with_lang(Lang::En, || drawn(&mut open(&f, None), 110, 22));
        for want in [
            "Scheduled jobs · this computer",
            "daily 02:30",
            "off",
            "hdir can't read this line, but cron may run it",
            "System (read-only)",
        ] {
            assert!(en.contains(want), "{want}\n{en}");
        }
        // small screens do not panic
        for (w, h) in [(1, 1), (10, 3), (40, 8)] {
            drawn(&mut p, w, h);
        }
    }

    #[test]
    fn the_cursor_skips_headings_and_read_only_rows_refuse() {
        let f = Fake::with("1 * * * * a\n");
        with_system(&f);
        let mut p = open(&f, None);
        assert!(matches!(p.selected(), Some(Row::Job(_))));
        press(&mut p, KeyCode::Down);
        assert!(matches!(p.selected(), Some(Row::System(_))));
        for c in ['e', 't', 'd'] {
            let out = ch(&mut p, c);
            assert!(
                matches!(&out, Outcome::Notice(m) if m.contains("읽기 전용")),
                "{c}: {out:?}"
            );
        }
        press(&mut p, KeyCode::Down);
        assert!(matches!(p.selected(), Some(Row::Timer(..))));
        press(&mut p, KeyCode::Down);
        assert!(matches!(p.selected(), Some(Row::Timer(..))));
        press(&mut p, KeyCode::Home);
        assert!(matches!(p.selected(), Some(Row::Job(_))));
    }

    #[test]
    fn closing_full_screen_and_focus_keys() {
        let f = Fake::with("");
        let mut p = open(&f, None);
        ch(&mut p, 'f');
        assert!(p.full);
        assert!(matches!(press(&mut p, KeyCode::Esc), Outcome::Close));
        assert!(p.full, "Esc never changes the size");
        assert!(matches!(ch(&mut p, 'x'), Outcome::None));
        assert!(matches!(ch(&mut p, 'q'), Outcome::Close));
        assert!(matches!(press(&mut p, KeyCode::Tab), Outcome::None));
    }

    #[test]
    fn a_read_failure_is_shown_and_nothing_can_be_changed() {
        let f = Fake::with("1 * * * * a\n");
        let deny = "You (tester) are not allowed to use this program (crontab)\n";
        f.state.lock().unwrap().lists = vec![out(1, b"", deny), out(1, b"", deny)];
        let mut p = open(&f, None);
        let shown = drawn(&mut p, 120, 14);
        assert!(shown.contains("cron.allow / cron.deny"), "{shown}");
        assert!(!shown.contains("예약 작업이 없음"), "{shown}");
        assert!(matches!(ch(&mut p, 'a'), Outcome::Notice(m) if m.contains("cron.deny")));
        // r reads again
        ch(&mut p, 'r');
        wait(&mut p, "again", |p| !p.loading());
        assert!(matches!(p.selected(), Some(Row::Job(_))));
    }

    #[test]
    fn a_server_s_times_are_its_own() {
        let f = Fake::with("30 9 * * * a\n");
        {
            let mut s = f.state.lock().unwrap();
            s.host = Some("web".into());
            s.system.offset = Some(9 * 3600);
        }
        let mut p = open(&f, None);
        let shown = drawn(&mut p, 110, 12);
        // 12:00 UTC is 21:00 there: 09:30 comes tomorrow
        for want in ["web", "서버 시각(UTC+09:00)", "12-24(수) 09:30"] {
            assert!(shown.contains(want), "{want}\n{shown}");
        }
        f.state.lock().unwrap().system.offset = None;
        ch(&mut p, 'r');
        wait(&mut p, "again", |p| !p.loading());
        assert!(!drawn(&mut p, 110, 12).contains("12-24("));
        assert!(!f.calls().contains(&"install".to_string()));
    }

    #[test]
    fn an_unsupported_system_says_so_and_reads_nothing() {
        let f = Fake::with("1 * * * * a\n");
        f.state.lock().unwrap().unsupported =
            Some("Windows에서는 지원하지 않음 (예약 작업)".into());
        let mut p = CronPane::open(f.clone(), None);
        assert!(!p.loading() && f.calls().is_empty());
        assert!(drawn(&mut p, 80, 10).contains("Windows에서는 지원하지 않음"));
        assert!(matches!(ch(&mut p, 'a'), Outcome::Notice(m) if m.contains("Windows")));
    }

    #[test]
    fn toggling_writes_the_mark_and_says_the_name_not_the_command() {
        let f = Fake::with("# db\n1 * * * * mysqldump -pSECRET\n");
        let dir = tempfile::tempdir().unwrap();
        let mut p = open(&f, Some(dir.path().into()));
        let Outcome::Write(change) = ch(&mut p, 't') else {
            panic!("a write");
        };
        assert!(!format!("{change:?}").contains("SECRET"));
        let done = finish(&mut p, *change);
        assert_eq!(done.text(), "예약 작업 끔: 1 * * * *");
        assert_eq!(
            f.tab().unwrap(),
            "# db\n#hdir-off# 1 * * * * mysqldump -pSECRET\n"
        );
        let Outcome::Write(change) = press(&mut p, KeyCode::Char(' ')) else {
            panic!("a write");
        };
        assert_eq!(change.verb, Verb::On);
    }

    #[test]
    fn a_warning_of_a_good_install_is_in_the_status() {
        let f = Fake::with("1 * * * * a\n");
        f.state.lock().unwrap().warn = "Warning: Step size 90 higher".into();
        let dir = tempfile::tempdir().unwrap();
        let mut p = open(&f, Some(dir.path().into()));
        let Outcome::Write(change) = ch(&mut p, 't') else {
            panic!("a write");
        };
        let done = finish(&mut p, *change);
        assert!(
            done.text().contains("Warning: Step size 90"),
            "{}",
            done.text()
        );
    }

    #[test]
    fn deleting_asks_and_says_what_stays() {
        let f = Fake::with("# keep me\n1 * * * * a\n2 * * * * b\n");
        let dir = tempfile::tempdir().unwrap();
        let mut p = open(&f, Some(dir.path().into()));
        let Outcome::AskDelete(ask) = ch(&mut p, 'd') else {
            panic!("a question");
        };
        let text = ask.message.join("\n");
        assert!(
            text.contains("# keep me") && text.contains("함께 삭제"),
            "{text}"
        );
        assert!(!text.contains("비게"), "{text}");
        assert!(!ask.change.allow_empty);
        finish(&mut p, ask.change);
        assert_eq!(f.tab().unwrap(), "2 * * * * b\n");
    }

    #[test]
    fn only_the_last_job_may_empty_the_crontab() {
        let f = Fake::with("1 * * * * a\n");
        let dir = tempfile::tempdir().unwrap();
        let mut p = open(&f, Some(dir.path().into()));
        let Outcome::AskDelete(ask) = ch(&mut p, 'd') else {
            panic!("a question");
        };
        assert!(ask.change.allow_empty);
        assert!(ask.message.join("\n").contains("crontab이 비게 됨"));
        // the same bytes without that leave are refused
        let refused = finish(
            &mut p,
            Change {
                allow_empty: false,
                ..ask.change.clone()
            },
        );
        assert!(refused.text().contains("빈 내용"), "{}", refused.text());
        assert_eq!(f.tab().unwrap(), "1 * * * * a\n");
        finish(&mut p, ask.change);
        assert_eq!(f.tab().unwrap(), "");
    }

    #[test]
    fn a_change_made_underneath_is_refused_even_after_a_reload() {
        let f = Fake::with("1 * * * * a\n");
        let dir = tempfile::tempdir().unwrap();
        let mut p = open(&f, Some(dir.path().into()));
        let mut form = form_of(ch(&mut p, 'e'));
        tab_key(&mut form);
        typed(&mut form, " more");
        // someone else adds a line, and the pane reads it
        f.state.lock().unwrap().tab = Some(b"0 * * * * new\n1 * * * * a\n".to_vec());
        ch(&mut p, 'r');
        wait(&mut p, "again", |p| !p.loading());
        let done = finish(&mut p, form.change().unwrap());
        assert!(done.text().contains("바뀜"), "{}", done.text());
        assert_eq!(f.tab().unwrap(), "0 * * * * new\n1 * * * * a\n");
    }

    #[test]
    fn the_form_previews_words_and_three_runs_or_says_why_not() {
        let f = Fake::with("");
        let p = open(&f, None);
        let mut form = CronForm::add(Read::Empty);
        assert!(form_drawn(&form, &p, 90, 20).contains("30 9 * * 1-5"));
        typed(&mut form, "30 9 * * 1-5");
        let shown = form_drawn(&form, &p, 90, 20);
        for want in [
            "예약 작업 추가",
            "평일 09:30",
            "12-24(수) 09:30",
            "12-25(목) 09:30",
            "12-26(금) 09:30",
            "명령",
            "주석",
        ] {
            assert!(shown.contains(want), "{want}\n{shown}");
        }
        typed(&mut form, " x");
        let shown = form_drawn(&form, &p, 90, 20);
        assert!(shown.contains("필드는 5개"), "{shown}");
        for (w, h) in [(1, 1), (20, 4), (40, 6)] {
            form_drawn(&form, &p, w, h);
        }
    }

    #[test]
    fn the_form_shows_what_a_percent_does_and_saves_what_was_typed() {
        let f = Fake::with("A=1\n");
        let dir = tempfile::tempdir().unwrap();
        let mut p = open(&f, Some(dir.path().into()));
        let mut form = form_of(ch(&mut p, 'a'));
        typed(&mut form, "@daily");
        tab_key(&mut form);
        typed(&mut form, "date +%F");
        assert!(form_drawn(&form, &p, 90, 20).contains("표준 입력 'F'"));
        for _ in 0..2 {
            form.key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));
        }
        typed(&mut form, "\\%F '한글'");
        assert_eq!(
            form.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            FormEvent::None,
            "Enter goes to the comment first"
        );
        typed(&mut form, "날짜");
        assert_eq!(
            form.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            FormEvent::Save
        );
        let change = form.change().unwrap();
        assert_eq!(change.label, "@daily");
        finish(&mut p, change);
        assert_eq!(f.tab().unwrap(), "A=1\n# 날짜\n@daily date +\\%F '한글'\n");
    }

    #[test]
    fn editing_has_a_prefilled_comment_field_and_keeps_untouched_bytes() {
        let f = Fake::with("");
        f.state.lock().unwrap().tab = Some(b"# n\n1 * * * * echo \xff\n".to_vec());
        let mut p = open(&f, None);
        let mut form = form_of(press(&mut p, KeyCode::Enter));
        assert!(form.editing());
        let shown = form_drawn(&form, &p, 90, 20);
        assert!(
            shown.contains("예약 작업 편집") && shown.contains("주석"),
            "{shown}"
        );
        assert_eq!(form.value(2), "n");
        form.key(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE));
        form.key(KeyEvent::new(KeyCode::Delete, KeyModifiers::NONE));
        typed(&mut form, "2");
        assert_eq!(form.change().unwrap().new, b"# n\n2 * * * * echo \xff\n");
        form.key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
        assert_eq!(form.field, 2, "three fields");
    }

    /// Open the form on the selected job and put `comment` in its field.
    fn recomment(p: &mut CronPane, comment: &str) -> CronForm {
        let mut form = form_of(ch(p, 'e'));
        tab_key(&mut form);
        tab_key(&mut form);
        for _ in 0..form.value(2).chars().count() {
            form.key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));
        }
        typed(&mut form, comment);
        form
    }

    #[test]
    fn removing_a_comment_says_which_line_takes_its_place() {
        for (above, next) in [
            ("# older note", true),
            ("# 0 * * * * old job", false),
            ("# m h  dom mon dow   command", false),
            ("", false),
        ] {
            let f = Fake::with(&format!("{above}\n# nightly\n1 * * * * a\n"));
            let p = &mut open(&f, None);
            let mut form = recomment(p, "");
            form.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
            for (lang, words) in [
                (Lang::Ko, "이 작업의 주석이 됩니다"),
                (Lang::En, "becomes the job's comment"),
            ] {
                let shown = with_lang(lang, || form_drawn(&form, p, 90, 24));
                assert_eq!(shown.contains(words), next, "{above:?}: {shown}");
                if next {
                    assert!(shown.contains("# older note"), "{shown}");
                }
            }
        }
    }

    #[test]
    fn a_comment_line_the_field_leaves_out_is_counted_and_kept() {
        let f = Fake::with("# 1~5 * * * * old\n1 * * * * a\n");
        let p = &mut open(&f, None);
        let mut form = recomment(p, "new");
        assert_eq!(form.comments_above, 1);
        let shown = with_lang(Lang::En, || form_drawn(&form, p, 90, 24));
        assert!(shown.contains("not in this field (kept)"), "{shown}");
        assert_eq!(
            form.change().unwrap().new,
            b"# 1~5 * * * * old\n# new\n1 * * * * a\n"
        );
        // emptied again: there was no comment, so the old line stays
        for _ in 0..3 {
            form.key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));
        }
        assert_eq!(
            form.change().unwrap().new,
            b"# 1~5 * * * * old\n1 * * * * a\n"
        );
    }

    #[test]
    fn editing_adds_changes_and_removes_the_comment() {
        let start = "A=1\n1 * * * * date +\\%F '한글 파일'%in\n2 * * * * b\n";
        let f = Fake::with(start);
        let dir = tempfile::tempdir().unwrap();
        let mut p = open(&f, Some(dir.path().into()));
        let job = "1 * * * * date +\\%F '한글 파일'%in\n2 * * * * b\n";
        for (typed, want) in [
            ("날짜", format!("A=1\n# 날짜\n{job}")),
            ("it's \"new\"", format!("A=1\n# it's \"new\"\n{job}")),
            ("", format!("A=1\n{job}")),
        ] {
            let form = recomment(&mut p, typed);
            let change = form.change().unwrap();
            assert_eq!(change.label, "1 * * * *", "{typed}");
            let done = finish(&mut p, change);
            assert!(done.result.is_ok(), "{done:?}");
            assert_eq!(f.tab().unwrap(), want, "{typed}");
        }
        // the usual install path: the old text is backed up
        let kept: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| std::fs::read_to_string(e.unwrap().path()).unwrap())
            .collect();
        assert!(kept.iter().any(|k| k == start), "{kept:?}");
    }

    #[test]
    fn schedule_and_comment_save_together_and_name_the_new_schedule() {
        let f = Fake::with("1 * * * * a\n");
        let mut p = open(&f, None);
        let mut form = recomment(&mut p, "both");
        tab_key(&mut form);
        form.key(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE));
        form.key(KeyEvent::new(KeyCode::Delete, KeyModifiers::NONE));
        typed(&mut form, "5");
        let change = form.change().unwrap();
        assert_eq!(change.label, "5 * * * *");
        assert_eq!(change.new, b"# both\n5 * * * * a\n");
    }

    #[test]
    fn a_commented_out_job_above_stays_and_is_not_offered_as_the_comment() {
        let f = Fake::with("# 0 * * * * cmd SECRET\n1 * * * * a\n");
        let dir = tempfile::tempdir().unwrap();
        let mut p = open(&f, Some(dir.path().into()));
        assert_eq!(form_of(ch(&mut p, 'e')).value(2), "");
        assert!(!drawn(&mut p, 110, 16).contains("# 0 * * * *"));
        let form = recomment(&mut p, "new");
        finish(&mut p, form.change().unwrap());
        assert_eq!(
            f.tab().unwrap(),
            "# 0 * * * * cmd SECRET\n# new\n1 * * * * a\n"
        );
        assert_eq!(p.rows().len(), 1);
    }

    #[test]
    fn a_multi_line_comment_is_refused() {
        let f = Fake::with("# old\n1 * * * * a\n");
        let mut p = open(&f, None);
        let form = recomment(&mut p, "a\n* * * * * evil");
        let why = form.change().unwrap_err();
        assert!(why.contains("한 줄"), "{why}");
    }

    #[test]
    fn the_forms_say_why_a_comment_that_reads_as_a_job_is_refused() {
        let f = Fake::with("# old\n1 * * * * a\n");
        let mut p = open(&f, None);
        let mut add = form_of(ch(&mut p, 'a'));
        typed(&mut add, "@daily");
        tab_key(&mut add);
        typed(&mut add, "run");
        tab_key(&mut add);
        typed(&mut add, "0 * * * * rm x");
        let edit = recomment(&mut p, "A=1");
        for form in [&add, &edit] {
            let why = form.change().unwrap_err();
            assert!(why.contains("꺼 둔 작업(또는 설정)으로 읽힘"), "{why}");
            let en = with_lang(Lang::En, || form.change().unwrap_err());
            assert!(en.contains("reads as a disabled job"), "{en}");
        }
    }

    fn enter(form: &mut CronForm) -> FormEvent {
        form.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
    }

    #[test]
    fn the_form_says_how_many_comment_lines_above_are_kept() {
        let f = Fake::with(
            "# one\n# two\n# near\n1 * * * * a\n\n# alone\n2 * * * * b\n# x\n# A=1\n3 * * * * c\n",
        );
        let mut p = open(&f, None);
        let form = form_of(ch(&mut p, 'e'));
        let shown = form_drawn(&form, &p, 90, 24);
        assert!(shown.contains("위에 2줄 더 있음(그대로 둠)"), "{shown}");
        let en = with_lang(Lang::En, || form_drawn(&form, &p, 90, 24));
        assert!(en.contains("2 more line(s) above (kept)"), "{en}");
        // a lone comment, and a line that is not the job's comment
        for _ in 0..2 {
            press(&mut p, KeyCode::Down);
            let form = form_of(ch(&mut p, 'e'));
            let shown = form_drawn(&form, &p, 90, 24);
            assert!(!shown.contains("줄 더 있음"), "{shown}");
        }
    }

    #[test]
    fn emptying_a_comment_shows_the_line_and_asks_before_deleting_it() {
        let f = Fake::with("# above\n##  백업 원문\n1 * * * * a\n");
        let mut p = open(&f, None);
        let mut form = recomment(&mut p, "");
        assert_eq!(enter(&mut form), FormEvent::None);
        let shown = form_drawn(&form, &p, 90, 24);
        for want in ["##  백업 원문", "삭제하고 저장", "취소"] {
            assert!(shown.contains(want), "{want}\n{shown}");
        }
        let en = with_lang(Lang::En, || form_drawn(&form, &p, 90, 24));
        assert!(en.contains("Delete and save"), "{en}");
        // a bare Enter cancels
        assert_eq!(enter(&mut form), FormEvent::None);
        assert!(!form_drawn(&form, &p, 90, 24).contains("삭제하고 저장"));
        assert_eq!(enter(&mut form), FormEvent::None);
        form.key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
        assert_eq!(enter(&mut form), FormEvent::Save);
        assert_eq!(form.change().unwrap().new, b"# above\n1 * * * * a\n");
    }

    #[test]
    fn only_removing_a_comment_asks() {
        let f = Fake::with("# old\n1 * * * * a\n2 * * * * b\n");
        let mut p = open(&f, None);
        for typed in ["old", "new"] {
            assert_eq!(enter(&mut recomment(&mut p, typed)), FormEvent::Save);
        }
        // there was none to remove
        press(&mut p, KeyCode::Down);
        assert_eq!(enter(&mut recomment(&mut p, "")), FormEvent::Save);
    }

    #[test]
    fn a_new_percent_and_a_removed_comment_are_asked_in_one_question() {
        let f = Fake::with("# old\n1 * * * * a\n");
        let mut p = open(&f, None);
        let mut form = recomment(&mut p, "");
        form.key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
        typed(&mut form, " %F");
        tab_key(&mut form);
        assert_eq!(enter(&mut form), FormEvent::None);
        let shown = form_drawn(&form, &p, 90, 24);
        for want in ["표준 입력이 됩니다", "# old", "삭제하고 저장"] {
            assert!(shown.contains(want), "{want}\n{shown}");
        }
    }

    #[test]
    fn the_form_draws_control_characters_as_one_visible_cell_each() {
        let f = Fake::with("# a\x1b[2J\u{202e}b\n1 * * * * echo \x1b[31m\tx\n");
        let mut p = open(&f, None);
        let mut form = form_of(ch(&mut p, 'e'));
        let raw = form.value(1).to_string();
        // cut at its tail when not typed into, windowed when it is
        for _ in 0..3 {
            let shown = form_drawn(&form, &p, 90, 24);
            for want in ["a\u{fffd}[2J\u{fffd}b", "echo \u{fffd}[31m\u{fffd}x"] {
                assert!(shown.contains(want), "{want}\n{shown}");
            }
            tab_key(&mut form);
        }
        // only what is drawn changes
        assert_eq!(form.value(1), raw);
    }

    #[test]
    fn a_comment_that_is_not_utf8_is_read_only() {
        let f = Fake::with("");
        let text = b"# \xff\n1 * * * * a\n";
        f.state.lock().unwrap().tab = Some(text.to_vec());
        let mut p = open(&f, None);
        let form = recomment(&mut p, "zz");
        assert_eq!(form.value(2), "\u{fffd}");
        assert!(form_drawn(&form, &p, 90, 20).contains("주석이 UTF-8이 아니라"));
        assert_eq!(form.change().unwrap().new, text);
    }

    /// The list's line with `what`, not the detail lines under it.
    fn row_with(shown: &str, what: &str) -> String {
        shown
            .lines()
            .take_while(|l| !l.starts_with("│──"))
            .find(|l| l.contains(what))
            .unwrap_or_else(|| panic!("{what}\n{shown}"))
            .to_string()
    }

    const COMMENTED: &str = "# 첫째\n1 * * * * a\n# 야간 백업\n\
30 2 * * * /usr/local/bin/backup --all --compress --destination '/mnt/백업 디스크/매우 긴 경로'\n\
3 * * * * plain\n";

    #[test]
    fn the_list_shows_comments_at_80_110_and_200_columns() {
        let f = Fake::with(COMMENTED);
        f.state.lock().unwrap().system = System {
            jobs: parse_system_crontab(
                "/etc/crontab",
                "# 시스템 주석\n17 * * * * root hourly\n".as_bytes(),
            ),
            ..System::default()
        };
        let mut p = open(&f, None);
        for w in [80, 110, 200] {
            let shown = drawn(&mut p, w, 16);
            // under the cursor and not
            assert!(row_with(&shown, "12:01 a").contains("# 첫째"), "{shown}");
            assert!(
                row_with(&shown, "/usr/local").contains("# 야간 백업"),
                "{shown}"
            );
            assert!(
                row_with(&shown, "hourly").contains("# 시스템 주석"),
                "{shown}"
            );
            assert!(!row_with(&shown, "plain").contains('#'), "{shown}");
            assert!(
                shown.lines().all(|l| l.width() == usize::from(w)),
                "{shown}"
            );
        }
        // the long command is what is cut
        assert!(row_with(&drawn(&mut p, 80, 16), "/usr/local").contains('…'));
        // half of an 80-column terminal still has both, each cut
        let shown = drawn(&mut p, 40, 16);
        let row = row_with(&shown, "/usr");
        assert!(row.contains("# 야"), "{shown}");
    }

    #[test]
    fn a_comment_is_dim_in_the_list_but_not_under_the_cursor() {
        let theme = crate::theme::builtin("mdir").unwrap();
        let f = Fake::with("# one\n1 * * * * a\n# two\n2 * * * * b\n");
        let mut p = open(&f, None);
        let mut t = ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 12)).unwrap();
        t.draw(|fr| render(fr, fr.area(), &mut p, &theme, ""))
            .unwrap();
        let buf = t.backend().buffer();
        let hash = |y: u16| {
            let x = (0..80).find(|&x| buf[(x, y)].symbol() == "#");
            buf[(x.expect("a comment"), y)].fg
        };
        // the border, the heading, then the jobs
        assert_eq!(hash(2), theme.cursor_fg);
        assert_eq!(hash(3), theme.hidden);
    }

    #[test]
    fn a_comment_s_control_characters_are_not_drawn() {
        let f = Fake::with("# a\x1b[2Jb\tc\n1 * * * * run\n2 * * * * other\n");
        let mut p = open(&f, None);
        press(&mut p, KeyCode::Down);
        let row = row_with(&drawn(&mut p, 110, 12), "run");
        assert!(row.contains("# a?[2Jb  c"), "{row:?}");
    }

    #[test]
    fn a_refused_draft_says_why_and_keeps_the_form() {
        let mut form = CronForm::add(Read::Empty);
        typed(&mut form, "99 * * * *");
        let why = form.change().unwrap_err();
        assert!(why.contains("범위를 벗어남"), "{why}");
        assert_eq!(form.value(0), "99 * * * *");
    }

    #[test]
    fn a_thread_that_cannot_start_is_a_failed_write_not_a_panic() {
        let f = Fake::with("1 * * * * a\n");
        let mut p = open(&f, None);
        p.spawn = |_| Err(std::io::Error::other("no more threads"));
        let Outcome::Write(change) = ch(&mut p, 't') else {
            panic!("a write");
        };
        let done = finish(&mut p, *change);
        assert!(done.text().contains("no more threads"), "{}", done.text());
        assert!(!f.calls().contains(&"install".to_string()));
    }

    #[test]
    fn debug_shows_no_command_and_no_raw_line() {
        let f = Fake::with("1 * * * * mysql -pSECRET\n1~5 * * * * curl SECRET\n");
        let mut p = open(&f, None);
        assert!(
            !format!("{:?}", p.rows()).contains("SECRET"),
            "{:?}",
            p.rows()
        );
        for c in ['d', 't', 'e'] {
            let out = ch(&mut p, c);
            let shown = format!("{out:?}");
            assert!(!shown.contains("SECRET"), "{shown}");
            if let Outcome::AskDelete(ask) = &out {
                assert!(!format!("{ask:?}").contains("SECRET"));
            }
        }
    }

    #[test]
    fn a_job_with_its_own_time_zone_gets_no_next_runs_in_the_form() {
        let f = Fake::with("CRON_TZ=Asia/Seoul\n30 9 * * * a\n");
        let mut p = open(&f, None);
        for key in ['e', 'a'] {
            let mut form = form_of(ch(&mut p, key));
            if key == 'a' {
                typed(&mut form, "30 9 * * *");
            }
            let shown = form_drawn(&form, &p, 90, 20);
            assert!(
                shown.contains("CRON_TZ=Asia/Seoul") && !shown.contains("12-24"),
                "{key}: {shown}"
            );
        }
    }

    #[test]
    fn a_system_job_with_a_time_zone_shows_it_instead_of_a_time() {
        let f = Fake::with("");
        f.state.lock().unwrap().system = System {
            jobs: parse_system_crontab(
                "/etc/cron.d/a",
                b"CRON_TZ=Asia/Seoul\n17 * * * * root run\n",
            ),
            ..System::default()
        };
        let mut p = open(&f, None);
        let shown = drawn(&mut p, 110, 16);
        assert!(
            shown.contains("CRON_TZ") && !shown.contains("12:17"),
            "{shown}"
        );
        assert!(shown.contains("Asia/Seoul"), "{shown}");
    }

    #[test]
    fn a_job_added_below_a_commented_out_one_is_named_by_its_schedule() {
        let f = Fake::with("# 0 1 * * * mysqldump -pSECRET\n");
        let dir = tempfile::tempdir().unwrap();
        let mut p = open(&f, Some(dir.path().into()));
        let mut form = form_of(ch(&mut p, 'a'));
        typed(&mut form, "@daily");
        tab_key(&mut form);
        typed(&mut form, "run");
        let change = form.change().unwrap();
        assert_eq!(change.label, "@daily");
        let done = finish(&mut p, change);
        assert!(!done.text().contains("SECRET"), "{}", done.text());
    }

    #[test]
    fn a_double_backslash_is_shown_as_written_not_as_one_system_runs_it() {
        let f = Fake::with("");
        let p = open(&f, None);
        let note = |command: &str| {
            let mut form = CronForm::add(Read::Empty);
            typed(&mut form, "@daily");
            tab_key(&mut form);
            typed(&mut form, command);
            form_drawn(&form, &p, 100, 24)
        };
        let shown = note(r"a\\\%b%in");
        assert!(shown.contains("시스템마다"), "{shown}");
        // as written: neither `a\%b` nor `a\\%b` is claimed to run
        assert!(shown.contains(r"명령 'a\\\%b'"), "{shown}");
        assert!(shown.contains("표준 입력 'in'"), "{shown}");
        let shown = note(r"a\%b%x%y");
        assert!(!shown.contains("시스템마다"), "{shown}");
        assert!(shown.contains("명령 'a%b', 표준 입력 'x⏎y'"), "{shown}");
        let en = with_lang(Lang::En, || note(r"a\\%b"));
        assert!(en.contains("differs by system"), "{en}");
    }

    #[test]
    fn saving_writes_the_commands_own_bytes() {
        let line: &[u8] = b"1 * * * * a\\\\%b\\%c%d\n";
        let f = Fake::with("");
        f.state.lock().unwrap().tab = Some(line.to_vec());
        let dir = tempfile::tempdir().unwrap();
        let mut p = open(&f, Some(dir.path().into()));
        // only the schedule changes
        let mut form = form_of(ch(&mut p, 'e'));
        form.key(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE));
        form.key(KeyEvent::new(KeyCode::Delete, KeyModifiers::NONE));
        typed(&mut form, "5");
        finish(&mut p, form.change().unwrap());
        let edited: &[u8] = b"5 * * * * a\\\\%b\\%c%d\n";
        assert_eq!(f.state.lock().unwrap().tab.as_deref(), Some(edited));
        for _ in 0..2 {
            let Outcome::Write(change) = ch(&mut p, 't') else {
                panic!("a write");
            };
            finish(&mut p, *change);
        }
        assert_eq!(f.state.lock().unwrap().tab.as_deref(), Some(edited));
        // and a new one is written as typed
        let mut form = form_of(ch(&mut p, 'a'));
        typed(&mut form, "@daily");
        tab_key(&mut form);
        typed(&mut form, r"x\\\%y%z");
        finish(&mut p, form.change().unwrap());
        let tab = f.tab().unwrap();
        assert!(tab.ends_with("@daily x\\\\\\%y%z\n"), "{tab}");
    }

    const RAW: &[u8] = b"# n\n1 * * * * echo \xff\xfe 'x'\n2 * * * * b\n";

    fn raw_pane(dir: &std::path::Path) -> (Arc<Fake>, CronPane) {
        let f = Fake::with("");
        f.state.lock().unwrap().tab = Some(RAW.to_vec());
        let p = open(&f, Some(dir.into()));
        (f, p)
    }

    fn bytes(f: &Fake) -> Vec<u8> {
        f.state.lock().unwrap().tab.clone().unwrap()
    }

    #[test]
    fn a_command_that_is_not_utf8_cannot_be_edited() {
        let dir = tempfile::tempdir().unwrap();
        let (f, mut p) = raw_pane(dir.path());
        let mut form = form_of(ch(&mut p, 'e'));
        tab_key(&mut form);
        let before = form.value(1).to_string();
        typed(&mut form, "zz");
        for code in [KeyCode::Backspace, KeyCode::Home, KeyCode::Delete] {
            form.key(KeyEvent::new(code, KeyModifiers::NONE));
        }
        // the cursor still moves, inside the text
        form.key(KeyEvent::new(KeyCode::End, KeyModifiers::NONE));
        assert_eq!(form.value(1), before);
        // only the schedule changes
        tab_key(&mut form);
        tab_key(&mut form);
        form.key(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE));
        form.key(KeyEvent::new(KeyCode::Delete, KeyModifiers::NONE));
        typed(&mut form, "5");
        finish(&mut p, form.change().unwrap());
        assert_eq!(
            bytes(&f),
            b"# n\n5 * * * * echo \xff\xfe 'x'\n2 * * * * b\n"
        );
    }

    #[test]
    fn the_form_says_why_the_command_is_read_only() {
        let dir = tempfile::tempdir().unwrap();
        let (_f, mut p) = raw_pane(dir.path());
        let form = form_of(ch(&mut p, 'e'));
        let ko = form_drawn(&form, &p, 90, 20);
        assert!(ko.contains("UTF-8이 아니라"), "{ko}");
        let en = with_lang(Lang::En, || form_drawn(&form, &p, 90, 20));
        assert!(en.contains("isn't UTF-8"), "{en}");
        // another job has no such note, and its command takes typing
        press(&mut p, KeyCode::Down);
        let mut form = form_of(ch(&mut p, 'e'));
        assert!(!form_drawn(&form, &p, 90, 20).contains("UTF-8"));
        tab_key(&mut form);
        typed(&mut form, "c");
        assert_eq!(form.value(1), "bc");
    }

    #[test]
    fn switching_and_deleting_keep_bytes_that_are_not_utf8() {
        let dir = tempfile::tempdir().unwrap();
        let (f, mut p) = raw_pane(dir.path());
        let Outcome::Write(change) = ch(&mut p, 't') else {
            panic!("a write");
        };
        finish(&mut p, *change);
        assert_eq!(
            bytes(&f),
            b"# n\n#hdir-off# 1 * * * * echo \xff\xfe 'x'\n2 * * * * b\n"
        );
        let Outcome::Write(change) = ch(&mut p, 't') else {
            panic!("a write");
        };
        finish(&mut p, *change);
        assert_eq!(bytes(&f), RAW);
        // deleting the other job, then this one
        press(&mut p, KeyCode::Down);
        let Outcome::AskDelete(ask) = ch(&mut p, 'd') else {
            panic!("a question");
        };
        finish(&mut p, ask.change);
        assert_eq!(bytes(&f), b"# n\n1 * * * * echo \xff\xfe 'x'\n");
        let Outcome::AskDelete(ask) = ch(&mut p, 'd') else {
            panic!("a question");
        };
        finish(&mut p, ask.change);
        // the comment that named it went with it
        assert_eq!(bytes(&f), b"");
    }

    #[test]
    fn a_crontab_with_cr_or_nul_is_shown_and_left_alone() {
        for (text, word) in [
            ("1 * * * * a\r\n2 * * * * b\r\n", "Windows"),
            ("1 * * * * a\\r\n", "Windows"),
            ("1 * * * * a\0\n", "NUL"),
        ] {
            let f = Fake::with(text);
            let mut p = open(&f, None);
            let shown = drawn(&mut p, 120, 16);
            assert!(
                shown.contains(word) && shown.contains("crontab -e"),
                "{shown}"
            );
            assert!(matches!(p.selected(), Some(Row::Job(_))), "still listed");
            for c in ['a', 'e', 't', 'd'] {
                let out = ch(&mut p, c);
                assert!(
                    matches!(&out, Outcome::Notice(m) if m.contains(word)),
                    "{c}: {out:?}"
                );
            }
        }
    }

    #[test]
    fn the_title_says_whose_crontab_and_marks_root() {
        let theme = crate::theme::builtin("mdir").unwrap();
        for (name, root) in [("choi", false), ("root", true)] {
            let f = Fake::with("");
            f.state.lock().unwrap().system.user = Some(crate::cron_run::User {
                name: name.into(),
                root,
            });
            let mut p = open(&f, None);
            let mut t = ratatui::Terminal::new(ratatui::backend::TestBackend::new(60, 8)).unwrap();
            t.draw(|fr| render(fr, fr.area(), &mut p, &theme, ""))
                .unwrap();
            let top = text_of(&t).lines().next().unwrap().to_string();
            assert!(top.contains(name), "{top}");
            let buf = t.backend().buffer();
            let warned = (0..60).any(|x| buf[(x, 0)].bg == theme.danger_bg);
            assert_eq!(warned, root, "{top}");
        }
    }

    #[test]
    fn a_write_thread_that_ends_without_a_word_is_a_failure_and_a_reload() {
        let f = Fake::with("1 * * * * a\n");
        let mut p = open(&f, None);
        p.spawn = |work| {
            drop(work);
            Ok(())
        };
        let Outcome::Write(change) = ch(&mut p, 't') else {
            panic!("a write");
        };
        let before = f.calls().len();
        let done = finish(&mut p, *change);
        assert!(done.result.is_err(), "{done:?}");
        assert!(done.text().contains("중단"), "{}", done.text());
        assert!(!p.busy() && f.calls().len() > before);
    }

    #[test]
    fn an_unescaped_percent_is_asked_about_and_cancel_is_the_default() {
        let f = Fake::with("");
        let p = open(&f, None);
        let mut form = CronForm::add(Read::Empty);
        typed(&mut form, "@daily");
        tab_key(&mut form);
        typed(&mut form, "date +%F");
        tab_key(&mut form);
        let key = |form: &mut CronForm, c| form.key(KeyEvent::new(c, KeyModifiers::NONE));
        assert_eq!(key(&mut form, KeyCode::Enter), FormEvent::None);
        let shown = form_drawn(&form, &p, 90, 24);
        assert!(
            shown.contains("그대로 저장") && shown.contains("취소"),
            "{shown}"
        );
        // a bare Enter cancels, and the text is as it was
        assert_eq!(key(&mut form, KeyCode::Enter), FormEvent::None);
        assert!(!form_drawn(&form, &p, 90, 24).contains("그대로 저장"));
        assert_eq!(form.value(1), "date +%F");
        // Esc answers the question, not the form
        key(&mut form, KeyCode::Enter);
        assert_eq!(key(&mut form, KeyCode::Esc), FormEvent::None);
        key(&mut form, KeyCode::Enter);
        key(&mut form, KeyCode::Right);
        assert_eq!(key(&mut form, KeyCode::Enter), FormEvent::Save);
    }

    #[test]
    fn no_question_for_an_escaped_percent_or_an_untouched_command() {
        let f = Fake::with("1 * * * * mail x%hi\n");
        let mut p = open(&f, None);
        let mut form = form_of(ch(&mut p, 'e'));
        tab_key(&mut form);
        tab_key(&mut form);
        let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(form.key(enter), FormEvent::Save);
        let mut form = CronForm::add(Read::Empty);
        typed(&mut form, "@daily");
        tab_key(&mut form);
        typed(&mut form, r"date +\%F");
        tab_key(&mut form);
        assert_eq!(form.key(enter), FormEvent::Save);
    }
}
