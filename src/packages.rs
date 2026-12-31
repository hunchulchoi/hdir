//! The packages window's model (HDIR-340, `docs/packages.md`): the packages
//! of a package manager (brew, apt, dnf, winget) as its own commands print them, and
//! those commands.
//!
//! Everything here is pure. Commands are full argv lists, the program first;
//! running them is [`crate::packages_run`]. What a package manager prints is
//! untrusted: [`valid_brew_name`] and its like are checked before a name
//! goes into a command, and a package whose name fails it is shown but never
//! acted on.

use std::collections::{HashMap, HashSet};

use serde_json::Value;

use crate::docker::clip;
use crate::i18n::t;
use crate::packages_py::Tool;
use crate::services::MISSING_CODE;

/// What a package is to its manager.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Kind {
    Formula,
    Cask,
    /// apt's and dnf's.
    System,
    Winget,
    Npm,
    Pipx,
    Uv,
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
    /// How many installed versions go by this `id` (dnf's kernels): a
    /// command naming it is about all of them.
    pub versions_of_id: usize,
    /// The person asked for it: it did not only come with another one. True
    /// where that is not known.
    pub requested: bool,
}

/// The list, and what is to be said about it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Listing {
    pub packages: Vec<Package>,
    pub notes: Vec<String>,
    /// The newer versions were all read. Without it, nothing marked newer is
    /// not "up to date".
    pub checked: bool,
    /// Something is locked or excluded that the answer about newer versions
    /// leaves out without naming it (dnf).
    pub held_back: bool,
    /// What is pinned could not all be read: a pinned one may not be marked
    /// (winget).
    pub pins_unread: bool,
    /// npm's folder and whom it asks.
    pub npm: Option<NpmSetup>,
}

/// Where npm's global packages are, and whom it asks about them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NpmSetup {
    /// Empty: not known.
    pub root: String,
    pub registries: crate::packages_npm::Registries,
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

/// A package manager.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Manager {
    Brew,
    Apt,
    Dnf,
    /// Only on this computer, never on a server.
    Winget,
    /// Its global packages only.
    Npm,
    /// Command line programs from PyPI.
    Pipx,
    /// The same with `uv tool`.
    Uv,
}

impl Manager {
    /// The name shown.
    pub fn name(self) -> &'static str {
        match self {
            Manager::Brew => "brew",
            Manager::Apt => "apt",
            Manager::Dnf => "dnf",
            Manager::Winget => "winget",
            Manager::Npm => "npm",
            Manager::Pipx => "pipx",
            Manager::Uv => "uv",
        }
    }

    /// pipx or uv, which have most in common.
    pub fn py(self) -> Option<Tool> {
        match self {
            Manager::Pipx => Some(Tool::Pipx),
            Manager::Uv => Some(Tool::Uv),
            _ => None,
        }
    }
}

/// The programs [`managers`] asks about, on a server too.
pub const PROGRAMS: [&str; 8] = [
    "brew",
    "apt-get",
    "dpkg-query",
    "dnf",
    "rpm",
    "npm",
    "pipx",
    "uv",
];

/// The managers that are there, `have` telling which programs are. The
/// first is the one to open with: brew on macOS, else the system's own; npm,
/// pipx and uv only where there is nothing else.
pub fn managers(have: impl Fn(&str) -> bool, macos: bool) -> Vec<Manager> {
    let apt = (have("apt-get") && have("dpkg-query")).then_some(Manager::Apt);
    let dnf = (have("dnf") && have("rpm")).then_some(Manager::Dnf);
    let mut found: Vec<Manager> = apt.into_iter().chain(dnf).collect();
    if have("brew") {
        let at = if macos { 0 } else { found.len() };
        found.insert(at, Manager::Brew);
    }
    if have("npm") {
        found.push(Manager::Npm);
    }
    let py = [("pipx", Manager::Pipx), ("uv", Manager::Uv)];
    found.extend(py.into_iter().filter(|(p, _)| have(p)).map(|(_, m)| m));
    found
}

/// The most lines of an output that are read.
pub const MAX_LINES: usize = 100_000;

/// The lines of an output, no more than [`MAX_LINES`].
pub(crate) fn lines(out: &[u8]) -> Vec<String> {
    let text = String::from_utf8_lossy(out);
    text.lines().take(MAX_LINES).map(str::to_string).collect()
}

/// `dpkg-query` for every package it knows of. A tab is in no field before
/// the description, which is last.
pub fn apt_installed_args() -> Vec<String> {
    words(&[
        "dpkg-query",
        "-W",
        "-f=${db:Status-Status}\\t${db:Status-Want}\\t${Package}\\t\
${Architecture}\\t${Version}\\t${binary:Summary}\\n",
    ])
}

/// Every installed package with a newer version, the held ones and those
/// needing others among them (`apt-get -s upgrade` leaves those out).
pub fn apt_upgradable_args() -> Vec<String> {
    words(&["apt", "list", "--upgradable"])
}

/// `rpm` for every installed package.
pub fn dnf_installed_args() -> Vec<String> {
    words(&[
        "rpm",
        "-qa",
        "--qf",
        "%{NAME}\\t%{EPOCH}\\t%{VERSION}\\t%{RELEASE}\\t%{ARCH}\\t%{SUMMARY}\\n",
    ])
}

/// The updates. dnf downloads the metadata that has expired first. `strict`:
/// a repository that cannot be read is a failure; without it dnf leaves one
/// marked `skip_if_unavailable` out and, with `-q`, says nothing. Never
/// `-y`: no key is imported unasked.
pub fn dnf_check_args(strict: bool) -> Vec<String> {
    let mut a = words(&["dnf", "-q"]);
    if strict {
        a.push("--setopt=*.skip_if_unavailable=False".into());
    }
    a.push("check-update".into());
    a
}

/// Whether `id` may go into an `apt-get` command: `name` or `name:arch`.
/// A last `-` would mean "remove this" to `apt-get install`.
pub fn valid_apt_name(id: &str) -> bool {
    let (name, arch) = match id.split_once(':') {
        Some((n, a)) => (n, Some(a)),
        None => (id, None),
    };
    // no `_`: apt reads a last `_`, `-` or `+` as what to do
    let part = |p: &str, others: &[u8]| {
        p.starts_with(|c: char| c.is_ascii_alphanumeric())
            && !p.ends_with('-')
            && p.bytes()
                .all(|b| b.is_ascii_alphanumeric() || others.contains(&b))
    };
    id.len() <= MAX_FIELD && part(name, b"+.-") && arch.is_none_or(|a| part(a, b"-"))
}

/// Whether `id` (`name.arch`) may go into a `dnf` command.
pub fn valid_dnf_name(id: &str) -> bool {
    id.len() <= MAX_FIELD
        && id.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"+._-".contains(&b))
}

/// The installed packages of the answer to [`apt_installed_args`].
pub fn parse_apt_installed(out: &[u8]) -> Result<Vec<Package>, PackagesError> {
    let lines = lines(out);
    let rows: Vec<[&str; 6]> = lines
        .iter()
        .filter_map(|l| {
            let mut f = l.splitn(6, '\t');
            Some([
                f.next()?,
                f.next()?,
                f.next()?,
                f.next()?,
                f.next()?,
                f.next()?,
            ])
        })
        .collect();
    // dpkg is always there, in the system's own architecture
    let native = rows
        .iter()
        .find(|r| r[0] == "installed" && r[2] == "dpkg")
        .map(|r| r[3]);
    let packages: Vec<Package> = rows
        .iter()
        // a trigger still to run is an installed package all the same, and a
        // half done one has files here
        .filter(|r| {
            matches!(r[0], "installed" | "triggers-pending" | "triggers-awaited")
                || UNFINISHED.contains(&r[0])
        })
        .filter(|r| !r[2].is_empty())
        .map(|&[_, want, name, arch, version, summary]| {
            let id = if arch == "all" || Some(arch) == native {
                name.to_string()
            } else {
                format!("{name}:{arch}")
            };
            Package {
                name: field(&id),
                id: field(&id),
                kind: Kind::System,
                installed: field(version),
                available: None,
                description: field(summary),
                pinned: want == "hold",
                usable: valid_apt_name(&id),
                versions_of_id: 1,
                requested: true,
            }
        })
        .collect();
    if packages.is_empty() {
        return Err(PackagesError::Unreadable);
    }
    Ok(packages)
}

/// `dpkg`'s states of a package whose installation or removal broke off.
const UNFINISHED: [&str; 3] = ["half-installed", "unpacked", "half-configured"];

/// How many packages of the answer to [`apt_installed_args`] are half done.
pub fn apt_unfinished(out: &[u8]) -> usize {
    let state = |l: &String| {
        l.split('\t')
            .next()
            .is_some_and(|s| UNFINISHED.contains(&s))
    };
    lines(out).iter().filter(|l| state(l)).count()
}

/// Mark the packages that the answer to [`apt_upgradable_args`] names:
/// `name/suites version arch [upgradable from: old]`. How many lines were
/// not understood or name nothing installed.
pub fn mark_apt_upgradable(packages: &mut [Package], out: &[u8]) -> usize {
    let at = by_id(packages);
    let mut unread = 0;
    for line in lines(out) {
        let line = line.trim();
        if line.is_empty() || line.starts_with("Listing") || line.starts_with("N:") {
            continue;
        }
        let found = line.split_once('/').and_then(|(name, rest)| {
            let mut w = rest.split_whitespace().skip(1);
            let (version, arch) = (w.next()?, w.next()?);
            if w.next() != Some("[upgradable") {
                return None;
            }
            // as `parse_apt_installed` names it
            let i = at.get(&format!("{name}:{arch}")).or_else(|| at.get(name))?;
            Some((*i.last()?, field(version)))
        });
        match found {
            Some((i, version)) => packages[i].available = Some(version),
            None => unread += 1,
        }
    }
    unread
}

/// Where each id is in the list.
fn by_id(packages: &[Package]) -> HashMap<String, Vec<usize>> {
    let mut at: HashMap<String, Vec<usize>> = HashMap::new();
    for (i, p) in packages.iter().enumerate() {
        at.entry(p.id.clone()).or_default().push(i);
    }
    at
}

/// The answer to [`dnf_installed_args`]. A package installed in several
/// versions (a kernel) is several rows.
pub fn parse_rpm_installed(out: &[u8]) -> Result<Vec<Package>, PackagesError> {
    let lines = lines(out);
    let rows: Vec<[&str; 6]> = lines
        .iter()
        .filter_map(|l| {
            let mut f = l.splitn(6, '\t');
            Some([
                f.next()?,
                f.next()?,
                f.next()?,
                f.next()?,
                f.next()?,
                f.next()?,
            ])
        })
        .collect();
    // rpm itself is of the system's own architecture
    let native = rows.iter().find(|r| r[0] == "rpm").map(|r| r[4]);
    let mut packages: Vec<Package> = rows
        .iter()
        // a signing key, not a package
        .filter(|r| !r[0].is_empty() && r[0] != "gpg-pubkey")
        .map(|&[name, epoch, version, release, arch, summary]| {
            let id = format!("{name}.{arch}");
            let shown = if arch == "noarch" || Some(arch) == native {
                name
            } else {
                &id
            };
            let epoch = match epoch {
                "(none)" | "0" => String::new(),
                e => format!("{e}:"),
            };
            Package {
                name: field(shown),
                id: field(&id),
                kind: Kind::System,
                installed: field(&format!("{epoch}{version}-{release}")),
                available: None,
                description: field(summary),
                pinned: false,
                usable: valid_dnf_name(&id),
                versions_of_id: 1,
                requested: true,
            }
        })
        .collect();
    for same in by_id(&packages).values() {
        for &i in same {
            packages[i].versions_of_id = same.len();
        }
    }
    if packages.is_empty() {
        return Err(PackagesError::Unreadable);
    }
    Ok(packages)
}

/// How the lines begin that dnf and subscription-manager are known to print
/// among the updates. Any other line that is no package makes the answer
/// incomplete.
const DNF_CHATTER: [&str; 8] = [
    "Updating Subscription Management repositories.",
    "Unable to read consumer identity",
    "Not root, Subscription Management repositories not updated",
    "This system is not registered",
    "Last metadata expiration check:",
    "Updating and loading repositories:",
    "Repositories loaded.",
    // dnf 4's note about a kernel
    "Security:",
];

/// The words of each entry of `dnf check-update`, a wrapped one joined; what
/// follows the updates and what is no package left out.
pub fn dnf_update_records(out: &[u8]) -> Vec<Vec<String>> {
    let mut records: Vec<Vec<String>> = Vec::new();
    for line in lines(out) {
        // what follows is what replaces what, not updates
        if line.to_ascii_lowercase().starts_with("obsoleting") {
            break;
        }
        // what is known to be no package; `Upgrades` is dnf5's heading
        if DNF_CHATTER.iter().any(|c| line.starts_with(c)) || line.trim() == "Upgrades" {
            continue;
        }
        let found = line.split_whitespace().map(str::to_string);
        match records.last_mut() {
            Some(last) if line.starts_with([' ', '\t']) => last.extend(found),
            _ if line.trim().is_empty() => {}
            _ => records.push(found.collect()),
        }
    }
    records
}

/// Mark the packages that `dnf check-update` names: `name.arch version
/// repository`, which may go on indented lines. How many of them were not
/// understood or name nothing installed.
pub fn mark_dnf_updates(packages: &mut [Package], out: &[u8]) -> usize {
    let records = dnf_update_records(out);
    let at = by_id(packages);
    let mut unread = 0;
    for r in records {
        let found = match r.as_slice() {
            [id, version, _repo] => at.get(id).map(|i| (i, field(version))),
            _ => None,
        };
        match found {
            // of several installed, the last is the newest install
            Some((i, version)) => {
                if let Some(&i) = i.last() {
                    packages[i].available = Some(version);
                }
            }
            None => unread += 1,
        }
    }
    unread
}

/// When apt's index was last asked for (`lists/partial` is touched by every
/// `apt-get update`, a failed one too), the time now, and the index files
/// that are there. Both times are the asked computer's.
const APT_INDEX_SCRIPT: &str = "stat -c %Y \"$1/var/lib/apt/lists/partial\" 2>/dev/null || echo; \
date +%s; exec apt-get indextargets --format '$(FILENAME)' 'Created-By: Packages'";

/// The probe of apt's index. `root` is empty but for tests.
pub fn apt_index_args(root: &str) -> Vec<String> {
    words(&["sh", "-c", APT_INDEX_SCRIPT, "sh", root])
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct AptIndex {
    /// No index was ever fetched: nothing can be newer.
    pub missing: bool,
    pub age_days: Option<u64>,
}

/// The answer to [`apt_index_args`].
pub fn parse_apt_index(out: &[u8]) -> Option<AptIndex> {
    let lines = lines(out);
    let [_, _, files @ ..] = lines.as_slice() else {
        return None;
    };
    Some(AptIndex {
        missing: files.iter().all(|f| f.trim().is_empty()),
        age_days: parse_age_days(out),
    })
}

/// The days between the first two lines, a time then and the time now, both
/// in seconds.
pub fn parse_age_days(out: &[u8]) -> Option<u64> {
    let lines = lines(out);
    let seconds = |i: usize| lines.get(i)?.trim().parse::<u64>().ok();
    Some(seconds(1)?.saturating_sub(seconds(0)?) / 86_400)
}

/// Where Homebrew itself is.
pub fn brew_repository_args() -> Vec<String> {
    words(&["brew", "--repository"])
}

/// When `brew update` last looked (it touches `FETCH_HEAD` each time, with
/// nothing new too), and the time now.
pub fn brew_fetched_args(repository: &str) -> Vec<String> {
    let script = "date -r \"$1/.git/FETCH_HEAD\" +%s && date +%s";
    words(&["sh", "-c", script, "sh", repository])
}

/// Whether dnf has version locks (dnf 4's list, dnf5's file) or `exclude=`
/// lines, which `check-update` does not name what they hold back, and which
/// of those files are there but cannot be read.
const DNF_HOLDS_SCRIPT: &str = "for f in \"$1/etc/dnf\" \"$1/etc/dnf/plugins\" \\
\"$1/etc/dnf/plugins/versionlock.list\" \"$1/etc/dnf/versionlock.toml\" \\
\"$1/etc/dnf/dnf.conf\" \"$1/etc/yum.repos.d\" \"$1\"/etc/yum.repos.d/*.repo; do \\
if [ -e \"$f\" ]; then if [ ! -r \"$f\" ] || { [ -d \"$f\" ] && [ ! -x \"$f\" ]; }; \\
then echo \"unreadable $f\"; fi; fi; done; \\
cat \"$1/etc/dnf/plugins/versionlock.list\" \
\"$1/etc/dnf/versionlock.toml\" 2>/dev/null \
| grep -qvE '^[[:space:]]*(#|$|version[[:space:]]*=)' && echo locked; \
grep -qsE '^[[:space:]]*(exclude|excludepkgs)[[:space:]]*=[[:space:]]*[^[:space:]]' \
\"$1/etc/dnf/dnf.conf\" \"$1\"/etc/yum.repos.d/*.repo && echo excluded; exit 0";

/// The probe of dnf's holds. `root` is empty but for tests.
pub fn dnf_holds_args(root: &str) -> Vec<String> {
    words(&["sh", "-c", DNF_HOLDS_SCRIPT, "sh", root])
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct DnfHolds {
    pub locked: bool,
    pub excluded: bool,
    pub unreadable: Vec<String>,
}

/// The answer to [`dnf_holds_args`].
pub fn parse_dnf_holds(out: &[u8]) -> DnfHolds {
    let said = lines(out);
    let has = |w: &str| said.iter().any(|l| l == w);
    DnfHolds {
        locked: has("locked"),
        excluded: has("excluded"),
        unreadable: said
            .iter()
            .filter_map(|l| l.strip_prefix("unreadable ").map(field))
            .collect(),
    }
}

/// Whether `id` may go into a `brew` command: `name` or `user/tap/name`, of
/// `[A-Za-z0-9@+._-]`, no part starting with `-` (an option) or `.` (a path),
/// and not ending in `.rb` (brew takes that for a file).
pub fn valid_brew_name(id: &str) -> bool {
    let part = |p: &str| {
        !p.is_empty()
            && !p.starts_with(['-', '.'])
            && p.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"@+._-".contains(&b))
    };
    id.len() <= MAX_FIELD
        && !id.to_ascii_lowercase().ends_with(".rb")
        && matches!(id.split('/').count(), 1 | 3)
        && id.split('/').all(part)
}

pub(crate) fn words(a: &[&str]) -> Vec<String> {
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

/// A field as it is shown: cut, its control characters (a terminal would
/// obey them) made spaces.
pub(crate) fn field(s: &str) -> String {
    let plain: String = s
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    clip(&plain, MAX_FIELD)
}

fn text(v: &Value) -> String {
    field(v.as_str().unwrap_or(""))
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
                Kind::Cask => ("token", "full_token", text(&v["installed"])),
                _ => ("name", "full_name", formula_version(v)),
            };
            let name = text(&v[name]);
            // checked uncut: a cut name is another package's
            let id = v[full].as_str().unwrap_or("");
            if name.is_empty() {
                continue;
            }
            // (not said: asked for, so that nothing hides by mistake)
            let asked = |v: &Value| v["installed_on_request"].as_bool().unwrap_or(true);
            let requested = match v["installed"].as_array() {
                Some(kegs) if !kegs.is_empty() => kegs.iter().any(asked),
                _ => asked(v),
            };
            packages.push(Package {
                name,
                id: field(id),
                kind,
                installed,
                available: None,
                description: text(&v["desc"]),
                pinned: v["pinned"].as_bool().unwrap_or(false),
                usable: valid_brew_name(id),
                versions_of_id: 1,
                requested,
            });
        }
    }
    Ok(packages)
}

/// Mark the packages that the answer to [`brew_outdated_args`] names. How
/// many it names by a short name that several have, which are not marked. On
/// an error nothing is marked.
pub fn mark_brew_outdated(packages: &mut [Package], out: &[u8]) -> Result<usize, PackagesError> {
    let mut unclear = 0;
    for (kind, list) in brew_lists(out)? {
        for v in &list {
            let (name, newer) = (text(&v["name"]), text(&v["current_version"]));
            if name.is_empty() || newer.is_empty() {
                continue;
            }
            // by the full name, else by the short one if only one has it
            let of_kind = || packages.iter().enumerate().filter(|(_, p)| p.kind == kind);
            let found = of_kind().find(|(_, p)| p.id == name).or_else(|| {
                let mut short = of_kind().filter(|(_, p)| p.name == name);
                short.next().filter(|_| short.next().is_none())
            });
            let Some(i) = found.map(|(i, _)| i) else {
                unclear += usize::from(of_kind().filter(|(_, p)| p.name == name).count() > 1);
                continue;
            };
            let p = &mut packages[i];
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
    Ok(unclear)
}

/// `apt-mark`: the names of what was not only pulled in.
pub fn apt_manual_args() -> Vec<String> {
    words(&["apt-mark", "showmanual"])
}

/// dnf's same answer.
pub fn dnf_userinstalled_args() -> Vec<String> {
    words(&[
        "dnf",
        "-q",
        "--disablerepo=*",
        "repoquery",
        "--userinstalled",
        "--qf",
        "%{name}.%{arch}\n",
    ])
}

/// Mark from such a list of names what the person asked for. `false`: it
/// names none of the packages, and all stay as they were.
pub fn mark_requested(packages: &mut [Package], out: &[u8]) -> bool {
    let lines = lines(out);
    let asked: HashSet<&str> = lines.iter().map(|l| l.trim()).collect();
    if !packages.is_empty() && !packages.iter().any(|p| asked.contains(p.id.as_str())) {
        return false;
    }
    for p in packages {
        p.requested = asked.contains(p.id.as_str());
    }
    true
}

/// The ones with a newer version first, then by name.
pub fn sort(packages: &mut [Package]) {
    packages.sort_by(|a, b| {
        let key = |p: &Package| (p.available.is_none(), p.name.to_lowercase(), p.kind);
        key(a).cmp(&key(b))
    });
}

/// What a finished command that failed means: the first `Error:` line (apt:
/// `E:`), else the first line that is no warning.
pub fn classify(code: Option<i32>, stderr: &str) -> PackagesError {
    if code == Some(MISSING_CODE) {
        return PackagesError::Missing;
    }
    let lines = || stderr.lines().map(str::trim).filter(|l| !l.is_empty());
    let said = lines()
        .find(|l| l.starts_with("Error:") || l.starts_with("E:"))
        .or_else(|| lines().find(|l| !l.starts_with("WARNING:")))
        .or_else(|| lines().next());
    PackagesError::Other(match (said, code) {
        (Some(l), _) => field(l),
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
            "evil.rb",
            "u/t/evil.RB",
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

    #[test]
    fn managers_are_found_by_their_programs_the_systems_own_first() {
        let have = |l: &'static [&'static str]| move |p: &str| l.contains(&p);
        let all = &["brew", "apt-get", "dpkg-query", "dnf", "rpm"];
        use Manager::{Apt, Brew, Dnf, Npm, Pipx, Uv};
        assert_eq!(managers(have(all), true), [Brew, Apt, Dnf]);
        assert_eq!(managers(have(all), false), [Apt, Dnf, Brew]);
        // half of a manager is none
        assert_eq!(managers(have(&["apt-get", "rpm"]), false), []);
        assert_eq!(managers(have(&["dpkg-query", "dnf"]), false), []);
        assert_eq!([Brew, Apt, Dnf].map(Manager::name), ["brew", "apt", "dnf"]);
        assert_eq!(managers(have(&["npm", "brew"]), true), [Brew, Npm]);
        assert_eq!(managers(have(&["npm", "brew"]), false), [Brew, Npm]);
        assert_eq!(managers(have(&["npm"]), false), [Npm]);
        assert_eq!(
            managers(have(&["uv", "pipx", "npm", "brew"]), true),
            [Brew, Npm, Pipx, Uv]
        );
        assert_eq!(managers(have(&["uv"]), false), [Uv]);
    }

    #[test]
    fn apt_and_dnf_are_asked_without_questions() {
        assert_eq!(
            apt_installed_args(),
            [
                "dpkg-query",
                "-W",
                "-f=${db:Status-Status}\\t${db:Status-Want}\\t${Package}\\t\
${Architecture}\\t${Version}\\t${binary:Summary}\\n"
            ]
        );
        assert_eq!(apt_upgradable_args(), ["apt", "list", "--upgradable"]);
        assert_eq!(
            dnf_installed_args(),
            [
                "rpm",
                "-qa",
                "--qf",
                "%{NAME}\\t%{EPOCH}\\t%{VERSION}\\t%{RELEASE}\\t%{ARCH}\\t%{SUMMARY}\\n"
            ]
        );
        assert_eq!(dnf_check_args(false), ["dnf", "-q", "check-update"]);
        assert_eq!(
            dnf_check_args(true),
            [
                "dnf",
                "-q",
                "--setopt=*.skip_if_unavailable=False",
                "check-update"
            ]
        );
    }

    /// `dpkg-query` as Ubuntu 24.04 prints it (arm64, with i386 added).
    pub(crate) const DPKG: &str = "\
installed\tinstall\tdpkg\tarm64\t1.22.6ubuntu6.7\tDebian package management system
installed\tinstall\tadduser\tall\t3.137ubuntu1\tadd and remove users and groups
installed\tinstall\tlibc6\tarm64\t2.39-0ubuntu8.13\tGNU C Library: Shared libraries
installed\tinstall\tlibc6\ti386\t2.39-0ubuntu8.13\tGNU C Library: Shared libraries
installed\thold\theld\tall\t1.0\ta held\tpackage
config-files\tdeinstall\tgone\tall\t1.0\tremoved
not-installed\tunknown\tnever\t\t\t
triggers-pending\tinstall\tman-db\tarm64\t2.12\tmanual
";

    /// `apt list --upgradable` of apt 2.8.
    pub(crate) const APT_LIST: &str = "\
Listing...
held/unknown 2.0 all [upgradable from: 1.0]
libc6/noble-updates,noble-security 2.39-0ubuntu8.14 i386 [upgradable from: 2.39-0ubuntu8.13]
adduser/noble-updates 1:3.138 all [upgradable from: 3.137ubuntu1]
";

    fn ids(l: &[Package]) -> Vec<&str> {
        l.iter().map(|p| p.id.as_str()).collect()
    }

    #[test]
    fn dpkg_s_installed_packages_are_read_with_their_architecture() {
        let l = parse_apt_installed(DPKG.as_bytes()).unwrap();
        assert_eq!(
            ids(&l),
            ["dpkg", "adduser", "libc6", "libc6:i386", "held", "man-db"],
            "removed ones are not installed"
        );
        let p = named(&l, "libc6:i386");
        assert_eq!(
            (p.kind, p.installed.as_str()),
            (Kind::System, "2.39-0ubuntu8.13")
        );
        assert!(p.usable && !p.pinned && p.available.is_none());
        let h = named(&l, "held");
        assert!(h.pinned);
        assert_eq!(h.description, "a held package", "a tab in it is no field");
    }

    #[test]
    fn without_the_native_architecture_every_name_says_its_own() {
        let l = parse_apt_installed(b"installed\tinstall\tx\tarm64\t1\td\n").unwrap();
        assert_eq!(ids(&l), ["x:arm64"]);
    }

    #[test]
    fn apt_s_newer_versions_are_marked_by_name_and_architecture() {
        let mut l = parse_apt_installed(DPKG.as_bytes()).unwrap();
        assert_eq!(mark_apt_upgradable(&mut l, APT_LIST.as_bytes()), 0);
        assert_eq!(named(&l, "held").available.as_deref(), Some("2.0"));
        assert_eq!(named(&l, "adduser").available.as_deref(), Some("1:3.138"));
        assert_eq!(
            named(&l, "libc6:i386").available.as_deref(),
            Some("2.39-0ubuntu8.14")
        );
        assert_eq!(named(&l, "libc6").available, None);
    }

    #[test]
    fn a_line_of_apt_that_is_not_understood_or_matched_is_counted() {
        let mut l = parse_apt_installed(DPKG.as_bytes()).unwrap();
        let out = "Listing...\n\nN: There is 1 additional version\nsomething new\n\
nobody/x 2 all [upgradable from: 1]\n";
        assert_eq!(mark_apt_upgradable(&mut l, out.as_bytes()), 2);
    }

    /// `rpm -qa` as Rocky 9 prints it, a second architecture and kernel added.
    pub(crate) const RPM: &str = "\
rpm\t(none)\t4.16.1.3\t45.el9\taarch64\tThe RPM package management system
tzdata\t(none)\t2026f\t1.el9_8\tnoarch\tTimezone data
openssl\t1\t3.5.1\t1.el9\taarch64\tUtilities
glibc\t0\t2.34\t200.el9\ti686\tThe GNU libc libraries
kernel\t(none)\t5.14.0\t1.el9\taarch64\tThe Linux kernel
kernel\t(none)\t5.14.0\t2.el9\taarch64\tThe Linux kernel
gpg-pubkey\t(none)\t350d275d\t6279464b\t(none)\tRocky release key
";

    /// `dnf -q check-update` of dnf 4, with a wrapped name.
    pub(crate) const CHECK: &str = "
openssl.aarch64                      1:3.5.10-1.el9_9                 baseos   
python3-a-very-long-name.noarch
                                     2.0-1                            appstream
glibc.i686                           2.34-290.el9_9.3
                                                                      baseos
kernel.aarch64                       5.14.0-3.el9                     baseos
Security: kernel-core-5.14.0-3.el9.aarch64 is an installed security update
Security: kernel-core-5.14.0-1.el9.aarch64 is the currently running version
Obsoleting Packages
tzdata.noarch                        9.9-1                            baseos
    tzdata.noarch                    2026f-1.el9_8                    @System
";

    #[test]
    fn rpm_s_packages_are_read_with_epoch_and_architecture() {
        let l = parse_rpm_installed(RPM.as_bytes()).unwrap();
        assert_eq!(
            ids(&l),
            [
                "rpm.aarch64",
                "tzdata.noarch",
                "openssl.aarch64",
                "glibc.i686",
                "kernel.aarch64",
                "kernel.aarch64"
            ]
        );
        assert_eq!(named(&l, "openssl").installed, "1:3.5.1-1.el9");
        assert_eq!(named(&l, "tzdata").installed, "2026f-1.el9_8");
        let g = named(&l, "glibc.i686");
        assert_eq!(g.installed, "2.34-200.el9", "epoch 0 is not shown");
        assert_eq!((g.kind, g.usable), (Kind::System, true));
    }

    #[test]
    fn dnf_s_updates_are_read_wrapped_or_not_and_obsoletes_are_left_out() {
        let mut l = parse_rpm_installed(RPM.as_bytes()).unwrap();
        // the long name is installed by nobody
        assert_eq!(mark_dnf_updates(&mut l, CHECK.as_bytes()), 1);
        assert_eq!(
            named(&l, "openssl").available.as_deref(),
            Some("1:3.5.10-1.el9_9")
        );
        assert_eq!(
            named(&l, "glibc.i686").available.as_deref(),
            Some("2.34-290.el9_9.3")
        );
        assert_eq!(named(&l, "tzdata").available, None);
        // one update, however many kernels are installed: the last one's
        let kernels: Vec<_> = l.iter().filter(|p| p.name == "kernel").collect();
        assert_eq!(kernels[0].available, None);
        assert_eq!(kernels[1].available.as_deref(), Some("5.14.0-3.el9"));
    }

    #[test]
    fn dnf5_s_headings_are_no_packages() {
        let mut l = parse_rpm_installed(RPM.as_bytes()).unwrap();
        let out = "Upgrades\nopenssl.aarch64 1:4.0-1 updates\nObsoleting packages\n\
tzdata.noarch 9-1 updates\n";
        assert_eq!(mark_dnf_updates(&mut l, out.as_bytes()), 0);
        assert!(named(&l, "openssl").available.is_some());
        assert_eq!(named(&l, "tzdata").available, None);
    }

    #[test]
    fn what_dnf_says_that_is_no_package_is_counted() {
        let mut l = parse_rpm_installed(RPM.as_bytes()).unwrap();
        let out = "Updating Subscription Management repositories.\nopenssl.aarch64 1:4.0-1\n";
        assert_eq!(mark_dnf_updates(&mut l, out.as_bytes()), 1);
        assert!(l.iter().all(|p| p.available.is_none()));
    }

    #[test]
    fn what_dnf_is_known_to_say_besides_is_not_counted() {
        for said in [
            "Updating Subscription Management repositories.",
            "Unable to read consumer identity",
            "Not root, Subscription Management repositories not updated",
            "This system is not registered with an entitlement server. You can use subscription-manager to register.",
            "This system is not registered to Red Hat Subscription Management.",
            "Last metadata expiration check: 0:00:25 ago on Thu Dec 24 06:10:17 2026.",
            "Updating and loading repositories:",
            "Repositories loaded.",
        ] {
            let mut l = parse_rpm_installed(RPM.as_bytes()).unwrap();
            let out = format!("{said}\n\nopenssl.aarch64 1:4.0-1 updates\n");
            assert_eq!(mark_dnf_updates(&mut l, out.as_bytes()), 0, "{said}");
            assert!(named(&l, "openssl").available.is_some());
        }
        // only as it begins
        let mut l = parse_rpm_installed(RPM.as_bytes()).unwrap();
        let out = b"Warning: Repositories loaded.\nsomething else\n";
        assert_eq!(mark_dnf_updates(&mut l, out), 2);
    }

    #[test]
    fn output_of_dpkg_or_rpm_without_a_package_is_unreadable() {
        for bad in ["", "dpkg-query: error: x\n", "a\tb\n"] {
            assert_eq!(
                parse_apt_installed(bad.as_bytes()),
                Err(PackagesError::Unreadable),
                "{bad}"
            );
            assert_eq!(
                parse_rpm_installed(bad.as_bytes()),
                Err(PackagesError::Unreadable),
                "{bad}"
            );
        }
    }

    #[test]
    fn names_of_apt_and_dnf_that_are_safe_in_a_command() {
        for ok in [
            "a",
            "g++",
            "g++:i386",
            "libc6:i386",
            "libstdc++6",
            "0ad",
            "x.y-z",
        ] {
            assert!(valid_apt_name(ok), "{ok}");
        }
        // apt-get reads a last `-` as "remove this"
        for bad in [
            "", "-o", "a-", "a-:i386", "a:", ":i386", "a:b:c", "a b", "a;b", "a=1", "a/b", "a*",
            "./a.deb", ".a", "+a", "한글", "a_", "a_b", "a:b-", "a:-b", "a:-", "a:b_", "a-:b",
        ] {
            assert!(!valid_apt_name(bad), "{bad}");
        }
        for ok in ["bash.aarch64", "gtk+.noarch", "A_b-c.x86_64"] {
            assert!(valid_dnf_name(ok), "{ok}");
        }
        for bad in [
            "", "-y", "a b", "a;b", "a*", "/a", "a:1", ".a", "@g", "$(x)",
        ] {
            assert!(!valid_dnf_name(bad), "{bad}");
        }
        assert!(!valid_apt_name(&"a".repeat(MAX_FIELD + 1)));
        assert!(!valid_dnf_name(&"a".repeat(MAX_FIELD + 1)));
    }

    #[test]
    fn control_characters_are_taken_out_and_unsafe_names_stay_unusable() {
        let l =
            parse_apt_installed(b"installed\tinstall\ta\x1b[2J\tall\t1\td\x07\x1b]0;x\n").unwrap();
        assert!(!l[0].usable);
        for f in [&l[0].name, &l[0].id, &l[0].description] {
            assert!(!f.chars().any(char::is_control), "{f:?}");
        }
        let l = parse_rpm_installed(b"-y\t(none)\t1\t1\tnoarch\td\x1b\n").unwrap();
        assert!(!l[0].usable);
        assert!(!l[0].description.contains('\x1b'));
    }

    #[test]
    fn no_more_lines_than_the_cap_are_read() {
        let out = "installed\tinstall\ta\tall\t1\td\n".repeat(MAX_LINES + 5);
        assert_eq!(
            parse_apt_installed(out.as_bytes()).unwrap().len(),
            MAX_LINES
        );
    }

    #[test]
    fn apt_s_error_is_said_not_its_warning() {
        let err = "\nWARNING: apt does not have a stable CLI interface.\n\nE: Malformed entry\n";
        assert_eq!(
            classify(Some(100), err),
            PackagesError::Other("E: Malformed entry".into())
        );
        assert_eq!(
            classify(Some(1), "\nWARNING: apt x\nboom\n"),
            PackagesError::Other("boom".into())
        );
    }

    #[test]
    fn a_half_done_package_is_shown_and_counted() {
        let out = "installed\tinstall\tdpkg\tarm64\t1\td
half-installed\tinstall\ta\tall\t1\td
unpacked\tinstall\tb\tall\t1\td
half-configured\tdeinstall\tc\tall\t1\td
config-files\tdeinstall\tgone\tall\t1\td
triggers-pending\tinstall\tt\tall\t1\td
";
        let l = parse_apt_installed(out.as_bytes()).unwrap();
        assert_eq!(ids(&l), ["dpkg", "a", "b", "c", "t"]);
        assert_eq!(apt_unfinished(out.as_bytes()), 3);
    }

    #[test]
    fn several_installed_versions_of_one_id_are_told() {
        let l = parse_rpm_installed(RPM.as_bytes()).unwrap();
        for p in &l {
            let want = if p.name == "kernel" { 2 } else { 1 };
            assert_eq!(p.versions_of_id, want, "{}", p.id);
        }
        let l = parse_apt_installed(DPKG.as_bytes()).unwrap();
        assert!(l.iter().all(|p| p.versions_of_id == 1));
    }

    fn brew_of(formulae: &[&str]) -> Vec<Package> {
        let one = |full: &&str| {
            let name = full.rsplit('/').next().unwrap();
            format!(r#"{{"name":"{name}","full_name":"{full}","linked_keg":"1"}}"#)
        };
        let list: Vec<String> = formulae.iter().map(one).collect();
        let out = format!(r#"{{"formulae":[{}],"casks":[]}}"#, list.join(","));
        parse_brew_installed(out.as_bytes()).unwrap()
    }

    #[test]
    fn brew_marks_by_full_name_first_and_by_short_name_only_when_it_is_one() {
        let marked = |named: &str| {
            let mut l = brew_of(&["a/tap/x", "b/tap/x", "x"]);
            let out = format!(
                r#"{{"formulae":[{{"name":"{named}","current_version":"2"}}],"casks":[]}}"#
            );
            mark_brew_outdated(&mut l, out.as_bytes()).unwrap();
            l.iter()
                .filter(|p| p.available.is_some())
                .map(|p| p.id.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(marked("b/tap/x"), ["b/tap/x"]);
        assert_eq!(marked("x"), ["x"], "the full name of one of them");
        let mut l = brew_of(&["a/tap/y", "b/tap/y"]);
        let out = br#"{"formulae":[{"name":"y","current_version":"2"}],"casks":[]}"#;
        assert_eq!(mark_brew_outdated(&mut l, out), Ok(1), "which one?");
        assert!(l.iter().all(|p| p.available.is_none()));
    }

    #[test]
    fn apt_s_index_is_told_missing_or_old() {
        let day = 86_400;
        let file = "/var/lib/apt/lists/x_Packages.lz4\n";
        let read = |out: String| parse_apt_index(out.as_bytes());
        let none = read(format!("1000\n{}\n", 1000 + day)).unwrap();
        assert_eq!((none.missing, none.age_days), (true, Some(1)));
        let there = read(format!("1000\n{}\n{file}", 1000 + 9 * day + 5)).unwrap();
        assert_eq!((there.missing, there.age_days), (false, Some(9)));
        // no folder to tell the age by
        let unknown = read(format!("\n5000\n{file}")).unwrap();
        assert_eq!((unknown.missing, unknown.age_days), (false, None));
        // cut short: nothing is told of the index
        assert_eq!(read("5000\n".into()), None);
    }

    #[test]
    fn dnf_s_holds_are_read() {
        let h = |s: &str| parse_dnf_holds(s.as_bytes());
        assert_eq!(h(""), DnfHolds::default());
        assert!(h("locked\n").locked && !h("locked\n").excluded);
        assert!(h("excluded\n").excluded);
    }

    #[cfg(unix)]
    fn sh(argv: &[String], path: &std::path::Path) -> (Option<i32>, String) {
        assert_eq!(argv[0], "sh");
        let o = std::process::Command::new("/bin/sh")
            .args(&argv[1..])
            .env_clear()
            .env("PATH", path)
            .output()
            .unwrap();
        (o.status.code(), String::from_utf8_lossy(&o.stdout).into())
    }

    #[cfg(unix)]
    fn put(root: &std::path::Path, file: &str, body: &str) {
        let p = root.join(file);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, body).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn dnf_s_locks_and_excludes_are_found_in_its_files() {
        let holds = |files: &[(&str, &str)]| {
            let root = tempfile::tempdir().unwrap();
            let dir = root.path().join("a 'b 한");
            std::fs::create_dir_all(&dir).unwrap();
            for (f, body) in files {
                put(&dir, f, body);
            }
            // grep and cat of this computer
            let (code, out) = sh(
                &dnf_holds_args(dir.to_str().unwrap()),
                std::path::Path::new("/usr/bin:/bin"),
            );
            assert_eq!(code, Some(0));
            parse_dnf_holds(out.as_bytes())
        };
        assert_eq!(holds(&[]), DnfHolds::default());
        let empty = [
            ("etc/dnf/plugins/versionlock.list", "\n# Added lock\n"),
            ("etc/dnf/versionlock.toml", "version = \"1.0\"\n"),
            ("etc/dnf/dnf.conf", "[main]\n#exclude=x\nexclude=\n"),
        ];
        assert_eq!(holds(&empty), DnfHolds::default());
        for f in [
            ("etc/dnf/plugins/versionlock.list", "bash-0:5.1-1.el9.*\n"),
            (
                "etc/dnf/versionlock.toml",
                "version = \"1.0\"\n[[packages]]\n",
            ),
        ] {
            assert!(holds(&[f]).locked, "{}", f.0);
        }
        for f in [
            ("etc/dnf/dnf.conf", "[main]\nexclude=glib2*\n"),
            ("etc/yum.repos.d/r.repo", "[r]\n excludepkgs = kernel*\n"),
        ] {
            let h = holds(&[f]);
            assert!(h.excluded && !h.locked, "{}", f.0);
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_file_of_dnf_s_holds_that_cannot_be_read_is_named() {
        use std::os::unix::fs::PermissionsExt;
        let lock = "etc/dnf/plugins/versionlock.list";
        for closed in [
            lock,
            "etc/dnf/dnf.conf",
            "etc/yum.repos.d",
            "etc/dnf/plugins",
        ] {
            let root = tempfile::tempdir().unwrap();
            put(root.path(), lock, "");
            put(root.path(), "etc/dnf/dnf.conf", "[main]\n");
            put(root.path(), "etc/yum.repos.d/r.repo", "[r]\n");
            let p = root.path().join(closed);
            let mode = |m| std::fs::set_permissions(&p, std::fs::Permissions::from_mode(m));
            mode(0o000).unwrap();
            // root reads it anyway: nothing to test
            let denied = std::fs::read_dir(&p).is_err() && std::fs::File::open(&p).is_err()
                || p.is_dir() && std::fs::read_dir(&p).is_err();
            let (code, out) = sh(
                &dnf_holds_args(root.path().to_str().unwrap()),
                std::path::Path::new("/usr/bin:/bin"),
            );
            mode(0o755).unwrap();
            if !denied {
                return;
            }
            assert_eq!(code, Some(0));
            let h = parse_dnf_holds(out.as_bytes());
            assert_eq!(h.unreadable, [p.to_str().unwrap()], "{closed}");
        }
    }

    #[test]
    fn brew_s_last_fetch_is_asked_of_its_repository() {
        assert_eq!(brew_repository_args(), ["brew", "--repository"]);
        assert_eq!(parse_age_days(b"100\n864100\n"), Some(10));
        assert_eq!(parse_age_days(b"\n864100\n"), None);
        assert_eq!(parse_age_days(b""), None);
    }

    #[cfg(unix)]
    #[test]
    fn brew_s_fetch_time_is_the_fetch_head_s() {
        let root = tempfile::tempdir().unwrap();
        let repo = root.path().join("a 'b 한");
        let ask = |repo: &std::path::Path| {
            sh(
                &brew_fetched_args(repo.to_str().unwrap()),
                std::path::Path::new("/usr/bin:/bin"),
            )
        };
        assert_ne!(ask(&repo).0, Some(0), "never fetched: unknown");
        put(&repo, ".git/FETCH_HEAD", "x");
        let (code, out) = ask(&repo);
        assert_eq!(code, Some(0));
        assert_eq!(parse_age_days(out.as_bytes()), Some(0), "{out}");
    }

    #[cfg(unix)]
    #[test]
    fn apt_s_index_is_asked_about_in_one_command() {
        let d = tempfile::tempdir().unwrap();
        for (name, body) in [
            ("stat", r#"printf '%s\n' "$3" >&2; echo 100"#),
            ("date", "echo 200"),
            ("apt-get", r#"printf '%s|' "$@""#),
        ] {
            let p = d.path().join(name);
            crate::testutil::write_script(&p, &format!("#!/bin/sh\n{body}\n"));
        }
        let (code, out) = sh(&apt_index_args(""), d.path());
        assert_eq!(code, Some(0));
        assert_eq!(
            out,
            "100\n200\nindextargets|--format|$(FILENAME)|Created-By: Packages|"
        );
    }

    #[test]
    fn brew_marks_what_was_only_pulled_in() {
        let json = br#"{"formulae":[
          {"name":"asked","installed":[{"version":"1","installed_on_request":true}]},
          {"name":"pulled","installed":[{"version":"1","installed_on_request":false}]},
          {"name":"once","installed":[{"version":"1","installed_on_request":false},
            {"version":"2","installed_on_request":true}]},
          {"name":"old","installed":[{"version":"1"}]}],
         "casks":[{"token":"app","installed":"1"}]}"#;
        let got: Vec<(String, bool)> = parse_brew_installed(json)
            .unwrap()
            .into_iter()
            .map(|p| (p.name, p.requested))
            .collect();
        let want = [
            ("asked", true),
            ("pulled", false),
            ("once", true),
            ("old", true),
            ("app", true),
        ];
        assert_eq!(got, want.map(|(n, r)| (n.to_string(), r)));
    }

    #[test]
    fn a_list_of_names_marks_the_asked_for() {
        let dpkg = "installed\tinstall\tdpkg\tamd64\t1\tdpkg\n\
                    installed\tinstall\tvim\tamd64\t9\teditor\n\
                    installed\tinstall\tlibc6\ti386\t2\tlibc\n";
        let asked = |out: &[u8]| {
            let mut all = parse_apt_installed(dpkg.as_bytes()).unwrap();
            let known = mark_requested(&mut all, out);
            let ids: Vec<String> = (all.into_iter())
                .filter(|p| p.requested)
                .map(|p| p.id)
                .collect();
            (known, ids)
        };
        let want = |ids: &[&str]| ids.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(
            asked(b"vim\nlibc6:i386\n"),
            (true, want(&["vim", "libc6:i386"]))
        );
        // dnf5 and dnf4 end their lines differently
        assert_eq!(asked(b"\nvim\n\n"), (true, want(&["vim"])));
        // nothing usable: nothing is hidden
        let all = want(&["dpkg", "vim", "libc6:i386"]);
        assert_eq!(asked(b""), (false, all.clone()));
        assert_eq!(asked(b"Error: no such thing\n"), (false, all));
        assert_eq!(apt_manual_args(), ["apt-mark", "showmanual"]);
        assert_eq!(
            dnf_userinstalled_args(),
            [
                "dnf",
                "-q",
                "--disablerepo=*",
                "repoquery",
                "--userinstalled",
                "--qf",
                "%{name}.%{arch}\n"
            ]
        );
    }
}
