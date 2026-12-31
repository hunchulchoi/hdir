use super::*;
use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};

thread_local! {
    static MS: Cell<u64> = const { Cell::new(0) };
}

fn clock() -> Instant {
    static BASE: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    *BASE.get_or_init(Instant::now) + Duration::from_millis(MS.with(Cell::get))
}

fn later(ms: u64) {
    MS.with(|m| m.set(m.get() + ms));
}

/// Stands for the `ssh` on the local terminal, and for the server.
#[derive(Default)]
struct Seen {
    changed: AtomicBool,
    asked: AtomicUsize,
    /// The server does not answer.
    hangs: AtomicBool,
    stopped: AtomicUsize,
    pid: AtomicU32,
    /// What the server says next.
    answer: Mutex<Option<Answer>>,
}

struct Fake(Arc<Seen>, Arc<Mutex<Screen>>);

impl Pty for Fake {
    fn send(&mut self, _: &[u8]) -> bool {
        true
    }
    fn resize(&mut self, _: u16, _: u16) {}
    fn screen(&self) -> Arc<Mutex<Screen>> {
        Arc::clone(&self.1)
    }
    fn take_changed(&mut self) -> bool {
        self.0.changed.swap(false, Ordering::SeqCst)
    }
    fn front(&self) -> Front {
        // (`ssh` itself always is)
        Front::Shell
    }
    fn folder(&self) -> Option<PathBuf> {
        Some("/of/ssh/itself".into())
    }
    fn ended(&mut self) -> Option<u32> {
        None
    }
    fn end(&mut self) {}
    fn finish(&mut self) {}
}

const REPORT: &str = "\x1b]7337;hdir;4242;/bin/zsh\x07";

fn server() -> (ServerPty, Arc<Seen>, Arc<Mutex<Screen>>) {
    let seen = Arc::new(Seen::default());
    let screen = Arc::new(Mutex::new(Screen::new(5, 40)));
    let fake = Fake(Arc::clone(&seen), Arc::clone(&screen));
    let of = Arc::clone(&seen);
    let ask = move |pid, stop: &AtomicBool| {
        of.pid.store(pid, Ordering::SeqCst);
        while of.hangs.load(Ordering::SeqCst) && !stop.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(1));
        }
        if stop.load(Ordering::SeqCst) {
            of.stopped.fetch_add(1, Ordering::SeqCst);
        }
        let answer = of.answer.lock().unwrap().clone();
        of.asked.fetch_add(1, Ordering::SeqCst);
        answer
    };
    let pty = ServerPty::new(Box::new(fake), Arc::new(ask), clock);
    (pty, seen, screen)
}

impl Seen {
    fn says(&self, program: bool, folder: &str) {
        let folder = Some(folder.into());
        *self.answer.lock().unwrap() = Some(Answer {
            program,
            jobs: Vec::new(),
            folder,
        });
    }
    fn writes(&self, screen: &Mutex<Screen>, text: &str) {
        screen.lock().unwrap().process(text.as_bytes());
        self.changed.store(true, Ordering::SeqCst);
    }
    fn times(&self) -> usize {
        self.asked.load(Ordering::SeqCst)
    }
}

/// Look as the app does until no question is out.
fn settle(pty: &mut ServerPty) {
    let start = Instant::now();
    pty.take_changed();
    while pty.asked.is_some() {
        assert!(start.elapsed().as_secs() < 30, "no answer");
        std::thread::sleep(Duration::from_millis(1));
        pty.take_changed();
    }
}

/// At its prompt in `/srv`, and known to be.
fn at_prompt() -> (ServerPty, Arc<Seen>, Arc<Mutex<Screen>>) {
    let (mut pty, seen, screen) = server();
    seen.says(false, "/srv");
    seen.writes(&screen, &format!("{REPORT}$ "));
    settle(&mut pty);
    later(QUIET.as_millis() as u64);
    settle(&mut pty);
    later(CONFIRM.as_millis() as u64);
    settle(&mut pty);
    assert_eq!((seen.times(), pty.front()), (2, Front::Shell));
    (pty, seen, screen)
}

#[test]
fn the_shell_is_asked_about_by_the_number_it_gave() {
    let (mut pty, seen, screen) = server();
    seen.says(false, "/srv/한글");
    later(5000);
    settle(&mut pty);
    assert_eq!(seen.times(), 0, "nobody to ask about yet");
    assert_eq!((pty.front(), pty.folder()), (Front::Unknown, None));
    assert_eq!(pty.program(), None);
    seen.writes(&screen, &format!("{REPORT}$ "));
    settle(&mut pty);
    assert_eq!(seen.times(), 0, "it may still be writing");
    later(QUIET.as_millis() as u64);
    settle(&mut pty);
    assert_eq!(seen.pid.load(Ordering::SeqCst), 4242);
    assert_eq!(pty.front(), Front::Shell);
    assert_eq!(pty.folder(), Some("/srv/한글".into()));
    assert_eq!(pty.program(), Some(OsStr::new("/bin/zsh")));
    // quiet: nothing more is asked
    later(60_000);
    settle(&mut pty);
    assert_eq!(seen.times(), 2, "and once more to be sure");
}

#[test]
fn a_number_a_program_gives_later_is_not_believed() {
    let (mut pty, seen, screen) = at_prompt();
    seen.writes(&screen, "\x1b]7337;hdir;99;/bin/sh\x07");
    pty.send(b"\r");
    settle(&mut pty);
    later(5000);
    settle(&mut pty);
    assert!(seen.times() > 1);
    assert_eq!(seen.pid.load(Ordering::SeqCst), 4242);
    for bad in ["1;/bin/sh", "0;/bin/sh", "-5;/bin/sh", ";", "x;/bin/sh"] {
        let (pty, seen, screen) = server();
        seen.writes(&screen, &format!("\x1b]7337;hdir;{bad}\x07"));
        assert_eq!(screen.lock().unwrap().report(), None, "{bad}");
        // (one that comes behind it is some program's)
        seen.writes(&screen, REPORT);
        assert_eq!(screen.lock().unwrap().report(), None, "{bad}");
        drop(pty);
    }
}

/// The shell is busy by itself for a while and starts a program then.
#[test]
fn a_program_that_starts_late_is_seen() {
    for says_something in [true, false] {
        let (mut pty, seen, screen) = at_prompt();
        pty.send(b"\r");
        later(QUIET.as_millis() as u64);
        settle(&mut pty);
        assert_eq!((seen.times(), pty.front()), (3, Front::Shell));
        seen.says(true, "/srv");
        later(ECHO.as_millis() as u64);
        if says_something {
            seen.writes(&screen, "compiling");
            settle(&mut pty);
            assert_eq!(pty.front(), Front::Unknown, "nobody typed that");
        }
        later(CONFIRM.as_millis() as u64);
        settle(&mut pty);
        assert_eq!(pty.front(), Front::Program, "{says_something}");
    }
    // looked at twice, no more
    let (mut pty, seen, _) = at_prompt();
    pty.send(b"\r");
    for _ in 0..100 {
        later(1000);
        settle(&mut pty);
    }
    assert_eq!((seen.times(), pty.front()), (4, Front::Shell));
}

#[test]
fn a_question_without_an_answer_is_given_up() {
    let (mut pty, seen, _screen) = at_prompt();
    seen.hangs.store(true, Ordering::SeqCst);
    pty.send(b"\r");
    later(QUIET.as_millis() as u64);
    pty.take_changed();
    assert!(pty.asked.is_some());
    later(PATIENCE.as_millis() as u64);
    pty.take_changed();
    assert_eq!(pty.front(), Front::Unknown);
    let stopped = |n| {
        let start = Instant::now();
        while seen.stopped.load(Ordering::SeqCst) != n {
            assert!(start.elapsed().as_secs() < 30, "it is not stopped");
            std::thread::sleep(Duration::from_millis(1));
        }
    };
    stopped(1);
    // and with the shell
    later(60_000);
    pty.take_changed();
    assert!(pty.asked.is_some());
    drop(pty);
    stopped(2);
}

#[test]
fn text_at_the_prompt_asks_nothing_and_enter_does() {
    let (mut pty, seen, screen) = at_prompt();
    for typed in ["ls 한글", "\x7f", "\x1b[D", "\x1b[A", "\x1bOF"] {
        pty.send(typed.as_bytes());
        seen.writes(&screen, "x");
        settle(&mut pty);
        later(5000);
        settle(&mut pty);
        assert_eq!((seen.times(), pty.front()), (2, Front::Shell), "{typed:?}");
    }
    pty.send(b"\r");
    assert_eq!((pty.front(), pty.folder()), (Front::Unknown, None));
    seen.says(true, "/srv");
    later(QUIET.as_millis() as u64);
    settle(&mut pty);
    assert_eq!(pty.front(), Front::Program);
    // it ends: the prompt is written
    seen.says(false, "/tmp");
    seen.writes(&screen, "$ ");
    settle(&mut pty);
    assert_eq!(pty.front(), Front::Unknown);
    later(AGAIN.as_millis() as u64 * 2);
    settle(&mut pty);
    assert_eq!(
        (pty.front(), pty.folder()),
        (Front::Shell, Some("/tmp".into()))
    );
}

#[test]
fn an_answer_from_before_the_last_key_is_not_the_last_word() {
    let (mut pty, seen, _screen) = at_prompt();
    pty.send(b"\r");
    later(5000);
    pty.take_changed();
    assert!(pty.asked.is_some());
    seen.says(true, "/srv");
    pty.send(b"\r");
    settle(&mut pty);
    assert_eq!(pty.front(), Front::Unknown);
    later(5000);
    settle(&mut pty);
    assert_eq!(pty.front(), Front::Program);
}

#[test]
fn a_program_that_writes_on_and_on_is_asked_about_ever_more_rarely() {
    let (mut pty, seen, screen) = at_prompt();
    seen.says(true, "/srv");
    pty.send(b"\r");
    // a line every half second for ten minutes
    for _ in 0..1200 {
        seen.writes(&screen, "x");
        settle(&mut pty);
        later(500);
        settle(&mut pty);
    }
    assert!((20..60).contains(&seen.times()), "{}", seen.times());
    // the user wants to know: at once
    let before = seen.times();
    seen.writes(&screen, "x");
    settle(&mut pty);
    pty.look();
    later(QUIET.as_millis() as u64);
    settle(&mut pty);
    assert_eq!(seen.times(), before + 1);
}

#[test]
fn a_server_that_does_not_tell_leaves_it_unknown() {
    let (mut pty, seen, screen) = server();
    seen.writes(&screen, REPORT);
    settle(&mut pty);
    for _ in 0..600 {
        later(1000);
        settle(&mut pty);
        assert_eq!((pty.front(), pty.folder()), (Front::Unknown, None));
    }
    assert!((30..60).contains(&seen.times()), "{}", seen.times());
}

#[test]
fn the_answer_is_read_and_nonsense_is_not() {
    let read = |s: &str| parse_answer(s.as_bytes());
    let answer = |program, folder: Option<&str>| {
        let folder = folder.map(PathBuf::from);
        Some(Answer {
            program,
            jobs: Vec::new(),
            folder,
        })
    };
    assert_eq!(read("70 70\n/srv/a b\n"), answer(false, Some("/srv/a b")));
    // as `ps` writes it
    assert_eq!(read("  70   912\n/srv\n"), answer(true, Some("/srv")));
    assert_eq!(read("70 70\n/a\nb\n"), answer(false, Some("/a\nb")));
    assert_eq!(read("70 70\n"), answer(false, None));
    assert_eq!(read("70 70\n/srv (deleted)\n"), answer(false, None));
    assert_eq!(read("70 70\nreadlink: no\n"), answer(false, None));
    // with what is in the background
    let jobs = |s: &str| read(s).unwrap().jobs;
    let job = |name: &str, stopped| Job {
        name: name.into(),
        stopped,
    };
    let two = [job("tmux: a b", false), job("vim", true)];
    assert_eq!(jobs("70 70\tStmux: a b\tTvim\n/srv\n"), two);
    assert_eq!(jobs("70 912\tRnode\n/srv\n"), [job("node", false)]);
    assert_eq!(jobs("70 70\t\t \n/srv\n"), []);
    assert_eq!(
        read("70 70\tSx\n/a\tb\n").unwrap().folder,
        Some("/a\tb".into())
    );
    for bad in [
        "",
        "\n/srv\n",
        "70\n/srv\n",
        "70 -1\n/srv\n",
        "a b\n",
        "0 0\n",
    ] {
        assert_eq!(read(bad), None, "{bad:?}");
    }
}

/// The scripts themselves, with this computer for the server: only `/bin/sh`
/// in a temporary home.
#[cfg(unix)]
#[test]
fn the_scripts_tell_of_a_real_shell() {
    use std::process::Command;
    let home = tempfile::tempdir().unwrap();
    let folder = home.path().canonicalize().unwrap().join("a b");
    std::fs::create_dir(&folder).unwrap();
    let script = [report_script(), b"exec /bin/sh -i"].concat();
    let argv: Vec<std::ffi::OsString> = vec![
        "/bin/sh".into(),
        "-c".into(),
        String::from_utf8(script).unwrap().into(),
    ];
    let set = [
        ("HOME".into(), home.path().into()),
        ("SHELL".into(), "/bin/sh".into()),
        ("TERM".into(), "dumb".into()),
        ("PS1".into(), "ready> ".into()),
    ];
    let remove = ["ENV".into(), "BASH_ENV".into()];
    let inner = super::super::pty::spawn(&argv, home.path(), &set, &remove, 10, 80, 100).unwrap();
    let ask = |pid, _: &AtomicBool| {
        let script = String::from_utf8(question(pid)).unwrap();
        let out = Command::new("/bin/sh").arg("-c").arg(script).output();
        parse_answer(&out.unwrap().stdout)
    };
    let mut pty = ServerPty::new(Box::new(inner), Arc::new(ask), Instant::now);
    let until = |pty: &mut ServerPty, what: &str, ok: &dyn Fn(&ServerPty) -> bool| {
        let start = Instant::now();
        while !ok(pty) {
            assert!(start.elapsed().as_secs() < 60, "waited for {what}");
            pty.take_changed();
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    until(&mut pty, "the prompt", &|p| p.front() == Front::Shell);
    assert_eq!(pty.program(), Some(OsStr::new("/bin/sh")));
    assert!(!pty.screen().lock().unwrap().text().contains("7337"));
    pty.send(b"cd 'a b'; sleep 100\r");
    until(&mut pty, "the program", &|p| p.front() == Front::Program);
    pty.send(b"\x03");
    until(&mut pty, "its end", &|p| p.front() == Front::Shell);
    // in the background, and stopped there
    pty.send(b"sleep 101 &\r");
    let has = |p: &ServerPty, stopped: &[bool]| {
        let jobs = p.jobs();
        jobs.iter().all(|j| j.name == "sleep")
            && jobs.iter().map(|j| j.stopped).eq(stopped.iter().copied())
    };
    until(&mut pty, "the job", &|p| {
        p.front() == Front::Shell && has(p, &[false])
    });
    pty.send(b"kill -STOP $!\r");
    until(&mut pty, "it stopped", &|p| has(p, &[true]));
    pty.send(b"kill -KILL $!\r");
    until(&mut pty, "it ended", &|p| {
        p.front() == Front::Shell && has(p, &[])
    });
    let known = Command::new("lsof").arg("-v").output().is_ok();
    if cfg!(target_os = "linux") || known {
        assert_eq!(pty.folder(), Some(folder));
    }
    pty.end();
    pty.finish();
}
