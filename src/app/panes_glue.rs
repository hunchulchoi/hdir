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
        } else if self.monitor_beside() {
            Some(OtherView::Monitor)
        } else if self.shell_shown() && (self.shell_full() || !self.no_side()) {
            Some(OtherView::Shell)
        } else {
            self.quick_live().then_some(OtherView::QuickView)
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

    /// `\ v p`: the other number of panels than is on screen.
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
            && !self.monitor_beside()
            && !self.shell_shown()
    }

    /// Ctrl+Q: show / hide the preview in the other panel's place.
    /// Ctrl+L: the active panel shows the next column set of `[columns]`
    /// (default, then each of `sets`, then the default again).
    pub(super) fn cycle_columns(&mut self) {
        if self.mode == Mode::Dev {
            self.status = Some(
                crate::i18n::t(
                    "열 구성은 Classic 화면에서만 바뀜",
                    "Column sets only apply to the Classic screen",
                )
                .into(),
            );
            return;
        }
        let sets = &self.settings.columns;
        if sets.len() < 2 {
            self.status = Some(
                crate::i18n::t(
                    "다른 열 구성이 없음 (설정 [columns] sets 참고)",
                    "No other column set (see [columns] sets in the config)",
                )
                .into(),
            );
            return;
        }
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
    /// Dev mode or while a log follow, the shell or the monitor takes a
    /// panel's half.
    fn third_wanted_width(&self) -> u16 {
        let beside = self.monitor_beside() || (self.shell_shown() && !self.no_side());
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
            || self.dircmp.is_some()
            || self.cleanup.is_some()
            || self.rename.is_some()
            || self.tool_full()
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

    /// The `(key, label)` rows of the info column.
    pub(super) fn third_commands(&self) -> Vec<(String, String)> {
        crate::third::context_commands(
            &self.settings.keymap,
            &self.settings.leader,
            &self.third_situation(),
            &|a| {
                let (here, other) = (self.active_panel(), self.other_panel());
                third_refused(
                    a,
                    (here.location.is_archive(), other.location.is_archive()),
                    (here.is_list(), other.is_list()),
                )
            },
        )
    }

    pub(super) fn toggle_third_column(&mut self) {
        if self.mode != Mode::Classic {
            self.status = Some(
                crate::i18n::t(
                    "정보 열은 클래식 화면에만 있음",
                    "The info column is only in the Classic screen",
                )
                .into(),
            );
            return;
        }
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
        if self.mode == Mode::Dev {
            self.status = Some(
                crate::i18n::t(
                    "개발 모드는 이미 미리보기를 보여 줌",
                    "Dev mode already shows a preview",
                )
                .into(),
            );
            return;
        }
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
