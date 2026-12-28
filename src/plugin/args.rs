//! The words of `list` and `run`: placeholders are found once when the file
//! is read, so a value is never looked into for further ones.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::companion::check_windows_path;
use crate::i18n::t;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Part {
    Literal(String),
    Id,
    Path,
    Dir,
    /// The place one is in (`places`).
    At,
    /// The files chosen in the panel, one argument each.
    Files,
}

/// The most files `{files}` stands for.
pub const MAX_FILES: usize = 1000;
/// Bytes of all their paths; a command line of Windows is shorter.
const MAX_FILE_BYTES: usize = 100 * 1024;
const MAX_FILE_BYTES_WINDOWS: usize = 24 * 1024;

/// One argument.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Template(pub Vec<Part>);

impl Template {
    /// The text of an argument without a placeholder.
    pub fn literal(&self) -> Option<&str> {
        match self.0.as_slice() {
            [] => Some(""),
            [Part::Literal(s)] => Some(s),
            _ => None,
        }
    }
}

/// What the placeholders stand for now.
#[derive(Debug, Clone, Copy, Default)]
pub struct Values<'a> {
    pub id: Option<&'a str>,
    pub path: Option<&'a Path>,
    pub dir: Option<&'a Path>,
    pub at: Option<&'a str>,
    pub files: &'a [PathBuf],
}

/// Why `{files}` cannot stand for `files`.
pub fn check_files(files: &[PathBuf], windows: bool) -> Result<(), String> {
    if files.is_empty() {
        return Err(t(
            "고른 파일이 없어 실행하지 않음",
            "no file is chosen: not started",
        )
        .into());
    }
    check_file_count(files.len())?;
    let most = if windows {
        MAX_FILE_BYTES_WINDOWS
    } else {
        MAX_FILE_BYTES
    };
    let bytes: usize = files.iter().map(|f| f.as_os_str().len()).sum();
    if bytes > most {
        let most = most / 1024;
        return Err(crate::tr!(
            "고른 파일의 경로가 {most} KiB를 넘어 실행하지 않음",
            "the paths of the chosen files are over {most} KiB: not started"
        ));
    }
    Ok(())
}

/// Before the paths are made: a panel may have any number of marks.
pub fn check_file_count(count: usize) -> Result<(), String> {
    match count > MAX_FILES {
        true => Err(crate::tr!(
            "파일은 {MAX_FILES}개까지만 넘길 수 있음 (고른 것 {count}개)",
            "at most {MAX_FILES} files can be passed on ({count} are chosen)"
        )),
        false => Ok(()),
    }
}

/// Reads `{id}`, `{at}`, `{path}`, `{dir}`, `{files}` and `{{` `}}`.
pub fn parse(input: &str) -> Result<Template, String> {
    if input.contains('\0') {
        return Err(t(
            "인자에 널 문자를 쓸 수 없음",
            "NUL is not allowed in an argument",
        )
        .into());
    }
    let unmatched = || {
        crate::tr!(
            "짝이 맞지 않는 중괄호: {input:?}",
            "unmatched brace: {input:?}"
        )
    };
    let mut parts = Vec::new();
    let mut lit = String::new();
    let mut rest = input;
    while let Some(c) = rest.chars().next() {
        if rest.starts_with("{{") || rest.starts_with("}}") {
            lit.push(c);
            rest = &rest[2..];
        } else if c == '{' {
            let (token, after) = rest[1..].split_once('}').ok_or_else(unmatched)?;
            let part = match token {
                "id" => Part::Id,
                "path" => Part::Path,
                "dir" => Part::Dir,
                "at" => Part::At,
                "files" => Part::Files,
                other => {
                    return Err(crate::tr!(
                        "알 수 없는 자리표시자: {other:?}",
                        "unknown placeholder: {other:?}"
                    ));
                }
            };
            if !lit.is_empty() {
                parts.push(Part::Literal(std::mem::take(&mut lit)));
            }
            parts.push(part);
            rest = after;
        } else if c == '}' {
            return Err(unmatched());
        } else {
            lit.push(c);
            rest = &rest[c.len_utf8()..];
        }
    }
    if !lit.is_empty() {
        parts.push(Part::Literal(lit));
    }
    if parts.len() > 1 && parts.contains(&Part::Files) {
        return Err(t(
            "{files}는 다른 글자 없이 한 단어여야 함",
            "{files} must be a word of its own",
        )
        .into());
    }
    Ok(Template(parts))
}

/// The arguments to start with (the program's word included).
pub fn expand(words: &[Template], values: Values<'_>) -> Result<Vec<OsString>, String> {
    let mut out = Vec::with_capacity(words.len());
    // after a literal `--` a program reads no options
    let mut options_ended = false;
    for word in words {
        if word.0 == [Part::Files] {
            check_files(values.files, cfg!(windows))?;
            for file in values.files {
                check_windows_path(file)?;
                out.push(file.into());
            }
            continue;
        }
        let mut arg = OsString::new();
        for part in &word.0 {
            match part {
                Part::Literal(s) => arg.push(s),
                Part::Id => push_text(&mut arg, "{id}", values.id, options_ended)?,
                Part::At => push_text(&mut arg, "{at}", values.at, options_ended)?,
                // (`parse` lets it be only a word of its own)
                Part::Files => return Err(no_value("{files}")),
                Part::Path => {
                    let path = values.path.ok_or_else(|| no_value("{path}"))?;
                    check_windows_path(path)?;
                    arg.push(path);
                }
                Part::Dir => {
                    let dir = values.dir.ok_or_else(|| no_value("{dir}"))?;
                    check_windows_path(dir)?;
                    arg.push(dir);
                }
            }
        }
        options_ended |= word.literal() == Some("--");
        out.push(arg);
    }
    Ok(out)
}

/// A row's text: it must not be read as an option.
fn push_text(
    arg: &mut OsString,
    name: &str,
    value: Option<&str>,
    options_ended: bool,
) -> Result<(), String> {
    let value = value.ok_or_else(|| no_value(name))?;
    if value.starts_with('-') && !options_ended {
        return Err(crate::tr!(
            "{name}가 '-'로 시작해 옵션으로 읽힐 수 있어 실행하지 않음 (앞에 \"--\"가 필요함)",
            "{name} starts with '-' and could be read as an option: not started (it needs \"--\" before it)"
        ));
    }
    arg.push(value);
    Ok(())
}

fn no_value(name: &str) -> String {
    crate::tr!(
        "{name}에 넣을 값이 없어 실행하지 않음",
        "there is no value for {name}: not started"
    )
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    fn words(w: &[&str]) -> Vec<Template> {
        w.iter().map(|s| parse(s).unwrap()).collect()
    }

    fn strings(v: Vec<OsString>) -> Vec<String> {
        v.into_iter().map(|s| s.into_string().unwrap()).collect()
    }

    fn id(id: &str) -> Values<'_> {
        Values {
            id: Some(id),
            ..Values::default()
        }
    }

    #[test]
    fn placeholders_and_doubled_braces_are_read() {
        let v = Values {
            id: Some("a"),
            path: Some(Path::new("p q")),
            dir: Some(Path::new("한글 폴더")),
            ..Values::default()
        };
        let out = expand(&words(&["x", "{{{id}}}", "{path}:{dir}", "{{id}}", ""]), v);
        assert_eq!(
            strings(out.unwrap()),
            ["x", "{a}", "p q:한글 폴더", "{id}", ""]
        );
    }

    #[test]
    fn unknown_and_unmatched_braces_are_refused() {
        for bad in ["{file}", "{", "}", "{id", "{{id}", "{i{d}", "a\0b"] {
            assert!(parse(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_value_is_one_argument_and_is_not_read_again() {
        let value = "a b'c \"d\" {dir}\n$(x); `y` 한글";
        let out = expand(&words(&["x", "{id}"]), id(value)).unwrap();
        assert_eq!(strings(out), ["x", value]);
    }

    #[test]
    fn an_id_that_looks_like_an_option_needs_the_double_dash_before_it() {
        for w in [
            &["x", "{id}"][..],
            &["x", "{id}", "--"],
            &["x", "a--", "{id}"],
        ] {
            assert!(expand(&words(w), id("-rf")).is_err(), "{w:?}");
        }
        // inside a longer argument it is the value that counts
        assert!(expand(&words(&["x", "--name={id}"]), id("-rf")).is_err());
        let out = expand(&words(&["x", "--", "{id}"]), id("-rf")).unwrap();
        assert_eq!(strings(out), ["x", "--", "-rf"]);
    }

    #[test]
    fn a_placeholder_without_a_value_is_refused_with_its_name() {
        for name in ["{id}", "{path}", "{dir}"] {
            let err = expand(&words(&["x", name]), Values::default()).unwrap_err();
            assert!(err.contains(name), "{err}");
        }
    }

    #[test]
    fn a_literal_is_told_from_a_placeholder() {
        assert_eq!(parse("a{{}}").unwrap().literal(), Some("a{}"));
        assert_eq!(parse("").unwrap().literal(), Some(""));
        assert_eq!(parse("a{id}").unwrap().literal(), None);
    }

    fn at(at: &str) -> Values<'_> {
        Values {
            at: Some(at),
            ..Values::default()
        }
    }

    #[test]
    fn at_is_one_argument_that_may_be_empty_and_is_no_option() {
        let out = expand(&words(&["x", "{at}", "s3://{at}"]), at("")).unwrap();
        assert_eq!(strings(out), ["x", "", "s3://"]);
        let out = expand(&words(&["x", "{at}"]), at("버킷/a b/")).unwrap();
        assert_eq!(strings(out), ["x", "버킷/a b/"]);
        assert!(expand(&words(&["x", "{at}"]), at("-x/")).is_err());
        let out = expand(&words(&["x", "--", "{at}"]), at("-x/")).unwrap();
        assert_eq!(strings(out), ["x", "--", "-x/"]);
        assert!(expand(&words(&["x", "{at}"]), Values::default()).is_err());
    }

    #[test]
    fn files_become_one_argument_each() {
        let files = [PathBuf::from("/a/b c"), PathBuf::from("/a/한글 '\"")];
        let v = Values {
            files: &files,
            ..Values::default()
        };
        let out = expand(&words(&["x", "--", "{files}", "end"]), v).unwrap();
        assert_eq!(strings(out), ["x", "--", "/a/b c", "/a/한글 '\"", "end"]);
    }

    #[test]
    fn files_stand_alone_in_their_word() {
        for bad in ["x{files}", "{files}x", "{files}{files}", "{dir}{files}"] {
            assert!(parse(bad).is_err(), "{bad}");
        }
        assert_eq!(parse("{{files}}").unwrap().literal(), Some("{files}"));
    }

    #[test]
    fn no_file_or_too_many_or_too_long_is_refused_with_why() {
        let n = |count: usize, len: usize| -> Vec<PathBuf> {
            (0..count).map(|_| PathBuf::from("a".repeat(len))).collect()
        };
        for windows in [false, true] {
            assert!(check_files(&[], windows).is_err());
            assert!(check_files(&n(MAX_FILES, 3), windows).is_ok());
            let many = check_files(&n(MAX_FILES + 1, 3), windows).unwrap_err();
            assert!(many.contains("1000"), "{many}");
        }
        assert!(check_files(&n(100, 1024), false).is_ok());
        let long = check_files(&[n(100, 1024), n(1, 1)].concat(), false).unwrap_err();
        assert!(long.contains("100 KiB"), "{long}");
        assert!(check_files(&n(24, 1024), true).is_ok());
        let long = check_files(&[n(24, 1024), n(1, 1)].concat(), true).unwrap_err();
        assert!(long.contains("24 KiB"), "{long}");
        let v = Values::default();
        assert!(expand(&words(&["x", "{files}"]), v).is_err());
    }
}
