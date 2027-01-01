//! What a permission or owner change was (HDIR-570): each item's mode or
//! owner before and after, for the journal. Looking is [`see`], what is
//! written of it is [`draft`].

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::journal::{Draft, Entry, FAILED, Item, Look, OK, Op, PARTIAL, Place, Stored};

/// What one item was at a look.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Seen {
    pub mode: u32,
    pub owner: (u32, u32),
    pub id: (u64, u64),
    pub dir: bool,
}

/// Where the worker leaves its record for the app to take.
pub type Slot = Mutex<Option<Draft>>;

/// `path` itself, no link followed. Blocking.
pub fn see(path: &Path) -> Option<Seen> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let m = std::fs::symlink_metadata(path).ok()?;
        Some(Seen {
            mode: m.mode() & 0o7777,
            owner: (m.uid(), m.gid()),
            id: (m.dev(), m.ino()),
            dir: m.is_dir(),
        })
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        None
    }
}

/// How a change ended, for [`draft`].
#[derive(Debug, Clone, Copy)]
pub struct Ended<'a> {
    pub failed: &'a [(PathBuf, String)],
    pub cancelled: bool,
}

/// The record of the change `op` of `items`, each with what it was before
/// and is now. `ended`: `None` while the change has not ended, so that how
/// far it came is not known. A change of all below a folder keeps the
/// folder's values only.
pub fn draft(
    op: Op,
    items: &[(PathBuf, Option<Seen>, Option<Seen>)],
    recursive: bool,
    ended: Option<Ended<'_>>,
) -> Draft {
    let mut draft = Draft {
        entry: Entry::new(op),
        look: Vec::new(),
    };
    for (path, before, now) in items {
        let Some(before) = before else { continue };
        let recursive = recursive && before.dir;
        let now = now.filter(|n| n.id == before.id);
        let changed = now.is_some_and(|now| match op {
            Op::Chown => now.owner != before.owner,
            _ => now.mode != before.mode,
        });
        let (result, reason) = match ended {
            None => (PARTIAL, None),
            Some(end) => {
                let failed = (end.failed.iter())
                    .find(|(p, _)| p == path || (recursive && p.starts_with(path)));
                let reason = failed.map(|(_, why)| why.as_str());
                if recursive {
                    let whole = failed.is_none() && !end.cancelled;
                    (if whole { OK } else { PARTIAL }, reason)
                } else if changed {
                    (OK, None)
                } else if reason.is_some() {
                    (FAILED, reason)
                } else {
                    // nothing was done to it
                    continue;
                }
            }
        };
        let name = path.file_name().unwrap_or(path.as_os_str());
        let mut item = Item::new(name, reason);
        item.result = result.to_string();
        item.recursive = recursive;
        (item.dev, item.ino) = (Some(before.id.0), Some(before.id.1));
        match op {
            Op::Chown => {
                item.owner_was = Some(before.owner);
                item.owner_now = now.map(|n| n.owner);
            }
            _ => {
                item.mode_was = Some(before.mode);
                item.mode_now = now.map(|n| n.mode);
            }
        }
        let from = path.parent().unwrap_or(path);
        let src = &draft
            .entry
            .src
            .get_or_insert_with(|| Place::new(None, from))
            .dir;
        if from.as_os_str() != src.os() {
            item.dir = Some(Stored::of(from));
        }
        draft.add(item, Look::No);
    }
    draft
}

/// The record of a change on the server `host`: what the items were there is
/// not looked at, so it cannot be undone.
pub fn server_draft(op: Op, host: &str, paths: &[PathBuf], done: bool) -> Draft {
    let mut draft = Draft {
        entry: Entry::new(op),
        look: Vec::new(),
    };
    for path in paths {
        let name = path.file_name().unwrap_or(path.as_os_str());
        let mut item = Item::new(name, None);
        if !done {
            item.result = PARTIAL.to_string();
        }
        let from = path.parent().unwrap_or(path);
        let src = &draft
            .entry
            .src
            .get_or_insert_with(|| Place::new(Some(host), from))
            .dir;
        if from.as_os_str() != src.os() {
            item.dir = Some(Stored::of(from));
        }
        draft.add(item, Look::No);
    }
    draft
}

fn put(slot: &Slot, draft: Option<Draft>) {
    if let Ok(mut slot) = slot.lock() {
        *slot = draft;
    }
}

/// Make the change `change` to `paths` here and leave its record in `slot`:
/// from the start as one that did not get to its end, for hdir may not wait
/// for it. Blocking.
pub fn noted(
    slot: &Slot,
    op: Op,
    paths: &[PathBuf],
    recursive: bool,
    change: impl FnOnce() -> Result<crate::perms::BatchReport, String>,
) -> Result<crate::perms::BatchReport, String> {
    let mut items: Vec<_> = paths.iter().map(|p| (p.clone(), see(p), None)).collect();
    put(slot, Some(draft(op, &items, recursive, None)));
    let report = change();
    match &report {
        Ok(report) => {
            for item in &mut items {
                item.2 = see(&item.0);
            }
            let ended = Ended {
                failed: &report.failed,
                cancelled: report.cancelled,
            };
            put(slot, Some(draft(op, &items, recursive, Some(ended))));
        }
        // refused before it began
        Err(_) => put(slot, None),
    }
    report
}

/// [`noted`] for a change on the server `host`.
pub fn noted_server(
    slot: &Slot,
    op: Op,
    host: &str,
    paths: &[PathBuf],
    change: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    put(slot, Some(server_draft(op, host, paths, false)));
    let done = change();
    if done.is_ok() {
        put(slot, Some(server_draft(op, host, paths, true)));
    }
    done
}

#[cfg(test)]
#[path = "perm_journal_tests.rs"]
mod tests;
