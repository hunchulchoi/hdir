use super::*;
use crate::session::Cmd;
use crate::sftp_fake::{FakeFs, Node};
use crate::testutil::{FakeStreamCmd, sftp_session_on};

const LONG: Duration = Duration::from_secs(60);

/// A made-up server: two cores, four processes, one of them without its CPU
/// time. `step`: how many seconds later (core 0 busy all the time, core 1
/// idle; `worker` uses half a core).
fn sample(step: u64) -> String {
    let s = step * 10_000_000;
    let (at, idle0, idle1) = (134_000_000_000_000_000 + s, 50_000_000_u64, 70_000_000 + s);
    let worker = 90_000_000 + s / 2;
    let (rx, tx) = (1000 + step * 300, 2000 + step * 50);
    [
        "@@hdir:clock".into(),
        format!("{}.5", 90_061 + step),
        "@@hdir:cpu".into(),
        format!("1,0\t{idle1}\t{at}"),
        format!("0,1\t{idle0}\t{at}"),
        "@@hdir:mem".into(),
        "8000000000\t3000000000".into(),
        "@@hdir:swap".into(),
        "100\t1000\t4096".into(),
        "@@hdir:disk".into(),
        "C:\\\t1000\t400\t시스템".into(),
        "D:\\\t0\t0\t".into(),
        "E:\\\t500\t500\t".into(),
        "@@hdir:net".into(),
        format!("{rx}\t{tx}\t이더넷 2"),
        "@@hdir:ps".into(),
        "4\t700\t1000\tSystem\t".into(),
        format!("10\t{worker}\t5000\tworker\t77"),
        "11\t\t6000\tguarded one".into(),
        "12\t5\t7000\t한글 이름".into(),
        "@@hdir:own\n12\n10\n@@hdir:end\n".into(),
    ]
    .join("\n")
}

fn session(cmd: &Arc<FakeStreamCmd>, home: &'static str) -> Arc<RemoteSession> {
    let fs = FakeFs::new(home, &[("/C:/Users/me/a.txt", Node::File(Vec::new()))]);
    sftp_session_on(Arc::clone(cmd) as Arc<dyn Cmd>, &fs)
}

fn sampler(cmd: &Arc<FakeStreamCmd>, closed: &Arc<AtomicBool>, again: Duration) -> WindowsSampler {
    let session = session(cmd, "/C:/Users/me");
    WindowsSampler::new(
        session,
        Arc::clone(closed),
        &Arc::default(),
        &SharedList::default(),
    )
    .with_limits(LONG, LONG, again)
}

fn open() -> Arc<AtomicBool> {
    Arc::new(AtomicBool::new(false))
}

#[test]
fn the_command_reads_the_same_in_cmd_and_in_powershell_and_fits_into_cmds_line() {
    let c = sample_cmd();
    let code = c
        .strip_prefix("powershell -NoProfile -NonInteractive -EncodedCommand ")
        .unwrap();
    assert!(
        code.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"+/=".contains(&b)),
        "{code}"
    );
    // cmd takes 8191; sshd puts its own `cmd.exe /c "…"` around it
    assert!(c.len() < 7900, "{}", c.len());
    // the same from a checkout with CRs
    assert_eq!(encoded("a\r\nb"), encoded("a\nb"));
    assert!(encoded("a").ends_with(" YQA="), "UTF-16, little end first");
}

#[test]
fn the_script_only_reads() {
    // (it ends itself, and nothing else)
    let own_end = "[diagnostics.process]::getcurrentprocess().kill()";
    let s = SCRIPT.to_lowercase();
    assert_eq!(s.matches(own_end).count(), 1);
    // (its own stdin, to see it end)
    let own_stdin = "[io.filestream]::new($i.gettype().getfield('_handle',36).getvalue($i).dangerousgethandle(),'read',$false,1,$true)";
    assert_eq!(s.matches(own_stdin).count(), 1);
    let s = s.replace(own_end, "").replace(own_stdin, "");
    for bad in [
        "set-", "remove-", "stop-", "start-", "new-", "out-", "add-", "invoke-", "kill", "delete",
        "write-", ">", "import-", "install-", "io.file", "registry",
    ] {
        assert!(!s.contains(bad), "{bad}");
    }
    // Windows PowerShell 5.1 reads a script without a mark in the code page
    // of the computer
    assert!(SCRIPT.is_ascii());
}

#[test]
fn a_sample_is_read_and_its_cores_are_in_order() {
    let s = parse(sample(0).as_bytes()).unwrap();
    let raw = &s.raw;
    assert_eq!((raw.uptime, raw.clock), (90_061, Some(90_061.5)));
    assert_eq!(
        (raw.mem_total, raw.mem_used),
        (8_000_000_000, 5_000_000_000)
    );
    assert_eq!((raw.swap_total, raw.swap_used), (4_096_000, 409_600));
    assert_eq!(raw.cpu.len(), 3, "all, then each");
    let idle: Vec<u64> = raw.cpu.iter().map(|c| c.total - c.busy).collect();
    assert_eq!(idle, [60_000_000, 50_000_000, 70_000_000]);
    let disks: Vec<_> = raw
        .disks
        .iter()
        .map(|d| (d.mount.as_str(), d.name.as_str(), d.used, d.total))
        .collect();
    assert_eq!(disks, [("C:\\", "시스템", 600, 1000), ("E:\\", "", 0, 500)]);
    assert_eq!(raw.nets[0].name, "이더넷 2");
    let procs: Vec<_> = raw
        .procs
        .iter()
        .map(|p| (p.pid, p.name.as_str(), p.mem))
        .collect();
    assert_eq!(
        procs,
        [
            (4, "System", 1000),
            (10, "worker", 5000),
            (11, "guarded one", 6000),
            (12, "한글 이름", 7000)
        ]
    );
    assert_eq!(s.ticks, [Some(700), Some(90_000_000), None, Some(5)]);
    let list = s.list();
    let worker = Listed {
        name: "worker".into(),
        start: Some(77),
    };
    assert_eq!((&list.procs[&10], &list.own), (&worker, &vec![12, 10]));
    assert_eq!(list.procs[&4].start, None);
    assert_eq!(raw.notes.len(), 1, "{:?}", raw.notes);
    assert!(raw.notes[0].contains('1'), "{:?}", raw.notes);
}

#[test]
fn what_a_login_may_not_read_is_a_note_and_the_rest_shows() {
    let out = "@@hdir:clock\n5\n@@hdir:cpu\n@@hdir:failed-cpu\n@@hdir:mem\n10\t4\n\
@@hdir:swap\n@@hdir:failed-swap\n@@hdir:disk\nC:\\\t5\t1\t\n@@hdir:failed-disk\n@@hdir:net\n1\t2\tnic\n@@hdir:ps\n8\t1\t2\ta\n@@hdir:end\n";
    let s = parse(out.as_bytes()).unwrap();
    assert_eq!(s.raw.mem_used, 6);
    assert_eq!(
        s.raw.notes,
        [
            note_missing("CPU", "CPU"),
            note_missing("페이지 파일", "page file"),
            note_missing("디스크", "disks")
        ]
    );
    let snap = to_snapshot(&s, None);
    assert!(snap.error.is_none() && snap.cpu_cores.is_empty());
    // not 0 %, which would say it is idle
    assert_eq!((snap.cpu_total, snap.procs[0].cpu), (UNKNOWN, 0.0));
}

#[test]
fn an_answer_without_numbers_is_an_error_not_a_panic() {
    for out in [
        &b""[..],
        b"Welcome!\n@@hdir:end\n",
        b"@@hdir:clock\n\xff\xfe\n@@hdir:cpu\n\t\t\n3\t1\t1\n@@hdir:ps\nx\n@@hdir:mem\n1\n@@hdir:end\n",
        b"@@hdir:clock\nNaN\n@@hdir:end\n",
        b"@@hdir:clock\n-1\n@@hdir:end\n",
    ] {
        assert!(parse(out).is_err(), "{out:?}");
    }
    // numbers beyond the ends
    let max = u64::MAX;
    let wild = format!(
        "@@hdir:clock\n1\n@@hdir:cpu\n0,0\t{max}\t1\n0,1\t{max}\t{max}\n@@hdir:mem\n1\t{max}\n\
@@hdir:swap\n{max}\t{max}\t{max}\n@@hdir:disk\nC:\\\t1\t{max}\n@@hdir:end\n"
    );
    let s = parse(wild.as_bytes()).unwrap();
    to_snapshot(&s, Some((&s, 0.0)));
}

#[test]
fn two_samples_of_one_powershell_give_the_percentages() {
    let cmd = FakeStreamCmd::new();
    let child = cmd.child();
    let mut s = sampler(&cmd, &open(), LONG);
    child.stdout(sample(0).as_bytes());
    let first = s.sample(true);
    assert!(first.error.is_none() && !first.measured, "{first:?}");
    assert_eq!(first.procs.len(), 4);
    child.stdout(sample(2).as_bytes());
    let snap = s.sample(true);
    assert!(snap.measured, "{snap:?}");
    assert_eq!(snap.cpu_cores, [100.0, 0.0], "busy, idle");
    assert_eq!(snap.cpu_total, 50.0);
    let cpu: Vec<f32> = snap.procs.iter().map(|p| p.cpu).collect();
    assert_eq!(cpu, [0.0, 50.0, UNKNOWN, 0.0]);
    assert_eq!(snap.net_total(), (300, 50), "a second");
    // the overview needs no list
    child.stdout(sample(4).as_bytes());
    let snap = s.sample(false);
    assert!(snap.procs_skipped && snap.procs.is_empty() && snap.measured);
    let argvs = cmd.argvs.lock().unwrap().clone();
    assert_eq!(argvs.len(), 1, "one login for all of them");
    assert_eq!(argvs[0].last().unwrap(), &sample_cmd());
    assert!(argvs[0].contains(&"BatchMode=yes".to_string()));
    assert!(!argvs[0].contains(&"-s".to_string()));
    // the window closes: the ssh ends, and with its stdin the PowerShell
    assert!(!child.killed());
    drop(s);
    child.wait_killed();
    assert!(child.waited(), "a dead ssh stays on unix else");
}

#[test]
fn another_process_with_the_number_of_an_old_one_starts_at_zero() {
    let row = |name: &str, ticks: u64| {
        let out = format!("@@hdir:clock\n1\n@@hdir:ps\n7\t{ticks}\t1\t{name}\n");
        parse(out.as_bytes()).unwrap()
    };
    let old = row("old", 10);
    let cpu = |now: &Sample| to_snapshot(now, Some((&old, 1.0))).procs[0].cpu;
    assert_eq!(cpu(&row("new", 20_000_000)), 0.0);
    assert_eq!(cpu(&row("old", 10_000_010)), 100.0);
    assert_eq!(cpu(&row("old", 5)), 0.0, "its time went back");
}

/// The process tab keeps its rows while another tab is open, and the list
/// for the ending says what they show.
#[test]
fn a_sample_without_the_processes_leaves_the_list_of_the_rows_on_screen() {
    let (cmd, list) = (FakeStreamCmd::new(), SharedList::default());
    let child = cmd.child();
    let session = session(&cmd, "/C:/Users/me");
    let mut s = WindowsSampler::new(session, open(), &Arc::default(), &list);
    let start = || list.lock().unwrap().procs[&10].start;
    for (new, procs, listed) in [(77, true, 77), (78, false, 77), (79, true, 79)] {
        let one = sample(new - 77);
        assert_eq!(one.matches("\t77\n").count(), 1);
        child.stdout(one.replace("\t77\n", &format!("\t{new}\n")).as_bytes());
        assert!(s.sample(procs).error.is_none());
        assert_eq!(start(), Some(listed), "{new}");
    }
}

/// What `read_samples` leaves of `parts`, each a read of its own.
fn inbox(parts: &[&[u8]], cap: usize) -> Inbox {
    struct Parts<'a>(std::collections::VecDeque<&'a [u8]>);
    impl Read for Parts<'_> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let part = self.0.pop_front().unwrap_or_default();
            buf[..part.len()].copy_from_slice(part);
            Ok(part.len())
        }
    }
    let shared = Shared::default();
    read_samples(Parts(parts.iter().copied().collect()), &shared, cap);
    std::mem::take(&mut *lock(&shared))
}

#[test]
fn a_sample_is_whole_however_it_arrives_and_the_newest_counts() {
    let text = format!("{}{}@@hdir:clock\n9", sample(0), sample(2)).replace('\n', "\r\n");
    let bytes = text.as_bytes();
    for size in [1, 7, 4096] {
        let parts: Vec<&[u8]> = bytes.chunks(size).collect();
        let got = inbox(&parts, OUTPUT_CAP);
        let newest = parse(&got.newest.unwrap()).unwrap();
        assert_eq!(newest, parse(sample(2).as_bytes()).unwrap(), "{size}");
        assert_eq!(got.ended, Some(None), "the end of the output");
    }
    // half a sample is none
    assert!(inbox(&[b"@@hdir:clock\n9\n"], 100).newest.is_none());
}

#[test]
fn a_minute_of_samples_may_pass_over() {
    let one: &[u8] = b"@@hdir:clock\n9\n@@hdir:end\n";
    // the first is new, each after it passes over one
    for (more, goes_on) in [(LEFT_ALONE - 1, true), (LEFT_ALONE, false)] {
        let all = one.repeat(1 + more as usize);
        assert_eq!(read_samples(&all[..], &Shared::default(), 1000), goes_on);
    }
}

/// The rates are over the time between two clocks: nothing slow may come
/// between a clock and what is read for it.
#[test]
fn the_script_loads_the_names_first_and_reads_the_clock_beside_the_counts() {
    let at = |what: &str| {
        assert_eq!(SCRIPT.matches(what).count(), 1, "{what}");
        SCRIPT.find(what).unwrap()
    };
    assert!(at("[void](K 'Process')") < at("while(1){"));
    let order = ["S 'cpu'", "S 'disk'", "S 'clock'", "S 'net'", "S 'ps'"].map(at);
    assert!(order.is_sorted(), "{order:?}");
}

#[test]
fn an_answer_without_an_end_is_cut() {
    let line = [b'x'; 60];
    let got = inbox(&[&line, &line, &line], 100);
    assert_eq!(got.ended, Some(Some(crate::monitor_remote::cut_note())));
    // a sample under it is not
    let one: &[u8] = b"@@hdir:clock\n9\n@@hdir:end\n";
    let got = inbox(&[one, one, one, one, one], 60);
    assert_eq!((got.newest.as_deref(), got.ended), (Some(one), Some(None)));
}

#[test]
fn a_powershell_that_nobody_listens_to_ends_and_another_starts_when_asked() {
    let cmd = FakeStreamCmd::new();
    let mut s = sampler(&cmd, &open(), LONG);
    let child = cmd.child();
    child.stdout(sample(0).as_bytes());
    assert!(s.sample(true).error.is_none());
    for step in 1..=u64::from(LEFT_ALONE) + 1 {
        child.stdout(sample(step).as_bytes());
    }
    child.wait_killed();
    let child = cmd.child();
    child.stdout(sample(200).as_bytes());
    let snap = s.sample(true);
    assert!(snap.error.is_none() && !snap.measured, "{snap:?}");
    assert_eq!(snap.uptime, 90_261, "of the new one");
    drop(child);
}

/// Read in another way, sshd's pipe is never seen to end and every window
/// leaves a PowerShell on the server.
#[test]
fn the_script_reads_its_stdin_without_waiting_in_the_read() {
    let wait = format!(
        ".ReadAsync([byte[]]::new(1),0,1).Wait({})",
        LIFE.as_millis()
    );
    assert_eq!(SCRIPT.matches(&wait).count(), 1);
    assert_eq!(SCRIPT.matches("'Read',$false,1,$true)").count(), 1);
    assert!(!SCRIPT.contains(".Read("));
    assert!(RENEW + FIRST_TIMEOUT < LIFE);
}

/// The PowerShell ends by itself after a time; what is on screen goes on.
#[test]
fn the_next_powershell_takes_over_with_its_first_sample() {
    let cmd = FakeStreamCmd::new();
    let started = || cmd.argvs.lock().unwrap().len();
    let mut s = sampler(&cmd, &open(), LONG);
    s.renew = Duration::ZERO;
    let old = cmd.child();
    old.stdout(sample(0).as_bytes());
    assert!(s.sample(true).error.is_none());
    s.renew = LONG;
    // one that fails is not told, and the next start waits
    cmd.child().end(Some(1));
    for step in 1..4 {
        old.stdout(sample(step).as_bytes());
        let snap = s.sample(true);
        assert!(snap.error.is_none() && snap.measured, "{snap:?}");
        let deadline = Instant::now() + LONG;
        while (s.coming.as_ref()).is_some_and(|(c, _)| c.has_sample().is_some()) {
            assert!(Instant::now() < deadline, "its end is not seen");
            std::thread::sleep(Duration::from_millis(2));
        }
    }
    assert!(s.coming.is_none() && started() == 2);

    s.renew_at = Instant::now();
    let new = cmd.child();
    for step in 4..6 {
        old.stdout(sample(step).as_bytes());
        assert_eq!(s.sample(true).uptime, 90_061 + step, "still the old one");
    }
    assert_eq!(started(), 3);
    // its first one is older than what is on screen: the one after it counts
    new.stdout(sample(5).as_bytes());
    let deadline = Instant::now() + LONG;
    while s.coming.as_ref().unwrap().0.has_sample() != Some(true) {
        assert!(Instant::now() < deadline, "no sample");
        std::thread::sleep(Duration::from_millis(2));
    }
    let shared = Arc::clone(&s.coming.as_ref().unwrap().0.shared);
    let snap = std::thread::scope(|scope| {
        let run = scope.spawn(|| s.sample(true));
        while lock(&shared).newest.is_some() {
            assert!(Instant::now() < deadline, "not taken");
            std::thread::sleep(Duration::from_millis(2));
        }
        new.stdout(sample(9).as_bytes());
        run.join().unwrap()
    });
    assert!(snap.error.is_none() && snap.measured, "{snap:?}");
    assert_eq!(snap.uptime, 90_070, "the new one");
    old.wait_killed();

    // the old one ends before the next has a sample: that is waited for
    s.renew_at = Instant::now();
    let third = cmd.child();
    new.stdout(sample(10).as_bytes());
    assert_eq!(s.sample(true).uptime, 90_071);
    new.end(Some(0));
    let snap = std::thread::scope(|scope| {
        let run = scope.spawn(|| s.sample(true));
        new.wait_killed();
        third.stdout(sample(12).as_bytes());
        run.join().unwrap()
    });
    assert!(snap.error.is_none() && snap.uptime == 90_073, "{snap:?}");

    // a window that closes while there are two ends both
    s.renew_at = Instant::now();
    let fourth = cmd.child();
    third.stdout(sample(14).as_bytes());
    assert_eq!(s.sample(true).uptime, 90_075);
    assert!(s.coming.is_some() && started() == 5);
    drop(s);
    third.wait_killed();
    fourth.wait_killed();
}

#[test]
fn a_failure_says_why_and_another_start_waits() {
    let cmd = FakeStreamCmd::new();
    let mut s = sampler(&cmd, &open(), LONG);
    let child = cmd.child();
    child.stderr(b"'powershell'\xc0\xba(\xb4\xc2) \xb3\xbb\xba\xce");
    child.end(Some(9009));
    let why = s.sample(true).error.unwrap();
    assert!(why.contains("9009") && !why.contains('\u{fffd}'), "{why}");
    let next = cmd.child();
    assert_eq!(s.sample(true).error, Some(why), "the same, at once");
    assert_eq!(cmd.argvs.lock().unwrap().len(), 1, "nothing started");
    drop(next);

    // a policy of the server, in words
    let cmd = FakeStreamCmd::new();
    let mut s = sampler(&cmd, &open(), LONG);
    cmd.child().end(Some(LIMITED));
    assert_eq!(s.sample(true).error, Some(not_run(Some(LIMITED))));

    // with the wait over it starts again, and the next sample is a first one
    let cmd = FakeStreamCmd::new();
    let mut s = sampler(&cmd, &open(), Duration::ZERO);
    let child = cmd.child();
    child.stdout(sample(0).as_bytes());
    assert!(s.sample(true).error.is_none());
    child.end(Some(0));
    assert!(s.sample(true).error.is_some());
    let child = cmd.child();
    child.stdout(sample(2).as_bytes());
    let back = s.sample(true);
    assert!(back.error.is_none() && !back.measured, "{back:?}");
    // ssh's own failure
    child.end(Some(255));
    let lost = crate::session::disconnected_msg().to_string();
    assert_eq!(s.sample(true).error, Some(lost));
}

#[test]
fn a_server_that_says_nothing_is_given_up_and_a_closed_window_at_once() {
    let cmd = FakeStreamCmd::new();
    let child = cmd.child();
    let soon = Duration::from_millis(30);
    let mut s = sampler(&cmd, &open(), LONG).with_limits(soon, LONG, LONG);
    let timeout = crate::session::timeout_msg().to_string();
    assert_eq!(s.sample(true).error, Some(timeout));
    child.wait_killed();

    let (cmd, closed) = (FakeStreamCmd::new(), open());
    let child = cmd.child();
    let started = cmd.entered();
    let mut s = sampler(&cmd, &closed, LONG);
    let run = std::thread::spawn(move || s.sample(true).error);
    started.recv_timeout(LONG).unwrap();
    closed.store(true, Ordering::SeqCst);
    let cancelled = crate::session::cancelled_msg().to_string();
    assert_eq!(run.join().unwrap(), Some(cancelled));
    child.wait_killed();
}

#[test]
fn only_a_windows_server_is_asked() {
    let cmd = FakeStreamCmd::new();
    let refused = |s: &RemoteSession| s.windows_stream("powershell").err().unwrap().message();
    let no_sh = crate::session::no_sh_msg();
    assert_eq!(refused(&session(&cmd, "/srv")), no_sh, "an SFTP account");
    assert_eq!(refused(&cmd.session()), no_sh, "one with sh");
    let fs = FakeFs::new("/C:/u", &[("/C:/u/a", Node::File(Vec::new()))]);
    let files_only = RemoteSession::new_sftp(
        "win".into(),
        cmd.session().target.clone(),
        Arc::clone(&cmd) as Arc<dyn Cmd>,
        fs.connect().unwrap(),
        true,
        b"/C:/u".to_vec(),
    );
    assert_eq!(refused(&files_only.files_only()), no_sh, "SFTP on Windows");
    let windows = session(&cmd, "/C:/Users/me");
    windows.set_alive(false);
    assert_eq!(refused(&windows), crate::session::disconnected_msg());
    assert!(cmd.argvs.lock().unwrap().is_empty());
}

/// The script itself, in this computer's Windows PowerShell: it answers what
/// the parser reads, and it is gone once its stdin closes, even when the
/// reading hangs.
#[cfg(windows)]
#[test]
fn windows_powershell_answers_the_script_and_ends_with_its_stdin() {
    let (out, ended) = run_here(SCRIPT, "@@hdir:end", false);
    assert!(ended, "it goes on without a stdin");
    let text = String::from_utf8(out.clone()).expect("UTF-8");
    assert!(!text.contains("@@hdir:failed"), "{text}");
    let s = parse(&out).unwrap();
    assert!(s.raw.mem_total > s.raw.mem_used && s.raw.mem_used > 0);
    assert!(s.raw.cpu.len() > 1 && s.raw.uptime > 0, "{:?}", s.raw.cpu);
    let system = std::env::var("SystemDrive").unwrap();
    assert!(s.raw.disks.iter().any(|d| d.mount.starts_with(&system)));
    // this process, and one that a plain login may not open
    for pid in [std::process::id(), 4] {
        let at = s.raw.procs.iter().position(|p| p.pid == pid).unwrap();
        assert!(s.ticks[at].is_some(), "{pid}");
        if pid != 4 {
            assert!(s.starts[at].is_some());
        }
    }

    // the PowerShell was started by this process
    assert!(s.own.len() > 1 && s.own[1..].contains(&std::process::id()));

    let read = "S 'net' {";
    assert_eq!(SCRIPT.matches(read).count(), 1);
    let hangs = format!("$o.Flush();{read}[Threading.Thread]::Sleep(-1);");
    let (_, ended) = run_here(&SCRIPT.replace(read, &hangs), "@@hdir:clock", true);
    assert!(ended, "a read that hangs keeps it");
}

#[cfg(windows)]
#[test]
fn windows_powershell_ends_with_the_stdin_of_sshd_or_when_its_time_is_up() {
    let (out, ended) = run_here(SCRIPT, "@@hdir:end", true);
    assert!(ended && parse(&out).is_ok(), "it goes on without a stdin");

    // its output ends while the stdin is still open
    let wait = format!("Wait({})", LIFE.as_millis());
    assert_eq!(SCRIPT.matches(&wait).count(), 1);
    let (_, ended) = run_here(&SCRIPT.replace(&wait, "Wait(1)"), "never", true);
    assert!(ended);
}

/// A stdin as sshd on Windows makes it, and the end that closes it.
#[cfg(windows)]
pub(crate) fn overlapped() -> (std::os::windows::io::OwnedHandle, std::fs::File) {
    use std::os::windows::{fs::OpenOptionsExt, io::FromRawHandle};
    use std::sync::atomic::AtomicU32;
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_OVERLAPPED, PIPE_ACCESS_OUTBOUND};
    use windows_sys::Win32::System::Pipes::{CreateNamedPipeW, PIPE_REJECT_REMOTE_CLIENTS};
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let n = NEXT.fetch_add(1, Ordering::SeqCst);
    let name = format!(r"\\.\pipe\hdir-test-{}-{n}", std::process::id());
    let wide: Vec<u16> = name.encode_utf16().chain([0]).collect();
    // SAFETY: the name ends with a zero, and there are no security attributes.
    let ours = unsafe {
        CreateNamedPipeW(
            wide.as_ptr(),
            PIPE_ACCESS_OUTBOUND,
            PIPE_REJECT_REMOTE_CLIENTS,
            1,
            64,
            64,
            0,
            std::ptr::null(),
        )
    };
    assert_ne!(ours, INVALID_HANDLE_VALUE);
    // SAFETY: a handle that was just made and belongs to nobody else.
    let ours = unsafe { std::os::windows::io::OwnedHandle::from_raw_handle(ours) };
    let theirs = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OVERLAPPED)
        .open(name)
        .unwrap();
    (ours, theirs)
}

/// Run `script` until it says the line `until`, then close its stdin: what it
/// said, and whether it ended. `sshd`: the stdin is a pipe as sshd's.
#[cfg(windows)]
pub(crate) fn run_here(script: &str, until: &str, sshd: bool) -> (Vec<u8>, bool) {
    use std::io::{BufRead, BufReader};
    use std::process::{Command, Stdio};
    let command = encoded(script);
    let mut words = command.split(' ');
    let (ours, stdin) = match sshd {
        true => {
            let (ours, theirs) = overlapped();
            (Some(ours), Stdio::from(theirs))
        }
        false => (None, Stdio::piped()),
    };
    let mut child = Command::new(words.next().unwrap())
        .args(words)
        .stdin(stdin)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap());
    let (said, heard) = std::sync::mpsc::channel();
    let until = until.to_string();
    std::thread::spawn(move || {
        let mut out = Vec::new();
        while lines.read_until(b'\n', &mut out).is_ok_and(|n| n > 0) {
            if out.trim_ascii_end().ends_with(until.as_bytes()) {
                break;
            }
        }
        let _ = said.send(out);
        // (its output stays open and is read until it ends)
        let _ = std::io::copy(&mut lines, &mut std::io::sink());
    });
    let out = heard.recv_timeout(Duration::from_secs(180));
    drop((child.stdin.take(), ours));
    let deadline = Instant::now() + LONG;
    let mut ended = false;
    while !ended && Instant::now() < deadline {
        ended = child.try_wait().unwrap().is_some();
        std::thread::sleep(Duration::from_millis(20));
    }
    let _ = child.kill();
    let _ = child.wait();
    (out.expect("it said nothing"), ended)
}
