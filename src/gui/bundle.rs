//! `hdir.app` (HDIR-304): what changes when macOS starts `hdir-gui` from
//! Finder or the Dock. It then runs in `/` with a short `PATH`, none of the
//! shell's environment and a stderr nobody reads.
//!
//! The decisions and command lines are pure; [`output_within`] is the only
//! thing that runs a program. `hdir-gui` applies the result (macOS only)
//! before anything else starts.

use std::ffi::{OsStr, OsString};
use std::io::{Read, Seek};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// How hdir was started.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Started {
    /// Not from a shell: the environment is bare and stderr is not seen.
    pub no_shell: bool,
    /// Start in the home folder (a folder given on the command line still wins).
    pub go_home: bool,
}

/// Whether `exe` is the program of an application bundle.
pub fn exe_in_bundle(exe: &Path) -> bool {
    let mut up = exe.ancestors().skip(1);
    let mut next = || up.next().and_then(Path::file_name);
    next() == Some(OsStr::new("MacOS"))
        && next() == Some(OsStr::new("Contents"))
        && next().is_some_and(|n| Path::new(n).extension() == Some(OsStr::new("app")))
}

/// `tty`: stdin or stderr is a terminal.
pub fn started(exe: Option<&Path>, cwd: Option<&Path>, tty: bool) -> Started {
    let bundle = exe.is_some_and(exe_in_bundle);
    let at_root = cwd == Some(Path::new("/"));
    Started {
        no_shell: !tty && (bundle || at_root),
        go_home: at_root && (bundle || !tty),
    }
}

const BEFORE: &str = "__HDIR_PATH__";
const AFTER: &str = "__HDIR_END__";

/// The longest a start waits for the login shell, and for each other command.
pub const COMMAND_WAIT: Duration = Duration::from_secs(3);

/// The command that prints the login shell's `PATH`.
pub fn shell_argv(shell: Option<&OsStr>) -> Vec<OsString> {
    let shell = shell
        .filter(|s| Path::new(s).has_root())
        .unwrap_or(OsStr::new("/bin/zsh"));
    // fish joins a quoted `$PATH` with `:` too
    let print = format!("printf '\\n{BEFORE}%s{AFTER}\\n' \"$PATH\"");
    vec![shell.into(), "-l".into(), "-c".into(), print.into()]
}

/// The `PATH` in the output of [`shell_argv`], whatever the rc files printed
/// around it.
pub fn marked_path(out: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(out);
    let (_, rest) = text.rsplit_once(BEFORE)?;
    let (path, _) = rest.split_once(AFTER)?;
    // a lossy folder name would name another folder
    (!path.is_empty() && !path.contains('\u{fffd}')).then(|| path.to_string())
}

/// What launchd gives, for when even that is missing.
const SYSTEM_PATH: &str = "/usr/bin:/bin:/usr/sbin:/sbin";

/// The `PATH` to run with: the login shell's (if it could be read), what hdir
/// was given, and the usual folders of installed programs that are missing.
pub fn merged_path(
    current: &str,
    login: Option<&str>,
    home: Option<&Path>,
    exists: impl Fn(&Path) -> bool,
) -> String {
    let mut usual = vec![
        PathBuf::from("/opt/homebrew/bin"),
        PathBuf::from("/usr/local/bin"),
    ];
    // text, not `join`: this is a macOS `PATH` wherever it is tested
    usual.extend(
        home.and_then(Path::to_str)
            .map(|h| PathBuf::from(format!("{h}/.cargo/bin"))),
    );
    let usual = usual
        .iter()
        .filter(|p| exists(p))
        .filter_map(|p| p.to_str());
    let current = current.split(':');
    // the user's own order stands; without it an installed program (a newer
    // git) comes before the system's, as a shell has it
    let all: Vec<&str> = match login {
        Some(login) => login.split(':').chain(current).chain(usual).collect(),
        None => usual.chain(current).collect(),
    };
    let mut kept: Vec<&str> = Vec::new();
    for dir in all {
        if Path::new(dir).has_root() && !kept.contains(&dir) {
            kept.push(dir);
        }
    }
    kept.join(":")
}

/// The command that prints the user's preferred languages.
pub fn languages_argv() -> Vec<OsString> {
    ["/usr/bin/defaults", "read", "-g", "AppleLanguages"]
        .map(OsString::from)
        .into()
}

/// The `LANG` for the first of those languages.
pub fn locale_for(languages: &[u8]) -> &'static str {
    let text = String::from_utf8_lossy(languages);
    let first = text.trim_start_matches(|c: char| !c.is_ascii_alphabetic());
    let code = first.split(|c: char| !c.is_ascii_alphabetic()).next();
    if code == Some("ko") {
        "ko_KR.UTF-8"
    } else {
        "en_US.UTF-8"
    }
}

/// The variables to set for a start without a shell. `run` gives the output
/// of a command, or `None` when it cannot be run or takes too long. Both
/// commands run at once, and no thread of this is left when it returns.
pub fn environment(
    var: impl Fn(&str) -> Option<String>,
    home: Option<&Path>,
    exists: impl Fn(&Path) -> bool,
    run: impl Fn(&[OsString]) -> Option<Vec<u8>> + Sync,
) -> Vec<(&'static str, String)> {
    let set = |k: &str| var(k).filter(|v| !v.is_empty());
    let shell = set("SHELL").map(OsString::from);
    // without a locale hdir would speak English, and so would what it runs
    let no_locale = ["LC_ALL", "LC_MESSAGES", "LANG"]
        .into_iter()
        .all(|k| set(k).is_none_or(|v| crate::i18n::is_blank(&v)));
    let (login, languages) = std::thread::scope(|scope| {
        let languages = no_locale.then(|| scope.spawn(|| run(&languages_argv())));
        let login = run(&shell_argv(shell.as_deref())).and_then(|out| marked_path(&out));
        // joined by hand: the scope alone does not wait for the thread's end
        (login, languages.and_then(|t| t.join().ok().flatten()))
    });
    let current = set("PATH").unwrap_or_else(|| SYSTEM_PATH.to_string());
    let path = merged_path(&current, login.as_deref(), home, exists);
    let mut vars = vec![("PATH", path)];
    if let Some(languages) = languages {
        vars.push(("LANG", locale_for(&languages).to_string()));
    }
    vars
}

/// The most that is read of a command's output.
const OUTPUT_LIMIT: u64 = 64 * 1024;

/// The standard output of `argv`, waiting at most `limit`. A command that
/// takes longer is killed, and what it had printed is returned.
///
/// The output goes to a file, so no thread waits on a pipe that a program left
/// running by an rc file would hold open: the caller may still set variables.
pub fn output_within(argv: &[OsString], limit: Duration) -> Option<Vec<u8>> {
    let (program, args) = argv.split_first()?;
    let mut out = tempfile::tempfile().ok()?;
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(out.try_clone().ok()?)
        .stderr(Stdio::null());
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    let mut child = command.spawn().ok()?;
    let until = Instant::now() + limit;
    while matches!(child.try_wait(), Ok(None)) {
        if Instant::now() >= until {
            #[cfg(unix)]
            // SAFETY: no memory is passed; the group is the child's own, and
            // the child is not yet waited for, so its id is not reused.
            unsafe {
                libc::killpg(child.id() as libc::pid_t, libc::SIGKILL);
            }
            let _ = child.kill();
            let _ = child.wait();
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    out.rewind().ok()?;
    let mut bytes = Vec::new();
    out.take(OUTPUT_LIMIT).read_to_end(&mut bytes).ok()?;
    Some(bytes)
}

/// The most of an error that an alert shows.
const ALERT_CHARS: usize = 2000;

/// The command that shows `error` in an alert, when nobody would see it on
/// stderr.
pub fn alert_argv(started: Started, error: Option<&str>) -> Option<Vec<OsString>> {
    let error = error.filter(|_| started.no_shell)?;
    let message: String = error.chars().take(ALERT_CHARS).collect();
    let title = crate::tr!("hdir가 오류로 끝났습니다", "hdir stopped with an error");
    // the text is given to the script, never written into it: nothing in an
    // error can be read as AppleScript
    let mut argv: Vec<OsString> = [
        "/usr/bin/osascript",
        "-e",
        "on run argv",
        "-e",
        "display alert (item 1 of argv) message (item 2 of argv) as critical",
        "-e",
        "end run",
    ]
    .map(OsString::from)
    .into();
    argv.push(title.into());
    argv.push(message.replace('\0', " ").into());
    Some(argv)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::{Lang, with_lang};

    const BUNDLE_EXE: &str = "/Users/u/Applications/hdir.app/Contents/MacOS/hdir-gui";
    const NO_SHELL: Started = Started {
        no_shell: true,
        go_home: true,
    };

    fn words(a: &[OsString]) -> Vec<&str> {
        a.iter().map(|s| s.to_str().unwrap()).collect()
    }

    fn start(exe: &str, cwd: &str, tty: bool) -> Started {
        started(Some(Path::new(exe)), Some(Path::new(cwd)), tty)
    }

    #[test]
    fn only_contents_macos_of_an_app_is_a_bundle_program() {
        for yes in [
            BUNDLE_EXE,
            "/opt/homebrew/Cellar/hdir-gui/0.1.11/hdir.app/Contents/MacOS/hdir-gui",
            "/T/내 '앱' \"1\".app/Contents/MacOS/x",
        ] {
            assert!(exe_in_bundle(Path::new(yes)), "{yes}");
        }
        for no in [
            "/opt/homebrew/bin/hdir-gui",
            "/T/hdir.app/hdir-gui",
            "/T/hdir/Contents/MacOS/hdir-gui",
            "/T/hdir.app/Contents/Resources/hdir-gui",
        ] {
            assert!(!exe_in_bundle(Path::new(no)), "{no}");
        }
    }

    #[test]
    fn a_start_from_finder_has_no_shell_and_goes_home() {
        assert_eq!(start(BUNDLE_EXE, "/", false), NO_SHELL);
        // not from a bundle, but started the same way
        assert_eq!(start("/opt/homebrew/bin/hdir-gui", "/", false), NO_SHELL);
    }

    #[test]
    fn a_start_from_a_shell_keeps_its_folder_and_environment() {
        let kept = Started {
            no_shell: false,
            go_home: false,
        };
        assert_eq!(start("/usr/local/bin/hdir-gui", "/", true), kept);
        assert_eq!(start("/usr/local/bin/hdir-gui", "/tmp", false), kept);
        assert_eq!(start(BUNDLE_EXE, "/tmp", true), kept);
        assert_eq!(started(None, None, false), kept);
        // the bundle's program typed in `/`: the shell's environment stays
        let at_root = Started {
            no_shell: false,
            go_home: true,
        };
        assert_eq!(start(BUNDLE_EXE, "/", true), at_root);
        // `open` with a folder of its own: not `/`
        let elsewhere = Started {
            no_shell: true,
            go_home: false,
        };
        assert_eq!(start(BUNDLE_EXE, "/tmp", false), elsewhere);
    }

    #[test]
    fn the_login_shell_is_asked_for_its_path() {
        let argv = shell_argv(Some(OsStr::new("/opt/my shell/fish")));
        assert_eq!(words(&argv)[..3], ["/opt/my shell/fish", "-l", "-c"]);
        assert!(words(&argv)[3].contains("\"$PATH\""));
        // unset, empty or not a full path: the system's shell
        for bad in [None, Some(""), Some("zsh")] {
            assert_eq!(words(&shell_argv(bad.map(OsStr::new)))[0], "/bin/zsh");
        }
    }

    #[cfg(unix)]
    #[test]
    fn the_path_is_found_between_what_rc_files_print() {
        let mut argv = shell_argv(Some(OsStr::new("/bin/sh")));
        argv[1] = "-c".into();
        argv[2] = format!("echo hello; PATH='/a b:/한글'; {}", words(&argv)[3]).into();
        argv.truncate(3);
        let out = output_within(&argv, Duration::from_secs(10)).unwrap();
        assert_eq!(marked_path(&out).as_deref(), Some("/a b:/한글"));
        assert_eq!(marked_path(b"/usr/bin:/bin"), None);
        assert_eq!(marked_path(b"__HDIR_PATH__/usr/bin"), None);
        assert_eq!(marked_path(b"__HDIR_PATH____HDIR_END__"), None);
    }

    #[test]
    fn the_login_path_comes_first_and_missing_folders_are_added_at_the_end() {
        let got = merged_path(
            "/usr/bin:/bin",
            Some("/my 'tools':/usr/bin:relative::/usr/bin"),
            Some(Path::new("/Users/홍 길동")),
            |_| true,
        );
        assert_eq!(
            got,
            "/my 'tools':/usr/bin:/bin:/opt/homebrew/bin:/usr/local/bin:/Users/홍 길동/.cargo/bin"
        );
    }

    #[test]
    fn without_a_login_path_the_installed_folders_come_first() {
        let home = Some(Path::new("/h"));
        let got = merged_path("/usr/bin:/bin", None, home, |_| true);
        assert_eq!(
            got,
            "/opt/homebrew/bin:/usr/local/bin:/h/.cargo/bin:/usr/bin:/bin"
        );
        // only what exists, and nothing twice
        let got = merged_path("/usr/local/bin:/bin", None, home, |p| {
            p != Path::new("/h/.cargo/bin")
        });
        assert_eq!(got, "/opt/homebrew/bin:/usr/local/bin:/bin");
    }

    #[test]
    fn the_first_preferred_language_picks_the_locale() {
        assert_eq!(
            words(&languages_argv()),
            ["/usr/bin/defaults", "read", "-g", "AppleLanguages"]
        );
        assert_eq!(
            locale_for(b"(\n    \"ko-KR\",\n    \"en-KR\"\n)\n"),
            "ko_KR.UTF-8"
        );
        assert_eq!(locale_for(b"(\n    ko\n)\n"), "ko_KR.UTF-8");
        assert_eq!(
            locale_for(b"(\n    \"en-US\",\n    \"ko-KR\"\n)\n"),
            "en_US.UTF-8"
        );
        assert_eq!(locale_for(b""), "en_US.UTF-8");
    }

    fn fake(argv: &[OsString]) -> Option<Vec<u8>> {
        Some(match argv[0].to_str()? {
            "/usr/bin/defaults" => b"(\n \"ko-KR\"\n)".to_vec(),
            _ => b"__HDIR_PATH__/login/bin__HDIR_END__".to_vec(),
        })
    }

    #[test]
    fn a_bare_environment_gets_a_path_and_a_locale() {
        let var = |k: &str| (k == "PATH").then(|| "/usr/bin".to_string());
        let got = environment(var, None, |_| false, fake);
        assert_eq!(
            got,
            [
                ("PATH", "/login/bin:/usr/bin".to_string()),
                ("LANG", "ko_KR.UTF-8".to_string())
            ]
        );
    }

    #[test]
    fn a_set_locale_is_kept_and_a_failed_shell_falls_back() {
        let var = |k: &str| (k == "LANG").then(|| "C".to_string());
        let got = environment(var, None, |p| p == Path::new("/usr/local/bin"), |_| None);
        // no PATH at all: the system's folders too
        let path = "/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin";
        assert_eq!(got, [("PATH", path.to_string())]);
    }

    #[test]
    fn a_blank_locale_is_no_locale() {
        for blank in ["", "  ", "\t\n"] {
            let var = |k: &str| (k != "PATH" && k != "SHELL").then(|| blank.to_string());
            let got = environment(var, None, |_| false, fake);
            assert_eq!(
                got.last(),
                Some(&("LANG", "ko_KR.UTF-8".to_string())),
                "{blank:?}"
            );
        }
    }

    #[test]
    fn the_two_probes_wait_at_the_same_time() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let (begun, met) = (AtomicUsize::new(0), AtomicUsize::new(0));
        environment(
            |_| None,
            None,
            |_| false,
            |argv| {
                begun.fetch_add(1, Ordering::SeqCst);
                // the other one starts while this one is still running
                let until = Instant::now() + Duration::from_secs(2);
                while begun.load(Ordering::SeqCst) < 2 && Instant::now() < until {
                    std::thread::sleep(Duration::from_millis(1));
                }
                met.fetch_add(
                    usize::from(begun.load(Ordering::SeqCst) == 2),
                    Ordering::SeqCst,
                );
                fake(argv)
            },
        );
        assert_eq!(begun.load(Ordering::SeqCst), 2);
        assert_eq!(met.load(Ordering::SeqCst), 2);
    }

    /// Whether process `pid` has ended (a zombie nobody reaps has: a
    /// container's first process may not).
    #[cfg(unix)]
    fn gone(pid: libc::pid_t) -> bool {
        // SAFETY: signal 0 only asks whether the process is there.
        let none = unsafe { libc::kill(pid, 0) } == -1
            && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH);
        none || std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|s| {
            s.rsplit_once(") ")
                .is_some_and(|(_, rest)| rest.starts_with('Z'))
        })
    }

    #[cfg(unix)]
    #[test]
    fn a_command_that_hangs_is_not_waited_for() {
        // `$0` of each script is a file of its own
        let t = tempfile::tempdir().unwrap();
        let file = t.path().join("내 'pid'");
        let sh = |script: &str| -> Vec<OsString> {
            let mut argv: Vec<OsString> = ["/bin/sh", "-c", script].map(OsString::from).into();
            argv.push(file.clone().into());
            argv
        };
        let out = output_within(
            &sh("sleep 30 & echo $! > \"$0\"; echo early; wait"),
            Duration::from_secs(5),
        );
        assert_eq!(out.as_deref(), Some(&b"early\n"[..]));
        // what the command had started is killed with it
        let pid = std::fs::read_to_string(&file).unwrap();
        let pid: libc::pid_t = pid.trim().parse().unwrap();
        let until = Instant::now() + Duration::from_secs(5);
        while !gone(pid) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(gone(pid), "{pid} is left running");
        std::fs::remove_file(&file).unwrap();
        // nor is one that leaves a program holding its output
        let out = output_within(
            &sh("{ sleep 1; : > \"$0\"; } & echo done"),
            Duration::from_secs(20),
        );
        assert_eq!(out.as_deref(), Some(&b"done\n"[..]));
        assert!(!file.exists(), "the background program was waited for");
        let none = [OsString::from("/nonexistent/셸")];
        assert_eq!(output_within(&none, Duration::from_secs(1)), None);
    }

    #[test]
    fn an_error_is_shown_only_when_stderr_would_be_lost() {
        let shell = Started {
            no_shell: false,
            go_home: false,
        };
        assert_eq!(alert_argv(shell, Some("x")), None);
        assert_eq!(alert_argv(NO_SHELL, None), None);
    }

    #[test]
    fn the_alert_text_is_an_argument_not_part_of_the_script() {
        let error = "no font \"D2\" in C:\\x\n'; do shell script \"id\" --\n한글";
        let argv = with_lang(Lang::En, || alert_argv(NO_SHELL, Some(error))).unwrap();
        assert_eq!(
            words(&argv),
            [
                "/usr/bin/osascript",
                "-e",
                "on run argv",
                "-e",
                "display alert (item 1 of argv) message (item 2 of argv) as critical",
                "-e",
                "end run",
                "hdir stopped with an error",
                error,
            ]
        );
        let ko = with_lang(Lang::Ko, || alert_argv(NO_SHELL, Some("e"))).unwrap();
        assert_eq!(words(&ko)[7], "hdir가 오류로 끝났습니다");
    }

    #[test]
    fn a_huge_error_still_fits_on_the_command_line() {
        let error = "가".repeat(100_000);
        let argv = alert_argv(NO_SHELL, Some(&error)).unwrap();
        assert_eq!(words(&argv)[8].chars().count(), 2000);
    }
}
