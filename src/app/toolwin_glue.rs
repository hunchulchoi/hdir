//! The eight tool windows in the app: the one that is open, its size, its keys
//! and how it is drawn. A tool window stands in the other panel's place, and
//! Tab goes between it and the files; in full screen, or where there is no room
//! beside a panel, it lies over them and takes all keys until it is closed.

use super::leader_glue::HELD_GAP;
use super::*;
use crate::plugin_view::PluginPane;
use crate::toolwin::{self, Kind, MODAL_MIN_HEIGHT, MODAL_MIN_WIDTH};
use ratatui::layout::Rect;
use unicode_width::UnicodeWidthStr;

/// The longest quitting waits for the list readers to stop.
pub(super) const READER_STOP: Duration = Duration::from_millis(500);

impl App {
    /// Quitting: stop the list readers of the packages, Docker, services and
    /// (on a server) monitor windows, and of the top row, and wait, briefly, until each has killed
    /// its command (a `dnf check-update` would go on for minutes, a
    /// `docker ps` for seconds). One wait for all of them, never past `by`;
    /// actions are not waited for, but for a plugin's, which was told to stop.
    pub(super) fn stop_list_readers(&mut self, by: Instant) {
        self.packages = None;
        self.docker = None;
        self.services = None;
        self.monitor = None;
        self.plugin = None;
        self.tool_session = None;
        self.server_loads.clear();
        let end = by.min(Instant::now() + self.reader_stop);
        while Arc::strong_count(&self.list_readers) > 1 && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// The tool window that is open. (One at a time: each closes the others.)
    pub(super) fn tool_open(&self) -> Option<Kind> {
        if self.du.is_some() {
            Some(Kind::DiskUsage)
        } else if self.faillog.is_some() {
            Some(Kind::FailureLog)
        } else if self.journal_win.is_some() {
            Some(Kind::Journal)
        } else if self.setting_win.is_some() {
            Some(Kind::Settings)
        } else if self.monitor.is_some() {
            Some(Kind::Monitor)
        } else if self.docker.is_some() {
            Some(Kind::Docker)
        } else if self.services.is_some() {
            Some(Kind::Services)
        } else if self.packages.is_some() {
            Some(Kind::Packages)
        } else if self.cron.is_some() {
            Some(Kind::Cron)
        } else if self.env.is_some() {
            Some(Kind::Env)
        } else if self.companion.is_some() {
            Some(Kind::Companion)
        } else if self.wiki_win.is_some() {
            Some(Kind::Wiki)
        } else if self.git.is_some() {
            Some(Kind::Git)
        } else if self.plugin.is_some() {
            Some(Kind::Plugin)
        } else if self.recipes.is_some() {
            Some(Kind::Recipes)
        } else {
            None
        }
    }

    /// The tool window that stands in the other panel's place, as a followed
    /// log does: the files beside it can have the keys.
    pub(super) fn tool_beside(&self) -> Option<Kind> {
        self.tool_open().filter(|&kind| !self.tool_covers(kind))
    }

    /// The window of `kind` lies over the panels: full screen, or no room for
    /// it beside one.
    fn tool_covers(&self, kind: Kind) -> bool {
        self.tool_sized_full(kind) || self.no_side() || self.no_room_around()
    }

    /// Full screen where it has a place beside the files.
    pub(super) fn tool_could_shrink(&self) -> bool {
        self.tool_open().is_some_and(|k| self.tool_sized_full(k))
            && !self.no_side()
            && !self.no_room_around()
    }

    /// The key of a tool window that is open already. From the files beside
    /// it: go to it, unless they are on another computer or in another folder
    /// than it is about; then it opens anew. From the window: close it.
    /// `true`: that was all.
    pub(super) fn tool_toggles(&mut self, kind: Kind) -> bool {
        self.window_jump = None;
        if !self.tool_only_toggles(kind) {
            return false;
        }
        if self.tool_window().is_some() {
            self.close_tool(kind);
        } else {
            self.tool_away = false;
        }
        true
    }

    /// Its key only closes the window of `kind` or goes to it: nothing opens,
    /// so nothing about the panel can be in its way.
    pub(super) fn tool_only_toggles(&self, kind: Kind) -> bool {
        self.tool_open() == Some(kind)
            && (self.tool_window().is_some() || self.tool_is_about_the_panel(kind))
    }

    /// The computer and the folder the active panel is at.
    fn tool_place(&self) -> (Option<String>, PathBuf) {
        let panel = self.active_panel();
        let host = panel.location.session().map(|s| {
            let t = &s.target;
            format!("{:?} {}", t.port, t.host)
        });
        (host, panel.cwd.clone())
    }

    fn tool_is_about_the_panel(&self, kind: Kind) -> bool {
        let (host, cwd) = self.tool_place();
        let (of, dir) = &self.tool_at;
        let within = |top: &Path| cwd.starts_with(top);
        match kind {
            Kind::FailureLog | Kind::Journal | Kind::Settings | Kind::Recipes => true,
            Kind::DiskUsage => host == *of && within(dir),
            Kind::Env => host == *of && cwd == *dir,
            Kind::Git => {
                let top = self.git.as_ref().and_then(GitPane::top);
                host == *of && (within(dir) || top.is_some_and(|t| within(t)))
            }
            _ => host == *of,
        }
    }

    /// Nothing stands beside the files any more, nor over them: one thing has
    /// that place.
    pub(super) fn close_tools(&mut self) {
        self.follow = None;
        for kind in Kind::ALL {
            self.close_tool(kind);
        }
    }

    pub(super) fn close_tool(&mut self, kind: Kind) {
        match kind {
            Kind::DiskUsage => self.du = None,
            Kind::Monitor => self.monitor = None,
            Kind::Docker => self.docker = None,
            Kind::Services => self.services = None,
            Kind::Packages => self.packages = None,
            Kind::Cron => self.close_cron(),
            Kind::Env => self.close_env(),
            Kind::Companion => self.close_companion(),
            Kind::Wiki => self.close_wiki(),
            Kind::Git => self.git = None,
            Kind::FailureLog => self.faillog = None,
            Kind::Journal => self.journal_win = None,
            Kind::Settings => self.leave_setting_win(),
            Kind::Plugin => self.plugin = None,
            Kind::Recipes => self.recipes = None,
        }
        self.window_jump = None;
        // (it would keep the connection to the server)
        if self.tool_open().is_none() {
            self.tool_session = None;
        }
    }

    /// The window of `kind` was asked to close. Esc in full screen goes back
    /// to its place beside the files first.
    pub(super) fn tool_closes(&mut self, kind: Kind) {
        if std::mem::take(&mut self.tool_esc)
            && self.tool_could_shrink()
            && let Some(full) = self.tool_pane_size(kind)
        {
            *full = false;
            return;
        }
        self.close_tool(kind);
    }

    /// The window of `kind` has just been opened for `session` (if remote).
    pub(super) fn tool_opened_for(&mut self, kind: Kind, session: Option<Arc<RemoteSession>>) {
        self.tool_opened(kind);
        self.tool_session = session;
    }

    /// The window of `kind` has just been opened: it has the keys, in the size
    /// it was left in.
    pub(super) fn tool_opened(&mut self, kind: Kind) {
        self.tool_session = None;
        self.tool_away = false;
        self.tool_at = self.tool_place();
        let full = self.tool_sizes.full(kind);
        if let Some(size) = self.tool_pane_size(kind) {
            *size = full;
        }
    }

    /// Panel `idx` is where the window of `kind` sent it. Beside the files the
    /// window stays, and they get the keys; over them it closes.
    pub(super) fn tool_hands_over(&mut self, kind: Kind, idx: usize) {
        if idx == self.active && self.tool_beside() == Some(kind) {
            self.leave_tool();
        } else {
            self.close_tool(kind);
        }
    }

    /// The keys go to the files; the window stays beside them.
    pub(super) fn leave_tool(&mut self) {
        self.tool_away = true;
        // nor to a shell it stands over, once it is closed
        self.leave_shell();
    }

    /// Tab, and the arrow towards the files, where the window has no use for
    /// it (a log goes sideways with it).
    fn tool_leave_key(&self, key: &KeyEvent) -> bool {
        let still = !self.pane_typing() && self.tool_log().is_none() && !self.tool_details();
        match self.settings.keymap.lookup(Context::Panel, key) {
            Some(Action::SwitchPanel) => true,
            Some(Action::FocusLeft) => self.active == 0 && still,
            Some(Action::FocusRight) => self.active == 1 && still,
            _ => false,
        }
    }

    /// A key on the files with a tool window beside them: to it, or `q`,
    /// which closes it first.
    pub(super) fn tool_focus_key(&mut self, key: &KeyEvent) -> bool {
        let Some(kind) = self.tool_beside() else {
            return false;
        };
        if self.tool_window().is_some() {
            return false;
        }
        let ctx = self.files_context();
        if follow_view::closes_from_files(&self.settings.keymap, ctx, Context::Panel, key) {
            self.close_tool(kind);
            self.closed_from_files(key);
            return true;
        }
        let goes = self.towards_side(ctx, key);
        if goes {
            self.tool_away = false;
        }
        goes
    }

    /// `?` and F1 in a pane or a tool window that has the keys (not while text
    /// is typed there): the help page, over it. Only where the pane's own
    /// table has nothing on the key.
    pub(super) fn pane_help_key(&mut self, key: &KeyEvent) -> bool {
        let follow = self.follow_takes_keys();
        let typing = self.typing_text()
            || self.pane_typing()
            || (follow && self.follow.as_ref().is_some_and(|p| p.typing()));
        if typing || !(follow || self.tool_window().is_some()) {
            return false;
        }
        let chord = (key.modifiers).intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        let bound = self.settings.keymap.lookup(Context::Panel, key);
        // (`?` unless the config gave it to something else)
        let mark = key.code == KeyCode::Char('?') && !chord && bound.is_none();
        let asked = mark || bound == Some(Action::Help);
        let taken = follow && self.settings.keymap.lookup(Context::Follow, key).is_some();
        if asked && !taken {
            self.open_help();
        }
        asked && !taken
    }

    /// The tool window that has the keys. (One beside the files is none while
    /// they have them: [`App::tool_beside`].)
    pub(super) fn tool_window(&self) -> Option<Kind> {
        self.tool_open()
            .filter(|&kind| !self.tool_away || self.tool_covers(kind))
    }

    /// The log that is followed inside the window that has the keys.
    pub(super) fn tool_log(&self) -> Option<&FollowPane> {
        self.tool_window().and_then(|_| self.open_tool_log())
    }

    /// The log inside the window on screen, whoever has the keys.
    pub(super) fn open_tool_log(&self) -> Option<&FollowPane> {
        match self.tool_open()? {
            Kind::Docker => self.docker.as_ref()?.log.as_ref(),
            Kind::Services => self.services.as_ref()?.log.as_ref(),
            _ => None,
        }
    }

    /// The details of a container are up in the window that has the keys.
    pub(super) fn tool_details(&self) -> bool {
        self.docker_takes_keys() && self.open_tool_details()
    }

    /// The same, whoever has the keys.
    pub(super) fn open_tool_details(&self) -> bool {
        self.tool_open() == Some(Kind::Docker)
            && (self.docker.as_ref()).is_some_and(|p| p.inspect.is_some())
    }

    /// Back from the log to the list of its window; its process ends.
    pub(super) fn close_tool_log(&mut self) {
        if let Some(p) = self.docker.as_mut() {
            p.log = None;
        }
        if let Some(p) = self.services.as_mut() {
            p.log = None;
        }
    }

    pub(super) fn du_takes_keys(&self) -> bool {
        self.tool_window() == Some(Kind::DiskUsage)
    }

    pub(super) fn monitor_takes_keys(&self) -> bool {
        self.tool_window() == Some(Kind::Monitor)
    }

    pub(super) fn docker_takes_keys(&self) -> bool {
        self.tool_window() == Some(Kind::Docker)
    }

    pub(super) fn services_takes_keys(&self) -> bool {
        self.tool_window() == Some(Kind::Services)
    }

    pub(super) fn packages_takes_keys(&self) -> bool {
        self.tool_window() == Some(Kind::Packages)
    }

    pub(super) fn cron_takes_keys(&self) -> bool {
        self.tool_window() == Some(Kind::Cron)
    }

    pub(super) fn env_takes_keys(&self) -> bool {
        self.tool_window() == Some(Kind::Env)
    }

    pub(super) fn companion_takes_keys(&self) -> bool {
        self.tool_window() == Some(Kind::Companion)
    }

    pub(super) fn wiki_takes_keys(&self) -> bool {
        self.tool_window() == Some(Kind::Wiki)
    }

    pub(super) fn git_takes_keys(&self) -> bool {
        self.tool_window() == Some(Kind::Git)
    }

    /// The size flag of the pane of `kind`, when it is open.
    fn tool_pane_size(&mut self, kind: Kind) -> Option<&mut bool> {
        match kind {
            Kind::DiskUsage => self.du.as_mut().map(|p| &mut p.full),
            Kind::Monitor => self.monitor.as_mut().map(|p| &mut p.full),
            Kind::Docker => self.docker.as_mut().map(|p| &mut p.full),
            Kind::Services => self.services.as_mut().map(|p| &mut p.full),
            Kind::Packages => self.packages.as_mut().map(|p| &mut p.full),
            Kind::Cron => self.cron.as_mut().map(|p| &mut p.full),
            Kind::Env => self.env.as_mut().map(|p| &mut p.full),
            Kind::Companion => self.companion.as_mut().map(|p| &mut p.full),
            Kind::Wiki => self.wiki_win.as_mut().map(|p| &mut p.full),
            Kind::Git => self.git.as_mut().map(|p| &mut p.full),
            Kind::FailureLog => self.faillog.as_mut().map(|p| &mut p.full),
            Kind::Journal => self.journal_win.as_mut().map(|p| &mut p.full),
            Kind::Settings => self.setting_win.as_mut().map(|p| &mut p.full),
            Kind::Plugin => self.plugin.as_mut().map(|p| &mut p.full),
            Kind::Recipes => self.recipes.as_mut().map(|p| &mut p.full),
        }
    }

    /// The size flag of the pane of `kind`.
    fn tool_sized_full(&self, kind: Kind) -> bool {
        match kind {
            Kind::DiskUsage => self.du.as_ref().is_some_and(|p| p.full),
            Kind::Monitor => self.monitor.as_ref().is_some_and(|p| p.full),
            Kind::Docker => self.docker.as_ref().is_some_and(|p| p.full),
            Kind::Services => self.services.as_ref().is_some_and(|p| p.full),
            Kind::Packages => self.packages.as_ref().is_some_and(|p| p.full),
            Kind::Cron => self.cron.as_ref().is_some_and(|p| p.full),
            Kind::Env => self.env.as_ref().is_some_and(|p| p.full),
            Kind::Companion => self.companion.as_ref().is_some_and(|p| p.full),
            Kind::Wiki => self.wiki_win.as_ref().is_some_and(|p| p.full),
            Kind::Git => self.git.as_ref().is_some_and(|p| p.full),
            Kind::FailureLog => self.faillog.as_ref().is_some_and(|p| p.full),
            Kind::Journal => self.journal_win.as_ref().is_some_and(|p| p.full),
            Kind::Settings => self.setting_win.as_ref().is_some_and(|p| p.full),
            Kind::Plugin => self.plugin.as_ref().is_some_and(|p| p.full),
            Kind::Recipes => self.recipes.as_ref().is_some_and(|p| p.full),
        }
    }

    /// The open window covers the whole screen: its size says so, or the
    /// screen has no room around a smaller one.
    pub(super) fn tool_full(&self) -> bool {
        self.tool_window()
            .is_some_and(|kind| self.tool_sized_full(kind) || self.no_room_around())
    }

    /// The screen is too narrow or too low for a window with room around it.
    pub(super) fn no_room_around(&self) -> bool {
        self.term_width < MODAL_MIN_WIDTH || self.term_height < MODAL_MIN_HEIGHT
    }

    /// After a key: keep the size the window is in now for the next time. On
    /// a screen too narrow to show the other one, `f` changes nothing.
    pub(super) fn keep_tool_size(&mut self) {
        let Some(kind) = self.tool_window() else {
            return;
        };
        let narrow = self.no_room_around();
        let kept = self.tool_sizes.full(kind);
        let Some(size) = self.tool_pane_size(kind) else {
            return;
        };
        if narrow {
            *size = kept;
        } else {
            let now = *size;
            self.tool_sizes.set(kind, now);
        }
    }

    /// Something is being typed, or asked, in a tool window: nothing may take
    /// the terminal from under it.
    pub(super) fn tool_busy(&self) -> bool {
        self.tool_window().is_some()
            && (self.pane_typing()
                || self.cron_form.is_some()
                || self.env_form.is_some()
                || self.git_write.form.is_some()
                || self.plugin_acts.form.is_some()
                || self.dialog.is_some())
    }

    /// A tool window is what the next key goes to.
    pub(super) fn tool_has_the_keys(&self) -> bool {
        self.tool_window().is_some()
            && self.dialog.is_none()
            && !self.jobwin.is_open()
            && self.cron_form.is_none()
            && self.env_form.is_none()
            && self.git_write.form.is_none()
            && self.plugin_acts.form.is_none()
            && !self.quit_block.is_open()
            && self.palette.is_none()
            && self.job_list.is_none()
    }

    /// The keys to the jobs from a tool window: the bound key, and the leader
    /// menu's way from the panels. The tool menus have no entry for it, and
    /// disk usage and the monitor have no menu, so the way is followed here.
    /// `true`: the key is used up.
    pub(super) fn tool_jobs_key(&mut self, key: &KeyEvent) -> bool {
        // Shift on the way to a key says nothing
        if matches!(key.code, KeyCode::Modifier(_)) {
            return false;
        }
        let matched = self.tool_lead.take();
        if !self.tool_has_the_keys() {
            return false;
        }
        if self.settings.keymap.lookup(Context::Panel, key) == Some(Action::JobList) {
            self.leader = None;
            self.open_jobs();
            return true;
        }
        let typed = match key.code {
            // with Shift: a symbol of some layouts
            KeyCode::Char(c)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                Some(c)
            }
            _ => None,
        };
        let way = self
            .settings
            .leader
            .menu_for(Context::Panel)
            .and_then(|m| m.path_to(crate::leader::Cmd::Action(Action::JobList)))
            .unwrap_or_default();
        let Some(matched) = matched else {
            // with no way to the jobs the key is the window's
            if let Some(c) = typed
                && !way.is_empty()
                && self.settings.leader.is_leader(c)
                && !self.pane_typing()
            {
                self.tool_lead = Some(0);
                // a window with a menu opens it, as before; the Git diff
                // has none either
                // (nor has the list of a plugin's actions, and a letter after
                // this key must not be a choice from it)
                let choosing = self.plugin.as_ref().is_some_and(PluginPane::choosing);
                if self.compare.is_some()
                    || choosing
                    || matches!(
                        self.tool_window(),
                        Some(
                            Kind::DiskUsage
                                | Kind::Monitor
                                | Kind::FailureLog
                                | Kind::Journal
                                | Kind::Settings
                                | Kind::Recipes
                        )
                    )
                {
                    let jobs = self.jobs_keys();
                    self.status = Some(crate::tr!("{jobs}: 작업 목록", "{jobs}: jobs"));
                    return true;
                }
            }
            return false;
        };
        let taken_by_the_menu = matched == 0
            && typed.is_some_and(|c| {
                self.leader.as_ref().is_some_and(|(ctx, _)| {
                    let menu = self.leader_group(*ctx);
                    menu.is_some_and(|m| m.get(c).is_some())
                })
            });
        if typed.is_some() && typed == way.get(matched).copied() && !taken_by_the_menu {
            self.leader = None;
            if matched + 1 == way.len() {
                self.open_jobs();
            } else {
                self.tool_lead = Some(matched + 1);
            }
            return true;
        }
        if self.leader.is_some() {
            return false;
        }
        // no menu: any other key ends the way and does nothing else
        self.status =
            (key.code != KeyCode::Esc).then(|| crate::i18n::t("없는 키", "No such key").into());
        true
    }

    /// A window the user hid, else the job list: over the tool window.
    fn open_jobs(&mut self) {
        if !self.show_hidden_job_window() {
            self.open_job_list();
        }
    }

    /// An entry of the log's leader menu.
    pub(super) fn tool_log_action(&mut self, action: Action) {
        let log = match self.tool_window() {
            Some(Kind::Docker) => self.docker.as_mut().and_then(|p| p.log.as_mut()),
            Some(Kind::Services) => self.services.as_mut().and_then(|p| p.log.as_mut()),
            _ => None,
        };
        if let Some(log) = log {
            log.apply(action);
        }
    }

    /// Start the stream of the ended log anew, as Esc and Enter would.
    fn follow_tool_log_again(&mut self) {
        match self.tool_window() {
            Some(Kind::Docker) => {
                if let Some((id, name)) = self.docker.as_ref().and_then(|p| p.log_of.clone()) {
                    self.open_docker_logs(&id, &name);
                }
            }
            Some(Kind::Services) => {
                let of = self.services.as_ref().and_then(|p| p.log_of.clone());
                if let Some((scope, unit)) = of {
                    self.open_services_logs(scope, &unit);
                }
            }
            _ => {}
        }
    }

    /// The keys of a log inside a window: the follow view's, but `f` is the
    /// window's size as in the list, and no key goes anywhere else.
    fn handle_tool_log_key(&mut self, key: KeyEvent) {
        if key.code == KeyCode::Enter
            && key.modifiers.is_empty()
            && self.tool_log().is_some_and(|l| l.ended() && !l.typing())
        {
            // A held Enter would start stream after stream on a log that fails
            // at once. Most terminals send its repeats as presses.
            let now = (self.mono)();
            let held = key.kind == KeyEventKind::Repeat
                || self
                    .tool_log_enter
                    .is_some_and(|last| now.saturating_duration_since(last) < HELD_GAP);
            self.tool_log_enter = Some(now);
            if !held {
                self.follow_tool_log_again();
            }
            return;
        }
        let typing = self.tool_log().is_some_and(FollowPane::typing);
        if !typing && self.open_leader(&key, Context::Follow) {
            return;
        }
        let size_key = key.code == KeyCode::Char('f')
            && !key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        let parts = match self.tool_open() {
            Some(Kind::Docker) => self.docker.as_mut().map(|p| (&mut p.log, &mut p.full)),
            Some(Kind::Services) => self.services.as_mut().map(|p| (&mut p.log, &mut p.full)),
            _ => None,
        };
        let Some((log, full)) = parts else {
            return;
        };
        let Some(pane) = log.as_mut() else {
            return;
        };
        if size_key && !pane.typing() {
            *full = !*full;
        } else if pane.key_inside(key, &self.settings.keymap) == follow_view::Outcome::Close {
            *log = None;
        }
    }

    pub(super) fn handle_tool_key(&mut self, kind: Kind, key: KeyEvent) {
        let leaves = self.tool_beside() == Some(kind) && self.tool_leave_key(&key);
        self.tool_esc = key.code == KeyCode::Esc;
        // (a filter that was typed ends with the key that leaves)
        self.tool_key(kind, key);
        self.tool_esc = false;
        if leaves {
            self.leave_tool();
        }
    }

    fn tool_key(&mut self, kind: Kind, key: KeyEvent) {
        if self.open_tool_log().is_some() {
            self.handle_tool_log_key(key);
            return;
        }
        match kind {
            Kind::DiskUsage => self.handle_du_key(key),
            Kind::Monitor => self.handle_monitor_key(key),
            Kind::Docker => self.handle_docker_key(key),
            Kind::Services => self.handle_services_key(key),
            Kind::Packages => self.handle_packages_key(key),
            Kind::Cron => self.handle_cron_key(key),
            Kind::Env => self.handle_env_key(key),
            Kind::Companion => self.handle_companion_key(key),
            Kind::Wiki => self.handle_wiki_key(key),
            Kind::Git => self.handle_git_key(key),
            Kind::FailureLog => self.handle_faillog_key(key),
            Kind::Journal => self.handle_journal_key(key),
            Kind::Settings => self.handle_setting_key(key),
            Kind::Plugin => self.handle_plugin_key(key),
            Kind::Recipes => self.handle_recipes_key(key),
        }
    }

    /// The key hint of the window, `width` columns for it.
    pub(super) fn tool_hint(&self, kind: Kind, width: usize) -> String {
        let km = &self.settings.keymap;
        let leader = &self.settings.leader;
        let menu = leader.keys.first().copied();
        if let Some(log) = self.tool_log() {
            // (what the log says goes in front of the keys)
            let said = log.notice().map_or(0, |n| n.width() + 3);
            return follow_view::hint_inside(km, width.saturating_sub(said), menu);
        }
        match kind {
            Kind::DiskUsage => {
                du_view::hint(km, width, self.du.as_ref().is_some_and(DuPane::inside))
            }
            Kind::Monitor => {
                let tab = self.monitor.as_ref().map(MonitorPane::tab);
                let tab = tab.unwrap_or(self.monitor_tab);
                monitor_view::hint(width, tab, None)
            }
            Kind::Docker if self.docker.as_ref().is_some_and(|p| p.inspect.is_some()) => {
                crate::fold_view::hint(width)
            }
            Kind::Docker => crate::docker_view::hint(width, Some(leader)),
            Kind::Services => crate::services_view::hint(width, Some(leader)),
            Kind::Packages => {
                let p = self.packages.as_ref();
                let inside = p.is_some_and(PackagesPane::details);
                let several = p.is_some_and(PackagesPane::several);
                let results = p.is_some_and(PackagesPane::in_results);
                let audit = p.is_some_and(PackagesPane::in_audit);
                let manager = p.and_then(PackagesPane::manager);
                crate::packages_view::hint(width, menu, inside, several, results, audit, manager)
            }
            Kind::Cron => crate::cron_view::hint(width, menu),
            Kind::Settings => crate::setting_view::hint(width),
            Kind::Env => crate::env_view::hint(width, menu),
            Kind::Companion => crate::companion_view::hint(width, menu),
            Kind::Wiki => self
                .wiki_win
                .as_ref()
                .map_or_else(String::new, |p| p.hint(width, menu.is_some())),
            Kind::Git => self
                .git
                .as_ref()
                .map_or_else(String::new, |p| p.hint(width, menu)),
            Kind::FailureLog => {
                crate::fail_view::hint(width, self.faillog.as_ref().is_some_and(|p| p.inside()))
            }
            Kind::Journal => {
                let inside = self.journal_win.as_ref().is_some_and(|p| p.inside());
                crate::journal_view::hint(width, inside)
            }
            Kind::Plugin => self
                .plugin
                .as_ref()
                .map_or_else(String::new, |p| p.hint(width, menu)),
            Kind::Recipes => self.recipes_hint(width),
        }
    }

    /// The bottom line of the window. It covers the status line, so what that
    /// says (and a question that waits) goes in front of the keys, and leaves
    /// room for the way out.
    fn tool_footer(&self, kind: Kind, width: usize, notice: &Option<String>) -> String {
        let said = self
            .status_with_notice(self.status.as_deref())
            .or_else(|| notice.clone())
            .filter(|said| !said.is_empty());
        let Some(said) = said else {
            return self.tool_hint(kind, width);
        };
        let least = match kind {
            Kind::Git => self.git.as_ref().map_or(0, |p| p.way_out().width()),
            _ => "Esc ".width() + crate::i18n::t("닫기", "close").width(),
        };
        let said = crate::dialog::middle(&said, width.saturating_sub(least + 3));
        let left = width.saturating_sub(said.width() + 3);
        format!("{said} · {}", self.tool_hint(kind, left))
    }

    /// The bottom line of a window beside the files: its keys and the way to
    /// the files, or the way to it. (What hdir says is on the status line.)
    fn tool_hint_beside(&self, kind: Kind, width: usize) -> String {
        if self.tool_window().is_none() {
            let to = crate::tr!("{} 창으로", "to {}", self.tool_name(kind));
            return self.side_hint(Context::Panel, &to, width);
        }
        let km = &self.settings.keymap;
        let to_files = km.keys_for(Context::Panel, Action::SwitchPanel);
        let Some(tab) = to_files.first().map(ToString::to_string) else {
            return self.tool_hint(kind, width);
        };
        if let (Kind::Monitor, Some(p)) = (kind, &self.monitor) {
            return monitor_view::hint(width, p.tab(), Some(&tab));
        }
        let tab = format!("{tab} {}", crate::i18n::t("파일", "files"));
        let hint = self.tool_hint(kind, width.saturating_sub(tab.width() + 3));
        format!("{hint} · {tab}")
    }

    /// In the other panel's place.
    pub(super) fn draw_tool_beside(&mut self, frame: &mut Frame, kind: Kind) {
        let area = ui::follow_area(self.mode, frame.area(), self.active);
        // the box and the leading space are not for the hint
        let hint = self.tool_hint_beside(kind, area.width.saturating_sub(3).into());
        let has_keys = self.tool_window().is_some();
        crate::dialog::clear_place(frame, area);
        ui::cover_side(self.mode, frame.area(), self.active);
        self.render_tool(frame, area, kind, &hint);
        let side_theme = self.tool_theme(kind);
        if !has_keys {
            toolwin::quiet_frame(frame.buffer_mut(), area, &side_theme);
        }
        let name = self.tool_name(kind);
        ui::draw_side_path(frame, self.mode, self.active, &name, "", &side_theme);
    }

    pub(super) fn draw_tool_window(
        &mut self,
        frame: &mut Frame,
        kind: Kind,
        notice: &Option<String>,
    ) {
        if self.tool_beside() == Some(kind) {
            self.draw_tool_beside(frame, kind);
            return;
        }
        // over the panels it has the keys, and keeps them
        self.tool_away = false;
        let full = self.tool_full();
        let area = if full {
            frame.area()
        } else {
            toolwin::modal_rect(frame.area())
        };
        // the box and the leading space are not for the hint
        let hint = self.tool_footer(kind, area.width.saturating_sub(3).into(), notice);
        if !full {
            crate::dialog::clear(frame, area);
        }
        self.render_tool(frame, area, kind, &hint);
    }

    fn render_tool(&mut self, frame: &mut Frame, area: Rect, kind: Kind, hint: &str) {
        if kind == Kind::FailureLog {
            self.draw_faillog(frame, area, hint);
            return;
        }
        if kind == Kind::Journal {
            self.draw_journal(frame, area, hint);
            return;
        }
        if kind == Kind::Settings {
            self.draw_setting_win(frame, area, hint);
            return;
        }
        let resolved = self.tool_theme(kind);
        let theme = &resolved;
        match kind {
            Kind::DiskUsage => {
                if let Some(p) = self.du.as_mut() {
                    du_view::render(frame, area, p, theme, hint);
                }
            }
            Kind::Monitor => {
                if let Some(p) = self.monitor.as_mut() {
                    monitor_view::render(frame, area, p, theme, hint);
                }
            }
            Kind::Docker => {
                if let Some(p) = self.docker.as_mut() {
                    match p.log.as_mut() {
                        Some(log) => {
                            log.colours = self.settings.log_colors;
                            follow_view::render(frame, area, log, theme, hint);
                        }
                        None => {
                            p.icons = self.icons_on;
                            crate::docker_view::render(frame, area, p, theme, hint);
                        }
                    }
                }
            }
            Kind::Services => {
                if let Some(p) = self.services.as_mut() {
                    match p.log.as_mut() {
                        Some(log) => {
                            log.colours = self.settings.log_colors;
                            follow_view::render(frame, area, log, theme, hint);
                        }
                        None => crate::services_view::render(frame, area, p, theme, hint),
                    }
                }
            }
            Kind::Packages => {
                if let Some(p) = self.packages.as_mut() {
                    crate::packages_view::render(frame, area, p, theme, hint);
                }
            }
            Kind::Cron => {
                if let Some(p) = self.cron.as_mut() {
                    crate::cron_view::render(frame, area, p, theme, hint);
                }
            }
            Kind::Env => {
                if let Some(p) = self.env.as_mut() {
                    crate::env_view::render(frame, area, p, theme, hint);
                }
            }
            Kind::Companion => {
                if let Some(p) = self.companion.as_mut() {
                    crate::companion_view::render(frame, area, p, theme, hint);
                }
            }
            Kind::Wiki => {
                self.draw_wiki(frame, area, hint);
            }
            Kind::Git => {
                if let Some(p) = self.git.as_mut() {
                    crate::git_view::render(frame, area, p, theme, hint);
                }
            }
            Kind::Plugin => {
                if let Some(p) = self.plugin.as_mut() {
                    crate::plugin_view::render(frame, area, p, theme, hint);
                }
            }
            Kind::Recipes => self.draw_recipes(frame, area, hint),
            Kind::FailureLog | Kind::Journal | Kind::Settings => {}
        }
    }

    /// What the window is called where it stands beside the files: that of a
    /// plugin goes by the plugin's title.
    pub(super) fn tool_name(&self, kind: Kind) -> String {
        let title = match kind {
            Kind::Plugin => self.plugin.as_ref().and_then(|p| p.title()),
            _ => None,
        };
        title.map_or_else(|| kind.name().to_string(), str::to_string)
    }
}
