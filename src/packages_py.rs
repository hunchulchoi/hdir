//! Command line programs from PyPI: those of `pipx` and of `uv tool`
//! (HDIR-434, `docs/packages.md`). Pure. The packages of a project or of the
//! system's Python are not theirs.
//!
//! `pipx list --json` holds the options of each install, and an address with
//! a password can be among them: nothing of that answer is ever shown but
//! names and versions.

use serde_json::Value;

use crate::i18n::t;
use crate::packages::{Kind, Package, PackagesError, classify, field, lines, words};

/// Which of the two.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tool {
    Pipx,
    Uv,
}

const LIMITS: &str = "--show-version-specifiers";

/// What is installed. Asks nobody.
pub fn list_args(tool: Tool) -> Vec<String> {
    words(match tool {
        Tool::Pipx => &["pipx", "list", "--json"],
        // (the requirement tells what an upgrade leaves at its version)
        Tool::Uv => &[
            "uv",
            "tool",
            "list",
            LIMITS,
            "--offline",
            "--color",
            "never",
        ],
    })
}

/// [`list_args`] for a uv that does not know the option for the limits
/// (0.4.0); `None`: that is not what `code` and `err` say.
pub fn old_uv_list_args(tool: Tool, code: Option<i32>, err: &[u8]) -> Option<Vec<String>> {
    let said = String::from_utf8_lossy(err);
    let unknown = said.contains("unexpected argument") && said.contains(LIMITS);
    let old = tool == Tool::Uv && code != Some(0) && unknown;
    old.then(|| {
        let mut args = list_args(tool);
        args.retain(|a| a != LIMITS);
        args
    })
}

/// Which pipx it is.
pub fn version_args() -> Vec<String> {
    words(&["pipx", "--version"])
}

/// Whether a pipx only reads when it lists. Before 1.5 it first looks after
/// the pip it shares among its programs, and fetches a newer one when that is
/// a month old. A version that is not understood counts as such.
pub fn lists_quietly(out: &[u8]) -> bool {
    let said = String::from_utf8_lossy(out);
    let mut parts = said.trim().split('.').map(|p| p.parse::<u32>().ok());
    let version = (parts.next().flatten(), parts.next().flatten());
    matches!(version, (Some(major), Some(minor)) if (major, minor) >= (1, 5))
}

/// Why the offline mode does not even let an old pipx read its list.
pub fn old_pipx_offline() -> String {
    crate::config::offline_msg(t(
        "1.5보다 오래된 pipx는 목록을 읽거나 지울 때도 pip를 새로 받을 수 있어 실행하지 않음",
        "a pipx older than 1.5 may fetch a newer pip even to list or remove, so it is not run",
    ))
}

/// Whether `id` may go into a command: a name of PyPI. Other words are read
/// as a folder, a file, an address or a repository, or as an option.
pub fn valid_name(id: &str) -> bool {
    let edge = |c: Option<char>| c.is_some_and(|c| c.is_ascii_alphanumeric());
    let lower = id.to_ascii_lowercase();
    let file = [".whl", ".zip", ".gz", ".tgz", ".bz2", ".xz", ".tar"];
    edge(id.chars().next())
        && edge(id.chars().last())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        && !file.iter().any(|end| lower.ends_with(end))
        && id.len() <= 200
}

/// `text` as PyPI writes a name; `None`: it is none. There is no search:
/// what was typed is the one thing that is found.
pub fn named(text: &str) -> Option<String> {
    let text = text.trim();
    let parts = text.split(['-', '_', '.']).filter(|p| !p.is_empty());
    valid_name(text).then(|| parts.collect::<Vec<_>>().join("-").to_ascii_lowercase())
}

/// Why the offline mode does not let them fetch: which index they ask is not
/// known.
pub fn offline_why() -> String {
    crate::config::offline_msg(t(
        "pipx와 uv가 묻는 저장소를 알 수 없어 받지 않음",
        "the index pipx and uv ask is not known, so nothing is fetched",
    ))
}

/// The commands that install the newest of these. `uv` takes one name, and so
/// does pipx before 1.4.
pub fn install_args(tool: Tool, ids: &[&str]) -> Vec<Vec<String>> {
    match tool {
        Tool::Pipx => each(&["pipx", "install"], ids),
        Tool::Uv => each(&["uv", "tool", "install"], ids),
    }
}

/// The commands that upgrade these. uv stays in the limits of the install;
/// pipx drops them ([`is_held`]), and takes one name before 1.6. Older ones of
/// both do not ask the index of the install, but the usual one.
pub fn upgrade_args(tool: Tool, ids: &[&str]) -> Vec<Vec<String>> {
    match tool {
        Tool::Pipx => each(&["pipx", "upgrade"], ids),
        Tool::Uv => together(&["uv", "tool", "upgrade"], ids),
    }
}

/// The commands that remove these. `pipx` takes one name.
pub fn remove_args(tool: Tool, ids: &[&str]) -> Vec<Vec<String>> {
    match tool {
        Tool::Pipx => each(&["pipx", "uninstall"], ids),
        Tool::Uv => together(&["uv", "tool", "uninstall"], ids),
    }
}

fn together(head: &[&str], ids: &[&str]) -> Vec<Vec<String>> {
    match ids {
        [] => Vec::new(),
        _ => vec![words(&[head, ids].concat())],
    }
}

fn each(head: &[&str], ids: &[&str]) -> Vec<Vec<String>> {
    ids.iter()
        .map(|id| words(&[head, &[id]].concat()))
        .collect()
}

/// What an answer to [`list_args`] told.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Installed {
    pub packages: Vec<Package>,
    /// Something is there that could not be read, or is broken: the list may
    /// lack it.
    pub lacks: bool,
    /// Which of them have a limit was not told ([`old_uv_list_args`]).
    pub limits_unknown: bool,
}

/// The answer to [`list_args`].
pub fn parse_installed(
    tool: Tool,
    code: Option<i32>,
    out: &[u8],
    err: &[u8],
) -> Result<Installed, PackagesError> {
    match tool {
        Tool::Pipx => pipx_installed(code, out, err),
        Tool::Uv => uv_installed(code, out, err),
    }
}

fn package(kind: Kind, id: &str, version: &str, held: bool) -> Package {
    Package {
        name: field(id),
        id: field(id),
        kind,
        installed: field(version),
        available: None,
        description: String::new(),
        pinned: held,
        usable: valid_name(id),
        versions_of_id: 1,
        requested: true,
    }
}

/// It ends with an error when one of them is broken and lists the others all
/// the same.
fn pipx_installed(code: Option<i32>, out: &[u8], err: &[u8]) -> Result<Installed, PackagesError> {
    let answer = serde_json::from_slice::<Value>(out).ok();
    let Some(all) = answer.as_ref().and_then(|a| a["venvs"].as_object()) else {
        return Err(match code {
            Some(0) => PackagesError::Unreadable,
            _ => classify(code, &String::from_utf8_lossy(err)),
        });
    };
    let mut got = Installed {
        lacks: code != Some(0),
        ..Installed::default()
    };
    for (id, venv) in all {
        let main = &venv["metadata"]["main_package"];
        let Some(version) = main["package_version"].as_str() else {
            got.lacks = true;
            continue;
        };
        let held = main["pinned"].as_bool() == Some(true)
            || main["package_or_url"].as_str().is_some_and(is_held);
        got.packages.push(package(Kind::Pipx, id, version, held));
    }
    Ok(got)
}

/// What pipx was asked for has a limit, which its upgrade would drop for
/// good, or comes from elsewhere than an index (`name @ address`).
fn is_held(asked: &str) -> bool {
    let asked = asked.split(';').next().unwrap_or("").trim();
    let (name, rest) = asked.split_once('[').unwrap_or((asked, "]"));
    !valid_name(name.trim()) || !rest.ends_with(']')
}

/// The same of what uv says was required: its upgrade stays in a range, so
/// only one version and another place are held.
fn is_held_by_uv(required: &str) -> bool {
    // (0.4.10 to 0.5 write `[required: ]` where there is no limit)
    let required = required.trim();
    let range = required.is_empty() || required.starts_with(['<', '>', '=', '!', '~']);
    is_exact(required) || !range
}

/// `==1.2`, but not `==1.*`.
fn is_exact(asked: &str) -> bool {
    asked
        .split_once("==")
        .is_some_and(|(_, version)| !version.contains('*'))
}

/// `black v24.2.0 [required: ==24.2.0]`, then `- ` and a program for each.
fn uv_installed(code: Option<i32>, out: &[u8], err: &[u8]) -> Result<Installed, PackagesError> {
    if code != Some(0) {
        return Err(classify(code, &String::from_utf8_lossy(err)));
    }
    // a broken one is only told of there, not always as a warning
    let mut got = Installed {
        lacks: String::from_utf8_lossy(err)
            .lines()
            .any(|l| !l.trim().is_empty() && l.trim() != "No tools installed"),
        ..Installed::default()
    };
    for line in lines(out) {
        // (an address can end with a line break before its `]`)
        if line.trim().is_empty() || line.starts_with("- ") || line.trim_start().starts_with(']') {
            continue;
        }
        let mut words = line.splitn(3, ' ');
        let (id, version) = (words.next(), words.next());
        let version = version.and_then(|v| v.strip_prefix('v'));
        let (Some(id), Some(version)) = (id, version) else {
            got.lacks = true;
            continue;
        };
        let held = words.next().is_some_and(|rest| {
            let asked = rest.split_once("[required: ").map(|(_, a)| a);
            asked.is_some_and(|a| is_held_by_uv(a.split(']').next().unwrap_or("")))
        });
        got.packages.push(package(Kind::Uv, id, version, held));
    }
    Ok(got)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines_of(all: Vec<Vec<String>>) -> Vec<String> {
        all.iter().map(|c| c.join(" ")).collect()
    }

    #[test]
    fn only_names_go_into_a_command() {
        for good in ["black", "a", "ruff-lsp", "zope.interface", "My_Tool2"] {
            assert!(valid_name(good), "{good}");
        }
        for bad in [
            "",
            "-e",
            "--index-url",
            ".",
            "..",
            "./black",
            "a/b",
            "a\\b",
            "black==24.2",
            "black[d]",
            "black @ https://x",
            "git+https://x/y",
            "black.whl",
            "black-1.0.tar.gz",
            "black-",
            "한글",
            "a b",
            "a\nb",
            "$(id)",
        ] {
            assert!(!valid_name(bad), "{bad}");
        }
    }

    #[test]
    fn what_was_typed_is_a_name_or_nothing() {
        assert_eq!(named(" My_Tool.x "), Some("my-tool-x".into()));
        assert_eq!(named("a--b"), Some("a-b".into()));
        for none in ["", "  ", "two words", "black==1", "-e", "./x", "한글"] {
            assert_eq!(named(none), None, "{none}");
        }
    }

    #[test]
    fn each_command_takes_as_many_names_as_its_tool() {
        let ids = ["black", "ruff"];
        let pipx = |f: fn(Tool, &[&str]) -> Vec<Vec<String>>| lines_of(f(Tool::Pipx, &ids));
        let uv = |f: fn(Tool, &[&str]) -> Vec<Vec<String>>| lines_of(f(Tool::Uv, &ids));
        assert_eq!(
            pipx(install_args),
            ["pipx install black", "pipx install ruff"]
        );
        assert_eq!(
            pipx(upgrade_args),
            ["pipx upgrade black", "pipx upgrade ruff"]
        );
        assert_eq!(
            pipx(remove_args),
            ["pipx uninstall black", "pipx uninstall ruff"]
        );
        assert_eq!(
            uv(install_args),
            ["uv tool install black", "uv tool install ruff"]
        );
        assert_eq!(uv(upgrade_args), ["uv tool upgrade black ruff"]);
        assert_eq!(uv(remove_args), ["uv tool uninstall black ruff"]);
        // without a name some would take all
        for tool in [Tool::Pipx, Tool::Uv] {
            for f in [install_args, upgrade_args, remove_args] {
                assert!(f(tool, &[]).is_empty());
            }
        }
    }

    const PIPX: &str = r#"{
    "pipx_spec_version": "0.1",
    "venvs": {
        "black": {"metadata": {"injected_packages": {"extra": {"package": "extra", "package_version": "9"}},
            "main_package": {"package": "black", "package_or_url": "black[d]", "package_version": "24.2.0",
                "pip_args": ["--index-url", "https://me:secret@pypi.corp/simple"]}}},
        "ours": {"metadata": {"main_package": {"package": "ours",
            "package_or_url": "git+https://me:secret@git.corp/ours", "package_version": "1.0"}}},
        "ruff": {"metadata": {"main_package": {"package": "ruff", "package_or_url": "ruff",
            "package_version": "0.3.0", "pinned": true}}},
        "tox": {"metadata": {"main_package": {"package": "tox", "package_or_url": "tox==4.1",
            "package_version": "4.1.0"}}},
        "odd": {"metadata": {"main_package": {"package": "odd", "package_version": null}}}
    }
}"#;

    #[test]
    fn pipx_lists_its_programs_and_nothing_secret() {
        let got = parse_installed(Tool::Pipx, Some(0), PIPX.as_bytes(), b"").unwrap();
        let rows: Vec<_> = (got.packages.iter())
            .map(|p| (p.id.as_str(), p.installed.as_str(), p.pinned))
            .collect();
        assert_eq!(
            rows,
            [
                ("black", "24.2.0", false),
                ("ours", "1.0", true),
                ("ruff", "0.3.0", true),
                ("tox", "4.1.0", true),
            ]
        );
        assert!(got.lacks, "odd");
        assert!(
            got.packages
                .iter()
                .all(|p| p.usable && p.kind == Kind::Pipx)
        );
        assert!(!format!("{got:?}").contains("secret"));
    }

    #[test]
    fn what_an_upgrade_would_not_move_is_held() {
        for free in ["black", "black[d]", "black[d,x]", "zope.interface"] {
            assert!(!is_held(free), "{free}");
        }
        for held in [
            "black==24.2",
            "black[d]==24.2",
            "black<25",
            "black [d] >= 24",
            "black~=24.1",
            "black @ https://x/black.whl",
            "black@git+https://x/black",
            "git+https://x/black",
            "./black",
            "/home/me/black",
            "C:\\black",
            "black.whl",
            "",
        ] {
            assert!(is_held(held), "{held}");
        }
    }

    #[test]
    fn uv_holds_one_version_and_what_is_from_elsewhere() {
        for (required, held) in [
            ("", false),
            ("<24.3.0", false),
            (">=24, <25", false),
            ("==4.*", false),
            ("~=4.1", false),
            ("==4.1", true),
            ("===4.1", true),
            (" git+https://x/black?rev=main", true),
            ("file:///home/me/black", true),
            (" https://x/black-24.whl", true),
        ] {
            let list = format!("black v24.2.0 [required: {required}]\n- black\n");
            let got = parse_installed(Tool::Uv, Some(0), list.as_bytes(), b"").unwrap();
            assert_eq!(got.packages[0].pinned, held, "{required}");
            assert!(!got.lacks);
        }
        // as a folder in a repository is written
        let list = b"x v1 [required:  git+https://x/y#subdirectory=z\n]\n- x\n";
        let got = parse_installed(Tool::Uv, Some(0), list, b"").unwrap();
        assert!(got.packages.len() == 1 && got.packages[0].pinned && !got.lacks);
    }

    #[test]
    fn an_old_uv_is_asked_without_the_limits() {
        let err = b"error: unexpected argument '--show-version-specifiers' found\n";
        let args = old_uv_list_args(Tool::Uv, Some(2), err).unwrap().join(" ");
        assert_eq!(args, "uv tool list --offline --color never");
        assert_eq!(old_uv_list_args(Tool::Uv, Some(0), err), None);
        assert_eq!(old_uv_list_args(Tool::Pipx, Some(2), err), None);
        let other = b"error: unexpected argument '--color' found\n";
        assert_eq!(old_uv_list_args(Tool::Uv, Some(2), other), None);
    }

    #[test]
    fn an_old_pipx_is_told_by_its_version() {
        for (said, quiet) in [
            ("1.5.0\n", true),
            ("1.18.8", true),
            ("1.10.0.dev0", true),
            ("2.0.0", true),
            ("1.4.3\n", false),
            ("1.0.0", false),
            ("0.15.4.0", false),
            ("", false),
            ("pipx", false),
        ] {
            assert_eq!(lists_quietly(said.as_bytes()), quiet, "{said}");
        }
    }

    #[test]
    fn pipx_s_answer_counts_when_one_is_broken() {
        let none = br#"{"pipx_spec_version": "0.1", "venvs": {}}"#;
        let got = parse_installed(Tool::Pipx, Some(0), none, b"nothing has been installed");
        assert_eq!(got, Ok(Installed::default()));
        let got = parse_installed(Tool::Pipx, Some(1), none, b"broken").unwrap();
        assert!(got.lacks);
        // an answer that is cut off is not shown: a password can be in it
        let cut = &PIPX.as_bytes()[..400];
        for code in [Some(0), Some(1), None] {
            let e = parse_installed(Tool::Pipx, code, cut, b"").unwrap_err();
            assert!(!e.message().contains("secret"), "{e:?}");
        }
    }

    const UV: &str = "black v24.2.0 [required: <24.3.0]\n- black\n- blackd\n\
flask v3.0.2 [required: ==3.0.2]\n- flask\nruff v0.3.0\n- ruff\n\
tox v4.1.0 [required: ==4.*]\n- tox\n";

    #[test]
    fn uv_lists_its_tools() {
        let got = parse_installed(Tool::Uv, Some(0), UV.as_bytes(), b"").unwrap();
        let rows: Vec<_> = (got.packages.iter())
            .map(|p| (p.id.as_str(), p.installed.as_str(), p.pinned))
            .collect();
        assert_eq!(
            rows,
            [
                ("black", "24.2.0", false),
                ("flask", "3.0.2", true),
                ("ruff", "0.3.0", false),
                ("tox", "4.1.0", false),
            ]
        );
        assert!(!got.lacks);
        assert!(got.packages.iter().all(|p| p.usable && p.kind == Kind::Uv));
    }

    #[test]
    fn uv_tells_of_a_broken_tool_beside_the_list() {
        let none = parse_installed(Tool::Uv, Some(0), b"", b"No tools installed\n");
        assert_eq!(none, Ok(Installed::default()));
        let err =
            b"warning: Ignoring malformed tool `black`\n  hint: Run `uv tool uninstall black`\n";
        let got = parse_installed(Tool::Uv, Some(0), b"ruff v0.3.0\n- ruff\n", err).unwrap();
        assert!(got.lacks);
        assert_eq!(got.packages.len(), 1);
        // nor does it always say "warning"
        let err = b"Failed find package `black` in tool environment\n";
        let got = parse_installed(Tool::Uv, Some(0), b"", err).unwrap();
        assert!(got.lacks);
        // words that are no row
        let got = parse_installed(Tool::Uv, Some(0), b"something else\n", b"").unwrap();
        assert!(got.lacks && got.packages.is_empty());
        // an older uv that does not know an option
        let e = parse_installed(Tool::Uv, Some(2), b"", b"error: unexpected argument\n");
        assert!(e.is_err());
    }
}
