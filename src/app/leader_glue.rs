//! The leader menu in the app (HDIR-247): where `\` may open it, how keys
//! drive it, what its commands run. The menu tree and the state machine are
//! `leader`; the popup look is `leader::render`.

use super::*;
use crate::help_table::{Row, Section};
use crate::leader::{Cmd, Group, Item, Label, Nav, NavKey, Node, Step};
use crate::plugin_view::PluginPane;
use std::sync::LazyLock;

/// The menu of a log inside a tool window, for terminals that pass few
/// chords. Not one of `[keys.leader*]`: it has the one entry.
static LOG_MENU: LazyLock<Group> = LazyLock::new(|| Group {
    title: Label::Text("로그", "Log"),
    items: vec![Item {
        key: 'f',
        label: Label::Text("로그 필터", "Log filter"),
        node: Node::Cmd(Cmd::Action(Action::FollowFilter)),
        fkey: false,
    }],
});

/// The repeats of a held key come closer together than this.
pub(super) const HELD_GAP: Duration = Duration::from_millis(200);

impl App {
    /// The menu `\` opens in `ctx`. The follow view has one only as a log
    /// inside a tool window.
    pub(super) fn leader_group(&self, ctx: Context) -> Option<&Group> {
        if ctx == Context::Follow {
            return self.tool_log().map(|_| &*LOG_MENU);
        }
        self.settings.leader.menu_for(ctx)
    }

    /// The key that opens the menu, for the hint of the key list.
    pub(super) fn leader_hint_key(&self, ctx: Context) -> Option<char> {
        self.settings
            .leader
            .menu_for(ctx)
            .and(self.settings.leader.keys.first().copied())
    }

    /// The screen whose leader menu the next `\` would be about, in the
    /// order `handle_key_inner` gives the keys; `None` where text is typed or
    /// the screen has no menu.
    pub(super) fn leader_view(&self) -> Option<Context> {
        if self.cmdline.is_some()
            || self.filter_input.is_some()
            || self.dialog.is_some()
            || self.palette.is_some()
            || self.job_list.is_some()
            || self.jobwin.is_open()
            || self.splash.is_some()
            || self.server_ui.form.is_some()
            || self.cron_form.is_some()
            || self.env_form.is_some()
            || self.git_write.form.is_some()
            || self.plugin_acts.form.is_some()
        {
            return None;
        }
        if let Some(v) = &self.alias_view {
            return v.form.is_none().then_some(Context::Aliases);
        }
        if self.props.open.is_some() || self.tree.is_some() || self.screen.is_some() {
            return None;
        }
        if self.viewer.is_some() {
            return self.hint_context();
        }
        if self.search.is_some() {
            return Some(Context::Search);
        }
        if self.jump.is_some()
            || self.dir_jump.is_some()
            || self.compare.is_some()
            || self.env_compare.is_some()
            || self.dircmp.is_some()
        {
            return None;
        }
        if self.cleanup.is_some() {
            return Some(Context::Cleanup);
        }
        if self.rename.is_some() {
            return None;
        }
        if let Some(open) = &self.menu {
            return match &open.kind {
                MenuKind::Favorites => Some(Context::Favorites),
                MenuKind::Location { query, .. } if query.is_empty() => Some(Context::Locations),
                _ => None,
            };
        }
        if self.follow_takes_keys()
            || self.du_takes_keys()
            || self.monitor_takes_keys()
            || self.faillog_takes_keys()
            || self.journal_takes_keys()
            || self.setting_win_takes_keys()
        {
            return None;
        }
        if let Some(log) = self.tool_log() {
            return (!log.typing()).then_some(Context::Follow);
        }
        if self.tool_details() {
            return None;
        }
        if self.docker_takes_keys() {
            let typing = self.docker.as_ref().is_some_and(DockerPane::typing);
            return (!typing).then_some(Context::Docker);
        }
        if self.services_takes_keys() {
            let typing = self.services.as_ref().is_some_and(ServicesPane::typing);
            return (!typing).then_some(Context::Services);
        }
        if self.packages_takes_keys() {
            let typing = self.packages.as_ref().is_some_and(PackagesPane::typing);
            return (!typing).then_some(Context::Packages);
        }
        if self.cron_takes_keys() {
            return Some(Context::Cron);
        }
        if self.env_takes_keys() {
            let typing = self.env.as_ref().is_some_and(EnvPane::typing);
            return (!typing).then_some(Context::Env);
        }
        if self.companion_takes_keys() {
            return Some(Context::Companion);
        }
        if self.wiki_takes_keys() {
            let typing = self
                .wiki_win
                .as_ref()
                .is_some_and(crate::wiki_view::WikiPane::typing);
            return (!typing).then_some(Context::Wiki);
        }
        if self.plugin_takes_keys() {
            let busy = |p: &PluginPane| p.typing() || p.choosing();
            return (!self.plugin.as_ref().is_some_and(busy)).then_some(Context::Plugin);
        }
        if self.git_takes_keys() {
            return (!self.git_typing()).then_some(Context::Git);
        }
        if self.shell_takes_keys() {
            return Some(Context::Shell);
        }
        self.hint_context()
    }

    /// A question that a menu entry or a pane's plain key has just opened:
    /// keys pasted or typed ahead behind that key must not answer it (the
    /// palette's guard), and the repeat of the held key is not typed into it,
    /// where the terminal reports repeats. Where a bare Enter would do the
    /// thing, one that comes at once is dropped: also in an input that is
    /// filled in already (the target of a copy or a move).
    pub(super) fn guard_new_question(&mut self, code: KeyCode) {
        let Some((dialog, _)) = &self.dialog else {
            return;
        };
        let filled = matches!(dialog, Dialog::Input { value, .. } if !value.is_empty());
        let enter_does_it = filled
            || matches!(
                dialog,
                Dialog::Confirm { .. } | Dialog::Choice { selected: 0, .. }
            );
        let now = Instant::now();
        self.filled_input_at = filled.then_some(now);
        self.palette_ran_at = Some(now);
        self.held_no = Some(code);
        if enter_does_it {
            self.palette_guard_until = Some(now + self.palette_settle);
        }
    }

    /// `\` (or the user's leader key) where the context has no binding for
    /// it: open that context's menu. `false` = not a leader key here.
    pub(super) fn open_leader(&mut self, key: &KeyEvent, ctx: Context) -> bool {
        let KeyCode::Char(c) = key.code else {
            return false;
        };
        // a symbol may be typed with Shift (`\` on a German layout)
        let shifted_symbol = key.modifiers == KeyModifiers::SHIFT && !c.is_alphanumeric();
        if key.kind == KeyEventKind::Release
            || !(key.modifiers.is_empty() || shifted_symbol)
            || !self.settings.leader.is_leader(c)
            || self.leader_group(ctx).is_none()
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
        if self.leader_view() != Some(ctx) {
            return false;
        }
        // between the files and the shell, and the leader key itself typed into
        // the shell: none of the menu's letters can be these
        match (ctx, key.code) {
            (Context::Shell, KeyCode::Tab) => {
                self.leave_shell();
                return true;
            }
            (Context::Shell, KeyCode::Char(c)) if self.shell_prefix(c) => {
                self.shell_type_prefix(c);
                return true;
            }
            (Context::Shell, _) if self.shell_types_both(&key, &nav) => return true,
            (Context::Panel | Context::Trash, KeyCode::Tab) if self.shell_shown() => {
                self.focus_shell();
                return true;
            }
            _ => {}
        }
        let nk = match key.code {
            KeyCode::Esc if key.modifiers.is_empty() => NavKey::Esc,
            KeyCode::Backspace if key.modifiers.is_empty() => NavKey::Backspace,
            // with Shift, Ctrl or Alt held too: an arrow never ends the menu
            KeyCode::Left => NavKey::Left,
            KeyCode::Right => NavKey::Right,
            KeyCode::Up => NavKey::Up,
            KeyCode::Down => NavKey::Down,
            KeyCode::Home => NavKey::Home,
            KeyCode::End => NavKey::End,
            KeyCode::Enter if key.modifiers.is_empty() => NavKey::Enter,
            KeyCode::Char(c)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                // Shift+d is `D` here whatever the terminal sends: see
                // `key_hints::shifted`
                NavKey::Char(c)
            }
            _ => NavKey::Other,
        };
        // Enter held, or pressed twice at once, after it opened a submenu:
        // the same guard as after it ran a command, ended by any other key
        let guard = self.palette_guard_until;
        if self.palette_guard_drops(&key) {
            // the menu is in plain sight: only the gap of a held key is
            // added, so that Enter pressed again and again gets through
            if let Some(until) = guard.filter(|_| self.palette_guard_until.is_some()) {
                self.palette_guard_until = Some(until.max(Instant::now() + HELD_GAP));
            }
            self.leader = Some((ctx, nav));
            return true;
        }
        let Some(root) = self.leader_group(ctx) else {
            return false;
        };
        nav.screen = (self.term_width, self.term_height);
        let depth = nav.path.len();
        let step = nav.press(root, &self.settings.leader.keys, nk);
        // what Enter just ran or opened must not get its repeats
        if nk == NavKey::Enter && (matches!(step, Step::Run(_)) || nav.path.len() > depth) {
            self.held_no = Some(key.code);
            self.palette_guard_until = Some(Instant::now() + self.palette_settle);
        }
        match step {
            Step::Stay => self.leader = Some((ctx, nav)),
            Step::Run(cmd) => {
                self.run_leader(ctx, cmd);
                if ctx == Context::Plugin {
                    self.hold_plugin_key(key.code);
                }
                if let Some(pane) = self.git.as_mut() {
                    pane.asked_by = Some(key.code);
                }
                self.guard_new_question(key.code);
            }
            Step::Close => {}
            Step::Unknown => {
                // a letter of before 0.1.42 at the top of the panel menu
                let moved = match nk {
                    NavKey::Char(c) if ctx == Context::Panel && depth == 0 => {
                        self.settings.leader.moved_hint(c)
                    }
                    _ => None,
                };
                self.status =
                    Some(moved.unwrap_or_else(|| crate::i18n::t("없는 키", "No such key").into()));
            }
        }
        true
    }

    /// Close the menu when the keys are no longer the context's own (a
    /// dialog came up, the trash view or the viewer closed...). `true` when
    /// it closed, so the screen is redrawn.
    pub(super) fn sync_leader(&mut self) -> bool {
        match &self.leader {
            Some((ctx, _)) if self.leader_view() != Some(*ctx) => {
                self.leader = None;
                true
            }
            _ => false,
        }
    }

    /// Run what a menu entry names, in the context the menu was opened in.
    pub(super) fn run_leader(&mut self, ctx: Context, cmd: Cmd) {
        self.status = None;
        // (an action is asked where it is done; a sort is done here)
        if ctx == Context::Panel {
            self.before_command(match cmd {
                Cmd::Action(a) => Some(a),
                _ => None,
            });
        }
        match (ctx, cmd) {
            (Context::Panel, Cmd::Action(a)) => self.panel_action(a),
            (Context::Trash, Cmd::Action(a)) => self.trash_action(a),
            (Context::Viewer, Cmd::Action(a)) => self.viewer_action(a),
            (Context::Search, Cmd::Action(a)) => self.search_action(a),
            (Context::Cleanup, Cmd::Action(a)) => self.cleanup_action(a),
            (Context::Docker, c @ (Cmd::Action(_) | Cmd::Key(_) | Cmd::Letter(_))) => {
                self.docker_command(c)
            }
            (Context::Services, c @ (Cmd::Action(_) | Cmd::Key(_))) => self.services_command(c),
            (Context::Packages, c @ (Cmd::Action(_) | Cmd::Key(_) | Cmd::Letter(_))) => {
                self.packages_command(c)
            }
            (Context::Cron, c @ (Cmd::Action(_) | Cmd::Key(_))) => self.cron_command(c),
            (Context::Env, c @ (Cmd::Action(_) | Cmd::Key(_) | Cmd::Letter(_))) => {
                self.env_command(c)
            }
            (Context::Companion, c @ (Cmd::Action(_) | Cmd::Key(_) | Cmd::Letter(_))) => {
                self.companion_command(c)
            }
            (Context::Wiki, c @ (Cmd::Action(_) | Cmd::Key(_) | Cmd::Letter(_))) => {
                self.wiki_command(c)
            }
            // (the window of another subject: as from the panels)
            (Context::Plugin, Cmd::Action(a @ Action::FailureLog)) => self.panel_action(a),
            (Context::Plugin, c @ (Cmd::Action(_) | Cmd::Key(_) | Cmd::Letter(_))) => {
                self.plugin_command(c)
            }
            (Context::Follow, Cmd::Action(a)) => self.tool_log_action(a),
            (Context::Git, c @ (Cmd::Action(_) | Cmd::Key(_) | Cmd::Letter(_))) => {
                self.git_command(c)
            }
            (Context::Shell, Cmd::Letter(c)) => self.shell_command(c),
            (Context::Shell, Cmd::Action(a)) => self.panel_action(a),
            (Context::Favorites, Cmd::Action(a)) => self.menu_action(a),
            (Context::Aliases, Cmd::Action(a)) => self.alias_action(a),
            (Context::Locations, Cmd::Action(Action::Cancel)) => self.menu = None,
            (Context::Locations, Cmd::Action(a)) => self.server_list_action(a),
            (Context::Panel, Cmd::Sort(key)) => self.sort_by(key),
            (Context::Panel, Cmd::SortDown(key)) => {
                self.apply_sort(crate::panel::Sort { key, reverse: true });
            }
            (Context::Panel, Cmd::SortDefault) => self.apply_sort(Default::default()),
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

    pub(super) fn apply_sort(&mut self, sort: crate::panel::Sort) {
        let a = self.active;
        self.panels[a].set_sort(sort);
        // its later listings are sorted on the loader
        self.loader.set_sort(a, sort);
    }

    /// The popup, drawn over the screen.
    pub(super) fn draw_leader(&self, frame: &mut Frame) {
        let Some((ctx, nav)) = &self.leader else {
            return;
        };
        // a dialog or the like that came up meanwhile covers the menu
        if self.leader_view() != Some(*ctx) {
            return;
        }
        let (Some(root), Some(&lead)) =
            (self.leader_group(*ctx), self.settings.leader.keys.first())
        else {
            return;
        };
        let off = |cmd| self.why_not_cmd(*ctx, cmd);
        crate::leader::render(frame, nav, root, lead, &self.theme, &off);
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

    /// The leader key's part of the help page.
    pub(super) fn leader_help(&self, ctx: Context) -> Vec<Section> {
        let off = |cmd| self.why_not_cmd(ctx, cmd).is_some();
        crate::leader::help_sections(&self.settings.leader, ctx, &off)
    }

    /// What the help page says about Hangul typed for a command.
    pub(super) fn hangul_help(&self) -> Option<Section> {
        self.settings.hangul_notice.then(|| Section {
            title: crate::i18n::t("한글 입력", "Hangul typed").into(),
            whole_by: None,
            rows: vec![Row::Note(
                crate::i18n::t(
                    "명령 자리에 한글이 들어오면 안내 창이 뜸 (hangul_notice = false로 끔)",
                    "Hangul typed for a command opens a notice (hangul_notice = false: off)",
                )
                .into(),
            )],
        })
    }
}
