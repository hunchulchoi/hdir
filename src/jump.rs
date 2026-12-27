//! Jump to a file below the active folder (Ctrl+P): the engine behind the
//! popup, pure of the app. See [`crate::jump_view`] for the popup itself.
//!
//! One walk per popup, not per keystroke. A walker thread (on the parallel
//! walker, [`crate::pwalk`], holding one of the shared walker slots) collects
//! the paths below the start folder once, as `/`-separated text relative to
//! it, and sends them in batches to the engine thread. The engine keeps them
//! in a few big text arenas ([`Batch`]: one `String` per few thousand paths,
//! not one allocation per path) and answers each query by scoring every
//! collected path: on the engine's helper threads, never on the UI thread, in
//! a pass the next keystroke cancels (a revision number the UI bumps; the
//! scorers look at it between small steps). Paths that arrive while a query
//! stands are scored as they come and merged into its best [`TOP`] results.
//! The UI only reads the latest [`Snapshot`] from a one-slot mailbox.
//!
//! Bounded: at most [`MAX_CANDIDATES`] paths (and [`MAX_PATH_BYTES`] of
//! path text) are kept; the walk stops there and says so ([`Walk::Done`]'s
//! `capped`). Which paths a capped walk kept is whichever the walker threads
//! found first: narrow the start folder.
//!
//! Names: scoring and drawing use the text with a lossy conversion; a name
//! that is not Unicode keeps its real path beside the text ([`Batch::real`]),
//! so a hit always opens the right file. On Windows the text has `/` where
//! the path has `\`; on Unix a `\` in a name stays.

use std::cmp::{Ordering as Cmp, Reverse};
use std::collections::BinaryHeap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::fuzzy::{Query, Scorer};
use crate::pwalk::{self, Flow, Folder, Leaf, Rules, Visit};
use crate::search::Env;
use crate::search_view::Slot;

/// Paths kept at most. Measured over a home folder's `projects` (826,239
/// paths, release build): the process grew by 72 MB while they were
/// collected and scored, about 87 bytes a path (text, index, the results and
/// the scorers' scratch), so this is about 45 MB. With the ignore rules on
/// the same folder has 43,587 paths and 8 MB.
pub const MAX_CANDIDATES: usize = 500_000;
/// Entries walked at most where git's rules could not be read.
const MAX_UNRULED: usize = 100_000;
/// Path text kept at most (a folder of very long names stops here before it
/// reaches the count).
pub const MAX_PATH_BYTES: usize = 96 * 1024 * 1024;
/// Results kept and shown.
pub const TOP: usize = 1000;
/// Paths the walker's threads hold back before they send them on.
const WALK_FLUSH: usize = 1024;
/// A sealed arena holds about this many paths: the unit scored in parallel
/// and the longest stretch between two looks at the cancel flag.
const SEAL_AT: usize = 4096;
/// Least time between two passes while paths keep arriving.
const INTERVAL: Duration = Duration::from_millis(30);
/// Fewer paths than this are scored on the engine thread alone.
const PARALLEL_MIN: usize = 16_384;
/// Scoring threads at most.
const MAX_SCORERS: usize = 4;
/// Directories whose contents are version control's own: not entered while
/// the ignore rules are on (the folder itself is still a candidate).
const VCS_DIRS: [&str; 3] = [".git", ".hg", ".svn"];

/// The kinds of a collected path, in its arena's flag byte.
const DIR: u8 = 1;

/// Paths, back to back in one `String`: `ends[i]` is where path `i` ends.
#[derive(Debug, Default)]
pub struct Batch {
    text: String,
    ends: Vec<u32>,
    flags: Vec<u8>,
    /// The real relative path of the entries whose name is not Unicode,
    /// by index (ascending).
    odd: Vec<(u32, OsString)>,
}

fn push_slashed(out: &mut String, s: &str) {
    if cfg!(windows) {
        out.extend(s.chars().map(|c| if c == '\\' { '/' } else { c }));
    } else {
        out.push_str(s);
    }
}

impl Batch {
    pub fn len(&self) -> usize {
        self.ends.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ends.is_empty()
    }

    /// Add `rel` (a path below the start folder); the bytes of text added.
    pub fn push(&mut self, rel: &Path, dir: bool) -> usize {
        let before = self.text.len();
        let at = self.ends.len() as u32;
        match rel.to_str() {
            Some(s) => push_slashed(&mut self.text, s),
            None => {
                push_slashed(&mut self.text, &rel.to_string_lossy());
                self.odd.push((at, rel.as_os_str().to_owned()));
            }
        }
        self.ends.push(self.text.len() as u32);
        self.flags.push(if dir { DIR } else { 0 });
        self.text.len() - before
    }

    /// The text of entry `i`: relative, `/` separated.
    pub fn path(&self, i: usize) -> &str {
        let start = if i == 0 { 0 } else { self.ends[i - 1] as usize };
        &self.text[start..self.ends[i] as usize]
    }

    pub fn is_dir(&self, i: usize) -> bool {
        self.flags[i] & DIR != 0
    }

    /// The real relative path of entry `i` (what to join to the start
    /// folder to open it).
    pub fn real(&self, i: usize) -> PathBuf {
        match self.odd.binary_search_by_key(&(i as u32), |(k, _)| *k) {
            Ok(at) => PathBuf::from(&self.odd[at].1),
            Err(_) => self.path(i).split('/').collect(),
        }
    }

    pub fn append(&mut self, other: Batch) {
        let (bytes, count) = (self.text.len() as u32, self.ends.len() as u32);
        self.text.push_str(&other.text);
        self.ends.extend(other.ends.iter().map(|e| e + bytes));
        self.flags.extend(other.flags);
        self.odd
            .extend(other.odd.into_iter().map(|(i, o)| (i + count, o)));
    }
}

/// One result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    /// Relative, `/` separated, lossy: what is scored and drawn.
    pub text: String,
    /// The real relative path.
    pub rel: PathBuf,
    pub is_dir: bool,
    pub score: u32,
}

/// What became of git's ignore rules when they were asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Unread {
    /// They were read.
    #[default]
    No,
    /// Somewhere they could not be: all of it was walked without them.
    All,
    /// The same, and that walk was cut short.
    Cut,
}

/// How the walk stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Walk {
    #[default]
    Reading,
    /// Over. `capped`: more paths exist than were kept.
    Done {
        capped: bool,
        skipped: usize,
        unread: Unread,
    },
    /// The walker died (a panic).
    Failed,
}

/// What the engine knows, as of one pass.
#[derive(Debug, Clone, Default)]
pub struct Snapshot {
    /// The query revision it answers.
    pub rev: u64,
    /// The best [`Config::top`], best first.
    pub hits: Vec<Hit>,
    /// Paths that matched (all of them, not only the kept hits).
    pub matched: usize,
    /// Paths collected so far.
    pub total: usize,
    pub walk: Walk,
}

/// What a popup needs of the world (tests replace it).
#[derive(Clone)]
pub struct Config {
    /// Paths kept at most.
    pub cap: usize,
    /// Path text kept at most.
    pub max_bytes: usize,
    /// Results kept.
    pub top: usize,
    /// Scoring threads at most.
    pub scorers: usize,
    pub env: Env,
}

impl Config {
    pub fn system() -> Config {
        let cpus = std::thread::available_parallelism().map_or(2, |n| n.get());
        Config {
            cap: MAX_CANDIDATES,
            max_bytes: MAX_PATH_BYTES,
            top: TOP,
            scorers: cpus.clamp(1, MAX_SCORERS),
            env: Env::system(),
        }
    }
}

/// What the engine's thread and the UI share.
#[derive(Default)]
struct Shared {
    /// The newest query revision: a pass for an older one gives up.
    rev: AtomicU64,
    /// The popup is gone.
    closed: AtomicBool,
    /// The engine thread has ended.
    ended: AtomicBool,
}

pub(crate) enum Msg {
    Entries(Batch),
    Walked(Walk),
    Query(u64, Query),
    Quit,
}

fn locked<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The UI's end of one popup's engine and walker. Dropping it stops both
/// (the threads end by themselves; nothing is joined).
pub struct Handle {
    tx: Sender<Msg>,
    shared: Arc<Shared>,
    mailbox: Arc<Mutex<Option<Snapshot>>>,
    /// Stops the walker.
    cancel: Arc<AtomicBool>,
    cfg: Config,
}

impl Drop for Handle {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        self.shared.closed.store(true, Ordering::Relaxed);
        let _ = self.tx.send(Msg::Quit);
    }
}

impl Handle {
    /// Start the engine thread (the walker comes with [`Handle::walk`]).
    pub fn start(cfg: Config) -> std::io::Result<Handle> {
        let (tx, rx) = mpsc::channel();
        let shared = Arc::new(Shared::default());
        let mailbox = Arc::new(Mutex::new(None));
        let engine = Engine::new(rx, Arc::clone(&shared), Arc::clone(&mailbox), &cfg);
        std::thread::Builder::new()
            .name("hdir-jump".into())
            .spawn(move || engine.run())?;
        Ok(Handle {
            tx,
            shared,
            mailbox,
            cancel: Arc::new(AtomicBool::new(false)),
            cfg,
        })
    }

    /// A handle with no engine behind it (tests that feed snapshots).
    #[cfg(test)]
    pub(crate) fn detached(cfg: Config) -> Handle {
        let (tx, _rx) = mpsc::channel();
        Handle {
            tx,
            shared: Arc::default(),
            mailbox: Arc::default(),
            cancel: Arc::new(AtomicBool::new(false)),
            cfg,
        }
    }

    /// Put a snapshot where [`Handle::take`] finds it (tests).
    #[cfg(test)]
    pub(crate) fn offer(&self, snap: Snapshot) {
        *locked(&self.mailbox) = Some(snap);
    }

    /// Hand the engine paths as if the walker had found them (tests).
    #[cfg(test)]
    pub(crate) fn feed(&self, batch: Batch) {
        let _ = self.tx.send(Msg::Entries(batch));
    }

    /// The engine thread ended while the popup is open: it died.
    pub fn failed(&self) -> bool {
        self.shared.ended.load(Ordering::Relaxed) && !self.shared.closed.load(Ordering::Relaxed)
    }

    /// Make the handle believe the engine died (tests).
    #[cfg(test)]
    pub(crate) fn kill_engine(&self) {
        self.shared.ended.store(true, Ordering::Relaxed);
    }

    /// Whether the engine thread has ended (tests watch it from outside).
    #[cfg(test)]
    pub(crate) fn engine_ended(&self) -> impl Fn() -> bool + use<> {
        let shared = Arc::clone(&self.shared);
        move || shared.ended.load(Ordering::Relaxed)
    }

    /// A new query. Returns its revision; the engine drops the pass for
    /// the older one at its next step.
    pub fn query(&self, text: &str) -> u64 {
        let rev = self.shared.rev.fetch_add(1, Ordering::SeqCst) + 1;
        let _ = self.tx.send(Msg::Query(rev, Query::parse(text)));
        rev
    }

    /// The newest snapshot, once.
    pub fn take(&self) -> Option<Snapshot> {
        locked(&self.mailbox).take()
    }

    /// Start the walk below `root` on its own thread, which owns `slot` and
    /// gives it back when the walk ends (or the thread dies).
    pub fn walk(
        &self,
        root: PathBuf,
        hidden: bool,
        git_ignore: bool,
        slot: Slot,
    ) -> std::io::Result<()> {
        let tx = self.tx.clone();
        let (cancel, cfg) = (Arc::clone(&self.cancel), self.cfg.clone());
        std::thread::Builder::new()
            .name("hdir-jump-walk".into())
            .spawn(move || {
                let mut guard = WalkGuard {
                    tx: tx.clone(),
                    sent: false,
                };
                let end = run_walk(&root, hidden, git_ignore, &cfg, &cancel, &tx);
                // the slot is free before the popup hears of the end
                drop(slot);
                guard.sent = true;
                let _ = tx.send(Msg::Walked(end));
            })
            .map(|_| ())
    }
}

/// Tells the engine the walker died, if it ends without saying it is done.
struct WalkGuard {
    tx: Sender<Msg>,
    sent: bool,
}

impl Drop for WalkGuard {
    fn drop(&mut self) {
        if !self.sent {
            let _ = self.tx.send(Msg::Walked(Walk::Failed));
        }
    }
}

// ---- the walker ----

/// What the walker's threads share: each path is added where it is found.
struct Collector {
    root: PathBuf,
    cap: usize,
    max_bytes: usize,
    /// Paths reserved, and their text.
    count: AtomicUsize,
    bytes: AtomicUsize,
    /// A path beyond the cap was found.
    capped: AtomicBool,
    skipped: AtomicUsize,
    /// Nobody listens (the engine is gone) or the cap was hit.
    stopped: AtomicBool,
    cancel: Arc<AtomicBool>,
    tx: Sender<Msg>,
    pending: Mutex<Batch>,
    /// Do not enter a version control folder.
    vcs_skip: bool,
    /// What [`Visit::unruled`] told.
    unread: Mutex<Unread>,
}

impl Collector {
    fn over(&self) -> bool {
        self.stopped.load(Ordering::Relaxed) || self.cancel.load(Ordering::Relaxed)
    }

    /// Take a place for a path of `len` bytes; false when the cap is hit.
    fn reserve(&self, len: usize) -> bool {
        let mut n = self.count.load(Ordering::SeqCst);
        while n < self.cap {
            match self
                .count
                .compare_exchange_weak(n, n + 1, Ordering::SeqCst, Ordering::SeqCst)
            {
                Ok(_) => {
                    let used = self.bytes.fetch_add(len, Ordering::SeqCst) + len;
                    if used > self.max_bytes {
                        self.count.fetch_sub(1, Ordering::SeqCst);
                        return false;
                    }
                    return true;
                }
                Err(now) => n = now,
            }
        }
        false
    }

    fn send(&self, batch: Batch) -> bool {
        if batch.is_empty() {
            return true;
        }
        if self.tx.send(Msg::Entries(batch)).is_err() {
            self.stopped.store(true, Ordering::Relaxed);
            return false;
        }
        true
    }

    fn flush(&self) -> bool {
        let batch = std::mem::take(&mut *locked(&self.pending));
        self.send(batch)
    }

    fn add(&self, path: &Path, dir: bool) -> Flow {
        if self.over() {
            return Flow::Quit;
        }
        let rel = path.strip_prefix(&self.root).unwrap_or(path);
        if !self.reserve(rel.as_os_str().len()) {
            self.capped.store(true, Ordering::SeqCst);
            self.stopped.store(true, Ordering::Relaxed);
            return Flow::Quit;
        }
        let full = {
            let mut pending = locked(&self.pending);
            pending.push(rel, dir);
            (pending.len() >= WALK_FLUSH).then(|| std::mem::take(&mut *pending))
        };
        match full {
            Some(batch) => {
                if self.send(batch) {
                    Flow::Continue
                } else {
                    Flow::Quit
                }
            }
            None => Flow::Continue,
        }
    }
}

impl Visit for Collector {
    fn folder(&self, f: &Folder) -> Flow {
        match self.add(f.path, true) {
            Flow::Continue if self.vcs_skip && !f.link && VCS_DIRS.contains(&f.name) => Flow::Skip,
            flow => flow,
        }
    }

    fn leaf(&self, leaf: &Leaf) -> Flow {
        match self.add(leaf.path, false) {
            Flow::Continue => Flow::Skip, // never queued: nothing is read
            flow => flow,
        }
    }

    fn before_blocking(&self) -> bool {
        // what was found goes on before the next look at the disk, which
        // may hang on a dead mount
        self.flush() && !self.over()
    }

    fn unruled(&self, cut: bool) {
        *locked(&self.unread) = if cut { Unread::Cut } else { Unread::All };
    }

    fn failed(&self) {
        self.skipped.fetch_add(1, Ordering::Relaxed);
    }
}

fn run_walk(
    root: &Path,
    hidden: bool,
    git_ignore: bool,
    cfg: &Config,
    cancel: &Arc<AtomicBool>,
    tx: &Sender<Msg>,
) -> Walk {
    let collector = Arc::new(Collector {
        root: root.to_path_buf(),
        cap: cfg.cap,
        max_bytes: cfg.max_bytes,
        count: AtomicUsize::new(0),
        bytes: AtomicUsize::new(0),
        capped: AtomicBool::new(false),
        skipped: AtomicUsize::new(0),
        stopped: AtomicBool::new(false),
        cancel: Arc::clone(cancel),
        tx: tx.clone(),
        pending: Mutex::default(),
        vcs_skip: git_ignore,
        unread: Mutex::default(),
    });
    let rules = Rules {
        hidden,
        // the start folder's device only (empty when devices tell nothing)
        allowed: (cfg.env.device)(root).into_iter().collect(),
        device: Arc::clone(&cfg.env.device),
        alias: Arc::clone(&cfg.env.alias),
        keep: root.to_path_buf(),
        away: cfg.env.folder.clone(),
        link_away: crate::cloud::link_rule(crate::cloud::here()),
        ignore_away: git_ignore.then(|| pwalk::GitAway {
            away: Arc::clone(&cfg.env.away),
            cap: MAX_UNRULED,
        }),
        cancel: Arc::clone(cancel),
        threads: cfg.env.threads,
        files: true,
    };
    let visit: Arc<dyn Visit> = Arc::clone(&collector) as Arc<dyn Visit>;
    pwalk::walk_with(root, &rules, &visit, git_ignore);
    collector.flush();
    Walk::Done {
        capped: collector.capped.load(Ordering::SeqCst),
        skipped: collector.skipped.load(Ordering::Relaxed),
        unread: *locked(&collector.unread),
    }
}

// ---- the engine ----

/// A scored path: where it is (`batch`, `i`) and its text length.
#[derive(Debug, Clone, Copy)]
struct Scored {
    score: u32,
    len: u32,
    batch: u32,
    i: u32,
}

/// The order of results, best first: the higher score, then the shorter
/// path, then the path itself (so a result never depends on which thread
/// scored what, or in which order paths arrived), then where it is.
fn better(a: &Scored, a_text: &str, b: &Scored, b_text: &str) -> Cmp {
    b.score
        .cmp(&a.score)
        .then(a.len.cmp(&b.len))
        .then_with(|| a_text.cmp(b_text))
        .then(a.batch.cmp(&b.batch))
        .then(a.i.cmp(&b.i))
}

/// A scored path with its text, ordered with the best one the greatest.
struct Ranked<'a> {
    s: Scored,
    text: &'a str,
}

impl PartialEq for Ranked<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Cmp::Equal
    }
}
impl Eq for Ranked<'_> {}
impl PartialOrd for Ranked<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<Cmp> {
        Some(self.cmp(other))
    }
}
impl Ord for Ranked<'_> {
    fn cmp(&self, other: &Self) -> Cmp {
        better(&other.s, other.text, &self.s, self.text)
    }
}

/// One scoring pass over some arenas.
struct Pass {
    best: Vec<Scored>,
    matched: usize,
}

/// The best `top` of a stream: a min-heap of the kept ones.
struct Keep<'a> {
    top: usize,
    heap: BinaryHeap<Reverse<Ranked<'a>>>,
}

impl<'a> Keep<'a> {
    fn offer(&mut self, s: Scored, text: &'a str) {
        let r = Ranked { s, text };
        if self.heap.len() < self.top {
            self.heap.push(Reverse(r));
        } else if self.heap.peek().is_some_and(|worst| r > worst.0) {
            self.heap.pop();
            self.heap.push(Reverse(r));
        }
    }
}

/// Score `batches` (which are sealed arenas number `first`, `first + 1`...)
/// against `q`, on up to `scorers.len()` threads. None when `live` says the
/// pass is no longer wanted.
fn score_pass(
    batches: &[Arc<Batch>],
    first: usize,
    q: &Query,
    top: usize,
    scorers: &mut [Scorer],
    live: &(dyn Fn() -> bool + Sync),
) -> Option<Pass> {
    let paths: usize = batches.iter().map(|b| b.len()).sum();
    let threads = if paths < PARALLEL_MIN {
        1
    } else {
        scorers.len().min(batches.len()).max(1)
    };
    let next = AtomicUsize::new(0);
    let work = |sc: &mut Scorer| -> Option<Pass> {
        let mut keep = Keep {
            top,
            heap: BinaryHeap::new(),
        };
        let mut matched = 0;
        loop {
            let k = next.fetch_add(1, Ordering::SeqCst);
            let Some(batch) = batches.get(k) else { break };
            if !live() {
                return None;
            }
            for i in 0..batch.len() {
                if i % 1024 == 1023 && !live() {
                    return None;
                }
                let path = batch.path(i);
                if let Some(score) = sc.score_path(q, path) {
                    matched += 1;
                    let s = Scored {
                        score,
                        len: path.len() as u32,
                        batch: (first + k) as u32,
                        i: i as u32,
                    };
                    keep.offer(s, path);
                }
            }
        }
        Some(Pass {
            best: keep.heap.into_iter().map(|r| r.0.s).collect(),
            matched,
        })
    };
    if threads == 1 {
        return work(&mut scorers[0]);
    }
    let parts: Vec<Option<Pass>> = std::thread::scope(|s| {
        let work = &work;
        let handles: Vec<_> = scorers[..threads]
            .iter_mut()
            .map(|sc| s.spawn(move || work(sc)))
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().unwrap_or_else(|e| std::panic::resume_unwind(e)))
            .collect()
    });
    let mut all = Pass {
        best: Vec::new(),
        matched: 0,
    };
    for part in parts {
        let part = part?;
        all.matched += part.matched;
        all.best.extend(part.best);
    }
    Some(all)
}

struct EndGuard(Arc<Shared>);

impl Drop for EndGuard {
    fn drop(&mut self) {
        self.0.ended.store(true, Ordering::Relaxed);
    }
}

struct Engine {
    rx: Receiver<Msg>,
    shared: Arc<Shared>,
    mailbox: Arc<Mutex<Option<Snapshot>>>,
    top: usize,
    scorers: Vec<Scorer>,
    /// Scored in parallel, kept for the next passes.
    sealed: Vec<Arc<Batch>>,
    /// Arrived, not yet in an arena of its own.
    tail: Batch,
    total: usize,
    walk: Walk,
    /// The query and its revision; None before the first.
    query: Option<(u64, Query)>,
    /// The sealed arenas scored for `best`.
    covered: usize,
    /// The best of what was scored, best first.
    best: Vec<Scored>,
    matched: usize,
    /// `best` and `covered` are not for the current query.
    reset: bool,
    /// Something changed since the last pass.
    dirty: bool,
}

impl Engine {
    fn new(
        rx: Receiver<Msg>,
        shared: Arc<Shared>,
        mailbox: Arc<Mutex<Option<Snapshot>>>,
        cfg: &Config,
    ) -> Engine {
        Engine {
            rx,
            shared,
            mailbox,
            top: cfg.top.max(1),
            scorers: (0..cfg.scorers.clamp(1, MAX_SCORERS))
                .map(|_| Scorer::new())
                .collect(),
            sealed: Vec::new(),
            tail: Batch::default(),
            total: 0,
            walk: Walk::Reading,
            query: None,
            covered: 0,
            best: Vec::new(),
            matched: 0,
            reset: true,
            dirty: true,
        }
    }

    fn closed(&self) -> bool {
        self.shared.closed.load(Ordering::Relaxed)
    }

    /// False when the popup is gone.
    fn handle(&mut self, msg: Msg) -> bool {
        match msg {
            Msg::Entries(batch) => {
                self.total += batch.len();
                self.tail.append(batch);
                if self.tail.len() >= SEAL_AT {
                    self.seal();
                }
            }
            Msg::Walked(walk) => self.walk = walk,
            Msg::Query(rev, q) => {
                self.query = Some((rev, q));
                self.reset = true;
            }
            Msg::Quit => return false,
        }
        self.dirty = true;
        true
    }

    fn seal(&mut self) {
        if !self.tail.is_empty() {
            self.sealed.push(Arc::new(std::mem::take(&mut self.tail)));
        }
    }

    fn run(mut self) {
        let _end = EndGuard(Arc::clone(&self.shared));
        let mut last = Instant::now()
            .checked_sub(INTERVAL)
            .unwrap_or_else(Instant::now);
        loop {
            if self.closed() {
                return;
            }
            let msg = if self.dirty {
                // a new query goes at once; paths wait for the interval
                let wait = if self.reset {
                    Duration::ZERO
                } else {
                    INTERVAL.saturating_sub(last.elapsed())
                };
                match self.rx.recv_timeout(wait) {
                    Ok(m) => Some(m),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => return,
                }
            } else {
                match self.rx.recv() {
                    Ok(m) => Some(m),
                    Err(_) => return,
                }
            };
            if let Some(m) = msg
                && !self.handle(m)
            {
                return;
            }
            while let Ok(m) = self.rx.try_recv() {
                if !self.handle(m) {
                    return;
                }
            }
            if self.dirty && (self.reset || last.elapsed() >= INTERVAL) {
                self.advance();
                last = Instant::now();
            }
        }
    }

    /// Score what is new for the standing query and publish.
    fn advance(&mut self) {
        self.seal();
        let rev = self.query.as_ref().map_or(0, |(g, _)| *g);
        let blank = self.query.as_ref().is_none_or(|(_, q)| q.is_empty());
        if blank {
            self.best.clear();
            self.matched = 0;
            self.covered = self.sealed.len();
            self.reset = false;
        } else if let Some((_, q)) = &self.query {
            if self.reset {
                self.best.clear();
                self.matched = 0;
                self.covered = 0;
            }
            let shared = Arc::clone(&self.shared);
            let live = move || {
                !shared.closed.load(Ordering::Relaxed) && shared.rev.load(Ordering::SeqCst) == rev
            };
            let fresh = &self.sealed[self.covered..];
            let pass = if fresh.is_empty() {
                Some(Pass {
                    best: Vec::new(),
                    matched: 0,
                })
            } else {
                score_pass(fresh, self.covered, q, self.top, &mut self.scorers, &live)
            };
            let Some(pass) = pass else {
                // a newer query is on its way (or the popup is gone): the
                // partial answer is not kept
                self.reset = true;
                std::thread::yield_now();
                return;
            };
            self.covered = self.sealed.len();
            self.matched += pass.matched;
            self.best.extend(pass.best);
            let sealed = &self.sealed;
            let text = |s: &Scored| sealed[s.batch as usize].path(s.i as usize);
            self.best.sort_by(|a, b| better(a, text(a), b, text(b)));
            self.best.truncate(self.top);
            self.reset = false;
        }
        self.dirty = false;
        let hits = self
            .best
            .iter()
            .map(|s| {
                let batch = &self.sealed[s.batch as usize];
                let i = s.i as usize;
                Hit {
                    text: batch.path(i).to_string(),
                    rel: batch.real(i),
                    is_dir: batch.is_dir(i),
                    score: s.score,
                }
            })
            .collect();
        *locked(&self.mailbox) = Some(Snapshot {
            rev,
            hits,
            matched: self.matched,
            total: self.total,
            walk: self.walk,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn slots() -> (crate::search_view::Slots, Arc<AtomicUsize>) {
        let live = Arc::new(AtomicUsize::new(0));
        (crate::search_view::Slots::new(Arc::clone(&live), 2), live)
    }

    fn cfg() -> Config {
        Config {
            cap: 100_000,
            max_bytes: 1 << 20,
            top: 50,
            scorers: 2,
            env: Env {
                device: Arc::new(|_| None),
                alias: Arc::new(|_| false),
                threads: 2,
                away: Arc::new(|_| false),
                opened: Arc::new(|_| false),
                folder: None,
                mask_env: true,
            },
        }
    }

    /// Wait until `done` says so of the newest snapshot (10 s at most).
    fn wait_for(
        h: &Handle,
        mut have: Option<Snapshot>,
        done: impl Fn(&Snapshot) -> bool,
    ) -> Snapshot {
        let start = Instant::now();
        loop {
            if let Some(s) = h.take() {
                have = Some(s);
            }
            if let Some(s) = have.as_ref().filter(|s| done(s)) {
                return s.clone();
            }
            assert!(
                start.elapsed() < Duration::from_secs(30),
                "timed out: {have:?}"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// Open a popup on `root`, wait for the walk to end, then ask `q`.
    fn ask(root: &Path, q: &str, hidden: bool, git: bool, cfg: Config) -> Snapshot {
        let h = Handle::start(cfg).unwrap();
        let (slots, _) = slots();
        h.walk(root.to_path_buf(), hidden, git, slots.take().unwrap())
            .unwrap();
        let rev = h.query(q);
        wait_for(&h, None, |s| {
            s.rev == rev && matches!(s.walk, Walk::Done { .. })
        })
    }

    fn texts(s: &Snapshot) -> Vec<&str> {
        s.hits.iter().map(|h| h.text.as_str()).collect()
    }

    fn touch(root: &Path, rel: &str) {
        let p = root.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, "").unwrap();
    }

    fn batch(paths: &[&str]) -> Batch {
        let mut b = Batch::default();
        for p in paths {
            b.push(Path::new(p), false);
        }
        b
    }

    // ---- the arena ----

    #[test]
    fn a_batch_keeps_paths_flags_and_survives_appending() {
        let mut a = Batch::default();
        assert!(a.is_empty());
        let added = a.push(Path::new("src/app.rs"), false);
        a.push(Path::new("한글 폴더"), true);
        assert_eq!(added, "src/app.rs".len());
        assert_eq!(
            (a.len(), a.path(0), a.path(1)),
            (2, "src/app.rs", "한글 폴더")
        );
        assert!(!a.is_dir(0) && a.is_dir(1));
        let mut b = Batch::default();
        b.push(Path::new("x y/z"), false);
        a.append(b);
        assert_eq!(
            (a.len(), a.path(2), a.path(1), a.path(0)),
            (3, "x y/z", "한글 폴더", "src/app.rs")
        );
        let want: PathBuf = ["x y", "z"].iter().collect();
        assert_eq!(a.real(2), want);
    }

    #[cfg(unix)]
    #[test]
    fn a_name_that_is_not_unicode_keeps_its_real_path_beside_the_text() {
        use std::os::unix::ffi::OsStrExt;
        let odd = Path::new(std::ffi::OsStr::from_bytes(b"d/bad\xff.txt"));
        let mut a = Batch::default();
        a.push(Path::new("ok.txt"), false);
        a.push(odd, false);
        let mut b = Batch::default();
        b.push(odd, true);
        a.append(b);
        assert_eq!(a.path(1), "d/bad\u{FFFD}.txt", "lossy for scoring");
        assert_eq!(a.real(1), odd, "the real name for opening");
        assert_eq!(a.real(2), odd, "after an append the index moved with it");
        assert_eq!(a.real(0), Path::new("ok.txt"));
        // a backslash is a name character on Unix
        let mut c = Batch::default();
        c.push(Path::new("a\\b/c"), false);
        assert_eq!(c.path(0), "a\\b/c");
        assert_eq!(c.real(0), Path::new("a\\b/c"));
    }

    // ---- ranking ----

    #[test]
    fn a_match_in_the_file_name_ranks_above_one_in_a_folder() {
        let t = tempfile::tempdir().unwrap();
        touch(t.path(), "application/x/y.txt");
        touch(t.path(), "src/app.rs");
        touch(t.path(), "src/main.rs");
        let s = ask(t.path(), "app", false, false, cfg());
        assert_eq!(texts(&s)[0], "src/app.rs", "{:?}", texts(&s));
        assert!(texts(&s).contains(&"application/x/y.txt"));
        assert!(!texts(&s).contains(&"src/main.rs"));
    }

    #[test]
    fn ties_go_to_the_shorter_path_then_to_the_path() {
        let t = tempfile::tempdir().unwrap();
        for p in ["b/zz.rs", "a/zz.rs", "zz.rs", "aa/zz.rs"] {
            touch(t.path(), p);
        }
        let s = ask(t.path(), "zz.rs$", false, false, cfg());
        let got = texts(&s);
        assert_eq!(got[0], "zz.rs", "{got:?}");
        assert_eq!(&got[1..3], ["a/zz.rs", "b/zz.rs"], "{got:?}");
        assert_eq!(got[3], "aa/zz.rs", "{got:?}");
    }

    #[test]
    fn folders_are_candidates_and_say_so() {
        let t = tempfile::tempdir().unwrap();
        touch(t.path(), "docs/readme.md");
        let s = ask(t.path(), "docs$", false, false, cfg());
        assert_eq!(texts(&s), ["docs"]);
        assert!(s.hits[0].is_dir);
        assert_eq!((s.matched, s.total), (1, 2), "docs and docs/readme.md");
    }

    #[test]
    fn only_the_best_few_are_kept_but_every_match_is_counted() {
        let t = tempfile::tempdir().unwrap();
        for i in 0..40 {
            touch(t.path(), &format!("f{i:02}.txt"));
        }
        touch(t.path(), "other.md");
        let mut c = cfg();
        c.top = 5;
        let s = ask(t.path(), "txt", false, false, c);
        assert_eq!(s.hits.len(), 5);
        assert_eq!((s.matched, s.total), (40, 41));
        assert!(s.hits.windows(2).all(|w| w[0].score >= w[1].score));
    }

    #[test]
    fn a_blank_query_costs_nothing_and_shows_nothing() {
        let t = tempfile::tempdir().unwrap();
        touch(t.path(), "a/b.txt");
        for q in ["", "  ", "!b", "^"] {
            let s = ask(t.path(), q, false, false, cfg());
            assert!(s.hits.is_empty(), "{q:?}");
            assert_eq!((s.matched, s.total), (0, 2), "{q:?}");
        }
    }

    #[test]
    fn nucleo_syntax_works_on_the_whole_relative_path() {
        let t = tempfile::tempdir().unwrap();
        for p in ["src/app.rs", "src/test/app.rs", "docs/app.md"] {
            touch(t.path(), p);
        }
        let got = |q: &str| {
            let mut v: Vec<String> = ask(t.path(), q, false, false, cfg())
                .hits
                .iter()
                .map(|h| h.text.clone())
                .collect();
            v.sort();
            v
        };
        assert_eq!(got("src app !test"), ["src/app.rs"]);
        assert_eq!(got("^docs"), ["docs", "docs/app.md"]);
        assert_eq!(got("rs$"), ["src/app.rs", "src/test/app.rs"]);
        assert_eq!(got("'t/a"), ["src/test/app.rs"]);
    }

    #[test]
    fn korean_matches_whatever_the_composition_of_name_and_query() {
        use unicode_normalization::UnicodeNormalization;
        let t = tempfile::tempdir().unwrap();
        let name: String = "월간 보고서.txt".nfd().collect();
        touch(t.path(), &format!("자료/{name}"));
        touch(t.path(), "자료/other.txt");
        for q in ["보고서", "월보"] {
            for q in [q.nfc().collect::<String>(), q.nfd().collect::<String>()] {
                let s = ask(t.path(), &q, false, false, cfg());
                assert_eq!(s.hits.len(), 1, "{q:?}: {:?}", texts(&s));
                // the real name opens, whatever the text
                let path = t.path().join(&s.hits[0].rel);
                assert!(path.exists(), "{path:?}");
            }
        }
    }

    // ---- the walk ----

    #[test]
    fn hidden_files_follow_the_flag() {
        let t = tempfile::tempdir().unwrap();
        touch(t.path(), ".secret/key.txt");
        touch(t.path(), ".rc");
        touch(t.path(), "vis.txt");
        let s = ask(t.path(), "t", false, false, cfg());
        assert_eq!(texts(&s), ["vis.txt"]);
        let s = ask(t.path(), "t", true, false, cfg());
        assert_eq!(s.total, 4, "{:?}", texts(&s));
    }

    #[test]
    fn git_ignore_follows_the_flag_and_never_enters_the_repository_dir() {
        let t = tempfile::tempdir().unwrap();
        fs::create_dir(t.path().join(".git")).unwrap();
        touch(t.path(), ".git/objects/ab/cd");
        fs::write(t.path().join(".gitignore"), "target/\n").unwrap();
        touch(t.path(), "target/debug/app.exe");
        touch(t.path(), "src/app.rs");
        let s = ask(t.path(), "app", true, true, cfg());
        assert_eq!(texts(&s), ["src/app.rs"]);
        // `.git` itself is a candidate, what is in it is not
        assert_eq!(s.total, 4, ".git, .gitignore, src, src/app.rs");
        let s = ask(t.path(), "app", true, false, cfg());
        assert_eq!(s.matched, 2, "{:?}", texts(&s));
        assert!(s.total > 6, "everything, .git too: {}", s.total);
    }

    #[test]
    fn git_ignore_reads_the_files_of_the_repository_above_the_start_folder() {
        let t = tempfile::tempdir().unwrap();
        fs::create_dir(t.path().join(".git")).unwrap();
        fs::write(t.path().join(".gitignore"), "*.o\n").unwrap();
        touch(t.path(), "sub/a.o");
        touch(t.path(), "sub/a.c");
        let s = ask(&t.path().join("sub"), "a", false, true, cfg());
        assert_eq!(texts(&s), ["a.c"]);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_to_a_folder_is_listed_not_entered() {
        let t = tempfile::tempdir().unwrap();
        touch(t.path(), "real/inner.txt");
        std::os::unix::fs::symlink(t.path().join("real"), t.path().join("alias")).unwrap();
        let s = ask(t.path(), "inner", false, false, cfg());
        assert_eq!(texts(&s), ["real/inner.txt"]);
        let s = ask(t.path(), "alias", false, false, cfg());
        assert_eq!(texts(&s), ["alias"], "the link itself, once");
    }

    #[test]
    fn names_with_spaces_quotes_and_control_characters_open_as_they_are() {
        let t = tempfile::tempdir().unwrap();
        touch(t.path(), "it's a (q) file.txt");
        if cfg!(unix) {
            touch(t.path(), "say \"hi\" 'there'.txt");
        }
        touch(t.path(), "내 폴더/한글 파일.md");
        if cfg!(unix) {
            touch(t.path(), "tab\there/line\nbreak.txt");
        }
        for (q, n) in [("(q)", 1), ("file.txt", 1), ("파일", 1), ("md", 1)] {
            let s = ask(t.path(), q, false, false, cfg());
            if n > 0 {
                assert_eq!(s.hits.len(), n, "{q}: {:?}", texts(&s));
            }
            for h in &s.hits {
                assert!(t.path().join(&h.rel).exists(), "{:?}", h.rel);
            }
        }
        if cfg!(unix) {
            let s = ask(t.path(), "'there", false, false, cfg());
            assert_eq!(s.hits.len(), 1, "{:?}", texts(&s));
            assert!(t.path().join(&s.hits[0].rel).exists());
            let s = ask(t.path(), "linebreak", false, false, cfg());
            assert_eq!(s.hits.len(), 1);
            assert_eq!(
                s.hits[0].text, "tab\there/line\nbreak.txt",
                "the text is raw"
            );
            assert!(t.path().join(&s.hits[0].rel).exists());
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_name_that_is_not_unicode_still_opens_the_right_file() {
        use std::os::unix::ffi::OsStrExt;
        let t = tempfile::tempdir().unwrap();
        let odd = std::ffi::OsStr::from_bytes(b"dir/bad\xfe\xffname.txt");
        fs::create_dir(t.path().join("dir")).unwrap();
        if fs::write(t.path().join(odd), "x").is_err() {
            eprintln!("this file system refuses names that are not Unicode");
            return;
        }
        touch(t.path(), "dir/badname.txt");
        let s = ask(t.path(), "badname", false, false, cfg());
        assert_eq!(s.hits.len(), 2, "{:?}", texts(&s));
        let odd_hit = s.hits.iter().find(|h| h.text.contains('\u{FFFD}')).unwrap();
        assert_eq!(
            odd_hit.rel.as_os_str().as_bytes(),
            b"dir/bad\xfe\xffname.txt"
        );
        assert_eq!(fs::read(t.path().join(&odd_hit.rel)).unwrap(), b"x");
    }

    #[test]
    fn the_cap_is_exact_and_the_walk_says_it_was_hit() {
        let t = tempfile::tempdir().unwrap();
        for i in 0..30 {
            touch(t.path(), &format!("d{}/f{i:02}", i % 3));
        }
        let mut c = cfg();
        c.cap = 10;
        let s = ask(t.path(), "f", false, false, c);
        assert_eq!(s.total, 10);
        assert_eq!(
            s.walk,
            Walk::Done {
                capped: true,
                skipped: 0,
                unread: Unread::No,
            }
        );
        // as many as the cap and no more: not capped
        let mut c = cfg();
        c.cap = 33; // 30 files + 3 folders
        let s = ask(t.path(), "f", false, false, c);
        assert_eq!(s.total, 33);
        assert_eq!(
            s.walk,
            Walk::Done {
                capped: false,
                skipped: 0,
                unread: Unread::No,
            }
        );
        // the text has a cap too
        let mut c = cfg();
        c.max_bytes = 40;
        let s = ask(t.path(), "f", false, false, c);
        assert!(
            s.total < 33 && matches!(s.walk, Walk::Done { capped: true, .. }),
            "{}",
            s.total
        );
    }

    #[test]
    fn a_walker_that_dies_is_reported_not_waited_for() {
        let t = tempfile::tempdir().unwrap();
        touch(t.path(), "a");
        let mut c = cfg();
        c.env.device = Arc::new(|_| panic!("the mount broke"));
        let h = Handle::start(c).unwrap();
        let (slots, live) = slots();
        h.walk(t.path().to_path_buf(), false, false, slots.take().unwrap())
            .unwrap();
        let s = wait_for(&h, None, |s| s.walk == Walk::Failed);
        assert_eq!(s.walk, Walk::Failed);
        let start = Instant::now();
        while live.load(Ordering::SeqCst) != 0 {
            assert!(
                start.elapsed() < Duration::from_secs(30),
                "the slot was kept"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    // ---- queries and streaming ----

    #[test]
    fn paths_that_arrive_while_a_query_stands_are_scored_as_they_come() {
        let h = Handle::start(cfg()).unwrap();
        let rev = h.query("rs");
        h.feed(batch(&["a.rs", "b.txt"]));
        let s = wait_for(&h, None, |s| s.rev == rev && s.total == 2);
        assert_eq!(texts(&s), ["a.rs"]);
        h.feed(batch(&["src/c.rs", "d.md"]));
        let s = wait_for(&h, None, |s| s.total == 4);
        assert_eq!((s.matched, texts(&s)), (2, vec!["a.rs", "src/c.rs"]));
    }

    #[test]
    fn a_new_query_drops_the_old_pass_and_only_the_newest_is_answered() {
        let h = Handle::start(cfg()).unwrap();
        let names: Vec<String> = (0..60_000)
            .map(|i| format!("dir{}/file{i}.txt", i % 50))
            .collect();
        for chunk in names.chunks(2000) {
            let mut b = Batch::default();
            for n in chunk {
                b.push(Path::new(n), false);
            }
            h.feed(b);
        }
        let mut last = 0;
        for q in ["f", "fi", "fil", "file", "'file9", "'file99"] {
            last = h.query(q);
        }
        let s = wait_for(&h, None, |s| s.rev == last && s.total == 60_000);
        assert!(
            s.hits.iter().all(|h| h.text.contains("file99")),
            "{:?}",
            texts(&s)
        );
        assert_eq!(
            s.matched,
            names.iter().filter(|n| n.contains("file99")).count()
        );
        // nothing older is answered afterwards
        std::thread::sleep(Duration::from_millis(100));
        if let Some(late) = h.take() {
            assert_eq!(late.rev, last);
        }
    }

    #[test]
    fn a_big_corpus_is_scored_in_parallel_with_the_same_answer() {
        let names: Vec<String> = (0..40_000)
            .map(|i| format!("p{}/q{}/name{i:05}.rs", i % 7, i % 13))
            .collect();
        let run = |scorers: usize, chunk: usize| {
            let mut c = cfg();
            c.scorers = scorers;
            c.top = 20;
            let h = Handle::start(c).unwrap();
            for chunk in names.chunks(chunk) {
                let mut b = Batch::default();
                for n in chunk {
                    b.push(Path::new(n), false);
                }
                h.feed(b);
            }
            let rev = h.query("name1234 rs");
            wait_for(&h, None, |s| s.rev == rev && s.total == names.len())
        };
        // however the paths arrive and are split among threads
        let (one, four) = (run(1, 1500), run(4, 977));
        assert_eq!(one.matched, four.matched);
        assert_eq!(texts(&one), texts(&four));
        assert!(one.matched > 0);
    }

    // ---- what the review found had no test that could fail ----

    /// A device look-up that holds the walker at the folders named `held`
    /// until the test lets go; says each time it is held.
    fn gate(
        held: &'static str,
    ) -> (
        crate::pwalk::DeviceFn,
        std::sync::mpsc::Sender<()>,
        Receiver<()>,
    ) {
        use std::sync::mpsc::channel;
        let (release, hold) = channel::<()>();
        let (stuck_tx, stuck) = channel::<()>();
        let (hold, stuck_tx) = (Mutex::new(hold), Mutex::new(stuck_tx));
        let device: crate::pwalk::DeviceFn = Arc::new(move |p: &Path| {
            if p.ends_with(held) {
                let _ = stuck_tx.lock().unwrap().send(());
                let _ = hold.lock().unwrap().recv();
            }
            Some(1)
        });
        (device, release, stuck)
    }

    #[test]
    fn dropping_the_popup_cancels_a_walk_that_would_otherwise_go_on() {
        let t = tempfile::tempdir().unwrap();
        for i in 0..20 {
            touch(t.path(), &format!("hold/d{i}/f"));
        }
        let (device, release, stuck) = gate("hold");
        // folders the walk looks at after the hold: counted as it goes
        let looked = Arc::new(AtomicUsize::new(0));
        let mut c = cfg();
        c.env.device = device;
        c.env.threads = 1;
        let seen = Arc::clone(&looked);
        c.env.alias = Arc::new(move |_| {
            seen.fetch_add(1, Ordering::SeqCst);
            false
        });
        let h = Handle::start(c).unwrap();
        let (slots, live) = slots();
        h.walk(t.path().to_path_buf(), false, false, slots.take().unwrap())
            .unwrap();
        stuck
            .recv_timeout(Duration::from_secs(30))
            .expect("held at `hold`");
        let before = looked.load(Ordering::SeqCst);
        drop(h);
        drop(release); // the mount answers
        let start = Instant::now();
        while live.load(Ordering::SeqCst) != 0 {
            assert!(
                start.elapsed() < Duration::from_secs(30),
                "the walk went on"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(
            looked.load(Ordering::SeqCst),
            before,
            "no folder looked at after the drop"
        );
    }

    #[test]
    fn a_pass_for_an_old_query_is_dropped_when_a_newer_one_exists() {
        let (tx, rx) = mpsc::channel();
        let shared = Arc::new(Shared::default());
        let mailbox = Arc::new(Mutex::new(None));
        let mut e = Engine::new(rx, Arc::clone(&shared), Arc::clone(&mailbox), &cfg());
        let _ = tx; // nothing arrives on its own: the test drives the engine
        assert!(e.handle(Msg::Entries(batch(&["a.rs", "b.rs", "c.txt"]))));
        // query 1 is asked, then query 2 before the engine got to work
        shared.rev.store(1, Ordering::SeqCst);
        assert!(e.handle(Msg::Query(1, Query::parse("rs"))));
        shared.rev.store(2, Ordering::SeqCst);
        e.advance();
        assert!(
            locked(&mailbox).is_none(),
            "nothing is said for the old query"
        );
        assert!(e.reset, "and the next pass starts over");
        assert!(e.handle(Msg::Query(2, Query::parse("txt"))));
        e.advance();
        let snap = locked(&mailbox).take().expect("the newest is answered");
        assert_eq!((snap.rev, snap.matched), (2, 1));
        assert_eq!(texts(&snap), ["c.txt"]);
    }

    #[test]
    fn what_was_found_before_a_blocking_read_is_shown_while_the_read_hangs() {
        let t = tempfile::tempdir().unwrap();
        touch(t.path(), "first/x.txt");
        touch(t.path(), "first/y.txt");
        // one thread: `first` is read through before `sub` is looked at
        touch(t.path(), "first/sub/deep/z.txt");
        let (device, release, stuck) = gate("deep");
        let mut c = cfg();
        c.env.device = device;
        c.env.threads = 1;
        let h = Handle::start(c).unwrap();
        let (slots, _) = slots();
        h.walk(t.path().to_path_buf(), false, false, slots.take().unwrap())
            .unwrap();
        stuck
            .recv_timeout(Duration::from_secs(30))
            .expect("held at `deep`");
        let rev = h.query("txt");
        let snap = wait_for(&h, None, |s| s.rev == rev && s.matched >= 2);
        assert_eq!(snap.walk, Walk::Reading, "still stuck");
        let mut got = texts(&snap);
        got.sort();
        assert_eq!(got, ["first/x.txt", "first/y.txt"]);
        drop(release);
    }

    // ---- ending ----

    #[test]
    fn dropping_the_popup_ends_the_engine_even_when_the_walker_hangs() {
        use std::sync::mpsc::channel;
        let t = tempfile::tempdir().unwrap();
        touch(t.path(), "a");
        // the walker blocks in the device look-up, like a dead mount
        let (release, hold) = channel::<()>();
        let hold = Mutex::new(hold);
        let (entered_tx, entered) = channel::<()>();
        let entered_tx = Mutex::new(entered_tx);
        let mut c = cfg();
        c.env.device = Arc::new(move |_| {
            let _ = entered_tx.lock().unwrap().send(());
            let _ = hold.lock().unwrap().recv();
            None
        });
        let h = Handle::start(c).unwrap();
        let ended = h.engine_ended();
        let (slots, live) = slots();
        h.walk(t.path().to_path_buf(), false, false, slots.take().unwrap())
            .unwrap();
        entered
            .recv_timeout(Duration::from_secs(30))
            .expect("the walker is stuck");
        drop(h);
        let start = Instant::now();
        while !ended() {
            assert!(
                start.elapsed() < Duration::from_secs(30),
                "the engine thread leaked"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(
            live.load(Ordering::SeqCst),
            1,
            "the stuck walker keeps its slot"
        );
        drop(release); // the mount answers: the walker ends and lets go
        let start = Instant::now();
        while live.load(Ordering::SeqCst) != 0 {
            assert!(
                start.elapsed() < Duration::from_secs(30),
                "the slot stayed taken"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn a_gitignore_that_is_not_downloaded_is_not_read() {
        let t = tempfile::tempdir().unwrap();
        fs::create_dir(t.path().join(".git")).unwrap();
        fs::write(t.path().join(".gitignore"), "*.log\n").unwrap();
        touch(t.path(), "a.log");
        let mut c = cfg();
        c.env.away = Arc::new(|p| p.ends_with(".gitignore"));
        let s = ask(t.path(), "log", false, true, c);
        assert_eq!(texts(&s), ["a.log"]);
        assert!(
            matches!(
                s.walk,
                Walk::Done {
                    unread: Unread::All,
                    ..
                }
            ),
            "{:?}",
            s.walk
        );
        // the control: here the rules hide it
        assert!(texts(&ask(t.path(), "log", false, true, cfg())).is_empty());
    }
}
