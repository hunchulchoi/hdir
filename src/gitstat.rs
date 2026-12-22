//! Git status badges for the panels (local folders only): the command is
//! built and its `-z` output parsed by pure functions; running it is one
//! small step with a timeout. See [`crate::fetcher`] for how the answer
//! reaches the screen.

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::fetcher::{Fetched, Provider};

/// How long one git process may take before it is killed.
pub const TIMEOUT: Duration = Duration::from_secs(2);

/// The most output of git that is read; the rest is cut (the ignored
/// entries come last).
pub const OUTPUT_CAP: usize = 8 * 1024 * 1024;

/// After a git process timed out for a folder or repository, it is left
/// alone this long.
pub const BACKOFF: Duration = Duration::from_secs(60);

/// How long what was learned about a folder (repository or not, safe or
/// not) is believed.
pub const VERDICT_TTL: Duration = Duration::from_secs(30);

/// What git says about one entry of a folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Badge {
    /// Changed in the work tree (not yet staged).
    Modified,
    /// Changes staged in the index.
    Staged,
    /// Renamed or copied (staged).
    Renamed,
    Untracked,
    /// Unmerged paths.
    Conflicted,
    Ignored,
    /// A folder with changes inside.
    Contains,
}

impl Badge {
    /// The one character shown in the row.
    pub fn marker(self) -> char {
        match self {
            Badge::Modified => 'M',
            Badge::Staged => '+',
            Badge::Renamed => 'R',
            Badge::Untracked => '?',
            Badge::Conflicted => '!',
            Badge::Ignored => '·',
            Badge::Contains => '●',
        }
    }
}

/// Arguments of the probe: is `dir` in a work tree, and where in it.
pub fn probe_args(dir: &Path) -> Vec<OsString> {
    let mut a = base_args(dir);
    a.extend(
        [
            "rev-parse",
            "--is-inside-work-tree",
            "--show-prefix",
            "--show-toplevel",
        ]
        .map(OsString::from),
    );
    a
}

/// Arguments that list every configuration key with the scope it comes
/// from (includes followed: the keys they pull in are listed too).
pub fn config_args(dir: &Path) -> Vec<OsString> {
    let mut a = plain_args(dir);
    a.extend(["config", "--show-scope", "--name-only", "--list"].map(OsString::from));
    a
}

/// What a repository's own configuration may hold for it to be browsed:
/// keys that are inert for `git status`. Anything else (a filter driver,
/// a promisor remote, `core.sshCommand`, `lfs.*`, `include*`, `diff.*`,
/// `protocol.*`, `extensions.*`, ...) is refused: naming the harmful keys
/// one by one would never be complete.
fn key_is_inert(key: &str) -> bool {
    let key = key.to_ascii_lowercase();
    let (section, rest) = key.split_once('.').unwrap_or((&key, ""));
    // `section.subsection.variable` (the subsection may hold dots) or
    // `section.variable`
    let (sub, var) = match rest.rsplit_once('.') {
        Some((sub, var)) => (Some(sub), var),
        None => (None, rest),
    };
    match (section, sub, var) {
        ("core", None, v) => matches!(
            v,
            "repositoryformatversion"
                | "filemode"
                | "bare"
                | "logallrefupdates"
                | "ignorecase"
                | "precomposeunicode"
                | "symlinks"
                | "autocrlf"
                | "eol"
                | "safecrlf"
        ),
        ("remote", Some(_), v) => matches!(v, "url" | "fetch" | "pushurl"),
        ("branch", Some(_), v) => matches!(v, "remote" | "merge" | "rebase"),
        ("submodule", Some(_), v) => matches!(v, "url" | "active"),
        ("user", None, v) => matches!(v, "name" | "email"),
        ("init", None, v) => v == "defaultbranch",
        ("pull", None, v) => v == "rebase",
        ("push", None, v) => v == "default",
        ("extensions", None, v) => v == "worktreeconfig",
        ("gui", _, _) | ("color", _, _) => true,
        _ => false,
    }
}

/// Whether the repository's own configuration (local, worktree, or any
/// file it includes) is safe to browse: every key of it is
/// [inert](key_is_inert). `out` is the output of [`config_args`]. The
/// user's global and system settings do not count: they are the user's own.
pub fn config_is_inert(out: &[u8]) -> bool {
    String::from_utf8_lossy(out)
        .lines()
        .filter(|l| !l.is_empty())
        .all(|l| match l.split_once('\t') {
            Some(("system" | "global", _)) => true,
            Some(("local" | "worktree", key)) => key_is_inert(key),
            // Apple's git says this of the settings file it comes with
            // (`credential.helper`, `init.defaultBranch`). As the origin is
            // not told, only keys `status` has no use for: it never asks
            // for credentials
            Some(("unknown", key)) => {
                key_is_inert(key) || key.eq_ignore_ascii_case("credential.helper")
            }
            _ => false,
        })
}

/// Arguments that list the filter drivers defined anywhere, with their scope.
pub fn filters_args(dir: &Path) -> Vec<OsString> {
    let mut a = plain_args(dir);
    a.extend(
        [
            "config",
            "--show-scope",
            "--name-only",
            "--get-regexp",
            "^filter\\.",
        ]
        .map(OsString::from),
    );
    a
}

/// The names of the filter drivers in the output of [`filters_args`]:
/// `filter.<name>.<key>` where the name is what lies between the first and
/// the last dot. `None` when a line is not understood or a name could not
/// be passed on the command line.
pub fn parse_filter_names(out: &[u8]) -> Option<Vec<String>> {
    let mut names = Vec::new();
    for line in String::from_utf8_lossy(out)
        .lines()
        .filter(|l| !l.is_empty())
    {
        let (_scope, key) = line.split_once('\t')?;
        let rest = key.strip_prefix("filter.")?;
        let (name, _var) = rest.rsplit_once('.')?;
        // `-c name=value` splits at the first `=`
        if name.is_empty() || name.contains(['=', '\n', '\r', '\0']) {
            return None;
        }
        if !names.iter().any(|n| n == name) {
            names.push(name.to_string());
        }
    }
    names.sort();
    Some(names)
}

/// What switches the filter drivers `names` off for one git command: with
/// nothing to run, the clean and smudge steps (and `status`, which looks at
/// the content of a file whose stat data changed) run no program, whatever
/// the repository's attributes say.
pub fn neutralize_args(names: &[String]) -> Vec<OsString> {
    let mut a = Vec::new();
    for n in names {
        for setting in ["clean=", "smudge=", "process=", "required=false"] {
            a.push(OsString::from("-c"));
            a.push(OsString::from(format!("filter.{n}.{setting}")));
        }
    }
    a
}

/// Arguments of the status of `dir` and what is below it, with the filter
/// drivers `filters` (see [`parse_filter_names`]) switched off.
pub fn status_args(dir: &Path, filters: &[String]) -> Vec<OsString> {
    let mut a = base_args(dir);
    a.extend(neutralize_args(filters));
    // rename detection reads old blobs: with a missing one a promisor
    // remote would be asked for it
    a.extend(["-c", "status.renames=false"].map(OsString::from));
    a.extend(
        [
            "status",
            "--porcelain=v1",
            "-z",
            "--branch",
            "--ignored=matching",
            // a submodule has a config of its own, and its status would run
            // the filters in it
            "--ignore-submodules=all",
            "--no-renames",
            "--",
            ".",
        ]
        .map(OsString::from),
    );
    a
}

/// `-C dir` first. The folder is one argument (no shell reads it). Run with
/// settings that make `git status` (and the probe) start nothing a
/// repository's config could name: no fsmonitor, no protocol allowed (a
/// lazy fetch of a missing object would use one), no index writes.
fn base_args(dir: &Path) -> Vec<OsString> {
    let mut a: Vec<OsString> = [
        "-c",
        "core.fsmonitor=false",
        "-c",
        "protocol.allow=never",
        "--no-optional-locks",
        "-C",
    ]
    .map(OsString::from)
    .into();
    a.push(dir.as_os_str().to_owned());
    a
}

/// `-C dir` only: no `-c` (it would show in the config listing as a
/// setting of scope `command`).
fn plain_args(dir: &Path) -> Vec<OsString> {
    let mut a: Vec<OsString> = ["--no-optional-locks", "-C"].map(OsString::from).into();
    a.push(dir.as_os_str().to_owned());
    a
}

/// Where a folder is in its work tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Probe {
    /// The folder inside the work tree (`""` at the top, else `sub/dir/`).
    pub prefix: String,
    /// The top of the work tree.
    pub root: PathBuf,
}

/// The answer of the probe, or `None` when the folder is not in a work tree.
pub fn parse_probe(out: &[u8]) -> Option<Probe> {
    let text = String::from_utf8_lossy(out);
    let mut lines = text.splitn(3, '\n');
    if lines.next()? != "true" {
        return None;
    }
    let prefix = lines.next()?.to_string();
    let root = lines.next()?.trim_end_matches('\n');
    (!root.is_empty()).then(|| Probe {
        prefix,
        root: PathBuf::from(root),
    })
}

/// What `git status --porcelain=v1 -z --branch` said.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Status {
    pub branch: Option<String>,
    /// Entry name (in the folder asked about) to its badge.
    pub badges: HashMap<OsString, Badge>,
}

/// Read the `-z` output for a folder at `prefix` (see [`parse_probe`]).
pub fn parse_status(out: &[u8], prefix: &str) -> Status {
    let mut st = Status::default();
    let mut records = out.split(|b| *b == 0);
    while let Some(r) = records.next() {
        if let Some(head) = r.strip_prefix(b"## ") {
            st.branch = parse_branch(head);
            continue;
        }
        if r.len() < 4 || r[2] != b' ' {
            continue;
        }
        let (x, y) = (r[0], r[1]);
        // a rename or copy is followed by the path it came from
        if matches!(x, b'R' | b'C') || matches!(y, b'R' | b'C') {
            records.next();
        }
        let Some(rest) = r[3..].strip_prefix(prefix.as_bytes()) else {
            continue;
        };
        let (name, deeper) = match rest.iter().position(|b| *b == b'/') {
            Some(i) => (&rest[..i], i + 1 < rest.len()),
            None => (rest, false),
        };
        let Some(badge) = classify(x, y) else {
            continue;
        };
        if name.is_empty() {
            continue;
        }
        let key = crate::platform::os_from_bytes(name.to_vec());
        if deeper {
            if badge != Badge::Ignored {
                st.badges.insert(key, Badge::Contains);
            }
        } else {
            st.badges.insert(key, badge);
        }
    }
    st
}

fn classify(x: u8, y: u8) -> Option<Badge> {
    Some(match (x, y) {
        (b'?', b'?') => Badge::Untracked,
        (b'!', b'!') => Badge::Ignored,
        (b'U', _) | (_, b'U') | (b'A', b'A') | (b'D', b'D') => Badge::Conflicted,
        (_, b' ') if matches!(x, b'R' | b'C') => Badge::Renamed,
        (_, b' ') => Badge::Staged,
        _ => Badge::Modified,
    })
}

/// The branch of a `## ` header: `main...origin/main [ahead 1]`,
/// `HEAD (no branch)`, `No commits yet on main`.
fn parse_branch(head: &[u8]) -> Option<String> {
    let head = String::from_utf8_lossy(head);
    let head = head
        .strip_prefix("No commits yet on ")
        .or_else(|| head.strip_prefix("Initial commit on "))
        .unwrap_or(&head);
    let name = head.split("...").next()?.split(" (").next()?.trim();
    // `[ahead 1]` follows a branch without upstream only after a space
    let name = name.split(" [").next()?.trim();
    (!name.is_empty()).then(|| name.to_string())
}

/// What a finished git process left.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ran {
    /// The exit code (`None`: ended by a signal, or cut at the cap).
    pub code: Option<i32>,
    pub out: Vec<u8>,
    /// The output went past the cap and was cut (the process was ended).
    pub truncated: bool,
}

/// Run `program` and take its output; `None` when it cannot start or does
/// not finish within `timeout` (then it is ended). Output past `cap` is
/// cut and the process ended. Never waits unbounded: not for the exit
/// after a kill, not for a pipe a stray child still holds.
pub fn run_capture(
    program: &OsStr,
    args: &[OsString],
    timeout: Duration,
    cap: usize,
) -> Option<Ran> {
    run_capture_env(program, args, timeout, cap, &[])
}

/// [`run_capture`] with more environment variables for the process.
pub fn run_capture_env(
    program: &OsStr,
    args: &[OsString],
    timeout: Duration,
    cap: usize,
    envs: &[(OsString, OsString)],
) -> Option<Ran> {
    use std::io::Read;
    use std::process::{Command, Stdio};
    use std::sync::mpsc::{RecvTimeoutError, channel};
    /// How long a pipe is waited for after the process itself is gone.
    const GRACE: Duration = Duration::from_millis(200);
    let mut cmd = Command::new(program);
    cmd.args(args)
        .envs(envs.iter().map(|(k, v)| (k, v)))
        .env("GIT_OPTIONAL_LOCKS", "0")
        // a missing object is an error, not a fetch from a remote
        .env("GIT_NO_LAZY_FETCH", "1")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    // its own process group: ending it ends what it started, and the
    // terminal's signals do not reach it (see `preview_hook::kill_live`)
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
    let mut child = cmd.spawn().ok()?;
    let pid = child.id();
    crate::preview_hook::register_live(pid);
    let _live = crate::preview_hook::Live(pid);
    let mut pipe = child.stdout.take()?;
    // read on a thread, never joined: a pipe a hung mount holds must not
    // hold the worker
    let (tx, rx) = channel::<Vec<u8>>();
    std::thread::spawn(move || {
        let mut buf = vec![0u8; 64 * 1024];
        while let Ok(n) = pipe.read(&mut buf) {
            if n == 0 || tx.send(buf[..n].to_vec()).is_err() {
                break;
            }
        }
    });
    let end = Instant::now() + timeout;
    let mut out = Vec::new();
    let (mut code, mut exited, mut eof, mut truncated) = (None, None::<Instant>, false, false);
    loop {
        if exited.is_none() {
            match child.try_wait() {
                Ok(Some(st)) => {
                    code = st.code();
                    exited = Some(Instant::now());
                }
                Ok(None) => {}
                Err(_) => {
                    stop(&mut child);
                    return None;
                }
            }
        }
        match rx.recv_timeout(Duration::from_millis(5)) {
            Ok(chunk) => {
                let room = cap.saturating_sub(out.len());
                truncated = chunk.len() > room;
                out.extend_from_slice(&chunk[..chunk.len().min(room)]);
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => eof = true,
        }
        let now = Instant::now();
        if truncated {
            stop(&mut child);
            code = None;
            break;
        }
        match exited {
            Some(_) if eof => break,
            Some(at) if now >= at + GRACE => {
                // a stray child still holds the pipe: end it
                crate::preview_hook::kill_pids(&[pid]);
                break;
            }
            None if now >= end => {
                stop(&mut child);
                return None;
            }
            _ => {}
        }
    }
    Some(Ran {
        code,
        out,
        truncated,
    })
}

/// End the process (and its group) and wait for it a little: a process stuck
/// in the kernel on a hung mount is given up on, not waited for.
fn stop(child: &mut std::process::Child) {
    crate::preview_hook::kill_pids(&[child.id()]);
    let _ = child.kill();
    let end = Instant::now() + Duration::from_millis(200);
    while Instant::now() < end {
        if !matches!(child.try_wait(), Ok(None)) {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Run git with `args` (see [`system_runner`]); `None` = could not run it
/// or it took too long.
pub type Runner = Arc<dyn Fn(&[OsString]) -> Option<Ran> + Send + Sync>;

/// The real thing: the `git` found on the PATH.
pub fn system_runner() -> Runner {
    system_runner_env(Vec::new())
}

/// [`system_runner`] with more environment variables for git.
pub fn system_runner_env(envs: Vec<(OsString, OsString)>) -> Runner {
    Arc::new(move |args| {
        let git = git_program()?;
        run_capture_env(git.as_os_str(), args, TIMEOUT, OUTPUT_CAP, &envs)
    })
}

/// `name` (plus each of `exts`) in the absolute folders of `path`; a
/// relative folder (the current one) is never searched.
#[cfg_attr(not(windows), allow(dead_code))]
fn find_in_path(name: &str, path: &OsStr, exts: &[&str]) -> Option<PathBuf> {
    std::env::split_paths(path)
        .filter(|d| d.is_absolute())
        .find_map(|d| {
            exts.iter()
                .map(|e| d.join(format!("{name}{e}")))
                .find(|p| p.is_file())
        })
}

/// What to start: on Windows the git found by searching the PATH (the
/// current folder is not on it), elsewhere the name for the OS to resolve.
fn git_program() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        find_in_path("git", &std::env::var_os("PATH")?, &[".exe", ".cmd"])
    }
    #[cfg(not(windows))]
    {
        Some(PathBuf::from("git"))
    }
}

#[derive(Debug, Clone)]
enum Verdict {
    NotRepo,
    /// The repository's own config has keys that are not known to be inert
    /// (or git could not be read): not run.
    Unsafe,
    /// A work tree, and the names of the user's filter drivers.
    Repo(Probe, Vec<String>),
}

#[derive(Default)]
struct State {
    verdicts: HashMap<PathBuf, (Instant, Verdict)>,
    /// A folder or repository root left alone until then.
    backoff: HashMap<PathBuf, Instant>,
    /// The last good answer per folder.
    last: HashMap<PathBuf, Fetched<Badge>>,
}

/// Asks git for the badges of folders, with what it learns kept.
pub struct Git {
    runner: Runner,
    clock: Arc<dyn Fn() -> Instant + Send + Sync>,
    state: Mutex<State>,
}

impl Git {
    pub fn new(runner: Runner, clock: Arc<dyn Fn() -> Instant + Send + Sync>) -> Git {
        Git {
            runner,
            clock,
            state: Mutex::new(State::default()),
        }
    }

    pub fn system() -> Git {
        Git::new(system_runner(), Arc::new(Instant::now))
    }

    /// The badges of `dir`.
    ///
    /// Browsing must not run a repository's code. `git status` can run
    /// programs the repository names: the clean filter of a file whose stat
    /// data differs (`.gitattributes`, wherever it is, is the repository's),
    /// the ssh command or upload-pack of a promisor remote asked for a
    /// missing object (rename detection reads old blobs), the filters of a
    /// submodule, an fsmonitor. Naming the harmful keys one by one is
    /// whack-a-mole, so the repository's own config (local, worktree, and
    /// what it includes) is checked against an allowlist: it may only hold
    /// keys that are inert for `status` ([`key_is_inert`]: `core.*` basics,
    /// `remote.*.url`, `branch.*.remote`, `user.*`, ...); any other key, or a
    /// config that cannot be read, means no badges.
    ///
    /// The filter drivers of the user (global and system config: git-lfs) are
    /// run by `status` too, for files the repository's attributes route to
    /// them, and attributes can come from many places (untracked files below,
    /// symlinked folders, a common dir). Looking for the files is a hunt
    /// that loses; instead every filter name found is switched off for the
    /// command (`-c filter.<name>.clean=` ...), so no filter runs for this
    /// read-only status, git-lfs repositories included.
    ///
    /// On top of that, status runs with `--ignore-submodules=all`,
    /// `--no-renames` (and `status.renames=false`), `core.fsmonitor=false`,
    /// `protocol.allow=never` and `GIT_NO_LAZY_FETCH=1`.
    ///
    /// A git that answers late keeps the last good answer on screen and is
    /// left alone for [`BACKOFF`].
    pub fn fetch(&self, dir: &Path) -> Fetched<Badge> {
        let now = (self.clock)();
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.backoff.get(dir).is_some_and(|until| *until > now) {
            return Self::stale(&st, dir);
        }
        let verdict = match st.verdicts.get(dir) {
            Some((at, v)) if now.duration_since(*at) < VERDICT_TTL => v.clone(),
            _ => {
                let Some(v) = self.judge(dir) else {
                    st.backoff.insert(dir.to_path_buf(), now + BACKOFF);
                    return Self::stale(&st, dir);
                };
                st.verdicts.insert(dir.to_path_buf(), (now, v.clone()));
                v
            }
        };
        let Verdict::Repo(probe, filters) = verdict else {
            st.last.remove(dir);
            return Fetched::inactive();
        };
        if st
            .backoff
            .get(&probe.root)
            .is_some_and(|until| *until > now)
        {
            return Self::stale(&st, dir);
        }
        // (the lock is held while git runs: one worker asks, nobody waits)
        let ran = (self.runner)(&status_args(dir, &filters));
        let Some(r) = ran.filter(|r| r.code == Some(0) || r.truncated) else {
            st.backoff.insert(probe.root.clone(), now + BACKOFF);
            return Self::stale(&st, dir);
        };
        let mut out = r.out;
        if r.truncated {
            // only whole records
            out.truncate(out.iter().rposition(|b| *b == 0).map_or(0, |i| i + 1));
        }
        let parsed = parse_status(&out, &probe.prefix);
        let fetched = Fetched {
            notes: parsed.badges.into_iter().collect(),
            complete: true,
            active: true,
            label: parsed.branch,
        };
        if st.last.len() >= 64 {
            st.last.clear();
        }
        st.last.insert(dir.to_path_buf(), fetched.clone());
        fetched
    }

    /// The last good answer for `dir`, or no badges.
    fn stale(st: &State, dir: &Path) -> Fetched<Badge> {
        st.last.get(dir).cloned().unwrap_or_else(Fetched::inactive)
    }

    /// Is `dir` in a work tree, and is it safe to ask git about it; `None`
    /// when git did not answer in time (or is not there).
    fn judge(&self, dir: &Path) -> Option<Verdict> {
        let probe = (self.runner)(&probe_args(dir))?;
        let Some(probe) = Some(probe)
            .filter(|p| p.code == Some(0))
            .and_then(|p| parse_probe(&p.out))
        else {
            return Some(Verdict::NotRepo);
        };
        let cfg = (self.runner)(&config_args(dir))?;
        if cfg.code != Some(0) || !config_is_inert(&cfg.out) {
            return Some(Verdict::Unsafe);
        }
        // the user's own filters (global, system) are switched off for the
        // read: the allowlist has made sure there are none in the repository
        let filters = (self.runner)(&filters_args(dir))?;
        let names = match filters.code {
            // 1: no such key
            Some(1) => Some(Vec::new()),
            Some(0) => parse_filter_names(&filters.out),
            _ => None,
        };
        Some(match names {
            Some(names) => Verdict::Repo(probe, names),
            None => Verdict::Unsafe,
        })
    }
}

/// The badges of `dir`, with nothing remembered between calls.
pub fn fetch(dir: &Path, _names: &[OsString]) -> Fetched<Badge> {
    Git::system().fetch(dir)
}

/// The provider for [`crate::fetcher::Fetcher`]: one [`Git`] for the whole
/// run, so the probe, the backoff and the last answers are kept.
pub fn provider() -> Provider<Badge> {
    let git = Arc::new(Git::system());
    Arc::new(move |dir, _| git.fetch(dir))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os(s: &str) -> OsString {
        OsString::from(s)
    }

    fn z(records: &[&str]) -> Vec<u8> {
        let mut v = Vec::new();
        for r in records {
            v.extend_from_slice(r.as_bytes());
            v.push(0);
        }
        v
    }

    fn badge(st: &Status, name: &str) -> Option<Badge> {
        st.badges.get(&os(name)).copied()
    }

    #[test]
    fn markers() {
        assert_eq!(Badge::Modified.marker(), 'M');
        assert_eq!(Badge::Staged.marker(), '+');
        assert_eq!(Badge::Renamed.marker(), 'R');
        assert_eq!(Badge::Untracked.marker(), '?');
        assert_eq!(Badge::Conflicted.marker(), '!');
        assert_eq!(Badge::Ignored.marker(), '·');
        assert_eq!(Badge::Contains.marker(), '●');
    }

    #[test]
    fn the_status_command_is_limited_to_the_folder_and_safe() {
        let args = status_args(Path::new("/tmp/a b"), &[]);
        let s: Vec<String> = args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            s,
            [
                "-c",
                "core.fsmonitor=false",
                "-c",
                "protocol.allow=never",
                "--no-optional-locks",
                "-C",
                "/tmp/a b",
                "-c",
                "status.renames=false",
                "status",
                "--porcelain=v1",
                "-z",
                "--branch",
                "--ignored=matching",
                "--ignore-submodules=all",
                "--no-renames",
                "--",
                "."
            ]
        );
    }

    #[test]
    fn odd_folder_names_are_one_argument_not_shell_text() {
        for name in [
            "/t/한글 폴더",
            "/t/it's \"q\"",
            "/t/a\nb",
            "/t/$(rm -rf x);`y`",
        ] {
            let a = probe_args(Path::new(name));
            assert!(a.contains(&os(name)), "{name}: {a:?}");
            let b = status_args(Path::new(name), &[]);
            assert_eq!(b.iter().filter(|x| **x == os(name)).count(), 1);
            let at = b.iter().position(|x| *x == os("-C")).unwrap();
            assert_eq!(b[at + 1], os(name));
        }
    }

    #[test]
    fn the_probe_gives_the_path_inside_the_work_tree() {
        let p = |prefix: &str, root: &str| {
            Some(Probe {
                prefix: prefix.into(),
                root: PathBuf::from(root),
            })
        };
        assert_eq!(
            parse_probe(b"true\nsub/dir/\n/top\n"),
            p("sub/dir/", "/top")
        );
        assert_eq!(parse_probe(b"true\n\n/top dir\n"), p("", "/top dir"));
        assert_eq!(parse_probe(b"true\n"), None, "no top: not understood");
        // inside the .git folder, or nothing at all
        assert_eq!(parse_probe(b"false\n\n"), None);
        assert_eq!(parse_probe(b""), None);
    }

    #[test]
    fn plain_states_are_told_apart() {
        let out = z(&[
            "## main...origin/main [ahead 1]",
            " M changed.txt",
            "M  staged.txt",
            "A  added.txt",
            "MM both.txt",
            " D gone.txt",
            "?? new.txt",
            "!! target/",
            "UU clash.txt",
            "AA clash2.txt",
            "DD clash3.txt",
        ]);
        let st = parse_status(&out, "");
        assert_eq!(st.branch.as_deref(), Some("main"));
        assert_eq!(badge(&st, "changed.txt"), Some(Badge::Modified));
        assert_eq!(badge(&st, "staged.txt"), Some(Badge::Staged));
        assert_eq!(badge(&st, "added.txt"), Some(Badge::Staged));
        assert_eq!(badge(&st, "both.txt"), Some(Badge::Modified));
        assert_eq!(badge(&st, "gone.txt"), Some(Badge::Modified));
        assert_eq!(badge(&st, "new.txt"), Some(Badge::Untracked));
        assert_eq!(badge(&st, "target"), Some(Badge::Ignored));
        for n in ["clash.txt", "clash2.txt", "clash3.txt"] {
            assert_eq!(badge(&st, n), Some(Badge::Conflicted), "{n}");
        }
    }

    #[test]
    fn a_rename_takes_the_new_name_and_skips_the_old_one() {
        let out = z(&["## main", "R  new name.txt", "old name.txt", " M after.txt"]);
        let st = parse_status(&out, "");
        assert_eq!(badge(&st, "new name.txt"), Some(Badge::Renamed));
        assert_eq!(badge(&st, "old name.txt"), None);
        assert_eq!(badge(&st, "after.txt"), Some(Badge::Modified));
        assert_eq!(st.badges.len(), 2);
    }

    #[test]
    fn a_folder_with_changes_inside_is_marked_but_ignored_inside_is_not() {
        let out = z(&[
            "## main",
            " M src/a.rs",
            "?? src/deep/b.rs",
            "!! only/ignored/x.o",
            "?? fresh/",
            "!! build/",
        ]);
        let st = parse_status(&out, "");
        assert_eq!(badge(&st, "src"), Some(Badge::Contains));
        assert_eq!(badge(&st, "only"), None);
        assert_eq!(badge(&st, "fresh"), Some(Badge::Untracked));
        assert_eq!(badge(&st, "build"), Some(Badge::Ignored));
    }

    #[test]
    fn paths_are_read_relative_to_the_folder() {
        let out = z(&[
            "## main",
            " M pkg/lib/a.rs",
            " M pkg/lib/inner/b.rs",
            " M pkg/other.rs",
        ]);
        let st = parse_status(&out, "pkg/lib/");
        assert_eq!(badge(&st, "a.rs"), Some(Badge::Modified));
        assert_eq!(badge(&st, "inner"), Some(Badge::Contains));
        assert_eq!(badge(&st, "other.rs"), None, "outside the folder");
        assert_eq!(st.badges.len(), 2);
    }

    #[test]
    fn spaces_newlines_and_hangul_survive() {
        let out = z(&[
            "## main",
            " M 한글 이름.txt",
            "?? line\nbreak",
            "?? it's \"q\".md",
            "R  새 이름.txt",
            "옛 이름.txt",
        ]);
        let st = parse_status(&out, "");
        assert_eq!(badge(&st, "한글 이름.txt"), Some(Badge::Modified));
        assert_eq!(badge(&st, "line\nbreak"), Some(Badge::Untracked));
        assert_eq!(badge(&st, "it's \"q\".md"), Some(Badge::Untracked));
        assert_eq!(badge(&st, "새 이름.txt"), Some(Badge::Renamed));
        assert_eq!(st.badges.len(), 4);
    }

    #[test]
    fn the_branch_is_read_in_every_header_form() {
        for (head, want) in [
            ("## main", Some("main")),
            ("## feat/x...origin/feat/x [behind 2]", Some("feat/x")),
            ("## HEAD (no branch)", Some("HEAD")),
            ("## No commits yet on trunk", Some("trunk")),
            ("## Initial commit on old", Some("old")),
        ] {
            assert_eq!(
                parse_status(&z(&[head]), "").branch.as_deref(),
                want,
                "{head}"
            );
        }
        assert_eq!(parse_status(&z(&[" M a"]), "").branch, None);
    }

    #[test]
    fn empty_and_broken_output_is_nothing() {
        assert_eq!(parse_status(b"", ""), Status::default());
        assert_eq!(parse_status(b"\0\0x\0", ""), Status::default());
    }

    #[cfg(unix)]
    #[test]
    fn a_process_that_takes_too_long_is_killed() {
        let start = std::time::Instant::now();
        let out = run_capture(
            OsStr::new("sleep"),
            &[os("5")],
            Duration::from_millis(100),
            1000,
        );
        assert_eq!(out, None);
        assert!(start.elapsed() < Duration::from_secs(3));
    }

    #[cfg(unix)]
    #[test]
    fn output_and_failure_are_told_apart() {
        let t = Duration::from_secs(5);
        let ok = run_capture(OsStr::new("echo"), &[os("hi")], t, 1000).unwrap();
        assert_eq!(
            (ok.code, ok.out, ok.truncated),
            (Some(0), b"hi\n".to_vec(), false)
        );
        let bad = run_capture(OsStr::new("false"), &[], t, 1000).unwrap();
        assert_eq!(bad.code, Some(1), "a failure is told from a timeout");
        assert_eq!(
            run_capture(OsStr::new("/nonexistent/prog"), &[], t, 1000),
            None
        );
    }

    #[cfg(unix)]
    #[test]
    fn output_past_the_cap_is_cut_and_the_process_ended() {
        let start = Instant::now();
        // an endless writer
        let r = run_capture(OsStr::new("yes"), &[], Duration::from_secs(5), 100_000).unwrap();
        assert!(r.truncated);
        assert_eq!(r.out.len(), 100_000);
        assert!(start.elapsed() < Duration::from_secs(3));
    }

    #[cfg(unix)]
    #[test]
    fn a_stray_child_holding_the_pipe_does_not_hold_the_answer_up() {
        let start = Instant::now();
        let r = run_capture(
            OsStr::new("sh"),
            &[os("-c"), os("sleep 8 & echo hi")],
            Duration::from_secs(5),
            1000,
        )
        .unwrap();
        assert_eq!(r.out, b"hi\n");
        assert_eq!(r.code, Some(0));
        assert!(
            start.elapsed() < Duration::from_secs(4),
            "{:?}",
            start.elapsed()
        );
    }

    #[cfg(unix)]
    fn git_available() -> bool {
        std::process::Command::new("git")
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success())
    }

    #[cfg(unix)]
    fn git(dir: &Path, args: &[&str]) {
        let st = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .status()
            .unwrap();
        assert!(st.success(), "git {args:?}");
    }

    #[cfg(unix)]
    #[test]
    fn a_real_repository_is_read() {
        if !git_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let d = tmp.path();
        git(d, &["init", "-q", "-b", "main"]);
        std::fs::write(d.join(".gitignore"), "*.log\n").unwrap();
        std::fs::write(d.join("tracked.txt"), "1").unwrap();
        std::fs::create_dir(d.join("sub")).unwrap();
        std::fs::write(d.join("sub/in.txt"), "1").unwrap();
        git(d, &["add", "."]);
        git(d, &["commit", "-q", "-m", "init"]);
        std::fs::write(d.join("tracked.txt"), "2").unwrap();
        std::fs::write(d.join("sub/in.txt"), "2").unwrap();
        std::fs::write(d.join("new file.txt"), "x").unwrap();
        std::fs::write(d.join("debug.log"), "x").unwrap();
        let f = fetch(d, &[]);
        assert!(f.active && f.complete);
        assert_eq!(f.label.as_deref(), Some("main"));
        let get = |n: &str| f.notes.iter().find(|(k, _)| *k == os(n)).map(|(_, b)| *b);
        assert_eq!(get("tracked.txt"), Some(Badge::Modified));
        assert_eq!(get("new file.txt"), Some(Badge::Untracked));
        assert_eq!(get("debug.log"), Some(Badge::Ignored));
        assert_eq!(get("sub"), Some(Badge::Contains));
        // from inside the folder the paths are relative to it
        let g = fetch(&d.join("sub"), &[]);
        assert_eq!(
            g.notes,
            vec![(os("in.txt"), Badge::Modified)],
            "only what is below"
        );
    }

    /// A repository whose own config sets a clean filter for every file:
    /// `git status` would run it on a file whose stat data differs.
    #[cfg(unix)]
    fn hostile_repo(tmp: &Path) -> (std::path::PathBuf, std::path::PathBuf) {
        let repo = tmp.join("repo");
        let marker = tmp.join("MARKER");
        std::fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("a.txt"), "1\n").unwrap();
        std::fs::write(repo.join(".gitattributes"), "* filter=x\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "init"]);
        let cmd = format!("touch '{}'; cat", marker.display());
        git(&repo, &["config", "filter.x.clean", &cmd]);
        // same size, other time: git must look at the content (the filter)
        std::fs::write(repo.join("a.txt"), "2\n").unwrap();
        let old = std::time::SystemTime::now() - Duration::from_secs(86_400);
        let f = std::fs::File::options()
            .write(true)
            .open(repo.join("a.txt"))
            .unwrap();
        f.set_modified(old).unwrap();
        (repo, marker)
    }

    #[cfg(unix)]
    #[test]
    fn a_filter_in_the_repository_config_is_never_run() {
        if !git_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let (repo, marker) = hostile_repo(tmp.path());
        let f = fetch(&repo, &[]);
        assert!(!marker.exists(), "browsing ran the repository's filter");
        assert!(!f.active && f.notes.is_empty(), "{f:?}");
    }

    #[cfg(unix)]
    #[test]
    fn the_hostile_fixture_does_run_the_filter_under_plain_git() {
        // the premise of the test above: plain `git status` runs it
        if !git_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let (repo, marker) = hostile_repo(tmp.path());
        git(&repo, &["status", "--porcelain"]);
        assert!(marker.exists());
    }

    /// The submodule has the hostile filter; the superproject is clean.
    #[cfg(unix)]
    #[test]
    fn a_filter_in_a_submodule_is_never_run() {
        if !git_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let (sub, sup) = (tmp.path().join("sub"), tmp.path().join("sup"));
        let marker = tmp.path().join("MARKER");
        for d in [&sub, &sup] {
            std::fs::create_dir(d).unwrap();
            git(d, &["init", "-q", "-b", "main"]);
        }
        std::fs::write(sub.join("a.txt"), "1\n").unwrap();
        std::fs::write(sub.join(".gitattributes"), "* filter=x\n").unwrap();
        git(&sub, &["add", "."]);
        git(&sub, &["commit", "-q", "-m", "i"]);
        let url = sub.display().to_string();
        git(
            &sup,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                "-q",
                &url,
                "sm",
            ],
        );
        git(&sup, &["commit", "-q", "-m", "s"]);
        let inner = sup.join("sm");
        let cmd = format!("touch '{}'; cat", marker.display());
        git(&inner, &["config", "filter.x.clean", &cmd]);
        std::fs::write(inner.join("a.txt"), "2\n").unwrap();
        let old = std::time::SystemTime::now() - Duration::from_secs(86_400);
        let f = std::fs::File::options()
            .write(true)
            .open(inner.join("a.txt"))
            .unwrap();
        f.set_modified(old).unwrap();
        let r = fetch(&sup, &[]);
        assert!(!marker.exists(), "the submodule's filter ran");
        assert!(r.active, "the superproject itself is fine");
    }

    /// A staged rename with an edit, the old blob gone: rename detection
    /// has to read it, and a promisor remote would be asked for it.
    #[cfg(unix)]
    fn promisor_repo(tmp: &Path) -> std::path::PathBuf {
        let repo = tmp.join("repo");
        std::fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        let body: String = (0..300).map(|i| format!("line {i}\n")).collect();
        std::fs::write(repo.join("big.txt"), &body).unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "init"]);
        let oid = std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["rev-parse", "HEAD:big.txt"])
            .output()
            .unwrap()
            .stdout;
        let oid = String::from_utf8(oid).unwrap();
        let oid = oid.trim();
        git(&repo, &["mv", "big.txt", "big2.txt"]);
        std::fs::write(repo.join("big2.txt"), format!("{body}one more\n")).unwrap();
        git(&repo, &["add", "big2.txt"]);
        let obj = repo.join(".git/objects").join(&oid[..2]).join(&oid[2..]);
        std::fs::remove_file(obj).unwrap();
        repo
    }

    #[cfg(unix)]
    #[test]
    fn a_promisor_remote_with_a_ssh_command_is_never_asked() {
        if !git_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let repo = promisor_repo(tmp.path());
        let marker = tmp.path().join("MARKER");
        git(&repo, &["config", "remote.origin.promisor", "true"]);
        git(
            &repo,
            &["config", "remote.origin.url", "ssh://example.invalid/x"],
        );
        git(
            &repo,
            &[
                "config",
                "core.sshCommand",
                &format!("touch '{}' #", marker.display()),
            ],
        );
        let f = fetch(&repo, &[]);
        assert!(!marker.exists(), "the repository's ssh command ran");
        assert!(!f.active && f.notes.is_empty(), "{f:?}");
    }

    #[cfg(unix)]
    #[test]
    fn a_promisor_remote_with_an_upload_pack_is_never_asked() {
        if !git_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let repo = promisor_repo(tmp.path());
        let other = tmp.path().join("other");
        std::fs::create_dir(&other).unwrap();
        git(&other, &["init", "-q", "-b", "main"]);
        let marker = tmp.path().join("MARKER");
        git(&repo, &["config", "remote.origin.promisor", "true"]);
        git(
            &repo,
            &["config", "remote.origin.url", &other.display().to_string()],
        );
        git(
            &repo,
            &[
                "config",
                "remote.origin.uploadpack",
                &format!("touch '{}';", marker.display()),
            ],
        );
        let f = fetch(&repo, &[]);
        assert!(!marker.exists(), "the repository's upload-pack ran");
        assert!(!f.active && f.notes.is_empty(), "{f:?}");
    }

    #[cfg(unix)]
    #[test]
    fn the_status_command_alone_does_not_fetch_either() {
        // belt and braces: even with the config check out of the way, the
        // command itself does no rename detection and no lazy fetch
        if !git_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let repo = promisor_repo(tmp.path());
        let marker = tmp.path().join("MARKER");
        git(&repo, &["config", "remote.origin.promisor", "true"]);
        git(
            &repo,
            &["config", "remote.origin.url", "ssh://example.invalid/x"],
        );
        git(
            &repo,
            &[
                "config",
                "core.sshCommand",
                &format!("touch '{}' #", marker.display()),
            ],
        );
        let r = run_capture(
            OsStr::new("git"),
            &status_args(&repo, &[]),
            TIMEOUT,
            OUTPUT_CAP,
        );
        assert!(r.is_some());
        assert!(!marker.exists(), "status itself fetched");
    }

    #[cfg(unix)]
    #[test]
    fn an_unknown_key_in_the_repository_config_refuses() {
        if !git_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("r");
        std::fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("a"), "1").unwrap();
        assert!(fetch(&repo, &[]).active, "the control: plain init is fine");
        git(&repo, &["config", "lfs.extension.x.clean", "cat"]);
        assert!(!fetch(&repo, &[]).active);
    }

    #[cfg(unix)]
    #[test]
    fn a_cloned_repository_with_ordinary_keys_gets_badges() {
        if !git_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let origin = tmp.path().join("origin");
        std::fs::create_dir(&origin).unwrap();
        git(&origin, &["init", "-q", "-b", "main"]);
        std::fs::write(origin.join("a.txt"), "1").unwrap();
        git(&origin, &["add", "."]);
        git(&origin, &["commit", "-q", "-m", "i"]);
        let copy = tmp.path().join("copy");
        let st = std::process::Command::new("git")
            .args(["clone", "-q"])
            .arg(&origin)
            .arg(&copy)
            .status()
            .unwrap();
        assert!(st.success());
        std::fs::write(copy.join("a.txt"), "22").unwrap();
        let f = fetch(&copy, &[]);
        assert!(f.active, "{f:?}");
        assert_eq!(f.notes, vec![(os("a.txt"), Badge::Modified)]);
    }

    // ---- the user's own filters (a global git-lfs stand-in) ----

    /// A global config with a clean filter `lfs` that touches a marker, and
    /// a git that reads it.
    #[cfg(unix)]
    fn with_global_filter(tmp: &Path) -> (Git, std::path::PathBuf) {
        let marker = tmp.join("MARKER");
        let cfg = tmp.join("global.cfg");
        std::fs::write(
            &cfg,
            format!(
                "[filter \"lfs\"]\n\tclean = touch '{}'; cat\n",
                marker.display()
            ),
        )
        .unwrap();
        let envs = vec![(os("GIT_CONFIG_GLOBAL"), cfg.into_os_string())];
        (
            Git::new(system_runner_env(envs), Arc::new(Instant::now)),
            marker,
        )
    }

    /// `repo` with a committed `sub/b.txt`, rewritten with the same size and
    /// an old time: git has to look at its content (and so at its filter).
    #[cfg(unix)]
    fn touched_repo(tmp: &Path) -> std::path::PathBuf {
        let repo = tmp.join("repo");
        std::fs::create_dir_all(repo.join("sub/deep")).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("sub/deep/b.txt"), "1\n").unwrap();
        std::fs::write(repo.join("sub/b.txt"), "1\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "i"]);
        for f in ["sub/deep/b.txt", "sub/b.txt"] {
            std::fs::write(repo.join(f), "2\n").unwrap();
            let old = std::time::SystemTime::now() - Duration::from_secs(86_400);
            let h = std::fs::File::options()
                .write(true)
                .open(repo.join(f))
                .unwrap();
            h.set_modified(old).unwrap();
        }
        repo
    }

    #[cfg(unix)]
    #[test]
    fn a_global_filter_does_not_run_for_an_untracked_attributes_file_below() {
        if !git_available() {
            return;
        }
        for place in ["sub", "sub/deep"] {
            let tmp = tempfile::tempdir().unwrap();
            let repo = touched_repo(tmp.path());
            let (g, marker) = with_global_filter(tmp.path());
            std::fs::write(repo.join(place).join(".gitattributes"), "* filter=lfs\n").unwrap();
            let f = g.fetch(&repo);
            assert!(!marker.exists(), "{place}: the global filter ran");
            assert!(f.active, "{place}: {f:?}");
            assert!(f.notes.iter().any(|(n, _)| *n == os("sub")), "{place}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_global_filter_does_not_run_through_a_symlinked_folder() {
        if !git_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let repo = touched_repo(tmp.path());
        let (g, marker) = with_global_filter(tmp.path());
        std::fs::write(repo.join(".gitattributes"), "* filter=lfs\n").unwrap();
        let link = tmp.path().join("link");
        std::os::unix::fs::symlink(repo.join("sub"), &link).unwrap();
        let f = g.fetch(&link);
        assert!(!marker.exists(), "the global filter ran");
        assert!(f.active, "{f:?}");
    }

    #[cfg(unix)]
    #[test]
    fn a_global_filter_does_not_run_for_attributes_in_a_common_dir() {
        if !git_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let repo = touched_repo(tmp.path());
        let (g, marker) = with_global_filter(tmp.path());
        // the repository's git dir becomes a thin one whose `commondir`
        // is where everything else (and `info/attributes`) lives
        let store = tmp.path().join("store");
        std::fs::rename(repo.join(".git"), &store).unwrap();
        std::fs::create_dir_all(store.join("info")).unwrap();
        std::fs::write(store.join("info/attributes"), "* filter=lfs\n").unwrap();
        let thin = repo.join(".git");
        std::fs::create_dir(&thin).unwrap();
        std::fs::copy(store.join("HEAD"), thin.join("HEAD")).unwrap();
        std::fs::copy(store.join("index"), thin.join("index")).unwrap();
        std::fs::write(thin.join("commondir"), format!("{}\n", store.display())).unwrap();
        let plain = std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["rev-parse", "--git-common-dir"])
            .output()
            .unwrap();
        assert!(plain.status.success(), "the fixture is a repository");
        let f = g.fetch(&repo);
        assert!(!marker.exists(), "the global filter ran");
        assert!(f.active, "{f:?}");
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_worktree_and_a_git_lfs_repository_get_badges() {
        if !git_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let repo = touched_repo(tmp.path());
        let (g, marker) = with_global_filter(tmp.path());
        let wt = tmp.path().join("wt");
        git(&repo, &["stash", "-q"]);
        git(&repo, &["worktree", "add", "-q", wt.to_str().unwrap()]);
        std::fs::write(wt.join("sub/b.txt"), "22\n").unwrap();
        let f = g.fetch(&wt);
        assert!(f.active, "a linked worktree has a .git file: {f:?}");
        assert!(f.notes.iter().any(|(n, _)| *n == os("sub")));
        // a repository that routes its files to git-lfs
        git(&repo, &["stash", "pop", "-q"]);
        std::fs::write(repo.join(".gitattributes"), "* filter=lfs\n").unwrap();
        let f = g.fetch(&repo);
        assert!(f.active, "{f:?}");
        assert!(!marker.exists(), "the user's filter is switched off");
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_outside_any_repository_has_no_badges() {
        if !git_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let f = fetch(tmp.path(), &[]);
        assert!(!f.active);
        assert!(f.notes.is_empty());
    }

    // ---- the repository's own configuration ----

    #[test]
    fn the_config_command_lists_every_key_with_its_scope_and_sets_none() {
        let a: Vec<String> = config_args(Path::new("/r"))
            .iter()
            .map(|x| x.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            &a[a.len() - 4..],
            ["config", "--show-scope", "--name-only", "--list"]
        );
        assert!(a.windows(2).any(|w| w == ["-C", "/r"]));
        // a `-c` would itself show up in the listing (scope command)
        assert!(!a.iter().any(|x| x == "-c"), "{a:?}");
    }

    #[test]
    fn the_config_allowlist() {
        let ok = [
            "core.repositoryformatversion",
            "core.filemode",
            "core.bare",
            "core.logallrefupdates",
            "core.ignorecase",
            "core.precomposeunicode",
            "core.symlinks",
            "core.autocrlf",
            "core.eol",
            "core.safecrlf",
            "remote.origin.url",
            "remote.origin.fetch",
            "remote.origin.pushurl",
            "remote.my.fork.url",
            "branch.main.remote",
            "branch.feat/x.merge",
            "branch.main.rebase",
            "user.name",
            "user.email",
            "init.defaultbranch",
            "pull.rebase",
            "push.default",
            "submodule.sm.url",
            "submodule.sm.active",
            "gui.encoding",
            "color.ui",
            "color.status.added",
            "extensions.worktreeconfig",
        ];
        for k in ok {
            assert!(key_is_inert(k), "{k}");
        }
        let bad = [
            "remote.origin.promisor",
            "remote.origin.uploadpack",
            "remote.origin.receivepack",
            "remote.origin.vcs",
            "core.sshcommand",
            "core.fsmonitor",
            "core.hookspath",
            "core.worktree",
            "core.pager",
            "core.attributesfile",
            "core.untrackedcache",
            "extensions.partialclone",
            "extensions.objectformat",
            "lfs.extension.x.clean",
            "lfs.url",
            "filter.x.clean",
            "diff.x.command",
            "include.path",
            "includeif.gitdir:/x.path",
            "protocol.ssh.allow",
            "credential.helper",
            "alias.x",
            "core",
            "core.",
            "remote.url",
            "branch.remote",
            "",
        ];
        for k in bad {
            assert!(!key_is_inert(k), "{k}");
        }
    }

    #[test]
    fn only_the_keys_of_the_repository_count() {
        assert!(config_is_inert(b""));
        assert!(config_is_inert(
            b"local\tcore.bare\nglobal\tfilter.lfs.clean\nsystem\tlfs.url\nglobal\tcore.pager\n"
        ));
        assert!(config_is_inert(b"worktree\tcore.filemode\n"));
        assert!(!config_is_inert(
            b"local\tcore.bare\nlocal\tfilter.x.clean\n"
        ));
        assert!(!config_is_inert(b"worktree\tremote.o.promisor\n"));
        assert!(!config_is_inert(b"command\tcore.fsmonitor\n"));
        assert!(!config_is_inert(b"somethingnew\tcore.bare\n"));
        assert!(!config_is_inert(b"core.bare\n"), "no scope: not trusted");
    }

    /// Apple's git gives the settings file it comes with the scope
    /// `unknown` (seen with 2.54.0, Apple Git-157).
    #[test]
    fn the_settings_apples_git_comes_with_do_not_refuse_every_repository() {
        assert!(config_is_inert(
            b"unknown\tcredential.helper\nunknown\tinit.defaultbranch\n\
global\tcredential.https://github.com.helper\nlocal\tcore.bare\n"
        ));
        // where it comes from is not known: only what `status` never uses
        for key in [
            "filter.x.clean",
            "core.fsmonitor",
            "core.sshcommand",
            "remote.o.promisor",
            "include.path",
            "credential.https://x.helper",
            "credential.usehttppath",
        ] {
            let out = format!("unknown\t{key}\nlocal\tcore.bare\n");
            assert!(!config_is_inert(out.as_bytes()), "{key}");
        }
        // and a repository does not get to name a credential helper
        assert!(!config_is_inert(b"local\tcredential.helper\n"));
    }

    #[test]
    fn filter_names_are_what_lies_between_the_first_and_the_last_dot() {
        let out = b"global\tfilter.lfs.clean\nglobal\tfilter.lfs.smudge\nsystem\tfilter.lfs.process\nglobal\tfilter.my.odd name.clean\nglobal\tfilter.a.b.c.required\n";
        assert_eq!(
            parse_filter_names(out),
            Some(vec![
                "a.b.c".to_string(),
                "lfs".to_string(),
                "my.odd name".to_string()
            ])
        );
        assert_eq!(parse_filter_names(b""), Some(vec![]));
        // not understood, or not passable as `-c name=value`
        assert_eq!(parse_filter_names(b"filter.x.clean\n"), None);
        assert_eq!(parse_filter_names(b"global\tother.x.clean\n"), None);
        assert_eq!(parse_filter_names(b"global\tfilter.a=b.clean\n"), None);
        assert_eq!(parse_filter_names(b"global\tfilter.clean\n"), None);
    }

    #[test]
    fn the_filters_query_sets_nothing_itself() {
        let a: Vec<String> = filters_args(Path::new("/r"))
            .iter()
            .map(|x| x.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            &a[a.len() - 5..],
            [
                "config",
                "--show-scope",
                "--name-only",
                "--get-regexp",
                "^filter\\."
            ]
        );
        assert!(!a.iter().any(|x| x == "-c"));
    }

    #[test]
    fn every_filter_is_switched_off_with_four_settings() {
        assert!(neutralize_args(&[]).is_empty());
        let a: Vec<String> = neutralize_args(&["lfs".into(), "my.odd name".into()])
            .iter()
            .map(|x| x.to_string_lossy().into_owned())
            .collect();
        let want: Vec<String> = [
            "lfs.clean=",
            "lfs.smudge=",
            "lfs.process=",
            "lfs.required=false",
            "my.odd name.clean=",
            "my.odd name.smudge=",
            "my.odd name.process=",
            "my.odd name.required=false",
        ]
        .iter()
        .flat_map(|k| ["-c".to_string(), format!("filter.{k}")])
        .collect();
        assert_eq!(a, want);
        // and they are part of the status command, before `status`
        let s: Vec<String> = status_args(Path::new("/r"), &["lfs".into()])
            .iter()
            .map(|x| x.to_string_lossy().into_owned())
            .collect();
        let at = s.iter().position(|x| x == "filter.lfs.clean=").unwrap();
        assert!(at < s.iter().position(|x| x == "status").unwrap());
        assert_eq!(s[at - 1], "-c");
    }

    // ---- the provider with a fake git ----

    #[derive(Clone)]
    struct Fake {
        calls: Arc<Mutex<Vec<String>>>,
        now: Arc<Mutex<Instant>>,
        /// The status answer; `None` = timed out.
        status: Arc<Mutex<Option<Ran>>>,
        config: Arc<Mutex<Ran>>,
        /// The answer for the filter names.
        filters: Arc<Mutex<Ran>>,
        /// What the status commands were given.
        status_args: Arc<Mutex<Vec<Vec<String>>>>,
    }

    fn ran(code: i32, out: &[u8]) -> Ran {
        Ran {
            code: Some(code),
            out: out.to_vec(),
            truncated: false,
        }
    }

    fn fake() -> (Git, Fake) {
        let f = Fake {
            calls: Arc::default(),
            now: Arc::new(Mutex::new(Instant::now())),
            status: Arc::new(Mutex::new(Some(ran(0, &z(&["## main", " M a.txt"]))))),
            config: Arc::new(Mutex::new(ran(0, b"local\tcore.bare\n"))),
            filters: Arc::new(Mutex::new(ran(1, b""))),
            status_args: Arc::default(),
        };
        let g = f.clone();
        let runner: Runner = Arc::new(move |args| {
            let mut sub = ["rev-parse", "config", "status"]
                .into_iter()
                .find(|s| args.iter().any(|a| a == s))
                .unwrap()
                .to_string();
            if sub == "config" && args.iter().any(|a| a == "--get-regexp") {
                sub = "filters".into();
            }
            g.calls.lock().unwrap().push(sub.clone());
            if sub == "status" {
                let a = args.iter().map(|a| a.to_string_lossy().into_owned());
                g.status_args.lock().unwrap().push(a.collect());
            }
            match sub.as_str() {
                "rev-parse" => Some(ran(0, b"true\n\n/repo\n")),
                "config" => Some(g.config.lock().unwrap().clone()),
                "filters" => Some(g.filters.lock().unwrap().clone()),
                _ => g.status.lock().unwrap().clone(),
            }
        });
        let n = f.now.clone();
        let git = Git::new(runner, Arc::new(move || *n.lock().unwrap()));
        (git, f)
    }

    impl Fake {
        fn count(&self, sub: &str) -> usize {
            self.calls
                .lock()
                .unwrap()
                .iter()
                .filter(|c| *c == sub)
                .count()
        }
        fn advance(&self, d: Duration) {
            *self.now.lock().unwrap() += d;
        }
    }

    fn has_a(f: &Fetched<Badge>) -> bool {
        f.notes == vec![(os("a.txt"), Badge::Modified)]
    }

    #[test]
    fn the_probe_and_the_config_check_are_kept_per_folder_for_a_while() {
        let (git, f) = fake();
        let d = Path::new("/repo");
        assert!(has_a(&git.fetch(d)));
        assert!(has_a(&git.fetch(d)));
        assert_eq!(
            (f.count("rev-parse"), f.count("config"), f.count("status")),
            (1, 1, 2)
        );
        git.fetch(Path::new("/repo/sub"));
        assert_eq!(f.count("rev-parse"), 2, "another folder is asked");
        f.advance(VERDICT_TTL + Duration::from_secs(1));
        git.fetch(d);
        assert_eq!((f.count("rev-parse"), f.count("config")), (3, 3));
    }

    #[test]
    fn a_repository_with_its_own_filter_is_never_asked_for_status() {
        let (git, f) = fake();
        *f.config.lock().unwrap() = ran(0, b"local\tfilter.x.clean\n");
        let r = git.fetch(Path::new("/repo"));
        assert!(!r.active && r.notes.is_empty());
        assert_eq!(f.count("status"), 0);
    }

    #[test]
    fn the_users_own_filters_do_not_stop_it_and_a_config_error_does() {
        let (git, f) = fake();
        *f.config.lock().unwrap() = ran(0, b"global\tfilter.lfs.clean\n");
        assert!(has_a(&git.fetch(Path::new("/repo"))));
        let (git, f) = fake();
        *f.config.lock().unwrap() = ran(129, b"");
        assert!(!git.fetch(Path::new("/repo")).active);
        assert_eq!(f.count("status"), 0);
    }

    #[test]
    fn the_users_filters_are_switched_off_in_the_status_command() {
        let (git, f) = fake();
        *f.filters.lock().unwrap() = ran(
            0,
            b"global\tfilter.lfs.clean\nsystem\tfilter.lfs.smudge\nglobal\tfilter.x.y.process\n",
        );
        assert!(has_a(&git.fetch(Path::new("/repo"))));
        let a = f.status_args.lock().unwrap()[0].clone();
        for k in [
            "filter.lfs.clean=",
            "filter.x.y.smudge=",
            "filter.lfs.required=false",
        ] {
            assert!(a.iter().any(|x| x == k), "{k} in {a:?}");
        }
    }

    #[test]
    fn filters_that_cannot_be_listed_or_named_refuse() {
        let (git, f) = fake();
        *f.filters.lock().unwrap() = ran(128, b"");
        assert!(!git.fetch(Path::new("/repo")).active);
        let (git, f) = fake();
        *f.filters.lock().unwrap() = ran(0, b"global\tfilter.a=b.clean\n");
        assert!(!git.fetch(Path::new("/repo")).active);
        assert_eq!(f.count("status"), 0);
    }

    #[test]
    fn a_late_answer_keeps_the_last_good_one_and_git_is_left_alone_for_a_while() {
        let (git, f) = fake();
        let d = Path::new("/repo");
        assert!(has_a(&git.fetch(d)));
        *f.status.lock().unwrap() = None;
        let r = git.fetch(d);
        assert!(has_a(&r) && r.active, "the badges stay");
        assert_eq!(f.count("status"), 2);
        // backoff: not asked again, still the same answer
        f.advance(Duration::from_secs(10));
        assert!(has_a(&git.fetch(d)));
        assert_eq!(f.count("status"), 2);
        // another folder of the same repository is left alone too
        git.fetch(Path::new("/repo/sub"));
        assert_eq!(f.count("status"), 2);
        // later it is asked again
        f.advance(BACKOFF);
        *f.status.lock().unwrap() = Some(ran(0, &z(&["## main", "?? n"])));
        let r = git.fetch(d);
        assert_eq!(r.notes, vec![(os("n"), Badge::Untracked)]);
        assert_eq!(f.count("status"), 3);
    }

    #[test]
    fn a_late_answer_with_nothing_before_is_no_badges() {
        let (git, f) = fake();
        *f.status.lock().unwrap() = None;
        let r = git.fetch(Path::new("/repo"));
        assert!(!r.active && r.notes.is_empty());
    }

    #[test]
    fn a_cut_output_is_read_up_to_its_last_whole_record() {
        let (git, f) = fake();
        let mut out = z(&["## main", " M a.txt"]);
        out.extend_from_slice(b"?? half-writ");
        *f.status.lock().unwrap() = Some(Ran {
            code: None,
            out,
            truncated: true,
        });
        let r = git.fetch(Path::new("/repo"));
        assert!(has_a(&r) && r.active, "{r:?}");
    }

    #[test]
    fn git_is_looked_for_in_absolute_path_folders_only() {
        let tmp = tempfile::tempdir().unwrap();
        let (a, b) = (tmp.path().join("a"), tmp.path().join("b"));
        std::fs::create_dir(&a).unwrap();
        std::fs::create_dir(&b).unwrap();
        std::fs::write(b.join("git.exe"), "").unwrap();
        let path =
            std::env::join_paths([PathBuf::from("."), PathBuf::from("rel"), a, b.clone()]).unwrap();
        assert_eq!(
            find_in_path("git", &path, &[".exe", ".cmd"]),
            Some(b.join("git.exe"))
        );
        assert_eq!(find_in_path("git", &path, &[".cmd"]), None);
        // a file in the current folder is not found through a relative entry
        let rel = std::env::join_paths([PathBuf::from(".")]).unwrap();
        assert_eq!(find_in_path("Cargo", &rel, &[".toml"]), None);
    }
}
