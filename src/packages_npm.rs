//! npm's global packages: its commands and what it answers (HDIR-433,
//! `docs/packages.md`). Pure. Only what `npm install -g` put there: the
//! packages of a project are the project's.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde_json::Value;

use crate::failure_log::mask;
use crate::i18n::t;
use crate::packages::{Kind, Package, PackagesError, classify, field, words};

/// What npm would send by itself: the question for a newer npm, the list of
/// what is installed to look for vulnerabilities, and for who wants money.
const QUIET: [&str; 3] = ["--no-update-notifier", "--no-audit", "--no-fund"];

/// Before every command that reads. `-g`: without it npm takes the registry
/// from an `.npmrc` of the folder it is started in.
fn asking(rest: &[&str]) -> Vec<String> {
    words(&[&["npm", "-g"][..], &QUIET, rest].concat())
}

/// Before the names of a command that changes something.
fn changing(verb: &str) -> Vec<String> {
    words(&[&["npm", verb, "-g"][..], &QUIET, &["--"]].concat())
}

/// The registry gives no more for one search.
pub const MOST: usize = 250;
const MOST_FOUND: &str = "--searchlimit=250";

/// What is installed, without what came along with it.
pub fn list_args() -> Vec<String> {
    asking(&["ls", "--depth=0", "--json"])
}

/// Which of these have another version in their registry. This sends the
/// names there. Without a name npm would ask about all that is installed.
/// `None`: there is no name to ask about.
pub fn outdated_args(ids: &[String]) -> Option<Vec<String>> {
    let ids: Vec<&str> = (ids.iter().map(String::as_str))
        .filter(|id| valid_name(id))
        .collect();
    // (the log of the requests: the answer leaves out silently what the
    // registry does not know or refuses)
    let head = [
        "outdated",
        "--json",
        "--fetch-retries=0",
        "--loglevel=http",
        "--no-color",
    ];
    (!ids.is_empty()).then(|| asking(&[&head[..], &ids].concat()))
}

/// Where the person's settings of npm are, and what global packages are
/// under: root has others.
pub fn person_args() -> [Vec<String>; 2] {
    [
        asking(&["config", "get", "userconfig"]),
        asking(&["prefix"]),
    ]
}

/// The packages that `command` ([`install_args`]) fetches.
pub fn fetched(command: &[String]) -> Vec<String> {
    let names = command.iter().skip_while(|w| *w != "--").skip(1);
    names
        .filter_map(|n| n.strip_suffix("@latest"))
        .map(String::from)
        .collect()
}

/// `command` with the settings and the folder of the person, for `sudo`:
/// what they set up as the registry must be asked, and no other folder
/// changed.
pub fn with_person(command: &mut Vec<String>, settings: &str, prefix: &str) {
    let at = command.iter().position(|w| w == "-g").map_or(0, |i| i + 1);
    let both = [
        format!("--userconfig={settings}"),
        format!("--prefix={prefix}"),
    ];
    command.splice(at..at, both);
}

/// Why the offline mode does not let npm ask.
pub fn offline_why() -> String {
    crate::config::offline_msg(t(
        "npm의 공개 저장소나 알 수 없는 저장소에 묻지 않음",
        "npm's public registry, or one that is not known, is not asked",
    ))
}

/// The registry of what has no scope. Asks nobody.
pub fn registry_args() -> Vec<String> {
    asking(&["config", "get", "registry"])
}

/// The registries of the scopes of `ids`, which can have their own. `None`:
/// there is no scope among them. Asks nobody.
pub fn scope_args(ids: &[String]) -> Option<Vec<String>> {
    let scopes: BTreeSet<&str> = ids.iter().filter_map(|id| scope_of(id)).collect();
    let keys: Vec<String> = scopes.iter().map(|s| format!("{s}:registry")).collect();
    let keys: Vec<&str> = keys.iter().map(String::as_str).collect();
    (!keys.is_empty()).then(|| asking(&[&["config", "get"][..], &keys].concat()))
}

/// `@types` of `@types/node`.
fn scope_of(id: &str) -> Option<&str> {
    let (scope, _) = id.split_once('/')?;
    (valid_name(id) && scope.starts_with('@')).then_some(scope)
}

/// The host of an address, with its port. Nothing else of it is kept: a name
/// and a password can be in it, and a key in its path.
pub fn host_of(url: &str) -> Option<String> {
    let url = url.trim();
    let (scheme, rest) = url.split_once("://")?;
    if !["http", "https"]
        .iter()
        .any(|s| scheme.eq_ignore_ascii_case(s))
    {
        return None;
    }
    let place = rest.split(['/', '?', '#', '\\']).next()?;
    // (a `/` in a password: what is before it is no host)
    if rest[place.len()..].contains('@') {
        return None;
    }
    let host = place.rsplit('@').next()?.to_ascii_lowercase();
    let fits = |b: u8| b.is_ascii_alphanumeric() || b".-:[]_".contains(&b);
    (!host.is_empty() && host.len() <= 253 && host.bytes().all(fits)).then_some(host)
}

/// Whether a registry is one that all the world uses, on the internet.
pub fn is_public(host: &str) -> bool {
    let name = host.split(':').next().unwrap_or(host);
    let name = name.trim_end_matches('.');
    [
        "npmjs.org",
        "npmjs.com",
        "yarnpkg.com",
        "npmmirror.com",
        "taobao.org",
        "jsr.io",
        "pkg.github.com",
        "gitlab.com",
        "pkg.dev",
        "pkgs.dev.azure.com",
        "pkgs.visualstudio.com",
    ]
    .iter()
    .any(|d| {
        name.strip_suffix(d)
            .is_some_and(|r| r.is_empty() || r.ends_with('.'))
    })
}

/// Whom npm asks about a package: hosts only. npm does not tell an address
/// with a password in it, and hdir does not look for it in npm's files.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Registries {
    /// `None`: not known.
    pub common: Option<String>,
    /// The scopes that were asked about.
    scopes: BTreeMap<String, Scope>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Scope {
    /// It has no registry of its own.
    Common,
    /// `None`: not known.
    Own(Option<String>),
}

impl Registries {
    /// Take the answer to [`registry_args`].
    pub fn read_common(&mut self, code: Option<i32>, out: &[u8]) {
        let said = String::from_utf8_lossy(out);
        self.common = (code == Some(0)).then(|| host_of(&said)).flatten();
    }

    /// Take the answer to [`scope_args`] about `ids`: with one scope the
    /// bare address, with more a line `key=address` for each.
    pub fn read_scopes(&mut self, ids: &[String], code: Option<i32>, out: &[u8]) {
        let scopes: BTreeSet<&str> = ids.iter().filter_map(|id| scope_of(id)).collect();
        let said = String::from_utf8_lossy(out);
        self.scopes.clear();
        for scope in &scopes {
            let key = format!("{scope}:registry=");
            let mut lines = said.lines();
            let address = match scopes.len() {
                1 => lines.next().map(|l| l.strip_prefix(&key).unwrap_or(l)),
                _ => lines.find_map(|l| l.strip_prefix(&key)),
            };
            let of = match address.map(str::trim).filter(|_| code == Some(0)) {
                Some("undefined") => Scope::Common,
                address => Scope::Own(address.and_then(host_of)),
            };
            self.scopes.insert((*scope).into(), of);
        }
    }

    /// Every host that is known.
    pub fn hosts(&self) -> BTreeSet<String> {
        let own = self.scopes.values().filter_map(|s| match s {
            Scope::Own(host) => host.clone(),
            Scope::Common => None,
        });
        own.chain(self.common.clone()).collect()
    }

    /// The host asked about the package `id`; `None`: not known (its scope
    /// was not asked about, too).
    pub fn host(&self, id: &str) -> Option<&str> {
        match scope_of(id).map(|s| self.scopes.get(s)) {
            None | Some(Some(Scope::Common)) => self.common.as_deref(),
            Some(Some(Scope::Own(host))) => host.as_deref(),
            Some(None) => None,
        }
    }
}

/// Who would be asked for newer versions, and about what.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Questions {
    /// The packages by the host that is asked about them.
    pub hosts: BTreeMap<String, Vec<String>>,
    /// Their registry is not known.
    pub unknown: Vec<String>,
    /// Not from a registry (a linked folder), or no name for a command: no
    /// registry is told of it.
    pub elsewhere: Vec<String>,
}

pub fn questions(packages: &[Package], registries: &Registries) -> Questions {
    let mut all = Questions::default();
    for p in packages {
        if p.pinned || !p.usable {
            all.elsewhere.push(p.id.clone());
        } else if let Some(host) = registries.host(&p.id) {
            all.hosts.entry(host.into()).or_default().push(p.id.clone());
        } else {
            all.unknown.push(p.id.clone());
        }
    }
    all
}

/// The folder it is all in. Each Node of nvm, fnm or volta has its own.
pub fn root_args() -> Vec<String> {
    asking(&["root"])
}

/// The search for `text`; `None`: nothing is left of it. On Windows npm is a
/// batch file, so no sign that `cmd` reads goes there. A first `-` would
/// leave the word out of what is found.
pub fn search_args(text: &str) -> Option<Vec<String>> {
    let kept = |c: char| c.is_alphanumeric() || "@/._-".contains(c);
    let plain: String = text
        .chars()
        .map(|c| if kept(c) { c } else { ' ' })
        .collect();
    let asked: Vec<&str> = plain
        .split_whitespace()
        .map(|w| w.trim_start_matches('-'))
        .filter(|w| w.contains(char::is_alphanumeric))
        .collect();
    let head = ["search", "--json", MOST_FOUND, "--"];
    (!asked.is_empty()).then(|| self::asking(&[&head[..], &asked].concat()))
}

/// Whether `id` may go into a command: `name` or `@scope/name`. npm reads
/// other words as a folder, a file, an address or a repository.
pub fn valid_name(id: &str) -> bool {
    let part = |p: &str| {
        p.starts_with(|c: char| c.is_ascii_alphanumeric())
            && p.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    };
    let named = match id.strip_prefix('@') {
        Some(rest) => rest
            .split_once('/')
            .is_some_and(|(s, n)| part(s) && part(n)),
        None => part(id),
    };
    let lower = id.to_ascii_lowercase();
    let file = [".tgz", ".tar", ".tar.gz"]
        .iter()
        .any(|end| lower.ends_with(end));
    named && !file && id.len() <= 214
}

/// The newest of the registry, whatever is there now: to upgrade as to
/// install.
pub fn install_args<'a>(ids: impl Iterator<Item = &'a str>) -> Vec<String> {
    let mut command = changing("install");
    command.extend(ids.map(|id| format!("{id}@latest")));
    command
}

pub fn remove_args<'a>(ids: impl Iterator<Item = &'a str>) -> Vec<String> {
    let mut command = changing("uninstall");
    command.extend(ids.map(String::from));
    command
}

/// npm without which nothing here could be done, or put back.
pub fn is_npm(id: &str) -> bool {
    id == "npm"
}

/// `text` with only the host left of every address in it: a password or a
/// key can be in the rest.
fn hosts_only(text: &str) -> String {
    let word = |w: &str| match w.contains("://") {
        true => host_of(w.trim_matches(['"', '\'', '(', ')', ','])).unwrap_or("…".into()),
        false => w.to_string(),
    };
    mask(
        &text
            .split_whitespace()
            .map(word)
            .collect::<Vec<_>>()
            .join(" "),
    )
}

/// What npm says in its answer when it could not do it. It ends with 1 then,
/// and also when all went well and there is something newer.
fn error_of(answer: &Value) -> Option<PackagesError> {
    let error = answer.get("error")?;
    // (a package can have that name)
    if error.get("latest").is_some() || error.get("version").is_some() {
        return None;
    }
    let said = [&error["summary"], &error["code"]]
        .iter()
        .find_map(|v| v.as_str().filter(|s| !s.trim().is_empty()))
        .map_or(String::new(), |s| field(&hosts_only(s)));
    Some(match said.is_empty() {
        true => PackagesError::Unreadable,
        false => PackagesError::Other(said),
    })
}

/// The JSON of a finished command, or why there is none.
fn answer(code: Option<i32>, out: &[u8], err: &[u8]) -> Result<Value, PackagesError> {
    // (without the log of the requests)
    let err = String::from_utf8_lossy(err);
    let kept = err.lines().filter(|l| !l.contains(" http fetch "));
    let err = kept.collect::<Vec<_>>().join("\n");
    let failed = || match classify(code, &err) {
        PackagesError::Other(said) => PackagesError::Other(field(&hosts_only(&said))),
        other => other,
    };
    if !matches!(code, Some(0 | 1)) {
        return Err(failed());
    }
    let Ok(answer) = serde_json::from_slice::<Value>(out) else {
        return Err(match code {
            Some(0) => PackagesError::Unreadable,
            _ => failed(),
        });
    };
    match error_of(&answer) {
        // a list with something wrong about it is a list
        Some(_) if answer["dependencies"].is_object() => Ok(answer),
        Some(error) => Err(error),
        None => Ok(answer),
    }
}

/// Of `asked`, what the registry did not tell anything of, by the log of the
/// requests: it does not know it, or refuses.
fn unanswered(asked: &[String], err: &[u8]) -> Vec<String> {
    let err = String::from_utf8_lossy(err);
    let answered: Vec<String> = (err.lines())
        .filter_map(|l| l.split_once(" http fetch GET "))
        .filter_map(|(_, rest)| {
            let mut words = rest.split_whitespace();
            let good = matches!(words.next(), Some("200" | "304"));
            words.next().filter(|_| good)
        })
        // (`@scope%2fname`: a scope's `name` is not `name`)
        .filter_map(|url| url.rsplit('/').next())
        .map(|name| name.replace("%2F", "%2f"))
        .collect();
    let told = |id: &String| {
        let name = id.replace('/', "%2f");
        answered.contains(&name)
    };
    asked.iter().filter(|id| !told(id)).cloned().collect()
}

/// What an answer to [`outdated_args`] lacks.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Lacks {
    /// How many of its entries were not understood.
    pub unread: usize,
    /// The registry told nothing of these: whether there is a newer version
    /// is not known.
    pub unanswered: Vec<String>,
}

/// The answer to [`list_args`]. It ends with 1 when something about the
/// packages is not right (one lacks what it needs) and lists them all the
/// same.
pub fn parse_installed(
    code: Option<i32>,
    out: &[u8],
    err: &[u8],
) -> Result<Vec<Package>, PackagesError> {
    let answer = answer(code, out, err)?;
    let Some(answer) = answer.as_object() else {
        return Err(PackagesError::Unreadable);
    };
    let packages = match answer.get("dependencies") {
        None => return Ok(Vec::new()),
        Some(all) => all.as_object().ok_or(PackagesError::Unreadable)?,
    };
    let one = |(id, v): (&String, &Value)| {
        // (one that is only asked for by another has no version)
        let version = v["version"].as_str()?;
        Some(Package {
            name: field(id),
            id: field(id),
            kind: Kind::Npm,
            installed: field(version),
            available: None,
            description: String::new(),
            // an upgrade by name would put the registry's in its place
            pinned: v["resolved"].as_str().is_some_and(from_elsewhere),
            usable: valid_name(id),
            versions_of_id: 1,
            requested: true,
        })
    };
    Ok(packages.iter().filter_map(one).collect())
}

/// A folder that is linked, a file or a repository.
fn from_elsewhere(resolved: &str) -> bool {
    !(resolved.starts_with("https://") || resolved.starts_with("http://"))
}

/// Mark what the answer to [`outdated_args`] of `asked` has a newer version
/// of, and tell what it lacks. npm also names a package that is
/// *newer* than the registry's `latest` (a beta): that is no update.
pub fn mark_outdated(
    packages: &mut [Package],
    asked: &[String],
    code: Option<i32>,
    out: &[u8],
    err: &[u8],
) -> Result<Lacks, PackagesError> {
    let answer = answer(code, out, err)?;
    let entries = answer.as_object().ok_or(PackagesError::Unreadable)?;
    let at: HashMap<String, usize> = (packages.iter().enumerate())
        .map(|(i, p)| (p.id.clone(), i))
        .collect();
    let mut unread = 0;
    for (id, entry) in entries {
        // (several places have it: npm gives a list)
        let entry = match entry.as_array() {
            Some(all) => all.first().unwrap_or(&Value::Null),
            None => entry,
        };
        let latest = entry["latest"].as_str();
        let (Some(&i), Some(latest)) = (at.get(&field(id)), latest) else {
            unread += 1;
            continue;
        };
        match (order(&packages[i].installed), order(latest)) {
            (Some(now), Some(new)) if new > now => packages[i].available = Some(field(latest)),
            (Some(_), Some(_)) => {}
            _ => unread += 1,
        }
    }
    let mut unanswered = unanswered(asked, err);
    unanswered.retain(|id| !entries.contains_key(id));
    Ok(Lacks { unread, unanswered })
}

/// A part of what comes after the `-` of a version. A number is before any
/// word.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Part {
    Number(u64),
    Word(String),
}

/// What versions are compared by, as npm does: the numbers, then a finished
/// one after its betas, then these part by part. `None`: no such version.
fn order(version: &str) -> Option<([u64; 3], bool, Vec<Part>)> {
    // (what was built from it says nothing about the order)
    let version = version.split('+').next()?;
    let (numbers, beta) = match version.split_once('-') {
        Some((n, b)) => (n, Some(b)),
        None => (version, None),
    };
    let mut parts = numbers.split('.').map(|n| n.parse::<u64>().ok());
    let numbers = [parts.next()??, parts.next()??, parts.next()??];
    if parts.next().is_some() {
        return None;
    }
    let part = |p: &str| match p.parse() {
        Ok(n) => Part::Number(n),
        Err(_) => Part::Word(p.into()),
    };
    let parts = beta.map(|b| b.split('.').map(part).collect());
    Some((numbers, beta.is_none(), parts.unwrap_or_default()))
}

/// Each name and what it is, of the answer to [`search_args`].
pub fn parse_found(
    code: Option<i32>,
    out: &[u8],
    err: &[u8],
) -> Result<Vec<(String, String)>, PackagesError> {
    let answer = answer(code, out, err)?;
    let found = answer.as_array().ok_or(PackagesError::Unreadable)?;
    let one = |v: &Value| {
        let name = field(v["name"].as_str()?);
        Some((name, field(v["description"].as_str().unwrap_or(""))))
    };
    Ok(found.iter().filter_map(one).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// [`mark_outdated`]: how many entries were not understood.
    fn mark(list: &mut [Package], code: Option<i32>, out: &[u8]) -> Result<usize, PackagesError> {
        mark_outdated(list, &[], code, out, b"npm error").map(|l| l.unread)
    }

    /// npm 11.13 of an empty folder with two packages in it, and one linked.
    const LIST: &str = r#"{"name":"prefix","dependencies":{
      "@types/ms":{"version":"0.7.30","overridden":false},
      "my-linked":{"version":"1.2.3","resolved":"file:../../linked","overridden":false},
      "semver":{"version":"7.0.0","overridden":false}}}"#;
    const OUTDATED: &str = r#"{
      "@types/ms":{"current":"0.7.30","wanted":"2.1.0","latest":"2.1.0","dependent":"global","location":"/p"},
      "semver":{"current":"7.0.0","wanted":"7.8.6","latest":"7.8.6","dependent":"global","location":"/p"}}"#;
    /// The registry cannot be reached: it ends with 1, as above.
    const REFUSED: &str = r#"{"error":{"code":"ECONNREFUSED",
      "summary":"FetchError: request to http://me:secret@127.0.0.1:9/semver failed","detail":"proxy"}}"#;

    fn installed(json: &str) -> Vec<Package> {
        parse_installed(Some(0), json.as_bytes(), b"").unwrap()
    }

    fn newer(list: &[Package]) -> Vec<(&str, &str)> {
        (list.iter())
            .filter_map(|p| Some((p.id.as_str(), p.available.as_deref()?)))
            .collect()
    }

    #[test]
    fn the_list_has_what_was_installed_and_marks_what_is_from_elsewhere() {
        let got = installed(LIST);
        let ids: Vec<_> = (got.iter())
            .map(|p| (p.id.as_str(), p.installed.as_str(), p.pinned))
            .collect();
        assert_eq!(
            ids,
            [
                ("@types/ms", "0.7.30", false),
                ("my-linked", "1.2.3", true),
                ("semver", "7.0.0", false),
            ]
        );
        assert!(got.iter().all(|p| p.usable && p.kind == Kind::Npm));
        // nothing installed: there is no such key
        assert!(installed(r#"{"name":"empty"}"#).is_empty());
        // something is not right, and it is a list all the same
        let odd = r#"{"problems":["missing: x@1, required by y@1"],"dependencies":{
          "y":{"version":"1.0.0","problems":["…"]},"x":{"required":"1","missing":true}}}"#;
        let got = parse_installed(Some(1), odd.as_bytes(), b"npm error code ELSPROBLEMS").unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].id, "y");
    }

    #[test]
    fn newer_versions_are_marked() {
        let mut list = installed(LIST);
        let unread = mark(&mut list, Some(1), OUTDATED.as_bytes());
        assert_eq!(unread, Ok(0));
        assert_eq!(newer(&list), [("@types/ms", "2.1.0"), ("semver", "7.8.6")]);
        // nothing newer
        let mut list = installed(LIST);
        assert_eq!(mark(&mut list, Some(0), b"{}"), Ok(0));
        assert!(newer(&list).is_empty());
    }

    /// Both end with 1: a registry that cannot be asked is not "no update".
    #[test]
    fn a_failure_is_not_taken_for_an_answer() {
        let mut list = installed(LIST);
        let failed = mark(&mut list, Some(1), REFUSED.as_bytes());
        let Err(PackagesError::Other(said)) = failed else {
            panic!("{failed:?}");
        };
        assert!(
            said.contains("127.0.0.1:9 failed") && !said.contains("secret"),
            "{said}"
        );
        // no answer at all
        for (code, out) in [(Some(1), ""), (Some(0), ""), (Some(0), "[]"), (None, "{}")] {
            assert!(mark(&mut list, code, out.as_bytes()).is_err());
            assert!(parse_installed(code, out.as_bytes(), b"").is_err(), "{out}");
        }
        // a package that is called so
        let odd = r#"{"name":"p","dependencies":{"error":{"version":"1.0.0"}}}"#;
        let mut list = installed(odd);
        let new = br#"{"error":{"current":"1.0.0","latest":"2.0.0"}}"#;
        assert_eq!(mark(&mut list, Some(1), new), Ok(0));
        assert_eq!(newer(&list), [("error", "2.0.0")]);
    }

    /// `latest` can be older than a beta that is installed.
    #[test]
    fn an_older_version_is_no_update() {
        for (now, latest, update) in [
            ("1.0.0", "1.0.1", true),
            ("1.9.0", "1.10.0", true),
            ("2.0.0-beta.1", "1.9.9", false),
            ("2.0.0-beta.2", "2.0.0-beta.10", true),
            ("2.0.0-beta.10", "2.0.0-beta.2", false),
            ("2.0.0-beta", "2.0.0", true),
            ("2.0.0", "2.0.0-rc.1", false),
            ("2.0.0-1", "2.0.0-alpha", true),
            ("1.0.0+a", "1.0.0+b", false),
        ] {
            let mut list = installed(&format!(
                r#"{{"dependencies":{{"a":{{"version":"{now}"}}}}}}"#
            ));
            let out = format!(r#"{{"a":{{"latest":"{latest}"}}}}"#);
            assert_eq!(mark(&mut list, Some(1), out.as_bytes()), Ok(0));
            assert_eq!(list[0].available.is_some(), update, "{now} {latest}");
        }
        // what cannot be compared, or is not in the list, is told
        let mut list = installed(r#"{"dependencies":{"a":{"version":"1.0"}}}"#);
        let out = br#"{"a":{"latest":"2.0.0"},"b":{"latest":"1.0.0"},"c":{}}"#;
        assert_eq!(mark(&mut list, Some(1), out), Ok(3));
        assert!(newer(&list).is_empty());
        // several places
        let mut list = installed(r#"{"dependencies":{"a":{"version":"1.0.0"}}}"#);
        let out = br#"{"a":[{"latest":"2.0.0"},{"latest":"2.0.0"}]}"#;
        assert_eq!(mark(&mut list, Some(1), out), Ok(0));
        assert_eq!(newer(&list), [("a", "2.0.0")]);
    }

    #[test]
    fn only_a_name_of_the_registry_goes_into_a_command() {
        for good in [
            "semver",
            "@types/ms",
            "JSONStream",
            "lodash.get",
            "a_b",
            "7zip-bin",
        ] {
            assert!(valid_name(good), "{good}");
        }
        let long = "a".repeat(215);
        for bad in [
            "",
            "-g",
            "--prefix=/",
            ".hidden",
            "_x",
            "~",
            "./x",
            "../x",
            "/x",
            "a/b",
            "@a",
            "@/b",
            "@a/",
            "@a/b/c",
            "@-a/b",
            "a b",
            "a@1",
            "x.tgz",
            "x.TAR.gz",
            "x.tar",
            "a%b",
            "a&b",
            "한글",
            "a\n",
            "https://x",
            "git+ssh://x",
            &long,
        ] {
            assert!(!valid_name(bad), "{bad}");
        }
    }

    #[test]
    fn the_commands() {
        let ids = || ["@types/ms", "semver"].into_iter();
        assert_eq!(
            install_args(ids()).join(" "),
            "npm install -g --no-update-notifier --no-audit --no-fund -- @types/ms@latest semver@latest"
        );
        assert_eq!(
            remove_args(ids()).join(" "),
            "npm uninstall -g --no-update-notifier --no-audit --no-fund -- @types/ms semver"
        );
        for read in [list_args(), root_args(), registry_args()] {
            assert_eq!(read[..2], ["npm", "-g"]);
            assert_eq!(read[2..5], QUIET);
        }
        let named = |ids: &[&str]| {
            let command = outdated_args(&words(ids))?;
            Some(command[5..].join(" "))
        };
        assert_eq!(
            named(&["semver", "@types/ms"]).as_deref(),
            Some("outdated --json --fetch-retries=0 --loglevel=http --no-color semver @types/ms")
        );
        // without a name it would send all of them
        assert_eq!(named(&[]), None);
        assert_eq!(named(&["../x"]), None);
        assert!(is_npm("npm") && !is_npm("npm-check"));
    }

    /// npm 11.13: with 404 and 403 it answers `{}` and ends with 0.
    #[test]
    fn what_the_registry_tells_nothing_of_is_told() {
        let log = "npm http fetch GET 404 http://me:***@npm.corp/r/gone 59ms (cache skip)\n\
npm http fetch GET 403 http://npm.corp/r/secret 9ms (cache skip)\n\
npm http fetch GET http://npm.corp/r/slow attempt 1 failed with 500\n\
npm http fetch GET 200 http://npm.corp/r/@types%2fms 152ms (cache revalidated)\n\
npm http fetch GET 304 http://npm.corp/r/semver 16ms\n\
npm http fetch GET 200 http://npm.corp/r/not-silent 16ms\n";
        let asked = words(&[
            "gone",
            "secret",
            "slow",
            "@types/ms",
            "semver",
            "silent",
            "ms",
        ]);
        let mut list = installed(LIST);
        let lacks = mark_outdated(&mut list, &asked, Some(0), b"{}", log.as_bytes()).unwrap();
        assert_eq!(lacks.unanswered, ["gone", "secret", "slow", "silent", "ms"]);
        // what has an entry was answered, whatever the log says
        let new = br#"{"semver":{"latest":"7.8.6"}}"#;
        let asked = words(&["semver"]);
        let lacks = mark_outdated(&mut list, &asked, Some(1), new, b"").unwrap();
        assert!(lacks.unanswered.is_empty());
        // the log is not taken for the reason of a failure
        let failed = format!("{log}npm error code E500");
        let why = mark_outdated(&mut list, &asked, Some(1), b"", failed.as_bytes()).unwrap_err();
        assert!(why.message().contains("E500"), "{why:?}");
    }

    #[test]
    fn a_list_with_something_wrong_is_a_list() {
        let odd = br#"{"dependencies":{"y":{"version":"1.0.0"}},
          "error":{"code":"ELSPROBLEMS","summary":"missing: x@1"}}"#;
        assert_eq!(parse_installed(Some(1), odd, b"").unwrap().len(), 1);
    }

    #[test]
    fn root_gets_the_persons_settings() {
        let ids = ["semver", "@types/ms"];
        let mut command = install_args(ids.into_iter());
        assert_eq!(fetched(&command), ids);
        command.insert(0, "sudo".into());
        with_person(&mut command, "/home/a b/.npmrc", "/usr/local");
        assert_eq!(
            command[..6],
            words(&[
                "sudo",
                "npm",
                "install",
                "-g",
                "--userconfig=/home/a b/.npmrc",
                "--prefix=/usr/local"
            ])
        );
        assert_eq!(fetched(&command), ids);
        assert!(fetched(&remove_args(ids.into_iter())).is_empty());
    }

    #[test]
    fn an_address_is_told_by_its_host_alone() {
        let host = |url: &str| host_of(url).unwrap_or_default();
        assert_eq!(host("https://registry.npmjs.org/\n"), "registry.npmjs.org");
        assert_eq!(host("http://bob:s3c@ret@Npm.Corp:8443/x/"), "npm.corp:8443");
        assert_eq!(host("https://npm.corp/key-123/npm"), "npm.corp");
        assert_eq!(host("http://[::1]:4873/"), "[::1]:4873");
        for none in [
            "",
            "undefined",
            "null",
            "file:///x",
            "https://",
            "https://a b/",
            "x",
            "http://bob:se/cret@npm.corp/",
        ] {
            assert_eq!(host_of(none), None, "{none}");
        }
        for public in [
            "registry.npmjs.org",
            "registry.npmjs.org:443",
            "registry.yarnpkg.com",
            "npm.pkg.github.com",
        ] {
            assert!(is_public(public), "{public}");
        }
        for own in [
            "npm.corp",
            "registry.npmjs.org.corp",
            "mynpmjs.org",
            "127.0.0.1:9",
        ] {
            assert!(!is_public(own), "{own}");
        }
    }

    fn registries(common: &str, ids: &[&str], code: i32, scopes: &str) -> Registries {
        let mut r = Registries::default();
        r.read_common(Some(0), common.as_bytes());
        if !ids.is_empty() {
            r.read_scopes(&words(ids), Some(code), scopes.as_bytes());
        }
        r
    }

    /// As npm 11.13 answers.
    #[test]
    fn a_scope_can_have_its_own_registry() {
        let ids = ["semver", "@corp/tool", "@types/ms", "@types/node"];
        let args = scope_args(&words(&ids)).unwrap();
        assert_eq!(
            args[5..].join(" "),
            "config get @corp:registry @types:registry"
        );
        assert_eq!(scope_args(&words(&["semver"])), None);
        let said = "@corp:registry=http://npm.corp/x/\n@types:registry=undefined\n";
        let r = registries("https://registry.npmjs.org/\n", &ids, 0, said);
        assert_eq!(r.host("semver"), Some("registry.npmjs.org"));
        assert_eq!(r.host("@corp/tool"), Some("npm.corp"));
        assert_eq!(r.host("@types/ms"), Some("registry.npmjs.org"));
        // one scope alone: only its value
        let one = |said: &str| {
            let r = registries("https://registry.npmjs.org/", &["@corp/tool"], 0, said);
            r.host("@corp/tool").map(String::from)
        };
        assert_eq!(one("http://npm.corp/x/\n").as_deref(), Some("npm.corp"));
        assert_eq!(one("undefined\n").as_deref(), Some("registry.npmjs.org"));
        assert_eq!(one("").as_deref(), None);
    }

    /// npm refuses to tell an address with a password in it.
    #[test]
    fn a_registry_that_is_not_told_is_not_taken_for_the_usual_one() {
        let ids = ["semver", "@corp/tool", "@types/ms"];
        let r = registries("https://registry.npmjs.org/", &ids, 1, "");
        assert_eq!(r.host("semver"), Some("registry.npmjs.org"));
        assert_eq!(r.host("@corp/tool"), None);
        assert_eq!(r.host("@types/ms"), None);
        let mut r = Registries::default();
        r.read_common(Some(1), b"https://registry.npmjs.org/");
        assert_eq!(r.host("semver"), None);
        // a scope that was not asked about
        assert_eq!(r.host("@new/x"), None);
        // half an answer
        let r = registries("https://a/", &ids, 0, "@types:registry=undefined\n");
        assert_eq!(r.host("@corp/tool"), None);
        assert_eq!(r.host("@types/ms"), Some("a"));
    }

    #[test]
    fn who_is_asked_about_what() {
        let list = installed(LIST);
        let ids = ["@types/ms"];
        let r = registries("https://registry.npmjs.org/", &ids, 0, "http://npm.corp/\n");
        let q = questions(&list, &r);
        let hosts: Vec<_> = q
            .hosts
            .iter()
            .map(|(h, ids)| (h.as_str(), ids.join(" ")))
            .collect();
        assert_eq!(
            hosts,
            [
                ("npm.corp", "@types/ms".into()),
                ("registry.npmjs.org", "semver".to_string())
            ]
        );
        // the linked folder's name is the person's own
        assert_eq!(q.elsewhere, ["my-linked"]);
        assert!(q.unknown.is_empty());
        let q = questions(&list, &Registries::default());
        assert!(q.hosts.is_empty());
        assert_eq!(q.unknown, ["@types/ms", "semver"]);
    }

    #[test]
    fn the_search_sends_plain_words() {
        let asked = |text: &str| search_args(text).map(|a| a[9..].join(" "));
        assert_eq!(asked("  type  script "), Some("type script".into()));
        assert_eq!(asked("@types/ms 한글"), Some("@types/ms 한글".into()));
        assert_eq!(asked("--json -x"), Some("json x".into()));
        assert_eq!(asked("a&calc%PATH%\"^|b"), Some("a calc PATH b".into()));
        for none in ["", "  ", "--", "%&", "./."] {
            assert_eq!(asked(none), None, "{none}");
        }
        let found = br#"[
{"name":"semver","version":"7.8.6","description":"The semantic\u001b version parser"}
,
{"name":"@types/semver"},{"version":"1"}]"#;
        assert_eq!(
            parse_found(Some(0), found, b""),
            Ok(vec![
                ("semver".into(), "The semantic  version parser".into()),
                ("@types/semver".into(), String::new()),
            ])
        );
        assert_eq!(parse_found(Some(0), b"[]", b""), Ok(vec![]));
        assert!(parse_found(Some(1), REFUSED.as_bytes(), b"").is_err());
    }
}
