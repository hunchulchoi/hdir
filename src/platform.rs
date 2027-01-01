//! Platform-specific filesystem primitives (unix / windows).
//!
//! Everything that needs `std::os::unix`, `libc` or Win32 lives here so that
//! `fs_ops` stays platform-neutral.
//!
//! Known platform differences (documented limitations):
//! - Private temp permissions (0600 files / 0700 dirs) exist on unix only. On
//!   Windows only the readonly attribute is copied from the source.
//! - Windows has no `O_NOFOLLOW`; sources are opened with
//!   `FILE_FLAG_OPEN_REPARSE_POINT` after an `lstat`, and the opened handle is
//!   re-checked for a reparse point.
//! - Windows has no `file_index` on stable std, so the case-only rename identity
//!   check compares canonicalized paths case-insensitively.

use std::borrow::Cow;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io;
use std::path::Path;

// ---------------------------------------------------------------- names

/// `name` capped to `max` bytes (unix) or characters (windows). A character is
/// never cut in two: APFS refuses such a name (os error 92).
#[cfg(unix)]
pub fn truncated_name(name: &OsStr, max: usize) -> OsString {
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    let b = name.as_bytes();
    let mut end = b.len().min(max);
    // back to where a character starts: at most three bytes, whatever they are
    let inside = |at: usize| b.get(at).is_some_and(|c| c & 0xc0 == 0x80);
    for _ in 0..3 {
        if end > 0 && inside(end) {
            end -= 1;
        }
    }
    OsString::from_vec(b[..end].to_vec())
}

#[cfg(windows)]
pub fn truncated_name(name: &OsStr, max: usize) -> OsString {
    name.to_string_lossy()
        .chars()
        .take(max)
        .collect::<String>()
        .into()
}

// ------------------------------------------------------- os string <-> bytes

/// Bytes of an `OsStr`. Unix: the raw bytes. Windows: UTF-8 of the lossy
/// conversion (unpaired surrogates become U+FFFD). Used for remote (POSIX)
/// command text, which is byte oriented regardless of the local OS.
#[cfg(unix)]
pub fn os_bytes(s: &OsStr) -> Cow<'_, [u8]> {
    use std::os::unix::ffi::OsStrExt;
    Cow::Borrowed(s.as_bytes())
}

#[cfg(windows)]
pub fn os_bytes(s: &OsStr) -> Cow<'_, [u8]> {
    match s.to_string_lossy() {
        Cow::Borrowed(b) => Cow::Borrowed(b.as_bytes()),
        Cow::Owned(o) => Cow::Owned(o.into_bytes()),
    }
}

/// Inverse of [`os_bytes`]. Windows: invalid UTF-8 becomes U+FFFD.
#[cfg(unix)]
pub fn os_from_bytes(b: Vec<u8>) -> OsString {
    use std::os::unix::ffi::OsStringExt;
    OsString::from_vec(b)
}

#[cfg(windows)]
pub fn os_from_bytes(b: Vec<u8>) -> OsString {
    String::from_utf8_lossy(&b).into_owned().into()
}

// ----------------------------------------------------------- open / create

/// Open a copy source for reading without following links.
///
/// `Ok(None)` means the entry is not (or no longer) a plain file: a symlink or
/// reparse point was swapped in since the caller's lstat.
#[cfg(unix)]
pub fn open_source(src: &Path) -> io::Result<Option<fs::File>> {
    use std::os::unix::fs::OpenOptionsExt;
    // Never follow a symlink (O_NOFOLLOW) and never block on a FIFO (O_NONBLOCK).
    match fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(src)
    {
        Ok(f) => Ok(Some(f)),
        Err(e) if e.raw_os_error() == Some(libc::ELOOP) => Ok(None),
        Err(e) => Err(e),
    }
}

#[cfg(windows)]
pub fn open_source(src: &Path) -> io::Result<Option<fs::File>> {
    open_source_with(src, &|| {}, &|f| {
        use std::os::windows::fs::MetadataExt;
        Ok(f.metadata()?.file_attributes())
    })
}

/// [`open_source`] with two seams: `between` runs after the lstat check and
/// before the open (a place to swap the entry), `attrs` reads the opened handle's
/// file attributes.
#[cfg(windows)]
fn open_source_with(
    src: &Path,
    between: &dyn Fn(),
    attrs: &dyn Fn(&fs::File) -> io::Result<u32>,
) -> io::Result<Option<fs::File>> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT,
    };
    let lmeta = fs::symlink_metadata(src)?;
    if lmeta.file_type().is_symlink() || !lmeta.is_file() {
        return Ok(None);
    }
    between();
    // Do not traverse a reparse point swapped in after the lstat, then verify the
    // handle we actually got.
    let f = fs::OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(src)?;
    if attrs(&f)? & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Ok(None);
    }
    Ok(Some(f))
}

/// Open a log for following: reading only, links followed (the user picked
/// this name), never blocking on a FIFO, and on Windows without holding the
/// file against its writer: others may still write to it, rename it and
/// delete it.
#[cfg(unix)]
pub fn open_follow(path: &Path) -> io::Result<fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
}

#[cfg(windows)]
pub fn open_follow(path: &Path) -> io::Result<fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    // FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE
    fs::OpenOptions::new().read(true).share_mode(7).open(path)
}

/// Seconds and nanoseconds.
pub type ChangeTime = (i64, i64);

/// When the file or its attributes last changed. The system sets it on every
/// write, and unlike the modified time no program can set it back.
#[cfg(unix)]
pub fn change_time(md: &fs::Metadata) -> Option<ChangeTime> {
    use std::os::unix::fs::MetadataExt;
    Some((md.ctime(), md.ctime_nsec()))
}

/// The standard library has none here.
#[cfg(not(unix))]
pub fn change_time(_md: &fs::Metadata) -> Option<ChangeTime> {
    None
}

/// [`change_time`] of what is at `path` itself (a link is not followed),
/// looked at as `md`. Windows tells it of an open file only.
#[cfg(unix)]
pub fn change_time_at(_path: &Path, md: &fs::Metadata) -> Option<ChangeTime> {
    change_time(md)
}

#[cfg(windows)]
pub fn change_time_at(path: &Path, _md: &fs::Metadata) -> Option<ChangeTime> {
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_BASIC_INFO, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_READ_ATTRIBUTES, FileBasicInfo, GetFileInformationByHandleEx,
    };
    /// 1970 in steps of 100 ns since 1601.
    const UNIX_EPOCH: i64 = 116_444_736_000_000_000;
    let file = fs::OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .ok()?;
    // SAFETY: plain data, filled in by the call; a live handle, and the size
    // of the struct that goes with the class.
    let info = unsafe {
        let mut info: FILE_BASIC_INFO = std::mem::zeroed();
        let ok = GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileBasicInfo,
            std::ptr::from_mut(&mut info).cast(),
            size_of::<FILE_BASIC_INFO>() as u32,
        );
        (ok != 0).then_some(info)?
    };
    // (0: the file system keeps none)
    let at = (info.ChangeTime > 0).then(|| info.ChangeTime - UNIX_EPOCH)?;
    Some((at.div_euclid(10_000_000), at.rem_euclid(10_000_000) * 100))
}

/// Which file an open handle is: volume and file number (Unix: device and
/// inode), the same numbers `permdel::file_id` gives for a path.
#[cfg(unix)]
pub fn handle_key(f: &fs::File) -> io::Result<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let m = f.metadata()?;
    Ok((m.dev(), m.ino()))
}

#[cfg(windows)]
pub fn handle_key(f: &fs::File) -> io::Result<(u64, u64)> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
    };
    // SAFETY: plain data, filled in by the call; a live handle.
    let info = unsafe {
        let mut info: BY_HANDLE_FILE_INFORMATION = std::mem::zeroed();
        if GetFileInformationByHandle(f.as_raw_handle(), &mut info) == 0 {
            return Err(io::Error::last_os_error());
        }
        info
    };
    Ok((
        u64::from(info.dwVolumeSerialNumber),
        u64::from(info.nFileIndexHigh) << 32 | u64::from(info.nFileIndexLow),
    ))
}

/// New file, private (0600) until complete on unix.
#[cfg(unix)]
pub fn create_private_file(path: &Path) -> io::Result<fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

#[cfg(windows)]
pub fn create_private_file(path: &Path) -> io::Result<fs::File> {
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
}

/// Shut others out of the new, still empty file at `path`, where
/// [`create_private_file`] does not: on Windows it has what its folder hands
/// down until its own rules are set (a disk that keeps none, as FAT, has
/// nothing to set).
#[cfg(unix)]
pub fn keep_to_owner(_path: &Path) -> io::Result<()> {
    Ok(())
}

#[cfg(windows)]
pub use private_win::keep_to_owner;

/// Give the new, still empty file at `new` the access rules of the file at
/// `of` that it is to replace, or to be a copy of. (On unix the mode is all:
/// [`same_access`].)
#[cfg(unix)]
pub fn keep_rules(_new: &Path, _of: &Path) -> io::Result<()> {
    Ok(())
}

#[cfg(windows)]
pub use private_win::keep_rules;

/// Whether hdir of user `euid` goes where a link of `link_owner` leads. Root
/// could be led to any file of the system by a link in a user's folder.
#[cfg(unix)]
pub fn may_follow_link(euid: u32, link_owner: u32) -> bool {
    euid != 0 || link_owner == 0
}

/// Give a file made by [`create_private_file`] the owner, group and
/// permissions of the one it replaces or is a copy of. Without the right to
/// give it that group, the group gets nothing: it is another one.
#[cfg(unix)]
pub fn same_access(file: &fs::File, of: &fs::Metadata) -> io::Result<()> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt, fchown};
    let group = Some(of.gid());
    // root may be saving a user's file; anyone else cannot give one away
    let both = fchown(file, Some(of.uid()), group).is_ok();
    let shared = both || fchown(file, None, group).is_ok();
    let mode = kept_mode(of.permissions().mode(), both, shared);
    file.set_permissions(fs::Permissions::from_mode(mode))
}

/// Who gets what hdir of user `euid` makes in a folder of `owner` and
/// `group`; `None`: it stays with who made it. `sudo hdir` may run with the
/// home of a user, who could not read it otherwise.
#[cfg(unix)]
fn heir(euid: u32, owner: u32, group: u32) -> Option<(u32, u32)> {
    (euid == 0 && owner != 0).then_some((owner, group))
}

/// To whom belongs what is made in a folder: see [`heir`]. Looked at before
/// something is made there, by the folder itself: its owner could put
/// another one in its place.
pub struct Heir(#[cfg(unix)] Option<(u32, u32)>);

#[cfg(unix)]
impl Heir {
    pub fn of(folder: &Path) -> Heir {
        // SAFETY: geteuid has no preconditions and cannot fail.
        Heir::seen_by(folder, unsafe { libc::geteuid() })
    }

    /// [`Heir::of`] for the user `euid`.
    pub(crate) fn seen_by(folder: &Path, euid: u32) -> Heir {
        use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
        if euid != 0 {
            return Heir(None);
        }
        let here = folder.as_os_str().is_empty();
        let opened = fs::File::options()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(if here { Path::new(".") } else { folder });
        let of = opened.and_then(|f| f.metadata()).ok();
        Heir(of.and_then(|m| heir(euid, m.uid(), m.gid())))
    }

    /// Whether what is made there goes to another than who makes it.
    pub(crate) fn is_some(&self) -> bool {
        self.0.is_some()
    }

    /// What root would find in a folder of `owner` and `group`.
    #[cfg(test)]
    pub(crate) fn to(owner: u32, group: u32) -> Heir {
        Heir(Some((owner, group)))
    }

    /// Best effort.
    pub fn give(&self, made: &fs::File) {
        if let Some((owner, group)) = self.0 {
            let _ = std::os::unix::fs::fchown(made, Some(owner), Some(group));
        }
    }

    /// [`Heir::give`] for a file that may have been there before: only one
    /// that root made there. In a folder of the user it could be a second
    /// name of any file of root's.
    pub(crate) fn give_if_new(&self, file: &fs::File) {
        use std::os::unix::fs::MetadataExt;
        let only_here = |m: fs::Metadata| m.is_file() && m.uid() == 0 && m.nlink() == 1;
        if file.metadata().is_ok_and(only_here) {
            self.give(file);
        }
    }
}

#[cfg(windows)]
impl Heir {
    pub fn of(_folder: &Path) -> Heir {
        Heir()
    }

    pub fn give(&self, _made: &fs::File) {}

    pub(crate) fn give_if_new(&self, _file: &fs::File) {}
}

/// Make `dir` and what is missing above it, for this user alone if `private`;
/// each folder goes to whom it belongs ([`Heir`]).
pub fn make_dirs(dir: &Path, private: bool) -> io::Result<()> {
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut maker = fs::DirBuilder::new();
    #[cfg(unix)]
    if private {
        std::os::unix::fs::DirBuilderExt::mode(&mut maker, 0o700);
    }
    let _ = private;
    let missing: Vec<_> = dir
        .ancestors()
        .take_while(|d| !d.as_os_str().is_empty() && !d.is_dir())
        .collect();
    for dir in missing.into_iter().rev() {
        let heir = Heir::of(dir.parent().unwrap_or(Path::new("")));
        match maker.create(dir) {
            Ok(()) => finish_dir(dir, private, &heir),
            // (another hdir was faster)
            Err(_) if dir.is_dir() => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

#[cfg(unix)]
fn finish_dir(dir: &Path, private: bool, heir: &Heir) {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
    let opened = fs::File::options()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(dir);
    let Ok(made) = opened else { return };
    // SAFETY: geteuid has no preconditions and cannot fail.
    let euid = unsafe { libc::geteuid() };
    // whose folder it is in could have put another one of root's there: only
    // an empty one is changed
    let own = made.metadata().is_ok_and(|m| m.uid() == euid);
    if !own || !fs::read_dir(dir).is_ok_and(|mut d| d.next().is_none()) {
        return;
    }
    if private {
        // (an odd umask takes from what this user may do, too)
        let _ = made.set_permissions(fs::Permissions::from_mode(0o700));
    }
    heir.give(&made);
}

#[cfg(windows)]
fn finish_dir(_dir: &Path, _private: bool, _heir: &Heir) {}

#[cfg(unix)]
fn kept_mode(mode: u32, owner: bool, group: bool) -> u32 {
    mode & match (owner, group) {
        (true, true) => 0o7777,
        // setuid and the like are for the owner and group it had
        (_, true) => 0o777,
        (_, false) => 0o707,
    }
}

#[cfg(windows)]
pub fn same_access(file: &fs::File, of: &fs::Metadata) -> io::Result<()> {
    file.set_permissions(of.permissions())
}

/// New directory (atomic, fails if present), private (0700) on unix.
#[cfg(unix)]
pub fn create_private_dir(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new().mode(0o700).create(path)
}

#[cfg(windows)]
pub fn create_private_dir(path: &Path) -> io::Result<()> {
    fs::create_dir(path)
}

/// Set the modification time of a directory.
#[cfg(unix)]
pub fn set_dir_modified(dir: &Path, t: std::time::SystemTime) -> io::Result<()> {
    fs::File::open(dir)?.set_modified(t)
}

#[cfg(windows)]
pub fn set_dir_modified(dir: &Path, t: std::time::SystemTime) -> io::Result<()> {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_WRITE_ATTRIBUTES: u32 = 0x100;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    fs::OpenOptions::new()
        .access_mode(FILE_WRITE_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(dir)?
        .set_modified(t)
}

// ----------------------------------------------------------------- rename

/// Rename that replaces an existing `to` on purpose, but not the user's `._`
/// file beside it ([`crate::apple_double::spare`]).
#[cfg(unix)]
pub fn rename_replace(from: &Path, to: &Path) -> io::Result<()> {
    crate::apple_double::spare(to)?;
    fs::rename(from, to)
}

/// How long a file of hdir may be in use when it is saved: long enough for a
/// virus scanner or another hdir to read a small one, short enough for a save
/// on the UI thread.
const IN_USE: std::time::Duration = std::time::Duration::from_millis(200);

/// [`rename_replace`] for the files that hdir keeps (settings, favourites,
/// aliases, last places), also where a link leads to them. Windows replaces
/// no file that somebody has open, be it only to read it (measured:
/// `ERROR_ACCESS_DENIED`, whatever the reader shares). Such a reader is gone
/// in a moment, so it is tried again for a short time.
///
/// Not for copying and moving: what is there after a wait may be another file
/// than the one the user agreed to lose.
pub fn rename_saved(from: &Path, to: &Path) -> io::Result<()> {
    rename_saved_within(from, to, IN_USE)
}

fn rename_saved_within(from: &Path, to: &Path, max: std::time::Duration) -> io::Result<()> {
    try_again(max, |e| in_use(e, to), || rename_replace(from, to))
}

#[cfg(unix)]
fn in_use(_: &io::Error, _: &Path) -> bool {
    false
}

/// (A folder in the way does not go by waiting, and a readonly file is made
/// writable for each try: that is done once.)
#[cfg(windows)]
fn in_use(e: &io::Error, to: &Path) -> bool {
    use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION};
    [ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION]
        .iter()
        .any(|code| e.raw_os_error() == Some(*code as i32))
        && fs::symlink_metadata(to).is_ok_and(|m| m.is_file() && !m.permissions().readonly())
}

/// `job`, again and again while it fails in a way that `passes`, for `max` at
/// most. What it said last is the result.
pub(crate) fn try_again<T>(
    max: std::time::Duration,
    passes: impl Fn(&io::Error) -> bool,
    mut job: impl FnMut() -> io::Result<T>,
) -> io::Result<T> {
    const STEP: std::time::Duration = std::time::Duration::from_millis(10);
    let start = std::time::Instant::now();
    loop {
        match job() {
            Err(e) if passes(&e) && start.elapsed() < max => std::thread::sleep(STEP),
            done => return done,
        }
    }
}

#[cfg(windows)]
pub fn rename_replace(from: &Path, to: &Path) -> io::Result<()> {
    use windows_sys::Win32::Foundation::ERROR_ACCESS_DENIED;
    use windows_sys::Win32::Storage::FileSystem::MOVEFILE_REPLACE_EXISTING;
    match move_file_ex(from, to, MOVEFILE_REPLACE_EXISTING) {
        // A readonly destination file blocks the replace on Windows, unlike a
        // POSIX rename. The caller already approved overwriting: lift the attribute
        // for the replace and put it back if the replace still fails.
        Err(e) if e.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32) => {
            let Ok(meta) = fs::symlink_metadata(to) else {
                return Err(e);
            };
            if !meta.is_file() || !meta.permissions().readonly() {
                return Err(e);
            }
            let mut writable = meta.permissions();
            #[allow(clippy::permissions_set_readonly_false)]
            writable.set_readonly(false);
            fs::set_permissions(to, writable)?;
            let res = move_file_ex(from, to, MOVEFILE_REPLACE_EXISTING);
            if res.is_err() {
                let _ = fs::set_permissions(to, meta.permissions());
            }
            res
        }
        other => other,
    }
}

/// `path` in `\\?\` form when it is absolute and too long for `MAX_PATH`
/// (std does this for its own calls, raw Win32 calls must do it themselves).
#[cfg(windows)]
pub fn long_path(path: &Path) -> std::path::PathBuf {
    const SHORT: usize = 240; // below MAX_PATH (260) with room for a trailing name
    if path.as_os_str().len() < SHORT {
        return path.to_path_buf();
    }
    // relative, device paths, `..`: the original is kept. A `.` part is
    // dropped first (lexically, as `components` does).
    verbatim_form(path)
        .or_else(|| verbatim_form(&path.components().collect::<std::path::PathBuf>()))
        .unwrap_or_else(|| path.to_path_buf())
}

/// `path` always in `\\?\` form, whatever its length, so that Win32 reads
/// the name as it is: no trailing `.` or space stripped, no `CON`/`NUL`
/// device. Only an absolute path with no `.` or `..` part has one: `None`
/// for a relative path, a device path (`\\.\`) and those with `.`/`..`.
/// Built from `OsString` parts, so names that are not valid UTF-16 stay.
#[cfg(windows)]
pub fn verbatim_form(path: &Path) -> Option<std::path::PathBuf> {
    use std::os::windows::ffi::OsStrExt;
    use std::path::{Component, Prefix};
    let mut comps = path.components();
    let Some(Component::Prefix(prefix)) = comps.next() else {
        return None; // relative
    };
    let mut out = match prefix.kind() {
        Prefix::Disk(d) => {
            if path.components().nth(1) != Some(Component::RootDir) {
                return None; // `C:rel` is relative to the drive's own folder
            }
            std::ffi::OsString::from(format!(r"\\?\{}:", d as char))
        }
        Prefix::UNC(server, share) => {
            let mut s = std::ffi::OsString::from(r"\\?\UNC\");
            s.push(server);
            s.push(r"\");
            s.push(share);
            s
        }
        Prefix::Verbatim(_) | Prefix::VerbatimUNC(..) | Prefix::VerbatimDisk(_) => {
            return Some(path.to_path_buf());
        }
        Prefix::DeviceNS(_) => return None,
    };
    // `components` drops a `.` inside the path: look at the raw parts
    let dot = path
        .as_os_str()
        .encode_wide()
        .collect::<Vec<u16>>()
        .split(|&c| c == u16::from(b'\\') || c == u16::from(b'/'))
        .any(|part| part == [u16::from(b'.')]);
    if dot {
        return None;
    }
    let mut named = false;
    for c in comps {
        match c {
            Component::RootDir => {}
            Component::Normal(n) => {
                out.push(r"\");
                out.push(n);
                named = true;
            }
            _ => return None, // `..` is not resolved in verbatim paths
        }
    }
    if !named {
        out.push(r"\"); // `\\?\C:` alone is the volume, not its root folder
    }
    Some(out.into())
}

/// `MoveFileExW` with `flags`; without `MOVEFILE_REPLACE_EXISTING` it fails with
/// `ERROR_ALREADY_EXISTS` (-> `AlreadyExists`) if `to` exists, and without
/// `MOVEFILE_COPY_ALLOWED` a cross-volume move fails with `ERROR_NOT_SAME_DEVICE`.
#[cfg(windows)]
fn move_file_ex(
    from: &Path,
    to: &Path,
    flags: windows_sys::Win32::Storage::FileSystem::MOVE_FILE_FLAGS,
) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::MoveFileExW;
    let wide = |p: &Path| -> io::Result<Vec<u16>> {
        let p = long_path(p);
        let mut v: Vec<u16> = p.as_os_str().encode_wide().collect();
        if v.contains(&0) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "nul in path"));
        }
        v.push(0);
        Ok(v)
    };
    let (f, t) = (wide(from)?, wide(to)?);
    // SAFETY: both buffers are valid NUL-terminated UTF-16 strings for the call.
    if unsafe { MoveFileExW(f.as_ptr(), t.as_ptr(), flags) } != 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Whether a rename failure means "different filesystem" (EXDEV).
#[cfg(unix)]
pub fn is_cross_device(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::CrossesDevices || e.raw_os_error() == Some(libc::EXDEV)
}

#[cfg(windows)]
pub fn is_cross_device(e: &io::Error) -> bool {
    use windows_sys::Win32::Foundation::ERROR_NOT_SAME_DEVICE;
    e.kind() == io::ErrorKind::CrossesDevices
        || e.raw_os_error() == Some(ERROR_NOT_SAME_DEVICE as i32)
}

/// The atomic no-replace rename is unavailable here (fall back to link + unlink).
#[cfg(unix)]
pub fn is_unsupported(e: &io::Error) -> bool {
    matches!(
        e.raw_os_error(),
        Some(libc::EINVAL | libc::ENOSYS | libc::ENOTSUP)
    )
}

#[cfg(windows)]
pub fn is_unsupported(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::Unsupported
}

/// A hard link was refused by the filesystem (e.g. EPERM on some mounts).
#[cfg(unix)]
pub fn is_link_refused(e: &io::Error) -> bool {
    e.raw_os_error() == Some(libc::EPERM)
}

#[cfg(windows)]
pub fn is_link_refused(_e: &io::Error) -> bool {
    false
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
pub fn rename_noreplace_os(from: &Path, to: &Path) -> io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let bad = || io::Error::new(io::ErrorKind::InvalidInput, "nul in path");
    let f = CString::new(from.as_os_str().as_bytes()).map_err(|_| bad())?;
    let t = CString::new(to.as_os_str().as_bytes()).map_err(|_| bad())?;
    #[cfg(target_os = "macos")]
    // SAFETY: both pointers are valid NUL-terminated strings for the call.
    let rc = unsafe { libc::renamex_np(f.as_ptr(), t.as_ptr(), libc::RENAME_EXCL) };
    #[cfg(target_os = "linux")]
    // SAFETY: both pointers are valid NUL-terminated strings for the call.
    let rc = unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            f.as_ptr(),
            libc::AT_FDCWD,
            t.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "linux"))))]
pub fn rename_noreplace_os(_from: &Path, _to: &Path) -> io::Result<()> {
    Err(io::Error::from_raw_os_error(libc::ENOSYS))
}

#[cfg(windows)]
pub fn rename_noreplace_os(from: &Path, to: &Path) -> io::Result<()> {
    // Atomic and never replaces: fails with AlreadyExists if `to` exists.
    move_file_ex(from, to, 0)
}

// ------------------------------------------------------------ test helpers

/// A cross-device rename failure as the OS reports it.
#[cfg(all(test, unix))]
pub fn test_exdev() -> io::Error {
    io::Error::from_raw_os_error(libc::EXDEV)
}

#[cfg(all(test, windows))]
pub fn test_exdev() -> io::Error {
    io::Error::from_raw_os_error(windows_sys::Win32::Foundation::ERROR_NOT_SAME_DEVICE as i32)
}

/// "Atomic no-replace rename unsupported" as the OS reports it.
#[cfg(all(test, unix))]
pub fn test_unsupported() -> io::Error {
    io::Error::from_raw_os_error(libc::ENOTSUP)
}

#[cfg(all(test, windows))]
pub fn test_unsupported() -> io::Error {
    io::Error::from(io::ErrorKind::Unsupported)
}

/// Raw OS codes a hard link can fail with that must all end as "unsupported".
#[cfg(all(test, unix))]
pub fn test_link_failures() -> Vec<i32> {
    vec![libc::EXDEV, libc::EPERM, libc::ENOTSUP]
}

#[cfg(all(test, windows))]
pub fn test_link_failures() -> Vec<i32> {
    vec![windows_sys::Win32::Foundation::ERROR_NOT_SAME_DEVICE as i32]
}

// --------------------------------------------------------------- identity

/// Whether `a` and `b` are the same filesystem object (no symlink following).
#[cfg(unix)]
pub fn same_file(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (fs::symlink_metadata(a), fs::symlink_metadata(b)) {
        (Ok(x), Ok(y)) => x.dev() == y.dev() && x.ino() == y.ino(),
        _ => false,
    }
}

#[cfg(windows)]
pub fn same_file(a: &Path, b: &Path) -> bool {
    // `file_index` is not stable: compare the resolved paths case-insensitively.
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(x), Ok(y)) => x.to_string_lossy().to_lowercase() == y.to_string_lossy().to_lowercase(),
        _ => false,
    }
}

// --------------------------------------------------------------- symlinks

/// Create a symlink at `link` pointing to `target`. `src` is the link being
/// copied, used on Windows to choose a file or directory symlink.
#[cfg(unix)]
pub fn create_symlink(target: &Path, link: &Path, _src: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

#[cfg(windows)]
pub fn create_symlink(target: &Path, link: &Path, src: &Path) -> io::Result<()> {
    // Windows distinguishes file and directory links. The kind is a property of
    // the source link itself, so a broken or inaccessible dir link stays a dir link.
    use std::os::windows::fs::FileTypeExt;
    if fs::symlink_metadata(src).is_ok_and(|m| m.file_type().is_symlink_dir()) {
        std::os::windows::fs::symlink_dir(target, link)
    } else {
        std::os::windows::fs::symlink_file(target, link)
    }
}

/// Delete a symlink (or any non-directory entry). Windows directory symlinks
/// need `remove_dir`; file links and files need `remove_file`.
#[cfg(unix)]
pub fn remove_link(path: &Path) -> io::Result<()> {
    fs::remove_file(path)
}

#[cfg(windows)]
pub fn remove_link(path: &Path) -> io::Result<()> {
    use std::os::windows::fs::FileTypeExt;
    if fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink_dir()) {
        fs::remove_dir(path)
    } else {
        fs::remove_file(path)
    }
}

/// `rmdir`: removes the folder `path` only when nothing is in it
/// (`DirectoryNotEmpty` otherwise, and also for one that cannot be read).
/// It exists because macOS's own `rmdir` takes `._` files along when a folder
/// holds nothing else; what arrives between the look and the removal can
/// still go that way, as no call does both at once.
pub fn remove_empty_dir(path: &Path) -> io::Result<()> {
    // a link or a file is left for `remove_dir` to refuse
    if cfg!(target_os = "macos") && fs::symlink_metadata(path).is_ok_and(|m| m.is_dir()) {
        let not_empty = io::ErrorKind::DirectoryNotEmpty;
        let unread = |e: io::Error| match e.kind() {
            io::ErrorKind::NotFound => e,
            _ => io::Error::new(
                not_empty,
                crate::tr!("폴더를 읽을 수 없음: {e}", "cannot read the folder: {e}"),
            ),
        };
        if let Some(entry) = fs::read_dir(path).map_err(unread)?.next() {
            entry.map_err(unread)?;
            return Err(not_empty.into());
        }
    }
    fs::remove_dir(path)
}

/// Creating a symlink was refused for lack of privilege (Windows without
/// developer mode / `SeCreateSymbolicLinkPrivilege`).
#[cfg(unix)]
pub fn is_symlink_privilege_error(_e: &io::Error) -> bool {
    false
}

#[cfg(windows)]
pub fn is_symlink_privilege_error(e: &io::Error) -> bool {
    use windows_sys::Win32::Foundation::ERROR_PRIVILEGE_NOT_HELD;
    e.raw_os_error() == Some(ERROR_PRIVILEGE_NOT_HELD as i32)
}

#[cfg(all(test, windows))]
mod tests {

    /// The 8.3 name of `path`, when the volume keeps one that differs.
    #[cfg(windows)]
    fn short_name(path: &Path) -> Option<std::path::PathBuf> {
        use std::os::windows::ffi::{OsStrExt, OsStringExt};
        use windows_sys::Win32::Storage::FileSystem::GetShortPathNameW;
        let w: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        let mut buf = vec![0u16; 1024];
        let n = unsafe { GetShortPathNameW(w.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) };
        if n == 0 || n as usize >= buf.len() {
            return None;
        }
        buf.truncate(n as usize);
        let short = std::path::PathBuf::from(std::ffi::OsString::from_wide(&buf));
        (short != path).then_some(short)
    }

    #[cfg(windows)]
    #[test]
    fn a_folder_is_the_same_under_its_short_8_3_name() {
        let t = tempfile::tempdir().unwrap();
        let long = t.path().join("a rather long folder name");
        std::fs::create_dir(&long).unwrap();
        let long = super::exact(&long);
        let Some(short) = short_name(&long) else {
            eprintln!("SKIPPED: no 8.3 names on this volume");
            return;
        };
        assert!(super::same_dir(&short, &long), "{short:?} {long:?}");
        assert!(super::same_dir(&long, &short), "{long:?} {short:?}");
        let other = t.path().join("a rather long folder name 2");
        std::fs::create_dir(&other).unwrap();
        assert!(!super::same_dir(&short, &other), "another folder");
        // `x.` (made through \\?\) is not `x`, under the short name too
        std::fs::create_dir(long.join("x")).unwrap();
        let dotted = super::verbatim_form(&long.join("x.")).unwrap();
        std::fs::create_dir(&dotted).unwrap();
        assert!(!super::same_dir(&short.join("x."), &short.join("x")));
        assert!(!super::same_dir(&short.join("x."), &long.join("x")));
    }
    use super::*;

    #[test]
    fn long_paths_get_the_verbatim_prefix_short_ones_do_not() {
        let short = Path::new(r"C:\a\b");
        assert_eq!(long_path(short), short);
        let long = format!(r"C:\{}\f", "x".repeat(250));
        assert_eq!(
            long_path(Path::new(&long)),
            Path::new(&format!(r"\\?\C:\{}\f", "x".repeat(250)))
        );
        let unc = format!(r"\\srv\share\{}\f", "x".repeat(250));
        assert_eq!(
            long_path(Path::new(&unc)),
            Path::new(&format!(r"\\?\UNC\srv\share\{}\f", "x".repeat(250)))
        );
        let rel = "y".repeat(300);
        assert_eq!(long_path(Path::new(&rel)), Path::new(&rel));
    }

    #[test]
    fn swapped_in_symlink_between_check_and_open_is_never_read() {
        use std::os::windows::fs::symlink_file;
        let t = tempfile::tempdir().unwrap();
        let f = t.path().join("f");
        let secret = t.path().join("secret");
        fs::write(&f, "plain").unwrap();
        fs::write(&secret, "SECRET").unwrap();
        let swapped = std::cell::Cell::new(false);
        let swap = || {
            fs::remove_file(&f).unwrap();
            match symlink_file(&secret, &f) {
                Ok(()) => swapped.set(true),
                Err(e) if is_symlink_privilege_error(&e) => fs::write(&f, "plain").unwrap(),
                Err(e) => panic!("swap failed: {e}"),
            }
        };
        let real = |h: &fs::File| {
            use std::os::windows::fs::MetadataExt;
            Ok(h.metadata()?.file_attributes())
        };
        let r = open_source_with(&f, &swap, &real).unwrap();
        if swapped.get() {
            assert!(r.is_none(), "a swapped-in symlink must not be opened");
        } else {
            // No symlink privilege: simulate the handle re-check seeing a reparse point.
            use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
            let r = open_source_with(&f, &|| {}, &|_| Ok(FILE_ATTRIBUTE_REPARSE_POINT)).unwrap();
            assert!(r.is_none(), "reparse-point handle must be rejected");
        }
    }

    #[test]
    fn move_file_ex_works_beyond_max_path() {
        let t = tempfile::tempdir().unwrap();
        let mut d = t.path().to_path_buf();
        while d.as_os_str().len() < 280 {
            d.push("deepdir_deepdir");
        }
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join("a"), "x").unwrap();
        rename_noreplace_os(&d.join("a"), &d.join("b")).unwrap();
        assert_eq!(fs::read_to_string(d.join("b")).unwrap(), "x");
    }
}

#[cfg(test)]
mod try_again_tests {
    use super::*;
    use std::time::{Duration, Instant};

    const LONG: Duration = Duration::from_secs(30);

    fn busy() -> io::Error {
        io::ErrorKind::PermissionDenied.into()
    }

    #[test]
    fn a_failure_that_passes_is_tried_again() {
        let mut left = 3;
        let done = try_again(
            LONG,
            |e| e.kind() == io::ErrorKind::PermissionDenied,
            || {
                left -= 1;
                if left > 0 { Err(busy()) } else { Ok("done") }
            },
        );
        assert_eq!((done.unwrap(), left), ("done", 0));
    }

    #[test]
    fn another_failure_is_told_at_once() {
        let mut tries = 0;
        let done: io::Result<()> = try_again(
            LONG,
            |e| e.kind() == io::ErrorKind::PermissionDenied,
            || {
                tries += 1;
                Err(io::ErrorKind::NotFound.into())
            },
        );
        assert_eq!(done.unwrap_err().kind(), io::ErrorKind::NotFound);
        assert_eq!(tries, 1);
    }

    #[test]
    fn it_ends_when_the_failure_stays() {
        let start = Instant::now();
        let done: io::Result<()> = try_again(Duration::from_millis(30), |_| true, || Err(busy()));
        assert_eq!(done.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
        assert!(start.elapsed() >= Duration::from_millis(30));
    }

    #[cfg(windows)]
    fn new_and_old(t: &tempfile::TempDir) -> (std::path::PathBuf, std::path::PathBuf) {
        let (new, old) = (t.path().join("새 a"), t.path().join("옛 b"));
        fs::write(&new, "new").unwrap();
        fs::write(&old, "old").unwrap();
        (new, old)
    }

    #[cfg(windows)]
    #[test]
    fn a_file_is_replaced_once_its_reader_is_gone() {
        let t = tempfile::tempdir().unwrap();
        let (new, old) = new_and_old(&t);
        let reader = fs::File::open(&old).unwrap();
        assert!(rename_replace(&new, &old).is_err(), "Windows lets it now?");
        let gone = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            drop(reader);
        });
        rename_saved_within(&new, &old, LONG).unwrap();
        gone.join().unwrap();
        assert_eq!(fs::read_to_string(&old).unwrap(), "new");
        assert!(!new.exists());
    }

    #[cfg(windows)]
    #[test]
    fn a_file_in_use_for_long_is_left_as_it_is() {
        let t = tempfile::tempdir().unwrap();
        let (new, old) = new_and_old(&t);
        let _reader = fs::File::open(&old).unwrap();
        assert!(rename_saved_within(&new, &old, Duration::from_millis(30)).is_err());
        assert_eq!(fs::read_to_string(&old).unwrap(), "old");
        assert_eq!(fs::read_to_string(&new).unwrap(), "new");
    }
}

// ---- extended attributes (Finder tags, resource forks, `user.*`) ----
//
// Copied best effort on Linux and macOS; elsewhere nothing happens. Paths
// are never followed through a final symlink. A target filesystem without
// xattr support is not an error.

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod xattr_sys {
    use std::ffi::{CStr, CString};
    use std::io;
    use std::os::raw::{c_char, c_void};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::io::RawFd;
    use std::path::Path;

    /// What the calls act on: an open file, or a path (not followed).
    #[derive(Clone, Copy)]
    pub enum On<'a> {
        Fd(RawFd),
        Path(&'a CStr),
    }

    pub fn cpath(p: &Path) -> io::Result<CString> {
        CString::new(p.as_os_str().as_bytes())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in path"))
    }

    fn check(n: isize) -> io::Result<usize> {
        if n < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(n as usize)
        }
    }

    #[cfg(target_os = "macos")]
    const NOFOLLOW: i32 = libc::XATTR_NOFOLLOW;

    // SAFETY (all calls below): the buffers are valid for the lengths passed,
    // names and paths are NUL-terminated C strings.
    fn raw_list(on: On, buf: *mut c_char, len: usize) -> io::Result<usize> {
        check(unsafe {
            match on {
                #[cfg(target_os = "linux")]
                On::Fd(fd) => libc::flistxattr(fd, buf, len),
                #[cfg(target_os = "linux")]
                On::Path(p) => libc::llistxattr(p.as_ptr(), buf, len),
                #[cfg(target_os = "macos")]
                On::Fd(fd) => libc::flistxattr(fd, buf, len, 0),
                #[cfg(target_os = "macos")]
                On::Path(p) => libc::listxattr(p.as_ptr(), buf, len, NOFOLLOW),
            }
        })
    }

    fn raw_get(on: On, name: &CStr, buf: *mut c_void, len: usize) -> io::Result<usize> {
        check(unsafe {
            match on {
                #[cfg(target_os = "linux")]
                On::Fd(fd) => libc::fgetxattr(fd, name.as_ptr(), buf, len),
                #[cfg(target_os = "linux")]
                On::Path(p) => libc::lgetxattr(p.as_ptr(), name.as_ptr(), buf, len),
                #[cfg(target_os = "macos")]
                On::Fd(fd) => libc::fgetxattr(fd, name.as_ptr(), buf, len, 0, 0),
                #[cfg(target_os = "macos")]
                On::Path(p) => libc::getxattr(p.as_ptr(), name.as_ptr(), buf, len, 0, NOFOLLOW),
            }
        })
    }

    pub fn set(on: On, name: &CStr, value: &[u8]) -> io::Result<()> {
        #[cfg(test)]
        if super::writes_refused() {
            return Err(io::Error::from_raw_os_error(libc::ENOTSUP));
        }
        let (v, n) = (value.as_ptr().cast::<c_void>(), value.len());
        let r = unsafe {
            match on {
                #[cfg(target_os = "linux")]
                On::Fd(fd) => libc::fsetxattr(fd, name.as_ptr(), v, n, 0),
                #[cfg(target_os = "linux")]
                On::Path(p) => libc::lsetxattr(p.as_ptr(), name.as_ptr(), v, n, 0),
                #[cfg(target_os = "macos")]
                On::Fd(fd) => libc::fsetxattr(fd, name.as_ptr(), v, n, 0, 0),
                #[cfg(target_os = "macos")]
                On::Path(p) => libc::setxattr(p.as_ptr(), name.as_ptr(), v, n, 0, NOFOLLOW),
            }
        };
        if r < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    /// Size query then read; retried when the value grew in between.
    fn read_sized(
        mut read: impl FnMut(*mut u8, usize) -> io::Result<usize>,
    ) -> io::Result<Vec<u8>> {
        for _ in 0..4 {
            let len = read(std::ptr::null_mut(), 0)?;
            let mut buf = vec![0u8; len];
            match read(buf.as_mut_ptr(), len) {
                // with a 0-length buffer the call is a size query again: a
                // value that grew in between must be read anew
                Ok(n) if n <= len && (len > 0 || n == 0) => {
                    buf.truncate(n);
                    return Ok(buf);
                }
                Ok(_) => continue,
                Err(e) if e.raw_os_error() == Some(libc::ERANGE) => continue,
                Err(e) => return Err(e),
            }
        }
        Err(io::Error::from_raw_os_error(libc::ERANGE))
    }

    pub fn names(on: On) -> io::Result<Vec<CString>> {
        let all = read_sized(|b, n| raw_list(on, b.cast(), n))?;
        Ok(all
            .split(|&c| c == 0)
            .filter(|n| !n.is_empty())
            .filter_map(|n| CString::new(n).ok())
            .collect())
    }

    pub fn get(on: On, name: &CStr) -> io::Result<Vec<u8>> {
        read_sized(|b, n| raw_get(on, name, b.cast(), n))
    }

    pub fn is_missing(e: &io::Error) -> bool {
        #[cfg(target_os = "linux")]
        let nodata = libc::ENODATA;
        #[cfg(target_os = "macos")]
        let nodata = libc::ENOATTR;
        e.raw_os_error() == Some(nodata)
    }

    pub fn is_unsupported(e: &io::Error) -> bool {
        matches!(e.raw_os_error(), Some(c) if c == libc::ENOTSUP || c == libc::EOPNOTSUPP)
    }
    #[cfg(test)]
    mod tests {
        use super::*;

        #[cfg(unix)]
        #[test]
        fn what_root_makes_in_the_folder_of_a_user_is_the_users() {
            for (euid, owner, given) in [
                (0, 1000, Some((1000, 50))),
                (0, 0, None),
                (1000, 1000, None),
                (1000, 1001, None),
                (1000, 0, None),
            ] {
                assert_eq!(
                    crate::platform::heir(euid, owner, 50),
                    given,
                    "{euid} {owner}"
                );
            }
        }

        /// A reader answering size queries and reads from a script of
        /// (size, value) steps, like a value that changes between calls.
        fn scripted(
            steps: Vec<io::Result<Vec<u8>>>,
        ) -> impl FnMut(*mut u8, usize) -> io::Result<usize> {
            let mut steps = steps.into_iter();
            move |buf, len| {
                let v = steps.next().expect("no more calls")?;
                if len > 0 && v.len() <= len {
                    // SAFETY: the caller's buffer holds `len` bytes.
                    unsafe { std::ptr::copy_nonoverlapping(v.as_ptr(), buf, v.len()) };
                }
                Ok(v.len())
            }
        }

        #[test]
        fn a_value_that_grows_from_zero_is_read_again() {
            // size 0, then (buffer of 0) it is now 3 long, size 3, read 3
            let r = read_sized(scripted(vec![
                Ok(vec![]),
                Ok(b"abc".to_vec()),
                Ok(b"abc".to_vec()),
                Ok(b"abc".to_vec()),
            ]));
            assert_eq!(r.unwrap(), b"abc");
        }

        #[test]
        fn erange_retries_and_then_gives_up() {
            let erange = || Err(io::Error::from_raw_os_error(libc::ERANGE));
            let r = read_sized(scripted(vec![
                Ok(b"ab".to_vec()),
                erange(),
                Ok(b"abcd".to_vec()),
                Ok(b"abcd".to_vec()),
            ]));
            assert_eq!(r.unwrap(), b"abcd");
            let mut steps = Vec::new();
            for _ in 0..4 {
                steps.push(Ok(b"ab".to_vec()));
                steps.push(erange());
            }
            let e = read_sized(scripted(steps)).unwrap_err();
            assert_eq!(e.raw_os_error(), Some(libc::ERANGE));
        }
    }
}

/// What a copy of extended attributes (and, on macOS, the extended ACL)
/// could not carry over.
#[derive(Debug, Default)]
pub struct MetaCopy {
    /// Attributes that matter ([`matters_locally`]) and did not arrive; a
    /// macOS ACL shows as `ACL`.
    pub lost: Vec<String>,
    /// An access list (POSIX ACL, macOS ACL) did not arrive: the copy must
    /// not be more open than the mode bits alone allow the source's group.
    pub acl_lost: bool,
    /// The first other failure, for a warning.
    pub err: Option<io::Error>,
}

/// POSIX ACLs travel as these xattrs on Linux.
pub fn is_acl_xattr(name: &[u8]) -> bool {
    name.starts_with(b"system.posix_acl_")
}

/// Whether losing the attribute `name` in a local copy loses something the
/// user made: what [`lost_by_tar`] counts, plus Linux's POSIX ACLs.
pub fn matters_locally(mac: bool, name: &[u8]) -> bool {
    lost_by_tar(mac, name) || (!mac && is_acl_xattr(name))
}

#[cfg(test)]
thread_local! {
    static REFUSE_WRITES: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
fn writes_refused() -> bool {
    REFUSE_WRITES.with(|r| r.get())
}

/// Run `f` as if every xattr and ACL write on this thread hit a target that
/// holds none (a FAT disk).
#[cfg(test)]
pub fn refuse_xattr_writes<T>(f: impl FnOnce() -> T) -> T {
    REFUSE_WRITES.with(|r| r.set(true));
    let out = f();
    REFUSE_WRITES.with(|r| r.set(false));
    out
}

/// macOS: copy the extended ACL of `from` onto `to`. `Ok(false)`: there is
/// none.
#[cfg(target_os = "macos")]
fn copy_mac_acl(from: xattr_sys::On, to: xattr_sys::On) -> io::Result<bool> {
    use xattr_sys::On;
    unsafe extern "C" {
        fn acl_get_fd_np(fd: libc::c_int, ty: libc::c_int) -> *mut libc::c_void;
        fn acl_get_link_np(path: *const libc::c_char, ty: libc::c_int) -> *mut libc::c_void;
        fn acl_set_fd_np(fd: libc::c_int, acl: *mut libc::c_void, ty: libc::c_int) -> libc::c_int;
        fn acl_set_link_np(
            path: *const libc::c_char,
            ty: libc::c_int,
            acl: *mut libc::c_void,
        ) -> libc::c_int;
        fn acl_free(obj: *mut libc::c_void) -> libc::c_int;
    }
    const ACL_TYPE_EXTENDED: libc::c_int = 0x0000_0100;
    // SAFETY: valid fds / NUL-terminated paths; a returned ACL is freed once.
    let acl = unsafe {
        match from {
            On::Fd(fd) => acl_get_fd_np(fd, ACL_TYPE_EXTENDED),
            On::Path(p) => acl_get_link_np(p.as_ptr(), ACL_TYPE_EXTENDED),
        }
    };
    if acl.is_null() {
        let e = io::Error::last_os_error();
        return if e.raw_os_error() == Some(libc::ENOENT) {
            Ok(false)
        } else {
            Err(e)
        };
    }
    #[cfg(test)]
    if writes_refused() {
        unsafe { acl_free(acl) };
        return Err(io::Error::from_raw_os_error(libc::ENOTSUP));
    }
    let r = unsafe {
        match to {
            On::Fd(fd) => acl_set_fd_np(fd, acl, ACL_TYPE_EXTENDED),
            On::Path(p) => acl_set_link_np(p.as_ptr(), ACL_TYPE_EXTENDED, acl),
        }
    };
    let e = io::Error::last_os_error();
    unsafe { acl_free(acl) };
    if r == 0 { Ok(true) } else { Err(e) }
}

/// Copy every extended attribute (and the macOS ACL) from `from` to `to`,
/// noting what did not arrive ([`MetaCopy`]). An attribute that vanished
/// meanwhile is not a loss.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn copy_xattrs_on(from: xattr_sys::On, to: xattr_sys::On) -> MetaCopy {
    let mac = cfg!(target_os = "macos");
    let mut out = MetaCopy::default();
    #[cfg(target_os = "macos")]
    if let Err(e) = copy_mac_acl(from, to) {
        out.lost.push("ACL".into());
        out.acl_lost = true;
        out.err.get_or_insert(e);
    }
    let names = match xattr_sys::names(from) {
        Ok(n) => n,
        Err(e) if xattr_sys::is_unsupported(&e) => return out,
        Err(e) => {
            // nothing known about them: as if all were lost
            out.lost.push("?".into());
            out.acl_lost = true;
            out.err.get_or_insert(e);
            return out;
        }
    };
    for name in names {
        let res = xattr_sys::get(from, &name).and_then(|v| xattr_sys::set(to, &name, &v));
        match res {
            Ok(()) => {}
            Err(e) if xattr_sys::is_missing(&e) => {}
            Err(e) => {
                let n = name.as_bytes();
                if matters_locally(mac, n) {
                    out.lost.push(String::from_utf8_lossy(n).into_owned());
                }
                if is_acl_xattr(n) {
                    out.acl_lost = true;
                }
                if !xattr_sys::is_unsupported(&e) {
                    out.err.get_or_insert(e);
                }
            }
        }
    }
    out
}

/// Whether listing the attributes of `path` (not followed) is refused with
/// `EPERM`, as for a `._` file on a drive without them.
#[cfg(target_os = "macos")]
pub fn xattrs_refused(path: &Path) -> bool {
    use xattr_sys::{On, cpath};
    cpath(path).is_ok_and(|p| {
        xattr_sys::names(On::Path(&p)).is_err_and(|e| e.raw_os_error() == Some(libc::EPERM))
    })
}

/// [`copy_xattrs_on`] between two open files.
pub fn copy_xattrs_fd(from: &fs::File, to: &fs::File) -> MetaCopy {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        use std::os::unix::io::AsRawFd;
        use xattr_sys::On;
        copy_xattrs_on(On::Fd(from.as_raw_fd()), On::Fd(to.as_raw_fd()))
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = (from, to);
        MetaCopy::default()
    }
}

/// [`copy_xattrs_on`] between two paths (final symlinks not followed).
pub fn copy_xattrs_path(from: &Path, to: &Path) -> MetaCopy {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        use xattr_sys::{On, cpath};
        match (cpath(from), cpath(to)) {
            (Ok(f), Ok(t)) => copy_xattrs_on(On::Path(&f), On::Path(&t)),
            (Err(e), _) | (_, Err(e)) => MetaCopy {
                lost: vec!["?".into()],
                acl_lost: true,
                err: Some(e),
            },
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = (from, to);
        MetaCopy::default()
    }
}

/// Set one extended attribute on `path` (not followed).
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn xattr_set_path(path: &Path, name: &str, value: &[u8]) -> io::Result<()> {
    let p = xattr_sys::cpath(path)?;
    let n = std::ffi::CString::new(name)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in name"))?;
    xattr_sys::set(xattr_sys::On::Path(&p), &n, value)
}

/// One extended attribute of `path` (not followed); `None` when absent.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn xattr_get_path(path: &Path, name: &str) -> io::Result<Option<Vec<u8>>> {
    let p = xattr_sys::cpath(path)?;
    let n = std::ffi::CString::new(name)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in name"))?;
    match xattr_sys::get(xattr_sys::On::Path(&p), &n) {
        Ok(v) => Ok(Some(v)),
        Err(e) if xattr_sys::is_missing(&e) => Ok(None),
        Err(e) => Err(e),
    }
}

// ---- copy sources opened relative to their folder (HDIR-63) ----
//
// A folder being copied is opened once, without following links, and every
// entry inside it is reached through that handle (`*at` calls). Swapping the
// folder, or any folder above it, for a symlink while the copy runs can then
// never redirect the copy elsewhere. On Windows the copy stays path based.

/// What a copy source entry is, as seen without following it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SrcKind {
    Dir,
    File,
    Symlink,
    Other,
}

/// An open source folder (unix).
#[cfg(unix)]
#[derive(Debug)]
pub struct DirFd(std::os::fd::OwnedFd);

/// Never constructed off unix (it has no values): copies there are path
/// based.
#[cfg(not(unix))]
#[derive(Debug)]
pub enum DirFd {}

#[cfg(not(unix))]
impl DirFd {
    pub fn metadata(&self) -> io::Result<fs::Metadata> {
        match *self {}
    }
    pub fn entries_until(&self, _stop: &dyn Fn() -> bool) -> io::Result<Option<Vec<OsString>>> {
        match *self {}
    }
    pub fn copy_xattrs_to(&self, _to: &Path) -> MetaCopy {
        match *self {}
    }
}

#[cfg(unix)]
fn name_cstr(name: &OsStr) -> io::Result<std::ffi::CString> {
    use std::os::unix::ffi::OsStrExt;
    std::ffi::CString::new(name.as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in name"))
}

/// The entry `name` of `path` (its last component) as seen from `parent`,
/// or `path` itself without a parent.
#[cfg(unix)]
fn last_name(path: &Path) -> io::Result<&OsStr> {
    path.file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no file name"))
}

#[cfg(unix)]
impl DirFd {
    fn open_raw(dirfd: Option<&DirFd>, path: &std::ffi::CStr) -> io::Result<Option<DirFd>> {
        use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
        let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
        let at = dirfd.map_or(libc::AT_FDCWD, |d| d.0.as_raw_fd());
        // SAFETY: valid C string; the fd is owned on success.
        let fd = unsafe { libc::openat(at, path.as_ptr(), flags) };
        if fd < 0 {
            let e = io::Error::last_os_error();
            return match e.raw_os_error() {
                Some(libc::ELOOP) | Some(libc::ENOTDIR) => Ok(None),
                _ => Err(e),
            };
        }
        // SAFETY: a fresh descriptor we own.
        Ok(Some(DirFd(unsafe { OwnedFd::from_raw_fd(fd) })))
    }

    /// Metadata of the opened folder itself.
    pub fn metadata(&self) -> io::Result<fs::Metadata> {
        let f = fs::File::from(self.0.try_clone()?);
        f.metadata()
    }

    /// Names in the folder, without `.` and `..`; `None` once `stop`
    /// (asked every [`LIST_POLL`] names) says so.
    pub fn entries_until(&self, stop: &dyn Fn() -> bool) -> io::Result<Option<Vec<OsString>>> {
        use std::os::fd::IntoRawFd;
        use std::os::unix::ffi::OsStrExt;
        let dup = self.0.try_clone()?.into_raw_fd();
        // SAFETY: `dup` is ours; fdopendir takes it over (closedir closes it).
        let dir = unsafe { libc::fdopendir(dup) };
        if dir.is_null() {
            let e = io::Error::last_os_error();
            // SAFETY: still ours when fdopendir failed.
            unsafe { libc::close(dup) };
            return Err(e);
        }
        // SAFETY: rewind so a reused description starts at the beginning.
        unsafe { libc::rewinddir(dir) };
        let mut out = Vec::new();
        let mut stopped = false;
        let res = loop {
            if out.len() % LIST_POLL == 0 && stop() {
                stopped = true;
                break Ok(());
            }
            // SAFETY: errno is reset to tell the end from an error.
            unsafe { *errno_ptr() = 0 };
            let ent = unsafe { libc::readdir(dir) };
            if ent.is_null() {
                let err = unsafe { *errno_ptr() };
                break if err == 0 {
                    Ok(())
                } else {
                    Err(io::Error::from_raw_os_error(err))
                };
            }
            // SAFETY: d_name is NUL-terminated inside the entry.
            let name = unsafe { std::ffi::CStr::from_ptr((*ent).d_name.as_ptr()) };
            let b = name.to_bytes();
            if b != b"." && b != b".." {
                out.push(OsStr::from_bytes(b).to_os_string());
            }
        };
        // SAFETY: opened above.
        unsafe { libc::closedir(dir) };
        res.map(|()| (!stopped).then_some(out))
    }

    /// Copy this folder's extended attributes onto `to` (not followed).
    pub fn copy_xattrs_to(&self, to: &Path) -> MetaCopy {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            use std::os::fd::AsRawFd;
            use xattr_sys::{On, cpath};
            match cpath(to) {
                Ok(t) => copy_xattrs_on(On::Fd(self.0.as_raw_fd()), On::Path(&t)),
                Err(e) => MetaCopy {
                    lost: vec!["?".into()],
                    acl_lost: true,
                    err: Some(e),
                },
            }
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            let _ = to;
            MetaCopy::default()
        }
    }
}

#[cfg(target_os = "linux")]
unsafe fn errno_ptr() -> *mut i32 {
    // SAFETY: always valid for the calling thread.
    unsafe { libc::__errno_location() }
}

#[cfg(any(target_os = "macos", target_os = "ios", target_os = "freebsd"))]
unsafe fn errno_ptr() -> *mut i32 {
    // SAFETY: always valid for the calling thread.
    unsafe { libc::__error() }
}

#[cfg(all(
    unix,
    not(any(
        target_os = "linux",
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd"
    ))
))]
unsafe fn errno_ptr() -> *mut i32 {
    // SAFETY: always valid for the calling thread.
    unsafe { libc::__errno() }
}

/// Kind, device and inode of `path`, reached through `parent` when given
/// (then only the last component of `path` is used). Never follows a link.
pub fn src_kind(parent: Option<&DirFd>, path: &Path) -> io::Result<(SrcKind, u64, u64)> {
    #[cfg(unix)]
    {
        let st = match parent {
            Some(dir) => {
                use std::os::fd::AsRawFd;
                let name = name_cstr(last_name(path)?)?;
                let mut st = std::mem::MaybeUninit::<libc::stat>::uninit();
                // SAFETY: valid fd and name; `st` is written on success.
                let r = unsafe {
                    libc::fstatat(
                        dir.0.as_raw_fd(),
                        name.as_ptr(),
                        st.as_mut_ptr(),
                        libc::AT_SYMLINK_NOFOLLOW,
                    )
                };
                if r != 0 {
                    return Err(io::Error::last_os_error());
                }
                // SAFETY: initialised by the successful call.
                let st = unsafe { st.assume_init() };
                let kind = match st.st_mode & libc::S_IFMT {
                    libc::S_IFDIR => SrcKind::Dir,
                    libc::S_IFREG => SrcKind::File,
                    libc::S_IFLNK => SrcKind::Symlink,
                    _ => SrcKind::Other,
                };
                #[allow(clippy::unnecessary_cast)]
                return Ok((kind, st.st_dev as u64, st.st_ino as u64));
            }
            None => fs::symlink_metadata(path)?,
        };
        use std::os::unix::fs::MetadataExt;
        Ok((kind_of(&st.file_type()), st.dev(), st.ino()))
    }
    #[cfg(not(unix))]
    {
        let _ = parent;
        let m = fs::symlink_metadata(path)?;
        Ok((kind_of(&m.file_type()), 0, 0))
    }
}

fn kind_of(ft: &fs::FileType) -> SrcKind {
    if ft.is_symlink() {
        SrcKind::Symlink
    } else if ft.is_dir() {
        SrcKind::Dir
    } else if ft.is_file() {
        SrcKind::File
    } else {
        SrcKind::Other
    }
}

/// Names read between two Esc checks while listing a folder.
pub const LIST_POLL: usize = 256;

/// Add the paths in the folder `dir` to `todo`, asking `stop` every
/// [`LIST_POLL`] names so Esc works in a huge folder; `false` when it said
/// stop. What was read before an error is added too.
pub fn push_children(
    dir: &Path,
    todo: &mut Vec<std::path::PathBuf>,
    stop: &dyn Fn() -> bool,
) -> io::Result<bool> {
    for (i, e) in fs::read_dir(dir)?.enumerate() {
        if i % LIST_POLL == 0 && stop() {
            return Ok(false);
        }
        todo.push(e?.path());
    }
    Ok(true)
}

#[cfg(test)]
#[test]
fn a_huge_folder_stops_being_listed_on_esc() {
    let t = tempfile::tempdir().unwrap();
    for i in 0..LIST_POLL * 2 {
        fs::write(t.path().join(i.to_string()), "").unwrap();
    }
    let asked = std::cell::Cell::new(0);
    let mut got = Vec::new();
    let stop = |at: usize| {
        asked.set(asked.get() + 1);
        asked.get() == at
    };
    assert!(!push_children(t.path(), &mut got, &|| stop(2)).unwrap());
    assert_eq!(got.len(), LIST_POLL, "stopped halfway");
    got.clear();
    assert!(push_children(t.path(), &mut got, &|| false).unwrap());
    assert_eq!(got.len(), LIST_POLL * 2);
    assert!(push_children(&t.path().join("gone"), &mut got, &|| false).is_err());
}

/// Open a source folder without following links (`None`: no longer a real
/// folder). Off unix there is nothing to open: `None` always.
pub fn open_src_dir(parent: Option<&DirFd>, path: &Path) -> io::Result<Option<DirFd>> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let c = match parent {
            Some(_) => name_cstr(last_name(path)?)?,
            None => std::ffi::CString::new(path.as_os_str().as_bytes())
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in path"))?,
        };
        DirFd::open_raw(parent, &c)
    }
    #[cfg(not(unix))]
    {
        let _ = (parent, path);
        Ok(None)
    }
}

/// [`open_source`] reached through `parent` when given.
pub fn open_src_file(parent: Option<&DirFd>, path: &Path) -> io::Result<Option<fs::File>> {
    #[cfg(unix)]
    if let Some(dir) = parent {
        use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
        let name = name_cstr(last_name(path)?)?;
        let flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC;
        // SAFETY: valid fd and name; the result is owned on success.
        let fd = unsafe { libc::openat(dir.0.as_raw_fd(), name.as_ptr(), flags) };
        if fd < 0 {
            let e = io::Error::last_os_error();
            return if e.raw_os_error() == Some(libc::ELOOP) {
                Ok(None)
            } else {
                Err(e)
            };
        }
        // SAFETY: a fresh descriptor we own.
        return Ok(Some(fs::File::from(unsafe { OwnedFd::from_raw_fd(fd) })));
    }
    let _ = parent;
    open_source(path)
}

/// The target of the symlink `path`, reached through `parent` when given.
pub fn read_src_link(parent: Option<&DirFd>, path: &Path) -> io::Result<std::path::PathBuf> {
    #[cfg(unix)]
    if let Some(dir) = parent {
        use std::os::fd::AsRawFd;
        use std::os::unix::ffi::OsStrExt;
        let name = name_cstr(last_name(path)?)?;
        let mut buf = vec![0u8; 4096];
        loop {
            // SAFETY: the buffer is valid for its length.
            let n = unsafe {
                libc::readlinkat(
                    dir.0.as_raw_fd(),
                    name.as_ptr(),
                    buf.as_mut_ptr().cast(),
                    buf.len(),
                )
            };
            if n < 0 {
                return Err(io::Error::last_os_error());
            }
            let n = n as usize;
            if n < buf.len() {
                buf.truncate(n);
                return Ok(OsStr::from_bytes(&buf).into());
            }
            buf.resize(buf.len() * 2, 0);
        }
    }
    let _ = parent;
    fs::read_link(path)
}

#[cfg(all(test, unix))]
mod src_at_tests {
    use super::*;
    use std::os::unix::ffi::OsStrExt;

    #[test]
    fn a_source_folder_is_read_through_its_handle() {
        let t = tempfile::tempdir().unwrap();
        let d = t.path().join("d");
        fs::create_dir(&d).unwrap();
        // APFS refuses names that are not UTF-8; Linux takes any bytes
        let odd = OsStr::from_bytes(if cfg!(target_os = "linux") {
            b"x\n\xff y"
        } else {
            "x\n 한 y".as_bytes()
        });
        fs::write(d.join(odd), "data").unwrap();
        fs::create_dir(d.join("sub")).unwrap();
        std::os::unix::fs::symlink("../elsewhere", d.join("ln")).unwrap();
        let dir = open_src_dir(None, &d).unwrap().expect("a real folder");
        let mut names = dir.entries_until(&|| false).unwrap().unwrap();
        names.sort();
        let mut want = vec![
            OsString::from("ln"),
            OsString::from("sub"),
            odd.to_os_string(),
        ];
        want.sort();
        assert_eq!(names, want);
        assert_eq!(
            dir.entries_until(&|| false).unwrap().unwrap().len(),
            3,
            "readable again"
        );
        let kind = |n: &OsStr| src_kind(Some(&dir), &d.join(n)).unwrap().0;
        assert_eq!(kind(odd), SrcKind::File);
        assert_eq!(kind(OsStr::new("sub")), SrcKind::Dir);
        assert_eq!(kind(OsStr::new("ln")), SrcKind::Symlink);
        assert_eq!(
            read_src_link(Some(&dir), &d.join("ln")).unwrap(),
            std::path::PathBuf::from("../elsewhere")
        );
        let mut f = open_src_file(Some(&dir), &d.join(odd)).unwrap().unwrap();
        let mut s = String::new();
        std::io::Read::read_to_string(&mut f, &mut s).unwrap();
        assert_eq!(s, "data");
        // links are never opened as files or folders
        assert!(open_src_file(Some(&dir), &d.join("ln")).unwrap().is_none());
        assert!(open_src_dir(Some(&dir), &d.join("ln")).unwrap().is_none());
        assert!(open_src_dir(Some(&dir), &d.join("sub")).unwrap().is_some());
        // the handle keeps pointing at the folder after it was renamed away
        fs::rename(&d, t.path().join("moved")).unwrap();
        std::os::unix::fs::symlink(t.path(), &d).unwrap();
        assert_eq!(dir.entries_until(&|| false).unwrap().unwrap().len(), 3);
        assert_eq!(kind(odd), SrcKind::File);
        assert!(open_src_dir(None, &d).unwrap().is_none(), "a link: refused");
    }
}

/// Roots of the drives set in a `GetLogicalDrives` bit mask (bit 0 = `A:`).
pub fn drive_roots_from_mask(mask: u32) -> Vec<std::path::PathBuf> {
    (0..26u8)
        .filter(|i| mask & (1 << i) != 0)
        .map(|i| std::path::PathBuf::from(format!("{}:\\", (b'A' + i) as char)))
        .collect()
}

/// The drives present on this machine (`C:\\`, `D:\\`, ...); none off Windows.
pub fn drive_roots() -> Vec<std::path::PathBuf> {
    #[cfg(windows)]
    {
        // SAFETY: no arguments, no preconditions.
        let mask = unsafe { windows_sys::Win32::Storage::FileSystem::GetLogicalDrives() };
        drive_roots_from_mask(mask)
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

/// Is there surely no folder at `path`: nothing, or a file, there or on the
/// way? (A link to a folder is one.) Blocking.
pub fn no_folder(path: &Path) -> bool {
    use std::io::ErrorKind::{NotADirectory, NotFound};
    match std::fs::metadata(path) {
        Ok(meta) => !meta.is_dir(),
        Err(e) => matches!(e.kind(), NotFound | NotADirectory),
    }
}

#[cfg(test)]
mod drive_tests {
    use super::drive_roots_from_mask;
    use std::path::PathBuf;

    #[test]
    fn mask_bits_are_drive_letters() {
        assert_eq!(
            drive_roots_from_mask(0b1100),
            vec![PathBuf::from("C:\\"), PathBuf::from("D:\\")]
        );
        assert!(drive_roots_from_mask(0).is_empty());
        assert_eq!(drive_roots_from_mask(1 << 25), vec![PathBuf::from("Z:\\")]);
    }
}

/// Bytes of a *remote* (POSIX) path. Remote paths live in `PathBuf`s, and on
/// Windows `join` adds `\\`: it is turned back into `/` here. (A remote name
/// that itself holds a backslash cannot be reached from Windows; listings
/// there leave such names out.)
pub fn remote_bytes(p: &OsStr) -> Cow<'_, [u8]> {
    to_slashes(os_bytes(p), cfg!(windows))
}

fn to_slashes(b: Cow<'_, [u8]>, windows: bool) -> Cow<'_, [u8]> {
    if windows && b.contains(&b'\\') {
        Cow::Owned(
            b.iter()
                .map(|&c| if c == b'\\' { b'/' } else { c })
                .collect(),
        )
    } else {
        b
    }
}

#[cfg(test)]
mod remote_bytes_tests {
    use super::*;

    #[test]
    fn windows_joins_become_slashes_only_on_windows() {
        let b = |s: &str, w: bool| to_slashes(Cow::Borrowed(s.as_bytes()), w).into_owned();
        assert_eq!(b("/home/u\\sub\\x", true), b"/home/u/sub/x");
        assert_eq!(b("/home/u\\sub", false), b"/home/u\\sub");
        assert_eq!(b("/plain", true), b"/plain");
    }
}

/// Whether a remote `name` stays exactly one plain component when joined
/// onto a path here (on Windows `a\\b` splits and `C:x` is a drive prefix).
pub fn plain_remote_name(name: &OsStr) -> bool {
    let mut c = Path::new(name).components();
    matches!(
        (c.next(), c.next()),
        (Some(std::path::Component::Normal(n)), None) if n == name
    )
}

/// Whether a listed remote name can be acted on here: a plain component
/// ([`plain_remote_name`]) and, on Windows, not one whose bytes were not
/// UTF-8 (they show up as U+FFFD, which names a different file).
pub fn usable_remote_name(name: &OsStr) -> bool {
    plain_remote_name(name) && !(cfg!(windows) && name.to_string_lossy().contains('\u{FFFD}'))
}

#[cfg(test)]
mod plain_name_tests {
    use super::*;

    #[test]
    fn only_single_plain_components_pass() {
        for ok in ["a", "a b", "한글", ".hidden"] {
            assert!(plain_remote_name(OsStr::new(ok)), "{ok}");
        }
        for bad in ["a/b", "..", "."] {
            assert!(!plain_remote_name(OsStr::new(bad)), "{bad}");
        }
        if cfg!(windows) {
            for bad in ["a\\b", "C:foo", "C:"] {
                assert!(!plain_remote_name(OsStr::new(bad)), "{bad}");
            }
        }
    }
    #[test]
    fn a_name_that_was_not_utf8_is_not_usable_on_windows() {
        // Windows turns bytes that are not UTF-8 into U+FFFD: that name
        // would point at a different remote file.
        let lossy = os_from_bytes(b"a\xffb".to_vec());
        assert_eq!(usable_remote_name(&lossy), !cfg!(windows));
        assert!(usable_remote_name(OsStr::new("a b")));
        assert!(!usable_remote_name(OsStr::new("a/b")));
    }
}

/// Windows: give `dst` the access rules (DACL) of `src`. A source whose
/// rules do not inherit from its folder (protected) keeps exactly those;
/// otherwise its own explicit rules are kept and the rest is inherited from
/// the new folder, as a fresh file there would. Elsewhere: nothing.
pub fn copy_dacl(src: &Path, dst: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        #[cfg(test)]
        if writes_refused() {
            return Err(io::Error::from(io::ErrorKind::Unsupported));
        }
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Foundation::{ERROR_SUCCESS, LocalFree};
        use windows_sys::Win32::Security::Authorization::{
            GetNamedSecurityInfoW, SE_FILE_OBJECT, SetNamedSecurityInfoW,
        };
        use windows_sys::Win32::Security::{
            ACL, DACL_SECURITY_INFORMATION, GetSecurityDescriptorControl,
            PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, SE_DACL_PROTECTED,
            UNPROTECTED_DACL_SECURITY_INFORMATION,
        };
        // past MAX_PATH only in the verbatim form (a deep tree)
        let wide =
            |p: &Path| -> Vec<u16> { long_path(p).as_os_str().encode_wide().chain([0]).collect() };
        let (s, d) = (wide(src), wide(dst));
        let mut dacl: *mut ACL = std::ptr::null_mut();
        let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        // SAFETY: valid NUL-terminated wide strings and out pointers; the
        // descriptor is freed with LocalFree below.
        let r = unsafe {
            GetNamedSecurityInfoW(
                s.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut dacl,
                std::ptr::null_mut(),
                &mut sd,
            )
        };
        if r != ERROR_SUCCESS {
            return Err(io::Error::from_raw_os_error(r as i32));
        }
        let mut control: u16 = 0;
        let mut rev: u32 = 0;
        // SAFETY: `sd` came from the call above.
        let protected = unsafe { GetSecurityDescriptorControl(sd, &mut control, &mut rev) } != 0
            && control & SE_DACL_PROTECTED != 0;
        let info = DACL_SECURITY_INFORMATION
            | if protected {
                PROTECTED_DACL_SECURITY_INFORMATION
            } else {
                UNPROTECTED_DACL_SECURITY_INFORMATION
            };
        // SAFETY: `dacl` points into `sd`, still alive.
        let r = unsafe {
            SetNamedSecurityInfoW(
                d.as_ptr(),
                SE_FILE_OBJECT,
                info,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                dacl,
                std::ptr::null_mut(),
            )
        };
        // SAFETY: allocated by GetNamedSecurityInfoW.
        unsafe { LocalFree(sd as _) };
        if r != ERROR_SUCCESS {
            return Err(io::Error::from_raw_os_error(r as i32));
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = (src, dst);
        Ok(())
    }
}

// ------------------------------------------------- private items (Windows)

#[cfg(all(test, windows))]
pub use private_win::test_lets_everyone_in;
/// Access rules that shut other users out of what a server kept private.
#[cfg(windows)]
pub use private_win::{
    ItemId, PrivateDir, Shared, close_folder_of, emptied_rules, has_own_rules, inherit_from_folder,
    is_emptied_rules, make_private, own_sids,
};

/// Whether Windows' tar.exe gets `arg` as it is. It reads its arguments in
/// the system's code page; a character missing there becomes `?`, a wildcard
/// to tar, or one that looks like it: both can name another file.
#[cfg(windows)]
pub fn tar_reads(arg: &OsStr) -> bool {
    // SAFETY: no arguments.
    in_code_page(arg, unsafe { windows_sys::Win32::Globalization::GetACP() })
}

/// Whether the code page has every character of `arg`.
#[cfg(windows)]
fn in_code_page(arg: &OsStr, page: u32) -> bool {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Globalization::{WC_NO_BEST_FIT_CHARS, WideCharToMultiByte};
    const UTF8: u32 = 65001;
    if arg.as_encoded_bytes().is_ascii() {
        return true;
    }
    // it has every character, and takes none of the options below
    if page == UTF8 {
        return arg.to_str().is_some();
    }
    let wide: Vec<u16> = arg.encode_wide().collect();
    let Ok(len) = i32::try_from(wide.len()) else {
        return false;
    };
    let mut lost = 0;
    // SAFETY: `wide` has `len` units; only the length is asked for.
    let n = unsafe {
        WideCharToMultiByte(
            page,
            WC_NO_BEST_FIT_CHARS,
            wide.as_ptr(),
            len,
            std::ptr::null_mut(),
            0,
            std::ptr::null(),
            &mut lost,
        )
    };
    n > 0 && lost == 0
}

#[cfg(all(test, windows))]
#[test]
fn a_code_page_has_only_its_own_characters() {
    for (page, name, has) in [
        (1252, "a b.txt", true),
        (1252, "é€.txt", true),
        (1252, "ő", false), // looks like `o`
        (1252, "한글", false),
        (1252, "＂", false), // looks like `"`
        (949, "한글 똠방.txt", true),
        (949, "é", false),
        (949, "ไทย", false),
        (65001, "한글é", true),
    ] {
        assert_eq!(in_code_page(OsStr::new(name), page), has, "{page} {name}");
    }
}

#[cfg(not(windows))]
pub fn tar_reads(_: &OsStr) -> bool {
    true
}

#[cfg(windows)]
mod private_win {
    use super::{long_path, verbatim_form};
    use std::fs;
    use std::io;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use std::os::windows::io::{AsRawHandle, FromRawHandle};
    use std::path::{Path, PathBuf};
    use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
    use windows_sys::Wdk::Storage::FileSystem::{
        FILE_CREATE, FILE_DIRECTORY_FILE, FILE_OPEN_FOR_BACKUP_INTENT,
        FILE_SYNCHRONOUS_IO_NONALERT, NtCreateFile,
    };
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS, HANDLE, LocalFree,
        OBJ_CASE_INSENSITIVE, RtlNtStatusToDosError, UNICODE_STRING,
    };
    use windows_sys::Win32::Security::Authorization::{
        ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
        GetSecurityInfo, SDDL_REVISION_1, SE_FILE_OBJECT, SetSecurityInfo,
    };
    use windows_sys::Win32::Security::{
        ACE_HEADER, ACL, ACL_REVISION, CONTAINER_INHERIT_ACE, DACL_SECURITY_INFORMATION, GetAce,
        GetKernelObjectSecurity, GetSecurityDescriptorControl, GetSecurityDescriptorDacl,
        GetTokenInformation, INHERIT_ONLY_ACE, InitializeAcl, NO_PROPAGATE_INHERIT_ACE,
        OBJECT_INHERIT_ACE, PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR,
        SE_DACL_PROTECTED, TOKEN_QUERY, TOKEN_USER, TokenUser,
        UNPROTECTED_DACL_SECURITY_INFORMATION,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_ADD_FILE, FILE_ADD_SUBDIRECTORY, FILE_ATTRIBUTE_NORMAL,
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ,
        FILE_SHARE_WRITE, GetDriveTypeW, GetFileInformationByHandle, GetVolumeInformationByHandleW,
        READ_CONTROL, SYNCHRONIZE, WRITE_DAC,
    };
    use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;
    use windows_sys::Win32::System::SystemServices::{
        ACCESS_ALLOWED_ACE_TYPE, FILE_PERSISTENT_ACLS,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    use windows_sys::Win32::System::WindowsProgramming::DRIVE_REMOTE;

    /// A security descriptor the system allocated.
    struct Sd(PSECURITY_DESCRIPTOR);

    impl Drop for Sd {
        fn drop(&mut self) {
            // SAFETY: allocated by the call that filled it in.
            unsafe { LocalFree(self.0.cast()) };
        }
    }

    fn win_err(code: u32) -> io::Result<()> {
        if code == ERROR_SUCCESS {
            Ok(())
        } else {
            Err(io::Error::from_raw_os_error(code as i32))
        }
    }

    /// The SID of the user this process runs as, as text.
    fn user_sid() -> io::Result<String> {
        let mut token: HANDLE = std::ptr::null_mut();
        // SAFETY: a valid out pointer; the token is closed below.
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
            return Err(io::Error::last_os_error());
        }
        // u64s: TOKEN_USER holds a pointer and must be aligned for one; a
        // SID has at most 68 bytes
        let mut buf = [0u64; 32];
        let mut len = 0u32;
        // SAFETY: `buf` is writable for the size given.
        let ok = unsafe {
            GetTokenInformation(
                token,
                TokenUser,
                buf.as_mut_ptr().cast(),
                std::mem::size_of_val(&buf) as u32,
                &mut len,
            )
        };
        let e = io::Error::last_os_error();
        // SAFETY: opened above.
        unsafe { CloseHandle(token) };
        if ok == 0 {
            return Err(e);
        }
        // SAFETY: filled in as a TOKEN_USER, whose SID points into `buf`.
        unsafe { sid_text(buf.as_ptr().cast::<TOKEN_USER>().read().User.Sid) }
    }

    /// The SID at `sid` as text (`S-1-5-…`).
    ///
    /// # Safety
    /// `sid` points to a valid SID.
    unsafe fn sid_text(sid: *mut core::ffi::c_void) -> io::Result<String> {
        let mut text: *mut u16 = std::ptr::null_mut();
        // SAFETY: a valid SID, as the caller promises; an out pointer.
        if unsafe { ConvertSidToStringSidW(sid, &mut text) } == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: a NUL-terminated string from the call above, freed here.
        unsafe {
            let n = (0..).take_while(|&i| *text.add(i) != 0).count();
            let s = String::from_utf16_lossy(std::slice::from_raw_parts(text, n));
            LocalFree(text.cast());
            Ok(s)
        }
    }

    /// This user's SID as text, looked up once.
    fn me() -> io::Result<&'static str> {
        static USER: std::sync::OnceLock<Result<String, String>> = std::sync::OnceLock::new();
        USER.get_or_init(|| user_sid().map_err(|e| e.to_string()))
            .as_deref()
            .map_err(|e| io::Error::other(e.to_string()))
    }

    /// The SID of the item's owner as text; `None` when it cannot be told.
    fn owner_of(f: &fs::File) -> Option<String> {
        use windows_sys::Win32::Security::OWNER_SECURITY_INFORMATION;
        let mut owner: *mut core::ffi::c_void = std::ptr::null_mut();
        let mut osd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        // SAFETY: a live handle and valid out pointers; `owner` points into
        // `osd`, freed when `_osd` drops.
        unsafe {
            let ok = GetSecurityInfo(
                f.as_raw_handle(),
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION,
                &mut owner,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut osd,
            );
            let _osd = Sd(osd);
            if ok == ERROR_SUCCESS && !owner.is_null() {
                sid_text(owner).ok()
            } else {
                None
            }
        }
    }

    /// The SIDs that own what this program makes, `made` being such an item:
    /// this user, or Administrators for a program run as one.
    pub fn own_sids(made: &Path) -> io::Result<Vec<String>> {
        let f = open_item(made, FILE_READ_ATTRIBUTES | READ_CONTROL)?;
        Ok(owner_of(&f).into_iter().chain([me()?.into()]).collect())
    }

    /// [`make_private`] of the folder at `path` if one of `owners` has it and
    /// it was not cut off from its folder yet; whether it was done. Asked and
    /// changed through one handle, so that nothing can take its place between.
    pub fn close_folder_of(path: &Path, owners: &[String]) -> io::Result<bool> {
        let f = open_for_dacl(path)?;
        let m = f.metadata()?;
        let ours = owner_of(&f).is_some_and(|o| owners.contains(&o));
        if !m.is_dir() || !ours || is_protected(&f)? {
            return Ok(false);
        }
        make_private_open(&f).map(|()| true)
    }

    /// Whether the rules of `f` let in someone besides this user, the item's
    /// owner, SYSTEM and Administrators (who could take it anyway): into the
    /// item, and for a folder (`dir`) also into what is in it.
    fn lets_others_in(f: &fs::File, dir: bool) -> io::Result<bool> {
        use windows_sys::Win32::Security::ACCESS_ALLOWED_ACE;
        let me = me()?;
        let (_sd, acl) = dacl_of(f)?;
        if acl.is_null() {
            return Ok(true);
        }
        let owner = owner_of(f);
        // SAFETY: as in `lets_someone_in`; an allowed entry is an
        // ACCESS_ALLOWED_ACE whose SID starts at SidStart.
        unsafe {
            for i in 0..u32::from((*acl).AceCount) {
                let mut ace: *mut core::ffi::c_void = std::ptr::null_mut();
                if GetAce(acl, i, &mut ace) == 0 {
                    return Err(io::Error::last_os_error());
                }
                let h = &*ace.cast::<ACE_HEADER>();
                let flags = u32::from(h.AceFlags);
                // an inherit-only rule reaches only what is in a folder
                let reaches = flags & INHERIT_ONLY_ACE == 0
                    || (dir && flags & (OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE) != 0);
                if u32::from(h.AceType) != ACCESS_ALLOWED_ACE_TYPE || !reaches {
                    continue;
                }
                let a = ace.cast::<ACCESS_ALLOWED_ACE>();
                let who = sid_text((&raw mut (*a).SidStart).cast())?;
                if !(who == me
                    || owner.as_deref() == Some(who.as_str())
                    || matches!(
                        who.as_str(),
                        "S-1-5-18" | "S-1-5-32-544" | "S-1-3-0" | "S-1-3-4"
                    ))
                {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    /// Full access for this user, whoever owns the item (on a network share
    /// that may be another account), SYSTEM and Administrators (who could take it
    /// anyway); nobody else, nothing inherited.
    fn private_sd(dir: bool) -> io::Result<Sd> {
        let f = if dir { "OICI" } else { "" };
        let sddl = format!(
            "D:P(A;{f};FA;;;{})(A;{f};FA;;;OW)(A;{f};FA;;;SY)(A;{f};FA;;;BA)",
            me()?
        );
        let w: Vec<u16> = sddl.encode_utf16().chain([0]).collect();
        let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        // SAFETY: a NUL-terminated string and a valid out pointer.
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                w.as_ptr(),
                SDDL_REVISION_1,
                &mut sd,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Sd(sd))
    }

    /// `path` itself (a link is not followed), opened to read and change its
    /// access rules.
    ///
    /// Opened by its verbatim name only: Win32 would otherwise read `foo.`
    /// and `foo ` as `foo`, and `CON` as a device, and act on another item.
    /// A path with `.`/`..` is refused; one with no drive (`dir\x`) is taken
    /// from the current folder first, as Win32 would.
    fn open_for_dacl(path: &Path) -> io::Result<fs::File> {
        open_item(
            path,
            FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES | READ_CONTROL | WRITE_DAC,
        )
    }

    /// Whether the item at `path` (a link is not followed) has rules of its
    /// own, cut off from those of its folder: someone shut it off on
    /// purpose. Opened only to read them, so it works on items whose rules
    /// this user may not change.
    pub fn has_own_rules(path: &Path) -> io::Result<bool> {
        is_protected(&open_item(path, FILE_READ_ATTRIBUTES | READ_CONTROL)?)
    }

    /// `path` opened as [`open_for_dacl`] says, with the rights `access`.
    fn open_item(path: &Path, access: u32) -> io::Result<fs::File> {
        if path.as_os_str().is_empty() {
            return Err(io::Error::from(io::ErrorKind::InvalidInput));
        }
        let from_cwd;
        let path = if matches!(
            path.components().next(),
            Some(std::path::Component::Prefix(_))
        ) {
            path
        } else {
            from_cwd = std::env::current_dir()?.join(path);
            &from_cwd
        };
        // `foo:stream` would open `foo` itself (or its stream)
        let colon = |n: &std::ffi::OsStr| n.encode_wide().any(|c| c == u16::from(b':'));
        if path
            .components()
            .any(|c| matches!(c, std::path::Component::Normal(n) if colon(n)))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "a name with : is not an item",
            ));
        }
        let path = verbatim_form(path).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "an absolute path without . or .. is needed",
            )
        })?;
        fs::OpenOptions::new()
            .access_mode(access)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)
    }

    /// The item's access rules; the list points into the descriptor and may
    /// be null (no rules at all: everyone may do everything).
    fn dacl_of(f: &fs::File) -> io::Result<(Sd, *mut ACL)> {
        let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        let mut acl: *mut ACL = std::ptr::null_mut();
        // SAFETY: a live handle and valid out pointers.
        win_err(unsafe {
            GetSecurityInfo(
                f.as_raw_handle(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut acl,
                std::ptr::null_mut(),
                &mut sd,
            )
        })?;
        Ok((Sd(sd), acl))
    }

    /// Whether the item has rules of its own only (nothing inherited), as it is
    /// stored: `GetSecurityInfo` guesses that from the folder the item is in,
    /// so its answer changes with a rename.
    fn is_protected(f: &fs::File) -> io::Result<bool> {
        let mut len = 0u32;
        let mut buf: Vec<u64> = Vec::new();
        loop {
            let size = (buf.len() * 8) as u32;
            // SAFETY: a live handle; `buf` (aligned for a descriptor) is
            // writable for `size` bytes.
            let ok = unsafe {
                GetKernelObjectSecurity(
                    f.as_raw_handle(),
                    DACL_SECURITY_INFORMATION,
                    buf.as_mut_ptr().cast(),
                    size,
                    &mut len,
                )
            };
            if ok != 0 {
                break;
            }
            let e = io::Error::last_os_error();
            if e.raw_os_error() != Some(ERROR_INSUFFICIENT_BUFFER as i32) || len <= size {
                return Err(e);
            }
            buf = vec![0; (len as usize).div_ceil(8)];
        }
        let (mut control, mut rev) = (0u16, 0u32);
        // SAFETY: a descriptor from the call above.
        let ok = unsafe {
            GetSecurityDescriptorControl(buf.as_mut_ptr().cast(), &mut control, &mut rev)
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(control & SE_DACL_PROTECTED != 0)
    }

    /// Whether the rules let anyone in at all: into the item itself and, for a
    /// folder, into the files and the folders made in it.
    fn lets_someone_in(f: &fs::File, dir: bool) -> io::Result<bool> {
        let (_sd, acl) = dacl_of(f)?;
        if acl.is_null() {
            return Ok(true);
        }
        let (mut own, mut files, mut dirs) = (false, false, false);
        // SAFETY: `acl` is a valid list while `_sd` lives; GetAce checks the
        // index and every entry starts with an ACE_HEADER.
        unsafe {
            for i in 0..u32::from((*acl).AceCount) {
                let mut ace: *mut core::ffi::c_void = std::ptr::null_mut();
                if GetAce(acl, i, &mut ace) == 0 {
                    return Err(io::Error::last_os_error());
                }
                let h = &*ace.cast::<ACE_HEADER>();
                if u32::from(h.AceType) != ACCESS_ALLOWED_ACE_TYPE {
                    continue;
                }
                let has = |flag: u32| u32::from(h.AceFlags) & flag != 0;
                own |= !has(INHERIT_ONLY_ACE);
                if !has(NO_PROPAGATE_INHERIT_ACE) {
                    files |= has(OBJECT_INHERIT_ACE);
                    dirs |= has(CONTAINER_INHERIT_ACE);
                }
            }
        }
        Ok(own && (!dir || (files && dirs)))
    }

    /// Whether a rule of `path` itself (a link is not followed) allows Everyone
    /// something. Read here: what icacls prints depends on the system's
    /// language and code page.
    #[cfg(test)]
    pub fn test_lets_everyone_in(path: &Path) -> bool {
        use windows_sys::Win32::Security::{ACCESS_ALLOWED_ACE, IsWellKnownSid, WinWorldSid};
        let (_sd, acl) = dacl_of(&open_for_dacl(path).unwrap()).unwrap();
        assert!(!acl.is_null());
        // SAFETY: as in `lets_someone_in`; an allow entry ends with its SID.
        unsafe {
            (0..u32::from((*acl).AceCount)).any(|i| {
                let mut ace: *mut core::ffi::c_void = std::ptr::null_mut();
                assert_ne!(GetAce(acl, i, &mut ace), 0);
                let a = ace.cast::<ACCESS_ALLOWED_ACE>();
                u32::from((*a).Header.AceType) == ACCESS_ALLOWED_ACE_TYPE
                    && IsWellKnownSid((&raw mut (*a).SidStart).cast(), WinWorldSid) != 0
            })
        }
    }

    /// Which file or folder a path names, whatever it is called.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct ItemId {
        volume: u32,
        index: u64,
        protected: bool,
    }

    impl ItemId {
        fn of(f: &fs::File) -> io::Result<Self> {
            // SAFETY: plain data, filled in by the call; a live handle.
            let info = unsafe {
                let mut info: BY_HANDLE_FILE_INFORMATION = std::mem::zeroed();
                if GetFileInformationByHandle(f.as_raw_handle(), &mut info) == 0 {
                    return Err(io::Error::last_os_error());
                }
                info
            };
            Ok(Self {
                volume: info.dwVolumeSerialNumber,
                index: u64::from(info.nFileIndexHigh) << 32 | u64::from(info.nFileIndexLow),
                protected: is_protected(f)?,
            })
        }

        pub fn of_path(path: &Path) -> io::Result<Self> {
            Self::of(&open_for_dacl(path)?)
        }

        /// Whether it was made private ([`make_private`]).
        pub fn is_private(&self) -> bool {
            self.protected
        }
    }

    /// Whether the disk `f` is on keeps access rules (FAT and exFAT do not).
    fn keeps_rules(f: &fs::File) -> bool {
        rules_kept(f).unwrap_or(false)
    }

    /// The same; `None`: it does not say.
    fn rules_kept(f: &fs::File) -> Option<bool> {
        let mut flags = 0u32;
        // SAFETY: a live handle; the buffers not wanted are null.
        let ok = unsafe {
            GetVolumeInformationByHandleW(
                f.as_raw_handle(),
                std::ptr::null_mut(),
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut flags,
                std::ptr::null_mut(),
                0,
            )
        };
        (ok != 0).then_some(flags & FILE_PERSISTENT_ACLS != 0)
    }

    /// `acl` becomes the item's own rules; what inherits from it follows.
    fn set_dacl(f: &fs::File, info: u32, acl: *const ACL) -> io::Result<()> {
        // SAFETY: a live handle; `acl` is valid for the call.
        win_err(unsafe {
            SetSecurityInfo(
                f.as_raw_handle(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | info,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                acl,
                std::ptr::null_mut(),
            )
        })
    }

    /// What [`inherit_from_folder`] reports when the item's rules were
    /// emptied but could not be made private after all: nobody can open it
    /// now, which is not the same as rules that were merely not applied.
    #[derive(Debug)]
    struct EmptiedRules(io::Error);

    impl std::fmt::Display for EmptiedRules {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            let what = crate::i18n::t(
                "권한을 비운 뒤 다시 지정하지 못함",
                "the rules were emptied and not set again",
            );
            write!(f, "{what}: {}", self.0)
        }
    }

    impl std::error::Error for EmptiedRules {}

    pub fn emptied_rules(e: io::Error) -> io::Error {
        io::Error::other(EmptiedRules(e))
    }

    pub fn is_emptied_rules(e: &io::Error) -> bool {
        e.get_ref().is_some_and(|x| x.is::<EmptiedRules>())
    }

    /// Shut other users out of the file or folder at `path` ([`private_sd`])
    /// and what is in it. A link is refused.
    pub fn make_private(path: &Path) -> io::Result<()> {
        make_private_open(&open_for_dacl(path)?)
    }

    /// [`make_private`] of a file, but no error on a disk that says it keeps no
    /// rules.
    pub fn keep_to_owner(path: &Path) -> io::Result<()> {
        let f = open_for_dacl(path)?;
        make_private_open(&f).or_else(|e| match rules_kept(&f) {
            Some(false) => Ok(()),
            _ => Err(e),
        })
    }

    /// [`copy_dacl`](super::copy_dacl) for a save, from the file at `of` to the
    /// new one that takes its place. No file at `of`: nothing to do.
    ///
    /// When it fails the save has to, or a file closed to others would be
    /// open to them after it. Not on disks that keep no rules, and not on a
    /// file server (some let nobody change rules) unless the file was shut
    /// off from its folder on purpose.
    pub fn keep_rules(new: &Path, of: &Path) -> io::Result<()> {
        let Err(e) = super::copy_dacl(of, new) else {
            return Ok(());
        };
        // (`open_item` wants a path without `..`)
        let open = |p: &Path, access| open_item(&std::path::absolute(p)?, access);
        let keeps = open(new, FILE_READ_ATTRIBUTES).map_or(None, |f| rules_kept(&f));
        let cut_off = open(of, FILE_READ_ATTRIBUTES | READ_CONTROL).and_then(|f| is_protected(&f));
        if e.kind() == io::ErrorKind::NotFound
            || goes_without_rules(keeps, is_remote(new), cut_off.ok())
        {
            Ok(())
        } else {
            Err(e)
        }
    }

    /// Whether a save goes on without the old file's rules: on a disk that says
    /// it keeps none, and on a file server for a file that is known to follow
    /// its folder. `None`: that could not be read.
    fn goes_without_rules(keeps: Option<bool>, remote: bool, cut_off: Option<bool>) -> bool {
        keeps == Some(false) || (remote && cut_off == Some(false))
    }

    #[test]
    fn what_is_not_known_of_the_rules_stops_a_save() {
        for cut_off in [None, Some(true), Some(false)] {
            assert!(goes_without_rules(Some(false), true, cut_off));
            assert!(goes_without_rules(Some(false), false, cut_off));
            for keeps in [None, Some(true)] {
                assert!(!goes_without_rules(keeps, false, cut_off));
                let follows = cut_off == Some(false);
                assert_eq!(goes_without_rules(keeps, true, cut_off), follows);
            }
        }
    }

    /// [`make_private`] on an item already open for its rules. An item whose
    /// rules were just emptied cannot be opened again (its owner keeps only
    /// the right to read and change the rules), so this one acts on the
    /// handle it has.
    fn make_private_open(f: &fs::File) -> io::Result<()> {
        let m = f.metadata()?;
        if m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(io::Error::from(io::ErrorKind::InvalidInput));
        }
        set_private(f, m.is_dir())
    }

    /// The private rules ([`private_sd`]) on the item open as `f` itself; a
    /// link opened as itself gets them on the link, not on what it leads to.
    fn set_private(f: &fs::File, dir: bool) -> io::Result<()> {
        let sd = private_sd(dir)?;
        let (mut present, mut defaulted) = (0, 0);
        let mut acl: *mut ACL = std::ptr::null_mut();
        // SAFETY: a valid descriptor and out pointers; `acl` points into it.
        let ok = unsafe { GetSecurityDescriptorDacl(sd.0, &mut present, &mut acl, &mut defaulted) };
        // a null DACL would let everyone in
        if ok == 0 || present == 0 || acl.is_null() {
            return Err(io::Error::from(io::ErrorKind::InvalidData));
        }
        set_dacl(f, PROTECTED_DACL_SECURITY_INFORMATION, acl)
    }

    /// Give the item at `path` the rules of the folder it is in now instead of
    /// its own; what is in it follows, except for private items. `was`: what
    /// it must still be, so that nothing put in its place loses its rules. A
    /// folder that hands down nothing to go by would leave an item nobody can
    /// open: it is then this user's, as a new file there would be, and so is a
    /// folder whose files or subfolders would get nothing. A link likewise
    /// (itself, not what it leads to), or nobody could open or delete it.
    pub fn inherit_from_folder(path: &Path, was: ItemId) -> io::Result<Shared> {
        let f = open_for_dacl(path)?;
        if ItemId::of(&f)? != was {
            return Err(io::Error::from(io::ErrorKind::NotFound));
        }
        let m = f.metadata()?;
        // a symlink or junction; other reparse points (cloud files) are items
        let link = m.file_type().is_symlink();
        let mut acl = ACL::default();
        // SAFETY: an empty ACL is just this header.
        if unsafe { InitializeAcl(&mut acl, std::mem::size_of::<ACL>() as u32, ACL_REVISION) } == 0
        {
            return Err(io::Error::last_os_error());
        }
        set_dacl(&f, UNPROTECTED_DACL_SECURITY_INFORMATION, &acl)?;
        // a link has nothing in it to hand rules down to
        if lets_someone_in(&f, m.is_dir() && !link).unwrap_or(false) {
            return Ok(Shared::Followed);
        }
        // told only when others would have been let in by the folder
        let others = lets_others_in(&f, m.is_dir() && !link).unwrap_or(true);
        set_private(&f, m.is_dir()).map_err(emptied_rules)?;
        Ok(if others {
            Shared::Yours
        } else {
            Shared::Followed
        })
    }

    /// What [`inherit_from_folder`] did.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Shared {
        /// The item has the rules its folder hands down, or it is this
        /// user's only where the folder would have let nobody else in.
        Followed,
        /// The folder hands down too little to use the item, but would have
        /// let others into part of it: it is this user's only now.
        Yours,
    }

    /// Whether `path` is on another machine (a share or a mapped drive).
    pub(super) fn is_remote(path: &Path) -> bool {
        use std::path::{Component, Prefix};
        let Some(Component::Prefix(p)) = path.components().next() else {
            return false;
        };
        match p.kind() {
            Prefix::UNC(..) | Prefix::VerbatimUNC(..) => true,
            Prefix::Disk(d) | Prefix::VerbatimDisk(d) => {
                let root = [u16::from(d), u16::from(b':'), u16::from(b'\\'), 0];
                // SAFETY: a NUL-terminated string.
                unsafe { GetDriveTypeW(root.as_ptr()) == DRIVE_REMOTE }
            }
            _ => false,
        }
    }

    /// Remove the folder `path` if there is nothing in it: whoever may move
    /// folders there could have put another in its place.
    fn remove_empty(path: &Path) {
        let _ = fs::remove_dir(long_path(path));
    }

    /// Make the folder `name` in `within`, with the rules `sd` or else those it
    /// inherits, and hold it in its place (no FILE_SHARE_DELETE). In one step:
    /// between `CreateDirectoryW` and opening it, somebody who may do everything
    /// in `within` could move it away and put another there.
    fn create_held(within: &fs::File, name: &str, sd: Option<&Sd>) -> io::Result<fs::File> {
        let name: Vec<u16> = name.encode_utf16().collect();
        let bytes = u16::try_from(name.len() * 2).map_err(|_| io::ErrorKind::InvalidInput)?;
        let name = UNICODE_STRING {
            Length: bytes,
            MaximumLength: bytes,
            Buffer: name.as_ptr().cast_mut(),
        };
        // SAFETY: plain data; the fields that matter are set below.
        let mut object: OBJECT_ATTRIBUTES = unsafe { std::mem::zeroed() };
        object.Length = size_of::<OBJECT_ATTRIBUTES>() as u32;
        object.RootDirectory = within.as_raw_handle();
        object.ObjectName = &name;
        object.Attributes = OBJ_CASE_INSENSITIVE;
        if let Some(sd) = sd {
            object.SecurityDescriptor = sd.0.cast();
        }
        let mut handle = std::ptr::null_mut();
        // SAFETY: as above.
        let mut done: IO_STATUS_BLOCK = unsafe { std::mem::zeroed() };
        // SAFETY: every pointer is to a local that outlives the call, or null
        // where nothing is given; the name is only read; `within` is open.
        let status = unsafe {
            NtCreateFile(
                &mut handle,
                FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
                &object,
                &mut done,
                std::ptr::null(),
                FILE_ATTRIBUTE_NORMAL,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                FILE_CREATE,
                FILE_DIRECTORY_FILE | FILE_SYNCHRONOUS_IO_NONALERT | FILE_OPEN_FOR_BACKUP_INTENT,
                std::ptr::null(),
                0,
            )
        };
        if status < 0 {
            // SAFETY: no preconditions.
            let code = unsafe { RtlNtStatusToDosError(status) };
            return Err(io::Error::from_raw_os_error(code as i32));
        }
        // SAFETY: a fresh handle that nothing else owns.
        Ok(unsafe { fs::File::from_raw_handle(handle) })
    }

    #[cfg(test)]
    type Then = Box<dyn Fn(&Path)>;
    #[cfg(test)]
    thread_local! {
        /// What happens as soon as there is a new folder.
        pub(super) static JUST_MADE: std::cell::RefCell<Option<Then>> =
            const { std::cell::RefCell::new(None) };
        /// What happens when one that is to go is no longer held.
        pub(super) static LET_GO: std::cell::RefCell<Option<Then>> =
            const { std::cell::RefCell::new(None) };
    }

    /// A temporary folder closed to other users from the moment it exists. It
    /// cannot be renamed or replaced while this lives, nor the folders above.
    /// Removed on drop.
    #[derive(Debug)]
    pub struct PrivateDir {
        path: PathBuf,
        private: bool,
        hold: Option<fs::File>,
        id: Option<crate::permdel::FileId>,
    }

    impl PrivateDir {
        /// Some places cannot close a folder to others: disks without access
        /// rules (FAT), and file servers that do not know this machine's users or
        /// do not let them change rules. There, and only there, it is made with
        /// those of `parent` ([`is_private`](Self::is_private)).
        pub fn create_in(prefix: &str, parent: &Path) -> io::Result<Self> {
            let no_rules = || {
                fs::OpenOptions::new()
                    .access_mode(FILE_READ_ATTRIBUTES)
                    .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
                    .open(long_path(parent))
                    .is_ok_and(|f| !keeps_rules(&f))
            };
            Self::create_checked(prefix, parent, &Self::holds_rules, &|| {
                is_remote(parent) || no_rules()
            })
        }

        /// [`create_in`](Self::create_in) with its two checks given: whether
        /// a private folder holds its rules, and whether this place may have
        /// one that is not private instead.
        pub(crate) fn create_checked(
            prefix: &str,
            parent: &Path,
            holds: &dyn Fn(&Self) -> bool,
            may_share: &dyn Fn() -> bool,
        ) -> io::Result<Self> {
            let e = match Self::create(prefix, parent, true) {
                Ok(d) if holds(&d) => return Ok(d),
                Ok(d) => {
                    remove_empty(&d.keep());
                    io::Error::from(io::ErrorKind::PermissionDenied)
                }
                Err(e) => e,
            };
            if may_share() {
                Self::create(prefix, parent, false)
            } else {
                Err(e)
            }
        }

        /// Whether the rules asked for are there and can be changed again.
        pub(crate) fn holds_rules(&self) -> bool {
            open_for_dacl(&self.path)
                .is_ok_and(|f| keeps_rules(&f) && is_protected(&f).unwrap_or(false))
        }

        pub(crate) fn create(prefix: &str, parent: &Path, private: bool) -> io::Result<Self> {
            use std::hash::{BuildHasher, Hasher};
            let sd = if private {
                Some(private_sd(true)?)
            } else {
                None
            };
            // (a link to a folder is followed, as for any path in it)
            let within = fs::OpenOptions::new()
                .access_mode(FILE_READ_ATTRIBUTES)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
                .open(long_path(parent))?;
            let mut tries = 0;
            let (path, hold) = loop {
                let n = std::collections::hash_map::RandomState::new()
                    .build_hasher()
                    .finish();
                let name = format!("{prefix}{n:016x}");
                match create_held(&within, &name, sd.as_ref()) {
                    Ok(hold) => break (parent.join(name), hold),
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists && tries < 100 => tries += 1,
                    Err(e) => return Err(e),
                }
            };
            #[cfg(test)]
            JUST_MADE.with_borrow(|then| {
                if let Some(then) = then {
                    then(&path);
                }
            });
            // Who makes a folder gets it open whatever its rules say. Asking
            // to add files shows that they let this user in.
            let lets_in = fs::OpenOptions::new()
                .access_mode(
                    FILE_LIST_DIRECTORY
                        | FILE_ADD_FILE
                        | FILE_ADD_SUBDIRECTORY
                        | FILE_READ_ATTRIBUTES,
                )
                .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
                .open(long_path(&path));
            if let Err(e) = lets_in {
                drop(hold);
                remove_empty(&path);
                return Err(e);
            }
            Ok(Self {
                path,
                private,
                id: crate::permdel::id_of(&hold),
                hold: Some(hold),
            })
        }

        /// Whether it really is closed to others; else it has the rules of
        /// its parent.
        pub fn is_private(&self) -> bool {
            self.private
        }

        pub fn path(&self) -> &Path {
            &self.path
        }

        /// By the handle, not the path: as soon as it is let go, somebody who
        /// may do everything in the parent could put another folder there.
        fn remove(&mut self) -> io::Result<()> {
            let Some(hold) = self.hold.take() else {
                return Ok(()); // it is to stay
            };
            crate::permdel::remove_held(hold, &long_path(&self.path), self.id, &|| {
                #[cfg(test)]
                LET_GO.with_borrow(|then| {
                    if let Some(then) = then {
                        then(&self.path);
                    }
                });
            })
        }

        pub fn close(mut self) -> io::Result<()> {
            self.remove()
        }

        #[cfg(test)]
        pub(super) fn set_hold(&mut self, hold: fs::File) {
            self.hold = Some(hold);
        }

        /// Not removed, but held in its place as long as the file lives.
        pub fn keep_held(mut self) -> (PathBuf, Option<fs::File>) {
            (std::mem::take(&mut self.path), self.hold.take())
        }

        /// Not removed, nor held in its place any longer; its rules stay.
        pub fn keep(mut self) -> PathBuf {
            self.hold = None;
            std::mem::take(&mut self.path)
        }
    }

    impl Drop for PrivateDir {
        fn drop(&mut self) {
            let _ = self.remove();
        }
    }
}

#[cfg(all(test, windows))]
/// The DACL of `p` in SDDL (SIDs, not names), read by the verbatim name.
pub fn test_sddl(p: &Path) -> String {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Authorization::{
        ConvertSecurityDescriptorToStringSecurityDescriptorW, GetNamedSecurityInfoW,
        SDDL_REVISION_1, SE_FILE_OBJECT,
    };
    use windows_sys::Win32::Security::{DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR};
    let wide: Vec<u16> = long_path(p).as_os_str().encode_wide().chain([0]).collect();
    let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
    // SAFETY: valid wide string and out pointers; freed below.
    let r = unsafe {
        GetNamedSecurityInfoW(
            wide.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut sd,
        )
    };
    assert_eq!(r, 0, "GetNamedSecurityInfoW {r}");
    let mut text: *mut u16 = std::ptr::null_mut();
    let mut len = 0u32;
    // SAFETY: `sd` came from the call above; `text` is freed below.
    let ok = unsafe {
        ConvertSecurityDescriptorToStringSecurityDescriptorW(
            sd,
            SDDL_REVISION_1,
            DACL_SECURITY_INFORMATION,
            &mut text,
            &mut len,
        )
    };
    assert_ne!(ok, 0, "{}", io::Error::last_os_error());
    // SAFETY: `text` holds `len` UTF-16 units including the NUL.
    let out = String::from_utf16_lossy(unsafe {
        std::slice::from_raw_parts(text, len.saturating_sub(1) as usize)
    });
    // SAFETY: both were allocated by the calls above.
    unsafe {
        LocalFree(text.cast());
        LocalFree(sd);
    }
    out
}

/// A save puts a new file in the place of the old one: it has the rules that
/// somebody gave the old one itself.
#[cfg(all(test, windows))]
mod kept_rules_tests {
    use super::*;
    use std::path::PathBuf;

    /// The rules, without the mark that they came about by inheriting.
    fn rules(p: &Path) -> String {
        let sddl = test_sddl(p);
        let sddl = sddl.trim_end_matches('\0');
        let (head, entries) = sddl.split_once('(').expect("some rules");
        format!("{}({entries}", head.replace("AI", ""))
    }

    fn icacls(p: &Path, args: &[&str]) {
        let done = std::process::Command::new("icacls")
            .arg(p)
            .args(args)
            .output()
            .unwrap();
        assert!(done.status.success(), "{done:?}");
    }

    /// Everyone may read, as a rule of the file itself.
    const EVERYONE: [&str; 2] = ["/grant", "*S-1-1-0:(R)"];

    fn saved(p: &Path) -> String {
        crate::config::write_atomic_bytes(p, b"A=new\n").unwrap();
        assert_eq!(fs::read(p).unwrap(), b"A=new\n");
        rules(p)
    }

    fn env_in(t: &tempfile::TempDir) -> PathBuf {
        let p = t.path().join(".env");
        fs::write(&p, "A=old\n").unwrap();
        p
    }

    #[test]
    fn a_save_keeps_a_file_that_is_shut_off_shut_off() {
        let t = tempfile::tempdir().unwrap();
        let p = env_in(&t);
        make_private(&p).unwrap();
        let before = rules(&p);
        assert!(before.starts_with("D:P"), "{before}");
        assert_eq!(saved(&p), before);
        // and again, over the file that hdir wrote
        assert_eq!(saved(&p), before);
    }

    #[test]
    fn a_save_keeps_a_rule_that_was_added_to_those_of_the_folder() {
        let t = tempfile::tempdir().unwrap();
        let p = env_in(&t);
        let plain = rules(&p);
        icacls(&p, &EVERYONE);
        let before = rules(&p);
        assert_ne!(before, plain);
        assert_eq!(saved(&p), before);
        assert!(!has_own_rules(&p).unwrap(), "still follows its folder");
    }

    #[test]
    fn a_save_of_a_file_without_rules_of_its_own_leaves_those_of_the_folder() {
        let t = tempfile::tempdir().unwrap();
        let p = env_in(&t);
        let before = rules(&p);
        assert_eq!(saved(&p), before);
        // a new file, too
        let new = t.path().join("new.env");
        assert_eq!(saved(&new), before);
        // the folder's rules changed since: the file still follows
        icacls(t.path(), &["/grant", "*S-1-1-0:(OI)(R)"]);
        let follows = rules(&p);
        assert_ne!(follows, before);
        assert_eq!(saved(&p), follows);
    }

    /// A move leaves the rules of the folder a file came from: a save puts
    /// those of the folder it is in, beside the file's own.
    #[test]
    fn a_save_takes_no_rules_of_a_folder_the_file_has_left() {
        let t = tempfile::tempdir().unwrap();
        let (a, b) = (t.path().join("a"), t.path().join("b"));
        fs::create_dir(&a).unwrap();
        fs::create_dir(&b).unwrap();
        icacls(&a, &["/grant", "*S-1-1-0:(OI)(R)"]);
        let p = b.join(".env");
        fs::write(a.join(".env"), "A=old\n").unwrap();
        // Users may read, as a rule of the file itself
        icacls(&a.join(".env"), &["/grant", "*S-1-5-32-545:(R)"]);
        fs::rename(a.join(".env"), &p).unwrap();
        assert!(rules(&p).contains(";WD)"), "{}", rules(&p));
        let after = saved(&p);
        assert!(!after.contains(";WD)"), "{after}");
        assert!(after.contains(";;;BU)"), "{after}");
    }

    #[test]
    fn a_save_that_cannot_carry_the_rules_over_leaves_the_file_as_it_was() {
        let t = tempfile::tempdir().unwrap();
        let p = env_in(&t);
        make_private(&p).unwrap();
        let before = rules(&p);
        let refused = refuse_xattr_writes(|| crate::config::write_atomic_bytes(&p, b"A=new\n"));
        assert!(refused.is_err());
        assert_eq!(fs::read(&p).unwrap(), b"A=old\n");
        assert_eq!(rules(&p), before);
        assert_eq!(fs::read_dir(t.path()).unwrap().count(), 1, "nothing left");
    }

    /// `..` in the path does not stop it.
    #[test]
    fn a_save_by_a_roundabout_path_keeps_the_rules_too() {
        let t = tempfile::tempdir().unwrap();
        let p = env_in(&t);
        fs::create_dir(t.path().join("d")).unwrap();
        make_private(&p).unwrap();
        let before = rules(&p);
        let round = t.path().join("d").join("..").join(".env");
        crate::config::write_atomic_bytes(&round, b"A=new\n").unwrap();
        assert_eq!(fs::read(&p).unwrap(), b"A=new\n");
        assert_eq!(rules(&p), before);
    }
}

#[cfg(all(test, windows))]
mod dacl_name_tests {
    use super::*;
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStrExt;
    use std::path::PathBuf;

    use super::private_win::{JUST_MADE, LET_GO};
    use super::test_sddl as sddl;

    /// Names that Win32 would read as another item (`foo.` as `foo`) or as a
    /// device must not reach the item `foo`: the open fails instead.
    #[test]
    fn names_win32_would_rewrite_never_act_on_another_item() {
        let t = tempfile::tempdir().unwrap();
        let foo = t.path().join("foo");
        fs::write(&foo, "x").unwrap();
        let id = ItemId::of_path(&foo).unwrap();
        let before = sddl(&foo);
        for bad in ["foo.", "foo ", "foo. .", "CON", "NUL"] {
            let p = t.path().join(bad);
            assert!(make_private(&p).is_err(), "make_private {bad:?}");
            assert!(inherit_from_folder(&p, id).is_err(), "inherit {bad:?}");
            assert!(ItemId::of_path(&p).is_err(), "of_path {bad:?}");
            assert_eq!(sddl(&foo), before, "{bad:?} changed foo");
        }
        make_private(&foo).unwrap();
        assert_ne!(sddl(&foo), before);
    }

    /// `foo:stream` would reach into `foo` itself.
    #[test]
    fn a_stream_name_never_acts_on_the_file_it_belongs_to() {
        let t = tempfile::tempdir().unwrap();
        let foo = t.path().join("foo");
        fs::write(&foo, "x").unwrap();
        let id = ItemId::of_path(&foo).unwrap();
        let before = sddl(&foo);
        for bad in ["foo:stream", "foo::$DATA", "foo:s:t"] {
            let p = t.path().join(bad);
            let e = make_private(&p).unwrap_err();
            assert_eq!(e.kind(), io::ErrorKind::InvalidInput, "{bad:?}");
            assert!(inherit_from_folder(&p, id).is_err(), "{bad:?}");
            assert!(ItemId::of_path(&p).is_err(), "{bad:?}");
            assert_eq!(sddl(&foo), before, "{bad:?} changed foo");
        }
    }

    /// A path without a drive is the current folder's; `.`/`..` are refused.
    #[test]
    fn open_for_dacl_takes_relative_paths_from_the_current_folder() {
        assert!(ItemId::of_path(Path::new("Cargo.toml")).is_ok());
        for bad in [r".\Cargo.toml", r"..\Cargo.toml", "", r"C:\.", "C:/a/./b"] {
            let e = ItemId::of_path(Path::new(bad)).unwrap_err();
            assert_eq!(e.kind(), io::ErrorKind::InvalidInput, "{bad:?}");
        }
    }

    /// Over 240 characters a `.` part is dropped before the verbatim form; a
    /// `..` keeps the path as it is.
    #[test]
    fn long_paths_lose_dot_parts_but_keep_dotdot_ones() {
        let x = "x".repeat(250);
        let got = long_path(Path::new(&format!(r"C:\{x}\.\f")));
        assert_eq!(got, Path::new(&format!(r"\\?\C:\{x}\f")));
        let got = long_path(Path::new(&format!(r"C:\{x}\.")));
        assert_eq!(got, Path::new(&format!(r"\\?\C:\{x}")));
        let dd = format!(r"C:\{x}\..\f");
        assert_eq!(long_path(Path::new(&dd)), Path::new(&dd));
    }

    /// A private folder that does not hold its rules is replaced by one that
    /// is not private only where that is allowed (a share, FAT); elsewhere
    /// the folder is refused, and none is left behind either way.
    #[test]
    fn a_stage_falls_back_only_where_allowed() {
        let t = tempfile::tempdir().unwrap();
        let count = || fs::read_dir(t.path()).unwrap().count();
        let holds = |d: &PrivateDir| d.holds_rules();
        let d = PrivateDir::create_checked("s-", t.path(), &holds, &|| false).unwrap();
        assert!(d.is_private(), "a local NTFS folder holds them");
        drop(d);
        let never = |_: &PrivateDir| false;
        let d = PrivateDir::create_checked("s-", t.path(), &never, &|| true).unwrap();
        assert!(!d.is_private(), "the fallback");
        assert_eq!(count(), 1, "the private one is gone");
        drop(d);
        let e = PrivateDir::create_checked("s-", t.path(), &never, &|| false).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(count(), 0, "nothing left behind");
    }

    /// Somebody who may do everything in the parent wants to put a folder of
    /// theirs in the place of a new one: it is held as soon as it is there.
    #[test]
    fn a_new_folder_cannot_be_swapped_as_soon_as_it_is_there() {
        for private in [true, false] {
            let t = tempfile::tempdir().unwrap();
            let parent = t.path().join("한글 temp");
            fs::create_dir(&parent).unwrap();
            crate::testutil::open_to_everyone(&parent);
            let away = t.path().join("away");
            let tried = std::rc::Rc::new(std::cell::Cell::new(0));
            let (count, to) = (tried.clone(), away.clone());
            JUST_MADE.set(Some(Box::new(move |new| {
                assert!(new.is_dir());
                if fs::rename(new, &to).is_ok() {
                    fs::create_dir(new).unwrap();
                }
                count.set(count.get() + 1);
            })));
            let made = PrivateDir::create("s-", &parent, private);
            JUST_MADE.set(None);
            let made = made.unwrap();
            assert_eq!(tried.get(), 1);
            assert!(!away.exists(), "it was moved away");
            assert_eq!(made.is_private(), private);
            assert_eq!(test_lets_everyone_in(made.path()), !private);
            // it is used and goes as ever
            fs::write(made.path().join("a"), "x").unwrap();
            assert!(fs::rename(made.path(), &away).is_err());
            drop(made);
            assert_eq!(fs::read_dir(&parent).unwrap().count(), 0);
        }
    }

    /// Somebody who may do everything in the parent puts another folder in the
    /// place of one that is about to be removed: that one stays, with all in it.
    #[test]
    fn what_took_the_place_of_a_folder_is_not_removed_for_it() {
        for private in [true, false] {
            let t = tempfile::tempdir().unwrap();
            let parent = t.path().join("한글 temp");
            let (other, outside) = (t.path().join("other"), t.path().join("outside"));
            for d in [&parent, &other, &outside] {
                fs::create_dir(d).unwrap();
                fs::write(d.join("mine"), "x").unwrap();
            }
            let made = PrivateDir::create("s-", &parent, private).unwrap();
            let path = made.path().to_path_buf();
            fs::create_dir_all(path.join("a b").join("c")).unwrap();
            fs::write(path.join("a b").join("c").join("f"), "x").unwrap();
            let fixed = path.join("fixed");
            fs::write(&fixed, "x").unwrap();
            let mut rights = fs::metadata(&fixed).unwrap().permissions();
            rights.set_readonly(true);
            fs::set_permissions(&fixed, rights).unwrap();
            let o = std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(path.join("link"))
                .arg(&outside)
                .output()
                .unwrap();
            assert!(o.status.success(), "{o:?}");
            let away = t.path().join("away");
            let to = away.clone();
            let left = std::rc::Rc::new(std::cell::Cell::new(None));
            let seen = left.clone();
            LET_GO.set(Some(Box::new(move |old| {
                seen.set(Some(fs::read_dir(old).unwrap().count()));
                fs::rename(old, &to).unwrap();
                fs::rename(&other, old).unwrap();
            })));
            let closed = made.close();
            LET_GO.set(None);
            closed.unwrap();
            assert_eq!(fs::read(path.join("mine")).unwrap(), b"x", "{private}");
            assert_eq!(fs::read(outside.join("mine")).unwrap(), b"x");
            assert!(!away.exists(), "the folder itself is gone");
            assert_eq!(left.get(), Some(0), "held until it was empty");
        }
    }

    /// The connection to a file server was lost and is there again: the handle
    /// is of no use, but the folder still goes, and only that one.
    #[test]
    fn a_folder_whose_handle_is_dead_goes_if_it_is_still_the_one() {
        let dead = || {
            let thread = std::thread::spawn(|| ());
            fs::File::from(std::os::windows::io::OwnedHandle::from(thread))
        };
        let t = tempfile::tempdir().unwrap();
        let mut made = PrivateDir::create_in("s-", t.path()).unwrap();
        let path = made.path().to_path_buf();
        fs::write(path.join("part"), "x").unwrap();
        made.set_hold(dead());
        made.close().unwrap();
        assert!(!path.exists());

        let mut made = PrivateDir::create_in("s-", t.path()).unwrap();
        let path = made.path().to_path_buf();
        made.set_hold(dead());
        fs::rename(&path, t.path().join("away")).unwrap();
        fs::create_dir(&path).unwrap();
        fs::write(path.join("mine"), "x").unwrap();
        assert!(made.close().is_err(), "told");
        assert!(path.join("mine").exists());
        assert!(t.path().join("away").exists());
    }

    /// In a folder with a long path; and not in one that is not there.
    #[test]
    fn a_new_folder_is_made_wherever_its_parent_is() {
        let t = tempfile::tempdir().unwrap();
        let long = t.path().join("x".repeat(200)).join("y".repeat(200));
        fs::create_dir_all(long_path(&long)).unwrap();
        let made = PrivateDir::create_in("s-", &long).unwrap();
        fs::write(long_path(&made.path().join("a")), "x").unwrap();
        assert!(made.is_private());
        drop(made);
        assert_eq!(fs::read_dir(long_path(&long)).unwrap().count(), 0);
        let e = PrivateDir::create_in("s-", &t.path().join("gone")).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn a_failed_empty_rules_step_can_be_told_from_other_errors() {
        let e = emptied_rules(io::Error::from(io::ErrorKind::PermissionDenied));
        assert!(is_emptied_rules(&e), "{e}");
        assert!(!is_emptied_rules(&io::Error::from(io::ErrorKind::NotFound)));
    }

    #[test]
    fn verbatim_form_is_absolute_and_never_rewrites() {
        let v = |s: &str| verbatim_form(Path::new(s));
        assert_eq!(v(r"C:\a\b"), Some(PathBuf::from(r"\\?\C:\a\b")));
        // `\\?\C:` alone would be the volume
        assert_eq!(v(r"C:\"), Some(PathBuf::from(r"\\?\C:\")));
        assert_eq!(
            v(r"\\srv\share\a b\한글"),
            Some(PathBuf::from(r"\\?\UNC\srv\share\a b\한글"))
        );
        assert_eq!(v(r"C:\a\foo."), Some(PathBuf::from(r"\\?\C:\a\foo.")));
        assert_eq!(v(r"\\?\C:\a\foo "), Some(PathBuf::from(r"\\?\C:\a\foo ")));
        assert_eq!(
            v(r"\\?\UNC\srv\share\x"),
            Some(PathBuf::from(r"\\?\UNC\srv\share\x"))
        );
        // slashes are read as separators; a bare share has a root folder
        assert_eq!(v("C:/a/foo."), Some(PathBuf::from(r"\\?\C:\a\foo.")));
        assert_eq!(
            v(r"\\srv\share"),
            Some(PathBuf::from(r#"\\?\UNC\srv\share\"#))
        );
        assert_eq!(v(r"\\?\C:\a\..."), Some(PathBuf::from(r"\\?\C:\a\...")));
        for none in [
            "C:/a/./b",
            r"\x",
            r"C:\.",
            r"\\srv\share\.",
            "rel\\x",
            "foo",
            r"C:rel",
            r"\\.\NUL",
            r"\\.\C:\x",
            r"C:\a\..\b",
            r"C:\a\.\b",
        ] {
            assert_eq!(v(none), None, "{none}");
        }
    }

    #[test]
    fn a_name_that_is_not_valid_utf16_survives_unchanged() {
        use std::os::windows::ffi::OsStringExt;
        let mut w: Vec<u16> = "a".encode_utf16().collect();
        w.push(0xD800);
        w.extend("b".encode_utf16());
        let name = OsString::from_wide(&w);
        let wide = |p: &Path| p.as_os_str().encode_wide().collect::<Vec<u16>>();

        let p = Path::new(r"C:\d").join(&name);
        let got = verbatim_form(&p).unwrap();
        let mut want: Vec<u16> = r"\\?\C:\d\".encode_utf16().collect();
        want.extend(&w);
        assert_eq!(wide(&got), want);

        let mut long = PathBuf::from(format!(r"C:\{}", "x".repeat(250)));
        long.push(&name);
        let got = long_path(&long);
        let mut want: Vec<u16> = format!(r"\\?\C:\{}\", "x".repeat(250))
            .encode_utf16()
            .collect();
        want.extend(&w);
        assert_eq!(wide(&got), want);
    }
}

/// `fs::canonicalize`, but on Windows without the `\\?\` prefix when the
/// plain path names the same thing ([`simplify_verbatim`]): that is what
/// people type, see, and hand to a shell.
pub fn canonicalize(p: &Path) -> io::Result<std::path::PathBuf> {
    let c = fs::canonicalize(p)?;
    if cfg!(windows)
        && let Some(text) = c.to_str()
    {
        return Ok(std::path::PathBuf::from(simplify_verbatim(text)));
    }
    Ok(c)
}

/// `\\?\C:\x` → `C:\x`, `\\?\UNC\srv\share` → `\\srv\share`; anything
/// else, or a path whose plain form would be read differently (a device
/// name like `CON`, a name ending in `.` or space, a `/`, 260+ characters),
/// is returned as is.
pub fn simplify_verbatim(p: &str) -> String {
    let (plain, rest) = if let Some(r) = p.strip_prefix(r"\\?\UNC\") {
        (format!(r"\\{r}"), r)
    } else if let Some(r) = p.strip_prefix(r"\\?\") {
        let b = r.as_bytes();
        let drive = b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':';
        if !drive || (b.len() > 2 && b[2] != b'\\') {
            return p.to_string();
        }
        (r.to_string(), &r[2..])
    } else {
        return p.to_string();
    };
    let odd = |c: &str| c.ends_with('.') || c.ends_with(' ') || part_is_device(c);
    if plain.chars().count() >= 260 || rest.contains('/') || rest.split('\\').any(odd) {
        return p.to_string();
    }
    plain
}

/// A name Win32 reads as a device (`CON`, `nul.txt`, `COM1`) in a plain path.
pub fn part_is_device(part: &str) -> bool {
    const DEVICES: [&str; 22] = [
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
        "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];
    let stem = part.split('.').next().unwrap_or(part).trim_end();
    DEVICES.iter().any(|d| d.eq_ignore_ascii_case(stem))
}

// ---- names Win32 would read as another item (HDIR-202) ----

/// Whether one name part is read by Win32 as another name: a trailing dot or
/// space is dropped from the last part of a plain path, and a trailing dot
/// from a middle one too. `.` and `..` are not names.
pub fn part_is_alias(part: &str) -> bool {
    !matches!(part, "" | "." | "..") && part.ends_with(['.', ' '])
}

/// Whether some part of `path` ends in a dot or space ([`part_is_alias`]).
pub fn has_alias_part(path: &Path) -> bool {
    path.to_string_lossy().split(['\\', '/']).any(part_is_alias)
}

/// The spelling of a local `path` that names exactly that item. Windows:
/// the `\\?\` form when some part ends in a dot or space (a plain path
/// would reach `foo` for `foo.`) or is a device name, the plain form when a
/// `\\?\` path needs none of it; any other path unchanged. Elsewhere always
/// unchanged. A path that has no exact spelling (see [`try_exact`]) is
/// returned as it is: whoever writes through it must use `try_exact`.
pub fn exact(path: &Path) -> std::path::PathBuf {
    try_exact(path).unwrap_or_else(|_| path.to_path_buf())
}

/// `path` joined to the current folder when it is relative (no drive, no
/// root), with no change to any name: Win32 itself would strip a trailing
/// dot or space while making it absolute.
pub fn absolute(path: &Path) -> std::path::PathBuf {
    match std::env::current_dir() {
        Ok(cwd) => absolute_in(path, &cwd),
        Err(_) => path.to_path_buf(),
    }
}

/// [`absolute`] against `base` (the folder the program was started in).
pub fn absolute_in(path: &Path, base: &Path) -> std::path::PathBuf {
    if !cfg!(windows) {
        return path.to_path_buf();
    }
    use std::path::Component;
    let relative = !matches!(
        path.components().next(),
        Some(Component::Prefix(_) | Component::RootDir)
    );
    if relative {
        base.join(path)
    } else {
        path.to_path_buf()
    }
}

/// [`exact`], but `Err(message)` when the path has a part Win32 would read
/// as another item and no `\\?\` spelling can be made of it (`D:foo.`, a
/// `\\.\` path, a rooted path with no drive). Make it absolute first
/// (a relative path is joined to the current folder as it is).
pub fn try_exact(path: &Path) -> Result<std::path::PathBuf, String> {
    #[cfg(windows)]
    {
        try_exact_windows(path)
    }
    #[cfg(not(windows))]
    {
        Ok(path.to_path_buf())
    }
}

#[cfg(windows)]
fn try_exact_windows(path: &Path) -> Result<std::path::PathBuf, String> {
    use std::path::PathBuf;
    let verbatim = path.to_str().is_some_and(|t| t.starts_with(r"\\?\"));
    let dotted = path
        .to_string_lossy()
        .split(['\\', '/'])
        .any(|p| matches!(p, "." | ".."));
    let alias = has_alias_part(path);
    // a relative path is made absolute here, never by Win32 (it strips)
    let mut path = if alias {
        absolute(path)
    } else {
        path.to_path_buf()
    };
    // `.` and `..` are resolved here, lexically, as Win32 does for a plain
    // path; a `\\?\` path would take them as names
    if dotted && (verbatim || alias) {
        path = lexical(&path);
    }
    if has_alias_part(&path) {
        return verbatim_form(&path).ok_or_else(|| {
            crate::tr!(
                "이름이 점이나 공백으로 끝나는 경로를 정확히 가리킬 수 없음, 중단함: {}",
                "A path with a name ending in a dot or space cannot be addressed exactly, stopped: {}",
                shown(&path)
            )
        });
    }
    let t = path.to_string_lossy();
    if verbatim {
        return Ok(PathBuf::from(simplify_verbatim(&t)));
    }
    Ok(path)
}

/// `path` without `.` parts, a `..` taking the part before it away.
#[cfg(windows)]
fn lexical(path: &Path) -> std::path::PathBuf {
    use std::path::{Component, PathBuf};
    let mut out = PathBuf::new();
    let mut names = 0usize;
    for c in path.components() {
        let name = match c {
            Component::Normal(n) => Some(n),
            _ => None,
        };
        let is = |s: &str| name.is_some_and(|n| n == s);
        if matches!(c, Component::CurDir) || is(".") {
            continue;
        }
        let up = matches!(c, Component::ParentDir) || is("..");
        if up && names > 0 {
            out.pop();
            names -= 1;
        } else if up && out.has_root() {
            // `C:\..` is `C:\`
        } else {
            out.push(c);
            if name.is_some() {
                names += 1;
            }
        }
    }
    out
}

/// `dir` + `name` spelled by [`exact`]; `dir` is already in that spelling
/// (a panel's `cwd`), so only a name of its own can need the change.
pub fn join_exact(dir: &Path, name: &OsStr) -> std::path::PathBuf {
    let p = dir.join(name);
    if cfg!(windows) && part_is_alias(&name.to_string_lossy()) {
        exact(&p)
    } else {
        p
    }
}

/// The folder `dest` to put the items `sources` into: in the `\\?\` form when
/// one of them is named with a trailing dot or space, so that the copy is
/// made under that name and not under the one Win32 would read it as.
pub fn dest_for(sources: &[std::path::PathBuf], dest: std::path::PathBuf) -> std::path::PathBuf {
    #[cfg(windows)]
    if sources
        .iter()
        .filter_map(|s| s.file_name())
        .any(|n| part_is_alias(&n.to_string_lossy()))
    {
        let d = exact(&dest);
        return verbatim_form(&d).unwrap_or(dest);
    }
    let _ = sources;
    dest
}

/// The root to start a walk from: in the `\\?\` form (Windows), so that
/// every path below it names the item the walk read, whatever its name
/// ends in, and none is cut at `MAX_PATH`. A path that has no such form
/// (relative, with `..`) and every path elsewhere is left as it is.
pub fn walk_root(root: &Path) -> std::path::PathBuf {
    #[cfg(windows)]
    {
        let e = exact(root);
        verbatim_form(&e).unwrap_or(e)
    }
    #[cfg(not(windows))]
    {
        root.to_path_buf()
    }
}

/// `path` for people and for saved lists: no `\\?\` prefix, the same name
/// (a prefix a plain path could not do without, as for `aux`, stays).
/// The prefix is taken off the path itself, so a name that is not UTF-8
/// stays as it is; elsewhere the path is returned unchanged.
pub fn shown_path(path: &Path) -> std::path::PathBuf {
    #[cfg(windows)]
    if let Some(t) = path.to_str() {
        let stripped = if let Some(r) = t.strip_prefix(r"\\?\UNC\") {
            Some(format!(r"\\{r}"))
        } else {
            t.strip_prefix(r"\\?\")
                .filter(|r| r.as_bytes().get(1) == Some(&b':'))
                .map(str::to_string)
        };
        if let Some(r) = stripped {
            // as it was before names like `aux` were looked at: without an
            // alias part, the prefix goes where [`simplify_verbatim`] drops it
            return std::path::PathBuf::from(if has_alias_part(Path::new(&r)) {
                r
            } else {
                simplify_verbatim(t)
            });
        }
    }
    path.to_path_buf()
}

/// [`shown_path`] as text.
pub fn shown(path: &Path) -> String {
    shown_path(path).to_string_lossy().into_owned()
}

/// The folder above `path`, in the spelling of [`exact`] (the one a panel
/// or the tree keys its folders by).
pub fn parent_exact(path: &Path) -> Option<std::path::PathBuf> {
    path.parent().map(exact)
}

/// Whether `path` is `dir` or below it, however each is spelled.
pub fn within(path: &Path, dir: &Path) -> bool {
    path.starts_with(dir) || (cfg!(windows) && shown_path(path).starts_with(shown_path(dir)))
}

/// Whether `path` is directly inside the folder `dir`, however each is spelled.
pub fn is_in(path: &Path, dir: &Path) -> bool {
    path.parent() == Some(dir) || parent_exact(path).is_some_and(|d| same_dir(&d, dir))
}

/// Does this process have more rights than the other programs of its user
/// ("Run as administrator")? Not where the user has them all the time.
pub fn with_raised_rights() -> bool {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
        use windows_sys::Win32::Security::{
            GetTokenInformation, TOKEN_QUERY, TokenElevationType, TokenElevationTypeFull,
        };
        use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
        let mut token: HANDLE = std::ptr::null_mut();
        // SAFETY: a valid out pointer; the token is closed below.
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
            return true;
        }
        let (mut kind, mut len) = (0i32, 0u32);
        // SAFETY: `kind` is writable for the size given.
        let ok = unsafe {
            GetTokenInformation(
                token,
                TokenElevationType,
                (&raw mut kind).cast(),
                std::mem::size_of_val(&kind) as u32,
                &mut len,
            )
        };
        // SAFETY: opened above.
        unsafe { CloseHandle(token) };
        ok == 0 || kind == TokenElevationTypeFull
    }
    #[cfg(not(windows))]
    false
}

/// Whether `a` and `b` are the same folder, however each is spelled.
pub fn same_dir(a: &Path, b: &Path) -> bool {
    a == b || (cfg!(windows) && (exact(a) == exact(b) || same_long_name(a, b)))
}

/// Whether `a` and `b` name one folder once 8.3 short names (`RUNNER~1`, as
/// `%TEMP%` often has) are spelled out. Asks the volume only when a `~` is in
/// either path.
#[cfg(windows)]
fn same_long_name(a: &Path, b: &Path) -> bool {
    // an 8.3 name has `~` and a digit (RUNNER~1); `v1~old` is a long name
    let short = |p: &Path| {
        let t = p.as_os_str().to_string_lossy();
        let b = t.as_bytes();
        b.windows(2).any(|w| w[0] == b'~' && w[1].is_ascii_digit())
    };
    if !short(a) && !short(b) {
        return false;
    }
    // `foo.` and `foo` are two folders; Win32 would read both as `foo`
    if has_alias_part(a) != has_alias_part(b) {
        return false;
    }
    let long = |p: &Path| long_name(p).map_or_else(|| exact(p), |l| exact(&l));
    long(a) == long(b)
}

/// A local `path` as a panel spells it: 8.3 short names spelled out while it
/// is there. Asks the disk: not for the UI thread.
pub fn spelled_out(path: &Path) -> std::path::PathBuf {
    #[cfg(windows)]
    if !has_alias_part(path)
        && let Some(long) = long_name(path)
    {
        return exact(&long);
    }
    path.to_path_buf()
}

#[cfg(not(windows))]
fn same_long_name(_: &Path, _: &Path) -> bool {
    false
}

/// `path` with every 8.3 short name in it spelled out; None when it is not there.
#[cfg(windows)]
fn long_name(path: &Path) -> Option<std::path::PathBuf> {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use windows_sys::Win32::Storage::FileSystem::GetLongPathNameW;
    let w: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    // SAFETY: `w` is NUL-terminated; a zero-length buffer asks for the size
    let need = unsafe { GetLongPathNameW(w.as_ptr(), std::ptr::null_mut(), 0) };
    if need == 0 {
        return None;
    }
    let mut buf = vec![0u16; need as usize];
    // SAFETY: `buf` holds `need` u16s, as the call is told
    let got = unsafe { GetLongPathNameW(w.as_ptr(), buf.as_mut_ptr(), need) };
    if got == 0 || got >= need {
        return None;
    }
    buf.truncate(got as usize);
    Some(std::path::PathBuf::from(std::ffi::OsString::from_wide(
        &buf,
    )))
}

/// Is `path` on a share or a mapped drive of Windows? The Shell deletes there
/// for good, there is no recycle bin.
pub fn on_another_computer(path: &Path) -> bool {
    #[cfg(windows)]
    return private_win::is_remote(path);
    #[cfg(not(windows))]
    {
        let _ = path;
        false
    }
}

/// Err when a plain path that Win32 would misread is going to be written or
/// read: a part ending in a dot or space with no `\\?\` spelling.
pub fn misread(path: &Path) -> Result<(), String> {
    try_exact(path).map(|_| ())
}

/// Err(message) when `path` cannot be handed to something that reads plain
/// paths (a shell, a program, the recycle bin) without reaching another item.
pub fn plain_only(path: &Path) -> Result<(), String> {
    if cfg!(windows) && has_alias_part(path) {
        return Err(crate::tr!(
            "이름이 점이나 공백으로 끝나 Windows가 다른 항목으로 읽음, 중단함: {}",
            "The name ends in a dot or space and Windows would read another item, stopped: {}",
            shown(path)
        ));
    }
    Ok(())
}

/// The nearest folder of `path` (itself first) that a plain path names right.
pub fn plain_ancestor(path: &Path) -> Option<&Path> {
    if !cfg!(windows) {
        return Some(path);
    }
    path.ancestors().find(|a| !has_alias_part(a))
}

#[cfg(test)]
mod alias_tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn alias_name_parts_are_the_ones_ending_in_dot_or_space() {
        for yes in ["foo.", "foo ", "a.txt.", "한글.", "x. ", "..."] {
            assert!(part_is_alias(yes), "{yes:?}");
        }
        for no in ["foo", ".hidden", "a.txt", "a b", "", ".", "..", "C:"] {
            assert!(!part_is_alias(no), "{no:?}");
        }
    }

    #[test]
    fn alias_in_any_part_of_a_path_is_found() {
        assert!(has_alias_part(Path::new(r"C:\x\foo.")));
        assert!(has_alias_part(Path::new(r"C:\x\foo.\sub")));
        assert!(has_alias_part(Path::new(r"C:\x\foo \sub")));
        assert!(has_alias_part(Path::new("C:/x/a.txt.")));
        assert!(!has_alias_part(Path::new(r"C:\x\a b\한글 dir")));
        assert!(!has_alias_part(Path::new(r"C:\x\..\y\.\z")));
        assert!(!has_alias_part(Path::new(r"\\?\C:\x")));
    }

    #[cfg(windows)]
    #[test]
    fn exact_spells_alias_paths_verbatim_and_leaves_the_rest() {
        let e = |s: &str| exact(Path::new(s));
        assert_eq!(e(r"C:\x\foo."), PathBuf::from(r"\\?\C:\x\foo."));
        assert_eq!(e(r"C:\x\foo "), PathBuf::from(r"\\?\C:\x\foo "));
        assert_eq!(e(r"C:\x\a.txt.\in"), PathBuf::from(r"\\?\C:\x\a.txt.\in"));
        assert_eq!(e(r"C:\x\y\..\foo."), PathBuf::from(r"\\?\C:\x\foo."));
        assert_eq!(e(r"C:\x\.\foo."), PathBuf::from(r"\\?\C:\x\foo."));
        assert_eq!(
            e(r"\\srv\share\한글 dir\foo."),
            PathBuf::from(r"\\?\UNC\srv\share\한글 dir\foo.")
        );
        // ordinary paths do not change at all
        for same in [
            r"C:\x\foo",
            r"C:\x\a b\한글",
            r"C:\",
            r"C:\x\..\y",
            "rel\\foo",
        ] {
            assert_eq!(e(same), PathBuf::from(same), "{same}");
        }
        // idempotent, and a verbatim path that needs no verbatim goes back
        assert_eq!(e(r"\\?\C:\x\foo."), PathBuf::from(r"\\?\C:\x\foo."));
        assert_eq!(e(r"\\?\C:\x"), PathBuf::from(r"C:\x"));
        assert_eq!(exact(&exact(Path::new(r"C:\x\foo."))), e(r"C:\x\foo."));
        // `..` in a `\\?\` path is a name there: resolved before the change
        assert_eq!(e(r"\\?\C:\x\foo.\.."), PathBuf::from(r"C:\x"));
        assert_eq!(e(r"\\?\C:\x\foo.\..\bar."), PathBuf::from(r"\\?\C:\x\bar."));
        // relative: nothing to do, the caller refuses it
        assert!(e("foo.").is_absolute(), "made absolute, then exact");
        assert!(e("foo.").to_string_lossy().ends_with(r"\foo."));
    }

    #[cfg(not(windows))]
    #[test]
    fn exact_is_the_identity_where_these_names_are_ordinary() {
        assert_eq!(exact(Path::new("/x/foo.")), PathBuf::from("/x/foo."));
        assert_eq!(
            join_exact(Path::new("/x"), OsStr::new("a.txt.")),
            PathBuf::from("/x/a.txt.")
        );
        assert!(plain_only(Path::new("/x/foo.")).is_ok());
        assert_eq!(
            plain_ancestor(Path::new("/x/foo.")),
            Some(Path::new("/x/foo."))
        );
    }

    #[cfg(windows)]
    #[test]
    fn join_exact_spells_the_item_not_a_look_alike() {
        let j = |d: &str, n: &str| join_exact(Path::new(d), OsStr::new(n));
        assert_eq!(j(r"C:\x", "a.txt."), PathBuf::from(r"\\?\C:\x\a.txt."));
        assert_eq!(j(r"C:\x", "foo "), PathBuf::from(r"\\?\C:\x\foo "));
        assert_eq!(
            j(r"\\?\C:\x\foo.", "in"),
            PathBuf::from(r"\\?\C:\x\foo.\in")
        );
        assert_eq!(j(r"C:\x", "a.txt"), PathBuf::from(r"C:\x\a.txt"));
        assert_eq!(j(r"C:\x", ".hidden"), PathBuf::from(r"C:\x\.hidden"));
    }

    #[cfg(windows)]
    #[test]
    fn dest_for_is_exact_only_when_a_source_name_needs_it() {
        let src = |n: &str| vec![PathBuf::from(r"C:\x").join(n)];
        let d = |n: &str, dest: &str| dest_for(&src(n), PathBuf::from(dest));
        assert_eq!(d("a.txt.", r"C:\d"), PathBuf::from(r"\\?\C:\d"));
        assert_eq!(d("a b ", r"C:\d\foo."), PathBuf::from(r"\\?\C:\d\foo."));
        assert_eq!(d("a.txt", r"C:\d"), PathBuf::from(r"C:\d"));
        assert_eq!(d("a.txt.", "rel"), PathBuf::from("rel"));
    }

    #[cfg(windows)]
    #[test]
    fn alias202_what_cannot_be_spelled_exactly_is_an_error_not_a_guess() {
        let t = |s: &str| try_exact(Path::new(s));
        // too many `..`: the root stays the root
        assert_eq!(t(r"C:\x\..\..\foo."), Ok(PathBuf::from(r"\\?\C:\foo.")));
        assert_eq!(t(r"C:\..\..\a b"), Ok(PathBuf::from(r"C:\..\..\a b")));
        // no drive-relative, device or rooted-only spelling exists
        for bad in [r"D:foo.", r"\\.\C:\foo.", r"\foo ", r"D:x\a.txt."] {
            assert!(t(bad).is_err(), "{bad}");
            assert_eq!(exact(Path::new(bad)), PathBuf::from(bad), "{bad}: as it is");
            assert!(misread(Path::new(bad)).is_err());
        }
        // ordinary ones of the same kinds are fine
        for ok in [r"D:foo", r"\foo"] {
            assert!(t(ok).is_ok(), "{ok}");
        }
        // a relative name is made absolute as it is, then spelled exactly
        let rel = t("foo.").unwrap();
        assert!(
            rel.is_absolute() && rel.to_string_lossy().ends_with(r"\foo."),
            "{rel:?}"
        );
    }

    #[cfg(windows)]
    #[test]
    fn alias202_device_names_are_left_as_they_were_before() {
        // a plain path with such a name stays plain (it works on Windows 11)
        for p in [r"C:\x\nul.txt", r"C:\x\CON", r"C:\x\aux\in"] {
            assert_eq!(exact(Path::new(p)), PathBuf::from(p), "{p}");
        }
        assert_eq!(
            join_exact(Path::new(r"C:\x"), OsStr::new("aux")),
            PathBuf::from(r"C:\x\aux")
        );
        // a saved path keeps the prefix exactly where it always did ...
        let v = PathBuf::from(r"\\?\C:\x\nul.txt");
        assert_eq!(shown_path(&v), v);
        assert_eq!(
            shown_path(Path::new(r"\\?\C:\x\ok")),
            PathBuf::from(r"C:\x\ok")
        );
        // ... and drops it for a name that needs the exact form
        assert_eq!(
            shown_path(Path::new(r"\\?\C:\x\foo.")),
            PathBuf::from(r"C:\x\foo.")
        );
    }

    #[cfg(unix)]
    #[test]
    fn alias202_shown_path_leaves_a_non_utf8_folder_exactly_as_it_is() {
        use std::os::unix::ffi::OsStrExt;
        let p = PathBuf::from(std::ffi::OsStr::from_bytes(b"/tmp/\xff\xfe dir"));
        assert_eq!(shown_path(&p), p);
        assert_eq!(exact(&p), p);
        assert_eq!(try_exact(&p), Ok(p.clone()));
        assert_eq!(parent_exact(&p), Some(PathBuf::from("/tmp")));
        assert!(same_dir(&p, &p));
        assert!(misread(Path::new("/x/foo.")).is_ok(), "fine off Windows");
    }

    #[test]
    fn alias202_same_dir_compares_the_folder_not_its_spelling() {
        assert!(same_dir(Path::new("/a/b"), Path::new("/a/b")));
        assert!(!same_dir(Path::new("/a/b"), Path::new("/a/c")));
        #[cfg(windows)]
        {
            assert!(same_dir(Path::new(r"C:\x"), Path::new(r"\\?\C:\x")));
            assert!(same_dir(
                Path::new(r"C:\x\foo."),
                Path::new(r"\\?\C:\x\foo.")
            ));
            assert!(!same_dir(Path::new(r"C:\x\foo."), Path::new(r"C:\x\foo")));
            assert_eq!(
                parent_exact(Path::new(r"\\?\C:\x\foo.")),
                Some(PathBuf::from(r"C:\x"))
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn walk_root_is_always_verbatim_when_it_can_be() {
        let w = |s: &str| walk_root(Path::new(s));
        assert_eq!(w(r"C:\x"), PathBuf::from(r"\\?\C:\x"));
        assert_eq!(w(r"C:\x\foo."), PathBuf::from(r"\\?\C:\x\foo."));
        assert_eq!(
            w(r"\\srv\share\a b"),
            PathBuf::from(r"\\?\UNC\srv\share\a b")
        );
        assert_eq!(w("rel"), PathBuf::from("rel"));
        assert_eq!(w(r"C:\a\..\b"), PathBuf::from(r"C:\a\..\b"));
        assert_eq!(shown(&w(r"C:\x\foo.")), r"C:\x\foo.");
    }

    #[cfg(windows)]
    #[test]
    fn shown_drops_the_prefix_and_keeps_the_name() {
        assert_eq!(shown(Path::new(r"\\?\C:\x\foo.")), r"C:\x\foo.");
        assert_eq!(shown(Path::new(r"\\?\UNC\srv\share\a ")), r"\\srv\share\a ");
        assert_eq!(shown(Path::new(r"C:\x\한글")), r"C:\x\한글");
    }

    #[cfg(windows)]
    #[test]
    fn plain_only_refuses_alias_paths_in_either_spelling() {
        assert!(plain_only(Path::new(r"C:\x\foo")).is_ok());
        assert!(plain_only(Path::new(r"\\?\C:\x\foo")).is_ok());
        for bad in [r"C:\x\foo.", r"\\?\C:\x\foo.", r"C:\x\foo.\sub", r"C:\x\a "] {
            let e = plain_only(Path::new(bad)).unwrap_err();
            assert!(e.contains(bad.trim_start_matches(r"\\?\")), "{e}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn the_nearest_plain_ancestor_skips_alias_parts() {
        let a = |s: &str| plain_ancestor(Path::new(s)).map(Path::to_path_buf);
        assert_eq!(a(r"C:\x\y"), Some(PathBuf::from(r"C:\x\y")));
        assert_eq!(a(r"\\?\C:\x\foo.\sub"), Some(PathBuf::from(r"\\?\C:\x")));
        assert_eq!(a(r"C:\x\foo. \sub"), Some(PathBuf::from(r"C:\x")));
    }
}

#[cfg(test)]
mod verbatim_tests {
    use super::*;

    #[test]
    fn verbatim_prefixes_are_dropped_when_the_plain_form_means_the_same() {
        let s = |p: &str| simplify_verbatim(p);
        assert_eq!(s(r"\\?\C:\Users\a b\한글"), r"C:\Users\a b\한글");
        assert_eq!(s(r"\\?\D:\"), r"D:\");
        assert_eq!(s(r"\\?\UNC\server\share\x"), r"\\server\share\x");
        // already plain, or not a path the plain form can name
        assert_eq!(s(r"C:\x"), r"C:\x");
        assert_eq!(s("/usr/local"), "/usr/local");
        for keep in [
            r"\\?\C:\a\CON",
            r"\\?\C:\a\nul.txt",
            r"\\?\C:\a\dot.",
            r"\\?\C:\a\space ",
            r"\\?\C:\a/b",
            r"\\?\Volume{1234}\x",
            r"\\?\GLOBALROOT\Device\x",
        ] {
            assert_eq!(s(keep), keep, "{keep}");
        }
        let long = format!(r"\\?\C:\{}", "a".repeat(260));
        assert_eq!(s(&long), long, "too long for a plain path");
    }

    #[test]
    fn canonical_paths_are_plain() {
        let t = tempfile::tempdir().unwrap();
        let c = canonicalize(t.path()).unwrap();
        assert!(!c.to_string_lossy().starts_with(r"\\?\"), "{c:?}");
        assert_eq!(
            fs::canonicalize(&c).unwrap(),
            fs::canonicalize(t.path()).unwrap()
        );
    }
}

// ---- disk space ----

/// `f` with no "insert a disk" dialog for a drive that has none.
pub fn without_disk_dialog<T>(f: impl FnOnce() -> T) -> T {
    #[cfg(windows)]
    let _mode = DiskDialogOff::new();
    f()
}

/// `SEM_FAILCRITICALERRORS` for this thread, until dropped.
#[cfg(windows)]
struct DiskDialogOff(Option<u32>);

#[cfg(windows)]
impl DiskDialogOff {
    fn new() -> Self {
        use windows_sys::Win32::System::Diagnostics::Debug::{
            GetThreadErrorMode, SEM_FAILCRITICALERRORS, SetThreadErrorMode,
        };
        let mut before = 0;
        // SAFETY: a valid out pointer; only this thread's mode changes.
        let ok = unsafe {
            SetThreadErrorMode(GetThreadErrorMode() | SEM_FAILCRITICALERRORS, &mut before)
        };
        DiskDialogOff((ok != 0).then_some(before))
    }
}

#[cfg(windows)]
impl Drop for DiskDialogOff {
    fn drop(&mut self) {
        use windows_sys::Win32::System::Diagnostics::Debug::SetThreadErrorMode;
        if let Some(mode) = self.0 {
            // SAFETY: the old mode is not asked for.
            unsafe { SetThreadErrorMode(mode, std::ptr::null_mut()) };
        }
    }
}

/// `(available to this user, total)` bytes of the filesystem holding
/// `path`. Blocking (a network mount can stall): call off the UI thread.
#[cfg(unix)]
pub fn disk_space(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    // SAFETY: `st` is plain data; statvfs only writes into it.
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: a NUL-terminated path and a valid out pointer.
    if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
        return None;
    }
    let unit = st.f_frsize as u64;
    Some((
        (st.f_bavail as u64).saturating_mul(unit),
        (st.f_blocks as u64).saturating_mul(unit),
    ))
}

#[cfg(windows)]
pub fn disk_space(path: &Path) -> Option<(u64, u64)> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let (mut avail, mut total, mut free) = (0u64, 0u64, 0u64);
    // SAFETY: a NUL-terminated wide path and valid out pointers.
    let ok = without_disk_dialog(|| unsafe {
        GetDiskFreeSpaceExW(wide.as_ptr(), &mut avail, &mut total, &mut free)
    });
    (ok != 0).then_some((avail, total))
}

// ---- POSIX ACLs in transfers ----

/// Whether anything in the tree at `path` (links not followed) has an ACL:
/// a POSIX one on Linux, an extended one on macOS (which can deny what the
/// mode bits allow). Elsewhere `false`. An unreadable entry, or Esc, counts
/// as yes.
pub fn tree_has_posix_acl(path: &Path, cancel: &std::sync::atomic::AtomicBool) -> bool {
    #[cfg(target_os = "macos")]
    {
        use std::sync::atomic::Ordering;
        unsafe extern "C" {
            fn acl_get_link_np(path: *const libc::c_char, ty: libc::c_int) -> *mut libc::c_void;
            fn acl_free(obj: *mut libc::c_void) -> libc::c_int;
        }
        const ACL_TYPE_EXTENDED: libc::c_int = 0x0000_0100;
        let mut todo = vec![path.to_path_buf()];
        while let Some(q) = todo.pop() {
            if cancel.load(Ordering::Relaxed) {
                return true;
            }
            let m = match fs::symlink_metadata(&q) {
                Ok(m) => m,
                // gone: nothing there to send
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(_) => return true,
            };
            if m.file_type().is_symlink() {
                continue;
            }
            let Ok(c) = xattr_sys::cpath(&q) else {
                return true;
            };
            // SAFETY: a NUL-terminated path; a returned ACL is freed once.
            let acl = unsafe { acl_get_link_np(c.as_ptr(), ACL_TYPE_EXTENDED) };
            if !acl.is_null() {
                unsafe { acl_free(acl) };
                return true;
            }
            if io::Error::last_os_error().raw_os_error() != Some(libc::ENOENT) {
                return true;
            }
            if m.is_dir() {
                let stop = || cancel.load(Ordering::Relaxed);
                if !matches!(push_children(&q, &mut todo, &stop), Ok(true)) {
                    return true;
                }
            }
        }
        false
    }
    #[cfg(target_os = "linux")]
    {
        use std::sync::atomic::Ordering;
        let names = [c"system.posix_acl_access", c"system.posix_acl_default"];
        let mut todo = vec![path.to_path_buf()];
        while let Some(q) = todo.pop() {
            if cancel.load(Ordering::Relaxed) {
                return true;
            }
            let m = match fs::symlink_metadata(&q) {
                Ok(m) => m,
                // gone: nothing there to send
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(_) => return true,
            };
            if m.file_type().is_symlink() {
                continue;
            }
            let Ok(c) = xattr_sys::cpath(&q) else {
                return true;
            };
            for n in names {
                match xattr_sys::get(xattr_sys::On::Path(&c), n) {
                    Ok(_) => return true,
                    Err(e) if matches!(e.raw_os_error(), Some(libc::ENODATA | libc::ENOTSUP)) => {}
                    Err(_) => return true,
                }
            }
            if m.is_dir() {
                let stop = || cancel.load(Ordering::Relaxed);
                if !matches!(push_children(&q, &mut todo, &stop), Ok(true)) {
                    return true;
                }
            }
        }
        false
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = (path, cancel);
        false
    }
}

/// Extended attributes macOS adds on its own (download origin, quarantine,
/// sandbox access, last use): losing them in a move loses nothing the user
/// made.
pub(crate) const MAC_ROUTINE_XATTRS: [&str; 6] = [
    "com.apple.provenance",
    "com.apple.quarantine",
    "com.apple.macl",
    "com.apple.lastuseddate#PS",
    "com.apple.metadata:kMDItemWhereFroms",
    "com.apple.metadata:kMDItemDownloadedDate",
];

/// Those macOS adds to symbolic links itself: Finder info that says it is an
/// alias, and system protection. (On a file, Finder info holds its label.)
#[cfg_attr(not(any(target_os = "linux", target_os = "macos")), allow(dead_code))]
const MAC_LINK_XATTRS: [&[u8]; 2] = [b"com.apple.FinderInfo", b"com.apple.rootless"];

/// Whether the extended attribute `name` is something the user made that
/// a plain tar to a server leaves out. macOS (`mac`): anything but the
/// routine ones (resource forks, Finder info and tags included). Linux:
/// the `user.` namespace (ACLs travel by their own plan, `security.` labels
/// belong to the receiving system).
#[cfg_attr(not(any(target_os = "linux", target_os = "macos")), allow(dead_code))]
fn lost_by_tar(mac: bool, name: &[u8]) -> bool {
    if mac {
        !MAC_ROUTINE_XATTRS.iter().any(|r| name == r.as_bytes())
    } else {
        name.starts_with(b"user.")
    }
}

/// Whether `path` is on an exFAT or FAT drive of a Mac, which keeps attributes
/// in `._` files ([`crate::apple_double`]). `false` where it cannot be told.
pub fn on_fat(path: &Path) -> bool {
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::ffi::OsStrExt;
        let Ok(path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
            return false;
        };
        let mut st = std::mem::MaybeUninit::<libc::statfs>::uninit();
        // SAFETY: a terminated path; `st` is written on success.
        if unsafe { libc::statfs(path.as_ptr(), st.as_mut_ptr()) } != 0 {
            return false;
        }
        // SAFETY: filled by the successful call.
        let kind = unsafe { st.assume_init() }.f_fstypename;
        let is = |name: &[u8]| {
            kind.iter()
                .map(|&c| c as u8)
                .take(name.len())
                .eq(name.iter().copied())
        };
        is(b"exfat\0") || is(b"msdos\0")
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = path;
        false
    }
}

/// Whether anything in the tree at `path` (links not followed) carries an
/// extended attribute the local tar to a server drops ([`lost_by_tar`]).
/// `false` off Linux and macOS. An unreadable entry, or Esc, counts as yes,
/// except where it is known to have none ([`crate::apple_double::has_none`]).
pub fn tree_has_lost_xattrs(path: &Path, cancel: &std::sync::atomic::AtomicBool) -> bool {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        use std::sync::atomic::Ordering;
        let mut todo = vec![path.to_path_buf()];
        while let Some(q) = todo.pop() {
            if cancel.load(Ordering::Relaxed) {
                return true;
            }
            let m = match fs::symlink_metadata(&q) {
                Ok(m) => m,
                // gone: nothing there to send
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(_) => return true,
            };
            let Ok(c) = xattr_sys::cpath(&q) else {
                return true;
            };
            match xattr_sys::names(xattr_sys::On::Path(&c)) {
                Ok(names) => {
                    let mac = cfg!(target_os = "macos");
                    let link = m.file_type().is_symlink();
                    let lost =
                        |n: &[u8]| lost_by_tar(mac, n) && !(link && MAC_LINK_XATTRS.contains(&n));
                    if names.iter().any(|n| lost(n.as_bytes())) {
                        return true;
                    }
                }
                Err(e) if xattr_sys::is_unsupported(&e) => {}
                // exFAT: tar sends a `._` file as the plain file it is there
                Err(e) if crate::apple_double::has_none(&q, &e) => {}
                Err(_) => return true,
            }
            if m.is_dir() {
                let stop = || cancel.load(Ordering::Relaxed);
                if !matches!(push_children(&q, &mut todo, &stop), Ok(true)) {
                    return true;
                }
            }
        }
        false
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = (path, cancel);
        false
    }
}

/// Remove group and other permissions from everything in the tree at
/// `path` (links not followed). Nothing to do off unix.
pub fn strip_group_other(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut todo = vec![path.to_path_buf()];
        while let Some(q) = todo.pop() {
            let m = fs::symlink_metadata(&q)?;
            if m.file_type().is_symlink() {
                continue;
            }
            let mode = m.permissions().mode() & 0o7777;
            if mode & 0o077 != 0 {
                fs::set_permissions(&q, fs::Permissions::from_mode(mode & !0o077))?;
            }
            if m.is_dir() {
                for e in fs::read_dir(&q)? {
                    todo.push(e?.path());
                }
            }
        }
        Ok(())
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Ok(())
    }
}

/// A POSIX ACL value giving `uid` read access and the owning group none,
/// as `setfacl -m u:<uid>:r--,g::---` would store it.
#[cfg(all(test, target_os = "linux"))]
pub fn test_acl_value(uid: u32) -> Vec<u8> {
    let undef = u32::MAX;
    // (tag, perm, id): USER_OBJ rw, USER r, GROUP_OBJ none, MASK r, OTHER none
    let entries = [
        (1u16, 6u16, undef),
        (2, 4, uid),
        (4, 0, undef),
        (0x10, 4, undef),
        (0x20, 0, undef),
    ];
    let mut v = 2u32.to_le_bytes().to_vec();
    for (t, p, id) in entries {
        v.extend(t.to_le_bytes());
        v.extend(p.to_le_bytes());
        v.extend(id.to_le_bytes());
    }
    v
}

#[cfg(all(test, target_os = "linux"))]
pub fn set_test_acl(path: &Path) -> io::Result<()> {
    let c = xattr_sys::cpath(path)?;
    xattr_sys::set(
        xattr_sys::On::Path(&c),
        c"system.posix_acl_access",
        &test_acl_value(65534),
    )
}

/// [`set_test_acl`]: `false` when the filesystem has no ACL support
/// (the test then skips); any other failure fails the test.
#[cfg(all(test, target_os = "linux"))]
pub fn try_test_acl(path: &Path) -> bool {
    match set_test_acl(path) {
        Ok(()) => true,
        Err(e) if e.raw_os_error() == Some(libc::ENOTSUP) => false,
        Err(e) => panic!("setting a test ACL on {} failed: {e}", path.display()),
    }
}

/// The access ACL stored on `path`, if any.
#[cfg(all(test, target_os = "linux"))]
pub fn test_acl_of(path: &Path) -> Option<Vec<u8>> {
    let c = xattr_sys::cpath(path).ok()?;
    xattr_sys::get(xattr_sys::On::Path(&c), c"system.posix_acl_access").ok()
}

#[cfg(test)]
mod acl_tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    #[cfg(unix)]
    #[test]
    fn strip_group_other_makes_the_tree_private_and_skips_links() {
        use std::os::unix::fs::PermissionsExt;
        let t = tempfile::tempdir().unwrap();
        let d = t.path().join("d");
        fs::create_dir(&d).unwrap();
        fs::write(d.join("f"), "x").unwrap();
        fs::set_permissions(d.join("f"), fs::Permissions::from_mode(0o4755)).unwrap();
        fs::set_permissions(&d, fs::Permissions::from_mode(0o775)).unwrap();
        let outside = t.path().join("outside");
        fs::write(&outside, "o").unwrap();
        fs::set_permissions(&outside, fs::Permissions::from_mode(0o644)).unwrap();
        std::os::unix::fs::symlink(&outside, d.join("l")).unwrap();
        strip_group_other(&d).unwrap();
        let mode = |p: &Path| fs::symlink_metadata(p).unwrap().permissions().mode() & 0o7777;
        assert_eq!(mode(&d), 0o700);
        assert_eq!(mode(&d.join("f")), 0o4700);
        assert_eq!(mode(&outside), 0o644, "a link's target is left alone");
    }

    #[test]
    fn disk_space_of_a_real_folder_and_a_missing_one() {
        let t = tempfile::tempdir().unwrap();
        let (free, total) = disk_space(t.path()).expect("space");
        assert!(total > 0 && free <= total, "{free} {total}");
        assert_eq!(disk_space(&t.path().join("missing")), None);
    }

    /// macOS: a resource fork or a Finder tag counts, the xattrs macOS adds
    /// on its own do not, a link is not followed, and Esc counts as yes.
    #[cfg(target_os = "macos")]
    #[test]
    fn mac_xattrs_are_found_but_routine_ones_are_not() {
        let no = AtomicBool::new(false);
        let t = tempfile::tempdir().unwrap();
        let d = t.path().join("내 폴더");
        fs::create_dir_all(d.join("sub")).unwrap();
        fs::write(d.join("sub/f"), "x").unwrap();
        assert!(!tree_has_lost_xattrs(&d, &no));
        xattr_set_path(&d.join("sub/f"), "com.apple.quarantine", b"0081;1;x;").unwrap();
        xattr_set_path(&d, "com.apple.provenance", b"\x01").unwrap();
        assert!(!tree_has_lost_xattrs(&d, &no), "routine ones only");
        assert!(tree_has_lost_xattrs(&d, &AtomicBool::new(true)), "Esc");

        let other = t.path().join("other");
        fs::write(&other, "y").unwrap();
        xattr_set_path(&other, "com.apple.ResourceFork", b"fork").unwrap();
        std::os::unix::fs::symlink(&other, d.join("link")).unwrap();
        assert!(!tree_has_lost_xattrs(&d, &no), "links are not followed");
        // but an attribute of the link itself is lost too
        #[cfg(target_os = "macos")]
        {
            let l = t.path().join("only-link");
            std::os::unix::fs::symlink("nowhere", &l).unwrap();
            assert!(!tree_has_lost_xattrs(&l, &no));
            let c = xattr_sys::cpath(&l).unwrap();
            // "this is an alias", which macOS writes itself
            let mut info = [0u8; 32];
            info[8] = 0x80;
            xattr_sys::set(xattr_sys::On::Path(&c), c"com.apple.FinderInfo", &info).unwrap();
            assert!(!tree_has_lost_xattrs(&l, &no));
            xattr_sys::set(xattr_sys::On::Path(&c), c"user.hdir", b"1").unwrap();
            assert!(tree_has_lost_xattrs(&l, &no));
        }
        assert!(tree_has_lost_xattrs(&other, &no));

        xattr_set_path(
            &d.join("sub/f"),
            "com.apple.metadata:_kMDItemUserTags",
            b"t",
        )
        .unwrap();
        assert!(tree_has_lost_xattrs(&d, &no));
        assert!(!tree_has_lost_xattrs(&t.path().join("gone"), &no));
    }

    #[test]
    fn which_xattrs_a_local_copy_must_not_lose() {
        assert!(matters_locally(true, b"com.apple.ResourceFork"));
        assert!(!matters_locally(true, b"com.apple.quarantine"));
        assert!(matters_locally(false, b"user.note"));
        assert!(matters_locally(false, b"system.posix_acl_access"));
        assert!(matters_locally(false, b"system.posix_acl_default"));
        assert!(!matters_locally(false, b"security.selinux"));
        assert!(is_acl_xattr(b"system.posix_acl_access"));
        assert!(!is_acl_xattr(b"user.note"));
    }

    /// A target that holds no xattrs: the ones that matter are reported
    /// lost, routine ones are not.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn xattrs_a_target_cannot_hold_are_reported_lost() {
        let t = tempfile::tempdir().unwrap();
        let (a, b) = (t.path().join("a"), t.path().join("b"));
        fs::write(&a, "x").unwrap();
        fs::write(&b, "").unwrap();
        let mine = if cfg!(target_os = "macos") {
            "com.apple.ResourceFork"
        } else {
            "user.hdir"
        };
        if let Err(e) = xattr_set_path(&a, mine, b"1") {
            assert!(
                matches!(e.raw_os_error(), Some(c) if c == libc::ENOTSUP || c == libc::EOPNOTSUPP),
                "{e}"
            );
            return;
        }
        let ok = copy_xattrs_path(&a, &b);
        assert!(
            ok.lost.is_empty() && ok.err.is_none() && !ok.acl_lost,
            "{ok:?}"
        );
        assert_eq!(
            xattr_get_path(&b, mine).unwrap().as_deref(),
            Some(&b"1"[..])
        );
        let c = t.path().join("c");
        fs::write(&c, "").unwrap();
        let lost = refuse_xattr_writes(|| copy_xattrs_path(&a, &c));
        assert_eq!(lost.lost, vec![mine.to_string()], "{lost:?}");
        assert!(lost.err.is_none() && !lost.acl_lost, "{lost:?}");
    }

    /// macOS: an extended ACL (not an xattr there) is copied, and one the
    /// target cannot take is reported.
    #[cfg(target_os = "macos")]
    #[test]
    fn mac_acls_are_copied_or_reported_lost() {
        let t = tempfile::tempdir().unwrap();
        let (a, b, c) = (t.path().join("a"), t.path().join("b"), t.path().join("c"));
        for p in [&a, &b, &c] {
            fs::write(p, "x").unwrap();
        }
        let st = std::process::Command::new("chmod")
            .args(["+a", "everyone deny read"])
            .arg(&a)
            .status()
            .unwrap();
        assert!(st.success());
        let no = AtomicBool::new(false);
        assert!(!tree_has_posix_acl(&b, &no));
        let ok = copy_xattrs_path(&a, &b);
        assert!(ok.lost.is_empty() && !ok.acl_lost, "{ok:?}");
        assert!(tree_has_posix_acl(&b, &no), "the ACL came along");
        let lost = refuse_xattr_writes(|| copy_xattrs_path(&a, &c));
        assert!(
            lost.acl_lost && lost.lost == vec!["ACL".to_string()],
            "{lost:?}"
        );
        assert!(!tree_has_posix_acl(&c, &no));
    }

    #[test]
    fn which_xattrs_a_plain_tar_loses() {
        assert!(lost_by_tar(true, b"com.apple.ResourceFork"));
        assert!(lost_by_tar(true, b"com.apple.FinderInfo"));
        assert!(lost_by_tar(true, b"user.note"));
        assert!(!lost_by_tar(true, b"com.apple.quarantine"));
        assert!(!lost_by_tar(true, b"com.apple.provenance"));
        // Linux: the user's own namespace; ACLs travel by their own plan,
        // SELinux labels belong to the receiving system
        assert!(lost_by_tar(false, b"user.xdg.origin.url"));
        assert!(!lost_by_tar(false, b"system.posix_acl_access"));
        assert!(!lost_by_tar(false, b"security.selinux"));
    }

    /// Linux: a `user.*` attribute counts (skipped where the filesystem
    /// has none, like some tmpfs).
    #[cfg(target_os = "linux")]
    #[test]
    fn linux_user_xattrs_are_found() {
        let no = AtomicBool::new(false);
        let t = tempfile::tempdir().unwrap();
        let d = t.path().join("d");
        fs::create_dir(&d).unwrap();
        fs::write(d.join("f"), "x").unwrap();
        assert!(!tree_has_lost_xattrs(&d, &no));
        // only a filesystem without xattrs skips; any other error fails
        if let Err(e) = xattr_set_path(&d.join("f"), "user.hdir", b"1") {
            assert!(
                matches!(e.raw_os_error(), Some(c) if c == libc::ENOTSUP || c == libc::EOPNOTSUPP),
                "{e}"
            );
            eprintln!("no xattrs here, skipped");
            return;
        }
        assert!(tree_has_lost_xattrs(&d, &no));
    }

    #[test]
    fn a_plain_tree_has_no_acl() {
        let t = tempfile::tempdir().unwrap();
        fs::create_dir(t.path().join("d")).unwrap();
        fs::write(t.path().join("d/f"), "x").unwrap();
        assert!(!tree_has_posix_acl(
            &t.path().join("d"),
            &AtomicBool::new(false)
        ));
    }

    /// macOS: a deny ACL counts, even on a file that also has an xattr
    /// (which hides the `+` in `ls -l`).
    #[cfg(target_os = "macos")]
    #[test]
    fn a_macos_acl_deep_inside_is_found() {
        let t = tempfile::tempdir().unwrap();
        fs::create_dir_all(t.path().join("d/e")).unwrap();
        let f = t.path().join("d/e/f");
        fs::write(&f, "x").unwrap();
        let run = |args: &[&std::ffi::OsStr]| {
            std::process::Command::new(args[0])
                .args(&args[1..])
                .status()
                .unwrap()
                .success()
        };
        assert!(run(&[
            "xattr".as_ref(),
            "-w".as_ref(),
            "com.hdir.t".as_ref(),
            "v".as_ref(),
            f.as_os_str()
        ]));
        assert!(!tree_has_posix_acl(
            &t.path().join("d"),
            &AtomicBool::new(false)
        ));
        assert!(run(&[
            "chmod".as_ref(),
            "+a".as_ref(),
            "group:staff deny read".as_ref(),
            f.as_os_str()
        ]));
        assert!(tree_has_posix_acl(
            &t.path().join("d"),
            &AtomicBool::new(false)
        ));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn an_acl_deep_inside_is_found() {
        let t = tempfile::tempdir().unwrap();
        fs::create_dir_all(t.path().join("d/e")).unwrap();
        fs::write(t.path().join("d/e/f"), "x").unwrap();
        if !try_test_acl(&t.path().join("d/e/f")) {
            eprintln!("no ACL support here, skipped");
            return;
        }
        assert!(tree_has_posix_acl(
            &t.path().join("d"),
            &AtomicBool::new(false)
        ));
        // cancelled: unknown, so yes
        assert!(tree_has_posix_acl(
            &t.path().join("d"),
            &AtomicBool::new(true)
        ));
    }
}

/// Raise this process's soft limit of open files towards its hard limit
/// (HDIR-267). macOS gives 256 to a program started by launchd or over ssh,
/// which the walkers, the folder watch and the preview workers can use up
/// together: a file that cannot be opened is then skipped, so a search is
/// cut short without saying why. Never lowers it. The new soft limit, or
/// `None` when it was left as it was. Not on Windows (no such limit).
#[cfg(unix)]
pub fn raise_open_file_limit() -> Option<u64> {
    // macOS refuses a soft limit above OPEN_MAX even when the hard one is
    // "unlimited"; 10240 is also its usual kern.maxfilesperproc
    const CAP: u64 = 10240;
    let mut r = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: a plain call with a valid out pointer
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut r) } != 0 {
        return None;
    }
    // (rlim_t is u32 on some 32-bit systems)
    #[allow(clippy::unnecessary_cast)]
    let (soft, hard) = (r.rlim_cur as u64, r.rlim_max as u64);
    let want = hard.min(CAP);
    if soft >= want {
        return None;
    }
    r.rlim_cur = want as libc::rlim_t;
    // SAFETY: as above; a refused value leaves the limit as it was
    (unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &r) } == 0).then_some(want)
}

#[cfg(not(unix))]
pub fn raise_open_file_limit() -> Option<u64> {
    None
}

/// The unit tests run hundreds of tests at once in one process, each with
/// its own temporary folder and walker threads: they get the same raised
/// limit before any of them starts (`cargo test` has no hook for this).
#[cfg(all(test, unix))]
mod raise_for_tests {
    extern "C" fn raise() {
        super::raise_open_file_limit();
    }

    #[used]
    #[cfg_attr(
        target_vendor = "apple",
        unsafe(link_section = "__DATA,__mod_init_func")
    )]
    #[cfg_attr(not(target_vendor = "apple"), unsafe(link_section = ".init_array"))]
    static RAISE: extern "C" fn() = raise;

    #[test]
    fn the_unit_tests_start_with_the_raised_limit() {
        let mut r = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        assert_eq!(unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut r) }, 0);
        #[allow(clippy::unnecessary_cast)]
        let (soft, hard) = (r.rlim_cur as u64, r.rlim_max as u64);
        assert!(soft >= hard.min(1024), "soft {soft}, hard {hard}");
    }
}

#[cfg(test)]
mod disk_dialog_tests {
    use super::without_disk_dialog;

    #[cfg(windows)]
    #[test]
    fn an_empty_drive_asks_for_no_disk_and_the_mode_is_put_back() {
        use windows_sys::Win32::System::Diagnostics::Debug::{
            GetThreadErrorMode, SEM_FAILCRITICALERRORS,
        };
        // SAFETY: no preconditions.
        let mode = || unsafe { GetThreadErrorMode() };
        let before = mode();
        let inside = without_disk_dialog(mode);
        assert_ne!(inside & SEM_FAILCRITICALERRORS, 0);
        assert_eq!(mode(), before);
    }

    #[test]
    fn what_is_run_returns_its_value() {
        assert_eq!(without_disk_dialog(|| 5), 5);
    }
}

/// A program of another owner is not made one of this user's.
#[cfg(all(test, unix))]
#[test]
fn only_a_file_that_was_given_back_keeps_its_special_bits() {
    for (owner, group, mode) in [
        (true, true, 0o6750),
        (false, true, 0o750),
        (false, false, 0o700),
    ] {
        assert_eq!(kept_mode(0o106_750, owner, group), mode);
    }
    assert_eq!(kept_mode(0o100_604, false, false), 0o604);
}

#[cfg(all(test, unix))]
mod name_tests {
    use super::*;

    /// APFS refuses a name that is not UTF-8, so a cut one must stay whole.
    #[test]
    fn a_name_is_never_cut_inside_a_character() {
        use std::os::unix::ffi::{OsStrExt, OsStringExt};
        // composed (3 bytes), decomposed (3 bytes a jamo) and 4 byte ones
        for unit in ["한", "\u{1112}\u{1161}\u{11ab}", "😀", "é", "a"] {
            for before in 0..4 {
                let name = "x".repeat(before) + &unit.repeat(100);
                let cut = truncated_name(OsStr::new(&name), 100);
                let text = cut
                    .to_str()
                    .unwrap_or_else(|| panic!("{unit} {before}: {cut:?}"));
                assert!(name.starts_with(text));
                assert!((97..=100).contains(&text.len()), "{unit}: {}", text.len());
            }
        }
        assert_eq!(truncated_name(OsStr::new("짧은 이름"), 100), "짧은 이름");
        // bytes that are no text (Linux) are kept as they are
        let raw = OsString::from_vec(vec![0xe9; 150]);
        assert_eq!(truncated_name(&raw, 100).as_bytes(), [0xe9; 100]);
        let raw = OsString::from_vec(vec![0x80; 150]);
        assert_eq!(truncated_name(&raw, 100).len(), 97);
    }
}

#[cfg(test)]
mod remove_empty_dir_tests {
    use super::remove_empty_dir;
    use std::{fs, io::ErrorKind};

    #[test]
    fn only_a_folder_with_nothing_in_it_is_removed() {
        let t = tempfile::tempdir().unwrap();
        let d = t.path().join("it's 한");
        let kind = |d: &std::path::Path| remove_empty_dir(d).unwrap_err().kind();
        assert_eq!(kind(&d), ErrorKind::NotFound);
        fs::create_dir(&d).unwrap();
        fs::write(d.join("._x"), "1").unwrap();
        assert_eq!(kind(&d), ErrorKind::DirectoryNotEmpty);
        assert!(d.join("._x").exists());
        fs::remove_file(d.join("._x")).unwrap();
        remove_empty_dir(&d).unwrap();
        assert!(!d.exists());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_folder_that_cannot_be_read_is_not_removed() {
        use std::os::unix::fs::PermissionsExt;
        let t = tempfile::tempdir().unwrap();
        let d = t.path().join("d");
        fs::create_dir(&d).unwrap();
        let mode = |m| fs::set_permissions(&d, fs::Permissions::from_mode(m)).unwrap();
        mode(0o000);
        if fs::read_dir(&d).is_ok() {
            mode(0o755);
            eprintln!("SKIPPED: the folder is readable all the same (root)");
            return;
        }
        let e = remove_empty_dir(&d).unwrap_err();
        mode(0o755);
        assert_eq!(e.kind(), ErrorKind::DirectoryNotEmpty);
        assert!(d.exists());
    }
}
