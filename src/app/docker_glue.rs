//! The Docker pane in the app (HDIR-197): opening it for the active panel's
//! host, the keys it takes, the question before an action, the logs in the
//! follow pane and the shell on the terminal. The pane is `docker_view`, the
//! commands `docker`, running them `docker_run`, the logs `docker_logs`.

use super::*;
use crate::docker::{self, Op};
use crate::docker_run::{LocalTransport, RemoteTransport, Transport};
use crate::docker_view::{self, Outcome, Reply};
use crate::i18n::t;

/// What a new app uses for this computer's docker: the real CLI, except in
/// a test build, where nothing may start the real one.
///
/// `cfg!(test)` is the unit tests of this crate only. The integration tests
/// in `tests/` and anything else that must not reach docker set
/// `HDIR_NO_DOCKER` (any non-empty value).
pub(super) fn default_local() -> Option<Arc<dyn Transport>> {
    if cfg!(test) || no_docker_by_env(std::env::var_os("HDIR_NO_DOCKER").as_deref()) {
        Some(Arc::new(crate::docker_run::Unavailable))
    } else {
        None
    }
}

/// `HDIR_NO_DOCKER`: set and not empty.
pub(super) fn no_docker_by_env(v: Option<&std::ffi::OsStr>) -> bool {
    v.is_some_and(|v| !v.is_empty())
}

/// ` @host` for a dialog line: the host made safe to draw.
pub(super) fn host_suffix(host: Option<String>) -> String {
    host.map(|h| format!(" @{}", crate::compare_view::sanitize(&h)))
        .unwrap_or_default()
}

impl App {
    /// The pane is on screen: it hides while a log follow (the logs of one
    /// of its containers) has its place.
    fn docker_visible(&self) -> bool {
        self.docker.is_some() && self.follow.is_none()
    }

    /// Full screen: asked for, or the window is too narrow for two halves.
    pub(super) fn docker_full(&self) -> bool {
        self.docker_visible()
            && self.docker.as_ref().is_some_and(|p| {
                p.full || (self.term_width < ui::QUICK_VIEW_MIN_WIDTH && !self.follow_makes_way())
            })
    }

    /// The pane has the keys: full screen, or the focus is on it.
    pub(super) fn docker_takes_keys(&self) -> bool {
        self.docker_visible()
            && (self.docker_full() || self.docker.as_ref().is_some_and(|p| p.focused))
    }

    /// The pane in the other panel's place (on the active panel's host), or
    /// close it (and the logs that hide it).
    pub(super) fn toggle_docker(&mut self) {
        if self.docker.take().is_some() {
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
                    &self.settings.docker,
                    crate::platform::remote_bytes(cwd.as_os_str()).into_owned(),
                ))
            }
            _ => self
                .docker_local
                .clone()
                .unwrap_or_else(|| Arc::new(LocalTransport::system(self.settings.docker.clone()))),
        };
        self.status = None;
        self.follow = None;
        self.du = None;
        self.monitor = None;
        self.services = None;
        self.close_cron();
        let mut pane = DockerPane::open(transport);
        pane.focused = true;
        self.docker = Some(pane);
    }

    /// While the focus is on the file panel and the pane is beside it: Tab,
    /// and the arrow towards the pane, move the focus to the pane.
    pub(super) fn docker_focus_key(&mut self, key: &KeyEvent) -> bool {
        if !self.docker_visible() || self.docker.as_ref().is_none_or(|p| p.focused) {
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
        if towards && let Some(p) = self.docker.as_mut() {
            p.focused = true;
        }
        towards
    }

    pub(super) fn handle_docker_key(&mut self, key: KeyEvent) {
        // `\` is text only in the filter being typed
        if self.settings.keymap.lookup(Context::Panel, &key).is_none()
            && !self.docker.as_ref().is_some_and(DockerPane::typing)
            && self.open_leader(&key, Context::Docker)
        {
            return;
        }
        let Some(pane) = self.docker.as_mut() else {
            return;
        };
        let out = pane.key(key, &self.settings.keymap);
        self.docker_outcome(out);
    }

    /// An entry of the pane's leader menu: its action, or its F key.
    pub(super) fn docker_command(&mut self, cmd: crate::leader::Cmd) {
        use crate::leader::Cmd;
        let Some(pane) = self.docker.as_mut() else {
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
        self.docker_outcome(out);
    }

    fn docker_outcome(&mut self, out: Outcome) {
        match out {
            Outcome::Close => self.docker = None,
            Outcome::Unfocus => {
                if let Some(pane) = self.docker.as_mut() {
                    pane.focused = false;
                    pane.full = false;
                }
            }
            Outcome::Notice(msg) => self.status = Some(msg),
            Outcome::Logs { id, name } => self.open_docker_logs(&id, &name),
            Outcome::Exec { id, name } => self.open_docker_shell(&id, &name),
            Outcome::Ask {
                op,
                id,
                name,
                image,
                live,
            } => self.ask_docker(op, id, name, &image, live),
            Outcome::None => {}
        }
    }

    /// The question before an action. Stop, restart and remove are red and
    /// a bare Enter cancels; a remove of a container that runs says that it
    /// is forced (`rm -f`).
    fn ask_docker(&mut self, op: Op, id: String, name: String, image: &str, live: bool) {
        let host = host_suffix(self.docker.as_ref().and_then(DockerPane::host));
        let (title, label, detail) = match op {
            Op::Start => (
                t("컨테이너 시작", "Start container"),
                t("시작", "Start"),
                "docker start",
            ),
            Op::Stop => (
                t("컨테이너 중지", "Stop container"),
                t("중지", "Stop"),
                t(
                    "SIGTERM을 보내고 10초 뒤에도 안 끝나면 강제 종료",
                    "docker stop: SIGTERM, then SIGKILL after 10 s",
                ),
            ),
            Op::Restart => (
                t("컨테이너 재시작", "Restart container"),
                t("재시작", "Restart"),
                "docker restart",
            ),
            Op::Remove => (
                t("컨테이너 삭제", "Remove container"),
                t("삭제", "Remove"),
                "docker rm",
            ),
            Op::RemoveForce => (
                t(
                    "실행 중인 컨테이너 강제 삭제",
                    "Force-remove a running container",
                ),
                t("강제 삭제", "Force remove"),
                t(
                    "실행 중임: docker rm -f로 멈추고 삭제",
                    "It is running: docker rm -f stops and removes it",
                ),
            ),
        };
        let _ = live;
        let msg = vec![
            format!("{}{host}", crate::compare_view::sanitize(&name)),
            crate::compare_view::sanitize(image),
            detail.to_string(),
        ];
        let cancel = t("취소", "Cancel");
        let dialog = if op == Op::Start {
            Dialog::choice(title, msg, vec![label.to_string(), cancel.to_string()])
        } else {
            Dialog::danger_choice(title, msg, label, cancel)
        };
        self.status = None;
        self.dialog = Some((dialog, PendingAction::DockerOp { op, id, name }));
    }

    /// The question was answered yes: a worker runs the command.
    pub(super) fn run_docker_op(&mut self, op: Op, id: &str, name: &str) {
        if let Some(pane) = self.docker.as_mut()
            && !pane.start_op(op, id, name)
        {
            self.status = Some(docker_view::busy().into());
        }
    }

    /// Take what the pane's workers sent; true when something changed.
    pub(super) fn tick_docker(&mut self) -> bool {
        // behind the logs nothing is shown: over ssh each ask is a session
        let hidden = self.follow.is_some();
        let Some(pane) = self.docker.as_mut() else {
            return false;
        };
        pane.set_paused(hidden);
        let mut changed = pane.tick();
        let replies: Vec<_> = std::iter::from_fn(|| pane.take_reply()).collect();
        for reply in replies {
            changed = true;
            if let Err(why) = &reply.result {
                let title = t("Docker 작업 실패", "Docker action failed");
                let verb = match reply.op {
                    Op::Start => "start",
                    Op::Stop => "stop",
                    Op::Restart => "restart",
                    Op::Remove => "rm",
                    Op::RemoveForce => "rm -f",
                };
                let what = format!("{verb} {}", reply.name);
                self.tell_item_failure(title, &what, why);
            }
            self.status = Some(reply_text(reply));
        }
        changed
    }

    /// `docker logs -f` of the container, in the follow pane that takes the
    /// pane's place until it is closed.
    fn open_docker_logs(&mut self, id: &str, name: &str) {
        let Some(pane) = self.docker.as_ref() else {
            return;
        };
        match crate::docker_logs::spawn(pane.transport(), id) {
            Ok(follower) => {
                let title = format!("docker logs {}", name.replace(['/', '\\'], "_"));
                let mut follow = FollowPane::with_follower(PathBuf::from(title), follower);
                follow.focused = true;
                self.status = None;
                self.follow = Some(follow);
            }
            Err(why) => self.status = Some(why),
        }
    }

    /// A shell in the container on the terminal, like the monitor launch:
    /// the main loop suspends the screen and runs the argv.
    fn open_docker_shell(&mut self, id: &str, name: &str) {
        let Some(pane) = self.docker.as_ref() else {
            return;
        };
        let transport = pane.transport();
        let args = match docker::exec_args(id) {
            Ok(a) => a,
            Err(why) => {
                self.status = Some(why);
                return;
            }
        };
        match transport.tty_argv(&args) {
            Ok(argv) => {
                // a server's own folder is in the argv
                let cwd = if transport.host().is_some() {
                    PathBuf::from(".")
                } else {
                    // not the active panel's folder: focus may be on a
                    // server's panel by now
                    std::env::home_dir().unwrap_or_else(|| PathBuf::from("/"))
                };
                let clean = crate::compare_view::sanitize(name);
                self.pending_monitor = Some(MonitorJob {
                    argv,
                    cwd,
                    done: Some(crate::tr!("셸 종료: {clean}", "Shell closed: {clean}")),
                    label: clean,
                    ..Default::default()
                });
            }
            Err(e) => {
                self.status = Some(e.message(transport.asked_program().as_deref()));
            }
        }
    }

    /// Where the pane is drawn this frame: full screen, the half beside the
    /// panel, or nowhere (a log follow has the place); and its key hint.
    pub(super) fn docker_layout(
        &self,
        area: ratatui::layout::Rect,
        notice: &Option<String>,
    ) -> (bool, Option<ratatui::layout::Rect>, String) {
        let full = self.docker_full();
        let rect = (self.docker_visible()
            && !full
            && !(self.term_width < ui::QUICK_VIEW_MIN_WIDTH && self.follow_makes_way()))
        .then(|| ui::follow_area(self.mode, area, self.active));
        let width = rect.unwrap_or(area).width.saturating_sub(3);
        let menu = self.settings.leader.keys.first().copied();
        let hint = docker_view::hint(&self.settings.keymap, width.into(), menu);
        let hint = match (notice, full) {
            (Some(n), true) => format!("{n} · {hint}"),
            _ => hint,
        };
        (full, rect, hint)
    }
}

/// The status line for what an action answered.
fn reply_text(reply: Reply) -> String {
    let name = crate::compare_view::sanitize(&reply.name);
    match reply.result {
        Err(why) => crate::compare_view::sanitize(&why),
        Ok(_) => match reply.op {
            Op::Start => crate::tr!("컨테이너 {name} 시작함", "Started container {name}"),
            Op::Stop => crate::tr!("컨테이너 {name} 중지함", "Stopped container {name}"),
            Op::Restart => crate::tr!("컨테이너 {name} 재시작함", "Restarted container {name}"),
            Op::Remove | Op::RemoveForce => {
                crate::tr!("컨테이너 {name} 삭제함", "Removed container {name}")
            }
        },
    }
}
