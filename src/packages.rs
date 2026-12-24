//! The packages window's model (HDIR-340, `docs/packages.md`): the packages
//! of a package manager as its own commands print them, and those commands.
//! Homebrew only so far.
//!
//! Everything here is pure. Commands are full argv lists, the program first;
//! running them is [`crate::packages_run`]. What a package manager prints is
//! untrusted: [`valid_brew_name`] is checked before a name goes into a
//! command, and a package whose name fails it is shown but never acted on.

use serde_json::Value;

use crate::docker::clip;
use crate::i18n::t;
use crate::services::MISSING_CODE;

/// What a package is to its manager.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    Formula,
    Cask,
}

/// An installed package.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Package {
    /// What the list shows.
    pub name: String,
    /// What a command names it by (a tap's package: `user/tap/name`).
    pub id: String,
    pub kind: Kind,
    pub installed: String,
    /// The newer version, when there is one.
    pub available: Option<String>,
    pub description: String,
    /// Held at its version by the person (`brew pin`).
    pub pinned: bool,
    /// Whether `id` may go into a command.
    pub usable: bool,
}

/// The list, and what is to be said about it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Listing {
    pub packages: Vec<Package>,
    pub notes: Vec<String>,
}

/// Why there is no list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PackagesError {
    /// The package manager is not there.
    Missing,
    /// Its output was not what it should be.
    Unreadable,
    /// What it said.
    Other(String),
}

impl PackagesError {
    /// The text for the window.
    pub fn message(&self) -> String {
        match self {
            PackagesError::Missing => t(
                "패키지 관리자를 찾을 수 없음",
                "No package manager was found",
            )
            .into(),
            PackagesError::Unreadable => t(
                "패키지 관리자의 출력을 읽을 수 없음",
                "The package manager's output could not be read",
            )
            .into(),
            PackagesError::Other(m) => m.clone(),
        }
    }
}

/// The longest name, version or description that is kept.
const MAX_FIELD: usize = 300;

/// Whether `id` may go into a `brew` command: `name` or `user/tap/name`, of
/// `[A-Za-z0-9@+._-]`, no part starting with `-` (an option) or `.` (a path).
pub fn valid_brew_name(id: &str) -> bool {
    let part = |p: &str| {
        !p.is_empty()
            && !p.starts_with(['-', '.'])
            && p.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"@+._-".contains(&b))
    };
    id.len() <= MAX_FIELD && matches!(id.split('/').count(), 1 | 3) && id.split('/').all(part)
}

fn words(a: &[&str]) -> Vec<String> {
    a.iter().map(|s| s.to_string()).collect()
}

/// Everything about the installed packages.
pub fn brew_installed_args() -> Vec<String> {
    words(&["brew", "info", "--json=v2", "--installed"])
}

/// The packages with a newer version. `info` does not tell which version
/// that is: it leaves out the revision (`_1`).
pub fn brew_outdated_args() -> Vec<String> {
    words(&["brew", "outdated", "--json=v2"])
}

/// The `formulae` and the `casks` of a `--json=v2` answer.
fn brew_lists(out: &[u8]) -> Result<[(Kind, Vec<Value>); 2], PackagesError> {
    let mut v: Value = serde_json::from_slice(out).map_err(|_| PackagesError::Unreadable)?;
    let mut list = |key: &str| match v.get_mut(key).map(Value::take) {
        Some(Value::Array(a)) => Ok(a),
        _ => Err(PackagesError::Unreadable),
    };
    Ok([
        (Kind::Formula, list("formulae")?),
        (Kind::Cask, list("casks")?),
    ])
}

fn text(v: &Value) -> String {
    clip(v.as_str().unwrap_or(""), MAX_FIELD)
}

/// The linked version of a formula, else the last one installed.
fn formula_version(v: &Value) -> String {
    let linked = text(&v["linked_keg"]);
    if !linked.is_empty() {
        return linked;
    }
    let kegs = v["installed"].as_array();
    kegs.and_then(|a| a.last())
        .map_or_else(String::new, |k| text(&k["version"]))
}

/// The answer to [`brew_installed_args`], in its order, no newer version
/// marked yet.
pub fn parse_brew_installed(out: &[u8]) -> Result<Vec<Package>, PackagesError> {
    let mut packages = Vec::new();
    for (kind, list) in brew_lists(out)? {
        for v in &list {
            let (name, full, installed) = match kind {
                Kind::Formula => ("name", "full_name", formula_version(v)),
                Kind::Cask => ("token", "full_token", text(&v["installed"])),
            };
            let name = text(&v[name]);
            // checked uncut: a cut name is another package's
            let id = v[full].as_str().unwrap_or("");
            if name.is_empty() {
                continue;
            }
            packages.push(Package {
                name,
                id: clip(id, MAX_FIELD),
                kind,
                installed,
                available: None,
                description: text(&v["desc"]),
                pinned: v["pinned"].as_bool().unwrap_or(false),
                usable: valid_brew_name(id),
            });
        }
    }
    Ok(packages)
}

/// Mark the packages that the answer to [`brew_outdated_args`] names. On an
/// error nothing is marked.
pub fn mark_brew_outdated(packages: &mut [Package], out: &[u8]) -> Result<(), PackagesError> {
    for (kind, list) in brew_lists(out)? {
        for v in &list {
            let (name, newer) = (text(&v["name"]), text(&v["current_version"]));
            if name.is_empty() || newer.is_empty() {
                continue;
            }
            // brew has one package of a name installed, whatever its tap
            let found = packages
                .iter_mut()
                .find(|p| p.kind == kind && (p.id == name || p.name == name));
            let Some(p) = found else { continue };
            // the new version is there but not in use (an install that broke
            // off): the one before it is
            if p.installed == newer {
                let there = v["installed_versions"].as_array();
                let used = there.and_then(|a| a.iter().map(text).rfind(|i| *i != newer));
                let Some(used) = used else { continue };
                p.installed = used;
            }
            p.available = Some(newer);
        }
    }
    Ok(())
}

/// The ones with a newer version first, then by name.
pub fn sort(packages: &mut [Package]) {
    packages.sort_by(|a, b| {
        let key = |p: &Package| (p.available.is_none(), p.name.to_lowercase(), p.kind);
        key(a).cmp(&key(b))
    });
}

/// What a finished command that failed means: the first `Error:` line, else
/// the first line.
pub fn classify(code: Option<i32>, stderr: &str) -> PackagesError {
    if code == Some(MISSING_CODE) {
        return PackagesError::Missing;
    }
    let lines = || stderr.lines().map(str::trim).filter(|l| !l.is_empty());
    let said = lines()
        .find(|l| l.starts_with("Error:"))
        .or_else(|| lines().next());
    PackagesError::Other(match (said, code) {
        (Some(l), _) => clip(l, MAX_FIELD),
        (None, Some(c)) => crate::tr!("종료 코드 {c}", "exit code {c}"),
        (None, None) => t("실행하지 못함", "could not run").into(),
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Cut from `brew info --json=v2 --installed` of Homebrew 7.0.22.
    pub(crate) const INSTALLED: &str = r#"{"formulae":[
      {"name":"freetds","full_name":"freetds","tap":"homebrew/core",
       "desc":"Libraries to talk to Microsoft SQL Server and Sybase",
       "versions":{"stable":"1.6.6","head":"HEAD","bottle":true},
       "installed":[{"version":"1.6.5","installed_on_request":true}],
       "linked_keg":"1.6.5","pinned":false,"outdated":true},
      {"name":"abseil","full_name":"abseil","tap":"homebrew/core","desc":"C++ Common Libraries",
       "versions":{"stable":"20260817.0"},
       "installed":[{"version":"20260526.0"},{"version":"20260817.0"}],
       "linked_keg":"20260817.0","pinned":true,"outdated":false},
      {"name":"hdir","full_name":"hunchulchoi/tap/hdir","tap":"hunchulchoi/tap","desc":null,
       "versions":{"stable":"0.1.16"},"installed":[{"version":"0.1.16"}],
       "linked_keg":null,"pinned":false,"outdated":false}],
     "casks":[
      {"token":"zulu@8","full_token":"zulu@8","tap":"homebrew/cask","name":["Azul Zulu 8"],
       "desc":"OpenJDK distribution from Azul","version":"8.0.514,8.98.0.201",
       "installed":"8.0.504,8.96.0.205","outdated":true}]}"#;

    /// `brew outdated --json=v2` of the same computer.
    pub(crate) const OUTDATED: &str = r#"{"formulae":[{"name":"freetds",
      "installed_versions":["1.6.5"],"current_version":"1.6.6","pinned":false,"pinned_version":null}],
     "casks":[{"name":"zulu@8","installed_versions":["8.0.504,8.96.0.205"],
      "current_version":"8.0.514,8.98.0.201","pinned":false,"pinned_version":null}]}"#;

    fn list() -> Vec<Package> {
        parse_brew_installed(INSTALLED.as_bytes()).unwrap()
    }

    fn named<'a>(l: &'a [Package], name: &str) -> &'a Package {
        l.iter().find(|p| p.name == name).expect(name)
    }

    #[test]
    fn the_commands_ask_for_json() {
        assert_eq!(
            brew_installed_args(),
            ["brew", "info", "--json=v2", "--installed"]
        );
        assert_eq!(brew_outdated_args(), ["brew", "outdated", "--json=v2"]);
    }

    #[test]
    fn formulae_and_casks_are_read() {
        let l = list();
        assert_eq!(l.len(), 4);
        let f = named(&l, "freetds");
        assert_eq!((f.kind, f.installed.as_str()), (Kind::Formula, "1.6.5"));
        assert_eq!(f.available, None, "only `outdated` says what is newer");
        assert!(f.usable && !f.pinned);
        let c = named(&l, "zulu@8");
        assert_eq!(
            (c.kind, c.installed.as_str()),
            (Kind::Cask, "8.0.504,8.96.0.205")
        );
        assert_eq!(c.description, "OpenJDK distribution from Azul");
        assert!(c.usable);
    }

    #[test]
    fn the_linked_version_is_the_installed_one_else_the_last() {
        let l = list();
        assert_eq!(named(&l, "abseil").installed, "20260817.0");
        assert!(named(&l, "abseil").pinned);
        assert_eq!(named(&l, "hdir").installed, "0.1.16", "nothing is linked");
    }

    #[test]
    fn a_tap_s_package_is_named_in_full_in_commands() {
        let l = list();
        let p = named(&l, "hdir");
        assert_eq!(p.id, "hunchulchoi/tap/hdir");
        assert_eq!(p.description, "", "null is no description");
        assert!(p.usable);
    }

    #[test]
    fn newer_versions_are_marked_by_kind_and_name() {
        let mut l = list();
        mark_brew_outdated(&mut l, OUTDATED.as_bytes()).unwrap();
        assert_eq!(named(&l, "freetds").available.as_deref(), Some("1.6.6"));
        assert_eq!(
            named(&l, "zulu@8").available.as_deref(),
            Some("8.0.514,8.98.0.201")
        );
        assert_eq!(named(&l, "abseil").available, None);
        // a cask and a formula may have the same name
        let mut l = list();
        let cask = br#"{"formulae":[],"casks":[{"name":"freetds","current_version":"9"}]}"#;
        mark_brew_outdated(&mut l, cask).unwrap();
        assert_eq!(named(&l, "freetds").available, None);
    }

    #[test]
    fn a_tap_s_package_is_marked_by_its_full_name_too() {
        for name in ["hdir", "hunchulchoi/tap/hdir"] {
            let mut l = list();
            let out = format!(
                r#"{{"formulae":[{{"name":"{name}","current_version":"0.2.0"}}],"casks":[]}}"#
            );
            mark_brew_outdated(&mut l, out.as_bytes()).unwrap();
            assert_eq!(
                named(&l, "hdir").available.as_deref(),
                Some("0.2.0"),
                "{name}"
            );
        }
    }

    /// An install that broke off leaves the new version's folder unlinked:
    /// brew calls the package outdated, and the old version is in use.
    #[test]
    fn a_new_version_that_is_there_but_not_in_use_is_not_the_installed_one() {
        let mark = |versions: &str| {
            let mut l = list();
            let out = format!(
                r#"{{"formulae":[{{"name":"hunchulchoi/tap/hdir","installed_versions":{versions},
                  "current_version":"0.1.16"}}],"casks":[]}}"#
            );
            mark_brew_outdated(&mut l, out.as_bytes()).unwrap();
            let p = named(&l, "hdir").clone();
            (p.installed, p.available)
        };
        let newer = Some("0.1.16".to_string());
        assert_eq!(
            mark(r#"["0.1.13","0.1.14","0.1.16"]"#),
            ("0.1.14".into(), newer)
        );
        // the only version there is: nothing newer to show
        assert_eq!(mark(r#"["0.1.16"]"#), ("0.1.16".into(), None));
    }

    #[test]
    fn output_that_is_cut_or_no_json_is_an_error_and_marks_nothing() {
        for bad in [&INSTALLED[..200], "", "Error: x", "[]", "{}"] {
            assert_eq!(
                parse_brew_installed(bad.as_bytes()),
                Err(PackagesError::Unreadable),
                "{bad}"
            );
            let mut l = list();
            assert!(mark_brew_outdated(&mut l, bad.as_bytes()).is_err());
            assert_eq!(l, list());
        }
        let none = parse_brew_installed(br#"{"formulae":[],"casks":[]}"#);
        assert_eq!(none, Ok(vec![]));
    }

    #[test]
    fn names_that_are_safe_in_a_command() {
        for ok in [
            "a",
            "zulu@8",
            "gtk+3",
            "c++filt",
            "x_y.z-1",
            "user/tap/name",
        ] {
            assert!(valid_brew_name(ok), "{ok}");
        }
        assert!(valid_brew_name(&"a".repeat(MAX_FIELD)));
        let long = "a".repeat(MAX_FIELD + 1);
        for bad in [
            "",
            "-f",
            "--force",
            "a b",
            "a;b",
            "$(x)",
            "a\nb",
            "/etc/x",
            "../x",
            "a/../b",
            "u/t/-f",
            "a/b",
            "a/b/c/d",
            "u//n",
            "한글",
            long.as_str(),
        ] {
            assert!(!valid_brew_name(bad), "{bad}");
        }
    }

    #[test]
    fn a_package_with_an_unsafe_name_is_shown_but_not_usable() {
        let out = br#"{"formulae":[{"name":"-f","full_name":"-f","installed":[{"version":"1"}]}],"casks":[]}"#;
        let l = parse_brew_installed(out).unwrap();
        assert_eq!(l.len(), 1);
        assert!(!l[0].usable);
    }

    #[test]
    fn newer_ones_come_first_then_by_name() {
        let mut l = list();
        mark_brew_outdated(&mut l, OUTDATED.as_bytes()).unwrap();
        sort(&mut l);
        let names: Vec<_> = l.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["freetds", "zulu@8", "abseil", "hdir"]);
    }

    #[test]
    fn a_failure_says_what_brew_said() {
        assert_eq!(classify(Some(127), "x"), PackagesError::Missing);
        assert_eq!(
            classify(Some(1), "\nWarning: old\nError: No such keg\nmore"),
            PackagesError::Other("Error: No such keg".into()),
            "the error, not the warning before it"
        );
        assert_eq!(
            classify(Some(1), "something\n"),
            PackagesError::Other("something".into())
        );
        assert!(matches!(classify(Some(3), ""), PackagesError::Other(m) if m.contains('3')));
        assert!(matches!(classify(None, ""), PackagesError::Other(m) if !m.is_empty()));
    }
}
