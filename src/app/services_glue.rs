//! The Services pane in the app (HDIR-198): opening it for the active
//! panel's host, the keys it takes, the question before an action, the
//! journal in the follow pane and `sudo` on the terminal. The pane is
//! `services_view`, the commands `services`, running them `services_run`,
//! the journal `services_logs`.

use super::docker_glue::{host_suffix, no_docker_by_env};
use super::*;
use crate::i18n::t;
use crate::services::{Op, Scope};
use crate::services_run::{Answer, LocalTransport, RemoteTransport, Transport};
use crate::services_view::{self, Outcome, Reply};

/// What a new app uses for this computer's systemd: the real CLI, except in
/// a test build, where nothing may start the real one.
///
/// `cfg!(test)` is the unit tests of this crate only. The integration tests
/// in `tests/` and anything else that must not reach systemd set
/// `HDIR_NO_SERVICES` (any non-empty value).
pub(super) fn default_local() -> Option<Arc<dyn Transport>> {
    if cfg!(test) || no_docker_by_env(std::env::var_os("HDIR_NO_SERVICES").as_deref()) {
        Some(Arc::new(crate::services_run::Unavailable))
    } else {
        None
    }
}

impl App {
    /// The pane is on screen: it hides while a journal follow has its place.
    fn services_visible(&self) -> bool {
        self.services.is_some() && self.follow.is_none()
    }

    /// Full screen: asked for, or the window is too narrow for two halves.
    pub(super) fn services_full(&self) -> bool {
        self.services_visible()
            && self.services.as_ref().is_some_and(|p| {
                p.full || (self.term_width < ui::QUICK_VIEW_MIN_WIDTH && !self.follow_makes_way())
            })
    }

    /// The pane has the keys: full screen, or the focus is on it.
    pub(super) fn services_takes_keys(&self) -> bool {
        self.services_visible()
            && (self.services_full() || self.services.as_ref().is_some_and(|p| p.focused))
    }

    /// The pane in the other panel's place (on the active panel's host), or
    /// close it (and the journal that hides it).
    pub(super) fn toggle_services(&mut self) {
        if self.services.take().is_some() {
            self.follow = None;
            return;
        }
        let transport: Arc<dyn Transport> = match &self.panels[self.active].location {
            Location::Remote(session) => {
                if !session.is_alive() {
                    self.status = Some(disconnected_msg().into());
                    return;
                }
                let cwd = self.active_panel().cwd.clone();
                Arc::new(RemoteTransport::new(
                    Arc::clone(session),
                    crate::platform::remote_bytes(cwd.as_os_str()).into_owned(),
                ))
            }
            _ => self
                .services_local
                .clone()
                .unwrap_or_else(|| Arc::new(LocalTransport::system())),
        };
        self.status = None;
        self.follow = None;
        self.du = None;
        self.monitor = None;
        self.docker = None;
        self.close_cron();
        let mut pane = ServicesPane::open(transport, self.settings.services.scope);
        pane.focused = true;
        self.services = Some(pane);
    }

    /// While the focus is on the file panel and the pane is beside it: Tab,
    /// and the arrow towards the pane, move the focus to the pane.
    pub(super) fn services_focus_key(&mut self, key: &KeyEvent) -> bool {
        if !self.services_visible() || self.services.as_ref().is_none_or(|p| p.focused) {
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
        if towards && let Some(p) = self.services.as_mut() {
            p.focused = true;
        }
        towards
    }

    pub(super) fn handle_services_key(&mut self, key: KeyEvent) {
        // `\` is text only in the filter being typed
        if self.settings.keymap.lookup(Context::Panel, &key).is_none()
            && !self.services.as_ref().is_some_and(ServicesPane::typing)
            && self.open_leader(&key, Context::Services)
        {
            return;
        }
        let Some(pane) = self.services.as_mut() else {
            return;
        };
        let out = pane.key(key, &self.settings.keymap);
        self.services_outcome(out);
    }

    /// An entry of the pane's leader menu: its action, or its F key.
    pub(super) fn services_command(&mut self, cmd: crate::leader::Cmd) {
        use crate::leader::Cmd;
        let Some(pane) = self.services.as_mut() else {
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
        self.services_outcome(out);
    }

    fn services_outcome(&mut self, out: Outcome) {
        match out {
            Outcome::Close => self.services = None,
            Outcome::Unfocus => {
                if let Some(pane) = self.services.as_mut() {
                    pane.focused = false;
                    pane.full = false;
                }
            }
            Outcome::Notice(msg) => self.status = Some(msg),
            Outcome::Logs { unit, scope } => self.open_services_logs(scope, &unit),
            Outcome::Ask {
                op,
                scope,
                unit,
                description,
            } => self.ask_services(op, scope, unit, &description),
            Outcome::None => {}
        }
    }

    /// The question before an action. Stop and restart are red and a bare
    /// Enter cancels; a system unit says that it needs root.
    fn ask_services(&mut self, op: Op, scope: Scope, unit: String, description: &str) {
        let host = host_suffix(self.services.as_ref().and_then(ServicesPane::host));
        let (title, label) = match op {
            Op::Start => (t("서비스 시작", "Start service"), t("시작", "Start")),
            Op::Stop => (t("서비스 중지", "Stop service"), t("중지", "Stop")),
            Op::Restart => (
                t("서비스 재시작", "Restart service"),
                t("재시작", "Restart"),
            ),
        };
        let word = op.word();
        let how = match scope {
            Scope::User => format!("systemctl --user {word}"),
            Scope::System => crate::tr!(
                "systemctl {word} (root가 아니면 터미널에서 sudo)",
                "systemctl {word} (sudo on the terminal unless root)"
            ),
        };
        let msg = vec![
            format!("{}{host}", crate::compare_view::sanitize(&unit)),
            crate::compare_view::sanitize(description),
            how,
        ];
        let cancel = t("취소", "Cancel");
        let dialog = if op == Op::Start {
            Dialog::choice(title, msg, vec![label.to_string(), cancel.to_string()])
        } else {
            Dialog::danger_choice(title, msg, label, cancel)
        };
        self.status = None;
        self.dialog = Some((dialog, PendingAction::ServiceOp { op, scope, unit }));
    }

    /// The question was answered yes: a worker runs the command.
    pub(super) fn run_services_op(&mut self, op: Op, scope: Scope, unit: &str) {
        if let Some(pane) = self.services.as_mut()
            && !pane.start_op(op, scope, unit)
        {
            self.status = Some(services_view::busy().into());
        }
    }

    /// Take what the pane's workers sent; true when something changed.
    pub(super) fn tick_services(&mut self) -> bool {
        // behind the journal nothing is shown: over ssh each ask is a session
        let hidden = self.follow.is_some();
        let Some(pane) = self.services.as_mut() else {
            return false;
        };
        pane.set_paused(hidden);
        let mut changed = pane.tick();
        // the terminal job (a `sudo`) is over: what it did is on the list
        if pane.refresh_after_terminal && self.pending_monitor.is_none() {
            pane.refresh_after_terminal = false;
            pane.refresh();
            changed = true;
        }
        let mut replies = Vec::new();
        while let Some(reply) = pane.take_reply() {
            changed = true;
            replies.push(reply);
        }
        for reply in replies {
            self.services_reply(reply);
        }
        changed
    }

    /// What an action answered: a message, or `sudo` on the terminal.
    fn services_reply(&mut self, reply: Reply) {
        match &reply.result {
            Ok(Answer::NeedsTerminal(args)) => self.open_services_sudo(&reply.unit, args),
            result => {
                if let Err(why) = result {
                    let unit = crate::compare_view::sanitize(&reply.unit);
                    let host = host_suffix(self.services.as_ref().and_then(ServicesPane::host));
                    let title = match reply.op {
                        Op::Start => t("서비스 시작 실패", "Service not started"),
                        Op::Stop => t("서비스 중지 실패", "Service not stopped"),
                        Op::Restart => t("서비스 재시작 실패", "Service not restarted"),
                    };
                    self.tell_item_failure(title, &format!("{unit}{host}"), why);
                }
                self.status = Some(reply_text(&reply));
            }
        }
    }

    /// `journalctl -f` of the unit, in the follow pane that takes the pane's
    /// place until it is closed.
    fn open_services_logs(&mut self, scope: Scope, unit: &str) {
        let Some(pane) = self.services.as_ref() else {
            return;
        };
        match crate::services_logs::spawn(pane.transport(), scope, unit) {
            Ok(follower) => {
                let title = format!("journalctl {}", unit.replace(['/', '\\'], "_"));
                let mut follow = FollowPane::with_follower(PathBuf::from(title), follower);
                follow.focused = true;
                self.status = None;
                self.follow = Some(follow);
            }
            Err(why) => self.status = Some(why),
        }
    }

    /// `sudo systemctl ...` on the terminal, like the monitor launch: the
    /// main loop suspends the screen and runs the argv, so that sudo can ask
    /// for a password. The list is asked again once it is over.
    fn open_services_sudo(&mut self, unit: &str, args: &[String]) {
        let Some(pane) = self.services.as_mut() else {
            return;
        };
        let transport = pane.transport();
        match transport.tty_argv(args) {
            Ok(argv) => {
                pane.refresh_after_terminal = true;
                // a server's own folder is in the argv
                let cwd = if transport.host().is_some() {
                    PathBuf::from(".")
                } else {
                    // not the active panel's folder: focus may be on a
                    // server's panel by now
                    std::env::home_dir().unwrap_or_else(|| PathBuf::from("/"))
                };
                let clean = crate::compare_view::sanitize(unit);
                let word = args.get(2).map_or("", String::as_str);
                self.pending_monitor = Some(MonitorJob {
                    argv,
                    cwd,
                    done: Some(crate::tr!(
                        "sudo systemctl {word} 끝남: {clean}",
                        "sudo systemctl {word} finished: {clean}"
                    )),
                    label: clean,
                    action: true,
                    ..Default::default()
                });
            }
            Err(why) => self.status = Some(why),
        }
    }

    /// Where the pane is drawn this frame: full screen, the half beside the
    /// panel, or nowhere (a journal follow has the place); and its key hint.
    pub(super) fn services_layout(
        &self,
        area: ratatui::layout::Rect,
        notice: &Option<String>,
    ) -> (bool, Option<ratatui::layout::Rect>, String) {
        let full = self.services_full();
        let rect = (self.services_visible()
            && !full
            && !(self.term_width < ui::QUICK_VIEW_MIN_WIDTH && self.follow_makes_way()))
        .then(|| ui::follow_area(self.mode, area, self.active));
        let width = rect.unwrap_or(area).width.saturating_sub(3);
        let menu = self.settings.leader.keys.first().copied();
        let hint = services_view::hint(&self.settings.keymap, width.into(), menu);
        let hint = match (notice, full) {
            (Some(n), true) => format!("{n} · {hint}"),
            _ => hint,
        };
        (full, rect, hint)
    }
}

/// The status line for what an action answered.
fn reply_text(reply: &Reply) -> String {
    let unit = crate::compare_view::sanitize(&reply.unit);
    match &reply.result {
        Err(why) => crate::compare_view::sanitize(why),
        Ok(_) => match reply.op {
            Op::Start => crate::tr!("{unit} 시작함", "Started {unit}"),
            Op::Stop => crate::tr!("{unit} 중지함", "Stopped {unit}"),
            Op::Restart => crate::tr!("{unit} 재시작함", "Restarted {unit}"),
        },
    }
}
