//! HDIR-28/29: opening a file by its extension.

use super::*;

impl App {
    // ---- extension associations (HDIR-28/29) ----

    /// Enter on a file: its rule, else text -> viewer / other -> system opener.
    pub(super) fn activate_file(&mut self, path: PathBuf) {
        let Some(name) = path.file_name() else {
            return;
        };
        if self.active_panel().location.is_archive() {
            self.view_archive_entry();
            return;
        }
        let session = self.active_panel().location.session().cloned();
        let rule = self.settings.assoc.find(name).cloned();
        let mut note = None;
        // an archive opens as a folder, unless the user made a rule for it
        if rule.is_none()
            && let Some(kind) = crate::archive::kind_of(&name.to_string_lossy())
        {
            if session.is_none() {
                self.open_archive(path, kind);
                return;
            }
            let said: String = crate::i18n::t(
                "원격 압축 파일 탐색은 아직 지원하지 않음 (로컬만)",
                "Browsing archives is local-only for now",
            )
            .into();
            self.status = Some(said.clone());
            note = Some(said);
        }
        if let Some(rule) = rule {
            match session {
                Some(s) => self.start_remote_fetch(s, path, FetchPurpose::Rule(rule)),
                None => {
                    self.run_rule(&rule, path);
                }
            }
            return;
        }
        self.probe_gen += 1;
        let req = ProbeReq {
            id: self.probe_gen,
            path,
            active: self.active,
            cwd: self.active_panel().cwd.clone(),
            session,
            note,
            pasted: self.key_is_pasted(),
        };
        if self.probe.is_some() {
            // One probe at a time: the newest request replaces any waiting one.
            self.probe_next = Some(req);
        } else {
            self.start_probe(req);
        }
    }

    /// Open the archive file `path` in the active panel as a folder.
    fn open_archive(&mut self, path: PathBuf, kind: crate::archive::Kind) {
        self.invalidate_probe();
        self.status = None;
        let id = self.next_id();
        let req = self.active_panel_mut().begin_open_archive(id, path, kind);
        self.dispatch(self.active, req);
    }

    /// Drop every pending text probe's result (a newer action took over).
    pub(super) fn invalidate_probe(&mut self) {
        self.probe_gen += 1;
        self.probe_next = None;
    }

    fn start_probe(&mut self, req: ProbeReq) {
        let (tx, rx) = mpsc::channel();
        let probe = Arc::clone(&self.text_probe);
        let target = req.path.clone();
        let session = req.session.clone();
        let spawned = std::thread::Builder::new()
            .name("hdir-probe".into())
            .spawn(move || {
                let _ = tx.send(match session {
                    Some(s) => remote_ops::probe_text(&s, &target),
                    None => probe(&target),
                });
            });
        match spawned {
            Ok(_) => self.probe = Some(ProbeLoad { rx, req }),
            Err(e) => {
                self.status = Some(crate::tr!(
                    "오류: 파일 형식 확인 실패: {e}",
                    "Error: file type check failed: {e}"
                ))
            }
        }
    }

    /// Whether the UI is still where `req` was made.
    fn probe_state_holds(&self, req: &ProbeReq) -> bool {
        req.id == self.probe_gen
            && self.dialog.is_none()
            && self.screen.is_none()
            && self.viewer.is_none()
            && self.menu.is_none()
            && self.active == req.active
            && self.panels[req.active].cwd == req.cwd
            && match (self.panels[req.active].location.session(), &req.session) {
                (None, None) => true,
                (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                _ => false,
            }
    }

    /// Apply a finished text probe; true when the screen changed.
    pub(super) fn tick_probe(&mut self) -> bool {
        let Some(load) = self.probe.as_ref() else {
            return false;
        };
        let result = match load.rx.try_recv() {
            Ok(r) => r,
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => {
                Err(crate::i18n::t("파일 형식 확인 실패", "File type check failed").into())
            }
        };
        let Some(load) = self.probe.take() else {
            return false;
        };
        let mut changed = false;
        if self.probe_state_holds(&load.req) {
            changed = true;
            let path = load.req.path;
            let session = load.req.session;
            let note = load.req.note;
            match result {
                Ok(is_text) => match (assoc::default_action(is_text), session) {
                    (DefaultAction::View, None) => self.view_path(path),
                    (DefaultAction::View, Some(s)) => self.view_remote(s, path),
                    // (the answer of a worker: the key is over)
                    (DefaultAction::OpenWithSystem, _) if load.req.pasted => {
                        self.status = Some(pasted_glue::came_together());
                    }
                    (DefaultAction::OpenWithSystem, None) => {
                        self.run_system(path);
                    }
                    (DefaultAction::OpenWithSystem, Some(s)) => {
                        self.start_remote_fetch(s, path, FetchPurpose::System);
                    }
                },
                Err(e) if e == remote_ops::special_file() => self.status = Some(e),
                Err(e) => {
                    let name = path.file_name().unwrap_or_default().to_string_lossy();
                    self.status = Some(crate::tr!("오류: {name}: {e}", "Error: {name}: {e}"));
                }
            }
            if let Some(note) = note {
                self.status = Some(match self.status.take() {
                    Some(s) => format!("{note} · {s}"),
                    None => note,
                });
            }
        }
        if let Some(next) = self.probe_next.take()
            && next.id == self.probe_gen
        {
            self.start_probe(next);
            changed = true;
        }
        changed
    }

    /// Returns whether a program was queued or started.
    pub(super) fn run_rule(&mut self, rule: &AssocRule, path: PathBuf) -> bool {
        if let Err(why) = crate::platform::plain_only(&path) {
            self.status = Some(why);
            return false;
        }
        let cwd = self.run_cwd(&path);
        match assoc::plan_run(rule, &path, &cwd, &self.shell) {
            Ok((plan, mode)) => self.launch(plan, mode, rule.cmd.clone(), &path, cwd),
            Err(e) => {
                self.status = Some(e);
                false
            }
        }
    }

    pub(super) fn run_system(&mut self, path: PathBuf) -> bool {
        if let Err(why) = crate::platform::plain_only(&path) {
            self.status = Some(why);
            return false;
        }
        let cwd = self.run_cwd(&path);
        match assoc::system_opener_argv(&path) {
            Ok(argv) => self.launch(
                argv.into(),
                RunMode::Background,
                assoc::system_opener().into(),
                &path,
                cwd,
            ),
            Err(e) => {
                self.status = Some(e);
                false
            }
        }
    }

    /// Open the online GitHub README in the system default web browser. What
    /// goes wrong is said with the address, which can be opened by hand.
    pub(super) fn open_readme_in_browser(&mut self) {
        let url = crate::README_URL;
        if self.settings.offline {
            let leader = &self.settings.leader;
            let said =
                config::offline_msg(&match leader.path_text(Context::Panel, Action::Readme) {
                    Some(path) => crate::tr!(
                        "GitHub를 열지 않음. 내장 README는 도움말의 F2나 {path}",
                        "GitHub is not opened. The built-in README: F2 in the help, or {path}"
                    ),
                    None => crate::i18n::t(
                        "GitHub를 열지 않음. 내장 README는 도움말의 F2",
                        "GitHub is not opened. The built-in README: F2 in the help",
                    )
                    .to_string(),
                });
            if let Some(v) = self.viewer.as_mut() {
                v.notice = Some(said.clone());
            }
            self.status = Some(said);
            return;
        }
        let failed = move |e: &str| {
            crate::tr!(
                "브라우저를 열지 못함 ({e}): {url}",
                "Could not open a browser ({e}): {url}"
            )
        };
        let said = match crate::launcher::url_opener_argv(url) {
            Ok(argv) => {
                let launcher = Arc::clone(&self.launcher);
                let tx = self.spawn_tx.clone();
                std::thread::spawn(move || {
                    let late = tx.clone();
                    // (the code of `rundll32` means nothing)
                    let on_exit = move |code: Option<i32>| {
                        if let Some(c) = code.filter(|&c| c != 0 && cfg!(not(windows))) {
                            let _ =
                                late.send(failed(&crate::tr!("종료 코드 {c}", "exit code {c}")));
                        }
                    };
                    let cwd = std::env::temp_dir();
                    if let Err(e) = launcher.spawn_watched(&argv, &cwd, Box::new(on_exit)) {
                        let _ = tx.send(failed(&e));
                    }
                });
                crate::i18n::t("브라우저로 README 여는 중…", "Opening README in browser…").into()
            }
            Err(e) => failed(&e),
        };
        if let Some(v) = self.viewer.as_mut() {
            v.notice = Some(said.clone());
        }
        self.status = Some(said);
    }

    /// Programs run in the directory holding the file (the active panel's cwd).
    pub(super) fn run_cwd(&self, path: &Path) -> PathBuf {
        path.parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map_or_else(|| self.active_panel().cwd.clone(), Path::to_path_buf)
    }

    pub(super) fn launch(
        &mut self,
        plan: assoc::Plan,
        mode: RunMode,
        label: String,
        path: &Path,
        cwd: PathBuf,
    ) -> bool {
        self.launch_with_shown(plan, mode, label, None, path, cwd)
    }

    pub(super) fn launch_with_shown(
        &mut self,
        plan: assoc::Plan,
        mode: RunMode,
        label: String,
        shown_override: Option<String>,
        path: &Path,
        cwd: PathBuf,
    ) -> bool {
        if self.pasted_key_refused() {
            return false;
        }
        let name = path.file_name().map(OsString::from).unwrap_or_default();
        if mode == RunMode::Background {
            // spawn() and a script in a slow temp folder can take long (PATH
            // search, a hung mount): keep them off the UI thread and report through `tick`.
            let launcher = Arc::clone(&self.launcher);
            let tx = self.spawn_tx.clone();
            let shown = shown_override.unwrap_or_else(|| name.to_string_lossy().into_owned());
            let open_copy = self.open_copy;
            let scripts = Arc::clone(&self.scripts);
            let err_label = label.clone();
            let failures = Arc::clone(&self.launch_failures);
            let spawned = std::thread::Builder::new()
                .name("hdir-spawn".into())
                .spawn(move || {
                    let started = plan.prepare(&scripts).and_then(|(argv, script)| {
                        let (tx, label, left) = (tx.clone(), err_label.clone(), script.clone());
                        let failures = Arc::clone(&failures);
                        let on_exit = move |code: Option<i32>| {
                            assoc::remove_script(left);
                            // a background program has no screen to say it on
                            let why = code.and_then(|c| {
                                assoc::guard_msg(c).map(str::to_string).or_else(|| {
                                    launcher::shell_could_not_start(c)
                                        .then(|| crate::tr!("종료 코드 {c}", "Exit code {c}"))
                                })
                            });
                            if let Some(e) = why {
                                fail_glue::note_not_started(&failures, &label, &e);
                                let _ = tx
                                    .send(crate::tr!("오류: {label}: {e}", "Error: {label}: {e}"));
                            }
                        };
                        launcher
                            .spawn_watched(&argv, &cwd, Box::new(on_exit))
                            .inspect_err(|_| assoc::remove_script(script))
                    });
                    let msg = match started {
                        Ok(()) => crate::tr!("실행: {shown}", "Run: {shown}"),
                        Err(e) => {
                            fail_glue::note_not_started(&failures, &err_label, &e);
                            crate::tr!("오류: {err_label}: {e}", "Error: {err_label}: {e}")
                        }
                    };
                    let msg = match scripts.note() {
                        Some(note) => format!("{msg} · {note}"),
                        None => msg,
                    };
                    let _ = tx.send(crate::temp_copy::with_note(msg, open_copy));
                });
            if let Err(e) = spawned {
                self.tell_not_started(&label, &e.to_string());
                self.status = Some(crate::tr!("오류: {label}: {e}", "Error: {label}: {e}"));
                return false;
            }
            return true;
        }
        self.status = None;
        self.pending_run = Some(RunJob {
            plan,
            cwd,
            mode,
            panel: self.active,
            key: self
                .active_panel()
                .key_of(path)
                .unwrap_or_else(|| name.clone()),
            name,
            label,
            temp: None,
        });
        true
    }

    pub(super) fn run_choice(
        &mut self,
        choice: &OpenChoice,
        path: PathBuf,
        session: Option<Arc<RemoteSession>>,
    ) {
        match (choice, session) {
            (OpenChoice::Rule(rule), None) => {
                self.run_rule(rule, path);
            }
            (OpenChoice::Rule(rule), Some(s)) => {
                self.start_remote_fetch(s, path, FetchPurpose::Rule(rule.clone()));
            }
            (OpenChoice::System, None) => {
                self.run_system(path);
            }
            (OpenChoice::System, Some(s)) => {
                self.start_remote_fetch(s, path, FetchPurpose::System);
            }
            (OpenChoice::Viewer, None) => self.view_path(path),
            (OpenChoice::Viewer, Some(s)) => self.view_remote(s, path),
        }
    }

    /// Shift+Enter / Ctrl+O / F9 item: choose how to open the current file.
    pub(super) fn open_with_menu(&mut self) {
        self.status = None;
        self.invalidate_probe();
        let Some(path) = self.current_file() else {
            return;
        };
        let mut items = Vec::new();
        let mut choices = Vec::new();
        if let Some(name) = path.file_name() {
            for rule in self.settings.assoc.candidates(name) {
                items.push(rule.name.clone().unwrap_or_else(|| rule.cmd.clone()));
                choices.push(OpenChoice::Rule(rule.clone()));
            }
        }
        items.push(system_choice());
        choices.push(OpenChoice::System);
        items.push(self.viewer_choice());
        choices.push(OpenChoice::Viewer);
        self.menu = Some(OpenMenu {
            menu: Menu::new(choose_program_title(), items, 0),
            kind: MenuKind::OpenWith {
                path,
                choices,
                session: self.active_panel().location.session().cloned(),
            },
        });
    }

    pub fn has_pending_run(&self) -> bool {
        let queued = self.pending_run.is_some()
            || self.pending_update.is_some()
            || self.pending_packages.is_some()
            || self.plugin_acts.screen.is_some();
        (queued && self.terminal_free()) || self.run_is_late()
    }

    /// [`edit_is_late`](Self::edit_is_late) for the program on a downloaded
    /// copy.
    pub fn run_is_late(&self) -> bool {
        self.pending_run.is_none()
            && self.waiting_run.is_some()
            && self.terminal_free()
            && self.windows_in_the_way() == 0
    }

    /// Run the queued association program: `suspend` leaves the TUI, calls the
    /// closure (which runs the program, and for `wait` rules reads a key) and
    /// re-enters; then the panels showing that directory reload.
    pub fn run_pending(
        &mut self,
        suspend: impl FnOnce(&mut dyn FnMut() -> EditResult) -> std::io::Result<EditResult>,
    ) {
        let work = self.run_work();
        self.run_here(work, suspend);
    }

    pub(super) fn run_work(&mut self) -> Option<Work> {
        self.fail_box.hide();
        let late = self.run_is_late();
        let (job, fetched) = if let Some(job) = self.pending_run.take() {
            (job, false)
        } else if let Some((_, job)) = self.waiting_run.take_if(|_| late) {
            (job, true)
        } else if self.pending_packages.is_some() {
            return self.packages_work();
        } else if self.plugin_acts.screen.is_some() {
            return self.plugin_screen_work();
        } else {
            return self.update_work();
        };
        let title = format!("{}: {}", job.label, job.name.to_string_lossy());
        let scripts = Arc::clone(&self.scripts);
        let work = Work::new(
            job,
            move |job, hands| {
                if fetched {
                    hands.discard();
                }
                let launcher = &hands.launcher;
                // nothing ran: no output to wait for
                let (argv, script) = match job.plan.clone().prepare(&scripts) {
                    Ok(a) => a,
                    Err(e) => return (Err(e.clone()), Some(e)),
                };
                let mut not_started = None;
                let r = launcher.run(&argv, &job.cwd).map_err(|e| {
                    let never_ran = launcher::did_not_start(&e);
                    let guard = crate::launcher::exit_code_of(&e).and_then(assoc::guard_msg);
                    let said = guard.map_or(e, str::to_string);
                    if never_ran {
                        not_started = Some(said.clone());
                    }
                    said
                });
                assoc::remove_script(script);
                if job.mode == RunMode::Wait {
                    launcher.wait_key();
                }
                (r, not_started)
            },
            |app, job, came, left| {
                let (result, not_started) = came.unzip();
                let outcome = left.map(|()| or_not_run(result));
                app.program_ran(&job, not_started.flatten(), outcome);
            },
        );
        Some(work.titled(title))
    }

    /// The program is done; `not_started`: why it did not even begin.
    fn program_ran(
        &mut self,
        job: &RunJob,
        not_started: Option<String>,
        outcome: std::io::Result<EditResult>,
    ) {
        for i in 0..2 {
            // a list holds files of many folders: the program may have
            // changed any of them; returning from a companion TUI reloads both.
            if self.companion.is_some()
                || crate::platform::same_dir(&self.panels[i].cwd, &job.cwd)
                || self.panels[i].is_list()
            {
                let focus = (i == job.panel).then(|| job.key.clone());
                self.reload_after_op(i, focus);
            }
        }
        self.reload_git();
        self.reload_companion();
        let name = job.name.to_string_lossy();
        if let Some(why) = not_started {
            self.tell_not_started(&job.label, &why);
        }
        let told = match outcome {
            Ok(Ok(())) => crate::tr!("실행 완료: {name}", "Finished: {name}"),
            Ok(Err(e)) => crate::tr!("오류: {}: {e}", "Error: {}: {e}", job.label),
            Err(e) => crate::tr!("터미널 복귀 실패: {e}", "Terminal restore failed: {e}"),
        };
        let told = match self.scripts.note() {
            Some(note) => format!("{told} · {note}"),
            None => told,
        };
        let open_copy = (job.temp.as_ref()).is_some_and(|d| !crate::temp_copy::is_private(d));
        self.status = Some(crate::temp_copy::with_note(told, open_copy));
    }
}
