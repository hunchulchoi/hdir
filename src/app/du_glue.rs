//! Disk usage.

use super::*;

impl App {
    /// Alt+B: measure the active panel's folder in a window over the panels,
    /// or close it.
    pub(super) fn toggle_du(&mut self) {
        self.window_jump = None;
        if self.du.take().is_some() {
            return;
        }
        let why = if self.active_panel().location.is_archive() {
            Some(crate::i18n::t(
                "압축 파일 안에서는 용량을 분석할 수 없음",
                "Cannot measure the inside of an archive",
            ))
        } else if self.trash_views[self.active].is_some() {
            Some(crate::i18n::t(
                "휴지통에서는 용량을 분석할 수 없음",
                "Cannot measure the trash view",
            ))
        } else {
            None
        };
        if let Some(why) = why {
            self.status = Some(why.into());
            return;
        }
        self.status = None;
        self.follow = None;
        self.monitor = None;
        self.docker = None;
        self.services = None;
        self.packages = None;
        self.close_cron();
        self.git = None;
        let cwd = self.active_panel().cwd.clone();
        // a remote panel: the same pane, counted by `du` on the server
        let mut pane = match self.active_panel().location.session().cloned() {
            Some(session) => DuPane::open_remote(session, cwd),
            None => DuPane::open(cwd, self.props.count_threads.clone()),
        };
        pane.full = self.tool_sizes.full(crate::toolwin::Kind::DiskUsage);
        self.du = Some(pane);
    }

    /// A job or an undo changed the disk: the open pane counts again.
    pub(super) fn du_changed(&mut self) {
        if let Some(du) = self.du.as_mut() {
            du.refresh();
        }
    }

    /// The active panel goes to `path` on the server of `session`: its
    /// folder, with the cursor on it. Only when the panel is on that server.
    pub(super) fn go_remote_found(&mut self, session: &Arc<RemoteSession>, path: &Path) {
        let idx = self.active;
        let same = self.panels[idx].location.session().is_some_and(|s| {
            s.target.host == session.target.host && s.target.port == session.target.port
        });
        if !same {
            self.status = Some(
                crate::i18n::t(
                    "이 패널은 그 서버에 있지 않음",
                    "This panel is not on that server",
                )
                .into(),
            );
            return;
        }
        if let (Some(dir), Some(name)) = (path.parent(), path.file_name()) {
            self.status = None;
            let id = self.next_id();
            let req = self.panels[idx].begin_change_dir(
                id,
                dir.to_path_buf(),
                Some(name.to_os_string()),
                LoadKind::Enter,
            );
            self.dispatch(idx, req);
            self.report_missing = Some(idx);
        }
    }

    pub(super) fn handle_du_key(&mut self, key: KeyEvent) {
        let Some(pane) = self.du.as_mut() else {
            return;
        };
        let out = pane.key(key, &self.settings.keymap);
        let asks = matches!(out, du_view::Outcome::Delete(_));
        match out {
            du_view::Outcome::Close => {
                self.du = None;
                self.window_jump = None;
            }
            du_view::Outcome::Jump(path) => {
                let session = pane.session().cloned();
                let idx = self.active;
                let loading = |app: &App| app.panels[idx].loading.as_ref().map(|r| r.id);
                let before = loading(self);
                match session {
                    // the panel is local: `go_to_found` would take it off the server
                    Some(session) => self.go_remote_found(&session, &path),
                    None => self.go_to_found(&path),
                }
                // nothing started: refused, and the status says why
                self.window_jump = loading(self)
                    .filter(|id| Some(*id) != before)
                    .map(|id| (crate::toolwin::Kind::DiskUsage, id));
            }
            du_view::Outcome::Delete(path) => match pane.session().cloned() {
                // a server has no trash: the same question as F8 in its panel
                Some(session) => {
                    let name = path.file_name().map(OsString::from);
                    let cwd = path.parent().map(PathBuf::from);
                    if let (Some(name), Some(cwd)) = (name, cwd) {
                        self.ask_remote_delete(session, cwd, vec![name]);
                    }
                }
                None => self.ask_trash(vec![path.clone()], &[path.into_os_string()]),
            },
            du_view::Outcome::None => {}
        }
        if asks && matches!(key.code, KeyCode::Char(_)) {
            self.guard_new_question(key.code);
        }
    }
}
