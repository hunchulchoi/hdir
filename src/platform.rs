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

/// `name` capped to `max` bytes (unix, byte-exact) or characters (windows).
#[cfg(unix)]
pub fn truncated_name(name: &OsStr, max: usize) -> OsString {
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    let b = name.as_bytes();
    OsString::from_vec(b[..b.len().min(max)].to_vec())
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

/// Rename that replaces an existing `to` on purpose.
#[cfg(unix)]
pub fn rename_replace(from: &Path, to: &Path) -> io::Result<()> {
    fs::rename(from, to)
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

/// `path` as an absolute `\\?\` path whatever its length: Win32 then takes
/// every name as it is (no trimming of a trailing `.` or space, no device
/// names like `CON`). `None` for a relative path or one with `.` / `..`.
/// An already verbatim path is returned as it is.
#[cfg(windows)]
pub fn verbatim_form(path: &Path) -> Option<std::path::PathBuf> {
    use std::path::{Component, Prefix};
    let mut comps = path.components();
    let Some(Component::Prefix(prefix)) = comps.next() else {
        return None; // relative
    };
    // OsString all the way: a name that is not valid UTF-16 stays as it is
    let mut out = std::ffi::OsString::new();
    match prefix.kind() {
        Prefix::Disk(d) => out.push(format!(r"\\?\{}:", d as char)),
        Prefix::UNC(server, share) => {
            out.push(r"\\?\UNC\");
            out.push(server);
            out.push(r"\");
            out.push(share);
        }
        Prefix::Verbatim(_) | Prefix::VerbatimDisk(_) | Prefix::VerbatimUNC(..) => {
            return Some(path.to_path_buf());
        }
        Prefix::DeviceNS(_) => return None,
    }
    for c in comps {
        match c {
            Component::RootDir => {}
            Component::Normal(n) => {
                out.push(r"\");
                out.push(n);
            }
            _ => return None,
        }
    }
    Some(out.into())
}

/// `path` in `\\?\` form when it is absolute and too long for `MAX_PATH`
/// (std does this for its own calls, raw Win32 calls must do it themselves).
#[cfg(windows)]
pub fn long_path(path: &Path) -> std::path::PathBuf {
    use std::path::{Component, Prefix};
    const SHORT: usize = 240; // below MAX_PATH (260) with room for a trailing name
    if path.as_os_str().len() < SHORT {
        return path.to_path_buf();
    }
    let mut comps = path.components();
    let Some(Component::Prefix(prefix)) = comps.next() else {
        return path.to_path_buf(); // relative: leave it alone
    };
    let mut out = match prefix.kind() {
        Prefix::Disk(d) => format!(r"\\?\{}:", d as char),
        Prefix::UNC(server, share) => format!(
            r"\\?\UNC\{}\{}",
            server.to_string_lossy(),
            share.to_string_lossy()
        ),
        _ => return path.to_path_buf(), // already verbatim or a device path
    };
    for c in comps {
        match c {
            Component::RootDir => {}
            Component::Normal(n) => {
                out.push('\\');
                out.push_str(&n.to_string_lossy());
            }
            // `.`/`..` are not resolved in verbatim paths: keep the original.
            _ => return path.to_path_buf(),
        }
    }
    out.into()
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

// ---------------------------------------------------------------- stage ACLs

/// SDDL of a protected DACL holding one rule: `sid` with full access, for a
/// folder inherited by what it will hold.
pub fn private_sddl(sid: &str, dir: bool) -> String {
    let inherit = if dir { "OICI" } else { "" };
    format!("D:P(A;{inherit};FA;;;{sid})")
}

/// Raw Win32 pieces of the stage ACLs below.
#[cfg(windows)]
mod winsec {
    use super::{Path, fs, io, long_path, verbatim_form};
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{CloseHandle, ERROR_SUCCESS, HANDLE, LocalFree};
    use windows_sys::Win32::Security::Authorization::{
        ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
        GetSecurityInfo, SDDL_REVISION_1, SE_FILE_OBJECT, SetSecurityInfo,
    };
    use windows_sys::Win32::Security::{
        ACL, ACL_REVISION, DACL_SECURITY_INFORMATION, EqualSid, GetSecurityDescriptorDacl,
        GetTokenInformation, InitializeAcl, OWNER_SECURITY_INFORMATION,
        PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, TOKEN_INFORMATION_CLASS,
        TOKEN_OWNER, TOKEN_QUERY, TOKEN_USER, TokenOwner, TokenUser,
        UNPROTECTED_DACL_SECURITY_INFORMATION,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    pub fn wide(p: &Path) -> Vec<u16> {
        long_path(p).as_os_str().encode_wide().chain([0]).collect()
    }

    fn win32(r: u32) -> io::Error {
        io::Error::from_raw_os_error(r as i32)
    }

    /// Memory from the Win32 allocator, freed on drop.
    pub struct Local(pub *mut c_void);

    impl Drop for Local {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: allocated by a call that documents LocalFree.
                unsafe { LocalFree(self.0) };
            }
        }
    }

    struct Token(HANDLE);

    impl Drop for Token {
        fn drop(&mut self) {
            // SAFETY: opened by OpenProcessToken, closed once.
            unsafe { CloseHandle(self.0) };
        }
    }

    /// Our token's information of `class`, in a buffer aligned for structs
    /// (the SIDs inside point into it).
    fn token_info(class: TOKEN_INFORMATION_CLASS) -> io::Result<Vec<u64>> {
        let mut tok: HANDLE = std::ptr::null_mut();
        // SAFETY: the pseudo handle of this process and a valid out pointer.
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut tok) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let tok = Token(tok);
        let mut need = 0u32;
        // SAFETY: a size query: no buffer.
        unsafe { GetTokenInformation(tok.0, class, std::ptr::null_mut(), 0, &mut need) };
        if need == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut buf = vec![0u64; (need as usize).div_ceil(8)];
        // SAFETY: `buf` holds at least `need` bytes.
        let ok =
            unsafe { GetTokenInformation(tok.0, class, buf.as_mut_ptr().cast(), need, &mut need) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(buf)
    }

    pub fn user_sid_string() -> io::Result<String> {
        let buf = token_info(TokenUser)?;
        // SAFETY: filled by GetTokenInformation(TokenUser); the SID points
        // into `buf`, which outlives the call below.
        let sid = unsafe { (*buf.as_ptr().cast::<TOKEN_USER>()).User.Sid };
        let mut text: *mut u16 = std::ptr::null_mut();
        // SAFETY: a valid SID and out pointer.
        if unsafe { ConvertSidToStringSidW(sid, &mut text) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let text = Local(text.cast());
        // SAFETY: a NUL-terminated string until `text` is dropped.
        let len = (0..).take_while(|&i| unsafe { *text.0.cast::<u16>().add(i) } != 0);
        let units: Vec<u16> = len
            .map(|i| unsafe { *text.0.cast::<u16>().add(i) })
            .collect();
        Ok(String::from_utf16_lossy(&units))
    }

    /// Whether the owner of the open `handle` is the owner our token gives
    /// what it creates.
    pub fn owned_by_default_owner(handle: HANDLE) -> io::Result<bool> {
        let buf = token_info(TokenOwner)?;
        // SAFETY: filled by GetTokenInformation(TokenOwner).
        let mine: PSID = unsafe { (*buf.as_ptr().cast::<TOKEN_OWNER>()).Owner };
        let mut owner: PSID = std::ptr::null_mut();
        let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        // SAFETY: a valid handle and out pointers; `sd` is freed below.
        let r = unsafe {
            GetSecurityInfo(
                handle,
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION,
                &mut owner,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut sd,
            )
        };
        if r != ERROR_SUCCESS {
            return Err(win32(r));
        }
        let _free = Local(sd);
        // SAFETY: both are valid SIDs (`owner` lives inside `sd`).
        Ok(!owner.is_null() && unsafe { EqualSid(owner, mine) } != 0)
    }

    /// A security descriptor built from SDDL text.
    pub fn descriptor(sddl: &str) -> io::Result<Local> {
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
        Ok(Local(sd))
    }

    /// The DACL inside `sd`; never null (a null DACL grants everyone).
    pub fn dacl_of(sd: &Local) -> io::Result<*mut ACL> {
        let (mut present, mut defaulted) = (0, 0);
        let mut dacl: *mut ACL = std::ptr::null_mut();
        // SAFETY: a valid descriptor and out pointers.
        let ok =
            unsafe { GetSecurityDescriptorDacl(sd.0, &mut present, &mut dacl, &mut defaulted) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        if present == 0 || dacl.is_null() {
            return Err(io::Error::from(io::ErrorKind::InvalidData));
        }
        Ok(dacl)
    }

    /// Open `path` itself for changing its DACL, by the verbatim form of its
    /// name (taken as it is) and without following a link. The handle is
    /// what is acted on afterwards, so the name cannot be swapped for a link
    /// in between. `true`: a folder. A link (reparse point) is an error.
    pub fn open_for_dacl(path: &Path) -> io::Result<(fs::File, bool)> {
        use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
            FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
            READ_CONTROL, WRITE_DAC,
        };
        let verbatim =
            verbatim_form(path).ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
        let f = fs::OpenOptions::new()
            .access_mode(WRITE_DAC | READ_CONTROL | FILE_READ_ATTRIBUTES)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(verbatim)?;
        let meta = f.metadata()?;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(io::Error::from(io::ErrorKind::InvalidInput));
        }
        Ok((f, meta.is_dir()))
    }

    /// Replace the DACL of the open `handle` (which also reaches what
    /// inherits from it); `protected`: stop inheriting from its folder,
    /// else inherit.
    pub fn set_dacl(handle: HANDLE, dacl: *const ACL, protected: bool) -> io::Result<()> {
        let info = DACL_SECURITY_INFORMATION
            | if protected {
                PROTECTED_DACL_SECURITY_INFORMATION
            } else {
                UNPROTECTED_DACL_SECURITY_INFORMATION
            };
        // SAFETY: a valid handle and a valid, initialised ACL.
        let r = unsafe {
            SetSecurityInfo(
                handle,
                SE_FILE_OBJECT,
                info,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                dacl,
                std::ptr::null(),
            )
        };
        if r != ERROR_SUCCESS {
            return Err(win32(r));
        }
        Ok(())
    }

    /// An initialised ACL without a single rule: unlike a null DACL it
    /// grants nothing, so it only ever lets the folder's rules in.
    pub fn with_empty_acl<R>(f: impl FnOnce(*const ACL) -> R) -> io::Result<R> {
        let mut buf = [0u32; 2]; // the 8-byte ACL header
        // SAFETY: `buf` is aligned and big enough for an empty ACL.
        let ok = unsafe { InitializeAcl(buf.as_mut_ptr().cast(), 8, ACL_REVISION) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(f(buf.as_ptr().cast()))
    }
}

/// The current user's SID as text (`S-1-5-...`).
#[cfg(windows)]
pub fn current_user_sid() -> io::Result<String> {
    winsec::user_sid_string()
}

/// Create the folder `path` (it must not exist) with a protected DACL that
/// has one rule: the current user, full access, inherited by its content.
/// It is born with that DACL, so nobody gets to open it with wider rights
/// in between.
#[cfg(windows)]
pub fn create_stage_dir(path: &Path) -> io::Result<()> {
    use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
    use windows_sys::Win32::Storage::FileSystem::CreateDirectoryW;
    let sd = winsec::descriptor(&private_sddl(&winsec::user_sid_string()?, true))?;
    let attrs = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: sd.0,
        bInheritHandle: 0,
    };
    let w = winsec::wide(path);
    // SAFETY: a NUL-terminated path and valid attributes (`sd` is alive).
    if unsafe { CreateDirectoryW(w.as_ptr(), &attrs) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// A held handle on a stage folder: while it lives nobody can rename,
/// delete or replace the folder (no `FILE_SHARE_DELETE`). Drop it before
/// removing the folder.
#[cfg(windows)]
pub struct DirGuard(#[allow(dead_code)] fs::File);

/// Hold `path` ([`DirGuard`]). Right after opening, the held folder must be
/// a real folder (not a link) whose owner is the one our token gives what
/// it creates, else it is not the folder we made.
#[cfg(windows)]
pub fn open_stage_guard(path: &Path) -> io::Result<DirGuard> {
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, READ_CONTROL,
    };
    let f = fs::OpenOptions::new()
        .access_mode(FILE_LIST_DIRECTORY | READ_CONTROL | FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let meta = f.metadata()?;
    if !meta.is_dir() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(io::Error::from(io::ErrorKind::PermissionDenied));
    }
    if !winsec::owned_by_default_owner(f.as_raw_handle())? {
        return Err(io::Error::from(io::ErrorKind::PermissionDenied));
    }
    Ok(DirGuard(f))
}

/// Give an existing item (never a link) a protected DACL with only the
/// current user: full access, inherited by what a folder holds.
#[cfg(windows)]
pub fn make_private(path: &Path) -> io::Result<()> {
    use std::os::windows::io::AsRawHandle;
    let (f, dir) = winsec::open_for_dacl(path)?;
    let sd = winsec::descriptor(&private_sddl(&winsec::user_sid_string()?, dir))?;
    winsec::set_dacl(f.as_raw_handle(), winsec::dacl_of(&sd)?, true)
}

/// Re-inherit the rules of `path`'s folder, down its tree (as if it had
/// been created there): its own explicit rules go too. Items below with a
/// protected DACL ([`make_private`]) keep theirs. Never a link. (A rename
/// into a folder keeps the old rules, as explicit and protected ones.)
#[cfg(windows)]
pub fn inherit_from_parent(path: &Path) -> io::Result<()> {
    use std::os::windows::io::AsRawHandle;
    let (f, _) = winsec::open_for_dacl(path)?;
    winsec::with_empty_acl(|acl| winsec::set_dacl(f.as_raw_handle(), acl, false))?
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
    const DEVICES: [&str; 22] = [
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
        "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];
    let odd = |c: &str| {
        let stem = c.split('.').next().unwrap_or(c).trim_end();
        c.ends_with('.') || c.ends_with(' ') || DEVICES.iter().any(|d| d.eq_ignore_ascii_case(stem))
    };
    if plain.chars().count() >= 260 || rest.contains('/') || rest.split('\\').any(odd) {
        return p.to_string();
    }
    plain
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
    let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut avail, &mut total, &mut free) };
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
                let Ok(rd) = fs::read_dir(&q) else {
                    return true;
                };
                for e in rd {
                    let Ok(e) = e else { return true };
                    todo.push(e.path());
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
                let Ok(rd) = fs::read_dir(&q) else {
                    return true;
                };
                for e in rd {
                    let Ok(e) = e else { return true };
                    todo.push(e.path());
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

/// Whether anything in the tree at `path` (links not followed) carries an
/// extended attribute the local tar to a server drops ([`lost_by_tar`]).
/// `false` off Linux and macOS. An unreadable entry, or Esc, counts as yes.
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
            if m.file_type().is_symlink() {
                continue;
            }
            let Ok(c) = xattr_sys::cpath(&q) else {
                return true;
            };
            match xattr_sys::names(xattr_sys::On::Path(&c)) {
                Ok(names) => {
                    let mac = cfg!(target_os = "macos");
                    if names.iter().any(|n| lost_by_tar(mac, n.as_bytes())) {
                        return true;
                    }
                }
                Err(e) if xattr_sys::is_unsupported(&e) => {}
                Err(_) => return true,
            }
            if m.is_dir() {
                let Ok(rd) = fs::read_dir(&q) else {
                    return true;
                };
                for e in rd {
                    let Ok(e) = e else { return true };
                    todo.push(e.path());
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

#[cfg(test)]
mod stage_sddl_tests {
    use super::*;

    #[test]
    fn the_private_rule_is_one_protected_full_access_ace() {
        assert_eq!(
            private_sddl("S-1-5-21-1-2-3-1001", true),
            "D:P(A;OICI;FA;;;S-1-5-21-1-2-3-1001)"
        );
        assert_eq!(
            private_sddl("S-1-5-21-1-2-3-1001", false),
            "D:P(A;;FA;;;S-1-5-21-1-2-3-1001)"
        );
    }
}

/// The DACL of `p` in SDDL (SIDs, not names), for tests.
#[cfg(all(test, windows))]
pub fn test_dacl_sddl(p: &Path) -> String {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Authorization::{
        ConvertSecurityDescriptorToStringSecurityDescriptorW, GetNamedSecurityInfoW,
        SDDL_REVISION_1, SE_FILE_OBJECT,
    };
    use windows_sys::Win32::Security::{DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR};
    let wide: Vec<u16> = p.as_os_str().encode_wide().chain([0]).collect();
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

/// (flags before the first rule, explicit ACEs, inherited ACEs) of an SDDL
/// DACL, each list sorted.
#[cfg(all(test, windows))]
pub fn test_aces(sddl: &str) -> (String, Vec<String>, Vec<String>) {
    let d = sddl.split_once("D:").map_or("", |(_, d)| d);
    let d = d.split_once("S:").map_or(d, |(d, _)| d);
    let flags = d.split('(').next().unwrap_or("").to_string();
    let mut own = Vec::new();
    let mut inherited = Vec::new();
    for ace in d.split('(').skip(1) {
        let ace = format!("({})", ace.trim_end_matches(')'));
        let f = ace.split(';').nth(1).unwrap_or("");
        if f.contains("ID") {
            inherited.push(ace);
        } else {
            own.push(ace);
        }
    }
    own.sort();
    inherited.sort();
    (flags, own, inherited)
}

#[cfg(all(test, windows))]
mod windows_stage_acl_tests {
    use super::*;

    const GUESTS: &str = "*S-1-5-32-546:(OI)(CI)(R)";

    fn icacls(args: &[&str]) {
        let o = std::process::Command::new("icacls")
            .args(args)
            .output()
            .unwrap();
        assert!(o.status.success(), "{o:?}");
    }

    /// A folder that grants Guests (BG) to everything created in it.
    fn shared() -> (tempfile::TempDir, std::path::PathBuf) {
        let t = tempfile::tempdir().unwrap();
        let d = t.path().join("shared 한글");
        fs::create_dir(&d).unwrap();
        icacls(&[d.to_str().unwrap(), "/grant", GUESTS]);
        (t, d)
    }

    fn has_bg(a: &[String]) -> bool {
        a.iter().any(|a| a.ends_with(";;;BG)"))
    }

    #[test]
    fn a_stage_dir_has_one_protected_rule_for_the_current_user() {
        let (_t, d) = shared();
        let sid = current_user_sid().unwrap();
        let st = d.join(".hdir-xfer.a 'b' 한글");
        create_stage_dir(&st).unwrap();
        let (flags, own, inh) = test_aces(&test_dacl_sddl(&st));
        assert!(flags.contains('P'), "protected: {flags}");
        assert_eq!(own, [format!("(A;OICI;FA;;;{sid})")]);
        assert!(inh.is_empty(), "{inh:?}");
        // what lands in it inherits only that
        fs::write(st.join("f"), "x").unwrap();
        fs::create_dir(st.join("sub")).unwrap();
        for n in ["f", "sub"] {
            let (_, own, inh) = test_aces(&test_dacl_sddl(&st.join(n)));
            assert!(own.is_empty(), "{n}: {own:?}");
            assert_eq!(inh.len(), 1, "{n}: {inh:?}");
            assert!(inh[0].contains(&format!(";;;{sid})")), "{inh:?}");
            assert!(!has_bg(&inh));
        }
        // taken names are an error, not a reuse
        let again = create_stage_dir(&st).unwrap_err();
        assert_eq!(again.kind(), io::ErrorKind::AlreadyExists);
    }

    #[test]
    fn the_guard_pins_the_stage_dir_until_dropped() {
        let (_t, d) = shared();
        let st = d.join(".hdir-xfer.g");
        create_stage_dir(&st).unwrap();
        let g = open_stage_guard(&st).unwrap();
        assert!(fs::rename(&st, d.join("moved")).is_err(), "no rename");
        assert!(fs::remove_dir(&st).is_err(), "no delete");
        fs::write(st.join("in"), "x").unwrap(); // content is still writable
        fs::remove_file(st.join("in")).unwrap();
        drop(g);
        fs::rename(&st, d.join("moved")).unwrap();
        fs::remove_dir(d.join("moved")).unwrap();
        assert!(open_stage_guard(&d.join("none")).is_err());
    }

    #[test]
    fn make_private_leaves_only_the_user_and_blocks_inheritance() {
        let (_t, d) = shared();
        let sid = current_user_sid().unwrap();
        let f = d.join("f.txt");
        fs::write(&f, "x").unwrap();
        let dir = d.join("dir");
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("in"), "x").unwrap();
        assert!(has_bg(&test_aces(&test_dacl_sddl(&f)).2), "inherits Guests");
        make_private(&f).unwrap();
        make_private(&dir).unwrap();
        let (flags, own, inh) = test_aces(&test_dacl_sddl(&f));
        assert!(flags.contains('P'), "{flags}");
        assert_eq!(own, [format!("(A;;FA;;;{sid})")]);
        assert!(inh.is_empty(), "{inh:?}");
        let (flags, own, inh) = test_aces(&test_dacl_sddl(&dir));
        assert!(flags.contains('P'), "{flags}");
        assert_eq!(own, [format!("(A;OICI;FA;;;{sid})")]);
        assert!(inh.is_empty(), "{inh:?}");
        // and what is inside follows
        let (_, own, inh) = test_aces(&test_dacl_sddl(&dir.join("in")));
        assert!(own.is_empty() && !has_bg(&inh), "{own:?} {inh:?}");
    }

    #[test]
    fn a_moved_item_inherits_its_new_folder_but_private_parts_stay() {
        let (_t, d) = shared();
        let sid = current_user_sid().unwrap();
        let st = d.join(".hdir-xfer.m");
        create_stage_dir(&st).unwrap();
        let item = st.join("item");
        fs::create_dir_all(item.join("sub")).unwrap();
        fs::write(item.join("a"), "x").unwrap();
        fs::write(item.join("sub/b"), "x").unwrap();
        fs::write(item.join("priv"), "x").unwrap();
        make_private(&item.join("priv")).unwrap();
        let to = d.join("item");
        fs::rename(&item, &to).unwrap();
        // a rename keeps the rules it had: still the stage's, user only
        for n in ["", "a", "sub", "sub/b"] {
            let (_, own, inh) = test_aces(&test_dacl_sddl(&to.join(n)));
            assert!(!has_bg(&own) && !has_bg(&inh), "{n:?}: {own:?} {inh:?}");
        }
        inherit_from_parent(&to).unwrap();
        for n in ["", "a", "sub", "sub/b"] {
            let (flags, _, inh) = test_aces(&test_dacl_sddl(&to.join(n)));
            assert!(has_bg(&inh), "{n:?} gets the folder's Guests: {inh:?}");
            assert!(!flags.contains('P'), "{n:?}: {flags}");
        }
        // the private child keeps its own, protected rule
        let (flags, own, inh) = test_aces(&test_dacl_sddl(&to.join("priv")));
        assert!(flags.contains('P'), "{flags}");
        assert_eq!(own, [format!("(A;;FA;;;{sid})")]);
        assert!(inh.is_empty(), "{inh:?}");
        // links are never followed
        let link = d.join("link");
        if std::os::windows::fs::symlink_file(to.join("a"), &link).is_ok() {
            assert!(make_private(&link).is_err());
            assert!(inherit_from_parent(&link).is_err());
        }
    }

    #[test]
    fn names_are_taken_as_they_are_not_trimmed_or_read_as_devices() {
        let (_t, d) = shared();
        let foo = d.join("foo");
        fs::write(&foo, "x").unwrap();
        let before = test_dacl_sddl(&foo);
        // a plain path would reach `foo` (or a device) for each of these
        for odd in ["foo.", "foo ", "foo. .", "CON", "NUL"] {
            assert!(make_private(&d.join(odd)).is_err(), "{odd:?}");
            assert!(inherit_from_parent(&d.join(odd)).is_err(), "{odd:?}");
        }
        assert_eq!(test_dacl_sddl(&foo), before, "foo was left alone");
        assert!(make_private(Path::new("foo")).is_err(), "relative");
        assert!(make_private(&d.join("a").join("..").join("foo")).is_err());
        make_private(&foo).unwrap();
        assert_ne!(test_dacl_sddl(&foo), before);
    }

    fn junction(link: &Path, target: &Path) -> bool {
        std::process::Command::new("cmd")
            .arg("/C")
            .arg("mklink")
            .arg("/J")
            .arg(link)
            .arg(target)
            .output()
            .is_ok_and(|o| o.status.success())
    }

    #[test]
    fn a_junction_inside_or_at_the_top_is_never_followed() {
        let (_t, d) = shared();
        let outside = d.join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("f"), "x").unwrap();
        let item = d.join("item");
        fs::create_dir(&item).unwrap();
        let link = item.join("link");
        assert!(junction(&link, &outside), "mklink /J");
        let before = (test_dacl_sddl(&outside), test_dacl_sddl(&outside.join("f")));
        // make the outside folder differ from what `item` would hand out
        make_private(&outside).unwrap();
        let before = (before, test_dacl_sddl(&outside));
        inherit_from_parent(&item).unwrap();
        assert_eq!(
            test_dacl_sddl(&outside),
            before.1,
            "the target of a link below is not touched"
        );
        // a link as the item itself
        assert!(inherit_from_parent(&link).is_err());
        assert!(make_private(&link).is_err());
        assert_eq!(test_dacl_sddl(&outside), before.1);
        drop(before);
        fs::remove_dir(&link).unwrap(); // the junction only
        assert!(outside.join("f").exists());
    }
}
