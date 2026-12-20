//! Ctrl+G: type a path and go there (a folder is entered, a file's folder is
//! entered with the cursor on the file). The same reach serves `cd <file>`
//! on the command line. A server's paths are looked up on the server, on a
//! worker.
//!
//! A hidden file the panel would not list turns hidden files on for that
//! panel (with a note), so that the cursor can be put on it. A name that is
//! not there goes to its folder with the note "없음: name".

use super::*;
use crate::cmdline::Reached;

impl App {
    /// Ctrl+G: ask for the path.
    pub(super) fn open_go_to_path(&mut self) {
        self.status = None;
        self.dialog = Some((
            Dialog::input(
                crate::i18n::t("경로로 이동", "Go to path"),
                crate::i18n::t("경로 (파일이면 커서도):", "Path (a file gets the cursor):"),
                "",
            ),
            PendingAction::GoToPath,
        ));
    }

    /// The path was typed: go there.
    pub(super) fn run_go_to_path(&mut self, input: &str) {
        self.status = None;
        let text = crate::goto::clean(input);
        let idx = self.active;
        if let Some(session) = self.panels[idx].location.session().cloned() {
            if text.is_empty() {
                self.status = Some(crate::i18n::t("경로가 비어 있음", "The path is empty").into());
                return;
            }
            let cwd = self.panels[idx].cwd.clone();
            self.spawn_remote_goto(session, cwd, text, true);
            return;
        }
        let target = match crate::goto::expand_home(&text, self.home_dir.as_deref()) {
            Ok(p) => p,
            Err(e) => {
                self.status = Some(e);
                return;
            }
        };
        let base = self.panels[idx].real_cwd();
        match cmdline::reach(&base, &target) {
            Ok(Reached::Dir(dir)) => {
                let p = &self.panels[idx];
                // (already there: the selection and the cursor stay)
                if p.location.is_archive()
                    || p.is_list()
                    || !crate::platform::same_dir(&p.cwd, &dir)
                {
                    self.go_local_dir(idx, dir);
                }
            }
            Ok(Reached::Entry { dir, name }) => self.go_local_entry(idx, dir, name),
            Ok(Reached::Missing { dir, name, .. }) => {
                self.go_local_dir(idx, dir);
                self.status = Some(not_found_note(&name.to_string_lossy()));
            }
            Err(e) => self.status = Some(e),
        }
    }

    /// The folder `dir` with the cursor on its entry `name`.
    pub(super) fn go_local_entry(&mut self, idx: usize, dir: PathBuf, name: OsString) {
        let hidden = std::fs::symlink_metadata(dir.join(&name))
            .is_ok_and(|m| crate::panel::is_hidden(&name.to_string_lossy(), &m));
        let note = (hidden && !self.panels[idx].show_hidden).then(|| {
            self.panels[idx].show_hidden = true;
            hidden_on_note(&name.to_string_lossy())
        });
        self.go_local_dir_focus(idx, dir, Some(name));
        self.report_missing = Some(idx);
        self.status = note;
    }

    /// Look `text` up on the server of the active panel, on a worker.
    pub(super) fn spawn_remote_goto(
        &mut self,
        session: Arc<RemoteSession>,
        cwd: PathBuf,
        text: String,
        missing_ok: bool,
    ) {
        if !session.is_alive() {
            self.status = Some(disconnected_msg().into());
            return;
        }
        if self.busy() {
            self.status = Some(crate::i18n::t("작업 진행 중", "Operation in progress").into());
            return;
        }
        let sess = Arc::clone(&session);
        self.task = Some(BgTask::spawn(
            BgKind::RemoteCd {
                panel: self.active,
                session,
            },
            move || BgResult::RemoteCd(remote_ops::resolve_goto(&sess, &cwd, &text, missing_ok)),
        ));
        self.status = Some(crate::i18n::t("이동 중…", "Moving…").into());
    }

    /// The worker answered: show the folder (with the cursor on the file).
    pub(super) fn finish_remote_goto(
        &mut self,
        panel: usize,
        session: &Arc<RemoteSession>,
        res: Result<remote_ops::Goto, String>,
    ) {
        let same = self.panels[panel]
            .location
            .session()
            .is_some_and(|s| Arc::ptr_eq(s, session));
        let g = match res {
            Ok(g) if same => g,
            Ok(_) => {
                self.status = None; // the panel left that host meanwhile
                return;
            }
            Err(e) => {
                self.status = Some(e);
                return;
            }
        };
        self.invalidate_probe();
        let mut note = None;
        if let Some(name) = &g.focus {
            let n = name.to_string_lossy();
            if g.missing {
                note = Some(not_found_note(&n));
            } else if n.starts_with('.') && !self.panels[panel].show_hidden {
                self.panels[panel].show_hidden = true;
                note = Some(hidden_on_note(&n));
            }
        }
        let focus = g.focus.filter(|_| !g.missing);
        let has_focus = focus.is_some();
        let id = self.next_id();
        let req = self.panels[panel].begin_change_dir(id, g.dir, focus, LoadKind::Enter);
        self.dispatch(panel, req);
        if has_focus {
            self.report_missing = Some(panel);
        }
        self.status = note;
    }
}

fn not_found_note(name: &str) -> String {
    crate::tr!("없음: {}", "Not found: {}", crate::search_view::clean(name))
}

fn hidden_on_note(name: &str) -> String {
    crate::tr!(
        "숨김 파일 표시를 켬: {}",
        "Showing hidden files: {}",
        crate::search_view::clean(name)
    )
}
