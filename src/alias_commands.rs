//! Which commands an alias may give `{file}` and the other placeholders to.
//!
//! A file name is data that somebody else may have chosen, so a template with
//! placeholders runs only commands that are known to treat their arguments
//! (and what comes through a pipe) as data. The list is closed: what is not
//! here is refused. Shells, interpreters, `awk`, `sed`, `xargs`, `ssh` and
//! everything else that can run a text as code must stay out, and so must
//! `test`, `declare` and other builtins that evaluate subscripts.

/// May read from a pipe, and may get placeholders.
const FILTERS: &[&str] = &[
    "base64",
    "bat",
    "cat",
    "cksum",
    "column",
    "comm",
    "cut",
    "egrep",
    "expand",
    "fgrep",
    "fmt",
    "fold",
    "grep",
    "head",
    "hexdump",
    "jq",
    "less",
    "md5sum",
    "more",
    "nl",
    "od",
    "paste",
    "pbcopy",
    "pr",
    "rev",
    "rg",
    "sha1sum",
    "sha256sum",
    "sha512sum",
    "shasum",
    "sort",
    "strings",
    "tac",
    "tail",
    "tee",
    "tr",
    "uniq",
    "wc",
    "wl-copy",
    "xclip",
    "xxd",
];

/// May get placeholders, but not read from a pipe.
const COMMANDS: &[&str] = &[
    "7z",
    "7za",
    "7zz",
    "basename",
    "bunzip2",
    "bzip2",
    "cd",
    "chgrp",
    "chmod",
    "chown",
    "cmp",
    "code",
    "cp",
    "cursor",
    "df",
    "diff",
    "dirname",
    "du",
    "echo",
    "explorer",
    "eza",
    "fd",
    "ffmpeg",
    "ffplay",
    "ffprobe",
    "file",
    "find",
    "gedit",
    "git",
    "gunzip",
    "gvim",
    "gzip",
    "hx",
    "kate",
    "ln",
    "ls",
    "lsd",
    "micro",
    "mkdir",
    "mpv",
    "mv",
    "nano",
    "notepad",
    "notepad++",
    "nvim",
    "open",
    "readlink",
    "realpath",
    "rm",
    "rmdir",
    "stat",
    "subl",
    "tar",
    "touch",
    "trash",
    "trash-put",
    "tree",
    "unrar",
    "unxz",
    "unzip",
    "unzstd",
    "vi",
    "view",
    "vim",
    "vlc",
    "xdg-open",
    "xz",
    "zcat",
    "zip",
    "zstd",
];

/// PowerShell: may read from a pipe, and may get placeholders.
const PS_FILTERS: &[&str] = &[
    "add-content",
    "clip",
    "convertfrom-json",
    "convertto-json",
    "findstr",
    "format-list",
    "format-table",
    "get-unique",
    "group-object",
    "measure-object",
    "out-file",
    "out-host",
    "out-string",
    "select-object",
    "select-string",
    "set-clipboard",
    "set-content",
    "sls",
    "sort-object",
    "write-output",
];

/// PowerShell: may get placeholders, but not read from a pipe.
const PS_COMMANDS: &[&str] = &[
    "compress-archive",
    "copy",
    "copy-item",
    "cpi",
    "del",
    "dir",
    "erase",
    "expand-archive",
    "gc",
    "gci",
    "get-childitem",
    "get-content",
    "get-filehash",
    "get-item",
    "ii",
    "invoke-item",
    "mi",
    "move",
    "move-item",
    "new-item",
    "remove-item",
    "ren",
    "rename-item",
    "resolve-path",
    "ri",
    "robocopy",
    "set-location",
    "test-path",
    "type",
    "unblock-file",
    "write-host",
    "xcopy",
];

/// Git commands that work on files and names.
const GIT: &[&str] = &[
    "add", "blame", "checkout", "commit", "diff", "log", "ls-files", "mv", "reset", "restore",
    "rm", "show", "stash", "status", "switch",
];

/// Options that make an allowed command run something: the long ones by any
/// unique start, the short ones also inside a group (`-czIf`).
fn code_options(name: &str) -> (&'static [&'static str], &'static str) {
    match name {
        "find" => (&["-exec", "-execdir", "-ok", "-okdir"], ""),
        "fd" => (&["--exec", "--exec-batch"], "xX"),
        "rg" => (&["--pre", "--hostname-bin"], ""),
        "bat" => (&["--pager"], ""),
        "sort" => (&["--compress-program"], ""),
        "tar" => (
            &[
                "--to-command",
                "--checkpoint-action",
                "--use-compress-program",
                "--info-script",
                "--new-volume-script",
                "--rsh-command",
                "--rmt-command",
            ],
            "IF",
        ),
        "zip" => (&["--unzip-command", "-TT"], ""),
        "git" => (&["--ext-diff", "--textconv", "--upload-pack"], ""),
        "vi" | "view" | "vim" | "gvim" | "nvim" => {
            (&["--cmd", "--remote-expr", "--remote-send"], "cSsuUlW")
        }
        "nano" => (&["--speller", "--rcfile"], "sf"),
        // zsh: -A/-H name an array or hash, and its subscript is arithmetic
        "stat" | "zstat" => (&[], "AH"),
        _ => (&[], ""),
    }
}

/// Is `name` (no folder, no `.exe`) a command that takes names as data?
/// `piped`: it reads what another command prints.
pub fn allowed(name: &str, powershell: bool, piped: bool) -> bool {
    let lower = name.to_ascii_lowercase();
    // PowerShell and Windows ignore the case, a Unix shell does not
    let name = if powershell { lower.as_str() } else { name };
    let any = |lists: &[&[&str]]| lists.iter().any(|l| l.contains(&name));
    any(&[FILTERS])
        || (powershell && any(&[PS_FILTERS]))
        || (!piped && (any(&[COMMANDS]) || (powershell && any(&[PS_COMMANDS]))))
}

/// The argument of an allowed command that would let it run code.
pub fn code_argument<'a>(name: &str, args: &[&'a str]) -> Option<&'a str> {
    let name = name.to_ascii_lowercase();
    if name == "git" {
        // the subcommand comes first: `git -c alias.x=!cmd x` runs code
        let mut rest = args.iter();
        let sub = loop {
            match rest.next() {
                Some(&"--no-pager") => {}
                Some(&"-C") => {
                    rest.next(); // the folder
                }
                other => break other,
            }
        };
        match sub {
            Some(s) if GIT.contains(&s.trim_matches(['\'', '"'])) => {}
            Some(s) => return Some(s),
            None => {}
        }
    }
    if name == "mpv" {
        // its options take one or two dashes, and many load a script
        return args.iter().copied().find(|a| {
            // the shell drops quotes and backslashes: `\--x` and `'--'x` are `--x`
            let a: String = a
                .chars()
                .filter(|c| !matches!(c, '\'' | '"' | '\\'))
                .collect();
            a.starts_with('-')
                && [
                    "script", "include", "conf", "ipc", "profile", "ytdl", "command",
                ]
                .iter()
                .any(|w| a.contains(w))
        });
    }
    if name == "tar"
        && let Some(a) = args.first()
        && a.contains('{')
        && !a.starts_with("--")
    {
        return Some(a); // the first word is a group of options
    }
    let (long, short) = code_options(&name);
    args.iter().enumerate().find_map(|(n, raw)| {
        let a: String = raw
            .chars()
            .filter(|c| !matches!(c, '\'' | '"' | '\\'))
            .collect();
        let option = a.split('=').next().unwrap_or_default();
        let hit = if option.starts_with("--") {
            // `tar --checkpoint=100` is an option of its own
            option.len() > 3
                && option != "--checkpoint"
                && long.iter().any(|l| l.starts_with(option))
        } else if let Some(group) = option.strip_prefix('-') {
            long.contains(&option)
                || group.contains(|c| short.contains(c))
                || (name == "zip" && group.contains("TT"))
        } else {
            // `tar cIf prog a.tar`: the first word is a group without a dash
            n == 0 && name == "tar" && option.contains(|c| short.contains(c))
        };
        hit.then_some(*raw)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_lists_are_sorted_and_hold_nothing_that_runs_code() {
        let all = [FILTERS, COMMANDS, PS_FILTERS, PS_COMMANDS, GIT];
        for list in all {
            assert!(list.windows(2).all(|w| w[0] < w[1]), "{list:?}");
        }
        for bad in [
            "sh",
            "bash",
            "tcsh",
            "mksh",
            "ash",
            "busybox",
            "pwsh",
            "powershell",
            "cmd",
            "eval",
            "exec",
            "source",
            ".",
            "env",
            "xargs",
            "ssh",
            "su",
            "sudo",
            "awk",
            "gawk",
            "sed",
            "ed",
            "ex",
            "perl",
            "python3",
            "node",
            "ruby",
            "php",
            "lua",
            "make",
            "gdb",
            "sqlite3",
            "at",
            "nice",
            "timeout",
            "taskset",
            "chroot",
            "watch",
            "parallel",
            "docker",
            "start",
            "start-process",
            "invoke-expression",
            "iex",
            "invoke-command",
            "foreach-object",
            "where-object",
            "test",
            "[",
            "declare",
            "export",
            "read",
            "let",
            "unset",
            "printf",
            "convert",
            "magick",
            "scp",
            "rsync",
            "rename",
            "emacs",
            "",
        ] {
            for ps in [false, true] {
                assert!(!allowed(bad, ps, false), "{bad}");
                assert!(!allowed(bad, ps, true), "{bad}");
            }
        }
    }

    #[test]
    fn the_readme_names_every_command_on_the_list() {
        let readme = include_str!("../README.md");
        for list in [FILTERS, COMMANDS, PS_FILTERS, PS_COMMANDS, GIT] {
            for name in list {
                assert!(readme.contains(&format!("`{name}`")), "{name}");
            }
        }
    }

    #[test]
    fn only_filters_read_from_a_pipe_and_the_case_follows_the_shell() {
        assert!(allowed("grep", false, true) && allowed("grep", false, false));
        assert!(allowed("rm", false, false) && !allowed("rm", false, true));
        assert!(allowed("Copy-Item", true, false) && !allowed("Copy-Item", false, false));
        assert!(allowed("GREP", true, false) && !allowed("GREP", false, false));
        assert!(allowed("Select-String", true, true));
    }

    #[test]
    fn options_that_run_something_are_found() {
        for (name, args) in [
            ("find", &[".", "-exec"][..]),
            ("find", &[".", "'-ok'"]),
            ("fd", &["-Hx"]),
            ("rg", &["--pre=sh"]),
            ("tar", &["--to-com=sh"]),
            ("tar", &["cIf", "sh"]),
            ("tar", &["-cIf", "sh"]),
            ("sort", &["--compress-p", "sh"]),
            ("git", &["-c", "alias.x=!sh", "x"]),
            ("git", &["submodule", "foreach"]),
            ("git", &["diff", "--ext-diff"]),
            ("vim", &["-c", "x"]),
            ("zip", &["-TT"]),
            ("gvim", &["-U", "x"]),
            ("mpv", &["--include=x"]),
            ("mpv", &["--input-conf=x"]),
            ("mpv", &["--input-commands=x"]),
            ("mpv", &["--input-commands", "x"]),
            // sh drops the backslash and the quotes: these are the same option
            ("mpv", &["\\--input-commands=x"]),
            ("mpv", &["-\\-script=x"]),
            ("mpv", &["'--'scr\\ipt=x"]),
            ("stat", &["-A", "x"]),
            ("stat", &["-H", "x"]),
            ("zstat", &["-A", "x"]),
            ("zstat", &["-H{file}"]),
            ("zstat", &["-lA", "x"]),
            ("nano", &["-f", "x"]),
        ] {
            assert!(code_argument(name, args).is_some(), "{name} {args:?}");
        }
        for (name, args) in [
            ("find", &[".", "-name", "x"][..]),
            ("tar", &["-czf", "Info.tgz", "x"]),
            ("tar", &["cf", "x"]),
            ("git", &["--no-pager", "log", "-p"]),
            ("git", &["commit", "-m", "\"a b\""]),
            ("vim", &["+10", "x"]),
            ("grep", &["-c", "x"]),
            ("rg", &["-i", "x"]),
            ("stat", &["-c", "%s", "x"]),
            ("stat", &["-f", "%z", "x"]),
            ("zstat", &["x"]),
            ("mpv", &["--fs", "x"]),
        ] {
            assert_eq!(code_argument(name, args), None, "{name} {args:?}");
        }
    }
}
