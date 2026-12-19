//! Permissions, ownership, and symbolic-link operations (HDIR-190):
//! `chmod`, quick `+x` toggle, `chown`, and `ln -s`.
//!
//! Pure capability detection, mode/owner parsing, and local Unix execution
//! (never following symlinks). Remote command construction lives in
//! [`crate::remote`] and execution in [`crate::remote_ops`].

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
        if recursive && (mode & 0o7000) != 0 {
            return Err(crate::i18n::t(
                "재귀(-R) chmod에서는 특수 비트(setuid/setgid/sticky)를 설정할 수 없음",
                "Special bits (setuid/setgid/sticky) are refused with recursive (-R) chmod",
            )
            .to_string());
        }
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

#[cfg(unix)]
fn apply_chmod_one(
    path: &Path,
    mode: u32,
    recursive: bool,
    cancel: &AtomicBool,
    report: &mut BatchReport,
) {
    use std::os::unix::fs::PermissionsExt;
    if cancel.load(Ordering::Relaxed) {
        report.cancelled = true;
        return;
    }
    let meta = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) => {
            report
                .failed
                .push((path.to_path_buf(), format!("{}: {e}", path.display())));
            return;
        }
    };
    if meta.file_type().is_symlink() {
        return;
    }
    // Post-order for directories: traverse children BEFORE changing the directory's
    // own mode so removing execute bits (e.g. `644 -R`) does not lock out read_dir.
    if recursive && meta.file_type().is_dir() {
        match std::fs::read_dir(path) {
            Ok(rd) => {
                for entry in rd {
                    if cancel.load(Ordering::Relaxed) {
                        report.cancelled = true;
                        return;
                    }
                    match entry {
                        Ok(e) => apply_chmod_one(&e.path(), mode, true, cancel, report),
                        Err(e) => report
                            .failed
                            .push((path.to_path_buf(), format!("{}: {e}", path.display()))),
                    }
                }
            }
            Err(e) => {
                report
                    .failed
                    .push((path.to_path_buf(), format!("{}: {e}", path.display())));
            }
        }
    }
    if cancel.load(Ordering::Relaxed) {
        report.cancelled = true;
        return;
    }
    match std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)) {
        Ok(()) => report.changed += 1,
        Err(e) => report
            .failed
            .push((path.to_path_buf(), format!("{}: {e}", path.display()))),
    }
}

/// Change permissions on local paths (Unix). Skips symlinks without following them,
/// traverses directories post-order, and continues past per-item errors.
pub fn local_chmod(
    paths: &[PathBuf],
    mode: u32,
    recursive: bool,
    cancel: &AtomicBool,
) -> Result<BatchReport, String> {
    #[cfg(unix)]
    {
        let mut report = BatchReport::default();
        for p in paths {
            if cancel.load(Ordering::Relaxed) {
                report.cancelled = true;
                break;
            }
            apply_chmod_one(p, mode, recursive, cancel, &mut report);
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
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let mut report = BatchReport::default();
        for p in paths {
            let meta = match std::fs::symlink_metadata(p) {
                Ok(m) => m,
                Err(e) => {
                    report
                        .failed
                        .push((p.clone(), format!("{}: {e}", p.display())));
                    continue;
                }
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            let next = toggle_exec_mode(meta.mode());
            match std::fs::set_permissions(p, std::fs::Permissions::from_mode(next)) {
                Ok(()) => report.changed += 1,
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

#[cfg(unix)]
fn apply_chown_one(
    path: &Path,
    uid: libc::uid_t,
    gid: libc::gid_t,
    recursive: bool,
    cancel: &AtomicBool,
    report: &mut BatchReport,
) {
    use std::os::unix::ffi::OsStrExt;
    if cancel.load(Ordering::Relaxed) {
        report.cancelled = true;
        return;
    }
    let meta = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) => {
            report
                .failed
                .push((path.to_path_buf(), format!("{}: {e}", path.display())));
            return;
        }
    };
    let c = match std::ffi::CString::new(path.as_os_str().as_bytes()) {
        Ok(c) => c,
        Err(_) => {
            report.failed.push((
                path.to_path_buf(),
                crate::i18n::t("경로에 NUL 문자가 있음", "Path contains NUL").to_string(),
            ));
            return;
        }
    };
    // lchown never follows symlinks.
    let rc = unsafe { libc::lchown(c.as_ptr(), uid, gid) };
    if rc != 0 {
        let e = std::io::Error::last_os_error();
        report
            .failed
            .push((path.to_path_buf(), format!("{}: {e}", path.display())));
    } else {
        report.changed += 1;
    }
    if recursive && meta.file_type().is_dir() {
        match std::fs::read_dir(path) {
            Ok(rd) => {
                for entry in rd {
                    if cancel.load(Ordering::Relaxed) {
                        report.cancelled = true;
                        return;
                    }
                    match entry {
                        Ok(e) => apply_chown_one(&e.path(), uid, gid, true, cancel, report),
                        Err(e) => report
                            .failed
                            .push((path.to_path_buf(), format!("{}: {e}", path.display()))),
                    }
                }
            }
            Err(e) => report
                .failed
                .push((path.to_path_buf(), format!("{}: {e}", path.display()))),
        }
    }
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
        for p in paths {
            if cancel.load(Ordering::Relaxed) {
                report.cancelled = true;
                break;
            }
            apply_chown_one(p, uid, gid, spec.recursive, cancel, &mut report);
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
}
