//! Packing and unpacking archives.

use super::*;

impl App {
    /// Alt+F5: prompt for destination `.zip`, `.tar.gz` or `.7z` and pack selected
    /// items.
    pub(super) fn open_pack(&mut self) {
        let active = self.active_panel();
        let names = self.selected_or_current();
        let sources: Vec<PathBuf> = names.iter().map(|n| active.path_of(n)).collect();
        let active_cwd = active.cwd.clone();
        let other = &self.panels[1 - self.active];
        let dest_dir = if self.why_no_other_files().is_none()
            && !other.location.is_remote()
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
                    "압축 생성 (.zip / .tar.gz / .7z)",
                    "Create archive (.zip / .tar.gz / .7z)",
                ),
                crate::i18n::t("대상 파일:", "Destination:"),
                &suggested.to_string_lossy(),
            ),
            PendingAction::Pack { sources, dest_dir },
        ));
    }

    /// The archive files among `names` of the panel on `side`: the first
    /// name that is not one, else all their paths.
    pub(super) fn archives_among(
        &self,
        side: usize,
        names: &[OsString],
    ) -> Result<Vec<PathBuf>, OsString> {
        let panel = &self.panels[side];
        let called_so =
            |n: &OsString| crate::archive::kind_of(&file_name_of(&panel.path_of(n))).is_some();
        // (asked at every drawing of a menu: the listing is gone through only
        // for several, all with the right names)
        if let Some(n) = names.iter().find(|n| !called_so(n)) {
            return Err(n.clone());
        }
        let is_file = |e: &crate::panel::Entry| {
            matches!(
                e.kind,
                EntryKind::File
                    | EntryKind::Symlink {
                        target_is_dir: false
                    }
            )
        };
        if let ([one], Some(here)) = (names, panel.current())
            && here.os_name == *one
        {
            return match is_file(here) {
                true => Ok(vec![panel.path_of(one)]),
                false => Err(one.clone()),
            };
        }
        let wanted: std::collections::HashSet<&OsString> = names.iter().collect();
        let files: std::collections::HashSet<&OsString> = (panel.entries.iter())
            .chain(&panel.all)
            .filter(|e| wanted.contains(&e.os_name) && is_file(e))
            .map(|e| &e.os_name)
            .collect();
        names
            .iter()
            .map(|n| match files.contains(n) {
                true => Ok(panel.path_of(n)),
                false => Err(n.clone()),
            })
            .collect()
    }

    /// What `Unpack` would take, or why it does nothing.
    pub(super) fn unpack_targets(&self) -> Result<Vec<PathBuf>, String> {
        if self.active_panel().location.is_remote() {
            return Err(crate::i18n::t(
                "서버의 압축 파일은 아직 풀 수 없음 (이 컴퓨터의 파일만)",
                "Archives on a server cannot be unpacked yet (files of this computer only)",
            )
            .into());
        }
        if let Some(why) = self.why_nothing_taken() {
            return Err(why);
        }
        self.archives_among(self.active, &self.selected_or_current())
            .map(crate::archive::one_of_each_set)
            .map_err(|name| {
                let name = crate::search_view::clean(&name.to_string_lossy());
                crate::tr!(
                    "압축 파일이 아님: {name} (.zip .tar .tar.gz .tgz .7z .egg만)",
                    "Not an archive: {name} (.zip .tar .tar.gz .tgz .7z .egg only)"
                )
            })
    }

    /// Ask where to unpack the chosen archives.
    pub(super) fn open_unpack(&mut self) {
        let archives = match self.unpack_targets() {
            Ok(a) => a,
            Err(why) => {
                self.status = Some(why);
                return;
            }
        };
        let Some(first) = archives.first() else {
            return;
        };
        let side = 1 - self.active;
        let other = &self.panels[side];
        let base = match (&other.location, self.why_no_other_files()) {
            (Location::Local, None) => other.cwd.clone(),
            _ => first.parent().map_or_else(PathBuf::new, Path::to_path_buf),
        };
        let (prompt, suggested) = if archives.len() == 1 {
            let prompt = crate::i18n::t(
                "이 폴더에 풀기 (없으면 만듦):",
                "Into this folder (made when missing):",
            );
            let name = folder_for(first, &self.names_shown_in(&base));
            (prompt, base.join(name))
        } else {
            let prompt = crate::i18n::t(
                "이 폴더 아래에 하나씩 폴더를 만들어 풀기:",
                "Below this folder, one folder for each:",
            );
            (prompt, base.clone())
        };
        self.dialog = Some((
            Dialog::input(
                crate::i18n::t("압축 풀기", "Unpack"),
                prompt,
                &crate::platform::shown(&suggested),
            ),
            PendingAction::Unpack {
                archives,
                base,
                suggested,
            },
        ));
    }

    /// The names (as [`crate::archive::name_key`] tells them apart) that a
    /// panel showing `base` lists; the disk is not asked.
    fn names_shown_in(&self, base: &Path) -> std::collections::HashSet<String> {
        (self.panels.iter())
            .filter(|p| matches!(p.location, Location::Local) && p.cwd == base)
            .flat_map(|p| p.entries.iter().chain(&p.all))
            .map(|e| crate::archive::name_key(&e.name))
            .collect()
    }

    /// One job for each archive: into the folder typed, or with several into
    /// a folder of its own below it.
    pub(super) fn start_unpack(
        &mut self,
        archives: Vec<PathBuf>,
        base: &Path,
        suggested: &Path,
        input: &str,
    ) {
        if input.trim().is_empty() {
            self.status = Some(
                crate::i18n::t(
                    "풀 폴더를 입력하지 않아 풀지 않음",
                    "No folder typed: nothing is unpacked",
                )
                .into(),
            );
            return;
        }
        // unchanged: the very path, which its text may not say exactly
        let typed = if input == crate::platform::shown(suggested) {
            suggested.to_path_buf()
        } else {
            resolve_dest(input, base)
        };
        let several = archives.len() > 1;
        let mut taken = self.names_shown_in(&typed);
        let mut jobs = Vec::new();
        for archive in archives {
            let dest = if several {
                let name = folder_for(&archive, &taken);
                taken.insert(crate::archive::name_key(&name));
                typed.join(name)
            } else {
                typed.clone()
            };
            if let Err(why) = crate::platform::misread(&dest) {
                self.status = Some(why);
                return;
            }
            jobs.push((archive, dest));
        }
        for (archive, dest_dir) in jobs {
            let Some(kind) = crate::archive::kind_of(&file_name_of(&archive)) else {
                continue;
            };
            let spec = ExtractSpec {
                session: Arc::new(crate::archive_io::ArchiveSession::new(
                    archive.clone(),
                    kind,
                )),
                take: Take::Whole,
                dest_dir,
                ask_bytes: self.archive_ask_bytes,
            };
            // the line is full: the rest stays selected
            if !self.begin_extract(spec, None) {
                break;
            }
        }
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
                let title = pack_failed_title(tasks::State::Failed);
                let failure = Failure::new(title, msg.clone(), Vec::new());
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
            self.disk_changed();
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
            let failure = Failure::new(pack_failed_title(state), msg.clone(), Vec::new());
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
            take: Take::Names {
                inner,
                names,
                src_cwd: cwd,
            },
            dest_dir,
            ask_bytes: self.archive_ask_bytes,
        };
        // the worker plans it, and asks when it is big, before writing
        self.begin_extract(spec, Some(sources));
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

    /// Put it in the line; `inside`: the entries of the archive picked for
    /// it, none for the whole archive. False when the line is full.
    fn begin_extract(&mut self, spec: ExtractSpec, inside: Option<&[PathBuf]>) -> bool {
        let archive = file_name_of(&spec.session.path);
        let from = match inside {
            Some(sources) => format!("{archive} · {}", sources_label(sources)),
            None => archive,
        };
        let to = crate::platform::shown(&spec.dest_dir);
        let paths = vec![spec.session.path.clone()];
        let plan = Plan::new(
            tasks::Kind::Extract,
            from,
            to,
            paths,
            What::Extract(spec),
            JobKind::Copy,
        );
        let plan = match inside {
            Some(sources) => plan.taking(sources),
            None => plan,
        };
        self.enqueue(plan).is_some()
    }
}

/// The name of the folder for `archive`, none of those `taken`.
fn folder_for(archive: &Path, taken: &std::collections::HashSet<String>) -> String {
    let stem = crate::archive::unpack_stem(&file_name_of(archive), cfg!(windows));
    crate::archive::free_name(&stem, |name| {
        taken.contains(&crate::archive::name_key(name))
    })
}

fn file_name_of(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}
