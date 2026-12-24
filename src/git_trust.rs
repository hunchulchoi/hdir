//! The repositories the user said to open although their own settings have
//! keys hdir does not know (HDIR-329, `docs/git.md` §4). What is remembered
//! is a hash of where git's folder is and of those keys with their values: a
//! key more, or another value, and it is asked again. The values themselves
//! are not written down, they may be secrets.
//!
//! This is for looking alone, and for the pane alone: the badges ask nobody.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::checksum::Sha256;
use crate::gitstat::Setting;
use crate::platform::os_bytes;

/// Repositories remembered; the oldest go first.
const MOST: usize = 500;
const MAX_FILE_BYTES: u64 = 1024 * 1024;

/// What the user's yes is for: a repository with these settings.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Seal(String);

impl Seal {
    /// `own`: git's folder. `settings`: those that are not known, in git's
    /// order (of two values for a key the last one counts).
    pub fn of(own: &Path, settings: &[Setting]) -> Seal {
        let mut hash = Sha256::new();
        // each with its length: no two lists read the same
        let mut add = |part: &[u8]| {
            hash.update(&(part.len() as u64).to_le_bytes());
            hash.update(part);
        };
        add(b"hdir git trust: look");
        add(&os_bytes(own.as_os_str()));
        for s in settings {
            add(&s.scope);
            add(&s.key);
            add(&[u8::from(s.value.is_some())]);
            add(s.value.as_deref().unwrap_or_default());
        }
        Seal(hash.finalize_hex())
    }
}

pub fn file(dir: &Path) -> PathBuf {
    dir.join("git-trust.toml")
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
    look: String,
}

/// The rows of `<dir>/git-trust.toml`. An error when there is a file that
/// is not understood: nothing in it counts, and it is not written over.
fn rows(dir: &Path) -> Result<Vec<Row>, String> {
    let file = file(dir);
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
pub fn load(dir: &Path) -> HashSet<Seal> {
    let rows = rows(dir).unwrap_or_default();
    rows.into_iter().map(|r| Seal(r.look)).collect()
}

/// Remember the yes for the repository whose git folder is `own`, in place
/// of an earlier one for it. Blocking.
pub fn remember(dir: &Path, own: &Path, seal: &Seal) -> Result<(), String> {
    let path = own.to_string_lossy().into_owned();
    let mut rows = rows(dir)?;
    rows.retain(|r| r.path != path);
    rows.push(Row {
        path,
        look: seal.0.clone(),
    });
    let old = rows.len().saturating_sub(MOST);
    let mut text = String::from(
        "# Repositories whose settings hdir may pass over in the Git pane. Safe to delete:\n\
         # it asks again.\n",
    );
    for r in &rows[old..] {
        let value = |s: &str| toml::Value::String(s.to_string());
        text.push_str(&format!(
            "\n[[repo]]\npath = {}\nlook = {}\n",
            value(&r.path),
            value(&r.look)
        ));
    }
    let file = file(dir);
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
        assert!(load(&dir).is_empty());
        let own = Path::new("/한글 \"r\"\n/.git");
        let seal = |v| Seal::of(own, &[setting("core.sshcommand", Some(v))]);
        remember(&dir, own, &seal("secret")).unwrap();
        remember(&dir, Path::new("/s/.git"), &seal("other")).unwrap();
        assert_eq!(load(&dir), HashSet::from([seal("secret"), seal("other")]));
        let text = std::fs::read_to_string(file(&dir)).unwrap();
        assert!(!text.contains("secret") && !text.contains("sshcommand"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(file(&dir)).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        // a new yes takes the place of the old one
        remember(&dir, own, &seal("changed")).unwrap();
        assert_eq!(load(&dir), HashSet::from([seal("changed"), seal("other")]));
    }

    #[test]
    fn a_file_that_is_not_understood_counts_for_nothing_and_stays() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(file(tmp.path()), "[[repo]\n").unwrap();
        assert!(load(tmp.path()).is_empty());
        let seal = Seal::of(Path::new("/r"), &[]);
        assert!(remember(tmp.path(), Path::new("/r"), &seal).is_err());
        let text = std::fs::read_to_string(file(tmp.path())).unwrap();
        assert_eq!(text, "[[repo]\n");
    }

    #[test]
    fn the_oldest_are_forgotten() {
        let tmp = tempfile::tempdir().unwrap();
        let row = |i: usize| format!("[[repo]]\npath = \"/{i}\"\nlook = \"{i}\"\n");
        let text: String = (0..MOST).map(row).collect();
        std::fs::write(file(tmp.path()), text).unwrap();
        let seal = Seal::of(Path::new("/r"), &[]);
        remember(tmp.path(), Path::new("/r"), &seal).unwrap();
        let all = load(tmp.path());
        assert_eq!(all.len(), MOST);
        assert!(all.contains(&seal) && !all.contains(&Seal("0".into())));
    }
}
