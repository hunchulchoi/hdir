//! What completion reads (HDIR-350): a folder, a server's folder and the
//! programs of `PATH`. Names only, never what is in a file. All of it runs
//! on workers.

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use crate::complete::Cand;
use crate::panel::EntryKind;
use crate::session::RemoteSession;

/// Entries read of one folder; the rest is left unread.
pub const READ_LIMIT: usize = 20_000;

/// How long the list of programs is kept.
const PATH_KEPT: Duration = Duration::from_secs(60);

/// The names in `dir`, hidden ones (a leading dot) only when `hidden`; the
/// flag says that more were left unread. Only a link is looked into.
pub fn list_dir(dir: &Path, hidden: bool, limit: usize) -> std::io::Result<(Vec<Cand>, bool)> {
    let mut out = Vec::new();
    for (n, entry) in std::fs::read_dir(dir)?.enumerate() {
        if n >= limit {
            return Ok((out, true));
        }
        let Ok(entry) = entry else {
            continue;
        };
        // a name that is not Unicode cannot stand in the line
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if name.starts_with('.') && !hidden {
            continue;
        }
        let dir = entry.file_type().is_ok_and(|t| {
            t.is_dir() || (t.is_symlink() && entry.path().metadata().is_ok_and(|m| m.is_dir()))
        });
        out.push(Cand { name, dir });
    }
    Ok((out, false))
}

/// [`list_dir`] on a server, as the panel reads it.
pub fn list_remote(
    session: &RemoteSession,
    dir: &Path,
    hidden: bool,
) -> Result<(Vec<Cand>, bool), String> {
    let entries = session.list(dir, hidden)?.entries;
    let more = entries.len() > READ_LIMIT;
    let out = entries
        .iter()
        .filter(|e| e.kind != EntryKind::Parent)
        .take(READ_LIMIT)
        .filter_map(|e| {
            let name = e.os_name.to_str()?;
            (hidden || !name.starts_with('.')).then(|| Cand {
                name: name.to_string(),
                dir: matches!(
                    e.kind,
                    EntryKind::Dir
                        | EntryKind::Symlink {
                            target_is_dir: true
                        }
                ),
            })
        })
        .collect();
    Ok((out, more))
}

/// The programs in one `PATH` folder.
#[cfg(unix)]
fn programs(dir: &Path) -> Vec<String> {
    use std::os::unix::fs::PermissionsExt;
    let Ok(read) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    read.take(READ_LIMIT)
        .filter_map(|e| {
            let e = e.ok()?;
            let meta = if e.file_type().ok()?.is_symlink() {
                e.path().metadata().ok()?
            } else {
                e.metadata().ok()?
            };
            (meta.is_file() && meta.permissions().mode() & 0o111 != 0)
                .then(|| e.file_name().into_string().ok())?
        })
        .collect()
}

#[cfg(not(unix))]
fn programs(dir: &Path) -> Vec<String> {
    let Ok(read) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let kinds = std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into());
    let kinds = format!("{kinds};.PS1");
    read.take(READ_LIMIT)
        .filter_map(|e| {
            let name = e.ok()?.file_name().into_string().ok()?;
            program_stem(&name, &kinds).map(str::to_string)
        })
        .collect()
}

/// `name` without its extension when that is one of `kinds` (`PATHEXT`).
pub fn program_stem<'a>(name: &'a str, kinds: &str) -> Option<&'a str> {
    let (stem, ext) = name.rsplit_once('.')?;
    let known = kinds
        .split(';')
        .any(|k| k.trim_start_matches('.').eq_ignore_ascii_case(ext));
    (known && !stem.is_empty()).then_some(stem)
}

/// A `PATH` folder and its programs, from the thread that read it.
type Answer = (PathBuf, Vec<String>);
type Channel = (Sender<Answer>, Receiver<Answer>);

/// The programs of `PATH`, read in the background and kept a while. A folder
/// that does not answer holds back only itself.
#[derive(Default)]
pub struct Programs {
    path: Option<OsString>,
    found: HashMap<PathBuf, Vec<String>>,
    /// Folders still being read.
    waiting: Vec<PathBuf>,
    /// Those of them that are waited for no longer.
    given_up: Vec<PathBuf>,
    answers: Option<Channel>,
    read_at: Option<Instant>,
}

impl Programs {
    /// Read `path` unless what there is of it is new enough.
    pub fn refresh(&mut self, path: Option<&OsStr>, now: Instant) {
        let same = self.path.as_deref() == path;
        if same
            && self
                .read_at
                .is_some_and(|t| now.saturating_duration_since(t) < PATH_KEPT)
        {
            return;
        }
        self.path = path.map(OsStr::to_os_string);
        self.read_at = Some(now);
        let dirs: Vec<PathBuf> = path
            .map(|p| {
                // a relative folder depends on where the command runs
                std::env::split_paths(p)
                    .filter(|d| d.is_absolute())
                    .collect()
            })
            .unwrap_or_default();
        self.found.retain(|d, _| dirs.contains(d));
        let (tx, _) = self.answers.get_or_insert_with(channel);
        for dir in dirs {
            if self.waiting.contains(&dir) {
                continue;
            }
            let (tx, from) = (tx.clone(), dir.clone());
            let spawned = std::thread::Builder::new()
                .name("complete-path".into())
                .spawn(move || {
                    let names = programs(&from);
                    let _ = tx.send((from, names));
                });
            if spawned.is_ok() {
                self.waiting.push(dir);
            }
        }
    }

    pub fn poll(&mut self) {
        let Some((_, rx)) = &self.answers else {
            return;
        };
        while let Ok((dir, names)) = rx.try_recv() {
            self.waiting.retain(|d| d != &dir);
            self.given_up.retain(|d| d != &dir);
            self.found.insert(dir, names);
        }
    }

    /// Every folder has been read.
    pub fn complete(&self) -> bool {
        self.waiting.is_empty()
    }

    /// Nothing is left that is worth waiting for.
    pub fn settled(&self) -> bool {
        self.waiting.iter().all(|d| self.given_up.contains(d))
    }

    /// The folders that have not answered are not waited for again. One
    /// is read anew only after it came back (and the list grew old).
    pub fn give_up(&mut self) {
        self.given_up = self.waiting.clone();
    }

    /// A folder whose reader never comes back.
    #[cfg(test)]
    pub(crate) fn hold(&mut self, dir: PathBuf) {
        self.waiting.push(dir);
    }

    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.found.values().flatten().map(String::as_str)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_is_read_up_to_a_limit() {
        let d = tempfile::tempdir().unwrap();
        for n in ["a", "b", "c", ".d"] {
            std::fs::write(d.path().join(n), "").unwrap();
        }
        let (all, more) = list_dir(d.path(), false, 10).unwrap();
        assert_eq!((all.len(), more), (3, false));
        assert_eq!(list_dir(d.path(), true, 10).unwrap().0.len(), 4);
        assert!(list_dir(d.path(), true, 2).unwrap().1);
        assert!(list_dir(&d.path().join("none"), true, 2).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_link_to_a_folder_is_a_folder() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir(d.path().join("real")).unwrap();
        std::os::unix::fs::symlink("real", d.path().join("link")).unwrap();
        std::os::unix::fs::symlink("gone", d.path().join("broken")).unwrap();
        let (mut all, _) = list_dir(d.path(), false, 10).unwrap();
        all.sort_by(|a, b| a.name.cmp(&b.name));
        let dirs: Vec<bool> = all.iter().map(|c| c.dir).collect();
        assert_eq!(dirs, [false, true, true]);
    }

    #[test]
    fn a_program_of_windows_is_named_without_its_extension() {
        let kinds = ".COM;.EXE;.PS1";
        assert_eq!(program_stem("git.exe", kinds), Some("git"));
        assert_eq!(program_stem("a.b.PS1", kinds), Some("a.b"));
        assert_eq!(program_stem("a.dll", kinds), None);
        assert_eq!(program_stem(".exe", kinds), None);
        assert_eq!(program_stem("README", kinds), None);
    }
}
