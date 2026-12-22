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
    /// Edit as usual, with a hint on the status line about why not sudo.
    EditNote(Note),
}

/// Why `sudoedit` is not offered although the file is not writable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Note {
    /// Windows has no sudo; the editor opens as before.
    WindowsReadOnly,
    /// sudo refuses to edit through a symbolic link.
    Symlink,
    /// The file system is read only: root could not write it either.
    ReadOnlyFs,
}

/// What a local check found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    Writable,
    Denied,
    Symlink,
    ReadOnlyFs,
}

/// Decide from what the check found and the platform.
pub fn gate(access: Access, windows: bool) -> Gate {
    match (access, windows) {
        (Access::Writable, _) => Gate::Edit,
        (Access::Denied, false) => Gate::Ask,
        (Access::Denied, true) => Gate::EditNote(Note::WindowsReadOnly),
        (Access::Symlink, _) => Gate::EditNote(Note::Symlink),
        (Access::ReadOnlyFs, _) => Gate::EditNote(Note::ReadOnlyFs),
    }
}

/// Sort the result of `access` (`Err` holds the errno) into an [`Access`].
pub fn classify(is_symlink: bool, accessible: Result<(), i32>) -> Access {
    match accessible {
        Ok(()) => Access::Writable,
        #[cfg(unix)]
        Err(e) if e == libc::EROFS => Access::ReadOnlyFs,
        Err(_) if is_symlink => Access::Symlink,
        Err(_) => Access::Denied,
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
else d=${f%/*}; [ -w \"${d:-/}\" ]; fi && echo HDIR_ACCESS=W || echo HDIR_ACCESS=N",
    );
    c
}

/// The answer of [`remote_probe_cmd`]: only a clear `N` means no permission
/// (anything else goes on with the normal edit and its own errors).
pub fn probe_denied(stdout: &[u8]) -> bool {
    stdout
        .split(|&b| b == b'\n')
        .filter_map(|l| l.trim_ascii().strip_prefix(b"HDIR_ACCESS="))
        .next_back()
        .is_some_and(|v| v == b"N")
}

/// This computer: may the person edit `path`? Never opens the file.
///
/// `lstat` and `access` run on the UI thread, on purpose: F4 suspends the
/// screen to start the editor anyway, and a worker would only add a round
/// trip. Not a place for a worker.
pub fn local_access(path: &Path) -> Access {
    access_here(path)
}

#[cfg(unix)]
fn access_here(path: &Path) -> Access {
    use std::os::unix::ffi::OsStrExt;
    let check = |p: &Path, mode: libc::c_int| -> Result<(), i32> {
        let c = std::ffi::CString::new(p.as_os_str().as_bytes()).map_err(|_| libc::EINVAL)?;
        // SAFETY: `c` is a valid NUL-terminated string; access only reads it.
        if unsafe { libc::access(c.as_ptr(), mode) } == 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error()
                .raw_os_error()
                .unwrap_or(libc::EACCES))
        }
    };
    match std::fs::symlink_metadata(path) {
        Ok(m) => classify(m.is_symlink(), check(path, libc::R_OK | libc::W_OK)),
        Err(_) => {
            let dir = match path.parent() {
                Some(d) if !d.as_os_str().is_empty() => d,
                _ => Path::new("."),
            };
            classify(false, check(dir, libc::W_OK))
        }
    }
}

#[cfg(not(unix))]
fn access_here(path: &Path) -> Access {
    if std::fs::metadata(path).is_ok_and(|m| m.permissions().readonly()) {
        Access::Denied
    } else {
        Access::Writable
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn gate_asks_only_when_denied_and_not_windows() {
        for win in [false, true] {
            assert_eq!(gate(Access::Writable, win), Gate::Edit);
        }
        assert_eq!(gate(Access::Denied, false), Gate::Ask);
        assert_eq!(
            gate(Access::Denied, true),
            Gate::EditNote(Note::WindowsReadOnly),
            "Windows opens the editor as before"
        );
    }

    #[test]
    fn a_link_or_a_read_only_file_system_is_not_offered_sudo() {
        assert_eq!(gate(Access::Symlink, false), Gate::EditNote(Note::Symlink));
        assert_eq!(
            gate(Access::ReadOnlyFs, false),
            Gate::EditNote(Note::ReadOnlyFs)
        );
    }

    #[cfg(unix)]
    #[test]
    fn classify_sorts_access_errors() {
        assert_eq!(classify(false, Ok(())), Access::Writable);
        assert_eq!(classify(true, Ok(())), Access::Writable, "a writable link");
        assert_eq!(classify(false, Err(libc::EACCES)), Access::Denied);
        assert_eq!(classify(true, Err(libc::EACCES)), Access::Symlink);
        assert_eq!(classify(false, Err(libc::EROFS)), Access::ReadOnlyFs);
        assert_eq!(classify(true, Err(libc::EROFS)), Access::ReadOnlyFs);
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
            c.contains("-w") && c.contains("-r") && c.contains("echo HDIR_ACCESS=N"),
            "{c}"
        );
        assert_eq!(c.matches("/a b/").count(), 1, "{c}");
    }

    #[test]
    fn probe_answer_denies_only_on_the_last_marker_n() {
        assert!(probe_denied(b"HDIR_ACCESS=N\n"));
        assert!(!probe_denied(b"HDIR_ACCESS=W\n"));
        assert!(!probe_denied(b""));
        assert!(!probe_denied(b"N\n"), "a bare N is not the marker");
        assert!(!probe_denied(b"garbage"));
        // a login banner around the answer
        assert!(probe_denied(b"Welcome\nHDIR_ACCESS=N\nbye\r\n"));
        assert!(
            !probe_denied(b"HDIR_ACCESS=N\nHDIR_ACCESS=W\n"),
            "the last wins"
        );
        assert!(!probe_denied(b"N\nHDIR_ACCESS=W\n"));
    }

    #[cfg(unix)]
    fn root() -> bool {
        // SAFETY: geteuid has no preconditions.
        unsafe { libc::geteuid() == 0 }
    }

    /// Gives a folder its mode back when the test ends, even by a panic.
    #[cfg(unix)]
    struct Restore(PathBuf);

    #[cfg(unix)]
    impl Drop for Restore {
        fn drop(&mut self) {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o755));
        }
    }

    #[cfg(unix)]
    #[test]
    fn local_access_sees_modes_without_opening() {
        use std::os::unix::fs::PermissionsExt;
        if root() {
            eprintln!("skipped: root");
            return;
        }
        let t = tempfile::tempdir().unwrap();
        let _restore = Restore(t.path().to_path_buf());
        let f = t.path().join("한글 f.txt");
        std::fs::write(&f, "x").unwrap();
        assert_eq!(local_access(&f), Access::Writable);
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o444)).unwrap();
        assert_eq!(local_access(&f), Access::Denied, "read only");
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o200)).unwrap();
        assert_eq!(local_access(&f), Access::Denied, "not readable");
        // a file that is not there: its folder decides
        let gone = t.path().join("new.txt");
        assert_eq!(local_access(&gone), Access::Writable);
        std::fs::set_permissions(t.path(), std::fs::Permissions::from_mode(0o555)).unwrap();
        assert_eq!(local_access(&gone), Access::Denied, "folder not writable");
    }

    #[cfg(unix)]
    #[test]
    fn local_access_calls_a_denied_link_a_link() {
        use std::os::unix::fs::PermissionsExt;
        if root() {
            eprintln!("skipped: root");
            return;
        }
        let t = tempfile::tempdir().unwrap();
        let f = t.path().join("real.txt");
        std::fs::write(&f, "x").unwrap();
        let l = t.path().join("link.txt");
        std::os::unix::fs::symlink(&f, &l).unwrap();
        assert_eq!(
            local_access(&l),
            Access::Writable,
            "a writable link is fine"
        );
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o444)).unwrap();
        assert_eq!(local_access(&l), Access::Symlink);
        assert_eq!(local_access(&f), Access::Denied);
    }

    #[cfg(windows)]
    #[test]
    fn local_access_sees_the_read_only_attribute() {
        let t = tempfile::tempdir().unwrap();
        let f = t.path().join("a.txt");
        std::fs::write(&f, "x").unwrap();
        assert_eq!(local_access(&f), Access::Writable);
        let original = std::fs::metadata(&f).unwrap().permissions();
        let mut p = original.clone();
        p.set_readonly(true);
        std::fs::set_permissions(&f, p).unwrap();
        assert_eq!(local_access(&f), Access::Denied);
        // put the original permissions back (never `set_readonly(false)`)
        std::fs::set_permissions(&f, original).unwrap();
    }
}
