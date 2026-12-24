//! The scheduled jobs pane in the app (HDIR-326): opening it for the active
//! panel's host, the keys it and its form take, the question before a
//! delete, and what a write came to. The pane is `cron_view`, the parsing
//! `cron`, running `crontab` `cron_run`.

use super::docker_glue::no_docker_by_env;
use super::*;
use crate::cron_run::{LocalRunner, RemoteRunner, Runner, Unavailable};
use crate::cron_view::{self, Change, DeleteAsk, Done, FormEvent, Outcome};
use crate::i18n::t;

/// What a new app uses for this computer's cron: the real `crontab`, except
/// in a test build, where nothing may start it (as with `HDIR_NO_CRON`).
pub(super) fn default_local() -> Option<Arc<dyn Runner>> {
    if cfg!(test) || no_docker_by_env(std::env::var_os("HDIR_NO_CRON").as_deref()) {
        Some(Arc::new(Unavailable))
    } else {
        None
    }
}

/// Where the crontabs that are replaced go. None in a test build: a test
/// brings its own folder.
pub(super) fn default_backups() -> Option<PathBuf> {
    if cfg!(test) {
        return None;
    }
    let dir = dirs::cache_dir()?.join(crate::APP_NAME).join("cron-backup");
    #[cfg(unix)]
    {
        use crate::cron_run::{backups_dir, home_of, owners_along};
        // SAFETY: geteuid has no preconditions and cannot fail.
        let euid = unsafe { libc::geteuid() };
        let owners = owners_along(&dir, dirs::home_dir().as_deref());
        backups_dir(dir, || home_of(euid), euid, &owners)
    }
    #[cfg(not(unix))]
    Some(dir)
}

impl App {
    /// The pane is on screen: it hides while a log follow has its place.
    fn cron_visible(&self) -> bool {
        self.cron.is_some() && self.follow.is_none()
    }

    /// Full screen: asked for, or the window is too narrow for two halves.
    pub(super) fn cron_full(&self) -> bool {
        self.cron_visible()
            && self
                .cron
                .as_ref()
                .is_some_and(|p| p.full || (self.no_side() && !self.follow_makes_way()))
    }

    /// The pane has the keys: full screen, or the focus is on it.
    pub(super) fn cron_takes_keys(&self) -> bool {
        self.cron_visible() && (self.cron_full() || self.cron.as_ref().is_some_and(|p| p.focused))
    }

    pub(super) fn close_cron(&mut self) {
        if let Some(write) = self.cron.take().and_then(|mut p| p.take_write()) {
            self.cron_orphans.push(write);
        }
        self.cron_form = None;
    }

    /// A write whose end the app has not been told yet, the pane open or not.
    pub(super) fn cron_writing(&self) -> bool {
        self.cron.as_ref().is_some_and(CronPane::busy) || !self.cron_orphans.is_empty()
    }

    /// The pane in the other panel's place (on the active panel's host), or
    /// close it.
    pub(super) fn toggle_cron(&mut self) {
        if self.cron.is_some() {
            self.close_cron();
            return;
        }
        let runner: Arc<dyn Runner> = match &self.panels[self.active].location {
            Location::Remote(session) => {
                if !session.is_alive() {
                    self.status = Some(disconnected_msg().into());
                    return;
                }
                Arc::new(RemoteRunner {
                    session: Arc::clone(session),
                })
            }
            _ => self
                .cron_local
                .clone()
                .unwrap_or_else(|| Arc::new(LocalRunner::system_one())),
        };
        self.status = None;
        self.follow = None;
        self.du = None;
        self.monitor = None;
        self.docker = None;
        self.services = None;
        self.git = None;
        let mut pane = CronPane::open(runner, self.cron_backups.clone());
        pane.focused = true;
        self.cron = Some(pane);
    }

    /// While the focus is on the file panel and the pane is beside it: Tab,
    /// and the arrow towards the pane, move the focus to the pane.
    pub(super) fn cron_focus_key(&mut self, key: &KeyEvent) -> bool {
        if !self.cron_visible() || self.cron.as_ref().is_none_or(|p| p.focused) {
            return false;
        }
        let ctx = if self.trash_views[self.active].is_some() {
            Context::Trash
        } else {
            Context::Panel
        };
        let towards = match self.settings.keymap.lookup(ctx, key) {
            Some(Action::SwitchPanel) => true,
            Some(Action::FocusRight) => self.active == 0,
            Some(Action::FocusLeft) => self.active == 1,
            _ => false,
        };
        if towards && let Some(p) = self.cron.as_mut() {
            p.focused = true;
        }
        towards
    }

    pub(super) fn handle_cron_key(&mut self, key: KeyEvent) {
        if self.settings.keymap.lookup(Context::Panel, &key).is_none()
            && self.open_leader(&key, Context::Cron)
        {
            return;
        }
        let Some(pane) = self.cron.as_mut() else {
            return;
        };
        let out = pane.key(key, &self.settings.keymap);
        self.cron_outcome(out);
    }

    /// An entry of the pane's leader menu: its action, or its F key.
    pub(super) fn cron_command(&mut self, cmd: crate::leader::Cmd) {
        use crate::leader::Cmd;
        let Some(pane) = self.cron.as_mut() else {
            return;
        };
        let out = match cmd {
            Cmd::Action(a) => pane.act(a),
            Cmd::Key(n) => pane.key(
                KeyEvent::new(KeyCode::F(n), KeyModifiers::NONE),
                &self.settings.keymap,
            ),
            _ => return,
        };
        self.cron_outcome(out);
    }

    fn cron_outcome(&mut self, out: Outcome) {
        match out {
            Outcome::None => {}
            Outcome::Close => self.close_cron(),
            Outcome::Unfocus => {
                if let Some(pane) = self.cron.as_mut() {
                    pane.focused = false;
                    pane.full = false;
                }
            }
            Outcome::Notice(msg) => self.status = Some(crate::compare_view::sanitize(&msg)),
            Outcome::Form(form) => {
                self.status = None;
                self.cron_form = Some(*form);
            }
            Outcome::AskDelete(ask) => self.ask_cron_delete(*ask),
            Outcome::Write(change) => self.run_cron_write(*change),
        }
    }

    /// Red, and a bare Enter cancels.
    fn ask_cron_delete(&mut self, ask: DeleteAsk) {
        let dialog = Dialog::danger_choice(
            t("예약 작업 삭제", "Delete job"),
            ask.message,
            t("삭제", "Delete"),
            t("취소", "Cancel"),
        );
        self.status = None;
        self.dialog = Some((dialog, PendingAction::CronDelete(Box::new(ask.change))));
    }

    /// A worker writes `change`.
    pub(super) fn run_cron_write(&mut self, change: Change) {
        if let Some(pane) = self.cron.as_mut()
            && !pane.start_write(change)
        {
            self.status = Some(cron_view::busy().into());
        }
    }

    pub(super) fn handle_cron_form_key(&mut self, key: KeyEvent) {
        // an Enter that was pasted does not save
        if self.burst
            && key.code == KeyCode::Enter
            && self.cron_form.as_ref().is_some_and(|f| f.on_last_field())
        {
            return;
        }
        let Some(form) = self.cron_form.as_mut() else {
            return;
        };
        match form.key(key) {
            FormEvent::None => {}
            FormEvent::Cancel => self.cron_form = None,
            FormEvent::Save => match form.change() {
                Err(why) => form.error = Some(why),
                Ok(change) if change.unchanged() => {
                    self.cron_form = None;
                    self.status = Some(t("바뀐 것이 없음", "Nothing changed").into());
                }
                Ok(change) => {
                    if self.cron.as_mut().is_some_and(|p| p.start_write(change)) {
                        form.saving = true;
                        form.error = None;
                    } else {
                        form.error = Some(cron_view::busy().into());
                    }
                }
            },
        }
    }

    /// Take what the workers sent, the pane's and those of closed panes;
    /// true when something changed.
    pub(super) fn tick_cron(&mut self) -> bool {
        let orphaned = self.tick_cron_orphans();
        let Some(pane) = self.cron.as_mut() else {
            return orphaned;
        };
        let mut changed = pane.tick() || orphaned;
        if let Some(done) = pane.take_done() {
            changed = true;
            self.cron_done(done);
        }
        changed
    }

    /// Writes that outlived their pane. A pane opened since may have read the
    /// crontab before the write ended, so it reads again; its form is not
    /// this write's.
    fn tick_cron_orphans(&mut self) -> bool {
        let mut ended = Vec::new();
        self.cron_orphans.retain(|write| match write.poll() {
            Some(done) => {
                ended.push(done);
                false
            }
            None => true,
        });
        let changed = !ended.is_empty();
        for done in ended {
            self.tell_cron(&done);
            if let Some(pane) = self.cron.as_mut() {
                pane.reload();
            }
        }
        changed
    }

    /// What the pane's own write came to: the form, if it asked for it, keeps
    /// what was typed after a failure.
    fn cron_done(&mut self, done: Done) {
        if !self.cron_form.as_ref().is_some_and(|f| f.saving) {
            self.tell_cron(&done);
            return;
        }
        let text = done.text();
        match &done.result {
            Ok(_) => self.cron_form = None,
            Err(_) => {
                if let Some(form) = self.cron_form.as_mut() {
                    form.saving = false;
                    form.error = Some(text.clone());
                }
            }
        }
        self.status = Some(text);
    }

    /// The status line, and for a failure the failure window.
    fn tell_cron(&mut self, done: &Done) {
        if let Err(why) = &done.result {
            self.tell_item_failure(
                t("예약 작업 저장 실패", "Job not saved"),
                &crate::compare_view::sanitize(&done.label),
                &crate::compare_view::sanitize(&why.message()),
            );
        }
        self.status = Some(done.text());
    }

    /// Where the pane is drawn this frame: full screen, the half beside the
    /// panel, or nowhere; and its key hint.
    pub(super) fn cron_layout(
        &self,
        area: ratatui::layout::Rect,
        notice: &Option<String>,
    ) -> (bool, Option<ratatui::layout::Rect>, String) {
        let full = self.cron_full();
        let rect = (self.cron_visible() && !full && !(self.no_side() && self.follow_makes_way()))
            .then(|| ui::follow_area(self.mode, area, self.active));
        let width = rect.unwrap_or(area).width.saturating_sub(3);
        let menu = self.settings.leader.keys.first().copied();
        let hint = cron_view::hint(width.into(), menu);
        // full screen covers the status bar: what a write came to (and a
        // waiting question) goes in front of the keys
        let said = self
            .status_with_notice(self.status.as_deref())
            .or_else(|| notice.clone());
        let hint = match said {
            Some(said) if full => format!("{said} · {hint}"),
            _ => hint,
        };
        (full, rect, hint)
    }
}
