//! Disk usage.

use super::*;
use crate::toolwin::Kind;

impl App {
    /// Alt+B: measure the active panel's folder. ([`App::tool_toggles`]: when
    /// the window is open already.)
    pub(super) fn toggle_du(&mut self) {
        if self.tool_toggles(Kind::DiskUsage) {
            return;
        }
        self.status = None;
        self.close_tools();
        let cwd = self.active_panel().cwd.clone();
        let session = self.active_panel().location.session().cloned();
        // a remote panel: the same pane, counted by `du` on the server
        let pane = match session.as_ref() {
            Some(s) => DuPane::open_remote(Arc::clone(s), cwd),
            None => DuPane::open(cwd, self.props.count_threads.clone()),
        };
        self.du = Some(pane);
        self.tool_opened_for(Kind::DiskUsage, session);
    }

    /// A job or an undo changed the disk: disk usage counts again, and Git
    /// looks again (the files are worked with beside it).
    pub(super) fn disk_changed(&mut self) {
        if let Some(du) = self.du.as_mut() {
            du.refresh();
        }
        self.reload_git();
    }

    /// The active panel goes to `path` on the server of `session`: its
    /// folder, with the cursor on it. Only when the panel is on that server.
    pub(super) fn go_remote_found(&mut self, session: &Arc<RemoteSession>, path: &Path) {
        if let (Some(dir), Some(name)) = (path.parent(), path.file_name()) {
            self.go_there(session, dir.to_path_buf(), Some(name.to_os_string()));
        }
    }

    /// The active panel goes to the folder `dir` of the server of `session`.
    pub(super) fn go_server_dir(&mut self, session: &Arc<RemoteSession>, dir: PathBuf) {
        self.go_there(session, dir, None);
    }

    fn go_there(&mut self, session: &Arc<RemoteSession>, dir: PathBuf, focus: Option<OsString>) {
        let idx = self.active;
        let on = focus.is_some();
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
        self.status = None;
        let id = self.next_id();
        let req = self.panels[idx].begin_change_dir(id, dir, focus, LoadKind::Enter);
        self.dispatch(idx, req);
        if on {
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
                self.tool_closes(Kind::DiskUsage);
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
                    .map(|id| (Kind::DiskUsage, id));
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
