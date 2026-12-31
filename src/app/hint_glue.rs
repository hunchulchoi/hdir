//! The key list of a held modifier in the app (HDIR-244): which events feed
//! it, where it may show, and what it changes on screen. The lists and the
//! state machine are `key_hints`.

use super::*;
use crate::key_hints::{self, Mod};

/// The slots of the function-key bar, and what each of them does.
type FkeyBar = (Vec<(String, String)>, Vec<Option<Action>>);

impl App {
    /// The keymap context the key list is about, or `None` when keys are
    /// typed into something (command line, filter, a dialog, the palette, a
    /// rename form, a search box...) or another view has the keys.
    pub(super) fn hint_context(&self) -> Option<Context> {
        if self.over_the_files() || self.follow_takes_keys() || self.tool_window().is_some() {
            return None;
        }
        if let Some(v) = &self.viewer {
            return (!v.typing()).then_some(Context::Viewer);
        }
        // no list of keys over the shell: they are all its own
        if self.shell_takes_keys() {
            return None;
        }
        if self.trash_views[self.active].is_some() {
            return Some(Context::Trash);
        }
        Some(Context::Panel)
    }

    /// A line is being typed, or a window (none of the tool windows, nor the
    /// viewer) is over the files and what is beside them.
    pub(super) fn over_the_files(&self) -> bool {
        // the order `handle_key_inner` gives the keys in
        self.cmdline.is_some()
            || self.filter_input.is_some()
            || self.dialog.is_some()
            || self.palette.is_some()
            || self.job_list.is_some()
            || self.alias_view.is_some()
            || self.server_ui.form.is_some()
            || self.cron_form.is_some()
            || self.env_form.is_some()
            || self.git_write.form.is_some()
            || self.plugin_acts.form.is_some()
            || self.props.open.is_some()
            || self.tree.is_some()
            || self.screen.is_some()
            || self.search.is_some()
            || self.jump.is_some()
            || self.dir_jump.is_some()
            || self.compare.is_some()
            || self.env_compare.is_some()
            || self.dircmp.is_some()
            || self.cleanup.is_some()
            || self.rename.is_some()
            || self.menu.is_some()
            || self.splash.is_some()
    }

    /// Is the directory tree's drive/volume picker open over the tree?
    pub(super) fn tree_menu_open(&self) -> bool {
        matches!(
            self.menu.as_ref().map(|m| &m.kind),
            Some(MenuKind::TreeDrives { .. })
        )
    }

    /// The keymap context the next key is looked up in, in the order
    /// `handle_key_inner` gives the keys; `None` where the keys are not
    /// looked up in a table (the palette and the other boxes, the panes).
    pub(super) fn dispatch_context(&self) -> Option<Context> {
        if self.cmdline.is_some() || self.filter_input.is_some() {
            return None;
        }
        if self.dialog.is_some() {
            return Some(Context::Dialog);
        }
        if self.palette.is_some()
            || self.job_list.is_some()
            || self.alias_view.is_some()
            || self.server_ui.form.is_some()
            || self.cron_form.is_some()
            || self.env_form.is_some()
            || self.git_write.form.is_some()
            || self.plugin_acts.form.is_some()
            || self.props.open.is_some()
        {
            return None;
        }
        if self.tree_menu_open() {
            return Some(Context::Menu);
        }
        if self.tree.is_some() {
            return Some(Context::Tree);
        }
        if self.screen.is_some() || self.viewer.is_some() {
            return Some(Context::Viewer);
        }
        if self.search.is_some() {
            return Some(Context::Search);
        }
        if self.jump.is_some() || self.dir_jump.is_some() || self.rename.is_some() {
            return None;
        }
        if self.compare.is_some() || self.env_compare.is_some() {
            return Some(Context::Compare);
        }
        if self.dircmp.is_some() {
            return Some(Context::DirCompare);
        }
        if self.cleanup.is_some() {
            return Some(Context::Panel);
        }
        if self.menu.is_some() {
            return Some(Context::Menu);
        }
        if self.follow_takes_keys() {
            return Some(Context::Follow);
        }
        // a tool window has its own keys: no table of the panels'
        if self.tool_window().is_some() || self.shell_takes_keys() {
            return None;
        }
        if self.trash_views[self.active].is_some() {
            return Some(Context::Trash);
        }
        Some(Context::Panel)
    }

    /// Is `key` a chord bound in the context it
    /// goes to? Then it is not turned into Enter, Tab or Esc.
    pub(super) fn bound_here(&self, key: &KeyEvent) -> bool {
        // a log inside a tool window reads the follow view's table
        let context = if self.tool_log().is_some() && self.tool_has_the_keys() {
            Some(Context::Follow)
        } else {
            self.dispatch_context()
        };
        context.is_some_and(|c| self.settings.keymap.lookup(c, key).is_some())
    }

    /// Milliseconds on the monotonic clock since the app started.
    pub(super) fn mono_ms(&self) -> u64 {
        u64::try_from(
            (self.mono)()
                .saturating_duration_since(self.mono_epoch)
                .as_millis(),
        )
        .unwrap_or(u64::MAX)
    }

    /// A key was let go: for a red question that is a key just used, so the
    /// Enter right after it is not yet a decision.
    pub(super) fn note_release(&mut self) {
        let now = self.mono_ms();
        if let Some((dlg, _)) = self.dialog.as_mut() {
            dlg.note_key(now);
        }
    }

    /// Keys go into a text field, so a character is text (AltGr).
    pub(super) fn typing_text(&self) -> bool {
        self.cmdline.is_some()
            || self.theme_paste_is_open()
            || self.filter_input.is_some()
            || self.env_compare.as_ref().is_some_and(|v| v.typing())
            || self.palette.is_some()
            || self.rename.is_some()
            || self.search.is_some()
            || self.jump.is_some()
            || self.dir_jump.is_some()
            || self.screen.is_some()
            || self.viewer.as_ref().is_some_and(Viewer::typing)
            || self.alias_view.as_ref().is_some_and(|v| v.form.is_some())
            || self.server_ui.form.is_some()
            || self.cron_form.is_some()
            || self.env_form.is_some()
            || self.git_write.form.is_some()
            || self.plugin_acts.form.is_some()
            || self.git_typing()
            || self.env.as_ref().is_some_and(EnvPane::typing)
            || self.faillog.as_ref().is_some_and(|p| p.typing())
            || self.journal_win.as_ref().is_some_and(|p| p.typing())
            || self.setting_win.as_ref().is_some_and(|p| p.typing())
            || self.plugin.as_ref().is_some_and(|p| p.typing())
            || (self.packages_takes_keys()
                && self
                    .packages
                    .as_ref()
                    .is_some_and(PackagesPane::search_line))
            || matches!(self.dialog, Some((Dialog::Input { .. }, _)))
            || self.shell_reads_text()
    }

    /// The terminal lost focus or was handed to a program: no modifier is
    /// known to be down any more.
    pub fn release_modifiers(&mut self) {
        self.hints.release_all();
    }

    /// A key for the list before anything else sees it. `held_mods` are the
    /// modifiers the terminal reported, before any rewrite of the key. `true` = used up
    /// (a modifier alone, a lock key, Esc closing the list).
    pub(super) fn hint_key(&mut self, key: &KeyEvent, held_mods: KeyModifiers) -> bool {
        if let KeyCode::Modifier(_) = key.code {
            if let KeyCode::Modifier(code) = key.code {
                match key.kind {
                    KeyEventKind::Release => self.hints.bar_up(code),
                    _ => self.hints.bar_down(code),
                }
            }
            if let Some(m) = Mod::of_code(key.code) {
                match key.kind {
                    KeyEventKind::Release => self.hints.up(m),
                    _ => self.hints.down(m, (self.mono)()),
                };
            }
            return true;
        }
        if key_hints::is_state_key(key.code) {
            return true;
        }
        if key.kind == KeyEventKind::Release {
            return false;
        }
        if self.hints.is_sticky() && key.code == KeyCode::Esc && key.modifiers.is_empty() {
            self.hints.close();
            // a dialog or the like opened meanwhile has the Esc
            return self.hint_context().is_some();
        }
        self.hints.key_mods(held_mods);
        self.hints.other_key();
        false
    }

    /// An Alt/Ctrl key that nothing is bound to in `ctx`: show the list.
    pub(super) fn hint_unbound(&mut self, key: &KeyEvent, _ctx: Context) {
        if key.kind == KeyEventKind::Release {
            return;
        }
        if let Some(m) = Mod::of_mods(key.modifiers) {
            self.hints.show_sticky(m);
        }
    }

    /// The clock moved: a held modifier may be due.
    pub(super) fn tick_hints(&mut self) -> bool {
        self.hint_context().is_some() && self.hints.tick((self.mono)())
    }

    /// The function-key bar for the held modifiers (Alt, Ctrl, Shift or a
    /// combination) and what its slots do, or `None` for the plain bar.
    pub(super) fn hint_fkeys(&self) -> Option<FkeyBar> {
        let mods = self.hints.bar_mods();
        if mods.is_empty() {
            return None;
        }
        match self.hint_context()? {
            ctx @ (Context::Panel | Context::Trash) => {
                let actions = key_hints::fkey_actions(&self.settings.keymap, ctx, mods);
                Some((key_hints::fkey_slots(&actions), actions))
            }
            _ => None,
        }
    }

    /// The list, drawn over the bottom of the screen.
    pub(super) fn draw_hints(&self, frame: &mut Frame) {
        let (Some(m), Some(ctx)) = (self.hints.visible(), self.hint_context()) else {
            return;
        };
        let actions = key_hints::modifier_actions(&self.settings.keymap, ctx, m);
        let off: Vec<bool> = actions
            .iter()
            .map(|(_, a)| self.why_not(ctx, *a).is_some())
            .collect();
        key_hints::render(
            frame,
            m,
            &key_hints::labelled(&actions),
            &off,
            self.hints.is_sticky(),
            self.leader_hint_key(ctx),
            &self.theme,
        );
    }
}
