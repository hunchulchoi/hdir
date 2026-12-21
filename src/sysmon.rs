//! Quick launch of an external system monitor (HDIR-186): which program a
//! panel runs (pure), and the shell text for a server. The suspend and the
//! run are in the app; the built-in monitor pane is [`crate::monitor_view`].

/// The monitors tried in turn when nothing is configured.
pub const DEFAULT_CHAIN: &[&str] = &["btop", "htop", "top"];

/// `[monitor]`: the preferred programs, first one found wins. Empty means
/// [`DEFAULT_CHAIN`] (on Windows only `btop`: btop4win).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MonitorConfig {
    /// For the local panel.
    pub command: Vec<String>,
    /// For a server panel (runs there, over `ssh -t`).
    pub remote_command: Vec<String>,
}

/// What the local panel does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocalPlan {
    /// Run this argv (program first) on the terminal.
    Run(Vec<String>),
    /// No external monitor here: open the built-in pane (Windows). The
    /// text is the program that was looked for first, for the message.
    BuiltinMonitor(String),
    /// Nothing to run; the text is for the status line.
    Unavailable(String),
}

/// The local plan: the first of `configured` (or the default chain) whose
/// program `have` finds. `windows` has no htop or top to fall back to, so
/// without btop it is the built-in pane.
pub fn local_plan(configured: &[String], windows: bool, have: &dyn Fn(&str) -> bool) -> LocalPlan {
    let defaults: &[&str] = if windows { &["btop"] } else { DEFAULT_CHAIN };
    let entries = words_of(configured, !windows, defaults);
    let first = entries[0][0].clone();
    // a relative path would depend on the folder the panel is in: only a
    // bare name (looked up on PATH) or an absolute path is run
    let runnable = |w: &&Vec<String>| {
        let p = &w[0];
        let has_sep = p.contains('/') || (windows && p.contains('\\'));
        !has_sep || std::path::Path::new(p).is_absolute()
    };
    if let Some(argv) = entries.iter().filter(runnable).find(|w| have(&w[0])) {
        return LocalPlan::Run(argv.clone());
    }
    if windows {
        return LocalPlan::BuiltinMonitor(first);
    }
    let names: Vec<String> = words_of(configured, true, DEFAULT_CHAIN)
        .into_iter()
        .map(|w| w[0].clone())
        .collect();
    LocalPlan::Unavailable(crate::tr!(
        "시스템 모니터 없음 (설치 필요: {})",
        "No system monitor found (install one: {})",
        names.join(", ")
    ))
}

/// What the local plan looks at: the platform and a lookup for a program
/// (tests put fakes in).
#[derive(Clone)]
pub struct Env {
    pub windows: bool,
    pub have: std::sync::Arc<dyn Fn(&str) -> bool + Send + Sync>,
}

impl Env {
    /// This machine: the platform and `PATH`.
    pub fn system() -> Self {
        let path = std::env::var_os("PATH");
        let windows = cfg!(windows);
        Env {
            windows,
            have: std::sync::Arc::new(move |p| on_path(p, path.as_deref(), windows)),
        }
    }
}

/// Whether `program` is a file in a `PATH` folder. On Windows `btop` means
/// `btop.exe` (what `Command` finds); a `.cmd` / `.bat` shim cannot be
/// started by it, so it does not count.
pub fn on_path(program: &str, path: Option<&std::ffi::OsStr>, windows: bool) -> bool {
    if program.is_empty() {
        return false;
    }
    let file = if windows && !program.to_ascii_lowercase().ends_with(".exe") {
        format!("{program}.exe")
    } else {
        program.to_string()
    };
    path.is_some_and(|p| std::env::split_paths(p).any(|d| d.join(&file).is_file()))
}

/// Each configured entry split into words (the broken and empty ones are
/// left out); `defaults` stand in when that leaves nothing.
fn words_of(configured: &[String], escapes: bool, defaults: &[&str]) -> Vec<Vec<String>> {
    let parsed: Vec<Vec<String>> = configured
        .iter()
        .filter_map(|c| crate::editor::split_words(c, escapes).ok())
        .filter(|w| !w.is_empty())
        .collect();
    if parsed.is_empty() {
        defaults.iter().map(|d| vec![d.to_string()]).collect()
    } else {
        parsed
    }
}

/// The shell text that runs the first installed monitor of `configured` (or
/// the default chain) on a server: `exec` replaces the shell, so the
/// monitor owns the terminal and its exit ends the `ssh -t`. Every word is
/// quoted for the server's shell.
pub fn remote_script(configured: &[String]) -> String {
    use crate::remote::sh_quote;
    let q = |w: &str| String::from_utf8_lossy(&sh_quote(w.as_bytes())).into_owned();
    let entries = words_of(configured, true, DEFAULT_CHAIN);
    let last = entries.len() - 1;
    let mut parts = Vec::with_capacity(entries.len());
    for (i, words) in entries.iter().enumerate() {
        let run = format!(
            "exec {}",
            words.iter().map(|w| q(w)).collect::<Vec<_>>().join(" ")
        );
        parts.push(if i == last {
            run
        } else {
            format!("command -v {} >/dev/null 2>&1 && {run}", q(&words[0]))
        });
    }
    parts.join(" || ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }
    fn only(names: &'static [&'static str]) -> impl Fn(&str) -> bool {
        move |p| names.contains(&p)
    }

    #[test]
    fn local_default_chain_is_btop_then_htop_then_top() {
        for (have, want) in [
            (&["btop", "htop", "top"][..], "btop"),
            (&["htop", "top"][..], "htop"),
            (&["top"][..], "top"),
        ] {
            let plan = local_plan(&[], false, &|p| have.contains(&p));
            assert_eq!(plan, LocalPlan::Run(v(&[want])), "{have:?}");
        }
    }

    #[test]
    fn local_without_any_monitor_is_unavailable_and_names_them() {
        match local_plan(&[], false, &only(&[])) {
            LocalPlan::Unavailable(m) => {
                assert!(
                    m.contains("btop") && m.contains("htop") && m.contains("top"),
                    "{m}"
                )
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn windows_runs_btop_only_and_otherwise_opens_the_builtin_pane() {
        assert_eq!(
            local_plan(&[], true, &only(&["btop"])),
            LocalPlan::Run(v(&["btop"]))
        );
        // htop / top are not there to fall back to, even if something answers
        assert_eq!(
            local_plan(&[], true, &only(&["htop", "top"])),
            LocalPlan::BuiltinMonitor("btop".into())
        );
        assert_eq!(
            local_plan(&[], true, &only(&[])),
            LocalPlan::BuiltinMonitor("btop".into())
        );
        // a program the user named is theirs to ask for
        assert_eq!(
            local_plan(&v(&["glances"]), true, &only(&["glances"])),
            LocalPlan::Run(v(&["glances"]))
        );
        assert_eq!(
            local_plan(&v(&["glances"]), true, &only(&[])),
            LocalPlan::BuiltinMonitor("glances".into()),
            "the message names what was asked for"
        );
    }

    #[test]
    fn a_configured_list_replaces_the_chain_and_keeps_its_arguments() {
        let cfg = v(&["bottom --basic", "glances", "htop"]);
        assert_eq!(
            local_plan(&cfg, false, &only(&["glances", "btop", "top"])),
            LocalPlan::Run(v(&["glances"]))
        );
        assert_eq!(
            local_plan(&cfg, false, &only(&["bottom"])),
            LocalPlan::Run(v(&["bottom", "--basic"]))
        );
        // btop is installed but not asked for
        assert!(matches!(
            local_plan(&cfg, false, &only(&["btop"])),
            LocalPlan::Unavailable(_)
        ));
        // quotes group a word with a space; a broken entry is skipped
        assert_eq!(
            local_plan(
                &v(&["'oops", "my\\ mon --x 'a b'"]),
                false,
                &only(&["my mon"])
            ),
            LocalPlan::Run(v(&["my mon", "--x", "a b"]))
        );
    }

    #[test]
    fn on_path_finds_a_file_in_the_listed_folders_and_adds_exe_on_windows() {
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        std::fs::write(b.path().join("btop.exe"), "").unwrap();
        std::fs::write(b.path().join("htop"), "").unwrap();
        std::fs::create_dir(a.path().join("top")).unwrap();
        let path = std::env::join_paths([a.path(), b.path()]).unwrap();
        let p = Some(path.as_os_str());
        assert!(on_path("htop", p, false));
        assert!(on_path("btop.exe", p, false));
        assert!(!on_path("btop", p, false), "no extension added off Windows");
        assert!(on_path("btop", p, true));
        assert!(on_path("btop.exe", p, true));
        assert!(
            !on_path("htop", p, true),
            "Command finds only .exe: a bare file is no program there"
        );
        // a .cmd / .bat shim cannot be started by Command: not a monitor
        std::fs::write(b.path().join("glances.cmd"), "").unwrap();
        std::fs::write(b.path().join("bpytop.bat"), "").unwrap();
        std::fs::write(b.path().join("old.com"), "").unwrap();
        for n in ["glances", "bpytop", "old"] {
            assert!(!on_path(n, p, true), "{n}");
        }
        assert!(!on_path("top", p, false), "a folder is not a program");
        assert!(!on_path("btop", None, true));
        assert!(!on_path("", p, false));
    }

    #[test]
    fn a_relative_path_command_is_not_run_but_an_absolute_one_is() {
        for bad in ["./btop", "bin/btop", "../x/btop --a"] {
            assert!(
                matches!(
                    local_plan(&v(&[bad]), false, &|_| true),
                    LocalPlan::Unavailable(_)
                ),
                "{bad}"
            );
        }
        // it is skipped, the next entry is still tried
        assert_eq!(
            local_plan(&v(&["./btop", "htop"]), false, &|_| true),
            LocalPlan::Run(v(&["htop"]))
        );
        // `/opt/...` has no drive, so Windows does not count it as absolute
        #[cfg(unix)]
        assert_eq!(
            local_plan(&v(&["/opt/m/btop -x"]), false, &|_| true),
            LocalPlan::Run(v(&["/opt/m/btop", "-x"]))
        );
        #[cfg(windows)]
        assert_eq!(
            local_plan(&v(&["C:\\Tools\\btop.exe"]), true, &|_| true),
            LocalPlan::Run(v(&["C:\\Tools\\btop.exe"]))
        );
    }

    #[test]
    fn remote_default_script_is_the_fallback_chain() {
        assert_eq!(
            remote_script(&[]),
            "command -v 'btop' >/dev/null 2>&1 && exec 'btop' || \
             command -v 'htop' >/dev/null 2>&1 && exec 'htop' || exec 'top'"
        );
    }

    #[test]
    fn remote_script_quotes_every_word_of_a_configured_command() {
        assert_eq!(remote_script(&v(&["glances"])), "exec 'glances'");
        assert_eq!(
            remote_script(&v(&["my\\ mon --x 'a b'", "top"])),
            "command -v 'my mon' >/dev/null 2>&1 && exec 'my mon' '--x' 'a b' || exec 'top'"
        );
        let s = remote_script(&v(&["x;rm -rf ~", "한글 모니터"]));
        assert_eq!(
            s,
            "command -v 'x;rm' >/dev/null 2>&1 && exec 'x;rm' '-rf' '~' || exec '한글' '모니터'"
        );
        // broken entries are skipped; nothing usable means the defaults
        assert_eq!(remote_script(&v(&["'oops", "  "])), remote_script(&[]));
    }

    #[cfg(unix)]
    #[test]
    fn the_remote_script_falls_back_in_order_in_a_real_sh() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let stub = |name: &str| {
            let p = dir.path().join(name);
            std::fs::write(&p, format!("#!/bin/sh\necho ran-{name} \"$@\"\n")).unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        };
        let run = |script: &str| {
            let out = std::process::Command::new("/bin/sh")
                .arg("-c")
                .arg(script)
                // the stubs only: no real btop / htop / top can answer
                .env("PATH", dir.path())
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        stub("top");
        assert_eq!(run(&remote_script(&[])), "ran-top");
        stub("htop");
        assert_eq!(run(&remote_script(&[])), "ran-htop");
        stub("btop");
        assert_eq!(run(&remote_script(&[])), "ran-btop");
        // a configured command keeps its arguments, quoted
        assert_eq!(
            run(&remote_script(&v(&["nope", "htop -d 5 'a b'"]))),
            "ran-htop -d 5 a b"
        );
    }
}
