//! F4 on a file the person may not write (HDIR-253): the question, and
//! `sudo -e` (or `sudoedit` on a server) on the terminal. sudo needs a tty
//! to ask for a password, so it runs the way the monitor does: the main loop
//! suspends the screen and runs the argv. Never on a worker.

use super::*;
use crate::i18n::t;
use crate::sudoedit::{self, Gate, Note};

impl App {
    /// F4 on a file of this computer: edit as usual, ask for `sudo -e`, or
    /// edit as usual with a hint about why not.
    pub(super) fn edit_or_sudoedit(&mut self, path: PathBuf) {
        self.edit_or_sudoedit_at(path, None);
    }

    /// [`edit_or_sudoedit`](Self::edit_or_sudoedit) with the editor told the
    /// line (F4 on a hit of a search; `sudo -e` is not told one).
    ///
    /// The check (`lstat`, `access`) runs here on the UI thread, on purpose:
    /// F4 suspends the screen to start the editor right after, so a worker
    /// would add a round trip and nothing else.
    pub(super) fn edit_or_sudoedit_at(&mut self, path: PathBuf, line: Option<usize>) {
        let access = sudoedit::local_access(&path);
        match sudoedit::gate(access, cfg!(windows)) {
            Gate::Ask => self.ask_sudoedit(path, None),
            Gate::Edit => self.queue_edit_at(&path, line),
            Gate::EditNote(note) => {
                self.queue_edit_at(&path, line);
                if self.pending_edit.is_some() {
                    self.status = Some(note_text(note).into());
                }
            }
        }
    }

    /// F4 on a server's file: a worker asks the server first.
    pub(super) fn start_remote_access(&mut self, session: Arc<RemoteSession>, remote: PathBuf) {
        if self.busy() {
            self.status = Some(t("작업 진행 중", "Operation in progress").into());
            return;
        }
        if let Some(why) = self.saving_in(&session, std::slice::from_ref(&remote)) {
            self.status = Some(why);
            return;
        }
        let (r, sess) = (remote.clone(), Arc::clone(&session));
        self.task = Some(BgTask::spawn(
            BgKind::RemoteAccess {
                panel: self.active,
                session,
                cwd: self.active_panel().cwd.clone(),
                remote,
            },
            move || BgResult::RemoteAccess(remote_ops::edit_denied(&sess, &r)),
        ));
        self.status = Some(t("접근 권한 확인 중…", "Checking access…").into());
    }

    /// The server answered: ask about `sudoedit`, or go on with the
    /// download. A failed probe goes on too: the download says what is wrong.
    /// An answer for a place the person has left (another server, folder or
    /// file under the cursor) is dropped. The question waits for the windows
    /// to close: what is typed there must not answer it.
    pub(super) fn finish_remote_access(
        &mut self,
        panel: usize,
        session: Arc<RemoteSession>,
        cwd: PathBuf,
        remote: PathBuf,
        res: Result<bool, String>,
    ) {
        let ask = WaitingAsk {
            ticket: 0,
            panel,
            session,
            cwd,
            remote,
        };
        if !self.still_on(&ask) {
            self.status = None;
        } else if res != Ok(true) {
            self.start_remote_fetch(ask.session, ask.remote, FetchPurpose::Edit);
        } else {
            let ticket = self.next_id();
            self.waiting_ask = Some(WaitingAsk { ticket, ..ask });
            self.open_waiting_ask();
        }
    }

    /// The panel is still on the file the server was asked about.
    fn still_on(&self, ask: &WaitingAsk) -> bool {
        let p = &self.panels[ask.panel];
        p.location
            .session()
            .is_some_and(|s| Arc::ptr_eq(s, &ask.session))
            && p.cwd == ask.cwd
            && p.current().is_some_and(|e| p.entry_path(e) == ask.remote)
    }

    /// Ask the question that waits, once no window is open.
    pub(super) fn open_waiting_ask(&mut self) -> bool {
        if !self.running || !self.calm() {
            return false;
        }
        let Some(ask) = self.waiting_ask.take() else {
            return false;
        };
        if self.still_on(&ask) {
            self.ask_sudoedit(ask.remote, Some(ask.session));
        }
        true
    }

    /// The question; the target is the path as of now. Cancel is the default
    /// and a typed `y` only moves to Yes.
    fn ask_sudoedit(&mut self, path: PathBuf, session: Option<Arc<RemoteSession>>) {
        let name = crate::compare_view::sanitize(&path.to_string_lossy());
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
                    action: false,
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
                    action: false,
                    argv: sudoedit::local_argv(&path),
                    env: sudoedit::local_env(visual.as_deref(), editor.as_deref()),
                    cwd: dir,
                    done,
                    label: name,
                    reload: true,
                    ..Default::default()
                }
            }
        });
    }
}

/// The status line for a file that is not edited with sudo.
fn note_text(note: Note) -> &'static str {
    match note {
        Note::WindowsReadOnly => t("읽기 전용 파일", "read-only file"),
        Note::Symlink => t(
            "심볼릭 링크라 sudoedit을 쓸 수 없음: 편집기로 엶",
            "sudoedit can't edit through a symlink: opening in the editor",
        ),
        Note::ReadOnlyFs => t(
            "읽기 전용 파일 시스템이라 sudoedit을 쓸 수 없음: 편집기로 엶",
            "Read-only file system, sudoedit can't help: opening in the editor",
        ),
    }
}
