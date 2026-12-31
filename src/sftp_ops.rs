//! HDIR-505: rename, new folder, new file, delete and saving an edit on a
//! server without `sh` (docs/sftp.md sections 4 to 6). Blocking.

use std::collections::HashSet;
use std::ffi::OsString;
use std::fs;
use std::hash::{BuildHasher, Hasher};
use std::io::{Read, Seek};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use crate::checksum::Sha256;
use crate::platform::{os_from_bytes, remote_bytes};
use crate::session::{CMD_TIMEOUT, RemoteSession};
use crate::sftp::proto::{
    Attrs, BAD_MESSAGE, COPY_DATA, FAILURE, FSYNC, OpenFlags, POSIX_RENAME, Request,
};
use crate::sftp::{Handle, Sftp, SftpError};
use crate::sftp_copy::{child, fold, holds_home, windows_can_hold};
use crate::sftp_panel::{Reading, split, wire};

const TYPE: u32 = 0o170_000;
const DIR: u32 = 0o040_000;
const FILE: u32 = 0o100_000;
const LINK: u32 = 0o120_000;
/// Folders below the chosen item.
const DEPTH: usize = 200;
/// Entries one listing of a folder being deleted holds.
const CAP: usize = 100_000;
/// REMOVEs, or WRITEs, sent before the first answer is waited for.
const AHEAD: usize = 8;
/// What an answer still gets after Esc: what was sent may well be done.
const GRACE: Duration = Duration::from_secs(2);
/// A copy inside the server takes as long as the file is big.
const COPY_LIMIT: Duration = Duration::from_secs(600);
/// Links followed to the file that is saved.
const HOPS: usize = 40;
/// Folders of a Windows drive that are never deleted.
const SYSTEM: [&str; 9] = [
    "windows",
    "program files",
    "program files (x86)",
    "programdata",
    "users",
    "$recycle.bin",
    "system volume information",
    "recovery",
    "boot",
];

/// A text for the person, or what the server answered.
enum Why {
    Sftp(SftpError),
    Text(String),
}

impl From<SftpError> for Why {
    fn from(e: SftpError) -> Why {
        Why::Sftp(e)
    }
}

/// `f` on the panel's connection.
fn on_panel<T>(s: &RemoteSession, f: impl FnOnce(&Sftp) -> Result<T, Why>) -> Result<T, String> {
    s.with_sftp(|sftp| match f(sftp) {
        Ok(v) => Ok(Ok(v)),
        Err(Why::Text(t)) => Ok(Err(t)),
        Err(Why::Sftp(e)) => Err(e),
    })
    .map_err(|e| s.sftp_why(&e))?
}

fn raw(path: &Path) -> Vec<u8> {
    remote_bytes(path.as_os_str()).into_owned()
}

fn as_path(at: Vec<u8>) -> PathBuf {
    PathBuf::from(os_from_bytes(at))
}

fn shown(name: &[u8]) -> String {
    crate::search_view::clean(&String::from_utf8_lossy(name))
}

fn kind(a: &Attrs) -> u32 {
    a.mode.unwrap_or(0) & TYPE
}

fn look(sftp: &Sftp, at: &[u8], windows: bool) -> Result<Option<Attrs>, SftpError> {
    match sftp.lstat(&wire(at, windows), &AtomicBool::new(false)) {
        Ok(a) => Ok(Some(a)),
        Err(SftpError::NoSuchFile) => Ok(None),
        Err(e) => Err(e),
    }
}

/// Writable by everybody and without the sticky bit, or nothing says it is
/// not: somebody could swap what is in it.
fn open_to_all(mode: Option<u32>) -> bool {
    mode.is_none_or(|m| m & 0o002 != 0 && m & 0o1000 == 0)
}

fn exists(name: &str) -> Why {
    Why::Text(crate::tr!("이미 존재함: {name}", "Already exists: {name}"))
}

/// A name the server keeps as it is written.
fn name_ok(s: &RemoteSession, name: &str) -> Result<(), String> {
    crate::remote_ops::validate_name(name)?;
    if s.sftp_windows() && !windows_can_hold(name.as_bytes()) {
        return Err(crate::tr!(
            "서버(Windows)가 그대로 담을 수 없는 이름: {name}",
            "The server (Windows) cannot hold this name as it is: {name}"
        ));
    }
    Ok(())
}

// ---- new folder, new file, rename

pub fn mkdir(s: &RemoteSession, parent: &Path, name: &str) -> Result<PathBuf, String> {
    name_ok(s, name)?;
    let (at, windows) = (child(&raw(parent), name.as_bytes()), s.sftp_windows());
    let never = AtomicBool::new(false);
    on_panel(s, |sftp| {
        match sftp.mkdir(&wire(&at, windows), None, &never) {
            Ok(()) => Ok(()),
            Err(e @ SftpError::Failure { .. }) => match look(sftp, &at, windows)? {
                Some(_) => Err(exists(name)),
                None => Err(e.into()),
            },
            Err(e) => Err(e.into()),
        }
    })?;
    Ok(as_path(at))
}

/// An empty file `parent/name`; an existing name is an error.
pub fn new_file(s: &RemoteSession, parent: &Path, name: &str) -> Result<PathBuf, String> {
    name_ok(s, name)?;
    let (at, windows) = (child(&raw(parent), name.as_bytes()), s.sftp_windows());
    let never = AtomicBool::new(false);
    let flags = OpenFlags {
        write: true,
        create: true,
        excl: true,
        ..OpenFlags::default()
    };
    on_panel(s, |sftp| {
        match sftp.open(&wire(&at, windows), flags, None, &never) {
            Ok(handle) => Ok(sftp.close(handle, &never)?),
            Err(e @ SftpError::Failure { .. }) => match look(sftp, &at, windows)? {
                Some(_) => Err(exists(name)),
                None => Err(e.into()),
            },
            Err(e) => Err(e.into()),
        }
    })?;
    Ok(as_path(at))
}

/// Remove a file made by [`new_file`], only while it is surely still empty.
pub fn rm_empty(s: &RemoteSession, path: &Path) -> Result<(), String> {
    let (at, windows) = (raw(path), s.sftp_windows());
    on_panel(s, |sftp| match look(sftp, &at, windows)? {
        Some(a) if kind(&a) == FILE && a.size == Some(0) => {
            Ok(sftp.remove(&wire(&at, windows), &AtomicBool::new(false))?)
        }
        _ => Err(Why::Text(crate::remote_ops::not_empty_msg())),
    })
}

/// What stands at a name, as a delete takes it.
enum What {
    Missing,
    Folder(Attrs),
    /// A Windows junction: a folder to `lstat`, gone by RMDIR alone.
    Junction,
    Link,
    Other,
}

fn what(sftp: &Sftp, at: &[u8], windows: bool) -> Result<What, SftpError> {
    let Some(a) = look(sftp, at, windows)? else {
        return Ok(What::Missing);
    };
    Ok(match kind(&a) {
        LINK => What::Link,
        DIR if !windows => What::Folder(a),
        // only a plain failure says "no link and no junction"
        DIR => match sftp.readlink(&wire(at, windows), &AtomicBool::new(false)) {
            Ok(_) => What::Link,
            Err(SftpError::Failure { code: FAILURE, .. }) => What::Folder(a),
            Err(SftpError::Failure {
                code: BAD_MESSAGE, ..
            }) => What::Junction,
            Err(e) => return Err(e),
        },
        _ => What::Other,
    })
}

/// `rmdir`, of a plain folder alone.
pub fn rmdir(s: &RemoteSession, path: &Path) -> Result<(), String> {
    let (at, windows) = (raw(path), s.sftp_windows());
    on_panel(s, |sftp| match what(sftp, &at, windows)? {
        What::Folder(_) => Ok(sftp.rmdir(&wire(&at, windows), &AtomicBool::new(false))?),
        _ => Err(Why::Text(
            crate::i18n::t(
                "일반 폴더가 아니라 지우지 않음",
                "Not removed: not a plain folder",
            )
            .into(),
        )),
    })
}

/// The names in the folder `dir`, and whether all of them came.
fn names(sftp: &Sftp, dir: &[u8], windows: bool) -> Result<(Vec<Vec<u8>>, bool), SftpError> {
    let never = AtomicBool::new(false);
    let (entries, cut) =
        sftp.read_dir_told(&wire(dir, windows), crate::sftp_panel::LIST_CAP, &never)?;
    Ok((entries.into_iter().map(|e| e.name).collect(), cut.is_none()))
}

pub fn rename(s: &RemoteSession, from: &Path, new_name: &str) -> Result<PathBuf, String> {
    rename_with(s, from, new_name, &AtomicBool::new(false))
}

/// [`rename`]; `cancel` gives up waiting for the answer of the rename.
pub(crate) fn rename_with(
    s: &RemoteSession,
    from: &Path,
    new_name: &str,
    cancel: &AtomicBool,
) -> Result<PathBuf, String> {
    name_ok(s, new_name)?;
    let (from, windows) = (raw(from), s.sftp_windows());
    let Some((dir, old)) = split(&from) else {
        return Err(crate::tr!("잘못된 경로", "Invalid path"));
    };
    let new = new_name.as_bytes();
    let to = child(dir, new);
    let (w_from, w_to) = (wire(&from, windows), wire(&to, windows));
    on_panel(s, |sftp| {
        // something answers to the new name: only the very file, where the
        // server takes both spellings for one, may be renamed to it
        let there = look(sftp, &to, windows)?;
        let respell = there.is_some();
        if respell {
            let alike = old != new && fold(old) == fold(new) && sftp.has(POSIX_RENAME);
            let only_old = alike && {
                let (all, whole) = names(sftp, dir, windows)?;
                let same: Vec<_> = all.iter().filter(|n| fold(n) == fold(new)).collect();
                whole && same.len() == 1 && same[0] == old
            };
            if !only_old {
                return Err(exists(new_name));
            }
        }
        // posix-rename of Windows' OpenSSH deletes an empty folder at the new
        // name first, and that is the folder itself (docs/sftp.md, section 6)
        let plain = there.is_some_and(|a| a.mode.is_some_and(|m| m & 0o170_000 == 0o100_000));
        if respell && windows && !plain {
            return over_another_name(sftp, dir, (&w_from, &w_to), cancel);
        }
        let done = match respell {
            true => sftp.posix_rename(&w_from, &w_to, cancel),
            false => sftp.rename(&w_from, &w_to, cancel),
        };
        match done {
            Ok(()) => Ok(()),
            Err(SftpError::Unsure(why)) => {
                let now = names(sftp, dir, windows).ok().filter(|(_, whole)| *whole);
                let there = now.map(|(all, _)| {
                    let has = |name: &[u8]| all.iter().any(|n| n == name);
                    (has(old), has(new))
                });
                Err(Why::Text(match there {
                    Some((false, true)) => return Ok(()),
                    Some((true, false)) => {
                        crate::tr!("이름이 바뀌지 않음: {why}", "Not renamed: {why}")
                    }
                    _ => crate::tr!(
                        "이름이 바뀌었는지 알 수 없음: {why}",
                        "Cannot tell whether it was renamed: {why}"
                    ),
                }))
            }
            Err(e @ SftpError::Failure { .. }) if look(sftp, &to, windows)?.is_some() => {
                Err(if respell { e.into() } else { exists(new_name) })
            }
            Err(e) => Err(e.into()),
        }
    })?;
    Ok(as_path(to))
}

/// Rename a folder in `dir` in two steps that never replace anything.
fn over_another_name(
    sftp: &Sftp,
    dir: &[u8],
    (from, to): (&[u8], &[u8]),
    cancel: &AtomicBool,
) -> Result<(), Why> {
    let random = std::collections::hash_map::RandomState::new()
        .build_hasher()
        .finish();
    let between = child(dir, format!(".hdir-name-{random:016x}").as_bytes());
    let w_between = wire(&between, true);
    // where the folder is once an answer is lost, or the way back is
    let settle = |why: SftpError| {
        let (name, why) = (shown(&between), why.message());
        let listed = names(sftp, dir, true).ok().filter(|(_, whole)| *whole);
        let has = |path: &[u8]| {
            let name = split(path).map(|(_, name)| name);
            listed
                .as_ref()
                .is_some_and(|(all, _)| all.iter().any(|n| Some(n.as_slice()) == name))
        };
        Err(Why::Text(match (has(from), has(&between), has(to)) {
            (false, false, true) => return Ok(()),
            (true, false, false) => {
                crate::tr!("이름이 바뀌지 않음: {why}", "Not renamed: {why}")
            }
            (false, true, false) => crate::tr!(
                "이름을 바꾸다 멈춤: 폴더가 {name}(으)로 남음: {why}",
                "Stopped while renaming: the folder is left as {name}: {why}"
            ),
            _ => crate::tr!(
                "이름을 바꾸다 멈춤: 폴더가 {name}(으)로 남아 있을 수 있음: {why}",
                "Stopped while renaming: the folder may be left as {name}: {why}"
            ),
        }))
    };
    match sftp.rename(from, &w_between, cancel) {
        Ok(()) => {}
        Err(why @ SftpError::Unsure(_)) => return settle(why),
        Err(why) => return Err(why.into()),
    }
    match sftp.rename(&w_between, to, cancel) {
        Ok(()) => Ok(()),
        Err(why @ SftpError::Unsure(_)) => settle(why),
        Err(why) => match sftp.rename(&w_between, from, &AtomicBool::new(false)) {
            Ok(()) => Err(why.into()),
            Err(_) => settle(why),
        },
    }
}

// ---- delete

fn home_refused() -> String {
    crate::i18n::t(
        "삭제 거부: 원격 홈 디렉터리(또는 상위)는 지울 수 없음",
        "Delete refused: the remote home directory (or above) cannot be deleted",
    )
    .into()
}

fn system_refused(name: &[u8]) -> String {
    let name = shown(name);
    crate::tr!(
        "삭제 거부: 시스템 폴더나 그 안의 것은 지울 수 없음 ({name})",
        "Delete refused: a system folder, or what is in it, cannot be deleted ({name})"
    )
}

fn swap_refused() -> String {
    crate::i18n::t(
        "삭제 거부: 다른 사용자가 쓸 수 있는 폴더(sticky 아님)는 지우지 않음",
        "Delete refused: a folder other users can write to (not sticky)",
    )
    .into()
}

fn unsure_way() -> String {
    crate::i18n::t(
        "삭제 거부: 가는 길이 일반 폴더인지 확실하지 않음 (접합점, 링크, 짧은 이름)",
        "Delete refused: not surely plain folders all the way (junction, link, short name)",
    )
    .into()
}

/// `NAME~1`: the other name Windows has for a long one.
fn short_name(name: &[u8]) -> bool {
    name.windows(2)
        .any(|w| w[0] == b'~' && w[1].is_ascii_digit())
}

fn parts(path: &[u8]) -> impl Iterator<Item = &[u8]> {
    path.split(|&b| b == b'/').filter(|p| !p.is_empty())
}

/// Whether `full`, on a Windows server, is a folder of the system.
fn system_folder(sftp: &Sftp, full: &[u8]) -> Result<bool, SftpError> {
    let parts: Vec<String> = parts(full).map(fold).collect();
    Ok(match parts.as_slice() {
        // Windows' own, however deep, but for what lies in its Temp
        [_, windows, rest @ ..] if windows == "windows" => rest.len() < 2 || rest[0] != "temp",
        [_, one] => SYSTEM.contains(&one.as_str()),
        [_, users, _] if users == "users" => {
            look(sftp, full, true)?.is_some_and(|a| kind(&a) != FILE)
        }
        _ => false,
    })
}

/// Whether Windows opens what `full` says: a part that it cannot hold
/// (`Windows.`, `a `) is another name to it than the one listed.
fn as_listed(full: &[u8]) -> bool {
    let drive = parts(full).next().is_some_and(|d| d.ends_with(b":"));
    drive && parts(full).skip(1).all(windows_can_hold)
}

/// Whether the folder `base` on a Windows server is reached through plain
/// folders alone, so that it is where its path says.
fn plain_way(sftp: &Sftp, base: &[u8]) -> Result<bool, SftpError> {
    let mut at = Vec::new();
    for (i, part) in parts(base).enumerate() {
        at = [&at[..], b"/", part].concat();
        let plain = i == 0 || matches!(what(sftp, &at, true)?, What::Folder(_));
        if !plain || short_name(part) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Why `name` in `base` on a Windows server may not be moved away: a move
/// deletes it there, and takes no more than a delete does.
pub(crate) fn move_refused(
    sftp: &Sftp,
    base: &[u8],
    name: &[u8],
) -> Result<Option<String>, SftpError> {
    let full = child(base, name);
    if system_folder(sftp, &full)? {
        return Ok(Some(system_refused(name)));
    }
    if !as_listed(&full) {
        return Ok(Some(unsure_way()));
    }
    let folder = matches!(what(sftp, &full, true)?, What::Folder(_));
    let sure = !folder || !short_name(name) && plain_way(sftp, base)?;
    Ok((!sure).then(unsure_way))
}

/// Whether everything to be deleted may be: looked at before anything goes.
fn check(
    s: &RemoteSession,
    sftp: &Sftp,
    base: &[u8],
    names: &[Vec<u8>],
    cancel: &AtomicBool,
) -> Result<(), String> {
    let windows = s.sftp_windows();
    let home = s.sftp_home();
    // (folded on every server: a disk may take two spellings for one)
    let holds = |full: &[u8], home: &[u8]| {
        holds_home(fold(full).as_bytes(), fold(home).as_bytes(), windows)
    };
    let why = |e: SftpError| s.sftp_why(&e);
    // where the folder really is; a Windows server cannot tell
    let real = match windows {
        true => None,
        false => {
            let folder = sftp.realpath(base, cancel).map_err(|_| {
                crate::tr!(
                    "삭제 거부: 원격 현재 경로를 확인할 수 없음",
                    "Delete refused: cannot check the remote current path"
                )
            })?;
            let home = sftp.realpath(home, cancel).map_err(|_| {
                crate::tr!(
                    "삭제 거부: 원격 홈 디렉터리를 알 수 없음",
                    "Delete refused: remote home directory unknown"
                )
            })?;
            Some((folder, home))
        }
    };
    for name in names {
        let full = child(base, name);
        let above_home = holds(&full, home)
            || real
                .as_ref()
                .is_some_and(|(dir, home)| holds(&child(dir, name), home));
        if above_home {
            return Err(home_refused());
        }
        if windows {
            if system_folder(sftp, &full).map_err(why)? {
                return Err(system_refused(name));
            }
            if !as_listed(&full) {
                return Err(unsure_way());
            }
        }
    }
    for name in names {
        let full = child(base, name);
        let What::Folder(_) = what(sftp, &full, windows).map_err(why)? else {
            continue;
        };
        if windows {
            if short_name(name) || !plain_way(sftp, base).map_err(why)? {
                return Err(unsure_way());
            }
        } else {
            let mode = |at: &[u8]| sftp.stat(at, cancel).map(|a| a.mode).map_err(why);
            if open_to_all(mode(base)?) || open_to_all(mode(&full)?) {
                return Err(swap_refused());
            }
        }
    }
    Ok(())
}

/// The delete stops here.
struct Stop(SftpError);

struct Walk<'a> {
    sftp: &'a Sftp,
    windows: bool,
    cancel: &'a AtomicBool,
    /// Entries removed so far.
    removed: usize,
    /// What could not be removed, and why; `failed` counts them all.
    reasons: Vec<String>,
    failed: usize,
    /// Asked for, and no answer came: these may be gone.
    unsure: usize,
}

impl Walk<'_> {
    fn note(&mut self, at: &str, why: &str) {
        self.failed += 1;
        if self.reasons.len() < 3 {
            self.reasons.push(format!("{at}: {why}"));
        }
    }

    /// `e` about one entry: noted, unless nothing more can be done.
    fn refused(&mut self, at: &str, e: SftpError) -> Result<bool, Stop> {
        match e {
            SftpError::NoSuchFile
            | SftpError::Denied
            | SftpError::Failure { .. }
            | SftpError::Unsupported => {
                self.note(at, &e.message());
                Ok(false)
            }
            e => {
                self.unsure += usize::from(matches!(e, SftpError::Unsure(_)));
                Err(Stop(e))
            }
        }
    }

    fn go_on(&self) -> Result<(), Stop> {
        match self.cancel.load(Ordering::SeqCst) {
            true => Err(Stop(SftpError::Cancelled)),
            false => Ok(()),
        }
    }

    /// Remove all of `items` (files, or links on Unix), several at a time.
    fn files(
        &mut self,
        items: &[(Vec<u8>, String)],
        kept: &mut HashSet<Vec<u8>>,
    ) -> Result<(), Stop> {
        for some in items.chunks(AHEAD) {
            self.go_on()?;
            let never = AtomicBool::new(false);
            let mut sent = Vec::new();
            for (at, name) in some {
                let path = wire(at, self.windows);
                let pending = self.sftp.send(Request::Remove { path: &path }, &never);
                sent.push((at, name, pending));
            }
            let mut stop = None;
            for (at, name, pending) in sent {
                match pending.and_then(|p| p.wait_after(CMD_TIMEOUT, self.cancel, GRACE)) {
                    Ok(_) => self.removed += 1,
                    Err(SftpError::NoSuchFile) => {}
                    Err(e) => {
                        kept.insert(at.clone());
                        if let Err(e) = self.refused(name, e) {
                            stop.get_or_insert(e);
                        }
                    }
                }
            }
            if let Some(stop) = stop {
                return Err(stop);
            }
        }
        Ok(())
    }

    /// One link or junction, or one file; `true` when it is gone.
    fn alone(&mut self, at: &[u8], name: &str, what: &What) -> Result<bool, Stop> {
        self.go_on()?;
        let never = AtomicBool::new(false);
        let path = wire(at, self.windows);
        let send = |request| {
            self.sftp
                .send(request, &never)
                .and_then(|p| p.wait_after(CMD_TIMEOUT, self.cancel, GRACE))
                .map(|_| ())
        };
        let done = match what {
            What::Junction => send(Request::Rmdir { path: &path }),
            What::Link if self.windows => match send(Request::Remove { path: &path }) {
                // Windows removes a link to a folder as a folder
                Err(e @ (SftpError::Denied | SftpError::Failure { .. })) => {
                    send(Request::Rmdir { path: &path }).map_err(|_| e)
                }
                done => done,
            },
            _ => send(Request::Remove { path: &path }),
        };
        match done {
            Ok(()) => {
                self.removed += 1;
                Ok(true)
            }
            Err(SftpError::NoSuchFile) => Ok(true),
            Err(e) => self.refused(name, e),
        }
    }

    /// What stands at `at`, and all below it; `true` when it is gone.
    fn entry(&mut self, at: &[u8], name: &str, depth: usize) -> Result<bool, Stop> {
        self.go_on()?;
        // looked at right before it is entered
        let found = match what(self.sftp, at, self.windows) {
            Ok(found) => found,
            Err(e) => return self.refused(name, e),
        };
        match found {
            What::Missing => Ok(true),
            What::Folder(a) => self.folder(at, name, &a, depth),
            other => self.alone(at, name, &other),
        }
    }

    fn folder(&mut self, at: &[u8], name: &str, a: &Attrs, depth: usize) -> Result<bool, Stop> {
        let refusal = if depth > DEPTH {
            Some(crate::i18n::t("폴더가 너무 깊음", "folders too deep").into())
        } else if self.windows && split(at).is_some_and(|(_, n)| short_name(n)) {
            Some(unsure_way())
        } else if !self.windows && open_to_all(a.mode) {
            Some(swap_refused())
        } else {
            None
        };
        if let Some(why) = refusal {
            self.note(name, &why);
            return Ok(false);
        }
        #[cfg(test)]
        let cap = CAP_OF_TEST.get().unwrap_or(CAP);
        #[cfg(not(test))]
        let cap = CAP;
        let mut kept = HashSet::new();
        loop {
            let path = wire(at, self.windows);
            let (entries, cut) = match self.sftp.read_dir_told(&path, cap, self.cancel) {
                Ok(listed) => listed,
                Err(e) => return self.refused(name, e),
            };
            let before = self.removed;
            let mut files = Vec::new();
            for e in entries {
                let below = child(at, &e.name);
                if kept.contains(&below) {
                    continue;
                }
                let told = format!("{name}/{}", shown(&e.name));
                // never a name that would be read as another
                let odd = e.name.contains(&b'/')
                    || matches!(e.name.as_slice(), b"" | b"." | b"..")
                    || (self.windows && !windows_can_hold(&e.name));
                if odd {
                    self.note(
                        &told,
                        crate::i18n::t("지울 수 없는 이름", "cannot use this name"),
                    );
                    kept.insert(below);
                    continue;
                }
                let k = kind(&e.attrs);
                if k == FILE || (k == LINK && !self.windows) {
                    files.push((below, told));
                } else if !self.entry(&below, &told, depth + 1)? {
                    kept.insert(below);
                }
            }
            self.files(&files, &mut kept)?;
            if cut.is_none() {
                break;
            }
            if self.removed == before {
                let why = crate::i18n::t("목록을 다 읽지 못함", "could not list it all");
                self.note(name, why);
                return Ok(false);
            }
        }
        if !kept.is_empty() {
            return Ok(false);
        }
        self.go_on()?;
        match self.sftp.rmdir(&wire(at, self.windows), self.cancel) {
            Ok(()) => {
                self.removed += 1;
                Ok(true)
            }
            Err(e) => self.refused(name, e),
        }
    }
}

/// Delete `names` in `cwd` for good, on a connection of its own.
pub fn delete(
    s: &RemoteSession,
    cwd: &Path,
    names: &[OsString],
    cancel: &AtomicBool,
) -> Result<(), String> {
    delete_telling(s, cwd, names, cancel, &Default::default())
}

/// What became of one name of a delete.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    Gone,
    /// Some of it may be gone.
    Partly,
    Left,
}

/// [`delete`], telling in `ends` what became of each name, in order, as it
/// goes; a name it did not get to is not told.
pub fn delete_telling(
    s: &RemoteSession,
    cwd: &Path,
    names: &[OsString],
    cancel: &AtomicBool,
    ends: &std::sync::Mutex<Vec<End>>,
) -> Result<(), String> {
    let (base, names) = crate::remote_ops::delete_args(cwd, names)?;
    let conn = s.open_sftp_for_job().map_err(|e| s.sftp_why(&e))?;
    let windows = s.sftp_windows();
    let total = names.len();
    // `inside`: entries that went out of folders that are still there
    let stopped_at = |gone: usize, inside: usize, unsure: usize| {
        let told = crate::tr!(
            "삭제를 취소함: {total}개 중 {gone}개 지움",
            "Delete cancelled: {gone} of {total} deleted"
        );
        let told = match inside {
            0 => told,
            _ => crate::tr!(
                "{told} (폴더 안에서는 {inside}개 지움)",
                "{told} ({inside} inside folders)"
            ),
        };
        match unsure {
            0 => told,
            _ => crate::tr!(
                "{told} · 답이 오지 않은 {unsure}개는 지워졌을 수 있음",
                "{told} · {unsure} without an answer may be gone, too"
            ),
        }
    };
    check(s, &conn, &base, &names, cancel).map_err(|why| match cancel.load(Ordering::SeqCst) {
        true => stopped_at(0, 0, 0),
        false => why,
    })?;
    let mut walk = Walk {
        sftp: &conn,
        windows,
        cancel,
        removed: 0,
        reasons: Vec::new(),
        failed: 0,
        unsure: 0,
    };
    let (mut gone, mut inside) = (0, 0);
    let mut stopped = None;
    for name in &names {
        let (before, unsure) = (walk.removed, walk.unsure);
        let result = walk.entry(&child(&base, name), &shown(name), 0);
        let end = match result {
            Ok(true) => End::Gone,
            _ if walk.removed > before || walk.unsure > unsure => End::Partly,
            _ => End::Left,
        };
        if let Ok(mut ends) = ends.lock() {
            ends.push(end);
        }
        match result {
            Ok(true) => gone += 1,
            Ok(false) => inside += walk.removed - before,
            Err(Stop(e)) => {
                inside += walk.removed - before;
                stopped = Some(e);
                break;
            }
        }
    }
    if cancel.load(Ordering::SeqCst) && stopped.is_some() {
        return Err(stopped_at(gone, inside, walk.unsure));
    }
    if let Some(e) = &stopped {
        walk.reasons.insert(0, s.sftp_why(e));
    }
    if walk.reasons.is_empty() {
        return Ok(());
    }
    let mut why = walk.reasons.join("; ");
    let more = walk.failed.saturating_sub(3);
    if more > 0 {
        why.push_str(&crate::tr!(" 외 {more}건", " and {more} more"));
    }
    let more = match inside {
        0 => String::new(),
        _ => crate::tr!(
            " (폴더 안에서는 {inside}개 더)",
            " (and {inside} inside folders)"
        ),
    };
    Err(match (gone + inside, &stopped) {
        (0, _) => why,
        (_, None) => crate::tr!(
            "{total}개 중 {gone}개만 지움{more}: {why}",
            "Only {gone} of {total} deleted{more}: {why}"
        ),
        // (the last ones asked for may have gone, too)
        (_, Some(_)) => crate::tr!(
            "{total}개 중 적어도 {gone}개{more} 지운 뒤 멈춤: {why}",
            "Stopped after deleting at least {gone} of {total}{more}: {why}"
        ),
    })
}

// ---- saving an edit

/// Size and time of the file `path`, as the server says them.
pub(crate) fn facts(s: &RemoteSession, path: &Path) -> Result<(u64, u32), String> {
    let at = wire(&raw(path), s.sftp_windows());
    on_panel(s, |sftp| {
        let a = sftp.stat(&at, &AtomicBool::new(false))?;
        Ok((a.size.unwrap_or(0), a.times.map_or(0, |(_, m)| m)))
    })
}

fn hash(file: &mut fs::File) -> std::io::Result<String> {
    file.rewind()?;
    let mut sha = Sha256::new();
    let mut buf = vec![0; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            return Ok(sha.finalize_hex());
        }
        sha.update(&buf[..n]);
    }
}

fn here(e: std::io::Error) -> String {
    crate::tr!("임시 파일: {e}", "temp file: {e}")
}

/// What an edit remembers of the file: size, time and the hash of `local`,
/// the bytes as they were read.
pub(crate) fn stamp((size, mtime): (u64, u32), local: &Path) -> Result<Vec<u8>, String> {
    let sum = fs::File::open(local)
        .and_then(|mut f| hash(&mut f))
        .map_err(here)?;
    Ok(format!("{size} {mtime} {sum}").into_bytes())
}

fn changed() -> String {
    crate::i18n::t(
        "편집하는 동안 원격 파일이 바뀌어 교체하지 않음",
        "Not replaced: the remote file changed during editing",
    )
    .into()
}

/// The file `at` leads to, links followed.
fn real_file(sftp: &Sftp, at: &[u8], windows: bool) -> Result<Vec<u8>, Why> {
    let never = AtomicBool::new(false);
    let lost = || {
        Why::Text(
            crate::i18n::t(
                "저장할 파일을 확실히 알 수 없어 저장하지 않음",
                "Not saved: cannot tell which file this leads to",
            )
            .into(),
        )
    };
    let mut at = at.to_vec();
    if !windows {
        at = sftp.realpath(&at, &never)?;
    }
    for _ in 0..HOPS {
        let a = sftp.lstat(&wire(&at, windows), &never)?;
        match kind(&a) {
            FILE => return Ok(at),
            LINK if windows => {
                let mut to = sftp.readlink(&wire(&at, true), &never)?;
                to.iter_mut()
                    .filter(|b| **b == b'\\')
                    .for_each(|b| *b = b'/');
                at = match to.as_slice() {
                    [_, b':', ..] => [&b"/"[..], &to].concat(),
                    [b'/', ..] => to,
                    _ => child(split(&at).ok_or_else(lost)?.0, &to),
                };
            }
            _ => return Err(lost()),
        }
    }
    Err(lost())
}

/// The bytes of `from` into the open file `to`, from its start.
fn send(sftp: &Sftp, from: &mut fs::File, to: &Handle) -> Result<u64, Why> {
    let never = AtomicBool::new(false);
    let local = |e| Why::Text(here(e));
    from.rewind().map_err(local)?;
    let mut buf = vec![0; sftp.max_write()];
    let (mut at, mut sent) = (0, std::collections::VecDeque::new());
    let mut failed = None;
    loop {
        let n = from.read(&mut buf).map_err(local)?;
        if n > 0 && failed.is_none() {
            let request = Request::Write {
                handle: to.bytes(),
                offset: at,
                data: &buf[..n],
            };
            sent.push_back(sftp.send(request, &never)?);
            at += n as u64;
        }
        // every answer is waited for: none is left to write later
        while sent.len() > if n > 0 && failed.is_none() { AHEAD } else { 0 } {
            if let Some(p) = sent.pop_front()
                && let Err(e) = p.wait(CMD_TIMEOUT, &never)
            {
                failed.get_or_insert(e);
            }
        }
        if n == 0 || failed.is_some() && sent.is_empty() {
            break;
        }
    }
    match failed {
        Some(e) => Err(e.into()),
        None => Ok(at),
    }
}

/// The file behind `handle` has `size` bytes, those of `want`.
fn verify(sftp: &Sftp, handle: &Handle, want: &mut fs::File, size: u64) -> Result<(), Why> {
    let never = AtomicBool::new(false);
    let differs = || Why::Text(crate::i18n::t("쓴 내용이 다름", "what was written differs").into());
    if sftp.fstat(handle, &never)?.size != Some(size) {
        return Err(differs());
    }
    want.rewind().map_err(|e| Why::Text(here(e)))?;
    let mut at = 0;
    while at < size {
        let got = sftp.read(handle, at, sftp.max_read() as u32, &never)?;
        let mut same = vec![0; got.len()];
        if got.is_empty() || want.read_exact(&mut same).is_err() || same != got {
            return Err(differs());
        }
        at += got.len() as u64;
    }
    Ok(())
}

/// Cut to `size`, on disk, and read back as `want`.
fn settle(sftp: &Sftp, handle: &Handle, want: &mut fs::File, size: u64) -> Result<(), Why> {
    let never = AtomicBool::new(false);
    let attrs = Attrs {
        size: Some(size),
        ..Attrs::default()
    };
    sftp.fsetstat(handle, &attrs, &never)?;
    if sftp.has(FSYNC) {
        sftp.fsync(handle, &never)?;
    }
    verify(sftp, handle, want, size)
}

fn said(why: Why) -> String {
    match why {
        Why::Sftp(e) => e.message(),
        Why::Text(t) => t,
    }
}

/// What there is to say about a save beside its result.
struct Note {
    id: u64,
    /// [`RemoteSession::id`].
    session: u64,
    remote: PathBuf,
    /// Where both contents are while the file itself is being written; else
    /// what could not be cleaned up after a good save.
    half: bool,
    text: String,
}

static NOTES: Mutex<Vec<Note>> = Mutex::new(Vec::new());

fn notes() -> std::sync::MutexGuard<'static, Vec<Note>> {
    NOTES.lock().unwrap_or_else(PoisonError::into_inner)
}

fn add_note(s: &RemoteSession, remote: &Path, half: bool, text: String) -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    notes().push(Note {
        id,
        session: s.id,
        remote: remote.to_path_buf(),
        half,
        text,
    });
    id
}

impl Note {
    fn is(&self, s: &RemoteSession, remote: &Path, half: bool) -> bool {
        self.half == half && self.session == s.id && self.remote == remote
    }
}

/// Takes its note away when the write is over, however it ends.
struct HalfWritten(u64);

impl Drop for HalfWritten {
    fn drop(&mut self) {
        notes().retain(|n| n.id != self.0);
    }
}

fn half_written_until_dropped(s: &RemoteSession, remote: &Path, text: String) -> HalfWritten {
    HalfWritten(add_note(s, remote, true, text))
}

fn leave_note(s: &RemoteSession, remote: &Path, text: String) {
    add_note(s, remote, false, text);
}

/// Where both contents are of each save that is writing into `remote` now.
pub(crate) fn half_written(s: &RemoteSession, remote: &Path) -> Vec<String> {
    let notes = notes();
    let of_it = notes.iter().filter(|n| n.is(s, remote, true));
    of_it.map(|n| n.text.clone()).collect()
}

/// What a good save of `remote` left behind, told once.
pub(crate) fn take_left(s: &RemoteSession, remote: &Path) -> Option<String> {
    let mut notes = notes();
    let at = notes.iter().position(|n| n.is(s, remote, false))?;
    Some(notes.remove(at).text)
}

/// Write `local` into the file `remote` itself, so that it stays the same
/// file (hard links, access rules, owner): only after the new content is
/// whole beside it, and only when the file still reads as `expect` says.
pub fn upload(s: &RemoteSession, local: &Path, remote: &Path, expect: &[u8]) -> Result<(), String> {
    upload_in(s, local, remote, expect, &std::env::temp_dir())
}

/// [`upload`] with the old content in a new folder of `temp` meanwhile.
fn upload_in(
    s: &RemoteSession,
    local: &Path,
    remote: &Path,
    expect: &[u8],
    temp: &Path,
) -> Result<(), String> {
    let windows = s.sftp_windows();
    let conn = s.open_sftp_for_job().map_err(|e| s.sftp_why(&e))?;
    let sftp = &conn;
    let never = AtomicBool::new(false);
    let why = |e: SftpError| s.sftp_why(&e);
    let mut new = fs::File::open(local).map_err(here)?;
    let size = new.metadata().map_err(here)?.len();

    let real = real_file(sftp, &raw(remote), windows).map_err(|w| match w {
        Why::Sftp(SftpError::NoSuchFile) => changed(),
        w => said(w),
    })?;
    let Some((dir, _)) = split(&real) else {
        return Err(changed());
    };
    if !windows && open_to_all(sftp.stat(dir, &never).map_err(why)?.mode) {
        return Err(crate::tr!(
            "다른 사용자가 쓸 수 있는 디렉터리라 저장하지 않음 (sticky 아님)",
            "Not saved: a directory other users can write to (not sticky)"
        ));
    }

    // the content as it is now, kept until the new one is in place
    let kept = crate::temp_copy::folder(crate::temp_copy::ORIGINAL, temp).map_err(here)?;
    let kept_at = kept.path().join("original");
    let mut old = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&kept_at)
        .map_err(here)?;
    let at = wire(&real, windows);
    let flags = OpenFlags {
        read: true,
        write: true,
        ..OpenFlags::default()
    };
    let target = sftp.open(&at, flags, None, &never).map_err(|e| {
        let e = why(e);
        crate::tr!(
            "원격 파일에 쓸 수 없음 (아무것도 바꾸지 않음): {e}",
            "Cannot write the remote file (nothing was changed): {e}"
        )
    })?;
    // (its size and time from before it is read: what changes later shows)
    let as_read = sftp.fstat(&target, &never).map_err(why)?;
    let size_read = as_read.size.filter(|_| kind(&as_read) == FILE);
    let reading = Reading::of(sftp, target, as_read.size);
    let old_size = reading
        .copy(size_read.ok_or_else(changed)?, &mut old, &never)
        .map_err(|e| e.message(s))?;
    let target = reading.into_handle().ok_or_else(changed)?;
    let sum = hash(&mut old).map_err(here)?;
    if expect.rsplit(|&b| b == b' ').next() != Some(sum.as_bytes()) {
        return Err(changed());
    }

    let random = std::collections::hash_map::RandomState::new()
        .build_hasher()
        .finish();
    let part = child(dir, format!(".hdir-edit-{random:016x}").as_bytes());
    let w_part = wire(&part, windows);
    let flags = OpenFlags {
        create: true,
        excl: true,
        ..flags
    };
    let beside = sftp
        .open(&w_part, flags, Some(0o600), &never)
        .map_err(why)?;
    let whole = send(sftp, &mut new, &beside).and_then(|_| {
        if sftp.has(FSYNC) {
            sftp.fsync(&beside, &never)?;
        }
        if sftp.fstat(&beside, &never)?.size != Some(size) {
            let why = crate::i18n::t("올린 크기가 다름", "the size differs");
            return Err(Why::Text(why.into()));
        }
        // the upload may have taken long: is the file still what was read?
        let now = sftp.fstat(&target, &never)?;
        Ok(now.size == Some(old_size) && now.size == as_read.size && now.times == as_read.times)
    });
    if let Ok(false) = whole {
        let _ = sftp.close(beside, &never);
        let _ = sftp.remove(&w_part, &never);
        return Err(changed());
    }
    if let Err(e) = whole {
        let e = said(e);
        // Windows removes no open file
        let _ = sftp.close(beside, &never);
        let left = match sftp.remove(&w_part, &never) {
            Ok(()) => String::new(),
            Err(_) => format!(" ({})", shown(&part)),
        };
        return Err(crate::tr!(
            "업로드 실패, 원본은 그대로: {e}{left}",
            "Upload failed, the original is untouched: {e}{left}"
        ));
    }

    let (part_at, old_at) = (shown(&part), kept_at.display().to_string());
    let writing = half_written_until_dropped(
        s,
        remote,
        crate::tr!(
            "원격 파일은 덜 쓴 상태일 수 있음 · 새 내용: 서버의 {part_at} · 원래 내용의 사본: {old_at}",
            "The remote file may be half written · the new content: {part_at} on the server · copy of the old content: {old_at}"
        ),
    );
    let written = (|| {
        let copied = sftp.has(COPY_DATA) && size > 0 && {
            let request = Request::CopyData {
                from: beside.bytes(),
                from_offset: 0,
                len: size,
                to: target.bytes(),
                to_offset: 0,
            };
            let done = sftp.send(request, &never);
            done.and_then(|p| p.wait(COPY_LIMIT, &never)).is_ok()
        };
        // (a server that cannot do it after all gets it once more)
        if !copied {
            send(sftp, &mut new, &target)?;
        }
        settle(sftp, &target, &mut new, size)
    })();
    let done = match written {
        Ok(()) => Ok(()),
        Err(e) => {
            let e = said(e);
            let restored = send(sftp, &mut old, &target)
                .and_then(|_| settle(sftp, &target, &mut old, old_size));
            if restored.is_err() {
                // both are kept: the new content there, the old one here
                let _ = kept.keep();
                return Err(crate::tr!(
                    "원격 파일 쓰기와 복원 실패, 새 내용은 서버의 {part_at}에 남음 (원본 사본: {old_at}, {e})",
                    "Remote write and restore failed, the new content is left in {part_at} on the server (copy of the original: {old_at}, {e})"
                ));
            }
            Err(crate::tr!(
                "원격 파일 쓰기 실패, 원본을 복원함: {e}",
                "Remote write failed, original restored: {e}"
            ))
        }
    };
    let _ = sftp.close(beside, &never);
    let left = sftp.remove(&w_part, &never).err().map(|_| {
        crate::tr!(
            "서버에 임시 파일이 남음: {part_at}",
            "a temporary file is left on the server: {part_at}"
        )
    });
    let _ = sftp.close(target, &never);
    drop(writing);
    match (done, left) {
        (Ok(()), left) => {
            // what is written into a removed file is lost with it
            if matches!(look(sftp, &real, windows), Ok(None)) {
                let left = left.map_or(String::new(), |l| format!(" · {l}"));
                return Err(crate::tr!(
                    "저장하는 동안 원격 파일이 지워지거나 이름이 바뀜 (이름만 바뀌었으면 새 내용은 그 파일에 있음){left}",
                    "The remote file was removed or renamed while it was saved (when renamed, the new content is in it){left}"
                ));
            }
            if let Some(left) = left {
                leave_note(s, remote, left);
            }
            Ok(())
        }
        (Err(e), Some(left)) => Err(format!("{e} · {left}")),
        (done, None) => done,
    }
}

#[cfg(test)]
thread_local! {
    /// The most entries one listing of a delete takes, of a test.
    pub(crate) static CAP_OF_TEST: std::cell::Cell<Option<usize>> =
        const { std::cell::Cell::new(None) };
}

#[cfg(test)]
mod tests;
