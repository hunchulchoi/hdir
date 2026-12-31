//! What is known to be wrong with the installed packages (`A` in the packages
//! window): the commands and the reading of their answers. brew asks OSV.dev
//! (`brew vulns`, with the names and versions of what is installed), apt and
//! dnf only know of the newer versions their repositories call security.

use std::collections::HashMap;

use serde_json::Value;

use crate::docker::clip;
use crate::packages::{Kind, Package, field, lines, mark_apt_upgradable, words};

/// The answer of an audit. A row is a package with something known about it:
/// `description` is what is wrong, the worst first, and `available` the
/// version apt or dnf offers for it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Audit {
    pub rows: Vec<Package>,
    pub notes: Vec<String>,
    /// How many packages were looked at; `None`: not known, so that no rows
    /// does not say there is nothing wrong.
    pub checked: Option<usize>,
    /// All that is installed was looked at.
    pub complete: bool,
}

pub fn brew_vulns_args() -> Vec<String> {
    words(&["brew", "vulns", "--json"])
}

pub fn dnf_advisory_args() -> Vec<String> {
    // a repository that cannot be read is a failure, as for `check-update`
    words(&[
        "dnf",
        "-q",
        "--setopt=*.skip_if_unavailable=False",
        "updateinfo",
        "list",
        "--security",
    ])
}

/// The advisories that are mended here already. Where there are any, the
/// repositories do give advisories, and an empty answer to
/// [`dnf_advisory_args`] means that they know of nothing open. (One among
/// them that gives none stays unseen, as with a list that is not empty: the
/// window always says so.)
pub fn dnf_mended_args() -> Vec<String> {
    let mut args = dnf_advisory_args();
    args.push("--installed".into());
    args
}

/// Whether `out` names an advisory (dnf 4: `ID Moderate/Sec. package`, dnf 5:
/// `ID security Moderate package`, below a heading).
pub fn names_an_advisory(out: &[u8]) -> bool {
    String::from_utf8_lossy(out).lines().any(|l| {
        let kind = l.split_whitespace().nth(1);
        kind.is_some_and(|k| k == "security" || k.ends_with("/Sec."))
    })
}

/// How bad a severity word is, the higher the worse.
fn rank(severity: &str) -> u8 {
    match severity.to_ascii_lowercase().as_str() {
        "critical" => 4,
        "high" | "important" => 3,
        "medium" | "moderate" => 2,
        "low" => 1,
        _ => 0,
    }
}

/// Whether version `a` comes after `b`: their runs of digits as numbers,
/// their runs of letters as text, a number after a word.
fn newer(a: &str, b: &str) -> bool {
    fn runs(v: &str) -> Vec<(bool, usize, &str)> {
        let mut out = Vec::new();
        let mut rest = v;
        while let Some(at) = rest.find(|c: char| c.is_ascii_alphanumeric()) {
            rest = &rest[at..];
            let number = rest.starts_with(|c: char| c.is_ascii_digit());
            let end = rest
                .find(|c: char| !c.is_ascii_alphanumeric() || c.is_ascii_digit() != number)
                .unwrap_or(rest.len());
            let run = &rest[..end];
            let run = if number {
                run.trim_start_matches('0')
            } else {
                run
            };
            // of two numbers the longer is the greater
            out.push((number, if number { run.len() } else { 0 }, run));
            rest = &rest[end..];
        }
        out
    }
    runs(a) > runs(b)
}

/// A word of an advisory on one line.
fn word(v: &Value) -> String {
    field(v.as_str().unwrap_or_default())
}

/// One vulnerability: how bad, its name, what it is and where it is mended.
fn finding(v: &Value) -> String {
    let said = [word(&v["severity"]), word(&v["id"]), word(&v["summary"])];
    let said = said.join(" ").trim().to_string();
    // most are commits, which say nothing to a person: a version has a dot
    let fixed = v["fixed_versions"].as_array().into_iter().flatten();
    let versions: Vec<String> = fixed.map(word).filter(|f| f.contains('.')).collect();
    if versions.is_empty() {
        return said;
    }
    let versions = versions.join(", ");
    crate::tr!("{said} (수정 {versions})", "{said} (fixed in {versions})")
}

/// What is wrong with one package: how many first, as a list is cut where
/// the window ends.
fn all_of(said: &[String]) -> String {
    let n = said.len();
    let all = said.join("; ");
    let all = if n > 1 {
        crate::tr!("{n}건 · {all}", "{n} · {all}")
    } else {
        all
    };
    let plain: String = all
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    clip(&plain, MAX_SAID)
}

/// Longer than a description: a package may have dozens.
const MAX_SAID: usize = 8000;

fn row(id: String, name: String, kind: Kind, installed: String) -> Package {
    Package {
        name,
        id,
        kind,
        installed,
        available: None,
        description: String::new(),
        pinned: false,
        usable: true,
        versions_of_id: 1,
        requested: true,
    }
}

/// The worst first, then by name.
fn worst_first(mut rows: Vec<(u8, Package)>) -> Vec<Package> {
    rows.sort_by(|a, b| (b.0, &a.1.name).cmp(&(a.0, &b.1.name)));
    rows.into_iter().map(|(_, p)| p).collect()
}

/// The answer of [`brew_vulns_args`], and the names it says were not looked
/// at; `None`: it is no such answer. The notes are the caller's.
pub fn parse_brew_vulns(out: &[u8]) -> Option<(Audit, Vec<String>)> {
    let all: Value = serde_json::from_slice(out).ok()?;
    let checked = usize::try_from(all["checked"].as_u64()?).ok()?;
    let mut rows = Vec::new();
    for f in all["findings"].as_array()? {
        let mut open: Vec<&Value> = f["vulnerabilities"].as_array()?.iter().collect();
        if open.is_empty() {
            continue;
        }
        let severity = |v: &Value| rank(v["severity"].as_str().unwrap_or_default());
        open.sort_by_key(|v| std::cmp::Reverse(severity(v)));
        let name = word(&f["formula"]);
        let mut p = row(name.clone(), name, Kind::Formula, word(&f["version"]));
        let said: Vec<String> = open.iter().map(|v| finding(v)).collect();
        p.description = all_of(&said);
        rows.push((severity(open[0]), p));
    }
    let mut unseen = Vec::new();
    for key in ["skipped_formulae", "outdated_without_sbom"] {
        unseen.extend(all[key].as_array().into_iter().flatten().map(word));
    }
    let unscanned = all["unscanned_formulae"].as_object();
    unseen.extend(
        unscanned
            .into_iter()
            .flat_map(|m| m.keys())
            .map(|k| field(k)),
    );
    let audit = Audit {
        rows: worst_first(rows),
        notes: Vec::new(),
        checked: Some(checked),
        complete: all["complete"].as_bool() == Some(true) && unseen.is_empty(),
    };
    Some((audit, unseen))
}

/// Whether a line of `apt list --upgradable` offers it from a security suite:
/// `name/noble-updates,noble-security version arch [upgradable from: …]`.
pub fn apt_secure_line(line: &str) -> bool {
    let suites = line.split_once('/').and_then(|(_, r)| r.split(' ').next());
    suites.is_some_and(|s| s.split(',').any(|s| s.ends_with("-security")))
}

/// Of `installed`, those the answer of `apt list --upgradable` offers a newer
/// version of from a security suite; and the lines not understood.
pub fn apt_security(installed: &[Package], out: &[u8]) -> (Vec<Package>, usize) {
    let all = lines(out);
    let kept: Vec<&str> = all
        .iter()
        .map(String::as_str)
        .filter(|l| apt_secure_line(l))
        .collect();
    let mut packages = installed.to_vec();
    mark_apt_upgradable(&mut packages, kept.join("\n").as_bytes());
    // counted over all of them: a shape that changed may hide its suite
    let unread = mark_apt_upgradable(&mut installed.to_vec(), out);
    packages.retain(|p| p.available.is_some());
    for p in &mut packages {
        p.requested = true;
        p.description = "security update".into();
    }
    (packages, unread)
}

/// Of `installed`, those [`dnf_advisory_args`] has an advisory for; and the
/// lines not understood.
pub fn dnf_advisories(installed: &[Package], out: &[u8]) -> (Vec<Package>, usize) {
    let by_id: HashMap<&str, &Package> = installed.iter().map(|p| (p.id.as_str(), p)).collect();
    // `name-[epoch:]version-release.arch`
    let nevra = |word: &str| {
        let (left, arch) = word.rsplit_once('.')?;
        let mut parts = left.rsplitn(3, '-');
        let (release, version, name) = (parts.next()?, parts.next()?, parts.next()?);
        let p = by_id.get(format!("{name}.{arch}").as_str())?;
        // (the epoch is not shown, and is the same for one package)
        let version = version.split_once(':').map_or(version, |(_, v)| v);
        Some((*p, field(&format!("{version}-{release}"))))
    };
    let mut found: Vec<(Package, Vec<(u8, String)>)> = Vec::new();
    let mut unread = 0;
    for line in lines(out) {
        let words: Vec<&str> = line.split_whitespace().collect();
        let heading = ["Last metadata", "Updating and", "Repositories ", "Name "]
            .iter()
            .any(|h| line.starts_with(h));
        if words.is_empty() || heading {
            continue;
        }
        let Some((p, version)) = words.iter().skip(1).find_map(|w| nevra(w)) else {
            unread += 1;
            continue;
        };
        let severity = words
            .iter()
            .map(|w| w.split('/').next().unwrap_or_default())
            .find(|w| rank(w) > 0)
            .unwrap_or_default();
        let advisory = field(format!("{severity} {}", words[0]).trim());
        let at = match found.iter().position(|(q, _)| q.id == p.id) {
            Some(at) => at,
            None => {
                let new = row(p.id.clone(), p.name.clone(), p.kind, p.installed.clone());
                found.push((new, Vec::new()));
                found.len() - 1
            }
        };
        let (p, advisories) = &mut found[at];
        if p.available
            .as_deref()
            .is_none_or(|had| newer(&version, had))
        {
            p.available = Some(version);
        }
        advisories.push((rank(severity), advisory));
    }
    let rows = found.into_iter().map(|(mut p, mut advisories)| {
        advisories.sort_by_key(|a| std::cmp::Reverse(a.0));
        let worst = advisories.first().map_or(0, |a| a.0);
        let said: Vec<String> = advisories.into_iter().map(|a| a.1).collect();
        p.description = all_of(&said);
        (worst, p)
    });
    (worst_first(rows.collect()), unread)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn package(id: &str, installed: &str) -> Package {
        Package {
            name: id.split('.').next().unwrap_or(id).to_string(),
            id: id.to_string(),
            kind: Kind::System,
            installed: installed.to_string(),
            available: None,
            description: String::new(),
            pinned: false,
            usable: true,
            versions_of_id: 1,
            requested: false,
        }
    }

    pub(crate) const VULNS: &str = r#"{"findings":[
 {"formula":"curl","version":"8.0","vulnerabilities":[
   {"id":"CVE-2","severity":"LOW","summary":"small","aliases":[],"fixed_versions":["35a9fd4a68569d2ec99ae99b844110666cb5ad91"]},
   {"id":"CVE-1","severity":"CRITICAL","summary":"bad\u001b[31m","aliases":[],"fixed_versions":["8.2"]}],
  "patched":[]},
 {"formula":"zlib","version":"1.3","vulnerabilities":[],"patched":[{"id":"CVE-9"}]},
 {"formula":"aria2","version":"1.0","vulnerabilities":[
   {"id":"CVE-3","severity":"MEDIUM","summary":null,"aliases":[],"fixed_versions":[]}],"patched":[]}],
 "skipped_formulae":["odd"],"checked":4,"complete":false,
 "outdated_without_sbom":["old"],"unscanned_formulae":{"tapped":"untrusted_tap"}}"#;

    #[test]
    fn brew_s_open_findings_are_read_worst_first() {
        let (audit, unseen) = parse_brew_vulns(VULNS.as_bytes()).unwrap();
        let names: Vec<&str> = audit.rows.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["curl", "aria2"]);
        let curl = &audit.rows[0];
        assert_eq!(curl.installed, "8.0");
        // a commit is no version to upgrade to
        assert_eq!(curl.available, None);
        let said = &curl.description;
        assert!(said.starts_with('2'), "{said}");
        assert!(said.contains("CRITICAL CVE-1 bad"), "{said}");
        assert!(said.contains("8.2"), "{said}");
        assert!(said.ends_with("; LOW CVE-2 small"), "{said}");
        assert!(!curl.description.contains('\u{1b}'));
        assert_eq!(audit.rows[1].available, None);
        assert_eq!(audit.rows[1].description, "MEDIUM CVE-3");
        assert_eq!((audit.checked, audit.complete), (Some(4), false));
        assert_eq!(unseen, ["odd", "old", "tapped"]);
    }

    #[test]
    fn dozens_of_findings_are_not_cut_to_a_description_s_length() {
        let one: Vec<String> = (0..36)
            .map(|i| {
                let long = "x".repeat(60);
                format!(r#"{{"id":"CVE-{i}","severity":"HIGH","summary":"{long}"}}"#)
            })
            .collect();
        let all = one.join(",");
        let out = format!(
            r#"{{"checked":1,"findings":[{{"formula":"f","version":"1","vulnerabilities":[{all}]}}]}}"#
        );
        let (audit, _) = parse_brew_vulns(out.as_bytes()).unwrap();
        assert!(audit.rows[0].description.contains("CVE-35"));
    }

    #[test]
    fn what_is_no_answer_of_brew_vulns_is_not_read_as_clean() {
        for out in [
            "",
            "Error: no",
            "{}",
            r#"{"findings":[]}"#,
            r#"{"checked":1}"#,
        ] {
            assert_eq!(parse_brew_vulns(out.as_bytes()), None, "{out}");
        }
        let clean = r#"{"findings":[],"skipped_formulae":[],"checked":1,"complete":true}"#;
        let (audit, unseen) = parse_brew_vulns(clean.as_bytes()).unwrap();
        assert_eq!(
            (audit.rows.len(), audit.checked, audit.complete),
            (0, Some(1), true)
        );
        assert!(unseen.is_empty());
    }

    #[test]
    fn apt_s_security_updates_are_the_findings() {
        let installed = [
            package("curl", "1"),
            package("vim", "1"),
            package("ssl", "1"),
        ];
        let out = b"Listing...\n\
curl/noble-updates,noble-security 2 arm64 [upgradable from: 1]\n\
vim/noble-updates 3 arm64 [upgradable from: 1]\n\
ssl/stable-security 4 arm64 [upgradable from: 1]\n\
gone/noble-security 4 arm64 [upgradable from: 1]\n";
        let (rows, unread) = apt_security(&installed, out);
        let got: Vec<_> = rows
            .iter()
            .map(|p| (p.id.as_str(), p.available.as_deref().unwrap()))
            .collect();
        assert_eq!(got, [("curl", "2"), ("ssl", "4")]);
        assert_eq!(unread, 1);
        assert!(rows[0].requested);
        assert!(rows[0].description.contains("security"));
    }

    #[test]
    fn dnf_4_and_5_advisories_are_read_and_joined_by_package() {
        let installed = [
            package("openssl-libs.x86_64", "3-1"),
            package("vim.x86_64", "9-1"),
        ];
        let out = b"Last metadata expiration check: 0:01:02 ago on Mon.\n\
RLSA-2024:1 Moderate/Sec.  openssl-libs-1:3.0.7-25.el9.x86_64\n\
RLSA-2024:2 Critical/Sec.  openssl-libs-1:3.0.7-27.el9.x86_64\n\
Name                   Type     Severity  Package                 Issued\n\
FEDORA-2024-ab security Important vim-2:9.1-1.fc40.x86_64 2024-01-01 00:00:00\n\
nothing to see here\n";
        let (rows, unread) = dnf_advisories(&installed, out);
        assert_eq!(unread, 1);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].id, "openssl-libs.x86_64");
        let said = &rows[0].description;
        assert!(said.starts_with('2'), "{said}");
        assert!(
            said.ends_with("Critical RLSA-2024:2; Moderate RLSA-2024:1"),
            "{said}"
        );
        assert_eq!(rows[0].available.as_deref(), Some("3.0.7-27.el9"));
        assert_eq!(rows[1].description, "Important FEDORA-2024-ab");
        assert_eq!(rows[1].available.as_deref(), Some("9.1-1.fc40"));
    }

    #[test]
    fn dnf_is_told_to_fail_on_a_repository_it_cannot_read() {
        let args = dnf_advisory_args();
        assert!(args.contains(&"--setopt=*.skip_if_unavailable=False".to_string()));
    }

    #[test]
    fn a_line_apt_changed_is_unread_even_without_a_security_suite() {
        let installed = [package("curl", "1")];
        let (rows, unread) = apt_security(&installed, b"Listing...\ncurl 2 is newer\n");
        assert_eq!((rows.len(), unread), (0, 1));
    }

    #[test]
    fn dnf_s_highest_version_is_the_mending_one_whatever_the_order() {
        let installed = [package("vim.x86_64", "9-1")];
        let out = b"A-2 Important/Sec. vim-2:9.10-1.el9.x86_64\n\
A-1 Important/Sec. vim-2:9.9-3.el9.x86_64\n";
        let (rows, _) = dnf_advisories(&installed, out);
        assert_eq!(rows[0].available.as_deref(), Some("9.10-1.el9"));
    }
}
