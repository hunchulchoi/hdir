//! A parallel walk over folders, on the `ignore` crate's walker.
//!
//! What it settles once: no ignore files (a `.gitignore` never hides a
//! folder), no followed links, at most [`MAX_THREADS`] threads, our own
//! hidden rule, a device rule (the allowed set is not only the root's),
//! an alias rule (a path that is the same folders as another) and cancel
//! per entry. What differs per user goes in [`Visit`].
//!
//! `walk` blocks until every one of its threads has ended: run it on a
//! worker the UI never joins, and release that worker's slot when `walk`
//! returns (a thread stuck on a dead mount keeps the slot, as it should).
//! A panic in a visitor stops all threads, then goes on up from `walk`.

use ignore::{WalkBuilder, WalkState};
use std::any::Any;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

/// The most threads one walk uses.
pub const MAX_THREADS: usize = 4;

/// The devices a walk may enter: those of `root` and of `home` and its
/// ancestors (empty when devices tell nothing: nothing is held back).
pub fn allowed_devices(
    root: &Path,
    home: &Path,
    device: &dyn Fn(&Path) -> Option<u64>,
) -> Vec<u64> {
    let mut out: Vec<u64> = Vec::new();
    for p in std::iter::once(root).chain(home.ancestors()) {
        if let Some(d) = device(p)
            && !out.contains(&d)
        {
            out.push(d);
        }
    }
    out
}

/// May `dir` be entered: it is on an allowed device (`allowed` empty: any).
pub fn may_enter(allowed: &[u64], device: &dyn Fn(&Path) -> Option<u64>, dir: &Path) -> bool {
    allowed.is_empty() || device(dir).is_some_and(|d| allowed.contains(&d))
}

/// How a walk behaves.
pub struct Rules<'a> {
    /// Hidden folders are walked and shown.
    pub hidden: bool,
    /// Devices a folder may be entered on (see [`allowed_devices`]).
    pub allowed: &'a [u64],
    pub device: &'a (dyn Fn(&Path) -> Option<u64> + Sync),
    /// Paths that are the same folders as others; not entered from above...
    pub alias: &'a (dyn Fn(&Path) -> bool + Sync),
    /// ...unless this path is at or inside them.
    pub keep: &'a Path,
    pub cancel: &'a AtomicBool,
    /// Threads wanted (at most [`MAX_THREADS`]).
    pub threads: usize,
}

/// A folder the walk came to (or a link to one).
pub struct Folder<'a> {
    pub path: &'a Path,
    pub name: &'a str,
    /// 0 is the folder the walk started at.
    pub depth: usize,
    pub link: bool,
}

pub enum Flow {
    Continue,
    /// Not entered (and not asked about again).
    Skip,
    /// Every thread ends.
    Quit,
}

/// What the walk asks of its user. Called from several threads.
pub trait Visit: Sync {
    /// A folder that passed the hidden and alias rules (the start folder
    /// too). Called before the folder's device is looked at.
    fn folder(&self, folder: &Folder) -> Flow;
    /// A look at the disk that may block comes next (a device, a link's
    /// target). False ends the walk.
    fn before_stat(&self) -> bool {
        true
    }
    /// The folder will be read (the start folder too). False ends the walk.
    fn entered(&self, _path: &Path) -> bool {
        true
    }
    /// An entry or a folder could not be read.
    fn failed(&self) {}
}

/// Walk the folders below `root`. False when it was cut short (cancel or a
/// `Quit`).
pub fn walk(root: &Path, rules: &Rules, visit: &dyn Visit) -> bool {
    let quit = AtomicBool::new(false);
    let panicked: Mutex<Option<Box<dyn Any + Send>>> = Mutex::new(None);
    let mut builder = WalkBuilder::new(root);
    builder
        .standard_filters(false)
        .follow_links(false)
        .threads(rules.threads.clamp(1, MAX_THREADS));
    builder.build_parallel().run(|| {
        let (quit, panicked) = (&quit, &panicked);
        Box::new(move |item| {
            match catch_unwind(AssertUnwindSafe(|| entry(rules, visit, item))) {
                Ok(Flow::Continue) => WalkState::Continue,
                Ok(Flow::Skip) => WalkState::Skip,
                Ok(Flow::Quit) => {
                    quit.store(true, Relaxed);
                    WalkState::Quit
                }
                Err(payload) => {
                    // the walker would wait for this thread for ever
                    let mut slot = panicked.lock().unwrap_or_else(|e| e.into_inner());
                    slot.get_or_insert(payload);
                    quit.store(true, Relaxed);
                    WalkState::Quit
                }
            }
        })
    });
    let payload = panicked.into_inner().unwrap_or_else(|e| e.into_inner());
    if let Some(payload) = payload {
        resume_unwind(payload);
    }
    !quit.load(Relaxed)
}

fn hidden(rules: &Rules, name: &str, item: &ignore::DirEntry) -> bool {
    !rules.hidden
        && (name.starts_with('.')
            || (cfg!(windows)
                && item
                    .metadata()
                    .is_ok_and(|m| crate::panel::is_hidden(name, &m))))
}

fn entry(rules: &Rules, visit: &dyn Visit, item: Result<ignore::DirEntry, ignore::Error>) -> Flow {
    if rules.cancel.load(Relaxed) {
        return Flow::Quit;
    }
    let Ok(item) = item else {
        visit.failed();
        return Flow::Continue;
    };
    let Some(ty) = item.file_type() else {
        return Flow::Continue;
    };
    let link = ty.is_symlink();
    if !ty.is_dir() && !link {
        return Flow::Continue;
    }
    let path = item.path();
    let name = item.file_name().to_string_lossy();
    let depth = item.depth();
    let folder = Folder {
        path,
        name: &name,
        depth,
        link,
    };
    if depth == 0 {
        return match visit.folder(&folder) {
            Flow::Continue if visit.entered(path) => Flow::Continue,
            Flow::Continue => Flow::Quit,
            other => other,
        };
    }
    if hidden(rules, &name, &item) || ((rules.alias)(path) && !rules.keep.starts_with(path)) {
        return Flow::Skip;
    }
    if link {
        // only a link to a folder counts
        if !visit.before_stat() {
            return Flow::Quit;
        }
        if !path.is_dir() {
            return Flow::Continue;
        }
        return match visit.folder(&folder) {
            Flow::Quit => Flow::Quit,
            _ => Flow::Continue,
        };
    }
    match visit.folder(&folder) {
        Flow::Continue => {}
        other => return other,
    }
    if !rules.allowed.is_empty() && !visit.before_stat() {
        return Flow::Quit;
    }
    if !may_enter(rules.allowed, rules.device, path) {
        return Flow::Skip;
    }
    if visit.entered(path) {
        Flow::Continue
    } else {
        Flow::Quit
    }
}
