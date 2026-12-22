//! F4 on a file the person may not write (HDIR-253): the check and the
//! commands for `sudo -e`. All pure; the app asks the question and puts the
//! command on the terminal (sudo needs a tty to ask for a password).

use std::ffi::OsString;
use std::path::Path;

/// What F4 does about permission.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gate {
    /// Edit as usual.
    Edit,
    /// Ask whether to use `sudoedit`.
    Ask,
    /// Windows has no sudo: only say so.
    Notice,
}

/// Decide from "the file is not reachable for editing" and the platform.
pub fn gate(denied: bool, windows: bool) -> Gate {
    match (denied, windows) {
        (false, _) => Gate::Edit,
        (true, false) => Gate::Ask,
        (true, true) => Gate::Notice,
    }
}

/// `sudo -e -- PATH`, an argv for the terminal (no shell).
pub fn local_argv(path: &Path) -> Vec<OsString> {
    ["sudo", "-e", "--"]
        .into_iter()
        .map(OsString::from)
        .chain([path.as_os_str().to_os_string()])
        .collect()
}

/// The environment `sudo -e` gets: `SUDO_EDITOR` is the editor the person
/// normally gets (`$VISUAL`, else `$EDITOR`); none set leaves sudo's own
/// choice. `$EDITOR` itself never runs as root.
pub fn local_env(visual: Option<&str>, editor: Option<&str>) -> Vec<(OsString, OsString)> {
    [visual, editor]
        .into_iter()
        .flatten()
        .find(|s| !s.trim().is_empty())
        .map(|e| (OsString::from("SUDO_EDITOR"), OsString::from(e)))
        .into_iter()
        .collect()
}

/// `sudoedit -- 'PATH'` for the server's shell; the server's own
/// `SUDO_EDITOR`/`VISUAL`/`EDITOR` choose the editor.
pub fn remote_cmd(path: &[u8]) -> Vec<u8> {
    let mut c = b"sudoedit -- ".to_vec();
    c.extend(crate::remote::sh_quote(path));
    c
}

/// The command that prints `W` when the file can be read and written (or,
/// for a file that is not there, its folder written) and `N` when not.
pub fn remote_probe_cmd(path: &[u8]) -> Vec<u8> {
    let mut c = b"f=".to_vec();
    c.extend(crate::remote::sh_quote(path));
    c.extend_from_slice(
        b"; if [ -e \"$f\" ]; then [ -r \"$f\" ] && [ -w \"$f\" ]; \
else d=${f%/*}; [ -w \"${d:-/}\" ]; fi && echo W || echo N",
    );
    c
}

/// The answer of [`remote_probe_cmd`]: only a clear `N` means no permission
/// (anything else goes on with the normal edit and its own errors).
pub fn probe_denied(stdout: &[u8]) -> bool {
    stdout.trim_ascii() == b"N"
}

/// This computer: may the person not edit `path`? Never opens the file.
pub fn local_denied(path: &Path) -> bool {
    denied_here(path)
}

#[cfg(unix)]
fn denied_here(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let ok = |p: &Path, mode: libc::c_int| -> Option<bool> {
        let c = std::ffi::CString::new(p.as_os_str().as_bytes()).ok()?;
        // SAFETY: `c` is a valid NUL-terminated string; access only reads it.
        Some(unsafe { libc::access(c.as_ptr(), mode) } == 0)
    };
    match std::fs::symlink_metadata(path) {
        Ok(_) => ok(path, libc::R_OK | libc::W_OK) == Some(false),
        Err(_) => {
            let dir = match path.parent() {
                Some(d) if !d.as_os_str().is_empty() => d,
                _ => Path::new("."),
            };
            ok(dir, libc::W_OK) == Some(false)
        }
    }
}

#[cfg(not(unix))]
fn denied_here(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.permissions().readonly())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn gate_asks_only_when_denied_and_not_windows() {
        assert_eq!(gate(false, false), Gate::Edit);
        assert_eq!(gate(false, true), Gate::Edit);
        assert_eq!(gate(true, false), Gate::Ask);
        assert_eq!(gate(true, true), Gate::Notice);
    }

    #[test]
    fn local_argv_is_sudo_dash_e_with_the_path_last() {
        let p = PathBuf::from("/etc/한글 'q\"\n-x");
        assert_eq!(
            local_argv(&p),
            ["sudo", "-e", "--", "/etc/한글 'q\"\n-x"].map(OsString::from)
        );
    }

    #[test]
    fn sudo_editor_follows_visual_then_editor() {
        let one = |k: &str, v: &str| vec![(OsString::from(k), OsString::from(v))];
        assert_eq!(
            local_env(Some("code -w"), Some("vim")),
            one("SUDO_EDITOR", "code -w")
        );
        assert_eq!(local_env(None, Some("vim")), one("SUDO_EDITOR", "vim"));
        assert_eq!(
            local_env(Some("  "), Some("vim")),
            one("SUDO_EDITOR", "vim")
        );
        assert!(local_env(None, None).is_empty());
    }

    fn cmd(path: &str) -> String {
        String::from_utf8(remote_cmd(path.as_bytes())).unwrap()
    }

    #[test]
    fn remote_cmd_quotes_awkward_names() {
        assert_eq!(cmd("/etc/hosts"), "sudoedit -- '/etc/hosts'");
        assert_eq!(cmd("/a b/한글.txt"), "sudoedit -- '/a b/한글.txt'");
        assert_eq!(cmd("/it's"), "sudoedit -- '/it'\\''s'");
        assert_eq!(cmd("/a\nb"), "sudoedit -- '/a\nb'");
        assert_eq!(cmd("/d/-rf"), "sudoedit -- '/d/-rf'");
        assert_eq!(cmd("-x"), "sudoedit -- '-x'");
    }

    #[test]
    fn remote_probe_quotes_the_path_once_and_answers_w_or_n() {
        let c = String::from_utf8(remote_probe_cmd("/a b/it's\n한글".as_bytes())).unwrap();
        assert!(c.starts_with("f='/a b/it'\\''s\n한글'"), "{c}");
        assert!(
            c.contains("-w") && c.contains("-r") && c.contains("echo N"),
            "{c}"
        );
        assert_eq!(c.matches("/a b/").count(), 1, "{c}");
    }

    #[test]
    fn probe_answer_denies_only_on_n() {
        assert!(probe_denied(b"N\n"));
        assert!(!probe_denied(b"W\n"));
        assert!(!probe_denied(b""));
        assert!(!probe_denied(b"garbage"));
    }

    #[cfg(unix)]
    fn root() -> bool {
        // SAFETY: geteuid has no preconditions.
        unsafe { libc::geteuid() == 0 }
    }

    #[cfg(unix)]
    #[test]
    fn local_denied_sees_modes_without_opening() {
        use std::os::unix::fs::PermissionsExt;
        if root() {
            eprintln!("skipped: root");
            return;
        }
        let t = tempfile::tempdir().unwrap();
        let f = t.path().join("한글 f.txt");
        std::fs::write(&f, "x").unwrap();
        assert!(!local_denied(&f));
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o444)).unwrap();
        assert!(local_denied(&f), "read only");
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o200)).unwrap();
        assert!(local_denied(&f), "not readable");
        // a file that is not there: its folder decides
        let gone = t.path().join("new.txt");
        assert!(!local_denied(&gone));
        std::fs::set_permissions(t.path(), std::fs::Permissions::from_mode(0o555)).unwrap();
        assert!(local_denied(&gone), "folder not writable");
        std::fs::set_permissions(t.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn local_denied_sees_the_read_only_attribute() {
        let t = tempfile::tempdir().unwrap();
        let f = t.path().join("a.txt");
        std::fs::write(&f, "x").unwrap();
        assert!(!local_denied(&f));
        let mut p = std::fs::metadata(&f).unwrap().permissions();
        p.set_readonly(true);
        std::fs::set_permissions(&f, p.clone()).unwrap();
        assert!(local_denied(&f));
        p.set_readonly(false);
        std::fs::set_permissions(&f, p).unwrap();
    }
}
