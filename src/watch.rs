//! Automatic panel refresh: watch the local folders the panels show and
//! reload a panel shortly after something outside hdir changed it.
//!
//! The pieces, from the pure to the OS-bound:
//! - [`Debounce`]: a clock-injected state machine that turns bursts of
//!   events into a few reloads.
//! - [`relevant`] / [`is_content_change`]: which notify events count.
//! - [`WatchState`]: what the App talks to; it decides what to watch,
//!   shares one OS watch between panels showing the same folder, and feeds
//!   [`Debounce`].
//! - [`PanelWatcher`]: the seam to the OS. [`NotifyWatcher`] is the real one
//!   (one short-lived thread per watched folder, so a hung mount only stalls
//!   its own folder); `fake::FakeWatcher` is the test double.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

/// Number of panels (debounce keys are panel indexes).
pub const PANELS: usize = 2;
/// Quiet time after the last event before a reload.
pub const QUIET: Duration = Duration::from_millis(200);
/// Longest a steady stream of events may postpone a reload.
pub const MAX_WAIT: Duration = Duration::from_secs(1);
/// Shortest time between two reloads of one panel.
pub const MIN_GAP: Duration = Duration::from_millis(500);
/// Shortest time between reloads while a copy/move/delete job runs.
pub const BUSY_GAP: Duration = Duration::from_millis(1500);
/// Watch threads alive at once (stuck ones included); more are refused.
pub const MAX_THREADS: usize = 6;

/// Identifies one OS watch (not a path: a folder can be watched again later).
pub type WatchId = u64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailKind {
    /// The OS limit on watches was reached (inotify `ENOSPC`, kqueue fds).
    Limit,
    /// Anything else: unsupported file system, vanished folder, no thread.
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WatchMsg {
    /// Something in the watched folder changed.
    Changed(WatchId),
    /// The watch could not be set up or broke; that folder is given up.
    Failed {
        id: WatchId,
        kind: FailKind,
        detail: String,
    },
}

/// The OS-facing side. `watch` and `unwatch` must not block the caller;
/// results come back through `try_recv`.
pub trait PanelWatcher: Send {
    fn watch(&mut self, id: WatchId, path: &Path);
    fn unwatch(&mut self, id: WatchId);
    fn try_recv(&mut self) -> Option<WatchMsg>;
}

/// Creates the watcher on first use.
pub type WatchFactory = fn() -> Result<Box<dyn PanelWatcher>, String>;
pub type Clock = Arc<dyn Fn() -> Instant + Send + Sync>;

// ---------------------------------------------------------------- debounce

#[derive(Debug, Default, Clone, Copy)]
struct Slot {
    /// (first event, last event) of the burst waiting to fire.
    pending: Option<(Instant, Instant)>,
    fired: Option<Instant>,
}

/// Turns events into "reload now" decisions. Time is passed in.
#[derive(Debug, Clone)]
pub struct Debounce {
    quiet: Duration,
    max_wait: Duration,
    min_gap: Duration,
    slots: HashMap<usize, Slot>,
}

impl Default for Debounce {
    fn default() -> Self {
        Self::new(QUIET, MAX_WAIT, MIN_GAP)
    }
}

impl Debounce {
    pub fn new(quiet: Duration, max_wait: Duration, min_gap: Duration) -> Self {
        Self {
            quiet,
            max_wait,
            min_gap,
            slots: HashMap::new(),
        }
    }

    /// Start accepting events for `key`.
    pub fn track(&mut self, key: usize) {
        self.slots.entry(key).or_default();
    }

    /// Stop accepting events for `key` and drop what it had pending.
    pub fn forget(&mut self, key: usize) {
        self.slots.remove(&key);
    }

    /// An event for `key` (ignored when the key is not tracked).
    pub fn event(&mut self, key: usize, now: Instant) {
        if let Some(slot) = self.slots.get_mut(&key) {
            let first = slot.pending.map_or(now, |(first, _)| first);
            slot.pending = Some((first, now));
        }
    }

    /// Keys that should reload now, with the regular minimum gap.
    pub fn due(&self, now: Instant) -> Vec<usize> {
        self.due_with_gap(now, self.min_gap)
    }

    /// Like [`Debounce::due`] with another minimum gap between two reloads.
    pub fn due_with_gap(&self, now: Instant, gap: Duration) -> Vec<usize> {
        let mut keys: Vec<usize> = self
            .slots
            .iter()
            .filter_map(|(&key, slot)| {
                let (first, last) = slot.pending?;
                let mut at = (last + self.quiet).min(first + self.max_wait);
                if let Some(fired) = slot.fired {
                    at = at.max(fired + gap);
                }
                (now >= at).then_some(key)
            })
            .collect();
        keys.sort_unstable();
        keys
    }

    /// `key` was reloaded at `now`: its pending events are served.
    pub fn fire(&mut self, key: usize, now: Instant) {
        if let Some(slot) = self.slots.get_mut(&key) {
            slot.pending = None;
            slot.fired = Some(now);
        }
    }

    pub fn is_pending(&self, key: usize) -> bool {
        self.slots.get(&key).is_some_and(|s| s.pending.is_some())
    }
}

// ------------------------------------------------------------ event filter

/// Whether a notify event kind means the folder's contents changed. Reads
/// (access) and access-time updates do not: hdir's own previews and
/// listings would otherwise cause reloads, which cause reads...
pub fn is_content_change(kind: &notify::EventKind) -> bool {
    use notify::EventKind;
    use notify::event::{MetadataKind, ModifyKind};
    !matches!(
        kind,
        EventKind::Access(_) | EventKind::Modify(ModifyKind::Metadata(MetadataKind::AccessTime))
    )
}

/// Whether an event with these paths belongs to a non-recursive watch of
/// `given` (the path as registered; `canon` its canonical form, if known).
/// Backends that report the whole subtree (FSEvents) also deliver events of
/// grandchildren; only the folder itself and its direct entries count.
/// Without paths, or without a canonical form to compare to, it passes.
pub fn in_folder(given: &Path, canon: Option<&Path>, paths: &[PathBuf]) -> bool {
    let Some(canon) = canon else {
        return true;
    };
    if paths.is_empty() {
        return true;
    }
    let inside = |p: &Path, root: &Path| p == root || p.parent() == Some(root);
    paths.iter().any(|p| inside(p, given) || inside(p, canon))
}

/// Both checks on one event.
pub fn relevant(event: &notify::Event, given: &Path, canon: Option<&Path>) -> bool {
    is_content_change(&event.kind) && in_folder(given, canon, &event.paths)
}

/// Whether the event says the watched folder itself was removed or renamed
/// (the OS ends the watch then, on inotify and Windows).
pub fn ends_watch(event: &notify::Event, given: &Path, canon: Option<&Path>) -> bool {
    use notify::EventKind;
    use notify::event::ModifyKind;
    matches!(
        event.kind,
        EventKind::Remove(_) | EventKind::Modify(ModifyKind::Name(_))
    ) && event
        .paths
        .iter()
        .any(|p| p == given || Some(p.as_path()) == canon)
}

/// Map a notify error to what the status line says.
pub fn classify(err: &notify::Error) -> FailKind {
    match &err.kind {
        notify::ErrorKind::MaxFilesWatch => FailKind::Limit,
        // ENOSPC: inotify watch limit; EMFILE: no inotify instance / fd left
        #[cfg(unix)]
        notify::ErrorKind::Io(e)
            if matches!(e.raw_os_error(), Some(libc::ENOSPC | libc::EMFILE)) =>
        {
            FailKind::Limit
        }
        _ => FailKind::Other,
    }
}

/// Status line text for a failed watch.
pub fn failure_message(kind: FailKind, detail: &str) -> String {
    match kind {
        FailKind::Limit => crate::tr!(
            "자동 새로고침 불가: 감시 한도 초과 (Linux: fs.inotify.max_user_watches)",
            "Auto-refresh unavailable: watch limit reached (Linux: fs.inotify.max_user_watches)"
        ),
        FailKind::Other => crate::tr!(
            "자동 새로고침 불가: {detail}",
            "Auto-refresh unavailable: {detail}"
        ),
    }
}

// ------------------------------------------------------------- watch state

struct Reg {
    id: WatchId,
    path: PathBuf,
    panels: Vec<usize>,
}

/// What the App holds: decides the OS watches, collects events.
pub struct WatchState {
    factory: Option<WatchFactory>,
    watcher: Option<Box<dyn PanelWatcher>>,
    regs: Vec<Reg>,
    next_id: WatchId,
    pub debounce: Debounce,
    warned: Vec<FailKind>,
    create_failed: bool,
    now: Clock,
}

impl WatchState {
    /// No watching at all (what `App::new` starts with, so tests never touch
    /// the OS); [`WatchState::real`] turns the real one on.
    pub fn off() -> Self {
        Self::build(None, None, Arc::new(Instant::now))
    }

    /// The OS watcher, created when the first folder needs it.
    pub fn real() -> Self {
        Self::build(Some(NotifyWatcher::boxed), None, Arc::new(Instant::now))
    }

    /// A given watcher and clock (tests).
    pub fn with_watcher(watcher: Box<dyn PanelWatcher>, now: Clock) -> Self {
        Self::build(None, Some(watcher), now)
    }

    fn build(
        factory: Option<WatchFactory>,
        watcher: Option<Box<dyn PanelWatcher>>,
        now: Clock,
    ) -> Self {
        Self {
            factory,
            watcher,
            regs: Vec::new(),
            next_id: 0,
            debounce: Debounce::default(),
            warned: Vec::new(),
            create_failed: false,
            now,
        }
    }

    /// Bring the OS watches in line with `wanted` (per panel: the local
    /// folder to watch, if any). Returns status messages for failures that
    /// were not reported before.
    pub fn sync(&mut self, enabled: bool, wanted: &[Option<PathBuf>; PANELS]) -> Vec<String> {
        let mut msgs = Vec::new();
        if !enabled {
            if let Some(w) = self.watcher.as_mut() {
                for reg in &self.regs {
                    w.unwatch(reg.id);
                }
            }
            self.regs.clear();
            self.create_failed = false;
            for k in 0..PANELS {
                self.debounce.forget(k);
            }
            return msgs;
        }
        // panels that left their folder
        for reg in &mut self.regs {
            let before = reg.panels.clone();
            reg.panels
                .retain(|&k| wanted[k].as_deref() == Some(reg.path.as_path()));
            for k in before.iter().filter(|k| !reg.panels.contains(k)) {
                self.debounce.forget(*k);
            }
        }
        let (keep, gone): (Vec<Reg>, Vec<Reg>) = std::mem::take(&mut self.regs)
            .into_iter()
            .partition(|r| !r.panels.is_empty());
        self.regs = keep;
        if let Some(w) = self.watcher.as_mut() {
            for reg in gone {
                w.unwatch(reg.id);
            }
        }
        // panels that arrived in one
        for (k, path) in wanted.iter().enumerate() {
            let Some(path) = path else {
                self.debounce.forget(k);
                continue;
            };
            if self.regs.iter().any(|r| r.panels.contains(&k)) {
                continue;
            }
            if let Some(reg) = self.regs.iter_mut().find(|r| &r.path == path) {
                reg.panels.push(k);
                self.debounce.track(k);
                continue;
            }
            if self.watcher.is_none() && !self.create_failed {
                match self.factory.map(|f| f()) {
                    Some(Ok(w)) => self.watcher = Some(w),
                    Some(Err(e)) => {
                        self.create_failed = true;
                        msgs.extend(self.warn(FailKind::Other, &e));
                    }
                    None => {}
                }
            }
            let Some(w) = self.watcher.as_mut() else {
                continue;
            };
            self.next_id += 1;
            let id = self.next_id;
            w.watch(id, path);
            self.regs.push(Reg {
                id,
                path: path.clone(),
                panels: vec![k],
            });
            self.debounce.track(k);
        }
        msgs
    }

    /// Move watcher messages into the debounce state; returns new failure
    /// messages.
    pub fn pump(&mut self) -> Vec<String> {
        let mut msgs = Vec::new();
        let now = (self.now)();
        while let Some(msg) = self.watcher.as_mut().and_then(|w| w.try_recv()) {
            match msg {
                WatchMsg::Changed(id) => {
                    if let Some(reg) = self.regs.iter().find(|r| r.id == id) {
                        for &k in &reg.panels {
                            self.debounce.event(k, now);
                        }
                    }
                }
                WatchMsg::Failed { id, kind, detail } => {
                    if self.regs.iter().any(|r| r.id == id) {
                        msgs.extend(self.warn(kind, &detail));
                    }
                }
            }
        }
        msgs
    }

    /// Panels to reload now. `ready[k]` false keeps panel k's events pending
    /// (it is loading, or an overlay is open). `gap` overrides the minimum
    /// time between reloads.
    pub fn take_due(&mut self, ready: [bool; PANELS], gap: Option<Duration>) -> Vec<usize> {
        let now = (self.now)();
        let due = match gap {
            Some(gap) => self.debounce.due_with_gap(now, gap),
            None => self.debounce.due(now),
        };
        let due: Vec<usize> = due.into_iter().filter(|&k| ready[k]).collect();
        for &k in &due {
            self.debounce.fire(k, now);
        }
        due
    }

    /// The status text for a failure of `kind`, the first time only.
    fn warn(&mut self, kind: FailKind, detail: &str) -> Option<String> {
        if self.warned.contains(&kind) {
            return None;
        }
        self.warned.push(kind);
        Some(failure_message(kind, detail))
    }

    /// The OS watches in place, as (id, path, panels) (tests, diagnostics).
    pub fn registered(&self) -> Vec<(WatchId, PathBuf, Vec<usize>)> {
        self.regs
            .iter()
            .map(|r| (r.id, r.path.clone(), r.panels.clone()))
            .collect()
    }
}

// ----------------------------------------------------------- real watcher

/// The OS watcher: each watched folder gets its own thread holding a notify
/// watcher, so a `watch` call stuck on a dead network mount blocks nothing
/// else. Threads are detached; dropping the stop sender ends one.
pub struct NotifyWatcher {
    tx: Sender<WatchMsg>,
    rx: Receiver<WatchMsg>,
    stops: HashMap<WatchId, Sender<()>>,
    /// Watches that found no free thread slot; started by `try_recv` when
    /// one frees up.
    waiting: Vec<(WatchId, PathBuf)>,
    live: Arc<AtomicUsize>,
}

impl NotifyWatcher {
    pub fn new() -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            tx,
            rx,
            stops: HashMap::new(),
            waiting: Vec::new(),
            live: Arc::new(AtomicUsize::new(0)),
        }
    }

    pub fn boxed() -> Result<Box<dyn PanelWatcher>, String> {
        Ok(Box::new(Self::new()))
    }
}

impl NotifyWatcher {
    /// Start the waiting watches while thread slots are free.
    fn start_waiting(&mut self) {
        while self.live.load(Ordering::SeqCst) < MAX_THREADS && !self.waiting.is_empty() {
            let (id, path) = self.waiting.remove(0);
            self.spawn_watch(id, path);
        }
    }

    fn spawn_watch(&mut self, id: WatchId, path: PathBuf) {
        let (stop_tx, stop_rx) = mpsc::channel::<()>();
        self.live.fetch_add(1, Ordering::SeqCst);
        let guard = LiveGuard(Arc::clone(&self.live));
        let tx = self.tx.clone();
        let spawned = std::thread::Builder::new()
            .name("hdir-watch".into())
            .spawn(move || {
                let _guard = guard;
                run_watch(id, &path, &tx, &stop_rx);
            });
        match spawned {
            // detached on purpose: a thread stuck in the OS must not hold
            // up the app or the other panel
            Ok(_) => {
                self.stops.insert(id, stop_tx);
            }
            Err(e) => {
                let _ = self.tx.send(WatchMsg::Failed {
                    id,
                    kind: FailKind::Other,
                    detail: e.to_string(),
                });
            }
        }
    }
}

impl Default for NotifyWatcher {
    fn default() -> Self {
        Self::new()
    }
}

impl PanelWatcher for NotifyWatcher {
    fn watch(&mut self, id: WatchId, path: &Path) {
        if self.stops.contains_key(&id) || self.waiting.iter().any(|(i, _)| *i == id) {
            return;
        }
        self.waiting.push((id, path.to_path_buf()));
        self.start_waiting();
    }

    fn unwatch(&mut self, id: WatchId) {
        // dropping the sender ends the thread
        self.stops.remove(&id);
        self.waiting.retain(|(i, _)| *i != id);
    }

    fn try_recv(&mut self) -> Option<WatchMsg> {
        self.start_waiting();
        self.rx.try_recv().ok()
    }
}

struct LiveGuard(Arc<AtomicUsize>);

impl Drop for LiveGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// How often a thread whose folder vanished looks for it again.
const RETRY: Duration = Duration::from_secs(2);

fn start_watcher(
    id: WatchId,
    target: &Path,
    given: &Path,
    canon: Option<&Path>,
    tx: &Sender<WatchMsg>,
    ended: &Arc<std::sync::atomic::AtomicBool>,
) -> notify::Result<notify::RecommendedWatcher> {
    use notify::Watcher;
    let (given, canon) = (given.to_path_buf(), canon.map(Path::to_path_buf));
    let (handler_tx, ended) = (tx.clone(), Arc::clone(ended));
    let handler = move |res: notify::Result<notify::Event>| {
        let msg = match res {
            Ok(ev) if relevant(&ev, &given, canon.as_deref()) => {
                if ends_watch(&ev, &given, canon.as_deref()) {
                    ended.store(true, Ordering::SeqCst);
                }
                WatchMsg::Changed(id)
            }
            Ok(_) => return,
            Err(e) => WatchMsg::Failed {
                id,
                kind: classify(&e),
                detail: e.to_string(),
            },
        };
        let _ = handler_tx.send(msg);
    };
    // 8.x has no event mask: access events arrive and `relevant` drops them
    let mut w = notify::RecommendedWatcher::new(handler, notify::Config::default())?;
    w.watch(target, notify::RecursiveMode::NonRecursive)?;
    Ok(w)
}

/// Body of a watch thread: set the watch up, then wait to be told to stop.
/// When the folder is removed or renamed the OS ends the watch; this thread
/// (not the UI) then checks every [`RETRY`] whether the folder is back and
/// watches it again.
fn run_watch(id: WatchId, path: &Path, tx: &Sender<WatchMsg>, stop: &Receiver<()>) {
    let canon = path.canonicalize().ok();
    let target = canon.clone().unwrap_or_else(|| path.to_path_buf());
    let ended = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let start = || start_watcher(id, &target, path, canon.as_deref(), tx, &ended);
    let mut watcher = match start() {
        Ok(w) => Some(w),
        Err(e) => {
            let _ = tx.send(WatchMsg::Failed {
                id,
                kind: classify(&e),
                detail: e.to_string(),
            });
            return;
        }
    };
    // until the sender is dropped (or sends); `watcher` stays alive meanwhile
    while let Err(mpsc::RecvTimeoutError::Timeout) = stop.recv_timeout(RETRY) {
        if ended.load(Ordering::SeqCst) && target.is_dir() {
            ended.store(false, Ordering::SeqCst);
            drop(watcher.take());
            match start() {
                Ok(w) => {
                    watcher = Some(w);
                    // what happened meanwhile went unseen
                    let _ = tx.send(WatchMsg::Changed(id));
                }
                // gone again meanwhile: look again next time
                Err(_) => ended.store(true, Ordering::SeqCst),
            }
        }
    }
}

// ------------------------------------------------------------------- tests

#[cfg(test)]
pub mod fake {
    //! A watcher that records calls and replays injected messages.
    use super::*;
    use std::collections::VecDeque;
    use std::sync::Mutex;

    #[derive(Default)]
    struct Inner {
        calls: Vec<String>,
        active: Vec<(WatchId, PathBuf)>,
        queue: VecDeque<WatchMsg>,
    }

    /// Clones share state: keep one in the test, give one to the App.
    #[derive(Clone, Default)]
    pub struct FakeWatcher(Arc<Mutex<Inner>>);

    impl FakeWatcher {
        /// "watch <id> <path>" / "unwatch <id>", in call order.
        pub fn calls(&self) -> Vec<String> {
            self.0.lock().unwrap().calls.clone()
        }
        pub fn clear_calls(&self) {
            self.0.lock().unwrap().calls.clear();
        }
        pub fn active(&self) -> Vec<(WatchId, PathBuf)> {
            self.0.lock().unwrap().active.clone()
        }
        pub fn push(&self, msg: WatchMsg) {
            self.0.lock().unwrap().queue.push_back(msg);
        }
        /// A change in the folder watched at `path`.
        pub fn changed_in(&self, path: &Path) {
            let id = self
                .active()
                .into_iter()
                .find(|(_, p)| p == path)
                .unwrap_or_else(|| panic!("{path:?} is not watched: {:?}", self.active()))
                .0;
            self.push(WatchMsg::Changed(id));
        }
        pub fn fail_in(&self, path: &Path, kind: FailKind) {
            let id = self
                .active()
                .into_iter()
                .find(|(_, p)| p == path)
                .expect("watched")
                .0;
            self.push(WatchMsg::Failed {
                id,
                kind,
                detail: "boom".into(),
            });
        }
    }

    impl PanelWatcher for FakeWatcher {
        fn watch(&mut self, id: WatchId, path: &Path) {
            let mut g = self.0.lock().unwrap();
            g.calls.push(format!("watch {id} {}", path.display()));
            g.active.push((id, path.to_path_buf()));
        }
        fn unwatch(&mut self, id: WatchId) {
            let mut g = self.0.lock().unwrap();
            g.calls.push(format!("unwatch {id}"));
            g.active.retain(|(i, _)| *i != id);
        }
        fn try_recv(&mut self) -> Option<WatchMsg> {
            self.0.lock().unwrap().queue.pop_front()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fake::FakeWatcher;
    use super::*;
    use notify::event::{
        AccessKind, AccessMode, CreateKind, DataChange, MetadataKind, ModifyKind, RemoveKind,
        RenameMode,
    };
    use notify::{Event, EventKind};
    use std::sync::Mutex;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    fn deb() -> (Debounce, Instant) {
        let mut d = Debounce::default();
        d.track(0);
        d.track(1);
        (d, Instant::now())
    }

    // ---- Debounce

    #[test]
    fn watch_debounce_single_event_fires_after_the_quiet_time() {
        let (mut d, t0) = deb();
        d.event(0, t0);
        assert!(d.due(t0).is_empty());
        assert!(d.due(t0 + ms(199)).is_empty());
        assert_eq!(d.due(t0 + ms(200)), vec![0]);
    }

    #[test]
    fn watch_debounce_nothing_without_events() {
        let (d, t0) = deb();
        assert!(d.due(t0 + Duration::from_secs(60)).is_empty());
    }

    #[test]
    fn watch_debounce_a_stream_waits_until_it_goes_quiet() {
        let (mut d, t0) = deb();
        for i in 0..5 {
            d.event(0, t0 + ms(i * 100));
            assert!(d.due(t0 + ms(i * 100)).is_empty(), "step {i}");
        }
        // last event at 400: quiet until 600
        assert!(d.due(t0 + ms(599)).is_empty());
        assert_eq!(d.due(t0 + ms(600)), vec![0]);
    }

    #[test]
    fn watch_debounce_a_never_ending_stream_fires_at_the_max_wait() {
        let (mut d, t0) = deb();
        let mut fired_at = None;
        for i in 0..40u64 {
            let now = t0 + ms(i * 50);
            d.event(0, now);
            if !d.due(now).is_empty() {
                fired_at = Some(i * 50);
                break;
            }
        }
        assert_eq!(fired_at, Some(1000));
    }

    #[test]
    fn watch_debounce_a_fired_key_waits_the_minimum_gap() {
        let (mut d, t0) = deb();
        d.event(0, t0);
        assert_eq!(d.due(t0 + ms(200)), vec![0]);
        d.fire(0, t0 + ms(200));
        assert!(d.due(t0 + ms(200)).is_empty());
        // a new event right after: quiet at 450, gap until 700
        d.event(0, t0 + ms(250));
        assert!(d.due(t0 + ms(450)).is_empty());
        assert!(d.due(t0 + ms(699)).is_empty());
        assert_eq!(d.due(t0 + ms(700)), vec![0]);
    }

    #[test]
    fn watch_debounce_a_longer_gap_can_be_asked_for() {
        let (mut d, t0) = deb();
        d.event(0, t0);
        d.fire(0, t0 + ms(200));
        d.event(0, t0 + ms(300));
        assert!(d.due_with_gap(t0 + ms(1699), BUSY_GAP).is_empty());
        assert_eq!(d.due_with_gap(t0 + ms(1700), BUSY_GAP), vec![0]);
    }

    #[test]
    fn watch_debounce_keys_are_independent() {
        let (mut d, t0) = deb();
        d.event(0, t0);
        d.event(1, t0 + ms(150));
        assert_eq!(d.due(t0 + ms(200)), vec![0]);
        d.fire(0, t0 + ms(200));
        assert_eq!(d.due(t0 + ms(350)), vec![1]);
        assert!(d.is_pending(1));
        assert!(!d.is_pending(0));
    }

    #[test]
    fn watch_debounce_ignores_events_of_untracked_and_forgotten_keys() {
        let mut d = Debounce::default();
        let t0 = Instant::now();
        d.event(0, t0);
        assert!(d.due(t0 + ms(500)).is_empty());
        d.track(0);
        d.event(0, t0);
        d.forget(0);
        assert!(d.due(t0 + ms(500)).is_empty());
        d.event(0, t0);
        assert!(d.due(t0 + ms(500)).is_empty());
    }

    #[test]
    fn watch_debounce_unfired_pending_is_kept_not_consumed() {
        let (mut d, t0) = deb();
        d.event(0, t0);
        assert_eq!(d.due(t0 + ms(300)), vec![0]);
        assert_eq!(d.due(t0 + ms(400)), vec![0], "due does not consume");
    }

    // ---- event filter

    fn p(s: &str) -> PathBuf {
        PathBuf::from(s)
    }

    #[test]
    fn watch_filter_content_changes_count_reads_do_not() {
        assert!(is_content_change(&EventKind::Create(CreateKind::File)));
        assert!(is_content_change(&EventKind::Remove(RemoveKind::Any)));
        assert!(is_content_change(&EventKind::Modify(ModifyKind::Data(
            DataChange::Any
        ))));
        assert!(is_content_change(&EventKind::Modify(ModifyKind::Name(
            RenameMode::Both
        ))));
        assert!(is_content_change(&EventKind::Modify(ModifyKind::Metadata(
            MetadataKind::Permissions
        ))));
        assert!(is_content_change(&EventKind::Any));
        assert!(!is_content_change(&EventKind::Access(AccessKind::Read)));
        assert!(!is_content_change(&EventKind::Access(AccessKind::Close(
            AccessMode::Read
        ))));
        assert!(!is_content_change(&EventKind::Modify(
            ModifyKind::Metadata(MetadataKind::AccessTime)
        )));
    }

    #[test]
    fn watch_filter_takes_the_folder_and_its_direct_entries_only() {
        let root = p("/w/dir");
        assert!(in_folder(&root, None, &[p("/w/dir/a.txt")]));
        assert!(in_folder(&root, None, &[p("/w/dir")]));
        assert!(
            in_folder(&root, Some(&root), &[p("/w/dir/a.txt")]),
            "known canonical form"
        );
        assert!(!in_folder(&root, Some(&root), &[p("/w/dir/sub/deep.txt")]));
        assert!(!in_folder(&root, Some(&root), &[p("/w/other/a.txt")]));
        // any one path of a rename pair is enough
        assert!(in_folder(
            &root,
            Some(&root),
            &[p("/elsewhere/x"), p("/w/dir/y")]
        ));
    }

    #[test]
    fn watch_filter_compares_against_the_canonical_form_too() {
        // the OS reports /private/var/... for a watch registered as /var/...
        let given = p("/var/w");
        let canon = p("/private/var/w");
        assert!(in_folder(&given, Some(&canon), &[p("/private/var/w/a")]));
        assert!(in_folder(&given, Some(&canon), &[p("/var/w/a")]));
        assert!(!in_folder(&given, Some(&canon), &[p("/private/var/w/s/a")]));
    }

    #[test]
    fn watch_filter_passes_what_it_cannot_judge() {
        let root = p("/w/dir");
        assert!(in_folder(&root, Some(&root), &[]), "no paths");
        // canonical form unknown (canonicalize failed): not filtered
        assert!(in_folder(&root, None, &[p("/w/dir/sub/deep")]));
    }

    #[test]
    fn watch_filter_relevant_combines_kind_and_place() {
        let root = p("/w/dir");
        let mk = |kind, path: &str| Event::new(kind).add_path(p(path));
        let create = EventKind::Create(CreateKind::File);
        assert!(relevant(&mk(create, "/w/dir/a"), &root, Some(&root)));
        assert!(!relevant(&mk(create, "/w/dir/s/a"), &root, Some(&root)));
        let read = EventKind::Access(AccessKind::Read);
        assert!(!relevant(&mk(read, "/w/dir/a"), &root, Some(&root)));
        // the folder itself going away reaches the panel
        let gone = EventKind::Remove(RemoveKind::Folder);
        assert!(relevant(&mk(gone, "/w/dir"), &root, Some(&root)));
    }

    #[test]
    fn watch_classify_limits_apart_from_the_rest() {
        let limit = notify::Error::new(notify::ErrorKind::MaxFilesWatch);
        assert_eq!(classify(&limit), FailKind::Limit);
        let enospc = notify::Error::io(std::io::Error::from_raw_os_error(
            #[cfg(unix)]
            28,
            #[cfg(not(unix))]
            1,
        ));
        #[cfg(unix)]
        assert_eq!(classify(&enospc), FailKind::Limit);
        #[cfg(not(unix))]
        let _ = enospc;
        let other = notify::Error::generic("nope");
        assert_eq!(classify(&other), FailKind::Other);
        let gone = notify::Error::path_not_found();
        assert_eq!(classify(&gone), FailKind::Other);
    }

    #[test]
    fn watch_failure_message_names_the_cause() {
        let limit = failure_message(FailKind::Limit, "x");
        assert!(limit.contains("inotify") || limit.contains("limit") || limit.contains("한도"));
        let other = failure_message(FailKind::Other, "no such thing");
        assert!(other.contains("no such thing"));
    }

    // ---- WatchState

    struct TestClock(Mutex<Instant>);

    fn state() -> (WatchState, FakeWatcher, Arc<TestClock>) {
        let fake = FakeWatcher::default();
        let clock = Arc::new(TestClock(Mutex::new(Instant::now())));
        let c = Arc::clone(&clock);
        let st = WatchState::with_watcher(
            Box::new(fake.clone()),
            Arc::new(move || *c.0.lock().unwrap()),
        );
        (st, fake, clock)
    }

    fn advance(c: &TestClock, d: Duration) {
        *c.0.lock().unwrap() += d;
    }

    fn two(a: Option<&str>, b: Option<&str>) -> [Option<PathBuf>; PANELS] {
        [a.map(p), b.map(p)]
    }

    #[test]
    fn watch_state_registers_the_wanted_folders_once() {
        let (mut st, fake, _c) = state();
        assert!(st.sync(true, &two(Some("/a"), Some("/b"))).is_empty());
        assert_eq!(fake.calls().len(), 2);
        fake.clear_calls();
        st.sync(true, &two(Some("/a"), Some("/b")));
        assert!(fake.calls().is_empty(), "unchanged: no calls");
    }

    #[test]
    fn watch_state_moving_a_panel_swaps_its_watch() {
        let (mut st, fake, _c) = state();
        st.sync(true, &two(Some("/a"), None));
        fake.clear_calls();
        st.sync(true, &two(Some("/c"), None));
        let calls = fake.calls();
        assert_eq!(calls.len(), 2, "{calls:?}");
        assert!(calls.iter().any(|c| c.starts_with("unwatch")));
        assert!(calls.iter().any(|c| c.ends_with("/c")));
        assert_eq!(fake.active().len(), 1);
    }

    #[test]
    fn watch_state_two_panels_in_one_folder_share_one_watch() {
        let (mut st, fake, c) = state();
        st.sync(true, &two(Some("/a"), Some("/a")));
        assert_eq!(fake.active().len(), 1);
        fake.changed_in(Path::new("/a"));
        st.pump();
        advance(&c, ms(250));
        assert_eq!(st.take_due([true, true], None), vec![0, 1]);
        // one panel leaves: the watch stays for the other
        fake.clear_calls();
        st.sync(true, &two(Some("/a"), Some("/b")));
        assert_eq!(fake.active().len(), 2);
        assert!(!fake.calls().iter().any(|c| c.starts_with("unwatch")));
    }

    #[test]
    fn watch_state_no_folder_no_watcher_is_created() {
        fn boom() -> Result<Box<dyn PanelWatcher>, String> {
            panic!("created without need")
        }
        let mut st = WatchState::off();
        st.factory = Some(boom);
        assert!(st.sync(true, &two(None, None)).is_empty());
    }

    #[test]
    fn watch_state_off_never_watches() {
        let mut st = WatchState::off();
        assert!(st.sync(true, &two(Some("/a"), None)).is_empty());
        assert!(st.registered().is_empty());
        assert!(st.pump().is_empty());
        assert!(st.take_due([true, true], None).is_empty());
    }

    #[test]
    fn watch_state_disabled_drops_the_watches() {
        let (mut st, fake, c) = state();
        st.sync(true, &two(Some("/a"), None));
        fake.changed_in(Path::new("/a"));
        st.pump();
        st.sync(false, &two(Some("/a"), None));
        assert!(fake.active().is_empty());
        assert!(st.registered().is_empty());
        advance(&c, ms(500));
        assert!(st.take_due([true, true], None).is_empty());
        // and back on
        st.sync(true, &two(Some("/a"), None));
        assert_eq!(fake.active().len(), 1);
    }

    #[test]
    fn watch_state_event_fires_after_the_quiet_time_and_once() {
        let (mut st, fake, c) = state();
        st.sync(true, &two(Some("/a"), Some("/b")));
        fake.changed_in(Path::new("/b"));
        st.pump();
        assert!(st.take_due([true, true], None).is_empty());
        advance(&c, ms(250));
        assert_eq!(st.take_due([true, true], None), vec![1]);
        assert!(st.take_due([true, true], None).is_empty());
    }

    #[test]
    fn watch_state_keeps_events_of_a_panel_that_is_not_ready() {
        let (mut st, fake, c) = state();
        st.sync(true, &two(Some("/a"), None));
        fake.changed_in(Path::new("/a"));
        st.pump();
        advance(&c, ms(250));
        assert!(st.take_due([false, true], None).is_empty());
        assert_eq!(st.take_due([true, true], None), vec![0], "kept for later");
    }

    #[test]
    fn watch_state_events_of_a_replaced_watch_are_ignored() {
        let (mut st, fake, c) = state();
        st.sync(true, &two(Some("/a"), None));
        let old = fake.active()[0].0;
        st.sync(true, &two(Some("/c"), None));
        fake.push(WatchMsg::Changed(old));
        st.pump();
        advance(&c, ms(500));
        assert!(st.take_due([true, true], None).is_empty());
    }

    #[test]
    fn watch_state_reports_a_kind_of_failure_once() {
        let (mut st, fake, _c) = state();
        st.sync(true, &two(Some("/a"), Some("/b")));
        fake.fail_in(Path::new("/a"), FailKind::Limit);
        fake.fail_in(Path::new("/b"), FailKind::Limit);
        let msgs = st.pump();
        assert_eq!(msgs.len(), 1, "{msgs:?}");
        // later, another folder, same kind: silent
        st.sync(true, &two(Some("/c"), Some("/b")));
        fake.fail_in(Path::new("/c"), FailKind::Limit);
        assert!(st.pump().is_empty());
        // a different kind is news
        fake.fail_in(Path::new("/b"), FailKind::Other);
        assert_eq!(st.pump().len(), 1);
    }

    #[test]
    fn watch_state_a_failed_folder_is_not_registered_again() {
        let (mut st, fake, _c) = state();
        st.sync(true, &two(Some("/a"), None));
        fake.fail_in(Path::new("/a"), FailKind::Other);
        st.pump();
        fake.clear_calls();
        for _ in 0..3 {
            st.sync(true, &two(Some("/a"), None));
            st.pump();
        }
        assert!(fake.calls().is_empty(), "{:?}", fake.calls());
    }

    #[test]
    fn watch_state_a_watcher_that_cannot_be_made_is_reported_once() {
        fn broken() -> Result<Box<dyn PanelWatcher>, String> {
            Err("no inotify".into())
        }
        let mut st = WatchState::off();
        st.factory = Some(broken);
        let first = st.sync(true, &two(Some("/a"), None));
        assert_eq!(first.len(), 1);
        assert!(first[0].contains("no inotify"));
        assert!(st.sync(true, &two(Some("/b"), None)).is_empty());
    }

    // ---- the real watcher

    #[test]
    fn watch_real_watcher_reports_a_new_file() {
        let t = tempfile::tempdir().unwrap();
        let mut w = NotifyWatcher::new();
        w.watch(7, t.path());
        // creating the file repeatedly makes this independent of how long
        // the registration takes
        let start = Instant::now();
        let mut n = 0;
        loop {
            std::fs::write(t.path().join(format!("f{n}.txt")), b"x").unwrap();
            n += 1;
            std::thread::sleep(ms(50));
            match w.try_recv() {
                Some(WatchMsg::Changed(id)) => {
                    assert_eq!(id, 7);
                    break;
                }
                Some(other) => panic!("unexpected {other:?}"),
                None => {}
            }
            assert!(start.elapsed() < Duration::from_secs(5), "no event in 5s");
        }
        w.unwatch(7);
    }

    #[test]
    fn watch_real_watcher_a_missing_folder_is_a_failure_not_a_panic() {
        let t = tempfile::tempdir().unwrap();
        let mut w = NotifyWatcher::new();
        w.watch(1, &t.path().join("nope"));
        let start = Instant::now();
        loop {
            match w.try_recv() {
                Some(WatchMsg::Failed { id, .. }) => {
                    assert_eq!(id, 1);
                    break;
                }
                Some(WatchMsg::Changed(_)) => {}
                None => std::thread::sleep(ms(20)),
            }
            assert!(start.elapsed() < Duration::from_secs(5), "no failure in 5s");
        }
    }

    #[test]
    fn watch_real_watcher_waits_for_a_free_thread_instead_of_failing() {
        let t = tempfile::tempdir().unwrap();
        let mut w = NotifyWatcher::new();
        w.live.store(MAX_THREADS, Ordering::SeqCst);
        w.watch(1, t.path());
        assert_eq!(w.try_recv(), None, "waiting is not a failure");
        std::thread::sleep(ms(100));
        assert_eq!(w.try_recv(), None);
        // a slot frees up: the watch starts by itself on a later poll
        w.live.store(0, Ordering::SeqCst);
        let start = Instant::now();
        let mut n = 0;
        loop {
            let _ = w.try_recv(); // polling starts the waiting watch
            std::fs::write(t.path().join(format!("f{n}")), b"x").unwrap();
            n += 1;
            std::thread::sleep(ms(50));
            if let Some(WatchMsg::Changed(1)) = w.try_recv() {
                break;
            }
            assert!(start.elapsed() < Duration::from_secs(5), "never started");
        }
    }

    #[test]
    fn watch_real_watcher_unwatch_cancels_a_waiting_watch() {
        let t = tempfile::tempdir().unwrap();
        let mut w = NotifyWatcher::new();
        w.live.store(MAX_THREADS, Ordering::SeqCst);
        w.watch(1, t.path());
        w.unwatch(1);
        w.live.store(0, Ordering::SeqCst);
        let _ = w.try_recv();
        assert_eq!(w.live.load(Ordering::SeqCst), 0, "nothing was started");
    }

    #[test]
    fn watch_ends_watch_on_removal_or_rename_of_the_folder_itself() {
        use notify::event::RemoveKind;
        let root = p("/w/dir");
        let ev = |kind, path: &str| Event::new(kind).add_path(p(path));
        let gone = EventKind::Remove(RemoveKind::Folder);
        let renamed = EventKind::Modify(ModifyKind::Name(RenameMode::From));
        assert!(ends_watch(&ev(gone, "/w/dir"), &root, Some(&root)));
        assert!(ends_watch(&ev(renamed, "/w/dir"), &root, Some(&root)));
        assert!(ends_watch(
            &ev(gone, "/real/dir"),
            &root,
            Some(&p("/real/dir"))
        ));
        assert!(!ends_watch(&ev(gone, "/w/dir/a.txt"), &root, Some(&root)));
        let made = EventKind::Create(CreateKind::File);
        assert!(!ends_watch(&ev(made, "/w/dir"), &root, Some(&root)));
        assert!(!ends_watch(&ev(EventKind::Any, "/w/dir"), &root, None));
    }

    #[test]
    fn watch_real_watcher_a_folder_that_comes_back_is_watched_again() {
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join("back");
        std::fs::create_dir(&dir).unwrap();
        let mut w = NotifyWatcher::new();
        w.watch(1, &dir);
        wait_until_watching(&mut w, 1, &dir);
        std::fs::remove_dir_all(&dir).unwrap();
        std::thread::sleep(ms(300));
        std::fs::create_dir(&dir).unwrap();
        // the thread notices within its retry period and watches again
        let start = Instant::now();
        let mut n = 0;
        loop {
            while w.try_recv().is_some() {}
            std::fs::write(dir.join(format!("g{n}")), b"x").unwrap();
            n += 1;
            std::thread::sleep(ms(100));
            // an event for a file made after the folder came back
            let got = std::iter::from_fn(|| w.try_recv()).any(|m| m == WatchMsg::Changed(1));
            if got && start.elapsed() > ms(300) && n > 3 {
                break;
            }
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "no event after the folder came back"
            );
        }
    }

    /// Listing, stat and reading must not look like changes (that would be a
    /// reload loop). Linux only: FSEvents may deliver late events of the
    /// setup here.
    #[cfg(target_os = "linux")]
    #[test]
    fn watch_real_watcher_ignores_hdirs_own_reads() {
        let t = tempfile::tempdir().unwrap();
        std::fs::write(t.path().join("f.txt"), "hello").unwrap();
        let mut w = NotifyWatcher::new();
        w.watch(1, t.path());
        std::thread::sleep(ms(500));
        while w.try_recv().is_some() {}
        for _ in 0..5 {
            let _ = std::fs::read_dir(t.path()).unwrap().count();
            let _ = std::fs::metadata(t.path().join("f.txt"));
            let _ = std::fs::read(t.path().join("f.txt"));
        }
        std::thread::sleep(ms(500));
        assert_eq!(w.try_recv(), None);
    }

    /// Make sure the watch of `dir` is in place: files created in it must
    /// be reported (a failure message fails the test).
    fn wait_until_watching(w: &mut NotifyWatcher, id: WatchId, dir: &Path) {
        let start = Instant::now();
        let mut n = 0;
        loop {
            std::fs::write(dir.join(format!("probe{n}")), b"x").unwrap();
            n += 1;
            std::thread::sleep(ms(50));
            match w.try_recv() {
                Some(WatchMsg::Changed(got)) => {
                    assert_eq!(got, id);
                    return;
                }
                Some(f @ WatchMsg::Failed { .. }) => panic!("watch failed: {f:?}"),
                None => {}
            }
            assert!(start.elapsed() < Duration::from_secs(5), "never watching");
        }
    }

    /// A folder that is being watched can still be renamed and deleted from
    /// elsewhere (Windows: the watch handle must share delete access). Runs
    /// everywhere; the point is Windows.
    #[test]
    fn watch_real_watcher_does_not_block_rename_or_delete_of_the_folder() {
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join("watched");
        std::fs::create_dir(&dir).unwrap();
        let mut w = NotifyWatcher::new();
        w.watch(1, &dir);
        wait_until_watching(&mut w, 1, &dir);
        let renamed = t.path().join("renamed");
        std::fs::rename(&dir, &renamed).expect("rename a watched folder");
        // whatever the backend reports now, nothing may hang or panic
        std::thread::sleep(ms(300));
        while w.try_recv().is_some() {}
        std::fs::remove_dir_all(&renamed).expect("delete a watched folder");
        std::thread::sleep(ms(300));
        while w.try_recv().is_some() {}
        w.unwatch(1);
    }

    /// Windows question to settle by hand: with a folder inside a folder
    /// being watched, can the PARENT be renamed? (Windows may refuse a
    /// rename of a directory that has open handles below it.) Prints the
    /// outcome; only run with `--ignored`.
    #[test]
    #[ignore = "records how the OS treats renaming the parent of a watched folder"]
    fn watch_real_watcher_parent_of_a_watched_folder_can_be_renamed() {
        let t = tempfile::tempdir().unwrap();
        let parent = t.path().join("parent");
        let dir = parent.join("watched");
        std::fs::create_dir_all(&dir).unwrap();
        let mut w = NotifyWatcher::new();
        w.watch(1, &dir);
        wait_until_watching(&mut w, 1, &dir);
        let res = std::fs::rename(&parent, t.path().join("parent2"));
        eprintln!("rename of the parent of a watched folder: {res:?}");
        w.unwatch(1);
        res.expect("rename the parent of a watched folder");
    }
}
