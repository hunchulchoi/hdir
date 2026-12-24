//! `hdir.app` (HDIR-304): what changes when macOS starts `hdir-gui` from
//! Finder or the Dock, that is, as the program of the bundle. It then runs in `/` with a short `PATH`, none of the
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

/// `tty`: stdin or stderr is a terminal. Only the program of a bundle counts
/// as opened from Finder; run from a shell it keeps what the shell gave it.
pub fn started(exe: Option<&Path>, cwd: Option<&Path>, tty: bool) -> Started {
    let bundle = exe.is_some_and(exe_in_bundle);
    Started {
        no_shell: bundle && !tty,
        go_home: bundle && cwd == Some(Path::new("/")),
    }
}

/// The longest a start waits for the login shell, and for each other command.
pub const COMMAND_WAIT: Duration = Duration::from_secs(3);

const BEFORE: &[u8] = b"__HDIR_ENV__";
const AFTER: &[u8] = b"__HDIR_END__";

/// The shell to ask: `SHELL`, else the user's own, else macOS's.
pub fn login_shell(var: Option<&OsStr>, passwd: impl FnOnce() -> Option<OsString>) -> OsString {
    let full = |s: &OsStr| Path::new(s).has_root();
    var.filter(|s| full(s))
        .map(OsStr::to_os_string)
        .or_else(|| passwd().filter(|s| full(s)))
        .unwrap_or_else(|| "/bin/zsh".into())
}

/// The shell of the user's entry in the password file.
#[cfg(unix)]
pub fn passwd_shell() -> Option<OsString> {
    use std::os::unix::ffi::OsStringExt;
    let mut entry = std::mem::MaybeUninit::<libc::passwd>::uninit();
    let mut text = vec![0 as libc::c_char; 16 * 1024];
    let mut found = std::ptr::null_mut();
    // SAFETY: the entry and the buffer for its strings live through the call,
    // and the length given is the buffer's.
    let failed = unsafe {
        libc::getpwuid_r(
            libc::getuid(),
            entry.as_mut_ptr(),
            text.as_mut_ptr(),
            text.len(),
            &mut found,
        )
    };
    if failed != 0 || found.is_null() {
        return None;
    }
    // SAFETY: `found` is the filled entry; its strings are in `text`.
    let shell = unsafe { (*found).pw_shell };
    // SAFETY: a field that is there is a string ending in NUL.
    let shell = (!shell.is_null()).then(|| unsafe { std::ffi::CStr::from_ptr(shell) })?;
    Some(OsString::from_vec(shell.to_bytes().to_vec()))
}

#[cfg(not(unix))]
pub fn passwd_shell() -> Option<OsString> {
    None
}

/// The command that prints the variables of the login shell.
pub fn shell_argv(shell: &OsStr) -> Vec<OsString> {
    // `env` rather than `$PATH`: every shell exports the same way (fish's
    // lists too), and NUL keeps a value with line breaks whole
    let print = "printf '\\n__HDIR_ENV__'; /usr/bin/env -0; printf '__HDIR_END__\\n'";
    // interactive too: many set their variables in `.zshrc`
    let mut argv = vec![shell.into()];
    argv.extend(["-i", "-l", "-c", print].map(OsString::from));
    argv
}

/// The variables hdir reads, from the output of [`shell_argv`], whatever the
/// rc files printed around it. Nothing when the output is cut off.
pub fn shell_variables(out: &[u8]) -> Vec<(String, String)> {
    let start = out.windows(BEFORE.len()).position(|w| w == BEFORE);
    let Some(rest) = start.map(|at| &out[at + BEFORE.len()..]) else {
        return Vec::new();
    };
    let Some(end) = rest.windows(AFTER.len()).rposition(|w| w == AFTER) else {
        return Vec::new();
    };
    rest[..end]
        .split(|&b| b == 0)
        // a value that is not UTF-8 would be changed by reading it as such
        .filter_map(|entry| std::str::from_utf8(entry).ok()?.split_once('='))
        .filter(|(name, value)| match *name {
            "PATH" => !value.is_empty(),
            // a relative folder would depend on where hdir happens to be
            "XDG_CONFIG_HOME" | "XDG_DATA_HOME" => value.starts_with('/'),
            _ => name.starts_with("HDIR_"),
        })
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .collect()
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
///
/// From the login shell: `PATH`, merged with the one hdir was given, and the
/// folders and `HDIR_*` settings hdir reads, where it has none of its own.
pub fn environment(
    var: impl Fn(&str) -> Option<String>,
    passwd: impl FnOnce() -> Option<OsString>,
    home: Option<&Path>,
    exists: impl Fn(&Path) -> bool,
    run: impl Fn(&[OsString]) -> Option<Vec<u8>> + Sync,
) -> Vec<(String, String)> {
    let set = |k: &str| var(k).filter(|v| !v.is_empty());
    let shell = login_shell(set("SHELL").as_deref().map(OsStr::new), passwd);
    // without a locale hdir would speak English, and so would what it runs
    let no_locale = ["LC_ALL", "LC_MESSAGES", "LANG"]
        .into_iter()
        .all(|k| set(k).is_none_or(|v| crate::i18n::is_blank(&v)));
    let (login, languages) = std::thread::scope(|scope| {
        let languages = no_locale.then(|| scope.spawn(|| run(&languages_argv())));
        let login = run(&shell_argv(&shell)).map(|out| shell_variables(&out));
        // joined by hand: the scope alone does not wait for the thread's end
        (login, languages.and_then(|t| t.join().ok().flatten()))
    });
    let (path, others): (Vec<_>, Vec<_>) = login
        .unwrap_or_default()
        .into_iter()
        .partition(|(name, _)| name == "PATH");
    let current = set("PATH").unwrap_or_else(|| SYSTEM_PATH.to_string());
    let login_path = path.first().map(|(_, value)| value.as_str());
    let path = merged_path(&current, login_path, home, exists);
    let mut vars = vec![("PATH".to_string(), path)];
    vars.extend(others.into_iter().filter(|(name, _)| var(name).is_none()));
    if let Some(languages) = languages {
        vars.push(("LANG".to_string(), locale_for(&languages).to_string()));
    }
    vars
}

/// The most that is read of a command's output.
const OUTPUT_LIMIT: u64 = 1024 * 1024;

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
    // a session of its own, so a process group too: an interactive shell
    // finds no terminal to take (and to be stopped by)
    #[cfg(unix)]
    // SAFETY: `setsid` may be called between fork and exec, and nothing else
    // is done there.
    unsafe {
        std::os::unix::process::CommandExt::pre_exec(&mut command, || {
            libc::setsid();
            Ok(())
        });
    }
    let mut child = command.spawn().ok()?;
    if !exited_within(|| child.try_wait().map(|status| status.is_some()), limit) {
        #[cfg(unix)]
        // SAFETY: no memory is passed; the group is the child's own, and
        // the child is not yet waited for, so its id is not reused.
        unsafe {
            libc::killpg(child.id() as libc::pid_t, libc::SIGKILL);
        }
        let _ = child.kill();
        let _ = child.wait();
    }
    out.rewind().ok()?;
    let mut bytes = Vec::new();
    out.take(OUTPUT_LIMIT).read_to_end(&mut bytes).ok()?;
    Some(bytes)
}

/// Whether a command ended by itself within `limit`, as `poll` tells. Not
/// when asking fails: it may still be running, and is ended then.
fn exited_within(mut poll: impl FnMut() -> std::io::Result<bool>, limit: Duration) -> bool {
    let until = Instant::now() + limit;
    loop {
        match poll() {
            Ok(true) => return true,
            Ok(false) if Instant::now() < until => std::thread::sleep(Duration::from_millis(5)),
            _ => return false,
        }
    }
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
    }

    #[test]
    fn a_start_from_a_shell_keeps_its_folder_and_environment() {
        let kept = Started {
            no_shell: false,
            go_home: false,
        };
        assert_eq!(start("/usr/local/bin/hdir-gui", "/", true), kept);
        // only a bundle's program is an app launch, however it looks else
        assert_eq!(start("/opt/homebrew/bin/hdir-gui", "/", false), kept);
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
    fn the_login_shell_is_asked_for_its_variables() {
        let argv = shell_argv(OsStr::new("/opt/my shell/fish"));
        assert_eq!(words(&argv)[..4], ["/opt/my shell/fish", "-i", "-l", "-c"]);
        assert!(words(&argv)[4].contains("/usr/bin/env -0"));
    }

    #[test]
    fn without_shell_the_users_own_is_taken_then_zsh() {
        let pick = |var: Option<&str>, passwd: Option<&str>| {
            login_shell(var.map(OsStr::new), || passwd.map(OsString::from))
        };
        assert_eq!(pick(Some("/bin/fish"), Some("/bin/bash")), "/bin/fish");
        for unusable in [None, Some(""), Some("zsh")] {
            assert_eq!(pick(unusable, Some("/내 셸/bash")), "/내 셸/bash");
            for none in [None, Some(""), Some("bash")] {
                assert_eq!(pick(unusable, none), "/bin/zsh");
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn the_password_file_names_a_shell_by_its_full_path() {
        assert!(passwd_shell().is_some_and(|s| Path::new(&s).has_root()));
    }

    fn pairs(v: &[(&str, &str)]) -> Vec<(String, String)> {
        v.iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn only_the_variables_hdir_reads_are_taken_from_the_shell() {
        let out = b"motd\n__HDIR_ENV__PATH=/a b:/x\0SECRET=s\0XDG_CONFIG_HOME=/c 'q'\0\
XDG_DATA_HOME=rel/data\0XDG_CACHE_HOME=/cache\0HDIR_LANG=ko\0HDIR_X=two\nlines=2\0\
HDIR_BAD=\xff\0NOVALUE\0__HDIR_END__\nbye";
        assert_eq!(
            shell_variables(out),
            pairs(&[
                ("PATH", "/a b:/x"),
                ("XDG_CONFIG_HOME", "/c 'q'"),
                ("HDIR_LANG", "ko"),
                ("HDIR_X", "two\nlines=2"),
            ])
        );
        assert_eq!(shell_variables(b"PATH=/a\0"), []);
        // cut off: not all of it is there
        assert_eq!(shell_variables(b"__HDIR_ENV__PATH=/a\0"), []);
    }

    /// Where many set what a terminal then has.
    #[cfg(target_os = "macos")]
    #[test]
    fn what_zshrc_exports_is_read_too() {
        let t = tempfile::tempdir().unwrap();
        let rc = "echo noise\nexport XDG_CONFIG_HOME='/from zshrc'\n";
        std::fs::write(t.path().join(".zshrc"), rc).unwrap();
        let mut zdotdir = OsString::from("ZDOTDIR=");
        zdotdir.push(t.path());
        let mut argv = vec![OsString::from("/usr/bin/env"), zdotdir];
        argv.extend(shell_argv(OsStr::new("/bin/zsh")));
        let got = shell_variables(&output_within(&argv, Duration::from_secs(20)).unwrap());
        let want = ("XDG_CONFIG_HOME".to_string(), "/from zshrc".to_string());
        assert!(got.contains(&want), "{got:?}");
    }

    #[cfg(unix)]
    #[test]
    fn a_real_shell_tells_its_variables() {
        let mut argv = shell_argv(OsStr::new("/bin/sh"));
        argv[1] = "-c".into();
        argv[2] = format!(
            "echo hello; export PATH='/a b:/한글' HDIR_T='1\n2'; {}",
            words(&argv)[4]
        )
        .into();
        argv.truncate(3);
        let got = shell_variables(&output_within(&argv, Duration::from_secs(10)).unwrap());
        for want in pairs(&[("PATH", "/a b:/한글"), ("HDIR_T", "1\n2")]) {
            assert!(got.contains(&want), "{want:?} {got:?}");
        }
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
            _ => b"__HDIR_ENV__PATH=/login/bin\0XDG_CONFIG_HOME=/cfg\0HDIR_LANG=en\0\
__HDIR_END__"
                .to_vec(),
        })
    }

    #[test]
    fn a_bare_environment_gets_the_shells_variables_and_a_locale() {
        let var = |k: &str| (k == "PATH").then(|| "/usr/bin".to_string());
        let got = environment(var, || None, None, |_| false, fake);
        assert_eq!(
            got,
            pairs(&[
                ("PATH", "/login/bin:/usr/bin"),
                ("XDG_CONFIG_HOME", "/cfg"),
                ("HDIR_LANG", "en"),
                ("LANG", "ko_KR.UTF-8"),
            ])
        );
    }

    #[test]
    fn a_variable_that_is_set_is_not_replaced() {
        let var = |k: &str| match k {
            "XDG_CONFIG_HOME" => Some("/mine".to_string()),
            // set, if to nothing
            "HDIR_LANG" => Some(String::new()),
            "LANG" => Some("C".to_string()),
            _ => None,
        };
        let got = environment(var, || None, None, |_| false, fake);
        let names: Vec<_> = got.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(names, ["PATH"]);
    }

    #[test]
    fn a_failed_wait_ends_the_command_too() {
        let soon = Duration::from_secs(5);
        assert!(exited_within(|| Ok(true), soon));
        assert!(!exited_within(|| Err(std::io::Error::other("wait")), soon));
        assert!(!exited_within(|| Ok(false), Duration::from_millis(1)));
    }

    #[test]
    fn a_set_locale_is_kept_and_a_failed_shell_falls_back() {
        let var = |k: &str| (k == "LANG").then(|| "C".to_string());
        let got = environment(
            var,
            || None,
            None,
            |p| p == Path::new("/usr/local/bin"),
            |_| None,
        );
        // no PATH at all: the system's folders too
        let path = "/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin";
        assert_eq!(got, pairs(&[("PATH", path)]));
    }

    #[test]
    fn a_blank_locale_is_no_locale() {
        for blank in ["", "  ", "\t\n"] {
            let var = |k: &str| (k != "PATH" && k != "SHELL").then(|| blank.to_string());
            let got = environment(var, || None, None, |_| false, fake);
            assert_eq!(
                got.last(),
                Some(&("LANG".to_string(), "ko_KR.UTF-8".to_string())),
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
            || None,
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
        // (asked once more after a yes, it may say no: a zombie that is reaped
        // between the signal and the look into /proc)
        while !gone(pid) {
            assert!(Instant::now() < until, "{pid} is left running");
            std::thread::sleep(Duration::from_millis(5));
        }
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

    /// An interactive shell must find no terminal to take.
    #[cfg(unix)]
    #[test]
    fn a_command_has_a_session_of_its_own() {
        let t = tempfile::tempdir().unwrap();
        let file = t.path().join("pid");
        let mut argv: Vec<OsString> = ["/bin/sh", "-c", "echo $$ > \"$0\"; sleep 30"]
            .map(OsString::from)
            .into();
        argv.push(file.clone().into());
        let run = std::thread::spawn(move || output_within(&argv, Duration::from_secs(5)));
        let until = Instant::now() + Duration::from_secs(4);
        let pid: libc::pid_t = loop {
            let text = std::fs::read_to_string(&file).unwrap_or_default();
            if text.ends_with('\n') {
                break text.trim().parse().unwrap();
            }
            assert!(Instant::now() < until, "the command did not start");
            std::thread::sleep(Duration::from_millis(5));
        };
        // SAFETY: asks about a process; nothing is passed.
        let session = unsafe { libc::getsid(pid) };
        run.join().unwrap();
        assert_eq!(session, pid);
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
