//! What a permission or owner change was (HDIR-570): each item's mode or
//! owner before and after, for the journal. Looking is [`see`], what is
//! written of it is [`draft`].

use std::collections::{HashMap, HashSet};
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
    /// Modified and status changed, in unix nanoseconds.
    pub mtime: Option<i64>,
    pub ctime: Option<i64>,
}

/// Where the worker leaves its record for the app to take.
pub type Slot = Mutex<Option<Draft>>;

/// `path` itself, no link followed. Blocking.
pub fn see(path: &Path) -> Option<Seen> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let m = std::fs::symlink_metadata(path).ok()?;
        let nanos = |s: i64, n: i64| s.checked_mul(1_000_000_000)?.checked_add(n);
        Some(Seen {
            mode: m.mode() & 0o7777,
            owner: (m.uid(), m.gid()),
            id: (m.dev(), m.ino()),
            dir: m.is_dir(),
            mtime: nanos(m.mtime(), m.mtime_nsec()),
            ctime: nanos(m.ctime(), m.ctime_nsec()),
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
    draft_at(None, op, items, recursive, ended)
}

/// [`draft`] of what is on `host`, or here.
fn draft_at(
    host: Option<&str>,
    op: Op,
    items: &[(PathBuf, Option<Seen>, Option<Seen>)],
    recursive: bool,
    ended: Option<Ended<'_>>,
) -> Draft {
    let mut draft = Draft {
        entry: Entry::new(op),
        look: Vec::new(),
    };
    // why each item failed, and of a folder the first thing below it that did
    let mut told: HashMap<&Path, &str> = HashMap::new();
    for (path, why) in ended.iter().flat_map(|end| end.failed) {
        let above = if recursive { usize::MAX } else { 1 };
        for at in path.ancestors().take(above) {
            told.entry(at).or_insert(why);
        }
    }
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
                let reason = told.get(path.as_path()).copied();
                if recursive {
                    let whole = reason.is_none() && !end.cancelled;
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
                // (to tell whether set-id bits may be given back)
                (item.mtime, item.ctime) = (now.and_then(|n| n.mtime), now.and_then(|n| n.ctime));
            }
        }
        let from = path.parent().unwrap_or(path);
        let src = &draft
            .entry
            .src
            .get_or_insert_with(|| Place::new(host, from))
            .dir;
        if from.as_os_str() != src.os() {
            item.dir = Some(Stored::of(from));
        }
        draft.add(item, Look::No);
    }
    draft
}

/// The record of a change on the server `host` without the values of the
/// items, which were not looked at: it cannot be undone.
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

/// Did a server's change with these lines of `error` do nothing at all?
/// Only what the tools' own lines prove: each item named as failed (below a
/// folder that cannot be told), or the whole command refused.
pub fn nothing_done(error: &str, paths: &[PathBuf], recursive: bool) -> bool {
    let told = |l: &str| l.starts_with("chmod: ") || l.starts_with("chown: ");
    if error.is_empty() || !error.lines().all(told) {
        return false;
    }
    let refused = ["invalid user", "invalid group", "invalid spec"];
    if error.lines().any(|l| refused.iter().any(|r| l.contains(r))) {
        return true;
    }
    if recursive {
        return false;
    }
    let sent: Vec<_> = (paths.iter())
        .map(|p| crate::platform::remote_bytes(p.as_os_str()))
        .collect();
    let sent: Option<HashSet<&str>> = (sent.iter()).map(|p| std::str::from_utf8(p).ok()).collect();
    let Some(sent) = sent else {
        return false;
    };
    let named: HashSet<&str> = (error.lines())
        .filter_map(|line| {
            let told = paths_in(line).into_iter().filter(|p| sent.contains(p));
            // (a line is about one item, and a name may end in another's)
            told.max_by_key(|p| p.len())
        })
        .collect();
    named.len() == sent.len()
}

/// Where a path in a line may begin, and where it may end.
const MOST_ENDS: usize = 16;

/// The paths `line` may tell of: from a `/` in quotes to where they may
/// close, or from one after a space to a `:` or the end. A line with very
/// many of those tells of none.
fn paths_in(line: &str) -> Vec<&str> {
    let quote = |c: char| matches!(c, '\'' | '"' | '`' | '‘' | '’');
    let starts: Vec<(usize, bool)> = (line.match_indices('/'))
        .filter_map(|(at, _)| {
            let before = line[..at].chars().next_back()?;
            (quote(before) || before == ' ').then_some((at, quote(before)))
        })
        .collect();
    let ends: Vec<(usize, bool)> = (line.char_indices())
        .filter(|&(_, c)| quote(c) || c == ':')
        .map(|(at, c)| (at, quote(c)))
        .chain([(line.len(), false)])
        .collect();
    if starts.len().max(ends.len()) > MOST_ENDS {
        return Vec::new();
    }
    let mut told = Vec::new();
    for &(from, quoted) in &starts {
        let close = ends.iter().filter(|e| e.0 > from && e.1 == quoted);
        told.extend(close.map(|&(to, _)| &line[from..to]));
    }
    told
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

/// Why a change on a server was not begun: cancelled while it was looked at
/// what is there.
pub fn cancelled_before() -> &'static str {
    crate::i18n::t(
        "취소됨: 아무것도 바꾸지 않음",
        "Cancelled: nothing was changed",
    )
}

/// [`noted`] for a change on the server `host`. `look` is asked before and
/// after the change, and gives all of `paths` in their order, or nothing: with
/// both looks the record has each value, as [`noted`] has it here. What
/// `cancel` stops before the change is not begun ([`cancelled_before`]).
pub fn noted_server(
    slot: &Slot,
    (op, recursive): (Op, bool),
    host: &str,
    paths: &[PathBuf],
    cancel: &std::sync::atomic::AtomicBool,
    look: &dyn Fn() -> Option<Vec<crate::journal_undo::Found>>,
    change: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    put(slot, Some(server_draft(op, host, paths, false)));
    let seen = || {
        let all = look().filter(|all| all.len() == paths.len())?;
        all.into_iter()
            .map(|f| {
                Some(Seen {
                    mode: f.mode,
                    owner: f.owner,
                    id: f.id?,
                    dir: f.dir,
                    mtime: f.mtime,
                    ctime: f.ctime,
                })
            })
            .collect::<Option<Vec<_>>>()
    };
    let before = seen();
    if cancel.load(std::sync::atomic::Ordering::Relaxed) {
        put(slot, None);
        return Err(cancelled_before().into());
    }
    let done = change();
    match &done {
        Ok(()) => {
            let both = before.and_then(|before| Some((before, seen()?)));
            let draft = match both {
                Some((before, now)) => {
                    let items: Vec<_> = (paths.iter().zip(before).zip(now))
                        .map(|((p, b), n)| (p.clone(), Some(b), Some(n)))
                        .collect();
                    let ended = Ended {
                        failed: &[],
                        cancelled: false,
                    };
                    draft_at(Some(host), op, &items, recursive, Some(ended))
                }
                None => server_draft(op, host, paths, true),
            };
            put(slot, Some(draft));
        }
        // (an operation where nothing was done is in the failure log only)
        Err(e) if nothing_done(e, paths, recursive) => put(slot, None),
        Err(_) => {}
    }
    done
}

/// What `paths` are on the server, for a record (`journaled`). Blocking.
pub fn look_server(
    s: &crate::session::RemoteSession,
    paths: &[PathBuf],
    journaled: bool,
    cancel: &std::sync::atomic::AtomicBool,
) -> Option<Vec<crate::journal_undo::Found>> {
    let paths: Vec<&Path> = paths.iter().map(PathBuf::as_path).collect();
    journaled
        .then(|| crate::remote_look::all_there(s, &paths, cancel))
        .flatten()
}

#[cfg(test)]
#[path = "perm_journal_tests.rs"]
mod tests;
