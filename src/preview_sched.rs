//! Scheduling logic for the preview worker: a cap on running workers, a
//! result cache and the read-ahead pick. Pure state, no IO and no threads;
//! `app.rs` wires it to the real workers.
//!
//! Paths are always handed in complete by the caller (never `cwd + name`
//! built here), so a virtual listing can name the real file.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::SystemTime;

use crate::preview::Preview;

/// Preview workers that may run at once. A worker stuck on a slow mount is
/// not waited for, but the threads must not pile up: three is enough to
/// ride over a couple of stuck reads and still bounds the cost.
pub const MAX_WORKERS: usize = 3;
/// Cached previews kept (a preview is at most ~200 short lines).
pub const CACHE_ENTRIES: usize = 64;
/// Rough bytes the cached previews may hold together.
pub const CACHE_BYTES: usize = 4 * 1024 * 1024;

/// Runs a read; a panic becomes an error result, so the worker still
/// reports back and frees its slot.
pub fn guarded(read: impl FnOnce() -> Preview) -> Preview {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(read)).unwrap_or_else(|_| {
        Preview::Error(crate::i18n::t("미리보기 실패", "Preview failed").into())
    })
}

/// Counts running workers against a cap.
#[derive(Debug)]
pub struct Workers {
    running: usize,
    max: usize,
}

impl Workers {
    pub fn new(max: usize) -> Self {
        Self { running: 0, max }
    }

    /// Takes a slot when one is free.
    pub fn try_start(&mut self) -> bool {
        if self.running < self.max {
            self.running += 1;
            true
        } else {
            false
        }
    }

    /// A worker reported back (its result may be stale; the slot is free).
    pub fn finish(&mut self) {
        self.running = self.running.saturating_sub(1);
    }

    pub fn running(&self) -> usize {
        self.running
    }
}

/// What a cached preview is valid for: the file as the panel listing saw
/// it. A file that changed has another size or time and so misses.
/// Local files only (a remote or archive entry is never keyed).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CacheKey {
    path: PathBuf,
    size: u64,
    modified: SystemTime,
}

impl CacheKey {
    /// `None` without a modified time: such a file is not cached.
    pub fn new(path: PathBuf, size: u64, modified: Option<SystemTime>) -> Option<Self> {
        Some(Self {
            path,
            size,
            modified: modified?,
        })
    }
}

fn approx_bytes(p: &Preview) -> usize {
    let base = std::mem::size_of::<Preview>() + 64;
    match p {
        Preview::Text { lines, .. } => base + lines.iter().map(|l| l.len() + 24).sum::<usize>(),
        Preview::Error(s) | Preview::Info(s) => base + s.len(),
        _ => base,
    }
}

/// Least-recently-used cache of finished previews, bounded by entry count
/// and by an approximate byte total.
#[derive(Debug)]
pub struct PreviewCache {
    map: HashMap<CacheKey, (Preview, usize, u64)>,
    max_entries: usize,
    max_bytes: usize,
    bytes: usize,
    clock: u64,
}

impl PreviewCache {
    pub fn new(max_entries: usize, max_bytes: usize) -> Self {
        Self {
            map: HashMap::new(),
            max_entries,
            max_bytes,
            bytes: 0,
            clock: 0,
        }
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    pub fn bytes(&self) -> usize {
        self.bytes
    }

    /// Present, without counting as a use.
    pub fn contains(&self, key: &CacheKey) -> bool {
        self.map.contains_key(key)
    }

    pub fn get(&mut self, key: &CacheKey) -> Option<Preview> {
        self.clock += 1;
        let clock = self.clock;
        let (p, _, used) = self.map.get_mut(key)?;
        *used = clock;
        Some(p.clone())
    }

    /// Errors are never kept (the next try may succeed), nor is a preview
    /// bigger than the whole budget.
    pub fn put(&mut self, key: CacheKey, preview: Preview) {
        let bytes = approx_bytes(&preview);
        if matches!(preview, Preview::Error(_)) || bytes > self.max_bytes {
            return;
        }
        if let Some((_, old, _)) = self.map.remove(&key) {
            self.bytes -= old;
        }
        self.clock += 1;
        self.map.insert(key, (preview, bytes, self.clock));
        self.bytes += bytes;
        while self.map.len() > self.max_entries || self.bytes > self.max_bytes {
            let Some(oldest) = self
                .map
                .iter()
                .min_by_key(|(_, (_, _, used))| *used)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            if let Some((_, b, _)) = self.map.remove(&oldest) {
                self.bytes -= b;
            }
        }
    }
}

/// A neighbour worth reading ahead: its real path and cache key.
#[derive(Debug, Clone)]
pub struct Candidate {
    pub path: PathBuf,
    pub key: CacheKey,
}

/// Read-ahead bookkeeping: one read at a time, nothing tried twice for the
/// same cursor position (a failed read is not cached, so it must not loop).
#[derive(Debug, Default)]
pub struct Preloader {
    running: bool,
    tried: Vec<CacheKey>,
}

impl Preloader {
    /// The first candidate to read now, marking it started; `None` while a
    /// read runs or when everything is cached or tried.
    pub fn next(&mut self, cands: &[Candidate], cache: &PreviewCache) -> Option<Candidate> {
        if self.running {
            return None;
        }
        let c = cands
            .iter()
            .find(|c| !cache.contains(&c.key) && !self.tried.contains(&c.key))?;
        self.running = true;
        self.tried.push(c.key.clone());
        Some(c.clone())
    }

    pub fn finish(&mut self) {
        self.running = false;
    }

    /// The cursor moved: forget what was tried.
    pub fn reset(&mut self) {
        self.tried.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::preview::Preview;
    use std::path::PathBuf;
    use std::time::{Duration, SystemTime};

    fn key(name: &str, size: u64, secs: u64) -> CacheKey {
        CacheKey::new(
            PathBuf::from(format!("/d/{name}")),
            size,
            Some(SystemTime::UNIX_EPOCH + Duration::from_secs(secs)),
        )
        .unwrap()
    }

    fn text(s: &str) -> Preview {
        Preview::Text {
            lines: vec![s.into()],
            truncated: false,
        }
    }

    #[test]
    fn a_key_needs_a_modified_time() {
        assert!(CacheKey::new(PathBuf::from("/a"), 1, None).is_none());
    }

    #[test]
    fn workers_stop_at_the_cap_and_free_a_slot_on_finish() {
        let mut w = Workers::new(3);
        assert!(w.try_start() && w.try_start() && w.try_start());
        assert!(!w.try_start(), "the fourth waits");
        assert_eq!(w.running(), 3);
        w.finish();
        assert!(w.try_start());
        for _ in 0..10 {
            w.finish();
        }
        assert_eq!(w.running(), 0, "finish never goes below zero");
    }

    #[test]
    fn the_cache_hits_only_on_the_same_size_and_time() {
        let mut c = PreviewCache::new(8, 1 << 20);
        c.put(key("a", 5, 1), text("x"));
        assert_eq!(c.get(&key("a", 5, 1)), Some(text("x")));
        assert_eq!(c.get(&key("a", 6, 1)), None, "size changed");
        assert_eq!(c.get(&key("a", 5, 2)), None, "time changed");
        assert_eq!(c.get(&key("b", 5, 1)), None, "other path");
    }

    #[test]
    fn errors_are_never_cached() {
        let mut c = PreviewCache::new(8, 1 << 20);
        c.put(key("a", 5, 1), Preview::Error("boom".into()));
        assert_eq!(c.len(), 0);
        assert!(!c.contains(&key("a", 5, 1)));
    }

    #[test]
    fn the_least_recently_used_entry_goes_first() {
        let mut c = PreviewCache::new(2, 1 << 20);
        c.put(key("a", 1, 1), text("a"));
        c.put(key("b", 1, 1), text("b"));
        assert!(c.get(&key("a", 1, 1)).is_some()); // a is now newer than b
        c.put(key("c", 1, 1), text("c"));
        assert_eq!(c.len(), 2);
        assert!(c.contains(&key("a", 1, 1)));
        assert!(!c.contains(&key("b", 1, 1)));
        assert!(c.contains(&key("c", 1, 1)));
    }

    #[test]
    fn the_byte_budget_evicts_old_entries_and_skips_huge_ones() {
        let big = |n: usize| text(&"x".repeat(n));
        let mut c = PreviewCache::new(100, 1000);
        c.put(key("a", 1, 1), big(300));
        c.put(key("b", 1, 1), big(300));
        c.put(key("c", 1, 1), big(300));
        assert!(
            !c.contains(&key("a", 1, 1)),
            "oldest dropped for the budget"
        );
        assert!(c.contains(&key("b", 1, 1)) && c.contains(&key("c", 1, 1)));
        c.put(key("huge", 1, 1), big(5000));
        assert!(
            !c.contains(&key("huge", 1, 1)),
            "larger than the whole budget"
        );
        assert!(c.bytes() <= 1000);
    }

    #[test]
    fn putting_a_key_again_replaces_it_without_double_counting() {
        let mut c = PreviewCache::new(8, 1 << 20);
        c.put(key("a", 1, 1), text("old"));
        let one = c.bytes();
        c.put(key("a", 1, 1), text("old"));
        assert_eq!((c.len(), c.bytes()), (1, one));
    }

    fn cand(name: &str) -> Candidate {
        Candidate {
            path: PathBuf::from(format!("/d/{name}")),
            key: key(name, 1, 1),
        }
    }

    #[test]
    fn the_preloader_takes_the_first_candidate_not_cached_yet() {
        let mut c = PreviewCache::new(8, 1 << 20);
        let mut p = Preloader::default();
        c.put(key("below", 1, 1), text("b"));
        let got = p.next(&[cand("below"), cand("above")], &c).unwrap();
        assert_eq!(got.path, PathBuf::from("/d/above"));
    }

    #[test]
    fn the_preloader_runs_one_at_a_time_and_does_not_retry_a_failure() {
        let c = PreviewCache::new(8, 1 << 20);
        let mut p = Preloader::default();
        let cands = [cand("below"), cand("above")];
        assert_eq!(p.next(&cands, &c).unwrap().path, PathBuf::from("/d/below"));
        assert!(p.next(&cands, &c).is_none(), "one at a time");
        p.finish();
        // `below` produced nothing cacheable (an error): move on, do not loop
        assert_eq!(p.next(&cands, &c).unwrap().path, PathBuf::from("/d/above"));
        p.finish();
        assert!(p.next(&cands, &c).is_none());
        p.reset();
        assert!(
            p.next(&cands, &c).is_some(),
            "a new cursor position starts over"
        );
    }
}

/// The scheduler wired into the app: stuck workers, the cache, read-ahead.
#[cfg(test)]
mod app_tests {
    use crate::app::App;
    use crate::config::Mode;
    use crate::preview::Preview;
    use std::collections::HashMap;
    use std::fs;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Condvar, Mutex};
    use std::time::{Duration, Instant};

    /// A runner that counts reads per file name and holds back the names
    /// in `held` until released.
    #[derive(Default)]
    struct Probe {
        calls: Mutex<HashMap<String, usize>>,
        held: Mutex<Vec<String>>,
        gate: Condvar,
        entered: AtomicUsize,
        fail_first: Mutex<Vec<String>>,
    }

    impl Probe {
        fn count(&self, name: &str) -> usize {
            *self.calls.lock().unwrap().get(name).unwrap_or(&0)
        }
        fn hold(&self, names: &[&str]) {
            *self.held.lock().unwrap() = names.iter().map(|s| s.to_string()).collect();
        }
        fn release(&self) {
            self.held.lock().unwrap().clear();
            self.gate.notify_all();
        }
        fn run(&self, p: &std::path::Path) -> Preview {
            let name = p.file_name().unwrap().to_string_lossy().into_owned();
            *self.calls.lock().unwrap().entry(name.clone()).or_default() += 1;
            self.entered.fetch_add(1, Ordering::SeqCst);
            let mut held = self.held.lock().unwrap();
            while held.contains(&name) {
                held = self.gate.wait(held).unwrap();
            }
            drop(held);
            let mut ff = self.fail_first.lock().unwrap();
            if let Some(i) = ff.iter().position(|n| *n == name) {
                ff.remove(i);
                return Preview::Error("first try fails".into());
            }
            Preview::Text {
                lines: vec![format!("content of {name}")],
                truncated: false,
            }
        }
    }

    fn setup(files: &[&str]) -> (tempfile::TempDir, App, Arc<Probe>) {
        let t = tempfile::tempdir().unwrap();
        for f in files {
            fs::write(t.path().join(f), "x").unwrap();
        }
        let mut app = App::new(t.path().to_path_buf(), t.path().to_path_buf());
        app.set_mode(Mode::Dev);
        app.preview_debounce = Duration::ZERO;
        app.preview.ahead_delay = Duration::ZERO;
        let probe = Arc::new(Probe::default());
        let p = Arc::clone(&probe);
        app.preview_runner = Arc::new(move |path| p.run(path));
        (t, app, probe)
    }

    fn cursor_to(app: &mut App, name: &str) {
        let panel = app.active_panel_mut();
        panel.cursor = panel.entries.iter().position(|e| e.name == name).unwrap();
    }

    fn wait_until(app: &mut App, what: &str, mut ok: impl FnMut(&mut App) -> bool) {
        let start = Instant::now();
        loop {
            app.tick();
            if ok(app) {
                return;
            }
            assert!(
                start.elapsed() < Duration::from_secs(5),
                "timed out: {what}"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn shows(app: &App, name: &str) -> bool {
        matches!(app.preview_shown(), Some(Preview::Text { lines, .. })
            if lines[0] == format!("content of {name}"))
    }

    fn show(app: &mut App, name: &str) {
        cursor_to(app, name);
        wait_until(app, name, |a| shows(a, name));
    }

    #[test]
    fn a_stuck_worker_does_not_block_the_preview_of_the_next_position() {
        let (_t, mut app, probe) = setup(&["a.txt", "b.txt"]);
        probe.hold(&["a.txt"]);
        cursor_to(&mut app, "a.txt");
        wait_until(&mut app, "a started", |_| probe.count("a.txt") == 1);
        show(&mut app, "b.txt");
        probe.release();
    }

    #[test]
    fn running_workers_never_exceed_the_cap_and_the_newest_waits_its_turn() {
        let names = ["a.txt", "b.txt", "c.txt", "d.txt", "e.txt"];
        let (_t, mut app, probe) = setup(&names);
        probe.hold(&names);
        for n in &names[..4] {
            cursor_to(&mut app, n);
            app.tick();
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(
            probe.entered.load(Ordering::SeqCst),
            super::MAX_WORKERS,
            "the fourth position waits for a free slot"
        );
        cursor_to(&mut app, "e.txt");
        for _ in 0..5 {
            app.tick();
        }
        assert_eq!(probe.entered.load(Ordering::SeqCst), super::MAX_WORKERS);
        probe.release();
        wait_until(&mut app, "newest shown", |a| shows(a, "e.txt"));
        assert_eq!(probe.count("d.txt"), 0, "skipped positions are not read");
    }

    #[test]
    fn a_stale_result_does_not_cover_the_newer_position() {
        let (_t, mut app, probe) = setup(&["a.txt", "b.txt"]);
        probe.hold(&["a.txt"]);
        show_after_stuck(&mut app, &probe);
        probe.release();
        for _ in 0..20 {
            app.tick();
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(shows(&app, "b.txt"), "{:?}", app.preview_shown());
    }

    fn show_after_stuck(app: &mut App, probe: &Probe) {
        cursor_to(app, "a.txt");
        wait_until(app, "a started", |_| probe.count("a.txt") == 1);
        show(app, "b.txt");
    }

    #[test]
    fn coming_back_to_a_file_shows_it_from_the_cache_without_reading() {
        let (_t, mut app, probe) = setup(&["a.txt", "b.txt", "c.txt", "d.txt"]);
        show(&mut app, "a.txt");
        show(&mut app, "d.txt");
        let before = probe.count("a.txt");
        cursor_to(&mut app, "a.txt");
        app.tick();
        assert!(shows(&app, "a.txt"), "no waiting for a worker");
        assert_eq!(probe.count("a.txt"), before);
    }

    #[test]
    fn a_file_whose_size_changed_is_read_again_after_the_list_reloads() {
        let (_t, mut app, probe) = setup(&["a.txt", "b.txt", "c.txt", "d.txt"]);
        show(&mut app, "a.txt");
        show(&mut app, "d.txt");
        let before = probe.count("a.txt");
        let path = app.active_panel().cwd.join("a.txt");
        fs::write(&path, "now much longer").unwrap();
        app.active_panel_mut().reload();
        cursor_to(&mut app, "a.txt");
        app.tick();
        assert!(!shows(&app, "a.txt"), "a changed file must not hit");
        wait_until(&mut app, "a again", |a| shows(a, "a.txt"));
        assert_eq!(probe.count("a.txt"), before + 1);
    }

    #[test]
    fn an_unchanged_file_still_hits_after_the_list_reloads() {
        let (_t, mut app, probe) = setup(&["a.txt", "b.txt", "c.txt", "d.txt"]);
        show(&mut app, "a.txt");
        show(&mut app, "d.txt");
        let before = probe.count("a.txt");
        app.active_panel_mut().reload();
        cursor_to(&mut app, "a.txt");
        app.tick();
        assert!(shows(&app, "a.txt"));
        assert_eq!(probe.count("a.txt"), before);
    }

    #[test]
    fn an_error_result_is_not_cached() {
        let (_t, mut app, probe) = setup(&["a.txt", "b.txt", "c.txt", "d.txt"]);
        *probe.fail_first.lock().unwrap() = vec!["a.txt".into()];
        cursor_to(&mut app, "a.txt");
        wait_until(&mut app, "error shown", |a| {
            matches!(a.preview_shown(), Some(Preview::Error(_)))
        });
        show(&mut app, "d.txt");
        show(&mut app, "a.txt");
        assert_eq!(probe.count("a.txt"), 2, "read again, not served from cache");
    }

    #[test]
    fn once_the_current_preview_is_up_the_neighbours_are_read_ahead() {
        let (_t, mut app, probe) = setup(&["a.txt", "b.txt", "c.txt", "d.txt", "e.txt"]);
        show(&mut app, "c.txt");
        wait_until(&mut app, "both neighbours read", |_| {
            probe.count("b.txt") == 1 && probe.count("d.txt") == 1
        });
        for _ in 0..10 {
            app.tick();
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!((probe.count("a.txt"), probe.count("e.txt")), (0, 0));
        // stepping down now needs no worker
        cursor_to(&mut app, "d.txt");
        app.tick();
        assert!(shows(&app, "d.txt"));
    }

    #[test]
    fn read_ahead_skips_folders_and_the_parent_row() {
        let t = tempfile::tempdir().unwrap();
        fs::create_dir(t.path().join("adir")).unwrap();
        fs::write(t.path().join("adir/in.txt"), "x").unwrap();
        fs::write(t.path().join("b.txt"), "x").unwrap();
        let mut app = App::new(t.path().to_path_buf(), t.path().to_path_buf());
        app.set_mode(Mode::Dev);
        app.preview_debounce = Duration::ZERO;
        app.preview.ahead_delay = Duration::ZERO;
        let probe = Arc::new(Probe::default());
        let p = Arc::clone(&probe);
        app.preview_runner = Arc::new(move |path| p.run(path));
        show(&mut app, "b.txt");
        for _ in 0..15 {
            app.tick();
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(probe.entered.load(Ordering::SeqCst), 1, "only b.txt itself");
    }

    #[test]
    fn a_read_ahead_in_progress_does_not_delay_the_users_next_position() {
        let (_t, mut app, probe) = setup(&["a.txt", "b.txt", "c.txt", "d.txt", "e.txt"]);
        probe.hold(&["d.txt"]);
        show(&mut app, "c.txt");
        wait_until(&mut app, "read-ahead of d is stuck", |_| {
            probe.count("d.txt") == 1
        });
        show(&mut app, "e.txt");
        probe.release();
    }

    #[test]
    fn nothing_is_read_ahead_while_no_preview_is_on_screen() {
        let (_t, mut app, probe) = setup(&["a.txt", "b.txt", "c.txt"]);
        app.set_mode(Mode::Classic);
        cursor_to(&mut app, "b.txt");
        for _ in 0..15 {
            app.tick();
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(probe.entered.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn names_with_spaces_korean_and_quotes_are_read_ahead_by_their_real_path() {
        let (_t, mut app, probe) = setup(&["a b.txt", "b한글'\".txt", "zz.txt"]);
        show(&mut app, "a b.txt");
        wait_until(&mut app, "neighbour read", |_| {
            probe.count("b한글'\".txt") == 1
        });
    }

    #[test]
    fn the_read_ahead_waits_until_the_cursor_has_rested() {
        let (_t, mut app, probe) = setup(&["a.txt", "b.txt", "c.txt"]);
        app.preview.ahead_delay = Duration::from_secs(3600);
        show(&mut app, "b.txt");
        for _ in 0..10 {
            app.tick();
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(probe.entered.load(Ordering::SeqCst), 1);
    }
}
