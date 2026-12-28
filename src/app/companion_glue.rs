//! Companion tools window in the app (`HDIR-456`): opening beside files on
//! local panels, probing tools on a worker thread, launching installed TUI
//! tools (`lazygit` / `lazydocker`) with full executable path + working
//! directory, and delegating missing tool installs to the packages window's
//! confirmation and terminal pipeline.

use super::*;
use crate::assoc::Plan;
use crate::companion_view::{CompanionPane, LaunchContext, Outcome, PendingLaunch};
use crate::git_run::Reader;
use crate::i18n::t;
use crate::packages_run::{LocalRunner, Runner};
use crate::toolwin::Kind;

impl App {
    pub(super) fn close_companion(&mut self) {
        self.companion = None;
    }

    pub(super) fn reload_companion(&mut self) {
        if let Some(pane) = self.companion.as_mut() {
            pane.set_offline(self.settings.offline);
            pane.reload();
        }
    }

    /// Apply updated `[[programs]]` and `offline_mode` after a config reload,
    /// preserving the cursor on the same item name.
    pub(super) fn sync_companion_settings(&mut self) {
        let programs = self.settings.programs.clone();
        let offline = self.settings.offline;
        if let Some(pane) = self.companion.as_mut() {
            pane.set_offline(offline);
            pane.set_user_programs(programs);
        }
    }

    /// Open the companion tools window beside the files, focus it, or close it.
    pub(super) fn toggle_companion(&mut self) {
        if self.tool_toggles(Kind::Companion) {
            return;
        }
        if let Some(why) = self.why_not(Context::Panel, Action::CompanionTools) {
            self.status = Some(why);
            return;
        }
        let runner: Arc<dyn Runner> = self
            .companion_local
            .clone()
            .or_else(|| self.packages_local.clone())
            .unwrap_or_else(|| Arc::new(LocalRunner::system()));
        let git_reader = Arc::clone(
            self.git_reader
                .get_or_insert_with(|| Arc::new(Reader::system())),
        );
        let config_dir = self.config_dir.clone();
        let offline = self.settings.offline;
        let user_programs = self.settings.programs.clone();
        self.companion_serial = self.companion_serial.wrapping_add(1).max(1);
        let serial = self.companion_serial;
        self.status = None;
        self.close_tools();
        self.companion = Some(CompanionPane::open(
            serial,
            runner,
            git_reader,
            config_dir,
            offline,
            user_programs,
        ));
        self.tool_opened(Kind::Companion);
    }

    fn companion_launch_context(&self) -> LaunchContext {
        let panel = self.active_panel();
        if panel.location.is_remote() {
            return LaunchContext {
                refusal: Some(
                    t(
                        "원격 패널에서는 실행할 수 없음",
                        "Cannot run on a remote panel",
                    )
                    .into(),
                ),
                ..LaunchContext::default()
            };
        }
        if matches!(panel.location, Location::Archive { .. }) {
            return LaunchContext {
                refusal: Some(
                    t(
                        "압축 파일 안에서는 실행할 수 없음 (폴더로 나온 뒤 실행하세요)",
                        "Cannot run inside an archive (leave the archive first)",
                    )
                    .into(),
                ),
                ..LaunchContext::default()
            };
        }
        if self.trash_views[self.active].is_some() {
            return LaunchContext {
                refusal: Some(
                    t(
                        "휴지통 보기에서는 실행할 수 없음",
                        "Cannot run in the trash view",
                    )
                    .into(),
                ),
                ..LaunchContext::default()
            };
        }
        if panel.is_list() {
            return LaunchContext {
                refusal: Some(
                    t(
                        "찾은 목록에서는 실행할 수 없음 (실제 폴더에서 실행하세요)",
                        "Cannot run in search results (open a real folder first)",
                    )
                    .into(),
                ),
                ..LaunchContext::default()
            };
        }
        let cursor_path = panel
            .current()
            .filter(|e| e.kind != crate::panel::EntryKind::Parent)
            .map(|e| panel.cwd.join(&e.os_name));
        LaunchContext {
            cwd: Some(panel.cwd.clone()),
            cursor_path,
            // (the program may start later, when a worker has looked)
            refusal: self.key_is_pasted().then(pasted_glue::came_together),
        }
    }

    pub(super) fn handle_companion_key(&mut self, key: KeyEvent) {
        if self.settings.keymap.lookup(Context::Panel, &key).is_none()
            && self.open_leader(&key, Context::Companion)
        {
            return;
        }
        let ctx = self.companion_launch_context();
        let Some(pane) = self.companion.as_mut() else {
            return;
        };
        let out = pane.key(key, &self.settings.keymap, ctx);
        self.companion_outcome(out);
    }

    pub(super) fn companion_command(&mut self, cmd: crate::leader::Cmd) {
        use crate::leader::Cmd;
        let ctx = self.companion_launch_context();
        let Some(pane) = self.companion.as_mut() else {
            return;
        };
        let out = match cmd {
            Cmd::Action(a) => pane.act(a, ctx),
            Cmd::Key(n) => pane.key(
                KeyEvent::new(KeyCode::F(n), KeyModifiers::NONE),
                &self.settings.keymap,
                ctx,
            ),
            Cmd::Letter(c) => pane.key(
                KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE),
                &self.settings.keymap,
                ctx,
            ),
            _ => return,
        };
        self.companion_outcome(out);
    }

    /// Nothing else is on top of the companion window and it currently has the keys.
    fn companion_may_act(&self) -> bool {
        self.companion_takes_keys()
            && self.tool_has_the_keys()
            && self.calm()
            && !self.quit_asking()
            && self.leader.is_none()
            && self.tool_lead.is_none()
            && self.hangul_notice.is_none()
            && self.fail_box.is_empty()
    }

    fn launch_companion(&mut self, launch: PendingLaunch) {
        if self.jobs_run() || self.pending_run.is_some() {
            self.status = Some(
                t(
                    "작업 진행 중에는 실행할 수 없음",
                    "Cannot run while a job is running",
                )
                .into(),
            );
            return;
        }
        let ctx = self.companion_launch_context();
        if let Some(why) = ctx.refusal {
            self.status = Some(why);
            return;
        }
        if ctx.cwd.as_deref() != Some(launch.cwd.as_path()) {
            self.status = Some(
                t(
                    "폴더가 바뀌어 열지 않음: 다시 Enter",
                    "Folder changed, not started: press Enter again",
                )
                .into(),
            );
            return;
        }
        if launch.expected_cursor.is_some() && ctx.cursor_path != launch.expected_cursor {
            self.status = Some(
                t(
                    "선택한 항목이 바뀌어 열지 않음: 다시 Enter",
                    "Selected item changed, not started: press Enter again",
                )
                .into(),
            );
            return;
        }
        let target = launch
            .expected_cursor
            .clone()
            .unwrap_or_else(|| PathBuf::from(&launch.label));
        let shown = launch.label.clone();
        self.launch_with_shown(
            Plan::from(launch.argv),
            launch.mode,
            launch.label,
            Some(shown),
            &target,
            launch.cwd,
        );
    }

    pub(super) fn companion_outcome(&mut self, out: Outcome) {
        match out {
            Outcome::None => {}
            Outcome::Close => self.tool_closes(Kind::Companion),
            Outcome::Notice(msg) => self.status = Some(crate::compare_view::sanitize(&msg)),
            Outcome::Launch(launch) => self.launch_companion(launch),
        }
    }

    pub(super) fn tick_companion(&mut self) -> bool {
        let Some(pane) = self.companion.as_mut() else {
            return false;
        };
        let (mut changed, out) = pane.tick();
        if !matches!(out, Outcome::None) {
            self.companion_outcome(out);
            changed = true;
        }
        if self
            .companion
            .as_ref()
            .is_some_and(CompanionPane::has_pending)
            && self.companion_may_act()
        {
            if let Some(ask) = self
                .companion
                .as_mut()
                .and_then(CompanionPane::take_pending_ask)
            {
                let serial = self.companion.as_ref().map_or(0, |p| p.serial);
                self.ask_companion_install(serial, *ask);
                changed = true;
            } else if let Some(launch) = self
                .companion
                .as_mut()
                .and_then(CompanionPane::take_pending_launch)
            {
                self.launch_companion(launch);
                changed = true;
            }
        }
        changed
    }
}
