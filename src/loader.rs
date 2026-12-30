//! Background directory loading: keeps blocking `read_dir` + metadata off the UI thread.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};

use crate::owner::{OwnerName, OwnerNames};
use crate::panel::Listed;
use crate::vfs::{LocalVfs, Vfs};

/// Global cap on concurrent reader threads.
pub const MAX_READERS: usize = 4;

/// What a folder holds, or an error message.
pub type Listing = Result<Listed, String>;

/// Reads one directory; replaceable so tests can slow it down deterministically.
pub type Reader = Arc<dyn Fn(&Path, bool) -> Listing + Send + Sync>;

/// `(available, total)` bytes of the filesystem holding a folder;
/// replaceable so tests can make it hang.
pub type SpaceFn = Arc<dyn Fn(&Path) -> Option<(u64, u64)> + Send + Sync>;

#[derive(Debug)]
pub struct LoadResult {
    pub id: u64,
    pub dir: PathBuf,
    pub result: Listing,
    /// The order the listing was put in (on the worker, not the UI thread).
    pub sorted: crate::panel::Sort,
    /// The read failed although the folder is there, or may be (no
    /// permission, a drive that does not answer). A file in its place is no
    /// folder. Local folders only.
    pub still_there: bool,
}

/// The disk space of a local folder that was listed (load `id` of panel
/// `key`), sent after its listing: a slow filesystem query never holds the
/// listing up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpaceResult {
    pub key: usize,
    pub id: u64,
    pub dir: PathBuf,
    pub space: Option<(u64, u64)>,
}

struct Req {
    id: u64,
    dir: PathBuf,
    hidden: bool,
    /// Where to read; `None` = the loader's default reader (local).
    vfs: Option<Arc<dyn Vfs>>,
    /// [`Vfs::source_key`] of `vfs` (0 = local).
    source: usize,
    sort: crate::panel::Sort,
}

#[derive(Default)]
struct Slot {
    in_flight: bool,
    /// Source of the in-flight read.
    source: usize,
    /// Bumped whenever a read starts; a read whose epoch is stale was
    /// abandoned (the panel moved elsewhere) and its result is dropped.
    epoch: u64,
    /// Latest request waiting for the in-flight read; older ones are dropped.
    pending: Option<Req>,
    /// How this panel's listings are ordered.
    sort: crate::panel::Sort,
}

#[derive(Default)]
struct State {
    slots: HashMap<usize, Slot>,
    running: usize,
}

struct Inner {
    reader: Reader,
    /// Ask for owner names in local listings (some column set shows them).
    want_owner: AtomicBool,
    owners: OwnerNames,
    tx: Sender<LoadResult>,
    state: Mutex<State>,
    /// Space queries for the one space worker.
    space_tx: Sender<(usize, u64, PathBuf)>,
}

/// Reads directories off the UI thread: per key (panel) at most one read is in
/// flight plus one pending (latest wins), and at most [`MAX_READERS`] overall.
pub struct Loader {
    inner: Arc<Inner>,
    rx: Mutex<Receiver<LoadResult>>,
    space_rx: Mutex<Receiver<SpaceResult>>,
}

impl Default for Loader {
    fn default() -> Self {
        Self::with_reader(Arc::new(|d, h| LocalVfs.list(d, h)))
    }
}

impl Loader {
    pub fn with_reader(reader: Reader) -> Self {
        Self::with_readers(reader, Arc::new(crate::platform::disk_space))
    }

    /// [`Loader::with_reader`] with the disk space query too.
    pub fn with_readers(reader: Reader, space: SpaceFn) -> Self {
        let (tx, rx) = channel();
        let (space_tx, queries) = channel::<(usize, u64, PathBuf)>();
        let (done_tx, space_rx) = channel();
        // One worker for every space query: one that hangs (a dead NFS
        // mount) stalls only the space shown, never a listing or a thread
        // per load. Only each panel's newest query is answered.
        std::thread::spawn(move || {
            while let Ok(first) = queries.recv() {
                let mut latest: Vec<(usize, u64, PathBuf)> = vec![first];
                for q in queries.try_iter() {
                    latest.retain(|l| l.0 != q.0);
                    latest.push(q);
                }
                for (key, id, dir) in latest {
                    let space = space(&dir);
                    if done_tx
                        .send(SpaceResult {
                            key,
                            id,
                            dir,
                            space,
                        })
                        .is_err()
                    {
                        return;
                    }
                }
            }
        });
        Self {
            inner: Arc::new(Inner {
                reader,
                want_owner: AtomicBool::new(false),
                owners: OwnerNames::default(),
                tx,
                state: Mutex::new(State::default()),
                space_tx,
            }),
            rx: Mutex::new(rx),
            space_rx: Mutex::new(space_rx),
        }
    }

    /// Replace the uid-to-name lookup (before any request).
    pub fn with_owner_lookup(mut self, f: crate::owner::Lookup) -> Self {
        let inner = Arc::get_mut(&mut self.inner);
        debug_assert!(inner.is_some(), "set the lookup before any request");
        if let Some(inner) = inner {
            inner.owners = OwnerNames::new(f);
        }
        self
    }

    /// The owner names that listings share.
    pub fn owners(&self) -> &OwnerNames {
        &self.inner.owners
    }

    /// Ask for owner names in later local listings (off by default: a
    /// directory service may have much to do for them). A listing does not
    /// wait for them.
    pub fn set_want_owner(&self, on: bool) {
        self.inner.want_owner.store(on, Ordering::Relaxed);
    }

    pub fn wants_owner(&self) -> bool {
        self.inner.want_owner.load(Ordering::Relaxed)
    }

    /// Disk space answers that arrived (see [`SpaceResult`]).
    pub fn try_spaces(&self) -> Vec<SpaceResult> {
        let Ok(rx) = self.space_rx.lock() else {
            return Vec::new();
        };
        rx.try_iter().collect()
    }

    /// Queue loading `dir` for panel `key`; the result is tagged with `id`. A
    /// pending request of the same key that has not started yet is replaced.
    pub fn request(&self, key: usize, id: u64, dir: PathBuf, show_hidden: bool) {
        self.request_vfs(key, id, dir, show_hidden, None);
    }

    /// Like [`Loader::request`], but reads through `vfs` when given.
    pub fn request_vfs(
        &self,
        key: usize,
        id: u64,
        dir: PathBuf,
        show_hidden: bool,
        vfs: Option<Arc<dyn Vfs>>,
    ) {
        if let Ok(mut st) = self.inner.state.lock() {
            let source = vfs.as_ref().map_or(0, |v| v.source_key());
            let slot = st.slots.entry(key).or_default();
            slot.pending = Some(Req {
                id,
                dir,
                hidden: show_hidden,
                vfs,
                source,
                sort: slot.sort,
            });
        }
        pump(&self.inner);
    }

    /// Order panel `key`'s listings by `sort` from its next request on.
    pub fn set_sort(&self, key: usize, sort: crate::panel::Sort) {
        if let Ok(mut st) = self.inner.state.lock() {
            st.slots.entry(key).or_default().sort = sort;
        }
    }

    /// Collect all finished results without blocking.
    pub fn try_results(&self) -> Vec<LoadResult> {
        let Ok(rx) = self.rx.lock() else {
            return Vec::new();
        };
        rx.try_iter().collect()
    }
}

/// Start pending requests while reader slots are free. A pending request for
/// another source than the in-flight read (e.g. `:local` while a remote
/// listing hangs) abandons that read instead of waiting for it.
fn pump(inner: &Arc<Inner>) {
    let mut to_run = Vec::new();
    if let Ok(mut guard) = inner.state.lock() {
        let st = &mut *guard;
        let keys: Vec<usize> = st.slots.keys().copied().collect();
        for key in keys {
            let slot = st.slots.get_mut(&key).expect("key just listed");
            let Some(source) = slot.pending.as_ref().map(|r| r.source) else {
                continue;
            };
            let abandon = slot.in_flight && slot.source != source;
            if slot.in_flight && !abandon {
                continue;
            }
            if st.running >= MAX_READERS && !abandon {
                continue;
            }
            let req = slot.pending.take().expect("checked above");
            if abandon {
                st.running = st.running.saturating_sub(1);
            }
            slot.in_flight = true;
            slot.source = source;
            slot.epoch += 1;
            let epoch = slot.epoch;
            st.running += 1;
            to_run.push((key, epoch, req));
        }
    }
    for (key, epoch, req) in to_run {
        let inner = Arc::clone(inner);
        std::thread::spawn(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let mut listing = match &req.vfs {
                    Some(vfs) => vfs.list(&req.dir, req.hidden),
                    None => (inner.reader)(&req.dir, req.hidden),
                };
                if req.source == 0
                    && inner.want_owner.load(Ordering::Relaxed)
                    && let Ok(Listed { entries, .. }) = listing.as_mut()
                {
                    let mut seen: HashMap<u32, OwnerName> = HashMap::new();
                    for e in entries.iter_mut() {
                        if let Some(uid) = e.extra.uid {
                            let name = seen.entry(uid).or_insert_with(|| inner.owners.of(uid));
                            e.extra.owner = Some(name.clone());
                        }
                    }
                }
                // listings come by name already
                if let Ok(Listed { entries, .. }) = listing.as_mut()
                    && req.sort != crate::panel::Sort::default()
                {
                    crate::panel::sort_entries(entries, req.sort);
                }
                listing
            }))
            .unwrap_or_else(|_| {
                Err(crate::i18n::t("디렉터리 읽기 실패", "Failed to read directory").to_string())
            });
            let local_ok = req.source == 0 && result.is_ok();
            let still_there = req.source == 0
                && result.is_err()
                && !crate::platform::no_folder(&crate::platform::exact(&req.dir));
            if let Ok(mut st) = inner.state.lock() {
                let current = st.slots.get(&key).is_some_and(|s| s.epoch == epoch);
                if !current {
                    return; // abandoned: its reader slot was already released
                }
                st.running = st.running.saturating_sub(1);
                if let Some(slot) = st.slots.get_mut(&key) {
                    slot.in_flight = false;
                }
                let dir = req.dir.clone();
                let _ = inner.tx.send(LoadResult {
                    id: req.id,
                    dir: req.dir,
                    result,
                    sorted: req.sort,
                    still_there,
                });
                if local_ok {
                    let _ = inner.space_tx.send((key, req.id, dir));
                }
            }
            pump(&inner);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn wait_for(loader: &Loader, n: usize) -> Vec<LoadResult> {
        let start = Instant::now();
        let mut out = Vec::new();
        while out.len() < n && start.elapsed() < Duration::from_secs(30) {
            out.extend(loader.try_results());
            std::thread::sleep(Duration::from_millis(2));
        }
        out
    }

    /// The owner of `e`, once it comes.
    #[cfg(unix)]
    fn named(e: &crate::panel::Entry) -> Arc<str> {
        let start = Instant::now();
        loop {
            if let Some(name) = e.extra.owner_name() {
                return name;
            }
            assert!(start.elapsed() < Duration::from_secs(30), "{:?}", e.extra);
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[cfg(unix)]
    fn sure(name: &str) -> crate::owner::Found {
        crate::owner::Found {
            name: name.into(),
            sure: true,
        }
    }

    #[cfg(unix)]
    #[test]
    fn the_worker_collects_perm_link_and_owner_for_the_columns() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let t = tempfile::tempdir().unwrap();
        let f = t.path().join("한글 \"q\" 'a'.sh");
        std::fs::write(&f, "x").unwrap();
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o750)).unwrap();
        symlink("대상 파일/x y", t.path().join("link")).unwrap();
        let loader = Loader::default();
        loader.set_want_owner(true);
        loader.request(0, 1, t.path().to_path_buf(), false);
        let got = wait_for(&loader, 1);
        let entries = &got[0].result.as_ref().unwrap().entries;
        let by = |n: &str| entries.iter().find(|e| e.name == n).unwrap();
        let file = by("한글 \"q\" 'a'.sh");
        assert_eq!(crate::classic::perm_text(file), "rwxr-x---");
        assert_eq!(file.extra.link, None);
        assert!(!named(file).is_empty());
        let l = by("link");
        assert_eq!(l.extra.link.as_deref(), Some("대상 파일/x y"));
        assert!(!named(l).is_empty());
        assert_eq!(by("..").extra, crate::panel::Extra::default());
    }

    #[cfg(unix)]
    #[test]
    fn owner_names_are_resolved_only_when_asked_and_once_per_id() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let t = tempfile::tempdir().unwrap();
        for n in ["a", "b", "c"] {
            std::fs::write(t.path().join(n), "x").unwrap();
        }
        let calls = Arc::new(AtomicUsize::new(0));
        let c = Arc::clone(&calls);
        let loader = Loader::default().with_owner_lookup(Arc::new(move |_| {
            c.fetch_add(1, Ordering::SeqCst);
            sure("bob")
        }));
        loader.request(0, 1, t.path().to_path_buf(), false);
        let got = wait_for(&loader, 1);
        let entries = &got[0].result.as_ref().unwrap().entries;
        assert_eq!(calls.load(Ordering::SeqCst), 0, "no set shows owner");
        assert!(entries.iter().all(|e| e.extra.owner.is_none()));
        assert!(entries.iter().any(|e| e.extra.uid.is_some()));
        loader.set_want_owner(true);
        loader.request(0, 2, t.path().to_path_buf(), false);
        let got = wait_for(&loader, 1);
        let entries = &got[0].result.as_ref().unwrap().entries;
        // one id owns every file: one lookup
        let a = entries.iter().find(|e| e.name == "a").unwrap();
        assert_eq!(&*named(a), "bob");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        let up = entries.iter().find(|e| e.name == "..");
        assert!(up.is_none_or(|e| e.extra.uid.is_none() || e.extra.owner.is_some()));
    }

    /// A directory service that does not answer.
    #[cfg(unix)]
    #[test]
    fn a_listing_does_not_wait_for_the_names_of_its_owners() {
        let t = tempfile::tempdir().unwrap();
        std::fs::write(t.path().join("a"), "x").unwrap();
        let (release, hold) = channel::<()>();
        let hold = Mutex::new(hold);
        let loader = Loader::default().with_owner_lookup(Arc::new(move |_| {
            let _ = hold.lock().unwrap().recv_timeout(Duration::from_secs(60));
            sure("late")
        }));
        loader.set_want_owner(true);
        loader.request(0, 1, t.path().to_path_buf(), false);
        let start = Instant::now();
        let got = wait_for(&loader, 1);
        assert!(start.elapsed() < Duration::from_secs(20), "it waited");
        let entries = &got[0].result.as_ref().unwrap().entries;
        let a = entries.iter().find(|e| e.name == "a").unwrap();
        assert_eq!(a.extra.owner_name(), None);
        release.send(()).unwrap();
        assert_eq!(&*named(a), "late");
    }

    #[test]
    fn result_arrives_for_tempdir() {
        let t = tempfile::tempdir().unwrap();
        std::fs::write(t.path().join("한글 file.txt"), "x").unwrap();
        let loader = Loader::default();
        loader.request(0, 7, t.path().to_path_buf(), false);
        let got = wait_for(&loader, 1);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].id, 7);
        assert_eq!(got[0].dir, t.path());
        let Listed {
            entries, skipped, ..
        } = got[0].result.as_ref().unwrap();
        assert_eq!(*skipped, 0);
        assert!(entries.iter().any(|e| e.name == "한글 file.txt"));
        let start = Instant::now();
        let mut spaces = Vec::new();
        while spaces.is_empty() && start.elapsed() < Duration::from_secs(30) {
            spaces.extend(loader.try_spaces());
            std::thread::sleep(Duration::from_millis(2));
        }
        let (free, total) = spaces[0].space.expect("disk space of a local folder");
        assert!(free <= total);
    }

    struct RemoteLike;
    impl Vfs for RemoteLike {
        fn list(&self, _dir: &Path, _hidden: bool) -> Listing {
            Ok(Listed::new(Vec::new(), 0))
        }
        fn display_path(&self, dir: &Path) -> String {
            dir.display().to_string()
        }
        fn source_key(&self) -> usize {
            9
        }
    }

    /// A disk whose space query hangs (NFS, FUSE) never holds up the
    /// listing: the space follows on its own channel.
    #[test]
    fn a_slow_disk_space_query_never_holds_the_listing() {
        let t = tempfile::tempdir().unwrap();
        let gate = Arc::new(Mutex::new(()));
        let held = gate.lock().unwrap();
        let g = Arc::clone(&gate);
        let loader = Loader::with_readers(
            Arc::new(|d, h| LocalVfs.list(d, h)),
            Arc::new(move |_| {
                drop(g.lock().unwrap());
                Some((1, 4))
            }),
        );
        loader.request(2, 7, t.path().to_path_buf(), false);
        let got = wait_for(&loader, 1);
        assert_eq!(got.len(), 1, "the listing came while the space query hangs");
        assert!(got[0].result.is_ok());
        assert!(loader.try_spaces().is_empty());
        drop(held);
        let start = Instant::now();
        let mut spaces = Vec::new();
        while spaces.is_empty() && start.elapsed() < Duration::from_secs(30) {
            spaces.extend(loader.try_spaces());
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(spaces.len(), 1);
        let s = &spaces[0];
        assert_eq!(
            (s.key, s.id, s.dir.as_path(), s.space),
            (2, 7, t.path(), Some((1, 4)))
        );
    }

    #[test]
    fn a_remote_listing_has_no_local_disk_space() {
        let t = tempfile::tempdir().unwrap();
        let asked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let a = Arc::clone(&asked);
        let loader = Loader::with_readers(
            Arc::new(|d, h| LocalVfs.list(d, h)),
            Arc::new(move |_| {
                a.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Some((1, 1))
            }),
        );
        loader.request_vfs(
            0,
            3,
            t.path().to_path_buf(),
            false,
            Some(Arc::new(RemoteLike)),
        );
        let got = wait_for(&loader, 1);
        assert!(got[0].result.is_ok());
        // a local listing afterwards: its answer comes after any for the
        // remote one would have (one worker, in order)
        loader.request(1, 4, t.path().to_path_buf(), false);
        assert_eq!(wait_for(&loader, 1).len(), 1);
        let start = Instant::now();
        let mut spaces = Vec::new();
        while spaces.is_empty() && start.elapsed() < Duration::from_secs(30) {
            spaces.extend(loader.try_spaces());
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(spaces.iter().map(|s| s.id).collect::<Vec<_>>(), [4]);
        assert_eq!(
            asked.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "only the local one"
        );
    }

    struct FakeVfs;
    impl Vfs for FakeVfs {
        fn list(&self, dir: &Path, hidden: bool) -> Listing {
            Err(format!("fake:{}:{hidden}", dir.display()))
        }
        fn display_path(&self, dir: &Path) -> String {
            dir.display().to_string()
        }
    }

    #[test]
    fn request_vfs_reads_through_the_given_vfs() {
        let loader = Loader::default();
        loader.request_vfs(0, 7, PathBuf::from("/x"), true, Some(Arc::new(FakeVfs)));
        let got = wait_for(&loader, 1);
        assert_eq!(got[0].id, 7);
        assert_eq!(got[0].result.as_ref().unwrap_err(), "fake:/x:true");
    }

    #[test]
    fn a_panels_listing_arrives_in_its_order() {
        use crate::panel::{Sort, SortKey};
        let t = tempfile::tempdir().unwrap();
        for (n, len) in [("a", 1), ("b", 3), ("c", 2)] {
            std::fs::write(t.path().join(n), "x".repeat(len)).unwrap();
        }
        let loader = Loader::default();
        let size = Sort {
            key: SortKey::Size,
            reverse: false,
        };
        loader.set_sort(4, size);
        loader.request(4, 1, t.path().to_path_buf(), false);
        loader.request(5, 2, t.path().to_path_buf(), false);
        let mut got = wait_for(&loader, 2);
        got.sort_by_key(|r| r.id);
        let names = |r: &LoadResult| -> Vec<String> {
            let v = &r.result.as_ref().unwrap().entries;
            v.iter()
                .filter(|e| e.name != "..")
                .map(|e| e.name.clone())
                .collect()
        };
        assert_eq!(
            (names(&got[0]), got[0].sorted),
            (vec!["b".into(), "c".into(), "a".into()], size)
        );
        assert_eq!(
            (names(&got[1]), got[1].sorted),
            (vec!["a".into(), "b".into(), "c".into()], Sort::default())
        );
    }

    #[test]
    fn missing_dir_yields_error() {
        let t = tempfile::tempdir().unwrap();
        let loader = Loader::default();
        loader.request(0, 1, t.path().join("nope"), false);
        let got = wait_for(&loader, 1);
        assert!(got[0].result.is_err());
    }

    #[test]
    fn results_keep_their_ids() {
        let t = tempfile::tempdir().unwrap();
        let loader = Loader::default();
        loader.request(0, 1, t.path().to_path_buf(), false);
        loader.request(1, 2, t.path().to_path_buf(), true);
        let mut ids: Vec<u64> = wait_for(&loader, 2).iter().map(|r| r.id).collect();
        ids.sort();
        assert_eq!(ids, vec![1, 2]);
    }

    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Reader that counts invocations, reports each entry on `entered`, tracks the
    /// peak number of simultaneous reads, and blocks until the gate is released.
    struct Probe {
        count: Arc<AtomicUsize>,
        peak: Arc<AtomicUsize>,
        entered: std::sync::mpsc::Receiver<()>,
    }

    fn gated(gate: Arc<Mutex<()>>) -> (Loader, Probe) {
        let (count, peak, live) = (
            Arc::new(AtomicUsize::new(0)),
            Arc::new(AtomicUsize::new(0)),
            Arc::new(AtomicUsize::new(0)),
        );
        let (tx, entered) = std::sync::mpsc::channel();
        let tx = Mutex::new(tx);
        let probe = Probe {
            count: Arc::clone(&count),
            peak: Arc::clone(&peak),
            entered,
        };
        let loader = Loader::with_reader(Arc::new(move |dir, hidden| {
            count.fetch_add(1, Ordering::SeqCst);
            let now = live.fetch_add(1, Ordering::SeqCst) + 1;
            peak.fetch_max(now, Ordering::SeqCst);
            let _ = tx.lock().unwrap().send(());
            drop(gate.lock().unwrap());
            live.fetch_sub(1, Ordering::SeqCst);
            crate::panel::read_listing(dir, hidden)
        }));
        (loader, probe)
    }

    impl Probe {
        /// Block until `n` more readers have entered.
        fn wait_entered(&self, n: usize) {
            for _ in 0..n {
                self.entered
                    .recv_timeout(Duration::from_secs(30))
                    .expect("reader never entered");
            }
        }
    }

    #[test]
    fn rapid_requests_for_one_panel_run_at_most_one_plus_latest() {
        let t = tempfile::tempdir().unwrap();
        let gate = Arc::new(Mutex::new(()));
        let (loader, probe) = gated(Arc::clone(&gate));
        let guard = gate.lock().unwrap();
        loader.request(0, 1, t.path().to_path_buf(), false);
        probe.wait_entered(1); // the first read is in flight and blocked
        for id in 2..=10 {
            loader.request(0, id, t.path().to_path_buf(), false);
        }
        assert_eq!(
            probe.count.load(Ordering::SeqCst),
            1,
            "one in flight, rest pending"
        );
        drop(guard);
        let mut ids = Vec::new();
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(30) {
            ids.extend(loader.try_results().iter().map(|r| r.id));
            if ids.contains(&10) {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(ids.last(), Some(&10), "latest request wins: {ids:?}");
        assert_eq!(
            probe.count.load(Ordering::SeqCst),
            2,
            "superseded requests never ran"
        );
    }

    #[test]
    fn global_reader_thread_cap() {
        let t = tempfile::tempdir().unwrap();
        let gate = Arc::new(Mutex::new(()));
        let (loader, probe) = gated(Arc::clone(&gate));
        let guard = gate.lock().unwrap();
        for key in 0..8 {
            loader.request(key, key as u64 + 1, t.path().to_path_buf(), false);
        }
        probe.wait_entered(MAX_READERS); // all four slots are provably busy
        assert_eq!(probe.peak.load(Ordering::SeqCst), MAX_READERS);
        drop(guard);
        assert_eq!(wait_for(&loader, 8).len(), 8, "queued panels still load");
        assert_eq!(
            probe.peak.load(Ordering::SeqCst),
            MAX_READERS,
            "never above the cap"
        );
    }

    /// A remote-like source (key 1) that blocks until the gate is free.
    struct HungVfs(Arc<Mutex<()>>);
    impl Vfs for HungVfs {
        fn list(&self, _dir: &Path, _hidden: bool) -> Listing {
            drop(self.0.lock().unwrap());
            Err("late remote result".into())
        }
        fn display_path(&self, dir: &Path) -> String {
            dir.display().to_string()
        }
        fn source_key(&self) -> usize {
            1
        }
    }

    #[test]
    fn switching_source_abandons_the_hung_read_and_drops_its_result() {
        let t = tempfile::tempdir().unwrap();
        let gate = Arc::new(Mutex::new(()));
        let loader = Loader::default();
        let guard = gate.lock().unwrap();
        loader.request_vfs(
            0,
            1,
            PathBuf::from("/r"),
            false,
            Some(Arc::new(HungVfs(Arc::clone(&gate)))),
        );
        std::thread::sleep(Duration::from_millis(50)); // the remote read is stuck
        loader.request(0, 2, t.path().to_path_buf(), false);
        let got = wait_for(&loader, 1);
        assert_eq!(
            got.len(),
            1,
            "local read must not queue behind the hung one"
        );
        assert_eq!(got[0].id, 2);
        drop(guard);
        std::thread::sleep(Duration::from_millis(150));
        assert!(
            loader.try_results().is_empty(),
            "abandoned result is dropped"
        );
        // the slot works normally afterwards
        loader.request(0, 3, t.path().to_path_buf(), false);
        assert_eq!(wait_for(&loader, 1)[0].id, 3);
    }

    #[test]
    fn abandoned_reads_do_not_hold_reader_slots() {
        let t = tempfile::tempdir().unwrap();
        let gate = Arc::new(Mutex::new(()));
        let loader = Loader::default();
        let guard = gate.lock().unwrap();
        for key in 0..MAX_READERS {
            loader.request_vfs(
                key,
                key as u64 + 1,
                PathBuf::from("/r"),
                false,
                Some(Arc::new(HungVfs(Arc::clone(&gate)))),
            );
        }
        std::thread::sleep(Duration::from_millis(50));
        for key in 0..MAX_READERS {
            loader.request(key, 100 + key as u64, t.path().to_path_buf(), false);
        }
        assert_eq!(wait_for(&loader, MAX_READERS).len(), MAX_READERS);
        drop(guard);
    }
}
