//! An editor or a program that a worker's answer brings up (HDIR-285): like a
//! password prompt, it does not take the terminal from an open window.

#[cfg(unix)]
use super::ssh_panels::{
    edit_env, edit_with, env_with, launch_log, out, probe_answers, run_master_ok, scp_hook, submit,
    txt_rule, wait_uploads,
};
use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

#[cfg(unix)]
type Act = fn(&mut App);

#[cfg(unix)]
const WINDOWS: [(&str, Act); 3] = [
    ("command line", |a| press(a, KeyCode::Char(':'))),
    ("dialog", |a| press(a, KeyCode::F(7))),
    ("help", |a| press(a, KeyCode::F(1))),
];

#[cfg(unix)]
fn f4_then(app: &mut App, open: Act) {
    app.cd_wait = Duration::ZERO;
    press(app, KeyCode::F(4));
    let start = Instant::now();
    // the access probe, then the download: the window opens between them
    while !matches!(
        app.task.as_ref().map(|t| &t.kind),
        Some(BgKind::RemoteFetch { .. })
    ) {
        app.tick();
        assert!(start.elapsed() < Duration::from_secs(30), "no download");
        std::thread::sleep(Duration::from_millis(2));
    }
    open(app);
    wait_idle(app);
}

/// How often the typed input was thrown away.
fn discards(app: &mut App) -> Arc<AtomicUsize> {
    let n = Arc::new(AtomicUsize::new(0));
    let c = Arc::clone(&n);
    app.discard_input = Arc::new(move || {
        c.fetch_add(1, Ordering::SeqCst);
    });
    n
}

#[cfg(unix)]
#[test]
fn a_downloaded_file_does_not_open_the_editor_over_a_window() {
    for (what, open) in WINDOWS {
        let (_t, mut app, f) = edit_env();
        let ups = scp_hook(&f, "orig", out(0, ""));
        let seen = edit_with(&mut app, Some("edited"));
        let dropped = discards(&mut app);
        f4_then(&mut app, open);
        app.tick();
        assert!(!app.has_pending_edit(), "{what}");
        let note = app.status.clone().unwrap_or_default();
        assert!(
            note.contains("a.txt") && note.contains("편집기"),
            "{what}: {note}"
        );
        // said once
        app.status = None;
        app.tick();
        assert!(app.status.is_none(), "{what}: {:?}", app.status);
        press(&mut app, KeyCode::Esc);
        assert!(app.has_pending_edit(), "{what}: starts once it is closed");
        assert!(app.edit_is_late(), "{what}");
        app.run_edit(|f| {
            assert_eq!(dropped.load(Ordering::SeqCst), 0, "once hdir let go");
            Ok(f())
        });
        assert_eq!(dropped.load(Ordering::SeqCst), 1, "{what}");
        assert_eq!(seen.lock().unwrap().len(), 1, "{what}");
        wait_uploads(&mut app);
        assert_eq!(ups.lock().unwrap()[0].1, "edited", "{what}");
    }
}

#[test]
fn a_key_starts_a_local_editor_at_once_from_a_window_that_offers_it() {
    let (_t, mut app) = fixture();
    app.editor_vars = (None, Some("ed".into()));
    app.editor_runner = Arc::new(|_| Ok(()));
    let dropped = discards(&mut app);
    cursor_to(&mut app, "f.txt");
    press(&mut app, KeyCode::F(3));
    assert!(app.viewer.is_some());
    press(&mut app, KeyCode::F(4));
    assert!(app.has_pending_edit());
    assert!(!app.edit_is_late());
    app.run_edit(|f| Ok(f()));
    assert_eq!(dropped.load(Ordering::SeqCst), 0, "nothing typed is lost");
}

#[cfg(unix)]
#[test]
fn a_local_edit_goes_ahead_while_a_downloaded_one_waits() {
    let (_t, mut app, f) = edit_env();
    let ups = scp_hook(&f, "orig", out(0, ""));
    let seen = edit_with(&mut app, Some("edited"));
    let local = tempfile::tempdir().unwrap();
    let here = local.path().join("here 한글's.txt");
    fs::write(&here, "local").unwrap();
    f4_then(&mut app, |a| press(a, KeyCode::Char(':')));
    app.queue_edit(&here);
    assert!(app.has_pending_edit());
    assert!(!app.edit_is_late());
    app.run_edit(|f| Ok(f()));
    assert!(seen.lock().unwrap()[0].contains("here 한글's.txt|local"));
    assert!(app.uploads.is_empty(), "a local edit uploads nothing");
    assert!(!app.has_pending_edit(), "the other still waits");
    press(&mut app, KeyCode::Esc);
    assert!(app.has_pending_edit());
    app.run_edit(|f| Ok(f()));
    assert!(seen.lock().unwrap()[1].contains("/a.txt|orig"));
    wait_uploads(&mut app);
    assert_eq!(ups.lock().unwrap().len(), 1);
}

/// An editor on a downloaded copy, as a server's answer leaves it; returns
/// the copy. No server is needed, so these run on every platform.
fn plant_waiting_edit(app: &mut App) -> PathBuf {
    let dir = crate::temp_copy::folder("hdir-test-", &std::env::temp_dir()).unwrap();
    let local = dir.path().join("here 한글's.txt");
    fs::write(&local, "x").unwrap();
    app.waiting_edit = Some(WaitingEdit {
        ticket: 1,
        from_viewer: false,
        job: EditJob {
            argv: vec!["ed".into()],
            panel: 0,
            name: "here 한글's.txt".into(),
            listed: true,
            config: None,
        },
        ctx: RemoteEditCtx {
            session: crate::testutil::session(crate::testutil::FakeCmd::new(|_| {
                crate::testutil::fail(1, "")
            })),
            remote: PathBuf::from("/srv/here 한글's.txt"),
            copy: crate::remote_ops::EditCopy {
                dir,
                local: local.clone(),
                stamp: None,
                remote: Vec::new(),
            },
        },
    });
    local
}

#[test]
fn quitting_while_an_editor_waits_removes_the_unedited_copy() {
    let (_t, mut app) = fixture();
    press(&mut app, KeyCode::Char(':'));
    let copy = plant_waiting_edit(&mut app);
    assert!(
        !app.has_pending_edit() && copy.exists(),
        "kept while it waits"
    );
    app.quit(Leaving::NoCd);
    assert!(!app.has_pending_edit());
    let mut err = Vec::new();
    assert!(app.quit_jobs(Duration::from_secs(30), &mut err));
    drop(app);
    assert!(!copy.exists(), "the same as the server's file: removed");
}

#[test]
fn a_front_end_without_a_terminal_keeps_what_waits_for_its_box() {
    let (_t, mut app) = fixture();
    press(&mut app, KeyCode::Char(':'));
    let copy = plant_waiting_edit(&mut app);
    assert!(!app.work_in_a_box(), "not over the line being typed");
    press(&mut app, KeyCode::Esc);
    assert!(app.has_pending_edit() && copy.exists());
}

#[cfg(unix)]
#[test]
fn a_program_for_a_downloaded_file_waits_for_the_window_too() {
    let (_t, mut app, f) = edit_env();
    scp_hook(&f, "orig", out(0, ""));
    let log = launch_log(&mut app);
    app.settings.assoc = txt_rule(true);
    let dropped = discards(&mut app);
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Char(':'));
    wait_idle(&mut app);
    app.tick();
    assert!(!app.has_pending_run());
    let note = app.status.clone().unwrap_or_default();
    assert!(note.contains("a.txt") && note.contains("실행"), "{note}");
    press(&mut app, KeyCode::Esc);
    assert!(app.has_pending_run());
    assert!(app.run_is_late());
    app.run_pending(|f| Ok(f()));
    assert_eq!(dropped.load(Ordering::SeqCst), 1);
    let got = log.lock().unwrap().clone();
    assert_eq!(got.len(), 1, "{got:?}");
    let copy = got[0].split('|').nth(4).unwrap().to_string();
    assert!(
        !Path::new(&copy).exists(),
        "temp copy removed after the run"
    );
}

#[cfg(unix)]
#[test]
fn the_note_names_the_view_in_the_way_and_is_said_again_when_it_changes() {
    let (_t, mut app, _f) = env_with(false);
    submit(&mut app, "ssh prod");
    // a log follow that covers the screen (a tool window holds nothing back)
    app.term_width = 50;
    let (_tx, rx) = std::sync::mpsc::channel();
    app.follow = Some(FollowPane::with_follower(
        app.panels[0].cwd.join("a.log"),
        crate::follow_src::Follower::detached(rx),
    ));
    let start = Instant::now();
    while app.pending_master.is_empty() {
        app.tick();
        assert!(start.elapsed() < Duration::from_secs(30), "no answer");
        std::thread::sleep(Duration::from_millis(2));
    }
    app.tick();
    let note = app.status.clone().unwrap_or_default();
    assert!(note.contains("로그"), "{note}");
    app.status = None;
    app.tick();
    assert!(app.status.is_none(), "{:?}", app.status);
    // the quit question opens over it: another window is in the way
    app.request_quit();
    app.tick();
    let note = app.status.clone().unwrap_or_default();
    assert!(
        note.contains("비밀번호") && !note.contains("로그"),
        "{note}"
    );
    press(&mut app, KeyCode::Esc);
    app.tick();
    let note = app.status.clone().unwrap_or_default();
    assert!(note.contains("로그"), "{note}");
    press(&mut app, KeyCode::Esc);
    assert!(app.has_pending_master(), "{:?}", app.status);
    run_master_ok(&mut app);
}

/// The second entry that is a file on the server.
#[cfg(unix)]
fn next_file(app: &mut App) {
    press(app, KeyCode::Down);
    let p = app.active_panel();
    assert_eq!(p.current().unwrap().os_name, "한글 b.txt");
}

#[cfg(unix)]
#[test]
fn the_sudoedit_question_waits_for_the_window_too() {
    for (what, open) in WINDOWS {
        let (_t, mut app, f) = edit_env();
        probe_answers(&f, "HDIR_ACCESS=N\n");
        press(&mut app, KeyCode::F(4));
        open(&mut app);
        wait_idle(&mut app);
        app.tick();
        assert!(
            !matches!(app.dialog, Some((_, PendingAction::SudoEdit { .. }))),
            "{what}"
        );
        let note = app.status.clone().unwrap_or_default();
        assert!(
            note.contains("a.txt") && note.contains("sudoedit"),
            "{what}: {note}"
        );
        press(&mut app, KeyCode::Esc);
        app.tick();
        assert!(
            matches!(app.dialog, Some((_, PendingAction::SudoEdit { .. }))),
            "{what}: asked once it is closed, {:?}",
            app.status
        );
    }
}

#[cfg(unix)]
#[test]
fn a_waiting_sudoedit_question_is_dropped_when_the_place_was_left() {
    let (_t, mut app, f) = edit_env();
    probe_answers(&f, "HDIR_ACCESS=N\n");
    press(&mut app, KeyCode::F(4));
    press(&mut app, KeyCode::Char(':'));
    wait_idle(&mut app);
    // the cursor is elsewhere by the time the window closes
    app.panels[1].cursor = 0;
    press(&mut app, KeyCode::Esc);
    app.tick();
    assert!(app.dialog.is_none(), "{:?}", app.status);
    assert!(app.waiting_ask.is_none());
}

#[cfg(unix)]
#[test]
fn a_second_download_says_which_waiting_edit_it_replaced() {
    let (_t, mut app, f) = edit_env();
    scp_hook(&f, "orig", out(0, ""));
    f4_then(&mut app, |a| press(a, KeyCode::Char(':')));
    press(&mut app, KeyCode::Esc);
    next_file(&mut app);
    f4_then(&mut app, |a| press(a, KeyCode::Char(':')));
    app.tick();
    let note = app.status.clone().unwrap_or_default();
    assert!(
        note.contains("a.txt 편집 취소 · 한글 b.txt 편집기가 기다림"),
        "{note}"
    );
}

#[cfg(unix)]
#[test]
fn a_second_download_says_which_waiting_program_it_replaced() {
    let (_t, mut app, f) = edit_env();
    scp_hook(&f, "orig", out(0, ""));
    app.settings.assoc = txt_rule(true);
    let enter_then_look_away = |app: &mut App| {
        press(app, KeyCode::Enter);
        press(app, KeyCode::Char(':'));
        wait_idle(app);
        app.tick();
    };
    enter_then_look_away(&mut app);
    press(&mut app, KeyCode::Esc);
    next_file(&mut app);
    enter_then_look_away(&mut app);
    let note = app.status.clone().unwrap_or_default();
    assert!(
        note.contains("a.txt 실행 취소 · 한글 b.txt 실행이 기다림"),
        "{note}"
    );
}

#[cfg(unix)]
#[test]
fn a_late_editor_leaves_the_cursor_of_a_panel_that_moved_on() {
    for moved in [false, true] {
        let (_t, mut app, f) = edit_env();
        scp_hook(&f, "orig", out(0, ""));
        edit_with(&mut app, None);
        f4_then(&mut app, |a| press(a, KeyCode::Char(':')));
        press(&mut app, KeyCode::Esc);
        if moved {
            app.panels[1].cwd = PathBuf::from("/srv/data/sub");
        }
        app.run_edit(|f| Ok(f()));
        let focus = app.panels[1]
            .loading
            .as_ref()
            .expect("reloads")
            .focus
            .clone();
        assert_eq!(focus, (!moved).then(|| OsString::from("a.txt")));
    }
}

/// Copies in a folder that is not closed to others (FAT): the end of the run
/// or the save says so, and one that is closed says nothing.
#[cfg(windows)]
mod open_copies {
    use super::super::*;
    use crate::assoc::AssocRule;
    use crate::remote_ops::{EditCopy, FileStamp};
    use crate::temp_copy;

    struct Quiet;

    impl crate::launcher::Launcher for Quiet {
        fn run(&self, _: &[OsString], _: &Path) -> Result<(), String> {
            Ok(())
        }
        fn spawn_detached(&self, _: &[OsString], _: &Path) -> Result<(), String> {
            Ok(())
        }
        fn spawn_watched(
            &self,
            _: &[OsString],
            _: &Path,
            on_exit: Box<dyn FnOnce(Option<i32>) + Send>,
        ) -> Result<(), String> {
            on_exit(Some(0));
            Ok(())
        }
        fn wait_key(&self) {}
    }

    fn rule(mode: &str) -> AssocRule {
        let text = format!("ext = [\"txt\"]\ncmd = \"type {{}}\"\n{mode} = true\n");
        toml::from_str(&text).unwrap()
    }

    /// As a worker brings it; `open`: where no rules are kept.
    fn arrives(app: &mut App, temp: &Path, purpose: FetchPurpose, open: bool) {
        temp_copy::NO_RULES.set(open);
        let dir = temp_copy::folder(temp_copy::COPY, temp).unwrap();
        temp_copy::NO_RULES.set(false);
        let local = dir.path().join("a b.txt");
        fs::write(&local, "x").unwrap();
        let copy = EditCopy {
            stamp: Some(FileStamp::of(&local).unwrap()),
            remote: Vec::new(),
            dir,
            local,
        };
        let failing = crate::testutil::FakeCmd::new(|_| crate::testutil::fail(1, "no"));
        let session = crate::testutil::session(failing);
        app.finish_fetch(0, session, "/srv/a b.txt".into(), purpose, Ok(copy));
    }

    fn status_of(app: &mut App) -> String {
        let start = Instant::now();
        while app.status.is_none() || app.has_uploads() {
            assert!(start.elapsed() < Duration::from_secs(30), "no word");
            app.tick();
            std::thread::sleep(Duration::from_millis(2));
        }
        app.status.take().unwrap()
    }

    fn check(status: &str, begins: &str, open: bool) {
        assert!(status.starts_with(begins), "{status}");
        assert_eq!(status.contains(temp_copy::open_msg()), open, "{status}");
    }

    #[test]
    fn a_program_on_an_open_copy_says_so_at_its_end() {
        for open in [true, false] {
            let (t, mut app) = fixture();
            app.launcher = Arc::new(Quiet);
            arrives(&mut app, t.path(), FetchPurpose::Rule(rule("wait")), open);
            app.run_pending(|f| Ok(f()));
            check(&status_of(&mut app), "실행 완료: a b.txt", open);
            app.status = None;
            let purpose = FetchPurpose::Rule(rule("background"));
            arrives(&mut app, t.path(), purpose, open);
            check(&status_of(&mut app), "실행: a b.txt", open);
            app.status = None;
            // (a local file is no such copy)
            let local = app.panels[0].cwd.join("f.txt");
            app.run_rule(&rule("background"), local);
            check(&status_of(&mut app), "실행: f.txt", false);
        }
    }

    #[test]
    fn an_open_copy_that_was_not_sent_in_time_is_told_of_at_the_end() {
        for open in [true, false] {
            let (_t, mut app) = fixture();
            app.upload_that_ends_after(Duration::from_secs(60));
            app.uploads[0].open_copy = open;
            let report = app.finish_uploads(Duration::ZERO, &mut || None);
            assert_eq!(report.notes.len(), 1);
            check(&report.notes[0], "업로드가 끝나지 않음: a b.txt", open);
        }
    }

    #[test]
    fn an_edit_of_an_open_copy_says_so_however_it_ends() {
        for open in [true, false] {
            for (text, begins) in [
                (None, "편집 완료: a b.txt (변경 없음)"),
                (Some("new"), "업로드 실패: a b.txt"),
            ] {
                let (t, mut app) = fixture();
                app.editor_vars = (None, Some("ed".into()));
                app.editor_runner = Arc::new(move |argv: &[OsString]| {
                    if let Some(text) = text {
                        fs::write(argv.last().unwrap(), text).unwrap();
                    }
                    Ok(())
                });
                arrives(&mut app, t.path(), FetchPurpose::Edit, open);
                app.run_edit(|f| Ok(f()));
                let start = Instant::now();
                while app.has_uploads() {
                    assert!(start.elapsed() < Duration::from_secs(30), "upload");
                    app.tick();
                    std::thread::sleep(Duration::from_millis(2));
                }
                check(&status_of(&mut app), begins, open);
                // a copy that stays there is told of again when hdir ends
                assert_eq!(app.failed_copies.len(), usize::from(text.is_some()));
                for told in &app.failed_copies {
                    check(told, "업로드 실패: a b.txt", open);
                }
            }
        }
    }
}
