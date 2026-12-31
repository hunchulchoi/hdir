//! The secrets of a recipe (HDIR-572, docs/recipes.md §8): the names that a
//! `run` step wrote and what they stand for in hdir's own environment. A value
//! is never shown, written down or put on a command line.

use std::ffi::{OsStr, OsString};
use std::fmt;
use std::sync::Arc;

use crate::recipes::{Place, Step};

/// Shorter ones are in every other word: they are not blotted out.
const LEAST: usize = 4;

/// What stands for a value in what a command wrote.
const BLOT: &str = "***";

#[derive(Clone, PartialEq, Eq)]
enum Value {
    Known(Arc<str>),
    /// Not set, or empty.
    Missing,
    NotText,
}

/// The names of a recipe and their values.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct Secrets(Vec<(String, Value)>);

/// The names only: this is in what a test or a log prints.
impl fmt::Debug for Secrets {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list()
            .entries(self.0.iter().map(|(n, _)| n))
            .finish()
    }
}

/// The names that `step` reads.
pub fn names(step: &Step) -> &[String] {
    match step {
        Step::Run { secret, .. } => secret,
        _ => &[],
    }
}

/// Whether a secret may have this name: not what a shell or the system reads
/// for itself, nor hdir's own.
pub fn may_be_named(name: &str) -> bool {
    const TAKEN: [&str; 32] = [
        "_",
        "PATH",
        "HOME",
        "SHELL",
        "USER",
        "LOGNAME",
        "TERM",
        "IFS",
        "ENV",
        "CDPATH",
        "GLOBIGNORE",
        "TMOUT",
        "PROMPT_COMMAND",
        "PS1",
        "PS2",
        "PS3",
        "PS4",
        "PWD",
        "OLDPWD",
        "SHELLOPTS",
        "SHLVL",
        "UID",
        "EUID",
        "GID",
        "EGID",
        "PPID",
        "OPTIND",
        "OPTARG",
        "RANDOM",
        "SECONDS",
        "LINENO",
        "REPLY",
    ];
    let mut letters = name.chars();
    let word = letters
        .next()
        .is_some_and(|c| c == '_' || c.is_ascii_uppercase())
        && letters.all(|c| c == '_' || c.is_ascii_uppercase() || c.is_ascii_digit());
    let theirs = ["HDIR_", "LD_", "DYLD_", "BASH"];
    word && !TAKEN.contains(&name) && !theirs.iter().any(|t| name.starts_with(t))
}

impl Secrets {
    /// What the names in `steps` are in `env`.
    pub fn read(steps: &[Step], env: impl Fn(&str) -> Option<OsString>) -> Secrets {
        let mut out: Vec<(String, Value)> = Vec::new();
        for name in steps.iter().flat_map(names) {
            if out.iter().any(|(n, _)| n == name) {
                continue;
            }
            let value = match env(name).filter(|v| !v.is_empty()) {
                None => Value::Missing,
                Some(v) => match v.into_string() {
                    Ok(v) => Value::Known(v.into()),
                    Err(_) => Value::NotText,
                },
            };
            out.push((name.clone(), value));
        }
        Secrets(out)
    }

    /// Those of `step`.
    pub fn of(&self, step: &Step) -> Secrets {
        let own = names(step);
        let those = self.0.iter().filter(|(n, _)| own.contains(n));
        Secrets(those.cloned().collect())
    }

    /// Why `step` cannot be given its secrets.
    pub fn problem(&self, step: &Step) -> Option<String> {
        let there = matches!(step, Step::Run { place, .. } if *place == Place::Remote);
        let own = names(step);
        let mut those = self.0.iter().filter(|(n, _)| own.contains(n));
        those.find_map(|(name, value)| match value {
            Value::Missing => Some(crate::tr!(
                "{name}: 값이 없음 (hdir을 시작하는 셸에서 export한 환경 변수여야 함)",
                "{name} has no value (it has to be exported in the shell that starts hdir)"
            )),
            Value::NotText => Some(crate::tr!(
                "{name}: UTF-8 글자가 아니라 쓸 수 없음",
                "{name} is not UTF-8 text: it cannot be used"
            )),
            // (each is one line of what the server reads)
            Value::Known(v) if there && v.contains(['\n', '\r', '\0']) => Some(crate::tr!(
                "{name}: 여러 줄인 값은 서버로 보낼 수 없음",
                "{name} has several lines: it cannot be sent to the server"
            )),
            Value::Known(_) => None,
        })
    }

    /// Whether `name` is, or has a line, too short to be found in what a
    /// command writes.
    pub fn is_short(&self, name: &str) -> bool {
        let short = |v: &str| v.lines().any(|l| l.chars().count() < LEAST);
        self.0
            .iter()
            .any(|(n, v)| n == name && matches!(v, Value::Known(v) if short(v)))
    }

    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.0.iter().map(|(n, _)| n.as_str())
    }

    /// For the environment of a command on this computer.
    pub fn vars(&self) -> impl Iterator<Item = (&str, &OsStr)> {
        self.0.iter().filter_map(|(n, v)| match v {
            Value::Known(v) => Some((n.as_str(), OsStr::new(&**v))),
            _ => None,
        })
    }

    /// What a [`crate::recipe_plan::remote_script`] reads first, in the order
    /// of [`names`](Self::names).
    pub fn lines(&self) -> Vec<u8> {
        let line = |v: &Value| match v {
            Value::Known(v) => format!("{v}\n"),
            _ => "\n".into(),
        };
        self.0
            .iter()
            .map(|(_, v)| line(v))
            .collect::<String>()
            .into()
    }

    /// `text` without the values, or any line of one.
    pub fn blot(&self, text: &str) -> String {
        let known = |v: &'_ Value| match v {
            Value::Known(v) => Some(Arc::clone(v)),
            _ => None,
        };
        let values: Vec<Arc<str>> = self.0.iter().filter_map(|(_, v)| known(v)).collect();
        let mut parts: Vec<&str> = (values.iter().flat_map(|v| v.lines()))
            .filter(|l| l.chars().count() >= LEAST)
            .collect();
        // (one may be the beginning of another)
        parts.sort_by_key(|p| std::cmp::Reverse(p.len()));
        let mut out = text.to_string();
        for part in parts {
            if out.contains(part) {
                out = out.replace(part, BLOT);
            }
        }
        out
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

#[cfg(test)]
#[path = "recipe_secret_tests.rs"]
mod tests;
