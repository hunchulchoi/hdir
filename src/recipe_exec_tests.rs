use super::*;

#[test]
fn the_last_lines_are_kept_without_what_moves_the_cursor() {
    let out = Output::default();
    for i in 0..MAX_LINES + 5 {
        out.push(format!("line {i}").as_bytes());
    }
    let lines = out.lines();
    assert_eq!(
        (lines.len(), out.count()),
        (MAX_LINES, MAX_LINES as u64 + 5)
    );
    assert_eq!(lines[0], "line 5");
    let last = |line: &str| {
        out.push(line.as_bytes());
        out.lines().pop().unwrap()
    };
    assert_eq!(
        last("\x1b[31mred\x1b[0m\x07 \x1b]0;title\x07end\r"),
        "red end"
    );
    // a bar that is drawn again and again: how it was in the end
    assert_eq!(last("10%\r50%\r100%"), "100%");
    assert_eq!(last("100%\r\r"), "100%");
    assert_eq!(last("한글"), "한글");
    assert!(last(&"x".repeat(100_000)).len() < 5_000);
    out.push(b"\xff\xfe");
    if cfg!(not(windows)) {
        assert_eq!(out.lines().pop().unwrap(), "\u{fffd}\u{fffd}");
    }
}

#[test]
fn the_shell_here_stops_at_a_failure_and_knows_the_names() {
    let env = [("HDIR_DATE".to_string(), OsString::from("a'b"))];
    let step = crate::recipes::Step::Run {
        command: String::new(),
        place: crate::recipes::Place::Local,
        timeout: Duration::ZERO,
        secret: vec!["TOKEN".into()],
    };
    let secrets = Secrets::read(&[step], |_| Some("q7-secret".into()));
    let argv = |shell: &str| local_argv(OsStr::new(shell), "x \"$HDIR_DATE\"", &env, &secrets);
    assert_eq!(argv("/bin/sh"), ["/bin/sh", "-ec", "x \"$HDIR_DATE\""]);
    // never the value itself
    let command = "$HDIR_DATE=$env:HDIR_DATE;$TOKEN=$env:TOKEN;x \"$HDIR_DATE\"";
    for shell in ["pwsh", "powershell.exe"] {
        assert_eq!(argv(shell), [shell, "-NoProfile", "-Command", command]);
    }
}

/// The real `sh`, in folders of the test's own; the server is this computer.
#[cfg(unix)]
mod commands {
    use super::*;
    use crate::recipes::Place;
    use crate::services::{Op, Scope};
    use crate::services_run::Unavailable;
    use std::path::Path;
    use std::sync::atomic::Ordering;
    use std::time::{Duration, Instant};

    const LONG: Duration = Duration::from_secs(60);

    fn hands(dir: &Path) -> Hands {
        let home = dir.join("server");
        let base = dir.join("here");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&base).unwrap();
        Hands {
            docker: Arc::new(crate::docker_run::Unavailable),
            session: crate::testutil::local_session(&home),
            services: Arc::new(Unavailable),
            base,
            of_folder: false,
            shell: "/bin/sh".into(),
            address: String::new(),
            rsync: "rsync".into(),
        }
    }

    fn run(place: Place, command: &str, timeout: Duration) -> Do {
        Do::Run {
            command: command.into(),
            place,
            timeout,
            env: vec![("HDIR_VERSION".into(), "a 'b' $(touch hacked)".into())],
            secrets: Default::default(),
        }
    }

    fn go(dir: &Path, what: &Do) -> (Went, Vec<String>) {
        let out = Output::default();
        let went = perform(what, &hands(dir), &AtomicBool::new(false), &out);
        (went, out.lines())
    }

    fn why(went: Went) -> String {
        match went {
            Went::Failed(why) => why,
            other => panic!("{other:?}"),
        }
    }

    fn code(code: i32) -> String {
        crate::tr!("종료 코드 {code}", "exit code {code}")
    }

    const BOTH: [Place; 2] = [Place::Local, Place::Remote];

    #[test]
    fn a_command_that_fails_is_not_followed_by_the_next_line() {
        let t = tempfile::tempdir().unwrap();
        for place in BOTH {
            let (went, lines) = go(t.path(), &run(place, "echo a\n(exit 5)\necho b", LONG));
            assert_eq!((why(went), lines), (code(5), vec!["a".into()]), "{place:?}");
        }
    }

    #[test]
    fn a_command_runs_in_its_folder_with_its_variables_and_nothing_to_read() {
        let t = tempfile::tempdir().unwrap();
        for (place, dir) in [(Place::Local, "here"), (Place::Remote, "server")] {
            let command = "pwd -P; printf '%s\\n' \"$HDIR_VERSION\"; echo; cat; echo err >&2";
            let (went, mut lines) = go(t.path(), &run(place, command, LONG));
            assert_eq!(went, Went::Done, "{lines:?}");
            let pwd = t.path().canonicalize().unwrap().join(dir);
            // (the two outputs of a command here are two pipes: "err" may be
            // read before the rest)
            let err = lines.iter().position(|l| l == "err").expect("err");
            lines.remove(err);
            let pwd = pwd.to_string_lossy();
            assert_eq!(lines, [&pwd, "a 'b' $(touch hacked)", ""], "{place:?}");
            assert_eq!(std::fs::read_dir(t.path().join(dir)).unwrap().count(), 0);
        }
    }

    fn secret(place: Place, command: &str, values: &[(&str, &str)]) -> Do {
        let step = crate::recipes::Step::Run {
            command: command.into(),
            place,
            timeout: LONG,
            secret: values.iter().map(|(n, _)| n.to_string()).collect(),
        };
        let find = |name: &str| {
            let it = values.iter().find(|(n, _)| *n == name);
            it.map(|(_, v)| OsString::from(v))
        };
        let Do::Run {
            command,
            place,
            timeout,
            env,
            ..
        } = run(place, command, LONG)
        else {
            unreachable!()
        };
        Do::Run {
            command,
            place,
            timeout,
            env,
            secrets: Secrets::read(&[step], find),
        }
    }

    const ODD: &str = "  a'b \"c\" $(touch hacked) \\n `x` 한글  ";

    #[test]
    fn a_secret_arrives_as_it_is_and_nothing_is_left_to_read() {
        let t = tempfile::tempdir().unwrap();
        for place in BOTH {
            let command = "printf '<%s>\\n' \"$TOKEN\" \"$OTHER\" \"$HDIR_VERSION\"; cat; env | grep -c '^TOKEN='";
            let what = secret(place, command, &[("TOKEN", ODD), ("OTHER", "x=y")]);
            let (went, lines) = go(t.path(), &what);
            assert_eq!(went, Went::Done, "{lines:?}");
            let odd = format!("<{ODD}>");
            let want = [&*odd, "<x=y>", "<a 'b' $(touch hacked)>", "1"];
            assert_eq!(lines, want, "{place:?}");
        }
    }

    /// Everybody on a computer sees the command lines of all of it.
    #[test]
    fn a_secret_is_on_no_command_line() {
        // (of no other run of these tests)
        let own = format!("{}-{:?}", std::process::id(), Instant::now());
        let own: String = own.chars().filter(|c| c.is_ascii_digit()).collect();
        for place in BOTH {
            let t = tempfile::tempdir().unwrap();
            let seen = t.path().join("seen");
            let at = crate::clipboard::quote_for_shell(&seen.to_string_lossy(), false);
            let command = format!("echo \"${{#TOKEN}}\"; ps -A -ww -o args= > {at}; : mark-{own}");
            let value = format!("value-{own}");
            let what = secret(place, &command, &[("TOKEN", &value)]);
            let (went, lines) = go(t.path(), &what);
            assert_eq!(went, Went::Done, "{lines:?}");
            assert_eq!(lines, [value.len().to_string()], "{place:?}");
            let seen = std::fs::read(&seen).unwrap();
            let seen = String::from_utf8_lossy(&seen);
            // the shell with this command was among them
            assert!(seen.contains(&format!("mark-{own}")), "{place:?}");
            assert!(!seen.contains(&value), "{place:?}");
        }
    }

    #[test]
    fn a_command_with_a_secret_is_ended_like_any_other() {
        let t = tempfile::tempdir().unwrap();
        for place in BOTH {
            let what = secret(
                place,
                "echo $TOKEN; sleep 60; echo no",
                &[("TOKEN", "abcd")],
            );
            let (hands, out) = (hands(t.path()), Output::default());
            let cancel = Arc::new(AtomicBool::new(false));
            let worker = {
                let (out, cancel) = (out.clone(), Arc::clone(&cancel));
                std::thread::spawn(move || perform(&what, &hands, &cancel, &out))
            };
            let start = Instant::now();
            while out.lines() != ["abcd"] {
                assert!(start.elapsed() < LONG, "{:?}", out.lines());
                std::thread::sleep(Duration::from_millis(3));
            }
            cancel.store(true, Ordering::Relaxed);
            assert!(matches!(worker.join().unwrap(), Went::Failed(_)));
            assert!(start.elapsed() < Duration::from_secs(30), "{place:?}");
            assert_eq!(out.lines(), ["abcd"]);
        }
    }

    #[test]
    fn what_a_command_writes_of_a_secret_is_blotted_out() {
        let t = tempfile::tempdir().unwrap();
        for place in BOTH {
            let what = secret(
                place,
                "echo \"got $TOKEN\"; printf 'a\\033[1mq7-sec\\033[0mret\\n'; printf '%3995s%s\\n' '' \"$TOKEN\"",
                &[("TOKEN", "q7-secret")],
            );
            let Do::Run { secrets, .. } = &what else {
                unreachable!()
            };
            let out = Output::without(secrets.clone());
            let went = perform(&what, &hands(t.path()), &AtomicBool::new(false), &out);
            assert_eq!(went, Went::Done);
            let lines = out.lines();
            assert_eq!(lines[..2], ["got ***", "a***"], "{place:?}");
            assert!(!lines[2].contains("q7"), "{:?}", lines[2].trim());
        }
    }

    /// What is taken out of a line to show it may be in the value itself.
    #[test]
    fn a_secret_with_odd_letters_in_it_is_blotted_out_too() {
        let step = crate::recipes::Step::Run {
            command: String::new(),
            place: Place::Local,
            timeout: LONG,
            secret: vec!["A".into(), "B".into()],
        };
        let value = |name: &str| match name {
            "A" => Some("q7\u{1b}[1m-first".into()),
            _ => Some("q7-one\rq7-other".into()),
        };
        let out = Output::without(Secrets::read(&[step], value));
        out.push("a q7\u{1b}[1m-first".as_bytes());
        out.push(b"b q7-one\rq7-other");
        assert_eq!(out.lines(), ["a ***", "b ***"]);
    }

    /// Else `sudo` would write "Password:" over hdir's screen, by way of
    /// `/dev/tty`, and stop there.
    #[test]
    fn a_command_here_has_a_session_of_its_own_without_the_terminal() {
        let t = tempfile::tempdir().unwrap();
        let (hands, out) = (hands(t.path()), Output::default());
        let cancel = Arc::new(AtomicBool::new(false));
        let worker = {
            let (out, cancel) = (out.clone(), Arc::clone(&cancel));
            let what = run(Place::Local, "echo $$; sleep 60", LONG);
            std::thread::spawn(move || perform(&what, &hands, &cancel, &out))
        };
        let start = Instant::now();
        let pid: i32 = loop {
            match out.lines().first().and_then(|l| l.parse().ok()) {
                Some(pid) => break pid,
                None => assert!(start.elapsed() < LONG, "{:?}", out.lines()),
            }
            std::thread::sleep(Duration::from_millis(3));
        };
        // SAFETY: only asks, about the process that was just started.
        let session = unsafe { libc::getsid(pid) };
        cancel.store(true, Ordering::Relaxed);
        worker.join().unwrap();
        assert_eq!(session, pid);
    }

    /// The name leads elsewhere since the person was asked.
    #[test]
    fn a_server_that_moved_is_told_from_one_that_did_not() {
        let t = tempfile::tempdir().unwrap();
        let mut hands = hands(t.path());
        assert_eq!(hands.moved(), None, "nobody was told where it is");
        hands.address = hands.session.address().unwrap();
        assert_eq!(hands.moved(), None);
        hands.address = "deploy@elsewhere:22".into();
        let why = hands.moved().unwrap();
        assert!(why.contains("deploy@elsewhere:22"), "{why}");
        assert!(why.contains(&hands.session.address().unwrap()), "{why}");
        // ssh does not say: nothing goes there either
        hands.session = crate::testutil::session(crate::testutil::FakeCmd::new(|_| {
            crate::testutil::fail(1, "no")
        }));
        assert_eq!(hands.moved().unwrap(), crate::recipe_text::no_address());
    }

    #[test]
    fn a_code_other_than_zero_is_a_failure_that_names_it() {
        let t = tempfile::tempdir().unwrap();
        for place in BOTH {
            let (went, lines) = go(t.path(), &run(place, "echo a; printf b; exit 7", LONG));
            assert_eq!(why(went), code(7));
            assert_eq!(lines, ["a", "b"], "{place:?}");
            // what it wrote is not repeated: it is on the screen, and the
            // reason goes into the record of failures
            let (went, _) = go(t.path(), &run(place, "echo geheim >&2; exit 1", LONG));
            assert!(!why(went).contains("geheim"));
            // sudo without a terminal
            let command = "echo 'sudo: a password is required' >&2; exit 1";
            let (went, _) = go(t.path(), &run(place, command, LONG));
            assert!(why(went).contains("sudo -n"));
        }
    }

    /// Until `file` grows no more, with the time it may take to begin.
    fn assert_ended(file: &Path) {
        let size = || std::fs::metadata(file).map_or(0, |m| m.len());
        assert!(size() > 0, "it never ran");
        let until = Instant::now() + Duration::from_secs(20);
        loop {
            let then = size();
            std::thread::sleep(Duration::from_millis(400));
            if size() == then {
                return;
            }
            assert!(Instant::now() < until, "it still runs");
        }
    }

    const BEAT: &str =
        "(i=0; while [ $i -lt 1200 ]; do i=$((i+1)); echo x >> beat; sleep 0.05; done) & sleep 60";

    #[test]
    fn a_command_that_takes_too_long_is_ended_with_what_it_started() {
        let t = tempfile::tempdir().unwrap();
        for (place, dir) in [(Place::Local, "here"), (Place::Remote, "server")] {
            let start = Instant::now();
            let (went, _) = go(t.path(), &run(place, BEAT, Duration::from_secs(2)));
            assert!(why(went).contains("2s"), "{place:?}");
            assert!(start.elapsed() < Duration::from_secs(30));
            assert_ended(&t.path().join(dir).join("beat"));
        }
    }

    #[test]
    fn a_cancel_ends_it_too() {
        let t = tempfile::tempdir().unwrap();
        for (place, dir) in [(Place::Local, "here"), (Place::Remote, "server")] {
            let cancel = Arc::new(AtomicBool::new(false));
            let beat = t.path().join(dir).join("beat");
            let (c, b) = (Arc::clone(&cancel), beat.clone());
            let later = std::thread::spawn(move || {
                let until = Instant::now() + Duration::from_secs(20);
                // (`>>` makes the file before anything is in it)
                let empty = || std::fs::metadata(&b).map_or(0, |m| m.len()) == 0;
                while empty() && Instant::now() < until {
                    std::thread::sleep(Duration::from_millis(5));
                }
                c.store(true, Ordering::Relaxed);
            });
            let out = Output::default();
            let went = perform(&run(place, BEAT, LONG), &hands(t.path()), &cancel, &out);
            later.join().unwrap();
            assert_eq!(why(went), crate::session::cancelled_msg());
            assert_ended(&beat);
        }
    }

    /// `nohup server &`: the step is over when the command is.
    #[test]
    fn what_a_command_leaves_running_does_not_hold_the_step() {
        let t = tempfile::tempdir().unwrap();
        for (place, dir) in [(Place::Local, "here"), (Place::Remote, "server")] {
            let command = "(i=0; while [ ! -e stop ] && [ $i -lt 1200 ]; do i=$((i+1)); sleep 0.05; done; echo x > gone) & echo up";
            let start = Instant::now();
            let (went, lines) = go(t.path(), &run(place, command, LONG));
            assert_eq!((went, lines), (Went::Done, vec!["up".into()]), "{place:?}");
            assert!(start.elapsed() < Duration::from_secs(20));
            // it lives on, and ends by itself
            let dir = t.path().join(dir);
            assert!(!dir.join("gone").exists());
            std::fs::write(dir.join("stop"), "").unwrap();
            let until = Instant::now() + Duration::from_secs(20);
            while !dir.join("gone").exists() {
                assert!(Instant::now() < until, "it was ended with the step");
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }

    #[test]
    fn a_connection_that_breaks_is_no_success() {
        let t = tempfile::tempdir().unwrap();
        // the shell above the command is gone before it can say how it went
        let command = "kill -9 $PPID; sleep 5";
        let (went, _) = go(t.path(), &run(Place::Remote, command, LONG));
        assert!(!why(went).is_empty());
        let h = hands(t.path());
        h.session.set_alive(false);
        let out = Output::default();
        let what = run(Place::Remote, "echo a", LONG);
        let went = perform(&what, &h, &AtomicBool::new(false), &out);
        // (it never got there: nothing was done)
        assert!(matches!(went, Went::NotRun(_)), "{went:?}");
        assert!(out.lines().is_empty());
    }

    fn check(command: &str, timeout: Duration, every: Duration) -> Do {
        Do::CheckCommand {
            command: command.into(),
            timeout,
            every,
            env: Vec::new(),
        }
    }

    const SOON: Duration = Duration::from_millis(20);

    #[test]
    fn a_check_is_repeated_until_it_passes() {
        let t = tempfile::tempdir().unwrap();
        let command = "echo x >> tries; [ $(wc -l < tries) -ge 3 ]";
        assert_eq!(go(t.path(), &check(command, LONG, SOON)).0, Went::Done);
        let tries = std::fs::read_to_string(t.path().join("server/tries")).unwrap();
        assert_eq!(tries.lines().count(), 3);
    }

    #[test]
    fn a_check_never_takes_longer_than_its_whole_time() {
        let t = tempfile::tempdir().unwrap();
        for command in ["exit 4", "sleep 600"] {
            let start = Instant::now();
            let what = check(command, Duration::from_secs(1), Duration::from_millis(100));
            let why = why(go(t.path(), &what).0);
            assert!(why.contains("1s"), "{command}: {why}");
            assert!(start.elapsed() < Duration::from_secs(15), "{command}");
        }
        // no try that could not end in time any more
        let start = Instant::now();
        let what = check("exit 4", Duration::from_secs(20), Duration::from_secs(60));
        // (on a busy computer a shell alone takes half a second to start)
        assert!(why(go(t.path(), &what).0).contains(&code(4)));
        assert!(start.elapsed() < Duration::from_secs(20));
    }

    #[test]
    fn a_port_is_one_that_something_listens_on() {
        let t = tempfile::tempdir().unwrap();
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let what = |port| Do::CheckPort {
            port,
            timeout: Duration::from_secs(20),
            every: SOON,
        };
        let (went, _) = go(t.path(), &what(port));
        // (a container without ss, netstat and lsof says so at once)
        if let Went::Failed(why) = &went {
            assert!(why.contains("ss"), "{why}");
            return;
        }
        assert_eq!(went, Went::Done);
        drop(listener);
        let gone = Do::CheckPort {
            port,
            timeout: Duration::from_millis(200),
            every: SOON,
        };
        assert!(why(go(t.path(), &gone).0).contains(&port.to_string()));
    }

    #[test]
    fn a_service_is_restarted_as_the_services_window_does_it() {
        use crate::services_run::fake::Fake;
        let t = tempfile::tempdir().unwrap();
        let what = Do::Service {
            unit: "app.service".into(),
            op: Op::Restart,
            scope: Scope::System,
        };
        let go = |fake: Arc<Fake>| {
            let h = Hands {
                services: fake,
                ..hands(t.path())
            };
            perform(&what, &h, &AtomicBool::new(false), &Output::default())
        };
        let ok = || Fake::new(|_| crate::testutil::ok(""));
        assert_eq!(go(ok().as_root(Some(true))), Went::Done);
        // for the server's terminal: bare, it would be this computer's service
        let argv = "fake-tty sudo systemctl restart -- app.service";
        let argv = argv.split(' ').map(OsString::from).collect();
        assert_eq!(go(ok().as_root(Some(false))), Went::Terminal(argv));
        let failing = Fake::new(|_| crate::testutil::fail(5, "Unit app.service not found."));
        assert!(why(go(failing.as_root(Some(true)))).contains("app.service"));
    }

    const WEB: &str = "0123456789ab";

    fn ps(rows: &[(&str, &str)]) -> String {
        let row = |(id, names): &(&str, &str)| {
            format!("{{\"ID\":\"{id}\",\"Names\":\"{names}\",\"State\":\"running\"}}\n")
        };
        rows.iter().map(row).collect()
    }

    fn docker(fake: Arc<crate::docker_run::fake::Fake>, name: &str) -> (Went, Vec<String>) {
        let t = tempfile::tempdir().unwrap();
        let what = Do::Docker {
            name: name.into(),
            op: crate::docker::Op::Restart,
        };
        let h = Hands {
            docker: fake,
            ..hands(t.path())
        };
        let out = Output::default();
        let went = perform(&what, &h, &AtomicBool::new(false), &out);
        (went, out.lines())
    }

    #[test]
    fn a_container_is_found_by_its_whole_name_and_restarted_by_its_id() {
        use crate::docker_run::fake::Fake;
        let list = ps(&[
            ("aaaaaaaaaaaa", "web-old"),
            // (a linked one has a second name)
            (WEB, "db/web,web"),
            ("bbbbbbbbbbbb", "a-web"),
        ]);
        let fake = Fake::listing(&list);
        assert_eq!(docker(Arc::clone(&fake), "web").0, Went::Done);
        let calls = fake.calls.lock().unwrap().clone();
        assert_eq!(calls.len(), 2, "{calls:?}");
        assert_eq!(calls[0], crate::docker::ps_args());
        assert_eq!(calls[1], ["restart", "--", WEB]);
        for no in ["we", "WEB", "db", "old", WEB] {
            let fake = Fake::listing(&list);
            let (went, _) = docker(Arc::clone(&fake), no);
            // the name may have a value in it, and this is written down
            assert!(
                matches!(&went, Went::NotRun(why) if !why.contains(no)),
                "{went:?}"
            );
            assert_eq!(fake.calls.lock().unwrap().len(), 1, "{no}: only looked");
        }
    }

    #[test]
    fn a_container_that_does_not_do_it_fails_and_no_docker_did_nothing() {
        use crate::docker_run::fake::Fake;
        let failing = Fake::new(|a| match a[0].as_str() {
            "ps" => crate::testutil::ok(&ps(&[(WEB, "web")])),
            _ => crate::testutil::fail(1, "Error response from daemon: port is taken"),
        });
        assert!(why(docker(failing, "web").0).contains("port is taken"));
        for no in [
            crate::testutil::fail(127, ""),
            crate::testutil::fail(1, "permission denied while trying to connect"),
        ] {
            let fake = Fake::new(move |_| no.clone());
            let (went, _) = docker(Arc::clone(&fake), "web");
            assert!(matches!(went, Went::NotRun(_)), "{went:?}");
            assert_eq!(fake.calls.lock().unwrap().len(), 1);
        }
    }

    #[test]
    fn a_container_is_left_alone_once_the_step_was_ended() {
        use crate::docker_run::fake::Fake;
        let t = tempfile::tempdir().unwrap();
        let cancel = Arc::new(AtomicBool::new(false));
        let c = Arc::clone(&cancel);
        let fake = Fake::new(move |_| {
            c.store(true, Ordering::Relaxed);
            crate::testutil::ok(&ps(&[(WEB, "web")]))
        });
        let what = Do::Docker {
            name: "web".into(),
            op: crate::docker::Op::Stop,
        };
        let h = Hands {
            docker: fake.clone(),
            ..hands(t.path())
        };
        let went = perform(&what, &h, &cancel, &Output::default());
        assert!(matches!(went, Went::NotRun(_)), "{went:?}");
        assert_eq!(fake.calls.lock().unwrap().len(), 1);
    }

    /// Nothing was sent: it is not "done in part".
    #[test]
    fn a_connection_lost_after_the_look_leaves_the_container_alone() {
        use crate::docker_run::fake::Fake;
        let t = tempfile::tempdir().unwrap();
        let h = hands(t.path());
        let session = Arc::clone(&h.session);
        let fake = Fake::new(move |_| {
            session.set_alive(false);
            crate::testutil::ok(&ps(&[(WEB, "web")]))
        });
        let what = Do::Docker {
            name: "web".into(),
            op: crate::docker::Op::Restart,
        };
        let h = Hands {
            docker: fake.clone(),
            ..h
        };
        let went = perform(&what, &h, &AtomicBool::new(false), &Output::default());
        assert!(matches!(went, Went::NotRun(_)), "{went:?}");
        assert_eq!(fake.calls.lock().unwrap().len(), 1);
    }

    #[test]
    fn a_service_that_could_not_begin_is_told_from_one_that_failed() {
        use crate::services_run::fake::Fake;
        let t = tempfile::tempdir().unwrap();
        let go = |unit: &str, alive: bool, cancelled: bool, scope: Scope| {
            let fake = Fake::new(|_| crate::testutil::fail(5, "no")).as_root(Some(true));
            let what = Do::Service {
                unit: unit.into(),
                op: Op::Restart,
                scope,
            };
            let h = Hands {
                services: fake.clone(),
                ..hands(t.path())
            };
            h.session.set_alive(alive);
            let went = perform(&what, &h, &AtomicBool::new(cancelled), &Output::default());
            (went, fake.calls.lock().unwrap().len())
        };
        for scope in [Scope::User, Scope::System] {
            let (went, calls) = go("app.service", true, false, scope);
            assert!(matches!(went, Went::Failed(_)) && calls == 1, "{went:?}");
            for (unit, alive, cancelled) in [
                ("app.service", false, false),
                ("app.service", true, true),
                ("-x", true, false),
            ] {
                let (went, calls) = go(unit, alive, cancelled, scope);
                assert!(matches!(went, Went::NotRun(_)), "{went:?}");
                assert_eq!(calls, 0);
            }
        }
    }

    #[test]
    fn a_copy_and_a_log_are_not_done_here() {
        let t = tempfile::tempdir().unwrap();
        let log = Do::LogPath("/x".into());
        assert_eq!(go(t.path(), &log).0, Went::NotHere);
    }
}

/// Windows PowerShell, which every Windows has, without the person's profile.
#[cfg(windows)]
mod windows {
    use super::*;
    use crate::recipes::Place;
    use std::sync::atomic::Ordering;
    use std::time::{Duration, Instant};

    fn go(dir: &std::path::Path, command: &str, cancel: &AtomicBool) -> (Went, Vec<String>) {
        let hands = Hands {
            docker: Arc::new(crate::docker_run::Unavailable),
            session: crate::testutil::session(crate::testutil::FakeCmd::new(|_| {
                crate::testutil::fail(1, "not here")
            })),
            services: Arc::new(crate::services_run::Unavailable),
            base: dir.to_path_buf(),
            of_folder: false,
            shell: "powershell".into(),
            address: String::new(),
            rsync: "rsync".into(),
        };
        let what = Do::Run {
            command: command.into(),
            place: Place::Local,
            timeout: Duration::from_secs(120),
            env: vec![("HDIR_VERSION".into(), "a 'b' $(1+1); 한글".into())],
            secrets: {
                let step = crate::recipes::Step::Run {
                    command: String::new(),
                    place: Place::Local,
                    timeout: Duration::ZERO,
                    secret: vec!["Q7_TOKEN".into()],
                };
                Secrets::read(&[step], |_| Some("s3 'x' $(1+1)".into()))
            },
        };
        let out = Output::default();
        let went = perform(&what, &hands, cancel, &out);
        (went, out.lines())
    }

    #[test]
    fn a_command_has_its_folder_its_variables_and_its_code() {
        let t = tempfile::tempdir().unwrap();
        std::fs::write(t.path().join("here.txt"), "x").unwrap();
        let command = "if ($env:HDIR_VERSION -ceq ('a ''b'' $(1+1); ' + [char]0xD55C + [char]0xAE00)) { 'same' }; (Get-ChildItem).Name; exit 7";
        let (went, lines) = go(t.path(), command, &AtomicBool::new(false));
        assert!(
            matches!(&went, Went::Failed(why) if why.contains('7')),
            "{went:?}"
        );
        assert_eq!(lines, ["same", "here.txt"]);
        // as in the other shells, and as the document has it
        let (went, lines) = go(t.path(), "\"<$HDIR_VERSION>\"", &AtomicBool::new(false));
        assert_eq!(went, Went::Done);
        assert!(lines[0].starts_with("<a 'b' $(1+1); "), "{lines:?}");
        let command = "\"<$Q7_TOKEN>\"; \"<$env:Q7_TOKEN>\"";
        let (went, lines) = go(t.path(), command, &AtomicBool::new(false));
        assert_eq!(went, Went::Done);
        assert_eq!(lines, ["<s3 'x' $(1+1)>"; 2]);
        let (went, lines) = go(t.path(), "'ok'", &AtomicBool::new(false));
        assert_eq!((went, lines), (Went::Done, vec!["ok".into()]));
    }

    #[test]
    fn a_cancel_ends_it_with_what_it_started() {
        let t = tempfile::tempdir().unwrap();
        let beat = t.path().join("beat");
        let cancel = Arc::new(AtomicBool::new(false));
        let (c, b) = (Arc::clone(&cancel), beat.clone());
        let later = std::thread::spawn(move || {
            let until = Instant::now() + Duration::from_secs(60);
            while !b.exists() && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(10));
            }
            c.store(true, Ordering::Relaxed);
        });
        // the inner one is a program of its own
        let command = "powershell -NoProfile -Command 'foreach ($i in 1..1200) { Add-Content beat x; Start-Sleep -Milliseconds 50 }'";
        let (went, lines) = go(t.path(), command, &cancel);
        later.join().unwrap();
        assert!(beat.exists(), "it never ran: {lines:?}");
        let cancelled = crate::session::cancelled_msg();
        assert!(
            matches!(&went, Went::Failed(why) if why == cancelled),
            "{went:?}"
        );
        let size = || std::fs::metadata(&beat).map_or(0, |m| m.len());
        let until = Instant::now() + Duration::from_secs(20);
        loop {
            let then = size();
            std::thread::sleep(Duration::from_millis(500));
            if size() == then {
                break;
            }
            assert!(Instant::now() < until, "it still runs");
        }
    }
}
