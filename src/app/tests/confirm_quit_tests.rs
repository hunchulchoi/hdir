//! HDIR-162: quitting asks first.

use super::*;
use crate::config::Mode;

const F10: (KeyCode, KeyModifiers) = (KeyCode::F(10), KeyModifiers::NONE);
const SHIFT_F10: (KeyCode, KeyModifiers) = (KeyCode::F(10), KeyModifiers::SHIFT);
const Q: (KeyCode, KeyModifiers) = (KeyCode::Char('q'), KeyModifiers::NONE);
const ALT_0: (KeyCode, KeyModifiers) = (KeyCode::Char('0'), KeyModifiers::ALT);
const CTRL_X: (KeyCode, KeyModifiers) = (KeyCode::Char('x'), KeyModifiers::CONTROL);

fn hit(app: &mut App, k: (KeyCode, KeyModifiers)) {
    press_mods(app, k.0, k.1);
}

/// (cd, danger, text) of the quit question, if it is what is showing.
fn asked(app: &App) -> Option<(bool, bool, String)> {
    match &app.dialog {
        Some((
            Dialog::Confirm {
                danger, message, ..
            },
            PendingAction::Quit { cd, .. },
        )) => Some((*cd == Leaving::Cd, *danger, message.join("\n"))),
        Some((
            Dialog::Choice {
                message, danger, ..
            },
            PendingAction::Quit { cd, .. },
        )) => Some((*cd == Leaving::Cd, *danger, message.join(" "))),
        _ => None,
    }
}

fn job_of(handle: JobHandle) -> RunningJob {
    RunningJob {
        finder: finder_glue::FinderWait::new(handle.finder()),
        handle,
        view: ProgressView::new(JobKind::Copy),
        kind: JobKind::Copy,
        id: 0,
        cancelling: false,
        src_panel: 0,
        src_cwd: PathBuf::new(),
        src_server: None,
    }
}

fn running_job(app: &mut App) -> TempDir {
    let t = tempfile::tempdir().unwrap();
    let handle = JobHandle::spawn(JobSpec {
        kind: JobKind::Copy,
        sources: vec![],
        dest_dir: t.path().to_path_buf(),
    });
    app.job = Some(job_of(handle));
    t
}

/// A copy that stops at "it exists already, overwrite?" and waits
/// for the answer: a job that stays alive until it is cancelled.
fn blocked_job(app: &mut App) -> TempDir {
    let t = tempfile::tempdir().unwrap();
    let (src, dst) = (t.path().join("src"), t.path().join("dst"));
    fs::create_dir(&src).unwrap();
    fs::create_dir(&dst).unwrap();
    fs::write(src.join("a b.txt"), "NEW").unwrap();
    fs::write(dst.join("a b.txt"), "OLD").unwrap();
    let handle = JobHandle::spawn(JobSpec {
        kind: JobKind::Copy,
        sources: vec![src.join("a b.txt")],
        dest_dir: dst,
    });
    app.job = Some(job_of(handle));
    t
}

fn tick_until(app: &mut App, what: &str, done: impl Fn(&App) -> bool) {
    let start = Instant::now();
    while !done(app) {
        assert!(start.elapsed() < Duration::from_secs(30), "{what}");
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// A task that changes something (the default) and stays until the
/// returned sender is dropped.
fn running_task(app: &mut App) -> mpsc::Sender<BgResult> {
    running_task_of(app, BgKind::Undo)
}

fn running_task_of(app: &mut App, kind: BgKind) -> mpsc::Sender<BgResult> {
    let (tx, rx) = mpsc::channel();
    app.task = Some(BgTask { rx, kind });
    tx
}

fn running_upload(app: &mut App) -> mpsc::Sender<UploadDone> {
    let (tx, rx) = mpsc::channel();
    app.uploads.push(Upload {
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
    tx
}

// HDIR-214: with `confirm_quit = false` the quit keys and the window's
// close still ask while something would be cut short.
fn quiet() -> (TempDir, App) {
    let (t, mut app) = fixture();
    app.settings.confirm_quit = false;
    (t, app)
}

#[test]
fn confirm_quit_off_still_asks_while_a_task_that_changes_something_runs() {
    for k in [F10, Q, ALT_0, SHIFT_F10, CTRL_X] {
        let (_t, mut app) = quiet();
        let _tx = running_task(&mut app);
        app.give_up_on_jobs();
        hit(&mut app, k);
        assert!(app.running, "{k:?}: asks, does not stop");
        let (_, danger, _) = asked(&app).expect("the quit question");
        assert!(danger, "{k:?}: red, something is cut short");
        end_by_force(&mut app);
        assert!(!app.running, "{k:?}: the way out");
    }
}

#[test]
fn confirm_quit_off_still_asks_while_an_upload_runs() {
    let (_t, mut app) = quiet();
    let _tx = running_upload(&mut app);
    app.give_up_on_jobs();
    hit(&mut app, Q);
    assert!(app.running);
    let (_, danger, text) = asked(&app).expect("the quit question");
    assert!(danger);
    assert!(
        text.contains("올리는 중") || text.contains("uploading"),
        "{text}"
    );
}

#[test]
fn confirm_quit_off_close_request_asks_for_a_task_or_an_upload() {
    for upload in [false, true] {
        let (_t, mut app) = quiet();
        let _task = (!upload).then(|| running_task(&mut app));
        let _up = upload.then(|| running_upload(&mut app));
        app.give_up_on_jobs();
        app.request_quit();
        assert!(app.running, "upload={upload}: asks first");
        assert!(asked(&app).is_some_and(|a| a.1), "upload={upload}");
        app.request_quit();
        assert!(app.running, "upload={upload}: nor does a second close");
        end_by_force(&mut app);
        assert!(!app.running, "upload={upload}");
    }
}

fn running_pack(
    app: &mut App,
) -> mpsc::Sender<Result<Option<crate::archive_io::PackReport>, String>> {
    let (tx, rx) = mpsc::channel();
    app.pack = Some(PackJob {
        row: BesideRow::default(),
        cancel: Arc::new(AtomicBool::new(false)),
        rx,
        dest: PathBuf::from("a b.zip"),
    });
    tx
}

#[test]
fn confirm_quit_off_still_asks_while_an_archive_is_made() {
    let (_t, mut app) = quiet();
    let _tx = running_pack(&mut app);
    app.give_up_on_jobs();
    hit(&mut app, Q);
    assert!(app.running);
    let (_, danger, text) = asked(&app).expect("the quit question");
    assert!(danger);
    assert!(text.contains("압축") || text.contains("archive"), "{text}");
    let (_t, mut app) = quiet();
    let _tx = running_pack(&mut app);
    app.give_up_on_jobs();
    app.request_quit();
    assert!(app.running && asked(&app).is_some());
}

/// A recursive chmod that has not ended, and its cancel flag.
fn running_perm(app: &mut App) -> (mpsc::Sender<PermResult>, Arc<AtomicBool>) {
    let (tx, rx) = mpsc::channel();
    let cancel = Arc::new(AtomicBool::new(false));
    app.perm = Some(PermJob {
        row: BesideRow::default(),
        cancel: Arc::clone(&cancel),
        rx,
    });
    (tx, cancel)
}

#[test]
fn quitting_names_a_permission_change_that_runs_and_does_not_stop_it_unasked() {
    for confirm_quit in [false, true] {
        let (_t, mut app) = fixture();
        app.settings.confirm_quit = confirm_quit;
        let (tx, cancel) = running_perm(&mut app);
        app.give_up_on_jobs();
        hit(&mut app, Q);
        assert!(app.running, "{confirm_quit}");
        let (_, danger, text) = asked(&app).expect("the quit question");
        assert!(danger, "{confirm_quit}");
        assert!(text.contains("권한·소유자"), "{text}");
        assert!(!cancel.load(Ordering::Relaxed), "it goes on");
        // it ends while the question shows: no longer named
        tx.send(Ok(PermEnd::Done("done".into()))).unwrap();
        app.tick();
        let (_, danger, text) = asked(&app).expect("still asked");
        assert!(!danger && !text.contains("권한·소유자"), "{text}");
    }
    // yes stops it
    let (_t, mut app) = quiet();
    let (_tx, cancel) = running_perm(&mut app);
    app.give_up_on_jobs();
    app.request_quit();
    assert!(app.running && asked(&app).is_some());
    end_by_force(&mut app);
    assert!(!app.running && cancel.load(Ordering::Relaxed));
}

#[test]
fn quitting_says_how_a_permission_change_ended() {
    let end = |r: Option<PermResult>| {
        let (_t, mut app) = quiet();
        let (tx, cancel) = running_perm(&mut app);
        if let Some(r) = r {
            tx.send(r).unwrap();
        }
        let mut out = Vec::new();
        let clean = app.quit_jobs(Duration::from_millis(50), &mut out);
        assert!(cancel.load(Ordering::Relaxed));
        drop(tx);
        (clean, String::from_utf8(out).unwrap())
    };
    // all done: nothing to say
    assert_eq!(end(Some(Ok(PermEnd::Done("ok".into())))), (true, "".into()));
    // stopped, as asked for: how far it got
    let (clean, text) = end(Some(Ok(PermEnd::Cancelled("chmod: 3".into()))));
    assert!(clean && text == "hdir: chmod: 3\n", "{text}");
    // failed: safe for a terminal, further lines indented under the
    // first (none of them can pass for one of ours), a non-zero exit
    let (clean, text) = end(Some(Err("a\nb\u{1b}[31m".into())));
    assert!(!clean, "{text}");
    assert!(
        text.starts_with("hdir: a\n  b") && !text.contains('\u{1b}'),
        "{text:?}"
    );
    // still going when the time is up
    let (clean, text) = end(None);
    assert!(!clean, "{text}");
    assert!(
        text.contains("기다리는 중") && text.contains("서버"),
        "{text}"
    );
}

/// The main loop ticks once more after the quit key.
#[test]
fn a_result_that_comes_in_the_last_tick_is_still_told() {
    let (_t, mut app) = quiet();
    let (tx, _cancel) = running_perm(&mut app);
    app.quit(Leaving::Cd);
    tx.send(Err("denied".into())).unwrap();
    app.tick();
    let mut out = Vec::new();
    assert!(!app.quit_jobs(Duration::from_millis(50), &mut out));
    assert_eq!(String::from_utf8(out).unwrap(), "hdir: denied\n");
}

#[test]
fn a_change_gets_a_moment_to_stop_when_a_file_job_used_the_time_up() {
    let (_t, mut app) = quiet();
    let (tx, cancel) = running_perm(&mut app);
    let worker = std::thread::spawn(move || {
        while !cancel.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(1));
        }
        std::thread::sleep(Duration::from_millis(10));
        let _ = tx.send(Ok(PermEnd::Cancelled("chmod: 3".into())));
    });
    let mut out = Vec::new();
    let clean = app.quit_jobs(Duration::ZERO, &mut out);
    worker.join().unwrap();
    let text = String::from_utf8(out).unwrap();
    assert!(clean && text.ends_with("hdir: chmod: 3\n"), "{text}");
}

#[test]
fn a_change_that_ends_does_not_cancel_a_folder_being_opened() {
    for end in [Ok(PermEnd::Done("ok".into())), Err("no".into())] {
        let (_t, mut app) = quiet();
        let there = tempfile::tempdir().unwrap();
        let (tx, _cancel) = running_perm(&mut app);
        // on its way into a slow folder
        let id = app.next_id();
        let req = app.panels[0].begin_change_dir(id, there.path().into(), None, LoadKind::Enter);
        tx.send(end).unwrap();
        app.tick_perm();
        assert!(app.perm.is_none());
        assert_eq!(app.panels[0].loading.as_ref().map(|r| r.id), Some(id));
        assert!(app.panels[1].loading.is_some(), "the other is read again");
        // it opens, and is then read again: it may hold changed items
        app.dispatch(0, req);
        let start = Instant::now();
        while app.panels[0].cwd != there.path() || app.perm_reload[0] {
            assert!(start.elapsed() < Duration::from_secs(30));
            app.tick();
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

#[test]
fn a_partly_failed_or_cancelled_change_is_told_apart_from_a_whole_one() {
    let report = |changed, failed: usize, cancelled| crate::perms::BatchReport {
        changed,
        failed: vec![(PathBuf::from("x"), "no".into()); failed],
        cancelled,
    };
    let end = |r| local_perm_end(r, "권한 변경", "chmod");
    assert!(matches!(end(report(2, 0, false)), Ok(PermEnd::Done(_))));
    assert!(matches!(end(report(2, 0, true)), Ok(PermEnd::Cancelled(_))));
    assert!(matches!(
        end(report(2, 1, false)),
        Ok(PermEnd::Partial { text, left: 1 }) if text.contains("1개 실패")
    ));
    assert!(end(report(0, 1, false)).is_err_and(|e| e.contains("1개 실패")));
    assert!(matches!(
        end(report(2, 1, true)),
        Ok(PermEnd::Partial { text, .. }) if text.contains("1개 실패")
    ));
    let server = |r| server_perm_end(r, "권한 변경", "chmod", "ok".into());
    assert!(matches!(server(Ok(())), Ok(PermEnd::Done(_))));
    let stopped = server(Err(crate::session::cancelled_msg().into()));
    assert!(
        matches!(&stopped, Ok(PermEnd::Cancelled(m)) if m.contains("서버")),
        "it may go on there"
    );
    assert!(server(Err("denied".into())).is_err());
}

#[test]
fn harmless_work_under_a_dialog_does_not_add_a_question_to_the_second_close() {
    let (_t, mut app) = fixture();
    let _tx = running_task_of(&mut app, BgKind::TrashList { panel: 0 });
    app.dialog = Some((Dialog::input("mkdir", "name", "x"), PendingAction::Notice));
    app.request_quit();
    assert!(app.running && app.dialog.is_some());
    assert!(app.status.as_deref().is_some_and(|s| s.contains("바로")));
    app.request_quit();
    assert!(!app.running, "as the message said");
}

#[test]
fn confirm_quit_off_still_asks_while_a_file_job_runs() {
    let (_t, mut app) = quiet();
    let _dir = running_job(&mut app);
    app.give_up_on_jobs();
    hit(&mut app, Q);
    assert!(app.running);
    assert!(asked(&app).is_some_and(|a| a.1));
}

#[test]
fn emptying_the_trash_is_named_as_a_delete_that_cannot_be_undone() {
    let (_t, mut app) = quiet();
    let _tx = running_task_of(&mut app, BgKind::TrashPurge { panel: 0 });
    app.give_up_on_jobs();
    hit(&mut app, Q);
    let (_, danger, text) = asked(&app).expect("the quit question");
    assert!(danger);
    assert!(
        text.contains("휴지통 비우기") || text.contains("Emptying the trash"),
        "{text}"
    );
}

#[test]
fn a_typed_q_over_a_task_does_not_let_the_next_letter_answer() {
    let (_t, mut app) = quiet();
    app.ask_guard = Duration::from_secs(60);
    let _tx = running_task(&mut app);
    app.give_up_on_jobs();
    hit(&mut app, Q);
    assert!(asked(&app).is_some());
    press(&mut app, KeyCode::Char('y'));
    assert!(app.running, "a quick y right after q is not the answer");
}

#[test]
fn confirm_quit_off_quits_at_once_when_only_a_harmless_task_runs() {
    let (_t, mut app) = quiet();
    let _tx = running_task_of(&mut app, BgKind::ConfigReload);
    hit(&mut app, Q);
    assert!(!app.running, "a reload loses nothing: no question");
    let (_t, mut app) = quiet();
    let _tx = running_task_of(&mut app, BgKind::ConfigReload);
    app.request_quit();
    assert!(!app.running);
}

#[test]
fn every_quit_key_asks_first_and_enter_keeps_that_keys_cd_choice() {
    for (k, cd) in [
        (F10, true),
        (Q, true),
        (ALT_0, true),
        (SHIFT_F10, false),
        (CTRL_X, false),
    ] {
        let (_t, mut app) = fixture();
        hit(&mut app, k);
        assert!(app.running, "{k:?}: asks, does not stop");
        assert_eq!(asked(&app).map(|a| a.0), Some(cd), "{k:?}");
        press(&mut app, KeyCode::Enter);
        assert!(!app.running, "{k:?}");
        assert_eq!(app.cd_on_exit, cd, "{k:?}");
        assert!(app.dialog.is_none());
    }
}

#[test]
fn y_confirms_and_n_and_esc_cancel() {
    let (_t, mut app) = fixture();
    hit(&mut app, F10);
    press(&mut app, KeyCode::Char('y'));
    assert!(!app.running);
    for k in [KeyCode::Char('n'), KeyCode::Esc] {
        let (_t, mut app) = fixture();
        hit(&mut app, SHIFT_F10);
        press(&mut app, k);
        assert!(app.running && app.dialog.is_none(), "{k:?}");
        assert!(app.cd_on_exit, "a cancelled question changes nothing");
    }
}

#[test]
fn an_idle_app_gets_a_plain_question() {
    let (_t, mut app) = fixture();
    hit(&mut app, F10);
    let (_, danger, text) = asked(&app).unwrap();
    assert!(!danger, "{text}");
    assert!(
        !text.contains("진행") && !text.contains("업로드"),
        "nothing to warn about: {text}"
    );
}

#[test]
fn a_second_quit_key_confirms_and_its_own_cd_choice_wins() {
    for (first, second, cd) in [
        (F10, F10, true),
        (F10, Q, true),
        (Q, ALT_0, true),
        (SHIFT_F10, CTRL_X, false),
        (F10, SHIFT_F10, false),
        (SHIFT_F10, F10, true),
    ] {
        let (_t, mut app) = fixture();
        hit(&mut app, first);
        hit(&mut app, second);
        assert!(!app.running, "{first:?} {second:?}");
        assert_eq!(app.cd_on_exit, cd, "{first:?} {second:?}");
    }
}

#[test]
fn the_second_key_is_whatever_the_keymap_binds_to_quit() {
    let (_t, mut app) = configured(
        "[keys.bind]\nquit = [\"Ctrl+W\"]\nquit_no_cd = [\"Ctrl+E\"]\n",
        Some("truecolor"),
    );
    hit(&mut app, (KeyCode::F(10), KeyModifiers::NONE));
    assert!(app.dialog.is_none(), "F10 is no quit key here");
    hit(&mut app, (KeyCode::Char('w'), KeyModifiers::CONTROL));
    assert!(asked(&app).is_some());
    hit(&mut app, (KeyCode::F(10), KeyModifiers::NONE));
    assert!(app.running, "F10 does not confirm: it is not bound to quit");
    hit(&mut app, (KeyCode::Char('e'), KeyModifiers::CONTROL));
    assert!(!app.running && !app.cd_on_exit);
}

#[test]
fn a_held_down_quit_key_does_not_confirm_by_itself() {
    let (_t, mut app) = fixture();
    app.handle_key(key(KeyCode::F(10), KeyEventKind::Press));
    app.handle_key(key(KeyCode::F(10), KeyEventKind::Repeat));
    app.handle_key(key(KeyCode::F(10), KeyEventKind::Repeat));
    assert!(app.running && asked(&app).is_some());
    // a Repeat is not an answer, Release is ignored as everywhere
    app.handle_key(key(KeyCode::F(10), KeyEventKind::Release));
    assert!(app.running);
}

#[test]
fn other_keys_leave_the_question_open() {
    let (_t, mut app) = fixture();
    hit(&mut app, F10);
    press(&mut app, KeyCode::Char('x'));
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::F(5));
    assert!(app.running && asked(&app).is_some());
    assert_eq!(app.panels[0].cursor, 0, "the panel does not move behind it");
}

#[test]
fn quitting_from_the_trash_view_asks_too() {
    let (_t, mut app) = fixture();
    app.trash_views[0] = Some(TrashView::new(app.panels[0].cwd.clone()));
    hit(&mut app, SHIFT_F10);
    assert!(app.running);
    assert_eq!(asked(&app).map(|a| a.0), Some(false));
    hit(&mut app, SHIFT_F10);
    assert!(!app.running && !app.cd_on_exit);
    let (_t, mut app) = fixture();
    app.trash_views[0] = Some(TrashView::new(app.panels[0].cwd.clone()));
    hit(&mut app, Q);
    press(&mut app, KeyCode::Esc);
    assert!(
        app.running && app.trash_views[0].is_some(),
        "back in the trash"
    );
}

#[test]
fn the_question_is_drawn_over_the_panels() {
    let (_t, mut app) = fixture();
    hit(&mut app, F10);
    let text = draw_text(&mut app, 80, 24);
    assert!(text.contains("hdir를 끝낼까요?"), "{text}");
    assert!(text.contains("Enter: Yes"), "{text}");
}

#[test]
fn the_text_comes_in_english_too() {
    crate::i18n::with_lang(crate::i18n::Lang::En, || {
        let (_t, mut app) = fixture();
        let _task = running_task(&mut app);
        app.give_up_on_jobs();
        hit(&mut app, F10);
        let (_, danger, text) = asked(&app).unwrap();
        assert!(danger);
        assert!(text.contains("End hdir by force?"), "{text}");
        assert!(text.contains("background task"), "{text}");
    });
}

#[test]
fn a_running_job_makes_it_a_danger_question_that_says_so() {
    let (_t, mut app) = fixture();
    let _dir = running_job(&mut app);
    app.give_up_on_jobs();
    hit(&mut app, F10);
    let (_, danger, text) = asked(&app).unwrap();
    assert!(danger, "{text}");
    assert!(text.contains("파일 작업"), "{text}");
    assert!(text.contains("취소") && text.contains("5초"), "{text}");
    assert!(
        !text.contains("업로드") && !text.contains("백그라운드"),
        "{text}"
    );
}

#[test]
fn a_running_background_task_makes_it_a_danger_question_that_says_so() {
    let (_t, mut app) = fixture();
    let _tx = running_task(&mut app);
    app.give_up_on_jobs();
    hit(&mut app, Q);
    let (_, danger, text) = asked(&app).unwrap();
    assert!(danger, "{text}");
    assert!(text.contains("백그라운드 작업"), "{text}");
    assert!(
        !text.contains("파일 작업") && !text.contains("업로드"),
        "{text}"
    );
}

#[test]
fn edited_remote_files_still_uploading_are_named_with_what_quit_does() {
    let (_t, mut app) = fixture();
    let _tx = running_upload(&mut app);
    app.give_up_on_jobs();
    hit(&mut app, F10);
    let (_, danger, text) = asked(&app).unwrap();
    assert!(danger, "{text}");
    assert!(text.contains("올리는 중"), "{text}");
    // finish_uploads: waits (startup::finish gives it 120 s) and keeps
    // the edited copy of what did not arrive
    assert!(text.contains("10초"), "{text}");
    assert!(text.contains("복사본"), "{text}");
    assert!(
        !text.contains("파일 작업") && !text.contains("백그라운드"),
        "{text}"
    );
}

#[test]
fn everything_running_is_listed() {
    let (_t, mut app) = fixture();
    let _dir = running_job(&mut app);
    let _tx = running_task(&mut app);
    let _up = running_upload(&mut app);
    app.give_up_on_jobs();
    hit(&mut app, F10);
    let (_, danger, text) = asked(&app).unwrap();
    assert!(danger);
    for want in ["파일 작업", "백그라운드 작업", "올리는 중"] {
        assert!(text.contains(want), "{want}: {text}");
    }
}

#[test]
fn sub_screens_close_with_q_and_esc_without_asking() {
    for close in [KeyCode::Char('q'), KeyCode::Esc] {
        let (_t, mut app) = fixture();
        press(&mut app, KeyCode::F(1));
        assert!(app.screen.is_some());
        // `q` is a search letter in the help box; Esc closes it
        press(&mut app, KeyCode::Esc);
        assert!(
            app.screen.is_none() && app.dialog.is_none() && app.running,
            "help {close:?}"
        );

        open_view(&mut app, "f.txt");
        settle_view(&mut app);
        press(&mut app, close);
        assert!(
            app.viewer.is_none() && app.dialog.is_none() && app.running,
            "viewer {close:?}"
        );
    }
    let (_t, mut app) = fixture();
    alt_f10(&mut app);
    assert!(app.tree.is_some());
    press(&mut app, KeyCode::Esc);
    assert!(
        app.tree.is_none() && app.dialog.is_none() && app.running,
        "tree"
    );
}

#[test]
fn confirm_quit_off_quits_at_once_with_every_key() {
    for (k, cd) in [
        (F10, true),
        (Q, true),
        (ALT_0, true),
        (SHIFT_F10, false),
        (CTRL_X, false),
    ] {
        let (_t, mut app) = configured("confirm_quit = false\n", Some("truecolor"));
        hit(&mut app, k);
        assert!(!app.running && app.dialog.is_none(), "{k:?}");
        assert_eq!(app.cd_on_exit, cd, "{k:?}");
    }
    let (_t, mut app) = configured("confirm_quit = false\n", Some("truecolor"));
    app.trash_views[0] = Some(TrashView::new(app.panels[0].cwd.clone()));
    hit(&mut app, SHIFT_F10);
    assert!(!app.running && !app.cd_on_exit, "trash view too");
}

#[test]
fn a_reload_changes_whether_it_asks() {
    let (_t, mut app) = fixture();
    let cfg = config_with("confirm_quit = false\n");
    app.configure(Some(cfg.path().to_path_buf()), Some("truecolor"));
    assert!(!app.settings.confirm_quit);
    fs::write(cfg.path().join("config.toml"), "# default\n").unwrap();
    app.reload_config();
    settle_task(&mut app);
    assert!(app.settings.confirm_quit);
    hit(&mut app, F10);
    assert!(app.running && asked(&app).is_some());
}

#[test]
fn dev_mode_asks_too() {
    let (_t, mut app) = fixture();
    app.set_mode(Mode::Dev);
    hit(&mut app, F10);
    assert!(app.running && asked(&app).is_some());
}

// ---- the window's close button ----

#[test]
fn a_close_request_asks_and_a_second_one_quits() {
    let (_t, mut app) = fixture();
    app.request_quit();
    assert!(app.running);
    assert!(asked(&app).is_some());
    app.request_quit();
    assert!(!app.running, "the question is showing: close again = yes");
}

#[test]
fn a_close_request_answers_like_the_keys() {
    let (_t, mut app) = fixture();
    app.request_quit();
    press(&mut app, KeyCode::Esc);
    assert!(app.running && app.dialog.is_none());
    app.request_quit();
    press(&mut app, KeyCode::Enter);
    assert!(!app.running);
    // F10 on a question the close button opened confirms too
    let (_t, mut app) = fixture();
    app.request_quit();
    hit(&mut app, SHIFT_F10);
    assert!(!app.running && !app.cd_on_exit);
}

#[test]
fn a_close_request_does_not_change_the_cd_choice() {
    let (_t, mut app) = fixture();
    app.cd_on_exit = false;
    app.request_quit();
    app.request_quit();
    assert!(!app.running && !app.cd_on_exit);
    let (_t, mut app) = fixture();
    app.request_quit();
    app.request_quit();
    assert!(!app.running && app.cd_on_exit, "default: follow the panel");
}

#[test]
fn a_close_request_with_confirm_quit_off_quits_at_once() {
    let (_t, mut app) = configured("confirm_quit = false\n", Some("truecolor"));
    app.request_quit();
    assert!(!app.running && app.dialog.is_none());
    // an open input does not hold it up either
    let (_t, mut app) = configured("confirm_quit = false\n", Some("truecolor"));
    press(&mut app, KeyCode::F(7));
    app.request_quit();
    assert!(!app.running);
}

#[test]
fn what_only_a_terminal_can_do_is_dropped_with_the_reason() {
    let (_t, mut app) = fixture();
    app.osc_out.push_back(b"x".to_vec());
    assert!(app.drop_osc52("no terminal"));
    assert!(app.take_osc52().is_none());
    assert_eq!(app.status.as_deref(), Some("no terminal"));
}

#[test]
fn a_close_request_in_the_viewer_asks_on_top_and_keeps_the_viewer() {
    let (_t, mut app) = fixture();
    open_view(&mut app, "f.txt");
    settle_view(&mut app);
    app.request_quit();
    assert!(app.running && asked(&app).is_some());
    assert!(app.viewer.is_some());
    press(&mut app, KeyCode::Esc);
    assert!(app.viewer.is_some() && app.running, "back to the viewer");
    app.request_quit();
    press(&mut app, KeyCode::Enter);
    assert!(!app.running);
}

#[test]
fn a_close_request_never_replaces_another_dialog() {
    let (_t, mut app) = fixture();
    press(&mut app, KeyCode::F(7)); // the new-folder input
    for c in "새 폴더".chars() {
        press(&mut app, KeyCode::Char(c));
    }
    let before = app.dialog.clone();
    assert!(matches!(before, Some((_, PendingAction::Mkdir { .. }))));
    app.request_quit();
    assert!(app.running);
    assert_eq!(app.dialog, before, "what was typed is still there");
    assert!(app.status.is_some(), "the user is told why nothing closed");
    // keys still go to that dialog
    press(&mut app, KeyCode::Esc);
    assert!(app.dialog.is_none() && app.running);
}

#[test]
fn closing_twice_in_a_row_gets_out_of_another_dialog() {
    let (_t, mut app) = fixture();
    press(&mut app, KeyCode::F(7));
    app.request_quit();
    assert!(app.running);
    app.request_quit();
    assert!(!app.running, "a window that cannot be closed is a trap");
}

#[test]
fn a_key_between_two_close_requests_starts_over() {
    let (_t, mut app) = fixture();
    press(&mut app, KeyCode::F(7));
    app.request_quit();
    press(&mut app, KeyCode::Char('x'));
    app.request_quit();
    assert!(app.running, "not two in a row");
    app.request_quit();
    assert!(!app.running);
}

#[test]
fn a_close_request_during_a_conflict_question_is_not_lost_and_not_answered() {
    let (_t, mut app) = fixture();
    let _dir = running_job(&mut app);
    app.give_up_on_jobs();
    app.dialog = Some((conflict_dialog(Path::new("x"), ""), PendingAction::Conflict));
    app.request_quit();
    assert!(matches!(app.dialog, Some((_, PendingAction::Conflict))));
    assert!(app.running);
    // the job is not cut off unasked: the red quit question comes in
    // its place, and only its button ends by force
    app.request_quit();
    assert!(app.running);
    assert!(matches!(app.dialog, Some((_, PendingAction::Quit { .. }))));
    // nor does a third close end by force
    app.request_quit();
    assert!(app.running);
    end_by_force(&mut app);
    assert!(!app.running);
}

#[test]
fn a_close_request_with_the_command_line_open_can_still_close() {
    let (_t, mut app) = fixture();
    app.set_mode(Mode::Dev);
    press(&mut app, KeyCode::Char(':'));
    assert!(app.cmdline.is_some());
    app.request_quit();
    assert!(app.running && app.cmdline.is_some(), "typed text stays");
    app.request_quit();
    assert!(!app.running);
}

#[test]
fn the_first_tick_back_takes_only_the_latest_progress_and_the_question() {
    thread_local! {
        static BASE: Instant = Instant::now();
        static MS: std::cell::Cell<u64> = const { std::cell::Cell::new(36_000_000) };
    }
    fn mono() -> Instant {
        BASE.with(|b| *b) + Duration::from_millis(MS.with(|m| m.get()))
    }
    let (_t, mut app) = fixture();
    app.mono = mono;
    app.mono_epoch = BASE.with(|b| *b);
    app.ask_idle = Some(Duration::from_secs(1));
    app.job = Some(job_of(JobHandle::spawn_scripted(|w| {
        w.started(crate::fs_ops::Totals {
            files: 1,
            bytes: 100_000,
        });
        for _ in 0..100_000 {
            w.on_progress(1, std::path::Path::new("big"));
        }
        w.on_conflict(std::path::Path::new("there already"));
        OpReport::failed("boom")
    })));
    // the terminal is away: the worker goes on, nothing ticks
    let start = Instant::now();
    while !app.job.as_ref().unwrap().handle.has_asked() {
        assert!(start.elapsed() < Duration::from_secs(30), "no question");
        std::thread::sleep(Duration::from_millis(2));
    }
    let queued = app.job.as_ref().unwrap().handle.queued();
    let back = Instant::now();
    app.tick();
    eprintln!(
        "HDIR-356 first tick back: {queued} events, {:?}",
        back.elapsed()
    );
    assert_eq!(queued, 3, "events wait");
    let job = app.job.as_ref().unwrap();
    assert_eq!(job.view.bytes_done, 100_000);
    assert_eq!(job.handle.queued(), 0);
    MS.with(|m| m.set(m.get() + 1000));
    app.tick();
    assert!(matches!(app.dialog, Some((_, PendingAction::Conflict))));
    app.job.as_ref().unwrap().handle.cancel();
    while !app.job.as_ref().unwrap().handle.is_finished() {
        assert!(start.elapsed() < Duration::from_secs(30), "not over");
        std::thread::sleep(Duration::from_millis(2));
    }
    app.tick();
    assert!(app.job.is_none() && app.dialog.is_none());
    assert!(app.status.as_deref().is_some_and(|s| s.contains("boom")));
}

#[test]
fn a_quit_question_stops_a_job_conflict_dialog_from_replacing_it() {
    let (_t, mut app) = fixture();
    let _dir = blocked_job(&mut app);
    app.give_up_on_jobs();
    hit(&mut app, F10);
    assert!(asked(&app).is_some());
    // the worker asks while the question is open: tick_job holds it back
    tick_until(&mut app, "no conflict event", |a| {
        a.pending_conflict.is_some()
    });
    assert!(asked(&app).is_some(), "the question is still the one shown");
    press(&mut app, KeyCode::Esc);
    // the job question does not jump out over the panel by itself
    // (HDIR-174): it waits and opens from the job list
    assert!(app.dialog.is_none() && app.pending_conflict.is_some());
    app.job.as_ref().unwrap().handle.cancel();
}

// ---- the second quit key ----

#[test]
fn the_second_key_is_looked_up_where_the_question_was_opened_from() {
    let (_t, mut app) = configured(
        "[keys.bind]\nquit = [\"Ctrl+W\"]\n[keys.trash]\nquit = [\"Ctrl+E\"]\n",
        Some("truecolor"),
    );
    let ctrl = |c| (KeyCode::Char(c), KeyModifiers::CONTROL);
    // the trash view: its own table counts, the panel's does not
    app.trash_views[0] = Some(TrashView::new(app.panels[0].cwd.clone()));
    hit(&mut app, ctrl('e'));
    assert!(asked(&app).is_some());
    hit(&mut app, ctrl('w'));
    assert!(
        app.running,
        "Ctrl+W is the panel's quit key, not the trash's"
    );
    hit(&mut app, ctrl('e'));
    assert!(!app.running);
    // and the panel: the trash table does not count there
    let (_t, mut app) = configured(
        "[keys.bind]\nquit = [\"Ctrl+W\"]\n[keys.trash]\nquit = [\"Ctrl+E\"]\n",
        Some("truecolor"),
    );
    hit(&mut app, ctrl('w'));
    assert!(asked(&app).is_some());
    hit(&mut app, ctrl('e'));
    assert!(app.running, "Ctrl+E is only the trash view's");
    hit(&mut app, ctrl('w'));
    assert!(!app.running);
}

#[test]
fn yes_no_enter_esc_only_keep_their_meaning_without_ctrl_or_alt() {
    for k in [
        (KeyCode::Char('n'), KeyModifiers::CONTROL),
        (KeyCode::Char('y'), KeyModifiers::ALT),
        (KeyCode::Enter, KeyModifiers::CONTROL),
    ] {
        let name = match k.0 {
            KeyCode::Char(c) => c.to_string(),
            _ => "Enter".into(),
        };
        let mods = if k.1 == KeyModifiers::ALT {
            "Alt"
        } else {
            "Ctrl"
        };
        let (_t, mut app) = configured(
            &format!("[keys.bind]\nquit = [\"{mods}+{name}\"]\n"),
            Some("truecolor"),
        );
        hit(&mut app, SHIFT_F10);
        assert!(asked(&app).is_some());
        hit(&mut app, k);
        assert!(!app.running, "{k:?} is a quit key and answers yes");
        assert!(app.cd_on_exit, "its own cd choice wins");
    }
}

#[test]
fn a_quit_key_that_is_enter_esc_y_or_n_can_still_confirm_and_cancel() {
    // (key bound to quit, key that confirms, key that cancels)
    let cases = [
        ("Enter", KeyCode::Enter, KeyCode::Esc),
        ("Esc", KeyCode::Enter, KeyCode::Esc),
        ("y", KeyCode::Char('y'), KeyCode::Esc),
        ("n", KeyCode::Enter, KeyCode::Char('n')),
    ];
    for (bound, yes, no) in cases {
        let open = match bound {
            "Enter" => KeyCode::Enter,
            "Esc" => KeyCode::Esc,
            c => KeyCode::Char(c.chars().next().unwrap()),
        };
        for confirm in [true, false] {
            let (_t, mut app) = configured(
                &format!("[keys.bind]\nquit = [\"{bound}\"]\n"),
                Some("truecolor"),
            );
            press(&mut app, open);
            assert!(asked(&app).is_some(), "{bound}: opens");
            press(&mut app, if confirm { yes } else { no });
            if confirm {
                assert!(!app.running, "{bound}: {yes:?} confirms");
            } else {
                assert!(
                    app.running && app.dialog.is_none(),
                    "{bound}: {no:?} cancels"
                );
            }
        }
    }
}

#[test]
fn the_users_dialog_cancel_key_wins_over_a_quit_key() {
    let (_t, mut app) = configured("[keys.dialog]\ncancel = [\"F10\"]\n", Some("truecolor"));
    hit(&mut app, F10);
    assert!(asked(&app).is_some());
    hit(&mut app, F10);
    assert!(app.running && app.dialog.is_none(), "F10 cancels here");
    // a quit key that is not a cancel key still confirms
    hit(&mut app, F10);
    hit(&mut app, Q);
    assert!(!app.running);
}

// ---- what runs while the question is open ----

#[test]
fn the_text_follows_what_starts_and_ends_while_the_question_is_open() {
    let (_t, mut app) = fixture();
    hit(&mut app, SHIFT_F10);
    assert!(!asked(&app).unwrap().1, "nothing runs yet");
    // a task starts
    let tx = running_task(&mut app);
    app.give_up_on_jobs();
    app.tick();
    let (cd, danger, text) = asked(&app).unwrap();
    assert!(danger && !cd && text.contains("백그라운드"), "{text}");
    // an upload starts
    let up = running_upload(&mut app);
    app.give_up_on_jobs();
    app.tick();
    assert!(asked(&app).unwrap().2.contains("올리는 중"));
    // the task ends
    drop(tx);
    app.tick();
    let text = asked(&app).unwrap().2;
    assert!(
        !text.contains("백그라운드") && text.contains("올리는 중"),
        "{text}"
    );
    // the upload ends
    up.send(UploadDone {
        result: Ok(()),
        unchanged: true,
        kept: None,
    })
    .ok();
    tick_until(&mut app, "upload never ended", |a| !a.has_uploads());
    let (cd, danger, text) = asked(&app).unwrap();
    assert!(!danger && !cd, "Shift+F10 stays a quit without cd: {text}");
    assert!(!text.contains("올리는 중"), "{text}");
    // still the same question: Enter quits without cd
    press(&mut app, KeyCode::Enter);
    assert!(!app.running && !app.cd_on_exit);
}

#[test]
fn a_job_starting_and_ending_changes_the_open_question() {
    let (_t, mut app) = fixture();
    hit(&mut app, F10);
    let dir = blocked_job(&mut app);
    app.give_up_on_jobs();
    tick_until(&mut app, "no conflict event", |a| {
        a.pending_conflict.is_some()
    });
    let (cd, danger, text) = asked(&app).unwrap();
    assert!(danger && cd && text.contains("파일 작업"), "{text}");
    // it ends (cancelled from outside), and the question follows
    app.job.as_ref().unwrap().handle.cancel();
    tick_until(&mut app, "job never ended", |a| a.job.is_none());
    let (cd, danger, text) = asked(&app).unwrap();
    assert!(!danger && cd && !text.contains("파일 작업"), "{text}");
    assert_eq!(
        fs::read_to_string(dir.path().join("dst/a b.txt")).unwrap(),
        "OLD"
    );
}

#[test]
fn only_tasks_that_change_something_make_it_red() {
    let kinds: [(BgKind, bool); 7] = [
        (BgKind::Undo, true),
        (BgKind::TrashPurge { panel: 0 }, true),
        (BgKind::TrashRestore { panel: 0 }, true),
        (BgKind::Trash, true),
        (BgKind::OpenOsTrash, false),
        (BgKind::ConfigReload, false),
        (BgKind::TrashList { panel: 0 }, false),
    ];
    for (kind, red) in kinds {
        let (_t, mut app) = fixture();
        let _tx = running_task_of(&mut app, kind);
        app.give_up_on_jobs();
        hit(&mut app, F10);
        let (_, danger, text) = asked(&app).unwrap();
        assert_eq!(danger, red, "{text}");
        // emptying the trash gets its own line, naming the delete
        let named = text.contains("백그라운드") || text.contains("휴지통 비우기");
        assert_eq!(named, red, "{text}");
    }
}

#[test]
fn the_warning_texts_say_that_the_job_is_cancelled_and_waited_for() {
    let (_t, mut app) = fixture();
    let _dir = running_job(&mut app);
    app.give_up_on_jobs();
    hit(&mut app, F10);
    let text = asked(&app).unwrap().2;
    assert!(text.contains("취소") && text.contains("5초"), "{text}");
    assert!(text.contains("서버"), "a server move goes on there: {text}");
    assert!(!text.contains("중간에 멈추"), "{text}");
    crate::i18n::with_lang(crate::i18n::Lang::En, || {
        let (_t, mut app) = fixture();
        let _dir = running_job(&mut app);
        app.give_up_on_jobs();
        hit(&mut app, F10);
        let text = asked(&app).unwrap().2;
        assert!(
            text.contains("cancels") && text.contains("5 seconds"),
            "{text}"
        );
        assert!(text.contains("server"), "{text}");
    });
}

/// The question's box on a `w` x `h` screen: its text without spaces,
/// and whether its hint line is inside the screen.
fn question_box(app: &mut App, w: u16, h: u16) -> (String, bool) {
    let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
    t.draw(|f| app.draw(f)).unwrap();
    let buf = t.backend().buffer().clone();
    let cell = |x: u16, y: u16| buf[(x, y)].symbol().to_string();
    let (mut x0, mut y0) = (None, None);
    for y in 0..h {
        for x in 0..w.saturating_sub(3) {
            if cell(x, y) == "┌" && cell(x + 2, y) != "─" && cell(x + 2, y) != " " {
                (x0, y0) = (Some(x), Some(y));
            }
        }
    }
    let (x0, y0) = (x0.expect("the box"), y0.unwrap());
    let mut x1 = x0 + 1;
    while cell(x1, y0) != "┐" {
        x1 += 1;
    }
    let mut body = String::new();
    let mut y = y0 + 1;
    while cell(x0, y) != "└" {
        for x in x0 + 1..x1 {
            let c = cell(x, y);
            if c != " " {
                body.push_str(&c);
            }
        }
        y += 1;
    }
    (body.clone(), body.contains("Enter:Yes"))
}

#[test]
fn the_job_and_upload_warnings_fit_the_screen_in_both_languages() {
    use crate::i18n::{Lang, with_lang};
    for lang in [Lang::Ko, Lang::En] {
        with_lang(lang, || {
            for (w, h) in [(80u16, 24u16), (60, 24), (40, 24), (30, 24)] {
                for upload in [false, true] {
                    let (_t, mut app) = fixture();
                    let _dir = (!upload).then(|| running_job(&mut app));
                    let _tx = upload.then(|| running_upload(&mut app));
                    app.give_up_on_jobs();
                    hit(&mut app, F10);
                    // its lines are wrapped for the screen it is on
                    question_box(&mut app, w, h);
                    app.tick();
                    let text = asked(&app).unwrap().2;
                    let (body, _) = question_box(&mut app, w, h);
                    let hint = body.contains("Esc");
                    assert!(hint, "{lang:?} {w}x{h}: no hint\n{body}");
                    for line in text.lines() {
                        let want: String = line.chars().filter(|c| *c != ' ').collect();
                        assert!(
                            body.contains(&want),
                            "{lang:?} {w}x{h} upload={upload}: cut off: {want}\n{body}"
                        );
                    }
                }
            }
        });
    }
}

// ---- queued work that takes over the terminal waits ----

#[test]
fn queued_terminal_work_waits_until_the_question_is_answered() {
    let (_t, mut app) = fixture();
    app.pending_edit = Some(EditJob {
        argv: vec!["ed".into()],
        panel: 0,
        name: "f.txt".into(),
        listed: true,
        config: None,
    });
    app.pending_shell = Some(ShellJob {
        cmd: Some("ls".into()),
        cwd: PathBuf::from("."),
        session: None,
    });
    assert!(app.has_pending_edit() && app.has_pending_shell());
    hit(&mut app, F10);
    assert!(!app.has_pending_edit() && !app.has_pending_shell(), "held");
    press(&mut app, KeyCode::Esc);
    assert!(
        app.has_pending_edit() && app.has_pending_shell(),
        "released"
    );
}

// ---- quitting ends the job cleanly ----

#[test]
fn a_confirmed_quit_cancels_the_job_and_frees_a_worker_stuck_on_a_question() {
    let (_t, mut app) = fixture();
    hit(&mut app, F10);
    let dir = blocked_job(&mut app);
    app.give_up_on_jobs();
    tick_until(&mut app, "no conflict event", |a| {
        a.pending_conflict.is_some()
    });
    end_by_force(&mut app);
    assert!(!app.running);
    assert!(app.job.as_ref().unwrap().cancelling, "cancel was requested");
    assert!(
        app.quit_job(Duration::from_secs(30), &mut Vec::new()),
        "the worker ended"
    );
    assert!(app.job.as_ref().unwrap().handle.is_finished());
    assert_eq!(
        fs::read_to_string(dir.path().join("dst/a b.txt")).unwrap(),
        "OLD"
    );
}

#[test]
fn the_wait_for_the_job_is_bounded_and_nothing_is_left_behind() {
    let (_t, mut app) = fixture();
    let t = tempfile::tempdir().unwrap();
    let (src, dst) = (t.path().join("s"), t.path().join("d"));
    fs::create_dir(&src).unwrap();
    fs::create_dir(&dst).unwrap();
    fs::write(src.join("big 한글.bin"), vec![7u8; 3 << 20]).unwrap();
    let (tx, rx) = mpsc::channel::<()>();
    let (reached_tx, reached_rx) = mpsc::channel::<()>();
    let rx = std::sync::Mutex::new(rx);
    let hook: crate::job::ChunkHook = Arc::new(move |_| {
        let _ = reached_tx.send(());
        let _ = rx.lock().unwrap().recv();
    });
    let handle = JobHandle::spawn_with(
        JobSpec {
            kind: JobKind::Copy,
            sources: vec![src.join("big 한글.bin")],
            dest_dir: dst.clone(),
        },
        Some(hook),
    );
    app.job = Some(job_of(handle));
    // the worker is inside the copy (a first chunk is written)
    reached_rx.recv_timeout(Duration::from_secs(30)).unwrap();
    hit(&mut app, F10);
    press(&mut app, KeyCode::Enter);
    let start = Instant::now();
    let mut out = Vec::new();
    assert!(
        !app.quit_job(Duration::from_millis(60), &mut out),
        "still busy"
    );
    let said = String::from_utf8(out).unwrap();
    assert!(said.starts_with("hdir: ") && said.contains("1초"), "{said}");
    assert!(
        said.lines().count() >= 2,
        "waiting, then still running: {said}"
    );
    assert!(start.elapsed() >= Duration::from_millis(60));
    assert!(start.elapsed() < Duration::from_secs(4), "bounded");
    drop(tx); // the worker may go on: it sees the cancel
    assert!(app.quit_job(Duration::from_secs(30), &mut Vec::new()));
    let left: Vec<String> = fs::read_dir(&dst)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(left.is_empty(), "a cancelled copy leaves nothing: {left:?}");
}

#[test]
fn quit_job_with_no_job_returns_at_once() {
    let (_t, mut app) = fixture();
    assert!(app.quit_job(Duration::from_secs(30), &mut Vec::new()));
}

#[test]
fn quit_job_prints_how_the_job_ended_when_it_went_wrong() {
    let (_t, mut app) = fixture();
    let t = tempfile::tempdir().unwrap();
    let handle = JobHandle::spawn(JobSpec {
        kind: JobKind::Copy,
        sources: vec![t.path().join("no such 한글 'file'")],
        dest_dir: t.path().to_path_buf(),
    });
    while !handle.is_finished() {
        std::thread::sleep(Duration::from_millis(2));
    }
    app.job = Some(job_of(handle));
    let mut out = Vec::new();
    assert!(!app.quit_job(Duration::from_secs(5), &mut out), "not clean");
    let said = String::from_utf8(out).unwrap();
    assert!(said.starts_with("hdir: "), "{said}");
    assert!(said.contains("파일 작업 오류"), "says what failed: {said}");
}

#[test]
fn a_tick_after_the_quit_leaves_the_jobs_report_for_quit_job() {
    // the main loop ticks once more in the pass that ends it
    let (_t, mut app) = fixture();
    let t = tempfile::tempdir().unwrap();
    let handle = JobHandle::spawn(JobSpec {
        kind: JobKind::Copy,
        sources: vec![t.path().join("no such file")],
        dest_dir: t.path().to_path_buf(),
    });
    while !handle.is_finished() {
        std::thread::sleep(Duration::from_millis(2));
    }
    app.job = Some(job_of(handle));
    app.quit(Leaving::Cd);
    app.tick();
    let mut out = Vec::new();
    assert!(!app.quit_job(Duration::from_secs(5), &mut out));
    let said = String::from_utf8(out).unwrap();
    assert!(said.contains("파일 작업 오류"), "{said:?}");
}

#[test]
fn the_jobs_report_is_safe_to_print_and_a_note_is_no_failure() {
    let report = |outcome, warnings: &[&str]| OpReport {
        outcome,
        warnings: warnings.iter().map(|w| (*w).to_string()).collect(),
        ..OpReport::failed("")
    };
    let (lines, clean) = quit_report(
        &report(
            OpOutcome::Failed("\u{1b}]0;x\u{7}a\nhdir: b".into()),
            &["n\u{1b}[31m"],
        ),
        JobKind::Copy,
    );
    assert!(!clean);
    assert_eq!(lines, ["파일 작업 오류: ?]0;x?a?hdir: b", "n?[31m"]);
    let (lines, clean) = quit_report(&report(OpOutcome::Cancelled, &["note"]), JobKind::Copy);
    assert!(clean, "a cancelled job with a harmless note is no error");
    assert_eq!(lines, ["note"]);
}

#[test]
fn a_move_that_left_items_behind_is_no_clean_end() {
    let report = |outcome| OpReport {
        outcome,
        partial: 1,
        ..OpReport::failed("")
    };
    for outcome in [OpOutcome::Done, OpOutcome::Cancelled] {
        let (_, clean) = quit_report(&report(outcome), JobKind::Move);
        assert!(!clean);
    }
}

#[test]
fn quit_job_is_silent_when_the_job_is_already_over_and_fine() {
    let (_t, mut app) = fixture();
    let _dir = running_job(&mut app);
    while !app.job.as_ref().unwrap().handle.is_finished() {
        std::thread::sleep(Duration::from_millis(2));
    }
    let mut out = Vec::new();
    assert!(app.quit_job(Duration::from_secs(30), &mut out));
    assert!(out.is_empty(), "{:?}", String::from_utf8_lossy(&out));
}

#[test]
fn a_name_with_a_newline_or_escape_cannot_fake_a_line_at_exit() {
    let (_t, mut app) = fixture();
    let _tx = running_upload(&mut app);
    app.uploads[0].name = "a\n  원격 대상: evil\u{1b}[2J".into();
    let mut out = Vec::new();
    assert!(!app.quit_uploads(Duration::from_millis(10), &mut || None, &mut out));
    let said = String::from_utf8(out).unwrap();
    assert!(
        !said.chars().any(|c| c.is_control() && c != '\n'),
        "{said:?}"
    );
    let starts = |what: &str| {
        said.lines()
            .filter(|l| l.trim_start().starts_with(what))
            .count()
    };
    assert_eq!(starts("원격 대상:"), 1, "{said:?}");
    assert_eq!(starts("편집한 복사본:"), 1, "{said:?}");
}

#[test]
fn every_line_of_a_note_is_made_safe_the_first_too() {
    let (_t, mut app) = fixture();
    app.failed_copies
        .push("업로드 실패: \u{1b}[31mred\u{7}\n  원격 대상: \u{1b}]0;x".into());
    let mut out = Vec::new();
    assert!(!app.quit_uploads(Duration::from_millis(10), &mut || None, &mut out));
    let said = String::from_utf8(out).unwrap();
    assert!(
        !said.chars().any(|c| c.is_control() && c != '\n'),
        "{said:?}"
    );
    assert!(said.starts_with("hdir: 업로드 실패: ?[31mred?"), "{said:?}");
}

#[test]
fn quit_uploads_says_it_waits_before_it_does() {
    let (_t, mut app) = fixture();
    let _tx = running_upload(&mut app);
    let mut out = Vec::new();
    assert!(!app.quit_uploads(Duration::from_millis(30), &mut || None, &mut out));
    let said = String::from_utf8(out).unwrap();
    let first = said.lines().next().unwrap();
    assert!(
        first.starts_with("hdir: ") && !first.contains("a b.txt"),
        "the announcement comes before the notes: {said}"
    );
    // nothing running: nothing to announce
    let (_t, mut app) = fixture();
    let mut out = Vec::new();
    assert!(app.quit_uploads(Duration::from_millis(30), &mut || None, &mut out));
    assert!(out.is_empty());
}

// ---- held terminal work after the answer ----

fn queue_terminal_work(app: &mut App) {
    app.pending_edit = Some(EditJob {
        argv: vec!["ed".into()],
        panel: 0,
        name: "f.txt".into(),
        listed: true,
        config: None,
    });
    app.pending_shell = Some(ShellJob {
        cmd: Some("ls".into()),
        cwd: PathBuf::from("."),
        session: None,
    });
    app.pending_run = Some(RunJob {
        plan: Vec::<OsString>::new().into(),
        cwd: PathBuf::from("."),
        mode: assoc::RunMode::Wait,
        panel: 0,
        key: "f.txt".into(),
        name: "f.txt".into(),
        label: "x".into(),
        temp: None,
    });
    let session = crate::testutil::session(crate::testutil::FakeCmd::new(|_| {
        crate::testutil::fail(1, "")
    }));
    app.pending_master.push_back(ConnectJob {
        cancel: Default::default(),
        unshared: None,
        socket: None,
        idx: 0,
        attempt: 0,
        kind: ConnectKind::Reconnect(session),
        target: SshTarget {
            host: "prod-web".into(),
            port: None,
            control_path: PathBuf::new(),
        },
    });
}

fn queued(app: &App) -> [bool; 4] {
    [
        app.has_pending_edit(),
        app.has_pending_shell(),
        app.has_pending_run(),
        app.has_pending_master(),
    ]
}

#[test]
fn held_terminal_work_runs_only_when_the_quit_is_cancelled() {
    // the main loop runs queued work after the key that stopped the app
    type Answer = fn(&mut App);
    let answers: [(&str, Answer); 4] = [
        ("Enter", |a| press(a, KeyCode::Enter)),
        ("y", |a| press(a, KeyCode::Char('y'))),
        ("second quit key", |a| hit(a, F10)),
        ("second key without cd", |a| hit(a, SHIFT_F10)),
    ];
    for (name, answer) in answers {
        let (_t, mut app) = fixture();
        queue_terminal_work(&mut app);
        assert_eq!(queued(&app), [true; 4]);
        hit(&mut app, F10);
        assert_eq!(queued(&app), [false; 4], "held");
        answer(&mut app);
        assert!(!app.running, "{name}");
        assert_eq!(
            queued(&app),
            [false; 4],
            "{name}: nothing runs after a quit"
        );
    }
    // no question: the same
    let (_t, mut app) = configured("confirm_quit = false\n", Some("truecolor"));
    queue_terminal_work(&mut app);
    hit(&mut app, F10);
    assert!(!app.running);
    assert_eq!(queued(&app), [false; 4]);
    // cancelled: it all goes on
    for no in [KeyCode::Esc, KeyCode::Char('n')] {
        let (_t, mut app) = fixture();
        queue_terminal_work(&mut app);
        hit(&mut app, F10);
        press(&mut app, no);
        assert!(app.running);
        assert_eq!(queued(&app), [true; 4], "{no:?}");
    }
}

#[test]
fn the_second_quit_key_uses_the_table_the_question_was_opened_from() {
    let cfg = "[keys.bind]\nquit = [\"Ctrl+W\"]\n[keys.trash]\nquit = [\"Ctrl+E\"]\n";
    let ctrl = |c| (KeyCode::Char(c), KeyModifiers::CONTROL);
    let (_t, mut app) = configured(cfg, Some("truecolor"));
    app.trash_views[0] = Some(TrashView::new(app.panels[0].cwd.clone()));
    hit(&mut app, ctrl('e'));
    assert!(asked(&app).is_some());
    // the view goes away under the question
    app.trash_views[0] = None;
    hit(&mut app, ctrl('w'));
    assert!(app.running, "the screen changed, the table did not");
    hit(&mut app, ctrl('e'));
    assert!(!app.running);
}

// ---- sub screens close without the question ----

#[test]
fn search_compare_folder_compare_menu_and_rename_close_without_asking() {
    let closed = |app: &App| {
        app.dialog.is_none()
            && app.running
            && app.search.is_none()
            && app.compare.is_none()
            && app.dircmp.is_none()
            && app.menu.is_none()
            && app.rename.is_none()
    };
    for key in [KeyCode::Esc, KeyCode::Char('q')] {
        // search (a running one is cancelled first, then closed)
        let (_t, mut app) = fixture();
        app.start_search("*".into(), String::new());
        assert!(app.search.is_some());
        tick_until(&mut app, "search", |a| {
            a.search.as_ref().is_none_or(|s| !s.running())
        });
        press(&mut app, KeyCode::Esc);
        assert!(closed(&app), "search");

        // file compare
        let (t, mut app) = fixture();
        fs::write(t.path().join("g.txt"), "y").unwrap();
        app.compare = Some(crate::compare_view::CompareView::spawn(
            t.path().join("f.txt"),
            t.path().join("g.txt"),
        ));
        press(&mut app, key);
        assert!(closed(&app), "compare {key:?}");

        // folder compare
        let (t, mut app) = fixture();
        app.dircmp = Some(crate::dircmp_view::DirCmpView::spawn(
            t.path().join("adir"),
            t.path().join("bdir"),
            crate::dircmp_fs::Options::default(),
        ));
        // a scan that still runs is stopped first
        tick_until(&mut app, "scan", |a| {
            a.dircmp.as_ref().is_none_or(|v| !v.running())
        });
        press(&mut app, key);
        assert!(closed(&app), "dircmp {key:?}");

        // menu
        let (_t, mut app) = fixture();
        press(&mut app, KeyCode::F(9));
        assert!(app.menu.is_some());
        press(&mut app, KeyCode::Esc);
        assert!(closed(&app), "menu");

        // multi rename form
        let (_t, mut app) = fixture();
        for _ in 0..3 {
            press(&mut app, KeyCode::Down);
        }
        app.open_multi_rename();
        assert!(app.rename.is_some(), "{:?}", app.status);
        press(&mut app, KeyCode::Esc);
        assert!(closed(&app), "rename");
    }
}
