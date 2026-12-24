use super::*;

/// `|` marks the cursor.
fn at(marked: &str, d: Dialect) -> Word {
    let cursor = marked.chars().position(|c| c == '\u{2038}').unwrap();
    word_at(&marked.replace('\u{2038}', ""), cursor, d)
}

const CMD: Place = Place::Command { first: true };
const LATER: Place = Place::Command { first: false };
const ARG: Place = Place::Argument { cd: false };
const CD: Place = Place::Argument { cd: true };

#[test]
fn the_word_under_the_cursor_is_split_as_the_shell_does() {
    for (line, value, quote, start, place) in [
        ("‸", "", None, 0, CMD),
        ("gi‸", "gi", None, 0, CMD),
        ("git st‸", "st", None, 4, ARG),
        ("cat ‸", "", None, 4, ARG),
        ("cat 'My D‸", "My D", Some('\''), 4, ARG),
        ("cat \"My D‸", "My D", Some('"'), 4, ARG),
        ("cat My\\ D‸", "My D", None, 4, ARG),
        ("cat 'a b'/c‸", "a b/c", Some('\''), 4, ARG),
        ("cat \"a\\\"b‸", "a\"b", Some('"'), 4, ARG),
        ("cat 'it'\\''s‸", "it's", Some('\''), 4, ARG),
        ("cat 한글 파‸", "파", None, 7, ARG),
        ("ls | gr‸", "gr", None, 5, LATER),
        ("ls|gr‸", "gr", None, 3, LATER),
        ("a; b‸", "b", None, 3, LATER),
        ("a && b‸", "b", None, 5, LATER),
        ("a || b‸", "b", None, 5, LATER),
        ("(b‸", "b", None, 1, LATER),
        ("echo $(l‸", "l", None, 7, LATER),
        ("echo 'a|b‸", "a|b", Some('\''), 5, ARG),
        ("VAR=x l‸", "l", None, 6, LATER),
        ("sudo l‸", "l", None, 5, LATER),
        ("sudo -E l‸", "l", None, 8, LATER),
        ("env A=1 nohup l‸", "l", None, 14, LATER),
        ("time exec command l‸", "l", None, 18, LATER),
        ("echo hi > ou‸", "ou", None, 10, Place::Redirect),
        ("cat <in‸", "in", None, 5, Place::Redirect),
        ("ls 2>&1 fi‸", "fi", None, 8, ARG),
        ("ls > a b‸", "b", None, 7, ARG),
        ("cd Do‸", "Do", None, 3, CD),
        ("a; cd Do‸", "Do", None, 6, CD),
        ("cdx Do‸", "Do", None, 4, ARG),
    ] {
        let w = at(line, Dialect::Ansi);
        assert_eq!(
            (w.value.as_str(), w.quote, w.start, w.place, w.opaque),
            (value, quote, start, place, false),
            "{line}"
        );
    }
}

#[test]
fn what_only_the_shell_knows_is_opaque() {
    for line in [
        "cat $HOME/fo‸",
        "cat \"$HOME/fo‸",
        "cat *.t‸",
        "cat a`b‸",
        "cat # co‸",
        "cat {a,b}/‸",
    ] {
        assert!(at(line, Dialect::Sh).opaque, "{line}");
    }
    for line in ["cat '$HOME/fo‸", "cat \\$x‸", "cat '*‸"] {
        assert!(!at(line, Dialect::Sh).opaque, "{line}");
    }
    assert!(at("cat ~/a‸", Dialect::Sh).tilde);
    assert!(!at("cat '~/a‸", Dialect::Sh).tilde);
    assert!(!at("type ~a‸", Dialect::Cmd).tilde);
}

#[test]
fn each_dialect_reads_its_own_quoting() {
    let w = at("type C:\\dir\\a‸", Dialect::PowerShell);
    assert_eq!(w.value, "C:\\dir\\a");
    assert_eq!(at("cat a` b‸", Dialect::PowerShell).value, "a b");
    assert_eq!(at("cat 'it''s‸", Dialect::PowerShell).value, "it's");
    assert_eq!(at("cat 'a\\'b‸", Dialect::Fish).value, "a'b");
    assert_eq!(at("type a^&b‸", Dialect::Cmd).value, "a&b");
    assert_eq!(at("type \"a b‸", Dialect::Cmd).value, "a b");
    assert_eq!(at("type it's‸", Dialect::Cmd).value, "it's");
    assert!(at("& 'my‸", Dialect::PowerShell).called);
}

#[test]
fn the_cursor_inside_a_word() {
    let w = at("cat \"fo‸\" x", Dialect::Sh);
    assert_eq!((w.value.as_str(), w.start, w.end), ("fo", 4, 8));
    assert!(!w.continues);
    let w = at("cat fo‸bar", Dialect::Sh);
    assert_eq!((w.value.as_str(), w.end, w.continues), ("fo", 6, true));
}

#[test]
fn paths_split_at_the_last_separator() {
    assert_eq!(split_path("a/b/c", false), ("a/b/", "c"));
    assert_eq!(split_path("abc", false), ("", "abc"));
    assert_eq!(split_path("a\\b", false), ("", "a\\b"));
    assert_eq!(split_path("a\\b", true), ("a\\", "b"));
    assert_eq!(folder_separator("a\\", Dialect::Sh), '\\');
    assert_eq!(folder_separator("", Dialect::Sh), '/');
}

fn put(line: &str, value: &str, d: Dialect) -> Option<String> {
    let w = at(line, d);
    Put {
        word: &w,
        dialect: d,
    }
    .text(value, false)
}

#[test]
fn names_are_written_as_one_word() {
    use Dialect::*;
    for (line, value, d, want) in [
        ("cat ‸", "plain.txt", Sh, Some("plain.txt")),
        ("cat ‸", "한글.txt", Sh, Some("한글.txt")),
        ("cat ‸", "a b", Sh, Some("'a b'")),
        ("cat ‸", "it's", Sh, Some("'it'\\''s'")),
        ("cat ‸", "$x", Sh, Some("'$x'")),
        ("cat \"‸", "$x`\"\\", Sh, Some("\"\\$x\\`\\\"\\\\\"")),
        ("cat ‸", "-rf", Sh, Some("./-rf")),
        ("cat ‸", "~x", Sh, Some("./~x")),
        ("cat ‸", "-a b", Sh, Some("'./-a b'")),
        ("cat ~/‸", "~/My Docs/", Sh, Some("~/'My Docs/'")),
        ("cat ‸", "~/x", Sh, Some("./~/x")),
        ("‸", "a=b", Sh, Some("'a=b'")),
        ("cat ‸", "a=b", Sh, Some("a=b")),
        ("‸", "if", Sh, Some("'if'")),
        ("cat ‸", "a\nb", Sh, None),
        ("cat ‸", "a\nb", Ansi, Some("'a'$'\\x0a''b'")),
        ("cat ‸", "a\nb", Fish, Some("'a'\\U0000000a'b'")),
        ("cat ‸", "a'b\\c", Fish, Some("'a\\'b\\\\c'")),
        ("cat ‸", "it's", PowerShell, Some("'it''s'")),
        ("cat \"‸", "$a`", PowerShell, Some("\"`$a``\"")),
        ("cat ‸", "a[1].txt", PowerShell, None),
        ("cat -LiteralPath ‸", "a[1]", PowerShell, Some("'a[1]'")),
        ("‸", "my tool", PowerShell, Some("& 'my tool'")),
        ("& ‸", "my tool", PowerShell, Some("'my tool'")),
        ("type ‸", "a b&c", Cmd, Some("\"a b&c\"")),
        ("type ‸", "-x", Cmd, Some(".\\-x")),
        ("type ‸", "100%", Cmd, None),
        ("type ‸", "a\tb", Cmd, None),
    ] {
        assert_eq!(put(line, value, d).as_deref(), want, "{value:?} {d:?}");
    }
}

#[test]
fn an_open_quote_is_left_for_more_typing() {
    let w = at("cat ‸", Dialect::Sh);
    let p = Put {
        word: &w,
        dialect: Dialect::Sh,
    };
    assert_eq!(p.text("My D", true).as_deref(), Some("'My D"));
    assert_eq!(p.text("MyD", true).as_deref(), Some("MyD"));
    assert_eq!(p.text("it'", true).as_deref(), Some("'it'\\''"));
    assert_eq!(at("cat 'it'\\''‸", Dialect::Sh).value, "it'");
}

fn files(names: &[&str]) -> Vec<Cand> {
    names
        .iter()
        .map(|n| Cand {
            name: n.to_string(),
            dir: false,
        })
        .collect()
}

fn names(m: &Matches) -> Vec<&str> {
    m.items.iter().map(|c| c.name.as_str()).collect()
}

#[test]
fn exact_matches_come_before_caseless_ones() {
    let fold = Fold {
        case: true,
        nfc: false,
    };
    let list = files(&["readme", "README.md", "Makefile", "Manual"]);
    assert_eq!(names(&matching(list.clone(), "read", fold)), ["readme"]);
    assert_eq!(names(&matching(list.clone(), "ReAd", fold)).len(), 2);
    let m = matching(list.clone(), "ma", fold);
    assert_eq!(names(&m), ["Makefile", "Manual"]);
    assert_eq!(m.common, "Ma");
    assert!(!longer(&m.common, "ma", fold));
    assert_eq!(matching(list, "ma", Fold::default()).total, 0);
}

#[test]
fn typed_hangul_finds_a_decomposed_name_and_keeps_it_as_on_disk() {
    use unicode_normalization::UnicodeNormalization;
    let nfd: String = "한글파일".nfd().collect();
    let other: String = "한글폴더".nfd().collect();
    let fold = Fold {
        case: false,
        nfc: true,
    };
    let list = files(&[&nfd, &other]);
    let m = matching(list.clone(), "한", fold);
    assert_eq!(m.total, 2);
    let want: String = "한글".nfd().collect();
    assert_eq!(m.common, want);
    assert!(longer(&m.common, "한", fold));
    assert!(!longer(&m.common, "한글", fold));
    assert_eq!(matching(list, "한글", Fold::default()).total, 0);
}

#[test]
fn a_shared_beginning_does_not_cut_a_syllable() {
    let m = matching(files(&["e\u{301}a", "eb"]), "", Fold::default());
    assert_eq!(m.common, "");
}

#[test]
fn many_names_are_counted_and_only_some_kept() {
    let list: Vec<Cand> = (0..1000)
        .map(|i| Cand {
            name: format!("f{i:04}"),
            dir: false,
        })
        .collect();
    let m = matching(list, "f", Fold::default());
    assert_eq!(
        (m.total, m.items.len(), m.common.as_str()),
        (1000, KEPT, "f0")
    );
}

#[test]
fn splicing_puts_the_blank_only_once() {
    assert_eq!(splice("cat f", 4, 5, "foo", true), ("cat foo ".into(), 8));
    assert_eq!(
        splice("cat f x", 4, 5, "foo", true),
        ("cat foo x".into(), 8)
    );
    assert_eq!(splice("cat f", 4, 5, "d/", false), ("cat d/".into(), 6));
}

#[test]
fn the_dialect_follows_the_shell() {
    let d = |s: &str| dialect(OsStr::new(s), false);
    assert_eq!(d("/bin/sh"), Dialect::Sh);
    assert_eq!(d("/bin/dash"), Dialect::Sh);
    assert_eq!(d("/bin/zsh"), Dialect::Ansi);
    assert_eq!(d("C:\\x\\bash.exe"), Dialect::Ansi);
    assert_eq!(d("/usr/bin/fish"), Dialect::Fish);
    assert_eq!(d("pwsh"), Dialect::PowerShell);
    assert_eq!(d("cmd.exe"), Dialect::Cmd);
    assert_eq!(dialect(OsStr::new("pwsh"), true), Dialect::Sh);
}

/// The word put in is given to a real shell, which must hand the program the
/// name. Shells that are not installed are skipped.
#[cfg(unix)]
#[test]
fn a_real_shell_reads_the_name_back() {
    use std::process::Command;
    let home = tempfile::tempdir().unwrap();
    let names = [
        "plain",
        "a b",
        "  lead",
        "한글 파일",
        "it's",
        "say \"hi\"",
        "$x",
        "${HOME}",
        "`id`",
        "a!b",
        "!!",
        "*",
        "?",
        "[a]",
        "{a,b}",
        "a;b",
        "a|b",
        "a&b",
        "(x)",
        "<x>",
        "#c",
        "a\\b",
        "\\",
        "'",
        "-rf",
        "-n",
        "~",
        "~root",
        "=ls",
        "a=b",
        "%x",
        "^",
        "a\nb",
        "tab\there",
        "esc\u{1b}[31m",
        "rtl\u{202e}x",
        "e\u{301}",
        "emoji \u{1f600}",
    ];
    for (shell, args) in [
        ("sh", &["-c"][..]),
        ("bash", &["--norc", "--noprofile", "-c"][..]),
        ("zsh", &["-f", "-c"][..]),
        ("fish", &["--no-config", "-c"][..]),
    ] {
        let d = dialect(OsStr::new(shell), false);
        let run = |script: &str| {
            Command::new(shell)
                .args(args)
                .arg(script)
                .env_clear()
                .env("PATH", "/usr/bin:/bin:/usr/local/bin:/opt/homebrew/bin")
                .env("HOME", home.path())
                .env("LANG", "en_US.UTF-8")
                .current_dir(home.path())
                .output()
        };
        if run("true").is_err() {
            missing(shell);
            continue;
        }
        for name in names {
            for style in ["", "'", "\""] {
                let line = format!("x {style}");
                let w = word_at(&line, line.chars().count(), d);
                let Some(text) = (Put {
                    word: &w,
                    dialect: d,
                })
                .text(name, false) else {
                    assert!(d == Dialect::Sh && name.chars().any(is_unsafe), "{name:?}");
                    continue;
                };
                let out = run(&format!("printf %s {text}")).unwrap();
                let want = if name.starts_with(['-', '~']) {
                    format!("./{name}")
                } else {
                    name.to_string()
                };
                assert_eq!(
                    String::from_utf8_lossy(&out.stdout),
                    want,
                    "{shell}: {name:?} as {text:?}"
                );
                // and as a command name
                let w = word_at(style, style.len(), d);
                let put = Put {
                    word: &w,
                    dialect: d,
                };
                if !name.starts_with(['-', '~']) && !name.chars().any(is_unsafe) {
                    let cmd = put.text(name, false).unwrap();
                    let out = run(&format!("printf %s {cmd}")).unwrap();
                    assert_eq!(String::from_utf8_lossy(&out.stdout), name, "{shell}: {cmd}");
                }
            }
        }
    }
}

#[test]
fn powershell_takes_curly_quotes_for_quotes() {
    let d = Dialect::PowerShell;
    for (line, value, quote) in [
        ("echo \u{201C}hi ‸", "hi ", Some('"')),
        ("echo \u{201E}hi ‸", "hi ", Some('"')),
        ("echo \u{2018}a b‸", "a b", Some('\'')),
        ("echo z\u{201A}a\u{2019}/b‸", "za/b", Some('\'')),
        ("echo z\u{201C}a\u{201D}/\"b‸", "za/b", Some('"')),
        ("echo \u{201C}a\u{201D}\"b‸", "a\"b", Some('"')),
        ("echo 'a\u{2019}\u{2019}b‸", "a\u{2019}b", Some('\'')),
    ] {
        let w = at(line, d);
        assert_eq!(
            (w.value.as_str(), w.quote, w.start),
            (value, quote, 5),
            "{line}"
        );
    }
    assert_eq!(
        put("echo \u{201C}hi ‸", "hi $(id)", d).as_deref(),
        Some("\"hi `$(id)\"")
    );
    // elsewhere they are plain characters
    assert_eq!(at("echo \u{201C}a b‸", Dialect::Sh).value, "b");
}

#[test]
fn when_the_shell_state_is_unsure_nothing_is_offered() {
    use Dialect::*;
    for (line, d) in [
        ("echo \"$(x \"a‸", Sh),
        ("echo \"$(x)\" a‸", Ansi),
        ("echo \"${x}\" a‸", Sh),
        ("echo \"`x`\" a‸", Sh),
        ("echo `x` a‸", Ansi),
        ("echo ${x:-\"y z\"} a‸", Sh),
        ("echo $'a b‸", Ansi),
        ("echo $'a' b‸", Sh),
        ("echo \"$(x \"a‸", Fish),
        ("echo \"$(x)\" a‸", PowerShell),
        ("echo ${a'b} a‸", PowerShell),
        ("x --% a‸", PowerShell),
        ("echo @' a‸", PowerShell),
        ("echo @\u{201C} a‸", PowerShell),
        ("echo 'a'‸'b'", PowerShell),
        ("echo %X% a‸", Cmd),
        ("echo a\\‸ b", Sh),
        ("echo \"a\\‸\"b\"", Sh),
        ("echo a`‸ b", PowerShell),
        ("type a^‸&b", Cmd),
    ] {
        assert!(at(line, d).opaque, "{line} {d:?}");
    }
    // `$'…'` read as bash reads it: the quote inside does not open one
    let w = at("echo $'\\'' x‸", Ansi);
    assert_eq!((w.value.as_str(), w.quote, w.opaque), ("x", None, false));
    assert!(!at("echo ${HOME} x‸", Sh).opaque);
    assert!(!at("echo a\\‸", Sh).opaque);
}

#[test]
fn inside_a_quote_the_quote_stays_open() {
    for (line, d, want) in [
        ("cat \"ab‸cd\"", Dialect::Sh, "\"abzz"),
        ("cat 'ab‸cd'", Dialect::Sh, "'abzz"),
        ("cat \"a\"'b‸c'", Dialect::Sh, "'abzz"),
        ("cat 'ab‸''c'", Dialect::PowerShell, "'abzz"),
        ("cat \"ab‸\"\"c\"", Dialect::PowerShell, "\"abzz"),
        // before the closing quote it is part of what is replaced
        ("cat \"ab‸\"", Dialect::Sh, "\"abzz\""),
    ] {
        assert_eq!(put(line, "abzz", d).as_deref(), Some(want), "{line}");
    }
}

#[test]
fn cmd_leaves_out_bangs_and_ends_no_quote_with_a_backslash() {
    let d = Dialect::Cmd;
    assert_eq!(put("type ‸", "a!b", d), None);
    assert_eq!(put("cd ‸", "My Dir\\", d).as_deref(), Some("\"My Dir\"\\"));
    assert_eq!(put("cd \"‸", "a\\", d).as_deref(), Some("\"a\"\\"));
    assert_eq!(put("cd ‸", "a\\", d).as_deref(), Some("a\\"));
    assert_eq!(folder_separator("", d), '\\');
    assert_eq!(folder_separator("a/", d), '/');
    assert_eq!(folder_separator("", Dialect::Sh), '/');
}

/// The shells a CI runner has: a missing one is a failure there.
fn required(shell: &str, ci: bool, windows: bool) -> bool {
    let has: &[&str] = if windows {
        &["powershell", "pwsh", "cmd"]
    } else {
        &["sh", "bash"]
    };
    ci && has.contains(&shell)
}

fn missing(shell: &str) {
    use std::io::Write;
    assert!(
        !required(shell, std::env::var_os("CI").is_some(), cfg!(windows)),
        "{shell} must be on a CI runner"
    );
    // (not `eprintln!`, which a passing test keeps to itself)
    let _ = writeln!(std::io::stderr(), "{shell} is not installed: skipped");
}

#[test]
fn a_runner_may_not_lack_its_own_shells() {
    assert!(required("sh", true, false) && required("bash", true, false));
    assert!(!required("zsh", true, false) && !required("fish", true, false));
    for shell in ["powershell", "pwsh", "cmd"] {
        assert!(required(shell, true, true) && !required(shell, false, true));
    }
    assert!(!required("sh", true, true));
}

/// What stands around the cursor, and the files a program gets when `NAME`
/// is put in there.
const AROUND: [(&str, &[&str]); 5] = [
    ("ab‸cd", &["NAMEcd"]),
    ("\"ab‸cd\"", &["NAMEcd"]),
    ("'ab‸cd'", &["NAMEcd"]),
    ("\"ab‸\" x", &["NAME", "x"]),
    ("'ab‸' x", &["NAME", "x"]),
];

/// The same with text after the cursor: the whole line goes to the shell.
#[test]
fn a_started_shell_reads_the_line_with_text_after_the_cursor() {
    let names = [
        "a b",
        "it's",
        "a&b",
        "%PATH%",
        "a^b",
        "a!b",
        "$x",
        "$(id)",
        "a`b",
        "\u{2019}q\u{2019}",
        "\u{201C}d\u{201D}",
        "a;b",
        "(x)",
        "한글 파일",
        "-rf",
        "plain",
    ];
    let shells: &[&str] = if cfg!(windows) {
        &["powershell", "pwsh", "cmd"]
    } else {
        &["sh", "bash", "zsh", "fish", "pwsh"]
    };
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("x"), "X\n").unwrap();
    for (i, name) in names.iter().enumerate() {
        std::fs::write(tmp.path().join(name), format!("N{i}\n")).unwrap();
        std::fs::write(tmp.path().join(format!("{name}cd")), format!("C{i}\n")).unwrap();
    }
    for shell in shells {
        let d = dialect(OsStr::new(shell), false);
        let read = match d {
            Dialect::PowerShell => {
                "function zzcat { foreach ($p in $args) { Get-Content -LiteralPath $p } }; zzcat"
            }
            Dialect::Cmd => "type",
            _ => "cat",
        };
        let run = |line: &str| {
            let argv = crate::cmdline::shell_argv(OsStr::new(shell), line);
            let mut c = crate::launcher::shell_command(&argv, tmp.path()).unwrap();
            // no rc files of whoever runs the test
            if cfg!(unix) {
                c.env("HOME", tmp.path())
                    .env_remove("ZDOTDIR")
                    .env_remove("XDG_CONFIG_HOME");
            }
            c.output()
        };
        if run("echo ok").is_err() {
            missing(shell);
            continue;
        }
        let mut wrong = Vec::new();
        for (i, name) in names.iter().enumerate() {
            for (around, files) in AROUND {
                if d == Dialect::Cmd && around.starts_with('\'') {
                    continue;
                }
                let marked = format!("{read} {around}");
                let w = at(&marked, d);
                let line = marked.replace('‸', "");
                let put = Put {
                    word: &w,
                    dialect: d,
                };
                let Some(text) = put.text(name, false) else {
                    // cmd has no way for these; PowerShell would split a
                    // quoted word from what follows it
                    let split = d == Dialect::PowerShell && around == "ab‸cd";
                    let cmd = d == Dialect::Cmd && name.contains(['%', '!']);
                    assert!(split || cmd, "{shell}: {name:?} {around}");
                    continue;
                };
                let (line, _) = splice(&line, w.start, w.end, &text, false);
                let out = run(&line).unwrap();
                let got: Vec<String> = String::from_utf8_lossy(&out.stdout)
                    .split_whitespace()
                    .map(str::to_string)
                    .collect();
                let want: Vec<String> = files
                    .iter()
                    .map(|f| match *f {
                        "x" => "X".to_string(),
                        "NAME" => format!("N{i}"),
                        _ => format!("C{i}"),
                    })
                    .collect();
                if got != want {
                    wrong.push(format!(
                        "{name:?} {around}: `{line}` gave {got:?} {}",
                        String::from_utf8_lossy(&out.stderr)
                    ));
                }
            }
        }
        assert!(wrong.is_empty(), "{shell}: {}", wrong.join("\n"));
    }
}

/// PowerShell ends a word that began with a quote at the closing quote.
#[test]
fn powershell_starts_a_new_word_after_a_quoted_one() {
    let d = Dialect::PowerShell;
    let w = at("cat 'a b'fo‸", d);
    assert_eq!((w.value.as_str(), w.quote, w.start), ("fo", None, 9));
    let w = at("cat a'b c'd‸", d);
    assert_eq!((w.value.as_str(), w.start), ("ab cd", 4));
    assert_eq!(at("cat 'a b'fo‸", Dialect::Sh).value, "a bfo");
    // a bare word quoted in front of the rest would be two words
    assert_eq!(put("cat ab‸cd", "a b", d), None);
    assert_eq!(put("cat ab‸cd", "abzz", d).as_deref(), Some("abzz"));
    assert_eq!(put("cat \"ab‸\"cd", "a b", d).as_deref(), Some("\"a b\""));
}

/// The word put in names a file for the shell hdir starts, the way hdir
/// starts it. A shell that is missing is named on stderr.
#[test]
fn a_started_shell_reads_the_file_named() {
    let names = [
        "a b",
        "it's",
        "a&b",
        "%PATH%",
        "a^b",
        "a!b",
        "$x",
        "$(id)",
        "a`b",
        "\u{2019}q\u{2019}",
        "\u{201C}d\u{201D}",
        "a;b",
        "(x)",
        "한글 파일",
        "-rf",
        "My Dir",
    ];
    let shells: &[&str] = if cfg!(windows) {
        &["powershell", "pwsh", "cmd"]
    } else {
        &["pwsh", "fish"]
    };
    let tmp = tempfile::tempdir().unwrap();
    for (i, name) in names.iter().enumerate() {
        if *name == "My Dir" {
            std::fs::create_dir(tmp.path().join(name)).unwrap();
            std::fs::write(tmp.path().join(name).join("in"), format!("MARK{i}")).unwrap();
        } else {
            std::fs::write(tmp.path().join(name), format!("MARK{i}")).unwrap();
        }
    }
    let mut wrong = Vec::new();
    for shell in shells {
        let d = dialect(OsStr::new(shell), false);
        let read = match d {
            Dialect::PowerShell => "Get-Content -LiteralPath",
            Dialect::Cmd => "type",
            _ => "cat",
        };
        let run = |line: &str| {
            let argv = crate::cmdline::shell_argv(OsStr::new(shell), line);
            let mut c = crate::launcher::shell_command(&argv, tmp.path()).unwrap();
            // no rc files of whoever runs the test
            if cfg!(unix) {
                c.env("HOME", tmp.path())
                    .env_remove("ZDOTDIR")
                    .env_remove("XDG_CONFIG_HOME");
            }
            c.output()
        };
        if run("echo ok").is_err() {
            missing(shell);
            continue;
        }
        for (i, name) in names.iter().enumerate() {
            for style in ["", "'", "\""] {
                if d == Dialect::Cmd && style == "'" {
                    continue;
                }
                let line = format!("{read} {style}");
                let w = word_at(&line, line.chars().count(), d);
                let folder = *name == "My Dir";
                let value = if folder {
                    format!("{name}{}", folder_separator("", d))
                } else {
                    name.to_string()
                };
                let put = Put {
                    word: &w,
                    dialect: d,
                };
                let Some(text) = put.text(&value, false) else {
                    assert!(
                        d == Dialect::Cmd && name.contains(['%', '!']),
                        "{shell}: {name:?}"
                    );
                    continue;
                };
                // (a folder is named with its file after it)
                let tail = if folder { "in" } else { "" };
                // typed where the cursor is left
                let cut = text.len() - if folder { put.back(&text) } else { 0 };
                let line = format!("{read} {}{tail}{}", &text[..cut], &text[cut..]);
                let out = run(&line).unwrap();
                if String::from_utf8_lossy(&out.stdout).trim() != format!("MARK{i}") {
                    wrong.push(format!(
                        "{shell}: {name:?}: `{line}` {}",
                        String::from_utf8_lossy(&out.stderr)
                    ));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
