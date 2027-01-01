//! Quitting while work goes on: what is ended, what is cut short, what is said.
//! When quitting is refused and "cancel all" are in `quit_glue.rs`.

use super::*;

impl App {
    /// Stop at once for a signal (SIGTERM, SIGHUP, SIGINT): like a quit key
    /// without the question, and the shell does not follow.
    pub fn terminate(&mut self) {
        self.quit(Leaving::NoCd);
    }

    #[cfg(test)]
    pub(crate) fn quit_for_restart(&mut self) {
        self.quit(Leaving::Restart);
    }

    /// Did the run end through Restart? Not after a signal, a closed window
    /// or an error.
    pub fn restart_wanted(&self) -> bool {
        !self.running && self.restart
    }

    /// A quit, no restart, with the shell following as chosen so far.
    pub(super) fn plain_leave(&self) -> Leaving {
        if self.cd_on_exit {
            Leaving::Cd
        } else {
            Leaving::NoCd
        }
    }

    /// Stop the app; `cd`: whether the shell should follow the active panel,
    /// or hdir start again.
    pub(super) fn quit(&mut self, cd: Leaving) {
        if cd == Leaving::Restart && !self.may_restart() {
            return self.quit_block.close();
        }
        // nothing may start from here on (`pump_queue`); the waiting jobs are
        // dropped and the running one is told to stop, so it cleans up a
        // partial file instead of being cut off (`quit_jobs` waits for it);
        // a question it waits on is answered "cancel"
        self.quitting = true;
        self.stop_update_check();
        self.stop_plugin_registry();
        self.queue.drop_waiting();
        self.quit_finder();
        self.cd_on_exit = cd != Leaving::NoCd;
        self.restart = cd == Leaving::Restart;
        self.running = false;
        self.quit_block.close();
        self.close_tool_log();
        self.stop_plugin_action();
        self.drop_shells();
        if let Some(job) = self.job.as_mut() {
            job.handle.cancel();
            job.cancelling = true;
        }
        if let Some(pk) = self.pack.as_ref() {
            pk.cancel.store(true, Ordering::Relaxed);
        }
        if let Some(pm) = self.perm.as_ref() {
            pm.cancel.store(true, Ordering::Relaxed);
        }
        if let Some(new) = self.new_copy.as_ref() {
            new.reins.cancel.store(true, Ordering::Relaxed);
        }
        // it stops after the item it is at, and writes what is back
        if let Some((_, wait)) = self.journal_run.as_ref() {
            wait.watch().cancel();
        }
    }

    /// The quit question is open: nothing may take over the terminal now.
    pub(super) fn quit_asking(&self) -> bool {
        matches!(self.dialog, Some((_, PendingAction::Quit { .. })))
    }

    /// Queued edit / shell / run / monitor / ssh-password work may take the
    /// terminal: not while the quit question, the window of a refused quit
    /// or update, or "cancel all?" is open, not while a tool window is being
    /// typed in or asks, and never once the app is stopping (the main loop
    /// would run it in the pass that ends it).
    /// None of that work is something the window waits for.
    pub(super) fn terminal_free(&self) -> bool {
        self.staying() && !self.tool_busy() && !self.box_is_open()
    }

    /// Running, and no question about leaving is up.
    pub(super) fn staying(&self) -> bool {
        self.running
            && !self.quit_asking()
            && !self.quit_block.is_open()
            && !self.cancel_all_asking()
    }

    /// The person is on the way out, so no job may start: "cancel all and
    /// quit" is asked or waits for its jobs, or "end by force?" is up.
    pub(super) fn leaving(&self) -> bool {
        self.quit_block.cancelling_all()
            || self.cancel_all_asking()
            || matches!(
                self.dialog,
                Some((Dialog::Choice { .. }, PendingAction::Quit { .. }))
            )
    }

    /// The exit wait: one pass for everything quitting stopped.
    ///
    /// One deadline for the lot: the file job (see [`quit_job`](Self::quit_job),
    /// which prints how it ended) and a running delete, which cannot be
    /// stopped and is waited for within the same limit. Each problem is said
    /// once. `false` = something did not end cleanly (exit non-zero).
    pub fn quit_jobs(&mut self, timeout: Duration, err: &mut dyn std::io::Write) -> bool {
        let end = Instant::now() + timeout;
        // before the waits: what ends during them is said by its own line
        self.say_waiting_failures(err);
        self.finish_shells();
        self.stop_list_readers(end);
        // (it tidies up while the others are waited for)
        self.stop_git_write();
        let left = end.saturating_duration_since(Instant::now());
        let clean = self.quit_job(left, err);
        // (how much of its copy is there is known now)
        self.journal_recipe();
        let left = end.saturating_duration_since(Instant::now());
        let clean = self.quit_pack(left.max(PERM_STOP_MIN), err) && clean;
        let left = end.saturating_duration_since(Instant::now());
        // the file job may have used it all up; a moment is enough to stop
        let clean = self.quit_perm(left.max(PERM_STOP_MIN), err) && clean;
        let clean = self.quit_git_write(end, err) && clean;
        let left = end.saturating_duration_since(Instant::now());
        let clean = self.quit_new_copy(left.max(PERM_STOP_MIN), err) && clean;
        let over = self.finish_jobs_by(end);
        // what else failed during the waits
        self.say_waiting_failures(err);
        let problems = std::mem::take(&mut self.quit_problems);
        let clean = clean && problems.is_empty();
        for p in &problems {
            let _ = writeln!(
                err,
                "hdir: {}",
                crate::compare_view::sanitize(&p.replace('\n', " "))
            );
        }
        let mut told = problems;
        if over {
            self.record_ending(told);
            return clean;
        }
        // the file job's own timeout message is already out; a delete that
        // is still going gets its line
        if (self.task_job.is_some() && self.task.is_some()) || self.remote_deleting() {
            let left = format!(
                "{}: {}",
                crate::tr!("작업이 끝나기 전에 종료함", "quit before a job ended"),
                crate::i18n::t(
                    "삭제가 일부만 끝났을 수 있음",
                    "a delete may be only partly done"
                )
            );
            let _ = writeln!(err, "hdir: {left}");
            told.push(left);
        }
        self.record_ending(told);
        false
    }

    /// Stop an archive being made, wait up to `timeout` for it, and say on
    /// `err` how it ended unless it was all done. `false` = it failed, left
    /// something out, or was still going.
    fn quit_pack(&mut self, timeout: Duration, err: &mut dyn std::io::Write) -> bool {
        let Some(pk) = self.pack.take() else {
            return true;
        };
        pk.cancel.store(true, Ordering::Relaxed);
        let end = match pk.rx.try_recv() {
            Err(TryRecvError::Empty) => {
                let secs = timeout.as_millis().div_ceil(1000);
                let _ = writeln!(
                    err,
                    "hdir: {}",
                    crate::tr!(
                        "압축이 멈추기를 기다리는 중 (최대 {secs}초)…",
                        "waiting up to {secs} s for the archive to stop…"
                    )
                );
                pk.rx.recv_timeout(timeout)
            }
            Err(TryRecvError::Disconnected) => Err(mpsc::RecvTimeoutError::Disconnected),
            Ok(r) => Ok(r),
        };
        let (text, state) = match end {
            Err(mpsc::RecvTimeoutError::Timeout) => {
                let dest = crate::platform::shown(&pk.dest);
                let text = crate::tr!(
                    "압축이 아직 끝나지 않음: {dest} (만들어지지 않았을 수 있고, 같은 폴더에 임시 파일 .tmp*이 남을 수 있음)",
                    "the archive is not finished yet: {dest} (it may not be made, and a .tmp* file may be left beside it)"
                );
                (text, tasks::State::Failed)
            }
            end => {
                let (state, text) = pack_ending(end.ok(), &pk.dest);
                if state == tasks::State::Done {
                    return true;
                }
                (text, state)
            }
        };
        let clean = state == tasks::State::Cancelled;
        let _ = writeln!(err, "hdir: {}", crate::compare_view::sanitize(&text));
        if !clean {
            let failure = Failure::new(pack_failed_title(state), text, Vec::new());
            self.record_failure(&fail_glue::about(failure, &[pk.dest], ""));
        }
        clean
    }

    /// Stop a permission or owner change, wait up to `timeout` for it, and
    /// say on `err` how it ended unless it was all done. `false` = it failed
    /// or was still going.
    fn quit_perm(&mut self, timeout: Duration, err: &mut dyn std::io::Write) -> bool {
        let Some(pm) = self.perm.take() else {
            return true;
        };
        pm.cancel.store(true, Ordering::Relaxed);
        let end = match pm.rx.try_recv() {
            Err(TryRecvError::Empty) => {
                let secs = timeout.as_millis().div_ceil(1000);
                let _ = writeln!(
                    err,
                    "hdir: {}",
                    crate::tr!(
                        "권한·소유자 변경이나 링크 만들기가 멈추기를 기다리는 중 (최대 {secs}초)…",
                        "waiting up to {secs} s for the permission change or link to stop…"
                    )
                );
                pm.rx.recv_timeout(timeout)
            }
            Err(TryRecvError::Disconnected) => Err(mpsc::RecvTimeoutError::Disconnected),
            Ok(r) => Ok(r),
        };
        // (one that is still running is there as not ended)
        self.journal_perm();
        let (text, clean) = match end {
            Ok(Ok(PermEnd::Done(_))) => return true,
            Ok(Ok(PermEnd::Cancelled(m))) => (m, true),
            Ok(Ok(PermEnd::Partial { text, .. })) => (text, false),
            Ok(Err(e)) => (e, false),
            Err(mpsc::RecvTimeoutError::Timeout) => (
                crate::tr!(
                    "권한·소유자 변경이나 링크 만들기가 아직 끝나지 않음: 일부만 되었을 수 있고, 서버에서 하던 작업은 서버에서 계속될 수 있음",
                    "the permission change or link is still running: it may be only partly done, and work on a server may go on there"
                ),
                false,
            ),
            Err(mpsc::RecvTimeoutError::Disconnected) => (
                crate::tr!(
                    "권한/소유자 작업이 비정상 종료됨",
                    "Permission/owner worker stopped unexpectedly"
                ),
                false,
            ),
        };
        // one line for each item, as for a waiting box
        let mut lines = text.lines();
        let head = lines.next().unwrap_or_default();
        let _ = writeln!(err, "hdir: {}", crate::compare_view::sanitize(head));
        let mut rows: Vec<String> = lines.map(str::to_string).collect();
        if !clean && let Ok(mut log) = self.perm_failed.lock() {
            rows.append(&mut log);
        }
        fail_glue::say_rows(err, rows.iter().map(String::as_str));
        if !clean {
            let title = fail_glue::perm_failed_title();
            self.record_failure(&Failure::new(title, head, rows));
        }
        clean
    }

    /// After the terminal is back: ask the job to stop (again) and wait up to
    /// `timeout` for it to clean up its temporary files. Says so on `err`
    /// when it really waits, and prints what went wrong (it may name a
    /// `.hdir-bak-*` file holding an original). `false` = the job was still
    /// running or ended with an error, and the process should exit non-zero.
    pub fn quit_job(&mut self, timeout: Duration, err: &mut dyn std::io::Write) -> bool {
        let Some(job) = self.job.as_ref() else {
            return true;
        };
        job.handle.cancel();
        let (id, kind) = (job.id, job.kind);
        if !job.handle.is_finished() {
            let secs = timeout.as_millis().div_ceil(1000);
            let _ = writeln!(
                err,
                "hdir: {}",
                crate::tr!(
                    "파일 작업이 멈추기를 기다리는 중 (최대 {secs}초)…",
                    "waiting up to {secs} s for the file job to stop…"
                )
            );
        }
        let start = Instant::now();
        while !job.handle.is_finished() {
            // (one that answers does so long before this)
            if start.elapsed() >= timeout / 2 {
                job.handle.finder().cut();
            }
            if start.elapsed() >= timeout {
                let why = if kind == JobKind::Delete {
                    crate::i18n::t(
                        "영구 삭제가 아직 진행 중: 일부는 이미 지워졌고 나머지는 남아 있을 수 있음",
                        "the permanent delete is still running: some items are already gone and the rest may be left"
                    )
                    .to_string()
                } else {
                    crate::tr!(
                        "파일 작업이 아직 끝나지 않음: 임시 파일(.hdir-tmp-*, .hdir-bak-*, 서버의 .hdir-xfer.*)이 남을 수 있고, 옮기던 항목이 그 안에 있을 수 있음",
                        "the file job is still running: temporary files (.hdir-tmp-*, .hdir-bak-*, .hdir-xfer.* on the server) may be left, and an item being moved may be in them"
                    )
                };
                let _ = writeln!(err, "hdir: {why}");
                self.record_quit_running(id, &why);
                let noted = self.journal_job_unheard(id);
                self.recipe_copy_noted(id, noted);
                return false;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let mut clean = true;
        let copied = (job.view.files_total, job.view.bytes_total);
        for ev in job.handle.try_events() {
            if let JobEvent::Finished { report } = ev {
                let record = self.journal_job_end(id, &report, copied, false);
                self.recipe_copy_noted(id, record.is_some());
                let (lines, ok) = quit_report(&report, kind);
                clean &= ok;
                for l in lines {
                    let _ = writeln!(err, "hdir: {l}");
                }
                self.record_quit_job((id, kind), &report, ok);
            }
        }
        clean
    }

    /// Rebuild the open quit question from what runs now (same `cd`), so its
    /// warning is true when it is answered. An unchanged one keeps the button
    /// the person moved to.
    pub(super) fn refresh_quit_question(&mut self) -> bool {
        let Some((_, PendingAction::Quit { cd, ctx })) = self.dialog else {
            return false;
        };
        let fresh = self.quit_dialog(cd, ctx);
        let text = |d: &Dialog| match d {
            Dialog::Confirm { message, .. } => Some((false, message.clone())),
            Dialog::Choice { message, .. } => Some((true, message.clone())),
            Dialog::Input { .. } => None,
        };
        let old = self.dialog.as_ref().and_then(|d| text(&d.0));
        let new = text(&fresh.0);
        if old == new {
            return false;
        }
        // the red one's Enter cancels, the plain one's quits: no key on its
        // way may answer the new one
        let turned_plain = old.is_some_and(|o| o.0) && new.is_some_and(|n| !n.0);
        if turned_plain && !self.ask_guard.is_zero() {
            self.quit_guard = Some((self.mono)() + self.ask_guard);
        }
        self.dialog = Some(fresh);
        true
    }

    /// A quit key. While a job runs it is refused (HDIR-337); else stop at
    /// once when `confirm_quit` is off, or ask.
    pub(super) fn quit_or_ask(&mut self, cd: Leaving, ctx: Context) {
        self.quit_guard = None;
        if cd == Leaving::Restart && !self.may_restart() {
            return;
        }
        if self.quit_refused() {
            return self.refuse_quit(cd, ctx);
        }
        self.quit_block.close();
        // quitting under a job that does not stop is always asked, whatever
        // `confirm_quit` says (HDIR-214)
        if self.settings.confirm_quit || self.quit_cuts_short() {
            self.dialog = Some(self.quit_dialog(cd, ctx));
        } else if !self.pasted_key_refused() {
            self.quit(cd);
        }
    }

    /// Is there a job that has to end before the program is replaced or the
    /// terminal is given away? The panel shell goes on through both.
    pub(super) fn jobs_run(&self) -> bool {
        self.blockers().iter().any(|b| !b.is_shell())
    }

    /// Is there work that quitting would cut short ([`App::blockers`])?
    pub(super) fn quit_cuts_short(&self) -> bool {
        !self.blockers().is_empty()
    }

    /// "Quit hdir?"; where quitting would cut something short (it is only
    /// reached once that hangs, HDIR-337) a red "end by force?" that names
    /// it, Cancel chosen. The wording follows what really happens:
    /// a job is cancelled and `main` waits up to 5 s for it to clean up;
    /// uploads get up to 10 s and the edited copy of what did not arrive is
    /// kept; a task that changes something is not waited for. A listing or a
    /// reload loses nothing and is not mentioned.
    pub(super) fn quit_dialog(&self, cd: Leaving, ctx: Context) -> (Dialog, PendingAction) {
        let t = crate::i18n::t;
        let cut = self.cut_short_lines();
        let restart = cd == Leaving::Restart;
        let title = if restart {
            t("다시 시작", "Restart")
        } else {
            t("종료", "Quit")
        };
        // what the new process cannot open again
        let away = restart
            && (self.panels.iter().zip(&self.trash_views))
                .any(|(p, trash)| !matches!(p.location, Location::Local) || trash.is_some());
        let away = away.then(|| {
            t(
                "서버·압축 파일·휴지통·찾은 목록을 보는 패널은 이 컴퓨터의 폴더로 돌아옵니다",
                "A panel on a server, an archive, the trash or a found list comes back in a folder of this computer",
            )
        });
        let dialog = if cut.is_empty() {
            let question = if restart {
                t("hdir를 다시 시작할까요?", "Restart hdir?")
            } else {
                t("hdir를 끝낼까요?", "Quit hdir?")
            };
            let lines = std::iter::once(question).chain(away).map(String::from);
            Dialog::confirm(title, lines.collect()).wrapped()
        } else {
            let question = if restart {
                t(
                    "작업이 멈추지 않습니다. hdir를 강제로 끝내고 다시 시작할까요?",
                    "A job has not stopped. End hdir by force and restart it?",
                )
            } else {
                t(
                    "작업이 멈추지 않습니다. hdir를 강제로 끝낼까요?",
                    "A job has not stopped. End hdir by force?",
                )
            };
            // wrapped here: a red question cuts a long line in the middle
            let room = self.question_width();
            let mut lines = vec![question.to_string()];
            lines.extend(away.iter().flat_map(|l| crate::dialog::wrap_line(l, room)));
            // rounded up: it says "up to"
            let secs = self.longest_quit_wait().as_millis().div_ceil(1000);
            if secs > 0 {
                let line = crate::tr!(
                    "끝내기까지 최대 {secs}초 걸립니다",
                    "Quitting may take up to {secs} s"
                );
                lines.extend(crate::dialog::wrap_line(&line, room));
            }
            lines.extend(cut.iter().flat_map(|l| crate::dialog::wrap_line(l, room)));
            Dialog::danger_choice(title, lines, t("강제 종료", "Force"), t("취소", "Cancel"))
        };
        (dialog, PendingAction::Quit { cd, ctx })
    }

    /// The waits of the quit steps that would have something to wait for,
    /// added up: saving the settings, `--cwd-file`, zoxide, saving the ssh
    /// config, stopping the jobs, the uploads.
    fn longest_quit_wait(&self) -> Duration {
        let jobs = self.job.is_some()
            || self.pack.is_some()
            || self.perm.is_some()
            || self.new_copy.is_some()
            || self.git_write.writes()
            || (self.task_job.is_some() && self.task.is_some())
            || self.journal_run.is_some()
            || self.remote_deleting();
        let ending = crate::startup::longest_end_wait(
            self.config_dir.is_some(),
            self.writes_cwd_file,
            self.settings.dir_jump.update_zoxide,
        );
        [
            (self.server_ui.saving(), crate::startup::SERVER_SAVE_WAIT),
            (jobs, crate::startup::JOBS_WAIT),
            (
                self.has_uploads() || self.has_wiki_writes(),
                FORCED_UPLOAD_WAIT,
            ),
        ]
        .into_iter()
        .filter_map(|(waits, wait)| waits.then_some(wait))
        .sum::<Duration>()
            + ending
    }

    /// What quitting now would cut short, one line each; empty when nothing.
    pub(super) fn cut_short_lines(&self) -> Vec<String> {
        let mut lines = Vec::new();
        if let Some(title) = self.boxed_program() {
            lines.push(crate::tr!(
                "실행 중인 프로그램을 끝냄: {title}",
                "ending the program that runs: {title}"
            ));
        }
        if let Some((what, _)) = self.plugin_blocker() {
            lines.push(crate::tr!(
                "플러그인 동작이 실행 중입니다. 끝내면 중간에 멈춥니다: {what}",
                "A plugin's action is running; quitting ends it part-way: {what}"
            ));
        }
        if self.git_write.writes() {
            let what = match self.git_write.clones() {
                Some(_) => crate::i18n::t(
                    "git clone이 받는 중입니다. 끝내면 멈추고 최대 5초 기다립니다.",
                    "git clone is downloading. Quitting stops it and waits up to 5 seconds.",
                ),
                None => crate::i18n::t(
                    "git이 저장소를 바꾸는 중입니다. 끝내면 멈추고 최대 5초 기다립니다.",
                    "git is changing the repository. Quitting stops it and waits up to 5 seconds.",
                ),
            };
            lines.push(what.into());
        }
        if self.cron_writing() {
            lines.push(
                crate::i18n::t(
                    "예약 작업을 crontab에 쓰는 중입니다. 끝내면 저장되지 않았거나 결과를 확인하지 못할 수 있습니다.",
                    "A scheduled job is being written to the crontab. Quitting may leave it unsaved or unconfirmed.",
                )
                .into(),
            );
        }
        if self.env_writing() {
            lines.push(
                crate::i18n::t(
                    ".env 파일을 저장하는 중입니다. 끝내면 저장되지 않았거나 결과를 확인하지 못할 수 있습니다.",
                    "A .env file is being saved. Quitting may leave it unsaved or unconfirmed.",
                )
                .into(),
            );
        }
        if self.server_ui.saving() {
            lines.push(
                crate::i18n::t("ssh 설정을 저장하는 중", "The ssh config is being saved").into(),
            );
        }
        let (running, waiting) = (
            self.queue.running().is_some() as usize,
            self.queue.waiting(),
        );
        if running + waiting > 0 {
            lines.push(crate::tr!(
                "실행 중 {running}개, 대기 {waiting}개 작업이 있음",
                "running {running}, waiting {waiting}"
            ));
            if waiting > 0 {
                lines.push(
                    crate::i18n::t(
                        "대기 중인 작업은 실행되지 않고 버려집니다.",
                        "The waiting jobs are dropped and will not run.",
                    )
                    .into(),
                );
            }
        }
        if self.task_job.is_some() && self.task.is_some() {
            // a delete has no way to stop part-way
            lines.push(
                crate::i18n::t(
                    "실행 중인 삭제는 중간에 멈출 수 없어 일부만 끝날 수 있습니다.",
                    "A running delete cannot be stopped part-way: only some items may be done.",
                )
                .into(),
            );
        } else if self
            .task
            .as_ref()
            .is_some_and(|t| matches!(t.kind, BgKind::TrashPurge { .. }))
        {
            lines.push(
                crate::i18n::t(
                    "휴지통 비우기(영구 삭제)가 진행 중입니다. 끝내면 일부만 지워질 수 있고, 지운 항목은 되돌릴 수 없습니다.",
                    "Emptying the trash (deleting for good) is running. Quitting may leave it part-way; what it deleted cannot be brought back.",
                )
                .into(),
            );
        } else if self
            .task
            .as_ref()
            .is_some_and(|t| t.kind.changes_something())
        {
            lines.push(
                crate::i18n::t(
                    "백그라운드 작업이 진행 중입니다. 끝내면 끝까지 실행되지 않을 수 있습니다.",
                    "A background task is running. Quitting may stop it before it is done.",
                )
                .into(),
            );
        }
        if self.job.as_ref().is_some_and(|j| j.kind == JobKind::Delete) {
            lines.push(
                crate::i18n::t(
                    "영구 삭제가 진행 중입니다. 끝내면 취소하고 최대 5초 기다립니다. 이미 지운 항목은 되돌릴 수 없습니다.",
                    "A permanent delete is running. Quitting cancels it and waits up to 5 seconds; what it has already deleted cannot be brought back.",
                )
                .into(),
            );
        } else if self.job.is_some() {
            lines.push(
                crate::i18n::t(
                    "파일 작업이 진행 중입니다. 끝내면 작업을 취소하고 정리를 최대 5초 기다립니다. 이미 처리한 파일은 되돌아가지 않으며, 서버 안에서 옮기는 작업은 서버에서 계속될 수 있습니다.",
                    "A file job is running. Quitting cancels it and waits up to 5 seconds for it to clean up; what it has already done is not undone, and a move inside one server may go on there.",
                )
                .into(),
            );
        }
        if self.pack.is_some() {
            lines.push(
                crate::i18n::t(
                    "압축 파일을 만드는 중입니다. 끝내면 취소하고 최대 5초 기다립니다.",
                    "An archive is being made. Quitting cancels it and waits up to 5 seconds.",
                )
                .into(),
            );
        }
        if self.perm.is_some() {
            lines.push(
                crate::i18n::t(
                    "권한·소유자를 바꾸거나 링크를 만드는 중입니다. 끝내면 멈추도록 요청하고 최대 5초 기다립니다. 이미 바꾼 항목은 되돌아가지 않으며, 서버에서 하는 작업은 서버에서 계속될 수 있습니다.",
                    "Permissions or owners are being changed, or a link is being made. Quitting asks it to stop and waits up to 5 seconds; what it has already changed is not undone, and work on a server may go on there.",
                )
                .into(),
            );
        }
        if self.new_copy.is_some() {
            lines.push(
                crate::i18n::t(
                    "새 버전을 받는 중입니다. 끝내면 취소하고 최대 5초 기다립니다.",
                    "A new version is being fetched. Quitting cancels it and waits up to 5 seconds.",
                )
                .into(),
            );
        }
        if self.has_uploads() {
            lines.push(
                crate::i18n::t(
                    "수정한 원격 파일을 올리는 중입니다. 끝내면 최대 10초 기다리고, 못 올린 파일은 수정한 복사본을 남깁니다.",
                    "Edited remote files are uploading. Quitting waits up to 10 seconds and keeps the edited copy of any that did not arrive.",
                )
                .into(),
            );
        }
        if self.has_wiki_writes() {
            lines.push(
                crate::i18n::t(
                    "위키 문서를 저장하거나 삭제하는 중입니다. 끝내면 최대 10초 기다리고, 저장하지 못한 문서는 초안을 남깁니다.",
                    "Wiki pages are being saved or deleted. Quitting waits up to 10 seconds and keeps the draft of any page that was not saved.",
                )
                .into(),
            );
        }
        lines
    }

    /// A close that no question can follow (the window cannot be drawn): say
    /// on `err` what the question would have said, then stop like a quit. The
    /// shell follows as chosen. Waiting jobs must not start unseen while the
    /// exit waits for the running one.
    pub fn quit_unasked(&mut self, err: &mut dyn std::io::Write) {
        if !self.running {
            return;
        }
        let cut = self.cut_short_lines();
        if !cut.is_empty() {
            let why = crate::tr!(
                "창을 그릴 수 없어 묻지 않고 끝냄",
                "quitting without asking: the window cannot be drawn"
            );
            for line in std::iter::once(why).chain(cut) {
                let _ = writeln!(err, "hdir: {line}");
            }
        }
        self.quit(self.plain_leave());
    }

    /// Stop everything now (the app is going down on an error).
    pub fn abort_jobs(&mut self) {
        self.quit(Leaving::NoCd);
    }

    /// What may be left behind when the wait after quitting ran out.
    pub fn unfinished_note(&self) -> String {
        let mut parts = Vec::new();
        if self.job.as_ref().is_some_and(|j| !j.handle.is_finished()) {
            parts.push(
                crate::i18n::t(
                    "복사 중이던 임시 파일(.hdir-…)과, 덮어쓰던 원본이 백업 이름(.hdir-…)으로 남았을 수 있음",
                    "a partly copied temp file (.hdir-…) may be left, and an overwritten original may remain under a backup name (.hdir-…)",
                )
                .to_string(),
            );
        }
        if self.task_job.is_some() && self.task.is_some() {
            parts.push(
                crate::i18n::t(
                    "삭제가 일부만 끝났을 수 있음",
                    "a delete may be only partly done",
                )
                .to_string(),
            );
        }
        parts.join(" · ")
    }

    /// After quitting: give a stopped job a moment to remove its partial
    /// file. `false` when it was still going on at the end.
    pub fn finish_jobs(&mut self, timeout: Duration) -> bool {
        self.finish_jobs_by(Instant::now() + timeout)
    }

    fn finish_jobs_by(&mut self, end: Instant) -> bool {
        #[cfg(test)]
        {
            self.finish_by = Some(end);
        }
        let start = Instant::now();
        // the others may have used it all up; a moment is enough to cut the
        // Finder off and to take in what it did
        let end = match self.finder.is_some() || self.journal_run.is_some() {
            true => end.max(start + PERM_STOP_MIN),
            false => end,
        };
        let half = start + end.saturating_duration_since(start) / 2;
        loop {
            if Instant::now() >= half {
                self.cut_finder();
                self.stop_remote_delete();
            }
            // a running delete here cannot be stopped (but for the Finder, on a
            // Mac): it is waited for, within the same limit, and its end is
            // taken in
            let waited = self.task_job.is_some() || self.journal_run.is_some();
            if waited || self.remote_deleting() {
                self.tick_task();
            }
            let job_over = self.job.as_ref().is_none_or(|j| j.handle.is_finished());
            let delete_over = (self.task_job.is_none() || self.task.is_none())
                && self.journal_run.is_none()
                && !self.remote_deleting();
            if job_over && delete_over {
                return true;
            }
            if std::time::Instant::now() >= end {
                let why = journal_glue::hdir_ended();
                if self.remote_deleting() {
                    self.journal_delete_unheard(why);
                }
                if let Some(id) = self.task_job.filter(|_| self.task.is_some()) {
                    self.journal_trash_unheard(id, why);
                }
                return false;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Stop the delete on a server that is under way, when there is one.
    pub(super) fn stop_remote_delete(&self) -> bool {
        let Some(BgKind::RemoteDelete { stop: s, .. }) = self.task.as_ref().map(|t| &t.kind) else {
            return false;
        };
        s.store(true, std::sync::atomic::Ordering::SeqCst);
        true
    }

    /// A delete on a server is under way (it is not a job of the queue).
    fn remote_deleting(&self) -> bool {
        self.task
            .as_ref()
            .is_some_and(|t| matches!(t.kind, BgKind::RemoteDelete { .. }))
    }

    /// The window's close button (GUI). Asks like the quit keys; the window
    /// closes once `running` is false. Closing again while the question shows
    /// answers it. Another dialog or text input is never replaced (its state
    /// would be lost): the first request only says so. A second one in a row
    /// quits, or, while jobs run or wait, puts the quit question in its place
    /// (answering "no" brings it back), so the window can always be closed and
    /// no job is cut off unasked.
    pub fn request_quit(&mut self) {
        if self.box_is_open() {
            return self.box_close_asked();
        }
        self.splash = None;
        self.close_hangul_notice();
        match &self.dialog {
            Some((Dialog::Confirm { .. }, PendingAction::Quit { cd, .. })) => {
                // closing the window is no restart
                let cd = match *cd {
                    Leaving::Restart => self.plain_leave(),
                    cd => cd,
                };
                let ctx = self.close_context();
                self.dialog = None;
                self.quit_unless_refused(cd, ctx);
                return;
            }
            // "end by force?" takes its button, not another close
            Some((_, PendingAction::Quit { .. })) => return,
            // nor may "cancel all and restart?" be left to restart
            Some((
                _,
                PendingAction::CancelAllQuit {
                    cd: Leaving::Restart,
                    ctx,
                },
            )) => {
                let ctx = *ctx;
                self.dialog = None;
                self.ask_cancel_all(self.plain_leave(), ctx);
            }
            _ => {}
        }
        if self.quit_refused() {
            self.close_again_quits = None;
            // what is being typed or asked is set aside while the window
            // shows; a job's question stays on top of it
            let stays = matches!(
                self.dialog,
                Some((
                    _,
                    PendingAction::Conflict
                        | PendingAction::ExtractLarge
                        | PendingAction::CancelAllQuit { .. }
                ))
            );
            let typing =
                self.dialog.is_some() || self.cmdline.is_some() || self.filter_input.is_some();
            if !stays && typing && self.under_quit.is_none() {
                self.cover_input();
            }
            self.refuse_quit(self.plain_leave(), self.close_context());
            return;
        }
        let jobs = self.quit_cuts_short();
        if !self.settings.confirm_quit && !jobs {
            self.quit(self.plain_leave());
            return;
        }
        let block = self.close_block(jobs);
        // what blocked the last close may be gone, or have made way for
        // something else, without a key: that close does not count here
        let again = self.close_again_quits.take() == Some(block);
        let blocked = block.dialog.is_some() || block.cmdline || block.filter;
        if !blocked {
            self.quit_or_ask(self.plain_leave(), self.close_context());
        } else if again {
            if jobs {
                self.cover_input();
                self.quit_or_ask(self.plain_leave(), self.close_context());
            } else {
                self.quit(self.plain_leave());
            }
        } else {
            self.close_again_quits = Some(block);
            self.status = Some(
                if jobs {
                    crate::i18n::t(
                        "열린 창을 먼저 닫으세요. 닫기를 한 번 더 누르면 종료할지 묻습니다",
                        "Close the open window first. Close again to be asked about quitting",
                    )
                } else {
                    crate::i18n::t(
                        "열린 창을 먼저 닫으세요. 닫기를 한 번 더 누르면 바로 종료합니다",
                        "Close the open window first. Close again to quit right away",
                    )
                }
                .into(),
            );
        }
    }

    /// What a close request finds in its way now.
    fn close_block(&self, jobs: bool) -> CloseBlock {
        let action = self.dialog.as_ref().map(|(_, a)| a);
        CloseBlock {
            jobs,
            dialog: action.map(std::mem::discriminant),
            asking: match action {
                Some(PendingAction::Conflict | PendingAction::ExtractLarge) => self.ask_job,
                _ => None,
            },
            cmdline: self.cmdline.is_some(),
            filter: self.filter_input.is_some(),
        }
    }

    /// Set aside what is open, for the quit question to take its place. A
    /// job's question goes back to waiting instead.
    pub(super) fn cover_input(&mut self) {
        if matches!(
            self.dialog,
            Some((_, PendingAction::Conflict | PendingAction::ExtractLarge))
        ) {
            self.question_back_to_waiting();
        }
        self.under_quit = Some(UnderQuit {
            dialog: self.dialog.take(),
            cmdline: self.cmdline.take(),
            filter: self.filter_input.take(),
        });
    }

    /// The quit question was answered "no": what it covered is back.
    pub(super) fn uncover_input(&mut self, answered: KeyCode) {
        if self.dialog.is_some() || !self.running {
            return;
        }
        // nor under the window of a refused quit, or what it led to
        if self.quit_block.is_open() || self.jobwin.is_open() || self.job_list.is_some() {
            return;
        }
        if let Some(u) = self.under_quit.take() {
            self.dialog = u.dialog;
            let now = self.mono_ms();
            if let Some((dialog, act)) = &mut self.dialog {
                dialog.shown_again(now);
                // (it comes by itself once more)
                if let PendingAction::RecipeConfirm(Some(guard))
                | PendingAction::RecipeSudo(guard) = act
                {
                    *guard = update_glue::Unasked::new(now);
                }
            }
            self.cmdline = u.cmdline;
            self.filter_input = u.filter;
            self.held_no = Some(answered);
        }
    }

    /// Directory the shell should `cd` to on exit, or `None` (quit without cd).
    pub fn exit_cwd(&self) -> Option<&Path> {
        if !self.cd_on_exit {
            return None;
        }
        if self.active_panel().location.is_remote() {
            // The shell cannot cd to a remote path: use the last local dir.
            return self.local_cwds[self.active]
                .as_deref()
                .and_then(crate::platform::plain_ancestor);
        }
        if let Location::Archive(a) = &self.active_panel().location {
            // the shell cannot cd into an archive: the folder that holds it
            return a.path.parent().and_then(crate::platform::plain_ancestor);
        }
        // a shell reads a plain path: not `foo.` for `foo`, the folder above
        crate::platform::plain_ancestor(self.active_panel().cwd.as_path())
    }
}
