//! The socket of an ssh ControlMaster: one left behind by a master that was
//! killed is removed before the next master is started.

use std::ffi::OsString;
use std::fs::{File, TryLockError};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::platform::os_from_bytes;
use crate::remote::{SshTarget, check_argv, config_argv};
use crate::session::{Cmd, CmdOutput, QUICK_CHECK, cancelled_msg, log_tail, master_alive};

/// How long a worker waits for another hdir that is starting the same master.
pub const LOCK_WAIT: Duration = Duration::from_secs(10);

/// What is at the socket path after [`clear_stale`].
#[derive(Debug, PartialEq, Eq)]
pub enum Found {
    Nothing,
    Removed,
    /// A socket of ours that is not known to be dead: not removed.
    Live,
    /// Something that is not to be touched.
    Taken,
}

/// What a connect to a socket said.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Probe {
    Refused,
    Gone,
    Alive,
}

/// What the `errno` of a connect (`None`: connected) says. Only a refusal
/// says that nothing listens: a full backlog or anything else does not.
pub fn classify(errno: Option<i32>) -> Probe {
    match errno {
        Some(libc::ECONNREFUSED) => Probe::Refused,
        Some(libc::ENOENT) => Probe::Gone,
        _ => Probe::Alive,
    }
}

/// How a start is to go about it.
#[derive(Debug, Clone)]
pub struct Terms {
    /// The wait for another's lock, at most.
    pub wait: Duration,
    /// The socket, when `ssh -G` was asked already (`None`: not yet).
    pub socket: Option<Option<PathBuf>>,
    /// The time a check of the master (and the `pkill`) may take.
    pub check: Duration,
}

/// What a start came to.
#[derive(Debug)]
pub enum Start {
    /// ssh ran (or the master was there already): how it ended.
    Ran(CmdOutput),
    /// No master for this connection: go on without one.
    Unshared { why: String, logged_in: bool },
}

/// Why the lock of a socket was not had.
#[derive(Debug)]
pub enum NoLock {
    /// Another starts this master; waited long enough (or cancelled).
    Busy,
    /// The file system or the file does not allow a lock.
    Unavailable,
}

/// The lock of one socket, let go when dropped.
#[derive(Debug)]
pub struct SocketLock {
    pub file: File,
    /// Another had it when asked first.
    pub waited: bool,
}

/// The `controlpath` of an `ssh -G` output.
pub fn parse_control_path(stdout: &[u8]) -> Option<PathBuf> {
    stdout
        .split(|&b| b == b'\n')
        .find_map(|line| line.strip_prefix(b"controlpath "))
        .filter(|p| !p.is_empty() && *p != b"none")
        .map(|p| PathBuf::from(os_from_bytes(p.to_vec())))
}

/// Whether what `ssh -G` named is a socket of hdir: expanded, and in the
/// folder of `template`.
pub fn is_ours(reported: &Path, template: &Path) -> bool {
    reported.parent() == template.parent()
        && reported
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with("cm-") && !n.contains('%'))
}

/// Whether ssh said that it runs without the socket it was to serve.
pub fn multiplexing_refused(stderr: &[u8]) -> bool {
    String::from_utf8_lossy(stderr).contains("disabling multiplexing")
}

/// The name of the log file of a master start.
const LOG_PREFIX: &str = "hdir-ssh-";

/// `pkill` for the one ssh that was started with `-E log` (its file name is
/// made anew for each start). None for any other name. A master that serves
/// has another title by then, or is not asked to be killed.
pub fn stray_kill_argv(uid: u32, log: &Path) -> Option<Vec<OsString>> {
    let name = log.file_name()?.to_str()?;
    let random = name.strip_prefix(LOG_PREFIX)?;
    if random.is_empty() || !random.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return None;
    }
    let uid = uid.to_string();
    let argv = ["pkill", "-U", &uid, "-f", "--", name];
    Some(argv.map(OsString::from).to_vec())
}

/// Connect to the socket `path` without ever waiting.
fn probe(path: &Path) -> Probe {
    let bytes = path.as_os_str().as_bytes();
    // SAFETY: all zeros is a valid sockaddr_un.
    let mut addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    // (too long, with the NUL, for a socket: nothing is known)
    if bytes.len() >= addr.sun_path.len() {
        return Probe::Alive;
    }
    addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
    for (to, &from) in addr.sun_path.iter_mut().zip(bytes) {
        *to = from as libc::c_char;
    }
    // SAFETY: socket has no preconditions.
    let fd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0) };
    if fd < 0 {
        return Probe::Alive;
    }
    // SAFETY: the descriptor is open and owned by nothing else.
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    // SAFETY: the descriptor is open; these calls take an int.
    let set = unsafe {
        libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) == 0
            && libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) == 0
    };
    if !set {
        return Probe::Alive;
    }
    let len = std::mem::size_of::<libc::sockaddr_un>() as libc::socklen_t;
    // SAFETY: `addr` is a sockaddr_un of `len` bytes that outlives the call.
    let r = unsafe { libc::connect(fd.as_raw_fd(), (&raw const addr).cast(), len) };
    classify((r != 0).then(|| io::Error::last_os_error().raw_os_error().unwrap_or(0)))
}

/// Refusals in a row that it takes to remove a socket, and the time between.
const REFUSALS: usize = 3;
const APART: Duration = Duration::from_millis(300);

/// Whether `m` is something else than a socket of user `uid`: not to be
/// removed, and no master of hdir's even if it answers.
fn foreign(m: &std::fs::Metadata, uid: u32) -> bool {
    !m.file_type().is_socket() || m.uid() != uid
}

/// Why the socket at `path` is not to be used at all. Nothing there, or what
/// cannot be looked at, is no reason.
pub fn blocked(path: Option<&Path>) -> Option<String> {
    let path = path?;
    // SAFETY: geteuid has no preconditions and cannot fail.
    let uid = unsafe { libc::geteuid() };
    std::fs::symlink_metadata(path)
        .is_ok_and(|m| foreign(&m, uid))
        .then(|| taken(path))
}

fn taken(path: &Path) -> String {
    crate::tr!(
        "연결 소켓 자리에 다른 것이 있음: {}",
        "something else is at the connection socket: {}",
        path.display()
    )
}

/// Remove the socket at `path` if it is of user `uid` and refuses
/// connections. Anything else stays: a live socket, a file, a symlink.
pub fn clear_stale(path: &Path, uid: u32) -> io::Result<Found> {
    clear_stale_with(path, uid, APART, &mut probe)
}

/// [`clear_stale`] asking `probe`, `apart` from one another.
///
/// macOS and the BSDs refuse a connect to a socket whose listen backlog is
/// full, so a live master that stalls for a moment refuses too: one refusal
/// does not prove it dead. (The same rule on Linux, for simplicity.)
pub fn clear_stale_with(
    path: &Path,
    uid: u32,
    apart: Duration,
    probe: &mut dyn FnMut(&Path) -> Probe,
) -> io::Result<Found> {
    let look = || match std::fs::symlink_metadata(path) {
        Ok(m) => Ok(Some(m)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    };
    let Some(seen) = look()? else {
        return Ok(Found::Nothing);
    };
    if foreign(&seen, uid) {
        return Ok(Found::Taken);
    }
    for n in 0..REFUSALS {
        if n > 0 {
            std::thread::sleep(apart);
        }
        match probe(path) {
            Probe::Refused => {}
            Probe::Gone => return Ok(Found::Nothing),
            Probe::Alive => return Ok(Found::Live),
        }
    }
    // Remove the one that was asked, not one put there meanwhile. Nothing can
    // come between this look and the removal: ssh makes its socket with
    // `link()`, which does not replace what is there, no hdir removes one
    // without the lock, and the folder is 0700.
    match look()? {
        None => return Ok(Found::Nothing),
        Some(now) if (now.dev(), now.ino()) != (seen.dev(), seen.ino()) => {
            return Ok(Found::Live);
        }
        Some(_) => {}
    }
    match std::fs::remove_file(path) {
        Ok(()) => Ok(Found::Removed),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Found::Nothing),
        Err(e) => Err(e),
    }
}

const LOCK_POLL: Duration = Duration::from_millis(50);

/// The sockets whose lock somebody was found waiting for.
#[cfg(test)]
static WAITED_FOR: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());

/// Return once somebody waits for the lock of `path`.
#[cfg(test)]
pub(crate) fn until_waited_for(path: &Path) {
    let begun = Instant::now();
    while !WAITED_FOR.lock().unwrap().iter().any(|p| p == path) {
        assert!(begun.elapsed() < Duration::from_secs(30), "nobody waits");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Take `<path>.lock` for the socket `path`, waiting `wait` at most. The file
/// stays: removing it would let two lock different files. It is opened with
/// `O_CLOEXEC` (as std does), so no ssh that runs on keeps the lock.
pub fn lock_socket(path: &Path, wait: Duration, cancel: &AtomicBool) -> Result<SocketLock, NoLock> {
    let mut name = path.as_os_str().to_owned();
    name.push(".lock");
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(name)
        .map_err(|_| NoLock::Unavailable)?;
    if !file.metadata().is_ok_and(|m| m.is_file()) {
        return Err(NoLock::Unavailable);
    }
    let begun = Instant::now();
    let mut waited = false;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(SocketLock { file, waited }),
            Err(TryLockError::WouldBlock) => {
                #[cfg(test)]
                if !waited && !wait.is_zero() {
                    WAITED_FOR.lock().unwrap().push(path.to_path_buf());
                }
                waited = true;
            }
            Err(TryLockError::Error(_)) => return Err(NoLock::Unavailable),
        }
        if begun.elapsed() >= wait || cancel.load(Ordering::Relaxed) {
            return Err(NoLock::Busy);
        }
        std::thread::sleep(LOCK_POLL);
    }
}

/// The socket of `t` as ssh will name it (`%C` expanded), if it is ours. A
/// `Match exec` of the config may hold ssh up: after [`QUICK_CHECK`], as when
/// `cancel` is set, the socket is not known.
pub fn socket_of(cmd: &dyn Cmd, t: &SshTarget, cancel: &AtomicBool) -> Option<PathBuf> {
    if cancel.load(Ordering::Relaxed) {
        return None;
    }
    let out = cmd.run_within(&config_argv(t), QUICK_CHECK);
    if cancel.load(Ordering::Relaxed) {
        return None;
    }
    parse_control_path(&out.stdout).filter(|p| out.code == Some(0) && is_ours(p, &t.control_path))
}

/// Start a master with `login` on the argv `argv` (`ssh ...`), with what ssh
/// logged added to the stderr of the result.
///
/// Under the lock of the socket: where something that is no socket of ours
/// sits, nothing is asked or started and the connection is to do without
/// sharing. Else a master that answers is enough, and a socket that refuses is
/// removed. A start after which the check says no master is there is an error;
/// a check that runs out of time says nothing: no error and no kill for it.
/// Without the lock (another holds it for long, or the file system has none),
/// or with a socket that could not be told dead or not be removed, nothing is
/// removed and ssh logs in all the same. An ssh that says it shares nothing is
/// killed in every case, and unless a master answered, the connection is then
/// to do without sharing.
pub fn guarded_start(
    cmd: &dyn Cmd,
    t: &SshTarget,
    mut argv: Vec<OsString>,
    terms: Terms,
    cancel: &AtomicBool,
    login: impl FnOnce(&[OsString]) -> CmdOutput,
) -> Result<Start, String> {
    // SAFETY: geteuid has no preconditions and cannot fail.
    let uid = unsafe { libc::geteuid() };
    let socket = terms.socket.unwrap_or_else(|| socket_of(cmd, t, cancel));
    let lock = socket
        .as_deref()
        .map(|p| lock_socket(p, terms.wait, cancel));
    if cancel.load(Ordering::Relaxed) {
        return Err(cancelled_msg().to_string());
    }
    // ahead of the check: what answers through it is not to be taken up
    if let Some(why) = blocked(socket.as_deref()) {
        return Ok(Start::Unshared {
            why,
            logged_in: false,
        });
    }
    if cmd.run_within(&check_argv(t), terms.check).code == Some(0) {
        return Ok(Start::Ran(CmdOutput {
            code: Some(0),
            ..CmdOutput::default()
        }));
    }
    // whether a master has to answer after the start
    let mut held = matches!(lock, Some(Ok(_)));
    if held && let Some(path) = &socket {
        match clear_stale(path, uid) {
            Ok(Found::Nothing | Found::Removed) => {}
            Ok(Found::Live) | Err(_) => held = false,
            // (put there since the look above)
            Ok(Found::Taken) => {
                return Ok(Start::Unshared {
                    why: taken(path),
                    logged_in: false,
                });
            }
        }
    }
    let log = tempfile::Builder::new()
        .prefix(LOG_PREFIX)
        .tempfile()
        .ok()
        .map(tempfile::NamedTempFile::into_temp_path);
    if let Some(log) = &log {
        argv.splice(1..1, ["-E".into(), log.as_os_str().to_owned()]);
    }
    let mut out = login(&argv);
    // (no code: stopped, and only what is there already says why)
    if let Some(log) = log.as_deref().filter(|_| out.code.is_some()) {
        out.stderr.extend(log_tail(log));
    }
    if out.code != Some(0) {
        return Ok(Start::Ran(out));
    }
    let refused = multiplexing_refused(&out.stderr);
    // (another's master may serve beside an ssh that was refused)
    // only a clear no: a check that ran out of time (no code) says nothing,
    // and a busy computer must not cost a healthy master
    let check = cmd.run_within(&check_argv(t), terms.check).code;
    let failed = held && check.is_some_and(|c| c != 0);
    if (refused || failed)
        && let Some(kill) = log.as_deref().and_then(|l| stray_kill_argv(uid, l))
    {
        cmd.run_within(&kill, terms.check);
    }
    if failed {
        return Err(crate::tr!(
            "로그인은 됐지만 ssh 연결 공유가 안 됨: {}",
            "Logged in, but ssh does not share the connection: {}",
            t.control_path.display()
        ));
    }
    // (without the lock: nobody can tell whose doing it is, so no error)
    // (another's master counts only when it was heard from)
    if refused && check != Some(0) {
        return Ok(Start::Unshared {
            why: crate::tr!(
                "ssh가 연결 소켓을 쓰지 못함: {}",
                "ssh cannot use the connection socket: {}",
                socket.as_deref().unwrap_or(&t.control_path).display()
            ),
            logged_in: true,
        });
    }
    Ok(Start::Ran(out))
}

/// For a worker, ahead of a login on the terminal (which must not wait): when
/// another is starting the master of `t`, at `socket`, wait for it. Whether
/// there is one now.
pub fn another_made_one(
    cmd: &dyn Cmd,
    t: &SshTarget,
    socket: Option<&Path>,
    wait: Duration,
    cancel: &AtomicBool,
) -> bool {
    let Some(path) = socket else {
        return false;
    };
    let waited = lock_socket(path, wait, cancel).is_ok_and(|l| l.waited);
    waited && master_alive(cmd, t)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::SystemCmd;
    use crate::testutil::{FakeCmd, code, fail, ok};
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::sync::{Arc, mpsc};
    use tempfile::TempDir;

    /// A short path: a unix socket's is at most ~104 bytes.
    fn dir() -> TempDir {
        tempfile::Builder::new()
            .prefix("hd")
            .tempdir_in("/tmp")
            .unwrap()
    }

    /// A socket file that nothing listens at.
    fn dead(path: &Path) {
        for _ in 0..50 {
            drop(UnixListener::bind(path).unwrap());
            let refused = UnixStream::connect(path)
                .is_err_and(|e| e.kind() == io::ErrorKind::ConnectionRefused);
            if refused {
                return;
            }
            // a program another test started meanwhile has the listener
            // (macOS marks it close-on-exec only after making it)
            std::fs::remove_file(path).unwrap();
        }
        panic!("no dead socket");
    }

    fn me() -> u32 {
        // SAFETY: geteuid has no preconditions and cannot fail.
        unsafe { libc::geteuid() }
    }

    fn target(dir: &Path) -> SshTarget {
        SshTarget {
            host: "web".into(),
            port: Some(2222),
            control_path: dir.join("cm-%C"),
        }
    }

    /// ssh as far as a start needs it: `-G` names `sock`, `-O check` really
    /// connects to it.
    fn ssh(sock: PathBuf) -> Arc<FakeCmd> {
        FakeCmd::new(move |a| {
            if a.iter().any(|x| x == "-G") {
                ok(&format!("host web\ncontrolpath {}\n", sock.display()))
            } else if a.iter().any(|x| x == "-O") {
                match UnixStream::connect(&sock) {
                    Ok(_) => ok(""),
                    Err(_) => code(255),
                }
            } else {
                ok("")
            }
        })
    }

    /// ssh whose master never answers `-O check`.
    fn unanswering(sock: PathBuf) -> Arc<FakeCmd> {
        FakeCmd::new(move |a| {
            if a.iter().any(|x| x == "-G") {
                ok(&format!("controlpath {}\n", sock.display()))
            } else if a.iter().any(|x| x == "-O") {
                code(255)
            } else {
                ok("")
            }
        })
    }

    fn terms() -> Terms {
        Terms {
            wait: Duration::from_millis(100),
            socket: None,
            check: Duration::from_secs(3),
        }
    }

    fn argv() -> Vec<OsString> {
        ["ssh", "-fN", "--", "web"].map(OsString::from).to_vec()
    }

    fn start(
        cmd: &FakeCmd,
        t: &SshTarget,
        login: impl FnOnce(&[OsString]) -> CmdOutput,
    ) -> Result<CmdOutput, String> {
        let go = AtomicBool::new(false);
        guarded_start(cmd, t, argv(), terms(), &go, login).map(ran)
    }

    fn ran(s: Start) -> CmdOutput {
        match s {
            Start::Ran(out) => out,
            other => panic!("{other:?}"),
        }
    }

    /// The reason and whether ssh logged in, of a start that shares nothing.
    fn unshared(
        cmd: &FakeCmd,
        t: &SshTarget,
        login: impl FnOnce(&[OsString]) -> CmdOutput,
    ) -> (String, bool) {
        let go = AtomicBool::new(false);
        match guarded_start(cmd, t, argv(), terms(), &go, login) {
            Ok(Start::Unshared { why, logged_in }) => (why, logged_in),
            other => panic!("{other:?}"),
        }
    }

    fn pkills(f: &FakeCmd) -> Vec<Vec<String>> {
        let log = f.log.lock().unwrap();
        log.iter().filter(|a| a[0] == "pkill").cloned().collect()
    }

    #[test]
    fn only_a_refused_connection_says_that_nothing_listens() {
        for (errno, probe) in [
            (Some(libc::ECONNREFUSED), Probe::Refused),
            (Some(libc::ENOENT), Probe::Gone),
            (Some(libc::EINPROGRESS), Probe::Alive),
            (Some(libc::EAGAIN), Probe::Alive),
            (Some(libc::EWOULDBLOCK), Probe::Alive),
            (Some(libc::ETIMEDOUT), Probe::Alive),
            (Some(libc::EACCES), Probe::Alive),
            (Some(libc::EPERM), Probe::Alive),
            (Some(libc::EINTR), Probe::Alive),
            (None, Probe::Alive),
        ] {
            assert_eq!(classify(errno), probe, "{errno:?}");
        }
    }

    #[test]
    fn a_connect_tells_dead_live_and_gone_apart() {
        let d = dir();
        let p = d.path().join("cm-a");
        assert_eq!(probe(&p), Probe::Gone);
        dead(&p);
        assert_eq!(probe(&p), Probe::Refused);
        std::fs::remove_file(&p).unwrap();
        let _up = UnixListener::bind(&p).unwrap();
        assert_eq!(probe(&p), Probe::Alive);
        // a path too long for a socket
        assert_eq!(probe(&d.path().join("x".repeat(200))), Probe::Alive);
    }

    #[test]
    fn one_refusal_does_not_remove_a_socket() {
        let d = dir();
        let p = d.path().join("cm-a");
        dead(&p);
        for answers in [
            vec![Probe::Refused, Probe::Alive],
            vec![Probe::Refused, Probe::Refused, Probe::Alive],
        ] {
            let mut left = answers.clone().into_iter();
            let mut asked = 0;
            let found = clear_stale_with(&p, me(), Duration::ZERO, &mut |_| {
                asked += 1;
                left.next().unwrap()
            });
            assert_eq!(found.unwrap(), Found::Live, "{answers:?}");
            assert_eq!(asked, answers.len());
            assert!(p.exists());
        }
    }

    #[test]
    fn three_refusals_apart_remove_a_socket() {
        let d = dir();
        let p = d.path().join("cm-a");
        dead(&p);
        let mut when = Vec::new();
        let apart = Duration::from_millis(50);
        let found = clear_stale_with(&p, me(), apart, &mut |_| {
            when.push(Instant::now());
            Probe::Refused
        });
        assert_eq!(found.unwrap(), Found::Removed);
        assert_eq!(when.len(), 3);
        assert!(when.windows(2).all(|w| w[1] - w[0] >= apart));
    }

    #[test]
    fn the_control_path_is_the_rest_of_its_line() {
        let out = "host web\ncontrolpath /tmp/a b/한 'q\"/cm-0a1f\nport 22\n";
        assert_eq!(
            parse_control_path(out.as_bytes()),
            Some(PathBuf::from("/tmp/a b/한 'q\"/cm-0a1f"))
        );
        assert_eq!(parse_control_path(b"host web\n"), None);
        assert_eq!(parse_control_path(b"controlpath none\n"), None);
    }

    #[test]
    fn only_an_expanded_path_in_the_socket_folder_is_ours() {
        let template = Path::new("/c/hdir/cm-%C");
        assert!(is_ours(Path::new("/c/hdir/cm-0a1f"), template));
        for other in [
            "/c/hdir/cm-%C",
            "/c/other/cm-0a1f",
            "/c/hdir/id_rsa",
            "cm-0a1f",
        ] {
            assert!(!is_ours(Path::new(other), template), "{other}");
        }
    }

    #[test]
    fn a_disabled_multiplexing_is_seen_in_what_ssh_said() {
        assert!(multiplexing_refused(
            b"ControlSocket /a b/cm-1 already exists, disabling multiplexing\r\n"
        ));
        assert!(!multiplexing_refused(b"Warning: Permanently added\n"));
    }

    #[test]
    fn only_the_ssh_with_that_log_file_is_killed() {
        let argv = stray_kill_argv(501, Path::new("/t/x y/hdir-ssh-Ab3")).unwrap();
        assert_eq!(
            crate::testutil::strs(&argv),
            ["pkill", "-U", "501", "-f", "--", "hdir-ssh-Ab3"]
        );
        // nothing that could match more
        for bad in ["/t/ssh", "/t/hdir-ssh-", "/t/hdir-ssh-.*"] {
            assert_eq!(stray_kill_argv(501, Path::new(bad)), None, "{bad}");
        }
    }

    #[test]
    fn a_socket_that_refuses_is_removed() {
        let d = dir();
        let p = d.path().join("cm-a");
        dead(&p);
        assert_eq!(clear_stale(&p, me()).unwrap(), Found::Removed);
        assert!(!p.exists());
        assert_eq!(clear_stale(&p, me()).unwrap(), Found::Nothing);
    }

    #[test]
    fn a_live_socket_is_kept() {
        let d = dir();
        let p = d.path().join("cm-a");
        let _up = UnixListener::bind(&p).unwrap();
        assert_eq!(clear_stale(&p, me()).unwrap(), Found::Live);
        assert!(UnixStream::connect(&p).is_ok());
    }

    #[test]
    fn a_regular_file_is_kept() {
        let d = dir();
        let p = d.path().join("cm-a");
        std::fs::write(&p, "x").unwrap();
        assert_eq!(clear_stale(&p, me()).unwrap(), Found::Taken);
        assert_eq!(std::fs::read(&p).unwrap(), b"x");
    }

    #[test]
    fn a_symlink_is_kept_and_what_it_names_too() {
        let d = dir();
        let (real, p) = (d.path().join("real"), d.path().join("cm-a"));
        dead(&real);
        std::os::unix::fs::symlink(&real, &p).unwrap();
        assert_eq!(clear_stale(&p, me()).unwrap(), Found::Taken);
        assert!(p.symlink_metadata().is_ok() && real.exists());
    }

    #[test]
    fn a_socket_of_another_user_is_kept() {
        let d = dir();
        let p = d.path().join("cm-a");
        dead(&p);
        assert_eq!(clear_stale(&p, me() + 1).unwrap(), Found::Taken);
        assert!(p.exists());
    }

    /// The lock of `p`, which nobody holds any more. A program that another
    /// test is starting has it until its exec, so it is asked for again.
    fn take(p: &Path) -> SocketLock {
        let go = AtomicBool::new(false);
        let begun = Instant::now();
        loop {
            // (no wait: `until_waited_for` is not to see this one)
            if let Ok(lock) = lock_socket(p, Duration::ZERO, &go) {
                return lock;
            }
            assert!(begun.elapsed() < Duration::from_secs(10), "still held");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn a_second_starter_waits_for_the_first() {
        let d = dir();
        let p = d.path().join("cm-a");
        let go = AtomicBool::new(false);
        let first = lock_socket(&p, Duration::ZERO, &go).unwrap();
        assert!(!first.waited);
        let (tx, rx) = mpsc::channel();
        let p2 = p.clone();
        let second = std::thread::spawn(move || {
            let go = AtomicBool::new(false);
            tx.send(()).unwrap();
            lock_socket(&p2, Duration::from_secs(20), &go).map(|l| l.waited)
        });
        rx.recv_timeout(Duration::from_secs(20)).unwrap();
        until_waited_for(&p);
        assert!(!second.is_finished());
        drop(first);
        assert!(second.join().unwrap().unwrap());
    }

    #[test]
    fn a_waiter_gives_up_after_the_limit_or_when_cancelled() {
        let d = dir();
        let p = d.path().join("cm-a");
        let go = AtomicBool::new(false);
        let _held = lock_socket(&p, Duration::ZERO, &go).unwrap();
        let begun = Instant::now();
        let r = lock_socket(&p, Duration::from_millis(100), &go);
        assert!(matches!(r, Err(NoLock::Busy)), "{r:?}");
        assert!(begun.elapsed() >= Duration::from_millis(100));
        let stop = AtomicBool::new(true);
        let begun = Instant::now();
        let r = lock_socket(&p, Duration::from_secs(20), &stop);
        assert!(matches!(r, Err(NoLock::Busy)), "{r:?}");
        assert!(begun.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn the_lock_file_is_private_and_no_symlink_is_followed() {
        use std::os::unix::fs::PermissionsExt;
        let d = dir();
        let go = AtomicBool::new(false);
        let p = d.path().join("cm-a");
        let _l = lock_socket(&p, Duration::ZERO, &go).unwrap();
        let lock = d.path().join("cm-a.lock");
        assert_eq!(lock.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        let other = d.path().join("victim");
        std::os::unix::fs::symlink(&other, d.path().join("cm-b.lock")).unwrap();
        let r = lock_socket(&d.path().join("cm-b"), Duration::ZERO, &go);
        assert!(matches!(r, Err(NoLock::Unavailable)), "{r:?}");
        assert!(!other.exists());
    }

    #[test]
    fn a_program_started_meanwhile_does_not_keep_the_lock() {
        let d = dir();
        let p = d.path().join("cm-a");
        let go = AtomicBool::new(false);
        let held = lock_socket(&p, Duration::ZERO, &go).unwrap();
        // SAFETY: the descriptor is open for as long as `held`.
        let flags = unsafe { libc::fcntl(held.file.as_raw_fd(), libc::F_GETFD) };
        assert_ne!(flags & libc::FD_CLOEXEC, 0);
        let mut child = std::process::Command::new("sh")
            .args(["-c", "sleep 5"])
            .spawn()
            .unwrap();
        drop(held);
        // (a fork of another test may hold it until its exec)
        let again = lock_socket(&p, Duration::from_millis(500), &go);
        assert!(child.try_wait().unwrap().is_none());
        assert!(again.is_ok(), "{again:?}");
        child.kill().unwrap();
        child.wait().unwrap();
    }

    #[test]
    fn a_start_removes_the_dead_socket_first_and_the_master_serves() {
        let d = dir();
        let p = d.path().join("cm-a");
        dead(&p);
        let f = ssh(p.clone());
        let mut master = None;
        let out = start(&f, &target(d.path()), |a| {
            assert_eq!(a[1], "-E");
            master = Some(UnixListener::bind(&p).unwrap());
            ok("")
        });
        assert_eq!(out.map(|o| o.code), Ok(Some(0)));
        assert!(master.is_some() && pkills(&f).is_empty());
        let asked = f.log.lock().unwrap()[0].clone();
        assert_eq!(asked[..2], ["ssh", "-G"]);
        assert!(asked.contains(&"2222".to_string()), "{asked:?}");
    }

    #[test]
    fn the_lock_is_held_from_the_cleanup_until_the_master_has_answered() {
        let d = dir();
        let p = d.path().join("cm-a");
        let busy = |p: &Path| {
            let go = AtomicBool::new(false);
            matches!(lock_socket(p, Duration::ZERO, &go), Err(NoLock::Busy))
        };
        let asked = Arc::new(std::sync::Mutex::new(Vec::new()));
        let (p2, asked2) = (p.clone(), asked.clone());
        let f = FakeCmd::new(move |a| {
            if a.iter().any(|x| x == "-G") {
                return ok(&format!("controlpath {}\n", p2.display()));
            }
            asked2.lock().unwrap().push(busy(&p2));
            // the check before the start, then the one after it
            code(if asked2.lock().unwrap().len() == 1 {
                255
            } else {
                0
            })
        });
        let out = start(&f, &target(d.path()), |_| {
            assert!(busy(&p), "during the login");
            ok("")
        });
        assert_eq!(out.map(|o| o.code), Ok(Some(0)));
        assert_eq!(*asked.lock().unwrap(), [true, true]);
        drop(take(&p)); // let go at the end
    }

    #[test]
    fn a_live_master_is_not_started_again() {
        let d = dir();
        let p = d.path().join("cm-a");
        let _up = UnixListener::bind(&p).unwrap();
        let out = start(&ssh(p), &target(d.path()), |_| panic!("no start"));
        assert_eq!(out.map(|o| o.code), Ok(Some(0)));
    }

    #[test]
    fn something_else_at_the_socket_means_no_sharing_and_no_master() {
        let d = dir();
        let p = d.path().join("cm-a");
        std::fs::write(&p, "x").unwrap();
        let f = ssh(p.clone());
        let (why, logged_in) = unshared(&f, &target(d.path()), |_| panic!("no start"));
        assert!(why.contains("cm-a") && !logged_in, "{why}");
        assert!(pkills(&f).is_empty());
        assert_eq!(std::fs::read(&p).unwrap(), b"x");
    }

    #[test]
    fn a_second_ssh_beside_a_live_master_is_killed_and_the_start_succeeds() {
        let d = dir();
        let p = d.path().join("cm-a");
        let f = ssh(p.clone());
        // the socket of another start appears in between, and it answers
        let mut other = None;
        let mut log = String::new();
        let out = start(&f, &target(d.path()), |a| {
            other = Some(UnixListener::bind(&p).unwrap());
            log = Path::new(&a[2])
                .file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .into();
            fail(
                0,
                "ControlSocket x already exists, disabling multiplexing\n",
            )
        });
        assert_eq!(out.map(|o| o.code), Ok(Some(0)));
        assert_eq!(pkills(&f)[0].last(), Some(&log));
        assert!(p.exists());
    }

    #[test]
    fn a_master_that_disabled_multiplexing_with_none_alive_failed() {
        let d = dir();
        let f = ssh(d.path().join("cm-a"));
        let out = start(&f, &target(d.path()), |_| {
            fail(
                0,
                "ControlSocket x already exists, disabling multiplexing\n",
            )
        });
        assert!(out.is_err(), "{out:?}");
        assert_eq!(pkills(&f).len(), 1);
    }

    #[test]
    fn refused_without_the_lock_beside_an_answering_master_is_shared() {
        let d = dir();
        let p = d.path().join("cm-a");
        std::fs::create_dir(d.path().join("cm-a.lock")).unwrap();
        let f = ssh(p.clone());
        let mut other = None;
        let out = start(&f, &target(d.path()), |_| {
            other = Some(UnixListener::bind(&p).unwrap());
            fail(
                0,
                "ControlSocket x already exists, disabling multiplexing\n",
            )
        });
        assert_eq!(out.map(|o| o.code), Ok(Some(0)));
        assert_eq!(pkills(&f).len(), 1);
    }

    /// ssh whose master answers no check after the login in time.
    fn slow_check(sock: PathBuf) -> Arc<FakeCmd> {
        let asked = std::sync::atomic::AtomicUsize::new(0);
        FakeCmd::new(move |a| {
            if a.iter().any(|x| x == "-G") {
                ok(&format!("controlpath {}\n", sock.display()))
            } else if a.iter().any(|x| x == "-O") {
                match asked.fetch_add(1, Ordering::SeqCst) {
                    0 => code(255),
                    _ => CmdOutput::default(),
                }
            } else {
                ok("")
            }
        })
    }

    #[test]
    fn a_check_that_runs_out_of_time_neither_kills_nor_fails() {
        let d = dir();
        let f = slow_check(d.path().join("cm-a"));
        let out = start(&f, &target(d.path()), |_| ok(""));
        assert_eq!(out.map(|o| o.code), Ok(Some(0)));
        assert!(pkills(&f).is_empty(), "{:?}", pkills(&f));
    }

    /// The ssh that said it shares nothing is still the one to go, and with
    /// no master heard from, nothing is shared.
    #[test]
    fn a_refused_ssh_with_no_answer_in_time_is_killed_and_nothing_is_shared() {
        let d = dir();
        let f = slow_check(d.path().join("cm-a"));
        let (why, logged_in) = unshared(&f, &target(d.path()), |_| {
            fail(
                0,
                "ControlSocket x already exists, disabling multiplexing\n",
            )
        });
        assert!(why.contains("cm-a") && logged_in, "{why}");
        assert_eq!(pkills(&f).len(), 1);
    }

    /// ssh whose config holds it up (a `Match exec`): `-G` gets no answer.
    struct StuckConfig(std::sync::Mutex<Vec<(String, Option<Duration>)>>);
    impl Cmd for StuckConfig {
        fn run(&self, a: &[OsString]) -> CmdOutput {
            let what = a[1].to_string_lossy().into_owned();
            self.0.lock().unwrap().push((what, None));
            code(255)
        }
        fn run_within(&self, a: &[OsString], limit: Duration) -> CmdOutput {
            let what = a[1].to_string_lossy().into_owned();
            self.0.lock().unwrap().push((what.clone(), Some(limit)));
            if what == "-G" {
                CmdOutput::default()
            } else {
                code(255)
            }
        }
        fn run_interactive(&self, _: &[OsString]) -> CmdOutput {
            code(0)
        }
    }

    #[test]
    fn the_settings_are_asked_with_a_short_limit_and_no_answer_is_no_socket() {
        let d = dir();
        let cmd = StuckConfig(Default::default());
        let go = AtomicBool::new(false);
        let mut started = false;
        let out = guarded_start(&cmd, &target(d.path()), argv(), terms(), &go, |_| {
            started = true;
            fail(255, "")
        });
        assert!(started && out.is_ok(), "{out:?}");
        let asked = cmd.0.lock().unwrap();
        assert_eq!(asked[0], ("-G".into(), Some(Duration::from_secs(3))));
    }

    #[test]
    fn a_start_that_is_given_up_asks_ssh_nothing() {
        let d = dir();
        let f = ssh(d.path().join("cm-a"));
        let go = AtomicBool::new(true);
        let out = guarded_start(&*f, &target(d.path()), argv(), terms(), &go, |_| {
            panic!("no start")
        });
        assert_eq!(out.err().as_deref(), Some(cancelled_msg()));
        let log = f.log.lock().unwrap();
        assert!(log.is_empty(), "{log:?}");
    }

    #[test]
    fn a_symlink_to_a_live_master_is_not_taken_up() {
        let d = dir();
        let (real, p) = (d.path().join("real"), d.path().join("cm-a"));
        let _up = UnixListener::bind(&real).unwrap();
        std::os::unix::fs::symlink(&real, &p).unwrap();
        let (why, logged_in) = unshared(&ssh(p), &target(d.path()), |_| panic!("no start"));
        assert!(why.contains("cm-a") && !logged_in, "{why}");
    }

    #[test]
    fn a_socket_that_listens_but_does_not_answer_does_not_stop_the_login() {
        let d = dir();
        let p = d.path().join("cm-a");
        let _up = UnixListener::bind(&p).unwrap();
        let f = unanswering(p.clone());
        let mut started = false;
        let (why, logged_in) = unshared(&f, &target(d.path()), |_| {
            started = true;
            fail(
                0,
                "ControlSocket x already exists, disabling multiplexing\n",
            )
        });
        assert!(why.contains("cm-a") && logged_in, "{why}");
        assert!(started && UnixStream::connect(&p).is_ok());
    }

    #[test]
    fn a_dead_socket_that_cannot_be_removed_does_not_stop_the_login() {
        use std::os::unix::fs::PermissionsExt;
        if me() == 0 {
            return; // root removes from any folder
        }
        let d = dir();
        let p = d.path().join("cm-a");
        dead(&p);
        std::fs::write(d.path().join("cm-a.lock"), "").unwrap();
        let mode = |m| std::fs::set_permissions(d.path(), std::fs::Permissions::from_mode(m));
        mode(0o500).unwrap();
        let mut started = false;
        let out = start(&ssh(p.clone()), &target(d.path()), |_| {
            started = true;
            ok("")
        });
        mode(0o700).unwrap();
        assert_eq!(out.map(|o| o.code), Ok(Some(0)));
        assert!(started && p.exists());
    }

    #[test]
    fn a_socket_that_was_asked_for_already_is_not_asked_for_again() {
        let d = dir();
        let p = d.path().join("cm-a");
        dead(&p);
        let f = unanswering(p.clone());
        let terms = Terms {
            socket: Some(Some(p.clone())),
            ..terms()
        };
        let go = AtomicBool::new(false);
        let out = guarded_start(&*f, &target(d.path()), argv(), terms, &go, |_| {
            fail(255, "")
        });
        assert!(out.is_ok() && !p.exists());
        let log = f.log.lock().unwrap();
        assert!(!log.iter().any(|a| a[1] == "-G"), "{log:?}");
    }

    #[test]
    fn a_wait_is_cut_short_by_a_cancel() {
        let d = dir();
        let p = d.path().join("cm-a");
        let t = target(d.path());
        let go = AtomicBool::new(false);
        let _held = lock_socket(&p, Duration::ZERO, &go).unwrap();
        let cancel = Arc::new(AtomicBool::new(false));
        let (f, c) = (ssh(p.clone()), cancel.clone());
        let sock = p.clone();
        let begun = Instant::now();
        let waiter = std::thread::spawn(move || {
            another_made_one(&*f, &t, Some(&sock), Duration::from_secs(60), &c)
        });
        until_waited_for(&p);
        assert!(!waiter.is_finished());
        cancel.store(true, Ordering::Relaxed);
        assert!(!waiter.join().unwrap());
        assert!(
            begun.elapsed() < Duration::from_secs(20),
            "{:?}",
            begun.elapsed()
        );
    }

    #[test]
    fn a_master_that_does_not_answer_failed_and_is_killed() {
        let d = dir();
        let f = ssh(d.path().join("cm-a"));
        let out = start(&f, &target(d.path()), |_| ok(""));
        assert!(out.is_err(), "{out:?}");
        assert_eq!(pkills(&f).len(), 1);
    }

    #[test]
    fn what_ssh_logged_comes_back_as_its_stderr() {
        let d = dir();
        let out = start(&ssh(d.path().join("cm-a")), &target(d.path()), |a| {
            assert_eq!(a[1], "-E");
            std::fs::write(&a[2], "Permission denied (publickey).\n").unwrap();
            fail(255, "proxy said\n")
        });
        assert_eq!(
            out.unwrap().stderr,
            b"proxy said\nPermission denied (publickey).\n"
        );
    }

    #[test]
    fn without_a_lock_nothing_is_removed_and_the_login_goes_on() {
        for busy in [false, true] {
            let d = dir();
            let p = d.path().join("cm-a");
            dead(&p);
            let go = AtomicBool::new(false);
            let _held = if busy {
                Some(lock_socket(&p, Duration::ZERO, &go).unwrap())
            } else {
                // no lock file can be made
                std::fs::create_dir(d.path().join("cm-a.lock")).unwrap();
                None
            };
            let f = ssh(p.clone());
            let mut started = false;
            let (_, logged_in) = unshared(&f, &target(d.path()), |_| {
                started = true;
                fail(
                    0,
                    "ControlSocket x already exists, disabling multiplexing\n",
                )
            });
            assert!(logged_in, "busy {busy}");
            assert!(started && p.exists());
            assert_eq!(pkills(&f).len(), 1);
        }
    }

    #[test]
    fn a_path_that_ssh_does_not_name_is_left_alone() {
        let d = dir();
        let p = d.path().join("cm-a");
        dead(&p);
        let f = FakeCmd::new(|a| {
            if a.iter().any(|x| x == "-O") {
                code(255)
            } else {
                ok("")
            }
        });
        let out = start(&f, &target(d.path()), |_| ok(""));
        assert_eq!(out.map(|o| o.code), Ok(Some(0)));
        assert!(p.exists() && pkills(&f).is_empty());
    }

    #[test]
    fn a_socket_that_is_named_outside_our_folder_is_left_alone() {
        let (d, elsewhere) = (dir(), dir());
        let p = elsewhere.path().join("cm-a");
        dead(&p);
        let out = start(&ssh(p.clone()), &target(d.path()), |_| fail(255, ""));
        assert_eq!(out.map(|o| o.code), Ok(Some(255)));
        assert!(p.exists() && !elsewhere.path().join("cm-a.lock").exists());
    }

    #[test]
    fn a_wait_for_another_start_finds_its_master() {
        let d = dir();
        let p = d.path().join("cm-a");
        let t = target(d.path());
        let f = ssh(p.clone());
        let go = AtomicBool::new(false);
        // nobody to wait for
        assert!(!another_made_one(
            &*f,
            &t,
            Some(&p),
            Duration::from_secs(20),
            &go
        ));
        let held = take(&p);
        let (f2, t2, p2) = (f.clone(), t.clone(), p.clone());
        let waiter = std::thread::spawn(move || {
            let go = AtomicBool::new(false);
            another_made_one(&*f2, &t2, Some(&p2), Duration::from_secs(20), &go)
        });
        until_waited_for(&p);
        assert!(!waiter.is_finished());
        let _up = UnixListener::bind(&p).unwrap();
        drop(held);
        assert!(waiter.join().unwrap());
    }

    /// The real `pkill`: it takes the marked process and no other. Where
    /// there is none, that is said (the argv and when it is run are tested
    /// above without it).
    #[test]
    fn the_kill_takes_the_marked_process_only() {
        let spawn = |mark: &str| {
            std::process::Command::new("sh")
                .args(["-c", "sleep 20; :", mark])
                .spawn()
                .unwrap()
        };
        let log = tempfile::Builder::new()
            .prefix("hdir-ssh-")
            .tempfile()
            .unwrap();
        let argv = stray_kill_argv(me(), log.path()).unwrap();
        if let Err(e) = std::process::Command::new(&argv[0]).arg("-V").output() {
            assert_eq!(e.kind(), io::ErrorKind::NotFound, "{e}");
            // (not `eprintln!`: the test runner keeps that to itself)
            let _ = io::Write::write_all(
                &mut io::stderr(),
                b"\nSKIPPED the_kill_takes_the_marked_process_only: no pkill here\n",
            );
            return;
        }
        let mark = log.path().to_str().unwrap();
        let mut marked = spawn(mark);
        let mut other = spawn("hdir-ssh-other");
        let until = |what: &str, done: &mut dyn FnMut() -> bool| {
            let begun = Instant::now();
            while !done() {
                assert!(begun.elapsed() < Duration::from_secs(10), "{what}");
                std::thread::sleep(Duration::from_millis(20));
            }
        };
        until("pkill finds it", &mut || {
            SystemCmd.run(&argv).code == Some(0)
        });
        until("it ends", &mut || marked.try_wait().unwrap().is_some());
        assert!(!marked.wait().unwrap().success());
        assert!(other.try_wait().unwrap().is_none());
        other.kill().unwrap();
        other.wait().unwrap();
    }
}
