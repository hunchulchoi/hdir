//! Is a file still the one that was moved or renamed? An undo asks before it
//! moves what has the name now.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// What a file is, to tell later whether another one has its name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mark {
    id: crate::permdel::FileId,
    dir: bool,
    len: u64,
    modified: Option<SystemTime>,
    created: Option<SystemTime>,
}

impl Mark {
    /// `None`: it cannot be looked at.
    fn of(path: &Path) -> Option<Mark> {
        let meta = path.symlink_metadata().ok()?;
        Some(Mark {
            id: crate::permdel::file_id(path, false).ok()?,
            dir: meta.is_dir(),
            len: meta.len(),
            modified: meta.modified().ok(),
            created: meta.created().ok(),
        })
    }

    /// Is `now` surely another file? The number alone does not say so: FAT
    /// and network drives may give a file a new one. There the size and the
    /// time are the same still, as a rename changes neither. And a new file
    /// may get the number of one just deleted: it was created later. (On
    /// macOS only later counts: an older time given to the file sets it back.)
    ///
    /// A folder changes its time as it is worked in, so with another number
    /// only the time it was created tells.
    fn is_other(&self, now: &Mark) -> bool {
        if self.dir != now.dir {
            return true;
        }
        let created = self.created.zip(now.created);
        if self.id == now.id {
            let mac = cfg!(target_os = "macos");
            return created.is_some_and(|(then, now)| now > then || (now < then && !mac));
        }
        if self.dir {
            return created.is_some_and(|(then, now)| now != then);
        }
        (self.len, self.modified) != (now.len, now.modified)
    }
}

/// What a mark says of its file, for the journal.
pub struct Seen {
    pub id: crate::permdel::FileId,
    pub dir: bool,
    pub len: u64,
    pub modified: Option<SystemTime>,
}

/// What was moved or renamed, by its new path (see [`Mark`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Marks(HashMap<PathBuf, Mark>);

impl Marks {
    /// Look at what has just come to `path`. Blocking.
    pub fn note(&mut self, path: &Path) {
        if let Some(mark) = Mark::of(path) {
            self.0.insert(path.to_path_buf(), mark);
        }
    }

    /// What was noted at `path`.
    pub fn seen(&self, path: &Path) -> Option<Seen> {
        self.0.get(path).map(|m| Seen {
            id: m.id,
            dir: m.dir,
            len: m.len,
            modified: m.modified,
        })
    }

    /// What was at `path` has gone on.
    pub fn forget(&mut self, path: &Path) {
        self.0.remove(path);
    }

    /// All that was at one of `paths` or below it is a new file since: know it
    /// by what it is now, at `now(path)`. (Whose file that is cannot be told:
    /// one replaced before is taken for hdir's, too.) Where nothing is, the
    /// mark from before stays, to tell what comes there later. Blocking.
    pub fn look_again(&mut self, paths: &HashSet<PathBuf>, now: impl Fn(&Path) -> PathBuf) {
        for (path, mark) in &mut self.0 {
            if !path.ancestors().any(|a| paths.contains(a)) {
                continue;
            }
            if let Some(new) = Mark::of(&now(path)) {
                *mark = new;
            }
        }
    }

    pub fn extend(&mut self, more: Marks) {
        self.0.extend(more.0);
    }

    /// Is another file at `path` now? Not when nothing is known. Blocking.
    pub fn other_at(&self, path: &Path) -> bool {
        let known = self.0.get(path).zip(Mark::of(path));
        known.is_some_and(|(then, now)| then.is_other(&now))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_mark_stays_while_nothing_is_there() {
        let t = tempfile::tempdir().unwrap();
        let at = t.path().join("a");
        std::fs::write(&at, "the file").unwrap();
        let mut marks = Marks::default();
        marks.note(&at);
        // (kept, so its number is not given out again)
        std::fs::rename(&at, t.path().join("kept")).unwrap();
        marks.look_again(&HashSet::from([at.clone()]), Path::to_path_buf);
        std::fs::write(&at, "another file, made later").unwrap();
        assert!(marks.other_at(&at));
    }

    #[test]
    fn another_file_is_known_by_more_than_its_number() {
        let time = |s| Some(std::time::UNIX_EPOCH + std::time::Duration::from_secs(s));
        let mark = |id, len, s| Mark {
            id: crate::permdel::FileId(1, id),
            len,
            modified: time(s),
            created: None,
            dir: false,
        };
        let then = mark(7, 3, 100);
        assert!(!then.is_other(&mark(7, 9, 200)), "edited in place");
        assert!(
            !then.is_other(&mark(8, 3, 100)),
            "a drive with loose numbers"
        );
        assert!(then.is_other(&mark(8, 4, 100)));
        assert!(then.is_other(&mark(8, 3, 101)));
        // the number of a deleted file, given to a new one
        let made = |s| Mark {
            created: time(s),
            ..mark(7, 3, 100)
        };
        assert!(made(50).is_other(&made(60)));
        assert!(!made(50).is_other(&made(50)));
        // macOS: an older time given to the file takes this one along
        let mac = cfg!(target_os = "macos");
        assert_eq!(made(50).is_other(&made(40)), !mac, "set back");
        assert!(!made(50).is_other(&then), "not known now");
    }

    #[test]
    fn a_folder_that_was_worked_in_is_still_the_same() {
        let time = |s| Some(std::time::UNIX_EPOCH + std::time::Duration::from_secs(s));
        let mark = |id, s, made| Mark {
            id: crate::permdel::FileId(1, id),
            dir: true,
            len: s,
            modified: time(s),
            created: made,
        };
        let then = mark(7, 100, time(50));
        assert!(!then.is_other(&mark(7, 200, time(50))));
        assert!(!then.is_other(&mark(8, 200, time(50))), "loose numbers");
        assert!(then.is_other(&mark(8, 100, time(60))));
        // no time to tell by: a loose number is no proof
        assert!(!mark(7, 100, None).is_other(&mark(8, 200, None)));
        let file = Mark {
            dir: false,
            ..mark(7, 100, time(50))
        };
        assert!(then.is_other(&file));
    }
}
