//! HDIR-161: favorites that are a left and a right folder.

use super::*;

/// Sends a failure answer when dropped before the real one was sent.
struct PairGuard {
    tx: Sender<PairAnswer>,
    id: u64,
    sent: bool,
}

impl Drop for PairGuard {
    fn drop(&mut self) {
        if !self.sent {
            let _ = self.tx.send((self.id, false, false));
        }
    }
}

/// Why a pair cannot be saved or used right now.
fn pair_unsupported() -> String {
    crate::i18n::t(
        "원격·압축 파일·휴지통 패널의 좌우 폴더 쌍은 아직 지원하지 않음",
        "Pairs of left+right folders are not supported yet for remote, archive or trash panels",
    )
    .into()
}

impl App {
    /// Move the left panel to `left` and the right one to `right`, but only
    /// when both can be read (checked on a worker: a stat can hang on a dead
    /// mount); otherwise neither moves and the status says which folder.
    pub(super) fn go_to_pair(&mut self, left: PathBuf, right: PathBuf) {
        if self.trash_views.iter().any(Option::is_some) {
            self.status = Some(pair_unsupported());
            return;
        }
        // the later choice wins over a folder still being checked
        self.place_wanted = None;
        self.pair_seq += 1;
        let spot = |p: &Panel| PanelSpot {
            cwd: p.cwd.clone(),
            loading: p.loading.as_ref().map(|l| l.dir.clone()),
            remote: p.location.is_remote(),
            archive: p.location.is_archive(),
        };
        self.pair_wanted = Some(PairChoice {
            id: self.pair_seq,
            left,
            right,
            generation: self.connect_gen,
            from: [spot(&self.panels[0]), spot(&self.panels[1])],
            asked: false,
        });
        self.status = None;
        self.start_pair_check();
        self.await_pair();
        if self.pair_waits() {
            self.status = Some(place_wait_msg().into());
        } else if self.pair_wanted.is_some() {
            self.status = Some(goto_glue::cd_waiting_note().into());
        }
    }

    /// Whether the latest pair choice is queued: no check started for it.
    pub(super) fn pair_waits(&self) -> bool {
        self.pair_wanted.as_ref().is_some_and(|w| !w.asked)
    }

    /// Forget a pair still being checked (something else was chosen).
    pub(super) fn cancel_pair(&mut self) {
        if self.pair_wanted.take().is_some() {
            self.clear_wait_note();
        }
    }

    /// Start the pair that waits once the checks ahead of it grew old.
    pub(super) fn start_queued_pair(&mut self) -> bool {
        if !self.pair_waits() {
            return false;
        }
        self.start_pair_check();
        !self.pair_waits()
    }

    /// Ask about the latest pair on a worker, unless that is already under
    /// way or too many checks are running.
    fn start_pair_check(&mut self) {
        let Some(w) = self.pair_wanted.as_ref().filter(|w| !w.asked) else {
            return;
        };
        let (id, l, r) = (w.id, w.left.clone(), w.right.clone());
        let dirs = [l.clone(), r.clone()];
        let running = self.pair_running.iter().map(|c| (c.1, c.2.as_slice()));
        if !self.may_check(running, &dirs) {
            return;
        }
        let now = (self.mono)();
        let (tx, check) = (self.pair_tx.clone(), Arc::clone(&self.place_check));
        let started = std::thread::Builder::new()
            .name("hdir-pair".into())
            .spawn(move || {
                // a check that panics still answers (as a failure)
                let mut guard = PairGuard {
                    tx,
                    id,
                    sent: false,
                };
                let answer = (id, check(&l), check(&r));
                guard.sent = true;
                let _ = guard.tx.send(answer);
            });
        match started {
            Ok(_) => {
                if let Some(w) = self.pair_wanted.as_mut() {
                    w.asked = true;
                }
                self.pair_running.push((id, now, dirs));
                if self.status.as_deref() == Some(place_wait_msg()) {
                    // it was queued, now it runs
                    self.status = Some(goto_glue::cd_waiting_note().into());
                }
            }
            Err(e) => {
                self.pair_wanted = None;
                self.status = Some(crate::tr!("오류: {e}", "Error: {e}"));
            }
        }
    }

    /// The panels or the connections changed since `w` was chosen.
    fn pair_void(&self, w: &PairChoice) -> bool {
        let moved = |i: usize| {
            let (p, from) = (&self.panels[i], &w.from[i]);
            p.cwd != from.cwd && from.loading.as_ref() != Some(&p.cwd)
                || p.location.is_remote() != from.remote
                || p.location.is_archive() != from.archive
        };
        w.generation != self.connect_gen
            || self.trash_views.iter().any(Option::is_some)
            || moved(0)
            || moved(1)
    }

    /// Wait [`App::cd_wait`] for the check just started (both sides are one
    /// answer), as `cd` does, so that a key pressed at once neither cancels
    /// the move nor comes before it.
    fn await_pair(&mut self) {
        if self.cd_wait.is_zero() {
            return;
        }
        let until = Instant::now() + self.cd_wait;
        // (a choice still queued waits for checks that may hang)
        while self.pair_wanted.as_ref().is_some_and(|w| w.asked) {
            let left = until.saturating_duration_since(Instant::now());
            let Ok(answer) = self.pair_rx.recv_timeout(left) else {
                break;
            };
            self.apply_pair_answer(answer);
        }
    }

    /// Apply the finished check of the latest pair choice.
    pub(super) fn tick_pair(&mut self) -> bool {
        let mut changed = false;
        while let Ok(answer) = self.pair_rx.try_recv() {
            changed |= self.apply_pair_answer(answer);
        }
        changed
    }

    fn apply_pair_answer(&mut self, (id, left_ok, right_ok): PairAnswer) -> bool {
        let mut changed = false;
        self.pair_running.retain(|c| c.0 != id);
        if self.pair_wanted.as_ref().is_some_and(|w| self.pair_void(w)) {
            self.cancel_pair();
            changed = true;
        }
        let Some(choice) = self.pair_wanted.take_if(|w| w.id == id) else {
            self.start_pair_check(); // a slot is free for a waiting choice
            return changed; // an older choice: dropped
        };
        changed = true;
        self.clear_wait_note();
        if left_ok && right_ok {
            let both = self
                .other_panel_hidden()
                .then(|| pair_text(&choice.left, &choice.right));
            self.go_local_dir(0, choice.left);
            self.go_local_dir(1, choice.right);
            // one of them changed out of sight
            if let Some(both) = both {
                self.status = Some(both);
            }
        } else {
            let bad: Vec<String> = [(left_ok, &choice.left), (right_ok, &choice.right)]
                .iter()
                .filter(|(ok, _)| !ok)
                .map(|(_, p)| ui::tilde_path(p))
                .collect();
            let shown = bad.join(", ");
            self.status = Some(crate::tr!(
                "폴더를 열 수 없음: {shown}",
                "Cannot open the folder: {shown}"
            ));
        }
        changed
    }

    /// The pair "add" would add (left cwd, right cwd), or `None` with the
    /// reason in the status line: a side that is not a plain local folder,
    /// a path that is not UTF-8, or a pair already in the list.
    pub(super) fn pair_candidate(&mut self) -> Option<(PathBuf, PathBuf)> {
        let plain = |app: &App, i: usize| {
            let p = &app.panels[i];
            !(p.location.is_remote() || p.location.is_archive() || app.trash_views[i].is_some())
        };
        if !plain(self, 0) || !plain(self, 1) {
            self.status = Some(pair_unsupported());
            return None;
        }
        // saved as people write it, not as `\\?\` (read back, `exact` restores it)
        let (left, right) = (
            crate::platform::shown_path(&self.panels[0].cwd),
            crate::platform::shown_path(&self.panels[1].cwd),
        );
        for p in [&left, &right] {
            if p.to_str().is_none() {
                let shown = one_line(&p.to_string_lossy());
                self.status = Some(crate::tr!(
                    "UTF-8이 아닌 경로는 즐겨찾기에 넣을 수 없음: {shown}",
                    "A path that is not UTF-8 cannot be a favorite: {shown}"
                ));
                return None;
            }
        }
        if self.favorites.contains_pair(&left, &right) {
            self.status = Some(crate::tr!(
                "이미 즐겨찾기에 있음: {}",
                "Already in favorites: {}",
                pair_text(&left, &right)
            ));
            return None;
        }
        Some((left, right))
    }

    /// `p`: add the current pair.
    pub(super) fn add_favorite_pair(&mut self) {
        if let Some((l, r)) = self.pair_candidate() {
            self.add_favorite_pair_paths(&l, &r, None);
        }
    }

    /// Add the pair; `false` when it was already there.
    pub(super) fn add_favorite_pair_paths(
        &mut self,
        left: &Path,
        right: &Path,
        label: Option<&str>,
    ) -> bool {
        let shown = pair_text(left, right);
        if !self.favorites.add_pair(left, right, label) {
            self.status = Some(crate::tr!(
                "이미 즐겨찾기에 있음: {shown}",
                "Already in favorites: {shown}"
            ));
            return false;
        }
        self.status = Some(crate::tr!(
            "즐겨찾기에 추가: {shown}",
            "Added to favorites: {shown}"
        ));
        self.save_favorites();
        true
    }

    /// `P`: ask for a label, then add the current pair (the refusals come
    /// before the question).
    pub(super) fn ask_favorite_pair_label(&mut self, row: usize) {
        let Some((left, right)) = self.pair_candidate() else {
            self.menu = None;
            return;
        };
        self.menu = None;
        self.dialog = Some((
            Dialog::input_optional(
                crate::i18n::t("즐겨찾기 쌍 추가", "Add favorite pair"),
                crate::i18n::t(
                    "표시 이름 (비우면 경로):",
                    "Label (empty = show the paths):",
                ),
                "",
            ),
            PendingAction::FavoritePairAdd { left, right, row },
        ));
    }
}
