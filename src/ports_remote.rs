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

fn lsof_script() -> String {
    format!(
        "{} 2>/dev/null; {} 2>/dev/null; ",
        crate::ports::lsof_tcp_argv().join(" "),
        crate::ports::lsof_udp_argv().join(" ")
    )
}

/// The remote command that lists the listening sockets.
///
/// It is `sh -c '<script>'`; the script tries the tools in the order that
/// suits the server's OS and prints the section of the one that was there
/// (`@@hdir:ss`, `netstat`, `lsof`, `bsdnetstat` or `none`), then `uid`.
pub fn ports_cmd(os: &RemoteOs) -> Vec<u8> {
    let have = |tool: &str| format!("command -v {tool} >/dev/null 2>&1");
    let ss = format!(
        "if {} ; then echo '@@hdir:ss'; ss -Hltnup 2>/dev/null; ",
        have("ss")
    );
    let netstat = format!(
        "elif {} ; then echo '@@hdir:netstat'; netstat -ltnup 2>/dev/null; ",
        have("netstat")
    );
    let lsof = |first: bool| {
        format!(
            "{} {} ; then echo '@@hdir:lsof'; {}",
            if first { "if" } else { "elif" },
            have("lsof"),
            lsof_script()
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
        "LC_ALL=C; export LC_ALL; {chain}else echo '@@hdir:none'; fi; echo '@@hdir:uid'; id -u 2>/dev/null; true"
    );
    let mut cmd = b"sh -c ".to_vec();
    cmd.extend(crate::remote::sh_quote(script.as_bytes()));
    cmd
}

/// The rows of the output of [`ports_cmd`], and what it could not say.
pub fn parse_ports(out: &[u8]) -> Snapshot {
    use crate::i18n::t;
    let text = String::from_utf8_lossy(out);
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
    let mut rows = if let Some(o) = sec.get("ss") {
        crate::ports::parse_ss(o)
    } else if let Some(o) = sec.get("netstat") {
        parse_netstat_linux(o)
    } else if let Some(o) = sec.get("lsof") {
        crate::ports::parse_lsof_fields(o)
    } else if let Some(o) = sec.get("bsdnetstat") {
        notes.push(
            t(
                "lsof가 없어 프로세스를 알 수 없음",
                "No lsof: the processes are not known",
            )
            .into(),
        );
        parse_netstat_bsd(o)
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
    rows = crate::ports::dedupe_sort(rows);
    Snapshot { rows, notes }
}

fn row(proto: Proto, addr: String, port: u16, pid: Option<u32>, name: String) -> PortRow {
    PortRow {
        proto,
        addr,
        port,
        pid,
        name,
        exe: None,
    }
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

/// The remote command that ends `pid` if its name is still `name`.
///
/// One `sh -c` script, so the check and the signal are not an ssh round
/// trip apart: the name `ps` gives now (or its last path part) must equal
/// `name`, else exit [`KILL_CHANGED`] with the name on stdout, or
/// [`KILL_GONE`] when there is none. The pid is a number; the name is
/// quoted.
pub fn kill_cmd(pid: u32, name: &str) -> Vec<u8> {
    let q = String::from_utf8_lossy(&crate::remote::sh_quote(name.as_bytes())).into_owned();
    let script = format!(
        "n=$(ps -o comm= -p {pid} 2>/dev/null | awk 'NR==1{{sub(/^ +/,\"\");sub(/ +$/,\"\");print}}'); \
if [ -z \"$n\" ]; then exit {KILL_GONE}; fi; b=${{n##*/}}; \
if [ \"$n\" != {q} ] && [ \"$b\" != {q} ]; then printf '%s' \"$n\"; exit {KILL_CHANGED}; fi; \
kill -TERM -- {pid}"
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
        // the same guards as for this computer; no pid of ours is on a server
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
    Box::new(move || {
        let (tx, rx) = std::sync::mpsc::channel();
        let (session, closed) = (Arc::clone(&session), Arc::clone(&closed));
        std::thread::spawn(move || {
            let cmd = ports_cmd(&session.os);
            let snap = match crate::monitor_remote::run_bounded(
                &session,
                &cmd,
                &closed,
                crate::monitor_remote::SAMPLE_TIMEOUT,
            ) {
                Ok(out) if out.code == Some(0) => parse_ports(&out.stdout),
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
        let ss = c.find("ss -Hltnup").expect("ss");
        let ns = c.find("netstat -ltnup").expect("netstat");
        assert!(ss < ns, "ss first: {c}");
        assert!(c.contains("command -v ss"), "{c}");
        assert!(c.contains("@@hdir:none"), "says when nothing is there: {c}");
        assert!(c.contains("id -u"), "{c}");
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
    fn output_without_sections_is_a_note_with_the_first_line() {
        let s = parse_ports(b"sh: boom\n");
        assert!(s.notes.iter().any(|n| n.contains("boom")), "{:?}", s.notes);
    }

    #[test]
    fn the_kill_script_checks_the_name_then_sends_term_to_the_numeric_pid() {
        let c = String::from_utf8(kill_cmd(4242, "Web Content")).unwrap();
        assert!(c.starts_with("sh -c '"), "{c}");
        assert!(c.contains("ps -o comm= -p 4242"), "{c}");
        assert!(c.contains("kill -TERM -- 4242"), "{c}");
        assert!(c.find("ps -o comm=").unwrap() < c.find("kill -TERM").unwrap());
        assert!(c.contains(&format!("exit {KILL_GONE}")));
        assert!(c.contains(&format!("exit {KILL_CHANGED}")));
    }

    #[cfg(unix)]
    fn run_kill_script(cmd: &[u8]) -> std::process::Output {
        let c = String::from_utf8(cmd.to_vec()).unwrap();
        std::process::Command::new("sh")
            .arg("-c")
            .arg(c)
            .output()
            .unwrap()
    }

    /// A child named `sleep` that the script may end, and one it must not.
    #[cfg(unix)]
    #[test]
    fn a_real_shell_ends_the_matching_process_and_spares_a_changed_one() {
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let pid = child.id();
        // another name: refused, the name now is told, the process lives
        let out = run_kill_script(&kill_cmd(pid, "other one's \"name\""));
        assert_eq!(out.status.code(), Some(KILL_CHANGED), "{out:?}");
        assert!(String::from_utf8_lossy(&out.stdout).contains("sleep"));
        assert!(child.try_wait().unwrap().is_none(), "still running");
        // the right name (comm as ps prints it: `sleep`, or a path)
        let out = run_kill_script(&kill_cmd(pid, "sleep"));
        assert_eq!(out.status.code(), Some(0), "{out:?}");
        let status = child.wait().unwrap();
        assert!(!status.success(), "ended by the signal");
        // gone
        let out = run_kill_script(&kill_cmd(pid, "sleep"));
        assert_eq!(out.status.code(), Some(KILL_GONE), "{out:?}");
    }

    #[cfg(unix)]
    #[test]
    fn a_name_with_a_quote_a_space_or_hangul_cannot_break_out_of_the_script() {
        let marker = std::env::temp_dir().join(format!("hdir-mon-{}", std::process::id()));
        let evil = format!("x'; touch '{}'; echo '한글 이름", marker.display());
        let out = run_kill_script(&kill_cmd(std::process::id(), &evil));
        // our own pid is not named like that: refused, and nothing ran
        assert_eq!(out.status.code(), Some(KILL_CHANGED), "{out:?}");
        assert!(!marker.exists(), "the name was run as a command");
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
            .recv_timeout(Duration::from_secs(5))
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
}
