//! Searching for packages to install (HDIR-340, `docs/packages.md`): the
//! commands and what they print. Pure; running them is
//! [`crate::packages_run::search`].

use std::collections::{HashMap, HashSet};

use crate::packages::{
    Kind, Manager, field, lines, valid_apt_name, valid_brew_name, valid_dnf_name, words,
};
use crate::packages_npm;
use crate::packages_py;
use crate::packages_winget;

/// The most that is listed.
pub const MAX_FOUND: usize = 500;

/// A package a search found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub name: String,
    pub id: String,
    pub kind: Kind,
    pub description: String,
    pub installed: bool,
    /// apt: not installed itself, but for this other architecture (`i386`).
    pub other_arch: Option<String>,
    pub usable: bool,
}

/// What a search answers.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Results {
    pub found: Vec<Found>,
    pub notes: Vec<String>,
    /// How many there were before the list was cut at [`MAX_FOUND`].
    pub total: usize,
    /// What is installed could not be read: not marked is then not known.
    pub installed_unknown: bool,
}

/// The most of a text that is searched for.
const MAX_TEXT: usize = 100;

const ARCHES: [&str; 7] = [
    "noarch", "x86_64", "aarch64", "i686", "ppc64le", "s390x", "armv7hl",
];

/// Strip a trailing dnf architecture suffix (e.g. `.x86_64`, `.aarch64`,
/// `.noarch`) when present.
pub(crate) fn strip_dnf_arch(id: &str) -> &str {
    id.rsplit_once('.')
        .filter(|(_, arch)| ARCHES.contains(arch))
        .map_or(id, |(name, _)| name)
}

/// Lower case, with nothing but what tells names apart.
fn simplified(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric() || "@+".contains(*c))
        .flat_map(char::to_lowercase)
        .collect()
}

/// `word` as an extended regex that means only itself.
fn escape(word: &str) -> String {
    let mut out = String::new();
    for c in word.chars() {
        if r"\.[]{}()*+?^$|".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// The commands that search for `text`, each with the kind it finds. None
/// when there is nothing in the text to search for.
pub fn search_args(manager: Manager, text: &str) -> Vec<(Kind, Vec<String>)> {
    // control characters separate words; a text is never long
    let text: String = text
        .chars()
        .take(MAX_TEXT)
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let split = text.split_whitespace();
    if manager == Manager::Winget {
        let command = packages_winget::search_args(&text);
        return command.map(|c| (Kind::Winget, c)).into_iter().collect();
    }
    let command = |head: &[&str], rest: Vec<String>| {
        let mut command = words(head);
        command.extend(rest);
        command
    };
    match manager {
        // brew drops all but these before it compares, and takes `/x/` for a
        // regex: what it compares is what it is given. Nothing left would
        // match everything
        Manager::Brew => {
            let word: String = text
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || "@+".contains(*c))
                .map(|c| c.to_ascii_lowercase())
                .collect();
            if word.is_empty() {
                return Vec::new();
            }
            [(Kind::Formula, "--formula"), (Kind::Cask, "--cask")]
                .map(|(kind, option)| {
                    let head = ["brew", "search", option, "--"];
                    (kind, command(&head, vec![word.clone()]))
                })
                .into()
        }
        // every word must match; each is an extended regex
        Manager::Apt => {
            let plain: Vec<String> = split.map(escape).collect();
            if plain.is_empty() {
                return Vec::new();
            }
            let head = ["apt-cache", "search", "--"];
            vec![(Kind::System, command(&head, plain))]
        }
        // globs, and dnf5 stumbles over a lone `(`; dnf 4 takes a first `-`
        // for an option even after `--`
        Manager::Dnf => {
            let plain: Vec<String> = split
                .map(|w| w.replace(|c| r"()[]{}\*?|^$".contains(c), ""))
                .filter(|w| w.chars().any(char::is_alphanumeric))
                .map(|w| {
                    if w.starts_with('-') {
                        format!("*{w}*")
                    } else {
                        w
                    }
                })
                .collect();
            if plain.is_empty() {
                return Vec::new();
            }
            let head = ["dnf", "-q", "search", "--"];
            vec![(Kind::System, command(&head, plain))]
        }
        Manager::Npm => packages_npm::search_args(&text)
            .map(|c| (Kind::Npm, c))
            .into_iter()
            .collect(),
        // (they have no search: [`py_found`])
        Manager::Winget | Manager::Pipx | Manager::Uv => Vec::new(),
    }
}

/// `brew list` of the installed ids of one kind.
pub fn brew_list_args(kind: Kind) -> Vec<String> {
    let option = match kind {
        Kind::Cask => "--cask",
        _ => "--formula",
    };
    words(&["brew", "list", option, "--full-name", "-1"])
}

/// What `winget search` printed, nothing marked installed, and how many rows
/// were not understood. `None`: that is no table.
pub fn parse_winget_found(out: &[u8]) -> Option<(Vec<Found>, usize)> {
    let (names, unread) = packages_winget::names(out)?;
    let found = names.into_iter().map(|(name, id)| Found {
        usable: packages_winget::valid_id(&id),
        name,
        id,
        kind: Kind::Winget,
        description: String::new(),
        installed: false,
        other_arch: None,
    });
    Some((found.collect(), unread))
}

/// What `npm search` found, nothing marked installed.
pub fn npm_found(names: Vec<(String, String)>) -> Vec<Found> {
    let one = |(id, description): (String, String)| Found {
        usable: packages_npm::valid_name(&id),
        name: id.clone(),
        id,
        kind: Kind::Npm,
        description,
        installed: false,
        other_arch: None,
    };
    names.into_iter().map(one).collect()
}

/// For pipx and uv, which have no search: the name that was typed. Whether
/// there is such a package is seen when it is installed.
pub fn py_found(kind: Kind, text: &str) -> Vec<Found> {
    let one = |id: String| Found {
        usable: true,
        name: id.clone(),
        id,
        kind,
        description: String::new(),
        installed: false,
        other_arch: None,
    };
    packages_py::named(text).map(one).into_iter().collect()
}

/// What a search command printed, nothing marked installed (winget's:
/// [`parse_winget_found`], npm's: [`npm_found`]).
pub fn parse_found(manager: Manager, kind: Kind, out: &[u8]) -> Vec<Found> {
    lines(out)
        .iter()
        .filter_map(|line| {
            let (id, description) = match manager {
                Manager::Brew if line.starts_with("==>") => return None,
                Manager::Brew => (line.split_whitespace().next()?, ""),
                Manager::Apt => line.split_once(" - ")?,
                // dnf5 has a tab, dnf 4 ` : `, an older dnf5 `: `
                Manager::Dnf if line.starts_with("Matched fields:") => return None,
                Manager::Dnf => line
                    .split_once('\t')
                    .or_else(|| line.split_once(" : "))
                    .or_else(|| line.split_once(": "))?,
                Manager::Winget | Manager::Npm | Manager::Pipx | Manager::Uv => return None,
            };
            let id = id.trim();
            if id.is_empty() || id.contains(char::is_whitespace) {
                return None;
            }
            let usable = match manager {
                Manager::Brew => valid_brew_name(id),
                Manager::Apt => valid_apt_name(id),
                Manager::Dnf => valid_dnf_name(id),
                Manager::Winget | Manager::Npm | Manager::Pipx | Manager::Uv => false,
            };
            let name = match manager {
                Manager::Brew => id.rsplit('/').next().unwrap_or(id),
                _ => id,
            };
            Some(Found {
                name: field(name),
                id: field(id),
                kind,
                description: field(description.trim()),
                installed: false,
                other_arch: None,
                usable,
            })
        })
        .collect()
}

/// What is to be said about a text that is not searched for as it is.
pub fn text_notes(manager: Manager, text: &str) -> Vec<String> {
    let mut notes = Vec::new();
    if text.chars().count() > MAX_TEXT {
        notes.push(crate::tr!(
            "검색어가 길어 앞의 {MAX_TEXT}자만 찾음",
            "Only the first {MAX_TEXT} characters are searched for"
        ));
    }
    let name = manager.name();
    if manager.py().is_some() {
        notes.push(match packages_py::named(text) {
            Some(_) => crate::tr!(
                "{name}에는 검색이 없어 적은 이름을 그대로 보임: 있는 패키지인지는 설치할 때 알 수 있음",
                "{name} has no search, so this is the name you typed: whether it exists shows when it is installed"
            ),
            None => crate::tr!(
                "{name}에는 검색이 없음: 패키지 이름을 그대로 적으세요",
                "{name} has no search: type the exact name of a package"
            ),
        });
    } else if !text.trim().is_empty() && search_args(manager, text).is_empty() {
        notes.push(crate::tr!(
            "{name}(으)로 찾을 수 있는 글자가 없어 검색하지 않음",
            "Nothing was searched: {name} cannot look for this text"
        ));
    }
    notes
}

/// Mark what is in `there`, the installed by their ids. apt's search names a
/// package alone, and its installed list adds the architecture to one that is
/// not the system's own (`libc6:i386`): that one is told apart, as installed
/// for another architecture only, and the package itself can still be.
pub fn mark_installed(manager: Manager, found: &mut [Found], there: &HashSet<(String, Kind)>) {
    let mut others: HashMap<(&str, Kind), &str> = HashMap::new();
    // with the system's own architecture unknown, every id has one
    let native_known = there.iter().any(|(id, _)| !id.contains(':'));
    if manager == Manager::Apt && native_known {
        for (id, kind) in there {
            if let Some((name, arch)) = id.split_once(':') {
                // the same one each time, of several
                let at = others.entry((name, *kind)).or_insert(arch);
                *at = (*at).min(arch);
            }
        }
    }
    for f in found {
        f.installed = there.contains(&(f.id.clone(), f.kind));
        f.other_arch = match f.installed {
            true => None,
            false => others
                .get(&(f.id.as_str(), f.kind))
                .map(|a| (*a).to_string()),
        };
    }
}

/// Each package once, those named like `text` first, no more than
/// [`MAX_FOUND`].
pub fn order(found: Vec<Found>, text: &str) -> Results {
    let wanted = simplified(text);
    // 0: the name itself, 1: begins so, 2: holds it, 3: found otherwise
    let rank = |f: &Found| {
        let name = simplified(strip_dnf_arch(&f.name));
        match () {
            _ if wanted.is_empty() => 3,
            _ if name == wanted => 0,
            _ if name.starts_with(&wanted) => 1,
            _ if name.contains(&wanted) => 2,
            _ => 3,
        }
    };
    let mut seen = HashSet::new();
    let mut found: Vec<Found> = found
        .into_iter()
        .filter(|f| seen.insert((f.id.clone(), f.kind)))
        .collect();
    found.sort_by_cached_key(|f| (rank(f), f.name.to_lowercase(), f.kind));
    let mut notes = Vec::new();
    let all = found.len();
    if all > MAX_FOUND {
        found.truncate(MAX_FOUND);
        found.shrink_to_fit();
        notes.push(crate::tr!(
            "{all}개 중 {MAX_FOUND}개만 표시: 검색어를 더 입력하세요",
            "Showing {MAX_FOUND} of {all}: type more to narrow it down"
        ));
    }
    Results {
        found,
        notes,
        total: all,
        installed_unknown: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::packages::parse_apt_installed;

    /// Rows as `dpkg-query` prints them (see `packages::tests::DPKG`), with a
    /// package that is there only as i386.
    #[test]
    fn apt_s_package_of_another_architecture_only_is_told_apart() {
        let list = parse_apt_installed(
            b"installed\tinstall\tdpkg\tarm64\t1.22.6ubuntu6.7\tDebian package management system\n\
installed\tinstall\tlibwine\ti386\t9.0~repack-4build3\tWindows API implementation - library\n",
        )
        .unwrap();
        let there = list.into_iter().map(|p| (p.id, p.kind)).collect();
        let mut found = parse_found(
            Manager::Apt,
            Kind::System,
            b"libwine - Windows API implementation - library\nlibwine-dev - development files\n",
        );
        mark_installed(Manager::Apt, &mut found, &there);
        let marked: Vec<_> = (found.iter())
            .map(|f| (f.id.as_str(), f.installed, f.other_arch.as_deref()))
            .collect();
        assert_eq!(
            marked,
            [
                ("libwine", false, Some("i386")),
                ("libwine-dev", false, None)
            ]
        );
    }

    fn args(m: Manager, text: &str) -> Vec<String> {
        search_args(m, text)
            .into_iter()
            .map(|(_, a)| a.join(" "))
            .collect()
    }

    #[test]
    fn brew_gets_only_what_it_compares() {
        assert_eq!(
            args(Manager::Brew, " Lazy-Janitor "),
            [
                "brew search --formula -- lazyjanitor",
                "brew search --cask -- lazyjanitor"
            ]
        );
        // never a regex, a tap, a file or an option
        for (text, sent) in [
            ("/x/", "x"),
            ("-x", "x"),
            ("a/b/c", "abc"),
            ("g++ 14", "g++14"),
        ] {
            assert_eq!(
                args(Manager::Brew, text)[0],
                format!("brew search --formula -- {sent}"),
                "{text}"
            );
        }
    }

    #[test]
    fn apt_gets_each_word_as_a_plain_regex() {
        assert_eq!(
            args(Manager::Apt, "g++  lib.so"),
            [r"apt-cache search -- g\+\+ lib\.so"]
        );
        let a = search_args(Manager::Apt, r#"-x (a) [b] {c} ^$|*?\ it's "한글" x/y"#);
        assert_eq!(
            a[0].1[3..],
            [
                "-x",
                r"\(a\)",
                r"\[b\]",
                r"\{c\}",
                r"\^\$\|\*\?\\",
                "it's",
                "\"한글\"",
                "x/y"
            ]
        );
    }

    #[test]
    fn dnf_gets_words_that_are_no_pattern_and_no_option() {
        assert_eq!(
            args(Manager::Dnf, r"tree (sit*ter) \ [ -x --help"),
            ["dnf -q search -- tree sitter *-x* *--help*"]
        );
        assert_eq!(args(Manager::Dnf, "한글"), ["dnf -q search -- 한글"]);
    }

    #[test]
    fn a_text_with_nothing_to_look_for_searches_nothing() {
        for m in [Manager::Brew, Manager::Apt, Manager::Dnf] {
            for text in ["", "  \t\n"] {
                assert!(search_args(m, text).is_empty(), "{m:?} {text:?}");
            }
        }
        // brew would compare nothing and name everything
        for text in ["한글", "/", ".*", "( )", "-"] {
            assert!(search_args(Manager::Brew, text).is_empty(), "{text}");
        }
        assert!(search_args(Manager::Dnf, "( [*] )").is_empty());
    }

    #[test]
    fn a_control_character_or_an_endless_text_does_not_reach_a_command() {
        let a = search_args(Manager::Apt, "a\u{0}b\u{1b}c");
        assert_eq!(a[0].1[3..], ["a", "b", "c"]);
        let long = "x".repeat(100_000);
        assert!(search_args(Manager::Apt, &long)[0].1[3].len() <= 200);
    }

    #[test]
    fn a_text_that_is_cut_or_holds_nothing_to_look_for_is_told() {
        for m in [Manager::Brew, Manager::Apt, Manager::Dnf] {
            assert!(text_notes(m, "tree").is_empty());
            assert!(text_notes(m, "  ").is_empty(), "nothing was typed");
            assert_eq!(text_notes(m, &"x".repeat(101)).len(), 1);
            assert!(text_notes(m, &"x".repeat(100)).is_empty());
        }
        assert_eq!(text_notes(Manager::Brew, "한글").len(), 1);
        assert_eq!(text_notes(Manager::Dnf, "-- *").len(), 1);
        assert!(text_notes(Manager::Apt, "한글").is_empty());
    }

    #[test]
    fn a_word_of_signs_is_no_word_for_dnf() {
        assert_eq!(
            args(Manager::Dnf, "- -- + . 한 c++"),
            ["dnf -q search -- 한 c++"]
        );
        assert!(search_args(Manager::Dnf, "-- ++ .").is_empty());
    }

    #[test]
    fn the_installed_of_brew_are_asked_in_full_names() {
        assert_eq!(
            brew_list_args(Kind::Formula).join(" "),
            "brew list --formula --full-name -1"
        );
        assert_eq!(
            brew_list_args(Kind::Cask).join(" "),
            "brew list --cask --full-name -1"
        );
    }

    fn names(f: &[Found]) -> Vec<(&str, &str, &str)> {
        f.iter()
            .map(|f| (f.name.as_str(), f.id.as_str(), f.description.as_str()))
            .collect()
    }

    #[test]
    fn brew_s_names_are_read() {
        let out = b"==> Formulae\nripgrep\nhunchulchoi/tap/hdir\n\n-bad\n";
        let f = parse_found(Manager::Brew, Kind::Formula, out);
        assert_eq!(
            names(&f),
            [
                ("ripgrep", "ripgrep", ""),
                ("hdir", "hunchulchoi/tap/hdir", ""),
                ("-bad", "-bad", "")
            ]
        );
        assert_eq!(
            f.iter().map(|f| f.usable).collect::<Vec<_>>(),
            [true, true, false]
        );
        assert!(f.iter().all(|f| f.kind == Kind::Formula && !f.installed));
    }

    #[test]
    fn apt_s_names_and_summaries_are_read() {
        let out = b"g++ - GNU C++ compiler - the default\nbad_name - x\nno summary line\n";
        let f = parse_found(Manager::Apt, Kind::System, out);
        assert_eq!(
            names(&f),
            [
                ("g++", "g++", "GNU C++ compiler - the default"),
                ("bad_name", "bad_name", "x")
            ]
        );
        assert!(f[0].usable && !f[1].usable);
    }

    #[test]
    fn dnf_4_and_5_are_read_without_their_headings() {
        let four = b"========= Name Exactly Matched: tree =========\n\
tree.aarch64 : File system tree viewer : really\n\
====== Summary Matched: tree ======\n\
dtc.aarch64 : Device Tree Compiler\n";
        let five = b"Matched fields: name (exact), summary\n \
tree.aarch64\tFile system tree viewer : really\nMatched fields: summary\n \
dtc.aarch64: Device Tree Compiler\n";
        for out in [&four[..], &five[..]] {
            let f = parse_found(Manager::Dnf, Kind::System, out);
            assert_eq!(
                names(&f),
                [
                    (
                        "tree.aarch64",
                        "tree.aarch64",
                        "File system tree viewer : really"
                    ),
                    ("dtc.aarch64", "dtc.aarch64", "Device Tree Compiler")
                ]
            );
            assert!(f.iter().all(|f| f.usable));
        }
    }

    fn found(id: &str, kind: Kind) -> Found {
        Found {
            name: id.rsplit('/').next().unwrap().into(),
            id: id.into(),
            kind,
            description: String::new(),
            installed: false,
            other_arch: None,
            usable: true,
        }
    }

    fn ids(r: &Results) -> Vec<&str> {
        r.found.iter().map(|f| f.id.as_str()).collect()
    }

    #[test]
    fn what_is_named_like_the_text_comes_first_and_once() {
        let f = |id| found(id, Kind::Formula);
        let r = order(
            vec![
                f("zeta"),
                f("git-tree"),
                f("treecc"),
                f("u/t/tree"),
                f("zeta"),
                found("zeta", Kind::Cask),
            ],
            "Tree",
        );
        assert_eq!(ids(&r), ["u/t/tree", "treecc", "git-tree", "zeta", "zeta"]);
        assert!(r.notes.is_empty());
        // dnf's names end in the architecture
        let s = |id| found(id, Kind::System);
        let r = order(vec![s("atree.noarch"), s("tree.x86_64")], "tree");
        assert_eq!(ids(&r), ["tree.x86_64", "atree.noarch"]);
    }

    #[test]
    fn too_many_are_cut_and_told() {
        let mut all: Vec<Found> = (0..MAX_FOUND + 5)
            .map(|i| found(&format!("p{i:04}"), Kind::System))
            .collect();
        all.push(found("tree", Kind::System));
        let r = order(all, "tree");
        assert_eq!(r.found.len(), MAX_FOUND);
        assert_eq!(r.total, MAX_FOUND + 6);
        assert!(r.found.capacity() < r.total, "the rest is let go");
        assert_eq!(r.found[0].id, "tree");
        assert_eq!(r.notes.len(), 1);
    }
}
