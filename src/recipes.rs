//! Deploy recipes (HDIR-571, docs/recipes.md): what `recipes.toml` says. Only
//! reading; a recipe with anything unknown or wrong in it is not run at all,
//! and says why. The others in the file are not touched by that.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use toml_edit::{Document, Item, TableLike};

use crate::services::{Op, Scope};

/// The file in the config folder.
pub const FILE: &str = "recipes.toml";

/// A value a recipe can name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Var {
    /// The name of the file that the `copy` before it found.
    File,
    /// When the run began.
    Date,
    /// What was asked for.
    Ask(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Part {
    Text(String),
    Var(Var),
}

/// A text with `{name}` in it: for what no shell reads. In a command the
/// values are environment variables ([`Var::env`]).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Template(pub Vec<Part>);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Confirm {
    Always,
    /// Only on a server with `prod = true`.
    Prod,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ask {
    pub name: String,
    /// What stands before the field.
    pub label: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    Local,
    Remote,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Check {
    Url(Template),
    Port(u16),
    Command(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Log {
    Unit { unit: Template, scope: Scope },
    Path(Template),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    Copy {
        from: Template,
        to: Template,
        many: bool,
    },
    /// The content of a folder, made the same on the server.
    Sync {
        from: Template,
        to: Template,
        /// What is only on the server is deleted there.
        delete: bool,
    },
    Run {
        command: String,
        place: Place,
        timeout: Duration,
        /// Names out of hdir's own environment ([`crate::recipe_secret`]).
        secret: Vec<String>,
    },
    Service {
        unit: Template,
        op: Op,
        scope: Scope,
    },
    /// A container by its name.
    Docker {
        name: Template,
        op: crate::docker::Op,
    },
    Check {
        check: Check,
        timeout: Duration,
        every: Duration,
    },
    /// What the person is asked before the next step.
    Confirm(Template),
    Log(Log),
}

impl Step {
    /// Whether it is a command on this computer.
    pub fn is_local(&self) -> bool {
        matches!(
            self,
            Step::Run {
                place: Place::Local,
                ..
            }
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recipe {
    pub server: String,
    /// Where `copy` looks and a local `run` starts.
    pub base: PathBuf,
    /// From the file of that folder ([`parse_folder`]): maybe somebody
    /// else's. Nothing from outside of the folder is sent, and no server that
    /// the person does not know is connected.
    pub of_folder: bool,
    pub confirm: Confirm,
    pub ask: Vec<Ask>,
    pub steps: Vec<Step>,
}

/// Why a recipe is not run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    /// Line of the file, from 1; 0: not known.
    pub line: usize,
    pub why: String,
}

/// One `[[recipes]]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// As written, empty when there is none.
    pub name: String,
    pub line: usize,
    pub recipe: Result<Recipe, Problem>,
}

impl Var {
    /// The environment variable that has it in a command.
    pub fn env(&self) -> String {
        match self {
            Var::File => "HDIR_FILE".into(),
            Var::Date => "HDIR_DATE".into(),
            Var::Ask(name) => format!("HDIR_{}", name.to_ascii_uppercase()),
        }
    }
}

/// What `text` has; `folder` is where the file is (the `base` of a recipe
/// that names none), `home` what `~` stands for.
pub fn parse(text: &str, folder: &Path, home: Option<&Path>) -> Result<Vec<Entry>, Problem> {
    entries(text, folder, Some(home))
}

/// What the file of a folder has (docs/recipes.md §7): it works in that
/// folder and is always asked about, whatever it says.
pub fn parse_folder(text: &str, folder: &Path) -> Result<Vec<Entry>, Problem> {
    entries(text, folder, None)
}

/// `home`: what `~` stands for, if known; `None`: the file of a folder.
fn entries(text: &str, folder: &Path, home: Option<Option<&Path>>) -> Result<Vec<Entry>, Problem> {
    // (a file written on Windows: `\r` would be a letter of a command)
    let text = &*text.replace("\r\n", "\n");
    let read = Reading {
        text,
        folder,
        home: home.flatten(),
        own: home.is_none(),
    };
    let doc = Document::parse(text).map_err(|e| Problem {
        line: e.span().map_or(0, |s| read.line(s.start)),
        why: crate::tr!(
            "TOML 문법 오류: {}",
            "TOML error: {}",
            first_line(e.message())
        ),
    })?;
    if let Some((key, _)) = doc.iter().find(|(k, _)| *k != "recipes") {
        return Err(read.no(doc.as_table(), key, unknown(key)));
    }
    let Some(item) = doc.get("recipes") else {
        return Ok(Vec::new());
    };
    let Some(all) = tables(item) else {
        let why = crate::tr!("[[recipes]]로 적어야 함", "must be written as [[recipes]]");
        return Err(read.no(doc.as_table(), "recipes", why));
    };
    let mut out: Vec<Entry> = all.into_iter().map(|t| read.entry(t)).collect();
    for i in 0..out.len() {
        let name = out[i].name.clone();
        if out[i].recipe.is_ok() && (out.iter().enumerate()).any(|(j, e)| j != i && e.name == name)
        {
            let shown = crate::compare_view::sanitize(&name);
            out[i].recipe = Err(Problem {
                line: out[i].line,
                why: crate::tr!(
                    "이름이 같은 레시피가 또 있음: {shown}",
                    "another recipe has the same name: {shown}"
                ),
            });
        }
    }
    Ok(out)
}

fn first_line(s: &str) -> &str {
    s.lines().next().unwrap_or("")
}

fn unknown(key: &str) -> String {
    let key = crate::compare_view::sanitize(key);
    crate::tr!("모르는 키: {key}", "unknown key: {key}")
}

/// A key's value that is not what it has to be.
fn wrong(key: &str, must: &str) -> String {
    crate::tr!("{key}: {must}", "{key}: {must}")
}

/// A table of the file and where it starts.
type Table<'a> = (&'a dyn TableLike, usize);

/// `[[x]]`, or `x = [{…}, …]`.
fn tables(item: &Item) -> Option<Vec<Table<'_>>> {
    let start = |s: Option<std::ops::Range<usize>>| s.map_or(0, |s| s.start);
    match item {
        Item::ArrayOfTables(a) => Some(
            a.iter()
                .map(|t| (t as &dyn TableLike, start(t.span())))
                .collect(),
        ),
        Item::Value(toml_edit::Value::Array(a)) => a
            .iter()
            .map(|v| {
                let t = v.as_inline_table()?;
                Some((t as &dyn TableLike, start(v.span())))
            })
            .collect(),
        _ => None,
    }
}

/// `90s`, `5m`, `1h`: from a second to a day.
fn duration(text: &str) -> Option<Duration> {
    let (digits, each) = match text.as_bytes().last()? {
        b's' => (&text[..text.len() - 1], 1),
        b'm' => (&text[..text.len() - 1], 60),
        b'h' => (&text[..text.len() - 1], 3600),
        _ => return None,
    };
    if !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let secs = digits.parse::<u64>().ok()?.checked_mul(each)?;
    (1..=86_400)
        .contains(&secs)
        .then(|| Duration::from_secs(secs))
}

/// `d` as a recipe writes it.
pub fn time_text(d: Duration) -> String {
    match d.as_secs() {
        0 => format!("{}ms", d.as_millis()),
        s if s % 3600 == 0 => format!("{}h", s / 3600),
        s if s % 60 == 0 => format!("{}m", s / 60),
        s => format!("{s}s"),
    }
}

/// A name that `ask` may use.
fn is_name(s: &str) -> bool {
    s.starts_with(|c: char| c.is_ascii_lowercase())
        && (s.bytes()).all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// The whole name of the service that a recipe calls `name`: `nginx` is
/// `nginx.service`, as for `systemctl`. (Another kind of unit stays what it
/// is, and is not taken.)
pub fn unit_name(name: &str) -> String {
    const OTHERS: [&str; 10] = [
        ".socket",
        ".device",
        ".mount",
        ".automount",
        ".swap",
        ".target",
        ".path",
        ".timer",
        ".slice",
        ".scope",
    ];
    if name.ends_with(".service") || OTHERS.iter().any(|o| name.ends_with(o)) {
        name.into()
    } else {
        format!("{name}.service")
    }
}

/// The actions of a `docker` step: a recipe never removes a container.
pub const DOCKER_OPS: [(&str, crate::docker::Op); 3] = [
    ("start", crate::docker::Op::Start),
    ("stop", crate::docker::Op::Stop),
    ("restart", crate::docker::Op::Restart),
];

/// Whether docker could have a container of this name.
pub fn is_container(name: &str) -> bool {
    name.starts_with(|c: char| c.is_ascii_alphanumeric())
        && (name.bytes()).all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
}

/// Letters that the question of a `confirm` step may have: more would not be
/// read, or not fit.
const MAX_QUESTION: usize = 300;

/// The next `{name}` of `text`: what is before it, the name, what follows.
fn braces(text: &str) -> Option<(&str, &str, &str)> {
    let mut from = 0;
    while let Some(open) = text[from..].find('{').map(|i| from + i) {
        if let Some(len) = text[open + 1..].find('}') {
            let name = &text[open + 1..open + 1 + len];
            if is_name(name) {
                return Some((&text[..open], name, &text[open + len + 2..]));
            }
        }
        from = open + 1;
    }
    None
}

/// The names that have a value at a step.
struct Known<'a> {
    ask: &'a [Ask],
    /// A `copy` before it found one file.
    file: bool,
}

impl Known<'_> {
    fn var(&self, name: &str) -> Result<Var, String> {
        let asked = || self.ask.iter().any(|a| a.name == name);
        match name {
            "file" if self.file => Ok(Var::File),
            "file" => Err(no_file("{file}")),
            "date" => Ok(Var::Date),
            _ if asked() => Ok(Var::Ask(name.into())),
            _ => Err(crate::tr!(
                "값이 없는 이름: {{{name}}} (file, date, ask에 적은 이름만)",
                "nothing sets {{{name}}} (only file, date and the names of ask)"
            )),
        }
    }

    fn template(&self, text: &str) -> Result<Template, String> {
        let mut parts = Vec::new();
        let mut rest = text;
        while let Some((before, name, after)) = braces(rest) {
            if !before.is_empty() {
                parts.push(Part::Text(before.into()));
            }
            parts.push(Part::Var(self.var(name)?));
            rest = after;
        }
        if !rest.is_empty() {
            parts.push(Part::Text(rest.into()));
        }
        Ok(Template(parts))
    }

    /// `text` goes to a shell as it is: a value written into it would be read
    /// as a part of the command, and a variable that is not there as nothing.
    fn command(&self, text: &str) -> Result<(), String> {
        let mut rest = text;
        while let Some((before, name, after)) = braces(rest) {
            // (`${name}` is the shell's own)
            if !before.ends_with('$')
                && let Some(var) = match name {
                    "file" => Some(Var::File),
                    _ => self.var(name).ok(),
                }
            {
                let env = var.env();
                return Err(crate::tr!(
                    "명령 안에서는 {{{name}}} 대신 \"${env}\"로 써야 함",
                    "in a command write \"${env}\" for {{{name}}}"
                ));
            }
            rest = after;
        }
        let word = |c: char| c.is_ascii_alphanumeric() || c == '_';
        for (at, _) in text.match_indices("HDIR_") {
            if text[..at].ends_with(word) {
                continue;
            }
            let tail = &text[at + 5..];
            let name = &tail[..tail.find(|c| !word(c)).unwrap_or(tail.len())];
            match name {
                "DATE" => {}
                "FILE" if self.file => {}
                "FILE" => return Err(no_file("HDIR_FILE")),
                _ if self.ask.iter().any(|a| a.name.to_ascii_uppercase() == name) => {}
                _ => {
                    return Err(crate::tr!(
                        "값이 없는 변수: HDIR_{name} (HDIR_FILE, HDIR_DATE, ask에 적은 이름만)",
                        "nothing sets HDIR_{name} (only HDIR_FILE, HDIR_DATE and the names of ask)"
                    ));
                }
            }
        }
        self.small_letters(text)
    }

    /// `$hdir_version`: nothing in `sh`, and a slip in it is not seen above.
    /// PowerShell takes both for the same, but the recipe may move. One that
    /// the command sets itself is written without the `$` somewhere.
    fn small_letters(&self, text: &str) -> Result<(), String> {
        let word = |c: char| c.is_ascii_alphanumeric() || c == '_';
        let small = text.to_ascii_lowercase();
        let mut used = Vec::new();
        let mut set = HashSet::new();
        for (at, _) in small.match_indices("hdir_") {
            let tail = &text[at..];
            let name = &tail[..tail.find(|c| !word(c)).unwrap_or(tail.len())];
            if name.starts_with("HDIR_") || small[..at].ends_with(word) {
                continue;
            }
            match ["$", "${", "$env:", "${env:"]
                .iter()
                .any(|s| small[..at].ends_with(s))
            {
                true => used.push(name),
                false => {
                    set.insert(name);
                }
            }
        }
        match used.iter().find(|name| !set.contains(*name)) {
            Some(name) => Err(crate::tr!(
                "값이 없는 변수: {name} (hdir가 주는 것은 {}처럼 대문자)",
                "nothing sets {name} (those of hdir are in capitals: {})",
                name.to_ascii_uppercase()
            )),
            None => Ok(()),
        }
    }
}

fn no_file(name: &str) -> String {
    crate::tr!(
        "{name}은 파일 하나를 올리는 copy 단계 뒤에서만 쓸 수 있음",
        "{name} is there only after a copy step that sends one file"
    )
}

/// Of a path that a server or this computer is asked about.
fn has_parent(path: &str) -> bool {
    path.split(['/', '\\']).any(|p| p == "..")
}

struct Reading<'a> {
    text: &'a str,
    folder: &'a Path,
    home: Option<&'a Path>,
    /// The file is of the folder that it is in (docs/recipes.md §7).
    own: bool,
}

/// The value of `T`, or the line and the reason.
type Read<T> = Result<T, Problem>;

impl Reading<'_> {
    fn line(&self, at: usize) -> usize {
        let before = self.text.get(..at).unwrap_or("");
        before.matches('\n').count() + 1
    }

    /// `why`, at the line of `key` in `t`.
    fn no(&self, t: &dyn TableLike, key: &str, why: String) -> Problem {
        let span = t.get_key_value(key).and_then(|(k, _)| k.span());
        Problem {
            line: span.map_or(0, |s| self.line(s.start)),
            why,
        }
    }

    fn missing(&self, t: &Table, key: &str) -> Problem {
        Problem {
            line: self.line(t.1),
            why: crate::tr!("{key}이(가) 없음", "{key} is missing"),
        }
    }

    fn only(&self, t: &dyn TableLike, keys: &[&str]) -> Read<()> {
        match t.iter().find(|(k, _)| !keys.contains(k)) {
            Some((k, _)) => Err(self.no(t, k, unknown(k))),
            None => Ok(()),
        }
    }

    /// The text of `key`; not empty, and with nothing in it that ends a
    /// string elsewhere.
    fn text<'t>(&self, t: &'t dyn TableLike, key: &str) -> Read<Option<&'t str>> {
        let Some(item) = t.get(key) else {
            return Ok(None);
        };
        match item.as_str() {
            Some(s) if !s.trim().is_empty() && !s.contains('\0') => Ok(Some(s)),
            Some(_) => {
                let why = wrong(
                    key,
                    crate::i18n::t(
                        "비어 있거나 쓸 수 없는 글자가 있음",
                        "empty, or has a character that cannot be used",
                    ),
                );
                Err(self.no(t, key, why))
            }
            None => {
                let why = wrong(
                    key,
                    crate::i18n::t("따옴표로 감싼 글이어야 함", "must be a text in quotes"),
                );
                Err(self.no(t, key, why))
            }
        }
    }

    fn needed<'t>(&self, t: &Table<'t>, key: &str) -> Read<&'t str> {
        self.text(t.0, key)?.ok_or_else(|| self.missing(t, key))
    }

    fn time(&self, t: &dyn TableLike, key: &str) -> Read<Option<Duration>> {
        let must = crate::i18n::t(
            "\"30s\", \"5m\", \"1h\"처럼 적어야 함 (1초~24시간)",
            "write it like \"30s\", \"5m\" or \"1h\" (a second to 24 hours)",
        );
        if t.get(key).is_none() {
            return Ok(None);
        }
        let of = t.get(key).and_then(Item::as_str).and_then(duration);
        of.map(Some)
            .ok_or_else(|| self.no(t, key, wrong(key, must)))
    }

    /// One of `words`, which stand for `T`.
    fn word<T: Copy>(&self, t: &dyn TableLike, key: &str, words: &[(&str, T)]) -> Read<Option<T>> {
        let Some(got) = self.text(t, key)? else {
            return Ok(None);
        };
        if let Some((_, v)) = words.iter().find(|(w, _)| *w == got) {
            return Ok(Some(*v));
        }
        let may = words
            .iter()
            .map(|(w, _)| format!("\"{w}\""))
            .collect::<Vec<_>>()
            .join(", ");
        let got = crate::compare_view::sanitize(got);
        let why = crate::tr!(
            "{key}: \"{got}\"은(는) 없음 ({may})",
            "{key}: no \"{got}\" ({may})"
        );
        Err(self.no(t, key, why))
    }

    fn scope(&self, t: &dyn TableLike) -> Read<Scope> {
        let words = [("system", Scope::System), ("user", Scope::User)];
        Ok(self.word(t, "scope", &words)?.unwrap_or(Scope::System))
    }

    fn entry(&self, t: Table) -> Entry {
        let name = t.0.get("name").and_then(Item::as_str).unwrap_or("");
        Entry {
            name: name.to_string(),
            line: self.line(t.1),
            recipe: self.recipe(&t),
        }
    }

    fn recipe(&self, t: &Table) -> Read<Recipe> {
        let keys = ["name", "server", "base", "confirm", "ask", "steps"];
        self.only(t.0, &keys)?;
        self.needed(t, "name")?;
        let server = self.needed(t, "server")?;
        if server.starts_with('-') || server.chars().any(|c| c.is_control() || c == ' ') {
            let must = crate::i18n::t("서버 이름이 아님", "not the name of a server");
            return Err(self.no(t.0, "server", wrong("server", must)));
        }
        let base = self.base(t.0)?;
        if t.0.get("confirm").and_then(Item::as_str) == Some("never") {
            let why = crate::i18n::t(
                "confirm: \"never\"는 없음. prod = true인 서버에서는 항상 묻기 때문에, 그 밖에서 묻지 않으려면 \"prod\"로 적음",
                "confirm: there is no \"never\". A server with prod = true always asks; write \"prod\" to be asked only there",
            );
            return Err(self.no(t.0, "confirm", why.into()));
        }
        let words = [("always", Confirm::Always), ("prod", Confirm::Prod)];
        let confirm = self.word(t.0, "confirm", &words)?;
        // (nor does somebody else's file say that nobody is asked)
        let confirm = confirm.filter(|_| !self.own).unwrap_or(Confirm::Always);
        let ask = self.ask(t.0)?;
        let steps = match t.0.get("steps").map(tables) {
            None => return Err(self.missing(t, "steps")),
            Some(None) => {
                let must = crate::i18n::t(
                    "[[recipes.steps]]로 적어야 함",
                    "must be written as [[recipes.steps]]",
                );
                return Err(self.no(t.0, "steps", wrong("steps", must)));
            }
            Some(Some(s)) if s.is_empty() => return Err(self.missing(t, "steps")),
            Some(Some(s)) => s,
        };
        let mut known = Known {
            ask: &ask,
            file: false,
        };
        let mut out = Vec::new();
        for (i, s) in steps.iter().enumerate() {
            let step = self.step(s, &known)?;
            if matches!(step, Step::Log(_)) && i + 1 < steps.len() {
                return Err(Problem {
                    line: self.line(s.1),
                    why: crate::tr!("log는 마지막 단계여야 함", "log must be the last step"),
                });
            }
            if let Step::Copy { many, .. } = step {
                known.file = !many;
            }
            out.push(step);
        }
        Ok(Recipe {
            server: server.into(),
            base,
            of_folder: self.own,
            confirm,
            ask,
            steps: out,
        })
    }

    fn base(&self, t: &dyn TableLike) -> Read<PathBuf> {
        let Some(base) = self.text(t, "base")? else {
            return Ok(self.folder.to_path_buf());
        };
        if self.own {
            let must = crate::i18n::t(
                "폴더의 레시피에는 적을 수 없음 (늘 그 폴더)",
                "not in the recipes of a folder (it is always that folder)",
            );
            return Err(self.no(t, "base", wrong("base", must)));
        }
        let below_home = match base {
            "~" => Some(""),
            _ => base.strip_prefix("~/"),
        };
        let path = match (below_home, self.home) {
            (Some(""), Some(home)) => Some(home.to_path_buf()),
            (Some(rest), Some(home)) => Some(home.join(rest)),
            (Some(_), None) => None,
            (None, _) => Some(PathBuf::from(base)),
        };
        path.filter(|p| p.is_absolute()).ok_or_else(|| {
            let must = crate::i18n::t(
                "절대 경로나 ~/로 시작해야 함",
                "must be an absolute path or start with ~/",
            );
            self.no(t, "base", wrong("base", must))
        })
    }

    fn ask(&self, t: &dyn TableLike) -> Read<Vec<Ask>> {
        let Some(item) = t.get("ask") else {
            return Ok(Vec::new());
        };
        let Some(ask) = item.as_table_like() else {
            let must = crate::i18n::t(
                "{ version = \"버전\" }처럼 적어야 함",
                "write it like { version = \"Version\" }",
            );
            return Err(self.no(t, "ask", wrong("ask", must)));
        };
        let mut out = Vec::new();
        for (name, _) in ask.iter() {
            if !is_name(name) || ["file", "date"].contains(&name) {
                let shown = crate::compare_view::sanitize(name);
                let why = crate::tr!(
                    "ask: \"{shown}\"은(는) 이름으로 쓸 수 없음 (영어 소문자, 숫자, _만. file과 date는 안 됨)",
                    "ask: \"{shown}\" cannot be a name (lower case letters, digits and _ only; not file or date)"
                );
                return Err(self.no(ask, name, why));
            }
            let label = self.text(ask, name)?.unwrap_or(name);
            out.push(Ask {
                name: name.into(),
                label: label.into(),
            });
        }
        Ok(out)
    }

    fn secret(&self, t: &dyn TableLike) -> Read<Vec<String>> {
        let Some(item) = t.get("secret") else {
            return Ok(Vec::new());
        };
        let list = item.as_array().and_then(|a| {
            let names = a.iter().map(|v| v.as_str().map(str::to_string));
            names.collect::<Option<Vec<String>>>()
        });
        let Some(names) = list.filter(|l| !l.is_empty()) else {
            let must = crate::i18n::t(
                "[\"DEPLOY_TOKEN\"]처럼 이름의 목록으로 적어야 함",
                "write a list of names like [\"DEPLOY_TOKEN\"]",
            );
            return Err(self.no(t, "secret", wrong("secret", must)));
        };
        for (i, name) in names.iter().enumerate() {
            let shown = crate::compare_view::sanitize(name);
            if !crate::recipe_secret::may_be_named(name) {
                let why = crate::tr!(
                    "secret: \"{shown}\"은(는) 쓸 수 없는 이름 (영어 대문자, 숫자, _만. HDIR_로 시작하는 것과 PATH처럼 셸이 쓰는 것은 안 됨)",
                    "secret: \"{shown}\" cannot be used (capital letters, digits and _ only; not HDIR_… nor what a shell uses, like PATH)"
                );
                return Err(self.no(t, "secret", why));
            }
            if names[..i].contains(name) {
                let why = crate::tr!(
                    "secret: {shown}이(가) 두 번 있음",
                    "secret: {shown} is there twice"
                );
                return Err(self.no(t, "secret", why));
            }
        }
        Ok(names)
    }

    fn step(&self, t: &Table, known: &Known) -> Read<Step> {
        const KINDS: [(&str, &[&str]); 8] = [
            ("copy", &["to", "many"]),
            ("sync", &["to", "delete"]),
            ("run", &["where", "timeout", "secret"]),
            ("service", &["action", "scope"]),
            ("docker", &["action"]),
            ("check", &["timeout", "every"]),
            ("confirm", &[]),
            ("log", &[]),
        ];
        let all = KINDS.map(|(k, _)| k).join(", ");
        let here: Vec<_> = (KINDS.iter())
            .filter(|(k, _)| t.0.get(k).is_some())
            .collect();
        let [(kind, more)] = here[..] else {
            // (a kind that is not known is better named than called missing)
            let of_some = |k: &str| KINDS.iter().any(|(_, m)| m.contains(&k));
            let odd = (t.0.iter()).find(|(k, _)| here.is_empty() && !of_some(k));
            let why = match odd {
                Some((k, _)) => {
                    let k = crate::compare_view::sanitize(k);
                    crate::tr!(
                        "모르는 단계: {k} ({all} 가운데 하나)",
                        "unknown step: {k} (one of {all})"
                    )
                }
                None => crate::tr!(
                    "한 단계에는 하나만 있어야 함: {all}",
                    "a step has one of these: {all}"
                ),
            };
            return Err(Problem {
                line: self.line(t.1),
                why,
            });
        };
        let keys: Vec<&str> = [*kind].into_iter().chain(more.iter().copied()).collect();
        self.only(t.0, &keys)?;
        match *kind {
            "copy" => self.copy(t, known),
            "sync" => self.sync(t, known),
            "run" => {
                let command = self.command(t.0, "run", known)?;
                let words = [("local", Place::Local), ("remote", Place::Remote)];
                let place = self.word(t.0, "where", &words)?;
                Ok(Step::Run {
                    command,
                    place: place.ok_or_else(|| self.missing(t, "where"))?,
                    timeout: self.timeout(t)?,
                    secret: self.secret(t.0)?,
                })
            }
            "service" => {
                let unit = self.unit(t.0, "service", known)?;
                let words = [Op::Start, Op::Stop, Op::Restart].map(|o| (o.word(), o));
                let op = self.word(t.0, "action", &words)?;
                Ok(Step::Service {
                    unit,
                    op: op.ok_or_else(|| self.missing(t, "action"))?,
                    scope: self.scope(t.0)?,
                })
            }
            "docker" => {
                let name = self.container(t.0, "docker", known)?;
                let op = self.word(t.0, "action", &DOCKER_OPS)?;
                Ok(Step::Docker {
                    name,
                    op: op.ok_or_else(|| self.missing(t, "action"))?,
                })
            }
            "check" => self.check(t, known),
            "confirm" => {
                let text = self.template(t.0, "confirm", known)?;
                let long = t.0.get("confirm").and_then(Item::as_str);
                if long.is_some_and(|s| s.chars().count() > MAX_QUESTION) {
                    let must = crate::tr!(
                        "너무 긺 ({MAX_QUESTION}자까지)",
                        "too long ({MAX_QUESTION} characters at most)"
                    );
                    return Err(self.no(t.0, "confirm", wrong("confirm", &must)));
                }
                Ok(Step::Confirm(text))
            }
            _ => {
                let log = self.inner(t.0, "log", &["unit", "scope", "path"])?;
                let both = (log.get("unit").is_some(), log.get("path").is_some());
                Ok(Step::Log(match both {
                    (true, false) => Log::Unit {
                        unit: self.unit(log, "unit", known)?,
                        scope: self.scope(log)?,
                    },
                    (false, true) if log.get("scope").is_none() => {
                        Log::Path(self.server_path(log, "path", known)?)
                    }
                    _ => {
                        let must = crate::i18n::t(
                            "unit이나 path 가운데 하나만 (scope는 unit에만)",
                            "either unit or path (scope only with unit)",
                        );
                        return Err(self.no(t.0, "log", wrong("log", must)));
                    }
                }))
            }
        }
    }

    fn timeout(&self, t: &Table) -> Read<Duration> {
        let time = self.time(t.0, "timeout")?;
        time.ok_or_else(|| self.missing(t, "timeout"))
    }

    /// The table that is the value of `key`, with `keys` at most.
    fn inner<'t>(&self, t: &'t dyn TableLike, key: &str, keys: &[&str]) -> Read<&'t dyn TableLike> {
        let Some(inner) = t.get(key).and_then(Item::as_table_like) else {
            let must = crate::tr!(
                "{{ {} = … }}처럼 적어야 함",
                "write it like {{ {} = … }}",
                keys[0]
            );
            return Err(self.no(t, key, wrong(key, &must)));
        };
        self.only(inner, keys)?;
        Ok(inner)
    }

    fn command(&self, t: &dyn TableLike, key: &str, known: &Known) -> Read<String> {
        let command = self.text(t, key)?.unwrap_or_default();
        known.command(command).map_err(|why| self.no(t, key, why))?;
        Ok(command.into())
    }

    fn template(&self, t: &dyn TableLike, key: &str, known: &Known) -> Read<Template> {
        let text = self.text(t, key)?.unwrap_or_default();
        if text.chars().any(char::is_control) {
            let must = crate::i18n::t("제어 문자는 쓸 수 없음", "has a control character");
            return Err(self.no(t, key, wrong(key, must)));
        }
        known.template(text).map_err(|why| self.no(t, key, why))
    }

    fn unit(&self, t: &dyn TableLike, key: &str, known: &Known) -> Read<Template> {
        let unit = self.template(t, key, known)?;
        // (with a value in it, it is looked at when that is known)
        if let [Part::Text(name)] = &unit.0[..]
            && !crate::services::valid_unit(&unit_name(name))
        {
            let name = crate::compare_view::sanitize(name);
            let why = crate::tr!(
                "서비스 이름이 아님: {name}",
                "not the name of a service: {name}"
            );
            return Err(self.no(t, key, why));
        }
        Ok(unit)
    }

    fn container(&self, t: &dyn TableLike, key: &str, known: &Known) -> Read<Template> {
        let name = self.template(t, key, known)?;
        // (with a value in it, it is looked at when that is known)
        if let [Part::Text(text)] = &name.0[..]
            && !is_container(text)
        {
            let text = crate::compare_view::sanitize(text);
            let why = crate::tr!(
                "컨테이너 이름이 아님: {text}",
                "not the name of a container: {text}"
            );
            return Err(self.no(t, key, why));
        }
        Ok(name)
    }

    /// An absolute path on the server.
    fn server_path(&self, t: &dyn TableLike, key: &str, known: &Known) -> Read<Template> {
        let path = self.template(t, key, known)?;
        let text = t.get(key).and_then(Item::as_str).unwrap_or_default();
        if !text.starts_with('/') || has_parent(text) {
            let must = crate::i18n::t(
                "서버의 절대 경로여야 함 (/로 시작, .. 없이)",
                "must be an absolute path on the server (from /, without ..)",
            );
            return Err(self.no(t, key, wrong(key, must)));
        }
        Ok(path)
    }

    /// A path below `base` and the `to` on the server.
    fn both_paths(&self, t: &Table, key: &str, known: &Known) -> Read<(Template, Template)> {
        let from = self.template(t.0, key, known)?;
        let text = t.0.get(key).and_then(Item::as_str).unwrap_or_default();
        let drive = matches!(text.as_bytes(), [d, b':', ..] if d.is_ascii_alphabetic());
        if text.starts_with(['/', '\\', '~']) || drive || has_parent(text) {
            let must = crate::i18n::t(
                "base 아래의 이름이어야 함 (/나 ~로 시작하지 않고, .. 없이)",
                "must be a name below base (not from / or ~, without ..)",
            );
            return Err(self.no(t.0, key, wrong(key, must)));
        }
        if t.0.get("to").is_none() {
            return Err(self.missing(t, "to"));
        }
        let to = self.server_path(t.0, "to", known)?;
        Ok((from, to))
    }

    fn yes_no(&self, t: &Table, key: &str) -> Read<bool> {
        match t.0.get(key) {
            None => Ok(false),
            Some(v) => v.as_bool().ok_or_else(|| {
                let must = crate::i18n::t("true나 false여야 함", "must be true or false");
                self.no(t.0, key, wrong(key, must))
            }),
        }
    }

    fn copy(&self, t: &Table, known: &Known) -> Read<Step> {
        let (from, to) = self.both_paths(t, "copy", known)?;
        let many = self.yes_no(t, "many")?;
        Ok(Step::Copy { from, to, many })
    }

    fn sync(&self, t: &Table, known: &Known) -> Read<Step> {
        let (from, to) = self.both_paths(t, "sync", known)?;
        let text = t.0.get("sync").and_then(Item::as_str).unwrap_or_default();
        let named = text.split('/').any(|n| !n.is_empty() && n != ".");
        if !named || text.contains(['*', '?']) {
            let must = crate::i18n::t(
                "base 아래의 폴더 하나의 이름이어야 함 (*와 ? 없이)",
                "must be the name of one folder below base (no * or ?)",
            );
            return Err(self.no(t.0, "sync", wrong("sync", must)));
        }
        let delete = self.yes_no(t, "delete")?;
        // (with a value in it, it is looked at when that is known)
        if let ([Part::Text(path)], true) = (&to.0[..], delete)
            && !crate::recipe_sync::may_delete(path.as_bytes(), b"")
        {
            let why = crate::i18n::t(
                "delete: /나 그 바로 아래의 폴더에는 쓸 수 없음",
                "delete: not for / nor a folder directly below it",
            );
            return Err(self.no(t.0, "delete", why.into()));
        }
        Ok(Step::Sync { from, to, delete })
    }

    fn check(&self, t: &Table, known: &Known) -> Read<Step> {
        let c = self.inner(t.0, "check", &["url", "port", "command"])?;
        if c.iter().count() != 1 {
            let must = crate::i18n::t(
                "url, port, command 가운데 하나만",
                "one of url, port and command",
            );
            return Err(self.no(t.0, "check", wrong("check", must)));
        }
        let check = if c.get("url").is_some() {
            Check::Url(self.url(c, known)?)
        } else if let Some(port) = c.get("port") {
            let port = port.as_integer().and_then(|p| u16::try_from(p).ok());
            Check::Port(port.filter(|p| *p > 0).ok_or_else(|| {
                let must = crate::i18n::t("1~65535의 수여야 함", "must be a number, 1 to 65535");
                self.no(c, "port", wrong("port", must))
            })?)
        } else {
            Check::Command(self.command(c, "command", known)?)
        };
        let timeout = self.timeout(t)?;
        let every = match self.time(t.0, "every")? {
            Some(every) if every > timeout => {
                let must = crate::i18n::t("timeout보다 길 수 없음", "is longer than timeout");
                return Err(self.no(t.0, "every", wrong("every", must)));
            }
            Some(every) => every,
            None => Duration::from_secs(2).min(timeout),
        };
        Ok(Step::Check {
            check,
            timeout,
            every,
        })
    }

    fn url(&self, c: &dyn TableLike, known: &Known) -> Read<Template> {
        let url = self.template(c, "url", known)?;
        let text = c.get("url").and_then(Item::as_str).unwrap_or_default();
        let rest = ["http://", "https://"]
            .iter()
            .find_map(|p| text.strip_prefix(p))
            .filter(|r| !r.is_empty() && !text.contains(char::is_whitespace));
        let Some(rest) = rest else {
            let must = crate::i18n::t(
                "http://나 https://로 시작하는 주소여야 함",
                "must be an address that starts with http:// or https://",
            );
            return Err(self.no(c, "url", wrong("url", must)));
        };
        let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
        if host.contains('@') {
            // (not repeated: this text is shown)
            let must = crate::i18n::t(
                "사용자 이름과 암호는 주소에 적을 수 없음",
                "a user name or password cannot stand in the address",
            );
            return Err(self.no(c, "url", wrong("url", must)));
        }
        Ok(url)
    }
}

#[cfg(test)]
#[path = "recipes_tests.rs"]
mod tests;
