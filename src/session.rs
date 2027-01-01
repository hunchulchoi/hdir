//! SSH sessions: ControlMaster connect / check / reconnect and remote listing.
//!
//! All process spawning goes through [`Cmd`] so the flows are testable with a
//! fake runner. Argv construction lives in [`crate::remote`].
//!
//! Decisions:
//! - A session is shared (`Arc`) by every panel showing that server. Its
//!   `alive` flag flips to false the first time any command exits 255 (ssh's
//!   own failure code); Enter on a dead panel reconnects and flips it back.
//! - Interactive auth (password, host key) runs `ssh -fN` with the real
//!   terminal; everything else is `BatchMode=yes`.

use std::ffi::OsString;
use std::io::{Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::loader::Listing;
use crate::panel::{Listed, finish_listing};
use crate::platform::{os_from_bytes, remote_bytes};
use crate::remote::{
    RemoteEntry, RemoteOs, ScpMode, SshTarget, check_argv, exec_argv, list_cmd, master_argv,
    parse_listing, parse_uname, scp_mode_from_version, sftp_argv, sh_quote,
};
use crate::sftp::{Sftp, SftpError};
use crate::sftp_panel;
use crate::vfs::Vfs;

/// Status text of a panel whose connection died.
pub fn disconnected_msg() -> &'static str {
    crate::i18n::t(
        "연결 끊김 · Enter로 재연결",
        "Disconnected · Enter to reconnect",
    )
}

/// Result of one finished process. `code` is `None` when it could not be
/// spawned or was killed by a signal (the reason is in `stderr`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CmdOutput {
    pub code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

/// Runs external commands; replaceable in tests.
pub trait Cmd: Send + Sync {
    /// Run to completion with captured output and no stdin.
    fn run(&self, argv: &[OsString]) -> CmdOutput;
    /// Like [`run`](Self::run) for a command that leaves a process running
    /// behind it (a login that starts a master), which must not be waited for.
    fn run_detaching(&self, argv: &[OsString]) -> CmdOutput {
        self.run(argv)
    }
    /// Like [`run`](Self::run), given up after `limit`.
    fn run_within(&self, argv: &[OsString], _limit: Duration) -> CmdOutput {
        self.run(argv)
    }
    /// Run attached to the real terminal (prompts); output is not captured.
    fn run_interactive(&self, argv: &[OsString]) -> CmdOutput;
    /// Like [`run_interactive`](Self::run_interactive) for an `ssh` command,
    /// with what ssh logged as `stderr`; nothing, when a signal ended it.
    fn run_logged(&self, argv: &[OsString]) -> CmdOutput {
        self.run_interactive(argv)
    }
    /// Like [`run`](Self::run) for file transfers, which may legitimately take
    /// longer than [`CMD_TIMEOUT`] (a dead link is still caught by ssh's
    /// ServerAlive options).
    fn run_transfer(&self, argv: &[OsString]) -> CmdOutput {
        self.run(argv)
    }
    /// Like [`run_transfer`](Self::run_transfer), but stopped (with
    /// [`cancelled_msg`]) as soon as `cancel` is set.
    fn run_cancellable(&self, argv: &[OsString], _cancel: &AtomicBool) -> CmdOutput {
        self.run_transfer(argv)
    }
    /// Like [`run_cancellable`](Self::run_cancellable), with its own timeout
    /// `limit` (shorter than [`TRANSFER_TIMEOUT`]).
    fn run_cancellable_within(
        &self,
        argv: &[OsString],
        _limit: Duration,
        cancel: &AtomicBool,
    ) -> CmdOutput {
        self.run_cancellable(argv, cancel)
    }
    /// How long a cancelled [`crate::monitor_remote::run_bounded`] waits for
    /// [`run_cancellable`](Self::run_cancellable) to have killed its command.
    /// A test sets its own, so that it does not race a loaded machine.
    fn stop_grace(&self) -> Duration {
        Duration::from_millis(100)
    }
    /// Like [`run_cancellable`](Self::run_cancellable) with `stdin` on the
    /// command's standard input, stopped after `limit`.
    fn run_with_stdin(
        &self,
        _argv: &[OsString],
        _stdin: &[u8],
        _limit: Duration,
        _cancel: &AtomicBool,
    ) -> Result<CmdOutput, String> {
        Err(crate::i18n::t("표준 입력을 보낼 수 없음", "stdin not supported").into())
    }
    /// Start a command that keeps running (a log being followed): stdin is a
    /// pipe that stays open and is never written to, so closing it (or
    /// [`StreamHandle::kill`]) is the stop signal.
    fn spawn_stream(&self, _argv: &[OsString]) -> Result<Stream, String> {
        Err(crate::i18n::t("지원하지 않음", "Not supported").into())
    }
    /// Open an SFTP connection (see [`crate::remote::sftp_argv`]). Only the
    /// real runner starts anything.
    fn open_sftp(&self, _argv: &[OsString], _limit: Duration) -> Result<Sftp, SftpError> {
        Err(SftpError::Disconnected(
            crate::i18n::t("지원하지 않음", "Not supported").into(),
        ))
    }
    /// `from | to`, stopped when `cancel` is set (see [`run_pipe_cancellable`]).
    fn run_pipe(
        &self,
        _from: &[OsString],
        _to: &[OsString],
        _cancel: &AtomicBool,
    ) -> (CmdOutput, CmdOutput) {
        let no = spawn_failed("pipe not supported");
        (no.clone(), no)
    }
}

/// A command that is still running; its output is read as it comes.
pub trait StreamHandle: Send + Sync {
    /// Stop it now (and what it started). Never waits, may be called from any
    /// thread and more than once.
    fn kill(&self);
    /// Wait for it to end and give its exit code (`None`: no code).
    fn wait(&self) -> Option<i32>;
    /// Like [`wait`](Self::wait), for `limit` at most; `None`: still running.
    fn wait_for(&self, limit: Duration) -> Option<Option<i32>>;
    /// Write `bytes` into its stdin, which stays open. Blocks until it took
    /// them, or was killed.
    fn feed(&self, _bytes: &[u8]) -> Result<(), String> {
        Err(crate::i18n::t("지원하지 않음", "Not supported").into())
    }
}

/// A long-lived child: what it prints, and the handle to stop it.
pub struct Stream {
    pub stdout: Box<dyn Read + Send>,
    pub stderr: Box<dyn Read + Send>,
    pub handle: Arc<dyn StreamHandle>,
}

/// Stderr text of a command stopped through its cancel flag.
pub fn cancelled_msg() -> &'static str {
    crate::i18n::t("취소됨", "Cancelled")
}

/// Stderr text of a command that was killed for running too long.
pub fn timeout_msg() -> &'static str {
    crate::i18n::t("시간 초과", "Timed out")
}

/// Hard limit for any non-interactive command run through [`SystemCmd`].
pub const CMD_TIMEOUT: Duration = Duration::from_secs(30);

/// Upper bound for a single scp.
pub const TRANSFER_TIMEOUT: Duration = Duration::from_secs(6 * 3600);

/// The real process runner.
pub struct SystemCmd;

/// Run `argv` to completion with captured output, killing it after `limit`
/// (then `code` is `None` and stderr is [`timeout_msg`]). On unix the command
/// gets its own process group: the whole group is killed, so helpers it
/// spawned (scp's ssh) cannot keep the output pipes open, and the SIGHUP of a
/// terminal that closes does not reach it (the end of hdir waits for an
/// upload).
pub fn run_limited(argv: &[OsString], limit: Duration) -> CmdOutput {
    run_with(argv, limit, None)
}

/// Like [`run_limited`], also stopped once `cancel` is set (then `code` is
/// `None` and stderr is [`cancelled_msg`]).
pub fn run_cancellable(argv: &[OsString], limit: Duration, cancel: &AtomicBool) -> CmdOutput {
    run_with(argv, limit, Some(cancel))
}

fn run_with(argv: &[OsString], limit: Duration, cancel: Option<&AtomicBool>) -> CmdOutput {
    if cfg!(windows) {
        return run_through_files(argv, None, limit, cancel, false).0;
    }
    let Some((prog, args)) = argv.split_first() else {
        return spawn_failed("empty command");
    };
    let mut command = Command::new(prog);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let mut child = match command.spawn() {
        Ok(c) => c,
        Err(e) => return spawn_failed(&format!("{}: {e}", prog.to_string_lossy())),
    };
    fn drain(pipe: Option<impl Read + Send + 'static>) -> std::thread::JoinHandle<Vec<u8>> {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            if let Some(mut p) = pipe {
                let _ = p.read_to_end(&mut buf);
            }
            buf
        })
    }
    let out = drain(child.stdout.take());
    let err = drain(child.stderr.take());
    let deadline = Instant::now() + limit;
    let mut cancelled = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) if Instant::now() >= deadline || cancel.is_some_and(is_set) => {
                cancelled = Instant::now() < deadline;
                kill_group(&mut child, KILL_FOR, || {
                    out.is_finished() && err.is_finished()
                });
                let _ = child.wait();
                break None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(5)),
            Err(_) => break None,
        }
    };
    let stdout = out.join().unwrap_or_default();
    let stderr = err.join().unwrap_or_default();
    match status {
        Some(st) => CmdOutput {
            code: st.code(),
            stdout,
            stderr,
        },
        None if cancelled => spawn_failed(cancelled_msg()),
        None => spawn_failed(timeout_msg()),
    }
}

/// Run `from | to` (from's stdout into to's stdin), both killed together
/// after `limit` or once `cancel` is set (each output then has `code: None`
/// and [`timeout_msg`] / [`cancelled_msg`]). On unix both share one new
/// process group, so helpers they spawned (ssh) die with them.
pub fn run_pipe_cancellable(
    from: &[OsString],
    to: &[OsString],
    limit: Duration,
    cancel: &AtomicBool,
) -> (CmdOutput, CmdOutput) {
    if cfg!(windows) {
        return run_pipe_through_file(from, to, limit, cancel);
    }
    let (Some((pa, aa)), Some((pb, ab))) = (from.split_first(), to.split_first()) else {
        return (spawn_failed("empty command"), spawn_failed("empty command"));
    };
    let mut ca = Command::new(pa);
    ca.args(aa)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        ca.process_group(0);
    }
    let mut a = match ca.spawn() {
        Ok(c) => c,
        Err(e) => {
            let f = spawn_failed(&format!("{}: {e}", pa.to_string_lossy()));
            return (f, CmdOutput::default());
        }
    };
    let mut cb = Command::new(pb);
    cb.args(ab).stdout(Stdio::piped()).stderr(Stdio::piped());
    match a.stdout.take() {
        Some(o) => cb.stdin(Stdio::from(o)),
        None => cb.stdin(Stdio::null()),
    };
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        if let Ok(pg) = i32::try_from(a.id()) {
            cb.process_group(pg);
        }
    }
    let mut b = match cb.spawn() {
        Ok(c) => c,
        Err(e) => {
            kill_tree(&mut a, true);
            let _ = a.wait();
            let f = spawn_failed(&format!("{}: {e}", pb.to_string_lossy()));
            return (CmdOutput::default(), f);
        }
    };
    fn drain(pipe: Option<impl Read + Send + 'static>) -> std::thread::JoinHandle<Vec<u8>> {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            if let Some(mut p) = pipe {
                let _ = p.read_to_end(&mut buf);
            }
            buf
        })
    }
    let (ea, ob, eb) = (
        drain(a.stderr.take()),
        drain(b.stdout.take()),
        drain(b.stderr.take()),
    );
    let deadline = Instant::now() + limit;
    let (mut sa, mut sb) = (None, None);
    let stopped = loop {
        if sa.is_none() {
            sa = a.try_wait().ok().flatten();
        }
        if sb.is_none() {
            sb = b.try_wait().ok().flatten();
        }
        if sa.is_some() && sb.is_some() {
            break None;
        }
        if Instant::now() >= deadline || is_set(cancel) {
            // `a` leads the group `b` joined: one kill stops both. One of the
            // two is not reaped, so the group's number is still theirs.
            kill_group(&mut a, KILL_FOR, || {
                ea.is_finished() && ob.is_finished() && eb.is_finished()
            });
            let _ = b.kill();
            let _ = a.wait();
            let _ = b.wait();
            break Some(if is_set(cancel) {
                cancelled_msg()
            } else {
                timeout_msg()
            });
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    let (err_a, out_b, err_b) = (
        ea.join().unwrap_or_default(),
        ob.join().unwrap_or_default(),
        eb.join().unwrap_or_default(),
    );
    if let Some(msg) = stopped {
        return (spawn_failed(msg), spawn_failed(msg));
    }
    let code = |s: Option<std::process::ExitStatus>| s.and_then(|s| s.code());
    (
        CmdOutput {
            code: code(sa),
            stdout: Vec::new(),
            stderr: err_a,
        },
        CmdOutput {
            code: code(sb),
            stdout: out_b,
            stderr: err_b,
        },
    )
}

// ---- running through files (Windows OpenSSH) ----
//
// Win32-OpenSSH's ssh.exe does not exit when its stdout is a pipe, nor when
// it is given data on stdin; with stdin empty and the output going to files
// it behaves. On Windows every command therefore runs this way, and a
// "pipe" becomes two runs through a temporary file. The code is portable
// so it is tested everywhere.

/// A `tar … -C dir …` as the same command without `-C`, to be started in
/// `dir`: tar.exe reads its arguments in the system's code page, which may
/// not have every character of `dir`.
fn tar_started_in(argv: &[OsString]) -> Option<(Vec<OsString>, &OsString)> {
    if argv.first()? != "tar" {
        return None;
    }
    let i = argv.iter().position(|a| a == "-C")?;
    let dir = argv.get(i + 1)?;
    Some(([&argv[..i], &argv[i + 2..]].concat(), dir))
}

/// Run `argv` with `stdin` (empty when `None`), stdout and stderr captured
/// in temporary files; stopped like [`run_cancellable`]. Returns the output
/// (with `stdout` read back) and, when `keep_out`, the stdout file itself
/// rewound instead (then `stdout` stays empty).
pub fn run_through_files(
    argv: &[OsString],
    stdin: Option<std::fs::File>,
    limit: Duration,
    cancel: Option<&AtomicBool>,
    keep_out: bool,
) -> (CmdOutput, Option<std::fs::File>) {
    try_through_files(argv, stdin, limit, cancel, keep_out, false)
        .unwrap_or_else(|why| (spawn_failed(&why), None))
}

/// [`run_cancellable`] for Windows, away from hdir's own console: a program
/// that changes the code page of its console (winget) and is killed would
/// leave it changed for the shell hdir was started from.
pub fn run_off_console(argv: &[OsString], limit: Duration, cancel: &AtomicBool) -> CmdOutput {
    try_through_files(argv, None, limit, Some(cancel), false, true)
        .unwrap_or_else(|why| (spawn_failed(&why), None))
        .0
}

/// [`run_through_files`], `Err` when nothing was started.
fn try_through_files(
    argv: &[OsString],
    stdin: Option<std::fs::File>,
    limit: Duration,
    cancel: Option<&AtomicBool>,
    keep_out: bool,
    off_console: bool,
) -> Result<(CmdOutput, Option<std::fs::File>), String> {
    use std::io::Seek;
    let moved = tar_started_in(argv).filter(|_| cfg!(windows));
    let (argv, dir) = match &moved {
        Some((argv, dir)) => (&argv[..], Some(dir)),
        None => (argv, None),
    };
    let Some((prog, args)) = argv.split_first() else {
        return Err("empty command".into());
    };
    let files = tempfile::tempfile().and_then(|o| Ok((o, tempfile::tempfile()?)));
    let failed = |e: std::io::Error| crate::tr!("임시 파일: {e}", "temp file: {e}");
    let (mut out, mut err) = files.map_err(failed)?;
    let o2 = out.try_clone().map_err(failed)?;
    let e2 = err.try_clone().map_err(failed)?;
    let mut command = Command::new(prog);
    command.args(args).stdout(o2).stderr(e2);
    if let Some(dir) = dir {
        command.current_dir(dir);
    }
    match stdin {
        Some(f) => command.stdin(Stdio::from(f)),
        None => command.stdin(Stdio::null()),
    };
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    #[cfg(windows)]
    if off_console {
        use std::os::windows::process::CommandExt;
        command.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
        // a batch file (npm's) that names a program must not get the one in
        // the folder hdir was started in: cmd looks there first without this
        command.env("NoDefaultCurrentDirectoryInExePath", "1");
        // nor may the settings of that folder be read (npm looks for them)
        if let Some(neutral) = std::env::var_os("SystemRoot").filter(|_| dir.is_none()) {
            command.current_dir(neutral);
        }
    }
    #[cfg(not(windows))]
    let _ = off_console;
    let alone = crate::jump_host::asks_nobody(argv);
    crate::jump_host::nor_ask(&mut command, argv);
    let mut child = command
        .spawn()
        .map_err(|e| format!("{}: {e}", prog.to_string_lossy()))?;
    // what a batch file starts is stopped with it, and the ssh of a jump host.
    // (That one starts once the first has read its settings. To hold the first
    // back until it is in the job would cost every command up to 0.1 s.)
    #[cfg(windows)]
    let held = (off_console || alone)
        .then(|| crate::preview_hook::contain_running(&child))
        .flatten();
    let deadline = Instant::now() + limit;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Ok(st),
            Ok(None) if Instant::now() >= deadline || cancel.is_some_and(is_set) => {
                let cancelled = Instant::now() < deadline;
                kill_tree(&mut child, true);
                let _ = child.wait();
                break Err(if cancelled {
                    cancelled_msg()
                } else {
                    timeout_msg()
                });
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(5)),
            Err(_) => break Err(crate::i18n::t("실행 실패", "Failed to run")),
        }
    };
    #[cfg(windows)]
    if let Some(held) = held {
        match &status {
            // what it left running stays
            Ok(_) => held.release(),
            Err(_) => drop(held),
        }
    }
    let read_all = |f: &mut std::fs::File| -> Vec<u8> {
        let mut v = Vec::new();
        if f.rewind().is_ok() {
            let _ = f.read_to_end(&mut v);
        }
        v
    };
    let mut stderr = read_all(&mut err);
    if alone {
        stderr = crate::jump_host::without_our_words(&stderr);
    }
    Ok(match status {
        Err(msg) => (spawn_failed(msg), None),
        Ok(st) => {
            if keep_out {
                let kept = out.rewind().ok().map(|()| out);
                (
                    CmdOutput {
                        code: st.code(),
                        stdout: Vec::new(),
                        stderr,
                    },
                    kept,
                )
            } else {
                let stdout = read_all(&mut out);
                (
                    CmdOutput {
                        code: st.code(),
                        stdout,
                        stderr,
                    },
                    None,
                )
            }
        }
    })
}

/// `from | to` as two runs through a temporary file ([`run_through_files`]):
/// `to` starts only once `from` finished well.
pub fn run_pipe_through_file(
    from: &[OsString],
    to: &[OsString],
    limit: Duration,
    cancel: &AtomicBool,
) -> (CmdOutput, CmdOutput) {
    let (a, file) = run_through_files(from, None, limit, Some(cancel), true);
    let Some(file) = file.filter(|_| a.code == Some(0)) else {
        return (a, CmdOutput::default());
    };
    if let [prog, dst] = to
        && prog == crate::untar::UNTAR
    {
        return (a, untar_file(file, Path::new(dst), cancel));
    }
    let (b, _) = run_through_files(to, Some(file), limit, Some(cancel), false);
    (a, b)
}

/// [`crate::untar::unpack`] of `file` into `dst`, told as a command's run.
fn untar_file(file: std::fs::File, dst: &Path, cancel: &AtomicBool) -> CmdOutput {
    match crate::untar::unpack(std::io::BufReader::new(file), dst, cancel) {
        Ok(skips) => CmdOutput {
            code: Some(0),
            stdout: skips.to_stdout(),
            ..CmdOutput::default()
        },
        Err(_) if is_set(cancel) => spawn_failed(cancelled_msg()),
        Err(msg) => CmdOutput {
            code: Some(1),
            stdout: Vec::new(),
            stderr: msg.into_bytes(),
        },
    }
}

fn is_set(flag: &AtomicBool) -> bool {
    flag.load(Ordering::SeqCst)
}

/// Kill `child`, and its whole process group when it leads one.
fn kill_tree(child: &mut std::process::Child, group: bool) {
    #[cfg(unix)]
    if group && let Ok(pid) = libc::pid_t::try_from(child.id()) {
        // SAFETY: plain syscall; the group id is our own child's pid.
        unsafe {
            libc::kill(-pid, libc::SIGKILL);
        }
    }
    #[cfg(not(unix))]
    let _ = group;
    let _ = child.kill();
}

/// How long [`kill_group`] goes on for a command whose output is read.
pub(crate) const KILL_FOR: Duration = Duration::from_secs(2);

/// Kill the group `leader` leads, again and again until `closed` (nobody holds
/// the pipes its members were given), for `limit` at most. Once is not enough
/// on macOS: a process that is being started at that moment does not get the
/// signal of its group (measured on a busy Mac: 49 of 1093 shells left one),
/// runs on, and keeps the pipes open.
///
/// The leader must not be reaped yet: until then its number, which is the
/// group's, is not given to anybody else.
pub(crate) fn kill_group(
    leader: &mut std::process::Child,
    limit: Duration,
    closed: impl Fn() -> bool,
) {
    let end = Instant::now() + limit;
    loop {
        kill_tree(leader, true);
        if closed() || Instant::now() >= end {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// A child until it is reaped, then only its exit code: its pid may belong to
/// another process by then and must not be signalled.
enum Running {
    Child {
        /// What ends with it when it is killed: the ssh of a jump host. Before
        /// `child`, whose number is its own only as long as that is there.
        #[cfg(windows)]
        job: Option<crate::preview_hook::job::Contained>,
        child: std::process::Child,
    },
    Ended(Option<i32>),
}

/// The real long-lived child of [`Cmd::spawn_stream`].
struct ChildHandle {
    child: std::sync::Mutex<Running>,
    /// Kept so the child's stdin stays open until it is killed.
    stdin: std::sync::Mutex<Option<std::process::ChildStdin>>,
    group: bool,
}

impl ChildHandle {
    /// Its exit code if it is over (it is reaped then).
    fn look(&self) -> Option<Option<i32>> {
        let Ok(mut child) = self.child.lock() else {
            return Some(None);
        };
        let code = match &mut *child {
            Running::Ended(code) => return Some(*code),
            Running::Child { child: c, .. } => match c.try_wait() {
                Ok(Some(st)) => st.code(),
                Ok(None) => return None,
                Err(_) => None,
            },
        };
        // it ended by itself: what it left running stays
        #[cfg(windows)]
        if let Running::Child { job, .. } = &mut *child
            && let Some(job) = job.take()
        {
            job.release();
        }
        *child = Running::Ended(code);
        Some(code)
    }
}

impl StreamHandle for ChildHandle {
    fn kill(&self) {
        if let Ok(mut child) = self.child.lock()
            && let Running::Child {
                child: c,
                #[cfg(windows)]
                job,
            } = &mut *child
        {
            kill_tree(c, self.group);
            #[cfg(windows)]
            drop(job.take());
        }
        if let Ok(mut stdin) = self.stdin.lock() {
            stdin.take();
        }
    }

    fn wait(&self) -> Option<i32> {
        loop {
            if let Some(code) = self.look() {
                return code;
            }
            // kill() takes the lock between two looks
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn wait_for(&self, limit: Duration) -> Option<Option<i32>> {
        let start = Instant::now();
        loop {
            if let Some(code) = self.look() {
                return Some(code);
            }
            if start.elapsed() >= limit {
                return None;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn feed(&self, bytes: &[u8]) -> Result<(), String> {
        let mut stdin = self.stdin.lock().unwrap_or_else(|e| e.into_inner());
        let Some(pipe) = stdin.as_mut() else {
            return Err(cancelled_msg().into());
        };
        let wrote = pipe.write_all(bytes).and_then(|()| pipe.flush());
        wrote.map_err(|e| e.to_string())
    }
}

fn spawn_stream(argv: &[OsString], off_console: bool) -> Result<Stream, String> {
    let Some((prog, args)) = argv.split_first() else {
        return Err("empty command".into());
    };
    let mut command = Command::new(prog);
    command
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    #[cfg(windows)]
    if off_console && let Some(neutral) = std::env::var_os("SystemRoot") {
        // (it would keep the folder hdir was started in from being deleted)
        command.current_dir(neutral);
    }
    let alone = crate::jump_host::asks_nobody(argv);
    crate::jump_host::nor_ask(&mut command, argv);
    let mut stream = stream_of(command, off_console, alone)?;
    if alone {
        stream.stderr = Box::new(crate::jump_host::WithoutOurWords::new(stream.stderr));
    }
    Ok(stream)
}

/// A program on this computer that is given nothing to read, off hdir's own
/// console or terminal: `command` has its arguments, folder and variables.
/// What stops it stops all that it started; what it leaves running when it
/// ends by itself stays.
pub(crate) fn stream_alone(mut command: Command) -> Result<Stream, String> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        // (gpg would ask there, over the screen)
        .env_remove("GPG_TTY");
    // A session of its own, whose number is that of its group and the pid:
    // what asks on `/dev/tty` (sudo, ssh) fails at once, instead of writing
    // its question over the screen and stopping there.
    #[cfg(unix)]
    // SAFETY: `setsid` may be called between fork and exec, and nothing else
    // is done there.
    unsafe {
        std::os::unix::process::CommandExt::pre_exec(&mut command, || {
            libc::setsid();
            Ok(())
        });
    }
    stream_of(command, true, true)
}

/// Start `command`, whose pipes are set.
fn stream_of(mut command: Command, off_console: bool, alone: bool) -> Result<Stream, String> {
    let prog = command.get_program().to_os_string();
    let failed = |e: std::io::Error| format!("{}: {e}", prog.to_string_lossy());
    #[cfg(windows)]
    let (mut child, job) = if off_console {
        crate::preview_hook::job::spawn_off_console(&mut command).map_err(failed)?
    } else if alone {
        crate::preview_hook::job::spawn(&mut command).map_err(failed)?
    } else {
        (command.spawn().map_err(failed)?, None)
    };
    #[cfg(not(windows))]
    let _ = (off_console, alone);
    #[cfg(not(windows))]
    let mut child = command.spawn().map_err(failed)?;
    let (Some(stdout), Some(stderr)) = (child.stdout.take(), child.stderr.take()) else {
        kill_tree(&mut child, cfg!(unix));
        let _ = child.wait();
        return Err("no pipes".into());
    };
    let handle = ChildHandle {
        stdin: std::sync::Mutex::new(child.stdin.take()),
        child: std::sync::Mutex::new(Running::Child {
            #[cfg(windows)]
            job,
            child,
        }),
        group: cfg!(unix),
    };
    Ok(Stream {
        stdout: Box::new(stdout),
        stderr: Box::new(stderr),
        handle: Arc::new(handle),
    })
}

/// [`SystemCmd`] away from hdir's own console on Windows, for a program that
/// writes on it (see [`run_off_console`]).
pub struct OffConsoleCmd;

impl Cmd for OffConsoleCmd {
    fn run(&self, argv: &[OsString]) -> CmdOutput {
        run_off_console(argv, CMD_TIMEOUT, &AtomicBool::new(false))
    }
    fn run_interactive(&self, argv: &[OsString]) -> CmdOutput {
        SystemCmd.run_interactive(argv)
    }
    fn spawn_stream(&self, argv: &[OsString]) -> Result<Stream, String> {
        spawn_stream(argv, true)
    }
}

impl Cmd for SystemCmd {
    fn open_sftp(&self, argv: &[OsString], limit: Duration) -> Result<Sftp, SftpError> {
        Sftp::start(argv, limit)
    }
    fn run(&self, argv: &[OsString]) -> CmdOutput {
        run_limited(argv, CMD_TIMEOUT)
    }
    fn run_detaching(&self, argv: &[OsString]) -> CmdOutput {
        // files, not pipes: a program left running (a ProxyCommand) would
        // hold a pipe open and the read would never end
        run_through_files(argv, None, CMD_TIMEOUT, None, false).0
    }
    fn run_within(&self, argv: &[OsString], limit: Duration) -> CmdOutput {
        run_limited(argv, limit)
    }
    fn spawn_stream(&self, argv: &[OsString]) -> Result<Stream, String> {
        spawn_stream(argv, false)
    }
    fn run_transfer(&self, argv: &[OsString]) -> CmdOutput {
        run_limited(argv, TRANSFER_TIMEOUT)
    }
    fn run_cancellable(&self, argv: &[OsString], cancel: &AtomicBool) -> CmdOutput {
        run_cancellable(argv, TRANSFER_TIMEOUT, cancel)
    }
    fn run_cancellable_within(
        &self,
        argv: &[OsString],
        limit: Duration,
        cancel: &AtomicBool,
    ) -> CmdOutput {
        run_cancellable(argv, limit, cancel)
    }
    fn run_with_stdin(
        &self,
        argv: &[OsString],
        stdin: &[u8],
        limit: Duration,
        cancel: &AtomicBool,
    ) -> Result<CmdOutput, String> {
        use std::io::{Seek, Write};
        // a file, not a pipe: see `run_through_files`
        let file = tempfile::tempfile().and_then(|mut f| {
            f.write_all(stdin)?;
            f.rewind()?;
            Ok(f)
        });
        let file = file.map_err(|e| crate::tr!("임시 파일: {e}", "temp file: {e}"))?;
        try_through_files(argv, Some(file), limit, Some(cancel), false, false).map(|r| r.0)
    }
    fn run_pipe(
        &self,
        from: &[OsString],
        to: &[OsString],
        cancel: &AtomicBool,
    ) -> (CmdOutput, CmdOutput) {
        run_pipe_cancellable(from, to, TRANSFER_TIMEOUT, cancel)
    }
    fn run_interactive(&self, argv: &[OsString]) -> CmdOutput {
        let Some((prog, args)) = argv.split_first() else {
            return spawn_failed("empty command");
        };
        match Command::new(prog).args(args).status() {
            Ok(st) => CmdOutput {
                code: st.code(),
                ..CmdOutput::default()
            },
            Err(e) => spawn_failed(&format!("{}: {e}", prog.to_string_lossy())),
        }
    }
    fn run_logged(&self, argv: &[OsString]) -> CmdOutput {
        let run = |argv: &[OsString]| self.run_interactive(argv);
        logged(argv, &run, &mut std::io::stderr())
    }
}

/// The most that is read of a log, from its end.
const LOG_MAX: u64 = 64 * 1024;

/// The end of an ssh log file; nothing when it cannot be read.
pub(crate) fn log_tail(log: &Path) -> Vec<u8> {
    let mut said = Vec::new();
    let _ = std::fs::File::open(log).and_then(|mut f| {
        let from = f.metadata()?.len().saturating_sub(LOG_MAX);
        f.seek(std::io::SeekFrom::Start(from))?;
        f.take(LOG_MAX).read_to_end(&mut said)
    });
    said
}

/// `run` the ssh command `argv` with its log in a file, and take that along.
/// ssh keeps the terminal, stderr too: it asks there, and tells to touch a
/// security key only if stderr is one. The log goes to `echo` afterwards: a
/// warning of a login that worked stays in the terminal, as without a file.
pub(crate) fn logged(
    argv: &[OsString],
    run: &dyn Fn(&[OsString]) -> CmdOutput,
    echo: &mut dyn std::io::Write,
) -> CmdOutput {
    logged_in(&std::env::temp_dir(), argv, run, echo)
}

/// [`logged`] with the log in a folder of `temp`.
fn logged_in(
    temp: &Path,
    argv: &[OsString],
    run: &dyn Fn(&[OsString]) -> CmdOutput,
    echo: &mut dyn std::io::Write,
) -> CmdOutput {
    // (for this user only, and gone at the end)
    let log = crate::temp_copy::file(crate::temp_copy::SSH_LOG, temp, b"");
    let (Some((ssh, args)), Ok(log)) = (argv.split_first(), log) else {
        return run(argv);
    };
    let mut argv = vec![ssh.clone(), "-E".into(), log.as_os_str().to_owned()];
    argv.extend_from_slice(args);
    let mut out = run(&argv);
    let said = log_tail(&log);
    // (a Windows console takes no other bytes)
    let _ = echo.write_all(String::from_utf8_lossy(&said).as_bytes());
    if out.code.is_some() {
        out.stderr = said;
    }
    out
}

/// Lines of ssh that a failed login shows, and characters of one.
const REASON_LINES: usize = 6;
const REASON_CHARS: usize = 300;

/// The last lines of `stderr`, without escape sequences, empty lines and what
/// is said again and again. Other unsafe characters stay: who draws it cleans
/// it.
fn last_words(stderr: &[u8]) -> Vec<String> {
    let mut text = crate::follow::Follow::new();
    text.feed(stderr);
    let mut lines: Vec<String> = Vec::new();
    for line in text.texts() {
        let line = line.trim();
        if !line.is_empty() && lines.last().is_none_or(|l| l != line) {
            lines.push(line.to_string());
        }
    }
    let from = lines.len().saturating_sub(REASON_LINES);
    let cut = |l: String| match l.char_indices().nth(REASON_CHARS) {
        Some((at, _)) => format!("{}…", &l[..at]),
        None => l,
    };
    lines.drain(from..).map(cut).collect()
}

/// The line of a reason ([`start_master`]) that says most in one line.
pub fn in_one_line(reason: &str) -> &str {
    reason.lines().last().unwrap_or_default()
}

pub(crate) fn spawn_failed(msg: &str) -> CmdOutput {
    CmdOutput {
        code: None,
        stdout: Vec::new(),
        stderr: msg.as_bytes().to_vec(),
    }
}

/// First non-empty stderr line, or `fallback`.
pub(crate) fn first_line(stderr: &[u8], fallback: &str) -> String {
    String::from_utf8_lossy(stderr)
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .map_or_else(|| fallback.to_string(), str::to_string)
}

/// Why the listing of a folder (`list_cmd`) came to nothing. macOS keeps some
/// folders of the person (`Documents`, `Desktop`, `Downloads`) from logins by
/// ssh, whatever their rights say.
pub(crate) fn unread_folder(os: &RemoteOs, out: &CmdOutput) -> String {
    let why = first_line(
        &out.stderr,
        &crate::tr!("종료 코드 {}", "exit code {}", out.code.unwrap_or(-1)),
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    let kept = |l: &str| l.trim_end().ends_with("Operation not permitted");
    if *os == RemoteOs::Bsd && stderr.lines().any(kept) {
        return crate::i18n::t(
            "권한 없음: 서버가 SSH 접속에 이 폴더를 막음. 맥이면 그 맥의 설정 > 일반 > 공유 > 원격 로그인에서 전체 디스크 접근을 허용하세요",
            "No permission: the server keeps this folder from ssh logins. On a Mac, allow full disk access there: Settings > General > Sharing > Remote Login",
        )
        .into();
    }
    why
}

/// Why a remote command did not run to completion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionError {
    Disconnected,
    Spawn(String),
}

impl SessionError {
    pub fn message(&self) -> String {
        match self {
            SessionError::Disconnected => disconnected_msg().to_string(),
            SessionError::Spawn(m) => m.clone(),
        }
    }
}

static NEXT_SESSION_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// One server connection (shared by panels).
pub struct RemoteSession {
    /// Monotonic identity unique per session instance (never reused across
    /// reconnects or reallocations).
    pub id: u64,
    pub name: String,
    pub target: SshTarget,
    pub os: RemoteOs,
    pub scp_mode: ScpMode,
    cmd: Arc<dyn Cmd>,
    alive: AtomicBool,
    /// Whether the server's tar carries POSIX ACLs, once asked.
    tar_acls: std::sync::OnceLock<bool>,
    /// Whether the server's tar carries `user.*` xattrs, once asked.
    tar_xattrs: std::sync::OnceLock<bool>,
    acl_tidy: std::sync::OnceLock<bool>,
    /// Whether the server runs macOS, once asked.
    mac: std::sync::OnceLock<bool>,
    /// What the server's `uname -s` said at the connection.
    system: std::sync::OnceLock<String>,
    /// This boot of the server ([`crate::transfer::HOST_ID_CMD`]), once asked.
    host_id: std::sync::OnceLock<Option<String>>,
    /// What hdir has on the server, once read.
    server_home: std::sync::OnceLock<crate::server_home::ServerHome>,
    /// True only while a background `server_home::read` worker is in flight.
    server_home_reading: AtomicBool,
    /// Why it could not be asked, until that is in the record of failures.
    server_home_failed: std::sync::Mutex<Option<String>>,
    /// The connection of a server without `sh`; `None` for every other.
    sftp: Option<SftpSide>,
}

struct SftpSide {
    /// The panel's connection, replaced by a reconnect.
    conn: std::sync::Mutex<Arc<Sftp>>,
    windows: bool,
    /// The login runs no command, only SFTP.
    files_only: bool,
    /// `realpath .` at the login.
    home: Vec<u8>,
}

/// Why nothing of a shell can be done on an SFTP session.
pub fn no_sh_msg() -> &'static str {
    crate::i18n::t(
        "이 서버에는 sh가 없어 쓸 수 없음",
        "This server has no sh: not available",
    )
}

impl std::fmt::Debug for RemoteSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RemoteSession")
            .field("name", &self.name)
            .field("host", &self.target.host)
            .field("alive", &self.is_alive())
            .finish()
    }
}

/// Sessions are identities, not values: two are equal only when they are the
/// same connection.
impl PartialEq for RemoteSession {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self, other)
    }
}

impl Eq for RemoteSession {}

impl RemoteSession {
    pub fn new(
        name: String,
        target: SshTarget,
        os: RemoteOs,
        scp_mode: ScpMode,
        cmd: Arc<dyn Cmd>,
    ) -> Self {
        Self {
            id: NEXT_SESSION_ID.fetch_add(1, Ordering::Relaxed),
            name,
            target,
            os,
            scp_mode,
            cmd,
            alive: AtomicBool::new(true),
            tar_acls: std::sync::OnceLock::new(),
            tar_xattrs: std::sync::OnceLock::new(),
            acl_tidy: std::sync::OnceLock::new(),
            mac: std::sync::OnceLock::new(),
            system: std::sync::OnceLock::new(),
            host_id: std::sync::OnceLock::new(),
            server_home: std::sync::OnceLock::new(),
            server_home_reading: AtomicBool::new(false),
            server_home_failed: std::sync::Mutex::new(None),
            sftp: None,
        }
    }

    /// A session of a server without `sh`, over `conn`.
    pub fn new_sftp(
        name: String,
        target: SshTarget,
        cmd: Arc<dyn Cmd>,
        conn: Sftp,
        windows: bool,
        home: Vec<u8>,
    ) -> Self {
        let os = RemoteOs::Other(if windows { "Windows" } else { "SFTP" }.into());
        let mut s = Self::new(name, target, os, ScpMode::Sftp, cmd);
        s.sftp = Some(SftpSide {
            conn: std::sync::Mutex::new(Arc::new(conn)),
            windows,
            files_only: false,
            home,
        });
        s
    }

    /// The panel's connection, on a server without `sh`.
    pub fn sftp(&self) -> Option<Arc<Sftp>> {
        let side = self.sftp.as_ref()?;
        Some(Arc::clone(
            &side.conn.lock().unwrap_or_else(|e| e.into_inner()),
        ))
    }

    pub fn is_sftp(&self) -> bool {
        self.sftp.is_some()
    }

    /// `user@host:port` as `ssh -G` names them, if it does (in time). Blocking.
    pub fn address(&self) -> Option<String> {
        let out = self
            .cmd
            .run_within(&crate::remote::config_argv(&self.target), QUICK_CHECK);
        (out.code == Some(0)).then(|| address_in(&out.stdout))?
    }

    /// A connection for one job, so that a big copy does not hold up the
    /// listing on the panel's. Blocking.
    pub fn open_sftp_for_job(&self) -> Result<Sftp, SftpError> {
        self.cmd.open_sftp(&sftp_argv(&self.target), CMD_TIMEOUT)
    }

    /// An SFTP session on a Windows server.
    pub fn sftp_windows(&self) -> bool {
        self.sftp.as_ref().is_some_and(|s| s.windows)
    }

    /// The login of this SFTP session runs no command.
    pub fn files_only(mut self) -> Self {
        if let Some(side) = &mut self.sftp {
            side.files_only = true;
        }
        self
    }

    /// A Windows server without `sh` whose login may run PowerShell.
    pub fn has_powershell(&self) -> bool {
        (self.sftp.as_ref()).is_some_and(|s| s.windows && !s.files_only)
    }

    pub fn sftp_home(&self) -> &[u8] {
        self.sftp.as_ref().map_or(&[], |s| &s.home)
    }

    /// Nothing of a shell or of scp is started for a server without `sh`.
    fn needs_sh(&self) -> Result<(), SessionError> {
        match self.sftp {
            Some(_) => Err(SessionError::Spawn(no_sh_msg().into())),
            None => Ok(()),
        }
    }

    /// Run `f` on the panel's SFTP connection (it blocks: workers only). A
    /// connection that is lost marks the session dead.
    pub fn with_sftp<T>(
        &self,
        f: impl FnOnce(&Sftp) -> Result<T, SftpError>,
    ) -> Result<T, SftpError> {
        let lost = || SftpError::Disconnected(disconnected_msg().into());
        if !self.is_alive() {
            return Err(lost());
        }
        let Some(conn) = self.sftp() else {
            return Err(SftpError::Unsupported);
        };
        let out = f(&conn);
        // (a reconnect may have put another in its place meanwhile)
        if out.is_err()
            && !conn.is_alive()
            && self.sftp().is_some_and(|now| Arc::ptr_eq(&now, &conn))
        {
            self.set_alive(false);
        }
        out
    }

    /// The text of an error of [`with_sftp`](Self::with_sftp).
    pub fn sftp_why(&self, e: &SftpError) -> String {
        if self.is_alive() {
            e.message()
        } else {
            disconnected_msg().into()
        }
    }

    /// `ask()` the first time; the same answer for the rest of this
    /// connection.
    pub fn tar_acls(&self, ask: impl FnOnce() -> bool) -> bool {
        *self.tar_acls.get_or_init(ask)
    }

    /// Like [`tar_acls`](Self::tar_acls), for `user.*` xattrs.
    pub fn tar_xattrs(&self, ask: impl FnOnce() -> bool) -> bool {
        *self.tar_xattrs.get_or_init(ask)
    }

    /// Like [`tar_acls`](Self::tar_acls), for whether received ACLs can be
    /// tidied here.
    pub fn acl_tidy(&self, ask: impl FnOnce() -> bool) -> bool {
        *self.acl_tidy.get_or_init(ask)
    }

    /// Which OS category this remote session belongs to, for default remote
    /// panel themes (HDIR-546). Recognizes SFTP Windows and Git Bash / MSYS2 /
    /// Cygwin `uname -s` strings as Windows.
    pub fn os_theme_key(&self) -> crate::theme::RemoteOsThemeKey {
        if self.sftp_windows() {
            return crate::theme::RemoteOsThemeKey::Windows;
        }
        match &self.os {
            RemoteOs::Linux => crate::theme::RemoteOsThemeKey::Linux,
            RemoteOs::Bsd if self.mac.get().copied() == Some(true) => {
                crate::theme::RemoteOsThemeKey::MacOs
            }
            RemoteOs::Bsd => crate::theme::RemoteOsThemeKey::Bsd,
            RemoteOs::Other(s)
                if s.starts_with("MINGW64_NT-")
                    || s.starts_with("MINGW32_NT-")
                    || s.starts_with("MSYS_NT-")
                    || s.starts_with("CYGWIN_NT-") =>
            {
                crate::theme::RemoteOsThemeKey::Windows
            }
            RemoteOs::Other(_) => crate::theme::RemoteOsThemeKey::Other,
        }
    }

    /// Keep what `uname -s` said.
    pub(crate) fn note_system(&self, uname: &str) {
        let first = uname.lines().next().unwrap_or_default().trim();
        if first == "Darwin" {
            let _ = self.mac.set(true);
        }
        // (a server may say anything, and this is looked at in every picture)
        let _ = self.system.set(first.chars().take(64).collect());
    }

    /// The name the server's system gives itself (`FreeBSD`); empty where it
    /// was not asked (SFTP only).
    pub fn system_name(&self) -> &str {
        self.system.get().map_or("", String::as_str)
    }

    /// Like [`tar_acls`](Self::tar_acls), for whether this is a Mac
    /// ([`RemoteOs::Bsd`] covers the other BSDs too).
    pub fn mac(&self, ask: impl FnOnce() -> bool) -> bool {
        *self.mac.get_or_init(ask)
    }

    /// Like [`tar_acls`](Self::tar_acls): asked once per connection.
    pub fn host_id(&self, ask: impl FnOnce() -> Option<String>) -> Option<String> {
        self.host_id.get_or_init(ask).clone()
    }

    /// What hdir has on the server, once a worker has read it.
    pub fn server_home(&self) -> Option<&crate::server_home::ServerHome> {
        self.server_home.get()
    }

    /// Claim the single background `server_home::read` slot for this session.
    pub fn start_server_home_read(&self) -> bool {
        self.server_home_reading
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }

    /// Release the `server_home::read` slot once the worker exits or fails to spawn.
    pub fn finish_server_home_read(&self) {
        self.server_home_reading.store(false, Ordering::Release);
    }

    /// Whether a background `server_home::read` worker is currently running.
    pub fn server_home_reading(&self) -> bool {
        self.server_home_reading.load(Ordering::Acquire)
    }

    pub fn keep_server_home(&self, home: crate::server_home::ServerHome) {
        // (read twice, the first stays)
        let _ = self.server_home.set(home);
    }

    /// The server did not answer when it was asked for that.
    pub fn no_server_home(&self, why: String) {
        *(self.server_home_failed.lock()).unwrap_or_else(|e| e.into_inner()) = Some(why);
        self.keep_server_home(Default::default());
    }

    /// Why, once.
    pub fn take_server_home_failure(&self) -> Option<String> {
        (self.server_home_failed.lock())
            .unwrap_or_else(|e| e.into_inner())
            .take()
    }

    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst)
    }

    /// See [`Cmd::stop_grace`].
    pub fn stop_grace(&self) -> Duration {
        self.cmd.stop_grace()
    }

    pub fn set_alive(&self, alive: bool) {
        self.alive.store(alive, Ordering::SeqCst);
    }

    /// Run one remote command. Exit 255 (ssh failure) marks the session dead.
    pub fn exec(&self, remote_cmd: &[u8]) -> Result<CmdOutput, SessionError> {
        self.needs_sh()?;
        if !self.is_alive() {
            return Err(SessionError::Disconnected);
        }
        let out = self.cmd.run(&exec_argv(&self.target, remote_cmd));
        self.exec_result(out)
    }

    /// Start `remote_cmd` as a long-lived child (see [`Cmd::spawn_stream`]).
    /// A dead session refuses; ssh's own failure (exit 255) does not mark it
    /// dead, since the child may have had a connection of its own.
    pub fn follow_stream(&self, remote_cmd: &[u8]) -> Result<Stream, SessionError> {
        self.needs_sh()?;
        if !self.is_alive() {
            return Err(SessionError::Disconnected);
        }
        self.cmd
            .spawn_stream(&exec_argv(&self.target, remote_cmd))
            .map_err(SessionError::Spawn)
    }

    /// Start `command` on a Windows server, as [`follow_stream`]
    /// (Self::follow_stream) does on one with `sh`; every other refuses.
    pub fn windows_stream(&self, command: &str) -> Result<Stream, SessionError> {
        if !self.has_powershell() {
            return Err(SessionError::Spawn(no_sh_msg().into()));
        }
        if !self.is_alive() {
            return Err(SessionError::Disconnected);
        }
        self.cmd
            .spawn_stream(&crate::remote::windows_argv(&self.target, command))
            .map_err(SessionError::Spawn)
    }

    /// Like [`exec`](Self::exec) for a command that reads or writes a whole
    /// file (checksum, in-place copy): limited like a transfer, not by
    /// [`CMD_TIMEOUT`].
    pub fn exec_long(&self, remote_cmd: &[u8]) -> Result<CmdOutput, SessionError> {
        self.needs_sh()?;
        if !self.is_alive() {
            return Err(SessionError::Disconnected);
        }
        let out = self.cmd.run_transfer(&exec_argv(&self.target, remote_cmd));
        self.exec_result(out)
    }

    fn exec_result(&self, out: CmdOutput) -> Result<CmdOutput, SessionError> {
        self.exec_result_with(out, true)
    }

    /// `mark_dead`: whether exit 255 (ssh's own failure) marks the session
    /// dead. A caller that is not the panel leaves that to the panel.
    fn exec_result_with(&self, out: CmdOutput, mark_dead: bool) -> Result<CmdOutput, SessionError> {
        match out.code {
            Some(255) => {
                if mark_dead {
                    self.set_alive(false);
                }
                Err(SessionError::Disconnected)
            }
            None => Err(SessionError::Spawn(first_line(
                &out.stderr,
                &crate::tr!("ssh 실행 실패", "Failed to run ssh"),
            ))),
            Some(_) => Ok(out),
        }
    }

    /// Run an `scp` argv (see [`crate::remote::scp_argv`]) through the same
    /// liveness rules as [`exec`](Self::exec).
    pub fn scp(&self, argv: &[OsString]) -> Result<CmdOutput, SessionError> {
        self.needs_sh()?;
        if !self.is_alive() {
            return Err(SessionError::Disconnected);
        }
        let out = self.cmd.run_transfer(argv);
        match out.code {
            Some(255) => {
                self.set_alive(false);
                Err(SessionError::Disconnected)
            }
            None => Err(SessionError::Spawn(first_line(
                &out.stderr,
                &crate::tr!("scp 실행 실패", "Failed to run scp"),
            ))),
            Some(_) => Ok(out),
        }
    }

    /// Like [`exec_long`](Self::exec_long), stopped when `cancel` is set.
    pub fn exec_cancellable(
        &self,
        remote_cmd: &[u8],
        cancel: &AtomicBool,
    ) -> Result<CmdOutput, SessionError> {
        self.needs_sh()?;
        if !self.is_alive() {
            return Err(SessionError::Disconnected);
        }
        let out = self
            .cmd
            .run_cancellable(&exec_argv(&self.target, remote_cmd), cancel);
        self.exec_result(out)
    }

    /// [`exec_cancellable`](Self::exec_cancellable) for a caller that is not
    /// the panel (a pane beside it): exit 255 is told as a lost connection
    /// but does not mark the session dead; the panel finds out by itself.
    pub fn exec_cancellable_quiet(
        &self,
        remote_cmd: &[u8],
        cancel: &AtomicBool,
    ) -> Result<CmdOutput, SessionError> {
        self.needs_sh()?;
        if !self.is_alive() {
            return Err(SessionError::Disconnected);
        }
        let out = self
            .cmd
            .run_cancellable(&exec_argv(&self.target, remote_cmd), cancel);
        self.exec_result_with(out, false)
    }

    /// Like [`exec_cancellable_quiet`](Self::exec_cancellable_quiet), with its
    /// own timeout `limit` instead of [`TRANSFER_TIMEOUT`].
    pub fn exec_cancellable_within_quiet(
        &self,
        remote_cmd: &[u8],
        limit: Duration,
        cancel: &AtomicBool,
    ) -> Result<CmdOutput, SessionError> {
        self.needs_sh()?;
        if !self.is_alive() {
            return Err(SessionError::Disconnected);
        }
        let out =
            self.cmd
                .run_cancellable_within(&exec_argv(&self.target, remote_cmd), limit, cancel);
        self.exec_result_with(out, false)
    }

    /// Run one remote command that reads `stdin`.
    /// `Err` only when nothing was started. Once ssh ran, its end is given
    /// as it is, 255 and none among them: the server may have gone on. The
    /// session is not marked dead (the panel finds out by itself).
    pub fn exec_with_stdin(
        &self,
        remote_cmd: &[u8],
        stdin: &[u8],
        limit: Duration,
        cancel: &AtomicBool,
    ) -> Result<CmdOutput, SessionError> {
        self.needs_sh()?;
        if !self.is_alive() {
            return Err(SessionError::Disconnected);
        }
        let argv = exec_argv(&self.target, remote_cmd);
        self.cmd
            .run_with_stdin(&argv, stdin, limit, cancel)
            .map_err(SessionError::Spawn)
    }

    /// Like [`scp`](Self::scp), stopped when `cancel` is set.
    pub fn scp_cancellable(
        &self,
        argv: &[OsString],
        cancel: &AtomicBool,
    ) -> Result<CmdOutput, SessionError> {
        self.needs_sh()?;
        if !self.is_alive() {
            return Err(SessionError::Disconnected);
        }
        let out = self.cmd.run_cancellable(argv, cancel);
        match out.code {
            Some(255) => {
                self.set_alive(false);
                Err(SessionError::Disconnected)
            }
            None => Err(SessionError::Spawn(first_line(
                &out.stderr,
                &crate::tr!("scp 실행 실패", "Failed to run scp"),
            ))),
            Some(_) => Ok(out),
        }
    }

    /// Run `from | to` through this session's runner (one side is usually an
    /// ssh to this host). Liveness is the caller's to judge: it knows which
    /// side was an ssh to which host.
    pub fn pipe(
        &self,
        from: &[OsString],
        to: &[OsString],
        cancel: &AtomicBool,
    ) -> Result<(CmdOutput, CmdOutput), SessionError> {
        self.needs_sh()?;
        if !self.is_alive() {
            return Err(SessionError::Disconnected);
        }
        Ok(self.cmd.run_pipe(from, to, cancel))
    }

    /// Run a *local* command (`tar` for a transfer) through this session's
    /// runner, stopped when `cancel` is set.
    pub fn run_local(&self, argv: &[OsString], cancel: &AtomicBool) -> CmdOutput {
        self.cmd.run_cancellable(argv, cancel)
    }

    /// Whether a command goes over the shared connection now (asked of this
    /// computer's ssh; blocks: workers only). Without, it is a login.
    pub fn is_shared_now(&self) -> bool {
        master_alive(&*self.cmd, &self.target)
    }

    /// Reconnect check: is the master alive again? Flips `alive` accordingly.
    pub fn revive(&self) -> bool {
        if let Some(side) = &self.sftp {
            // over the master when there is one, else a login of its own:
            // opening it is the check
            let opened = self.cmd.open_sftp(&sftp_argv(&self.target), CMD_TIMEOUT);
            let up = opened.is_ok();
            if let Ok(conn) = opened {
                *side.conn.lock().unwrap_or_else(|e| e.into_inner()) = Arc::new(conn);
            }
            self.set_alive(up);
            return up;
        }
        let up = master_alive(&*self.cmd, &self.target);
        self.set_alive(up);
        up
    }

    /// List `dir` on the remote host (blocking; run on a worker).
    pub fn list(&self, dir: &Path, show_hidden: bool) -> Listing {
        if self.is_sftp() {
            let (entries, skipped) = sftp_panel::list(self, dir, show_hidden)?;
            let mut items: Vec<_> = entries.iter().map(RemoteEntry::to_entry).collect();
            // (a Windows server makes up the same mode for everything)
            for e in items.iter_mut().filter(|_| self.sftp_windows()) {
                e.extra.no_mode = true;
            }
            return Ok(Listed::new(finish_listing(dir, items), skipped));
        }
        let bytes = remote_bytes(dir.as_os_str());
        let out = self
            .exec(&list_cmd(&self.os, &bytes, show_hidden))
            .map_err(|e| e.message())?;
        let failed = out.code != Some(0);
        if failed && out.stdout.is_empty() {
            return Err(unread_folder(&self.os, &out));
        }
        let (mut entries, bad) = parse_listing(&self.os, &out.stdout);
        // On Windows a remote name that would not stay one plain path
        // component once joined (a backslash, a `C:` prefix) or was not
        // UTF-8 is left out (and counted).
        let before = entries.len();
        if cfg!(windows) {
            entries.retain(|e| crate::platform::usable_remote_name(&e.name));
        }
        let hidden = before - entries.len();
        let items = entries.iter().map(RemoteEntry::to_entry).collect();
        // A non-zero exit with output means find/stat skipped something.
        let skipped = bad + hidden + usize::from(failed);
        Ok(Listed::new(finish_listing(dir, items), skipped))
    }
}

/// Lists through a [`RemoteSession`].
pub struct SshVfs {
    pub session: Arc<RemoteSession>,
}

impl Vfs for SshVfs {
    fn list(&self, dir: &Path, show_hidden: bool) -> Listing {
        self.session.list(dir, show_hidden)
    }
    fn source_key(&self) -> usize {
        Arc::as_ptr(&self.session) as usize
    }
    fn display_path(&self, dir: &Path) -> String {
        format!("{}:{}", self.session.name, dir.to_string_lossy())
    }
}

/// `ControlPath` for sockets: `<cache>/hdir/cm-%C`, falling back to
/// `/tmp/hdir-<uid>/cm-%C` when the socket path could exceed the ~104 byte
/// unix socket limit (`%C` expands to 40 chars; ssh adds a 17 char suffix
/// while binding).
/// Root's are always there: `sudo hdir` may have the cache of a user, who can
/// put another folder in its place.
pub fn control_path(cache_dir: Option<&Path>, uid: u32) -> PathBuf {
    // "/cm-" + 40 (%C) + 17 (ssh's temporary suffix)
    const EXTRA: usize = 4 + 40 + 17;
    const LIMIT: usize = 100;
    if let Some(c) = cache_dir.filter(|_| uid != 0) {
        let dir = c.join("hdir");
        if dir.as_os_str().len() + EXTRA <= LIMIT {
            return dir.join("cm-%C");
        }
    }
    PathBuf::from(format!("/tmp/hdir-{uid}")).join("cm-%C")
}

/// Create the control socket directory with mode 0700. An existing directory
/// is only accepted when it is a real directory (never a symlink) owned by the
/// current user. One that is open to others is closed: older hdir made it so
/// when the update check came first. While something of another user is there
/// it is refused, whatever its mode is now: that may be a socket.
pub fn ensure_control_dir(path: &Path) -> std::io::Result<()> {
    let Some(dir) = path.parent() else {
        return Ok(());
    };
    match std::fs::symlink_metadata(dir) {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            crate::config::make_cache_dir(dir).map_err(std::io::Error::other)?;
        }
        Err(e) => return Err(e),
    }
    // Checked after creation too, so a racing symlink is caught.
    #[cfg(unix)]
    close_dir(dir)?;
    Ok(())
}

/// Whether nothing is of another user than `uid` (root is none: it can do
/// anything anyway).
#[cfg(unix)]
fn no_strangers(uid: u32, owners: &[u32]) -> bool {
    owners.iter().all(|&o| o == uid || o == 0)
}

/// The owners of what is in `dir`. What goes away meanwhile is left out.
#[cfg(unix)]
fn owners_in(dir: &Path) -> std::io::Result<Vec<u32>> {
    use std::os::unix::fs::MetadataExt;
    let mut owners = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        match entry?.metadata() {
            Ok(m) => owners.push(m.uid()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    Ok(owners)
}

/// Accept `dir` for sockets, closed to others (see [`ensure_control_dir`]).
#[cfg(unix)]
fn close_dir(dir: &Path) -> std::io::Result<()> {
    // SAFETY: getuid has no preconditions and cannot fail.
    close_dir_as(dir, unsafe { libc::getuid() })
}

#[cfg(unix)]
fn close_dir_as(dir: &Path, uid: u32) -> std::io::Result<()> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
    let deny = |why: &str, what_to_do: &str| {
        Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!("{}: {why}. {what_to_do}", dir.display()),
        ))
    };
    let made_anew = crate::i18n::t(
        "이 폴더를 지우면 새로 만듭니다(sudo가 필요할 수 있음)",
        "Remove this folder, and it is made anew (that may need sudo)",
    );
    let not_ours = || {
        deny(
            crate::i18n::t("소유자가 다름", "owned by someone else"),
            made_anew,
        )
    };
    // (one of another user may not even open)
    let seen = std::fs::symlink_metadata(dir)?;
    if seen.is_dir() && seen.uid() != uid {
        return not_ours();
    }
    // what is looked at is what is changed
    let opened = std::fs::File::options()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(dir);
    let folder = match opened {
        Ok(f) => f,
        Err(e) if matches!(e.raw_os_error(), Some(libc::ELOOP | libc::ENOTDIR)) => {
            return deny(
                crate::i18n::t("실제 디렉터리가 아님", "not a real directory"),
                made_anew,
            );
        }
        Err(e) => return Err(e),
    };
    let meta = folder.metadata()?;
    if meta.uid() != uid {
        return not_ours();
    }
    // closed first: nothing can be put in after it was looked through
    let open = |m: &std::fs::Metadata| m.permissions().mode() & 0o077 != 0;
    if open(&meta) {
        let mode = meta.permissions().mode() & 0o700;
        folder.set_permissions(std::fs::Permissions::from_mode(mode))?;
        if open(&folder.metadata()?) {
            // (macOS has no such setting)
            let elsewhere = if cfg!(target_os = "macos") {
                crate::i18n::t(
                    "이 디스크에서는 권한을 바꿀 수 없습니다",
                    "This disk does not keep permissions",
                )
            } else {
                crate::i18n::t(
                    "이 디스크에서는 권한을 바꿀 수 없으니 XDG_CACHE_HOME을 로컬 디스크의 폴더로 정하세요",
                    "This disk does not keep permissions: set XDG_CACHE_HOME to a folder on a local disk",
                )
            };
            return deny(
                crate::i18n::t(
                    "권한이 너무 넓음 (0700 필요)",
                    "permissions too open (0700 required)",
                ),
                elsewhere,
            );
        }
    }
    if !no_strangers(uid, &owners_in(dir)?) {
        return deny(
            crate::i18n::t("다른 사용자의 파일이 있음", "has files of another user"),
            made_anew,
        );
    }
    Ok(())
}

/// Is the ControlMaster for `t` alive (`ssh -O check` exits 0)?
pub fn master_alive(cmd: &dyn Cmd, t: &SshTarget) -> bool {
    cmd.run(&check_argv(t)).code == Some(0)
}

/// How a login that worked left the connection.
#[derive(Debug, PartialEq, Eq)]
pub enum Sharing {
    /// Over a master (or as this OS always does it).
    Shared,
    /// hdir's socket cannot be used: go on without one. Why, in one line.
    Without(String),
}

/// A start that is to do without sharing, for `why`: with no `login` made
/// yet, that of a connection of its own.
#[cfg(unix)]
fn without_sharing(
    why: String,
    logged_in: bool,
    login: impl FnOnce() -> Result<Sharing, String>,
) -> Result<Sharing, String> {
    if !logged_in {
        login().map_err(|e| {
            if e == cancelled_msg() {
                e
            } else {
                crate::tr!(
                    "{e}\n{why}. 그 파일을 지우고 다시 연결하세요",
                    "{e}\n{why}. Remove that file and connect again"
                )
            }
        })?;
    }
    Ok(Sharing::Without(why))
}

/// Why [`start_master_without_a_terminal`] did not log in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoLogin {
    pub why: String,
    /// ssh would have asked something, and with the answer there would be a
    /// connection to share: worth trying where it can be typed.
    pub asks: bool,
}

impl From<String> for NoLogin {
    fn from(why: String) -> Self {
        NoLogin { why, asks: false }
    }
}

/// Start the master where nothing can be typed (the window): keys only. ssh
/// fails at once instead of asking for a password or a host key. For a
/// worker: another hdir that starts the same master is waited for, until
/// `cancel` is set. `socket` is as in [`start_master_at`].
pub fn start_master_without_a_terminal(
    cmd: &dyn Cmd,
    t: &SshTarget,
    socket: Option<Option<PathBuf>>,
    cancel: &AtomicBool,
) -> Result<Sharing, NoLogin> {
    let mut argv = master_argv(t);
    // ssh takes the first value of an option: ahead of everything else
    argv.splice(1..1, ["-o", "BatchMode=yes"].map(OsString::from));
    #[cfg(unix)]
    let out = if crate::remote::uses_master(t) {
        let wait = crate::ssh_socket::LOCK_WAIT;
        let terms = crate::ssh_socket::Terms {
            wait,
            socket,
            check: CMD_TIMEOUT,
        };
        match crate::ssh_socket::guarded_start(cmd, t, argv, terms, cancel, |a| {
            cmd.run_detaching(a)
        })? {
            crate::ssh_socket::Start::Ran(out) => out,
            crate::ssh_socket::Start::Unshared { why, logged_in } => {
                let alone = t.without_sharing();
                return Ok(without_sharing(why, logged_in, || {
                    start_master_without_a_terminal(cmd, &alone, None, cancel).map_err(|e| e.why)
                })?);
            }
        }
    } else {
        cmd.run_detaching(&argv)
    };
    #[cfg(not(unix))]
    let out = {
        let _ = (socket, cancel);
        cmd.run_detaching(&argv)
    };
    match out.code {
        Some(0) => Ok(Sharing::Shared),
        code => Err(NoLogin {
            why: batch_login_error(code, &out.stderr, &t.host),
            asks: crate::remote::uses_master(t) && would_ask(code, &out.stderr),
        }),
    }
}

/// Whether ssh, which was not to ask, gave up where it would have: for a
/// password, a key's passphrase, or whether an unknown host is the right one.
/// (It never asks about a host whose key has changed.)
fn would_ask(code: Option<i32>, stderr: &[u8]) -> bool {
    let text = String::from_utf8_lossy(stderr);
    let unknown = text.contains("Host key verification failed")
        && !text.contains("IDENTIFICATION HAS CHANGED");
    code == Some(255) && (text.contains("Permission denied (") || unknown)
}

/// Why a login failed, on the terminal and in the window alike: the exit code
/// and the last lines that ssh said, one below the other.
fn login_error(code: Option<i32>, stderr: &[u8]) -> String {
    let words = last_words(stderr);
    let head = match code {
        // (not even started, or stopped: only the words say it)
        None if !words.is_empty() => None,
        None => Some(crate::tr!("ssh 실행 실패", "Failed to run ssh")),
        Some(code) => Some(crate::tr!(
            "ssh 연결 실패 (종료 코드 {code})",
            "ssh connection failed (exit code {code})"
        )),
    };
    head.into_iter().chain(words).collect::<Vec<_>>().join("\n")
}

/// What to do where a key is not enough. On Windows the terminal is no way
/// out: nothing is shared there, and each command logs in anew.
fn only_keys(too_many: bool) -> &'static str {
    if cfg!(windows) && too_many {
        return crate::i18n::t(
            "ssh 설정에서 이 서버에 쓸 키를 정하세요 (IdentityFile, IdentitiesOnly yes)",
            "Name the key for this server in the ssh config (IdentityFile, IdentitiesOnly yes)",
        );
    }
    if cfg!(windows) {
        return crate::i18n::t(
            "Windows에서는 키 인증만 됩니다. ssh-agent에 키를 넣거나 암호 없는 키를 쓰세요",
            "Only key authentication works on Windows. Use ssh-agent or a key without a passphrase",
        );
    }
    crate::i18n::t(
        "앱에서는 키 인증만 됩니다. 터미널의 hdir를 사용하세요",
        "Only key authentication works in the app. Use hdir in a terminal",
    )
}

/// Why a login without a terminal failed: [`login_error`], then what to do.
pub fn batch_login_error(code: Option<i32>, stderr: &[u8], host: &str) -> String {
    let why = login_error(code, stderr);
    let text = String::from_utf8_lossy(stderr);
    let refused = ["Permission denied (", "Too many authentication failures"];
    let hint = if code == Some(255) && refused.iter().any(|r| text.contains(r)) {
        only_keys(!text.contains(refused[0])).into()
    } else if text.contains("Host key verification failed") {
        crate::tr!(
            "서버의 호스트 키를 확인할 수 없음. 터미널에서 ssh {host} 로 확인하세요",
            "Cannot verify the host key. Check it in a terminal: ssh {host}"
        )
    } else {
        return why;
    };
    format!("{why}\n{hint}")
}

/// How long the check ahead of a login on the terminal may take.
pub const QUICK_CHECK: Duration = Duration::from_secs(3);

/// Start the master on the real terminal (auth prompts). Ok when ssh exits 0;
/// else why, with the last lines that ssh said.
pub fn start_master(cmd: &dyn Cmd, t: &SshTarget) -> Result<Sharing, String> {
    start_master_at(cmd, t, None, true, &mut std::io::stderr())
}

/// [`start_master`] with the socket that `ssh -G` named already (`None`: not
/// asked yet), saying on `say` what may take a moment. Unless `alone`, no
/// login is made for a connection without sharing (the caller has no use for
/// one, and it might ask for a password).
pub fn start_master_at(
    cmd: &dyn Cmd,
    t: &SshTarget,
    socket: Option<Option<PathBuf>>,
    alone: bool,
    say: &mut dyn std::io::Write,
) -> Result<Sharing, String> {
    #[cfg(unix)]
    let out = if crate::remote::uses_master(t) {
        let _ = writeln!(
            say,
            "{}",
            crate::i18n::t(
                "기존 연결을 확인하는 중…",
                "checking the existing connection…"
            )
        );
        // runs where the screen is drawn: another's lock is not waited for
        // (see `ssh_socket::another_made_one`)
        let terms = crate::ssh_socket::Terms {
            wait: Duration::ZERO,
            socket,
            check: QUICK_CHECK,
        };
        let login = |argv: &[OsString]| {
            let out = cmd.run_interactive(argv);
            // what ssh logs is not on the terminal by itself
            if let Some(log) = argv.get(2).filter(|_| argv[1] == "-E") {
                let _ = say.write_all(&log_tail(Path::new(log)));
            }
            out
        };
        let go = AtomicBool::new(false);
        match crate::ssh_socket::guarded_start(cmd, t, master_argv(t), terms, &go, login)? {
            crate::ssh_socket::Start::Ran(out) => out,
            crate::ssh_socket::Start::Unshared { why, logged_in } => {
                // ahead of the password prompt (or right after it, when it
                // only shows then): a password will not be enough
                if alone {
                    let _ = writeln!(
                        say,
                        "{}",
                        crate::tr!(
                            "연결 공유 없이 접속합니다. 비밀번호만으로는 안 되고 키 인증(ssh-agent)이 필요합니다: {why}",
                            "Connecting without sharing: a password is not enough, key auth (ssh-agent) is needed: {why}"
                        )
                    );
                }
                return without_sharing(why, logged_in || !alone, || {
                    start_master_at(cmd, &t.without_sharing(), None, alone, say)
                });
            }
        }
    } else {
        cmd.run_logged(&master_argv(t))
    };
    #[cfg(not(unix))]
    let out = {
        let _ = (socket, alone, say);
        cmd.run_logged(&master_argv(t))
    };
    match out.code {
        Some(0) => Ok(Sharing::Shared),
        // ssh that caught the Ctrl+C itself
        Some(130) => Err(cancelled_msg().to_string()),
        // the same on Windows: STATUS_CONTROL_C_EXIT
        Some(c) if c as u32 == 0xC000_013A => Err(cancelled_msg().to_string()),
        // no code and no words: ended by a signal (Ctrl+C at the prompt)
        None if out.stderr.is_empty() => Err(cancelled_msg().to_string()),
        code => Err(login_error(code, &out.stderr)),
    }
}

/// Remote shell command that prints the absolute form (NUL-terminated) of `path` (`~` and
/// `~/x` mean the remote home; empty/`.` the login directory).
pub fn start_path_cmd(path: &str) -> Vec<u8> {
    // NUL-terminated so newlines and non-UTF-8 bytes in the path survive.
    [
        b"cd -- ".as_slice(),
        &path_expr(path),
        b" && printf '%s\\0' \"$PWD\"",
    ]
    .concat()
}

/// The shell word for `path` (see [`start_path_cmd`] for the forms).
fn path_expr(path: &str) -> Vec<u8> {
    match path {
        "" | "." => b".".to_vec(),
        "~" => b"\"$HOME\"".to_vec(),
        p => match p.strip_prefix("~/") {
            Some(rest) => [
                b"\"$HOME\"".as_slice(),
                &sh_quote(format!("/{rest}").as_bytes()),
            ]
            .concat(),
            None => sh_quote(p.as_bytes()),
        },
    }
}

/// Remote command that changes to `cwd`, then to `target` (see
/// [`start_path_cmd`] for the forms: `~`, `~/x`, plain paths) and prints the
/// resulting absolute directory, NUL-terminated.
///
/// Home does not go through `cwd`: it is the way out of a folder that was
/// deleted or cannot be entered any more.
pub fn cd_cmd(cwd: &[u8], target: &str) -> Vec<u8> {
    if target == "~" || target.starts_with("~/") {
        return start_path_cmd(target);
    }
    [
        b"cd -- ".as_slice(),
        &sh_quote(cwd),
        b" && ",
        &start_path_cmd(&anchored(target)),
    ]
    .concat()
}

/// `target` as a path `cd` takes literally: a relative one gets `./` in
/// front, because the shell looks any other relative name up in `CDPATH`
/// first, which the server's login files may set.
fn anchored(target: &str) -> std::borrow::Cow<'_, str> {
    let first = target.split('/').next().unwrap_or("");
    if target.is_empty() || target.starts_with('/') || matches!(first, "." | ".." | "~") {
        target.into()
    } else {
        format!("./{target}").into()
    }
}

/// Remote command for a typed path that is no folder: it prints, NUL-terminated,
/// `f` (the name is there) or `m` (it is not), the absolute folder above it
/// and its name. Forms and `cwd` as for [`cd_cmd`]. Fails when that folder
/// is not there.
pub fn goto_cmd(cwd: &[u8], target: &str) -> Vec<u8> {
    let body = [
        b"t=".as_slice(),
        &path_expr(target),
        // `a/b//` names `b`
        b"; while [ \"${t%/}\" != \"$t\" ] && [ -n \"${t#/}\" ]; do t=${t%/}; done",
        b"; if [ -e \"$t\" ] || [ -L \"$t\" ]; then k=f; else k=m; fi",
        b"; case \"$t\" in */*) d=${t%/*}; b=${t##*/};; *) d=.; b=$t;; esac",
        b"; [ -n \"$d\" ] || d=/",
        // (a relative name would be looked up in CDPATH first)
        b"; case \"$d\" in /*|.|..|./*|../*) ;; *) d=./$d;; esac",
        b"; cd -- \"$d\" && printf '%s\\0%s\\0%s\\0' \"$k\" \"$PWD\" \"$b\"",
    ]
    .concat();
    if target == "~" || target.starts_with("~/") {
        return body;
    }
    [
        b"cd -- ".as_slice(),
        &sh_quote(cwd),
        b" && { ",
        &body,
        b"; }",
    ]
    .concat()
}

/// A freshly established session plus the directory to show first.
#[derive(Debug)]
pub struct Established {
    pub session: Arc<RemoteSession>,
    pub start: PathBuf,
}

/// Why there is no panel, and whether the login had gone through.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoPanel {
    pub why: String,
    pub logged_in: bool,
}

/// With the master up: detect the remote OS and local scp mode, resolve the
/// start directory; a server without `sh` is opened over SFTP. Blocking;
/// run on a worker.
pub fn establish(
    cmd: &Arc<dyn Cmd>,
    name: &str,
    target: SshTarget,
    start_path: Option<&str>,
) -> Result<Established, String> {
    establish_told(cmd, name, target, start_path).map_err(|no| no.why)
}

/// [`establish`], telling how far it came.
pub fn establish_told(
    cmd: &Arc<dyn Cmd>,
    name: &str,
    target: SshTarget,
    start_path: Option<&str>,
) -> Result<Established, NoPanel> {
    let uname = cmd.run(&exec_argv(&target, b"uname -s"));
    let not_in = |why| NoPanel {
        why,
        logged_in: false,
    };
    let later = |why| NoPanel {
        why,
        logged_in: true,
    };
    match uname.code {
        Some(255) => {
            return Err(not_in(first_line(
                &uname.stderr,
                &crate::tr!("ssh 연결 실패", "ssh connection failed"),
            )));
        }
        None => {
            return Err(not_in(first_line(
                &uname.stderr,
                &crate::tr!("ssh 실행 실패", "Failed to run ssh"),
            )));
        }
        Some(_) => {}
    }
    if !sftp_panel::speaks_shell(uname.code, &uname.stdout) {
        // (what `ForceCommand internal-sftp` leaves of a command)
        let silent = uname.code == Some(0) && uname.stdout.trim_ascii().is_empty();
        return establish_sftp(cmd, name, target, start_path, silent).map_err(later);
    }
    establish_sh(cmd, name, target, start_path, &uname.stdout).map_err(later)
}

/// The same for a server without `sh`.
fn establish_sftp(
    cmd: &Arc<dyn Cmd>,
    name: &str,
    target: SshTarget,
    start_path: Option<&str>,
    files_only: bool,
) -> Result<Established, String> {
    let off = |e: SftpError| {
        let said = crate::i18n::t(
            "이 서버에는 sh가 없고 SFTP도 열리지 않음",
            "This server has no sh, and SFTP does not open",
        );
        match e {
            // ssh's own words (only what is UTF-8 is kept)
            SftpError::Disconnected(why) => format!("{said} · {why}"),
            e => format!("{said} · {}", e.message()),
        }
    };
    let never = AtomicBool::new(false);
    let conn = cmd
        .open_sftp(&sftp_argv(&target), CMD_TIMEOUT)
        .map_err(off)?;
    let home = conn.realpath(b".", &never).map_err(off)?;
    let windows = sftp_panel::is_windows_home(&home);
    let session = RemoteSession::new_sftp(
        name.to_string(),
        target,
        Arc::clone(cmd),
        conn,
        windows,
        home.clone(),
    );
    let session = Arc::new(match files_only {
        true => session.files_only(),
        false => session,
    });
    let home = PathBuf::from(os_from_bytes(home));
    let typed = match start_path.unwrap_or("") {
        "" => "~",
        p => p,
    };
    let at = sftp_panel::resolve(&session, &home, typed, false).map_err(|e| {
        crate::tr!(
            "시작 경로를 열 수 없음: {e}",
            "Cannot open the start path: {e}"
        )
    })?;
    if at.focus.is_some() {
        return Err(crate::tr!(
            "시작 경로를 열 수 없음",
            "Cannot open the start path"
        ));
    }
    Ok(Established {
        session,
        start: at.dir,
    })
}

/// The same for a server with `sh`, whose `uname -s` said `uname`.
fn establish_sh(
    cmd: &Arc<dyn Cmd>,
    name: &str,
    target: SshTarget,
    start_path: Option<&str>,
    uname: &[u8],
) -> Result<Established, String> {
    let uname_s = String::from_utf8_lossy(uname);
    let os = parse_uname(&uname_s);
    // `ssh -V` prints to stderr; failing to run it is not fatal (assume sftp).
    let v = cmd.run(&[OsString::from("ssh"), OsString::from("-V")]);
    let version = format!(
        "{}{}",
        String::from_utf8_lossy(&v.stderr),
        String::from_utf8_lossy(&v.stdout)
    );
    let session = Arc::new(RemoteSession::new(
        name.to_string(),
        target,
        os,
        scp_mode_from_version(&version),
        Arc::clone(cmd),
    ));
    session.note_system(&uname_s);
    let out = session
        .exec(&start_path_cmd(start_path.unwrap_or("")))
        .map_err(|e| e.message())?;
    if out.code != Some(0) {
        return Err(first_line(
            &out.stderr,
            &crate::tr!("시작 경로를 열 수 없음", "Cannot open the start path"),
        ));
    }
    let Some(end) = out.stdout.iter().position(|&b| b == 0) else {
        return Err(crate::tr!(
            "시작 경로를 알 수 없음",
            "Cannot determine the start path"
        ));
    };
    if end == 0 {
        return Err(crate::tr!(
            "시작 경로를 알 수 없음",
            "Cannot determine the start path"
        ));
    }
    let start = PathBuf::from(os_from_bytes(out.stdout[..end].to_vec()));
    Ok(Established { session, start })
}

/// `user@host:port` out of what `ssh -G` prints.
fn address_in(stdout: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(stdout);
    let value = |key: &str| {
        let mut lines = text.lines().filter_map(|l| l.split_once(' '));
        let (_, value) = lines.find(|(k, _)| *k == key)?;
        Some(value.trim()).filter(|v| !v.is_empty())
    };
    let host = value("hostname")?;
    // (an address with colons of its own)
    let host = match host.contains(':') {
        true => format!("[{host}]"),
        false => host.to_string(),
    };
    Some(format!("{}@{host}:{}", value("user")?, value("port")?))
}

#[cfg(test)]
mod tests {
    #[test]
    fn an_address_is_what_ssh_says() {
        let said = b"host web-1\nuser deploy\nhostname web.example.com\nport 2222\n";
        let is = |out: &[u8]| super::address_in(out);
        assert_eq!(is(said).as_deref(), Some("deploy@web.example.com:2222"));
        let six = b"user a\nhostname 2001:db8::1\nport 22\n";
        assert_eq!(is(six).as_deref(), Some("a@[2001:db8::1]:22"));
        assert_eq!(is(b"user a\nport 22\n"), None);
        assert_eq!(is(b""), None);
    }

    use super::*;
    use crate::remote::{check_argv, exec_argv, master_argv};
    use std::sync::Mutex;

    #[cfg(windows)]
    #[test]
    fn a_stream_off_the_console_gives_all_and_the_code() {
        let argv = ["cmd.exe", "/d", "/c", "cd& echo no>&2& exit 3"].map(OsString::from);
        let mut s = OffConsoleCmd.spawn_stream(&argv).unwrap();
        let (mut out, mut err) = (String::new(), String::new());
        s.stdout.read_to_string(&mut out).unwrap();
        s.stderr.read_to_string(&mut err).unwrap();
        let root = std::env::var("SystemRoot").unwrap();
        assert_eq!(out.trim().to_lowercase(), root.to_lowercase());
        assert_eq!((err.trim(), s.handle.wait()), ("no", Some(3)));
    }

    /// npm on Windows is a batch file, and what it starts must not go on
    /// asking a registry when it is stopped.
    #[cfg(windows)]
    #[test]
    fn what_a_batch_file_started_is_stopped_with_it() {
        let dir = tempfile::tempdir().unwrap();
        let held = dir.path().join("held.txt");
        let batch = dir.path().join("long.cmd");
        let text = "@(echo started& ping -n 120 127.0.0.1) > \"%~dp0held.txt\"\r\n";
        std::fs::write(&batch, text).unwrap();
        let cancel = AtomicBool::new(false);
        let started = Instant::now();
        std::thread::scope(|s| {
            let run = s.spawn(|| {
                let argv = [batch.clone().into_os_string()];
                run_off_console(&argv, Duration::from_secs(60), &cancel)
            });
            while std::fs::metadata(&held).map_or(0, |m| m.len()) == 0 {
                assert!(
                    started.elapsed() < Duration::from_secs(50),
                    "it did not start"
                );
                std::thread::sleep(Duration::from_millis(5));
            }
            cancel.store(true, Ordering::SeqCst);
            assert_eq!(run.join().unwrap().code, None);
        });
        // open in a program it cannot be removed
        while std::fs::remove_file(&held).is_err() {
            assert!(started.elapsed() < Duration::from_secs(90), "ping runs on");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    type Responder = Box<dyn Fn(&[String]) -> CmdOutput + Send + Sync>;

    struct Fake {
        log: Mutex<Vec<Vec<String>>>,
        interactive: Mutex<Vec<Vec<String>>>,
        cancellable: Mutex<usize>,
        respond: Responder,
    }

    impl Fake {
        fn new(respond: impl Fn(&[String]) -> CmdOutput + Send + Sync + 'static) -> Arc<Self> {
            Arc::new(Self {
                log: Mutex::new(Vec::new()),
                interactive: Mutex::new(Vec::new()),
                cancellable: Mutex::new(0),
                respond: Box::new(respond),
            })
        }
        fn calls(&self) -> usize {
            self.log.lock().unwrap().len()
        }
    }

    use crate::testutil::{strs, without_log};

    #[test]
    fn a_refused_login_without_a_terminal_is_told_by_its_reason() {
        use crate::i18n::{Lang, with_lang};
        let told = |lang, code, stderr: &str| {
            with_lang(lang, || batch_login_error(code, stderr.as_bytes(), "h 'x'"))
        };
        let terminal = [
            "Only key authentication works in the app. Use hdir in a terminal",
            "앱에서는 키 인증만 됩니다. 터미널의 hdir를 사용하세요",
        ];
        let agent = [
            "Only key authentication works on Windows. Use ssh-agent or a key without a passphrase",
            "Windows에서는 키 인증만 됩니다. ssh-agent에 키를 넣거나 암호 없는 키를 쓰세요",
        ];
        let which = [
            "Name the key for this server in the ssh config (IdentityFile, IdentitiesOnly yes)",
            "ssh 설정에서 이 서버에 쓸 키를 정하세요 (IdentityFile, IdentitiesOnly yes)",
        ];
        for (auth, on_windows) in [
            ("u@h: Permission denied (publickey,password).\n", agent),
            (
                "Received disconnect from 1.2.3.4: Too many authentication failures\n",
                which,
            ),
        ] {
            let to_do = if cfg!(windows) { on_windows } else { terminal };
            let en = told(Lang::En, Some(255), auth);
            let (why, hint) = en.rsplit_once('\n').unwrap();
            assert_eq!(hint, to_do[0]);
            assert_eq!(in_one_line(&en), hint);
            // and the same as the terminal says
            let f = Fake::new(move |_| CmdOutput {
                code: Some(255),
                stderr: auth.into(),
                ..CmdOutput::default()
            });
            let terminal = with_lang(Lang::En, || start_master(&*f, &target()));
            assert_eq!(terminal, Err(why.to_string()));
            assert!(why.ends_with(auth.trim()), "{why}");
            let ko = told(Lang::Ko, Some(255), auth);
            assert_eq!(in_one_line(&ko), to_do[1]);
        }
        let key = told(Lang::En, Some(255), "Host key verification failed.\n");
        assert!(key.contains("host key") && key.contains("h 'x'"), "{key}");
        // anything else: ssh's own last word
        let net = "Warning: w\nssh: Could not resolve hostname h\n\n";
        assert_eq!(
            in_one_line(&told(Lang::En, Some(255), net)),
            "ssh: Could not resolve hostname h"
        );
        assert!(told(Lang::En, Some(1), "").contains('1'));
        assert_eq!(told(Lang::En, None, "timed out"), "timed out");
    }

    /// Another try with someone to answer is worth it only where ssh would
    /// have asked, and the connection is shared: else every later command
    /// would ask again.
    #[test]
    fn a_login_that_would_ask_is_told_from_one_that_cannot_be() {
        let asks = |code, stderr: &str, t: &SshTarget| {
            let stderr = stderr.as_bytes().to_vec();
            let f = Fake::new(move |_| CmdOutput {
                code,
                stderr: stderr.clone(),
                ..CmdOutput::default()
            });
            let no = AtomicBool::new(false);
            let e = start_master_without_a_terminal(&*f, t, None, &no).unwrap_err();
            assert!(!e.why.is_empty());
            e.asks
        };
        let dir = tempfile::tempdir().unwrap();
        let t = SshTarget {
            control_path: dir.path().join("cm-%C"),
            ..target()
        };
        let password = "u@h: Permission denied (publickey,password).\n";
        let unknown = "Host key verification failed.\n";
        assert!(asks(Some(255), password, &t) && asks(Some(255), unknown, &t));
        let changed = format!("@ WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED! @\n{unknown}");
        for (code, said) in [
            (Some(255), changed.as_str()),
            (
                Some(255),
                "ssh: connect to host h port 22: Operation timed out\n",
            ),
            (Some(255), "h: Too many authentication failures\n"),
            (Some(1), password),
            (None, password),
        ] {
            assert!(!asks(code, said, &t), "{said}");
        }
        assert!(!asks(Some(255), password, &t.without_sharing()));
    }

    #[cfg(unix)]
    #[test]
    fn the_system_runner_gives_a_command_its_stdin() {
        let argv = ["/bin/sh", "-c", "cat"].map(OsString::from);
        let bytes = b"a\0b\r\n\xff no end";
        let out = SystemCmd
            .run_with_stdin(
                &argv,
                bytes,
                Duration::from_secs(10),
                &AtomicBool::new(false),
            )
            .unwrap();
        assert_eq!(
            (out.code, out.stdout.as_slice()),
            (Some(0), bytes.as_slice())
        );
    }

    #[test]
    fn exec_with_stdin_gives_the_end_as_it_is_and_keeps_the_session() {
        struct In(Mutex<Vec<Vec<u8>>>);
        impl Cmd for In {
            fn run(&self, _a: &[OsString]) -> CmdOutput {
                CmdOutput::default()
            }
            fn run_interactive(&self, a: &[OsString]) -> CmdOutput {
                self.run(a)
            }
            fn run_with_stdin(
                &self,
                _a: &[OsString],
                stdin: &[u8],
                _limit: Duration,
                _c: &AtomicBool,
            ) -> Result<CmdOutput, String> {
                self.0.lock().unwrap().push(stdin.to_vec());
                Ok(CmdOutput {
                    code: Some(255),
                    ..CmdOutput::default()
                })
            }
        }
        let cmd = Arc::new(In(Mutex::new(Vec::new())));
        let session = RemoteSession::new(
            "web".into(),
            SshTarget {
                host: "web".into(),
                port: None,
                control_path: Default::default(),
            },
            RemoteOs::Linux,
            ScpMode::Sftp,
            cmd.clone(),
        );
        let run = || {
            session.exec_with_stdin(
                b"cat",
                b"xy",
                Duration::from_secs(1),
                &AtomicBool::new(false),
            )
        };
        // 255 is not "did not run": the server may have gone on
        assert_eq!(run().map(|o| o.code), Ok(Some(255)));
        assert!(session.is_alive());
        session.set_alive(false);
        assert_eq!(run(), Err(SessionError::Disconnected));
        assert_eq!(cmd.0.lock().unwrap().as_slice(), [b"xy".to_vec()]);
    }

    #[test]
    fn what_never_started_is_an_error_and_not_an_end() {
        let none = [OsString::from("/nonexistent/hdir-no-ssh")];
        let got =
            SystemCmd.run_with_stdin(&none, b"x", Duration::from_secs(5), &AtomicBool::new(false));
        assert!(got.is_err(), "{got:?}");
        // a runner that takes no stdin
        struct Plain;
        impl Cmd for Plain {
            fn run(&self, _a: &[OsString]) -> CmdOutput {
                CmdOutput::default()
            }
            fn run_interactive(&self, a: &[OsString]) -> CmdOutput {
                self.run(a)
            }
        }
        let session = RemoteSession::new(
            "web".into(),
            SshTarget {
                host: "web".into(),
                port: None,
                control_path: Default::default(),
            },
            RemoteOs::Linux,
            ScpMode::Sftp,
            Arc::new(Plain),
        );
        let got =
            session.exec_with_stdin(b"cat", b"", Duration::from_secs(1), &AtomicBool::new(false));
        assert!(matches!(got, Err(SessionError::Spawn(_))), "{got:?}");
        assert!(session.is_alive());
    }

    #[cfg(unix)]
    #[test]
    fn a_program_left_behind_by_a_login_is_not_waited_for() {
        let argv = ["/bin/sh", "-c", "sleep 8 & echo refused >&2; exit 255"].map(OsString::from);
        let begun = Instant::now();
        let out = SystemCmd.run_detaching(&argv);
        assert_eq!(out.code, Some(255));
        assert_eq!(out.stderr, b"refused\n");
        assert!(
            begun.elapsed() < Duration::from_secs(6),
            "{:?}",
            begun.elapsed()
        );
    }

    impl Cmd for Fake {
        fn run(&self, argv: &[OsString]) -> CmdOutput {
            let a = strs(argv);
            self.log.lock().unwrap().push(a.clone());
            (self.respond)(&a)
        }
        fn run_interactive(&self, argv: &[OsString]) -> CmdOutput {
            let a = strs(argv);
            self.interactive.lock().unwrap().push(a.clone());
            (self.respond)(&a)
        }
        fn run_cancellable(&self, argv: &[OsString], _cancel: &AtomicBool) -> CmdOutput {
            *self.cancellable.lock().unwrap() += 1;
            self.run(argv)
        }
    }

    fn out(code: i32, stdout: &str) -> CmdOutput {
        CmdOutput {
            code: Some(code),
            stdout: stdout.as_bytes().to_vec(),
            stderr: Vec::new(),
        }
    }

    fn target() -> SshTarget {
        SshTarget {
            host: "choi@example.com".into(),
            port: Some(2222),
            control_path: PathBuf::from("/tmp/hdir-1/cm-%C"),
        }
    }

    fn remote_cmd_of(a: &[String]) -> Option<&str> {
        // exec_argv: ssh -o CP -o BatchMode=yes [-p N] -- host CMD
        let i = a.iter().position(|s| s == "--")?;
        a.get(i + 2).map(String::as_str)
    }

    fn session_with(fake: Arc<Fake>, os: RemoteOs) -> Arc<RemoteSession> {
        Arc::new(RemoteSession::new(
            "web".into(),
            target(),
            os,
            ScpMode::Sftp,
            fake,
        ))
    }

    /// A pipe read by [`crate::untar::UNTAR`] is unpacked in this process,
    /// names kept as sent; a failure and Esc are told as a command's.
    #[test]
    fn a_pipe_into_untar_unpacks_here() {
        use std::fs;
        let t = tempfile::tempdir().unwrap();
        let nfd = "\u{1112}\u{1161}\u{11ab}e\u{301}.txt";
        let mut b = tar::Builder::new(Vec::new());
        let mut h = tar::Header::new_gnu();
        h.set_size(2);
        h.set_mode(0o644);
        b.append_data(&mut h, nfd, &b"hi"[..]).unwrap();
        let tarball = t.path().join("a.tar");
        fs::write(&tarball, b.into_inner().unwrap()).unwrap();
        fs::write(t.path().join("junk"), "not a tar at all").unwrap();
        let cat = |f: &str| -> Vec<OsString> {
            let f = t.path().join(f);
            if cfg!(windows) {
                vec!["cmd".into(), "/c".into(), {
                    let mut c = OsString::from("type ");
                    c.push(&f);
                    c
                }]
            } else {
                vec!["cat".into(), f.into()]
            }
        };
        let into = |d: &str| -> Vec<OsString> {
            let d = t.path().join(d);
            fs::create_dir(&d).unwrap();
            vec![crate::untar::UNTAR.into(), d.into()]
        };
        let no = AtomicBool::new(false);
        let limit = Duration::from_secs(10);
        let (a, b) = run_pipe_through_file(&cat("a.tar"), &into("ok"), limit, &no);
        assert_eq!((a.code, b.code), (Some(0), Some(0)), "{b:?}");
        assert_eq!(fs::read(t.path().join("ok").join(nfd)).unwrap(), b"hi");
        let (_, b) = run_pipe_through_file(&cat("junk"), &into("bad"), limit, &no);
        assert_eq!(b.code, Some(1), "{b:?}");
        assert!(!b.stderr.is_empty());
        let (_, b) =
            run_pipe_through_file(&cat("a.tar"), &into("esc"), limit, &AtomicBool::new(true));
        assert_ne!(b.code, Some(0), "{b:?}");
    }

    /// What the unpack left out is told in the run's stdout (exit code 0),
    /// not as a failure; a stream with nothing receivable still fails.
    #[test]
    fn an_untar_that_left_entries_out_tells_so_in_its_output() {
        use std::fs;
        let t = tempfile::tempdir().unwrap();
        let tarball = |name: &str, items: &[&str]| {
            let mut out = Vec::new();
            for n in items {
                // the name as it is, which a Builder would refuse on Windows
                let mut h = tar::Header::new_gnu();
                h.as_old_mut().name[..n.len()].copy_from_slice(n.as_bytes());
                h.set_size(1);
                h.set_mode(0o644);
                h.set_cksum();
                out.extend_from_slice(h.as_bytes());
                out.extend_from_slice(&[b'x'; 1]);
                out.resize(out.len().div_ceil(512) * 512, 0);
            }
            out.extend_from_slice(&[0; 1024]);
            fs::write(t.path().join(name), out).unwrap();
        };
        tarball("mixed.tar", &["good.txt", "a:b", "what?.txt"]);
        tarball("none.tar", &["a:b"]);
        let cat = |f: &str| -> Vec<OsString> {
            let f = t.path().join(f);
            if cfg!(windows) {
                vec!["cmd".into(), "/c".into(), {
                    let mut c = OsString::from("type ");
                    c.push(&f);
                    c
                }]
            } else {
                vec!["cat".into(), f.into()]
            }
        };
        let into = |d: &str| -> Vec<OsString> {
            let d = t.path().join(d);
            fs::create_dir(&d).unwrap();
            vec![crate::untar::UNTAR.into(), d.into()]
        };
        let no = AtomicBool::new(false);
        let limit = Duration::from_secs(10);
        let (_, b) = run_pipe_through_file(&cat("mixed.tar"), &into("m"), limit, &no);
        assert_eq!(b.code, Some(0), "{b:?}");
        assert!(b.stderr.is_empty(), "{b:?}");
        let left = crate::untar::skipped_in(&b.stdout).expect("told in stdout");
        let w = left.warning;
        assert_eq!(left.count, 2);
        assert!(w.contains("a:b") && w.contains("what?.txt"), "{w}");
        assert_eq!(fs::read(t.path().join("m").join("good.txt")).unwrap(), b"x");
        let (_, b) = run_pipe_through_file(&cat("none.tar"), &into("n"), limit, &no);
        assert_eq!(b.code, Some(1), "{b:?}");
        assert!(String::from_utf8_lossy(&b.stderr).contains("a:b"), "{b:?}");
    }

    // ---- control path ----

    #[cfg(unix)]
    #[test]
    fn control_path_uses_cache_dir_when_short() {
        let p = control_path(Some(Path::new("/home/u/.cache")), 501);
        assert_eq!(p, PathBuf::from("/home/u/.cache/hdir/cm-%C"));
    }

    #[cfg(unix)]
    #[test]
    fn control_path_falls_back_to_tmp_when_too_long() {
        let long = "/Users/someone-with-a-very-long-name/Library/Caches/and/more/nesting";
        let p = control_path(Some(Path::new(long)), 501);
        assert_eq!(p, PathBuf::from("/tmp/hdir-501/cm-%C"));
        assert_eq!(control_path(None, 7), PathBuf::from("/tmp/hdir-7/cm-%C"));
        for cache in ["/root/.cache", "/home/u/.cache"] {
            let p = control_path(Some(Path::new(cache)), 0);
            assert_eq!(p, PathBuf::from("/tmp/hdir-0/cm-%C"), "{cache}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn ensure_control_dir_creates_private_dir() {
        use std::os::unix::fs::PermissionsExt;
        let t = tempfile::tempdir().unwrap();
        let sock = t.path().join("a/b/cm-%C");
        ensure_control_dir(&sock).unwrap();
        let dir = sock.parent().unwrap();
        assert_eq!(dir.metadata().unwrap().permissions().mode() & 0o777, 0o700);
        ensure_control_dir(&sock).unwrap(); // idempotent
    }

    #[cfg(unix)]
    #[test]
    fn ensure_control_dir_refuses_a_symlink() {
        use std::os::unix::fs::PermissionsExt;
        let t = tempfile::tempdir().unwrap();
        let real = t.path().join("real");
        std::fs::create_dir(&real).unwrap();
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o700)).unwrap();
        let link = t.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert!(ensure_control_dir(&link.join("cm-%C")).is_err());
        let mode = real.metadata().unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700, "never touched through the link");
    }

    #[cfg(unix)]
    #[test]
    fn ensure_control_dir_closes_a_folder_that_was_made_too_open() {
        use std::os::unix::fs::PermissionsExt;
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join("loose");
        std::fs::create_dir(&dir).unwrap();
        let sock = dir.join("cm-%C");
        std::fs::write(dir.join("update-check-site"), "").unwrap();
        let mode = || dir.metadata().unwrap().permissions().mode() & 0o777;
        for (open, left) in [
            (0o755, 0o700),
            (0o775, 0o700),
            (0o777, 0o700),
            (0o701, 0o700),
            (0o500, 0o500), // stricter is fine
        ] {
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(open)).unwrap();
            ensure_control_dir(&sock).unwrap();
            assert_eq!(mode(), left, "{open:o}");
        }
        // (a folder that may not be written cannot be cleared away)
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    }

    /// A socket of another user would be trusted.
    #[cfg(unix)]
    #[test]
    fn only_files_of_this_user_and_root_are_accepted() {
        for (owners, ok) in [
            (&[][..], true),
            (&[1000, 1000], true),
            (&[1000, 0], true),
            (&[1000, 1001], false),
            (&[1002, 1000], false),
        ] {
            assert_eq!(no_strangers(1000, owners), ok, "{owners:?}");
        }
    }

    /// `/tmp/hdir-0`, made by somebody before root's hdir did.
    #[cfg(unix)]
    #[test]
    fn a_folder_that_another_user_made_first_is_refused_and_left_alone() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join("hdir-0");
        std::fs::create_dir(&dir).unwrap();
        let mine = dir.metadata().unwrap().uid();
        // (run by root, root's is the one of somebody else)
        let other = if mine == 0 { 1000 } else { 0 };
        for mode in [0o700, 0o755, 0o777] {
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(mode)).unwrap();
            let e = close_dir_as(&dir, other).unwrap_err().to_string();
            assert!(e.contains("소유자가 다름"), "{e}");
            assert!(e.contains("지우면 새로 만듭니다"), "{e}");
            let now = dir.metadata().unwrap().permissions().mode() & 0o777;
            assert_eq!(now, mode);
        }
        close_dir_as(&dir, mine).unwrap();
    }

    /// The order on a new computer: the first start checks for an update, and
    /// a server is opened later. The umask is of the whole process, so each is
    /// tried in one of its own.
    #[cfg(unix)]
    #[test]
    fn the_update_check_leaves_a_folder_that_ssh_can_use() {
        use std::os::unix::fs::PermissionsExt;
        const CHILD: &str = "HDIR_TEST_UMASK_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let name = "session::tests::the_update_check_leaves_a_folder_that_ssh_can_use";
            for umask in ["022", "002", "000", "277"] {
                let out = std::process::Command::new("sh")
                    .args([
                        "-c",
                        "umask \"$1\"; exec \"$2\" --exact \"$3\"",
                        "sh",
                        umask,
                    ])
                    .arg(std::env::current_exe().unwrap())
                    .arg(name)
                    .env(CHILD, "1")
                    .output()
                    .unwrap();
                let text = String::from_utf8_lossy(&out.stdout);
                assert!(out.status.success(), "{umask}: {text}");
                assert!(text.contains("1 passed"), "{umask}: {text}");
            }
            return;
        }
        let t = tempfile::tempdir().unwrap();
        std::fs::set_permissions(t.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let writers: [fn(&Path); 2] = [
            crate::update::keep_answer_in,
            crate::restore::note_failure_in,
        ];
        for (n, write) in writers.iter().enumerate() {
            let cache = t.path().join(format!("cache {n}"));
            std::fs::create_dir(&cache).unwrap();
            std::fs::set_permissions(&cache, std::fs::Permissions::from_mode(0o755)).unwrap();
            let dir = cache.join("hdir");
            write(&dir);
            assert!(dir.read_dir().unwrap().next().is_some());
            let mode = dir.metadata().unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o700, "{mode:o}");
            ensure_control_dir(&dir.join("cm-%C")).unwrap();
            // and once more, when it is there
            write(&dir);
        }
    }

    // ---- timeouts ----

    /// A terminal that closes sends SIGHUP to hdir's process group: what an
    /// upload runs must not be in it, or it dies with the window (HDIR-289).
    #[cfg(unix)]
    #[test]
    fn plain_commands_and_transfers_lead_a_process_group() {
        // succeeds only when there is a group with the shell's own number
        let argv = ["sh", "-c", "kill -0 -$$ && echo leads"].map(OsString::from);
        for out in [
            SystemCmd.run(&argv),
            SystemCmd.run_transfer(&argv),
            run_through_files(&argv, None, CMD_TIMEOUT, None, false).0,
        ] {
            assert_eq!(out.stdout, b"leads\n", "{out:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_command_out_of_time_takes_its_helpers_along() {
        // the helper would hold the output open for a minute
        let argv = ["sh", "-c", "sleep 60 & wait"].map(OsString::from);
        let start = Instant::now();
        let o = run_limited(&argv, Duration::from_millis(200));
        assert_eq!(o.code, None);
        assert!(start.elapsed() < Duration::from_secs(30));
    }

    #[cfg(unix)]
    #[test]
    fn run_limited_kills_a_hanging_child() {
        let start = std::time::Instant::now();
        let argv: Vec<OsString> = vec!["sleep".into(), "30".into()];
        let o = run_limited(&argv, std::time::Duration::from_millis(200));
        assert!(start.elapsed() < std::time::Duration::from_secs(5));
        assert_eq!(o.code, None);
        assert_eq!(first_line(&o.stderr, ""), timeout_msg());
    }

    #[cfg(unix)]
    #[test]
    fn run_cancellable_stops_the_child_and_its_children_when_cancelled() {
        let cancel = Arc::new(AtomicBool::new(false));
        let c2 = Arc::clone(&cancel);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(150));
            c2.store(true, Ordering::SeqCst);
        });
        let start = Instant::now();
        // The grandchild keeps stderr open; it must die with the group.
        let argv: Vec<OsString> = vec!["sh".into(), "-c".into(), "sleep 30 & sleep 30".into()];
        let o = run_cancellable(&argv, Duration::from_secs(60), &cancel);
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "{:?}",
            start.elapsed()
        );
        assert_eq!(o.code, None);
        assert_eq!(first_line(&o.stderr, ""), cancelled_msg());
    }

    /// The signal must also reach a process that is just being started: the
    /// script starts one after the other while it is killed. (They end by
    /// themselves, also when the tested code is broken.)
    #[cfg(unix)]
    #[test]
    fn a_child_that_is_being_started_does_not_outlive_a_cancel() {
        let tmp = tempfile::tempdir().unwrap();
        for round in 0..12 {
            let mark = tmp.path().join(format!("mark{round}"));
            let script = "i=0; while [ $i -lt 40 ]; do sleep 20 & i=$((i+1)); \
                          [ $i = 3 ] && echo > \"$1\"; done; wait";
            let argv: Vec<OsString> = vec![
                "sh".into(),
                "-c".into(),
                script.into(),
                "sh".into(),
                mark.clone().into(),
            ];
            let cancel = AtomicBool::new(false);
            let start = Instant::now();
            let o = std::thread::scope(|scope| {
                scope.spawn(|| {
                    while !mark.exists() && start.elapsed() < Duration::from_secs(15) {
                        std::thread::sleep(Duration::from_millis(1));
                    }
                    cancel.store(true, Ordering::SeqCst);
                });
                run_cancellable(&argv, Duration::from_secs(60), &cancel)
            });
            assert_eq!(first_line(&o.stderr, ""), cancelled_msg());
            let took = start.elapsed();
            assert!(took < Duration::from_secs(17), "round {round}: {took:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_group_is_killed_until_its_pipes_are_closed_and_not_for_ever() {
        use std::os::unix::process::CommandExt;
        let sleeper = |group: i32| {
            let mut c = Command::new("sleep");
            c.arg("20").process_group(group);
            c.spawn().unwrap()
        };
        let asked = std::cell::Cell::new(0);
        let mut leader = sleeper(0);
        kill_group(&mut leader, Duration::from_secs(60), || {
            asked.set(asked.get() + 1);
            asked.get() == 3
        });
        assert_eq!(asked.get(), 3);
        assert_eq!(leader.wait().unwrap().code(), None);
        let mut leader = sleeper(0);
        let start = Instant::now();
        kill_group(&mut leader, Duration::from_millis(30), || false);
        assert!(start.elapsed() >= Duration::from_millis(30));
        assert_eq!(leader.wait().unwrap().code(), None);
    }

    #[test]
    fn tar_is_started_in_its_folder() {
        let v = |a: &[&str]| a.iter().map(OsString::from).collect::<Vec<_>>();
        let argv = v(&["tar", "-cf", "p", "-C", "/d", "./-C"]);
        let (rest, dir) = tar_started_in(&argv).unwrap();
        assert_eq!(
            (rest, dir.to_str()),
            (v(&["tar", "-cf", "p", "./-C"]), Some("/d"))
        );
        for other in [
            &["ssh", "-C", "h", "true"][..],
            &["tar", "-tf", "p"],
            &["tar", "-C"],
            &[],
        ] {
            assert!(tar_started_in(&v(other)).is_none(), "{other:?}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn running_through_files_works_on_windows() {
        let no = AtomicBool::new(false);
        let cmd = |c: &str| -> Vec<OsString> { vec!["cmd".into(), "/C".into(), c.into()] };
        let (o, _) = run_through_files(
            &cmd("echo hi& echo oops 1>&2& exit /b 3"),
            None,
            Duration::from_secs(10),
            None,
            false,
        );
        assert_eq!(o.code, Some(3));
        assert_eq!(String::from_utf8_lossy(&o.stdout).trim(), "hi");
        assert_eq!(first_line(&o.stderr, ""), "oops");
        let (a, b) = run_pipe_through_file(
            &cmd("echo abc"),
            &cmd("findstr b"),
            Duration::from_secs(10),
            &no,
        );
        assert_eq!((a.code, b.code), (Some(0), Some(0)));
        assert_eq!(String::from_utf8_lossy(&b.stdout).trim(), "abc");
        let (a, b) = run_pipe_through_file(
            &cmd("exit /b 2"),
            &cmd("echo never"),
            Duration::from_secs(10),
            &no,
        );
        assert_eq!(
            (a.code, b.code),
            (Some(2), None),
            "a failed writer never starts the reader"
        );
        let cancel = Arc::new(AtomicBool::new(false));
        let c2 = Arc::clone(&cancel);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            c2.store(true, Ordering::SeqCst);
        });
        let start = Instant::now();
        let (o, _) = run_through_files(
            &cmd("ping -n 30 127.0.0.1 >NUL"),
            None,
            Duration::from_secs(60),
            Some(&cancel),
            false,
        );
        assert!(start.elapsed() < Duration::from_secs(10));
        assert_eq!(first_line(&o.stderr, ""), cancelled_msg());
    }

    #[cfg(unix)]
    #[test]
    fn running_through_files_captures_output_and_pipes_in_two_steps() {
        let no = AtomicBool::new(false);
        let sh = |c: &str| -> Vec<OsString> { vec!["sh".into(), "-c".into(), c.into()] };
        let (o, _) = run_through_files(
            &sh("printf hi; echo oops >&2; exit 3"),
            None,
            Duration::from_secs(5),
            None,
            false,
        );
        assert_eq!((o.code, o.stdout.as_slice()), (Some(3), &b"hi"[..]));
        assert_eq!(first_line(&o.stderr, ""), "oops");
        let (a, b) = run_pipe_through_file(
            &sh("printf 'a b'"),
            &sh("tr a-z A-Z"),
            Duration::from_secs(5),
            &no,
        );
        assert_eq!(
            (a.code, b.code, b.stdout.as_slice()),
            (Some(0), Some(0), &b"A B"[..])
        );
        // a failed writer never starts the reader
        let (a, b) = run_pipe_through_file(
            &sh("exit 2"),
            &sh("touch /nonexistent/x"),
            Duration::from_secs(5),
            &no,
        );
        assert_eq!((a.code, b.code), (Some(2), None));
        let cancel = Arc::new(AtomicBool::new(false));
        let c2 = Arc::clone(&cancel);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            c2.store(true, Ordering::SeqCst);
        });
        let start = Instant::now();
        let (o, _) = run_through_files(
            &sh("sleep 30"),
            None,
            Duration::from_secs(60),
            Some(&cancel),
            false,
        );
        assert!(start.elapsed() < Duration::from_secs(5));
        assert_eq!(first_line(&o.stderr, ""), cancelled_msg());
    }

    #[cfg(unix)]
    #[test]
    fn a_pipe_feeds_one_into_the_other_and_reports_both() {
        let no = AtomicBool::new(false);
        let a: Vec<OsString> = vec![
            "sh".into(),
            "-c".into(),
            "printf 'a b'; echo oops >&2; exit 3".into(),
        ];
        let b: Vec<OsString> = vec!["sh".into(), "-c".into(), "tr a-z A-Z; exit 4".into()];
        let (oa, ob) = run_pipe_cancellable(&a, &b, Duration::from_secs(5), &no);
        assert_eq!((oa.code, ob.code), (Some(3), Some(4)));
        assert_eq!(ob.stdout, b"A B");
        assert_eq!(first_line(&oa.stderr, ""), "oops");
        let bad: Vec<OsString> = vec!["/nonexistent/x".into()];
        let (oa, ob) = run_pipe_cancellable(&a, &bad, Duration::from_secs(5), &no);
        assert_eq!((oa.code, ob.code), (None, None), "{oa:?} {ob:?}");
    }

    #[cfg(unix)]
    #[test]
    fn a_cancelled_pipe_stops_both_sides_quickly() {
        let cancel = Arc::new(AtomicBool::new(false));
        let c2 = Arc::clone(&cancel);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(150));
            c2.store(true, Ordering::SeqCst);
        });
        let start = Instant::now();
        let a: Vec<OsString> = vec![
            "sh".into(),
            "-c".into(),
            "sleep 30 & while :; do echo x; sleep 1; done".into(),
        ];
        let b: Vec<OsString> = vec!["sh".into(), "-c".into(), "cat >/dev/null; sleep 30".into()];
        let (oa, ob) = run_pipe_cancellable(&a, &b, Duration::from_secs(60), &cancel);
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "{:?}",
            start.elapsed()
        );
        assert_eq!(first_line(&oa.stderr, ""), cancelled_msg());
        assert_eq!(first_line(&ob.stderr, ""), cancelled_msg());
    }

    #[cfg(unix)]
    #[test]
    fn run_cancellable_returns_normally_when_not_cancelled() {
        let cancel = AtomicBool::new(false);
        let argv: Vec<OsString> = vec!["sh".into(), "-c".into(), "printf hi; exit 4".into()];
        let o = run_cancellable(&argv, Duration::from_secs(5), &cancel);
        assert_eq!((o.code, o.stdout.as_slice()), (Some(4), &b"hi"[..]));
    }

    #[test]
    fn cancellable_session_calls_use_the_cancellable_runner() {
        let f = Fake::new(|_| CmdOutput {
            code: Some(0),
            ..CmdOutput::default()
        });
        let s = session_with(Arc::clone(&f), RemoteOs::Linux);
        let cancel = AtomicBool::new(false);
        s.exec_cancellable(b"cp a b", &cancel).unwrap();
        s.scp_cancellable(&["scp".into(), "x".into()], &cancel)
            .unwrap();
        assert_eq!(*f.cancellable.lock().unwrap(), 2);
    }

    #[test]
    fn a_cancellable_call_exiting_255_marks_the_session_dead() {
        let f = Fake::new(|_| CmdOutput {
            code: Some(255),
            ..CmdOutput::default()
        });
        let s = session_with(f, RemoteOs::Linux);
        let cancel = AtomicBool::new(false);
        let e = s.scp_cancellable(&["scp".into()], &cancel).unwrap_err();
        assert_eq!(e, SessionError::Disconnected);
        assert!(!s.is_alive());
        assert_eq!(
            s.exec_cancellable(b"x", &cancel).unwrap_err(),
            SessionError::Disconnected
        );
    }

    #[test]
    fn the_quiet_cancellable_call_tells_255_but_keeps_the_session_alive() {
        let f = Fake::new(|_| out(255, ""));
        let s = session_with(f, RemoteOs::Linux);
        let cancel = AtomicBool::new(false);
        assert_eq!(
            s.exec_cancellable_quiet(b"x", &cancel).unwrap_err(),
            SessionError::Disconnected
        );
        assert!(s.is_alive(), "a connection of its own may have failed");
        s.set_alive(false);
        assert_eq!(
            s.exec_cancellable_quiet(b"x", &cancel).unwrap_err(),
            SessionError::Disconnected
        );
    }

    #[cfg(unix)]
    #[test]
    fn run_limited_returns_output_of_a_quick_child() {
        let argv: Vec<OsString> = vec!["sh".into(), "-c".into(), "printf hi; exit 3".into()];
        let o = run_limited(&argv, std::time::Duration::from_secs(5));
        assert_eq!((o.code, o.stdout.as_slice()), (Some(3), &b"hi"[..]));
    }

    #[test]
    fn a_timed_out_listing_is_an_error_but_keeps_the_session_alive() {
        let f = Fake::new(|_| CmdOutput {
            code: None,
            stdout: Vec::new(),
            stderr: timeout_msg().as_bytes().to_vec(),
        });
        let s = session_with(f, RemoteOs::Linux);
        assert_eq!(s.list(Path::new("/x"), false).unwrap_err(), "시간 초과");
        assert!(s.is_alive());
    }

    // ---- master / establish ----

    #[test]
    fn master_alive_follows_check_exit_code() {
        let ok = Fake::new(|_| out(0, ""));
        assert!(master_alive(&*ok, &target()));
        assert_eq!(strs(&check_argv(&target())), ok.log.lock().unwrap()[0]);
        let dead = Fake::new(|_| out(255, ""));
        assert!(!master_alive(&*dead, &target()));
    }

    /// ssh with a master that is up once `-fN` has run and said `said`; `-G`
    /// names `sock`.
    fn master_fake(sock: Option<PathBuf>, said: &'static str) -> Arc<Fake> {
        let up = AtomicBool::new(false);
        Fake::new(move |a| {
            if a.iter().any(|x| x == "-G") {
                let line = sock
                    .as_ref()
                    .map(|s| format!("controlpath {}\n", s.display()));
                out(0, &line.unwrap_or_default())
            } else if a.iter().any(|x| x == "-O") {
                out(if up.load(Ordering::SeqCst) { 0 } else { 255 }, "")
            } else if a.iter().any(|x| x == "-fN") {
                up.store(said.is_empty(), Ordering::SeqCst);
                CmdOutput {
                    stderr: said.into(),
                    ..out(0, "")
                }
            } else {
                out(0, "")
            }
        })
    }

    #[test]
    fn start_master_runs_master_argv_interactively() {
        let f = master_fake(None, "");
        start_master(&*f, &target()).unwrap();
        let ran = f.interactive.lock().unwrap().clone();
        assert_eq!(ran.len(), 1);
        #[cfg(unix)]
        assert_eq!(ran[0][1], "-E");
        assert_eq!(without_log(&ran[0]), strs(&master_argv(&target())));
        let bad = Fake::new(|_| out(255, ""));
        assert!(start_master(&*bad, &target()).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_start_on_the_terminal_says_that_it_checks_and_does_not_wait_long() {
        use std::sync::Mutex;
        struct Said(Arc<Mutex<Vec<u8>>>);
        impl std::io::Write for Said {
            fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(b);
                Ok(b.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        struct Timed(Arc<Mutex<Vec<u8>>>, Mutex<Vec<(String, bool)>>);
        impl Timed {
            fn note(&self, argv: &[OsString], quick: bool) -> CmdOutput {
                assert!(!self.0.lock().unwrap().is_empty(), "nothing said yet");
                let a = strs(argv);
                self.1.lock().unwrap().push((a[1].clone(), quick));
                out(if quick { 0 } else { 255 }, "")
            }
        }
        impl Cmd for Timed {
            fn run(&self, a: &[OsString]) -> CmdOutput {
                self.note(a, false)
            }
            fn run_within(&self, a: &[OsString], limit: Duration) -> CmdOutput {
                assert_eq!(limit, Duration::from_secs(3));
                self.note(a, true)
            }
            fn run_interactive(&self, a: &[OsString]) -> CmdOutput {
                self.note(a, false)
            }
        }
        let said = Arc::new(Mutex::new(Vec::new()));
        let cmd = Timed(said.clone(), Mutex::new(Vec::new()));
        let t = SshTarget {
            control_path: PathBuf::from("/nonexistent/hdir/cm-%C"),
            ..target()
        };
        let sock = Some(Some(PathBuf::from("/nonexistent/hdir/cm-0a")));
        crate::i18n::with_lang(crate::i18n::Lang::En, || {
            start_master_at(&cmd, &t, sock, true, &mut Said(said.clone()))
        })
        .unwrap();
        // the socket was not asked for again, and the check was a quick one
        assert_eq!(*cmd.1.lock().unwrap(), [("-O".to_string(), true)]);

        let said = String::from_utf8(said.lock().unwrap().clone()).unwrap();
        assert_eq!(said, "checking the existing connection…\n");
    }

    /// After a login on the terminal too, neither the check of the master nor
    /// the `pkill` may hold the screen for long.
    #[cfg(unix)]
    #[test]
    fn the_check_and_the_kill_after_a_terminal_login_are_quick_ones() {
        struct Limits(Mutex<Vec<(String, Option<Duration>)>>);
        impl Cmd for Limits {
            fn run(&self, a: &[OsString]) -> CmdOutput {
                let what = strs(a)[..2].join(" ");
                self.0.lock().unwrap().push((what, None));
                out(255, "")
            }
            fn run_within(&self, a: &[OsString], limit: Duration) -> CmdOutput {
                let what = strs(a)[..2].join(" ");
                self.0.lock().unwrap().push((what, Some(limit)));
                out(255, "")
            }
            fn run_interactive(&self, a: &[OsString]) -> CmdOutput {
                // ssh says it in its log
                std::fs::write(&a[2], "disabling multiplexing\n").unwrap();
                out(0, "")
            }
        }
        let cmd = Limits(Mutex::new(Vec::new()));
        let t = SshTarget {
            control_path: PathBuf::from("/nonexistent/hdir/cm-%C"),
            ..target()
        };
        let sock = Some(Some(PathBuf::from("/nonexistent/hdir/cm-0a")));
        let _ = start_master_at(&cmd, &t, sock, true, &mut Vec::new());
        let ran = cmd.0.lock().unwrap();
        let quick = Some(Duration::from_secs(3));
        assert_eq!(ran.len(), 3, "{ran:?}");
        assert!(ran.iter().all(|(_, limit)| *limit == quick), "{ran:?}");
        assert!(ran[2].0.starts_with("pkill"), "{ran:?}");
    }

    #[cfg(unix)]
    #[test]
    fn an_already_existing_socket_is_a_failed_start_with_and_without_a_terminal() {
        let said = "ControlSocket x already exists, disabling multiplexing\r\n";
        let t = SshTarget {
            control_path: PathBuf::from("/nonexistent/hdir/cm-%C"),
            ..target()
        };
        let sock = Some(PathBuf::from("/nonexistent/hdir/cm-0a"));
        for batch in [false, true] {
            // (a lock cannot be had there: only the refusal is acted on)
            let dir = tempfile::Builder::new().tempdir_in("/tmp").unwrap();
            let held = SshTarget {
                control_path: dir.path().join("cm-%C"),
                ..target()
            };
            for (t, sock, locked) in [
                (&held, Some(dir.path().join("cm-0a")), true),
                (&t, sock.clone(), false),
            ] {
                let f = master_fake(sock, said);
                let got = if batch {
                    start_master_without_a_terminal(&*f, t, None, &AtomicBool::new(false))
                        .map_err(|e| e.why)
                } else {
                    start_master(&*f, t)
                };
                if locked {
                    assert!(got.is_err(), "batch {batch}: {got:?}");
                } else {
                    assert!(matches!(got, Ok(Sharing::Without(_))), "{got:?}");
                }
                let log = f.log.lock().unwrap();
                assert!(log.iter().any(|a| a[0] == "pkill"), "{log:?}");
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn something_else_at_the_socket_is_a_login_without_sharing() {
        let dir = tempfile::Builder::new().tempdir_in("/tmp").unwrap();
        let t = SshTarget {
            control_path: dir.path().join("cm-%C"),
            ..target()
        };
        let sock = dir.path().join("cm-0a");
        std::fs::write(&sock, "x").unwrap();
        for batch in [false, true] {
            let f = master_fake(Some(sock.clone()), "");
            let got = if batch {
                start_master_without_a_terminal(&*f, &t, None, &AtomicBool::new(false))
                    .map_err(|e| e.why)
            } else {
                start_master(&*f, &t)
            };
            assert!(
                matches!(&got, Ok(Sharing::Without(why)) if why.contains("cm-0a")),
                "batch {batch}: {got:?}"
            );
            let ran = if batch { &f.log } else { &f.interactive };
            let ran = ran.lock().unwrap();
            let login = ran.last().unwrap();
            assert_eq!(login.last().unwrap(), "exit 0", "{login:?}");
            assert!(login.contains(&"ControlPath=none".to_string()), "{login:?}");
            assert!(!login.iter().any(|a| a == "-fN"), "{login:?}");
            assert_eq!(login.contains(&"BatchMode=yes".to_string()), batch);
        }
        assert_eq!(std::fs::read(&sock).unwrap(), b"x");
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_login_without_sharing_says_why_there_is_none() {
        let dir = tempfile::Builder::new().tempdir_in("/tmp").unwrap();
        let t = SshTarget {
            control_path: dir.path().join("cm-%C"),
            ..target()
        };
        let sock = dir.path().join("cm-0a");
        std::fs::write(&sock, "x").unwrap();
        let line = format!("controlpath {}\n", sock.display());
        let f = Fake::new(move |a| {
            if a.iter().any(|x| x == "-G") {
                out(0, &line)
            } else {
                out(255, "")
            }
        });
        let e =
            start_master_without_a_terminal(&*f, &t, None, &AtomicBool::new(false)).unwrap_err();
        assert!(!e.asks);
        let e = e.why;
        let last = in_one_line(&e);
        assert!(last.contains("cm-0a"), "{e}");
        assert!(last.contains("지우") || last.contains("Remove"), "{e}");
    }

    /// Where it shows only after the password, it is said right then.
    #[cfg(unix)]
    #[test]
    fn a_login_that_turns_out_not_to_share_says_so_on_the_terminal() {
        struct Refused;
        impl Cmd for Refused {
            fn run(&self, _: &[OsString]) -> CmdOutput {
                out(255, "")
            }
            fn run_interactive(&self, a: &[OsString]) -> CmdOutput {
                std::fs::write(&a[2], "disabling multiplexing\n").unwrap();
                out(0, "")
            }
        }
        // (no lock can be had there)
        let t = SshTarget {
            control_path: PathBuf::from("/nonexistent/hdir/cm-%C"),
            ..target()
        };
        for alone in [true, false] {
            let sock = Some(Some(PathBuf::from("/nonexistent/hdir/cm-0a")));
            let mut said = Vec::new();
            let got = crate::i18n::with_lang(crate::i18n::Lang::En, || {
                start_master_at(&Refused, &t, sock, alone, &mut said)
            });
            assert!(matches!(got, Ok(Sharing::Without(_))), "{got:?}");
            let said = String::from_utf8(said).unwrap();
            assert_eq!(said.contains("key auth"), alone, "{said}");
            assert_eq!(said.contains("cm-0a"), alone, "{said}");
        }
    }

    /// The password is asked for after it was said what it will not do.
    #[cfg(unix)]
    #[test]
    fn a_login_without_sharing_is_announced_before_the_prompt() {
        use std::sync::Mutex;
        struct Said(Arc<Mutex<Vec<u8>>>);
        impl std::io::Write for Said {
            fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(b);
                Ok(b.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        struct Prompt(Arc<Mutex<Vec<u8>>>, Mutex<Vec<String>>);
        impl Cmd for Prompt {
            fn run(&self, a: &[OsString]) -> CmdOutput {
                let line = format!("controlpath {}\n", self.1.lock().unwrap()[0]);
                match strs(a)[1].as_str() {
                    "-G" => out(0, &line),
                    _ => out(255, ""),
                }
            }
            fn run_interactive(&self, _: &[OsString]) -> CmdOutput {
                let so_far = String::from_utf8(self.0.lock().unwrap().clone()).unwrap();
                self.1.lock().unwrap().push(so_far);
                out(0, "")
            }
        }
        let dir = tempfile::Builder::new().tempdir_in("/tmp").unwrap();
        let t = SshTarget {
            control_path: dir.path().join("cm-%C"),
            ..target()
        };
        let sock = dir.path().join("cm-0a");
        std::fs::write(&sock, "x").unwrap();
        for alone in [true, false] {
            let said = Arc::new(Mutex::new(Vec::new()));
            let cmd = Prompt(said.clone(), Mutex::new(vec![sock.display().to_string()]));
            crate::i18n::with_lang(crate::i18n::Lang::En, || {
                start_master_at(&cmd, &t, None, alone, &mut Said(said.clone()))
            })
            .unwrap();
            let prompts = cmd.1.lock().unwrap()[1..].to_vec();
            if alone {
                let [before] = prompts.as_slice() else {
                    panic!("{prompts:?}");
                };
                assert!(before.contains("without sharing"), "{before}");
                assert!(before.contains("key auth"), "{before}");
                assert!(before.contains("cm-0a"), "{before}");
            } else {
                assert!(prompts.is_empty(), "{prompts:?}");
                let said = String::from_utf8(said.lock().unwrap().clone()).unwrap();
                assert!(!said.contains("without sharing"), "{said}");
            }
        }
    }

    #[test]
    fn start_path_cmd_quotes_and_expands_home() {
        let s = |p: &str| String::from_utf8(start_path_cmd(p)).unwrap();
        let tail = r#" && printf '%s\0' "$PWD""#;
        assert_eq!(s(""), format!("cd -- .{tail}"));
        assert_eq!(s("."), format!("cd -- .{tail}"));
        assert_eq!(
            s("/var/it's here"),
            format!("cd -- '/var/it'\\''s here'{tail}")
        );
        assert_eq!(s("~"), format!("cd -- \"$HOME\"{tail}"));
        assert_eq!(s("~/my dir"), format!("cd -- \"$HOME\"'/my dir'{tail}"));
    }

    #[test]
    fn cd_cmd_resolves_relative_to_the_cwd_and_prints_the_new_pwd() {
        let s = |cwd: &str, t: &str| String::from_utf8(cd_cmd(cwd.as_bytes(), t)).unwrap();
        let tail = r#" && printf '%s\0' "$PWD""#;
        assert_eq!(
            s("/srv/it's", "sub dir"),
            format!("cd -- '/srv/it'\\''s' && cd -- './sub dir'{tail}")
        );
        // home does not depend on the current folder, which may be gone
        assert_eq!(s("/x", "~"), format!("cd -- \"$HOME\"{tail}"));
        assert_eq!(s("/x", "~/a b"), format!("cd -- \"$HOME\"'/a b'{tail}"));
        assert_eq!(s("/x", "-v"), format!("cd -- '/x' && cd -- './-v'{tail}"));
    }

    /// Run the command on this machine's `sh`, in `cwd` as the remote login
    /// folder, and split what it printed at the NULs.
    #[cfg(unix)]
    fn sh_goto(home: &std::path::Path, cwd: &std::path::Path, target: &str) -> Option<Vec<String>> {
        use std::os::unix::ffi::OsStrExt;
        let cmd = goto_cmd(cwd.as_os_str().as_bytes(), target);
        let out = std::process::Command::new("sh")
            .arg("-c")
            .arg(std::ffi::OsStr::from_bytes(&cmd))
            .env("HOME", home)
            .output()
            .unwrap();
        if !out.status.success() {
            return None;
        }
        let mut f: Vec<String> = out
            .stdout
            .split(|&b| b == 0)
            .map(|p| String::from_utf8_lossy(p).into_owned())
            .collect();
        assert_eq!(f.pop().as_deref(), Some(""), "NUL-terminated");
        Some(f)
    }

    #[cfg(unix)]
    #[test]
    fn goto_cmd_run_by_sh_names_the_folder_and_the_file() {
        let d = tempfile::tempdir().unwrap();
        let h = std::fs::canonicalize(d.path()).unwrap();
        std::fs::create_dir_all(h.join("sub dir")).unwrap();
        for n in ["it's \"q\" 한글.txt", "-dash", ".hid", "plain"] {
            std::fs::write(h.join("sub dir").join(n), "x").unwrap();
        }
        std::os::unix::fs::symlink(h.join("gone"), h.join("sub dir/dangling")).unwrap();
        let dir = h.join("sub dir").to_string_lossy().into_owned();
        let want = |k: &str, n: &str| Some(vec![k.to_string(), dir.clone(), n.to_string()]);
        // absolute, relative to cwd and under the home
        for n in ["it's \"q\" 한글.txt", "-dash", ".hid", "plain"] {
            assert_eq!(sh_goto(&h, &h, &format!("{dir}/{n}")), want("f", n), "{n}");
            assert_eq!(
                sh_goto(&h, &h, &format!("sub dir/{n}")),
                want("f", n),
                "{n}"
            );
            assert_eq!(
                sh_goto(&h, &h, &format!("~/sub dir/{n}")),
                want("f", n),
                "{n}"
            );
        }
        assert_eq!(sh_goto(&h, &h, "sub dir/dangling"), want("f", "dangling"));
        // a missing name in a folder that is there; trailing slashes go
        assert_eq!(sh_goto(&h, &h, "sub dir/nope"), want("m", "nope"));
        assert_eq!(sh_goto(&h, &h, "sub dir/plain//"), want("f", "plain"));
        // a name in the cwd, and one at the root
        assert_eq!(sh_goto(&h, &h.join("sub dir"), "plain"), want("f", "plain"));
        assert_eq!(
            sh_goto(&h, &h, "/etc"),
            Some(vec!["f".into(), "/".into(), "etc".into()])
        );
        // no folder above it: no answer
        assert_eq!(sh_goto(&h, &h, "no/such/file"), None);
        assert_eq!(sh_goto(&h, &h, "~/no/such/file"), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_cdpath_on_the_server_cannot_redirect_cd_or_goto() {
        use std::os::unix::ffi::OsStrExt;
        let d = tempfile::tempdir().unwrap();
        let h = std::fs::canonicalize(d.path()).unwrap();
        let (cwd, decoy) = (h.join("cwd"), h.join("decoy"));
        for base in [&cwd, &decoy] {
            std::fs::create_dir_all(base.join("sub")).unwrap();
            std::fs::write(base.join("sub/f.txt"), "x").unwrap();
        }
        let run = |cmd: Vec<u8>| -> String {
            let out = std::process::Command::new("sh")
                .arg("-c")
                .arg(std::ffi::OsStr::from_bytes(&cmd))
                .env("CDPATH", &decoy)
                .env("HOME", &h)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8_lossy(&out.stdout).replace('\0', "|")
        };
        let cwd_b = cwd.as_os_str().as_bytes();
        let sub = cwd.join("sub").to_string_lossy().into_owned();
        assert_eq!(run(cd_cmd(cwd_b, "sub")), format!("{sub}|"));
        assert_eq!(run(cd_cmd(cwd_b, "sub/../sub")), format!("{sub}|"));
        assert_eq!(run(goto_cmd(cwd_b, "sub/f.txt")), format!("f|{sub}|f.txt|"));
        assert_eq!(run(goto_cmd(cwd_b, "sub/nope")), format!("m|{sub}|nope|"));
        // a name in the cwd itself
        assert_eq!(
            run(goto_cmd(cwd.join("sub").as_os_str().as_bytes(), "f.txt")),
            format!("f|{sub}|f.txt|")
        );
    }

    #[cfg(unix)]
    #[test]
    fn goto_cmd_does_not_need_the_cwd_for_home() {
        let d = tempfile::tempdir().unwrap();
        let h = std::fs::canonicalize(d.path()).unwrap();
        std::fs::write(h.join("f"), "x").unwrap();
        let gone = h.join("deleted");
        assert_eq!(
            sh_goto(&h, &gone, "~/f"),
            Some(vec![
                "f".into(),
                h.to_string_lossy().into_owned(),
                "f".into()
            ])
        );
        assert_eq!(
            sh_goto(&h, &gone, "f"),
            None,
            "a relative path needs the cwd"
        );
    }

    fn establish_fake(ssh_v: &'static str, uname: &'static str, pwd: &'static [u8]) -> Arc<Fake> {
        Fake::new(move |a| {
            if a == ["ssh", "-V"] {
                return CmdOutput {
                    code: Some(0),
                    stdout: Vec::new(),
                    stderr: ssh_v.as_bytes().to_vec(),
                };
            }
            match remote_cmd_of(a) {
                Some("uname -s") => out(0, uname),
                Some(c) if c.contains("$PWD") => CmdOutput {
                    code: Some(0),
                    stdout: pwd.to_vec(),
                    stderr: Vec::new(),
                },
                _ => out(0, ""),
            }
        })
    }

    #[test]
    fn establish_detects_os_scp_mode_and_start_dir() {
        let f = establish_fake("OpenSSH_8.4p1, OpenSSL\n", "Linux\n", b"/home/choi\0");
        let cmd: Arc<dyn Cmd> = f.clone();
        let e = establish(&cmd, "web", target(), None).unwrap();
        assert_eq!(e.session.os, RemoteOs::Linux);
        assert_eq!(e.session.scp_mode, ScpMode::Legacy);
        assert_eq!(e.start, PathBuf::from("/home/choi"));
        assert!(e.session.is_alive());
        assert_eq!(e.session.name, "web");
        let log = f.log.lock().unwrap();
        assert_eq!(log[0], strs(&exec_argv(&target(), b"uname -s")));
    }

    #[test]
    fn establish_start_dir_keeps_newlines() {
        let f = establish_fake("OpenSSH_9.6p1\n", "Linux\n", b"/srv/a\nb \xed\x95\x9c\0");
        let cmd: Arc<dyn Cmd> = f;
        let e = establish(&cmd, "web", target(), None).unwrap();
        assert_eq!(e.start, PathBuf::from("/srv/a\nb 한"));
    }

    #[cfg(unix)]
    #[test]
    fn establish_start_dir_keeps_non_utf8_bytes() {
        use std::os::unix::ffi::OsStrExt;
        let f = establish_fake("OpenSSH_9.6p1\n", "Linux\n", b"/srv/\xff\xfe\0trailing");
        let cmd: Arc<dyn Cmd> = f;
        let e = establish(&cmd, "web", target(), None).unwrap();
        assert_eq!(e.start.as_os_str().as_bytes(), b"/srv/\xff\xfe");
    }

    #[test]
    fn establish_rejects_unterminated_or_empty_start_dir() {
        for pwd in [&b"/no/nul"[..], b"\0", b""] {
            let f = establish_fake("OpenSSH_9.6p1\n", "Linux\n", pwd);
            let cmd: Arc<dyn Cmd> = f;
            assert!(establish(&cmd, "web", target(), None).is_err(), "{pwd:?}");
        }
    }

    #[test]
    fn establish_darwin_is_bsd_and_sftp() {
        let f = establish_fake("OpenSSH_9.6p1\n", "Darwin\n", b"/Users/x\0");
        let cmd: Arc<dyn Cmd> = f;
        let e = establish(&cmd, "mac", target(), Some("~/src")).unwrap();
        assert_eq!(e.session.os, RemoteOs::Bsd);
        assert!(e.session.mac(|| panic!("it is known")));
        assert_eq!(e.session.system_name(), "Darwin");
        assert_eq!(e.session.scp_mode, ScpMode::Sftp);
    }

    #[test]
    fn establish_fails_when_ssh_cannot_connect() {
        let f = Fake::new(|a| {
            if a == ["ssh", "-V"] {
                return out(0, "");
            }
            CmdOutput {
                code: Some(255),
                stdout: Vec::new(),
                stderr: b"Permission denied (publickey).\n".to_vec(),
            }
        });
        let cmd: Arc<dyn Cmd> = f;
        let err = establish(&cmd, "web", target(), None).unwrap_err();
        assert!(err.contains("Permission denied"), "{err}");
    }

    #[test]
    fn establish_fails_when_start_dir_is_missing() {
        let f = Fake::new(|a| match remote_cmd_of(a) {
            Some("uname -s") => out(0, "Linux\n"),
            Some(_) => CmdOutput {
                code: Some(1),
                stdout: Vec::new(),
                stderr: b"sh: cd: /nope: No such file or directory\n".to_vec(),
            },
            None => out(0, ""),
        });
        let cmd: Arc<dyn Cmd> = f;
        let err = establish(&cmd, "web", target(), Some("/nope")).unwrap_err();
        assert!(err.contains("No such file"), "{err}");
    }

    // ---- exec / disconnect / reconnect ----

    #[test]
    fn exit_255_marks_session_dead_and_blocks_further_commands() {
        let f = Fake::new(|_| out(255, ""));
        let s = session_with(f.clone(), RemoteOs::Linux);
        assert_eq!(s.exec(b"true").unwrap_err(), SessionError::Disconnected);
        assert!(!s.is_alive());
        let before = f.calls();
        assert_eq!(s.exec(b"true").unwrap_err(), SessionError::Disconnected);
        assert_eq!(f.calls(), before, "dead sessions do not spawn ssh");
        assert_eq!(SessionError::Disconnected.message(), disconnected_msg());
    }

    #[test]
    fn other_exit_codes_do_not_kill_the_session() {
        let f = Fake::new(|_| out(1, ""));
        let s = session_with(f, RemoteOs::Linux);
        assert_eq!(s.exec(b"false").unwrap().code, Some(1));
        assert!(s.is_alive());
    }

    #[test]
    fn revive_checks_master_and_flips_alive() {
        let up = Arc::new(AtomicBool::new(false));
        let up2 = Arc::clone(&up);
        let f = Fake::new(move |_| out(if up2.load(Ordering::SeqCst) { 0 } else { 255 }, ""));
        let s = session_with(f, RemoteOs::Linux);
        s.set_alive(false);
        assert!(!s.revive());
        assert!(!s.is_alive());
        up.store(true, Ordering::SeqCst);
        assert!(s.revive());
        assert!(s.is_alive());
    }

    // ---- listing (HDIR-37) ----

    fn linux_rec(kind: &str, size: u64, name: &str) -> String {
        format!("{kind}\t{size}\t1700000000.0\t644\t\t{name}\0")
    }

    #[test]
    fn list_parses_sorts_and_adds_parent() {
        let body = format!(
            "{}{}{}",
            linux_rec("f", 5, "b.txt"),
            linux_rec("d", 4096, "zdir"),
            linux_rec("f", 1, "한글 a.txt")
        );
        let f = Fake::new(move |_| out(0, &body));
        let s = session_with(f.clone(), RemoteOs::Linux);
        let Listed {
            entries, skipped, ..
        } = s.list(Path::new("/srv/it's"), false).unwrap();
        let names: Vec<_> = entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["..", "zdir", "b.txt", "한글 a.txt"]);
        assert_eq!(skipped, 0);
        let log = f.log.lock().unwrap();
        let cmd = remote_cmd_of(&log[0]).unwrap();
        assert!(cmd.starts_with("cd -- '/srv/it'\\''s' && find"), "{cmd}");
    }

    #[test]
    fn list_root_has_no_parent_entry() {
        let f = Fake::new(|_| out(0, ""));
        let s = session_with(f, RemoteOs::Linux);
        let entries = s.list(Path::new("/"), false).unwrap().entries;
        assert!(entries.is_empty());
    }

    #[test]
    fn list_counts_malformed_records_and_partial_failures() {
        let body = format!("{}garbage\0", linux_rec("f", 5, "ok"));
        let f = Fake::new(move |_| out(1, &body)); // find: some dirs unreadable
        let s = session_with(f, RemoteOs::Linux);
        let Listed {
            entries, skipped, ..
        } = s.list(Path::new("/x"), false).unwrap();
        assert_eq!(entries.len(), 2); // .. + ok
        assert_eq!(skipped, 2); // garbage + exit status 1
    }

    #[test]
    fn list_error_carries_stderr_first_line() {
        let f = Fake::new(|_| CmdOutput {
            code: Some(1),
            stdout: Vec::new(),
            stderr: b"sh: 1: cd: can't cd to /nope\nmore\n".to_vec(),
        });
        let s = session_with(f, RemoteOs::Linux);
        let err = s.list(Path::new("/nope"), false).unwrap_err();
        assert!(
            err.contains("can't cd to /nope") && !err.contains("more"),
            "{err}"
        );
    }

    #[test]
    fn a_folder_a_mac_keeps_from_ssh_says_how_to_open_it() {
        let refused = |os: RemoteOs, why: &'static str| {
            let f = Fake::new(move |_| CmdOutput {
                code: Some(1),
                stdout: Vec::new(),
                stderr: why.into(),
            });
            let s = session_with(f, os);
            s.list(Path::new("/Users/me/Documents"), false).unwrap_err()
        };
        let not_permitted = "ls: .: Operation not permitted\n";
        let after_another = "sh: warning: setlocale\nls: .: Operation not permitted\n";
        let said = refused(RemoteOs::Bsd, after_another);
        assert!(said.starts_with("권한 없음"), "{said}");
        let said = refused(RemoteOs::Bsd, not_permitted);
        assert!(said.starts_with("권한 없음"), "{said}");
        assert!(said.contains("원격 로그인"), "{said}");
        let plain = refused(RemoteOs::Bsd, "ls: .: Permission denied\n");
        assert_eq!(plain, "ls: .: Permission denied");
        let linux = refused(RemoteOs::Linux, not_permitted);
        assert_eq!(linux, "ls: .: Operation not permitted");
    }

    #[test]
    fn list_on_disconnect_reports_reconnect_hint() {
        let f = Fake::new(|_| out(255, ""));
        let s = session_with(f, RemoteOs::Linux);
        assert_eq!(
            s.list(Path::new("/x"), false).unwrap_err(),
            disconnected_msg()
        );
        assert!(!s.is_alive());
    }

    #[test]
    fn ssh_vfs_lists_and_titles_with_server_name() {
        let f = Fake::new(|_| out(0, ""));
        let s = session_with(f, RemoteOs::Linux);
        let vfs = SshVfs { session: s };
        assert_eq!(vfs.display_path(Path::new("/var/log")), "web:/var/log");
        assert!(vfs.list(Path::new("/var"), false).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn private_dir_refusal_in_english() {
        let d = tempfile::tempdir().unwrap();
        let link = d.path().join("link");
        std::os::unix::fs::symlink(d.path(), &link).unwrap();
        let e = crate::i18n::with_lang(crate::i18n::Lang::En, || {
            close_dir(&link).unwrap_err().to_string()
        });
        assert!(e.contains("not a real directory"), "{e}");
        assert!(e.contains("Remove this folder"), "{e}");
        let ko = close_dir(&link).unwrap_err().to_string();
        assert!(ko.contains("실제 디렉터리가 아님"), "{ko}");
    }

    #[test]
    fn spawn_error_texts_in_english() {
        crate::i18n::with_lang(crate::i18n::Lang::En, || {
            let out = spawn_failed(&crate::tr!("임시 파일: {}", "temp file: {}", "x"));
            assert_eq!(String::from_utf8_lossy(&out.stderr), "temp file: x");
            assert_eq!(
                first_line(b"", &crate::tr!("종료 코드 {}", "exit code {}", 3)),
                "exit code 3"
            );
            assert_eq!(disconnected_msg(), "Disconnected · Enter to reconnect");
        });
    }

    // ---- long-lived children

    #[test]
    fn follow_stream_refuses_a_dead_session_and_passes_the_argv_of_exec() {
        struct Streamy(Mutex<Vec<Vec<String>>>);
        impl Cmd for Streamy {
            fn run(&self, _: &[OsString]) -> CmdOutput {
                CmdOutput::default()
            }
            fn run_interactive(&self, _: &[OsString]) -> CmdOutput {
                CmdOutput::default()
            }
            fn spawn_stream(&self, argv: &[OsString]) -> Result<Stream, String> {
                self.0.lock().unwrap().push(strs(argv));
                Err("no ssh here".into())
            }
        }
        let cmd = Arc::new(Streamy(Mutex::new(Vec::new())));
        let s = RemoteSession::new(
            "prod".into(),
            target(),
            RemoteOs::Linux,
            ScpMode::Sftp,
            Arc::clone(&cmd) as Arc<dyn Cmd>,
        );
        let err = s.follow_stream(b"sh -c 'x'").err().unwrap();
        assert_eq!(err, SessionError::Spawn("no ssh here".into()));
        assert_eq!(
            cmd.0.lock().unwrap()[0],
            strs(&exec_argv(&target(), b"sh -c 'x'"))
        );
        s.set_alive(false);
        let n = cmd.0.lock().unwrap().len();
        assert_eq!(
            s.follow_stream(b"x").err().unwrap(),
            SessionError::Disconnected
        );
        assert_eq!(cmd.0.lock().unwrap().len(), n, "nothing was started");
    }

    #[test]
    fn the_default_cmd_cannot_stream() {
        let f = Fake::new(|_| out(0, ""));
        assert!(f.spawn_stream(&[OsString::from("x")]).is_err());
    }

    #[test]
    fn a_real_long_lived_child_gives_its_output_and_is_killed_without_waiting() {
        let argv: Vec<OsString> = if cfg!(windows) {
            ["ping", "-n", "30", "127.0.0.1"]
                .map(OsString::from)
                .to_vec()
        } else {
            ["sh", "-c", "echo hi; exec cat"]
                .map(OsString::from)
                .to_vec()
        };
        let mut stream = SystemCmd.spawn_stream(&argv).unwrap();
        let mut first = [0u8; 1];
        stream.stdout.read_exact(&mut first).unwrap();
        let start = Instant::now();
        let limit = Duration::from_millis(30);
        assert_eq!(stream.handle.wait_for(limit), None, "it runs");
        assert!(start.elapsed() >= limit);
        stream.handle.kill();
        stream.handle.kill(); // twice is fine
        let mut rest = Vec::new();
        stream.stdout.read_to_end(&mut rest).unwrap(); // EOF: it is dead
        // a signal leaves no exit code on unix
        assert_eq!(stream.handle.wait().is_none(), cfg!(unix));
    }

    /// More than a pipe holds, for a program that reads nothing.
    #[test]
    fn a_child_is_killed_while_its_input_is_being_written() {
        let argv: Vec<OsString> = if cfg!(windows) {
            ["ping", "-n", "60", "127.0.0.1"]
                .map(OsString::from)
                .to_vec()
        } else {
            ["sleep", "60"].map(OsString::from).to_vec()
        };
        let stream = SystemCmd.spawn_stream(&argv).unwrap();
        let handle = Arc::clone(&stream.handle);
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || tx.send(handle.feed(&vec![b'x'; 1 << 20])));
        let short = Duration::from_millis(100);
        assert!(rx.recv_timeout(short).is_err(), "nobody reads it");
        let (handle, (killed, done)) = (Arc::clone(&stream.handle), std::sync::mpsc::channel());
        std::thread::spawn(move || {
            handle.kill();
            let _ = killed.send(());
        });
        let long = Duration::from_secs(20);
        done.recv_timeout(long).expect("kill waits for the writer");
        assert!(rx.recv_timeout(long).expect("still writing").is_err());
    }

    #[test]
    fn a_child_that_ends_by_itself_gives_its_exit_code() {
        let argv: Vec<OsString> = if cfg!(windows) {
            ["cmd", "/c", "exit 7"].map(OsString::from).to_vec()
        } else {
            ["sh", "-c", "exit 7"].map(OsString::from).to_vec()
        };
        let mut stream = SystemCmd.spawn_stream(&argv).unwrap();
        let mut rest = Vec::new();
        stream.stdout.read_to_end(&mut rest).unwrap();
        assert_eq!(stream.handle.wait(), Some(7));
        assert_eq!(stream.handle.wait(), Some(7), "still known");
        assert_eq!(stream.handle.wait_for(Duration::ZERO), Some(Some(7)));
        stream.handle.kill(); // long over: nothing is signalled
        assert!(
            SystemCmd
                .spawn_stream(&[OsString::from("hdir-no-such-program-xyz")])
                .is_err()
        );
    }

    #[test]
    fn a_failed_login_says_what_ssh_said_last() {
        let said = |code, stderr: &str| {
            let stderr = stderr.as_bytes().to_vec();
            let f = Fake::new(move |_| CmdOutput {
                code,
                stderr: stderr.clone(),
                ..CmdOutput::default()
            });
            start_master(&*f, &target()).unwrap_err()
        };
        let head = "ssh 연결 실패 (종료 코드 255)";
        assert_eq!(said(Some(255), "\r\n \n"), head);
        let denied = "choi@example.com: Permission denied (publickey,password).";
        assert_eq!(
            said(
                Some(255),
                &format!("Permission denied, please try again.\r\n{denied}\r\n")
            ),
            format!("{head}\nPermission denied, please try again.\n{denied}")
        );
        // the end of it, without colours and what was said twice
        let long: String = (0..30).map(|n| format!("줄 {n}\n")).collect();
        let last = said(Some(255), &format!("{long}\x1b[31m끝\x1b[0m\n끝\n"));
        assert_eq!(
            last,
            format!("{head}\n줄 25\n줄 26\n줄 27\n줄 28\n줄 29\n끝")
        );
        assert!(said(Some(255), &"가".repeat(5000)).chars().count() < 400);
        // broken off at the prompt after a wrong password
        assert_eq!(said(Some(130), denied), cancelled_msg());
        assert_eq!(said(Some(0xC000_013A_u32 as i32), denied), cancelled_msg());
        assert_eq!(in_one_line(&said(Some(255), denied)), denied);
        assert_eq!(in_one_line(&said(Some(255), "")), head);
    }

    #[test]
    fn what_ssh_logs_is_taken_along_and_leaves_no_file() {
        let path = std::cell::RefCell::new(PathBuf::new());
        let long = "x".repeat(100_000);
        let mut echo = Vec::new();
        let mut run = |code, said: &str| {
            let argv = ["ssh", "-fN", "h"].map(OsString::from);
            let fake = |argv: &[OsString]| {
                let a = strs(argv);
                assert_eq!((&*a[0], &*a[1]), ("ssh", "-E"));
                assert_eq!(a[3..], ["-fN", "h"]);
                let log = PathBuf::from(&argv[2]);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let mode = log.metadata().unwrap().permissions().mode();
                    assert_eq!(mode & 0o777, 0o600);
                }
                std::fs::write(&log, said).unwrap();
                *path.borrow_mut() = log;
                CmdOutput {
                    code,
                    ..CmdOutput::default()
                }
            };
            logged(&argv, &fake, &mut echo)
        };
        let out = run(Some(255), "이유\n");
        assert_eq!((out.code, &*out.stderr), (Some(255), "이유\n".as_bytes()));
        assert!(!path.borrow().exists());
        // ended by a signal: that is all there is to say
        assert_eq!(run(None, "no\n"), CmdOutput::default());
        // the end of a long one
        let out = run(Some(0), &format!("{long}끝"));
        assert_eq!(out.stderr.len() as u64, LOG_MAX);
        assert!(out.stderr.ends_with("x끝".as_bytes()));
        assert!(!path.borrow().exists());
        assert!(echo.starts_with("이유\nno\nxx".as_bytes()));
    }

    /// The real ssh, at a port of this computer where nobody listens. Its log
    /// is held, in a temp folder that is open to all.
    #[test]
    fn the_real_ssh_says_why_it_could_not_connect() {
        let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = free.local_addr().unwrap().port().to_string();
        drop(free);
        let argv = [
            "ssh",
            "-F",
            "none",
            "-o",
            "BatchMode=yes",
            "-o",
            "ConnectTimeout=10",
            "-p",
            &port,
            "--",
            "127.0.0.1",
            "exit 0",
        ]
        .map(OsString::from);
        let says_why = |out: CmdOutput| {
            assert_eq!(out.code, Some(255));
            let why = last_words(&out.stderr).join("\n");
            // (ssh.exe does not say where)
            assert!(why.contains("Connection refused"), "{why:?}");
        };
        says_why(SystemCmd.run_logged(&argv));
        #[cfg(windows)]
        {
            let (_t, temp) = crate::temp_copy::tests::open_temp();
            let run = |argv: &[OsString]| {
                crate::temp_copy::tests::assert_closed(Path::new(&argv[2]));
                SystemCmd.run_interactive(argv)
            };
            says_why(logged_in(&temp, &argv, &run, &mut Vec::new()));
            assert_eq!(temp.read_dir().unwrap().count(), 1, "the probe");
        }
    }

    #[test]
    fn a_master_ended_by_a_signal_was_broken_off() {
        let f = Fake::new(|_| CmdOutput::default());
        assert_eq!(
            start_master(&*f, &target()),
            Err(cancelled_msg().to_string())
        );
        // ssh that caught the Ctrl+C itself
        let f = Fake::new(|_| out(130, ""));
        assert_eq!(
            start_master(&*f, &target()),
            Err(cancelled_msg().to_string())
        );
    }
}
