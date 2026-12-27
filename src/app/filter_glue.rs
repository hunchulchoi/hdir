//! Filtering a list and selecting by pattern.

use super::*;

impl App {
    /// Quick filter (Ctrl+F): open the input on the active panel's filter.
    pub(super) fn open_filter(&mut self) {
        self.status = None;
        let value = self.active_panel().filter().unwrap_or("").to_string();
        self.filter_input = Some(FilterInput {
            panel: self.active,
            cursor: value.chars().count(),
            value,
        });
    }

    /// Each edit narrows the panel at once; Enter keeps the filter, Esc
    /// removes it. Up/Down and paging still move the cursor in the list.
    pub(super) fn handle_filter_key(&mut self, key: KeyEvent) {
        let page = self.page_height.max(1);
        let Some(input) = self.filter_input.as_mut() else {
            return;
        };
        let idx = input.panel.min(1);
        match key.code {
            KeyCode::Esc => {
                self.filter_input = None;
                self.panels[idx].clear_filter();
            }
            KeyCode::Enter => {
                self.filter_input = None;
                self.panels[idx].commit_filter();
                // typing showed nothing; say now why the list is not narrowed
                self.status = self.panels[idx].filter_error();
            }
            KeyCode::Up => self.panels[idx].move_up(),
            KeyCode::Down => self.panels[idx].move_down(),
            KeyCode::PageUp => self.panels[idx].page_up(page),
            KeyCode::PageDown => self.panels[idx].page_down(page),
            _ => {
                let before = input.value.clone();
                crate::dialog::input_key(&mut input.value, &mut input.cursor, key);
                if input.value != before {
                    let text = input.value.clone();
                    let now = (self.clock)();
                    self.panels[idx].preview_filter_at(&text, now);
                }
            }
        }
    }

    /// Keep the typing state honest: the filter input ends (what it hides
    /// leaves the selection) when another window shows or another panel
    /// became active, and no panel stays in typing mode without an input.
    pub(super) fn sync_filter(&mut self) {
        let other_window = self.dialog.is_some()
            || self.screen.is_some()
            || self.viewer.is_some()
            || self.follow_full()
            || self.tool_window().is_some()
            || self.cron_form.is_some()
            || self.env_form.is_some()
            || self.git_write.form.is_some()
            || self.menu.is_some()
            || self.tree.is_some()
            || self.search.is_some()
            || self.jump.is_some()
            || self.palette.is_some()
            || self.dir_jump.is_some()
            || self.alias_view.is_some()
            || self.server_ui.form.is_some()
            || self.compare.is_some()
            || self.env_compare.is_some()
            || self.dircmp.is_some()
            || self.cleanup.is_some()
            || self.rename.is_some()
            || self.cmdline.is_some();
        // its panel went to another folder: the filter was dropped with the
        // old listing, and the typed text is not about the new one
        let dropped = |f: &FilterInput, panels: &[Panel; 2]| {
            !f.value.trim().is_empty() && panels[f.panel].filter().is_none()
        };
        if let Some(f) = &self.filter_input
            && (other_window || f.panel != self.active || dropped(f, &self.panels))
        {
            self.filter_input = None;
        }
        // (one the quit question covers is still being typed)
        let covered = self.under_quit.as_ref().and_then(|u| u.filter.as_ref());
        let open = self.filter_input.as_ref().or(covered).map(|f| f.panel);
        for (i, panel) in self.panels.iter_mut().enumerate() {
            if panel.editing && open != Some(i) {
                panel.commit_filter();
            }
        }
    }

    /// `+` / `-`: ask for a pattern.
    pub(super) fn open_select_pattern(&mut self, select: bool) {
        self.status = None;
        self.show_select_pattern(select, "*");
    }

    /// The `+` / `-` input holding `initial`.
    pub(super) fn show_select_pattern(&mut self, select: bool, initial: &str) {
        let (title, prompt) = if select {
            (
                crate::i18n::t("선택", "Select"),
                crate::i18n::t(
                    "패턴 (; 여러 개, 끝 /=폴더, 예 *.log >10M older:7d):",
                    "Pattern (; several, end / = folders, e.g. *.log >10M older:7d):",
                ),
            )
        } else {
            (
                crate::i18n::t("선택 해제", "Unselect"),
                crate::i18n::t(
                    "패턴 (; 여러 개, 끝 /=폴더, 예 *.log >10M older:7d):",
                    "Pattern (; several, end / = folders, e.g. *.log >10M older:7d):",
                ),
            )
        };
        self.dialog = Some((
            Dialog::input(title, prompt, initial),
            PendingAction::SelectPattern { select },
        ));
    }

    /// Alt+= / Alt+-: the files with the cursor file's extension.
    pub(super) fn select_same_extension(&mut self, select: bool) {
        self.status = None;
        match self.active_panel_mut().select_same_extension(select) {
            Some(_) => self.selection_status(),
            None => {
                self.status = Some(
                    crate::i18n::t(
                        "파일에 커서를 두고 누르세요 (폴더는 해당 없음)",
                        "Put the cursor on a file (folders do not count)",
                    )
                    .to_string(),
                )
            }
        }
    }

    pub(super) fn selection_status(&mut self) {
        let n = self.active_panel().selected.len();
        self.status = Some(crate::tr!("{n}개 선택", "{n} selected"));
    }
}
