//! The commands that change packages (HDIR-340, `docs/packages.md` §3).
//! Everything here is pure: the window shows the commands, asks, and runs
//! them on the terminal.

use std::collections::HashSet;
use std::ffi::OsString;

use crate::i18n::t;
use crate::packages::{
    Kind, Listing, Manager, Package, field, lines, valid_apt_name, valid_brew_name, valid_dnf_name,
    words,
};
use crate::packages_npm;
use crate::packages_py;
use crate::packages_winget::{UNKNOWN_VERSION, valid_id};

/// What the person asked for. The packages are those of the list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    Upgrade(Vec<Package>),
    /// Given the whole list.
    UpgradeAll(Listing),
    Remove(Vec<Package>),
    Install(Vec<Package>),
    Refresh,
}

/// The commands of a [`Change`], and what is to be told before running them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Steps {
    /// Full argv lists, one after the other. May be empty: nothing is left.
    pub commands: Vec<Vec<String>>,
    /// hdir has a newer version that no command installs: the update
    /// function does.
    pub hdir: bool,
    /// Held at their version and so left out.
    pub pinned: Vec<String>,
    /// Names that may not go into a command, left out of an upgrade of all.
    pub unusable: Vec<String>,
    /// An upgrade of all with nothing marked newer: no command.
    pub nothing_outdated: bool,
    /// An upgrade of all of a list whose newer versions were not all read:
    /// there may be more.
    pub unchecked: bool,
    /// An upgrade of all where locked packages may have newer versions that
    /// are not listed.
    pub held_back: bool,
    /// Left out of an upgrade of all, as winget does it: the version that is
    /// installed is not known.
    pub unknown: Vec<String>,
    /// An upgrade of all in which something may be pinned.
    pub pins_unread: bool,
}

/// What else a change takes away, as the manager's own dry run says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AlsoRemoved {
    /// These besides what was chosen (none: nothing else).
    Names(Vec<String>),
    /// The dry run did not tell, and why: not "nothing else".
    Unknown(String),
    /// There is no dry run for this change: the manager's question shows it.
    NotAsked,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refused {
    /// Nothing was chosen.
    Nothing,
    /// A name that may not go into a command.
    Unusable(String),
    /// Removing hdir itself.
    Hdir(String),
    /// Removing npm with npm.
    Npm,
    /// Removing what is installed in several versions under one name.
    Versions(String, usize),
    /// Nothing is marked newer, but that could not be checked.
    Unchecked,
}

impl Refused {
    pub fn message(&self) -> String {
        match self {
            Refused::Nothing => t("선택한 패키지가 없음", "No package was chosen").into(),
            Refused::Unusable(id) => {
                let id = field(id);
                crate::tr!(
                    "명령에 넣을 수 없는 이름: {id}",
                    "This name cannot go into a command: {id}"
                )
            }
            Refused::Hdir(id) => {
                let id = field(id);
                crate::tr!(
                    "{id}: 실행 중인 hdir 자신은 여기서 지우지 않음",
                    "{id}: hdir does not remove itself"
                )
            }
            Refused::Npm => t(
                "npm 자신은 여기서 지우지 않음",
                "npm is not removed with npm itself",
            )
            .into(),
            Refused::Unchecked => t(
                "새 버전을 확인하지 못해 전부 업그레이드할 것이 있는지 알 수 없음",
                "Could not check for newer versions: whether there is anything to upgrade is unknown",
            )
            .into(),
            Refused::Versions(id, n) => {
                let id = field(id);
                crate::tr!(
                    "{id}: {n}개 버전이 설치되어 있어 함께 지워짐. 셸에서 직접 지우세요",
                    "{id}: {n} versions are installed and all would go; remove it in a shell"
                )
            }
        }
    }
}

impl Manager {
    /// Whether changing needs root, or (npm) can need it, by whose the
    /// folder is. brew refuses to run as root.
    pub fn needs_root(self) -> bool {
        matches!(self, Manager::Apt | Manager::Dnf | Manager::Npm)
    }
}

#[derive(Clone, Copy)]
enum Act {
    Upgrade,
    Remove,
    Install,
}

fn check(manager: Manager, id: &str) -> Result<(), Refused> {
    let valid = match manager {
        Manager::Brew => valid_brew_name(id),
        Manager::Apt => valid_apt_name(id),
        Manager::Dnf => valid_dnf_name(id),
        Manager::Winget => valid_id(id),
        Manager::Npm => packages_npm::valid_name(id),
        Manager::Pipx | Manager::Uv => packages_py::valid_name(id),
    };
    if valid {
        Ok(())
    } else {
        Err(Refused::Unusable(id.into()))
    }
}

/// The chosen packages, each name once, every one fit for a command.
fn chosen(manager: Manager, list: &[Package]) -> Result<Vec<&Package>, Refused> {
    let mut seen = HashSet::new();
    let mut chosen = Vec::new();
    for p in list {
        check(manager, &p.id)?;
        if !p.usable {
            return Err(Refused::Unusable(p.id.clone()));
        }
        if seen.insert((&p.id, p.kind)) {
            chosen.push(p);
        }
    }
    if chosen.is_empty() {
        return Err(Refused::Nothing);
    }
    Ok(chosen)
}

/// hdir's own package: the formulae of our tap, the deb and the rpm.
fn is_hdir(manager: Manager, id: &str, kind: Kind) -> bool {
    match manager {
        // brew does not tell names apart by case
        Manager::Brew => {
            kind != Kind::Cask
                && ["hunchulchoi/tap/hdir", "hunchulchoi/tap/hdir-gui"]
                    .iter()
                    .any(|ours| id.eq_ignore_ascii_case(ours))
        }
        Manager::Apt => id.split(':').next() == Some("hdir"),
        Manager::Dnf => id.rsplit_once('.').map(|(name, _)| name) == Some("hdir"),
        Manager::Winget => id.eq_ignore_ascii_case(crate::update::WINGET_ID),
        Manager::Npm | Manager::Pipx | Manager::Uv => false,
    }
}

/// The commands that do `act` to checked names: one, but for brew one for
/// the formulae and one for the casks.
fn named(manager: Manager, act: Act, targets: &[(&String, Kind)]) -> Vec<Vec<String>> {
    let command = |head: &[&str], names: Vec<String>| {
        let mut command = words(head);
        command.push("--".into());
        command.extend(names);
        command
    };
    let ids = || targets.iter().map(|(id, _)| (*id).clone());
    if targets.is_empty() {
        return Vec::new();
    }
    match manager {
        Manager::Brew => {
            let verb = match act {
                Act::Upgrade => "upgrade",
                Act::Remove => "uninstall",
                Act::Install => "install",
            };
            [(false, "--formula"), (true, "--cask")]
                .into_iter()
                .filter_map(|(cask, option)| {
                    let names: Vec<String> = targets
                        .iter()
                        .filter(|(_, kind)| (*kind == Kind::Cask) == cask)
                        .map(|(id, _)| (*id).clone())
                        .collect();
                    (!names.is_empty()).then(|| command(&["brew", verb, option], names))
                })
                .collect()
        }
        Manager::Apt => {
            // `Pattern-Only`: a name that is not found is not read as a
            // regex. The `+` or `-` after every name says what is to be done,
            // so that the name's own last letter is not taken for it
            let (head, what): (&[&str], _) = match act {
                Act::Upgrade => (&["install", "--only-upgrade"], '+'),
                Act::Remove => (&["remove"], '-'),
                Act::Install => (&["install"], '+'),
            };
            let mut all = vec!["apt-get", "-o", "APT::Cmd::Pattern-Only=true"];
            all.extend(head);
            vec![command(
                &all,
                ids().map(|id| format!("{id}{what}")).collect(),
            )]
        }
        Manager::Dnf => {
            let verb = match act {
                Act::Upgrade => "upgrade",
                Act::Remove => "remove",
                Act::Install => "install",
            };
            vec![command(&["dnf", verb], ids().collect())]
        }
        // one for each: several words would be looked for in names too
        Manager::Winget => {
            let verb = match act {
                Act::Upgrade => "upgrade",
                Act::Remove => "uninstall",
                Act::Install => "install",
            };
            let one = |id| {
                let mut c = words(&["winget", verb, "--id", id, "--exact", "--source", "winget"]);
                // it upgrades what is installed already: not asked for
                if matches!(act, Act::Install) {
                    c.push("--no-upgrade".into());
                }
                c
            };
            targets.iter().map(|(id, _)| one(id)).collect()
        }
        Manager::Npm => {
            let ids = targets.iter().map(|(id, _)| id.as_str());
            vec![match act {
                Act::Upgrade | Act::Install => packages_npm::install_args(ids),
                Act::Remove => packages_npm::remove_args(ids),
            }]
        }
        Manager::Pipx | Manager::Uv => {
            let ids: Vec<&str> = targets.iter().map(|(id, _)| id.as_str()).collect();
            let run = match act {
                Act::Upgrade => packages_py::upgrade_args,
                Act::Remove => packages_py::remove_args,
                Act::Install => packages_py::install_args,
            };
            manager.py().map_or_else(Vec::new, |tool| run(tool, &ids))
        }
    }
}

/// The manager's own upgrade of everything, or the usable ones by name when
/// that would take in what must be left alone: a name that may not be a word
/// of a command, or, for brew, hdir. apt and dnf upgrade a running hdir with
/// the rest: Linux replaces the file and the running program goes on. winget
/// gets a command for each: its `--all` takes in hdir and what is pinned
/// loosely. npm's own (`npm update -g`) would stay below what is newest.
fn upgrade_all(manager: Manager, list: &[Package], steps: &mut Steps) {
    let mut seen = HashSet::new();
    let outdated: Vec<&Package> = list
        .iter()
        .filter(|p| p.available.is_some() && seen.insert((&p.id, p.kind)))
        .collect();
    steps.nothing_outdated = outdated.is_empty();
    let mut targets = Vec::new();
    for p in outdated {
        if p.pinned {
            steps.pinned.push(p.id.clone());
        } else if matches!(manager, Manager::Brew | Manager::Winget)
            && is_hdir(manager, &p.id, p.kind)
        {
            steps.hdir = true;
        } else if manager == Manager::Winget && p.installed == UNKNOWN_VERSION {
            steps.unknown.push(p.id.clone());
        } else if p.usable && check(manager, &p.id).is_ok() {
            targets.push((&p.id, p.kind));
        } else {
            steps.unusable.push(p.id.clone());
        }
    }
    if targets.is_empty() {
        return;
    }
    let by_name = matches!(manager, Manager::Winget | Manager::Npm) || manager.py().is_some();
    if by_name || steps.hdir || !steps.unusable.is_empty() {
        steps.commands = named(manager, Act::Upgrade, &targets);
        return;
    }
    // apt's plain `upgrade` keeps back what needs a new package; with this
    // it installs that, and still removes nothing
    let all: &[&str] = match manager {
        Manager::Brew => &["brew", "upgrade"],
        Manager::Apt => &["apt-get", "upgrade", "--with-new-pkgs"],
        Manager::Dnf => &["dnf", "upgrade"],
        Manager::Winget | Manager::Npm | Manager::Pipx | Manager::Uv => return,
    };
    steps.commands.push(words(all));
}

/// The commands for `change`. `root`: whether they run as root already
/// (`None`: not known, which takes `sudo`).
pub fn commands(manager: Manager, change: &Change, root: Option<bool>) -> Result<Steps, Refused> {
    let mut steps = Steps::default();
    match change {
        Change::Refresh => {
            let refresh: &[&str] = match manager {
                Manager::Brew => &["brew", "update"],
                Manager::Apt => &["apt-get", "update"],
                // without `--refresh` what has not expired is kept
                Manager::Dnf => &["dnf", "makecache", "--refresh"],
                Manager::Winget => &["winget", "source", "update", "--name", "winget"],
                // it keeps no index: nothing to run
                Manager::Npm | Manager::Pipx | Manager::Uv => return Ok(steps),
            };
            steps.commands.push(words(refresh));
        }
        Change::Install(list) => {
            let chosen = chosen(manager, list)?;
            // Windows cannot replace the running one
            let ours = |p: &&Package| manager == Manager::Winget && is_hdir(manager, &p.id, p.kind);
            steps.hdir = chosen.iter().any(ours);
            let targets = chosen.iter().filter(|p| !ours(p)).map(|p| (&p.id, p.kind));
            steps.commands = named(manager, Act::Install, &targets.collect::<Vec<_>>());
        }
        Change::Upgrade(list) => {
            let chosen = chosen(manager, list)?;
            let mut targets = Vec::new();
            for p in chosen {
                if p.pinned {
                    steps.pinned.push(p.id.clone());
                } else if is_hdir(manager, &p.id, p.kind) {
                    steps.hdir = true;
                } else {
                    targets.push((&p.id, p.kind));
                }
            }
            steps.commands = named(manager, Act::Upgrade, &targets);
        }
        Change::Remove(list) => {
            let chosen = chosen(manager, list)?;
            if let Some(p) = chosen.iter().find(|p| is_hdir(manager, &p.id, p.kind)) {
                return Err(Refused::Hdir(p.id.clone()));
            }
            if manager == Manager::Npm && chosen.iter().any(|p| packages_npm::is_npm(&p.id)) {
                return Err(Refused::Npm);
            }
            if let Some(p) = chosen.iter().find(|p| p.versions_of_id > 1) {
                return Err(Refused::Versions(p.id.clone(), p.versions_of_id));
            }
            let targets: Vec<_> = chosen.iter().map(|p| (&p.id, p.kind)).collect();
            steps.commands = named(manager, Act::Remove, &targets);
        }
        Change::UpgradeAll(all) => {
            upgrade_all(manager, &all.packages, &mut steps);
            steps.held_back = all.held_back;
            steps.pins_unread = all.pins_unread;
            // nothing marked in a list that was not checked is not known to
            // be up to date
            if !all.checked {
                if steps.nothing_outdated {
                    return Err(Refused::Unchecked);
                }
                steps.unchecked = true;
            }
        }
    }
    if manager.needs_root() && root != Some(true) {
        for command in &mut steps.commands {
            command.insert(0, "sudo".into());
        }
    }
    Ok(steps)
}

/// The dry runs of `change`, without `sudo`. Empty: there is none, or
/// nothing would run.
pub fn preview_commands(manager: Manager, change: &Change) -> Result<Vec<Vec<String>>, Refused> {
    let mut commands = self::commands(manager, change, Some(true))?.commands;
    let (at, flags): (usize, &[&str]) = match (manager, change) {
        (_, Change::Refresh) => return Ok(Vec::new()),
        // apt's simulation is cheap, and an upgrade or install can remove too
        (Manager::Apt, _) => (1, &["-s"]),
        // no `-y` either way; the test flag as a second guard
        (Manager::Dnf, Change::Remove(_)) => (2, &["--assumeno", "--setopt=tsflags=test"]),
        (Manager::Brew, Change::Remove(_)) => (2, &["--dry-run"]),
        // theirs download first: the manager's own question shows it
        _ => return Ok(Vec::new()),
    };
    for command in &mut commands {
        command.splice(at..at, words(flags));
    }
    Ok(commands)
}

/// Every package a dry run says it removes; `None` when its output does not
/// tell.
pub fn parse_preview(manager: Manager, command: &[String], out: &[u8]) -> Option<Vec<String>> {
    let lines = lines(out);
    match manager {
        Manager::Apt => apt_removed(&lines),
        Manager::Dnf if dnf_nothing(&lines) => Some(Vec::new()),
        Manager::Dnf => dnf_removed(&lines),
        Manager::Brew => brew_removed(command, &lines),
        // they have no dry run
        Manager::Winget | Manager::Npm | Manager::Pipx | Manager::Uv => None,
    }
}

/// Of `removed`, what was not chosen. Refused when hdir is among it.
pub fn also_removed(
    manager: Manager,
    change: &Change,
    removed: Vec<String>,
) -> Result<Vec<String>, Refused> {
    let chosen: HashSet<&str> = match change {
        Change::Remove(list) | Change::Upgrade(list) | Change::Install(list) => {
            list.iter().map(|p| p.id.as_str()).collect()
        }
        Change::UpgradeAll(all) => all.packages.iter().map(|p| p.id.as_str()).collect(),
        Change::Refresh => HashSet::new(),
    };
    // apt removes on an upgrade too: what was chosen is then removed all
    // the same, and is told
    let removing = matches!(change, Change::Remove(_));
    let mut seen = HashSet::new();
    let mut also = Vec::new();
    for id in removed {
        if removing && chosen.contains(id.as_str()) {
            continue;
        }
        // brew's autoremove may say a short name: whose hdir it is cannot be
        // told then
        let short = manager == Manager::Brew
            && ["hdir", "hdir-gui"]
                .iter()
                .any(|ours| id.eq_ignore_ascii_case(ours));
        if short || is_hdir(manager, &id, Kind::Formula) {
            return Err(Refused::Hdir(id));
        }
        if seen.insert(id.clone()) {
            also.push(field(&id));
        }
    }
    Ok(also)
}

/// The `Remv` lines of `apt-get -s`, as many as its summary counts.
fn apt_removed(lines: &[String]) -> Option<Vec<String>> {
    let count: usize = lines.iter().find_map(|l| {
        let (before, _) = l.split_once(" to remove and ")?;
        before.split_whitespace().last()?.parse().ok()
    })?;
    let removed: Vec<String> = lines
        .iter()
        .filter_map(|l| l.strip_prefix("Remv ")?.split_whitespace().next())
        .map(str::to_string)
        .collect();
    (removed.len() == count).then_some(removed)
}

/// The rows of dnf's `Removing…:` sections as `name.arch`, as many as its
/// summary counts. A name too long for its column is on a line of its own.
fn dnf_removed(lines: &[String]) -> Option<Vec<String>> {
    let mut removed = Vec::new();
    let mut lines = lines.iter();
    let mut inside = false;
    let mut alone: Option<&str> = None;
    let mut summary = false;
    for line in lines.by_ref() {
        if line.starts_with("Transaction Summary") {
            summary = true;
            break;
        }
        if !line.starts_with(' ') {
            inside = line.starts_with("Removing") && line.ends_with(':');
            continue;
        }
        if !inside {
            continue;
        }
        let mut words = line.split_whitespace();
        if let Some(name) = alone.take() {
            removed.push(format!("{name}.{}", words.next()?));
        } else if !line.starts_with("  ") {
            let name = words.next()?;
            match words.next() {
                Some(arch) => removed.push(format!("{name}.{arch}")),
                None => alone = Some(name),
            }
        }
    }
    if !summary {
        return None;
    }
    // `Remove  3 Packages` (dnf 4), ` Removing:  3 packages` (dnf5)
    let count: usize = lines.find_map(|l| {
        let mut words = l.split_whitespace();
        matches!(words.next()?, "Remove" | "Removing:")
            .then(|| words.next()?.parse().ok())
            .flatten()
    })?;
    (removed.len() == count).then_some(removed)
}

fn dnf_nothing(lines: &[String]) -> bool {
    lines.iter().any(|l| l == "Nothing to do.") && !lines.iter().any(|l| l.starts_with("Removing"))
}

/// What `brew uninstall --dry-run` would autoremove. Only of an output that
/// is understood whole: every name after `--` in `command` would be
/// uninstalled, and no line is of a shape not known.
fn brew_removed(command: &[String], lines: &[String]) -> Option<Vec<String>> {
    let short = |id: &str| id.rsplit('/').next().unwrap_or(id).to_ascii_lowercase();
    let mut uninstalled = HashSet::new();
    let mut also = Vec::new();
    let mut lines = lines.iter();
    while let Some(line) = lines.next() {
        if let Some(what) = line.strip_prefix("Would uninstall ") {
            // `Cask token`, else `name version`
            let what = what.strip_prefix("Cask ").unwrap_or(what);
            uninstalled.insert(short(what.split_whitespace().next()?));
        } else if let Some(head) = line.strip_prefix("==> Would autoremove ") {
            let count: usize = head.split_whitespace().next()?.parse().ok()?;
            for _ in 0..count {
                let name = lines.next().filter(|n| valid_brew_name(n))?;
                also.push(name.clone());
            }
        } else if !line.is_empty() && !line.starts_with('/') {
            // else a link that would go
            return None;
        }
    }
    let mut chosen = command.iter().skip_while(|w| *w != "--").skip(1);
    chosen
        .all(|id| uninstalled.contains(&short(id)))
        .then_some(also)
}

/// `word` as it is typed: quoted when a shell would read it otherwise.
fn pasted(word: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "_@%+=:,./-".contains(c);
    if !word.is_empty() && word.chars().all(plain) {
        word.into()
    } else {
        String::from_utf8_lossy(&crate::remote::sh_quote(word.as_bytes())).into_owned()
    }
}

/// The commands as the person would type them, under the server's name.
pub fn shown_lines(commands: &[Vec<String>], host: Option<&str>) -> Vec<String> {
    let server = host.map(|h| {
        let h = field(h);
        crate::tr!("서버 {h}에서 실행:", "Runs on {h}:")
    });
    let typed = commands.iter().map(|c| {
        let argv: Vec<OsString> = c.iter().map(|w| OsString::from(pasted(w))).collect();
        format!("$ {}", crate::update::shown(&argv))
    });
    server.into_iter().chain(typed).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(id: &str, kind: Kind) -> Package {
        Package {
            name: id.rsplit('/').next().unwrap().into(),
            id: id.into(),
            kind,
            installed: "1".into(),
            available: Some("2".into()),
            description: String::new(),
            pinned: false,
            usable: true,
            versions_of_id: 1,
            requested: true,
        }
    }
    fn f(id: &str) -> Package {
        p(id, Kind::Formula)
    }
    fn c(id: &str) -> Package {
        p(id, Kind::Cask)
    }
    fn s(id: &str) -> Package {
        p(id, Kind::System)
    }

    fn all(packages: Vec<Package>) -> Change {
        Change::UpgradeAll(Listing {
            packages,
            notes: Vec::new(),
            checked: true,
            ..Listing::default()
        })
    }

    fn run(m: Manager, ch: Change) -> Steps {
        commands(m, &ch, Some(false)).unwrap()
    }

    fn lines(steps: &Steps) -> Vec<String> {
        steps.commands.iter().map(|c| c.join(" ")).collect()
    }

    const APT: &str = "sudo apt-get -o APT::Cmd::Pattern-Only=true";

    #[test]
    fn brew_keeps_formulae_and_casks_apart_and_never_asks_sudo() {
        let l = vec![f("a"), c("z@8"), f("u/t/b")];
        assert_eq!(
            lines(&run(Manager::Brew, Change::Upgrade(l.clone()))),
            [
                "brew upgrade --formula -- a u/t/b",
                "brew upgrade --cask -- z@8"
            ]
        );
        assert_eq!(
            lines(&run(Manager::Brew, Change::Remove(l))),
            [
                "brew uninstall --formula -- a u/t/b",
                "brew uninstall --cask -- z@8"
            ]
        );
        for (kind, word) in [(Kind::Formula, "--formula"), (Kind::Cask, "--cask")] {
            let ch = Change::Install(vec![p("x", kind)]);
            assert_eq!(
                lines(&run(Manager::Brew, ch)),
                [format!("brew install {word} -- x")]
            );
        }
        assert_eq!(lines(&run(Manager::Brew, Change::Refresh)), ["brew update"]);
    }

    #[test]
    fn apt_says_what_to_do_with_each_name() {
        // a name apt does not find is then no regex, and its last letter is
        // not read as an order
        let l = vec![s("g++"), s("lib.c6:i386")];
        assert_eq!(
            lines(&run(Manager::Apt, Change::Upgrade(l.clone()))),
            [format!("{APT} install --only-upgrade -- g+++ lib.c6:i386+")]
        );
        assert_eq!(
            lines(&run(Manager::Apt, Change::Remove(l))),
            [format!("{APT} remove -- g++- lib.c6:i386-")]
        );
        let ch = Change::Install(vec![s("tree")]);
        assert_eq!(
            lines(&run(Manager::Apt, ch)),
            [format!("{APT} install -- tree+")]
        );
        assert_eq!(
            lines(&run(Manager::Apt, all(vec![s("a")]))),
            ["sudo apt-get upgrade --with-new-pkgs"]
        );
        assert_eq!(
            lines(&run(Manager::Apt, Change::Refresh)),
            ["sudo apt-get update"]
        );
    }

    #[test]
    fn dnf_names_its_packages_with_the_architecture() {
        let l = vec![s("a.noarch"), s("b.x86_64")];
        assert_eq!(
            lines(&run(Manager::Dnf, Change::Upgrade(l.clone()))),
            ["sudo dnf upgrade -- a.noarch b.x86_64"]
        );
        assert_eq!(
            lines(&run(Manager::Dnf, Change::Remove(l))),
            ["sudo dnf remove -- a.noarch b.x86_64"]
        );
        let ch = Change::Install(vec![s("c.aarch64")]);
        assert_eq!(
            lines(&run(Manager::Dnf, ch)),
            ["sudo dnf install -- c.aarch64"]
        );
        assert_eq!(
            lines(&run(Manager::Dnf, all(vec![s("a.noarch")]))),
            ["sudo dnf upgrade"]
        );
        assert_eq!(
            lines(&run(Manager::Dnf, Change::Refresh)),
            ["sudo dnf makecache --refresh"]
        );
    }

    #[test]
    fn root_needs_no_sudo_and_unknown_is_not_root() {
        for m in [Manager::Apt, Manager::Dnf] {
            let ch = Change::Refresh;
            assert_ne!(commands(m, &ch, Some(true)).unwrap().commands[0][0], "sudo");
            assert_eq!(commands(m, &ch, None).unwrap().commands[0][0], "sudo");
        }
        let brew = commands(Manager::Brew, &Change::Refresh, None).unwrap();
        assert_eq!(brew.commands[0][0], "brew");
    }

    #[test]
    fn several_are_installed_formulae_and_casks_apart() {
        let ch = Change::Install(vec![f("a"), c("z"), f("b")]);
        assert_eq!(
            lines(&run(Manager::Brew, ch)),
            ["brew install --formula -- a b", "brew install --cask -- z"]
        );
    }

    #[test]
    fn nothing_chosen_is_refused() {
        for ch in [
            Change::Upgrade(vec![]),
            Change::Remove(vec![]),
            Change::Install(vec![]),
        ] {
            for m in [Manager::Brew, Manager::Apt, Manager::Dnf] {
                assert_eq!(commands(m, &ch, None), Err(Refused::Nothing));
            }
        }
    }

    #[test]
    fn winget_gets_a_command_for_each_and_agrees_to_nothing() {
        let w = |id: &str| p(id, Kind::Winget);
        let two = vec![w("Made.One"), w("Made.Two+"), w("Made.One")];
        let tail = "--exact --source winget";
        for (change, verb) in [
            (Change::Upgrade(two.clone()), "upgrade"),
            (Change::Remove(two.clone()), "uninstall"),
            (Change::Install(two.clone()), "install"),
            (all(two), "upgrade"),
        ] {
            let more = if verb == "install" {
                " --no-upgrade"
            } else {
                ""
            };
            assert_eq!(preview_commands(Manager::Winget, &change), Ok(vec![]));
            let want =
                ["Made.One", "Made.Two+"].map(|id| format!("winget {verb} --id {id} {tail}{more}"));
            assert_eq!(lines(&run(Manager::Winget, change)), want);
        }
        let refresh = run(Manager::Winget, Change::Refresh);
        assert_eq!(lines(&refresh), ["winget source update --name winget"]);
        let odd = commands(Manager::Winget, &Change::Install(vec![w("Made&One")]), None);
        assert_eq!(odd, Err(Refused::Unusable("Made&One".into())));
        // a search does not always know that hdir is there
        let both = Change::Install(vec![w("hunchulchoi.hdir"), w("Made.One")]);
        let steps = run(Manager::Winget, both);
        assert!(steps.hdir);
        assert_eq!(steps.commands.len(), 1);
    }

    #[test]
    fn an_upgrade_of_all_of_winget_leaves_out_what_it_must() {
        let w = |id: &str| p(id, Kind::Winget);
        let mut pinned = w("Made.Pinned");
        pinned.pinned = true;
        let mut unknown = w("Made.Unknown");
        unknown.installed = UNKNOWN_VERSION.into();
        let mut old = w("Made.Current");
        old.available = None;
        let steps = run(
            Manager::Winget,
            Change::UpgradeAll(Listing {
                packages: vec![w("Hunchulchoi.hdir"), pinned, unknown, old, w("Made.One")],
                checked: true,
                pins_unread: true,
                ..Listing::default()
            }),
        );
        assert_eq!(steps.commands.len(), 1);
        assert_eq!(steps.commands[0][3], "Made.One");
        assert!(steps.hdir && steps.pins_unread && !steps.nothing_outdated);
        assert_eq!(steps.pinned, ["Made.Pinned"]);
        assert_eq!(steps.unknown, ["Made.Unknown"]);
        let me = Change::Remove(vec![w("hunchulchoi.HDIR")]);
        let refused = commands(Manager::Winget, &me, None);
        assert!(matches!(refused, Err(Refused::Hdir(_))));
    }

    #[test]
    fn a_name_that_may_not_be_a_word_of_a_command_is_refused() {
        let bad = [
            (Manager::Brew, "-f"),
            (Manager::Brew, "a b"),
            (Manager::Brew, "한글"),
            (Manager::Brew, "a'b"),
            (Manager::Brew, "x.rb"),
            (Manager::Apt, "x-"),
            (Manager::Apt, "a*"),
            (Manager::Apt, "/tmp/x.deb"),
            (Manager::Dnf, "a*.noarch"),
            (Manager::Dnf, "-y"),
        ];
        for (m, id) in bad {
            let want = Err(Refused::Unusable(id.into()));
            let mut pk = f(id);
            assert_eq!(commands(m, &Change::Upgrade(vec![pk.clone()]), None), want);
            pk.name = "n".into();
            assert_eq!(commands(m, &Change::Remove(vec![pk]), None), want);
            let ch = Change::Install(vec![f(id)]);
            assert_eq!(commands(m, &ch, None), want);
        }
        let mut shown_only = f("fine");
        shown_only.usable = false;
        assert_eq!(
            commands(Manager::Brew, &Change::Upgrade(vec![shown_only]), None),
            Err(Refused::Unusable("fine".into()))
        );
    }

    #[test]
    fn a_pinned_package_is_left_out_of_an_upgrade_and_told() {
        let mut held = f("held");
        held.pinned = true;
        let got = run(Manager::Brew, Change::Upgrade(vec![held.clone(), f("a")]));
        assert_eq!(lines(&got), ["brew upgrade --formula -- a"]);
        assert_eq!(got.pinned, ["held"]);
        let got = run(Manager::Brew, Change::Upgrade(vec![held.clone()]));
        assert!(got.commands.is_empty());
        assert_eq!(got.pinned, ["held"]);
        // the manager's own upgrade of all leaves it where it is
        let got = run(Manager::Apt, all(vec![held.clone()]));
        assert_eq!(got.pinned, ["held"]);
        assert!(got.commands.is_empty() && !got.nothing_outdated);
        // removing it is the manager's to allow
        let got = run(Manager::Brew, Change::Remove(vec![held]));
        assert_eq!(lines(&got), ["brew uninstall --formula -- held"]);
    }

    #[test]
    fn several_versions_under_one_name_are_not_removed() {
        let mut k = s("kernel.aarch64");
        k.versions_of_id = 2;
        let got = commands(
            Manager::Dnf,
            &Change::Remove(vec![s("a.noarch"), k.clone()]),
            None,
        );
        assert_eq!(got, Err(Refused::Versions("kernel.aarch64".into(), 2)));
        run(Manager::Dnf, Change::Upgrade(vec![k]));
    }

    #[test]
    fn a_name_goes_in_once() {
        let a = s("a.noarch");
        let got = run(Manager::Dnf, Change::Remove(vec![a.clone(), a]));
        assert_eq!(lines(&got), ["sudo dnf remove -- a.noarch"]);
    }

    #[test]
    fn hdir_itself_is_not_removed() {
        let ours = [
            (Manager::Brew, f("hunchulchoi/tap/hdir")),
            (Manager::Brew, f("hunchulchoi/tap/hdir-gui")),
            (Manager::Apt, s("hdir")),
            (Manager::Apt, s("hdir:i386")),
            (Manager::Dnf, s("hdir.x86_64")),
        ];
        for (m, pk) in ours {
            let id = pk.id.clone();
            let got = commands(m, &Change::Remove(vec![pk, s("z.noarch")]), None);
            assert_eq!(got, Err(Refused::Hdir(id)));
        }
        // another's package of that name, and one that only begins like it
        run(Manager::Brew, Change::Remove(vec![f("other/tap/hdir")]));
        run(Manager::Apt, Change::Remove(vec![s("hdirstat")]));
        run(Manager::Dnf, Change::Remove(vec![s("hdir-doc.noarch")]));
    }

    #[test]
    fn upgrading_hdir_is_left_to_the_update_function() {
        let ours = f("hunchulchoi/tap/hdir");
        let got = run(Manager::Brew, Change::Upgrade(vec![ours.clone(), f("a")]));
        assert_eq!(lines(&got), ["brew upgrade --formula -- a"]);
        assert!(got.hdir);
        let got = run(Manager::Apt, Change::Upgrade(vec![s("hdir")]));
        assert!(got.commands.is_empty() && got.hdir);
        let got = run(Manager::Dnf, Change::Upgrade(vec![s("hdir.x86_64")]));
        assert!(got.commands.is_empty() && got.hdir);
    }

    #[test]
    fn brew_upgrades_the_others_by_name_when_hdir_is_outdated_too() {
        let mut current = f("current");
        current.available = None;
        let mut held = f("held");
        held.pinned = true;
        let mut odd = f("odd name");
        odd.usable = false;
        let mut list = vec![f("a"), c("b"), current, held, odd];
        let got = run(Manager::Brew, all(list.clone()));
        assert!(!got.hdir);
        assert_eq!(got.pinned, ["held"]);
        assert_eq!(got.unusable, ["odd name"]);
        assert_eq!(
            lines(&got),
            ["brew upgrade --formula -- a", "brew upgrade --cask -- b"]
        );
        list.push(f("hunchulchoi/tap/hdir-gui"));
        let got = run(Manager::Brew, all(list));
        assert_eq!(
            lines(&got),
            ["brew upgrade --formula -- a", "brew upgrade --cask -- b"]
        );
        assert!(got.hdir);
        assert_eq!(got.unusable, ["odd name"]);
        let only = vec![f("hunchulchoi/tap/hdir")];
        let got = run(Manager::Brew, all(only));
        assert!(got.commands.is_empty() && got.hdir);
        // on Linux a running program may be replaced: apt and dnf upgrade all
        let got = run(Manager::Apt, all(vec![s("hdir")]));
        assert_eq!(lines(&got), ["sudo apt-get upgrade --with-new-pkgs"]);
        assert!(!got.hdir);
    }

    #[test]
    fn an_upgrade_of_all_names_the_usable_ones_when_a_name_may_not_be_a_word() {
        for (m, good, bad, want) in [
            (
                Manager::Brew,
                f("a"),
                f("-x"),
                "brew upgrade --formula -- a".to_string(),
            ),
            (
                Manager::Apt,
                s("a"),
                s("b_c"),
                format!("{APT} install --only-upgrade -- a+"),
            ),
            (
                Manager::Dnf,
                s("a.noarch"),
                s("-y.noarch"),
                "sudo dnf upgrade -- a.noarch".into(),
            ),
        ] {
            let id = bad.id.clone();
            let got = run(m, all(vec![good, bad.clone()]));
            assert_eq!(lines(&got), [want]);
            assert_eq!(got.unusable, std::slice::from_ref(&id));
            // nothing usable: nothing runs
            let got = run(m, all(vec![bad]));
            assert!(got.commands.is_empty() && !got.nothing_outdated);
            assert_eq!(got.unusable, [id]);
        }
    }

    #[test]
    fn nothing_outdated_runs_nothing() {
        for m in [Manager::Brew, Manager::Apt, Manager::Dnf] {
            let mut current = s("a.noarch");
            current.available = None;
            for list in [vec![], vec![current]] {
                let got = run(m, all(list));
                assert!(got.commands.is_empty() && got.nothing_outdated, "{m:?}");
            }
        }
    }

    #[test]
    fn hdir_is_known_in_any_case() {
        let got = commands(
            Manager::Brew,
            &Change::Remove(vec![f("HunchulChoi/Tap/HDir")]),
            None,
        );
        assert_eq!(got, Err(Refused::Hdir("HunchulChoi/Tap/HDir".into())));
    }

    fn previews(m: Manager, ch: Change) -> Vec<String> {
        preview_commands(m, &ch)
            .unwrap()
            .iter()
            .map(|c| c.join(" "))
            .collect()
    }

    #[test]
    fn the_dry_run_is_the_command_itself_told_not_to_act() {
        const P: &str = "-o APT::Cmd::Pattern-Only=true";
        assert_eq!(
            previews(Manager::Apt, Change::Remove(vec![s("a")])),
            [format!("apt-get -s {P} remove -- a-")]
        );
        assert_eq!(
            previews(Manager::Apt, Change::Upgrade(vec![s("a")])),
            [format!("apt-get -s {P} install --only-upgrade -- a+")]
        );
        assert_eq!(
            previews(Manager::Apt, all(vec![s("a")])),
            ["apt-get -s upgrade --with-new-pkgs"]
        );
        let install = Change::Install(vec![s("a")]);
        assert_eq!(
            previews(Manager::Apt, install),
            [format!("apt-get -s {P} install -- a+")]
        );
        assert_eq!(
            previews(Manager::Dnf, Change::Remove(vec![s("a.noarch")])),
            ["dnf remove --assumeno --setopt=tsflags=test -- a.noarch"]
        );
        assert_eq!(
            previews(Manager::Brew, Change::Remove(vec![f("a"), c("b")])),
            [
                "brew uninstall --dry-run --formula -- a",
                "brew uninstall --dry-run --cask -- b"
            ]
        );
        // no cheap dry run
        for m in [Manager::Brew, Manager::Dnf] {
            let ch = Change::Upgrade(vec![s("a.noarch")]);
            assert!(previews(m, ch).is_empty());
        }
        assert!(previews(Manager::Apt, Change::Refresh).is_empty());
        let hdir = Change::Remove(vec![s("hdir")]);
        assert_eq!(
            preview_commands(Manager::Apt, &hdir),
            Err(Refused::Hdir("hdir".into()))
        );
    }

    #[test]
    fn apt_s_simulation_names_what_it_removes() {
        let out = b"NOTE: This is only a simulation!
The following packages will be REMOVED:
  ta tdep
0 upgraded, 0 newly installed, 2 to remove and 1 not upgraded.
Remv tdep [1]
Remv ta:i386 [1] [x:amd64 ]
";
        assert_eq!(
            parse_preview(Manager::Apt, &[], out),
            Some(vec!["tdep".into(), "ta:i386".into()])
        );
        let none = b"1 upgraded, 0 newly installed, 0 to remove and 0 not upgraded.
Inst a
";
        assert_eq!(parse_preview(Manager::Apt, &[], none), Some(vec![]));
        // no summary, or fewer lines than it says: not understood
        for bad in [
            &b""[..],
            b"Reading package lists...
",
            b"0 upgraded, 0 newly installed, 2 to remove and 1 not upgraded.
Remv a [1]
",
        ] {
            assert_eq!(parse_preview(Manager::Apt, &[], bad), None);
        }
    }

    #[test]
    fn dnf_s_tables_name_what_it_removes() {
        let four = b"Dependencies resolved.
=====
 Package   Arch   Version  Repository  Size
=====
Removing:
 git-core   aarch64  2.52-1  @appstream  23 M
Removing unused dependencies:
 libcbor    aarch64  0.7.0-5  @baseos  98 k
 a-name-too-long-for-its-column
           noarch   1-1   @baseos  1 k

Transaction Summary
=====
Remove  3 Packages

Freed space: 1 M
";
        let five = b"Package   Arch    Version   Repository   Size
Removing:
 git-core  aarch64 0:2.56-1  updates  27.0 MiB
Removing unused dependencies:
 libcbor   aarch64 0:0.7.0-5 fedora   98.0 KiB
 a-name-too-long-for-its-column noarch 0:1-1 fedora 1.0 KiB

Transaction Summary:
 Removing:           3 packages

";
        let want = vec![
            "git-core.aarch64".to_string(),
            "libcbor.aarch64".into(),
            "a-name-too-long-for-its-column.noarch".into(),
        ];
        assert_eq!(parse_preview(Manager::Dnf, &[], four), Some(want.clone()));
        assert_eq!(parse_preview(Manager::Dnf, &[], five), Some(want));
        for none in [
            &b"Nothing to do.
"[..],
            b"Dependencies resolved.
Nothing to do.
Complete!
",
        ] {
            assert_eq!(parse_preview(Manager::Dnf, &[], none), Some(vec![]));
        }
        for bad in [
            &b""[..],
            b"Removing:
 a noarch 1 r 1 k
",
            b"Removing:
 a noarch 1 r 1 k
Transaction Summary
Remove  2 Packages
",
        ] {
            assert_eq!(parse_preview(Manager::Dnf, &[], bad), None);
        }
    }

    /// The dry run of these, and what it printed.
    fn dry(chosen: &[&str], out: &str) -> Option<Vec<String>> {
        let mut command = words(&["brew", "uninstall", "--dry-run", "--formula", "--"]);
        command.extend(words(chosen));
        parse_preview(Manager::Brew, &command, out.as_bytes())
    }

    #[test]
    fn brew_s_dry_run_names_what_it_would_remove_unasked() {
        let out = "Would uninstall cocoapods 1.17.0_1\n/opt/homebrew/bin/pod\n\
==> Would autoremove 2 unneeded formulae:\nlibyaml\nruby\n";
        assert_eq!(
            dry(&["cocoapods"], out),
            Some(vec!["libyaml".into(), "ruby".into()])
        );
        assert_eq!(
            dry(&["azure-cli"], "Would uninstall Cask azure-cli\n"),
            Some(vec![])
        );
        // brew says the short name, in its own case
        let tap = "Would uninstall tool 1\n\n";
        assert_eq!(dry(&["u/t/Tool"], tap), Some(vec![]));
        // a formula named cask
        assert_eq!(dry(&["cask"], "Would uninstall cask 0.9.1\n"), Some(vec![]));
    }

    #[test]
    fn a_dry_run_of_brew_that_is_not_understood_does_not_say_nothing_else() {
        let a = "Would uninstall a 1\n";
        for (chosen, out) in [
            (&["a"][..], String::new()),
            // one of the chosen is not named
            (&["a", "b"], a.to_string()),
            (&["b"], a.to_string()),
            // lines of no known shape
            (&["a"], format!("{a}Would remove these too:\nb\n")),
            (&["a"], format!("{a}==> Would zap something\n")),
            (
                &["a"],
                format!("{a}==> Would autoremove 2 unneeded formulae:\nb\n"),
            ),
            (
                &["a"],
                format!("{a}==> Would autoremove 1 unneeded formula:\nb\nc\n"),
            ),
            (
                &["a"],
                format!("{a}==> Would autoremove 1 unneeded formula:\nb and c\n"),
            ),
        ] {
            assert_eq!(dry(chosen, &out), None, "{chosen:?} {out:?}");
        }
    }

    #[test]
    fn a_short_hdir_among_what_brew_would_autoremove_refuses() {
        let ch = Change::Remove(vec![f("a")]);
        for name in ["hdir", "HDir", "hdir-gui"] {
            let got = also_removed(Manager::Brew, &ch, vec![name.into()]);
            assert_eq!(got, Err(Refused::Hdir(name.into())));
        }
        let got = also_removed(Manager::Brew, &ch, vec!["hdirstat".into()]);
        assert_eq!(got, Ok(vec!["hdirstat".into()]));
        // a chosen one is told apart by its full name
        run(Manager::Brew, Change::Remove(vec![f("other/tap/hdir")]));
    }

    /// Nothing goes by `sudo`, and what stays at its version is left out.
    #[test]
    fn pipx_and_uv_change_what_was_chosen() {
        let pipx = ["pipx upgrade black", "pipx upgrade ruff"];
        let pipx_off = ["pipx uninstall black", "pipx uninstall ruff"];
        let uv = ["uv tool upgrade black ruff"];
        let uv_off = ["uv tool uninstall black ruff"];
        for (manager, kind, upgrade, remove) in [
            (Manager::Pipx, Kind::Pipx, &pipx[..], &pipx_off[..]),
            (Manager::Uv, Kind::Uv, &uv[..], &uv_off[..]),
        ] {
            let n = |id: &str| p(id, kind);
            let run = |ch| {
                let steps = commands(manager, &ch, None).unwrap();
                let lines: Vec<_> = steps.commands.iter().map(|c| c.join(" ")).collect();
                (lines, steps.pinned)
            };
            let mut held = n("tox");
            held.pinned = true;
            let (lines, pinned) = run(Change::Upgrade(vec![n("black"), held, n("ruff")]));
            assert_eq!(lines, upgrade);
            assert_eq!(pinned, ["tox"]);
            let (lines, _) = run(Change::Remove(vec![n("black"), n("ruff")]));
            assert_eq!(lines, remove);
            assert!(run(Change::Refresh).0.is_empty());
            for bad in ["--global", "../x", "black==1", "https://x/y"] {
                let ch = Change::Install(vec![n(bad)]);
                assert!(commands(manager, &ch, None).is_err(), "{bad}");
            }
        }
    }

    const NPM: &str = "npm install -g --no-update-notifier --no-audit --no-fund --";

    #[test]
    fn npm_is_told_every_name_and_its_newest() {
        let n = |id: &str| p(id, Kind::Npm);
        let run = |ch| commands(Manager::Npm, &ch, Some(true)).unwrap();
        let steps = run(Change::Upgrade(vec![
            n("@types/ms"),
            n("semver"),
            n("semver"),
        ]));
        assert_eq!(
            lines(&steps),
            [format!("{NPM} @types/ms@latest semver@latest")]
        );
        let steps = run(Change::Install(vec![n("semver")]));
        assert_eq!(lines(&steps), [format!("{NPM} semver@latest")]);
        let steps = run(Change::Remove(vec![n("semver")]));
        let remove = NPM.replace("install", "uninstall");
        assert_eq!(lines(&steps), [format!("{remove} semver")]);
        assert_eq!(run(Change::Refresh).commands, Vec::<Vec<String>>::new());
        // all: by name, what is linked from a folder left alone
        let mut linked = n("my-linked");
        linked.pinned = true;
        let mut current = n("current");
        current.available = None;
        let steps = run(all(vec![n("semver"), linked.clone(), current, n("npm")]));
        assert_eq!(lines(&steps), [format!("{NPM} semver@latest npm@latest")]);
        assert_eq!(steps.pinned, ["my-linked"]);
        let steps = run(Change::Upgrade(vec![linked]));
        assert!(steps.commands.is_empty());
    }

    #[test]
    fn npm_takes_sudo_only_where_the_folder_is_not_the_persons() {
        let one = Change::Upgrade(vec![p("semver", Kind::Npm)]);
        for (root, sudo) in [(Some(true), false), (Some(false), true)] {
            let steps = commands(Manager::Npm, &one, root).unwrap();
            assert_eq!(steps.commands[0][0] == "sudo", sudo);
        }
    }

    #[test]
    fn npm_does_not_remove_itself_nor_take_an_address_for_a_name() {
        let n = |id: &str| p(id, Kind::Npm);
        let no = |ch| commands(Manager::Npm, &ch, Some(true)).unwrap_err();
        assert_eq!(
            no(Change::Remove(vec![n("semver"), n("npm")])),
            Refused::Npm
        );
        for bad in ["../x", "a/b", "git+ssh://x", "-x"] {
            let refused = no(Change::Install(vec![n(bad)]));
            assert_eq!(refused, Refused::Unusable(bad.into()));
        }
    }

    fn unchecked(packages: Vec<Package>) -> Change {
        Change::UpgradeAll(Listing {
            packages,
            notes: Vec::new(),
            checked: false,
            held_back: false,
            ..Listing::default()
        })
    }

    #[test]
    fn locked_packages_that_may_be_newer_are_told_without_a_refusal() {
        let mut current = s("a.noarch");
        current.available = None;
        for (list, nothing) in [(vec![current], true), (vec![s("a.noarch")], false)] {
            let got = run(
                Manager::Dnf,
                Change::UpgradeAll(Listing {
                    packages: list,
                    notes: Vec::new(),
                    checked: true,
                    held_back: true,
                    ..Listing::default()
                }),
            );
            assert!(got.held_back);
            assert_eq!(got.nothing_outdated, nothing);
        }
        assert!(!run(Manager::Dnf, all(vec![])).held_back);
    }

    #[test]
    fn up_to_date_is_not_said_of_what_was_not_checked() {
        for m in [Manager::Brew, Manager::Apt, Manager::Dnf] {
            let mut current = s("a.noarch");
            current.available = None;
            for list in [vec![], vec![current]] {
                let got = commands(m, &unchecked(list), None);
                assert_eq!(got, Err(Refused::Unchecked), "{m:?}");
            }
            assert!(!run(m, all(vec![s("a.noarch")])).unchecked);
            let got = run(m, unchecked(vec![s("a.noarch")]));
            assert!(got.unchecked && !got.commands.is_empty() && !got.nothing_outdated);
        }
    }

    #[test]
    fn what_was_chosen_is_not_else_and_hdir_among_the_rest_refuses() {
        let ch = Change::Remove(vec![s("a")]);
        let got = also_removed(Manager::Apt, &ch, vec!["a".into(), "b".into(), "b".into()]);
        assert_eq!(got, Ok(vec!["b".into()]));
        for (m, name) in [
            (Manager::Apt, "hdir"),
            (Manager::Dnf, "hdir.x86_64"),
            (Manager::Brew, "hunchulchoi/tap/hdir-gui"),
        ] {
            let got = also_removed(m, &ch, vec![name.into()]);
            assert_eq!(got, Err(Refused::Hdir(name.into())));
        }
    }

    #[test]
    fn a_shown_command_can_be_pasted() {
        let c = vec![vec![
            "brew".to_string(),
            "install".into(),
            "--".into(),
            "u/t/a@1+".into(),
            "a b".into(),
            "it's".into(),
            "~x".into(),
            "".into(),
        ]];
        assert_eq!(
            shown_lines(&c, None),
            [r"$ brew install -- u/t/a@1+ 'a b' 'it'\''s' '~x' ''"]
        );
    }

    #[test]
    fn the_shown_text_is_what_would_be_typed_under_the_server_s_name() {
        let c = run(Manager::Apt, Change::Refresh).commands;
        assert_eq!(shown_lines(&c, None), ["$ sudo apt-get update"]);
        let on = shown_lines(&c, Some("web 1\x1b[2J"));
        assert_eq!(on.len(), 2);
        assert!(on[0].contains("web 1 [2J"), "{on:?}");
        assert!(!on[0].contains('\x1b'));
        assert_eq!(on[1], "$ sudo apt-get update");
    }

    #[test]
    fn a_refusal_says_why() {
        for r in [
            Refused::Nothing,
            Refused::Unusable("-x\n".into()),
            Refused::Hdir("hdir".into()),
            Refused::Versions("kernel".into(), 3),
            Refused::Unchecked,
        ] {
            assert!(!r.message().is_empty());
            assert!(!r.message().contains('\n'));
        }
    }
}
