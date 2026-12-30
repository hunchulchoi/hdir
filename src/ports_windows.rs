//! Ports, connections and ending a process on a Windows server (HDIR-542),
//! beside its monitor ([`crate::monitor_windows`]): one PowerShell for each
//! look ([`ports_source`], [`conns_source`]) and for each ending
//! ([`WindowsOps`]).
//!
//! Over ssh there is no asking a program to close (its windows are of another
//! session), so ending is a forced end. Before it the process must be the one
//! that was listed (number, name and the time it started, compared while its
//! handle is held) and Windows must say that the computer does not need it.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::i18n::t;
use crate::monitor_remote::{OUTPUT_CAP, sections};
use crate::monitor_windows::encoded;
use crate::ports::{PortRow, Snapshot};
use crate::ports_view::ProcOps;
use crate::session::{CmdOutput, RemoteSession};

const PORTS: &str = include_str!("ports_windows.ps1");
const END: &str = include_str!("end_process_windows.ps1");

/// PowerShell starts and asks for every process.
const LIST_TIMEOUT: Duration = Duration::from_secs(30);
const END_TIMEOUT: Duration = Duration::from_secs(30);

/// A process as a list had it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    pub name: String,
    /// When it started (as Windows counts); `None`: this login may not know.
    pub start: Option<u64>,
}

/// What the newest list says of each process.
#[derive(Debug, Default)]
pub struct List {
    pub procs: HashMap<u32, Listed>,
    /// The PowerShell of hdir on the server, and what started it. Only the
    /// list of the monitor has it; none: not known.
    pub own: Vec<u32>,
}

pub type SharedList = Arc<Mutex<List>>;

fn lock<T>(shared: &Mutex<T>) -> MutexGuard<'_, T> {
    shared.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn keep(shared: &SharedList, list: List) {
    *lock(shared) = list;
}

/// The list of a sample of the monitor. `shown`: its processes are the rows
/// on screen from now on; what is ended is what a row showed.
pub fn keep_sample(shared: &SharedList, list: List, shown: bool) {
    match shown {
        true => keep(shared, list),
        false => lock(shared).own = list.own,
    }
}

/// Runs `script` to its end, or to the line `last` (see
/// [`crate::monitor_remote::collect_to`]). `closed` stops the waiting for it.
fn run(
    session: &Arc<RemoteSession>,
    script: &str,
    closed: &AtomicBool,
    limit: Duration,
    last: &str,
) -> Result<CmdOutput, String> {
    // stopped before it began: no login for nothing
    if closed.load(Ordering::SeqCst) {
        return Err(crate::session::cancelled_msg().into());
    }
    let stream = (session.windows_stream(&encoded(script))).map_err(|e| e.message())?;
    let out = crate::monitor_remote::collect_to(stream, closed, limit, OUTPUT_CAP, 0, last)?;
    match out.code {
        Some(0) => Ok(out),
        Some(255) => Err(crate::session::disconnected_msg().into()),
        code => Err(crate::monitor_windows::not_run(code)),
    }
}

/// [`run`] for a script that only reads and says when it has said all: sshd
/// on Windows ends a session two seconds after its program has.
pub(crate) fn look(
    session: &Arc<RemoteSession>,
    script: &str,
    closed: &AtomicBool,
) -> Result<CmdOutput, String> {
    let begun = Instant::now();
    run(session, script, closed, LIST_TIMEOUT, "@@hdir:end").map_err(|why| {
        // (it says that something may have been done)
        match begun.elapsed() < LIST_TIMEOUT {
            true => why,
            false => crate::session::timeout_msg().into(),
        }
    })
}

// ------------------------------------------------------------------ lists

/// What the script for the ports printed: the text of `netstat` and the
/// processes. An answer that was cut is none.
fn parse_list(out: &[u8]) -> Result<(String, List), String> {
    let text = String::from_utf8_lossy(out);
    let sec = sections(&text);
    if !sec.contains_key("end") {
        return Err(t(
            "서버의 PowerShell이 준 답을 읽을 수 없음",
            "Cannot read what the server's PowerShell answered",
        )
        .into());
    }
    if sec.contains_key("failed-netstat") {
        return Err(t("서버의 netstat가 실패함", "netstat failed on the server").into());
    }
    let mut list = List::default();
    for line in sec.get("names").into_iter().flatten() {
        let mut f = line.trim_end_matches('\r').split('\t');
        if let (Some(Ok(pid)), Some(name)) = (f.next().map(str::parse), f.next()) {
            let start = f.next().and_then(|s| s.parse().ok());
            let name = name.to_string();
            list.procs.insert(pid, Listed { name, start });
        }
    }
    let netstat = sec.get("netstat").map(|l| l.join("\n"));
    Ok((netstat.unwrap_or_default(), list))
}

fn ports_of(netstat: &str, list: &List) -> Snapshot {
    let rows = crate::ports::parse_netstat(netstat).into_iter();
    let rows = rows.map(|(proto, addr, port, pid)| PortRow {
        proto,
        addr,
        port,
        pid: Some(pid),
        name: name_of(list, pid),
        exe: None,
        peer: None,
    });
    Snapshot {
        rows: crate::ports::dedupe_sort(rows.collect()),
        notes: Vec::new(),
    }
}

fn conns_of(netstat: &str, list: &List) -> Snapshot {
    let mut rows = crate::ports::parse_netstat_conns(netstat);
    for row in &mut rows {
        row.name = row.pid.map(|pid| name_of(list, pid)).unwrap_or_default();
    }
    crate::ports::finish_conns(rows, Vec::new())
}

fn name_of(list: &List, pid: u32) -> String {
    (list.procs.get(&pid)).map_or_else(String::new, |p| p.name.clone())
}

type Source = Box<dyn Fn() -> Receiver<Snapshot> + Send>;

/// The collection of the ports tab: a call starts one on a worker. What it
/// says of the processes goes into `list`; `readers` counts the workers.
pub fn ports_source(
    session: &Arc<RemoteSession>,
    closed: Arc<AtomicBool>,
    readers: &Arc<()>,
    list: &SharedList,
) -> Source {
    source(session, closed, readers, list, ports_of)
}

/// The same for the connections.
pub fn conns_source(
    session: &Arc<RemoteSession>,
    closed: Arc<AtomicBool>,
    readers: &Arc<()>,
    list: &SharedList,
) -> Source {
    source(session, closed, readers, list, conns_of)
}

fn source(
    session: &Arc<RemoteSession>,
    closed: Arc<AtomicBool>,
    readers: &Arc<()>,
    list: &SharedList,
    rows: fn(&str, &List) -> Snapshot,
) -> Source {
    let (session, readers, list) = (Arc::clone(session), Arc::clone(readers), Arc::clone(list));
    Box::new(move || {
        let (tx, rx) = std::sync::mpsc::channel();
        let (session, closed, list) =
            (Arc::clone(&session), Arc::clone(&closed), Arc::clone(&list));
        // counted before the thread starts
        let alive = Arc::clone(&readers);
        std::thread::spawn(move || {
            let _alive = alive;
            let got = look(&session, PORTS, &closed);
            let snap = match got.and_then(|out| parse_list(&out.stdout)) {
                Ok((netstat, new)) => {
                    let snap = rows(&netstat, &new);
                    keep(&list, new);
                    snap
                }
                Err(why) => Snapshot {
                    rows: Vec::new(),
                    notes: vec![why],
                },
            };
            let _ = tx.send(snap);
        });
        rx
    })
}

// ----------------------------------------------------------------- ending

/// Windows stops, or logs everybody off, without these; without `sshd` the
/// server cannot be reached. (Windows itself is asked too, where it tells.)
const NEEDED: [&str; 17] = [
    "system",
    "idle",
    "registry",
    "secure system",
    "memory compression",
    "smss",
    "csrss",
    "wininit",
    "winlogon",
    "services",
    "lsass",
    "lsaiso",
    "svchost",
    "fontdrvhost",
    "dwm",
    "userinit",
    "logonui",
];

/// Why the process of the list must not be ended from here. `own`: see
/// [`List::own`].
pub fn refusal(pid: u32, name: &str, list: &List, own: &[u32]) -> Option<String> {
    // (no process here is hdir's own: see `RemoteOps`)
    if let Some(why) = crate::ports::kill_refusal(pid, u32::MAX) {
        return Some(why.into());
    }
    let plain = name.to_lowercase();
    let plain = plain.strip_suffix(".exe").unwrap_or(&plain);
    if pid == 4 || NEEDED.contains(&plain) {
        return Some(needed_msg());
    }
    if plain.starts_with("sshd") || plain == "sftp-server" || own.contains(&pid) {
        return Some(
            t(
                "이 접속이 쓰는 프로세스라 종료하지 않음",
                "This connection uses the process: not ended",
            )
            .into(),
        );
    }
    if own.is_empty() {
        return Some(
            t(
                "이 접속이 쓰는 프로세스가 무엇인지 알 수 없어 종료하지 않음",
                "Not known which processes this connection uses: not ended",
            )
            .into(),
        );
    }
    match list.procs.get(&pid) {
        Some(p) if p.name != name => Some(changed_msg(pid)),
        None => Some(crate::tr!(
            "PID {pid}가 지금 목록에 없어 종료하지 않음",
            "PID {pid} is not in the list now: not ended"
        )),
        Some(Listed { start: None, .. }) => Some(
            t(
                "이 로그인으로는 다룰 수 없는 프로세스라 종료하지 않음",
                "This login may not touch the process: not ended",
            )
            .into(),
        ),
        Some(_) => None,
    }
}

fn needed_msg() -> String {
    t(
        "Windows가 돌아가는 데 필요한 프로세스라 종료하지 않음",
        "Windows needs the process to run: not ended",
    )
    .into()
}

fn changed_msg(pid: u32) -> String {
    crate::tr!(
        "PID {pid}는 이제 다른 프로세스라서 종료하지 않음",
        "PID {pid} is another process now: not ended"
    )
}

fn gone_msg(pid: u32) -> String {
    crate::tr!(
        "PID {pid} 프로세스가 이미 없음",
        "PID {pid} is gone already"
    )
}

/// The script that ends the process. The name is the server's own text: in
/// base64 nothing of it can be read as a part of the script.
fn end_script(pid: u32, name: &str, start: u64) -> String {
    END.replace("{pid}", &pid.to_string())
        .replace("{start}", &start.to_string())
        .replace("{name}", &crate::clipboard::base64(name.as_bytes()))
}

fn ended(pid: u32, out: &[u8]) -> Result<(), String> {
    let text = String::from_utf8_lossy(out);
    let sec = sections(&text);
    let said = |what: &str| sec.contains_key(what);
    if said("ended") {
        Ok(())
    } else if said("gone") {
        Err(gone_msg(pid))
    } else if said("changed") {
        Err(changed_msg(pid))
    } else if said("critical") {
        Err(needed_msg())
    } else if said("denied") {
        Err(crate::tr!(
            "PID {pid}를 종료할 권한이 없음",
            "No permission to end PID {pid}"
        ))
    } else if said("asked") {
        Err(crate::tr!(
            "PID {pid}를 종료하라고 했지만 아직 끝나지 않음",
            "PID {pid} was told to end and has not ended yet"
        ))
    } else {
        // `unknown` among them
        Err(crate::tr!(
            "PID {pid}가 Windows에 필요한지 확인할 수 없어 종료하지 않음",
            "Cannot check whether Windows needs PID {pid}: not ended"
        ))
    }
}

/// Ends a process of the list it was made for.
pub struct WindowsOps {
    session: Arc<RemoteSession>,
    list: SharedList,
    /// The list of the monitor, for [`List::own`].
    monitor: SharedList,
    /// The process the question is about, as the list had it then: a later
    /// list may have another one with its number. Shared by the tabs.
    asked: Arc<Mutex<Option<(u32, Listed)>>>,
}

impl WindowsOps {
    /// `list`: the one of the monitor.
    pub fn new(session: &Arc<RemoteSession>, list: &SharedList) -> Self {
        Self {
            session: Arc::clone(session),
            list: Arc::clone(list),
            monitor: Arc::clone(list),
            asked: Arc::default(),
        }
    }

    /// The same question for the list of another tab.
    pub fn beside(&self, list: &SharedList) -> Self {
        Self {
            session: Arc::clone(&self.session),
            list: Arc::clone(list),
            monitor: Arc::clone(&self.monitor),
            asked: Arc::clone(&self.asked),
        }
    }
}

impl ProcOps for WindowsOps {
    fn refusal(&self, pid: u32, name: &str) -> Option<String> {
        let own = lock(&self.monitor).own.clone();
        let list = lock(&self.list);
        let why = refusal(pid, name, &list, &own);
        *lock(&self.asked) = match why {
            None => list.procs.get(&pid).map(|p| (pid, p.clone())),
            Some(_) => None,
        };
        why
    }

    fn kill(&self, pid: u32, name: &str) -> Result<(), String> {
        let asked = lock(&self.asked).take();
        let Some((
            _,
            Listed {
                start: Some(start), ..
            },
        )) = asked.filter(|(p, listed)| *p == pid && listed.name == name)
        else {
            return Err(changed_msg(pid));
        };
        // an ending must not be cut short by the pane that asked closing
        let never = AtomicBool::new(false);
        let script = end_script(pid, name, start);
        ended(
            pid,
            &run(&self.session, &script, &never, END_TIMEOUT, "")?.stdout,
        )
    }

    fn cwd(&self, _pid: u32) -> Result<PathBuf, String> {
        Err(t(
            "서버의 프로세스라서 작업 폴더로 이동하지 않음",
            "A process of a server: its folder is not opened",
        )
        .into())
    }

    fn forced(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests;
