//! Files edited here that go back to their server.

use super::*;

impl Upload {
    /// Lets a save that waits begin.
    fn go_on(&mut self) {
        if let Some(hold) = self.hold.take() {
            // (nobody listens where nothing had changed)
            let _ = hold.send(());
        }
    }
}

impl App {
    /// On a worker: hash the edited copy and, if the content changed, upload
    /// it. The temp dir goes away after a successful upload (or no change)
    /// and is kept (and reported) after a failure or an abandoned wait.
    pub(super) fn start_upload(
        &mut self,
        ctx: RemoteEditCtx,
        name: String,
        edited: bool,
        editor_status: String,
    ) {
        let RemoteEditCtx {
            session,
            remote,
            copy,
        } = ctx;
        let EditCopy {
            dir,
            local,
            stamp,
            remote: remote_st,
        } = copy;
        let open_copy = !crate::temp_copy::is_private(&dir);
        let (tx, rx) = mpsc::channel();
        let abandon = Arc::new(AtomicBool::new(false));
        let (s2, r2, l2) = (Arc::clone(&session), remote.clone(), local.clone());
        let (up, ab) = (Arc::clone(&self.uploader), Arc::clone(&abandon));
        let (hold, held) = self
            .job_reads(&session, &remote)
            .then(mpsc::channel)
            .unzip();
        std::thread::spawn(move || {
            // no stamp (never for an edit): treat it as changed and upload
            let changed = stamp.map_or(Ok(true), |s| s.differs(&l2));
            let (result, unchanged) = match changed {
                Ok(false) => (Ok(()), true),
                Ok(true) => {
                    // dropped without a word: hdir breaks down, and a save
                    // begun now would be cut off in the middle
                    let go = held.is_none_or(|held| held.recv().is_ok());
                    let done = match go {
                        true => up(&s2, &l2, &r2, &remote_st),
                        false => Err(crate::i18n::t("업로드 중단됨", "Upload aborted").into()),
                    };
                    (done, false)
                }
                Err(e) => (
                    Err(crate::tr!(
                        "편집한 파일을 읽을 수 없음: {e}",
                        "Cannot read edited file: {e}"
                    )),
                    false,
                ),
            };
            let kept = (result.is_err() || ab.load(Ordering::SeqCst)).then(|| {
                let _ = dir.keep();
                l2.clone()
            });
            let _ = tx.send(UploadDone {
                result,
                unchanged,
                kept,
            });
        });
        self.uploads.push(Upload {
            rx,
            name,
            session,
            remote,
            local,
            abandon,
            edited,
            editor_status,
            open_copy,
            hold,
        });
    }

    /// Whether the job that runs reads `remote`, and a save would write into
    /// the file it reads: in `hdir-gui` a copy can start while the editor's box
    /// is open. (Where there is `sh`, a save puts a new file in its place.)
    fn job_reads(&self, session: &RemoteSession, remote: &Path) -> bool {
        let job = self.job.as_ref().and_then(|j| self.queue.get(j.id));
        let Some((host, port)) = job.and_then(|j| j.meta.at.as_ref()) else {
            return false;
        };
        let machine = |host: &str, port| servers::machine(host, port, &self.ssh_hosts);
        let t = &session.target;
        session.is_sftp()
            && job.is_some_and(|j| j.meta.paths.iter().any(|p| remote.starts_with(p)))
            && machine(host, *port) == machine(&t.host, t.port)
    }

    /// Whether an edit that came back waits for the job that runs.
    pub(super) fn save_waits(&self) -> bool {
        self.uploads.iter().any(|u| u.hold.is_some())
    }

    /// The edit from here that is being written on the computer of `at`, into
    /// one of `paths` or into a folder among them.
    fn save_into(&self, at: (&str, Option<u16>), paths: &[PathBuf]) -> Option<&Upload> {
        let machine = |host: &str, port| servers::machine(host, port, &self.ssh_hosts);
        let there = machine(at.0, at.1);
        self.uploads.iter().find(|u| {
            let t = &u.session.target;
            paths.iter().any(|p| u.remote.starts_with(p)) && machine(&t.host, t.port) == there
        })
    }

    /// Why `paths` on the server of `session` are to be left alone for now.
    pub(super) fn saving_in(&self, session: &RemoteSession, paths: &[PathBuf]) -> Option<String> {
        if let Some(u) = self.save_into((&session.target.host, session.target.port), paths) {
            return Some(crate::tr!(
                "저장하는 중: {}. 끝난 뒤에 다시 하세요",
                "Being saved: {}. Try again after that",
                crate::search_view::clean(&u.name)
            ));
        }
        self.wiki_saving_in(session, paths)
    }

    /// The file whose save the next job in the line waits for: the job reads
    /// or removes it.
    pub(super) fn next_job_waits_for(&self) -> Option<String> {
        let meta = &self.queue.next_waiting()?.meta;
        let (host, port) = meta.at.as_ref()?;
        let u = self.save_into((host, *port), &meta.paths)?;
        Some(crate::search_view::clean(&u.name))
    }

    pub fn has_uploads(&self) -> bool {
        !self.uploads.is_empty()
    }

    /// Apply finished uploads; returns true when the screen changed.
    pub(super) fn tick_uploads(&mut self) -> bool {
        for i in 0..self.uploads.len() {
            let u = &self.uploads[i];
            if u.hold.is_some() && !self.job_reads(&u.session, &u.remote) {
                self.uploads[i].go_on();
            }
        }
        let mut done = Vec::new();
        let mut pending = Vec::new();
        for u in std::mem::take(&mut self.uploads) {
            match u.rx.try_recv() {
                Ok(d) => done.push((u, d)),
                Err(TryRecvError::Empty) => pending.push(u),
                Err(TryRecvError::Disconnected) => {
                    let d = UploadDone {
                        result: Err(crate::i18n::t("업로드 중단됨", "Upload aborted").into()),
                        unchanged: false,
                        kept: Some(u.local.clone()),
                    };
                    done.push((u, d));
                }
            }
        }
        self.uploads = pending;
        let changed = !done.is_empty();
        let mut failures = Vec::new();
        for (u, d) in done {
            let Upload {
                name,
                session,
                remote,
                edited,
                editor_status,
                open_copy,
                ..
            } = u;
            let told = match &d.result {
                Ok(()) if d.unchanged && edited => crate::tr!(
                    "편집 완료: {name} (변경 없음)",
                    "Edited: {name} (unchanged)"
                ),
                Ok(()) if d.unchanged => editor_status,
                Ok(()) => {
                    let told =
                        crate::tr!("편집 완료: {name} (업로드됨)", "Edited: {name} (uploaded)");
                    match crate::sftp_ops::take_left(&session, &remote) {
                        Some(left) => format!("{told} · {left}"),
                        None => told,
                    }
                }
                Err(e) => {
                    let kept = d
                        .kept
                        .as_ref()
                        .map(|k| crate::tr!(" · 임시 복사본: {}", " · temp copy: {}", k.display()))
                        .unwrap_or_default();
                    if let Some(k) = &d.kept {
                        let failed = crate::tr!(
                            "업로드 실패: {}: {}\n  편집한 복사본: {}\n  원격 대상: {}:{}",
                            "Upload failed: {}: {}\n  Edited copy: {}\n  Remote target: {}:{}",
                            crate::search_view::clean(&name),
                            crate::search_view::clean(e),
                            crate::temp_copy::with_note(
                                crate::search_view::clean(&k.display().to_string()),
                                open_copy
                            ),
                            crate::search_view::clean(&session.target.host),
                            crate::search_view::clean(&remote.display().to_string())
                        );
                        self.failed_copies.push(failed);
                    }
                    let mut details = vec![e.clone()];
                    if let Some(k) = &d.kept {
                        details.push(crate::tr!(
                            "편집한 복사본: {}",
                            "Edited copy: {}",
                            k.display()
                        ));
                    }
                    details.push(crate::tr!(
                        "원격 대상: {}:{}",
                        "Remote target: {}:{}",
                        session.target.host,
                        remote.display()
                    ));
                    let mut failure = Failure::new(
                        crate::i18n::t("업로드 실패", "Upload failed"),
                        name.clone(),
                        details,
                    );
                    // the kept copy is named again at exit
                    failure.items = vec![name.clone()];
                    failure.said_at_exit = d.kept.is_some();
                    failure.server = Some(session.name.clone());
                    failures.push(failure);
                    crate::tr!(
                        "업로드 실패: {name}: {e}{kept}",
                        "Upload failed: {name}: {e}{kept}"
                    )
                }
            };
            self.status = Some(crate::temp_copy::with_note(told, open_copy));
            let dir = remote.parent().map(Path::to_path_buf).unwrap_or_default();
            for i in 0..2 {
                let same = self.panels[i]
                    .location
                    .session()
                    .is_some_and(|s| Arc::ptr_eq(s, &session));
                if same && self.panels[i].cwd == dir {
                    self.reload_after_op(i, None);
                }
            }
            let viewing = self.viewer.as_ref().is_some_and(|v| v.path == remote)
                && self
                    .viewer_session
                    .as_ref()
                    .is_some_and(|s| Arc::ptr_eq(s, &session));
            if viewing && d.result.is_ok() {
                self.start_viewer_load(remote);
            }
        }
        for failure in failures {
            self.tell_failure(failure);
        }
        changed | self.tick_wiki_writes()
    }

    /// Wait (bounded) for uploads still running when the app quits. Every
    /// edit that did not reach the server (failed earlier, failed now, or
    /// still running when the wait expires) keeps its local copy; the report
    /// names the copy and the remote destination so the caller can print them
    /// once the terminal is restored.
    ///
    /// `until` is asked all along: a time it gives that is sooner counts.
    pub fn finish_uploads(
        &mut self,
        timeout: Duration,
        until: &mut dyn FnMut() -> Option<Instant>,
    ) -> UploadReport {
        let mut deadline = Instant::now() + timeout;
        // (the job is over, or it ends with hdir: a copy cut short is not used)
        for u in &mut self.uploads {
            u.go_on();
        }
        while self.has_uploads() || self.has_wiki_writes() {
            deadline = until().map_or(deadline, |by| deadline.min(by));
            if Instant::now() >= deadline {
                break;
            }
            self.tick_uploads();
            std::thread::sleep(Duration::from_millis(20));
        }
        // what has arrived since is not unfinished, and its copy is gone
        self.tick_uploads();
        let mut notes = std::mem::take(&mut self.failed_copies);
        let mut left = Vec::new();
        for u in &self.uploads {
            // the file itself may be half written, and its old content here
            let half = crate::sftp_ops::half_written(&u.session, &u.remote);
            if !u.abandon.swap(true, Ordering::SeqCst) {
                let mut failure =
                    fail_glue::unfinished_upload(&u.name, &u.session, &u.remote, &u.local);
                failure.details.extend(half.clone());
                left.push(failure);
            }
            let half: String = half
                .iter()
                .map(|h| format!("\n  {}", crate::search_view::clean(h)))
                .collect();
            notes.push(crate::tr!(
                "업로드가 끝나지 않음: {}\n  편집한 복사본: {}\n  원격 대상: {}:{}{}",
                "Upload not finished: {}\n  Edited copy: {}\n  Remote target: {}:{}{}",
                crate::search_view::clean(&u.name),
                crate::temp_copy::with_note(
                    crate::search_view::clean(&u.local.display().to_string()),
                    u.open_copy
                ),
                crate::search_view::clean(&u.session.target.host),
                crate::search_view::clean(&u.remote.display().to_string()),
                half
            ));
        }
        for failure in &left {
            self.record_failure(failure);
        }
        self.finish_wiki_writes_notes(&mut notes);
        UploadReport {
            failed: !notes.is_empty(),
            notes,
        }
    }

    /// Tests: an upload that is done after `time`.
    #[cfg(test)]
    pub(crate) fn upload_that_ends_after(&mut self, time: Duration) {
        let (tx, rx) = mpsc::channel::<UploadDone>();
        std::thread::spawn(move || {
            std::thread::sleep(time);
            let _ = tx.send(UploadDone {
                result: Ok(()),
                unchanged: false,
                kept: None,
            });
        });
        self.uploads.push(Upload {
            rx,
            name: "a b.txt".into(),
            session: crate::testutil::session(crate::testutil::FakeCmd::new(|_| {
                crate::testutil::fail(1, "")
            })),
            remote: PathBuf::from("/srv/a b.txt"),
            local: PathBuf::from("a b.txt"),
            abandon: Arc::new(AtomicBool::new(false)),
            edited: true,
            editor_status: String::new(),
            open_copy: false,
            hold: None,
        });
    }

    /// The quit path of `main`: wait for uploads, print the report to `err`
    /// (call after the terminal is restored); `false` means an edit was not
    /// uploaded and the process should exit non-zero.
    pub fn quit_uploads(
        &mut self,
        timeout: Duration,
        until: &mut dyn FnMut() -> Option<Instant>,
        err: &mut dyn std::io::Write,
    ) -> bool {
        // ended by force: what hangs does not keep hdir alive
        let timeout = if self.quit_block.forced() {
            timeout.min(FORCED_UPLOAD_WAIT)
        } else {
            timeout
        };
        if self.has_uploads() || self.has_wiki_writes() {
            let secs = timeout.as_millis().div_ceil(1000);
            let _ = writeln!(
                err,
                "hdir: {}",
                crate::tr!(
                    "수정한 원격 파일의 업로드를 기다리는 중 (최대 {secs}초)…",
                    "waiting up to {secs} s for edited remote files to upload…"
                )
            );
        }
        let report = self.finish_uploads(timeout, until);
        for note in &report.notes {
            // a note is several lines of our own: each is made safe, so the
            // layout stays and no name can bring a control character
            let mut lines = note.split('\n');
            let first = lines.next().unwrap_or_default();
            let _ = writeln!(err, "hdir: {}", crate::compare_view::sanitize(first));
            for line in lines {
                let _ = writeln!(err, "{}", crate::compare_view::sanitize(line));
            }
        }
        !report.failed
    }
}
