//! Reading and writing crontabs (HDIR-326): the [`Runner`] that reaches
//! `crontab` (this computer, or a server, read-only), and the write
//! sequence. Everything here blocks: a worker thread only.

use std::ffi::{OsStr, OsString};
use std::fs::TryLockError;
use std::io::{Seek, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::cron_schedule::{Dst, parse_offset};
use crate::cron_sys::{
    Family, Read, SystemJob, Timer, WriteRefusal, backup_name, check_install, check_unchanged,
    classify_read, cron_d_name, install_error, install_stdin_args, install_warning, list_args,
    parse_system_crontab, parse_timers, timers_args, unwritable, verify,
};
use crate::docker::OUTPUT_CAP;
use crate::docker_run::run_capped;
use crate::monitor_remote::run_bounded;
use crate::services::{Mode, remote_script};
use crate::session::{CmdOutput, RemoteSession, run_through_files};

/// The read-only sources beside the user's crontab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct System {
    pub jobs: Vec<SystemJob>,
    /// systemd timers, with whether they are the user's own.
    pub timers: Vec<(Timer, bool)>,
    /// What could not be read.
    pub notes: Vec<String>,
    /// A server's offset from UTC, seconds; `None` for this computer.
    pub offset: Option<i64>,
    pub dst: Dst,
    /// Whose crontab this is.
    pub user: Option<User>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct User {
    pub name: String,
    pub root: bool,
}

impl Default for System {
    fn default() -> Self {
        System {
            jobs: Vec::new(),
            timers: Vec::new(),
            notes: Vec::new(),
            offset: None,
            dst: Dst::CatchUp,
            user: None,
        }
    }
}

/// How crontabs are reached.
pub trait Runner: Send + Sync {
    /// `crontab -l`.
    fn list(&self, cancel: &AtomicBool) -> CmdOutput;
    /// `crontab -` with `content` on stdin.
    fn install(&self, content: &[u8], cancel: &AtomicBool) -> Result<CmdOutput, String>;
    fn system(&self, cancel: &AtomicBool) -> System;
    /// The server this is about (`None`: this computer).
    fn host(&self) -> Option<String> {
        None
    }
    /// Why nothing can be shown here at all.
    fn unsupported(&self) -> Option<String> {
        None
    }
    /// Why nothing can be written here.
    fn read_only(&self) -> Option<String> {
        None
    }
    /// How long a write waits for another hdir's to end.
    fn lock_wait(&self) -> Duration {
        LOCK_WAIT
    }
}

pub const LOCK_WAIT: Duration = Duration::from_secs(10);
const LOCK_POLL: Duration = Duration::from_millis(50);

/// Reaches nothing: what tests get, so that none of them can start the real
/// `crontab`.
pub struct Unavailable;

impl Runner for Unavailable {
    fn list(&self, _c: &AtomicBool) -> CmdOutput {
        CmdOutput {
            code: Some(crate::services::MISSING_CODE),
            stdout: Vec::new(),
            stderr: b"hdir: crontab not found".to_vec(),
        }
    }
    fn install(&self, _content: &[u8], c: &AtomicBool) -> Result<CmdOutput, String> {
        Ok(self.list(c))
    }
    fn system(&self, _c: &AtomicBool) -> System {
        System::default()
    }
}

/// This computer's cron.
pub struct LocalRunner {
    /// The `crontab` program.
    pub crontab: OsString,
    /// Where `etc/` is (`/`).
    pub root: PathBuf,
    /// The `systemctl` program, where there are timers.
    pub systemctl: Option<OsString>,
    pub windows: bool,
}

/// How long a read and an install may take (macOS may ask for permission).
const READ_TIMEOUT: Duration = Duration::from_secs(15);
const INSTALL_TIMEOUT: Duration = Duration::from_secs(120);
/// The most that is read of one system file.
const MAX_FILE: u64 = 1 << 20;

/// What the screen shows: the user's crontab and the read-only sources.
#[derive(Debug, Clone)]
pub struct Snapshot {
    pub read: Read,
    pub system: System,
}

pub fn load(r: &dyn Runner, cancel: &AtomicBool) -> Snapshot {
    Snapshot {
        read: read(r, cancel),
        system: r.system(cancel),
    }
}

impl LocalRunner {
    pub fn system_one() -> Self {
        LocalRunner {
            crontab: "crontab".into(),
            root: "/".into(),
            systemctl: cfg!(target_os = "linux").then(|| "systemctl".into()),
            windows: cfg!(windows),
        }
    }

    /// `env LC_ALL=C program args...`
    fn argv(program: &OsStr, args: &[String]) -> Vec<OsString> {
        ["env".into(), "LC_ALL=C".into(), program.to_os_string()]
            .into_iter()
            .chain(args.iter().skip(1).map(OsString::from))
            .collect()
    }

    /// The text of a system file, only if it is a plain one of a sane size
    /// (reading a FIFO would hang). `Ok(None)`: not there.
    fn file(path: &Path) -> Result<Option<Vec<u8>>, String> {
        let shown = crate::compare_view::sanitize(&path.display().to_string());
        let cannot = |why: String| crate::tr!("{shown}: {why}", "{shown}: {why}");
        let meta = match std::fs::metadata(path) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(cannot(e.to_string())),
        };
        if !meta.is_file() {
            return Err(cannot(crate::tr!("일반 파일이 아님", "not a regular file")));
        }
        if meta.len() > MAX_FILE {
            return Err(cannot(crate::tr!("너무 큼", "too large")));
        }
        std::fs::read(path)
            .map(Some)
            .map_err(|e| cannot(e.to_string()))
    }
}

impl Runner for LocalRunner {
    fn list(&self, cancel: &AtomicBool) -> CmdOutput {
        let argv = Self::argv(&self.crontab, &list_args());
        run_capped(&argv, READ_TIMEOUT, cancel, OUTPUT_CAP)
    }

    fn install(&self, content: &[u8], cancel: &AtomicBool) -> Result<CmdOutput, String> {
        let stdin = tempfile::tempfile()
            .and_then(|mut f| {
                f.write_all(content)?;
                f.rewind()?;
                Ok(f)
            })
            .map_err(|e| e.to_string())?;
        let argv = Self::argv(&self.crontab, &install_stdin_args());
        Ok(run_through_files(&argv, Some(stdin), INSTALL_TIMEOUT, Some(cancel), false).0)
    }

    fn system(&self, cancel: &AtomicBool) -> System {
        let etc = self.root.join("etc");
        let family = if etc.join("debian_version").exists() {
            Family::Debian
        } else {
            Family::Cronie
        };
        let mut out = System {
            dst: if cfg!(target_os = "linux") {
                Dst::CatchUp
            } else {
                Dst::Clock
            },
            user: effective_user(),
            ..System::default()
        };
        let mut names: Vec<OsString> = match std::fs::read_dir(etc.join("cron.d")) {
            Ok(dir) => dir
                .flatten()
                .map(|e| e.file_name())
                .filter(|n| n.to_str().is_some_and(|n| cron_d_name(n, family)))
                .collect(),
            Err(e) => {
                if e.kind() != std::io::ErrorKind::NotFound {
                    out.notes
                        .push(crate::tr!("cron.d를 읽지 못함: {e}", "cron.d: {e}"));
                }
                Vec::new()
            }
        };
        names.sort();
        let files = std::iter::once(etc.join("crontab"))
            .chain(names.iter().map(|n| etc.join("cron.d").join(n)));
        for path in files.take(MAX_FILES) {
            match Self::file(&path) {
                Ok(Some(text)) => {
                    let source = path
                        .strip_prefix(&self.root)
                        .map_or_else(|_| path.clone(), |p| Path::new("/").join(p));
                    out.jobs
                        .extend(parse_system_crontab(&source.display().to_string(), &text));
                }
                Ok(None) => {}
                Err(why) => out.notes.push(why),
            }
        }
        if let Some(systemctl) = &self.systemctl {
            for user in [false, true] {
                let argv = Self::argv(systemctl, &timers_args(user));
                let o = run_capped(&argv, READ_TIMEOUT, cancel, OUTPUT_CAP);
                add_timers(&mut out, &o, user);
            }
        }
        out
    }

    fn unsupported(&self) -> Option<String> {
        self.windows.then(|| {
            crate::tr!(
                "Windows에서는 지원하지 않음 (예약 작업)",
                "Scheduled jobs are not supported on Windows"
            )
        })
    }
}

#[cfg(unix)]
fn effective_user() -> Option<User> {
    // SAFETY: geteuid has no preconditions and cannot fail.
    let uid = unsafe { libc::geteuid() };
    Some(User {
        name: crate::panel::owner_for(uid).to_string(),
        root: uid == 0,
    })
}

#[cfg(not(unix))]
fn effective_user() -> Option<User> {
    None
}

/// The most system files read.
const MAX_FILES: usize = 200;

fn add_timers(out: &mut System, o: &CmdOutput, user: bool) {
    if o.code == Some(0) {
        out.timers
            .extend(parse_timers(&o.stdout).into_iter().map(|t| (t, user)));
        return;
    }
    let text = String::from_utf8_lossy(&o.stderr);
    let why = text.lines().map(str::trim).find(|l| !l.is_empty());
    let why = crate::docker::clip(why.unwrap_or("systemctl"), 200);
    out.notes.push(if user {
        crate::tr!("사용자 타이머: {why}", "User timers: {why}")
    } else {
        crate::tr!("타이머: {why}", "Timers: {why}")
    });
}

/// What the server prints for [`REMOTE_SCRIPT`]: its offset, its family,
/// the user (number and name) and each system file, all NUL-ended.
pub fn parse_remote_system(out: &[u8]) -> System {
    // past the cap the script stopped: keep what is whole
    let cut = out.len() > REMOTE_CAP;
    let out = if cut {
        let kept = &out[..REMOTE_CAP];
        let end = kept.iter().rposition(|c| *c == 0).map_or(0, |i| i + 1);
        &kept[..end]
    } else {
        out
    };
    let mut parts = out.split(|c| *c == 0);
    let offset = parts
        .next()
        .and_then(|p| parse_offset(&String::from_utf8_lossy(p)));
    let family = match parts.next() {
        Some(p) if p.starts_with(b"debian") => Family::Debian,
        _ => Family::Cronie,
    };
    let user = parts.next().and_then(|p| {
        let text = String::from_utf8_lossy(p);
        let mut lines = text.lines();
        let uid = lines.next()?;
        let name = lines.next().filter(|n| !n.is_empty())?;
        Some(User {
            name: name.to_string(),
            root: uid == "0",
        })
    });
    let mut system = System {
        offset,
        user,
        ..System::default()
    };
    while let (Some(name), Some(text)) = (parts.next(), parts.next()) {
        let name = String::from_utf8_lossy(name).into_owned();
        let keep = match name.strip_prefix("/etc/cron.d/") {
            Some(n) => cron_d_name(n, family),
            None => name == "/etc/crontab",
        };
        if keep {
            system.jobs.extend(parse_system_crontab(&name, text));
        }
    }
    if cut {
        system.notes.push(crate::tr!(
            "서버의 시스템 파일이 너무 커서 잘림: 일부만 보임",
            "The server's system files are too large and were cut: only some are shown"
        ));
    }
    system
}

/// Reads only: `date +%z`, the family, the user and the system files, no more
/// than [`REMOTE_CAP`] (and one byte, which says there was more).
pub const REMOTE_SCRIPT: &[u8] = b"LC_ALL=C; export LC_ALL; { date +%z; printf '\\0'; \
[ -f /etc/debian_version ] && echo debian; printf '\\0'; id -u; id -un; printf '\\0'; \
for f in /etc/crontab /etc/cron.d/*; do [ -f \"$f\" ] || continue; \
printf '%s\\0' \"$f\"; head -c 1048576 \"$f\" | tr -d '\\000'; printf '\\0'; done; \
} | head -c 4194305; exit 0";

/// A server's cron, read-only in this version.
pub struct RemoteRunner {
    pub session: Arc<RemoteSession>,
}

impl RemoteRunner {
    fn run(&self, script: &[u8], cancel: &AtomicBool) -> CmdOutput {
        match run_bounded(&self.session, script, cancel, READ_TIMEOUT) {
            Ok(out) => out,
            Err(why) => CmdOutput {
                code: None,
                stdout: Vec::new(),
                stderr: why.into_bytes(),
            },
        }
    }
}

impl Runner for RemoteRunner {
    fn list(&self, cancel: &AtomicBool) -> CmdOutput {
        let mut out = self.run(
            &remote_script(&list_args(), Mode::Capped(OUTPUT_CAP)),
            cancel,
        );
        // the program's SIGPIPE: the cut is told by the length
        if out.code == Some(141) && out.stdout.len() >= OUTPUT_CAP {
            out.code = Some(0);
        }
        out
    }

    fn install(&self, _content: &[u8], _cancel: &AtomicBool) -> Result<CmdOutput, String> {
        Err(self.read_only().unwrap_or_default())
    }

    fn system(&self, cancel: &AtomicBool) -> System {
        let o = self.run(REMOTE_SCRIPT, cancel);
        let mut system = parse_remote_system(&o.stdout);
        if o.code != Some(0) {
            let why = String::from_utf8_lossy(&o.stderr);
            let why = crate::docker::clip(why.lines().next().unwrap_or(""), 200);
            system.notes.push(crate::tr!(
                "서버의 시스템 작업을 읽지 못함: {why}",
                "Could not read the server's system jobs: {why}"
            ));
        }
        system.dst = match self.session.os {
            crate::remote::RemoteOs::Bsd => Dst::Clock,
            _ => Dst::CatchUp,
        };
        if system.dst == Dst::CatchUp {
            for user in [false, true] {
                let script = remote_script(&timers_args(user), Mode::Capped(OUTPUT_CAP));
                let o = self.run(&script, cancel);
                add_timers(&mut system, &o, user);
            }
        }
        system
    }

    fn host(&self) -> Option<String> {
        Some(self.session.name.clone())
    }

    fn read_only(&self) -> Option<String> {
        Some(crate::tr!(
            "서버의 crontab 편집은 다음 버전에서 됩니다",
            "Editing a server's crontab comes in the next version"
        ))
    }
}

/// `crontab -l`, read once more when it failed (cronie's first run makes its
/// spool directory and says so on stderr).
pub fn read(r: &dyn Runner, cancel: &AtomicBool) -> Read {
    let once = || classify_read(&r.list(cancel), OUTPUT_CAP);
    match once() {
        Read::Failed(_) => once(),
        other => other,
    }
}

/// Why a write did not end well.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WriteError {
    /// Nothing was written.
    Refused(WriteRefusal),
    /// Nothing was written: the writing thread or `crontab` did not start.
    NotStarted(String),
    /// Nothing was written: another hdir holds the lock.
    Busy,
    /// Nothing was written: the lock could not be made or taken.
    Lock(String),
    /// Nothing was written: no backup could be made.
    Backup(String),
    /// The install failed; the crontab read back is as before.
    Install(String),
    /// What reads back is not what was written, or cannot be read.
    Unverified(String, Option<PathBuf>),
}

impl WriteError {
    pub fn message(&self) -> String {
        match self {
            WriteError::Refused(r) => r.message(),
            WriteError::NotStarted(why) => crate::tr!(
                "쓰기를 시작하지 못해 쓰지 않음: {why}",
                "The write could not start, nothing was written: {why}"
            ),
            WriteError::Busy => crate::tr!(
                "다른 hdir가 이 crontab을 쓰는 중이라 쓰지 않음",
                "not written: another hdir is writing this crontab"
            ),
            WriteError::Lock(why) => crate::tr!(
                "잠금 폴더를 쓸 수 없어 쓰지 않음: {why}",
                "not written: the lock folder cannot be used: {why}"
            ),
            WriteError::Backup(why) => crate::tr!(
                "백업을 만들지 못해 쓰지 않음: {why}",
                "No backup could be made, nothing was written: {why}"
            ),
            WriteError::Install(why) => why.clone(),
            WriteError::Unverified(why, Some(b)) => {
                let b = b.display();
                crate::tr!(
                    "설치 결과를 확인하지 못함: {why} (이전 내용: {b})",
                    "The result of the install is not confirmed: {why} (before: {b})"
                )
            }
            WriteError::Unverified(why, None) => crate::tr!(
                "설치 결과를 확인하지 못함: {why}",
                "The result of the install is not confirmed: {why}"
            ),
        }
    }
}

/// What a good write says.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Written {
    pub warning: Option<String>,
    pub backup: Option<PathBuf>,
}

/// How many backups are kept.
pub const KEEP_BACKUPS: usize = 20;
const BACKUP_PREFIX: &str = "crontab-";

/// The lock file of the writes of this user.
/// Where backups go: `default` (in the user's cache folder) when `euid` owns
/// all of `owners`, else a folder in `euid`'s own home, so that `sudo hdir`
/// leaves none of root's files with the user. None when it has no home: what
/// needs a backup is then not written.
#[cfg(unix)]
pub fn backups_dir(
    default: PathBuf,
    own_home: impl FnOnce() -> Option<PathBuf>,
    euid: u32,
    owners: &[u32],
) -> Option<PathBuf> {
    if !owners.is_empty() && owners.iter().all(|&o| o == euid) {
        return Some(default);
    }
    own_home().map(|h| h.join(".cache").join(crate::APP_NAME).join("cron-backup"))
}

/// The owners of `home`, and of what there is of `dir`: each folder below
/// `home`, or the nearest one when `dir` is elsewhere. A link counts as its
/// maker's, not as what it leads to.
#[cfg(unix)]
pub fn owners_along(dir: &Path, home: Option<&Path>) -> Vec<u32> {
    use std::os::unix::fs::MetadataExt;
    let owner = |p: &Path| p.symlink_metadata().ok().map(|m| m.uid());
    match home.filter(|h| dir.starts_with(h)) {
        Some(home) => dir
            .ancestors()
            .take_while(|p| p.starts_with(home))
            .filter_map(owner)
            .collect(),
        None => home
            .and_then(owner)
            .into_iter()
            .chain(dir.ancestors().find_map(owner))
            .collect(),
    }
}

/// The home of account `uid` as the system names it, not `$HOME`.
#[cfg(unix)]
pub fn home_of(uid: u32) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    crate::permdel::grow_buffer(libc::ERANGE, |buf| {
        // SAFETY: `pwd` and `buf` outlive the call; `result` points into them.
        unsafe {
            let mut pwd: libc::passwd = std::mem::zeroed();
            let mut result: *mut libc::passwd = std::ptr::null_mut();
            let rc = libc::getpwuid_r(
                uid,
                &mut pwd,
                buf.as_mut_ptr().cast(),
                buf.len(),
                &mut result,
            );
            if rc != 0 {
                return Err(rc);
            }
            if result.is_null() || pwd.pw_dir.is_null() {
                return Ok(None);
            }
            let dir = std::ffi::CStr::from_ptr(pwd.pw_dir).to_bytes().to_vec();
            Ok((!dir.is_empty()).then(|| PathBuf::from(std::ffi::OsString::from_vec(dir))))
        }
    })
}

/// One for each user: under `sudo` the folder may be the user's, and a file
/// of root's there would stop the user's own writes. Their crontabs are not
/// the same one anyway.
fn lock_path(dir: &Path) -> PathBuf {
    #[cfg(unix)]
    // SAFETY: geteuid has no preconditions and cannot fail.
    let name = format!(".lock-{}", unsafe { libc::geteuid() });
    #[cfg(not(unix))]
    let name = ".lock".to_string();
    dir.join(name)
}

/// Held for a whole write, so that two hdir take turns. It is let go when the
/// file is closed. `crontab -e` knows nothing of it. Another's is waited for
/// as long as `wait`, on the write thread.
fn lock(dir: &Path, wait: Duration, cancel: &AtomicBool) -> Result<std::fs::File, WriteError> {
    let failed = |why: String| WriteError::Lock(why);
    crate::config::make_cache_dir(dir).map_err(failed)?;
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let file = options
        .open(lock_path(dir))
        .map_err(|e| failed(e.to_string()))?;
    let start = Instant::now();
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(TryLockError::WouldBlock) => {}
            Err(TryLockError::Error(e)) => return Err(failed(e.to_string())),
        }
        if start.elapsed() >= wait || cancel.load(Ordering::Relaxed) {
            return Err(WriteError::Busy);
        }
        std::thread::sleep(LOCK_POLL);
    }
}

/// The most that is read of a server's system files.
pub const REMOTE_CAP: usize = 4 << 20;

type Fill = fn(&mut std::fs::File, &[u8]) -> std::io::Result<()>;

/// Keep `bytes` in a new 0600 file of `dir`, read it back, and drop the
/// oldest ones. What could not be kept whole is removed.
fn back_up(dir: &Path, bytes: &[u8], now: i64) -> Result<PathBuf, String> {
    back_up_with(dir, bytes, now, |f, b| f.write_all(b))
}

fn back_up_with(dir: &Path, bytes: &[u8], now: i64, fill: Fill) -> Result<PathBuf, String> {
    crate::config::make_cache_dir(dir)?;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut last = String::new();
    for seq in 0..100 {
        let path = dir.join(backup_name(now, None, seq));
        match options.open(&path) {
            Ok(mut f) => {
                let kept = fill(&mut f, bytes)
                    .and_then(|()| f.sync_all())
                    .and_then(|()| std::fs::read(&path))
                    .map_err(|e| e.to_string())
                    .and_then(|back| {
                        (back == bytes).then_some(()).ok_or_else(|| {
                            crate::tr!(
                                "다시 읽은 백업이 다름",
                                "the backup does not read back the same"
                            )
                        })
                    });
                if let Err(why) = kept {
                    let _ = std::fs::remove_file(&path);
                    return Err(why);
                }
                prune(dir, &path);
                return Ok(path);
            }
            Err(e) => last = e.to_string(),
        }
    }
    Err(last)
}

/// Drop all but the newest [`KEEP_BACKUPS`], by modification time (then by
/// name). The one just made stays, whatever a clock says.
fn prune(dir: &Path, made: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut others: Vec<(std::time::SystemTime, OsString)> = entries
        .flatten()
        .filter(|e| {
            e.file_name()
                .to_str()
                .is_some_and(|n| n.starts_with(BACKUP_PREFIX))
                && e.path() != made
        })
        .map(|e| {
            let at = e.metadata().and_then(|m| m.modified());
            (at.unwrap_or(std::time::UNIX_EPOCH), e.file_name())
        })
        .collect();
    others.sort();
    let extra = others.len().saturating_sub(KEEP_BACKUPS - 1);
    for (_, name) in others.into_iter().take(extra) {
        let _ = std::fs::remove_file(dir.join(name));
    }
}

/// Re-read, refuse if changed, back up, re-read again (so that the time in
/// which another program's change is lost is as short as it can be here),
/// install, re-read and verify.
pub fn write(
    r: &dyn Runner,
    backups: Option<&Path>,
    loaded: &Read,
    new: &[u8],
    allow_empty: bool,
    now: i64,
    cancel: &AtomicBool,
) -> Result<Written, WriteError> {
    // one write at a time, whichever pane asked
    static ONE: Mutex<()> = Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(why) = r.unsupported().or_else(|| r.read_only()) {
        return Err(WriteError::Refused(WriteRefusal::NotAllowed(why)));
    }
    check_install(new, allow_empty).map_err(WriteError::Refused)?;
    let writable = |bytes: &[u8]| match unwritable(bytes) {
        Some(u) => Err(WriteError::Refused(WriteRefusal::Unwritable(u))),
        None => Ok(()),
    };
    writable(new)?;
    let _lock = match backups {
        Some(dir) => Some(lock(dir, r.lock_wait(), cancel)?),
        None => None,
    };
    let current = read(r, cancel);
    check_unchanged(loaded, &current).map_err(WriteError::Refused)?;
    if let Read::Content(old) = &current {
        writable(old)?;
    }
    let backup = match &current {
        Read::Content(old) if !old.is_empty() => {
            let dir = backups.ok_or_else(|| {
                WriteError::Backup(crate::tr!("캐시 폴더가 없음", "there is no cache folder"))
            })?;
            Some(back_up(dir, old, now).map_err(WriteError::Backup)?)
        }
        _ => None,
    };
    // against what the backup holds: the backup's fsync takes time
    check_unchanged(&current, &read(r, cancel)).map_err(WriteError::Refused)?;
    let out = r.install(new, cancel).map_err(WriteError::NotStarted)?;
    let after = read(r, cancel);
    match verify(new, &after) {
        // installed, whatever the command's end said (a timeout)
        Ok(()) => Ok(Written {
            warning: install_warning(&out),
            backup,
        }),
        Err(_) if out.code != Some(0) && check_unchanged(&current, &after).is_ok() => {
            Err(WriteError::Install(install_error(&out)))
        }
        Err(e) => {
            let why = if out.code == Some(0) {
                e.message()
            } else {
                install_error(&out)
            };
            Err(WriteError::Unverified(why, backup))
        }
    }
}

#[cfg(test)]
pub mod fake {
    use super::*;
    use std::sync::{Arc, Mutex};

    /// A crontab in memory, with every step recorded.
    #[derive(Default)]
    pub struct Fake {
        pub state: Mutex<State>,
    }

    #[derive(Default)]
    pub struct State {
        /// `None`: no crontab.
        pub tab: Option<Vec<u8>>,
        /// Answers for the next `list` calls, before `tab` is looked at.
        pub lists: Vec<CmdOutput>,
        /// The next install answers this and changes nothing.
        pub refuse: Option<CmdOutput>,
        /// Printed by a successful install.
        pub warn: String,
        /// The install keeps something else than it was given.
        pub mangle: bool,
        /// The next install installs and then does not end.
        pub hang: bool,
        /// The next install cannot be started.
        pub no_stdin: Option<String>,
        pub calls: Vec<String>,
        pub read_only: Option<String>,
        pub lock_wait: Option<Duration>,
        pub unsupported: Option<String>,
        pub host: Option<String>,
        pub system: System,
    }

    impl Fake {
        pub fn with(tab: &str) -> Arc<Fake> {
            let f = Fake::default();
            f.state.lock().unwrap().tab = Some(tab.into());
            Arc::new(f)
        }

        pub fn tab(&self) -> Option<String> {
            let s = self.state.lock().unwrap();
            s.tab
                .as_ref()
                .map(|t| String::from_utf8_lossy(t).into_owned())
        }

        pub fn calls(&self) -> Vec<String> {
            self.state.lock().unwrap().calls.clone()
        }
    }

    pub fn out(code: i32, stdout: &[u8], stderr: &str) -> CmdOutput {
        CmdOutput {
            code: Some(code),
            stdout: stdout.to_vec(),
            stderr: stderr.into(),
        }
    }

    impl Runner for Fake {
        fn list(&self, _c: &AtomicBool) -> CmdOutput {
            let mut s = self.state.lock().unwrap();
            s.calls.push("list".into());
            if !s.lists.is_empty() {
                return s.lists.remove(0);
            }
            match &s.tab {
                Some(t) => out(0, t, ""),
                None => out(1, b"", "no crontab for tester\n"),
            }
        }
        fn install(&self, content: &[u8], _c: &AtomicBool) -> Result<CmdOutput, String> {
            let mut s = self.state.lock().unwrap();
            s.calls.push("install".into());
            if let Some(why) = s.no_stdin.take() {
                return Err(why);
            }
            if let Some(o) = s.refuse.take() {
                return Ok(o);
            }
            let mut t = content.to_vec();
            if s.mangle {
                t.extend_from_slice(b"# mangled\n");
            }
            s.tab = Some(t);
            if std::mem::take(&mut s.hang) {
                return Ok(CmdOutput {
                    code: None,
                    stdout: Vec::new(),
                    stderr: Vec::new(),
                });
            }
            Ok(out(0, b"", &s.warn))
        }
        fn system(&self, _c: &AtomicBool) -> System {
            self.state.lock().unwrap().system.clone()
        }
        fn read_only(&self) -> Option<String> {
            self.state.lock().unwrap().read_only.clone()
        }
        fn lock_wait(&self) -> Duration {
            let wait = self.state.lock().unwrap().lock_wait;
            wait.unwrap_or(LOCK_WAIT)
        }
        fn unsupported(&self) -> Option<String> {
            self.state.lock().unwrap().unsupported.clone()
        }
        fn host(&self) -> Option<String> {
            self.state.lock().unwrap().host.clone()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fake::{Fake, out};
    use super::*;
    use crate::cron_sys::ReadError;
    use crate::i18n::{Lang, with_lang};

    static NO: AtomicBool = AtomicBool::new(false);
    const ROCKY_FIRST: &str = "/var/spool/cron: No such file or directory\n\
/var/spool/cron: created\nno crontab for tester\n";

    #[test]
    fn a_failed_read_is_tried_once_more_and_no_more() {
        let f = std::sync::Arc::new(Fake::default());
        f.state.lock().unwrap().lists = vec![out(1, b"", ROCKY_FIRST)];
        assert_eq!(read(&*f, &NO), Read::Empty);
        assert_eq!(f.calls(), ["list", "list"]);

        let deny = "You (tester) are not allowed to use this program (crontab)\n";
        let f = Fake::with("1 * * * * a\n");
        f.state.lock().unwrap().lists = vec![out(1, b"", deny), out(1, b"", deny)];
        assert!(matches!(
            read(&*f, &NO),
            Read::Failed(ReadError::Refused(_))
        ));
        assert_eq!(f.calls().len(), 2);

        let f = Fake::with("A=1\n");
        assert_eq!(read(&*f, &NO), Read::Content(b"A=1\n".to_vec()));
        assert_eq!(f.calls().len(), 1);
    }

    fn content(s: &str) -> Read {
        Read::Content(s.into())
    }

    fn put(
        f: &Fake,
        dir: &Path,
        loaded: &str,
        new: &str,
        allow_empty: bool,
    ) -> Result<Written, WriteError> {
        write(
            f,
            Some(dir),
            &content(loaded),
            new.as_bytes(),
            allow_empty,
            1_700_000_000,
            &NO,
        )
    }

    fn files(dir: &Path) -> Vec<PathBuf> {
        let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
            .map(|d| {
                d.flatten()
                    .map(|e| e.path())
                    // the lock file is no backup
                    .filter(|p| !p.to_string_lossy().contains(".lock"))
                    .collect()
            })
            .unwrap_or_default();
        v.sort();
        v
    }

    #[test]
    fn the_steps_are_read_backup_install_read() {
        let dir = tempfile::tempdir().unwrap();
        let backups = dir.path().join("백업 'a b'");
        let f = Fake::with("1 * * * * a\n");
        let done = put(&f, &backups, "1 * * * * a\n", "2 * * * * a\n", false).unwrap();
        assert_eq!(f.calls(), ["list", "list", "install", "list"]);
        assert_eq!(f.tab().unwrap(), "2 * * * * a\n");
        let b = done.backup.unwrap();
        assert_eq!(std::fs::read(&b).unwrap(), b"1 * * * * a\n");
        assert_eq!(files(&backups), std::slice::from_ref(&b));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&b).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        // a second write in the same second gets a name of its own
        put(&f, &backups, "2 * * * * a\n", "3 * * * * a\n", false).unwrap();
        assert_eq!(files(&backups).len(), 2);
    }

    #[test]
    fn only_the_newest_backups_stay() {
        let dir = tempfile::tempdir().unwrap();
        let f = Fake::with("0\n");
        for i in 0..KEEP_BACKUPS + 3 {
            let (old, new) = (f.tab().unwrap(), format!("# {i}\n"));
            write(
                &*f,
                Some(dir.path()),
                &content(&old),
                new.as_bytes(),
                false,
                1_700_000_000 + i as i64,
                &NO,
            )
            .unwrap();
        }
        let left = files(dir.path());
        assert_eq!(left.len(), KEEP_BACKUPS);
        assert_eq!(std::fs::read(&left[0]).unwrap(), b"# 2\n");
    }

    #[test]
    fn a_change_underneath_or_a_failed_read_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let f = Fake::with("x\n");
        let e = put(&f, dir.path(), "old\n", "new\n", false).unwrap_err();
        assert_eq!(e, WriteError::Refused(WriteRefusal::Changed));
        let deny = out(1, b"", "crontab: Permission denied\n");
        f.state.lock().unwrap().lists = vec![deny.clone(), deny];
        let e = put(&f, dir.path(), "x\n", "new\n", false).unwrap_err();
        assert!(matches!(
            e,
            WriteError::Refused(WriteRefusal::Unreadable(_))
        ));
        assert!(!f.calls().contains(&"install".to_string()));
        assert!(files(dir.path()).is_empty());
    }

    #[test]
    fn an_empty_install_is_refused_before_anything_is_touched() {
        let dir = tempfile::tempdir().unwrap();
        let f = Fake::with("1 * * * * a\n");
        let e = put(&f, dir.path(), "1 * * * * a\n", "", false).unwrap_err();
        assert_eq!(e, WriteError::Refused(WriteRefusal::Empty));
        assert!(f.calls().is_empty() && files(dir.path()).is_empty());
        put(&f, dir.path(), "1 * * * * a\n", "", true).unwrap();
        assert_eq!(f.tab().unwrap(), "");
    }

    #[test]
    fn the_first_job_needs_no_backup() {
        let dir = tempfile::tempdir().unwrap();
        let f = std::sync::Arc::new(Fake::default());
        let done = write(&*f, Some(dir.path()), &Read::Empty, b"a\n", false, 0, &NO).unwrap();
        assert_eq!(done.backup, None);
        assert_eq!(f.tab().unwrap(), "a\n");
    }

    #[test]
    fn no_backup_means_no_write() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("f");
        std::fs::write(&file, "").unwrap();
        let f = Fake::with("x\n");
        for backups in [None, Some(file.join("sub"))] {
            let e = write(
                &*f,
                backups.as_deref(),
                &content("x\n"),
                b"y\n",
                false,
                0,
                &NO,
            )
            .unwrap_err();
            // no folder: a backup cannot be made; a bad one: no lock
            match backups {
                None => assert!(matches!(e, WriteError::Backup(_)), "{e:?}"),
                Some(_) => assert!(matches!(e, WriteError::Lock(_)), "{e:?}"),
            }
        }
        assert!(!f.calls().contains(&"install".to_string()));
    }

    #[test]
    fn a_refused_install_a_warning_and_a_mismatch() {
        let dir = tempfile::tempdir().unwrap();
        let f = Fake::with("x\n");
        f.state.lock().unwrap().refuse = Some(out(
            1,
            b"",
            "\"-\":1: bad minute\nInvalid crontab file, can't install.\n",
        ));
        let e = put(&f, dir.path(), "x\n", "y\n", false).unwrap_err();
        let m = with_lang(Lang::En, || e.message());
        assert!(
            matches!(e, WriteError::Install(_)) && m.contains("bad minute"),
            "{m}"
        );
        assert_eq!(f.tab().unwrap(), "x\n");

        f.state.lock().unwrap().warn = "Warning: Step size 90\n".into();
        let done = put(&f, dir.path(), "x\n", "y\n", false).unwrap();
        assert_eq!(done.warning.as_deref(), Some("Warning: Step size 90"));

        f.state.lock().unwrap().mangle = true;
        let e = put(&f, dir.path(), "y\n", "z\n", false).unwrap_err();
        let WriteError::Unverified(_, Some(backup)) = &e else {
            panic!("{e:?}");
        };
        let m = with_lang(Lang::En, || e.message());
        assert!(m.contains(&backup.display().to_string()), "{m}");
    }

    /// A shell script that keeps its crontab in a file beside it.
    #[cfg(unix)]
    pub(crate) fn script_crontab(dir: &Path) -> LocalRunner {
        let program = dir.join("crontab");
        crate::testutil::write_script(
            &program,
            r#"#!/bin/sh
t="${0%/*}/tab"
case "$1" in
  -l) [ -f "$t" ] && { /bin/cat "$t"; exit 0; }; echo "no crontab for tester" >&2; exit 1 ;;
  -) /bin/cat > "$t" ;;
esac
"#,
        );
        LocalRunner {
            crontab: program.into(),
            root: dir.to_path_buf(),
            systemctl: None,
            windows: false,
        }
    }

    #[cfg(unix)]
    #[test]
    fn the_local_runner_reads_and_installs_through_the_program() {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("a b '한글\"");
        std::fs::create_dir(&sub).unwrap();
        let r = script_crontab(&sub);
        assert_eq!(read(&r, &NO), Read::Empty);
        let new = b"1 * * * * echo '\xed\x95\x9c' \"x\"  \n";
        write(&r, Some(&sub.join("b")), &Read::Empty, new, false, 0, &NO).unwrap();
        assert_eq!(read(&r, &NO), Read::Content(new.to_vec()));
    }

    #[cfg(unix)]
    #[test]
    fn system_files_are_read_and_only_plain_ones() {
        let dir = tempfile::tempdir().unwrap();
        let etc = dir.path().join("etc");
        std::fs::create_dir_all(etc.join("cron.d")).unwrap();
        std::fs::write(etc.join("debian_version"), "12\n").unwrap();
        std::fs::write(etc.join("crontab"), "1 * * * * root a\n").unwrap();
        std::fs::write(etc.join("cron.d/ok"), "2 * * * * root b\n").unwrap();
        std::fs::write(etc.join("cron.d/x.dpkg-old"), "3 * * * * root c\n").unwrap();
        let fifo =
            std::ffi::CString::new(etc.join("cron.d/fifo").to_str().unwrap().as_bytes()).unwrap();
        // SAFETY: a NUL-terminated path
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        std::fs::write(etc.join("cron.d/huge"), vec![b'#'; 2 << 20]).unwrap();
        let r = LocalRunner {
            crontab: "/nonexistent".into(),
            root: dir.path().to_path_buf(),
            systemctl: None,
            windows: false,
        };
        let s = r.system(&NO);
        let got: Vec<&[u8]> = s.jobs.iter().map(|j| &j.command[..]).collect();
        assert_eq!(got, [&b"a"[..], b"b"]);
        assert!(s.notes.iter().any(|n| n.contains("huge")), "{:?}", s.notes);
    }

    #[test]
    fn a_servers_answer_is_its_offset_family_and_files() {
        let out = b"+0900\n\0debian\n\x000\nroot\n\0/etc/crontab\x001 * * * * root a\n\0\
/etc/cron.d/x.dpkg-old\x002 * * * * root b\n\0/etc/cron.d/ok\x003 * * * * root c\n\0";
        let s = parse_remote_system(out);
        assert_eq!(s.offset, Some(32_400));
        let root = User {
            name: "root".into(),
            root: true,
        };
        assert_eq!(s.user, Some(root));
        let got: Vec<&[u8]> = s.jobs.iter().map(|j| &j.command[..]).collect();
        assert_eq!(got, [&b"a"[..], b"c"]);
        // cronie reads the dotted name too
        let out = b"+0000\n\0\x001000\nchoi\n\0/etc/cron.d/x.dpkg-old\x002 * * * * root b\n\0";
        assert_eq!(parse_remote_system(out).jobs.len(), 1);
        assert!(parse_remote_system(b"").jobs.is_empty());
        // the script holds no NUL, which would run nothing
        assert!(!REMOTE_SCRIPT.contains(&0));
    }

    #[test]
    fn windows_is_not_supported() {
        let r = LocalRunner {
            crontab: "crontab".into(),
            root: "/".into(),
            systemctl: None,
            windows: true,
        };
        let m = with_lang(Lang::En, || r.unsupported()).unwrap();
        assert!(m.contains("not supported on Windows"), "{m}");
    }

    #[test]
    fn a_change_made_during_the_backup_is_seen_before_the_install() {
        let dir = tempfile::tempdir().unwrap();
        let f = Fake::with("x\n");
        f.state.lock().unwrap().lists = vec![out(0, b"x\n", ""), out(0, b"other\n", "")];
        let e = put(&f, dir.path(), "x\n", "y\n", false).unwrap_err();
        assert_eq!(e, WriteError::Refused(WriteRefusal::Changed));
        assert!(!f.calls().contains(&"install".to_string()));
    }

    #[test]
    fn write_itself_refuses_a_place_it_may_not_write() {
        let dir = tempfile::tempdir().unwrap();
        for unsupported in [false, true] {
            let f = Fake::with("x\n");
            {
                let mut s = f.state.lock().unwrap();
                let why = Some("안 됨".to_string());
                if unsupported {
                    s.unsupported = why;
                } else {
                    s.read_only = why;
                }
            }
            let e = put(&f, dir.path(), "x\n", "y\n", false).unwrap_err();
            assert_eq!(e.message(), "안 됨");
            assert!(f.calls().is_empty() && files(dir.path()).is_empty());
        }
    }

    #[test]
    fn an_install_that_timed_out_is_judged_by_what_reads_back() {
        let dir = tempfile::tempdir().unwrap();
        // it was installed
        let f = Fake::with("x\n");
        f.state.lock().unwrap().hang = true;
        put(&f, dir.path(), "x\n", "y\n", false).unwrap();
        assert_eq!(f.tab().unwrap(), "y\n");
        // it was not
        f.state.lock().unwrap().refuse = Some(CmdOutput {
            code: None,
            stdout: Vec::new(),
            stderr: Vec::new(),
        });
        let e = with_lang(Lang::En, || put(&f, dir.path(), "y\n", "z\n", false)).unwrap_err();
        let m = with_lang(Lang::En, || e.message());
        assert!(
            matches!(e, WriteError::Install(_)) && m.contains("timed out"),
            "{e:?} {m}"
        );
    }

    #[test]
    fn the_backup_just_made_is_never_pruned() {
        let dir = tempfile::tempdir().unwrap();
        let later = std::time::SystemTime::now() + Duration::from_secs(3600);
        for i in 0..KEEP_BACKUPS {
            // later by name and by time than the one to come
            let p = dir
                .path()
                .join(format!("crontab-20990101-0000{i:02}Z-local-00"));
            let f = std::fs::File::create(p).unwrap();
            f.set_modified(later).unwrap();
        }
        let made = back_up(dir.path(), b"keep", 0).unwrap();
        assert!(made.exists(), "{made:?}");
        assert_eq!(files(dir.path()).len(), KEEP_BACKUPS);
    }

    #[test]
    fn the_oldest_by_time_goes_first() {
        let dir = tempfile::tempdir().unwrap();
        let now = std::time::SystemTime::now();
        for i in 0..KEEP_BACKUPS {
            let p = dir
                .path()
                .join(format!("crontab-20200101-0000{i:02}Z-local-00"));
            let f = std::fs::File::create(p).unwrap();
            f.set_modified(now - Duration::from_secs(100)).unwrap();
        }
        // the last by name, the oldest by time
        let old = dir.path().join("crontab-20990101-000000Z-local-00");
        let f = std::fs::File::create(&old).unwrap();
        f.set_modified(now - Duration::from_secs(9000)).unwrap();
        back_up(dir.path(), b"x", 1_700_000_000).unwrap();
        assert!(!old.exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_nul_in_a_servers_file_does_not_break_the_framing() {
        let dir = tempfile::tempdir().unwrap();
        let etc = dir.path().join("etc");
        std::fs::create_dir_all(etc.join("cron.d")).unwrap();
        std::fs::write(etc.join("crontab"), b"# a\0b\n1 * * * * root first\n").unwrap();
        std::fs::write(etc.join("cron.d/x"), b"2 * * * * root second\n").unwrap();
        let prefix = format!("{}/", etc.display());
        let script = String::from_utf8(REMOTE_SCRIPT.to_vec())
            .unwrap()
            .replace("/etc/", &prefix);
        let o = std::process::Command::new("sh")
            .args(["-c", &script])
            .output()
            .unwrap();
        // the names back to what a server prints
        let text = String::from_utf8(
            o.stdout
                .iter()
                .map(|&c| if c == 0 { 1 } else { c })
                .collect(),
        )
        .unwrap()
        .replace(&prefix, "/etc/");
        let out: Vec<u8> = text.bytes().map(|c| if c == 1 { 0 } else { c }).collect();
        let jobs = parse_remote_system(&out).jobs;
        let got: Vec<&[u8]> = jobs.iter().map(|j| &j.command[..]).collect();
        assert_eq!(got, [&b"first"[..], b"second"]);
    }

    #[test]
    fn an_unreadable_cron_d_is_said_in_the_users_language() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("etc")).unwrap();
        std::fs::write(dir.path().join("etc/cron.d"), b"not a folder").unwrap();
        let r = LocalRunner {
            crontab: "false".into(),
            root: dir.path().into(),
            systemctl: None,
            windows: false,
        };
        let notes = with_lang(Lang::Ko, || r.system(&NO).notes);
        assert!(
            notes.iter().any(|n| n.starts_with("cron.d를 읽지 못함")),
            "{notes:?}"
        );
    }

    #[test]
    fn a_crontab_that_would_not_read_back_as_stored_is_not_written() {
        let dir = tempfile::tempdir().unwrap();
        for old in ["1 * * * * a\r\n", "1 * * * * a\\r\n", "1 * * * * a\0\n"] {
            let f = Fake::with(old);
            let e = put(&f, dir.path(), old, "2 * * * * a\n", false).unwrap_err();
            assert!(
                matches!(e, WriteError::Refused(WriteRefusal::Unwritable(_))),
                "{e:?}"
            );
            assert!(!f.calls().contains(&"install".to_string()));
        }
        // nor made so
        let f = Fake::with("x\n");
        let e = put(&f, dir.path(), "x\n", "1 * * * * a\\r\n", false).unwrap_err();
        assert!(matches!(e, WriteError::Refused(_)), "{e:?}");
        assert!(!f.calls().contains(&"install".to_string()));
    }

    #[test]
    fn a_backup_that_does_not_read_back_or_was_cut_short_is_removed() {
        let dir = tempfile::tempdir().unwrap();
        let wrong: Fill = |f, _| f.write_all(b"other");
        let half: Fill = |f, b| {
            f.write_all(&b[..2])?;
            Err(std::io::Error::other("disk full"))
        };
        for fill in [wrong, half] {
            back_up_with(dir.path(), b"abcdef", 0, fill).unwrap_err();
            assert!(files(dir.path()).is_empty(), "{:?}", files(dir.path()));
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_write_waits_for_another_process_holding_the_lock() {
        let dir = tempfile::tempdir().unwrap();
        let held = std::fs::File::create(lock_path(dir.path())).unwrap();
        held.lock().unwrap();
        let f = Fake::with("x\n");
        let (tx, rx) = std::sync::mpsc::channel();
        let (g, path) = (f.clone(), dir.path().to_path_buf());
        let worker = std::thread::spawn(move || {
            tx.send(put(&g, &path, "x\n", "y\n", false)).unwrap();
        });
        assert!(rx.recv_timeout(Duration::from_millis(300)).is_err());
        assert!(f.calls().is_empty(), "not even read");
        held.unlock().unwrap();
        rx.recv_timeout(Duration::from_secs(30)).unwrap().unwrap();
        worker.join().unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn the_lock_is_per_user_and_follows_no_link() {
        let dir = tempfile::tempdir().unwrap();
        let name = lock_path(dir.path());
        // SAFETY: geteuid has no preconditions and cannot fail.
        let uid = unsafe { libc::geteuid() };
        assert_eq!(name.file_name().unwrap(), format!(".lock-{uid}").as_str());
        let target = dir.path().join("target");
        std::os::unix::fs::symlink(&target, &name).unwrap();
        let f = Fake::with("x\n");
        let e = put(&f, dir.path(), "x\n", "y\n", false).unwrap_err();
        assert!(matches!(e, WriteError::Lock(_)), "{e:?}");
        assert!(!target.exists() && f.calls().is_empty());
    }

    #[test]
    fn an_install_that_cannot_start_is_not_called_a_timeout() {
        let dir = tempfile::tempdir().unwrap();
        let f = Fake::with("x\n");
        f.state.lock().unwrap().no_stdin = Some("No space left on device".into());
        let e = put(&f, dir.path(), "x\n", "y\n", false).unwrap_err();
        let m = with_lang(Lang::En, || e.message());
        assert!(
            matches!(e, WriteError::NotStarted(_)) && m.contains("No space left"),
            "{e:?} {m}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn this_computers_crontab_is_the_effective_users() {
        let dir = tempfile::tempdir().unwrap();
        let r = LocalRunner {
            crontab: "false".into(),
            root: dir.path().into(),
            systemctl: None,
            windows: false,
        };
        // SAFETY: geteuid has no preconditions and cannot fail.
        let uid = unsafe { libc::geteuid() };
        let user = r.system(&NO).user.unwrap();
        assert_eq!(user.name, &*crate::panel::owner_for(uid));
        assert_eq!(user.root, uid == 0);
    }

    #[cfg(unix)]
    #[test]
    fn a_servers_files_are_read_up_to_a_total_and_the_cut_is_said() {
        let dir = tempfile::tempdir().unwrap();
        let etc = dir.path().join("etc");
        std::fs::create_dir_all(etc.join("cron.d")).unwrap();
        let big = format!("1 * * * * root a\n#{}\n", "x".repeat(1_000_000));
        for i in 0..6 {
            std::fs::write(etc.join(format!("cron.d/f{i}")), &big).unwrap();
        }
        let prefix = format!("{}/", etc.display());
        let script = String::from_utf8(REMOTE_SCRIPT.to_vec())
            .unwrap()
            .replace("/etc/", &prefix);
        let o = std::process::Command::new("sh")
            .args(["-c", &script])
            .output()
            .unwrap();
        assert!(o.stdout.len() <= REMOTE_CAP + 1, "{}", o.stdout.len());
        let s = parse_remote_system(&o.stdout);
        assert!(s.notes.iter().any(|n| n.contains("잘림")), "{:?}", s.notes);
        // a whole answer says nothing
        assert!(
            parse_remote_system(b"+0000\n\0\x000\nroot\n\0")
                .notes
                .is_empty()
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_lock_held_too_long_refuses_the_write_and_says_why() {
        let dir = tempfile::tempdir().unwrap();
        let held = std::fs::File::create(lock_path(dir.path())).unwrap();
        held.lock().unwrap();
        let f = Fake::with("x\n");
        f.state.lock().unwrap().lock_wait = Some(Duration::from_millis(200));
        let (tx, rx) = std::sync::mpsc::channel();
        let (g, path) = (f.clone(), dir.path().to_path_buf());
        let start = std::time::Instant::now();
        std::thread::spawn(move || {
            let _ = tx.send(put(&g, &path, "x\n", "y\n", false));
        });
        let e = rx
            .recv_timeout(Duration::from_secs(30))
            .unwrap()
            .unwrap_err();
        assert!(start.elapsed() >= Duration::from_millis(200));
        assert_eq!(e, WriteError::Busy);
        assert!(f.calls().is_empty() && f.tab().unwrap() == "x\n");
        let ko = with_lang(Lang::Ko, || e.message());
        let en = with_lang(Lang::En, || e.message());
        assert!(ko.contains("다른 hdir"), "{ko}");
        assert!(en.contains("another hdir is writing"), "{en}");
        held.unlock().unwrap();
        put(&f, dir.path(), "x\n", "y\n", false).unwrap();
    }

    #[test]
    fn a_lock_folder_that_cannot_be_made_is_not_called_a_backup_failure() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("f");
        std::fs::write(&file, "").unwrap();
        // the first job needs no backup at all
        let f = std::sync::Arc::new(Fake::default());
        let e = write(
            &*f,
            Some(&file.join("sub")),
            &Read::Empty,
            b"a\n",
            false,
            0,
            &NO,
        )
        .unwrap_err();
        for (lang, word, not) in [(Lang::Ko, "잠금", "백업"), (Lang::En, "lock", "backup")] {
            let m = with_lang(lang, || e.message());
            assert!(m.contains(word) && !m.contains(not), "{m}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn backups_move_to_the_effective_users_home_when_the_folder_is_anothers() {
        let default = PathBuf::from("/home/choi/.cache/hdir/cron-backup");
        let own = || Some(PathBuf::from("/root"));
        // all ours: as it was
        let got = backups_dir(default.clone(), own, 501, &[501, 501]);
        assert_eq!(got, Some(default.clone()));
        // `sudo hdir` with the user's HOME, or a folder of theirs
        for owners in [[501, 501], [0, 501], [501, 0]] {
            let got = backups_dir(default.clone(), own, 0, &owners).unwrap();
            assert!(
                got.starts_with("/root") && got.ends_with("hdir/cron-backup"),
                "{got:?}"
            );
        }
        // nothing could be looked at: not taken for ours
        let got = backups_dir(default.clone(), own, 0, &[]).unwrap();
        assert!(got.starts_with("/root"), "{got:?}");
        // no home of its own: no folder, so nothing is written
        assert_eq!(backups_dir(default, || None, 0, &[501]), None);
    }

    #[cfg(unix)]
    #[test]
    fn the_owners_and_the_home_are_the_systems() {
        // SAFETY: geteuid has no preconditions and cannot fail.
        let uid = unsafe { libc::geteuid() };
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("a")).unwrap();
        let deep = dir.path().join("a/b/c");
        // the home and "a"; what is not there has no owner
        assert_eq!(owners_along(&deep, Some(dir.path())), [uid, uid]);
        // elsewhere: the home, and the nearest folder there is
        let other = tempfile::tempdir().unwrap();
        assert_eq!(owners_along(&deep, Some(other.path())), [uid, uid]);
        assert_eq!(owners_along(&deep, None), [uid]);
        // a link is looked at, not what it leads to (here nothing)
        std::os::unix::fs::symlink("/nowhere/at/all", dir.path().join("l")).unwrap();
        let linked = dir.path().join("l/b");
        assert_eq!(owners_along(&linked, Some(dir.path())), [uid, uid]);
        let home = home_of(uid).unwrap();
        assert!(home.is_absolute(), "{home:?}");
    }
}
