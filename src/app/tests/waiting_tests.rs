//! An editor or a program that a worker's answer brings up (HDIR-285): like a
//! password prompt, it does not take the terminal from an open window.

use super::ssh_panels::{
    edit_env, edit_with, env_with, launch_log, out, run_master_ok, scp_hook, submit, txt_rule,
    wait_uploads,
};
use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

type Act = fn(&mut App);

const WINDOWS: [(&str, Act); 3] = [
    ("command line", |a| press(a, KeyCode::Char(':'))),
    ("dialog", |a| press(a, KeyCode::F(7))),
    ("help", |a| press(a, KeyCode::F(1))),
];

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
        assert!(start.elapsed() < Duration::from_secs(5), "no download");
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

#[test]
fn quitting_while_an_editor_waits_removes_the_unedited_copy() {
    let (_t, mut app, f) = edit_env();
    let ups = scp_hook(&f, "orig", out(0, ""));
    f4_then(&mut app, |a| press(a, KeyCode::Char(':')));
    let copy = app
        .waiting_edit
        .as_ref()
        .expect("waits")
        .ctx
        .copy
        .local
        .clone();
    assert!(copy.exists(), "kept while it waits");
    app.quit(false);
    assert!(!app.has_pending_edit());
    let mut err = Vec::new();
    assert!(app.quit_jobs(Duration::from_secs(5), &mut err));
    drop(app);
    assert!(!copy.exists(), "the same as the server's file: removed");
    assert!(ups.lock().unwrap().is_empty());
}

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

#[test]
fn a_front_end_without_a_terminal_drops_what_waits() {
    let (_t, mut app, f) = edit_env();
    scp_hook(&f, "orig", out(0, ""));
    f4_then(&mut app, |a| press(a, KeyCode::Char(':')));
    assert!(app.waiting_edit.is_some(), "{:?}", app.status);
    assert!(app.cancel_pending_actions("no terminal"));
    press(&mut app, KeyCode::Esc);
    assert!(!app.has_pending_edit());
}

#[test]
fn the_note_names_the_view_in_the_way_and_is_said_again_when_it_changes() {
    let (_t, mut app, _f) = env_with(false);
    submit(&mut app, "ssh prod");
    app.term_width = 50;
    press_mods(&mut app, KeyCode::Char('b'), KeyModifiers::ALT);
    assert!(app.du.is_some());
    let start = Instant::now();
    while app.pending_master.is_empty() {
        app.tick();
        assert!(start.elapsed() < Duration::from_secs(5), "no answer");
        std::thread::sleep(Duration::from_millis(2));
    }
    app.tick();
    let note = app.status.clone().unwrap_or_default();
    assert!(note.contains("디스크 사용량"), "{note}");
    app.status = None;
    app.tick();
    assert!(app.status.is_none(), "{:?}", app.status);
    // the quit question opens over it: another window is in the way
    app.request_quit();
    app.tick();
    let note = app.status.clone().unwrap_or_default();
    assert!(
        note.contains("비밀번호") && !note.contains("디스크 사용량"),
        "{note}"
    );
    press(&mut app, KeyCode::Esc);
    app.tick();
    let note = app.status.clone().unwrap_or_default();
    assert!(note.contains("디스크 사용량"), "{note}");
    press(&mut app, KeyCode::Esc);
    assert!(app.has_pending_master(), "{:?}", app.status);
    run_master_ok(&mut app);
}
