//! The listening ports pane: the rows the worker of [`crate::ports`]
//! collected, the filter, the cursor and its drawing. The connections tab of
//! the system monitor is the same pane ([`PortsPane::connections`]).

use crate::spots;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};

use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::{Block, Borders, Paragraph};
use unicode_width::UnicodeWidthStr;

use crate::compare_view::sanitize;
use crate::i18n::t;
use crate::keymap::{Action, Context, Keymap};
use crate::ports::{self, Platform, PortRow, Runner, Snapshot, SystemRunner};
use crate::theme::Theme;
use crate::ui::fit_width;

/// What a key asks of the app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    None,
    Close,
    /// A message for the status line.
    Notice(String),
    /// Put this value on the clipboard.
    Copy(String),
    /// Put this value on the clipboard without echoing the value in the status line.
    CopyQuiet(String),
    /// Move the file panel to the working folder of this process (the app
    /// says which panel with `start_cwd`).
    Cwd(u32),
    /// End this process (the app asks first).
    Kill {
        pid: u32,
        name: String,
        /// The port of the row it was asked from (none from a process list).
        port: Option<u16>,
    },
}

/// What a worker answers after the pane asked it something.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reply {
    /// The working folder of the process.
    Cwd {
        panel: usize,
        result: Result<PathBuf, String>,
    },
    /// The process was asked to end (or why not).
    Killed {
        pid: u32,
        result: Result<(), String>,
    },
}

type Source = Box<dyn Fn() -> Receiver<Snapshot> + Send>;

/// What ending a process and reading its folder mean for a pane that is not
/// about this computer (a server): the pane hands them to this instead of
/// running local commands.
pub trait ProcOps: Send + Sync {
    /// Ask `pid` (listed as `name`) to end, if it is still that process.
    fn kill(&self, pid: u32, name: &str) -> Result<(), String>;
    /// Why the process is not to be asked about; `None`: it may be ended, and
    /// `kill` is about the one that the list has now.
    fn refusal(&self, _pid: u32, _name: &str) -> Option<String> {
        None
    }
    /// It ends at once, without a chance to save.
    fn forced(&self) -> bool {
        false
    }
    /// The working folder of `pid`.
    fn cwd(&self, pid: u32) -> Result<PathBuf, String>;
}

pub struct PortsPane {
    source: Source,
    runner: Arc<dyn Runner>,
    platform: Platform,
    ops: Option<Arc<dyn ProcOps>>,
    /// Connections, not listening ports.
    conns: bool,
    own_pid: u32,
    rows: Vec<PortRow>,
    /// Indexes into `rows` that pass the filter.
    order: Vec<usize>,
    cursor: usize,
    top: usize,
    /// Rows the last drawing showed (what PageUp / PageDown move by).
    page: usize,
    filter: String,
    /// Keys go into the filter.
    typing: bool,
    notes: Vec<String>,
    loading: bool,
    /// A worker is asked something (a folder, an end); one at a time.
    op_pending: bool,
    rx: Option<Receiver<Snapshot>>,
    reply_tx: Sender<Reply>,
    reply_rx: Receiver<Reply>,
    /// Full screen asked for (a narrow window shows it full anyway).
    pub full: bool,
}

impl PortsPane {
    /// Ask the system on a worker thread.
    pub fn open() -> Self {
        Self::with_source(
            Box::new(ports::spawn_collect),
            Arc::new(SystemRunner::default()),
            Platform::current(),
        )
    }

    /// A pane fed by `source` (one call per collection); `runner` ends
    /// processes and reads their folders.
    pub fn with_source(source: Source, runner: Arc<dyn Runner>, platform: Platform) -> Self {
        let mut pane = Self::deferred(source, runner, platform);
        pane.refresh();
        pane
    }

    /// Like [`with_source`](Self::with_source), but nothing is collected
    /// until [`refresh`](Self::refresh) asks.
    pub fn deferred(source: Source, runner: Arc<dyn Runner>, platform: Platform) -> Self {
        let (reply_tx, reply_rx) = mpsc::channel();
        Self {
            source,
            runner,
            platform,
            ops: None,
            conns: false,
            own_pid: std::process::id(),
            rows: Vec::new(),
            order: Vec::new(),
            cursor: 0,
            top: 0,
            page: 10,
            filter: String::new(),
            typing: false,
            notes: Vec::new(),
            loading: false,
            op_pending: false,
            rx: None,
            reply_tx,
            reply_rx,
            full: false,
        }
    }

    /// The list is of connections ([`ports::collect_conns_with`]): other
    /// columns, and an end request names no port.
    pub fn connections(mut self) -> Self {
        self.conns = true;
        self
    }

    /// Let `ops` end processes and read folders (a server's pane).
    pub fn with_ops(mut self, ops: Arc<dyn ProcOps>) -> Self {
        self.ops = Some(ops);
        self
    }

    /// Collect again; the rows stay on screen until the new ones arrive.
    pub fn refresh(&mut self) {
        // one collection at a time: a hung one must not be followed by more
        if self.loading {
            return;
        }
        self.rx = Some((self.source)());
        self.loading = true;
    }

    /// Take what the workers sent; true when something visible changed.
    pub fn tick(&mut self) -> bool {
        let mut changed = false;
        if let Some(rx) = &self.rx {
            match rx.try_recv() {
                Ok(snap) => {
                    self.set_rows(snap);
                    self.rx = None;
                    self.loading = false;
                    changed = true;
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => {
                    self.rx = None;
                    self.loading = false;
                    self.notes = vec![t("수집이 중단됨", "collection was interrupted").into()];
                    changed = true;
                }
            }
        }
        changed
    }

    /// A pane that lists nothing and collects nothing.
    pub fn empty() -> Self {
        let source: Source = Box::new(|| {
            let (tx, rx) = mpsc::channel();
            let _ = tx.send(Snapshot::default());
            rx
        });
        Self::deferred(
            source,
            Arc::new(SystemRunner::default()),
            Platform::current(),
        )
    }

    /// An answer of a worker, if one came.
    pub fn take_reply(&mut self) -> Option<Reply> {
        let r = self.reply_rx.try_recv().ok();
        if r.is_some() {
            self.op_pending = false;
        }
        r
    }

    fn set_rows(&mut self, snap: Snapshot) {
        let keep = self.selected().map(identity);
        self.rows = snap.rows;
        self.notes = snap.notes;
        self.apply_filter(keep);
    }

    /// Rebuild `order`; the cursor stays on its row when that still shows.
    fn apply_filter(&mut self, keep: Option<Identity>) {
        let needle = self.filter.to_lowercase();
        self.order = (0..self.rows.len())
            .filter(|&i| matches(&self.rows[i], &needle))
            .collect();
        self.cursor = keep
            .and_then(|k| {
                self.order
                    .iter()
                    .position(|&i| identity(&self.rows[i]) == k)
            })
            .unwrap_or(self.cursor)
            .min(self.order.len().saturating_sub(1));
    }

    pub fn selected(&self) -> Option<&PortRow> {
        self.order.get(self.cursor).map(|&i| &self.rows[i])
    }

    /// The rows that pass the filter, in order.
    pub fn shown(&self) -> Vec<&PortRow> {
        self.order.iter().map(|&i| &self.rows[i]).collect()
    }

    pub fn filter(&self) -> &str {
        &self.filter
    }

    pub fn typing(&self) -> bool {
        self.typing
    }

    pub fn loading(&self) -> bool {
        self.loading
    }

    /// A worker is busy with a folder or an end request.
    pub fn busy(&self) -> bool {
        self.op_pending
    }

    /// Read the working folder of `pid` on a worker; the answer is a
    /// [`Reply::Cwd`].
    pub fn start_cwd(&mut self, pid: u32, panel: usize) -> bool {
        if self.op_pending {
            return false;
        }
        self.op_pending = true;
        let (tx, runner, platform) = (
            self.reply_tx.clone(),
            Arc::clone(&self.runner),
            self.platform,
        );
        let ops = self.ops.clone();
        std::thread::spawn(move || {
            let result = match &ops {
                Some(ops) => ops.cwd(pid),
                None => ports::cwd_of(platform, pid, runner.as_ref()),
            };
            let _ = tx.send(Reply::Cwd { panel, result });
        });
        true
    }

    /// Ask `pid` to end on a worker; the answer is a [`Reply::Killed`].
    pub fn start_kill(&mut self, pid: u32, name: &str) -> bool {
        if self.op_pending {
            return false;
        }
        self.op_pending = true;
        let name = name.to_string();
        let (tx, runner) = (self.reply_tx.clone(), Arc::clone(&self.runner));
        let (platform, own) = (self.platform, self.own_pid);
        let ops = self.ops.clone();
        std::thread::spawn(move || {
            let result = match &ops {
                Some(ops) => ops.kill(pid, &name),
                None => ports::kill_process(platform, pid, own, &name, runner.as_ref()),
            };
            let _ = tx.send(Reply::Killed { pid, result });
        });
        true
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
        if !self.typing && plain && key.modifiers.is_empty() {
            match key.code {
                KeyCode::Char('/') => {
                    self.typing = true;
                    return Outcome::None;
                }
                KeyCode::Char('r') => {
                    self.refresh();
                    return Outcome::None;
                }
                KeyCode::Esc => return self.back(),
                KeyCode::Char('q') => return Outcome::Close,
                KeyCode::Char('o') => return self.enter(),
                KeyCode::Char('d') | KeyCode::F(8) | KeyCode::Delete => {
                    return self.kill_request();
                }
                _ => {}
            }
        }
        // a plain way to F8 (not while the filter is typed); a symbol
        // may come with Shift
        if !self.typing && plain && key.code == KeyCode::Char('!') {
            return self.kill_request();
        }
        let action = km.lookup(Context::Panel, &key);
        if !self.typing
            && let Some(no) = no_use_for(&key, action)
        {
            return no;
        }
        match action {
            Some(Action::CursorUp) => self.move_by(-1),
            Some(Action::CursorDown) => self.move_by(1),
            Some(Action::PageUp) => self.move_by(-(self.page.max(1) as isize)),
            Some(Action::PageDown) => self.move_by(self.page.max(1) as isize),
            Some(Action::Home) => self.cursor = 0,
            Some(Action::End) => self.cursor = self.order.len().saturating_sub(1),
            Some(Action::Enter) => return self.enter(),
            Some(Action::Delete) => return self.kill_request(),
            Some(Action::Quit | Action::Monitor) => return Outcome::Close,
            Some(Action::Cancel) => return self.back(),
            _ => {}
        }
        Outcome::None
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
        if let Some(f) = filter_input(&mut self.typing, &self.filter, key, plain)? {
            self.set_filter(f);
        }
        Some(Outcome::None)
    }

    fn set_filter(&mut self, f: String) {
        let keep = self.selected().map(identity);
        self.filter = f;
        self.apply_filter(keep);
    }

    fn move_by(&mut self, d: isize) {
        let last = self.order.len().saturating_sub(1);
        self.cursor = self.cursor.saturating_add_signed(d).min(last);
    }

    /// Enter: the folder of the process, found on a worker.
    fn enter(&mut self) -> Outcome {
        match self.selected().map(|r| r.pid) {
            Some(pid) => self.cwd_outcome(pid),
            None => Outcome::None,
        }
    }

    /// What Enter on a process asks: its folder (the app says for which
    /// panel), unless the pid is unknown or a request is still running.
    pub fn cwd_outcome(&self, pid: Option<u32>) -> Outcome {
        if self.op_pending {
            return Outcome::Notice(busy().into());
        }
        match pid {
            Some(pid) => Outcome::Cwd(pid),
            None => Outcome::Notice(no_pid().into()),
        }
    }

    fn kill_request(&self) -> Outcome {
        match self.selected() {
            Some(row) => {
                let port = (!self.conns).then_some(row.port);
                let out = self.kill_outcome(row.pid, &row.name, port);
                refused(self.ops.as_deref(), out)
            }
            None => Outcome::None,
        }
    }

    /// What F8 on a process asks: the question (the app asks it), unless
    /// the pid is unknown, guarded, or a request is still running.
    pub fn kill_outcome(&self, pid: Option<u32>, name: &str, port: Option<u16>) -> Outcome {
        if self.op_pending {
            return Outcome::Notice(busy().into());
        }
        let Some(pid) = pid else {
            return Outcome::Notice(no_pid().into());
        };
        // without its name the process cannot be told from another one
        // that took the pid later
        if name.is_empty() {
            return Outcome::Notice(
                t(
                    "프로세스 이름을 알 수 없어 종료하지 않음",
                    "The process name is unknown: not ended",
                )
                .into(),
            );
        }
        match ports::kill_refusal(pid, self.own_pid) {
            Some(why) => Outcome::Notice(why.into()),
            None => Outcome::Kill {
                pid,
                name: name.to_string(),
                port,
            },
        }
    }
}

/// The question of `out`, unless `ops` says why not to ask it.
pub(crate) fn refused(ops: Option<&dyn ProcOps>, out: Outcome) -> Outcome {
    match (&out, ops) {
        (Outcome::Kill { pid, name, .. }, Some(ops)) => match ops.refusal(*pid, name) {
            Some(why) => Outcome::Notice(why),
            None => out,
        },
        _ => out,
    }
}

/// A key while a filter is being typed: the new text when it changed, `None`
/// inside for a key the input took without changing it, `None` when the key
/// is not the input's.
pub(crate) fn filter_input(
    typing: &mut bool,
    filter: &str,
    key: &KeyEvent,
    plain: bool,
) -> Option<Option<String>> {
    match key.code {
        KeyCode::Esc => {
            *typing = false;
            Some(Some(String::new()))
        }
        KeyCode::Enter => {
            *typing = false;
            Some(None)
        }
        KeyCode::Backspace => {
            let mut f = filter.to_string();
            if f.pop().is_none() {
                *typing = false;
            }
            Some(Some(f))
        }
        KeyCode::Char(c) if plain && !c.is_control() => Some(Some(format!("{filter}{c}"))),
        code => crate::toolwin::end_typing(typing, code).then_some(None),
    }
}

pub fn busy() -> &'static str {
    t(
        "앞선 요청이 아직 끝나지 않음",
        "The last request has not finished yet",
    )
}

/// What the monitor says to a plain letter none of its tabs has a use for;
/// `None`: the key's `action` is looked at.
pub fn no_use_for(key: &KeyEvent, action: Option<Action>) -> Option<Outcome> {
    let KeyCode::Char(c) = key.code else {
        return None;
    };
    let chord = (key.modifiers).intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
    let used = is_cursor_action(action)
        || matches!(
            action,
            Some(Action::Enter | Action::Delete | Action::Cancel | Action::Quit | Action::Monitor)
        );
    (!chord && !used && !c.is_control()).then(|| Outcome::Notice(crate::toolwin::no_such_key(c)))
}

/// The keys that move the cursor (in a preset they may be letters).
pub fn is_cursor_action(a: Option<Action>) -> bool {
    matches!(
        a,
        Some(
            Action::CursorUp
                | Action::CursorDown
                | Action::PageUp
                | Action::PageDown
                | Action::Home
                | Action::End
        )
    )
}

fn no_pid() -> &'static str {
    t(
        "프로세스를 알 수 없음 (권한 없음?)",
        "The process is not known (not permitted?)",
    )
}

/// What tells a row from the others; a connection also by its peer.
type Identity = (
    ports::Proto,
    String,
    u16,
    Option<(String, u16)>,
    Option<u32>,
);

fn identity(r: &PortRow) -> Identity {
    let peer = r.peer.as_ref().map(|p| (p.addr.clone(), p.port));
    (r.proto, r.addr.clone(), r.port, peer, r.pid)
}

/// Whether the row shows for the filter (`needle` is lowercase): the port
/// number or the process name contains it; for a connection also the peer
/// and the state.
pub fn matches(row: &PortRow, needle: &str) -> bool {
    needle.is_empty()
        || row.port.to_string().contains(needle)
        || row.name.to_lowercase().contains(needle)
        || row.peer.as_ref().is_some_and(|p| {
            p.addr.to_lowercase().contains(needle)
                || p.port.to_string().contains(needle)
                || p.state.to_lowercase().contains(needle)
        })
}

/// The key hint for the footer, from the live keymap.
pub fn hint(width: usize) -> String {
    let items = [
        ("Enter".to_string(), t("작업 폴더", "cwd")),
        ("f".to_string(), t("전체", "full")),
        ("F8".to_string(), t("종료", "end")),
        ("/".to_string(), t("거르기", "filter")),
        ("r".to_string(), t("새로고침", "refresh")),
        ("Esc".to_string(), t("닫기", "close")),
    ];
    let long = items
        .iter()
        .map(|(k, what)| format!("{k} {what}"))
        .collect::<Vec<_>>()
        .join(" · ");
    if long.width() <= width {
        return long;
    }
    let mut short = String::new();
    for drop in [&[][..], &[4], &[3, 4], &[0, 3, 4], &[0, 2, 3, 4]] {
        short = items
            .iter()
            .enumerate()
            .filter(|(i, _)| !drop.contains(i))
            .map(|(_, (k, what))| format!("{k}:{what}"))
            .collect::<Vec<_>>()
            .join(" ");
        if short.width() <= width {
            break;
        }
    }
    short
}

fn cols_for(width: usize) -> (usize, usize) {
    // marker, proto 5, port 5, pid 7 and the four gaps are fixed
    let rest = width.saturating_sub(22);
    ((rest * 2 / 5).clamp(9, 20), (rest / 4).clamp(8, 20))
}

fn line_of(
    proto: &str,
    addr: &str,
    port: &str,
    pid: &str,
    name: &str,
    exe: &str,
    width: usize,
) -> String {
    let (aw, nw) = cols_for(width);
    let text = format!(
        " {proto:<5} {} {port:>5} {pid:>7} {} {}",
        fit_width(&sanitize(addr), aw),
        fit_width(&sanitize(name), nw),
        sanitize(exe),
    );
    fit_width(&text, width)
}

/// One row as text, exactly `width` columns.
pub fn row_text(row: &PortRow, width: usize) -> String {
    let pid = row.pid.map_or("-".to_string(), |p| p.to_string());
    let name = if row.name.is_empty() { "-" } else { &row.name };
    line_of(
        row.proto.as_str(),
        &row.addr,
        &row.port.to_string(),
        &pid,
        name,
        row.exe.as_deref().unwrap_or(""),
        width,
    )
}

// ------------------------------------------------- the connection columns

/// The widths of the columns of a connection in a row this wide. A narrow
/// row shows only the port of this side (`local_port`), a narrower one no
/// state, a tiny one only the peer, the PID and the process.
struct ConnCols {
    kind: bool,
    peer: usize,
    /// 0: not shown.
    local: usize,
    local_port: bool,
    state: bool,
}

const STATE_WIDTH: usize = 11;
/// The longest endpoint: a full IPv6 address in brackets and its port.
const ENDPOINT_WIDTH: usize = 47;

fn conn_cols(width: usize) -> ConnCols {
    if width >= 84 {
        // marker, proto, state, pid and the gaps between
        let avail = width - 29;
        let rest = avail - (avail / 5).clamp(10, 16);
        let local = (rest / 2).min(ENDPOINT_WIDTH);
        ConnCols {
            kind: true,
            peer: (rest - local).min(ENDPOINT_WIDTH),
            local,
            local_port: false,
            state: true,
        }
    } else if width >= 48 {
        let state = width >= 63;
        let avail = width - if state { 34 } else { 22 };
        ConnCols {
            kind: true,
            // an IPv4 peer and its port are 21 at most
            peer: (avail - (avail / 3).clamp(10, 16)).min(ENDPOINT_WIDTH),
            local: 5,
            local_port: true,
            state,
        }
    } else {
        // marker, pid and the two gaps
        let avail = width.saturating_sub(10);
        ConnCols {
            kind: false,
            peer: avail - (avail / 4).min(8),
            local: 0,
            local_port: true,
            state: false,
        }
    }
}

/// `address:port` in exactly `width` columns. A cut takes from the address:
/// the port says what the connection is for.
fn endpoint_text(addr: &str, port: u16, width: usize) -> String {
    let addr = sanitize(addr);
    let v6 = addr.contains(':');
    let (open, close) = if v6 { ("[", "]") } else { ("", "") };
    let full = format!("{open}{addr}{close}:{port}");
    if full.width() <= width {
        return fit_width(&full, width);
    }
    let tail = format!("{close}:{port}");
    match width.checked_sub(tail.width()) {
        Some(room) if room > 1 => {
            let head = fit_width(&format!("{open}{addr}"), room);
            fit_width(&format!("{}{tail}", head.trim_end()), width)
        }
        _ => fit_width(&full, width),
    }
}

/// One line of the connection columns: the cells are already as wide as
/// their columns.
fn conn_line(c: &ConnCols, cells: [&str; 6], width: usize) -> String {
    let [kind, peer, local, state, pid, name] = cells;
    let mut text = String::from(" ");
    if c.kind {
        text.push_str(&format!("{} ", fit_width(kind, 5)));
    }
    text.push_str(&format!("{peer} "));
    if c.local > 0 {
        text.push_str(&format!("{local} "));
    }
    if c.state {
        text.push_str(&format!("{} ", fit_width(state, STATE_WIDTH)));
    }
    text.push_str(&format!("{pid:>7} {name}"));
    fit_width(&text, width)
}

/// One connection as text, exactly `width` columns.
pub fn conn_text(row: &PortRow, width: usize) -> String {
    let c = conn_cols(width);
    let (peer, port, state) = row
        .peer
        .as_ref()
        .map_or(("", 0, ""), |p| (p.addr.as_str(), p.port, p.state.as_str()));
    let local = if c.local_port {
        format!("{:>5}", row.port)
    } else {
        endpoint_text(&row.addr, row.port, c.local)
    };
    let or_dash = |s: &str| {
        if s.is_empty() {
            "-".to_string()
        } else {
            sanitize(s)
        }
    };
    conn_line(
        &c,
        [
            row.proto.as_str(),
            &endpoint_text(peer, port, c.peer),
            &local,
            &or_dash(state),
            &row.pid.map_or("-".to_string(), |p| p.to_string()),
            &or_dash(&row.name),
        ],
        width,
    )
}

fn conn_header(width: usize) -> String {
    let c = conn_cols(width);
    conn_line(
        &c,
        [
            t("종류", "proto"),
            &fit_width(t("상대", "peer"), c.peer),
            &fit_width(t("이쪽", "local"), c.local),
            t("상태", "state"),
            "PID",
            t("프로세스", "process"),
        ],
        width,
    )
}

fn header_text(width: usize) -> String {
    line_of(
        t("종류", "proto"),
        t("주소", "address"),
        t("포트", "port"),
        "PID",
        t("프로세스", "process"),
        t("실행 파일", "executable"),
        width,
    )
}

/// The count, the filter and the state, for a title.
pub fn summary(p: &PortsPane) -> String {
    let count = if p.filter.is_empty() {
        p.rows.len().to_string()
    } else {
        format!("{}/{}", p.order.len(), p.rows.len())
    };
    let state = if p.loading {
        format!(" · {}", t("수집 중", "collecting"))
    } else {
        String::new()
    };
    let filter = if p.filter.is_empty() {
        String::new()
    } else {
        format!(" · /{}", sanitize(&p.filter))
    };
    let warn = if p.notes.is_empty() || p.rows.is_empty() {
        String::new()
    } else {
        format!(" · !{}", p.notes.len())
    };
    format!("{count}{filter}{warn}{state}")
}

fn title_text(p: &PortsPane, width: usize) -> String {
    let what = if p.conns {
        t("연결", "Connections")
    } else {
        t("열린 포트", "Listening ports")
    };
    fit_width(&format!(" {what}: {} ", summary(p)), width)
}

pub fn render(frame: &mut Frame, area: Rect, pane: &mut PortsPane, theme: &Theme, hint: &str) {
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
    render_inner(frame, inner, pane, theme, hint);
}

/// The inside of the pane: the header, the rows, the hint. The monitor
/// draws this under its own frame for the ports tab.
pub fn render_inner(
    frame: &mut Frame,
    inner: Rect,
    pane: &mut PortsPane,
    theme: &Theme,
    hint: &str,
) {
    let base = Style::default().fg(theme.fg).bg(theme.preview_bg);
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
    let header = if pane.conns {
        conn_header(w)
    } else {
        header_text(w)
    };
    lines.push(Line::styled(header, base.add_modifier(Modifier::BOLD)));
    let list = spots::rows(inner, 1, body);
    spots::note_lines(list, pane.top, pane.cursor, pane.order.len());
    for pos in pane.top..(pane.top + body).min(pane.order.len()) {
        let r = &pane.rows[pane.order[pos]];
        let style = if pos == pane.cursor {
            Style::default().fg(theme.cursor_fg).bg(theme.cursor_bg)
        } else {
            base
        };
        let text = if pane.conns {
            conn_text(r, w)
        } else {
            row_text(r, w)
        };
        lines.push(Line::styled(text, style));
    }
    if pane.order.is_empty() {
        let mut msgs: Vec<String> = pane.notes.clone();
        if pane.loading {
            msgs.push(t("수집 중…", "Collecting…").into());
        } else if msgs.is_empty() && !pane.filter.is_empty() {
            msgs.push(t("일치하는 항목 없음", "Nothing matches").into());
        } else if msgs.is_empty() && pane.conns {
            msgs.push(t("연결된 것이 없음", "No connections").into());
        } else if msgs.is_empty() {
            msgs.push(t("열린 포트가 없음", "No listening ports").into());
        }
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
pub(crate) mod tests {
    use super::*;
    use crate::ports::{Proto, RunError};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    fn km() -> Keymap {
        Keymap::preset("mdir").unwrap()
    }

    fn th() -> Theme {
        crate::theme::builtin("mdir").unwrap()
    }

    fn row(proto: Proto, addr: &str, port: u16, pid: Option<u32>, name: &str) -> PortRow {
        PortRow {
            proto,
            addr: addr.into(),
            port,
            pid,
            name: name.into(),
            exe: None,
            peer: None,
        }
    }

    pub(crate) fn sample() -> Snapshot {
        let mut node = row(Proto::Tcp, "127.0.0.1", 8080, Some(4242), "Node 서버");
        node.exe = Some("/usr/local/bin/node".into());
        Snapshot {
            rows: vec![
                row(Proto::Tcp, "0.0.0.0", 22, Some(100), "sshd"),
                row(Proto::Tcp6, "::", 22, Some(100), "sshd"),
                row(Proto::Udp, "0.0.0.0", 68, None, ""),
                node,
                row(Proto::Tcp, "*", 5432, Some(7), "Postgres"),
            ],
            notes: vec![],
        }
    }

    #[derive(Default)]
    struct Spy {
        asked: Mutex<Vec<Vec<String>>>,
        /// What a program (`argv[0]`) prints; nothing by default.
        answers: Mutex<std::collections::HashMap<String, Result<String, RunError>>>,
        /// Commands wait while this is set (a hung child).
        hold: std::sync::atomic::AtomicBool,
    }

    impl Spy {
        fn answer(&self, program: &str, r: Result<String, RunError>) {
            self.answers.lock().unwrap().insert(program.into(), r);
        }
    }

    impl Runner for Spy {
        fn run(&self, argv: &[String]) -> Result<String, RunError> {
            self.asked.lock().unwrap().push(argv.to_vec());
            while self.hold.load(std::sync::atomic::Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(2));
            }
            self.answers
                .lock()
                .unwrap()
                .get(&argv[0])
                .cloned()
                .unwrap_or(Ok(String::new()))
        }
    }

    fn pane_with(snap: Snapshot, spy: Arc<Spy>, platform: Platform) -> PortsPane {
        let mut p = PortsPane::with_source(
            Box::new(move || {
                let (tx, rx) = mpsc::channel();
                tx.send(snap.clone()).unwrap();
                rx
            }),
            spy,
            platform,
        );
        assert!(p.loading());
        assert!(p.tick());
        p
    }

    #[test]
    fn a_pane_with_ops_hands_kill_and_cwd_to_them_not_to_local_commands() {
        struct Ops(Mutex<Vec<String>>);
        impl ProcOps for Ops {
            fn kill(&self, pid: u32, name: &str) -> Result<(), String> {
                self.0.lock().unwrap().push(format!("kill {pid} {name}"));
                Ok(())
            }
            fn cwd(&self, pid: u32) -> Result<PathBuf, String> {
                self.0.lock().unwrap().push(format!("cwd {pid}"));
                Err("remote".into())
            }
        }
        let spy = Arc::new(Spy::default());
        let ops = Arc::new(Ops(Mutex::new(Vec::new())));
        let mut p = pane_with(sample(), Arc::clone(&spy), Platform::Linux)
            .with_ops(Arc::clone(&ops) as Arc<dyn ProcOps>);
        assert!(p.start_kill(42, "Node 서버"));
        let start = std::time::Instant::now();
        let reply = loop {
            if let Some(r) = p.take_reply() {
                break r;
            }
            assert!(start.elapsed() < Duration::from_secs(30));
            std::thread::sleep(Duration::from_millis(2));
        };
        assert_eq!(
            reply,
            Reply::Killed {
                pid: 42,
                result: Ok(())
            }
        );
        assert!(p.start_cwd(7, 0));
        let reply = loop {
            if let Some(r) = p.take_reply() {
                break r;
            }
            std::thread::sleep(Duration::from_millis(2));
        };
        assert_eq!(
            reply,
            Reply::Cwd {
                panel: 0,
                result: Err("remote".into())
            }
        );
        assert_eq!(*ops.0.lock().unwrap(), ["kill 42 Node 서버", "cwd 7"]);
        assert!(spy.asked.lock().unwrap().is_empty(), "no local command ran");
    }

    fn pane() -> PortsPane {
        pane_with(sample(), Arc::new(Spy::default()), Platform::Linux)
    }

    fn press(p: &mut PortsPane, code: KeyCode) -> Outcome {
        p.key(KeyEvent::new(code, KeyModifiers::NONE), &km())
    }

    fn type_str(p: &mut PortsPane, s: &str) {
        for c in s.chars() {
            press(p, KeyCode::Char(c));
        }
    }

    fn ports_shown(p: &PortsPane) -> Vec<u16> {
        p.shown().iter().map(|r| r.port).collect()
    }

    fn reply(p: &mut PortsPane) -> Reply {
        let start = Instant::now();
        loop {
            if let Some(r) = p.take_reply() {
                return r;
            }
            assert!(start.elapsed() < Duration::from_secs(30), "no reply");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn rows_arrive_from_the_worker_and_the_pane_says_it_is_collecting_until_then() {
        let (tx, rx) = mpsc::channel();
        let rx = Mutex::new(Some(rx));
        let mut p = PortsPane::with_source(
            Box::new(move || rx.lock().unwrap().take().unwrap()),
            Arc::new(Spy::default()),
            Platform::Linux,
        );
        assert!(p.loading() && p.shown().is_empty());
        assert!(!p.tick());
        tx.send(sample()).unwrap();
        assert!(p.tick());
        assert!(!p.loading());
        assert_eq!(ports_shown(&p), [22, 22, 68, 8080, 5432]);
        // a worker that ended without an answer is a note, not a hang
        let (tx, rx) = mpsc::channel::<Snapshot>();
        let rx = Mutex::new(Some(rx));
        let mut p = PortsPane::with_source(
            Box::new(move || rx.lock().unwrap().take().unwrap()),
            Arc::new(Spy::default()),
            Platform::Linux,
        );
        drop(tx);
        assert!(p.tick() && !p.loading() && !p.notes.is_empty());
    }

    #[test]
    fn the_cursor_moves_and_stops_at_both_ends() {
        let mut p = pane();
        assert_eq!(p.selected().unwrap().port, 22);
        press(&mut p, KeyCode::Up);
        assert_eq!(p.cursor, 0);
        press(&mut p, KeyCode::Down);
        press(&mut p, KeyCode::Down);
        assert_eq!(p.selected().unwrap().port, 68);
        press(&mut p, KeyCode::End);
        assert_eq!(p.selected().unwrap().port, 5432);
        press(&mut p, KeyCode::Down);
        assert_eq!(p.cursor, 4);
        press(&mut p, KeyCode::Home);
        assert_eq!(p.cursor, 0);
        p.page = 2;
        press(&mut p, KeyCode::PageDown);
        assert_eq!(p.cursor, 2);
        press(&mut p, KeyCode::PageDown);
        press(&mut p, KeyCode::PageDown);
        assert_eq!(p.cursor, 4);
        press(&mut p, KeyCode::PageUp);
        assert_eq!(p.cursor, 2);
    }

    #[test]
    fn slash_starts_a_filter_by_port_or_name_and_it_keeps_the_cursor_row() {
        let mut p = pane();
        press(&mut p, KeyCode::Char('/'));
        assert!(p.typing());
        type_str(&mut p, "80");
        assert_eq!(ports_shown(&p), [8080]);
        // name, any case, hangul
        press(&mut p, KeyCode::Esc);
        assert!(!p.typing() && p.filter().is_empty());
        assert_eq!(p.shown().len(), 5);
        press(&mut p, KeyCode::Char('/'));
        type_str(&mut p, "POSTG");
        assert_eq!(ports_shown(&p), [5432]);
        press(&mut p, KeyCode::Esc);
        press(&mut p, KeyCode::Char('/'));
        type_str(&mut p, "서버");
        assert_eq!(ports_shown(&p), [8080]);
        // Backspace edits; Enter keeps the filter and the keys are the pane's again
        press(&mut p, KeyCode::Backspace);
        press(&mut p, KeyCode::Backspace);
        assert!(p.filter().is_empty() && p.typing());
        type_str(&mut p, "sshd");
        press(&mut p, KeyCode::Enter);
        assert!(!p.typing());
        assert_eq!(ports_shown(&p), [22, 22]);
        // r is a refresh now, not a letter
        press(&mut p, KeyCode::Char('r'));
        assert!(p.loading());
        assert_eq!(p.filter(), "sshd");
    }

    #[test]
    fn a_letter_or_digit_without_a_use_begins_no_filter() {
        let mut p = pane();
        for c in ['5', 'x', 'N'] {
            let out = press(&mut p, KeyCode::Char(c));
            assert_eq!(out, Outcome::Notice(crate::toolwin::no_such_key(c)));
            assert!(!p.typing() && p.filter().is_empty());
        }
        for c in "/54".chars() {
            press(&mut p, KeyCode::Char(c));
        }
        assert_eq!(p.filter(), "54");
        assert_eq!(ports_shown(&p), [5432]);
    }

    #[test]
    fn a_filter_survives_a_refresh_and_the_cursor_stays_on_its_row() {
        let mut p = pane();
        press(&mut p, KeyCode::End);
        assert_eq!(p.selected().unwrap().port, 5432);
        p.refresh();
        assert!(p.tick());
        assert_eq!(p.selected().unwrap().port, 5432);
        // a row that left: the cursor stays inside
        let mut snap = sample();
        snap.rows.pop();
        let spy = Arc::new(Spy::default());
        let mut q = pane_with(snap, spy, Platform::Linux);
        press(&mut q, KeyCode::End);
        assert_eq!(q.cursor, 3);
    }

    #[test]
    fn esc_and_the_ports_key_close_and_esc_never_resizes() {
        let mut p = pane();
        assert_eq!(press(&mut p, KeyCode::Esc), Outcome::Close);
        let alt_m = KeyEvent::new(KeyCode::Char('m'), KeyModifiers::ALT);
        assert_eq!(p.key(alt_m, &km()), Outcome::Close);
        // also while a filter is being typed
        press(&mut p, KeyCode::Char('/'));
        assert_eq!(p.key(alt_m, &km()), Outcome::Close);
        let mut p = pane();
        p.full = true;
        assert_eq!(press(&mut p, KeyCode::Esc), Outcome::Close);
        assert!(p.full);
        assert_eq!(press(&mut p, KeyCode::Tab), Outcome::None);
    }

    #[test]
    fn f8_and_delete_ask_to_end_the_process_and_refuse_the_guarded_ones() {
        let mut p = pane();
        press(&mut p, KeyCode::End);
        assert_eq!(
            press(&mut p, KeyCode::F(8)),
            Outcome::Kill {
                pid: 7,
                name: "Postgres".into(),
                port: Some(5432)
            }
        );
        assert!(matches!(
            press(&mut p, KeyCode::Delete),
            Outcome::Kill { pid: 7, .. }
        ));
        // no pid known
        press(&mut p, KeyCode::Home);
        press(&mut p, KeyCode::Down);
        press(&mut p, KeyCode::Down);
        assert!(p.selected().unwrap().pid.is_none());
        assert!(matches!(press(&mut p, KeyCode::F(8)), Outcome::Notice(_)));
        // PID 1 and ourselves
        let me = std::process::id();
        let snap = Snapshot {
            rows: vec![
                row(Proto::Tcp, "*", 1, Some(1), "init"),
                row(Proto::Tcp, "*", 2, Some(0), "kernel"),
                row(Proto::Tcp, "*", 3, Some(me), "hdir"),
            ],
            notes: vec![],
        };
        let mut p = pane_with(snap, Arc::new(Spy::default()), Platform::Linux);
        for _ in 0..3 {
            assert!(matches!(press(&mut p, KeyCode::F(8)), Outcome::Notice(_)));
            press(&mut p, KeyCode::Down);
        }
    }

    #[test]
    fn ending_a_process_runs_the_kill_command_on_a_worker_and_reports() {
        let spy = Arc::new(Spy::default());
        spy.answer("ps", Ok("Node 서버\n".into()));
        let mut p = pane_with(sample(), Arc::clone(&spy), Platform::Linux);
        p.start_kill(4242, "Node 서버");
        assert_eq!(
            reply(&mut p),
            Reply::Killed {
                pid: 4242,
                result: Ok(())
            }
        );
        let asked = spy.asked.lock().unwrap().clone();
        assert_eq!(asked.last().unwrap(), &["kill", "-TERM", "4242"]);
        spy.answer(
            "kill",
            Err(RunError::Failed(
                "kill: 4242: Operation not permitted".into(),
            )),
        );
        p.start_kill(4242, "Node 서버");
        assert!(matches!(
            reply(&mut p),
            Reply::Killed {
                result: Err(e),
                ..
            } if e.contains("not permitted")
        ));
        // the guard holds even if a caller skips the question
        let ran = spy.asked.lock().unwrap().len();
        p.start_kill(1, "init");
        assert!(matches!(
            reply(&mut p),
            Reply::Killed { result: Err(_), .. }
        ));
        assert_eq!(spy.asked.lock().unwrap().len(), ran, "pid 1 never ran");
    }

    #[test]
    fn enter_looks_up_the_working_folder_of_the_process() {
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join("it's 한글");
        std::fs::create_dir(&dir).unwrap();
        let spy = Arc::new(Spy::default());
        spy.answer("lsof", Ok(format!("p100\nfcwd\nn{}\n", dir.display())));
        let mut p = pane_with(sample(), Arc::clone(&spy), Platform::Mac);
        // the pane says which pid; the app says which panel asks
        assert_eq!(press(&mut p, KeyCode::Enter), Outcome::Cwd(100));
        assert!(p.start_cwd(100, 1));
        assert_eq!(
            reply(&mut p),
            Reply::Cwd {
                panel: 1,
                result: Ok(dir)
            }
        );
        assert_eq!(
            *spy.asked.lock().unwrap(),
            [["lsof", "-a", "-p", "100", "-d", "cwd", "-Fn"]]
        );
        // no pid: a message, no command
        press(&mut p, KeyCode::Down);
        press(&mut p, KeyCode::Down);
        assert!(matches!(press(&mut p, KeyCode::Enter), Outcome::Notice(_)));
        assert_eq!(spy.asked.lock().unwrap().len(), 1);
        // Windows cannot say
        let mut w = pane_with(sample(), Arc::new(Spy::default()), Platform::Windows);
        w.start_cwd(100, 0);
        assert!(matches!(reply(&mut w), Reply::Cwd { result: Err(_), .. }));
    }

    #[test]
    fn a_deferred_pane_collects_nothing_until_it_is_asked() {
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let c = Arc::clone(&calls);
        let mut p = PortsPane::deferred(
            Box::new(move || {
                c.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let (tx, rx) = mpsc::channel();
                tx.send(sample()).unwrap();
                rx
            }),
            Arc::new(Spy::default()),
            Platform::Linux,
        );
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert!(!p.loading() && !p.tick());
        p.refresh();
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert!(p.tick());
        assert_eq!(p.shown().len(), 5);
    }

    #[test]
    fn r_is_ignored_while_a_collection_is_pending() {
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let c = Arc::clone(&calls);
        let held = Mutex::new(Vec::new());
        let mut p = PortsPane::with_source(
            Box::new(move || {
                c.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let (tx, rx) = mpsc::channel();
                held.lock().unwrap().push(tx); // never answers
                rx
            }),
            Arc::new(Spy::default()),
            Platform::Linux,
        );
        assert!(p.loading());
        press(&mut p, KeyCode::Char('r'));
        press(&mut p, KeyCode::Char('r'));
        p.refresh();
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[test]
    fn a_hung_command_does_not_let_requests_pile_up() {
        let spy = Arc::new(Spy::default());
        spy.hold.store(true, std::sync::atomic::Ordering::SeqCst);
        let mut p = pane_with(sample(), Arc::clone(&spy), Platform::Mac);
        assert!(!p.busy());
        assert!(p.start_cwd(100, 0));
        assert!(p.busy());
        // Enter and F8 while one waits: a message, no second thread
        assert!(matches!(press(&mut p, KeyCode::Enter), Outcome::Notice(_)));
        assert!(matches!(press(&mut p, KeyCode::F(8)), Outcome::Notice(_)));
        assert!(!p.start_cwd(100, 0));
        assert!(!p.start_kill(100, "sshd"));
        spy.hold.store(false, std::sync::atomic::Ordering::SeqCst);
        reply(&mut p);
        assert!(!p.busy());
        assert_eq!(
            spy.asked.lock().unwrap().len(),
            1,
            "the hung one only was started"
        );
    }

    fn draw(p: &mut PortsPane, w: u16, h: u16) -> String {
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| {
            let area = f.area();
            render(f, area, p, &th(), &hint(usize::from(w)));
        })
        .unwrap();
        let buf = t.backend().buffer().clone();
        (0..h)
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
            .join("\n")
    }

    #[test]
    fn the_pane_draws_a_header_the_rows_and_the_hint() {
        let mut p = pane();
        let s = draw(&mut p, 90, 10);
        let lines: Vec<&str> = s.lines().collect();
        assert!(
            lines[0].contains(&format!("{}: 5", t("열린 포트", "Listening ports"))),
            "{s}"
        );
        assert!(
            lines[1].contains(t("종류", "proto")) && lines[1].contains("PID"),
            "{s}"
        );
        assert!(
            lines[2].contains("tcp") && lines[2].contains("22") && lines[2].contains("sshd"),
            "{s}"
        );
        assert!(
            s.contains("udp") && s.contains(" - "),
            "an unknown pid is a dash\n{s}"
        );
        assert!(
            s.contains("Node 서버") && s.contains("/usr/local/bin/node"),
            "{s}"
        );
        let foot = lines[8];
        assert!(
            foot.contains(&format!("F8 {}", t("종료", "end")))
                && foot.contains(&format!("/ {}", t("거르기", "filter"))),
            "{s}"
        );
    }

    #[test]
    fn the_title_and_the_footer_show_the_filter_and_the_notes() {
        let mut p = pane();
        press(&mut p, KeyCode::Char('/'));
        type_str(&mut p, "ssh");
        let s = draw(&mut p, 80, 8);
        assert!(s.lines().next().unwrap().contains("2/5"), "{s}");
        assert!(s.contains(&format!("/ssh{}", crate::ui::CARET)), "{s}");
        assert!(!s.contains("8080"), "{s}");
        // nothing matches
        type_str(&mut p, "zzz");
        let s = draw(&mut p, 80, 8);
        assert!(
            s.contains(t("일치하는 항목 없음", "Nothing matches")),
            "{s}"
        );
        // a failing tool: its note shows where the rows would be
        let snap = Snapshot {
            rows: vec![],
            notes: vec!["ss: not found, 한글".into()],
        };
        let mut p = pane_with(snap, Arc::new(Spy::default()), Platform::Linux);
        let s = draw(&mut p, 80, 8);
        assert!(s.contains("ss: not found"), "{s}");
    }

    #[test]
    fn a_tiny_area_does_not_panic_and_long_names_are_cut_to_the_width() {
        let mut p = pane();
        for (w, h) in [(1, 1), (5, 3), (20, 4), (30, 2), (60, 12)] {
            let _ = draw(&mut p, w, h);
        }
        let r = row(
            Proto::Tcp,
            "0.0.0.0",
            1,
            Some(2),
            "한글한글한글한글한글한글한글한글한글한글",
        );
        for w in 0..80 {
            assert_eq!(row_text(&r, w).width(), w);
        }
    }

    #[test]
    fn real_world_control_characters_in_names_are_not_drawn() {
        let r = row(Proto::Tcp, "*", 1, Some(2), "a\x1b[31mb");
        assert!(!row_text(&r, 60).contains('\x1b'));
    }

    // -------------------------------------------------------- connections

    fn conn(local: (&str, u16), peer: (&str, u16), state: &str, pid: u32, name: &str) -> PortRow {
        PortRow {
            peer: Some(crate::ports::Peer {
                addr: peer.0.into(),
                port: peer.1,
                state: state.into(),
            }),
            ..row(Proto::Tcp, local.0, local.1, Some(pid), name)
        }
    }

    pub(crate) fn conns_sample() -> Snapshot {
        Snapshot {
            rows: vec![
                conn(
                    ("192.0.2.23", 51000),
                    ("198.51.100.4", 443),
                    "ESTABLISHED",
                    41,
                    "browser",
                ),
                conn(
                    ("192.0.2.23", 51001),
                    ("198.51.100.4", 443),
                    "CLOSE_WAIT",
                    41,
                    "browser",
                ),
                conn(
                    ("2001:db8::23", 51002),
                    ("2001:db8:aaaa:bbbb::2", 8443),
                    "ESTABLISHED",
                    42,
                    "agent",
                ),
                conn(
                    ("127.0.0.1", 51003),
                    ("127.0.0.1", 5432),
                    "SYN_SENT",
                    43,
                    "Node 서버",
                ),
            ],
            notes: vec![],
        }
    }

    fn conns_pane(snap: Snapshot) -> PortsPane {
        let mut p = PortsPane::with_source(
            Box::new(move || {
                let (tx, rx) = mpsc::channel();
                tx.send(snap.clone()).unwrap();
                rx
            }),
            Arc::new(Spy::default()),
            Platform::Linux,
        )
        .connections();
        assert!(p.tick());
        p
    }

    #[test]
    fn two_connections_to_one_peer_are_two_rows_and_the_cursor_knows_them_apart() {
        let mut snap = conns_sample();
        let mut p = conns_pane(snap.clone());
        // the same local end, another peer
        snap.rows[1] = conn(
            ("192.0.2.23", 51000),
            ("198.51.100.9", 443),
            "ESTABLISHED",
            41,
            "browser",
        );
        press(&mut p, KeyCode::Down);
        assert_eq!(p.selected().unwrap().port, 51001);
        p.set_rows(snap.clone());
        press(&mut p, KeyCode::Home);
        press(&mut p, KeyCode::Down);
        let want = p.selected().unwrap().clone();
        snap.rows.swap(0, 1);
        p.set_rows(snap);
        assert_eq!(p.selected(), Some(&want));
    }

    #[test]
    fn the_connections_filter_reads_the_peer_both_ports_the_name_and_the_state() {
        for (needle, want) in [
            ("198.51.100", 2),
            ("8443", 1),
            ("51003", 1),
            ("node", 1),
            ("close_w", 1),
            ("established", 2),
            ("192.0.2.23", 0),
        ] {
            let mut p = conns_pane(conns_sample());
            press(&mut p, KeyCode::Char('/'));
            type_str(&mut p, needle);
            assert_eq!(p.shown().len(), want, "{needle}");
        }
    }

    #[test]
    fn ending_from_a_connection_names_no_port() {
        let mut p = conns_pane(conns_sample());
        assert_eq!(
            press(&mut p, KeyCode::F(8)),
            Outcome::Kill {
                pid: 41,
                name: "browser".into(),
                port: None
            }
        );
        assert_eq!(press(&mut p, KeyCode::Enter), Outcome::Cwd(41));
    }

    #[test]
    fn the_connection_columns_narrow_in_steps_and_keep_peer_pid_and_process() {
        for (lang, head) in [
            (
                crate::i18n::Lang::Ko,
                ["종류", "상대", "이쪽", "상태", "PID", "프로세스"],
            ),
            (
                crate::i18n::Lang::En,
                ["proto", "peer", "local", "state", "PID", "process"],
            ),
        ] {
            crate::i18n::with_lang(lang, || {
                let mut p = conns_pane(conns_sample());
                let wide = draw(&mut p, 110, 10);
                for h in head {
                    assert!(wide.contains(h), "{h}\n{wide}");
                }
                assert!(wide.contains("192.0.2.23:51000"), "{wide}");
                assert!(wide.contains("198.51.100.4:443"), "{wide}");
                assert!(wide.contains("[2001:db8:aaaa:bbbb::2]:8443"), "{wide}");
                assert!(wide.contains("[2001:db8::23]:51002"), "{wide}");
                // narrower: the local side is its port
                let mid = draw(&mut p, 80, 10);
                assert!(
                    !mid.contains("192.0.2.23") && mid.contains("51000"),
                    "{mid}"
                );
                assert!(
                    mid.contains("ESTABLISHED") && mid.contains(head[2]),
                    "{mid}"
                );
                // narrower still: no state; a long address keeps its port
                let small = draw(&mut p, 50, 10);
                assert!(
                    !small.contains("ESTAB") && !small.contains(head[3]),
                    "{small}"
                );
                for s in [
                    "198.51.100.4:443",
                    "]:8443",
                    "Node 서버",
                    "browser",
                    "41",
                    head[4],
                ] {
                    assert!(small.contains(s), "{s}\n{small}");
                }
                let tiny = draw(&mut p, 36, 10);
                assert!(
                    tiny.contains("198.51.100.4:443") && tiny.contains("41"),
                    "{tiny}"
                );
                assert!(tiny.contains("brow"), "{tiny}");
            });
        }
    }

    #[test]
    fn a_connection_row_is_exactly_as_wide_as_asked_and_holds_no_control_characters() {
        let bad = conn(
            ("192.0.2.23", 1),
            ("198.51.100.4\u{1b}", 2),
            "ODD\u{7}WORD 상태가 아주 길다",
            3,
            "a\nb",
        );
        for w in 0..140 {
            for r in conns_sample().rows.iter().chain([&bad]) {
                let t = conn_text(r, w);
                assert_eq!(t.width(), w, "{w}: {t:?}");
                assert!(!t.chars().any(char::is_control), "{t:?}");
            }
        }
    }

    #[test]
    fn the_connections_title_and_empty_list() {
        let empty = Snapshot::default();
        for (lang, title, none) in [
            (crate::i18n::Lang::Ko, "연결", "연결된 것이 없음"),
            (crate::i18n::Lang::En, "Connections", "No connections"),
        ] {
            crate::i18n::with_lang(lang, || {
                let mut p = conns_pane(empty.clone());
                let s = draw(&mut p, 60, 8);
                assert!(s.contains(title) && s.contains(none), "{s}");
            });
        }
    }
}
