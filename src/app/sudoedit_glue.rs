//! F4 on a file the person may not write (HDIR-253): the question, and
//! `sudo -e` (or `sudoedit` on a server) on the terminal. sudo needs a tty
//! to ask for a password, so it runs the way the monitor does: the main loop
//! suspends the screen and runs the argv. Never on a worker.

use super::*;
use crate::i18n::t;
use crate::sudoedit::{self, Gate};

impl App {
    /// F4 on a file of this computer: edit as usual, ask for `sudo -e`, or
    /// (Windows) say there is no sudo.
    pub(super) fn edit_or_sudoedit(&mut self, path: PathBuf) {
        let denied = sudoedit::local_denied(&path);
        self.apply_gate(sudoedit::gate(denied, cfg!(windows)), path, None);
    }

    /// F4 on a server's file: a worker asks the server first.
    pub(super) fn start_remote_access(&mut self, session: Arc<RemoteSession>, remote: PathBuf) {
        if self.busy() {
            self.status = Some(t("작업 진행 중", "Operation in progress").into());
            return;
        }
        let (r, sess) = (remote.clone(), Arc::clone(&session));
        self.task = Some(BgTask::spawn(
            BgKind::RemoteAccess {
                panel: self.active,
                session,
                remote,
            },
            move || BgResult::RemoteAccess(remote_ops::edit_denied(&sess, &r)),
        ));
        // the next step, unless the server says no
        self.status = Some(t("내려받는 중…", "Downloading…").into());
    }

    /// The server answered: ask about `sudoedit`, or go on with the download.
    /// A failed probe goes on too: the download says what is wrong.
    pub(super) fn finish_remote_access(
        &mut self,
        _panel: usize,
        session: Arc<RemoteSession>,
        remote: PathBuf,
        res: Result<bool, String>,
    ) {
        if res == Ok(true) {
            self.apply_gate(Gate::Ask, remote, Some(session));
        } else {
            self.start_remote_fetch(session, remote, FetchPurpose::Edit);
        }
    }

    fn apply_gate(&mut self, gate: Gate, path: PathBuf, session: Option<Arc<RemoteSession>>) {
        match gate {
            Gate::Edit => self.queue_edit(&path),
            Gate::Notice => {
                self.status = Some(
                    t(
                        "권한이 없음: Windows에서는 권한을 올릴 수 없음",
                        "Permission denied; hdir can't elevate on Windows",
                    )
                    .into(),
                )
            }
            Gate::Ask => self.ask_sudoedit(path, session),
        }
    }

    /// The question; the target is the path as of now. Cancel is the default
    /// and a typed `y` only moves to Yes.
    fn ask_sudoedit(&mut self, path: PathBuf, session: Option<Arc<RemoteSession>>) {
        let name = path
            .file_name()
            .map(|n| crate::compare_view::sanitize(&n.to_string_lossy()))
            .unwrap_or_default();
        let host = session
            .as_ref()
            .map(|s| format!(" ({})", crate::compare_view::sanitize(&s.name)))
            .unwrap_or_default();
        let msg = vec![crate::tr!(
            "{name}{host} 편집 권한이 없음. sudoedit으로 편집할까요?",
            "No permission to edit {name}{host}. Edit with sudoedit?"
        )];
        let dialog = Dialog::danger_choice(
            t("권한 없음", "No permission"),
            msg,
            t("예", "Yes"),
            t("취소", "Cancel"),
        );
        self.status = None;
        self.dialog = Some((dialog, PendingAction::SudoEdit { path, session }));
    }

    /// Yes: `sudo -e -- PATH` here, or `sudoedit -- PATH` over `ssh -t`.
    pub(super) fn run_sudoedit(&mut self, path: PathBuf, session: Option<Arc<RemoteSession>>) {
        let name = path
            .file_name()
            .map(|n| crate::compare_view::sanitize(&n.to_string_lossy()))
            .unwrap_or_default();
        let dir = path
            .parent()
            .map_or_else(|| PathBuf::from("/"), PathBuf::from);
        let done = Some(crate::tr!(
            "sudoedit 끝남: {name}",
            "sudoedit finished: {name}"
        ));
        self.pending_monitor = Some(match session {
            Some(s) => {
                if !s.is_alive() {
                    self.status = Some(crate::session::disconnected_msg().into());
                    return;
                }
                let remote = crate::platform::remote_bytes(path.as_os_str());
                let cwd = crate::platform::remote_bytes(dir.as_os_str());
                MonitorJob {
                    argv: remote::remote_tty_argv_bytes(
                        &s.target,
                        &cwd,
                        &sudoedit::remote_cmd(&remote),
                    ),
                    cwd: PathBuf::from("."),
                    done,
                    label: name,
                    reload: true,
                    ..Default::default()
                }
            }
            None => {
                let (visual, editor) = &self.editor_vars;
                MonitorJob {
                    argv: sudoedit::local_argv(&path),
                    env: sudoedit::local_env(visual.as_deref(), editor.as_deref()),
                    cwd: dir,
                    done,
                    label: name,
                    reload: true,
                }
            }
        });
    }
}
