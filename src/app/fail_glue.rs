//! The failure box in the app: what opens it, its keys, when it is drawn.

use super::*;
use crate::fail_box::Failure;
use std::sync::mpsc::TryRecvError;

/// The bits of [`App::windows_in_the_way`] for screens that only show a list:
/// the follow view, tree, search results, both compares, cleanup, the job
/// list and the aliases.
const LISTS: u32 = 1 | 1 << 6 | 1 << 10 | 1 << 14 | 1 << 15 | 1 << 16 | 1 << 19 | 1 << 20;

/// Lines of one box printed at exit.
pub(super) const EXIT_ITEMS: usize = 20;

impl App {
    /// Every failure that gets a box comes through here. The status line is
    /// the caller's, as before.
    pub(super) fn tell_failure(&mut self, failure: Failure) {
        let record = failure.clone();
        self.tell_failure_as(failure, &record);
    }

    /// The same, with `record` for the disk and for what is printed at exit:
    /// the box shows what is not to be kept.
    pub(super) fn tell_failure_as(&mut self, mut failure: Failure, record: &Failure) {
        self.record_failure(record);
        if failure.details != record.details {
            failure.printed = Some(record.details.clone());
        }
        let now = (self.mono)();
        self.fail_box.push(failure, now);
    }

    /// The line of [`crate::failure_log`]; not while the settings that may
    /// turn it off are unread.
    pub(super) fn record_failure(&mut self, failure: &Failure) {
        if self.settings.failure_log
            && !self.start.settings
            && let Some(dir) = &self.config_dir
        {
            self.failure_log.record(dir, failure);
            self.load_faillog(crate::fail_view::Change::None);
        }
    }

    /// The name of job `id` and the server it read from.
    fn job_named(&self, id: JobId) -> (&str, Option<String>) {
        self.queue.get(id).map_or_else(
            || (crate::i18n::t("파일 작업", "File job"), None),
            |j| (j.meta.kind.label(), j.meta.host.clone()),
        )
    }

    /// [`about`] what job `id` was to do.
    pub(super) fn about_job(&self, id: JobId, failure: Failure) -> Failure {
        match self.queue.get(id) {
            Some(j) => about(failure, &j.meta.paths, &j.meta.to),
            None => failure,
        }
    }

    /// The record of a job whose end only the terminal is told as hdir
    /// quits; `clean` as [`App::quit_job`] takes it.
    pub(super) fn record_quit_job(
        &mut self,
        (id, kind): (JobId, JobKind),
        report: &OpReport,
        clean: bool,
    ) {
        if clean && report.warnings.is_empty() {
            return;
        }
        let status = match kind {
            JobKind::Delete => delete_summary(report),
            _ => job_summary(kind, report),
        };
        let (label, host) = self.job_named(id);
        if let Some(failure) = job_failure(kind, label, report, &status) {
            let failure = self.about_job(id, failure.on(host));
            self.record_failure(&failure);
        }
    }

    /// The same for a job that did not stop in time.
    pub(super) fn record_quit_running(&mut self, id: JobId, why: &str) {
        let (label, host) = self.job_named(id);
        let title = crate::tr!("{label} 실패", "{label} failed");
        let failure = self.about_job(id, Failure::new(title, why, Vec::new()).on(host));
        self.record_failure(&failure);
    }

    /// What else the end of hdir says went wrong.
    pub(super) fn record_ending(&mut self, problems: Vec<String>) {
        if problems.is_empty() {
            return;
        }
        let n = problems.len();
        self.record_failure(&Failure::new(
            crate::i18n::t("종료하며 실패", "Failed while quitting"),
            crate::tr!("{n}건", "{n} reported"),
            problems,
        ));
    }

    /// Wait (at most `max`) for the failures to be written.
    pub fn flush_failure_log(&self, max: Duration) -> bool {
        self.failure_log.flush(max)
    }

    /// [`Self::tell_not_started`] for what is no command line: a file, a
    /// container or a server.
    pub(super) fn tell_item_not_started(&mut self, what: &str, why: &str) {
        let mut failure = not_started(what, why);
        failure.command = None;
        failure.items = vec![what.to_string()];
        self.tell_failure(failure);
    }

    /// The box is on screen: there is one and nothing else is in front. A
    /// dialog, a form, a menu or a full screen view is not covered.
    pub(super) fn fail_box_visible(&self) -> bool {
        !self.fail_box.is_empty() && self.running && self.nothing_in_front()
    }

    /// No question, form, menu or file view has the screen or the keys.
    pub(super) fn nothing_in_front(&self) -> bool {
        // over a screen that only lists, where the action may have been
        // asked for; typing, a question or a file view comes first
        self.windows_in_the_way() & !LISTS == 0
            && !self.tree.as_ref().is_some_and(|t| t.search_active())
            && !self.alias_view.as_ref().is_some_and(|v| v.form.is_some())
            // a login in flight may still ask for a password: the box does
            // not come between
            && !self.is_connecting()
            && self.leader.is_none()
            && self.hangul_notice.is_none()
            && self.splash.is_none()
    }

    /// Is `key` the box's, so that nothing else hears of it?
    pub(super) fn fail_box_takes(&self, key: &KeyEvent) -> bool {
        if !self.fail_box_visible()
            || key.kind == KeyEventKind::Release
            || matches!(key.code, KeyCode::Modifier(_))
        {
            return false;
        }
        // quitting is not blocked (`q` only closes the box)
        let context = self.dispatch_context().unwrap_or(Context::Panel);
        self.fail_box.owns(key)
            || !matches!(
                self.settings.keymap.lookup(context, key),
                Some(Action::Quit | Action::QuitNoCd | Action::Restart)
            )
    }

    /// The box's say on a key; `true` = nothing else gets it.
    pub(super) fn fail_box_key(&mut self, key: &KeyEvent) -> bool {
        if !self.fail_box_takes(key) {
            return false;
        }
        let settle = Duration::from_millis(crate::dialog::SETTLE_MS);
        let now = (self.mono)();
        let closed = self.fail_box.key(key, now, settle);
        if let Some(target) = self.fail_box.wants_check() {
            // (one that still runs is dropped, and with that given up)
            let check = crate::netcheck::spawn(
                Arc::clone(&self.cmd),
                target,
                Arc::clone(&self.net),
                crate::netcheck::Limits::default(),
            );
            self.netcheck = Some(check.after_login(self.fail_box.checks_logged_in()));
        }
        if closed {
            // its repeats are not for what is behind
            self.held_no = Some(key.code);
            self.tick_netcheck();
        }
        true
    }

    /// The lines of the running check go to its box; a box that is gone takes
    /// its check with it. The box says whether to draw again.
    pub(super) fn tick_netcheck(&mut self) {
        if !self.fail_box.has_check() {
            self.netcheck = None;
        }
        while let Some(check) = &self.netcheck {
            match check.try_next() {
                Ok(step) => self.fail_box.check_line(step.text()),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.fail_box.check_done();
                    self.netcheck = None;
                }
            }
        }
    }

    /// The boxes still waiting when hdir quits, on the restored terminal.
    pub(super) fn say_waiting_failures(&mut self, err: &mut dyn std::io::Write) {
        let (boxes, dropped) = self.fail_box.take();
        let safe = crate::compare_view::sanitize;
        for f in boxes.iter().filter(|f| !f.said_at_exit) {
            let _ = writeln!(err, "hdir: {}: {}", safe(&f.title), safe(&f.summary));
            let details = f.printed.as_ref().unwrap_or(&f.details);
            say_rows(err, details.iter().flat_map(|d| d.lines()));
            if let Some(note) = &f.note {
                let _ = writeln!(err, "  {}", safe(note));
            }
        }
        if dropped > 0 {
            let _ = writeln!(
                err,
                "hdir: {}",
                crate::tr!(
                    "그 밖에 실패한 작업 {}건은 생략",
                    "{} more failed operations not shown",
                    dropped
                )
            );
        }
    }

    pub(super) fn draw_fail_box(&mut self, frame: &mut Frame) {
        if self.fail_box_visible() {
            let now = (self.mono)();
            let kept = self.settings.failure_log && self.config_dir.is_some();
            self.fail_box.record_keys = kept.then(|| self.faillog_keys()).flatten();
            self.fail_box.render(frame, &self.theme, now);
        } else {
            self.fail_box.hide();
        }
    }

    /// The box for an operation on one item (`what`) that failed with `why`.
    pub(super) fn tell_item_failure(&mut self, title: &str, what: &str, why: &str) {
        self.tell_failure(item_failure(title, what, why));
    }

    /// A login to the server of panel `idx` failed with `why`; one the user
    /// broke off is no failure.
    pub(super) fn tell_connect_failure(&mut self, idx: usize, why: &str) {
        self.tell_connect_failure_after(idx, why, false);
    }

    /// [`App::tell_connect_failure`]; `logged_in`: the login had gone through.
    pub(super) fn tell_connect_failure_after(&mut self, idx: usize, why: &str, logged_in: bool) {
        if why == session::cancelled_msg() {
            return;
        }
        let target = self.connect_to[idx].clone();
        let host = target.as_ref().map_or_else(String::new, |t| t.host.clone());
        let title = crate::i18n::t("서버 연결 실패", "Connection failed");
        let mut failure = item_failure(title, &host, why).on(Some(host.clone()));
        failure.check = target;
        failure.logged_in = logged_in;
        self.tell_failure(failure);
    }

    /// An editor or program that could not be started.
    pub(super) fn tell_not_started(&mut self, what: &str, why: &str) {
        self.tell_failure(not_started(what, why));
    }

    pub(super) fn take_launch_failures(&mut self) -> bool {
        let noted = match self.launch_failures.lock() {
            Ok(mut noted) => std::mem::take(&mut *noted),
            Err(_) => return false,
        };
        let any = !noted.is_empty();
        for failure in noted {
            self.tell_failure(failure);
        }
        any
    }

    /// For tests of what comes after a failed operation: the boxes are read.
    #[cfg(test)]
    pub(super) fn dismiss_failures(&mut self) {
        self.fail_box.clear();
    }
}

/// The title of a box about permissions, owners and links.
pub(super) fn perm_failed_title() -> &'static str {
    crate::i18n::t("권한·소유자·링크 작업 실패", "Permission/owner/link failed")
}

/// An upload still running when hdir gives up on it.
pub(super) fn unfinished_upload(
    name: &str,
    session: &RemoteSession,
    remote: &Path,
    local: &Path,
) -> Failure {
    let details = vec![
        crate::tr!("편집한 복사본: {}", "Edited copy: {}", local.display()),
        crate::tr!(
            "원격 대상: {}:{}",
            "Remote target: {}:{}",
            session.target.host,
            remote.display()
        ),
    ];
    let title = crate::i18n::t("업로드가 끝나지 않음", "Upload not finished");
    Failure::new(title, name, details).on(Some(session.name.clone()))
}

/// Item lines printed at exit, bounded.
pub(super) fn say_rows<'a>(err: &mut dyn std::io::Write, rows: impl Iterator<Item = &'a str>) {
    let mut more = 0;
    for (i, row) in rows.enumerate() {
        if i < EXIT_ITEMS {
            let _ = writeln!(err, "  {}", crate::compare_view::sanitize(row));
        } else {
            more += 1;
        }
    }
    if more > 0 {
        let _ = writeln!(err, "  {}", crate::tr!("외 {more}개", "and {more} more"));
    }
}

pub(super) fn item_failure(title: &str, what: &str, why: &str) -> Failure {
    let mut failure = Failure::new(
        title,
        crate::tr!("대상: {what}", "Item: {what}"),
        vec![why.to_string()],
    );
    failure.items = vec![what.to_string()];
    failure
}

fn not_started(what: &str, why: &str) -> Failure {
    let mut failure = Failure::new(
        crate::i18n::t("프로그램 실행 실패", "Program not started"),
        crate::tr!("대상: {what}", "Item: {what}"),
        vec![why.to_string()],
    );
    failure.command = Some(what.to_string());
    failure
}

/// [`App::tell_not_started`] from a thread.
pub(super) fn note_not_started(noted: &std::sync::Mutex<Vec<Failure>>, what: &str, why: &str) {
    if let Ok(mut noted) = noted.lock() {
        noted.push(not_started(what, why));
    }
}

/// `status` without the first reason it repeats from `details`.
fn without_first(status: &str, details: &[String]) -> String {
    let Some(first) = details.first().filter(|d| !d.is_empty()) else {
        return status.to_string();
    };
    // the summaries cut their first reason to these lengths
    for limit in [usize::MAX, 80, 60] {
        let shown: String = first.chars().take(limit).collect();
        let repeated = format!(": {shown}");
        if status.contains(&repeated) {
            return status.replacen(&repeated, "", 1);
        }
    }
    status.to_string()
}

/// The box for a finished copy / move / delete job, when there is one: it
/// failed, items of it did, or something is only partly done.
pub(super) fn job_failure(
    kind: JobKind,
    label: &str,
    report: &OpReport,
    status: &str,
) -> Option<Failure> {
    let why = match &report.outcome {
        OpOutcome::Failed(why) => Some(why),
        _ => None,
    };
    // the person's own cancel part way through a folder is no failure (a
    // folder that did fail has its warning)
    let stopped = kind == JobKind::Delete && report.outcome == OpOutcome::Cancelled;
    if why.is_none()
        && report.warnings.is_empty()
        && report.unfinished.is_empty()
        && (report.partial == 0 || stopped)
        && report.changed == 0
        && !report.not_on_disk
    {
        return None;
    }
    let mut details: Vec<String> = why.into_iter().filter(|w| !w.is_empty()).cloned().collect();
    details.extend(report.warnings.iter().cloned());
    if report.not_on_disk {
        details.push(crate::job::not_on_disk_note().to_string());
    }
    let title = if why.is_some() || report.copied == 0 {
        crate::tr!("{label} 실패", "{label} failed")
    } else {
        crate::tr!("{label}: 일부 문제", "{label}: problems")
    };
    let mut summary = without_first(status, &details);
    // the warning that part is done is said once: on its own line when every
    // item says it, else with the items that do
    let part = crate::permdel::partly_note();
    let carried = details.iter().filter(|d| d.ends_with(part)).count();
    let all = carried > 0 && carried == details.len();
    let mut note = None;
    if kind == JobKind::Delete {
        if all {
            for d in &mut details {
                d.truncate(d.len() - part.len());
            }
        }
        if all || (carried == 0 && (why.is_some() || report.partial > 0)) {
            note = Some(crate::i18n::t(
                "일부는 이미 지워졌을 수 있음",
                "Part of it may already be deleted",
            ));
            // a stopped worker's summary says it too
            summary = summary.replace(
                crate::i18n::t(
                    " · 일부 항목은 이미 지워졌을 수 있음",
                    " · some items may already be deleted",
                ),
                "",
            );
        }
    } else if why.is_some() || report.partial > 0 {
        note = Some(crate::i18n::t(
            "일부만 처리되었을 수 있음",
            "Part of it may be done already",
        ));
    }
    details.extend(report.unfinished.iter().cloned());
    let mut failure = Failure::new(title, summary, details);
    if let Some(note) = note {
        failure = failure.note(note);
    }
    Some(failure)
}

/// `failure` with what the job was about, for the record.
pub(super) fn about(mut failure: Failure, paths: &[PathBuf], to: &str) -> Failure {
    failure.items = paths
        .iter()
        .filter_map(|p| p.file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .collect();
    failure.place = paths.first().and_then(|p| p.parent()).map(|from| {
        let from = from.display();
        if to.is_empty() {
            from.to_string()
        } else {
            format!("{from} → {to}")
        }
    });
    failure
}

/// The box for a restore from the trash that left something out.
pub(super) fn restore_failure(result: &RestoreResult, unknown: usize) -> Option<Failure> {
    let collision = crate::trash::collision_msg();
    let mut details: Vec<String> = result
        .collisions
        .iter()
        .map(|p| format!("{}: {collision}", p.display()))
        .chain(result.errors.iter().cloned())
        .collect();
    if result.changed > 0 {
        details.push(format!(
            "{}: {}",
            crate::trash::changed_msg(),
            result.changed
        ));
    }
    if unknown > 0 {
        details.push(crate::tr!(
            "원래 위치를 알 수 없어 건너뜀: {unknown}개",
            "skipped, original location unknown: {unknown}"
        ));
    }
    if details.is_empty() {
        return None;
    }
    let n = result.restored.len();
    Some(Failure::new(
        crate::i18n::t("복원 실패", "Restore failed"),
        crate::tr!("복원: {n}개", "Restored: {n}"),
        details,
    ))
}

/// The title of a box about making an archive that ended so.
pub(super) fn pack_failed_title(state: tasks::State) -> &'static str {
    match state {
        // it is there: something is not in it, or it may not be on the disk
        tasks::State::Partial => crate::i18n::t("압축 결과 확인", "Check the archive"),
        _ => crate::i18n::t("압축 실패", "Archive failed"),
    }
}

/// Notes each failed item of `report` for the box.
pub(super) fn keep_failed(
    log: &std::sync::Mutex<Vec<String>>,
    report: crate::perms::BatchReport,
) -> crate::perms::BatchReport {
    if let Ok(mut log) = log.lock() {
        // one past the cap, so the box can say there was more
        let room = (crate::fail_box::MAX_ITEMS + 1).saturating_sub(log.len());
        log.extend(
            report
                .failed
                .iter()
                .take(room)
                .map(|(path, why)| format!("{}: {why}", path.display())),
        );
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::crossterm::event::KeyModifiers;
    use std::fs;
    use tempfile::TempDir;

    const SETTLE: u64 = crate::dialog::SETTLE_MS;

    thread_local! {
        static CLOCK: std::cell::Cell<u64> = const { std::cell::Cell::new(1_000_000) };
        static BASE: Instant = Instant::now();
    }

    fn mono() -> Instant {
        BASE.with(|b| *b) + Duration::from_millis(CLOCK.with(std::cell::Cell::get))
    }

    fn later(ms: u64) {
        CLOCK.with(|c| c.set(c.get() + ms));
    }

    fn app() -> (TempDir, App) {
        let tmp = tempfile::tempdir().unwrap();
        fs::create_dir(tmp.path().join("adir")).unwrap();
        fs::write(tmp.path().join("한글 it's.txt"), "x").unwrap();
        let mut app = App::new(tmp.path().to_path_buf(), tmp.path().to_path_buf());
        app.mono = mono;
        app.mono_epoch = BASE.with(|b| *b);
        (tmp, app)
    }

    fn draw(app: &mut App) -> String {
        let mut term = Terminal::new(TestBackend::new(80, 24)).unwrap();
        term.draw(|f| app.draw(f)).unwrap();
        let buf = term.backend().buffer();
        (0..24)
            .map(|y| {
                (0..80)
                    .map(|x| buf[(x, y)].symbol().to_string())
                    .collect::<String>()
                    .replace(' ', "")
                    + "\n"
            })
            .collect()
    }

    fn press(app: &mut App, code: KeyCode) {
        app.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
    }

    fn settle(app: &mut App) {
        let start = Instant::now();
        while app.job.is_some() || app.task.is_some() || app.perm.is_some() {
            app.tick();
            assert!(start.elapsed() < Duration::from_secs(30), "timeout");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// F7 with a name that exists.
    fn fail_mkdir(app: &mut App) {
        press(app, KeyCode::F(7));
        for c in "adir".chars() {
            press(app, KeyCode::Char(c));
        }
        press(app, KeyCode::Enter);
        settle(app);
    }

    const BOX: &str = "폴더만들기실패";

    fn box_shown(app: &mut App) -> bool {
        draw(app).contains(BOX)
    }

    #[test]
    fn a_failed_mkdir_opens_the_box_and_keeps_the_status_line() {
        let (_t, mut app) = app();
        fail_mkdir(&mut app);
        assert!(app.status.as_deref().unwrap().starts_with("오류"));
        let s = draw(&mut app);
        assert!(s.contains(BOX) && s.contains("adir"), "{s}");
    }

    #[test]
    fn success_opens_no_box() {
        let (_t, mut app) = app();
        press(&mut app, KeyCode::F(7));
        for c in "new".chars() {
            press(&mut app, KeyCode::Char(c));
        }
        press(&mut app, KeyCode::Enter);
        settle(&mut app);
        assert!(app.fail_box.is_empty());
    }

    #[test]
    fn no_key_reaches_what_is_behind_and_typed_ahead_does_not_close_it() {
        let (_t, mut app) = app();
        fail_mkdir(&mut app);
        assert!(box_shown(&mut app));
        let cursor = app.panels[0].current().map(|e| e.os_name.clone());
        for code in [
            KeyCode::Down,
            KeyCode::Char('y'),
            KeyCode::F(8),
            KeyCode::Tab,
        ] {
            press(&mut app, code);
        }
        assert_eq!(app.panels[0].current().map(|e| e.os_name.clone()), cursor);
        assert!(app.dialog.is_none() && app.active == 0);
        press(&mut app, KeyCode::Enter);
        assert!(box_shown(&mut app), "typed ahead");
        later(SETTLE);
        press(&mut app, KeyCode::Char('q'));
        assert!(!box_shown(&mut app));
        assert!(app.dialog.is_none(), "q only closed the box");
    }

    #[test]
    fn it_waits_until_a_dialog_is_closed() {
        let (_t, mut app) = app();
        press(&mut app, KeyCode::F(7));
        app.tell_failure(Failure::new("폴더 만들기 실패", "x", vec![]));
        assert!(!box_shown(&mut app));
        press(&mut app, KeyCode::Char('z'));
        press(&mut app, KeyCode::Esc);
        assert!(app.dialog.is_none(), "the dialog got its keys");
        assert!(box_shown(&mut app));
        later(SETTLE);
        press(&mut app, KeyCode::Esc);
        assert!(!box_shown(&mut app));
    }

    #[test]
    fn a_quit_key_is_not_blocked() {
        let (_t, mut app) = app();
        app.settings.confirm_quit = true;
        fail_mkdir(&mut app);
        press(&mut app, KeyCode::F(10));
        assert!(matches!(app.dialog, Some((_, PendingAction::Quit { .. }))));
        press(&mut app, KeyCode::Esc);
        assert!(app.running && box_shown(&mut app));
    }

    fn report(ok: usize, failed: &[&str], partial: usize, outcome: OpOutcome) -> OpReport {
        OpReport {
            outcome,
            copied: ok,
            partial,
            warnings: failed.iter().map(|s| s.to_string()).collect(),
            ..OpReport::failed("")
        }
    }

    #[test]
    fn job_boxes_list_every_item_and_warn_about_a_part_done() {
        let r = report(
            0,
            &["project: Permission denied · x", "b: y"],
            1,
            OpOutcome::Done,
        );
        let status = delete_summary(&r);
        let f = job_failure(JobKind::Delete, "영구 삭제", &r, &status).unwrap();
        assert_eq!(f.details, r.warnings);
        assert!(f.note.unwrap().contains("이미 지워졌을 수 있음"));
        // the first reason is in the list, not twice
        assert!(!f.summary.contains("Permission denied"), "{}", f.summary);
        assert!(f.summary.contains("실패 2개"), "{}", f.summary);

        for kind in [JobKind::Copy, JobKind::Move] {
            let r = report(1, &["a: no"], 0, OpOutcome::Done);
            let s = job_summary(kind, &r);
            let f = job_failure(kind, "복사", &r, &s).unwrap();
            assert_eq!((f.details.len(), f.note), (1, None));
            let r = report(1, &[], 0, OpOutcome::Failed("disk full".into()));
            let s = job_summary(kind, &r);
            let f = job_failure(kind, "복사", &r, &s).unwrap();
            assert_eq!(f.details, vec!["disk full".to_string()]);
            assert!(f.note.is_some());
        }
    }

    #[test]
    fn the_warning_about_a_part_done_is_said_once() {
        let carried = "project: project/x: no · 일부는 이미 지워졌을 수 있음";
        let all = report(0, &[carried, carried], 2, OpOutcome::Done);
        let f = job_failure(JobKind::Delete, "영구 삭제", &all, &delete_summary(&all)).unwrap();
        assert!(f.note.is_some());
        assert!(
            f.details.iter().all(|d| !d.contains("지워졌")),
            "{:?}",
            f.details
        );
        assert!(!f.summary.contains("지워졌을"), "{}", f.summary);

        // only some of them: it stays with those, and is not repeated below
        let some = report(0, &[carried, "b: refused"], 1, OpOutcome::Done);
        let f = job_failure(JobKind::Delete, "영구 삭제", &some, &delete_summary(&some)).unwrap();
        assert_eq!((f.note, f.details), (None, some.warnings.clone()));

        let died = report(0, &[], 0, OpOutcome::Failed("panic".into()));
        let f = job_failure(JobKind::Delete, "영구 삭제", &died, &delete_summary(&died)).unwrap();
        assert!(f.note.is_some());
        assert!(!f.summary.contains("이미 지워졌"), "{}", f.summary);
    }

    #[test]
    fn a_clean_or_cancelled_job_has_no_box() {
        for o in [OpOutcome::Done, OpOutcome::Cancelled] {
            let r = report(3, &[], 0, o);
            assert_eq!(job_failure(JobKind::Copy, "복사", &r, "s"), None);
            assert_eq!(job_failure(JobKind::Delete, "삭제", &r, "s"), None);
        }
    }

    #[test]
    fn a_cancel_part_way_through_a_folder_is_no_failure_box() {
        let r = report(0, &[], 1, OpOutcome::Cancelled);
        let s = delete_summary(&r);
        assert_eq!(job_failure(JobKind::Delete, "영구 삭제", &r, &s), None);
        // something that did fail in the same batch still opens it
        let why = format!("project: no{}", crate::permdel::partly_note());
        let r = report(0, &[&why], 2, OpOutcome::Cancelled);
        let s = delete_summary(&r);
        let f = job_failure(JobKind::Delete, "영구 삭제", &r, &s).expect("a box");
        assert_eq!(f.details.len(), 1);
    }

    #[test]
    fn failed_trash_lists_every_item() {
        use crate::trash::FakeTrash;
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fs::write(root.join("a b.txt"), "x").unwrap();
        fs::write(root.join("따옴'표.txt"), "x").unwrap();
        let fake = Arc::new(FakeTrash::new());
        let paths = [root.join("a b.txt"), root.join("따옴'표.txt")];
        for p in &paths {
            fake.fail_paths
                .lock()
                .unwrap()
                .insert(p.clone(), "locked".into());
        }
        let mut app = App::with_trash(root.to_path_buf(), root.to_path_buf(), fake);
        app.queue_trash(paths.to_vec(), &[]);
        settle(&mut app);
        let f = app.fail_box.waiting().next().expect("a box");
        assert_eq!(f.details.len(), 2, "{f:?}");
        assert!(
            f.details
                .iter()
                .any(|d| d.contains("따옴'표.txt") && d.contains("locked"))
        );
    }

    #[test]
    fn a_restore_that_leaves_items_out_lists_them() {
        let r = RestoreResult {
            restored: vec![PathBuf::from("/a")],
            collisions: vec![PathBuf::from("/x y"), PathBuf::from("/한")],
            errors: vec!["e: no".into()],
            changed: 0,
        };
        let f = restore_failure(&r, 0).unwrap();
        assert_eq!(f.details.len(), 3);
        assert_eq!(restore_failure(&RestoreResult::default(), 0), None);
    }

    #[test]
    fn the_cut_state_line_ends_in_an_ellipsis() {
        let (_t, mut app) = app();
        app.status = Some("가나다 long message ".repeat(20));
        let s = draw(&mut app);
        assert!(s.contains('…'), "{s}");
    }

    #[test]
    fn the_permission_log_is_capped() {
        let log = std::sync::Mutex::new(Vec::new());
        for _ in 0..2 {
            let report = crate::perms::BatchReport {
                failed: vec![(PathBuf::from("a"), "no".into()); 400],
                ..Default::default()
            };
            keep_failed(&log, report);
        }
        assert_eq!(log.lock().unwrap().len(), crate::fail_box::MAX_ITEMS + 1);
    }

    #[cfg(unix)]
    #[test]
    fn a_perm_change_keeps_every_failed_item() {
        let (_t, mut app) = app();
        let missing = [
            PathBuf::from("/nonexistent-hdir/x y"),
            PathBuf::from("/nonexistent-hdir/한"),
        ];
        let log = Arc::clone(&app.perm_failed);
        app.spawn_perm("…".into(), "chmod".into(), move |cancel| {
            local_perm_end(
                fail_glue::keep_failed(
                    &log,
                    crate::perms::local_chmod(&missing, 0o644, false, &cancel)?,
                ),
                "권한 변경",
                "chmod",
            )
        });
        settle(&mut app);
        let f = app.fail_box.waiting().next().expect("a box");
        assert_eq!(f.details.len(), 2, "{f:?}");
    }

    // ---- the record (HDIR-342) ----

    /// An app given a config folder, and that folder.
    fn recording() -> (TempDir, TempDir, App) {
        let (tmp, mut app) = app();
        let cfg = tempfile::tempdir().unwrap();
        app.configure(Some(cfg.path().to_path_buf()), None);
        app.mono = mono;
        (tmp, cfg, app)
    }

    const LONG: Duration = Duration::from_secs(600);

    fn recorded(app: &App, cfg: &TempDir) -> Vec<crate::failure_log::Entry> {
        assert!(app.flush_failure_log(LONG));
        crate::failure_log::read(cfg.path())
    }

    #[test]
    fn a_failure_box_is_recorded() {
        let (_t, cfg, mut app) = recording();
        fail_mkdir(&mut app);
        let got = recorded(&app, &cfg);
        assert_eq!(got.len(), 1, "{got:?}");
        assert!(got[0].title.contains("실패") && got[0].program == "hdir");
        assert!(format!("{:?}", got[0]).contains("adir"));
    }

    #[test]
    fn nothing_is_recorded_when_it_is_off_or_the_settings_are_not_read() {
        let (_t, cfg, mut app) = recording();
        app.settings.failure_log = false;
        fail_mkdir(&mut app);
        assert_eq!(recorded(&app, &cfg), []);
        app.settings.failure_log = true;
        app.start.settings = true;
        app.tell_failure(Failure::new("t", "s", vec![]));
        assert_eq!(recorded(&app, &cfg), []);
        assert!(!crate::failure_log::folder(cfg.path()).exists());
    }

    #[test]
    fn a_program_that_did_not_start_is_recorded_without_its_arguments() {
        let (_t, cfg, mut app) = recording();
        app.tell_not_started("sshpass -p s3cret ssh 'a b'", "no such file");
        app.tell_not_started("TOKEN=s3cret run", "TOKEN=s3cret run: no");
        let noted = std::sync::Mutex::new(Vec::new());
        note_not_started(&noted, "tool --key s3cret", "no");
        app.launch_failures = Arc::new(noted);
        app.take_launch_failures();
        app.tell_item_not_started("계획 문서 = 1.txt", "no");
        let got: Vec<_> = recorded(&app, &cfg)
            .into_iter()
            .map(|e| (e.summary, e.details.join("|")))
            .collect();
        let want = [
            ("대상: 계획 문서 = 1.txt", "no"),
            ("대상: tool", "no"),
            ("대상: ?", "?: no"),
            ("대상: sshpass", "no such file"),
        ];
        assert_eq!(got, want.map(|(a, b)| (a.to_string(), b.to_string())));
        // the box is as before
        let first = app.fail_box.waiting().next().unwrap();
        assert!(first.summary.contains("s3cret"), "{first:?}");
    }

    #[test]
    fn a_connection_failure_names_the_server() {
        let (_t, cfg, mut app) = recording();
        app.connect_to[0] = Some(server("서버.example"));
        app.tell_connect_failure(0, "refused");
        assert_eq!(
            recorded(&app, &cfg)[0].server.as_deref(),
            Some("서버.example")
        );
    }

    // ---- where it is stuck (HDIR-396) ----

    #[test]
    fn sftp_off_after_a_login_is_not_checked_as_a_login_failure() {
        let (tmp, cfg, mut app) = recording();
        let cmd = crate::testutil::FakeCmd::new(|a| {
            let settings = a.iter().any(|s| s == "-G");
            // the login works, and there is no shell behind it
            crate::session::CmdOutput {
                code: Some(if settings || a.iter().any(|s| s == "-fN") {
                    0
                } else {
                    1
                }),
                stdout: if settings {
                    b"hostname 192.0.2.9\nport 2222\n".to_vec()
                } else {
                    Vec::new()
                },
                stderr: Vec::new(),
            }
        });
        app.cmd = cmd;
        app.net = crate::netcheck::tests::fake(&[], vec![Ok("SSH-2.0-OpenSSH_9.6\r\n")]);
        app.log_in_without_a_terminal();
        app.control_path = cfg.path().join("cm-%C");
        let server = Server {
            name: "box".into(),
            host: "box.example".into(),
            port: Some(2222),
            start_path: None,
            theme: None,
            from_ssh_config: false,
        };
        app.connect_server(0, server, None);
        wait(&mut app, |a| !a.fail_box.is_empty());
        let first = app.fail_box.waiting().next().unwrap();
        assert!(
            format!("{first:?}").contains("SFTP도 열리지 않음"),
            "{first:?}"
        );
        check_to_the_end(&mut app);
        let all = text_of(&mut app, 80).join("\n");
        assert!(all.contains("로그인은 됨"), "{all}");
        assert!(!all.contains("로그인 단계에서 막힘"), "{all}");
        drop(tmp);
    }

    fn server(host: &str) -> SshTarget {
        SshTarget {
            host: host.into(),
            port: Some(2222),
            control_path: PathBuf::new(),
        }
    }

    /// `ssh` that fails to log in, with nothing it would have asked, and
    /// settings of a documentation address.
    fn refusing() -> Arc<crate::testutil::FakeCmd> {
        crate::testutil::FakeCmd::new(|a| {
            let settings = a.iter().any(|s| s == "-G");
            crate::session::CmdOutput {
                code: Some(if settings { 0 } else { 255 }),
                stdout: if settings {
                    b"hostname 192.0.2.9\nport 2222\n".to_vec()
                } else {
                    Vec::new()
                },
                stderr: b"box.example: Too many authentication failures".to_vec(),
            }
        })
    }

    fn wait(app: &mut App, what: impl Fn(&App) -> bool) {
        let start = Instant::now();
        while !what(app) {
            app.tick();
            assert!(start.elapsed() < Duration::from_secs(30), "timeout");
            std::thread::yield_now();
        }
    }

    fn text_of(app: &mut App, w: u16) -> Vec<String> {
        let mut term = Terminal::new(TestBackend::new(w, 24)).unwrap();
        term.draw(|f| app.draw(f)).unwrap();
        let buf = term.backend().buffer();
        (0..24)
            .map(|y| {
                let mut row = String::new();
                let mut skip = 0;
                for x in 0..w {
                    if skip > 0 {
                        skip -= 1;
                        continue;
                    }
                    let s = buf[(x, y)].symbol();
                    skip = unicode_width::UnicodeWidthStr::width(s).saturating_sub(1);
                    row.push_str(s);
                }
                row
            })
            .collect()
    }

    /// An app whose login to `box.example:2222` has just failed.
    fn failed_login() -> (TempDir, TempDir, App, Arc<crate::testutil::FakeCmd>) {
        let (tmp, cfg, mut app) = recording();
        let cmd = refusing();
        app.cmd = cmd.clone();
        app.net = crate::netcheck::tests::fake(&[], vec![Ok("SSH-2.0-OpenSSH_9.6\r\n")]);
        app.log_in_without_a_terminal();
        let server = Server {
            name: "box".into(),
            host: "box.example".into(),
            port: Some(2222),
            start_path: None,
            theme: None,
            from_ssh_config: false,
        };
        app.control_path = cfg.path().join("cm-%C");
        app.connect_server(0, server, None);
        wait(&mut app, |a| !a.fail_box.is_empty());
        (tmp, cfg, app, cmd)
    }

    fn check_to_the_end(app: &mut App) {
        draw(app);
        later(SETTLE);
        press(app, KeyCode::Char('c'));
        assert!(app.netcheck.is_some());
        wait(app, |a| a.netcheck.is_none());
    }

    #[test]
    fn fail_check_of_a_failed_login_runs_in_its_box() {
        let (_t, cfg, mut app, cmd) = failed_login();
        let before = recorded(&app, &cfg);
        check_to_the_end(&mut app);
        assert!(app.fail_box.has_check(), "the box stays with the lines");
        let all = text_of(&mut app, 80).join("\n");
        for line in [
            "접속 점검",
            "설정: 192.0.2.9 포트 2222로 접속",
            "포트 2222: 열림 (192.0.2.9)",
            "SSH 응답: SSH-2.0-OpenSSH_9.6",
            "네트워크는 정상",
        ] {
            assert!(all.contains(line), "no {line:?} in\n{all}");
        }
        assert!(!all.contains("확인 중"), "{all}");
        // the port of the attempt, not the default one
        let asked = cmd
            .log
            .lock()
            .unwrap()
            .iter()
            .rfind(|a| a.iter().any(|s| s == "-G"))
            .unwrap()
            .clone();
        assert!(asked.windows(2).any(|w| w == ["-p", "2222"]), "{asked:?}");
        // nothing of it is recorded
        assert_eq!(recorded(&app, &cfg), before);
    }

    #[test]
    fn fail_check_is_dropped_with_its_box() {
        let (_t, _cfg, mut app, _cmd) = failed_login();
        let (release, hold) = std::sync::mpsc::channel();
        let net = crate::netcheck::tests::fake(&["192.0.2.9"], vec![]);
        net.hold_lookup(hold);
        app.net = net;
        app.cmd = crate::testutil::FakeCmd::new(|_| crate::session::CmdOutput {
            code: Some(0),
            stdout: b"hostname box.example\nport 22\n".to_vec(),
            stderr: Vec::new(),
        });
        draw(&mut app);
        later(SETTLE);
        press(&mut app, KeyCode::Char('c'));
        assert!(app.netcheck.is_some());
        later(SETTLE);
        press(&mut app, KeyCode::Esc);
        assert!(app.netcheck.is_none() && app.fail_box.is_empty());
        // gone some other way: the next tick sees it
        app.tell_connect_failure(0, "again");
        draw(&mut app);
        later(SETTLE);
        press(&mut app, KeyCode::Char('c'));
        assert!(app.netcheck.is_some());
        app.dismiss_failures();
        app.tick();
        assert!(app.netcheck.is_none());
        drop(release);
    }

    #[test]
    fn a_failure_just_before_the_end_is_written() {
        let (_t, cfg, mut app) = recording();
        app.tell_failure(Failure::new("마지막", "s", vec![]));
        app.terminate();
        assert_eq!(crate::startup::finish(&mut app, None, Ok(())), 0);
        // (the end does not wait for a slow disk: the test does)
        assert!(app.flush_failure_log(LONG));
        assert_eq!(crate::failure_log::read(cfg.path())[0].title, "마지막");
    }

    // ---- told on the terminal at the end ----

    fn quit_and_read(app: &mut App, cfg: &TempDir) -> Vec<crate::failure_log::Entry> {
        app.terminate();
        app.quit_jobs(LONG, &mut Vec::new());
        recorded(app, cfg)
    }

    fn copy_job(app: &mut App, src: PathBuf, dest: PathBuf) {
        let handle = crate::job::JobHandle::spawn(crate::job::JobSpec {
            kind: JobKind::Copy,
            sources: vec![src],
            dest_dir: dest,
        });
        app.job = Some(RunningJob {
            finder: finder_glue::FinderWait::new(Default::default()),
            handle,
            view: ProgressView::new(JobKind::Copy),
            kind: JobKind::Copy,
            id: 0,
            cancelling: false,
            src_panel: 0,
            src_cwd: PathBuf::new(),
            src_server: None,
        });
        let start = Instant::now();
        while !app.job.as_ref().is_some_and(|j| j.handle.is_finished()) {
            assert!(start.elapsed() < Duration::from_secs(30));
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn a_job_that_failed_as_hdir_ends_is_recorded_once() {
        let (t, cfg, mut app) = recording();
        copy_job(&mut app, t.path().join("없는 'a'"), t.path().join("adir"));
        let got = quit_and_read(&mut app, &cfg);
        assert_eq!(got.len(), 1, "{got:?}");
        assert!(
            got[0].title.contains("실패") && !got[0].details.is_empty(),
            "{got:?}"
        );

        // one that was boxed before is not said again
        let (t, cfg, mut app) = recording();
        copy_job(&mut app, t.path().join("없음"), t.path().join("adir"));
        settle(&mut app);
        assert_eq!(quit_and_read(&mut app, &cfg).len(), 1);
    }

    #[test]
    fn a_job_that_ended_well_as_hdir_ends_is_not_recorded() {
        let (t, cfg, mut app) = recording();
        copy_job(
            &mut app,
            t.path().join("한글 it's.txt"),
            t.path().join("adir"),
        );
        assert_eq!(quit_and_read(&mut app, &cfg), []);
    }

    #[test]
    fn a_job_that_does_not_stop_is_recorded() {
        let (t, cfg, mut app) = recording();
        let root = crate::platform::canonicalize(t.path()).unwrap();
        let path = root.join("한글 it's.txt");
        let target = crate::permdel::Target {
            kind: crate::permdel::Kind::File,
            record: crate::permdel::record_of(&path, &crate::permdel::Probe::real())
                .map_err(|e| Some(e.to_string())),
            listing_stale: false,
            path,
        };
        let release = Arc::new(AtomicBool::new(false));
        let entered = Arc::new(AtomicBool::new(false));
        let (held, inside) = (Arc::clone(&release), Arc::clone(&entered));
        app.perm_delete_hook = Some(Arc::new(move |_| {
            inside.store(true, Ordering::SeqCst);
            let start = Instant::now();
            while !held.load(Ordering::SeqCst) && start.elapsed() < Duration::from_secs(60) {
                std::thread::sleep(Duration::from_millis(2));
            }
        }));
        app.run_permanent_delete(vec![target], &[]);
        // told to stop only once it is held: it could stop before that
        let start = Instant::now();
        while !entered.load(Ordering::SeqCst) {
            assert!(start.elapsed() < Duration::from_secs(60), "never began");
            std::thread::sleep(Duration::from_millis(2));
        }
        app.terminate();
        app.quit_job(Duration::ZERO, &mut Vec::new());
        release.store(true, Ordering::SeqCst);
        let got = recorded(&app, &cfg);
        assert_eq!(got.len(), 1, "{got:?}");
        assert!(got[0].summary.contains("영구 삭제가 아직"), "{got:?}");
    }

    #[test]
    fn what_else_the_end_says_on_the_terminal_is_recorded() {
        let (_t, cfg, mut app) = recording();
        app.spawn_perm("…".into(), "chmod".into(), |_| Err("거부 a b".into()));
        app.quit_problems.push("휴지통 실패 x".into());
        let got = quit_and_read(&mut app, &cfg);
        let text = format!("{got:?}");
        assert_eq!(got.len(), 2, "{text}");
        assert!(
            text.contains("거부 a b") && text.contains("휴지통 실패 x"),
            "{text}"
        );
    }

    #[test]
    fn an_upload_left_unfinished_is_recorded_once() {
        let (_t, cfg, mut app) = recording();
        app.upload_that_ends_after(Duration::from_secs(3600));
        app.terminate();
        for _ in 0..2 {
            app.quit_uploads(Duration::from_millis(30), &mut || None, &mut Vec::new());
        }
        let got = recorded(&app, &cfg);
        assert_eq!(got.len(), 1, "{got:?}");
        assert!(
            got[0].server.is_some() && got[0].summary == "a b.txt",
            "{got:?}"
        );
        assert!(format!("{got:?}").contains("/srv/a b.txt"));
    }
}
