//! Favorites and the history of folders.

use super::*;

impl App {
    /// The leader key named under the favorites.
    pub(super) fn favorites_hint(&self) -> Option<String> {
        self.leader_hint_key(Context::Favorites)
            .map(|c| crate::tr!("{c} 메뉴", "{c} menu"))
    }

    /// F11: "add the current folder", then the favorites with their
    /// numbers, labels and separators; the cursor on row `cursor`.
    pub(super) fn open_favorites(&mut self, cursor: usize) {
        self.fav_stale = None;
        let mut items = vec![favorites_add_row()];
        let mut notes = vec![String::new()];
        let mut rules = vec![false];
        for (i, e) in self.favorites.entries().iter().enumerate() {
            let num = match self.favorites.number_of(i) {
                Some(n) => format!("{n} "),
                None => "  ".to_string(),
            };
            match e {
                crate::places::HotEntry::Separator => {
                    items.push(String::new());
                    notes.push(String::new());
                    rules.push(true);
                }
                crate::places::HotEntry::Pair { left, right, label } => {
                    let shown = pair_text(left, right);
                    match label {
                        Some(l) => {
                            items.push(format!("{num}⇄ {l}"));
                            notes.push(shown);
                        }
                        None => {
                            items.push(format!("{num}{shown}"));
                            notes.push(String::new());
                        }
                    }
                    rules.push(false);
                }
                crate::places::HotEntry::Dir { path, label } => {
                    let shown = ui::tilde_path(path);
                    match label {
                        Some(l) => {
                            items.push(format!("{num}{l}"));
                            notes.push(shown);
                        }
                        None => {
                            items.push(format!("{num}{shown}"));
                            notes.push(String::new());
                        }
                    }
                    rules.push(false);
                }
            }
        }
        self.status = None;
        self.menu = Some(OpenMenu {
            menu: Menu::new(favorites_title(), items, cursor)
                .keeping_end_after(2)
                .with_notes(notes)
                .with_rules(rules)
                .with_hint(self.favorites_hint()),
            kind: MenuKind::Favorites,
        });
    }

    /// Ctrl+1..9: go to favorite number `n` without opening the list.
    pub(super) fn jump_favorite(&mut self, n: usize) {
        match self.favorites.numbered_entry(n).cloned() {
            Some(e) => self.go_to_entry(e),
            None => {
                self.status = Some(crate::tr!(
                    "즐겨찾기 {n}번이 없음",
                    "There is no favorite number {n}"
                ));
            }
        }
    }

    /// F12: the local folders visited in this run, newest first.
    pub(super) fn open_history(&mut self) {
        self.track_history();
        let paths = self.history.paths();
        let items = paths.iter().map(|p| ui::tilde_path(p)).collect();
        self.status = None;
        self.menu = Some(OpenMenu {
            menu: Menu::new(crate::i18n::t("최근 경로", "History"), items, 0).keeping_end(),
            kind: MenuKind::History(paths),
        });
    }

    /// Record each local panel's folder when it changed since last time.
    pub(super) fn track_history(&mut self) {
        for i in 0..2 {
            let p = &self.panels[i];
            if p.location.is_remote() || p.location.is_archive() || p.loading.is_some() {
                continue;
            }
            if self.seen[i].as_ref() != Some(&p.cwd) {
                let cwd = p.cwd.clone();
                self.seen[i] = Some(cwd.clone());
                if !self.restored_here(i) {
                    self.history.visit(&crate::platform::shown_path(&cwd));
                }
            }
        }
    }

    /// The folder "add to favorites" would add, or `None` with the reason
    /// in the status line (a remote folder, or one already in the list).
    fn favorite_candidate(&mut self) -> Option<PathBuf> {
        let panel = self.active_panel();
        if panel.location.is_remote() {
            self.status = Some(
                crate::i18n::t(
                    "원격 폴더는 즐겨찾기에 추가할 수 없음",
                    "Remote folders cannot be added to favorites",
                )
                .into(),
            );
            return None;
        }
        // saved as people write it: read back, it goes through `exact` again
        let cwd = crate::platform::shown_path(&panel.cwd);
        if panel.cwd.to_str().is_none() {
            let shown = cwd.to_string_lossy().into_owned();
            self.status = Some(crate::tr!(
                "UTF-8이 아닌 경로는 즐겨찾기에 넣을 수 없음: {shown}",
                "A path that is not UTF-8 cannot be a favorite: {shown}"
            ));
            return None;
        }
        if self.favorites.contains(&cwd) {
            let shown = ui::tilde_path(&cwd);
            self.status = Some(crate::tr!(
                "이미 즐겨찾기에 있음: {shown}",
                "Already in favorites: {shown}"
            ));
            return None;
        }
        Some(cwd)
    }

    pub(super) fn add_favorite(&mut self) {
        if let Some(cwd) = self.favorite_candidate() {
            let _ = self.add_favorite_path(&cwd, None);
        }
    }

    /// Add `path`; `false` when it was already there.
    pub(super) fn add_favorite_path(&mut self, path: &Path, label: Option<&str>) -> bool {
        let shown = ui::tilde_path(path);
        if !self.favorites.add(path, label) {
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

    /// Shift+Enter / `a`: ask for a label, then add the current folder.
    /// The remote and "already there" checks come before the question.
    fn ask_favorite_label(&mut self, row: usize) {
        let Some(path) = self.favorite_candidate() else {
            self.menu = None;
            return;
        };
        self.menu = None;
        self.dialog = Some((
            Dialog::input_optional(
                crate::i18n::t("즐겨찾기 추가", "Add favorite"),
                crate::i18n::t("표시 이름 (비우면 경로):", "Label (empty = show the path):"),
                "",
            ),
            PendingAction::FavoriteAdd { path, row },
        ));
    }

    /// F2 / `r` on row `row`: ask for the label of that folder.
    fn ask_favorite_rename(&mut self, row: usize) {
        let Some(e) = row
            .checked_sub(1)
            .and_then(|i| self.favorites.entries().get(i))
        else {
            return;
        };
        if e.is_separator() {
            return;
        }
        let target = e.clone();
        let current = e.label().unwrap_or("").to_string();
        self.menu = None;
        self.dialog = Some((
            Dialog::input_optional(
                crate::i18n::t("이름 붙이기", "Label"),
                crate::i18n::t("표시 이름 (비우면 경로):", "Label (empty = show the path):"),
                &current,
            ),
            PendingAction::FavoriteLabel { target, row },
        ));
    }

    /// Keys that only the favorites list has. `true` when handled.
    pub(super) fn favorites_menu_action(&mut self, action: Action, row: usize) -> bool {
        let entry = row.checked_sub(1);
        match action {
            Action::Rename => self.ask_favorite_rename(row),
            Action::AddLabeled => self.ask_favorite_label(row),
            Action::AddPair => {
                self.menu = None;
                self.add_favorite_pair();
            }
            Action::AddPairLabeled => self.ask_favorite_pair_label(row),
            Action::ItemUp | Action::ItemDown => {
                let delta = if action == Action::ItemUp { -1 } else { 1 };
                if let Some(to) = entry.and_then(|i| self.favorites.move_by(i, delta)) {
                    self.open_favorites(to + 1);
                    self.save_favorites();
                }
            }
            Action::Separator => {
                if let Some(at) = entry.and_then(|i| self.favorites.insert_separator_after(i)) {
                    self.open_favorites(at + 1);
                    self.save_favorites();
                }
            }
            _ => return false,
        }
        true
    }

    /// A digit in the favorites list: go to that numbered folder or pair.
    pub(super) fn favorites_digit(&mut self, n: usize) {
        if let Some(e) = self.favorites.numbered_entry(n).cloned() {
            self.menu = None;
            self.go_to_entry(e);
        }
    }

    /// Go to a hotlist entry: a folder in the active panel, or both panels
    /// at once for a pair. A separator is nothing to go to.
    pub(super) fn go_to_entry(&mut self, entry: crate::places::HotEntry) {
        match entry {
            crate::places::HotEntry::Dir { path, .. } => self.go_to_place(path),
            crate::places::HotEntry::Pair { left, right, .. } => self.go_to_pair(left, right),
            crate::places::HotEntry::Separator => {}
        }
    }

    /// Delete the entry at menu row `row` and reopen the list there.
    pub(super) fn delete_favorite(&mut self, row: usize) {
        let Some(e) = row.checked_sub(1).and_then(|i| self.favorites.remove(i)) else {
            return;
        };
        self.open_favorites(row.min(self.favorites.len()));
        let shown = match &e {
            crate::places::HotEntry::Dir { path, .. } => Some(ui::tilde_path(path)),
            crate::places::HotEntry::Pair { left, right, .. } => Some(pair_text(left, right)),
            crate::places::HotEntry::Separator => None,
        };
        self.status = Some(match shown {
            Some(shown) => crate::tr!(
                "즐겨찾기에서 지움: {shown}",
                "Removed from favorites: {shown}"
            ),
            None => crate::i18n::t("구분선을 지움", "Separator removed").to_string(),
        });
        self.save_favorites();
    }

    /// Whether a favorites save is still in flight.
    pub fn favorites_saving(&self) -> bool {
        self.fav_pending.load(Ordering::SeqCst) > 0
    }

    /// Whether the last favorites save that ended had failed.
    pub fn favorites_unsaved(&self) -> bool {
        self.fav_unsaved.load(Ordering::SeqCst)
    }

    /// Wait (at most `max`) for favorites saves still in flight, before
    /// the program ends, and try what failed once more, waiting longer for
    /// another hdir's lock. `false` when that did not finish or failed too.
    pub fn flush_favorites(&mut self, max: std::time::Duration) -> bool {
        let start = std::time::Instant::now();
        if !self.wait_for_file(start + max, start_glue::Start::favorites_held) {
            return false;
        }
        loop {
            while self.fav_pending.load(Ordering::SeqCst) > 0 {
                if start.elapsed() >= max {
                    return false;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            if !self.fav_unsaved.load(Ordering::SeqCst) {
                return true;
            }
            // only a lock that was not had is worth waiting for again: an IO
            // error (a full disk, a read-only folder) has had its tries
            let left = max.saturating_sub(start.elapsed());
            if self.fav_retried
                || !self.fav_locked_out.load(Ordering::SeqCst)
                || left.is_zero()
                || !self.retry_favorites(left)
            {
                return false;
            }
            self.fav_retried = true;
        }
    }
}
