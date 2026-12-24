//! Running the commands of [`crate::packages`] (HDIR-340): the [`Runner`]
//! that reaches the package manager and the reading of the list. Everything
//! here blocks: a worker thread only.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::docker::OUTPUT_CAP;
use crate::docker_run::run_capped;
use crate::packages::{
    Listing, PackagesError, brew_installed_args, brew_outdated_args, classify, mark_brew_outdated,
    parse_brew_installed, sort,
};
use crate::services::MISSING_CODE;
use crate::session::CmdOutput;

/// How long a reading command may take (brew is slow on a cold disk).
pub const READ_TIMEOUT: Duration = Duration::from_secs(60);

/// How a package manager is reached. Every command is a full argv.
pub trait Runner: Send + Sync {
    /// Run `argv` to completion without a terminal. A program that is not
    /// there is the exit code [`MISSING_CODE`].
    fn run(&self, argv: &[String], limit: Duration, cancel: &AtomicBool) -> CmdOutput;
    /// The server this is about (`None`: this computer).
    fn host(&self) -> Option<String> {
        None
    }
}

/// Reaches nothing: what tests get, so that none of them can start the real
/// package manager.
pub struct Unavailable;

fn missing(program: &str) -> CmdOutput {
    CmdOutput {
        code: Some(MISSING_CODE),
        stdout: Vec::new(),
        stderr: format!("hdir: {program} not found").into_bytes(),
    }
}

impl Runner for Unavailable {
    fn run(&self, argv: &[String], _l: Duration, _c: &AtomicBool) -> CmdOutput {
        missing(argv.first().map_or("", String::as_str))
    }
}

/// This computer's package manager.
pub struct LocalRunner {
    /// Folders looked in, in this order.
    dirs: Vec<PathBuf>,
}

impl LocalRunner {
    /// The folders of `PATH`, then where Homebrew is by default (an hdir
    /// started from the Dock has a short `PATH`).
    pub fn system() -> Self {
        let path = std::env::var_os("PATH").unwrap_or_default();
        let brew = crate::update::BREW_PREFIXES.map(|p| Path::new(p).join("bin"));
        Self::with_dirs(std::env::split_paths(&path).chain(brew).collect())
    }

    pub fn with_dirs(dirs: Vec<PathBuf>) -> Self {
        LocalRunner { dirs }
    }

    /// A relative folder is not looked in: it would be the one hdir was
    /// started in, whose files must not choose what runs.
    fn find(&self, program: &str) -> Option<PathBuf> {
        let there = self.dirs.iter().filter(|d| d.is_absolute());
        there.map(|d| d.join(program)).find(|p| runs(p))
    }
}

#[cfg(unix)]
fn runs(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn runs(p: &Path) -> bool {
    p.is_file()
}

/// Runs its arguments for reading: from `/` (brew refuses to run in a folder
/// that is gone, as hdir's own may be), fetching nothing, in plain text.
const READ_SCRIPT: &str = "cd /; unset HOMEBREW_COLOR; \
HOMEBREW_NO_AUTO_UPDATE=1 HOMEBREW_NO_COLOR=1; \
export HOMEBREW_NO_AUTO_UPDATE HOMEBREW_NO_COLOR; exec \"$@\"";

impl Runner for LocalRunner {
    fn run(&self, argv: &[String], limit: Duration, cancel: &AtomicBool) -> CmdOutput {
        let Some((name, args)) = argv.split_first() else {
            return missing("");
        };
        let Some(program) = self.find(name) else {
            return missing(name);
        };
        let full: Vec<OsString> = ["/bin/sh", "-c", READ_SCRIPT, "sh"]
            .iter()
            .filter(|_| cfg!(unix)) // there is no brew on Windows
            .map(OsString::from)
            .chain([program.into_os_string()])
            .chain(args.iter().map(OsString::from))
            .collect();
        run_capped(&full, limit, cancel, OUTPUT_CAP)
    }
}

/// The output of a command that ended well, or why it did not.
fn answer(r: &dyn Runner, argv: &[String], cancel: &AtomicBool) -> Result<Vec<u8>, PackagesError> {
    let out = r.run(argv, READ_TIMEOUT, cancel);
    if out.code == Some(0) {
        Ok(out.stdout)
    } else {
        Err(classify(out.code, &String::from_utf8_lossy(&out.stderr)))
    }
}

/// Homebrew's installed packages, the ones with a newer version marked and
/// first. Without an answer about newer versions the list has a note: it
/// must not look as if everything were up to date.
pub fn fetch_brew(r: &dyn Runner, cancel: &AtomicBool) -> Result<Listing, PackagesError> {
    let out = answer(r, &brew_installed_args(), cancel)?;
    let mut packages = parse_brew_installed(&out)?;
    let mut notes = Vec::new();
    // the window is closed: nobody waits for the rest
    if !cancel.load(Ordering::SeqCst) {
        let marked = answer(r, &brew_outdated_args(), cancel)
            .and_then(|out| mark_brew_outdated(&mut packages, &out));
        if let Err(e) = marked {
            let why = e.message();
            notes.push(crate::tr!(
                "새 버전을 확인하지 못함: {why}",
                "Could not check for newer versions: {why}"
            ));
        }
    }
    sort(&mut packages);
    Ok(Listing { packages, notes })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::packages::tests::{INSTALLED, OUTDATED};
    use std::sync::Mutex;
    use std::sync::atomic::Ordering;

    struct Fake {
        installed: CmdOutput,
        outdated: CmdOutput,
        cancel_after_first: bool,
        asked: Mutex<Vec<String>>,
    }

    fn out(code: i32, stdout: &str, stderr: &str) -> CmdOutput {
        CmdOutput {
            code: Some(code),
            stdout: stdout.into(),
            stderr: stderr.into(),
        }
    }

    fn fake(installed: CmdOutput, outdated: CmdOutput) -> Fake {
        Fake {
            installed,
            outdated,
            cancel_after_first: false,
            asked: Mutex::default(),
        }
    }

    impl Runner for Fake {
        fn run(&self, argv: &[String], _l: Duration, cancel: &AtomicBool) -> CmdOutput {
            self.asked.lock().unwrap().push(argv.join(" "));
            if self.cancel_after_first {
                cancel.store(true, Ordering::SeqCst);
            }
            let o = if argv[1] == "info" {
                &self.installed
            } else {
                &self.outdated
            };
            CmdOutput {
                code: o.code,
                stdout: o.stdout.clone(),
                stderr: o.stderr.clone(),
            }
        }
    }

    fn go(f: &Fake) -> Result<Listing, PackagesError> {
        fetch_brew(f, &AtomicBool::new(false))
    }

    #[test]
    fn the_list_has_the_newer_versions_first() {
        let l = go(&fake(out(0, INSTALLED, ""), out(0, OUTDATED, ""))).unwrap();
        assert_eq!(l.packages.len(), 4);
        assert_eq!(l.packages[0].available.as_deref(), Some("1.6.6"));
        assert!(l.notes.is_empty());
    }

    #[test]
    fn no_answer_about_newer_versions_keeps_the_list_and_says_so() {
        for bad in [out(1, "", "Error: offline"), out(0, "{", "")] {
            let l = go(&fake(out(0, INSTALLED, ""), bad)).unwrap();
            assert_eq!(l.packages.len(), 4);
            assert!(l.packages.iter().all(|p| p.available.is_none()));
            assert_eq!(l.notes.len(), 1);
        }
    }

    #[test]
    fn a_failed_list_is_the_reason_and_asks_nothing_more() {
        let f = fake(out(1, "", "Error: broken"), out(0, OUTDATED, ""));
        assert_eq!(go(&f), Err(PackagesError::Other("Error: broken".into())));
        assert_eq!(f.asked.lock().unwrap().len(), 1);
        let gone = fetch_brew(&Unavailable, &AtomicBool::new(false));
        assert_eq!(gone, Err(PackagesError::Missing));
    }

    #[test]
    fn a_closed_window_stops_before_the_second_command() {
        let mut f = fake(out(0, INSTALLED, ""), out(0, OUTDATED, ""));
        f.cancel_after_first = true;
        let _ = go(&f);
        assert_eq!(f.asked.lock().unwrap().len(), 1);
    }

    #[cfg(unix)]
    mod local {
        use super::*;
        use std::os::unix::fs::PermissionsExt;

        fn program(dir: &Path, name: &str, body: &str, mode: u32) {
            let p = dir.join(name);
            std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(mode)).unwrap();
        }

        fn words(a: &[&str]) -> Vec<String> {
            a.iter().map(|s| s.to_string()).collect()
        }

        #[test]
        fn brew_is_run_from_the_first_folder_that_has_it_and_updates_nothing() {
            let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
            program(a.path(), "brew", "echo wrong", 0o644);
            program(
                b.path(),
                "brew",
                r#"printf '%s|' "$HOMEBREW_NO_AUTO_UPDATE" "$HOMEBREW_NO_COLOR" "${HOMEBREW_COLOR-unset}" "$PWD" "$@""#,
                0o755,
            );
            let r = LocalRunner::with_dirs(vec![a.path().into(), b.path().into()]);
            let o = r.run(
                &words(&["brew", "info", "a b"]),
                READ_TIMEOUT,
                &AtomicBool::new(false),
            );
            assert_eq!(o.code, Some(0), "{}", String::from_utf8_lossy(&o.stderr));
            assert_eq!(String::from_utf8_lossy(&o.stdout), "1|1|unset|/|info|a b|");
        }

        #[test]
        fn a_program_that_is_nowhere_is_missing() {
            let d = tempfile::tempdir().unwrap();
            // a relative folder in PATH would be the panel's: never looked in
            let r = LocalRunner::with_dirs(vec![d.path().into(), ".".into(), "".into()]);
            let o = r.run(&words(&["brew"]), READ_TIMEOUT, &AtomicBool::new(false));
            assert_eq!(o.code, Some(MISSING_CODE));
        }
    }

    /// The real one, read only: `cargo test --lib packages -- --ignored`.
    #[test]
    #[ignore = "asks the Homebrew of this computer"]
    fn the_real_brew_is_read() {
        let l = fetch_brew(&LocalRunner::system(), &AtomicBool::new(false)).unwrap();
        assert!(!l.packages.is_empty());
        let odd: Vec<_> = l.packages.iter().filter(|p| !p.usable).collect();
        assert!(odd.is_empty(), "{odd:?}");
        let newer = l.packages.iter().filter(|p| p.available.is_some()).count();
        println!(
            "{} packages, {newer} newer, {:?}",
            l.packages.len(),
            l.notes
        );
    }
}
