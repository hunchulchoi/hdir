//! The Docker pane (HDIR-197): the containers [`crate::docker_run::Lister`]
//! collects, the filter, the sort, the cursor, the keys that ask for an
//! action, and the drawing. The pane never runs docker on the UI thread: the
//! list comes from a worker, and an action runs on one (one at a time).

use crate::spots;
use std::cmp::Ordering;
use std::collections::HashSet;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Line as Text;
use ratatui::widgets::{Block, Borders, Paragraph};

use crate::compare_view::sanitize;
use crate::docker::{Container, Op, State};
use crate::docker_run::{ListResult, Lister, Transport, run_op};
use crate::i18n::t;
use crate::keymap::{Action, Context, Keymap};
use crate::leader::{Cmd, Leader};
use crate::ports_view::is_cursor_action;
use crate::theme::Theme;
use crate::ui::fit_width;

/// What the rows are ordered by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortKey {
    /// Running first, then the stopped ones; by name inside a state.
    State,
    Name,
    Image,
    /// The newest first.
    Created,
}

mod inspect;
mod places;
mod stacks;
pub use inspect::InspectPane;
pub use places::Found;
use stacks::{At, Head, Line, stack_text};

/// What a key asks of the app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    None,
    Close,
    /// A message for the status line.
    Notice(String),
    /// Follow the logs of this container.
    Logs {
        id: String,
        name: String,
    },
    /// All `docker inspect` says of this container.
    Inspect {
        id: String,
        name: String,
    },
    /// Put this on the clipboard.
    Copy(String, bool),
    /// A shell in this container, on the terminal.
    Exec {
        id: String,
        name: String,
    },
    /// Ask before doing `op` (the app asks, then calls `start_op`).
    Ask {
        op: Op,
        id: String,
        name: String,
        image: String,
        /// The container is running (paused, restarting): a remove needs `-f`.
        live: bool,
    },
}

/// What the worker of an action answers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reply {
    pub op: Op,
    pub name: String,
    pub result: Result<String, String>,
}

pub struct DockerPane {
    /// The log of a row, followed inside the window; `None`: the list.
    pub log: Option<crate::follow_view::FollowPane>,
    /// What that log is of, to follow it again once it has ended.
    pub log_of: Option<(String, String)>,
    /// The details of a row, inside the window.
    pub inspect: Option<InspectPane>,
    /// The workers of the details that are still alive.
    inspectors: Arc<()>,
    /// Nerd Font marks in the details (the `icons` setting).
    pub icons: bool,
    transport: Arc<dyn Transport>,
    lister: Lister,
    reply_tx: Sender<Reply>,
    reply_rx: Receiver<Reply>,
    rows: Vec<Container>,
    /// Indexes into `rows` that pass the filter, in the order shown.
    order: Vec<usize>,
    /// The lines of the list: `order` with a line above each stack, without
    /// what is folded.
    lines: Vec<Line>,
    /// `s`: under their stacks, where there are any.
    pub by_stack: bool,
    folded: HashSet<Option<String>>,
    /// What the cursor stood on before the list was empty.
    lost: Option<At>,
    /// A place in `lines`.
    cursor: usize,
    top: usize,
    /// Rows the last drawing showed (what PageUp / PageDown move by).
    page: usize,
    filter: String,
    /// Keys go into the filter.
    typing: bool,
    sort: SortKey,
    reverse: bool,
    /// Docker's own warnings and the lines that were no container.
    notes: Vec<String>,
    error: Option<String>,
    /// No answer yet (since the start, or since `r`).
    loading: bool,
    /// An action runs on a worker; one at a time.
    op_pending: bool,
    /// `o` waits for its answer.
    asked: Option<places::Asked>,
    /// The workers of `o` that are still alive.
    askers: Arc<()>,
    /// What the workers of the list count with.
    readers: Weak<()>,
    /// Full screen asked for (a narrow window shows it full anyway).
    pub full: bool,
}

impl DockerPane {
    /// Ask docker every [`crate::docker_run::LIST_EVERY`].
    pub fn open(t: Arc<dyn Transport>) -> Self {
        Self::open_every(t, crate::docker_run::LIST_EVERY)
    }

    pub fn open_every(t: Arc<dyn Transport>, every: Duration) -> Self {
        Self::open_counted(t, every, &Arc::default())
    }

    /// As [`open_every`](Self::open_every), `readers` counting the list
    /// workers still alive.
    pub fn open_counted(t: Arc<dyn Transport>, every: Duration, readers: &Arc<()>) -> Self {
        let (reply_tx, reply_rx) = mpsc::channel();
        Self {
            log: None,
            log_of: None,
            inspect: None,
            inspectors: Arc::default(),
            icons: false,
            lister: Lister::spawn_counted(Arc::clone(&t), every, readers),
            transport: t,
            reply_tx,
            reply_rx,
            rows: Vec::new(),
            order: Vec::new(),
            lines: Vec::new(),
            by_stack: true,
            folded: HashSet::new(),
            lost: None,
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
            asked: None,
            askers: Arc::default(),
            readers: Arc::downgrade(readers),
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
        let keep = self.at();
        self.loading = false;
        match result {
            Ok(listing) => {
                self.error = None;
                self.rows = listing.containers;
                self.notes = listing.notes;
            }
            Err(e) => {
                self.error = Some(e.message(self.transport.asked_program().as_deref()));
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

    /// Run `op` on container `id` (listed as `name`) on a worker; false when
    /// an earlier one has not answered yet. The id is checked by the command
    /// builder: a bad one comes back as an error reply, nothing is run.
    pub fn start_op(&mut self, op: Op, id: &str, name: &str) -> bool {
        if self.op_pending {
            return false;
        }
        // a container with an action still on its way (the pane was closed
        // meanwhile; the server goes on with it) takes no second one
        let Some(flight) = Flight::claim(self.transport.scope(), id) else {
            return false;
        };
        self.op_pending = true;
        let (tx, t) = (self.reply_tx.clone(), Arc::clone(&self.transport));
        let (id, name) = (id.to_string(), name.to_string());
        std::thread::spawn(move || {
            let _flight = flight;
            // never cancelled: closing the pane does not call a `docker rm`
            // that has gone to the server back
            let never = AtomicBool::new(false);
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                run_op(&*t, op, &id, &never)
            }))
            .unwrap_or_else(|_| {
                Err(crate::i18n::t("실행 중 내부 오류", "internal error while running it").into())
            });
            let _ = tx.send(Reply { op, name, result });
        });
        true
    }

    /// Out of sight: no asking for the list until it shows again.
    pub fn set_paused(&mut self, paused: bool) {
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

    /// The container under the cursor; none on the line of a stack.
    pub fn selected(&self) -> Option<&Container> {
        match self.lines.get(self.cursor)? {
            Line::One(i) => Some(&self.rows[*i]),
            Line::Stack(_) => None,
        }
    }

    /// The containers that pass the filter, in order, the folded ones too.
    pub fn shown(&self) -> Vec<&Container> {
        self.order.iter().map(|&i| &self.rows[i]).collect()
    }

    pub fn filter(&self) -> &str {
        &self.filter
    }

    pub fn typing(&self) -> bool {
        let search = (self.inspect.as_ref()).and_then(|p| p.view.as_ref());
        self.typing || search.is_some_and(crate::fold_view::FoldView::typing)
    }

    pub fn sort(&self) -> (SortKey, bool) {
        (self.sort, self.reverse)
    }

    /// Order and filter the rows; the cursor stays on what it was on.
    fn rebuild(&mut self, keep: Option<At>) {
        let needle = self.filter.to_lowercase();
        let mut order: Vec<usize> = (0..self.rows.len())
            .filter(|&i| matches(&self.rows[i], &needle))
            .collect();
        order.sort_by(|&a, &b| compare(&self.rows[a], &self.rows[b], self.sort));
        if self.reverse {
            order.reverse();
        }
        self.order = order;
        self.lay_out(keep);
    }

    pub fn key(&mut self, key: KeyEvent, km: &Keymap) -> Outcome {
        if self.inspect.is_some() {
            return self.inspect_key(key, km);
        }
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
                Some(
                    Action::Enter
                        | Action::View
                        | Action::Cancel
                        | Action::Delete
                        | Action::Quit
                        | Action::Docker
                )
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
            Some(Action::End) => self.cursor = self.lines.len().saturating_sub(1),
            Some(Action::Enter) => return self.enter(),
            Some(Action::View) => return self.inspect_request(),
            Some(Action::Delete) => return self.remove_request(),
            Some(Action::Quit | Action::Docker) => return Outcome::Close,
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
            KeyCode::Char('s') => self.toggle_stacks(),
            KeyCode::Char('o') => self.ask_places(),
            KeyCode::Char('f') => {
                self.full = !self.full;
                Outcome::None
            }
            KeyCode::Esc => self.back(),
            KeyCode::Char('q') => Outcome::Close,
            code => return self.asks(code),
        };
        Some(out)
    }

    /// What a key for one container asks for, or why it does nothing:
    /// nothing is changed by finding out.
    fn asks(&self, code: KeyCode) -> Option<Outcome> {
        Some(match code {
            KeyCode::Char('t' | ' ') => self.toggle_request(),
            KeyCode::F(2) => self.start_request(),
            KeyCode::F(3) | KeyCode::Char('i') => self.inspect_request(),
            KeyCode::F(4) => self.stop_request(),
            KeyCode::Char('R') | KeyCode::F(5) => self.restart_request(),
            KeyCode::F(6) => self.exec_request(),
            KeyCode::Char('d') | KeyCode::F(8) | KeyCode::Delete => self.remove_request(),
            _ => return None,
        })
    }

    /// Why a command of the leader menu does nothing now.
    pub fn why_not(&self, cmd: Cmd) -> Option<String> {
        let out = match cmd {
            Cmd::Letter('o') => return self.why_no_places(),
            Cmd::Letter('s') => return self.why_no_stacks(),
            Cmd::Action(Action::Delete) => Some(self.remove_request()),
            Cmd::Action(Action::Enter) => return self.why_no_enter(),
            Cmd::Action(Action::View) => Some(self.inspect_request()),
            _ => cmd.key_code().and_then(|code| self.asks(code)),
        };
        notice_of(out?)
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
            t("컨테이너가 없음", "No containers").into()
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
        let keep = self.at();
        self.filter = f;
        self.rebuild(keep);
    }

    fn move_by(&mut self, d: isize) {
        let last = self.lines.len().saturating_sub(1);
        self.cursor = self.cursor.saturating_add_signed(d).min(last);
    }

    /// `>` and `<`: the next and the previous sort key, each in its own
    /// natural order.
    fn step_sort(&mut self, by: isize) -> Outcome {
        const KEYS: [SortKey; 4] = [
            SortKey::State,
            SortKey::Name,
            SortKey::Image,
            SortKey::Created,
        ];
        let at = KEYS.iter().position(|&k| k == self.sort).unwrap_or(0) as isize;
        let keep = self.at();
        self.sort = KEYS[(at + by).rem_euclid(KEYS.len() as isize) as usize];
        self.reverse = false;
        self.rebuild(keep);
        Outcome::None
    }

    /// `=`: the other direction.
    fn reverse_sort(&mut self) -> Outcome {
        let keep = self.at();
        self.reverse = !self.reverse;
        self.rebuild(keep);
        Outcome::None
    }

    fn logs_request(&self) -> Outcome {
        match self.selected() {
            Some(c) => Outcome::Logs {
                id: c.id.clone(),
                name: c.name.clone(),
            },
            None => Outcome::Notice(self.no_rows()),
        }
    }

    /// The question for `op` on the container under the cursor, unless an
    /// action still runs.
    fn ask(&self, op: Op, live: impl Fn(&Container) -> bool) -> Outcome {
        let Some(c) = self.selected() else {
            return self.on_a_stack();
        };
        if self.op_pending {
            return Outcome::Notice(busy().into());
        }
        Outcome::Ask {
            op,
            id: c.id.clone(),
            name: c.name.clone(),
            image: c.image.clone(),
            live: live(c),
        }
    }

    /// Start what stands still, stop what runs.
    fn toggle_request(&self) -> Outcome {
        match self.selected() {
            Some(c) if c.state.is_live() => self.stop_request(),
            _ => self.start_request(),
        }
    }

    fn start_request(&self) -> Outcome {
        match self.selected() {
            Some(c) if c.state.is_live() => {
                Outcome::Notice(t("이미 실행 중임", "It is already running").into())
            }
            _ => self.ask(Op::Start, |_| false),
        }
    }

    fn stop_request(&self) -> Outcome {
        match self.selected() {
            Some(c) if !c.state.is_live() => {
                Outcome::Notice(t("실행 중이 아님", "It is not running").into())
            }
            _ => self.ask(Op::Stop, |_| true),
        }
    }

    fn restart_request(&self) -> Outcome {
        self.ask(Op::Restart, |c| c.state.is_live())
    }

    /// Remove: a container that is live needs `rm -f`, which the question
    /// says out loud.
    fn remove_request(&self) -> Outcome {
        match self.selected() {
            Some(c) if c.state.is_live() => self.ask(Op::RemoveForce, |_| true),
            _ => self.ask(Op::Remove, |_| false),
        }
    }

    fn exec_request(&self) -> Outcome {
        match self.selected() {
            Some(c) if c.state == State::Running => Outcome::Exec {
                id: c.id.clone(),
                name: c.name.clone(),
            },
            Some(_) => Outcome::Notice(
                t(
                    "실행 중인 컨테이너에서만 셸을 열 수 있음",
                    "A shell opens only in a running container",
                )
                .into(),
            ),
            None => self.on_a_stack(),
        }
    }
}

/// The (docker, container) pairs an action is on its way for. Shared by
/// every pane: a pane opened after another was closed sees what it left.
static IN_FLIGHT: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());

/// The claim on a container; let go when the action ends, however it ends.
struct Flight((String, String));

impl Flight {
    fn claim(scope: String, id: &str) -> Option<Flight> {
        let mut all = IN_FLIGHT.lock().unwrap_or_else(|e| e.into_inner());
        let key = (scope, id.to_string());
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

/// The reason, when what a key would ask for is one.
fn notice_of(out: Outcome) -> Option<String> {
    match out {
        Outcome::Notice(why) => Some(why),
        _ => None,
    }
}

pub fn busy() -> &'static str {
    t(
        "앞선 요청이 아직 끝나지 않음",
        "The last request has not finished yet",
    )
}

fn state_rank(s: State) -> u8 {
    match s {
        State::Running => 0,
        State::Restarting => 1,
        State::Paused => 2,
        State::Created => 3,
        State::Exited => 4,
        State::Dead => 5,
        State::Removing => 6,
        State::Other => 7,
    }
}

fn compare(a: &Container, b: &Container, key: SortKey) -> Ordering {
    let name = |c: &Container| c.name.to_lowercase();
    let by_name = || name(a).cmp(&name(b)).then_with(|| a.id.cmp(&b.id));
    match key {
        SortKey::State => state_rank(a.state)
            .cmp(&state_rank(b.state))
            .then_with(by_name),
        SortKey::Name => by_name(),
        SortKey::Image => a
            .image
            .to_lowercase()
            .cmp(&b.image.to_lowercase())
            .then_with(by_name),
        SortKey::Created => b.created.cmp(&a.created).then_with(by_name),
    }
}

/// Whether the container shows for the filter (`needle` is lowercase): its
/// name, image, id, ports, status or stack contains it.
pub fn matches(c: &Container, needle: &str) -> bool {
    needle.is_empty()
        || [&c.name, &c.image, &c.id, &c.ports, &c.status]
            .into_iter()
            .chain(&c.stack)
            .any(|f| f.to_lowercase().contains(needle))
}

/// The key hint for the footer, as many keys as `width` columns hold. With a
/// leader menu the F keys are named by their way in it, which every terminal
/// sends.
pub fn hint(width: usize, leader: Option<&Leader>) -> String {
    let fkey = |n: u8| {
        leader
            .and_then(|l| l.fkey_text(Context::Docker, n))
            .unwrap_or_else(|| format!("F{n}"))
    };
    let mut items = vec![
        (7, "Enter".into(), t("로그", "logs")),
        (9, "f".into(), t("전체", "full")),
        (2, "/".into(), t("거르기", "filter")),
        (3, "t".into(), t("시작/중지", "start/stop")),
        (4, "o".into(), t("폴더", "folder")),
        (5, "R".into(), t("재시작", "restart")),
        (6, "s".into(), t("스택", "stacks")),
        (8, "i".into(), t("자세히", "details")),
        (8, fkey(6), t("셸", "shell")),
        (10, "d".into(), t("삭제", "rm")),
        (11, "< > =".into(), t("정렬", "sort")),
        (12, "r".into(), t("새로고침", "refresh")),
        (0, "Esc".into(), t("닫기", "close")),
    ];
    if let Some(c) = leader.and_then(|l| l.keys.first()) {
        items.insert(1, (1, c.to_string(), t("메뉴", "menu")));
    }
    crate::toolwin::hint_line(&items, width, true)
}

/// The columns of a row that is `width` wide: what there is no room for is
/// left out, so that the name can be read.
struct Cols {
    id: bool,
    name: usize,
    image: usize,
    status: usize,
}

/// Narrower than this the id is left out (`/` finds it all the same).
const ID_FROM: usize = 100;
/// Narrower than this the image and the ports, too.
const IMAGE_FROM: usize = 60;

fn cols_for(width: usize) -> Cols {
    let id = width >= ID_FROM;
    // the marker and the gaps (and the id with its own) are fixed
    let rest = width.saturating_sub(if id { 17 } else { 4 });
    if width < IMAGE_FROM {
        let status = (rest * 40 / 100).clamp(6, 22);
        return Cols {
            id,
            name: rest.saturating_sub(status).max(6),
            image: 0,
            status,
        };
    }
    Cols {
        id,
        name: (rest * 28 / 100).clamp(6, 36),
        image: (rest * 22 / 100).clamp(6, 30),
        status: (rest * 24 / 100).clamp(8, 24),
    }
}

/// `under`: below the line of a stack, set in a little.
fn line_of(cells: [&str; 5], width: usize, under: bool) -> String {
    let lead = if under { "   " } else { " " };
    let c = cols_for(width.saturating_sub(lead.len() - 1));
    let [id, name, image, status, ports] = cells.map(sanitize);
    let mut text = lead.to_string();
    if c.id {
        text += &format!("{} ", fit_width(&id, 12));
    }
    text += &format!("{} ", fit_width(&name, c.name));
    if c.image > 0 {
        text += &format!("{} ", fit_width(&image, c.image));
    }
    text += &fit_width(&status, c.status);
    if c.image > 0 {
        text += &format!(" {ports}");
    }
    fit_width(&text, width)
}

/// One row as text, exactly `width` columns.
pub fn row_text(c: &Container, width: usize, under: bool) -> String {
    let id = c.id.get(..12).unwrap_or(&c.id);
    line_of([id, &c.name, &c.image, &c.status, &c.ports], width, under)
}

fn header_text(width: usize, under: bool) -> String {
    line_of(["ID", "NAME", "IMAGE", "STATUS", "PORTS"], width, under)
}

fn sort_label(k: SortKey) -> &'static str {
    match k {
        SortKey::State => t("상태", "state"),
        SortKey::Name => t("이름", "name"),
        SortKey::Image => t("이미지", "image"),
        SortKey::Created => t("생성", "created"),
    }
}

/// The count, the filter, the sort and the state, for a title.
pub fn summary(p: &DockerPane) -> String {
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

fn title_text(p: &DockerPane, width: usize) -> String {
    let host = p
        .host()
        .map_or(String::new(), |h| format!(" · {}", sanitize(&h)));
    fit_width(&format!(" Docker{host}: {} ", summary(p)), width)
}

/// The colour of a row by what the container is doing.
fn row_color(c: &Container, theme: &Theme) -> Color {
    if c.status.to_lowercase().contains("unhealthy") {
        return theme.error;
    }
    match c.state {
        State::Running => theme.exec,
        State::Paused | State::Restarting => theme.symlink,
        State::Created | State::Exited | State::Dead | State::Removing => theme.hidden,
        State::Other => theme.fg,
    }
}

pub fn render(frame: &mut Frame, area: Rect, pane: &mut DockerPane, theme: &Theme, hint: &str) {
    let area = area.intersection(frame.area());
    if area.width == 0 || area.height == 0 {
        return;
    }
    if pane.inspect.is_some() {
        pane.render_inspect(frame, area, theme, hint);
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
    // (fewer lines than there were: no empty room below them)
    pane.top = pane.top.min(pane.lines.len().saturating_sub(body));
    if pane.cursor < pane.top {
        pane.top = pane.cursor;
    } else if body > 0 && pane.cursor >= pane.top + body {
        pane.top = pane.cursor + 1 - body;
    }
    let grouped = pane.grouped();
    let mut lines: Vec<Text> = Vec::with_capacity(inner.height.into());
    lines.push(Text::styled(
        header_text(w, grouped),
        base.add_modifier(Modifier::BOLD),
    ));
    let list = spots::rows(inner, 1, body);
    spots::note_lines(list, pane.top, pane.cursor, pane.lines.len());
    for pos in pane.top..(pane.top + body).min(pane.lines.len()) {
        let (text, colour, weight) = match &pane.lines[pos] {
            Line::One(i) => {
                let c = &pane.rows[*i];
                (
                    row_text(c, w, grouped),
                    row_color(c, theme),
                    Modifier::empty(),
                )
            }
            Line::Stack(head) => (stack_text(head, w), head.colour(theme), Modifier::BOLD),
        };
        let style = if pos == pane.cursor {
            Style::default().fg(theme.cursor_fg).bg(theme.cursor_bg)
        } else {
            Style::default().fg(colour).bg(theme.preview_bg)
        };
        lines.push(Text::styled(text, style.add_modifier(weight)));
    }
    if pane.order.is_empty() {
        let mut msgs: Vec<String> = Vec::new();
        msgs.push(pane.no_rows());
        msgs.extend(pane.notes.iter().cloned());
        for m in msgs.iter().take(body) {
            lines.push(Text::styled(
                fit_width(&format!(" {}", sanitize(m)), w),
                base,
            ));
        }
    }
    while lines.len() < body + 1 {
        lines.push(Text::styled(" ".repeat(w), base));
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
    lines.push(Text::styled(fit_width(&foot, w), bar));
    lines.truncate(inner.height.into());
    frame.render_widget(Paragraph::new(lines), inner);
}

#[cfg(test)]
mod tests {
    use super::*;

    mod inspect;
    mod stack;

    use crate::docker_run::fake::Fake;
    use crate::keymap::Keymap;
    use crate::testutil;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::crossterm::event::{KeyCode, KeyModifiers};
    use std::time::Instant;
    use unicode_width::UnicodeWidthStr;

    fn km() -> Keymap {
        Keymap::preset("mdir").unwrap()
    }

    fn th() -> Theme {
        crate::theme::builtin("mdir").unwrap()
    }

    fn id(c: char) -> String {
        c.to_string().repeat(64)
    }

    fn line(c: char, name: &str, image: &str, state: &str, status: &str, ports: &str) -> String {
        format!(
            "{{\"ID\":\"{}\",\"Names\":\"{name}\",\"Image\":\"{image}\",\"State\":\"{state}\",\
\"Status\":\"{status}\",\"Ports\":\"{ports}\",\"CreatedAt\":\"2024-05-0{} 10:00:00 +0900 KST\"}}\n",
            id(c),
            c as u8 - b'a' + 1
        )
    }

    /// web (running), db (exited), 한글앱 (paused), job (created).
    fn sample() -> String {
        [
            line(
                'a',
                "web",
                "nginx:latest",
                "running",
                "Up 2 hours",
                "0.0.0.0:8080->80/tcp",
            ),
            line(
                'b',
                "db",
                "postgres:16",
                "exited",
                "Exited (0) 3 days ago",
                "",
            ),
            line(
                'c',
                "한글앱",
                "node:22",
                "paused",
                "Up 1 hour (Paused)",
                "3000/tcp",
            ),
            line('d', "job", "alpine", "created", "Created", ""),
        ]
        .concat()
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn ch(c: char) -> KeyEvent {
        key(KeyCode::Char(c))
    }

    fn wait(p: &mut DockerPane, what: &str, ok: impl Fn(&DockerPane) -> bool) {
        let start = Instant::now();
        while !ok(p) {
            assert!(start.elapsed() < Duration::from_secs(30), "{what}");
            p.tick();
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn wait_unread(p: &DockerPane) {
        let start = Instant::now();
        while p.lister.rx.waiting() == 0 {
            assert!(start.elapsed() < Duration::from_secs(30), "no answer");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn pane_over(f: &Arc<Fake>) -> DockerPane {
        let mut p = DockerPane::open_every(f.clone(), Duration::from_secs(3600));
        wait(&mut p, "the list", |p| !p.loading());
        p
    }

    fn pane() -> (Arc<Fake>, DockerPane) {
        let f = Fake::listing(&sample());
        let p = pane_over(&f);
        (f, p)
    }

    fn names(p: &DockerPane) -> Vec<String> {
        p.shown().iter().map(|c| c.name.clone()).collect()
    }

    fn press(p: &mut DockerPane, k: KeyEvent) -> Outcome {
        p.key(k, &km())
    }

    fn cursor_to(p: &mut DockerPane, name: &str) {
        press(p, key(KeyCode::Home));
        for _ in 0..10 {
            if p.selected().is_some_and(|c| c.name == name) {
                return;
            }
            press(p, key(KeyCode::Down));
        }
        panic!("no {name}");
    }

    // ---- the list

    #[test]
    fn the_list_comes_from_a_worker_with_the_running_ones_first() {
        let f = Fake::listing(&sample());
        let mut p = DockerPane::open_every(f.clone(), Duration::from_secs(3600));
        assert!(p.loading(), "asked, not answered yet");
        wait(&mut p, "the list", |p| !p.loading());
        // running, then paused, then created, then exited
        assert_eq!(names(&p), ["web", "한글앱", "job", "db"]);
        assert_eq!(p.selected().unwrap().name, "web");
        assert_eq!(p.error(), None);
        assert_eq!(
            f.calls.lock().unwrap()[0][..2],
            ["ps".to_string(), "-a".into()]
        );
    }

    #[test]
    fn the_list_is_asked_again_by_itself() {
        let f = Fake::listing(&sample());
        let mut p = DockerPane::open_every(f.clone(), Duration::from_millis(10));
        wait(&mut p, "three asks", |_| f.ps_calls() >= 3);
    }

    #[test]
    fn the_cursor_stays_on_its_container_when_the_list_changes() {
        let list = Arc::new(std::sync::Mutex::new(sample()));
        let l2 = Arc::clone(&list);
        let f = Fake::new(move |_| testutil::ok(&l2.lock().unwrap()));
        let mut p = pane_over(&f);
        cursor_to(&mut p, "db");
        // a new container that sorts before it appears
        let more = format!(
            "{}{}",
            sample(),
            line('e', "api", "x", "running", "Up 1 minute", "")
        );
        *list.lock().unwrap() = more;
        p.refresh();
        wait(&mut p, "five rows", |p| p.shown().len() == 5);
        assert_eq!(p.selected().unwrap().name, "db");
        // the one it stood on is gone: the cursor stays inside the list
        *list.lock().unwrap() = line('a', "web", "i", "running", "Up", "");
        p.refresh();
        wait(&mut p, "one row", |p| p.shown().len() == 1);
        assert_eq!(p.selected().unwrap().name, "web");
    }

    #[test]
    fn a_denied_socket_shows_the_reason_and_no_rows_until_it_works() {
        let ok = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let ok2 = Arc::clone(&ok);
        let list = sample();
        let f = Fake::new(move |_| {
            if ok2.load(std::sync::atomic::Ordering::SeqCst) {
                testutil::ok(&list)
            } else {
                testutil::fail(
                    1,
                    "permission denied while trying to connect to the Docker daemon socket",
                )
            }
        });
        let mut p = pane_over(&f);
        assert!(p.shown().is_empty());
        let why = p.error().expect("a reason").to_string();
        assert!(why.contains("docker"), "{why}");
        ok.store(true, std::sync::atomic::Ordering::SeqCst);
        p.refresh();
        wait(&mut p, "rows", |p| !p.shown().is_empty());
        assert_eq!(p.error(), None);
    }

    #[test]
    fn a_failed_ask_after_a_good_one_keeps_the_rows_and_says_why() {
        let bad = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let bad2 = Arc::clone(&bad);
        let list = sample();
        let f = Fake::new(move |_| {
            if bad2.load(std::sync::atomic::Ordering::SeqCst) {
                testutil::fail(1, "Error response from daemon: busy")
            } else {
                testutil::ok(&list)
            }
        });
        let mut p = pane_over(&f);
        bad.store(true, std::sync::atomic::Ordering::SeqCst);
        p.refresh();
        wait(&mut p, "the error", |p| p.error().is_some());
        assert_eq!(p.error(), Some("Error response from daemon: busy"));
        assert_eq!(p.shown().len(), 4, "what was known stays");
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
                if !(a.first().map(String::as_str) == Some("ps")) {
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
                    1 => testutil::fail(
                        1,
                        "permission denied while trying to connect to the Docker daemon socket",
                    ),
                    _ => testutil::fail(1, "Error response: busy"),
                }
            }
        });
        let mut p = DockerPane::open_every(f.clone(), Duration::from_millis(1));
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
    fn a_missing_docker_is_a_message_not_a_crash() {
        let f = Fake::new(|_| testutil::fail(127, "hdir: docker not found"));
        let p = pane_over(&f);
        assert!(p.shown().is_empty());
        assert!(
            p.error()
                .is_some_and(|m| m.to_lowercase().contains("docker"))
        );
    }

    #[test]
    fn the_host_is_the_transport_s() {
        let f = Fake::listing("").on_host("prod");
        let p = DockerPane::open_every(f, Duration::from_secs(3600));
        assert_eq!(p.host().as_deref(), Some("prod"));
    }

    // ---- sort and filter

    #[test]
    fn the_sort_keys_step_through_name_image_created_and_reverse() {
        let (_f, mut p) = pane();
        assert_eq!(p.sort(), (SortKey::State, false));
        press(&mut p, ch('>'));
        assert_eq!(p.sort(), (SortKey::Name, false));
        assert_eq!(names(&p), ["db", "job", "web", "한글앱"]);
        press(&mut p, ch('='));
        assert_eq!(p.sort(), (SortKey::Name, true));
        assert_eq!(names(&p), ["한글앱", "web", "job", "db"]);
        press(&mut p, ch('>'));
        assert_eq!(p.sort(), (SortKey::Image, false));
        assert_eq!(names(&p), ["job", "web", "한글앱", "db"]);
        press(&mut p, ch('>'));
        assert_eq!(p.sort(), (SortKey::Created, false));
        assert_eq!(names(&p), ["job", "한글앱", "db", "web"], "newest first");
        press(&mut p, ch('>'));
        assert_eq!(p.sort().0, SortKey::State);
        press(&mut p, ch('<'));
        assert_eq!(p.sort().0, SortKey::Created);
    }

    #[test]
    fn the_cursor_follows_its_container_through_a_sort() {
        let (_f, mut p) = pane();
        cursor_to(&mut p, "db");
        press(&mut p, ch('>'));
        assert_eq!(p.selected().unwrap().name, "db");
        press(&mut p, ch('='));
        assert_eq!(p.selected().unwrap().name, "db");
    }

    #[test]
    fn typing_filters_by_name_image_id_ports_and_status() {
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
        assert_eq!(p.shown().len(), 4);
        for (text, want) in [
            ("/NGINX", vec!["web"]),
            ("/DB", vec!["db"]),
            ("/한글", vec!["한글앱"]),
            ("/8080", vec!["web"]),
            ("/paused", vec!["한글앱"]),
            ("/exited", vec!["db"]),
            ("/bbbbbb", vec!["db"]),
        ] {
            press(&mut p, key(KeyCode::Esc));
            for c in text.chars() {
                press(&mut p, ch(c));
            }
            assert_eq!(names(&p), want, "{text}");
        }
        // Enter keeps the filter and gives the keys back
        press(&mut p, key(KeyCode::Enter));
        assert!(!p.typing());
        assert_eq!(p.filter(), "bbbbbb");
        assert_eq!(names(&p), ["db"]);
    }

    #[test]
    fn backspace_edits_the_filter_and_ends_typing_when_it_is_empty() {
        let (_f, mut p) = pane();
        press(&mut p, ch('/'));
        assert!(p.typing());
        press(&mut p, ch('w'));
        press(&mut p, ch('x'));
        assert!(p.shown().is_empty());
        press(&mut p, key(KeyCode::Backspace));
        assert_eq!(names(&p), ["web"]);
        press(&mut p, key(KeyCode::Backspace));
        press(&mut p, key(KeyCode::Backspace));
        assert!(!p.typing());
        assert_eq!(p.shown().len(), 4);
    }

    // ---- the keys

    fn ask(op: Op, name: &str, live: bool) -> Outcome {
        Outcome::Ask {
            op,
            id: id(match name {
                "web" => 'a',
                "db" => 'b',
                "한글앱" => 'c',
                _ => 'd',
            }),
            name: name.into(),
            image: match name {
                "web" => "nginx:latest",
                "db" => "postgres:16",
                "한글앱" => "node:22",
                _ => "alpine",
            }
            .into(),
            live,
        }
    }

    #[test]
    fn enter_asks_for_the_logs_of_the_container_under_the_cursor() {
        let (_f, mut p) = pane();
        assert_eq!(
            press(&mut p, key(KeyCode::Enter)),
            Outcome::Logs {
                id: id('a'),
                name: "web".into()
            }
        );
        cursor_to(&mut p, "db");
        assert_eq!(
            press(&mut p, key(KeyCode::Enter)),
            Outcome::Logs {
                id: id('b'),
                name: "db".into()
            }
        );
    }

    #[test]
    fn start_stop_restart_ask_first_and_only_where_they_make_sense() {
        let (_f, mut p) = pane();
        // web runs
        assert_eq!(
            press(&mut p, key(KeyCode::F(4))),
            ask(Op::Stop, "web", true)
        );
        assert_eq!(
            press(&mut p, key(KeyCode::F(5))),
            ask(Op::Restart, "web", true)
        );
        assert!(matches!(
            press(&mut p, key(KeyCode::F(2))),
            Outcome::Notice(_)
        ));
        cursor_to(&mut p, "db");
        assert_eq!(
            press(&mut p, key(KeyCode::F(2))),
            ask(Op::Start, "db", false)
        );
        assert_eq!(
            press(&mut p, key(KeyCode::F(5))),
            ask(Op::Restart, "db", false)
        );
        assert!(matches!(
            press(&mut p, key(KeyCode::F(4))),
            Outcome::Notice(_)
        ));
        // a paused one is live: it can be stopped
        cursor_to(&mut p, "한글앱");
        assert_eq!(
            press(&mut p, key(KeyCode::F(4))),
            ask(Op::Stop, "한글앱", true)
        );
    }

    #[test]
    fn the_letters_every_pane_has_ask_the_same() {
        let (_f, mut p) = pane();
        for c in ['t', ' '] {
            assert_eq!(press(&mut p, ch(c)), ask(Op::Stop, "web", true));
        }
        assert_eq!(press(&mut p, ch('R')), ask(Op::Restart, "web", true));
        assert_eq!(press(&mut p, ch('d')), ask(Op::RemoveForce, "web", true));
        cursor_to(&mut p, "db");
        assert_eq!(press(&mut p, ch('t')), ask(Op::Start, "db", false));
        assert_eq!(press(&mut p, ch('d')), ask(Op::Remove, "db", false));
    }

    #[test]
    fn removing_a_running_container_asks_for_force_and_a_stopped_one_does_not() {
        let (_f, mut p) = pane();
        assert_eq!(
            press(&mut p, key(KeyCode::F(8))),
            ask(Op::RemoveForce, "web", true)
        );
        assert_eq!(
            press(&mut p, key(KeyCode::Delete)),
            ask(Op::RemoveForce, "web", true)
        );
        cursor_to(&mut p, "db");
        assert_eq!(
            press(&mut p, key(KeyCode::F(8))),
            ask(Op::Remove, "db", false)
        );
        cursor_to(&mut p, "job");
        assert_eq!(
            press(&mut p, key(KeyCode::F(8))),
            ask(Op::Remove, "job", false)
        );
    }

    #[test]
    fn a_shell_is_for_a_running_container_only() {
        let (_f, mut p) = pane();
        assert_eq!(
            press(&mut p, key(KeyCode::F(6))),
            Outcome::Exec {
                id: id('a'),
                name: "web".into()
            }
        );
        cursor_to(&mut p, "db");
        assert!(matches!(
            press(&mut p, key(KeyCode::F(6))),
            Outcome::Notice(_)
        ));
        cursor_to(&mut p, "한글앱");
        assert!(
            matches!(press(&mut p, key(KeyCode::F(6))), Outcome::Notice(_)),
            "docker exec refuses a paused container"
        );
    }

    #[test]
    fn with_nothing_listed_the_action_keys_only_say_why() {
        let f = Fake::listing("");
        let mut p = pane_over(&f);
        for k in [
            KeyCode::Enter,
            KeyCode::F(2),
            KeyCode::F(4),
            KeyCode::F(5),
            KeyCode::F(6),
            KeyCode::F(8),
        ] {
            let why = Outcome::Notice("컨테이너가 없음".into());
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
    fn a_letter_the_config_made_a_delete_key_asks_too() {
        let cfg: crate::keymap::KeysConfig =
            toml::from_str("bind = { delete = [\"f8\", \"x\"] }").unwrap();
        let (km, warnings) = crate::keymap::build(&cfg);
        assert!(warnings.is_empty(), "{warnings:?}");
        let (_f, mut p) = pane();
        let by_f8 = p.key(key(KeyCode::F(8)), &km);
        assert!(matches!(by_f8, Outcome::Ask { .. }), "{by_f8:?}");
        assert_eq!(p.key(ch('x'), &km), by_f8);
    }

    #[test]
    fn the_cursor_keys_move_and_stop_at_the_ends() {
        let (_f, mut p) = pane();
        press(&mut p, key(KeyCode::Down));
        assert_eq!(p.selected().unwrap().name, "한글앱");
        press(&mut p, key(KeyCode::End));
        assert_eq!(p.selected().unwrap().name, "db");
        press(&mut p, key(KeyCode::Down));
        assert_eq!(p.selected().unwrap().name, "db");
        press(&mut p, key(KeyCode::Home));
        press(&mut p, key(KeyCode::Up));
        assert_eq!(p.selected().unwrap().name, "web");
    }

    // ---- actions on a worker

    #[test]
    fn an_action_runs_on_a_worker_one_at_a_time_and_the_list_is_asked_again_after() {
        let gate = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let g2 = Arc::clone(&gate);
        let list = sample();
        let f = Fake::new(move |a| {
            if a[0] == "stop" {
                while g2.load(std::sync::atomic::Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(2));
                }
                testutil::ok("web\n")
            } else if a[0] == "ps" {
                testutil::ok(&list)
            } else {
                testutil::fail(1, "nope")
            }
        });
        let mut p = pane_over(&f);
        assert!(p.start_op(Op::Stop, &id('a'), "web"));
        assert!(p.busy());
        assert!(!p.start_op(Op::Restart, &id('a'), "web"), "one at a time");
        gate.store(false, std::sync::atomic::Ordering::SeqCst);
        let start = Instant::now();
        let reply = loop {
            if let Some(r) = p.take_reply() {
                break r;
            }
            assert!(start.elapsed() < Duration::from_secs(30));
            std::thread::sleep(Duration::from_millis(2));
        };
        assert_eq!(
            reply,
            Reply {
                op: Op::Stop,
                name: "web".into(),
                result: Ok("web".into())
            }
        );
        assert!(!p.busy());
        assert_eq!(
            f.actions(),
            vec![vec!["stop".to_string(), "--".into(), id('a')]]
        );
        wait(&mut p, "the list is asked again", |_| f.ps_calls() >= 2);
        // a failure is a reply too
        assert!(p.start_op(Op::Remove, &id('b'), "db"));
        let start = Instant::now();
        let r = loop {
            if let Some(r) = p.take_reply() {
                break r;
            }
            assert!(start.elapsed() < Duration::from_secs(30));
            std::thread::sleep(Duration::from_millis(2));
        };
        assert_eq!(r.result, Err("nope".to_string()));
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
            use std::sync::atomic::Ordering::SeqCst;
            if a[0] == "ps" {
                return testutil::ok("");
            }
            if self.panics {
                panic!("a worker bug");
            }
            while self.gate.load(SeqCst) {
                std::thread::sleep(Duration::from_millis(2));
            }
            self.cancelled.store(cancel.load(SeqCst), SeqCst);
            self.done.store(true, SeqCst);
            testutil::ok("x\n")
        }
        fn stream(&self, _a: &[String]) -> Result<crate::session::Stream, String> {
            Err(String::new())
        }
        fn tty_argv(
            &self,
            _a: &[String],
        ) -> Result<Vec<std::ffi::OsString>, crate::docker::DockerError> {
            Ok(vec![])
        }
        fn host(&self) -> Option<String> {
            None
        }
        fn asked_program(&self) -> Option<String> {
            None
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
        use std::sync::atomic::Ordering::SeqCst;
        let (g, gate) = gated(false);
        let mut a = DockerPane::open_every(g.clone(), Duration::from_secs(3600));
        assert!(a.start_op(Op::Remove, &id('a'), "web"));
        drop(a);
        let mut b = DockerPane::open_every(g.clone(), Duration::from_secs(3600));
        assert!(
            !b.start_op(Op::Remove, &id('a'), "web"),
            "still outstanding"
        );
        assert!(!b.start_op(Op::Stop, &id('a'), "web"), "any action on it");
        assert!(b.start_op(Op::Remove, &id('b'), "db"), "another container");
        gate.store(false, SeqCst);
        let start = Instant::now();
        while !g.done.load(SeqCst) {
            assert!(start.elapsed() < Duration::from_secs(30));
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(!g.cancelled.load(SeqCst), "it ran to its end");
        // once it has ended the container may be acted on again
        let start = Instant::now();
        let mut c = DockerPane::open_every(g.clone(), Duration::from_secs(3600));
        while !c.start_op(Op::Stop, &id('a'), "web") {
            assert!(start.elapsed() < Duration::from_secs(30));
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn an_action_thread_that_panics_still_answers_and_frees_the_pane() {
        let (g, _gate) = gated(true);
        let mut p = DockerPane::open_every(g, Duration::from_secs(3600));
        assert!(p.start_op(Op::Stop, &id('c'), "web"));
        let start = Instant::now();
        let r = loop {
            if let Some(r) = p.take_reply() {
                break r;
            }
            assert!(start.elapsed() < Duration::from_secs(30));
            std::thread::sleep(Duration::from_millis(2));
        };
        assert!(r.result.is_err());
        assert!(!p.busy());
        assert!(
            p.start_op(Op::Stop, &id('c'), "web"),
            "the container is free again"
        );
    }

    #[test]
    fn a_paused_pane_stops_asking_for_the_list() {
        let f = Fake::listing(&sample());
        let mut p = DockerPane::open_every(f.clone(), Duration::from_millis(10));
        wait(&mut p, "the list", |p| !p.loading());
        p.set_paused(true);
        std::thread::sleep(Duration::from_millis(100));
        let n = f.ps_calls();
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(f.ps_calls(), n);
        p.set_paused(false);
        wait(&mut p, "asks again", |_| f.ps_calls() > n);
    }

    #[test]
    fn an_action_on_a_bad_id_never_reaches_docker() {
        let (f, mut p) = pane();
        assert!(p.start_op(Op::Remove, "--all", "evil"));
        let start = Instant::now();
        let r = loop {
            if let Some(r) = p.take_reply() {
                break r;
            }
            assert!(start.elapsed() < Duration::from_secs(30));
            std::thread::sleep(Duration::from_millis(2));
        };
        assert!(r.result.is_err());
        assert!(f.actions().is_empty());
    }

    // ---- drawing

    fn draw(p: &mut DockerPane, w: u16, h: u16) -> (String, ratatui::buffer::Buffer) {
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
        assert!(lines[0].contains("Docker") && lines[0].contains('4'), "{s}");
        assert!(lines[1].contains("ID") && lines[1].contains("IMAGE"), "{s}");
        assert!(
            lines[2].contains(&id('a')[..12])
                && lines[2].contains("web")
                && lines[2].contains("nginx:latest")
                && lines[2].contains("Up 2 hours")
                && lines[2].contains("8080->80"),
            "{s}"
        );
        assert!(s.contains("한글앱") && s.contains("Exited (0)"), "{s}");
        assert!(lines[lines.len() - 2].contains("Enter"), "the hint: {s}");
        // nothing is wider than the pane
        for l in &lines {
            assert!(l.width() <= 110, "{l}");
        }
    }

    #[test]
    fn running_and_stopped_rows_have_the_theme_s_colours_and_the_cursor_row_is_marked() {
        let (_f, mut p) = pane();
        let theme = th();
        let (s, buf) = draw(&mut p, 110, 10);
        let row_of = |name: &str| s.lines().position(|l| l.contains(name)).unwrap() as u16;
        // the cursor is on web (running): the cursor colours win
        let web = row_of("web");
        assert_eq!(buf[(30, web)].bg, theme.cursor_bg);
        let paused = row_of("한글앱");
        let db = row_of("db");
        let running_fg = buf[(30, web)].fg;
        assert_eq!(running_fg, theme.cursor_fg);
        assert_eq!(buf[(30, db)].fg, theme.hidden, "stopped is dim");
        assert_ne!(buf[(30, paused)].fg, theme.hidden);
        // moving the cursor away shows the running colour
        press(&mut p, key(KeyCode::End));
        let (s2, buf2) = draw(&mut p, 110, 10);
        let web2 = s2.lines().position(|l| l.contains("web")).unwrap() as u16;
        assert_eq!(buf2[(30, web2)].fg, theme.exec);
    }

    #[test]
    fn an_error_is_drawn_in_place_of_the_rows_and_the_loading_state_too() {
        let f = Fake::new(|_| {
            testutil::fail(
                1,
                "Cannot connect to the Docker daemon at unix:///x. Is the docker daemon running?",
            )
        });
        let mut p = DockerPane::open_every(f, Duration::from_secs(3600));
        let (s, _) = draw(&mut p, 100, 8);
        assert!(s.contains(crate::i18n::t("읽는 중", "Loading")), "{s}");
        wait(&mut p, "the error", |p| p.error().is_some());
        let (s, _) = draw(&mut p, 100, 8);
        assert!(s.contains(p.error().unwrap()), "{s}");
    }

    #[test]
    fn an_empty_list_and_a_filter_that_matches_nothing_say_so() {
        let f = Fake::listing("");
        let mut p = pane_over(&f);
        let (s, _) = draw(&mut p, 80, 8);
        assert!(
            s.contains(crate::i18n::t("컨테이너가 없음", "No containers")),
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
    fn hostile_text_is_made_safe_and_small_sizes_do_not_panic() {
        let text = format!(
            "{{\"ID\":\"{}\",\"Names\":\"a\\u001b[31mred\\nline\",\"Image\":\"i\\u0007\",\"State\":\"running\",\"Status\":\"Up\\t1\",\"Ports\":\"\"}}\n",
            id('a')
        );
        let f = Fake::listing(&text);
        let mut p = pane_over(&f);
        let (s, buf) = draw(&mut p, 80, 6);
        assert!(!s.contains('\u{1b}') && !s.contains('\u{7}'), "{s:?}");
        assert!(s.contains("red"), "{s}");
        let _ = buf;
        for (w, h) in [(1, 1), (5, 3), (20, 2), (30, 4), (200, 3)] {
            draw(&mut p, w, h);
        }
        let (_f, mut p) = pane();
        for (w, h) in [(1, 1), (12, 3), (40, 5), (60, 12)] {
            let (s, _) = draw(&mut p, w, h);
            for l in s.lines() {
                assert!(l.width() <= usize::from(w), "{l}");
            }
        }
    }

    #[test]
    fn a_wide_name_is_cut_on_a_column_boundary() {
        let (_f, p) = pane();
        let c = p.shown().into_iter().find(|c| c.name == "한글앱").unwrap();
        for w in 20..90 {
            assert_eq!(row_text(c, w, false).width(), w, "{w}");
        }
    }

    #[test]
    fn the_title_names_the_server_and_the_count() {
        let f = Fake::listing(&sample()).on_host("prod");
        let mut p = pane_over(&f);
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
        for key in ["Enter", "t ", "o ", "R ", "F6", "d ", "/ ", "r "] {
            assert!(long.contains(key), "{long}");
        }
        for w in [20, 40, 60, 80, 100] {
            let h = hint(w, None);
            assert!(h.width() <= w, "{w}: {h}");
        }
        assert!(hint(20, None).contains("Esc"));
    }
}
