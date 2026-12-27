//! HDIR-176: which folders are visited, for the jump list and zoxide.

use super::*;

/// How long a folder has to stay shown to count as a visit.
const VISIT_DWELL_SECS: u64 = 3;

/// How many folders wait for zoxide's `add` at most.
const ZOXIDE_ADD_QUEUE: usize = 16;

impl App {
    pub(super) fn now_secs(&self) -> u64 {
        crate::clock::unix_secs((self.clock)()).max(0) as u64
    }

    /// Count a folder as visited when the user stayed in it: the same folder
    /// shown [`VISIT_DWELL_SECS`] seconds (checked on each tick), or one
    /// picked in the folder jump once it is shown (the folder hdir is left in
    /// counts too, however short the stay: [`finish_visits`](Self::finish_visits)).
    /// A folder only passed
    /// through (Enter, Backspace, a fast walk up a tree) is not counted, a
    /// reload of the same folder is not a new visit, and a folder counts once
    /// per stay. A folder the program went back to at start (`restore`) is not
    /// counted until the user comes to it again. Only local folders are counted (not a remote, archive or
    /// trash panel, nor a path that is not UTF-8).
    pub(super) fn track_visits(&mut self) {
        if !self.settings.dir_jump.history {
            return;
        }
        let now = self.now_secs();
        // both panels in one folder are one visit
        let mut counted: Option<PathBuf> = None;
        for i in 0..2 {
            let p = &self.panels[i];
            if p.location.is_remote()
                || p.location.is_archive()
                || p.loading.is_some()
                || self.trash_views[i].is_some()
            {
                continue;
            }
            let cwd = p.cwd.clone();
            let wanted = self
                .visit_now
                .as_ref()
                .is_some_and(|(idx, path)| *idx == i && crate::platform::same_dir(path, &cwd));
            let stays = self.visit_watch[i].as_ref().is_some_and(|w| w.path == cwd);
            if !stays {
                let counted = self.restored_here(i);
                self.visit_watch[i] = Some(VisitWatch {
                    path: cwd.clone(),
                    since: now,
                    counted,
                });
            }
            let due = self.visit_watch[i].as_ref().is_some_and(|w| {
                !w.counted && (wanted || now.saturating_sub(w.since) >= VISIT_DWELL_SECS)
            });
            if due {
                if let Some(w) = self.visit_watch[i].as_mut() {
                    w.counted = true;
                }
                if counted.as_ref() != Some(&cwd) {
                    self.count_visit(&cwd, now);
                    counted = Some(cwd);
                }
            }
        }
        // a chosen folder that did not come (missing): forget the choice. A
        // remote panel's choice is checked first, on a worker.
        if let Some((idx, path)) = &self.visit_now
            && self.panels[*idx].loading.is_none()
            && self.place_wanted.is_none()
            && !crate::platform::same_dir(&self.panels[*idx].cwd, path)
        {
            self.visit_now = None;
        }
    }

    /// Count the folder the active panel is in now (when hdir is leaving: a
    /// stay shorter than the dwell time would not be counted otherwise, and
    /// `--cwd-file` leaves the shell there).
    pub fn finish_visits(&mut self) {
        if !self.settings.dir_jump.history {
            return;
        }
        let i = self.active;
        let p = &self.panels[i];
        if p.location.is_remote()
            || p.location.is_archive()
            || p.loading.is_some()
            || self.trash_views[i].is_some()
        {
            return;
        }
        let cwd = p.cwd.clone();
        let now = self.now_secs();
        if self.visit_watch[i]
            .as_ref()
            .is_some_and(|w| w.path == cwd && !w.counted)
        {
            if let Some(w) = self.visit_watch[i].as_mut() {
                w.counted = true;
            }
            self.count_visit(&cwd, now);
        }
    }

    pub(super) fn count_visit(&mut self, path: &Path, now: u64) {
        // TOML (and zoxide's list) cannot hold what is not UTF-8
        if path.to_str().is_none() || !self.settings.dir_jump.history {
            return;
        }
        // kept without `\\?\`, like the history and the favorites
        let path = &crate::platform::shown_path(path);
        self.visits.visit(path, now);
        self.send_visit_changes(vec![crate::frecency::Change::Visit {
            path: path.to_path_buf(),
            at: now,
        }]);
        let cfg = self.settings.dir_jump;
        // zoxide (and the shell after it) reads plain paths: a part ending in
        // a dot or space would be stored as another folder on Windows
        if cfg.zoxide && cfg.update_zoxide && crate::platform::plain_only(path).is_ok() {
            self.zoxide_add(path);
        }
    }

    /// Tell zoxide about `path` on a worker; not waited for while running (the
    /// end gives it a moment, [`flush_zoxide`](Self::flush_zoxide)), and a full
    /// line drops the folder (it is only a hint for another program's database).
    fn zoxide_add(&mut self, path: &Path) {
        if self.zox_add_tx.is_none() {
            let (tx, rx) = mpsc::sync_channel::<PathBuf>(ZOXIDE_ADD_QUEUE);
            let runner = Arc::clone(&self.zoxide);
            let pending = Arc::clone(&self.zox_add_pending);
            let started = std::thread::Builder::new()
                .name("hdir-zoxide-add".into())
                .spawn(move || {
                    while let Ok(p) = rx.recv() {
                        let _ = runner.add(&p);
                        pending.fetch_sub(1, Ordering::SeqCst);
                    }
                });
            if started.is_err() {
                return;
            }
            self.zox_add_tx = Some(tx);
        }
        if let Some(tx) = &self.zox_add_tx {
            // counted first: the worker may be done before `try_send` returns
            self.zox_add_pending.fetch_add(1, Ordering::SeqCst);
            if tx.try_send(path.to_path_buf()).is_err() {
                self.zox_add_pending.fetch_sub(1, Ordering::SeqCst);
            }
        }
    }

    /// Wait (at most `max`) until zoxide has been told of the folders sent;
    /// false if not. The worker is never joined: `add` may take far longer.
    pub fn flush_zoxide(&self, max: std::time::Duration) -> bool {
        let start = std::time::Instant::now();
        while self.zox_add_pending.load(Ordering::SeqCst) > 0 {
            if start.elapsed() >= max {
                return false;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        true
    }

    /// Write visits off the UI thread (one worker, in order, changes sent
    /// meanwhile saved together); only a failure is reported.
    pub(super) fn send_visit_changes(&mut self, changes: Vec<crate::frecency::Change>) {
        if self.visits_wait(&changes) {
            return;
        }
        let Some(dir) = self.config_dir.clone() else {
            return;
        };
        if self.visit_saver.is_none() {
            let (tx, rx) = mpsc::channel::<Vec<crate::frecency::Change>>();
            let report = self.spawn_tx.clone();
            let pending = Arc::clone(&self.visit_pending);
            let failed = Arc::clone(&self.visit_failed);
            let commit = Arc::clone(&self.visit_commit);
            let started = std::thread::Builder::new()
                .name("hdir-visits".into())
                .spawn(move || {
                    // changes that could not be written wait for the next try
                    let mut carry: Vec<crate::frecency::Change> = Vec::new();
                    let mut said = false;
                    while let Ok(first) = rx.recv() {
                        let mut taken = 1;
                        let mut batch = std::mem::take(&mut carry);
                        batch.extend(first);
                        while let Ok(more) = rx.try_recv() {
                            batch.extend(more);
                            taken += 1;
                        }
                        match commit(&dir, &batch) {
                            Ok(()) => {
                                failed.store(false, Ordering::SeqCst);
                                said = false;
                            }
                            Err(e) => {
                                failed.store(true, Ordering::SeqCst);
                                // the first failure only: not at every try
                                if !said {
                                    said = true;
                                    let _ = report.send(crate::tr!(
                                        "폴더 기록 저장 실패: {e}",
                                        "Folder history not saved: {e}"
                                    ));
                                }
                                let keep = batch.len().saturating_sub(VISIT_CARRY_MAX);
                                carry = batch.split_off(keep);
                            }
                        }
                        pending.fetch_sub(taken, Ordering::SeqCst);
                    }
                });
            if started.is_err() {
                return;
            }
            self.visit_saver = Some(tx);
        }
        if let Some(tx) = &self.visit_saver {
            self.visit_pending.fetch_add(1, Ordering::SeqCst);
            if tx.send(changes).is_err() {
                self.visit_pending.fetch_sub(1, Ordering::SeqCst);
            }
        }
    }

    /// Wait (at most `max`) until the visits sent are written; false if not,
    /// or when the last write failed.
    pub fn flush_visits(&mut self, max: std::time::Duration) -> bool {
        let start = std::time::Instant::now();
        if !self.wait_for_file(start + max, start_glue::Start::visits_held) {
            return false;
        }
        while self.visit_pending.load(Ordering::SeqCst) > 0 {
            if start.elapsed() >= max {
                return false;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        !self.visit_failed.load(Ordering::SeqCst)
    }
}
