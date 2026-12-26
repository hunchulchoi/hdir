//! The system monitor pane (Alt+M) in the app: opening it, the keys it
//! takes, the question before a process is ended and what the workers
//! answer. The pane is `monitor_view` (its ports and connections tabs are
//! `ports_view`, its network tab `netinfo_view`); the samples are `monitor`, the commands
//! `ports` and `netinfo`.

use super::*;
use crate::ports_view::{self, Outcome, Reply};
use crate::toolwin::Kind;

impl App {
    /// Alt+M: the monitor over the panels (on the tab it had last), or close
    /// it.
    pub(super) fn toggle_monitor(&mut self) {
        self.window_jump = None;
        if self.monitor.take().is_some() {
            return;
        }
        self.status = None;
        self.follow = None;
        self.du = None;
        self.docker = None;
        self.services = None;
        self.packages = None;
        self.close_cron();
        self.git = None;
        // a panel on a server: the monitor of that server, not of this computer
        let mut pane = match &self.panels[self.active].location {
            Location::Remote(session) => MonitorPane::open_remote_counted(
                Arc::clone(session),
                self.monitor_tab,
                crate::monitor_remote::REMOTE_EVERY,
                &self.list_readers,
            ),
            _ => MonitorPane::open(self.monitor_tab),
        };
        pane.full = self.tool_sizes.full(Kind::Monitor);
        self.monitor = Some(pane);
    }

    pub(super) fn handle_monitor_key(&mut self, key: KeyEvent) {
        let Some(pane) = self.monitor.as_mut() else {
            return;
        };
        let out = pane.key(key, &self.settings.keymap);
        self.monitor_tab = pane.tab();
        match out {
            Outcome::Close => {
                self.monitor = None;
                self.window_jump = None;
            }
            Outcome::Notice(msg) => self.status = Some(msg),
            Outcome::Copy(value) => self.copy_value(&value),
            Outcome::Kill { pid, name, port } => {
                self.ask_kill(pid, &name, port);
                if key.code == KeyCode::Char('!') {
                    self.guard_new_question(key.code);
                }
            }
            Outcome::Cwd(pid) => {
                let panel = self.active;
                if let Some(p) = self.monitor.as_mut()
                    && !p.start_cwd(pid, panel)
                {
                    self.status = Some(ports_view::busy().into());
                }
            }
            Outcome::None => {}
        }
    }

    /// The two-button question before a process is asked to end: a bare
    /// Enter cancels.
    pub(super) fn ask_kill(&mut self, pid: u32, name: &str, port: Option<u16>) {
        let signal = if cfg!(windows) {
            crate::i18n::t(
                "taskkill로 종료를 요청합니다",
                "Asks it to end with taskkill",
            )
        } else {
            crate::i18n::t("SIGTERM을 보냅니다", "Sends SIGTERM")
        };
        let msg = vec![
            crate::compare_view::sanitize(name),
            match port {
                Some(port) => crate::tr!("PID {pid} · 포트 {port}", "PID {pid} · port {port}"),
                None => format!("PID {pid}"),
            },
            signal.to_string(),
        ];
        self.status = None;
        let dialog = Dialog::danger_choice(
            crate::i18n::t("프로세스 종료", "End process"),
            msg,
            crate::i18n::t("종료", "End"),
            crate::i18n::t("취소", "Cancel"),
        )
        .reflow();
        self.dialog = Some((
            dialog,
            PendingAction::KillProcess {
                pid,
                name: name.to_string(),
            },
        ));
    }

    /// The question was answered "End": a worker runs the command.
    pub(super) fn run_kill(&mut self, pid: u32, name: &str) {
        if let Some(pane) = self.monitor.as_mut()
            && !pane.start_kill(pid, name)
        {
            self.status = Some(ports_view::busy().into());
        }
    }

    /// Take what the pane's workers sent; true when something changed.
    pub(super) fn tick_monitor(&mut self) -> bool {
        let Some(pane) = self.monitor.as_mut() else {
            return false;
        };
        let mut changed = pane.tick();
        let replies: Vec<Reply> = std::iter::from_fn(|| pane.take_reply()).collect();
        for reply in replies {
            changed = true;
            match reply {
                Reply::Cwd {
                    panel,
                    result: Ok(dir),
                } => self.go_to_process_dir(panel, dir),
                Reply::Cwd {
                    result: Err(why), ..
                } => {
                    self.status = Some(crate::compare_view::sanitize(&why));
                }
                Reply::Killed { pid, result } => {
                    if let Err(why) = &result {
                        self.tell_item_failure(
                            crate::i18n::t("프로세스 종료 실패", "Process not ended"),
                            &format!("PID {pid}"),
                            why,
                        );
                    }
                    self.status = Some(match result {
                        Ok(()) => crate::tr!("PID {pid}에 종료를 요청함", "Asked PID {pid} to end"),
                        Err(why) => crate::compare_view::sanitize(&why),
                    });
                    if let Some(p) = self.monitor.as_mut() {
                        p.refresh();
                    }
                }
            }
        }
        changed
    }

    /// Panel `idx` (the one that asked) goes to `dir`, and the window that
    /// covers it closes once the folder is read. A panel on a server,
    /// in an archive or in the trash view is left as it is: moving it would
    /// take it off its place.
    pub(super) fn go_to_process_dir(&mut self, idx: usize, dir: PathBuf) {
        let why = if self.panels[idx].location.is_remote() {
            Some(crate::i18n::t(
                "이 패널은 서버에 있어 이동하지 않음",
                "This panel is on a server: not moved",
            ))
        } else if self.panels[idx].location.is_archive() {
            Some(crate::i18n::t(
                "압축 파일 안에서는 이동하지 않음",
                "This panel is inside an archive: not moved",
            ))
        } else if self.trash_views[idx].is_some() {
            Some(crate::i18n::t(
                "휴지통 보기에서는 이동하지 않음",
                "This panel shows the trash: not moved",
            ))
        } else {
            None
        };
        if let Some(why) = why {
            self.status = Some(why.into());
            return;
        }
        let loading = |app: &App| app.panels[idx].loading.as_ref().map(|r| r.id);
        let before = loading(self);
        self.go_local_dir_focus(idx, dir, None);
        // nothing started: an earlier read is not this move's
        self.window_jump = loading(self)
            .filter(|id| Some(*id) != before)
            .map(|id| (crate::toolwin::Kind::Monitor, id));
        self.report_missing = Some(idx);
    }
}
