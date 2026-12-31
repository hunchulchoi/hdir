//! Ctrl+G: type a path and go there (a folder is entered, a file's folder is
//! entered with the cursor on the file). The same reach serves `cd` on the
//! command line, which also looks on a worker but waits a short moment for
//! it. A server's paths are looked up on the server, on a worker.
//!
//! A hidden file the panel would not list turns hidden files on for that
//! panel (with a note), so that the cursor can be put on it. A name that is
//! not there goes to its folder with the note "없음: name".

use super::*;
use crate::goto::Landing;
use crate::toolwin::Kind;
use std::sync::mpsc::RecvTimeoutError;

/// An ssh connection on its way: what its panel was like when asked for. It
/// takes the panel only if nothing has happened to it since.
pub(super) struct ConnectFrom {
    attempt: u64,
    active: usize,
    place: Spot,
    marks: std::collections::HashSet<OsString>,
    /// The panel was sent somewhere else since.
    moved: bool,
    /// The command line that asks for it again.
    again: String,
}

/// A `cd` whose look-up has not answered yet. It is forgotten (its receiver
/// dropped) at the next input; only its thread stays, see [`CD_LOOKUPS`].
pub(super) struct CdPending {
    rx: Receiver<Result<Landing, String>>,
    panel: usize,
    spot: Spot,
    /// The folder load that was running when `cd` was typed: older than it.
    older: Option<u64>,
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

/// What another computer said, for the status line. (Its shell repeats the
/// path, whatever is in that.)
pub(super) fn one_line(said: &str) -> String {
    let line = said.lines().collect::<Vec<_>>().join(" ");
    crate::compare_view::sanitize(&line)
}

/// Where `name` of the folder `dir` is now; blocking.
fn recorded_landing(dir: PathBuf, name: OsString) -> Result<Landing, String> {
    if std::fs::symlink_metadata(dir.join(&name)).is_ok() {
        return crate::goto::landing(crate::cmdline::Reached::Entry { dir, name });
    }
    if !dir.is_dir() {
        return Err(crate::tr!(
            "폴더가 없음: {}",
            "The folder is gone: {}",
            crate::platform::shown(&dir)
        ));
    }
    Ok(Landing::Missing {
        dir,
        name,
        err: String::new(),
    })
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
    /// `older` is a load that does not count.
    fn goto_is_stale(&mut self, idx: usize, spot: &Spot, older: Option<u64>) -> bool {
        let leaving = self.panels[idx]
            .loading
            .as_ref()
            .is_some_and(|r| r.kind != LoadKind::Reload && Some(r.id) != older);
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
    /// [`App::tick_cd`], unless the user does anything first
    /// ([`App::cancel_cd_on_input`]). Its own thread, not the task slot: `cd`
    /// works while a file task runs.
    pub(super) fn cd_to_path(&mut self, cwd: PathBuf, path: PathBuf) {
        let idx = self.active;
        if self.cd_running.load(Ordering::SeqCst) >= CD_LOOKUPS {
            self.status = Some(unanswered_note().into());
            return;
        }
        let (tx, rx) = mpsc::channel();
        let lookup = Arc::clone(&self.cd_lookup);
        self.cd_running.fetch_add(1, Ordering::SeqCst);
        let running = WalkerGuard(Arc::clone(&self.cd_running));
        let started = (self.cd_spawn)(Box::new(move || {
            // (dropped in the reverse order, also by a panic: the place is
            // free before the receiver can tell that the look-up ended)
            let tx = tx;
            let running = running;
            let res = lookup(&cwd, &path).and_then(crate::goto::landing);
            drop(running);
            let _ = tx.send(res);
        }));
        if let Err(e) = started {
            self.status = Some(format!("{}: {e}", lookup_died_note()));
            return;
        }
        match rx.recv_timeout(self.cd_wait) {
            Ok(res) => self.apply_cd(idx, res),
            Err(RecvTimeoutError::Timeout) => {
                self.cd_pending = Some(CdPending {
                    rx,
                    panel: idx,
                    spot: self.spot(idx),
                    older: self.panels[idx]
                        .loading
                        .as_ref()
                        .filter(|r| r.kind != LoadKind::Reload)
                        .map(|r| r.id),
                });
                self.status = Some(cd_waiting_note().into());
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
        // (changes without input: a watcher, the end of a job)
        if self.goto_is_stale(pending.panel, &pending.spot, pending.older) {
            return true;
        }
        self.clear_cd_note();
        match res {
            Some(res) => self.apply_cd(pending.panel, res),
            None => self.status = Some(lookup_died_note().into()),
        }
        true
    }

    /// A goto or a `cd` on a server is being looked up.
    pub(super) fn goto_waits(&self) -> bool {
        matches!(
            self.task.as_ref().map(|t| &t.kind),
            Some(BgKind::LocalGoto { .. } | BgKind::RemoteCd { .. })
        )
    }

    /// Something asked for is still looked up and would move a panel.
    pub(super) fn move_waits(&self) -> bool {
        self.cd_pending.is_some()
            || self.goto_waits()
            || self.pair_wanted.is_some()
            || self.place_wanted.is_some()
            || (self.docker.as_ref()).is_some_and(|p| p.places_asked())
    }

    /// The user does something: a move still waited for (`cd`, Ctrl+G, a
    /// folder or pair of the hotlist) is given up, so that its answer never
    /// moves a panel under their hands. One that has answered is applied
    /// first. True when one was given up.
    pub(super) fn cancel_cd_on_input(&mut self) -> bool {
        self.tick_cd();
        // (what the Docker window asked for takes the keys along: this one
        // was pressed for the window)
        self.window_jump.take_if(|(kind, _)| *kind == Kind::Docker);
        if self.goto_waits() && !self.docker_goes {
            self.tick_task();
        }
        if self.pair_wanted.is_some() {
            self.tick_pair();
        }
        if self.place_wanted.is_some() {
            self.tick_place();
        }
        let cancelled = [
            self.cd_pending.take().is_some(),
            // (its receiver is dropped; the thread is counted until it ends)
            self.goto_waits() && self.task.take().is_some(),
            self.pair_wanted.take().is_some(),
            self.place_wanted.take().is_some(),
            // (an answer that came just now would open a list under the key)
            (self.docker.as_mut()).is_some_and(|p| p.forget_places()),
        ]
        .contains(&true);
        self.docker_goes = false;
        if cancelled {
            self.status = Some(cd_cancelled_note().into());
        }
        cancelled
    }

    /// [`App::cancel_cd_on_input`] for input that nothing else is done with;
    /// true when the screen needs a redraw.
    pub(super) fn cancel_cd_on_click(&mut self) -> bool {
        // the box is what is being looked at
        if self.fail_box_visible() {
            return false;
        }
        let waited = self.move_waits();
        self.cancel_cd_on_input();
        waited
    }

    /// After the input that gave a move up: it is said, unless the input had
    /// something of its own to say (clearing the line, as Esc does, is not).
    pub(super) fn say_cd_cancelled(&mut self) {
        if self.status.is_none() {
            self.status = Some(cd_cancelled_note().into());
        }
    }

    /// An ssh connection was asked for: remember what its panel is like. It
    /// is newer than a `cd` still waited for there.
    pub(super) fn note_connect(&mut self, idx: usize, attempt: u64, kind: &ConnectKind) {
        self.drop_cd(idx);
        self.connect_from[idx] = match kind {
            ConnectKind::New { server, path } => Some(ConnectFrom {
                attempt,
                active: self.active,
                place: self.spot(idx),
                marks: self.panels[idx].selected.clone(),
                moved: false,
                again: match path {
                    Some(p) if Some(p) != server.start_path.as_ref() => {
                        format!("ssh {}:{p}", server.name)
                    }
                    _ => format!("ssh {}", server.name),
                },
            }),
            ConnectKind::Reconnect(_) => None,
        };
    }

    /// Panel `idx` was sent to another folder: a connection asked for before
    /// that does not take it.
    pub(super) fn note_panel_moved(&mut self, idx: usize) {
        if let Some(from) = &mut self.connect_from[idx] {
            from.moved = true;
        }
    }

    /// A connection succeeded: open it in its panel, or, with a window open
    /// or the panel used since, say how to. (Asking again is quick where ssh
    /// shares the connection; on Windows it logs in anew, so the note says
    /// no more than that the server answered.)
    pub(super) fn connected(&mut self, idx: usize, attempt: u64, est: Established) {
        let Some(from) = self.connect_from[idx]
            .take()
            .filter(|f| f.attempt == attempt)
        else {
            self.attach_remote(idx, est);
            return;
        };
        let marks = &self.panels[idx].selected;
        // (a folder load begun before may have changed the folder)
        let spot = self.spot(idx);
        let same_place = spot.archive == from.place.archive
            && spot.list == from.place.list
            && spot.session == from.place.session;
        let free = self.calm()
            && !from.moved
            && same_place
            && self.cd_pending.as_ref().is_none_or(|p| p.panel != idx)
            && (marks.is_empty() || *marks == from.marks);
        if !free {
            let name = crate::search_view::clean(&est.session.name);
            let again = crate::search_view::clean(&from.again);
            self.status = Some(crate::tr!(
                "{name} 접속 확인 · 열려면 :{again}",
                "{name} answered · :{again} opens it"
            ));
            return;
        }
        let active = self.active;
        self.attach_remote(idx, est);
        // the user went to the other panel meanwhile: the keyboard stays
        if active != from.active {
            self.active = active;
        }
    }

    /// Panel `idx` changed its place with no key pressed (a server reached):
    /// its `cd` is given up.
    pub(super) fn drop_cd(&mut self, idx: usize) {
        if self.cd_pending.as_ref().is_some_and(|p| p.panel == idx) {
            self.cd_pending = None;
            self.clear_cd_note();
        }
    }

    /// The load `id` of panel `idx` is done: if it is older than the waiting
    /// `cd`, where it led is where that `cd` now starts from.
    pub(super) fn cd_load_ended(&mut self, idx: usize, id: u64) {
        let spot = self.spot(idx);
        if let Some(p) = self
            .cd_pending
            .as_mut()
            .filter(|p| p.panel == idx && p.older == Some(id))
        {
            // (on another computer now, the path is not of that place)
            if p.spot.session == spot.session {
                p.spot = spot;
            }
            p.older = None;
        }
    }

    /// The load `old` of panel `idx` was asked again as `new`: the waiting
    /// `cd` still counts it as older than itself.
    pub(super) fn cd_load_asked_again(&mut self, idx: usize, old: u64, new: u64) {
        if let Some(p) = self
            .cd_pending
            .as_mut()
            .filter(|p| p.panel == idx && p.older == Some(old))
        {
            p.older = Some(new);
        }
    }

    pub(super) fn clear_cd_note(&mut self) {
        if self.status.as_deref() == Some(cd_waiting_note()) {
            self.status = None;
        }
    }

    /// What `cd` does with what its path leads to.
    fn apply_cd(&mut self, idx: usize, res: Result<Landing, String>) {
        match res {
            Ok(Landing::Dir(dir)) => self.cd_enter(idx, dir),
            // `cd file`: the file's folder, the cursor on the file
            Ok(Landing::Entry { dir, name, hidden }) => self.go_local_entry(idx, dir, name, hidden),
            Ok(Landing::Missing { err, .. }) | Err(err) => self.status = Some(err),
        }
    }

    #[cfg(test)]
    pub(super) fn cd_running(&self) -> usize {
        self.cd_running.load(Ordering::SeqCst)
    }

    /// Block until the look-up has answered; the answer stays to be taken.
    #[cfg(test)]
    pub(super) fn cd_await_answer(&mut self) {
        let pending = self.cd_pending.as_mut().expect("a cd waits");
        let res = pending.rx.recv_timeout(Duration::from_secs(30));
        let (tx, rx) = mpsc::channel();
        tx.send(res.expect("an answer")).unwrap();
        pending.rx = rx;
    }

    /// Block until the pair check has answered; the answer stays to be taken.
    #[cfg(test)]
    pub(super) fn pair_await_answer(&mut self) {
        let answer = self.pair_rx.recv_timeout(Duration::from_secs(30));
        self.pair_tx.send(answer.expect("an answer")).unwrap();
    }

    #[cfg(all(test, unix))]
    pub(super) fn remote_running(&self) -> usize {
        self.remote_running.load(Ordering::SeqCst)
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
        // Only the one task slot is checked, on purpose: a file job running
        // does not stop going to a path.
        if self.task.is_some() {
            self.status = Some(busy_note().into());
            return;
        }
        let kind = BgKind::LocalGoto {
            panel: self.active,
            spot: self.spot(self.active),
        };
        self.start_goto(kind, move || BgResult::LocalGoto(lookup()));
    }

    /// Run a goto in the task slot and wait [`App::cd_wait`] for it, as `cd`
    /// does: after that the next input gives it up. Its thread counts with
    /// the `cd` look-ups, so that hung ones never pile up.
    fn start_goto(&mut self, kind: BgKind, work: impl FnOnce() -> BgResult + Send + 'static) {
        let count = match kind {
            BgKind::RemoteCd { .. } => &self.remote_running,
            _ => &self.cd_running,
        };
        if count.load(Ordering::SeqCst) >= CD_LOOKUPS {
            self.status = Some(unanswered_note().into());
            return;
        }
        count.fetch_add(1, Ordering::SeqCst);
        let running = WalkerGuard(Arc::clone(count));
        let (tx, rx) = mpsc::channel();
        let started = (self.cd_spawn)(Box::new(move || {
            // (dropped in the reverse order, also by a panic)
            let tx = tx;
            let running = running;
            let res = work();
            drop(running);
            let _ = tx.send(res);
        }));
        if let Err(e) = started {
            self.status = Some(format!("{}: {e}", lookup_died_note()));
            return;
        }
        let task = BgTask { rx, kind };
        self.status = Some(cd_waiting_note().into());
        let Ok(result) = task.rx.recv_timeout(self.cd_wait) else {
            self.task = Some(task);
            return;
        };
        match (task.kind, result) {
            (BgKind::LocalGoto { panel, spot }, BgResult::LocalGoto(res)) => {
                self.finish_local_goto(panel, &spot, res)
            }
            (
                BgKind::RemoteCd {
                    panel,
                    session,
                    spot,
                },
                BgResult::RemoteCd(res),
            ) => self.finish_remote_goto(panel, &session, &spot, res),
            _ => {}
        }
    }

    /// Go to the folder `dir` with the cursor on `name`, looked up on a
    /// worker (the journal's `o`).
    pub(super) fn go_to_recorded(&mut self, dir: PathBuf, name: OsString) {
        let kind = BgKind::LocalGoto {
            panel: self.active,
            spot: self.spot(self.active),
        };
        self.start_goto(kind, move || {
            BgResult::LocalGoto(recorded_landing(dir, name))
        });
    }

    /// The worker found where the typed path is: go there.
    pub(super) fn finish_local_goto(
        &mut self,
        idx: usize,
        spot: &Spot,
        res: Result<Landing, String>,
    ) {
        self.status = None;
        let docker = std::mem::take(&mut self.docker_goes);
        if self.goto_is_stale(idx, spot, None) {
            return;
        }
        let there = matches!(res, Ok(Landing::Dir(_) | Landing::Entry { .. }));
        let before = self.panels[idx].loading.as_ref().map(|r| r.id);
        // (Ctrl+G on a server's panel looks there: only the Docker window of
        // this computer brings one back)
        let away = docker && self.panels[idx].location.is_remote();
        match res {
            Err(e) => self.status = Some(e),
            Ok(Landing::Dir(dir)) if away => {
                self.change_computer(idx, Location::Local, dir, None);
            }
            Ok(Landing::Entry { dir, name, hidden }) if away => {
                let note = self.show_hidden_for(idx, hidden, &name.to_string_lossy());
                self.change_computer(idx, Location::Local, dir, Some(name));
                self.report_missing = Some(idx);
                if note.is_some() {
                    self.mark_hidden_load(idx);
                }
                self.status = note;
            }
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
        if docker && there {
            self.docker_went(idx, before);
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
        let kind = BgKind::RemoteCd {
            panel: self.active,
            session,
            spot: self.spot(self.active),
        };
        self.start_goto(kind, move || {
            BgResult::RemoteCd(remote_ops::resolve_goto_any(
                &sess, &cwd, &forms, missing_ok,
            ))
        });
    }

    /// Show the folder `dir` of the server with the cursor on `name`, without
    /// asking the server about them first: a name that is no text can not be
    /// put into what is asked.
    pub(super) fn goto_remote_entry(
        &mut self,
        session: Arc<RemoteSession>,
        dir: PathBuf,
        name: OsString,
    ) {
        if !session.is_alive() {
            self.status = Some(disconnected_msg().into());
            return;
        }
        if self.busy() {
            self.status = Some(busy_note().into());
            return;
        }
        let kind = BgKind::RemoteCd {
            panel: self.active,
            session,
            spot: self.spot(self.active),
        };
        self.start_goto(kind, move || {
            BgResult::RemoteCd(Ok(remote_ops::Goto {
                dir,
                focus: Some(name),
                missing: false,
            }))
        });
    }

    /// The worker answered: show the folder (with the cursor on the file).
    pub(super) fn finish_remote_goto(
        &mut self,
        panel: usize,
        session: &Arc<RemoteSession>,
        spot: &Spot,
        res: Result<remote_ops::Goto, String>,
    ) {
        self.clear_cd_note();
        let docker = std::mem::take(&mut self.docker_goes);
        if self.goto_is_stale(panel, spot, None) {
            return;
        }
        let same = self.panels[panel]
            .location
            .session()
            .is_some_and(|s| Arc::ptr_eq(s, session));
        let g = match res {
            // (the window's own server: the panel may be somewhere else)
            Ok(g) if same || docker => g,
            Ok(_) => {
                self.status = None; // the panel left that host meanwhile
                return;
            }
            Err(e) => {
                self.status = Some(one_line(&e));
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
        let before = self.panels[panel].loading.as_ref().map(|r| r.id);
        if same && focus.is_none() && g.dir == self.panels[panel].cwd {
            self.status = note;
            if docker {
                self.docker_went(panel, before);
            }
            return;
        }
        self.invalidate_probe();
        let has_focus = focus.is_some();
        if same {
            let id = self.next_id();
            let req = self.panels[panel].begin_change_dir(id, g.dir, focus, LoadKind::Enter);
            self.dispatch(panel, req);
        } else {
            let to = Location::Remote(Arc::clone(session));
            self.change_computer(panel, to, g.dir, focus);
        }
        if docker {
            self.docker_went(panel, before);
        }
        if has_focus {
            self.report_missing = Some(panel);
        }
        if turned_on {
            self.mark_hidden_load(panel);
        }
        self.status = note;
    }
}

fn busy_note() -> &'static str {
    crate::i18n::t("작업 진행 중", "Operation in progress")
}

pub(super) fn cd_waiting_note() -> &'static str {
    crate::i18n::t(
        "이동 중… (아무 키나 누르면 취소)",
        "Moving… (any key cancels)",
    )
}

fn cd_cancelled_note() -> &'static str {
    crate::i18n::t("이동 취소", "Move cancelled")
}

fn unanswered_note() -> &'static str {
    crate::i18n::t(
        "앞서 연 곳들이 아직 응답하지 않음",
        "Earlier places have not answered yet",
    )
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
