//! The ssh config on disk (HDIR-307): find a host in it and its included
//! files, change one of them safely, and ask `ssh -G` whether it still reads.
//! Everything here blocks; call it on a worker.
//!
//! A write backs the file up, then replaces it with a temporary file of the
//! same folder. A file that changed since it was read is left alone.
//!
//! Backups: `config.hdir-bak` is the file as it was before hdir first wrote
//! it, and is never written again; `config.hdir-bak.1` is the file before the
//! last change. An included file has `.<name>.hdir-bak` and
//! `.<name>.hdir-bak.1`, which no `Include *` picks up.

use std::ffi::OsString;
use std::fs;
use std::io::{self, Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::{Duration, Instant, SystemTime};

use crate::ssh_edit::{self, Block, Fields};

/// What running the check gave.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ran {
    Said(String),
    Failed(String),
    /// There is no ssh here.
    Missing,
    TimedOut,
}

/// Runs an argv; tests inject fakes.
pub type Runner = Arc<dyn Fn(&[OsString]) -> Ran + Send + Sync>;

/// Which file it is, whose, and who may read it: of the open file, for
/// another one may have the name a moment later.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FileId {
    #[cfg(unix)]
    file: (u64, u64),
    #[cfg(unix)]
    owner: (u32, u32),
    #[cfg(unix)]
    mode: u32,
}

impl FileId {
    #[cfg(unix)]
    fn of(m: &fs::Metadata) -> FileId {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        FileId {
            file: (m.dev(), m.ino()),
            owner: (m.uid(), m.gid()),
            mode: m.permissions().mode() & 0o7777,
        }
    }

    #[cfg(not(unix))]
    fn of(_: &fs::Metadata) -> FileId {
        FileId {}
    }
}

/// A file as it was read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    /// As named.
    pub path: PathBuf,
    /// Where the links of `path` lead: the file that is written.
    pub real: PathBuf,
    /// `None`: there is no such file.
    pub bytes: Option<Vec<u8>>,
    /// The file the bytes are of.
    file: Option<FileId>,
    /// Who reads and writes it.
    pub euid: u32,
}

/// Where ssh reads a host first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Located {
    pub file: PathBuf,
    pub block: Block,
    /// The file is included for some hosts only.
    pub conditional: bool,
    /// The file as it was read.
    pub bytes: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Op {
    Add(Fields),
    Edit {
        name: String,
        new: Fields,
        file: PathBuf,
        /// The file as the form read it.
        seen: Vec<u8>,
    },
    Delete {
        name: String,
        file: PathBuf,
        seen: Vec<u8>,
    },
}

/// OpenSSH's own limit is 16; hdir's list reads 8.
const MAX_DEPTH: usize = 8;

fn changed() -> String {
    crate::i18n::t(
        "다른 프로그램이 그사이 파일을 바꿔서 쓰지 않음",
        "Not written: another program changed the file meanwhile",
    )
    .into()
}

fn failed(path: &Path, e: impl std::fmt::Display) -> String {
    let p = path.display();
    crate::tr!("{p}: {e}", "{p}: {e}")
}

/// Where `path` leads for the user `euid`, the one check of every read and
/// write: root does not follow another user's link
/// ([`crate::config::real_config_path`]). What is returned is what is opened.
fn real_of(path: &Path, euid: u32) -> Result<PathBuf, String> {
    #[cfg(unix)]
    return crate::config::real_path_as(path, euid);
    #[cfg(not(unix))]
    {
        let _ = euid;
        crate::config::real_config_path(path)
    }
}

/// The content of the file ([`look`]).
pub(crate) fn contents(path: &Path) -> io::Result<Option<Vec<u8>>> {
    Ok(look(path)?.map(|(bytes, _)| bytes))
}

/// The content of the file, `None` when there is none. On Windows a file
/// being replaced (`ReplaceFileW`, ours or an editor's) is for a moment
/// missing or in use: it is read again, and never taken for no file.
fn look(path: &Path) -> io::Result<Option<(Vec<u8>, FileId)>> {
    // (elsewhere a rename leaves no gap)
    if !cfg!(windows) {
        return match contents_once(path, &mut false) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            other => other.map(Some),
        };
    }
    steadily(
        &mut |seen| contents_once(path, seen),
        &|| replacing(path),
        &|| std::thread::sleep(Duration::from_millis(30)),
    )
}

/// `seen` is set when the file was found to be there.
fn contents_once(path: &Path, seen: &mut bool) -> io::Result<(Vec<u8>, FileId)> {
    let meta = fs::metadata(path)?;
    *seen = true;
    // (a pipe would be waited for)
    if !meta.is_file() {
        return Err(io::Error::other("not a file"));
    }
    let mut open = fs::File::options();
    open.read(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut open, libc::O_NONBLOCK);
    let mut file = open.open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::other("not a file"));
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok((bytes, FileId::of(&meta)))
}

/// Read a file that another program may be replacing just now: `None` when
/// there is no file, `ResourceBusy` when it stayed out of reach.
fn steadily<T>(
    read: &mut dyn FnMut(&mut bool) -> io::Result<T>,
    replacing: &dyn Fn() -> bool,
    pause: &dyn Fn(),
) -> io::Result<Option<T>> {
    // Windows codes
    const NOT_FOUND: i32 = 2;
    const DENIED: i32 = 5;
    const IN_USE: i32 = 32;
    const TRIES: u32 = 5;
    let mut seen = false;
    let mut tries = 0;
    loop {
        let why = match read(&mut seen) {
            Ok(got) => return Ok(Some(got)),
            Err(why) => why,
        };
        match why.raw_os_error() {
            // (in use or not to be opened: it is there)
            Some(DENIED | IN_USE) => seen = true,
            Some(NOT_FOUND) if seen || replacing() => {}
            _ if why.kind() == io::ErrorKind::NotFound || why.raw_os_error() == Some(NOT_FOUND) => {
                return Ok(None);
            }
            _ => return Err(why),
        }
        tries += 1;
        if tries == TRIES {
            let what = crate::i18n::t(
                "파일을 바꾸는 중: 다시 시도하세요",
                "the file is being replaced; try again",
            );
            return Err(io::Error::new(
                io::ErrorKind::ResourceBusy,
                format!("{what} ({why})"),
            ));
        }
        pause();
    }
}

/// What the name of the file that a replace of `target` moves aside starts
/// with; six letters or digits follow.
fn aside_prefix(target: &std::ffi::OsStr) -> OsString {
    let mut prefix = OsString::from(".hdir-old-");
    prefix.push(target);
    prefix.push("-");
    prefix
}

/// Whether a replace of `path` is under way: its old file is moved aside
/// (`ReplaceFileW` has `path` missing only while that one is there). New
/// content waiting to go in is no sign: it may be our own.
pub(crate) fn replacing(path: &Path) -> bool {
    let (Some(Ok(entries)), Some(name)) = (path.parent().map(fs::read_dir), path.file_name())
    else {
        return false;
    };
    let prefix = aside_prefix(name);
    let prefix = prefix.as_encoded_bytes();
    entries.flatten().any(|entry| {
        let entry = entry.file_name();
        let tail = entry.as_encoded_bytes().strip_prefix(prefix);
        tail.is_some_and(|t| t.len() == 6 && t.iter().all(u8::is_ascii_alphanumeric))
    })
}

/// Whether the job may still write: it is given up once it takes too long,
/// and a thread that comes back after that must not touch the file.
#[derive(Debug, Default)]
pub struct Gate(AtomicU8);

const OPEN: u8 = 0;
const WRITING: u8 = 1;
const GIVEN_UP: u8 = 2;

impl Gate {
    fn turn(&self, to: u8) -> bool {
        let set = self
            .0
            .compare_exchange(OPEN, to, Ordering::SeqCst, Ordering::SeqCst);
        set.is_ok() || set == Err(to)
    }

    /// Right before writing: `false` when the job was given up.
    pub fn begin_write(&self) -> bool {
        self.turn(WRITING)
    }

    /// Give the job up: `false` when it is writing already.
    pub fn cancel(&self) -> bool {
        self.turn(GIVEN_UP)
    }

    pub fn writing(&self) -> bool {
        self.0.load(Ordering::SeqCst) == WRITING
    }

    fn given_up(&self) -> bool {
        self.0.load(Ordering::SeqCst) == GIVEN_UP
    }
}

fn gave_up() -> String {
    crate::i18n::t(
        "너무 오래 걸려 그만둠: 쓰지 않음",
        "Given up, it took too long: not written",
    )
    .into()
}

fn read_as(path: &Path, euid: u32) -> Result<Snapshot, String> {
    let real = real_of(path, euid)?;
    let (bytes, file) = look(&real).map_err(|e| failed(path, e))?.unzip();
    Ok(Snapshot {
        path: path.to_path_buf(),
        bytes,
        file,
        real,
        euid,
    })
}

#[cfg(test)]
fn read(path: &Path) -> Result<Snapshot, String> {
    read_as(path, euid())
}

/// The user hdir runs as (not asked on Windows: 1, not root).
pub fn euid() -> u32 {
    #[cfg(unix)]
    // SAFETY: geteuid has no preconditions and cannot fail.
    return unsafe { libc::geteuid() };
    #[cfg(not(unix))]
    1
}

/// The name [`check_copy`] gives: this and six letters or digits.
const CHECK_PREFIX: &str = ".hdir-check-";

/// Take away the copies in `dir` that a killed hdir left: only files (no
/// links) with the name of one, of the user `me`, older than an hour.
fn sweep_checks(dir: &Path, me: u32, now: SystemTime) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let tail = name.to_str().and_then(|n| n.strip_prefix(CHECK_PREFIX));
        if !tail.is_some_and(|t| t.len() == 6 && t.bytes().all(|b| b.is_ascii_alphanumeric())) {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(entry.path()) else {
            continue;
        };
        #[cfg(unix)]
        let ours = std::os::unix::fs::MetadataExt::uid(&meta) == me;
        #[cfg(not(unix))]
        let ours = {
            let _ = me;
            true
        };
        let age = meta
            .modified()
            .ok()
            .and_then(|t| now.duration_since(t).ok());
        if ours && meta.is_file() && age.is_some_and(|a| a > Duration::from_secs(60 * 60)) {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// The folder of the file, private if it is made here.
fn make_folder(path: &Path) -> io::Result<()> {
    let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) else {
        return Ok(());
    };
    crate::platform::make_dirs(dir, true)
}

/// A temporary file beside `target` holding `bytes`, on the disk. It takes
/// the owner of `like`, and its mode unless `private`: for its owner only.
fn prepared(
    target: &Path,
    bytes: &[u8],
    like: Option<&FileId>,
    private: bool,
) -> io::Result<tempfile::NamedTempFile> {
    let dir = target.parent().filter(|d| !d.as_os_str().is_empty());
    let dir = dir.unwrap_or(Path::new("."));
    let heir = crate::platform::Heir::of(dir);
    let mut tmp = tempfile::Builder::new().prefix(".hdir-").tempfile_in(dir)?;
    tmp.write_all(bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::{PermissionsExt, fchown};
        let file = tmp.as_file();
        let mut mode = 0o600;
        if let Some(old) = like {
            if old.owner != FileId::of(&file.metadata()?).owner {
                // fails rather than change the owner
                fchown(file, Some(old.owner.0), Some(old.owner.1))?;
            }
            if !private {
                mode = old.mode;
            }
        } else {
            heir.give(file);
        }
        file.set_permissions(fs::Permissions::from_mode(mode))?;
    }
    #[cfg(not(unix))]
    let _ = (like, private, heir);
    tmp.as_file().sync_all()?;
    Ok(tmp)
}

/// Move the temporary file onto `target`.
#[cfg(not(windows))]
fn put(tmp: tempfile::NamedTempFile, target: &Path) -> io::Result<()> {
    tmp.persist(target).map_err(|e| e.error)?;
    #[cfg(unix)]
    if let Some(dir) = target.parent() {
        let _ = fs::File::open(dir).and_then(|d| d.sync_all());
    }
    Ok(())
}

/// Windows: `ReplaceFileW` keeps the access list of the file that was there
/// (OpenSSH refuses a config others may write). It is given a name for the
/// old file, so that no failure leaves neither.
#[cfg(windows)]
fn put(tmp: tempfile::NamedTempFile, target: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::ReplaceFileW;
    if !target.exists() {
        return tmp.persist(target).map(drop).map_err(|e| e.error);
    }
    let dir = target.parent().unwrap_or(Path::new("."));
    // a free name; the file made to find it is removed at once
    let old = tempfile::Builder::new()
        .prefix(&aside_prefix(target.file_name().unwrap_or_default()))
        .tempfile_in(dir)?
        .into_temp_path()
        .to_path_buf();
    // closed (or it cannot be moved), no longer FILE_ATTRIBUTE_TEMPORARY,
    // and not deleted when dropped: it may be all there is
    let new = tmp.into_temp_path().keep().map_err(|e| e.error)?;
    let wide = |p: &Path| -> Vec<u16> { p.as_os_str().encode_wide().chain([0]).collect() };
    let (to, from, aside) = (wide(target), wide(&new), wide(&old));
    // SAFETY: all are NUL terminated and outlive the call; the rest is unused
    let done = unsafe {
        ReplaceFileW(
            to.as_ptr(),
            from.as_ptr(),
            aside.as_ptr(),
            0,
            std::ptr::null(),
            std::ptr::null(),
        )
    };
    if done == 0 {
        let code = io::Error::last_os_error().raw_os_error().unwrap_or(0);
        return after_failed_replace(code as u32, target, &new, &old);
    }
    let _ = fs::remove_file(&old);
    Ok(())
}

#[cfg(any(windows, test))]
const UNABLE_TO_MOVE: u32 = 1176;
#[cfg(any(windows, test))]
const UNABLE_TO_MOVE_2: u32 = 1177;

/// `ReplaceFileW` failed with `code`: see that `target` is there, going by
/// what is on the disk. `new` holds the new content, `old` is the name the old
/// file was to take. `Ok`: the new content is in place after all.
#[cfg(any(windows, test))]
fn after_failed_replace(code: u32, target: &Path, new: &Path, old: &Path) -> io::Result<()> {
    let what = match code {
        // both files still have their own names
        UNABLE_TO_MOVE => "ReplaceFileW 1176 (ERROR_UNABLE_TO_MOVE_REPLACEMENT)".to_string(),
        // the old file has the name of `old`
        UNABLE_TO_MOVE_2 => "ReplaceFileW 1177 (ERROR_UNABLE_TO_MOVE_REPLACEMENT_2)".to_string(),
        code => format!("ReplaceFileW {code}"),
    };
    if target.exists() || (old.exists() && fs::rename(old, target).is_ok()) {
        let _ = fs::remove_file(new);
        return Err(io::Error::other(what));
    }
    if !old.exists() && fs::rename(new, target).is_ok() {
        return Ok(());
    }
    let (old_at, new_at) = (old.display(), new.display());
    Err(io::Error::other(crate::tr!(
        "{what}: 설정 파일이 없음. 이전 내용: {old_at}, 새 내용: {new_at}",
        "{what}: the config is not there. Old content: {old_at}, new content: {new_at}"
    )))
}

/// Write `new` over the file of `snap`, unless it changed since. What it
/// held goes to `backup` first.
pub fn replace(snap: &Snapshot, backup: &Path, new: &[u8], gate: &Gate) -> Result<(), String> {
    replace_after(snap, backup, new, gate, &|| {})
}

/// [`replace`]; `meanwhile` runs when the new content is ready to go in.
fn replace_after(
    snap: &Snapshot,
    backup: &Path,
    new: &[u8],
    gate: &Gate,
    meanwhile: &dyn Fn(),
) -> Result<(), String> {
    let real = &snap.real;
    let same = || -> Result<(), String> {
        let now = read_as(&snap.path, snap.euid)?;
        if now.real != *real || now.bytes != snap.bytes || now.file != snap.file {
            return Err(changed());
        }
        Ok(())
    };
    same()?;
    // a job given up writes no backup either
    let wanted = || -> Result<(), String> {
        if gate.given_up() {
            return Err(gave_up());
        }
        Ok(())
    };
    wanted()?;
    let at = |e| failed(real, e);
    make_folder(real).map_err(at)?;
    let old = snap.file.as_ref();
    // the backups are got ready here and named only once the save is sure to
    // happen: a refused or given up one leaves them as they were
    let mut copies = Vec::new();
    if let Some(bytes) = &snap.bytes {
        // the first one is never written again
        let first = fs::symlink_metadata(backup).is_err();
        let first = first.then(|| backup.to_path_buf());
        for to in first.into_iter().chain([rolling(backup)]) {
            wanted()?;
            let copy = prepared(&to, bytes, old, true).map_err(|e| failed(&to, e))?;
            copies.push((copy, to));
        }
    }
    let tmp = prepared(real, new, old, false).map_err(at)?;
    meanwhile();
    // (as late as can be)
    same()?;
    // from here on the job cannot be given up
    if !gate.begin_write() {
        return Err(gave_up());
    }
    for (copy, to) in copies {
        put(copy, &to).map_err(|e| failed(&to, e))?;
    }
    put(tmp, real).map_err(at)
}

/// Take back what [`replace`] wrote.
fn undo(snap: &Snapshot, written: &[u8]) -> Result<(), String> {
    undo_after(snap, written, &|| {})
}

/// [`undo`]; `meanwhile` runs when the old content is ready to go back.
fn undo_after(snap: &Snapshot, written: &[u8], meanwhile: &dyn Fn()) -> Result<(), String> {
    let at = |e| failed(&snap.real, e);
    let ours = || match look(&snap.real).map_err(at)? {
        Some((bytes, file)) if bytes == written => Ok(file),
        _ => Err(changed()),
    };
    let now = ours()?;
    match &snap.bytes {
        None => {
            meanwhile();
            ours()?;
            fs::remove_file(&snap.real).map_err(at)
        }
        Some(old) => {
            let tmp = prepared(&snap.real, old, Some(&now), false).map_err(at)?;
            meanwhile();
            // (as late as can be)
            ours()?;
            put(tmp, &snap.real).map_err(at)
        }
    }
}

/// The backup of the file as it was before the last change.
fn rolling(first: &Path) -> PathBuf {
    let mut name = first.as_os_str().to_owned();
    name.push(".1");
    name.into()
}

/// `config.hdir-bak` beside the config; an included file's is hidden, so that
/// no `Include *` reads it.
fn backup_path(file: &Path, root: &Path) -> PathBuf {
    let mut name = OsString::new();
    if file != root {
        name.push(".");
    }
    name.push(file.file_name().unwrap_or_default());
    name.push(".hdir-bak");
    file.with_file_name(name)
}

/// The walk through the config and what it includes.
struct Walk<'a> {
    name: &'a str,
    ssh_dir: &'a Path,
    found: Option<Located>,
    /// Reading the config may run a command, or not all of it is known.
    unsafe_to_run: bool,
    stack: Vec<PathBuf>,
    euid: u32,
    /// Why root does not read a part of it.
    refused: Option<String>,
}

impl Walk<'_> {
    fn visit(&mut self, path: &Path, conditional: bool) {
        let replaced = cfg!(windows) && replacing(path);
        if !replaced && fs::metadata(path).is_err_and(|e| e.kind() == io::ErrorKind::NotFound) {
            return;
        }
        let real = match real_of(path, self.euid) {
            Ok(real) => real,
            Err(why) => {
                if self.euid == 0 {
                    self.refused.get_or_insert(why);
                }
                return self.unsafe_to_run = true;
            }
        };
        let bytes = match contents(&real) {
            Ok(Some(b)) => b,
            Ok(None) => return,
            Err(e) => {
                if e.kind() == io::ErrorKind::ResourceBusy {
                    self.refused.get_or_insert_with(|| failed(path, e));
                }
                return self.unsafe_to_run = true;
            }
        };
        let text = String::from_utf8_lossy(&bytes);
        self.unsafe_to_run |= ssh_edit::has_match_exec(&text);
        let mut mine = ssh_edit::find(&text, self.name);
        let clean = std::str::from_utf8(&bytes).is_ok();
        if let Some(block) = &mut mine
            && !clean
        {
            block.refuse.get_or_insert(ssh_edit::Refuse::Unclear);
        }
        let take = |walk: &mut Self, block| {
            match &mut walk.found {
                // a later block still says things of the name
                Some(first) => {
                    first
                        .block
                        .refuse
                        .get_or_insert(ssh_edit::Refuse::Duplicate);
                }
                None => {
                    walk.found = Some(Located {
                        file: path.to_path_buf(),
                        block,
                        conditional,
                        bytes: bytes.clone(),
                    });
                }
            }
        };
        for inc in ssh_edit::includes(&text) {
            // ssh reads in order: the block above this line comes first
            if mine.as_ref().is_some_and(|b| b.line < inc.line)
                && let Some(block) = mine.take()
            {
                take(self, block);
            }
            self.include(&inc.target, conditional || inc.inside);
        }
        if let Some(block) = mine {
            take(self, block);
        }
    }

    fn include(&mut self, target: &str, conditional: bool) {
        let home = self.ssh_dir.parent();
        let pattern = if target.contains(['$', '%']) {
            None
        } else if let Some(rest) = target.strip_prefix("~/") {
            home.map(|h| h.join(rest))
        } else if target.starts_with('~') {
            None
        } else {
            Some(self.ssh_dir.join(target))
        };
        let Some(pattern) = pattern.filter(|_| self.stack.len() < MAX_DEPTH) else {
            return self.unsafe_to_run = true;
        };
        for file in crate::servers::expand_glob(&pattern) {
            // (a loop runs no command: ssh is left to say what it thinks)
            if self.stack.contains(&file) {
                continue;
            }
            self.stack.push(file.clone());
            self.visit(&file, conditional);
            self.stack.pop();
        }
    }
}

/// Where ssh reads `name` first, and whether running `ssh -G` on this config
/// is not safe (`Match exec`, or a part that cannot be followed).
#[cfg(test)]
fn locate(root: &Path, name: &str) -> (Option<Located>, bool) {
    let (found, unsafe_to_run, _) = locate_as(root, name, euid());
    (found, unsafe_to_run)
}

/// [`locate`](locate_as) for the user `euid`: the block, whether `ssh -G` must
/// not run, and why root does not read a part of the config.
pub fn locate_as(root: &Path, name: &str, euid: u32) -> (Option<Located>, bool, Option<String>) {
    let mut walk = Walk {
        name,
        ssh_dir: root.parent().unwrap_or(Path::new(".")),
        found: None,
        unsafe_to_run: false,
        stack: vec![root.to_path_buf()],
        euid,
        refused: None,
    };
    walk.visit(root, false);
    (walk.found, walk.unsafe_to_run, walk.refused)
}

/// [`locate_as`], or why nothing may be changed.
fn all_of(root: &Path, name: &str, euid: u32) -> Result<(Option<Located>, bool), String> {
    match locate_as(root, name, euid) {
        (_, _, Some(why)) => Err(why),
        (found, unsafe_to_run, None) => Ok((found, unsafe_to_run)),
    }
}

/// `ssh -G` of `name` with `config`, given without a `\\?\` prefix where the
/// plain path names the same file (Windows OpenSSH may not open one).
pub fn check_argv(config: &Path, name: &str) -> Vec<OsString> {
    let mut argv: Vec<OsString> = ["ssh", "-G", "-F"].map(Into::into).into();
    argv.push(match config.to_str() {
        Some(text) => crate::platform::simplify_verbatim(text).into(),
        None => config.into(),
    });
    argv.extend(["--".into(), name.into()]);
    argv
}

/// The settings `ssh -G` (`said`) reads differently from `new`: another line
/// of the config comes first.
pub fn overridden(said: &str, new: &Fields) -> Vec<&'static str> {
    let got = |key: &str| {
        said.lines()
            .find_map(|l| l.strip_prefix(key)?.strip_prefix(' '))
    };
    let address = Some(new.address.as_str()).filter(|a| !a.contains('%'));
    let mut out = Vec::new();
    if let (Some(want), Some(got)) = (address.filter(|a| !a.is_empty()), got("hostname"))
        && !want.eq_ignore_ascii_case(got)
    {
        out.push("HostName");
    }
    for (key, label, want) in [("user", "User", &new.user), ("port", "Port", &new.port)] {
        if !want.is_empty() && got(key).is_some_and(|g| g != want) {
            out.push(label);
        }
    }
    out
}

/// How long `ssh -G` may take (a canonical host name is looked up).
/// Under the 10 s a quit waits, so that a file can still be put back.
const CHECK_LIMIT: Duration = Duration::from_secs(4);

/// Run `argv`, and kill it when it takes longer than `limit`. What it says
/// goes to files, so that it never waits for a reader.
fn run_bounded(argv: &[OsString], limit: Duration) -> Ran {
    let (Ok(out), Ok(err)) = (tempfile::tempfile(), tempfile::tempfile()) else {
        return Ran::Missing;
    };
    let said = |mut f: fs::File| {
        let mut bytes = Vec::new();
        let _ = f.rewind().and_then(|()| f.read_to_end(&mut bytes));
        String::from_utf8_lossy(&bytes).into_owned()
    };
    let (Ok(to_out), Ok(to_err)) = (out.try_clone(), err.try_clone()) else {
        return Ran::Missing;
    };
    let mut cmd = Command::new(&argv[0]);
    cmd.args(&argv[1..]).stdin(Stdio::null());
    let Ok(mut child) = cmd.stdout(to_out).stderr(to_err).spawn() else {
        return Ran::Missing;
    };
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ran::Said(said(out)),
            Ok(Some(_)) => return Ran::Failed(said(err).trim().to_string()),
            Ok(None) if started.elapsed() < limit => {
                std::thread::sleep(Duration::from_millis(10));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Ran::TimedOut;
            }
        }
    }
}

pub fn system_runner() -> Runner {
    Arc::new(|argv| run_bounded(argv, CHECK_LIMIT))
}

fn utf8(bytes: &[u8]) -> Result<&str, String> {
    std::str::from_utf8(bytes).map_err(|_| ssh_edit::Refuse::Unclear.text().to_string())
}

pub fn conditional_text() -> &'static str {
    crate::i18n::t(
        "Match·Host 블록 안에서 Include된 파일",
        "the file is included inside a Match or Host block",
    )
}

/// The snapshot of the file the form read `name` from, if nothing of it has
/// changed, and whether `ssh -G` must not run.
fn as_seen(
    root: &Path,
    name: &str,
    file: &Path,
    seen: &[u8],
    euid: u32,
) -> Result<(Snapshot, bool), String> {
    let (found, unsafe_to_run) = all_of(root, name, euid)?;
    let found = found.ok_or_else(changed)?;
    if found.conditional {
        return Err(conditional_text().into());
    }
    if let Some(why) = found.block.refuse {
        return Err(why.text().into());
    }
    let snap = read_as(file, euid)?;
    if found.file != file || snap.bytes.as_deref() != Some(seen) {
        return Err(changed());
    }
    Ok((snap, unsafe_to_run))
}

/// Make the change and check it. `Ok` with what there is to tell.
/// [`check_argv`] of a copy of `config` that holds `bytes`, in the same
/// folder. What ssh says names `config`.
fn check_copy(config: &Path, run: &Runner, name: &str, bytes: &[u8]) -> Result<Ran, String> {
    let at = |e| failed(config, e);
    let dir = config.parent().filter(|d| !d.as_os_str().is_empty());
    let mut tmp = tempfile::Builder::new()
        .prefix(CHECK_PREFIX)
        .tempfile_in(dir.unwrap_or(Path::new(".")))
        .map_err(at)?;
    tmp.write_all(bytes).map_err(at)?;
    // (closed: ssh reads it; removed when dropped)
    let copy = tmp.into_temp_path();
    let argv = check_argv(&copy, name);
    Ok(match run(&argv) {
        // (ssh names the copy as it was given it)
        Ran::Failed(why) => {
            let given = argv[3].to_string_lossy();
            Ran::Failed(why.replace(&*given, &config.display().to_string()))
        }
        other => other,
    })
}

/// The first lines of what ssh said.
fn first_lines(why: &str) -> String {
    let lines = why.lines().map(str::trim).filter(|l| !l.is_empty());
    let lines: Vec<String> = lines
        .take(3)
        .map(|l| l.chars().take(200).collect())
        .collect();
    lines.join(" / ")
}

fn already_unreadable(why: &str) -> String {
    let why = first_lines(why);
    crate::tr!(
        "ssh가 이미 이 설정을 읽지 못함. 에디터로 열어(F4) 고치세요: {why}",
        "ssh could not read the config as it was. Open it in the editor (F4): {why}"
    )
}

#[cfg(test)]
fn apply_gated(root: &Path, run: &Runner, op: &Op, gate: &Gate) -> Result<Option<String>, String> {
    apply_as(root, run, op, gate, euid())
}

#[cfg(test)]
fn apply(root: &Path, run: &Runner, op: &Op) -> Result<Option<String>, String> {
    apply_gated(root, run, op, &Gate::default())
}

pub fn apply_as(
    root: &Path,
    run: &Runner,
    op: &Op,
    gate: &Gate,
    euid: u32,
) -> Result<Option<String>, String> {
    let (snap, unsafe_to_run, text, checked) = match op {
        Op::Add(new) => {
            let (found, unsafe_to_run) = all_of(root, &new.name, euid)?;
            if found.is_some() {
                return Err(ssh_edit::exists(&new.name));
            }
            let snap = read_as(root, euid)?;
            let old = utf8(snap.bytes.as_deref().unwrap_or_default())?;
            let text = ssh_edit::add(old, new)?;
            (snap, unsafe_to_run, text, (new.name.as_str(), Some(new)))
        }
        Op::Edit {
            name,
            new,
            file,
            seen,
        } => {
            let (snap, unsafe_to_run) = as_seen(root, name, file, seen, euid)?;
            if new.name != *name && all_of(root, &new.name, euid)?.0.is_some() {
                return Err(ssh_edit::exists(&new.name));
            }
            let text = ssh_edit::edit(utf8(seen)?, name, new)?;
            (snap, unsafe_to_run, text, (new.name.as_str(), Some(new)))
        }
        Op::Delete { name, file, seen } => {
            let (snap, unsafe_to_run) = as_seen(root, name, file, seen, euid)?;
            let text = ssh_edit::delete(utf8(seen)?, name)?;
            (snap, unsafe_to_run, text, (name.as_str(), None))
        }
    };
    if snap.bytes.as_deref() == Some(text.as_bytes()) {
        return Ok(None);
    }
    let (name, new) = checked;
    if gate.given_up() {
        return Err(gave_up());
    }
    // The config itself is checked as a copy before anything is written. An
    // included file cannot be: `-F` has to name the config.
    let main = snap.path == root;
    // where its links lead, as looked at: ssh and the backup get these paths
    let config = real_of(root, euid)?;
    let backup = backup_path(&snap.path, root);
    let folder = backup.parent().unwrap_or(Path::new("."));
    let backup = real_of(folder, euid)?.join(backup.file_name().unwrap_or_default());
    if let Some(dir) = config.parent() {
        sweep_checks(dir, euid, SystemTime::now());
    }
    let mut said = None;
    if main && !unsafe_to_run {
        make_folder(&snap.real).map_err(|e| failed(&snap.real, e))?;
        match check_copy(&snap.real, run, name, text.as_bytes())? {
            Ran::Failed(why) => {
                let was = snap.bytes.as_deref();
                let was = was.map(|b| check_copy(&snap.real, run, name, b));
                return Err(match was.transpose()? {
                    Some(Ran::Failed(old)) => already_unreadable(&old),
                    _ => {
                        let why = first_lines(&why);
                        crate::tr!(
                            "ssh가 새 설정을 읽지 못해 쓰지 않음: {why}",
                            "Not written, ssh cannot read it: {why}"
                        )
                    }
                });
            }
            ran => said = Some(ran),
        }
    }
    replace(&snap, &backup, text.as_bytes(), gate)?;
    let skipped = |why: &str| {
        Some(crate::tr!(
            "ssh -G 확인 건너뜀 ({why})",
            "not checked with ssh -G ({why})"
        ))
    };
    if unsafe_to_run {
        return Ok(skipped(crate::i18n::t(
            "Match exec 또는 따라갈 수 없는 Include",
            "Match exec, or an Include hdir cannot follow",
        )));
    }
    let argv = check_argv(&config, name);
    match said.unwrap_or_else(|| run(&argv)) {
        Ran::Missing => Ok(skipped(crate::i18n::t("ssh 없음", "no ssh here"))),
        Ran::TimedOut => Ok(skipped(crate::i18n::t(
            "ssh가 제때 답하지 않음",
            "ssh did not answer in time",
        ))),
        // (only an included file gets here)
        Ran::Failed(why) => Err(match undo(&snap, text.as_bytes()) {
            Ok(()) => match run(&argv) {
                Ran::Failed(old) => already_unreadable(&old),
                _ => {
                    let why = first_lines(&why);
                    crate::tr!(
                        "ssh가 읽지 못해 되돌림: {why}",
                        "Put back, ssh cannot read it: {why}"
                    )
                }
            },
            Err(back) => {
                let file = snap.real.display();
                let why = first_lines(&why);
                let before = match snap.bytes {
                    Some(_) => rolling(&backup).display().to_string(),
                    None => crate::i18n::t("(없던 파일)", "(there was no file)").to_string(),
                };
                crate::tr!(
                    "{file}에 썼고 ssh가 읽지 못하는데 되돌리지 못함 ({back}). ssh: {why}. 이전 내용: {before}",
                    "{file} was written and ssh cannot read it, and it was not put back ({back}). ssh: {why}. Before: {before}"
                )
            }
        }),
        Ran::Said(said) => {
            let keys = new.map(|n| overridden(&said, n)).unwrap_or_default();
            Ok((!keys.is_empty()).then(|| {
                let keys = keys.join(", ");
                crate::tr!(
                    "주의: 앞선 설정이 우선함: {keys}",
                    "note: an earlier setting wins: {keys}"
                )
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn home() -> (tempfile::TempDir, PathBuf) {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().join("집 'h'/.ssh/config");
        fs::create_dir_all(root.parent().unwrap()).unwrap();
        (t, root)
    }

    fn fields(name: &str, address: &str) -> Fields {
        Fields {
            name: name.into(),
            address: address.into(),
            ..Fields::default()
        }
    }

    fn says(answer: Ran) -> (Runner, Arc<Mutex<Vec<Vec<OsString>>>>) {
        let asked = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&asked);
        let run: Runner = Arc::new(move |argv| {
            log.lock().unwrap().push(argv.to_vec());
            answer.clone()
        });
        (run, asked)
    }

    fn fine() -> Runner {
        says(Ran::Said(String::new())).0
    }

    fn text(p: &Path) -> String {
        fs::read_to_string(p).unwrap()
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut v: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    }

    #[cfg(unix)]
    fn mode(p: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        fs::metadata(p).unwrap().permissions().mode() & 0o777
    }

    #[cfg(unix)]
    fn chmod(p: &Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(p, fs::Permissions::from_mode(mode)).unwrap();
    }

    #[test]
    fn a_replace_backs_up_and_leaves_nothing_else() {
        let (_t, root) = home();
        fs::write(&root, "old").unwrap();
        #[cfg(unix)]
        chmod(&root, 0o640);
        let bak = root.with_file_name("config.hdir-bak");
        let last = root.with_file_name("config.hdir-bak.1");
        // one of the user's own is none of hdir's
        fs::write(root.with_file_name("config.bak"), "mine").unwrap();
        replace(&read(&root).unwrap(), &bak, b"new", &Gate::default()).unwrap();
        assert_eq!((text(&root), text(&bak)), ("new".into(), "old".into()));
        assert_eq!(text(&last), "old");
        replace(&read(&root).unwrap(), &bak, b"newer", &Gate::default()).unwrap();
        // the first is kept for good, the last one rolls
        assert_eq!((text(&bak), text(&last)), ("old".into(), "new".into()));
        #[cfg(unix)]
        assert_eq!(
            (mode(&root), mode(&bak), mode(&last)),
            (0o640, 0o600, 0o600)
        );
        assert_eq!(text(&root.with_file_name("config.bak")), "mine");
        assert_eq!(
            names(root.parent().unwrap()),
            [
                "config",
                "config.bak",
                "config.hdir-bak",
                "config.hdir-bak.1"
            ]
        );
    }

    #[test]
    fn a_file_changed_since_it_was_read_is_left_alone() {
        let (_t, root) = home();
        fs::write(&root, "old").unwrap();
        let snap = read(&root).unwrap();
        fs::write(&root, "theirs").unwrap();
        let bak = root.with_file_name("config.bak");
        assert!(replace(&snap, &bak, b"new", &Gate::default()).is_err());
        assert_eq!(text(&root), "theirs");
        assert!(!bak.exists());
        // made meanwhile
        fs::remove_file(&root).unwrap();
        let snap = read(&root).unwrap();
        fs::write(&root, "theirs").unwrap();
        assert!(replace(&snap, &bak, b"new", &Gate::default()).is_err());
        assert_eq!(text(&root), "theirs");
    }

    #[cfg(unix)]
    #[test]
    fn a_link_stays_a_link_and_its_file_is_written() {
        let (t, root) = home();
        let target = t.path().join("dotfiles/ssh config");
        fs::create_dir(target.parent().unwrap()).unwrap();
        fs::write(&target, "old").unwrap();
        std::os::unix::fs::symlink(&target, &root).unwrap();
        let bak = root.with_file_name("config.bak");
        replace(&read(&root).unwrap(), &bak, b"new", &Gate::default()).unwrap();
        assert!(fs::symlink_metadata(&root).unwrap().is_symlink());
        assert_eq!(text(&target), "new");
        // a link to a file not made yet
        fs::remove_file(&target).unwrap();
        replace(&read(&root).unwrap(), &bak, b"made", &Gate::default()).unwrap();
        assert!(fs::symlink_metadata(&root).unwrap().is_symlink());
        assert_eq!(text(&target), "made");
    }

    #[test]
    fn a_first_host_makes_the_folder_and_the_file() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().join(".ssh/config");
        let note = apply(&root, &fine(), &Op::Add(fields("web", "w.example"))).unwrap();
        assert_eq!(note, None);
        assert_eq!(text(&root), "Host web\n    HostName w.example\n");
        #[cfg(unix)]
        assert_eq!((mode(&root), mode(root.parent().unwrap())), (0o600, 0o700));
    }

    #[test]
    fn a_host_of_an_included_file_is_changed_in_that_file() {
        let (_t, root) = home();
        let dir = root.parent().unwrap();
        fs::create_dir(dir.join("d")).unwrap();
        fs::write(&root, "Include d/*\nHost other\n HostName second\n").unwrap();
        let work = dir.join("d/work");
        fs::write(&work, "Host web\r\n HostName first\r\n").unwrap();
        let found = locate(&root, "web").0.unwrap();
        assert_eq!(
            (found.file.as_path(), found.block.line),
            (work.as_path(), 1)
        );
        let op = Op::Edit {
            name: "web".into(),
            new: fields("web", "new"),
            file: found.file,
            seen: found.bytes,
        };
        apply(&root, &fine(), &op).unwrap();
        assert_eq!(text(&work), "Host web\r\n HostName new\r\n");
        assert_eq!(text(&root), "Include d/*\nHost other\n HostName second\n");
        // no Include picks the backup up
        assert_eq!(
            names(&dir.join("d")),
            [".work.hdir-bak", ".work.hdir-bak.1", "work"]
        );
        assert_eq!(crate::servers::load_ssh_config(&root).0.len(), 2);
    }

    #[test]
    fn a_host_of_a_file_included_for_some_hosts_is_marked() {
        let (_t, root) = home();
        fs::write(&root, "Match host x\n Include more\n").unwrap();
        fs::write(root.with_file_name("more"), "Host web\n").unwrap();
        let found = locate(&root, "web").0.unwrap();
        assert!(found.conditional);
        let op = Op::Delete {
            name: "web".into(),
            file: found.file,
            seen: found.bytes,
        };
        assert!(apply(&root, &fine(), &op).is_err());
        assert_eq!(text(&root.with_file_name("more")), "Host web\n");
    }

    #[test]
    fn a_form_made_from_an_older_file_writes_nothing() {
        let (_t, root) = home();
        fs::write(&root, "Host web\n").unwrap();
        let found = locate(&root, "web").0.unwrap();
        fs::write(&root, "Host web\n User theirs\n").unwrap();
        for op in [
            Op::Edit {
                name: "web".into(),
                new: fields("web", "a"),
                file: found.file.clone(),
                seen: found.bytes.clone(),
            },
            Op::Delete {
                name: "web".into(),
                file: found.file.clone(),
                seen: found.bytes.clone(),
            },
        ] {
            assert!(apply(&root, &fine(), &op).is_err());
        }
        assert_eq!(text(&root), "Host web\n User theirs\n");
    }

    #[test]
    fn a_name_taken_in_an_included_file_is_refused() {
        let (_t, root) = home();
        fs::write(&root, "Include more\n").unwrap();
        fs::write(root.with_file_name("more"), "Host web\n").unwrap();
        assert!(apply(&root, &fine(), &Op::Add(fields("web", "a"))).is_err());
        assert_eq!(text(&root), "Include more\n");
    }

    /// An ssh that rejects a config (the `-F` file, and what `root` includes)
    /// with a line `bad`.
    fn rejects(bad: &'static str, more: Option<PathBuf>) -> Runner {
        Arc::new(move |argv| {
            let mut read = text(Path::new(&argv[3]));
            if let Some(more) = &more {
                read += &text(more);
            }
            if read.contains(bad) {
                let file = Path::new(&argv[3]).display();
                Ran::Failed(format!("{file} line 3: bad\nterminating\n"))
            } else {
                Ran::Said(String::new())
            }
        })
    }

    #[test]
    fn the_main_config_is_checked_on_a_copy_before_it_is_written() {
        let (_t, root) = home();
        fs::write(&root, "Host a\n").unwrap();
        let (seen, log) = (Arc::new(Mutex::new(Vec::new())), root.clone());
        let got = Arc::clone(&seen);
        let run: Runner = Arc::new(move |argv| {
            let copy = PathBuf::from(&argv[3]);
            #[cfg(unix)]
            assert_eq!(mode(&copy), 0o600);
            got.lock()
                .unwrap()
                .push((copy.clone(), text(&copy), text(&log)));
            Ran::Said(String::new())
        });
        apply(&root, &run, &Op::Add(fields("web", "w"))).unwrap();
        let seen = seen.lock().unwrap();
        let (copy, new, at_that_time) = &seen[0];
        assert_ne!(copy, &root);
        assert_eq!(copy.parent(), root.parent());
        assert!(new.contains("Host web"), "{new}");
        assert_eq!(at_that_time, "Host a\n", "not written yet");
        assert!(!copy.exists());
    }

    #[test]
    fn what_ssh_rejects_is_not_written() {
        let (_t, root) = home();
        fs::write(&root, "Host a\n").unwrap();
        let why = apply(
            &root,
            &rejects("HostName w", None),
            &Op::Add(fields("web", "w")),
        );
        let why = why.unwrap_err();
        assert!(why.contains("line 3: bad"), "{why}");
        // named as the config, not as the copy
        assert!(why.contains(&format!("{} line 3", root.display())), "{why}");
        assert_eq!(text(&root), "Host a\n");
        assert_eq!(names(root.parent().unwrap()), ["config"]);
    }

    #[test]
    fn a_config_ssh_could_not_read_before_is_said_to_be_so() {
        let (_t, root) = home();
        fs::write(&root, "Include more\nBroken\n").unwrap();
        let more = root.with_file_name("more");
        fs::write(&more, "Host web\n").unwrap();
        let run = rejects("Broken", Some(more.clone()));
        let found = locate(&root, "web").0.unwrap();
        for op in [
            Op::Add(fields("b", "")),
            Op::Edit {
                name: "web".into(),
                new: fields("web", "x"),
                file: found.file.clone(),
                seen: found.bytes.clone(),
            },
        ] {
            let why = apply(&root, &run, &op).unwrap_err();
            for part in ["이미", "line 3: bad", "terminating", "에디터"] {
                assert!(why.contains(part), "{why}");
            }
        }
        assert_eq!(text(&root), "Include more\nBroken\n");
        assert_eq!(text(&more), "Host web\n");
    }

    #[test]
    fn an_included_file_ssh_rejects_is_put_back() {
        let (_t, root) = home();
        fs::write(&root, "Include more\n").unwrap();
        let more = root.with_file_name("more");
        fs::write(&more, "Host web\n").unwrap();
        let found = locate(&root, "web").0.unwrap();
        let op = Op::Edit {
            name: "web".into(),
            new: fields("web", "w"),
            file: found.file,
            seen: found.bytes,
        };
        let why = apply(&root, &rejects("HostName w", Some(more.clone())), &op).unwrap_err();
        assert!(why.contains("line 3: bad"), "{why}");
        assert_eq!(text(&more), "Host web\n");
    }

    #[test]
    fn a_job_given_up_writes_nothing() {
        let (_t, root) = home();
        fs::write(&root, "Host a\n").unwrap();
        let gate = Gate::default();
        assert!(gate.cancel());
        let op = Op::Add(fields("web", "w"));
        assert!(apply_gated(&root, &fine(), &op, &gate).is_err());
        assert_eq!(names(root.parent().unwrap()), ["config"]);
        assert_eq!(text(&root), "Host a\n");
        // one that is writing cannot be given up
        let gate = Gate::default();
        assert!(gate.begin_write() && gate.begin_write());
        assert!(gate.writing() && !gate.cancel());
    }

    #[test]
    fn a_change_while_the_old_content_is_got_ready_is_left_alone() {
        let (_t, root) = home();
        fs::write(&root, "old").unwrap();
        let snap = read(&root).unwrap();
        fs::write(&root, "ours").unwrap();
        let theirs = || fs::write(&root, "theirs").unwrap();
        assert!(undo_after(&snap, b"ours", &theirs).is_err());
        assert_eq!(text(&root), "theirs");
        assert_eq!(names(root.parent().unwrap()), ["config"]);
    }

    #[test]
    fn without_ssh_or_with_match_exec_the_check_is_skipped_with_a_note() {
        let (_t, root) = home();
        let note = apply(&root, &says(Ran::Missing).0, &Op::Add(fields("a", "")));
        assert!(note.unwrap().is_some());
        for (main, more) in [
            ("Match exec \"true\"\n", ""),
            ("Include more\n", "Match exec x\n"),
            // an include that cannot be followed may hide one
            ("Include ${X}/c\n", ""),
        ] {
            fs::write(&root, main).unwrap();
            fs::write(root.with_file_name("more"), more).unwrap();
            let (run, asked) = says(Ran::Failed("no".into()));
            assert!(
                apply(&root, &run, &Op::Add(fields("b", "")))
                    .unwrap()
                    .is_some()
            );
            assert!(asked.lock().unwrap().is_empty(), "{main}");
        }
    }

    #[test]
    fn a_setting_that_another_line_overrides_is_told() {
        let new = Fields {
            user: "me".into(),
            port: "22".into(),
            ..fields("web", "Web.Example")
        };
        assert!(overridden("hostname web.example\nuser me\nport 22\n", &new).is_empty());
        assert_eq!(
            overridden("hostname other\nuser root\nport 22\n", &new),
            ["HostName", "User"]
        );
        let (_t, root) = home();
        let run = says(Ran::Said("hostname other\n".into())).0;
        let note = apply(&root, &run, &Op::Add(fields("web", "w"))).unwrap();
        assert!(note.unwrap().contains("HostName"));
        assert!(root.exists(), "kept: ssh reads it");
    }

    #[test]
    fn the_check_names_the_file_and_the_host() {
        let got = check_argv(Path::new("/a b/'c'/config"), "web");
        assert_eq!(got, ["ssh", "-G", "-F", "/a b/'c'/config", "--", "web"]);
    }

    #[test]
    fn a_name_two_files_define_is_left_to_the_editor() {
        let (_t, root) = home();
        fs::write(&root, "Include more\nHost web\n User b\n").unwrap();
        fs::write(root.with_file_name("more"), "Host web\n").unwrap();
        let found = locate(&root, "web").0.unwrap();
        assert_eq!(found.block.refuse, Some(ssh_edit::Refuse::Duplicate));
        let op = Op::Delete {
            name: "web".into(),
            file: found.file,
            seen: found.bytes,
        };
        assert!(apply(&root, &fine(), &op).is_err());
        assert_eq!(text(&root.with_file_name("more")), "Host web\n");
    }

    #[test]
    fn a_restore_that_fails_keeps_what_ssh_said_and_names_the_backup() {
        let (_t, root) = home();
        fs::write(&root, "Include more\n").unwrap();
        let more = root.with_file_name("more");
        fs::write(&more, "Host web\n").unwrap();
        let found = locate(&root, "web").0.unwrap();
        let file = more.clone();
        // another program writes while ssh reads
        let run: Runner = Arc::new(move |_| {
            fs::write(&file, "theirs").unwrap();
            Ran::Failed("line 3: bad".into())
        });
        let op = Op::Edit {
            name: "web".into(),
            new: fields("web", "w"),
            file: found.file,
            seen: found.bytes,
        };
        let why = apply(&root, &run, &op).unwrap_err();
        for part in ["line 3: bad", ".more.hdir-bak.1"] {
            assert!(why.contains(part), "{why}");
        }
        assert_eq!(text(&more), "theirs");
    }

    #[test]
    fn an_ssh_that_does_not_answer_keeps_the_file_with_a_note() {
        let (_t, root) = home();
        let note = apply(&root, &says(Ran::TimedOut).0, &Op::Add(fields("a", "")));
        assert!(note.unwrap().is_some());
        assert_eq!(text(&root), "Host a\n");
    }

    #[cfg(unix)]
    #[test]
    fn a_command_is_given_up_after_its_time() {
        let argv = |a: &[&str]| a.iter().map(OsString::from).collect::<Vec<_>>();
        let long = std::time::Duration::from_secs(30);
        let started = std::time::Instant::now();
        let got = run_bounded(
            &argv(&["sleep", "20"]),
            std::time::Duration::from_millis(100),
        );
        assert_eq!(got, Ran::TimedOut);
        assert!(started.elapsed() < long / 3);
        assert_eq!(
            run_bounded(&argv(&["sh", "-c", "echo out"]), long),
            Ran::Said("out\n".into())
        );
        assert_eq!(
            run_bounded(&argv(&["sh", "-c", "echo why >&2; exit 1"]), long),
            Ran::Failed("why".into())
        );
        assert_eq!(run_bounded(&argv(&["/no/such/ssh"]), long), Ran::Missing);
    }

    /// Whatever `ReplaceFileW` left behind: the config is there, or the error
    /// says where its content is.
    #[test]
    fn a_failed_windows_replace_never_loses_the_config() {
        let t = tempfile::tempdir().unwrap();
        let (target, new, old) = (
            t.path().join("config"),
            t.path().join("n"),
            t.path().join("o"),
        );
        let setup = |has_target: bool, has_old: bool| {
            for (p, there, content) in [
                (&target, has_target, "was"),
                (&new, true, "new"),
                (&old, has_old, "was"),
            ] {
                let _ = fs::remove_file(p);
                if there {
                    fs::write(p, content).unwrap();
                }
            }
        };
        // 1176 with a backup name: nothing moved
        setup(true, false);
        let e = after_failed_replace(UNABLE_TO_MOVE, &target, &new, &old).unwrap_err();
        assert!(e.to_string().contains("1176"), "{e}");
        assert_eq!(text(&target), "was");
        assert!(!new.exists());
        // 1177: the old file has the backup name: put it back
        setup(false, true);
        let e = after_failed_replace(UNABLE_TO_MOVE_2, &target, &new, &old).unwrap_err();
        assert!(e.to_string().contains("1177"), "{e}");
        assert_eq!(text(&target), "was");
        assert!(!old.exists() && !new.exists());
        // the config is gone and there is no old file: the new one goes in
        setup(false, false);
        after_failed_replace(UNABLE_TO_MOVE, &target, &new, &old).unwrap();
        assert_eq!(text(&target), "new");
        // and when nothing can be moved, both stay and are named
        setup(false, true);
        let gone = t.path().join("no/config");
        let e = after_failed_replace(UNABLE_TO_MOVE_2, &gone, &new, &old).unwrap_err();
        for p in [&old, &new] {
            assert!(
                p.exists() && e.to_string().contains(&p.display().to_string()),
                "{e}"
            );
        }
    }

    #[test]
    fn a_config_that_is_not_utf8_is_left_to_the_editor() {
        let (_t, root) = home();
        let bytes = b"# \xff\nHost web\n";
        fs::write(&root, bytes).unwrap();
        let found = locate(&root, "web").0.unwrap();
        assert_eq!(found.block.refuse, Some(ssh_edit::Refuse::Unclear));
        assert!(apply(&root, &fine(), &Op::Add(fields("b", ""))).is_err());
        assert_eq!(fs::read(&root).unwrap(), bytes);
    }

    /// A link that is not root's, whoever runs the tests.
    #[cfg(unix)]
    fn users_link(to: &Path, link: &Path) {
        std::os::unix::fs::symlink(to, link).unwrap();
        if euid() == 0 {
            std::os::unix::fs::lchown(link, Some(12345), None).unwrap();
        }
    }

    /// The same bytes in a file of somebody else, put there and taken away
    /// again: the backup would have their owner.
    #[cfg(unix)]
    #[test]
    fn another_file_with_the_same_bytes_is_a_change() {
        let (_t, root) = home();
        fs::write(&root, "Host web\n").unwrap();
        let backup = backup_path(&root, &root);
        let twin = root.with_file_name("twin");
        let swap = || {
            fs::write(&twin, "Host web\n").unwrap();
            fs::rename(&twin, &root).unwrap();
        };
        let snap = read(&root).unwrap();
        swap();
        let gate = Gate::default();
        assert_eq!(replace(&snap, &backup, b"x", &gate), Err(changed()));
        let snap = read(&root).unwrap();
        let done = replace_after(&snap, &backup, b"x", &gate, &swap);
        assert_eq!(done, Err(changed()));
        // who may read it was changed: not undone by the save
        let snap = read(&root).unwrap();
        let close = || chmod(&root, 0o400);
        let done = replace_after(&snap, &backup, b"x", &gate, &close);
        assert_eq!(done, Err(changed()));
        assert_eq!(names(root.parent().unwrap()), ["config"]);
        assert_eq!(text(&root), "Host web\n");
    }

    #[test]
    fn a_job_is_given_up_until_the_very_last_step() {
        let (_t, root) = home();
        fs::write(&root, "old").unwrap();
        let bak = root.with_file_name("config.bak");
        let gate = Gate::default();
        let late = || assert!(gate.cancel(), "not writing yet");
        let snap = read(&root).unwrap();
        assert!(replace_after(&snap, &bak, b"new", &gate, &late).is_err());
        assert_eq!(text(&root), "old");
        let left = names(root.parent().unwrap());
        assert_eq!(left, ["config"], "a job given up writes no backup");
    }
    /// hdir as root (a fake one: the files are ours, so their links are not
    /// root's) writes nothing for any change, and says why.
    #[cfg(unix)]
    #[track_caller]
    fn root_is_refused(root: &Path, ops: &[Op]) {
        let (run, asked) = says(Ran::Said(String::new()));
        for op in ops {
            let why = apply_as(root, &run, op, &Gate::default(), 0).unwrap_err();
            assert!(why.contains("root"), "{why}");
        }
        assert!(asked.lock().unwrap().is_empty());
    }

    #[cfg(unix)]
    fn changes(root: &Path) -> [Op; 3] {
        let found = locate_as(root, "web", 501).0.unwrap();
        [
            Op::Add(fields("b", "")),
            Op::Edit {
                name: "web".into(),
                new: fields("web", "w"),
                file: found.file.clone(),
                seen: found.bytes.clone(),
            },
            Op::Delete {
                name: "web".into(),
                file: found.file,
                seen: found.bytes,
            },
        ]
    }

    #[cfg(unix)]
    #[test]
    fn root_does_not_write_through_a_users_config_link() {
        let (t, root) = home();
        let target = t.path().join("system 파일");
        fs::write(&target, "Host web\n").unwrap();
        users_link(&target, &root);
        assert!(read_as(&root, 0).unwrap_err().contains("root"));
        let anyone = read_as(&root, 501).unwrap();
        assert_eq!(anyone.bytes.as_deref(), Some(&b"Host web\n"[..]));
        root_is_refused(&root, &changes(&root));
        assert_eq!(text(&target), "Host web\n");
        assert_eq!(names(root.parent().unwrap()), ["config"]);
    }

    #[cfg(unix)]
    #[test]
    fn root_does_not_go_into_a_linked_ssh_folder() {
        let (t, root) = home();
        let real = t.path().join("elsewhere");
        fs::create_dir(&real).unwrap();
        fs::write(real.join("config"), "Host web\n").unwrap();
        fs::remove_dir(root.parent().unwrap()).unwrap();
        users_link(&real, root.parent().unwrap());
        assert!(read_as(&root, 0).unwrap_err().contains("root"));
        root_is_refused(&root, &changes(&root));
        assert_eq!(text(&real.join("config")), "Host web\n");
        assert_eq!(names(&real), ["config"]);
    }

    #[cfg(unix)]
    #[test]
    fn root_does_not_include_through_a_users_link() {
        for (include, link) in [("mine", "mine"), ("d/*", "d")] {
            let (t, root) = home();
            let dir = t.path().join("theirs");
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("hosts"), "Host web\n").unwrap();
            fs::create_dir_all(root.parent().unwrap()).unwrap();
            fs::write(&root, format!("Include {include}\n")).unwrap();
            let to = if link == "d" {
                dir.clone()
            } else {
                dir.join("hosts")
            };
            users_link(&to, &root.with_file_name(link));
            assert!(locate_as(&root, "web", 501).0.is_some());
            root_is_refused(&root, &changes(&root));
            assert_eq!(text(&dir.join("hosts")), "Host web\n");
            assert_eq!(text(&root), format!("Include {include}\n"));
            assert_eq!(names(&dir), ["hosts"]);
            assert_eq!(names(root.parent().unwrap()).len(), 2);
        }
    }

    /// A file of ours in `dir`, last written `age` ago.
    fn aged(dir: &Path, name: &str, age: u64) -> PathBuf {
        let path = dir.join(name);
        let file = fs::File::create(&path).unwrap();
        let then = SystemTime::now() - Duration::from_secs(age);
        file.set_modified(then).unwrap();
        path
    }

    #[test]
    fn only_our_old_check_copies_are_taken_away() {
        let t = tempfile::tempdir().unwrap();
        let dir = t.path();
        let old = 2 * 60 * 60;
        // a name as hdir makes them
        let made = tempfile::Builder::new()
            .prefix(".hdir-check-")
            .tempfile_in(dir)
            .unwrap();
        let (file, stale) = made.keep().unwrap();
        file.set_modified(SystemTime::now() - Duration::from_secs(old))
            .unwrap();
        drop(file);
        let kept = [
            aged(dir, ".hdir-check-abc12", old),
            aged(dir, ".hdir-check-abc1234", old),
            aged(dir, ".hdir-check-ab.c12", old),
            aged(dir, ".hdir-abc123", old),
            aged(dir, "hdir-check-abc123", old),
            aged(dir, ".hdir-check-fresh1", 59 * 60),
        ];
        fs::create_dir(dir.join(".hdir-check-folder")).unwrap();
        let now = SystemTime::now();
        // another user's
        #[cfg(unix)]
        {
            sweep_checks(dir, euid() + 1, now);
            assert!(stale.exists());
        }
        sweep_checks(dir, euid(), now);
        assert!(!stale.exists());
        for p in kept {
            assert!(p.exists(), "{p:?}");
        }
        assert!(dir.join(".hdir-check-folder").exists());
        // a link of that name, and what it points to (all old by then)
        #[cfg(unix)]
        {
            let target = aged(dir, "target", old);
            let link = dir.join(".hdir-check-link12");
            std::os::unix::fs::symlink(&target, &link).unwrap();
            sweep_checks(dir, euid(), now + Duration::from_secs(old));
            assert!(link.symlink_metadata().is_ok() && target.exists());
        }
    }

    #[test]
    fn a_save_takes_old_check_copies_away() {
        let (_t, root) = home();
        fs::write(&root, "Host a\n").unwrap();
        let ssh = root.parent().unwrap();
        aged(ssh, ".hdir-check-Old123", 2 * 60 * 60);
        apply(&root, &fine(), &Op::Add(fields("web", "w"))).unwrap();
        assert!(!ssh.join(".hdir-check-Old123").exists());
    }
    /// Windows OpenSSH may not open a `\\?\` path.
    #[test]
    fn ssh_gets_no_verbatim_path() {
        for (given, told) in [
            (
                r"\\?\C:\Users\홍 길동\.ssh\config",
                r"C:\Users\홍 길동\.ssh\config",
            ),
            (r"\\?\UNC\srv\share\it's\config", r"\\srv\share\it's\config"),
            (r"C:\x\config", r"C:\x\config"),
            (r"\\srv\share\config", r"\\srv\share\config"),
            (r"\\?\Volume{1}\config", r"\\?\Volume{1}\config"),
            ("/home/a b/.ssh/config", "/home/a b/.ssh/config"),
        ] {
            let argv = check_argv(Path::new(given), "web");
            assert_eq!(argv[3], OsString::from(told), "{given}");
        }
    }
    /// What [`steadily`] makes of these answers, and how often it asked.
    /// `Err(code)` is what the system says; the last answer stays.
    fn steady(
        answers: &[Result<&str, i32>],
        replacing: bool,
    ) -> (io::Result<Option<String>>, usize) {
        let mut asked = 0;
        let got = steadily(
            &mut |_| {
                let answer = answers[asked.min(answers.len() - 1)];
                asked += 1;
                answer
                    .map(String::from)
                    .map_err(io::Error::from_raw_os_error)
            },
            &|| replacing,
            &|| {},
        );
        (got, asked)
    }

    // ERROR_FILE_NOT_FOUND, ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION
    const GONE: i32 = 2;
    const DENIED: i32 = 5;
    const IN_USE: i32 = 32;

    #[test]
    fn a_file_being_replaced_is_read_again() {
        for answers in [
            &[Err(GONE), Ok("x")][..],
            &[Err(IN_USE), Err(GONE), Ok("x")],
            &[Err(DENIED), Ok("x")],
        ] {
            let (got, _) = steady(answers, true);
            assert_eq!(got.unwrap().as_deref(), Some("x"), "{answers:?}");
        }
        // in use: it is there, whatever the folder shows
        let (got, _) = steady(&[Err(IN_USE), Err(GONE), Ok("x")], false);
        assert_eq!(got.unwrap().as_deref(), Some("x"));
    }

    #[test]
    fn a_file_that_stays_away_in_a_replace_is_not_called_empty() {
        for (answers, replacing) in [
            (&[Err(IN_USE)][..], false),
            (&[Err(DENIED)], false),
            (&[Err(GONE)], true),
            (&[Err(IN_USE), Err(GONE)], false),
        ] {
            let (got, asked) = steady(answers, replacing);
            let why = got.unwrap_err();
            assert_eq!(why.kind(), io::ErrorKind::ResourceBusy, "{answers:?}");
            assert!(why.to_string().contains("다시"), "{why}");
            assert_eq!(asked, 5);
        }
    }

    #[test]
    fn a_missing_file_is_missing() {
        let (got, asked) = steady(&[Err(GONE)], false);
        assert_eq!((got.unwrap(), asked), (None, 1));
        // ERROR_PATH_NOT_FOUND, and anything else is said at once
        let (got, asked) = steady(&[Err(123456)], true);
        assert!(got.is_err() && asked == 1);
    }

    #[test]
    fn a_replace_is_seen_by_the_file_it_moves_aside() {
        let t = tempfile::tempdir().unwrap();
        let config = t.path().join("config");
        for name in [
            "config.hdir-bak",
            ".hdir-check-abc123",
            // new content waiting to go in: the target is still there
            ".hdir-abc123",
            // of another file, and not a name hdir makes
            ".hdir-old-more-abc123",
            ".hdir-old-config-x-abc123",
            ".hdir-old-config-abc12",
        ] {
            aged(t.path(), name, 0);
        }
        assert!(!replacing(&config));
        // as `put` names it; it keeps the time of the old file
        let mut name = aside_prefix(config.file_name().unwrap());
        name.push("Ab12Cd");
        assert_eq!(name, ".hdir-old-config-Ab12Cd");
        aged(t.path(), name.to_str().unwrap(), 60 * 60);
        assert!(replacing(&config));
    }

    /// A first add on Windows: the config is missing and the new content is
    /// waiting beside it. That is our own save, not a replace.
    #[test]
    fn our_own_new_content_is_not_taken_for_a_replace() {
        let t = tempfile::tempdir().unwrap();
        let config = t.path().join("config");
        let _new = prepared(&config, b"x", None, false).unwrap();
        let got = steadily(
            &mut |seen| contents_once(&config, seen),
            &|| replacing(&config),
            &|| {},
        );
        assert_eq!(got.unwrap(), None);
    }
    #[test]
    fn a_refused_save_leaves_the_backups_as_they_were() {
        let (_t, root) = home();
        fs::write(&root, "old").unwrap();
        let bak = root.with_file_name("config.bak");
        fs::write(rolling(&bak), "earlier").unwrap();
        // changed at the last moment
        let theirs = || fs::write(&root, "theirs").unwrap();
        let snap = read(&root).unwrap();
        let gate = Gate::default();
        assert!(replace_after(&snap, &bak, b"new", &gate, &theirs).is_err());
        assert_eq!(text(&rolling(&bak)), "earlier");
        assert_eq!(names(root.parent().unwrap()), ["config", "config.bak.1"]);
    }

    /// It runs no command: ssh is asked, and says what it thinks of it.
    #[test]
    fn a_config_that_includes_itself_is_still_checked() {
        let (_t, root) = home();
        fs::write(&root, "Include config\nHost a\n").unwrap();
        let (run, asked) = says(Ran::Failed("Too many recursive includes".into()));
        let why = apply(&root, &run, &Op::Add(fields("web", "w"))).unwrap_err();
        assert!(!asked.lock().unwrap().is_empty());
        assert!(why.contains("이미") && why.contains("recursive"), "{why}");
        assert_eq!(text(&root), "Include config\nHost a\n");
    }
}
