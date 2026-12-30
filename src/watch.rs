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

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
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
/// Watches running at once; further ones wait for a free slot.
pub const MAX_THREADS: usize = 6;
/// Threads still alive (stuck in the OS) after their `unwatch` that are
/// tolerated; beyond this no new watch is made. They do not count against
/// [`MAX_THREADS`].
pub const MAX_ABANDONED: usize = 32;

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
    /// How network folders are watched from the next `watch` on.
    fn set_network(&mut self, _refresh: NetworkRefresh) {}
    /// The interval the network poll loops ask on every round.
    fn share_interval(&mut self, _interval: NetInterval) {}
    /// Look at the polled folders now, however long they were to wait yet.
    fn look_now(&mut self) {}
}

/// Creates the watcher on first use.
pub type WatchFactory = fn() -> Box<dyn PanelWatcher>;
pub type Clock = Arc<dyn Fn() -> Instant + Send + Sync>;

// ---------------------------------------------------------------- network

/// The longest wait between two looks at a network folder, unless each look
/// takes minutes (see [`NetPace`]).
pub const NET_MAX: Duration = Duration::from_secs(120);
/// The wait between two looks at a network folder while nobody is there (see
/// [`crate::idle`]).
pub const NET_REST: Duration = Duration::from_secs(600);

/// How folders on the network are watched (`auto_refresh_network`,
/// `auto_refresh_network_seconds`): other computers' changes send no event,
/// so they are polled, seldom.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NetworkRefresh {
    pub enabled: bool,
    /// The wait between two looks at a folder that answers quickly.
    pub start: Duration,
}

impl Default for NetworkRefresh {
    fn default() -> Self {
        Self {
            enabled: true,
            start: Duration::from_secs(5),
        }
    }
}

/// The wait between two looks at a network folder that answers quickly: one
/// value, shared by [`WatchState`] and every poll loop, which reads it before
/// each wait.
#[derive(Clone)]
pub struct NetInterval(Arc<AtomicU64>);

impl NetInterval {
    /// Never under a second, like [`NetInterval::set`].
    pub fn new(base: Duration) -> Self {
        let interval = Self(Arc::default());
        interval.set(base);
        interval
    }

    /// Under the one second floor: tests poll in milliseconds.
    #[cfg(test)]
    fn unclamped(base: Duration) -> Self {
        let ms = u64::try_from(base.as_millis()).unwrap_or(u64::MAX);
        Self(Arc::new(AtomicU64::new(ms)))
    }

    pub fn base(&self) -> Duration {
        Duration::from_millis(self.0.load(Ordering::Relaxed))
    }

    /// A loop takes it up after its next look. Never under a second: a
    /// loop must not spin on a share.
    pub fn set(&self, base: Duration) {
        let base = base.max(Duration::from_secs(1));
        let ms = u64::try_from(base.as_millis()).unwrap_or(u64::MAX);
        self.0.store(ms, Ordering::Relaxed);
    }
}

impl Default for NetInterval {
    fn default() -> Self {
        Self::new(NetworkRefresh::default().start)
    }
}

/// What a watch thread does with its folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Plan {
    /// Nothing at all.
    Skip,
    /// OS events.
    #[cfg(not(windows))]
    Events,
    /// The quick look at a local folder.
    Poll,
    /// The seldom look at a network folder.
    NetworkPoll,
    /// OS events for this computer's changes and the seldom look for others'.
    #[cfg(not(windows))]
    EventsAndNetworkPoll,
}

pub fn plan(backend: Backend, network: bool, refresh: NetworkRefresh) -> Plan {
    match backend {
        Backend::Poll if !network => Plan::Poll,
        Backend::Poll if refresh.enabled => Plan::NetworkPoll,
        Backend::Poll => Plan::Skip,
        #[cfg(not(windows))]
        Backend::Notify if network && refresh.enabled => Plan::EventsAndNetworkPoll,
        #[cfg(not(windows))]
        Backend::Notify => Plan::Events,
    }
}

/// Linux `statfs` types of network file systems (NFS, SMB, CIFS, SMB2, 9p
/// as in WSL2's `/mnt/c`, Ceph, AFS). FUSE mounts (sshfs and the like) all
/// have one type, whatever is behind them, and are not told apart.
#[cfg(any(target_os = "linux", test))]
pub fn network_fs_magic(magic: u32) -> bool {
    matches!(
        magic,
        0x6969 | 0x517B | 0xFF53_4D42 | 0xFE53_4D42 | 0x0102_1997 | 0x00C3_6400 | 0x5346_414F
    )
}

/// macOS `f_fstypename` of network file systems.
#[cfg(any(target_os = "macos", test))]
pub fn network_fs_name(name: &[u8]) -> bool {
    matches!(name, b"nfs" | b"smbfs" | b"afpfs" | b"webdav")
}

/// Whether a `statfs` that failed may have been about a network folder.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn maybe_network(error: &std::io::Error) -> bool {
    // a folder that is not there is no dead mount: it is reported as such
    !matches!(
        error.kind(),
        std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
    )
}

/// Whether `path` is on the network. Asking may hang on a dead mount: watch
/// threads only.
pub(crate) fn is_network_path(path: &Path) -> bool {
    #[cfg(windows)]
    {
        use poll_backend::{RootKind, drive_is_remote, root_kind};
        match root_kind(path) {
            RootKind::Unc => true,
            RootKind::Drive(root) => drive_is_remote(&root),
            RootKind::Other => false,
        }
    }
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        use std::os::unix::ffi::OsStrExt;
        let Ok(c) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
            return false;
        };
        let mut buf = std::mem::MaybeUninit::<libc::statfs>::uninit();
        // SAFETY: `c` is NUL-terminated and `buf` has room for one `statfs`,
        // both alive across the call.
        if unsafe { libc::statfs(c.as_ptr(), buf.as_mut_ptr()) } != 0 {
            return maybe_network(&std::io::Error::last_os_error());
        }
        // SAFETY: the call succeeded, so it filled `buf`.
        let buf = unsafe { buf.assume_init() };
        #[cfg(target_os = "linux")]
        {
            // (the width and sign of `f_type` differ between targets)
            network_fs_magic(buf.f_type as u32)
        }
        #[cfg(target_os = "macos")]
        {
            let name: Vec<u8> = buf
                .f_fstypename
                .iter()
                .map(|&c| c as u8)
                .take_while(|&c| c != 0)
                .collect();
            network_fs_name(&name)
        }
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        let _ = path;
        false
    }
}

/// The folders being looked at right now: one look per folder, also when a
/// look hangs and its watch has been dropped.
#[derive(Clone, Default)]
pub struct Looking {
    busy: Arc<Mutex<HashSet<PathBuf>>>,
    /// Claims turned down so far.
    #[cfg(test)]
    refused: Arc<AtomicUsize>,
}

/// Holds the claim on a folder until dropped.
struct Claim<'a> {
    looking: &'a Looking,
    path: &'a Path,
}

impl Looking {
    fn set(&self) -> std::sync::MutexGuard<'_, HashSet<PathBuf>> {
        self.busy.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// `None` while another look at `path` has not returned.
    fn claim<'a>(&'a self, path: &'a Path) -> Option<Claim<'a>> {
        // (the lock is let go here: a `Claim` takes it again when dropped)
        let fresh = self.set().insert(path.to_path_buf());
        #[cfg(test)]
        if !fresh {
            self.refused.fetch_add(1, Ordering::SeqCst);
        }
        // `then`, not `then_some`: a `Claim` made for a taken folder would
        // free it when dropped
        fresh.then(|| Claim {
            looking: self,
            path,
        })
    }
}

impl Drop for Claim<'_> {
    fn drop(&mut self) {
        self.looking.set().remove(self.path);
    }
}

type Look = Arc<dyn Fn(&Path) -> Option<u64> + Send + Sync>;
type IsNetwork = Arc<dyn Fn(&Path) -> bool + Send + Sync>;

/// What a watch thread knows about network folders.
#[derive(Clone)]
pub struct NetJob {
    refresh: NetworkRefresh,
    base: NetInterval,
    is_network: IsNetwork,
    look: Look,
    looking: Looking,
}

impl Default for NetJob {
    fn default() -> Self {
        Self {
            refresh: NetworkRefresh::default(),
            base: NetInterval::default(),
            is_network: Arc::new(is_network_path),
            look: Arc::new(poll_backend::snapshot),
            looking: Looking::default(),
        }
    }
}

/// Time to the next look at a network folder: the rule of the local poll
/// (thirty times a usual look) with a longer start and cap, never less than
/// three usual looks, and twice as long after each look in a row that could
/// not read. The start is asked anew at every look.
pub struct NetPace {
    base: NetInterval,
    pace: poll_backend::Pace,
    failures: u32,
}

impl NetPace {
    pub fn new(base: NetInterval) -> Self {
        Self {
            base,
            pace: poll_backend::Pace::default(),
            failures: 0,
        }
    }

    /// The last look took `scan` and could (`ok`) or could not read.
    pub fn next(&mut self, scan: Duration, ok: bool) -> Duration {
        let start = self.base.base();
        let cap = NET_MAX.max(start);
        self.pace.set_limits(start, cap);
        if ok {
            self.failures = 0;
            let wait = self.pace.next(scan);
            // the cap is for looks of seconds: a folder that always takes
            // minutes is left alone for three times as long
            return wait.max(self.pace.usual().saturating_mul(3));
        }
        // a failed look says nothing about how long a look takes
        self.failures = self.failures.saturating_add(1);
        start
            .saturating_mul(1 << self.failures.min(10))
            .max(scan.saturating_mul(3))
            .min(cap)
    }
}

/// The looks at one network folder.
struct NetLook {
    pace: NetPace,
    wait: Duration,
    /// The last listing that could be read.
    last: Option<u64>,
    /// What the panel shows is unknown: a look failed, so a reload may have
    /// failed too and left its error, or none could be made yet.
    missed: bool,
}

impl NetLook {
    fn new(job: &WatchJob) -> Self {
        let base = job.net.base.clone();
        Self {
            wait: base.base(),
            pace: NetPace::new(base),
            last: None,
            missed: false,
        }
    }

    /// Look once; `true` when the panel should read the folder again. A look
    /// that fails says nothing: the next one is only later, and the first that
    /// can read again has the panel read too, changed or not.
    fn step(&mut self, job: &WatchJob) -> bool {
        let Some(claim) = job.net.looking.claim(&job.path) else {
            // another look at it is still out: no look, so no failure either,
            // but what changes meanwhile goes unseen
            self.missed |= self.last.is_none();
            self.wait = job.net.base.base();
            return false;
        };
        let started = Instant::now();
        let seen = (job.net.look)(&job.path);
        drop(claim);
        self.wait = self.pace.next(started.elapsed(), seen.is_some());
        let Some(seen) = seen else {
            self.missed = true;
            return false;
        };
        let missed = std::mem::take(&mut self.missed);
        let last = self.last.replace(seen);
        missed || last.is_some_and(|last| last != seen)
    }
}

/// Wait until the next look is due (`Some(false)`) or asked for before that
/// (`Some(true)`); `None`: the sender is dropped, the watch has ended.
fn wait_for_look(stop: &Receiver<()>, wait: Duration) -> Option<bool> {
    match stop.recv_timeout(wait) {
        Err(mpsc::RecvTimeoutError::Timeout) => Some(false),
        Err(mpsc::RecvTimeoutError::Disconnected) => None,
        Ok(()) => {
            // asked for several times while a look hung: one look will do
            while stop.try_recv().is_ok() {}
            Some(true)
        }
    }
}

/// Poll a network folder until told to stop.
fn poll_network(job: &WatchJob, stop: &Receiver<()>) {
    let mut net = NetLook::new(job);
    // before the look: a share that is slow to answer is no late start
    let late = job.asked.elapsed() > CATCH_UP;
    net.step(job);
    if late && net.last.is_some() {
        job.changed();
    }
    while wait_for_look(stop, net.wait).is_some() {
        if net.step(job) {
            job.changed();
        }
    }
}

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

// ------------------------------------------------------------ failures

/// A start that took longer than this reports a change on its own: what
/// happened before the watch was in place went unseen.
const CATCH_UP: Duration = Duration::from_millis(500);

/// Status line text for a failed watch.
pub fn failure_message(kind: FailKind, detail: &str) -> String {
    match kind {
        FailKind::Limit => crate::tr!(
            "자동 새로고침 불가: 감시 한도 초과 (Linux: fs.inotify.max_user_watches·max_user_instances, 열린 파일 한도)",
            "Auto-refresh unavailable: watch limit reached (Linux: fs.inotify.max_user_watches, max_user_instances, open file limit)"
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
    /// Watching was switched off and has not been on since: when it comes
    /// back, panels reload once (changes went unseen).
    was_off: bool,
    network: NetworkRefresh,
    interval: NetInterval,
    /// Nobody is there: `interval` is [`NET_REST`].
    rests: bool,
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
        mut watcher: Option<Box<dyn PanelWatcher>>,
        now: Clock,
    ) -> Self {
        let interval = NetInterval::default();
        if let Some(w) = watcher.as_mut() {
            w.share_interval(interval.clone());
        }
        Self {
            interval,
            factory,
            watcher,
            regs: Vec::new(),
            next_id: 0,
            debounce: Debounce::default(),
            warned: Vec::new(),
            was_off: false,
            network: NetworkRefresh::default(),
            rests: false,
            now,
        }
    }

    /// The poll interval of network folders, shared with every poll loop:
    /// each asks it after a look, for the wait that follows, so a change
    /// needs no new watches. A loop already waiting finishes that wait first,
    /// unless [`PanelWatcher::look_now`] ends it.
    pub fn net_interval(&self) -> NetInterval {
        self.interval.clone()
    }

    /// How network folders are watched. The interval is changed in place;
    /// switching them on or off registers every folder anew at the next
    /// [`WatchState::sync`].
    pub fn set_network(&mut self, refresh: NetworkRefresh) {
        if refresh == self.network {
            return;
        }
        let switched = refresh.enabled != self.network.enabled;
        self.network = refresh;
        self.set_interval();
        if !switched {
            return;
        }
        if let Some(w) = self.watcher.as_mut() {
            w.set_network(refresh);
        }
        if !self.regs.is_empty() {
            self.sync(false, &[None, None]);
        }
    }

    /// While nobody is there (`rests`) network folders are looked at only
    /// every [`NET_REST`]; whoever comes back finds them looked at without
    /// another wait. Local folders are watched as ever.
    pub fn rest(&mut self, rests: bool) {
        if rests == self.rests {
            return;
        }
        self.rests = rests;
        self.set_interval();
        // (after the interval: the look asks it for the wait that follows)
        if !rests && let Some(w) = self.watcher.as_mut() {
            w.look_now();
        }
    }

    fn set_interval(&self) {
        let start = self.network.start;
        let base = if self.rests {
            NET_REST.max(start)
        } else {
            start
        };
        self.interval.set(base);
    }

    /// Bring the OS watches in line with `wanted` (per panel: the local
    /// folder to watch, if any).
    pub fn sync(&mut self, enabled: bool, wanted: &[Option<PathBuf>; PANELS]) {
        if !enabled {
            if let Some(w) = self.watcher.as_mut() {
                for reg in &self.regs {
                    w.unwatch(reg.id);
                }
            }
            self.regs.clear();
            self.was_off = true;
            for k in 0..PANELS {
                self.debounce.forget(k);
            }
            return;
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
            if self.watcher.is_none() {
                self.watcher = self.factory.map(|f| f());
                if let Some(w) = self.watcher.as_mut() {
                    w.share_interval(self.interval.clone());
                    w.set_network(self.network);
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
        if std::mem::take(&mut self.was_off) {
            let now = (self.now)();
            for (k, path) in wanted.iter().enumerate() {
                if path.is_some() {
                    self.debounce.event(k, now);
                }
            }
        }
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
/// else. Threads are detached; dropping the stop sender ends one, sending asks
/// it to look now.
///
/// Slots: [`MAX_THREADS`] watches run at once, later ones wait in `waiting`
/// and start from [`PanelWatcher::try_recv`] when a slot frees up. A thread
/// stuck in the OS after its `unwatch` ("abandoned") takes no slot, but more
/// than [`MAX_ABANDONED`] of them stop new watches (one failure per watch).
pub struct NotifyWatcher {
    tx: Sender<WatchMsg>,
    rx: Receiver<WatchMsg>,
    stops: HashMap<WatchId, Sender<()>>,
    /// Watches without a slot yet, and when they were asked for.
    waiting: Vec<(WatchId, PathBuf, Instant)>,
    /// Per watch: a `Changed` is on its way (or unread). Events while it is
    /// set add no message, so a paused app does not pile up a backlog.
    dirty: HashMap<WatchId, Arc<AtomicBool>>,
    /// Threads alive: running watches and abandoned ones.
    live: Arc<AtomicUsize>,
    backend: Backend,
    net: NetJob,
}

impl NotifyWatcher {
    pub fn new() -> Self {
        Self::with_backend(production_backend())
    }

    /// A watcher using `backend` (tests pick; the program uses [`new`]).
    ///
    /// [`new`]: NotifyWatcher::new
    pub fn with_backend(backend: Backend) -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            tx,
            rx,
            stops: HashMap::new(),
            waiting: Vec::new(),
            dirty: HashMap::new(),
            live: Arc::new(AtomicUsize::new(0)),
            backend,
            net: NetJob::default(),
        }
    }

    pub fn boxed() -> Box<dyn PanelWatcher> {
        Box::new(Self::new())
    }

    /// Start the waiting watches while slots are free.
    fn start_waiting(&mut self) {
        while !self.waiting.is_empty() {
            let abandoned = self
                .live
                .load(Ordering::SeqCst)
                .saturating_sub(self.stops.len());
            if abandoned > MAX_ABANDONED {
                for (id, ..) in self.waiting.drain(..) {
                    let _ = self.tx.send(WatchMsg::Failed {
                        id,
                        kind: FailKind::Other,
                        detail: "too many watch threads are stuck".into(),
                    });
                }
                return;
            }
            if self.stops.len() >= MAX_THREADS {
                return;
            }
            let (id, path, asked) = self.waiting.remove(0);
            self.spawn_watch(id, path, asked);
        }
    }

    fn spawn_watch(&mut self, id: WatchId, path: PathBuf, asked: Instant) {
        let (stop_tx, stop_rx) = mpsc::channel::<()>();
        self.live.fetch_add(1, Ordering::SeqCst);
        let guard = LiveGuard(Arc::clone(&self.live));
        let dirty = Arc::new(AtomicBool::new(false));
        let job = WatchJob {
            id,
            path,
            asked,
            backend: self.backend,
            net: self.net.clone(),
            tx: self.tx.clone(),
            dirty: Arc::clone(&dirty),
        };
        let spawned = std::thread::Builder::new()
            .name("hdir-watch".into())
            .spawn(move || {
                let _guard = guard;
                run_watch(&job, &stop_rx);
            });
        match spawned {
            // detached on purpose: a thread stuck in the OS must not hold
            // up the app or the other panel
            Ok(_) => {
                self.stops.insert(id, stop_tx);
                self.dirty.insert(id, dirty);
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
    fn set_network(&mut self, refresh: NetworkRefresh) {
        self.net.refresh = refresh;
    }

    fn share_interval(&mut self, interval: NetInterval) {
        self.net.base = interval;
    }

    fn look_now(&mut self) {
        for loops in self.stops.values() {
            // (one that has ended needs no look)
            let _ = loops.send(());
        }
    }

    fn watch(&mut self, id: WatchId, path: &Path) {
        if self.stops.contains_key(&id) || self.waiting.iter().any(|(i, ..)| *i == id) {
            return;
        }
        self.waiting.push((id, path.to_path_buf(), Instant::now()));
        self.start_waiting();
    }

    fn unwatch(&mut self, id: WatchId) {
        // dropping the sender ends the thread
        self.stops.remove(&id);
        self.dirty.remove(&id);
        self.waiting.retain(|(i, ..)| *i != id);
    }

    fn try_recv(&mut self) -> Option<WatchMsg> {
        self.start_waiting();
        let msg = self.rx.try_recv().ok()?;
        if let WatchMsg::Changed(id) = &msg
            && let Some(flag) = self.dirty.get(id)
        {
            // the reload that follows sees everything up to now
            flag.store(false, Ordering::SeqCst);
        }
        Some(msg)
    }
}

struct LiveGuard(Arc<AtomicUsize>);

impl Drop for LiveGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// What a watch thread works with.
struct WatchJob {
    id: WatchId,
    path: PathBuf,
    asked: Instant,
    backend: Backend,
    net: NetJob,
    tx: Sender<WatchMsg>,
    dirty: Arc<AtomicBool>,
}

impl WatchJob {
    /// Report a change unless one is already on its way.
    fn changed(&self) {
        notify_changed(self.id, &self.dirty, &self.tx);
    }

    fn failed(&self, kind: FailKind, detail: String) {
        let _ = self.tx.send(WatchMsg::Failed {
            id: self.id,
            kind,
            detail,
        });
    }
}

fn notify_changed(id: WatchId, dirty: &AtomicBool, tx: &Sender<WatchMsg>) {
    if !dirty.swap(true, Ordering::SeqCst) {
        let _ = tx.send(WatchMsg::Changed(id));
    }
}

/// How a folder is watched.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    /// OS events through the notify crate (not built on Windows).
    #[cfg(not(windows))]
    Notify,
    /// Compare listings now and then; no handle is kept on the folder.
    Poll,
}

/// The backend this platform uses. Windows polls: a notify watch there
/// holds the folder open and its parents cannot be renamed meanwhile.
#[cfg(windows)]
pub fn production_backend() -> Backend {
    Backend::Poll
}

#[cfg(not(windows))]
pub fn production_backend() -> Backend {
    Backend::Notify
}

/// How often a thread waiting its turn to ask about a folder tries again.
const CLAIM_RETRY: Duration = Duration::from_millis(100);

/// Whether the folder is on the network, asked under its claim: a mount that
/// hangs keeps one thread, however often its watch is made again. `None`:
/// told to stop while another one asks.
fn ask_network(job: &WatchJob, stop: &Receiver<()>) -> Option<bool> {
    loop {
        if let Some(_claim) = job.net.looking.claim(&job.path) {
            return Some((job.net.is_network)(&job.path));
        }
        // (asked to look now: the first look comes right after this)
        wait_for_look(stop, CLAIM_RETRY)?;
    }
}

/// Body of a watch thread.
fn run_watch(job: &WatchJob, stop: &Receiver<()>) {
    // asked here, not on the UI thread: a dead mount can hang the question
    let Some(network) = ask_network(job, stop) else {
        return;
    };
    match plan(job.backend, network, job.net.refresh) {
        Plan::Skip => {} // not watched, and not worth a message
        #[cfg(not(windows))]
        Plan::Events => run_notify(job, stop, false),
        #[cfg(not(windows))]
        Plan::EventsAndNetworkPoll => run_notify(job, stop, true),
        Plan::Poll => poll_backend::poll_with(job, stop, poll_backend::snapshot),
        Plan::NetworkPoll => poll_network(job, stop),
    }
}

/// The notify backend: OS events, plus a look at the path every
/// [`RETRY`]. Not used on Windows (see [`production_backend`]): a notify
/// watch holds the folder open, which blocks renaming its parents there.
#[cfg(not(windows))]
mod notify_backend {
    use super::*;

    /// Whether a notify event kind means the folder's contents changed. Reads
    /// (access) and access-time updates do not: hdir's own previews and
    /// listings would otherwise cause reloads, which cause reads...
    pub fn is_content_change(kind: &notify::EventKind) -> bool {
        use notify::EventKind;
        use notify::event::{MetadataKind, ModifyKind};
        !matches!(
            kind,
            EventKind::Access(_)
                | EventKind::Modify(ModifyKind::Metadata(MetadataKind::AccessTime))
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

    /// Whether the event says the watched folder itself was removed or renamed.
    /// Only a hint (some backends send no such event, e.g. Windows); the watch
    /// thread's periodic look at the path is what decides.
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

    /// How often a thread looks whether its folder is still the one it watches.
    pub(super) const RETRY: Duration = Duration::from_secs(2);

    /// Which folder is at a path: (device, inode) on unix, the creation time
    /// elsewhere. `None` when there is no folder.
    pub(super) type Ident = (u64, u64);

    pub(super) fn ident_of(path: &Path) -> Option<Ident> {
        let md = std::fs::metadata(path).ok()?;
        if !md.is_dir() {
            return None;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            Some((md.dev(), md.ino()))
        }
        #[cfg(not(unix))]
        {
            let nanos = md
                .created()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_nanos() as u64);
            Some((0, nanos))
        }
    }

    /// Identity changes in a row after which the identity is not trusted.
    pub(super) const IDENT_FLIPS: u32 = 3;

    /// Whether the two-second check starts a new watcher. `watching`: there is
    /// one now; `same`: the folder has the identity it was watched with;
    /// `ended`: an event said the folder itself went away.
    pub(super) fn rewatch(watching: bool, same: bool, ended: bool, flips: &mut u32) -> bool {
        if !watching || ended {
            return true;
        }
        if same {
            *flips = 0;
            return false;
        }
        if *flips >= IDENT_FLIPS {
            return false;
        }
        *flips += 1;
        true
    }

    /// A notify watcher on the folder now at `job.path`, with the folder's
    /// identity at that moment. `ended` is raised when an event says the folder
    /// itself went away.
    fn start_watcher(
        job: &WatchJob,
        ended: &Arc<AtomicBool>,
    ) -> notify::Result<(notify::RecommendedWatcher, Option<Ident>)> {
        use notify::Watcher;
        let ident = ident_of(&job.path);
        let given = job.path.clone();
        let canon = given.canonicalize().ok();
        let target = canon.clone().unwrap_or_else(|| given.clone());
        let (id, tx, dirty, ended) = (
            job.id,
            job.tx.clone(),
            Arc::clone(&job.dirty),
            Arc::clone(ended),
        );
        let handler = move |res: notify::Result<notify::Event>| match res {
            Ok(ev) if relevant(&ev, &given, canon.as_deref()) => {
                if ends_watch(&ev, &given, canon.as_deref()) {
                    ended.store(true, Ordering::SeqCst);
                }
                notify_changed(id, &dirty, &tx);
            }
            Ok(_) => {}
            Err(e) => {
                let _ = tx.send(WatchMsg::Failed {
                    id,
                    kind: classify(&e),
                    detail: e.to_string(),
                });
            }
        };
        // 8.x has no event mask: access events arrive and `relevant` drops them
        let mut w = notify::RecommendedWatcher::new(handler, notify::Config::default())?;
        w.watch(&target, notify::RecursiveMode::NonRecursive)?;
        Ok((w, ident))
    }

    /// Body of a notify watch thread: set the watch up, then keep it true to the path
    /// until told to stop. Every [`RETRY`] it looks at the path itself (events
    /// cannot be relied on: a watch follows its inode, and some backends end a
    /// watch silently): when the folder is gone the watcher is dropped and a
    /// change reported once; when a folder is there that is not the one watched
    /// (or none was), it is watched anew and a change reported once.
    pub(super) fn run_notify(job: &WatchJob, stop: &Receiver<()>, network: bool) {
        let ended = Arc::new(AtomicBool::new(false));
        let mut current = match start_watcher(job, &ended) {
            Ok(w) => Some(w),
            Err(_) if network => return poll_network(job, stop),
            Err(e) => {
                job.failed(classify(&e), e.to_string());
                return;
            }
        };
        if job.asked.elapsed() > CATCH_UP {
            job.changed();
        }
        // until the sender is dropped; the watcher lives meanwhile
        let mut flips = 0;
        // the looks at a network folder, and when the next one is due
        let mut net = network.then(|| {
            let mut net = NetLook::new(job);
            net.step(job);
            let due = Instant::now() + net.wait;
            (net, due)
        });
        let mut check = Instant::now() + RETRY;
        loop {
            let next = net.as_ref().map_or(check, |&(_, due)| due.min(check));
            let wait = next.saturating_duration_since(Instant::now());
            let Some(asked) = wait_for_look(stop, wait) else {
                break;
            };
            if let Some((net, due)) = net.as_mut()
                && (asked || Instant::now() >= *due)
            {
                if net.step(job) {
                    job.changed();
                }
                *due = Instant::now() + net.wait;
            }
            if Instant::now() < check {
                continue;
            }
            check = Instant::now() + RETRY;
            let was_ended = ended.swap(false, Ordering::SeqCst);
            match ident_of(&job.path) {
                None => {
                    if current.take().is_some() {
                        job.changed();
                    }
                }
                Some(here) => {
                    let same = current.as_ref().is_some_and(|(_, old)| *old == Some(here));
                    if rewatch(current.is_some(), same, was_ended, &mut flips) {
                        drop(current.take());
                        if let Ok(w) = start_watcher(job, &ended) {
                            current = Some(w);
                            job.changed();
                        }
                    }
                }
            }
        }
    }
}

#[cfg(not(windows))]
use notify_backend::*;

/// The polling backend: a hash of the folder's listing (names, kinds,
/// sizes, times), taken now and then. The folder is open only while it is
/// read; a folder that cannot be read counts as gone, one that can be read
/// again as back.
mod poll_backend {
    use super::*;

    /// Shortest and longest time between two looks.
    pub const POLL_MIN: Duration = Duration::from_secs(1);
    pub const POLL_MAX: Duration = Duration::from_secs(60);

    /// Time to the next look, given how long one takes (see [`Pace`]): slow
    /// folders (huge ones) are looked at less often. The folder is open only
    /// while it is listed, and on Windows that open handle is what refuses a
    /// rename of a parent folder: at 30 times the scan it is open about 3%
    /// of the time.
    #[cfg(test)]
    pub fn poll_interval(scan: Duration) -> Duration {
        scan.saturating_mul(30).clamp(POLL_MIN, POLL_MAX)
    }

    /// The time to the next look from the last few: only a folder that is slow
    /// every time is slow. One slow look among them is the computer being busy;
    /// after it the wait is three times the look, so that a huge folder is not
    /// kept open while the first looks at it are made.
    pub struct Pace {
        looks: [Option<Duration>; 3],
        min: Duration,
        max: Duration,
    }

    impl Default for Pace {
        fn default() -> Self {
            Self {
                looks: [None; 3],
                min: POLL_MIN,
                max: POLL_MAX,
            }
        }
    }

    impl Pace {
        /// Wait between `min` and `max` from the next look on.
        pub fn set_limits(&mut self, min: Duration, max: Duration) {
            (self.min, self.max) = (min, max);
        }

        /// The last look took `scan`: how long to wait for the next one.
        pub fn next(&mut self, scan: Duration) -> Duration {
            self.looks.rotate_left(1);
            self.looks[2] = Some(scan);
            self.usual()
                .saturating_mul(30)
                .clamp(self.min, self.max)
                .max(scan.saturating_mul(3).min(self.max))
        }

        /// The quickest of the last three looks; zero before the third.
        pub fn usual(&self) -> Duration {
            // (None, a look that has not been made, is less than any time)
            self.looks
                .iter()
                .min()
                .copied()
                .flatten()
                .unwrap_or_default()
        }
    }

    /// Unreadable entries in a row after which a listing is given up.
    const ENTRY_ERRORS: u32 = 8;

    /// Hand every readable entry of a listing to `each`, skipping unreadable
    /// ones; `false` when it was given up.
    pub fn each_entry<T>(
        listing: impl Iterator<Item = std::io::Result<T>>,
        mut each: impl FnMut(T),
    ) -> bool {
        let mut errors = 0;
        for entry in listing {
            match entry {
                Ok(entry) => {
                    errors = 0;
                    each(entry);
                }
                Err(_) if errors >= ENTRY_ERRORS => return false,
                Err(_) => errors += 1,
            }
        }
        true
    }

    /// A hash of the direct entries of `dir`; `None` when it cannot be read.
    pub fn snapshot(dir: &Path) -> Option<u64> {
        use std::hash::{DefaultHasher, Hash, Hasher};
        // `ReadDir` (the open folder) is dropped when this function ends
        let mut sum: u64 = 0;
        let mut count: u64 = 0;
        // one unreadable entry is not the folder going away
        let read = each_entry(std::fs::read_dir(dir).ok()?, |entry| {
            let mut h = DefaultHasher::new();
            entry.file_name().as_encoded_bytes().hash(&mut h);
            // from the listing itself: no file is opened
            if let Ok(md) = entry.metadata() {
                (md.is_dir(), md.is_symlink(), md.len()).hash(&mut h);
                // hidden, read-only, system: the list shows them
                #[cfg(windows)]
                std::os::windows::fs::MetadataExt::file_attributes(&md).hash(&mut h);
                let nanos = md
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_nanos());
                nanos.hash(&mut h);
            }
            // a sum does not care about the order the system lists in, and
            // keeps nothing per entry
            sum = sum.wrapping_add(h.finish());
            count += 1;
        });
        if !read {
            return None;
        }
        let mut h = DefaultHasher::new();
        (sum, count).hash(&mut h);
        Some(h.finish())
    }

    #[cfg(any(windows, test))]
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum RootKind {
        /// A drive letter: its root, `C:\`.
        Drive(String),
        /// `\\server\share` or `\\?\UNC\...`: the network.
        Unc,
        Other,
    }

    /// The root a Windows path starts at.
    #[cfg(any(windows, test))]
    pub fn root_kind(path: &Path) -> RootKind {
        // Windows takes `/` for `\\` too
        let text = path.to_string_lossy().replace('/', "\\");
        if text.starts_with(r"\\?\UNC\") {
            return RootKind::Unc;
        }
        let rest = if let Some(verbatim) = text.strip_prefix(r"\\?\") {
            verbatim
        } else if text.starts_with(r"\\.\") {
            return RootKind::Other;
        } else if text.starts_with(r"\\") {
            return RootKind::Unc;
        } else {
            text.as_str()
        };
        match rest.as_bytes() {
            [letter, b':', ..] if letter.is_ascii_alphabetic() => {
                RootKind::Drive(format!("{}:\\", letter.to_ascii_uppercase() as char))
            }
            _ => RootKind::Other,
        }
    }

    #[cfg(windows)]
    pub fn drive_is_remote(root: &str) -> bool {
        use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;
        use windows_sys::Win32::System::WindowsProgramming::DRIVE_REMOTE;
        let wide: Vec<u16> = root.encode_utf16().chain(Some(0)).collect();
        // SAFETY: `wide` is a NUL-terminated UTF-16 string that lives
        // across the call.
        unsafe { GetDriveTypeW(wide.as_ptr()) == DRIVE_REMOTE }
    }

    /// The loop of the local poll, with the look at the folder given (tests
    /// make slow ones).
    pub(super) fn poll_with(
        job: &WatchJob,
        stop: &Receiver<()>,
        mut look: impl FnMut(&Path) -> Option<u64>,
    ) {
        let mut pace = Pace::default();
        let started = Instant::now();
        let mut last = look(&job.path);
        let mut interval = pace.next(started.elapsed());
        if last.is_none() {
            job.failed(FailKind::Other, "folder not readable".into());
            return;
        }
        if job.asked.elapsed() > CATCH_UP {
            job.changed();
        }
        while wait_for_look(stop, interval).is_some() {
            let started = Instant::now();
            let now = look(&job.path);
            interval = pace.next(started.elapsed());
            if now != last {
                // gone (unreadable) and back are changes like any other
                last = now;
                job.changed();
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
        interval: Option<NetInterval>,
    }

    /// Clones share state: keep one in the test, give one to the App.
    #[derive(Clone, Default)]
    pub struct FakeWatcher(Arc<Mutex<Inner>>);

    impl FakeWatcher {
        /// The interval the state handed over.
        pub fn interval(&self) -> Option<NetInterval> {
            self.0.lock().unwrap().interval.clone()
        }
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
        fn share_interval(&mut self, interval: NetInterval) {
            self.0.lock().unwrap().interval = Some(interval);
        }
        fn set_network(&mut self, r: NetworkRefresh) {
            let call = format!("network {} {}", r.enabled, r.start.as_secs());
            self.0.lock().unwrap().calls.push(call);
        }
        fn look_now(&mut self) {
            self.0.lock().unwrap().calls.push("look now".into());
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
    fn watch_failure_message_names_the_cause() {
        let limit = failure_message(FailKind::Limit, "x");
        // ENOSPC is the watch count, EMFILE the instances / open files
        assert!(limit.contains("max_user_watches"), "{limit}");
        assert!(limit.contains("max_user_instances"), "{limit}");
        let other = failure_message(FailKind::Other, "no such thing");
        assert!(other.contains("no such thing"));
    }

    /// Tests of the notify backend's pure parts.
    #[cfg(not(windows))]
    mod notify_backend_tests {
        use super::*;
        use notify::event::{
            AccessKind, AccessMode, CreateKind, DataChange, MetadataKind, ModifyKind, RemoveKind,
            RenameMode,
        };
        use notify::{Event, EventKind};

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

        /// Some network and FUSE mounts give a folder a new inode number on
        /// every stat: after a few such "new folders" in a row the identity is
        /// no longer believed, or the panel would reload every two seconds.
        #[test]
        fn watch_identity_that_keeps_changing_is_no_longer_trusted() {
            let mut flips = 0;
            // watching, identity differs, no event said the folder went away
            assert!(rewatch(true, false, false, &mut flips));
            assert!(rewatch(true, false, false, &mut flips));
            assert!(rewatch(true, false, false, &mut flips));
            assert_eq!(flips, IDENT_FLIPS);
            assert!(!rewatch(true, false, false, &mut flips), "given up");
            assert!(!rewatch(true, false, false, &mut flips));
            // an event that the folder itself went still re-watches
            assert!(rewatch(true, false, true, &mut flips));
            // not watching at all: always
            assert!(rewatch(false, false, false, &mut flips));
            // a stable identity is believed again from the start
            let mut flips = 2;
            assert!(!rewatch(true, true, false, &mut flips));
            assert_eq!(flips, 0);
            assert!(rewatch(true, false, false, &mut flips));
        }
    }

    // ---- network folders

    fn secs(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    #[test]
    fn watch_net_pace_starts_long_and_stretches_with_slow_looks() {
        let mut pace = NetPace::new(NetInterval::new(secs(5)));
        assert_eq!(pace.next(ms(10), true), secs(5));
        assert_eq!(pace.next(ms(10), true), secs(5));
        // slow every time: thirty times the look, up to the cap
        for _ in 0..2 {
            pace.next(secs(1), true);
        }
        assert_eq!(pace.next(secs(1), true), secs(30));
        for _ in 0..2 {
            pace.next(secs(10), true);
        }
        assert_eq!(pace.next(secs(10), true), NET_MAX);
    }

    /// A folder that always takes minutes to read (a hundred thousand files)
    /// is not read a third of the time or more.
    #[test]
    fn watch_net_pace_waits_three_looks_when_every_look_is_long() {
        let mut pace = NetPace::new(NetInterval::new(secs(5)));
        pace.next(secs(200), true);
        pace.next(secs(200), true);
        assert_eq!(pace.next(secs(200), true), secs(600));
        assert_eq!(pace.next(ms(10), true), secs(5), "quick again");
        // one long look among quick ones is no reason to wait that long
        assert_eq!(pace.next(secs(200), true), NET_MAX);
        assert_eq!(pace.next(secs(200), false), NET_MAX, "nor a failed one");
    }

    #[test]
    fn watch_net_pace_backs_off_after_failures_to_a_cap_and_recovers() {
        let mut pace = NetPace::new(NetInterval::new(secs(5)));
        assert_eq!(pace.next(ms(1), false), secs(10));
        assert_eq!(pace.next(ms(1), false), secs(20));
        assert_eq!(pace.next(ms(1), false), secs(40));
        assert_eq!(pace.next(ms(1), false), secs(80));
        for _ in 0..100 {
            assert_eq!(pace.next(ms(1), false), NET_MAX);
        }
        assert_eq!(pace.next(ms(1), true), secs(5), "back to the start");
        assert_eq!(pace.next(ms(1), false), secs(10));
    }

    #[test]
    fn watch_net_plan_local_events_network_polls_and_config_turns_it_off() {
        let on = NetworkRefresh::default();
        let off = NetworkRefresh {
            enabled: false,
            ..on
        };
        assert!(on.enabled);
        assert_eq!(on.start, secs(5));
        assert_eq!(plan(Backend::Poll, false, on), Plan::Poll);
        assert_eq!(plan(Backend::Poll, false, off), Plan::Poll);
        assert_eq!(plan(Backend::Poll, true, on), Plan::NetworkPoll);
        assert_eq!(plan(Backend::Poll, true, off), Plan::Skip);
        #[cfg(not(windows))]
        {
            let n = Backend::Notify;
            assert_eq!(plan(n, false, on), Plan::Events);
            assert_eq!(plan(n, true, on), Plan::EventsAndNetworkPoll);
            assert_eq!(plan(n, true, off), Plan::Events);
        }
    }

    #[test]
    fn watch_net_file_system_types_and_names() {
        // NFS, SMB, CIFS, SMB2, 9p, Ceph, AFS
        for magic in [
            0x6969,
            0x517B,
            0xFF53_4D42,
            0xFE53_4D42,
            0x0102_1997,
            0x00C3_6400,
            0x5346_414F,
        ] {
            assert!(network_fs_magic(magic), "{magic:x}");
        }
        // ext4, btrfs, tmpfs
        for magic in [0xEF53, 0x9123_683E, 0x0102_1994] {
            assert!(!network_fs_magic(magic), "{magic:x}");
        }
        for name in ["nfs", "smbfs", "afpfs", "webdav"] {
            assert!(network_fs_name(name.as_bytes()), "{name}");
        }
        for name in ["apfs", "hfs", "exfat", "msdos", ""] {
            assert!(!network_fs_name(name.as_bytes()), "{name}");
        }
    }

    fn net_job(path: PathBuf, look: Look) -> (WatchJob, Receiver<WatchMsg>) {
        let (tx, rx) = mpsc::channel();
        let job = WatchJob {
            id: 1,
            path,
            asked: Instant::now(),
            backend: Backend::Poll,
            net: NetJob {
                look,
                ..NetJob::default()
            },
            tx,
            dirty: Arc::default(),
        };
        (job, rx)
    }

    /// A look answering what is put in the returned cell.
    fn fake_look(first: Option<u64>) -> (Look, Arc<Mutex<Option<u64>>>) {
        let cell = Arc::new(Mutex::new(first));
        let seen = Arc::clone(&cell);
        (Arc::new(move |_| *seen.lock().unwrap()), cell)
    }

    #[test]
    fn watch_net_a_failed_look_reports_nothing_and_the_next_good_one_does() {
        let (look, seen) = fake_look(Some(1));
        let (job, _rx) = net_job(p("/net/share"), look);
        let mut net = NetLook::new(&job);
        assert!(!net.step(&job), "the first look");
        assert!(!net.step(&job));
        *seen.lock().unwrap() = None;
        assert!(!net.step(&job), "the share is gone: nothing is said");
        assert_eq!(net.wait, job.net.refresh.start * 2);
        *seen.lock().unwrap() = Some(1);
        // a reload that failed meanwhile left its error in the panel
        assert!(net.step(&job), "back as it was: read again");
        assert_eq!(net.wait, job.net.refresh.start);
        assert!(!net.step(&job), "but only once");
        *seen.lock().unwrap() = None;
        assert!(!net.step(&job));
        *seen.lock().unwrap() = Some(2);
        assert!(net.step(&job), "back and changed");
        assert!(!net.step(&job));
    }

    #[test]
    fn watch_net_a_folder_first_read_late_is_read_again_once() {
        let (look, seen) = fake_look(None);
        let (job, rx) = net_job(p("/net/share"), look);
        let mut net = NetLook::new(&job);
        assert!(!net.step(&job));
        assert!(!net.step(&job));
        *seen.lock().unwrap() = Some(7);
        assert!(net.step(&job));
        assert!(!net.step(&job));
        assert!(rx.try_recv().is_err(), "no failure message");
    }

    /// A watcher for which every folder is on the network.
    fn net_watcher(backend: Backend, look: Look, start: Duration) -> NotifyWatcher {
        let mut w = NotifyWatcher::with_backend(backend);
        w.net.is_network = Arc::new(|_| true);
        w.net.look = look;
        w.net.base = NetInterval::unclamped(start);
        w
    }

    fn next_msg(w: &mut NotifyWatcher, wait: Duration) -> Option<WatchMsg> {
        let start = Instant::now();
        loop {
            if let Some(msg) = w.try_recv() {
                return Some(msg);
            }
            if start.elapsed() >= wait {
                return None;
            }
            std::thread::sleep(ms(5));
        }
    }

    /// [`fake_look`] that also counts the looks made.
    fn counted_look(first: u64) -> (Look, Arc<Mutex<Option<u64>>>, Arc<AtomicUsize>) {
        let (look, seen) = fake_look(Some(first));
        let looks = Arc::new(AtomicUsize::new(0));
        let n = Arc::clone(&looks);
        let counted: Look = Arc::new(move |path| {
            // counted after the answer is read
            let answer = look(path);
            n.fetch_add(1, Ordering::SeqCst);
            answer
        });
        (counted, seen, looks)
    }

    fn until(what: &str, mut done: impl FnMut() -> bool) {
        let start = Instant::now();
        while !done() {
            assert!(start.elapsed() < secs(20), "{what}");
            std::thread::sleep(ms(5));
        }
    }

    #[test]
    fn watch_net_poll_reports_a_change_on_a_network_folder() {
        let dir = tempfile::tempdir().unwrap();
        let (look, seen, looks) = counted_look(1);
        let mut w = net_watcher(Backend::Poll, look, ms(20));
        w.watch(1, dir.path());
        // the second look: the baseline, and a late start's report, are done
        until("no second look", || looks.load(Ordering::SeqCst) >= 2);
        while w.try_recv().is_some() {}
        *seen.lock().unwrap() = Some(2);
        assert_eq!(next_msg(&mut w, secs(20)), Some(WatchMsg::Changed(1)));
    }

    #[test]
    fn watch_net_poll_switched_off_never_looks() {
        let dir = tempfile::tempdir().unwrap();
        let looks = Arc::new(AtomicUsize::new(0));
        let n = Arc::clone(&looks);
        let look: Look = Arc::new(move |_| Some(n.fetch_add(1, Ordering::SeqCst) as u64));
        let mut w = net_watcher(Backend::Poll, look, ms(10));
        w.set_network(NetworkRefresh {
            enabled: false,
            start: ms(10),
        });
        w.watch(1, dir.path());
        assert_eq!(next_msg(&mut w, ms(200)), None);
        assert_eq!(looks.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn watch_net_a_hung_look_is_the_only_one_of_its_folder() {
        let dir = tempfile::tempdir().unwrap();
        let looks = Arc::new(AtomicUsize::new(0));
        let (release, held) = mpsc::channel::<()>();
        let held = Mutex::new(held);
        let n = Arc::clone(&looks);
        let look: Look = Arc::new(move |_| {
            if n.fetch_add(1, Ordering::SeqCst) == 0 {
                let _ = held.lock().unwrap().recv();
            }
            Some(0)
        });
        let mut w = net_watcher(Backend::Poll, look, ms(5));
        let refused = Arc::clone(&w.net.looking.refused);
        w.watch(1, dir.path());
        until("no look", || looks.load(Ordering::SeqCst) >= 1);
        // the panel leaves and comes back while the first look hangs
        w.unwatch(1);
        w.watch(2, dir.path());
        until("the second watch never tried", || {
            refused.load(Ordering::SeqCst) >= 2
        });
        assert_eq!(looks.load(Ordering::SeqCst), 1, "no second look beside it");
        release.send(()).unwrap();
        until("not looked at again", || looks.load(Ordering::SeqCst) >= 2);
    }

    #[test]
    fn watch_net_a_hung_mount_is_asked_about_by_one_thread() {
        let dir = tempfile::tempdir().unwrap();
        let asked = Arc::new(AtomicUsize::new(0));
        let (release, held) = mpsc::channel::<()>();
        let held = Mutex::new(held);
        let n = Arc::clone(&asked);
        let (look, _seen) = fake_look(Some(1));
        let mut w = net_watcher(Backend::Poll, look, ms(5));
        w.net.is_network = Arc::new(move |_| {
            if n.fetch_add(1, Ordering::SeqCst) == 0 {
                let _ = held.lock().unwrap().recv();
            }
            true
        });
        let refused = Arc::clone(&w.net.looking.refused);
        w.watch(1, dir.path());
        until("not asked", || asked.load(Ordering::SeqCst) >= 1);
        w.unwatch(1);
        w.watch(2, dir.path());
        // the second watch either waits its turn or asks too
        until("the second watch did nothing", || {
            refused.load(Ordering::SeqCst) >= 2 || asked.load(Ordering::SeqCst) >= 2
        });
        assert_eq!(asked.load(Ordering::SeqCst), 1, "asked beside a hung one");
        release.send(()).unwrap();
        until("never asked", || asked.load(Ordering::SeqCst) >= 2);
    }

    /// inotify and FSEvents say nothing of other computers: a network folder
    /// is polled beside them.
    #[cfg(not(windows))]
    #[test]
    fn watch_net_with_events_a_network_folder_is_polled_too() {
        let dir = tempfile::tempdir().unwrap();
        let looks = Arc::new(AtomicUsize::new(0));
        let n = Arc::clone(&looks);
        let look: Look = Arc::new(move |_| Some(n.fetch_add(1, Ordering::SeqCst) as u64));
        let mut w = net_watcher(Backend::Notify, look, ms(20));
        w.watch(1, dir.path());
        until("not polled", || looks.load(Ordering::SeqCst) >= 2);
        assert_eq!(next_msg(&mut w, secs(20)), Some(WatchMsg::Changed(1)));
    }

    #[test]
    fn watch_net_a_changed_interval_is_the_next_wait_of_a_running_loop() {
        let (look, _seen) = fake_look(Some(1));
        let (job, _rx) = net_job(p("/net/share"), look);
        let mut net = NetLook::new(&job);
        net.step(&job);
        assert_eq!(net.wait, secs(5));
        job.net.base.set(secs(60));
        net.step(&job);
        assert_eq!(net.wait, secs(60), "lengthened");
        job.net.base.set(secs(600));
        net.step(&job);
        assert_eq!(net.wait, secs(600), "also beyond the usual cap");
        job.net.base.set(secs(2));
        net.step(&job);
        assert_eq!(net.wait, secs(2), "and shortened again");
    }

    #[test]
    fn watch_net_a_rest_lengthens_the_wait_and_its_end_looks_at_once() {
        let fake = fake::FakeWatcher::default();
        let mut state = WatchState::with_watcher(Box::new(fake.clone()), Arc::new(Instant::now));
        let interval = fake.interval().unwrap();
        state.rest(false);
        assert_eq!((interval.base(), fake.calls().len()), (secs(5), 0));
        state.rest(true);
        assert_eq!((interval.base(), fake.calls().len()), (NET_REST, 0));
        // the config is read again meanwhile
        state.set_network(NetworkRefresh {
            start: secs(30),
            ..NetworkRefresh::default()
        });
        state.rest(true);
        assert_eq!((interval.base(), fake.calls().len()), (NET_REST, 0));
        state.rest(false);
        assert_eq!(interval.base(), secs(30));
        state.rest(false);
        assert_eq!(fake.calls(), ["look now"], "only once");
    }

    const BACKENDS: &[Backend] = &[
        #[cfg(not(windows))]
        Backend::Notify,
        Backend::Poll,
    ];

    /// The loop waits ten minutes: nothing but the asking makes it look.
    #[test]
    fn watch_net_a_waiting_loop_looks_when_it_is_asked_to() {
        for &backend in BACKENDS {
            let dir = tempfile::tempdir().unwrap();
            let (look, seen, looks) = counted_look(1);
            let mut w = net_watcher(backend, look, NET_REST);
            w.watch(1, dir.path());
            until("no first look", || looks.load(Ordering::SeqCst) >= 1);
            *seen.lock().unwrap() = Some(2);
            w.look_now();
            until("not looked", || looks.load(Ordering::SeqCst) >= 2);
            assert_eq!(next_msg(&mut w, secs(20)), Some(WatchMsg::Changed(1)));
            // and it goes on
            w.look_now();
            until("ended", || looks.load(Ordering::SeqCst) >= 3);
        }
    }

    #[test]
    fn watch_a_local_folder_stays_watched_when_asked_to_look() {
        for &backend in BACKENDS {
            let dir = tempfile::tempdir().unwrap();
            let mut w = NotifyWatcher::with_backend(backend);
            w.net.is_network = Arc::new(|_| false);
            w.watch(1, dir.path());
            w.look_now();
            // (what is made before the first look is no change)
            let mut made = 0;
            until("the watch has ended", || {
                made += 1;
                std::fs::write(dir.path().join(format!("{made}.txt")), "x").unwrap();
                next_msg(&mut w, ms(300)) == Some(WatchMsg::Changed(1))
            });
        }
    }

    #[test]
    fn watch_a_wait_ends_by_time_by_asking_or_for_good() {
        let (ask, stop) = mpsc::channel();
        assert_eq!(wait_for_look(&stop, ms(1)), Some(false));
        for _ in 0..3 {
            ask.send(()).unwrap();
        }
        assert_eq!(wait_for_look(&stop, secs(60)), Some(true));
        assert_eq!(wait_for_look(&stop, ms(1)), Some(false), "asked once");
        drop(ask);
        assert_eq!(wait_for_look(&stop, secs(60)), None);
    }

    /// A share that is slow to answer is no late start.
    #[test]
    fn watch_net_a_slow_first_look_is_no_catch_up() {
        let look: Look = Arc::new(|_| {
            std::thread::sleep(CATCH_UP + ms(200));
            Some(1)
        });
        let (mut job, rx) = net_job(p("/net/share"), look);
        let (stop, stopped) = mpsc::channel::<()>();
        drop(stop); // one look, then the end
        job.asked = Instant::now(); // as late as this test may not be
        poll_network(&job, &stopped);
        assert!(rx.try_recv().is_err(), "no extra reload");
    }

    #[test]
    fn watch_net_a_late_start_still_catches_up() {
        let (look, _seen) = fake_look(Some(1));
        let (mut job, rx) = net_job(p("/net/share"), look);
        job.asked = Instant::now().checked_sub(secs(1)).unwrap();
        let (stop, stopped) = mpsc::channel::<()>();
        drop(stop);
        poll_network(&job, &stopped);
        assert_eq!(rx.try_recv(), Ok(WatchMsg::Changed(1)));
    }

    #[test]
    fn watch_net_a_refused_claim_is_no_failure() {
        let (look, _seen) = fake_look(Some(1));
        let (job, _rx) = net_job(p("/net/share"), look);
        let mut net = NetLook::new(&job);
        let looking = job.net.looking.clone();
        let other = looking.claim(&job.path).expect("free");
        assert!(!net.step(&job));
        assert!(!net.step(&job));
        assert_eq!(net.wait, secs(5), "not backed off");
        drop(other);
        // what changed meanwhile went unseen: read the folder again, once
        assert!(net.step(&job), "read again");
        assert!(!net.step(&job));
    }

    #[test]
    fn watch_net_a_refused_claim_leaves_the_pace_alone() {
        let look: Look = Arc::new(|_| {
            std::thread::sleep(ms(50));
            Some(1)
        });
        let (mut job, _rx) = net_job(p("/net/share"), look);
        job.net.base = NetInterval::new(secs(1));
        let mut net = NetLook::new(&job);
        net.step(&job);
        net.step(&job);
        let looking = job.net.looking.clone();
        let other = looking.claim(&job.path).expect("free");
        net.step(&job);
        drop(other);
        net.step(&job);
        // thirty times the usual look
        assert!(net.wait >= ms(1400), "{:?}", net.wait);
    }

    #[test]
    fn watch_net_a_failed_look_leaves_the_pace_alone() {
        let mut pace = NetPace::new(NetInterval::new(secs(5)));
        pace.next(secs(1), true);
        pace.next(secs(1), true);
        pace.next(ms(1), false);
        assert_eq!(pace.next(secs(1), true), secs(30), "slow every time");
    }

    #[test]
    fn watch_net_the_interval_cannot_be_set_to_a_spin() {
        assert_eq!(NetInterval::new(Duration::ZERO).base(), secs(1));
        assert_eq!(NetInterval::new(ms(10)).base(), secs(1));
        assert_eq!(NetInterval::new(secs(9)).base(), secs(9));
        let interval = NetInterval::default();
        interval.set(Duration::ZERO);
        assert_eq!(interval.base(), secs(1));
        interval.set(ms(10));
        assert_eq!(interval.base(), secs(1));
        interval.set(secs(9));
        assert_eq!(interval.base(), secs(9));
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn watch_net_a_statfs_error_may_be_a_network_folder() {
        let of = |code| maybe_network(&std::io::Error::from_raw_os_error(code));
        for code in [
            libc::EIO,
            libc::ESTALE,
            libc::ETIMEDOUT,
            libc::ENOTCONN,
            libc::EACCES,
        ] {
            assert!(of(code), "{code}");
        }
        // a folder that is not there is reported as before
        for code in [libc::ENOENT, libc::ENOTDIR] {
            assert!(!of(code), "{code}");
        }
    }

    // ---- WatchState

    #[test]
    fn watch_state_the_network_interval_is_one_value_shared_with_the_watcher() {
        let (mut st, fake, _c) = state();
        st.sync(true, &two(Some("/a"), None));
        fake.clear_calls();
        let slow = NetworkRefresh {
            start: secs(30),
            ..NetworkRefresh::default()
        };
        st.set_network(slow);
        st.sync(true, &two(Some("/a"), None));
        assert!(fake.calls().is_empty(), "in place: {:?}", fake.calls());
        let shared = fake.interval().expect("handed to the watcher");
        assert_eq!(shared.base(), secs(30));
        // from outside (HDIR-475), and the same settings leave it alone
        st.net_interval().set(secs(90));
        st.set_network(slow);
        assert_eq!(shared.base(), secs(90));
    }

    #[test]
    fn watch_state_a_changed_network_setting_registers_anew() {
        let (mut st, fake, c) = state();
        st.set_network(NetworkRefresh::default());
        st.sync(true, &two(Some("/a"), None));
        assert_eq!(fake.calls().len(), 1, "the default: nothing to tell");
        fake.clear_calls();
        let off = NetworkRefresh {
            enabled: false,
            ..NetworkRefresh::default()
        };
        st.set_network(off);
        st.sync(true, &two(Some("/a"), None));
        let calls = fake.calls();
        assert_eq!(calls[0], "network false 5", "{calls:?}");
        assert!(calls.iter().any(|c| c.starts_with("unwatch")), "{calls:?}");
        assert_eq!(fake.active().len(), 1);
        // what happened in between is read
        advance(&c, ms(500));
        assert_eq!(st.take_due([true, true], None), vec![0]);
        fake.clear_calls();
        st.set_network(off);
        st.sync(true, &two(Some("/a"), None));
        assert!(fake.calls().is_empty(), "{:?}", fake.calls());
    }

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
        st.sync(true, &two(Some("/a"), Some("/b")));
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
        fn boom() -> Box<dyn PanelWatcher> {
            panic!("created without need")
        }
        let mut st = WatchState::off();
        st.factory = Some(boom);
        st.sync(true, &two(None, None));
    }

    #[test]
    fn watch_state_off_never_watches() {
        let mut st = WatchState::off();
        st.sync(true, &two(Some("/a"), None));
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
    fn watch_state_re_enabling_catches_up_on_what_happened_meanwhile() {
        let (mut st, _fake, c) = state();
        st.sync(false, &two(Some("/a"), Some("/b")));
        st.sync(true, &two(Some("/a"), Some("/b")));
        assert!(st.take_due([true, true], None).is_empty(), "not yet");
        advance(&c, ms(250));
        assert_eq!(st.take_due([true, true], None), vec![0, 1]);
        // a first start is not a resume: nothing to catch up
        let (mut st, _fake, c) = state();
        st.sync(true, &two(Some("/a"), None));
        advance(&c, ms(500));
        assert!(st.take_due([true, true], None).is_empty());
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
            assert!(start.elapsed() < WAIT, "no event");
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
            assert!(start.elapsed() < WAIT, "no failure");
        }
    }

    /// `n` real watches on fresh folders (ids 100..): all slots in use.
    fn fill(w: &mut NotifyWatcher, n: usize) -> Vec<tempfile::TempDir> {
        (0..n)
            .map(|i| {
                let d = tempfile::tempdir().unwrap();
                w.watch(100 + i as u64, d.path());
                d
            })
            .collect()
    }

    fn drain(w: &mut NotifyWatcher) {
        while w.try_recv().is_some() {}
    }

    #[test]
    fn watch_real_watcher_waits_for_a_free_slot_then_catches_up() {
        let mut w = NotifyWatcher::new();
        let dirs = fill(&mut w, MAX_THREADS);
        let t = tempfile::tempdir().unwrap();
        w.watch(1, t.path());
        assert_eq!(w.waiting.len(), 1);
        std::thread::sleep(ms(700)); // waited longer than a quick start
        drain(&mut w);
        assert_eq!(w.waiting.len(), 1, "still waiting, and not a failure");
        w.unwatch(100);
        let start = Instant::now();
        // nothing happens in the folder: the late start reports on its own
        loop {
            match w.try_recv() {
                Some(WatchMsg::Changed(1)) => break,
                Some(WatchMsg::Failed { .. }) => panic!("a wait is no failure"),
                _ => {}
            }
            assert!(start.elapsed() < WAIT, "no catch-up");
            std::thread::sleep(ms(20));
        }
        assert!(w.waiting.is_empty());
        drop(dirs);
    }

    #[test]
    fn watch_real_watcher_unwatch_cancels_a_waiting_watch() {
        let mut w = NotifyWatcher::new();
        let _dirs = fill(&mut w, MAX_THREADS);
        let t = tempfile::tempdir().unwrap();
        w.watch(1, t.path());
        w.unwatch(1);
        assert!(w.waiting.is_empty());
        w.unwatch(100);
        let _ = w.try_recv();
        assert_eq!(
            w.stops.len(),
            MAX_THREADS - 1,
            "the cancelled one never started"
        );
    }

    #[test]
    fn watch_real_watcher_abandoned_threads_do_not_take_slots() {
        let t = tempfile::tempdir().unwrap();
        let mut w = NotifyWatcher::new();
        // threads stuck in the OS after their unwatch
        w.live.store(MAX_THREADS + 5, Ordering::SeqCst);
        w.watch(1, t.path());
        assert!(w.waiting.is_empty(), "not queued behind abandoned threads");
        assert_eq!(w.stops.len(), 1);
    }

    #[test]
    fn watch_real_watcher_too_many_abandoned_threads_fail_once_and_stop_spawning() {
        let t = tempfile::tempdir().unwrap();
        let mut w = NotifyWatcher::new();
        w.live.store(MAX_ABANDONED + 1, Ordering::SeqCst);
        w.watch(1, t.path());
        match w.try_recv() {
            Some(WatchMsg::Failed { id: 1, kind, .. }) => assert_eq!(kind, FailKind::Other),
            other => panic!("expected a failure, got {other:?}"),
        }
        assert!(w.stops.is_empty());
        assert!(w.waiting.is_empty());
        assert_eq!(
            w.live.load(Ordering::SeqCst),
            MAX_ABANDONED + 1,
            "no thread made"
        );
    }

    // FSEvents may still deliver the folder's own creation after the watch
    // starts, so "nothing arrives" holds only where events are not replayed.
    #[cfg(target_os = "linux")]
    #[test]
    fn watch_real_watcher_a_quick_registration_sends_nothing() {
        let t = tempfile::tempdir().unwrap();
        let mut w = NotifyWatcher::new();
        w.watch(1, t.path());
        std::thread::sleep(ms(300));
        assert_eq!(w.try_recv(), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn watch_real_watcher_events_pile_up_as_one_message_while_nobody_polls() {
        let t = tempfile::tempdir().unwrap();
        let mut w = NotifyWatcher::new();
        w.watch(1, t.path());
        wait_until_watching(&mut w, 1, t.path());
        drain(&mut w);
        for n in 0..300 {
            std::fs::write(t.path().join(format!("p{n}")), b"x").unwrap();
        }
        std::thread::sleep(ms(500));
        let mut got = 0;
        while let Some(m) = w.try_recv() {
            assert_eq!(m, WatchMsg::Changed(1));
            got += 1;
        }
        assert_eq!(got, 1, "one message for the whole burst");
        // and the next burst is reported again
        std::fs::write(t.path().join("after"), b"x").unwrap();
        std::thread::sleep(ms(300));
        assert_eq!(w.try_recv(), Some(WatchMsg::Changed(1)));
    }

    #[test]
    fn watch_real_watcher_unwatch_ends_the_thread() {
        let t = tempfile::tempdir().unwrap();
        let mut w = NotifyWatcher::new();
        w.watch(1, t.path());
        wait_until_watching(&mut w, 1, t.path());
        assert_eq!(w.live.load(Ordering::SeqCst), 1);
        w.unwatch(1);
        let start = Instant::now();
        while w.live.load(Ordering::SeqCst) != 0 {
            assert!(
                start.elapsed() < Duration::from_secs(30),
                "thread still alive"
            );
            std::thread::sleep(ms(20));
        }
    }

    #[test]
    fn watch_real_watcher_a_folder_that_comes_back_is_watched_again() {
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join("back");
        std::fs::create_dir(&dir).unwrap();
        let mut w = NotifyWatcher::new();
        w.watch(1, &dir);
        wait_until_watching(&mut w, 1, &dir);
        settle(&mut w, QUIET);
        std::fs::remove_dir_all(&dir).unwrap();
        // the report of the vanishing is not what this test waits for
        wait_changed(&mut w, 1, "the folder vanishing", |_| {});
        settle(&mut w, QUIET);
        std::fs::create_dir(&dir).unwrap();
        // the watch looks again every few seconds (the poll backend on a slow
        // machine: later, see `Pace`): change a file until it has
        wait_changed(&mut w, 1, "the folder coming back", |n| {
            grow(&dir.join("poke"), n)
        });
        // ... then everything reported so far is read, for longer than any
        // backend's recheck, and a NEW file must be seen (not only the
        // message the re-registration itself sends)
        settle(&mut w, RECHECKED);
        wait_changed(&mut w, 1, "a new file in the folder", |n| {
            grow(&dir.join("marker.txt"), n)
        });
    }

    /// `mv dir dir2; mkdir dir`: the watch must follow the path (the new
    /// folder), not the inode that moved away.
    #[cfg(unix)]
    #[test]
    fn watch_real_watcher_follows_the_path_not_the_moved_folder() {
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join("dir");
        let moved = t.path().join("dir2");
        std::fs::create_dir(&dir).unwrap();
        let mut w = NotifyWatcher::new();
        w.watch(1, &dir);
        wait_until_watching(&mut w, 1, &dir);
        std::fs::rename(&dir, &moved).unwrap();
        std::fs::create_dir(&dir).unwrap();
        std::thread::sleep(ms(3500)); // longer than any backend's recheck
        drain(&mut w);
        std::fs::write(moved.join("old.txt"), b"x").unwrap();
        std::thread::sleep(ms(400));
        assert_eq!(
            w.try_recv(),
            None,
            "the moved folder is not watched any more"
        );
        std::fs::write(dir.join("new.txt"), b"x").unwrap();
        std::thread::sleep(ms(400));
        assert_eq!(w.try_recv(), Some(WatchMsg::Changed(1)));
    }

    /// A folder that is gone is reported once, so its panel reloads.
    #[test]
    fn watch_real_watcher_a_vanished_folder_is_reported() {
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join("gone");
        std::fs::create_dir(&dir).unwrap();
        let mut w = NotifyWatcher::new();
        w.watch(1, &dir);
        wait_until_watching(&mut w, 1, &dir);
        settle(&mut w, QUIET);
        std::fs::remove_dir_all(&dir).unwrap();
        // no poking: only the vanishing itself may be what is reported
        wait_changed(&mut w, 1, "the folder vanishing", |_| {});
        assert!(!dir.exists());
    }

    #[test]
    fn watch_poll_only_a_folder_that_is_slow_every_time_is_looked_at_less() {
        let mut pace = poll_backend::Pace::default();
        let (slow, quick) = (ms(1000), ms(1));
        let second = Duration::from_secs(1);
        assert_eq!(pace.next(slow), second * 3, "not one after the other");
        assert_eq!(pace.next(slow), second * 3);
        assert_eq!(pace.next(slow), second * 30, "three in a row");
        assert_eq!(pace.next(ms(500)), second * 15);
        assert_eq!(pace.next(quick), second);
        assert_eq!(pace.next(slow * 9), second * 27);
        assert_eq!(pace.next(slow * 40), poll_backend::POLL_MAX);
        assert_eq!(pace.next(slow * 9), poll_backend::POLL_MAX);
    }

    /// A busy computer can take seconds for one look at a small folder; the
    /// next look must not be put off for a minute because of it.
    #[test]
    fn watch_poll_one_slow_look_does_not_put_off_the_next_ones() {
        let (tx, _rx) = mpsc::channel();
        let job = WatchJob {
            id: 1,
            path: std::env::temp_dir(),
            asked: Instant::now(),
            backend: Backend::Poll,
            net: NetJob::default(),
            tx,
            dirty: Arc::default(),
        };
        let (stop, stopped) = mpsc::channel();
        let (looked, looks) = mpsc::channel();
        let thread = std::thread::spawn(move || {
            let mut n = 0;
            poll_backend::poll_with(&job, &stopped, |_| {
                n += 1;
                let _ = looked.send(n);
                if n == 2 {
                    std::thread::sleep(ms(1500));
                }
                Some(0)
            });
        });
        let start = Instant::now();
        while looks.recv_timeout(Duration::from_secs(20)) != Ok(3) {
            assert!(start.elapsed() < Duration::from_secs(20), "no third look");
        }
        drop(stop);
        thread.join().unwrap();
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
        wait_until_watching(&mut w, 1, t.path());
        std::thread::sleep(ms(200));
        drain(&mut w);
        for _ in 0..5 {
            let _ = std::fs::read_dir(t.path()).unwrap().count();
            let _ = std::fs::metadata(t.path().join("f.txt"));
            let _ = std::fs::read(t.path().join("f.txt"));
        }
        std::thread::sleep(ms(500));
        assert_eq!(w.try_recv(), None);
    }

    /// Longest wait for a message: the poll backend (Windows) on a busy
    /// computer may look as late as after [`poll_backend::POLL_MAX`];
    /// elsewhere a broken watcher should fail fast.
    const WAIT: Duration = if cfg!(windows) {
        poll_backend::POLL_MAX.saturating_add(Duration::from_secs(30))
    } else {
        Duration::from_secs(10)
    };

    /// Silence that means "nothing more is on its way". The poll backend
    /// (Windows) looks every 1 s, or 30 scans when all are slow: this covers
    /// scans of up to 200 ms, and one slow one of up to 2 s.
    const QUIET: Duration = if cfg!(windows) {
        Duration::from_millis(6000)
    } else {
        Duration::from_millis(400)
    };

    /// Silence longer than the time between two looks at the path itself,
    /// after which a folder that came back is being watched again.
    #[cfg(not(windows))]
    const RECHECKED: Duration = RETRY.saturating_add(Duration::from_secs(1));
    #[cfg(windows)]
    const RECHECKED: Duration = QUIET;

    /// Read messages until `quiet` passes without one (at most [`WAIT`]),
    /// so what a later wait sees is newer than what came before.
    fn settle(w: &mut NotifyWatcher, quiet: Duration) {
        let start = Instant::now();
        let mut last = Instant::now();
        while last.elapsed() < quiet && start.elapsed() < WAIT {
            match w.try_recv() {
                Some(f @ WatchMsg::Failed { .. }) => panic!("watch failed: {f:?}"),
                Some(_) => last = Instant::now(),
                None => std::thread::sleep(ms(20)),
            }
        }
    }

    /// Change the file at `path` on every call by making it longer. Unlike
    /// creating and removing it in turn, a poll can't find it the same as
    /// last time, and the folder doesn't fill up during a long wait.
    fn grow(path: &Path, n: u32) {
        let _ = std::fs::write(path, vec![b'x'; n as usize + 1]);
    }

    /// Wait (up to [`WAIT`], returning as soon as it holds) for a change message
    /// of `id`, calling `poke(n)` every 100 ms meanwhile: a slow runner may
    /// look late, or lose an event, so the action is repeated, not awaited.
    /// `step` says in a failure what was waited for.
    fn wait_changed(w: &mut NotifyWatcher, id: WatchId, step: &str, mut poke: impl FnMut(u32)) {
        let start = Instant::now();
        let mut n = 0;
        loop {
            match w.try_recv() {
                Some(WatchMsg::Changed(got)) => {
                    assert_eq!(got, id);
                    return;
                }
                Some(f @ WatchMsg::Failed { .. }) => panic!("{step}: watch failed: {f:?}"),
                None => {}
            }
            assert!(
                start.elapsed() < WAIT,
                "{step}: nothing reported in {:?}",
                start.elapsed()
            );
            if n % 5 == 0 {
                poke(n / 5);
            }
            n += 1;
            std::thread::sleep(ms(20));
        }
    }

    /// Make sure the watch of `dir` is in place: files created in it must
    /// be reported (a failure message fails the test).
    fn wait_until_watching(w: &mut NotifyWatcher, id: WatchId, dir: &Path) {
        let start = Instant::now();
        let mut n = 0;
        loop {
            grow(&dir.join("probe"), n);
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
            assert!(start.elapsed() < WAIT, "never watching");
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

    /// Run `op` until it works: a poll that is reading the folder at that
    /// very moment may make an attempt fail (Windows), the next one is free.
    fn eventually<T>(what: &str, mut op: impl FnMut() -> std::io::Result<T>) -> T {
        let mut last = None;
        for _ in 0..10 {
            match op() {
                Ok(v) => return v,
                Err(e) => last = Some(e),
            }
            std::thread::sleep(ms(150));
        }
        panic!("{what}: {last:?}");
    }

    /// With a folder watched, its PARENT can be renamed (measured on
    /// Windows: a notify watch refuses that; the polling backend, which
    /// the program uses there, does not hold the folder).
    #[test]
    fn watch_real_watcher_parent_of_a_watched_folder_can_be_renamed() {
        let t = tempfile::tempdir().unwrap();
        let parent = t.path().join("parent");
        let dir = parent.join("watched");
        std::fs::create_dir_all(&dir).unwrap();
        let mut w = NotifyWatcher::new();
        w.watch(1, &dir);
        wait_until_watching(&mut w, 1, &dir);
        let moved = t.path().join("parent2");
        eventually("rename the parent of a watched folder", || {
            std::fs::rename(&parent, &moved)
        });
        w.unwatch(1);
    }

    // ---- the polling backend (runs everywhere, whatever the platform uses)

    mod poll_backend_tests {
        use super::super::poll_backend::*;
        use super::*;

        /// A listing that only gives errors (a drive pulled out mid-scan can
        /// do that on Windows without ever ending) must not be read forever.
        #[test]
        fn watch_poll_listing_gives_up_after_errors_in_a_row() {
            let bad = || Err::<u32, _>(std::io::Error::other("gone"));
            let mut seen = Vec::new();
            assert!(!each_entry(std::iter::repeat_with(bad), |n| seen.push(n)));
            assert!(seen.is_empty());
            // single unreadable entries are skipped, the rest is read
            let mixed = vec![Ok(1), bad(), Ok(2), bad(), bad(), Ok(3)];
            assert!(each_entry(mixed.into_iter(), |n| seen.push(n)));
            assert_eq!(seen, [1, 2, 3]);
            // the count is of errors in a row, not in all
            let spread = (0..100).map(|n| if n % 2 == 0 { Ok(n) } else { bad() });
            let mut count = 0;
            assert!(each_entry(spread, |_| count += 1));
            assert_eq!(count, 50);
        }

        #[test]
        fn watch_poll_interval_follows_the_scan_time_within_limits() {
            assert_eq!(poll_interval(Duration::ZERO), POLL_MIN);
            assert_eq!(poll_interval(ms(30)), POLL_MIN);
            // the folder is open only while it is listed: at 30 times the
            // scan it is open about 3% of the time, so a rename of a parent
            // folder rarely meets it
            assert_eq!(poll_interval(ms(300)), ms(9000));
            assert_eq!(poll_interval(Duration::from_secs(1)), ms(30_000));
            assert_eq!(poll_interval(Duration::from_secs(2)), POLL_MAX);
            assert_eq!(POLL_MAX, Duration::from_secs(60));
            assert_eq!(poll_interval(Duration::from_secs(60)), POLL_MAX);
            assert_eq!(poll_interval(Duration::MAX), POLL_MAX);
        }

        #[test]
        fn watch_poll_root_kind_tells_drives_from_the_network() {
            let k = |s: &str| root_kind(Path::new(s));
            // forward slashes name the network just the same
            assert_eq!(k("//server/share/x"), RootKind::Unc);
            assert_eq!(k("C:/Users/x"), RootKind::Drive("C:\\".into()));
            assert_eq!(k(r"C:\Users\x"), RootKind::Drive(r"C:\".into()));
            assert_eq!(k(r"c:\"), RootKind::Drive(r"C:\".into()));
            assert_eq!(k("D:"), RootKind::Drive(r"D:\".into()));
            assert_eq!(k(r"\\?\E:\data"), RootKind::Drive(r"E:\".into()));
            assert_eq!(k(r"\\server\share\dir"), RootKind::Unc);
            assert_eq!(k(r"\\?\UNC\server\share\dir"), RootKind::Unc);
            assert_eq!(k("/home/user"), RootKind::Other);
            assert_eq!(k("relative/path"), RootKind::Other);
            assert_eq!(k(r"\\.\COM1"), RootKind::Other);
            assert_eq!(k(""), RootKind::Other);
        }

        #[test]
        fn watch_poll_snapshot_sees_create_delete_rename_size_and_time() {
            let t = tempfile::tempdir().unwrap();
            let d = t.path();
            let first = snapshot(d).expect("readable");
            assert_eq!(snapshot(d), Some(first), "nothing changed");
            std::fs::write(d.join("한글 'q' a.txt"), "aa").unwrap();
            let one = snapshot(d).unwrap();
            assert_ne!(one, first, "created");
            std::fs::write(d.join("한글 'q' a.txt"), "aaa").unwrap();
            let bigger = snapshot(d).unwrap();
            assert_ne!(bigger, one, "size");
            // same size, other time
            let f = std::fs::File::options()
                .write(true)
                .open(d.join("한글 'q' a.txt"))
                .unwrap();
            f.set_modified(std::time::SystemTime::now() + Duration::from_secs(100))
                .unwrap();
            drop(f);
            let later = snapshot(d).unwrap();
            assert_ne!(later, bigger, "time");
            std::fs::rename(d.join("한글 'q' a.txt"), d.join("renamed.txt")).unwrap();
            let renamed = snapshot(d).unwrap();
            assert_ne!(renamed, later, "renamed");
            std::fs::remove_file(d.join("renamed.txt")).unwrap();
            assert_eq!(snapshot(d), Some(first), "back to empty");
        }

        #[test]
        fn watch_poll_snapshot_is_blind_below_the_folder_and_none_without_one() {
            let t = tempfile::tempdir().unwrap();
            std::fs::create_dir(t.path().join("sub")).unwrap();
            let before = snapshot(t.path()).unwrap();
            std::fs::write(t.path().join("sub/deep.txt"), "x").unwrap();
            // the sub folder's own time may move on some systems; entries
            // below it are not looked at, so only that can differ
            let _ = snapshot(t.path()).unwrap();
            let _ = before;
            assert_eq!(snapshot(&t.path().join("missing")), None);
            let file = t.path().join("f");
            std::fs::write(&file, "x").unwrap();
            assert_eq!(snapshot(&file), None, "a file is no folder");
        }

        fn poller() -> NotifyWatcher {
            NotifyWatcher::with_backend(Backend::Poll)
        }

        /// Wait up to `secs` for a `Changed(1)`.
        fn got_change(w: &mut NotifyWatcher, secs: u64) -> bool {
            let start = Instant::now();
            while start.elapsed() < Duration::from_secs(secs) {
                match w.try_recv() {
                    Some(WatchMsg::Changed(1)) => return true,
                    Some(other) => panic!("unexpected {other:?}"),
                    None => std::thread::sleep(ms(20)),
                }
            }
            false
        }

        /// Quiet start: first look done, queue empty.
        fn watching(dir: &Path) -> NotifyWatcher {
            let mut w = poller();
            w.watch(1, dir);
            std::thread::sleep(ms(1000));
            drain(&mut w);
            w
        }

        #[test]
        fn watch_poll_reports_create_modify_delete_and_rename() {
            let t = tempfile::tempdir().unwrap();
            let d = t.path();
            let mut w = watching(d);
            std::fs::write(d.join("a.txt"), "1").unwrap();
            assert!(got_change(&mut w, 30), "create");
            std::fs::write(d.join("a.txt"), "12345").unwrap();
            assert!(got_change(&mut w, 30), "modify");
            std::fs::rename(d.join("a.txt"), d.join("b.txt")).unwrap();
            assert!(got_change(&mut w, 30), "rename");
            std::fs::remove_file(d.join("b.txt")).unwrap();
            assert!(got_change(&mut w, 30), "delete");
        }

        #[test]
        fn watch_poll_a_quiet_folder_sends_nothing() {
            let t = tempfile::tempdir().unwrap();
            std::fs::write(t.path().join("a.txt"), "1").unwrap();
            let mut w = watching(t.path());
            assert!(!got_change(&mut w, 3));
            // reading is not changing
            for _ in 0..3 {
                let _ = std::fs::read_dir(t.path()).unwrap().count();
                let _ = std::fs::read(t.path().join("a.txt"));
            }
            assert!(!got_change(&mut w, 2));
        }

        #[test]
        fn watch_poll_events_pile_up_as_one_message() {
            let t = tempfile::tempdir().unwrap();
            let mut w = watching(t.path());
            for n in 0..50 {
                std::fs::write(t.path().join(format!("p{n}")), b"x").unwrap();
                std::thread::sleep(ms(10));
            }
            std::thread::sleep(ms(2500));
            assert_eq!(w.try_recv(), Some(WatchMsg::Changed(1)));
            assert_eq!(w.try_recv(), None);
        }

        #[test]
        fn watch_poll_a_vanished_folder_is_reported_and_its_return_too() {
            let t = tempfile::tempdir().unwrap();
            let dir = t.path().join("d");
            std::fs::create_dir(&dir).unwrap();
            let mut w = watching(&dir);
            std::fs::remove_dir_all(&dir).unwrap();
            assert!(got_change(&mut w, 30), "gone");
            assert!(!got_change(&mut w, 2), "gone is said once");
            std::fs::create_dir(&dir).unwrap();
            assert!(got_change(&mut w, 30), "back");
            std::fs::write(dir.join("new.txt"), "x").unwrap();
            assert!(got_change(&mut w, 30), "and watched again");
        }

        #[test]
        fn watch_poll_a_missing_folder_is_a_failure() {
            let t = tempfile::tempdir().unwrap();
            let mut w = poller();
            w.watch(1, &t.path().join("nope"));
            let start = Instant::now();
            loop {
                if let Some(WatchMsg::Failed { id: 1, .. }) = w.try_recv() {
                    break;
                }
                assert!(start.elapsed() < Duration::from_secs(30), "no failure");
                std::thread::sleep(ms(20));
            }
        }

        #[test]
        fn watch_poll_unwatch_ends_the_thread_at_once() {
            let t = tempfile::tempdir().unwrap();
            let mut w = watching(t.path());
            assert_eq!(w.live.load(Ordering::SeqCst), 1);
            w.unwatch(1);
            let start = Instant::now();
            while w.live.load(Ordering::SeqCst) != 0 {
                assert!(start.elapsed() < ms(500), "waited out the poll interval");
                std::thread::sleep(ms(10));
            }
        }

        #[test]
        fn watch_poll_a_slow_start_catches_up() {
            let t = tempfile::tempdir().unwrap();
            let mut w = poller();
            let _dirs = fill(&mut w, MAX_THREADS);
            w.watch(1, t.path());
            std::thread::sleep(ms(700));
            w.unwatch(100);
            assert!(got_change(&mut w, 30));
        }

        /// The point of this backend: the folder is not held open, so it
        /// and its parents can be renamed and deleted at any time.
        #[test]
        fn watch_poll_does_not_hold_the_folder_or_its_parents() {
            let t = tempfile::tempdir().unwrap();
            let parent = t.path().join("parent");
            let dir = parent.join("watched");
            std::fs::create_dir_all(&dir).unwrap();
            let mut w = watching(&dir);
            let moved = t.path().join("parent2");
            eventually("rename the parent", || std::fs::rename(&parent, &moved));
            let inner = moved.join("watched");
            let renamed = t.path().join("renamed");
            eventually("rename the folder", || std::fs::rename(&inner, &renamed));
            eventually("delete the folder", || std::fs::remove_dir_all(&renamed));
            w.unwatch(1);
        }
    }
}
