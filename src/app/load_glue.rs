//! Reading folders on workers, and what a panel shows after a change.

use super::*;

/// What to say when the entry a search found is not in the folder's
/// listing. The listing may lack it for more reasons than that it is gone
/// (items that could not be read): a read error already on the panel is
/// the better answer and is kept.
pub(super) fn not_in_list_note(name: &str, read_error: Option<&str>) -> Option<String> {
    if read_error.is_some() {
        return None;
    }
    Some(crate::tr!(
        "목록에 없음: {}",
        "Not in the list: {}",
        crate::search_view::clean(name)
    ))
}

impl App {
    pub(super) fn next_id(&mut self) -> u64 {
        self.next_load_id += 1;
        self.next_load_id
    }

    /// Hand a panel's pending load request to the background loader.
    pub(super) fn dispatch(&mut self, idx: usize, req: LoadRequest) {
        if req.kind != LoadKind::Reload {
            self.note_panel_moved(idx);
        }
        self.send_load(idx, req);
    }

    /// [`App::dispatch`] for a request that moves the panel nowhere new.
    pub(super) fn send_load(&mut self, idx: usize, req: LoadRequest) {
        let hidden = self.panels[idx].show_hidden;
        // Local panels use the loader's default reader; remote ones list over
        // ssh, archives from their entry list. A request may read from
        // another place than the panel is in now (into or out of an archive).
        let from = req
            .location
            .clone()
            .unwrap_or_else(|| self.panels[idx].location.clone());
        let vfs: Option<Arc<dyn crate::vfs::Vfs>> = match &from {
            Location::Local => None,
            // a list reads its own files again, never the searched folder
            Location::List(_) => Some(Arc::new(self.panels[idx].list_vfs())),
            other => Some(other.vfs()),
        };
        self.loader.request_vfs(idx, req.id, req.dir, hidden, vfs);
    }

    /// Start an async reload of panel `idx` (cursor on `focus` if given).
    pub(super) fn reload_panel(&mut self, idx: usize, focus: Option<OsString>) {
        let id = self.next_id();
        let req = self.panels[idx].begin_reload(id, focus);
        self.dispatch(idx, req);
    }

    /// What identifies the entry under panel `idx`'s cursor for a preview.
    fn cursor_sig(
        &self,
        idx: usize,
    ) -> Option<(OsString, EntryKind, u64, Option<std::time::SystemTime>)> {
        let e = self.panels[idx].current()?;
        Some((e.os_name.clone(), e.kind.clone(), e.size, e.modified))
    }

    /// Reload panel `idx` because its folder changed on disk.
    pub(super) fn reload_panel_quiet(&mut self, idx: usize) {
        let id = self.next_id();
        let req = self.panels[idx].begin_auto_reload(id);
        self.dispatch(idx, req);
    }

    /// Apply finished directory loads; returns true when anything changed.
    pub(super) fn drain_loads(&mut self) -> bool {
        let mut changed = false;
        for res in self.loader.try_results() {
            let id = res.id;
            let Some(idx) = self
                .panels
                .iter()
                .position(|p| p.loading.as_ref().is_some_and(|r| r.id == id))
            else {
                continue; // superseded
            };
            let kind = self.panels[idx].loading.as_ref().map(|r| r.kind);
            let quiet = self.panels[idx].loading.as_ref().is_some_and(|r| r.quiet);
            let cursor_before = self.cursor_sig(idx);
            let selected_before = self.panels[idx].selected.len();
            // `cd -` needs a real folder, not a path inside an archive
            let before_real = self.panels[idx].real_cwd();
            let server = |app: &App| app.panels[idx].location.session().map(Arc::as_ptr);
            let before_server = server(self);
            let failed = res.result.is_err();
            let still_there = res.still_there;
            let above = res.dir.parent().map(std::path::Path::to_path_buf);
            if self.panels[idx].finish_load(res) {
                changed = true;
                // (a move that failed leaves the window its keys, and says why)
                if let Some((kind, _)) = self.window_jump.take_if(|(_, l)| *l == id)
                    && !failed
                {
                    self.tool_hands_over(kind, idx);
                }
                self.cd_load_ended(idx, id);
                // only a change of real folder counts: going into an archive,
                // around in it and out again is not a trip somewhere else
                if server(self) != before_server {
                    // (`cd -` is for one computer)
                    self.prev_dirs[idx] = None;
                    if before_server.is_none() {
                        self.local_cwds[idx] = Some(before_real);
                    }
                } else if self.panels[idx].real_cwd() != before_real {
                    self.prev_dirs[idx] = Some(before_real);
                }
                if !quiet {
                    self.preview_refresh();
                } else {
                    // a folder watcher's reload: the preview only moves when
                    // the file under the cursor is not the one it showed
                    if idx == self.active && cursor_before != self.cursor_sig(idx) {
                        self.preview_refresh();
                    } else if idx == self.active {
                        self.reread_local_note();
                    }
                    let lost = selected_before.saturating_sub(self.panels[idx].selected.len());
                    // not while hdir's own job runs: those files are its work
                    if lost > 0 && !self.busy() {
                        self.status = Some(crate::tr!(
                            "선택한 항목 {lost}개가 사라짐",
                            "{lost} selected item(s) disappeared"
                        ));
                    }
                }
                if idx == self.active
                    && kind != Some(LoadKind::Reload)
                    && let Some(err) = self.panels[idx].error.clone()
                {
                    self.status = Some(err);
                }
                if idx == self.active
                    && kind == Some(LoadKind::Enter)
                    && let Some(note) = self.panels[idx].location.archive().and_then(|a| a.notice())
                {
                    self.status = Some(note);
                }
                if idx == self.active
                    && self.panels[idx]
                        .location
                        .session()
                        .is_some_and(|s| !s.is_alive())
                {
                    self.status = Some(disconnected_msg().into());
                }
                // (only the load that goto started: another one that replaced it
                // leaves the flag on, the safe side)
                if self.goto_hidden[idx].take_if(|l| *l == id).is_some()
                    && self.panels[idx].error.is_some()
                {
                    self.panels[idx].show_hidden = false;
                }
                let missed = self.panels[idx].focus_missed.take();
                if self.report_missing == Some(idx) {
                    self.report_missing = None;
                    if let Some(note) = missed.and_then(|n| {
                        not_in_list_note(&n.to_string_lossy(), self.panels[idx].error.as_deref())
                    }) {
                        self.status = Some(note);
                    }
                }
                if std::mem::take(&mut self.panels[idx].reload_after_load) {
                    self.reload_panel(idx, None);
                }
                let again = self.asked_again[idx].take_if(|l| *l == id).is_some();
                match kind {
                    _ if !failed => self.settle_left(idx, id),
                    Some(LoadKind::Reload) if !still_there => self.leave_removed(idx),
                    Some(LoadKind::Reload) => {}
                    // the folder a list goes back to is gone (renamed in the
                    // list, say): the nearest one above it
                    Some(LoadKind::Parent) if !still_there && self.panels[idx].is_list() => {
                        if let Some(dir) = above.filter(|_| self.panels[idx].loading.is_none()) {
                            let id = self.next_id();
                            let kind = LoadKind::Parent;
                            let req = self.panels[idx].begin_change_dir(id, dir, None, kind);
                            self.dispatch(idx, req);
                        }
                    }
                    // the folder that could not be entered says nothing about
                    // the one still shown: look at that one
                    _ if self.panels[idx].loading.is_none() && self.panels[idx].may_be_gone() => {
                        self.reload_panel(idx, None);
                    }
                    _ => {}
                }
                // a move asked again after a reconnect failed: what is shown
                // was read before the connection was lost
                if again && failed && self.panels[idx].loading.is_none() {
                    self.reload_panel(idx, None);
                }
            }
        }
        // disk space trails its listing (so after it here, even when both
        // came at once); a panel that moved on drops it
        for sp in self.loader.try_spaces() {
            if let Some(p) = self.panels.get_mut(sp.key) {
                changed |= p.set_space(sp.id, &sp.dir, sp.space);
            }
        }
        changed
    }

    /// A remote download finished: edit it, or run the program chosen for it.
    pub(super) fn finish_fetch(
        &mut self,
        panel: usize,
        session: Arc<RemoteSession>,
        remote: PathBuf,
        purpose: FetchPurpose,
        res: Result<EditCopy, String>,
    ) {
        let copy = match res {
            Ok(c) => c,
            Err(e) => {
                let name = remote.display().to_string();
                self.tell_item_failure(
                    crate::i18n::t("내려받기 실패", "Download failed"),
                    &name,
                    &e,
                );
                self.status = Some(crate::tr!("오류: {e}", "Error: {e}"));
                return;
            }
        };
        let open = !crate::temp_copy::is_private(&copy.dir);
        match purpose {
            FetchPurpose::Edit => self.begin_remote_edit(session, remote, copy, panel, false),
            FetchPurpose::ViewerEdit => {
                self.begin_remote_edit(session, remote, copy, panel, true);
            }
            FetchPurpose::Rule(rule) => {
                let EditCopy { dir, local, .. } = copy;
                self.open_copy = open;
                let queued = self.run_rule(&rule, local);
                self.open_copy = false;
                self.adopt_temp(dir, queued);
            }
            FetchPurpose::System => {
                let EditCopy { dir, local, .. } = copy;
                self.open_copy = open;
                let queued = self.run_system(local);
                self.open_copy = false;
                self.adopt_temp(dir, queued);
            }
        }
    }

    /// Tie a downloaded copy's lifetime to the program started on it: a
    /// foreground run removes it afterwards, a background opener keeps it
    /// until the app exits, a failed start removes it right away.
    fn adopt_temp(&mut self, dir: crate::temp_copy::Folder, started: bool) {
        if !started {
            return;
        }
        match self.pending_run.take() {
            Some(mut job) => {
                job.temp = Some(dir);
                let ticket = self.next_id();
                if let Some((_, old)) = self.waiting_run.take()
                    && old.key != job.key
                {
                    let gone = crate::search_view::clean(&old.name.to_string_lossy());
                    let gone = crate::tr!("{gone} 실행 취소", "{gone} will not be run");
                    self.status = Some(gone.clone());
                    self.waiting_instead = Some((Ticket::Run(ticket), gone));
                }
                self.waiting_run = Some((ticket, job));
            }
            None => self.keep_temp.push(dir),
        }
    }

    /// A job deleted or moved away `gone` on `host` (`None`: this
    /// computer). A panel inside one of them goes to the folder above once
    /// the reload that follows finds its folder gone (the loader looks, not
    /// the UI thread).
    pub(super) fn follow_removed(&mut self, host: Option<&str>, gone: &[PathBuf]) {
        for panel in &mut self.panels {
            if panel.location.session().map(|s| s.name.as_str()) == host {
                panel.watch_removed(gone);
            }
        }
    }

    /// Panel `idx` finished the load `id`: when that took it out of a folder
    /// that vanished, the cursor goes to where the folder was.
    fn settle_left(&mut self, idx: usize, id: u64) {
        if let Some((_, gone)) = self.leaving[idx].take_if(|l| l.0 == id) {
            self.panels[idx].cursor_where(&gone);
        }
    }

    /// The folder of panel `idx` is not there any more: when a job took it
    /// away, go to the folder above. (A server that does not answer tells
    /// nothing about the folder.)
    fn leave_removed(&mut self, idx: usize) {
        let session = self.panels[idx].location.session();
        if session.is_some_and(|s| !s.is_alive()) {
            return;
        }
        if let Some((dir, gone)) = self.panels[idx].take_folder_above() {
            let id = self.next_id();
            let req = self.panels[idx].begin_change_dir(id, dir, None, LoadKind::Parent);
            self.leaving[idx] = Some((id, gone));
            self.dispatch(idx, req);
        }
    }

    pub(super) fn reload_both(&mut self) {
        for i in 0..2 {
            self.reload_after_op(i, None);
        }
    }

    /// Reload after a finished task/job. A panel that is already navigating
    /// (Enter/Parent) keeps its pending load: it reads the directory fresh anyway
    /// and a reload would supersede the navigation.
    pub(super) fn reload_after_op(&mut self, idx: usize, focus: Option<OsString>) {
        let navigating = self.panels[idx]
            .loading
            .as_ref()
            .is_some_and(|r| r.kind != LoadKind::Reload);
        if navigating {
            // Reload as soon as the navigation lands so the task's changes show.
            self.panels[idx].reload_after_load = true;
        } else {
            self.reload_panel(idx, focus);
        }
    }

    /// Reload panel `idx` (cursor on `focus` if given) and the other panel when
    /// it shows the same directory `dir`, then set the status.
    pub(super) fn after_fs_op(
        &mut self,
        idx: usize,
        dir: &std::path::Path,
        focus: Option<impl AsRef<OsStr>>,
        status: String,
    ) {
        let same_source = self.panels[idx].location.vfs().source_key()
            == self.panels[1 - idx].location.vfs().source_key();
        if same_source
            && (crate::platform::same_dir(&self.panels[1 - idx].cwd, dir)
                || self.panels[1 - idx].is_list())
        {
            self.reload_after_op(1 - idx, None);
        }
        self.reload_after_op(idx, focus.map(|f| f.as_ref().to_os_string()));
        self.status = Some(status);
    }

    /// Run a navigation action on the active panel, clearing stale status and
    /// surfacing any panel error afterwards.
    pub(super) fn navigate(&mut self, f: impl FnOnce(&mut Panel)) {
        if self.task.is_none() {
            self.status = None;
        }
        f(self.active_panel_mut());
        self.show_panel_error();
    }

    pub(super) fn show_panel_error(&mut self) {
        if let Some(err) = self.active_panel().error.clone() {
            self.status = Some(err);
        }
    }
}
