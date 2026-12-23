//! The names of the users who own files, looked up on threads of their own:
//! a slow directory service holds up neither a listing nor the screen.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock};

/// Lookups at the same time: one user without an answer holds up no other.
const MAX_LOOKUPS: usize = 8;

/// The name of an owner, maybe not known yet. The entries of all listings
/// share the one of their user, so an answer reaches them wherever they are.
#[derive(Debug, Clone, Default)]
pub struct OwnerName(Arc<RwLock<Option<Arc<str>>>>);

impl OwnerName {
    pub fn get(&self) -> Option<Arc<str>> {
        self.0
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn set(&self, name: Arc<str>) {
        *self.0.write().unwrap_or_else(PoisonError::into_inner) = Some(name);
    }
}

impl PartialEq for OwnerName {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0) || self.get() == other.get()
    }
}

impl Eq for OwnerName {}

impl From<&str> for OwnerName {
    fn from(name: &str) -> Self {
        Self(Arc::new(RwLock::new(Some(name.into()))))
    }
}

/// What a lookup found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    /// The number of a user without a name.
    pub name: Arc<str>,
    /// Not an error that may pass.
    pub sure: bool,
}

/// Finds the name of a user; may block. Replaceable for tests.
pub type Lookup = Arc<dyn Fn(u32) -> Found + Send + Sync>;

#[derive(Default)]
struct Known {
    name: OwnerName,
    /// The lookup failed: a later listing asks again.
    failed: bool,
}

#[derive(Default)]
struct State {
    names: HashMap<u32, Known>,
    waiting: VecDeque<u32>,
    running: usize,
}

struct Inner {
    lookup: Lookup,
    state: Mutex<State>,
    /// Answers so far.
    answers: AtomicU64,
}

impl Inner {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Look up who waits, until nobody does.
    fn work(&self) {
        loop {
            let uid = {
                let mut st = self.state();
                let Some(uid) = st.waiting.pop_front() else {
                    st.running -= 1;
                    return;
                };
                uid
            };
            let ask = std::panic::AssertUnwindSafe(|| (self.lookup)(uid));
            let found = std::panic::catch_unwind(ask).unwrap_or_else(|_| Found {
                name: uid.to_string().into(),
                sure: false,
            });
            if let Some(known) = self.state().names.get_mut(&uid) {
                known.failed = !found.sure;
                known.name.set(found.name);
            }
            self.answers.fetch_add(1, Ordering::Release);
        }
    }
}

/// The names found so far, each looked up once.
#[derive(Clone)]
pub struct OwnerNames(Arc<Inner>);

impl Default for OwnerNames {
    fn default() -> Self {
        Self::new(Arc::new(crate::panel::owner_lookup))
    }
}

impl OwnerNames {
    pub fn new(lookup: Lookup) -> Self {
        Self(Arc::new(Inner {
            lookup,
            state: Mutex::default(),
            answers: AtomicU64::new(0),
        }))
    }

    /// The name of `uid` for a new listing, looked up if nobody asked, or if
    /// that failed. Does not wait.
    pub fn of(&self, uid: u32) -> OwnerName {
        self.find(uid, true)
    }

    /// The same for the entry under the cursor. This is called all the time,
    /// so a lookup that failed is left at that.
    pub fn ask(&self, uid: u32) -> OwnerName {
        self.find(uid, false)
    }

    /// The name of `uid`, if it is known by now.
    pub fn known(&self, uid: u32) -> Option<OwnerName> {
        let st = self.0.state();
        let name = &st.names.get(&uid)?.name;
        name.get().is_some().then(|| name.clone())
    }

    /// How many answers came so far.
    pub fn answers(&self) -> u64 {
        self.0.answers.load(Ordering::Acquire)
    }

    fn find(&self, uid: u32, again: bool) -> OwnerName {
        let mut st = self.0.state();
        let new = !st.names.contains_key(&uid);
        let known = st.names.entry(uid).or_default();
        let name = known.name.clone();
        // (one that failed shows its number until the next answer)
        if new || (again && std::mem::take(&mut known.failed)) {
            st.waiting.push_back(uid);
        }
        // (also for who still waits because no thread could be started)
        if !st.waiting.is_empty() && st.running < MAX_LOOKUPS {
            let inner = Arc::clone(&self.0);
            let started = std::thread::Builder::new()
                .name("hdir-owner".into())
                .spawn(move || inner.work());
            st.running += usize::from(started.is_ok());
        }
        name
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize};
    use std::sync::mpsc::channel;
    use std::time::{Duration, Instant};

    fn sure(name: &str) -> Found {
        Found {
            name: name.into(),
            sure: true,
        }
    }

    fn until(what: &str, done: impl Fn() -> bool) {
        let start = Instant::now();
        while !done() {
            assert!(start.elapsed() < Duration::from_secs(30), "{what}");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn a_user_without_an_answer_holds_up_no_other() {
        let (release, hold) = channel::<()>();
        let hold = Mutex::new(hold);
        let names = OwnerNames::new(Arc::new(move |uid| {
            if uid == 1 {
                let _ = hold.lock().unwrap().recv();
            }
            sure(&format!("user {uid}"))
        }));
        let hung = names.of(1);
        let others: Vec<_> = (2..40).map(|uid| (uid, names.of(uid))).collect();
        for (uid, name) in &others {
            until("the others", || name.get().is_some());
            assert_eq!(name.get().as_deref(), Some(&*format!("user {uid}")));
        }
        assert_eq!(hung.get(), None);
        assert!(names.known(1).is_none());
        until("counted", || names.answers() == 38);
        // it comes late, also to who asked long before
        let same = names.ask(1);
        release.send(()).unwrap();
        until("late", || hung.get().is_some());
        assert_eq!(hung.get().as_deref(), Some("user 1"));
        assert_eq!(hung, same);
    }

    #[test]
    fn a_name_is_looked_up_once_and_one_that_failed_for_the_next_listing() {
        let calls = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&calls);
        let hold_up = Arc::new(AtomicBool::new(false));
        let held = Arc::clone(&hold_up);
        let names = OwnerNames::new(Arc::new(move |uid| {
            let n = count.fetch_add(1, Ordering::SeqCst);
            until("let go", || !held.load(Ordering::SeqCst));
            match (uid, n) {
                (7, 0) => Found {
                    name: "7".into(),
                    sure: false,
                },
                (8, _) => panic!("a lookup that breaks"),
                _ => sure("bob"),
            }
        }));
        let first = names.of(7);
        until("failed", || names.answers() == 1);
        assert_eq!(first.get().as_deref(), Some("7"));
        for _ in 0..5 {
            let name = names.ask(7).get();
            assert_eq!(name.as_deref(), Some("7"), "the cursor asks no more");
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        // the number stays until the answer, which older listings get too
        hold_up.store(true, Ordering::SeqCst);
        let second = names.of(7);
        until("asked", || calls.load(Ordering::SeqCst) == 2);
        assert_eq!(second.get().as_deref(), Some("7"));
        hold_up.store(false, Ordering::SeqCst);
        until("again", || names.answers() == 2);
        assert_eq!(first.get().as_deref(), Some("bob"));
        assert_eq!(second, first);
        for _ in 0..5 {
            assert_eq!(names.of(7).get().as_deref(), Some("bob"));
        }
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        let broken = names.of(8);
        until("broken", || names.answers() == 3);
        assert_eq!(broken.get().as_deref(), Some("8"));
    }

    #[test]
    fn many_users_are_looked_up_by_a_few_threads_that_end() {
        let (now, most) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let open = Arc::new(AtomicBool::new(false));
        let (n, m, o) = (Arc::clone(&now), Arc::clone(&most), Arc::clone(&open));
        let names = OwnerNames::new(Arc::new(move |_| {
            m.fetch_max(n.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
            until("open", || o.load(Ordering::SeqCst));
            n.fetch_sub(1, Ordering::SeqCst);
            sure("bob")
        }));
        let all: Vec<_> = (0..50).map(|uid| names.of(uid)).collect();
        until("busy", || now.load(Ordering::SeqCst) == MAX_LOOKUPS);
        assert_eq!(names.0.state().waiting.len(), 50 - MAX_LOOKUPS);
        open.store(true, Ordering::SeqCst);
        until("all", || all.iter().all(|n| n.get().is_some()));
        until("ended", || names.0.state().running == 0);
        assert_eq!(most.load(Ordering::SeqCst), MAX_LOOKUPS);
    }
}
