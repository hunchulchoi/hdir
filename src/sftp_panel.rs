//! What a panel on a server without `sh` does, over SFTP (docs/sftp.md):
//! telling such a server, its paths, its listings and reading its files.
//! Everything that takes a [`RemoteSession`] waits for the server: workers
//! only.
//!
//! A server path is used as the server writes it: `/home/me`, on Windows
//! `/C:/Users/me` with the drives under `/`.

use std::collections::VecDeque;
use std::ffi::OsStr;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::platform::{os_bytes, os_from_bytes, remote_bytes};
use crate::preview::{self, Limits, Preview};
use crate::props::{Facts, Ident, Kind, LinkInfo, LinkState};
use crate::remote::{REMOTE_DIR_CAP, RemoteEntry, RemoteKind};
use crate::remote_ops::Goto;
use crate::session::{CMD_TIMEOUT, RemoteSession};
use crate::sftp::{Answer, Attrs, Handle, OpenFlags, Request, Sftp, SftpError};

#[cfg(test)]
mod tests;

/// Names of one listing taken at most.
pub const LIST_CAP: usize = 200_000;
/// Links of one listing asked where they lead at most.
pub const LINKS_ASKED: usize = 1000;
/// READ requests of one file in flight.
const READS_AHEAD: usize = 8;
/// Links followed from one name at most.
const LINK_HOPS: usize = 40;

const TYPE: u32 = 0o170000;
pub(crate) const DIR: u32 = 0o040000;
pub(crate) const FILE: u32 = 0o100000;
pub(crate) const LINK: u32 = 0o120000;

/// Said for what SFTP panels do not do yet.
pub fn not_yet_msg() -> &'static str {
    crate::i18n::t("SFTP 서버에서는 아직 안 됨", "Not yet on an SFTP server")
}

/// Whether the answer to `uname -s` is that of a POSIX shell hdir can work
/// with. An empty one is `ForceCommand internal-sftp`; Git's shell on
/// Windows runs behind PowerShell, which changes the quotes of a command.
pub fn speaks_shell(code: Option<i32>, stdout: &[u8]) -> bool {
    let name = stdout.trim_ascii();
    let windows_tools = [&b"MINGW"[..], b"MSYS", b"CYGWIN"];
    code == Some(0) && !name.is_empty() && !windows_tools.iter().any(|w| name.starts_with(w))
}

/// `X:` in front of `path`.
fn drive(path: &[u8]) -> bool {
    matches!(path, [d, b':', ..] if d.is_ascii_alphabetic())
}

/// Whether `realpath .` is that of a Windows server (`/C:/…`).
pub fn is_windows_home(home: &[u8]) -> bool {
    matches!(home, [b'/', rest @ ..] if drive(rest) && matches!(rest.get(2), None | Some(b'/')))
}

fn join_bytes(dir: &[u8], name: &[u8]) -> Vec<u8> {
    let dir = dir.strip_suffix(b"/").unwrap_or(dir);
    [dir, b"/", name].concat()
}

/// The entry `name` of the server folder `dir`, joined as text: on a Windows
/// client [`Path::join`] would make `C:` a drive of this computer.
pub fn join(dir: &Path, name: &OsStr) -> PathBuf {
    let bytes = join_bytes(&remote_bytes(dir.as_os_str()), os_bytes(name).as_ref());
    PathBuf::from(os_from_bytes(bytes))
}

/// `path` as it is sent to the server: a drive's root needs its slash.
pub fn wire(path: &[u8], windows: bool) -> Vec<u8> {
    let mut v = path.to_vec();
    if windows && v.len() == 3 && v[0] == b'/' && drive(&v[1..]) {
        v.push(b'/');
    }
    v
}

fn without_slashes(mut path: Vec<u8>) -> Vec<u8> {
    while path.len() > 1 && path.ends_with(b"/") {
        path.pop();
    }
    path
}

/// The folder and the name of `path`; `None` for `/`.
pub(crate) fn split(path: &[u8]) -> Option<(&[u8], &[u8])> {
    let at = path.iter().rposition(|&b| b == b'/')?;
    let name = &path[at + 1..];
    let dir = if at == 0 { &path[..1] } else { &path[..at] };
    (!name.is_empty()).then_some((dir, name))
}

/// `.`, `..` and doubled slashes taken out of an absolute path.
fn lexical(path: &[u8]) -> Vec<u8> {
    let mut parts: Vec<&[u8]> = Vec::new();
    for part in path.split(|&b| b == b'/') {
        match part {
            b"" | b"." => {}
            b".." => {
                parts.pop();
            }
            p => parts.push(p),
        }
    }
    [&b"/"[..], &parts.join(&b'/')].concat()
}

/// The server path a typed `target` means, seen from `cwd`. On a Windows
/// server `\` is a separator, `C:` a drive, and `..` is read by its letters
/// (the server does not go through a link for it either).
pub fn typed(cwd: &[u8], home: &[u8], target: &str, windows: bool) -> Vec<u8> {
    let mut t = target.as_bytes().to_vec();
    if windows {
        t.iter_mut()
            .filter(|b| **b == b'\\')
            .for_each(|b| *b = b'/');
    }
    let path = if t == b"~" {
        home.to_vec()
    } else if let Some(rest) = t.strip_prefix(b"~/") {
        join_bytes(home, rest)
    } else if windows && drive(&t) && matches!(t.get(2), None | Some(b'/')) {
        [&b"/"[..], &t].concat()
    } else if t.starts_with(b"/") {
        t
    } else if t.is_empty() || t == b"." {
        cwd.to_vec()
    } else {
        join_bytes(cwd, &t)
    };
    if windows {
        lexical(&path)
    } else {
        without_slashes(path)
    }
}

pub(crate) fn kind_of(attrs: &Attrs) -> u32 {
    attrs.mode.unwrap_or(0) & TYPE
}

fn time(secs: u32) -> Option<SystemTime> {
    (secs > 0).then(|| UNIX_EPOCH + Duration::from_secs(secs.into()))
}

/// The entries of `dir`, and how many names were left out.
pub fn list(
    s: &RemoteSession,
    dir: &Path,
    show_hidden: bool,
) -> Result<(Vec<RemoteEntry>, usize), String> {
    let never = AtomicBool::new(false);
    let windows = s.sftp_windows();
    let at = remote_bytes(dir.as_os_str()).into_owned();
    let drives = windows && at == b"/";
    s.with_sftp(|sftp| {
        let (names, more) = sftp.read_dir(&wire(&at, windows), LIST_CAP, &never)?;
        // (how many are behind the cap is not known)
        let mut skipped = usize::from(more);
        let mut entries = Vec::with_capacity(names.len());
        let mut links = Vec::new();
        for e in names {
            if e.name.is_empty() || e.name.contains(&b'/') || e.name.contains(&0) {
                skipped += 1;
                continue;
            }
            if !show_hidden && e.name.first() == Some(&b'.') {
                continue;
            }
            let is_drive = drives && e.name.len() == 2 && drive(&e.name);
            let name = os_from_bytes(e.name);
            if cfg!(windows) && !is_drive && !crate::platform::usable_remote_name(&name) {
                skipped += 1;
                continue;
            }
            let kind = match kind_of(&e.attrs) {
                _ if is_drive => RemoteKind::Dir,
                DIR => RemoteKind::Dir,
                LINK => RemoteKind::Symlink,
                FILE | 0 => RemoteKind::File,
                _ => RemoteKind::Special,
            };
            if kind == RemoteKind::Symlink && links.len() < LINKS_ASKED {
                links.push(entries.len());
            }
            entries.push(RemoteEntry {
                name,
                kind,
                size: e.attrs.size.unwrap_or(0),
                mtime: e.attrs.times.and_then(|t| time(t.1)),
                mode: e.attrs.mode.unwrap_or(0) & 0o7777,
                target_is_dir: false,
            });
        }
        // all asked at once: one round trip, not one for each link, and one
        // limit for all of them
        let until = Instant::now() + CMD_TIMEOUT;
        let asked = links
            .into_iter()
            .map(|i| {
                let path = join_bytes(&at, &os_bytes(&entries[i].name));
                let request = Request::Stat { path: &path };
                Ok((i, sftp.send(request, &never)?))
            })
            .collect::<Result<Vec<_>, SftpError>>()?;
        for (i, pending) in asked {
            match pending.wait(until.saturating_duration_since(Instant::now()), &never) {
                Ok(Answer::Attrs(a)) => entries[i].target_is_dir = kind_of(&a) == DIR,
                Err(e) if !sftp.is_alive() => return Err(e),
                // a broken link, or one that may not be followed
                _ => {}
            }
        }
        Ok((entries, skipped))
    })
    .map_err(|e| s.sftp_why(&e))
}

/// [`crate::remote_ops::resolve_goto`] over SFTP.
pub fn resolve(
    s: &RemoteSession,
    cwd: &Path,
    target: &str,
    missing_ok: bool,
) -> Result<Goto, String> {
    let never = AtomicBool::new(false);
    let windows = s.sftp_windows();
    let cwd = remote_bytes(cwd.as_os_str());
    let path = typed(&cwd, s.sftp_home(), target, windows);
    let found = s.with_sftp(|sftp| {
        // the server's own spelling of a folder that is there
        let real = |p: &[u8]| -> Result<PathBuf, SftpError> {
            let p = if windows && p == b"/" {
                p.to_vec()
            } else {
                without_slashes(sftp.realpath(&wire(p, windows), &never)?)
            };
            if !p.starts_with(b"/") {
                return Err(SftpError::BadAnswer);
            }
            Ok(PathBuf::from(os_from_bytes(p)))
        };
        // the list of drives is no folder to ask about
        let stat = |p: &[u8]| -> Result<u32, SftpError> {
            if windows && p == b"/" {
                return Ok(DIR);
            }
            Ok(kind_of(&sftp.stat(&wire(p, windows), &never)?))
        };
        let (there, why) = match stat(&path) {
            Ok(DIR) => {
                return Ok(Goto {
                    dir: real(&path)?,
                    focus: None,
                    missing: false,
                });
            }
            Ok(_) => (true, SftpError::NoSuchFile),
            Err(why) => {
                // a link that leads nowhere is there all the same
                let link = sftp.lstat(&wire(&path, windows), &never).is_ok();
                (link, why)
            }
        };
        if !there && !(missing_ok && why == SftpError::NoSuchFile) {
            return Err(why);
        }
        let Some((dir, name)) = split(&path) else {
            return Err(why);
        };
        if stat(dir)? != DIR {
            return Err(why);
        }
        Ok(Goto {
            dir: real(dir)?,
            focus: Some(os_from_bytes(name.to_vec())),
            missing: !there,
        })
    });
    found.map_err(|e| {
        let why = s.sftp_why(&e);
        if s.is_alive() {
            format!("{}: {why}", crate::search_view::clean(target))
        } else {
            why
        }
    })
}

/// Why a path is not read.
pub(crate) enum NotRead {
    Folder,
    Special,
    Missing,
    Broken,
    Sftp(SftpError),
    /// This computer's side of a copy.
    Here(std::io::Error),
}

impl From<SftpError> for NotRead {
    fn from(e: SftpError) -> Self {
        match e {
            SftpError::NoSuchFile => NotRead::Missing,
            e => NotRead::Sftp(e),
        }
    }
}

impl NotRead {
    pub(crate) fn message(&self, s: &RemoteSession) -> String {
        match self {
            NotRead::Folder => crate::tr!("디렉터리", "Directory"),
            NotRead::Special => crate::remote_ops::special_file().into(),
            NotRead::Missing => crate::tr!("파일 없음", "File not found"),
            NotRead::Broken => crate::tr!("깨진 링크", "Broken link"),
            NotRead::Sftp(e) => s.sftp_why(e),
            NotRead::Here(e) => e.to_string(),
        }
    }
}

/// [`RemoteSession::with_sftp`] for work that may fail for other reasons too.
pub(crate) fn on_conn<T>(
    s: &RemoteSession,
    f: impl FnOnce(&Sftp) -> Result<T, NotRead>,
) -> Result<T, NotRead> {
    let mut out = None;
    let asked = s.with_sftp(|sftp| match f(sftp) {
        Err(NotRead::Sftp(e)) => Err(e),
        other => {
            out = Some(other);
            Ok(())
        }
    });
    match (asked, out) {
        (Ok(()), Some(out)) => out,
        (Err(e), _) => Err(NotRead::Sftp(e)),
        (Ok(()), None) => Err(NotRead::Sftp(SftpError::BadAnswer)),
    }
}

/// Run `f` with a flag that is raised once `limit` is over or `cancel` is
/// raised. (Without a thread for it each request still has its own limit.)
pub(crate) fn within<T>(
    limit: Duration,
    cancel: &AtomicBool,
    f: impl FnOnce(&AtomicBool) -> T,
) -> T {
    use std::sync::mpsc::{RecvTimeoutError, channel};
    let over = AtomicBool::new(false);
    let until = Instant::now() + limit;
    std::thread::scope(|scope| {
        let (_going, ended) = channel::<()>();
        let watch = std::thread::Builder::new().name("hdir-sftp-limit".into());
        let _ = watch.spawn_scoped(scope, || {
            let ended = ended;
            loop {
                let left = until.saturating_duration_since(Instant::now());
                let wait = left.min(Duration::from_millis(50));
                if ended.recv_timeout(wait) != Err(RecvTimeoutError::Timeout) {
                    return;
                }
                if left.is_zero() || cancel.load(Ordering::SeqCst) {
                    over.store(true, Ordering::SeqCst);
                    return;
                }
            }
        });
        f(&over)
    })
}

/// Whether the folder at `at`, as `lstat` or a listing showed it, is a plain
/// one: a Windows junction looks like it, and only `FAILURE` to `readlink`
/// tells (docs/sftp.md section 6). Any answer but those of a link and of a
/// junction is an error: a path that is too long, for one, "is not there".
pub(crate) fn plain_folder(
    sftp: &Sftp,
    at: &[u8],
    windows: bool,
    cancel: &AtomicBool,
) -> Result<bool, SftpError> {
    use crate::sftp::proto::{BAD_MESSAGE, FAILURE};
    if !windows {
        return Ok(true);
    }
    match sftp.readlink(&wire(at, windows), cancel) {
        Err(SftpError::Failure { code: FAILURE, .. }) => Ok(true),
        Ok(_)
        | Err(SftpError::Failure {
            code: BAD_MESSAGE, ..
        }) => Ok(false),
        Err(e) => Err(e),
    }
}

/// Where the bytes of a file go.
pub(crate) trait Sink {
    fn put(&mut self, bytes: &[u8]) -> std::io::Result<()>;
    fn cancel(&self) -> &AtomicBool;
}

struct Plain<'a> {
    to: &'a mut dyn Write,
    cancel: &'a AtomicBool,
}

impl Sink for Plain<'_> {
    fn put(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        self.to.write_all(bytes)
    }
    fn cancel(&self) -> &AtomicBool {
        self.cancel
    }
}

/// A file open for reading, closed on every way out.
pub(crate) struct Reading<'a> {
    sftp: &'a Sftp,
    handle: Option<Handle>,
    /// What the server says the file has.
    pub(crate) size: Option<u64>,
}

impl Drop for Reading<'_> {
    fn drop(&mut self) {
        if let Some(h) = self.handle.take() {
            // (not waited for: the server may be the reason to leave)
            self.sftp.close_later(h);
        }
    }
}

/// Open the regular file at `at` (links followed). A device, a pipe or a
/// socket is never opened: the server could hang on it.
pub(crate) fn open_file<'a>(
    sftp: &'a Sftp,
    at: &[u8],
    cancel: &AtomicBool,
) -> Result<Reading<'a>, NotRead> {
    let mut attrs = sftp.lstat(at, cancel)?;
    if kind_of(&attrs) == LINK {
        attrs = match sftp.stat(at, cancel) {
            Err(SftpError::NoSuchFile) => return Err(NotRead::Broken),
            a => a?,
        };
    }
    match kind_of(&attrs) {
        FILE => {}
        DIR => return Err(NotRead::Folder),
        _ => return Err(NotRead::Special),
    }
    let flags = OpenFlags {
        read: true,
        ..OpenFlags::default()
    };
    let mut file = Reading {
        sftp,
        handle: Some(sftp.open(at, flags, None, cancel)?),
        size: None,
    };
    // another file may stand there since it was looked at
    let now = match &file.handle {
        Some(h) => sftp.fstat(h, cancel)?,
        None => return Err(NotRead::Sftp(SftpError::BadAnswer)),
    };
    if kind_of(&now) != FILE {
        return Err(NotRead::Special);
    }
    file.size = now.size;
    Ok(file)
}

impl<'a> Reading<'a> {
    /// The file behind `handle`, opened by the caller.
    pub(crate) fn of(sftp: &'a Sftp, handle: Handle, size: Option<u64>) -> Reading<'a> {
        Reading {
            sftp,
            handle: Some(handle),
            size,
        }
    }

    /// The handle, still open.
    pub(crate) fn into_handle(mut self) -> Option<Handle> {
        self.handle.take()
    }

    /// What the server says of the open file now.
    pub(crate) fn stat(&self, cancel: &AtomicBool) -> Result<Attrs, NotRead> {
        match &self.handle {
            Some(h) => Ok(self.sftp.fstat(h, cancel)?),
            None => Err(NotRead::Sftp(SftpError::BadAnswer)),
        }
    }

    /// Write the file into `to`, `max` bytes at most however long it is,
    /// with several requests in flight. How many bytes that were.
    pub(crate) fn copy(
        &self,
        max: u64,
        to: &mut dyn Write,
        cancel: &AtomicBool,
    ) -> Result<u64, NotRead> {
        self.copy_into(max, &mut Plain { to, cancel })
    }

    /// [`Reading::copy`] where what takes the bytes also says when to stop.
    pub(crate) fn copy_into(&self, max: u64, to: &mut dyn Sink) -> Result<u64, NotRead> {
        let Some(handle) = &self.handle else {
            return Err(NotRead::Sftp(SftpError::BadAnswer));
        };
        let chunk = self.sftp.max_read() as u64;
        let mut flying = VecDeque::new();
        let mut next = 0;
        let mut written = 0;
        loop {
            while flying.len() < READS_AHEAD && next < max {
                let len = chunk.min(max - next) as u32;
                let request = Request::Read {
                    handle: handle.bytes(),
                    offset: next,
                    len,
                };
                flying.push_back((next, len as usize, self.sftp.send(request, to.cancel())?));
                next += u64::from(len);
            }
            let Some((offset, len, pending)) = flying.pop_front() else {
                return Ok(written);
            };
            let mut got = match pending.wait(CMD_TIMEOUT, to.cancel())? {
                Answer::Data(d) => d,
                Answer::Status {
                    code: crate::sftp::proto::EOF,
                    ..
                } => return Ok(written),
                _ => return Err(NotRead::Sftp(SftpError::BadAnswer)),
            };
            // a short read is not the end: the rest is asked for again
            while got.len() < len {
                if to.cancel().load(Ordering::SeqCst) {
                    return Err(NotRead::Sftp(SftpError::Cancelled));
                }
                let at = offset + got.len() as u64;
                let more = self
                    .sftp
                    .read(handle, at, (len - got.len()) as u32, to.cancel())?;
                if more.is_empty() {
                    break;
                }
                got.extend(more);
            }
            to.put(&got).map_err(NotRead::Here)?;
            written += got.len() as u64;
            if got.len() < len {
                return Ok(written);
            }
        }
    }
}

/// The start of a file (`max` bytes at most) and the size it says it has.
fn head(s: &RemoteSession, path: &Path, max: u64) -> Result<(u64, Vec<u8>), NotRead> {
    let never = AtomicBool::new(false);
    let at = wire(&remote_bytes(path.as_os_str()), s.sftp_windows());
    on_conn(s, |sftp| {
        let file = open_file(sftp, &at, &never)?;
        let mut bytes = Vec::new();
        file.copy(max, &mut bytes, &never)?;
        Ok((file.size.unwrap_or(bytes.len() as u64), bytes))
    })
}

/// [`crate::remote_ops::preview`] over SFTP.
pub fn preview(s: &RemoteSession, path: &Path, limits: Limits) -> Preview {
    match head(s, path, limits.max_bytes as u64 + 3) {
        Ok((size, bytes)) => preview::classify_with(&bytes, size, limits),
        Err(NotRead::Folder) => folder_info(s, path),
        Err(NotRead::Special) => Preview::Binary {
            size: 0,
            kind: preview::special_file_kind(),
        },
        Err(e) => Preview::Error(e.message(s)),
    }
}

fn folder_info(s: &RemoteSession, path: &Path) -> Preview {
    let never = AtomicBool::new(false);
    let at = wire(&remote_bytes(path.as_os_str()), s.sftp_windows());
    match s.with_sftp(|sftp| sftp.read_dir(&at, REMOTE_DIR_CAP, &never)) {
        Ok((_, true)) => Preview::Info(crate::tr!(
            "원격 디렉터리 · 항목 {REMOTE_DIR_CAP}개 이상",
            "Remote directory · {REMOTE_DIR_CAP}+ items"
        )),
        Ok((names, false)) => {
            let n = names.len();
            Preview::Info(crate::tr!(
                "원격 디렉터리 · 항목 {n}개",
                "Remote directory · {n} items"
            ))
        }
        Err(e) => Preview::Error(s.sftp_why(&e)),
    }
}

/// [`crate::remote_ops::read_whole`] over SFTP.
pub fn read_whole(s: &RemoteSession, path: &Path, limit: u64) -> Result<Option<Vec<u8>>, String> {
    let (size, bytes) = head(s, path, limit.saturating_add(1)).map_err(|e| e.message(s))?;
    if size > limit || bytes.len() as u64 > limit {
        return Ok(None);
    }
    if (bytes.len() as u64) < size {
        return Err(changed_msg().into());
    }
    Ok(Some(bytes))
}

fn changed_msg() -> &'static str {
    crate::i18n::t(
        "읽는 동안 파일이 바뀜",
        "The file changed while it was read",
    )
}

/// Write the regular file `path` into `to`: what it has as it is opened, so
/// that one which grows for ever comes to an end.
pub fn download(
    s: &RemoteSession,
    path: &Path,
    to: &mut dyn Write,
    cancel: &AtomicBool,
) -> Result<(), String> {
    let at = wire(&remote_bytes(path.as_os_str()), s.sftp_windows());
    let (size, written) = on_conn(s, |sftp| {
        let file = open_file(sftp, &at, cancel)?;
        let size = file.size.ok_or(NotRead::Sftp(SftpError::BadAnswer))?;
        Ok((size, file.copy(size, to, cancel)?))
    })
    .map_err(|e| e.message(s))?;
    match written == size {
        true => Ok(()),
        false => Err(changed_msg().into()),
    }
}

/// Whether the link at `path` leads to a secret `.env` file, or cannot be
/// followed to where it ends (then it is masked too). Only the last name of
/// each target tells; `realpath` is not used, since a Windows server does not
/// follow links there.
pub fn leads_to_secret(s: &RemoteSession, path: &Path) -> bool {
    let never = AtomicBool::new(false);
    let windows = s.sftp_windows();
    let mut at = remote_bytes(path.as_os_str()).into_owned();
    s.with_sftp(|sftp| {
        for _ in 0..LINK_HOPS {
            if kind_of(&sftp.lstat(&wire(&at, windows), &never)?) != LINK {
                return Ok(false);
            }
            let mut to = sftp.readlink(&wire(&at, windows), &never)?;
            if windows {
                to.iter_mut()
                    .filter(|b| **b == b'\\')
                    .for_each(|b| *b = b'/');
                // (Windows opens `.env. ` as `.env`)
                while to.ends_with(b".") || to.ends_with(b" ") {
                    to.pop();
                }
            }
            if crate::env_guard::is_secret_env_path(Path::new(&os_from_bytes(to.clone()))) {
                return Ok(true);
            }
            at = if windows && drive(&to) {
                [&b"/"[..], &to].concat()
            } else if to.starts_with(b"/") {
                to
            } else {
                let dir = split(&at).map_or(&b"/"[..], |(dir, _)| dir);
                join_bytes(dir, &to)
            };
        }
        Ok(true)
    })
    .unwrap_or(true)
}

/// [`crate::props_remote::collect_remote`] over SFTP: what `lstat` tells.
pub fn facts(s: &RemoteSession, path: &Path) -> Result<Facts, String> {
    let never = AtomicBool::new(false);
    let bytes = remote_bytes(path.as_os_str()).into_owned();
    let windows = s.sftp_windows();
    let at = wire(&bytes, windows);
    let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
    s.with_sftp(|sftp| {
        let a = sftp.lstat(&at, &never)?;
        let kind = a
            .mode
            .map_or(Kind::Other, crate::props_remote::kind_of_mode);
        let link = if kind == Kind::Symlink {
            let target = sftp.readlink(&at, &never).ok().map(|t| text(&t));
            let mut link = LinkInfo {
                target,
                ..LinkInfo::default()
            };
            match sftp.stat(&at, &never) {
                Ok(t) => {
                    link.state = Some(LinkState::Ok);
                    link.target_kind = t.mode.map(crate::props_remote::kind_of_mode);
                    link.target_size = t.size;
                }
                Err(SftpError::NoSuchFile) => link.state = Some(LinkState::Broken),
                Err(e) if !sftp.is_alive() => return Err(e),
                Err(_) => {}
            }
            Some(link)
        } else {
            None
        };
        let id = |id| Ident { name: None, id };
        // (made up by a Windows server: `rw-------` and owner 0 for all)
        let unix = |_: &u32| !windows;
        let owner = a.uid_gid.filter(|u| unix(&u.0));
        Ok(Facts {
            name: crate::props_remote::base_name(&text(&bytes)),
            path: Some(text(&bytes)),
            kind,
            size: a.size.filter(|_| kind != Kind::Dir),
            accessed: a.times.and_then(|t| time(t.0)),
            modified: a.times.and_then(|t| time(t.1)),
            mode: a.mode.filter(unix).map(|m| m & 0o7777),
            owner: owner.map(|u| id(Some(u.0))),
            group: owner.map(|u| id(Some(u.1))),
            link,
            ..Facts::default()
        })
    })
    .map_err(|e| s.sftp_why(&e))
}
