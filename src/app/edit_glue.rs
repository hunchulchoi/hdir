//! HDIR-14: the editor, on files here and on servers.

use super::*;

impl App {
    /// F4: queue an edit of the current file; the main loop runs it through
    /// [`App::run_edit`] (it needs the terminal handle).
    pub(super) fn open_editor(&mut self) {
        if self.pasted_key_refused() {
            return;
        }
        let panel = self.active_panel();
        let Some(path) = self.current_file() else {
            return;
        };
        match panel.location.session().cloned() {
            Some(session) => self.start_remote_access(session, path),
            None => self.edit_or_sudoedit(path),
        }
    }

    /// Edit hdir's config.toml, which is always this computer's, whatever
    /// the panel shows. An existing one is opened as F4 opens a file.
    pub(super) fn edit_config(&mut self) {
        if self.pasted_key_refused() {
            return;
        }
        let Some(dir) = self.config_dir.clone() else {
            return;
        };
        let path = config::config_file(&dir);
        self.pending_edit = None;
        // (on the UI thread, as F4's check is: `why_not` holds this off while
        // the folder does not answer)
        if path.is_dir() {
            self.status = Some(crate::tr!(
                "{}: 폴더라 편집할 수 없음",
                "{}: a folder, it cannot be edited",
                path.display()
            ));
            return;
        }
        // decided here alone: the worker makes no file that was there now
        let create = std::fs::symlink_metadata(&path).is_err();
        if create {
            self.queue_edit(&path);
        } else {
            self.edit_or_sudoedit(path);
        }
        let local = !self.active_panel().location.is_remote();
        if let Some(job) = self.pending_edit.as_mut() {
            job.listed &= local;
            job.config = Some(ConfigEdit {
                dir,
                create,
                recipes: false,
            });
        }
    }

    /// The config was edited and nothing is in the way: read it again.
    pub(super) fn reread_edited_config(&mut self) {
        if !self.config_reread || self.task.is_some() {
            return;
        }
        self.config_reread = false;
        self.reload_config();
        // the note goes with the answer of this reload, not of one that was
        // under way before (refused: it says why, and the note beside it)
        self.config_telling = self.config_note.take();
        if self.task.is_none() {
            self.tell_config_note();
        }
    }

    /// The reload has answered: what the edit had to say goes with it, and
    /// after a warning, which a long path must not push out of sight.
    pub(super) fn tell_config_note(&mut self) {
        if let Some(note) = self.config_telling.take() {
            let warned = !self.settings.warnings.is_empty();
            self.status = Some(match self.status.take() {
                Some(answer) if warned => format!("{answer} · {note}"),
                Some(answer) => format!("{note} · {answer}"),
                None => note,
            });
        }
    }

    /// Download `remote` on a worker; what happens next depends on `purpose`
    /// (see [`App::tick_task`]).
    pub(super) fn start_remote_fetch(
        &mut self,
        session: Arc<RemoteSession>,
        remote: PathBuf,
        purpose: FetchPurpose,
    ) {
        if self.pasted_key_refused() {
            return;
        }
        if self.busy() {
            self.status = Some(crate::i18n::t("작업 진행 중", "Operation in progress").into());
            return;
        }
        let for_edit = matches!(purpose, FetchPurpose::Edit | FetchPurpose::ViewerEdit);
        // (what came would be half of it, or the text of before)
        if for_edit && let Some(why) = self.saving_in(&session, std::slice::from_ref(&remote)) {
            self.status = Some(why);
            return;
        }
        let (r, sess) = (remote.clone(), Arc::clone(&session));
        self.task = Some(BgTask::spawn(
            BgKind::RemoteFetch {
                panel: self.active,
                session,
                remote,
                purpose,
            },
            move || BgResult::RemoteFetch(remote_ops::fetch(&sess, &r, for_edit)),
        ));
        self.status = Some(crate::i18n::t("내려받는 중…", "Downloading…").into());
    }

    /// The download for an F4 edit is done: queue the editor on the copy.
    pub(super) fn begin_remote_edit(
        &mut self,
        session: Arc<RemoteSession>,
        remote: PathBuf,
        copy: EditCopy,
        panel: usize,
        from_viewer: bool,
    ) {
        let Some(name) = remote.file_name().map(OsString::from) else {
            return;
        };
        let (visual, editor) = &self.editor_vars;
        match editor::editor_argv(visual.as_deref(), editor.as_deref(), &copy.local) {
            Ok(argv) => {
                self.status = None;
                let ticket = self.next_id();
                // the newest one wins: a copy it replaces was never edited
                if let Some(old) = self.waiting_edit.take()
                    && old.ctx.remote != remote
                {
                    let gone = crate::search_view::clean(&old.job.name.to_string_lossy());
                    let gone = crate::tr!("{gone} 편집 취소", "Edit of {gone} dropped");
                    self.status = Some(gone.clone());
                    self.waiting_instead = Some((Ticket::Edit(ticket), gone));
                }
                self.waiting_edit = Some(WaitingEdit {
                    ticket,
                    from_viewer,
                    job: EditJob {
                        argv,
                        panel,
                        name,
                        listed: true,
                        config: None,
                    },
                    ctx: RemoteEditCtx {
                        session,
                        remote,
                        copy,
                    },
                });
            }
            Err(e) => self.status = Some(e),
        }
    }

    /// Queue an edit of `path` (a file in the active panel's directory).
    pub(super) fn queue_edit(&mut self, path: &std::path::Path) {
        self.queue_edit_at(path, None);
    }

    /// [`queue_edit`](Self::queue_edit) with the editor told the line, when
    /// it is one that takes it.
    pub(super) fn queue_edit_at(&mut self, path: &std::path::Path, line: Option<usize>) {
        if self.pasted_key_refused() {
            return;
        }
        if let Err(why) = crate::platform::plain_only(path) {
            self.status = Some(why);
            return;
        }
        // the cursor goes back to the entry by its key: in a list that is
        // the path below the searched folder, not the bare name
        let key = self.active_panel().key_of(path);
        let listed = key.is_some();
        let Some(name) = key.or_else(|| path.file_name().map(OsString::from)) else {
            return;
        };
        self.server_ui.editing = false;
        let (visual, editor) = &self.editor_vars;
        match editor::editor_argv_at(visual.as_deref(), editor.as_deref(), path, line) {
            Ok(argv) => {
                self.status = (line.is_some() && !editor::takes_line(&argv[0].to_string_lossy()))
                    .then(|| {
                        crate::i18n::t(
                            "이 편집기는 줄 이동을 받지 않아 파일만 엶",
                            "This editor takes no line: the file only",
                        )
                        .to_string()
                    });
                self.pending_edit = Some(EditJob {
                    argv,
                    panel: self.active,
                    name,
                    listed,
                    config: None,
                });
            }
            Err(e) => self.status = Some(e),
        }
    }

    /// An editor wants the terminal: at once for one a key asked for; the
    /// one for a downloaded copy only once nothing is open that would take
    /// what is typed (an idle tool window over the panels does not count), so
    /// that the editor does not get it.
    pub fn has_pending_edit(&self) -> bool {
        // the editor the commit form itself asked for is not held by it
        let from_the_form = self.git_write.editing.is_some() && self.staying();
        (self.pending_edit.is_some() && (self.terminal_free() || from_the_form))
            || self.edit_is_late()
            || self.wiki_edit_is_ready()
    }

    /// The editor to start next comes from a worker's answer, long after the
    /// key: what has been typed since is not for it.
    pub fn edit_is_late(&self) -> bool {
        self.pending_edit.is_none()
            && self.terminal_free()
            && self
                .waiting_edit
                .as_ref()
                .is_some_and(|w| self.clear_for(w))
    }

    /// Nothing is open that was not already there when `w` was asked for.
    pub(super) fn clear_for(&self, w: &WaitingEdit) -> bool {
        let asked_here = w.from_viewer
            && self
                .viewer
                .as_ref()
                .is_some_and(|v| v.path == w.ctx.remote && !v.typing());
        let allowed = if asked_here { VIEWER_WINDOW } else { 0 };
        self.windows_in_the_way() & !allowed == 0
    }

    /// Run the queued edit: `suspend` leaves the TUI, calls the closure (which
    /// runs the editor) and re-enters; then the panels reload with the cursor
    /// kept on the edited file.
    pub fn run_edit(
        &mut self,
        suspend: impl FnOnce(&mut dyn FnMut() -> EditResult) -> std::io::Result<EditResult>,
    ) {
        let work = self.edit_work();
        self.run_here(work, suspend);
    }

    pub(super) fn edit_work(&mut self) -> Option<Work> {
        self.fail_box.hide();
        let (job, remote) = if let Some(job) = self.pending_edit.take() {
            if let Some(dir) = self.git_write.editing.take() {
                return Some(self.commit_editor_work(dir, job.argv));
            }
            (job, None)
        } else if let Some(w) = self.waiting_edit.take() {
            (w.job, Some(w.ctx))
        } else if self.wiki_edit_is_ready() {
            return self.wiki_edit_work();
        } else {
            return None;
        };
        if std::mem::take(&mut self.server_ui.editing) {
            // (after the editor: the list is read as it was saved)
            self.server_ui.reread = true;
        }
        let from = self.panels[job.panel].cwd.clone();
        let name = job.name.to_string_lossy();
        let title = crate::tr!("편집: {name}", "Edit: {name}");
        let work = Work::new(
            (job, remote),
            |(job, remote), hands| {
                if remote.is_some() {
                    hands.discard();
                }
                let made = match &job.config {
                    Some(ConfigEdit {
                        dir,
                        create: true,
                        recipes,
                    }) => match match recipes {
                        true => config::create_recipes(dir),
                        false => config::create_starter(dir),
                    } {
                        Ok(made) => made,
                        // (the editor was not started)
                        Err(why) => return (Err(why), None),
                    },
                    _ => None,
                };
                let came = (hands.editor)(&job.argv);
                // an editor that never ran leaves nothing behind
                if let (Some(file), Err(e)) = (&made, &came)
                    && crate::editor::did_not_start(e)
                {
                    let _ = std::fs::remove_file(file);
                    return (came, None);
                }
                let ran = came
                    .as_ref()
                    .err()
                    .is_none_or(|e| !crate::editor::did_not_start(e));
                (came, ran.then_some(made.is_some()))
            },
            move |app, (job, remote), came, left| {
                // `ran`: the editor did, and whether the file was made for it
                let (came, ran) = match came {
                    Some((came, ran)) => (Some(came), ran),
                    None => (None, None),
                };
                // read again after an editor that ran, whether or not the
                // screen came back: it may have saved
                let recipes = job.config.as_ref().is_some_and(|edit| edit.recipes);
                let after = (job.config.as_ref().zip(ran))
                    .map(|(edit, made)| (config::config_file(&edit.dir), made));
                let failed = came.as_ref().and_then(|r| r.clone().err());
                let unrestored = left.as_ref().err().map(restore_failed);
                app.edited(job, remote, &from, left.map(|()| or_not_run(came)));
                if recipes {
                    return app.recipes_edited();
                }
                let Some((path, made)) = after else {
                    return;
                };
                let made = made.then(|| {
                    crate::tr!(
                        "설정 파일을 새로 만들었습니다: {}",
                        "Made a new config file: {}",
                        path.display()
                    )
                });
                let said: Vec<String> = [made, failed, unrestored].into_iter().flatten().collect();
                app.config_note = (!said.is_empty()).then(|| said.join(" · "));
                app.config_reread = true;
                app.reread_edited_config();
            },
        );
        Some(work.titled(title))
    }

    /// The editor is done; `from` is the folder the panel showed then.
    pub(super) fn edited(
        &mut self,
        job: EditJob,
        remote: Option<RemoteEditCtx>,
        from: &Path,
        outcome: std::io::Result<EditResult>,
    ) {
        if crate::platform::same_dir(&self.panels[1 - job.panel].cwd, from)
            || self.panels[1 - job.panel].is_list()
        {
            self.reload_after_op(1 - job.panel, None);
        }
        let name = job.name.to_string_lossy().into_owned();
        if let Ok(Err(e)) = &outcome
            && crate::editor::did_not_start(e)
        {
            self.tell_item_failure(
                crate::i18n::t("편집기 실행 실패", "Editor not started"),
                &name,
                e,
            );
        }
        if let Some(path) = self.viewer.as_ref().map(|v| v.path.clone()) {
            self.start_viewer_load(path); // show what the editor saved
        }
        self.reload_git();
        // a late editor: the panel may have moved on since the key, and a
        // file of the same name elsewhere is not the one that was edited
        let still_there = crate::platform::same_dir(&self.panels[job.panel].cwd, from);
        let listed = job.listed && still_there;
        let focus = remote.as_ref().map_or(listed, |ctx| {
            let p = &self.panels[job.panel];
            p.location
                .session()
                .is_some_and(|s| s.name == ctx.session.name)
                && ctx.remote.parent() == Some(p.cwd.as_path())
        });
        // (a server's file is not an entry to stand on)
        let server = self.server_ui.reread;
        self.reload_after_op(job.panel, (focus && !server).then_some(job.name));
        if std::mem::take(&mut self.server_ui.reread) {
            self.read_hosts_anew();
        }
        let edited = outcome.as_ref().is_ok_and(Result::is_ok);
        let mut status = match outcome {
            Ok(Ok(())) => crate::tr!("편집 완료: {name}", "Edited: {name}"),
            Ok(Err(msg)) => msg,
            Err(e) => restore_failed(&e),
        };
        if let Some(ctx) = remote {
            // Even after an editor error the user may have saved: a worker
            // hashes the copy and uploads it if the content changed.
            let editor_status = std::mem::replace(
                &mut status,
                crate::tr!("변경 확인 중…: {name}", "Checking changes…: {name}"),
            );
            self.start_upload(ctx, name.clone(), edited, editor_status);
            if self.uploads.last().is_some_and(|u| u.hold.is_some()) {
                status = crate::tr!(
                    "저장 기다림: {name} (도는 작업이 끝나면 올림)",
                    "Save waits: {name} (uploaded once the running job is over)"
                );
            }
        }
        self.status = Some(status);
    }
}

fn restore_failed(e: &std::io::Error) -> String {
    crate::tr!("터미널 복귀 실패: {e}", "Terminal restore failed: {e}")
}
