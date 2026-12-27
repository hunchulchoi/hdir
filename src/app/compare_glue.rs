//! Comparing two files and two folders.

use super::*;

/// One of the two files to compare.
pub(super) struct CompareTarget {
    pub panel: usize,
    pub path: PathBuf,
}

impl CompareTarget {
    fn is_env(&self) -> bool {
        let name = self.path.file_name();
        name.is_some_and(|n| crate::env_guard::is_env_filename(&n.to_string_lossy()))
    }
}

impl App {
    /// Ctrl+K: the two files to compare (see [`App::compare_targets`]) open in
    /// the compare view; the diff itself runs on a worker.
    /// Ctrl+Y: compare the folders of the two panels; the walk runs on a
    /// worker and the results page fills in when it is done.
    pub(super) fn open_dircmp(&mut self) {
        let opts = crate::dircmp_fs::Options {
            hidden: self.active_panel().show_hidden,
            ..crate::dircmp_fs::Options::default()
        };
        self.status = None;
        // paths as the panels hold them: never canonicalized
        self.dircmp = Some(crate::dircmp_view::DirCmpView::spawn(
            self.panels[0].cwd.clone(),
            self.panels[1].cwd.clone(),
            opts,
        ));
    }

    pub(super) fn tick_dircmp(&mut self) -> bool {
        self.dircmp.as_mut().is_some_and(|v| v.poll())
    }

    pub(super) fn handle_dircmp_key(&mut self, key: KeyEvent) {
        use crate::dircmp::{Category, Plan};
        let Some(action) = self.settings.keymap.lookup(Context::DirCompare, &key) else {
            return;
        };
        let Some(view) = self.dircmp.as_mut() else {
            return;
        };
        self.status = None;
        match action {
            Action::CursorUp => view.move_by(-1),
            Action::CursorDown => view.move_by(1),
            Action::PageUp => view.move_by(-view.page()),
            Action::PageDown => view.move_by(view.page()),
            Action::Home => view.home(),
            Action::End => view.end(),
            Action::DirToRight | Action::DirToLeft => {
                let plan = if action == Action::DirToRight {
                    Plan::ToRight
                } else {
                    Plan::ToLeft
                };
                if view.current().is_some() && !view.set_plan(plan) {
                    self.status = Some(
                        crate::i18n::t(
                            "그 항목은 그 방향으로 복사할 수 없음",
                            "That row cannot be copied that way",
                        )
                        .to_string(),
                    );
                }
            }
            Action::DirSkip => view.toggle_skip(),
            Action::DirClear => view.clear_plan(),
            Action::DirShowOnlyLeft => view.toggle_category(Category::OnlyLeft),
            Action::DirShowOnlyRight => view.toggle_category(Category::OnlyRight),
            Action::DirShowSame => view.toggle_category(Category::Same),
            Action::DirShowNewer => view.toggle_category(Category::Newer),
            Action::DirShowDiffer => view.toggle_category(Category::Different),
            Action::DirSubdirs => {
                view.opts.subdirs = !view.opts.subdirs;
                view.restart();
            }
            Action::DirContent => {
                view.opts.content = !view.opts.content;
                view.restart();
            }
            Action::ToggleHidden => {
                view.opts.hidden = !view.opts.hidden;
                view.restart();
            }
            Action::DirApply => self.confirm_dircmp_apply(),
            // the first Esc stops a running compare, the next closes
            Action::Cancel if view.running() => view.cancel(),
            // closing drops the view: its worker is told to stop
            Action::Cancel | Action::Quit => self.dircmp = None,
            _ => {}
        }
    }

    /// F5 / Enter in the folder compare: ask once, then copy as planned.
    fn confirm_dircmp_apply(&mut self) {
        let Some(view) = self.dircmp.as_ref() else {
            return;
        };
        if view.running() {
            self.status = Some(crate::i18n::t("비교 중", "Still comparing").to_string());
            return;
        }
        let batches = view.batches();
        if batches.is_empty() {
            self.status =
                Some(crate::i18n::t("복사할 항목이 없음", "Nothing planned to copy").to_string());
            return;
        }
        let sum = view.summary();
        let mut lines = Vec::new();
        if sum.to_right.items > 0 {
            lines.push(crate::tr!(
                "→ 오른쪽으로 {}개 ({})",
                "→ to the right: {} ({})",
                sum.to_right.items,
                ui::human_size(sum.to_right.bytes)
            ));
        }
        if sum.to_left.items > 0 {
            lines.push(crate::tr!(
                "← 왼쪽으로 {}개 ({})",
                "← to the left: {} ({})",
                sum.to_left.items,
                ui::human_size(sum.to_left.bytes)
            ));
        }
        let hidden = view.hidden_planned();
        if hidden > 0 {
            lines.push(crate::tr!(
                "숨긴 그룹의 {hidden}개는 복사하지 않음",
                "{hidden} in hidden groups are not copied"
            ));
        }
        lines.push(
            crate::i18n::t(
                "크기는 숨김·마운트된 폴더 안의 내용만큼 늘 수 있음",
                "Sizes may grow by hidden or mounted content inside folders",
            )
            .to_string(),
        );
        lines.push(String::new());
        lines.push(
            crate::i18n::t(
                "이미 있는 파일은 덮어쓸지 하나씩 묻습니다.",
                "Files that exist are asked about one by one.",
            )
            .to_string(),
        );
        lines.push(crate::i18n::t("삭제는 하지 않습니다.", "Nothing is deleted.").to_string());
        self.status = None;
        let (left, right) = (view.left.clone(), view.right.clone());
        self.dialog = Some((
            Dialog::confirm(crate::i18n::t("계획대로 복사", "Copy as planned"), lines).reflow(),
            PendingAction::DirApply {
                left,
                right,
                batches,
            },
        ));
    }

    /// The confirmed plan runs as ONE copy job (progress, overwrite questions
    /// and cancel work as for F5); the page closes and both panels reload when
    /// it ends.
    pub(super) fn start_dircmp_copy(
        &mut self,
        left: PathBuf,
        right: PathBuf,
        batches: Vec<crate::dircmp::Batch>,
    ) {
        // a full line keeps the page and its plan: nothing is thrown away
        if self.queue.is_full() {
            self.status = Some(self.line_full());
            return;
        }
        let at = |root: &Path, rel: &Path| {
            if rel.as_os_str().is_empty() {
                root.to_path_buf()
            } else {
                crate::platform::exact(&root.join(rel))
            }
        };
        let jobs: Vec<crate::job::CopyBatch> = batches
            .iter()
            .map(|b| {
                let (from, to) = if b.to_right {
                    (&left, &right)
                } else {
                    (&right, &left)
                };
                let src_dir = at(from, &b.src_parent);
                let dest_dir = at(to, &b.dest_parent);
                let checks = b
                    .seen
                    .iter()
                    .zip(&b.names)
                    .map(|((src, dst), name)| crate::job::Check {
                        src: crate::job::Seen::of(src),
                        // where the copy lands: on the file it replaces, as
                        // that side spells it, else under the source's name
                        dst: dst.as_ref().map_or_else(
                            || crate::platform::join_exact(&dest_dir, name),
                            |d| crate::platform::exact(&to.join(&d.rel)),
                        ),
                        dst_seen: dst.as_ref().map(crate::job::Seen::of),
                        landing: crate::platform::join_exact(&dest_dir, name),
                    })
                    .collect();
                crate::job::CopyBatch {
                    sources: b
                        .names
                        .iter()
                        .map(|n| crate::platform::join_exact(&src_dir, n))
                        .collect(),
                    dest_dir,
                    checks,
                }
            })
            .collect();
        self.dircmp = None;
        self.status = None;
        let (from, to) = (
            crate::platform::shown(&left),
            crate::platform::shown(&right),
        );
        // the user's selection is not this job's to clear: no folder is "the
        // source folder", so nothing matches
        let plan = Plan::new(
            tasks::Kind::Sync,
            from,
            to,
            vec![left, right],
            What::Batches(jobs),
            JobKind::Copy,
        );
        self.enqueue(plan.without_source_folder());
    }

    pub(super) fn open_compare(&mut self) {
        match self.compare_targets() {
            Ok(pair) => {
                self.status = None;
                // by variable, and never line by line: that shows the values
                if pair.iter().all(CompareTarget::is_env) {
                    self.open_env_compare(pair);
                } else {
                    let [left, right] = pair.map(|t| t.path);
                    let mask = self.settings.mask_env;
                    let view = crate::compare_view::CompareView::spawn_masking(left, right, mask);
                    self.compare = Some(view);
                }
            }
            Err(msg) => self.status = Some(msg),
        }
    }

    /// The two files to compare (see [`App::picked_to_compare`]); on a
    /// server only two `.env` files.
    pub(super) fn compare_targets(&self) -> Result<[CompareTarget; 2], String> {
        let remote = |i: usize| self.panels[i].location.is_remote();
        let two = self.active_panel().selected.len() == 2;
        let on_a_server = remote(self.active) || (!two && remote(1 - self.active));
        match self.picked_to_compare() {
            Ok(pair) if !on_a_server || pair.iter().all(CompareTarget::is_env) => Ok(pair),
            // (a trash view here is told before the server over there)
            _ if on_a_server
                && (remote(self.active) || self.trash_views[self.active].is_none()) =>
            {
                Err(crate::i18n::t(
                    "원격 패널에서는 아직 지원하지 않음",
                    "Not supported on remote panels yet",
                )
                .to_string())
            }
            other => other,
        }
    }

    /// Exactly two files selected in the active panel, else the cursor files
    /// of both panels. Returned in panel order (left panel's file first).
    /// Only entry kinds are looked at here; the worker checks the files.
    fn picked_to_compare(&self) -> Result<[CompareTarget; 2], String> {
        let not_file = || {
            crate::i18n::t(
                "비교는 일반 파일끼리만 가능함",
                "Only regular files can be compared",
            )
            .to_string()
        };
        let regular = |e: &crate::panel::Entry| {
            matches!(
                e.kind,
                EntryKind::File
                    | EntryKind::Symlink {
                        target_is_dir: false
                    }
            )
        };
        let active = self.active_panel();
        let of = |panel: usize, e: &crate::panel::Entry| CompareTarget {
            panel,
            path: self.panels[panel].entry_path(e),
        };
        if self.trash_views[self.active].is_some() {
            return Err(not_file());
        }
        if active.selected.len() == 2 {
            // listing order, not the set's: the left/right order is stable
            let listing = if active.all.is_empty() {
                &active.entries
            } else {
                &active.all
            };
            // `..` in the selection is a folder, not a stale name
            if listing
                .iter()
                .any(|e| e.kind == EntryKind::Parent && active.selected.contains(&e.os_name))
            {
                return Err(not_file());
            }
            let picked: Vec<&crate::panel::Entry> = listing
                .iter()
                .filter(|e| e.kind != EntryKind::Parent && active.selected.contains(&e.os_name))
                .collect();
            if picked.len() != 2 {
                // the selection names files that are no longer listed
                return Err(crate::i18n::t(
                    "선택한 항목이 목록에 없음. 목록을 다시 읽으세요",
                    "A selected item is no longer listed; reload the panel",
                )
                .to_string());
            }
            if !picked.iter().all(|e| regular(e)) {
                return Err(not_file());
            }
            return Ok([of(self.active, picked[0]), of(self.active, picked[1])]);
        }
        let other_idx = 1 - self.active;
        let other = &self.panels[other_idx];
        if self.trash_views[other_idx].is_some() {
            return Err(not_file());
        }
        let (Some(mine), Some(theirs)) = (active.current(), other.current()) else {
            return Err(not_file());
        };
        if !regular(mine) || !regular(theirs) {
            return Err(not_file());
        }
        let (a, b) = (of(self.active, mine), of(other_idx, theirs));
        Ok(if self.active == 0 { [a, b] } else { [b, a] })
    }

    pub(super) fn tick_compare(&mut self) -> bool {
        self.compare.as_mut().is_some_and(|c| c.poll())
    }

    pub(super) fn handle_compare_key(&mut self, key: KeyEvent) {
        let Some(action) = self.settings.keymap.lookup(Context::Compare, &key) else {
            return;
        };
        let Some(view) = self.compare.as_mut() else {
            return;
        };
        match action {
            Action::CursorUp => view.scroll_by(-1),
            Action::CursorDown => view.scroll_by(1),
            Action::PageUp => view.scroll_by(-view.page()),
            Action::PageDown => view.scroll_by(view.page()),
            Action::Home => view.home(),
            Action::End => view.end(),
            Action::NextHunk => {
                view.next_hunk();
            }
            Action::PrevHunk => {
                view.prev_hunk();
            }
            Action::ToggleEqual => view.toggle_equal(),
            // closing drops the receiver: a running compare's result is ignored
            Action::Cancel | Action::Quit => self.compare = None,
            _ => {}
        }
    }
}
