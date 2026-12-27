//! The eight tool windows in the app: the one that is open, its size, its keys
//! and how it is drawn. A tool window lies over both panels and takes all
//! keys until it is closed.

use super::leader_glue::HELD_GAP;
use super::*;
use crate::toolwin::{self, Kind, MODAL_MIN_HEIGHT, MODAL_MIN_WIDTH};
use unicode_width::UnicodeWidthStr;

/// The longest quitting waits for the list readers to stop.
pub(super) const READER_STOP: Duration = Duration::from_millis(500);

impl App {
    /// Quitting: stop the list readers of the packages, Docker, services and
    /// (on a server) monitor windows and wait, briefly, until each has killed
    /// its command (a `dnf check-update` would go on for minutes, a
    /// `docker ps` for seconds). One wait for all of them, never past `by`;
    /// actions are not waited for.
    pub(super) fn stop_list_readers(&mut self, by: Instant) {
        self.packages = None;
        self.docker = None;
        self.services = None;
        self.monitor = None;
        let end = by.min(Instant::now() + self.reader_stop);
        while Arc::strong_count(&self.list_readers) > 1 && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// The monitor stands in the other panel's place, as a followed log does,
    /// and the files beside it can have the keys.
    pub(super) fn monitor_beside(&self) -> bool {
        self.monitor.is_some() && !self.monitor_covers()
    }

    /// The monitor is open and lies over the panels: full screen, or no room
    /// for it beside one.
    fn monitor_covers(&self) -> bool {
        self.monitor
            .as_ref()
            .is_some_and(|p| p.full || self.no_side() || self.no_room_around())
    }

    /// Full screen where it has a place beside the files.
    pub(super) fn monitor_could_shrink(&self) -> bool {
        self.monitor.as_ref().is_some_and(|p| p.full) && !self.no_side() && !self.no_room_around()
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

    /// The tool window on screen that has the keys. (The monitor beside the
    /// files is none while they have them: [`App::monitor_beside`].)
    pub(super) fn tool_window(&self) -> Option<Kind> {
        if self.du.is_some() {
            Some(Kind::DiskUsage)
        } else if self.faillog.is_some() {
            Some(Kind::FailureLog)
        } else if self.monitor.as_ref().is_some_and(|p| p.focused) || self.monitor_covers() {
            Some(Kind::Monitor)
        } else if self.docker.is_some() {
            Some(Kind::Docker)
        } else if self.services.is_some() {
            Some(Kind::Services)
        } else if self.packages.is_some() {
            Some(Kind::Packages)
        } else if self.cron.is_some() {
            Some(Kind::Cron)
        } else if self.git.is_some() {
            Some(Kind::Git)
        } else {
            None
        }
    }

    /// The log that is followed inside the window on screen.
    pub(super) fn tool_log(&self) -> Option<&FollowPane> {
        match self.tool_window()? {
            Kind::Docker => self.docker.as_ref()?.log.as_ref(),
            Kind::Services => self.services.as_ref()?.log.as_ref(),
            _ => None,
        }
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
            Kind::Git => self.git.as_mut().map(|p| &mut p.full),
            Kind::FailureLog => self.faillog.as_mut().map(|p| &mut p.full),
        }
    }

    /// The open window covers the whole screen: its size says so, or the
    /// screen has no room around a smaller one.
    pub(super) fn tool_full(&self) -> bool {
        let asked = match self.tool_window() {
            Some(Kind::DiskUsage) => self.du.as_ref().is_some_and(|p| p.full),
            Some(Kind::Monitor) => self.monitor.as_ref().is_some_and(|p| p.full),
            Some(Kind::Docker) => self.docker.as_ref().is_some_and(|p| p.full),
            Some(Kind::Services) => self.services.as_ref().is_some_and(|p| p.full),
            Some(Kind::Packages) => self.packages.as_ref().is_some_and(|p| p.full),
            Some(Kind::Cron) => self.cron.as_ref().is_some_and(|p| p.full),
            Some(Kind::Git) => self.git.as_ref().is_some_and(|p| p.full),
            Some(Kind::FailureLog) => self.faillog.as_ref().is_some_and(|p| p.full),
            None => return false,
        };
        asked || self.no_room_around()
    }

    /// The screen is too narrow or too low for a window with room around it.
    fn no_room_around(&self) -> bool {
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
                || self.git_write.form.is_some()
                || self.dialog.is_some())
    }

    /// A tool window is what the next key goes to.
    pub(super) fn tool_has_the_keys(&self) -> bool {
        self.tool_window().is_some()
            && self.dialog.is_none()
            && !self.jobwin.is_open()
            && self.cron_form.is_none()
            && self.git_write.form.is_none()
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
                if self.compare.is_some()
                    || matches!(
                        self.tool_window(),
                        Some(Kind::DiskUsage | Kind::Monitor | Kind::FailureLog)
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
        let parts = match self.tool_window() {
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
        if self.tool_log().is_some() {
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
            Kind::Git => self.handle_git_key(key),
            Kind::FailureLog => self.handle_faillog_key(key),
        }
    }

    /// The key hint of the window, `width` columns for it.
    fn tool_hint(&self, kind: Kind, width: usize) -> String {
        let km = &self.settings.keymap;
        let leader = &self.settings.leader;
        let menu = leader.keys.first().copied();
        if self.tool_log().is_some() {
            return follow_view::hint_inside(km, width, menu);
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
            Kind::Docker => crate::docker_view::hint(width, Some(leader)),
            Kind::Services => crate::services_view::hint(width, Some(leader)),
            Kind::Packages => {
                let p = self.packages.as_ref();
                let inside = p.is_some_and(PackagesPane::details);
                let several = p.is_some_and(PackagesPane::several);
                let results = p.is_some_and(PackagesPane::in_results);
                let audit = p.is_some_and(PackagesPane::in_audit);
                crate::packages_view::hint(width, menu, inside, several, results, audit)
            }
            Kind::Cron => crate::cron_view::hint(width, menu),
            Kind::Git => self
                .git
                .as_ref()
                .map_or_else(String::new, |p| p.hint(width, menu)),
            Kind::FailureLog => {
                crate::fail_view::hint(width, self.faillog.as_ref().is_some_and(|p| p.inside()))
            }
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

    pub(super) fn draw_tool_window(
        &mut self,
        frame: &mut Frame,
        kind: Kind,
        notice: &Option<String>,
    ) {
        if kind == Kind::Monitor && self.monitor_beside() {
            self.draw_monitor_beside(frame);
            return;
        }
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
        if kind == Kind::FailureLog {
            self.draw_faillog(frame, area, &hint);
            return;
        }
        let theme = &self.theme;
        match kind {
            Kind::DiskUsage => {
                if let Some(p) = self.du.as_mut() {
                    du_view::render(frame, area, p, theme, &hint);
                }
            }
            Kind::Monitor => {
                if let Some(p) = self.monitor.as_mut() {
                    // over the panels it has the keys
                    p.focused = true;
                    monitor_view::render(frame, area, p, theme, &hint);
                }
            }
            Kind::Docker => {
                if let Some(p) = self.docker.as_mut() {
                    match p.log.as_mut() {
                        Some(log) => {
                            log.colours = self.settings.log_colors;
                            follow_view::render(frame, area, log, theme, &hint);
                        }
                        None => crate::docker_view::render(frame, area, p, theme, &hint),
                    }
                }
            }
            Kind::Services => {
                if let Some(p) = self.services.as_mut() {
                    match p.log.as_mut() {
                        Some(log) => {
                            log.colours = self.settings.log_colors;
                            follow_view::render(frame, area, log, theme, &hint);
                        }
                        None => crate::services_view::render(frame, area, p, theme, &hint),
                    }
                }
            }
            Kind::Packages => {
                if let Some(p) = self.packages.as_mut() {
                    crate::packages_view::render(frame, area, p, theme, &hint);
                }
            }
            Kind::Cron => {
                if let Some(p) = self.cron.as_mut() {
                    crate::cron_view::render(frame, area, p, theme, &hint);
                }
            }
            Kind::Git => {
                if let Some(p) = self.git.as_mut() {
                    crate::git_view::render(frame, area, p, theme, &hint);
                }
            }
            Kind::FailureLog => {}
        }
    }
}
