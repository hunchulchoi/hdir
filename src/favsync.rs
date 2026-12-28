//! Writing `favorites.toml` when another hdir writes it too: each change is
//! put on top of what the file holds now, so what the others did stays.
//! Everything here blocks: run off the UI thread.

use std::fs::TryLockError;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use crate::file_lock::FileLock;
use crate::places::{self, HotEntry, Hotlist};

/// `(from, to)` folders of one rename or move.
pub type Moves = Vec<(PathBuf, PathBuf)>;

/// One change of this hdir's list.
#[derive(Debug, Clone, Default)]
pub struct Change {
    /// The list before the change.
    pub base: Hotlist,
    /// The list after it.
    pub mine: Hotlist,
    /// What was renamed or moved since `base`, in order.
    pub moves: Vec<Moves>,
}

impl Change {
    /// Whether our own list changed (not only what others added has to
    /// follow the moves).
    pub fn edits(&self) -> bool {
        self.base != self.mine
    }
}

/// The same entry without its name.
fn bare(e: &HotEntry) -> HotEntry {
    let mut e = e.clone();
    if let HotEntry::Dir { label, .. } | HotEntry::Pair { label, .. } = &mut e {
        *label = None;
    }
    e
}

fn find<'a>(list: &'a Hotlist, e: &HotEntry) -> Option<&'a HotEntry> {
    list.entries().get(list.position_of(e)?)
}

/// What `list` has in common with `other`, in order, and whether a separator
/// is in each gap: above the first one, between two, below the last.
fn layout(list: &Hotlist, other: &Hotlist) -> (Vec<HotEntry>, Vec<bool>) {
    let mut common = Vec::new();
    let mut gaps = vec![false];
    for e in list.entries() {
        if e.is_separator() {
            if let Some(gap) = gaps.last_mut() {
                *gap = true;
            }
        } else if other.position_of(e).is_some() {
            common.push(bare(e));
            gaps.push(false);
        }
    }
    (common, gaps)
}

/// Whether we changed the order or the separators ourselves. An outer
/// separator counts only when we have it: the one that `base` has there goes
/// by itself when we remove what is beyond it.
fn rearranged(base: &Hotlist, mine: &Hotlist) -> bool {
    let (before, was) = layout(base, mine);
    let (after, is) = layout(mine, base);
    let last = after.len();
    before != after
        || (0..was.len().min(is.len())).any(|i| {
            if i == 0 || i == last {
                is[i] && !was[i]
            } else {
                is[i] != was[i]
            }
        })
}

/// What we changed from `base` to `mine`, done to `theirs` as well. Entries
/// are told apart by their folders, never by their place in the list.
///
/// - What either side removed stays removed; what either added is kept.
/// - A name we changed wins, else theirs is kept.
/// - Order and separators are theirs, unless we changed them ourselves.
pub fn merge(base: &Hotlist, mine: &Hotlist, theirs: &Hotlist) -> Hotlist {
    if theirs == base {
        return mine.clone();
    }
    if mine == base {
        return theirs.clone();
    }
    let (frame, other) = if rearranged(base, mine) {
        (mine, theirs)
    } else {
        (theirs, mine)
    };
    let mut out: Vec<HotEntry> = frame
        .entries()
        .iter()
        .filter(|e| {
            e.is_separator() || base.position_of(e).is_none() || other.position_of(e).is_some()
        })
        .cloned()
        .collect();
    // what only the other side added goes below what it was below there
    for (i, e) in other.entries().iter().enumerate() {
        let new = !e.is_separator()
            && base.position_of(e).is_none()
            && !out.iter().any(|o| o.same_place(e));
        if !new {
            continue;
        }
        let above = &other.entries()[..i];
        let mut at = above
            .iter()
            .rev()
            .find_map(|a| out.iter().position(|o| o.same_place(a)))
            .map_or(out.len(), |p| p + 1);
        if above.last().is_some_and(HotEntry::is_separator)
            && out.get(at).is_some_and(HotEntry::is_separator)
        {
            at += 1;
        }
        out.insert(at, e.clone());
    }
    for e in &mut out {
        if e.is_separator() {
            continue;
        }
        let ours = find(mine, e);
        let renamed = match (ours, find(base, e)) {
            (Some(m), Some(b)) => m.label() != b.label(),
            (Some(m), None) => m.label().is_some(),
            (None, _) => false,
        };
        let from = if renamed {
            ours
        } else {
            find(theirs, e).or(ours)
        };
        if let Some(from) = from {
            e.clone_from(from);
        }
    }
    Hotlist::from_entries(out)
}

fn shares(a: &Hotlist, b: &Hotlist) -> bool {
    a.entries().iter().any(|e| b.position_of(e).is_some())
}

/// Every entry of both, `theirs` first; a name of `mine` wins.
fn union(theirs: &Hotlist, mine: &Hotlist) -> Hotlist {
    let mut all = theirs.entries().to_vec();
    all.extend_from_slice(mine.entries());
    let mut all = Hotlist::from_entries(all);
    for e in mine.entries().iter().filter(|e| e.label().is_some()) {
        if let Some(at) = all.position_of(e) {
            all.set_label(at, e.label());
        }
    }
    all
}

/// What a save wrote.
#[derive(Debug)]
pub struct Synced {
    pub list: Hotlist,
    /// Folders left out, see [`places::favorites_toml`].
    pub skipped: usize,
}

/// A file that was copied aside before it was written over.
#[derive(Debug)]
pub enum Kept {
    Unreadable(PathBuf),
    /// It was not there at the start and is not from us.
    Appeared(PathBuf),
}

/// How long a save waits for another hdir's to end (it takes milliseconds).
/// Under the shortest wait for the favorites when hdir ends, with room left
/// for the write itself.
pub(crate) const LOCK_WAIT: Duration = Duration::from_millis(250);
const LOCK_POLL: Duration = Duration::from_millis(10);

/// The lock file of the saves, in the config folder (also when
/// `favorites.toml` is a link). Each user: a file of root's (`sudo`) would
/// stop the user's own saves. It is never removed: whoever still has the old
/// one open would not take turns with the next.
fn lock_path(dir: &Path) -> PathBuf {
    #[cfg(unix)]
    // SAFETY: geteuid has no preconditions and cannot fail.
    let name = format!(".favorites.lock-{}", unsafe { libc::geteuid() });
    #[cfg(not(unix))]
    let name = ".favorites.lock";
    dir.join(name)
}

/// Held from the read of the file to its write, so that two hdir take turns.
/// Let go when dropped. An editor knows nothing of it: that is
/// what the read is for. (As `cron_run::lock`, with its own errors.)
/// `waiting` is called each time another has it. Blocking.
pub(crate) fn lock(
    dir: &Path,
    wait: Duration,
    waiting: &mut dyn FnMut(),
) -> Result<FileLock, String> {
    let failed = |e: String| {
        crate::tr!(
            "파일을 잠글 수 없음 ({e})",
            "the file could not be locked ({e})"
        )
    };
    crate::config::make_dir(dir)?;
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let file = options
        .open(lock_path(&crate::config::real_dir(dir)?))
        .map(FileLock::new)
        .map_err(|e| failed(e.to_string()))?;
    let start = Instant::now();
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(TryLockError::WouldBlock) => waiting(),
            // (a folder without locks, as on some network drives)
            Err(TryLockError::Error(e)) => return Err(failed(e.to_string())),
        }
        if start.elapsed() >= wait {
            return Err(
                crate::i18n::t("다른 hdir이 저장 중", "another hdir is saving").to_string(),
            );
        }
        std::thread::sleep(LOCK_POLL);
    }
}

/// What one running hdir remembers of the file.
#[derive(Debug, Default)]
pub struct FavSync {
    /// Changes not written yet (a save that failed stays here).
    pending: Vec<Change>,
    /// What this hdir last wrote or read, and the bytes it wrote.
    wrote: Hotlist,
    known: Option<Vec<u8>>,
    /// The bytes last copied aside: one copy of each file is enough.
    aside: Option<Vec<u8>>,
    /// Time and length of the file at the last look.
    seen: Option<(Option<SystemTime>, u64)>,
    /// The last save did not get the lock.
    locked_out: bool,
    /// How long the next saves wait for the lock instead of [`LOCK_WAIT`].
    wait: Option<Duration>,
    /// Told while a save waits.
    #[cfg(test)]
    waiting: Option<std::sync::mpsc::Sender<()>>,
}

impl FavSync {
    /// Wait this long for the lock from now on; `None`: [`LOCK_WAIT`].
    pub fn wait_for_lock(&mut self, wait: Option<Duration>) {
        self.wait = wait;
    }

    pub fn queue(&mut self, change: Change) {
        self.pending.push(change);
    }

    /// The pending changes on top of `theirs`.
    fn applied(&self, theirs: &Hotlist) -> Hotlist {
        let mut out = theirs.clone();
        for c in &self.pending {
            let mut base = c.base.clone();
            for m in &c.moves {
                base.retarget(m);
                out.retarget(m);
            }
            out = merge(&base, &c.mine, &out);
        }
        out
    }

    /// A file that has nothing to do with ours, where there was none at the
    /// start (`absent`): its drive came back.
    fn unrelated(&self, absent: bool, bytes: &[u8], theirs: &Hotlist) -> bool {
        absent
            && self.known.as_deref() != Some(bytes)
            && !theirs.is_empty()
            && !shares(theirs, &self.wrote)
    }

    /// The last save failed at the lock, which it has waited for already.
    pub fn locked_out(&self) -> bool {
        self.locked_out
    }

    fn take_lock(&self, dir: &Path) -> Result<FileLock, String> {
        let wait = self.wait.unwrap_or(LOCK_WAIT);
        lock(dir, wait, &mut || {
            #[cfg(test)]
            if let Some(tx) = &self.waiting {
                let _ = tx.send(());
            }
        })
    }

    /// The queued moves leave the file as it is.
    fn nothing_to_follow(&self, file: &Path) -> bool {
        let Ok(bytes) = std::fs::read(file) else {
            return false;
        };
        let Ok(text) = std::str::from_utf8(&bytes) else {
            return true;
        };
        let loaded = places::parse_favorites_checked(text);
        loaded.broken || self.applied(&loaded.list) == loaded.list
    }

    /// Write the queued changes. `Ok(None)`: nothing had to be written. On
    /// an error they stay queued for the next save.
    pub fn save(
        &mut self,
        dir: &Path,
        absent: bool,
        kept: &mut dyn FnMut(Kept),
    ) -> Result<Option<Synced>, String> {
        let Some(mine) = self.pending.last().map(|c| c.mine.clone()) else {
            return Ok(None);
        };
        // only others' folders to follow: then there is no file to make or repair
        let edits = self.pending.iter().any(Change::edits);
        let file = places::favorites_file(dir);
        self.locked_out = false;
        if !edits && matches!(std::fs::metadata(&file), Err(e) if crate::config::no_file(&file, &e))
        {
            self.pending.clear();
            return Ok(None);
        }
        // held to the end; without it nothing is written
        let _lock = match self.take_lock(dir) {
            Ok(lock) => lock,
            // (no word of a lock for a rename that is not the file's matter)
            Err(_) if !edits && self.nothing_to_follow(&file) => {
                self.pending.clear();
                return Ok(None);
            }
            Err(why) => {
                self.locked_out = true;
                return Err(why);
            }
        };
        let bytes = match std::fs::read(&file) {
            Ok(b) => Some(b),
            Err(e) if crate::config::no_file(&file, &e) => None,
            Err(e) => return Err(e.to_string()),
        };
        let parsed = bytes.as_deref().map(|b| {
            std::str::from_utf8(b)
                .ok()
                .map(places::parse_favorites_checked)
                .filter(|l| !l.broken)
        });
        let list = match (bytes.as_deref(), parsed) {
            (Some(bytes), Some(Some(theirs))) => {
                let theirs = theirs.list;
                let list = self.applied(&theirs);
                let unrelated = self.unrelated(absent, bytes, &theirs);
                if unrelated && !edits && !self.wrote.is_empty() {
                    // left for a change of ours, which keeps a copy of it
                    self.pending.clear();
                    return Ok(None);
                }
                if unrelated && edits {
                    if let Some(to) = places::keep_unknown(dir, &mut self.aside)? {
                        kept(Kept::Appeared(to));
                    }
                    union(&list, &mine)
                } else if list == theirs {
                    self.pending.clear();
                    self.wrote = list.clone();
                    return Ok(Some(Synced { list, skipped: 0 }));
                } else {
                    list
                }
            }
            _ if !edits => {
                self.pending.clear();
                return Ok(None);
            }
            (Some(_), _) => {
                // an unreadable file is copied aside; no copy, no save
                let to = places::keep_unknown(dir, &mut self.aside).map_err(|e| {
                    crate::tr!(
                        "읽지 못한 파일을 보관할 수 없음 ({e})",
                        "the unreadable file could not be kept ({e})"
                    )
                })?;
                if let Some(to) = to {
                    kept(Kept::Unreadable(to));
                }
                mine
            }
            (None, _) => mine,
        };
        let skipped = places::save_favorites(dir, &list)?;
        let text = places::favorites_toml(&list).0;
        self.wrote = places::parse_favorites(&text).0;
        self.known = Some(text.into_bytes());
        self.seen = None;
        self.pending.clear();
        Ok(Some(Synced { list, skipped }))
    }

    /// The list of the file, when it changed since the last look (by time
    /// and length). `None` also for a file that is gone or unreadable.
    pub fn check(&mut self, dir: &Path, absent: bool) -> Option<Hotlist> {
        let file = places::favorites_file(dir);
        let meta = std::fs::metadata(&file).ok()?;
        let stamp = (meta.modified().ok(), meta.len());
        if self.seen == Some(stamp) {
            return None;
        }
        let bytes = std::fs::read(&file).ok()?;
        let loaded = places::parse_favorites_checked(std::str::from_utf8(&bytes).ok()?);
        if loaded.broken {
            return None;
        }
        // left for the save, which keeps a copy of it
        if !self.wrote.is_empty() && self.unrelated(absent, &bytes, &loaded.list) {
            return None;
        }
        self.seen = Some(stamp);
        if self.pending.is_empty() {
            self.wrote = loaded.list.clone();
        }
        Some(self.applied(&loaded.list))
    }
}

#[cfg(test)]
#[path = "favsync_tests.rs"]
mod tests;
