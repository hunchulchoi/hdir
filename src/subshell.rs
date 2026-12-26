//! "Open a shell here" (HDIR-349): the person's own shell, interactive, in
//! the panel's folder. Only the command and the texts; nothing is run here.

use std::ffi::{OsStr, OsString};

use crate::cmdline::{ShellKind, shell_kind};
use crate::launcher::TargetOs;

/// Set for the shell, so that an hdir started inside it can say so.
pub const ENV: &str = "HDIR_SUBSHELL";

/// The argv of `shell` as the person's terminal would start it: interactive,
/// and a login shell on macOS only, where terminals do that. A shell hdir
/// does not know is started alone (on a terminal it is interactive).
pub fn local_argv(shell: &OsStr, os: TargetOs) -> Vec<OsString> {
    let mut v = vec![shell.to_os_string()];
    match shell_kind(shell) {
        ShellKind::PowerShell => v.push("-NoLogo".into()),
        ShellKind::Cmd => {}
        ShellKind::Fish | ShellKind::Posix => {
            if takes_flags(shell) {
                if os == TargetOs::Mac {
                    v.push("-l".into());
                }
                v.push("-i".into());
            }
        }
    }
    v
}

/// PowerShell's own `cd` does not move its process, so nobody else can tell
/// where it is: its prompt says so (as Windows Terminal's guide has it), in
/// front of what the person's own prompt gives. That one is called first: it
/// may look at how the last command ended. Where it gives nothing, `PS>` is
/// what PowerShell itself puts there. (No double quotes in here: they would
/// have to survive the command line.)
const TELLS_FOLDER: &str = "$global:HdirPrompt = $function:prompt; \
function global:prompt { \
$p = @(& $global:HdirPrompt) -join ''; \
if (-not $p) { $p = 'PS>' }; \
$at = $ExecutionContext.SessionState.Path.CurrentLocation; \
if ($at.Provider.Name -eq 'FileSystem') { \
'{0}]9;9;{1}{2}{3}' -f [char]27, $at.ProviderPath, [char]7, $p \
} else { $p } }";

/// As [`local_argv`], for the shell in a panel.
pub fn panel_argv(shell: &OsStr, os: TargetOs) -> Vec<OsString> {
    let mut v = local_argv(shell, os);
    if os == TargetOs::Windows && shell_kind(shell) == ShellKind::PowerShell {
        // (after the person's own settings are read)
        v.extend(["-NoExit", "-Command", TELLS_FOLDER].map(OsString::from));
    }
    v
}

/// The line that goes to the folder `word`, quoted for `shell` already.
pub fn cd_line(shell: &OsStr, word: &str) -> String {
    match shell_kind(shell) {
        // else `[1]` in a name is a pattern
        ShellKind::PowerShell if word.contains(['[', ']', '*', '?', '`']) => {
            format!("Set-Location -LiteralPath {word}")
        }
        // else another drive is only remembered
        ShellKind::Cmd => format!("cd /d {word}"),
        _ => format!("cd {word}"),
    }
}

/// A shell known to take `-i` and `-l` together.
fn takes_flags(shell: &OsStr) -> bool {
    let name = shell.to_string_lossy().to_ascii_lowercase();
    let base = name.rsplit(['/', '\\']).next().unwrap_or_default();
    let stem = base.strip_suffix(".exe").unwrap_or(base);
    matches!(
        stem,
        "sh" | "bash" | "zsh" | "fish" | "dash" | "ksh" | "mksh"
    )
}

/// What to try when `shell` could not be started: cmd.exe on Windows.
pub fn fallback_argv(shell: &OsStr, os: TargetOs) -> Option<Vec<OsString>> {
    (os == TargetOs::Windows && shell_kind(shell) == ShellKind::PowerShell)
        .then(|| vec![OsString::from("cmd.exe")])
}

/// The line printed before the shell takes the terminal. `jobs`: something
/// hdir runs goes on meanwhile.
pub fn banner(kind: ShellKind, jobs: bool) -> String {
    // Ctrl+D does not end cmd or (on Windows) PowerShell
    let how = match kind {
        ShellKind::Posix | ShellKind::Fish => crate::i18n::t(
            "hdir: exit 또는 Ctrl+D로 돌아갑니다",
            "hdir: exit or Ctrl+D comes back",
        ),
        ShellKind::PowerShell | ShellKind::Cmd => {
            crate::i18n::t("hdir: exit로 돌아갑니다", "hdir: exit comes back")
        }
    };
    let more = if jobs {
        crate::i18n::t(
            " (작업은 계속되고, 대기 중인 작업과 질문은 돌아온 뒤에)",
            " (jobs go on; waiting jobs and questions wait until then)",
        )
    } else {
        ""
    };
    format!("{how}{more}")
}

/// What an hdir started inside such a shell says once.
pub fn nested_notice() -> &'static str {
    crate::i18n::t(
        "hdir 안에서 연 셸입니다. exit로 돌아갑니다",
        "This shell was opened from hdir: exit goes back",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(shell: &str, os: TargetOs) -> Vec<String> {
        local_argv(OsStr::new(shell), os)
            .into_iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn a_shell_is_started_as_the_users_terminal_starts_it() {
        for shell in [
            "/bin/zsh",
            "/bin/bash",
            "/opt/fish",
            "/bin/sh",
            "dash",
            "/bin/ksh",
        ] {
            // Linux terminals start an interactive shell, macOS ones a login shell
            assert_eq!(argv(shell, TargetOs::Linux), [shell, "-i"], "{shell}");
            assert_eq!(argv(shell, TargetOs::Mac), [shell, "-l", "-i"], "{shell}");
        }
    }

    #[test]
    fn powershell_in_a_panel_tells_where_it_is_after_its_own_settings() {
        for shell in ["pwsh", "C:\\Windows\\powershell.exe"] {
            let v = panel_argv(OsStr::new(shell), TargetOs::Windows);
            assert_eq!(v[..4], [shell, "-NoLogo", "-NoExit", "-Command"]);
            assert_eq!(v.len(), 5);
            let script = v[4].to_str().unwrap();
            assert!(!script.contains(['"', '\n']) && !script.contains("-NoProfile"));
        }
        for (shell, os) in [
            ("cmd.exe", TargetOs::Windows),
            ("bash.exe", TargetOs::Windows),
            ("pwsh", TargetOs::Mac),
            ("/bin/zsh", TargetOs::Mac),
        ] {
            let shell = OsStr::new(shell);
            assert_eq!(panel_argv(shell, os), local_argv(shell, os));
        }
    }

    #[test]
    fn going_to_a_folder_is_written_as_the_shell_needs_it() {
        let of = |shell: &str, word: &str| cd_line(OsStr::new(shell), word);
        assert_eq!(of("/bin/zsh", "'/a [1]'"), "cd '/a [1]'");
        assert_eq!(of("pwsh", "'D:\\a b'"), "cd 'D:\\a b'");
        assert_eq!(
            of("pwsh", "'D:\\a [1]'"),
            "Set-Location -LiteralPath 'D:\\a [1]'"
        );
        assert_eq!(of("cmd.exe", "\"D:\\a b\""), "cd /d \"D:\\a b\"");
    }

    #[test]
    fn a_shell_hdir_does_not_know_is_started_alone() {
        // tcsh takes -l only when it is the one argument
        for shell in ["/bin/tcsh", "/bin/csh", "/usr/bin/nu", "/x y/한글 셸"] {
            assert_eq!(argv(shell, TargetOs::Linux), [shell], "{shell}");
            assert_eq!(argv(shell, TargetOs::Mac), [shell], "{shell}");
        }
    }

    #[test]
    fn windows_shells() {
        for shell in [
            "pwsh",
            "powershell",
            r"C:\Program Files\PowerShell\7\pwsh.exe",
        ] {
            assert_eq!(
                argv(shell, TargetOs::Windows),
                [shell, "-NoLogo"],
                "{shell}"
            );
            assert_eq!(
                fallback_argv(OsStr::new(shell), TargetOs::Windows),
                Some(vec![OsString::from("cmd.exe")])
            );
        }
        assert_eq!(argv("cmd.exe", TargetOs::Windows), ["cmd.exe"]);
        assert_eq!(
            fallback_argv(OsStr::new("cmd.exe"), TargetOs::Windows),
            None
        );
        assert_eq!(fallback_argv(OsStr::new("pwsh"), TargetOs::Linux), None);
        // git bash
        assert_eq!(argv("bash.exe", TargetOs::Windows), ["bash.exe", "-i"]);
    }

    #[test]
    fn the_banner_says_how_to_come_back() {
        crate::i18n::with_lang(crate::i18n::Lang::Ko, || {
            assert_eq!(
                banner(ShellKind::Posix, false),
                "hdir: exit 또는 Ctrl+D로 돌아갑니다"
            );
            assert_eq!(banner(ShellKind::Cmd, false), "hdir: exit로 돌아갑니다");
            assert_eq!(
                banner(ShellKind::Fish, true),
                "hdir: exit 또는 Ctrl+D로 돌아갑니다 (작업은 계속되고, 대기 중인 작업과 질문은 돌아온 뒤에)"
            );
            assert_eq!(
                nested_notice(),
                "hdir 안에서 연 셸입니다. exit로 돌아갑니다"
            );
        });
        crate::i18n::with_lang(crate::i18n::Lang::En, || {
            assert_eq!(
                banner(ShellKind::Posix, false),
                "hdir: exit or Ctrl+D comes back"
            );
            assert_eq!(
                banner(ShellKind::PowerShell, false),
                "hdir: exit comes back"
            );
            assert_eq!(
                banner(ShellKind::Posix, true),
                "hdir: exit or Ctrl+D comes back (jobs go on; waiting jobs and questions wait until then)"
            );
            assert_eq!(
                nested_notice(),
                "This shell was opened from hdir: exit goes back"
            );
        });
    }
}
