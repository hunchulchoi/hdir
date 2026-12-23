//! The failure box in the app: what opens it, its keys, when it is drawn.

use super::*;
use crate::fail_box::Failure;

/// The bits of [`App::windows_in_the_way`] for screens that only show a list:
/// the follow view, disk usage, monitor, Docker, services, tree, search
/// results, both compares, cleanup, the job list, the aliases and the scheduled
/// jobs pane (bit 28, the last one; its form is not a list).
const LISTS: u32 =
    0b11111 | 1 << 10 | 1 << 14 | 1 << 18 | 1 << 19 | 1 << 20 | 1 << 23 | 1 << 24 | 1 << 28;

/// Lines of one box printed at exit.
pub(super) const EXIT_ITEMS: usize = 20;

impl App {
    /// Every failure that gets a box comes through here. The status line is
    /// the caller's, as before.
    pub(super) fn tell_failure(&mut self, failure: Failure) {
        let now = (self.mono)();
        self.fail_box.push(failure, now);
    }

    /// The box is on screen: there is one and nothing else is in front. A
    /// dialog, a form, a menu or a full screen view is not covered.
    pub(super) fn fail_box_visible(&self) -> bool {
        !self.fail_box.is_empty()
            && self.running
            // over a screen that only lists, where the action may have been
            // asked for; typing, a question or a file view comes first
            && self.windows_in_the_way() & !LISTS == 0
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
        crate::fail_box::closes(key)
            || !matches!(
                self.settings.keymap.lookup(context, key),
                Some(Action::Quit | Action::QuitNoCd)
            )
    }

    /// The box's say on a key; `true` = nothing else gets it.
    pub(super) fn fail_box_key(&mut self, key: &KeyEvent) -> bool {
        if !self.fail_box_takes(key) {
            return false;
        }
        let settle = Duration::from_millis(crate::dialog::SETTLE_MS);
        let now = (self.mono)();
        if self.fail_box.key(key, now, settle) {
            // its repeats are not for what is behind
            self.held_no = Some(key.code);
        }
        true
    }

    /// The boxes still waiting when hdir quits, on the restored terminal.
    pub(super) fn say_waiting_failures(&mut self, err: &mut dyn std::io::Write) {
        let (boxes, dropped) = self.fail_box.take();
        let safe = crate::compare_view::sanitize;
        for f in boxes.iter().filter(|f| !f.said_at_exit) {
            let _ = writeln!(err, "hdir: {}: {}", safe(&f.title), safe(&f.summary));
            say_rows(err, f.details.iter().flat_map(|d| d.lines()));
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
            self.fail_box.render(frame, &self.theme, now);
        } else {
            self.fail_box.hide();
        }
    }

    /// The box for an operation on one item (`what`) that failed with `why`.
    pub(super) fn tell_item_failure(&mut self, title: &str, what: &str, why: &str) {
        self.tell_failure(Failure::new(
            title,
            crate::tr!("대상: {what}", "Item: {what}"),
            vec![why.to_string()],
        ));
    }

    /// A login to the server of panel `idx` failed with `why`; one the user
    /// broke off is no failure.
    pub(super) fn tell_connect_failure(&mut self, idx: usize, why: &str) {
        if why == session::cancelled_msg() {
            return;
        }
        let host = self.connect_host[idx].clone();
        self.tell_item_failure(
            crate::i18n::t("서버 연결 실패", "Connection failed"),
            &host,
            why,
        );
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

fn not_started(what: &str, why: &str) -> Failure {
    Failure::new(
        crate::i18n::t("프로그램 실행 실패", "Program not started"),
        crate::tr!("대상: {what}", "Item: {what}"),
        vec![why.to_string()],
    )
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
    if why.is_none()
        && report.warnings.is_empty()
        && report.unfinished.is_empty()
        && report.partial == 0
        && report.changed == 0
    {
        return None;
    }
    let mut details: Vec<String> = why.into_iter().filter(|w| !w.is_empty()).cloned().collect();
    details.extend(report.warnings.iter().cloned());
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

/// The title of a box about making an archive.
pub(super) fn pack_failed_title() -> &'static str {
    crate::i18n::t("압축 실패", "Archive failed")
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
}
