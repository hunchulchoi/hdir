//! Permissions, ownership, and symbolic-link operations (HDIR-190):
//! `chmod`, quick `+x` toggle, `chown`, and `ln -s`.
//!
//! Pure capability detection, mode/owner parsing, and local Unix execution
//! (never following symlinks: folders are walked through open fds, items
//! changed by name in them with `AT_SYMLINK_NOFOLLOW`). Remote command construction lives in
//! [`crate::remote`] and execution in [`crate::remote_ops`].
//!
//! A recursive change opens each folder, checks that it is the one it
//! looked at and changes it through that fd. What is left open:
//! - Anything that is not opened (a file, a link, the items of
//!   [`local_toggle_exec`]) is changed by name in the opened folder, so
//!   someone with write access to that folder can put another of its items
//!   under the name in between. A link is still never followed.
//! - A folder a non-root user may not read can't be opened for reading
//!   before it is changed. Linux changes it through an `O_PATH` fd after
//!   checking it, and macOS through an `O_SEARCH` fd when its owner may
//!   search it. It is changed by name on macOS when it has no owner `x`,
//!   on Linux without `/proc` (a mode), and on other Unixes: another
//!   folder put under the name in the same parent can then get the change.
//!   For a chosen (top-level) item that parent is the folder it is in,
//!   outside the chosen tree. The folder is checked again only when the
//!   new mode lets it be opened, and the change has been made by then.
//! - [`put_back`] (the journal's undo) on macOS and other Unixes looks at an
//!   item and changes it by name: the same window as Ctrl+Z has.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
#[cfg(unix)]
use std::sync::atomic::Ordering;

/// Operating system of the active panel's target filesystem.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanelTargetOs {
    Unix,
    Windows,
}

/// Capabilities supported on a panel target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TargetCaps {
    pub chmod: bool,
    pub chown: bool,
    pub symlink: bool,
}

/// Determine the target OS of a panel given the local host OS and whether the
/// panel is connected to a remote SSH host.
pub fn target_os(local_is_windows: bool, is_remote: bool) -> PanelTargetOs {
    if is_remote || !local_is_windows {
        PanelTargetOs::Unix
    } else {
        PanelTargetOs::Windows
    }
}

/// Capabilities available for `os`.
/// Windows local panels hide `chmod`, `chown`, and `ln -s`; remote Unix SSH
/// panels connected from Windows enable all three.
pub fn capabilities(os: PanelTargetOs) -> TargetCaps {
    match os {
        PanelTargetOs::Unix => TargetCaps {
            chmod: true,
            chown: true,
            symlink: true,
        },
        PanelTargetOs::Windows => TargetCaps {
            chmod: false,
            chown: false,
            symlink: false,
        },
    }
}

/// Convenience helper for the current host and panel location.
/// Archives are read-only (all false); search result lists cannot create symlinks.
pub fn panel_caps(location: &crate::vfs::Location) -> TargetCaps {
    if location.is_archive() {
        return TargetCaps {
            chmod: false,
            chown: false,
            symlink: false,
        };
    }
    let mut caps = capabilities(target_os(cfg!(windows), location.is_remote()));
    if location.is_list() {
        caps.symlink = false;
    }
    caps
}

/// Result of a batch permission or ownership operation.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BatchReport {
    pub changed: usize,
    pub failed: Vec<(PathBuf, String)>,
    pub cancelled: bool,
}

impl BatchReport {
    /// Format a concise status-line summary.
    pub fn summary(&self, verb_ko: &str, verb_en: &str) -> String {
        let ok = self.changed;
        let fail = self.failed.len();
        if self.cancelled {
            if fail > 0 {
                let first = &self.failed[0].1;
                crate::tr!(
                    "{verb_ko} 취소됨 ({ok}개 변경, {fail}개 실패: {first})",
                    "{verb_en} cancelled ({ok} changed, {fail} failed: {first})"
                )
            } else {
                crate::tr!(
                    "{verb_ko} 취소됨 ({ok}개 변경)",
                    "{verb_en} cancelled after {ok} item(s)"
                )
            }
        } else if fail > 0 {
            let first = &self.failed[0].1;
            crate::tr!(
                "{verb_ko}: {ok}개 변경, {fail}개 실패: {first}",
                "{verb_en}: {ok} changed, {fail} failed: {first}"
            )
        } else {
            crate::tr!("{verb_ko} 완료 ({ok}개)", "{verb_en} done ({ok} item(s))")
        }
    }
}

/// Parsed `chmod` input: target permission bits and optional recursion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChmodSpec {
    pub mode: u32,
    pub recursive: bool,
}

/// Toggle all execute bits (`0o111`) on `current`: if any execute bit is set,
/// clear all three; otherwise set all three. Preserves the other 9+3 mode bits.
pub fn toggle_exec_mode(current: u32) -> u32 {
    let base = current & 0o7777;
    if (base & 0o111) != 0 {
        base & !0o111
    } else {
        base | 0o111
    }
}

/// Parse a 9-character symbolic permission string such as `rwxr-xr-x`.
fn parse_rwx(s: &str) -> Option<u32> {
    let b = s.as_bytes();
    if b.len() != 9 {
        return None;
    }
    let mut mode = 0u32;
    for group in 0..3 {
        let shift = (2 - group) * 3;
        let base = group * 3;
        match b[base] {
            b'r' => mode |= 4 << shift,
            b'-' => {}
            _ => return None,
        }
        match b[base + 1] {
            b'w' => mode |= 2 << shift,
            b'-' => {}
            _ => return None,
        }
        match b[base + 2] {
            b'x' => mode |= 1 << shift,
            b'-' => {}
            _ => return None,
        }
    }
    Some(mode)
}

/// setuid, setgid and sticky are not set on a whole tree.
fn refuse_recursive_special_bits(mode: u32, recursive: bool) -> Result<(), String> {
    if recursive && (mode & 0o7000) != 0 {
        return Err(crate::i18n::t(
            "재귀(-R) chmod에서는 특수 비트(setuid/setgid/sticky)를 설정할 수 없음",
            "Special bits (setuid/setgid/sticky) are refused with recursive (-R) chmod",
        )
        .to_string());
    }
    Ok(())
}

/// Parse user input for `chmod`:
/// - 3- or 4-digit octal (`755`, `0644`, `4755`)
/// - 9-char `rwx` string (`rwxr-xr-x`)
/// - Optional `-R` flag before or after the mode (`755 -R`, `-R 644`)
pub fn parse_chmod_input(input: &str) -> Result<ChmodSpec, String> {
    let tokens: Vec<&str> = input.split_ascii_whitespace().collect();
    if tokens.is_empty() || tokens.len() > 2 {
        return Err(crate::i18n::t(
            "권한 형식 오류 (예: 755, 0644, rwxr-xr-x, 755 -R)",
            "Invalid mode (e.g. 755, 0644, rwxr-xr-x, 755 -R)",
        )
        .to_string());
    }
    let mut recursive = false;
    let mut mode_tok = None;
    for tok in tokens {
        if tok == "-R" || tok == "-r" {
            if recursive {
                return Err(crate::i18n::t("중복된 -R 옵션", "Duplicate -R flag").to_string());
            }
            recursive = true;
        } else if mode_tok.is_none() {
            mode_tok = Some(tok);
        } else {
            return Err(crate::i18n::t(
                "권한 형식 오류 (예: 755, 0644, rwxr-xr-x, 755 -R)",
                "Invalid mode (e.g. 755, 0644, rwxr-xr-x, 755 -R)",
            )
            .to_string());
        }
    }
    let Some(tok) = mode_tok else {
        return Err(crate::i18n::t("권한 값이 비어 있음", "Mode is empty").to_string());
    };
    if let Some(m) = parse_rwx(tok) {
        return Ok(ChmodSpec { mode: m, recursive });
    }
    if (3..=4).contains(&tok.len()) && tok.bytes().all(|b| (b'0'..=b'7').contains(&b)) {
        let mode = u32::from_str_radix(tok, 8).map_err(|e| e.to_string())?;
        refuse_recursive_special_bits(mode, recursive)?;
        return Ok(ChmodSpec { mode, recursive });
    }
    Err(crate::tr!(
        "올바르지 않은 권한 값: {tok} (예: 755, 0644, rwxr-xr-x)",
        "Invalid permission mode: {tok} (e.g. 755, 0644, rwxr-xr-x)"
    ))
}

/// Parsed `chown` input: optional user, optional group, optional `-R`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChownSpec {
    pub user: Option<String>,
    pub group: Option<String>,
    pub recursive: bool,
}

impl ChownSpec {
    /// Format as a POSIX `chown` owner[:group] argument.
    pub fn to_arg(&self) -> String {
        match (&self.user, &self.group) {
            (Some(u), Some(g)) => format!("{u}:{g}"),
            (Some(u), None) => u.clone(),
            (None, Some(g)) => format!(":{g}"),
            (None, None) => String::new(),
        }
    }
}

fn valid_ident(s: &str) -> bool {
    !s.is_empty()
        && !s.starts_with('-')
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'$'))
}

/// Parse user input for `chown`: `user`, `user:group`, `:group`, with optional `-R`.
pub fn parse_chown_input(input: &str) -> Result<ChownSpec, String> {
    let tokens: Vec<&str> = input.split_ascii_whitespace().collect();
    if tokens.is_empty() || tokens.len() > 2 {
        return Err(crate::i18n::t(
            "소유자 형식 오류 (예: user, user:group, :group, user:group -R)",
            "Invalid owner (e.g. user, user:group, :group, user:group -R)",
        )
        .to_string());
    }
    let mut recursive = false;
    let mut spec_tok = None;
    for tok in tokens {
        if tok == "-R" {
            if recursive {
                return Err(crate::i18n::t("중복된 -R 옵션", "Duplicate -R flag").to_string());
            }
            recursive = true;
        } else if spec_tok.is_none() {
            spec_tok = Some(tok);
        } else {
            return Err(crate::i18n::t(
                "소유자 형식 오류 (예: user, user:group, :group, user:group -R)",
                "Invalid owner (e.g. user, user:group, :group, user:group -R)",
            )
            .to_string());
        }
    }
    let Some(tok) = spec_tok else {
        return Err(crate::i18n::t("소유자 값이 비어 있음", "Owner is empty").to_string());
    };
    let (user, group) = match tok.split_once(':') {
        Some((u, g)) => {
            if g.contains(':') {
                return Err(crate::tr!(
                    "잘못된 소유자 형식: {tok}",
                    "Invalid owner spec: {tok}"
                ));
            }
            let u = (!u.is_empty()).then_some(u);
            let g = (!g.is_empty()).then_some(g);
            (u, g)
        }
        None => (Some(tok), None),
    };
    if user.is_none() && group.is_none() {
        return Err(crate::tr!(
            "잘못된 소유자 형식: {tok}",
            "Invalid owner spec: {tok}"
        ));
    }
    if let Some(u) = user
        && !valid_ident(u)
    {
        return Err(crate::tr!(
            "잘못된 사용자 이름: {u}",
            "Invalid user name: {u}"
        ));
    }
    if let Some(g) = group
        && !valid_ident(g)
    {
        return Err(crate::tr!(
            "잘못된 그룹 이름: {g}",
            "Invalid group name: {g}"
        ));
    }
    Ok(ChownSpec {
        user: user.map(str::to_owned),
        group: group.map(str::to_owned),
        recursive,
    })
}

/// Validate a symlink's link name (must be a single safe child name).
pub fn validate_link_name(name: &str) -> Result<(), String> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains('/')
        || name.contains('\\')
        || name.contains('\0')
        || name.chars().any(|c| c.is_control())
    {
        return Err(crate::tr!(
            "잘못된 링크 이름: {name}",
            "Invalid link name: {name}"
        ));
    }
    Ok(())
}

// ------------------------------------------------------------ local execution

/// Changes applied through open folders (Unix): every folder is entered
/// with `openat(O_NOFOLLOW)` and every item changed by name in the folder
/// that was opened (`fchmodat` / `fchownat` with `AT_SYMLINK_NOFOLLOW`),
/// so a folder swapped for a link while the tree is walked cannot lead
/// out of it.
#[cfg(unix)]
mod by_fd {
    use super::BatchReport;
    use crate::permdel::by_fd::{
        check, cstr, id, is_dir, names, open_child, open_parent, stat_at, stat_fd,
    };
    use std::ffi::CStr;
    use std::io;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, Ordering};

    /// How many folder levels a recursive change goes down. Each holds an
    /// open folder, so a low limit of open files (macOS: 256) ends a deep
    /// walk sooner; both are reported. Mount points are crossed, as
    /// `chmod -R` does.
    pub const MAX_DEPTH: usize = 512;

    #[derive(Clone, Copy)]
    pub enum Change {
        Mode(u32),
        /// `uid_t::MAX` / `gid_t::MAX`: left as it is.
        Owner(libc::uid_t, libc::gid_t),
    }

    pub fn is_link(st: &libc::stat) -> bool {
        st.st_mode & libc::S_IFMT == libc::S_IFLNK
    }

    /// Change `name` in `dir` itself, never through a link.
    pub fn change_at(dir: &OwnedFd, name: &CStr, change: Change) -> io::Result<()> {
        let r = change_nofollow(dir, name, change);
        let Change::Mode(mode) = change else {
            return r;
        };
        match r.as_ref().map_err(io::Error::raw_os_error) {
            // a C library that has no link-refusing chmod (glibc before
            // 2.32), or that needs /proc for it
            Err(Some(e)) if [libc::ENOTSUP, libc::EOPNOTSUPP, libc::EINVAL].contains(&e) => {
                chmod_fallback(dir, name, mode)
            }
            _ => r,
        }
    }

    /// `chmod` of `name` where the C library has none that refuses links.
    /// The item is opened (never through a link) and changed as what was
    /// opened; one that can not be is refused.
    pub fn chmod_fallback(dir: &OwnedFd, name: &CStr, mode: u32) -> io::Result<()> {
        #[cfg(target_os = "linux")]
        match chmod_by_proc(dir, name, mode) {
            // no /proc here
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            r => return r,
        }
        chmod_opened(dir, name, mode)
    }

    fn open_at(dir: &OwnedFd, name: &CStr, flags: libc::c_int) -> io::Result<OwnedFd> {
        // SAFETY: a live fd and a valid C string
        let fd = check(unsafe {
            libc::openat(
                dir.as_raw_fd(),
                name.as_ptr(),
                flags | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        })?;
        // SAFETY: a fresh fd that nothing else owns
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }

    fn refused() -> io::Error {
        io::Error::other(crate::i18n::t(
            "이 시스템에서는 링크를 따라가지 않고 바꿀 수 없음",
            "it cannot be changed here without the risk of following a link",
        ))
    }

    /// Through `/proc/self/fd`: works for any kind of file, readable or not
    /// (`O_PATH` opens nothing).
    #[cfg(target_os = "linux")]
    fn chmod_by_proc(dir: &OwnedFd, name: &CStr, mode: u32) -> io::Result<()> {
        let fd = open_at(dir, name, libc::O_PATH)?;
        if is_link(&stat_fd(&fd)?) {
            return Err(refused());
        }
        chmod_proc_fd(&fd, mode)
    }

    #[cfg(target_os = "linux")]
    fn chmod_proc_fd(fd: &OwnedFd, mode: u32) -> io::Result<()> {
        let p = cstr(format!("/proc/self/fd/{}", fd.as_raw_fd()).as_bytes())?;
        // SAFETY: a valid C string
        check(unsafe { libc::chmod(p.as_ptr(), mode as libc::mode_t) }).map(drop)
    }

    /// Change the folder `st` that can not be opened for reading. An
    /// `O_PATH` fd needs no permission on it, so what is changed is checked.
    #[cfg(target_os = "linux")]
    fn change_unopened(
        dir: &OwnedFd,
        name: &CStr,
        st: &libc::stat,
        change: Change,
    ) -> io::Result<()> {
        let fd = open_at(dir, name, libc::O_PATH)?;
        if id(&stat_fd(&fd)?) != id(st) {
            return Err(swapped());
        }
        change_held(&fd, dir, name, change)
    }

    /// Change what the `O_PATH` fd `fd` holds, opened as `name` in `dir`.
    #[cfg(target_os = "linux")]
    fn change_held(fd: &OwnedFd, dir: &OwnedFd, name: &CStr, change: Change) -> io::Result<()> {
        match change {
            Change::Mode(m) => match chmod_proc_fd(fd, m) {
                // no /proc here
                Err(e) if e.kind() == io::ErrorKind::NotFound => change_at(dir, name, change),
                r => r,
            },
            // SAFETY: a live fd and a valid C string
            Change::Owner(u, g) => check(unsafe {
                libc::fchownat(fd.as_raw_fd(), c"".as_ptr(), u, g, libc::AT_EMPTY_PATH)
            })
            .map(drop),
        }
    }

    /// Change the folder that can not be opened for reading. macOS opens
    /// one that may be searched and checks it; else it is changed by name,
    /// never through a link.
    #[cfg(not(target_os = "linux"))]
    fn change_unopened(
        dir: &OwnedFd,
        name: &CStr,
        st: &libc::stat,
        change: Change,
    ) -> io::Result<()> {
        #[cfg(target_os = "macos")]
        match open_at(dir, name, libc::O_SEARCH | libc::O_DIRECTORY) {
            Ok(fd) if id(&stat_fd(&fd)?) != id(st) => return Err(swapped()),
            Ok(fd) => return change_fd(&fd, change),
            // without owner x there is no opening it at all
            Err(e)
                if e.kind() == io::ErrorKind::PermissionDenied
                    && st.st_mode & libc::S_IXUSR == 0 => {}
            Err(e) => return Err(e),
        }
        #[cfg(not(target_os = "macos"))]
        let _ = st;
        change_at(dir, name, change)
    }

    fn swapped() -> io::Error {
        io::Error::other(crate::i18n::t(
            "다루는 중에 폴더가 바뀜",
            "the folder changed while it was handled",
        ))
    }

    /// The folder `name` in `dir`, refused when it is not the one `st` is.
    fn open_checked(dir: &OwnedFd, name: &CStr, st: &libc::stat) -> io::Result<OwnedFd> {
        let fd = open_child(dir, name)?;
        if id(&stat_fd(&fd)?) != id(st) {
            return Err(swapped());
        }
        Ok(fd)
    }

    /// Opened for reading, for files and folders only: opening a device or
    /// a FIFO can do something by itself.
    pub fn chmod_opened(dir: &OwnedFd, name: &CStr, mode: u32) -> io::Result<()> {
        let plain = |st: &libc::stat| is_dir(st) || st.st_mode & libc::S_IFMT == libc::S_IFREG;
        if !plain(&stat_at(dir, name)?) {
            return Err(refused());
        }
        let fd = open_at(
            dir,
            name,
            libc::O_RDONLY | libc::O_NONBLOCK | libc::O_NOCTTY,
        )?;
        if !plain(&stat_fd(&fd)?) {
            return Err(refused());
        }
        change_fd(&fd, Change::Mode(mode))
    }

    fn change_nofollow(dir: &OwnedFd, name: &CStr, change: Change) -> io::Result<()> {
        // SAFETY: a live fd and a valid C string
        check(unsafe {
            match change {
                Change::Mode(m) => libc::fchmodat(
                    dir.as_raw_fd(),
                    name.as_ptr(),
                    m as libc::mode_t,
                    libc::AT_SYMLINK_NOFOLLOW,
                ),
                Change::Owner(u, g) => libc::fchownat(
                    dir.as_raw_fd(),
                    name.as_ptr(),
                    u,
                    g,
                    libc::AT_SYMLINK_NOFOLLOW,
                ),
            }
        })
        .map(drop)
    }

    /// See [`super::put_back`].
    pub fn put_back(
        path: &Path,
        expect: (u64, u64),
        back: super::PutBack,
        meddle: impl FnOnce(),
    ) -> io::Result<()> {
        let (parent, name) = split(path)?;
        let dir = open_parent(parent)?;
        // Linux: one handle to look at and to change
        #[cfg(target_os = "linux")]
        let held = open_at(&dir, &name, libc::O_PATH)?;
        #[cfg(target_os = "linux")]
        let st = stat_fd(&held)?;
        #[cfg(not(target_os = "linux"))]
        let st = stat_at(&dir, &name)?;
        #[allow(clippy::useless_conversion)] // u16 on macOS
        let mode = u32::from(st.st_mode) & 0o7777;
        let found = id(&st);
        let (same, change) = match back {
            super::PutBack::Mode { now, was, .. } => {
                (!is_link(&st) && mode == now, Change::Mode(was))
            }
            super::PutBack::Owner { now, was } => {
                ((st.st_uid, st.st_gid) == now, Change::Owner(was.0, was.1))
            }
        };
        if (found.0, found.1) != expect || !same {
            return Err(io::Error::other(crate::i18n::t(
                "그 뒤에 바뀜",
                "changed after the operation",
            )));
        }
        // (they run a file as another: only on what has not been touched)
        if let super::PutBack::Mode { was, times, .. } = back
            && was & 0o6000 != 0
            && (times.is_none() || times != times_of(&st))
        {
            return Err(io::Error::other(crate::journal_undo::Why::SetId.text()));
        }
        meddle();
        #[cfg(target_os = "linux")]
        return change_held(&held, &dir, &name, change);
        #[cfg(not(target_os = "linux"))]
        change_at(&dir, &name, change)
    }

    /// When it was modified and its status changed, in unix nanoseconds.
    #[allow(clippy::unnecessary_cast)] // not 64 bits everywhere
    fn times_of(st: &libc::stat) -> Option<(i64, i64)> {
        let nanos = |s: i64, n: i64| s.checked_mul(1_000_000_000)?.checked_add(n);
        Some((
            nanos(st.st_mtime as i64, st.st_mtime_nsec as i64)?,
            nanos(st.st_ctime as i64, st.st_ctime_nsec as i64)?,
        ))
    }

    /// Flip the execute bits of `path` (not a link: `Ok(false)`).
    pub fn toggle_exec(path: &Path) -> io::Result<bool> {
        let (parent, name) = split(path)?;
        let dir = open_parent(parent)?;
        let st = stat_at(&dir, &name)?;
        if is_link(&st) {
            return Ok(false);
        }
        #[allow(clippy::useless_conversion)] // u16 on macOS
        let next = super::toggle_exec_mode(u32::from(st.st_mode));
        change_at(&dir, &name, Change::Mode(next)).map(|()| true)
    }

    /// The folder `path` is in (`.` for a bare name) and its own name.
    fn split(path: &Path) -> io::Result<(&Path, std::ffi::CString)> {
        let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
            return Err(io::Error::other(crate::i18n::t(
                "바꿀 수 없는 경로",
                "not a path that can be changed",
            )));
        };
        let parent = if parent.as_os_str().is_empty() {
            Path::new(".")
        } else {
            parent
        };
        Ok((parent, cstr(name.as_bytes())?))
    }

    /// Change the folder that `fd` is.
    fn change_fd(fd: &OwnedFd, change: Change) -> io::Result<()> {
        // SAFETY: a live fd
        check(unsafe {
            match change {
                Change::Mode(m) => libc::fchmod(fd.as_raw_fd(), m as libc::mode_t),
                Change::Owner(u, g) => libc::fchown(fd.as_raw_fd(), u, g),
            }
        })
        .map(drop)
    }

    fn contents_left(e: io::Error) -> String {
        crate::tr!(
            "폴더는 바뀌었지만 안의 내용은 바뀌지 않음: {e}",
            "the folder was changed but its contents were not changed: {e}"
        )
    }

    /// What a folder counts as, from its own change and the listing of it.
    pub fn outcome(own: io::Result<()>, listed: io::Result<()>) -> Result<(), String> {
        match (own, listed) {
            (Ok(()), Ok(())) => Ok(()),
            (Ok(()), Err(e)) => Err(contents_left(e)),
            (Err(e), Ok(())) => Err(e.to_string()),
            (Err(e), Err(listing)) => Err(format!("{e}; {listing}")),
        }
    }

    /// One walk: its settings, what it reports, and a hook a test uses to
    /// change the tree just before an item is handled.
    pub struct Walk<'a> {
        pub change: Change,
        pub recursive: bool,
        pub cancel: &'a AtomicBool,
        pub report: &'a mut BatchReport,
        pub max_depth: usize,
        pub before: &'a dyn Fn(&Path),
        /// A test's hook between the look at a folder and its opening.
        pub looked: &'a dyn Fn(&Path),
    }

    impl Walk<'_> {
        fn fail(&mut self, path: &Path, e: impl std::fmt::Display) {
            self.report
                .failed
                .push((path.to_path_buf(), format!("{}: {e}", path.display())));
        }

        fn stopped(&mut self) -> bool {
            if self.cancel.load(Ordering::Relaxed) {
                self.report.cancelled = true;
            }
            self.report.cancelled
        }

        /// A path the user chose: its own folder is opened (as written) and
        /// the item handled in it.
        pub fn top(&mut self, path: &Path) {
            let (parent, name) = match split(path) {
                Ok(v) => v,
                Err(e) => return self.fail(path, e),
            };
            match open_parent(parent) {
                Ok(dir) => self.item(&dir, &name, path, self.max_depth),
                Err(e) => self.fail(path, e),
            }
        }

        fn item(&mut self, dir: &OwnedFd, name: &CStr, path: &Path, depth: usize) {
            if self.stopped() {
                return;
            }
            (self.before)(path);
            let st = match stat_at(dir, name) {
                Ok(st) => st,
                Err(e) => return self.fail(path, e),
            };
            if is_link(&st) {
                // a mode change skips links; an owner change is of the link
                if let Change::Owner(..) = self.change {
                    self.apply(dir, name, path);
                }
                return;
            }
            if !(self.recursive && is_dir(&st)) {
                return self.apply(dir, name, path);
            }
            self.folder(dir, name, path, depth, &st);
        }

        /// The owner (as `chown -R`) and a mode that lets the owner in
        /// (`u+rx`) are set before the contents are read; any other mode
        /// after them, so that taking away `x` does not lock the walk out.
        fn changes_first(&self) -> bool {
            match self.change {
                Change::Owner(..) => true,
                Change::Mode(m) => m & 0o500 == 0o500,
            }
        }

        /// A folder of a recursive change. It is counted once: as changed,
        /// or as failed when it or its contents could not be reached.
        fn folder(
            &mut self,
            dir: &OwnedFd,
            name: &CStr,
            path: &Path,
            depth: usize,
            st: &libc::stat,
        ) {
            // too deep: reported and left as it is
            if depth == 0 {
                return self.fail(
                    path,
                    crate::tr!(
                        "폴더가 너무 깊음 ({} 단계 넘음)",
                        "the folders go too deep (more than {} levels)",
                        MAX_DEPTH
                    ),
                );
            }
            (self.looked)(path);
            match open_checked(dir, name, st) {
                Ok(sub) => {
                    let done = self.changes_first().then(|| change_fd(&sub, self.change));
                    self.contents(&sub, path, depth, done);
                }
                // SAFETY: no arguments, cannot fail
                Err(e)
                    if e.kind() == io::ErrorKind::PermissionDenied
                        && unsafe { libc::geteuid() } != 0 =>
                {
                    self.shut_folder(dir, name, path, depth, st, e);
                }
                Err(e) => self.fail(path, e),
            }
        }

        /// A folder that may not be read: changed without being opened,
        /// then opened if that change lets the walk in.
        fn shut_folder(
            &mut self,
            dir: &OwnedFd,
            name: &CStr,
            path: &Path,
            depth: usize,
            st: &libc::stat,
            shut: io::Error,
        ) {
            if let Err(e) = change_unopened(dir, name, st, self.change) {
                return self.fail(path, e);
            }
            let opened = if self.changes_first() {
                open_checked(dir, name, st)
            } else {
                Err(shut)
            };
            match opened {
                Ok(sub) => self.contents(&sub, path, depth, Some(Ok(()))),
                Err(e) => self.fail_contents(path, e),
            }
        }

        /// Walk the opened folder `sub`. `done` is the result of its own
        /// change when that was made first; else it is made here, after.
        fn contents(
            &mut self,
            sub: &OwnedFd,
            path: &Path,
            depth: usize,
            done: Option<io::Result<()>>,
        ) {
            let listed = names(sub).map(|list| {
                for n in list {
                    if self.stopped() {
                        break;
                    }
                    let p = path.join(std::ffi::OsStr::from_bytes(n.to_bytes()));
                    self.item(sub, &n, &p, depth - 1);
                }
            });
            // cancelled during the last item is still cancelled
            let stopped = self.stopped();
            let own = match done {
                Some(r) => r,
                None if stopped => {
                    return self.fail(
                        path,
                        crate::i18n::t("취소되어 바뀌지 않음", "not changed because of the cancel"),
                    );
                }
                None => change_fd(sub, self.change),
            };
            match outcome(own, listed) {
                Ok(()) => self.report.changed += 1,
                Err(e) => self.fail(path, e),
            }
        }

        /// The folder itself was changed, what is in it was not.
        fn fail_contents(&mut self, path: &Path, e: io::Error) {
            self.fail(path, contents_left(e));
        }

        fn apply(&mut self, dir: &OwnedFd, name: &CStr, path: &Path) {
            match change_at(dir, name, self.change) {
                Ok(()) => self.report.changed += 1,
                Err(e) => self.fail(path, e),
            }
        }
    }
}

/// What an undo gives back: `was`, only while the item still has `now`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PutBack {
    Mode {
        now: u32,
        was: u32,
        /// Modified and status changed after the change, in unix nanoseconds:
        /// set-id bits go back only while these are the same.
        times: Option<(i64, i64)>,
    },
    Owner {
        now: (u32, u32),
        was: (u32, u32),
    },
}

/// Give `path` its permission bits or owner back (Unix): only while it is the
/// item `id` (device, inode) with the value the change left, never through a
/// link. Linux looks at and changes one handle of it; elsewhere it is looked
/// at and changed by name in the open folder (see the module doc).
pub fn put_back(path: &Path, id: (u64, u64), back: PutBack) -> Result<(), String> {
    #[cfg(unix)]
    {
        by_fd::put_back(path, id, back, || {}).map_err(|e| e.to_string())
    }
    #[cfg(not(unix))]
    {
        let _ = (path, id, back);
        Err(crate::i18n::t(
            "Windows 로컬에서는 권한을 바꿀 수 없음",
            "Permissions cannot be changed on local Windows panels",
        )
        .to_string())
    }
}

/// [`put_back`] with something done between the look and the change.
#[cfg(all(test, target_os = "linux"))]
pub fn put_back_meddled(
    path: &Path,
    id: (u64, u64),
    back: PutBack,
    meddle: impl FnOnce(),
) -> Result<(), String> {
    by_fd::put_back(path, id, back, meddle).map_err(|e| e.to_string())
}

/// Change permissions on local paths (Unix). Skips symlinks without following them,
/// changes a directory before its contents when the mode has `u+rx` and after them
/// otherwise, and continues past per-item errors.
pub fn local_chmod(
    paths: &[PathBuf],
    mode: u32,
    recursive: bool,
    cancel: &AtomicBool,
) -> Result<BatchReport, String> {
    #[cfg(unix)]
    {
        refuse_recursive_special_bits(mode, recursive)?;
        let mut report = BatchReport::default();
        let mut walk = by_fd::Walk {
            change: by_fd::Change::Mode(mode),
            recursive,
            cancel,
            report: &mut report,
            max_depth: by_fd::MAX_DEPTH,
            before: &|_| {},
            looked: &|_| {},
        };
        for p in paths {
            if cancel.load(Ordering::Relaxed) {
                walk.report.cancelled = true;
                break;
            }
            walk.top(p);
        }
        Ok(report)
    }
    #[cfg(not(unix))]
    {
        let _ = (paths, mode, recursive, cancel);
        Err(crate::i18n::t(
            "Windows 로컬에서는 chmod를 지원하지 않음",
            "chmod is not supported on local Windows panels",
        )
        .to_string())
    }
}

/// Quick toggle of execute bits (`+x` / `-x`) on local paths (Unix). Skips symlinks
/// and continues past per-item errors.
pub fn local_toggle_exec(paths: &[PathBuf]) -> Result<BatchReport, String> {
    #[cfg(unix)]
    {
        let mut report = BatchReport::default();
        for p in paths {
            // looked at and changed in the same open folder, never through a
            // link put in its place
            match by_fd::toggle_exec(p) {
                Ok(true) => report.changed += 1,
                Ok(false) => {}
                Err(e) => report
                    .failed
                    .push((p.clone(), format!("{}: {e}", p.display()))),
            }
        }
        Ok(report)
    }
    #[cfg(not(unix))]
    {
        let _ = paths;
        Err(crate::i18n::t(
            "Windows 로컬에서는 실행 권한 토글을 지원하지 않음",
            "Execute permission toggle is not supported on local Windows panels",
        )
        .to_string())
    }
}

#[cfg(unix)]
fn resolve_uid(user: &str) -> Result<libc::uid_t, String> {
    if let Ok(n) = user.parse::<libc::uid_t>() {
        if n == libc::uid_t::MAX {
            return Err(crate::tr!(
                "잘못된 사용자 ID: {user}",
                "Invalid user ID: {user}"
            ));
        }
        return Ok(n);
    }
    let c = std::ffi::CString::new(user)
        .map_err(|_| crate::tr!("잘못된 사용자 이름: {user}", "Invalid user name: {user}"))?;
    let mut pwd: libc::passwd = unsafe { std::mem::zeroed() };
    let mut buf = vec![0u8; 1024];
    let mut found: *mut libc::passwd = std::ptr::null_mut();
    for _ in 0..16 {
        let rc = unsafe {
            libc::getpwnam_r(
                c.as_ptr(),
                &mut pwd,
                buf.as_mut_ptr().cast(),
                buf.len(),
                &mut found,
            )
        };
        if rc == 0 {
            if found.is_null() {
                return Err(crate::tr!(
                    "사용자를 찾을 수 없음: {user}",
                    "User not found: {user}"
                ));
            }
            return Ok(pwd.pw_uid);
        }
        if rc == libc::ERANGE && buf.len() < 1 << 20 {
            buf.resize(buf.len() * 2, 0);
            continue;
        }
        if rc == libc::EINTR {
            continue;
        }
        return Err(crate::tr!(
            "사용자 조회 실패: {user}",
            "User lookup failed: {user}"
        ));
    }
    Err(crate::tr!(
        "사용자 조회 실패: {user}",
        "User lookup failed: {user}"
    ))
}

#[cfg(unix)]
fn resolve_gid(group: &str) -> Result<libc::gid_t, String> {
    if let Ok(n) = group.parse::<libc::gid_t>() {
        if n == libc::gid_t::MAX {
            return Err(crate::tr!(
                "잘못된 그룹 ID: {group}",
                "Invalid group ID: {group}"
            ));
        }
        return Ok(n);
    }
    let c = std::ffi::CString::new(group)
        .map_err(|_| crate::tr!("잘못된 그룹 이름: {group}", "Invalid group name: {group}"))?;
    let mut grp: libc::group = unsafe { std::mem::zeroed() };
    let mut buf = vec![0u8; 1024];
    let mut found: *mut libc::group = std::ptr::null_mut();
    for _ in 0..16 {
        let rc = unsafe {
            libc::getgrnam_r(
                c.as_ptr(),
                &mut grp,
                buf.as_mut_ptr().cast(),
                buf.len(),
                &mut found,
            )
        };
        if rc == 0 {
            if found.is_null() {
                return Err(crate::tr!(
                    "그룹을 찾을 수 없음: {group}",
                    "Group not found: {group}"
                ));
            }
            return Ok(grp.gr_gid);
        }
        if rc == libc::ERANGE && buf.len() < 1 << 20 {
            buf.resize(buf.len() * 2, 0);
            continue;
        }
        if rc == libc::EINTR {
            continue;
        }
        return Err(crate::tr!(
            "그룹 조회 실패: {group}",
            "Group lookup failed: {group}"
        ));
    }
    Err(crate::tr!(
        "그룹 조회 실패: {group}",
        "Group lookup failed: {group}"
    ))
}

/// Change owner/group on local paths (Unix). Uses `lchown` (never follows symlinks)
/// and continues past per-item errors.
pub fn local_chown(
    paths: &[PathBuf],
    spec: &ChownSpec,
    cancel: &AtomicBool,
) -> Result<BatchReport, String> {
    #[cfg(unix)]
    {
        let uid = match &spec.user {
            Some(u) => resolve_uid(u)?,
            None => libc::uid_t::MAX,
        };
        let gid = match &spec.group {
            Some(g) => resolve_gid(g)?,
            None => libc::gid_t::MAX,
        };
        let mut report = BatchReport::default();
        let mut walk = by_fd::Walk {
            change: by_fd::Change::Owner(uid, gid),
            recursive: spec.recursive,
            cancel,
            report: &mut report,
            max_depth: by_fd::MAX_DEPTH,
            before: &|_| {},
            looked: &|_| {},
        };
        for p in paths {
            if cancel.load(Ordering::Relaxed) {
                walk.report.cancelled = true;
                break;
            }
            walk.top(p);
        }
        Ok(report)
    }
    #[cfg(not(unix))]
    {
        let _ = (paths, spec, cancel);
        Err(crate::i18n::t(
            "Windows 로컬에서는 chown을 지원하지 않음",
            "chown is not supported on local Windows panels",
        )
        .to_string())
    }
}

/// Create a symbolic link at `link_path` pointing to `target` (Unix).
pub fn local_symlink(target: &Path, link_path: &Path) -> Result<(), String> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link_path)
            .map_err(|e| format!("{}: {e}", link_path.display()))
    }
    #[cfg(not(unix))]
    {
        let _ = (target, link_path);
        Err(crate::i18n::t(
            "Windows 로컬에서는 심볼릭 링크 생성을 지원하지 않음",
            "Creating symbolic links is not supported on local Windows panels",
        )
        .to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capability_matrix_windows_local_vs_remote_unix() {
        // Windows local: disabled
        let win_local = capabilities(target_os(true, false));
        assert_eq!(
            win_local,
            TargetCaps {
                chmod: false,
                chown: false,
                symlink: false,
            }
        );

        // Windows -> Remote Linux/Unix SSH: enabled!
        let win_remote = capabilities(target_os(true, true));
        assert_eq!(
            win_remote,
            TargetCaps {
                chmod: true,
                chown: true,
                symlink: true,
            }
        );

        // Unix local & Unix -> Remote Unix: enabled
        assert_eq!(capabilities(target_os(false, false)), win_remote);
        assert_eq!(capabilities(target_os(false, true)), win_remote);
    }

    #[test]
    fn toggle_exec_mode_flips_all_exec_bits_and_keeps_others() {
        assert_eq!(toggle_exec_mode(0o644), 0o755);
        assert_eq!(toggle_exec_mode(0o755), 0o644);
        assert_eq!(toggle_exec_mode(0o700), 0o600);
        assert_eq!(toggle_exec_mode(0o100644), 0o755);
        assert_eq!(toggle_exec_mode(0o4755), 0o4644);
    }

    #[test]
    fn parse_chmod_input_octal_rwx_and_recursive() {
        assert_eq!(
            parse_chmod_input("755"),
            Ok(ChmodSpec {
                mode: 0o755,
                recursive: false,
            })
        );
        assert_eq!(
            parse_chmod_input("0644 -R"),
            Ok(ChmodSpec {
                mode: 0o644,
                recursive: true,
            })
        );
        // Special bits (setuid/setgid/sticky) are allowed non-recursively, refused with -R
        assert_eq!(
            parse_chmod_input("4755"),
            Ok(ChmodSpec {
                mode: 0o4755,
                recursive: false,
            })
        );
        assert!(parse_chmod_input("-R 4755").is_err());
        assert!(parse_chmod_input("2755 -R").is_err());
        assert!(parse_chmod_input("1777 -R").is_err());
        assert_eq!(
            parse_chmod_input("rwxr-xr-x"),
            Ok(ChmodSpec {
                mode: 0o755,
                recursive: false,
            })
        );
        assert_eq!(
            parse_chmod_input("rw-r----- -R"),
            Ok(ChmodSpec {
                mode: 0o640,
                recursive: true,
            })
        );
        assert!(parse_chmod_input("").is_err());
        assert!(parse_chmod_input("888").is_err());
        assert!(parse_chmod_input("75555").is_err());
        assert!(parse_chmod_input("-R -R").is_err());
        assert!(parse_chmod_input("755 foo").is_err());
    }

    #[test]
    fn parse_chown_input_validates_and_formats() {
        let s = parse_chown_input("alice").unwrap();
        assert_eq!(s.to_arg(), "alice");
        assert!(!s.recursive);

        let s = parse_chown_input("alice:staff -R").unwrap();
        assert_eq!(s.to_arg(), "alice:staff");
        assert!(s.recursive);

        let s = parse_chown_input("-R :www-data").unwrap();
        assert_eq!(s.to_arg(), ":www-data");
        assert!(s.recursive);

        for bad in [
            "",
            ":",
            "a:b:c",
            "-flag",
            "alice;rm",
            "alice:staff:extra",
            "alice\nbob",
        ] {
            assert!(parse_chown_input(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn validate_link_name_rejects_traversal_and_control() {
        assert!(validate_link_name("my-link").is_ok());
        assert!(validate_link_name("한글 링크").is_ok());
        for bad in ["", ".", "..", "a/b", "a\\b", "a\0b", "a\nb"] {
            assert!(validate_link_name(bad).is_err(), "{bad:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn local_chmod_toggle_exec_and_symlink_work_and_skip_symlinks() {
        use std::os::unix::fs::MetadataExt;
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join("sub");
        std::fs::create_dir(&dir).unwrap();
        let file = dir.join("script.sh");
        std::fs::write(&file, "#!/bin/sh\n").unwrap();
        let outside = t.path().join("outside.txt");
        std::fs::write(&outside, "x").unwrap();

        let cancel = AtomicBool::new(false);
        assert_eq!(
            local_chmod(std::slice::from_ref(&outside), 0o600, false, &cancel)
                .unwrap()
                .changed,
            1
        );
        let link = dir.join("link-out");
        local_symlink(&outside, &link).unwrap();
        assert_eq!(std::fs::read_link(&link).unwrap(), outside);

        // Recursive chmod on `dir` changes dir & script.sh, never follows `link` to `outside`
        let r = local_chmod(std::slice::from_ref(&dir), 0o755, true, &cancel).unwrap();
        assert_eq!(r.changed, 2);
        assert!(r.failed.is_empty());
        assert_eq!(std::fs::metadata(&file).unwrap().mode() & 0o777, 0o755);
        assert_eq!(std::fs::metadata(&outside).unwrap().mode() & 0o777, 0o600);

        // Post-order recursive chmod removing execute bit (644 -R) still updates children first
        let r = local_chmod(std::slice::from_ref(&dir), 0o644, true, &cancel).unwrap();
        assert_eq!(r.changed, 2);
        assert!(r.failed.is_empty(), "{:?}", r.failed);
        // Restore +x on dir so we can inspect/clean up the child
        let _ = local_chmod(std::slice::from_ref(&dir), 0o755, false, &cancel);
        assert_eq!(std::fs::metadata(&file).unwrap().mode() & 0o777, 0o644);

        // Per-item errors continue past missing files and report both counts
        let missing = t.path().join("no-such-file");
        let r = local_chmod(&[missing, file.clone()], 0o755, false, &cancel).unwrap();
        assert_eq!(r.changed, 1);
        assert_eq!(r.failed.len(), 1);
        assert!(
            r.summary("권한 변경", "chmod")
                .contains("1개 변경, 1개 실패")
        );

        // Cancelled chmod reports cancelled
        let stopped = AtomicBool::new(true);
        let r = local_chmod(std::slice::from_ref(&file), 0o644, false, &stopped).unwrap();
        assert!(r.cancelled);
        assert!(r.summary("권한 변경", "chmod").contains("취소"));

        // Toggle exec flips 0755 -> 0644 -> 0755 and skips symlink
        assert_eq!(local_toggle_exec(&[file.clone(), link]).unwrap().changed, 1);
        assert_eq!(std::fs::metadata(&file).unwrap().mode() & 0o777, 0o644);
        assert_eq!(
            local_toggle_exec(std::slice::from_ref(&file))
                .unwrap()
                .changed,
            1
        );
        assert_eq!(std::fs::metadata(&file).unwrap().mode() & 0o777, 0o755);

        // u32::MAX (4294967295) is refused as uid/gid
        assert!(resolve_uid("4294967295").is_err());
        assert!(resolve_gid("4294967295").is_err());
    }

    // ---- through open folders (HDIR-224) ----

    #[cfg(unix)]
    mod by_fd_walk {
        use super::super::BatchReport;
        use super::super::by_fd::{Change, MAX_DEPTH, Walk};
        use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
        use std::path::Path;
        use std::sync::atomic::AtomicBool;

        fn mode(p: &Path) -> u32 {
            std::fs::symlink_metadata(p).unwrap().mode() & 0o777
        }

        fn walk(
            top: &Path,
            change: Change,
            max_depth: usize,
            before: &dyn Fn(&Path),
        ) -> BatchReport {
            walk_hooked(top, change, max_depth, before, &|_| {})
        }

        fn walk_hooked(
            top: &Path,
            change: Change,
            max_depth: usize,
            before: &dyn Fn(&Path),
            looked: &dyn Fn(&Path),
        ) -> BatchReport {
            let cancel = AtomicBool::new(false);
            let mut report = BatchReport::default();
            Walk {
                change,
                recursive: true,
                cancel: &cancel,
                report: &mut report,
                max_depth,
                before,
                looked,
            }
            .top(top);
            report
        }

        /// `d/sub` is opened, then swapped for a link to `outside` before
        /// `inner` is changed: the change stays in the folder that was
        /// opened.
        #[test]
        fn a_folder_swapped_for_a_link_mid_walk_does_not_lead_out() {
            let t = tempfile::tempdir().unwrap();
            let d = t.path().join("d");
            let outside = t.path().join("outside");
            std::fs::create_dir_all(d.join("sub")).unwrap();
            std::fs::create_dir(&outside).unwrap();
            for f in [d.join("sub").join("inner"), outside.join("inner")] {
                std::fs::write(&f, "x").unwrap();
                std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o600)).unwrap();
            }
            let sub = d.join("sub");
            let swap = |p: &Path| {
                if p == sub.join("inner") && !sub.with_file_name("sub.old").exists() {
                    std::fs::rename(&sub, sub.with_file_name("sub.old")).unwrap();
                    symlink(&outside, &sub).unwrap();
                }
            };
            let r = walk(&d, Change::Mode(0o750), MAX_DEPTH, &swap);
            assert!(r.failed.is_empty(), "{:?}", r.failed);
            assert_eq!(mode(&outside.join("inner")), 0o600, "outside the tree");
            assert_eq!(mode(&d.join("sub.old").join("inner")), 0o750);
            assert_eq!(mode(&d.join("sub.old")), 0o750);
            assert_eq!(mode(&d), 0o750);
            assert_eq!(r.changed, 3);
        }

        #[test]
        fn an_item_swapped_for_a_link_mid_walk_is_left_alone() {
            let t = tempfile::tempdir().unwrap();
            let d = t.path().join("d");
            std::fs::create_dir(&d).unwrap();
            let f = d.join("f");
            std::fs::write(&f, "x").unwrap();
            let outside = t.path().join("outside");
            std::fs::write(&outside, "o").unwrap();
            std::fs::set_permissions(&outside, std::fs::Permissions::from_mode(0o600)).unwrap();
            let swap = |p: &Path| {
                if p == f {
                    std::fs::remove_file(&f).unwrap();
                    symlink(&outside, &f).unwrap();
                }
            };
            let r = walk(&d, Change::Mode(0o755), MAX_DEPTH, &swap);
            assert!(r.failed.is_empty(), "{:?}", r.failed);
            assert_eq!(mode(&outside), 0o600);
            assert_eq!(r.changed, 1, "only d itself");
        }

        #[test]
        fn an_owner_change_goes_through_the_tree_and_changes_links_not_their_targets() {
            let t = tempfile::tempdir().unwrap();
            let d = t.path().join("d");
            std::fs::create_dir_all(d.join("sub")).unwrap();
            std::fs::write(d.join("sub").join("f"), "x").unwrap();
            let outside = t.path().join("outside");
            std::fs::create_dir(&outside).unwrap();
            std::fs::write(outside.join("o"), "o").unwrap();
            symlink(&outside, d.join("to_outside")).unwrap();
            let m = std::fs::metadata(&d).unwrap();
            // to the owner it already has: allowed without root
            let r = walk(&d, Change::Owner(m.uid(), m.gid()), MAX_DEPTH, &|_| {});
            assert!(r.failed.is_empty(), "{:?}", r.failed);
            // d, sub, f and the link itself; nothing in `outside`
            assert_eq!(r.changed, 4);
        }

        fn root() -> bool {
            let root = unsafe { libc::geteuid() } == 0;
            if root {
                eprintln!("skipped: root goes in anyway");
            }
            root
        }

        fn set(p: &Path, mode: u32) {
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode)).unwrap();
        }

        #[test]
        fn a_mode_that_lets_the_owner_in_opens_a_shut_folder_first() {
            if root() {
                return;
            }
            let t = tempfile::tempdir().unwrap();
            let d = t.path().join("d");
            let sub = d.join("sub");
            std::fs::create_dir_all(&sub).unwrap();
            std::fs::write(sub.join("f"), "f").unwrap();
            set(&sub.join("f"), 0o600);
            set(&sub, 0o000);
            set(&d, 0o000);
            let r = walk(&d, Change::Mode(0o755), MAX_DEPTH, &|_| {});
            set(&d, 0o755);
            set(&sub, 0o755);
            assert!(r.failed.is_empty(), "{:?}", r.failed);
            assert_eq!(r.changed, 3, "each once");
            assert_eq!(mode(&sub.join("f")), 0o755);
        }

        #[test]
        fn an_item_in_a_folder_that_can_be_entered_but_not_read_is_changed() {
            if root() {
                return;
            }
            let t = tempfile::tempdir().unwrap();
            let d = t.path().join("drop");
            std::fs::create_dir(&d).unwrap();
            let f = d.join("f");
            std::fs::write(&f, "f").unwrap();
            set(&f, 0o600);
            set(&d, 0o311);
            let r = walk(&f, Change::Mode(0o640), MAX_DEPTH, &|_| {});
            let x = super::super::local_toggle_exec(std::slice::from_ref(&f)).unwrap();
            set(&d, 0o755);
            assert!(r.failed.is_empty(), "{:?}", r.failed);
            assert!(x.failed.is_empty(), "{:?}", x.failed);
            assert_eq!((r.changed, x.changed), (1, 1));
            assert_eq!(mode(&f), 0o751);
        }

        #[test]
        fn a_link_is_never_changed_through_by_name() {
            use super::super::by_fd::{change_at, chmod_fallback, chmod_opened};
            use crate::permdel::by_fd::{cstr, open_dir};
            let t = tempfile::tempdir().unwrap();
            let target = t.path().join("target");
            std::fs::write(&target, "t").unwrap();
            std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o600)).unwrap();
            symlink(&target, t.path().join("l")).unwrap();
            std::fs::write(t.path().join("f"), "f").unwrap();
            let dir = open_dir(t.path()).unwrap();
            let l = cstr(b"l").unwrap();
            let f = cstr(b"f").unwrap();
            // the link-refusing call refuses (Linux: EOPNOTSUPP) or changes
            // the link itself (macOS), never the target
            let _ = change_at(&dir, &l, Change::Mode(0o755));
            assert!(chmod_fallback(&dir, &l, 0o755).is_err());
            assert!(chmod_opened(&dir, &l, 0o755).is_err());
            assert_eq!(mode(&target), 0o600);
            chmod_opened(&dir, &f, 0o640).unwrap();
            assert_eq!(mode(&t.path().join("f")), 0o640);
            chmod_fallback(&dir, &f, 0o600).unwrap();
            assert_eq!(mode(&t.path().join("f")), 0o600);
            // a FIFO is not opened (that could wait for its other end)
            let p = cstr(b"p").unwrap();
            let full = cstr(t.path().join("p").as_os_str().as_encoded_bytes()).unwrap();
            assert_eq!(unsafe { libc::mkfifo(full.as_ptr(), 0o600) }, 0);
            assert!(chmod_opened(&dir, &p, 0o640).is_err());
            assert_eq!(mode(&t.path().join("p")), 0o600);
        }

        #[test]
        fn a_tree_deeper_than_the_limit_says_so_and_leaves_that_folder() {
            crate::i18n::set_lang(crate::i18n::Lang::En);
            let t = tempfile::tempdir().unwrap();
            let d = t.path().join("d");
            std::fs::create_dir_all(d.join("1").join("2")).unwrap();
            set(&d.join("1"), 0o700);
            let r = walk(&d, Change::Mode(0o755), 1, &|_| {});
            assert_eq!(r.failed.len(), 1, "{:?}", r.failed);
            assert!(r.failed[0].1.contains("too deep"), "{:?}", r.failed);
            assert_eq!(r.changed, 1, "only d");
            assert_eq!(mode(&d.join("1")), 0o700, "left as it was");
        }

        /// `d/공백 'q'` is looked at, then another folder of the same parent
        /// takes its name before it is opened.
        fn replaced_before_opening(change: Change) {
            let t = tempfile::tempdir().unwrap();
            let d = t.path().join("d");
            let sub = d.join("공백 'q'");
            let other = t.path().join("other");
            std::fs::create_dir_all(&sub).unwrap();
            std::fs::create_dir(&other).unwrap();
            set(&other, 0o700);
            let swap = |p: &Path| {
                if p == sub {
                    std::fs::rename(&sub, t.path().join("was")).unwrap();
                    std::fs::rename(&other, &sub).unwrap();
                }
            };
            let r = walk_hooked(&d, change, MAX_DEPTH, &|_| {}, &swap);
            assert_eq!(mode(&sub), 0o700, "not the folder that was looked at");
            assert_eq!(r.failed.len(), 1, "{:?}", r.failed);
            assert_eq!(r.changed, 1, "only d");
        }

        #[test]
        fn a_folder_replaced_before_it_is_opened_is_not_changed() {
            replaced_before_opening(Change::Mode(0o755));
        }

        /// A group other than `gid` that a folder of ours can be given.
        fn other_group(gid: u32) -> Option<u32> {
            if unsafe { libc::geteuid() } == 0 {
                return Some(gid + 1);
            }
            let mut groups = vec![0 as libc::gid_t; 256];
            // SAFETY: a buffer of the length given
            let n = unsafe { libc::getgroups(256, groups.as_mut_ptr()) };
            groups.truncate(usize::try_from(n).unwrap_or(0));
            groups.into_iter().find(|&g| g != gid)
        }

        /// The group of the folder that takes the name shows a change by
        /// name. With no second group only Linux can tell, by the ctime
        /// (every chown there sets it).
        #[test]
        fn a_folder_replaced_before_it_is_opened_keeps_its_owner_and_counts_once() {
            let t = tempfile::tempdir().unwrap();
            let d = t.path().join("d");
            let sub = d.join("sub");
            let other = t.path().join("other");
            std::fs::create_dir_all(&sub).unwrap();
            std::fs::create_dir(&other).unwrap();
            let m = std::fs::metadata(&other).unwrap();
            let gid = other_group(m.gid()).unwrap_or_else(|| {
                eprintln!("one group only: the group can not show the change");
                m.gid()
            });
            let ctime = |p: &Path| {
                let m = std::fs::metadata(p).unwrap();
                (m.ctime(), m.ctime_nsec())
            };
            let swapped_at = std::cell::Cell::new((0, 0));
            let swap = |p: &Path| {
                if p == sub {
                    std::fs::rename(&sub, t.path().join("was")).unwrap();
                    std::fs::rename(&other, &sub).unwrap();
                    swapped_at.set(ctime(&sub));
                    // past the granularity of the file times
                    std::thread::sleep(std::time::Duration::from_millis(30));
                }
            };
            let change = Change::Owner(m.uid(), gid);
            let r = walk_hooked(&d, change, MAX_DEPTH, &|_| {}, &swap);
            assert_eq!(std::fs::metadata(&sub).unwrap().gid(), m.gid());
            if cfg!(target_os = "linux") {
                assert_eq!(ctime(&sub), swapped_at.get(), "not touched");
            }
            assert_eq!(r.failed.len(), 1, "{:?}", r.failed);
            assert_eq!(r.changed, 1, "only d");
        }

        /// `d/sub`, shut with `shut`, is replaced by another such folder
        /// before it is opened: the other one is left alone.
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        fn shut_folder_replaced(shut: u32) {
            if root() {
                return;
            }
            let t = tempfile::tempdir().unwrap();
            let d = t.path().join("d");
            let sub = d.join("sub");
            let other = d.join("other");
            std::fs::create_dir_all(&sub).unwrap();
            std::fs::create_dir(&other).unwrap();
            set(&sub, shut);
            set(&other, shut);
            let swap = |p: &Path| {
                if p == sub {
                    std::fs::rename(&sub, d.join("was")).unwrap();
                    std::fs::rename(&other, &sub).unwrap();
                }
            };
            let r = walk_hooked(&sub, Change::Mode(0o755), MAX_DEPTH, &|_| {}, &swap);
            let got = mode(&sub);
            set(&sub, 0o755);
            set(&d.join("was"), 0o755);
            assert_eq!(got, shut);
            assert_eq!(r.failed.len(), 1, "{:?}", r.failed);
            assert_eq!(r.changed, 0);
        }

        #[cfg(any(target_os = "linux", target_os = "macos"))]
        #[test]
        fn a_searchable_shut_folder_replaced_before_it_is_opened_is_not_changed() {
            shut_folder_replaced(0o300);
            shut_folder_replaced(0o100);
        }

        /// Without owner `x` only Linux can check what it changes.
        #[cfg(target_os = "linux")]
        #[test]
        fn a_shut_folder_replaced_before_it_is_opened_is_not_changed() {
            shut_folder_replaced(0o000);
        }

        /// macOS changes it by name: the folder that took the name gets the
        /// change, and the report does not say that nothing was changed.
        #[cfg(target_os = "macos")]
        #[test]
        fn a_folder_without_owner_x_replaced_on_macos_is_reported() {
            if root() {
                return;
            }
            crate::i18n::set_lang(crate::i18n::Lang::En);
            let t = tempfile::tempdir().unwrap();
            let d = t.path().join("d");
            let sub = d.join("sub");
            let other = d.join("other");
            std::fs::create_dir_all(&sub).unwrap();
            std::fs::create_dir(&other).unwrap();
            set(&sub, 0o000);
            set(&other, 0o000);
            let swap = |p: &Path| {
                if p == sub {
                    std::fs::rename(&sub, d.join("was")).unwrap();
                    std::fs::rename(&other, &sub).unwrap();
                }
            };
            let r = walk_hooked(&sub, Change::Mode(0o755), MAX_DEPTH, &|_| {}, &swap);
            let got = mode(&sub);
            set(&d.join("was"), 0o755);
            assert_eq!(got, 0o755);
            assert_eq!(r.failed.len(), 1, "{:?}", r.failed);
            let said = &r.failed[0].1;
            assert!(said.contains("the folder was changed"), "{said}");
            assert!(said.contains("changed while it was handled"), "{said}");
        }

        #[test]
        fn searchable_shut_folders_are_changed() {
            if root() {
                return;
            }
            for shut in [0o300, 0o100] {
                let t = tempfile::tempdir().unwrap();
                let d = t.path().join("d");
                std::fs::create_dir(&d).unwrap();
                set(&d, shut);
                let r = walk(&d, Change::Mode(0o755), MAX_DEPTH, &|_| {});
                let got = mode(&d);
                set(&d, 0o755);
                assert!(r.failed.is_empty(), "{shut:o}: {:?}", r.failed);
                assert_eq!((r.changed, got), (1, 0o755), "{shut:o}");
            }
        }

        /// Its own group is changed; what is in it can not be reached.
        fn chown_shut_folder(shut: u32) {
            if root() {
                return;
            }
            crate::i18n::set_lang(crate::i18n::Lang::En);
            let t = tempfile::tempdir().unwrap();
            let d = t.path().join("d");
            std::fs::create_dir(&d).unwrap();
            let m = std::fs::metadata(&d).unwrap();
            let gid = other_group(m.gid()).unwrap_or(m.gid());
            set(&d, shut);
            let r = walk(&d, Change::Owner(m.uid(), gid), MAX_DEPTH, &|_| {});
            let got = std::fs::metadata(&d).unwrap().gid();
            set(&d, 0o755);
            assert_eq!(got, gid);
            assert_eq!(r.changed, 0);
            assert_eq!(r.failed.len(), 1, "{:?}", r.failed);
            let said = &r.failed[0].1;
            assert!(said.contains("contents were not changed"), "{said}");
        }

        #[cfg(target_os = "linux")]
        #[test]
        fn an_owner_change_of_a_shut_folder_on_linux() {
            chown_shut_folder(0o000);
        }

        #[test]
        fn an_owner_change_of_a_searchable_shut_folder() {
            chown_shut_folder(0o300);
        }

        /// A mode without `u+rx` is set on a folder after its contents: a
        /// cancel in between leaves it, and every folder above, as it was.
        #[test]
        fn a_cancelled_walk_reports_each_folder_it_left_unchanged() {
            crate::i18n::set_lang(crate::i18n::Lang::En);
            let t = tempfile::tempdir().unwrap();
            let d = t.path().join("d");
            let sub = d.join("sub");
            std::fs::create_dir_all(&sub).unwrap();
            std::fs::write(sub.join("f"), "f").unwrap();
            set(&sub, 0o700);
            set(&d, 0o700);
            let cancel = AtomicBool::new(false);
            let mut report = BatchReport::default();
            Walk {
                change: Change::Mode(0o644),
                recursive: true,
                cancel: &cancel,
                report: &mut report,
                max_depth: MAX_DEPTH,
                before: &|p| {
                    if p == sub.join("f") {
                        cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                    }
                },
                looked: &|_| {},
            }
            .top(&d);
            assert!(report.cancelled);
            assert_eq!(report.changed, 1, "f was already being handled");
            assert_eq!((mode(&d), mode(&sub)), (0o700, 0o700));
            let left: Vec<_> = report.failed.iter().map(|(p, _)| p.clone()).collect();
            assert_eq!(left, [sub.clone(), d.clone()]);
            assert!(
                report.failed.iter().all(|(_, m)| m.contains("cancel")),
                "{:?}",
                report.failed
            );
        }

        #[test]
        fn a_folder_that_could_be_neither_changed_nor_listed_says_both() {
            use super::super::by_fd::outcome;
            let e = |m: &str| Err(std::io::Error::other(m.to_string()));
            assert_eq!(outcome(Ok(()), Ok(())), Ok(()));
            assert_eq!(outcome(e("own"), Ok(())), Err("own".to_string()));
            let both = outcome(e("own"), e("listing")).unwrap_err();
            assert!(both.contains("own") && both.contains("listing"), "{both}");
        }

        #[test]
        fn a_shut_folder_that_stays_shut_is_changed_but_reported_as_failed_only() {
            if root() {
                return;
            }
            crate::i18n::set_lang(crate::i18n::Lang::En);
            let t = tempfile::tempdir().unwrap();
            let d = t.path().join("d");
            let sub = d.join("sub");
            std::fs::create_dir_all(&sub).unwrap();
            std::fs::write(sub.join("f"), "f").unwrap();
            set(&sub.join("f"), 0o600);
            set(&sub, 0o000);
            // no u+rx in it: the folder stays unreadable
            let r = walk(&sub, Change::Mode(0o200), MAX_DEPTH, &|_| {});
            let got = mode(&sub);
            set(&sub, 0o755);
            assert_eq!(got, 0o200);
            assert_eq!(mode(&sub.join("f")), 0o600);
            assert_eq!(r.changed, 0);
            assert_eq!(r.failed.len(), 1, "{:?}", r.failed);
            assert!(
                r.failed[0].1.contains("contents were not changed"),
                "{:?}",
                r.failed
            );
        }

        /// It opens without `x`, but nothing in it can be looked at until
        /// it has it.
        #[test]
        fn a_folder_without_x_gets_it_before_its_contents_are_read() {
            if root() {
                return;
            }
            let t = tempfile::tempdir().unwrap();
            let d = t.path().join("d");
            std::fs::create_dir(&d).unwrap();
            std::fs::write(d.join("f"), "f").unwrap();
            set(&d.join("f"), 0o600);
            set(&d, 0o600);
            let r = walk(&d, Change::Mode(0o755), MAX_DEPTH, &|_| {});
            set(&d, 0o755);
            assert!(r.failed.is_empty(), "{:?}", r.failed);
            assert_eq!(r.changed, 2);
            assert_eq!(mode(&d.join("f")), 0o755);
        }

        #[test]
        fn a_cancelled_walk_counts_a_folder_already_changed() {
            let t = tempfile::tempdir().unwrap();
            let d = t.path().join("d");
            std::fs::create_dir(&d).unwrap();
            std::fs::write(d.join("f"), "f").unwrap();
            let cancel = AtomicBool::new(false);
            let mut report = BatchReport::default();
            Walk {
                change: Change::Mode(0o755),
                recursive: true,
                cancel: &cancel,
                report: &mut report,
                max_depth: MAX_DEPTH,
                before: &|p| {
                    if p != d {
                        cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                    }
                },
                looked: &|_| {},
            }
            .top(&d);
            assert!(report.cancelled);
            assert!(report.failed.is_empty(), "{:?}", report.failed);
            // `d` was changed; `f` was already being handled
            assert_eq!(report.changed, 2);
        }

        #[test]
        fn a_recursive_chmod_refuses_special_bits() {
            let t = tempfile::tempdir().unwrap();
            let d = t.path().join("d");
            std::fs::create_dir(&d).unwrap();
            set(&d, 0o700);
            let cancel = AtomicBool::new(false);
            let paths = std::slice::from_ref(&d);
            for bits in [0o4000, 0o2000, 0o1000] {
                let r = super::super::local_chmod(paths, bits | 0o755, true, &cancel);
                assert!(r.is_err(), "{bits:o}: {r:?}");
            }
            assert_eq!(std::fs::metadata(&d).unwrap().mode() & 0o7777, 0o700);
            // one item by itself may have them
            let r = super::super::local_chmod(paths, 0o1755, false, &cancel).unwrap();
            assert_eq!(r.changed, 1);
        }
    }
}
