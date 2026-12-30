//! Listening ports: which process holds which port. The commands that ask
//! the system, the parsers of what they print (pure functions, tested on
//! captured output) and the collection that runs on a worker thread.
//!
//! This is the first tab of the system monitor pane (HDIR-187).

use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

use crate::i18n::t;

/// The transport and the address family of a socket.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Proto {
    Tcp,
    Tcp6,
    Udp,
    Udp6,
}

impl Proto {
    pub fn as_str(self) -> &'static str {
        match self {
            Proto::Tcp => "tcp",
            Proto::Tcp6 => "tcp6",
            Proto::Udp => "udp",
            Proto::Udp6 => "udp6",
        }
    }

    fn new(udp: bool, v6: bool) -> Self {
        match (udp, v6) {
            (false, false) => Proto::Tcp,
            (false, true) => Proto::Tcp6,
            (true, false) => Proto::Udp,
            (true, true) => Proto::Udp6,
        }
    }
}

/// One listening socket and the process that holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortRow {
    pub proto: Proto,
    pub addr: String,
    pub port: u16,
    /// `None`: the system did not say (not permitted).
    pub pid: Option<u32>,
    /// Empty when unknown.
    pub name: String,
    pub exe: Option<String>,
    /// The other end of a connection (none: a listening socket).
    pub peer: Option<Peer>,
}

/// Who a connection is with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Peer {
    pub addr: String,
    pub port: u16,
    /// The state, in one spelling ([`state_name`]); empty where there is none.
    pub state: String,
}

/// What a collection found: the rows, and what could not be asked.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Snapshot {
    pub rows: Vec<PortRow>,
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    Mac,
    Linux,
    Windows,
}

impl Platform {
    pub fn current() -> Self {
        if cfg!(windows) {
            Platform::Windows
        } else if cfg!(target_os = "macos") {
            Platform::Mac
        } else {
            Platform::Linux
        }
    }
}

// ---------------------------------------------------------------- commands

fn argv(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|s| (*s).to_string()).collect()
}

/// `lsof` for the listening TCP sockets, in field output.
pub fn lsof_tcp_argv() -> Vec<String> {
    argv(&["lsof", "-nP", "+c0", "-iTCP", "-sTCP:LISTEN", "-FpcnPt"])
}

/// `lsof` for the UDP sockets, in field output.
pub fn lsof_udp_argv() -> Vec<String> {
    argv(&["lsof", "-nP", "+c0", "-iUDP", "-FpcnPt"])
}

pub fn ss_argv() -> Vec<String> {
    argv(&["ss", "-tulpn"])
}

pub fn netstat_argv() -> Vec<String> {
    argv(&["netstat", "-ano"])
}

pub fn tasklist_argv() -> Vec<String> {
    argv(&["tasklist", "/FO", "CSV", "/NH"])
}

/// `ps` for the commands (full paths on macOS) of these processes.
pub fn ps_comm_argv(pids: &[u32]) -> Vec<String> {
    let list = pids
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(",");
    vec![
        "ps".into(),
        "-o".into(),
        "pid=,comm=".into(),
        "-p".into(),
        list,
    ]
}

/// `lsof` for the TCP sockets that are not listening, with their states.
pub fn conns_tcp_argv() -> Vec<String> {
    argv(&["lsof", "-nP", "+c0", "-iTCP", "-sTCP:^LISTEN", "-FpcnPtT"])
}

/// `ss` without `-l`: it leaves out listening and TIME-WAIT sockets itself.
pub fn ss_conns_argv() -> Vec<String> {
    argv(&["ss", "-tunp"])
}

/// `lsof` for the working folder of a process.
pub fn lsof_cwd_argv(pid: u32) -> Vec<String> {
    vec![
        "lsof".into(),
        "-a".into(),
        "-p".into(),
        pid.to_string(),
        "-d".into(),
        "cwd".into(),
        "-Fn".into(),
    ]
}

/// The command that asks a process to end (SIGTERM; `taskkill` without
/// `/F` on Windows).
pub fn kill_argv(platform: Platform, pid: u32) -> Vec<String> {
    match platform {
        Platform::Windows => vec!["taskkill".into(), "/PID".into(), pid.to_string()],
        _ => vec!["kill".into(), "-TERM".into(), pid.to_string()],
    }
}

/// Why this process must not be ended from here (`None`: it may be).
pub fn kill_refusal(pid: u32, own: u32) -> Option<&'static str> {
    if pid == 0 || pid == 1 {
        Some(t(
            "PID 0, 1은 종료할 수 없음",
            "PID 0 and 1 cannot be ended",
        ))
    } else if pid > i32::MAX as u32 {
        // `kill -TERM 4294967295` would be kill(-1): every process we may signal
        Some(t("PID가 올바르지 않음", "That PID is not valid"))
    } else if pid == own {
        Some(t(
            "hdir 자신은 종료할 수 없음",
            "hdir cannot end itself here",
        ))
    } else {
        None
    }
}

// ----------------------------------------------------------------- running

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunError {
    /// The program is not installed.
    Missing,
    Failed(String),
}

/// Runs a command and gives back what it printed.
pub trait Runner: Send + Sync {
    fn run(&self, argv: &[String]) -> Result<String, RunError>;
}

/// The real thing: no shell, so the arguments need no escaping.
pub struct SystemRunner {
    /// A command still running after this long is killed.
    pub timeout: Duration,
}

impl Default for SystemRunner {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(10),
        }
    }
}

impl Runner for SystemRunner {
    fn run(&self, argv: &[String]) -> Result<String, RunError> {
        let Some((program, args)) = argv.split_first() else {
            return Err(RunError::Failed("empty command".into()));
        };
        let mut child = std::process::Command::new(program)
            .args(args)
            .env("LC_ALL", "C")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .map_err(|e| {
                if e.kind() == std::io::ErrorKind::NotFound {
                    RunError::Missing
                } else {
                    RunError::Failed(format!("{program}: {e}"))
                }
            })?;
        // read while it runs: a full pipe must not keep it from ending
        let out_rx = drain(child.stdout.take());
        let err_rx = drain(child.stderr.take());
        let deadline = std::time::Instant::now() + self.timeout;
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) if std::time::Instant::now() >= deadline => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(RunError::Failed(crate::tr!(
                        "{program}: 응답 없음 ({}초)",
                        "{program}: no answer ({}s)",
                        self.timeout.as_secs().max(1)
                    )));
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(5)),
                Err(e) => return Err(RunError::Failed(format!("{program}: {e}"))),
            }
        };
        let grace = Duration::from_secs(2);
        let stdout = decode_output(&out_rx.recv_timeout(grace).unwrap_or_default());
        if status.success() || !stdout.trim().is_empty() {
            return Ok(stdout);
        }
        let err = decode_output(&err_rx.recv_timeout(grace).unwrap_or_default());
        match err.lines().find(|l| !l.trim().is_empty()) {
            // `lsof` exits 1 when nothing matches
            None => Ok(stdout),
            Some(line) => Err(RunError::Failed(format!("{program}: {}", line.trim()))),
        }
    }
}

/// Read a pipe to its end on a thread.
fn drain(pipe: Option<impl std::io::Read + Send + 'static>) -> Receiver<Vec<u8>> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut p) = pipe {
            let _ = p.read_to_end(&mut buf);
        }
        let _ = tx.send(buf);
    });
    rx
}

/// The bytes a command printed as text. Piped, the Windows tools write in
/// the OEM code page (CP949 on Korean Windows), not UTF-8.
#[cfg(windows)]
pub fn decode_output(bytes: &[u8]) -> String {
    use windows_sys::Win32::Globalization::{CP_OEMCP, MultiByteToWideChar};
    let Ok(len) = i32::try_from(bytes.len()) else {
        return String::from_utf8_lossy(bytes).into_owned();
    };
    if len == 0 {
        return String::new();
    }
    // SAFETY: both calls read `len` bytes of `bytes`; the second writes at
    // most `n` units into a buffer of `n` units.
    unsafe {
        let n = MultiByteToWideChar(CP_OEMCP, 0, bytes.as_ptr(), len, std::ptr::null_mut(), 0);
        if n <= 0 {
            return String::from_utf8_lossy(bytes).into_owned();
        }
        let mut wide = vec![0u16; n as usize];
        let m = MultiByteToWideChar(CP_OEMCP, 0, bytes.as_ptr(), len, wide.as_mut_ptr(), n);
        String::from_utf16_lossy(&wide[..m.max(0) as usize])
    }
}

#[cfg(not(windows))]
pub fn decode_output(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

// ----------------------------------------------------------------- parsing

/// `host:port` of a socket address as the tools print it: `*:80`,
/// `127.0.0.1:631`, `[::1]:631`, `[fe80::1]%eth0:546`, `127.0.0.53%lo:53`.
/// A connected socket (`a:1->b:2`) gives its local side; `*:*` gives none.
pub fn parse_endpoint(s: &str) -> Option<(String, u16)> {
    let local = s.split("->").next()?.trim();
    let (host, port) = local.rsplit_once(':')?;
    let port: u16 = port.parse().ok()?;
    let host = match host.strip_prefix('[') {
        Some(rest) => match rest.split_once(']') {
            Some((h, tail)) => format!("{h}{tail}"),
            None => rest.to_string(),
        },
        None => host.to_string(),
    };
    if host.is_empty() {
        return None;
    }
    Some((host, port))
}

fn is_v6(host: &str) -> bool {
    host.contains(':')
}

/// One socket of `lsof -F`: its fields and its process.
#[derive(Default)]
struct LsofSocket {
    t: Option<String>,
    p: Option<String>,
    n: Option<String>,
    /// `TST=` (only with `-FT`).
    state: Option<String>,
}

impl LsofSocket {
    fn proto(&self, addr: &str) -> Proto {
        let udp = self
            .p
            .as_deref()
            .is_some_and(|p| p.eq_ignore_ascii_case("UDP"));
        let v6 = match self.t.as_deref() {
            Some("IPv6") => true,
            Some("IPv4") => false,
            _ => is_v6(addr),
        };
        Proto::new(udp, v6)
    }
}

/// Give `each` the sockets of `lsof -F` output (a process record, then per
/// socket its `f`, `t` `P` `n` and `T` fields).
fn lsof_sockets(out: &str, mut each: impl FnMut(LsofSocket, Option<u32>, &str)) {
    let mut pid = None;
    let mut name = String::new();
    let mut file = LsofSocket::default();
    for line in out.lines() {
        let Some(tag) = line.chars().next() else {
            continue;
        };
        let value = &line[tag.len_utf8()..];
        match tag {
            'p' => {
                each(std::mem::take(&mut file), pid, &name);
                pid = value.trim().parse().ok();
                name.clear();
            }
            'c' => name = value.to_string(),
            'f' => each(std::mem::take(&mut file), pid, &name),
            't' | 'P' | 'n' => {
                let taken = match tag {
                    't' => file.t.is_some(),
                    'P' => file.p.is_some(),
                    _ => file.n.is_some(),
                };
                // a field seen twice: the next socket began
                if taken {
                    each(std::mem::take(&mut file), pid, &name);
                }
                let slot = match tag {
                    't' => &mut file.t,
                    'P' => &mut file.p,
                    _ => &mut file.n,
                };
                *slot = Some(value.to_string());
            }
            'T' => {
                if let Some(state) = value.strip_prefix("ST=") {
                    file.state = Some(state.to_string());
                }
            }
            _ => {}
        }
    }
    each(file, pid, &name);
}

/// The listening rows of `lsof -FpcnPt`.
pub fn parse_lsof_fields(out: &str) -> Vec<PortRow> {
    let mut rows = Vec::new();
    lsof_sockets(out, |f, pid, name| {
        // a connected socket is not a listener (Linux `ss -l` leaves it out too)
        let Some(n) = f.n.as_deref().filter(|n| !n.contains("->")) else {
            return;
        };
        let Some((addr, port)) = parse_endpoint(n) else {
            return;
        };
        rows.push(PortRow {
            proto: f.proto(&addr),
            addr,
            port,
            pid,
            name: name.to_string(),
            exe: None,
            peer: None,
        });
    });
    rows
}

/// The connections of `lsof -F`: the sockets that name a peer (`a:1->b:2`).
pub fn parse_lsof_conns(out: &str) -> Vec<PortRow> {
    let mut rows = Vec::new();
    lsof_sockets(out, |f, pid, name| {
        let Some((local, peer)) = f.n.as_deref().and_then(|n| n.split_once("->")) else {
            return;
        };
        let (Some(local), Some(peer)) = (parse_endpoint(local), parse_endpoint(peer)) else {
            return;
        };
        let state = f.state.as_deref().unwrap_or("");
        rows.extend(conn_row(f.proto(&local.0), local, peer, state, pid, name));
    });
    rows
}

/// A connection, unless it is one that is not listed: listening, or waiting
/// after its end (no process holds it).
pub fn conn_row(
    proto: Proto,
    local: (String, u16),
    peer: (String, u16),
    state: &str,
    pid: Option<u32>,
    name: &str,
) -> Option<PortRow> {
    let state = state_name(state);
    if state == "LISTEN" || state == "TIME_WAIT" {
        return None;
    }
    Some(PortRow {
        proto,
        addr: local.0,
        port: local.1,
        pid,
        name: name.to_string(),
        exe: None,
        peer: Some(Peer {
            addr: peer.0,
            port: peer.1,
            state,
        }),
    })
}

/// The `users:(("name",pid=1,fd=3),("name",pid=2,fd=3))` of `ss -p`.
fn parse_ss_users(s: &str) -> Vec<(String, u32)> {
    let mut out = Vec::new();
    let mut rest = s;
    while let Some(start) = rest.find("(\"") {
        let after = &rest[start + 2..];
        // the name ends at the quote that is followed by `,pid=`
        let Some(end) = after.find("\",pid=") else {
            break;
        };
        let name = &after[..end];
        let digits: String = after[end + 6..]
            .chars()
            .take_while(char::is_ascii_digit)
            .collect();
        if let Ok(pid) = digits.parse() {
            out.push((name.to_string(), pid));
        }
        rest = &after[end + 6..];
    }
    out
}

/// The rows of `ss -tulpn` (its header is no socket).
pub fn parse_ss(out: &str) -> Vec<PortRow> {
    let mut rows = Vec::new();
    ss_sockets(out, |_, row| rows.push(row));
    rows
}

/// The connections of `ss -tunp`.
pub fn parse_ss_conns(out: &str) -> Vec<PortRow> {
    let mut rows = Vec::new();
    ss_sockets(out, |f, row| {
        if let Some(peer) = f.get(5).and_then(|p| parse_endpoint(p)) {
            let local = (row.addr, row.port);
            rows.extend(conn_row(row.proto, local, peer, f[1], row.pid, &row.name));
        }
    });
    rows
}

/// Give `each` the columns of a line of `ss` and its local side, once for
/// each process that holds the socket.
fn ss_sockets(out: &str, mut each: impl FnMut(&[&str], PortRow)) {
    for line in out.lines() {
        let f: Vec<&str> = line.split_whitespace().collect();
        if f.len() < 5 {
            continue;
        }
        let udp = match f[0] {
            "tcp" => false,
            "udp" => true,
            _ => continue,
        };
        let Some((addr, port)) = parse_endpoint(f[4]) else {
            continue;
        };
        let proto = Proto::new(udp, is_v6(&addr));
        let mut users: Vec<(String, Option<u32>)> = line
            .find("users:")
            .map(|i| parse_ss_users(&line[i..]))
            .unwrap_or_default()
            .into_iter()
            .map(|(name, pid)| (name, Some(pid)))
            .collect();
        if users.is_empty() {
            users.push((String::new(), None));
        }
        for (name, pid) in users {
            let row = PortRow {
                proto,
                addr: addr.clone(),
                port,
                pid,
                name,
                exe: None,
                peer: None,
            };
            each(&f, row);
        }
    }
}

/// Whether a peer column of `netstat -ano` says there is no peer.
fn no_peer(s: &str) -> bool {
    matches!(s, "0.0.0.0:0" | "[::]:0" | "*:*")
}

/// `(proto, address, port, pid)` of the listening rows of `netstat -ano`.
pub fn parse_netstat(out: &str) -> Vec<(Proto, String, u16, u32)> {
    let mut rows = Vec::new();
    for line in out.lines() {
        let f: Vec<&str> = line.split_whitespace().collect();
        let (Some(proto), Some(&pid)) = (f.first(), f.last()) else {
            continue;
        };
        // the state is a word of the Windows language (and may have spaces):
        // a TCP socket with no peer is the listening one
        let udp = match proto.to_ascii_uppercase().as_str() {
            "TCP" if f.len() >= 5 && no_peer(f[2]) => false,
            "UDP" if f.len() == 4 => true,
            _ => continue,
        };
        let (Some((addr, port)), Ok(pid)) = (parse_endpoint(f[1]), pid.parse()) else {
            continue;
        };
        rows.push((Proto::new(udp, is_v6(&addr)), addr, port, pid));
    }
    rows
}

/// The TCP connections of `netstat -ano`, without the names of the processes.
pub(crate) fn parse_netstat_conns(out: &str) -> Vec<PortRow> {
    let mut rows = Vec::new();
    for line in out.lines() {
        let f: Vec<&str> = line.split_whitespace().collect();
        if f.len() < 5 || !f[0].eq_ignore_ascii_case("TCP") || no_peer(f[2]) {
            continue;
        }
        // a waiting socket (TIME_WAIT) has PID 0, whatever the language
        // calls its state
        let Some(pid) = f[f.len() - 1].parse::<u32>().ok().filter(|&p| p != 0) else {
            continue;
        };
        let (Some((addr, port)), Some(peer)) = (parse_endpoint(f[1]), parse_endpoint(f[2])) else {
            continue;
        };
        let proto = Proto::new(false, is_v6(&addr));
        let state = f[3..f.len() - 1].join(" ");
        rows.extend(conn_row(proto, (addr, port), peer, &state, Some(pid), ""));
    }
    rows
}

/// pid → image name from `tasklist /FO CSV /NH` (`"name","pid","session",...`).
pub fn parse_tasklist(out: &str) -> HashMap<u32, String> {
    let mut map = HashMap::new();
    for line in out.lines() {
        let fields = csv_fields(line);
        if let (Some(name), Some(Ok(pid))) = (fields.first(), fields.get(1).map(|p| p.parse())) {
            map.insert(pid, name.clone());
        }
    }
    map
}

fn csv_fields(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    let mut chars = line.trim().chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => {
                cur.push('"');
                chars.next();
            }
            '"' => quoted = !quoted,
            ',' if !quoted => out.push(std::mem::take(&mut cur)),
            c => cur.push(c),
        }
    }
    out.push(cur);
    out
}

/// pid → command of `ps -o pid=,comm=`.
pub fn parse_ps_comm(out: &str) -> HashMap<u32, String> {
    out.lines()
        .filter_map(|l| {
            let l = l.trim_start();
            let (pid, comm) = l.split_once(char::is_whitespace)?;
            Some((pid.parse().ok()?, comm.trim().to_string()))
        })
        .collect()
}

/// The folder of `lsof -a -p PID -d cwd -Fn` (`p123`, `fcwd`, `n/path`).
pub fn parse_lsof_cwd(out: &str) -> Option<PathBuf> {
    out.lines()
        .filter_map(|l| l.strip_prefix('n'))
        .find(|p| !p.is_empty())
        .map(PathBuf::from)
}

// -------------------------------------------------------------- collecting

/// Same socket, same process: once. Sorted by port.
pub fn dedupe_sort(rows: Vec<PortRow>) -> Vec<PortRow> {
    let mut seen = BTreeSet::new();
    let mut rows: Vec<PortRow> = rows
        .into_iter()
        .filter(|r| seen.insert((r.proto, r.addr.clone(), r.port, r.pid)))
        .collect();
    rows.sort_by(|a, b| (a.port, a.proto, &a.addr, a.pid).cmp(&(b.port, b.proto, &b.addr, b.pid)));
    rows
}

/// How many connections a list holds: a busy server has far more than
/// anyone reads, and every one is sorted and filtered on the UI thread.
pub const CONNS_CAP: usize = 20_000;

/// The state of a connection in one spelling (`ss` says `ESTAB` and
/// `FIN-WAIT-1`, `lsof` `FIN_WAIT_1`). A word that is not one of theirs
/// (Windows in another language) stays as it is.
pub fn state_name(s: &str) -> String {
    let s = s.trim();
    if !s
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return s.to_string();
    }
    let up = s.to_ascii_uppercase().replace('-', "_");
    match up.as_str() {
        "ESTAB" => "ESTABLISHED".into(),
        "FIN_WAIT1" => "FIN_WAIT_1".into(),
        "FIN_WAIT2" => "FIN_WAIT_2".into(),
        _ => up,
    }
}

/// Whether a peer is this computer itself.
pub fn is_loopback_peer(addr: &str) -> bool {
    use std::net::IpAddr;
    let bare = addr.split('%').next().unwrap_or(addr);
    match bare.parse::<IpAddr>() {
        Ok(IpAddr::V4(a)) => a.is_loopback(),
        Ok(IpAddr::V6(a)) => a.is_loopback() || a.to_ipv4_mapped().is_some_and(|m| m.is_loopback()),
        Err(_) => false,
    }
}

/// The list of connections out of what was parsed: each socket of a process
/// once, the ones that leave this computer first, cut at [`CONNS_CAP`].
pub fn finish_conns(rows: Vec<PortRow>, mut notes: Vec<String>) -> Snapshot {
    let mut seen = std::collections::HashSet::new();
    let mut rows: Vec<PortRow> = rows
        .into_iter()
        .filter(|r| {
            let peer = r.peer.as_ref().map(|p| (p.addr.clone(), p.port));
            seen.insert((r.proto, r.addr.clone(), r.port, peer, r.pid))
        })
        .collect();
    rows.sort_by_cached_key(|r| {
        let (addr, port) = r
            .peer
            .as_ref()
            .map_or((String::new(), 0), |p| (p.addr.clone(), p.port));
        (
            is_loopback_peer(&addr),
            r.name.is_empty(),
            r.name.to_lowercase(),
            addr,
            port,
            r.port,
            r.proto,
            r.addr.clone(),
            r.pid,
        )
    });
    if rows.len() > CONNS_CAP {
        rows.truncate(CONNS_CAP);
        notes.push(crate::tr!(
            "연결이 많아 {CONNS_CAP}개까지만 보임",
            "Too many connections: only the first {CONNS_CAP} are listed"
        ));
    }
    Snapshot { rows, notes }
}

fn lsof_conn_rows(runner: &dyn Runner, notes: &mut Vec<String>) -> Option<Vec<PortRow>> {
    let mut rows = Vec::new();
    for argv in [conns_tcp_argv(), lsof_udp_argv()] {
        match runner.run(&argv) {
            Ok(out) => rows.extend(parse_lsof_conns(&out)),
            Err(RunError::Missing) => return None,
            Err(RunError::Failed(why)) => notes.push(why),
        }
    }
    Some(rows)
}

/// Ask the system who it is connected with. No executables: that column is
/// not shown.
pub fn collect_conns_with(platform: Platform, runner: &dyn Runner) -> Snapshot {
    let mut notes = Vec::new();
    let rows = match platform {
        Platform::Mac => lsof_conn_rows(runner, &mut notes).unwrap_or_else(|| {
            notes.push(t("lsof를 찾을 수 없음", "lsof was not found").into());
            Vec::new()
        }),
        Platform::Linux => match runner.run(&ss_conns_argv()) {
            Ok(out) => parse_ss_conns(&out),
            Err(RunError::Failed(why)) => {
                notes.push(why);
                Vec::new()
            }
            Err(RunError::Missing) => lsof_conn_rows(runner, &mut notes).unwrap_or_else(|| {
                notes.push(t("ss와 lsof를 찾을 수 없음", "neither ss nor lsof was found").into());
                Vec::new()
            }),
        },
        Platform::Windows => windows_conn_rows(runner, &mut notes),
    };
    finish_conns(rows, notes)
}

fn lsof_rows(runner: &dyn Runner, notes: &mut Vec<String>) -> Option<Vec<PortRow>> {
    let mut rows = Vec::new();
    for argv in [lsof_tcp_argv(), lsof_udp_argv()] {
        match runner.run(&argv) {
            Ok(out) => rows.extend(parse_lsof_fields(&out)),
            Err(RunError::Missing) => return None,
            Err(RunError::Failed(why)) => notes.push(why),
        }
    }
    Some(rows)
}

/// Ask the system. `proc_exe` gives the executable of a process where the
/// system exposes it without a command (Linux `/proc`).
pub fn collect_with(
    platform: Platform,
    runner: &dyn Runner,
    proc_exe: &dyn Fn(u32) -> Option<String>,
) -> Snapshot {
    let mut notes = Vec::new();
    let mut rows = match platform {
        Platform::Mac => lsof_rows(runner, &mut notes).unwrap_or_else(|| {
            notes.push(t("lsof를 찾을 수 없음", "lsof was not found").into());
            Vec::new()
        }),
        Platform::Linux => match runner.run(&ss_argv()) {
            Ok(out) => parse_ss(&out),
            Err(RunError::Failed(why)) => {
                notes.push(why);
                Vec::new()
            }
            Err(RunError::Missing) => lsof_rows(runner, &mut notes).unwrap_or_else(|| {
                notes.push(t("ss와 lsof를 찾을 수 없음", "neither ss nor lsof was found").into());
                Vec::new()
            }),
        },
        Platform::Windows => windows_rows(runner, &mut notes),
    };
    if platform != Platform::Windows {
        add_exes(platform, runner, proc_exe, &mut rows);
    }
    Snapshot {
        rows: dedupe_sort(rows),
        notes,
    }
}

fn netstat_output(runner: &dyn Runner, notes: &mut Vec<String>) -> Option<String> {
    match runner.run(&netstat_argv()) {
        Ok(out) => return Some(out),
        Err(RunError::Missing) => {
            notes.push(t("netstat를 찾을 수 없음", "netstat was not found").into());
        }
        Err(RunError::Failed(why)) => notes.push(why),
    }
    None
}

fn task_names(runner: &dyn Runner, notes: &mut Vec<String>) -> HashMap<u32, String> {
    match runner.run(&tasklist_argv()) {
        Ok(out) => return parse_tasklist(&out),
        Err(RunError::Missing) => {
            notes.push(t("tasklist를 찾을 수 없음", "tasklist was not found").into());
        }
        Err(RunError::Failed(why)) => notes.push(why),
    }
    HashMap::new()
}

fn windows_rows(runner: &dyn Runner, notes: &mut Vec<String>) -> Vec<PortRow> {
    let Some(out) = netstat_output(runner, notes) else {
        return Vec::new();
    };
    let listed = parse_netstat(&out);
    let names = task_names(runner, notes);
    listed
        .into_iter()
        .map(|(proto, addr, port, pid)| PortRow {
            proto,
            addr,
            port,
            pid: Some(pid),
            name: names.get(&pid).cloned().unwrap_or_default(),
            exe: None,
            peer: None,
        })
        .collect()
}

fn windows_conn_rows(runner: &dyn Runner, notes: &mut Vec<String>) -> Vec<PortRow> {
    let Some(out) = netstat_output(runner, notes) else {
        return Vec::new();
    };
    let mut rows = parse_netstat_conns(&out);
    let names = task_names(runner, notes);
    for row in &mut rows {
        if let Some(name) = row.pid.and_then(|pid| names.get(&pid)) {
            row.name = name.clone();
        }
    }
    rows
}

/// The executable paths: `/proc` where there is one, else one `ps` call for
/// all the processes.
fn add_exes(
    platform: Platform,
    runner: &dyn Runner,
    proc_exe: &dyn Fn(u32) -> Option<String>,
    rows: &mut [PortRow],
) {
    let pids: BTreeSet<u32> = rows.iter().filter_map(|r| r.pid).collect();
    if pids.is_empty() {
        return;
    }
    let mut exes: HashMap<u32, String> = HashMap::new();
    if platform == Platform::Mac {
        let list: Vec<u32> = pids.iter().copied().collect();
        if let Ok(out) = runner.run(&ps_comm_argv(&list)) {
            exes = parse_ps_comm(&out);
        }
    } else {
        for &pid in &pids {
            if let Some(exe) = proc_exe(pid) {
                exes.insert(pid, exe);
            }
        }
    }
    for row in rows {
        if let Some(pid) = row.pid {
            row.exe = exes.get(&pid).cloned();
        }
    }
}

/// `/proc/PID/exe` (Linux; `None` where it is not readable).
pub fn proc_exe(pid: u32) -> Option<String> {
    std::fs::read_link(format!("/proc/{pid}/exe"))
        .ok()
        .map(|p| p.to_string_lossy().into_owned())
}

/// Collect on a worker thread; the snapshot arrives on the channel.
pub fn spawn_collect() -> Receiver<Snapshot> {
    spawn(|platform, runner| collect_with(platform, runner, &proc_exe))
}

/// [`collect_conns_with`] on a worker thread.
pub fn spawn_collect_conns() -> Receiver<Snapshot> {
    spawn(collect_conns_with)
}

fn spawn(collect: fn(Platform, &dyn Runner) -> Snapshot) -> Receiver<Snapshot> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let platform = Platform::current();
        let mut snap = collect(platform, &SystemRunner::default());
        snap.notes
            .extend(privilege_note(platform, euid()).map(String::from));
        let _ = tx.send(snap);
    });
    rx
}

// ------------------------------------------------------- cwd and ending

/// The working folder of a process, or why it cannot be known.
pub fn cwd_of(platform: Platform, pid: u32, runner: &dyn Runner) -> Result<PathBuf, String> {
    let found = match platform {
        Platform::Windows => {
            return Err(t(
                "Windows에서는 프로세스의 작업 폴더를 알 수 없음",
                "The working folder of a process is not available on Windows",
            )
            .into());
        }
        Platform::Linux => std::fs::read_link(format!("/proc/{pid}/cwd")).map_err(|e| {
            crate::tr!(
                "작업 폴더를 읽을 수 없음: {e}",
                "Cannot read the working folder: {e}"
            )
        })?,
        Platform::Mac => {
            let out = runner.run(&lsof_cwd_argv(pid)).map_err(|e| match e {
                RunError::Missing => t("lsof를 찾을 수 없음", "lsof was not found").to_string(),
                RunError::Failed(why) => why,
            })?;
            parse_lsof_cwd(&out).ok_or_else(|| {
                t(
                    "작업 폴더를 읽을 수 없음 (권한 없음?)",
                    "Cannot read the working folder (not permitted?)",
                )
                .to_string()
            })?
        }
    };
    if found.is_dir() {
        Ok(found)
    } else {
        Err(crate::tr!(
            "폴더가 없음: {}",
            "No such folder: {}",
            found.display()
        ))
    }
}

/// Ask a process to end. The guards come first; an error is the text of
/// the command (`Operation not permitted`).
pub fn kill_process(
    platform: Platform,
    pid: u32,
    own: u32,
    expect: &str,
    runner: &dyn Runner,
) -> Result<(), String> {
    if let Some(why) = kill_refusal(pid, own) {
        return Err(why.into());
    }
    // the listing may be old: the pid may be another process by now
    let out = match runner.run(&current_name_argv(platform, pid)) {
        Ok(out) => out,
        Err(RunError::Missing) => {
            return Err(t(
                "프로세스를 확인할 수 없어 종료하지 않음",
                "Cannot check the process: not ended",
            )
            .into());
        }
        Err(RunError::Failed(why)) => return Err(why),
    };
    match parse_current_name(platform, &out) {
        None => {
            return Err(crate::tr!(
                "PID {pid} 프로세스가 이미 없음",
                "PID {pid} is gone already"
            ));
        }
        Some(now) if !same_process_name(expect, &now) => {
            return Err(crate::tr!(
                "PID {pid}는 이제 다른 프로세스({now})라서 종료하지 않음",
                "PID {pid} is another process now ({now}): not ended"
            ));
        }
        Some(_) => {}
    }
    match runner.run(&kill_argv(platform, pid)) {
        Ok(_) => Ok(()),
        Err(RunError::Missing) => Err(t("종료 명령을 찾을 수 없음", "kill was not found").into()),
        Err(RunError::Failed(why)) => Err(why),
    }
}

/// The command that tells the name of a running process.
pub fn current_name_argv(platform: Platform, pid: u32) -> Vec<String> {
    match platform {
        Platform::Windows => vec![
            "tasklist".into(),
            "/FO".into(),
            "CSV".into(),
            "/NH".into(),
            "/FI".into(),
            format!("PID eq {pid}"),
        ],
        _ => vec![
            "ps".into(),
            "-o".into(),
            "comm=".into(),
            "-p".into(),
            pid.to_string(),
        ],
    }
}

/// The name in the answer of [`current_name_argv`]; `None`: no such process.
pub fn parse_current_name(platform: Platform, out: &str) -> Option<String> {
    if platform == Platform::Windows {
        return parse_tasklist(out).into_values().next();
    }
    out.lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .map(String::from)
}

/// Whether `current` (a command, maybe with its path) is the process the
/// row named. The tools cut long names, so either side may be the other's
/// prefix when it has at least 15 characters.
/// A row with no name cannot be compared.
pub fn same_process_name(row: &str, current: &str) -> bool {
    if row.is_empty() {
        return true;
    }
    let base = |s: &str| {
        s.rsplit(['/', '\\'])
            .next()
            .unwrap_or(s)
            .trim()
            .to_lowercase()
    };
    let (r, c) = (base(row), base(current));
    if r == c {
        return true;
    }
    // either side may be the cut one: the sampler knows the full name, `ps`
    // and `lsof` cut it (15 or 16 characters)
    let (short, long) = if r.chars().count() <= c.chars().count() {
        (&r, &c)
    } else {
        (&c, &r)
    };
    short.chars().count() >= 15 && long.starts_with(short.as_str())
}

/// A note for the user the listing cannot be complete for: macOS `lsof`
/// shows only one's own processes without root.
pub fn privilege_note(platform: Platform, euid: Option<u32>) -> Option<&'static str> {
    (platform == Platform::Mac && euid.is_some_and(|e| e != 0)).then(|| {
        t(
            "root가 아니라서 다른 사용자의 프로세스는 목록에 없음",
            "Not root: other users' processes are not listed",
        )
    })
}

#[cfg(unix)]
fn euid() -> Option<u32> {
    // SAFETY: geteuid has no preconditions and cannot fail.
    Some(unsafe { libc::geteuid() })
}

#[cfg(not(unix))]
fn euid() -> Option<u32> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// A runner that answers from a table and remembers what was asked.
    struct Fake {
        answers: Vec<(Vec<String>, Result<String, RunError>)>,
        asked: Mutex<Vec<Vec<String>>>,
    }

    impl Fake {
        fn new(answers: Vec<(Vec<String>, Result<String, RunError>)>) -> Self {
            Self {
                answers,
                asked: Mutex::new(Vec::new()),
            }
        }
    }

    impl Runner for Fake {
        fn run(&self, argv: &[String]) -> Result<String, RunError> {
            self.asked.lock().unwrap().push(argv.to_vec());
            self.answers
                .iter()
                .find(|(a, _)| a == argv)
                .map_or(Err(RunError::Missing), |(_, r)| r.clone())
        }
    }

    const LSOF_TCP: &str = "p123\ncnode\nPTCP\ntIPv4\nn*:3000\nPTCP\ntIPv6\nn[::1]:3000\n\
p456\ncControlCe\nPTCP\ntIPv4\nn127.0.0.1:7000\nPTCP\ntIPv6\nn*:7000\n\
p789\ncmy app\nPTCP\ntIPv6\nn[fe80:1::1]:631\n";

    const LSOF_UDP: &str = "p77\ncmDNSResponder\ntIPv4\nPUDP\nn*:5353\ntIPv6\nPUDP\nn*:5353\n\
tIPv4\nPUDP\nn*:*\ntIPv4\nPUDP\nn10.0.0.2:5000->1.2.3.4:53\n";

    const SS: &str = "\
udp   UNCONN 0      0       127.0.0.53%lo:53         0.0.0.0:*    users:((\"systemd-resolve\",pid=612,fd=13))
udp   UNCONN 0      0          0.0.0.0:68            0.0.0.0:*
udp   UNCONN 0      0                *:53                  *:*    users:((\"dnsmasq\",pid=900,fd=4))
udp   UNCONN 0      0   [fe80::1]%eth0:546            [::]:*    users:((\"dhclient\",pid=1,fd=5))
tcp   LISTEN 0      128        0.0.0.0:22            0.0.0.0:*    users:((\"sshd\",pid=100,fd=3))
tcp   LISTEN 0      128           [::]:22               [::]:*    users:((\"sshd\",pid=100,fd=4))
tcp   LISTEN 0      511        0.0.0.0:80            0.0.0.0:*    users:((\"nginx\",pid=2001,fd=6),(\"nginx\",pid=2002,fd=6))
tcp   LISTEN 0      5          0.0.0.0:9000          0.0.0.0:*    users:((\"Web Content\",pid=31,fd=7))
";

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

    #[test]
    fn endpoints_in_every_spelling() {
        assert_eq!(parse_endpoint("*:5353"), Some(("*".into(), 5353)));
        assert_eq!(parse_endpoint("0.0.0.0:68"), Some(("0.0.0.0".into(), 68)));
        assert_eq!(parse_endpoint("[::1]:8080"), Some(("::1".into(), 8080)));
        assert_eq!(parse_endpoint("[::]:22"), Some(("::".into(), 22)));
        assert_eq!(
            parse_endpoint("[fe80::1]%eth0:546"),
            Some(("fe80::1%eth0".into(), 546))
        );
        assert_eq!(
            parse_endpoint("127.0.0.53%lo:53"),
            Some(("127.0.0.53%lo".into(), 53))
        );
        assert_eq!(
            parse_endpoint("10.0.0.2:5000->1.2.3.4:53"),
            Some(("10.0.0.2".into(), 5000))
        );
        assert_eq!(parse_endpoint("*:*"), None);
        assert_eq!(parse_endpoint("nonsense"), None);
        assert_eq!(parse_endpoint(":80"), None);
        assert_eq!(parse_endpoint("*:99999"), None);
    }

    #[test]
    fn lsof_field_output_gives_one_row_per_socket() {
        let rows = parse_lsof_fields(LSOF_TCP);
        assert_eq!(
            rows,
            vec![
                row(Proto::Tcp, "*", 3000, Some(123), "node"),
                row(Proto::Tcp6, "::1", 3000, Some(123), "node"),
                row(Proto::Tcp, "127.0.0.1", 7000, Some(456), "ControlCe"),
                row(Proto::Tcp6, "*", 7000, Some(456), "ControlCe"),
                row(Proto::Tcp6, "fe80:1::1", 631, Some(789), "my app"),
            ]
        );
    }

    #[test]
    fn lsof_udp_skips_unbound_and_connected_sockets() {
        // the fields may come in either order
        let rows = parse_lsof_fields(LSOF_UDP);
        assert_eq!(
            rows,
            vec![
                row(Proto::Udp, "*", 5353, Some(77), "mDNSResponder"),
                row(Proto::Udp6, "*", 5353, Some(77), "mDNSResponder"),
            ]
        );
        assert!(parse_lsof_fields("").is_empty());
        assert!(parse_lsof_fields("p1\ncx\n").is_empty());
    }

    #[test]
    fn ss_lines_with_several_users_missing_users_and_interface_suffixes() {
        let rows = parse_ss(SS);
        let find = |port: u16| {
            rows.iter()
                .filter(move |r| r.port == port)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            find(53)[0],
            &row(
                Proto::Udp,
                "127.0.0.53%lo",
                53,
                Some(612),
                "systemd-resolve"
            )
        );
        assert_eq!(find(53)[1], &row(Proto::Udp, "*", 53, Some(900), "dnsmasq"));
        assert_eq!(find(68), vec![&row(Proto::Udp, "0.0.0.0", 68, None, "")]);
        assert_eq!(
            find(546),
            vec![&row(Proto::Udp6, "fe80::1%eth0", 546, Some(1), "dhclient")]
        );
        assert_eq!(find(22)[1].proto, Proto::Tcp6);
        let nginx = find(80);
        assert_eq!(nginx.len(), 2);
        assert_eq!(nginx[0].pid, Some(2001));
        assert_eq!(nginx[1].pid, Some(2002));
        assert_eq!(find(9000)[0].name, "Web Content");
        // a header, an empty line and an unknown netid are not rows
        assert!(
            parse_ss(
                "Netid State Recv-Q Send-Q Local Address:Port Peer\n\nraw UNCONN 0 0 *:1 *:*\n"
            )
            .is_empty()
        );
    }

    const NETSTAT: &str = "
Active Connections

  Proto  Local Address          Foreign Address        State           PID
  TCP    0.0.0.0:135            0.0.0.0:0              LISTENING       1032
  TCP    [::]:445               [::]:0                 LISTENING       4
  TCP    127.0.0.1:50000        127.0.0.1:50001        ESTABLISHED     777
  UDP    0.0.0.0:123            *:*                                    2200
  UDP    [::]:5353              *:*                                    2201
";

    const TASKLIST: &str = "\
\"System Idle Process\",\"0\",\"Services\",\"0\",\"8 K\"
\"svchost.exe\",\"1032\",\"Services\",\"0\",\"12,044 K\"
\"System\",\"4\",\"Services\",\"0\",\"148 K\"
\"한글 앱.exe\",\"2200\",\"Console\",\"1\",\"1 K\"
\"we\"\"ird.exe\",\"2201\",\"Console\",\"1\",\"1 K\"
";

    #[test]
    fn netstat_keeps_listening_tcp_and_udp_rows() {
        assert_eq!(
            parse_netstat(NETSTAT),
            vec![
                (Proto::Tcp, "0.0.0.0".to_string(), 135, 1032),
                (Proto::Tcp6, "::".to_string(), 445, 4),
                (Proto::Udp, "0.0.0.0".to_string(), 123, 2200),
                (Proto::Udp6, "::".to_string(), 5353, 2201),
            ]
        );
    }

    #[test]
    fn tasklist_csv_maps_pid_to_name_with_commas_and_quotes() {
        let m = parse_tasklist(TASKLIST);
        assert_eq!(m[&1032], "svchost.exe");
        assert_eq!(m[&2200], "한글 앱.exe");
        assert_eq!(m[&2201], "we\"ird.exe");
        assert_eq!(m.len(), 5);
    }

    #[test]
    fn ps_and_lsof_cwd_output() {
        let m = parse_ps_comm("  123 /usr/sbin/my daemon\n 45 /bin/zsh\nbad line\n");
        assert_eq!(m[&123], "/usr/sbin/my daemon");
        assert_eq!(m[&45], "/bin/zsh");
        assert_eq!(
            parse_lsof_cwd("p123\nfcwd\nn/Users/x/my project\n"),
            Some(PathBuf::from("/Users/x/my project"))
        );
        assert_eq!(parse_lsof_cwd("p123\n"), None);
    }

    #[test]
    fn commands_are_built_without_a_shell() {
        assert_eq!(
            lsof_tcp_argv(),
            ["lsof", "-nP", "+c0", "-iTCP", "-sTCP:LISTEN", "-FpcnPt"]
        );
        assert_eq!(lsof_udp_argv(), ["lsof", "-nP", "+c0", "-iUDP", "-FpcnPt"]);
        // no `-H`: the ss of Ubuntu 16.04 does not know it and prints nothing
        assert_eq!(ss_argv(), ["ss", "-tulpn"]);
        assert_eq!(netstat_argv(), ["netstat", "-ano"]);
        assert_eq!(tasklist_argv(), ["tasklist", "/FO", "CSV", "/NH"]);
        assert_eq!(
            ps_comm_argv(&[1, 22, 333]),
            ["ps", "-o", "pid=,comm=", "-p", "1,22,333"]
        );
        assert_eq!(
            lsof_cwd_argv(42),
            ["lsof", "-a", "-p", "42", "-d", "cwd", "-Fn"]
        );
        assert_eq!(kill_argv(Platform::Linux, 42), ["kill", "-TERM", "42"]);
        assert_eq!(kill_argv(Platform::Mac, 42), ["kill", "-TERM", "42"]);
        assert_eq!(kill_argv(Platform::Windows, 42), ["taskkill", "/PID", "42"]);
    }

    #[test]
    fn the_guards_refuse_pid_0_1_and_ourselves() {
        assert!(kill_refusal(0, 500).is_some());
        assert!(kill_refusal(1, 500).is_some());
        assert!(kill_refusal(500, 500).is_some());
        assert!(kill_refusal(501, 500).is_none());
        let fake = Fake::new(vec![]);
        assert!(kill_process(Platform::Linux, 1, 500, "x", &fake).is_err());
        assert!(kill_process(Platform::Linux, 500, 500, "x", &fake).is_err());
        assert!(fake.asked.lock().unwrap().is_empty(), "nothing ran");
    }

    #[test]
    fn ending_a_process_runs_the_command_and_reports_its_error() {
        let ps = (
            current_name_argv(Platform::Linux, 77),
            Ok("x\n".to_string()),
        );
        let ok = Fake::new(vec![
            ps.clone(),
            (kill_argv(Platform::Linux, 77), Ok(String::new())),
        ]);
        assert_eq!(kill_process(Platform::Linux, 77, 500, "x", &ok), Ok(()));
        let denied = Fake::new(vec![
            ps,
            (
                kill_argv(Platform::Linux, 77),
                Err(RunError::Failed("kill: 77: Operation not permitted".into())),
            ),
        ]);
        assert_eq!(
            kill_process(Platform::Linux, 77, 500, "x", &denied),
            Err("kill: 77: Operation not permitted".to_string())
        );
        let none = Fake::new(vec![]);
        assert!(kill_process(Platform::Linux, 77, 500, "x", &none).is_err());
    }

    #[test]
    fn rows_are_deduped_and_sorted_by_port() {
        let a = row(Proto::Tcp, "*", 80, Some(1), "a");
        let rows = dedupe_sort(vec![
            row(Proto::Tcp, "*", 9000, Some(2), "b"),
            a.clone(),
            a.clone(),
            row(Proto::Tcp6, "::", 80, Some(1), "a"),
            row(Proto::Tcp, "*", 22, None, ""),
        ]);
        assert_eq!(
            rows.iter().map(|r| (r.port, r.proto)).collect::<Vec<_>>(),
            [
                (22, Proto::Tcp),
                (80, Proto::Tcp),
                (80, Proto::Tcp6),
                (9000, Proto::Tcp)
            ]
        );
    }

    #[test]
    fn mac_collects_tcp_and_udp_and_the_exe_with_one_ps() {
        let fake = Fake::new(vec![
            (lsof_tcp_argv(), Ok(LSOF_TCP.into())),
            (lsof_udp_argv(), Ok(LSOF_UDP.into())),
            (
                ps_comm_argv(&[77, 123, 456, 789]),
                Ok("  77 /usr/sbin/mDNSResponder\n 123 /usr/local/bin/node\n".into()),
            ),
        ]);
        let snap = collect_with(Platform::Mac, &fake, &|_| None);
        assert!(snap.notes.is_empty(), "{:?}", snap.notes);
        assert_eq!(snap.rows.len(), 7, "the connected UDP socket is not listed");
        assert_eq!(snap.rows[0].port, 631);
        let node = snap.rows.iter().find(|r| r.pid == Some(123)).unwrap();
        assert_eq!(node.exe.as_deref(), Some("/usr/local/bin/node"));
        let mine = snap.rows.iter().find(|r| r.pid == Some(456)).unwrap();
        assert_eq!(mine.exe, None);
    }

    #[test]
    fn linux_uses_ss_and_proc_for_the_exe() {
        let fake = Fake::new(vec![(ss_argv(), Ok(SS.into()))]);
        let snap = collect_with(Platform::Linux, &fake, &|pid| {
            (pid == 100).then(|| "/usr/sbin/sshd".to_string())
        });
        assert!(snap.notes.is_empty());
        let ssh = snap.rows.iter().find(|r| r.pid == Some(100)).unwrap();
        assert_eq!(ssh.exe.as_deref(), Some("/usr/sbin/sshd"));
        let nobody = snap.rows.iter().find(|r| r.pid.is_none()).unwrap();
        assert_eq!(nobody.port, 68);
    }

    #[test]
    fn linux_without_ss_falls_back_to_lsof_and_without_both_says_so() {
        let fake = Fake::new(vec![
            (lsof_tcp_argv(), Ok(LSOF_TCP.into())),
            (lsof_udp_argv(), Ok(String::new())),
        ]);
        let snap = collect_with(Platform::Linux, &fake, &|_| None);
        assert_eq!(snap.rows.len(), 5);
        assert!(snap.notes.is_empty());
        let none = Fake::new(vec![]);
        let snap = collect_with(Platform::Linux, &none, &|_| None);
        assert!(snap.rows.is_empty());
        assert_eq!(snap.notes.len(), 1, "a clear message, not a panic");
    }

    #[test]
    fn a_failing_command_becomes_a_note() {
        let fake = Fake::new(vec![
            (lsof_tcp_argv(), Err(RunError::Failed("lsof: boom".into()))),
            (lsof_udp_argv(), Ok(LSOF_UDP.into())),
        ]);
        let snap = collect_with(Platform::Mac, &fake, &|_| None);
        assert_eq!(snap.notes, ["lsof: boom"]);
        assert_eq!(snap.rows.len(), 2);
        let fake = Fake::new(vec![(ss_argv(), Err(RunError::Failed("ss: no".into())))]);
        let snap = collect_with(Platform::Linux, &fake, &|_| None);
        assert_eq!(snap.notes, ["ss: no"]);
    }

    #[test]
    fn windows_joins_netstat_with_tasklist_by_pid() {
        let fake = Fake::new(vec![
            (netstat_argv(), Ok(NETSTAT.into())),
            (tasklist_argv(), Ok(TASKLIST.into())),
        ]);
        let snap = collect_with(Platform::Windows, &fake, &|_| None);
        assert!(snap.notes.is_empty());
        assert_eq!(snap.rows.len(), 4);
        assert_eq!(snap.rows[0].port, 123);
        assert_eq!(snap.rows[0].name, "한글 앱.exe");
        let smb = snap.rows.iter().find(|r| r.port == 445).unwrap();
        assert_eq!((smb.proto, smb.name.as_str()), (Proto::Tcp6, "System"));
        // no tasklist: the rows stay, the names are empty, a note says why
        let fake = Fake::new(vec![(netstat_argv(), Ok(NETSTAT.into()))]);
        let snap = collect_with(Platform::Windows, &fake, &|_| None);
        assert_eq!(snap.rows.len(), 4);
        assert_eq!(snap.notes.len(), 1);
    }

    #[test]
    fn the_working_folder_is_not_known_on_windows() {
        let fake = Fake::new(vec![]);
        assert!(cwd_of(Platform::Windows, 5, &fake).is_err());
        assert!(fake.asked.lock().unwrap().is_empty());
    }

    #[test]
    fn mac_asks_lsof_for_the_working_folder_and_checks_it_is_a_folder() {
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join("it's 한글 dir");
        std::fs::create_dir(&dir).unwrap();
        let ans = format!("p9\nfcwd\nn{}\n", dir.display());
        let fake = Fake::new(vec![(lsof_cwd_argv(9), Ok(ans))]);
        assert_eq!(cwd_of(Platform::Mac, 9, &fake), Ok(dir.clone()));
        let gone = format!("p9\nfcwd\nn{}\n", t.path().join("gone").display());
        let fake = Fake::new(vec![(lsof_cwd_argv(9), Ok(gone))]);
        assert!(cwd_of(Platform::Mac, 9, &fake).is_err());
        let fake = Fake::new(vec![(lsof_cwd_argv(9), Ok("p9\n".into()))]);
        assert!(cwd_of(Platform::Mac, 9, &fake).is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_reads_the_working_folder_from_proc() {
        let here = std::env::current_dir().unwrap();
        let got = cwd_of(Platform::Linux, std::process::id(), &Fake::new(vec![])).unwrap();
        assert!(crate::platform::same_dir(&got, &here));
    }

    #[test]
    fn pids_that_could_mean_a_process_group_are_refused() {
        // `kill -TERM 4294967295` is `kill(-1)`: every process we may signal
        for pid in [i32::MAX as u32 + 1, u32::MAX, 3_000_000_000] {
            assert!(kill_refusal(pid, 500).is_some(), "{pid}");
        }
        assert!(kill_refusal(i32::MAX as u32, 500).is_none());
        let fake = Fake::new(vec![]);
        assert!(kill_process(Platform::Mac, u32::MAX, 500, "x", &fake).is_err());
        assert!(fake.asked.lock().unwrap().is_empty(), "nothing ran");
    }

    #[test]
    fn the_name_of_a_process_is_asked_with_ps_or_tasklist() {
        for p in [Platform::Linux, Platform::Mac] {
            assert_eq!(current_name_argv(p, 42), ["ps", "-o", "comm=", "-p", "42"]);
            assert_eq!(
                parse_current_name(p, "  /usr/bin/node\n"),
                Some("/usr/bin/node".into())
            );
            assert_eq!(parse_current_name(p, ""), None);
            assert_eq!(parse_current_name(p, "\n"), None);
        }
        assert_eq!(
            current_name_argv(Platform::Windows, 42),
            ["tasklist", "/FO", "CSV", "/NH", "/FI", "PID eq 42"]
        );
        let csv = "\"한글 앱.exe\",\"42\",\"Console\",\"1\",\"1 K\"\n";
        assert_eq!(
            parse_current_name(Platform::Windows, csv),
            Some("한글 앱.exe".into())
        );
        assert_eq!(
            parse_current_name(
                Platform::Windows,
                "INFO: No tasks are running which match.\n"
            ),
            None
        );
    }

    #[test]
    fn a_name_matches_when_it_is_the_same_command_cut_or_spelled_with_a_path() {
        assert!(same_process_name("node", "/usr/local/bin/node"));
        assert!(same_process_name("Node", "node"));
        assert!(same_process_name("svchost.exe", "svchost.exe"));
        assert!(same_process_name("Web Content", "/opt/ff/Web Content"));
        // lsof / ss cut the name; the full one starts with it
        assert!(same_process_name(
            "ControlCenter-lon",
            "/System/ControlCenter-long-name"
        ));
        assert!(!same_process_name("node", "nodemon"));
        assert!(!same_process_name("sshd", "bash"));
        // nothing to compare with: the pid is checked to exist only
        assert!(same_process_name("", "bash"));
    }

    #[test]
    fn a_cut_name_matches_its_full_one_from_either_side_when_it_is_long_enough() {
        let full = "Google Chrome Helper (Renderer)";
        let cut15 = &full[..15];
        let cut16 = &full[..16];
        // the row has the full name, ps cut it (Linux comm 15, macOS 16)
        assert!(same_process_name(full, cut15));
        assert!(same_process_name(full, cut16));
        assert!(same_process_name(full, &format!("/Applications/{cut16}")));
        // the row was cut, ps has the full one
        assert!(same_process_name(cut15, full));
        assert!(same_process_name(cut16, &format!("/Applications/{full}")));
        // case does not matter either way
        assert!(same_process_name(&full.to_uppercase(), cut15));
        // 14 characters is too short to be a cut: an exact match is needed
        let cut14 = &full[..14];
        assert!(!same_process_name(full, cut14));
        assert!(!same_process_name(cut14, full));
        assert!(!same_process_name("node", "nodemon"));
        assert!(!same_process_name("nodemon", "node"));
        // a different long name is not a match
        assert!(!same_process_name(full, "Google Chrome Hexper"));
    }

    #[test]
    fn a_reused_pid_is_not_ended_and_the_reason_is_said() {
        let ps = current_name_argv(Platform::Linux, 77);
        let kill = kill_argv(Platform::Linux, 77);
        // the process is another one now
        let other = Fake::new(vec![
            (ps.clone(), Ok("bash\n".into())),
            (kill.clone(), Ok(String::new())),
        ]);
        let err = kill_process(Platform::Linux, 77, 500, "sshd", &other).unwrap_err();
        assert!(!err.is_empty());
        assert!(!other.asked.lock().unwrap().contains(&kill), "no signal");
        // gone
        let gone = Fake::new(vec![
            (ps.clone(), Ok(String::new())),
            (kill.clone(), Ok(String::new())),
        ]);
        assert!(kill_process(Platform::Linux, 77, 500, "sshd", &gone).is_err());
        assert!(!gone.asked.lock().unwrap().contains(&kill));
        // cannot be checked
        let blind = Fake::new(vec![(kill.clone(), Ok(String::new()))]);
        assert!(kill_process(Platform::Linux, 77, 500, "sshd", &blind).is_err());
        assert!(!blind.asked.lock().unwrap().contains(&kill));
        // the same one: the signal goes
        let same = Fake::new(vec![
            (ps, Ok("sshd\n".into())),
            (kill.clone(), Ok(String::new())),
        ]);
        assert_eq!(
            kill_process(Platform::Linux, 77, 500, "sshd", &same),
            Ok(())
        );
        assert!(same.asked.lock().unwrap().contains(&kill));
    }

    #[test]
    fn netstat_does_not_depend_on_the_word_for_listening() {
        let out = "
  Proto  Lokale Adresse         Remoteadresse          Status           PID
  TCP    0.0.0.0:135            0.0.0.0:0              ABHÖREN         1032
  TCP    [::]:445               [::]:0                 À L’ÉCOUTE      4
  TCP    0.0.0.0:3389           *:*                    수신 대기       900
  TCP    127.0.0.1:50000        127.0.0.1:50001        HERGESTELLT     777
  UDP    0.0.0.0:123            *:*                                    2200
";
        assert_eq!(
            parse_netstat(out),
            vec![
                (Proto::Tcp, "0.0.0.0".to_string(), 135, 1032),
                (Proto::Tcp6, "::".to_string(), 445, 4),
                (Proto::Tcp, "0.0.0.0".to_string(), 3389, 900),
                (Proto::Udp, "0.0.0.0".to_string(), 123, 2200),
            ]
        );
    }

    #[test]
    fn macos_without_root_says_other_users_processes_are_not_listed() {
        assert!(privilege_note(Platform::Mac, Some(501)).is_some());
        assert!(privilege_note(Platform::Mac, Some(0)).is_none());
        assert!(privilege_note(Platform::Mac, None).is_none());
        assert!(privilege_note(Platform::Linux, Some(1000)).is_none());
        assert!(privilege_note(Platform::Windows, Some(1000)).is_none());
    }

    #[test]
    fn output_is_decoded_to_text() {
        assert_eq!(decode_output(b""), "");
        assert_eq!(decode_output(b"TCP  0.0.0.0:135"), "TCP  0.0.0.0:135");
    }

    #[cfg(unix)]
    #[test]
    fn a_command_that_never_ends_is_killed_at_the_deadline() {
        let r = SystemRunner {
            timeout: Duration::from_millis(300),
        };
        let start = std::time::Instant::now();
        let err = r.run(&argv(&["sleep", "30"])).unwrap_err();
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "{:?}",
            start.elapsed()
        );
        assert!(matches!(err, RunError::Failed(_)), "{err:?}");
    }

    #[cfg(unix)]
    #[test]
    fn a_command_that_ends_in_time_gives_all_its_output() {
        let r = SystemRunner::default();
        assert_eq!(
            r.run(&argv(&["printf", "한글 it's"])),
            Ok("한글 it's".to_string())
        );
        // more than a pipe holds: the reader must not wait for the exit
        let out = r
            .run(&argv(&["head", "-c", "1000000", "/dev/zero"]))
            .unwrap();
        assert_eq!(out.len(), 1_000_000);
    }

    /// The real tools, against a listener of this test (skipped where the
    /// tool is not installed).
    #[cfg(unix)]
    #[test]
    fn the_real_command_finds_a_listener_of_this_process() {
        let tool = if cfg!(target_os = "macos") {
            "lsof"
        } else {
            "ss"
        };
        if SystemRunner::default().run(&[tool.into(), "-v".into()]) == Err(RunError::Missing) {
            eprintln!("skipped: {tool} is not installed");
            return;
        }
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let snap = collect_with(Platform::current(), &SystemRunner::default(), &proc_exe);
        let me = std::process::id();
        let found = snap
            .rows
            .iter()
            .find(|r| r.port == port && r.proto == Proto::Tcp)
            .unwrap_or_else(|| panic!("port {port} not in {:?} {:?}", snap.rows, snap.notes));
        assert_eq!(found.pid, Some(me));
        assert_eq!(found.addr, "127.0.0.1");
        drop(l);
    }

    // -------------------------------------------------------- connections

    const LSOF_CONNS: &str = "\
p41\ncbrowser\nf5\ntIPv4\nPTCP\nn192.0.2.23:51000->198.51.100.4:443\nTST=ESTABLISHED\nTQR=0\nTQS=0\n\
f6\ntIPv4\nPTCP\nn192.0.2.23:51000->198.51.100.4:443\nTST=ESTABLISHED\nTQR=0\nTQS=0\n\
f7\ntIPv4\nPTCP\nn192.0.2.23:51001->198.51.100.4:443\nTST=CLOSE_WAIT\nTQR=0\nTQS=0\n\
p42\ncagent\nf3\ntIPv6\nPTCP\nn[2001:db8::1]:1024->[2001:db8::2]:443\nTST=ESTABLISHED\nTQR=0\nTQS=0\n\
f4\ntIPv4\nPTCP\nn127.0.0.1:1025->127.0.0.1:5432\nTST=ESTABLISHED\nTQR=0\nTQS=0\n";

    const LSOF_UDP_CONNS: &str = "p77\ncresolver\nf1\ntIPv4\nPUDP\nn*:5353\n\
f2\ntIPv4\nPUDP\nn192.0.2.23:5000->198.51.100.53:53\n";

    const SS_CONNS: &str = "\
tcp ESTAB 0      0         192.0.2.23:51252    198.51.100.4:443     users:((\"curl\",pid=7,fd=5),(\"curl\",pid=7,fd=6))
tcp FIN-WAIT-1 0  0        192.0.2.23:51253    198.51.100.4:443
tcp ESTAB 0      0         [::ffff:127.0.0.1]:80 [::ffff:127.0.0.1]:41000 users:((\"web\",pid=8,fd=5))
udp ESTAB 0      0         192.0.2.23%eth0:68  198.51.100.53:67     users:((\"dhcp\",pid=9,fd=5))
tcp LISTEN 0     128       0.0.0.0:22          0.0.0.0:*
tcp TIME-WAIT 0  0         192.0.2.23:51254    198.51.100.4:443
";

    const NETSTAT_CONNS: &str = "
Active Connections

  Proto  Local Address          Foreign Address        State           PID
  TCP    0.0.0.0:135            0.0.0.0:0              LISTENING       900
  TCP    192.0.2.23:50001       198.51.100.4:443       ESTABLISHED     1234
  TCP    [2001:db8::23%5]:50002 [2001:db8::2]:443      CLOSE_WAIT      1234
  TCP    192.0.2.23:50003       198.51.100.4:80        TIME_WAIT       0
  TCP    192.0.2.23:50004       198.51.100.5:80        WORD WITH SPACE 55
  UDP    0.0.0.0:5353           *:*                                    1234
";

    fn peer(r: &PortRow) -> (u16, String, u16, String) {
        let p = r.peer.as_ref().expect("a peer");
        (r.port, p.addr.clone(), p.port, p.state.clone())
    }

    #[test]
    fn the_connection_commands() {
        assert_eq!(
            conns_tcp_argv(),
            ["lsof", "-nP", "+c0", "-iTCP", "-sTCP:^LISTEN", "-FpcnPtT"]
        );
        assert_eq!(ss_conns_argv(), ["ss", "-tunp"]);
    }

    #[test]
    fn state_names_have_one_spelling() {
        for (from, to) in [
            ("ESTAB", "ESTABLISHED"),
            ("established", "ESTABLISHED"),
            ("FIN-WAIT-1", "FIN_WAIT_1"),
            ("FIN_WAIT1", "FIN_WAIT_1"),
            ("FIN_WAIT2", "FIN_WAIT_2"),
            ("close-wait", "CLOSE_WAIT"),
            ("TIME-WAIT", "TIME_WAIT"),
            ("연결 됨", "연결 됨"),
            ("Some word", "Some word"),
        ] {
            assert_eq!(state_name(from), to, "{from}");
        }
    }

    #[test]
    fn a_loopback_peer_is_told_by_the_address_not_by_its_text() {
        for a in [
            "127.0.0.1",
            "127.9.9.9",
            "::1",
            "::ffff:127.0.0.1",
            "::1%lo0",
        ] {
            assert!(is_loopback_peer(a), "{a}");
        }
        for a in [
            "192.0.2.1",
            "2001:db8::1",
            "::ffff:192.0.2.1",
            "127.example",
            "",
        ] {
            assert!(!is_loopback_peer(a), "{a}");
        }
    }

    #[test]
    fn mac_reads_connections_with_their_states_and_no_ps() {
        let fake = Fake::new(vec![
            (conns_tcp_argv(), Ok(LSOF_CONNS.into())),
            (lsof_udp_argv(), Ok(LSOF_UDP_CONNS.into())),
        ]);
        let snap = collect_conns_with(Platform::Mac, &fake);
        assert!(snap.notes.is_empty(), "{:?}", snap.notes);
        let got: Vec<_> = snap
            .rows
            .iter()
            .map(|r| (r.name.as_str(), peer(r)))
            .collect();
        let e = |s: &str| s.to_string();
        assert_eq!(
            got,
            [
                // outside first: by name, peer address, peer port
                ("agent", (1024, e("2001:db8::2"), 443, e("ESTABLISHED"))),
                ("browser", (51000, e("198.51.100.4"), 443, e("ESTABLISHED"))),
                ("browser", (51001, e("198.51.100.4"), 443, e("CLOSE_WAIT"))),
                ("resolver", (5000, e("198.51.100.53"), 53, e(""))),
                // this computer's own last
                ("agent", (1025, e("127.0.0.1"), 5432, e("ESTABLISHED"))),
            ]
        );
        assert_eq!(snap.rows[0].proto, Proto::Tcp6);
        assert_eq!(snap.rows[3].proto, Proto::Udp);
        assert!(snap.rows.iter().all(|r| r.exe.is_none()));
        assert_eq!(fake.asked.lock().unwrap().len(), 2, "no ps");
    }

    #[test]
    fn linux_reads_connections_from_ss_and_leaves_out_listen_and_time_wait() {
        let fake = Fake::new(vec![(ss_conns_argv(), Ok(SS_CONNS.into()))]);
        let snap = collect_conns_with(Platform::Linux, &fake);
        assert!(snap.notes.is_empty(), "{:?}", snap.notes);
        let got: Vec<_> = snap
            .rows
            .iter()
            .map(|r| (r.name.as_str(), r.pid, r.port))
            .collect();
        assert_eq!(
            got,
            [
                ("curl", Some(7), 51252),
                ("dhcp", Some(9), 68),
                ("", None, 51253),
                ("web", Some(8), 80),
            ]
        );
        assert_eq!(snap.rows[1].addr, "192.0.2.23%eth0");
        assert_eq!(snap.rows[2].peer.as_ref().unwrap().state, "FIN_WAIT_1");
        assert_eq!(snap.rows[3].peer.as_ref().unwrap().addr, "::ffff:127.0.0.1");
    }

    #[test]
    fn the_header_of_ss_is_no_socket() {
        let old = "Netid  State      Recv-Q Send-Q Local Address:Port               Peer Address:Port              \n";
        let new = "Netid State  Recv-Q Send-Q Local Address:Port  Peer Address:Port Process                         \n";
        for head in [old, new] {
            assert_eq!(parse_ss(head), []);
            assert_eq!(parse_ss_conns(head), []);
            assert_eq!(
                parse_ss_conns(&format!("{head}{SS_CONNS}")),
                parse_ss_conns(SS_CONNS)
            );
        }
    }

    #[test]
    fn linux_without_ss_reads_connections_with_lsof_or_says_so() {
        let fake = Fake::new(vec![
            (conns_tcp_argv(), Ok(LSOF_CONNS.into())),
            (lsof_udp_argv(), Ok(String::new())),
        ]);
        assert_eq!(collect_conns_with(Platform::Linux, &fake).rows.len(), 4);
        let none = Fake::new(vec![]);
        for p in [Platform::Linux, Platform::Mac, Platform::Windows] {
            let snap = collect_conns_with(p, &none);
            assert!(snap.rows.is_empty());
            assert_eq!(snap.notes.len(), 1, "{p:?}");
        }
    }

    #[test]
    fn windows_keeps_tcp_with_a_peer_and_leaves_out_pid_0() {
        let fake = Fake::new(vec![
            (netstat_argv(), Ok(NETSTAT_CONNS.into())),
            (
                tasklist_argv(),
                Ok("\"app.exe\",\"1234\",\"x\",\"1\",\"1 K\"\n".into()),
            ),
        ]);
        let snap = collect_conns_with(Platform::Windows, &fake);
        assert!(snap.notes.is_empty(), "{:?}", snap.notes);
        let got: Vec<_> = snap
            .rows
            .iter()
            .map(|r| (r.name.as_str(), peer(r)))
            .collect();
        let e = |s: &str| s.to_string();
        assert_eq!(
            got,
            [
                ("app.exe", (50001, e("198.51.100.4"), 443, e("ESTABLISHED"))),
                ("app.exe", (50002, e("2001:db8::2"), 443, e("CLOSE_WAIT"))),
                ("", (50004, e("198.51.100.5"), 80, e("WORD WITH SPACE"))),
            ]
        );
        assert_eq!(snap.rows[1].addr, "2001:db8::23%5");
    }

    /// Without root most connections of a server have no process: those that
    /// say something come first.
    #[test]
    fn connections_without_a_process_come_after_those_with_one() {
        let one = |name: &str, peer: &str| {
            let pid = (!name.is_empty()).then_some(7);
            let (local, peer) = (("192.0.2.23".into(), 50000), (peer.into(), 443));
            conn_row(Proto::Tcp, local, peer, "ESTAB", pid, name).unwrap()
        };
        let s = finish_conns(
            vec![
                one("", "198.51.100.1"),
                one("a", "127.0.0.1"),
                one("z", "198.51.100.9"),
            ],
            vec![],
        );
        let names: Vec<&str> = s.rows.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["z", "", "a"]);
    }

    #[test]
    fn more_connections_than_the_cap_are_cut_with_a_note() {
        let rows: Vec<PortRow> = (0..CONNS_CAP + 5)
            .map(|i| PortRow {
                pid: Some(i as u32),
                peer: Some(Peer {
                    addr: "198.51.100.4".into(),
                    port: 443,
                    state: "ESTABLISHED".into(),
                }),
                ..row(Proto::Tcp, "192.0.2.23", 1, None, "x")
            })
            .collect();
        let snap = finish_conns(rows.clone(), Vec::new());
        assert_eq!(snap.rows.len(), CONNS_CAP);
        assert_eq!(snap.notes.len(), 1);
        let snap = finish_conns(rows[..CONNS_CAP].to_vec(), Vec::new());
        assert!(snap.notes.is_empty());
    }

    #[test]
    fn the_real_command_finds_a_connection_of_this_process() {
        let tool = if cfg!(target_os = "macos") {
            "lsof"
        } else {
            "ss"
        };
        if SystemRunner::default().run(&[tool.into(), "-v".into()]) == Err(RunError::Missing) {
            eprintln!("skipped: {tool} is not installed");
            return;
        }
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let c = std::net::TcpStream::connect(l.local_addr().unwrap()).unwrap();
        let _accepted = l.accept().unwrap();
        let (port, to) = (
            c.local_addr().unwrap().port(),
            l.local_addr().unwrap().port(),
        );
        let snap = collect_conns_with(Platform::current(), &SystemRunner::default());
        let found = snap
            .rows
            .iter()
            .find(|r| r.port == port && r.peer.as_ref().is_some_and(|p| p.port == to))
            .unwrap_or_else(|| panic!("{port}->{to} not found {:?}", snap.notes));
        assert_eq!(found.pid, Some(std::process::id()));
        assert_eq!(found.peer.as_ref().unwrap().state, "ESTABLISHED");
        assert!(!found.name.is_empty());
    }
}
