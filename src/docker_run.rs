//! Running the commands of [`crate::docker`] (HDIR-197): the [`Transport`]
//! that reaches docker (this computer, or a server over its ssh session),
//! the listing worker that asks every few seconds, and the one-shot
//! actions. Everything that blocks runs on a worker thread, never the UI's.

use std::ffi::OsString;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::Duration;

use crate::docker::{
    DockerConfig, DockerError, Listing, MISSING_CODE, Op, classify, local_argv, local_program,
    op_args, parse_ps, ps_args, remote_script,
};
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
    /// Start `docker <args>` as a child that keeps running (the logs).
    fn stream(&self, args: &[String]) -> Result<Stream, String>;
    /// The argv that runs `docker <args>` on the terminal (the shell in a
    /// container); the app suspends the screen and runs it.
    fn tty_argv(&self, args: &[String]) -> Result<Vec<OsString>, DockerError>;
    /// The server this is about (`None`: this computer).
    fn host(&self) -> Option<String>;
    /// The program the person asked for with `[docker] command`.
    fn asked_program(&self) -> Option<String>;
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
            Some(argv) => crate::session::run_cancellable(&argv, limit, cancel),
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
    fn run(&self, args: &[String], limit: Duration, cancel: &AtomicBool) -> CmdOutput {
        match run_bounded(&self.session, &self.script(args), cancel, limit) {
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
            .follow_stream(&self.script(args))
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
}

/// What a finished command that failed says, as a [`DockerError`].
fn failure(out: &CmdOutput) -> DockerError {
    classify(out.code, &String::from_utf8_lossy(&out.stderr))
}

/// `docker ps` once: the list, or why not.
pub fn fetch(t: &dyn Transport, cancel: &AtomicBool) -> Result<Listing, DockerError> {
    let out = t.run(&ps_args(), LIST_TIMEOUT, cancel);
    if out.code == Some(0) {
        Ok(parse_ps(&out.stdout))
    } else {
        Err(failure(&out))
    }
}

/// One action on a container: what docker printed, or why it failed.
pub fn run_op(t: &dyn Transport, op: Op, id: &str, cancel: &AtomicBool) -> Result<String, String> {
    let args = op_args(op, id)?;
    let out = t.run(&args, OP_TIMEOUT, cancel);
    if out.code == Some(0) {
        let text = String::from_utf8_lossy(&out.stdout);
        let first = text.lines().map(str::trim).find(|l| !l.is_empty());
        Ok(first.unwrap_or("").chars().take(200).collect())
    } else {
        Err(failure(&out).message(t.asked_program().as_deref()))
    }
}

/// What the listing worker sends.
pub type ListResult = Result<Listing, DockerError>;

/// The worker that asks for the list now and then until it is dropped.
pub struct Lister {
    pub rx: Receiver<ListResult>,
    wake: Sender<()>,
    /// Dropping it cancels the call in flight.
    _guard: CloseGuard,
}

impl Lister {
    pub fn spawn(t: Arc<dyn Transport>, every: Duration) -> Self {
        let (tx, rx) = mpsc::channel();
        let (wake, wake_rx) = mpsc::channel::<()>();
        let guard = CloseGuard::new();
        let closed = guard.flag();
        // a thread that cannot start leaves `rx` disconnected: the pane says so
        let _ = std::thread::Builder::new()
            .name("hdir-docker".into())
            .spawn(move || {
                loop {
                    // an ask made before this one began is answered by it
                    while wake_rx.try_recv().is_ok() {}
                    let result = fetch(&*t, &closed);
                    if closed.load(Ordering::SeqCst) || tx.send(result).is_err() {
                        break;
                    }
                    if let Err(RecvTimeoutError::Disconnected) = wake_rx.recv_timeout(every) {
                        break;
                    }
                }
            });
        Self {
            rx,
            wake,
            _guard: guard,
        }
    }

    /// Ask again now.
    pub fn refresh(&self) {
        let _ = self.wake.send(());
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
            assert!(start.elapsed() < Duration::from_secs(10), "{what}");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn the_lister_asks_again_every_interval_and_stops_when_dropped() {
        let f = Fake::listing(&line(ID, "web"));
        let l = Lister::spawn(f.clone(), Duration::from_millis(10));
        let first = l.rx.recv_timeout(Duration::from_secs(10)).unwrap().unwrap();
        assert_eq!(first.containers.len(), 1);
        wait_for("three asks", || f.ps_calls() >= 3);
        drop(l);
        // the one in flight may finish; then it is quiet
        std::thread::sleep(Duration::from_millis(100));
        let n = f.ps_calls();
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(f.ps_calls(), n);
    }

    #[test]
    fn a_refresh_asks_at_once_without_waiting_for_the_interval() {
        let f = Fake::listing(&line(ID, "web"));
        let l = Lister::spawn(f.clone(), Duration::from_secs(3600));
        l.rx.recv_timeout(Duration::from_secs(10)).unwrap().unwrap();
        assert_eq!(f.ps_calls(), 1);
        l.refresh();
        l.rx.recv_timeout(Duration::from_secs(10)).unwrap().unwrap();
        assert_eq!(f.ps_calls(), 2);
    }

    #[test]
    fn closing_the_lister_cancels_the_call_in_flight() {
        struct Slow(Arc<AtomicBool>, Arc<AtomicBool>);
        impl Transport for Slow {
            fn run(&self, _a: &[String], _l: Duration, cancel: &AtomicBool) -> CmdOutput {
                self.0.store(true, Ordering::SeqCst);
                let start = Instant::now();
                while !cancel.load(Ordering::SeqCst) && start.elapsed() < Duration::from_secs(10) {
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
