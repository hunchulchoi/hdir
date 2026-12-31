//! Viewport fetcher: only the entries a panel shows are sent, in a batch, to
//! a background worker that computes a small per-entry note (a git badge,
//! say); the notes are painted in once they are ready.
//!
//! [`Notes`] is the UI side (what was asked, what is known, which folder
//! generation it belongs to) and has no IO; [`Fetcher`] is the one lazily
//! started worker thread. Answers come back over mpsc and are applied on
//! tick; an answer for another folder or an older listing is dropped.

use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};

/// What a provider says about a batch of names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fetched<T> {
    /// Notes for entries (more than were asked for is fine).
    pub notes: Vec<(OsString, T)>,
    /// The provider covered the whole folder: nothing more is asked for
    /// until the folder is listed again.
    pub complete: bool,
    /// The provider applies to this folder at all (a git work tree).
    pub active: bool,
    /// A short text for the panel (the branch).
    pub label: Option<String>,
    /// What the title says after the place, the most important first (none:
    /// only the label).
    pub pieces: Vec<String>,
    /// What the notes leave out, or why there are none.
    pub note: Option<String>,
}

impl<T> Fetched<T> {
    /// The provider does not apply here; nothing to ask again.
    pub fn inactive() -> Self {
        Fetched {
            notes: Vec::new(),
            complete: true,
            active: false,
            label: None,
            pieces: Vec::new(),
            note: None,
        }
    }
}

/// A finished batch of panel `key`'s folder `dir`, listing `generation`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchResult<T> {
    pub key: usize,
    pub dir: PathBuf,
    pub generation: u64,
    pub fetched: Fetched<T>,
}

/// `(folder, names, stop)` to notes; runs on the worker thread. `stop` says
/// that no panel shows the folder any more: the answer will not be used.
pub type Provider<T> =
    Arc<dyn Fn(&Path, &[OsString], &dyn Fn() -> bool) -> Fetched<T> + Send + Sync>;

/// The notes one panel knows, and what it has already asked for.
#[derive(Debug, Clone)]
pub struct Notes<T> {
    dir: Option<PathBuf>,
    generation: u64,
    requested: HashSet<OsString>,
    complete: bool,
    /// An answer of the current generation was applied (so the next one
    /// adds to the notes instead of replacing the older generation's).
    refreshed: bool,
    active: bool,
    label: Option<String>,
    pieces: Vec<String>,
    note: Option<String>,
    map: HashMap<OsString, T>,
}

impl<T> Default for Notes<T> {
    fn default() -> Self {
        Notes {
            dir: None,
            generation: 0,
            requested: HashSet::new(),
            complete: false,
            refreshed: false,
            active: false,
            label: None,
            pieces: Vec::new(),
            note: None,
            map: HashMap::new(),
        }
    }
}

impl<T> Notes<T> {
    /// The names of `visible` still to ask for, for folder `dir` listed as
    /// load `generation`; remembers them as asked. A new folder drops what
    /// was known; a new listing of the same folder keeps showing the old
    /// notes until the new answer lands.
    pub fn plan(&mut self, dir: &Path, generation: u64, visible: &[OsString]) -> Vec<OsString> {
        if self.dir.as_deref() != Some(dir) {
            *self = Notes::default();
            self.dir = Some(dir.to_path_buf());
            self.generation = generation;
        } else if self.generation != generation {
            self.generation = generation;
            self.requested.clear();
            self.complete = false;
            self.refreshed = false;
        }
        if self.complete {
            return Vec::new();
        }
        let mut out = Vec::new();
        for n in visible {
            if self.requested.insert(n.clone()) {
                out.push(n.clone());
            }
        }
        out
    }

    /// Take an answer; false when it is for another folder or listing, or
    /// changed nothing.
    pub fn apply(&mut self, res: FetchResult<T>) -> bool
    where
        T: PartialEq,
    {
        if self.dir.as_deref() != Some(res.dir.as_path()) || self.generation != res.generation {
            return false;
        }
        let f = res.fetched;
        let mut next = if self.refreshed {
            std::mem::take(&mut self.map)
        } else {
            HashMap::new()
        };
        next.extend(f.notes);
        let changed = next != self.map
            || self.active != f.active
            || self.label != f.label
            || self.pieces != f.pieces
            || self.note != f.note
            || !self.refreshed && !self.map.is_empty();
        self.map = next;
        self.active = f.active;
        self.label = f.label;
        self.pieces = f.pieces;
        self.note = f.note;
        self.complete |= f.complete;
        self.refreshed = true;
        changed
    }

    /// Forget everything (the panel is no place for notes); true when
    /// there was something to forget.
    pub fn reset(&mut self) -> bool {
        let had = self.dir.is_some();
        *self = Notes::default();
        had
    }

    /// The provider applies to the folder shown.
    pub fn active(&self) -> bool {
        self.active
    }

    pub fn label(&self) -> Option<&str> {
        self.label.as_deref()
    }

    pub fn pieces(&self) -> &[String] {
        &self.pieces
    }

    pub fn note(&self) -> Option<&str> {
        self.note.as_deref()
    }

    pub fn get(&self, name: &OsStr) -> Option<&T> {
        self.map.get(name)
    }
}

struct Request {
    key: usize,
    dir: PathBuf,
    generation: u64,
    names: Vec<OsString>,
}

/// The folder each panel shows (`None`: one without notes).
type Shown = Arc<Mutex<HashMap<usize, Option<PathBuf>>>>;

/// One worker thread (started with the first request) computing notes.
pub struct Fetcher<T> {
    provider: Provider<T>,
    tx: Option<Sender<Request>>,
    done_tx: Sender<FetchResult<T>>,
    rx: Receiver<FetchResult<T>>,
    shown: Shown,
}

impl<T: Send + 'static> Fetcher<T> {
    pub fn new(provider: Provider<T>) -> Self {
        let (done_tx, rx) = channel();
        Fetcher {
            provider,
            tx: None,
            done_tx,
            rx,
            shown: Shown::default(),
        }
    }

    /// Panel `key` shows `dir` now: work for a folder no panel shows is
    /// given up.
    pub fn look(&self, key: usize, dir: Option<&Path>) {
        let mut shown = self.shown.lock().unwrap_or_else(|e| e.into_inner());
        if shown.get(&key).map(Option::as_deref) != Some(dir) {
            shown.insert(key, dir.map(Path::to_path_buf));
        }
    }

    /// Only the panels before `count` are there: the others show nothing.
    pub fn keep(&self, count: usize) {
        let mut shown = self.shown.lock().unwrap_or_else(|e| e.into_inner());
        for (key, dir) in shown.iter_mut() {
            if *key >= count {
                *dir = None;
            }
        }
    }

    /// Ask for `names` of panel `key`'s folder; never blocks.
    pub fn submit(&mut self, key: usize, dir: PathBuf, generation: u64, names: Vec<OsString>) {
        let tx = self.tx.get_or_insert_with(|| {
            let (tx, queries) = channel::<Request>();
            let provider = self.provider.clone();
            let done = self.done_tx.clone();
            let shown = self.shown.clone();
            std::thread::spawn(move || worker(queries, provider, done, shown));
            tx
        });
        let _ = tx.send(Request {
            key,
            dir,
            generation,
            names,
        });
    }

    /// The answers that have come in.
    pub fn try_results(&self) -> Vec<FetchResult<T>> {
        self.rx.try_iter().collect()
    }
}

fn worker<T>(
    queries: Receiver<Request>,
    provider: Provider<T>,
    done: Sender<FetchResult<T>>,
    shown: Shown,
) {
    while let Ok(first) = queries.recv() {
        // what piled up while the last batch ran: per panel only the newest
        // listing is worth answering; batches of one listing are joined
        let mut batch: Vec<Request> = Vec::new();
        for q in std::iter::once(first).chain(queries.try_iter()) {
            match batch.iter_mut().find(|b| b.key == q.key) {
                Some(b) if b.dir == q.dir && b.generation == q.generation => {
                    for n in q.names {
                        if !b.names.contains(&n) {
                            b.names.push(n);
                        }
                    }
                }
                Some(b) => *b = q,
                None => batch.push(q),
            }
        }
        for q in batch {
            let stop = || {
                let shown = shown.lock().unwrap_or_else(|e| e.into_inner());
                let at = |d: &Option<PathBuf>| d.as_ref() == Some(&q.dir);
                shown.contains_key(&q.key) && !shown.values().any(at)
            };
            let fetched = provider(&q.dir, &q.names, &stop);
            let res = FetchResult {
                key: q.key,
                dir: q.dir,
                generation: q.generation,
                fetched,
            };
            if done.send(res).is_err() {
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    fn names(v: &[&str]) -> Vec<OsString> {
        v.iter().map(OsString::from).collect()
    }

    fn answer(dir: &str, generation: u64, notes: &[(&str, u8)], complete: bool) -> FetchResult<u8> {
        FetchResult {
            key: 0,
            dir: PathBuf::from(dir),
            generation,
            fetched: Fetched {
                notes: notes.iter().map(|(n, t)| (OsString::from(n), *t)).collect(),
                complete,
                active: true,
                label: None,
                pieces: Vec::new(),
                note: None,
            },
        }
    }

    #[test]
    fn a_change_of_the_title_pieces_alone_is_a_change() {
        let mut n = Notes::<u8>::default();
        let d = Path::new("/d");
        n.plan(d, 1, &names(&["a"]));
        let with = |count: &str| {
            // (ahead of the upstream: no entry has a note for that)
            let mut r = answer("/d", 1, &[], false);
            r.fetched.pieces = vec!["main".into(), count.into()];
            r
        };
        assert!(n.apply(with("!1")));
        assert!(!n.apply(with("!1")));
        assert!(n.apply(with("!2")));
        assert_eq!(n.pieces(), ["main", "!2"]);
    }

    #[test]
    fn plan_asks_only_for_names_not_asked_before() {
        let mut n = Notes::<u8>::default();
        let d = Path::new("/d");
        assert_eq!(n.plan(d, 1, &names(&["a", "b"])), names(&["a", "b"]));
        assert!(n.plan(d, 1, &names(&["a", "b"])).is_empty());
        // scrolled: only the newly visible one
        assert_eq!(n.plan(d, 1, &names(&["b", "c"])), names(&["c"]));
    }

    #[test]
    fn a_new_listing_asks_again_but_keeps_the_old_notes_meanwhile() {
        let mut n = Notes::<u8>::default();
        let d = Path::new("/d");
        n.plan(d, 1, &names(&["a"]));
        assert!(n.apply(answer("/d", 1, &[("a", 7)], false)));
        assert_eq!(n.plan(d, 2, &names(&["a"])), names(&["a"]));
        assert_eq!(n.get(OsStr::new("a")), Some(&7), "shown until the answer");
        // the answer of the new listing replaces, not merges
        assert!(n.apply(answer("/d", 2, &[("b", 8)], false)));
        assert_eq!(n.get(OsStr::new("a")), None);
        assert_eq!(n.get(OsStr::new("b")), Some(&8));
    }

    #[test]
    fn another_folder_drops_everything() {
        let mut n = Notes::<u8>::default();
        n.plan(Path::new("/d"), 1, &names(&["a"]));
        n.apply(answer("/d", 1, &[("a", 7)], true));
        assert_eq!(n.plan(Path::new("/e"), 2, &names(&["a"])), names(&["a"]));
        assert_eq!(n.get(OsStr::new("a")), None);
        assert!(!n.active());
    }

    #[test]
    fn an_answer_for_an_old_generation_or_folder_is_dropped() {
        let mut n = Notes::<u8>::default();
        n.plan(Path::new("/d"), 2, &names(&["a"]));
        assert!(!n.apply(answer("/d", 1, &[("a", 7)], true)));
        assert!(!n.apply(answer("/other", 2, &[("a", 7)], true)));
        assert_eq!(n.get(OsStr::new("a")), None);
        assert!(!n.active());
    }

    #[test]
    fn a_complete_answer_ends_further_requests_until_the_next_listing() {
        let mut n = Notes::<u8>::default();
        let d = Path::new("/d");
        n.plan(d, 1, &names(&["a"]));
        n.apply(answer("/d", 1, &[], true));
        assert!(n.plan(d, 1, &names(&["a", "z"])).is_empty());
        assert_eq!(n.plan(d, 2, &names(&["a", "z"])), names(&["a", "z"]));
    }

    #[test]
    fn answers_of_one_listing_add_up() {
        let mut n = Notes::<u8>::default();
        let d = Path::new("/d");
        n.plan(d, 1, &names(&["a"]));
        n.apply(answer("/d", 1, &[("a", 1)], false));
        n.plan(d, 1, &names(&["b"]));
        n.apply(answer("/d", 1, &[("b", 2)], false));
        assert_eq!(n.get(OsStr::new("a")), Some(&1));
        assert_eq!(n.get(OsStr::new("b")), Some(&2));
    }

    #[test]
    fn reset_reports_whether_there_was_anything() {
        let mut n = Notes::<u8>::default();
        assert!(!n.reset());
        n.plan(Path::new("/d"), 1, &names(&["a"]));
        assert!(n.reset());
        assert!(!n.reset());
    }

    fn wait_results(f: &Fetcher<u8>, want: usize) -> Vec<FetchResult<u8>> {
        let end = Instant::now() + Duration::from_secs(30);
        let mut got = Vec::new();
        while got.len() < want && Instant::now() < end {
            got.extend(f.try_results());
            std::thread::sleep(Duration::from_millis(2));
        }
        got
    }

    #[test]
    fn the_worker_answers_off_the_calling_thread_and_starts_lazily() {
        let calls = Arc::new(AtomicUsize::new(0));
        let c = calls.clone();
        let mut f = Fetcher::new(Arc::new(
            move |_d: &Path, names: &[OsString], _: &dyn Fn() -> bool| {
                c.fetch_add(1, Ordering::SeqCst);
                Fetched {
                    notes: names.iter().map(|n| (n.clone(), 1u8)).collect(),
                    complete: false,
                    active: true,
                    label: None,
                    pieces: Vec::new(),
                    note: None,
                }
            },
        ));
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        f.submit(0, PathBuf::from("/d"), 1, names(&["a", "b"]));
        let got = wait_results(&f, 1);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].generation, 1);
        assert_eq!(got[0].fetched.notes.len(), 2);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn work_for_a_folder_that_no_panel_shows_is_told_to_stop() {
        let (tx, rx) = channel::<bool>();
        let (go, gate) = channel::<()>();
        let gate = Mutex::new(gate);
        let mut f: Fetcher<char> = Fetcher::new(Arc::new(move |_, _, stop| {
            let _ = gate.lock().unwrap().recv_timeout(Duration::from_secs(60));
            let _ = tx.send(stop());
            Fetched::inactive()
        }));
        let (a, b) = (Path::new("/a"), Path::new("/b"));
        let stopped = |f: &mut Fetcher<char>, look: &dyn Fn(&Fetcher<char>)| {
            f.look(0, Some(a));
            f.submit(0, a.into(), 1, names(&["x"]));
            look(f);
            go.send(()).unwrap();
            rx.recv_timeout(Duration::from_secs(60)).unwrap()
        };
        assert!(!stopped(&mut f, &|_| ()));
        assert!(stopped(&mut f, &|f| f.look(0, Some(b))));
        assert!(stopped(&mut f, &|f| f.look(0, None)));
        // the other panel shows it
        assert!(!stopped(&mut f, &|f| {
            f.look(1, Some(a));
            f.look(0, Some(b));
        }));
    }

    #[test]
    fn requests_that_piled_up_keep_only_the_newest_listing_per_panel() {
        let (gate_tx, gate_rx) = channel::<()>();
        let gate = Mutex::new(gate_rx);
        let seen = Arc::new(Mutex::new(Vec::<usize>::new()));
        let s = seen.clone();
        let mut f = Fetcher::new(Arc::new(
            move |_d: &Path, names: &[OsString], _: &dyn Fn() -> bool| {
                s.lock().unwrap().push(names.len());
                let _ = gate.lock().unwrap().recv_timeout(Duration::from_secs(60));
                Fetched::<u8>::inactive()
            },
        ));
        f.submit(0, PathBuf::from("/d"), 1, names(&["a"]));
        // wait until the worker is inside the provider with the first one
        let end = Instant::now() + Duration::from_secs(30);
        while seen.lock().unwrap().is_empty() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(2));
        }
        f.submit(0, PathBuf::from("/d"), 2, names(&["a"]));
        f.submit(0, PathBuf::from("/d"), 3, names(&["a"]));
        f.submit(0, PathBuf::from("/d"), 3, names(&["b", "c"]));
        gate_tx.send(()).unwrap();
        gate_tx.send(()).unwrap();
        let got = wait_results(&f, 2);
        let gens: Vec<u64> = got.iter().map(|r| r.generation).collect();
        assert_eq!(gens, vec![1, 3]);
        // generation 3's two batches were joined into one run of 3 names
        assert_eq!(*seen.lock().unwrap(), vec![1, 3]);
    }

    #[test]
    fn a_panel_that_is_gone_shows_nothing() {
        let f: Fetcher<u8> = Fetcher::new(Arc::new(|_, _, _| Fetched::inactive()));
        for key in 0..3 {
            f.look(key, Some(Path::new("/a")));
        }
        f.keep(2);
        let shown = f.shown.lock().unwrap();
        let at = |key: usize| shown.get(&key).cloned().flatten();
        assert_eq!([0, 1, 2].map(|k| at(k).is_some()), [true, true, false]);
        // known to show nothing, so that work for it is given up
        assert!(shown.contains_key(&2));
    }
}
