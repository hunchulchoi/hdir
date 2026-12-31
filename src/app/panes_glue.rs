//! What stands beside the active panel: the other one, a third column, the quick view.

use super::*;

/// An action the panels' state refuses (an archive, a found-files list):
/// the info column does not offer it. The same two predicates the key
/// handler answers with, so they cannot drift.
pub(super) fn third_refused(action: Action, arch: (bool, bool), list: (bool, bool)) -> bool {
    archive_block(action, arch.0, arch.1).is_some()
        || crate::feed::list_block(action, list.0, list.1).is_some()
}

impl App {
    /// Only the active panel is on screen (narrow window, or the menu).
    pub(super) fn one_panel(&self) -> bool {
        is_single(
            self.term_width,
            self.settings.ui.single_panel_width,
            self.panel_count,
        )
    }

    /// No room for a pane beside the panel: it takes the whole screen.
    pub(super) fn no_side(&self) -> bool {
        self.one_panel() || self.term_width < ui::QUICK_VIEW_MIN_WIDTH
    }

    /// The view that stands in the other panel's place, if one is open.
    fn other_view(&self) -> Option<OtherView> {
        if self.follow.is_some() {
            Some(OtherView::Follow)
        } else if self.tool_beside().is_some() {
            Some(OtherView::Tool)
        } else if self.shell_shown() && (self.shell_full() || !self.no_side()) {
            Some(OtherView::Shell)
        } else {
            self.quick_live().then_some(OtherView::QuickView)
        }
    }

    /// Why nothing can be done with the files of both panels (HDIR-559):
    /// something else stands on the other side, and the folder behind it is
    /// not where the user sees files go. `None` with one panel on the screen:
    /// nothing stands beside it, and the question names the folder.
    pub(super) fn why_no_other_files(&self) -> Option<String> {
        if self.one_panel() {
            return None;
        }
        let t = crate::i18n::t;
        let there = if self.trash_views[1 - self.active.min(1)].is_some() {
            t("휴지통", "the trash").to_string()
        } else {
            match self.other_view()? {
                OtherView::Follow => t("로그", "the log").into(),
                OtherView::Tool => self.tool_name(self.tool_beside()?),
                OtherView::QuickView => t("빠른 보기", "the quick view").into(),
                // (it need not end for this)
                OtherView::Shell => {
                    // (once goes to the shell, twice hides it)
                    let lead = self.settings.leader.keys.first().copied().unwrap_or('\\');
                    return Some(crate::tr!(
                        "반대편이 파일 패널이 아님: 셸 숨기고 하세요 ({lead} ; 두 번)",
                        "No file panel on the other side: hide the shell first ({lead} ; twice)"
                    ));
                }
            }
        };
        Some(crate::tr!(
            "반대편이 파일 패널이 아님: {there} 닫고 하세요",
            "No file panel on the other side: close {there} first"
        ))
    }

    /// Does `action` use the files, or the folder, of the other panel too?
    pub(super) fn takes_both(&self, action: Action) -> bool {
        match action {
            Action::Copy | Action::Move | Action::CompareDirs | Action::CompareChecksum => true,
            // two files of this panel are compared without the other
            Action::CompareFiles => self.active_panel().selected.len() != 2,
            _ => false,
        }
    }

    /// The other panel is not on screen: one panel is shown, or a view (a
    /// trash list too) stands in its place. Decided as the drawing decides.
    pub(super) fn other_panel_hidden(&self) -> bool {
        // the folder behind a trash list is out of sight as well
        if self.trash_views[1 - self.active.min(1)].is_some() {
            return true;
        }
        let shown = compute(&Input {
            term_width: self.term_width,
            threshold: self.settings.ui.single_panel_width,
            user: self.panel_count,
            screen: self.mode,
            body: ratatui::layout::Rect::new(0, 0, self.term_width, 1),
            active: self.active,
            view: self.other_view(),
            // the line has been sent: it is closed
            input_open: false,
        });
        shown.panels[1 - self.active.min(1)].is_none()
    }

    /// `\ z p`: the other number of panels than is on screen.
    pub(super) fn toggle_panel_count(&mut self) {
        self.panel_count = self
            .panel_count
            .toggled(self.term_width, self.settings.ui.single_panel_width);
        self.status = Some(if self.one_panel() {
            crate::i18n::t("패널 한 개", "One panel").into()
        } else {
            crate::i18n::t("패널 두 개", "Two panels").into()
        });
    }

    /// Quick View is on and the window is wide enough to show it.
    pub(super) fn quick_live(&self) -> bool {
        self.quick_view
            && self.mode == Mode::Classic
            && self.term_width >= ui::QUICK_VIEW_MIN_WIDTH
            && self.follow.is_none()
            && self.tool_beside().is_none()
            && !self.shell_shown()
    }

    /// Ctrl+Q: show / hide the preview in the other panel's place.
    /// Ctrl+L: the active panel shows the next column set of `[columns]`
    /// (default, then each of `sets`, then the default again).
    pub(super) fn cycle_columns(&mut self) {
        let sets = &self.settings.columns;
        let (total, next) = (sets.len(), sets.next(self.active_panel().col_set));
        self.active_panel_mut().col_set = next;
        self.status = Some(crate::tr!(
            "열 구성 {}/{total}",
            "Column set {}/{total}",
            next + 1
        ));
    }

    /// `[ui]` settings, or what the toggle made of them this run.
    fn third_setting(&self) -> (config::ThirdColumn, u16) {
        let ui = &self.settings.ui;
        match self.third_override {
            Some(true) => (config::ThirdColumn::On, ui.third_column_min_width),
            Some(false) => (config::ThirdColumn::Off, ui.third_column_min_width),
            None => (ui.third_column, ui.third_column_min_width),
        }
    }

    /// Width the info column would have, whatever covers the screen: none in
    /// Dev mode or while a log follow, the shell or a tool window takes
    /// a panel's half.
    pub(super) fn third_wanted_width(&self) -> u16 {
        let beside = self.tool_beside().is_some() || (self.shell_shown() && !self.no_side());
        if self.mode != Mode::Classic || self.follow.is_some() || beside {
            return 0;
        }
        let (setting, min) = self.third_setting();
        ui::third_width(self.term_width, setting, min)
    }

    /// A full-screen view covers the panels (the column is part of them).
    fn third_covered(&self) -> bool {
        self.tree.is_some()
            || self.screen.as_ref().is_some_and(|s| !s.is_modal())
            || self.viewer.is_some()
            || self.search.is_some()
            || self.jump.is_some()
            || self.compare.is_some()
            || self.env_compare.is_some()
            || self.dircmp.is_some()
            || self.cleanup.is_some()
            || self.rename.is_some()
            || self.tool_full()
            || self.preview_full_shown()
    }

    /// Width of the info column on screen now (0: not shown).
    pub(super) fn third_width_now(&self) -> u16 {
        if self.third_covered() {
            0
        } else {
            self.third_wanted_width()
        }
    }

    /// The column's preview is worth computing. The viewer keeps the answer
    /// so that closing it on the same file needs no second read.
    pub(super) fn third_preview_wanted(&self) -> bool {
        self.third_wanted_width() > 0
            && (self.viewer.is_some() || !self.third_covered())
            && !self.third_remote()
    }

    /// The active panel is an ssh one: reading a file there costs a round
    /// trip per cursor stop, which only Quick View (asked for) does.
    pub(super) fn third_remote(&self) -> bool {
        self.active_panel().location.session().is_some()
    }

    /// What the commands of the info column depend on.
    pub(super) fn third_situation(&self) -> crate::third::Situation {
        use crate::third::{Place, Situation};
        let in_trash = self.trash_views[self.active].is_some();
        let p = self.active_panel();
        let place = if p.location.is_archive() {
            Place::InArchive
        } else if p.location.session().is_none()
            && p.current().is_some_and(|e| {
                e.kind == EntryKind::File && crate::archive::kind_of(&e.name).is_some()
            })
        {
            Place::OnArchive
        } else {
            Place::Plain
        };
        Situation {
            ctx: if in_trash {
                Context::Trash
            } else {
                Context::Panel
            },
            selected: if in_trash { 0 } else { p.selected.len() },
            place,
            on_parent: !in_trash && p.current().is_some_and(|e| e.kind == EntryKind::Parent),
            other_local: matches!(self.other_panel().location, Location::Local),
        }
    }

    /// Available inner row height of the commands box in the info column.
    fn third_cmd_inner_height(&self) -> Option<usize> {
        if self.term_height == 0 {
            return None;
        }
        let col_h = usize::from(self.term_height).saturating_sub(4);
        let commands_only = self.quick_view || self.third_remote();
        let cmd_box_h = if commands_only {
            col_h
        } else {
            col_h.saturating_sub(col_h / 3)
        };
        Some(cmd_box_h.saturating_sub(2))
    }

    /// The `(key, label)` rows of the info column.
    pub(super) fn third_commands(&self) -> Vec<(String, String)> {
        if self.filter_input.is_some() {
            return crate::third::filter_help_rows(
                false,
                self.filter_completion_view(false),
                self.third_cmd_inner_height(),
            );
        }
        if matches!(self.dialog, Some((_, PendingAction::SelectPattern { .. }))) {
            return crate::third::filter_help_rows(
                true,
                self.filter_completion_view(true),
                self.third_cmd_inner_height(),
            );
        }
        crate::third::context_commands(
            &self.settings.keymap,
            &self.settings.leader,
            &self.third_situation(),
            &|a| {
                let (here, other) = (self.active_panel(), self.other_panel());
                // (in the trash `Copy` is restoring)
                let covered = self.trash_views[self.active].is_none()
                    && self.takes_both(a)
                    && self.why_no_other_files().is_some();
                third_refused(
                    a,
                    (here.location.is_archive(), other.location.is_archive()),
                    (here.is_list(), other.is_list()),
                ) || covered
            },
        )
    }

    pub(super) fn toggle_third_column(&mut self) {
        let (setting, min) = self.third_setting();
        let on = ui::third_width(self.term_width, setting, min) > 0;
        self.third_override = Some(!on);
        // what the screen does now, not what was asked for
        self.status = Some(if on {
            crate::i18n::t("정보 열 꺼짐", "Info column off").into()
        } else if self.third_width_now() > 0 {
            crate::i18n::t("정보 열 켜짐", "Info column on").into()
        } else {
            crate::i18n::t(
                "정보 열 켬 (지금은 창 너비나 화면 때문에 숨겨짐)",
                "Info column on (hidden for now: window width or screen)",
            )
            .into()
        });
        self.preview_refresh();
    }

    pub(super) fn toggle_quick_view(&mut self) {
        self.quick_view = !self.quick_view;
        self.status = Some(if !self.quick_view {
            crate::i18n::t("빠른 보기 꺼짐", "Quick view off").into()
        } else if self.term_width < ui::QUICK_VIEW_MIN_WIDTH {
            crate::i18n::t(
                "빠른 보기 켜짐 (창이 좁아 넓힐 때까지 보이지 않음)",
                "Quick view on (hidden until the window is wider)",
            )
            .into()
        } else {
            crate::i18n::t("빠른 보기 켜짐", "Quick view on").into()
        });
        self.preview_refresh();
    }
}
