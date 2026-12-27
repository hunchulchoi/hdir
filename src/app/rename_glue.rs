//! Renaming many files: by pattern and as a list.

use super::*;

impl App {
    /// Ctrl+R: open the multi-rename form on the selected items (or the one
    /// under the cursor).
    pub(super) fn open_multi_rename(&mut self) {
        if self.active_panel().location.is_remote() {
            self.status = Some(
                crate::i18n::t(
                    "원격 패널에서는 아직 지원하지 않음",
                    "Not supported on remote panels yet",
                )
                .into(),
            );
            return;
        }
        if self.busy() {
            self.status = Some(crate::i18n::t("작업 진행 중", "Operation in progress").into());
            return;
        }
        if self.active_panel().is_list() {
            self.open_list_rename();
            return;
        }
        let (items, existing, cursor_name, cwd) = {
            let panel = self.active_panel();
            // the whole listing: a quick filter hides entries but keeps them
            // selected, and their names are taken
            let listing = if panel.all.is_empty() {
                &panel.entries
            } else {
                &panel.all
            };
            let real = |e: &&crate::panel::Entry| e.kind != EntryKind::Parent;
            let wanted: Vec<&crate::panel::Entry> = if panel.selected.is_empty() {
                panel.current().into_iter().filter(real).collect()
            } else {
                listing
                    .iter()
                    .filter(real)
                    .filter(|e| panel.selected.contains(&e.os_name))
                    .collect()
            };
            let items: Vec<crate::rename::Item> = wanted
                .iter()
                .map(|e| crate::rename::Item {
                    name: e.os_name.clone(),
                    is_dir: e.kind == EntryKind::Dir,
                })
                .collect();
            let existing: Vec<OsString> = listing
                .iter()
                .filter(real)
                .map(|e| e.os_name.clone())
                .collect();
            let cursor_name = panel
                .current()
                .filter(|e| e.kind != EntryKind::Parent)
                .map(|e| e.os_name.clone());
            (items, existing, cursor_name, panel.cwd.clone())
        };
        if items.is_empty() {
            self.status =
                Some(crate::i18n::t("이름을 바꿀 항목이 없음", "Nothing to rename").into());
            return;
        }
        self.status = None;
        self.rename = Some(crate::rename_view::RenameForm::new(
            self.active,
            cwd,
            items,
            existing,
            cursor_name,
        ));
    }

    /// [`Self::open_multi_rename`] on a list of found files: they are in many
    /// folders, whose names a worker reads for the preview.
    fn open_list_rename(&mut self) {
        let names = self.selected_or_current();
        if self.refuse_unread(&names) {
            return;
        }
        let wanted: std::collections::HashSet<&OsStr> =
            names.iter().map(OsString::as_os_str).collect();
        let panel = self.active_panel();
        let listing = match panel.all.is_empty() {
            true => &panel.entries,
            false => &panel.all,
        };
        // (in the order of the list: the counter follows it)
        let items: Vec<(PathBuf, bool)> = listing
            .iter()
            .filter(|e| e.kind != EntryKind::Parent && wanted.contains(e.os_name.as_os_str()))
            .map(|e| (PathBuf::from(&e.os_name), e.kind == EntryKind::Dir))
            .collect();
        if items.is_empty() {
            self.status =
                Some(crate::i18n::t("이름을 바꿀 항목이 없음", "Nothing to rename").into());
            return;
        }
        let root = panel.cwd.clone();
        let form = crate::rename_view::RenameForm::for_list(
            self.active,
            root.clone(),
            items,
            |rel| match rel.as_os_str().is_empty() {
                true => root.clone(),
                false => panel.path_of(rel.as_os_str()),
            },
            crate::rename_view::read_names,
        );
        self.status = None;
        self.rename = Some(form);
    }

    pub(super) fn tick_rename(&mut self) -> bool {
        self.rename.as_mut().is_some_and(|f| f.poll())
    }

    pub(super) fn handle_rename_key(&mut self, key: KeyEvent) {
        use crate::rename_view::FormEvent;
        let Some(form) = self.rename.as_mut() else {
            return;
        };
        match form.key(key) {
            FormEvent::None => {}
            FormEvent::Cancel => self.rename = None,
            FormEvent::Apply => {
                if self.busy() {
                    // keep the form: nothing typed is lost
                    self.status =
                        Some(crate::i18n::t("작업 진행 중", "Operation in progress").into());
                    return;
                }
                let Some(form) = self.rename.take() else {
                    return;
                };
                self.status = Some(crate::i18n::t("이름 변경 중…", "Renaming…").into());
                let (panel, dir) = (form.panel, form.dir.clone());
                if let Some(groups) = form.groups() {
                    let (r, g) = (dir.clone(), groups.clone());
                    let kind = BgKind::MultiRenameIn {
                        panel,
                        root: dir,
                        groups,
                    };
                    self.task = Some(BgTask::spawn(kind, move || {
                        let fold = crate::rename::Rules::default().fold_case;
                        let marks = std::cell::RefCell::default();
                        let run = |d: &std::path::Path, p: &[(String, String)]| {
                            crate::rename::apply_marked(d, p, fold, &marks)
                        };
                        let done = crate::rename::apply_groups(&r, &g, &run);
                        BgResult::MultiRename(done.map(|()| marks.into_inner()))
                    }));
                    return;
                }
                let pairs = form.changes();
                let focus = form.cursor_target();
                let (d, p) = (dir.clone(), pairs.clone());
                self.task = Some(BgTask::spawn(
                    BgKind::MultiRename {
                        panel,
                        dir,
                        pairs,
                        focus,
                    },
                    move || {
                        let fold = crate::rename::Rules::default().fold_case;
                        let marks = std::cell::RefCell::default();
                        let run = |d: &std::path::Path, p: &[(String, String)]| {
                            crate::rename::apply_marked(d, p, fold, &marks)
                        };
                        let g = [crate::rename::Group { dir: d, pairs: p }];
                        let done = crate::rename::apply_groups(&g[0].dir, &g, &run);
                        BgResult::MultiRename(done.map(|()| marks.into_inner()))
                    },
                ));
            }
        }
    }
}
