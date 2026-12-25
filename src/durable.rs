//! Getting copies onto the disk (HDIR-351): the calls behind one seam, so the
//! order of flushes, renames and deletes can be tested.
//!
//! - A new copy is only handed on ([`Disk::written`]); it is made permanent
//!   with all the others by one [`Disk::settle`].
//! - A file that is about to replace another gets to the drive before the
//!   rename does ([`Disk::before_replace`]).
//!
//! macOS: `fsync(2)` moves a file's data to the drive and `fcntl(F_FULLFSYNC)`
//! "asks the drive to flush all buffered data to the permanent storage device
//! ... data that had been fsync'd on the same device before is guaranteed to
//! be persisted when this call returns" (fcntl(2)). So each file and folder
//! gets an `fsync`, and the drive is flushed once. Before a replace the order
//! is enough: `F_BARRIERFSYNC`'s operations "are guaranteed to be persisted
//! before any other I/O that would follow the barrier" (HDIR-354; measured on
//! an internal SSD: 2.4 ms a file, not 7.2). Used on APFS only.
//!
//! Linux: writeback is started as each file is written, and settling fsyncs
//! every file and folder: `fsync` reports write errors (`syncfs` did not
//! before Linux 5.8) and does not wait for other programs' data.
//!
//! Windows: `FlushFileBuffers` for every file as it is written, as before.

use std::collections::BTreeSet;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Duration;

/// Sources of a move deleted per flush: at most this many files ...
const BATCH_FILES: usize = 256;
/// ... or this many bytes of copies.
const BATCH_BYTES: u64 = 256 << 20;
/// The list of files waiting for a flush never grows past this.
const WITHIN_FILES: usize = 10_000;

/// What was written and is not yet known to be on the disk.
#[derive(Debug, Default)]
pub struct Unflushed {
    /// New files, by their final names.
    pub files: Vec<PathBuf>,
    /// Folders that got a new entry.
    pub dirs: BTreeSet<PathBuf>,
    /// One open file per device written to, for the drive flush.
    pub anchors: Vec<(u64, File)>,
    pub bytes: u64,
}

impl Unflushed {
    pub fn is_empty(&self) -> bool {
        self.files.is_empty() && self.dirs.is_empty()
    }

    /// What the list holds, for its cap: files and folders.
    pub fn len(&self) -> usize {
        self.files.len() + self.dirs.len()
    }

    /// `path` is a new entry (file, folder or link): its folder has to be
    /// flushed.
    pub fn entry(&mut self, path: &Path) {
        if let Some(p) = path.parent() {
            let p = if p.as_os_str().is_empty() {
                Path::new(".")
            } else {
                p
            };
            if !self.dirs.contains(p) {
                self.dirs.insert(p.to_path_buf());
            }
        }
    }

    /// `path` is a new folder: its entry and its own attributes.
    pub fn folder(&mut self, path: &Path) {
        self.entry(path);
        self.dirs.insert(path.to_path_buf());
    }

    /// The new file `path` holds `bytes` bytes, open as `file`.
    pub fn file(&mut self, path: &Path, file: Option<&File>, bytes: u64) {
        self.entry(path);
        self.files.push(path.to_path_buf());
        self.bytes += bytes;
        #[cfg(unix)]
        if let Some(f) = file {
            use std::os::unix::fs::MetadataExt;
            if let Ok(m) = f.metadata()
                && !self.anchors.iter().any(|(d, _)| *d == m.dev())
                && let Ok(copy) = f.try_clone()
            {
                self.anchors.push((m.dev(), copy));
            }
        }
        #[cfg(not(unix))]
        let _ = file;
    }
}

pub trait Disk: Send + Sync {
    /// The new file `path`, complete and open as `file`.
    fn written(&self, file: &File, path: &Path) -> io::Result<()>;
    /// `file` is about to replace `dest`: a power cut from here on leaves the
    /// old file or the new one, whole. Which one is only settled by
    /// [`Disk::settle`], so nothing else may be deleted before that.
    fn before_replace(&self, file: &File, dest: &Path) -> io::Result<()>;
    /// Everything in `set` is permanent when this returns. Gives up between
    /// two calls once `stop` is set.
    /// Returns the files of `set` it could not flush: gone, links now, or
    /// shut to this user. A move keeps their sources.
    fn settle(&self, set: &Unflushed, stop: &AtomicBool) -> io::Result<Vec<PathBuf>>;
    /// Files written before they are flushed even within one folder.
    fn within(&self) -> usize {
        WITHIN_FILES
    }
    /// `(files, bytes)` a move copies before it flushes and deletes.
    fn batch(&self) -> (usize, u64) {
        (BATCH_FILES, BATCH_BYTES)
    }
}

/// The real calls.
pub struct Real;

/// The file system cannot flush (some network drives): nothing to do about it.
#[cfg(unix)]
fn cannot(e: &io::Error) -> bool {
    matches!(
        e.raw_os_error(),
        Some(c) if c == libc::EINVAL
            || c == libc::ENOSYS
            || c == libc::ENOTTY
            || c == libc::ENOTSUP
            || c == libc::EOPNOTSUPP
    )
}

/// Plain `fsync(2)`: on macOS `File::sync_all` is `F_FULLFSYNC`.
#[cfg(unix)]
fn hand_over(f: &File) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    loop {
        // SAFETY: an open descriptor.
        if unsafe { libc::fsync(f.as_raw_fd()) } == 0 {
            return Ok(());
        }
        let e = io::Error::last_os_error();
        if cannot(&e) {
            return Ok(());
        }
        if e.kind() != io::ErrorKind::Interrupted {
            return Err(e);
        }
    }
}

/// Permanent: `F_FULLFSYNC` on macOS, `fsync` elsewhere.
#[cfg(unix)]
fn full_flush(f: &File) -> io::Result<()> {
    match f.sync_all() {
        Err(e) if cannot(&e) => hand_over(f),
        done => done,
    }
}

/// Whether `f` is on APFS.
#[cfg(target_os = "macos")]
fn on_apfs(f: &File) -> bool {
    use std::os::fd::AsRawFd;
    let mut st = std::mem::MaybeUninit::<libc::statfs>::uninit();
    // SAFETY: the descriptor is open and `st` is written on success.
    if unsafe { libc::fstatfs(f.as_raw_fd(), st.as_mut_ptr()) } != 0 {
        return false;
    }
    // SAFETY: filled by the successful call.
    let kind = unsafe { st.assume_init() }.f_fstypename;
    kind.iter().map(|&c| c as u8).take(5).eq(*b"apfs\0")
}

/// `fsync(2)`, and nothing written later gets to the drive before it.
#[cfg(target_os = "macos")]
fn barrier(f: &File) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    loop {
        // SAFETY: an open descriptor; the argument is ignored.
        if unsafe { libc::fcntl(f.as_raw_fd(), libc::F_BARRIERFSYNC, 0) } != -1 {
            return Ok(());
        }
        let e = io::Error::last_os_error();
        if e.kind() != io::ErrorKind::Interrupted {
            return Err(e);
        }
    }
}

/// `barrier` where it is `kept`, else (or where it is refused) `full`.
#[cfg(any(target_os = "macos", all(test, unix)))]
fn in_order(
    kept: bool,
    barrier: impl FnOnce() -> io::Result<()>,
    full: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    if kept {
        match barrier() {
            Err(e) if cannot(&e) => {}
            done => return done,
        }
    }
    full()
}

impl Disk for Real {
    fn written(&self, file: &File, _path: &Path) -> io::Result<()> {
        #[cfg(target_os = "macos")]
        return hand_over(file);
        #[cfg(target_os = "linux")]
        {
            use std::os::fd::AsRawFd;
            use std::os::unix::fs::PermissionsExt;
            // it could not be opened again to be flushed later
            if file.metadata()?.permissions().mode() & 0o400 == 0 {
                return full_flush(file);
            }
            // SAFETY: an open descriptor. Advisory: a failure costs nothing.
            unsafe {
                libc::sync_file_range(file.as_raw_fd(), 0, 0, libc::SYNC_FILE_RANGE_WRITE);
            }
            Ok(())
        }
        #[cfg(all(unix, not(any(target_os = "macos", target_os = "linux"))))]
        return full_flush(file);
        #[cfg(not(unix))]
        file.sync_all()
    }

    fn before_replace(&self, file: &File, _dest: &Path) -> io::Result<()> {
        #[cfg(target_os = "macos")]
        return in_order(on_apfs(file), || barrier(file), || full_flush(file));
        #[cfg(all(unix, not(target_os = "macos")))]
        return full_flush(file);
        // flushed when it was written
        #[cfg(not(unix))]
        {
            let _ = file;
            Ok(())
        }
    }

    fn settle(&self, set: &Unflushed, stop: &AtomicBool) -> io::Result<Vec<PathBuf>> {
        #[cfg(unix)]
        return settle_unix(set, stop);
        // Windows: every file was flushed when it was written
        #[cfg(not(unix))]
        {
            let _ = (set, stop);
            Ok(Vec::new())
        }
    }
}

/// `path` opened to be flushed; `None`: gone, a link now, or one that may not
/// be opened.
#[cfg(unix)]
fn open_to_flush(path: &Path) -> io::Result<Option<File>> {
    use std::os::unix::fs::OpenOptionsExt;
    let opened = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path);
    match opened {
        Ok(f) => Ok(Some(f)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        // under a file now: a folder copy that was rolled back
        Err(e) if e.kind() == io::ErrorKind::NotADirectory => Ok(None),
        Err(e) if e.raw_os_error() == Some(libc::ELOOP) => Ok(None),
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => Ok(None),
        Err(e) => Err(e),
    }
}

/// A file another program wrote (tar, scp, rsync), opened to be handed to
/// [`Disk::written`]. `None`: not one that can be opened.
#[cfg(unix)]
pub fn open_written(path: &Path) -> io::Result<Option<File>> {
    open_to_flush(path)
}

/// Windows flushes only what is open for writing: a read-only file loses the
/// attribute for the moment of the open.
#[cfg(windows)]
pub fn open_written(path: &Path) -> io::Result<Option<File>> {
    let open = || std::fs::OpenOptions::new().write(true).open(path);
    let opened = match open() {
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            let shut = std::fs::symlink_metadata(path)?.permissions();
            if !shut.readonly() {
                return Ok(None);
            }
            let mut writable = shut.clone();
            #[allow(clippy::permissions_set_readonly_false)]
            writable.set_readonly(false);
            std::fs::set_permissions(path, writable)?;
            let opened = open();
            std::fs::set_permissions(path, shut)?;
            opened
        }
        other => other,
    };
    match opened {
        Ok(f) => Ok(Some(f)),
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => Ok(None),
        Err(e) => Err(e),
    }
}

/// Flushed as it was written ([`Real::written`]), being shut to its owner.
#[cfg(unix)]
fn flushed_when_written(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    cfg!(target_os = "linux")
        && std::fs::symlink_metadata(path)
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o400 == 0)
}

/// Linux reopens the files: an error of the write that nobody has seen yet
/// is reported to the new descriptor too (`errseq_sample` gives 0 for an
/// unseen error), unless the inode has dropped out of the cache.
///
/// Returns the files it could not flush.
#[cfg(unix)]
fn settle_unix(set: &Unflushed, stop: &AtomicBool) -> io::Result<Vec<PathBuf>> {
    use std::os::unix::fs::MetadataExt;
    let stopped = || stop.load(Ordering::Relaxed);
    let mut missed = Vec::new();
    // devices flushed whole, so their files need no call of their own
    #[allow(unused_mut)]
    let mut whole: Vec<u64> = Vec::new();
    #[cfg(target_os = "linux")]
    for (dev, f) in &set.anchors {
        if whole_flush(f)? {
            whole.push(*dev);
        }
    }
    let skip = |p: &Path| {
        !whole.is_empty() && std::fs::symlink_metadata(p).is_ok_and(|m| whole.contains(&m.dev()))
    };
    // macOS flushed each file as it was written
    if cfg!(not(target_os = "macos")) {
        for p in &set.files {
            if stopped() {
                return Ok(missed);
            }
            if skip(p) {
                continue;
            }
            match open_to_flush(p)? {
                Some(f) => full_flush(&f)?,
                None if flushed_when_written(p) => {}
                None => missed.push(p.clone()),
            }
        }
    }
    // devices with folders only (empty folders, links)
    let mut others: Vec<(u64, File)> = Vec::new();
    let mut shut: BTreeSet<&Path> = BTreeSet::new();
    for p in &set.dirs {
        if stopped() {
            return Ok(missed);
        }
        if skip(p) {
            continue;
        }
        // one that may not be read is left: folders were never flushed before
        let Some(f) = open_to_flush(p)? else {
            shut.insert(p);
            continue;
        };
        hand_over(&f)?;
        if cfg!(target_os = "macos") {
            let dev = f.metadata()?.dev();
            if !set.anchors.iter().chain(&others).any(|(d, _)| *d == dev) {
                others.push((dev, f));
            }
        }
    }
    // the drive's cache: once per device, after everything was handed over
    if cfg!(target_os = "macos") {
        // no handle was kept and the folder cannot be opened: the file itself
        let alone = |p: &&PathBuf| p.parent().is_some_and(|d| shut.contains(d));
        for p in set.files.iter().filter(alone) {
            if stopped() {
                return Ok(missed);
            }
            let Ok(dev) = std::fs::symlink_metadata(p).map(|m| m.dev()) else {
                continue; // gone
            };
            if set.anchors.iter().chain(&others).any(|(d, _)| *d == dev) {
                continue;
            }
            match open_to_flush(p)? {
                Some(f) => others.push((dev, f)),
                None => missed.push(p.clone()),
            }
        }
        for (_, f) in set.anchors.iter().chain(&others) {
            if stopped() {
                return Ok(missed);
            }
            full_flush(f)?;
        }
    }
    Ok(missed)
}

/// Flush the whole file system of `f` with one `syncfs`, where that is known
/// to report write errors (Linux 5.8) and to reach the disk (not FUSE, not a
/// network drive, not FAT). `false`: flush file by file.
#[cfg(target_os = "linux")]
fn whole_flush(f: &File) -> io::Result<bool> {
    use std::os::fd::AsRawFd;
    let mut st = std::mem::MaybeUninit::<libc::statfs>::uninit();
    // SAFETY: the descriptor is open and `st` is written on success.
    if unsafe { libc::fstatfs(f.as_raw_fd(), st.as_mut_ptr()) } != 0 {
        return Ok(false);
    }
    // SAFETY: filled by the successful call.
    let kind = unsafe { st.assume_init() }.f_type as u64;
    if !syncfs_will_do(kind, &kernel_release()) {
        return Ok(false);
    }
    // SAFETY: an open descriptor.
    if unsafe { libc::syncfs(f.as_raw_fd()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // and the drive's cache
    full_flush(f)?;
    Ok(true)
}

#[cfg(target_os = "linux")]
fn kernel_release() -> String {
    std::fs::read_to_string("/proc/sys/kernel/osrelease").unwrap_or_default()
}

#[cfg(any(target_os = "linux", test))]
fn syncfs_will_do(fs_type: u64, release: &str) -> bool {
    const EXT: u64 = 0xEF53;
    const XFS: u64 = 0x5846_5342;
    const BTRFS: u64 = 0x9123_683E;
    const F2FS: u64 = 0xF2F5_2010;
    let mut parts = release.split(['.', '-']).map(|n| n.trim().parse::<u32>());
    let (Some(Ok(major)), Some(Ok(minor))) = (parts.next(), parts.next()) else {
        return false;
    };
    matches!(fs_type, EXT | XFS | BTRFS | F2FS) && (major, minor) >= (5, 8)
}

/// [`Disk::settle`] on its own thread, so a cancel is heard while it runs.
/// `None`: given up because of a cancel asked for during the flush (one
/// asked for before it does not stop it).
pub fn settle(
    disk: Arc<dyn Disk>,
    set: Unflushed,
    cancelled: &dyn Fn() -> bool,
) -> io::Result<Option<Vec<PathBuf>>> {
    let before = cancelled();
    let stop = Arc::new(AtomicBool::new(false));
    let (tx, rx) = mpsc::channel();
    let flag = Arc::clone(&stop);
    std::thread::Builder::new()
        .name("flush".into())
        .spawn(move || {
            let _ = tx.send(disk.settle(&set, &flag));
        })?;
    loop {
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(done) => return done.map(Some),
            Err(RecvTimeoutError::Timeout) => {
                if !before && cancelled() {
                    stop.store(true, Ordering::Relaxed);
                    return Ok(None);
                }
            }
            Err(RecvTimeoutError::Disconnected) => {
                return Err(io::Error::other("flush thread stopped"));
            }
        }
    }
}

#[cfg(test)]
thread_local! {
    static OVERRIDE: std::cell::RefCell<Option<Arc<dyn Disk>>> =
        const { std::cell::RefCell::new(None) };
}

/// The disk copies go through.
pub fn disk() -> Arc<dyn Disk> {
    #[cfg(test)]
    if let Some(d) = OVERRIDE.with(|o| o.borrow().clone()) {
        return d;
    }
    Arc::new(Real)
}

/// Run `f` with `disk` in place of the real one, on this thread.
#[cfg(test)]
pub fn with_disk<R>(disk: Arc<dyn Disk>, f: impl FnOnce() -> R) -> R {
    OVERRIDE.with(|o| *o.borrow_mut() = Some(disk));
    let r = f();
    OVERRIDE.with(|o| *o.borrow_mut() = None);
    r
}

/// What [`with_disk`] set on this thread, for a thread it starts.
#[cfg(test)]
pub fn replaced() -> Option<Arc<dyn Disk>> {
    OVERRIDE.with(|o| o.borrow().clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn syncfs_only_where_it_reports_errors_and_reaches_the_disk() {
        for fs in [0xEF53, 0x5846_5342, 0x9123_683E, 0xF2F5_2010] {
            assert!(syncfs_will_do(fs, "5.8.0\n"), "{fs:x}");
            assert!(syncfs_will_do(fs, "7.0.14-linuxkit"));
            assert!(!syncfs_will_do(fs, "5.4.0-100-generic"), "{fs:x}");
            assert!(!syncfs_will_do(fs, ""));
        }
        // FUSE, NFS, CIFS, FAT, exFAT, overlay
        for fs in [
            0x6573_5546,
            0x6969,
            0xFF53_4D42,
            0x4d44,
            0x2011_BAB0,
            0x794c_7630,
        ] {
            assert!(!syncfs_will_do(fs, "6.1.0"), "{fs:x}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn the_real_calls_settle_files_folders_and_what_is_gone() {
        let t = tempfile::tempdir().unwrap();
        let file = t.path().join("한글 it's \"q\"");
        std::fs::write(&file, "x").unwrap();
        let mut set = Unflushed::default();
        let open = File::open(&file).unwrap();
        Real.written(&open, &file).unwrap();
        Real.before_replace(&open, &file).unwrap();
        set.file(&file, Some(&open), 1);
        set.file(&t.path().join("gone"), None, 0);
        set.folder(&t.path().join("no such folder"));
        Real.settle(&set, &AtomicBool::new(false)).unwrap();
        assert_eq!(set.anchors.len(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn a_barrier_is_enough_before_a_replace_only_where_it_is_kept() {
        let refused = || Err(io::Error::from_raw_os_error(libc::ENOTSUP));
        let broken = || Err(io::Error::from_raw_os_error(libc::EIO));
        type Answer = fn() -> io::Result<()>;
        let cases: [(bool, Answer, &[&str], bool); 4] = [
            (true, || Ok(()), &["barrier"], true),
            (false, || Ok(()), &["full"], true),
            (true, refused, &["barrier", "full"], true),
            // a write error is one: no second call may hide it
            (true, broken, &["barrier"], false),
        ];
        for (kept, answer, calls, ok) in cases {
            let made = std::cell::RefCell::new(Vec::new());
            let barrier = || {
                made.borrow_mut().push("barrier");
                answer()
            };
            let full = || {
                made.borrow_mut().push("full");
                Ok(())
            };
            assert_eq!(in_order(kept, barrier, full).is_ok(), ok, "{calls:?}");
            assert_eq!(*made.borrow(), calls);
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn apfs_takes_the_barrier() {
        let t = tempfile::tempdir().unwrap();
        let mut file = File::create(t.path().join("f")).unwrap();
        io::Write::write_all(&mut file, b"x").unwrap();
        assert!(on_apfs(&file), "TMPDIR has to be on APFS for this test");
        barrier(&file).unwrap();
        assert!(!on_apfs(&File::open("/dev/null").unwrap()));
    }

    /// No handle was kept, and the folder may be written to but not read:
    /// nothing else would flush the drive the file is on.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_file_whose_drive_nothing_flushes_is_flushed_itself_or_named() {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &Path, m| {
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(m)).unwrap();
        };
        let t = tempfile::tempdir().unwrap();
        let shut = t.path().join("shut");
        std::fs::create_dir(&shut).unwrap();
        let (open, closed) = (shut.join("open"), shut.join("closed"));
        for f in [&open, &closed] {
            std::fs::write(f, "x").unwrap();
        }
        mode(&closed, 0o000);
        mode(&shut, 0o300);
        let settled = |files: &[&PathBuf]| {
            let mut set = Unflushed::default();
            for f in files {
                set.file(f, None, 1);
            }
            Real.settle(&set, &AtomicBool::new(false))
        };
        let (one, both) = (settled(&[&closed]), settled(&[&open, &closed]));
        mode(&shut, 0o700);
        assert_eq!(one.unwrap(), [closed]);
        assert!(both.unwrap().is_empty());
    }

    /// A folder copy that was rolled back: its path is the old file again.
    #[cfg(unix)]
    #[test]
    fn what_a_rolled_back_copy_left_in_the_list_is_no_error() {
        let t = tempfile::tempdir().unwrap();
        let file = t.path().join("x");
        std::fs::write(&file, "the original").unwrap();
        let mut set = Unflushed::default();
        set.folder(&file.join("sub"));
        set.file(&file.join("f"), None, 1);
        set.file(&t.path().join("gone"), None, 1);
        let missed = Real.settle(&set, &AtomicBool::new(false)).unwrap();
        if cfg!(target_os = "linux") {
            assert_eq!(missed, [file.join("f"), t.path().join("gone")]);
        }
    }

    /// Read through another user's group bits, a copy may be shut to its
    /// new owner.
    #[cfg(unix)]
    #[test]
    fn a_copy_its_owner_cannot_open_is_no_error() {
        use std::os::unix::fs::PermissionsExt;
        let t = tempfile::tempdir().unwrap();
        let (file, dir) = (t.path().join("f"), t.path().join("d"));
        std::fs::write(&file, "x").unwrap();
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("in"), "x").unwrap();
        let mut set = Unflushed::default();
        set.file(&file, Some(&File::open(&file).unwrap()), 1);
        set.file(&dir.join("in"), None, 1);
        let mode =
            |p: &Path, m| std::fs::set_permissions(p, std::fs::Permissions::from_mode(m)).unwrap();
        mode(&file, 0o040);
        mode(&dir, 0o600);
        let done = Real.settle(&set, &AtomicBool::new(false));
        mode(&dir, 0o700);
        // the file mode 040 was flushed as it was written; the other one
        // cannot be looked at (macOS flushed every file as it was written)
        let missed = done.unwrap();
        if cfg!(target_os = "linux") {
            assert_eq!(missed, [dir.join("in")]);
        }
    }
}
