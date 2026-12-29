//! Running the commands of [`crate::docker`] (HDIR-197): the [`Transport`]
//! that reaches docker (this computer, or a server over its ssh session),
//! the listing worker that asks every few seconds, and the one-shot
//! actions. Everything that blocks runs on a worker thread, never the UI's.

use crate::coalesce;
use std::ffi::OsString;
use std::io::Read;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::time::Duration;
use std::time::Instant;

use crate::docker::{
    DockerConfig, DockerError, Listing, MISSING_CODE, OUTPUT_CAP, Op, classify, local_argv,
    local_program, op_args, parse_ps, ps_args, remote_script, remote_script_capped,
    remote_script_follow,
};
use crate::docker_places::{Place, inspect_args, parse_places};
use crate::fold_view::Node;
use crate::monitor_remote::{CloseGuard, run_bounded};
use crate::session::{Cmd, CmdOutput, RemoteSession, Stream};

/// How long `ps` may take.
pub const LIST_TIMEOUT: Duration = Duration::from_secs(10);
/// How long an action may take (`stop` waits 10 s for the container).
pub const OP_TIMEOUT: Duration = Duration::from_secs(60);
/// How often the list is asked for again.
pub const LIST_EVERY: Duration = Duration::from_secs(3);

/// How docker is reached.
pub trait Transport: Send + Sync {
    /// Run `docker <args>` to completion. Blocks: a worker only. A program
    /// that is not there is the exit code [`crate::docker::MISSING_CODE`].
    fn run(&self, args: &[String], limit: Duration, cancel: &AtomicBool) -> CmdOutput;
    /// Run an action (start, stop...) like [`run`](Self::run); on a
    /// server, when its time is up it is stopped there too, so no second
    /// action can meet it still running. Closing the pane does not stop an
    /// action: it finishes and says how it went.
    fn run_action(&self, args: &[String], limit: Duration, cancel: &AtomicBool) -> CmdOutput {
        self.run(args, limit, cancel)
    }
    /// Start `docker <args>` as a child that keeps running (the logs).
    fn stream(&self, args: &[String]) -> Result<Stream, String>;
    /// The argv that runs `docker <args>` on the terminal (the shell in a
    /// container); the app suspends the screen and runs it.
    fn tty_argv(&self, args: &[String]) -> Result<Vec<OsString>, DockerError>;
    /// The server this is about (`None`: this computer).
    fn host(&self) -> Option<String>;
    /// The session that goes over, for a server.
    fn session(&self) -> Option<Arc<RemoteSession>> {
        None
    }
    /// The program the person asked for with `[docker] command`.
    fn asked_program(&self) -> Option<String>;
    /// Which docker this is, for telling that two panes act on the same
    /// containers: this computer, or a server's address.
    fn scope(&self) -> String {
        "\0local".into()
    }
}

/// A transport that reaches nothing (what tests that do not care about
/// docker get, so that none of them can start the real one).
pub struct Unavailable;

impl Transport for Unavailable {
    fn run(&self, _a: &[String], _l: Duration, _c: &AtomicBool) -> CmdOutput {
        missing_output()
    }
    fn stream(&self, _a: &[String]) -> Result<Stream, String> {
        Err(DockerError::Missing.message(None))
    }
    fn tty_argv(&self, _a: &[String]) -> Result<Vec<OsString>, DockerError> {
        Err(DockerError::Missing)
    }
    fn host(&self) -> Option<String> {
        None
    }
    fn asked_program(&self) -> Option<String> {
        None
    }
}

/// What a run answers when there is no program to run.
fn missing_output() -> CmdOutput {
    CmdOutput {
        code: Some(MISSING_CODE),
        stdout: Vec::new(),
        stderr: b"hdir: docker not found".to_vec(),
    }
}

/// This computer's docker (or podman).
pub struct LocalTransport {
    cfg: DockerConfig,
    have: Arc<dyn Fn(&str) -> bool + Send + Sync>,
}

impl LocalTransport {
    /// `PATH` as it is now.
    pub fn system(cfg: DockerConfig) -> Self {
        Self {
            cfg,
            have: crate::sysmon::Env::system().have,
        }
    }

    /// With another way to find programs (tests).
    pub fn with_lookup(cfg: DockerConfig, have: Arc<dyn Fn(&str) -> bool + Send + Sync>) -> Self {
        Self { cfg, have }
    }

    fn argv(&self, args: &[String]) -> Option<Vec<OsString>> {
        let program = local_program(&self.cfg, &*self.have)?;
        Some(local_argv(&program, args))
    }
}

impl Transport for LocalTransport {
    fn run(&self, args: &[String], limit: Duration, cancel: &AtomicBool) -> CmdOutput {
        match self.argv(args) {
            Some(argv) => run_capped(&argv, limit, cancel, OUTPUT_CAP),
            None => missing_output(),
        }
    }

    fn stream(&self, args: &[String]) -> Result<Stream, String> {
        let argv = self
            .argv(args)
            .ok_or_else(|| DockerError::Missing.message(self.cfg.command.as_deref()))?;
        crate::session::SystemCmd.spawn_stream(&argv)
    }

    fn tty_argv(&self, args: &[String]) -> Result<Vec<OsString>, DockerError> {
        self.argv(args).ok_or(DockerError::Missing)
    }

    fn host(&self) -> Option<String> {
        None
    }

    fn asked_program(&self) -> Option<String> {
        self.cfg.command.clone()
    }
}

/// A server's docker over its ssh session.
pub struct RemoteTransport {
    session: Arc<RemoteSession>,
    command: Option<String>,
    cwd: Vec<u8>,
}

impl RemoteTransport {
    /// `cwd`: the folder the terminal job starts in on the server.
    pub fn new(session: Arc<RemoteSession>, cfg: &DockerConfig, cwd: Vec<u8>) -> Self {
        Self {
            session,
            command: cfg.command.clone(),
            cwd,
        }
    }

    fn script(&self, args: &[String]) -> Vec<u8> {
        remote_script(self.command.as_deref(), args)
    }
}

impl Transport for RemoteTransport {
    fn session(&self) -> Option<Arc<RemoteSession>> {
        Some(Arc::clone(&self.session))
    }

    fn run_action(&self, args: &[String], limit: Duration, cancel: &AtomicBool) -> CmdOutput {
        let script = remote_script_follow(self.command.as_deref(), args);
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

    fn run(&self, args: &[String], limit: Duration, cancel: &AtomicBool) -> CmdOutput {
        match run_bounded(
            &self.session,
            &remote_script_capped(self.command.as_deref(), args),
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

    fn stream(&self, args: &[String]) -> Result<Stream, String> {
        self.session
            .follow_stream(&remote_script_follow(self.command.as_deref(), args))
            .map_err(|e| e.message())
    }

    fn tty_argv(&self, args: &[String]) -> Result<Vec<OsString>, DockerError> {
        let script = String::from_utf8_lossy(&self.script(args)).into_owned();
        Ok(crate::remote::remote_tty_argv(
            &self.session.target,
            &self.cwd,
            &script,
        ))
    }

    fn host(&self) -> Option<String> {
        Some(self.session.name.clone())
    }

    fn asked_program(&self) -> Option<String> {
        self.command.clone()
    }

    fn scope(&self) -> String {
        let t = &self.session.target;
        // NUL parts: no alias or user name can spell the local scope
        format!("ssh\0{}\0{}", t.host, t.port.map_or(0, u32::from))
    }
}

/// Run `argv` to completion, reading at most `cap` bytes of its output: past
/// that the child is killed and what was read is the output (exit 0: a cut
/// is not a failure). Stopped by `cancel` or after `limit` like
/// [`crate::session::run_cancellable`]. Blocks: a worker only.
pub fn run_capped(
    argv: &[OsString],
    limit: Duration,
    cancel: &AtomicBool,
    cap: usize,
) -> CmdOutput {
    // the capped reader is the unix one; Windows takes the plain runner
    if cfg!(windows) {
        return crate::session::run_cancellable(argv, limit, cancel);
    }
    let failed = |msg: String| CmdOutput {
        code: None,
        stdout: Vec::new(),
        stderr: msg.into_bytes(),
    };
    let Some((prog, args)) = argv.split_first() else {
        return failed("empty command".into());
    };
    let mut command = std::process::Command::new(prog);
    command
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // its own group: the whole of it is killed, helpers included
        command.process_group(0);
    }
    let mut child = match command.spawn() {
        Ok(c) => c,
        Err(e) => return failed(format!("{}: {e}", prog.to_string_lossy())),
    };
    fn read_capped(
        pipe: Option<impl Read + Send + 'static>,
        cap: usize,
        full: Option<Arc<AtomicBool>>,
    ) -> std::thread::JoinHandle<Vec<u8>> {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            if let Some(p) = pipe {
                let _ = p.take(cap as u64).read_to_end(&mut buf);
            }
            if let Some(f) = full
                && buf.len() >= cap
            {
                f.store(true, Ordering::SeqCst);
            }
            buf
        })
    }
    // set by the reader only when it got the whole cap
    let capped = Arc::new(AtomicBool::new(false));
    let out = read_capped(child.stdout.take(), cap, Some(Arc::clone(&capped)));
    let err = read_capped(child.stderr.take(), cap, None);
    let kill = |child: &mut std::process::Child| {
        crate::session::kill_group(child, crate::session::KILL_FOR, || {
            out.is_finished() && err.is_finished()
        });
        let _ = child.wait();
    };
    let deadline = Instant::now() + limit;
    let mut cut = false;
    let mut why: Option<&str> = None;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) if capped.load(Ordering::SeqCst) => {
                cut = true;
                kill(&mut child);
                break None;
            }
            Ok(None) if cancel.load(Ordering::SeqCst) => {
                why = Some(crate::session::cancelled_msg());
                kill(&mut child);
                break None;
            }
            Ok(None) if Instant::now() >= deadline => {
                why = Some(crate::session::timeout_msg());
                kill(&mut child);
                break None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(5)),
            Err(_) => {
                kill(&mut child);
                break None;
            }
        }
    };
    let stdout = out.join().unwrap_or_default();
    let mut stderr = err.join().unwrap_or_default();
    if let Some(w) = why {
        stderr = w.as_bytes().to_vec();
    }
    CmdOutput {
        // a child that ended on the broken pipe the cap made is a cut, too
        code: if cut
            || (why.is_none() && stdout.len() >= cap && status.is_some_and(|s| s.code().is_none()))
        {
            Some(0)
        } else {
            status.and_then(|s| s.code())
        },
        stdout,
        stderr,
    }
}

/// What a finished command that failed says, as a [`DockerError`].
fn failure(out: &CmdOutput) -> DockerError {
    classify(out.code, &String::from_utf8_lossy(&out.stderr))
}

/// `docker ps` once: the list, or why not.
pub fn fetch(t: &dyn Transport, cancel: &AtomicBool) -> Result<Listing, DockerError> {
    let out = t.run(&ps_args(), LIST_TIMEOUT, cancel);
    if out.code == Some(0) {
        let mut list = parse_ps(&out.stdout);
        if out.stdout.len() >= OUTPUT_CAP {
            list.notes.push(crate::tr!(
                "docker 출력이 16 MiB에서 잘려 목록이 모자랄 수 있음",
                "docker output cut at 16 MiB: the list may be incomplete"
            ));
        }
        Ok(list)
    } else {
        Err(failure(&out))
    }
}

/// One action on a container: what docker printed, or why it failed.
pub fn run_op(t: &dyn Transport, op: Op, id: &str, cancel: &AtomicBool) -> Result<String, String> {
    let args = op_args(op, id)?;
    let out = t.run_action(&args, OP_TIMEOUT, cancel);
    if out.code == Some(0) {
        let text = String::from_utf8_lossy(&out.stdout);
        let first = text.lines().map(str::trim).find(|l| !l.is_empty());
        Ok(first.unwrap_or("").chars().take(200).collect())
    } else {
        Err(failure(&out).message(t.asked_program().as_deref()))
    }
}

/// All `docker inspect` says of one container.
pub fn fetch_inspect(t: &dyn Transport, id: &str, cancel: &AtomicBool) -> Result<Node, String> {
    let out = t.run(&crate::docker_inspect::args(id)?, LIST_TIMEOUT, cancel);
    if out.code != Some(0) {
        return Err(failure(&out).message(t.asked_program().as_deref()));
    }
    crate::docker_inspect::parse(&out.stdout)
}

/// Where these containers come from: `docker inspect` once.
pub fn fetch_places(
    t: &dyn Transport,
    ids: &[String],
    cancel: &AtomicBool,
) -> Result<Vec<Place>, String> {
    let args = inspect_args(ids)?;
    let out = t.run(&args, LIST_TIMEOUT, cancel);
    let (places, unread) = parse_places(&out.stdout);
    // (one container of a stack may be gone: the others have answered)
    if !places.is_empty() {
        return Ok(places);
    }
    if out.code != Some(0) {
        return Err(failure(&out).message(t.asked_program().as_deref()));
    }
    if unread > 0 {
        return Err(crate::tr!(
            "docker의 답을 읽지 못함",
            "docker's answer could not be read"
        ));
    }
    Ok(places)
}

/// What the listing worker sends.
pub type ListResult = Result<Listing, DockerError>;

/// The worker that asks for the list now and then until it is dropped.
pub struct Lister {
    pub rx: coalesce::Receiver<ListResult>,
    wake: Sender<()>,
    paused: Arc<AtomicBool>,
    /// Dropping it cancels the call in flight.
    _guard: CloseGuard,
}

impl Lister {
    pub fn spawn(t: Arc<dyn Transport>, every: Duration) -> Self {
        Self::spawn_counted(t, every, &Arc::default())
    }

    /// As [`spawn`](Self::spawn), `readers` counting the workers still alive.
    pub fn spawn_counted(t: Arc<dyn Transport>, every: Duration, readers: &Arc<()>) -> Self {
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
            .name("hdir-docker".into())
            .spawn(move || {
                // until the call in flight has been stopped or has ended
                let _alive = alive;
                // ends when the pane is gone
                while tx.wait_read() {
                    // an ask made before this one began is answered by it
                    while wake_rx.try_recv().is_ok() {}
                    if !worker_paused.load(Ordering::SeqCst) {
                        let result = fetch(&*t, &closed);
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
    use std::sync::Mutex;

    type Answer = Box<dyn Fn(&[String]) -> CmdOutput + Send + Sync>;

    pub struct Fake {
        pub calls: Mutex<Vec<Vec<String>>>,
        pub ttys: Mutex<Vec<Vec<String>>>,
        pub streams: Arc<crate::testutil::FakeStreamCmd>,
        answer: Answer,
        host: Option<String>,
    }

    impl Fake {
        pub fn new(answer: impl Fn(&[String]) -> CmdOutput + Send + Sync + 'static) -> Arc<Self> {
            Arc::new(Self {
                calls: Mutex::new(Vec::new()),
                ttys: Mutex::new(Vec::new()),
                streams: crate::testutil::FakeStreamCmd::new(),
                answer: Box::new(answer),
                host: None,
            })
        }

        /// Answers `ps` with `list` and every other call with success.
        pub fn listing(list: &str) -> Arc<Self> {
            let list = list.to_string();
            Self::new(move |a| {
                if a.first().map(String::as_str) == Some("ps") {
                    crate::testutil::ok(&list)
                } else {
                    crate::testutil::ok("")
                }
            })
        }

        pub fn on_host(self: Arc<Self>, host: &str) -> Arc<Self> {
            let mut me = Arc::try_unwrap(self).ok().expect("not shared yet");
            me.host = Some(host.to_string());
            Arc::new(me)
        }

        /// The calls other than `ps`.
        pub fn actions(&self) -> Vec<Vec<String>> {
            self.calls
                .lock()
                .unwrap()
                .iter()
                .filter(|a| a.first().map(String::as_str) != Some("ps"))
                .cloned()
                .collect()
        }

        pub fn ps_calls(&self) -> usize {
            self.calls
                .lock()
                .unwrap()
                .iter()
                .filter(|a| a.first().map(String::as_str) == Some("ps"))
                .count()
        }
    }

    impl Transport for Fake {
        fn run(&self, args: &[String], _l: Duration, _c: &AtomicBool) -> CmdOutput {
            self.calls.lock().unwrap().push(args.to_vec());
            (self.answer)(args)
        }
        fn stream(&self, args: &[String]) -> Result<Stream, String> {
            let argv: Vec<OsString> = args.iter().map(OsString::from).collect();
            self.streams.spawn_stream(&argv)
        }
        fn tty_argv(&self, args: &[String]) -> Result<Vec<OsString>, DockerError> {
            self.ttys.lock().unwrap().push(args.to_vec());
            let mut v = vec![OsString::from("fake-docker")];
            v.extend(args.iter().map(OsString::from));
            Ok(v)
        }
        fn host(&self) -> Option<String> {
            self.host.clone()
        }
        fn asked_program(&self) -> Option<String> {
            None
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
    use std::sync::atomic::Ordering;
    use std::time::Instant;

    const ID: &str = "3f2a1b0c9d8e7f6a5b4c3d2e1f0a9b8c7d6e5f4a3b2c1d0e9f8a7b6c5d4e3f2a";

    fn line(id: &str, name: &str) -> String {
        format!(
            "{{\"ID\":\"{id}\",\"Names\":\"{name}\",\"Image\":\"i\",\"State\":\"running\",\"Status\":\"Up\"}}\n"
        )
    }

    fn never() -> AtomicBool {
        AtomicBool::new(false)
    }

    fn lookup(names: &'static [&'static str]) -> Arc<dyn Fn(&str) -> bool + Send + Sync> {
        Arc::new(move |p| names.contains(&p))
    }

    #[cfg(unix)]
    mod capped {
        use super::*;

        fn sh(script: &str) -> Vec<OsString> {
            vec!["/bin/sh".into(), "-c".into(), script.into()]
        }

        #[test]
        fn output_past_the_cap_kills_the_child_and_is_cut() {
            let start = Instant::now();
            let out = run_capped(
                &sh("exec yes line"),
                Duration::from_secs(30),
                &never(),
                1000,
            );
            assert_eq!(out.stdout.len(), 1000);
            assert_eq!(out.code, Some(0));
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "it did not run on"
            );
        }

        #[test]
        fn short_output_and_its_exit_code_pass_as_they_are() {
            let out = run_capped(
                &sh("echo hi; echo bad >&2; exit 3"),
                LIST_TIMEOUT,
                &never(),
                1000,
            );
            assert_eq!(out.code, Some(3));
            assert_eq!(out.stdout, b"hi\n");
            assert_eq!(out.stderr, b"bad\n");
        }

        #[test]
        fn a_cancel_or_the_limit_stops_it() {
            let cancel = Arc::new(AtomicBool::new(false));
            let c2 = Arc::clone(&cancel);
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(50));
                c2.store(true, Ordering::SeqCst);
            });
            let start = Instant::now();
            let out = run_capped(&sh("exec sleep 30"), Duration::from_secs(30), &cancel, 1000);
            assert_eq!(out.code, None);
            assert!(start.elapsed() < Duration::from_secs(10));
            let start = Instant::now();
            let out = run_capped(
                &sh("exec sleep 30"),
                Duration::from_millis(100),
                &never(),
                1000,
            );
            assert_eq!(out.code, None);
            assert!(start.elapsed() < Duration::from_secs(10));
        }

        #[test]
        fn a_program_that_closes_stdout_and_then_fails_is_a_failure() {
            let out = run_capped(
                &sh("exec >&-; echo bad >&2; sleep 0.2; exit 1"),
                LIST_TIMEOUT,
                &never(),
                1000,
            );
            assert_eq!(out.code, Some(1));
            assert_eq!(out.stderr, b"bad\n");
        }

        #[test]
        fn a_program_that_is_not_there_is_a_spawn_failure() {
            let argv = vec![OsString::from("/nonexistent/hdir-no-such-tool")];
            let out = run_capped(&argv, LIST_TIMEOUT, &never(), 1000);
            assert_eq!(out.code, None);
            assert!(!out.stderr.is_empty());
        }
    }

    #[test]
    fn a_list_cut_by_the_cap_says_so() {
        let f = Fake::new(|_| {
            let text = line(ID, "web") + &" ".repeat(crate::docker::OUTPUT_CAP);
            testutil::ok(&text)
        });
        let l = fetch(&*f, &never()).unwrap();
        assert_eq!(l.containers.len(), 1);
        assert_eq!(l.notes.len(), 1, "{:?}", l.notes);
        let f = Fake::new(|_| testutil::ok(&line(ID, "web")));
        assert!(fetch(&*f, &never()).unwrap().notes.is_empty());
    }

    #[test]
    fn a_server_command_is_capped_and_its_logs_end_with_stdin() {
        let (cmd, t) = remote(|_| testutil::ok(""));
        t.run(&crate::docker::ps_args(), LIST_TIMEOUT, &never());
        let sent = cmd.remote_cmds();
        assert!(sent[0].contains("head -c 16777216"), "{sent:?}");
        assert!(!sent[0].contains("exec \"$D\""), "{sent:?}");
        let streams = FakeStreamCmd::new();
        let _child = streams.child();
        let t = RemoteTransport::new(streams.session(), &DockerConfig::default(), vec![]);
        let _s = t.stream(&crate::docker::logs_args(ID).unwrap()).unwrap();
        let sent = streams.remote_cmds();
        assert!(sent[0].contains("while read -r x <&3"), "{sent:?}");
        // the shell on a terminal is the program itself
        let argv = t.tty_argv(&crate::docker::exec_args(ID).unwrap()).unwrap();
        assert!(testutil::strs(&argv).join(" ").contains("exec \"$D\""));
    }

    #[test]
    fn a_server_s_scope_is_its_user_host_and_port_and_never_the_local_one() {
        let (_c, t) = remote(|_| testutil::ok(""));
        let l = LocalTransport::with_lookup(DockerConfig::default(), lookup(&[]));
        assert_eq!(l.scope(), "\0local");
        assert_ne!(t.scope(), l.scope());
        assert!(t.scope().contains("prod-web"));
        // a server aliased "local" is not this computer
        let cmd = FakeCmd::new(|_| testutil::ok(""));
        let session = Arc::new(RemoteSession::new(
            "local".into(),
            crate::remote::SshTarget {
                host: "local".into(),
                port: Some(2222),
                control_path: "/tmp/x".into(),
            },
            crate::remote::RemoteOs::Linux,
            crate::remote::ScpMode::Sftp,
            cmd,
        ));
        let r = RemoteTransport::new(session, &DockerConfig::default(), vec![]);
        assert_ne!(r.scope(), l.scope());
        assert!(r.scope().contains("2222"), "{}", r.scope());
        let (_c, same_host_other_port) = remote(|_| testutil::ok(""));
        assert_ne!(r.scope(), same_host_other_port.scope());
    }

    #[test]
    fn a_remote_cut_is_told_by_the_bytes_and_any_other_141_is_a_failure() {
        let cap = crate::docker::OUTPUT_CAP;
        let full = "x".repeat(cap);
        let (_c, t) = remote(move |_| CmdOutput {
            code: Some(141),
            stdout: full.clone().into_bytes(),
            stderr: Vec::new(),
        });
        let out = t.run(&crate::docker::ps_args(), LIST_TIMEOUT, &never());
        assert_eq!(out.code, Some(0), "a full cap is a cut");
        let (_c, t) = remote(|_| testutil::fail(141, "head: not found\n"));
        let out = t.run(&crate::docker::ps_args(), LIST_TIMEOUT, &never());
        assert_eq!(out.code, Some(141));
        assert!(matches!(fetch(&t, &never()), Err(DockerError::Other(_))));
    }

    #[test]
    fn a_paused_lister_does_not_ask_until_it_is_resumed() {
        let f = Fake::listing(&line(ID, "web"));
        let l = Lister::spawn(f.clone(), Duration::from_millis(10));
        l.rx.recv_timeout(Duration::from_secs(30)).unwrap().unwrap();
        l.set_paused(true);
        std::thread::sleep(Duration::from_millis(100));
        let n = f.ps_calls();
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(f.ps_calls(), n, "quiet while paused");
        l.set_paused(false);
        wait_for("asks again", || {
            let _ = l.rx.try_recv();
            f.ps_calls() > n
        });
    }

    #[test]
    fn the_list_is_asked_every_three_seconds() {
        assert_eq!(LIST_EVERY, Duration::from_secs(3));
    }

    // ---- this computer

    #[test]
    fn without_a_program_nothing_is_started_and_it_is_the_missing_code() {
        let t = LocalTransport::with_lookup(DockerConfig::default(), lookup(&[]));
        let out = t.run(&crate::docker::ps_args(), LIST_TIMEOUT, &never());
        assert_eq!(out.code, Some(crate::docker::MISSING_CODE));
        assert_eq!(fetch(&t, &never()), Err(DockerError::Missing));
        assert!(t.stream(&crate::docker::logs_args(ID).unwrap()).is_err());
        assert_eq!(
            t.tty_argv(&crate::docker::exec_args(ID).unwrap()),
            Err(DockerError::Missing)
        );
    }

    #[test]
    fn the_local_tty_argv_is_the_program_and_the_arguments() {
        let t = LocalTransport::with_lookup(DockerConfig::default(), lookup(&["podman"]));
        let args = crate::docker::exec_args(ID).unwrap();
        let argv = t.tty_argv(&args).unwrap();
        assert_eq!(argv[0], OsString::from("podman"));
        assert_eq!(argv.len(), args.len() + 1);
        assert_eq!(argv[1], OsString::from("exec"));
        assert_eq!(t.host(), None);
    }

    #[test]
    fn a_configured_program_is_named_in_the_messages() {
        let cfg = DockerConfig {
            command: Some("nerdctl".into()),
        };
        let t = LocalTransport::with_lookup(cfg, lookup(&[]));
        assert_eq!(t.asked_program().as_deref(), Some("nerdctl"));
        let plain = LocalTransport::with_lookup(DockerConfig::default(), lookup(&[]));
        assert_eq!(plain.asked_program(), None);
    }

    /// The real runners, with `echo` standing in for docker: the arguments
    /// reach the program one by one, with no shell between.
    #[cfg(unix)]
    #[test]
    fn the_local_run_and_stream_start_the_program_with_the_exact_arguments() {
        use std::io::Read;
        let cfg = DockerConfig {
            command: Some("/bin/echo".into()),
        };
        let t = LocalTransport::with_lookup(cfg, Arc::new(|_| true));
        let out = t.run(&crate::docker::ps_args(), LIST_TIMEOUT, &never());
        assert_eq!(out.code, Some(0));
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            "ps -a --no-trunc --format {{json .}}\n"
        );
        let mut s = t.stream(&crate::docker::logs_args(ID).unwrap()).unwrap();
        let mut text = String::new();
        s.stdout.read_to_string(&mut text).unwrap();
        s.handle.wait();
        assert_eq!(text, format!("logs -f --tail 500 -- {ID}\n"));
    }

    // ---- a server

    fn remote(
        answer: impl Fn(&[String]) -> CmdOutput + Send + Sync + 'static,
    ) -> (Arc<FakeCmd>, RemoteTransport) {
        let cmd = FakeCmd::new(answer);
        let session = testutil::session(Arc::clone(&cmd));
        let t = RemoteTransport::new(session, &DockerConfig::default(), b"/srv/my app".to_vec());
        (cmd, t)
    }

    #[test]
    fn a_server_gets_the_script_over_the_session_and_its_list_is_parsed() {
        let list = line(ID, "web");
        let (cmd, t) = remote(move |_| testutil::ok(&list));
        let l = fetch(&t, &never()).unwrap();
        assert_eq!(l.containers[0].name, "web");
        let sent = cmd.remote_cmds();
        assert_eq!(sent.len(), 1);
        assert!(
            sent[0].contains("command -v docker || command -v podman"),
            "{sent:?}"
        );
        assert!(sent[0].contains("'--format' '{{json .}}'"), "{sent:?}");
        assert_eq!(t.host().as_deref(), Some("prod"));
    }

    #[test]
    fn a_server_without_docker_or_with_a_closed_socket_is_told_so() {
        let (_c, t) = remote(|_| testutil::fail(127, "hdir: docker not found\n"));
        assert_eq!(fetch(&t, &never()), Err(DockerError::Missing));
        let (_c, t) = remote(|_| {
            testutil::fail(
                1,
                "permission denied while trying to connect to the Docker daemon socket",
            )
        });
        assert_eq!(fetch(&t, &never()), Err(DockerError::Permission));
        // ssh itself failing is not a docker problem
        let (_c, t) = remote(|_| testutil::fail(255, "ssh: connect to host x port 22: refused"));
        assert!(matches!(fetch(&t, &never()), Err(DockerError::Other(_))));
    }

    #[test]
    fn a_server_follows_logs_and_takes_a_terminal_job_through_the_session() {
        let cmd = FakeStreamCmd::new();
        let child = cmd.child();
        let session = cmd.session();
        let t = RemoteTransport::new(session, &DockerConfig::default(), b"/srv/my app".to_vec());
        let s = t.stream(&crate::docker::logs_args(ID).unwrap()).unwrap();
        let sent = cmd.remote_cmds();
        assert_eq!(sent.len(), 1);
        assert!(
            sent[0].contains(&format!("'logs' '-f' '--tail' '500' '--' '{ID}'")),
            "{sent:?}"
        );
        drop((s, child));
        let argv = t.tty_argv(&crate::docker::exec_args(ID).unwrap()).unwrap();
        let text = testutil::strs(&argv).join(" ");
        assert!(text.starts_with("ssh "), "{text}");
        assert!(text.contains(" -t "), "{text}");
        assert!(text.contains("cd -- '/srv/my app'"), "{text}");
        assert!(
            text.contains(&format!("'exec' '-it' '--' '{ID}' 'sh' '-c'")),
            "{text}"
        );
    }

    #[test]
    fn a_dead_session_does_not_run_anything() {
        let (cmd, t) = remote(|_| testutil::ok(""));
        t.session.set_alive(false);
        let r = fetch(&t, &never());
        assert!(matches!(r, Err(DockerError::Other(_))), "{r:?}");
        assert!(cmd.remote_cmds().is_empty());
        assert!(t.stream(&crate::docker::logs_args(ID).unwrap()).is_err());
    }

    // ---- fetch and actions over a fake

    #[test]
    fn an_action_runs_its_arguments_and_reports_docker_s_answer() {
        let f = Fake::new(|a| {
            if a[0] == "stop" {
                testutil::ok(&format!("{ID}\n"))
            } else {
                testutil::fail(1, "Error response from daemon: conflict\n")
            }
        });
        assert_eq!(run_op(&*f, Op::Stop, ID, &never()), Ok(ID.to_string()));
        assert_eq!(
            run_op(&*f, Op::Remove, ID, &never()),
            Err("Error response from daemon: conflict".to_string())
        );
        assert_eq!(
            f.calls.lock().unwrap().clone(),
            vec![
                vec!["stop".to_string(), "--".into(), ID.into()],
                vec!["rm".to_string(), "--".into(), ID.into()]
            ]
        );
    }

    #[test]
    fn an_action_with_a_bad_id_is_refused_before_anything_runs() {
        let f = Fake::new(|_| testutil::ok(""));
        for bad in ["--all", "web", ""] {
            assert!(run_op(&*f, Op::Remove, bad, &never()).is_err());
        }
        assert!(f.calls.lock().unwrap().is_empty());
    }

    #[test]
    fn a_failed_ps_says_what_is_wrong() {
        let f = Fake::new(|_| {
            testutil::fail(
                1,
                "Cannot connect to the Docker daemon at unix:///var/run/docker.sock. Is the docker daemon running?",
            )
        });
        assert_eq!(fetch(&*f, &never()), Err(DockerError::Daemon));
    }

    // ---- the worker

    fn wait_for(what: &str, ok: impl Fn() -> bool) {
        let start = Instant::now();
        while !ok() {
            assert!(start.elapsed() < Duration::from_secs(30), "{what}");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn the_lister_asks_again_every_interval_and_stops_when_dropped() {
        let f = Fake::listing(&line(ID, "web"));
        let l = Lister::spawn(f.clone(), Duration::from_millis(10));
        let first = l.rx.recv_timeout(Duration::from_secs(30)).unwrap().unwrap();
        assert_eq!(first.containers.len(), 1);
        wait_for("three asks", || {
            let _ = l.rx.try_recv();
            f.ps_calls() >= 3
        });
        drop(l);
        // the one in flight may finish; then it is quiet
        std::thread::sleep(Duration::from_millis(100));
        let n = f.ps_calls();
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(f.ps_calls(), n);
    }

    #[test]
    fn no_list_is_asked_while_one_is_unread_so_an_error_is_never_replaced() {
        let asks = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let f = Fake::new({
            let asks = Arc::clone(&asks);
            move |a| match a.first().map(String::as_str) == Some("ps") {
                true => {
                    let n = asks.fetch_add(1, Ordering::SeqCst);
                    testutil::fail(1, &format!("boom {n}."))
                }
                false => testutil::ok(""),
            }
        });
        let l = Lister::spawn(f.clone(), Duration::from_millis(1));
        wait_for("an answer", || l.rx.waiting() > 0);
        // long enough for many intervals: a worker that waits asks in none
        std::thread::sleep(Duration::from_millis(100));
        let (asked, queued) = (f.ps_calls(), l.rx.waiting());
        eprintln!("HDIR-356 container lists unread after 100ms: {asked} asks, {queued} waiting");
        assert_eq!((asked, queued), (1, 1));
        // every answer asked for arrives, in order; reading lets the next be asked
        for n in 0..3 {
            let e = l.rx.recv_timeout(Duration::from_secs(30)).unwrap();
            let e = format!("{:?}", e.unwrap_err());
            assert!(e.contains(&format!("boom {n}.")), "{n}: {e}");
        }
    }

    #[test]
    fn a_refresh_asks_at_once_without_waiting_for_the_interval() {
        let f = Fake::listing(&line(ID, "web"));
        let l = Lister::spawn(f.clone(), Duration::from_secs(3600));
        l.rx.recv_timeout(Duration::from_secs(30)).unwrap().unwrap();
        assert_eq!(f.ps_calls(), 1);
        l.refresh();
        l.rx.recv_timeout(Duration::from_secs(30)).unwrap().unwrap();
        assert_eq!(f.ps_calls(), 2);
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
            fn tty_argv(&self, _a: &[String]) -> Result<Vec<OsString>, DockerError> {
                Ok(vec![])
            }
            fn host(&self) -> Option<String> {
                None
            }
            fn asked_program(&self) -> Option<String> {
                None
            }
        }
        let (started, cancelled) = (
            Arc::new(AtomicBool::new(false)),
            Arc::new(AtomicBool::new(false)),
        );
        let l = Lister::spawn(
            Arc::new(Slow(Arc::clone(&started), Arc::clone(&cancelled))),
            Duration::from_secs(3600),
        );
        wait_for("started", || started.load(Ordering::SeqCst));
        drop(l);
        wait_for("cancelled", || cancelled.load(Ordering::SeqCst));
    }
}
