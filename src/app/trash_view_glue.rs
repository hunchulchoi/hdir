//! The trash view.

use super::*;

impl App {
    // ---- trash view ----

    /// Make panel `i` (0 left, 1 right) the active one, as Tab would.
    /// The location menu of a side; one that is not on screen comes first.
    pub(super) fn connect_side(&mut self, i: usize) {
        if self.one_panel() {
            self.focus_panel(i);
        }
        self.open_location_menu(i);
    }

    pub(super) fn focus_panel(&mut self, i: usize) {
        if self.active != i {
            self.invalidate_probe();
            self.active = i;
        }
    }

    pub(super) fn open_trash_view(&mut self) {
        if self.task.is_some() {
            self.status = Some(crate::i18n::t("작업 진행 중", "Operation in progress").into());
            return;
        }
        if !self.trash.supports_view() {
            // No in-panel view: the OS file manager shows (and restores from)
            // the trash. Spawning a process must not block the UI.
            let store = Arc::clone(&self.trash);
            self.task = Some(BgTask::spawn(BgKind::OpenOsTrash, move || {
                BgResult::OpenOsTrash(store.open_os_trash())
            }));
            self.status = Some(crate::i18n::t("휴지통 여는 중…", "Opening trash…").into());
            return;
        }
        let idx = self.active;
        self.trash_views[idx] = Some(TrashView::new(self.panels[idx].cwd.clone()));
        let store = Arc::clone(&self.trash);
        self.task = Some(BgTask::spawn(BgKind::TrashList { panel: idx }, move || {
            BgResult::TrashList(store.list())
        }));
        self.status = Some(crate::i18n::t("휴지통 읽는 중…", "Reading trash…").into());
    }

    pub(super) fn close_trash_view(&mut self, idx: usize) {
        if self.trash_views[idx].take().is_some() {
            self.status = None;
            // Restores may have changed the directory underneath.
            self.reload_after_op(idx, None);
        }
    }

    pub(super) fn handle_trash_key(&mut self, key: KeyEvent) {
        let Some(action) = self.settings.keymap.lookup(Context::Trash, &key) else {
            if !self.open_leader(&key, Context::Trash) {
                self.hint_unbound(&key, Context::Trash);
            }
            if matches!(key.code, KeyCode::F(_)) {
                self.status = Some(
                    crate::i18n::t("휴지통에서는 사용할 수 없음", "Not available in trash").into(),
                );
            }
            return;
        };
        self.trash_action(action, matches!(key.code, KeyCode::F(_)));
    }

    /// An action of the trash view's keymap (a key, or the leader menu);
    /// `f_key` = it came from a function key.
    pub(super) fn trash_action(&mut self, action: Action, f_key: bool) {
        let idx = self.active;
        let page = self.page_height.max(1);
        let moved = |app: &mut App, f: &dyn Fn(&mut TrashView)| {
            if app.task.is_none() {
                app.status = None;
            }
            if let Some(v) = app.trash_views[idx].as_mut() {
                f(v);
            }
        };
        match action {
            Action::Cancel | Action::Parent => self.close_trash_view(idx),
            Action::SwitchPanel => self.active = 1 - self.active,
            Action::PanelCount => self.toggle_panel_count(),
            Action::ContextMenu => self.open_context_menu(),
            Action::FocusLeft => self.focus_panel(0),
            Action::FocusRight => self.focus_panel(1),
            Action::Quit | Action::QuitNoCd => {
                self.quit_or_ask(action == Action::Quit, Context::Trash)
            }
            // Already in the trash view.
            Action::TrashView => {}
            Action::Subshell => self.say_no_shell_in_trash(),
            Action::PanelShell => self.toggle_shell(),
            Action::JobList => self.open_job_list(),
            // its commands are the panel's; here Copy restores and Delete
            // purges, so the palette's labels would mislead
            Action::CommandPalette => {
                self.status = Some(
                    crate::i18n::t(
                        "휴지통에서는 명령 팔레트를 쓸 수 없음 (Esc로 나간 뒤 사용)",
                        "The command palette is not available in the trash (leave with Esc first)",
                    )
                    .into(),
                );
            }
            Action::QuickView => self.toggle_quick_view(),
            // closes an open pane, or says there is nothing to follow here
            Action::FollowLog => self.toggle_follow(),
            // Shift+F8 is the same as F8 here: the trash view only purges
            Action::Delete | Action::DeletePermanent => self.open_trash_purge(),
            Action::EmptyTrash => self.open_trash_empty(),
            Action::SelectAll => {
                if let Some(v) = self.trash_views[idx].as_mut() {
                    let n = v.select_all();
                    self.status = v
                        .selection_summary()
                        .or_else(|| Some(crate::tr!("{n}개 선택", "{n} selected")));
                }
            }
            Action::SelectOlder => self.open_trash_select_older(),
            Action::Sort => self.toggle_trash_sort(),
            Action::Copy | Action::Enter => self.open_trash_restore(),
            Action::CursorUp => moved(self, &TrashView::move_up),
            Action::CursorDown => moved(self, &TrashView::move_down),
            Action::PageUp => moved(self, &|v| v.page_up(page)),
            Action::PageDown => moved(self, &|v| v.page_down(page)),
            Action::Home => moved(self, &TrashView::home),
            Action::End => moved(self, &TrashView::end),
            Action::ToggleSelect => moved(self, &TrashView::toggle_current),
            _ => {
                if f_key {
                    self.status = Some(
                        crate::i18n::t("휴지통에서는 사용할 수 없음", "Not available in trash")
                            .into(),
                    );
                }
            }
        }
    }

    /// The trash view of the active panel once its listing has been read and
    /// holds something; else says why not.
    fn listed_trash(&mut self) -> Option<&TrashView> {
        let view = self.trash_views[self.active].as_ref()?;
        let why: String = if view.loading {
            crate::i18n::t("휴지통 읽는 중…", "Reading the trash…").into()
        } else if let Some(err) = &view.error {
            err.clone()
        } else if view.entries.is_empty() {
            crate::i18n::t("휴지통이 비어 있음", "The trash is empty").into()
        } else {
            return Some(view);
        };
        self.status = Some(why);
        None
    }

    /// `+` in the trash view: ask for the age, 30 days filled in.
    fn open_trash_select_older(&mut self) {
        if self.listed_trash().is_none() {
            return;
        }
        self.status = None;
        self.show_trash_select_older("30");
    }

    fn show_trash_select_older(&mut self, initial: &str) {
        self.dialog = Some((
            Dialog::input(
                crate::i18n::t("오래된 항목 선택", "Select old items"),
                crate::i18n::t(
                    "며칠 이상 지난 항목 (1-36500):",
                    "Deleted at least this many days ago (1-36500):",
                ),
                initial,
            ),
            PendingAction::TrashSelectOlder { panel: self.active },
        ));
    }

    /// Only selects: deleting stays F8 with its own question.
    pub(super) fn select_trash_older(&mut self, panel: usize, text: &str) {
        let Some(days) = trash::parse_days(text) else {
            // back to the input with the text, to fix it
            self.show_trash_select_older(text);
            self.status = Some(
                crate::i18n::t(
                    "1부터 36500까지의 정수를 입력하세요",
                    "Type a whole number from 1 to 36500",
                )
                .into(),
            );
            return;
        };
        let now = crate::clock::unix_secs((self.clock)());
        let Some(view) = self.trash_views[panel].as_mut() else {
            return;
        };
        let found = view.select_older_than(days, now);
        let summary = view.selection_summary();
        self.status = if found > 0 {
            summary
        } else {
            let mut s = crate::tr!(
                "{days}일 이상 지난 항목이 없음",
                "No item was deleted {days} or more days ago"
            );
            // F8 still acts on what was selected before
            if let Some(kept) = summary {
                s.push_str(&crate::tr!(
                    " · 기존 선택 유지: {kept}",
                    " · selection kept: {kept}"
                ));
            }
            Some(s)
        };
    }

    /// Ctrl+S in the trash view: newest first / largest first.
    fn toggle_trash_sort(&mut self) {
        let Some(view) = self.trash_views[self.active].as_mut() else {
            return;
        };
        view.set_sort(view.sort.other());
        // a running task keeps its own message
        if self.task.is_none() {
            let mut s = crate::tr!("정렬: {}", "Order: {}", view.sort.label());
            if let Some(summary) = view.selection_summary() {
                s = format!("{s} · {summary}");
            }
            self.status = Some(s);
        }
    }

    /// Entries a restore/purge in panel `idx` applies to.
    pub(super) fn trash_targets(&self, idx: usize) -> Vec<TrashEntry> {
        self.trash_views[idx]
            .as_ref()
            .map(TrashView::targets)
            .unwrap_or_default()
    }

    fn open_trash_restore(&mut self) {
        if self.busy() {
            self.status = Some(crate::i18n::t("작업 진행 중", "Operation in progress").into());
            return;
        }
        let idx = self.active;
        let entries = self.trash_targets(idx);
        if entries.is_empty() {
            return;
        }
        // Of items with the same original path the newest comes back,
        // whatever order the view shows.
        let mut entries = entries;
        trash::sort_newest_first(&mut entries);
        // Items without a known original location cannot be restored.
        let (known, unknown): (Vec<TrashEntry>, Vec<TrashEntry>) = entries
            .into_iter()
            .partition(|e| e.original_path().is_some());
        if known.is_empty() {
            let names: Vec<String> = unknown.iter().take(3).map(TrashEntry::name).collect();
            self.status = Some(crate::tr!(
                "원래 위치를 알 수 없어 복원할 수 없음: {}",
                "Cannot restore, original location unknown: {}",
                names.join(", ")
            ));
            return;
        }
        // the shell puts it back by the path it knows: where Win32 would read
        // another item (`foo.` for `foo`) nothing is restored
        let (known, risky): (Vec<TrashEntry>, Vec<TrashEntry>) = known.into_iter().partition(|e| {
            e.original_path()
                .is_some_and(|p| crate::platform::plain_only(&p).is_ok())
        });
        if known.is_empty() {
            self.status = risky
                .first()
                .and_then(|e| e.original_path())
                .and_then(|p| crate::platform::plain_only(&p).err());
            return;
        }
        let skipped = unknown.len() + risky.len();
        let store = Arc::clone(&self.trash);
        self.task = Some(BgTask::spawn(
            BgKind::TrashRestore { panel: idx },
            move || {
                let result = trash::restore_verified(&*store, &known);
                BgResult::TrashRestore(result, skipped, store.list())
            },
        ));
        self.status = Some(crate::i18n::t("복원 중…", "Restoring…").into());
    }

    /// F8 (or Shift+F8) in the trash view: the red two-button question whose
    /// bare Enter cancels.
    fn open_trash_purge(&mut self) {
        let idx = self.active;
        let entries = self.trash_targets(idx);
        if entries.is_empty() {
            return;
        }
        let mut msg: Vec<String> = entries.iter().take(5).map(TrashEntry::name).collect();
        if entries.len() > 5 {
            msg.push(crate::tr!("외 {}개", "and {} more", entries.len() - 5));
        }
        self.status = None;
        let title = crate::i18n::t("영구 삭제", "Permanent delete");
        msg.insert(0, permanent_head(entries.len()));
        let dialog = Dialog::danger_choice(
            title,
            msg,
            crate::i18n::t("삭제", "Delete"),
            crate::i18n::t("취소", "Cancel"),
        )
        .reflow();
        self.dialog = Some((
            dialog,
            PendingAction::TrashPurge {
                panel: idx,
                entries,
            },
        ));
    }

    /// F7 in the trash view: every item it lists goes for good, after the red
    /// two-button question whose bare Enter cancels. Items trashed after the
    /// listing are not touched.
    fn open_trash_empty(&mut self) {
        let idx = self.active;
        let Some(view) = self.trash_views[idx].as_ref() else {
            return;
        };
        // an unread or failed listing is not an empty trash
        if view.loading {
            self.status = Some(crate::i18n::t("휴지통 읽는 중…", "Reading the trash…").into());
            return;
        }
        if let Some(err) = &view.error {
            self.status = Some(err.clone());
            return;
        }
        if self.busy() {
            self.status = Some(crate::i18n::t("작업 진행 중", "Operation in progress").into());
            return;
        }
        let entries: Vec<TrashEntry> = view.entries.clone();
        if entries.is_empty() {
            self.status = Some(crate::i18n::t("휴지통이 비어 있음", "The trash is empty").into());
            return;
        }
        let mut msg: Vec<String> = entries.iter().take(5).map(TrashEntry::name).collect();
        if entries.len() > 5 {
            msg.push(crate::tr!("외 {}개", "and {} more", entries.len() - 5));
        }
        msg.insert(0, permanent_head(entries.len()));
        self.status = None;
        let dialog = Dialog::danger_choice(
            crate::i18n::t("휴지통 비우기", "Empty trash"),
            msg,
            crate::i18n::t("비우기", "Empty"),
            crate::i18n::t("취소", "Cancel"),
        )
        .reflow();
        self.dialog = Some((
            dialog,
            PendingAction::TrashPurge {
                panel: idx,
                entries,
            },
        ));
    }

    /// Apply a fresh listing to the trash view of `panel` (if still open);
    /// returns the error message on failure.
    pub(super) fn apply_trash_listing(
        &mut self,
        panel: usize,
        res: &TrashListing,
    ) -> Result<(), String> {
        let Some(view) = self.trash_views[panel].as_mut() else {
            return Ok(());
        };
        match res {
            Ok(entries) => {
                view.set_entries(entries.clone());
                Ok(())
            }
            Err(e) => {
                view.loading = false;
                view.error = Some(e.clone());
                Err(e.clone())
            }
        }
    }

    /// Apply one listing to every open trash view (a change in one panel
    /// affects the other); returns `panel`'s error.
    pub(super) fn apply_trash_listing_all(
        &mut self,
        panel: usize,
        res: &TrashListing,
    ) -> Result<(), String> {
        let _ = self.apply_trash_listing(1 - panel, res);
        self.apply_trash_listing(panel, res)
    }

    pub(super) fn finish_trash_restore(
        &mut self,
        panel: usize,
        result: RestoreResult,
        unknown: usize,
        list: TrashListing,
    ) {
        let _ = self.apply_trash_listing_all(panel, &list);
        let dirs: Vec<PathBuf> = result
            .restored
            .iter()
            .filter_map(|p| p.parent().map(PathBuf::from))
            .collect();
        for i in 0..2 {
            if dirs.contains(&self.panels[i].cwd) {
                self.reload_after_op(i, None);
            }
        }
        let mut status = result.summary();
        if unknown > 0 {
            status.push_str(&crate::tr!(
                " · 원래 위치를 알 수 없어 건너뜀: {unknown}개",
                " · skipped, original location unknown: {unknown}"
            ));
        }
        if let Some(failure) = fail_glue::restore_failure(&result, unknown) {
            self.tell_failure(failure);
        }
        self.status = Some(status);
    }
}
