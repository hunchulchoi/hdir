use super::*;
use crate::monitor_windows::encoded;
use crate::netinfo::Kind;
use crate::session::Cmd;
use crate::sftp_fake::{FakeFs, Node};
use crate::testutil::{FakeStreamCmd, sftp_session_on};

const LONG: Duration = Duration::from_secs(60);

// Only documentation addresses, locally administered MACs and made-up names.

/// A computer with a network card, a VPN that covers the way outside, a card
/// that is off and the loopback.
pub(crate) const NET_ANSWER: &str = "@@hdir:net\n\
a\t53\t1\t1280\t\t7000\t900\t회사 VPN\n\
u\t198.51.100.7/32\n\
u\tfe80::7%9/64\n\
d\t198.51.100.53\n\
a\t6\t1\t1500\t02-00-00-00-00-01\t5000\t600\t이더넷\t2\n\
u\tfe80::1%12/64\n\
u\t192.0.2.23/24\n\
u\t2001:db8::23/64\n\
g\t192.0.2.1\n\
g\tfe80::fe%12\n\
d\t192.0.2.53\n\
d\t2001:db8::53\n\
a\t71\t0\t1500\t02-00-00-00-00-02\t0\t0\tWi-Fi\n\
u\t192.0.2.99/24\n\
d\t203.0.113.53\n\
a\t24\t1\t-1\t\t\t\tLoopback Pseudo-Interface 1\n\
u\t::1/128\n\
u\t127.0.0.1/8\n\
w\t198.51.100.7\n\
w\t2001:db8::23\n\
@@hdir:end\n";

pub(crate) const SYS_ANSWER: &str = "@@hdir:host\nSRV-DEMO\n\
@@hdir:os\nProductName=Windows 10 Pro\nDisplayVersion=99H9\nCurrentBuild=22001\nUBR=77\n\
InstallationType=Client\n\
@@hdir:arch\nAMD64\n\
@@hdir:up\n273900\n\
@@hdir:zone\n-210\t시험 표준시\n\
@@hdir:cpu\n8\t2400\tExample CPU 100\n\
@@hdir:mem\n8589934592\t2147483648\n\
@@hdir:user\ndemo\n\
@@hdir:shell\n\
@@hdir:locale\nko-KR\n\
@@hdir:swap\n256\t1024\t4096\n\
@@hdir:disk\nC:\\\t1000\t400\tNTFS\t시스템\nD:\\\t0\t0\t\t\n\
@@hdir:clock\n2026-12-30T23:41:07\n\
@@hdir:end\n";

fn session(cmd: &Arc<FakeStreamCmd>) -> Arc<RemoteSession> {
    let fs = FakeFs::new("/C:/u", &[("/C:/u/a", Node::File(Vec::new()))]);
    sftp_session_on(Arc::clone(cmd) as Arc<dyn Cmd>, &fs)
}

#[test]
fn the_adapters_have_what_was_said_of_them() {
    let info = parse_net(NET_ANSWER.replace('\n', "\r\n").as_bytes()).unwrap();
    let named = |n: &str| info.ifaces.iter().find(|i| i.name == n).unwrap();
    let card = named("이더넷\t2");
    assert_eq!(
        (card.kind, card.up, card.mtu),
        (Kind::Ethernet, true, Some(1500))
    );
    assert_eq!(card.mac.as_deref(), Some("02:00:00:00:00:01"));
    assert_eq!((card.rx_total, card.tx_total), (Some(5000), Some(600)));
    assert_eq!(card.main_addr().unwrap().cidr(), "192.0.2.23/24");
    assert_eq!((card.v4.len(), card.v6.len()), (1, 2));
    let vpn = named("회사 VPN");
    assert_eq!((vpn.kind, vpn.mac.as_deref()), (Kind::Virtual, None));
    assert!(!named("Wi-Fi").up);
    let lo = named("Loopback Pseudo-Interface 1");
    assert_eq!((lo.kind, lo.mtu, lo.rx_total), (Kind::Loopback, None, None));

    // the way outside: over the VPN, which has no router; the other family
    // by the router of the card
    let ways: Vec<_> = (info.gateways.iter())
        .map(|g| (g.iface.as_str(), g.addr.as_ref().map(|a| a.zoned())))
        .collect();
    assert_eq!(
        ways,
        [
            ("회사 VPN", None),
            ("이더넷\t2", Some("fe80::fe%12".to_string()))
        ]
    );
    // those of the adapters that are up, the way outside first
    let dns: Vec<_> = info.dns.iter().map(|a| a.zoned()).collect();
    assert_eq!(dns, ["198.51.100.53", "192.0.2.53", "2001:db8::53"]);
    assert_eq!(info.ifaces[0].name, "이더넷\t2");
}

/// A card that is off keeps its address, which another may have by now.
#[test]
fn the_way_outside_is_not_over_an_adapter_that_is_off() {
    let off = "a\t6\t0\t1500\t\t0\t0\told card\nu\t198.51.100.7/24\ng\t198.51.100.1\n";
    let twice = NET_ANSWER.replace("@@hdir:net\n", &format!("@@hdir:net\n{off}"));
    let info = parse_net(twice.as_bytes()).unwrap();
    assert_eq!(info.ifaces.len(), 5);
    let way = &info.gateways[0];
    assert_eq!((way.iface.as_str(), &way.addr), ("회사 VPN", &None));
}

#[test]
fn a_server_without_a_way_outside_has_no_gateway() {
    let off = NET_ANSWER.replace("w\t198.51.100.7\nw\t2001:db8::23\n", "");
    assert_ne!(off, NET_ANSWER);
    assert_eq!(parse_net(off.as_bytes()).unwrap().gateways, []);
}

#[test]
fn a_cut_or_wrong_answer_is_an_error_and_a_strange_line_is_passed_over() {
    for whole in [NET_ANSWER, "", "@@hdir:end\n"] {
        let cut = whole.replace("@@hdir:end\n", "");
        assert!(parse_net(cut.as_bytes()).is_err());
    }
    assert!(parse_net(b"@@hdir:end\n").is_err());
    let cut = SYS_ANSWER.replace("@@hdir:end\n", "");
    assert!(parse_sys(cut.as_bytes()).is_err());
    assert!(parse_sys(b"@@hdir:end\n").is_err());

    // a user, or an adapter, that is called as the last line is
    let named = SYS_ANSWER.replace("demo\n", "@@hdir:end\n");
    assert!(parse_sys(named.as_bytes()).is_ok());
    let cut = named.strip_suffix("@@hdir:end\n").unwrap();
    assert!(parse_sys(cut.as_bytes()).is_err());

    // the address after an adapter that is not taken is not the one's before
    let long = "x".repeat(MOST_NAME + 1);
    let strange = format!(
        "@@hdir:net\nu\t192.0.2.8/24\na\t6\t1\t1500\t\t1\t2\tone\nnonsense\nu\tnot an address\n\
         a\t6\t1\t1500\t\t1\t2\t{long}\nu\t192.0.2.9/24\na\t6\nu\t192.0.2.10/24\n@@hdir:end\n"
    );
    let info = parse_net(strange.as_bytes()).unwrap();
    assert_eq!(info.ifaces.len(), 1);
    assert_eq!(info.ifaces[0].addrs().count(), 0);

    let many: String = (0..MOST_ADAPTERS + 5)
        .map(|n| format!("a\t6\t1\t1500\t\t1\t2\tnet{n}\n"))
        .collect();
    let info = parse_net(format!("@@hdir:net\n{many}@@hdir:end\n").as_bytes()).unwrap();
    assert_eq!(info.ifaces.len(), MOST_ADAPTERS);
}

fn value(info: &SysInfo, label: &str) -> String {
    let row = info.rows.iter().find(|r| r.label_en == label);
    row.unwrap_or_else(|| panic!("no {label}")).value.clone()
}

#[test]
fn the_system_is_described_from_the_answer() {
    let info = parse_sys(SYS_ANSWER.replace('\n', "\r\n").as_bytes()).unwrap();
    for (label, want) in [
        ("Hostname", "SRV-DEMO"),
        // the registry goes on saying 10
        ("OS", "Windows 11 Pro 99H9"),
        ("Kernel", "Windows NT 10.0.22001.77"),
        ("Architecture", "AMD64"),
        ("Uptime", &format_uptime(273_900)),
        ("Timezone", "시험 표준시 -0330"),
        ("System time", "2026-12-30 23:41:07 (수)"),
        ("Model", "Example CPU 100"),
        ("Frequency", "2400 MHz"),
        ("RAM", "6.0G / 8.0G"),
        ("Swap", "1.0M / 4.0M"),
        ("User", "demo"),
        ("Shell", "cmd.exe"),
        ("Locale", "ko-KR"),
    ] {
        assert_eq!(value(&info, label), want, "{label}");
    }
    assert!(value(&info, "Cores").starts_with('8'));
    assert!(matches!(
        info.clock,
        Some(crate::sysinfo_tab::MachineClock::Ahead(_))
    ));
    let DiskStatus::Ready(disks) = info.disks else {
        panic!("{:?}", info.disks);
    };
    assert_eq!(disks.len(), 1);
    assert_eq!((disks[0].mount.as_str(), disks[0].used), ("C:\\", 600));
    assert_eq!(disks[0].fs_type, "NTFS");

    let server = SYS_ANSWER.replace("Windows 10 Pro", "Windows Server 2099 Standard");
    let info = parse_sys(server.as_bytes()).unwrap();
    assert_eq!(value(&info, "OS"), "Windows Server 2099 Standard 99H9");
    let core = server.replace("=Client", "=Server Core");
    let core = core.replace("DisplayVersion=99H9", "DisplayVersion=");
    let info = parse_sys(core.as_bytes()).unwrap();
    assert_eq!(
        value(&info, "OS"),
        "Windows Server 2099 Standard (Server Core)"
    );
    let old = SYS_ANSWER.replace("22001", "19999");
    let info = parse_sys(old.as_bytes()).unwrap();
    assert_eq!(value(&info, "OS"), "Windows 10 Pro 99H9");
}

/// What is missing is said to be, and the rest shows.
#[test]
fn a_part_that_the_server_could_not_say_is_not_known() {
    let few = "@@hdir:host\nSRV\n@@hdir:swap\n@@hdir:end\n";
    let info = parse_sys(few.as_bytes()).unwrap();
    assert_eq!(value(&info, "Hostname"), "SRV");
    for label in [
        "OS",
        "Kernel",
        "Uptime",
        "System time",
        "Timezone",
        "Cores",
        "RAM",
        "Shell",
    ] {
        assert_eq!(value(&info, label), unknown(), "{label}");
    }
    // (counters that could not be read, with and without the heading)
    assert_eq!(value(&info, "Swap"), unknown());
    let info = parse_sys(few.replace("@@hdir:swap\n", "").as_bytes()).unwrap();
    assert_eq!(value(&info, "Swap"), unknown());
    let without = few.replace("swap\n", "swap\n0\t0\t0\n");
    let info = parse_sys(without.as_bytes()).unwrap();
    assert_eq!(value(&info, "Swap"), t("없음", "none"));
    for zone in [i32::MIN, i32::MAX, 24 * 60, -24 * 60] {
        let wrong = SYS_ANSWER.replace("\n-210\t", &format!("\n{zone}\t"));
        let info = parse_sys(wrong.as_bytes()).unwrap();
        assert_eq!(value(&info, "Timezone"), unknown(), "{zone}");
    }
    // the disks took too long: said, and nothing is waited for any more
    assert_eq!(info.disks, DiskStatus::TimedOut);
}

#[test]
fn a_look_runs_its_script_once_and_tells_a_failure() {
    let cmd = FakeStreamCmd::new();
    let (session, looks, readers) = (session(&cmd), Looks::default(), Arc::default());
    let net = net_source(&session, &looks, &readers);
    let mut sys = sys_source(&session, &looks, &readers);
    let child = cmd.child();
    child.stdout(NET_ANSWER.as_bytes());
    child.end(Some(0));
    assert_eq!(net().recv_timeout(LONG).unwrap().unwrap().ifaces.len(), 4);
    let child = cmd.child();
    child.stdout(SYS_ANSWER.as_bytes());
    child.end(Some(0));
    let SysInfoMsg::Base(Ok(info)) = sys().recv_timeout(LONG).unwrap() else {
        panic!("no answer");
    };
    assert_eq!(value(&info, "User"), "demo");
    let sent: Vec<_> = (cmd.argvs.lock().unwrap().iter())
        .map(|a| a.last().unwrap().clone())
        .collect();
    assert_eq!(sent, [encoded(NET), encoded(SYS)]);

    cmd.child().end(Some(1));
    assert!(net().recv_timeout(LONG).unwrap().unwrap_err().contains('1'));
    cmd.child().end(Some(77));
    let why = net().recv_timeout(LONG).unwrap().unwrap_err();
    assert_eq!(why, crate::monitor_windows::not_run(Some(77)));
    assert!(!why.contains("77"), "{why}");
    cmd.child().end(Some(1));
    let got = sys().recv_timeout(LONG).unwrap();
    assert!(matches!(got, SysInfoMsg::Base(Err(_))));
}

/// Leaving the tab and closing the window both end the command, which ends
/// the PowerShell on the server.
#[test]
fn a_look_that_is_stopped_ends_its_command_and_the_next_one_runs() {
    let cmd = FakeStreamCmd::new();
    let (session, looks, readers) = (session(&cmd), Looks::default(), Arc::default());
    let net = net_source(&session, &looks, &readers);
    let begun = |n: usize| {
        let deadline = std::time::Instant::now() + LONG;
        while cmd.argvs.lock().unwrap().len() < n {
            assert!(std::time::Instant::now() < deadline, "not started");
            std::thread::sleep(Duration::from_millis(2));
        }
    };
    let first = cmd.child();
    let answer = net();
    begun(1);
    looks.stop();
    first.wait_killed();
    // (and not because its time was up)
    let cancelled = crate::session::cancelled_msg();
    let why = |answer: Receiver<Collected>| answer.recv_timeout(LONG).unwrap().unwrap_err();
    assert_eq!(why(answer), cancelled);

    // one that is stopped before it begins does not log in
    let (closed, sent) = (AtomicBool::new(true), cmd.argvs.lock().unwrap().len());
    let got = crate::ports_windows::look(&session, NET, &closed);
    assert_eq!(got.err().as_deref(), Some(cancelled));
    assert_eq!(cmd.argvs.lock().unwrap().len(), sent);

    let second = cmd.child();
    let answer = net();
    begun(2);
    second.stdout(NET_ANSWER.as_bytes());
    second.end(Some(0));
    assert!(answer.recv_timeout(LONG).unwrap().is_ok());

    let third = cmd.child();
    let answer = net();
    begun(3);
    drop(looks);
    third.wait_killed();
    assert_eq!(why(answer), cancelled);
}

/// Everything of `script` that could do more than read, and all of it.
fn only(script: &str, allowed: &[&str]) {
    let mut s = script.to_lowercase();
    for a in allowed {
        assert_eq!(s.matches(a).count(), 1, "{a}");
        s = s.replace(a, "");
    }
    for bad in [
        "set-",
        "remove-",
        "stop-",
        "start-",
        "new-",
        "out-",
        "add-",
        "invoke-",
        "kill",
        "delete",
        "write-",
        ">",
        "import-",
        "install-",
        "io.file",
        "registry",
        "socket",
        "send",
        "setvalue",
        "createsubkey",
        "get-",
        "&'",
        "wmi",
        "cim",
    ] {
        assert!(!s.contains(bad), "{bad}");
    }
    // Windows PowerShell 5.1 reads a script without a mark in the code page
    // of the computer
    assert!(script.is_ascii());
    // cmd takes 8191; sshd puts its own `cmd.exe /c "…"` around it
    let line = encoded(script).len();
    assert!(line < 7900, "{line}");
}

#[test]
fn the_scripts_only_read_and_fit_into_cmds_line() {
    let own_end = "[diagnostics.process]::getcurrentprocess().kill()";
    let own_stdin = "[io.filestream]::new($i.gettype().getfield('_handle',36).getvalue($i).dangerousgethandle(),'read',$false,1,$true)";
    // a datagram socket that is connected and closed: Windows looks for the
    // way in its own table, and nothing is sent
    let way = "$k=[net.sockets.socket]::new($d.addressfamily,'dgram','udp')\n\
               $k.connect($d,9)\nw \"w$t$($k.localendpoint.address)\"\n$k.close()";
    only(&NET.replace('\r', ""), &[own_end, own_stdin, way]);
    // (`OpenSubKey` of one word opens for reading)
    only(
        SYS,
        &[
            own_end,
            own_stdin,
            "$r=[microsoft.win32.registry]::localmachine",
        ],
    );
    assert_eq!(
        SYS.matches("OpenSubKey('").count(),
        SYS.matches("OpenSubKey(").count()
    );
    for part in SYS.split("OpenSubKey('").skip(1) {
        let (_, after) = part.split_once('\'').unwrap();
        assert!(after.starts_with(')'), "{after}");
    }
    let life = format!(".Wait({})", LIFE.as_millis());
    for script in [NET, SYS] {
        assert_eq!(script.matches(&life).count(), 1);
    }
}

/// The scripts themselves, in this computer's Windows PowerShell.
#[cfg(windows)]
mod here {
    use super::*;
    use crate::monitor_windows::tests::{overlapped, run_here};
    use std::process::{Command, Stdio};

    /// Its whole answer while its stdin stays open, as sshd's does.
    fn answer_of(script: &str) -> Vec<u8> {
        let command = encoded(script);
        let mut words = command.split(' ');
        let (ours, theirs) = overlapped();
        let out = Command::new(words.next().unwrap())
            .args(words)
            .stdin(Stdio::from(theirs))
            .output()
            .unwrap();
        drop(ours);
        assert_eq!(out.status.code(), Some(0));
        out.stdout
    }

    #[test]
    fn the_network_script_says_what_windows_tells_us_here() {
        let out = answer_of(NET);
        let info = parse_net(&out).unwrap();
        // (a VPN may have its router in the routes only)
        let routed =
            (crate::netinfo_win::collect().unwrap().gateways.iter()).any(|g| g.addr.is_some());
        assert!(!routed || out.windows(3).any(|w| w == b"\ng\t"));
        let lo = info.ifaces.iter().find(|i| i.kind == Kind::Loopback);
        let lo = lo.unwrap_or_else(|| panic!("no loopback"));
        assert!(lo.up && lo.v4.iter().any(|a| a.cidr() == "127.0.0.1/8"));
        // the same as the calls of this computer say; read again where an
        // address changed between the two
        let seen = |info: &Info| {
            let mut all: Vec<_> = (info.ifaces.iter())
                .filter(|i| i.up)
                .map(|i| (i.name.clone(), i.kind, i.mac.clone(), i.v4.clone()))
                .collect();
            all.sort_by(|a, b| a.0.cmp(&b.0));
            // (which router of several is Windows' own choice)
            let ways: Vec<_> = info.gateways.iter().map(|g| g.iface.clone()).collect();
            (all, ways)
        };
        let both = || {
            let theirs = seen(&parse_net(&answer_of(NET)).unwrap());
            (theirs, seen(&crate::netinfo_win::collect().unwrap()))
        };
        let (mut theirs, mut own) = both();
        for _ in 0..4 {
            if theirs != own {
                (theirs, own) = both();
            }
        }
        assert_eq!(theirs, own);
    }

    #[test]
    fn the_system_script_says_what_windows_tells_us_here() {
        // (a disk that sleeps may take its time here)
        let script = SYS.replace("WaitOne(5000)", "WaitOne(30000)");
        assert_ne!(script, SYS);
        let info = parse_sys(&answer_of(&script)).unwrap();
        for row in &info.rows {
            // (a computer may have lost the counters that tell the page file)
            let may = row.label_en == "Swap";
            assert!(may || row.value != unknown(), "{}", row.label_en);
        }
        let name = std::env::var("COMPUTERNAME").unwrap();
        // (that one is cut at 15 characters)
        let whole = value(&info, "Hostname").to_uppercase();
        assert!(whole.starts_with(&name.to_uppercase()), "{whole}");
        assert!(value(&info, "OS").starts_with("Windows "));
        let DiskStatus::Ready(disks) = info.disks else {
            panic!("{:?}", info.disks);
        };
        let system = std::env::var("SystemDrive").unwrap();
        assert!(disks.iter().any(|d| d.mount.starts_with(&system)));
    }

    /// What a policy of the server does, put on this one run.
    #[test]
    fn a_powershell_with_a_part_of_its_language_says_so() {
        let limit = "$ExecutionContext.SessionState.LanguageMode='ConstrainedLanguage'\n";
        for script in [NET, SYS, crate::monitor_windows::SCRIPT] {
            let command = encoded(&format!("{limit}{script}"));
            let mut words = command.split(' ');
            let out = Command::new(words.next().unwrap())
                .args(words)
                .stdin(Stdio::null())
                .output()
                .unwrap();
            assert_eq!(out.status.code(), Some(crate::monitor_windows::LIMITED));
        }
    }

    /// Where the stdin is not as sshd's, no `FileStream` can be made of it. What
    /// was made of one by then must not close the stdin when it is cleared
    /// away: the script would take that for the end and answer nothing. Nor may
    /// the console's stream, which nobody holds once there is a `FileStream`.
    #[test]
    fn what_is_cleared_away_leaves_the_stdin_open() {
        for script in [NET, SYS, crate::monitor_windows::SCRIPT] {
            let script = script.replace('\r', "");
            let made = ",1,$true)}catch{}\n";
            assert_eq!(script.matches(made).count(), 1);
            let clear = "[GC]::Collect();[GC]::WaitForPendingFinalizers()\n";
            let read = "try{[void]$i.ReadAsync(";
            assert!(script.contains(&format!("{made}{read}")));
            // (once before the read begins, and while it waits)
            let script = script.replace(made, &format!("{made}{clear}"));
            let end = script.rfind("$o.WriteLine('@@hdir:end')");
            let end = end.or_else(|| script.rfind("W '@@hdir:end'")).unwrap();
            let script = format!("{}{clear}{}", &script[..end], &script[end..]);
            for sshd in [false, true] {
                let (out, ended) = run_here(&script, "@@hdir:end", sshd);
                let said = String::from_utf8_lossy(&out);
                // (not what it said: the addresses of this computer are in it)
                let whole = said.trim_end().ends_with("@@hdir:end");
                assert!(whole, "sshd {sshd}: it ended after {} bytes", out.len());
                assert!(ended, "sshd {sshd}: it goes on without a stdin");
            }
        }
    }

    #[test]
    fn a_script_ends_with_its_stdin_or_when_its_time_is_up() {
        let life = format!(".Wait({})", LIFE.as_millis());
        for (script, last) in [(NET, "W '@@hdir:end'"), (SYS, "S 'mem' {")] {
            assert_eq!(script.matches(last).count(), 1);
            let hangs = "$o.WriteLine('@@hangs');$o.Flush();[Threading.Thread]::Sleep(-1);";
            let script = script.replace(last, &format!("{hangs}{last}"));
            let (_, ended) = run_here(&script, "@@hangs", true);
            assert!(ended, "it goes on without a stdin");
            // its output ends while the stdin is still open
            let (_, ended) = run_here(&script.replace(&life, ".Wait(1)"), "never", true);
            assert!(ended, "it goes on for ever");
        }
    }
}

/// Windows' sshd ends a session two seconds after its program has: an answer
/// that is here as a whole is not held up by that, nor is the clock in it.
#[test]
fn an_answer_that_is_whole_does_not_wait_for_the_end_of_the_session() {
    let cmd = FakeStreamCmd::new();
    let (session, looks, readers) = (session(&cmd), Looks::default(), Arc::default());
    let mut sys = sys_source(&session, &looks, &readers);
    let (most, rest) = SYS_ANSWER.split_at(SYS_ANSWER.len() - "end\n".len());
    // (on a busy computer one of them may be late for another reason)
    let quick = (0..5).any(|_| {
        let child = cmd.child();
        // as the connection that several sessions share does
        child.hold_stderr();
        child.stdout(most.as_bytes());
        let got = sys();
        assert!(got.recv_timeout(Duration::from_millis(150)).is_err());
        let begun = std::time::Instant::now();
        child.stdout(rest.replace('\n', "\r\n").as_bytes());
        let SysInfoMsg::Base(Ok(info)) = got.recv_timeout(LONG).unwrap() else {
            panic!("no answer");
        };
        assert_eq!(value(&info, "User"), "demo");
        child.wait_killed();
        let quick = begun.elapsed() < Duration::from_secs(1);
        assert!(child.reaped(), "a killed ssh is left as a zombie");
        quick
    });
    assert!(quick);
}
