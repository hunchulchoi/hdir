//! The command palette.

use super::*;

impl App {
    /// Ctrl+E: the command palette over the panels.
    pub(super) fn open_command_palette(&mut self) {
        self.status = None;
        self.palette_at = Some(self.panels_at());
        let mut palette = crate::palette::Palette::open_for(
            &self.settings.keymap,
            self.job.is_some(),
            crate::perms::panel_caps(&self.active_panel().location).chmod,
            &self.palette_recent,
        );
        palette.add_plugins(&self.plugin_acts.titles);
        self.palette = Some(palette);
    }

    pub(super) fn handle_palette_key(&mut self, key: KeyEvent) {
        use crate::palette::Event as E;
        let Some(palette) = self.palette.as_mut() else {
            return;
        };
        match palette.key(key) {
            E::None => {}
            E::Close => self.palette = None,
            E::Run(action) => self.run_from_palette(action),
            E::Plugin(dir) => {
                self.plugin_acts.show = Some(dir);
                self.run_from_palette(Action::Plugins);
                // (not opened: not to be found by the key later)
                self.plugin_acts.show = None;
            }
        }
    }

    /// Close the palette, then do what the action's own key does (the same
    /// `panel_action`, so the same guards). The key that chose it is spent:
    /// when the action leaves a window that takes keys (a question, a menu),
    /// an Enter within [`App::palette_settle`] is dropped, so a held Enter
    /// cannot answer it.
    pub(super) fn run_from_palette(&mut self, action: Action) {
        self.palette = None;
        // a window that came up under the palette (a finished load) could
        // not have been reached by the action's own key either
        if self.takes_keys() {
            self.status = Some(
                crate::i18n::t(
                    "다른 창이 열려 있어 명령을 실행하지 않음",
                    "Another window is open: the command was not run",
                )
                .into(),
            );
            return;
        }
        // it runs where it was opened, not on panels that moved meanwhile
        if self
            .palette_at
            .take()
            .is_some_and(|at| at != self.panels_at())
        {
            self.status = Some(panels_changed_msg().into());
            return;
        }
        // (one that only says why it cannot run is not one that was used)
        if self.why_not(Context::Panel, action).is_none() {
            crate::palette::remember(&mut self.palette_recent, action);
        }
        self.panel_action(action);
        let now = Instant::now();
        self.palette_guard_until = Some(now + self.palette_settle);
        self.palette_ran_at = Some(now);
    }

    /// Whether a window other than the panels is on the screen and would
    /// act on keys.
    pub(super) fn takes_keys(&self) -> bool {
        self.dialog.is_some()
            || self.cmdline.is_some()
            || self.filter_input.is_some()
            || self.screen.is_some()
            || self.viewer.is_some()
            || self.follow_takes_keys()
            || self.tool_window().is_some()
            || self.cron_form.is_some()
            || self.env_form.is_some()
            || self.git_write.form.is_some()
            || self.menu.is_some()
            || self.tree.is_some()
            || self.search.is_some()
            || self.jump.is_some()
            || self.job_list.is_some()
            || self.alias_view.is_some()
            || self.server_ui.form.is_some()
            || self.props.open.is_some()
            || self.compare.is_some()
            || self.env_compare.is_some()
            || self.dircmp.is_some()
            || self.cleanup.is_some()
            || self.rename.is_some()
            || self.trash_views[self.active].is_some()
    }

    /// Drop an Enter that comes too soon after the palette ran a command
    /// (Enter ran it; a held Enter repeats, a quick second one is a slip),
    /// whatever has opened by then or opens later. Each dropped Enter pushes
    /// the end out, so a held one stays dropped. Any other key is delivered
    /// and ends the window: Enter was let go.
    pub(super) fn palette_guard_drops(&mut self, key: &KeyEvent) -> bool {
        // Events carry no time, so keys read together with others (`burst`: a
        // paste, or keys that queued up behind a slow draw) cannot be told
        // apart from typing by the clock. They count as pasted for the settle
        // time: the safe side, the person presses the key again.
        let pasted = |at: Instant| {
            let since = at.elapsed();
            since < self.palette_paste_gap || (self.burst && since < self.palette_settle)
        };
        let answers = match self.dialog {
            // "delete⏎y" pasted: no key within a few ms of the Enter that ran
            // the command was typed by a person, so none answers its question
            // (that of an update is a choice where it lists what is new)
            Some(
                (Dialog::Confirm { .. }, _) | (Dialog::Choice { .. }, PendingAction::Update(_)),
            ) if key.code != KeyCode::Esc => self.palette_ran_at,
            // `\yx⏎` pasted: `x` went into the target that was filled in
            Some((Dialog::Input { .. }, _)) if key.code == KeyCode::Enter => self.filled_input_at,
            _ => None,
        };
        if answers.is_some_and(pasted) {
            return true;
        }
        let Some(until) = self.palette_guard_until else {
            return false;
        };
        let now = Instant::now();
        if now >= until {
            self.palette_guard_until = None;
            return false;
        }
        if key.code == KeyCode::Enter {
            self.palette_guard_until = Some(now + self.palette_settle);
            return true;
        }
        self.palette_guard_until = None;
        false
    }
}
