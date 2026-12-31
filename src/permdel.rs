//! Delete files and folders for good, skipping the trash (Shift+F8).
//!
//! No UI here: the caller (a job worker) hands over the exact paths the user
//! confirmed and what each one was then ([`Target`]), and gets back what was
//! deleted and what was not ([`Report`]). Nothing here runs on the UI thread.
//!
//! # Safety rules
//! - A link (symlink, Windows junction) is removed as a link; what it points
//!   to is never touched or entered. On Unix the item is removed through
//!   the folder it is in, opened once ([`remove_at`]): its identity is
//!   checked again on what was opened, and a folder is emptied through
//!   `openat(O_NOFOLLOW)` / `unlinkat`, so a folder swapped for a link
//!   after the checks cannot send the delete elsewhere. What is left: a file
//!   or a link is checked (`fstatat`) and then unlinked by name, so another
//!   entry renamed into that name in the same folder in between is removed
//!   instead (no link is followed, and it needs write access to that
//!   folder); the same holds for the final removal of the emptied folder,
//!   where only an empty folder can be hit. A folder deeper than
//!   [`MAX_DEPTH`] levels is not emptied (one open folder and one stack
//!   frame per level).
//!   An entry `readdir` says is not a folder is unlinked without that look
//!   (on Linux `unlinkat` without `AT_REMOVEDIR` never takes a folder, so no
//!   folder is removed unchecked; if one is there by then, it gets the look
//!   after all. As root outside Linux every entry is looked at first).
//!   On Windows a folder is opened once without following it, and must be the
//!   confirmed item on that handle; everything below is opened by name
//!   relative to the handle of the folder it is in and never followed
//!   (`permdel/win.rs`, after `std::fs::remove_dir_all`). A link, junction or
//!   mount point inside is deleted as an entry, never entered; a folder with
//!   another kind of reparse point (OneDrive and other cloud placeholders) is
//!   a folder like any other. Opening relative to a handle guards against a
//!   folder swapped on the way on a local volume. On a network share the
//!   server resolves names by path: the exposure there is that of
//!   `std::fs::remove_dir_all`, which was used before. A file or a
//!   link confirmed by itself is checked on its path and then removed, so
//!   another one renamed into that name in between is removed instead.
//! - Before each top-level item is deleted it is looked at again
//!   (`symlink_metadata`): if it is no longer the kind the user confirmed
//!   (a file replaced by a folder, a folder by a link, ...) it is left alone.
//!   The identity (device and inode, or volume and file index) and the
//!   resolved folder it is in are recorded when the dialog opens
//!   ([`record_of`]) and compared again, so a folder replaced by another one,
//!   or a link such as `current` pointed elsewhere, is refused. A target
//!   without a record is refused. The creation time is recorded too where the
//!   system gives one, since an inode number can be reused by a newer file;
//!   where it does not, a reused number is not told apart. The record is of
//!   the disk when the dialog opened: the app compares it with what the
//!   panel's listing said ([`Target::listing_stale`]).
//! - A filesystem or drive root, the home folder and every folder above it are
//!   refused ([`protected`]), judged on the resolved paths as well as on the
//!   written ones. Without a known home folder nothing is deleted.
//! - On Unix a folder that holds another filesystem (a mount point) anywhere
//!   inside, or is one itself, is refused as a whole before anything is removed
//!   from it, because `remove_dir_all` would otherwise empty the mounted disk.
//!   The device number of each folder is compared with the top folder's. On
//!   Linux the mount table (`/proc/self/mountinfo`) is read too, because a
//!   bind mount of the same filesystem has the same number: a folder with a
//!   mount point at or under it is refused, and so is every folder when the
//!   table cannot be read. A folder that cannot be listed, or an entry whose
//!   type or device cannot be read, refuses the target before anything is
//!   removed.
//!   Windows has no such check: a volume mount point is a reparse point that is
//!   removed as a link.
//! - Windows read-only files and folders are deleted too; when a delete fails
//!   the read-only attribute that was cleared for it is put back.
//!
//! # Speed, progress and cancel
//! - Windows, a share or mapped drive: each file is a few round trips, so up
//!   to 8 files of one folder are deleted at a time. A local disk is emptied
//!   one file at a time.
//! - Unix: one at a time everywhere (the kernel holds the folder's lock over
//!   each unlink); a plain file costs one call, not two.
//! - The entries removed inside the current folder are counted and told to
//!   the caller as it goes.
//! - A cancel is looked at between entries, also inside a folder and by
//!   every thread. A folder it stops part way counts as cancelled and partly
//!   deleted, not as failed; the targets after it are left alone.

use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

use crate::panel::EntryKind;

#[cfg(any(windows, test))]
mod listing;
mod walk;
#[cfg(windows)]
mod win;

/// Remove the folder that `hold` is open on, not what is at its `path` by then
/// (unless `hold` is of no use any longer and that still is `id`). `let_go` is
/// called when it is empty and held in its place no longer.
#[cfg(windows)]
pub(crate) fn remove_held(
    hold: fs::File,
    path: &Path,
    id: Option<FileId>,
    let_go: &dyn Fn(),
) -> io::Result<()> {
    win::remove_held(hold, path, id, let_go)
}

/// What tells the folder `f` is open on from others, if anything does.
#[cfg(windows)]
pub(crate) fn id_of(f: &fs::File) -> Option<FileId> {
    win::id_of(f)
}
use walk::Watch;

/// What a panel entry was when the user confirmed the delete.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Anything that is neither a folder nor a link (regular files, FIFOs,
    /// OneDrive placeholder files, ...).
    File,
    /// A real folder (not a link to one).
    Dir,
    /// A symlink or Windows junction, whatever it points to.
    Link,
}

impl Kind {
    /// The kind of a panel entry; `None` for `..`.
    pub fn of_entry(k: &EntryKind) -> Option<Kind> {
        match k {
            EntryKind::Parent => None,
            EntryKind::Dir => Some(Kind::Dir),
            EntryKind::File => Some(Kind::File),
            EntryKind::Symlink { .. } => Some(Kind::Link),
        }
    }

    /// The kind of what `m` (from `symlink_metadata`) describes. Uses the same
    /// test as the panel listing (`is_symlink`, which is true for Windows
    /// junctions too), so what the panel showed is what is checked here.
    pub fn of_meta(m: &fs::Metadata) -> Kind {
        let t = m.file_type();
        if t.is_symlink() {
            Kind::Link
        } else if t.is_dir() {
            Kind::Dir
        } else {
            Kind::File
        }
    }

    fn label(self) -> &'static str {
        match self {
            Kind::File => crate::i18n::t("파일", "file"),
            Kind::Dir => crate::i18n::t("폴더", "folder"),
            Kind::Link => crate::i18n::t("링크", "link"),
        }
    }
}

/// One item to delete: its exact path and what it was when confirmed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub path: PathBuf,
    pub kind: Kind,
    /// What the item was when the dialog opened (see [`record_of`]). Without
    /// it nothing is deleted: there is no way to know it is the same item.
    /// `Err`: why [`record_of`] failed, `None` when it was never asked.
    pub record: Result<Record, Option<String>>,
    /// The panel's listing no longer matched the item when the records were
    /// taken (see the app): refused with a request to refresh.
    pub listing_stale: bool,
}

/// The identity of an item and the folder it was in, both taken when the
/// delete dialog opened. Deleting compares them again just before removing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    pub id: FileId,
    /// The folder part of the path with every link resolved.
    pub parent: PathBuf,
    /// When the item was created, where the system says (a recycled inode
    /// number does not carry the old creation time along).
    pub created: Option<std::time::SystemTime>,
}

/// What a folder holds, as far as [`Probe::list`] could tell.
#[derive(Debug)]
pub struct DirItem {
    pub path: PathBuf,
    /// Whether it is a real folder (a link is not); `Err` when its type
    /// could not be read.
    pub is_dir: io::Result<bool>,
}

/// The mount points of the system, when it can tell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mounts {
    /// This system has no such list to look at (not Linux).
    NotApplicable,
    /// The mount points as raw path bytes.
    Table(Vec<Vec<u8>>),
    /// The list exists but could not be read or understood.
    Failed(String),
}

/// Why a path may never be deleted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// Not an absolute path with a name (empty, relative, `..`, `.`).
    Invalid,
    /// A filesystem or drive root.
    Root,
    /// The home folder itself.
    Home,
    /// A folder the home folder is inside of.
    AboveHome,
    /// A folder of the operating system (see [`system_folders`]).
    System,
}

impl Refusal {
    pub fn message(self) -> String {
        match self {
            Refusal::Invalid => {
                crate::tr!("삭제 거부: 알 수 없는 경로", "Refused: not a usable path")
            }
            Refusal::Root => crate::tr!(
                "삭제 거부: 드라이브나 파일 시스템의 루트",
                "Refused: a drive or filesystem root"
            ),
            Refusal::Home => crate::tr!("삭제 거부: 홈 폴더", "Refused: the home folder"),
            Refusal::AboveHome => crate::tr!(
                "삭제 거부: 홈 폴더가 들어 있는 폴더",
                "Refused: a folder that holds the home folder"
            ),
            Refusal::System => crate::tr!(
                "시스템 폴더는 영구 삭제할 수 없음",
                "System folders cannot be deleted permanently"
            ),
        }
    }
}

/// Whether `path` must not be deleted, given the home folder spelled as
/// many ways as are known (`homes`: as written and resolved). Pure: the
/// caller resolves the paths. Components are compared case-insensitively on
/// Windows (and `\\?\C:\` equals `C:\`), exactly elsewhere.
pub fn protected(path: &Path, homes: &[PathBuf]) -> Option<Refusal> {
    if path
        .components()
        .any(|c| matches!(c, Component::CurDir | Component::ParentDir))
        || !path.has_root()
    {
        return Some(Refusal::Invalid);
    }
    // only a prefix and a root: `/`, `C:\`, `\\?\C:\`, `\\server\share\`
    if path.file_name().is_none() {
        return Some(Refusal::Root);
    }
    let mine: Vec<OsString> = path.components().map(key).collect();
    for h in homes {
        let theirs: Vec<OsString> = h.components().map(key).collect();
        if mine.len() <= theirs.len() && mine[..] == theirs[..mine.len()] {
            return Some(if mine.len() == theirs.len() {
                Refusal::Home
            } else {
                Refusal::AboveHome
            });
        }
    }
    None
}

/// The folders of the operating system that are never deleted themselves.
/// What is inside them is not covered (an app in `/Applications`).
#[cfg(unix)]
pub fn system_folders() -> Vec<PathBuf> {
    [
        "/bin",
        "/sbin",
        "/usr",
        "/etc",
        "/lib",
        "/lib32",
        "/lib64",
        "/libx32",
        "/boot",
        "/dev",
        "/proc",
        "/sys",
        "/run",
        "/var",
        "/opt",
        "/srv",
        "/snap",
        "/root",
        "/usr/local",
        "/usr/bin",
        "/usr/lib",
        "/usr/share",
        "/usr/sbin",
        "/var/lib",
        "/System",
        "/Library",
        "/Applications",
        "/private",
        "/private/etc",
        "/private/var",
        "/private/tmp",
        "/tmp",
        "/home",
        "/Users",
        "/cores",
        "/Volumes",
    ]
    .iter()
    .map(PathBuf::from)
    .collect()
}

/// The folders of the operating system that are never deleted themselves:
/// the usual ones on the system drive, and where this system says they are.
#[cfg(windows)]
pub fn system_folders() -> Vec<PathBuf> {
    windows_folders(&|k| std::env::var_os(k))
}

#[cfg(windows)]
fn windows_folders(env: &dyn Fn(&str) -> Option<OsString>) -> Vec<PathBuf> {
    let drive = env("SystemDrive")
        .filter(|d| d.len() == 2)
        .unwrap_or_else(|| "C:".into());
    let mut out: Vec<PathBuf> = [
        "Windows",
        "Program Files",
        "Program Files (x86)",
        "ProgramData",
        "Users",
    ]
    .iter()
    .map(|n| {
        let mut p = drive.clone();
        p.push("\\");
        p.push(n);
        PathBuf::from(p)
    })
    .collect();
    for k in [
        "SystemRoot",
        "ProgramFiles",
        "ProgramFiles(x86)",
        "ProgramW6432",
        "ProgramData",
    ] {
        if let Some(p) = env(k).map(PathBuf::from).filter(|p| p.is_absolute())
            && !out.contains(&p)
        {
            out.push(p);
        }
    }
    out
}

/// Whether `path` is itself one of the `system` folders, or (Windows) a
/// drive's own `System Volume Information` or `$Recycle.Bin`. Pure. Ignores
/// case on Windows and macOS.
pub fn is_system(path: &Path, system: &[PathBuf]) -> bool {
    let name = |c: Component<'_>| -> OsString {
        if cfg!(target_os = "macos") {
            key(c).to_string_lossy().to_lowercase().into()
        } else {
            key(c)
        }
    };
    let mine: Vec<OsString> = path.components().map(name).collect();
    if cfg!(windows)
        && let [_drive, _root, last] = &mine[..]
        && (last == "system volume information" || last == "$recycle.bin")
    {
        return true;
    }
    system
        .iter()
        .any(|s| s.components().map(name).eq(mine.iter().cloned()))
}

/// What a path component is compared by: exact on Unix; on Windows ignoring
/// case, with `\\?\C:` and `C:` the same drive.
fn key(c: Component<'_>) -> OsString {
    #[cfg(windows)]
    {
        use std::path::Prefix;
        let s = match c {
            Component::Prefix(p) => match p.kind() {
                Prefix::Disk(d) | Prefix::VerbatimDisk(d) => format!("{}:", char::from(d)),
                _ => p.as_os_str().to_string_lossy().into_owned(),
            },
            other => other.as_os_str().to_string_lossy().into_owned(),
        };
        s.to_lowercase().into()
    }
    #[cfg(not(windows))]
    {
        c.as_os_str().to_os_string()
    }
}

/// Whether Windows may read the folder part of `path` as another folder: it
/// drops a dot or space at the end of a name (`foo.` -> `foo`) unless the path
/// is in the `\\?\` form. The list the user confirmed from may then have shown
/// the other folder's items.
fn misread(path: &Path) -> bool {
    #[cfg(windows)]
    {
        let mut parts = path.parent().into_iter().flat_map(Path::components);
        let verbatim = matches!(
            path.components().next(),
            Some(Component::Prefix(p)) if p.kind().is_verbatim()
        );
        !verbatim
            && parts.any(|c| {
                matches!(c, Component::Normal(n)
                    if matches!(n.as_encoded_bytes().last(), Some(b'.' | b' ')))
            })
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        false
    }
}

/// The answer of a Windows call that fills a buffer of wide characters.
#[cfg_attr(not(windows), allow(dead_code))]
fn wide_answer(mut call: impl FnMut(&mut [u16]) -> io::Result<usize>) -> io::Result<Vec<u16>> {
    let mut buf = vec![0u16; 260];
    loop {
        // the length without the NUL when it fits, else the room it wants
        let n = call(&mut buf)?;
        if n == 0 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        if n < buf.len() {
            buf.truncate(n);
            return Ok(buf);
        }
        buf.resize(n.max(buf.len() + 1), 0);
    }
}

/// `e` with the step that failed before it; its kind stays.
fn at_step(step: &str, e: io::Error) -> io::Error {
    io::Error::new(e.kind(), format!("{step}: {e}"))
}

/// Ask for the normalized name of a path (`false`), and where that fails for
/// the name it was opened by (`true`). Both failing, the first says why.
///
/// A normalized name over SMB has every folder above opened, and the user may
/// have no rights above the share. The opened name is still the final path,
/// with every link followed: only the case and short names stay as they were
/// written. The item is told apart by its file id all the same. Should the
/// record and the later check be answered in different ways, the paths can
/// only differ, and a difference refuses: nothing wrong is deleted.
#[cfg_attr(not(windows), allow(dead_code))]
fn normalized_or_opened<T>(mut ask: impl FnMut(bool) -> io::Result<T>) -> io::Result<T> {
    ask(false).or_else(|first| ask(true).map_err(|_| first))
}

/// Where the folder `dir` really is: links followed, spelled as
/// `canonicalize` spells it.
#[cfg(not(windows))]
pub fn final_path(dir: &Path) -> io::Result<PathBuf> {
    fs::canonicalize(dir).map_err(|e| at_step(crate::i18n::t("경로 확인", "final path"), e))
}

/// Where the folder `dir` really is: links followed, spelled as
/// `canonicalize` spells it (`\\?\C:\…`, `\\?\UNC\server\share\…`). Not by
/// that: its open asks for no access at all, which some file servers refuse.
#[cfg(windows)]
pub fn final_path(dir: &Path) -> io::Result<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_NAME_NORMALIZED, FILE_NAME_OPENED, FILE_READ_ATTRIBUTES,
        GetFinalPathNameByHandleW, VOLUME_NAME_DOS,
    };
    let f = fs::OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .share_mode(7)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(dir)
        .map_err(|e| at_step(crate::i18n::t("열기", "open"), e))?;
    let wide = normalized_or_opened(|opened| {
        let name = if opened {
            FILE_NAME_OPENED
        } else {
            FILE_NAME_NORMALIZED
        };
        // (two of these names are zero)
        #[allow(clippy::identity_op)]
        let form = name | VOLUME_NAME_DOS;
        wide_answer(|buf| {
            let room = u32::try_from(buf.len()).unwrap_or(u32::MAX);
            // SAFETY: a live handle, and `buf` holds `room` wide characters.
            let n = unsafe {
                GetFinalPathNameByHandleW(f.as_raw_handle(), buf.as_mut_ptr(), room, form)
            };
            match n {
                0 => Err(io::Error::last_os_error()),
                n => Ok(n as usize),
            }
        })
    })
    .map_err(|e| at_step(crate::i18n::t("경로 확인", "final path"), e))?;
    Ok(std::ffi::OsString::from_wide(&wide).into())
}

/// The folder part of `path` resolved through links, plus its own name: where
/// the item physically is, without following the item itself if it is a link.
fn physical(path: &Path) -> io::Result<PathBuf> {
    match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) => Ok(final_path(&exact(parent)?)?.join(name)),
        _ => Err(io::Error::from(io::ErrorKind::InvalidInput)),
    }
}

/// `path` spelled so that the system reads every name as it is. Windows
/// drops a trailing space or dot from a name in a plain path, which would
/// name a different folder (`foo ` -> `foo`); the `\\?\` form keeps them.
#[cfg(windows)]
pub fn exact(path: &Path) -> io::Result<PathBuf> {
    crate::platform::verbatim_form(path).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "not an absolute path without . or .. parts",
        )
    })
}

#[cfg(not(windows))]
pub fn exact(path: &Path) -> io::Result<PathBuf> {
    Ok(path.to_path_buf())
}

/// What happened to a batch of targets.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Report {
    /// Deleted, in order.
    pub deleted: Vec<PathBuf>,
    /// Not deleted, with the reason; the rest went on.
    pub failed: Vec<(PathBuf, String)>,
    /// How many folders had their removal begin and not finish, so part of
    /// what was inside may already be gone: those of `failed` that stopped
    /// part way, and one a cancel stopped part way (not in `failed`).
    /// The others of `failed` failed before anything was touched (refused,
    /// changed, missing) or were a single file or link.
    pub partial: usize,
    /// The targets counted in `partial`.
    pub partly: Vec<PathBuf>,
    /// `(folder, path inside it)`: what stopped a removal part way.
    pub inside: Vec<(PathBuf, PathBuf)>,
    /// Still there because the batch was cancelled: those whose turn never
    /// came, and a folder the cancel stopped part way (also in `partial`).
    pub untouched: usize,
    pub cancelled: bool,
    /// Those of `failed` that the system refused for lack of rights, in the
    /// removal or in listing a folder (never a refusal of this module, and
    /// not a read-only file system).
    pub denied: Vec<PathBuf>,
    /// One of `denied` is a folder whose removal began.
    pub denied_partly: bool,
}

/// Delete `targets` in order. `cancel` is looked at before each item, while
/// a folder is checked for mount points and while it is emptied; `progress(done, path)` is
/// called before each item with how many were handled so far.
pub fn delete_all(
    targets: &[Target],
    home: Option<&Path>,
    system: &[PathBuf],
    cancel: &(dyn Fn() -> bool + Sync),
    progress: &mut dyn FnMut(usize, &Path),
) -> Report {
    delete_all_with(targets, home, system, &Probe::real(), cancel, progress)
}

/// [`delete_all`] that also leaves the `held` paths alone, each failing with
/// its reason. They still count when the batch is judged as a whole. `veto`
/// is asked right before each of the others goes: `Some` leaves it, and says
/// why.
#[allow(clippy::too_many_arguments)]
pub fn delete_all_held(
    targets: &[Target],
    home: Option<&Path>,
    system: &[PathBuf],
    held: &[(PathBuf, String)],
    cancel: &(dyn Fn() -> bool + Sync),
    progress: &mut dyn FnMut(usize, &Path),
    inside: &mut dyn FnMut(u64),
    after: &mut dyn FnMut(&Path, Ended),
    veto: &mut dyn FnMut(&Path) -> Option<String>,
) -> Report {
    run_all(
        targets,
        home,
        system,
        held,
        &Probe::real(),
        cancel,
        progress,
        inside,
        after,
        veto,
    )
}

/// Which file object a path is: a volume and a number on it (Unix: device
/// and inode; Windows: volume serial and file index).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileId(pub u64, pub u64);

/// The questions put to the filesystem that a test may want to answer itself.
pub struct Probe<'a> {
    /// Device and inode of what a path itself is, in one lookup (`None`:
    /// unknown, no check). The mount scan uses it on every folder.
    /// `Ok(None)`: this system has no device numbers (Windows).
    pub stat: &'a dyn Fn(&Path) -> io::Result<Option<FileId>>,
    /// What a folder holds.
    pub list: &'a dyn Fn(&Path) -> io::Result<Vec<DirItem>>,
    /// The mount points of the system.
    pub mounts: &'a dyn Fn() -> Mounts,
    /// When a path itself was created (`None`: the system does not say).
    pub created: &'a dyn Fn(&Path) -> Option<std::time::SystemTime>,
    /// `fs::canonicalize`.
    pub canonical: &'a dyn Fn(&Path) -> io::Result<PathBuf>,
    /// The home folder the system itself names for this account, which may
    /// differ from `$HOME`.
    pub account_home: &'a dyn Fn() -> Option<PathBuf>,
    /// Identity of a path; the flag says whether a final link is followed.
    pub id_of: &'a dyn Fn(&Path, bool) -> io::Result<FileId>,
}

impl Probe<'static> {
    pub fn real() -> Self {
        Probe {
            stat: &stat_of,
            id_of: &file_id,
            list: &list_dir,
            mounts: &read_mounts,
            created: &created_of,
            canonical: &|p| fs::canonicalize(p),
            account_home: &account_home,
        }
    }
}

/// [`FileId`] of `path`. With `follow` false a final symlink / junction is
/// the link itself, not what it leads to.
#[cfg(unix)]
pub fn file_id(path: &Path, follow: bool) -> io::Result<FileId> {
    use std::os::unix::fs::MetadataExt;
    let m = if follow {
        fs::metadata(path)?
    } else {
        fs::symlink_metadata(path)?
    };
    Ok(FileId(m.dev(), m.ino()))
}

#[cfg(windows)]
pub fn file_id(path: &Path, follow: bool) -> io::Result<FileId> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_READ_ATTRIBUTES, GetFileInformationByHandle,
    };
    let mut flags = FILE_FLAG_BACKUP_SEMANTICS;
    if !follow {
        flags |= FILE_FLAG_OPEN_REPARSE_POINT;
    }
    // only the attributes are asked for: another program's exclusive lock does
    // not matter (share modes are about data and delete), and some file
    // servers refuse an open that asks for nothing at all
    let f = fs::OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .share_mode(7)
        .custom_flags(flags)
        .open(path)?;
    // SAFETY: plain data, filled in by the call; a live handle.
    let info = unsafe {
        let mut info: BY_HANDLE_FILE_INFORMATION = std::mem::zeroed();
        if GetFileInformationByHandle(f.as_raw_handle(), &mut info) == 0 {
            return Err(io::Error::last_os_error());
        }
        info
    };
    Ok(FileId(
        u64::from(info.dwVolumeSerialNumber),
        u64::from(info.nFileIndexHigh) << 32 | u64::from(info.nFileIndexLow),
    ))
}

/// [`delete_all`] with the filesystem questions made explicit (for tests).
pub fn delete_all_with(
    targets: &[Target],
    home: Option<&Path>,
    system: &[PathBuf],
    probe: &Probe<'_>,
    cancel: &(dyn Fn() -> bool + Sync),
    progress: &mut dyn FnMut(usize, &Path),
) -> Report {
    run_all(
        targets,
        home,
        system,
        &[],
        probe,
        cancel,
        progress,
        &mut |_| {},
        &mut |_, _| {},
        &mut |_| None,
    )
}

/// How an item whose turn came ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ended {
    /// Deleted.
    Gone,
    /// Not deleted, or only in part, because something went wrong.
    Failed,
    /// A folder the person's cancel stopped part way: not a failure.
    Partly,
}

/// Every way in, with the filesystem questions explicit: the `held` paths are
/// left alone, `after` is told of each item as it is done with, and of a
/// folder a cancel stopped part way.
#[allow(clippy::too_many_arguments)]
pub(crate) fn run_all(
    targets: &[Target],
    home: Option<&Path>,
    system: &[PathBuf],
    held: &[(PathBuf, String)],
    probe: &Probe<'_>,
    cancel: &(dyn Fn() -> bool + Sync),
    progress: &mut dyn FnMut(usize, &Path),
    inside: &mut dyn FnMut(u64),
    after: &mut dyn FnMut(&Path, Ended),
    veto: &mut dyn FnMut(&Path) -> Option<String>,
) -> Report {
    let held: std::collections::HashMap<&Path, &str> = held
        .iter()
        .map(|(p, why)| (p.as_path(), why.as_str()))
        .collect();
    // `$HOME` may be missing or wrong, so the account's own home counts too.
    // A home that does not exist is still protected as written, but it is
    // not a home the delete can lean on; one that cannot be examined at all
    // (not just missing) stops the whole batch.
    let mut known: Vec<PathBuf> = Vec::new();
    let mut exists = false;
    let mut broken: Option<String> = None;
    for h in [home.map(Path::to_path_buf), (probe.account_home)()]
        .into_iter()
        .flatten()
    {
        match (probe.canonical)(&h) {
            Ok(real) => {
                exists = true;
                if real != h {
                    known.push(real);
                }
                known.push(h);
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => known.push(h),
            Err(e) => {
                broken = Some(crate::tr!(
                    "삭제 거부: 홈 폴더를 확인할 수 없음: {}: {e}",
                    "Refused: cannot examine the home folder: {}: {e}",
                    h.display()
                ));
            }
        }
    }
    let homes = (exists && broken.is_none()).then_some(known);
    // who is home and what is above it, by identity, once for the batch
    let danger = homes.as_deref().map(|hs| home_identities(hs, probe));
    // the system's folders too: one that is not there cannot be meant, one
    // that cannot be looked at could be any item under another name
    let mut system_ids: Vec<FileId> = Vec::new();
    for p in system {
        match (probe.id_of)(p, true) {
            Ok(id) => system_ids.push(id),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => {
                broken = Some(crate::tr!(
                    "삭제 거부: 시스템 폴더를 확인할 수 없음: {}: {e}",
                    "Refused: cannot examine a system folder: {}: {e}",
                    p.display()
                ));
            }
        }
    }
    let system = (system, &system_ids[..]);
    let mut report = Report::default();
    // a selection with home or a system folder in it is a mistake: nothing
    // of it is deleted. Each item is still checked again at its turn.
    if let (Some(homes), Some(Ok(danger))) = (homes.as_deref(), danger.as_ref()) {
        let (bad, rest): (Vec<_>, Vec<_>) = targets
            .iter()
            .map(|t| (t, never(&t.path, homes, danger, system, probe)))
            .partition(|(_, why)| why.is_some());
        if !bad.is_empty() {
            report.failed = bad
                .into_iter()
                .chain(rest)
                .map(|(t, why)| {
                    let why = why.unwrap_or_else(|| {
                        crate::tr!(
                            "지울 수 없는 항목이 함께 선택되어 아무것도 지우지 않음",
                            "nothing was deleted: the selection holds an item that must not be"
                        )
                    });
                    (t.path.clone(), why)
                })
                .collect();
            for (path, _) in &report.failed {
                after(path, Ended::Failed);
            }
            return report;
        }
    }
    for (i, t) in targets.iter().enumerate() {
        if cancel() {
            report.cancelled = true;
            report.untouched = targets.len() - i;
            break;
        }
        progress(i, &t.path);
        let held = held.get(t.path.as_path()).map(|why| why.to_string());
        if let Some(why) = held.or_else(|| veto(&t.path)) {
            report.failed.push((t.path.clone(), why));
            after(&t.path, Ended::Failed);
            continue;
        }
        let failed_before = report.failed.len();
        let mut told = |n| inside(n);
        let mut watch = Watch::new(cancel, &mut told);
        match delete_one(
            t,
            homes.as_deref(),
            danger.as_ref(),
            system,
            broken.as_deref(),
            probe,
            &mut watch,
        ) {
            Ok(()) => report.deleted.push(t.path.clone()),
            Err(Stop::Failed(why)) => report.failed.push((t.path.clone(), why)),
            Err(Stop::Denied(why)) => {
                report.denied.push(t.path.clone());
                report.failed.push((t.path.clone(), why));
            }
            Err(Stop::FailedPartly(why, inside, for_rights)) => {
                report.partial += 1;
                report.partly.push(t.path.clone());
                if for_rights {
                    report.denied.push(t.path.clone());
                    report.denied_partly = true;
                }
                if let Some(inside) = inside {
                    report.inside.push((t.path.clone(), inside));
                }
                report.failed.push((t.path.clone(), why));
            }
            Err(Stop::Cancelled) => {
                report.cancelled = true;
                report.untouched = targets.len() - i;
                break;
            }
            // the person's own cancel: partly gone, but nothing failed; the
            // folder is still there, so it is left with the ones after it
            Err(Stop::CancelledPartly) => {
                report.cancelled = true;
                report.untouched = targets.len() - i;
                report.partial += 1;
                report.partly.push(t.path.clone());
                after(&t.path, Ended::Partly);
                break;
            }
        }
        after(
            &t.path,
            if report.failed.len() == failed_before {
                Ended::Gone
            } else {
                Ended::Failed
            },
        );
    }
    report
}

/// Why `path` must never be deleted, by its spelling, by where it really is
/// and by identity. `None` also when it cannot be found: [`delete_one`]
/// refuses that itself.
fn never(
    path: &Path,
    homes: &[PathBuf],
    danger: &[(FileId, Refusal, PathBuf)],
    (system, system_ids): (&[PathBuf], &[FileId]),
    probe: &Probe<'_>,
) -> Option<String> {
    let by_path =
        |p: &Path| protected(p, homes).or_else(|| is_system(p, system).then_some(Refusal::System));
    let by_id = |p: &Path| {
        let me = (probe.id_of)(p, false).ok()?;
        danger
            .iter()
            .find(|(id, _, _)| *id == me)
            .map(|(_, why, _)| *why)
            .or_else(|| system_ids.contains(&me).then_some(Refusal::System))
    };
    let why = by_path(path).or_else(|| {
        let at = physical(path).ok()?;
        by_path(&at).or_else(|| by_id(&at))
    })?;
    Some(match why {
        Refusal::System => format!("{}: {}", why.message(), path.display()),
        _ => why.message(),
    })
}

/// What is added to the reason of a folder that is partly gone.
pub fn partly_note() -> &'static str {
    crate::i18n::t(
        " · 일부는 이미 지워졌을 수 있음",
        " · part of it may already be deleted",
    )
}

/// Carried in the error of a removal: the path, inside the folder being
/// emptied, that it failed on. It reads as the error alone.
#[cfg(unix)]
#[derive(Debug)]
struct At {
    path: PathBuf,
    cause: io::Error,
}

#[cfg(unix)]
impl std::fmt::Display for At {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.cause.fmt(f)
    }
}

#[cfg(unix)]
impl std::error::Error for At {}

enum Stop {
    /// Nothing was removed by this item's attempt (a refusal, a changed
    /// kind, a missing item, a single file or link that would not go).
    Failed(String),
    /// As `Failed`, and it was for lack of rights (see [`denied`]).
    Denied(String),
    /// A folder's removal began and failed: part of it may be gone. With
    /// the path inside it that stopped it, when that is known, and whether
    /// it was for lack of rights.
    FailedPartly(String, Option<PathBuf>, bool),
    /// Cancelled before anything of this item was removed.
    Cancelled,
    /// Cancelled after part of what is in the folder was removed.
    CancelledPartly,
}

/// The system refused for lack of rights (`EACCES`, `EPERM`).
fn denied(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::PermissionDenied
}

/// Whether the item at `p`, or the folder it is in, is held by a flag of
/// macOS (locked in the Finder's Get Info, or by the system): more rights do
/// not help, so it is not one of [`denied`]. With what to say about it.
#[cfg(target_os = "macos")]
fn held_by_a_flag(p: &Path) -> Option<&'static str> {
    use std::os::macos::fs::MetadataExt;
    // (with SF_RESTRICTED: System Integrity Protection)
    const SYSTEMS: u32 = libc::SF_IMMUTABLE | libc::SF_APPEND | 0x0008_0000;
    let flags = |p: &Path| fs::symlink_metadata(p).map_or(0, |m| m.st_flags());
    let all = flags(p) | p.parent().map_or(0, flags);
    if all & SYSTEMS != 0 {
        Some(crate::i18n::t(
            " · 시스템 잠금 플래그가 있음",
            " · held by a system flag",
        ))
    } else if all & libc::UF_APPEND != 0 {
        Some(crate::i18n::t(
            " · 추가만 되게 잠겨 있음 (chflags nouappend로 해제)",
            " · append-only (chflags nouappend ends that)",
        ))
    } else if all & libc::UF_IMMUTABLE != 0 {
        Some(crate::i18n::t(
            " · 잠겨 있음 (Finder의 정보 가져오기에서 잠금 해제)",
            " · locked (unlock it in the Finder's Get Info)",
        ))
    } else {
        None
    }
}

#[cfg(not(target_os = "macos"))]
fn held_by_a_flag(_: &Path) -> Option<&'static str> {
    None
}

fn failed<T>(why: impl Into<String>) -> Result<T, Stop> {
    Err(Stop::Failed(why.into()))
}

fn io_failed(e: io::Error) -> Stop {
    Stop::Failed(e.to_string())
}

/// The checks, then the removal, of one top-level item.
/// Identity of the home folder and each folder above it, with what it is.
type HomeIds = Result<Vec<(FileId, Refusal, PathBuf)>, String>;

/// Identity of every spelling of home and of each folder above it. A folder
/// that is not there is skipped; any other failure is the answer (nothing
/// can be ruled out then).
fn home_identities(homes: &[PathBuf], probe: &Probe<'_>) -> HomeIds {
    let mut out = Vec::new();
    for h in homes {
        for up in h.ancestors() {
            // a root counts too: a bind mount of `/` has its identity
            match (probe.id_of)(up, true) {
                Ok(id) => {
                    let why = if up.parent().is_none() {
                        Refusal::Root
                    } else if up == h.as_path() {
                        Refusal::Home
                    } else {
                        Refusal::AboveHome
                    };
                    out.push((id, why, up.to_path_buf()));
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => {
                    return Err(crate::tr!(
                        "삭제 거부: 홈 쪽 폴더를 확인할 수 없음: {}: {e}",
                        "Refused: cannot look at a folder of the home path: {}: {e}",
                        up.display()
                    ));
                }
            }
        }
    }
    Ok(out)
}

fn delete_one(
    t: &Target,
    homes: Option<&[PathBuf]>,
    danger: Option<&HomeIds>,
    (system, system_ids): (&[PathBuf], &[FileId]),
    broken: Option<&str>,
    probe: &Probe<'_>,
    watch: &mut Watch<'_>,
) -> Result<(), Stop> {
    if let Some(why) = broken {
        return failed(why);
    }
    let (Some(homes), Some(danger)) = (homes, danger) else {
        return failed(crate::tr!(
            "삭제 거부: 홈 폴더를 알 수 없음",
            "Refused: the home folder is unknown"
        ));
    };
    let system_folder = || {
        failed(format!(
            "{}: {}",
            Refusal::System.message(),
            t.path.display()
        ))
    };
    if let Some(r) = protected(&t.path, homes) {
        return failed(r.message());
    }
    if is_system(&t.path, system) {
        return system_folder();
    }
    if misread(&t.path) {
        return failed(crate::tr!(
            "삭제 거부: 끝이 점이나 공백인 폴더 안이라 다른 폴더와 혼동될 수 있음",
            "Refused: inside a folder whose name ends in a dot or a space, which Windows can mistake for another"
        ));
    }
    if t.listing_stale {
        return failed(crate::tr!(
            "삭제 거부: 목록이 오래됨, 새로 고친 뒤 다시",
            "Refused: the listing is out of date, refresh and try again"
        ));
    }
    // what the dialog recorded; without it there is no telling it is the same
    let rec = match &t.record {
        Ok(rec) => rec,
        Err(Some(why)) => {
            return failed(crate::tr!(
                "삭제 거부: 항목을 확인하지 못함: {why}",
                "Refused: the item could not be checked: {why}"
            ));
        }
        Err(None) => {
            return failed(crate::tr!(
                "삭제 거부: 항목을 확인한 기록이 없음",
                "Refused: the item was not recorded when it was confirmed"
            ));
        }
    };
    // where it really is: the folder that was listed (a folder reached
    // through a link may be home), spelled exactly
    let at = physical(&t.path).map_err(io_failed)?;
    if let Some(r) = protected(&at, homes) {
        return failed(r.message());
    }
    if is_system(&at, system) {
        return system_folder();
    }
    // the folder it is in now is the folder it was in at the dialog (a link
    // such as `current` may have been pointed elsewhere since)
    if at.parent() != Some(rec.parent.as_path()) {
        return failed(crate::tr!(
            "삭제 거부: 확인한 뒤 폴더가 바뀜 (링크가 다른 곳을 가리킴)",
            "Refused: the folder changed after it was confirmed (a link now leads elsewhere)"
        ));
    }
    // what it is right now, there, against what the user confirmed
    let now = Kind::of_meta(&fs::symlink_metadata(&at).map_err(io_failed)?);
    if now != t.kind {
        return failed(crate::tr!(
            "삭제 안 함: 확인할 때는 {}, 지금은 {}",
            "Not deleted: it was a {} when confirmed, now it is a {}",
            t.kind.label(),
            now.label()
        ));
    }
    // the path as listed, the path that is deleted and the item recorded
    // must be one object
    let listed = exact(&t.path).map_err(io_failed)?;
    let ids = match ((probe.id_of)(&listed, false), (probe.id_of)(&at, false)) {
        (Ok(a), Ok(b)) => (a, b),
        (Err(e), _) | (_, Err(e)) => {
            return failed(crate::tr!(
                "삭제 거부: 같은 항목인지 확인할 수 없음: {e}",
                "Refused: cannot tell whether it is the same item: {e}"
            ));
        }
    };
    if ids.0 != ids.1 {
        return failed(crate::tr!(
            "삭제 거부: 목록의 경로와 지울 경로가 같은 항목이 아님",
            "Refused: the listed path and the path to delete are not the same item"
        ));
    }
    if ids.1 != rec.id {
        return failed(crate::tr!(
            "삭제 거부: 확인한 뒤 다른 항목으로 바뀜",
            "Refused: it is not the item that was confirmed"
        ));
    }
    // an inode number can come back on a newer file; a creation time that
    // is known on both sides must match too
    if let (Some(then), Some(now)) = (rec.created, (probe.created)(&at))
        && then != now
    {
        return failed(crate::tr!(
            "삭제 거부: 만들어진 시각이 다름 (같은 번호의 다른 항목)",
            "Refused: it was created at another time (the same number, another item)"
        ));
    }
    let me = ids.1;
    // the same object as home or a folder above it, under any name; a
    // folder that cannot be looked at cannot be ruled out
    let danger = danger.as_ref().map_err(|why| Stop::Failed(why.clone()))?;
    if let Some((_, why, _)) = danger.iter().find(|(id, _, _)| *id == me) {
        return failed(why.message());
    }
    if system_ids.contains(&me) {
        return system_folder();
    }
    if t.kind == Kind::Dir {
        let ids: Vec<FileId> = danger.iter().map(|(id, _, _)| *id).collect();
        no_mounts(&at, probe, &ids, watch.cancel_fn())?;
        // the table once more, right before the removal: a mount made since
        // the scan is a mount of the folder about to be emptied
        check_mounts(&at, probe).map_err(Stop::Failed)?;
    }
    // removed through the folder it is in, opened once, and only if what is
    // there is still this item (nothing is looked up by path again)
    let (Some(parent), Some(name)) = (at.parent(), at.file_name()) else {
        return failed(Refusal::Root.message());
    };
    remove_watched(parent, name, t.kind, me, watch).map_err(|e| match e {
        RemoveAt::Cancelled if watch.count() == 0 => Stop::Cancelled,
        RemoveAt::Cancelled => Stop::CancelledPartly,
        RemoveAt::Changed => Stop::Failed(crate::tr!(
            "삭제 거부: 확인한 뒤 다른 항목으로 바뀜",
            "Refused: it is not the item that was confirmed"
        )),
        // a file or a link goes in one step; a folder goes piece by piece
        RemoveAt::Io(e) if t.kind == Kind::Dir => {
            // only the unix walk knows what inside stopped it
            #[cfg(unix)]
            let inside = e
                .get_ref()
                .and_then(|inner| inner.downcast_ref::<At>())
                .map(|at| at.path.clone());
            #[cfg(not(unix))]
            let inside: Option<PathBuf> = None;
            let held = denied(&e)
                .then(|| match &inside {
                    // (named from the folder being emptied)
                    Some(inside) => held_by_a_flag(&at.join(inside)),
                    None => held_by_a_flag(&at),
                })
                .flatten();
            let for_rights = denied(&e) && held.is_none();
            let held = held.unwrap_or_default();
            Stop::FailedPartly(format!("{e}{held}{}", partly_note()), inside, for_rights)
        }
        RemoveAt::Io(e) | RemoveAt::Unopened(e) if denied(&e) => match held_by_a_flag(&at) {
            Some(held) => Stop::Failed(format!("{e}{held}")),
            None => Stop::Denied(e.to_string()),
        },
        RemoveAt::Io(e) | RemoveAt::Unopened(e) => io_failed(e),
    })
}

/// Refuse a folder that is a mount point or holds one, or that could not be
/// looked through.
fn no_mounts(
    at: &Path,
    probe: &Probe<'_>,
    danger: &[FileId],
    cancel: &dyn Fn() -> bool,
) -> Result<(), Stop> {
    // the system's own list of mount points: bind mounts of the same
    // filesystem share the device number and are only found here
    check_mounts(at, probe).map_err(Stop::Failed)?;
    let unreadable = |p: &Path, e: &dyn std::fmt::Display, for_rights: bool| {
        let why = crate::tr!(
            "삭제 거부: 읽을 수 없는 폴더가 있어 안을 확인할 수 없음: {}: {e}",
            "Refused: a folder could not be read, so what is inside is unknown: {}: {e}",
            p.display()
        );
        if for_rights {
            Stop::Denied(why)
        } else {
            Stop::Failed(why)
        }
    };
    // `Ok(None)`: this system has no device numbers (Windows)
    let own = match (probe.stat)(at) {
        Ok(Some(id)) => id.0,
        Ok(None) => return Ok(()),
        Err(e) => return Err(unreadable(at, &e, denied(&e))),
    };
    if let Some(up) = at.parent() {
        match (probe.stat)(up) {
            Ok(Some(id)) if id.0 != own => {
                return failed(crate::tr!(
                    "삭제 거부: 다른 파일 시스템의 마운트 지점",
                    "Refused: a mount point of another filesystem"
                ));
            }
            Ok(_) => {}
            Err(e) => return Err(unreadable(up, &e, denied(&e))),
        }
    }
    match other_filesystem_in(at, own, probe, danger, cancel) {
        MountScan::Clean => Ok(()),
        MountScan::Cancelled => Err(Stop::Cancelled),
        MountScan::Unreadable(p, why, for_rights) => Err(unreadable(&p, &why, for_rights)),
        MountScan::Found(inner) => failed(crate::tr!(
            "삭제 거부: 안에 다른 파일 시스템(마운트)이 있음: {}",
            "Refused: another filesystem (a mount) is inside: {}",
            inner.display()
        )),
    }
}

/// Why [`remove_at`] did not remove an item.
#[derive(Debug)]
pub enum RemoveAt {
    /// What is there now is not the item that was checked (the folder it is
    /// in, or the item, was swapped since).
    Changed,
    /// It could not be looked at or opened: nothing was removed.
    Unopened(io::Error),
    /// The removal itself failed (for a folder: part of it may be gone).
    Io(io::Error),
    /// Cancelled while a folder was emptied: it is still there.
    Cancelled,
}

#[cfg(unix)]
pub(crate) mod by_fd {
    //! Deleting through open folders (`openat` / `unlinkat`), never through a
    //! path looked up again: a folder swapped for a link after the checks
    //! cannot send the delete anywhere else.
    use super::{FileId, Kind, RemoveAt, Watch};
    use std::ffi::{CStr, CString, OsStr};
    use std::io;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;
    use std::path::{Path, PathBuf};

    pub(crate) fn cstr(b: &[u8]) -> io::Result<CString> {
        CString::new(b).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))
    }

    pub(crate) fn check(r: libc::c_int) -> io::Result<libc::c_int> {
        if r < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(r)
        }
    }

    /// `path` opened as a folder.
    pub(crate) fn open_dir(path: &Path) -> io::Result<OwnedFd> {
        open_with(path, libc::O_RDONLY)
    }

    fn open_with(path: &Path, access: libc::c_int) -> io::Result<OwnedFd> {
        let p = cstr(path.as_os_str().as_bytes())?;
        // SAFETY: a valid C string; the fd is owned from here on
        let fd =
            check(unsafe { libc::open(p.as_ptr(), access | libc::O_DIRECTORY | libc::O_CLOEXEC) })?;
        // SAFETY: a fresh fd that nothing else owns
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }

    /// `path` opened only to reach what is in it by name: being allowed to
    /// enter it is enough, it need not be readable.
    pub(crate) fn open_parent(path: &Path) -> io::Result<OwnedFd> {
        #[cfg(target_os = "linux")]
        const SEARCH: libc::c_int = libc::O_PATH;
        #[cfg(target_os = "macos")]
        const SEARCH: libc::c_int = libc::O_SEARCH;
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        const SEARCH: libc::c_int = libc::O_RDONLY;
        match open_dir(path) {
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => open_with(path, SEARCH),
            r => r,
        }
    }

    /// The folder `name` in `dir`, refused when it is a link.
    pub(crate) fn open_child(dir: &OwnedFd, name: &CStr) -> io::Result<OwnedFd> {
        // SAFETY: a live fd and a valid C string
        let fd = check(unsafe {
            libc::openat(
                dir.as_raw_fd(),
                name.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        })?;
        // SAFETY: a fresh fd that nothing else owns
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }

    /// What `name` in `dir` is itself (a link is not followed).
    pub(crate) fn stat_at(dir: &OwnedFd, name: &CStr) -> io::Result<libc::stat> {
        // SAFETY: plain data filled in by the call
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: a live fd, a valid C string, a writable stat
        check(unsafe {
            libc::fstatat(
                dir.as_raw_fd(),
                name.as_ptr(),
                &mut st,
                libc::AT_SYMLINK_NOFOLLOW,
            )
        })?;
        Ok(st)
    }

    pub(crate) fn stat_fd(fd: &OwnedFd) -> io::Result<libc::stat> {
        // SAFETY: plain data filled in by the call
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: a live fd and a writable stat
        check(unsafe { libc::fstat(fd.as_raw_fd(), &mut st) })?;
        Ok(st)
    }

    pub(crate) fn id(st: &libc::stat) -> FileId {
        #[allow(clippy::unnecessary_cast)] // the types differ between systems
        FileId(st.st_dev as u64, st.st_ino as u64)
    }

    pub(crate) fn is_dir(st: &libc::stat) -> bool {
        st.st_mode & libc::S_IFMT == libc::S_IFDIR
    }

    fn unlink_at(dir: &OwnedFd, name: &CStr, folder: bool) -> io::Result<()> {
        let flags = if folder { libc::AT_REMOVEDIR } else { 0 };
        // SAFETY: a live fd and a valid C string
        check(unsafe { libc::unlinkat(dir.as_raw_fd(), name.as_ptr(), flags) }).map(drop)
    }

    /// Whether every entry of `dir` goes without a look first here: the
    /// file system must give its type.
    #[cfg(test)]
    pub(super) fn takes_shortcuts(dir: &std::path::Path) -> bool {
        let dir = OwnedFd::from(std::fs::File::open(dir).unwrap());
        unlink_without_looking() && entries(&dir).unwrap().iter().all(|e| known_plain(e.1))
    }

    /// Entries this thread unlinked without a look since the last call.
    #[cfg(test)]
    pub(super) fn take_shortcuts() -> u32 {
        SHORTCUTS.with(|n| n.replace(0))
    }

    #[cfg(test)]
    thread_local! {
        static SHORTCUTS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    }

    #[cfg(test)]
    pub(super) fn after_listing(hook: impl Fn() + 'static) {
        AFTER_LISTING.with(|h| *h.borrow_mut() = Some(Box::new(hook)));
    }

    #[cfg(test)]
    type Hook = std::cell::RefCell<Option<Box<dyn Fn()>>>;

    #[cfg(test)]
    thread_local! {
        static AFTER_LISTING: Hook = Default::default();
    }

    /// The names in `dir` (not `.` and `..`).
    pub(crate) fn names(dir: &OwnedFd) -> io::Result<Vec<CString>> {
        Ok(entries(dir)?.into_iter().map(|(name, _)| name).collect())
    }

    /// [`names`] with the type `readdir` gives for each (`DT_UNKNOWN` where
    /// the file system does not say).
    fn entries(dir: &OwnedFd) -> io::Result<Vec<(CString, u8)>> {
        // fdopendir takes the fd over: give it its own copy
        // SAFETY: a live fd
        let copy = check(unsafe { libc::fcntl(dir.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 0) })?;
        // SAFETY: a fresh fd, owned by the stream from here on
        let d = unsafe { libc::fdopendir(copy) };
        if d.is_null() {
            let e = io::Error::last_os_error();
            // SAFETY: the copy was not taken over
            unsafe { libc::close(copy) };
            return Err(e);
        }
        // the copy shares its position with `dir`: start from the top
        // SAFETY: a live stream
        unsafe { libc::rewinddir(d) };
        let mut out = Vec::new();
        let result = loop {
            // readdir tells an error from the end only through errno
            errno_clear();
            // SAFETY: a live stream
            let e = unsafe { libc::readdir(d) };
            if e.is_null() {
                let err = io::Error::last_os_error();
                break if err.raw_os_error().unwrap_or(0) != 0 {
                    Err(err)
                } else {
                    Ok(())
                };
            }
            // SAFETY: readdir gives a NUL-terminated name in a live entry
            let name = unsafe { CStr::from_ptr((*e).d_name.as_ptr()) };
            if name.to_bytes() != b"." && name.to_bytes() != b".." {
                // SAFETY: a field of the same live entry
                out.push((name.to_owned(), unsafe { (*e).d_type }));
            }
        };
        // SAFETY: a live stream, closed once (it closes the copy)
        unsafe { libc::closedir(d) };
        result.map(|()| out)
    }

    #[cfg(target_os = "linux")]
    fn errno_clear() {
        // SAFETY: the thread's own errno
        unsafe { *libc::__errno_location() = 0 };
    }

    #[cfg(target_os = "android")]
    fn errno_clear() {
        // SAFETY: the thread's own errno
        unsafe { *libc::__errno() = 0 };
    }

    #[cfg(any(target_os = "macos", target_os = "ios", target_os = "freebsd"))]
    fn errno_clear() {
        // SAFETY: the thread's own errno
        unsafe { *libc::__error() = 0 };
    }

    #[cfg(not(any(
        target_os = "linux",
        target_os = "android",
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd"
    )))]
    fn errno_clear() {}

    /// Something already gone is not a failure.
    fn gone_ok(r: io::Result<()>) -> io::Result<()> {
        match r {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            r => r,
        }
    }

    /// Why a walk ended before the folder was empty.
    enum Halt {
        Cancelled,
        Failed(io::Error),
    }

    impl From<io::Error> for Halt {
        fn from(e: io::Error) -> Self {
            Halt::Failed(e)
        }
    }

    /// Whether `readdir` said the entry is something other than a folder.
    fn known_plain(kind: u8) -> bool {
        matches!(
            kind,
            libc::DT_REG
                | libc::DT_LNK
                | libc::DT_FIFO
                | libc::DT_SOCK
                | libc::DT_CHR
                | libc::DT_BLK
        )
    }

    /// Whether such an entry may be unlinked without a look first: only where
    /// `unlinkat` cannot take a folder. Linux never does; macOS does not but
    /// for the superuser, so there root looks first.
    fn unlink_without_looking() -> bool {
        // SAFETY: geteuid has no preconditions
        cfg!(target_os = "linux") || unsafe { libc::geteuid() } != 0
    }

    /// Empty the folder `dir`: links and files are unlinked, folders are
    /// entered through their fd (never a link) and removed after. One at a
    /// time: the kernel lets only one unlink in a folder run anyway. A folder
    /// on another filesystem than `dev` (a mount made since the checks) is not
    /// entered, nor one more than `depth` levels further down.
    ///
    /// `at` follows the walk: after an error it is the path, from `dir`, of
    /// what the walk stopped on.
    fn empty(
        dir: &OwnedFd,
        dev: u64,
        depth: usize,
        at: &mut PathBuf,
        watch: &mut Watch<'_>,
    ) -> Result<(), Halt> {
        let shortcut = unlink_without_looking();
        let mut plain = Vec::new();
        let mut look = Vec::new();
        for (name, kind) in entries(dir)? {
            if shortcut && known_plain(kind) {
                plain.push(name);
            } else {
                look.push(name);
            }
        }
        #[cfg(test)]
        AFTER_LISTING.with(|hook| {
            if let Some(hook) = hook.borrow().as_ref() {
                hook();
            }
        });
        // no look first; one that became a folder since the listing gets it
        for name in plain {
            if watch.cancelled() {
                return Err(Halt::Cancelled);
            }
            match unlink_at(dir, &name, false) {
                Ok(()) => {
                    #[cfg(test)]
                    SHORTCUTS.with(|n| n.set(n.get() + 1));
                    watch.one_gone();
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                // what a folder in its place gives: EISDIR, EPERM (macOS)
                Err(e)
                    if matches!(
                        e.raw_os_error(),
                        Some(libc::EISDIR | libc::EPERM | libc::ENOTEMPTY)
                    ) =>
                {
                    look.push(name);
                }
                Err(e) => {
                    at.push(OsStr::from_bytes(name.to_bytes()));
                    return Err(e.into());
                }
            }
        }
        for name in look {
            if watch.cancelled() {
                return Err(Halt::Cancelled);
            }
            at.push(OsStr::from_bytes(name.to_bytes()));
            let st = match stat_at(dir, &name) {
                Ok(st) => st,
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    at.pop();
                    continue;
                }
                Err(e) => return Err(e.into()),
            };
            let folder = is_dir(&st);
            if folder {
                let sub = open_child(dir, &name)?;
                // what was opened is what was looked at
                if id(&stat_fd(&sub)?) != id(&st) {
                    return Err(io::Error::other("a folder changed while it was deleted").into());
                }
                if id(&st).0 != dev {
                    return Err(io::Error::other(crate::tr!(
                        "안에 다른 파일 시스템(마운트)이 있음",
                        "another filesystem (a mount) is inside"
                    ))
                    .into());
                }
                if depth == 0 {
                    return Err(io::Error::other(crate::tr!(
                        "폴더가 너무 깊음 ({} 단계 넘음)",
                        "the folders go too deep (more than {} levels)",
                        super::MAX_DEPTH
                    ))
                    .into());
                }
                empty(&sub, dev, depth - 1, at, watch)?;
            }
            match unlink_at(dir, &name, folder) {
                Ok(()) => watch.one_gone(),
                r => gone_ok(r)?,
            }
            at.pop();
        }
        Ok(())
    }

    pub(super) fn remove_at(
        parent: &Path,
        name: &OsStr,
        kind: Kind,
        expect: FileId,
        max_depth: usize,
        watch: &mut Watch<'_>,
    ) -> Result<(), RemoveAt> {
        let name = cstr(name.as_bytes()).map_err(RemoveAt::Unopened)?;
        let dir = open_parent(parent).map_err(RemoveAt::Unopened)?;
        let st = stat_at(&dir, &name).map_err(RemoveAt::Unopened)?;
        if id(&st) != expect || is_dir(&st) != (kind == Kind::Dir) {
            return Err(RemoveAt::Changed);
        }
        if kind != Kind::Dir {
            return unlink_at(&dir, &name, false).map_err(RemoveAt::Io);
        }
        let me = match open_child(&dir, &name) {
            Ok(fd) => fd,
            // a link put in its place since the look (FreeBSD: EMLINK)
            Err(e)
                if matches!(
                    e.raw_os_error(),
                    Some(libc::ELOOP | libc::ENOTDIR | libc::EMLINK)
                ) =>
            {
                return Err(RemoveAt::Changed);
            }
            Err(e) => return Err(RemoveAt::Unopened(e)),
        };
        if id(&stat_fd(&me).map_err(RemoveAt::Unopened)?) != expect {
            return Err(RemoveAt::Changed);
        }
        let mut at = PathBuf::new();
        empty(&me, expect.0, max_depth, &mut at, watch).map_err(|halt| match halt {
            Halt::Cancelled => RemoveAt::Cancelled,
            Halt::Failed(e) if at.as_os_str().is_empty() => RemoveAt::Io(e),
            Halt::Failed(e) => {
                RemoveAt::Io(io::Error::new(e.kind(), super::At { path: at, cause: e }))
            }
        })?;
        unlink_at(&dir, &name, true).map_err(RemoveAt::Io)
    }
}

/// How many folder levels under an item [`remove_at`] goes down (Unix):
/// each holds an open folder and a stack frame of the worker.
pub const MAX_DEPTH: usize = 512;

/// Remove `name` in the folder `parent` as `kind`, only if it is still the
/// item `expect`. On Unix this goes through the open folder (see
/// [`by_fd`]): the identity is checked on what is opened, and nothing is
/// looked up by path again. A folder on Windows goes the same way, through
/// its open handle (`permdel/win.rs`); a file or a link there is
/// [`remove_item`] on the path, after the same identity check.
pub fn remove_at(
    parent: &Path,
    name: &std::ffi::OsStr,
    kind: Kind,
    expect: FileId,
) -> Result<(), RemoveAt> {
    let mut silent = |_| {};
    let mut watch = Watch::new(&|| false, &mut silent);
    remove_watched(parent, name, kind, expect, &mut watch)
}

/// [`remove_at`] that counts what goes inside a folder and can be cancelled.
fn remove_watched(
    parent: &Path,
    name: &std::ffi::OsStr,
    kind: Kind,
    expect: FileId,
    watch: &mut Watch<'_>,
) -> Result<(), RemoveAt> {
    #[cfg(unix)]
    {
        by_fd::remove_at(parent, name, kind, expect, MAX_DEPTH, watch)
    }
    #[cfg(not(unix))]
    {
        let path = parent.join(name);
        #[cfg(windows)]
        if kind == Kind::Dir {
            return win::remove_folder(&path, expect, watch);
        }
        if file_id(&path, false).map_err(RemoveAt::Unopened)? != expect {
            return Err(RemoveAt::Changed);
        }
        remove_item(kind, &path).map_err(RemoveAt::Io)
    }
}

#[cfg(test)]
fn remove_folder_at(
    parent: &Path,
    name: &std::ffi::OsStr,
    expect: FileId,
    watch: &mut Watch<'_>,
) -> Result<(), RemoveAt> {
    remove_watched(parent, name, Kind::Dir, expect, watch)
}

/// Remove the file or link `path` as what it is. (A folder is removed with
/// everything in it by `win::remove_folder`.)
#[cfg(not(unix))]
fn remove_item(kind: Kind, path: &Path) -> io::Result<()> {
    remove_clearing_readonly(path, &|p| match kind {
        Kind::File => fs::remove_file(p),
        Kind::Link => crate::platform::remove_link(p),
        Kind::Dir => fs::remove_dir(p),
    })
}

/// Device and inode of what `path` itself is (a link is not followed).
#[cfg(unix)]
pub fn stat_of(path: &Path) -> io::Result<Option<FileId>> {
    use std::os::unix::fs::MetadataExt;
    fs::symlink_metadata(path).map(|m| Some(FileId(m.dev(), m.ino())))
}

/// Windows has no device number to compare; see the module docs.
#[cfg(not(unix))]
pub fn stat_of(_path: &Path) -> io::Result<Option<FileId>> {
    Ok(None)
}

/// What `dir` holds; links are reported as not being folders.
pub fn list_dir(dir: &Path) -> io::Result<Vec<DirItem>> {
    let mut out = Vec::new();
    for e in fs::read_dir(dir)? {
        let e = e?;
        // `DirEntry::file_type` does not follow links
        out.push(DirItem {
            path: e.path(),
            is_dir: e.file_type().map(|t| t.is_dir()),
        });
    }
    Ok(out)
}

/// The path as bytes with `/` between the names, the form the mount table
/// is compared in. Windows paths are only turned into this shape so the
/// comparison can be tested everywhere.
pub fn path_bytes(path: &Path) -> Vec<u8> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        path.as_os_str().as_bytes().to_vec()
    }
    #[cfg(not(unix))]
    {
        path.to_string_lossy().replace('\\', "/").into_bytes()
    }
}

/// A `/proc/self/mountinfo` field with its `\040`-style escapes undone.
pub fn unescape_mount_field(raw: &[u8]) -> Result<Vec<u8>, &'static str> {
    let mut out = Vec::with_capacity(raw.len());
    let mut i = 0;
    while i < raw.len() {
        if raw[i] != b'\\' {
            out.push(raw[i]);
            i += 1;
            continue;
        }
        let oct = raw.get(i + 1..i + 4).ok_or("cut escape")?;
        if !oct.iter().all(|d| (b'0'..=b'7').contains(d)) {
            return Err("bad escape");
        }
        let v = oct.iter().fold(0u32, |a, d| a * 8 + u32::from(d - b'0'));
        out.push(u8::try_from(v).map_err(|_| "escape out of range")?);
        i += 4;
    }
    Ok(out)
}

/// The mount points in the text of `/proc/self/mountinfo`: the fifth field
/// of each line, with `\040`-style escapes undone. Anything that does not
/// look like a mount table is an error, never a guess.
pub fn parse_mountinfo(text: &[u8]) -> Result<Vec<Vec<u8>>, String> {
    let mut out = Vec::new();
    for (n, line) in text.split(|&b| b == b'\n').enumerate() {
        if line.is_empty() {
            continue;
        }
        let bad = |why: &str| format!("mountinfo line {}: {why}", n + 1);
        let mut fields = line.split(|&b| b == b' ');
        let raw = fields.nth(4).ok_or_else(|| bad("too few fields"))?;
        let point = unescape_mount_field(raw).map_err(bad)?;
        if point.first() != Some(&b'/') {
            return Err(bad("the mount point is not a path"));
        }
        out.push(point);
    }
    if out.is_empty() {
        return Err("no mount points listed".to_string());
    }
    Ok(out)
}

/// A mount point that is `target` or lies under it, by whole components
/// (`/a/bc` is not under `/a/b`). A mount of `/` holds everything and is
/// not "under" any other folder.
pub fn mount_inside(target: &[u8], mounts: &[Vec<u8>]) -> Option<Vec<u8>> {
    let trim = |p: &[u8]| -> Vec<u8> {
        let mut v = p.to_vec();
        while v.len() > 1 && v.last() == Some(&b'/') {
            v.pop();
        }
        v
    };
    let target = trim(target);
    let prefix = if target == b"/" {
        b"/".to_vec()
    } else {
        let mut p = target.clone();
        p.push(b'/');
        p
    };
    mounts
        .iter()
        .find(|m| {
            let m = trim(m);
            m == target || (m.len() > prefix.len() && m.starts_with(&prefix))
        })
        .cloned()
}

/// Refuse when the mount table puts a mount point at or under `at`.
pub fn check_mounts(at: &Path, probe: &Probe<'_>) -> Result<(), String> {
    match (probe.mounts)() {
        Mounts::NotApplicable => Ok(()),
        Mounts::Failed(why) => Err(crate::tr!(
            "삭제 거부: 마운트 목록을 읽을 수 없음: {why}",
            "Refused: the list of mounts could not be read: {why}"
        )),
        Mounts::Table(table) => match mount_inside(&path_bytes(at), &table) {
            Some(m) => Err(crate::tr!(
                "삭제 거부: 마운트 지점이 이 폴더이거나 안에 있음: {}",
                "Refused: a mount point is this folder or inside it: {}",
                String::from_utf8_lossy(&m)
            )),
            None => Ok(()),
        },
    }
}

/// The mount points of this system, from `/proc/self/mountinfo`.
#[cfg(target_os = "linux")]
pub fn read_mounts() -> Mounts {
    match fs::read("/proc/self/mountinfo") {
        Ok(text) => match parse_mountinfo(&text) {
            Ok(t) => Mounts::Table(t),
            Err(e) => Mounts::Failed(e),
        },
        Err(e) => Mounts::Failed(format!("/proc/self/mountinfo: {e}")),
    }
}

/// Other systems have no table to read; the device numbers are compared.
#[cfg(not(target_os = "linux"))]
pub fn read_mounts() -> Mounts {
    Mounts::NotApplicable
}

/// The account's home folder as the system names it, not `$HOME`.
#[cfg(unix)]
pub fn account_home() -> Option<PathBuf> {
    // SAFETY: getuid has no preconditions.
    account_home_of(unsafe { libc::getuid() })
}

/// The home folder of the user `uid` as the account database names it.
#[cfg(unix)]
pub fn account_home_of(uid: u32) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    grow_buffer(libc::ERANGE, |buf| {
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

/// The user profile folder the system names (`dirs` asks the shell, not the
/// environment, on Windows).
#[cfg(windows)]
pub fn account_home() -> Option<PathBuf> {
    dirs::home_dir()
}

/// Call `call` with a buffer, a bigger one each time it answers `Err(retry)`
/// (`ERANGE`), until it answers or the buffer would pass 1 MiB. `Ok(None)` is
/// an answer ("no such entry"), not a reason to retry.
pub fn grow_buffer<T>(
    retry: i32,
    mut call: impl FnMut(&mut [u8]) -> Result<Option<T>, i32>,
) -> Option<T> {
    let mut size = 1024;
    while size <= 1 << 20 {
        let mut buf = vec![0u8; size];
        match call(&mut buf) {
            Ok(v) => return v,
            Err(e) if e == retry => size *= 2,
            Err(_) => return None,
        }
    }
    None
}

/// When `path` itself was created, if the system and the filesystem say.
pub fn created_of(path: &Path) -> Option<std::time::SystemTime> {
    fs::symlink_metadata(path).and_then(|m| m.created()).ok()
}

/// `id`, if it tells one file from another: some file servers give 0 as the
/// number of every file.
fn usable_id(id: FileId, remote: bool) -> io::Result<FileId> {
    if remote && id.1 == 0 {
        let why = crate::i18n::t(
            "서버가 0을 주어 다른 항목과 구별할 수 없음",
            "the server gives 0, which tells no item from another",
        );
        let why = io::Error::new(io::ErrorKind::Unsupported, why);
        return Err(at_step(crate::i18n::t("파일 번호", "file id"), why));
    }
    Ok(id)
}

/// Take the identity of `path` and of its resolved parent now.
pub fn record_of(path: &Path, probe: &Probe<'_>) -> io::Result<Record> {
    let at = physical(path)?;
    let id = (probe.id_of)(&at, false)
        .map_err(|e| at_step(crate::i18n::t("파일 번호", "file id"), e))?;
    let id = usable_id(id, crate::platform::on_another_computer(&at))?;
    let parent = at
        .parent()
        .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?
        .to_path_buf();
    let created = (probe.created)(&at);
    Ok(Record {
        id,
        parent,
        created,
    })
}

/// How [`other_filesystem_in`] ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MountScan {
    /// Everything inside is on the folder's own filesystem.
    Clean,
    /// This folder inside is on another one.
    Found(PathBuf),
    /// A folder could not be read, so what is inside it is not known:
    /// the folder, why, and whether for lack of rights.
    Unreadable(PathBuf, String, bool),
    Cancelled,
}

fn unreadable(path: PathBuf, e: &io::Error) -> MountScan {
    MountScan::Unreadable(path, e.to_string(), denied(e))
}

/// Look for a folder inside `root` that is on another filesystem than
/// `root_dev`, or that is the same folder as one of `danger` (home, what is
/// above it, a root: a bind mount of those shares the device but not the
/// way out). Reads only; never follows links; a folder that cannot be read
/// is skipped (the delete will fail on it by itself). One lookup per folder.
pub fn other_filesystem_in(
    root: &Path,
    root_dev: u64,
    probe: &Probe<'_>,
    danger: &[FileId],
    cancel: &dyn Fn() -> bool,
) -> MountScan {
    // each folder is looked at when it is found and again once its listing
    // is in: a folder swapped for another while it was read does not pass
    let mut stack: Vec<(PathBuf, Option<FileId>)> = match (probe.stat)(root) {
        Ok(id) => vec![(root.to_path_buf(), id)],
        Err(e) => return unreadable(root.to_path_buf(), &e),
    };
    while let Some((dir, before)) = stack.pop() {
        if cancel() {
            return MountScan::Cancelled;
        }
        let entries = match (probe.list)(&dir) {
            Ok(v) => v,
            Err(e) => return unreadable(dir, &e),
        };
        match (probe.stat)(&dir) {
            Ok(after) if after == before => {}
            Ok(_) => {
                let why = "it changed while it was read".to_string();
                return MountScan::Unreadable(dir, why, false);
            }
            Err(e) => return unreadable(dir, &e),
        }
        for e in entries {
            match e.is_dir {
                Ok(false) => continue,
                Ok(true) => {}
                Err(err) => return unreadable(e.path, &err),
            }
            let path = e.path;
            match (probe.stat)(&path) {
                Ok(Some(id)) if id.0 != root_dev || danger.contains(&id) => {
                    return MountScan::Found(path);
                }
                Ok(id) => stack.push((path, id)),
                Err(err) => return unreadable(path, &err),
            }
        }
    }
    MountScan::Clean
}

/// Run `remove` on `path`; on Windows, when it is refused and the item is
/// read-only, clear the attribute, try again, and put the attribute back if
/// that fails too. Elsewhere just `remove`.
#[cfg(windows)]
#[allow(clippy::permissions_set_readonly_false)] // Windows-only readonly attribute
pub fn remove_clearing_readonly(
    path: &Path,
    remove: &dyn Fn(&Path) -> io::Result<()>,
) -> io::Result<()> {
    let first = match remove(path) {
        Ok(()) => return Ok(()),
        Err(e) => e,
    };
    if first.kind() != io::ErrorKind::PermissionDenied {
        return Err(first);
    }
    // A link is never touched beyond its removal: its attributes may be the
    // target's, and a link is removed without needing them cleared.
    let Ok(meta) = fs::symlink_metadata(path) else {
        return Err(first);
    };
    if meta.file_type().is_symlink() || !meta.permissions().readonly() {
        return Err(first);
    }
    let mut cleared = meta.permissions();
    cleared.set_readonly(false);
    if fs::set_permissions(path, cleared).is_err() {
        return Err(first);
    }
    match remove(path) {
        Ok(()) => Ok(()),
        Err(e) => {
            // still there: as read-only as it was
            let _ = fs::set_permissions(path, meta.permissions());
            Err(e)
        }
    }
}

#[cfg(not(windows))]
pub fn remove_clearing_readonly(
    path: &Path,
    remove: &dyn Fn(&Path) -> io::Result<()>,
) -> io::Result<()> {
    remove(path)
}

#[cfg(test)]
mod inside_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::ffi::OsStr;
    use tempfile::{TempDir, tempdir};

    #[cfg(unix)]
    #[test]
    fn only_lack_of_rights_counts_as_denied() {
        let os = io::Error::from_raw_os_error;
        assert!(denied(&os(libc::EACCES)) && denied(&os(libc::EPERM)));
        for other in [libc::EROFS, libc::ENOENT, libc::EBUSY, libc::ENOTEMPTY] {
            assert!(!denied(&os(other)), "{other}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn what_could_not_go_for_lack_of_rights_is_named() {
        use std::os::unix::fs::PermissionsExt;
        // SAFETY: geteuid has no preconditions.
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let home = tempdir().unwrap();
        let t = tempdir().unwrap();
        let root = t.path().canonicalize().unwrap();
        let mode = |p: &Path, m| fs::set_permissions(p, fs::Permissions::from_mode(m)).unwrap();
        for d in ["keeps", "closed", "blind"] {
            fs::create_dir_all(root.join(d).join("sub")).unwrap();
            fs::write(root.join(d).join("f"), "x").unwrap();
        }
        fs::write(root.join("free"), "x").unwrap();
        let t = |p: &Path, kind| Target {
            path: p.to_path_buf(),
            kind,
            record: Ok(record_of(p, &Probe::real()).unwrap()),
            listing_stale: false,
        };
        let targets = [
            t(&root.join("keeps/f"), Kind::File),
            t(&root.join("closed"), Kind::Dir),
            t(&root.join("blind"), Kind::Dir),
            t(&root.join("free"), Kind::File),
        ];
        mode(&root.join("keeps"), 0o500);
        // cannot be listed, and listed but not looked into
        mode(&root.join("closed"), 0o000);
        mode(&root.join("blind"), 0o600);
        let r = delete_all(&targets, Some(home.path()), &[], &|| false, &mut |_, _| {});
        for d in ["keeps", "closed", "blind"] {
            mode(&root.join(d), 0o700);
        }
        let all: Vec<PathBuf> = targets[..3].iter().map(|t| t.path.clone()).collect();
        assert_eq!(r.denied, all, "{r:?}");
        assert!(!r.denied_partly, "{r:?}");

        // the folder itself is kept: emptied first, so partly gone
        let parent = root.join("keeps");
        let sub = parent.join("sub");
        fs::write(sub.join("g"), "x").unwrap();
        let targets = [t(&sub, Kind::Dir)];
        mode(&parent, 0o500);
        let r = delete_all(&targets, Some(home.path()), &[], &|| false, &mut |_, _| {});
        mode(&parent, 0o700);
        assert_eq!(r.denied, [sub.as_path()], "{r:?}");
        assert!(r.denied_partly, "{r:?}");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_locked_item_is_no_lack_of_rights() {
        use std::os::unix::ffi::OsStrExt;
        let lock = |p: &Path, flags| {
            let c = std::ffi::CString::new(p.as_os_str().as_bytes()).unwrap();
            // SAFETY: a valid path that ends in NUL.
            assert_eq!(unsafe { libc::chflags(c.as_ptr(), flags) }, 0);
        };
        let home = tempdir().unwrap();
        let t = tempdir().unwrap();
        let root = t.path().canonicalize().unwrap();
        fs::create_dir(root.join("d")).unwrap();
        let locked = [root.join("f"), root.join("d/g")];
        for f in &locked {
            fs::write(f, "x").unwrap();
            lock(f, libc::UF_IMMUTABLE);
        }
        let target = |name: &str, kind| Target {
            path: root.join(name),
            kind,
            record: Ok(record_of(&root.join(name), &Probe::real()).unwrap()),
            listing_stale: false,
        };
        let targets = [target("f", Kind::File), target("d", Kind::Dir)];
        let r = crate::i18n::with_lang(crate::i18n::Lang::En, || {
            delete_all(&targets, Some(home.path()), &[], &|| false, &mut |_, _| {})
        });
        let there = locked.each_ref().map(|f| f.exists());
        for f in &locked {
            lock(f, 0);
        }
        assert_eq!(there, [true, true]);
        assert!(r.denied.is_empty() && !r.denied_partly, "{r:?}");
        assert_eq!(r.failed.len(), 2, "{r:?}");
        for (_, why) in &r.failed {
            assert!(why.contains("Get Info"), "{why}");
        }
    }

    #[test]
    fn a_wide_answer_is_asked_again_until_it_fits() {
        for len in [0usize, 5, 259, 260, 261, 4000] {
            let want: Vec<u16> = (0..len).map(|i| b'a' as u16 + (i % 26) as u16).collect();
            let mut calls = 0;
            let got = wide_answer(|buf| {
                calls += 1;
                // as Windows does: the length without the NUL when it fits,
                // else the room it wants, NUL included
                if want.len() < buf.len() {
                    buf[..want.len()].copy_from_slice(&want);
                    Ok(want.len())
                } else {
                    Ok(want.len() + 1)
                }
            });
            if len == 0 {
                // nothing at all is no path
                assert!(got.is_err());
            } else {
                assert_eq!(got.unwrap(), want, "{len}");
                assert_eq!(calls, if len < 260 { 1 } else { 2 }, "{len}");
            }
        }
    }

    #[test]
    fn a_wide_answer_that_grows_between_the_calls_is_asked_once_more() {
        let mut wants = [300usize, 700, 700].into_iter();
        let got = wide_answer(|buf| {
            let len = wants.next().unwrap();
            if len < buf.len() {
                buf[..len].fill(7);
                Ok(len)
            } else {
                Ok(len + 1)
            }
        });
        assert_eq!(got.unwrap(), vec![7u16; 700]);
    }

    #[test]
    fn a_wide_call_that_fails_says_why() {
        let got = wide_answer(|_| Err(io::ErrorKind::PermissionDenied.into()));
        assert_eq!(got.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
    }

    #[test]
    fn a_name_that_normalizes_is_asked_for_once() {
        let mut asked = Vec::new();
        let got = normalized_or_opened(|opened| {
            asked.push(opened);
            Ok("normalized")
        });
        assert_eq!((got.unwrap(), asked), ("normalized", vec![false]));
    }

    #[test]
    fn the_opened_name_is_the_answer_when_the_normalized_one_fails() {
        let mut asked = Vec::new();
        let got = normalized_or_opened(|opened| {
            asked.push(opened);
            match opened {
                false => Err(io::ErrorKind::PermissionDenied.into()),
                true => Ok("opened"),
            }
        });
        assert_eq!((got.unwrap(), asked), ("opened", vec![false, true]));
    }

    #[test]
    fn when_both_names_fail_the_first_error_is_told() {
        let got: io::Result<()> = normalized_or_opened(|opened| {
            Err(match opened {
                false => io::ErrorKind::PermissionDenied,
                true => io::ErrorKind::Unsupported,
            }
            .into())
        });
        assert_eq!(got.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
    }

    #[test]
    fn a_path_that_cannot_be_followed_says_at_which_step() {
        let t = tempfile::tempdir().unwrap();
        let gone = t.path().join("없는 '폴더'");
        for (lang, open, query) in [
            (crate::i18n::Lang::Ko, "열기: ", "경로 확인: "),
            (crate::i18n::Lang::En, "open: ", "final path: "),
        ] {
            crate::i18n::with_lang(lang, || {
                // (Windows opens first; elsewhere it is one call)
                let step = if cfg!(windows) { open } else { query };
                let e = final_path(&gone).unwrap_err();
                assert_eq!(e.kind(), io::ErrorKind::NotFound);
                assert!(e.to_string().starts_with(step), "{e}");
                let e = record_of(&gone.join("a"), &Probe::real()).unwrap_err();
                assert!(e.to_string().starts_with(step), "{e}");
            });
        }
    }

    #[test]
    fn a_file_id_that_cannot_be_read_says_so() {
        let t = tempfile::tempdir().unwrap();
        let file = t.path().join("set up.dmg");
        fs::write(&file, "x").unwrap();
        let probe = Probe {
            id_of: &|_, _| Err(io::ErrorKind::PermissionDenied.into()),
            ..Probe::real()
        };
        for (lang, step) in [
            (crate::i18n::Lang::Ko, "파일 번호: "),
            (crate::i18n::Lang::En, "file id: "),
        ] {
            crate::i18n::with_lang(lang, || {
                let e = record_of(&file, &probe).unwrap_err();
                assert_eq!(e.kind(), io::ErrorKind::PermissionDenied);
                assert!(e.to_string().starts_with(step), "{e}");
            });
        }
    }

    /// The records keep the form that `canonicalize` gives (on Windows it is
    /// our own open and `GetFinalPathNameByHandleW`).
    #[test]
    fn the_final_path_is_what_canonicalize_gives() {
        let t = tempfile::tempdir().unwrap();
        let sub = t.path().join("한글 폴더");
        fs::create_dir(&sub).unwrap();
        for dir in [t.path(), &sub] {
            assert_eq!(final_path(dir).unwrap(), fs::canonicalize(dir).unwrap());
        }
        assert!(final_path(&t.path().join("none")).is_err());
    }

    #[test]
    fn why_an_item_could_not_be_checked_is_told_and_it_stays() {
        let t = tempfile::tempdir().unwrap();
        for name in ["set up.dmg", "한글 '문서'.txt"] {
            let path = t.path().join(name);
            fs::write(&path, "x").unwrap();
            let target = Target {
                path: path.clone(),
                kind: Kind::File,
                record: Err(Some("액세스가 거부되었습니다. (os error 5)".into())),
                listing_stale: false,
            };
            for (lang, said) in [
                (crate::i18n::Lang::Ko, "삭제 거부: 항목을 확인하지 못함: "),
                (
                    crate::i18n::Lang::En,
                    "Refused: the item could not be checked: ",
                ),
            ] {
                crate::i18n::with_lang(lang, || {
                    let done = delete_all(
                        std::slice::from_ref(&target),
                        None,
                        &[],
                        &|| false,
                        &mut |_, _| {},
                    );
                    assert!(done.deleted.is_empty() && path.exists());
                    assert_eq!(
                        done.failed[0].1,
                        format!("{said}액세스가 거부되었습니다. (os error 5)")
                    );
                });
            }
        }
    }

    #[test]
    fn a_refusal_of_hdirs_own_is_not_denied() {
        let home = tempdir().unwrap();
        let t = tempdir().unwrap();
        fs::write(t.path().join("f"), "x").unwrap();
        let mut target = Target {
            path: t.path().join("f"),
            kind: Kind::File,
            record: Err(None),
            listing_stale: false,
        };
        let r = delete_all(
            &[target.clone()],
            Some(home.path()),
            &[],
            &|| false,
            &mut |_, _| {},
        );
        assert!(r.denied.is_empty() && r.failed.len() == 1, "{r:?}");
        target.record = Ok(record_of(&target.path, &Probe::real()).unwrap());
        target.listing_stale = true;
        let r = delete_all(&[target], Some(home.path()), &[], &|| false, &mut |_, _| {});
        assert!(r.denied.is_empty() && r.failed.len() == 1, "{r:?}");
    }

    fn p(s: &str) -> PathBuf {
        PathBuf::from(s)
    }

    fn homes(s: &[&str]) -> Vec<PathBuf> {
        s.iter().map(|h| p(h)).collect()
    }

    /// Delete with a home folder elsewhere and no cancelling.
    fn run(targets: &[Target]) -> (Report, TempDir) {
        let home = tempdir().unwrap();
        let r = delete_all(targets, Some(home.path()), &[], &|| false, &mut |_, _| {});
        (r, home)
    }

    /// A target as the dialog would have recorded it.
    fn target(path: &Path, kind: Kind) -> Target {
        Target {
            path: path.to_path_buf(),
            kind,
            record: record_of(path, &Probe::real()).map_err(|e| Some(e.to_string())),
            listing_stale: false,
        }
    }

    fn file(path: &Path) -> Target {
        target(path, Kind::File)
    }

    fn dir(path: &Path) -> Target {
        target(path, Kind::Dir)
    }

    fn link(path: &Path) -> Target {
        target(path, Kind::Link)
    }

    /// A folder `d` with a file, a subfolder and a file in that.
    fn tree(d: &Path) {
        fs::create_dir_all(d.join("sub")).unwrap();
        fs::write(d.join("a.txt"), "a").unwrap();
        fs::write(d.join("sub").join("b.txt"), "b").unwrap();
    }

    // ---- is_system(): pure, paths only ----

    #[cfg(unix)]
    #[test]
    fn the_systems_folders_are_named_but_not_what_is_in_them() {
        let sys = system_folders();
        for yes in [
            "/bin",
            "/usr",
            "/usr/.",
            "/home",
            "/Users",
            "/tmp",
            "/private/tmp",
            "/usr/",
            "/etc",
            "/usr/local",
            "/var/lib",
            "/Applications",
            "/private/etc",
            "/Volumes",
            "/root",
            "/opt",
        ] {
            assert!(is_system(Path::new(yes), &sys), "{yes}");
        }
        for no in [
            "/opt/foo",
            "/usr/local/bin/x",
            "/Applications/Some.app",
            "/etc/hosts",
            "/Volumes/USB",
            "/home/u/usr",
            "/usrx",
            "/tmp/x",
            "/home/u",
            "/Users/u",
        ] {
            assert!(!is_system(Path::new(no), &sys), "{no}");
        }
        let odd = is_system(Path::new("/applications"), &sys);
        assert_eq!(odd, cfg!(target_os = "macos"), "case counts elsewhere");
    }

    #[cfg(windows)]
    #[test]
    fn the_systems_folders_are_named_but_not_what_is_in_them() {
        // Windows on D:, and the old names on it too
        let env = |k: &str| -> Option<OsString> {
            match k {
                "SystemDrive" => Some("D:".into()),
                "SystemRoot" => Some(r"D:\WinNT".into()),
                "ProgramFiles" => Some(r"E:\Programs".into()),
                _ => None,
            }
        };
        let sys = windows_folders(&env);
        for yes in [
            r"D:\Windows",
            r"d:\winnt",
            r"\\?\D:\WINDOWS",
            r"D:\Program Files",
            r"D:\Program Files (x86)",
            r"D:\ProgramData",
            r"D:\Users",
            r"e:\programs",
            r"C:\System Volume Information",
            r"F:\$RECYCLE.BIN",
        ] {
            assert!(is_system(Path::new(yes), &sys), "{yes}");
        }
        for no in [
            r"D:\Windows\Temp",
            r"D:\Program Files\App",
            r"C:\Windows",
            r"D:\Users\Public",
            r"D:\x\$Recycle.Bin",
            r"D:\Windows.old",
            r"D:\",
        ] {
            assert!(!is_system(Path::new(no), &sys), "{no}");
        }
        // nothing is known: the usual places on C:
        let sys = windows_folders(&|_| None);
        assert!(is_system(Path::new(r"C:\Windows"), &sys));
        assert!(is_system(Path::new(r"C:\Users"), &sys));
    }

    /// Under another name it is still the same folder (a junction in the path,
    /// a short name, a bind mount).
    #[test]
    fn a_system_folder_is_known_by_identity_too() {
        let t = tempdir().unwrap();
        let home = tempdir().unwrap();
        let sys = t.path().join("sys");
        tree(&sys);
        let probe = Probe {
            // the list names it by a path that looks different
            id_of: &|p, follow| {
                if p == Path::new("/elsewhere/sys") || p == Path::new(r"Q:\sys") {
                    file_id(&t.path().join("sys"), follow)
                } else {
                    file_id(p, follow)
                }
            },
            ..Probe::real()
        };
        let named = PathBuf::from(if cfg!(windows) {
            r"Q:\sys"
        } else {
            "/elsewhere/sys"
        });
        let r = delete_all_with(
            &[dir(&sys)],
            Some(home.path()),
            &[named],
            &probe,
            &|| false,
            &mut |_, _| {},
        );
        assert!(r.deleted.is_empty() && sys.join("a.txt").exists());
        assert!(r.failed[0].1.contains("시스템 폴더"), "{:?}", r.failed);
    }

    /// A batch with a refused folder in it deletes nothing at all. (Never `/`
    /// or a real home here: what is refused is deleted if a check breaks. The
    /// rules for those are tried on [`protected`], which deletes nothing.)
    #[test]
    fn one_protected_item_refuses_the_whole_batch() {
        let t = tempdir().unwrap();
        let home = t.path().join("home");
        let sys = t.path().join("sys");
        let above = dir(t.path());
        fs::create_dir(&home).unwrap();
        tree(&sys);
        for bad in [dir(&sys), dir(&home), above] {
            let f = t.path().join("f.txt");
            fs::write(&f, "x").unwrap();
            let r = delete_all(
                &[file(&f), bad.clone()],
                Some(&home),
                std::slice::from_ref(&sys),
                &|| false,
                &mut |_, _| {},
            );
            assert!(r.deleted.is_empty() && f.exists(), "{bad:?}");
            assert_eq!(r.failed.len(), 2);
            assert_eq!(r.failed[0].0, bad.path, "the reason comes first");
            assert!(r.failed[1].1.contains("아무것도 지우지 않음"), "{r:?}");
            assert!(sys.join("a.txt").exists() && home.exists());
        }
    }

    /// What cannot be identified cannot be ruled out; what is not there can.
    #[test]
    fn a_system_folder_that_cannot_be_identified_refuses_everything() {
        let t = tempdir().unwrap();
        let home = tempdir().unwrap();
        let f = t.path().join("f.txt");
        let sys = t.path().join("sys");
        for (kind, gone) in [
            (io::ErrorKind::PermissionDenied, false),
            (io::ErrorKind::NotFound, true),
        ] {
            fs::write(&f, "x").unwrap();
            let probe = Probe {
                id_of: &|p, follow| {
                    if p == sys {
                        Err(io::Error::from(kind))
                    } else {
                        file_id(p, follow)
                    }
                },
                ..Probe::real()
            };
            let r = delete_all_with(
                &[file(&f)],
                Some(home.path()),
                std::slice::from_ref(&sys),
                &probe,
                &|| false,
                &mut |_, _| {},
            );
            assert_eq!(!f.exists(), gone, "{kind:?}: {r:?}");
            assert_eq!(r.deleted.len(), usize::from(gone));
        }
    }

    /// A link of the user's that leads to a system folder is only a link.
    #[test]
    fn a_link_to_a_system_folder_can_go() {
        let t = tempdir().unwrap();
        let home = tempdir().unwrap();
        let sys = t.path().join("sys");
        let l = t.path().join("link");
        tree(&sys);
        #[cfg(unix)]
        std::os::unix::fs::symlink(&sys, &l).unwrap();
        #[cfg(windows)]
        {
            // a junction needs no privilege
            let ok = std::process::Command::new("cmd")
                .args(["/c", "mklink", "/J"])
                .arg(&l)
                .arg(&sys)
                .output()
                .unwrap();
            assert!(ok.status.success(), "{ok:?}");
        }
        let r = delete_all(
            &[link(&l)],
            Some(home.path()),
            std::slice::from_ref(&sys),
            &|| false,
            &mut |_, _| {},
        );
        assert_eq!(r.deleted, std::slice::from_ref(&l), "{r:?}");
        assert!(fs::symlink_metadata(&l).is_err() && sys.join("a.txt").exists());
    }

    /// Other spellings of the same folder: a short 8.3 name, a dot at the
    /// end (Windows drops it), other letter case.
    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn other_spellings_of_a_system_folder_are_refused() {
        let t = tempdir().unwrap();
        let home = tempdir().unwrap();
        let sys = t.path().join("System Folder");
        tree(&sys);
        for name in [
            "SYSTEM~1",
            "System Folder.",
            "SYSTEM FOLDER",
            "System Folder",
        ] {
            let r = delete_all(
                &[dir(&t.path().join(name))],
                Some(home.path()),
                std::slice::from_ref(&sys),
                &|| false,
                &mut |_, _| {},
            );
            assert!(r.deleted.is_empty(), "{name}: {r:?}");
            assert!(sys.join("sub").join("b.txt").exists(), "{name}");
        }
    }

    // ---- protected(): pure, paths only ----

    #[test]
    fn a_root_is_refused() {
        assert_eq!(
            protected(Path::new("/"), &homes(&["/home/u"])),
            Some(Refusal::Root)
        );
    }

    #[test]
    fn home_and_everything_above_it_is_refused() {
        let h = homes(&["/home/u/x"]);
        assert_eq!(protected(Path::new("/home/u/x"), &h), Some(Refusal::Home));
        assert_eq!(
            protected(Path::new("/home/u"), &h),
            Some(Refusal::AboveHome)
        );
        assert_eq!(protected(Path::new("/home"), &h), Some(Refusal::AboveHome));
        assert_eq!(protected(Path::new("/"), &h), Some(Refusal::Root));
    }

    #[test]
    fn things_beside_or_below_home_are_allowed() {
        let h = homes(&["/home/u/x"]);
        for ok in [
            "/home/u/x/y",
            "/home/u/x/y/z",
            "/home/other",
            "/home/u/xx",
            "/tmp/a",
        ] {
            assert_eq!(protected(Path::new(ok), &h), None, "{ok}");
        }
    }

    #[test]
    fn any_spelling_of_home_protects() {
        // as written and resolved (a symlinked home)
        let h = homes(&["/home/u", "/data/u"]);
        assert_eq!(protected(Path::new("/data"), &h), Some(Refusal::AboveHome));
        assert_eq!(protected(Path::new("/data/u"), &h), Some(Refusal::Home));
        assert_eq!(protected(Path::new("/home"), &h), Some(Refusal::AboveHome));
        assert_eq!(protected(Path::new("/data/other"), &h), None);
    }

    /// What [`delete_all`] asks of every item, for a root: nothing is deleted
    /// by asking, whatever the answer. (That it does ask:
    /// `one_protected_item_refuses_the_whole_batch`.)
    #[test]
    fn a_root_is_refused_where_a_delete_asks() {
        let roots: &[&str] = match cfg!(windows) {
            true => &["/", r"C:\", r"\\?\C:\"],
            false => &["/", "//", "/."],
        };
        for root in roots {
            let why = never(Path::new(root), &[], &[], (&[], &[]), &Probe::real());
            let root_rule = Refusal::Root.message();
            assert_eq!(why.as_deref(), Some(&*root_rule), "{root}");
        }
    }

    #[test]
    fn no_home_to_compare_with_still_refuses_a_root() {
        assert_eq!(protected(Path::new("/"), &[]), Some(Refusal::Root));
        assert_eq!(protected(Path::new("/a"), &[]), None);
    }

    #[test]
    fn unusable_paths_are_refused() {
        let h = homes(&["/home/u"]);
        for bad in ["", "rel/path", "a", "/a/..", "/a/../b", "."] {
            assert_eq!(
                protected(Path::new(bad), &h),
                Some(Refusal::Invalid),
                "{bad:?}"
            );
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn names_differing_in_case_are_different_folders_on_linux() {
        let h = homes(&["/home/u"]);
        assert_eq!(protected(Path::new("/Home"), &h), None);
        assert_eq!(protected(Path::new("/home/U"), &h), None);
    }

    #[cfg(windows)]
    #[test]
    fn windows_drive_roots_and_share_roots_are_refused() {
        let h = homes(&[r"C:\Users\Bob"]);
        for root in [r"C:\", r"c:\", r"\\?\C:\", r"\\srv\share\", r"D:\"] {
            assert_eq!(
                protected(Path::new(root), &h),
                Some(Refusal::Root),
                "{root}"
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_compares_case_insensitively_and_ignores_the_verbatim_prefix() {
        let h = homes(&[r"C:\Users\Bob"]);
        assert_eq!(
            protected(Path::new(r"c:\USERS\bob"), &h),
            Some(Refusal::Home)
        );
        assert_eq!(
            protected(Path::new(r"\\?\C:\Users\Bob"), &h),
            Some(Refusal::Home)
        );
        assert_eq!(
            protected(Path::new(r"\\?\c:\users"), &h),
            Some(Refusal::AboveHome)
        );
        assert_eq!(
            protected(Path::new(r"C:\USERS"), &h),
            Some(Refusal::AboveHome)
        );
        assert_eq!(protected(Path::new(r"C:\Users\Bob\Docs"), &h), None);
        assert_eq!(protected(Path::new(r"C:\Users\Bobby"), &h), None);
        assert_eq!(protected(Path::new(r"D:\Users\Bob"), &h), None);
        // a drive-relative path is no usable path
        assert_eq!(protected(Path::new(r"C:Users"), &h), Some(Refusal::Invalid));
    }

    // ---- Kind ----

    #[test]
    fn kinds_follow_the_panel_listing() {
        assert_eq!(Kind::of_entry(&EntryKind::Parent), None);
        assert_eq!(Kind::of_entry(&EntryKind::File), Some(Kind::File));
        assert_eq!(Kind::of_entry(&EntryKind::Dir), Some(Kind::Dir));
        for target_is_dir in [true, false] {
            assert_eq!(
                Kind::of_entry(&EntryKind::Symlink { target_is_dir }),
                Some(Kind::Link)
            );
        }
        let t = tempdir().unwrap();
        fs::write(t.path().join("f"), "x").unwrap();
        let m = |n: &str| fs::symlink_metadata(t.path().join(n)).unwrap();
        assert_eq!(Kind::of_meta(&m("f")), Kind::File);
        assert_eq!(
            Kind::of_meta(&fs::symlink_metadata(t.path()).unwrap()),
            Kind::Dir
        );
    }

    // ---- deleting ----

    #[test]
    fn files_and_whole_folders_are_deleted_and_reported_in_order() {
        let t = tempdir().unwrap();
        let (f, d) = (t.path().join("f.txt"), t.path().join("d"));
        fs::write(&f, "x").unwrap();
        tree(&d);
        let (r, _h) = run(&[file(&f), dir(&d)]);
        assert_eq!(r.deleted, vec![f.clone(), d.clone()]);
        assert!(r.failed.is_empty() && !r.cancelled && r.untouched == 0);
        assert!(!f.exists() && !d.exists());
    }

    #[test]
    fn awkward_names_are_deleted_like_any_other() {
        let t = tempdir().unwrap();
        let mut names = vec![
            "with space.txt",
            "한글 이름.txt",
            "it's a.txt",
            "-rf",
            "$HOME `x` ;&.txt",
            "[a].txt",
        ];
        // not allowed in Windows names
        if cfg!(unix) {
            names.extend(["q\"uote\".txt", "pipe|star*?.txt", "new\nline.txt"]);
        }
        let targets: Vec<Target> = names
            .iter()
            .map(|n| {
                let p = t.path().join(n);
                fs::write(&p, "x").unwrap();
                file(&p)
            })
            .collect();
        let (r, _h) = run(&targets);
        assert_eq!(r.deleted.len(), names.len(), "{:?}", r.failed);
        assert_eq!(fs::read_dir(t.path()).unwrap().count(), 0);
    }

    // macOS refuses to create such a name
    #[cfg(target_os = "linux")]
    #[test]
    fn a_name_that_is_not_utf8_is_deleted() {
        use std::os::unix::ffi::OsStrExt;
        let t = tempdir().unwrap();
        let p = t.path().join(OsStr::from_bytes(b"bad\xff\xfe.txt"));
        fs::write(&p, "x").unwrap();
        let (r, _h) = run(&[file(&p)]);
        assert_eq!(r.deleted, vec![p.clone()], "{:?}", r.failed);
        assert!(!p.exists());
    }

    #[test]
    fn one_failure_does_not_stop_the_rest() {
        let t = tempdir().unwrap();
        let (a, gone, c) = (
            t.path().join("a"),
            t.path().join("gone"),
            t.path().join("c"),
        );
        fs::write(&a, "x").unwrap();
        fs::write(&c, "x").unwrap();
        let (r, _h) = run(&[file(&a), file(&gone), file(&c)]);
        assert_eq!(r.deleted, vec![a, c]);
        assert_eq!(r.failed.len(), 1);
        assert_eq!(r.failed[0].0, gone);
        assert!(!r.failed[0].1.is_empty());
        assert!(!r.cancelled);
    }

    // ---- the kind is checked again just before ----

    #[test]
    fn a_file_that_became_a_folder_is_not_deleted() {
        let t = tempdir().unwrap();
        let d = t.path().join("was-a-file");
        tree(&d);
        let (r, _h) = run(&[file(&d)]);
        assert!(r.deleted.is_empty());
        assert_eq!(r.failed.len(), 1);
        let why = &r.failed[0].1;
        assert!(why.contains("파일") && why.contains("폴더"), "{why}");
        assert!(
            d.join("sub").join("b.txt").exists(),
            "nothing inside was touched"
        );
    }

    #[test]
    fn a_folder_that_became_a_file_is_not_deleted() {
        let t = tempdir().unwrap();
        let f = t.path().join("was-a-dir");
        fs::write(&f, "precious").unwrap();
        let (r, _h) = run(&[dir(&f)]);
        assert!(r.deleted.is_empty());
        assert_eq!(r.failed.len(), 1);
        assert_eq!(fs::read_to_string(&f).unwrap(), "precious");
    }

    #[test]
    fn a_link_where_a_folder_was_confirmed_is_not_followed_or_deleted() {
        // what was confirmed as a real folder must not be a link now
        let t = tempdir().unwrap();
        let (target, l) = (t.path().join("target"), t.path().join("l"));
        tree(&target);
        make_dir_link(&l, &target);
        let (r, _h) = run(&[dir(&l)]);
        assert!(r.deleted.is_empty());
        assert_eq!(r.failed.len(), 1);
        assert!(l.symlink_metadata().is_ok(), "the link is still there");
        assert!(target.join("a.txt").exists());
    }

    #[test]
    fn something_else_where_a_link_was_confirmed_is_not_deleted() {
        let t = tempdir().unwrap();
        let f = t.path().join("was-a-link");
        fs::write(&f, "x").unwrap();
        let (r, _h) = run(&[link(&f)]);
        assert!(r.deleted.is_empty());
        assert_eq!(r.failed.len(), 1);
        assert!(f.exists());
    }

    // ---- links: removed as links, never followed ----

    /// A link to the folder `target` at `l` (a junction on Windows, which
    /// needs no privilege; a symlink elsewhere).
    fn make_dir_link(l: &Path, target: &Path) {
        #[cfg(unix)]
        std::os::unix::fs::symlink(target, l).unwrap();
        #[cfg(windows)]
        {
            let o = std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(l)
                .arg(target)
                .output()
                .expect("cmd.exe must run for the junction tests");
            assert!(
                o.status.success(),
                "mklink /J failed (the junction tests cannot run): {} {}",
                String::from_utf8_lossy(&o.stdout),
                String::from_utf8_lossy(&o.stderr)
            );
        }
    }

    #[test]
    fn a_top_level_link_to_a_folder_goes_but_not_what_it_points_to() {
        let t = tempdir().unwrap();
        let (target, l) = (t.path().join("target"), t.path().join("l"));
        tree(&target);
        make_dir_link(&l, &target);
        assert_eq!(
            Kind::of_meta(&fs::symlink_metadata(&l).unwrap()),
            Kind::Link
        );
        let (r, _h) = run(&[link(&l)]);
        assert_eq!(r.deleted, vec![l.clone()], "{:?}", r.failed);
        assert!(l.symlink_metadata().is_err(), "the link is gone");
        assert!(target.join("a.txt").exists() && target.join("sub").join("b.txt").exists());
    }

    #[test]
    fn a_link_inside_a_deleted_folder_is_not_followed() {
        let t = tempdir().unwrap();
        let (target, d) = (t.path().join("target"), t.path().join("d"));
        tree(&target);
        tree(&d);
        make_dir_link(&d.join("j"), &target);
        let (r, _h) = run(&[dir(&d)]);
        assert_eq!(r.deleted, vec![d.clone()], "{:?}", r.failed);
        assert!(!d.exists());
        assert!(target.join("a.txt").exists() && target.join("sub").join("b.txt").exists());
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_to_files_and_dangling_ones_are_removed_as_links() {
        let t = tempdir().unwrap();
        let real = t.path().join("real.txt");
        fs::write(&real, "keep").unwrap();
        let (to_file, dangling) = (t.path().join("to_file"), t.path().join("dangling"));
        std::os::unix::fs::symlink(&real, &to_file).unwrap();
        std::os::unix::fs::symlink(t.path().join("nowhere"), &dangling).unwrap();
        let (r, _h) = run(&[link(&to_file), link(&dangling)]);
        assert_eq!(r.deleted.len(), 2, "{:?}", r.failed);
        assert_eq!(fs::read_to_string(&real).unwrap(), "keep");
        assert!(to_file.symlink_metadata().is_err() && dangling.symlink_metadata().is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_fifo_is_deleted_without_being_opened() {
        let t = tempdir().unwrap();
        let f = t.path().join("fifo");
        let c = std::ffi::CString::new(f.to_str().unwrap()).unwrap();
        // SAFETY: a valid NUL-terminated path and a plain mode.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        assert_eq!(
            Kind::of_meta(&fs::symlink_metadata(&f).unwrap()),
            Kind::File
        );
        let (r, _h) = run(&[file(&f)]);
        assert_eq!(r.deleted.len(), 1, "{:?}", r.failed);
        assert!(f.symlink_metadata().is_err());
    }

    // ---- refused: root, home, above home ----

    #[test]
    fn the_home_folder_and_a_folder_above_it_are_not_deleted() {
        let t = tempdir().unwrap();
        let home = t.path().join("h");
        let inside = home.join("keep.txt");
        fs::create_dir(&home).unwrap();
        fs::write(&inside, "x").unwrap();
        let r = delete_all(
            &[dir(&home), dir(t.path())],
            Some(&home),
            &[],
            &|| false,
            &mut |_, _| {},
        );
        assert!(r.deleted.is_empty());
        assert_eq!(r.failed.len(), 2);
        assert!(inside.exists());
        // a folder inside the home folder is fine
        let sub = home.join("sub");
        fs::create_dir(&sub).unwrap();
        let r = delete_all(&[dir(&sub)], Some(&home), &[], &|| false, &mut |_, _| {});
        assert_eq!(r.deleted, vec![sub]);
    }

    #[test]
    fn a_link_to_home_is_judged_by_where_it_stands_not_where_it_points() {
        // removing a link to the home folder removes only the link
        let t = tempdir().unwrap();
        let home = t.path().join("h");
        fs::create_dir(&home).unwrap();
        fs::write(home.join("keep.txt"), "x").unwrap();
        let l = t.path().join("to-home");
        make_dir_link(&l, &home);
        let r = delete_all(&[link(&l)], Some(&home), &[], &|| false, &mut |_, _| {});
        assert_eq!(r.deleted, vec![l], "{:?}", r.failed);
        assert!(home.join("keep.txt").exists());
    }

    #[test]
    fn a_path_that_reaches_home_through_a_link_is_refused() {
        // /t/via/ -> /t/h/sub...: the folder reached through the link is the home
        let t = tempdir().unwrap();
        let home = t.path().join("h");
        fs::create_dir(&home).unwrap();
        fs::write(home.join("keep.txt"), "x").unwrap();
        let via = t.path().join("via");
        make_dir_link(&via, t.path());
        // `via/h` is the home folder spelled through a link
        let spelled = via.join("h");
        let r = delete_all(
            &[dir(&spelled)],
            Some(&home),
            &[],
            &|| false,
            &mut |_, _| {},
        );
        assert!(r.deleted.is_empty(), "{:?}", r.deleted);
        assert!(home.join("keep.txt").exists());
    }

    #[test]
    fn nothing_is_deleted_when_the_home_folder_is_unknown() {
        let t = tempdir().unwrap();
        let f = t.path().join("f");
        fs::write(&f, "x").unwrap();
        let probe = Probe {
            account_home: &|| None,
            ..Probe::real()
        };
        let r = delete_all_with(&[file(&f)], None, &[], &probe, &|| false, &mut |_, _| {});
        assert!(r.deleted.is_empty());
        assert_eq!(r.failed.len(), 1);
        assert!(f.exists());
    }

    // ---- cancel and progress ----

    #[test]
    fn cancelling_stops_before_the_next_item_and_counts_the_rest() {
        let t = tempdir().unwrap();
        let paths: Vec<PathBuf> = (0..4).map(|i| t.path().join(format!("f{i}"))).collect();
        for p in &paths {
            fs::write(p, "x").unwrap();
        }
        let targets: Vec<Target> = paths.iter().map(|p| file(p)).collect();
        let stop = std::sync::atomic::AtomicBool::new(false);
        let home = tempdir().unwrap();
        let r = delete_all(
            &targets,
            Some(home.path()),
            &[],
            &|| stop.load(std::sync::atomic::Ordering::SeqCst),
            &mut |done, _| {
                if done == 1 {
                    stop.store(true, std::sync::atomic::Ordering::SeqCst); // while the second item starts: it finishes, the third never starts
                }
            },
        );
        assert!(r.cancelled);
        assert_eq!(r.deleted, paths[..2].to_vec());
        assert_eq!(r.untouched, 2);
        assert!(paths[2].exists() && paths[3].exists());
    }

    #[test]
    fn progress_is_told_the_count_and_the_item_before_each_one() {
        let t = tempdir().unwrap();
        let paths: Vec<PathBuf> = (0..3).map(|i| t.path().join(format!("f{i}"))).collect();
        for p in &paths {
            fs::write(p, "x").unwrap();
        }
        let targets: Vec<Target> = paths.iter().map(|p| file(p)).collect();
        let seen = RefCell::new(Vec::new());
        let home = tempdir().unwrap();
        let r = delete_all(
            &targets,
            Some(home.path()),
            &[],
            &|| false,
            &mut |done, path| {
                seen.borrow_mut().push((done, path.to_path_buf()));
            },
        );
        assert_eq!(r.deleted.len(), 3);
        let want: Vec<(usize, PathBuf)> = paths.iter().cloned().enumerate().collect();
        assert_eq!(*seen.borrow(), want);
    }

    // ---- another filesystem inside a folder ----

    /// Pretend everything named `mnt` is on another disk.
    fn fake_dev(path: &Path) -> Option<u64> {
        Some(if path.file_name() == Some(OsStr::new("mnt")) {
            2
        } else {
            1
        })
    }

    fn fake_stat(path: &Path) -> io::Result<Option<FileId>> {
        Ok(fake_dev(path).map(|d| FileId(d, u64::MAX)))
    }

    fn with_stat<'a>(stat: &'a dyn Fn(&Path) -> io::Result<Option<FileId>>) -> Probe<'a> {
        Probe {
            stat,
            ..Probe::real()
        }
    }

    #[test]
    fn a_folder_holding_another_filesystem_is_left_whole() {
        let t = tempdir().unwrap();
        let d = t.path().join("d");
        fs::create_dir_all(d.join("deep").join("mnt")).unwrap();
        fs::write(d.join("deep").join("mnt").join("other-disk.txt"), "x").unwrap();
        fs::write(d.join("a.txt"), "x").unwrap();
        let home = tempdir().unwrap();
        let r = delete_all_with(
            &[dir(&d)],
            Some(home.path()),
            &[],
            &Probe {
                stat: &fake_stat,
                id_of: &file_id,
                ..Probe::real()
            },
            &|| false,
            &mut |_, _| {},
        );
        assert!(r.deleted.is_empty());
        assert_eq!(r.failed.len(), 1);
        let why = &r.failed[0].1;
        assert!(why.contains("mnt"), "names where it is: {why}");
        assert!(
            d.join("a.txt").exists(),
            "not even the files beside it went"
        );
        assert!(d.join("deep").join("mnt").join("other-disk.txt").exists());
    }

    #[test]
    fn a_mount_point_itself_is_not_emptied() {
        let t = tempdir().unwrap();
        let m = t.path().join("mnt");
        fs::create_dir(&m).unwrap();
        fs::write(m.join("other-disk.txt"), "x").unwrap();
        let home = tempdir().unwrap();
        let r = delete_all_with(
            &[dir(&m)],
            Some(home.path()),
            &[],
            &Probe {
                stat: &fake_stat,
                id_of: &file_id,
                ..Probe::real()
            },
            &|| false,
            &mut |_, _| {},
        );
        assert!(r.deleted.is_empty());
        assert_eq!(r.failed.len(), 1);
        assert!(m.join("other-disk.txt").exists());
    }

    #[test]
    fn the_scan_finds_the_nested_mount_and_does_not_enter_links() {
        let t = tempdir().unwrap();
        let d = t.path().join("d");
        fs::create_dir_all(d.join("x").join("mnt")).unwrap();
        assert_eq!(
            other_filesystem_in(&d, 1, &with_stat(&fake_stat), &[], &|| false),
            MountScan::Found(d.join("x").join("mnt"))
        );
        // a link to a folder with a mount in it is not entered
        let e = t.path().join("e");
        fs::create_dir(&e).unwrap();
        make_dir_link(&e.join("l"), &d);
        assert_eq!(
            other_filesystem_in(&e, 1, &with_stat(&fake_stat), &[], &|| false),
            MountScan::Clean
        );
    }

    #[test]
    fn the_scan_can_be_cancelled() {
        let t = tempdir().unwrap();
        fs::create_dir_all(t.path().join("a").join("b")).unwrap();
        assert_eq!(
            other_filesystem_in(t.path(), 1, &with_stat(&fake_stat), &[], &|| true),
            MountScan::Cancelled
        );
    }

    #[test]
    fn a_folder_with_a_failed_lookup_is_not_taken_for_a_mount() {
        let t = tempdir().unwrap();
        fs::create_dir_all(t.path().join("a")).unwrap();
        assert_eq!(
            other_filesystem_in(t.path(), 1, &with_stat(&|_| Ok(None)), &[], &|| false),
            MountScan::Clean
        );
    }

    #[cfg(unix)]
    #[test]
    fn an_ordinary_tree_is_not_taken_for_a_mount_on_unix() {
        let t = tempdir().unwrap();
        let d = t.path().join("d");
        tree(&d);
        let dev = stat_of(&d).unwrap().expect("device of a folder").0;
        assert_eq!(
            other_filesystem_in(&d, dev, &with_stat(&stat_of), &[], &|| false),
            MountScan::Clean
        );
        let (r, _h) = run(&[dir(&d)]);
        assert_eq!(r.deleted, vec![d], "{:?}", r.failed);
    }

    // ---- Windows read-only ----

    #[cfg(windows)]
    fn set_readonly(p: &Path) {
        let mut perm = fs::metadata(p).unwrap().permissions();
        perm.set_readonly(true);
        fs::set_permissions(p, perm).unwrap();
    }

    #[cfg(windows)]
    fn is_readonly(p: &Path) -> bool {
        fs::metadata(p).unwrap().permissions().readonly()
    }

    #[cfg(windows)]
    #[test]
    fn read_only_files_and_folders_are_deleted() {
        let t = tempdir().unwrap();
        let f = t.path().join("ro.txt");
        fs::write(&f, "x").unwrap();
        set_readonly(&f);
        let d = t.path().join("d");
        tree(&d);
        set_readonly(&d.join("a.txt"));
        set_readonly(&d.join("sub").join("b.txt"));
        set_readonly(&d.join("sub"));
        set_readonly(&d);
        let empty = t.path().join("empty");
        fs::create_dir(&empty).unwrap();
        set_readonly(&empty);
        let (r, _h) = run(&[file(&f), dir(&d), dir(&empty)]);
        assert_eq!(r.deleted.len(), 3, "{:?}", r.failed);
        assert!(!f.exists() && !d.exists() && !empty.exists());
    }

    #[cfg(windows)]
    #[test]
    fn a_refused_delete_clears_read_only_and_tries_again() {
        let t = tempdir().unwrap();
        let f = t.path().join("ro.txt");
        fs::write(&f, "x").unwrap();
        set_readonly(&f);
        let calls = Cell::new(0);
        let r = remove_clearing_readonly(&f, &|p| {
            calls.set(calls.get() + 1);
            if is_readonly(p) {
                Err(io::Error::from(io::ErrorKind::PermissionDenied))
            } else {
                Ok(())
            }
        });
        assert!(r.is_ok());
        assert_eq!(calls.get(), 2);
    }

    #[cfg(windows)]
    #[test]
    fn when_the_delete_fails_anyway_read_only_is_put_back() {
        let t = tempdir().unwrap();
        let f = t.path().join("ro.txt");
        fs::write(&f, "x").unwrap();
        set_readonly(&f);
        let d = t.path().join("d");
        fs::create_dir(&d).unwrap();
        set_readonly(&d);
        for item in [&f, &d] {
            let r = remove_clearing_readonly(item, &|_| {
                Err(io::Error::from(io::ErrorKind::PermissionDenied))
            });
            assert!(r.is_err());
            assert!(is_readonly(item), "{item:?} lost its read-only attribute");
        }
        // an item that was not read-only does not become read-only
        let w = t.path().join("w.txt");
        fs::write(&w, "x").unwrap();
        let calls = Cell::new(0);
        let r = remove_clearing_readonly(&w, &|_| {
            calls.set(calls.get() + 1);
            Err(io::Error::from(io::ErrorKind::PermissionDenied))
        });
        assert!(r.is_err());
        assert_eq!(calls.get(), 1, "no retry when read-only was not the cause");
        assert!(!is_readonly(&w));
    }

    #[cfg(windows)]
    #[test]
    fn other_errors_are_not_retried() {
        let t = tempdir().unwrap();
        let f = t.path().join("ro.txt");
        fs::write(&f, "x").unwrap();
        set_readonly(&f);
        let calls = Cell::new(0);
        let r = remove_clearing_readonly(&f, &|_| {
            calls.set(calls.get() + 1);
            Err(io::Error::from(io::ErrorKind::NotFound))
        });
        assert_eq!(r.unwrap_err().kind(), io::ErrorKind::NotFound);
        assert_eq!(calls.get(), 1);
        assert!(is_readonly(&f));
    }

    #[cfg(windows)]
    #[test]
    fn a_read_only_file_that_cannot_be_deleted_stays_read_only() {
        use std::os::windows::fs::OpenOptionsExt;
        let t = tempdir().unwrap();
        let f = t.path().join("locked.txt");
        fs::write(&f, "x").unwrap();
        set_readonly(&f);
        // another program has it open and lets nobody delete it
        let _held = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&f)
            .unwrap();
        let (r, _h) = run(&[file(&f)]);
        assert!(r.deleted.is_empty(), "a locked file must not be deleted");
        assert_eq!(r.failed.len(), 1);
        assert!(is_readonly(&f), "the attribute is back");
    }

    #[test]
    fn plain_removal_without_read_only_calls_once() {
        let t = tempdir().unwrap();
        let f = t.path().join("f");
        fs::write(&f, "x").unwrap();
        let calls = Cell::new(0);
        let r = remove_clearing_readonly(&f, &|p| {
            calls.set(calls.get() + 1);
            fs::remove_file(p)
        });
        assert!(r.is_ok());
        assert_eq!(calls.get(), 1);
        assert!(!f.exists());
    }

    // ---- messages ----

    #[test]
    fn refusal_messages_exist_in_both_languages() {
        use crate::i18n::{Lang, with_lang};
        for r in [
            Refusal::Invalid,
            Refusal::Root,
            Refusal::Home,
            Refusal::AboveHome,
        ] {
            let ko = with_lang(Lang::Ko, || r.message());
            let en = with_lang(Lang::En, || r.message());
            assert_ne!(ko, en, "{r:?}");
            assert!(en.starts_with("Refused"), "{en}");
        }
    }

    // ---- a folder that fails part way ----

    #[cfg(windows)]
    #[test]
    fn a_folder_that_fails_part_way_says_part_of_it_may_be_gone() {
        use std::os::windows::fs::OpenOptionsExt;
        let t = tempdir().unwrap();
        let d = t.path().join("d");
        fs::create_dir_all(d.join("sub")).unwrap();
        for n in ["a.txt", "z.txt"] {
            fs::write(d.join(n), "x").unwrap();
        }
        let locked = d.join("sub").join("locked.txt");
        fs::write(&locked, "x").unwrap();
        // another program holds it and lets nobody delete it
        let held = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&locked)
            .unwrap();
        let (r, _h) = run(&[dir(&d)]);
        drop(held);
        assert!(r.deleted.is_empty());
        assert_eq!(r.failed.len(), 1);
        assert_eq!(r.partial, 1);
        assert!(r.failed[0].1.contains("일부"), "{}", r.failed[0].1);
        assert!(locked.exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_that_fails_part_way_says_part_of_it_may_be_gone_unix() {
        use std::os::unix::fs::PermissionsExt;
        // SAFETY: geteuid has no preconditions.
        if unsafe { libc::geteuid() } == 0 {
            return; // root can delete from a read-only folder
        }
        let t = tempdir().unwrap();
        let d = t.path().join("d");
        let sub = d.join("sub");
        fs::create_dir_all(&sub).unwrap();
        fs::write(d.join("a.txt"), "x").unwrap();
        fs::write(sub.join("stuck.txt"), "x").unwrap();
        fs::set_permissions(&sub, fs::Permissions::from_mode(0o555)).unwrap();
        let (r, _h) = run(&[dir(&d)]);
        fs::set_permissions(&sub, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(r.deleted.is_empty());
        assert_eq!(r.failed.len(), 1);
        assert_eq!(r.partial, 1);
        assert!(r.failed[0].1.contains("일부"), "{}", r.failed[0].1);
        assert!(sub.join("stuck.txt").exists());
    }

    #[test]
    fn a_failed_file_or_a_refusal_is_not_partial() {
        let t = tempdir().unwrap();
        let home = tempdir().unwrap();
        let d = t.path().join("d");
        tree(&d);
        let gone_file = t.path().join("gone");
        let gone_dir = t.path().join("gonedir");
        let swapped = t.path().join("swapped"); // confirmed as a file, is a folder
        tree(&swapped);
        let r = delete_all(
            &[
                file(&gone_file),
                dir(&gone_dir),
                file(&swapped),
                dir(home.path()),
            ],
            Some(home.path()),
            &[],
            &|| false,
            &mut |_, _| {},
        );
        assert_eq!(r.failed.len(), 4);
        assert_eq!(r.partial, 0);
        assert!(r.failed.iter().all(|(_, why)| !why.contains("일부")));
        // a mount refusal touches nothing either
        let m = t.path().join("m");
        fs::create_dir_all(m.join("mnt")).unwrap();
        let r = delete_all_with(
            &[dir(&m)],
            Some(home.path()),
            &[],
            &Probe {
                stat: &fake_stat,
                id_of: &file_id,
                ..Probe::real()
            },
            &|| false,
            &mut |_, _| {},
        );
        assert_eq!((r.failed.len(), r.partial), (1, 0));
        assert!(d.exists());
    }

    // ---- the folder that was listed is the folder that is used ----

    /// `p` spelled so that Windows reads each name as it is.
    #[cfg(windows)]
    fn exact(p: &Path) -> PathBuf {
        crate::platform::verbatim_form(p).expect("an absolute path")
    }

    #[cfg(windows)]
    fn make_exact(dir: &Path, name: &str) -> PathBuf {
        let p = exact(&dir.join(name));
        fs::create_dir(&p).unwrap();
        p
    }

    /// `foo` and a sibling whose name only differs by a trailing space or dot
    /// (`foo ` / `foo.`), which plain Win32 paths cannot tell apart. Each has
    /// `a.txt` and `sub/inner.txt`. Returns (root, foo, sibling).
    #[cfg(windows)]
    fn look_alikes(suffix: &str) -> (TempDir, PathBuf, PathBuf) {
        let t = tempdir().unwrap();
        let plain = make_exact(t.path(), "foo");
        let odd = make_exact(t.path(), &format!("foo{suffix}"));
        for (d, text) in [(&plain, "plain"), (&odd, "odd")] {
            fs::write(d.join("a.txt"), text).unwrap();
            fs::create_dir(d.join("sub")).unwrap();
            fs::write(d.join("sub").join("inner.txt"), text).unwrap();
        }
        (t, plain, odd)
    }

    /// Windows may have listed `foo` for `foo.`, so what was confirmed may not
    /// be what is in there: nothing is deleted from either folder.
    #[cfg(windows)]
    #[test]
    fn nothing_is_deleted_inside_a_folder_whose_name_ends_in_a_space_or_dot() {
        for suffix in [" ", "."] {
            let (t, plain, odd) = look_alikes(suffix);
            let inside = t.path().join(format!("foo{suffix}"));
            let deeper = inside.join("sub").join("inner.txt");
            let (r, _h) = run(&[
                file(&inside.join("a.txt")),
                dir(&inside.join("sub")),
                file(&deeper),
            ]);
            assert!(r.deleted.is_empty(), "{suffix:?} {:?}", r.deleted);
            assert_eq!((r.failed.len(), r.partial), (3, 0), "{suffix:?}");
            for d in [&plain, &odd] {
                assert!(d.join("a.txt").exists());
                assert!(d.join("sub").join("inner.txt").exists());
            }
        }
    }

    /// The `\\?\` form is read as it is written, so there is no doubt.
    #[cfg(windows)]
    #[test]
    fn an_exactly_spelled_path_into_such_a_folder_is_deleted_there() {
        for suffix in [" ", "."] {
            let (_t, plain, odd) = look_alikes(suffix);
            let (r, _h) = run(&[file(&odd.join("a.txt")), dir(&odd.join("sub"))]);
            assert_eq!(r.deleted.len(), 2, "{suffix:?} {:?}", r.failed);
            assert!(!odd.join("a.txt").exists() && !odd.join("sub").exists());
            assert_eq!(fs::read_to_string(plain.join("a.txt")).unwrap(), "plain");
            assert!(plain.join("sub").join("inner.txt").exists());
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_folder_named_with_a_trailing_space_or_dot_is_deleted_alone() {
        for suffix in [" ", "."] {
            let (t, plain, odd) = look_alikes(suffix);
            let spelled = t.path().join(format!("foo{suffix}"));
            let (r, _h) = run(&[dir(&spelled)]);
            assert_eq!(r.deleted.len(), 1, "{suffix:?} {:?}", r.failed);
            assert!(!odd.exists());
            assert!(plain.join("a.txt").exists(), "the sibling is whole");
            assert!(plain.join("sub").join("inner.txt").exists());
        }
    }

    #[test]
    fn a_listed_path_that_is_not_the_item_being_deleted_is_refused() {
        let t = tempdir().unwrap();
        let f = t.path().join("f.txt");
        fs::write(&f, "x").unwrap();
        let home = tempdir().unwrap();
        // the listed path reads as another object than the one to delete: two
        // looks in a row never agree
        let odd = std::cell::Cell::new(false);
        let ids = |p: &Path, follow: bool| {
            let real = file_id(p, follow)?;
            if !follow && p.file_name() == Some(OsStr::new("f.txt")) && !odd.replace(!odd.get()) {
                // far from any real inode: a neighbour's (^ 1) can be home's
                return Ok(FileId(real.0, !real.1));
            }
            Ok(real)
        };
        let r = delete_all_with(
            &[file(&f)],
            Some(home.path()),
            &[],
            &Probe {
                stat: &stat_of,
                id_of: &ids,
                ..Probe::real()
            },
            &|| false,
            &mut |_, _| {},
        );
        assert!(r.deleted.is_empty());
        assert_eq!(r.failed.len(), 1);
        assert!(r.failed[0].1.contains("같은 항목이 아님"), "{r:?}");
        assert!(f.exists());
    }

    // ---- home protection by identity ----

    #[test]
    fn a_folder_that_is_the_same_object_as_home_is_refused_whatever_it_is_called() {
        let t = tempdir().unwrap();
        let home = tempdir().unwrap();
        let alias = t.path().join("alias");
        fs::create_dir(&alias).unwrap();
        fs::write(alias.join("keep.txt"), "x").unwrap();
        let home_path = home.path().to_path_buf();
        let ids = |p: &Path, follow: bool| {
            // `alias` is another name for the home folder in this fake
            if p.file_name() == Some(OsStr::new("alias")) {
                return file_id(&home_path, true);
            }
            file_id(p, follow)
        };
        let r = delete_all_with(
            &[dir(&alias)],
            Some(home.path()),
            &[],
            &Probe {
                stat: &stat_of,
                id_of: &ids,
                ..Probe::real()
            },
            &|| false,
            &mut |_, _| {},
        );
        assert!(r.deleted.is_empty());
        assert_eq!((r.failed.len(), r.partial), (1, 0));
        assert!(alias.join("keep.txt").exists());
    }

    #[test]
    fn a_folder_that_is_the_same_object_as_a_folder_above_home_is_refused() {
        let t = tempdir().unwrap();
        let home = t.path().join("a").join("b");
        fs::create_dir_all(&home).unwrap();
        let other = t.path().join("other");
        fs::create_dir(&other).unwrap();
        fs::write(other.join("keep.txt"), "x").unwrap();
        let above = t.path().join("a");
        let above_path = above.clone();
        let ids = |p: &Path, follow: bool| {
            if p.file_name() == Some(OsStr::new("other")) {
                return file_id(&above_path, true); // `other` is `a` under another name
            }
            file_id(p, follow)
        };
        let r = delete_all_with(
            &[dir(&other)],
            Some(&home),
            &[],
            &Probe {
                stat: &stat_of,
                id_of: &ids,
                ..Probe::real()
            },
            &|| false,
            &mut |_, _| {},
        );
        assert!(r.deleted.is_empty());
        assert_eq!(r.failed.len(), 1);
        assert!(other.join("keep.txt").exists());
    }

    #[test]
    fn when_the_identity_of_home_cannot_be_read_the_text_rule_still_applies() {
        let t = tempdir().unwrap();
        let home = t.path().join("no-such-home");
        let f = t.path().join("f.txt");
        fs::write(&f, "x").unwrap();
        // home cannot be opened, yet other things are still deleted ...
        let r = delete_all(&[file(&f)], Some(&home), &[], &|| false, &mut |_, _| {});
        assert_eq!(r.deleted.len(), 1, "{:?}", r.failed);
        // ... and by the text rule the folder above it is still protected
        let ids_fail = |_: &Path, _: bool| -> io::Result<FileId> {
            Err(io::Error::from(io::ErrorKind::PermissionDenied))
        };
        let above = t.path().to_path_buf();
        let g = t.path().join("g");
        fs::create_dir(&g).unwrap();
        let _ = g;
        let r = delete_all_with(
            &[dir(&above)],
            Some(&home),
            &[],
            &Probe {
                stat: &stat_of,
                id_of: &ids_fail,
                ..Probe::real()
            },
            &|| false,
            &mut |_, _| {},
        );
        assert!(r.deleted.is_empty());
        assert_eq!(r.failed.len(), 1);
        assert!(t.path().exists());
    }

    #[test]
    fn two_spellings_of_one_file_have_one_identity_and_two_files_have_two() {
        let t = tempdir().unwrap();
        let (a, b) = (t.path().join("a"), t.path().join("b"));
        fs::write(&a, "x").unwrap();
        fs::write(&b, "x").unwrap();
        let spelled = t.path().join(".").join("a");
        assert_eq!(
            file_id(&a, false).unwrap(),
            file_id(&spelled, false).unwrap()
        );
        assert_ne!(file_id(&a, false).unwrap(), file_id(&b, false).unwrap());
        assert!(file_id(&t.path().join("none"), false).is_err());
    }

    // ---- bind mounts of home, what is above it, and a root ----

    /// A probe where every path named `bind` is the folder `same_as`.
    #[allow(clippy::type_complexity)] // two closures, returned together
    fn bind_probe<'a>(
        same_as: &'a Path,
    ) -> (
        impl Fn(&Path) -> io::Result<Option<FileId>> + 'a,
        impl Fn(&Path, bool) -> io::Result<FileId> + 'a,
    ) {
        let me = same_as.to_path_buf();
        let m2 = me.clone();
        let is_bind = |p: &Path| p.file_name() == Some(OsStr::new("bind"));
        (
            move |p: &Path| {
                if is_bind(p) {
                    return file_id(&me, true).map(Some);
                }
                file_id(p, false).map(Some)
            },
            move |p: &Path, follow: bool| {
                if is_bind(p) {
                    return file_id(&m2, true);
                }
                file_id(p, follow)
            },
        )
    }

    #[test]
    fn a_bind_mount_of_a_root_is_not_deleted() {
        let t = tempdir().unwrap();
        let home = t.path().join("a").join("b");
        fs::create_dir_all(&home).unwrap();
        let bind = t.path().join("bind");
        fs::create_dir(&bind).unwrap();
        fs::write(bind.join("keep.txt"), "x").unwrap();
        // the root of home's path is the folder "bind" under another name
        let root = home.ancestors().last().unwrap().to_path_buf();
        let (stat, ids) = bind_probe(&root);
        let probe = Probe {
            stat: &stat,
            id_of: &ids,
            ..Probe::real()
        };
        // recorded through the same lens, as the dialog would see it
        let target = Target {
            record: record_of(&bind, &probe).map_err(|e| Some(e.to_string())),
            ..dir(&bind)
        };
        let r = delete_all_with(
            &[target],
            Some(&home),
            &[],
            &probe,
            &|| false,
            &mut |_, _| {},
        );
        assert!(r.deleted.is_empty(), "{:?}", r.deleted);
        assert_eq!(r.failed.len(), 1);
        assert!(bind.join("keep.txt").exists());
        assert!(
            r.failed[0].1 == Refusal::Root.message(),
            "{:?}",
            r.failed[0].1
        );
    }

    #[test]
    fn a_folder_holding_a_bind_mount_of_home_or_above_it_is_refused_whole() {
        let t = tempdir().unwrap();
        let home = t.path().join("h");
        fs::create_dir(&home).unwrap();
        let d = t.path().join("d");
        fs::create_dir_all(d.join("x").join("bind")).unwrap();
        fs::write(d.join("keep.txt"), "x").unwrap();
        for same_as in [home.clone(), t.path().to_path_buf()] {
            let (stat, ids) = bind_probe(&same_as);
            let probe = Probe {
                stat: &stat,
                id_of: &ids,
                mounts: &|| Mounts::NotApplicable,
                account_home: &|| None,
                ..Probe::real()
            };
            // recorded through the same lens, as the dialog would see it
            let target = Target {
                record: record_of(&d, &probe).map_err(|e| Some(e.to_string())),
                ..dir(&d)
            };
            assert!(target.record.is_ok());
            let r = delete_all_with(
                &[target],
                Some(&home),
                &[],
                &probe,
                &|| false,
                &mut |_, _| {},
            );
            assert!(r.deleted.is_empty(), "{same_as:?}");
            assert_eq!(r.failed.len(), 1, "{same_as:?}");
            // refused for the bind mount, not for some other reason
            assert!(
                r.failed[0].1.contains("(마운트)") && r.failed[0].1.contains("bind"),
                "{same_as:?}: {:?}",
                r.failed
            );
            assert!(d.join("keep.txt").exists() && d.join("x").join("bind").exists());
        }
    }

    #[test]
    fn the_scan_compares_with_the_danger_ids_and_looks_at_each_folder_twice() {
        let t = tempdir().unwrap();
        fs::create_dir_all(t.path().join("a").join("bind")).unwrap();
        fs::create_dir_all(t.path().join("b")).unwrap();
        let calls: RefCell<std::collections::HashMap<PathBuf, u32>> = RefCell::default();
        let stat = |p: &Path| {
            *calls.borrow_mut().entry(p.to_path_buf()).or_default() += 1;
            Ok(Some(if p.file_name() == Some(OsStr::new("bind")) {
                FileId(1, 77)
            } else {
                FileId(1, 5)
            }))
        };
        assert_eq!(
            other_filesystem_in(t.path(), 1, &with_stat(&stat), &[FileId(1, 77)], &|| false),
            MountScan::Found(t.path().join("a").join("bind"))
        );
        assert_eq!(calls.borrow()[&t.path().join("a").join("bind")], 1);
        calls.borrow_mut().clear();
        assert_eq!(
            other_filesystem_in(t.path(), 1, &with_stat(&stat), &[FileId(1, 78)], &|| false),
            MountScan::Clean
        );
        // before it is entered and again once its listing is in: a folder
        // swapped for another while it was read does not pass
        let c = calls.borrow();
        assert_eq!(c.len(), 4);
        assert!(c.values().all(|&n| n == 2), "{c:?}");
    }

    #[test]
    fn a_folder_that_is_not_the_same_after_it_was_listed_stops_the_scan() {
        let t = tempdir().unwrap();
        fs::create_dir_all(t.path().join("a")).unwrap();
        let seen: Cell<u32> = Cell::new(0);
        let stat = |p: &Path| {
            if p.file_name() == Some(OsStr::new("a")) {
                seen.set(seen.get() + 1);
                // the second look finds another folder there
                return Ok(Some(FileId(1, if seen.get() == 1 { 5 } else { 6 })));
            }
            Ok(Some(FileId(1, 1)))
        };
        match other_filesystem_in(t.path(), 1, &with_stat(&stat), &[], &|| false) {
            MountScan::Unreadable(p, why, _) => {
                assert_eq!(p, t.path().join("a"));
                assert!(!why.is_empty());
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn an_identity_that_cannot_be_read_is_refused_with_the_io_error() {
        let t = tempdir().unwrap();
        let f = t.path().join("f.txt");
        fs::write(&f, "x").unwrap();
        let home = tempdir().unwrap();
        let ids = |_: &Path, _: bool| -> io::Result<FileId> {
            Err(io::Error::new(io::ErrorKind::PermissionDenied, "no way in"))
        };
        // the record exists (made before the identities went unreadable)
        let tg = file(&f);
        assert!(tg.record.is_ok());
        let r = delete_all_with(
            &[tg],
            Some(home.path()),
            &[],
            &Probe {
                stat: &stat_of,
                id_of: &ids,
                ..Probe::real()
            },
            &|| false,
            &mut |_, _| {},
        );
        assert!(r.deleted.is_empty() && f.exists());
        assert!(r.failed[0].1.contains("no way in"), "{:?}", r.failed);
    }

    // ---- H1: the mount table ----

    #[test]
    fn mountinfo_gives_the_mount_points_unescaped() {
        let text = b"22 28 0:21 / /proc rw,nosuid - proc proc rw\n\
36 35 98:0 /mnt1 /mnt/with\\040space\\011tab\\134back rw,noatime master:1 - ext3 /dev/root rw\n\
37 35 0:5 / /mnt/new\\012line rw - tmpfs t rw\n\
\n\
38 35 0:6 /src /home/u/chroot/work rw shared:7 - ext4 /dev/sda1 rw\n";
        let got = parse_mountinfo(text).unwrap();
        assert_eq!(
            got,
            vec![
                b"/proc".to_vec(),
                b"/mnt/with space\ttab\\back".to_vec(),
                b"/mnt/new\nline".to_vec(),
                b"/home/u/chroot/work".to_vec(),
            ]
        );
    }

    #[test]
    fn mountinfo_keeps_names_that_are_not_utf8_and_refuses_what_it_cannot_parse() {
        let got = parse_mountinfo(b"1 2 0:1 / /mnt/\xff\xfe rw - ext4 d rw\n").unwrap();
        assert_eq!(got, vec![b"/mnt/\xff\xfe".to_vec()]);
        assert!(parse_mountinfo(b"1 2 0:1 /\n").is_err());
        assert!(parse_mountinfo(b"garbage\n").is_err());
        // a half-written escape is not guessed at
        assert!(parse_mountinfo(b"1 2 0:1 / /mnt/a\\04 rw - ext4 d rw\n").is_err());
        // nothing at all is not a table either
        assert!(parse_mountinfo(b"").is_err());
    }

    #[test]
    fn a_mount_point_is_inside_when_it_is_the_folder_or_under_it_by_whole_components() {
        let m = |v: &[&[u8]]| v.iter().map(|s| s.to_vec()).collect::<Vec<_>>();
        let table = m(&[b"/", b"/a/bc", b"/a/b/c", b"/x"]);
        assert_eq!(
            mount_inside(b"/a/b", &table),
            Some(b"/a/b/c".to_vec()),
            "under it"
        );
        assert_eq!(mount_inside(b"/a/b/c", &table), Some(b"/a/b/c".to_vec()));
        assert_eq!(mount_inside(b"/a/b/", &table), Some(b"/a/b/c".to_vec()));
        assert_eq!(mount_inside(b"/a/bc", &table), Some(b"/a/bc".to_vec()));
        assert_eq!(mount_inside(b"/a/b/d", &table), None);
        assert_eq!(mount_inside(b"/a", &table), Some(b"/a/bc".to_vec()));
        assert_eq!(mount_inside(b"/y", &table), None, "`/` holds everything");
        assert_eq!(mount_inside(b"/a/b", &m(&[b"/a/bcd"])), None);
        assert_eq!(mount_inside(b"/a/b", &m(&[b"/a"])), None, "above it");
        assert_eq!(
            mount_inside(b"/mnt/\xff", &m(&[b"/mnt/\xff/x"])),
            Some(b"/mnt/\xff/x".to_vec())
        );
    }

    fn batch_with_mounts(d: &Path, mounts: Mounts) -> Report {
        let home = tempdir().unwrap();
        let m = move || mounts.clone();
        delete_all_with(
            &[dir(d)],
            Some(home.path()),
            &[],
            &Probe {
                mounts: &m,
                account_home: &|| None,
                ..Probe::real()
            },
            &|| false,
            &mut |_, _| {},
        )
    }

    #[test]
    fn a_folder_with_a_mount_point_under_it_is_refused_even_on_the_same_device() {
        let t = tempdir().unwrap();
        let d = t.path().join("chroot");
        fs::create_dir_all(d.join("work")).unwrap();
        fs::write(d.join("work").join("keep.txt"), "x").unwrap();
        let at = physical(&d).unwrap();
        let table = vec![path_bytes(&at.join("work"))];
        let r = batch_with_mounts(&d, Mounts::Table(table));
        assert!(r.deleted.is_empty(), "{:?}", r.deleted);
        assert_eq!(r.failed.len(), 1);
        assert!(r.failed[0].1.contains("work"), "{:?}", r.failed);
        assert!(d.join("work").join("keep.txt").exists());
        // the folder itself being a mount point
        let r = batch_with_mounts(&d, Mounts::Table(vec![path_bytes(&at)]));
        assert!(r.deleted.is_empty());
        assert!(d.exists());
    }

    #[test]
    fn a_mount_table_that_cannot_be_read_refuses_folders_but_not_files() {
        let t = tempdir().unwrap();
        let d = t.path().join("d");
        tree(&d);
        let r = batch_with_mounts(&d, Mounts::Failed("denied".into()));
        assert!(r.deleted.is_empty() && d.exists());
        assert!(r.failed[0].1.contains("denied"), "{:?}", r.failed);
        // systems without a table, and a table with nothing near it, delete
        let r = batch_with_mounts(&d, Mounts::NotApplicable);
        assert_eq!(r.deleted.len(), 1, "{:?}", r.failed);
        let e = t.path().join("e");
        tree(&e);
        let r = batch_with_mounts(&e, Mounts::Table(vec![b"/elsewhere".to_vec()]));
        assert_eq!(r.deleted.len(), 1, "{:?}", r.failed);
        // a file is not a mount, whatever the table says
        let f = t.path().join("f.txt");
        fs::write(&f, "x").unwrap();
        let home = tempdir().unwrap();
        let bad = || Mounts::Failed("denied".into());
        let r = delete_all_with(
            &[file(&f)],
            Some(home.path()),
            &[],
            &Probe {
                mounts: &bad,
                account_home: &|| None,
                ..Probe::real()
            },
            &|| false,
            &mut |_, _| {},
        );
        assert_eq!(r.deleted.len(), 1, "{:?}", r.failed);
    }

    // ---- M1: the item is the one the dialog recorded ----

    #[test]
    fn a_target_without_a_record_is_not_deleted() {
        let t = tempdir().unwrap();
        let f = t.path().join("f.txt");
        fs::write(&f, "x").unwrap();
        let (r, _h) = run(&[Target {
            record: Err(None),
            ..file(&f)
        }]);
        assert!(r.deleted.is_empty() && f.exists());
        assert_eq!(r.failed.len(), 1);
    }

    #[test]
    fn an_item_that_is_not_the_one_recorded_is_not_deleted() {
        let t = tempdir().unwrap();
        let f = t.path().join("f.txt");
        fs::write(&f, "x").unwrap();
        let mut tg = file(&f);
        let rec = tg.record.clone().unwrap();
        tg.record = Ok(Record {
            id: FileId(rec.id.0, rec.id.1 ^ 0xff),
            ..rec
        });
        let (r, _h) = run(&[tg]);
        assert!(r.deleted.is_empty() && f.exists());
        // the same, for a folder of the same kind
        let d = t.path().join("d");
        tree(&d);
        let mut tg = dir(&d);
        let rec = tg.record.clone().unwrap();
        tg.record = Ok(Record {
            id: FileId(rec.id.0 ^ 1, rec.id.1),
            ..rec
        });
        let (r, _h) = run(&[tg]);
        assert!(r.deleted.is_empty() && d.join("a.txt").exists());
    }

    #[test]
    fn a_path_through_a_link_that_now_leads_elsewhere_is_not_deleted() {
        let t = tempdir().unwrap();
        let (r41, r42) = (t.path().join("r41"), t.path().join("r42"));
        for r in [&r41, &r42] {
            fs::create_dir(r).unwrap();
            fs::write(
                r.join("data"),
                r.file_name().unwrap().to_string_lossy().as_bytes(),
            )
            .unwrap();
        }
        let current = t.path().join("current");
        make_dir_link(&current, &r41);
        // the dialog opens on current/data
        let target = file(&current.join("data"));
        assert!(target.record.is_ok());
        // then `current` is switched to r42
        crate::platform::remove_link(&current).unwrap();
        make_dir_link(&current, &r42);
        let (r, _h) = run(&[target]);
        assert!(r.deleted.is_empty(), "{:?}", r.deleted);
        assert!(r41.join("data").exists() && r42.join("data").exists());
        assert_eq!(r.failed.len(), 1);
    }

    #[test]
    fn the_record_holds_the_resolved_parent_and_the_items_own_identity() {
        let t = tempdir().unwrap();
        let f = t.path().join("f.txt");
        fs::write(&f, "x").unwrap();
        let rec = record_of(&f, &Probe::real()).unwrap();
        assert_eq!(rec.parent, physical(&f).unwrap().parent().unwrap());
        assert_eq!(rec.id, file_id(&physical(&f).unwrap(), false).unwrap());
        assert!(record_of(&t.path().join("none"), &Probe::real()).is_err());
    }

    // ---- M4: a check that fails refuses ----

    /// A probe whose folder listing, entry types and device lookups answer
    /// from the test (the scan only runs where there is a device number).
    fn scan_probe<'a>(
        list: &'a dyn Fn(&Path) -> io::Result<Vec<DirItem>>,
        stat: &'a dyn Fn(&Path) -> io::Result<Option<FileId>>,
    ) -> Probe<'a> {
        Probe {
            list,
            stat,
            account_home: &|| None,
            mounts: &|| Mounts::NotApplicable,
            ..Probe::real()
        }
    }

    fn deleted_with(d: &Path, probe: &Probe<'_>) -> Report {
        let home = tempdir().unwrap();
        delete_all_with(
            &[dir(d)],
            Some(home.path()),
            &[],
            probe,
            &|| false,
            &mut |_, _| {},
        )
    }

    #[test]
    fn a_folder_that_cannot_be_listed_refuses_the_whole_target_and_is_named() {
        let t = tempdir().unwrap();
        let d = t.path().join("d");
        fs::create_dir_all(d.join("secret")).unwrap();
        fs::write(d.join("keep.txt"), "x").unwrap();
        let list = |p: &Path| -> io::Result<Vec<DirItem>> {
            if p.file_name() == Some(OsStr::new("secret")) {
                return Err(io::Error::new(io::ErrorKind::PermissionDenied, "no read"));
            }
            list_dir(p)
        };
        let r = deleted_with(&d, &scan_probe(&list, &fake_stat));
        assert!(r.deleted.is_empty(), "{:?}", r.deleted);
        assert!(d.join("keep.txt").exists());
        let why = &r.failed[0].1;
        assert!(why.contains("secret") && why.contains("no read"), "{why}");
        assert_eq!(r.partial, 0, "nothing was removed");
    }

    #[test]
    fn an_entry_whose_type_or_device_cannot_be_read_refuses_the_whole_target() {
        let t = tempdir().unwrap();
        let d = t.path().join("d");
        fs::create_dir_all(d.join("odd")).unwrap();
        fs::write(d.join("keep.txt"), "x").unwrap();
        let bad_type = |p: &Path| -> io::Result<Vec<DirItem>> {
            let mut v = list_dir(p)?;
            for e in &mut v {
                if e.path.file_name() == Some(OsStr::new("odd")) {
                    e.is_dir = Err(io::Error::other("type unknown"));
                }
            }
            Ok(v)
        };
        let r = deleted_with(&d, &scan_probe(&bad_type, &fake_stat));
        assert!(r.deleted.is_empty() && d.join("keep.txt").exists());
        assert!(r.failed[0].1.contains("odd"), "{:?}", r.failed);
        let bad_stat = |p: &Path| -> io::Result<Option<FileId>> {
            if p.file_name() == Some(OsStr::new("odd")) {
                return Err(io::Error::other("stat failed"));
            }
            fake_stat(p)
        };
        let r = deleted_with(&d, &scan_probe(&list_dir, &bad_stat));
        assert!(r.deleted.is_empty() && d.join("keep.txt").exists());
        assert!(r.failed[0].1.contains("odd"), "{:?}", r.failed);
        // and with everything readable it goes
        let r = deleted_with(&d, &scan_probe(&list_dir, &fake_stat));
        assert_eq!(r.deleted.len(), 1, "{:?}", r.failed);
    }

    #[test]
    fn the_scan_reports_the_folder_it_could_not_read() {
        let t = tempdir().unwrap();
        fs::create_dir_all(t.path().join("a").join("b")).unwrap();
        let list = |p: &Path| -> io::Result<Vec<DirItem>> {
            if p.file_name() == Some(OsStr::new("b")) {
                return Err(io::Error::other("boom"));
            }
            list_dir(p)
        };
        match other_filesystem_in(t.path(), 1, &scan_probe(&list, &fake_stat), &[], &|| false) {
            MountScan::Unreadable(p, why, _) => {
                assert_eq!(p, t.path().join("a").join("b"));
                assert!(why.contains("boom"));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn home_whose_identity_cannot_be_read_refuses_instead_of_going_on() {
        let t = tempdir().unwrap();
        let home = tempdir().unwrap();
        let f = t.path().join("f.txt");
        fs::write(&f, "x").unwrap();
        let home_path = home.path().to_path_buf();
        let ids = |p: &Path, follow: bool| {
            if p.starts_with(&home_path) || p == home_path {
                return Err(io::Error::other("home unreadable"));
            }
            file_id(p, follow)
        };
        let r = delete_all_with(
            &[file(&f)],
            Some(home.path()),
            &[],
            &Probe {
                id_of: &ids,
                account_home: &|| None,
                ..Probe::real()
            },
            &|| false,
            &mut |_, _| {},
        );
        assert!(r.deleted.is_empty() && f.exists());
        assert!(r.failed[0].1.contains("home unreadable"), "{:?}", r.failed);
    }

    // ---- L3: the account's own home ----

    #[test]
    fn the_account_home_is_protected_even_when_home_points_elsewhere() {
        let t = tempdir().unwrap();
        let real_home = t.path().join("real-home");
        fs::create_dir_all(real_home.join("docs")).unwrap();
        let wrong = tempdir().unwrap();
        let account = real_home.clone();
        let acct = move || Some(account.clone());
        let probe = Probe {
            account_home: &acct,
            ..Probe::real()
        };
        let r = delete_all_with(
            &[dir(&real_home)],
            Some(wrong.path()),
            &[],
            &probe,
            &|| false,
            &mut |_, _| {},
        );
        assert!(r.deleted.is_empty() && real_home.join("docs").exists());
        let r = delete_all_with(
            &[dir(t.path())],
            Some(wrong.path()),
            &[],
            &probe,
            &|| false,
            &mut |_, _| {},
        );
        assert!(r.deleted.is_empty() && t.path().exists(), "above it too");
    }

    #[test]
    fn with_no_home_that_exists_nothing_is_deleted() {
        let t = tempdir().unwrap();
        let f = t.path().join("f.txt");
        fs::write(&f, "x").unwrap();
        let missing = t.path().join("no-such-home");
        let probe = Probe {
            account_home: &|| None,
            ..Probe::real()
        };
        let r = delete_all_with(
            &[file(&f)],
            Some(&missing),
            &[],
            &probe,
            &|| false,
            &mut |_, _| {},
        );
        assert!(r.deleted.is_empty() && f.exists());
        // $HOME gone but the account's home is known: that one is used
        let known = t.path().join("known");
        fs::create_dir(&known).unwrap();
        let acct = move || Some(known.clone());
        let probe = Probe {
            account_home: &acct,
            ..Probe::real()
        };
        let r = delete_all_with(
            &[file(&f)],
            Some(&missing),
            &[],
            &probe,
            &|| false,
            &mut |_, _| {},
        );
        assert_eq!(r.deleted.len(), 1, "{:?}", r.failed);
    }

    // ---- L4: the real probe is wired in ----

    #[test]
    fn the_real_probe_answers_for_a_real_folder() {
        let t = tempdir().unwrap();
        let probe = Probe::real();
        let own = (probe.stat)(t.path());
        #[cfg(unix)]
        assert!(
            matches!(own, Ok(Some(_))),
            "an always-None stat would disable the mount scan: {own:?}"
        );
        #[cfg(not(unix))]
        assert!(matches!(own, Ok(None)), "{own:?}");
        let items = (probe.list)(t.path()).unwrap();
        assert!(items.is_empty());
        fs::create_dir(t.path().join("sub")).unwrap();
        let items = (probe.list)(t.path()).unwrap();
        assert!(items[0].is_dir.as_ref().is_ok_and(|d| *d));
        assert_eq!(
            (probe.id_of)(t.path(), true).unwrap(),
            file_id(t.path(), true).unwrap()
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_real_mount_table_is_read_and_checked_for_a_real_mount() {
        // /proc is a mount of its own on every Linux; nothing is deleted here,
        // only the refusal is asked for
        let probe = Probe::real();
        let Mounts::Table(table) = (probe.mounts)() else {
            panic!("a Linux system has /proc/self/mountinfo");
        };
        assert!(table.contains(&b"/proc".to_vec()), "{table:?}");
        let r = check_mounts(Path::new("/proc"), &probe);
        assert!(r.is_err(), "the real check is not connected");
        // a folder with no mount point at or under it passes the real table
        let t = tempdir().unwrap();
        let at = fs::canonicalize(t.path()).unwrap();
        assert_eq!(check_mounts(&at, &probe), Ok(()), "{at:?}");
    }

    // ---- round 3: creation time, stale listing, mounts again, homes ----

    fn with_created(
        created: &dyn Fn(&Path) -> Option<std::time::SystemTime>,
        d: &Path,
        targets: &[Target],
    ) -> Report {
        let home = tempdir().unwrap();
        let _ = d;
        delete_all_with(
            targets,
            Some(home.path()),
            &[],
            &Probe {
                created,
                account_home: &|| None,
                ..Probe::real()
            },
            &|| false,
            &mut |_, _| {},
        )
    }

    #[test]
    fn an_item_with_another_creation_time_is_not_the_one_recorded() {
        use std::time::{Duration, UNIX_EPOCH};
        let (t1, t2) = (
            UNIX_EPOCH + Duration::from_secs(1000),
            UNIX_EPOCH + Duration::from_secs(2000),
        );
        let t = tempdir().unwrap();
        let f = t.path().join("f.txt");
        fs::write(&f, "x").unwrap();
        let mut tg = file(&f);
        tg.record.as_mut().unwrap().created = Some(t1);
        // the inode number came back on a newer file
        let r = with_created(&|_| Some(t2), t.path(), &[tg.clone()]);
        assert!(r.deleted.is_empty() && f.exists());
        assert!(
            r.failed[0].1.contains("만들어진 시각") || r.failed[0].1.contains("created"),
            "{:?}",
            r.failed
        );
        // the same creation time: deleted
        let r = with_created(&|_| Some(t1), t.path(), &[tg.clone()]);
        assert_eq!(r.deleted.len(), 1, "{:?}", r.failed);
        // a system that does not say: the identity alone decides
        fs::write(&f, "x").unwrap();
        let mut tg = file(&f);
        tg.record.as_mut().unwrap().created = Some(t1);
        let r = with_created(&|_| None, t.path(), &[tg]);
        assert_eq!(r.deleted.len(), 1, "{:?}", r.failed);
        // and a record made without one
        fs::write(&f, "x").unwrap();
        let mut tg = file(&f);
        tg.record.as_mut().unwrap().created = None;
        let r = with_created(&|_| Some(t2), t.path(), &[tg]);
        assert_eq!(r.deleted.len(), 1, "{:?}", r.failed);
    }

    #[test]
    fn the_real_record_carries_a_creation_time_where_the_system_has_one() {
        let t = tempdir().unwrap();
        let f = t.path().join("f.txt");
        fs::write(&f, "x").unwrap();
        let rec = record_of(&f, &Probe::real()).unwrap();
        assert_eq!(rec.created, created_of(&physical(&f).unwrap()));
        #[cfg(windows)]
        assert!(rec.created.is_some());
    }

    #[test]
    fn a_target_the_listing_no_longer_matches_is_refused_with_a_refresh_request() {
        let t = tempdir().unwrap();
        let f = t.path().join("f.txt");
        fs::write(&f, "x").unwrap();
        let (r, _h) = run(&[Target {
            listing_stale: true,
            ..file(&f)
        }]);
        assert!(r.deleted.is_empty() && f.exists());
        assert!(r.failed[0].1.contains("목록이 오래됨"), "{:?}", r.failed);
        crate::i18n::with_lang(crate::i18n::Lang::En, || {
            let (r, _h) = run(&[Target {
                listing_stale: true,
                ..file(&f)
            }]);
            assert!(
                r.failed[0].1.contains("listing is out of date"),
                "{:?}",
                r.failed
            );
        });
    }

    #[test]
    fn the_mount_table_is_read_again_right_before_the_removal() {
        let t = tempdir().unwrap();
        let d = t.path().join("d");
        fs::create_dir_all(d.join("work")).unwrap();
        fs::write(d.join("work").join("keep.txt"), "x").unwrap();
        let at = physical(&d).unwrap();
        let reads = Cell::new(0u32);
        let mounts = || {
            reads.set(reads.get() + 1);
            // a mount appears between the checks and the removal
            if reads.get() >= 2 {
                Mounts::Table(vec![path_bytes(&at.join("work"))])
            } else {
                Mounts::Table(vec![b"/elsewhere".to_vec()])
            }
        };
        let home = tempdir().unwrap();
        let r = delete_all_with(
            &[dir(&d)],
            Some(home.path()),
            &[],
            &Probe {
                mounts: &mounts,
                account_home: &|| None,
                ..Probe::real()
            },
            &|| false,
            &mut |_, _| {},
        );
        assert!(r.deleted.is_empty(), "{:?}", r.deleted);
        assert!(d.join("work").join("keep.txt").exists());
        assert!(reads.get() >= 2, "read {} time(s)", reads.get());
        // with a quiet table: two reads, and it goes
        reads.set(0);
        let quiet = || {
            reads.set(reads.get() + 1);
            Mounts::Table(vec![b"/elsewhere".to_vec()])
        };
        let r = delete_all_with(
            &[dir(&d)],
            Some(home.path()),
            &[],
            &Probe {
                mounts: &quiet,
                account_home: &|| None,
                ..Probe::real()
            },
            &|| false,
            &mut |_, _| {},
        );
        assert_eq!(r.deleted.len(), 1, "{:?}", r.failed);
        assert_eq!(reads.get(), 2);
    }

    #[test]
    fn a_written_home_that_does_not_exist_still_protects_what_holds_it() {
        let t = tempdir().unwrap();
        let x = t.path().join("x");
        fs::create_dir_all(x.join("y")).unwrap();
        fs::write(x.join("y").join("keep.txt"), "x").unwrap();
        let gone = x.join("y").join("gone"); // $HOME names a folder that is not there
        let real = t.path().join("other");
        fs::create_dir(&real).unwrap();
        let acct = {
            let real = real.clone();
            move || Some(real.clone())
        };
        let probe = Probe {
            account_home: &acct,
            ..Probe::real()
        };
        let r = delete_all_with(
            &[dir(&x)],
            Some(&gone),
            &[],
            &probe,
            &|| false,
            &mut |_, _| {},
        );
        assert!(r.deleted.is_empty() && x.join("y").join("keep.txt").exists());
        assert!(r.failed[0].1.contains("홈"), "{:?}", r.failed);
    }

    #[test]
    fn a_home_that_cannot_be_examined_refuses_everything_but_a_missing_one_does_not() {
        let t = tempdir().unwrap();
        let f = t.path().join("f.txt");
        fs::write(&f, "x").unwrap();
        let home = tempdir().unwrap();
        let denied = |_: &Path| -> io::Result<PathBuf> {
            Err(io::Error::from(io::ErrorKind::PermissionDenied))
        };
        let r = delete_all_with(
            &[file(&f)],
            Some(home.path()),
            &[],
            &Probe {
                canonical: &denied,
                account_home: &|| None,
                ..Probe::real()
            },
            &|| false,
            &mut |_, _| {},
        );
        assert!(r.deleted.is_empty() && f.exists(), "{:?}", r.deleted);
        assert_eq!(r.failed.len(), 1);
    }

    #[test]
    fn the_homes_identities_are_read_once_for_the_whole_batch() {
        let t = tempdir().unwrap();
        let files: Vec<PathBuf> = (0..3).map(|i| t.path().join(format!("f{i}"))).collect();
        for f in &files {
            fs::write(f, "x").unwrap();
        }
        let home = tempdir().unwrap();
        let hp = home.path().to_path_buf();
        let reads = Cell::new(0u32);
        let ids = |p: &Path, follow: bool| {
            if p == hp {
                reads.set(reads.get() + 1);
            }
            file_id(p, follow)
        };
        let targets: Vec<Target> = files.iter().map(|f| file(f)).collect();
        let r = delete_all_with(
            &targets,
            Some(home.path()),
            &[],
            &Probe {
                id_of: &ids,
                account_home: &|| None,
                ..Probe::real()
            },
            &|| false,
            &mut |_, _| {},
        );
        assert_eq!(r.deleted.len(), 3, "{:?}", r.failed);
        assert_eq!(reads.get(), 1, "once, not once per item");
    }

    #[test]
    fn a_too_small_buffer_is_retried_bigger_and_the_retries_stop() {
        let tries = Cell::new(0);
        let got = grow_buffer(34, |buf| {
            tries.set(tries.get() + 1);
            if buf.len() < 5000 {
                Err(34)
            } else {
                Ok(Some(buf.len()))
            }
        });
        assert!(got.is_some_and(|n| n >= 5000), "{got:?}");
        assert!(tries.get() >= 2);
        // another error is not retried; a never-big-enough buffer gives up
        let tries = Cell::new(0);
        assert_eq!(
            grow_buffer(34, |_| {
                tries.set(tries.get() + 1);
                Err::<Option<u8>, i32>(2)
            }),
            None
        );
        assert_eq!(tries.get(), 1);
        let tries = Cell::new(0);
        assert_eq!(
            grow_buffer(34, |_| {
                tries.set(tries.get() + 1);
                Err::<Option<u8>, i32>(34)
            }),
            None
        );
        assert!(tries.get() < 30);
        // "no such user" is an answer, not a retry
        assert_eq!(grow_buffer(34, |_| Ok::<Option<u8>, i32>(None)), None);
    }

    // ---- removing through the open folder (HDIR-219) ----

    #[cfg(unix)]
    mod remove_at_unix {
        use super::*;
        use std::os::unix::fs::symlink;

        /// `a/x` is checked, then `a` is swapped for a link to `b`, which
        /// also holds an `x`: nothing in `b` may go.
        #[test]
        fn a_parent_swapped_for_a_link_after_the_check_sends_nothing_elsewhere() {
            for kind in [Kind::Dir, Kind::File] {
                let t = tempdir().unwrap();
                let a = t.path().join("a");
                let b = t.path().join("b");
                fs::create_dir_all(&a).unwrap();
                fs::create_dir_all(&b).unwrap();
                let make = |p: &Path| {
                    if kind == Kind::Dir {
                        fs::create_dir(p).unwrap();
                        fs::write(p.join("keep.txt"), "k").unwrap();
                    } else {
                        fs::write(p, "k").unwrap();
                    }
                };
                make(&a.join("x"));
                make(&b.join("x"));
                let checked = file_id(&a.join("x"), false).unwrap();
                fs::rename(&a, t.path().join("old")).unwrap();
                symlink(&b, &a).unwrap();
                let r = remove_at(&a, OsStr::new("x"), kind, checked);
                assert!(matches!(r, Err(RemoveAt::Changed)), "{kind:?}: {r:?}");
                assert!(b.join("x").exists(), "{kind:?}");
                assert!(t.path().join("old").join("x").exists(), "{kind:?}");
            }
        }

        #[test]
        fn the_item_swapped_for_a_link_to_a_folder_is_refused() {
            let t = tempdir().unwrap();
            let x = t.path().join("x");
            let other = t.path().join("other");
            fs::create_dir(&x).unwrap();
            fs::create_dir(&other).unwrap();
            fs::write(other.join("keep.txt"), "k").unwrap();
            let checked = file_id(&x, false).unwrap();
            fs::rename(&x, t.path().join("x.old")).unwrap();
            symlink(&other, &x).unwrap();
            let r = remove_at(t.path(), OsStr::new("x"), Kind::Dir, checked);
            assert!(matches!(r, Err(RemoveAt::Changed)), "{r:?}");
            assert!(other.join("keep.txt").exists());
        }

        #[test]
        fn what_cannot_be_opened_is_reported_as_nothing_removed() {
            let t = tempdir().unwrap();
            let x = t.path().join("x");
            fs::create_dir(&x).unwrap();
            let checked = file_id(&x, false).unwrap();
            let r = remove_at(&t.path().join("gone"), OsStr::new("x"), Kind::Dir, checked);
            assert!(matches!(r, Err(RemoveAt::Unopened(_))), "{r:?}");
            let r = remove_at(t.path(), OsStr::new("nope"), Kind::Dir, checked);
            assert!(matches!(r, Err(RemoveAt::Unopened(_))), "{r:?}");
            assert!(x.exists());
        }

        #[test]
        fn a_tree_deeper_than_the_limit_is_not_emptied_and_says_so() {
            crate::i18n::set_lang(crate::i18n::Lang::En);
            let t = tempdir().unwrap();
            let d = t.path().join("d");
            let deep = d.join("1").join("2").join("3");
            fs::create_dir_all(&deep).unwrap();
            fs::write(deep.join("f"), "f").unwrap();
            let id = file_id(&d, false).unwrap();
            let r = by_fd::remove_at(
                t.path(),
                OsStr::new("d"),
                Kind::Dir,
                id,
                1,
                &mut Watch::new(&|| false, &mut |_| {}),
            );
            match r {
                Err(RemoveAt::Io(e)) => assert!(e.to_string().contains("too deep"), "{e}"),
                r => panic!("{r:?}"),
            }
            assert!(deep.join("f").exists());
            // within the limit it goes
            by_fd::remove_at(
                t.path(),
                OsStr::new("d"),
                Kind::Dir,
                id,
                3,
                &mut Watch::new(&|| false, &mut |_| {}),
            )
            .unwrap();
            assert!(!d.exists());
        }

        #[test]
        fn an_item_in_a_folder_that_can_be_entered_but_not_read_goes() {
            use std::os::unix::fs::PermissionsExt;
            if unsafe { libc::geteuid() } == 0 {
                eprintln!("skipped: root may read it anyway");
                return;
            }
            let t = tempdir().unwrap();
            let drop = t.path().join("drop");
            fs::create_dir_all(drop.join("d").join("sub")).unwrap();
            fs::write(drop.join("f"), "f").unwrap();
            let ids = ["f", "d"].map(|n| file_id(&drop.join(n), false).unwrap());
            fs::set_permissions(&drop, fs::Permissions::from_mode(0o311)).unwrap();
            let f = remove_at(&drop, OsStr::new("f"), Kind::File, ids[0]);
            let d = remove_at(&drop, OsStr::new("d"), Kind::Dir, ids[1]);
            fs::set_permissions(&drop, fs::Permissions::from_mode(0o755)).unwrap();
            assert!(f.is_ok() && d.is_ok(), "{f:?} {d:?}");
            assert_eq!(fs::read_dir(&drop).unwrap().count(), 0);
        }

        #[test]
        fn a_kind_other_than_the_one_confirmed_is_refused() {
            let t = tempdir().unwrap();
            let x = t.path().join("x");
            fs::create_dir(&x).unwrap();
            let checked = file_id(&x, false).unwrap();
            let r = remove_at(t.path(), OsStr::new("x"), Kind::File, checked);
            assert!(matches!(r, Err(RemoveAt::Changed)), "{r:?}");
            assert!(x.exists());
        }

        #[test]
        fn a_tree_goes_whole_and_links_inside_are_removed_as_links() {
            let t = tempdir().unwrap();
            let outside = t.path().join("outside");
            fs::create_dir(&outside).unwrap();
            fs::write(outside.join("keep.txt"), "k").unwrap();
            let d = t.path().join("d");
            fs::create_dir_all(d.join("sub").join("deeper")).unwrap();
            fs::create_dir(d.join("empty")).unwrap();
            fs::write(d.join("sub").join("f.txt"), "f").unwrap();
            fs::write(d.join("sub").join("deeper").join("名 \n'.txt"), "g").unwrap();
            symlink(&outside, d.join("to_dir")).unwrap();
            symlink(outside.join("keep.txt"), d.join("sub").join("to_file")).unwrap();
            symlink(t.path().join("nowhere"), d.join("dangling")).unwrap();
            let checked = file_id(&d, false).unwrap();
            remove_at(t.path(), OsStr::new("d"), Kind::Dir, checked).unwrap();
            assert!(fs::symlink_metadata(&d).is_err());
            assert!(outside.join("keep.txt").exists());
            // a file and a link go as they are
            let f = t.path().join("f");
            fs::write(&f, "x").unwrap();
            remove_at(
                t.path(),
                OsStr::new("f"),
                Kind::File,
                file_id(&f, false).unwrap(),
            )
            .unwrap();
            assert!(!f.exists());
            let l = t.path().join("l");
            symlink(&outside, &l).unwrap();
            remove_at(
                t.path(),
                OsStr::new("l"),
                Kind::Link,
                file_id(&l, false).unwrap(),
            )
            .unwrap();
            assert!(fs::symlink_metadata(&l).is_err());
            assert!(outside.join("keep.txt").exists());
        }

        #[test]
        fn a_folder_that_cannot_be_emptied_says_so_and_keeps_the_rest() {
            use std::os::unix::fs::PermissionsExt;
            if unsafe { libc::geteuid() } == 0 {
                eprintln!("skipped: root may delete anyway");
                return;
            }
            let t = tempdir().unwrap();
            let d = t.path().join("d");
            let locked = d.join("locked");
            fs::create_dir_all(&locked).unwrap();
            fs::write(locked.join("f"), "f").unwrap();
            fs::set_permissions(&locked, fs::Permissions::from_mode(0o555)).unwrap();
            let r = remove_at(
                t.path(),
                OsStr::new("d"),
                Kind::Dir,
                file_id(&d, false).unwrap(),
            );
            fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
            assert!(matches!(r, Err(RemoveAt::Io(_))), "{r:?}");
            assert!(locked.join("f").exists());
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_that_stops_part_way_names_what_inside_stopped_it() {
        use std::os::unix::fs::PermissionsExt;
        // SAFETY: no arguments, cannot fail
        if unsafe { libc::geteuid() == 0 } {
            return;
        }
        struct Back(PathBuf);
        impl Drop for Back {
            fn drop(&mut self) {
                let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o755));
            }
        }
        let t = tempdir().unwrap();
        let d = t.path().join("d");
        tree(&d);
        fs::set_permissions(d.join("sub"), fs::Permissions::from_mode(0o555)).unwrap();
        let _back = Back(d.join("sub"));
        let (r, _h) = run(&[dir(&d)]);
        assert_eq!(r.inside, vec![(d.clone(), PathBuf::from("sub/b.txt"))]);
        assert_eq!(r.partial, 1);
    }

    /// Some file servers give 0 for every file: it would match any other.
    #[test]
    fn a_file_number_of_zero_on_another_computer_is_not_taken() {
        for lang in [crate::i18n::Lang::Ko, crate::i18n::Lang::En] {
            crate::i18n::with_lang(lang, || {
                let why = usable_id(FileId(7, 0), true).unwrap_err().to_string();
                assert!(
                    why.contains(crate::i18n::t("파일 번호", "file id")),
                    "{why}"
                );
                assert!(why.contains('0'), "{why}");
            });
        }
        assert_eq!(usable_id(FileId(7, 9), true).unwrap(), FileId(7, 9));
        assert_eq!(usable_id(FileId(7, 0), false).unwrap(), FileId(7, 0));
    }
}
