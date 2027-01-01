//! HDIR-9/174: jobs: asking, queueing, starting.

use super::*;

/// The identity of the list of found files a panel shows, if it shows one.
pub(super) fn list_id(p: &Panel) -> Option<usize> {
    match &p.location {
        Location::List(s) => Some(s.id as usize),
        _ => None,
    }
}

/// Select the names of `sel` in `panel` again, except those in `done`: only
/// in the list or the plain folder they were selected in, nothing else
/// being selected, and only what the listing still has.
pub(super) fn restore_selection(panel: &mut Panel, sel: tasks::SelectionBack, done: &[PathBuf]) {
    if list_id(panel) != sel.list || !panel.selected.is_empty() {
        return;
    }
    let finished: std::collections::HashSet<&OsStr> =
        done.iter().filter_map(|p| p.file_name()).collect();
    // the rows shown, as `prune_selection` has it: a filter's hidden ones
    // are not selected behind its back
    let shown = if panel.is_editing_filter() {
        &panel.all
    } else {
        &panel.entries
    };
    let present: std::collections::HashSet<&OsStr> =
        shown.iter().map(|e| e.os_name.as_os_str()).collect();
    // one spelling for both sides (Windows: some paths have a `\\?\`)
    let done_set: std::collections::HashSet<PathBuf> = done
        .iter()
        .map(|p| crate::platform::shown_path(p))
        .collect();
    for n in sel.names {
        // a list's names are paths: done when it or a folder above it is
        let is_done = if sel.list.is_some() {
            crate::platform::shown_path(&sel.cwd.join(&n))
                .ancestors()
                .any(|a| done_set.contains(a))
        } else {
            finished.contains(n.as_os_str())
        };
        if !is_done && present.contains(n.as_os_str()) {
            panel.selected.insert(n);
        }
    }
}

impl App {
    /// Something runs or waits: what changes files in place (rename, undo,
    /// restore, remote ops) is refused until it is over.
    pub(super) fn busy(&self) -> bool {
        self.job.is_some()
            || self.task.is_some()
            || self.queue.active() > 0
            // (the journal's preview walks folders)
            || self.journal_preview.is_some()
    }

    pub(super) fn open_transfer(&mut self, kind: JobKind) {
        let names = self.selected_or_current();
        if names.is_empty() || self.refuse_unread(&names) {
            return;
        }
        let mut sources: Vec<PathBuf> = names
            .iter()
            .map(|n| self.active_panel().path_of(n))
            .collect();
        let mut names = names;
        if self.active_panel().is_list() {
            // files of many folders land in one: only a plain local folder
            // takes them, a folder and what is in it go once, and two files
            // of one name would land on each other
            sources = crate::feed::drop_nested(sources);
            if let Some(name) = crate::feed::same_name_clash(&sources) {
                let name = crate::search_view::clean(&name.to_string_lossy());
                self.status = Some(crate::tr!(
                    "이름이 같은 항목이 둘 이상이라 한 폴더로 보낼 수 없음: {name} (하나씩 보내세요)",
                    "Two items are named {name} and would land on each other: send them one at a time"
                ));
                return;
            }
            // the prompt names the files, not their paths
            names = sources
                .iter()
                .filter_map(|p| p.file_name().map(OsString::from))
                .collect();
        }
        let title = match kind {
            JobKind::Copy => crate::i18n::t("복사", "Copy"),
            JobKind::Move => crate::i18n::t("이동", "Move"),
            JobKind::Delete => crate::i18n::t("영구 삭제", "Delete"),
        };
        let initial = crate::platform::shown(&self.other_panel().cwd);
        // the prompt names what it will take: the selection may have been
        // given back to the panel, away from the cursor
        // a long name gives way, so "→ target path" always shows
        let first = ui::fit_width(&names[0].to_string_lossy(), 20)
            .trim_end()
            .to_string();
        let prompt = if names.len() == 1 {
            crate::tr!("{first} → 대상 경로:", "{first} → target path:")
        } else {
            let n = names.len();
            crate::tr!(
                "{n}개 ({first} 외) → 대상 경로:",
                "{n} items ({first} and more) → target path:"
            )
        };
        // the input line shows the end of a long path: with the other panel
        // out of sight, the question names the folder whole
        let prompt = if self.other_panel_hidden() {
            let target = crate::search_view::escaped(&initial);
            format!("{} ({target}):", prompt.trim_end_matches(':'))
        } else {
            prompt
        };
        self.status = None;
        let at = self.panels_at();
        self.dialog = Some((
            Dialog::input(title, &prompt, &initial),
            PendingAction::Transfer { kind, sources, at },
        ));
    }

    pub(super) fn panels_at(&self) -> PanelsAt {
        let one = |p: &Panel| {
            let server = p.location.session().map(|s| Arc::as_ptr(s) as usize);
            (server, p.cwd.clone())
        };
        let list = list_id;
        PanelsAt {
            active: self.active,
            at: [one(&self.panels[0]), one(&self.panels[1])],
            lists: [list(&self.panels[0]), list(&self.panels[1])],
        }
    }

    pub(super) fn start_job(&mut self, kind: JobKind, sources: Vec<PathBuf>, input: &str) {
        // Only reject empty input; surrounding spaces may be part of a real name.
        // Whether the folder exists is checked by the worker (no IO here).
        if input.is_empty() {
            self.status =
                Some(crate::i18n::t("오류: 대상 폴더 없음", "Error: target folder missing").into());
            return;
        }
        // asked again here: the dialog's answer comes later than the menu
        let sftp = |p: &Panel| p.location.session().is_some_and(|s| s.is_sftp());
        if self.panels.iter().any(sftp) {
            let remote = |p: &Panel| p.location.is_remote();
            if remote(self.active_panel()) && remote(self.other_panel()) {
                self.status = Some(crate::sftp_copy::server_to_server_msg().into());
                return;
            }
            let archive = |p: &Panel| matches!(p.location, Location::Archive(_));
            if self.panels.iter().any(archive) {
                self.status = Some(crate::sftp_panel::not_yet_msg().into());
                return;
            }
        }
        if let Location::Archive(sess) = self.active_panel().location.clone() {
            self.start_extract(sess, &sources, input);
            return;
        }
        let src_loc = self.active_panel().location.clone();
        let dst_loc = self.other_panel().location.clone();
        if !src_loc.is_remote() && !dst_loc.is_remote() {
            let dest = resolve_dest(input, &self.active_panel().cwd);
            let expect = self.expected_kinds(&sources);
            self.put_local(kind, sources, dest, expect);
            return;
        }
        let (what, to) = {
            // the local side goes through tar and ssh, which read plain paths
            let mut local: Vec<&Path> = Vec::new();
            if matches!(src_loc, Location::Local) {
                local.extend(sources.iter().map(PathBuf::as_path));
            }
            let other_cwd = self.other_panel().cwd.clone();
            let typed =
                (matches!(dst_loc, Location::Local)).then(|| resolve_dest(input, &other_cwd));
            local.extend(typed.as_deref());
            if let Some(why) = local
                .into_iter()
                .find_map(|p| crate::platform::plain_only(p).err())
            {
                self.status = Some(why);
                return;
            }
            // With a remote side the destination is on the other panel's
            // host, so a relative path starts from the other panel.
            let other = &self.other_panel().cwd;
            let dest_dir = match dst_loc {
                Location::Local | Location::Archive(_) | Location::List(_) => {
                    resolve_dest(input, other)
                }
                // the server's own way of writing paths, drives and all
                Location::Remote(ref s) if s.is_sftp() => {
                    let typed = crate::sftp_panel::typed(
                        &crate::platform::remote_bytes(other.as_os_str()),
                        s.sftp_home(),
                        input,
                        s.sftp_windows(),
                    );
                    crate::platform::os_from_bytes(typed).into()
                }
                Location::Remote(_) => other.join(input),
            };
            let local_source = !src_loc.is_remote();
            let side = |l: Location| match l {
                Location::Local | Location::Archive(_) | Location::List(_) => transfer::Side::Local,
                Location::Remote(s) => transfer::Side::Remote(s),
            };
            let to = crate::platform::shown(&dest_dir);
            let spec = transfer::TransferSpec {
                kind,
                src: side(src_loc),
                src_dir: self.active_panel().cwd.clone(),
                names: sources
                    .iter()
                    .filter_map(|p| p.file_name().map(OsString::from))
                    .collect(),
                dst: side(dst_loc),
                dest_dir,
                trash: Arc::clone(&self.trash),
                rsync: self.settings.rsync.clone(),
            };
            // a remote source cannot be looked at without asking the host
            let expect = if local_source {
                self.expected_kinds(&sources)
            } else {
                Vec::new()
            };
            (What::Transfer { spec, expect }, to)
        };
        self.put_in_line(kind, sources, what, to);
    }

    /// A copy or move on this computer, `expect` being what each of `sources`
    /// was when the user saw it.
    pub(super) fn put_local(
        &mut self,
        kind: JobKind,
        sources: Vec<PathBuf>,
        dest: PathBuf,
        expect: Vec<(PathBuf, SrcKind)>,
    ) {
        // a path that cannot be spelled exactly never reaches a writer
        if let Some(why) = std::iter::once(&dest)
            .chain(sources.iter())
            .find_map(|p| crate::platform::misread(p).err())
        {
            self.status = Some(why);
            return;
        }
        let spec = JobSpec {
            kind,
            sources: sources.clone(),
            dest_dir: crate::platform::dest_for(&sources, dest),
        };
        let to = crate::platform::shown(&spec.dest_dir);
        self.put_in_line(kind, sources, What::Local { spec, expect }, to);
    }

    fn put_in_line(&mut self, kind: JobKind, sources: Vec<PathBuf>, what: What, to: String) {
        let tkind = match kind {
            JobKind::Copy => tasks::Kind::Copy,
            JobKind::Move => tasks::Kind::Move,
            // not a transfer: a delete is put in the line by its own question
            JobKind::Delete => tasks::Kind::Purge,
        };
        let from = sources_label(&sources);
        self.enqueue(Plan::new(tkind, from, to, sources, what, kind));
    }

    /// Which of `sources` (paths in the active panel's folder) the listing
    /// has, with their entries. One pass over the listing, not one per source.
    pub(super) fn listed<'a>(
        &'a self,
        sources: &'a [PathBuf],
    ) -> Vec<(&'a PathBuf, &'a crate::panel::Entry)> {
        let panel = self.active_panel();
        let listing = if panel.all.is_empty() {
            &panel.entries
        } else {
            &panel.all
        };
        if panel.is_list() {
            // entries of many folders: told apart by their whole path
            let mut by_path: HashMap<PathBuf, &crate::panel::Entry> =
                HashMap::with_capacity(listing.len());
            for e in listing {
                by_path.entry(panel.entry_path(e)).or_insert(e);
            }
            return sources
                .iter()
                .filter_map(|p| Some((p, *by_path.get(p)?)))
                .collect();
        }
        let mut by_name: HashMap<&OsStr, &crate::panel::Entry> =
            HashMap::with_capacity(listing.len());
        for e in listing {
            by_name.entry(e.os_name.as_os_str()).or_insert(e);
        }
        sources
            .iter()
            .filter(|p| crate::platform::is_in(p, &panel.cwd))
            .filter_map(|p| Some((p, *by_name.get(p.file_name()?)?)))
            .collect()
    }

    /// Whether a list's rows among `names` are not read yet: then there is
    /// no kind, size or time to check a job against when it starts, so the
    /// job is not made now; says so.
    pub(super) fn refuse_unread(&mut self, names: &[OsString]) -> bool {
        let panel = self.active_panel();
        let wanted: std::collections::HashSet<&OsStr> =
            names.iter().map(OsString::as_os_str).collect();
        let unread = panel.is_list()
            && panel
                .entries
                .iter()
                .any(|e| e.extra.no_size && wanted.contains(e.os_name.as_os_str()));
        if unread {
            self.status = Some(
                crate::i18n::t(
                    "목록을 읽는 중, 잠시 뒤 다시",
                    "Still reading the list, try again in a moment",
                )
                .into(),
            );
        }
        unread
    }

    /// What each of `sources` (paths in the active panel's folder) looked
    /// like in the listing: kind, size and time. A delete that waited
    /// compares it with the disk when it starts. Memory only, no disk access.
    pub(super) fn expected_stamps(&self, sources: &[PathBuf]) -> Vec<(PathBuf, tasks::Stamp)> {
        self.listed(sources)
            .into_iter()
            .filter_map(|(p, e)| {
                let kind = match e.kind {
                    EntryKind::Dir => SrcKind::Dir,
                    EntryKind::Symlink { .. } => SrcKind::Link,
                    EntryKind::File => SrcKind::File,
                    EntryKind::Parent => return None,
                };
                let stamp = tasks::Stamp {
                    kind,
                    size: e.size,
                    mtime: e.modified,
                };
                Some((p.clone(), stamp))
            })
            .collect()
    }

    /// What each of `sources` (paths in the active panel's folder) is in the
    /// listing the user is looking at: the job checks it again when it
    /// starts after having waited. Memory only, no disk access.
    pub(super) fn expected_kinds(&self, sources: &[PathBuf]) -> Vec<(PathBuf, SrcKind)> {
        self.listed(sources)
            .into_iter()
            .filter_map(|(p, e)| {
                let kind = match e.kind {
                    EntryKind::Dir => SrcKind::Dir,
                    EntryKind::Symlink { .. } => SrcKind::Link,
                    EntryKind::File => SrcKind::File,
                    EntryKind::Parent => return None,
                };
                Some((p.clone(), kind))
            })
            .collect()
    }

    /// Put a confirmed local delete in the line.
    pub(super) fn queue_trash(&mut self, paths: Vec<PathBuf>, asked: &[JobId]) {
        let expect = self.expected_stamps(&paths);
        self.see_listed(&paths, &expect);
        let from = sources_label(&paths);
        let to = crate::i18n::t("휴지통", "Trash").to_string();
        let blockers = self.queue.blockers(asked);
        let what = What::Trash {
            paths: paths.clone(),
            expect,
            blockers,
        };
        self.enqueue(Plan::new(
            tasks::Kind::Trash,
            from,
            to,
            paths,
            what,
            JobKind::Copy,
        ));
    }

    /// The question for a delete of `paths` when finished jobs that did not
    /// end cleanly on them are still listed, and those jobs: saying yes to
    /// it is about every one of them.
    /// `on`: the server the paths are on (`None`: this computer). A job
    /// counts when it ran there, under this name or one that leads there.
    pub(super) fn earlier_problem(
        &self,
        paths: &[PathBuf],
        on: Option<&RemoteSession>,
    ) -> Option<(Vec<JobId>, Vec<String>)> {
        let jobs = match on {
            None => self.queue.finished_problems_on(paths, None),
            Some(s) => {
                let machine = |dest: &str, port| servers::machine(dest, port, &self.ssh_hosts);
                let here = machine(&s.target.host, s.target.port);
                self.queue.finished_problems_where(paths, |m| {
                    m.host.as_deref() == Some(&s.name)
                        || m.at.as_ref().is_some_and(|(h, p)| machine(h, *p) == here)
                })
            }
        };
        let (j, rest) = jobs.split_first()?;
        let why = j.note.clone().unwrap_or_default();
        let mut msg = vec![
            crate::tr!(
                "작업 #{}({} {})이 끝나지 않았음:",
                "Job #{} ({} {}) did not finish:",
                j.id,
                j.meta.kind.label(),
                ui::tail_width(&j.meta.from, 30)
            ),
            why.chars().take(120).collect(),
        ];
        // the first few by name, so the question stays on screen
        const NAMED: usize = 3;
        msg.extend(rest.iter().take(NAMED - 1).map(|j| {
            crate::tr!(
                "작업 #{}({} {})도 끝나지 않았음",
                "Job #{} ({} {}) did not finish either",
                j.id,
                j.meta.kind.label(),
                ui::tail_width(&j.meta.from, 30)
            )
        }));
        if jobs.len() > NAMED {
            msg.push(crate::tr!("외 {}개", "and {} more", jobs.len() - NAMED));
        }
        msg.push(
            crate::i18n::t(
                "그래도 지우시겠습니까? (원본이 남아 있어야 할 수 있음)",
                "Delete anyway? (the original may be all that is left)",
            )
            .to_string(),
        );
        Some((jobs.iter().map(|j| j.id).collect(), msg))
    }

    /// The second question: Cancel is the default, so a double Enter on F8
    /// never passes both.
    pub(super) fn ask_again_dialog(msg: Vec<String>) -> Dialog {
        Dialog::choice_with_default(
            crate::i18n::t("앞 작업이 끝나지 않음", "An earlier job did not finish"),
            msg,
            vec![
                crate::i18n::t("취소", "Cancel").to_string(),
                crate::i18n::t("지움", "Delete").to_string(),
            ],
            0,
        )
    }

    /// The red question before `names` go for good on `server`. `earlier` is
    /// what [`App::earlier_problem`] said, for the second question; it joins
    /// the first line, the only one that wraps instead of being cut.
    pub(super) fn remote_delete_dialog(
        server: &str,
        names: &[OsString],
        earlier: &[String],
    ) -> Dialog {
        let mut msg = vec![permanent_head(names.len())];
        for line in earlier {
            msg[0].push(' ');
            msg[0].push_str(line);
        }
        msg.extend(
            names
                .iter()
                .take(5)
                .map(|n| n.to_string_lossy().into_owned()),
        );
        if names.len() > 5 {
            msg.push(crate::tr!("외 {}개", "and {} more", names.len() - 5));
        }
        Dialog::danger_choice(
            &crate::tr!(
                "영구 삭제 (원격: {})",
                "Permanent delete (remote: {})",
                server
            ),
            msg,
            crate::i18n::t("삭제", "Delete"),
            crate::i18n::t("취소", "Cancel"),
        )
        .reflow()
    }

    pub(super) fn run_remote_delete(
        &mut self,
        panel: usize,
        session: Arc<RemoteSession>,
        cwd: PathBuf,
        names: Vec<OsString>,
    ) {
        if self.busy() {
            self.status = Some(crate::i18n::t("작업 진행 중", "Operation in progress").into());
            return;
        }
        let paths: Vec<PathBuf> = names.iter().map(|n| cwd.join(n)).collect();
        if let Some(why) = self.saving_in(&session, &paths) {
            self.status = Some(why);
            return;
        }
        let dir = cwd.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&stop);
        let ends = journal_glue::Ends::default();
        self.journal_deleting(&session.name, &paths, &ends, session.is_sftp());
        self.task = Some(BgTask::spawn(
            BgKind::RemoteDelete {
                panel,
                cwd,
                paths,
                stop,
            },
            move || {
                BgResult::RemoteDelete(remote_ops::delete_telling(
                    &session, &dir, &names, &flag, &ends,
                ))
            },
        ));
        // (Esc closes a tool window that has the keys)
        let said = match self.tool_window() {
            None => crate::i18n::t(
                "영구 삭제 중… (Esc 취소)",
                "Deleting permanently… (Esc to cancel)",
            ),
            Some(_) => crate::i18n::t(
                "영구 삭제 중… (취소: 창을 닫고 Esc)",
                "Deleting permanently… (to cancel: close the window, then Esc)",
            ),
        };
        self.status = Some(said.into());
    }

    /// Put a confirmed job in the line; it starts now when nothing is ahead.
    pub(super) fn enqueue(&mut self, mut plan: Plan) -> Option<JobId> {
        if self.queue.is_full() {
            self.status = Some(self.line_full());
            return None;
        }
        let at = self.panels_at();
        let (src_panel, src_at) = if plan.own_folder {
            (self.active, at.at[self.active].clone())
        } else {
            (0, (None, PathBuf::new()))
        };
        // the items leave the selection now; they come back if the job fails
        if plan.own_folder {
            let from = plan.selected.as_deref().unwrap_or(&plan.meta.paths);
            plan.meta.selection = self.take_selection(src_panel, &src_at, from);
        }
        // what the delete's worker is stopped by is read from the job
        match &plan.what {
            What::Trash { blockers, .. } | What::Cleanup { blockers, .. } => {
                plan.meta.stopped_by = blockers.stopped_by.clone();
            }
            What::Purge(spec) => plan.meta.stopped_by = spec.blockers.stopped_by.clone(),
            _ => {}
        }
        let queued = Queued {
            what: plan.what,
            kind: plan.kind,
            src_panel,
            src_at,
        };
        let name = plan.meta.kind.label();
        // links and `..` in the paths are resolved on a worker (a hung mount
        // must not stop the UI): until then the job counts as overlapping
        // anything, which only ever holds more
        let local = queued.src_at.0.is_none();
        let paths = plan.meta.paths.clone();
        if local {
            plan.meta.real = tasks::Real::Pending;
        }
        let e = self.queue.enqueue(plan.meta, queued);
        if local {
            let (tx, rx) = mpsc::channel();
            let work = move || {
                let _ = tx.send(tasks::resolve(&paths));
            };
            // tests resolve at once: no timing to wait on
            #[cfg(test)]
            work();
            #[cfg(not(test))]
            std::thread::spawn(work);
            self.resolving.push((e.id, rx));
            self.take_resolved();
        }
        self.pump_queue();
        if self.queue.position(e.id).is_none() && self.job.as_ref().is_some_and(|j| j.id == e.id) {
            self.ask_fresh = Some(e.id);
        }
        if let Some(n) = self.queue.position(e.id) {
            self.queue.set_waited(e.id);
            let save = self.next_job_waits_for().filter(|_| e.ahead == 0);
            self.status = Some(match save {
                Some(file) => crate::tr!(
                    "대기열에 넣음: {name} ({file} 저장이 끝나면 시작) · 목록 {}",
                    "Queued: {name} (starts once {file} is saved) · list {}",
                    self.jobs_keys()
                ),
                None => crate::tr!(
                    "대기열에 넣음: {name} (앞에 {}개, 대기 {n}번째) · 목록 {}",
                    "Queued: {name} ({} ahead, waiting #{n}) · list {}",
                    e.ahead,
                    self.jobs_keys()
                ),
            });
        }
        Some(e.id)
    }

    /// Resolved paths that came back from the workers go to their jobs.
    pub(super) fn take_resolved(&mut self) {
        let queue = &mut self.queue;
        self.resolving.retain(|(id, rx)| match rx.try_recv() {
            Ok(real) => {
                queue.set_real(*id, real);
                false
            }
            Err(TryRecvError::Empty) => true,
            Err(TryRecvError::Disconnected) => {
                queue.set_real(*id, tasks::Real::Unknown);
                false
            }
        });
    }

    /// Take the selected names among `paths` (in the folder `at`) out of the
    /// selection; they are given back if the job does not finish them.
    pub(super) fn take_selection(
        &mut self,
        panel: usize,
        at: &(Option<usize>, PathBuf),
        paths: &[PathBuf],
    ) -> Option<tasks::SelectionBack> {
        let p = &mut self.panels[panel];
        let (list, by) = (p.is_list(), p.names());
        let mut names: Vec<OsString> = paths
            .iter()
            .filter_map(|q| crate::panel::selection_key(by, &at.1, q))
            .filter(|k| p.selected.remove(k))
            .collect();
        if list {
            // what lies inside a folder that is sent goes with it: out of the
            // selection too, and back with the rest if the job fails
            let inside = crate::feed::selected_inside(&p.selected, &at.1, paths);
            for k in inside {
                p.selected.remove(&k);
                names.push(k);
            }
        }
        (!names.is_empty()).then(|| tasks::SelectionBack {
            panel,
            server: at.0,
            cwd: at.1.clone(),
            list: list_id(p),
            names,
        })
    }

    /// Select the items of job `id` again, except those in `done`: only when
    /// the panel is still in that folder on that host and nothing else has
    /// been selected since.
    pub(super) fn give_back_selection(&mut self, id: JobId, done: &[PathBuf]) {
        let Some(sel) = self.queue.get(id).and_then(|j| j.meta.selection.clone()) else {
            return;
        };
        if self.panels_at().at[sel.panel] != (sel.server, sel.cwd.clone()) {
            return;
        }
        restore_selection(&mut self.panels[sel.panel], sel, done);
    }

    /// The question of the running job waits for the user: say how to open it.
    pub(super) fn ask_notice(&self) -> Option<String> {
        use unicode_width::UnicodeWidthStr;
        let job = self.job.as_ref()?;
        let id = job.id;
        let ga = crate::i18n::subject_particle(id);
        let (question, short) = if self.pending_conflict.is_some() {
            (
                crate::tr!(
                    "작업 #{id}{ga} 덮어쓸지 묻고 있음",
                    "Job #{id} asks whether to overwrite"
                ),
                crate::tr!("#{id} 덮어쓰기?", "#{id} overwrite?"),
            )
        } else if self.pending_large.is_some() {
            (
                crate::tr!(
                    "작업 #{id}{ga} 큰 압축을 풀지 묻고 있음",
                    "Job #{id} asks whether to extract a large archive"
                ),
                crate::tr!("#{id} 압축 풀기?", "#{id} extract?"),
            )
        } else {
            return None;
        };
        // a narrow screen shortens the question, never the keys
        let keys = self.answer_keys();
        let room = usize::from(self.term_width).saturating_sub(1);
        let fits = |s: &String| self.term_width == 0 || s.width() <= room;
        Some(
            [question, short]
                .into_iter()
                .map(|q| format!("{q}: {keys}"))
                .find(fits)
                .unwrap_or(keys),
        )
    }

    /// What to press, from where the user is, to get at a waiting question:
    /// the leader menu's entry for the job list, or the key bound to it where
    /// the menu has none.
    pub(super) fn answer_keys(&self) -> String {
        let by_leader = |ctx| self.leader_path_to_jobs(ctx);
        // without a menu entry: the bound key, and the F9 menu beside it
        let bound = || {
            let menu = crate::i18n::t("F9 메뉴", "F9 menu");
            let keys = self
                .settings
                .keymap
                .keys_for(Context::Panel, Action::JobList);
            if keys.is_empty() {
                menu.to_string()
            } else {
                format!("{} · {menu}", self.job_list_keys())
            }
        };
        let panel = || by_leader(Context::Panel).unwrap_or_else(bound);
        let (mut close_first, keys) = if self.job_list.is_some() {
            let row = crate::i18n::t("목록 줄에서 Enter", "Enter on its row");
            (false, row.to_string())
        } else if self.tool_has_the_keys() {
            // it takes the keys to the jobs itself; in a filter `\` is text
            (false, if self.pane_typing() { bound() } else { panel() })
        } else {
            match self.leader_view() {
                Some(ctx @ (Context::Panel | Context::Trash)) => {
                    (false, by_leader(ctx).unwrap_or_else(bound))
                }
                view => match view.and_then(by_leader) {
                    Some(keys) => (false, keys),
                    // something else has the keys: it is closed first
                    None => (true, panel()),
                },
            }
        };
        // the failure window takes every key but the quit ones
        close_first |= self.fail_box_visible();
        if close_first {
            crate::tr!("Esc 후 {keys}", "Esc, then {keys}")
        } else {
            keys
        }
    }

    /// The leader menu's keys to the job list in `ctx`, where it has them.
    fn leader_path_to_jobs(&self, ctx: Context) -> Option<String> {
        self.settings.leader.path_text(ctx, Action::JobList)
    }

    /// The keys to the job list from the panels, for messages: the leader
    /// menu's, or the bound key where the menu has none.
    pub(super) fn jobs_keys(&self) -> String {
        self.leader_path_to_jobs(Context::Panel)
            .unwrap_or_else(|| self.job_list_keys())
    }

    /// The status line with the waiting-question notice: a fresh message
    /// keeps its place and the notice is appended (the message gives way when
    /// both do not fit); with no message the notice stands alone.
    pub(super) fn status_with_notice(&self, status: Option<&str>) -> Option<String> {
        use unicode_width::UnicodeWidthStr;
        let notice = self.ask_notice().or_else(|| self.held_window_notice());
        let Some(notice) = notice.or_else(|| self.recipe_notice()) else {
            return status.map(str::to_string);
        };
        let Some(msg) = status.filter(|m| !m.is_empty()) else {
            return Some(notice);
        };
        let avail = usize::from(self.term_width).saturating_sub(1);
        let room = avail.saturating_sub(notice.width() + 3);
        if room < 8 {
            return Some(notice);
        }
        let cut = ui::fit_width(msg, room);
        Some(format!("{} · {notice}", cut.trim_end()))
    }

    /// The keys that send the search results to the panel, for the hint.
    pub(super) fn search_feed_keys(&self) -> String {
        let keys: Vec<String> = self
            .settings
            .keymap
            .keys_for(Context::Search, Action::FeedPanel)
            .iter()
            .take(1)
            .map(|k| k.to_string())
            .collect();
        if keys.is_empty() {
            "(Tab)".to_string()
        } else {
            keys.join("/")
        }
    }

    /// The keys that open the job list, for messages.
    fn job_list_keys(&self) -> String {
        let keys: Vec<String> = self
            .settings
            .keymap
            .keys_for(Context::Panel, Action::JobList)
            .iter()
            .map(|k| k.to_string())
            .collect();
        if keys.is_empty() {
            "(F9)".to_string()
        } else {
            keys.join("/")
        }
    }

    /// Start the next waiting job when nothing runs. Called wherever a slot
    /// may have become free: a job ended, a task ended, a job was added.
    pub(super) fn pump_queue(&mut self) {
        self.fail_dead_waiting();
        while !self.quitting
            && !self.leaving()
            && !self.box_is_alone()
            && self.job.is_none()
            && self.task.is_none()
            && self.next_job_waits_for().is_none()
        {
            let Some(start) = self.queue.next_start() else {
                break;
            };
            self.start_queued(start);
        }
    }

    /// Waiting jobs that need a server whose connection dropped fail now,
    /// saying so; they never run against another host.
    fn fail_dead_waiting(&mut self) {
        let (failed, held) = self.queue.fail_waiting_where(|q| {
            q.dead_server().map(|name| {
                crate::tr!(
                    "서버 연결이 끊겨 시작하지 않음: {name}",
                    "Not started, connection lost: {name}"
                )
            })
        });
        for id in failed.iter().chain(held.iter()) {
            self.give_back_selection(*id, &[]);
        }
        if !failed.is_empty() {
            let names: Vec<String> = failed
                .iter()
                .filter_map(|id| self.queue.get(*id))
                .map(|j| format!("{} → {}", j.meta.from, j.meta.to))
                .collect();
            let keys = self.jobs_keys();
            let mut status = crate::tr!(
                "서버 연결이 끊겨 대기 작업 {}개가 실패함 ({keys})",
                "Connection lost: {} waiting jobs failed ({keys})",
                failed.len()
            );
            if !held.is_empty() {
                status.push_str(&held_note(held.len()));
            }
            self.tell_failure(Failure::new(
                crate::i18n::t("작업 실패", "Operation failed"),
                status.clone(),
                names,
            ));
            self.status = Some(status);
        }
    }

    /// Spawn the worker of a job that just left the line.
    fn start_queued(&mut self, start: tasks::Start<Queued>) {
        let tasks::Start {
            id,
            spec: q,
            waited,
        } = start;
        if let Some(name) = q.dead_server() {
            let note = crate::tr!(
                "서버 연결이 끊겨 시작하지 않음: {name}",
                "Not started, connection lost: {name}"
            );
            self.tell_failure(Failure::new(
                crate::i18n::t("작업 실패", "Operation failed"),
                note.clone(),
                Vec::new(),
            ));
            self.status = Some(note.clone());
            let held = self.queue.finish(id, tasks::State::Failed, Some(note));
            self.give_back_selection(id, &[]);
            for h in held {
                self.give_back_selection(h, &[]);
            }
            return;
        }
        let Queued {
            what,
            kind,
            src_panel,
            src_at,
            ..
        } = q;
        if let Some(plan) = Self::journal_plan(id, &what) {
            self.journal_job = Some(plan);
        }
        let running = |handle: JobHandle| RunningJob {
            finder: finder_glue::FinderWait::new(handle.finder()),
            handle,
            view: ProgressView::new(kind),
            kind,
            id,
            cancelling: false,
            src_panel,
            src_cwd: src_at.1.clone(),
            src_server: src_at.0,
        };
        // A job that never waited runs on what the user just confirmed; one
        // that waited first checks the sources are still what was picked.
        let checked = |expect: Vec<(PathBuf, SrcKind)>| if waited { expect } else { Vec::new() };
        match what {
            What::Local { spec, expect } => {
                let expect = checked(expect);
                #[cfg(test)]
                let hook = self.copy_hook.clone();
                #[cfg(not(test))]
                let hook = None;
                let h = if expect.is_empty() {
                    JobHandle::spawn_with(spec, hook)
                } else {
                    JobHandle::spawn_checked(spec, expect)
                };
                self.job = Some(running(h));
            }
            What::Transfer { spec, expect } => {
                let expect = checked(expect);
                let h = if expect.is_empty() {
                    JobHandle::spawn_transfer(spec)
                } else {
                    JobHandle::spawn_transfer_checked(spec, expect)
                };
                self.job = Some(running(h));
            }
            What::Extract(spec) => {
                self.job = Some(running(JobHandle::spawn_extract(spec)));
            }
            What::Batches(batches) => {
                self.job = Some(running(JobHandle::spawn_batches(batches)));
            }
            What::Purge(spec) => {
                self.job = Some(running(JobHandle::spawn_delete_with(
                    spec,
                    self.perm_delete_hook.clone(),
                )));
                self.status = Some(crate::i18n::t("영구 삭제 중…", "Deleting permanently…").into());
            }
            What::Cleanup { job, blockers } => {
                let trash = Arc::clone(&self.trash);
                self.task_job = Some(id);
                self.watch_finder(id, Arc::clone(&job.watch));
                let look = (self.journal_on()).then(|| Arc::clone(&self.journal_trashed_before));
                self.task = Some(BgTask::spawn(BgKind::Trash, move || {
                    BgResult::Trash(job.run(&*trash, &blockers, look.as_ref()))
                }));
                self.status =
                    Some(crate::i18n::t("휴지통으로 이동 중…", "Moving to trash…").into());
            }
            What::Trash {
                paths,
                expect,
                blockers,
            } => {
                // a delete that waited compares size and time too
                let expect = if waited { expect } else { Vec::new() };
                let trash = Arc::clone(&self.trash);
                self.task_job = Some(id);
                let look = (self.journal_on()).then(|| Arc::clone(&self.journal_trashed_before));
                let watch = Arc::new(trash::Watch::default());
                self.watch_finder(id, Arc::clone(&watch));
                self.task = Some(BgTask::spawn(BgKind::Trash, move || {
                    // links and `..` are resolved here, off the UI thread
                    let stopped = blockers.stops(&paths);
                    let stopped_paths: std::collections::HashSet<&PathBuf> =
                        stopped.iter().map(|(p, _)| p).collect();
                    let live: Vec<PathBuf> = paths
                        .iter()
                        .filter(|p| !stopped_paths.contains(p))
                        .cloned()
                        .collect();
                    if let Some(look) = &look {
                        journal_glue::look_before_trash(look, &live);
                    }
                    let mut done = trash::delete_checked(&*trash, &live, &expect, &watch);
                    for (p, why) in stopped {
                        done.results.push((p, Err(why)));
                    }
                    BgResult::Trash(done)
                }));
                self.status =
                    Some(crate::i18n::t("휴지통으로 이동 중…", "Moving to trash…").into());
            }
        }
    }
}
