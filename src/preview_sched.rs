//! Scheduling logic for the preview worker: a cap on running workers, a
//! result cache and the read-ahead pick. Pure state, no IO and no threads;
//! `app.rs` wires it to the real workers.
//!
//! Paths are always handed in complete by the caller (never `cwd + name`
//! built here), so a virtual listing can name the real file.

use crate::config::ImagePreview;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime};

use crate::preview::Preview;

/// Preview workers that may run at once. A worker stuck on a slow mount is
/// not waited for, but the threads must not pile up: three is enough to
/// ride over a couple of stuck reads and still bounds the cost.
pub const MAX_WORKERS: usize = 3;
/// Workers past [`STUCK_AFTER`] that are given up and left to finish.
pub const MAX_ABANDONED: usize = 3;
/// A local read running this long is taken as stuck (a hung mount).
pub const STUCK_AFTER: Duration = Duration::from_secs(10);
/// A remote read has its own 30 s ssh timeout: it is only given up after.
pub const REMOTE_STUCK_AFTER: Duration = Duration::from_secs(40);
/// Cached previews kept (a preview is at most ~200 short lines).
pub const CACHE_ENTRIES: usize = 64;
/// Rough bytes the cached previews may hold together.
pub const CACHE_BYTES: usize = 16 * 1024 * 1024;
/// The same in `hdir-gui`, whose pictures are bigger.
pub const WINDOW_CACHE_BYTES: usize = 48 * 1024 * 1024;

/// Runs a read; a panic becomes an error result, so the worker still
/// reports back and frees its slot.
pub fn guarded(read: impl FnOnce() -> Preview) -> Preview {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(read)).unwrap_or_else(|_| {
        Preview::Error(crate::i18n::t("미리보기 실패", "Preview failed").into())
    })
}

/// Counts running workers against a cap. A worker past its own deadline
/// is given up (its slot freed) so a slow mount does not hold the preview,
/// but at most `max_abandoned` such threads are left behind: threads stay
/// bounded by `max + max_abandoned`. When every slot and every abandoned
/// place is taken by reads that never end, nothing new starts
/// ([`Self::locked`]) until one of them does.
#[derive(Debug)]
pub struct Workers {
    /// Running worker ids and their deadlines.
    running: HashMap<u64, Instant>,
    abandoned: HashSet<u64>,
    next: u64,
    max: usize,
    max_abandoned: usize,
}

impl Workers {
    pub fn new(max: usize, max_abandoned: usize) -> Self {
        Self {
            running: HashMap::new(),
            abandoned: HashSet::new(),
            next: 0,
            max,
            max_abandoned,
        }
    }

    /// Takes a slot when one is free, to be given up after `limit`; the id
    /// goes back with [`Self::finish`].
    pub fn try_start(&mut self, now: Instant, limit: Duration) -> Option<u64> {
        if self.running.len() >= self.max {
            return None;
        }
        self.next += 1;
        self.running.insert(self.next, now + limit);
        Some(self.next)
    }

    /// Gives up the workers past their deadline while the abandoned ones
    /// are under their cap (the most overdue first); returns their ids.
    pub fn expire(&mut self, now: Instant) -> Vec<u64> {
        let mut due: Vec<(u64, Instant)> = self
            .running
            .iter()
            .filter(|(_, d)| now >= **d)
            .map(|(id, d)| (*id, *d))
            .collect();
        // the most overdue first; the older id on a tie (deterministic)
        due.sort_by_key(|(id, d)| (*d, *id));
        let room = self.max_abandoned.saturating_sub(self.abandoned.len());
        due.truncate(room);
        let ids: Vec<u64> = due.into_iter().map(|(id, _)| id).collect();
        for id in &ids {
            self.running.remove(id);
            self.abandoned.insert(*id);
        }
        ids
    }

    /// The worker `id` reported back (its result may be stale).
    pub fn finish(&mut self, id: u64) {
        let known = self.running.remove(&id).is_some() || self.abandoned.remove(&id);
        debug_assert!(known, "worker {id} finished twice");
    }

    /// Every slot and every abandoned place is held: nothing can start.
    pub fn locked(&self) -> bool {
        self.running.len() >= self.max && self.abandoned.len() >= self.max_abandoned
    }

    pub fn running(&self) -> usize {
        self.running.len()
    }

    pub fn abandoned(&self) -> usize {
        self.abandoned.len()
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
    /// The preview hook that made it ([`crate::preview_hook::Hook::id`]);
    /// `None`: the built-in preview.
    rule: Option<u64>,
    /// Whether `.env` value masking was enabled when this preview was produced.
    mask_env: bool,
    /// Whether pictures were shown when this preview was produced.
    pictures: ImagePreview,
}

impl CacheKey {
    /// `None` without a modified time: such a file is not cached.
    pub fn new(path: PathBuf, size: u64, modified: Option<SystemTime>) -> Option<Self> {
        Some(Self {
            path,
            size,
            modified: modified?,
            rule: None,
            mask_env: true,
            pictures: ImagePreview::On,
        })
    }

    /// The same file as read by hook rule `rule`: another cache entry.
    pub fn with_rule(mut self, rule: Option<u64>) -> Self {
        self.rule = rule;
        self
    }

    /// Tag the cache key with the active `mask_env` setting so late reads from
    /// before a config reload cannot collide with or overwrite current entries.
    pub fn with_mask_env(mut self, mask_env: bool) -> Self {
        self.mask_env = mask_env;
        self
    }

    /// Tag the key with the `image_preview` setting, for the same reason.
    pub fn with_pictures(mut self, pictures: ImagePreview) -> Self {
        self.pictures = pictures;
        self
    }

    pub fn mask_env(&self) -> bool {
        self.mask_env
    }
}

fn approx_bytes(p: &Preview) -> usize {
    let base = std::mem::size_of::<Preview>() + 64;
    match p {
        Preview::Text { lines, .. } => base + lines.iter().map(|l| l.len() + 24).sum::<usize>(),
        Preview::Styled { lines, .. } => {
            base + lines
                .iter()
                .map(|l| 24 + l.spans.iter().map(|s| s.content.len() + 40).sum::<usize>())
                .sum::<usize>()
        }
        Preview::Error(s) | Preview::Info(s) => base + s.len(),
        Preview::Picture(p) => {
            base + p.rgba.len() + p.pixels.as_ref().map_or(0, |x| x.base64.len())
        }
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

    /// Another byte total; what is over it goes when the next one comes.
    pub fn set_max_bytes(&mut self, max_bytes: usize) {
        self.max_bytes = max_bytes;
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

    pub fn clear(&mut self) {
        self.map.clear();
        self.bytes = 0;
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
        self.remove(&key);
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
            self.remove(&oldest);
        }
    }

    pub fn remove(&mut self, key: &CacheKey) {
        if let Some((_, bytes, _)) = self.map.remove(key) {
            self.bytes -= bytes;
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
/// A read past its deadline is given up, so a hung file does not stop
/// read-ahead, and that file is skipped until its read ends. At most
/// [`MAX_ABANDONED`] given up reads are left behind; one more that hangs is
/// waited for.
#[derive(Debug, Default)]
pub struct Preloader {
    running: Option<(u64, Instant, CacheKey)>,
    abandoned: Vec<(u64, CacheKey)>,
    next: u64,
    tried: Vec<CacheKey>,
}

impl Preloader {
    /// Nothing can start now, whatever the candidates are: a read runs that
    /// is not given up yet, or cannot be.
    pub fn busy(&self, now: Instant) -> bool {
        self.running.as_ref().is_some_and(|(_, deadline, _)| {
            self.abandoned.len() >= MAX_ABANDONED || now < *deadline
        })
    }

    /// The file of `key` is being read, and its answer is still waited for.
    pub fn reading(&self, key: &CacheKey, now: Instant) -> bool {
        self.running
            .as_ref()
            .is_some_and(|(_, deadline, k)| k == key && now < *deadline)
    }

    /// The first candidate to read now with its read id, marking it
    /// started; `None` while a read runs or when everything is cached,
    /// tried or hung.
    pub fn next(
        &mut self,
        cands: &[Candidate],
        cache: &PreviewCache,
        now: Instant,
        limit: Duration,
    ) -> Option<(u64, Candidate)> {
        if self.busy(now) {
            return None;
        }
        if let Some((id, _, key)) = self.running.take() {
            self.abandoned.push((id, key));
        }
        let hung = |key: &CacheKey| self.abandoned.iter().any(|(_, k)| k == key);
        let c = cands
            .iter()
            .find(|c| !cache.contains(&c.key) && !self.tried.contains(&c.key) && !hung(&c.key))?;
        self.next += 1;
        self.running = Some((self.next, now + limit, c.key.clone()));
        self.tried.push(c.key.clone());
        Some((self.next, c.clone()))
    }

    /// How many reads were started so far.
    #[cfg(test)]
    pub fn started(&self) -> u64 {
        self.next
    }

    /// The read `id` reported back.
    pub fn finish(&mut self, id: u64) {
        if self.running.as_ref().is_some_and(|(r, _, _)| *r == id) {
            self.running = None;
        } else {
            self.abandoned.retain(|(a, _)| *a != id);
        }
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
    use std::time::{Duration, Instant, SystemTime};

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
    fn a_picture_counts_with_its_pixels_and_the_setting_is_part_of_the_key() {
        let picture = |bytes: usize| {
            Preview::Picture(std::sync::Arc::new(crate::picture::Picture {
                format: crate::picture::Format::Png,
                width: 1,
                height: 1,
                size: 1,
                thumb_width: 1,
                thumb_height: 1,
                rgba: vec![0; bytes],
                pixels: None,
            }))
        };
        let mut c = PreviewCache::new(CACHE_ENTRIES, CACHE_BYTES);
        c.put(key("a", 1, 1), picture(640 * 640 * 4));
        assert!(c.bytes() >= 640 * 640 * 4, "{}", c.bytes());
        for i in 0..20 {
            c.put(key(&format!("p{i}"), 1, 1), picture(640 * 640 * 4));
        }
        assert!(c.bytes() <= 16 * 1024 * 1024 && c.len() >= 9, "{}", c.len());
        assert_ne!(
            key("a", 1, 1),
            key("a", 1, 1).with_pictures(ImagePreview::Off)
        );
        assert_ne!(
            key("a", 1, 1),
            key("a", 1, 1).with_pictures(ImagePreview::Blocks)
        );
    }

    #[test]
    fn a_key_needs_a_modified_time() {
        assert!(CacheKey::new(PathBuf::from("/a"), 1, None).is_none());
    }

    fn t0() -> Instant {
        Instant::now()
    }

    const STUCK: Duration = Duration::from_secs(10);

    #[test]
    fn workers_stop_at_the_cap_and_free_a_slot_on_finish() {
        let now = t0();
        let mut w = Workers::new(3, 2);
        let a = w.try_start(now, STUCK).unwrap();
        assert!(w.try_start(now, STUCK).is_some() && w.try_start(now, STUCK).is_some());
        assert!(w.try_start(now, STUCK).is_none(), "the fourth waits");
        assert_eq!(w.running(), 3);
        w.finish(a);
        assert!(w.try_start(now, STUCK).is_some());
        assert_eq!(w.running(), 3);
    }

    #[test]
    fn stuck_workers_are_given_up_after_their_deadline_but_threads_stay_bounded() {
        let now = t0();
        let mut w = Workers::new(3, 2);
        let held: Vec<u64> = (0..3).map(|_| w.try_start(now, STUCK).unwrap()).collect();
        assert!(w.expire(now + STUCK / 2).is_empty(), "not stuck yet");
        assert!(w.try_start(now + STUCK / 2, STUCK).is_none());
        // two given up (the cap on abandoned threads), the oldest first
        assert_eq!(w.expire(now + STUCK).len(), 2);
        assert_eq!((w.running(), w.abandoned()), (1, 2));
        assert!(!w.locked());
        let fresh = w.try_start(now + STUCK, STUCK).unwrap();
        let other = w.try_start(now + STUCK, STUCK).unwrap();
        // round two: every slot and every abandoned place is taken
        assert!(w.expire(now + STUCK * 3).is_empty(), "no room to give up");
        assert!(w.try_start(now + STUCK * 3, STUCK).is_none());
        assert!(w.locked(), "3 running + 2 abandoned: locked until one ends");
        // an abandoned worker reporting late frees its own place, and the
        // oldest stuck one can then be given up
        w.finish(held[0]);
        assert_eq!((w.running(), w.abandoned()), (3, 1));
        assert_eq!(w.expire(now + STUCK * 3).len(), 1);
        assert!(w.try_start(now + STUCK * 3, STUCK).is_some());
        w.finish(fresh);
        w.finish(other);
        assert_eq!(w.running(), 1);
    }

    #[test]
    fn each_worker_has_its_own_deadline() {
        let now = t0();
        let mut w = Workers::new(3, 3);
        let local = w.try_start(now, STUCK).unwrap();
        let remote = w.try_start(now, STUCK * 4).unwrap();
        assert_eq!(w.expire(now + STUCK), vec![local]);
        assert!(
            w.expire(now + STUCK * 3).is_empty(),
            "a slow remote read waits longer"
        );
        assert_eq!(w.expire(now + STUCK * 4), vec![remote]);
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
    fn the_rule_is_part_of_the_key() {
        let mut c = PreviewCache::new(8, 1 << 20);
        c.put(key("a", 5, 1).with_rule(Some(7)), text("hooked"));
        assert_eq!(
            c.get(&key("a", 5, 1).with_rule(Some(7))),
            Some(text("hooked"))
        );
        assert_eq!(c.get(&key("a", 5, 1)), None, "no rule: the built-in one");
        assert_eq!(
            c.get(&key("a", 5, 1).with_rule(Some(8))),
            None,
            "other rule"
        );
    }

    #[test]
    fn mask_env_is_part_of_the_key() {
        let mut c = PreviewCache::new(8, 1 << 20);
        c.put(key(".env", 5, 1).with_mask_env(false), text("raw"));
        assert_eq!(
            c.get(&key(".env", 5, 1).with_mask_env(true)),
            None,
            "unmasked entry must never satisfy a masked lookup"
        );
        assert_eq!(
            c.get(&key(".env", 5, 1).with_mask_env(false)),
            Some(text("raw"))
        );
    }

    #[test]
    fn a_styled_preview_counts_its_text_in_the_budget() {
        let small = approx_bytes(&Preview::Styled {
            lines: vec![ratatui::text::Line::from("a")],
            truncated: false,
        });
        let big = approx_bytes(&Preview::Styled {
            lines: vec![ratatui::text::Line::from("a".repeat(10_000))],
            truncated: false,
        });
        assert!(big > small + 9_000, "{small} {big}");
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
        let (_, got) = p
            .next(&[cand("below"), cand("above")], &c, t0(), STUCK)
            .unwrap();
        assert_eq!(got.path, PathBuf::from("/d/above"));
    }

    #[test]
    fn the_preloader_runs_one_at_a_time_and_does_not_retry_a_failure() {
        let now = t0();
        let c = PreviewCache::new(8, 1 << 20);
        let mut p = Preloader::default();
        let cands = [cand("below"), cand("above")];
        let (id, got) = p.next(&cands, &c, now, STUCK).unwrap();
        assert_eq!(got.path, PathBuf::from("/d/below"));
        assert!(p.next(&cands, &c, now, STUCK).is_none(), "one at a time");
        p.finish(id);
        // `below` produced nothing cacheable (an error): move on, do not loop
        let (id, got) = p.next(&cands, &c, now, STUCK).unwrap();
        assert_eq!(got.path, PathBuf::from("/d/above"));
        p.finish(id);
        assert!(p.next(&cands, &c, now, STUCK).is_none());
        p.reset();
        assert!(
            p.next(&cands, &c, now, STUCK).is_some(),
            "a new cursor position starts over"
        );
    }

    #[test]
    fn a_stuck_read_ahead_is_given_up_once_and_read_ahead_goes_on() {
        let now = t0();
        let c = PreviewCache::new(8, 1 << 20);
        let mut p = Preloader::default();
        let (stuck, _) = p.next(&[cand("a")], &c, now, STUCK).unwrap();
        p.reset(); // the cursor moved
        assert!(p.next(&[cand("b")], &c, now + STUCK / 2, STUCK).is_none());
        let (second, got) = p.next(&[cand("b")], &c, now + STUCK, STUCK).unwrap();
        assert_eq!(got.path, PathBuf::from("/d/b"));
        // the first one reports late: the running one stays
        p.reset();
        p.finish(stuck);
        assert!(p.next(&[cand("c")], &c, now + STUCK, STUCK).is_none());
        p.finish(second);
    }

    #[test]
    fn a_file_whose_read_ahead_hung_is_not_read_ahead_again() {
        let now = t0();
        let c = PreviewCache::new(8, 1 << 20);
        let mut p = Preloader::default();
        let (stuck, _) = p.next(&[cand("a")], &c, now, STUCK).unwrap();
        p.reset();
        // given up at the next position, and skipped there and later
        let (b_id, got) = p
            .next(&[cand("a"), cand("b")], &c, now + STUCK, STUCK)
            .unwrap();
        assert_eq!(got.path, PathBuf::from("/d/b"));
        p.reset();
        p.finish(b_id);
        assert!(p.next(&[cand("a")], &c, now + STUCK, STUCK).is_none());
        // once it does end it may be tried again
        p.finish(stuck);
        p.reset();
        assert!(p.next(&[cand("a")], &c, now + STUCK, STUCK).is_some());
    }

    #[test]
    fn read_ahead_goes_on_after_two_reads_that_never_end() {
        let cand = |n: &str| Candidate {
            path: PathBuf::from(n),
            key: key(n, 1, 1),
        };
        let c = PreviewCache::new(8, 1 << 20);
        let mut p = Preloader::default();
        let mut now = t0();
        for n in ["a", "b", "c", "d"] {
            assert!(p.next(&[cand(n)], &c, now, STUCK).is_some(), "{n}");
            now += STUCK * 2;
        }
        // the threads stay bounded: one running, three given up
        assert!(p.next(&[cand("e")], &c, now, STUCK).is_none());
        // none of the hung files is tried again
        p.reset();
        p.finish(4);
        let hung = [cand("a"), cand("b"), cand("c")];
        assert!(p.next(&hung, &c, now, STUCK).is_none());
        p.finish(2);
        assert_eq!(p.next(&hung, &c, now, STUCK).unwrap().1.path, hung[1].path);
    }

    #[test]
    fn read_ahead_is_busy_exactly_while_no_read_can_start() {
        let cand = |n: &str| Candidate {
            path: PathBuf::from(n),
            key: key(n, 1, 1),
        };
        let c = PreviewCache::new(8, 1 << 20);
        let (now, late) = (t0(), t0() + STUCK * 2);
        let mut p = Preloader::default();
        assert!(!p.busy(now));
        let (a, _) = p.next(&[cand("a")], &c, now, STUCK).unwrap();
        assert!(p.busy(now) && !p.busy(late), "until it may be given up");
        let mut now = late;
        for n in ["b", "c", "d"] {
            assert!(!p.busy(now));
            p.next(&[cand(n)], &c, now, STUCK).unwrap();
            now += STUCK * 2;
        }
        assert!(p.busy(now), "the places for given up reads are taken");
        assert!(p.next(&[cand("e")], &c, now, STUCK).is_none());
        p.finish(a);
        assert!(p.busy(now - STUCK * 2) && !p.busy(now));
    }

    #[test]
    fn a_file_is_being_read_only_until_the_deadline_or_the_answer() {
        let now = t0();
        let c = PreviewCache::new(8, 1 << 20);
        let mut p = Preloader::default();
        let a = cand("a").key;
        assert!(!p.reading(&a, now));
        let (id, _) = p.next(&[cand("a")], &c, now, STUCK).unwrap();
        assert!(p.reading(&a, now));
        assert!(!p.reading(&a, now + STUCK), "not waited for any more");
        assert!(!p.reading(&cand("b").key, now));
        p.finish(id);
        assert!(!p.reading(&a, now));
    }

    #[test]
    fn a_panicking_read_becomes_an_error_preview() {
        let got = guarded(|| panic!("boom"));
        assert!(matches!(got, Preview::Error(_)), "{got:?}");
        assert_eq!(guarded(|| text("ok")), text("ok"));
    }
}

/// The scheduler wired into the app: stuck workers, the cache, read-ahead.
#[cfg(test)]
mod app_tests {
    use crate::app::App;
    use crate::config::Mode;
    use crate::preview::Preview;
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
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
        /// Names whose first read hangs until [`Probe::release`].
        hold_once: Mutex<Vec<String>>,
        released: std::sync::atomic::AtomicBool,
        /// Reads running right now, and the most there ever were at once.
        in_flight: AtomicUsize,
        max_in_flight: AtomicUsize,
    }

    /// Counts a read out when its thread leaves `run` (a panic included).
    struct Leaving<'a>(&'a AtomicUsize);
    impl Drop for Leaving<'_> {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }

    impl Probe {
        /// Threads are bounded by the slots, the given-up reads and, in the
        /// tests that ask, one read-ahead (it runs beside the slots once a
        /// preview is shown; up to [`super::MAX_ABANDONED`] more may hang).
        fn max_threads(&self) -> usize {
            self.max_in_flight.load(Ordering::SeqCst)
        }
        fn count(&self, name: &str) -> usize {
            *self.calls.lock().unwrap().get(name).unwrap_or(&0)
        }
        fn hold(&self, names: &[&str]) {
            *self.held.lock().unwrap() = names.iter().map(|s| s.to_string()).collect();
        }
        fn fail_first_hold(&self, name: &str) {
            self.hold_once.lock().unwrap().push(name.into());
        }
        fn release(&self) {
            self.released.store(true, Ordering::SeqCst);
            self.held.lock().unwrap().clear();
            self.gate.notify_all();
        }
        fn run(&self, p: &std::path::Path) -> Preview {
            let name = p.file_name().unwrap().to_string_lossy().into_owned();
            // (which read hangs is settled together with its number)
            let (nth, once) = {
                let mut calls = self.calls.lock().unwrap();
                let mut hold = self.hold_once.lock().unwrap();
                let once = hold.iter().position(|n| *n == name);
                let once = once.map(|i| hold.remove(i)).is_some();
                let n = calls.entry(name.clone()).or_default();
                *n += 1;
                (*n, once)
            };
            self.entered.fetch_add(1, Ordering::SeqCst);
            let now = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
            self.max_in_flight.fetch_max(now, Ordering::SeqCst);
            let _leaving = Leaving(&self.in_flight);
            while once && !self.released.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(2));
            }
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
                lines: vec![format!("content of {name}"), format!("read {nth}")],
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

    /// From here on only [`every_read_is_overdue`] passes a deadline, however
    /// slow the computer is.
    fn deadlines_by_hand(app: &mut App) {
        app.preview.stuck_after = Duration::from_secs(3600);
    }

    /// Every read running now is past its deadline at the next tick.
    fn every_read_is_overdue(app: &mut App) {
        app.preview.clock_ahead += app.preview.stuck_after;
    }

    /// (less than [`STUCK_AFTER`]: giving up a stuck read must not be what
    /// ends the wait)
    fn wait_until(app: &mut App, what: &str, ok: impl FnMut(&mut App) -> bool) {
        wait_until_for(app, what, Duration::from_secs(9), ok);
    }

    /// For waits that sit behind a stuck-read deadline: a slow runner needs
    /// more than the default. Returns as soon as the condition holds.
    fn wait_until_slow(app: &mut App, what: &str, ok: impl FnMut(&mut App) -> bool) {
        wait_until_for(app, what, Duration::from_secs(30), ok);
    }

    fn wait_until_for(
        app: &mut App,
        what: &str,
        limit: Duration,
        mut ok: impl FnMut(&mut App) -> bool,
    ) {
        let start = Instant::now();
        loop {
            app.tick();
            if ok(app) {
                return;
            }
            assert!(start.elapsed() < limit, "timed out: {what}");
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
        assert_eq!(probe.count("d.txt"), 0, "skipped positions are not read");
        probe.release();
        wait_until(&mut app, "newest shown", |a| shows(a, "e.txt"));
        // once e is shown the idle read-ahead may read d (the line above): at
        // most that one read, never a second one for the skipped position
        assert!(probe.count("d.txt") <= 1, "skipped positions are not read");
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

    #[test]
    fn every_slot_stuck_is_given_up_after_the_deadline_and_a_new_position_shows() {
        let (_t, mut app, probe) = setup(&["a.txt", "b.txt", "c.txt", "d.txt"]);
        deadlines_by_hand(&mut app);
        probe.hold(&["a.txt", "b.txt", "c.txt"]);
        for n in ["a.txt", "b.txt", "c.txt"] {
            cursor_to(&mut app, n);
            wait_until_slow(&mut app, n, |_| probe.count(n) == 1);
        }
        assert_eq!(app.preview.workers.running(), super::MAX_WORKERS);
        cursor_to(&mut app, "d.txt");
        app.tick();
        assert_eq!(app.preview.workers.abandoned(), 0, "not stuck yet");
        assert_eq!(app.preview.workers.running(), super::MAX_WORKERS);
        every_read_is_overdue(&mut app);
        wait_until_slow(&mut app, "d shown", |a| shows(a, "d.txt"));
        assert!(
            probe.max_threads() <= super::MAX_WORKERS + super::MAX_ABANDONED + 1,
            "{} reads at once",
            probe.max_threads()
        );
        probe.release();
    }

    #[test]
    fn when_every_place_is_held_by_hung_reads_it_says_so_and_recovers() {
        let names = [
            "a.txt", "b.txt", "c.txt", "d.txt", "e.txt", "f.txt", "g.txt",
        ];
        let (_t, mut app, probe) = setup(&names);
        deadlines_by_hand(&mut app);
        probe.hold(&names[..6]);
        // round one is given up, round two fills the slots again
        for (i, n) in names[..6].iter().enumerate() {
            cursor_to(&mut app, n);
            if i == super::MAX_WORKERS {
                every_read_is_overdue(&mut app);
            }
            wait_until_slow(&mut app, n, |_| probe.count(n) == 1);
        }
        assert_eq!(app.preview.workers.abandoned(), super::MAX_ABANDONED);
        assert!(app.preview.workers.locked(), "every place is held");
        cursor_to(&mut app, "g.txt");
        // round two is overdue too, but there is no room to give it up
        every_read_is_overdue(&mut app);
        let notice = crate::i18n::t(
            "이전 미리보기 읽기가 끝나지 않아",
            "Waiting: earlier preview reads have not ended",
        );
        wait_until_slow(
            &mut app,
            "the notice",
            |a| matches!(a.preview_shown(), Some(Preview::Info(m)) if m.starts_with(notice)),
        );
        assert_eq!(probe.count("g.txt"), 0, "no seventh thread");
        assert!(
            probe.max_threads() <= super::MAX_WORKERS + super::MAX_ABANDONED + 1,
            "{} reads at once",
            probe.max_threads()
        );
        probe.release();
        wait_until_slow(&mut app, "g shown", |a| shows(a, "g.txt"));
    }

    #[test]
    fn the_position_whose_own_read_hung_is_read_again_on_a_free_slot() {
        let (_t, mut app, probe) = setup(&["a.txt"]);
        deadlines_by_hand(&mut app);
        probe.fail_first_hold("a.txt");
        cursor_to(&mut app, "a.txt");
        wait_until_slow(&mut app, "a started", |_| probe.count("a.txt") == 1);
        every_read_is_overdue(&mut app);
        wait_until_slow(&mut app, "a shown by the second read", |a| {
            shows(a, "a.txt")
        });
        assert_eq!(probe.count("a.txt"), 2);
        probe.release();
    }

    fn key(app: &mut App, code: KeyCode, mods: KeyModifiers) {
        app.handle_key(KeyEvent::new(code, mods));
    }

    #[test]
    fn a_result_that_comes_after_its_read_was_given_up_is_not_asked_for_again() {
        let (_t, mut app, probe) = setup(&["a.txt"]);
        deadlines_by_hand(&mut app);
        probe.fail_first_hold("a.txt");
        // an error is not cached: another request would read it again
        probe.fail_first.lock().unwrap().push("a.txt".into());
        cursor_to(&mut app, "a.txt");
        wait_until_slow(&mut app, "a started", |_| probe.count("a.txt") == 1);
        // the read is given up while the viewer covers the preview
        key(&mut app, KeyCode::F(3), KeyModifiers::NONE);
        assert!(app.viewer.is_some());
        every_read_is_overdue(&mut app);
        app.tick();
        assert_eq!(app.preview.workers.abandoned(), 1);
        probe.release();
        wait_until_slow(&mut app, "the late answer", |a| {
            a.preview.workers.abandoned() == 0
        });
        key(&mut app, KeyCode::Esc, KeyModifiers::NONE);
        assert!(app.viewer.is_none());
        for _ in 0..10 {
            app.tick();
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(matches!(app.preview_shown(), Some(Preview::Error(_))));
        assert_eq!(probe.count("a.txt"), 1);
    }

    /// `a.txt` is read twice: the first read, given up, is the first to answer.
    fn two_reads(app: &mut App, probe: &Probe, first_fails: bool) {
        deadlines_by_hand(app);
        probe.hold(&["a.txt"]);
        cursor_to(app, "a.txt");
        wait_until_slow(app, "the first read", |_| probe.count("a.txt") == 1);
        probe.fail_first_hold("a.txt"); // the second one hangs elsewhere
        every_read_is_overdue(app);
        wait_until_slow(app, "the second read", |_| probe.count("a.txt") == 2);
        if first_fails {
            probe.fail_first.lock().unwrap().push("a.txt".into());
        }
        probe.hold(&[]);
        probe.gate.notify_all();
        wait_until_slow(app, "the late answer", |a| a.preview_shown().is_some());
    }

    #[test]
    fn a_second_read_that_hangs_after_the_late_answer_is_not_replaced() {
        let (_t, mut app, probe) = setup(&["a.txt"]);
        // (as for a remote file: nothing is kept)
        app.preview.cache = super::PreviewCache::new(0, 0);
        two_reads(&mut app, &probe, false);
        every_read_is_overdue(&mut app);
        for _ in 0..10 {
            app.tick();
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(probe.count("a.txt"), 2);
    }

    #[test]
    fn a_late_error_is_not_the_last_word_when_the_second_read_hangs_too() {
        let (_t, mut app, probe) = setup(&["a.txt"]);
        two_reads(&mut app, &probe, true);
        assert!(matches!(app.preview_shown(), Some(Preview::Error(_))));
        every_read_is_overdue(&mut app);
        wait_until_slow(&mut app, "a third read", |a| shows(a, "a.txt"));
        assert_eq!(shown_read(&app).as_deref(), Some("read 3"));
    }

    /// Which read of the file is shown.
    fn shown_read(app: &App) -> Option<String> {
        match app.preview_shown() {
            Some(Preview::Text { lines, .. }) => lines.last().cloned(),
            _ => None,
        }
    }

    #[test]
    fn a_newer_read_that_fails_replaces_the_late_answer_of_the_older_one() {
        // (the file may have been removed in between)
        let (_t, mut app, probe) = setup(&["a.txt"]);
        two_reads(&mut app, &probe, false);
        assert_eq!(shown_read(&app).as_deref(), Some("read 1"));
        probe.fail_first.lock().unwrap().push("a.txt".into());
        probe.release();
        wait_until_slow(&mut app, "both reads ended", |a| {
            a.preview.workers.running() == 0 && a.preview.workers.abandoned() == 0
        });
        assert!(matches!(app.preview_shown(), Some(Preview::Error(_))));
    }

    #[test]
    fn an_older_answer_does_not_replace_a_newer_one() {
        let (_t, mut app, probe) = setup(&["a.txt", "b.txt"]);
        app.preview.ahead_delay = Duration::from_secs(3600);
        deadlines_by_hand(&mut app);
        probe.fail_first_hold("a.txt"); // only the first read hangs
        cursor_to(&mut app, "a.txt");
        wait_until_slow(&mut app, "the first read", |_| probe.count("a.txt") == 1);
        every_read_is_overdue(&mut app);
        wait_until_slow(&mut app, "the second answer", |a| shows(a, "a.txt"));
        assert_eq!(shown_read(&app).as_deref(), Some("read 2"));
        probe.release();
        wait_until_slow(&mut app, "the first read ended", |a| {
            a.preview.workers.abandoned() == 0
        });
        assert_eq!(shown_read(&app).as_deref(), Some("read 2"));
        // nor in the cache
        cursor_to(&mut app, "b.txt");
        wait_until_slow(&mut app, "b", |a| shows(a, "b.txt"));
        cursor_to(&mut app, "a.txt");
        wait_until_slow(&mut app, "a again", |a| shows(a, "a.txt"));
        assert_eq!(shown_read(&app).as_deref(), Some("read 2"));
    }

    #[test]
    fn an_older_answer_does_not_replace_a_newer_one_in_the_cache() {
        let (_t, mut app, probe) = setup(&["a.txt", "b.txt"]);
        app.preview.ahead_delay = Duration::from_secs(3600);
        deadlines_by_hand(&mut app);
        probe.fail_first_hold("a.txt"); // only the first read hangs
        cursor_to(&mut app, "a.txt");
        wait_until_slow(&mut app, "the first read", |_| probe.count("a.txt") == 1);
        // the cursor goes away and comes back: another request
        cursor_to(&mut app, "b.txt");
        wait_until_slow(&mut app, "b", |a| shows(a, "b.txt"));
        cursor_to(&mut app, "a.txt");
        wait_until_slow(&mut app, "the second answer", |a| shows(a, "a.txt"));
        probe.release();
        wait_until_slow(&mut app, "the first read ended", |a| {
            a.preview.workers.running() == 0
        });
        cursor_to(&mut app, "b.txt");
        wait_until_slow(&mut app, "b again", |a| shows(a, "b.txt"));
        cursor_to(&mut app, "a.txt");
        wait_until_slow(&mut app, "a again", |a| shows(a, "a.txt"));
        assert_eq!(shown_read(&app).as_deref(), Some("read 2"));
    }

    #[test]
    fn content_that_an_error_replaced_does_not_come_back_from_the_cache() {
        let (_t, mut app, probe) = setup(&["a.txt", "b.txt"]);
        app.preview.ahead_delay = Duration::from_secs(3600);
        two_reads(&mut app, &probe, false);
        probe.fail_first.lock().unwrap().push("a.txt".into());
        probe.release();
        wait_until_slow(&mut app, "the error", |a| {
            matches!(a.preview_shown(), Some(Preview::Error(_)))
        });
        cursor_to(&mut app, "b.txt");
        wait_until_slow(&mut app, "b", |a| shows(a, "b.txt"));
        cursor_to(&mut app, "a.txt");
        wait_until_slow(&mut app, "a again", |a| shows(a, "a.txt"));
        assert_eq!(shown_read(&app).as_deref(), Some("read 3"));
    }

    #[test]
    fn nothing_is_read_ahead_in_the_panel_behind_the_jump_popup() {
        let (_t, mut app, probe) = setup(&["a.txt", "b.txt", "c.txt", "d.txt", "e.txt"]);
        app.set_mode(Mode::Classic);
        // (drawing tells the app how wide the screen is)
        let screen = ratatui::backend::TestBackend::new(200, 30);
        let mut term = ratatui::Terminal::new(screen).unwrap();
        term.draw(|f| app.draw(f)).unwrap();
        app.quick_view = true;
        cursor_to(&mut app, "d.txt");
        key(&mut app, KeyCode::Char('p'), KeyModifiers::CONTROL);
        key(&mut app, KeyCode::Char('a'), KeyModifiers::NONE);
        wait_until_slow(&mut app, "the hit of the popup", |a| shows(a, "a.txt"));
        app.tick();
        assert_eq!(app.preview.preloader.started(), 0);
        assert_eq!((probe.count("c.txt"), probe.count("e.txt")), (0, 0));
        // back in the panel it goes on
        key(&mut app, KeyCode::Esc, KeyModifiers::NONE);
        wait_until_slow(&mut app, "the neighbours", |_| {
            probe.count("c.txt") == 1 && probe.count("e.txt") == 1
        });
    }

    #[test]
    fn a_read_that_panics_shows_an_error_and_frees_its_slot() {
        let (_t, mut app, _probe) = setup(&["a.txt", "b.txt"]);
        app.preview_runner = Arc::new(|p: &std::path::Path| {
            let name = p.file_name().unwrap().to_string_lossy().into_owned();
            if name == "a.txt" {
                panic!("reader bug");
            }
            Preview::Text {
                lines: vec![format!("content of {name}")],
                truncated: false,
            }
        });
        cursor_to(&mut app, "a.txt");
        wait_until(&mut app, "error", |a| {
            matches!(a.preview_shown(), Some(Preview::Error(_)))
        });
        assert_eq!(app.preview.workers.running(), 0);
        show(&mut app, "b.txt");
    }

    #[test]
    fn a_stuck_read_ahead_does_not_stop_read_ahead_at_the_next_position() {
        let (_t, mut app, probe) = setup(&["a.txt", "b.txt", "c.txt", "d.txt"]);
        deadlines_by_hand(&mut app);
        probe.hold(&["b.txt"]);
        show(&mut app, "a.txt");
        wait_until_slow(&mut app, "b read ahead", |_| probe.count("b.txt") == 1);
        every_read_is_overdue(&mut app);
        show(&mut app, "c.txt");
        wait_until_slow(&mut app, "d read ahead", |_| probe.count("d.txt") == 1);
        probe.release();
    }

    #[test]
    fn a_found_files_list_previews_and_caches_each_file_by_its_real_path() {
        let (t, mut app, _probe) = setup(&[]);
        for (dir, body) in [("x", "X"), ("y", "Y")] {
            fs::create_dir(t.path().join(dir)).unwrap();
            fs::write(t.path().join(dir).join("a.txt"), body).unwrap();
        }
        let reads = Arc::new(Mutex::new(Vec::new()));
        let r = Arc::clone(&reads);
        app.preview_runner = Arc::new(move |p: &std::path::Path| {
            r.lock().unwrap().push(p.to_path_buf());
            Preview::Text {
                lines: vec![fs::read_to_string(p).unwrap_or_default()],
                truncated: false,
            }
        });
        let hits: Vec<crate::search::Hit> = ["x", "y"]
            .iter()
            .map(|d| crate::search::Hit {
                rel: std::path::Path::new(d).join("a.txt"),
                is_dir: false,
                line: None,
                size: None,
                modified: None,
                spans: Vec::new(),
            })
            .collect();
        let root = app.panels[0].cwd.clone();
        let session = Arc::new(crate::feed::ListSession::new(
            root.clone(),
            "a.txt".into(),
            false,
            None,
        ));
        let mut entries = crate::feed::entries_from_hits(&hits);
        for e in &mut entries {
            e.size = 1;
            e.modified = Some(std::time::UNIX_EPOCH + Duration::from_secs(1));
        }
        app.panels[0].feed_list(session, entries);
        let at = |app: &App, d: &str| {
            app.panels[0]
                .entries
                .iter()
                .position(|e| e.os_name == std::path::Path::new(d).join("a.txt").as_os_str())
                .unwrap()
        };
        let text = |app: &App| match app.preview_shown() {
            Some(Preview::Text { lines, .. }) => lines[0].clone(),
            _ => String::new(),
        };
        app.panels[0].cursor = at(&app, "y");
        wait_until(&mut app, "y shown", |a| text(a) == "Y");
        // the neighbour (same name, other folder) is read ahead by its path
        let x = crate::platform::exact(&root.join("x").join("a.txt"));
        wait_until(&mut app, "x read ahead and cached", |a| {
            reads.lock().unwrap().contains(&x) && a.preview.cache.len() == 2
        });
        let n = reads.lock().unwrap().len();
        app.panels[0].cursor = at(&app, "x");
        wait_until(&mut app, "x shown", |a| text(a) == "X");
        assert_eq!(reads.lock().unwrap().len(), n, "x came from the cache");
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
        // Windows names cannot hold `"`
        let odd = if cfg!(windows) {
            "b한글'.txt"
        } else {
            "b한글'\".txt"
        };
        let (_t, mut app, probe) = setup(&["a b.txt", odd, "zz.txt"]);
        show(&mut app, "a b.txt");
        wait_until(&mut app, "neighbour read", |_| probe.count(odd) == 1);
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
