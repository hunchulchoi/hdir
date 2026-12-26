//! Listening ports and process ending on a server (HDIR-189 part 2, HDIR-187
//! part 2): the one `sh -c` script that lists the sockets with whichever of
//! `ss`, `lsof` and `netstat` the server has ([`ports_cmd`]), the parsers of
//! what it prints ([`parse_ports`]) and the script that ends a process after
//! checking it is still the one listed ([`kill_cmd`]).
//!
//! Building and parsing are pure; [`RemoteOps`] and [`ports_source`] run
//! over the ssh session and block, so they live on workers.

use crate::ports::{PortRow, Proto, Snapshot};
use crate::remote::RemoteOs;

/// The `lsof` calls of a script.
fn lsof_script(tcp: &[String], udp: &[String]) -> String {
    let line = |argv: &[String]| {
        let words: Vec<String> = argv
            .iter()
            // `^` is a pipe to an old sh
            .map(|a| {
                if a.contains('^') {
                    format!("\"{a}\"")
                } else {
                    a.clone()
                }
            })
            .collect();
        words.join(" ")
    };
    format!("{} 2>/dev/null; {} 2>/dev/null; ", line(tcp), line(udp))
}

/// What a script runs of each tool.
struct Tools {
    ss: &'static str,
    netstat: &'static str,
    lsof: String,
}

/// The remote command that lists the listening sockets.
///
/// It is `sh -c '<script>'`; the script tries the tools in the order that
/// suits the server's OS and prints the section of the one that was there
/// (`@@hdir:ss`, `netstat`, `lsof`, `bsdnetstat` or `none`), then `uid`.
pub fn ports_cmd(os: &RemoteOs) -> Vec<u8> {
    let lsof = lsof_script(
        &crate::ports::lsof_tcp_argv(),
        &crate::ports::lsof_udp_argv(),
    );
    script_cmd(
        os,
        Tools {
            ss: "ss -ltnup 2>/dev/null",
            netstat: "netstat -ltnup 2>/dev/null",
            lsof,
        },
    )
}

/// As [`ports_cmd`], for the connections.
pub fn conns_cmd(os: &RemoteOs) -> Vec<u8> {
    let lsof = lsof_script(
        &crate::ports::conns_tcp_argv(),
        &crate::ports::lsof_udp_argv(),
    );
    script_cmd(
        os,
        Tools {
            ss: "ss -tunp 2>/dev/null",
            // `-W`: long IPv6 addresses are cut without it; not every
            // netstat knows it
            netstat: "netstat -W -tunp 2>/dev/null || netstat -tunp 2>/dev/null",
            lsof,
        },
    )
}

fn script_cmd(os: &RemoteOs, tools: Tools) -> Vec<u8> {
    let have = |tool: &str| format!("command -v {tool} >/dev/null 2>&1");
    let ss = format!("if {} ; then echo '@@hdir:ss'; {}; ", have("ss"), tools.ss);
    let netstat = format!(
        "elif {} ; then echo '@@hdir:netstat'; {}; ",
        have("netstat"),
        tools.netstat
    );
    let lsof = |first: bool| {
        format!(
            "{} {} ; then echo '@@hdir:lsof'; {}",
            if first { "if" } else { "elif" },
            have("lsof"),
            tools.lsof
        )
    };
    let bsd_netstat = format!(
        "elif {} ; then echo '@@hdir:bsdnetstat'; netstat -an -p tcp 2>/dev/null; ",
        have("netstat")
    );
    let chain = match os {
        RemoteOs::Linux => format!("{ss}{netstat}{}", lsof(false)),
        RemoteOs::Bsd => format!("{}{bsd_netstat}", lsof(true)),
        RemoteOs::Other(_) => format!("{ss}{}{netstat}", lsof(false)),
    };
    let script = format!(
        "{head}{{ {chain}else echo '@@hdir:none'; fi; echo '@@hdir:uid'; id -u 2>/dev/null; }} | head -c {cap}; true",
        head = crate::monitor_remote::SCRIPT_HEAD,
        cap = crate::monitor_remote::OUTPUT_CAP,
    );
    let mut cmd = b"sh -c ".to_vec();
    cmd.extend(crate::remote::sh_quote(script.as_bytes()));
    cmd
}

/// The parsers of the tools a script may have run.
struct Parsers {
    ss: fn(&str) -> Vec<PortRow>,
    netstat: fn(&str) -> Vec<PortRow>,
    lsof: fn(&str) -> Vec<PortRow>,
    bsd_netstat: fn(&str) -> Vec<PortRow>,
}

/// The rows of the output of [`ports_cmd`], and what it could not say.
pub fn parse_ports(out: &[u8]) -> Snapshot {
    let (rows, notes) = read_sections(
        out,
        Parsers {
            ss: crate::ports::parse_ss,
            netstat: parse_netstat_linux,
            lsof: crate::ports::parse_lsof_fields,
            bsd_netstat: parse_netstat_bsd,
        },
    );
    Snapshot {
        rows: crate::ports::dedupe_sort(rows),
        notes,
    }
}

/// The connections in the output of [`conns_cmd`].
pub fn parse_conns(out: &[u8]) -> Snapshot {
    let (rows, notes) = read_sections(
        out,
        Parsers {
            ss: crate::ports::parse_ss_conns,
            netstat: parse_netstat_linux_conns,
            lsof: crate::ports::parse_lsof_conns,
            bsd_netstat: parse_netstat_bsd_conns,
        },
    );
    crate::ports::finish_conns(rows, notes)
}

fn read_sections(out: &[u8], parse: Parsers) -> (Vec<PortRow>, Vec<String>) {
    use crate::i18n::t;
    let cut = out.len() >= crate::monitor_remote::OUTPUT_CAP;
    // the cap may end in the middle of a line, even of a number
    let whole = match out.iter().rposition(|&b| b == b'\n') {
        Some(end) if cut => &out[..end],
        _ => out,
    };
    let text = String::from_utf8_lossy(whole);
    let mut sec: std::collections::HashMap<&str, String> = std::collections::HashMap::new();
    let mut cur: Option<&str> = None;
    for line in text.lines() {
        if let Some(name) = line.strip_prefix(crate::monitor_remote::SECTION) {
            cur = Some(name.trim());
            sec.entry(name.trim()).or_default();
        } else if let Some(c) = cur {
            let e = sec.entry(c).or_default();
            e.push_str(line);
            e.push('\n');
        }
    }
    let mut notes = Vec::new();
    let rows = if let Some(o) = sec.get("ss") {
        (parse.ss)(o)
    } else if let Some(o) = sec.get("netstat") {
        (parse.netstat)(o)
    } else if let Some(o) = sec.get("lsof") {
        (parse.lsof)(o)
    } else if let Some(o) = sec.get("bsdnetstat") {
        notes.push(
            t(
                "lsof가 없어 프로세스를 알 수 없음",
                "No lsof: the processes are not known",
            )
            .into(),
        );
        (parse.bsd_netstat)(o)
    } else if sec.contains_key("none") {
        notes.push(
            t(
                "ss, netstat, lsof를 찾을 수 없음",
                "none of ss, netstat and lsof was found",
            )
            .into(),
        );
        Vec::new()
    } else {
        let first = text.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
        notes.push(if first.is_empty() {
            t("서버가 빈 응답을 보냄", "The server sent nothing").to_string()
        } else {
            first.trim().to_string()
        });
        Vec::new()
    };
    let uid: Option<u32> = sec.get("uid").and_then(|u| u.trim().parse().ok());
    if uid.is_some_and(|u| u != 0) && sec.keys().any(|k| matches!(*k, "ss" | "netstat" | "lsof")) {
        notes.push(
            t(
                "root가 아니라서 다른 사용자의 프로세스는 목록에 없음",
                "Not root: other users' processes are not listed",
            )
            .into(),
        );
    }
    if cut {
        notes.push(crate::monitor_remote::cut_note());
    }
    (rows, notes)
}

fn row(proto: Proto, addr: String, port: u16, pid: Option<u32>, name: String) -> PortRow {
    PortRow {
        proto,
        addr,
        port,
        pid,
        name,
        exe: None,
        peer: None,
    }
}

/// Linux `netstat -tunp`.
fn parse_netstat_linux_conns(out: &str) -> Vec<PortRow> {
    let mut rows = Vec::new();
    for line in out.lines() {
        let f: Vec<&str> = line.split_whitespace().collect();
        if f.len() < 5 {
            continue;
        }
        let (udp, v6) = match f[0] {
            "tcp" => (false, false),
            "tcp6" => (false, true),
            "udp" => (true, false),
            "udp6" => (true, true),
            _ => continue,
        };
        let (Some(local), Some(peer)) = (
            crate::ports::parse_endpoint(f[3]),
            crate::ports::parse_endpoint(f[4]),
        ) else {
            continue;
        };
        // a UDP socket may have no state: the program is then the next word
        let state = f
            .get(5)
            .filter(|s| !s.contains('/') && **s != "-")
            .copied()
            .unwrap_or("");
        let at = if state.is_empty() { 5 } else { 6 };
        let prog = f[at.min(f.len())..].join(" ");
        let (pid, name) = match prog.split_once('/') {
            // `812/sshd: user [pr`: the title of the process, whose name
            // is what comes before the colon
            Some((p, n)) => match p.parse::<u32>() {
                Ok(p) => (Some(p), n.split(": ").next().unwrap_or(n)),
                Err(_) => (None, ""),
            },
            None => (None, ""),
        };
        let name = name.trim().trim_end_matches(':');
        let proto = match (udp, v6) {
            (false, false) => Proto::Tcp,
            (false, true) => Proto::Tcp6,
            (true, false) => Proto::Udp,
            (true, true) => Proto::Udp6,
        };
        rows.extend(crate::ports::conn_row(proto, local, peer, state, pid, name));
    }
    rows
}

/// macOS / BSD `netstat -an -p tcp`, the connections (no process).
fn parse_netstat_bsd_conns(out: &str) -> Vec<PortRow> {
    // the port comes after the last dot; `*.*` is no end
    let end = |s: &str| {
        let (host, port) = s.rsplit_once('.')?;
        Some((host.to_string(), port.parse::<u16>().ok()?))
    };
    let mut rows = Vec::new();
    for line in out.lines() {
        let f: Vec<&str> = line.split_whitespace().collect();
        if f.len() < 6 || !f[0].starts_with("tcp") {
            continue;
        }
        let (Some(local), Some(peer)) = (end(f[3]), end(f[4])) else {
            continue;
        };
        let proto = if f[0].ends_with('6') {
            Proto::Tcp6
        } else {
            Proto::Tcp
        };
        rows.extend(crate::ports::conn_row(proto, local, peer, f[5], None, ""));
    }
    rows
}

/// Linux `netstat -ltnup`.
pub fn parse_netstat_linux(out: &str) -> Vec<PortRow> {
    let mut rows = Vec::new();
    for line in out.lines() {
        let f: Vec<&str> = line.split_whitespace().collect();
        if f.len() < 5 {
            continue;
        }
        let (udp, v6) = match f[0] {
            "tcp" => (false, false),
            "tcp6" => (false, true),
            "udp" => (true, false),
            "udp6" => (true, true),
            _ => continue,
        };
        let tail = if udp {
            // no state column for an unconnected socket
            if f.get(5)
                .is_some_and(|s| s.chars().all(|c| c.is_ascii_uppercase()))
            {
                continue;
            }
            &f[5.min(f.len())..]
        } else {
            if f.get(5) != Some(&"LISTEN") {
                continue;
            }
            &f[6.min(f.len())..]
        };
        let Some((addr, port)) = crate::ports::parse_endpoint(f[3]) else {
            continue;
        };
        let prog = tail.join(" ");
        let (pid, name) = match prog.split_once('/') {
            Some((p, n)) => match p.parse::<u32>() {
                Ok(p) => (Some(p), n.trim().to_string()),
                Err(_) => (None, String::new()),
            },
            None => (None, String::new()),
        };
        let proto = match (udp, v6) {
            (false, false) => Proto::Tcp,
            (false, true) => Proto::Tcp6,
            (true, false) => Proto::Udp,
            (true, true) => Proto::Udp6,
        };
        rows.push(row(proto, addr, port, pid, name));
    }
    rows
}

/// macOS / BSD `netstat -an -p tcp` (no process).
pub fn parse_netstat_bsd(out: &str) -> Vec<PortRow> {
    let mut rows = Vec::new();
    for line in out.lines() {
        let f: Vec<&str> = line.split_whitespace().collect();
        if f.len() < 6 || !f[0].starts_with("tcp") || f.last() != Some(&"LISTEN") {
            continue;
        }
        let Some((host, port)) = f[3].rsplit_once('.') else {
            continue;
        };
        let Ok(port) = port.parse::<u16>() else {
            continue;
        };
        let proto = if f[0].ends_with('6') {
            Proto::Tcp6
        } else {
            Proto::Tcp
        };
        rows.push(row(proto, host.to_string(), port, None, String::new()));
    }
    rows
}

/// Exit code of [`kill_cmd`]: the process is gone.
pub const KILL_GONE: i32 = 93;
/// Exit code of [`kill_cmd`]: the pid is another process now (its name is
/// on stdout).
pub const KILL_CHANGED: i32 = 94;

/// Exit code of [`kill_cmd`]: the process exists but its name cannot be
/// read (no `ps`, a `ps` without `-p`), so it is not ended.
pub const KILL_UNVERIFIED: i32 = 95;

/// The remote command that ends `pid` if its name is still `name`.
///
/// One `sh -c` script, so the check and the signal are not an ssh round
/// trip apart: the name `ps` gives now (or its last path part) must equal
/// `name`, else exit [`KILL_CHANGED`] with the name on stdout, or
/// [`KILL_GONE`] when there is none. The pid is a number; the name is
/// quoted.
pub fn kill_cmd(pid: u32, name: &str) -> Vec<u8> {
    let q = String::from_utf8_lossy(&crate::remote::sh_quote(name.as_bytes())).into_owned();
    // the name: `ps`, else `/proc/<pid>/comm` (a server without `ps`, or a
    // BusyBox `ps` without `-p`). Nothing read: where `/proc/<pid>` is there
    // or there is no `ps` to ask, the process cannot be checked and is not
    // ended; otherwise it is gone. dash's `kill` takes no `--`: the pid is a
    // number, so it cannot look like an option.
    let script = format!(
        "{head}n=; h=0; \
if command -v ps >/dev/null 2>&1; then h=1; \
n=$(ps -o comm= -p {pid} 2>/dev/null | awk 'NR==1{{sub(/^ +/,\"\");sub(/ +$/,\"\");print}}'); fi; \
if [ -z \"$n\" ] && [ -r /proc/{pid}/comm ]; then n=$(head -n 1 /proc/{pid}/comm 2>/dev/null); fi; \
if [ -z \"$n\" ]; then \
if [ -d /proc/{pid} ]; then exit {KILL_UNVERIFIED}; fi; \
if [ \"$h\" = 0 ]; then e=$(kill -0 {pid} 2>&1) && exit {KILL_UNVERIFIED}; \
case \"$e\" in *[Pp][Ee][Rr][Mm][Ii][Tt]*) exit {KILL_UNVERIFIED};; esac; fi; \
exit {KILL_GONE}; fi; \
b=${{n##*/}}; \
if [ \"$n\" != {q} ] && [ \"$b\" != {q} ]; then printf '%s' \"$n\"; exit {KILL_CHANGED}; fi; \
kill -TERM {pid}",
        head = crate::monitor_remote::SCRIPT_HEAD,
    );
    let mut cmd = b"sh -c ".to_vec();
    cmd.extend(crate::remote::sh_quote(script.as_bytes()));
    cmd
}

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::Receiver;
use std::time::Duration;

use crate::ports_view::ProcOps;
use crate::session::RemoteSession;

/// How long ending a process may take.
pub const KILL_TIMEOUT: Duration = Duration::from_secs(15);

/// Ends processes of a server over its session.
pub struct RemoteOps {
    session: Arc<RemoteSession>,
}

impl RemoteOps {
    pub fn new(session: Arc<RemoteSession>) -> Self {
        Self { session }
    }
}

impl ProcOps for RemoteOps {
    fn kill(&self, pid: u32, name: &str) -> Result<(), String> {
        // the same guards as for this computer. `u32::MAX` turns the own-pid
        // check off: a pid on a server is never ours, even when the host is
        // this machine (an ssh to localhost), where hdir's own pid could be
        // listed and ended; the name check is the only guard there.
        if let Some(why) = crate::ports::kill_refusal(pid, u32::MAX) {
            return Err(why.into());
        }
        // an ending must not be cut short by the pane that asked closing
        let never = AtomicBool::new(false);
        let out = crate::monitor_remote::run_bounded(
            &self.session,
            &kill_cmd(pid, name),
            &never,
            KILL_TIMEOUT,
        )?;
        match out.code {
            Some(0) => Ok(()),
            Some(KILL_GONE) => Err(crate::tr!(
                "PID {pid} 프로세스가 이미 없음",
                "PID {pid} is gone already"
            )),
            Some(KILL_UNVERIFIED) => Err(crate::tr!(
                "PID {pid}의 이름을 확인할 수 없어 종료하지 않음",
                "Cannot check what PID {pid} is: not ended"
            )),
            Some(KILL_CHANGED) => {
                let now = String::from_utf8_lossy(&out.stdout).trim().to_string();
                Err(crate::tr!(
                    "PID {pid}는 이제 다른 프로세스({now})라서 종료하지 않음",
                    "PID {pid} is another process now ({now}): not ended"
                ))
            }
            _ => Err(crate::monitor_remote::failure_text(&out)),
        }
    }

    fn cwd(&self, _pid: u32) -> Result<PathBuf, String> {
        Err(crate::i18n::t(
            "서버의 프로세스라서 작업 폴더로 이동하지 않음",
            "A process of a server: its folder is not opened",
        )
        .into())
    }
}

/// The collection of the ports tab: one call starts one run of
/// [`ports_cmd`] on a worker; the snapshot arrives on the channel.
pub fn ports_source(
    session: Arc<RemoteSession>,
    closed: Arc<AtomicBool>,
) -> Box<dyn Fn() -> Receiver<Snapshot> + Send> {
    ports_source_counted(session, closed, &Arc::default())
}

/// As [`ports_source`], `readers` counting the workers still alive.
pub fn ports_source_counted(
    session: Arc<RemoteSession>,
    closed: Arc<AtomicBool>,
    readers: &Arc<()>,
) -> Box<dyn Fn() -> Receiver<Snapshot> + Send> {
    source(session, closed, readers, ports_cmd, parse_ports)
}

/// The collection of the connections tab, as [`ports_source_counted`].
pub fn conns_source_counted(
    session: Arc<RemoteSession>,
    closed: Arc<AtomicBool>,
    readers: &Arc<()>,
) -> Box<dyn Fn() -> Receiver<Snapshot> + Send> {
    source(session, closed, readers, conns_cmd, parse_conns)
}

fn source(
    session: Arc<RemoteSession>,
    closed: Arc<AtomicBool>,
    readers: &Arc<()>,
    command: fn(&RemoteOs) -> Vec<u8>,
    parse: fn(&[u8]) -> Snapshot,
) -> Box<dyn Fn() -> Receiver<Snapshot> + Send> {
    let readers = Arc::clone(readers);
    Box::new(move || {
        let (tx, rx) = std::sync::mpsc::channel();
        let (session, closed) = (Arc::clone(&session), Arc::clone(&closed));
        // counted before the thread starts
        let alive = Arc::clone(&readers);
        std::thread::spawn(move || {
            let _alive = alive;
            let cmd = command(&session.os);
            let snap = match crate::monitor_remote::run_bounded(
                &session,
                &cmd,
                &closed,
                crate::monitor_remote::SAMPLE_TIMEOUT,
            ) {
                Ok(out) if out.code == Some(0) => parse(&out.stdout),
                Ok(out) => Snapshot {
                    rows: Vec::new(),
                    notes: vec![crate::monitor_remote::failure_text(&out)],
                },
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

#[cfg(test)]
mod tests {
    use super::*;

    fn text(os: &RemoteOs) -> String {
        String::from_utf8(ports_cmd(os)).unwrap()
    }

    #[test]
    fn the_ports_command_is_one_sh_c_that_tries_ss_then_netstat_on_linux() {
        let c = text(&RemoteOs::Linux);
        assert!(c.starts_with("sh -c '"), "{c}");
        let ss = c.find("ss -ltnup").expect("ss");
        let ns = c.find("netstat -ltnup").expect("netstat");
        assert!(ss < ns, "ss first: {c}");
        assert!(c.contains("command -v ss"), "{c}");
        assert!(c.contains("@@hdir:none"), "says when nothing is there: {c}");
        assert!(c.contains("id -u"), "{c}");
        // ss and lsof are in /usr/sbin, often not in a user's PATH
        assert!(c.contains("PATH=/usr/sbin:/sbin"), "{c}");
        assert!(c.find("PATH=").unwrap() < c.find("command -v ss").unwrap());
        assert!(c.contains("head -c 4194304"), "the output is capped: {c}");
    }

    #[test]
    fn a_bsd_asks_lsof_then_netstat() {
        let c = text(&RemoteOs::Bsd);
        let l = c.find("lsof -nP").expect("lsof");
        let n = c.find("netstat -an -p tcp").expect("netstat");
        assert!(l < n, "{c}");
        assert!(
            c.contains("-iTCP -sTCP:LISTEN") && c.contains("-iUDP"),
            "{c}"
        );
    }

    const SS: &str = "\
@@hdir:ss
udp   UNCONN 0      0           127.0.0.54:53        0.0.0.0:*    users:((\"systemd-resolve\",pid=612,fd=16))
tcp   LISTEN 0      4096     127.0.0.53%lo:53        0.0.0.0:*    users:((\"systemd-resolve\",pid=612,fd=15))
tcp   LISTEN 0      128            0.0.0.0:22        0.0.0.0:*    users:((\"sshd\",pid=1021,fd=3))
tcp   LISTEN 0      128               [::]:22           [::]:*    users:((\"sshd\",pid=1021,fd=4))
tcp   LISTEN 0      511                  *:8080              *:*
@@hdir:uid
1000
";

    #[test]
    fn ss_output_is_parsed_with_the_local_parser() {
        let s = parse_ports(SS.as_bytes());
        let ports: Vec<(u16, Option<u32>)> = s.rows.iter().map(|r| (r.port, r.pid)).collect();
        assert!(ports.contains(&(22, Some(1021))), "{ports:?}");
        assert!(ports.contains(&(8080, None)), "{ports:?}");
        assert!(s.rows.iter().any(|r| r.proto == Proto::Udp && r.port == 53));
        assert!(
            s.rows
                .iter()
                .any(|r| r.proto == Proto::Tcp6 && r.port == 22)
        );
        // not root: other users' processes have no name
        assert!(!s.notes.is_empty(), "{:?}", s.notes);
    }

    #[test]
    fn root_gets_no_privilege_note() {
        let out = SS.replace("1000\n", "0\n");
        assert!(parse_ports(out.as_bytes()).notes.is_empty());
    }

    const NETSTAT: &str = "\
@@hdir:netstat
Active Internet connections (only servers)
Proto Recv-Q Send-Q Local Address           Foreign Address         State       PID/Program name
tcp        0      0 0.0.0.0:22              0.0.0.0:*               LISTEN      1024/sshd
tcp6       0      0 :::22                   :::*                    LISTEN      1024/sshd
tcp        0      0 127.0.0.1:631           0.0.0.0:*               LISTEN      -
tcp        0      0 0.0.0.0:9000            0.0.0.0:*               LISTEN      77/Web Content
udp        0      0 127.0.0.1:323           0.0.0.0:*                           712/chronyd
udp6       0      0 ::1:323                 :::*                                712/chronyd
@@hdir:uid
0
";

    #[test]
    fn rocky_netstat_rows_have_protocols_pids_and_names_with_spaces() {
        let rows = parse_ports(NETSTAT.as_bytes()).rows;
        assert_eq!(rows.len(), 6, "{rows:?}");
        let by = |port: u16, proto| rows.iter().find(|r| r.port == port && r.proto == proto);
        let ssh = by(22, Proto::Tcp6).unwrap();
        assert_eq!((ssh.pid, ssh.name.as_str()), (Some(1024), "sshd"));
        assert_eq!(ssh.addr, "::");
        assert_eq!(by(631, Proto::Tcp).unwrap().pid, None);
        assert_eq!(by(9000, Proto::Tcp).unwrap().name, "Web Content");
        let chrony = by(323, Proto::Udp6).unwrap();
        assert_eq!((chrony.pid, chrony.addr.as_str()), (Some(712), "::1"));
    }

    const LSOF: &str = "\
@@hdir:lsof
p191
caside-daemon
f14
tIPv4
PTCP
n127.0.0.1:21420
p644
crapportd
f11
tIPv6
PUDP
n*:5353
@@hdir:uid
501
";

    #[test]
    fn lsof_field_output_is_parsed_and_non_root_is_noted() {
        let s = parse_ports(LSOF.as_bytes());
        assert_eq!(s.rows.len(), 2);
        assert_eq!(s.rows[0].port, 5353);
        assert_eq!(s.rows[0].proto, Proto::Udp6);
        assert_eq!(s.rows[1].name, "aside-daemon");
        assert!(!s.notes.is_empty());
    }

    #[test]
    fn bsd_netstat_has_dots_before_the_port_and_no_process() {
        let out = "\
Active Internet connections (including servers)
Proto Recv-Q Send-Q  Local Address          Foreign Address        (state)
tcp4       0      0  *.6768                 *.*                    LISTEN
tcp4       0      0  127.0.0.1.56785        *.*                    LISTEN
tcp6       0      0  *.56623                *.*                    LISTEN
tcp6       0      0  fe80::1%lo0.123        *.*                    LISTEN
tcp4       0      0  10.0.0.2.22            10.0.0.9.5555          ESTABLISHED
";
        let rows = parse_netstat_bsd(out);
        assert_eq!(rows.len(), 4, "{rows:?}");
        assert_eq!((rows[0].port, rows[0].addr.as_str()), (6768, "*"));
        assert_eq!(rows[1].addr, "127.0.0.1");
        assert_eq!(rows[2].proto, Proto::Tcp6);
        assert_eq!((rows[3].port, rows[3].addr.as_str()), (123, "fe80::1%lo0"));
        assert!(rows.iter().all(|r| r.pid.is_none()));
    }

    #[test]
    fn nothing_installed_is_a_note_not_a_failure() {
        let s = parse_ports(b"@@hdir:none\n@@hdir:uid\n0\n");
        assert!(s.rows.is_empty());
        assert_eq!(s.notes.len(), 1, "{:?}", s.notes);
    }

    #[test]
    fn ports_output_cut_at_the_cap_says_so() {
        let mut out = SS.as_bytes().to_vec();
        assert!(parse_ports(&out).notes.iter().all(|n| !n.contains("4 MiB")));
        out.resize(crate::monitor_remote::OUTPUT_CAP, b'\n');
        let s = parse_ports(&out);
        assert!(s.notes.iter().any(|n| n.contains("4 MiB")), "{:?}", s.notes);
        assert!(!s.rows.is_empty(), "what came is still listed");
    }

    #[test]
    fn output_without_sections_is_a_note_with_the_first_line() {
        let s = parse_ports(b"sh: boom\n");
        assert!(s.notes.iter().any(|n| n.contains("boom")), "{:?}", s.notes);
    }

    #[test]
    fn the_kill_script_checks_the_name_then_sends_term_to_the_numeric_pid() {
        let c = String::from_utf8(kill_cmd(4242, "Web Content")).unwrap();
        assert!(c.starts_with("sh -c '"), "{c}");
        assert!(c.contains("ps -o comm= -p 4242"), "{c}");
        // dash's kill takes no `--`; the pid is a number anyway
        assert!(
            c.contains("kill -TERM 4242") && !c.contains("kill -TERM --"),
            "{c}"
        );
        assert!(
            c.contains("command -v ps") && c.contains("/proc/4242"),
            "{c}"
        );
        assert!(c.contains(&format!("exit {KILL_UNVERIFIED}")), "{c}");
        assert!(c.contains("PATH=/usr/sbin:/sbin"), "{c}");
        assert!(c.find("ps -o comm=").unwrap() < c.find("kill -TERM").unwrap());
        assert!(c.contains(&format!("exit {KILL_GONE}")));
        assert!(c.contains(&format!("exit {KILL_CHANGED}")));
    }

    /// The shells to try: `sh`, and dash too where it is installed (it is
    /// `/bin/sh` of Debian and Ubuntu, and its `kill` takes no `--`).
    #[cfg(unix)]
    fn shells() -> Vec<&'static str> {
        let mut v = vec!["/bin/sh"];
        v.extend(
            ["/bin/dash", "/usr/bin/dash"]
                .into_iter()
                .find(|d| std::path::Path::new(d).exists()),
        );
        v
    }

    #[cfg(unix)]
    fn run_kill_script(shell: &str, cmd: &[u8], path: Option<&str>) -> std::process::Output {
        let c = String::from_utf8(cmd.to_vec()).unwrap();
        let mut command = std::process::Command::new(shell);
        command.arg("-c").arg(c);
        if let Some(path) = path {
            command.env("PATH", path);
        }
        command.output().unwrap()
    }

    /// A child named `sleep` that the script may end, and one it must not.
    #[cfg(unix)]
    #[test]
    fn a_real_shell_ends_the_matching_process_and_spares_a_changed_one() {
        for shell in shells() {
            let mut child = std::process::Command::new("sleep")
                .arg("30")
                .spawn()
                .unwrap();
            let pid = child.id();
            // another name: refused, the name now is told, the process lives
            let out = run_kill_script(shell, &kill_cmd(pid, "other one's \"name\""), None);
            assert_eq!(out.status.code(), Some(KILL_CHANGED), "{shell}: {out:?}");
            assert!(String::from_utf8_lossy(&out.stdout).contains("sleep"));
            assert!(child.try_wait().unwrap().is_none(), "still running");
            // the right name (comm as ps prints it: `sleep`, or a path)
            let out = run_kill_script(shell, &kill_cmd(pid, "sleep"), None);
            assert_eq!(out.status.code(), Some(0), "{shell}: {out:?}");
            let status = child.wait().unwrap();
            assert!(!status.success(), "ended by the signal");
            // gone
            let out = run_kill_script(shell, &kill_cmd(pid, "sleep"), None);
            assert_eq!(out.status.code(), Some(KILL_GONE), "{shell}: {out:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_name_with_a_quote_a_space_or_hangul_cannot_break_out_of_the_script() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("marker");
        let evil = format!("x'; touch '{}'; echo '한글 이름", marker.display());
        for shell in shells() {
            let out = run_kill_script(shell, &kill_cmd(std::process::id(), &evil), None);
            // our own pid is not named like that: refused, and nothing ran
            assert_eq!(out.status.code(), Some(KILL_CHANGED), "{shell}: {out:?}");
            assert!(!marker.exists(), "the name was run as a command");
        }
    }

    /// A PATH with `head` and an optional `ps` that finds nothing, for the
    /// script to run in.
    #[cfg(unix)]
    fn path_without_ps(fake_ps: bool) -> (tempfile::TempDir, String) {
        let dir = tempfile::tempdir().unwrap();
        for tool in ["sh", "head", "awk", "cat"] {
            let found = ["/usr/bin", "/bin"]
                .iter()
                .map(|d| std::path::Path::new(d).join(tool))
                .find(|p| p.exists())
                .unwrap();
            std::os::unix::fs::symlink(found, dir.path().join(tool)).unwrap();
        }
        if fake_ps {
            let ps = dir.path().join("ps");
            crate::testutil::write_script(&ps, "#!/bin/sh\nexit 1\n");
        }
        let path = dir.path().display().to_string();
        (dir, path)
    }

    /// No `ps` on the server (or a BusyBox one without `-p`): a live process
    /// is never called gone. Where `/proc` has its name it is checked there;
    /// where nothing can tell, nothing is ended.
    #[cfg(unix)]
    #[test]
    fn without_a_working_ps_a_live_process_is_checked_by_proc_or_left_alone() {
        for fake_ps in [false, true] {
            let (_dir, path) = path_without_ps(fake_ps);
            let mut child = std::process::Command::new("sleep")
                .arg("30")
                .spawn()
                .unwrap();
            let pid = child.id();
            let run = |name: &str| {
                run_kill_script("/bin/sh", &kill_cmd(pid, name), Some(&path))
                    .status
                    .code()
            };
            if cfg!(target_os = "linux") {
                assert_eq!(run("other"), Some(KILL_CHANGED), "fake_ps={fake_ps}");
                assert!(child.try_wait().unwrap().is_none());
                assert_eq!(run("sleep"), Some(0), "fake_ps={fake_ps}");
                child.wait().unwrap();
                assert_eq!(run("sleep"), Some(KILL_GONE), "fake_ps={fake_ps}");
            } else {
                // no /proc: with no ps nothing can tell the name, so nothing
                // is ended; a ps that answers nothing is believed (BSD ps
                // says nothing for a pid that is gone)
                let want = if fake_ps { KILL_GONE } else { KILL_UNVERIFIED };
                assert_eq!(run("sleep"), Some(want), "fake_ps={fake_ps}");
                assert!(child.try_wait().unwrap().is_none(), "left alone");
                child.kill().unwrap();
                child.wait().unwrap();
                if !fake_ps {
                    // gone, and no ps to say so: kill -0 does
                    assert_eq!(run("sleep"), Some(KILL_GONE), "a gone pid");
                    // another user's process (or ours as root) exists
                    let out = run_kill_script("/bin/sh", &kill_cmd(1, "launchd"), Some(&path));
                    assert_eq!(out.status.code(), Some(KILL_UNVERIFIED), "pid 1: {out:?}");
                }
            }
        }
    }

    #[test]
    fn without_ps_the_script_asks_kill_0_and_reads_not_permitted_in_any_case() {
        let c = String::from_utf8(kill_cmd(4242, "x")).unwrap();
        assert!(c.contains("kill -0 4242 2>&1"), "{c}");
        assert!(c.contains("[Pp][Ee][Rr][Mm][Ii][Tt]"), "{c}");
    }

    // ------------------------------------------------- over the session

    use crate::testutil::{FakeCmd, code, fail, ok, session};

    fn ops(cmd: &Arc<FakeCmd>) -> RemoteOps {
        RemoteOps::new(session(Arc::clone(cmd)))
    }

    #[test]
    fn ending_a_process_sends_the_one_script_and_zero_means_done() {
        let cmd = FakeCmd::new(|_| code(0));
        assert_eq!(ops(&cmd).kill(4242, "Node 서버"), Ok(()));
        let sent = cmd.remote_cmds();
        assert_eq!(sent.len(), 1, "one exec: the check and the signal together");
        assert_eq!(sent[0].as_bytes(), kill_cmd(4242, "Node 서버").as_slice());
    }

    #[test]
    fn a_gone_or_changed_process_is_told_and_not_ended() {
        let gone = FakeCmd::new(|_| code(KILL_GONE));
        let e = ops(&gone).kill(4242, "x").unwrap_err();
        assert!(e.contains("4242"), "{e}");
        let changed = FakeCmd::new(|_| {
            let mut o = ok("bash");
            o.code = Some(KILL_CHANGED);
            o
        });
        let e = ops(&changed).kill(4242, "x").unwrap_err();
        assert!(e.contains("4242") && e.contains("bash"), "{e}");
        let denied = FakeCmd::new(|_| fail(1, "sh: 1: kill: Operation not permitted\n"));
        let e = ops(&denied).kill(4242, "x").unwrap_err();
        assert!(e.contains("not permitted"), "{e}");
        let lost = FakeCmd::new(|_| fail(255, "ssh: connection closed\n"));
        assert!(ops(&lost).kill(4242, "x").is_err());
    }

    #[test]
    fn an_unverifiable_process_is_told_apart_from_a_gone_one() {
        let cmd = FakeCmd::new(|_| code(KILL_UNVERIFIED));
        let e = ops(&cmd).kill(4242, "x").unwrap_err();
        assert!(e.contains("4242"), "{e}");
        assert!(!e.contains("gone") && !e.contains("이미 없음"), "{e}");
    }

    #[test]
    fn pid_0_and_1_and_huge_ones_are_refused_without_asking_the_server() {
        let cmd = FakeCmd::new(|_| code(0));
        for pid in [0, 1, u32::MAX] {
            assert!(ops(&cmd).kill(pid, "init").is_err(), "{pid}");
        }
        assert!(cmd.remote_cmds().is_empty());
    }

    #[test]
    fn the_working_folder_of_a_server_process_is_not_offered() {
        let cmd = FakeCmd::new(|_| code(0));
        assert!(ops(&cmd).cwd(7).is_err());
        assert!(cmd.remote_cmds().is_empty());
    }

    fn collect(cmd: Arc<FakeCmd>) -> Snapshot {
        let source = ports_source(session(cmd), Arc::new(AtomicBool::new(false)));
        source()
            .recv_timeout(Duration::from_secs(30))
            .expect("a snapshot")
    }

    #[test]
    fn the_ports_source_runs_the_script_on_a_worker_and_parses_it() {
        let cmd = FakeCmd::new(|_| ok(SS));
        let s = collect(Arc::clone(&cmd));
        assert!(s.rows.iter().any(|r| r.port == 22 && r.pid == Some(1021)));
        assert_eq!(cmd.remote_cmds().len(), 1);
        assert_eq!(
            cmd.remote_cmds()[0].as_bytes(),
            ports_cmd(&RemoteOs::Linux).as_slice()
        );
    }

    #[test]
    fn a_failed_ports_script_is_a_note_in_an_empty_snapshot() {
        let s = collect(FakeCmd::new(|_| fail(255, "ssh: Connection refused\n")));
        assert!(s.rows.is_empty());
        assert!(!s.notes.is_empty(), "{:?}", s.notes);
    }

    // -------------------------------------------------------- connections

    fn conns_text(os: &RemoteOs) -> String {
        String::from_utf8(conns_cmd(os)).unwrap()
    }

    #[test]
    fn the_connections_command_tries_the_tools_in_the_order_of_the_ports_one() {
        let c = conns_text(&RemoteOs::Linux);
        assert!(c.starts_with("sh -c '"), "{c}");
        let ss = c.find("ss -tunp").expect("ss");
        let ns = c.find("netstat -W -tunp").expect("netstat");
        let ls = c.find("lsof -nP").expect("lsof");
        assert!(ss < ns && ns < ls, "{c}");
        // `^` is a pipe to an old sh
        assert!(c.contains("\"-sTCP:^LISTEN\""), "{c}");
        assert!(c.contains("@@hdir:none") && c.contains("id -u"), "{c}");
        assert!(c.contains("head -c 4194304"), "{c}");
        let c = conns_text(&RemoteOs::Bsd);
        assert!(
            c.find("lsof -nP").unwrap() < c.find("netstat -an -p tcp").unwrap(),
            "{c}"
        );
        let c = conns_text(&RemoteOs::Other("SunOS".into()));
        assert!(
            c.find("ss -tunp").unwrap() < c.find("lsof -nP").unwrap(),
            "{c}"
        );
    }

    /// Local port, pid, name, peer address, peer port, state.
    type Conn<'a> = (u16, Option<u32>, &'a str, &'a str, u16, &'a str);

    fn states(s: &Snapshot) -> Vec<Conn<'_>> {
        s.rows
            .iter()
            .map(|r| {
                let p = r.peer.as_ref().expect("a peer");
                (
                    r.port,
                    r.pid,
                    r.name.as_str(),
                    p.addr.as_str(),
                    p.port,
                    p.state.as_str(),
                )
            })
            .collect()
    }

    /// The cap may cut a line in the middle of a number: `pid=4242` is then
    /// `pid=42`, another process.
    #[test]
    fn the_line_the_cap_cuts_is_not_read() {
        let line =
            "tcp ESTAB 0 0 192.0.2.23:50000 198.51.100.4:443 users:((\"curl\",pid=4242,fd=5))\n";
        let listen = "tcp LISTEN 0 0 192.0.2.23:80 0.0.0.0:* users:((\"web\",pid=4242,fd=5))\n";
        for (line, parse) in [
            (line, parse_conns as fn(&[u8]) -> Snapshot),
            (listen, parse_ports),
        ] {
            let mut out = b"@@hdir:ss\n".to_vec();
            out.extend(line.bytes());
            let cut = line.find("42,").unwrap();
            // comment lines of no meaning up to the cap
            let fill = crate::monitor_remote::OUTPUT_CAP - out.len() - cut;
            out.extend(std::iter::repeat_n(b'\n', fill));
            out.extend(line[..cut].bytes());
            assert_eq!(out.len(), crate::monitor_remote::OUTPUT_CAP);
            let s = parse(&out);
            assert_eq!(s.rows.len(), 1, "{:?}", s.rows);
            assert_eq!(s.rows[0].pid, Some(4242));
            assert_eq!(s.notes.len(), 1);
        }
    }

    #[test]
    fn linux_netstat_connections_skip_headers_and_time_wait() {
        let out = "@@hdir:netstat
Active Internet connections (w/o servers)
Proto Recv-Q Send-Q Local Address           Foreign Address         State       PID/Program name
tcp        0      0 192.0.2.23:22           198.51.100.1:5000       ESTABLISHED 812/sshd: user [pr
tcp        0      0 192.0.2.23:51000        198.51.100.4:443        TIME_WAIT   -
tcp6       0      0 2001:db8:1111:2222:3333:4444:5555:6666:51001 2001:db8::2:443 FIN_WAIT2 -
udp        0      0 192.0.2.23:68           198.51.100.53:67        ESTABLISHED 9/dhcp
@@hdir:uid
1000
";
        let s = parse_conns(out.as_bytes());
        assert_eq!(
            states(&s),
            [
                (68, Some(9), "dhcp", "198.51.100.53", 67, "ESTABLISHED"),
                (22, Some(812), "sshd", "198.51.100.1", 5000, "ESTABLISHED"),
                (51001, None, "", "2001:db8::2", 443, "FIN_WAIT_2"),
            ]
        );
        assert_eq!(s.rows[2].addr, "2001:db8:1111:2222:3333:4444:5555:6666");
        assert_eq!(s.notes.len(), 1, "not root: {:?}", s.notes);
    }

    #[test]
    fn bsd_netstat_connections_have_the_port_after_the_last_dot() {
        let out = "@@hdir:bsdnetstat
Active Internet connections (including servers)
Proto Recv-Q Send-Q  Local Address          Foreign Address        (state)
tcp4       0      0  192.0.2.1.22           198.51.100.1.5000      ESTABLISHED
tcp6       0      0  2001:db8::1.22         2001:db8::2.5001       CLOSE_WAIT
tcp4       0      0  *.22                   *.*                    LISTEN
tcp4       0      0  192.0.2.1.22           198.51.100.1.5002      TIME_WAIT
@@hdir:uid
0
";
        let s = parse_conns(out.as_bytes());
        assert_eq!(
            states(&s),
            [
                (22, None, "", "198.51.100.1", 5000, "ESTABLISHED"),
                (22, None, "", "2001:db8::2", 5001, "CLOSE_WAIT"),
            ]
        );
        assert_eq!(s.notes.len(), 1, "no processes: {:?}", s.notes);
    }

    #[test]
    fn ss_and_lsof_sections_and_the_notes_of_the_ports_tab() {
        let ss = "@@hdir:ss
tcp ESTAB 0 0 192.0.2.23:51252 198.51.100.4:443 users:((\"curl\",pid=7,fd=5))
@@hdir:uid
0
";
        let s = parse_conns(ss.as_bytes());
        assert_eq!(
            states(&s),
            [(51252, Some(7), "curl", "198.51.100.4", 443, "ESTABLISHED")]
        );
        assert!(s.notes.is_empty());
        let lsof = "@@hdir:lsof
p5
cagent
f3
tIPv4
PTCP
n192.0.2.23:1024->198.51.100.4:443
TST=ESTABLISHED
f4
tIPv4
PUDP
n*:68
@@hdir:uid
0
";
        let s = parse_conns(lsof.as_bytes());
        assert_eq!(
            states(&s),
            [(1024, Some(5), "agent", "198.51.100.4", 443, "ESTABLISHED")]
        );
        assert_eq!(parse_conns(b"@@hdir:none\n@@hdir:uid\n0\n").notes.len(), 1);
        assert_eq!(parse_conns(b"").notes.len(), 1);
        let mut long = b"@@hdir:ss\n".to_vec();
        long.resize(crate::monitor_remote::OUTPUT_CAP, b'x');
        assert_eq!(
            parse_conns(&long).notes,
            [crate::monitor_remote::cut_note()]
        );
    }

    /// The script as a server's shell runs it, quoting and all, here.
    #[cfg(unix)]
    #[test]
    fn a_real_shell_runs_the_connections_script() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let c = std::net::TcpStream::connect(l.local_addr().unwrap()).unwrap();
        let _accepted = l.accept().unwrap();
        let (port, to) = (
            c.local_addr().unwrap().port(),
            l.local_addr().unwrap().port(),
        );
        let os = if cfg!(target_os = "linux") {
            RemoteOs::Linux
        } else {
            RemoteOs::Bsd
        };
        let out = run_kill_script("/bin/sh", &conns_cmd(&os), None);
        assert!(out.status.success(), "{out:?}");
        let text = String::from_utf8_lossy(&out.stdout);
        // without any of the tools there is nothing to look for
        if !["@@hdir:ss\n", "@@hdir:netstat\n", "@@hdir:lsof\n"]
            .iter()
            .any(|s| text.contains(s))
        {
            return;
        }
        let snap = parse_conns(&out.stdout);
        assert!(
            snap.rows
                .iter()
                .any(|r| r.port == port && r.peer.as_ref().is_some_and(|p| p.port == to)),
            "{port}->{to} not found {:?}",
            snap.notes
        );
    }
}
