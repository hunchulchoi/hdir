//! The program in the panel, in its own pseudo terminal.
//!
//! The caller never reads or writes it: a thread reads into the [`Screen`]
//! and another writes what is queued, since writing blocks for as long as a
//! program does not read.

use std::collections::VecDeque;
use std::ffi::{OsStr, OsString};
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::Context as _;
use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};

use super::jobs::Job;
use super::screen::{Screen, clamp_size};

/// The most bytes waiting to be written.
pub const MAX_QUEUED: usize = 1 << 20;
/// The most bytes of answers to a program's questions among them, apart from
/// the keys: neither takes the other's room.
const MAX_ANSWERS: usize = 64 * 1024;
const READ_SIZE: usize = 64 * 1024;
/// How long after it was told to end what is left is killed.
const GRACE: Duration = Duration::from_millis(500);

/// Variables of the terminal hdir runs in, which the shell is not in: its
/// settings would use what is not there. A final `*` stands for the rest.
pub const OUTER_ENV: [&str; 15] = [
    "ITERM_*",
    "TERM_SESSION_ID",
    "KITTY_*",
    "WEZTERM_*",
    "GHOSTTY_*",
    "ALACRITTY_*",
    "TERM_PROGRAM_VERSION",
    "LC_TERMINAL*",
    "VTE_VERSION",
    "WT_SESSION",
    "TMUX",
    "TMUX_PANE",
    "STY",
    // exported ones would win over the size of the panel
    "LINES",
    "COLUMNS",
];

pub fn is_outer_env(name: &OsStr) -> bool {
    let Some(name) = name.to_str() else {
        return false;
    };
    OUTER_ENV.iter().any(|p| match p.strip_suffix('*') {
        Some(start) => name.starts_with(start),
        None => name == *p,
    })
}

/// For [`spawn`]: the variables to set, and which of `names` (those hdir
/// has) to remove.
pub fn shell_env(
    names: impl IntoIterator<Item = OsString>,
    truecolor: bool,
) -> (Vec<(OsString, OsString)>, Vec<OsString>) {
    let mut set = vec![
        ("TERM", "xterm-256color"),
        ("TERM_PROGRAM", "hdir"),
        (crate::subshell::ENV, "1"),
    ];
    let mut remove: Vec<OsString> = names.into_iter().filter(|n| is_outer_env(n)).collect();
    if truecolor {
        set.push(("COLORTERM", "truecolor"));
    } else {
        // an inherited one would claim colours the outer terminal lacks
        remove.push("COLORTERM".into());
    }
    let set = set.into_iter().map(|(k, v)| (k.into(), v.into())).collect();
    (set, remove)
}

/// What to give `kill`: the foreground group (negative) and the shell. The
/// most dangerous thing here to get wrong: 0 and -1 mean many processes, 1 is
/// init, `own_group` is hdir itself, and once the shell is `reaped` its
/// number may be another process's.
pub fn signal_targets(
    shell: Option<i32>,
    foreground: Option<i32>,
    own_group: i32,
    reaped: bool,
) -> Vec<i32> {
    let safe = |n: &i32| *n > 1 && *n != own_group;
    let mut targets = Vec::new();
    if let Some(group) = foreground.filter(safe)
        && !(reaped && Some(group) == shell)
    {
        targets.push(-group);
    }
    if let Some(shell) = shell.filter(safe)
        && !reaped
    {
        targets.push(shell);
    }
    targets
}

/// What stands in front on the shell's terminal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Front {
    /// The shell itself, at its prompt.
    Shell,
    Program,
    /// It was not asked yet, or cannot be.
    Unknown,
}

/// What the app needs of the shell; tests of the app give it a fake.
pub trait Pty: Send {
    /// Queues bytes for the program, without waiting. `false`: the queue is
    /// full or the shell is being ended, and none of them was taken.
    fn send(&mut self, bytes: &[u8]) -> bool;
    fn resize(&mut self, rows: u16, cols: u16);
    fn screen(&self) -> Arc<Mutex<Screen>>;
    /// Whether output arrived since the last call.
    fn take_changed(&mut self) -> bool;
    /// What stands in front. On Windows: whether something the shell started
    /// runs in its terminal.
    fn front(&self) -> Front;
    /// What it has in the background, as far as that is known. (On Windows
    /// [`Pty::front`] counts it.)
    fn jobs(&self) -> Vec<Job> {
        Vec::new()
    }
    /// The user wants something that depends on [`Pty::front`] or
    /// [`Pty::folder`]: where that is unknown it is asked now.
    fn look(&mut self) {}
    /// Which shell it is, where only the shell itself could tell.
    fn program(&self) -> Option<&OsStr> {
        None
    }
    /// The folder the shell itself is in now, where the system tells.
    fn folder(&self) -> Option<PathBuf>;
    /// After the end: what the shell wrote last is on the screen. What goes on
    /// behind it, and may write more, is not waited for.
    fn drained(&self) -> bool {
        true
    }
    /// The exit code, once the shell has ended. Does not wait.
    /// `u32::MAX`: a signal ended it.
    fn ended(&mut self) -> Option<u32>;
    /// Hangs up, and kills after a moment what is still there. Returns at
    /// once.
    fn end(&mut self);
    /// Waits until [`Pty::end`] has done its work: half a second if something
    /// ignores the hangup, a second if even the kill has to wait. For
    /// quitting, where the process would leave before the kill.
    fn finish(&mut self);
}

/// Locks, also after another thread panicked while holding it.
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What waits to be written.
#[derive(Default)]
struct Waiting {
    /// Each with whether it is an answer.
    chunks: VecDeque<(Vec<u8>, bool)>,
    /// Bytes in `chunks` and in the one being written: of keys, of answers.
    bytes: [usize; 2],
    closed: bool,
}

#[derive(Default)]
struct Queue {
    waiting: Mutex<Waiting>,
    more: Condvar,
}

impl Queue {
    fn push(&self, bytes: &[u8]) -> bool {
        self.add(bytes, false, MAX_QUEUED)
    }

    /// The answer to a program's question.
    fn answer(&self, bytes: &[u8]) -> bool {
        self.add(bytes, true, MAX_ANSWERS)
    }

    /// Only while no more than `most` of its kind waits, `bytes` included.
    fn add(&self, bytes: &[u8], answer: bool, most: usize) -> bool {
        let mut w = lock(&self.waiting);
        let of = usize::from(answer);
        if w.closed || w.bytes[of] + bytes.len() > most {
            return false;
        }
        if !bytes.is_empty() {
            w.bytes[of] += bytes.len();
            w.chunks.push_back((bytes.to_vec(), answer));
            self.more.notify_one();
        }
        true
    }

    /// Nothing more is written.
    fn close(&self) {
        let mut w = lock(&self.waiting);
        w.closed = true;
        w.chunks.clear();
        self.more.notify_one();
    }

    fn write_to(&self, mut out: impl Write) {
        loop {
            let (chunk, answer) = {
                let mut w = lock(&self.waiting);
                loop {
                    if w.closed {
                        return;
                    }
                    if let Some(chunk) = w.chunks.pop_front() {
                        break chunk;
                    }
                    w = self.more.wait(w).unwrap_or_else(PoisonError::into_inner);
                }
            };
            if out.write_all(&chunk).and_then(|()| out.flush()).is_err() {
                self.close();
                return;
            }
            lock(&self.waiting).bytes[usize::from(answer)] -= chunk.len();
        }
    }
}

/// The shell process. Only [`Shell::poll`] reaps it, under the lock that also
/// guards signalling it: its number cannot pass to another process between
/// the look and the signal.
struct Shell {
    child: Box<dyn Child + Send + Sync>,
    code: Option<u32>,
}

impl Shell {
    fn poll(&mut self) -> Option<u32> {
        if self.code.is_none()
            && let Ok(Some(status)) = self.child.try_wait()
        {
            // (portable-pty gives a program that a signal ended the code 1)
            self.code = Some(match status.signal() {
                Some(_) => u32::MAX,
                None => status.exit_code(),
            });
        }
        self.code
    }
}

pub struct LocalPty {
    shell: Arc<Mutex<Shell>>,
    pid: Option<u32>,
    /// Taken when the shell is ended.
    master: Option<Box<dyn MasterPty + Send>>,
    screen: Arc<Mutex<Screen>>,
    changed: Arc<AtomicBool>,
    queue: Arc<Queue>,
    ending: Option<JoinHandle<()>>,
    /// Until nothing has the terminal open any more. That can be long after
    /// the end, or (Windows) never.
    reader: Option<JoinHandle<()>>,
    /// Since when the end is known.
    over: Option<Instant>,
    /// It was started with hangups ignored.
    #[cfg(unix)]
    goes_on: bool,
    /// It says itself where it is (see [`crate::subshell::panel_argv`]).
    #[cfg(windows)]
    tells: bool,
    /// Whether something ran in it, and when that was asked.
    #[cfg(windows)]
    asked: Mutex<Option<(Instant, bool)>>,
}

/// How long the last output is waited for after the end.
const LAST_WORDS: Duration = Duration::from_millis(200);

/// How long an answer about the shell's programs is good for: hdir asks many
/// times a second, and all processes have to be gone through.
#[cfg(windows)]
const ASKED: Duration = Duration::from_millis(200);

/// The program to start: a whole path as it is, a bare name by the absolute
/// folders of `path`. Windows would look in the current folder too, and
/// portable-pty takes a relative folder of the `PATH` for one below the
/// folder the shell starts in: that is any folder the user looks at.
fn program(name: &OsStr, path: Option<&OsStr>) -> Option<OsString> {
    let file = Path::new(name);
    if file.is_absolute() {
        return Some(name.to_os_string());
    }
    if file.file_name() != Some(name) {
        return None;
    }
    #[cfg(windows)]
    let found = crate::gitstat::find_in_path(name.to_str()?, path?, &[".exe", ""]);
    #[cfg(not(windows))]
    let found = std::env::split_paths(path?)
        .filter(|folder| folder.is_absolute())
        .map(|folder| folder.join(name))
        .find(|file| runs(file));
    found.map(Into::into)
}

#[cfg(unix)]
fn runs(file: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    let about = file.metadata();
    about.is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

#[cfg(not(any(unix, windows)))]
fn runs(file: &Path) -> bool {
    file.is_file()
}

/// Starts `argv` in `cwd` on a terminal of `rows` by `cols`, with hdir's
/// environment less `remove` plus `set`. `lines` of earlier output are kept.
pub fn spawn(
    argv: &[OsString],
    cwd: &Path,
    set: &[(OsString, OsString)],
    remove: &[OsString],
    rows: u16,
    cols: u16,
    lines: usize,
) -> anyhow::Result<LocalPty> {
    let screen = Screen::keeping(lines, rows, cols);
    let screen = Arc::new(Mutex::new(screen));
    spawn_on(argv, cwd, set, remove, screen, false)
}

/// Runs `"$@"` so that no hangup reaches it or what it leaves behind.
#[cfg(unix)]
const GOES_ON: &str = "trap '' HUP; exec \"$@\"";

/// [`spawn`] on a terminal that is there already, with what it shows. With
/// `goes_on`, a program that `argv` leaves running (`ssh -f`, `x &`) is not
/// hung up when `argv` itself ends, as in a terminal that stays.
pub fn spawn_on(
    argv: &[OsString],
    cwd: &Path,
    set: &[(OsString, OsString)],
    remove: &[OsString],
    screen: Arc<Mutex<Screen>>,
    goes_on: bool,
) -> anyhow::Result<LocalPty> {
    let failed = || crate::i18n::t("셸을 시작하지 못했습니다", "could not start the shell");
    anyhow::ensure!(!argv.is_empty(), "{}", failed());
    // portable-pty would quietly start it in the home folder instead
    anyhow::ensure!(
        cwd.is_dir(),
        "{}: {}",
        crate::i18n::t("폴더가 없습니다", "no such folder"),
        cwd.display()
    );
    let mut argv = argv.to_vec();
    argv[0] = program(&argv[0], std::env::var_os("PATH").as_deref()).with_context(|| {
        let t = crate::i18n::t("프로그램이 없습니다", "no such program");
        format!("{t}: {}", argv[0].to_string_lossy())
    })?;
    #[cfg(not(unix))]
    let _ = goes_on;
    #[cfg(unix)]
    if goes_on {
        // (the program is known by its whole path here: sh looks up nothing)
        let sh = ["/bin/sh", "-c", GOES_ON, "sh"].map(OsString::from);
        argv.splice(..0, sh);
    }
    #[cfg(windows)]
    super::win::let_ctrl_c_work();
    let (rows, cols) = lock(&screen).size();
    let (rows, cols) = clamp_size(rows, cols);
    let open = || native_pty_system().openpty(size(rows.get(), cols.get()));
    #[cfg(windows)]
    let open = || super::win::with_trusted_libraries(open);
    let pair = open().with_context(failed)?;
    #[cfg(windows)]
    let tells = crate::cmdline::shell_kind(&argv[0]) == crate::cmdline::ShellKind::PowerShell;
    let mut command = CommandBuilder::from_argv(argv);
    for name in remove {
        command.env_remove(name);
    }
    // a shell keeps the path it was given, through links, if this agrees
    #[cfg(unix)]
    command.env("PWD", cwd);
    for (name, value) in set {
        command.env(name, value);
    }
    // hdir's own names another terminal: who signs would ask there
    #[cfg(unix)]
    if let Some(name) = pair.master.tty_name() {
        command.env("GPG_TTY", name);
    }
    command.cwd(cwd);

    // everything that can fail goes before the program starts
    let reader = pair.master.try_clone_reader().with_context(failed)?;
    let writer = writer(pair.master.as_ref()).with_context(failed)?;
    let child = pair.slave.spawn_command(command).with_context(failed)?;
    drop(pair.slave);

    let mut pty = LocalPty {
        pid: child.process_id(),
        shell: Arc::new(Mutex::new(Shell { child, code: None })),
        master: Some(pair.master),
        screen,
        changed: Arc::new(AtomicBool::new(false)),
        queue: Arc::new(Queue::default()),
        ending: None,
        reader: None,
        over: None,
        #[cfg(unix)]
        goes_on,
        #[cfg(windows)]
        tells,
        #[cfg(windows)]
        asked: Mutex::new(None),
    };
    // on failure `pty` is dropped, which ends the program
    let queue = pty.queue.clone();
    std::thread::Builder::new()
        .name("shell-write".into())
        .spawn(move || queue.write_to(writer))
        .with_context(failed)?;
    let (screen, changed, queue) = (pty.screen.clone(), pty.changed.clone(), pty.queue.clone());
    let reads = std::thread::Builder::new()
        .name("shell-read".into())
        .spawn(move || read(reader, &screen, &changed, &queue))
        .with_context(failed)?;
    pty.reader = Some(reads);
    Ok(pty)
}

/// Its own copy of the terminal to write to. portable-pty's writer types
/// Enter and Ctrl+D when dropped, which would run a half-typed command.
#[cfg(unix)]
fn writer(master: &dyn MasterPty) -> std::io::Result<std::fs::File> {
    use std::os::fd::BorrowedFd;
    let fd = master
        .as_raw_fd()
        .ok_or_else(|| std::io::Error::from(ErrorKind::Unsupported))?;
    // SAFETY: the master is borrowed, so its descriptor is open
    let fd = unsafe { BorrowedFd::borrow_raw(fd) };
    Ok(fd.try_clone_to_owned()?.into())
}

#[cfg(not(unix))]
fn writer(master: &dyn MasterPty) -> anyhow::Result<Box<dyn Write + Send>> {
    master.take_writer()
}

fn size(rows: u16, cols: u16) -> PtySize {
    PtySize {
        rows,
        cols,
        pixel_width: 0,
        pixel_height: 0,
    }
}

/// The reader thread: ends when nothing has the terminal open any more.
fn read(mut from: impl Read, screen: &Mutex<Screen>, changed: &AtomicBool, queue: &Queue) {
    let mut buf = vec![0; READ_SIZE];
    loop {
        let n = match from.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(_) => break,
        };
        let replies = {
            let mut screen = lock(screen);
            screen.process(&buf[..n]);
            screen.take_replies()
        };
        changed.store(true, Ordering::Release);
        // a program that asks and never reads must not take the keys' room
        if !replies.is_empty() {
            queue.answer(&replies);
        }
    }
    changed.store(true, Ordering::Release);
}

impl LocalPty {
    /// The shell's process number.
    pub fn pid(&self) -> Option<u32> {
        self.pid
    }

    #[cfg(windows)]
    fn runs_program(&self) -> bool {
        let mut asked = lock(&self.asked);
        if let Some((at, runs)) = *asked
            && at.elapsed() < ASKED
        {
            return runs;
        }
        let runs = self.pid.is_some_and(super::win::runs_program);
        *asked = Some((Instant::now(), runs));
        runs
    }

    /// The process group in front on the terminal.
    #[cfg(unix)]
    fn foreground(&self) -> Option<i32> {
        self.master.as_ref()?.process_group_leader()
    }
}

/// Sends `signal` to the shell and `foreground`, as far as that is safe.
/// Returns whether anything of them is left.
#[cfg(unix)]
fn signal(shell: &Mutex<Shell>, pid: Option<i32>, foreground: Option<i32>, signal: i32) -> bool {
    let mut shell = lock(shell);
    let reaped = shell.poll().is_some();
    // SAFETY: asks for this process's group
    let own = unsafe { libc::getpgrp() };
    let mut left = !reaped;
    for target in signal_targets(pid, foreground, own, reaped) {
        // SAFETY: a plain kill, of a target `signal_targets` allows
        left |= unsafe { libc::kill(target, signal) } == 0;
    }
    left
}

/// Where that process is now. One question about one process: `sysinfo` goes
/// through all of them.
#[cfg(target_os = "macos")]
fn process_folder(pid: u32) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    let pid = libc::c_int::try_from(pid).ok()?;
    // SAFETY: plain numbers and bytes, for which zero is a value
    let mut info: libc::proc_vnodepathinfo = unsafe { std::mem::zeroed() };
    let size = libc::c_int::try_from(size_of_val(&info)).ok()?;
    // SAFETY: the kernel writes at most `size` bytes, which `info` has
    let got = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDVNODEPATHINFO,
            0,
            (&raw mut info).cast(),
            size,
        )
    };
    if got != size {
        return None;
    }
    let path: Vec<u8> = (info.pvi_cdir.vip_path.iter().flatten())
        .map(|&c| c.cast_unsigned())
        .take_while(|&b| b != 0)
        .collect();
    path.starts_with(b"/")
        .then(|| PathBuf::from(OsStr::from_bytes(&path)))
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn process_folder(pid: u32) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    let folder = std::fs::read_link(format!("/proc/{pid}/cwd")).ok()?;
    // (what the kernel writes behind a folder that was removed)
    let gone = folder.as_os_str().as_bytes().ends_with(b" (deleted)") && !folder.is_dir();
    (folder.is_absolute() && !gone).then_some(folder)
}

#[cfg(windows)]
use super::win::folder as process_folder;

#[cfg(not(any(
    target_os = "macos",
    target_os = "linux",
    target_os = "android",
    windows
)))]
fn process_folder(_: u32) -> Option<PathBuf> {
    None
}

impl Pty for LocalPty {
    fn send(&mut self, bytes: &[u8]) -> bool {
        #[cfg(windows)]
        if bytes.contains(&b'\r') {
            // the command may go elsewhere
            lock(&self.screen).forget_told_folder();
            *lock(&self.asked) = None;
        }
        self.queue.push(bytes)
    }

    fn resize(&mut self, rows: u16, cols: u16) {
        let (rows, cols) = clamp_size(rows, cols);
        lock(&self.screen).resize(rows.get(), cols.get());
        if let Some(master) = &self.master {
            // fails only when the terminal is gone, which ended() tells
            let _ = master.resize(size(rows.get(), cols.get()));
        }
    }

    fn screen(&self) -> Arc<Mutex<Screen>> {
        self.screen.clone()
    }

    fn take_changed(&mut self) -> bool {
        self.changed.swap(false, Ordering::AcqRel)
    }

    fn drained(&self) -> bool {
        self.reader.as_ref().is_none_or(JoinHandle::is_finished)
            || self.over.is_some_and(|at| at.elapsed() >= LAST_WORDS)
    }

    fn front(&self) -> Front {
        #[cfg(unix)]
        let program = lock(&self.shell).poll().is_none()
            && self
                .foreground()
                .is_some_and(|group| Some(group) != self.pid.map(|p| p as i32));
        #[cfg(windows)]
        let program = lock(&self.shell).poll().is_none() && self.runs_program();
        #[cfg(not(any(unix, windows)))]
        let program = false;
        if program {
            Front::Program
        } else {
            Front::Shell
        }
    }

    #[cfg(unix)]
    fn jobs(&self) -> Vec<Job> {
        // the number of a shell that is gone may be somebody else's
        let there = lock(&self.shell).poll().is_none();
        let pid = self.pid.filter(|_| there);
        pid.map_or_else(Vec::new, |pid| super::jobs::behind(pid, self.foreground()))
    }

    fn folder(&self) -> Option<PathBuf> {
        // the number of a shell that is gone may be somebody else's
        if lock(&self.shell).poll().is_some() {
            return None;
        }
        #[cfg(windows)]
        if self.tells {
            return lock(&self.screen).told_folder().map(PathBuf::from);
        }
        process_folder(self.pid?)
    }

    fn ended(&mut self) -> Option<u32> {
        let code = lock(&self.shell).poll();
        if code.is_some() {
            self.over.get_or_insert_with(Instant::now);
        }
        code
    }

    fn end(&mut self) {
        let Some(master) = self.master.take() else {
            return;
        };
        self.queue.close();
        let shell = self.shell.clone();
        #[cfg(windows)]
        let pid = self.pid;

        // hung up here and now: hdir may be about to leave
        #[cfg(unix)]
        let (pid, foreground) = {
            let pid = self.pid.and_then(|p| i32::try_from(p).ok());
            // of a reaped shell's terminal the number means nothing
            let foreground = lock(&shell)
                .poll()
                .is_none()
                .then(|| master.process_group_leader())
                .flatten();
            // (a hangup is ignored where programs go on: see `GOES_ON`)
            let told = match self.goes_on {
                true => libc::SIGTERM,
                false => libc::SIGHUP,
            };
            signal(&shell, pid, foreground, told);
            (pid, foreground)
        };

        let later = move || {
            let until = Instant::now() + GRACE;
            #[cfg(unix)]
            {
                // signal 0 only asks whether anything is left
                while signal(&shell, pid, foreground, 0) {
                    if Instant::now() >= until {
                        signal(&shell, pid, foreground, libc::SIGKILL);
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
            #[cfg(not(unix))]
            {
                let mut shell = lock(&shell);
                if shell.poll().is_none() {
                    let _ = shell.child.kill();
                }
            }
            // collect it, so that no dead process stays
            while lock(&shell).poll().is_none() && Instant::now() < until + GRACE {
                std::thread::sleep(Duration::from_millis(5));
            }
            // beside the closing: some versions of Windows wait there until
            // the last program has gone (`shell` keeps the number its own)
            #[cfg(windows)]
            let ends = pid
                .filter(|_| lock(&shell).poll().is_some())
                .map(super::win::Newcomers::of)
                .filter(|new| !new.is_empty())
                .and_then(|new| {
                    let new = Arc::new(new);
                    let beside = new.clone();
                    let thread = std::thread::Builder::new().name("shell-new".into());
                    let ends = thread.spawn(move || beside.end(GRACE));
                    ends.map_err(|_| new.end(Duration::ZERO)).ok()
                });
            // on Windows closing it can wait for the output to be read
            drop(master);
            #[cfg(windows)]
            if let Some(ends) = ends {
                let _ = ends.join();
            }
        };
        // without a thread it is done here, late as that makes the caller
        let thread = std::thread::Builder::new().name("shell-end".into());
        let later = Arc::new(Mutex::new(Some(later)));
        let run = later.clone();
        match thread.spawn(move || {
            if let Some(later) = lock(&run).take() {
                later();
            }
        }) {
            Ok(handle) => self.ending = Some(handle),
            Err(_) => {
                if let Some(later) = lock(&later).take() {
                    later();
                }
            }
        }
    }

    fn finish(&mut self) {
        if let Some(thread) = self.ending.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for LocalPty {
    fn drop(&mut self) {
        self.end();
        // hdir is falling: nobody else waits for the kill
        if std::thread::panicking() {
            self.finish();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_and_answers_do_not_take_each_others_room() {
        let q = Queue::default();
        assert!(q.push(&vec![b'x'; MAX_QUEUED]) && !q.push(b"x"));
        assert!(q.answer(b"\x1b[1;1R"), "with a large paste waiting");
        let q = Queue::default();
        assert!(q.answer(&vec![b'x'; MAX_ANSWERS]) && !q.answer(b"x"));
        assert!(q.push(b"\x03"), "of a program that asks and never reads");
    }

    #[test]
    fn what_was_written_makes_room_and_a_writer_that_fails_ends_it() {
        struct Fails;
        impl Write for Fails {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                Err(std::io::ErrorKind::BrokenPipe.into())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        /// Takes all, and closes the queue once `left` bytes are there.
        struct Takes<'a>(&'a Queue, Vec<u8>, usize);
        impl Write for Takes<'_> {
            fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
                // a few at a time, as a full terminal does
                let n = b.len().min(3);
                self.1.extend_from_slice(&b[..n]);
                Ok(n)
            }
            fn flush(&mut self) -> std::io::Result<()> {
                if self.1.len() >= self.2 {
                    self.0.close();
                }
                Ok(())
            }
        }
        let q = Queue::default();
        assert!(q.push(b"keys for it") && q.answer(b"answer"));
        let mut out = Takes(&q, Vec::new(), 17);
        q.write_to(&mut out);
        assert_eq!(out.1, b"keys for itanswer");
        assert_eq!(lock(&q.waiting).bytes, [0, 0]);

        let q = Queue::default();
        assert!(q.push(b"x"));
        q.write_to(Fails);
        assert!(!q.push(b"y"), "nobody reads any more");
    }

    #[test]
    fn the_variables_of_the_outer_terminal_are_known() {
        for name in [
            "ITERM_SESSION_ID",
            "ITERM_PROFILE",
            "TERM_SESSION_ID",
            "KITTY_WINDOW_ID",
            "WEZTERM_PANE",
            "GHOSTTY_RESOURCES_DIR",
            "ALACRITTY_SOCKET",
            "TERM_PROGRAM_VERSION",
            "LC_TERMINAL",
            "LC_TERMINAL_VERSION",
            "VTE_VERSION",
            "WT_SESSION",
            "TMUX",
            "TMUX_PANE",
            "STY",
            "LINES",
            "COLUMNS",
        ] {
            assert!(is_outer_env(OsStr::new(name)), "{name}");
        }
        for name in [
            "PATH",
            "HOME",
            "LC_ALL",
            "TERMINFO",
            "TMUX_TMPDIR",
            "STYLE",
            "ITERM",
            "MY_KITTY_X",
            "SSH_AUTH_SOCK",
        ] {
            assert!(!is_outer_env(OsStr::new(name)), "{name}");
        }
    }

    #[test]
    fn what_the_shell_is_told_and_what_it_is_not() {
        let names = || ["PATH", "TMUX", "ITERM_PROFILE", "COLORTERM"].map(OsString::from);
        let pair = |k: &str, v: &str| (OsString::from(k), OsString::from(v));
        let (set, remove) = shell_env(names(), true);
        assert_eq!(
            set,
            [
                pair("TERM", "xterm-256color"),
                pair("TERM_PROGRAM", "hdir"),
                pair(crate::subshell::ENV, "1"),
                pair("COLORTERM", "truecolor"),
            ]
        );
        assert_eq!(remove, ["TMUX", "ITERM_PROFILE"].map(OsString::from));
        // an inherited COLORTERM would claim colours the screen has not got
        let (set, remove) = shell_env(names(), false);
        assert!(set.iter().all(|(k, _)| k != "COLORTERM"));
        assert_eq!(
            remove,
            ["TMUX", "ITERM_PROFILE", "COLORTERM"].map(OsString::from)
        );
    }

    #[test]
    fn only_the_shell_and_its_foreground_group_are_signalled() {
        let t = |shell, fg, reaped| signal_targets(shell, fg, 500, reaped);
        assert_eq!(t(Some(100), Some(200), false), [-200, 100]);
        assert_eq!(t(Some(100), Some(100), false), [-100, 100]);
        assert_eq!(t(Some(100), None, false), [100]);
        assert_eq!(t(None, Some(200), false), [-200]);
        // a reaped shell's number may be someone else's by now
        assert_eq!(t(Some(100), Some(200), true), [-200]);
        assert!(t(Some(100), Some(100), true).is_empty());
        assert!(t(Some(100), None, true).is_empty());
        // never everything, never init, never hdir itself
        for bad in [0, 1, -1, -200, i32::MIN, 500] {
            assert!(t(Some(bad), Some(bad), false).is_empty(), "{bad}");
            assert_eq!(t(Some(100), Some(bad), false), [100], "{bad}");
            assert_eq!(t(Some(bad), Some(200), false), [-200], "{bad}");
        }
    }

    #[test]
    fn a_missing_program_or_folder_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let argv = |s: &str| [OsString::from(s)];
        let gone = dir.path().join("no-such-program");
        for (argv, cwd) in [
            (&argv(gone.to_str().unwrap())[..], dir.path()),
            (&argv("hdir-no-such-program")[..], dir.path()),
            (&[][..], dir.path()),
            // portable-pty would quietly start in the home folder instead
            (&argv("/bin/sh")[..], gone.as_path()),
        ] {
            assert!(spawn(argv, cwd, &[], &[], 10, 40, 100).is_err(), "{argv:?}");
        }
    }

    #[test]
    fn a_name_alone_is_looked_up_in_the_absolute_folders_of_the_path_only() {
        let dir = tempfile::tempdir().unwrap();
        let name = if cfg!(windows) {
            "hdir-sh.exe"
        } else {
            "hdir-sh"
        };
        let put = |folder: &str, runs: bool| {
            let folder = dir.path().join(folder);
            std::fs::create_dir(&folder).unwrap();
            std::fs::write(folder.join(name), "").unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = std::fs::Permissions::from_mode(if runs { 0o755 } else { 0o644 });
                std::fs::set_permissions(folder.join(name), mode).unwrap();
            }
            let _ = runs;
            folder
        };
        let (plain, right) = (put("plain", false), put("right", true));
        let look = |name: &str, folders: &[&Path]| {
            let path = std::env::join_paths(folders).unwrap();
            program(OsStr::new(name), Some(&path)).map(PathBuf::from)
        };
        // the tests run in the project's folder, which has these
        assert!(Path::new("scripts/plane.sh").exists() && Path::new("Cargo.toml").exists());
        let relative: [&Path; 3] = ["".as_ref(), ".".as_ref(), "scripts".as_ref()];
        assert_eq!(look("Cargo.toml", &relative), None);
        assert_eq!(look("plane.sh", &relative), None);
        let mut folders = relative.to_vec();
        if cfg!(unix) {
            folders.push(&plain);
        }
        folders.push(&right);
        assert_eq!(look("hdir-sh", &folders), Some(right.join(name)));
        assert_eq!(look("hdir-no-such-program", &folders), None);
        assert_eq!(look("right/hdir-sh", &[dir.path()]), None);
        let whole = right.join(name);
        assert_eq!(look(whole.to_str().unwrap(), &[]), Some(whole));
        assert_eq!(program(OsStr::new("hdir-sh"), None), None);
    }

    /// Real programs on Windows: `cmd` without its start-up command and
    /// PowerShell without anybody's settings, in a folder of their own.
    #[cfg(windows)]
    mod real_windows {
        use super::*;
        use crate::launcher::TargetOs;

        const LIMIT: Duration = Duration::from_secs(60);

        fn until(what: &str, pty: &LocalPty, mut done: impl FnMut() -> bool) {
            let end = Instant::now() + LIMIT;
            while !done() {
                let shown = text(pty);
                assert!(Instant::now() < end, "gave up waiting for {what}:\n{shown}");
                std::thread::sleep(Duration::from_millis(20));
            }
        }

        fn text(pty: &LocalPty) -> String {
            lock(&pty.screen).text()
        }

        fn open(argv: &[&str], cwd: &Path) -> LocalPty {
            let argv: Vec<OsString> = argv.iter().map(OsString::from).collect();
            // nobody's history gets what is typed here
            spawn(&argv, cwd, &[], &[], 24, 80, 100).unwrap()
        }

        fn cmd(cwd: &Path) -> LocalPty {
            let mut pty = open(&["cmd.exe", "/d", "/q"], cwd);
            assert!(pty.send(b"prompt ready$g\r"));
            until("cmd", &pty, || text(&pty).contains("ready>"));
            pty
        }

        /// As a panel starts it, but without settings; `first` runs before
        /// the panel's own.
        fn powershell(cwd: &Path, first: &str) -> LocalPty {
            let argv = crate::subshell::panel_argv(OsStr::new("powershell"), TargetOs::Windows);
            let mut argv: Vec<String> = (argv.iter())
                .map(|a| a.to_string_lossy().into_owned())
                .collect();
            let script = argv.pop().unwrap();
            argv.insert(1, "-NoProfile".into());
            argv.push(format!(
                "Remove-Module PSReadLine -ErrorAction SilentlyContinue; {first}; {script}"
            ));
            let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
            open(&argv, cwd)
        }

        /// A folder as the system writes it, not in its short form.
        fn folder() -> (tempfile::TempDir, PathBuf) {
            let dir = tempfile::tempdir().unwrap();
            let at = dir.path().join("작업 폴더");
            std::fs::create_dir(&at).unwrap();
            (dir, at)
        }

        fn same(a: Option<PathBuf>, b: &Path) -> bool {
            a.is_some_and(|a| crate::platform::same_dir(&a, b))
        }

        #[test]
        fn cmd_runs_in_the_folder_and_takes_hangul() {
            let (_dir, at) = folder();
            let mut pty = cmd(&at);
            assert!(same(pty.folder(), &at), "{:?}", pty.folder());
            assert_eq!(pty.front(), Front::Shell);
            assert!(pty.send("echo [한글 ok]\r".as_bytes()));
            until("the echo", &pty, || text(&pty).contains("\n[한글 ok]"));
            std::fs::create_dir(at.join("sub")).unwrap();
            assert!(pty.send(b"cd sub\r"));
            until("the cd", &pty, || same(pty.folder(), &at.join("sub")));
            assert!(pty.send(b"exit 7\r"));
            until("the end", &pty, || lock(&pty.shell).poll().is_some());
            assert_eq!(pty.ended(), Some(7));
            assert_eq!(pty.folder(), None);
            assert_eq!(pty.front(), Front::Shell);
        }

        #[test]
        fn a_program_in_it_is_seen_and_ctrl_c_ends_it() {
            let (_dir, at) = folder();
            let mut pty = cmd(&at);
            assert!(pty.send(b"ping -n 60 127.0.0.1\r"));
            until("ping", &pty, || pty.front() == Front::Program);
            // a program is there a moment before it is on the console, and a
            // key of that moment is only the shell's: wait for its output
            until("an answer", &pty, || text(&pty).contains("TTL="));
            assert!(pty.send(b"\x03"));
            // (it would end by itself after a minute)
            let sent = Instant::now();
            until("the prompt", &pty, || pty.front() == Front::Shell);
            assert!(sent.elapsed() < Duration::from_secs(20), "not by the key");
        }

        #[test]
        fn ending_it_leaves_nothing_it_ran() {
            let (_dir, at) = folder();
            let mut pty = cmd(&at);
            assert!(pty.send(b"ping -n 60 127.0.0.1 >nul\r"));
            let shell = pty.pid().unwrap();
            until("ping", &pty, || pty.front() == Front::Program);
            let held = |pid: u32| crate::shellpane::win::Held::of(pid);
            let ran = crate::shellpane::win::children(shell);
            // (a number would soon be another program's)
            let ran: Vec<_> = ran.into_iter().chain([shell]).filter_map(held).collect();
            assert!(ran.len() > 1);
            let began = Instant::now();
            pty.end();
            pty.finish();
            assert!(
                began.elapsed() < Duration::from_secs(8),
                "{:?}",
                began.elapsed()
            );
            let end = Instant::now() + Duration::from_secs(10);
            loop {
                let left = ran.iter().filter(|p| p.is_there());
                let left: Vec<_> = left.map(|p| p.name()).collect();
                if left.is_empty() {
                    break;
                }
                assert!(Instant::now() < end, "something is left: {left:?}");
                std::thread::sleep(Duration::from_millis(20));
            }
        }

        /// (Here nothing closes: what goes was ended by it.)
        #[test]
        fn a_newcomer_is_ended_and_what_has_its_own_place_stays() {
            use crate::shellpane::win::{Held, Newcomers, children};
            let (_dir, at) = folder();
            let mut pty = cmd(&at);
            let shell = pty.pid().unwrap();
            // one on the shell's console, one on its own (not seen: it is
            // small and ends by itself)
            assert!(pty.send(b"start /min ping -n 30 127.0.0.1\r"));
            until("the other", &pty, || children(shell).len() == 1);
            let own = Held::of(children(shell)[0]).unwrap();
            until("its console", &pty, || own.is_settled());
            assert!(pty.send(b"ping -n 60 127.0.0.1\r"));
            // (at once: it counts as new for three seconds only)
            until("ping", &pty, || children(shell).len() == 2);
            let new = Newcomers::of(shell);
            let here: Vec<Held> = children(shell).into_iter().filter_map(Held::of).collect();
            assert!(!new.is_empty());
            new.end(Duration::ZERO);
            until("the end", &pty, || {
                here.iter().filter(|p| p.is_there()).count() == 1
            });
            assert!(own.is_there(), "it has a console of its own");
        }

        #[test]
        fn powershell_tells_its_folder_and_keeps_the_prompt_it_had() {
            let (_dir, at) = folder();
            std::fs::create_dir(at.join("a [1];b")).unwrap();
            let own = "function prompt { $ok = $?; 'own ' + $ok + '> ' }";
            let mut pty = powershell(&at, own);
            until("the prompt", &pty, || text(&pty).contains("own True>"));
            assert!(same(pty.folder(), &at), "{:?}", pty.folder());
            assert_eq!(pty.front(), Front::Shell);
            let to = crate::subshell::cd_line(OsStr::new("powershell"), "'a [1];b'");
            assert!(pty.send(format!("{to}\r").as_bytes()));
            until("the cd", &pty, || same(pty.folder(), &at.join("a [1];b")));
            // how the last command ended is still for the person's prompt
            assert!(pty.send(b"Get-Item no-such-thing\r"));
            until("the error", &pty, || text(&pty).contains("own False>"));
            // no folder of the file system: none is told
            assert!(pty.send(b"cd env:\r"));
            until("the drive", &pty, || {
                let shown = text(&pty);
                shown.trim_end().ends_with("own True>") && shown.contains("cd env:")
            });
            assert_eq!(pty.folder(), None);
        }

        #[test]
        fn a_prompt_that_only_writes_still_has_its_folder_told() {
            let (_dir, at) = folder();
            let own = "function prompt { Write-Host 'mine' -NoNewline }";
            let mut pty = powershell(&at, own);
            // (what PowerShell puts there itself)
            until("the prompt", &pty, || text(&pty).contains("minePS>"));
            assert!(same(pty.folder(), &at), "{:?}", pty.folder());
            assert!(pty.send(b"$env:PATH.Length -gt 0\r"));
            until("the answer", &pty, || text(&pty).contains("True"));
        }

        /// How long the user's keys wait for an answer.
        #[test]
        fn looking_for_programs_is_quick() {
            let (_dir, at) = folder();
            let pty = cmd(&at);
            let shell = pty.pid().unwrap();
            for (what, look) in [
                (
                    "programs",
                    (|p| {
                        crate::shellpane::win::runs_program(p);
                    }) as fn(u32),
                ),
                ("folder", |p| drop(crate::shellpane::win::folder(p))),
            ] {
                let start = Instant::now();
                (0..20).for_each(|_| look(shell));
                let each = start.elapsed() / 20;
                eprintln!("HDIR-408 {what}: {each:?}");
                assert!(each < Duration::from_millis(300), "{what}: {each:?}");
            }
        }

        #[test]
        fn a_program_file_is_read_once_and_not_waited_for() {
            use crate::shellpane::win::file_opens_windows as opens;
            let system = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32");
            let (window, terminal) = (system.join("notepad.exe"), system.join("cmd.exe"));
            assert!(!opens(&terminal));
            let end = Instant::now() + LIMIT;
            while !opens(&window) {
                assert!(Instant::now() < end, "never read");
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(!opens(&terminal));
        }
    }

    /// Real programs: only `/bin/sh`, with a home and a folder of its own.
    #[cfg(unix)]
    mod real {
        use super::*;
        use std::time::{Duration, Instant};

        const LIMIT: Duration = Duration::from_secs(10);

        /// Waits for `what` instead of sleeping a fixed time.
        fn until(what: &str, mut done: impl FnMut() -> bool) {
            let end = Instant::now() + LIMIT;
            while !done() {
                assert!(Instant::now() < end, "gave up waiting for {what}");
                std::thread::sleep(Duration::from_millis(10));
            }
        }

        fn alive(pid: i32) -> bool {
            // SAFETY: signal 0 only asks whether there is such a process
            unsafe { libc::kill(pid, 0) == 0 }
        }

        /// Kills what a broken end() left behind, if it is still that program.
        #[derive(Default)]
        struct Rescue(Vec<(i32, String)>);

        impl Drop for Rescue {
            fn drop(&mut self) {
                for (pid, command) in &self.0 {
                    let ps = std::process::Command::new("ps")
                        .args(["-o", "args=", "-p", &pid.to_string()])
                        .output();
                    if ps.is_ok_and(|o| String::from_utf8_lossy(&o.stdout).trim() == command) {
                        // SAFETY: a program this test started
                        unsafe { libc::kill(*pid, libc::SIGKILL) };
                    }
                }
            }
        }

        struct Sh {
            pty: LocalPty,
            rescue: Rescue,
            _home: tempfile::TempDir,
        }

        impl Drop for Sh {
            fn drop(&mut self) {
                self.pty.end();
                self.pty.finish();
                if self.pty.ended().is_none()
                    && let Some(pid) = self.pty.pid()
                {
                    // SAFETY: not reaped, so the number is still our child's
                    unsafe { libc::kill(pid as i32, libc::SIGKILL) };
                }
            }
        }

        /// `/bin/sh args` in a home of its own.
        fn open(
            args: &[&str],
            remove: &[&str],
            (rows, cols): (u16, u16),
        ) -> (LocalPty, tempfile::TempDir) {
            let home = tempfile::tempdir().unwrap();
            let argv: Vec<OsString> = std::iter::once("/bin/sh")
                .chain(args.iter().copied())
                .map(OsString::from)
                .collect();
            let set = [
                (OsString::from("HOME"), home.path().as_os_str().to_owned()),
                (OsString::from("PS1"), OsString::from("$ ")),
            ];
            let remove: Vec<OsString> = ["ENV", "BASH_ENV", "HISTFILE"]
                .iter()
                .chain(remove)
                .map(OsString::from)
                .collect();
            let pty = spawn(&argv, home.path(), &set, &remove, rows, cols, 100).unwrap();
            (pty, home)
        }

        fn start(args: &[&str]) -> Sh {
            start_with(args, &[], (10, 80))
        }

        fn start_with(args: &[&str], remove: &[&str], size: (u16, u16)) -> Sh {
            let (pty, home) = open(args, remove, size);
            Sh {
                pty,
                rescue: Rescue::default(),
                _home: home,
            }
        }

        fn text(pty: &LocalPty) -> String {
            pty.screen().lock().unwrap().text()
        }

        fn see(pty: &LocalPty, wanted: &str) {
            let end = Instant::now() + LIMIT;
            while !text(pty).contains(wanted) {
                assert!(
                    Instant::now() < end,
                    "no {wanted:?} on the screen:\n{}",
                    text(pty)
                );
                std::thread::sleep(Duration::from_millis(10));
            }
        }

        fn type_in(pty: &mut LocalPty, s: &str) {
            assert!(pty.send(s.as_bytes()));
        }

        /// An interactive shell with `marker` (a sleep) in front of it, run
        /// by a `sh` that does `job` first. Returns the numbers of both.
        fn job_in_front(
            pty: &mut LocalPty,
            rescue: &mut Rescue,
            before: &str,
            job: &str,
            marker: &str,
        ) -> (i32, i32) {
            let shell = pty.pid().unwrap() as i32;
            rescue.0.push((shell, "/bin/sh -i".into()));
            see(pty, "$ ");
            type_in(pty, before);
            type_in(pty, &format!("sh -c '{job}echo PID=$$.; exec {marker}'\r"));
            let mut pid = None;
            until("the pid of the job", || {
                pid = text(pty).split("PID=").skip(1).find_map(|rest| {
                    rest.split_once('.')
                        .and_then(|(n, _)| n.parse::<i32>().ok())
                });
                pid.is_some()
            });
            let pid = pid.unwrap();
            rescue.0.push((pid, marker.into()));
            until("the job in front", || pty.front() == Front::Program);
            (shell, pid)
        }

        fn gone(shell: i32, job: i32) {
            until("the shell to be gone", || !alive(shell));
            until("its job to be gone", || !alive(job));
        }

        #[test]
        fn output_arrives_and_is_marked_as_changed() {
            let mut sh = start(&["-c", "echo one$((1+1)); exec sleep 30"]);
            see(&sh.pty, "one2");
            // (marked a moment after it is on the screen)
            until("the mark", || sh.pty.take_changed());
            assert!(!sh.pty.take_changed());
        }

        #[test]
        fn the_shell_gets_the_folder_and_the_size() {
            let script = "stty size; [ \"$(pwd -P)\" = \"$(cd \"$HOME\" && pwd -P)\" ] && echo here; \
                          exec sleep 30";
            let sh = start_with(&["-c", script], &[], (12, 70));
            see(&sh.pty, "12 70");
            see(&sh.pty, "here");
        }

        #[test]
        fn the_folder_is_the_one_the_shell_is_in_now() {
            let mut sh = start(&["-i"]);
            sh.rescue
                .0
                .push((sh.pty.pid().unwrap() as i32, "/bin/sh -i".into()));
            let home = std::fs::canonicalize(sh._home.path()).unwrap();
            see(&sh.pty, "$ ");
            assert_eq!(sh.pty.folder(), Some(home.clone()));
            let sub = home.join("한 글");
            std::fs::create_dir(&sub).unwrap();
            type_in(&mut sh.pty, "cd *글\r");
            until("the shell in the folder", || {
                sh.pty.folder().as_ref() == Some(&sub)
            });
            // (a Mac goes on naming a removed one, which hdir then cannot open)
            #[cfg(target_os = "linux")]
            {
                std::fs::remove_dir(&sub).unwrap();
                assert_eq!(sh.pty.folder(), None, "removed");
            }
            sh.pty.end();
            until("the shell to be gone", || sh.pty.ended().is_some());
            assert_eq!(sh.pty.folder(), None, "its number may be another's now");
        }

        #[test]
        fn an_inherited_variable_can_be_removed_and_one_set() {
            let dir = tempfile::tempdir().unwrap();
            // `sh -c` reads no startup files, whatever HOME says
            let argv = [
                "/bin/sh",
                "-c",
                "echo \"h=${HOME:+kept}${HOME:-none} s=$HDIR_T.\"; exec sleep 30",
            ]
            .map(OsString::from);
            let set = [(OsString::from("HDIR_T"), OsString::from("set"))];
            for (remove, wanted) in [
                (&[][..], "h=kept"),
                (&["HOME", "BASH_ENV"][..], "h=none s=set."),
            ] {
                let remove: Vec<OsString> = remove.iter().map(OsString::from).collect();
                let pty = spawn(&argv, dir.path(), &set, &remove, 10, 200, 100).unwrap();
                see(&pty, wanted);
            }
        }

        #[test]
        fn hangul_goes_in_and_comes_out_decomposed_too() {
            let mut sh = start(&[
                "-c",
                "stty -echo; echo ready; read x; printf 'got:%s:\\n' \"$x\"; \
                 printf %s \"$x\" | od -An -tx1; exec sleep 30",
            ]);
            see(&sh.pty, "ready");
            let nfd = "\u{1112}\u{1161}\u{11ab}";
            type_in(&mut sh.pty, &format!("한{nfd}\r"));
            see(&sh.pty, &format!("got:한{nfd}:"));
            // od spaces its columns differently from system to system
            until("the bytes it read", || {
                let words: Vec<String> = text(&sh.pty)
                    .split_whitespace()
                    .map(str::to_owned)
                    .collect();
                words
                    .join(" ")
                    .contains("ed 95 9c e1 84 92 e1 85 a1 e1 86 ab")
            });
        }

        #[test]
        fn a_question_gets_its_answer_back() {
            let sh = start(&[
                "-c",
                "stty raw -echo; printf '\\033[6n'; dd bs=1 count=6 2>/dev/null | od -c; exec sleep 30",
            ]);
            see(&sh.pty, "033   [   1   ;   1   R");
        }

        #[test]
        fn a_program_that_does_not_read_does_not_block_send() {
            let mut sh = start(&["-c", "stty raw -echo; echo ready; exec sleep 30"]);
            see(&sh.pty, "ready");
            let shell = sh.pty.pid().unwrap() as i32;
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::scope(|scope| {
                let pty = &mut sh.pty;
                scope.spawn(move || {
                    let chunk = vec![b'x'; 64 * 1024];
                    let taken = (0..200).take_while(|_| pty.send(&chunk)).count();
                    let _ = tx.send((taken, pty.send(&vec![b'x'; MAX_QUEUED + 1])));
                });
                let got = rx.recv_timeout(LIMIT);
                if got.is_err() {
                    // or the scope would wait for the blocked writer for ever
                    // SAFETY: our own child, not reaped yet
                    unsafe { libc::kill(shell, libc::SIGKILL) };
                }
                let (taken, too_big) = got.expect("send blocked");
                // the queue took what it holds, then said no instead of growing
                assert!((8..200).contains(&taken), "{taken}");
                assert!(!too_big);
            });
        }

        #[test]
        fn a_new_size_reaches_the_program_and_the_screen() {
            let mut sh = start(&["-i"]);
            see(&sh.pty, "$ ");
            sh.pty.resize(14, 66);
            assert_eq!(sh.pty.screen().lock().unwrap().size(), (14, 66));
            type_in(&mut sh.pty, "stty size\r");
            see(&sh.pty, "14 66");
        }

        #[test]
        fn busy_while_a_program_runs_in_front_and_not_after() {
            let mut sh = start(&["-i"]);
            see(&sh.pty, "$ ");
            assert!(sh.pty.front() == Front::Shell);
            type_in(&mut sh.pty, "sleep 30\r");
            until("busy", || sh.pty.front() == Front::Program);
            type_in(&mut sh.pty, "\x03");
            until("not busy", || sh.pty.front() == Front::Shell);
        }

        /// (Another file tries the same on a server.)
        #[test]
        fn what_is_in_the_background_is_seen_and_what_is_over_is_not() {
            let mut sh = start(&["-i"]);
            see(&sh.pty, "$ ");
            assert_eq!(sh.pty.jobs(), []);
            type_in(&mut sh.pty, "sleep 30.12 | cat &\r");
            let job = |stopped| Job {
                name: "sleep".into(),
                stopped,
            };
            until("the job", || sh.pty.jobs() == [job(false)]);
            assert!(sh.pty.front() == Front::Shell, "it is not in front");
            type_in(&mut sh.pty, "kill -STOP %1\r");
            until("it stopped", || sh.pty.jobs() == [job(true)]);
            type_in(&mut sh.pty, "kill -KILL %1\r");
            until("its end", || sh.pty.jobs().is_empty());
            // what is in front is no job
            type_in(&mut sh.pty, "sleep 30.13\r");
            until("busy", || sh.pty.front() == Front::Program);
            assert_eq!(sh.pty.jobs(), []);
        }

        #[test]
        fn end_leaves_neither_the_shell_nor_its_job() {
            let mut sh = start(&["-i"]);
            let (shell, job) = job_in_front(&mut sh.pty, &mut sh.rescue, "", "", "sleep 30.11");
            sh.pty.end();
            gone(shell, job);
            until("the exit code", || sh.pty.ended().is_some());
            assert!(sh.pty.front() == Front::Shell);
            assert!(!sh.pty.send(b"x"), "nothing is taken after the end");
        }

        #[test]
        fn a_shell_that_ignores_hangup_is_killed() {
            let mut sh = start(&["-i"]);
            let (shell, job) = job_in_front(
                &mut sh.pty,
                &mut sh.rescue,
                "trap '' HUP\r",
                "",
                "sleep 30.12",
            );
            let before = Instant::now();
            sh.pty.end();
            // a caller that waited for the kill would take the whole grace
            assert!(before.elapsed() < GRACE, "end blocked");
            sh.pty.finish();
            gone(shell, job);
        }

        #[test]
        fn a_job_that_ignores_hangup_is_killed_after_its_shell_left() {
            let mut sh = start(&["-i"]);
            let (shell, job) = job_in_front(
                &mut sh.pty,
                &mut sh.rescue,
                "",
                "trap \"\" HUP; ",
                "sleep 30.13",
            );
            sh.pty.end();
            sh.pty.finish();
            gone(shell, job);
        }

        #[test]
        fn dropping_without_end_leaves_nothing() {
            for (before, marker) in [("", "sleep 30.14"), ("trap '' HUP\r", "sleep 30.15")] {
                let mut rescue = Rescue::default();
                let (mut pty, _home) = open(&["-i"], &[], (10, 80));
                let (shell, job) = job_in_front(&mut pty, &mut rescue, before, "", marker);
                drop(pty);
                gone(shell, job);
            }
        }

        #[test]
        fn the_exit_code_is_reported() {
            let mut sh = start(&["-i"]);
            see(&sh.pty, "$ ");
            assert_eq!(sh.pty.ended(), None);
            type_in(&mut sh.pty, "exit 7\r");
            until("the end", || sh.pty.ended().is_some());
            assert_eq!(sh.pty.ended(), Some(7));
            assert!(sh.pty.front() == Front::Shell);
        }
    }
}
