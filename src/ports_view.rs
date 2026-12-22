//! The listening ports pane: the rows the worker of [`crate::ports`]
//! collected, the filter, the cursor and its drawing.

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
    /// Focus goes back to the file panel (and full screen ends).
    Unfocus,
    /// A message for the status line.
    Notice(String),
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
    /// The working folder of `pid`.
    fn cwd(&self, pid: u32) -> Result<PathBuf, String>;
}

pub struct PortsPane {
    source: Source,
    runner: Arc<dyn Runner>,
    platform: Platform,
    ops: Option<Arc<dyn ProcOps>>,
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
    /// Keys go to the pane.
    pub focused: bool,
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
            focused: false,
        }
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
                KeyCode::Esc => {
                    return if self.full {
                        self.full = false;
                        Outcome::None
                    } else {
                        Outcome::Close
                    };
                }
                KeyCode::F(8) | KeyCode::Delete => return self.kill_request(),
                _ => {}
            }
        }
        // plain ways to F8 and F3 (not while the filter is typed); a symbol
        // may come with Shift
        if !self.typing && plain {
            match key.code {
                KeyCode::Char('!') => return self.kill_request(),
                KeyCode::Char('+') => {
                    self.full = !self.full;
                    return Outcome::None;
                }
                _ => {}
            }
        }
        let action = km.lookup(Context::Panel, &key);
        // a plain character is text for the filter, whatever the keymap
        // makes of it (`q` quits and `d` deletes in some presets); only the
        // cursor keys of a preset (`j` `k`) keep their job
        if let KeyCode::Char(c) = key.code
            && plain
            && !c.is_control()
            && !is_cursor_action(action)
        {
            self.typing = true;
            self.push_filter(c);
            return Outcome::None;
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
            Some(Action::View) => self.full = !self.full,
            Some(Action::Quit | Action::Monitor) => return Outcome::Close,
            Some(Action::Cancel) if self.full => self.full = false,
            Some(Action::Cancel) => return Outcome::Close,
            Some(Action::SwitchPanel) => return Outcome::Unfocus,
            _ => {}
        }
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
            _ => return None,
        }
        Some(Outcome::None)
    }

    fn push_filter(&mut self, c: char) {
        let mut f = self.filter.clone();
        f.push(c);
        self.set_filter(f);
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
            Some(row) => self.kill_outcome(row.pid, &row.name, Some(row.port)),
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

pub fn busy() -> &'static str {
    t(
        "앞선 요청이 아직 끝나지 않음",
        "The last request has not finished yet",
    )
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

type Identity = (ports::Proto, String, u16, Option<u32>);

fn identity(r: &PortRow) -> Identity {
    (r.proto, r.addr.clone(), r.port, r.pid)
}

/// Whether the row shows for the filter (`needle` is lowercase): the port
/// number or the process name contains it.
pub fn matches(row: &PortRow, needle: &str) -> bool {
    needle.is_empty()
        || row.port.to_string().contains(needle)
        || row.name.to_lowercase().contains(needle)
}

/// The key hint for the footer, from the live keymap.
pub fn hint(km: &Keymap, width: usize) -> String {
    let key = |a: Action| {
        km.keys_for(Context::Panel, a)
            .first()
            .map(ToString::to_string)
            .unwrap_or_default()
    };
    let items = [
        ("Enter".to_string(), t("작업 폴더", "cwd")),
        ("F8".to_string(), t("종료", "end")),
        ("/".to_string(), t("필터", "filter")),
        ("r".to_string(), t("새로고침", "refresh")),
        (key(Action::View), t("전체", "full")),
        (key(Action::SwitchPanel), t("패널", "panel")),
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
    for drop in [&[][..], &[4], &[4, 5], &[3, 4, 5], &[0, 3, 4, 5]] {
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
    fit_width(
        &format!(" {}: {} ", t("열린 포트", "Listening ports"), summary(p)),
        width,
    )
}

pub fn render(frame: &mut Frame, area: Rect, pane: &mut PortsPane, theme: &Theme, hint: &str) {
    let area = area.intersection(frame.area());
    if area.width == 0 || area.height == 0 {
        return;
    }
    let base = Style::default().fg(theme.fg).bg(theme.preview_bg);
    let focused = pane.focused || pane.full;
    let border = if focused {
        theme.border_active
    } else {
        theme.border
    };
    let mut border_style = Style::default().fg(border).bg(theme.preview_bg);
    if focused {
        border_style = border_style.add_modifier(Modifier::BOLD);
    }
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
    lines.push(Line::styled(
        header_text(w),
        base.add_modifier(Modifier::BOLD),
    ));
    for pos in pane.top..(pane.top + body).min(pane.order.len()) {
        let r = &pane.rows[pane.order[pos]];
        let style = if pos == pane.cursor {
            Style::default().fg(theme.cursor_fg).bg(theme.cursor_bg)
        } else {
            base
        };
        lines.push(Line::styled(row_text(r, w), style));
    }
    if pane.order.is_empty() {
        let mut msgs: Vec<String> = pane.notes.clone();
        if pane.loading {
            msgs.push(t("수집 중…", "Collecting…").into());
        } else if msgs.is_empty() && !pane.filter.is_empty() {
            msgs.push(t("일치하는 항목 없음", "Nothing matches").into());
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
        format!(
            " /{}_ · Enter {} · Esc {}",
            sanitize(&pane.filter),
            t("확인", "ok"),
            t("지우기", "clear")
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
mod tests {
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
    fn typing_without_the_slash_starts_the_filter() {
        let mut p = pane();
        press(&mut p, KeyCode::Char('5'));
        assert!(p.typing());
        press(&mut p, KeyCode::Char('4'));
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
    fn esc_and_the_ports_key_close_and_esc_ends_full_screen_first() {
        let mut p = pane();
        assert_eq!(press(&mut p, KeyCode::Esc), Outcome::Close);
        let alt_m = KeyEvent::new(KeyCode::Char('m'), KeyModifiers::ALT);
        assert_eq!(p.key(alt_m, &km()), Outcome::Close);
        // also while a filter is being typed
        press(&mut p, KeyCode::Char('/'));
        assert_eq!(p.key(alt_m, &km()), Outcome::Close);
        let mut p = pane();
        p.full = true;
        assert_eq!(press(&mut p, KeyCode::Esc), Outcome::None);
        assert!(!p.full);
        assert_eq!(press(&mut p, KeyCode::Tab), Outcome::Unfocus);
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
            render(f, area, p, &th(), &hint(&km(), usize::from(w)));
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
                && foot.contains(&format!("/ {}", t("필터", "filter"))),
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
        assert!(s.contains("/ssh_"), "{s}");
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
}
