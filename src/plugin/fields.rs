//! What an action asks for before it runs (docs/plugins.md 3.4): a form that
//! hdir draws. The answers go to the command in its environment and nowhere
//! else: a command line is seen by every user of the computer.

use std::ffi::OsString;

use super::drawable;
use crate::i18n::t;

/// Of one action.
pub const MAX_FIELDS: usize = 12;
/// Bytes of all answers of a form together: a variable of Windows has at most
/// 32,767 characters.
pub const MOST: usize = 32_000;
/// Rows of a field on the screen.
pub const MAX_LINES: u16 = 12;
const MAX_CHOICES: usize = 50;
const MAX_NAME: usize = 32;
/// What the variable of a field begins with; its name in capitals follows.
pub const VAR: &str = "HDIR_FIELD_";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Field {
    pub name: String,
    pub label: String,
    /// Rows on the screen. More than one: a text of any number of lines.
    pub lines: u16,
    /// The answer is one of these; none: it is typed.
    pub choices: Vec<String>,
    pub default: String,
    /// Not run while it is empty.
    pub required: bool,
}

impl Field {
    pub fn variable(&self) -> String {
        format!("{VAR}{}", self.name.to_ascii_uppercase())
    }

    pub fn many_lines(&self) -> bool {
        self.lines > 1
    }

    /// `text` as the field takes it: no controls but the line breaks of a
    /// field with lines, and nothing that is not seen.
    pub fn clean(&self, text: &str) -> String {
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        let blanks = if self.many_lines() { "    " } else { " " };
        let text = text.replace('\t', blanks);
        let mut before = ' ';
        let mut letters = text.chars().peekable();
        let mut clean = String::with_capacity(text.len());
        while let Some(c) = letters.next() {
            let keep = match c {
                '\n' => self.many_lines(),
                // (they join the letters of some scripts and the parts of an
                // emoji; in a token or an address they are only not seen)
                '\u{200C}' | '\u{200D}' => {
                    joins(before) && letters.peek().copied().is_some_and(joins)
                }
                _ => !crate::search_view::is_unsafe(c),
            };
            if keep {
                before = c;
                clean.push(c);
            }
        }
        clean
    }
}

/// Can `c` be one side of a joiner?
fn joins(c: char) -> bool {
    !c.is_ascii() && !crate::search_view::is_unsafe(c)
}

const KEYS: [&str; 6] = ["name", "label", "lines", "choices", "default", "required"];

/// `[[actions.fields]]`. An action whose fields are not understood is not to
/// run without them, so what is wrong here is an error.
pub fn parse(v: &toml::Value, at: &str, warnings: &mut Vec<String>) -> Result<Vec<Field>, String> {
    let Some(items) = v.as_array().filter(|a| !a.is_empty()) else {
        return Err(t(
            "fields는 [[actions.fields]] 배열이어야 함",
            "fields must be an array of [[actions.fields]] tables",
        )
        .into());
    };
    if items.len() > MAX_FIELDS {
        return Err(crate::tr!(
            "fields는 {MAX_FIELDS}개까지",
            "at most {MAX_FIELDS} fields"
        ));
    }
    let mut out: Vec<Field> = Vec::new();
    for (i, item) in items.iter().enumerate() {
        let n = i + 1;
        let field = field(
            item,
            &crate::tr!("{at}칸 {n}번: ", "{at}field {n}: "),
            warnings,
        )
        .map_err(|why| crate::tr!("칸 {n}번: {why}", "field {n}: {why}"))?;
        if out.iter().any(|f| f.name == field.name) {
            let name = field.name;
            return Err(crate::tr!(
                "칸 {n}번: 이름 {name}이 두 번 나옴",
                "field {n}: the name {name} is there twice"
            ));
        }
        out.push(field);
    }
    let bytes: usize = out.iter().map(|f| f.default.len()).sum();
    if bytes > MOST {
        return Err(too_much());
    }
    Ok(out)
}

fn field(item: &toml::Value, at: &str, warnings: &mut Vec<String>) -> Result<Field, String> {
    let table = item
        .as_table()
        .ok_or_else(|| t("테이블이 아님", "not a table").to_string())?;
    let name = table.get("name").and_then(toml::Value::as_str);
    let name = name.filter(|n| name_fits(n)).ok_or_else(|| {
        crate::tr!(
            "name은 a-z로 시작하는 a-z, 0-9, _ {MAX_NAME}자까지여야 함",
            "name must be a-z, 0-9 and _, begin with a-z and have at most {MAX_NAME} characters"
        )
    })?;
    let label = table
        .get("label")
        .and_then(toml::Value::as_str)
        .map(|s| drawable(s).trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| t("label이 없음", "no label").to_string())?;
    super::manifest::unknown_keys(table, &KEYS, at, warnings);
    let choices = match table.get("choices") {
        None => Vec::new(),
        Some(v) => choices(v)?,
    };
    let lines = match table.get("lines") {
        None => 1,
        Some(_) if !choices.is_empty() => {
            return Err(t(
                "choices와 lines는 함께 쓸 수 없음",
                "choices and lines do not go together",
            )
            .into());
        }
        Some(v) => v
            .as_integer()
            .and_then(|n| u16::try_from(n).ok())
            .filter(|n| (1..=MAX_LINES).contains(n))
            .ok_or_else(|| {
                crate::tr!(
                    "lines는 1에서 {MAX_LINES}까지의 수여야 함",
                    "lines must be a number from 1 to {MAX_LINES}"
                )
            })?,
    };
    let required = match table.get("required") {
        None => false,
        Some(v) => v.as_bool().ok_or_else(|| {
            t(
                "required는 true/false여야 함",
                "required must be true or false",
            )
            .to_string()
        })?,
    };
    let mut field = Field {
        name: name.into(),
        label,
        lines,
        choices,
        default: String::new(),
        required,
    };
    if let Some(v) = table.get("default") {
        let text = v.as_str().ok_or_else(|| {
            t("default는 문자열이어야 함", "default must be a string").to_string()
        })?;
        field.default = field.clean(text);
        if field.default != text {
            warnings.push(crate::tr!(
                "{at}default에서 쓸 수 없는 문자를 뺌",
                "{at}characters that cannot be used were taken out of default"
            ));
        }
    }
    if !field.choices.is_empty() {
        if field.default.is_empty() {
            field.default = field.choices[0].clone();
        } else if !field.choices.contains(&field.default) {
            return Err(t(
                "default가 choices에 없음",
                "default is not one of the choices",
            )
            .into());
        }
    }
    Ok(field)
}

fn name_fits(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && name.len() <= MAX_NAME
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

fn choices(v: &toml::Value) -> Result<Vec<String>, String> {
    let all: Option<Vec<String>> = v.as_array().and_then(|a| {
        a.iter()
            .map(|v| {
                let s = v.as_str()?;
                // (what is seen is what is given)
                (!s.is_empty() && s.trim() == s && drawable(s) == s).then(|| s.to_string())
            })
            .collect()
    });
    let all = all.filter(|a| (1..=MAX_CHOICES).contains(&a.len()));
    let once = |a: &Vec<String>| a.iter().enumerate().all(|(i, c)| !a[..i].contains(c));
    all.filter(once).ok_or_else(|| {
        crate::tr!(
            "choices는 서로 다른 글 1~{MAX_CHOICES}개의 배열이어야 함",
            "choices must be an array of 1 to {MAX_CHOICES} different texts"
        )
    })
}

pub fn too_much() -> String {
    crate::tr!(
        "모든 칸을 합쳐 {MOST}바이트까지임",
        "all fields together can have {MOST} bytes at the most"
    )
}

/// Why `answers` cannot be given to the command, and the field it is about.
pub fn check(fields: &[Field], answers: &[String]) -> Result<(), (usize, String)> {
    if fields.len() != answers.len() {
        let why = t(
            "입력 칸이 채워지지 않아 실행하지 않음",
            "the fields were not filled in: not started",
        );
        return Err((0, why.into()));
    }
    for (i, (field, answer)) in fields.iter().zip(answers).enumerate() {
        let label = &field.label;
        if field.required && answer.trim().is_empty() {
            return Err((i, crate::tr!("비어 있음: {label}", "Empty: {label}")));
        }
        let known = field.choices.is_empty() || field.choices.contains(answer);
        if !known || field.clean(answer) != *answer {
            let why = crate::tr!("쓸 수 없는 값: {label}", "Not a value to use: {label}");
            return Err((i, why));
        }
    }
    let bytes: usize = answers.iter().map(String::len).sum();
    if bytes > MOST {
        return Err((0, too_much()));
    }
    Ok(())
}

/// The variables of the command. An empty answer is there, and empty.
pub fn environment(fields: &[Field], answers: &[String]) -> Vec<(OsString, Option<OsString>)> {
    let each = fields.iter().zip(answers);
    each.map(|(f, a)| (f.variable().into(), Some(a.into())))
        .collect()
}

/// Characters of one answer in a question.
const DRAWN: usize = 80;

/// The answers as the question before a run names them: one line.
pub fn drawn(fields: &[Field], answers: &[String]) -> Option<String> {
    let given = fields.iter().zip(answers).filter(|(_, a)| !a.is_empty());
    let each = given.map(|(f, a)| {
        let text = crate::search_view::escaped(a);
        let mut short: String = text.chars().take(DRAWN).collect();
        if short.len() < text.len() {
            short.push('…');
        }
        format!("{} {short}", f.label)
    });
    let line = each.collect::<Vec<_>>().join(" · ");
    (!line.is_empty()).then_some(line)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(text: &str) -> (Result<Vec<Field>, String>, Vec<String>) {
        let table: toml::Table = toml::from_str(text).unwrap();
        let mut warnings = Vec::new();
        let got = parse(&table["fields"], "", &mut warnings);
        (got, warnings)
    }

    fn ok(text: &str) -> Vec<Field> {
        let (got, warnings) = read(text);
        assert!(warnings.is_empty(), "{warnings:?}");
        got.unwrap()
    }

    const FORM: &str = r#"
[[fields]]
name = "method"
label = "메서드"
choices = ["GET", "POST"]
[[fields]]
name = "url"
label = "주소"
required = true
default = "https://"
[[fields]]
name = "body_1"
label = "본문"
lines = 6
"#;

    #[test]
    fn the_fields_of_a_form_are_read() {
        let all = ok(FORM);
        let names: Vec<_> = all.iter().map(Field::variable).collect();
        assert_eq!(
            names,
            ["HDIR_FIELD_METHOD", "HDIR_FIELD_URL", "HDIR_FIELD_BODY_1"]
        );
        // the first choice, where none is named
        assert_eq!((&*all[0].default, all[0].lines), ("GET", 1));
        assert!(all[1].required && all[1].default == "https://");
        assert!(all[2].many_lines() && !all[2].required);
        let last = FORM.replace("\"POST\"]", "\"POST\"]\ndefault = \"POST\"");
        assert_eq!(ok(&last)[0].default, "POST");
    }

    /// Without its fields a command would do something else than was meant.
    #[test]
    fn a_field_that_is_not_understood_is_an_error() {
        let one = |rest: &str| read(&format!("[[fields]]\n{rest}")).0;
        assert!(one("name = \"a\"\nlabel = \"A\"").is_ok());
        for bad in [
            "label = \"A\"",
            "name = \"a\"",
            "name = \"a\"\nlabel = \" \"",
            "name = \"A\"\nlabel = \"A\"",
            "name = \"1a\"\nlabel = \"A\"",
            "name = \"a-b\"\nlabel = \"A\"",
            "name = \"a=b\"\nlabel = \"A\"",
            "name = \"\"\nlabel = \"A\"",
            "name = \"a23456789012345678901234567890123\"\nlabel = \"A\"",
            "name = \"a\"\nlabel = \"A\"\nlines = 0",
            "name = \"a\"\nlabel = \"A\"\nlines = 13",
            "name = \"a\"\nlabel = \"A\"\nlines = \"2\"",
            "name = \"a\"\nlabel = \"A\"\nrequired = 1",
            "name = \"a\"\nlabel = \"A\"\ndefault = 1",
            "name = \"a\"\nlabel = \"A\"\nchoices = []",
            "name = \"a\"\nlabel = \"A\"\nchoices = [\"x\", \"x\"]",
            "name = \"a\"\nlabel = \"A\"\nchoices = [\"x \"]",
            "name = \"a\"\nlabel = \"A\"\nchoices = [\"\\u001bx\"]",
            "name = \"a\"\nlabel = \"A\"\nchoices = [\"x\"]\ndefault = \"y\"",
            "name = \"a\"\nlabel = \"A\"\nchoices = [\"x\"]\nlines = 2",
        ] {
            assert!(one(bad).is_err(), "{bad}");
        }
        assert!(read("fields = []").0.is_err() && read("fields = 1").0.is_err());
        let two = "[[fields]]\nname = \"a\"\nlabel = \"A\"\n".repeat(2);
        assert!(read(&two).0.is_err());
        let many: String = (0..=MAX_FIELDS)
            .map(|i| format!("[[fields]]\nname = \"a{i}\"\nlabel = \"A\"\n"))
            .collect();
        assert!(read(&many).0.is_err());
        let long = format!(
            "[[fields]]\nname = \"a\"\nlabel = \"A\"\ndefault = \"{}\"",
            "x".repeat(MOST + 1)
        );
        assert!(read(&long).0.is_err());
    }

    #[test]
    fn a_default_has_no_controls_and_an_unknown_key_is_named() {
        let (got, warnings) = read(
            "[[fields]]\nname = \"a\"\nlabel = \"A\"\ndefault = \"x\\u001b\\ny\"\nsecret = true",
        );
        assert_eq!(got.unwrap()[0].default, "xy");
        assert!(warnings.iter().any(|w| w.contains("secret")));
        assert_eq!(warnings.len(), 2, "{warnings:?}");
        let (got, _) = read(
            "[[fields]]\nname = \"a\"\nlabel = \"A\"\nlines = 2\ndefault = \"x\\r\\n\\ty\\u0007\"",
        );
        assert_eq!(got.unwrap()[0].default, "x\n    y");
    }

    /// What is seen is what the command gets: a web page's zero-width blank
    /// in a token, or a mark that turns the text round, does not go unseen.
    #[test]
    fn marks_that_cannot_be_seen_are_taken_out() {
        let field = &ok(FORM)[1];
        assert_eq!(field.clean("a\u{200b}b\u{feff}\u{202e}c\u{2066}d"), "abcd");
        // (those that join letters and emoji stay)
        // a joiner is unseen where it joins nothing
        assert_eq!(
            field.clean("to\u{200d}ken\u{200c} \u{200d}한\u{200d}"),
            "token 한"
        );
        let joined = "👩\u{200d}💻 می\u{200c}خواهم 한글 é";
        assert_eq!(field.clean(joined), joined);
        assert!(check(&ok(FORM), &texts(["GET", "http://a\u{202e}b", ""])).is_err());
    }

    fn texts(answers: [&str; 3]) -> Vec<String> {
        answers.map(String::from).to_vec()
    }

    #[test]
    fn answers_are_looked_at_again_before_a_command_gets_them() {
        let all = ok(FORM);
        let at = |answers: [&str; 3]| check(&all, &texts(answers)).map_err(|(i, _)| i);
        assert_eq!(at(["POST", "http://a", "x\ny"]), Ok(()));
        assert_eq!(at(["GET", "http://a", ""]), Ok(()));
        assert_eq!(at(["PUT", "http://a", ""]), Err(0));
        assert_eq!(at(["GET", " ", ""]), Err(1));
        assert_eq!(at(["GET", "a\nb", ""]), Err(1));
        assert_eq!(at(["GET", "a\0b", ""]), Err(1));
        assert_eq!(at(["GET", "a", "x\x1b[2J"]), Err(2));
        assert!(at(["GET", "a", &"x".repeat(MOST)]).is_err());
        assert!(check(&all, &[]).is_err());
    }

    #[test]
    fn every_field_is_a_variable_also_an_empty_one() {
        let all = ok(FORM);
        let env = environment(&all, &texts(["GET", "http://a", ""]));
        let want = [
            ("HDIR_FIELD_METHOD", "GET"),
            ("HDIR_FIELD_URL", "http://a"),
            ("HDIR_FIELD_BODY_1", ""),
        ];
        assert_eq!(env, want.map(|(n, v)| (n.into(), Some(v.into()))));
    }

    #[test]
    fn a_question_names_what_was_filled_in_on_one_line() {
        let all = ok(FORM);
        let line = drawn(&all, &texts(["GET", "http://a", "x\ny"])).unwrap();
        assert!(line.starts_with("메서드 GET · 주소 http://a · 본문 x"));
        assert!(!line.contains('\n'));
        let long = drawn(&all, &texts(["GET", &"x".repeat(500), ""])).unwrap();
        assert!(long.ends_with('…') && long.chars().count() < 110, "{long}");
        assert_eq!(drawn(&all, &texts(["", "", ""])), None);
    }
}
