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
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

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
    /// Folders that are not downloaded: named, and not entered (reading one
    /// downloads its listing). `None`: not asked.
    pub away: Option<crate::cloud::AwayEntry>,
    /// Asked before a link is followed (following it opens what it leads
    /// to). `None`: not asked.
    pub link_away: Option<crate::cloud::LinkAway>,
    /// Asked of git's ignore files before a walk with them reads any.
    pub ignore_away: Option<GitAway>,
    pub cancel: Arc<AtomicBool>,
    /// Threads wanted (at most [`MAX_THREADS`]).
    pub threads: usize,
    /// Plain files are queued and handed to [`Visit::file`] too (a folder
    /// search wants none: a folder of a million files stays a single entry).
    pub files: bool,
}

/// How a walk with git's rules deals with ignore files that are not here.
#[derive(Clone)]
pub struct GitAway {
    pub away: crate::cloud::AwayPath,
    /// Entries looked at, at most, without the rules.
    pub cap: usize,
}

/// A folder the walk came to (or a link to one), below the start folder.
pub struct Folder<'a> {
    pub path: &'a Path,
    pub name: &'a str,
    pub link: bool,
    /// Windows: not downloaded, and what the listing told of it (any other
    /// look at it could open it). Elsewhere always `None`: it is not known
    /// yet when the folder is named, and a look is harmless.
    pub away: Option<&'a std::fs::Metadata>,
}

/// What a non-folder entry is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeafKind {
    /// A regular file (or a link to one).
    File,
    /// A FIFO, a socket, a device, a link to such, or to anything else
    /// that is not a folder.
    Other,
    /// A link whose target is gone.
    Dangling,
}

/// A non-folder entry below the start folder (a plain file, a link to a
/// file, a dangling link, a FIFO...), seen before it would be queued.
pub struct Leaf<'a> {
    pub path: &'a Path,
    pub name: &'a str,
    pub link: bool,
    pub kind: LeafKind,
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
    /// Could a link named `name` matter at all? Asked first, before the
    /// link's target is looked at (that may block: a dead mount), and a
    /// link that cannot matter is dropped unlooked at. A name that matters
    /// as a folder or as a file both has to say yes.
    fn link_named(&self, _name: &str) -> bool {
        true
    }
    /// [`Visit::link_named`] for a visitor that needs the link's path to
    /// say (before anything is looked at): by default, the name decides.
    fn link_path(&self, _path: &Path, name: &str) -> bool {
        self.link_named(name)
    }
    /// A non-folder entry (only with [`Rules::files`]), decided where the
    /// entry is found, before it is queued: `Continue` queues it for
    /// [`Visit::file`], `Skip` drops it (a hit that needs nothing more is
    /// taken here, and a folder of a million files that cannot match queues
    /// nothing), `Quit` ends the walk.
    fn leaf(&self, _leaf: &Leaf) -> Flow {
        Flow::Continue
    }
    /// A look at the disk that may block is next (a device, a link's
    /// target, the read of a folder): send what is ready. False ends the
    /// walk.
    fn before_blocking(&self) -> bool {
        true
    }
    /// Git's rules were asked for and could not be read somewhere: that was
    /// walked without them, and with `cut` not all of it.
    fn unruled(&self, _cut: bool) {}
    /// A folder was read (the start folder too).
    fn entered(&self, _path: &Path) {}
    /// A queued entry (see [`Visit::leaf`]; only with [`Rules::files`]).
    fn file(&self, _path: &Path) -> Flow {
        Flow::Continue
    }
    /// An entry or a folder could not be read.
    fn failed(&self) {}
    /// A folder was not entered: it is not downloaded. By default it counts
    /// as one that could not be read.
    fn not_downloaded(&self, _path: &Path) {
        self.failed();
    }
}

/// What the threads of one walk share.
struct Walk {
    rules: Rules,
    visit: Arc<dyn Visit>,
    /// Set when a `Quit` or a cancel ends the walk: from then on
    /// nothing is queued and every visit says quit.
    quit: AtomicBool,
    /// Folders taken out of the walk with the ignore rules, to be walked
    /// without them.
    bare: Mutex<Vec<PathBuf>>,
    /// Entries looked at, at most, without the rules that were asked for.
    cap: Option<usize>,
    unruled: AtomicUsize,
    /// The cap was reached.
    cut: AtomicBool,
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
    walk_with(root, rules, visit, false)
}

/// [`walk`], and with `git_ignore` the walk leaves out what git leaves out:
/// `.gitignore` files (the start folder's and its subfolders', and those of
/// the folders above it up to the repository's top), `.git/info/exclude`. An
/// ignored entry never reaches the visitor, and an ignored folder is not
/// read. Like git it only counts inside a repository (a folder with `.git`,
/// found from the start folder upwards), so a stray `.gitignore` or a
/// `~/.gitignore` never hides anything outside one. The user's global
/// ignore file and `.ignore` files are not read.
///
/// With [`Rules::ignore_away`] no ignore file that is not downloaded is
/// read. One of the start folder or above turns the rules off for the whole
/// walk. A folder below with one is walked on its own afterwards, with all
/// it holds, and without any of the rules: more is shown, never less.
pub fn walk_with(root: &Path, rules: &Rules, visit: &Arc<dyn Visit>, git_ignore: bool) -> bool {
    // rules that were asked for and may not be read: what is walked without
    // them is capped
    let cap = rules
        .ignore_away
        .as_ref()
        .filter(|_| git_ignore)
        .map(|git| git.cap);
    // the walker reads the ignore files of every folder above too
    let git_ignore = git_ignore
        && rules.ignore_away.as_ref().is_none_or(|away| {
            !crate::cloud::resolved(root)
                .ancestors()
                .any(|dir| ignore_files_away(dir, &*away.away))
        });
    let shared = Arc::new(Walk {
        rules: rules.clone(),
        visit: Arc::clone(visit),
        quit: AtomicBool::new(false),
        bare: Mutex::default(),
        cap,
        unruled: AtomicUsize::new(0),
        cut: AtomicBool::new(false),
    });
    run_walker(&shared, root, git_ignore);
    // (no more are found in these: they are walked without the rules)
    let bare = std::mem::take(&mut *shared.bare.lock().unwrap_or_else(|e| e.into_inner()));
    let apart = !bare.is_empty();
    for dir in bare {
        if shared.over() || shared.cut.load(Relaxed) {
            break;
        }
        run_walker(&shared, &dir, false);
    }
    if cap.is_some() && (apart || !git_ignore) {
        visit.unruled(shared.cut.load(Relaxed));
    }
    !shared.quit.load(Relaxed)
}

/// Is one of the files git's rules are read from in `dir` not downloaded
/// (asked in the order in which looking further would download a folder)?
/// The files are those the `ignore` crate opens.
fn ignore_files_away(dir: &Path, away: &dyn Fn(&Path) -> bool) -> bool {
    let exclude_away = |git: &Path| {
        let info = git.join("info");
        away(&info) || away(&info.join("exclude"))
    };
    let git = dir.join(".git");
    // (`.jj` marks a repository too: the walker looks for it)
    if away(&dir.join(".gitignore")) || away(&dir.join(".jj")) || away(&git) {
        return true;
    }
    match std::fs::metadata(&git) {
        Ok(md) if md.is_dir() => exclude_away(&git),
        // a worktree or a submodule: the file names the folder
        Ok(md) if md.is_file() => {
            let Some(admin) =
                first_line(&git).and_then(|l| l.strip_prefix("gitdir: ").map(PathBuf::from))
            else {
                return false;
            };
            let common = admin.join("commondir");
            if away(&admin) || away(&common) {
                return true;
            }
            first_line(&common).is_some_and(|line| {
                let to = if line.starts_with('.') {
                    admin.join(line)
                } else {
                    PathBuf::from(line)
                };
                away(&to) || exclude_away(&to)
            })
        }
        _ => false,
    }
}

fn first_line(file: &Path) -> Option<String> {
    use std::io::{BufRead, Read};
    let file = std::fs::File::open(file).ok()?;
    let mut line = String::new();
    std::io::BufReader::new(file.take(64 * 1024))
        .read_line(&mut line)
        .ok()?;
    Some(line.trim_end_matches(['\n', '\r']).to_string())
}

/// One run of the walker below `root`.
fn run_walker(shared: &Arc<Walk>, root: &Path, git_ignore: bool) {
    let mut builder = WalkBuilder::new(root);
    let filter = Arc::clone(shared);
    builder
        .standard_filters(false)
        // git's own rules only (see `walk_with`); with the flag off these
        // are all off, as `standard_filters(false)` made them
        .git_ignore(git_ignore)
        .git_exclude(git_ignore)
        .parents(git_ignore)
        .follow_links(false)
        .threads(shared.rules.threads.clamp(1, MAX_THREADS))
        // Everything is decided here, before the entry is queued: the walker
        // reads a folder before it lets the visitor see it, so a folder
        // turned away later would have been opened all the same. (The start
        // folder is not asked.)
        .filter_entry(move |item| accept(&filter, item, git_ignore));
    builder.build_parallel().run(|| {
        let shared = Arc::clone(shared);
        Box::new(move |item| match entry(&shared, item) {
            _ if !git_ignore && shared.cut.load(Relaxed) => WalkState::Quit,
            Flow::Continue => WalkState::Continue,
            Flow::Skip => WalkState::Skip,
            Flow::Quit => {
                shared.stop();
                WalkState::Quit
            }
        })
    });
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
fn accept(w: &Walk, item: &ignore::DirEntry, git_ignore: bool) -> bool {
    if w.over() {
        return false;
    }
    let rules = &w.rules;
    let Some(ty) = item.file_type() else {
        return false;
    };
    if !git_ignore
        && let Some(cap) = w.cap
        && w.unruled.fetch_add(1, Relaxed) >= cap
    {
        w.cut.store(true, Relaxed);
        return false;
    }
    let link = ty.is_symlink();
    let name = item.file_name().to_string_lossy();
    let path = item.path();
    if !ty.is_dir() && !link {
        if !rules.files || hidden(rules, &name, item) {
            return false;
        }
        let kind = if ty.is_file() {
            LeafKind::File
        } else {
            LeafKind::Other
        };
        return queue_leaf(w, path, &name, false, kind);
    }
    if hidden(rules, &name, item) || ((rules.alias)(path) && !rules.keep.starts_with(path)) {
        return false;
    }
    let ask = || {
        let away = rules.away.as_ref().filter(|_| !link)?;
        let md = item.metadata().ok()?;
        away(path, &md).then_some(md)
    };
    // on Windows the listing told it, and any other look at the folder could
    // open it: asked first. Elsewhere it is an `lstat`, which may block.
    let mut away = if cfg!(windows) { ask() } else { None };
    let folder = Folder {
        path,
        name: &name,
        link,
        away: away.as_ref(),
    };
    let ready = || {
        // what is ready goes out before the next look at the disk
        w.visit.before_blocking() || {
            w.stop();
            false
        }
    };
    if link {
        // The name first: the target is looked at only for a link that
        // could matter (a dead mount stalls that look, and the folder).
        if !w.visit.link_path(path, &name) || !ready() {
            return false;
        }
        // what it leads to is not downloaded: told without following it
        if let Some(to) = rules.link_away.as_ref().and_then(|ask| ask(path)) {
            if to.dir {
                let md = item.metadata().ok();
                let folder = Folder {
                    away: md.as_ref(),
                    ..folder
                };
                if matches!(w.visit.folder(&folder), Flow::Quit) {
                    w.stop();
                }
                ready();
                return false;
            }
            return rules.files && queue_leaf(w, path, &name, true, LeafKind::File);
        }
        // a link is named when it leads to a folder, and never followed
        match std::fs::metadata(path) {
            Ok(m) if m.is_dir() => {
                if matches!(w.visit.folder(&folder), Flow::Quit) {
                    w.stop();
                }
                ready();
                return false;
            }
            _ if !rules.files => return false,
            Ok(m) => {
                let kind = if m.is_file() {
                    LeafKind::File
                } else {
                    LeafKind::Other
                };
                return queue_leaf(w, path, &name, true, kind);
            }
            Err(_) => return queue_leaf(w, path, &name, true, LeafKind::Dangling),
        }
    }
    match w.visit.folder(&folder) {
        Flow::Continue => {}
        Flow::Skip => return false,
        Flow::Quit => {
            w.stop();
            return false;
        }
    }
    if !cfg!(windows) && rules.away.is_some() {
        if !ready() {
            return false;
        }
        away = ask();
    }
    if away.is_some() {
        w.visit.not_downloaded(path);
        return false;
    }
    // The device is looked at (and the folder read, once it is queued) next:
    // both may block. Named already, so a folder on another device is found.
    if !(ready() && may_enter(&w.rules.allowed, w.rules.device.as_ref(), path)) {
        return false;
    }
    // Its ignore files are read with the folder, next: not downloaded, it is
    // walked apart, without them
    let apart = git_ignore
        && rules
            .ignore_away
            .as_ref()
            .is_some_and(|git| ignore_files_away(path, &*git.away));
    if apart {
        w.bare
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(path.to_path_buf());
    }
    !apart
}

/// Ask the visitor about a non-folder: is it queued.
fn queue_leaf(w: &Walk, path: &Path, name: &str, link: bool, kind: LeafKind) -> bool {
    match w.visit.leaf(&Leaf {
        path,
        name,
        link,
        kind,
    }) {
        Flow::Continue => true,
        Flow::Skip => false,
        Flow::Quit => {
            w.stop();
            false
        }
    }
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
    use std::sync::atomic::Ordering;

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
        /// Link names `link_named` refuses.
        refuse: Vec<String>,
        /// Names `leaf` drops (answers `Skip`).
        leaf_skip: Vec<String>,
        /// `leaf` calls: `name:kind` and `:link` for a link.
        leaves: Mutex<Vec<String>>,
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

        fn link_named(&self, name: &str) -> bool {
            self.log(format!("named:{name}"));
            !self.refuse.iter().any(|r| r == name)
        }

        fn leaf(&self, leaf: &Leaf) -> Flow {
            let link = if leaf.link { ":link" } else { "" };
            self.leaves
                .lock()
                .unwrap()
                .push(format!("{}:{:?}{link}", leaf.name, leaf.kind));
            if self.leaf_skip.iter().any(|s| s == leaf.name) {
                Flow::Skip
            } else {
                Flow::Continue
            }
        }

        fn before_blocking(&self) -> bool {
            self.log("blocking".into());
            true
        }

        fn unruled(&self, cut: bool) {
            self.log(format!("unruled:{cut}"));
        }

        fn not_downloaded(&self, path: &Path) {
            let name = path.file_name().unwrap().to_string_lossy();
            self.log(format!("away:{name}"));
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

    fn leaves(rec: &Rec) -> Vec<String> {
        let mut v = rec.leaves.lock().unwrap().clone();
        v.sort();
        v
    }

    fn files(rec: &Rec) -> Vec<String> {
        let mut v = rec.files.lock().unwrap().clone();
        v.sort();
        v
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
            away: None,
            link_away: None,
            ignore_away: None,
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

    /// A folder `real` with a file, a link to a file, a dangling link, a
    /// link to a folder, and (unix) a FIFO.
    #[cfg(unix)]
    fn odd_entries(root: &Path) {
        std::fs::create_dir(root.join("real")).unwrap();
        std::fs::write(root.join("file"), "x").unwrap();
        std::os::unix::fs::symlink(root.join("file"), root.join("to-file")).unwrap();
        std::os::unix::fs::symlink(root.join("gone"), root.join("dangling")).unwrap();
        std::os::unix::fs::symlink(root.join("real"), root.join("to-dir")).unwrap();
        let fifo = std::ffi::CString::new(root.join("pipe").to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
    }

    #[cfg(unix)]
    #[test]
    fn leaves_of_every_kind_are_seen_and_queued() {
        let t = tree(&[]);
        let root = t.path();
        odd_entries(root);
        let rec = Arc::new(Rec::default());
        let mut r = rules(root, one_device());
        r.files = true;
        assert!(go(root, &r, &rec));
        assert_eq!(
            leaves(&rec),
            [
                "dangling:Dangling:link",
                "file:File",
                "pipe:Other",
                "to-file:File:link",
            ],
            "a link to a folder is a folder, not a leaf"
        );
        // all of them reach `file`, links to files included
        assert_eq!(files(&rec), ["dangling", "file", "pipe", "to-file"]);
        assert_eq!(rec.of("folder:"), ["real", "to-dir"]);
    }

    #[test]
    fn a_leaf_the_visitor_drops_is_not_queued() {
        let t = tree(&["d"]);
        let root = t.path();
        for i in 0..20 {
            std::fs::write(root.join(format!("d/skip{i}")), "x").unwrap();
        }
        std::fs::write(root.join("d/keep"), "x").unwrap();
        let rec = Arc::new(Rec {
            leaf_skip: (0..20).map(|i| format!("skip{i}")).collect(),
            ..Rec::default()
        });
        let mut r = rules(root, one_device());
        r.files = true;
        assert!(go(root, &r, &rec));
        assert_eq!(leaves(&rec).len(), 21, "every one was looked at");
        assert_eq!(files(&rec), ["keep"], "only the kept one was queued");
    }

    #[test]
    fn ignore_files_hide_neither_folders_nor_files() {
        let t = tree(&[".git", "gone/in", "kept"]);
        let root = t.path();
        std::fs::write(root.join(".gitignore"), "gone/\n*.log\n").unwrap();
        std::fs::write(root.join(".ignore"), "kept/\n*.tmp\n").unwrap();
        for f in ["a.log", "b.tmp", "c.txt"] {
            std::fs::write(root.join(f), "x").unwrap();
        }
        let rec = Arc::new(Rec::default());
        let mut r = rules(root, one_device());
        r.files = true;
        assert!(go(root, &r, &rec));
        assert_eq!(rec.of("folder:"), ["gone", "in", "kept"]);
        assert!(rec.of("entered:").contains(&"gone".to_string()));
        assert_eq!(files(&rec), ["a.log", "b.tmp", "c.txt"]);
    }

    #[test]
    fn leaves_are_not_looked_at_without_files() {
        let t = tree(&["d"]);
        std::fs::write(t.path().join("d/f"), "x").unwrap();
        let rec = Arc::new(Rec::default());
        go(t.path(), &rules(t.path(), one_device()), &rec);
        assert!(leaves(&rec).is_empty());
    }

    #[test]
    fn hidden_leaves_are_not_looked_at() {
        let t = tree(&[]);
        std::fs::write(t.path().join(".dot"), "x").unwrap();
        std::fs::write(t.path().join("vis"), "x").unwrap();
        let rec = Arc::new(Rec::default());
        let mut r = rules(t.path(), one_device());
        r.files = true;
        go(t.path(), &r, &rec);
        assert_eq!(leaves(&rec), ["vis:File"]);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_whose_name_cannot_matter_is_not_looked_at() {
        let t = tree(&[]);
        let elsewhere = tree(&["real"]);
        let root = t.path();
        std::os::unix::fs::symlink(elsewhere.path().join("real"), root.join("nope")).unwrap();
        let r = Rules {
            threads: 1,
            ..rules(root, one_device())
        };
        // refused: no look at the disk (no `blocking`), not named as a folder
        let rec = Arc::new(Rec {
            refuse: vec!["nope".into()],
            ..Rec::default()
        });
        go(root, &r, &rec);
        let events = rec.events();
        assert!(events.contains(&"named:nope".to_string()), "{events:?}");
        assert!(!events.contains(&"blocking".to_string()), "{events:?}");
        assert!(!events.contains(&"folder:nope".to_string()), "{events:?}");
        // not refused: looked at and named
        let rec = Arc::new(Rec::default());
        go(root, &r, &rec);
        let events = rec.events();
        assert!(events.contains(&"blocking".to_string()), "{events:?}");
        assert!(events.contains(&"folder:nope".to_string()), "{events:?}");
    }

    /// A visitor that decides a link by its path.
    #[cfg(unix)]
    struct ByPath {
        asked: Mutex<Vec<(PathBuf, String)>>,
        blocking: AtomicUsize,
        named: Mutex<Vec<String>>,
    }

    #[cfg(unix)]
    impl Visit for ByPath {
        fn folder(&self, _f: &Folder) -> Flow {
            Flow::Continue
        }
        fn link_named(&self, name: &str) -> bool {
            self.named.lock().unwrap().push(name.to_string());
            true
        }
        fn link_path(&self, path: &Path, name: &str) -> bool {
            self.asked
                .lock()
                .unwrap()
                .push((path.to_path_buf(), name.to_string()));
            false
        }
        fn before_blocking(&self) -> bool {
            self.blocking.fetch_add(1, Ordering::SeqCst);
            true
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_link_is_decided_by_its_path_when_the_visitor_asks_for_it() {
        let t = tree(&["real"]);
        let root = t.path();
        std::os::unix::fs::symlink(root.join("real"), root.join("lnk")).unwrap();
        let r = Rules {
            threads: 1,
            ..rules(root, one_device())
        };
        let v = Arc::new(ByPath {
            asked: Mutex::default(),
            blocking: AtomicUsize::new(0),
            named: Mutex::default(),
        });
        let visit: Arc<dyn Visit> = Arc::clone(&v) as Arc<dyn Visit>;
        walk(root, &r, &visit);
        let asked = v.asked.lock().unwrap().clone();
        assert_eq!(asked, [(root.join("lnk"), "lnk".to_string())]);
        assert!(
            v.named.lock().unwrap().is_empty(),
            "the path replaced the name"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_refused_link_to_a_file_is_not_a_leaf_either() {
        let t = tree(&[]);
        let root = t.path();
        std::fs::write(root.join("file"), "x").unwrap();
        std::os::unix::fs::symlink(root.join("file"), root.join("nope")).unwrap();
        let rec = Arc::new(Rec {
            refuse: vec!["nope".into()],
            ..Rec::default()
        });
        let mut r = rules(root, one_device());
        r.files = true;
        go(root, &r, &rec);
        assert_eq!(leaves(&rec), ["file:File"]);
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

    fn go_git(root: &Path, rules: &Rules, rec: &Arc<Rec>, git_ignore: bool) -> bool {
        let visit: Arc<dyn Visit> = Arc::clone(rec) as Arc<dyn Visit>;
        walk_with(root, rules, &visit, git_ignore)
    }

    /// Folders (with a trailing `/`) and leaves the visitor was asked about.
    fn seen(rec: &Rec) -> Vec<String> {
        let mut v: Vec<String> = rec
            .of("folder:")
            .into_iter()
            .map(|f| format!("{f}/"))
            .chain(
                leaves(rec)
                    .into_iter()
                    .map(|l| l.split(':').next().unwrap_or_default().to_string()),
            )
            .collect();
        v.sort();
        v
    }

    fn repo() -> tempfile::TempDir {
        let t = tree(&[".git", "out/deep", "src/gen", "keep"]);
        let r = t.path();
        std::fs::write(r.join(".gitignore"), "out/\n*.log\n").unwrap();
        std::fs::write(r.join("src/.gitignore"), "gen/\n").unwrap();
        for f in [
            "a.rs",
            "a.log",
            "out/x.txt",
            "out/deep/y.txt",
            "src/b.rs",
            "src/b.log",
            "src/gen/z.txt",
            "keep/k.txt",
        ] {
            std::fs::write(r.join(f), "").unwrap();
        }
        t
    }

    fn files_rules(root: &Path) -> Rules {
        Rules {
            files: true,
            hidden: true,
            ..rules(root, one_device())
        }
    }

    fn names(v: &[&str]) -> Vec<String> {
        let mut v: Vec<String> = v.iter().map(|s| s.to_string()).collect();
        v.sort();
        v
    }

    #[test]
    fn git_ignore_leaves_out_what_git_leaves_out_and_never_reads_it() {
        let t = repo();
        let root = t.path();
        let rec = Arc::new(Rec::default());
        assert!(go_git(root, &files_rules(root), &rec, true));
        assert_eq!(
            seen(&rec),
            names(&[
                ".git/",
                ".gitignore",
                "a.rs",
                "keep/",
                "k.txt",
                "src/",
                ".gitignore",
                "b.rs"
            ])
        );
        // an ignored folder is not read either
        assert_eq!(rec.of("entered:").len(), 4, "{:?}", rec.of("entered:"));
    }

    #[test]
    fn without_git_ignore_everything_is_seen_as_before() {
        let t = repo();
        let root = t.path();
        let rec = Arc::new(Rec::default());
        assert!(go_git(root, &files_rules(root), &rec, false));
        let all = seen(&rec);
        for n in [
            "out/", "deep/", "gen/", "x.txt", "y.txt", "z.txt", "a.log", "b.log",
        ] {
            assert!(all.contains(&n.to_string()), "{n} in {all:?}");
        }
        let plain = Arc::new(Rec::default());
        assert!(go(root, &files_rules(root), &plain));
        assert_eq!(seen(&plain), all, "walk is walk_with(.., false)");
    }

    #[test]
    fn git_ignore_works_from_a_folder_inside_the_repository() {
        let t = repo();
        let start = t.path().join("src");
        let rec = Arc::new(Rec::default());
        assert!(go_git(&start, &files_rules(&start), &rec, true));
        // src/.gitignore (gen/) and the repository's (*.log) both count
        assert_eq!(seen(&rec), names(&[".gitignore", "b.rs"]));
    }

    #[test]
    fn a_gitignore_outside_a_repository_hides_nothing() {
        let t = tree(&["out", "keep"]);
        let r = t.path();
        // A home folder kept in git puts the temp folder inside a repository
        // (seen on the Windows test machine): nothing to check there.
        if let Some(repo) = r.ancestors().find(|d| d.join(".git").exists()) {
            eprintln!("skipped: {} is a repository", repo.display());
            return;
        }
        std::fs::write(r.join(".gitignore"), "out/\n*.log\n").unwrap();
        std::fs::write(r.join("a.log"), "").unwrap();
        std::fs::write(r.join("out/x.txt"), "").unwrap();
        let rec = Arc::new(Rec::default());
        assert!(go_git(r, &files_rules(r), &rec, true));
        let all = seen(&rec);
        for n in ["out/", "x.txt", "a.log"] {
            assert!(all.contains(&n.to_string()), "{n} in {all:?}");
        }
    }

    #[test]
    fn git_ignore_still_follows_the_hidden_rule_and_cancel() {
        let t = repo();
        let root = t.path();
        let rec = Arc::new(Rec::default());
        let rules = Rules {
            hidden: false,
            ..files_rules(root)
        };
        assert!(go_git(root, &rules, &rec, true));
        assert_eq!(
            seen(&rec),
            names(&["a.rs", "keep/", "k.txt", "src/", "b.rs"])
        );
        let rules = files_rules(root);
        rules.cancel.store(true, Ordering::Relaxed);
        let rec = Arc::new(Rec::default());
        assert!(!go_git(root, &rules, &rec, true), "cancelled");
        assert!(seen(&rec).is_empty());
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

    #[test]
    fn a_folder_that_is_not_downloaded_is_named_and_not_entered() {
        let t = tree(&["here/in", "한 글 it's/deep", "far/x"]);
        let root = t.path();
        let asked = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&asked);
        let mut r = rules(root, {
            let log = Arc::clone(&asked);
            Arc::new(move |p: &Path| {
                log.lock().unwrap().push(p.to_path_buf());
                Some(1)
            })
        });
        r.away = Some(Arc::new(|p, _| {
            p.ends_with("한 글 it's") || p.ends_with("far")
        }));
        let rec = Arc::new(Rec {
            skip: vec!["far".into()],
            ..Rec::default()
        });
        assert!(go(root, &r, &rec));
        let mut named = rec.of("folder:");
        named.sort();
        assert_eq!(named, ["far", "here", "in", "한 글 it's"]);
        let mut entered = rec.of("entered:");
        entered.retain(|n| *n != own_name(&t));
        entered.sort();
        assert_eq!(entered, ["here", "in"]);
        // told once, and not of one the visitor had no use for
        assert_eq!(rec.of("away:"), ["한 글 it's"]);
        let asked = log.lock().unwrap();
        assert!(
            !asked.iter().any(|p| p.ends_with("한 글 it's")),
            "{asked:?}"
        );
    }

    /// Elsewhere than on Windows the question is a look at the disk, which
    /// may block: the folder is named and what is ready is sent before it.
    #[cfg(unix)]
    #[test]
    fn a_folder_is_named_before_it_is_asked_about() {
        let t = tree(&["a"]);
        let rec = Arc::new(Rec::default());
        let mut r = rules(t.path(), one_device());
        let log = Arc::downgrade(&rec);
        r.away = Some(Arc::new(move |_, _| {
            if let Some(rec) = log.upgrade() {
                rec.log("asked".into());
            }
            false
        }));
        assert!(go(t.path(), &r, &rec));
        let events = rec.events();
        let at = |e: &str| events.iter().position(|x| x == e).unwrap();
        assert!(at("folder:a") < at("asked"), "{events:?}");
        assert_eq!(events[at("asked") - 1], "blocking");
        assert!(at("asked") < at("entered:a"));
    }

    #[cfg(unix)]
    #[test]
    fn a_link_to_a_marked_folder_is_named_and_its_target_not_looked_at() {
        let t = tree(&["here"]);
        let root = t.path();
        // a target that is not there: a look at it would make it dangling
        std::os::unix::fs::symlink("gone", root.join("to far")).unwrap();
        let mut r = files_rules(root);
        r.link_away = Some(Arc::new(|p| {
            p.ends_with("to far").then(|| crate::cloud::ListedEntry {
                dir: true,
                ..Default::default()
            })
        }));
        let rec = Arc::new(Rec::default());
        assert!(go(root, &r, &rec));
        assert_eq!(rec.of("folder:"), ["here", "to far"]);
        assert!(leaves(&rec).is_empty(), "{:?}", leaves(&rec));
    }

    /// The rules of a walk that is told `away` of ignore files ending so.
    fn ignore_rules(root: &Path, away: &'static str) -> Rules {
        Rules {
            ignore_away: Some(GitAway {
                away: Arc::new(move |p| p.ends_with(away)),
                cap: 1000,
            }),
            ..files_rules(root)
        }
    }

    #[test]
    fn an_ignore_file_of_the_start_folder_that_is_away_turns_the_rules_off() {
        for away in [".gitignore", ".git/info/exclude", ".git", ".jj"] {
            let t = repo();
            let rec = Arc::new(Rec::default());
            assert!(go_git(t.path(), &ignore_rules(t.path(), away), &rec, true));
            let all = seen(&rec);
            for n in ["a.log", "out/", "gen/"] {
                assert!(all.contains(&n.to_string()), "{away}: {n} in {all:?}");
            }
        }
    }

    #[test]
    fn a_folder_with_an_ignore_file_that_is_away_is_walked_without_the_rules() {
        let t = repo();
        let rec = Arc::new(Rec::default());
        let rules = ignore_rules(t.path(), "src/.gitignore");
        assert!(go_git(t.path(), &rules, &rec, true));
        let all = seen(&rec);
        // below `src` nothing is left out; elsewhere the rules hold
        for n in ["gen/", "z.txt", "b.log", "b.rs"] {
            assert!(all.contains(&n.to_string()), "{n} in {all:?}");
        }
        for n in ["out/", "a.log"] {
            assert!(!all.contains(&n.to_string()), "{n} in {all:?}");
        }
        assert_eq!(all.iter().filter(|n| *n == "b.rs").count(), 1);
    }

    #[test]
    fn the_exclude_file_of_a_worktree_is_asked_about_too() {
        let t = tree(&["main/worktrees/w", "main/info", "w"]);
        let r = t.path();
        let admin = r.join("main/worktrees/w");
        std::fs::write(r.join("w/.git"), format!("gitdir: {}\n", admin.display())).unwrap();
        std::fs::write(admin.join("commondir"), "../..\n").unwrap();
        std::fs::write(r.join("main/info/exclude"), "a.log\n").unwrap();
        std::fs::write(r.join("w/a.log"), "").unwrap();
        let root = r.join("w");
        let rec = Arc::new(Rec::default());
        assert!(go_git(&root, &files_rules(&root), &rec, true));
        assert!(!seen(&rec).contains(&"a.log".to_string()), "control");
        let rec = Arc::new(Rec::default());
        assert!(go_git(
            &root,
            &ignore_rules(&root, "info/exclude"),
            &rec,
            true
        ));
        assert!(seen(&rec).contains(&"a.log".to_string()));
    }

    fn capped_rules(root: &Path, away: &'static str, cap: usize) -> Rules {
        let mut r = ignore_rules(root, away);
        r.ignore_away.as_mut().unwrap().cap = cap;
        r
    }

    #[test]
    fn a_walk_that_cannot_read_the_rules_is_capped_and_says_so() {
        let t = repo();
        let root = t.path();
        let rec = Arc::new(Rec::default());
        assert!(go_git(
            root,
            &capped_rules(root, ".gitignore", 1000),
            &rec,
            true
        ));
        assert_eq!(rec.of("unruled:"), ["false"]);
        let rec = Arc::new(Rec::default());
        assert!(go_git(
            root,
            &capped_rules(root, ".gitignore", 3),
            &rec,
            true
        ));
        assert_eq!(rec.of("unruled:"), ["true"]);
        assert!(seen(&rec).len() <= 3, "{:?}", seen(&rec));
        // with the rules read, or not asked for, nothing is told
        for (away, git) in [("nothing", true), (".gitignore", false)] {
            let rec = Arc::new(Rec::default());
            assert!(go_git(root, &capped_rules(root, away, 3), &rec, git));
            assert!(rec.of("unruled:").is_empty(), "{away} {git}");
        }
    }

    #[test]
    fn the_cap_is_only_on_what_is_walked_without_the_rules() {
        let t = repo();
        let root = t.path();
        let rec = Arc::new(Rec::default());
        let rules = capped_rules(root, "src/.gitignore", 1);
        assert!(go_git(root, &rules, &rec, true));
        assert_eq!(rec.of("unruled:"), ["true"]);
        let all = seen(&rec);
        for n in ["a.rs", "k.txt", "src/"] {
            assert!(all.contains(&n.to_string()), "{n} in {all:?}");
        }
        let below = ["b.rs", "b.log", "gen/", ".gitignore"];
        let found = all.iter().filter(|n| below.contains(&n.as_str())).count();
        // the root has one `.gitignore` of its own
        assert!(found <= 2, "{all:?}");
    }
}
