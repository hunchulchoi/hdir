//! HDIR-149: permissions, owners and links.

use super::*;

impl App {
    pub(super) fn spawn_perm<F>(&mut self, busy_msg: String, what: String, work: F)
    where
        F: FnOnce(Arc<AtomicBool>) -> PermResult + Send + 'static,
    {
        if self.perm.is_some() {
            self.status = Some(
                crate::i18n::t(
                    "이전 권한/소유자 작업이 아직 진행 중",
                    "A permission/owner operation is already running",
                )
                .into(),
            );
            return;
        }
        if let Ok(mut log) = self.perm_failed.lock() {
            log.clear();
        }
        if let Ok(mut noted) = self.perm_noted.lock() {
            *noted = None;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_bg = Arc::clone(&cancel);
        let (tx, rx) = mpsc::channel();
        let started = std::thread::Builder::new()
            .name("hdir-perm".into())
            .spawn(move || {
                let _ = tx.send(work(cancel_bg));
            });
        match started {
            Ok(_) => {
                let row = self.beside_row(what);
                self.perm = Some(PermJob { row, cancel, rx });
                self.status = Some(busy_msg);
            }
            Err(e) => {
                self.status = Some(crate::tr!(
                    "작업 시작 실패: {e}",
                    "Failed to start task: {e}"
                ));
            }
        }
    }

    pub(super) fn tick_perm(&mut self) -> bool {
        // quitting: the result is left for `quit_perm`, which prints it
        if !self.running {
            return false;
        }
        let Some(pm) = self.perm.as_ref() else {
            return false;
        };
        let res = match pm.rx.try_recv() {
            Ok(r) => Some(r),
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => None,
        };
        let Some(row) = self.perm.take().map(|p| p.row) else {
            return false;
        };
        self.journal_perm();
        let mut left = 0;
        let (state, msg) = match res {
            Some(Ok(PermEnd::Done(m))) => (tasks::State::Done, m),
            Some(Ok(PermEnd::Partial { text, left: n })) => {
                left = n;
                (tasks::State::Partial, text)
            }
            Some(Ok(PermEnd::Cancelled(m))) => (tasks::State::Cancelled, m),
            Some(Err(e)) => (tasks::State::Failed, e),
            None => {
                let m = crate::i18n::t(
                    "권한/소유자 작업이 비정상 종료됨",
                    "Permission/owner worker stopped unexpectedly",
                );
                (tasks::State::Failed, m.into())
            }
        };
        let what = row.what.clone();
        self.queue.record(
            row.id,
            tasks::Kind::Perm,
            row.what,
            state,
            msg.clone(),
            left,
        );
        // taken however it ended: a cancelled one leaves nothing behind
        let mut details = self
            .perm_failed
            .lock()
            .map(|mut l| std::mem::take(&mut *l))
            .unwrap_or_default();
        // a server's answer with a line for each item: the rest are rows
        let msg = match msg.split_once('\n') {
            Some((first, rest)) => {
                details.extend(rest.lines().map(str::to_string));
                first.to_string()
            }
            None => msg,
        };
        if matches!(state, tasks::State::Failed | tasks::State::Partial) {
            let unnamed = details.is_empty();
            let mut failure = Failure::new(fail_glue::perm_failed_title(), msg.clone(), details);
            if unnamed {
                failure.items = vec![what];
            }
            if state == tasks::State::Partial {
                failure = failure.note(crate::i18n::t(
                    "일부만 처리되었을 수 있음",
                    "Part of it may be done already",
                ));
            }
            self.tell_failure(failure);
        }
        self.status = Some(msg);
        // also after a failure: the other items may be changed
        self.perm_reload = [true; 2];
        self.tick_perm_reload();
        true
    }

    /// Read the panels again that a permission change left to do, as soon as
    /// nothing is being loaded there.
    pub(super) fn tick_perm_reload(&mut self) -> bool {
        let mut changed = false;
        for idx in 0..2 {
            if self.perm_reload[idx] && self.panels[idx].loading.is_none() {
                self.perm_reload[idx] = false;
                self.reload_panel_quiet(idx);
                changed = true;
            }
        }
        changed
    }

    fn selected_perm_targets(&self) -> (Vec<PathBuf>, Option<Arc<RemoteSession>>) {
        let panel = self.active_panel();
        let remote = panel.location.session().cloned();
        let names = self.selected_or_current();
        let paths = names
            .iter()
            .map(|n| {
                if remote.is_some() {
                    crate::clipboard::full_path(&panel.cwd, n, true)
                } else {
                    panel.path_of(n)
                }
            })
            .collect();
        (paths, remote)
    }

    /// The new content of a file that is being saved comes with the rights and
    /// the owner it had when it was read: a change of them now would be lost.
    pub(super) fn perm_waits_for_a_save(
        &mut self,
        on: Option<&RemoteSession>,
        paths: &[PathBuf],
    ) -> bool {
        let why = on.and_then(|s| self.saving_in(s, paths));
        let waits = why.is_some();
        if waits {
            self.status = why;
        }
        waits
    }

    /// Quick execute permission toggle (+x / -x) on selected or cursor entries.
    pub(super) fn run_toggle_exec(&mut self) {
        if self.pasted_key_refused() {
            return;
        }
        let (paths, remote) = self.selected_perm_targets();
        if self.perm_waits_for_a_save(remote.as_deref(), &paths) {
            return;
        }
        let n = paths.len();
        let what = perm_what("+x/-x", &paths);
        let log = Arc::clone(&self.perm_failed);
        let noted = Arc::clone(&self.perm_noted);
        let journaled = self.journal_on();
        self.spawn_perm(
            crate::i18n::t("실행 권한 변경 중…", "Toggling execute permission…").into(),
            what,
            move |cancel| {
                let (ko, en) = ("실행 권한 전환", "Execute toggle");
                match remote {
                    Some(sess) => server_perm_end(
                        crate::perm_journal::noted_server(
                            &noted,
                            (crate::journal::Op::Chmod, false),
                            &sess.name,
                            &paths,
                            &cancel,
                            &|| crate::perm_journal::look_server(&sess, &paths, journaled, &cancel),
                            || crate::remote_ops::toggle_exec(&sess, &paths, &cancel),
                        ),
                        ko,
                        en,
                        crate::tr!(
                            "{n}개 항목 실행 권한 전환 완료",
                            "Toggled execute permission on {n} item(s)"
                        ),
                    ),
                    None => local_perm_end(
                        fail_glue::keep_failed(
                            &log,
                            crate::perm_journal::noted(
                                &noted,
                                crate::journal::Op::Chmod,
                                &paths,
                                false,
                                || crate::perms::local_toggle_exec(&paths),
                            )?,
                        ),
                        ko,
                        en,
                    ),
                }
            },
        );
    }

    /// Open `chmod` input dialog for selected or cursor entries.
    pub(super) fn open_chmod(&mut self) {
        let (paths, remote) = self.selected_perm_targets();
        let initial = self
            .active_panel()
            .current()
            .filter(|e| e.mode != 0)
            .map(|e| format!("{:04o}", e.mode & 0o7777))
            .unwrap_or_else(|| "0644".to_string());
        self.dialog = Some((
            Dialog::input(
                crate::i18n::t("권한 변경 (chmod)", "Change permissions (chmod)"),
                crate::i18n::t(
                    "8진수/rwx [-R 재귀] (예: 755, 644 -R):",
                    "Octal/rwx [-R recursive] (e.g. 755, 644 -R):",
                ),
                &initial,
            ),
            PendingAction::Chmod { paths, remote },
        ));
    }

    /// Open `chown` input dialog for selected or cursor entries.
    pub(super) fn open_chown(&mut self) {
        let (paths, remote) = self.selected_perm_targets();
        self.dialog = Some((
            Dialog::input(
                crate::i18n::t("소유자 변경 (chown)", "Change owner (chown)"),
                crate::i18n::t(
                    "소유자[:그룹] [-R 재귀] (예: user:group):",
                    "owner[:group] [-R recursive] (e.g. user:group):",
                ),
                "",
            ),
            PendingAction::Chown { paths, remote },
        ));
    }

    /// Open `ln -s` dialog creating a symlink in the opposite panel (or active
    /// panel when the opposite panel is on a different host/type) pointing to
    /// the cursor entry.
    pub(super) fn open_make_symlink(&mut self) {
        let active = self.active_panel();
        let Some(entry) = active.current() else {
            return;
        };
        let remote = active.location.session().cloned();
        let target = if remote.is_some() {
            crate::clipboard::full_path(&active.cwd, &entry.os_name, true)
        } else {
            active.path_of(&entry.os_name)
        };
        let other = &self.panels[1 - self.active];
        let same_side = match (&active.location, &other.location) {
            (Location::Local, Location::Local) => true,
            (Location::Remote(a), Location::Remote(b)) => Arc::ptr_eq(a, b),
            _ => false,
        };
        let same_side = same_side && self.why_no_other_files().is_none();
        let (dest_dir, suggested) = if same_side && other.cwd != active.cwd {
            (other.cwd.clone(), entry.name.clone())
        } else {
            (active.cwd.clone(), format!("{}.link", entry.name))
        };
        self.dialog = Some((
            Dialog::input(
                crate::i18n::t("심볼릭 링크 생성 (ln -s)", "Create symbolic link (ln -s)"),
                &crate::tr!(
                    "대상: {} → 링크 이름 ({}):",
                    "Target: {} → Link name ({}):",
                    target.display(),
                    dest_dir.display()
                ),
                &suggested,
            ),
            PendingAction::MakeSymlink {
                target,
                dest_dir,
                remote,
            },
        ));
    }
}
