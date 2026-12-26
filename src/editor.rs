//! F4 external editor: build the command line (pure) and run it (injectable).

use std::ffi::OsString;
use std::path::Path;
use std::sync::Arc;

/// Result of one editor run; `Err` is a user-facing (Korean) message.
pub type EditResult = Result<(), String>;

/// Runs an argv (program first) to completion; tests inject fakes.
pub type EditorRunner = Arc<dyn Fn(&[OsString]) -> EditResult + Send + Sync>;

fn unclosed_quote() -> &'static str {
    crate::i18n::t("닫히지 않은 따옴표", "Unclosed quote")
}

/// Split `s` with POSIX shell-words rules: whitespace separates, `\` escapes
/// outside quotes, `'...'` is literal, `"..."` honors `\"` `\\` `\$` `` \` ``.
/// On Windows a `\` is always literal (see [`split_words`]).
pub fn split_command(s: &str) -> Result<Vec<String>, String> {
    split_words(s, !cfg!(windows))
}

/// [`split_command`]; without `escapes` (Windows) a `\` is an ordinary
/// character, so `C:\Tools\vim.exe` stays a path.
pub fn split_words(s: &str, escapes: bool) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    // A word has started (so `''` yields an empty argument).
    let mut started = false;
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        match c {
            c if c.is_whitespace() => {
                if started {
                    out.push(std::mem::take(&mut cur));
                    started = false;
                }
            }
            '\\' if escapes => {
                cur.push(
                    chars.next().ok_or_else(|| {
                        crate::i18n::t("끝에 남은 역슬래시", "Trailing backslash")
                    })?,
                );
                started = true;
            }
            '\'' => {
                started = true;
                loop {
                    match chars.next() {
                        Some('\'') => break,
                        Some(c) => cur.push(c),
                        None => return Err(unclosed_quote().into()),
                    }
                }
            }
            '"' => {
                started = true;
                loop {
                    match chars.next() {
                        Some('"') => break,
                        Some('\\') if escapes => match chars.next() {
                            Some(e @ ('"' | '\\' | '$' | '`')) => cur.push(e),
                            Some(e) => {
                                cur.push('\\');
                                cur.push(e);
                            }
                            None => return Err(unclosed_quote().into()),
                        },
                        Some(c) => cur.push(c),
                        None => return Err(unclosed_quote().into()),
                    }
                }
            }
            c => {
                cur.push(c);
                started = true;
            }
        }
    }
    if started {
        out.push(cur);
    }
    Ok(out)
}

/// `$VISUAL`, else `$EDITOR`, else `vi` (empty values are skipped), split into
/// words, with `path` appended as its own argv element.
pub fn editor_argv(
    visual: Option<&str>,
    editor: Option<&str>,
    path: &Path,
) -> Result<Vec<OsString>, String> {
    fn pick(v: Option<&str>) -> Option<&str> {
        v.filter(|s| !s.trim().is_empty())
    }
    let (name, spec) = match (pick(visual), pick(editor)) {
        (Some(v), _) => ("VISUAL", v),
        (None, Some(e)) => ("EDITOR", e),
        (None, None) => ("EDITOR", if cfg!(windows) { "notepad" } else { "vi" }),
    };
    let words = split_command(spec)
        .map_err(|e| crate::tr!("${name} 해석 실패: {e}", "Could not parse ${name}: {e}"))?;
    let mut argv: Vec<OsString> = words.into_iter().map(OsString::from).collect();
    argv.push(path.as_os_str().to_os_string());
    Ok(argv)
}

/// [`editor_argv`] opening the file at `line` (1-based) where the editor is
/// one that takes a line: `+N file` (vi, Vim, Neovim, nano, Emacs, micro,
/// Kakoune, ...), `-g file:N` (VS Code and its kin), `file:N` (Sublime Text,
/// Helix). An editor not known gets the file only.
pub fn editor_argv_at(
    visual: Option<&str>,
    editor: Option<&str>,
    path: &Path,
    line: Option<usize>,
) -> Result<Vec<OsString>, String> {
    let mut argv = editor_argv(visual, editor, path)?;
    let Some(n) = line else {
        return Ok(argv);
    };
    let prog = argv[0].to_string_lossy().into_owned();
    let file = argv.pop().expect("the path is there");
    let at = || {
        let mut s = file.clone();
        s.push(format!(":{n}"));
        s
    };
    match line_style(&prog) {
        LineStyle::Plus => {
            argv.push(format!("+{n}").into());
            argv.push(file);
        }
        LineStyle::Goto => {
            argv.push("-g".into());
            argv.push(at());
        }
        LineStyle::Colon => argv.push(at()),
        LineStyle::None => argv.push(file),
    }
    Ok(argv)
}

/// Whether `prog` (an editor's argv[0]) is one told a line by
/// [`editor_argv_at`].
pub fn takes_line(prog: &str) -> bool {
    line_style(prog) != LineStyle::None
}

/// How an editor is told a line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LineStyle {
    Plus,
    Goto,
    Colon,
    None,
}

/// By the program's name (no folder, no `.exe` / `.cmd` / `.bat`, any case).
fn line_style(prog: &str) -> LineStyle {
    let base = prog
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(prog)
        .to_lowercase();
    let name = [".exe", ".cmd", ".bat"]
        .iter()
        .find_map(|x| base.strip_suffix(x))
        .unwrap_or(&base);
    match name {
        "vi" | "vim" | "nvim" | "gvim" | "mvim" | "view" | "vimx" | "nano" | "pico" | "emacs"
        | "emacsclient" | "micro" | "kak" | "joe" | "mcedit" | "ne" | "mg" => LineStyle::Plus,
        "code" | "code-insiders" | "codium" | "vscodium" | "cursor" | "windsurf" => LineStyle::Goto,
        "subl" | "sublime_text" | "hx" | "helix" | "zed" => LineStyle::Colon,
        _ => LineStyle::None,
    }
}

/// The text of an editor that did not start.
pub fn not_started_msg(program: &str, why: &str) -> String {
    crate::tr!(
        "편집기 실행 실패: {program} ({why})",
        "Could not run editor: {program} ({why})"
    )
}

/// Was `error` an editor that did not start (not one that ran and failed)?
pub fn did_not_start(error: &str) -> bool {
    error.starts_with(crate::i18n::t("편집기 실행 실패", "Could not run editor"))
}

/// Spawn `argv[0]` with the rest as arguments and wait for it.
pub fn run_argv(argv: &[OsString]) -> EditResult {
    let (prog, args) = argv
        .split_first()
        .ok_or_else(|| crate::i18n::t("편집기 명령이 비어 있음", "Editor command is empty"))?;
    let status = std::process::Command::new(prog).args(args).status();
    told(argv, status.map(|s| s.code()).map_err(|e| e.to_string()))
}

/// What to say of the editor `argv` that ended with a code (`None`: by a
/// signal), or did not start (`Err`).
pub(crate) fn told(argv: &[OsString], ended: Result<Option<i32>, String>) -> EditResult {
    match ended {
        Ok(Some(0)) => Ok(()),
        Ok(Some(c)) => Err(crate::tr!(
            "편집기가 오류로 종료됨 (종료 코드 {c})",
            "Editor exited with an error (exit code {c})"
        )),
        Ok(None) => Err(
            crate::i18n::t("편집기가 신호로 종료됨", "Editor was killed by a signal").to_string(),
        ),
        Err(e) => {
            let program = argv.first().map(|p| p.to_string_lossy());
            Err(not_started_msg(&program.unwrap_or_default(), &e))
        }
    }
}

/// The real runner.
pub fn system_runner() -> EditorRunner {
    Arc::new(run_argv)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn words(s: &str) -> Vec<String> {
        split_words(s, true).unwrap()
    }

    #[test]
    fn splits_plain_words() {
        assert_eq!(words("code -w"), ["code", "-w"]);
        assert_eq!(words("  vim   -u  NONE "), ["vim", "-u", "NONE"]);
        assert!(words("").is_empty());
        assert!(words("   ").is_empty());
    }

    #[test]
    fn splits_quotes_and_escapes() {
        assert_eq!(words("'my editor' --x"), ["my editor", "--x"]);
        assert_eq!(words("vim \"a b\" c"), ["vim", "a b", "c"]);
        assert_eq!(words("a\\ b c"), ["a b", "c"]);
        assert_eq!(words("\"a\\\"b\" 'c\\d'"), ["a\"b", "c\\d"]);
        assert_eq!(
            words("\"x\\y\""),
            ["x\\y"],
            "backslash stays before ordinary chars"
        );
        assert_eq!(words("a'b c'd"), ["ab cd"], "adjacent pieces join");
        assert_eq!(words("a '' b"), ["a", "", "b"]);
        assert_eq!(words("에디터 \"한 글\""), ["에디터", "한 글"]);
    }

    #[test]
    fn windows_paths_keep_their_backslashes() {
        let w = |s: &str| split_words(s, false).unwrap();
        assert_eq!(w(r"C:\Tools\vim.exe -n"), [r"C:\Tools\vim.exe", "-n"]);
        assert_eq!(
            w(r#""C:\Program Files\Ed\ed.exe" --wait"#),
            [r"C:\Program Files\Ed\ed.exe", "--wait"]
        );
        assert_eq!(w(r"'D:\my ed\e.exe'"), [r"D:\my ed\e.exe"]);
        assert_eq!(w(r"C:\"), [r"C:\"], "a trailing backslash is a path");
        assert!(split_words(r#""C:\x"#, false).is_err());
    }

    #[test]
    fn rejects_unterminated_quotes_and_trailing_backslash() {
        assert!(split_words("vim 'abc", true).is_err());
        assert!(split_words("vim \"abc", true).is_err());
        assert!(split_words("vim abc\\", true).is_err());
    }

    #[test]
    fn argv_prefers_visual_then_editor_then_vi() {
        let p = PathBuf::from("/tmp/a.txt");
        let a = |v, e| editor_argv(v, e, &p).unwrap();
        assert_eq!(a(Some("nano"), Some("vim")), ["nano", "/tmp/a.txt"]);
        assert_eq!(a(None, Some("vim")), ["vim", "/tmp/a.txt"]);
        assert_eq!(a(Some(""), Some("vim")), ["vim", "/tmp/a.txt"]);
        assert_eq!(a(Some("  "), Some("vim")), ["vim", "/tmp/a.txt"]);
        let def = if cfg!(windows) { "notepad" } else { "vi" };
        assert_eq!(a(None, None), [def, "/tmp/a.txt"]);
        assert_eq!(a(Some(""), Some("")), [def, "/tmp/a.txt"]);
    }

    #[test]
    fn argv_splits_editor_with_flags_and_keeps_path_whole() {
        let p = PathBuf::from("/tmp/내 파일 'x' \"y\" $z.txt");
        let argv = editor_argv(Some("code -w"), None, &p).unwrap();
        assert_eq!(argv.len(), 3);
        assert_eq!(argv[0], "code");
        assert_eq!(argv[1], "-w");
        assert_eq!(argv[2], p.as_os_str());
        let argv = editor_argv(Some("'/opt/my ed/bin/ed' --wait"), None, &p).unwrap();
        assert_eq!(argv[0], "/opt/my ed/bin/ed");
        assert_eq!(argv.len(), 3);
    }

    #[test]
    fn the_line_goes_where_each_editor_reads_it() {
        let p = PathBuf::from("/w/my file.rs");
        let at = |spec: &str| -> Vec<String> {
            editor_argv_at(Some(spec), None, &p, Some(42))
                .unwrap()
                .into_iter()
                .map(|s| s.to_string_lossy().into_owned())
                .collect()
        };
        for vi in [
            "vi",
            "vim",
            "nvim",
            "/usr/bin/nano",
            "emacs -nw",
            "micro",
            "kak",
            "gvim -f",
        ] {
            let got = at(vi);
            assert_eq!(&got[got.len() - 2..], ["+42", "/w/my file.rs"], "{vi}");
        }
        assert_eq!(at("code -w"), ["code", "-w", "-g", "/w/my file.rs:42"]);
        assert_eq!(at("cursor"), ["cursor", "-g", "/w/my file.rs:42"]);
        assert_eq!(at("code.cmd"), ["code.cmd", "-g", "/w/my file.rs:42"]);
        assert_eq!(at("subl"), ["subl", "/w/my file.rs:42"]);
        assert_eq!(at("hx"), ["hx", "/w/my file.rs:42"]);
        assert_eq!(
            at(r"'C:\Tools\Code.EXE'"),
            [r"C:\Tools\Code.EXE", "-g", "/w/my file.rs:42"]
        );
        // an editor not known: no line, the file only
        assert_eq!(at("notepad"), ["notepad", "/w/my file.rs"]);
        assert_eq!(at("ed"), ["ed", "/w/my file.rs"]);
        // no line asked: as editor_argv
        assert_eq!(
            editor_argv_at(Some("vim"), None, &p, None).unwrap(),
            editor_argv(Some("vim"), None, &p).unwrap()
        );
    }

    #[test]
    fn argv_reports_unparsable_variable() {
        let p = PathBuf::from("/tmp/a");
        let e = editor_argv(Some("vim 'x"), None, &p).unwrap_err();
        assert!(e.contains("VISUAL") || e.contains("EDITOR"), "{e}");
    }

    #[cfg(unix)]
    #[test]
    fn run_argv_reports_exit_status_and_spawn_failure() {
        let ok = run_argv(&["true".into(), "ignored".into()]);
        assert_eq!(ok, Ok(()));
        let bad = run_argv(&["false".into()]).unwrap_err();
        assert!(bad.contains("종료 코드 1"), "{bad}");
        let missing = run_argv(&["/no/such/editor-xyz".into()]).unwrap_err();
        assert!(missing.contains("실행 실패"), "{missing}");
        assert!(run_argv(&[]).is_err());
    }

    #[test]
    fn editor_errors_in_english() {
        crate::i18n::with_lang(crate::i18n::Lang::En, || {
            assert_eq!(split_command("a 'b").unwrap_err(), "Unclosed quote");
            assert_eq!(run_argv(&[]).unwrap_err(), "Editor command is empty");
        });
    }
}
