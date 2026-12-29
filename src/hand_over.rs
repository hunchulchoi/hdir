//! HDIR-506: shortcuts, `PATH` and the profile go on starting the hdir of the
//! old folder after a new version was unpacked beside it. The old one then
//! starts the new one in its place (Windows; hdir from a zip).

use crate::cli::{self, Cli};
use crate::unpacked;
use crate::update::{self, Version};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

/// Tells the new one that it was started like this, so that two of them
/// cannot start each other for ever.
pub const VAR: &str = "HDIR_HANDED_OVER";
/// The look at the disk may take this long; then the old one just starts.
const LOOK: Duration = Duration::from_millis(500);
/// A new one that crashes this soon has shown nobody anything.
const START: Duration = Duration::from_secs(10);
/// How a program ends that panicked, and `hdir-gui` when its window could not
/// be opened or broke.
pub const BROKE: u8 = 101;

/// The program to start in the place of the one at `exe`. Nothing for an hdir
/// that has another way to a new version: one that winget installed later is
/// not to start an older folder of Downloads.
fn program_for(
    exe: &Path,
    cargo_bin: Option<&Path>,
    record: &Path,
    current: Version,
) -> Option<PathBuf> {
    let exe = std::fs::canonicalize(exe).ok()?;
    let cargo_bin = cargo_bin.and_then(|p| std::fs::canonicalize(p).ok());
    if update::installed_by_path(&exe, cargo_bin.as_deref()).is_some() {
        return None;
    }
    let gui = exe.file_stem()?.eq_ignore_ascii_case("hdir-gui");
    unpacked::newest(record, current, usize::from(gui), &|path| {
        let go_on = std::sync::atomic::AtomicBool::new(false);
        let digests = crate::checksum::hash_file(path, &go_on, |_| {}).ok()??;
        Some(digests.sha256)
    })
}

/// Only what opens the screen: what is asked of this very program
/// (`--version`), and a mistake in the arguments, it answers itself.
fn opens_the_screen(args: &[OsString]) -> bool {
    matches!(cli::parse_args(args.iter().cloned()), Ok(Cli::Run(_)))
}

/// The arguments, the folder and the environment as they are.
fn command(program: &Path, args: &[OsString]) -> Command {
    let mut command = Command::new(program);
    command.args(args).env(VAR, "1");
    command
}

/// The new one is of no use, so that the old one must start: Windows could not
/// load it (a file that is missing, of another system, or without what is
/// asked of it), or it crashed `after` a moment. Otherwise a broken new
/// version would leave no hdir at all.
fn failed_to_start(code: i32, after: Duration) -> bool {
    const PANIC: u32 = BROKE as u32;
    const CTRL_C: u32 = 0xC000_013A;
    match code.cast_unsigned() {
        0xC000_0135 | 0xC000_0139 | 0xC000_0142 | 0xC000_007B => true,
        CTRL_C => false,
        code => after < START && (code == PANIC || code >= 0xC000_0000),
    }
}

/// Before anything else `main` does with its arguments and before any other
/// thread: start the newer version, if this one has unpacked one, and give
/// its exit code once it has ended. (The window too: the shell, Ctrl+C and a
/// script with `--cwd-file` find what they find without a hand-over.)
/// `None`: this program goes on. Silent.
pub fn hand_over() -> Option<u8> {
    if std::env::var_os(VAR).is_some() {
        // SAFETY: no other thread is running yet (see above).
        unsafe { std::env::remove_var(VAR) };
        return None;
    }
    if !cfg!(windows) {
        return None;
    }
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    // (a program with more rights starts none that lies in Downloads)
    if !opens_the_screen(&args) || crate::platform::with_raised_rights() {
        return None;
    }
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("hdir-hand-over".into())
        .spawn(move || {
            // (one that comes too late reads on beside the program: it changes
            // no environment, and Windows guards its own)
            let _ = tx.send(newer());
        })
        .ok()?;
    let mut command = command(&rx.recv_timeout(LOOK).ok()??, &args);
    // Ctrl+C is the new program's
    let _theirs = crate::term::ChildInterrupts::hold();
    let start = Instant::now();
    let code = command.status().ok()?.code().unwrap_or(1);
    (!failed_to_start(code, start.elapsed())).then(|| u8::try_from(code).unwrap_or(1))
}

/// The program that this one has unpacked itself, if it is newer. Blocks.
fn newer() -> Option<PathBuf> {
    let env = update::Env::real();
    let (exe, record) = (env.exe?, crate::portable::record_beside(&env.state?));
    // (most have none)
    if !record.is_file() {
        return None;
    }
    program_for(&exe, env.cargo_bin.as_deref(), &record, env.current)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    fn args(words: &[&str]) -> Vec<OsString> {
        words.iter().map(OsString::from).collect()
    }

    #[test]
    fn only_a_start_of_the_screen_is_handed_over() {
        for yes in [
            &[][..],
            &["a folder"],
            &["--cwd-file", "C:/임시/it's.txt"],
            &["--cwd-file", "x", "a folder"],
        ] {
            assert!(opens_the_screen(&args(yes)), "{yes:?}");
        }
        for no in [
            &["--version"][..],
            &["--help"],
            &["plugin", "check", "x"],
            &["plugin", "add"],
            &["--no-such-thing"],
            &["--cwd-file"],
        ] {
            assert!(!opens_the_screen(&args(no)), "{no:?}");
        }
    }

    #[test]
    fn the_new_one_gets_all_the_old_one_got() {
        let given = args(&["--cwd-file", "C:/임시/it's \"q\".txt", ""]);
        let command = command(Path::new("new/hdir.exe"), &given);
        assert_eq!(command.get_program(), "new/hdir.exe");
        assert_eq!(command.get_args().collect::<Vec<_>>(), given);
        assert_eq!(command.get_current_dir(), None);
        let envs: Vec<_> = command.get_envs().collect();
        assert_eq!(envs, [(OsStr::new(VAR), Some(OsStr::new("1")))]);
    }

    #[test]
    fn an_hdir_with_another_way_to_a_new_version_starts_none() {
        let t = tempfile::tempdir().unwrap();
        let (record, folder) = (t.path().join("cache/update-programs"), t.path().join("new"));
        std::fs::create_dir(&folder).unwrap();
        let file = |path: &Path| {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "MZ").unwrap();
            path.to_path_buf()
        };
        for name in unpacked::PROGRAMS {
            file(&folder.join(name));
        }
        // (the sum of "MZ")
        let sum = "9b8db510ef42b8ed54a3712636fda55a4f8cfcd5493e20b74ab00cd4f3979f2d";
        let sums = [sum.to_string(), "b".repeat(64)];
        unpacked::keep(&record, Version(9, 0, 0), &folder, &sums).unwrap();
        let get = |exe: PathBuf, cargo: Option<&Path>| {
            program_for(&exe, cargo, &record, Version(0, 1, 1))
        };
        let zip = file(&t.path().join("tools/hdir.exe"));
        assert_eq!(get(zip.clone(), None), Some(folder.join("hdir.exe")));
        let gui = file(&t.path().join("tools/HDIR-GUI.exe"));
        assert_eq!(get(gui, None), Some(folder.join("hdir-gui.exe")));
        // changed later, but still what it was; the other is not
        for name in unpacked::PROGRAMS {
            let file = std::fs::File::options().write(true).open(folder.join(name));
            let later = std::time::SystemTime::now() + Duration::from_secs(60);
            file.unwrap().set_modified(later).unwrap();
        }
        assert_eq!(get(zip.clone(), None), Some(folder.join("hdir.exe")));
        assert_eq!(get(t.path().join("tools/HDIR-GUI.exe"), None), None);
        let cargo = zip.parent();
        assert_eq!(get(zip.clone(), cargo), None);
        for other in ["hunchulchoi.hdir_x/hdir.exe", "target/release/hdir.exe"] {
            assert_eq!(get(file(&t.path().join(other)), None), None, "{other}");
        }
        assert_eq!(get(t.path().join("gone.exe"), None), None);
    }

    #[test]
    fn a_new_version_that_cannot_start_leaves_the_old_one() {
        let (soon, late) = (Duration::from_secs(1), Duration::from_secs(60));
        let failed = |code: u32, after| failed_to_start(code.cast_signed(), after);
        assert!(failed(0xC000_0135, soon) && failed(0xC000_0135, late));
        // a panic, an access violation, an abort
        for crash in [101, 0xC000_0005, 0xC000_0409] {
            assert!(failed(crash, soon), "{crash:x}");
            assert!(!failed(crash, late), "{crash:x}: it was in use");
        }
        for ran in [0, 1, 2, 130, 0xC000_013A] {
            assert!(!failed(ran, soon), "{ran:x}");
        }
    }
}
