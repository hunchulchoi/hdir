//! External previewer hooks (`[[preview]]` in config.toml): a rule picks a
//! command by extension or glob, the command's coloured output is shown
//! instead of the built-in text preview.
//!
//! The command is split into words like an editor command and run
//! directly, never through a shell: the file reaches it as one argv
//! element, so no file name can become script text. Building the argv and
//! running it are separate; [`run_argv`] is for a worker thread only.

use std::ffi::OsString;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use serde::Deserialize;

use crate::preview::Preview;

#[cfg(windows)]
pub(crate) mod job;
#[cfg(all(test, windows))]
mod job_tests;

/// Used when a rule has no `timeout_ms`.
pub const DEFAULT_TIMEOUT_MS: u64 = 2000;
/// The longest `timeout_ms` taken as sane.
pub const MAX_TIMEOUT_MS: u64 = 30_000;
/// Output read from a hook before it is cut (and the child killed).
pub const MAX_OUTPUT_BYTES: usize = 256 * 1024;
/// Output lines kept.
pub const MAX_OUTPUT_LINES: usize = 2000;

/// One `[[preview]]` table as written.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct HookRule {
    pub ext: Option<Vec<String>>,
    pub glob: Option<String>,
    pub cmd: Option<String>,
    pub timeout_ms: Option<i64>,
}

/// A checked rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hook {
    id: u64,
    cmd: String,
    words: Vec<String>,
    ext: Vec<String>,
    glob: Option<String>,
    timeout: Duration,
}

/// The rules in config order; the first match wins.
#[derive(Debug, Clone, Default)]
pub struct PreviewHooks {
    hooks: Vec<Hook>,
}

/// Reads the `preview` value of the config (an array of tables). A wrong
/// shape or a bad rule is warned about and dropped on its own.
pub fn resolve(v: Option<&toml::Value>) -> (PreviewHooks, Vec<String>) {
    let Some(v) = v else {
        return (PreviewHooks::default(), Vec::new());
    };
    let Some(items) = v.as_array() else {
        return (
            PreviewHooks::default(),
            vec![crate::tr!(
                "preview: [[preview]] 배열이어야 함, 무시",
                "preview: must be an array of [[preview]] tables, ignored"
            )],
        );
    };
    let mut warnings = Vec::new();
    let mut rules = Vec::new();
    // numbers in messages count the rules as written
    let mut numbers = Vec::new();
    for (i, item) in items.iter().enumerate() {
        let unknown: Vec<&str> = item
            .as_table()
            .map(|t| {
                t.keys()
                    .map(String::as_str)
                    .filter(|k| !KEYS.contains(k))
                    .collect()
            })
            .unwrap_or_default();
        if !unknown.is_empty() {
            let keys = unknown.join(", ");
            warnings.push(crate::tr!(
                "preview: 규칙 {}번의 알 수 없는 키 무시: {keys}",
                "preview: rule {} has unknown keys, ignored: {keys}",
                i + 1
            ));
        }
        match item.clone().try_into::<HookRule>() {
            Ok(r) => {
                rules.push(r);
                numbers.push(i + 1);
            }
            Err(e) => {
                let first = e.to_string();
                let first = first.lines().next().unwrap_or("").to_string();
                warnings.push(crate::tr!(
                    "preview: 규칙 {}번 형식 오류, 건너뜀 ({first})",
                    "preview: rule {} is malformed, skipped ({first})",
                    i + 1
                ));
            }
        }
    }
    let (hooks, w) = PreviewHooks::build(rules, &numbers, cfg!(windows));
    warnings.extend(w);
    (hooks, warnings)
}

impl PreviewHooks {
    pub fn from_rules(rules: Vec<HookRule>) -> (Self, Vec<String>) {
        Self::from_rules_on(rules, cfg!(windows))
    }

    /// [`Self::from_rules`] for a chosen platform (`windows`: no batch files).
    pub fn from_rules_on(rules: Vec<HookRule>, windows: bool) -> (Self, Vec<String>) {
        let numbers: Vec<usize> = (1..=rules.len()).collect();
        Self::build(rules, &numbers, windows)
    }

    /// Checks the rules; a bad one is dropped (or trimmed) with a warning.
    fn build(rules: Vec<HookRule>, numbers: &[usize], windows: bool) -> (Self, Vec<String>) {
        let mut warnings = Vec::new();
        let mut hooks = Vec::new();
        for (rule, &n) in rules.into_iter().zip(numbers) {
            let cmd = rule.cmd.as_deref().map(str::trim).unwrap_or("");
            if cmd.is_empty() {
                warnings.push(crate::tr!(
                    "preview: 규칙 {n}번에 cmd가 없어 건너뜀",
                    "preview: rule {n} has no cmd, skipped"
                ));
                continue;
            }
            let words = match crate::editor::split_command(cmd) {
                Ok(w) if !w.is_empty() => w,
                Ok(_) => {
                    warnings.push(crate::tr!(
                        "preview: 규칙 {n}번의 cmd가 비어 건너뜀",
                        "preview: rule {n} has an empty cmd, skipped"
                    ));
                    continue;
                }
                Err(e) => {
                    warnings.push(crate::tr!(
                        "preview: 규칙 {n}번의 cmd 오류, 건너뜀 ({e})",
                        "preview: rule {n} has a bad cmd, skipped ({e})"
                    ));
                    continue;
                }
            };
            // cmd.exe reads its arguments again, and killing a batch file
            // leaves what it started: only a program is run on Windows
            if windows && is_batch(&words[0]) {
                let p = &words[0];
                warnings.push(crate::tr!(
                    "preview: 규칙 {n}번의 {p}은(는) 배치 파일이라 건너뜀 (.exe만 쓸 수 있음)",
                    "preview: rule {n} runs a batch file ({p}), skipped (only .exe programs)"
                ));
                continue;
            }
            let mut glob = rule.glob;
            let mut bad_glob = false;
            if let Some(g) = &glob
                && !crate::assoc::glob_is_valid(g)
            {
                bad_glob = true;
                warnings.push(crate::tr!(
                    "preview: 규칙 {n}번의 glob {g:?} 형식 오류, glob 무시",
                    "preview: rule {n} has an invalid glob {g:?}, glob ignored"
                ));
                glob = None;
            }
            let ext = rule
                .ext
                .as_deref()
                .map(crate::assoc::clean_exts)
                .unwrap_or_default();
            if ext.is_empty() && glob.is_none() {
                if !bad_glob {
                    warnings.push(crate::tr!(
                        "preview: 규칙 {n}번에 ext/glob이 없어 건너뜀",
                        "preview: rule {n} has no ext/glob, skipped"
                    ));
                }
                continue;
            }
            let timeout_ms = match rule.timeout_ms {
                None => DEFAULT_TIMEOUT_MS,
                Some(t) if (1..=MAX_TIMEOUT_MS as i64).contains(&t) => t as u64,
                Some(t) => {
                    warnings.push(crate::tr!(
                        "preview: 규칙 {n}번의 timeout_ms {t}이(가) 범위(1~{MAX_TIMEOUT_MS}) 밖, 기본 {DEFAULT_TIMEOUT_MS}ms 사용",
                        "preview: rule {n} has timeout_ms {t} outside 1..{MAX_TIMEOUT_MS}, using the default {DEFAULT_TIMEOUT_MS}ms"
                    ));
                    DEFAULT_TIMEOUT_MS
                }
            };
            let id = {
                use std::hash::{Hash, Hasher};
                let mut h = std::collections::hash_map::DefaultHasher::new();
                (cmd, timeout_ms).hash(&mut h);
                h.finish()
            };
            hooks.push(Hook {
                id,
                cmd: cmd.to_string(),
                words,
                ext,
                glob,
                timeout: Duration::from_millis(timeout_ms),
            });
        }
        (Self { hooks }, warnings)
    }

    pub fn is_empty(&self) -> bool {
        self.hooks.is_empty()
    }

    pub fn len(&self) -> usize {
        self.hooks.len()
    }

    /// The first rule that matches the file's name.
    pub fn find(&self, file: &Path) -> Option<&Hook> {
        let name = file.file_name()?.to_string_lossy();
        self.hooks
            .iter()
            .find(|h| crate::assoc::name_matches(Some(&h.ext), h.glob.as_deref(), &name))
    }
}

impl Hook {
    /// Identifies the rule (command and timeout) in the preview cache.
    pub fn id(&self) -> u64 {
        self.id
    }

    pub fn cmd(&self) -> &str {
        &self.cmd
    }

    pub fn timeout(&self) -> Duration {
        self.timeout
    }

    /// The program's name, for messages.
    pub fn program(&self) -> &str {
        &self.words[0]
    }

    /// The command line for `file`: every `{file}` in a word becomes the
    /// path (the word stays one argument); with no `{file}` the path is
    /// appended as the last argument. A relative path that starts with `-`
    /// gets `./` so it cannot be read as an option.
    pub fn argv(&self, file: &Path) -> Vec<OsString> {
        const PLACEHOLDER: &str = "{file}";
        let mut path = file.as_os_str().to_os_string();
        if file.is_relative() && file.as_os_str().as_encoded_bytes().starts_with(b"-") {
            path = OsString::from("./");
            path.push(file.as_os_str());
        }
        let used = self.words.iter().any(|w| w.contains(PLACEHOLDER));
        let mut out: Vec<OsString> = self
            .words
            .iter()
            .map(|w| {
                let mut arg = OsString::new();
                for (i, part) in w.split(PLACEHOLDER).enumerate() {
                    if i > 0 {
                        arg.push(&path);
                    }
                    arg.push(part);
                }
                arg
            })
            .collect();
        if !used {
            out.push(path);
        }
        out
    }
}

/// Pids of the hook commands running now. On unix each is the leader of its
/// own process group (so the terminal's signals do not reach it): when hdir
/// ends, [`kill_live`] ends them, from the final terminal restore or when the
/// window closes. On Windows a hook's program has a job (see `job`).
static LIVE: std::sync::Mutex<Vec<u32>> = std::sync::Mutex::new(Vec::new());

pub(crate) fn register_live(pid: u32) {
    LIVE.lock().unwrap_or_else(|e| e.into_inner()).push(pid);
}

fn unregister_live(pid: u32) {
    LIVE.lock()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|p| *p != pid);
}

/// The pids in `list`, which is left empty: each is signalled once.
fn take_pids(list: &std::sync::Mutex<Vec<u32>>) -> Vec<u32> {
    std::mem::take(&mut *list.lock().unwrap_or_else(|e| e.into_inner()))
}

#[cfg(test)]
fn live_snapshot() -> Vec<u32> {
    LIVE.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// A job around `child`, which already runs: what it started before this is
/// left outside. For git, which is no program of the user's to be held in from
/// its first step: [`job::spawn`] looks through every thread of the computer
/// (measured: 0.1 s with 4,300 of them), too long for a badge.
#[cfg(windows)]
pub(crate) fn contain_running(child: &std::process::Child) -> Option<job::Contained> {
    job::contain_running(child)
}

/// Kills the process groups (unix) or the jobs (Windows) of `pids`. A pid
/// without a job (it could not be made) is not reached here on Windows.
pub fn kill_pids(pids: &[u32]) {
    #[cfg(unix)]
    for pid in pids {
        if let Ok(pid) = i32::try_from(*pid) {
            // SAFETY: plain syscall; each group was made for its child
            unsafe {
                libc::kill(-pid, libc::SIGKILL);
            }
        }
    }
    #[cfg(windows)]
    for pid in pids {
        job::terminate(*pid);
    }
    #[cfg(not(any(unix, windows)))]
    let _ = pids;
}

/// Kills every hook command still running (hdir is ending). Not for a
/// signal handler (it takes a lock): the main loop calls it after the
/// signal was seen.
pub fn kill_live() {
    kill_pids(&take_pids(&LIVE));
}

/// Takes the pid off the registry when the command is over, however.
pub(crate) struct Live(pub(crate) u32);

impl Drop for Live {
    fn drop(&mut self) {
        unregister_live(self.0);
    }
}

pub(crate) fn is_batch(program: &str) -> bool {
    let p = program.to_lowercase();
    p.ends_with(".cmd") || p.ends_with(".bat")
}

/// The keys of a `[[preview]]` table.
const KEYS: [&str; 4] = ["ext", "glob", "cmd", "timeout_ms"];

/// Read caps for [`run_argv`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Caps {
    pub max_bytes: usize,
    pub max_lines: usize,
}

impl Caps {
    pub const DEFAULT: Caps = Caps {
        max_bytes: MAX_OUTPUT_BYTES,
        max_lines: MAX_OUTPUT_LINES,
    };
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunError {
    /// The program could not be started.
    Spawn(String),
    /// It ended with a failure (`None`: killed by a signal).
    Exit(Option<i32>),
    Timeout,
    /// The result was no longer wanted (the cursor moved on).
    Cancelled,
    /// It succeeded but printed nothing.
    Empty,
}

/// What a command printed, cut at the caps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Captured {
    pub bytes: Vec<u8>,
    pub truncated: bool,
}

/// Where and with what [`run_in`] starts a command.
#[derive(Debug, Clone, Default)]
pub struct Options {
    pub cwd: Option<std::path::PathBuf>,
    /// `None`: taken out of what hdir has.
    pub env: Vec<(OsString, Option<OsString>)>,
    /// A command that changes something: past the caps its output is read
    /// and dropped, not ended, and its exit code says how it went.
    pub to_the_end: bool,
}

/// A command of [`run_in`] that did not succeed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failed {
    pub error: RunError,
    /// The first line it wrote to stderr.
    pub stderr: Option<String>,
}

/// [`run_argv`] in a folder, with an environment, keeping why it failed.
pub fn run_in(
    argv: &[OsString],
    timeout: Duration,
    caps: Caps,
    cancel: &AtomicBool,
    options: &Options,
) -> Result<Captured, Failed> {
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    let side = Some((options, tx));
    let try_wait = std::process::Child::try_wait;
    let now = std::time::Instant::now;
    run_core(argv, timeout, caps, cancel, side, try_wait, now).map_err(|error| {
        // the reader may still be on the pipe; a grandchild may hold it
        let line = rx.recv_timeout(Duration::from_millis(150)).ok();
        Failed {
            error,
            stderr: line.filter(|l: &String| !l.is_empty()),
        }
    })
}

/// Sends the first line of `from` that is not blank, then drains it, so that a
/// command that says much is not held up.
fn first_line(from: impl std::io::Read, to: std::sync::mpsc::SyncSender<String>) {
    use std::io::{BufRead, BufReader, Read};
    const MOST: u64 = 4096;
    let mut reader = BufReader::new(from);
    let mut start = (&mut reader).take(MOST);
    let mut line = Vec::new();
    let mut said = String::new();
    while said.is_empty() && start.read_until(b'\n', &mut line).is_ok_and(|n| n > 0) {
        said = String::from_utf8_lossy(&line).trim().to_string();
        line.clear();
    }
    let _ = to.send(said);
    let _ = std::io::copy(&mut reader, &mut std::io::sink());
}

/// Runs `argv` (program first) with no stdin, collecting stdout up to the
/// caps. Past the caps, past `timeout` or once `cancel` is set, the child
/// and what it started (its process group, or its job on Windows) is killed.
/// Blocks, but never much longer than `timeout`: a command that ended and left a grandchild on the pipe is
/// given a moment to flush, then its output is taken as it is. Call it from
/// a worker thread.
pub fn run_argv(
    argv: &[OsString],
    timeout: Duration,
    caps: Caps,
    cancel: &AtomicBool,
) -> Result<Captured, RunError> {
    let try_wait = std::process::Child::try_wait;
    let now = std::time::Instant::now;
    run_argv_with(argv, timeout, caps, cancel, try_wait, now)
}

/// [`run_argv`] with the way the child is looked at and the clock of the
/// timeout given by the caller.
fn run_argv_with(
    argv: &[OsString],
    timeout: Duration,
    caps: Caps,
    cancel: &AtomicBool,
    try_wait: impl FnMut(&mut std::process::Child) -> std::io::Result<Option<std::process::ExitStatus>>,
    clock: impl FnMut() -> std::time::Instant,
) -> Result<Captured, RunError> {
    run_core(argv, timeout, caps, cancel, None, try_wait, clock)
}

/// What [`run_argv`] and [`run_in`] do; `side`: the latter's additions.
fn run_core(
    argv: &[OsString],
    timeout: Duration,
    caps: Caps,
    cancel: &AtomicBool,
    side: Option<(&Options, std::sync::mpsc::SyncSender<String>)>,
    mut try_wait: impl FnMut(
        &mut std::process::Child,
    ) -> std::io::Result<Option<std::process::ExitStatus>>,
    mut clock: impl FnMut() -> std::time::Instant,
) -> Result<Captured, RunError> {
    use std::io::Read;
    use std::sync::atomic::Ordering;
    use std::sync::mpsc::{RecvTimeoutError, TryRecvError, sync_channel};
    use std::time::Instant;

    /// How often the flags and the child are looked at.
    const SLICE: Duration = Duration::from_millis(20);
    /// Output still on the pipe after the command ended is waited for this long.
    const GRACE: Duration = Duration::from_millis(150);

    let (program, args) = argv
        .split_first()
        .ok_or_else(|| RunError::Spawn("empty command".into()))?;
    let mut cmd = std::process::Command::new(program);
    cmd.args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    if let Some((options, _)) = &side {
        cmd.stderr(std::process::Stdio::piped());
        if let Some(dir) = &options.cwd {
            cmd.current_dir(dir);
        }
        for (name, value) in &options.env {
            match value {
                Some(v) => cmd.env(name, v),
                None => cmd.env_remove(name),
            };
        }
    }
    // its own group, so the kill reaches what the command started
    #[cfg(unix)]
    if side.is_some() {
        // a plugin's: a session of its own too, so that one that asks on
        // `/dev/tty` (ssh, sudo) fails, instead of stopping (SIGTTIN) with its
        // question over the screen. The group's number is the pid as well.
        // (`process_group` before this would make `setsid` fail)
        // SAFETY: `setsid` may be called between fork and exec, and nothing
        // else is done there.
        unsafe {
            std::os::unix::process::CommandExt::pre_exec(&mut cmd, || {
                libc::setsid();
                Ok(())
            });
        }
    } else {
        std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
    }
    // it runs because the cursor moved: the file may have gone to the cloud
    // since it was asked about
    #[cfg(target_os = "macos")]
    crate::gitstat::no_downloads::in_child(&mut cmd);
    let spawn_error = |e: std::io::Error| RunError::Spawn(e.to_string());
    #[cfg(not(windows))]
    let mut child = cmd.spawn().map_err(spawn_error)?;
    // the job is closed, ending what is left in it, unless released below
    #[cfg(windows)]
    let (mut child, job) = job::spawn(&mut cmd).map_err(spawn_error)?;
    register_live(child.id());
    let _live = Live(child.id());
    let to_the_end = side.as_ref().is_some_and(|(o, _)| o.to_the_end);
    if let (Some((_, to)), Some(stderr)) = (side, child.stderr.take()) {
        std::thread::spawn(move || first_line(stderr, to));
    }
    let deadline = clock() + timeout;
    let mut stdout = child.stdout.take().expect("stdout is piped");
    let (tx, rx) = sync_channel::<Vec<u8>>(8);
    // Never joined: a grandchild holding the pipe must not hold us.
    std::thread::spawn(move || {
        let mut buf = [0u8; 8192];
        while let Ok(n) = stdout.read(&mut buf) {
            if n == 0 || tx.send(buf[..n].to_vec()).is_err() {
                break;
            }
        }
    });
    // (the thread ends, and `tx` with it, when nobody holds the pipe). A
    // child that is reaped is signalled once, for what it left in its group,
    // and not until this: only a member keeps the group's number from being
    // given to another.
    let closed = || loop {
        match rx.try_recv() {
            Ok(_) => {}
            Err(e) => break e == TryRecvError::Disconnected,
        }
    };
    let mut bytes: Vec<u8> = Vec::new();
    let mut newlines = 0;
    let mut truncated = false;
    let mut eof = false;
    let mut status = None;
    let mut grace_ends: Option<Instant> = None;
    loop {
        let now = clock();
        if cancel.load(Ordering::SeqCst) {
            kill(&mut child, || status.is_some() || closed());
            return Err(RunError::Cancelled);
        }
        if now >= deadline {
            kill(&mut child, || status.is_some() || closed());
            return Err(RunError::Timeout);
        }
        if status.is_none() {
            match try_wait(&mut child) {
                Ok(Some(st)) => {
                    status = Some(st);
                    grace_ends = Some(now + GRACE);
                }
                Ok(None) => {}
                Err(e) => {
                    kill(&mut child, closed);
                    return Err(RunError::Spawn(e.to_string()));
                }
            }
        }
        if status.is_some() && (eof || grace_ends.is_some_and(|g| now >= g)) {
            break;
        }
        if truncated && !to_the_end {
            break;
        }
        let slice = deadline.saturating_duration_since(now).min(SLICE);
        if eof {
            // only the exit is awaited
            std::thread::sleep(slice.min(Duration::from_millis(5)));
            continue;
        }
        match rx.recv_timeout(slice) {
            // only read, so that it does not wait on a full pipe
            Ok(_) if truncated => {}
            Ok(chunk) => {
                // where the last wanted line ends; past it, the rest is cut
                let mut cut_at = chunk.len();
                for (i, b) in chunk.iter().enumerate() {
                    if *b != b'\n' {
                        continue;
                    }
                    newlines += 1;
                    if newlines == caps.max_lines {
                        cut_at = i + 1;
                    } else if newlines > caps.max_lines {
                        truncated = true;
                        break;
                    }
                }
                let keep = if truncated { cut_at } else { chunk.len() };
                bytes.extend_from_slice(&chunk[..keep]);
                if bytes.len() > caps.max_bytes {
                    bytes.truncate(caps.max_bytes);
                    truncated = true;
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => eof = true,
        }
    }
    if truncated && !to_the_end {
        kill(&mut child, || status.is_some() || closed());
        return Ok(Captured { bytes, truncated });
    }
    let status = status.expect("the loop ends with the exit seen");
    #[cfg(windows)]
    if let Some(job) = job {
        job.release();
    }
    if !status.success() {
        return Err(RunError::Exit(status.code()));
    }
    if bytes.iter().all(|b| b.is_ascii_whitespace()) {
        return Err(RunError::Empty);
    }
    Ok(Captured { bytes, truncated })
}

/// Kills the child and what it started (on unix until `closed`, see
/// [`crate::session::kill_group`]), and reaps the child.
fn kill(child: &mut std::process::Child, closed: impl Fn() -> bool) {
    #[cfg(unix)]
    crate::session::kill_group(child, Duration::from_millis(200), closed);
    #[cfg(not(unix))]
    let _ = closed;
    kill_pids(&[child.id()]);
    let _ = child.kill();
    let _ = child.wait();
}

/// Runs the hook on `file` into coloured lines. Blocks.
pub fn run(hook: &Hook, file: &Path, cancel: &AtomicBool) -> Result<Preview, RunError> {
    let c = run_argv(&hook.argv(file), hook.timeout, Caps::DEFAULT, cancel)?;
    styled(&c.bytes, c.truncated, MAX_OUTPUT_LINES)
}

/// What a command printed, as coloured lines of which `most` are kept.
/// `cut`: the output was cut before.
pub(crate) fn styled(bytes: &[u8], cut: bool, most: usize) -> Result<Preview, RunError> {
    let mut text = String::from_utf8_lossy(bytes).into_owned();
    if cut {
        // a cut inside a character leaves a replacement mark at the end
        while text.ends_with('\u{FFFD}') {
            text.pop();
        }
    }
    let mut lines = crate::ansi::parse_lines(&text);
    // only escapes and blanks: nothing to show
    if lines
        .iter()
        .all(|l| crate::ansi::plain(l).trim().is_empty())
    {
        return Err(RunError::Empty);
    }
    let mut truncated = cut;
    if lines.len() > most {
        lines.truncate(most);
        truncated = true;
    }
    Ok(Preview::Styled { lines, truncated })
}

/// What [`preview`] made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookPreview {
    pub preview: Preview,
    /// The hook did not give the output (the built-in preview is shown, or
    /// the result is stale): such a result is not cached, so a transient
    /// failure is tried again on the next visit.
    pub failed: bool,
}

/// The hook's preview, or `fallback()` with a note on top when it fails.
pub fn preview(
    hook: &Hook,
    file: &Path,
    cancel: &AtomicBool,
    fallback: impl FnOnce() -> Preview,
) -> HookPreview {
    match run(hook, file, cancel) {
        Ok(preview) => HookPreview {
            preview,
            failed: false,
        },
        Err(RunError::Cancelled) => HookPreview {
            preview: Preview::Error(crate::i18n::t("취소됨", "Cancelled").into()),
            failed: true,
        },
        Err(e) => HookPreview {
            preview: with_note(fallback(), &failure_note(hook, &e)),
            failed: true,
        },
    }
}

/// One line saying why the hook was not used.
pub fn failure_note(hook: &Hook, err: &RunError) -> String {
    let p = hook.program();
    match err {
        RunError::Exit(Some(c)) => crate::tr!(
            "미리보기 명령 실패: {p} (exit {c})",
            "Preview command failed: {p} (exit {c})"
        ),
        RunError::Exit(None) => crate::tr!(
            "미리보기 명령 실패: {p} (시그널로 종료)",
            "Preview command failed: {p} (killed by a signal)"
        ),
        RunError::Timeout => crate::tr!(
            "미리보기 명령 시간 초과: {p} ({}ms)",
            "Preview command timed out: {p} ({}ms)",
            hook.timeout.as_millis()
        ),
        RunError::Spawn(e) => crate::tr!(
            "미리보기 명령을 실행할 수 없음: {p} ({e})",
            "Preview command could not start: {p} ({e})"
        ),
        RunError::Cancelled => crate::i18n::t("취소됨", "Cancelled").to_string(),
        RunError::Empty => crate::tr!(
            "미리보기 명령 출력 없음: {p}",
            "Preview command printed nothing: {p}"
        ),
    }
}

/// Puts `note` above a text preview (other kinds say enough themselves).
pub fn with_note(p: Preview, note: &str) -> Preview {
    match p {
        Preview::Text {
            mut lines,
            truncated,
        } => {
            lines.insert(0, note.to_string());
            Preview::Text { lines, truncated }
        }
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(ext: &[&str], glob: Option<&str>, cmd: &str) -> HookRule {
        HookRule {
            ext: (!ext.is_empty()).then(|| ext.iter().map(|s| s.to_string()).collect()),
            glob: glob.map(String::from),
            cmd: Some(cmd.into()),
            timeout_ms: None,
        }
    }

    fn table(rules: Vec<HookRule>) -> PreviewHooks {
        let (t, w) = PreviewHooks::from_rules(rules);
        assert!(w.is_empty(), "{w:?}");
        t
    }

    fn from_toml(text: &str) -> (PreviewHooks, Vec<String>) {
        let v: toml::Value = toml::from_str(text).unwrap();
        resolve(v.get("preview"))
    }

    // ---- config ----

    #[test]
    fn valid_rules_are_read_with_a_default_timeout() {
        let (t, w) = from_toml(
            r#"
[[preview]]
ext = ["json", ".JSONL"]
cmd = "jq -C . {file}"
timeout_ms = 1500
[[preview]]
glob = "*.log"
cmd = "tail -n 50 {file}"
"#,
        );
        assert!(w.is_empty(), "{w:?}");
        assert_eq!(t.len(), 2);
        let a = t.find(Path::new("/x/a.json")).unwrap();
        assert_eq!(a.timeout(), Duration::from_millis(1500));
        assert_eq!(a.program(), "jq");
        let b = t.find(Path::new("/x/b.log")).unwrap();
        assert_eq!(b.timeout(), Duration::from_millis(DEFAULT_TIMEOUT_MS));
        assert_ne!(a.id(), b.id());
    }

    #[test]
    fn no_rules_is_silent() {
        let (t, w) = resolve(None);
        assert!(t.is_empty() && w.is_empty());
        let (t, w) = from_toml("x = 1");
        assert!(t.is_empty() && w.is_empty());
    }

    #[test]
    fn a_bad_rule_warns_and_is_dropped_but_the_good_ones_stay() {
        let (t, w) = from_toml(
            r#"
[[preview]]
ext = ["a"]
[[preview]]
cmd = "cat {file}"
[[preview]]
ext = []
cmd = "cat"
[[preview]]
ext = ["b"]
cmd = "   "
[[preview]]
ext = ["c"]
cmd = "cat 'unclosed"
[[preview]]
glob = "[abc"
cmd = "cat"
[[preview]]
ext = ["ok"]
cmd = "cat {file}"
"#,
        );
        assert_eq!(t.len(), 1, "{w:?}");
        assert!(t.find(Path::new("x.ok")).is_some());
        assert_eq!(w.len(), 6, "{w:?}");
        assert!(w.iter().all(|m| m.contains("preview")), "{w:?}");
    }

    #[test]
    fn a_bad_timeout_warns_and_uses_the_default() {
        for bad in ["0", "-5", "999999999", "30001"] {
            let (t, w) = from_toml(&format!(
                "[[preview]]\next = [\"a\"]\ncmd = \"cat\"\ntimeout_ms = {bad}\n"
            ));
            assert_eq!(w.len(), 1, "{bad}: {w:?}");
            assert_eq!(
                t.find(Path::new("x.a")).unwrap().timeout(),
                Duration::from_millis(DEFAULT_TIMEOUT_MS),
                "{bad}"
            );
        }
        let (t, w) = from_toml("[[preview]]\next = [\"a\"]\ncmd = \"cat\"\ntimeout_ms = 30000\n");
        assert!(w.is_empty());
        assert_eq!(
            t.find(Path::new("x.a")).unwrap().timeout().as_millis(),
            30000
        );
    }

    #[test]
    fn a_wrongly_typed_field_drops_only_that_rule() {
        let (t, w) = from_toml(
            r#"
[[preview]]
ext = "json"
cmd = "cat"
[[preview]]
ext = ["a"]
cmd = "cat"
timeout_ms = "soon"
[[preview]]
ext = ["z"]
cmd = "cat"
"#,
        );
        assert_eq!(t.len(), 1);
        assert_eq!(w.len(), 2, "{w:?}");
        let (t, w) = resolve(Some(&toml::Value::String("x".into())));
        assert!(t.is_empty());
        assert_eq!(w.len(), 1);
        let (t, w) = from_toml("preview = [1, 2]");
        assert!(t.is_empty());
        assert_eq!(w.len(), 2, "{w:?}");
    }

    #[test]
    fn an_unknown_key_warns_but_keeps_the_rule() {
        let (t, w) =
            from_toml("[[preview]]\next = [\"a\"]\ncmd = \"cat\"\ntimout_ms = 100\nextt = 1\n");
        assert_eq!(t.len(), 1);
        assert_eq!(w.len(), 1, "{w:?}");
        assert!(w[0].contains("timout_ms") && w[0].contains("extt"), "{w:?}");
    }

    #[test]
    fn windows_refuses_batch_files_but_unix_does_not() {
        let rules = |cmd: &str| vec![rule(&["x"], None, cmd)];
        for cmd in [
            "tools/jq.CMD {file}",
            "bat.bat -x {file}",
            "'a b/c.cmd' {file}",
        ] {
            let (t, w) = PreviewHooks::from_rules_on(rules(cmd), true);
            assert!(t.is_empty() && w.len() == 1, "{cmd}: {w:?}");
            let (t, w) = PreviewHooks::from_rules_on(rules(cmd), false);
            assert!(t.len() == 1 && w.is_empty(), "{cmd}: {w:?}");
        }
        let (t, w) = PreviewHooks::from_rules_on(rules("tools/jq.exe {file}"), true);
        assert!(t.len() == 1 && w.is_empty(), "{w:?}");
        let (t, w) = PreviewHooks::from_rules_on(rules("jq {file}"), true);
        assert!(t.len() == 1 && w.is_empty(), "{w:?}");
    }

    #[test]
    fn taking_the_pids_to_signal_empties_the_list() {
        let list = std::sync::Mutex::new(vec![4_000_000_002, 4_000_000_003]);
        assert_eq!(take_pids(&list), [4_000_000_002, 4_000_000_003]);
        assert!(take_pids(&list).is_empty(), "nothing is signalled twice");
    }

    #[test]
    fn the_live_registry_holds_pids_until_they_leave() {
        register_live(4_000_000_001);
        assert!(live_snapshot().contains(&4_000_000_001));
        unregister_live(4_000_000_001);
        assert!(!live_snapshot().contains(&4_000_000_001));
    }

    // ---- matching ----

    #[test]
    fn the_first_matching_rule_in_config_order_wins() {
        let t = table(vec![
            rule(&["json"], None, "first {file}"),
            rule(&[], Some("*.json"), "second {file}"),
            rule(&[], Some("data.*"), "third {file}"),
        ]);
        assert_eq!(t.find(Path::new("/p/a.json")).unwrap().program(), "first");
        let t = table(vec![
            rule(&[], Some("data.*"), "glob {file}"),
            rule(&["json"], None, "ext {file}"),
        ]);
        assert_eq!(t.find(Path::new("/p/data.json")).unwrap().program(), "glob");
        assert_eq!(t.find(Path::new("/p/other.json")).unwrap().program(), "ext");
    }

    #[test]
    fn extensions_ignore_case_and_need_a_name_before_the_dot() {
        let t = table(vec![rule(&["JSON"], None, "jq {file}")]);
        assert!(t.find(Path::new("/p/A.Json")).is_some());
        assert!(t.find(Path::new("/p/a.json.bak")).is_none());
        assert!(t.find(Path::new("/p/.json")).is_none());
        assert!(t.find(Path::new("/p/한글.json")).is_some());
        assert!(t.find(Path::new("/p/")).is_none());
    }

    #[test]
    fn globs_match_the_file_name_not_the_folders() {
        let t = table(vec![rule(&[], Some("*.log"), "tail {file}")]);
        assert!(t.find(Path::new("/p.log/x.log")).is_some());
        assert!(t.find(Path::new("/p.log/x.txt")).is_none());
        assert!(
            t.find(Path::new("/p/x.LOG")).is_none(),
            "glob is case-sensitive"
        );
    }

    #[test]
    fn a_rule_with_both_ext_and_glob_matches_either() {
        let t = table(vec![rule(&["md"], Some("README*"), "glow {file}")]);
        assert!(t.find(Path::new("a.md")).is_some());
        assert!(t.find(Path::new("README")).is_some());
        assert!(t.find(Path::new("a.txt")).is_none());
    }

    // ---- argv ----

    fn argv_of(cmd: &str, file: &Path) -> Vec<OsString> {
        let t = table(vec![rule(&["x"], None, cmd)]);
        t.find(Path::new("a.x")).unwrap().argv(file)
    }

    fn os(v: &[&str]) -> Vec<OsString> {
        v.iter().map(OsString::from).collect()
    }

    #[test]
    fn the_file_is_one_argument_whatever_its_name_holds() {
        for name in [
            "/p/a b  c.x",
            "/p/it's \"q\".x",
            "/p/한글 파일.x",
            "/p/a;rm -rf ~ $(x) `y` &|.x",
            "/p/line\nbreak.x",
            "/p/*.x",
        ] {
            let a = argv_of("jq -C . {file}", Path::new(name));
            assert_eq!(a, os(&["jq", "-C", ".", name]), "{name:?}");
        }
    }

    #[test]
    fn a_leading_dash_is_kept_whole_and_a_relative_one_gets_dot_slash() {
        assert_eq!(
            argv_of("cat {file}", Path::new("/p/-rf.x")),
            os(&["cat", "/p/-rf.x"])
        );
        assert_eq!(
            argv_of("cat {file}", Path::new("-rf.x")),
            os(&["cat", "./-rf.x"])
        );
    }

    #[test]
    fn a_double_dash_is_only_passed_when_the_template_has_it() {
        assert_eq!(
            argv_of("cat -- {file}", Path::new("/p/a.x")),
            os(&["cat", "--", "/p/a.x"])
        );
        assert_eq!(
            argv_of("cat {file}", Path::new("/p/a.x")),
            os(&["cat", "/p/a.x"])
        );
    }

    #[test]
    fn without_a_placeholder_the_file_is_appended_and_words_may_embed_it() {
        assert_eq!(
            argv_of("pdftotext -layout", Path::new("/p/a b.x")),
            os(&["pdftotext", "-layout", "/p/a b.x"])
        );
        assert_eq!(
            argv_of("tool --in={file} --x", Path::new("/p/a b.x")),
            os(&["tool", "--in=/p/a b.x", "--x"])
        );
        assert_eq!(
            argv_of("sh -c 'cat \"$1\"' _ {file}", Path::new("/p/a.x")),
            os(&["sh", "-c", "cat \"$1\"", "_", "/p/a.x"])
        );
    }

    #[test]
    fn argv_building_does_not_depend_on_the_platform() {
        let a = argv_of(
            "bat --color=always {file}",
            Path::new(r"C:\Users\a b\한 글.x"),
        );
        assert_eq!(a, os(&["bat", "--color=always", r"C:\Users\a b\한 글.x"]));
    }

    // ---- running ----

    #[test]
    fn a_failure_note_names_the_program_and_the_reason() {
        let t = table(vec![rule(&["x"], None, "jq -C . {file}")]);
        let h = t.find(Path::new("a.x")).unwrap();
        assert!(failure_note(h, &RunError::Exit(Some(5))).contains("jq"));
        assert!(failure_note(h, &RunError::Exit(Some(5))).contains('5'));
        assert!(failure_note(h, &RunError::Spawn("not found".into())).contains("not found"));
        assert!(!failure_note(h, &RunError::Timeout).is_empty());
        assert!(!failure_note(h, &RunError::Empty).is_empty());
    }

    #[test]
    fn a_note_goes_above_a_text_preview_only() {
        let text = Preview::Text {
            lines: vec!["a".into()],
            truncated: false,
        };
        assert_eq!(
            with_note(text, "NOTE"),
            Preview::Text {
                lines: vec!["NOTE".into(), "a".into()],
                truncated: false
            }
        );
        assert_eq!(with_note(Preview::Empty, "NOTE"), Preview::Empty);
    }

    #[cfg(unix)]
    mod real {
        use super::*;
        use std::os::unix::ffi::OsStrExt;
        use std::path::PathBuf;
        use std::time::Instant;

        /// A hook that runs `sh <script> <file>`.
        fn script_hook(dir: &Path, body: &str, timeout_ms: i64) -> (Hook, PathBuf) {
            let s = dir.join("stub.sh");
            std::fs::write(&s, body).unwrap();
            let file = dir.join("in put.x");
            std::fs::write(&file, "data").unwrap();
            let mut r = rule(&["x"], None, &format!("sh '{}' {{file}}", s.display()));
            r.timeout_ms = Some(timeout_ms);
            (table(vec![r]).find(&file).unwrap().clone(), file)
        }

        fn lines_of(p: &Preview) -> Vec<String> {
            match p {
                Preview::Styled { lines, .. } => lines.iter().map(crate::ansi::plain).collect(),
                other => panic!("not styled: {other:?}"),
            }
        }

        #[test]
        fn coloured_output_becomes_styled_lines_and_gets_the_file_as_one_argument() {
            let d = tempfile::tempdir().unwrap();
            let (h, file) = script_hook(
                d.path(),
                "printf '\\033[1;31mred\\033[0m\\n%s\\n' \"$1\"\n",
                2000,
            );
            let p = run(&h, &file, &AtomicBool::new(false)).unwrap();
            let Preview::Styled { lines, truncated } = &p else {
                panic!("{p:?}")
            };
            assert!(!truncated);
            assert_eq!(lines[0].spans[0].content, "red");
            assert_eq!(lines[0].spans[0].style.fg, Some(ratatui::style::Color::Red));
            assert_eq!(
                lines[1].spans[0].content.as_bytes(),
                file.as_os_str().as_bytes()
            );
        }

        #[test]
        fn a_command_that_outlives_its_timeout_is_killed() {
            let d = tempfile::tempdir().unwrap();
            let marker = d.path().join("done");
            let (h, file) = script_hook(
                d.path(),
                &format!("sleep 5\ntouch '{}'\n", marker.display()),
                200,
            );
            let t = Instant::now();
            assert_eq!(
                run(&h, &file, &AtomicBool::new(false)),
                Err(RunError::Timeout)
            );
            assert!(t.elapsed() < Duration::from_secs(3), "{:?}", t.elapsed());
            std::thread::sleep(Duration::from_millis(300));
            assert!(!marker.exists(), "the whole process group is killed");
        }

        #[test]
        fn output_past_the_caps_is_cut_and_the_child_killed() {
            let d = tempfile::tempdir().unwrap();
            let argv = os(&["yes", "abcdefghij"]);
            let t = Instant::now();
            let c = run_argv(
                &argv,
                Duration::from_secs(5),
                Caps {
                    max_bytes: 1000,
                    max_lines: 10_000,
                },
                &AtomicBool::new(false),
            )
            .unwrap();
            assert!(c.truncated);
            assert!(c.bytes.len() <= 1000, "{}", c.bytes.len());
            assert!(t.elapsed() < Duration::from_secs(3));
            let c = run_argv(
                &argv,
                Duration::from_secs(5),
                Caps {
                    max_bytes: 1 << 20,
                    max_lines: 7,
                },
                &AtomicBool::new(false),
            )
            .unwrap();
            assert!(c.truncated);
            assert!(c.bytes.iter().filter(|&&b| b == b'\n').count() <= 8);
            drop(d);
        }

        #[test]
        fn a_flood_of_lines_is_capped_in_the_preview() {
            let d = tempfile::tempdir().unwrap();
            let (h, file) = script_hook(d.path(), "exec yes line\n", 5000);
            let p = run(&h, &file, &AtomicBool::new(false)).unwrap();
            let Preview::Styled { lines, truncated } = &p else {
                panic!("{p:?}")
            };
            assert!(truncated);
            assert!(lines.len() <= MAX_OUTPUT_LINES);
            assert!(lines.len() > 100);
        }

        #[test]
        fn a_failing_command_falls_back_with_a_note() {
            let d = tempfile::tempdir().unwrap();
            let (h, file) = script_hook(d.path(), "echo partial\nexit 5\n", 2000);
            assert_eq!(
                run(&h, &file, &AtomicBool::new(false)),
                Err(RunError::Exit(Some(5)))
            );
            let p = preview(&h, &file, &AtomicBool::new(false), || Preview::Text {
                lines: vec!["built-in".into()],
                truncated: false,
            });
            assert!(p.failed);
            let Preview::Text { lines, .. } = p.preview else {
                panic!()
            };
            assert_eq!(lines.len(), 2);
            assert!(
                lines[0].contains("sh") && lines[0].contains('5'),
                "{lines:?}"
            );
            assert_eq!(lines[1], "built-in");
        }

        #[test]
        fn a_missing_program_falls_back_and_empty_output_counts_as_failure() {
            let t = table(vec![rule(
                &["x"],
                None,
                "/nonexistent/hdir-previewer {file}",
            )]);
            let h = t.find(Path::new("a.x")).unwrap();
            assert!(matches!(
                run(h, Path::new("/tmp/a.x"), &AtomicBool::new(false)),
                Err(RunError::Spawn(_))
            ));
            let d = tempfile::tempdir().unwrap();
            let (h, file) = script_hook(d.path(), "exit 0\n", 2000);
            assert_eq!(
                run(&h, &file, &AtomicBool::new(false)),
                Err(RunError::Empty)
            );
        }

        #[test]
        fn output_of_only_control_bytes_counts_as_empty() {
            let d = tempfile::tempdir().unwrap();
            let (h, file) = script_hook(
                d.path(),
                "printf '\\033[31m\\033[0m\\n\\033]0;t\\007\\n'\n",
                2000,
            );
            assert_eq!(
                run(&h, &file, &AtomicBool::new(false)),
                Err(RunError::Empty)
            );
        }

        #[test]
        fn a_cancelled_run_kills_the_child_at_once() {
            let d = tempfile::tempdir().unwrap();
            let (h, file) = script_hook(d.path(), "sleep 10\n", 20_000);
            let cancel = std::sync::Arc::new(AtomicBool::new(false));
            let c2 = std::sync::Arc::clone(&cancel);
            let t = Instant::now();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(150));
                c2.store(true, std::sync::atomic::Ordering::SeqCst);
            });
            assert_eq!(run(&h, &file, &cancel), Err(RunError::Cancelled));
            assert!(t.elapsed() < Duration::from_secs(3), "{:?}", t.elapsed());
            let p = preview(&h, &file, &cancel, || Preview::Empty);
            assert!(
                p.failed && matches!(p.preview, Preview::Error(_)),
                "no fallback read"
            );
        }

        #[test]
        fn a_child_that_left_a_grandchild_on_the_pipe_does_not_hold_the_worker() {
            let d = tempfile::tempdir().unwrap();
            let (h, file) = script_hook(d.path(), "sleep 5 &\necho hi\nexit 0\n", 4000);
            let t = Instant::now();
            let p = run(&h, &file, &AtomicBool::new(false)).unwrap();
            assert_eq!(lines_of(&p), ["hi"]);
            assert!(t.elapsed() < Duration::from_secs(3), "{:?}", t.elapsed());
        }

        #[test]
        fn a_live_child_is_registered_and_forgotten_when_it_ends() {
            let d = tempfile::tempdir().unwrap();
            let pidfile = d.path().join("pid");
            let (h, file) = script_hook(
                d.path(),
                &format!("echo $$ > '{}'\nsleep 10\n", pidfile.display()),
                20_000,
            );
            let cancel = std::sync::Arc::new(AtomicBool::new(false));
            let (c2, h2, f2) = (std::sync::Arc::clone(&cancel), h.clone(), file.clone());
            let worker = std::thread::spawn(move || run(&h2, &f2, &c2));
            let pid = loop {
                if let Some(n) = std::fs::read_to_string(&pidfile)
                    .ok()
                    .and_then(|t| t.trim().parse::<u32>().ok())
                {
                    break n;
                }
                std::thread::sleep(Duration::from_millis(5));
            };
            // (the child may be faster than the thread that notes its pid)
            let since = Instant::now();
            while !live_snapshot().contains(&pid) {
                assert!(since.elapsed() < Duration::from_secs(10), "not registered");
                std::thread::sleep(Duration::from_millis(2));
            }
            cancel.store(true, std::sync::atomic::Ordering::SeqCst);
            assert_eq!(worker.join().unwrap(), Err(RunError::Cancelled));
            assert!(!live_snapshot().contains(&pid));
        }

        #[test]
        fn kill_pids_kills_the_whole_group_of_a_child() {
            use std::os::unix::process::CommandExt;
            let mut c = std::process::Command::new("sleep")
                .arg("30")
                .process_group(0)
                .spawn()
                .unwrap();
            kill_pids(&[c.id()]);
            let st = c.wait().unwrap();
            assert!(!st.success());
        }

        #[test]
        fn a_failing_try_wait_ends_and_reaps_the_child_and_shows_the_error() {
            let d = tempfile::tempdir().unwrap();
            let (h, file) = script_hook(d.path(), "sleep 30\n", 20_000);
            let mut pid = 0;
            let err = run_argv_with(
                &h.argv(&file),
                h.timeout(),
                Caps::DEFAULT,
                &AtomicBool::new(false),
                |child| {
                    pid = child.id();
                    Err(std::io::Error::other("wait broke"))
                },
                Instant::now,
            )
            .unwrap_err();
            assert_eq!(err, RunError::Spawn("wait broke".into()));
            assert!(failure_note(&h, &err).contains("wait broke"));
            // a zombie would still take signal 0: only a reaped child is gone
            // SAFETY: signal 0 only asks whether the process exists
            let gone = unsafe { libc::kill(pid as i32, 0) } == -1;
            assert!(gone, "child {pid} was not ended and reaped");
            assert!(!live_snapshot().contains(&pid));
        }

        #[test]
        fn hostile_output_is_neutralised() {
            let d = tempfile::tempdir().unwrap();
            let (h, file) = script_hook(
                d.path(),
                "printf 'a\\033]0;t\\007b\\033[2J\\033[5;5Hc\\033[31'\n",
                2000,
            );
            assert_eq!(
                lines_of(&run(&h, &file, &AtomicBool::new(false)).unwrap()),
                ["abc"]
            );
        }
    }

    /// The command opens the file itself, after the last question about it.
    /// In a process of its own that may download, as the test's own may have
    /// started without.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_hook_downloads_nothing() {
        unsafe extern "C" {
            fn setiopolicy_np(t: libc::c_int, s: libc::c_int, p: libc::c_int) -> libc::c_int;
        }
        const STAGE: &str = "HDIR_TEST_HOOK_IOPOLICY";
        let exe = std::env::current_exe().unwrap();
        if std::env::var_os(STAGE).is_none() {
            let name = "preview_hook::tests::a_hook_downloads_nothing";
            let mut c = std::process::Command::new(exe);
            let out = c.args(["--exact", name, "--nocapture"]).env(STAGE, "1");
            let out = out.output().unwrap();
            assert!(out.status.success(), "{out:?}");
            let text = String::from_utf8_lossy(&out.stdout).into_owned();
            assert!(text.contains("1 passed"), "{text}");
            return;
        }
        // SAFETY: a plain call with constants of sys/resource.h.
        assert_eq!(unsafe { setiopolicy_np(3, 0, 2) }, 0);
        // (that test prints the policy when it is started this way)
        let argv = [
            "env".into(),
            "HDIR_TEST_IOPOLICY=child".into(),
            exe.into_os_string(),
            "--exact".into(),
            "gitstat::tests::a_child_downloads_nothing_and_hdir_keeps_its_policy".into(),
            "--nocapture".into(),
        ];
        let wait = Duration::from_secs(60);
        let c = run_argv(&argv, wait, Caps::DEFAULT, &AtomicBool::new(false)).unwrap();
        let out = String::from_utf8_lossy(&c.bytes).into_owned();
        assert!(out.contains("policy=1"), "{out}");
    }
}

#[cfg(all(test, unix))]
mod run_in_tests {
    use super::*;
    use std::sync::Arc;

    fn sh(script: &str, options: &Options) -> Result<Captured, Failed> {
        let argv: Vec<OsString> = ["/bin/sh", "-c", script].map(OsString::from).to_vec();
        let timeout = Duration::from_secs(20);
        run_in(
            &argv,
            timeout,
            Caps::DEFAULT,
            &AtomicBool::new(false),
            options,
        )
    }

    #[test]
    fn folder_environment_and_the_first_line_of_stderr() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().canonicalize().unwrap();
        let options = Options {
            cwd: Some(dir.clone()),
            env: vec![
                ("HDIR_TEST_A".into(), Some("a b".into())),
                ("HOME".into(), None),
            ],
            ..Options::default()
        };
        let out = sh("pwd -P; echo \"$HDIR_TEST_A/${HOME-none}\"", &options).unwrap();
        let want = format!("{}\na b/none\n", dir.display());
        assert_eq!(out.bytes, want.as_bytes());
        // more on stderr than a pipe holds does not stop the command
        let noisy = "echo first >&2; head -c 300000 /dev/zero >&2; echo ok";
        assert_eq!(sh(noisy, &options).unwrap().bytes, b"ok\n");
        let failed = sh("printf 'why not\\nmore\\n' >&2; exit 3", &options).unwrap_err();
        assert_eq!(failed.error, RunError::Exit(Some(3)));
        assert_eq!(failed.stderr.as_deref(), Some("why not"));
        // (`aws` begins with an empty line)
        let failed = sh(
            "printf '\\n \\r\\n\\nwhy not\\nmore\\n' >&2; exit 3",
            &options,
        );
        assert_eq!(failed.unwrap_err().stderr.as_deref(), Some("why not"));
        let failed = sh("printf '\\n\\n' >&2; exit 4", &options).unwrap_err();
        assert_eq!(failed.stderr, None);
        let failed = sh("exit 4", &options).unwrap_err();
        assert_eq!(failed.stderr, None);
    }

    #[test]
    fn it_runs_in_a_session_of_its_own_and_a_cancel_ends_what_it_started() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().to_path_buf();
        let options = Options {
            cwd: Some(dir.clone()),
            ..Options::default()
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let stop = cancel.clone();
        let running = std::thread::spawn(move || {
            let script = "sleep 30 & echo $! > child; echo $$ > pid; wait";
            let argv: Vec<OsString> = ["/bin/sh", "-c", script].map(OsString::from).to_vec();
            let timeout = Duration::from_secs(20);
            run_in(&argv, timeout, Caps::DEFAULT, &stop, &options)
        });
        let number = |name: &str| {
            let text = std::fs::read_to_string(dir.join(name)).ok()?;
            text.trim().parse::<i32>().ok()
        };
        let until = |done: &dyn Fn() -> bool| {
            let end = std::time::Instant::now() + Duration::from_secs(10);
            while !done() {
                assert!(std::time::Instant::now() < end, "timed out");
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        until(&|| number("pid").is_some() && number("child").is_some());
        let (pid, child) = (number("pid").unwrap(), number("child").unwrap());
        // SAFETY: plain syscall
        assert_eq!(unsafe { libc::getsid(pid) }, pid, "no session of its own");
        cancel.store(true, std::sync::atomic::Ordering::SeqCst);
        let failed = running.join().unwrap().unwrap_err();
        assert_eq!(failed.error, RunError::Cancelled);
        // (a container without an init keeps the dead one as a zombie)
        let zombie = || {
            std::fs::read_to_string(format!("/proc/{child}/stat"))
                .is_ok_and(|s| s.rsplit(')').next().is_some_and(|s| s.starts_with(" Z")))
        };
        // SAFETY: signal 0 sends nothing
        until(&|| zombie() || unsafe { libc::kill(child, 0) } != 0);
    }
}
