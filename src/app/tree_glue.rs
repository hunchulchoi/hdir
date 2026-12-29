//! HDIR-97/165: the directory tree, its walks and its search.

use super::*;
use crate::tree::Part;

/// Tree folders read at once; the rest wait (a slow mount never piles up
/// threads).
pub(super) const TREE_READERS: usize = 4;

/// The same for the tree of a server (an expand-all reads beside them, one
/// folder at a time): a silent one leaves readers for the trees of this
/// computer, and sessions for its panel.
const TREE_READERS_SERVER: usize = 2;

/// How long the cursor must rest on a Favorite/Recent place before passive
/// tree sync reads folders (avoids disk/network reads while scrolling).
pub(super) const TREE_SYNC_DELAY: Duration = Duration::from_millis(200);

/// Folders of an expand-all applied per tick (the UI never gets a flood).
/// Counted in folders: a walker may send one folder per batch.
pub(super) const TREE_WALK_FOLDERS: usize = 512;

/// Messages of an expand-all waiting for the UI: each is a batch of one to
/// `WALK_BATCH` listings. The worker blocks when they pile up (and is freed
/// when the receiver is dropped); what they hold stays bounded by the cap on
/// listed subfolders.
const TREE_WALK_QUEUE: usize = 1024;

/// Batches of a whole-disk search applied per tick.
const TREE_FIND_BATCHES: usize = 32;

/// Batches of a whole-disk search waiting for the UI; the worker blocks
/// when they pile up.
const TREE_FIND_QUEUE: usize = 64;

/// How many recent folders the directory tree lists above it.
const TREE_RECENT: usize = 10;

impl App {
    /// Alt+F10: the folders around the active panel's folder.
    pub(super) fn open_tree(&mut self) {
        self.status = None;
        self.invalidate_probe();
        self.stop_walk();
        self.stop_find();
        self.tree_gen += 1;
        // what an earlier tree still waits for is no longer wanted
        self.tree_queue.clear();
        self.cancel_tree_sync();
        self.places.tree_wanted = false;
        self.tree_note = None;
        self.track_history();
        self.tree_server = self.active_panel().location.session().cloned();
        let cwd = &self.active_panel().cwd;
        let mut tree = match &self.tree_server {
            Some(s) => crate::tree::TreeView::on_server(cwd, &s.name),
            None => crate::tree::TreeView::new(cwd),
        };
        if self.tree_server.is_none() {
            let recent = self.tree_recent();
            let [favorites, history] = self.tree_place_keys();
            tree.set_place_keys(favorites, history);
            tree.set_places(&self.favorites.places(), &recent);
        }
        let wanted = tree.wanted();
        self.tree = Some(tree);
        self.read_tree(wanted);
        if self.tree_server.is_none() {
            self.check_favorites();
        }
    }

    /// What reads one folder of the open tree: here, or on its server.
    fn tree_read(&self) -> TreeReader {
        match &self.tree_server {
            Some(s) => {
                let s = Arc::clone(s);
                Arc::new(move |dir, hidden| crate::tree::read_server_subdirs(&s, dir, hidden))
            }
            None => Arc::clone(&self.tree_reader),
        }
    }

    /// Most folders `*` opens in the open tree.
    fn walk_cap(&self) -> usize {
        match self.tree_server {
            Some(_) => self.tree_walk_cap.min(crate::tree::WALK_CAP_SERVER),
            None => self.tree_walk_cap,
        }
    }

    pub(super) fn none_on_a_server() -> String {
        crate::i18n::t(
            "서버의 트리에는 즐겨찾기·최근 방문·드라이브 목록이 없음",
            "The tree of a server has no favorites, recent folders or drives",
        )
        .into()
    }

    /// The recent folders above the tree: not the one the panel is in, which
    /// is already highlighted in the tree.
    fn tree_recent(&self) -> Vec<PathBuf> {
        let here = &self.panels[self.active].cwd;
        let paths = self.history.paths().into_iter();
        paths
            .filter(|p| !crate::platform::same_dir(p, here))
            .take(TREE_RECENT)
            .collect()
    }

    /// The favorites changed under an open tree: list them again.
    pub(super) fn refresh_tree_places(&mut self) {
        if self.tree.is_none() || self.tree_server.is_some() {
            return;
        }
        let recent = self.tree_recent();
        if let Some(tree) = self.tree.as_mut() {
            tree.set_places(&self.favorites.places(), &recent);
        }
    }

    /// Queue these tree folders; at most [`TREE_READERS`] are read at
    /// once and results arrive in `tick_tree`.
    fn read_tree(&mut self, dirs: Vec<PathBuf>) {
        self.tree_queue.extend(dirs);
        self.pump_tree();
    }

    fn pump_tree(&mut self) {
        let hidden = self.active_panel().show_hidden;
        let most = match self.tree_server {
            Some(_) => TREE_READERS_SERVER,
            None => TREE_READERS,
        };
        while self.tree_running < most {
            let Some(dir) = self.tree_queue.pop_front() else {
                return;
            };
            let (tx, generation) = (self.tree_tx.clone(), self.tree_gen);
            let read = self.tree_read();
            let at = dir.clone();
            let started = std::thread::Builder::new()
                .name("hdir-tree".into())
                .spawn(move || {
                    let r = read(&at, hidden);
                    let _ = tx.send((generation, at, r));
                });
            match started {
                Ok(_) => self.tree_running += 1,
                Err(e) => {
                    if let Some(t) = self.tree.as_mut() {
                        t.loaded(&dir, Err(e.to_string()));
                    }
                }
            }
        }
    }

    /// The query or the scope changed: stop the old whole-disk search and
    /// plan the new one after the debounce (never for an empty query).
    fn schedule_find(&mut self) {
        self.stop_find();
        let wanted = self
            .tree
            .as_ref()
            .is_some_and(|t| t.search_scope() == crate::tree::Scope::All && t.search_effective());
        if wanted {
            let now = (self.clock)();
            self.find_due = Some((now + self.tree_find_debounce, now));
        }
    }

    /// Start due whole-disk searches and apply what they found, a bounded
    /// amount per tick.
    pub(super) fn tick_find(&mut self) -> bool {
        let mut changed = false;
        if let Some((due, since)) = self.find_due {
            let now = (self.clock)();
            // a clock set back counts as elapsed: it must not hold the search
            if now >= due || now < since {
                let before = self.tree_note.clone();
                if self.start_find() {
                    self.find_due = None;
                    changed = true;
                } else {
                    // too many workers alive: tried again next tick, and the
                    // screen only changed if the message did
                    changed |= self.tree_note != before;
                }
            }
        }
        let now = (self.clock)();
        let (gather, cap) = (self.tree_find_gather, self.tree_find_cap);
        let (Some(f), Some(tree)) = (self.tree_find.as_mut(), self.tree.as_mut()) else {
            return changed;
        };
        if f.done {
            return changed;
        }
        // what a tick takes is merged and sorted once, not batch by batch
        let mut scored: Vec<(u32, PathBuf)> = Vec::new();
        for _ in 0..TREE_FIND_BATCHES {
            match f.rx.try_recv() {
                Ok((generation, id, _)) if generation != f.generation || id != f.id => {}
                Ok((_, _, FindMsg::Batch(b))) => {
                    if b.scores.is_empty() {
                        tree.search_found_push(b.hits);
                    } else {
                        scored.extend(b.scores.into_iter().zip(b.hits));
                        f.first_hit.get_or_insert(now);
                    }
                    changed = true;
                }
                Ok((_, _, FindMsg::Done(sum))) => {
                    f.done = true;
                    f.capped = sum.capped;
                    f.scanned = sum.scanned;
                    f.errors = sum.errors;
                    f.matched = sum.found;
                    changed = true;
                    break;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    // the worker died without saying it was done
                    f.done = true;
                    f.failed = true;
                    changed = true;
                    break;
                }
            }
        }
        if !scored.is_empty() {
            tree.search_found_push_capped(scored, cap);
        }
        // the cursor lands on the best so far once the gathering is over
        // (a clock set back counts as over)
        if let Some(first) = f.first_hit
            && !tree.search_landed()
            && (f.done || now >= first + gather || now < first)
        {
            tree.search_fuzzy_land();
            changed = true;
        }
        if !f.done {
            // the totals the walkers keep: no message per step
            let seen = (
                f.counts.scanned.load(Ordering::Relaxed),
                f.counts.errors.load(Ordering::Relaxed),
                f.counts.matched.load(Ordering::Relaxed),
            );
            if seen != (f.scanned, f.errors, f.matched) {
                (f.scanned, f.errors, f.matched) = seen;
                changed = true;
            }
        }
        let reads = tree.take_reads();
        self.read_tree(reads);
        changed
    }

    /// Start the whole-disk search of the query now. False when it has to
    /// wait for a worker that is still alive.
    fn start_find(&mut self) -> bool {
        use std::sync::atomic::Ordering::SeqCst;
        let Some(tree) = self.tree.as_ref() else {
            return true;
        };
        if !tree.search_effective() {
            return true;
        }
        let fuzzy = tree
            .search_fuzzy_query()
            .map(|query| crate::tree::FuzzySpec {
                query,
                root: tree.root.clone(),
                gather: crate::tree::GATHER_PERIOD,
            });
        let folded = tree.search_folded().map(str::to_string).unwrap_or_default();
        if self.walkers_live.load(SeqCst) >= TREE_WALKERS {
            self.tree_note = Some(
                crate::i18n::t(
                    "이전 탐색이 아직 끝나지 않아 잠시 기다림",
                    "An earlier walk is still running; waiting",
                )
                .into(),
            );
            return false;
        }
        self.tree_find_id += 1;
        let (id, generation) = (self.tree_find_id, self.tree_gen);
        let (tx, rx) = mpsc::sync_channel(TREE_FIND_QUEUE);
        let cancel = Arc::new(AtomicBool::new(false));
        let guard = WalkerGuard(Arc::clone(&self.walkers_live));
        self.walkers_live.fetch_add(1, SeqCst);
        let env = (
            Arc::clone(&self.tree_device),
            Arc::clone(&cancel),
            self.active_panel().show_hidden,
            self.tree_find_cap,
            tree.start.clone(),
        );
        let counts = Arc::new(crate::tree::FindCounts::default());
        let env_counts = Arc::clone(&counts);
        let started = std::thread::Builder::new()
            .name("hdir-tree-find".into())
            .spawn(move || {
                let _guard = guard;
                let (device, cancel, hidden, cap, home) = env;
                let env = crate::tree::FindEnv {
                    hidden,
                    device,
                    cancel,
                    folded,
                    home,
                    cap,
                    alias: Arc::new(crate::tree::volume_alias),
                    away: crate::cloud::entry_rule(crate::cloud::here()),
                    threads: crate::pwalk::MAX_THREADS,
                    counts: env_counts,
                };
                let sender = tx.clone();
                let fsender = tx.clone();
                let send: Arc<dyn Fn(crate::tree::FindBatch) -> bool + Send + Sync> =
                    Arc::new(move |batch| {
                        sender.send((generation, id, FindMsg::Batch(batch))).is_ok()
                    });
                let sum = match fuzzy {
                    Some(spec) => {
                        // never blocks: a full queue gives the batch back
                        let send: crate::tree::FuzzySend = Arc::new(move |batch| {
                            use std::sync::mpsc::TrySendError;
                            match fsender.try_send((generation, id, FindMsg::Batch(batch))) {
                                Ok(()) => crate::tree::Delivery::Sent,
                                Err(TrySendError::Full((_, _, FindMsg::Batch(b)))) => {
                                    crate::tree::Delivery::Full(b)
                                }
                                Err(TrySendError::Full(_)) => crate::tree::Delivery::Sent,
                                Err(TrySendError::Disconnected(_)) => crate::tree::Delivery::Closed,
                            }
                        });
                        crate::tree::find_fuzzy(&env, &spec, send)
                    }
                    None => crate::tree::find(&env, send),
                };
                let _ = tx.send((generation, id, FindMsg::Done(sum)));
            });
        if let Err(e) = started {
            self.tree_note = Some(crate::tr!("찾지 못함: {e}", "Cannot search: {e}"));
            return true;
        }
        self.tree_note = None;
        self.tree_find = Some(TreeFind {
            id,
            generation,
            cancel,
            rx,
            counts,
            first_hit: None,
            scanned: 0,
            errors: 0,
            matched: 0,
            done: false,
            capped: false,
            failed: false,
        });
        true
    }

    /// Stop the whole-disk search and what waits to start one. The worker is
    /// only told (never joined); its channel is dropped, so what it still
    /// sends goes nowhere.
    fn stop_find(&mut self) {
        self.find_due = None;
        if let Some(f) = self.tree_find.take() {
            f.cancel.store(true, Ordering::Relaxed);
        }
    }

    /// Schedule passive tree sync after the cursor rests on a Favorite/Recent
    /// place for [`TREE_SYNC_DELAY`] (boxed mode only). Replaces any pending
    /// queued sync reads and clears their `Loading` marks.
    pub(super) fn schedule_tree_sync(&mut self) {
        let on_place = self
            .tree
            .as_ref()
            .is_some_and(|t| t.is_boxed() && !t.search_active() && t.part() != Part::Tree);
        if !on_place {
            self.cancel_tree_sync();
            return;
        }
        let dropped: Vec<PathBuf> = self.tree_sync_queue.drain(..).collect();
        if !dropped.is_empty()
            && let Some(t) = self.tree.as_mut()
        {
            t.cancel_loading(&dropped);
        }
        let now = (self.mono)();
        self.tree_sync_due = Some((now + TREE_SYNC_DELAY, now));
    }

    /// Cancel any pending hover-sync timer and queued reads, clearing their
    /// `Children::Loading` marks so no folder stays stuck on "Loading…".
    pub(super) fn cancel_tree_sync(&mut self) {
        self.tree_sync_due = None;
        let dropped: Vec<PathBuf> = self.tree_sync_queue.drain(..).collect();
        if !dropped.is_empty()
            && let Some(t) = self.tree.as_mut()
        {
            t.cancel_loading(&dropped);
        }
    }

    /// Take over any open folders without a listing into the normal tree
    /// readers when focus moves from Favorites/Recent into the tree.
    pub(super) fn finish_tree_sync_into_tree(&mut self) {
        self.cancel_tree_sync();
        if let Some(t) = self.tree.as_mut() {
            let wanted = t.wanted();
            self.read_tree(wanted);
        }
    }

    /// Start at most one background reader for passive place hover-sync.
    /// Undownloaded cloud folders are skipped without reading so the OS never
    /// triggers a download.
    fn pump_tree_sync(&mut self) {
        if self.tree_sync_running {
            return;
        }
        let Some(dir) = self.tree_sync_queue.pop_front() else {
            return;
        };
        let hidden = self.active_panel().show_hidden;
        let (tx, generation) = (self.tree_sync_tx.clone(), self.tree_gen);
        let read = Arc::clone(&self.tree_reader);
        let at = dir.clone();
        let started = std::thread::Builder::new()
            .name("hdir-tree-sync".into())
            .spawn(move || {
                let r = if crate::cloud::path_not_downloaded(&at) {
                    Err(crate::cloud::not_downloaded_note(true))
                } else {
                    read(&at, hidden)
                };
                let _ = tx.send((generation, at, r));
            });
        match started {
            Ok(_) => self.tree_sync_running = true,
            Err(e) => {
                if let Some(t) = self.tree.as_mut() {
                    t.loaded(&dir, Err(e.to_string()));
                }
            }
        }
    }

    /// Switch the open directory tree to `drive_root`.
    ///
    /// Within the same root (macOS/Linux volumes under `/`), jumps to the mount
    /// folder in the same tree. Across roots (Windows drive letters), switches
    /// the tree's root and cancels in-flight walks/reads while keeping
    /// favorites and recent folders. An unresponsive drive never closes the
    /// open tree.
    pub(super) fn tree_switch_drive(&mut self, drive_root: PathBuf) {
        self.cancel_tree_sync();
        self.stop_walk();
        self.stop_find();
        let same_root = self
            .tree
            .as_ref()
            .is_some_and(|t| crate::platform::within(&drive_root, &t.root));
        if !same_root {
            self.tree_gen += 1;
            self.tree_queue.clear();
        }
        self.tree_note = None;
        if let Some(t) = self.tree.as_mut() {
            let reads = t.go_to_drive(drive_root);
            self.read_tree(reads);
        }
    }

    /// Close the tree: what it still reads or waits for is dropped, and
    /// listings still on their way are void.
    fn close_tree(&mut self) {
        self.stop_walk();
        self.stop_find();
        self.tree = None;
        self.tree_server = None;
        self.tree_gen += 1;
        self.tree_queue.clear();
        self.cancel_tree_sync();
        self.places.tree_wanted = false;
        self.tree_note = None;
    }

    /// `*`: open every folder below `root` on one worker. A worker is never
    /// joined: stopping only raises its flag and forgets its channel, so
    /// one stuck in a read of a dead mount costs nothing but its thread,
    /// and those are counted.
    fn start_walk(&mut self, root: PathBuf) {
        use std::sync::atomic::Ordering::SeqCst;
        // checked first: a refused `*` leaves a running walk alone
        let live = match self.tree_server {
            Some(_) => &self.server_walkers_live,
            None => &self.walkers_live,
        };
        let live = Arc::clone(live);
        if live.load(SeqCst) >= TREE_WALKERS {
            self.tree_note = Some(
                crate::i18n::t(
                    "이전 펼치기가 아직 끝나지 않음 (읽는 중인 폴더가 응답하지 않을 수 있음)",
                    "The earlier expand is still running (a folder may not be answering)",
                )
                .into(),
            );
            return;
        }
        self.stop_walk();
        self.tree_walk_id += 1;
        let (id, generation) = (self.tree_walk_id, self.tree_gen);
        // bounded: a worker ahead of the UI waits, and a dropped receiver frees it
        let (tx, rx) = mpsc::sync_channel(TREE_WALK_QUEUE);
        let cancel = Arc::new(AtomicBool::new(false));
        live.fetch_add(1, SeqCst);
        let guard = WalkerGuard(live);
        let server = self.tree_server.is_some();
        let device: TreeDevice = match server {
            // (not known there: nothing is asked of the disk of that name here)
            true => Arc::new(|_| None),
            false => Arc::clone(&self.tree_device),
        };
        let env = (
            self.tree_read(),
            device,
            Arc::clone(&cancel),
            self.active_panel().show_hidden,
            self.walk_cap(),
            self.tree
                .as_ref()
                .map(|t| t.start.clone())
                .unwrap_or_default(),
            self.tree_walk_listed_cap,
        );
        let at = root.clone();
        let started = std::thread::Builder::new()
            .name("hdir-tree-walk".into())
            .spawn(move || {
                let _guard = guard;
                let (reader, device, cancel, hidden, cap, home, listed) = env;
                let alias = match server {
                    true => crate::tree::no_disk_on_server,
                    false => crate::tree::volume_alias,
                };
                let env = crate::tree::WalkEnv {
                    hidden,
                    reader: &*reader,
                    device: &*device,
                    cancel: &cancel,
                    cap,
                    home: &home,
                    alias: &alias,
                    max_listed: listed,
                };
                let sum = crate::tree::walk(&at, &env, &mut |batch| {
                    tx.send((generation, id, WalkMsg::Batch(batch))).is_ok()
                });
                let _ = tx.send((generation, id, WalkMsg::Done(sum)));
            });
        if let Err(e) = started {
            // the closure (and its guard) was dropped with the error
            self.tree_note = Some(crate::tr!("펼치지 못함: {e}", "Cannot expand: {e}"));
            return;
        }
        if let Some(t) = self.tree.as_mut() {
            t.walk_begin();
        }
        self.tree_note = None;
        self.tree_walk = Some(TreeWalk {
            id,
            generation,
            root,
            cancel,
            rx,
            folders: 0,
        });
    }

    /// Stop the walk, if any: its worker is told to end, what it already
    /// sent and what it will send is dropped. The number of folders it had
    /// opened.
    fn stop_walk(&mut self) -> Option<usize> {
        let walk = self.tree_walk.take()?;
        walk.cancel.store(true, Ordering::Relaxed);
        if let Some(t) = self.tree.as_mut() {
            t.walk_end();
        }
        Some(walk.folders)
    }

    /// Apply what the walk found, a bounded amount per tick.
    fn tick_walk(&mut self) -> bool {
        let cap = self.walk_cap();
        let Some(walk) = self.tree_walk.as_mut() else {
            return false;
        };
        let Some(tree) = self.tree.as_mut() else {
            return false;
        };
        let mut changed = false;
        let mut finished = None;
        let mut failed = false;
        let mut applied = 0;
        while applied < TREE_WALK_FOLDERS {
            match walk.rx.try_recv() {
                Ok((generation, id, _)) if generation != walk.generation || id != walk.id => {}
                Ok((_, _, WalkMsg::Batch(batch))) => {
                    let n = tree.walk_apply(batch);
                    walk.folders += n;
                    // an empty (all closed) batch still counts, or it never ends
                    applied += n.max(1);
                    changed = true;
                }
                Ok((_, _, WalkMsg::Done(sum))) => {
                    finished = Some(sum);
                    break;
                }
                Err(TryRecvError::Empty) => break,
                // the worker died without saying so
                Err(TryRecvError::Disconnected) => {
                    failed = true;
                    finished = Some(crate::tree::WalkSummary::default());
                    break;
                }
            }
        }
        if let Some(sum) = finished {
            let n = walk.folders;
            tree.walk_end();
            self.tree_walk = None;
            self.tree_note = Some(if failed {
                crate::tr!(
                    "펼치기가 도중에 멈춤 ({n}개 폴더를 펼침)",
                    "The walk ended unexpectedly ({n} folders expanded)"
                )
            } else if sum.capped && sum.listed_limit {
                let cap = self.tree_walk_listed_cap;
                crate::tr!(
                    "{n}개에서 멈춤 (나열한 하위 폴더 최대 {cap}개), 나머지는 닫힌 채로 둠",
                    "Stopped at {n} folders (limit {cap} subfolders listed); the rest stay closed"
                )
            } else if sum.capped {
                crate::tr!(
                    "{n}개에서 멈춤 (최대 {cap}개), 나머지는 닫힌 채로 둠",
                    "Stopped at {n} folders (limit {cap}); the rest stay closed"
                )
            } else {
                crate::tr!("{n}개 폴더를 펼침", "Expanded {n} folders")
            });
            changed = true;
        }
        changed
    }

    pub(super) fn tick_tree(&mut self) -> bool {
        let mut changed = self.tick_walk() | self.tick_find();
        while let Ok((generation, dir, result)) = self.tree_rx.try_recv() {
            self.tree_running = self.tree_running.saturating_sub(1);
            if generation != self.tree_gen {
                continue;
            }
            // a folder closed (or forgotten by collapse-all) while it was
            // being read is not listed
            if let Some(t) = self.tree.as_mut().filter(|t| t.is_expanded(&dir)) {
                t.loaded(&dir, result);
                changed = true;
            }
        }
        while let Ok((generation, dir, result)) = self.tree_sync_rx.try_recv() {
            self.tree_sync_running = false;
            if generation != self.tree_gen {
                continue;
            }
            if let Some(t) = self.tree.as_mut().filter(|t| t.is_expanded(&dir)) {
                t.loaded(&dir, result);
                changed = true;
            }
        }
        if let Some((due, since)) = self.tree_sync_due {
            let now = (self.mono)();
            if now >= due || now < since {
                self.tree_sync_due = None;
                let dropped: Vec<PathBuf> = self.tree_sync_queue.drain(..).collect();
                if let Some(t) = self.tree.as_mut() {
                    if !dropped.is_empty() {
                        t.cancel_loading(&dropped);
                    }
                    if t.is_boxed()
                        && !t.search_active()
                        && t.part() != Part::Tree
                        && let Some(reads) = t.sync_place()
                    {
                        self.tree_sync_queue = reads.into();
                        changed = true;
                    }
                }
            }
        }
        self.pump_tree();
        self.pump_tree_sync();
        // rows came or went: the search sees them, once per tick
        if changed && let Some(t) = self.tree.as_mut().filter(|t| t.search_active()) {
            t.search_refresh();
        }
        changed
    }

    /// A key while the tree's search line is open: Esc, Enter, Up and Down
    /// are the search's; everything else, `*` `+` `/` and the vim letters
    /// included, is text.
    fn handle_tree_search_key(&mut self, key: KeyEvent) {
        self.tree_note = None;
        // the key that closes the tree (Alt+F10) ends the search like Esc
        let closer = key
            .modifiers
            .intersects(KeyModifiers::ALT | KeyModifiers::CONTROL)
            && self.settings.keymap.lookup(Context::Tree, &key) == Some(Action::Cancel);
        // the page keys of the tree page through the matches; a key that is
        // text, moves the caret, deletes, or is Ctrl+G does that
        let chord = key
            .modifiers
            .intersects(KeyModifiers::ALT | KeyModifiers::CONTROL);
        let free = match key.code {
            KeyCode::Char('g' | 'G') if key.modifiers.contains(KeyModifiers::CONTROL) => false,
            KeyCode::Char(_) => chord,
            KeyCode::PageUp | KeyCode::PageDown | KeyCode::Insert | KeyCode::F(_) => true,
            _ => false,
        };
        let pages = match self.settings.keymap.lookup(Context::Tree, &key) {
            Some(Action::PageUp) if free => -1,
            Some(Action::PageDown) if free => 1,
            _ => 0,
        };
        let Some(tree) = self.tree.as_mut() else {
            return;
        };
        let server = tree.is_on_server();
        let mut again = false;
        let mut start_now = false;
        match key.code {
            KeyCode::Esc => {
                tree.search_cancel();
                self.end_search();
            }
            _ if closer => {
                tree.search_cancel();
                self.end_search();
            }
            KeyCode::Enter => {
                // no result for this query yet, and the walk is coming or
                // running: the search stays open (and starts now)
                let waiting = tree.search_scope() == crate::tree::Scope::All
                    && tree.search_effective()
                    && tree.search_status().1 == 0
                    && (self.find_due.is_some()
                        || self.tree_find.as_ref().is_some_and(|f| !f.done));
                if waiting {
                    start_now = self.find_due.is_some();
                } else {
                    // still gathering: the best hit so far is where it stays
                    tree.search_fuzzy_land();
                    tree.search_accept();
                    self.stop_find();
                }
            }
            // Home and End move the caret of the query: not the list's
            _ if pages != 0 => tree.search_page(pages),
            // Ctrl+G: fuzzy matching on or off (fixed, like Tab; a key the
            // user gave the tree's close action keeps that job, above)
            KeyCode::Char('g' | 'G')
                if key.modifiers.contains(KeyModifiers::CONTROL)
                    && !key.modifiers.contains(KeyModifiers::ALT) =>
            {
                tree.search_toggle_fuzzy();
                again = true;
            }
            KeyCode::Up => tree.search_step(-1),
            KeyCode::Down => tree.search_step(1),
            KeyCode::Tab if server => {
                self.tree_note = Some(
                    crate::i18n::t(
                        "서버에서는 펼친 폴더에서만 찾음",
                        "On a server only the opened folders are searched",
                    )
                    .into(),
                );
            }
            KeyCode::Tab => {
                tree.search_toggle_scope();
                again = true;
            }
            // the plain way to Ctrl+G
            KeyCode::BackTab => {
                tree.search_toggle_fuzzy();
                again = true;
            }
            _ => {
                again = tree.search_edit(|text, caret| {
                    dialog::input_key(text, caret, key);
                });
            }
        }
        if again {
            self.schedule_find();
        }
        if start_now {
            self.find_due = None;
            if !self.start_find() {
                // a worker is still alive: it starts as soon as one is gone
                let now = (self.clock)();
                self.find_due = Some((now, now));
            }
        }
        // matches that needed folders opened: read them
        if let Some(tree) = self.tree.as_mut() {
            let reads = tree.take_reads();
            self.read_tree(reads);
        }
    }

    /// The search ended without keeping its place: whatever it still
    /// walks or waits to read is dropped.
    fn end_search(&mut self) {
        self.stop_find();
        if let Some(t) = self.tree.as_ref() {
            self.tree_queue.retain(|p| t.is_expanded(p));
        }
    }

    pub(super) fn handle_tree_key(&mut self, key: KeyEvent) {
        if self.tree.as_ref().is_some_and(|t| t.search_active()) {
            self.handle_tree_search_key(key);
            return;
        }
        let before_place = self
            .tree
            .as_ref()
            .and_then(|t| t.selected_place_path().map(Path::to_path_buf));
        let Some(action) = self.settings.keymap.lookup(Context::Tree, &key) else {
            // the keys the headings of the two lists name, plus the panel's
            // drive/location keys as a second way into the drive picker
            match self.settings.keymap.lookup(Context::Panel, &key) {
                Some(Action::Favorites | Action::History) if self.tree_server.is_some() => {
                    self.tree_note = Some(Self::none_on_a_server());
                }
                Some(Action::Favorites) => {
                    let there = self
                        .tree
                        .as_mut()
                        .is_some_and(|t| t.enter_part(Part::Favorites));
                    self.tree_note = (!there)
                        .then(|| crate::i18n::t("즐겨찾기가 없음", "No favorites").to_string());
                    if there {
                        self.schedule_tree_sync();
                    }
                }
                Some(Action::History) => {
                    let there = self
                        .tree
                        .as_mut()
                        .is_some_and(|t| t.enter_part(Part::Recent));
                    self.tree_note = (!there).then(|| {
                        crate::i18n::t("최근 방문한 폴더가 없음", "No recent folders").to_string()
                    });
                    if there {
                        self.schedule_tree_sync();
                    }
                }
                Some(Action::Locations | Action::ConnectLeft | Action::ConnectRight) => {
                    self.open_tree_drives_menu();
                }
                _ => {}
            }
            return;
        };
        self.tree_note = None;
        let page = self.page_height.max(1) as isize;
        let Some(tree) = self.tree.as_mut() else {
            return;
        };
        match action {
            Action::CursorUp => tree.move_by(-1),
            Action::CursorDown => tree.move_by(1),
            Action::PageUp => tree.move_by(-page),
            Action::PageDown => tree.move_by(page),
            Action::Home => tree.home(),
            Action::End => tree.end(),
            Action::SwitchPanel if tree.has_places() => {
                tree.next_part();
                if tree.part() == Part::Tree {
                    self.finish_tree_sync_into_tree();
                }
            }
            Action::SwitchPanel if tree.is_on_server() => {
                self.tree_note = Some(Self::none_on_a_server());
            }
            Action::SwitchPanel => {
                self.tree_note = Some(
                    crate::i18n::t(
                        "즐겨찾기도 최근 방문한 폴더도 없음",
                        "There are no favorites and no recent folders",
                    )
                    .to_string(),
                );
            }
            Action::Expand if tree.part() != Part::Tree => {
                self.cancel_tree_sync();
                let Some(tree) = self.tree.as_mut() else {
                    return;
                };
                match tree.show_place() {
                    Some(wanted) => self.read_tree(wanted),
                    None => {
                        self.tree_note = Some(
                            crate::i18n::t(
                                "다른 드라이브의 폴더라 이 트리에는 없음 (Enter로 이동)",
                                "On another drive, not in this tree (Enter goes there)",
                            )
                            .to_string(),
                        );
                    }
                }
            }
            Action::Expand => {
                let wanted = tree.expand();
                self.read_tree(wanted);
            }
            Action::Collapse => tree.collapse(),
            Action::Parent => tree.go_parent(),
            Action::Locations => self.open_tree_drives_menu(),
            Action::Search => {
                tree.search_open();
                self.cancel_tree_sync();
            }
            Action::ExpandAll => match tree.all_target() {
                Some(dir) => self.start_walk(dir),
                None => self.tree_note = Some(Self::all_needs_a_folder()),
            },
            Action::CollapseAll => match tree.collapse_all() {
                Some(dir) => {
                    // reads of the forgotten folders are no longer wanted
                    self.tree_queue.retain(|p| !p.starts_with(&dir));
                    if self
                        .tree_walk
                        .as_ref()
                        .is_some_and(|w| w.root.starts_with(&dir))
                    {
                        self.stop_walk();
                    }
                }
                None => self.tree_note = Some(Self::all_needs_a_folder()),
            },
            Action::Enter => {
                let dir = tree.shown();
                let server = self.tree_server.clone();
                self.close_tree();
                if let Some(session) = server {
                    self.go_server_dir(&session, dir);
                    return;
                }
                // the loader reads it; a folder that is gone or locked
                // leaves the panel where it was, with the reason
                self.go_local_dir(self.active, dir);
            }
            // the first Esc stops what is running, the next one closes
            Action::Cancel => match self.stop_walk() {
                Some(n) => {
                    self.tree_note = Some(crate::tr!(
                        "펼치기를 멈춤 ({n}개 폴더를 펼침)",
                        "Stopped ({n} folders expanded)"
                    ));
                }
                None => self.close_tree(),
            },
            _ => {}
        }
        let after_place = self
            .tree
            .as_ref()
            .and_then(|t| t.selected_place_path().map(Path::to_path_buf));
        if after_place != before_place {
            if after_place.is_some() {
                self.schedule_tree_sync();
            } else {
                self.finish_tree_sync_into_tree();
            }
        }
    }

    fn all_needs_a_folder() -> String {
        crate::i18n::t(
            "폴더에서만 쓸 수 있음 (즐겨찾기·최근 행과 링크는 제외)",
            "Works on a folder only (not favorites, recent rows or links)",
        )
        .into()
    }
}
