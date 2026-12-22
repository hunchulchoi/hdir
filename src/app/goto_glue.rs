//! Ctrl+G: type a path and go there (a folder is entered, a file's folder is
//! entered with the cursor on the file). The same reach serves `cd` on the
//! command line, which also looks on a worker but waits a short moment for
//! it. A server's paths are looked up on the server, on a worker.
//!
//! A hidden file the panel would not list turns hidden files on for that
//! panel (with a note), so that the cursor can be put on it. A name that is
//! not there goes to its folder with the note "없음: name".

use super::*;
use crate::cmdline::Reached;
use crate::goto::Landing;
use std::sync::mpsc::RecvTimeoutError;

/// The latest `cd`, its look-up not answered yet. An older one is forgotten
/// (its receiver dropped); only its thread stays, see [`CD_LOOKUPS`].
pub(super) struct CdPending {
    rx: Receiver<Result<Reached, String>>,
    panel: usize,
    spot: Spot,
    /// Another place was asked for since: the answer is not wanted.
    void: bool,
}

/// Where a panel was when a lookup started: the answer is for that place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Spot {
    cwd: PathBuf,
    archive: Option<PathBuf>,
    list: bool,
    /// The server (the address of its session), 0 for none.
    session: usize,
}

impl App {
    pub(super) fn spot(&self, idx: usize) -> Spot {
        let p = &self.panels[idx];
        Spot {
            cwd: p.cwd.clone(),
            archive: p.location.archive().map(|a| a.path.clone()),
            list: p.is_list(),
            session: p.location.session().map_or(0, |s| Arc::as_ptr(s) as usize),
        }
    }

    /// The panel is not where the lookup began, or is on its way somewhere
    /// else: the answer would pull it back. Says so and returns true.
    fn goto_is_stale(&mut self, idx: usize, spot: &Spot) -> bool {
        let leaving = self.panels[idx]
            .loading
            .as_ref()
            .is_some_and(|r| r.kind != LoadKind::Reload);
        if self.spot(idx) == *spot && !leaving {
            return false;
        }
        self.status = Some(
            crate::i18n::t(
                "이동 취소: 폴더가 바뀜",
                "Move cancelled: the folder changed",
            )
            .into(),
        );
        true
    }
    /// `cd path`: look it up on a worker and wait [`App::cd_wait`] for the
    /// answer, so that a key typed next finds the folder already chosen. A
    /// disk that takes longer is not waited for: the answer is applied by
    /// [`App::tick_cd`]. Its own slot, not the task one: `cd` works while a
    /// file task runs. A newer `cd` replaces one still waited for: whoever
    /// typed a dead drive by mistake goes elsewhere at once.
    pub(super) fn cd_to_path(&mut self, cwd: PathBuf, path: PathBuf) {
        let idx = self.active;
        if self.cd_running.load(Ordering::SeqCst) >= CD_LOOKUPS {
            self.void_cd(idx);
            self.status = Some(busy_note().into());
            return;
        }
        self.cd_pending = None;
        let spot = self.spot(idx);
        let (tx, rx) = mpsc::channel();
        let lookup = Arc::clone(&self.cd_lookup);
        self.cd_running.fetch_add(1, Ordering::SeqCst);
        let running = WalkerGuard(Arc::clone(&self.cd_running));
        std::thread::spawn(move || {
            // (dropped in the reverse order, also by a panic: the place is
            // free before the receiver can tell that the look-up ended)
            let tx = tx;
            let running = running;
            let res = lookup(&cwd, &path);
            drop(running);
            let _ = tx.send(res);
        });
        match rx.recv_timeout(self.cd_wait) {
            Ok(res) => self.apply_cd(idx, res),
            Err(RecvTimeoutError::Timeout) => {
                self.cd_pending = Some(CdPending {
                    rx,
                    panel: idx,
                    spot,
                    void: false,
                });
                self.status = Some(moving_note().into());
            }
            Err(RecvTimeoutError::Disconnected) => self.status = Some(lookup_died_note().into()),
        }
    }

    /// Take the answer of a `cd` that was not waited for.
    pub(super) fn tick_cd(&mut self) -> bool {
        let Some(pending) = self.cd_pending.as_ref() else {
            return false;
        };
        let res = match pending.rx.try_recv() {
            Ok(res) => Some(res),
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => None,
        };
        let Some(pending) = self.cd_pending.take() else {
            return false;
        };
        if self.goto_is_stale(pending.panel, &pending.spot) {
            return true;
        }
        if self.status.as_deref() == Some(moving_note()) {
            self.status = None;
        }
        match res {
            _ if pending.void => {}
            Some(res) => self.apply_cd(pending.panel, res),
            None => self.status = Some(lookup_died_note().into()),
        }
        true
    }

    /// Panel `idx` was asked to go somewhere else: a `cd` of its own that is
    /// still looking is not applied.
    pub(super) fn void_cd(&mut self, idx: usize) {
        if let Some(pending) = self.cd_pending.as_mut().filter(|p| p.panel == idx) {
            pending.void = true;
        }
    }

    /// What `cd` does with what its path leads to.
    fn apply_cd(&mut self, idx: usize, res: Result<Reached, String>) {
        match res {
            Ok(Reached::Dir(dir)) => self.cd_enter(idx, dir),
            // `cd file`: the file's folder, the cursor on the file (what the
            // folder calls it is read on a worker)
            Ok(Reached::Entry { dir, name }) => {
                self.spawn_goto_for(idx, move || crate::goto::entry_landing(dir, &name))
            }
            Ok(Reached::Missing { err, .. }) | Err(err) => self.status = Some(err),
        }
    }

    #[cfg(test)]
    pub(super) fn cd_running(&self) -> usize {
        self.cd_running.load(Ordering::SeqCst)
    }

    #[cfg(test)]
    pub(super) fn cd_waiting(&self) -> bool {
        self.cd_pending.is_some()
    }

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

    /// The path was typed: go there. Both the lookup and the loading of the
    /// folder are off the UI thread.
    pub(super) fn run_go_to_path(&mut self, input: &str) {
        self.status = None;
        let idx = self.active;
        if let Some(session) = self.panels[idx].location.session().cloned() {
            // a server's names say nothing about this machine: no unescaping
            let forms = crate::goto::candidates(input, false);
            if forms.is_empty() {
                self.status = Some(crate::i18n::t("경로가 비어 있음", "The path is empty").into());
                return;
            }
            let cwd = self.panels[idx].cwd.clone();
            self.spawn_remote_goto(session, cwd, forms, true);
            return;
        }
        let (input, cwd, home) = (
            input.to_string(),
            self.panels[idx].real_cwd(),
            self.home_dir.clone(),
        );
        self.spawn_local_goto(move || crate::goto::land_typed(&input, &cwd, home.as_deref()));
    }

    /// Run `lookup` (it reads the disk) on a worker for the active panel.
    pub(super) fn spawn_local_goto(
        &mut self,
        lookup: impl FnOnce() -> Result<Landing, String> + Send + 'static,
    ) {
        self.spawn_goto_for(self.active, lookup);
    }

    /// [`App::spawn_local_goto`] for panel `idx`.
    fn spawn_goto_for(
        &mut self,
        idx: usize,
        lookup: impl FnOnce() -> Result<Landing, String> + Send + 'static,
    ) {
        self.void_cd(idx);
        // Only the one task slot is checked, on purpose: a file job running
        // does not stop going to a path.
        if self.task.is_some() {
            self.status = Some(busy_note().into());
            return;
        }
        self.task = Some(BgTask::spawn(
            BgKind::LocalGoto {
                panel: idx,
                spot: self.spot(idx),
            },
            move || BgResult::LocalGoto(lookup()),
        ));
        self.status = Some(moving_note().into());
    }

    /// The worker found where the typed path is: go there.
    pub(super) fn finish_local_goto(
        &mut self,
        idx: usize,
        spot: &Spot,
        res: Result<Landing, String>,
    ) {
        self.status = None;
        if self.goto_is_stale(idx, spot) {
            return;
        }
        match res {
            Err(e) => self.status = Some(e),
            Ok(Landing::Dir(dir)) => {
                let p = &self.panels[idx];
                // (already there: the selection and the cursor stay)
                if p.location.is_archive()
                    || p.is_list()
                    || !crate::platform::same_dir(&p.cwd, &dir)
                {
                    self.go_local_dir(idx, dir);
                }
            }
            Ok(Landing::Entry { dir, name, hidden }) => self.go_local_entry(idx, dir, name, hidden),
            Ok(Landing::Missing { dir, name, .. }) => {
                self.go_local_dir(idx, dir);
                self.status = Some(not_found_note(&name.to_string_lossy()));
            }
        }
    }

    /// The folder `dir` with the cursor on its entry `name`.
    pub(super) fn go_local_entry(
        &mut self,
        idx: usize,
        dir: PathBuf,
        name: OsString,
        hidden: bool,
    ) {
        let note = self.show_hidden_for(idx, hidden, &name.to_string_lossy());
        self.go_local_dir_focus(idx, dir, Some(name));
        self.report_missing = Some(idx);
        if note.is_some() {
            self.mark_hidden_load(idx);
        }
        self.status = note;
    }

    /// A hidden entry is to be shown: turn hidden files on for the panel
    /// (undone if its folder cannot be read) and say so.
    fn show_hidden_for(&mut self, idx: usize, hidden: bool, name: &str) -> Option<String> {
        if !hidden || self.panels[idx].show_hidden {
            return None;
        }
        self.panels[idx].show_hidden = true;
        Some(hidden_on_note(name))
    }

    /// The load just begun for `idx` is the one that shows the hidden files.
    fn mark_hidden_load(&mut self, idx: usize) {
        self.goto_hidden[idx] = self.panels[idx].loading.as_ref().map(|r| r.id);
    }

    /// Look the typed forms up on the server of the active panel, on a worker.
    pub(super) fn spawn_remote_goto(
        &mut self,
        session: Arc<RemoteSession>,
        cwd: PathBuf,
        forms: Vec<String>,
        missing_ok: bool,
    ) {
        if !session.is_alive() {
            self.status = Some(disconnected_msg().into());
            return;
        }
        if self.busy() {
            self.status = Some(busy_note().into());
            return;
        }
        let sess = Arc::clone(&session);
        self.task = Some(BgTask::spawn(
            BgKind::RemoteCd {
                panel: self.active,
                session,
                spot: self.spot(self.active),
            },
            move || {
                BgResult::RemoteCd(remote_ops::resolve_goto_any(
                    &sess, &cwd, &forms, missing_ok,
                ))
            },
        ));
        self.status = Some(moving_note().into());
    }

    /// The worker answered: show the folder (with the cursor on the file).
    pub(super) fn finish_remote_goto(
        &mut self,
        panel: usize,
        session: &Arc<RemoteSession>,
        spot: &Spot,
        res: Result<remote_ops::Goto, String>,
    ) {
        if self.goto_is_stale(panel, spot) {
            return;
        }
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
        let mut note = None;
        let mut turned_on = false;
        if let Some(name) = &g.focus {
            let n = name.to_string_lossy();
            if g.missing {
                note = Some(not_found_note(&n));
            } else {
                note = self.show_hidden_for(panel, n.starts_with('.'), &n);
                turned_on = note.is_some();
            }
        }
        let focus = g.focus.filter(|_| !g.missing);
        // (already there, nothing to put the cursor on: no reload, the
        // selection and the cursor stay)
        if focus.is_none() && g.dir == self.panels[panel].cwd {
            self.status = note;
            return;
        }
        self.invalidate_probe();
        let has_focus = focus.is_some();
        let id = self.next_id();
        let req = self.panels[panel].begin_change_dir(id, g.dir, focus, LoadKind::Enter);
        self.dispatch(panel, req);
        if has_focus {
            self.report_missing = Some(panel);
        }
        if turned_on {
            self.mark_hidden_load(panel);
        }
        self.status = note;
    }
}

fn moving_note() -> &'static str {
    crate::i18n::t("이동 중…", "Moving…")
}

fn busy_note() -> &'static str {
    crate::i18n::t("작업 진행 중", "Operation in progress")
}

fn lookup_died_note() -> &'static str {
    crate::i18n::t("폴더를 확인하지 못함", "Could not look the folder up")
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
