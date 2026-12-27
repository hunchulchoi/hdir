//! Packing and unpacking archives.

use super::*;

impl App {
    /// Alt+F5: prompt for destination `.zip` or `.tar.gz` and pack selected items.
    pub(super) fn open_pack(&mut self) {
        if self.pack.is_some() {
            self.status = Some(
                crate::i18n::t(
                    "이전 압축 작업이 아직 진행 중",
                    "An archive creation is already running",
                )
                .into(),
            );
            return;
        }
        let active = self.active_panel();
        if active.location.is_remote() {
            self.status = Some(
                crate::i18n::t(
                    "원격 패널에서는 압축 생성을 아직 지원하지 않음",
                    "Creating archives from a remote panel is not supported yet",
                )
                .into(),
            );
            return;
        }
        let names = self.selected_or_current();
        if names.is_empty() {
            return;
        }
        let sources: Vec<PathBuf> = names.iter().map(|n| active.path_of(n)).collect();
        let active_cwd = active.cwd.clone();
        let other = &self.panels[1 - self.active];
        let dest_dir = if !other.location.is_remote()
            && !other.location.is_archive()
            && !other.location.is_list()
        {
            other.cwd.clone()
        } else {
            active_cwd.clone()
        };
        let suggested = dest_dir.join(crate::archive::default_archive_name(&sources, &active_cwd));
        self.dialog = Some((
            Dialog::input(
                crate::i18n::t(
                    "압축 생성 (.zip / .tar.gz)",
                    "Create archive (.zip / .tar.gz)",
                ),
                crate::i18n::t("대상 파일:", "Destination:"),
                &suggested.to_string_lossy(),
            ),
            PendingAction::Pack { sources, dest_dir },
        ));
    }

    pub(super) fn start_pack(
        &mut self,
        sources: Vec<PathBuf>,
        dest: PathBuf,
        kind: crate::archive::Kind,
        overwrite: bool,
    ) {
        if self.pack.is_some() {
            self.status = Some(
                crate::i18n::t(
                    "이전 압축 작업이 아직 진행 중",
                    "An archive creation is already running",
                )
                .into(),
            );
            return;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_bg = Arc::clone(&cancel);
        let (tx, rx) = mpsc::channel();
        let dest_bg = dest.clone();
        let lines = crate::job_window::Sink::default();
        let lines_bg = lines.clone();
        let started = std::thread::Builder::new()
            .name("hdir-pack".into())
            .spawn(move || {
                let res = crate::archive_io::create_archive(
                    &dest_bg,
                    &sources,
                    kind,
                    overwrite,
                    &cancel_bg,
                    {
                        let mut last = String::new();
                        move |name: &str, _| {
                            if name != last {
                                lines_bg.push(
                                    crate::job_window::Mark::Done,
                                    std::path::Path::new(name),
                                );
                                last = name.to_string();
                            }
                        }
                    },
                );
                let _ = tx.send(res);
            });
        match started {
            Ok(_) => {
                let row = self.beside_row(crate::platform::shown(&dest));
                self.watch_pack(row.id, lines);
                self.pack = Some(PackJob {
                    row,
                    cancel,
                    rx,
                    dest,
                });
                self.status = Some(
                    crate::i18n::t(
                        "압축 생성 중… (Esc 취소)",
                        "Creating archive… (Esc to cancel)",
                    )
                    .into(),
                );
            }
            Err(e) => {
                let msg = crate::tr!("압축 생성 실패: {e}", "Archive failed: {e}");
                let failure = Failure::new(pack_failed_title(), msg.clone(), Vec::new());
                self.tell_failure(fail_glue::about(failure, &[dest], ""));
                self.status = Some(msg);
            }
        }
    }

    pub(super) fn tick_pack(&mut self) -> bool {
        let Some(pk) = self.pack.as_ref() else {
            return false;
        };
        let res = match pk.rx.try_recv() {
            Ok(r) => Some(r),
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => None,
        };
        let Some(PackJob { row, dest, .. }) = self.pack.take() else {
            return false;
        };
        let left = match &res {
            Some(Ok(Some(report))) => report.skipped,
            _ => 0,
        };
        if matches!(res, Some(Ok(Some(_)))) {
            self.du_changed();
            self.reload_panel_quiet(0);
            self.reload_panel_quiet(1);
        }
        let (state, msg) = pack_ending(res, &dest);
        self.queue.record(
            row.id,
            tasks::Kind::Archive,
            row.what,
            state,
            msg.clone(),
            left,
        );
        if matches!(state, tasks::State::Failed | tasks::State::Partial) {
            let failure = Failure::new(pack_failed_title(), msg.clone(), Vec::new());
            self.tell_failure(fail_glue::about(failure, &[dest], ""));
        }
        self.status = Some(msg);
        true
    }

    /// F5 in an archive panel: take `sources` (names in the panel's folder)
    /// out into the folder `input` on a worker.
    pub(super) fn start_extract(
        &mut self,
        session: Arc<crate::archive_io::ArchiveSession>,
        sources: &[PathBuf],
        input: &str,
    ) {
        let (cwd, other) = (self.active_panel().cwd.clone(), self.other_panel());
        if !matches!(other.location, Location::Local) {
            self.status = Some(archive_unsupported());
            return;
        }
        let dest_dir = resolve_dest(input, &other.cwd);
        if let Err(why) = crate::platform::misread(&dest_dir) {
            self.status = Some(why);
            return;
        }
        let Some(inner) = crate::archive::inner_of(&cwd, &session.path) else {
            return;
        };
        let names = sources
            .iter()
            .filter_map(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .collect();
        let spec = ExtractSpec {
            session,
            inner,
            names,
            dest_dir,
            src_cwd: cwd,
            ask_bytes: self.archive_ask_bytes,
        };
        // the worker plans it, and asks when it is big, before writing
        self.begin_extract(spec, sources);
    }

    /// "It is big, go on?" The default is to stop: the question may come
    /// long after it was confirmed, so a stray Enter must not start it.
    pub(super) fn large_dialog(bytes: u64, job: &str) -> (Dialog, PendingAction) {
        (
            Dialog::choice_with_default(
                crate::i18n::t("큰 압축 풀기", "Large extraction"),
                vec![
                    crate::tr!(
                        "풀면 {} 가 됩니다. 계속할까요?",
                        "This takes {} when extracted. Go on?",
                        ui::human_size(bytes)
                    ),
                    job.to_string(),
                    esc_answers_later(),
                ],
                [
                    crate::i18n::t("취소(c)", "Cancel"),
                    crate::i18n::t("계속(g)", "Go on"),
                ]
                .map(String::from)
                .to_vec(),
                0,
            )
            .no_wrap(),
            PendingAction::ExtractLarge,
        )
    }

    fn begin_extract(&mut self, spec: ExtractSpec, sources: &[PathBuf]) {
        let from = format!(
            "{} · {}",
            spec.session
                .path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
            sources_label(sources)
        );
        let to = crate::platform::shown(&spec.dest_dir);
        let paths = vec![spec.session.path.clone()];
        self.enqueue(
            Plan::new(
                tasks::Kind::Extract,
                from,
                to,
                paths,
                What::Extract(spec),
                JobKind::Copy,
            )
            .taking(sources),
        );
    }
}
