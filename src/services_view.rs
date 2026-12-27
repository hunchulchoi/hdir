//! The Services pane (HDIR-198): the units [`crate::services_run::Lister`]
//! collects, the filter, the sort, the scope (system or user units), the
//! cursor, the keys that ask for an action, and the drawing. The pane never
//! runs systemctl on the UI thread: the list comes from a worker, and an
//! action runs on one (one at a time).

use crate::spots;
use std::cmp::Ordering;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::{Block, Borders, Paragraph};

use crate::compare_view::sanitize;
use crate::i18n::t;
use crate::keymap::{Action, Context, Keymap};
use crate::leader::{Cmd, Leader};
use crate::ports_view::is_cursor_action;
use crate::services::{Active, Op, Scope, Unit};
use crate::services_run::{Answer, ListResult, Lister, Transport, run_op};
use crate::theme::Theme;
use crate::ui::fit_width;

/// What the rows are ordered by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortKey {
    /// Failed first, then the running ones, then the stopped; by name inside
    /// a state.
    State,
    Name,
    /// The sub state (`dead`, `exited`, `running`), then the name.
    Sub,
}

/// What a key asks of the app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    None,
    Close,
    /// A message for the status line.
    Notice(String),
    /// Follow the journal of this unit.
    Logs {
        unit: String,
        scope: Scope,
    },
    /// Ask before doing `op` (the app asks, then calls `start_op`).
    Ask {
        op: Op,
        scope: Scope,
        unit: String,
        description: String,
    },
}

/// What the worker of an action answers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reply {
    pub op: Op,
    pub scope: Scope,
    pub unit: String,
    pub result: Result<Answer, String>,
}

pub struct ServicesPane {
    /// The log of a row, followed inside the window; `None`: the list.
    pub log: Option<crate::follow_view::FollowPane>,
    /// What that log is of, to follow it again once it has ended.
    pub log_of: Option<(Scope, String)>,
    transport: Arc<dyn Transport>,
    lister: Lister,
    /// Counts the list workers still alive: the window holds a clone of its
    /// own for those it starts later, so it is dropped before the count is
    /// read.
    readers: Arc<()>,
    /// The list is of this scope (what a refresh and an action are about).
    scope: Scope,
    every: Duration,
    reply_tx: Sender<Reply>,
    reply_rx: Receiver<Reply>,
    rows: Vec<Unit>,
    /// Indexes into `rows` that pass the filter, in the order shown.
    order: Vec<usize>,
    cursor: usize,
    top: usize,
    /// Rows the last drawing showed (what PageUp / PageDown move by).
    page: usize,
    filter: String,
    /// Keys go into the filter.
    typing: bool,
    sort: SortKey,
    reverse: bool,
    /// The lines of output that were no unit.
    notes: Vec<String>,
    error: Option<String>,
    /// No answer yet (since the start, or since `r`).
    loading: bool,
    /// An action runs on a worker; one at a time.
    op_pending: bool,
    /// The list is asked again once the terminal job (a `sudo`) is over.
    pub refresh_after_terminal: bool,
    /// The pane is out of sight (the journal has its place).
    paused: bool,
    /// Full screen asked for (a narrow window shows it full anyway).
    pub full: bool,
}

impl ServicesPane {
    /// Ask systemctl every [`crate::services_run::LIST_EVERY`].
    pub fn open(t: Arc<dyn Transport>, scope: Scope) -> Self {
        Self::open_every(t, scope, crate::services_run::LIST_EVERY)
    }

    pub fn open_every(t: Arc<dyn Transport>, scope: Scope, every: Duration) -> Self {
        Self::open_counted(t, scope, every, &Arc::default())
    }

    /// As [`open_every`](Self::open_every), `readers` counting the list
    /// workers still alive.
    pub fn open_counted(
        t: Arc<dyn Transport>,
        scope: Scope,
        every: Duration,
        readers: &Arc<()>,
    ) -> Self {
        let (reply_tx, reply_rx) = mpsc::channel();
        Self {
            log: None,
            log_of: None,
            lister: Lister::spawn_counted(Arc::clone(&t), scope, every, readers),
            readers: Arc::clone(readers),
            transport: t,
            scope,
            every,
            reply_tx,
            reply_rx,
            rows: Vec::new(),
            order: Vec::new(),
            cursor: 0,
            top: 0,
            page: 10,
            filter: String::new(),
            typing: false,
            sort: SortKey::State,
            reverse: false,
            notes: Vec::new(),
            error: None,
            loading: true,
            op_pending: false,
            refresh_after_terminal: false,
            paused: false,
            full: false,
        }
    }

    pub fn transport(&self) -> Arc<dyn Transport> {
        Arc::clone(&self.transport)
    }

    /// The server this pane is about (none: this computer).
    pub fn host(&self) -> Option<String> {
        self.transport.host()
    }

    pub fn scope(&self) -> Scope {
        self.scope
    }

    /// The other scope's units: the old list and the worker that asked for
    /// it are dropped, so that nothing of the old scope can land in the new.
    pub fn toggle_scope(&mut self) {
        self.scope = self.scope.other();
        let t = Arc::clone(&self.transport);
        self.lister = Lister::spawn_counted(t, self.scope, self.every, &self.readers);
        self.lister.set_paused(self.paused);
        self.rows.clear();
        self.notes.clear();
        self.order.clear();
        self.error = None;
        self.loading = true;
        self.cursor = 0;
        self.top = 0;
    }

    /// Take what the list worker sent; true when something visible changed.
    pub fn tick(&mut self) -> bool {
        let mut changed = false;
        loop {
            match self.lister.rx.try_recv() {
                Ok(result) => {
                    self.apply(result);
                    changed = true;
                }
                Err(TryRecvError::Empty) => return changed,
                Err(TryRecvError::Disconnected) => {
                    if self.loading || self.error.is_none() {
                        self.loading = false;
                        self.error = Some(t("수집이 중단됨", "collection was interrupted").into());
                        changed = true;
                    }
                    return changed;
                }
            }
        }
    }

    fn apply(&mut self, result: ListResult) {
        let keep = self.selected().map(|u| u.name.clone());
        self.loading = false;
        match result {
            Ok(listing) => {
                self.error = None;
                self.rows = listing.units;
                self.notes = listing.notes;
            }
            Err(e) => {
                self.error = Some(e.message());
                // a list that could not be right is not shown; a hiccup keeps it
                if e.clears() {
                    self.rows.clear();
                    self.notes.clear();
                }
            }
        }
        self.rebuild(keep);
    }

    /// The answer of an action, if one came. The list is asked again then.
    pub fn take_reply(&mut self) -> Option<Reply> {
        let r = self.reply_rx.try_recv().ok();
        if r.is_some() {
            self.op_pending = false;
            self.lister.refresh();
        }
        r
    }

    /// Ask for the list again now.
    pub fn refresh(&mut self) {
        self.loading = true;
        self.lister.refresh();
    }

    /// Run `op` on `unit` of `scope` on a worker; false when an earlier one
    /// has not answered yet. The name is checked by the command builder: a
    /// bad one comes back as an error reply, nothing is run. A system unit
    /// without root comes back as [`Answer::NeedsTerminal`].
    pub fn start_op(&mut self, op: Op, scope: Scope, unit: &str) -> bool {
        if self.op_pending {
            return false;
        }
        // a unit with an action still on its way (the pane was closed
        // meanwhile; the server goes on with it) takes no second one
        let Some(flight) = Flight::claim(self.transport.scope(), scope, unit) else {
            return false;
        };
        self.op_pending = true;
        let (tx, t) = (self.reply_tx.clone(), Arc::clone(&self.transport));
        let unit = unit.to_string();
        std::thread::spawn(move || {
            let _flight = flight;
            // never cancelled: closing the pane does not call a `systemctl`
            // that has gone to the server back
            let never = AtomicBool::new(false);
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                run_op(&*t, op, scope, &unit, &never)
            }))
            .unwrap_or_else(|_| {
                Err(crate::i18n::t("실행 중 내부 오류", "internal error while running it").into())
            });
            let _ = tx.send(Reply {
                op,
                scope,
                unit,
                result,
            });
        });
        true
    }

    /// Out of sight: no asking for the list until it shows again.
    pub fn set_paused(&mut self, paused: bool) {
        self.paused = paused;
        self.lister.set_paused(paused);
    }

    #[cfg(test)]
    pub fn refresh_for_test(&mut self) {
        self.lister.refresh();
    }

    pub fn busy(&self) -> bool {
        self.op_pending
    }

    pub fn loading(&self) -> bool {
        self.loading
    }

    /// Why the list could not be had (what the pane says instead of rows).
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub fn selected(&self) -> Option<&Unit> {
        self.order.get(self.cursor).map(|&i| &self.rows[i])
    }

    /// The units that pass the filter, in order.
    pub fn shown(&self) -> Vec<&Unit> {
        self.order.iter().map(|&i| &self.rows[i]).collect()
    }

    pub fn filter(&self) -> &str {
        &self.filter
    }

    pub fn typing(&self) -> bool {
        self.typing
    }

    pub fn sort(&self) -> (SortKey, bool) {
        (self.sort, self.reverse)
    }

    /// Order and filter the rows; the cursor stays on unit `keep`.
    fn rebuild(&mut self, keep: Option<String>) {
        let needle = self.filter.to_lowercase();
        let mut order: Vec<usize> = (0..self.rows.len())
            .filter(|&i| matches(&self.rows[i], &needle))
            .collect();
        order.sort_by(|&a, &b| compare(&self.rows[a], &self.rows[b], self.sort));
        if self.reverse {
            order.reverse();
        }
        self.order = order;
        let at = keep.and_then(|n| self.order.iter().position(|&i| self.rows[i].name == n));
        self.cursor = at
            .unwrap_or(self.cursor)
            .min(self.order.len().saturating_sub(1));
    }

    pub fn key(&mut self, key: KeyEvent, km: &Keymap) -> Outcome {
        let plain = !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        if self.typing
            && let Some(out) = self.typing_key(&key, plain)
        {
            return out;
        }
        if !self.typing
            && plain
            && let Some(out) = self.command_key(&key)
        {
            return out;
        }
        let action = km.lookup(Context::Panel, &key);
        // (letters of a preset: the cursor, and what the pane does anyway)
        let used = is_cursor_action(action)
            || matches!(
                action,
                Some(Action::Enter | Action::Cancel | Action::Quit | Action::Services)
            );
        match key.code {
            KeyCode::Char(c) if plain && !self.typing && !used && !c.is_control() => {
                Outcome::Notice(crate::toolwin::no_such_key(c))
            }
            _ => action.map_or(Outcome::None, |action| self.act(action)),
        }
    }

    /// A panel-context action (a key's, or a leader menu entry's).
    pub fn act(&mut self, action: Action) -> Outcome {
        match Some(action) {
            Some(Action::CursorUp) => self.move_by(-1),
            Some(Action::CursorDown) => self.move_by(1),
            Some(Action::PageUp) => self.move_by(-(self.page.max(1) as isize)),
            Some(Action::PageDown) => self.move_by(self.page.max(1) as isize),
            Some(Action::Home) => self.cursor = 0,
            Some(Action::End) => self.cursor = self.order.len().saturating_sub(1),
            Some(Action::Enter) => return self.logs_request(),
            Some(Action::Quit | Action::Services) => return Outcome::Close,
            Some(Action::Cancel) => return self.back(),
            _ => {}
        }
        Outcome::None
    }

    /// The keys of the pane itself (not typing).
    fn command_key(&mut self, key: &KeyEvent) -> Option<Outcome> {
        let out = match key.code {
            KeyCode::Char('/') => {
                self.typing = true;
                Outcome::None
            }
            KeyCode::Char('r') => {
                self.refresh();
                Outcome::None
            }
            KeyCode::Char('>') => self.step_sort(1),
            KeyCode::Char('<') => self.step_sort(-1),
            KeyCode::Char('=') => self.reverse_sort(),
            KeyCode::Char('f') => {
                self.full = !self.full;
                Outcome::None
            }
            KeyCode::Esc => self.back(),
            KeyCode::Char('q') => Outcome::Close,
            KeyCode::F(6) => {
                self.toggle_scope();
                Outcome::None
            }
            code => return self.asks(code),
        };
        Some(out)
    }

    /// What a key for one unit asks for, or why it does nothing: nothing is
    /// changed by finding out.
    fn asks(&self, code: KeyCode) -> Option<Outcome> {
        Some(match code {
            KeyCode::Char('t' | ' ') => self.toggle_request(),
            KeyCode::F(2) => self.start_request(),
            KeyCode::F(4) => self.stop_request(),
            KeyCode::Char('R') | KeyCode::F(5) => self.restart_request(),
            _ => return None,
        })
    }

    /// Why a command of the leader menu does nothing now.
    pub fn why_not(&self, cmd: Cmd) -> Option<String> {
        let out = match cmd {
            Cmd::Action(Action::Enter) => Some(self.logs_request()),
            _ => cmd.key_code().and_then(|code| self.asks(code)),
        };
        match out? {
            Outcome::Notice(why) => Some(why),
            _ => None,
        }
    }

    /// What is said where there is no row.
    fn no_rows(&self) -> String {
        if let Some(e) = &self.error {
            sanitize(e)
        } else if self.loading {
            t("읽는 중…", "Loading…").into()
        } else if !self.filter.is_empty() {
            t("일치하는 항목 없음", "Nothing matches").into()
        } else {
            t("서비스가 없음", "No services").into()
        }
    }

    /// Esc: the filter first, then the window.
    fn back(&mut self) -> Outcome {
        if self.filter.is_empty() {
            return Outcome::Close;
        }
        self.set_filter(String::new());
        Outcome::None
    }

    /// Keys while the filter is being typed; `None`: not a key of the input.
    fn typing_key(&mut self, key: &KeyEvent, plain: bool) -> Option<Outcome> {
        match key.code {
            KeyCode::Esc => {
                self.typing = false;
                self.set_filter(String::new());
            }
            KeyCode::Enter => self.typing = false,
            KeyCode::Backspace => {
                let mut f = self.filter.clone();
                if f.pop().is_none() {
                    self.typing = false;
                }
                self.set_filter(f);
            }
            KeyCode::Char(c) if plain && !c.is_control() => self.push_filter(c),
            code => {
                return crate::toolwin::end_typing(&mut self.typing, code).then_some(Outcome::None);
            }
        }
        Some(Outcome::None)
    }

    fn push_filter(&mut self, c: char) {
        let mut f = self.filter.clone();
        f.push(c);
        self.set_filter(f);
    }

    fn set_filter(&mut self, f: String) {
        let keep = self.selected().map(|u| u.name.clone());
        self.filter = f;
        self.rebuild(keep);
    }

    fn move_by(&mut self, d: isize) {
        let last = self.order.len().saturating_sub(1);
        self.cursor = self.cursor.saturating_add_signed(d).min(last);
    }

    /// `>` and `<`: the next and the previous sort key, each in its own
    /// natural order.
    fn step_sort(&mut self, by: isize) -> Outcome {
        const KEYS: [SortKey; 3] = [SortKey::State, SortKey::Name, SortKey::Sub];
        let at = KEYS.iter().position(|&k| k == self.sort).unwrap_or(0) as isize;
        let keep = self.selected().map(|u| u.name.clone());
        self.sort = KEYS[(at + by).rem_euclid(KEYS.len() as isize) as usize];
        self.reverse = false;
        self.rebuild(keep);
        Outcome::None
    }

    /// `=`: the other direction.
    fn reverse_sort(&mut self) -> Outcome {
        let keep = self.selected().map(|u| u.name.clone());
        self.reverse = !self.reverse;
        self.rebuild(keep);
        Outcome::None
    }

    fn logs_request(&self) -> Outcome {
        match self.selected() {
            Some(u) => Outcome::Logs {
                unit: u.name.clone(),
                scope: self.scope,
            },
            None => Outcome::Notice(self.no_rows()),
        }
    }

    /// The question for `op` on the unit under the cursor, unless an action
    /// still runs.
    fn ask(&self, op: Op) -> Outcome {
        let Some(u) = self.selected() else {
            return Outcome::Notice(self.no_rows());
        };
        if self.op_pending {
            return Outcome::Notice(busy().into());
        }
        Outcome::Ask {
            op,
            scope: self.scope,
            unit: u.name.clone(),
            description: u.description.clone(),
        }
    }

    /// Start what stands still, stop what runs.
    fn toggle_request(&self) -> Outcome {
        match self.selected() {
            Some(u) if u.active.is_live() => self.stop_request(),
            _ => self.start_request(),
        }
    }

    fn start_request(&self) -> Outcome {
        match self.selected() {
            Some(u) if u.active.is_live() => {
                Outcome::Notice(t("이미 실행 중임", "It is already running").into())
            }
            _ => self.ask(Op::Start),
        }
    }

    fn stop_request(&self) -> Outcome {
        match self.selected() {
            Some(u) if !u.active.is_live() => {
                Outcome::Notice(t("실행 중이 아님", "It is not running").into())
            }
            _ => self.ask(Op::Stop),
        }
    }

    fn restart_request(&self) -> Outcome {
        self.ask(Op::Restart)
    }
}

/// The (systemd, scope, unit) triples an action is on its way for. Shared by
/// every pane: a pane opened after another was closed sees what it left.
static IN_FLIGHT: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());

/// The claim on a unit; let go when the action ends, however it ends.
struct Flight((String, String));

impl Flight {
    fn claim(host: String, scope: Scope, unit: &str) -> Option<Flight> {
        let mut all = IN_FLIGHT.lock().unwrap_or_else(|e| e.into_inner());
        let key = (host, format!("{}\0{unit}", scope.tag()));
        if all.contains(&key) {
            return None;
        }
        all.push(key.clone());
        Some(Flight(key))
    }
}

impl Drop for Flight {
    fn drop(&mut self) {
        let mut all = IN_FLIGHT.lock().unwrap_or_else(|e| e.into_inner());
        all.retain(|k| *k != self.0);
    }
}

pub fn busy() -> &'static str {
    t(
        "앞선 요청이 아직 끝나지 않음",
        "The last request has not finished yet",
    )
}

fn state_rank(a: Active) -> u8 {
    match a {
        Active::Failed => 0,
        Active::Activating => 1,
        Active::Active | Active::Reloading => 2,
        Active::Deactivating => 3,
        Active::Maintenance => 4,
        Active::Inactive => 5,
        Active::Other => 6,
    }
}

fn compare(a: &Unit, b: &Unit, key: SortKey) -> Ordering {
    let name = |u: &Unit| u.name.to_lowercase();
    let by_name = || name(a).cmp(&name(b)).then_with(|| a.name.cmp(&b.name));
    match key {
        SortKey::State => state_rank(a.active)
            .cmp(&state_rank(b.active))
            .then_with(by_name),
        SortKey::Name => by_name(),
        SortKey::Sub => a.sub.cmp(&b.sub).then_with(by_name),
    }
}

/// Whether the unit shows for the filter (`needle` is lowercase): its name,
/// description, load, active or sub state contains it.
pub fn matches(u: &Unit, needle: &str) -> bool {
    needle.is_empty()
        || [&u.name, &u.description, &u.load, &u.active_text, &u.sub]
            .iter()
            .any(|f| f.to_lowercase().contains(needle))
}

/// The key hint for the footer, as many keys as `width` columns hold. With a
/// leader menu the F keys are named by their way in it, which every terminal
/// sends.
pub fn hint(width: usize, leader: Option<&Leader>) -> String {
    let fkey = |n: u8| {
        leader
            .and_then(|l| l.fkey_text(Context::Services, n))
            .unwrap_or_else(|| format!("F{n}"))
    };
    let mut items = vec![
        (5, "Enter".into(), t("로그", "logs")),
        (7, "f".into(), t("전체", "full")),
        (2, "/".into(), t("거르기", "filter")),
        (3, "t".into(), t("시작/중지", "start/stop")),
        (4, "R".into(), t("재시작", "restart")),
        (8, fkey(6), t("시스템/사용자", "system/user")),
        (9, "< > =".into(), t("정렬", "sort")),
        (10, "r".into(), t("새로고침", "refresh")),
        (0, "Esc".into(), t("닫기", "close")),
    ];
    if let Some(c) = leader.and_then(|l| l.keys.first()) {
        items.insert(1, (1, c.to_string(), t("메뉴", "menu")));
    }
    crate::toolwin::hint_line(&items, width, true)
}

/// The columns: the unit, the active/sub state, the load state; the
/// description takes the rest.
/// Narrower than this only the name and the state are listed: names of units
/// are long, and the line of the cursor says the rest in full.
const LOAD_FROM: usize = 60;

fn cols_for(width: usize) -> (usize, usize, usize) {
    if width < LOAD_FROM {
        // the marker and the gap; `active/running`
        let state = (width * 30 / 100).clamp(8, 14);
        return (width.saturating_sub(state + 2).max(8), state, 0);
    }
    // the marker, the load column and the gaps are fixed
    let rest = width.saturating_sub(13);
    (
        (rest * 42 / 100).clamp(14, 48),
        (rest * 20 / 100).clamp(8, 20),
        9,
    )
}

fn line_of(name: &str, state: &str, load: &str, description: &str, width: usize) -> String {
    let (nw, sw, lw) = cols_for(width);
    let mut text = format!(
        " {} {}",
        fit_width(&sanitize(name), nw),
        fit_width(&sanitize(state), sw),
    );
    if lw > 0 {
        text += &format!(
            " {} {}",
            fit_width(&sanitize(load), lw),
            sanitize(description)
        );
    }
    fit_width(&text, width)
}

/// One row as text, exactly `width` columns.
pub fn row_text(u: &Unit, width: usize) -> String {
    let state = format!("{}/{}", u.active_text, u.sub);
    line_of(&u.name, &state, &u.load, &u.description, width)
}

fn header_text(width: usize) -> String {
    line_of("UNIT", "ACTIVE/SUB", "LOAD", "DESCRIPTION", width)
}

fn sort_label(k: SortKey) -> &'static str {
    match k {
        SortKey::State => t("상태", "state"),
        SortKey::Name => t("이름", "name"),
        SortKey::Sub => t("세부 상태", "sub state"),
    }
}

/// The count, the filter, the sort and the state, for a title.
pub fn summary(p: &ServicesPane) -> String {
    let count = if p.filter.is_empty() {
        p.rows.len().to_string()
    } else {
        format!("{}/{}", p.order.len(), p.rows.len())
    };
    let filter = if p.filter.is_empty() {
        String::new()
    } else {
        format!(" · /{}", sanitize(&p.filter))
    };
    let sort = if (p.sort, p.reverse) == (SortKey::State, false) {
        String::new()
    } else {
        format!(
            " · {}{}",
            if p.reverse { "↑" } else { "↓" },
            sort_label(p.sort)
        )
    };
    let warn = if p.notes.is_empty() || p.rows.is_empty() {
        String::new()
    } else {
        format!(" · !{}", p.notes.len())
    };
    let state = if p.loading {
        format!(" · {}", t("읽는 중", "loading"))
    } else {
        String::new()
    };
    format!("{count}{filter}{sort}{warn}{state}")
}

fn title_text(p: &ServicesPane, width: usize) -> String {
    let host = p
        .host()
        .map_or(String::new(), |h| format!(" · {}", sanitize(&h)));
    fit_width(
        &format!(" Services ({}){host}: {} ", p.scope.label(), summary(p)),
        width,
    )
}

/// The colour of a row by what the unit is doing.
fn row_color(u: &Unit, theme: &Theme) -> Color {
    match u.active {
        Active::Failed => theme.error,
        Active::Active => theme.exec,
        Active::Activating | Active::Deactivating | Active::Reloading => theme.symlink,
        Active::Inactive | Active::Maintenance => theme.hidden,
        Active::Other => theme.fg,
    }
}

pub fn render(frame: &mut Frame, area: Rect, pane: &mut ServicesPane, theme: &Theme, hint: &str) {
    let area = area.intersection(frame.area());
    if area.width == 0 || area.height == 0 {
        return;
    }
    let base = Style::default().fg(theme.fg).bg(theme.preview_bg);
    let border_style = Style::default()
        .fg(theme.border_active)
        .bg(theme.preview_bg)
        .add_modifier(Modifier::BOLD);
    let title = title_text(pane, usize::from(area.width).saturating_sub(2));
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(border_style)
        .title(title.trim_end().to_string())
        .style(base);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    let w = usize::from(inner.width);
    // the header above, the hint below
    let body = usize::from(inner.height).saturating_sub(2);
    pane.page = body.max(1);
    if pane.cursor < pane.top {
        pane.top = pane.cursor;
    } else if body > 0 && pane.cursor >= pane.top + body {
        pane.top = pane.cursor + 1 - body;
    }
    let mut lines: Vec<Line> = Vec::with_capacity(inner.height.into());
    lines.push(Line::styled(
        header_text(w),
        base.add_modifier(Modifier::BOLD),
    ));
    let list = spots::rows(inner, 1, body);
    spots::note_lines(list, pane.top, pane.cursor, pane.order.len());
    for pos in pane.top..(pane.top + body).min(pane.order.len()) {
        let u = &pane.rows[pane.order[pos]];
        let style = if pos == pane.cursor {
            Style::default().fg(theme.cursor_fg).bg(theme.cursor_bg)
        } else {
            Style::default()
                .fg(row_color(u, theme))
                .bg(theme.preview_bg)
        };
        lines.push(Line::styled(row_text(u, w), style));
    }
    if pane.order.is_empty() {
        let mut msgs: Vec<String> = Vec::new();
        msgs.push(pane.no_rows());
        msgs.extend(pane.notes.iter().cloned());
        for m in msgs.iter().take(body) {
            lines.push(Line::styled(
                fit_width(&format!(" {}", sanitize(m)), w),
                base,
            ));
        }
    }
    while lines.len() < body + 1 {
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
    } else if let (Some(e), false) = (&pane.error, pane.rows.is_empty()) {
        // the list on screen is the one before the failure
        format!(" ! {} · {hint}", sanitize(e))
    } else if let (Some(note), false) = (pane.notes.first(), pane.rows.is_empty()) {
        format!(" {hint} · ! {}", sanitize(note))
    } else {
        format!(" {hint}")
    };
    lines.push(Line::styled(fit_width(&foot, w), bar));
    lines.truncate(inner.height.into());
    frame.render_widget(Paragraph::new(lines), inner);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keymap::Keymap;
    use crate::services_run::fake::Fake;
    use crate::testutil;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use std::sync::atomic::Ordering as AtOrd;
    use std::time::Instant;
    use unicode_width::UnicodeWidthStr;

    fn km() -> Keymap {
        Keymap::preset("mdir").unwrap()
    }

    fn th() -> Theme {
        crate::theme::builtin("mdir").unwrap()
    }

    /// ssh (running), foo (failed), 한글앱 (activating), sleepy (inactive),
    /// gone (not found).
    fn sample() -> String {
        [
            "ssh.service loaded active running OpenBSD Secure Shell server",
            "● foo.service loaded failed failed Foo daemon",
            "hangul.service loaded activating start-pre 한글 서비스 설명",
            "sleepy.service loaded inactive dead Sleepy one",
            "gone.service not-found inactive dead gone.service",
        ]
        .join("\n")
            + "\n"
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn ch(c: char) -> KeyEvent {
        key(KeyCode::Char(c))
    }

    fn wait(p: &mut ServicesPane, what: &str, ok: impl Fn(&ServicesPane) -> bool) {
        let start = Instant::now();
        while !ok(p) {
            assert!(start.elapsed() < Duration::from_secs(30), "{what}");
            p.tick();
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn wait_unread(p: &ServicesPane) {
        let start = Instant::now();
        while p.lister.rx.waiting() == 0 {
            assert!(start.elapsed() < Duration::from_secs(30), "no answer");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn pane_over(f: &Arc<Fake>, scope: Scope) -> ServicesPane {
        let mut p = ServicesPane::open_every(f.clone(), scope, Duration::from_secs(3600));
        wait(&mut p, "the list", |p| !p.loading());
        p
    }

    fn pane() -> (Arc<Fake>, ServicesPane) {
        let f = Fake::listing(&sample());
        let p = pane_over(&f, Scope::System);
        (f, p)
    }

    fn names(p: &ServicesPane) -> Vec<String> {
        p.shown().iter().map(|u| u.name.clone()).collect()
    }

    fn press(p: &mut ServicesPane, k: KeyEvent) -> Outcome {
        p.key(k, &km())
    }

    fn cursor_to(p: &mut ServicesPane, name: &str) {
        press(p, key(KeyCode::Home));
        for _ in 0..10 {
            if p.selected().is_some_and(|u| u.name == name) {
                return;
            }
            press(p, key(KeyCode::Down));
        }
        panic!("no {name}");
    }

    fn reply_of(p: &mut ServicesPane) -> Reply {
        let start = Instant::now();
        loop {
            if let Some(r) = p.take_reply() {
                return r;
            }
            assert!(start.elapsed() < Duration::from_secs(30));
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    // ---- the list

    #[test]
    fn a_narrow_row_gives_its_room_to_the_name() {
        let name = "systemd-journald.service";
        for (width, want) in [
            (38, " systemd-journald.service  active/run…"),
            (48, " systemd-journald.service         active/running"),
        ] {
            let row = line_of(name, "active/running", "loaded", "Journal", width);
            assert_eq!(row, want, "{width}");
        }
        let row = line_of(name, "active/running", "loaded", "Journal", 80);
        assert!(row.contains("loaded") && row.contains("Journal"), "{row}");
    }

    #[test]
    fn the_list_comes_from_a_worker_with_the_failed_ones_first() {
        let f = Fake::listing(&sample());
        let mut p = ServicesPane::open_every(f.clone(), Scope::System, Duration::from_secs(3600));
        assert!(p.loading(), "asked, not answered yet");
        wait(&mut p, "the list", |p| !p.loading());
        assert_eq!(
            names(&p),
            [
                "foo.service",
                "hangul.service",
                "ssh.service",
                "gone.service",
                "sleepy.service"
            ]
        );
        assert_eq!(p.selected().unwrap().name, "foo.service");
        assert_eq!(p.error(), None);
        assert_eq!(f.list_argvs()[0][0], "systemctl");
    }

    #[test]
    fn the_list_is_asked_again_by_itself() {
        let f = Fake::listing(&sample());
        let mut p = ServicesPane::open_every(f.clone(), Scope::System, Duration::from_millis(10));
        wait(&mut p, "three asks", |_| f.list_calls() >= 3);
    }

    #[test]
    fn the_cursor_stays_on_its_unit_when_the_list_changes() {
        let list = Arc::new(std::sync::Mutex::new(sample()));
        let l2 = Arc::clone(&list);
        let f = Fake::new(move |_| testutil::ok(&l2.lock().unwrap()));
        let mut p = pane_over(&f, Scope::System);
        cursor_to(&mut p, "sleepy.service");
        *list.lock().unwrap() = format!("{}aaa.service loaded active running A\n", sample());
        p.refresh();
        wait(&mut p, "six rows", |p| p.shown().len() == 6);
        assert_eq!(p.selected().unwrap().name, "sleepy.service");
        *list.lock().unwrap() = "ssh.service loaded active running x\n".into();
        p.refresh();
        wait(&mut p, "one row", |p| p.shown().len() == 1);
        assert_eq!(p.selected().unwrap().name, "ssh.service");
    }

    #[test]
    fn a_clearing_error_followed_by_a_hiccup_still_clears_the_list() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
        let asks = Arc::new(AtomicUsize::new(0));
        let go = Arc::new(AtomicBool::new(false));
        let list = sample();
        let f = Fake::new({
            let (asks, go) = (Arc::clone(&asks), Arc::clone(&go));
            move |a| {
                if !(a.iter().any(|w| w == "list-units")) {
                    return testutil::ok("");
                }
                let n = asks.fetch_add(1, SeqCst);
                if n == 0 {
                    return testutil::ok(&list);
                }
                // held until the pane has taken the good list
                while !go.load(SeqCst) {
                    std::thread::sleep(Duration::from_millis(2));
                }
                match n {
                    1 => testutil::fail(1, "Failed to connect to bus: No such file or directory"),
                    _ => testutil::fail(1, "Error response: busy"),
                }
            }
        });
        let mut p = ServicesPane::open_every(f.clone(), Scope::System, Duration::from_millis(1));
        wait(&mut p, "the list", |p| !p.shown().is_empty());
        go.store(true, SeqCst);
        // the terminal is away: nothing ticks for many intervals
        wait_unread(&p);
        std::thread::sleep(Duration::from_millis(100));
        p.tick();
        assert!(p.shown().is_empty(), "the rows of the old list stay");
        wait(&mut p, "the hiccup", |p| {
            p.error() == Some("Error response: busy")
        });
        assert!(p.shown().is_empty());
    }

    #[test]
    fn a_missing_systemctl_or_bus_shows_the_reason_and_no_rows_until_it_works() {
        let f = Fake::new(|_| testutil::fail(127, "hdir: systemctl not found"));
        let p = pane_over(&f, Scope::System);
        assert!(p.shown().is_empty());
        assert!(p.error().is_some_and(|m| m.contains("systemctl")));
        let f = Fake::new(|_| {
            testutil::fail(
                1,
                "Failed to connect to user scope bus via local transport: x",
            )
        });
        let p = pane_over(&f, Scope::User);
        assert!(p.shown().is_empty());
        assert!(
            p.error()
                .is_some_and(|m| m.starts_with("Failed to connect"))
        );
    }

    #[test]
    fn a_failed_ask_after_a_good_one_keeps_the_rows_and_says_why() {
        let bad = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let bad2 = Arc::clone(&bad);
        let list = sample();
        let f = Fake::new(move |_| {
            if bad2.load(AtOrd::SeqCst) {
                testutil::fail(1, "Transport endpoint is not connected")
            } else {
                testutil::ok(&list)
            }
        });
        let mut p = pane_over(&f, Scope::System);
        bad.store(true, AtOrd::SeqCst);
        p.refresh();
        wait(&mut p, "the error", |p| p.error().is_some());
        assert_eq!(p.error(), Some("Transport endpoint is not connected"));
        assert_eq!(p.shown().len(), 5, "what was known stays");
    }

    #[test]
    fn the_host_is_the_transport_s() {
        let f = Fake::listing("").on_host("prod");
        let p = ServicesPane::open_every(f, Scope::System, Duration::from_secs(3600));
        assert_eq!(p.host().as_deref(), Some("prod"));
    }

    // ---- the scope

    #[test]
    fn f6_switches_between_system_and_user_units_and_asks_for_the_new_scope() {
        let f = Fake::new(|a| {
            if a.contains(&"--user".to_string()) {
                testutil::ok("mine.service loaded active running Mine\n")
            } else {
                testutil::ok(&sample())
            }
        });
        let mut p = pane_over(&f, Scope::System);
        assert_eq!(p.scope(), Scope::System);
        assert_eq!(p.shown().len(), 5);
        assert_eq!(press(&mut p, key(KeyCode::F(6))), Outcome::None);
        assert_eq!(p.scope(), Scope::User);
        assert!(
            p.shown().is_empty() && p.loading(),
            "the old rows are gone at once"
        );
        wait(&mut p, "the user list", |p| !p.loading());
        assert_eq!(names(&p), ["mine.service"]);
        assert!(
            f.list_argvs()
                .last()
                .unwrap()
                .contains(&"--user".to_string())
        );
        // an action now is about the user's unit
        assert_eq!(
            press(&mut p, key(KeyCode::F(5))),
            Outcome::Ask {
                op: Op::Restart,
                scope: Scope::User,
                unit: "mine.service".into(),
                description: "Mine".into()
            }
        );
        assert_eq!(
            press(&mut p, key(KeyCode::Enter)),
            Outcome::Logs {
                unit: "mine.service".into(),
                scope: Scope::User
            }
        );
        press(&mut p, key(KeyCode::F(6)));
        wait(&mut p, "the system list", |p| p.shown().len() == 5);
        assert_eq!(p.scope(), Scope::System);
    }

    #[test]
    fn a_list_for_the_old_scope_cannot_land_after_the_switch() {
        // the system list is slow: it is still on its way when F6 is pressed
        let gate = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let g2 = Arc::clone(&gate);
        let f = Fake::new(move |a| {
            if a.contains(&"--user".to_string()) {
                testutil::ok("mine.service loaded active running Mine\n")
            } else {
                while g2.load(AtOrd::SeqCst) {
                    std::thread::sleep(Duration::from_millis(2));
                }
                testutil::ok(&sample())
            }
        });
        let mut p = ServicesPane::open_every(f.clone(), Scope::System, Duration::from_secs(3600));
        wait(&mut p, "the system ask started", |_| f.list_calls() >= 1);
        press(&mut p, key(KeyCode::F(6)));
        wait(&mut p, "the user list", |p| !p.loading());
        gate.store(false, AtOrd::SeqCst);
        std::thread::sleep(Duration::from_millis(100));
        p.tick();
        assert_eq!(names(&p), ["mine.service"], "no system row crept in");
    }

    #[test]
    fn a_paused_pane_stays_paused_through_a_scope_switch() {
        let f = Fake::listing(&sample());
        let mut p = ServicesPane::open_every(f.clone(), Scope::System, Duration::from_millis(10));
        wait(&mut p, "the list", |p| !p.loading());
        p.set_paused(true);
        press(&mut p, key(KeyCode::F(6)));
        std::thread::sleep(Duration::from_millis(100));
        let n = f.list_calls();
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(f.list_calls(), n, "quiet while paused");
        p.set_paused(false);
        wait(&mut p, "asks again", |_| f.list_calls() > n);
    }

    // ---- sort and filter

    #[test]
    fn the_sort_keys_step_through_name_and_sub_state_and_reverse() {
        let (_f, mut p) = pane();
        assert_eq!(p.sort(), (SortKey::State, false));
        press(&mut p, ch('>'));
        assert_eq!(p.sort(), (SortKey::Name, false));
        assert_eq!(
            names(&p),
            [
                "foo.service",
                "gone.service",
                "hangul.service",
                "sleepy.service",
                "ssh.service"
            ]
        );
        press(&mut p, ch('='));
        assert_eq!(p.sort(), (SortKey::Name, true));
        assert_eq!(names(&p)[0], "ssh.service");
        press(&mut p, ch('>'));
        assert_eq!(p.sort(), (SortKey::Sub, false));
        // dead (gone, sleepy), failed, running, start-pre
        assert_eq!(
            names(&p),
            [
                "gone.service",
                "sleepy.service",
                "foo.service",
                "ssh.service",
                "hangul.service"
            ]
        );
        press(&mut p, ch('>'));
        assert_eq!(p.sort().0, SortKey::State);
        press(&mut p, ch('<'));
        assert_eq!(p.sort().0, SortKey::Sub);
    }

    #[test]
    fn the_cursor_follows_its_unit_through_a_sort() {
        let (_f, mut p) = pane();
        cursor_to(&mut p, "sleepy.service");
        press(&mut p, ch('>'));
        assert_eq!(p.selected().unwrap().name, "sleepy.service");
        press(&mut p, ch('='));
        assert_eq!(p.selected().unwrap().name, "sleepy.service");
    }

    #[test]
    fn typing_filters_by_name_description_and_state() {
        let (_f, mut p) = pane();
        // once `/` was pressed the letters that are commands are text
        for c in "/qtRd".chars() {
            press(&mut p, ch(c));
        }
        assert!(p.typing());
        assert_eq!(p.filter(), "qtRd");
        assert!(p.shown().is_empty());
        press(&mut p, key(KeyCode::Esc));
        assert!(!p.typing());
        assert_eq!(p.shown().len(), 5);
        for (text, want) in [
            ("/SSH", vec!["ssh.service"]),
            ("/secure shell", vec!["ssh.service"]),
            ("/한글", vec!["hangul.service"]),
            ("/failed", vec!["foo.service"]),
            ("/not-found", vec!["gone.service"]),
            ("/start-pre", vec!["hangul.service"]),
        ] {
            press(&mut p, key(KeyCode::Esc));
            for c in text.chars() {
                press(&mut p, ch(c));
            }
            assert_eq!(names(&p), want, "{text}");
        }
        press(&mut p, key(KeyCode::Enter));
        assert!(!p.typing());
        assert_eq!(p.filter(), "start-pre");
    }

    #[test]
    fn backspace_edits_the_filter_and_ends_typing_when_it_is_empty() {
        let (_f, mut p) = pane();
        press(&mut p, ch('/'));
        assert!(p.typing());
        press(&mut p, ch('s'));
        press(&mut p, ch('x'));
        assert!(p.shown().is_empty());
        press(&mut p, key(KeyCode::Backspace));
        assert!(!p.shown().is_empty());
        press(&mut p, key(KeyCode::Backspace));
        press(&mut p, key(KeyCode::Backspace));
        assert!(!p.typing());
        assert_eq!(p.shown().len(), 5);
    }

    // ---- the keys

    fn ask(op: Op, unit: &str, description: &str) -> Outcome {
        Outcome::Ask {
            op,
            scope: Scope::System,
            unit: unit.into(),
            description: description.into(),
        }
    }

    #[test]
    fn enter_asks_for_the_journal_of_the_unit_under_the_cursor() {
        let (_f, mut p) = pane();
        assert_eq!(
            press(&mut p, key(KeyCode::Enter)),
            Outcome::Logs {
                unit: "foo.service".into(),
                scope: Scope::System
            }
        );
    }

    #[test]
    fn start_stop_restart_ask_first_and_only_where_they_make_sense() {
        let (_f, mut p) = pane();
        // foo failed: it can be started and restarted, not stopped
        assert_eq!(
            press(&mut p, key(KeyCode::F(2))),
            ask(Op::Start, "foo.service", "Foo daemon")
        );
        assert_eq!(
            press(&mut p, key(KeyCode::F(5))),
            ask(Op::Restart, "foo.service", "Foo daemon")
        );
        assert!(matches!(
            press(&mut p, key(KeyCode::F(4))),
            Outcome::Notice(_)
        ));
        cursor_to(&mut p, "ssh.service");
        assert_eq!(
            press(&mut p, key(KeyCode::F(4))),
            ask(Op::Stop, "ssh.service", "OpenBSD Secure Shell server")
        );
        assert!(matches!(
            press(&mut p, key(KeyCode::F(2))),
            Outcome::Notice(_)
        ));
        // one that is coming up can be stopped
        cursor_to(&mut p, "hangul.service");
        assert!(matches!(
            press(&mut p, key(KeyCode::F(4))),
            Outcome::Ask { op: Op::Stop, .. }
        ));
    }

    #[test]
    fn the_letters_every_pane_has_ask_the_same() {
        let (_f, mut p) = pane();
        let foo = |op| ask(op, "foo.service", "Foo daemon");
        for c in ['t', ' '] {
            assert_eq!(press(&mut p, ch(c)), foo(Op::Start));
        }
        assert_eq!(press(&mut p, ch('R')), foo(Op::Restart));
        cursor_to(&mut p, "ssh.service");
        assert!(matches!(
            press(&mut p, ch('t')),
            Outcome::Ask { op: Op::Stop, .. }
        ));
        // a unit is not removed here
        assert!(matches!(press(&mut p, ch('d')), Outcome::Notice(_)));
    }

    #[test]
    fn with_nothing_listed_the_action_keys_only_say_why() {
        let f = Fake::listing("");
        let mut p = pane_over(&f, Scope::System);
        for k in [KeyCode::Enter, KeyCode::F(2), KeyCode::F(4), KeyCode::F(5)] {
            let why = Outcome::Notice("서비스가 없음".into());
            assert_eq!(press(&mut p, key(k)), why, "{k:?}");
        }
    }

    #[test]
    fn the_keys_that_leave_or_resize_the_pane() {
        let (_f, mut p) = pane();
        assert_eq!(press(&mut p, key(KeyCode::Tab)), Outcome::None);
        assert_eq!(press(&mut p, key(KeyCode::Esc)), Outcome::Close);
        press(&mut p, key(KeyCode::Char('f')));
        assert!(p.full);
        assert_eq!(press(&mut p, key(KeyCode::Esc)), Outcome::Close);
        assert!(p.full, "Esc never changes the size");
        press(&mut p, key(KeyCode::F(3)));
        assert!(p.full, "F3 is no size key here");
        for c in ['k', '5', 'x', 'ㅋ'] {
            assert_eq!(
                press(&mut p, ch(c)),
                Outcome::Notice(crate::toolwin::no_such_key(c))
            );
            assert!(
                !p.typing() && p.filter().is_empty(),
                "{c}: no filter begins"
            );
        }
        assert_eq!(press(&mut p, ch('q')), Outcome::Close);
    }

    #[test]
    fn the_cursor_keys_move_and_stop_at_the_ends() {
        let (_f, mut p) = pane();
        press(&mut p, key(KeyCode::Down));
        assert_eq!(p.selected().unwrap().name, "hangul.service");
        press(&mut p, key(KeyCode::End));
        assert_eq!(p.selected().unwrap().name, "sleepy.service");
        press(&mut p, key(KeyCode::Down));
        assert_eq!(p.selected().unwrap().name, "sleepy.service");
        press(&mut p, key(KeyCode::Home));
        press(&mut p, key(KeyCode::Up));
        assert_eq!(p.selected().unwrap().name, "foo.service");
    }

    // ---- actions on a worker

    #[test]
    fn an_action_runs_on_a_worker_one_at_a_time_and_the_list_is_asked_again_after() {
        let gate = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let g2 = Arc::clone(&gate);
        let list = sample();
        let f = Fake::new(move |a| {
            if a.iter().any(|w| w == "list-units") {
                testutil::ok(&list)
            } else if a.iter().any(|w| w == "stop") {
                while g2.load(AtOrd::SeqCst) {
                    std::thread::sleep(Duration::from_millis(2));
                }
                testutil::ok("")
            } else {
                testutil::fail(1, "nope")
            }
        });
        let mut p = pane_over(&f, Scope::User);
        assert!(p.start_op(Op::Stop, Scope::User, "ssh.service"));
        assert!(p.busy());
        assert!(
            !p.start_op(Op::Restart, Scope::User, "ssh.service"),
            "one at a time"
        );
        assert!(matches!(
            press(&mut p, key(KeyCode::F(5))),
            Outcome::Notice(_)
        ));
        gate.store(false, AtOrd::SeqCst);
        let reply = reply_of(&mut p);
        assert_eq!(
            reply,
            Reply {
                op: Op::Stop,
                scope: Scope::User,
                unit: "ssh.service".into(),
                result: Ok(Answer::Done(String::new()))
            }
        );
        assert!(!p.busy());
        assert_eq!(
            f.actions(),
            vec![vec![
                "systemctl".to_string(),
                "--user".into(),
                "stop".into(),
                "--".into(),
                "ssh.service".into()
            ]]
        );
        wait(&mut p, "the list is asked again", |_| f.list_calls() >= 2);
        // a failure is a reply too
        assert!(p.start_op(Op::Start, Scope::User, "foo.service"));
        assert_eq!(reply_of(&mut p).result, Err("nope".to_string()));
    }

    /// Answers actions after `gate` opens and says whether it was cancelled.
    struct Gated {
        gate: Arc<std::sync::atomic::AtomicBool>,
        cancelled: Arc<std::sync::atomic::AtomicBool>,
        done: Arc<std::sync::atomic::AtomicBool>,
        panics: bool,
    }

    impl Transport for Gated {
        fn run(
            &self,
            a: &[String],
            _l: Duration,
            cancel: &std::sync::atomic::AtomicBool,
        ) -> crate::session::CmdOutput {
            if a.iter().any(|w| w == "list-units") {
                return testutil::ok("");
            }
            if self.panics {
                panic!("a worker bug");
            }
            while self.gate.load(AtOrd::SeqCst) {
                std::thread::sleep(Duration::from_millis(2));
            }
            self.cancelled
                .store(cancel.load(AtOrd::SeqCst), AtOrd::SeqCst);
            self.done.store(true, AtOrd::SeqCst);
            testutil::ok("x\n")
        }
        fn stream(&self, _a: &[String]) -> Result<crate::session::Stream, String> {
            Err(String::new())
        }
        fn tty_argv(&self, _a: &[String]) -> Result<Vec<std::ffi::OsString>, String> {
            Ok(vec![])
        }
        fn host(&self) -> Option<String> {
            None
        }
        fn is_root(&self, _c: &std::sync::atomic::AtomicBool) -> Option<bool> {
            Some(true)
        }
        fn scope(&self) -> String {
            "gated-test-server".into()
        }
    }

    fn gated(panics: bool) -> (Arc<Gated>, Arc<std::sync::atomic::AtomicBool>) {
        let gate = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let g = Arc::new(Gated {
            gate: Arc::clone(&gate),
            cancelled: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            done: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            panics,
        });
        (g, gate)
    }

    #[test]
    fn closing_the_pane_does_not_cancel_an_action_and_a_reopened_one_cannot_repeat_it() {
        let (g, gate) = gated(false);
        let open = |g: &Arc<Gated>| {
            ServicesPane::open_every(g.clone(), Scope::System, Duration::from_secs(3600))
        };
        let mut a = open(&g);
        assert!(a.start_op(Op::Restart, Scope::System, "a.service"));
        drop(a);
        let mut b = open(&g);
        assert!(
            !b.start_op(Op::Restart, Scope::System, "a.service"),
            "still outstanding"
        );
        assert!(
            !b.start_op(Op::Stop, Scope::System, "a.service"),
            "any action on it"
        );
        assert!(
            b.start_op(Op::Restart, Scope::System, "b.service"),
            "another unit"
        );
        gate.store(false, AtOrd::SeqCst);
        let start = Instant::now();
        while !g.done.load(AtOrd::SeqCst) {
            assert!(start.elapsed() < Duration::from_secs(30));
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(!g.cancelled.load(AtOrd::SeqCst), "it ran to its end");
        // once it has ended the unit may be acted on again
        let start = Instant::now();
        let mut c = open(&g);
        while !c.start_op(Op::Stop, Scope::System, "a.service") {
            assert!(start.elapsed() < Duration::from_secs(30));
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn the_system_and_the_user_unit_of_one_name_are_two_units() {
        let (g, gate) = gated(false);
        let mut a = ServicesPane::open_every(g.clone(), Scope::System, Duration::from_secs(3600));
        assert!(a.start_op(Op::Restart, Scope::System, "x.service"));
        let mut b = ServicesPane::open_every(g, Scope::User, Duration::from_secs(3600));
        assert!(b.start_op(Op::Restart, Scope::User, "x.service"));
        gate.store(false, AtOrd::SeqCst);
    }

    #[test]
    fn an_action_thread_that_panics_still_answers_and_frees_the_pane() {
        let (g, _gate) = gated(true);
        let mut p = ServicesPane::open_every(g, Scope::User, Duration::from_secs(3600));
        assert!(p.start_op(Op::Stop, Scope::User, "c.service"));
        assert!(reply_of(&mut p).result.is_err());
        assert!(!p.busy());
        assert!(
            p.start_op(Op::Stop, Scope::User, "c.service"),
            "the unit is free again"
        );
    }

    #[test]
    fn an_action_on_a_bad_name_never_reaches_systemctl() {
        let (f, mut p) = pane();
        assert!(p.start_op(Op::Stop, Scope::System, "--all"));
        assert!(reply_of(&mut p).result.is_err());
        assert!(f.actions().is_empty());
    }

    #[test]
    fn a_system_unit_without_root_comes_back_for_the_terminal() {
        let (f, mut p) = pane();
        assert!(p.start_op(Op::Restart, Scope::System, "ssh.service"));
        assert_eq!(
            reply_of(&mut p).result,
            Ok(Answer::NeedsTerminal(
                ["sudo", "systemctl", "restart", "--", "ssh.service"]
                    .map(String::from)
                    .to_vec()
            ))
        );
        assert!(f.actions().is_empty(), "the worker ran nothing");
    }

    // ---- drawing

    fn draw(p: &mut ServicesPane, w: u16, h: u16) -> (String, ratatui::buffer::Buffer) {
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| {
            let area = f.area();
            render(f, area, p, &th(), &hint(usize::from(w), None));
        })
        .unwrap();
        let buf = t.backend().buffer().clone();
        let text = (0..h)
            .map(|y| {
                let mut row = String::new();
                let mut x = 0;
                while x < w {
                    let sym = buf[(x, y)].symbol();
                    row.push_str(sym);
                    x += sym.width().max(1) as u16;
                }
                row.trim_end().to_string()
            })
            .collect::<Vec<_>>()
            .join("\n");
        (text, buf)
    }

    #[test]
    fn the_pane_draws_a_title_a_header_the_rows_and_the_hint() {
        let (_f, mut p) = pane();
        let (s, _) = draw(&mut p, 110, 10);
        let lines: Vec<&str> = s.lines().collect();
        assert!(
            lines[0].contains("Services")
                && lines[0].contains(Scope::System.label())
                && lines[0].contains('5'),
            "{s}"
        );
        assert!(
            lines[1].contains("UNIT")
                && lines[1].contains("ACTIVE/SUB")
                && lines[1].contains("LOAD"),
            "{s}"
        );
        assert!(
            lines[2].contains("foo.service")
                && lines[2].contains("failed/failed")
                && lines[2].contains("loaded")
                && lines[2].contains("Foo daemon"),
            "{s}"
        );
        assert!(
            s.contains("한글 서비스 설명")
                && s.contains("active/running")
                && s.contains("not-found"),
            "{s}"
        );
        assert!(lines[lines.len() - 2].contains("Enter"), "the hint: {s}");
        for l in &lines {
            assert!(l.width() <= 110, "{l}");
        }
        // the user scope is in the title
        press(&mut p, key(KeyCode::F(6)));
        let (s, _) = draw(&mut p, 110, 10);
        assert!(
            s.lines().next().unwrap().contains(Scope::User.label()),
            "{s}"
        );
    }

    #[test]
    fn it_fits_80_columns_and_every_smaller_size_without_a_panic() {
        let (_f, mut p) = pane();
        let (s, _) = draw(&mut p, 80, 12);
        assert!(s.contains("foo.service") && s.contains("Foo daemon"), "{s}");
        for l in s.lines() {
            assert!(l.width() <= 80, "{l}");
        }
        for (w, h) in [
            (1, 1),
            (5, 3),
            (12, 3),
            (20, 2),
            (30, 4),
            (40, 5),
            (60, 12),
            (200, 3),
        ] {
            let (s, _) = draw(&mut p, w, h);
            for l in s.lines() {
                assert!(l.width() <= usize::from(w), "{l}");
            }
        }
    }

    #[test]
    fn rows_are_coloured_by_state_and_the_cursor_row_is_marked() {
        let (_f, mut p) = pane();
        let theme = th();
        let (s, buf) = draw(&mut p, 110, 10);
        let row_of = |name: &str| s.lines().position(|l| l.contains(name)).unwrap() as u16;
        // the cursor is on foo (failed): the cursor colours win
        let foo = row_of("foo.service");
        assert_eq!(buf[(5, foo)].bg, theme.cursor_bg);
        assert_eq!(buf[(5, foo)].fg, theme.cursor_fg);
        assert_eq!(buf[(5, row_of("ssh.service"))].fg, theme.exec);
        assert_eq!(buf[(5, row_of("sleepy.service"))].fg, theme.hidden);
        assert_eq!(buf[(5, row_of("hangul.service"))].fg, theme.symlink);
        // off the cursor, a failed one is the error colour
        press(&mut p, key(KeyCode::End));
        let (s2, buf2) = draw(&mut p, 110, 10);
        let foo2 = s2.lines().position(|l| l.contains("foo.service")).unwrap() as u16;
        assert_eq!(buf2[(5, foo2)].fg, theme.error);
    }

    #[test]
    fn an_error_is_drawn_in_place_of_the_rows_and_the_loading_state_too() {
        let f = Fake::new(|_| testutil::fail(127, "hdir: systemctl not found"));
        let mut p = ServicesPane::open_every(f, Scope::System, Duration::from_secs(3600));
        let (s, _) = draw(&mut p, 100, 8);
        assert!(s.contains(crate::i18n::t("읽는 중", "Loading")), "{s}");
        wait(&mut p, "the error", |p| p.error().is_some());
        let (s, _) = draw(&mut p, 100, 8);
        assert!(s.contains(p.error().unwrap()), "{s}");
    }

    #[test]
    fn an_empty_list_and_a_filter_that_matches_nothing_say_so() {
        let f = Fake::listing("");
        let mut p = pane_over(&f, Scope::System);
        let (s, _) = draw(&mut p, 80, 8);
        assert!(
            s.contains(crate::i18n::t("서비스가 없음", "No services")),
            "{s}"
        );
        let (_f, mut p) = pane();
        press(&mut p, ch('/'));
        press(&mut p, ch('z'));
        press(&mut p, ch('z'));
        let (s, _) = draw(&mut p, 80, 8);
        assert!(
            s.contains(crate::i18n::t("일치하는 항목 없음", "Nothing matches")),
            "{s}"
        );
        assert!(
            s.contains(&format!("/zz{}", crate::ui::CARET)),
            "the filter being typed: {s}"
        );
    }

    #[test]
    fn hostile_text_is_made_safe() {
        let f = Fake::listing("ok.service loaded active running a\u{1b}[31mred\u{7}\u{9b}x\ttab\n");
        let mut p = pane_over(&f, Scope::System);
        let (s, _) = draw(&mut p, 80, 6);
        assert!(!s.contains('\u{1b}') && !s.contains('\u{7}'), "{s:?}");
        assert!(s.contains("red"), "{s}");
    }

    #[test]
    fn a_wide_description_is_cut_on_a_column_boundary() {
        let (_f, p) = pane();
        let u = p
            .shown()
            .into_iter()
            .find(|u| u.name == "hangul.service")
            .unwrap();
        for w in 20..120 {
            assert_eq!(row_text(u, w).width(), w, "{w}");
        }
    }

    #[test]
    fn the_title_names_the_server_and_the_filter() {
        let f = Fake::listing(&sample()).on_host("prod");
        let mut p = pane_over(&f, Scope::System);
        let (s, _) = draw(&mut p, 100, 8);
        assert!(s.lines().next().unwrap().contains("prod"), "{s}");
        press(&mut p, ch('/'));
        press(&mut p, ch('n'));
        let (s, _) = draw(&mut p, 100, 8);
        assert!(s.lines().next().unwrap().contains("/n"), "the filter: {s}");
    }

    #[test]
    fn the_hint_fits_and_shortens_with_the_width() {
        let long = hint(200, None);
        for key in ["Enter", "t ", "R ", "F6", "/ ", "r "] {
            assert!(long.contains(key), "{long}");
        }
        for w in [20, 40, 60, 80, 100] {
            let h = hint(w, None);
            assert!(h.width() <= w, "{w}: {h}");
        }
        assert!(hint(20, None).contains("Esc"));
    }
}
