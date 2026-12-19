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
//! A panic in a visitor (or in the rules' closures) stops all threads and
//! comes out of `walk`: the walker's own threads see to both (a worker that
//! panics tells the others to quit, and `walk` joins them), so nothing here
//! catches it. The tests below keep that in view.

use ignore::{WalkBuilder, WalkState};
use std::path::{Path, PathBuf};
use std::sync::Arc;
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

/// The device a folder lives on (None where there is no such thing).
pub type DeviceFn = Arc<dyn Fn(&Path) -> Option<u64> + Send + Sync>;
/// Is the path the same folders as another one.
pub type AliasFn = Arc<dyn Fn(&Path) -> bool + Send + Sync>;

/// How a walk behaves.
#[derive(Clone)]
pub struct Rules {
    /// Hidden folders are walked and shown.
    pub hidden: bool,
    /// Devices a folder may be entered on (see [`allowed_devices`]).
    pub allowed: Vec<u64>,
    pub device: DeviceFn,
    /// Paths that are the same folders as others; not entered from above...
    pub alias: AliasFn,
    /// ...unless this path is at or inside them.
    pub keep: PathBuf,
    pub cancel: Arc<AtomicBool>,
    /// Threads wanted (at most [`MAX_THREADS`]).
    pub threads: usize,
    /// Plain files are queued and handed to [`Visit::file`] too (a folder
    /// search wants none: a folder of a million files stays a single entry).
    pub files: bool,
}

/// A folder the walk came to (or a link to one), below the start folder.
pub struct Folder<'a> {
    pub path: &'a Path,
    pub name: &'a str,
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
pub trait Visit: Send + Sync {
    /// A folder below the start folder that passed the hidden and alias
    /// rules (a link to a folder too), before its device is looked at. One
    /// that is not entered because of its device, and links, are asked
    /// about like the rest.
    fn folder(&self, folder: &Folder) -> Flow;
    /// A look at the disk that may block is next (a device, a link's
    /// target, the read of a folder): send what is ready. False ends the
    /// walk.
    fn before_blocking(&self) -> bool {
        true
    }
    /// A folder was read (the start folder too).
    fn entered(&self, _path: &Path) {}
    /// A plain file (only with [`Rules::files`]).
    fn file(&self, _path: &Path) -> Flow {
        Flow::Continue
    }
    /// An entry or a folder could not be read.
    fn failed(&self) {}
}

/// What the threads of one walk share.
struct Walk {
    rules: Rules,
    visit: Arc<dyn Visit>,
    /// Set when a `Quit` or a cancel ends the walk: from then on
    /// nothing is queued and every visit says quit.
    quit: AtomicBool,
}

impl Walk {
    fn stop(&self) {
        self.quit.store(true, Relaxed);
    }

    fn over(&self) -> bool {
        if self.rules.cancel.load(Relaxed) {
            self.stop();
        }
        self.quit.load(Relaxed)
    }
}

/// Walk the folders below `root`. False when it was cut short (cancel or a
/// `Quit`).
pub fn walk(root: &Path, rules: &Rules, visit: &Arc<dyn Visit>) -> bool {
    let shared = Arc::new(Walk {
        rules: rules.clone(),
        visit: Arc::clone(visit),
        quit: AtomicBool::new(false),
    });
    let mut builder = WalkBuilder::new(root);
    let filter = Arc::clone(&shared);
    builder
        .standard_filters(false)
        .follow_links(false)
        .threads(rules.threads.clamp(1, MAX_THREADS))
        // Everything is decided here, before the entry is queued: the walker
        // reads a folder before it lets the visitor see it, so a folder
        // turned away later would have been opened all the same. (The start
        // folder is not asked.)
        .filter_entry(move |item| accept(&filter, item));
    builder.build_parallel().run(|| {
        let shared = Arc::clone(&shared);
        Box::new(move |item| match entry(&shared, item) {
            Flow::Continue => WalkState::Continue,
            Flow::Skip => WalkState::Skip,
            Flow::Quit => {
                shared.stop();
                WalkState::Quit
            }
        })
    });
    !shared.quit.load(Relaxed)
}

fn hidden(rules: &Rules, name: &str, item: &ignore::DirEntry) -> bool {
    !rules.hidden
        && (name.starts_with('.')
            || (cfg!(windows)
                && item
                    .metadata()
                    .is_ok_and(|m| crate::panel::is_hidden(name, &m))))
}

/// Is `item` (below the start folder) queued to be read (or visited)?
fn accept(w: &Walk, item: &ignore::DirEntry) -> bool {
    if w.over() {
        return false;
    }
    let rules = &w.rules;
    let Some(ty) = item.file_type() else {
        return false;
    };
    let link = ty.is_symlink();
    let name = item.file_name().to_string_lossy();
    let path = item.path();
    if !ty.is_dir() && !link {
        return rules.files && !hidden(rules, &name, item);
    }
    if hidden(rules, &name, item) || ((rules.alias)(path) && !rules.keep.starts_with(path)) {
        return false;
    }
    let folder = Folder {
        path,
        name: &name,
        link,
    };
    let ready = || {
        // what is ready goes out before the next look at the disk
        w.visit.before_blocking() || {
            w.stop();
            false
        }
    };
    if link {
        // a link is named when it leads to a folder, and never followed
        if !ready() || !path.is_dir() {
            return false;
        }
        if matches!(w.visit.folder(&folder), Flow::Quit) {
            w.stop();
        }
        ready();
        return false;
    }
    match w.visit.folder(&folder) {
        Flow::Continue => {}
        Flow::Skip => return false,
        Flow::Quit => {
            w.stop();
            return false;
        }
    }
    // The device is looked at (and the folder read, once it is queued) next:
    // both may block. Named already, so a folder on another device is found.
    ready() && may_enter(&w.rules.allowed, w.rules.device.as_ref(), path)
}

/// A folder that was read (or a file), as the walker's thread sees it.
fn entry(w: &Walk, item: Result<ignore::DirEntry, ignore::Error>) -> Flow {
    if w.over() {
        return Flow::Quit;
    }
    let Ok(item) = item else {
        w.visit.failed();
        return Flow::Continue;
    };
    match item.file_type() {
        Some(ty) if ty.is_dir() => {
            w.visit.entered(item.path());
            Flow::Continue
        }
        Some(_) if w.rules.files => w.visit.file(item.path()),
        _ => Flow::Continue,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    type Device = DeviceFn;
    type Hook = Box<dyn Fn(&Folder) -> Flow + Send + Sync>;

    /// What a walk did, as the visitor saw it.
    #[derive(Default)]
    struct Rec {
        /// `folder:name`, `blocking`, `entered:name`, in the order of calls.
        events: Mutex<Vec<String>>,
        files: Mutex<Vec<String>>,
        failed: AtomicUsize,
        /// Names answered with `Skip`.
        skip: Vec<String>,
        hook: Option<Hook>,
        /// `entered` panics at this call (in the visitor, after the read).
        entered_panics_at: Option<usize>,
        entered_calls: AtomicUsize,
        /// `folder` panics at this call (in the filter).
        folder_panics_at: Option<usize>,
        folder_calls: AtomicUsize,
        /// One of them is about to panic.
        broke: AtomicBool,
    }

    impl Rec {
        fn log(&self, what: String) {
            self.events.lock().unwrap().push(what);
        }

        fn events(&self) -> Vec<String> {
            self.events.lock().unwrap().clone()
        }

        /// Panic at call `at`. The walker stops the other threads only once
        /// the panic has been printed and unwound, which can take longer
        /// than the rest of the walk: they go slowly from here on.
        fn break_at(&self, calls: &AtomicUsize, at: Option<usize>) {
            if at == Some(calls.fetch_add(1, Ordering::SeqCst)) {
                self.broke.store(true, Ordering::SeqCst);
                panic!("the visitor broke");
            }
            if self.broke.load(Ordering::SeqCst) {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }

        /// The names of the events that start with `kind:`, sorted.
        fn of(&self, kind: &str) -> Vec<String> {
            let mut v: Vec<String> = self
                .events()
                .iter()
                .filter_map(|e| e.strip_prefix(kind).map(String::from))
                .collect();
            v.sort();
            v
        }
    }

    impl Visit for Rec {
        fn folder(&self, f: &Folder) -> Flow {
            self.break_at(&self.folder_calls, self.folder_panics_at);
            self.log(format!("folder:{}", f.name));
            if self.skip.iter().any(|s| s == f.name) {
                return Flow::Skip;
            }
            match &self.hook {
                Some(h) => h(f),
                None => Flow::Continue,
            }
        }

        fn before_blocking(&self) -> bool {
            self.log("blocking".into());
            true
        }

        fn entered(&self, path: &Path) {
            self.break_at(&self.entered_calls, self.entered_panics_at);
            self.log(format!(
                "entered:{}",
                path.file_name().unwrap().to_string_lossy()
            ));
        }

        fn file(&self, path: &Path) -> Flow {
            self.files
                .lock()
                .unwrap()
                .push(path.file_name().unwrap().to_string_lossy().into_owned());
            Flow::Continue
        }

        fn failed(&self) {
            self.failed.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn tree(dirs: &[&str]) -> tempfile::TempDir {
        let t = tempfile::Builder::new().prefix("t").tempdir().unwrap();
        for d in dirs {
            std::fs::create_dir_all(t.path().join(d)).unwrap();
        }
        t
    }

    fn one_device() -> Device {
        Arc::new(|_| Some(1))
    }

    fn rules(root: &Path, device: Device) -> Rules {
        Rules {
            hidden: false,
            allowed: allowed_devices(root, root, device.as_ref()),
            device,
            alias: Arc::new(|_| false),
            keep: root.to_path_buf(),
            cancel: Arc::new(AtomicBool::new(false)),
            threads: 4,
            files: false,
        }
    }

    fn go(root: &Path, rules: &Rules, rec: &Arc<Rec>) -> bool {
        let visit: Arc<dyn Visit> = Arc::clone(rec) as Arc<dyn Visit>;
        walk(root, rules, &visit)
    }

    fn own_name(t: &tempfile::TempDir) -> String {
        t.path().file_name().unwrap().to_string_lossy().into_owned()
    }

    /// Proof that a folder was (not) opened: its access time. Aged to 1970
    /// first; reading the folder brings it up to date. Not every volume
    /// keeps access times (`noatime`), so a control folder that the test
    /// does read must show it first; where it does not there is no proof,
    /// the test says so and goes on with what the visitor saw. Nothing else
    /// shows a read: a folder read and then skipped leaves no trace in the
    /// visitor, and a mode-000 folder's error is thrown away with it.
    #[cfg(unix)]
    mod proof {
        use std::path::Path;
        use std::time::{Duration, UNIX_EPOCH};

        fn old() -> std::time::SystemTime {
            UNIX_EPOCH + Duration::from_secs(1000)
        }

        fn age(dir: &Path) {
            let times = std::fs::FileTimes::new().set_accessed(old());
            std::fs::File::open(dir).unwrap().set_times(times).unwrap();
        }

        fn read(dir: &Path) -> bool {
            std::fs::metadata(dir).unwrap().accessed().unwrap() != old()
        }

        /// Age `dirs` (relative to `root`) and see if reads show at all.
        pub fn prepare(root: &Path, dirs: &[&str]) -> bool {
            let control = root.join("control");
            std::fs::create_dir_all(&control).unwrap();
            age(&control);
            let _ = std::fs::read_dir(&control).unwrap().count();
            let shown = read(&control);
            if !shown {
                eprintln!("access times are not kept here: reads cannot be proven");
            }
            for d in dirs {
                age(&root.join(d));
            }
            shown
        }

        pub fn check(root: &Path, shown: bool, opened: &[&str], never: &[&str]) {
            if !shown {
                return;
            }
            for d in opened {
                assert!(read(&root.join(d)), "{d} should have been read");
            }
            for d in never {
                assert!(!read(&root.join(d)), "{d} was read, and must not be");
            }
        }
    }

    #[cfg(not(unix))]
    mod proof {
        use std::path::Path;

        /// No proof here, but the same folders as in the unix one.
        pub fn prepare(root: &Path, _: &[&str]) -> bool {
            std::fs::create_dir_all(root.join("control")).unwrap();
            false
        }

        pub fn check(_: &Path, _: bool, _: &[&str], _: &[&str]) {}
    }

    #[test]
    fn a_folder_on_another_device_is_named_but_never_opened() {
        let t = tree(&["a/in", "mnt/in", "z"]);
        let root = t.path();
        let mnt = root.join("mnt");
        let device: Device =
            Arc::new(move |p: &Path| Some(if p.starts_with(&mnt) { 9 } else { 1 }));
        let shown = proof::prepare(root, &["a", "mnt", "z"]);
        let rec = Arc::new(Rec::default());
        assert!(go(root, &rules(root, device), &rec));
        let mut want = vec!["a", "control", "in", "mnt", "z"]
            .into_iter()
            .map(String::from)
            .collect::<Vec<_>>();
        want.sort();
        assert_eq!(rec.of("folder:"), want, "named, the foreign one too");
        let mut entered = vec!["a", "control", "in", "z"];
        entered.push(Box::leak(own_name(&t).into_boxed_str()));
        entered.sort();
        assert_eq!(rec.of("entered:"), entered, "mnt and what is in it: no");
        proof::check(root, shown, &["a", "z"], &["mnt"]);
    }

    #[test]
    fn hidden_folders_are_never_opened_unless_asked() {
        let t = tree(&["vis/in", ".hid/in"]);
        let root = t.path();
        let shown = proof::prepare(root, &["vis", ".hid"]);
        let rec = Arc::new(Rec::default());
        go(root, &rules(root, one_device()), &rec);
        assert!(
            !rec.of("folder:").contains(&".hid".to_string()),
            "not even named"
        );
        proof::check(root, shown, &["vis"], &[".hid"]);
        let rec = Arc::new(Rec::default());
        let mut r = rules(root, one_device());
        r.hidden = true;
        go(root, &r, &rec);
        assert!(rec.of("entered:").contains(&".hid".to_string()));
    }

    #[test]
    fn an_alias_is_not_opened_from_above_but_is_from_inside_it() {
        let t = tree(&["al/in", "other/in"]);
        let root = t.path();
        let al = root.join("al");
        let alias: Arc<dyn Fn(&Path) -> bool + Send + Sync> = {
            let al = al.clone();
            Arc::new(move |p: &Path| p == al)
        };
        let shown = proof::prepare(root, &["al", "other"]);
        let rec = Arc::new(Rec::default());
        let mut r = rules(root, one_device());
        r.alias = Arc::clone(&alias);
        go(root, &r, &rec);
        assert!(!rec.of("folder:").contains(&"al".to_string()), "not named");
        proof::check(root, shown, &["other"], &["al"]);
        // the walk is at or inside it: nothing is held back
        let rec = Arc::new(Rec::default());
        let mut r = rules(root, one_device());
        r.alias = alias;
        r.keep = al.join("in");
        go(root, &r, &rec);
        assert!(rec.of("entered:").contains(&"al".to_string()));
    }

    #[test]
    fn a_folder_the_visitor_skips_is_never_opened() {
        let t = tree(&["done/in", "todo/in"]);
        let root = t.path();
        let shown = proof::prepare(root, &["done", "todo"]);
        let rec = Arc::new(Rec {
            skip: vec!["done".into()],
            ..Rec::default()
        });
        go(root, &rules(root, one_device()), &rec);
        assert!(
            rec.of("folder:").contains(&"done".to_string()),
            "asked about"
        );
        assert!(!rec.of("entered:").contains(&"done".to_string()));
        proof::check(root, shown, &["todo"], &["done"]);
    }

    #[cfg(unix)]
    #[test]
    fn links_to_folders_are_named_not_followed_and_their_hit_goes_out_at_once() {
        let t = tree(&[]);
        let elsewhere = tree(&["real/in"]);
        let root = t.path();
        std::os::unix::fs::symlink(elsewhere.path().join("real"), root.join("link")).unwrap();
        std::fs::write(root.join("file"), "x").unwrap();
        std::os::unix::fs::symlink(root.join("file"), root.join("to-file")).unwrap();
        let rec = Arc::new(Rec::default());
        let r = Rules {
            threads: 1,
            ..rules(root, one_device())
        };
        go(root, &r, &rec);
        let named = rec.of("folder:");
        assert_eq!(named, ["link"], "a link to a file is no folder");
        assert_eq!(rec.of("entered:"), [own_name(&t)], "not followed");
        // one thread, nothing after the link: asked to send what is ready
        // at once, not at the next folder (which never comes)
        let events = rec.events();
        let at = events.iter().position(|e| e == "folder:link").unwrap();
        assert_eq!(
            events.get(at + 1),
            Some(&"blocking".to_string()),
            "{events:?}"
        );
    }

    #[test]
    fn plain_files_are_not_queued_unless_asked() {
        let t = tree(&["d"]);
        let root = t.path();
        for i in 0..50 {
            std::fs::write(root.join(format!("d/f{i}")), "x").unwrap();
        }
        let rec = Arc::new(Rec::default());
        go(root, &rules(root, one_device()), &rec);
        assert!(rec.files.lock().unwrap().is_empty());
        let rec = Arc::new(Rec::default());
        let mut r = rules(root, one_device());
        r.files = true;
        go(root, &r, &rec);
        assert_eq!(rec.files.lock().unwrap().len(), 50);
        assert_eq!(rec.failed.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn cancel_is_seen_between_the_entries_of_one_folder() {
        let names: Vec<String> = (0..200).map(|i| format!("c{i:03}")).collect();
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        let t = tree(&refs);
        let root = t.path();
        let r = Rules {
            threads: 1,
            ..rules(root, one_device())
        };
        let seen = Arc::new(AtomicUsize::new(0));
        let (cancel, n) = (Arc::clone(&r.cancel), Arc::clone(&seen));
        let rec = Arc::new(Rec {
            hook: Some(Box::new(move |_| {
                if n.fetch_add(1, Ordering::SeqCst) == 4 {
                    cancel.store(true, Ordering::Relaxed);
                }
                Flow::Continue
            })),
            ..Rec::default()
        });
        assert!(!go(root, &r, &rec), "cut short");
        assert_eq!(seen.load(Ordering::SeqCst), 5, "no entry after the cancel");
    }

    /// 40 folders of 40: so that the other threads have much left to do
    /// when one of them panics. They must stop, and the panic comes out of
    /// `walk` (without that they would go on to the end, or wait for the
    /// dead one for ever).
    fn stops_after_a_panic(rec: Rec) {
        let names: Vec<String> = (0..40)
            .flat_map(|i| (0..40).map(move |j| format!("w{i:02}/s{j:02}")))
            .collect();
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        let t = tree(&refs);
        let root = t.path();
        let rec = Arc::new(rec);
        let got = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            go(root, &rules(root, one_device()), &rec)
        }));
        assert!(got.is_err(), "the panic comes out of walk");
        // all of it would be about 4900 events
        let calls = rec.events().len();
        assert!(calls < 2500, "the other threads went on: {calls} events");
    }

    #[test]
    fn a_panic_in_the_filter_stops_the_other_threads() {
        stops_after_a_panic(Rec {
            folder_panics_at: Some(100),
            ..Rec::default()
        });
    }

    #[test]
    fn a_panic_in_the_visitor_stops_the_other_threads() {
        stops_after_a_panic(Rec {
            entered_panics_at: Some(100),
            ..Rec::default()
        });
    }
}
