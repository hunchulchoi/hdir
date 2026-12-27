//! What comes after a job: notices, summaries, conflicts.

use super::*;

/// The bit of `windows_in_the_way` for the Git window's trust screen: its
/// Enter is an answer, so no question and no job window opens over it, and what
/// comes by itself (a login, a late editor) waits: the Enter is not for it.
const TRUST_BIT: u32 = 1 << 29;

/// The lines of the dialog shown when a failed batch could not be put back
/// completely: what is left under which name, and what to do.
fn stranded_lines(cause: &str, stranded: &[(String, String)]) -> Vec<String> {
    const SHOWN: usize = 10;
    let clean = crate::search_view::clean;
    let mut lines = vec![
        clean(cause),
        String::new(),
        crate::i18n::t(
            "되돌리지 못한 파일 (지금 이름 → 원래 이름):",
            "Files left behind (name now → original name):",
        )
        .into(),
    ];
    for (now, was) in stranded.iter().take(SHOWN) {
        lines.push(clean(&format!("  {now} → {was}")));
    }
    if stranded.len() > SHOWN {
        lines.push(crate::tr!(
            "  … 외 {}개",
            "  … and {} more",
            stranded.len() - SHOWN
        ));
    }
    lines.push(String::new());
    lines.push(
        crate::i18n::t(
            "이름을 직접 원래대로 바꿔 주세요.",
            "Rename them back by hand.",
        )
        .into(),
    );
    lines
}

/// "Already exists" question; `job` names the job it comes from (empty: no
/// line), since it may appear while the user does something else.
pub(super) fn conflict_dialog(dest: &std::path::Path, job: &str) -> Dialog {
    let name = dest
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut message = vec![crate::tr!("이미 존재: {name}", "Already exists: {name}")];
    if !job.is_empty() {
        message.push(job.to_string());
    }
    message.push(esc_answers_later());
    // Default to Skip so a stray Enter never destroys data. The harmless
    // answers come first and the choice stops at the ends, so one or two
    // steps either way from the default never land on an overwrite.
    Dialog::choice_with_default(
        crate::i18n::t("덮어쓰기 확인", "Confirm overwrite"),
        message,
        // (the Korean ones name their letter: it is not their first character)
        [
            crate::i18n::t("건너뛰기(s)", "Skip"),
            crate::i18n::t("모두 건너뛰기", "Skip all"),
            crate::i18n::t("취소(c)", "Cancel"),
            crate::i18n::t("덮어쓰기(o)", "Overwrite"),
            crate::i18n::t("모두 덮어쓰기", "Overwrite all"),
        ]
        .map(String::from)
        .to_vec(),
        0,
    )
    .no_wrap()
}

impl App {
    /// A batch rename stopped: say why, and what could not be put back.
    pub(super) fn batch_rename_failed(&mut self, e: crate::rename::BatchError) {
        for p in &mut self.panels {
            p.list_moved(&e.moved);
        }
        self.follow_favorites(e.moved.clone());
        self.reload_both();
        let said = crate::search_view::clean(&e.message);
        let mut msg = crate::tr!("오류: {said}", "Error: {said}");
        if e.rolled_back {
            msg.push_str(crate::i18n::t(
                " · 모두 원래대로 되돌림",
                " · everything put back",
            ));
        }
        if e.stranded.is_empty() {
            self.tell_failure(Failure::new(
                crate::i18n::t("이름 변경 실패", "Rename failed"),
                msg.clone(),
                Vec::new(),
            ));
        }
        self.status = Some(msg);
        self.notice_stranded(&e.cause, &e.stranded);
    }

    /// Names left behind by a failed rename batch (or its undo) get a dialog
    /// that cannot be missed; one that is already open is not replaced, so
    /// they go to the status line instead.
    pub(super) fn notice_stranded(&mut self, cause: &str, stranded: &[(String, String)]) {
        if stranded.is_empty() {
            return;
        }
        if !self.calm() || !self.running {
            // something else has the keyboard (or a window is open), or the
            // app is stopping (`leftover_notices` is printed at exit): the
            // names go to the status line now and the notice waits its turn
            let left: Vec<String> = stranded.iter().map(|(n, o)| format!("{n} → {o}")).collect();
            let more = self.status.take().unwrap_or_default();
            let left = crate::search_view::clean(&left.join(", "));
            self.status = Some(format!("{more} · {left}"));
            self.stranded_waiting
                .push((cause.to_string(), stranded.to_vec()));
            return;
        }
        self.open_stranded(cause, stranded);
    }

    fn open_stranded(&mut self, cause: &str, stranded: &[(String, String)]) {
        self.dialog = Some((
            Dialog::danger(
                crate::i18n::t("이름 변경 실패", "Rename failed"),
                stranded_lines(cause, stranded),
            )
            .reflow(),
            PendingAction::Notice,
        ));
    }

    /// The rename-failure notices that never got their turn, to print at
    /// exit (names made safe for a terminal).
    pub fn leftover_notices(&self) -> Vec<String> {
        self.stranded_waiting
            .iter()
            .map(|(cause, left)| {
                let names: Vec<String> = left.iter().map(|(n, o)| format!("{n} → {o}")).collect();
                crate::search_view::clean(&format!("{cause}: {}", names.join(", ")))
            })
            .collect()
    }

    /// Show a rename-failure notice that had to wait.
    pub(super) fn open_waiting_stranded(&mut self) {
        if self.stranded_waiting.is_empty() || !self.calm() || !self.running {
            return;
        }
        let (cause, stranded) = self.stranded_waiting.remove(0);
        self.open_stranded(&cause, &stranded);
    }

    /// Drop the selection of `paths` in panel `idx`, unless it moved elsewhere.
    pub(super) fn clear_selection(&mut self, idx: usize, cwd: &std::path::Path, paths: &[PathBuf]) {
        let panel = &mut self.panels[idx];
        if !crate::platform::same_dir(&panel.cwd, cwd) {
            return;
        }
        for p in paths {
            if let Some(key) = panel.key_of(p) {
                panel.selected.remove(&key);
            }
        }
    }

    pub(super) fn tick_job(&mut self) -> bool {
        if !self.running {
            return false; // `quit_job` reads how it ended and prints it
        }
        let Some(job) = self.job.as_mut() else {
            return false;
        };
        let events = job.handle.try_events();
        if events.is_empty() {
            return false;
        }
        if events.iter().any(|e| matches!(e, JobEvent::Started { .. })) {
            let id = job.id;
            self.job_began(id);
        }
        let Some(job) = self.job.as_mut() else {
            return false;
        };
        let mut finished = None;
        for ev in &events {
            job.view.apply(ev);
            match ev {
                // asked once the user is not busy with something else
                JobEvent::Conflict { dest } => {
                    self.ask_put_aside = false;
                    self.pending_conflict = Some(dest.clone());
                    self.queue.set_asking(job.id, true);
                }
                JobEvent::Large { bytes } => {
                    self.ask_put_aside = false;
                    self.pending_large = Some(*bytes);
                    self.queue.set_asking(job.id, true);
                }
                JobEvent::Finished { report } => finished = Some(report.clone()),
                _ => {}
            }
        }
        let (id, cancelling) = (job.id, job.cancelling);
        let v = &job.view;
        let progress = tasks::Progress {
            done: v.files_done,
            total: v.files_total,
            percent: v.percent(),
        };
        let line = v.status_line();
        self.queue.set_progress(id, progress);
        match finished {
            Some(report) => self.finish_job(report),
            None => {
                self.open_pending_conflict();
                if !cancelling {
                    self.status = Some(self.with_queue_note(line));
                }
            }
        }
        true
    }

    /// The running job's status line plus how many wait and how many ended
    /// badly.
    pub(super) fn with_queue_note(&self, line: String) -> String {
        use unicode_width::UnicodeWidthStr;
        let mut note = String::new();
        let waiting = self.queue.waiting();
        if waiting > 0 {
            note.push_str(&crate::tr!(" · 대기 {waiting}", " · {waiting} waiting"));
        }
        let problems = self.queue.problems();
        if problems > 0 {
            note.push_str(&crate::tr!(" · 문제 {problems}", " · {problems} failed"));
        }
        // the counts are what the user must see: a long name gives way
        let room = usize::from(self.term_width)
            .saturating_sub(1)
            .saturating_sub(note.width());
        if room > 0 && self.term_width > 0 && line.width() > room {
            let cut = ui::fit_width(&line, room);
            return format!("{}{note}", cut.trim_end());
        }
        format!("{line}{note}")
    }

    pub(super) fn finish_job(&mut self, report: OpReport) {
        let Some(job) = self.job.take() else {
            return;
        };
        // what a delete or a move changed shows in the sizes
        self.du_changed();
        self.pending_conflict = None;
        self.pending_large = None;
        self.ask_job = None;
        self.ask_open = None;
        self.ask_put_aside = false;
        // Partial moves are undoable whatever the outcome.
        if job.kind == JobKind::Move
            && (!report.moved.is_empty() || !report.removed_dirs.is_empty())
        {
            self.undo.push(UndoOp::Move {
                pairs: report.moved.clone(),
                removed_dirs: report.removed_dirs.clone(),
                marks: report.marks.clone(),
            });
        }
        // Nothing brings a permanent delete back. Undo says so on its next
        // press, instead of undoing an older operation the user did not mean.
        // A folder that failed part way counts too: some of it is gone.
        // A worker that died is the same: what it had done is not known.
        let died = matches!(report.outcome, OpOutcome::Failed(_));
        if job.kind == JobKind::Delete && (report.copied > 0 || report.partial > 0 || died) {
            self.undo.push(UndoOp::PermanentDelete {
                count: report.copied,
                partial: if died {
                    report.partial.max(1)
                } else {
                    report.partial
                },
            });
        }
        // (the selection of the sources left it when the job was confirmed)
        let mut status = if job.kind == JobKind::Delete {
            delete_summary(&report)
        } else {
            job_summary(job.kind, &report)
        };
        // A conflict dialog may still be open for a job that just ended.
        if matches!(
            self.dialog,
            Some((_, PendingAction::Conflict | PendingAction::ExtractLarge))
        ) {
            self.dialog = None;
        }
        let (paths, exact, itemized, host) = self
            .queue
            .get(job.id)
            .map(|j| {
                let m = &j.meta;
                (m.paths.clone(), m.exact, m.itemized, m.host.clone())
            })
            .unwrap_or_default();
        if matches!(job.kind, JobKind::Delete | JobKind::Move) {
            self.follow_removed(host.as_deref(), &paths);
        }
        // only what did arrive, and only on this computer
        if job.kind == JobKind::Move && host.is_none() {
            self.follow_favorites(report.moved.clone());
        }
        let end = ending(exact, itemized, &paths, &report);
        let held = self.queue.finish_holding(
            job.id,
            end.state,
            Some(status.clone()),
            &end.hold,
            end.undone,
        );
        if end.state != tasks::State::Done {
            self.give_back_selection(job.id, &report.done_sources);
        }
        for h in &held {
            self.give_back_selection(*h, &[]);
        }
        if !held.is_empty() {
            status.push_str(&held_note(held.len()));
        }
        self.reload_both();
        let label = self.queue.get(job.id).map_or("", |j| j.meta.kind.label());
        if let Some(failure) = fail_glue::job_failure(job.kind, label, &report, &status) {
            let failure = self.about_job(job.id, failure.on(host));
            self.tell_failure(failure);
        }
        self.status = Some(status);
        self.pump_queue();
    }

    /// The text that names a job in a question: `#3 Copy a.txt → /dst`.
    fn job_line(&self, id: JobId) -> String {
        let Some(j) = self.queue.get(id) else {
            return String::new();
        };
        crate::tr!(
            "작업 #{id}: {} {} → {}",
            "Job #{id}: {} {} → {}",
            j.meta.kind.label(),
            ui::tail_width(&j.meta.from, 24),
            ui::tail_width(&j.meta.to, 30)
        )
    }

    /// Nothing else has the keyboard: no dialog, prompt, command line, page
    /// or menu a question could take keys from, nor one about to come back.
    pub(super) fn calm(&self) -> bool {
        self.windows_in_the_way() == 0
    }

    /// The windows that have the screen or the keyboard, a bit for each. The
    /// lowest bit is the full screen log follow (see [`view_name`]). The
    /// tool windows are not among them: a question opens over those.
    pub(super) fn windows_in_the_way(&self) -> u32 {
        [
            self.follow_full(),
            self.viewer.is_some(),
            self.dialog.is_some(),
            self.under_quit.is_some(),
            self.cmdline.is_some(),
            self.filter_input.is_some(),
            self.tree.is_some(),
            self.screen.is_some(),
            self.follow.as_ref().is_some_and(|f| f.core.input.is_some()),
            self.pane_typing(),
            self.search.is_some(),
            self.jump.is_some(),
            self.palette.is_some(),
            self.dir_jump.is_some(),
            // the diff over the Git window is a view inside it
            self.compare.is_some() && self.git.is_none(),
            self.dircmp.is_some(),
            self.cleanup.is_some(),
            self.rename.is_some(),
            self.menu.is_some(),
            self.job_list.is_some(),
            self.alias_view.is_some(),
            self.props.open.is_some(),
            self.server_ui.form.is_some(),
            self.cron_form.is_some() || self.git_write.form.is_some(),
        ]
        .iter()
        .rev()
        .fold(0, |bits, &open| (bits << 1) | u32::from(open))
            | if self.git.as_ref().is_some_and(GitPane::asks) {
                TRUST_BIT
            } else {
                0
            }
            | if self.shell_takes_keys() {
                SHELL_BIT
            } else {
                0
            }
            | if self.jobwin.is_open() || self.quit_block.is_open() {
                jobwin_glue::WINDOW_BIT
            } else {
                0
            }
    }

    fn faillog_typing(&self) -> bool {
        self.faillog_takes_keys() && self.faillog.as_ref().is_some_and(|p| p.typing())
    }

    /// A filter is being typed in a tool window.
    pub(super) fn pane_typing(&self) -> bool {
        self.git_typing()
            || self.faillog_typing()
            || (self.docker_takes_keys() && self.docker.as_ref().is_some_and(|p| p.typing()))
            || (self.services_takes_keys() && self.services.as_ref().is_some_and(|p| p.typing()))
            || (self.packages_takes_keys() && self.packages.as_ref().is_some_and(|p| p.typing()))
            || (self.monitor_takes_keys() && self.monitor.as_ref().is_some_and(|p| p.typing_now()))
            || self.tool_log().is_some_and(FollowPane::typing)
    }

    /// Ask a job's question once nothing else has the keyboard. Until then
    /// the worker waits (it can still be cancelled) and the UI goes on.
    pub(super) fn open_pending_conflict(&mut self) {
        // the job window does not hold a question back, nor does what a
        // refused quit set aside
        let under = if self.quit_block.is_open() {
            self.under_quit.take()
        } else {
            None
        };
        let blocked = self.windows_in_the_way() & !jobwin_glue::WINDOW_BIT != 0;
        if under.is_some() {
            self.under_quit = under;
        }
        if blocked || !self.running {
            return;
        }
        let Some(id) = self.job.as_ref().map(|j| j.id) else {
            return;
        };
        // it opens when the user asks for it, at once for the job just
        // confirmed, and for any other job once the user pauses
        let wanted = self.ask_wanted == Some(id);
        let paused = !wanted && self.ask_fresh != Some(id);
        // with its window up the user is looking at this job: no wait
        let watched = (self.jobwin.shows(id) || self.quit_block.is_open()) && !self.ask_put_aside;
        if paused && !watched && !self.paused_for_a_question() {
            return;
        }
        // keys already on their way must not answer a question nobody asked
        // for just now; one asked for has no guard, but typing signs start one
        self.ask_ignore_until =
            (!wanted && !self.ask_guard.is_zero()).then(|| (self.mono)() + self.ask_guard);
        if wanted {
            self.ask_unasked = None;
        } else if paused {
            self.ask_unasked = Some(id);
        }
        self.ask_by_user = wanted;
        if wanted || paused {
            // the job's next questions follow at once, as long as no other
            // key is pressed
            self.ask_fresh = Some(id);
        }
        self.ask_wanted = None;
        if let Some(dest) = self.pending_conflict.take() {
            let line = self.job_line(id);
            self.ask_job = Some(id);
            self.dialog = Some((conflict_dialog(&dest, &line), PendingAction::Conflict));
            self.ask_open = Some(Asked::Conflict(dest));
        } else if let Some(bytes) = self.pending_large.take() {
            let line = self.job_line(id);
            self.ask_job = Some(id);
            self.dialog = Some(Self::large_dialog(bytes, &line));
            self.ask_open = Some(Asked::Large(bytes));
        }
    }

    /// May a question nobody asked for open now: one waits, nothing at all
    /// is on top of the panels, and no key has come for [`App::ask_idle`].
    fn paused_for_a_question(&self) -> bool {
        let Some(wait) = self.ask_idle else {
            return false;
        };
        (self.pending_conflict.is_some() || self.pending_large.is_some())
            && !self.ask_put_aside
            // drawn over the panels or taking keys first, though `calm`
            && self.leader.is_none()
            && self.tool_lead.is_none()
            && self.hangul_notice.is_none()
            && self.splash.is_none()
            && self.fail_box.is_empty()
            // a log follow with the focus keeps its keys
            && !self.follow_takes_keys()
            && self
                .last_input
                .is_none_or(|at| (self.mono)().saturating_duration_since(at) >= wait)
    }

    /// The user is back (the window has the focus again, a program gave the
    /// terminal back): the wait before a question starts over.
    pub fn note_return(&mut self) {
        #[cfg(test)]
        {
            self.returns += 1;
        }
        self.last_input = Some((self.mono)());
        // another hdir may have changed them meanwhile
        self.check_favorites();
    }

    /// A program (editor, shell, ssh login) has given the terminal back.
    pub fn terminal_returned(&mut self) {
        // a modifier let go while the program had the terminal was never
        // reported
        self.release_modifiers();
        self.note_return();
    }

    /// The running job gets the answer to the question on screen, and only
    /// when the question is its own.
    pub(super) fn answer_job(&mut self, answer: ConflictAnswer) {
        let Some(job) = self.job.as_ref() else {
            return;
        };
        if self.ask_job != Some(job.id) {
            return;
        }
        job.handle.answer(answer);
        let id = job.id;
        self.ask_open = None;
        self.ask_answered = Some((id, (self.mono)()));
        self.queue.set_asking(id, false);
    }
}
