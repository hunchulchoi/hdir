//! What the records in `log/` of the config folder share (the failure log and
//! the operation journal): one line a record, in a file of this user's alone,
//! changed under a lock, never through a link, written on a thread of its own.

use std::fs::{File, OpenOptions, TryLockError};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, SyncSender};
use std::time::{Duration, Instant, SystemTime};

use crate::file_lock::FileLock;

/// The folder of the records, in the config folder.
pub fn folder(config_dir: &Path) -> PathBuf {
    config_dir.join("log")
}

/// The lines of `bytes`, each with its line break: they are written back as
/// they are, text or not.
pub fn byte_lines(bytes: &[u8]) -> impl DoubleEndedIterator<Item = &[u8]> {
    bytes.split_inclusive(|&b| b == b'\n')
}

/// The newest of the lines `keep` takes: at most `lines` of them, of `size`
/// bytes in all, each with its line break.
pub fn newest(bytes: &[u8], keep: impl Fn(&[u8]) -> bool, lines: usize, size: usize) -> Vec<u8> {
    let mut used = 0;
    let mut kept: Vec<&[u8]> = byte_lines(bytes)
        .rev()
        .filter(|l| keep(l))
        .take(lines)
        .take_while(|l| {
            used += l.len() + usize::from(!l.ends_with(b"\n"));
            used <= size
        })
        .collect();
    kept.reverse();
    let mut out = Vec::new();
    for line in kept {
        out.extend_from_slice(line);
        if !line.ends_with(b"\n") {
            out.push(b'\n');
        }
    }
    out
}

const LOCK_WAIT: Duration = Duration::from_secs(5);

/// The end of `file`, at most `max` of it, from the start of a line.
fn tail(file: &mut File, max: u64) -> io::Result<Vec<u8>> {
    let len = file.metadata()?.len();
    tail_to(file, len, max)
}

/// [`tail`] of the first `len` bytes.
pub fn tail_to(file: &mut File, len: u64, max: u64) -> io::Result<Vec<u8>> {
    let from = len.saturating_sub(max);
    file.seek(SeekFrom::Start(from))?;
    let mut bytes = Vec::new();
    file.take(len - from).read_to_end(&mut bytes)?;
    let skip = match bytes.iter().position(|&b| b == b'\n') {
        Some(at) if from > 0 => at + 1,
        _ if from > 0 => bytes.len(),
        _ => 0,
    };
    bytes.drain(..skip);
    Ok(bytes)
}

/// The folder of the record, when it is a folder of its own: not a link.
fn own_folder(config_dir: &Path) -> io::Result<PathBuf> {
    let base = crate::config::real_dir(config_dir).map_err(io::Error::other)?;
    let dir = folder(&base);
    match std::fs::symlink_metadata(&dir) {
        Ok(m) if !m.is_dir() => Err(io::Error::other("not a folder")),
        _ => Ok(dir),
    }
}

/// [`own_folder`] to change what is in it.
fn folder_to_write(config_dir: &Path) -> io::Result<PathBuf> {
    let dir = own_folder(config_dir)?;
    // SAFETY: geteuid has no preconditions and cannot fail.
    #[cfg(unix)]
    may_write_below(&dir, unsafe { libc::geteuid() }, |folder| {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(folder).map(|m| (m.uid(), m.mode()))
    })?;
    Ok(dir)
}

/// How much of the file a look took in, and how to tell that it is still the
/// same file.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Snapshot {
    /// Bytes up to the end of the last whole line.
    len: u64,
    head: u64,
    tail: u64,
    /// The inode (unix): a rewrite makes a new one.
    id: u64,
}

/// The bytes a look at the beginning and the end compares.
const PRINT: u64 = 64 * 1024;

fn hash_at(file: &mut File, from: u64, len: u64) -> io::Result<u64> {
    use std::hash::{DefaultHasher, Hasher};
    file.seek(SeekFrom::Start(from))?;
    let mut bytes = Vec::new();
    file.take(len).read_to_end(&mut bytes)?;
    let mut h = DefaultHasher::new();
    h.write(&bytes);
    Ok(h.finish())
}

/// The first `len` bytes of `file`.
fn print_of(file: &mut File, len: u64) -> io::Result<Snapshot> {
    #[cfg(unix)]
    let id = std::os::unix::fs::MetadataExt::ino(&file.metadata()?);
    // Windows has no inode here: a file rewritten by another hdir is only
    // told by its length and its two ends.
    #[cfg(not(unix))]
    let id = 0;
    let part = len.min(PRINT);
    Ok(Snapshot {
        len,
        head: hash_at(file, 0, part)?,
        tail: hash_at(file, len - part, part)?,
        id,
    })
}

fn snapshot(file: &mut File, len: u64) -> io::Result<Snapshot> {
    let from = len.saturating_sub(PRINT);
    file.seek(SeekFrom::Start(from))?;
    let mut end = Vec::new();
    file.take(len - from).read_to_end(&mut end)?;
    let whole = match end.iter().rposition(|&b| b == b'\n') {
        Some(at) => from + at as u64 + 1,
        // one unfinished line, or one longer than this looks
        None if from == 0 => 0,
        None => len,
    };
    print_of(file, whole)
}

/// Change the record with other hdir held off: `change` gives the new text,
/// or `None` to leave the file as it is. The file is never deleted (Windows
/// keeps a deleted file that someone has open in the way). Blocking.
pub fn rewrite(
    config_dir: &Path,
    name: &str,
    lock_name: &str,
    change: impl FnOnce(&mut File) -> io::Result<Option<Vec<u8>>>,
) -> io::Result<bool> {
    let dir = folder_to_write(config_dir)?;
    if !dir.is_dir() {
        return Ok(false);
    }
    let _lock = lock(&dir, lock_name, LOCK_WAIT)?;
    let path = dir.join(name);
    match std::fs::symlink_metadata(&path) {
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    }
    let mut file = open_own(&path, OpenOptions::new().read(true).write(true))?;
    let text = change(&mut file)?;
    drop(file);
    let Some(text) = text else {
        return Ok(false);
    };
    crate::config::write_atomic_bytes(&path, &text).map_err(io::Error::other)?;
    Ok(true)
}

/// Take the newest line `is` picks out of the file; `false`: none is there.
/// Blocking.
pub fn remove_line(
    config_dir: &Path,
    name: &str,
    lock_name: &str,
    is: impl Fn(&[u8]) -> bool,
) -> io::Result<bool> {
    rewrite(config_dir, name, lock_name, |file| {
        // the whole file: what is not read for the list stays too
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        let mut lines: Vec<&[u8]> = byte_lines(&bytes).collect();
        let Some(at) = lines.iter().rposition(|l| is(l)) else {
            return Ok(None);
        };
        lines.remove(at);
        Ok(Some(lines.concat()))
    })
}

/// The end of the file as it is now, at most `max` of it, and the look at it.
/// Blocking.
pub fn read_text(config_dir: &Path, name: &str, max: u64) -> io::Result<(Snapshot, String)> {
    let dir = own_folder(config_dir)?;
    let mut f =
        crate::platform::open_source(&dir.join(name))?.ok_or_else(|| io::Error::other("a link"))?;
    if !f.metadata()?.is_file() {
        return Err(io::Error::other("not a file"));
    }
    // (first: what is written meanwhile must not count as seen)
    let len = f.metadata()?.len();
    let seen = snapshot(&mut f, len)?;
    let bytes = tail_to(&mut f, len, max)?;
    Ok((seen, String::from_utf8_lossy(&bytes).into_owned()))
}

/// Throw away what was in the file at the look `seen`; what was written since
/// stays. `false`: the file was rewritten in between, so nothing is taken.
/// Blocking.
pub fn clear_seen(
    config_dir: &Path,
    name: &str,
    lock_name: &str,
    seen: &Snapshot,
    whole: impl Fn(&[u8]) -> bool,
    keep: impl Fn(&[u8]) -> bool,
) -> io::Result<bool> {
    let mut other = false;
    rewrite(config_dir, name, lock_name, |file| {
        if file.metadata()?.len() < seen.len || print_of(file, seen.len)? != *seen {
            other = true;
            return Ok(None);
        }
        file.seek(SeekFrom::Start(0))?;
        let mut before = Vec::new();
        std::io::Read::by_ref(file)
            .take(seen.len)
            .read_to_end(&mut before)?;
        let mut left: Vec<u8> = Vec::new();
        for line in byte_lines(&before).filter(|l| keep(l)) {
            left.extend_from_slice(line);
            if !line.ends_with(b"\n") {
                left.push(b'\n');
            }
        }
        file.seek(SeekFrom::Start(seen.len))?;
        let mut rest = Vec::new();
        file.read_to_end(&mut rest)?;
        // what a crash left (nobody is writing: the lock is held)
        if !rest.contains(&b'\n') && !whole(&rest) {
            rest.clear();
        }
        left.append(&mut rest);
        Ok(Some(left))
    })?;
    Ok(!other)
}

/// Open a plain file of this user's alone, made if it is not there; a link
/// is not followed.
fn open_own(path: &Path, options: &mut OpenOptions) -> io::Result<File> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options.create(true).open(path)?;
    let meta = file.metadata()?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(io::Error::other("a link"));
        }
    }
    if !meta.is_file() {
        return Err(io::Error::other("not a file"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o777 != 0o600 {
            file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
    }
    Ok(file)
}

/// Held while the file is changed; let go when it is dropped.
pub fn lock(dir: &Path, name: &str, wait: Duration) -> io::Result<FileLock> {
    let file = FileLock::new(open_own(
        &dir.join(name),
        OpenOptions::new().read(true).write(true),
    )?);
    let begun = Instant::now();
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(TryLockError::Error(e)) => return Err(e),
            Err(TryLockError::WouldBlock) if begun.elapsed() >= wait => {
                return Err(io::ErrorKind::WouldBlock.into());
            }
            Err(TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(5)),
        }
    }
}

/// Whether hdir of user `euid` writes the record, given the owner and mode
/// of its folder and every folder above. Root (`sudo hdir` with the user's
/// home) only does where nobody else can swap a folder for a link: all are
/// root's, and others may not write there unless the folder is sticky. (The
/// user could not append to what root left in theirs, either.)
pub fn may_record(euid: u32, folders: impl IntoIterator<Item = (u32, u32)>) -> bool {
    euid != 0
        || folders
            .into_iter()
            .all(|(owner, mode)| owner == 0 && (mode & 0o022 == 0 || mode & 0o1000 != 0))
}

/// [`may_record`] for `config_dir`, as `stat` tells its folders' owner and
/// mode.
#[cfg(unix)]
pub fn may_write_below(
    config_dir: &Path,
    euid: u32,
    stat: impl Fn(&Path) -> io::Result<(u32, u32)>,
) -> io::Result<()> {
    let mut folders = Vec::new();
    for folder in std::path::absolute(config_dir)?.ancestors() {
        match stat(folder) {
            Ok(f) => folders.push(f),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    if !may_record(euid, folders) {
        return Err(io::Error::other("a folder others can write in"));
    }
    Ok(())
}

/// The folder, made for this user alone.
fn make_folder(config_dir: &Path) -> io::Result<PathBuf> {
    let dir = folder_to_write(config_dir)?;
    crate::config::make_cache_dir(&dir).map_err(io::Error::other)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let opened = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(&dir)?;
        if opened.metadata()?.permissions().mode() & 0o777 != 0o700 {
            opened.set_permissions(std::fs::Permissions::from_mode(0o700))?;
        }
    }
    Ok(dir)
}

/// The lines the file had at the size it was left with: while the size is
/// that, nobody else wrote and they need not be counted.
#[derive(Default)]
pub struct Counted {
    pub size: u64,
    pub lines: usize,
    /// Times the file was read to count.
    #[cfg(test)]
    pub reads: usize,
}

/// Which file a record is in and when it is cut back.
pub struct Rules<'a> {
    pub file: &'a str,
    pub lock: &'a str,
    /// Cut back when there are more lines than this, or more bytes.
    pub max_lines: usize,
    pub max_size: u64,
    pub max_read: u64,
    /// Is there something else in the file that must go (too old)?
    pub stale: &'a dyn Fn(&mut File) -> bool,
    /// What is kept of the file's end.
    pub trim: &'a dyn Fn(&[u8]) -> Vec<u8>,
}

/// Add `line` (with its line break), with other hdir doing the same.
/// Blocking.
pub fn append(
    config_dir: &Path,
    rules: &Rules,
    line: &str,
    wait: Duration,
    counted: &mut Counted,
) -> io::Result<()> {
    let dir = make_folder(config_dir)?;
    let _lock = lock(&dir, rules.lock, wait)?;
    let path = dir.join(rules.file);
    let mut file = open_own(&path, OpenOptions::new().read(true).append(true))?;
    let before = file.metadata()?.len();
    let mut text = line.to_string();
    // a line cut off by a crash must not take this one with it
    if before > 0 {
        let mut last = [0];
        file.seek(SeekFrom::End(-1))?;
        file.read_exact(&mut last)?;
        if last != *b"\n" {
            text.insert(0, '\n');
        }
    }
    file.write_all(text.as_bytes())?;
    let size = file.metadata()?.len();
    let mut lines = if before == 0 {
        1
    } else if before == counted.size {
        counted.lines + 1
    } else {
        #[cfg(test)]
        {
            counted.reads += 1;
        }
        // what a crash in the middle of a cut left
        crate::restore::sweep_folder(&dir, rules.file, SystemTime::now());
        byte_lines(&tail(&mut file, rules.max_read)?).count()
    };
    let mut left = size;
    if size > rules.max_size || lines > rules.max_lines || (rules.stale)(&mut file) {
        let kept = (rules.trim)(&tail(&mut file, rules.max_read)?);
        drop(file);
        crate::config::write_atomic_bytes(&path, &kept).map_err(io::Error::other)?;
        (left, lines) = (kept.len() as u64, byte_lines(&kept).count());
    }
    (counted.size, counted.lines) = (left, lines);
    Ok(())
}

/// What the writing thread is given.
pub enum Message<J> {
    Job(J),
    /// So many had no room since the last one was written.
    Dropped(usize),
}

/// A thread that takes jobs in order, at most `queue` of them waiting.
pub fn worker<J: Send + 'static>(
    name: &str,
    queue: usize,
    pending: &Arc<AtomicUsize>,
    dropped: &Arc<AtomicUsize>,
    mut work: impl FnMut(Message<J>) + Send + 'static,
) -> Option<SyncSender<J>> {
    let (send, receive) = mpsc::sync_channel::<J>(queue);
    let pending = Arc::clone(pending);
    let dropped = Arc::clone(dropped);
    std::thread::Builder::new()
        .name(name.into())
        .spawn(move || {
            let mut next = receive.recv().ok();
            while let Some(job) = next {
                work(Message::Job(job));
                next = receive.try_recv().ok();
                // there is room again: say what did not fit
                if next.is_none() {
                    let n = dropped.swap(0, Ordering::SeqCst);
                    if n > 0 {
                        work(Message::Dropped(n));
                    }
                }
                pending.fetch_sub(1, Ordering::SeqCst);
                next = next.or_else(|| receive.recv().ok());
            }
        })
        .ok()?;
    Some(send)
}

/// Give `job` to the thread without waiting for room.
pub fn send<J>(to: &SyncSender<J>, job: J, pending: &AtomicUsize, dropped: &AtomicUsize) {
    pending.fetch_add(1, Ordering::SeqCst);
    // (a full queue: the folder does not answer, this one is only counted)
    if to.try_send(job).is_err() {
        dropped.fetch_add(1, Ordering::SeqCst);
        pending.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Wait (at most `max`) until nothing is left to write; `false`: not yet.
pub fn wait_for(pending: &AtomicUsize, max: Duration) -> bool {
    let begun = Instant::now();
    while pending.load(Ordering::SeqCst) > 0 {
        if begun.elapsed() >= max {
            return false;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    true
}
