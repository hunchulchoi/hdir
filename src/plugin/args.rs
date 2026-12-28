//! The words of `list` and `run`: placeholders are found once when the file
//! is read, so a value is never looked into for further ones.

use std::ffi::OsString;
use std::path::Path;

use crate::companion::check_windows_path;
use crate::i18n::t;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Part {
    Literal(String),
    Id,
    Path,
    Dir,
}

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
}

/// Reads `{id}`, `{path}`, `{dir}` and `{{` `}}`.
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
    Ok(Template(parts))
}

/// The arguments to start with (the program's word included).
pub fn expand(words: &[Template], values: Values<'_>) -> Result<Vec<OsString>, String> {
    let mut out = Vec::with_capacity(words.len());
    // after a literal `--` a program reads no options
    let mut options_ended = false;
    for word in words {
        let mut arg = OsString::new();
        for part in &word.0 {
            match part {
                Part::Literal(s) => arg.push(s),
                Part::Id => {
                    let id = values.id.ok_or_else(|| no_value("{id}"))?;
                    if id.starts_with('-') && !options_ended {
                        return Err(t(
                            "{id}가 '-'로 시작해 옵션으로 읽힐 수 있어 실행하지 않음 (앞에 \"--\"가 필요함)",
                            "{id} starts with '-' and could be read as an option: not started (it needs \"--\" before it)",
                        )
                        .into());
                    }
                    arg.push(id);
                }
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

fn no_value(name: &str) -> String {
    crate::tr!(
        "{name}에 넣을 값이 없어 실행하지 않음",
        "there is no value for {name}: not started"
    )
}

#[cfg(test)]
mod tests {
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
}
