//! The commands that change packages (HDIR-340, `docs/packages.md` §3).
//! Everything here is pure: the window shows the commands, asks, and runs
//! them on the terminal.

use std::collections::HashSet;
use std::ffi::OsString;

use crate::i18n::t;
use crate::packages::{
    Kind, Manager, Package, field, valid_apt_name, valid_brew_name, valid_dnf_name, words,
};

/// What the person asked for. The packages are those of the list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    Upgrade(Vec<Package>),
    /// Given the whole list.
    UpgradeAll(Vec<Package>),
    Remove(Vec<Package>),
    Install {
        id: String,
        kind: Kind,
    },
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
    /// To be removed in every installed version: the id and how many.
    pub all_versions: Vec<(String, usize)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refused {
    /// Nothing was chosen.
    Nothing,
    /// A name that may not go into a command.
    Unusable(String),
    /// Removing hdir itself.
    Hdir(String),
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
        }
    }
}

impl Manager {
    /// Whether changing needs root. brew refuses to run as root.
    pub fn needs_root(self) -> bool {
        matches!(self, Manager::Apt | Manager::Dnf)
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
fn is_hdir(manager: Manager, p: &Package) -> bool {
    match manager {
        Manager::Brew => {
            p.kind == Kind::Formula
                && matches!(
                    p.id.as_str(),
                    "hunchulchoi/tap/hdir" | "hunchulchoi/tap/hdir-gui"
                )
        }
        Manager::Apt => p.id.split(':').next() == Some("hdir"),
        Manager::Dnf => p.id.rsplit_once('.').map(|(name, _)| name) == Some("hdir"),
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
    }
}

/// The manager's own upgrade of everything; for brew, when hdir is among the
/// outdated, the others by name. apt and dnf upgrade a running hdir with the
/// rest: Linux replaces the file and the running program goes on.
fn upgrade_all(manager: Manager, list: &[Package], steps: &mut Steps) {
    let outdated = || list.iter().filter(|p| p.available.is_some());
    steps.pinned = outdated()
        .filter(|p| p.pinned)
        .map(|p| p.id.clone())
        .collect();
    steps.pinned.dedup();
    steps.hdir = manager == Manager::Brew && outdated().any(|p| !p.pinned && is_hdir(manager, p));
    if !steps.hdir {
        let program = match manager {
            Manager::Brew => "brew",
            Manager::Apt => "apt-get",
            Manager::Dnf => "dnf",
        };
        steps.commands.push(words(&[program, "upgrade"]));
        return;
    }
    let mut targets = Vec::new();
    for p in outdated().filter(|p| !p.pinned && !is_hdir(manager, p)) {
        if p.usable && check(manager, &p.id).is_ok() {
            targets.push((&p.id, p.kind));
        } else {
            steps.unusable.push(p.id.clone());
        }
    }
    steps.commands = named(manager, Act::Upgrade, &targets);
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
            };
            steps.commands.push(words(refresh));
        }
        Change::Install { id, kind } => {
            check(manager, id)?;
            steps.commands = named(manager, Act::Install, &[(id, *kind)]);
        }
        Change::Upgrade(list) => {
            let chosen = chosen(manager, list)?;
            let mut targets = Vec::new();
            for p in chosen {
                if p.pinned {
                    steps.pinned.push(p.id.clone());
                } else if is_hdir(manager, p) {
                    steps.hdir = true;
                } else {
                    targets.push((&p.id, p.kind));
                }
            }
            steps.commands = named(manager, Act::Upgrade, &targets);
        }
        Change::Remove(list) => {
            let chosen = chosen(manager, list)?;
            if let Some(p) = chosen.iter().find(|p| is_hdir(manager, p)) {
                return Err(Refused::Hdir(p.id.clone()));
            }
            steps.all_versions = chosen
                .iter()
                .filter(|p| p.versions_of_id > 1)
                .map(|p| (p.id.clone(), p.versions_of_id))
                .collect();
            let targets: Vec<_> = chosen.iter().map(|p| (&p.id, p.kind)).collect();
            steps.commands = named(manager, Act::Remove, &targets);
        }
        Change::UpgradeAll(list) => upgrade_all(manager, list, &mut steps),
    }
    if manager.needs_root() && root != Some(true) {
        for command in &mut steps.commands {
            command.insert(0, "sudo".into());
        }
    }
    Ok(steps)
}

/// The commands as the person would type them, under the server's name.
pub fn shown_lines(commands: &[Vec<String>], host: Option<&str>) -> Vec<String> {
    let server = host.map(|h| {
        let h = field(h);
        crate::tr!("서버 {h}에서 실행:", "Runs on {h}:")
    });
    let typed = commands.iter().map(|c| {
        let argv: Vec<OsString> = c.iter().map(OsString::from).collect();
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
            let ch = Change::Install {
                id: "x".into(),
                kind,
            };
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
        let ch = Change::Install {
            id: "tree".into(),
            kind: Kind::System,
        };
        assert_eq!(
            lines(&run(Manager::Apt, ch)),
            [format!("{APT} install -- tree+")]
        );
        assert_eq!(
            lines(&run(Manager::Apt, Change::UpgradeAll(vec![s("a")]))),
            ["sudo apt-get upgrade"]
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
        let ch = Change::Install {
            id: "c.aarch64".into(),
            kind: Kind::System,
        };
        assert_eq!(
            lines(&run(Manager::Dnf, ch)),
            ["sudo dnf install -- c.aarch64"]
        );
        assert_eq!(
            lines(&run(Manager::Dnf, Change::UpgradeAll(vec![]))),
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
    fn nothing_chosen_is_refused() {
        for ch in [Change::Upgrade(vec![]), Change::Remove(vec![])] {
            for m in [Manager::Brew, Manager::Apt, Manager::Dnf] {
                assert_eq!(commands(m, &ch, None), Err(Refused::Nothing));
            }
        }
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
            let ch = Change::Install {
                id: id.into(),
                kind: Kind::Formula,
            };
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
        let got = run(Manager::Apt, Change::UpgradeAll(vec![held.clone()]));
        assert_eq!(got.pinned, ["held"]);
        // removing it is the manager's to allow
        let got = run(Manager::Brew, Change::Remove(vec![held]));
        assert_eq!(lines(&got), ["brew uninstall --formula -- held"]);
    }

    #[test]
    fn removing_several_versions_is_told_and_a_name_goes_in_once() {
        let mut k = s("kernel.aarch64");
        k.versions_of_id = 2;
        let got = run(Manager::Dnf, Change::Remove(vec![k.clone(), k.clone()]));
        assert_eq!(lines(&got), ["sudo dnf remove -- kernel.aarch64"]);
        assert_eq!(got.all_versions, [("kernel.aarch64".to_string(), 2)]);
        assert!(
            run(Manager::Dnf, Change::Upgrade(vec![k]))
                .all_versions
                .is_empty()
        );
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
        let got = run(Manager::Brew, Change::UpgradeAll(list.clone()));
        assert_eq!(lines(&got), ["brew upgrade"]);
        assert!(!got.hdir);
        assert_eq!(got.pinned, ["held"]);
        list.push(f("hunchulchoi/tap/hdir-gui"));
        let got = run(Manager::Brew, Change::UpgradeAll(list));
        assert_eq!(
            lines(&got),
            ["brew upgrade --formula -- a", "brew upgrade --cask -- b"]
        );
        assert!(got.hdir);
        assert_eq!(got.unusable, ["odd name"]);
        let only = vec![f("hunchulchoi/tap/hdir")];
        let got = run(Manager::Brew, Change::UpgradeAll(only));
        assert!(got.commands.is_empty() && got.hdir);
        // on Linux a running program may be replaced: apt and dnf upgrade all
        let got = run(Manager::Apt, Change::UpgradeAll(vec![s("hdir")]));
        assert_eq!(lines(&got), ["sudo apt-get upgrade"]);
        assert!(!got.hdir);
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
        ] {
            assert!(!r.message().is_empty());
            assert!(!r.message().contains('\n'));
        }
    }
}
