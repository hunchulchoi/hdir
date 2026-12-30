//! `plugin.toml`. What makes the plugin unusable is an error; what can be
//! done without is a warning.

use std::time::Duration;

use crate::i18n::t;

use super::args::{self, Part, Template};
use super::fields::{self, Field};
use super::{API, MAX_COLUMNS, drawable};

pub const DEFAULT_TIMEOUT_MS: u64 = 5000;
pub const MAX_TIMEOUT_MS: u64 = 30_000;
pub const MIN_REFRESH_SECS: u64 = 2;
/// A `quiet` action changes something: it is not ended as soon as a list is.
pub const QUIET_TIMEOUT: Duration = Duration::from_secs(10 * 60);
pub const MAX_QUIET_TIMEOUT_MS: u64 = 60 * 60 * 1000;
/// Keys a tool window has itself (docs/plugins.md 4, docs/keys.md), with the
/// cursor keys of the `vim` preset. Esc and Tab are no single character.
pub const RESERVED_KEYS: &str = "fq?r/yo<>=\\jkgG";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Format {
    #[default]
    Tsv,
    Json,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Show {
    View,
    Quiet,
    Screen,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Action {
    pub key: Option<char>,
    pub title: String,
    pub run: Vec<Template>,
    pub show: Show,
    pub danger: bool,
    /// How long a `quiet` command may run, when it says so.
    pub timeout: Option<Duration>,
    /// `ask` as written.
    pub ask: Option<bool>,
    /// Written with the key `d`, whether or not it got the key.
    pub deletes: bool,
    /// What the user fills in before it runs.
    pub fields: Vec<Field>,
}

impl Action {
    /// Whether the command is shown and asked about before it runs.
    pub fn asks(&self) -> bool {
        // `ask = false` does not reach what destroys
        self.danger
            || self.deletes
            || self.key == Some('d')
            || self.ask.unwrap_or(self.show != Show::View)
    }

    /// Whether there has to be a row under the cursor.
    pub fn needs_row(&self) -> bool {
        self.has(|p| matches!(p, Part::Id | Part::Path))
    }

    /// Whether the files of the panel go into the command.
    pub fn uses_files(&self) -> bool {
        self.has(|p| matches!(p, Part::Files))
    }

    fn has(&self, part: fn(&Part) -> bool) -> bool {
        self.run.iter().flat_map(|w| &w.0).any(part)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Manifest {
    pub title: String,
    /// The program first.
    pub list: Vec<Template>,
    pub columns: Vec<String>,
    pub format: Format,
    /// 0: only on request.
    pub refresh_secs: u64,
    pub timeout: Duration,
    /// A row whose id ends with `/` can be gone into.
    pub places: bool,
    pub actions: Vec<Action>,
}

/// The manifest and its warnings, or why the plugin cannot be used.
pub fn parse(text: &str) -> Result<(Manifest, Vec<String>), String> {
    let table: toml::Table = toml::from_str(text).map_err(|e| {
        let e = e.to_string();
        // the last line says what, the ones before where
        let why = drawable(e.trim_end().lines().last().unwrap_or(""));
        crate::tr!(
            "plugin.toml 형식 오류: {why}",
            "plugin.toml is malformed: {why}"
        )
    })?;
    if table.get("api").and_then(toml::Value::as_integer) != Some(API) {
        return Err(crate::tr!(
            "api = {API}이어야 함",
            "api = {API} is required"
        ));
    }
    let title = text_of(table.get("title"))
        .ok_or_else(|| t("title이 없음", "title is missing").to_string())?;
    let list = words(table.get("list")).map_err(|why| format!("list: {why}"))?;
    if list
        .iter()
        .flat_map(|w| &w.0)
        .any(|p| matches!(p, Part::Id | Part::Path))
    {
        return Err(t(
            "list: {id}와 {path}는 행이 있어야 쓸 수 있음",
            "list: {id} and {path} need a row",
        )
        .into());
    }
    if list.iter().flat_map(|w| &w.0).any(|p| *p == Part::Files) {
        return Err(t(
            "list: {files}는 동작의 run에서만 쓸 수 있음",
            "list: {files} is for the run of an action only",
        )
        .into());
    }

    let mut warnings = Vec::new();
    unknown_keys(&table, &KEYS, "", &mut warnings);
    let places = match table.get("places") {
        None => false,
        Some(toml::Value::Boolean(b)) => *b,
        Some(_) => {
            warnings.push(crate::tr!(
                "places는 true/false여야 함, false 사용",
                "places must be true or false, using false"
            ));
            false
        }
    };
    if !places && has_at(&list) {
        return Err(format!("list: {}", needs_places()));
    }

    let columns = match table.get("columns") {
        None => Vec::new(),
        Some(v) => {
            let names: Option<Vec<String>> = v.as_array().and_then(|a| {
                a.iter()
                    .map(|v| v.as_str().map(drawable))
                    .collect::<Option<_>>()
            });
            let mut names = names.unwrap_or_else(|| {
                warnings.push(crate::tr!(
                    "columns는 문자열 배열이어야 함, 무시",
                    "columns must be an array of strings, ignored"
                ));
                Vec::new()
            });
            if names.len() > MAX_COLUMNS {
                warnings.push(crate::tr!(
                    "columns는 {MAX_COLUMNS}개까지만 씀",
                    "only {MAX_COLUMNS} columns are used"
                ));
                names.truncate(MAX_COLUMNS);
            }
            names
        }
    };
    let format = match table.get("format").map(|v| v.as_str()) {
        None | Some(Some("tsv")) => Format::Tsv,
        Some(Some("json")) => Format::Json,
        Some(_) => {
            warnings.push(crate::tr!(
                "format은 \"tsv\" 또는 \"json\"이어야 함, tsv 사용",
                "format must be \"tsv\" or \"json\", using tsv"
            ));
            Format::Tsv
        }
    };
    let refresh_secs = number(
        &table,
        "refresh_secs",
        0,
        |n| n == 0 || n >= MIN_REFRESH_SECS,
        &mut warnings,
    );
    let timeout_ms = number(
        &table,
        "timeout_ms",
        DEFAULT_TIMEOUT_MS,
        |n| (1..=MAX_TIMEOUT_MS).contains(&n),
        &mut warnings,
    );
    let actions = actions(table.get("actions"), places, &mut warnings);

    let manifest = Manifest {
        title,
        list,
        columns,
        format,
        refresh_secs,
        timeout: Duration::from_millis(timeout_ms),
        places,
        actions,
    };
    Ok((manifest, warnings))
}

fn has_at(words: &[Template]) -> bool {
    words.iter().flat_map(|w| &w.0).any(|p| *p == Part::At)
}

fn needs_places() -> &'static str {
    t(
        "{at}은 places = true일 때만 쓸 수 있음",
        "{at} needs places = true",
    )
}

const KEYS: [&str; 9] = [
    "api",
    "title",
    "list",
    "columns",
    "format",
    "refresh_secs",
    "timeout_ms",
    "places",
    "actions",
];
const ACTION_KEYS: [&str; 8] = [
    "key",
    "title",
    "run",
    "show",
    "danger",
    "ask",
    "timeout_ms",
    "fields",
];

pub(super) fn unknown_keys(
    table: &toml::Table,
    known: &[&str],
    at: &str,
    warnings: &mut Vec<String>,
) {
    for key in table.keys().filter(|k| !known.contains(&k.as_str())) {
        let key = drawable(key);
        warnings.push(crate::tr!(
            "{at}알 수 없는 키 무시: {key}",
            "{at}unknown key ignored: {key}"
        ));
    }
}

/// A string with something to see in it.
fn text_of(v: Option<&toml::Value>) -> Option<String> {
    let s = drawable(v?.as_str()?);
    let s = s.trim();
    (!s.is_empty()).then(|| s.to_string())
}

fn number(
    table: &toml::Table,
    key: &str,
    default: u64,
    fits: impl Fn(u64) -> bool,
    warnings: &mut Vec<String>,
) -> u64 {
    let Some(v) = table.get(key) else {
        return default;
    };
    match v.as_integer().and_then(|n| u64::try_from(n).ok()) {
        Some(n) if fits(n) => n,
        _ => {
            warnings.push(crate::tr!(
                "{key} 값이 범위 밖, 기본 {default} 사용",
                "{key} is out of range, using the default {default}"
            ));
            default
        }
    }
}

/// An argv: the program first, and never from a placeholder, or a row could
/// choose what runs.
fn words(v: Option<&toml::Value>) -> Result<Vec<Template>, String> {
    let words: Option<Vec<&str>> = v
        .and_then(toml::Value::as_array)
        .and_then(|a| a.iter().map(toml::Value::as_str).collect());
    let Some(words) = words.filter(|w| !w.is_empty()) else {
        return Err(t(
            "비어 있지 않은 문자열 배열이 필요함",
            "a non-empty array of strings is required",
        )
        .into());
    };
    let words = words
        .into_iter()
        .map(args::parse)
        .collect::<Result<Vec<_>, _>>()?;
    if words[0].literal().is_none_or(str::is_empty) {
        return Err(t(
            "첫 단어는 자리표시자 없는 프로그램이어야 함",
            "the first word must be a program, with no placeholder",
        )
        .into());
    }
    if words
        .iter()
        .flat_map(|w| &w.0)
        .filter(|p| **p == Part::Files)
        .count()
        > 1
    {
        return Err(t(
            "{files}는 한 번만 쓸 수 있음",
            "{files} can be used only once",
        )
        .into());
    }
    super::words::check(&words)?;
    Ok(words)
}

fn actions(v: Option<&toml::Value>, places: bool, warnings: &mut Vec<String>) -> Vec<Action> {
    let Some(v) = v else {
        return Vec::new();
    };
    let Some(items) = v.as_array() else {
        warnings.push(crate::tr!(
            "actions는 [[actions]] 배열이어야 함, 무시",
            "actions must be an array of [[actions]] tables, ignored"
        ));
        return Vec::new();
    };
    let mut out: Vec<Action> = Vec::new();
    for (i, item) in items.iter().enumerate() {
        let at = crate::tr!("동작 {}번: ", "action {}: ", i + 1);
        let read = action(item, &at, warnings).and_then(|a| match !places && has_at(&a.run) {
            true => Err(format!("run: {}", needs_places())),
            false => Ok(a),
        });
        match read {
            Ok(mut a) => {
                if let Some(c) = a.key
                    && out.iter().any(|o| o.key == Some(c))
                {
                    warnings.push(crate::tr!(
                        "{at}키 {c}는 앞 동작이 씀, 키 없이 둠",
                        "{at}an earlier action has the key {c}, left without it"
                    ));
                    a.key = None;
                }
                out.push(a);
            }
            Err(why) => warnings.push(crate::tr!("{at}{why}, 건너뜀", "{at}{why}, skipped")),
        }
    }
    out
}

fn action(item: &toml::Value, at: &str, warnings: &mut Vec<String>) -> Result<Action, String> {
    let table = item
        .as_table()
        .ok_or_else(|| t("테이블이 아님", "not a table").to_string())?;
    let title =
        text_of(table.get("title")).ok_or_else(|| t("title이 없음", "no title").to_string())?;
    let run = words(table.get("run")).map_err(|why| format!("run: {why}"))?;
    unknown_keys(table, &ACTION_KEYS, at, warnings);
    let fields = match table.get("fields") {
        None => Vec::new(),
        Some(v) => fields::parse(v, at, warnings)?,
    };

    // what is not understood leans to asking
    let show = match table.get("show").map(|v| v.as_str()) {
        None | Some(Some("screen")) => Show::Screen,
        Some(Some("view")) => Show::View,
        Some(Some("quiet")) => Show::Quiet,
        Some(_) => {
            warnings.push(crate::tr!(
                "{at}show는 view, quiet, screen 중 하나여야 함, screen 사용",
                "{at}show must be view, quiet or screen, using screen"
            ));
            Show::Screen
        }
    };
    let mut flag = |key: &str| match table.get(key) {
        None => Ok(None),
        Some(toml::Value::Boolean(b)) => Ok(Some(*b)),
        Some(_) => {
            warnings.push(crate::tr!(
                "{at}{key}는 true/false여야 함",
                "{at}{key} must be true or false"
            ));
            Err(())
        }
    };
    let danger = flag("danger").map_or(true, |v| v.unwrap_or(false));
    let ask = flag("ask").unwrap_or(None);

    let written = table.get("key");
    let mut key = None;
    if let Some(v) = written {
        let one = v.as_str().and_then(|s| {
            let mut chars = s.chars();
            let c = chars.next()?;
            (chars.next().is_none() && !c.is_control() && drawable(s) == s).then_some(c)
        });
        match one {
            None => warnings.push(crate::tr!(
                "{at}key는 글자 하나여야 함, 키 없이 둠",
                "{at}key must be one character, left without it"
            )),
            Some(c) if RESERVED_KEYS.contains(c) => warnings.push(crate::tr!(
                "{at}키 {c}는 hdir가 씀, 키 없이 둠",
                "{at}hdir has the key {c}, left without it"
            )),
            Some(c) => key = Some(c),
        }
    }
    let timeout = table.get("timeout_ms").and_then(|v| {
        let ms = v.as_integer().and_then(|n| u64::try_from(n).ok());
        let fits = ms.filter(|n| (1..=MAX_QUIET_TIMEOUT_MS).contains(n));
        if show != Show::Quiet {
            warnings.push(crate::tr!(
                "{at}timeout_ms는 quiet 동작에만 씀, 무시",
                "{at}timeout_ms is for a quiet action only, ignored"
            ));
            return None;
        }
        if fits.is_none() {
            warnings.push(crate::tr!(
                "{at}timeout_ms 값이 범위 밖, 기본 10분 사용",
                "{at}timeout_ms is out of range, using the default of 10 minutes"
            ));
        }
        fits.map(Duration::from_millis)
    });
    Ok(Action {
        timeout,
        key,
        title,
        run,
        show,
        danger,
        ask,
        deletes: written.and_then(toml::Value::as_str) == Some("d"),
        fields,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEAD: &str = "api = 1\ntitle = \"파드\"\nlist = [\"./list.sh\"]\n";

    fn ok(rest: &str) -> (Manifest, Vec<String>) {
        parse(&format!("{HEAD}{rest}")).unwrap()
    }

    fn clean(rest: &str) -> Manifest {
        let (m, w) = ok(rest);
        assert!(w.is_empty(), "{w:?}");
        m
    }

    fn action(rest: &str) -> String {
        format!("[[actions]]\ntitle = \"t\"\nrun = [\"x\"]\n{rest}\n")
    }

    #[test]
    fn the_design_example_is_read() {
        let m = clean(
            r#"
columns = ["이름", "상태"]
refresh_secs = 0
timeout_ms = 5000
[[actions]]
key = "l"
title = "로그"
run = ["kubectl", "logs", "--tail=500", "--", "{id}"]
show = "view"
[[actions]]
key = "d"
title = "삭제"
run = ["kubectl", "delete", "pod", "--", "{id}"]
show = "quiet"
danger = true
"#,
        );
        assert_eq!(m.title, "파드");
        assert_eq!(m.list[0].literal(), Some("./list.sh"));
        assert_eq!(m.columns, ["이름", "상태"]);
        assert_eq!(m.format, Format::Tsv);
        assert_eq!(m.actions.len(), 2);
        assert_eq!(m.actions[0].key, Some('l'));
        assert_eq!(m.actions[0].show, Show::View);
        assert!(!m.actions[0].asks());
        assert!(m.actions[1].danger && m.actions[1].asks());
    }

    /// HDIR-550.
    #[test]
    fn an_action_may_ask_for_something_first() {
        let form = "[[actions.fields]]\nname = \"url\"\nlabel = \"주소\"\n";
        let m = clean(&format!(
            "{}{form}{}",
            action("show = \"view\""),
            action("")
        ));
        assert_eq!(m.actions[0].fields[0].name, "url");
        assert!(m.actions[1].fields.is_empty() && !m.actions[0].asks());
        // one whose fields are wrong is left out: it would run without them
        let wrong = format!(
            "{}{}{}",
            action(""),
            form.replace("url", "U R L"),
            action("key = \"x\"")
        );
        let (m, warnings) = ok(&wrong);
        assert_eq!((m.actions.len(), m.actions[0].key), (1, Some('x')));
        assert_eq!(warnings.len(), 1, "{warnings:?}");
    }

    #[test]
    fn defaults_and_json() {
        let m = clean("");
        assert_eq!(m.refresh_secs, 0);
        assert_eq!(m.timeout, Duration::from_millis(5000));
        assert!(m.columns.is_empty() && m.actions.is_empty());
        assert_eq!(clean("format = \"json\"").format, Format::Json);
        assert_eq!(clean("format = \"tsv\"").format, Format::Tsv);
    }

    #[test]
    fn what_makes_a_plugin_unusable_is_an_error() {
        for bad in [
            "title = \"t\"\nlist = [\"x\"]",
            "api = 2\ntitle = \"t\"\nlist = [\"x\"]",
            "api = \"1\"\ntitle = \"t\"\nlist = [\"x\"]",
            "api = 1\nlist = [\"x\"]",
            "api = 1\ntitle = \" \\u001b \"\nlist = [\"x\"]",
            "api = 1\ntitle = \"t\"",
            "api = 1\ntitle = \"t\"\nlist = []",
            "api = 1\ntitle = \"t\"\nlist = \"x\"",
            "api = 1\ntitle = \"t\"\nlist = [1]",
            "api = 1\ntitle = \"t\"\nlist = [\"\"]",
            "api = 1\ntitle = \"t\"\nlist = [\"{dir}\"]",
            "api = 1\ntitle = \"t\"\nlist = [\"x\", \"{id}\"]",
            "api = 1\ntitle = \"t\"\nlist = [\"x\", \"{path}\"]",
            "api = 1\ntitle = \"t\"\nlist = [\"x\", \"{nope}\"]",
            "not toml [",
        ] {
            assert!(parse(bad).is_err(), "{bad:?}");
        }
        assert!(parse("api = 1\ntitle = \"t\"\nlist = [\"x\", \"{dir}\"]").is_ok());
    }

    #[test]
    fn unknown_keys_are_warnings() {
        let (m, w) = ok(&format!("colour = 1\n{}", action("shell = true")));
        assert_eq!(m.actions.len(), 1);
        assert_eq!(w.len(), 2, "{w:?}");
        assert!(w[0].contains("colour") && w[1].contains("shell"), "{w:?}");
    }

    #[test]
    fn bad_numbers_fall_back_with_a_warning() {
        for bad in ["1", "-5", "2.5", "\"3\""] {
            let (m, w) = ok(&format!("refresh_secs = {bad}"));
            assert_eq!((m.refresh_secs, w.len()), (0, 1), "{bad}");
        }
        for bad in ["0", "-1", "30001", "\"9\""] {
            let (m, w) = ok(&format!("timeout_ms = {bad}"));
            assert_eq!((m.timeout.as_millis(), w.len()), (5000, 1), "{bad}");
        }
        assert_eq!(clean("refresh_secs = 2").refresh_secs, 2);
        assert_eq!(clean("timeout_ms = 30000").timeout.as_millis(), 30_000);
    }

    #[test]
    fn at_most_twelve_columns() {
        let names: Vec<String> = (0..14).map(|i| format!("\"c{i}\"")).collect();
        let (m, w) = ok(&format!("columns = [{}]", names.join(",")));
        assert_eq!((m.columns.len(), w.len()), (12, 1));
        let (m, w) = ok("columns = [\"a\", 2]");
        assert_eq!((m.columns.len(), w.len()), (0, 1));
    }

    #[test]
    fn drawn_texts_lose_controls() {
        let text = "api = 1\ntitle = \"a\\u001b[31mb\\u202ec\"\nlist = [\"x\"]\n\
                    columns = [\"d\\ne\"]\n[[actions]]\ntitle = \"f\\u2028g\"\nrun = [\"x\"]";
        let (m, _) = parse(text).unwrap();
        assert_eq!(m.title, "abc");
        assert_eq!(m.columns, ["d e"]);
        assert_eq!(m.actions[0].title, "f?g");
    }

    #[test]
    fn a_reserved_key_is_taken_away_and_the_action_stays() {
        for c in RESERVED_KEYS.chars() {
            let key = if c == '\\' {
                "\\\\".into()
            } else {
                c.to_string()
            };
            let (m, w) = ok(&action(&format!("key = \"{key}\"")));
            assert_eq!(m.actions.len(), 1, "{c}");
            assert_eq!((m.actions[0].key, w.len()), (None, 1), "{c}");
        }
        for bad in ["\"ab\"", "\"\"", "\"\\t\"", "5"] {
            let (m, w) = ok(&action(&format!("key = {bad}")));
            assert_eq!((m.actions[0].key, w.len()), (None, 1), "{bad}");
        }
    }

    #[test]
    fn the_same_key_twice_goes_to_the_first() {
        let (m, w) = ok(&format!(
            "{}{}",
            action("key = \"x\""),
            action("key = \"x\"")
        ));
        assert_eq!(m.actions[0].key, Some('x'));
        assert_eq!(m.actions[1].key, None);
        assert_eq!(w.len(), 1);
    }

    #[test]
    fn ask_false_does_not_reach_danger_or_delete() {
        let asks = |rest: &str| ok(&action(rest)).0.actions[0].asks();
        for show in ["quiet", "screen"] {
            assert!(asks(&format!("show = \"{show}\"")));
            assert!(!asks(&format!("show = \"{show}\"\nask = false")));
        }
        assert!(!asks("show = \"view\""));
        assert!(asks("show = \"view\"\nask = true"));
        for show in ["view", "quiet", "screen"] {
            assert!(asks(&format!(
                "show = \"{show}\"\nask = false\ndanger = true"
            )));
            assert!(asks(&format!(
                "show = \"{show}\"\nask = false\nkey = \"d\""
            )));
        }
    }

    #[test]
    fn a_delete_that_lost_its_key_to_another_still_asks() {
        let second = action("key = \"d\"\nshow = \"quiet\"\nask = false");
        let (m, _) = ok(&format!("{}{second}", action("key = \"d\"")));
        assert_eq!(m.actions[1].key, None);
        assert!(m.actions[1].asks());
    }

    #[test]
    fn doubtful_action_values_lean_to_asking() {
        // no `show`, or one that is not known: the screen is handed over, asked
        for rest in ["", "show = \"loud\"", "show = 1"] {
            let (m, w) = ok(&action(rest));
            assert_eq!(m.actions[0].show, Show::Screen, "{rest}");
            assert!(m.actions[0].asks());
            assert_eq!(w.len(), usize::from(!rest.is_empty()), "{w:?}");
        }
        let (m, w) = ok(&action("show = \"view\"\ndanger = \"yes\""));
        assert!(m.actions[0].danger && w.len() == 1);
        let (m, w) = ok(&action("show = \"quiet\"\nask = 0"));
        assert!(m.actions[0].asks() && w.len() == 1);
    }

    #[test]
    fn a_broken_action_is_dropped_alone() {
        for bad in [
            "run = [\"x\"]",
            "title = \"t\"",
            "title = \"t\"\nrun = []",
            "title = \"t\"\nrun = [\"{id}\"]",
            "title = \"t\"\nrun = [\"x\", \"{nope}\"]",
            "title = \"t\"\nrun = \"x\"",
        ] {
            let (m, w) = ok(&format!("[[actions]]\n{bad}\n{}", action("key = \"x\"")));
            assert_eq!((m.actions.len(), w.len()), (1, 1), "{bad}: {w:?}");
        }
        let (m, w) = ok("actions = 3");
        assert_eq!((m.actions.len(), w.len()), (0, 1));
    }

    #[test]
    fn timeout_ms_of_an_action_is_for_a_quiet_one_and_within_an_hour() {
        let act = |show: &str, ms: &str| {
            let toml = format!(
                "api = 1\ntitle = \"p\"\nlist = [\"x\"]\n[[actions]]\ntitle = \"a\"\n\
                 run = [\"x\"]\nshow = \"{show}\"\ntimeout_ms = {ms}\n"
            );
            let (m, warnings) = parse(&toml).unwrap();
            (m.actions[0].timeout.map(|t| t.as_millis()), warnings.len())
        };
        assert_eq!(act("quiet", "1"), (Some(1), 0));
        assert_eq!(act("quiet", "3600000"), (Some(3_600_000), 0));
        assert_eq!(act("quiet", "3600001"), (None, 1));
        assert_eq!(act("quiet", "0"), (None, 1));
        assert_eq!(act("quiet", "\"5\""), (None, 1));
        assert_eq!(act("view", "5"), (None, 1));
        assert_eq!(act("screen", "5"), (None, 1));
    }

    #[test]
    fn a_row_that_would_choose_what_runs_drops_the_action_or_the_plugin() {
        let toml = "api = 1\ntitle = \"p\"\nlist = [\"x\"]\n\
            [[actions]]\ntitle = \"a\"\nrun = [\"sh\", \"{path}\"]\n\
            [[actions]]\ntitle = \"b\"\nrun = [\"x\", \"{id}\"]\n";
        let (m, warnings) = parse(toml).unwrap();
        assert_eq!(m.actions.len(), 1);
        assert_eq!(m.actions[0].title, "b");
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].contains("sh"), "{warnings:?}");
        let toml = "api = 1\ntitle = \"p\"\nlist = [\"sh\", \"{dir}/build.sh\"]\n";
        let why = parse(toml).unwrap_err();
        assert!(why.starts_with("list: "), "{why}");
    }

    #[test]
    fn places_is_off_unless_it_says_true() {
        assert!(!clean("").places);
        assert!(clean("places = true").places);
        assert!(!clean("places = false").places);
        let (m, w) = ok("places = \"yes\"");
        assert!(!m.places && w.len() == 1, "{w:?}");
    }

    #[test]
    fn at_without_places_drops_the_action_or_the_plugin() {
        let with = |places: &str, rest: &str| {
            parse(&format!(
                "api = 1\ntitle = \"p\"\n{places}\nlist = [\"x\"]\n{rest}"
            ))
        };
        let act = "[[actions]]\ntitle = \"a\"\nrun = [\"x\", \"s3://{at}\"]\n";
        let (m, w) = with("", act).unwrap();
        assert!(m.actions.is_empty());
        assert!(w.len() == 1 && w[0].contains("places"), "{w:?}");
        let (m, w) = with("places = true", act).unwrap();
        assert!(m.actions.len() == 1 && w.is_empty(), "{w:?}");
        let list = "api = 1\ntitle = \"p\"\nlist = [\"x\", \"{at}\"]\n";
        assert!(parse(list).unwrap_err().contains("places"));
        assert!(parse(&format!("{list}places = true")).is_ok());
    }

    #[test]
    fn files_stand_once_in_a_run_and_never_in_the_list() {
        for bad in ["\"x\", \"{files}\"", "\"x\", \"a{files}\""] {
            let toml = format!("api = 1\ntitle = \"p\"\nlist = [{bad}]\n");
            assert!(parse(&toml).is_err(), "{bad}");
        }
        for bad in [
            "\"x\", \"x{files}\"",
            "\"x\", \"{files}{dir}\"",
            "\"x\", \"{files}\", \"{files}\"",
            "\"{files}\"",
            "\"sh\", \"{files}\"",
        ] {
            let (m, w) = ok(&format!("[[actions]]\ntitle = \"a\"\nrun = [{bad}]\n"));
            assert!(m.actions.is_empty() && w.len() == 1, "{bad}: {w:?}");
        }
        let m = clean("[[actions]]\ntitle = \"a\"\nrun = [\"x\", \"--\", \"{files}\"]\n");
        assert!(m.actions[0].uses_files());
        assert!(!m.actions[0].needs_row());
    }

    #[test]
    fn only_id_and_path_need_a_row() {
        let needs = |w: &str| {
            let toml = format!("places = true\n[[actions]]\ntitle = \"a\"\nrun = [\"x\", {w}]\n");
            clean(&toml).actions[0].needs_row()
        };
        assert!(needs("\"{id}\"") && needs("\"--p={path}\""));
        assert!(!needs("\"{at}\"") && !needs("\"{dir}\"") && !needs("\"plain\""));
    }
}
