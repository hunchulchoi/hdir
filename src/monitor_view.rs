//! The monitor pane: tabs (overview, system, processes, listening ports,
//! connections, network) over the samples of [`crate::monitor`], two ports
//! panes (listening ports, connections) and the network pane.

use crate::spots;
use std::ops::Range;
use std::sync::Arc;
use std::time::Duration;

use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};
use unicode_width::UnicodeWidthStr;

use crate::compare_view::sanitize;
use crate::i18n::t;
use crate::keymap::{Action, Context, Keymap};
use crate::monitor::{self, ProcSnap, Snapshot, SortKey, Worker};
use crate::monitor_extra::Extra;
use crate::monitor_remote;
use crate::netinfo;
use crate::netinfo_view::{self, NetPane};
use crate::ports::{self, Platform, SystemRunner};
use crate::ports_view::{self, Outcome, PortsPane, Reply};
use crate::session::RemoteSession;
use crate::sysinfo_tab::{self, MachineClock};
use crate::sysinfo_view::{self, SysInfoPane};
use crate::theme::Theme;
use crate::ui::{fit_width, human_size};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Tab {
    #[default]
    Overview,
    SystemInfo,
    Processes,
    Ports,
    Connections,
    Network,
}

impl Tab {
    pub const ALL: [Tab; 6] = [
        Tab::Overview,
        Tab::SystemInfo,
        Tab::Processes,
        Tab::Ports,
        Tab::Connections,
        Tab::Network,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Tab::Overview => t("개요", "Overview"),
            Tab::Processes => t("프로세스", "Processes"),
            Tab::Ports => t("포트", "Ports"),
            Tab::Connections => t("연결", "Connections"),
            Tab::Network => t("네트워크", "Network"),
            Tab::SystemInfo => t("시스템", "System"),
        }
    }

    /// Whether the samples of this tab need the processes.
    fn wants_procs(self) -> bool {
        matches!(self, Tab::Overview | Tab::Processes)
    }

    fn step(self, by: isize) -> Tab {
        let at = Tab::ALL.iter().position(|&x| x == self).unwrap_or(0) as isize;
        Tab::ALL[(at + by).rem_euclid(Tab::ALL.len() as isize) as usize]
    }
}

pub struct MonitorPane {
    worker: Worker,
    ports: PortsPane,
    conns: PortsPane,
    net: NetPane,
    sysinfo: SysInfoPane,
    tab: Tab,
    snap: Option<Snapshot>,
    sort: SortKey,
    reverse: bool,
    filter: String,
    typing: bool,
    /// Indexes into the processes of `snap` that pass the filter, sorted.
    order: Vec<usize>,
    cursor: usize,
    top: usize,
    /// Rows the last drawing showed (what PageUp / PageDown move by).
    page: usize,
    /// Full screen asked for (a narrow window shows it full anyway).
    pub full: bool,
    /// The server this pane is about (none: this computer).
    host: Option<String>,
    /// What ending a process of the process list means, where that list is
    /// not one of this computer or of a server with `sh`.
    proc_ops: Option<Arc<dyn ports_view::ProcOps>>,
    /// The last sample was an error and the data on screen is the one
    /// before it.
    stale_error: Option<String>,
    /// What the network and system tabs ask a Windows server ends when the
    /// tab is left.
    looks: Option<crate::info_windows::Looks>,
    /// The overview's lines about updates and folder sizes (none in a pane
    /// that was given none).
    extra: Option<Extra>,
    /// Closing the pane tells a server's running commands to stop.
    _guard: Option<monitor_remote::CloseGuard>,
}

impl MonitorPane {
    /// The real thing: this computer, sampled every second on a worker.
    pub fn open(tab: Tab) -> Self {
        let worker = Worker::spawn(
            monitor::system_sampler,
            Duration::from_secs(1),
            tab.wants_procs(),
        );
        let ports = PortsPane::deferred(
            Box::new(ports::spawn_collect),
            Arc::new(SystemRunner::default()),
            Platform::current(),
        );
        let conns = PortsPane::deferred(
            Box::new(ports::spawn_collect_conns),
            Arc::new(SystemRunner::default()),
            Platform::current(),
        );
        let net = NetPane::new(Box::new(netinfo::spawn_collect));
        let sysinfo = SysInfoPane::new(Box::new(sysinfo_tab::spawn_collect));
        Self::with_parts(worker, ports, tab)
            .with_conns(conns)
            .with_net(net)
            .with_sysinfo(sysinfo)
    }

    /// A server's monitor: its script is run every two seconds over the
    /// ssh session on a worker, its ports and process ending go there too.
    /// Closing the pane stops what runs. Its readers are not counted, so
    /// quitting does not wait for them: hdir opens a server's monitor with
    /// [`open_remote_counted`](Self::open_remote_counted).
    pub fn open_remote(session: Arc<RemoteSession>, tab: Tab) -> Self {
        Self::open_remote_every(session, tab, monitor_remote::REMOTE_EVERY)
    }

    /// [`open_remote`](Self::open_remote) with another interval.
    pub fn open_remote_every(session: Arc<RemoteSession>, tab: Tab, every: Duration) -> Self {
        Self::open_remote_counted(session, tab, every, &Arc::default())
    }

    /// As [`open_remote_every`](Self::open_remote_every), `readers` counting
    /// the sampling, port-, connection- and network-listing workers still alive.
    pub fn open_remote_counted(
        session: Arc<RemoteSession>,
        tab: Tab,
        every: Duration,
        readers: &Arc<()>,
    ) -> Self {
        if session.is_sftp() {
            return Self::open_windows(&session, tab, every, readers);
        }
        let guard = monitor_remote::CloseGuard::new();
        let sampler =
            monitor_remote::RemoteSampler::new(Arc::clone(&session), guard.flag()).counted(readers);
        let worker = Worker::spawn(move || Box::new(sampler), every, tab.wants_procs());
        let ports = PortsPane::deferred(
            crate::ports_remote::ports_source_counted(Arc::clone(&session), guard.flag(), readers),
            Arc::new(SystemRunner::default()),
            Platform::Linux,
        )
        .with_ops(Arc::new(crate::ports_remote::RemoteOps::new(Arc::clone(
            &session,
        ))));
        // its ending and folders go through the ports pane's
        let conns = PortsPane::deferred(
            crate::ports_remote::conns_source_counted(Arc::clone(&session), guard.flag(), readers),
            Arc::new(SystemRunner::default()),
            Platform::Linux,
        );
        let net = NetPane::new(netinfo::remote_source_counted(
            Arc::clone(&session),
            guard.flag(),
            readers,
        ));
        let sysinfo = SysInfoPane::new(sysinfo_tab::remote_source_counted(
            Arc::clone(&session),
            guard.flag(),
            readers,
        ));
        let name = session.name.clone();
        let mut pane = Self::with_parts(worker, ports, tab)
            .with_conns(conns)
            .with_net(net)
            .with_sysinfo(sysinfo);
        pane.host = Some(name);
        pane._guard = Some(guard);
        pane
    }

    /// The monitor of a Windows server.
    fn open_windows(
        session: &Arc<RemoteSession>,
        tab: Tab,
        every: Duration,
        readers: &Arc<()>,
    ) -> Self {
        use crate::monitor_windows::WindowsSampler;
        use crate::ports_windows::{SharedList, WindowsOps, conns_source, ports_source};
        let guard = monitor_remote::CloseGuard::new();
        // each tab ends what its own list shows
        let lists = [(); 3].map(|()| SharedList::default());
        let ops = WindowsOps::new(session, &lists[0]);
        let sampler = WindowsSampler::new(Arc::clone(session), guard.flag(), readers, &lists[0]);
        let worker = Worker::spawn(move || Box::new(sampler), every, tab.wants_procs());
        let pane = |source, list| {
            let runner = Arc::new(SystemRunner::default());
            PortsPane::deferred(source, runner, Platform::Windows)
                .with_ops(Arc::new(ops.beside(list)))
        };
        let ports = pane(
            ports_source(session, guard.flag(), readers, &lists[1]),
            &lists[1],
        );
        let conns = pane(
            conns_source(session, guard.flag(), readers, &lists[2]),
            &lists[2],
        );
        let looks = crate::info_windows::Looks::default();
        let net = NetPane::new(crate::info_windows::net_source(session, &looks, readers));
        let sysinfo = SysInfoPane::new(crate::info_windows::sys_source(session, &looks, readers));
        let mut pane = Self::with_parts(worker, ports, tab)
            .with_conns(conns)
            .with_net(net)
            .with_sysinfo(sysinfo);
        pane.host = Some(session.name.clone());
        pane.proc_ops = Some(Arc::new(ops));
        pane._guard = Some(guard);
        pane.looks = Some(looks);
        pane
    }

    /// Ending a process gives it no chance to save (a Windows server).
    pub fn ends_by_force(&self) -> bool {
        self.proc_ops.as_ref().is_some_and(|ops| ops.forced())
    }

    /// A pane over a worker and a ports pane of the caller's.
    pub fn with_parts(worker: Worker, ports: PortsPane, tab: Tab) -> Self {
        let mut pane = Self {
            worker,
            ports,
            conns: PortsPane::empty().connections(),
            net: NetPane::empty(),
            sysinfo: SysInfoPane::empty(),
            tab,
            snap: None,
            sort: SortKey::Cpu,
            reverse: false,
            filter: String::new(),
            typing: false,
            order: Vec::new(),
            cursor: 0,
            top: 0,
            page: 10,
            full: false,
            host: None,
            proc_ops: None,
            stale_error: None,
            looks: None,
            extra: None,
            _guard: None,
        };
        pane.enter_tab();
        pane
    }

    pub fn tab(&self) -> Tab {
        self.tab
    }

    /// The server this pane shows (none: this computer).
    pub fn host(&self) -> Option<&str> {
        self.host.as_deref()
    }

    /// Why the newest sample failed, while the data shown is the one before.
    pub fn stale_error(&self) -> Option<&str> {
        self.stale_error.as_deref()
    }

    pub fn set_host(&mut self, host: String) {
        self.host = Some(host);
    }

    pub fn snapshot(&self) -> Option<&Snapshot> {
        self.snap.as_ref()
    }

    pub fn selected(&self) -> Option<&ProcSnap> {
        let i = *self.order.get(self.cursor)?;
        self.snap.as_ref()?.procs.get(i)
    }

    pub fn sort(&self) -> (SortKey, bool) {
        (self.sort, self.reverse)
    }

    pub fn filter(&self) -> &str {
        &self.filter
    }

    pub fn typing(&self) -> bool {
        self.typing
    }

    #[cfg(test)]
    pub(crate) fn ports_filter(&self) -> &str {
        self.ports.filter()
    }

    /// The pids of the process list as it shows.
    pub fn shown_pids(&self) -> Vec<u32> {
        let Some(snap) = &self.snap else {
            return Vec::new();
        };
        self.order.iter().map(|&i| snap.procs[i].pid).collect()
    }

    pub fn ports(&self) -> &PortsPane {
        &self.ports
    }

    pub fn net(&self) -> &NetPane {
        &self.net
    }

    pub fn sysinfo(&self) -> &SysInfoPane {
        &self.sysinfo
    }

    pub fn conns(&self) -> &PortsPane {
        &self.conns
    }

    /// Feed the connections tab from `conns`.
    pub fn with_conns(mut self, conns: PortsPane) -> Self {
        self.conns = conns.connections();
        if self.tab == Tab::Connections {
            self.conns.refresh();
        }
        self
    }

    /// Feed the network tab from `net`.
    pub fn with_net(mut self, net: NetPane) -> Self {
        self.net = net;
        if self.tab == Tab::Network {
            self.net.refresh();
        }
        self
    }

    /// Feed the system info tab from `sysinfo`.
    pub fn with_sysinfo(mut self, sysinfo: SysInfoPane) -> Self {
        self.sysinfo = sysinfo;
        if self.tab == Tab::SystemInfo {
            self.sysinfo.refresh();
        }
        self
    }

    /// Show the lines of `extra` in the overview.
    pub fn with_extra(mut self, extra: Extra) -> Self {
        self.extra = Some(extra);
        if self.tab == Tab::Overview {
            self.enter_tab();
        }
        self
    }

    /// The settings came.
    pub fn set_blind(&mut self, blind: bool) {
        if let Some(extra) = &mut self.extra {
            extra.set_blind(blind);
        }
    }

    /// `offline_mode` was changed while the window is open.
    pub fn set_offline(&mut self, offline: bool) {
        if let Some(extra) = &mut self.extra {
            extra.set_offline(offline);
        }
    }

    /// Take what the workers sent; true when something visible changed.
    pub fn tick(&mut self) -> bool {
        let mut changed = self.extra.as_mut().is_some_and(Extra::tick);
        if let Some(mut s) = self.worker.latest() {
            let keep = self.selected().map(|p| p.pid);
            // a failed sample of a server after good ones: the data stays,
            // the error shows beside it and the next sample may be good. A
            // local error is the end of the sampler (a panic): the screen
            // says so.
            if self.host.is_some()
                && s.error.is_some()
                && self.snap.as_ref().is_some_and(|o| o.error.is_none())
            {
                self.stale_error = s.error.take();
                self.ports.tick();
                self.conns.tick();
                self.net.tick();
                self.sysinfo.tick();
                return true;
            }
            self.stale_error = None;
            // a sample taken without them: the list stays as it was
            if s.procs_skipped
                && let Some(old) = self.snap.as_mut()
            {
                s.procs = std::mem::take(&mut old.procs);
            }
            self.snap = Some(s);
            self.rebuild(keep);
            changed = true;
        }
        changed |= self.ports.tick() | self.conns.tick() | self.net.tick() | self.sysinfo.tick();
        if self.tab == Tab::SystemInfo {
            changed |= self.sysinfo.run_clock(MachineClock::now());
        }
        changed
    }

    fn enter_tab(&mut self) {
        // the processes cost a refresh of their own: only the tabs that
        // show them ask for it
        self.worker.want_procs(self.tab.wants_procs());
        match self.tab {
            Tab::Ports => self.ports.refresh(),
            Tab::Connections => self.conns.refresh(),
            Tab::Network => self.net.refresh(),
            Tab::SystemInfo => self.sysinfo.refresh(),
            Tab::Overview => {
                if let Some(extra) = &mut self.extra {
                    extra.enter();
                }
            }
            Tab::Processes => {}
        }
    }

    fn step_tab(&mut self, by: isize) {
        self.net.close_box();
        if let Some(looks) = &self.looks {
            looks.stop();
            self.net.forget();
            self.sysinfo.forget();
        }
        self.tab = self.tab.step(by);
        self.enter_tab();
    }

    /// Order and filter the processes; the cursor stays on `keep`.
    fn rebuild(&mut self, keep: Option<u32>) {
        let needle = self.filter.to_lowercase();
        self.order = match &self.snap {
            Some(snap) => monitor::sort_order(&snap.procs, self.sort, self.reverse)
                .into_iter()
                .filter(|&i| monitor::matches(&snap.procs[i], &needle))
                .collect(),
            None => Vec::new(),
        };
        let at = keep.and_then(|pid| {
            let snap = self.snap.as_ref()?;
            self.order.iter().position(|&i| snap.procs[i].pid == pid)
        });
        self.cursor = at
            .unwrap_or(self.cursor)
            .min(self.order.len().saturating_sub(1));
    }

    /// A filter is being typed on the tab that shows.
    pub fn typing_now(&self) -> bool {
        match self.tab {
            Tab::Overview => false,
            Tab::Processes => self.typing,
            Tab::Ports => self.ports.typing(),
            Tab::Network => self.net.typing(),
            Tab::Connections => self.conns.typing(),
            Tab::SystemInfo => self.sysinfo.typing(),
        }
    }

    pub fn key(&mut self, key: KeyEvent, km: &Keymap) -> Outcome {
        // a symbol may come with Shift
        let chord = !(key.modifiers - KeyModifiers::SHIFT).is_empty();
        if !self.typing_now() && !chord {
            match key.code {
                KeyCode::Char(']') => {
                    self.step_tab(1);
                    return Outcome::None;
                }
                KeyCode::Char('[') => {
                    self.step_tab(-1);
                    return Outcome::None;
                }
                KeyCode::Char('f') => {
                    self.full = !self.full;
                    return Outcome::None;
                }
                KeyCode::Char('q') => return Outcome::Close,
                KeyCode::Char('u') if self.tab == Tab::Overview && self.extra.is_some() => {
                    let why = self.extra.as_mut().and_then(Extra::ask);
                    return why.map_or(Outcome::None, Outcome::Notice);
                }
                KeyCode::Char('r') if self.tab == Tab::Overview && self.extra.is_some() => {
                    if let Some(extra) = &mut self.extra {
                        extra.count();
                    }
                    let again = t(
                        "휴지통·다운로드를 다시 셈",
                        "Counting trash and Downloads again",
                    );
                    return Outcome::Notice(again.into());
                }
                KeyCode::Char('r') if matches!(self.tab, Tab::Overview | Tab::Processes) => {
                    let each = t("1초마다 새로 읽는 중", "It is read again every second");
                    return Outcome::Notice(each.into());
                }
                _ => {}
            }
        }
        match self.tab {
            Tab::Overview => self.overview_key(&key, km),
            Tab::Processes => self.processes_key(&key, km),
            Tab::Ports => {
                self.ports.full = self.full;
                let out = self.ports.key(key, km);
                self.full = self.ports.full;
                out
            }
            Tab::Connections => {
                self.conns.full = self.full;
                let out = self.conns.key(key, km);
                self.full = self.conns.full;
                // the ports pane ends processes and reads folders, so it is
                // the one that knows whether a request is running
                match out {
                    Outcome::Kill { .. } | Outcome::Cwd(_) if self.ports.busy() => {
                        Outcome::Notice(ports_view::busy().into())
                    }
                    out => out,
                }
            }
            Tab::Network => {
                self.net.full = self.full;
                self.net.key(key, km)
            }
            Tab::SystemInfo => {
                self.sysinfo.full = self.full;
                self.sysinfo.key(key, km)
            }
        }
    }

    /// What the keys every tab has do (the panel's table, with Esc for
    /// closing); `None`: not one of them.
    fn common_key(&mut self, action: Option<Action>) -> Option<Outcome> {
        match action {
            Some(Action::Quit | Action::Monitor) => return Some(Outcome::Close),
            // the processes' kept filter goes before the window
            Some(Action::Cancel) if self.tab == Tab::Processes && !self.filter.is_empty() => {
                self.set_filter(String::new());
            }
            Some(Action::Cancel) => return Some(Outcome::Close),
            _ => return None,
        }
        Some(Outcome::None)
    }

    fn overview_key(&mut self, key: &KeyEvent, km: &Keymap) -> Outcome {
        let action = lookup(key, km);
        if let KeyCode::Char(c) = key.code
            && ports_view::no_use_for(key, action).is_some()
        {
            return Outcome::Notice(crate::toolwin::no_such_key_nor_filter(c));
        }
        self.common_key(action).unwrap_or(Outcome::None)
    }

    fn processes_key(&mut self, key: &KeyEvent, km: &Keymap) -> Outcome {
        let plain = !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        if crate::toolwin::end_typing(&mut self.typing, key.code) {
            return Outcome::None;
        }
        if self.typing {
            match key.code {
                KeyCode::Esc => {
                    self.typing = false;
                    self.set_filter(String::new());
                    return Outcome::None;
                }
                KeyCode::Enter => {
                    self.typing = false;
                    return Outcome::None;
                }
                KeyCode::Backspace => {
                    let mut f = self.filter.clone();
                    if f.pop().is_none() {
                        self.typing = false;
                    }
                    self.set_filter(f);
                    return Outcome::None;
                }
                KeyCode::Char(c) if plain && !c.is_control() => {
                    self.push_filter(c);
                    return Outcome::None;
                }
                _ => {}
            }
        } else if plain {
            match key.code {
                KeyCode::Char('/') => {
                    self.typing = true;
                    return Outcome::None;
                }
                KeyCode::Char('>') => return self.step_sort(1),
                KeyCode::Char('<') => return self.step_sort(-1),
                KeyCode::Char('=') => return self.reverse_sort(),
                // plain ways to F8 (not while the filter is typed)
                KeyCode::Char('d' | '!') | KeyCode::F(8) | KeyCode::Delete => {
                    return self.kill_request();
                }
                KeyCode::Char('o') => return self.folder_request(),
                _ => {}
            }
        }
        let action = lookup(key, km);
        if let Some(no) = ports_view::no_use_for(key, action) {
            return no;
        }
        match action {
            Some(Action::CursorUp) => self.move_by(-1),
            Some(Action::CursorDown) => self.move_by(1),
            Some(Action::PageUp) => self.move_by(-(self.page.max(1) as isize)),
            Some(Action::PageDown) => self.move_by(self.page.max(1) as isize),
            Some(Action::Home) => self.cursor = 0,
            Some(Action::End) => self.cursor = self.order.len().saturating_sub(1),
            Some(Action::Enter) => return self.folder_request(),
            Some(Action::Delete) => return self.kill_request(),
            other => return self.common_key(other).unwrap_or(Outcome::None),
        }
        Outcome::None
    }

    /// The files go to the folder it works in.
    fn folder_request(&self) -> Outcome {
        match self.selected() {
            Some(p) => self.ports.cwd_outcome(Some(p.pid)),
            None => Outcome::None,
        }
    }

    fn kill_request(&self) -> Outcome {
        match self.selected() {
            Some(p) => {
                let out = self.ports.kill_outcome(Some(p.pid), &p.name, None);
                ports_view::refused(self.proc_ops.as_deref(), out)
            }
            None => Outcome::None,
        }
    }

    /// `>` and `<`: the next and the previous sort key (CPU, memory, PID,
    /// name), each in its natural order.
    fn step_sort(&mut self, by: isize) -> Outcome {
        const KEYS: [SortKey; 4] = [SortKey::Cpu, SortKey::Mem, SortKey::Pid, SortKey::Name];
        let at = KEYS.iter().position(|&k| k == self.sort).unwrap_or(0) as isize;
        let keep = self.selected().map(|p| p.pid);
        self.sort = KEYS[(at + by).rem_euclid(KEYS.len() as isize) as usize];
        self.reverse = false;
        self.rebuild(keep);
        Outcome::None
    }

    /// `=`: the other direction.
    fn reverse_sort(&mut self) -> Outcome {
        let keep = self.selected().map(|p| p.pid);
        self.reverse = !self.reverse;
        self.rebuild(keep);
        Outcome::None
    }

    fn push_filter(&mut self, c: char) {
        let mut f = self.filter.clone();
        f.push(c);
        self.set_filter(f);
    }

    fn set_filter(&mut self, f: String) {
        let keep = self.selected().map(|p| p.pid);
        self.filter = f;
        self.rebuild(keep);
    }

    fn move_by(&mut self, d: isize) {
        let last = self.order.len().saturating_sub(1);
        self.cursor = self.cursor.saturating_add_signed(d).min(last);
    }

    pub fn take_reply(&mut self) -> Option<Reply> {
        self.ports.take_reply()
    }

    /// Read the working folder of `pid` for `panel` on a worker.
    pub fn start_cwd(&mut self, pid: u32, panel: usize) -> bool {
        self.ports.start_cwd(pid, panel)
    }

    /// Ask `pid` (listed as `name`) to end on a worker, after checking
    /// that it is still that process.
    pub fn start_kill(&mut self, pid: u32, name: &str) -> bool {
        self.ports.start_kill(pid, name)
    }

    pub fn busy(&self) -> bool {
        self.ports.busy()
    }

    /// The list of the tab is asked again (after an end request).
    pub fn refresh(&mut self) {
        match self.tab {
            Tab::Ports => self.ports.refresh(),
            Tab::Connections => self.conns.refresh(),
            Tab::Overview | Tab::Processes | Tab::Network | Tab::SystemInfo => {}
        }
    }
}

/// The key as the panel's table sees it, with Esc for "cancel": here it
/// closes.
fn lookup(key: &KeyEvent, km: &Keymap) -> Option<Action> {
    if key.modifiers == KeyModifiers::NONE && key.code == KeyCode::Esc {
        Some(Action::Cancel)
    } else {
        km.lookup(Context::Panel, key)
    }
}

/// The key hint for the footer, from the live keymap: spelled out where it
/// fits in `width` columns, else closer together, then with the least
/// useful items left out.
/// `beside`: the pane stands beside the files, which Tab goes to.
/// `to_files`: the key that goes to the files, when it stands beside them.
pub fn hint(width: usize, tab: Tab, to_files: Option<&str>) -> String {
    let view = ("f".to_string(), t("전체", "full"));
    let close = ("Esc".to_string(), t("닫기", "close"));
    let tabs = ("[ ]".to_string(), t("탭", "tab"));
    // most important first
    let mut items: Vec<(String, &str)> = match tab {
        Tab::Overview => vec![
            close,
            tabs,
            view,
            ("u".into(), t("업데이트 확인", "check updates")),
            ("r".into(), t("크기 다시", "recount")),
        ],
        Tab::Processes => vec![
            close,
            tabs,
            view,
            ("/".into(), t("거르기", "filter")),
            ("d".into(), t("종료", "end")),
            ("Enter".into(), t("작업 폴더", "cwd")),
            ("< > =".into(), t("정렬", "sort")),
        ],
        Tab::Network => vec![
            close,
            tabs,
            view,
            ("/".into(), t("거르기", "filter")),
            ("Enter".into(), t("값", "values")),
            ("r".into(), t("새로고침", "refresh")),
        ],
        Tab::SystemInfo => vec![
            close,
            tabs,
            view,
            ("/".into(), t("거르기", "filter")),
            ("y".into(), t("복사", "copy")),
            ("r".into(), t("새로고침", "refresh")),
        ],
        Tab::Ports | Tab::Connections => vec![
            close,
            tabs,
            view,
            ("/".into(), t("거르기", "filter")),
            ("d".into(), t("종료", "end")),
            ("Enter".into(), t("작업 폴더", "cwd")),
            ("r".into(), t("새로고침", "refresh")),
        ],
    };
    if let Some(key) = to_files {
        items.insert(1, (key.to_string(), t("파일", "files")));
    }
    // screen order: the keys of the tab first, how to leave last
    let join = |n: usize, sep: &str, glue: &str| {
        let mut shown: Vec<&(String, &str)> = items.iter().take(n).collect();
        shown.sort_by_key(|(k, _)| match k.as_str() {
            "Esc" => 3,
            k if Some(k) == to_files => 2,
            "[ ]" => 1,
            _ => 0,
        });
        shown
            .iter()
            .map(|(k, what)| format!("{k}{glue}{what}"))
            .collect::<Vec<_>>()
            .join(sep)
    };
    for n in (1..=items.len()).rev() {
        let long = join(n, " · ", " ");
        if long.width() <= width {
            return long;
        }
        let short = join(n, " ", ":");
        if short.width() <= width {
            return short;
        }
    }
    fit_width(&join(1, " ", ":"), width)
}

/// `3d 04:12` / `04:12:05`.
pub fn fmt_uptime(secs: u64) -> String {
    let (d, h, m, s) = (secs / 86_400, secs / 3600 % 24, secs / 60 % 60, secs % 60);
    if d > 0 {
        format!("{d}d {h:02}:{m:02}")
    } else {
        format!("{h:02}:{m:02}:{s:02}")
    }
}

// ------------------------------------------------------------- drawing

/// The bars of the cores in as many columns as `width` allows, row by row.
pub fn core_rows(cores: &[f32], width: usize) -> Vec<String> {
    if cores.is_empty() || width == 0 {
        return Vec::new();
    }
    let digits = (cores.len() - 1).to_string().len();
    let label = digits + 1;
    // "C12 [bar] 100%": label, a space, the bar, a space, the percent
    let entry_w = |bar: usize| label + 1 + bar + 1 + 4;
    let bar = (width.saturating_sub(entry_w(0))).clamp(0, 8);
    let ew = entry_w(bar);
    let cols = ((width + 1) / (ew + 1)).max(1);
    let entry = |i: usize| {
        let pct = cores[i].clamp(0.0, 100.0);
        let text = format!(
            "{:<label$} {} {pct:>3.0}%",
            format!("C{i}"),
            bar_text(pct / 100.0, bar)
        );
        fit_width(&text, ew.min(width))
    };
    (0..cores.len().div_ceil(cols))
        .map(|row| {
            (0..cols)
                .map(|c| row * cols + c)
                .filter(|&i| i < cores.len())
                .map(entry)
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect()
}

fn bar_text(frac: f32, width: usize) -> String {
    let f = if frac.is_finite() {
        frac.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let filled = (f * width as f32).round() as usize;
    format!(
        "{}{}",
        "█".repeat(filled.min(width)),
        "░".repeat(width - filled.min(width))
    )
}

/// `label [bar] right` in exactly `w` columns (no bar when it would be tiny).
fn usage_line(
    label: &str,
    lw: usize,
    frac: Option<f32>,
    right: &str,
    w: usize,
    theme: &Theme,
) -> Line<'static> {
    let base = Style::default().fg(theme.fg).bg(theme.preview_bg);
    let head = format!("{} ", fit_width(&sanitize(label), lw));
    let tail = format!(" {right}");
    let fixed = head.width() + 2 + tail.width();
    if w < fixed + 3 {
        return Line::styled(fit_width(&format!("{head}{right}"), w), base);
    }
    let bw = w - fixed;
    let f = frac.unwrap_or(0.0);
    let filled = if f.is_finite() {
        (f.clamp(0.0, 1.0) * bw as f32).round() as usize
    } else {
        0
    };
    let fill = base.fg(if f > 0.9 { theme.error } else { theme.dir });
    Line::from(vec![
        Span::styled(format!("{head}["), base),
        Span::styled("█".repeat(filled.min(bw)), fill),
        Span::styled("░".repeat(bw - filled.min(bw)), base.fg(theme.border)),
        Span::styled(format!("]{tail}"), base),
    ])
}

fn rate(n: u64) -> String {
    format!("{}/s", human_size(n))
}

/// `extra`: the lines of [`Extra::lines`].
fn overview_lines(
    snap: &Snapshot,
    extra: Vec<String>,
    w: usize,
    theme: &Theme,
) -> Vec<Line<'static>> {
    let base = Style::default().fg(theme.fg).bg(theme.preview_bg);
    let head = base.add_modifier(Modifier::BOLD);
    let plain = |s: String| Line::styled(fit_width(&s, w), base);
    let wait = t("측정 중…", "measuring…");
    let mut out: Vec<Line> = Vec::new();
    if let Some(e) = &snap.error {
        return vec![plain(sanitize(e))];
    }
    // CPU
    if snap.cpu_total < 0.0 {
        out.push(usage_line("CPU", 4, None, "-", w, theme));
    } else if snap.measured {
        let right = format!("{:.1}%", snap.cpu_total);
        out.push(usage_line(
            "CPU",
            4,
            Some(snap.cpu_total / 100.0),
            &right,
            w,
            theme,
        ));
    } else {
        out.push(usage_line("CPU", 4, None, wait, w, theme));
    }
    let ratio = |used: u64, total: u64| {
        if total == 0 {
            0.0
        } else {
            used as f32 / total as f32
        }
    };
    let amount = |used: u64, total: u64| format!("{}/{}", human_size(used), human_size(total));
    out.push(usage_line(
        "Mem",
        4,
        Some(ratio(snap.mem_used, snap.mem_total)),
        &amount(snap.mem_used, snap.mem_total),
        w,
        theme,
    ));
    if snap.swap_total > 0 {
        out.push(usage_line(
            "Swap",
            4,
            Some(ratio(snap.swap_used, snap.swap_total)),
            &amount(snap.swap_used, snap.swap_total),
            w,
            theme,
        ));
    }
    let up = format!("{} {}", t("가동", "Up"), fmt_uptime(snap.uptime));
    out.push(plain(match snap.load {
        Some((a, b, c)) => format!("Load {a:.2} {b:.2} {c:.2} · {up}"),
        None => up,
    }));
    let (rx, tx) = snap.net_total();
    out.push(plain(if snap.measured {
        format!("Net  ↓ {} ↑ {}", rate(rx), rate(tx))
    } else {
        format!("Net  {wait}")
    }));
    out.extend(extra.into_iter().map(plain));
    if snap.measured {
        out.extend(
            core_rows(&snap.cpu_cores, w)
                .into_iter()
                .map(|l| Line::styled(l, base)),
        );
    }
    if !snap.disks.is_empty() {
        out.push(Line::styled(fit_width(t("디스크", "Disks"), w), head));
        let lw = (w / 3).clamp(5, 24);
        for d in &snap.disks {
            out.push(usage_line(
                &d.mount,
                lw,
                Some(ratio(d.used, d.total)),
                &amount(d.used, d.total),
                w,
                theme,
            ));
        }
    }
    if !snap.procs.is_empty() {
        out.push(Line::styled(
            fit_width(t("CPU 상위 5", "Top 5 by CPU"), w),
            head,
        ));
        for p in monitor::top_by_cpu(&snap.procs, 5) {
            let cpu = if p.cpu < 0.0 {
                "     -".to_string()
            } else if snap.measured {
                format!("{:>5.1}%", p.cpu)
            } else {
                "     …".to_string()
            };
            out.push(plain(format!("{:>7} {cpu} {}", p.pid, sanitize(&p.name))));
        }
    }
    if !snap.nets.is_empty() {
        out.push(Line::styled(fit_width(t("네트워크", "Network"), w), head));
        for n in &snap.nets {
            let text = if snap.measured {
                format!(
                    "{:<10} ↓ {} ↑ {}",
                    sanitize(&n.name),
                    rate(n.rx),
                    rate(n.tx)
                )
            } else {
                format!("{:<10} {wait}", sanitize(&n.name))
            };
            out.push(plain(text));
        }
    }
    for note in &snap.notes {
        out.push(plain(format!("· {}", sanitize(note))));
    }
    out
}

fn proc_line(p: Option<&ProcSnap>, measured: bool, marks: [&str; 5], w: usize) -> String {
    let (pid, user, cpu, mem, cmd) = match p {
        Some(p) => (
            p.pid.to_string(),
            sanitize(&p.user),
            if p.cpu < 0.0 {
                "-".into()
            } else if measured {
                format!("{:.1}", p.cpu)
            } else {
                "…".into()
            },
            human_size(p.mem),
            sanitize(if p.cmd.is_empty() { &p.name } else { &p.cmd }),
        ),
        None => (
            marks[0].into(),
            marks[1].into(),
            marks[2].into(),
            marks[3].into(),
            marks[4].into(),
        ),
    };
    // (in half of a small screen the user would leave no room for the name)
    let user = if w < 50 {
        String::new()
    } else {
        format!(" {}", fit_width(&user, 9))
    };
    fit_width(&format!(" {pid:>7}{user} {cpu:>6} {mem:>9} {cmd}"), w)
}

/// The title, and where in it the tab on screen is.
fn title_text(pane: &MonitorPane, width: usize) -> (String, Range<usize>) {
    let shown = format!("[{}]", pane.tab.label());
    let names = |tabs: &[Tab]| -> Vec<&str> { tabs.iter().map(|t| t.label()).collect() };
    let at = Tab::ALL.iter().position(|&t| t == pane.tab).unwrap_or(0);
    let mut before = names(&Tab::ALL[..at]).join(" ");
    let mut after = names(&Tab::ALL[at + 1..]).join(" ");
    if !before.is_empty() {
        before.push(' ');
    }
    if !after.is_empty() {
        after.insert(0, ' ');
    }
    let extra = match pane.tab {
        Tab::Overview => String::new(),
        Tab::Processes => {
            let total = pane.snap.as_ref().map_or(0, |s| s.procs.len());
            if pane.filter.is_empty() {
                format!(" · {total}")
            } else {
                format!(
                    " · /{} · {}/{total}",
                    sanitize(&pane.filter),
                    pane.order.len()
                )
            }
        }
        Tab::Ports => format!(" · {}", ports_view::summary(&pane.ports)),
        Tab::Connections => format!(" · {}", ports_view::summary(&pane.conns)),
        Tab::Network => format!(" · {}", netinfo_view::summary(&pane.net)),
        Tab::SystemInfo => format!(" · {}", sysinfo_view::summary(&pane.sysinfo)),
    };
    let host = pane
        .host
        .as_deref()
        .map_or_else(String::new, |h| format!(" @{}", sanitize(h)));
    // a narrow window: first without the word, then with the shown tab only,
    // so the tab and what it counts are not cut off
    let word = t("모니터", "Monitor");
    let of = format!(" {}/{}{extra}", at + 1, Tab::ALL.len());
    let after = format!("{after}{extra}");
    let choices = [
        (format!(" {word}{host}: {before}"), &after),
        (format!("{host} {before}"), &after),
        (format!("{host} "), &of),
    ];
    let wide = |(a, b): &(String, &String)| a.width() + shown.width() + b.width();
    let (head, tail) = choices
        .iter()
        .find(|c| wide(c) <= width)
        .unwrap_or(&choices[2]);
    let title = fit_width(&format!("{head}{shown}{tail}"), width);
    let title = title.trim_end().to_string();
    // (cut off in a very narrow window)
    let end = |n: usize| title.floor_char_boundary(n.min(title.len()));
    let place = end(head.len())..end(head.len() + shown.len());
    (title, place)
}

pub fn render(frame: &mut Frame, area: Rect, pane: &mut MonitorPane, theme: &Theme, hint: &str) {
    let area = area.intersection(frame.area());
    if area.width == 0 || area.height == 0 {
        return;
    }
    let base = Style::default().fg(theme.fg).bg(theme.preview_bg);
    let border_style = base.fg(theme.border_active).add_modifier(Modifier::BOLD);
    let (title, tab) = title_text(pane, usize::from(area.width).saturating_sub(2));
    // (the colours of the title turned round: they stand apart in any theme)
    let mark = border_style.add_modifier(Modifier::REVERSED);
    let title = Line::from(vec![
        Span::raw(title[..tab.start].to_string()),
        Span::styled(title[tab.clone()].to_string(), mark),
        Span::raw(title[tab.end..].to_string()),
    ]);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(border_style)
        .title(title)
        .style(base);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    let w = usize::from(inner.width);
    let bar = Style::default().fg(theme.status_fg).bg(theme.status_bg);
    let body = usize::from(inner.height).saturating_sub(1);
    let mut lines: Vec<Line> = match pane.tab {
        Tab::Ports => {
            pane.ports.full = pane.full;
            ports_view::render_inner(frame, inner, &mut pane.ports, theme, hint);
            return;
        }
        Tab::Connections => {
            pane.conns.full = pane.full;
            ports_view::render_inner(frame, inner, &mut pane.conns, theme, hint);
            return;
        }
        Tab::Network => {
            // the rates of the overview's samples, once two were taken
            let rates = pane
                .snap
                .as_ref()
                .filter(|s| s.measured && s.error.is_none())
                .map(|s| [&s.nets[..], &s.nets_apart[..]].concat());
            let rates = rates.as_deref();
            netinfo_view::render_inner(frame, inner, &mut pane.net, theme, hint, rates);
            return;
        }
        Tab::SystemInfo => {
            pane.sysinfo.full = pane.full;
            sysinfo_view::render_inner(frame, inner, &mut pane.sysinfo, theme, hint);
            return;
        }
        Tab::Overview => match &pane.snap {
            Some(s) => {
                let extra = pane.extra.as_ref().map_or_else(Vec::new, |x| x.lines(w));
                overview_lines(s, extra, w, theme)
            }
            None => vec![Line::styled(
                fit_width(&format!(" {}", t("측정 중…", "measuring…")), w),
                base,
            )],
        },
        Tab::Processes => {
            let list = spots::rows(inner, 1, body.saturating_sub(1));
            process_lines(pane, theme, body, w, list)
        }
    };
    lines.truncate(body);
    while lines.len() < body {
        lines.push(Line::styled(" ".repeat(w), base));
    }
    let foot = if pane.tab == Tab::Processes && pane.typing {
        crate::ui::typing_foot(
            " /",
            &sanitize(&pane.filter),
            t(" · Enter 확인 · Esc 지우기", " · Enter ok · Esc clear"),
            w,
        )
    } else if let Some(e) = &pane.stale_error {
        format!(" ! {}", sanitize(e))
    } else {
        format!(" {hint}")
    };
    lines.push(Line::styled(fit_width(&foot, w), bar));
    lines.truncate(inner.height.into());
    frame.render_widget(Paragraph::new(lines), inner);
}

fn process_lines(
    pane: &mut MonitorPane,
    theme: &Theme,
    body: usize,
    w: usize,
    list: Rect,
) -> Vec<Line<'static>> {
    let base = Style::default().fg(theme.fg).bg(theme.preview_bg);
    let Some(snap) = &pane.snap else {
        return vec![Line::styled(
            fit_width(&format!(" {}", t("측정 중…", "measuring…")), w),
            base,
        )];
    };
    if let Some(e) = &snap.error {
        return vec![Line::styled(
            fit_width(&format!(" {}", sanitize(e)), w),
            base,
        )];
    }
    let rows = body.saturating_sub(1);
    pane.page = rows.max(1);
    if pane.cursor < pane.top {
        pane.top = pane.cursor;
    } else if rows > 0 && pane.cursor >= pane.top + rows {
        pane.top = pane.cursor + 1 - rows;
    }
    spots::note_lines(list, pane.top, pane.cursor, pane.order.len());
    // the sorted column carries the direction
    let arrow = |key: SortKey, natural_down: bool| -> &'static str {
        if pane.sort != key {
            ""
        } else if natural_down != pane.reverse {
            "▼"
        } else {
            "▲"
        }
    };
    let marks = [
        format!("PID{}", arrow(SortKey::Pid, false)),
        "USER".to_string(),
        format!("CPU%{}", arrow(SortKey::Cpu, true)),
        format!("MEM{}", arrow(SortKey::Mem, true)),
        format!("{}{}", t("명령", "COMMAND"), arrow(SortKey::Name, false)),
    ];
    let marks_ref = [
        marks[0].as_str(),
        marks[1].as_str(),
        marks[2].as_str(),
        marks[3].as_str(),
        marks[4].as_str(),
    ];
    let mut lines = vec![Line::styled(
        proc_line(None, snap.measured, marks_ref, w),
        base.add_modifier(Modifier::BOLD),
    )];
    for pos in pane.top..(pane.top + rows).min(pane.order.len()) {
        let p = &snap.procs[pane.order[pos]];
        let style = if pos == pane.cursor {
            Style::default().fg(theme.cursor_fg).bg(theme.cursor_bg)
        } else {
            base
        };
        lines.push(Line::styled(
            proc_line(Some(p), snap.measured, marks_ref, w),
            style,
        ));
    }
    if pane.order.is_empty() {
        let msg = if pane.filter.is_empty() {
            t("프로세스 없음", "No processes")
        } else {
            t("일치하는 항목 없음", "Nothing matches")
        };
        lines.push(Line::styled(fit_width(&format!(" {msg}"), w), base));
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keymap::Keymap;
    use crate::monitor::{DiskSnap, NetSnap, Sampler};
    use crate::ports::Snapshot as PortSnap;
    use crate::ports::{Platform, PortRow, Proto, RunError, Runner};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::crossterm::event::{KeyCode, KeyModifiers};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};
    use unicode_width::UnicodeWidthStr;

    fn km() -> Keymap {
        Keymap::preset("mdir").unwrap()
    }

    fn th() -> Theme {
        crate::theme::builtin("mdir").unwrap()
    }

    fn me() -> u32 {
        std::process::id()
    }

    fn proc(pid: u32, user: &str, name: &str, cpu: f32, mem: u64) -> ProcSnap {
        ProcSnap::new(pid, user.into(), cpu, mem, name.into(), String::new())
    }

    fn procs() -> Vec<ProcSnap> {
        vec![
            proc(30, "root", "zsh", 1.0, 500),
            proc(10, "hun", "Node 서버", 80.5, 9_000_000),
            proc(20, "hun", "alpha", 80.5, 100),
            proc(5, "root", "Beta", 0.0, 7_000_000),
            proc(1, "root", "init", 0.1, 1),
            proc(me(), "hun", "hdir", 0.2, 2),
            proc(77, "hun", "gamma", 3.0, 50),
        ]
    }

    fn snap(measured: bool) -> Snapshot {
        Snapshot {
            nets_apart: Vec::new(),
            measured,
            cpu_total: 37.5,
            cpu_cores: vec![10.0, 90.0, 55.5, 0.0],
            load: Some((1.5, 1.2, 0.9)),
            mem_used: 6 << 30,
            mem_total: 16 << 30,
            swap_used: 1 << 30,
            swap_total: 4 << 30,
            disks: vec![
                DiskSnap {
                    name: "disk1".into(),
                    mount: "/".into(),
                    used: 100 << 30,
                    total: 500 << 30,
                },
                DiskSnap {
                    name: "usb".into(),
                    mount: "/Volumes/한글 usb".into(),
                    used: 1 << 30,
                    total: 8 << 30,
                },
            ],
            nets: vec![
                NetSnap {
                    name: "en0".into(),
                    rx: 1_500_000,
                    tx: 300_000,
                },
                NetSnap {
                    name: "lo0".into(),
                    rx: 10,
                    tx: 10,
                },
            ],
            uptime: 93_784,
            procs: procs(),
            error: None,
            procs_skipped: false,
            notes: Vec::new(),
        }
    }

    #[derive(Default)]
    struct Spy {
        asked: Mutex<Vec<Vec<String>>>,
        answers: Mutex<std::collections::HashMap<String, Result<String, RunError>>>,
    }

    impl Runner for Spy {
        fn run(&self, argv: &[String]) -> Result<String, RunError> {
            self.asked.lock().unwrap().push(argv.to_vec());
            self.answers
                .lock()
                .unwrap()
                .get(&argv[0])
                .cloned()
                .unwrap_or(Ok(String::new()))
        }
    }

    fn port_snap() -> PortSnap {
        PortSnap {
            rows: vec![
                PortRow {
                    proto: Proto::Tcp,
                    addr: "0.0.0.0".into(),
                    port: 22,
                    pid: Some(100),
                    name: "sshd".into(),
                    exe: None,
                    peer: None,
                },
                PortRow {
                    proto: Proto::Tcp,
                    addr: "127.0.0.1".into(),
                    port: 8080,
                    pid: Some(4242),
                    name: "Node 서버".into(),
                    exe: None,
                    peer: None,
                },
            ],
            notes: vec![],
        }
    }

    struct Rig {
        pane: MonitorPane,
        tx: crate::coalesce::Sender<Snapshot>,
        collects: Arc<AtomicUsize>,
        spy: Arc<Spy>,
    }

    fn rig(tab: Tab) -> Rig {
        let (tx, rx) = crate::monitor::channel();
        let collects = Arc::new(AtomicUsize::new(0));
        let c = Arc::clone(&collects);
        let spy = Arc::new(Spy::default());
        let ports = PortsPane::deferred(
            Box::new(move || {
                c.fetch_add(1, Ordering::SeqCst);
                let (ptx, prx) = mpsc::channel();
                ptx.send(port_snap()).unwrap();
                prx
            }),
            Arc::clone(&spy) as Arc<dyn Runner>,
            Platform::Linux,
        );
        let pane = MonitorPane::with_parts(Worker::detached(rx), ports, tab);
        Rig {
            pane,
            tx,
            collects,
            spy,
        }
    }

    impl Rig {
        fn feed(&mut self, s: Snapshot) {
            self.tx.send(s).unwrap();
            assert!(self.pane.tick(), "a new sample is a change");
        }

        fn key(&mut self, code: KeyCode) -> Outcome {
            self.pane
                .key(KeyEvent::new(code, KeyModifiers::NONE), &km())
        }

        fn chars(&mut self, s: &str) {
            for c in s.chars() {
                self.key(KeyCode::Char(c));
            }
        }

        fn collected(&self) -> usize {
            self.collects.load(Ordering::SeqCst)
        }
    }

    fn draw(pane: &mut MonitorPane, w: u16, h: u16) -> String {
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| {
            let area = f.area();
            let hint = hint(usize::from(w), pane.tab(), None);
            render(f, area, pane, &th(), &hint);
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
    fn an_error_after_good_data_keeps_the_data_and_shows_the_error() {
        let mut r = rig(Tab::Overview);
        r.pane.set_host("prod".into());
        r.feed(snap(true));
        let bad = Snapshot {
            error: Some("연결 끊김 lost".into()),
            ..Snapshot::default()
        };
        r.feed(bad.clone());
        let s = r.pane.snapshot().unwrap();
        assert!(
            s.error.is_none() && s.mem_total == 16 << 30,
            "last good data"
        );
        assert_eq!(r.pane.stale_error(), Some("연결 끊김 lost"));
        let screen = draw(&mut r.pane, 80, 30);
        assert!(screen.contains("lost"), "{screen}");
        assert!(screen.contains("Load"), "{screen}");
        // a good sample clears it
        r.feed(snap(true));
        assert_eq!(r.pane.stale_error(), None);
        assert!(!draw(&mut r.pane, 80, 30).contains("lost"));
    }

    #[test]
    fn a_local_error_is_the_whole_screen_because_its_sampler_is_dead() {
        let mut r = rig(Tab::Overview);
        r.feed(snap(true));
        r.feed(Snapshot {
            error: Some("sampler panicked".into()),
            ..Snapshot::default()
        });
        assert!(r.pane.snapshot().unwrap().error.is_some());
        assert_eq!(r.pane.stale_error(), None);
        assert!(draw(&mut r.pane, 80, 20).contains("sampler panicked"));
    }

    #[test]
    fn an_error_with_no_data_yet_is_the_whole_screen() {
        let mut r = rig(Tab::Overview);
        r.feed(Snapshot {
            error: Some("no route".into()),
            ..Snapshot::default()
        });
        assert!(r.pane.snapshot().unwrap().error.is_some());
        assert!(draw(&mut r.pane, 80, 20).contains("no route"));
    }

    #[test]
    fn the_processes_tab_keeps_its_rows_through_an_error() {
        let mut r = rig(Tab::Processes);
        r.pane.set_host("prod".into());
        r.feed(snap(true));
        let before = pids(&r);
        assert!(!before.is_empty());
        r.feed(Snapshot {
            error: Some("boom".into()),
            ..Snapshot::default()
        });
        assert_eq!(pids(&r), before);
        assert!(draw(&mut r.pane, 80, 20).contains("boom"));
    }

    #[test]
    fn a_server_pane_shows_its_host_in_the_title() {
        let mut r = rig(Tab::Overview);
        assert_eq!(r.pane.host(), None);
        assert!(
            !draw(&mut r.pane, 80, 10)
                .lines()
                .next()
                .unwrap()
                .contains("prod")
        );
        r.pane.set_host("prod".into());
        let first = draw(&mut r.pane, 80, 10)
            .lines()
            .next()
            .unwrap()
            .to_string();
        assert!(first.contains("prod"), "{first}");
    }

    #[test]
    fn what_a_server_could_not_tell_shows_at_the_end_of_the_overview() {
        let mut r = rig(Tab::Overview);
        r.feed(Snapshot {
            notes: vec!["디스크: 이 서버에서 알 수 없음 / no disks".into()],
            ..snap(true)
        });
        assert!(draw(&mut r.pane, 100, 60).contains("no disks"));
    }

    fn tab_name(tab: Tab) -> String {
        format!("[{}]", tab.label())
    }

    fn pids(r: &Rig) -> Vec<u32> {
        r.pane.shown_pids()
    }

    fn size(b: u64) -> String {
        crate::ui::human_size(b)
    }

    // ------------------------------------------------------------ tabs

    /// HDIR-551: only the tab on screen stands out, whatever the width.
    #[test]
    fn the_tab_on_screen_is_marked_by_its_colour() {
        for lang in [crate::i18n::Lang::Ko, crate::i18n::Lang::En] {
            crate::i18n::with_lang(lang, || {
                for tab in Tab::ALL {
                    for (host, w) in [(None, 100u16), (None, 60), (Some("[srv] 한글"), 60)] {
                        let mut r = rig(tab);
                        r.pane.host = host.map(String::from);
                        let mut t = Terminal::new(TestBackend::new(w, 12)).unwrap();
                        t.draw(|f| render(f, f.area(), &mut r.pane, &th(), ""))
                            .unwrap();
                        let buf = t.backend().buffer();
                        let marked: String = (0..w)
                            .filter(|&x| buf[(x, 0)].modifier.contains(Modifier::REVERSED))
                            .map(|x| buf[(x, 0)].symbol().to_string())
                            .collect();
                        let marked = marked.replace(' ', "");
                        assert_eq!(marked, tab_name(tab).replace(' ', ""), "{w} {host:?}");
                    }
                }
            });
        }
        // too narrow for all of it: cut, and nothing breaks
        for w in 0..24 {
            let mut r = rig(Tab::Connections);
            r.pane.host = Some("한글-서버".into());
            let mut t = Terminal::new(TestBackend::new(w, 5)).unwrap();
            t.draw(|f| render(f, f.area(), &mut r.pane, &th(), ""))
                .unwrap();
        }
    }

    #[test]
    fn the_title_shows_the_tab_and_the_bracket_keys_go_round() {
        let mut r = rig(Tab::Overview);
        r.feed(snap(true));
        let title = |r: &mut Rig| {
            draw(&mut r.pane, 80, 12)
                .lines()
                .next()
                .unwrap()
                .to_string()
        };
        assert!(
            title(&mut r).contains(&tab_name(Tab::Overview)),
            "{}",
            title(&mut r)
        );
        r.key(KeyCode::Char(']'));
        assert_eq!(r.pane.tab(), Tab::SystemInfo);
        assert!(title(&mut r).contains(&tab_name(Tab::SystemInfo)));
        r.key(KeyCode::Char(']'));
        assert_eq!(r.pane.tab(), Tab::Processes);
        assert!(title(&mut r).contains(&tab_name(Tab::Processes)));
        r.key(KeyCode::Char(']'));
        assert_eq!(r.pane.tab(), Tab::Ports);
        assert!(title(&mut r).contains(&tab_name(Tab::Ports)));
        r.key(KeyCode::Char(']'));
        assert_eq!(r.pane.tab(), Tab::Connections);
        assert!(title(&mut r).contains(&tab_name(Tab::Connections)));
        r.key(KeyCode::Char(']'));
        assert_eq!(r.pane.tab(), Tab::Network);
        assert!(title(&mut r).contains(&tab_name(Tab::Network)));
        r.key(KeyCode::Char(']'));
        assert_eq!(r.pane.tab(), Tab::Overview, "it goes round");
        r.key(KeyCode::Char('['));
        assert_eq!(r.pane.tab(), Tab::Network);
        r.key(KeyCode::Char('['));
        assert_eq!(r.pane.tab(), Tab::Connections);
        r.key(KeyCode::Char('['));
        assert_eq!(r.pane.tab(), Tab::Ports);
        r.key(KeyCode::Char('['));
        assert_eq!(r.pane.tab(), Tab::Processes);
    }

    #[test]
    fn a_letter_or_bracket_with_any_modifier_but_shift_is_another_key() {
        let mut r = rig(Tab::Processes);
        for m in [
            KeyModifiers::CONTROL,
            KeyModifiers::ALT,
            KeyModifiers::SUPER,
            KeyModifiers::HYPER,
            KeyModifiers::META,
        ] {
            for c in ['[', ']', 'f', 'q', 'r'] {
                let done = r.pane.key(KeyEvent::new(KeyCode::Char(c), m), &km());
                assert_eq!(r.pane.tab(), Tab::Processes, "{m:?} {c}");
                assert!(!matches!(done, Outcome::Close), "{m:?} {c}");
                assert!(!r.pane.full, "{m:?} {c}");
            }
        }
        let shifted = KeyEvent::new(KeyCode::Char(']'), KeyModifiers::SHIFT);
        r.pane.key(shifted, &km());
        assert_eq!(r.pane.tab(), Tab::Ports, "a layout may need Shift for it");
    }

    #[test]
    fn a_bracket_typed_into_a_filter_is_text_not_a_tab_change() {
        let mut r = rig(Tab::Processes);
        r.feed(snap(true));
        r.key(KeyCode::Char('/'));
        r.chars("[a]");
        assert_eq!(r.pane.tab(), Tab::Processes);
        assert_eq!(r.pane.filter(), "[a]");
        // the same in the ports tab
        let mut r = rig(Tab::Ports);
        r.key(KeyCode::Char('/'));
        r.chars("]");
        assert_eq!(r.pane.tab(), Tab::Ports);
        assert_eq!(r.pane.ports().filter(), "]");
    }

    #[test]
    fn the_ports_are_collected_on_entering_their_tab_and_on_r_only() {
        let mut r = rig(Tab::Overview);
        assert_eq!(r.collected(), 0, "not for the other tabs");
        for _ in 0..3 {
            r.feed(snap(true));
        }
        assert_eq!(r.collected(), 0, "not with every sample");
        r.key(KeyCode::Char(']'));
        r.key(KeyCode::Char(']'));
        r.key(KeyCode::Char(']'));
        assert_eq!(r.pane.tab(), Tab::Ports);
        assert_eq!(r.collected(), 1, "on entering");
        r.pane.tick();
        for _ in 0..3 {
            r.feed(snap(true));
        }
        assert_eq!(r.collected(), 1, "the samples do not ask the ports");
        r.key(KeyCode::Char('r'));
        assert_eq!(r.collected(), 2, "r asks again");
        // leaving and coming back asks again
        r.pane.tick();
        r.key(KeyCode::Char(']'));
        r.key(KeyCode::Char('['));
        assert_eq!(r.collected(), 3);
        // a pane opened on the ports tab collects at once
        let r = rig(Tab::Ports);
        assert_eq!(r.collected(), 1);
    }

    // -------------------------------------------------------- overview

    #[test]
    fn the_overview_shows_every_section() {
        let mut r = rig(Tab::Overview);
        r.feed(snap(true));
        let s = draw(&mut r.pane, 100, 40);
        assert!(s.contains("CPU") && s.contains("37.5%"), "{s}");
        assert!(
            s.contains("C0") && s.contains("C3") && s.contains("90"),
            "{s}"
        );
        assert!(s.contains("1.50 1.20 0.90"), "{s}");
        assert!(
            s.contains(&format!("{}/{}", size(6 << 30), size(16 << 30))),
            "{s}"
        );
        assert!(
            s.contains(&format!("{}/{}", size(1 << 30), size(4 << 30))),
            "{s}"
        );
        assert!(s.contains("/Volumes/한글 usb"), "{s}");
        assert!(
            s.contains(&format!("{}/{}", size(100 << 30), size(500 << 30))),
            "{s}"
        );
        assert!(s.contains(&format!("{}/s", size(1_500_000))), "{s}");
        assert!(s.contains("en0") && s.contains("lo0"), "{s}");
        assert!(s.contains("1d 02:03"), "{s}");
        // the five busiest, the others not
        for name in ["Node 서버", "alpha", "gamma", "zsh", "hdir"] {
            assert!(s.contains(name), "{name}\n{s}");
        }
        assert!(!s.contains("Beta") && !s.contains("init"), "{s}");
    }

    #[test]
    fn before_the_second_sample_the_cpu_says_measuring_not_zero() {
        let mut r = rig(Tab::Overview);
        r.feed(snap(false));
        let s = draw(&mut r.pane, 100, 40);
        assert!(s.contains(crate::i18n::t("측정 중…", "measuring…")), "{s}");
        assert!(!s.contains("37.5%"), "{s}");
        r.key(KeyCode::Char(']'));
        r.key(KeyCode::Char(']'));
        let s = draw(&mut r.pane, 100, 20);
        assert!(s.contains('…'), "{s}");
        assert!(!s.contains("80.5"), "{s}");
        r.feed(snap(true));
        let s = draw(&mut r.pane, 100, 20);
        assert!(s.contains("80.5") && !s.contains('…'), "{s}");
    }

    #[test]
    fn no_sample_yet_and_a_failed_sampler_are_said_not_drawn_empty() {
        let mut r = rig(Tab::Overview);
        let s = draw(&mut r.pane, 80, 10);
        assert!(s.contains(crate::i18n::t("측정 중…", "measuring…")), "{s}");
        let bad = Snapshot {
            error: Some("no access, 한글".into()),
            ..Snapshot::default()
        };
        r.feed(bad);
        let s = draw(&mut r.pane, 80, 10);
        assert!(s.contains("no access, 한글"), "{s}");
    }

    #[test]
    fn many_cores_wrap_into_columns() {
        let cores: Vec<f32> = (0..64).map(|i| i as f32).collect();
        let wide = core_rows(&cores, 100);
        assert!(wide.len() <= 16 && wide.len() >= 8, "{}", wide.len());
        assert!(wide.iter().all(|l| l.width() <= 100));
        assert!(wide[0].contains("C0") && wide[0].contains("C"), "{wide:?}");
        let narrow = core_rows(&cores, 20);
        assert_eq!(narrow.len(), 64, "one column");
        assert!(narrow.iter().all(|l| l.width() <= 20));
        assert!(core_rows(&[], 80).is_empty());
        assert_eq!(core_rows(&cores[..4], 80).len(), 1, "four fit in one row");
        // a width too small for anything
        assert!(core_rows(&cores, 0).iter().all(|l| l.is_empty()));
        // the last core is there, with its number
        assert!(wide.join("\n").contains("C63"));
    }

    #[test]
    fn the_uptime_is_days_and_clock() {
        assert_eq!(fmt_uptime(0), "00:00:00");
        assert_eq!(fmt_uptime(59), "00:00:59");
        assert_eq!(fmt_uptime(3_661), "01:01:01");
        assert_eq!(fmt_uptime(86_400), "1d 00:00");
        assert_eq!(fmt_uptime(93_784), "1d 02:03");
        assert_eq!(fmt_uptime(40 * 86_400 + 5 * 3600 + 7 * 60 + 9), "40d 05:07");
    }

    #[test]
    fn no_size_makes_any_tab_panic_and_a_short_window_keeps_the_top_lines() {
        for tab in Tab::ALL {
            let mut r = rig(tab);
            r.feed(snap(true));
            for (w, h) in [
                (0, 0),
                (1, 1),
                (2, 2),
                (5, 3),
                (10, 4),
                (20, 5),
                (30, 6),
                (40, 8),
                (50, 24),
                (80, 24),
                (100, 40),
                (200, 60),
            ] {
                let _ = draw(&mut r.pane, w, h);
            }
        }
        // short: the CPU line is among the few rows
        let mut r = rig(Tab::Overview);
        r.feed(snap(true));
        let s = draw(&mut r.pane, 60, 6);
        assert!(s.contains("CPU") && s.contains("37.5%"), "{s}");
        // half-width and normal sizes keep their lines inside the width
        for w in [40, 50, 100] {
            for line in draw(&mut r.pane, w, 30).lines() {
                assert!(line.width() <= usize::from(w), "{line}");
            }
        }
    }

    #[test]
    fn the_overview_with_no_load_average_and_no_disks_still_draws() {
        let mut r = rig(Tab::Overview);
        let mut s = snap(true);
        s.load = None;
        s.disks.clear();
        s.nets.clear();
        s.procs.clear();
        s.swap_total = 0;
        r.feed(s);
        let out = draw(&mut r.pane, 80, 30);
        assert!(out.contains("CPU") && out.contains("1d 02:03"), "{out}");
    }

    // ------------------------------------------------------- processes

    #[test]
    fn the_processes_are_listed_busiest_first_and_the_sort_keys_step_and_reverse() {
        let mut r = rig(Tab::Processes);
        r.feed(snap(true));
        assert_eq!(pids(&r), [10, 20, 77, 30, me(), 1, 5]);
        assert_eq!(r.pane.sort(), (SortKey::Cpu, false));
        // = reverses
        r.key(KeyCode::Char('='));
        assert_eq!(r.pane.sort(), (SortKey::Cpu, true));
        assert_eq!(pids(&r), [5, 1, me(), 30, 77, 20, 10]);
        // > steps CPU -> MEM -> PID -> NAME, each in its natural order
        r.key(KeyCode::Char('>'));
        assert_eq!(r.pane.sort(), (SortKey::Mem, false));
        assert_eq!(pids(&r)[..2], [10, 5]);
        r.key(KeyCode::Char('='));
        assert_eq!(r.pane.sort(), (SortKey::Mem, true));
        assert_eq!(pids(&r)[0], 1);
        r.key(KeyCode::Char('>'));
        assert_eq!(r.pane.sort(), (SortKey::Pid, false));
        assert_eq!(pids(&r)[..3], [1, 5, 10]);
        r.key(KeyCode::Char('='));
        assert_eq!(pids(&r)[0], 77.max(me()));
        r.key(KeyCode::Char('>'));
        assert_eq!(r.pane.sort(), (SortKey::Name, false));
        assert_eq!(pids(&r)[0], 20, "alpha");
        r.key(KeyCode::Char('='));
        assert_eq!(pids(&r)[0], 30, "zsh");
        // it goes round
        r.key(KeyCode::Char('>'));
        assert_eq!(r.pane.sort(), (SortKey::Cpu, false));
        // < steps back
        r.key(KeyCode::Char('<'));
        assert_eq!(r.pane.sort(), (SortKey::Name, false));
        r.key(KeyCode::Char('<'));
        assert_eq!(r.pane.sort(), (SortKey::Pid, false));
        // the shifted keys of a keyboard come with the Shift flag
        r.pane.key(
            KeyEvent::new(KeyCode::Char('<'), KeyModifiers::SHIFT),
            &km(),
        );
        assert_eq!(r.pane.sort(), (SortKey::Mem, false));
        r.pane.key(
            KeyEvent::new(KeyCode::Char('>'), KeyModifiers::SHIFT),
            &km(),
        );
        assert_eq!(r.pane.sort(), (SortKey::Pid, false));
        assert!(r.pane.filter().is_empty() && !r.pane.typing());
    }

    #[test]
    fn a_letter_without_a_use_says_so_and_neither_sorts_nor_filters() {
        for tab in Tab::ALL {
            for c in ['n', 'c', 'm', 'p', '9', 'N'] {
                let mut r = rig(tab);
                r.feed(snap(true));
                r.pane.tick();
                let says = match tab {
                    Tab::Overview => crate::toolwin::no_such_key_nor_filter(c),
                    _ => crate::toolwin::no_such_key(c),
                };
                assert_eq!(r.key(KeyCode::Char(c)), Outcome::Notice(says), "{tab:?}");
                assert!(!r.pane.typing_now(), "{tab:?} {c}");
                assert_eq!(r.pane.sort(), (SortKey::Cpu, false), "{c}: no sort");
            }
        }
    }

    #[test]
    fn the_common_letters_do_the_same_in_every_tab_and_preset() {
        for km in [km(), Keymap::preset("vim").unwrap()] {
            for tab in Tab::ALL {
                let mut r = rig(tab);
                r.feed(snap(true));
                r.pane.tick();
                let mut hit = |c| {
                    let key = KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE);
                    r.pane.key(key, &km)
                };
                assert_eq!(hit('q'), Outcome::Close, "{tab:?}");
                assert_ne!(hit('r'), Outcome::Close, "{tab:?}");
                assert_eq!(hit('f'), Outcome::None, "{tab:?}");
                if tab == Tab::Processes {
                    assert!(matches!(hit('d'), Outcome::Kill { .. }));
                    assert!(matches!(hit('o'), Outcome::Cwd(_)));
                }
                assert!(r.pane.full, "{tab:?}");
            }
        }
    }

    #[test]
    fn what_is_typed_behind_the_slash_is_text_whatever_the_letters_do() {
        let vim = Keymap::preset("vim").unwrap();
        for tab in [Tab::Processes, Tab::Ports] {
            for km in [km(), vim.clone()] {
                for word in ["/qemu", "/dev", "/vim", "/for"] {
                    let mut r = rig(tab);
                    r.feed(snap(true));
                    r.pane.tick();
                    for c in word.chars() {
                        let out = r
                            .pane
                            .key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE), &km);
                        assert_eq!(out, Outcome::None, "{tab:?} {word} {c}");
                    }
                    assert!(!r.pane.full, "{tab:?} {word}: no full screen");
                    let typed = match tab {
                        Tab::Processes => r.pane.filter().to_string(),
                        _ => r.pane.ports().filter().to_string(),
                    };
                    assert_eq!(typed, word[1..], "{tab:?}");
                }
            }
        }
    }

    #[test]
    fn the_cursor_keys_of_the_vim_preset_still_move() {
        let vim = Keymap::preset("vim").unwrap();
        let mut r = rig(Tab::Processes);
        r.feed(snap(true));
        let down = KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE);
        r.pane.key(down, &vim);
        assert_eq!(r.pane.selected().unwrap().pid, 20);
        assert!(!r.pane.typing());
        let up = KeyEvent::new(KeyCode::Char('k'), KeyModifiers::NONE);
        r.pane.key(up, &vim);
        assert_eq!(r.pane.selected().unwrap().pid, 10);
    }

    #[test]
    fn the_header_shows_the_sort_column_and_its_direction() {
        let mut r = rig(Tab::Processes);
        r.feed(snap(true));
        let s = draw(&mut r.pane, 100, 14);
        assert!(s.contains("PID") && s.contains("CPU%▼"), "{s}");
        r.key(KeyCode::Char('='));
        assert!(draw(&mut r.pane, 100, 14).contains("CPU%▲"));
        r.key(KeyCode::Char('>'));
        r.key(KeyCode::Char('>'));
        assert!(draw(&mut r.pane, 100, 14).contains("PID▲"));
        r.key(KeyCode::Char('='));
        assert!(draw(&mut r.pane, 100, 14).contains("PID▼"));
    }

    #[test]
    fn the_rows_show_pid_user_cpu_memory_and_name() {
        let mut r = rig(Tab::Processes);
        r.feed(snap(true));
        let s = draw(&mut r.pane, 100, 14);
        let line = s.lines().find(|l| l.contains("Node 서버")).expect("row");
        assert!(
            line.contains("10") && line.contains("hun") && line.contains("80.5"),
            "{line}"
        );
        assert!(line.contains(&size(9_000_000)), "{line}");
        // a command line is shown when there is one
        let mut s2 = snap(true);
        s2.procs[0].cmd = "/bin/zsh -l --한글".into();
        r.feed(s2);
        assert!(draw(&mut r.pane, 100, 14).contains("/bin/zsh -l --한글"));
    }

    #[test]
    fn slash_filters_by_name_or_pid() {
        let mut r = rig(Tab::Processes);
        r.feed(snap(true));
        r.key(KeyCode::Char('/'));
        assert!(r.pane.typing());
        r.chars("NODE");
        assert_eq!(pids(&r), [10]);
        r.key(KeyCode::Esc);
        assert!(!r.pane.typing() && r.pane.filter().is_empty());
        assert_eq!(pids(&r).len(), 7);
        // a pid
        r.key(KeyCode::Char('/'));
        r.chars("77");
        // (our own pid may have 77 in it too)
        assert!(pids(&r).contains(&77));
        assert!(pids(&r).iter().all(|p| p.to_string().contains("77")));
        r.key(KeyCode::Enter);
        assert!(!r.pane.typing());
        assert_eq!(r.pane.filter(), "77", "Enter keeps the filter");
        r.key(KeyCode::Esc); // closes: the filter was not being typed
        let mut r = rig(Tab::Processes);
        r.feed(snap(true));
        r.chars("/2");
        assert!(r.pane.typing());
        assert!(pids(&r).contains(&20));
        assert!(pids(&r).len() < 7);
        r.key(KeyCode::Backspace);
        r.key(KeyCode::Backspace);
        assert_eq!(pids(&r).len(), 7);
        // the filter shows in the title and the footer
        r.chars("/hdir");
        let s = draw(&mut r.pane, 100, 12);
        assert!(s.contains("/hdir"), "{s}");
        assert!(s.contains("1/7"), "{s}");
    }

    #[test]
    fn the_cursor_stays_on_its_pid_when_the_order_changes() {
        let mut r = rig(Tab::Processes);
        r.feed(snap(true));
        r.key(KeyCode::Down);
        r.key(KeyCode::Down);
        assert_eq!(r.pane.selected().unwrap().pid, 77);
        // 77 becomes the busiest and 10 the idlest
        let mut s = snap(true);
        s.procs.iter_mut().find(|p| p.pid == 77).unwrap().cpu = 99.0;
        s.procs.iter_mut().find(|p| p.pid == 10).unwrap().cpu = 0.0;
        r.feed(s);
        assert_eq!(pids(&r)[0], 77);
        assert_eq!(
            r.pane.selected().unwrap().pid,
            77,
            "the cursor went with it"
        );
        // the process ended: the cursor stays inside the list
        let mut s = snap(true);
        s.procs.retain(|p| p.pid != 77);
        r.feed(s);
        assert!(r.pane.selected().is_some());
        // an empty list has no selection
        let mut s = snap(true);
        s.procs.clear();
        r.feed(s);
        assert!(r.pane.selected().is_none());
        assert_eq!(r.key(KeyCode::Enter), Outcome::None);
        assert_eq!(r.key(KeyCode::F(8)), Outcome::None);
    }

    #[test]
    fn the_cursor_moves_and_stops_at_both_ends() {
        let mut r = rig(Tab::Processes);
        r.feed(snap(true));
        r.key(KeyCode::Up);
        assert_eq!(r.pane.selected().unwrap().pid, 10);
        r.key(KeyCode::End);
        assert_eq!(r.pane.selected().unwrap().pid, 5);
        r.key(KeyCode::Down);
        assert_eq!(r.pane.selected().unwrap().pid, 5);
        r.key(KeyCode::Home);
        assert_eq!(r.pane.selected().unwrap().pid, 10);
        r.key(KeyCode::PageDown);
        assert!(r.pane.selected().unwrap().pid != 10);
    }

    #[test]
    fn enter_and_f8_go_through_the_same_checks_as_the_ports() {
        let mut r = rig(Tab::Processes);
        r.feed(snap(true));
        assert_eq!(r.key(KeyCode::Enter), Outcome::Cwd(10));
        assert_eq!(
            r.key(KeyCode::F(8)),
            Outcome::Kill {
                pid: 10,
                name: "Node 서버".into(),
                port: None
            }
        );
        assert!(matches!(
            r.key(KeyCode::Delete),
            Outcome::Kill { pid: 10, .. }
        ));
        // pid 1 and ourselves are refused with a message
        r.key(KeyCode::End);
        r.key(KeyCode::Up);
        assert_eq!(r.pane.selected().unwrap().pid, 1);
        assert!(matches!(r.key(KeyCode::F(8)), Outcome::Notice(_)));
        r.key(KeyCode::Up);
        assert_eq!(r.pane.selected().unwrap().pid, me());
        assert!(matches!(r.key(KeyCode::F(8)), Outcome::Notice(_)));
        // a request that has not answered yet: no second one
        assert!(r.pane.start_cwd(10, 0));
        assert!(r.pane.busy());
        r.key(KeyCode::Home);
        assert!(matches!(r.key(KeyCode::Enter), Outcome::Notice(_)));
        assert!(matches!(r.key(KeyCode::F(8)), Outcome::Notice(_)));
    }

    #[test]
    fn ending_a_listed_process_rechecks_its_name_on_a_worker() {
        let mut r = rig(Tab::Processes);
        r.feed(snap(true));
        r.spy
            .answers
            .lock()
            .unwrap()
            .insert("ps".into(), Ok("bash\n".into()));
        assert!(r.pane.start_kill(30, "zsh"));
        let reply = wait_reply(&mut r.pane);
        assert!(matches!(
            reply,
            Reply::Killed {
                pid: 30,
                result: Err(_)
            }
        ));
        assert!(!r.spy.asked.lock().unwrap().iter().any(|a| a[0] == "kill"));
        r.spy
            .answers
            .lock()
            .unwrap()
            .insert("ps".into(), Ok("zsh\n".into()));
        assert!(r.pane.start_kill(30, "zsh"));
        assert!(matches!(
            wait_reply(&mut r.pane),
            Reply::Killed {
                pid: 30,
                result: Ok(())
            }
        ));
        assert!(
            r.spy
                .asked
                .lock()
                .unwrap()
                .iter()
                .any(|a| a == &["kill", "-TERM", "30"])
        );
        // and the folder, for the panel that asked
        assert!(r.pane.start_cwd(30, 1));
        assert!(matches!(
            wait_reply(&mut r.pane),
            Reply::Cwd { panel: 1, .. }
        ));
    }

    fn wait_reply(p: &mut MonitorPane) -> Reply {
        let start = Instant::now();
        loop {
            if let Some(r) = p.take_reply() {
                return r;
            }
            assert!(start.elapsed() < Duration::from_secs(30), "no reply");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    // ------------------------------------------------------ the ports

    #[test]
    fn the_ports_tab_is_the_ports_pane() {
        let mut r = rig(Tab::Ports);
        r.pane.tick();
        let s = draw(&mut r.pane, 100, 12);
        assert!(s.contains(&tab_name(Tab::Ports)), "{s}");
        assert!(
            s.contains("sshd") && s.contains("8080") && s.contains("Node 서버"),
            "{s}"
        );
        // its keys: the filter, the end question with the port in it
        r.key(KeyCode::Down);
        assert_eq!(
            r.key(KeyCode::F(8)),
            Outcome::Kill {
                pid: 4242,
                name: "Node 서버".into(),
                port: Some(8080)
            }
        );
        r.key(KeyCode::Char('/'));
        r.chars("ssh");
        assert_eq!(r.pane.ports().shown().len(), 1);
        let s = draw(&mut r.pane, 100, 12);
        assert!(s.contains("1/2"), "{s}");
        r.key(KeyCode::Esc);
        assert_eq!(r.key(KeyCode::Esc), Outcome::Close);
    }

    // ------------------------------------------------------- the rest

    #[test]
    fn every_tab_closes_with_esc_or_the_monitor_key_and_gives_the_focus_back_with_tab() {
        let alt_m = KeyEvent::new(KeyCode::Char('m'), KeyModifiers::ALT);
        for tab in Tab::ALL {
            let mut r = rig(tab);
            r.feed(snap(true));
            assert_eq!(r.key(KeyCode::Esc), Outcome::Close, "{tab:?}");
            assert_eq!(r.pane.key(alt_m, &km()), Outcome::Close, "{tab:?}");
            assert_eq!(r.key(KeyCode::Tab), Outcome::None, "{tab:?}");
        }
    }

    #[test]
    fn the_size_keys_toggle_full_screen_and_esc_never_does() {
        for tab in Tab::ALL {
            let mut r = rig(tab);
            r.feed(snap(true));
            assert!(!r.pane.full);
            r.key(KeyCode::Char('f'));
            assert!(r.pane.full, "{tab:?}");
            assert_eq!(r.key(KeyCode::Esc), Outcome::Close, "{tab:?}");
            assert!(r.pane.full, "{tab:?}");
            r.key(KeyCode::F(3));
            assert!(r.pane.full, "{tab:?}: F3 is no size key");
        }
    }

    #[test]
    fn the_hint_names_the_keys_of_the_tab_and_fits_its_width() {
        for tab in Tab::ALL {
            for w in [10, 30, 60, 120] {
                let h = hint(w, tab, (w % 4 == 0).then_some("Tab"));
                assert!(h.width() <= w, "{tab:?} {w}: {h}");
            }
        }
        let p = hint(200, Tab::Processes, None);
        assert!(
            p.contains("d ") && p.contains('/') && p.contains("[ ]"),
            "{p}"
        );
        assert!(p.contains("< > =") && !p.contains("c m p n"), "{p}");
        let o = hint(200, Tab::Overview, None);
        assert!(o.contains("[ ]") && o.contains("Esc"), "{o}");
        assert!(hint(200, Tab::Ports, None).contains("[ ]"));
    }

    struct Fake(Arc<AtomicUsize>);

    impl Sampler for Fake {
        fn sample(&mut self, _procs: bool) -> Snapshot {
            snap(true)
        }
    }

    impl Drop for Fake {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }

    /// Remembers what each sample was asked for.
    struct Rec(Arc<Mutex<Vec<bool>>>);

    impl Sampler for Rec {
        fn sample(&mut self, procs: bool) -> Snapshot {
            self.0.lock().unwrap().push(procs);
            Snapshot::default()
        }
    }

    fn counting_pane(tab: Tab) -> (MonitorPane, Arc<Mutex<Vec<bool>>>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let s = Arc::clone(&seen);
        let worker = Worker::spawn(
            move || Box::new(Rec(s)),
            Duration::from_millis(5),
            tab != Tab::Ports,
        );
        let ports = PortsPane::deferred(
            Box::new(|| mpsc::channel::<PortSnap>().1),
            Arc::new(Spy::default()),
            Platform::Linux,
        );
        (MonitorPane::with_parts(worker, ports, tab), seen)
    }

    fn wait_until(what: &str, mut ok: impl FnMut() -> bool) {
        let start = Instant::now();
        while !ok() {
            assert!(start.elapsed() < Duration::from_secs(30), "{what}");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// A symbol may come with Shift.
    #[test]
    fn the_tab_keys_typed_with_shift_switch_tabs_and_a_chord_does_not() {
        let (mut pane, _seen) = counting_pane(Tab::Ports);
        let first = pane.tab();
        pane.key(
            KeyEvent::new(KeyCode::Char(']'), KeyModifiers::SHIFT),
            &km(),
        );
        assert_ne!(pane.tab(), first);
        pane.key(
            KeyEvent::new(KeyCode::Char('['), KeyModifiers::SHIFT),
            &km(),
        );
        assert_eq!(pane.tab(), first);
        for mods in [KeyModifiers::CONTROL, KeyModifiers::ALT] {
            pane.key(KeyEvent::new(KeyCode::Char(']'), mods), &km());
            assert_eq!(pane.tab(), first, "{mods:?}");
        }
    }

    #[test]
    fn no_process_refresh_happens_while_the_ports_tab_is_shown() {
        let (mut pane, seen) = counting_pane(Tab::Ports);
        // a sample is taken only when the one before has been read
        let read_until = |pane: &mut MonitorPane, what: &str, done: &dyn Fn(&[bool]) -> bool| {
            wait_until(what, || {
                pane.tick();
                done(&seen.lock().unwrap())
            });
        };
        read_until(&mut pane, "samples", &|all| all.len() >= 3);
        assert!(
            seen.lock().unwrap().iter().all(|&p| !p),
            "ports: no processes"
        );
        // the processes tab wants them
        pane.key(KeyEvent::new(KeyCode::Char('['), KeyModifiers::NONE), &km());
        assert_eq!(pane.tab(), Tab::Processes);
        read_until(&mut pane, "a sample with them", &|all| all.contains(&true));
        // and the ports tab again does not
        pane.key(KeyEvent::new(KeyCode::Char(']'), KeyModifiers::NONE), &km());
        assert_eq!(pane.tab(), Tab::Ports);
        // (one may be in the making: it is left out)
        let n = seen.lock().unwrap().len() + 1;
        read_until(&mut pane, "more samples", &|all| all.len() >= n + 3);
        let all = seen.lock().unwrap().clone();
        assert!(all[n..].iter().all(|&p| !p), "{all:?}");
    }

    #[test]
    fn a_pane_that_starts_on_a_process_tab_wants_them_from_the_first_sample() {
        let (_pane, seen) = counting_pane(Tab::Processes);
        wait_until("a sample", || !seen.lock().unwrap().is_empty());
        assert!(seen.lock().unwrap()[0]);
    }

    #[test]
    fn a_sample_without_processes_keeps_the_list_the_pane_had() {
        let mut r = rig(Tab::Processes);
        r.feed(snap(true));
        r.key(KeyCode::Down);
        let sel = r.pane.selected().unwrap().pid;
        let mut later = snap(true);
        later.procs.clear();
        later.procs_skipped = true;
        r.feed(later);
        assert_eq!(pids(&r).len(), 7, "the list stays");
        assert_eq!(r.pane.selected().unwrap().pid, sel);
        // the overview numbers are the new ones
        assert!(!r.pane.snapshot().unwrap().procs.is_empty());
    }

    #[test]
    fn the_busiest_five_of_thousands_are_the_same_as_the_sorted_ones() {
        let many: Vec<ProcSnap> = (0..5000u32)
            .map(|i| {
                proc(
                    i + 1,
                    "u",
                    &format!("p{i}"),
                    ((i * 7919) % 1000) as f32 / 10.0,
                    1,
                )
            })
            .collect();
        let top: Vec<u32> = crate::monitor::top_by_cpu(&many, 5)
            .iter()
            .map(|p| p.pid)
            .collect();
        let order = crate::monitor::sort_order(&many, SortKey::Cpu, false);
        let want: Vec<u32> = order.iter().take(5).map(|&i| many[i].pid).collect();
        assert_eq!(top, want);
    }

    #[test]
    fn closing_the_pane_stops_the_sampling_thread() {
        let live = Arc::new(AtomicUsize::new(0));
        let l = Arc::clone(&live);
        let worker = Worker::spawn(
            move || {
                l.fetch_add(1, Ordering::SeqCst);
                Box::new(Fake(l))
            },
            Duration::from_millis(5),
            true,
        );
        let ports = PortsPane::deferred(
            Box::new(|| mpsc::channel::<PortSnap>().1),
            Arc::new(Spy::default()),
            Platform::Linux,
        );
        let mut pane = MonitorPane::with_parts(worker, ports, Tab::Overview);
        let start = Instant::now();
        while pane.snapshot().is_none() {
            pane.tick();
            assert!(start.elapsed() < Duration::from_secs(30), "no sample");
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(live.load(Ordering::SeqCst), 1);
        drop(pane);
        let start = Instant::now();
        while live.load(Ordering::SeqCst) != 0 {
            assert!(
                start.elapsed() < Duration::from_secs(30),
                "thread still sampling"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    // ------------------------------------------------------------ network

    /// A monitor whose network tab is fed by the sample of its view, and
    /// the number of collections asked.
    fn net_rig(tab: Tab) -> (Rig, Arc<AtomicUsize>) {
        let asked = Arc::new(AtomicUsize::new(0));
        let a = Arc::clone(&asked);
        let net = NetPane::new(Box::new(move || {
            a.fetch_add(1, Ordering::SeqCst);
            let (tx, rx) = mpsc::channel();
            tx.send(Ok(crate::netinfo_view::tests::sample())).unwrap();
            rx
        }));
        let mut r = rig(tab);
        r.pane = r.pane.with_net(net);
        r.pane.tick();
        (r, asked)
    }

    #[test]
    fn the_network_is_collected_on_entering_its_tab_and_on_r_only() {
        let (mut r, asked) = net_rig(Tab::Overview);
        let asked = || asked.load(Ordering::SeqCst);
        for _ in 0..3 {
            r.feed(snap(true));
        }
        assert_eq!(asked(), 0);
        r.key(KeyCode::Char(']'));
        assert_eq!((r.pane.tab(), asked()), (Tab::SystemInfo, 0));
        r.key(KeyCode::Char('['));
        r.key(KeyCode::Char('['));
        assert_eq!((r.pane.tab(), asked()), (Tab::Network, 1));
        r.pane.tick();
        r.feed(snap(true));
        assert_eq!(asked(), 1, "the samples do not ask");
        r.key(KeyCode::Char('r'));
        assert_eq!(asked(), 2);
        assert_eq!(r.collected(), 0, "`r` here is not the ports'");
        // a pane opened on the tab collects at once
        let (_r, asked) = net_rig(Tab::Network);
        assert_eq!(asked.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn the_network_tab_takes_its_keys_and_joins_the_rates_of_the_samples() {
        let (mut r, _) = net_rig(Tab::Network);
        let dash = draw(&mut r.pane, 100, 24);
        assert!(dash.contains("en0") && !dash.contains("/s"), "{dash}");
        r.feed(snap(true));
        let s = draw(&mut r.pane, 100, 24);
        assert!(s.contains(&format!("{}/s", size(1_500_000))), "{s}");
        assert!(s.contains("· 3"), "the count is in the title\n{s}");
        // one that the totals leave out has its rate here too
        let mut vpn = snap(true);
        vpn.nets_apart = vec![crate::monitor::NetSnap {
            name: "utun4".into(),
            rx: 3_000_000,
            tx: 0,
        }];
        r.feed(vpn);
        let s = draw(&mut r.pane, 100, 24);
        assert!(s.contains(&format!("{}/s", size(3_000_000))), "{s}");
        // brackets in a filter are text
        r.key(KeyCode::Char('/'));
        assert!(r.pane.typing_now());
        r.chars("]");
        assert_eq!((r.pane.tab(), r.pane.net().filter()), (Tab::Network, "]"));
        r.key(KeyCode::Esc);
        r.key(KeyCode::Char('f'));
        assert!(r.pane.full);
        // the box goes with the tab
        r.key(KeyCode::Enter);
        assert!(r.pane.net().box_open());
        r.key(KeyCode::Char(']'));
        assert_eq!(r.pane.tab(), Tab::Overview);
        assert!(!r.pane.net().box_open());
        r.key(KeyCode::Char('['));
        r.pane.tick();
        r.key(KeyCode::Enter);
        assert_eq!(r.key(KeyCode::Enter), Outcome::Copy("192.0.2.23".into()));
        assert_eq!(r.key(KeyCode::Esc), Outcome::Close);
    }

    #[test]
    fn the_network_hint_names_its_keys() {
        for (lang, want) in [
            (crate::i18n::Lang::Ko, ["거르기", "값", "새로고침"]),
            (crate::i18n::Lang::En, ["filter", "values", "refresh"]),
        ] {
            crate::i18n::with_lang(lang, || {
                let h = hint(120, Tab::Network, None);
                for w in want {
                    assert!(h.contains(w), "{w}: {h}");
                }
                assert!(!h.contains("!/F8"), "{h}");
                assert!(hint(20, Tab::Network, None).width() <= 20);
            });
        }
    }

    // -------------------------------------------------------- connections

    /// A monitor whose connections tab is fed by the sample of the ports
    /// view, and the number of collections asked.
    fn conn_rig(tab: Tab) -> (Rig, Arc<AtomicUsize>) {
        let asked = Arc::new(AtomicUsize::new(0));
        let a = Arc::clone(&asked);
        let mut r = rig(tab);
        let conns = PortsPane::deferred(
            Box::new(move || {
                a.fetch_add(1, Ordering::SeqCst);
                let (tx, rx) = mpsc::channel();
                tx.send(crate::ports_view::tests::conns_sample()).unwrap();
                rx
            }),
            Arc::clone(&r.spy) as Arc<dyn Runner>,
            Platform::Linux,
        );
        r.pane = r.pane.with_conns(conns);
        r.pane.tick();
        (r, asked)
    }

    #[test]
    fn the_system_comes_after_the_overview_and_the_connections_after_the_ports() {
        assert_eq!(
            Tab::ALL,
            [
                Tab::Overview,
                Tab::SystemInfo,
                Tab::Processes,
                Tab::Ports,
                Tab::Connections,
                Tab::Network,
            ]
        );
    }

    #[test]
    fn connections_are_collected_on_entering_their_tab_and_on_r_only() {
        let (mut r, asked) = conn_rig(Tab::Ports);
        let n = || asked.load(Ordering::SeqCst);
        r.feed(snap(true));
        assert_eq!(n(), 0);
        let ports = r.collected();
        r.key(KeyCode::Char(']'));
        assert_eq!((r.pane.tab(), n()), (Tab::Connections, 1));
        r.pane.tick();
        r.feed(snap(true));
        assert_eq!(n(), 1, "the samples do not ask");
        r.key(KeyCode::Char('r'));
        assert_eq!(n(), 2);
        assert_eq!(r.collected(), ports, "`r` here is not the ports'");
        r.pane.tick();
        r.pane.refresh();
        assert_eq!(n(), 3, "after an end request");
        let (_r, asked) = conn_rig(Tab::Connections);
        assert_eq!(asked.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn the_connections_tab_takes_the_keys_of_the_ports_tab() {
        let (mut r, _) = conn_rig(Tab::Connections);
        assert_eq!(
            r.key(KeyCode::F(8)),
            Outcome::Kill {
                pid: 41,
                name: "browser".into(),
                port: None
            }
        );
        assert_eq!(r.key(KeyCode::Enter), Outcome::Cwd(41));
        r.key(KeyCode::Char('/'));
        assert!(r.pane.typing_now());
        r.chars("]agent");
        assert_eq!(
            (r.pane.tab(), r.pane.conns().filter()),
            (Tab::Connections, "]agent")
        );
        r.key(KeyCode::Esc);
        r.key(KeyCode::Char('f'));
        assert!(r.pane.full);
        assert_eq!(r.key(KeyCode::Esc), Outcome::Close);
    }

    #[test]
    fn a_busy_monitor_says_so_from_the_connections_too() {
        let (mut r, _) = conn_rig(Tab::Connections);
        // the fake runner answers nothing: the request only has to be pending
        assert!(r.pane.start_cwd(41, 0));
        for code in [KeyCode::F(8), KeyCode::Enter] {
            assert_eq!(r.key(code), Outcome::Notice(ports_view::busy().into()));
        }
    }

    #[test]
    fn the_connections_draw_at_80_and_60_columns_with_the_tab_in_the_title() {
        for lang in [crate::i18n::Lang::Ko, crate::i18n::Lang::En] {
            crate::i18n::with_lang(lang, || {
                for tab in Tab::ALL {
                    for (w, h) in [(80u16, 24u16), (60, 20), (40, 12)] {
                        let (mut r, _) = conn_rig(tab);
                        r.feed(snap(true));
                        r.pane.tick();
                        let s = draw(&mut r.pane, w, h);
                        let top = s.lines().next().unwrap().to_string();
                        assert!(top.contains(&format!("[{}]", tab.label())), "{w}: {top}");
                    }
                }
                let (mut r, _) = conn_rig(Tab::Connections);
                for (w, h) in [(80, 24), (60, 20)] {
                    let s = draw(&mut r.pane, w, h);
                    println!("{s}");
                    let top = s.lines().next().unwrap();
                    for tab in [Tab::Ports, Tab::Network] {
                        if w == 80 {
                            assert!(top.contains(tab.label()), "{top}");
                        }
                    }
                    assert!(top.contains("· 4"), "{top}");
                    assert!(s.contains("198.51.100.4:443"), "{s}");
                    assert!(s.contains("Esc"), "{s}");
                }
            });
        }
    }

    #[test]
    fn a_windows_server_shows_every_tab_and_is_asked_only_for_the_one_on_screen() {
        use crate::sftp_fake::{FakeFs, Node};
        let cmd = crate::testutil::FakeStreamCmd::new();
        let child = cmd.child();
        let fs = FakeFs::new("/C:/u", &[("/C:/u/a", Node::File(Vec::new()))]);
        let session = crate::testutil::sftp_session_on(cmd.clone(), &fs);
        let mut pane = MonitorPane::open_remote(session, Tab::Processes);
        child.stdout("@@hdir:clock\n5\n@@hdir:ps\n7\t1\t2\t\u{202e}한글\n@@hdir:end\n".as_bytes());
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while pane.snapshot().is_none() {
            assert!(std::time::Instant::now() < deadline, "no sample");
            pane.tick();
            std::thread::sleep(Duration::from_millis(2));
        }
        let shown = draw(&mut pane, 78, 20);
        assert!(
            shown.contains("한글") && !shown.contains('\u{202e}'),
            "{shown}"
        );
        assert!(shown.contains(t("거르기", "filter")), "{shown}");
        let ports = cmd.child();
        ports.stdout(
            "@@hdir:names\n7\tweb\t5\n@@hdir:netstat\n TCP 0.0.0.0:8080 0.0.0.0:0 X 7\n@@hdir:end\n"
                .as_bytes(),
        );
        ports.end(Some(0));
        pane.step_tab(1);
        assert_eq!(pane.tab, Tab::Ports);
        while pane.ports.loading() {
            assert!(std::time::Instant::now() < deadline, "no ports");
            pane.tick();
            std::thread::sleep(Duration::from_millis(2));
        }
        let shown = draw(&mut pane, 78, 20);
        assert!(shown.contains("8080") && shown.contains("web"), "{shown}");

        // the monitor, the ports, and now one more for each tab entered
        use crate::info_windows::tests::{NET_ANSWER, SYS_ANSWER};
        let asked = |n: usize| {
            while cmd.argvs.lock().unwrap().len() < n {
                assert!(std::time::Instant::now() < deadline, "not asked");
                std::thread::sleep(Duration::from_millis(2));
            }
            assert_eq!(cmd.argvs.lock().unwrap().len(), n);
        };
        asked(2);
        let _conns = cmd.child();
        pane.step_tab(1);
        asked(3);
        let left = cmd.child();
        pane.step_tab(1);
        asked(4);
        assert!(pane.tab == Tab::Network && pane.net.loading());
        // left before it answered: what runs on the server ends
        pane.step_tab(1);
        left.wait_killed();
        assert!(pane.tab == Tab::Overview && !pane.net.loading());
        // so does the system's, and coming back asks again
        let left_too = cmd.child();
        pane.step_tab(1);
        asked(5);
        assert!(pane.tab == Tab::SystemInfo && pane.sysinfo.loading());
        pane.step_tab(-1);
        left_too.wait_killed();
        assert!(pane.tab == Tab::Overview && !pane.sysinfo.loading());
        let system = cmd.child();
        pane.step_tab(1);
        asked(6);
        assert!(pane.sysinfo.loading());
        system.stdout(SYS_ANSWER.as_bytes());
        system.end(Some(0));
        let again = cmd.child();
        while pane.sysinfo.loading() {
            assert!(std::time::Instant::now() < deadline, "no system");
            pane.tick();
            std::thread::sleep(Duration::from_millis(2));
        }
        let shown = draw(&mut pane, 78, 40);
        for part in ["SRV-DEMO", "Windows 11 Pro", "NTFS", "2026-12-30 23:41:"] {
            assert!(shown.contains(part), "{part}: {shown}");
        }
        // and back: it is asked again
        pane.step_tab(-2);
        assert_eq!(pane.tab, Tab::Network);
        asked(7);
        again.stdout(NET_ANSWER.as_bytes());
        again.end(Some(0));
        while pane.net.loading() {
            assert!(std::time::Instant::now() < deadline, "no network");
            pane.tick();
            std::thread::sleep(Duration::from_millis(2));
        }
        for (w, h) in [(80, 24), (60, 20), (40, 12)] {
            let shown = draw(&mut pane, w, h);
            assert!(shown.contains("이더넷") && shown.contains("VPN"), "{shown}");
        }
        assert!(draw(&mut pane, 80, 24).contains("192.0.2.23/24"));
        // the window closes while one runs
        let last = cmd.child();
        pane.net.refresh();
        asked(8);
        drop(pane);
        last.wait_killed();
    }

    // ---- system info tab (HDIR-539)

    #[test]
    fn sysinfo_is_collected_on_entering_tab_and_supports_filter_and_quiet_copy() {
        use crate::sysinfo_tab::{DiskStatus, Section, SysInfo, SysInfoMsg, SysInfoRow};
        let asked = Arc::new(AtomicUsize::new(0));
        let asked_c = Arc::clone(&asked);
        let sysinfo = SysInfoPane::new(Box::new(move || {
            asked_c.fetch_add(1, Ordering::SeqCst);
            let (tx, rx) = mpsc::channel();
            let _ = tx.send(SysInfoMsg::Base(Ok(SysInfo {
                rows: vec![
                    SysInfoRow::new(Section::HostOs, "호스트명", "Hostname", "srv-demo"),
                    SysInfoRow::new(Section::Cpu, "모델", "Model", "ExampleCPU"),
                ],
                clock: Some(crate::sysinfo_tab::MachineClock::Here),
                disks: DiskStatus::Ready(Vec::new()),
                notes: Vec::new(),
            })));
            rx
        }));
        let mut r = rig(Tab::Overview);
        r.pane = r.pane.with_sysinfo(sysinfo);
        assert_eq!(
            asked.load(Ordering::SeqCst),
            0,
            "deferred until tab entered"
        );
        r.key(KeyCode::Char(']'));
        assert_eq!(r.pane.tab(), Tab::SystemInfo);
        assert_eq!(asked.load(Ordering::SeqCst), 1);
        r.pane.tick();

        // y returns Outcome::CopyQuiet
        assert_eq!(
            r.key(KeyCode::Char('y')),
            Outcome::CopyQuiet("srv-demo".into())
        );

        // typing `]` in filter stays on SystemInfo tab
        r.key(KeyCode::Char('/'));
        r.chars("]");
        assert_eq!(
            (r.pane.tab(), r.pane.sysinfo().filter()),
            (Tab::SystemInfo, "]")
        );

        // hint fits at narrow width
        assert!(hint(20, Tab::SystemInfo, None).width() <= 20);
        let drawn = draw(&mut r.pane, 80, 16);
        assert!(drawn.contains(&tab_name(Tab::SystemInfo)), "{drawn}");
    }

    // --------------------------------- OS updates and folder sizes

    use crate::folder_sizes::{Folder, Sizes};
    use crate::monitor_extra::{Extra, Updates};
    use crate::os_updates::Found;
    use std::sync::atomic::AtomicBool;

    fn some_sizes(partial: bool) -> Sizes {
        let size = |bytes, count| Folder::Size {
            bytes,
            count,
            partial,
            away: false,
        };
        Sizes {
            trash: size(3 << 29, 340),
            downloads: size(5 << 30, 1203),
        }
    }

    fn counted_extra(partial: bool) -> (Extra, Arc<AtomicUsize>) {
        let calls = Arc::new(AtomicUsize::new(0));
        let c = Arc::clone(&calls);
        let found = Found {
            count: 12,
            security: Some(3),
            index: None,
        };
        let extra = Extra::new(
            Updates::Auto(Arc::new(move |_: &AtomicBool| Ok(found.clone()))),
            Arc::new(move |_: &AtomicBool| {
                c.fetch_add(1, Ordering::SeqCst);
                some_sizes(partial)
            }),
        );
        (extra, calls)
    }

    fn ticked(r: &mut Rig, w: u16, h: u16, want: &str) -> String {
        let mut s = String::new();
        wait_until(want, || {
            r.pane.tick();
            s = draw(&mut r.pane, w, h);
            s.contains(want)
        });
        s
    }

    fn with_extra(extra: Extra) -> Rig {
        let mut r = rig(Tab::Overview);
        r.pane = r.pane.with_extra(extra);
        r.feed(snap(true));
        r
    }

    #[test]
    fn the_overview_shows_updates_and_folder_sizes_in_a_normal_window() {
        let mut r = with_extra(counted_extra(false).0);
        ticked(&mut r, 80, 24, "1,203");
        // (the updates come on a worker of their own)
        let mut s = String::new();
        wait_until("the security count", || {
            r.pane.tick();
            s = draw(&mut r.pane, 80, 24);
            s.contains("(3 security)") || s.contains("보안 3개")
        });
        assert!(s.contains("340"), "{s}");
        assert!(
            s.contains(&size(3 << 29)) && s.contains(&size(5 << 30)),
            "{s}"
        );
        assert!(!s.contains('≥'), "{s}");
        for (w, h) in [(5, 3), (20, 8), (30, 24), (44, 24), (80, 10)] {
            for line in draw(&mut r.pane, w, h).lines() {
                assert!(line.width() <= usize::from(w), "{line}");
            }
        }
        let mut r = with_extra(counted_extra(true).0);
        let s = ticked(&mut r, 80, 24, "1,203");
        assert!(
            s.contains('≥') && (s.contains("partial") || s.contains("일부")),
            "{s}"
        );
    }

    #[test]
    fn checking_offline_and_unknown_show_in_the_overview() {
        let (go, gone) = mpsc::channel::<()>();
        let gone = Mutex::new(gone);
        let slow = Updates::Asked(Arc::new(move |_: &AtomicBool| {
            let _ = gone.lock().unwrap().recv();
            Err("까닭".into())
        }));
        let sizes = |_: &AtomicBool| some_sizes(false);
        let mut r = with_extra(Extra::new(slow, Arc::new(sizes)));
        let s = ticked(&mut r, 80, 24, "1,203");
        assert!(s.contains("u를") || s.contains("press u"), "{s}");
        r.key(KeyCode::Char('u'));
        let s = draw(&mut r.pane, 80, 24);
        assert!(s.contains("확인 중") || s.contains("checking"), "{s}");
        go.send(()).unwrap();
        let s = ticked(&mut r, 80, 24, "까닭");
        assert!(s.contains("알 수 없음") || s.contains("unknown"), "{s}");
        let asked = Updates::Asked(Arc::new(|_: &AtomicBool| Err("x".into())));
        let mut r = with_extra(Extra::new(asked, Arc::new(sizes)).offline(true));
        let s = draw(&mut r.pane, 80, 24);
        assert!(s.contains("오프라인") || s.contains("offline"), "{s}");
        assert!(
            matches!(r.key(KeyCode::Char('u')), Outcome::Notice(w) if w.contains("offline_mode"))
        );
    }

    #[test]
    fn the_overview_keys_u_and_r_and_the_hint() {
        let o = hint(200, Tab::Overview, None);
        assert!(o.contains("u ") && o.contains("r "), "{o}");
        assert!(!hint(200, Tab::Processes, None).contains("u "));
        let (extra, counted) = counted_extra(false);
        let mut r = with_extra(extra);
        ticked(&mut r, 80, 24, "1,203");
        // leaving and coming back does not ask again
        r.key(KeyCode::Char(']'));
        r.key(KeyCode::Char('['));
        assert_eq!(counted.load(Ordering::SeqCst), 1);
        assert_eq!(r.key(KeyCode::Char('u')), Outcome::None);
        assert!(matches!(r.key(KeyCode::Char('r')), Outcome::Notice(_)));
        wait_until("counted again", || counted.load(Ordering::SeqCst) == 2);
    }

    #[test]
    fn nothing_is_asked_before_the_overview_is_shown() {
        let (extra, counted) = counted_extra(false);
        let mut r = rig(Tab::Ports);
        r.pane = r.pane.with_extra(extra);
        r.pane.tick();
        assert_eq!(counted.load(Ordering::SeqCst), 0);
        r.key(KeyCode::Char('['));
        r.key(KeyCode::Char('['));
        r.key(KeyCode::Char('['));
        assert_eq!(r.pane.tab(), Tab::Overview);
        wait_until("counted", || counted.load(Ordering::SeqCst) == 1);
    }
}
