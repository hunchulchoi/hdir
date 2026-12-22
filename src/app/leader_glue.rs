//! The leader menu in the app (HDIR-247): where `\` may open it, how keys
//! drive it, what its commands run. The menu tree and the state machine are
//! `leader`; the popup look is `key_hints::render_box`.

use super::*;
use crate::leader::{Cmd, Nav, NavKey, Step};

impl App {
    /// The key that opens the menu, for the hint of the key list.
    pub(super) fn leader_hint_key(&self, ctx: Context) -> Option<char> {
        self.settings
            .leader
            .menu_for(ctx)
            .and(self.settings.leader.keys.first().copied())
    }

    /// `\` (or the user's leader key) where the context has no binding for
    /// it: open that context's menu. `false` = not a leader key here.
    pub(super) fn open_leader(&mut self, key: &KeyEvent, ctx: Context) -> bool {
        let KeyCode::Char(c) = key.code else {
            return false;
        };
        if key.kind == KeyEventKind::Release
            || !key.modifiers.is_empty()
            || !self.settings.leader.is_leader(c)
            || self.settings.leader.menu_for(ctx).is_none()
        {
            return false;
        }
        self.status = None;
        self.leader = Some((ctx, Nav::default()));
        true
    }

    /// A key while the menu is open. `false` = the menu is gone (something
    /// else took the keys meanwhile) and the key goes on as a normal one.
    pub(super) fn leader_key(&mut self, key: KeyEvent) -> bool {
        let Some((ctx, mut nav)) = self.leader.take() else {
            return false;
        };
        if self.hint_context() != Some(ctx) {
            return false;
        }
        let Some(root) = self.settings.leader.menu_for(ctx) else {
            return false;
        };
        let nk = match key.code {
            KeyCode::Esc if key.modifiers.is_empty() => NavKey::Esc,
            KeyCode::Backspace if key.modifiers.is_empty() => NavKey::Backspace,
            KeyCode::Char(c)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                // some terminals report Shift+d as `d` and the modifier: the
                // capital entry, where there is one
                let capital = c.to_ascii_uppercase();
                let shifted = key.modifiers.contains(KeyModifiers::SHIFT)
                    && nav.group(root).get(capital).is_some();
                NavKey::Char(if shifted { capital } else { c })
            }
            _ => NavKey::Other,
        };
        match nav.press(root, &self.settings.leader.keys, nk) {
            Step::Stay => self.leader = Some((ctx, nav)),
            Step::Run(cmd) => {
                self.run_leader(ctx, cmd);
                if self.dialog.is_some() {
                    // the question opened just now: keys pasted or typed
                    // ahead behind the menu keys must not answer it (the
                    // palette's guard), and the repeat of a held menu key is
                    // not typed into it, where the terminal reports repeats
                    self.palette_ran_at = Some(Instant::now());
                    self.held_no = Some(key.code);
                }
            }
            Step::Close => {}
            Step::Unknown => {
                self.status = Some(crate::i18n::t("없는 키", "No such key").into());
            }
        }
        true
    }

    /// Close the menu when the keys are no longer the context's own (a
    /// dialog came up, the trash view or the viewer closed...). `true` when
    /// it closed, so the screen is redrawn.
    pub(super) fn sync_leader(&mut self) -> bool {
        match &self.leader {
            Some((ctx, _)) if self.hint_context() != Some(*ctx) => {
                self.leader = None;
                true
            }
            _ => false,
        }
    }

    /// Run what a menu entry names, in the context the menu was opened in.
    pub(super) fn run_leader(&mut self, ctx: Context, cmd: Cmd) {
        self.status = None;
        match (ctx, cmd) {
            (Context::Panel, Cmd::Action(a)) => self.panel_action(a),
            (Context::Trash, Cmd::Action(a)) => self.trash_action(a, false),
            (Context::Viewer, Cmd::Action(a)) => self.viewer_action(a),
            (Context::Panel, Cmd::Sort(key)) => self.sort_by(key),
            (Context::Panel, Cmd::SortReverse) => {
                let now = self.active_panel().sort;
                self.apply_sort(crate::panel::Sort {
                    key: now.key,
                    reverse: !now.reverse,
                });
            }
            // a configured command this screen has no use for
            _ => {
                self.status =
                    Some(crate::i18n::t("이 화면에서 못 씀", "Not available here").into());
            }
        }
    }

    /// Order the active panel by `key`; the same key again reverses.
    pub(super) fn sort_by(&mut self, key: crate::panel::SortKey) {
        let now = self.active_panel().sort;
        let reverse = key == now.key && !now.reverse;
        self.apply_sort(crate::panel::Sort { key, reverse });
    }

    fn apply_sort(&mut self, sort: crate::panel::Sort) {
        let a = self.active;
        self.panels[a].set_sort(sort);
        // its later listings are sorted on the loader
        self.loader.set_sort(a, sort);
    }

    /// The popup, drawn over the bottom of the screen.
    pub(super) fn draw_leader(&self, frame: &mut Frame) {
        let Some((ctx, nav)) = &self.leader else {
            return;
        };
        // a dialog or the like that came up meanwhile covers the menu
        if self.hint_context() != Some(*ctx) {
            return;
        }
        let (Some(root), Some(&lead)) = (
            self.settings.leader.menu_for(*ctx),
            self.settings.leader.keys.first(),
        ) else {
            return;
        };
        crate::leader::render(frame, nav, root, lead, &self.theme);
    }

    /// The status row when nothing else is said: the folder counts and the
    /// way into the menu. `None` where the menu is off or not offered.
    pub(super) fn leader_status_hint(&self) -> Option<String> {
        let lead = self.settings.leader.keys.first()?;
        if self.trash_views[self.active].is_some() || self.cmdline.is_some() {
            return None;
        }
        let counts = match self.mode {
            Mode::Classic => ui::classic_status(self.active_panel()),
            Mode::Dev => ui::default_status(self.active_panel()),
        };
        Some(format!(
            "{counts} · {lead} {}",
            crate::i18n::t("메뉴", "menu")
        ))
    }

    /// The leader keys section of the help page.
    pub(super) fn add_leader_help(&self, lines: &mut Vec<String>, ctx: Context) {
        let section = crate::leader::help_lines_for(&self.settings.leader, ctx);
        if !section.is_empty() {
            lines.push(String::new());
            lines.extend(section);
        }
    }
}
