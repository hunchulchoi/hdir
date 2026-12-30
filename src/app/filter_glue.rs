//! Filtering a list and selecting by pattern, with Tab completion (`HDIR-472`).

use super::*;
use crate::filter_complete::{self, EntryRef, FilterCand, FilterMatches, Target};
use crate::i18n::t;

/// An Enter so soon after one that accepted a completion candidate is that key
/// held down (matches `complete_glue::TOOK_GUARD`).
const TOOK_GUARD: Duration = Duration::from_millis(300);

/// Active Tab-completion session for the quick filter or `+`/`-` pattern dialog.
pub(super) struct FilterCompletion {
    panel: usize,
    cwd: PathBuf,
    listing_gen: u64,
    select_mode: bool,
    orig_value: String,
    orig_cursor: usize,
    shown_value: String,
    shown_cursor: usize,
    target: Target,
    matches: FilterMatches,
    selected: Option<usize>,
}

impl App {
    /// Quick filter (Ctrl+F): open the input on the active panel's filter.
    pub(super) fn open_filter(&mut self) {
        self.status = None;
        self.filter_complete = None;
        self.filter_took_enter = None;
        let value = self.active_panel().filter().unwrap_or("").to_string();
        self.filter_input = Some(FilterInput {
            panel: self.active,
            cursor: value.chars().count(),
            value,
        });
    }

    /// Candidates currently open for `select_mode` (`false` = Ctrl+F, `true` = `+`/`-`),
    /// for rendering in the info column.
    pub(super) fn filter_completion_view(
        &self,
        select_mode: bool,
    ) -> Option<(&[FilterCand], Option<usize>, usize, bool)> {
        let c = self.filter_complete.as_ref()?;
        (c.select_mode == select_mode).then_some((
            &c.matches.items,
            c.selected,
            c.matches.total,
            c.matches.exact_total,
        ))
    }

    /// Shared Tab-completion state machine for both Ctrl+F (`select_mode = false`)
    /// and `+`/`-` (`select_mode = true`). Returns `true` when the key was handled.
    fn run_filter_completion(&mut self, key: KeyEvent, select_mode: bool) -> bool {
        let now = (self.mono)();
        if matches!(key.code, KeyCode::Modifier(_)) {
            return self
                .filter_complete
                .as_ref()
                .is_some_and(|c| c.select_mode == select_mode);
        }

        // Held-Enter guard: time counts from the choice; swallowed Enters do
        // not push it forward.
        if let Some(took) = self.filter_took_enter.take()
            && key.code == KeyCode::Enter
            && (key.kind == KeyEventKind::Repeat
                || now.saturating_duration_since(took) < TOOK_GUARD)
        {
            self.filter_took_enter = Some(took);
            self.status = Some(
                t(
                    "후보를 골랐음. Enter를 한 번 더 누르면 적용",
                    "Choice taken. Press Enter again to apply",
                )
                .into(),
            );
            return true;
        }

        let Some((panel_idx, cur_val, cur_pos)) = self.filter_text_state(select_mode) else {
            self.filter_complete = None;
            return false;
        };

        let listed = self.filter_complete.as_ref().is_some_and(|c| {
            c.select_mode == select_mode
                && c.panel == panel_idx
                && c.shown_value == cur_val
                && c.shown_cursor == cur_pos
        });
        if !listed {
            self.filter_complete = None;
        }

        let back = match key.code {
            KeyCode::BackTab => Some(true),
            KeyCode::Tab => Some(key.modifiers.contains(KeyModifiers::SHIFT)),
            _ => None,
        };
        if let Some(back) = back {
            if listed {
                self.cycle_filter_completion(back);
            } else if !back {
                self.begin_filter_completion(panel_idx, cur_val, cur_pos, select_mode);
            }
            return true;
        }

        let Some(open) = self.filter_complete.take() else {
            return false;
        };
        match key.code {
            KeyCode::Esc => {
                self.set_filter_text(
                    open.select_mode,
                    open.panel,
                    open.orig_value,
                    open.orig_cursor,
                );
                self.status = None;
                true
            }
            KeyCode::Enter => {
                self.filter_took_enter = Some(now);
                self.status = None;
                true
            }
            // Any other key keeps the shown choice and performs its own work.
            _ => {
                self.status = None;
                false
            }
        }
    }

    fn filter_text_state(&self, select_mode: bool) -> Option<(usize, String, usize)> {
        if select_mode {
            let Some((Dialog::Input { value, cursor, .. }, PendingAction::SelectPattern { .. })) =
                &self.dialog
            else {
                return None;
            };
            Some((self.active, value.clone(), *cursor))
        } else {
            let f = self.filter_input.as_ref()?;
            Some((f.panel.min(1), f.value.clone(), f.cursor))
        }
    }

    /// The quick filter gets `text` where its cursor is, and looks through the
    /// list once. `false`: it is not open.
    pub(super) fn paste_into_filter(&mut self, text: &str) -> bool {
        let Some((panel, value, cursor)) = self.filter_text_state(false) else {
            return false;
        };
        self.status = None;
        self.filter_complete = None;
        let before: String = value.chars().take(cursor).collect();
        let after = &value[before.len()..];
        let cursor = cursor + text.chars().count();
        self.set_filter_text(false, panel, format!("{before}{text}{after}"), cursor);
        true
    }

    fn set_filter_text(
        &mut self,
        select_mode: bool,
        panel_idx: usize,
        value: String,
        cursor: usize,
    ) {
        if select_mode {
            if let Some((
                Dialog::Input {
                    value: v,
                    cursor: c,
                    ..
                },
                PendingAction::SelectPattern { .. },
            )) = &mut self.dialog
            {
                *v = value;
                *c = cursor;
            }
        } else {
            if let Some(f) = &mut self.filter_input {
                f.value = value.clone();
                f.cursor = cursor;
            }
            let now = (self.clock)();
            self.panels[panel_idx].preview_filter_at(&value, now);
        }
    }

    fn begin_filter_completion(
        &mut self,
        panel_idx: usize,
        orig_value: String,
        orig_cursor: usize,
        select_mode: bool,
    ) {
        let panel = &self.panels[panel_idx];
        let raw_entries = panel.unfiltered_entries();
        let listing_gen = panel.listing_gen;
        let cwd = panel.cwd.clone();
        let entries: Vec<EntryRef<'_>> = raw_entries
            .iter()
            .filter(|e| e.kind != EntryKind::Parent)
            .map(|e| EntryRef {
                name: &e.name,
                is_dir: matches!(
                    e.kind,
                    EntryKind::Dir
                        | EntryKind::Symlink {
                            target_is_dir: true
                        }
                ),
            })
            .collect();

        let (target, matches) =
            filter_complete::complete(&orig_value, orig_cursor, &entries, select_mode);
        if matches.items.is_empty() {
            self.status = Some(t("맞는 후보 없음", "No matching candidates").into());
            return;
        }

        if matches.items.len() == 1 {
            let (new_val, new_cur) = filter_complete::splice(
                &orig_value,
                target.start,
                target.end,
                &matches.items[0].insert,
                false,
            );
            self.set_filter_text(select_mode, panel_idx, new_val, new_cur);
            self.status = None;
            return;
        }

        let current_slice: String = orig_value
            .chars()
            .skip(target.start)
            .take(target.end.saturating_sub(target.start))
            .collect();
        let use_common = !matches.common.is_empty()
            && matches.common.chars().count() > current_slice.chars().count()
            && matches.common != current_slice;

        let (selected, insert) = if use_common {
            (None, matches.common.as_str())
        } else {
            (Some(0), matches.items[0].insert.as_str())
        };
        let (shown_value, shown_cursor) =
            filter_complete::splice(&orig_value, target.start, target.end, insert, false);
        self.set_filter_text(select_mode, panel_idx, shown_value.clone(), shown_cursor);
        self.filter_complete = Some(FilterCompletion {
            panel: panel_idx,
            cwd,
            listing_gen,
            select_mode,
            orig_value,
            orig_cursor,
            shown_value,
            shown_cursor,
            target,
            matches,
            selected,
        });
        self.update_filter_inline_hint();
    }

    fn cycle_filter_completion(&mut self, back: bool) {
        let Some(open) = &mut self.filter_complete else {
            return;
        };
        let n = open.matches.items.len();
        if n == 0 {
            return;
        }
        let next = match (open.selected, back) {
            (None, false) => 0,
            (None, true) => n - 1,
            (Some(i), false) => (i + 1) % n,
            (Some(i), true) => (i + n - 1) % n,
        };
        open.selected = Some(next);
        let insert = open.matches.items[next].insert.clone();
        let (shown_value, shown_cursor) = filter_complete::splice(
            &open.orig_value,
            open.target.start,
            open.target.end,
            &insert,
            false,
        );
        open.shown_value = shown_value.clone();
        open.shown_cursor = shown_cursor;
        let select_mode = open.select_mode;
        let panel_idx = open.panel;
        self.set_filter_text(select_mode, panel_idx, shown_value, shown_cursor);
        self.update_filter_inline_hint();
    }

    /// Show compact inline candidates on the status line when the info column
    /// is not visible (e.g. narrow terminals under 180 columns).
    fn update_filter_inline_hint(&mut self) {
        if self.third_width_now() > 0 {
            self.status = None;
            return;
        }
        if let Some(open) = &self.filter_complete {
            let width = usize::from(self.term_width).saturating_sub(2);
            let hint = filter_complete::inline_hint(
                &open.matches.items,
                open.selected,
                open.matches.total,
                open.matches.exact_total,
                width,
            );
            self.status = (!hint.is_empty()).then_some(hint);
        }
    }

    /// Tab completion hook for `PendingAction::SelectPattern` in `handle_dialog_key`.
    pub(super) fn filter_dialog_complete_key(&mut self, key: KeyEvent) -> bool {
        self.run_filter_completion(key, true)
    }

    /// The keys the path line names beside the filter and the order of the
    /// active panel: only where they do that now.
    pub(super) fn clear_keys(&self) -> (Option<String>, Option<String>) {
        let panel = self.active_panel();
        let plain = panel.filter().is_none() && panel.sort == Default::default();
        if plain
            || self.over_the_files()
            || self.jobwin.is_open()
            || self.quit_block.is_open()
            || self.fail_box_visible()
            || self.work_box.is_some()
            || self.hangul_notice.is_some()
            || self.drop_is_checked()
            || self.follow_takes_keys()
            || self.tool_window().is_some()
            || self.shell_takes_keys()
            || self.move_waits()
        {
            return (None, None);
        }
        let leader = &self.settings.leader;
        // (Esc stops a job first)
        let works =
            self.cleanup_delete.is_some() || self.job.is_some() || !self.beside().is_empty();
        // (nor is it the filter's in the leader menu, which goes on to the
        // keys of the order)
        let filter = (!works && self.leader.is_none())
            .then(|| leader.label_for(&self.settings.keymap, Context::Panel, Action::CancelJob))
            .flatten();
        // (a leader key that the config gave to something else opens no menu)
        let opens = |c: char| {
            let key = KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE);
            (self.settings.keymap.lookup(Context::Panel, &key)).is_none()
        };
        let sort = (self.leader_hint_key(Context::Panel))
            .filter(|&c| opens(c))
            .and_then(|_| leader.cmd_text(Context::Panel, crate::leader::Cmd::SortDefault));
        (filter, sort)
    }

    /// Each edit narrows the panel at once; Enter keeps the filter, Esc
    /// removes it. Up/Down and paging still move the cursor in the list.
    pub(super) fn handle_filter_key(&mut self, key: KeyEvent) {
        if self.run_filter_completion(key, false) {
            return;
        }
        let page = self.page_height.max(1);
        let Some(input) = self.filter_input.as_mut() else {
            return;
        };
        let idx = input.panel.min(1);
        match key.code {
            KeyCode::Esc => {
                self.filter_input = None;
                self.filter_complete = None;
                self.filter_took_enter = None;
                self.panels[idx].clear_filter();
            }
            KeyCode::Enter => {
                self.filter_input = None;
                self.filter_complete = None;
                self.filter_took_enter = None;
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
            || self.plugin_acts.form.is_some()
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

        // Drop the completion list whenever its input ended, or the panel,
        // folder, or underlying listing changed under it (e.g. auto-refresh).
        if let Some(c) = &self.filter_complete {
            let input_alive = if c.select_mode {
                matches!(self.dialog, Some((_, PendingAction::SelectPattern { .. })))
                    && !self.quit_asking()
            } else {
                self.filter_input
                    .as_ref()
                    .is_some_and(|f| f.panel == c.panel)
            };
            let panel = &self.panels[c.panel.min(1)];
            let same_listing = panel.cwd == c.cwd && panel.listing_gen == c.listing_gen;
            if !input_alive || c.panel != self.active || !same_listing {
                self.filter_complete = None;
            }
        }
        if self.filter_input.is_none()
            && !matches!(self.dialog, Some((_, PendingAction::SelectPattern { .. })))
        {
            self.filter_took_enter = None;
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
        self.filter_complete = None;
        self.filter_took_enter = None;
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
