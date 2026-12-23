//! The system monitor pane (Alt+M) in the app: opening it, the keys it
//! takes, the question before a process is ended and what the workers
//! answer. The pane is `monitor_view` (its ports tab is `ports_view`); the
//! samples are `monitor`, the commands `ports`.

use super::*;
use crate::ports_view::{self, Outcome, Reply};

impl App {
    /// Full screen: asked for, or the window is too narrow for two halves.
    pub(super) fn monitor_full(&self) -> bool {
        self.monitor.as_ref().is_some_and(|p| {
            p.full || (self.term_width < ui::QUICK_VIEW_MIN_WIDTH && !self.follow_makes_way())
        })
    }

    /// The pane has the keys: full screen, or the focus is on it.
    pub(super) fn monitor_takes_keys(&self) -> bool {
        self.monitor.is_some()
            && (self.monitor_full() || self.monitor.as_ref().is_some_and(|p| p.focused))
    }

    /// Alt+M: the monitor in the other panel's place (on the tab it had
    /// last), or close it.
    pub(super) fn toggle_monitor(&mut self) {
        if self.monitor.take().is_some() {
            return;
        }
        self.status = None;
        self.follow = None;
        self.du = None;
        self.docker = None;
        self.services = None;
        self.close_cron();
        // a panel on a server: the monitor of that server, not of this computer
        let mut pane = match &self.panels[self.active].location {
            Location::Remote(session) => {
                MonitorPane::open_remote(Arc::clone(session), self.monitor_tab)
            }
            _ => MonitorPane::open(self.monitor_tab),
        };
        pane.focused = true;
        self.monitor = Some(pane);
    }

    /// While the focus is on the file panel and the pane is beside it: Tab,
    /// and the arrow towards the pane, move the focus to the pane.
    pub(super) fn monitor_focus_key(&mut self, key: &KeyEvent) -> bool {
        if self.monitor.as_ref().is_none_or(|p| p.focused) {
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
        if towards && let Some(p) = self.monitor.as_mut() {
            p.focused = true;
        }
        towards
    }

    pub(super) fn handle_monitor_key(&mut self, key: KeyEvent) {
        let Some(pane) = self.monitor.as_mut() else {
            return;
        };
        let out = pane.key(key, &self.settings.keymap);
        self.monitor_tab = pane.tab();
        match out {
            Outcome::Close => self.monitor = None,
            Outcome::Unfocus => {
                pane.focused = false;
                pane.full = false;
            }
            Outcome::Notice(msg) => self.status = Some(msg),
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
        );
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
                } => {
                    if let Some(p) = self.monitor.as_mut() {
                        p.focused = false;
                        p.full = false;
                    }
                    self.go_to_process_dir(panel, dir);
                }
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

    /// Panel `idx` (the one that asked) goes to `dir`. A panel on a server,
    /// in an archive or in the trash view is left as it is: moving it would
    /// take it off its place.
    fn go_to_process_dir(&mut self, idx: usize, dir: PathBuf) {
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
        self.go_local_dir_focus(idx, dir, None);
        self.report_missing = Some(idx);
    }
}
