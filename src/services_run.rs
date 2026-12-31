//! Running the commands of [`crate::services`] (HDIR-198): the [`Transport`]
//! that reaches systemd (this computer, or a server over its ssh session),
//! the listing worker that asks every few seconds, and the one-shot actions.
//! Everything that blocks runs on a worker thread, never the UI's.

use crate::coalesce;
use std::ffi::OsString;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::docker::OUTPUT_CAP;
use crate::docker_run::run_capped;
use crate::monitor_remote::{CloseGuard, run_bounded};
use crate::services::{
    Listing, MISSING_CODE, Mode, Op, Plan, Scope, ServicesError, classify, id_args, list_args,
    parse_list, plan, remote_script,
};
use crate::session::{Cmd, CmdOutput, RemoteSession, Stream};
use std::sync::atomic::Ordering;

/// How `list-units` may take.
pub const LIST_TIMEOUT: Duration = Duration::from_secs(10);
/// How long an action may take (systemd waits 90 s for a unit to stop).
pub const OP_TIMEOUT: Duration = Duration::from_secs(120);
/// How often the list is asked for again.
pub const LIST_EVERY: Duration = Duration::from_secs(3);

/// How systemd is reached. Every command is a full argv, the program first.
pub trait Transport: Send + Sync {
    /// Run `argv` to completion with a plain locale. Blocks: a worker only.
    /// A program that is not there is the exit code
    /// [`crate::services::MISSING_CODE`].
    fn run(&self, argv: &[String], limit: Duration, cancel: &AtomicBool) -> CmdOutput;
    /// Run an action (start, stop...) like [`run`](Self::run); on a
    /// server, when its time is up it is stopped there too, so no second
    /// action can meet it still running. Closing the pane does not stop an
    /// action: it finishes and says how it went.
    fn run_action(&self, argv: &[String], limit: Duration, cancel: &AtomicBool) -> CmdOutput {
        self.run(argv, limit, cancel)
    }
    /// Start `argv` as a child that keeps running (the journal).
    fn stream(&self, argv: &[String]) -> Result<Stream, String>;
    /// The argv that runs `argv` on the terminal (`sudo`); the app suspends
    /// the screen and runs it.
    fn tty_argv(&self, argv: &[String]) -> Result<Vec<OsString>, String>;
    /// The server this is about (`None`: this computer).
    fn host(&self) -> Option<String>;
    /// Whether the commands run as root; `None` when that is not known.
    /// May ask the server (once): a worker only.
    fn is_root(&self, cancel: &AtomicBool) -> Option<bool>;
    /// Which systemd this is, for telling that two panes act on the same
    /// units: this computer, or a server's address.
    fn scope(&self) -> String {
        "\0local".into()
    }
}

/// A transport that reaches nothing (what tests that do not care about
/// systemd get, so that none of them can start the real one).
pub struct Unavailable;

impl Transport for Unavailable {
    fn run(&self, _a: &[String], _l: Duration, _c: &AtomicBool) -> CmdOutput {
        missing_output("systemctl")
    }
    fn stream(&self, _a: &[String]) -> Result<Stream, String> {
        Err(ServicesError::Missing.message())
    }
    fn tty_argv(&self, _a: &[String]) -> Result<Vec<OsString>, String> {
        Err(ServicesError::Missing.message())
    }
    fn host(&self) -> Option<String> {
        None
    }
    fn is_root(&self, _c: &AtomicBool) -> Option<bool> {
        None
    }
}

/// What a run answers when there is no program to run.
fn missing_output(program: &str) -> CmdOutput {
    CmdOutput {
        code: Some(MISSING_CODE),
        stdout: Vec::new(),
        stderr: format!("hdir: {program} not found").into_bytes(),
    }
}

/// This computer's systemd: only on Linux, and only when the program is
/// there.
pub struct LocalTransport {
    have: Arc<dyn Fn(&str) -> bool + Send + Sync>,
    linux: bool,
}

impl LocalTransport {
    /// `PATH` as it is now; Linux only.
    pub fn system() -> Self {
        Self {
            have: crate::sysmon::Env::system().have,
            linux: cfg!(target_os = "linux"),
        }
    }

    /// With another way to find programs and another idea of the system
    /// (tests).
    pub fn with_lookup(have: Arc<dyn Fn(&str) -> bool + Send + Sync>, linux: bool) -> Self {
        Self { have, linux }
    }

    fn usable(&self, argv: &[String]) -> bool {
        self.linux && argv.first().is_some_and(|p| (self.have)(p))
    }

    /// `env` sets the plain locale: the runners take no environment.
    fn env_argv(argv: &[String]) -> Vec<OsString> {
        ["env", "LC_ALL=C", "SYSTEMD_COLORS=0"]
            .into_iter()
            .map(OsString::from)
            .chain(argv.iter().map(OsString::from))
            .collect()
    }
}

impl Transport for LocalTransport {
    fn run(&self, argv: &[String], limit: Duration, cancel: &AtomicBool) -> CmdOutput {
        if !self.usable(argv) {
            return missing_output(argv.first().map_or("systemctl", String::as_str));
        }
        run_capped(&Self::env_argv(argv), limit, cancel, OUTPUT_CAP)
    }

    fn stream(&self, argv: &[String]) -> Result<Stream, String> {
        if !self.usable(argv) {
            return Err(ServicesError::Missing.message());
        }
        crate::session::SystemCmd.spawn_stream(&Self::env_argv(argv))
    }

    fn tty_argv(&self, argv: &[String]) -> Result<Vec<OsString>, String> {
        if !self.usable(argv) {
            let program = argv.first().map_or("systemctl", String::as_str);
            return Err(crate::tr!(
                "{program}을(를) 찾을 수 없음",
                "{program} was not found"
            ));
        }
        Ok(argv.iter().map(OsString::from).collect())
    }

    fn host(&self) -> Option<String> {
        None
    }

    #[cfg(unix)]
    fn is_root(&self, _c: &AtomicBool) -> Option<bool> {
        // SAFETY: geteuid has no preconditions
        Some(unsafe { libc::geteuid() } == 0)
    }

    #[cfg(not(unix))]
    fn is_root(&self, _c: &AtomicBool) -> Option<bool> {
        None
    }
}

/// A server's systemd over its ssh session.
pub struct RemoteTransport {
    session: Arc<RemoteSession>,
    cwd: Vec<u8>,
    /// `id -u` of the session, asked once.
    root: Mutex<Option<bool>>,
}

impl RemoteTransport {
    /// `cwd`: the folder the terminal job starts in on the server.
    pub fn new(session: Arc<RemoteSession>, cwd: Vec<u8>) -> Self {
        Self {
            session,
            cwd,
            root: Mutex::new(None),
        }
    }
}

impl Transport for RemoteTransport {
    fn run_action(&self, argv: &[String], limit: Duration, cancel: &AtomicBool) -> CmdOutput {
        let script = remote_script(argv, Mode::Follow);
        match crate::monitor_remote::run_streamed(&self.session, &script, cancel, limit, OUTPUT_CAP)
        {
            Ok(out) => out,
            Err(why) => CmdOutput {
                code: None,
                stdout: Vec::new(),
                stderr: why.into_bytes(),
            },
        }
    }

    fn run(&self, argv: &[String], limit: Duration, cancel: &AtomicBool) -> CmdOutput {
        match run_bounded(
            &self.session,
            &remote_script(argv, Mode::Capped(OUTPUT_CAP)),
            cancel,
            limit,
        ) {
            // the program's SIGPIPE is the cut only when all the cap came
            Ok(mut out) if out.code == Some(141) && out.stdout.len() >= OUTPUT_CAP => {
                out.code = Some(0);
                out
            }
            Ok(out) => out,
            Err(why) => CmdOutput {
                code: None,
                stdout: Vec::new(),
                stderr: why.into_bytes(),
            },
        }
    }

    fn stream(&self, argv: &[String]) -> Result<Stream, String> {
        self.session
            .follow_stream(&remote_script(argv, Mode::Follow))
            .map_err(|e| e.message())
    }

    fn tty_argv(&self, argv: &[String]) -> Result<Vec<OsString>, String> {
        let script = String::from_utf8_lossy(&remote_script(argv, Mode::Plain)).into_owned();
        Ok(crate::remote::remote_tty_argv(
            &self.session.target,
            &self.cwd,
            &script,
        ))
    }

    fn host(&self) -> Option<String> {
        Some(self.session.name.clone())
    }

    fn is_root(&self, cancel: &AtomicBool) -> Option<bool> {
        if let Some(known) = *self.root.lock().unwrap_or_else(|e| e.into_inner()) {
            return Some(known);
        }
        let out = self.run(&id_args(), LIST_TIMEOUT, cancel);
        if out.code != Some(0) {
            return None;
        }
        let uid: u32 = String::from_utf8_lossy(&out.stdout).trim().parse().ok()?;
        let root = uid == 0;
        *self.root.lock().unwrap_or_else(|e| e.into_inner()) = Some(root);
        Some(root)
    }

    fn scope(&self) -> String {
        let t = &self.session.target;
        // NUL parts: no alias or user name can spell the local scope
        format!("ssh\0{}\0{}", t.host, t.port.map_or(0, u32::from))
    }
}

/// What a finished command that failed says, as a [`ServicesError`].
fn failure(out: &CmdOutput) -> ServicesError {
    classify(out.code, &String::from_utf8_lossy(&out.stderr))
}

/// `list-units` once: the list, or why not.
pub fn fetch(
    t: &dyn Transport,
    scope: Scope,
    cancel: &AtomicBool,
) -> Result<Listing, ServicesError> {
    let out = t.run(&list_args(scope), LIST_TIMEOUT, cancel);
    if out.code == Some(0) {
        let mut list = parse_list(&out.stdout);
        if out.stdout.len() >= OUTPUT_CAP {
            list.notes.push(crate::tr!(
                "systemctl 출력이 16 MiB에서 잘려 목록이 모자랄 수 있음",
                "systemctl output cut at 16 MiB: the list may be incomplete"
            ));
        }
        Ok(list)
    } else {
        Err(failure(&out))
    }
}

/// What an action came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answer {
    /// Run by the worker; what the program printed (first line).
    Done(String),
    /// A system unit without root: `sudo systemctl` on the terminal, whose
    /// argv this is.
    NeedsTerminal(Vec<String>),
}

/// One action on a unit: run by the worker when it can be (the user's own
/// units, or root), else the `sudo` command for the terminal; or why it
/// failed.
pub fn run_op(
    t: &dyn Transport,
    op: Op,
    scope: Scope,
    unit: &str,
    cancel: &AtomicBool,
) -> Result<Answer, String> {
    match prepare(t, op, scope, unit, cancel)? {
        Plan::Terminal(argv) => Ok(Answer::NeedsTerminal(argv)),
        Plan::Worker(argv) => carry_out(t, &argv, cancel).map(Answer::Done),
    }
}

/// The first half of [`run_op`]: how it is done, or why it is not. Nothing is
/// changed yet.
pub fn prepare(
    t: &dyn Transport,
    op: Op,
    scope: Scope,
    unit: &str,
    cancel: &AtomicBool,
) -> Result<Plan, String> {
    // the user's own units need no rights: nothing to ask
    let root = if scope == Scope::System {
        t.is_root(cancel)
    } else {
        None
    };
    // (cancelled meanwhile, "not known" is no reason to go for `sudo`)
    if cancel.load(Ordering::Relaxed) {
        return Err(crate::session::cancelled_msg().into());
    }
    plan(op, scope, unit, root)
}

/// The second half of [`run_op`], for the worker: the first line of what it
/// said, or why it failed.
pub fn carry_out(
    t: &dyn Transport,
    argv: &[String],
    cancel: &AtomicBool,
) -> Result<String, String> {
    let out = t.run_action(argv, OP_TIMEOUT, cancel);
    if out.code == Some(0) {
        let text = String::from_utf8_lossy(&out.stdout);
        let first = text.lines().map(str::trim).find(|l| !l.is_empty());
        Ok(first.unwrap_or("").chars().take(200).collect())
    } else {
        Err(failure(&out).message())
    }
}

/// What the listing worker sends.
pub type ListResult = Result<Listing, ServicesError>;

/// The worker that asks for the list now and then until it is dropped.
pub struct Lister {
    pub rx: coalesce::Receiver<ListResult>,
    wake: Sender<()>,
    paused: Arc<AtomicBool>,
    /// Dropping it cancels the call in flight.
    _guard: CloseGuard,
}

impl Lister {
    pub fn spawn(t: Arc<dyn Transport>, scope: Scope, every: Duration) -> Self {
        Self::spawn_counted(t, scope, every, &Arc::default())
    }

    /// As [`spawn`](Self::spawn), `readers` counting the workers still alive.
    pub fn spawn_counted(
        t: Arc<dyn Transport>,
        scope: Scope,
        every: Duration,
        readers: &Arc<()>,
    ) -> Self {
        let alive = Arc::clone(readers);
        // every answer is kept; the next is not asked while one is unread
        let (tx, rx) = coalesce::channel(|_: &ListResult| None);
        let (wake, wake_rx) = mpsc::channel::<()>();
        let guard = CloseGuard::new();
        let closed = guard.flag();
        let paused = Arc::new(AtomicBool::new(false));
        let worker_paused = Arc::clone(&paused);
        // a thread that cannot start leaves `rx` disconnected: the pane says so
        let _ = std::thread::Builder::new()
            .name("hdir-services".into())
            .spawn(move || {
                // until the call in flight has been stopped or has ended
                let _alive = alive;
                // ends when the pane is gone
                while tx.wait_read() {
                    // an ask made before this one began is answered by it
                    while wake_rx.try_recv().is_ok() {}
                    if !worker_paused.load(Ordering::SeqCst) {
                        let result = fetch(&*t, scope, &closed);
                        if closed.load(Ordering::SeqCst) || tx.send(result).is_err() {
                            break;
                        }
                    }
                    if let Err(RecvTimeoutError::Disconnected) = wake_rx.recv_timeout(every) {
                        break;
                    }
                }
            });
        Self {
            rx,
            wake,
            paused,
            _guard: guard,
        }
    }

    /// Ask again now.
    pub fn refresh(&self) {
        let _ = self.wake.send(());
    }

    /// No asking while paused (the pane is out of sight); asks at once when
    /// resumed.
    pub fn set_paused(&self, paused: bool) {
        if self.paused.swap(paused, Ordering::SeqCst) && !paused {
            self.refresh();
        }
    }
}

/// A transport that answers with canned output, for the tests of this
/// module and of the pane and the app.
#[cfg(test)]
pub mod fake {
    use super::*;

    type Responder = Box<dyn Fn(&[String]) -> CmdOutput + Send + Sync>;

    pub struct Fake {
        pub calls: Mutex<Vec<Vec<String>>>,
        pub ttys: Mutex<Vec<Vec<String>>>,
        pub streams: Arc<crate::testutil::FakeStreamCmd>,
        answer: Responder,
        host: Option<String>,
        root: Option<bool>,
    }

    impl Fake {
        pub fn new(answer: impl Fn(&[String]) -> CmdOutput + Send + Sync + 'static) -> Arc<Self> {
            Arc::new(Self {
                calls: Mutex::new(Vec::new()),
                ttys: Mutex::new(Vec::new()),
                streams: crate::testutil::FakeStreamCmd::new(),
                answer: Box::new(answer),
                host: None,
                root: Some(false),
            })
        }

        /// Answers `list-units` with `list` and every other call with success.
        pub fn listing(list: &str) -> Arc<Self> {
            let list = list.to_string();
            Self::new(move |a| {
                if a.iter().any(|w| w == "list-units") {
                    crate::testutil::ok(&list)
                } else {
                    crate::testutil::ok("")
                }
            })
        }

        fn rebuilt(self: Arc<Self>, change: impl FnOnce(&mut Self)) -> Arc<Self> {
            let mut me = Arc::try_unwrap(self).ok().expect("not shared yet");
            change(&mut me);
            Arc::new(me)
        }

        pub fn on_host(self: Arc<Self>, host: &str) -> Arc<Self> {
            self.rebuilt(|me| me.host = Some(host.to_string()))
        }

        /// Whether the commands run as root (default: not).
        pub fn as_root(self: Arc<Self>, root: Option<bool>) -> Arc<Self> {
            self.rebuilt(|me| me.root = root)
        }

        /// The calls other than `list-units`.
        pub fn actions(&self) -> Vec<Vec<String>> {
            self.calls
                .lock()
                .unwrap()
                .iter()
                .filter(|a| !a.iter().any(|w| w == "list-units"))
                .cloned()
                .collect()
        }

        pub fn list_calls(&self) -> usize {
            self.calls
                .lock()
                .unwrap()
                .iter()
                .filter(|a| a.iter().any(|w| w == "list-units"))
                .count()
        }

        /// The argv of every list call (to see the scope asked for).
        pub fn list_argvs(&self) -> Vec<Vec<String>> {
            self.calls
                .lock()
                .unwrap()
                .iter()
                .filter(|a| a.iter().any(|w| w == "list-units"))
                .cloned()
                .collect()
        }
    }

    impl Transport for Fake {
        fn run(&self, argv: &[String], _l: Duration, _c: &AtomicBool) -> CmdOutput {
            self.calls.lock().unwrap().push(argv.to_vec());
            (self.answer)(argv)
        }
        fn stream(&self, argv: &[String]) -> Result<Stream, String> {
            let argv: Vec<OsString> = argv.iter().map(OsString::from).collect();
            self.streams.spawn_stream(&argv)
        }
        fn tty_argv(&self, argv: &[String]) -> Result<Vec<OsString>, String> {
            self.ttys.lock().unwrap().push(argv.to_vec());
            let mut v = vec![OsString::from("fake-tty")];
            v.extend(argv.iter().map(OsString::from));
            Ok(v)
        }
        fn host(&self) -> Option<String> {
            self.host.clone()
        }
        fn is_root(&self, _c: &AtomicBool) -> Option<bool> {
            self.root
        }
        fn scope(&self) -> String {
            // one per fake: tests that run together must not meet
            format!("fake@{:p}", self)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fake::Fake;
    use super::*;
    use crate::testutil::{self, FakeCmd, FakeStreamCmd};
    use std::time::Instant;

    const LIST: &str = "ssh.service loaded active running OpenBSD Secure Shell server\n";

    fn never() -> AtomicBool {
        AtomicBool::new(false)
    }

    fn lookup(names: &'static [&'static str]) -> Arc<dyn Fn(&str) -> bool + Send + Sync> {
        Arc::new(move |p| names.contains(&p))
    }

    fn wait_for(what: &str, ok: impl Fn() -> bool) {
        let start = Instant::now();
        while !ok() {
            assert!(start.elapsed() < Duration::from_secs(30), "{what}");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    // ---- fetch and actions over a fake

    #[test]
    fn the_list_is_fetched_and_parsed_and_a_cut_says_so() {
        let f = Fake::listing(LIST);
        let l = fetch(&*f, Scope::System, &never()).unwrap();
        assert_eq!(l.units[0].name, "ssh.service");
        assert!(l.notes.is_empty());
        let f = Fake::new(|_| testutil::ok(&(LIST.to_string() + &" ".repeat(OUTPUT_CAP))));
        let l = fetch(&*f, Scope::User, &never()).unwrap();
        assert_eq!(l.units.len(), 1);
        assert_eq!(l.notes.len(), 1, "{:?}", l.notes);
        assert_eq!(f.list_argvs()[0][1], "--user");
    }

    #[test]
    fn a_failed_list_says_what_is_wrong() {
        let f = Fake::new(|_| testutil::fail(127, "hdir: systemctl not found\n"));
        assert_eq!(
            fetch(&*f, Scope::System, &never()),
            Err(ServicesError::Missing)
        );
        let f = Fake::new(|_| {
            testutil::fail(
                1,
                "Failed to connect to user scope bus via local transport: x\n",
            )
        });
        assert!(matches!(
            fetch(&*f, Scope::User, &never()),
            Err(ServicesError::Unusable(_))
        ));
    }

    #[test]
    fn a_users_own_unit_is_run_by_the_worker_without_asking_who_is_root() {
        let f = Fake::new(|_| testutil::ok("\n"));
        let r = run_op(&*f, Op::Restart, Scope::User, "foo.service", &never());
        assert_eq!(r, Ok(Answer::Done(String::new())));
        assert_eq!(
            f.actions(),
            vec![v(&["systemctl", "--user", "restart", "--", "foo.service"])]
        );
    }

    fn v(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    /// That it is not known who the user is may be because of the cancel.
    #[test]
    fn what_was_cancelled_while_it_asked_who_is_root_goes_nowhere() {
        for root in [Some(true), Some(false), None] {
            let f = Fake::new(|_| testutil::ok("")).as_root(root);
            let cancelled = AtomicBool::new(true);
            let r = run_op(&*f, Op::Restart, Scope::System, "foo.service", &cancelled);
            assert!(r.is_err(), "{root:?}: {r:?}");
            assert!(f.actions().is_empty());
        }
    }

    #[test]
    fn a_system_unit_is_run_by_the_worker_for_root_and_goes_to_sudo_for_the_rest() {
        let f = Fake::new(|_| testutil::ok("done\n")).as_root(Some(true));
        assert_eq!(
            run_op(&*f, Op::Stop, Scope::System, "foo.service", &never()),
            Ok(Answer::Done("done".into()))
        );
        assert_eq!(
            f.actions(),
            vec![v(&["systemctl", "stop", "--", "foo.service"])]
        );
        for root in [Some(false), None] {
            let f = Fake::new(|_| testutil::ok("")).as_root(root);
            assert_eq!(
                run_op(&*f, Op::Stop, Scope::System, "foo.service", &never()),
                Ok(Answer::NeedsTerminal(v(&[
                    "sudo",
                    "systemctl",
                    "stop",
                    "--",
                    "foo.service"
                ])))
            );
            assert!(f.actions().is_empty(), "nothing ran on the worker");
        }
    }

    #[test]
    fn an_action_reports_systemctl_s_first_line_and_a_bad_name_runs_nothing() {
        let f = Fake::new(|_| {
            testutil::fail(
                5,
                "\nFailed to restart foo.service: Unit foo.service not found.\nmore\n",
            )
        })
        .as_root(Some(true));
        assert_eq!(
            run_op(&*f, Op::Restart, Scope::System, "foo.service", &never()),
            Err("Failed to restart foo.service: Unit foo.service not found.".to_string())
        );
        let f = Fake::new(|_| testutil::ok(""));
        for bad in ["--all", "a;b.service", "web", ""] {
            assert!(run_op(&*f, Op::Stop, Scope::User, bad, &never()).is_err());
            assert!(run_op(&*f, Op::Stop, Scope::System, bad, &never()).is_err());
        }
        assert!(f.calls.lock().unwrap().is_empty());
    }

    // ---- this computer

    #[test]
    fn without_systemd_or_the_program_nothing_is_started() {
        for t in [
            LocalTransport::with_lookup(lookup(&[]), true),
            LocalTransport::with_lookup(lookup(&["systemctl"]), false),
        ] {
            let out = t.run(&list_args(Scope::System), LIST_TIMEOUT, &never());
            assert_eq!(out.code, Some(MISSING_CODE));
            assert_eq!(
                fetch(&t, Scope::System, &never()),
                Err(ServicesError::Missing)
            );
            assert!(t.stream(&logs_args_ok()).is_err());
            assert!(t.tty_argv(&v(&["sudo", "systemctl"])).is_err());
        }
    }

    fn logs_args_ok() -> Vec<String> {
        crate::services::logs_args(Scope::System, "ssh.service").unwrap()
    }

    #[test]
    fn the_local_tty_argv_is_the_argv_as_it_is_and_the_env_prefix_only_for_runs() {
        let t = LocalTransport::with_lookup(lookup(&["sudo", "systemctl"]), true);
        let args = crate::services::sudo_args(Op::Start, "foo.service").unwrap();
        let tty = t.tty_argv(&args).unwrap();
        assert_eq!(testutil::strs(&tty), args);
        assert_eq!(t.host(), None);
        assert_eq!(t.scope(), "\0local");
        let env = LocalTransport::env_argv(&v(&["systemctl", "x"]));
        assert_eq!(
            testutil::strs(&env),
            ["env", "LC_ALL=C", "SYSTEMD_COLORS=0", "systemctl", "x"]
        );
    }

    #[cfg(unix)]
    #[test]
    fn the_local_run_and_stream_start_the_program_with_the_exact_arguments_and_a_plain_locale() {
        use std::io::Read;
        let t = LocalTransport::with_lookup(Arc::new(|_| true), true);
        // macOS printenv takes one name only: ask a shell
        let argv = v(&["sh", "-c", "echo \"$LC_ALL $SYSTEMD_COLORS\""]);
        let out = t.run(&argv, LIST_TIMEOUT, &never());
        assert_eq!(
            out.code,
            Some(0),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(String::from_utf8_lossy(&out.stdout), "C 0\n");
        let mut s = t.stream(&v(&["echo", "a b", "--", "x'y"])).unwrap();
        let mut text = String::new();
        s.stdout.read_to_string(&mut text).unwrap();
        s.handle.wait();
        assert_eq!(text, "a b -- x'y\n");
        assert!(t.is_root(&never()).is_some());
    }

    /// The real thing, on a Linux machine with systemd: `cargo test --
    /// --ignored real_systemd`.
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "needs a running systemd"]
    fn real_systemd_lists_the_services_of_this_computer() {
        let t = LocalTransport::system();
        let l = fetch(&t, Scope::System, &never()).expect("systemctl answers");
        assert!(!l.units.is_empty());
        assert!(l.units.iter().all(|u| crate::services::valid_unit(&u.name)));
    }

    // ---- a server

    fn remote(
        answer: impl Fn(&[String]) -> CmdOutput + Send + Sync + 'static,
    ) -> (Arc<FakeCmd>, RemoteTransport) {
        let cmd = FakeCmd::new(answer);
        let session = testutil::session(Arc::clone(&cmd));
        let t = RemoteTransport::new(session, b"/srv/my app".to_vec());
        (cmd, t)
    }

    #[test]
    fn a_server_gets_the_script_over_the_session_and_its_list_is_parsed() {
        let (cmd, t) = remote(|_| testutil::ok(LIST));
        let l = fetch(&t, Scope::User, &never()).unwrap();
        assert_eq!(l.units[0].name, "ssh.service");
        let sent = cmd.remote_cmds();
        assert_eq!(sent.len(), 1);
        assert!(sent[0].contains("command -v 'systemctl'"), "{sent:?}");
        assert!(
            sent[0].contains("'systemctl' '--user' 'list-units'"),
            "{sent:?}"
        );
        assert!(sent[0].contains("head -c 16777216"), "{sent:?}");
        assert_eq!(t.host().as_deref(), Some("prod"));
    }

    #[test]
    fn a_server_without_systemctl_or_with_a_dead_ssh_is_told_so() {
        let (_c, t) = remote(|_| testutil::fail(127, "hdir: systemctl not found\n"));
        assert_eq!(
            fetch(&t, Scope::System, &never()),
            Err(ServicesError::Missing)
        );
        let (_c, t) = remote(|_| testutil::fail(255, "ssh: connect to host x port 22: refused"));
        assert!(matches!(
            fetch(&t, Scope::System, &never()),
            Err(ServicesError::Other(_))
        ));
        let (cmd, t) = remote(|_| testutil::ok(""));
        t.session.set_alive(false);
        assert!(fetch(&t, Scope::System, &never()).is_err());
        assert!(cmd.remote_cmds().is_empty());
        assert!(t.stream(&logs_args_ok()).is_err());
    }

    #[test]
    fn a_servers_root_is_asked_once_and_not_known_when_it_cannot_be_told() {
        let (cmd, t) = remote(|_| testutil::ok("0\n"));
        assert_eq!(t.is_root(&never()), Some(true));
        assert_eq!(t.is_root(&never()), Some(true));
        let sent = cmd.remote_cmds();
        assert_eq!(sent.len(), 1, "asked once: {sent:?}");
        assert!(sent[0].contains("'id' '-u'"), "{sent:?}");
        let (_c, t) = remote(|_| testutil::ok("1000\n"));
        assert_eq!(t.is_root(&never()), Some(false));
        let (_c, t) = remote(|_| testutil::ok("garbage\n"));
        assert_eq!(t.is_root(&never()), None);
        let (_c, t) = remote(|_| testutil::fail(127, ""));
        assert_eq!(t.is_root(&never()), None);
    }

    #[test]
    fn a_server_follows_the_journal_and_takes_a_terminal_job_through_the_session() {
        let cmd = FakeStreamCmd::new();
        let child = cmd.child();
        let t = RemoteTransport::new(cmd.session(), b"/srv/my app".to_vec());
        let s = t.stream(&logs_args_ok()).unwrap();
        let sent = cmd.remote_cmds();
        assert_eq!(sent.len(), 1);
        assert!(sent[0].contains("while read -r x <&3"), "{sent:?}");
        assert!(sent[0].contains("'journalctl' '-f' '-n' '500'"), "{sent:?}");
        drop((s, child));
        let args = crate::services::sudo_args(Op::Restart, "foo@bar\\x2dbaz.service").unwrap();
        let argv = t.tty_argv(&args).unwrap();
        let text = testutil::strs(&argv).join(" ");
        assert!(text.starts_with("ssh "), "{text}");
        assert!(text.contains(" -t "), "{text}");
        assert!(text.contains("cd -- '/srv/my app'"), "{text}");
        assert!(
            text.contains("exec 'sudo' 'systemctl' 'restart' '--' 'foo@bar\\x2dbaz.service'"),
            "{text}"
        );
    }

    #[test]
    fn a_remote_cut_is_told_by_the_bytes_and_any_other_141_is_a_failure() {
        let full = "x".repeat(OUTPUT_CAP);
        let (_c, t) = remote(move |_| CmdOutput {
            code: Some(141),
            stdout: full.clone().into_bytes(),
            stderr: Vec::new(),
        });
        let out = t.run(&list_args(Scope::System), LIST_TIMEOUT, &never());
        assert_eq!(out.code, Some(0), "a full cap is a cut");
        let (_c, t) = remote(|_| testutil::fail(141, "head: not found\n"));
        let out = t.run(&list_args(Scope::System), LIST_TIMEOUT, &never());
        assert_eq!(out.code, Some(141));
    }

    #[test]
    fn a_server_s_scope_is_its_user_host_and_port_and_never_the_local_one() {
        let (_c, t) = remote(|_| testutil::ok(""));
        let l = LocalTransport::with_lookup(lookup(&[]), true);
        assert_eq!(l.scope(), "\0local");
        assert_ne!(t.scope(), l.scope());
        assert!(t.scope().contains("prod-web"));
    }

    // ---- the worker

    #[test]
    fn no_list_is_asked_while_one_is_unread_so_an_error_is_never_replaced() {
        let asks = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let f = Fake::new({
            let asks = Arc::clone(&asks);
            move |a| match a.iter().any(|w| w == "list-units") {
                true => {
                    let n = asks.fetch_add(1, Ordering::SeqCst);
                    testutil::fail(1, &format!("boom {n}."))
                }
                false => testutil::ok(""),
            }
        });
        let l = Lister::spawn(f.clone(), Scope::User, Duration::from_millis(1));
        wait_for("an answer", || l.rx.waiting() > 0);
        // long enough for many intervals: a worker that waits asks in none
        std::thread::sleep(Duration::from_millis(100));
        let (asked, queued) = (f.list_calls(), l.rx.waiting());
        eprintln!("HDIR-356 unit lists unread after 100ms: {asked} asks, {queued} waiting");
        assert_eq!((asked, queued), (1, 1));
        // every answer asked for arrives, in order; reading lets the next be asked
        for n in 0..3 {
            let e = l.rx.recv_timeout(Duration::from_secs(30)).unwrap();
            let e = format!("{:?}", e.unwrap_err());
            assert!(e.contains(&format!("boom {n}.")), "{n}: {e}");
        }
    }

    #[test]
    fn the_lister_asks_again_every_interval_for_its_scope_and_stops_when_dropped() {
        let f = Fake::listing(LIST);
        let l = Lister::spawn(f.clone(), Scope::User, Duration::from_millis(10));
        let first = l.rx.recv_timeout(Duration::from_secs(30)).unwrap().unwrap();
        assert_eq!(first.units.len(), 1);
        wait_for("three asks", || {
            let _ = l.rx.try_recv();
            f.list_calls() >= 3
        });
        assert!(f.list_argvs().iter().all(|a| a[1] == "--user"));
        drop(l);
        // the one in flight may finish; then it is quiet
        std::thread::sleep(Duration::from_millis(100));
        let n = f.list_calls();
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(f.list_calls(), n);
    }

    #[test]
    fn a_refresh_asks_at_once_and_a_paused_lister_waits_until_resumed() {
        let f = Fake::listing(LIST);
        let l = Lister::spawn(f.clone(), Scope::System, Duration::from_secs(3600));
        l.rx.recv_timeout(Duration::from_secs(30)).unwrap().unwrap();
        assert_eq!(f.list_calls(), 1);
        l.refresh();
        l.rx.recv_timeout(Duration::from_secs(30)).unwrap().unwrap();
        assert_eq!(f.list_calls(), 2);
        l.set_paused(true);
        l.refresh();
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(f.list_calls(), 2, "quiet while paused");
        l.set_paused(false);
        wait_for("asks again", || f.list_calls() > 2);
    }

    #[test]
    fn the_list_is_asked_every_three_seconds() {
        assert_eq!(LIST_EVERY, Duration::from_secs(3));
    }

    #[test]
    fn closing_the_lister_cancels_the_call_in_flight() {
        struct Slow(Arc<AtomicBool>, Arc<AtomicBool>);
        impl Transport for Slow {
            fn run(&self, _a: &[String], _l: Duration, cancel: &AtomicBool) -> CmdOutput {
                self.0.store(true, Ordering::SeqCst);
                let start = Instant::now();
                while !cancel.load(Ordering::SeqCst) && start.elapsed() < Duration::from_secs(60) {
                    std::thread::sleep(Duration::from_millis(2));
                }
                self.1
                    .store(cancel.load(Ordering::SeqCst), Ordering::SeqCst);
                CmdOutput::default()
            }
            fn stream(&self, _a: &[String]) -> Result<Stream, String> {
                Err(String::new())
            }
            fn tty_argv(&self, _a: &[String]) -> Result<Vec<OsString>, String> {
                Ok(vec![])
            }
            fn host(&self) -> Option<String> {
                None
            }
            fn is_root(&self, _c: &AtomicBool) -> Option<bool> {
                None
            }
        }
        let (started, cancelled) = (
            Arc::new(AtomicBool::new(false)),
            Arc::new(AtomicBool::new(false)),
        );
        let l = Lister::spawn(
            Arc::new(Slow(Arc::clone(&started), Arc::clone(&cancelled))),
            Scope::System,
            Duration::from_secs(3600),
        );
        wait_for("started", || started.load(Ordering::SeqCst));
        drop(l);
        wait_for("cancelled", || cancelled.load(Ordering::SeqCst));
    }
}
