use super::*;
use crate::session::Cmd;
use crate::sftp_fake::{FakeFs, Node};
use crate::testutil::{FakeChild, FakeStreamCmd, sftp_session_on};

const LONG: Duration = Duration::from_secs(60);

fn session(cmd: &Arc<FakeStreamCmd>) -> Arc<RemoteSession> {
    let fs = FakeFs::new(
        "/C:/Users/me",
        &[("/C:/Users/me/a.txt", Node::File(Vec::new()))],
    );
    sftp_session_on(Arc::clone(cmd) as Arc<dyn Cmd>, &fs)
}

fn listed(name: &str, start: Option<u64>) -> Listed {
    let name = name.to_string();
    Listed { name, start }
}

fn shared(procs: &[(u32, &str, Option<u64>)], own: &[u32]) -> SharedList {
    let list = SharedList::default();
    let procs = procs.iter().map(|&(pid, n, s)| (pid, listed(n, s)));
    let (procs, own) = (procs.collect(), own.to_vec());
    keep(&list, List { procs, own });
    list
}

fn answer(child: &FakeChild, text: &str) {
    child.stdout(text.as_bytes());
    child.end(Some(0));
}

/// The script behind a command.
fn script_of(command: &str) -> String {
    let code = command.rsplit(' ').next().unwrap();
    let bytes: Vec<u8> = (code.trim_end_matches('=').as_bytes().chunks(4))
        .flat_map(|four| {
            let at = |b: u8| match b {
                b'A'..=b'Z' => b - b'A',
                b'a'..=b'z' => b - b'a' + 26,
                b'0'..=b'9' => b - b'0' + 52,
                b'+' => 62,
                _ => 63,
            };
            let bits = (four.iter()).fold(0u32, |all, &b| all << 6 | u32::from(at(b)));
            let bits = bits << (6 * (4 - four.len()));
            bits.to_be_bytes()[1..four.len()].to_vec()
        })
        .collect();
    let units: Vec<u16> = (bytes.chunks(2))
        .map(|two| u16::from_le_bytes([two[0], two[1]]))
        .collect();
    String::from_utf16(&units).unwrap()
}

const ANSWER: &str = "@@hdir:names\r\n\
0\tIdle\t\r\n4\tSystem\t\r\n700\tweb 서버\t133000000000000001\r\n800\tguarded\t\r\n\
@@hdir:netstat\r\n\r\n활성 연결\r\n\r\n  프로토콜  로컬 주소  외부 주소  상태  PID\r\n\
  TCP    0.0.0.0:8080     0.0.0.0:0          LISTENING       700\r\n\
  TCP    [::]:445         [::]:0             LISTENING       4\r\n\
  TCP    192.0.2.1:50001  198.51.100.7:443   ESTABLISHED     700\r\n\
  TCP    192.0.2.1:50002  198.51.100.7:443   TIME_WAIT       0\r\n\
  UDP    0.0.0.0:5353     *:*                                800\r\n\
@@hdir:end\r\n";

#[test]
fn the_ports_and_the_connections_have_the_names_of_their_processes() {
    let (netstat, list) = parse_list(ANSWER.as_bytes()).unwrap();
    let ports = ports_of(&netstat, &list);
    let rows: Vec<_> = (ports.rows.iter())
        .map(|r| (r.port, r.pid, r.name.as_str()))
        .collect();
    assert_eq!(
        rows,
        [
            (445, Some(4), "System"),
            (5353, Some(800), "guarded"),
            (8080, Some(700), "web 서버")
        ]
    );
    let conns = conns_of(&netstat, &list);
    let rows: Vec<_> = (conns.rows.iter())
        .map(|r| (r.port, r.name.as_str(), r.peer.as_ref().unwrap().port))
        .collect();
    assert_eq!(rows, [(50001, "web 서버", 443)]);
    let start = Some(133_000_000_000_000_001);
    assert_eq!(list.procs[&700], listed("web 서버", start));
    assert_eq!(list.procs[&800], listed("guarded", None));
}

#[test]
fn a_cut_answer_shows_no_rows_as_if_they_were_all() {
    let cut = ANSWER.rsplit_once("@@hdir:end").unwrap().0;
    assert!(parse_list(cut.as_bytes()).is_err());
    assert!(parse_list(b"").is_err());
    // nor is a netstat that failed an empty list
    let failed = ANSWER.replace("@@hdir:end", "@@hdir:failed-netstat\r\n@@hdir:end");
    assert!(parse_list(failed.as_bytes()).is_err());
}

#[test]
fn a_look_runs_one_powershell_and_tells_a_failure() {
    let cmd = FakeStreamCmd::new();
    let (session, list) = (session(&cmd), SharedList::default());
    let never = Arc::new(AtomicBool::new(false));
    let look = ports_source(&session, never, &Arc::default(), &list);
    answer(&cmd.child(), ANSWER);
    assert_eq!(look().recv_timeout(LONG).unwrap().rows.len(), 3);
    assert!(lock(&list).procs.contains_key(&700), "for the ending");
    let sent = cmd.argvs.lock().unwrap()[0].last().unwrap().clone();
    assert_eq!(script_of(&sent), PORTS.replace('\r', ""));

    cmd.child().end(Some(1));
    let snap = look().recv_timeout(LONG).unwrap();
    assert!(snap.rows.is_empty() && snap.notes[0].contains('1'));
}

#[test]
fn what_windows_or_the_connection_needs_is_refused_before_the_question() {
    let known = Some(9);
    let names = [
        "csrss",
        "lsass",
        "SvcHost",
        "wininit",
        "winlogon",
        "services",
        "smss",
        "sshd",
        "sshd-session",
        "sftp-server",
        "Memory Compression",
        "dwm.exe",
    ];
    for name in names {
        let list = shared(&[(50, name, known)], &[]);
        assert!(refusal(50, name, &lock(&list), &[1]).is_some(), "{name}");
    }
    let list = shared(
        &[
            (0, "a", known),
            (4, "a", known),
            (60, "powershell", known),
            (61, "cmd", known),
            (70, "guarded", None),
            (80, "worker", known),
            (81, "sshfs", known),
        ],
        &[],
    );
    let (list, own) = (lock(&list), [60, 61]);
    for (pid, name) in [(0, "a"), (4, "a"), (60, "powershell"), (61, "cmd")] {
        assert!(refusal(pid, name, &list, &own).is_some(), "{pid}");
    }
    assert!(
        refusal(70, "guarded", &list, &own).is_some(),
        "no start time"
    );
    assert_eq!(refusal(80, "other", &list, &own), Some(changed_msg(80)));
    assert!(refusal(99, "worker", &list, &own).is_some());
    assert_eq!(refusal(80, "worker", &list, &own), None);
    assert_eq!(refusal(81, "sshfs", &list, &own), None);
    // what the connection uses is not known (yet): nothing is ended
    assert!(refusal(80, "worker", &list, &[]).is_some());
}

#[test]
fn the_name_is_never_a_part_of_the_script() {
    let name = "x'); Stop-Computer; ('‘’\n{pid}{start}";
    let script = end_script(7, name, 5);
    assert!(!script.contains("Stop-Computer"));
    let code = crate::clipboard::base64(name.as_bytes());
    assert!(script.contains(&format!("FromBase64String('{code}')")));
    assert!(script.contains("GetProcessById(7)") && script.contains("-ne 5)"));
    assert!(!script.contains("{pid}") && !script.contains("{start}"));
    // as long as a name can be, it fits into cmd's line
    let long = "가".repeat(260);
    assert!(encoded(&end_script(u32::MAX, &long, u64::MAX)).len() < 7900);
    assert!(encoded(PORTS).len() < 7900);
    assert!(PORTS.is_ascii() && END.is_ascii());
}

#[test]
fn the_process_the_question_was_about_is_ended_and_no_later_one() {
    let cmd = FakeStreamCmd::new();
    let session = session(&cmd);
    let list = shared(&[(700, "worker", Some(5))], &[1]);
    let ops = WindowsOps::new(&session, &list);
    // not without a question
    assert_eq!(ops.kill(700, "worker"), Err(changed_msg(700)));
    assert_eq!(ops.refusal(700, "worker"), None);
    // a list that comes while the question is open has another one
    let later = List {
        procs: [(700, listed("worker", Some(6)))].into(),
        own: vec![1],
    };
    keep(&list, later);
    answer(&cmd.child(), "@@hdir:ended\n");
    assert_eq!(ops.kill(700, "worker"), Ok(()));
    let sent = cmd.argvs.lock().unwrap()[0].last().unwrap().clone();
    assert_eq!(
        script_of(&sent),
        end_script(700, "worker", 5).replace('\r', "")
    );
    // the answer was for once
    assert!(ops.kill(700, "worker").is_err());
    // a question that was refused, or was about another one
    assert_eq!(ops.refusal(700, "worker"), None);
    assert!(ops.refusal(700, "other").is_some());
    assert!(ops.kill(700, "worker").is_err());
    // the tabs have lists of their own and one question
    let other = ops.beside(&shared(&[(800, "db", Some(1)), (1, "ssh", Some(1))], &[]));
    assert!(other.refusal(1, "ssh").is_some(), "of the monitor's list");
    assert_eq!(other.refusal(800, "db"), None);
    answer(&cmd.child(), "@@hdir:gone\n");
    assert_eq!(ops.kill(800, "db"), Err(gone_msg(800)));
    assert_eq!(cmd.argvs.lock().unwrap().len(), 2);
}

/// The rows of the process tab stay while another tab is open: `d` is about
/// what they showed.
#[test]
fn a_sample_for_another_tab_leaves_the_processes_that_are_on_screen() {
    let list = shared(&[(700, "worker", Some(5))], &[1]);
    let newer = || List {
        procs: [(700, listed("worker", Some(6)))].into(),
        own: vec![1, 2],
    };
    keep_sample(&list, newer(), false);
    assert_eq!(lock(&list).procs[&700].start, Some(5));
    assert_eq!(lock(&list).own, [1, 2]);
    keep_sample(&list, newer(), true);
    assert_eq!(lock(&list).procs[&700].start, Some(6));
}

#[test]
fn only_ended_is_a_success() {
    assert_eq!(ended(7, b"@@hdir:ended\r\n"), Ok(()));
    assert_eq!(ended(7, b"@@hdir:changed\n"), Err(changed_msg(7)));
    assert_eq!(ended(7, b"@@hdir:critical\n"), Err(needed_msg()));
    let mut told = std::collections::HashSet::new();
    for word in ["gone", "changed", "critical", "denied", "asked", "unknown"] {
        let why = ended(7, format!("@@hdir:{word}\n").as_bytes()).unwrap_err();
        assert!(told.insert(why), "{word}");
    }
    assert_eq!(ended(7, b""), ended(7, b"@@hdir:unknown\n"));
}

/// The scripts themselves, in this computer's Windows PowerShell, on
/// processes that the test starts.
#[cfg(windows)]
mod here {
    use super::*;
    use std::process::{Child, Command, Stdio};

    struct Mine(Child);
    impl Mine {
        fn start() -> Self {
            let ping = Command::new("ping")
                .args(["-n", "600", "127.0.0.1"])
                .stdout(Stdio::null())
                .spawn();
            Self(ping.unwrap())
        }
        fn runs(&mut self) -> bool {
            self.0.try_wait().unwrap().is_none()
        }
    }
    impl Drop for Mine {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    fn answer_of(script: &str) -> Vec<u8> {
        let command = encoded(script);
        let mut words = command.split(' ');
        let out = Command::new(words.next().unwrap())
            .args(words)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        out.stdout
    }

    #[test]
    fn the_ports_script_lists_a_port_of_ours_and_when_we_started() {
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let (netstat, list) = parse_list(&answer_of(PORTS)).unwrap();
        let me = std::process::id();
        let at = port.local_addr().unwrap().port();
        let rows = ports_of(&netstat, &list).rows;
        let row = rows.iter().find(|r| r.port == at && r.pid == Some(me));
        assert_eq!(row.unwrap().name, list.procs[&me].name);
        assert!(list.procs[&me].start.is_some());
    }

    #[test]
    fn the_end_script_ends_the_listed_process_and_no_other() {
        let mut mine = Mine::start();
        let pid = mine.0.id();
        let (_, list) = parse_list(&answer_of(PORTS)).unwrap();
        let Listed { name, start } = list.procs[&pid].clone();
        let start = start.unwrap();
        let end = |name: &str, start| ended(pid, &answer_of(&end_script(pid, name, start)));
        assert_eq!(end(&format!("{name}'x"), start), Err(changed_msg(pid)));
        assert_eq!(end(&name, start + 1), Err(changed_msg(pid)));
        // the answers of Windows, turned round: a needed one, and none
        for (is, other, why) in [
            ("-ne 0}", "-eq 0}", needed_msg()),
            (",29,$i,4,", ",29,$i,3,", ended(pid, b"").unwrap_err()),
            // (the number of its handles: what Windows answers does arrive)
            (",29,$i,4,", ",20,$i,4,", needed_msg()),
        ] {
            let script = end_script(pid, &name, start);
            assert_eq!(script.matches(is).count(), 1, "{is}");
            let out = answer_of(&script.replace(is, other));
            assert_eq!(ended(pid, &out), Err(why));
        }
        assert!(mine.runs());
        assert_eq!(end(&name, start), Ok(()));
        assert!(!mine.runs());
    }
}
