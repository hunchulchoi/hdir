//! The repositories the user said to open although their own settings have
//! keys hdir does not know (HDIR-329, `docs/git.md` §4). What is remembered
//! is a hash of where git's folder is and of those keys with their values: a
//! key more, or another value, and it is asked again. The values themselves
//! are not written down, they may be secrets.
//!
//! This is for the pane alone: the badges ask nobody. A yes for looking is
//! none for writing, which runs what looking switches off ([`Kind`]).

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::checksum::Sha256;
use crate::git_write::Hook;
use crate::gitstat::Setting;
use crate::platform::os_bytes;

/// Repositories remembered; the oldest go first.
const MOST: usize = 500;
const MAX_FILE_BYTES: u64 = 1024 * 1024;

/// What a yes allows. Each has a file of its own: an older hdir reads the
/// first one, and would not understand a row it does not know.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Open the repository in the pane.
    Look,
    /// Change it, with its hooks and filters.
    Write,
    /// Fetch from this shared folder of another computer.
    Share,
}

/// What the user's yes is for: a repository with these settings.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Seal(String);

impl Seal {
    /// `own`: git's folder. `settings`: those that are not known, in git's
    /// order (of two values for a key the last one counts).
    pub fn of(own: &Path, settings: &[Setting]) -> Seal {
        let mut parts = Parts::new(b"hdir git trust: look");
        parts.add(&os_bytes(own.as_os_str()));
        parts.settings(settings);
        parts.seal()
    }

    /// The same for writing, with the `hooks` found in the folder `at`.
    pub fn of_write(own: &Path, settings: &[Setting], at: &Path, hooks: &[Hook]) -> Seal {
        let mut parts = Parts::new(b"hdir git trust: write");
        parts.add(&os_bytes(own.as_os_str()));
        parts.add(&(settings.len() as u64).to_le_bytes());
        parts.settings(settings);
        parts.add(&os_bytes(at.as_os_str()));
        for hook in hooks {
            parts.add(hook.name.as_bytes());
            parts.add(hook.hash.as_bytes());
        }
        parts.seal()
    }

    /// For the address of a remote, whichever repository has it.
    pub fn of_address(address: &str) -> Seal {
        let mut parts = Parts::new(b"hdir git trust: share");
        parts.add(address.as_bytes());
        parts.seal()
    }

    /// The same, for the files of `commit`.
    pub fn with(&self, commit: &str) -> Seal {
        let mut parts = Parts::new(b"hdir git trust: write with");
        parts.add(self.0.as_bytes());
        parts.add(commit.as_bytes());
        parts.seal()
    }
}

/// A hash of parts, each with its length: no two lists read the same.
struct Parts(Sha256);

impl Parts {
    fn new(what: &[u8]) -> Parts {
        let mut parts = Parts(Sha256::new());
        parts.add(what);
        parts
    }

    fn add(&mut self, part: &[u8]) {
        self.0.update(&(part.len() as u64).to_le_bytes());
        self.0.update(part);
    }

    fn settings(&mut self, settings: &[Setting]) {
        for s in settings {
            self.add(&s.scope);
            self.add(&s.key);
            self.add(&[u8::from(s.value.is_some())]);
            self.add(s.value.as_deref().unwrap_or_default());
        }
    }

    fn seal(self) -> Seal {
        Seal(self.0.finalize_hex())
    }
}

pub fn file(dir: &Path, kind: Kind) -> PathBuf {
    dir.join(match kind {
        Kind::Look => "git-trust.toml",
        Kind::Write => "git-write.toml",
        Kind::Share => "git-share.toml",
    })
}

#[derive(Deserialize)]
struct File {
    #[serde(default)]
    repo: Vec<Row>,
}

/// `path` is for whoever reads the file; the hash has it too.
#[derive(Deserialize)]
struct Row {
    path: String,
    #[serde(alias = "write", alias = "share")]
    look: String,
}

/// The rows of the [`file`] of `kind`. An error when there is a file that
/// is not understood: nothing in it counts, and it is not written over.
fn rows(dir: &Path, kind: Kind) -> Result<Vec<Row>, String> {
    let file = file(dir, kind);
    let wrong = |why: &dyn std::fmt::Display| {
        crate::tr!(
            "{} 읽기 실패: {why}",
            "could not read {}: {why}",
            file.display()
        )
    };
    match std::fs::metadata(&file) {
        Ok(m) if m.is_file() && m.len() <= MAX_FILE_BYTES => {}
        Err(e) if crate::config::no_file(&file, &e) => return Ok(Vec::new()),
        Err(e) => return Err(wrong(&e)),
        Ok(_) => return Err(wrong(&"?")),
    }
    let text = std::fs::read_to_string(&file).map_err(|e| wrong(&e))?;
    let read: File = toml::from_str(&text).map_err(|e| wrong(&e.message()))?;
    Ok(read.repo)
}

/// What was said yes to so far. Blocking.
pub fn load(dir: &Path, kind: Kind) -> HashSet<Seal> {
    let rows = rows(dir, kind).unwrap_or_default();
    rows.into_iter().map(|r| Seal(r.look)).collect()
}

/// Remember the yes for the repository whose git folder is `own`, or for the
/// address `own`, in place of an earlier one for it. Blocking.
pub fn remember(dir: &Path, kind: Kind, own: &Path, seal: &Seal) -> Result<(), String> {
    let path = own.to_string_lossy().into_owned();
    let mut rows = rows(dir, kind)?;
    rows.retain(|r| r.path != path);
    rows.push(Row {
        path,
        look: seal.0.clone(),
    });
    let old = rows.len().saturating_sub(MOST);
    let (what, name) = match kind {
        Kind::Look => ("whose settings hdir may pass over in", "look"),
        Kind::Write => ("whose hooks and filters may run in a change from", "write"),
        Kind::Share => ("on other computers that may be fetched from in", "share"),
    };
    let mut text =
        format!("# Repositories {what} the Git pane. Safe to delete:\n# it asks again.\n");
    for r in &rows[old..] {
        let value = |s: &str| toml::Value::String(s.to_string());
        text.push_str(&format!(
            "\n[[repo]]\npath = {}\n{name} = {}\n",
            value(&r.path),
            value(&r.look)
        ));
    }
    let file = file(dir, kind);
    crate::config::make_dir(dir)
        .and_then(|()| crate::config::write_through(&file, &text))
        .map_err(|why| {
            crate::tr!(
                "{} 쓰기 실패: {why}",
                "could not write {}: {why}",
                file.display()
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setting(key: &str, value: Option<&str>) -> Setting {
        Setting {
            scope: b"local".to_vec(),
            key: key.into(),
            value: value.map(Into::into),
        }
    }

    #[test]
    fn another_place_key_or_value_is_another_seal() {
        let (own, ssh) = (Path::new("/r/.git"), setting("core.sshcommand", Some("a")));
        let one = Seal::of(own, std::slice::from_ref(&ssh));
        assert_eq!(one, Seal::of(own, std::slice::from_ref(&ssh)));
        let mut worktree = ssh.clone();
        worktree.scope = b"worktree".to_vec();
        for (place, settings) in [
            (Path::new("/s/.git"), vec![ssh.clone()]),
            (own, vec![]),
            (own, vec![worktree]),
            (own, vec![setting("core.sshcommand", Some("b"))]),
            (own, vec![setting("core.sshcommand", None)]),
            (own, vec![setting("core.sshcommand", Some(""))]),
            (own, vec![setting("core.sshcommanda", Some(""))]),
            (own, vec![ssh.clone(), setting("lfs.url", Some("x"))]),
        ] {
            assert_ne!(one, Seal::of(place, &settings), "{settings:?}");
        }
    }

    #[test]
    fn a_yes_is_remembered_without_the_values() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("new");
        assert!(load(&dir, Kind::Look).is_empty());
        let own = Path::new("/한글 \"r\"\n/.git");
        let seal = |v| Seal::of(own, &[setting("core.sshcommand", Some(v))]);
        remember(&dir, Kind::Look, own, &seal("secret")).unwrap();
        remember(&dir, Kind::Look, Path::new("/s/.git"), &seal("other")).unwrap();
        assert_eq!(
            load(&dir, Kind::Look),
            HashSet::from([seal("secret"), seal("other")])
        );
        let text = std::fs::read_to_string(file(&dir, Kind::Look)).unwrap();
        assert!(!text.contains("secret") && !text.contains("sshcommand"));
        remember(&dir, Kind::Write, own, &seal("secret")).unwrap();
        #[cfg(unix)]
        for kind in [Kind::Look, Kind::Write] {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(file(&dir, kind))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        // a new yes takes the place of the old one
        remember(&dir, Kind::Look, own, &seal("changed")).unwrap();
        assert_eq!(
            load(&dir, Kind::Look),
            HashSet::from([seal("changed"), seal("other")])
        );
    }

    #[test]
    fn a_file_that_is_not_understood_counts_for_nothing_and_stays() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(file(tmp.path(), Kind::Look), "[[repo]\n").unwrap();
        assert!(load(tmp.path(), Kind::Look).is_empty());
        let seal = Seal::of(Path::new("/r"), &[]);
        assert!(remember(tmp.path(), Kind::Look, Path::new("/r"), &seal).is_err());
        let text = std::fs::read_to_string(file(tmp.path(), Kind::Look)).unwrap();
        assert_eq!(text, "[[repo]\n");
    }

    #[test]
    fn the_oldest_are_forgotten() {
        let tmp = tempfile::tempdir().unwrap();
        let row = |i: usize| format!("[[repo]]\npath = \"/{i}\"\nlook = \"{i}\"\n");
        let text: String = (0..MOST).map(row).collect();
        std::fs::write(file(tmp.path(), Kind::Look), text).unwrap();
        let seal = Seal::of(Path::new("/r"), &[]);
        remember(tmp.path(), Kind::Look, Path::new("/r"), &seal).unwrap();
        let all = load(tmp.path(), Kind::Look);
        assert_eq!(all.len(), MOST);
        assert!(all.contains(&seal) && !all.contains(&Seal("0".into())));
    }

    #[test]
    fn a_yes_for_writing_has_a_file_of_its_own() {
        let tmp = tempfile::tempdir().unwrap();
        let (dir, own) = (tmp.path(), Path::new("/r/.git"));
        let look = Seal::of(own, &[]);
        let write = Seal::of_write(own, &[], Path::new("/r/.git/hooks"), &[]);
        assert_ne!(look, write);
        remember(dir, Kind::Look, own, &look).unwrap();
        let before = std::fs::read_to_string(file(dir, Kind::Look)).unwrap();
        assert!(load(dir, Kind::Write).is_empty());
        remember(dir, Kind::Write, own, &write).unwrap();
        assert_eq!(load(dir, Kind::Write), HashSet::from([write]));
        assert_eq!(load(dir, Kind::Look), HashSet::from([look]));
        // (an older hdir reads it: it is as it was)
        let after = std::fs::read_to_string(file(dir, Kind::Look)).unwrap();
        assert_eq!(after, before);
    }

    #[test]
    fn a_yes_for_an_address_is_for_that_one() {
        let tmp = tempfile::tempdir().unwrap();
        let (one, other) = (Seal::of_address("//nas/a"), Seal::of_address("//nas/b"));
        assert_ne!(one, other);
        remember(tmp.path(), Kind::Share, Path::new("//nas/a"), &one).unwrap();
        assert_eq!(load(tmp.path(), Kind::Share), HashSet::from([one]));
        assert!(load(tmp.path(), Kind::Write).is_empty());
    }

    #[test]
    fn a_setting_cannot_pass_for_a_hook() {
        let (own, at) = (Path::new("/r"), Path::new("/h"));
        let hook = |name: &str, hash: &str| Hook {
            name: name.into(),
            hash: hash.into(),
        };
        let one = Seal::of_write(own, &[], at, &[hook("a", "b")]);
        for other in [
            Seal::of_write(own, &[], at, &[]),
            Seal::of_write(own, &[], at, &[hook("a", "c")]),
            Seal::of_write(own, &[], at, &[hook("ab", "")]),
            Seal::of_write(own, &[], Path::new("/i"), &[hook("a", "b")]),
            Seal::of_write(own, &[setting("a", Some("b"))], at, &[]),
        ] {
            assert_ne!(one, other);
        }
    }
}
