//! HDIR-174: the job queue

use super::*;
use crate::tasks::State;

fn focus(app: &mut App, name: &str) {
    let i = app.panels[0]
        .entries
        .iter()
        .position(|e| e.name == name)
        .unwrap_or_else(|| panic!("{name} not listed"));
    app.panels[0].cursor = i;
}

/// F5 / F6 on `name`, accept the default target.
fn confirm(app: &mut App, key: KeyCode, name: &str) {
    focus(app, name);
    press(app, key);
    press(app, KeyCode::Enter);
}

/// Job 1: a copy of a.txt held at its overwrite question (the
/// question is dismissed without an answer, so the worker waits).
fn hold_first(app: &mut App, tmp: &TempDir) {
    start_conflict(app, tmp);
    app.dialog = None;
    assert!(app.job.is_some());
}

#[test]
fn a_close_request_asks_while_jobs_hang_even_with_confirm_quit_off() {
    let (tmp, mut app) = fixture_job();
    app.settings.confirm_quit = false;
    hold_first(&mut app, &tmp);
    // the red question: only once the jobs hang (HDIR-337)
    app.give_up_on_jobs();
    app.request_quit();
    assert!(app.running);
    let (d, _) = app.dialog.as_ref().expect("the quit question");
    let Dialog::Choice {
        danger: true,
        selected: 1,
        ..
    } = d
    else {
        panic!("not the red question: {d:?}");
    };
    app.request_quit();
    assert!(app.running);
    end_by_force(&mut app);
    assert!(!app.running);
}

#[test]
fn closing_twice_over_an_open_input_asks_once_a_job_hangs() {
    for open in ["mkdir", "filter"] {
        let (tmp, mut app) = fixture_job();
        hold_first(&mut app, &tmp);
        // the red question: only once the jobs hang (HDIR-337)
        app.give_up_on_jobs();
        match open {
            "mkdir" => press(&mut app, KeyCode::F(7)),
            _ => app.open_filter(),
        }
        app.request_quit();
        assert!(app.running, "{open}");
        assert!(quit_text(&app).is_none(), "{open}: nothing is replaced yet");
        app.request_quit();
        assert!(app.running, "{open}: the copy is not cut off unasked");
        assert!(quit_text(&app).is_some_and(|(red, ..)| red), "{open}");
        assert!(app.job.as_ref().is_some_and(|j| !j.cancelling), "{open}");
        // "no" goes back with the job alive; asking again and yes quits
        press(&mut app, KeyCode::Esc);
        assert!(app.running && app.job.is_some(), "{open}");
        // (what was typed is open again, so that takes three)
        app.request_quit();
        app.request_quit();
        assert!(app.running && quit_text(&app).is_some(), "{open}");
        app.request_quit();
        assert!(app.running, "{open}");
        end_by_force(&mut app);
        assert!(!app.running, "{open}");
    }
}

fn type_text(app: &mut App, text: &str) {
    for c in text.chars() {
        press(app, KeyCode::Char(c));
    }
}

/// Close twice: the quit question is up, nothing has been answered.
fn close_twice_once_hung(app: &mut App) {
    app.give_up_on_jobs();
    app.request_quit();
    app.request_quit();
    assert!(app.running && quit_text(app).is_some());
    app.tick();
}

#[test]
fn no_to_the_quit_question_gives_back_the_command_line() {
    let (tmp, mut app) = fixture_job();
    hold_first(&mut app, &tmp);
    app.set_mode(Mode::Dev);
    press(&mut app, KeyCode::Char(':'));
    type_text(&mut app, "ls 한글");
    press(&mut app, KeyCode::Left);
    let before = app.cmdline.clone();
    assert!(before.is_some());
    for no in [KeyCode::Esc, KeyCode::Char('n')] {
        close_twice_once_hung(&mut app);
        press(&mut app, no);
        assert!(app.running && app.dialog.is_none());
        assert_eq!(app.cmdline, before, "text and cursor");
    }
}

#[test]
fn no_to_the_quit_question_gives_back_the_open_dialog() {
    let (tmp, mut app) = fixture_job();
    hold_first(&mut app, &tmp);
    press(&mut app, KeyCode::F(7));
    type_text(&mut app, "새 폴더");
    let before = app.dialog.clone();
    close_twice_once_hung(&mut app);
    press(&mut app, KeyCode::Esc);
    assert_eq!(app.dialog, before);
    // and it still works (a folder is not made while a job runs)
    release(&mut app);
    wait_idle(&mut app);
    press(&mut app, KeyCode::Enter);
    wait_idle(&mut app);
    assert!(tmp.path().join("src/새 폴더").is_dir());
}

#[test]
fn no_to_the_quit_question_gives_back_the_filter_and_the_selection() {
    let (tmp, mut app) = fixture_job();
    hold_first(&mut app, &tmp);
    select_names(&mut app, &["a.txt", "b.txt"]);
    let chosen = app.panels[0].selected.clone();
    app.open_filter();
    type_text(&mut app, "b.t");
    let before = app.filter_input.clone();
    close_twice_once_hung(&mut app);
    press(&mut app, KeyCode::Esc);
    assert_eq!(app.filter_input, before);
    assert_eq!(app.panels[0].filter(), Some("b.t"));
    assert_eq!(app.panels[0].selected, chosen, "not kept by Enter yet");
    // Esc in the filter still removes it
    press(&mut app, KeyCode::Esc);
    assert!(app.filter_input.is_none() && app.panels[0].filter().is_none());
    assert_eq!(app.panels[0].selected, chosen);
}

#[test]
fn a_permanent_delete_that_comes_back_can_still_be_answered() {
    let (tmp, mut app) = fixture_job();
    focus(&mut app, "b.txt");
    press_mods(&mut app, KeyCode::F(8), KeyModifiers::SHIFT);
    assert!(matches!(
        app.dialog,
        Some((_, PendingAction::DeletePermanent { .. }))
    ));
    // it is not asked while a job runs: a task that started since
    let (_tx, rx) = std::sync::mpsc::channel();
    app.task = Some(BgTask {
        rx,
        kind: BgKind::Undo,
    });
    close_twice_once_hung(&mut app);
    press(&mut app, KeyCode::Esc);
    assert!(matches!(
        app.dialog,
        Some((_, PendingAction::DeletePermanent { .. }))
    ));
    let start = Instant::now();
    while !app.perm_ready() {
        app.tick();
        assert!(start.elapsed() < Duration::from_secs(30), "never checked");
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(tmp.path().join("src/b.txt").exists(), "nothing deleted yet");
}

/// Open a delete question, move to Delete, let the quit question
/// cover it, answer "no": it is back on Cancel, not yet settled.
fn covered_delete_comes_back(app: &mut App, no: KeyCode) {
    perm_delete::use_fake_time(app);
    press(app, KeyCode::F(8));
    press(app, KeyCode::Char('y'));
    assert_eq!(red_question(app).0, 0, "on Delete");
    let (_tx, rx) = std::sync::mpsc::channel();
    app.task = Some(BgTask {
        rx,
        kind: BgKind::Undo,
    });
    close_twice_once_hung(app);
    // long after the `y`: only "no" itself is recent
    perm_delete::later(crate::dialog::SETTLE_MS + 50);
    press(app, no);
    assert_eq!(red_question(app).0, 1, "back on Cancel");
    press(app, KeyCode::Char('y'));
    app.task = None;
    press(app, KeyCode::Enter);
    assert_eq!(red_question(app).0, 0, "too soon: still asking");
}

#[test]
fn a_trash_purge_question_comes_back_on_cancel_and_not_yet_settled() {
    for no in [KeyCode::Esc, KeyCode::Char('n')] {
        let (_t, mut app, fake) = fixture_trash();
        let root = app.panels[0].cwd.clone();
        trash_files(&fake, &[root.join("f.txt")]);
        enter_trash(&mut app);
        covered_delete_comes_back(&mut app, no);
        assert!(fake.purge_calls.lock().unwrap().is_empty());
        assert!(matches!(
            app.dialog,
            Some((_, PendingAction::TrashPurge { .. }))
        ));
    }
}

#[test]
fn a_permanent_delete_comes_back_on_cancel_and_not_yet_settled() {
    for no in [KeyCode::Esc, KeyCode::Char('n')] {
        let (tmp, mut app) = fixture_job();
        focus(&mut app, "b.txt");
        press_mods(&mut app, KeyCode::F(8), KeyModifiers::SHIFT);
        let start = Instant::now();
        while !app.perm_ready() {
            app.tick();
            assert!(start.elapsed() < Duration::from_secs(20), "never checked");
            std::thread::sleep(Duration::from_millis(1));
        }
        press(&mut app, KeyCode::Char('y'));
        let highlighted = |app: &App| match &app.dialog {
            Some((Dialog::Choice { selected, .. }, PendingAction::DeletePermanent { .. })) => {
                *selected
            }
            d => panic!("{d:?}"),
        };
        assert_eq!(highlighted(&app), 0, "on Delete");
        let (_tx, rx) = std::sync::mpsc::channel();
        app.task = Some(BgTask {
            rx,
            kind: BgKind::Undo,
        });
        close_twice_once_hung(&mut app);
        // long after the `y`: only "no" itself is recent
        std::thread::sleep(Duration::from_millis(crate::dialog::SETTLE_MS + 50));
        press(&mut app, no);
        assert_eq!(highlighted(&app), 1, "back on Cancel");
        // a quick `y` and Enter after it is no decision either
        press(&mut app, KeyCode::Char('y'));
        app.task = None;
        press(&mut app, KeyCode::Enter);
        assert_eq!(highlighted(&app), 0, "still asking");
        assert!(tmp.path().join("src/b.txt").exists());
    }
}

/// The question of job `id` is on the screen by itself.
fn wait_question_of(app: &mut App, id: JobId) {
    let start = Instant::now();
    while app.dialog.is_none() || app.ask_job != Some(id) {
        app.ask_fresh = Some(id);
        app.tick();
        assert!(start.elapsed() < Duration::from_secs(30), "job {id}");
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn a_close_over_one_jobs_question_does_not_count_for_the_next_jobs() {
    let (tmp, mut app) = fixture_job();
    fs::write(tmp.path().join("dst/b.txt"), "OLD").unwrap();
    hold_first(&mut app, &tmp);
    confirm(&mut app, KeyCode::F(5), "b.txt");
    app.give_up_on_jobs();
    app.question_back_to_waiting();
    app.pending_conflict = Some(tmp.path().join("dst/a.txt"));
    wait_question_of(&mut app, 1);
    app.request_quit();
    // no key: job 1 ends and job 2 asks in its place
    app.job.as_ref().unwrap().handle.cancel();
    wait_question_of(&mut app, 2);
    app.request_quit();
    assert!(quit_text(&app).is_none(), "a new question: only told");
    assert!(matches!(app.dialog, Some((_, PendingAction::Conflict))));
    app.request_quit();
    assert!(app.running && quit_text(&app).is_some());
}

#[test]
fn a_close_does_not_count_once_what_was_open_is_something_else() {
    // the line said "closes again to be asked"; the job is over now
    let (tmp, mut app) = fixture_job();
    hold_first(&mut app, &tmp);
    press(&mut app, KeyCode::F(7));
    app.request_quit();
    release(&mut app);
    wait_idle(&mut app);
    app.request_quit();
    assert!(app.running, "it was not said that this one quits");
    assert!(app.status.as_deref().is_some_and(|s| s.contains("바로")));
    // another window came in its place
    app.dialog = Some((Dialog::confirm("x", vec![]), PendingAction::Notice));
    app.request_quit();
    assert!(app.running);
    app.request_quit();
    assert!(!app.running);
}

#[test]
fn work_that_changes_nothing_does_not_hold_up_quitting() {
    let session = Arc::new(RemoteSession::new(
        "srv".into(),
        SshTarget {
            host: "srv".into(),
            port: None,
            control_path: PathBuf::new(),
        },
        crate::remote::RemoteOs::Linux,
        crate::remote::ScpMode::Sftp,
        Arc::new(crate::session::SystemCmd),
    ));
    for what in ["checksum", "trash list", "remote cd", "remote fetch"] {
        let (_tmp, mut app) = fixture_job();
        app.settings.confirm_quit = false;
        let (_tx, rx) = std::sync::mpsc::channel();
        let (_ctx, crx) = std::sync::mpsc::channel();
        let kind = match what {
            "checksum" => {
                app.checksum = Some(ChecksumJob {
                    row: BesideRow::default(),
                    cancel: Arc::new(AtomicBool::new(false)),
                    rx: crx,
                });
                None
            }
            "trash list" => Some(BgKind::TrashList { panel: 0 }),
            "remote cd" => Some(BgKind::RemoteCd {
                panel: 0,
                session: Arc::clone(&session),
                spot: app.spot(0),
            }),
            _ => Some(BgKind::RemoteFetch {
                panel: 0,
                session: Arc::clone(&session),
                remote: "/x".into(),
                purpose: FetchPurpose::Edit,
            }),
        };
        app.task = kind.map(|kind| BgTask { rx, kind });
        app.request_quit();
        assert!(!app.running && app.dialog.is_none(), "{what}");
    }
}

#[test]
fn a_jobs_question_does_not_open_before_what_was_covered_is_back() {
    let (tmp, mut app) = fixture_job();
    start_conflict(&mut app, &tmp);
    app.question_back_to_waiting();
    press(&mut app, KeyCode::F(7));
    app.ask_fresh = app.job.as_ref().map(|j| j.id); // may open by itself
    close_twice_once_hung(&mut app);
    press(&mut app, KeyCode::Esc);
    assert!(matches!(app.dialog, Some((_, PendingAction::Mkdir { .. }))));
    assert!(app.pending_conflict.is_some(), "still waiting");
}

#[test]
fn the_key_that_said_no_does_not_reach_what_came_back() {
    for no in [KeyCode::Esc, KeyCode::Char('n')] {
        let (tmp, mut app) = fixture_job();
        hold_first(&mut app, &tmp);
        app.mono = fake_mono;
        app.ask_guard = Duration::from_millis(400);
        press(&mut app, KeyCode::F(7));
        type_text(&mut app, "x");
        let before = app.dialog.clone();
        close_twice_once_hung(&mut app);
        advance(1000);
        press(&mut app, no);
        assert_eq!(app.dialog, before);
        // the first repeat comes late (500 ms by default on Windows,
        // up to a second), longer than any guard
        for gap in std::iter::once(1000).chain([30; 40]) {
            advance(gap);
            app.handle_key(KeyEvent::new_with_kind(
                no,
                KeyModifiers::NONE,
                KeyEventKind::Repeat,
            ));
        }
        assert_eq!(app.dialog, before, "{no:?} is still held down");
        advance(1000);
        press(&mut app, KeyCode::Esc);
        assert!(app.dialog.is_none(), "a new Esc closes it");
        assert!(app.running && app.job.is_some());
    }
}

#[test]
fn closing_twice_over_a_jobs_question_asks_and_keeps_that_question_waiting() {
    let (tmp, mut app) = fixture_job();
    start_conflict(&mut app, &tmp);
    app.give_up_on_jobs();
    app.request_quit();
    assert!(matches!(app.dialog, Some((_, PendingAction::Conflict))));
    app.request_quit();
    assert!(app.running && quit_text(&app).is_some());
    press(&mut app, KeyCode::Esc);
    assert!(app.running && app.job.is_some());
    assert!(app.pending_conflict.is_some(), "it can be asked again");
}

/// Let job 1 go on: skip the held file.
fn release(app: &mut App) {
    app.job
        .as_ref()
        .expect("a running job")
        .handle
        .answer(ConflictAnswer::Skip);
}

fn state_of(app: &App, id: JobId) -> State {
    app.queue.get(id).expect("listed").state
}

fn note_of(app: &App, id: JobId) -> String {
    app.queue
        .get(id)
        .and_then(|j| j.note.clone())
        .unwrap_or_default()
}

#[test]
fn a_skipped_file_does_not_hold_the_delete_of_one_that_was_copied() {
    let (tmp, mut app, fake) = app_with_dir_and_fake_trash();
    fs::write(tmp.path().join("src/b.txt"), "B").unwrap();
    app.panels[0].reload();
    app.panels[1].reload();
    select_names(&mut app, &["a.txt", "b.txt"]);
    press(&mut app, KeyCode::F(5));
    press(&mut app, KeyCode::Enter);
    wait_pending_question(&mut app);
    app.dialog = None;
    app.queue_trash(vec![tmp.path().join("src/b.txt")], &[]);
    release(&mut app); // a.txt is skipped
    wait_idle(&mut app);
    assert_eq!(state_of(&app, 1), State::Partial);
    assert_eq!(state_of(&app, 2), State::Done, "{}", note_of(&app, 2));
    assert_eq!(fake.trashed.lock().unwrap().len(), 1);
}

#[test]
fn a_folder_copied_only_in_part_stays_held_after_narrowing() {
    let (tmp, mut app, fake) = app_with_dir_and_fake_trash();
    fs::create_dir(tmp.path().join("dst/d")).unwrap();
    fs::write(tmp.path().join("dst/d/inner.txt"), "OLD").unwrap();
    fs::write(tmp.path().join("src/b.txt"), "B").unwrap();
    app.panels[0].reload();
    app.panels[1].reload();
    select_names(&mut app, &["d", "b.txt"]);
    press(&mut app, KeyCode::F(5));
    press(&mut app, KeyCode::Enter);
    wait_pending_question(&mut app);
    app.dialog = None;
    let d = app.panels[0].cwd.join("d");
    app.queue_trash(vec![d.clone()], &[]);
    release(&mut app); // d/inner.txt is skipped
    wait_idle(&mut app);
    assert_eq!(state_of(&app, 1), State::Partial);
    assert_eq!(app.queue.get(1).unwrap().meta.paths, vec![d.clone()]);
    assert_eq!(state_of(&app, 2), State::Cancelled, "{}", note_of(&app, 2));
    assert!(fake.trashed.lock().unwrap().is_empty());
    assert!(
        app.earlier_problem(std::slice::from_ref(&d), None)
            .is_some()
    );
}

/// A finished failed job over `name` (a copy to a folder that is not
/// there), jobs numbered in the order made.
fn failed_copy(app: &mut App, name: &str) {
    focus(app, name);
    confirm_to(app, KeyCode::F(5), "no-such-folder");
    wait_idle(app);
    app.dismiss_failures(); // its box is read
}

/// F8 on `cursor`, with `more` added to what is asked about, then
/// yes: the second question's text.
fn ask_trash(app: &mut App, cursor: &str, more: &[PathBuf]) -> String {
    app.dismiss_failures(); // its box is read
    focus(app, cursor);
    press(app, KeyCode::F(8));
    let Some((_, PendingAction::Trash { paths })) = app.dialog.as_mut() else {
        panic!("no trash question");
    };
    paths.extend_from_slice(more);
    press(app, KeyCode::Enter);
    match &app.dialog {
        Some((
            Dialog::Choice {
                message,
                selected: 0,
                ..
            },
            PendingAction::TrashAfterProblem { .. },
        )) => message.join("\n"),
        other => panic!("no second question: {other:?}"),
    }
}

fn say_delete(app: &mut App) {
    press(app, KeyCode::Right);
    press(app, KeyCode::Enter);
    wait_idle(app);
}

/// src/a.txt and src/b b's.txt, and a link to src.
#[cfg(unix)]
fn two_sources_and_a_link() -> (TempDir, App, Fake, PathBuf, PathBuf) {
    let (tmp, mut app, fake) = app_with_dir_and_fake_trash();
    fs::write(tmp.path().join("src/한글 b's.txt"), "B").unwrap();
    app.panels[0].reload();
    let src = app.panels[0].cwd.clone();
    let link = tmp.path().join("lnk");
    std::os::unix::fs::symlink(&src, &link).unwrap();
    (tmp, app, fake, src, link)
}

#[cfg(unix)]
#[test]
fn confirming_for_one_job_does_not_unblock_another_jobs_source() {
    let (_tmp, mut app, fake, src, link) = two_sources_and_a_link();
    failed_copy(&mut app, "a.txt"); // #1, reached through the link
    failed_copy(&mut app, "한글 b's.txt"); // #2, asked about
    let msg = ask_trash(&mut app, "한글 b's.txt", &[link.join("a.txt")]);
    assert!(msg.contains("#2"), "{msg}");
    say_delete(&mut app);
    assert_eq!(
        *fake.trashed.lock().unwrap(),
        vec![src.join("한글 b's.txt")]
    );
    assert!(note_of(&app, 3).contains("#1"), "{}", note_of(&app, 3));
}

#[cfg(unix)]
#[test]
fn confirming_for_a_job_still_being_checked_does_not_unblock_another() {
    let (_tmp, mut app, fake, _src, link) = two_sources_and_a_link();
    failed_copy(&mut app, "a.txt"); // #1
    failed_copy(&mut app, "한글 b's.txt"); // #2
    app.queue.set_real(2, tasks::Real::Pending);
    focus(&mut app, "d");
    press(&mut app, KeyCode::F(8));
    let Some((_, PendingAction::Trash { paths })) = app.dialog.as_mut() else {
        panic!("no trash question");
    };
    *paths = vec![link.join("a.txt")];
    press(&mut app, KeyCode::Enter);
    say_delete(&mut app);
    assert!(fake.trashed.lock().unwrap().is_empty());
    assert!(note_of(&app, 3).contains("#1"), "{}", note_of(&app, 3));
}

/// The job lines of the open second question.
fn listed_jobs(text: &str) -> Vec<String> {
    text.lines()
        .filter(|l| l.starts_with("작업 #"))
        .map(|l| l.chars().skip(3).take_while(|c| *c != '(').collect())
        .collect()
}

/// F5 on `name` in `dir` fails; the panel goes back where it was.
fn failed_copy_in(app: &mut App, dir: &Path, name: &str) {
    let back = app.panels[0].cwd.clone();
    app.panels[0] = Panel::new(dir.to_path_buf());
    failed_copy(app, name);
    app.panels[0] = Panel::new(back);
}

/// One question listing `want`, one "지움", and `name` is gone.
fn one_answer_deletes(app: &mut App, fake: &Fake, name: &str, want: &[&str]) {
    let msg = ask_trash(app, name, &[]);
    assert_eq!(listed_jobs(&msg), want, "{msg}");
    say_delete(app);
    assert!(app.dialog.is_none(), "asked once");
    let got = fake.trashed.lock().unwrap().clone();
    assert_eq!(got, vec![app.panels[0].cwd.join(name)], "{:?}", app.status);
}

#[test]
fn a_folder_and_a_file_in_it_both_failed_are_both_named() {
    let (_tmp, mut app, fake) = app_with_dir_and_fake_trash();
    let d = app.panels[0].cwd.join("d");
    failed_copy_in(&mut app, &d, "inner.txt"); // #1
    failed_copy(&mut app, "d"); // #2
    one_answer_deletes(&mut app, &fake, "d", &["#2", "#1"]);
}

#[test]
fn an_older_folder_job_does_not_keep_a_newer_file_job_asking_for_good() {
    let (_tmp, mut app, fake) = app_with_dir_and_fake_trash();
    let d = app.panels[0].cwd.join("d");
    failed_copy(&mut app, "d"); // #1
    failed_copy_in(&mut app, &d, "inner.txt"); // #2
    one_answer_deletes(&mut app, &fake, "d", &["#2", "#1"]);
}

#[test]
fn the_same_copy_failed_twice_is_answered_once() {
    let (_tmp, mut app, fake) = app_with_dir_and_fake_trash();
    failed_copy(&mut app, "a.txt");
    failed_copy(&mut app, "a.txt");
    one_answer_deletes(&mut app, &fake, "a.txt", &["#2", "#1"]);
}

#[test]
fn more_than_a_few_jobs_are_counted_and_all_of_them_lifted() {
    let (_tmp, mut app, fake) = app_with_dir_and_fake_trash();
    for _ in 0..5 {
        failed_copy(&mut app, "a.txt");
    }
    let msg = ask_trash(&mut app, "a.txt", &[]);
    assert_eq!(listed_jobs(&msg), ["#5", "#4", "#3"], "{msg}");
    assert!(msg.contains("외 2개"), "{msg}");
    press(&mut app, KeyCode::Esc);
    crate::i18n::with_lang(crate::i18n::Lang::En, || {
        let msg = ask_trash(&mut app, "a.txt", &[]);
        assert!(msg.contains("did not finish either"), "{msg}");
        assert!(msg.contains("and 2 more"), "{msg}");
    });
    say_delete(&mut app);
    assert_eq!(fake.trashed.lock().unwrap().len(), 1, "{:?}", app.status);
}

/// F8 with what is asked about replaced by `paths`.
#[cfg(unix)]
fn f8_on(app: &mut App, paths: &[PathBuf]) {
    app.dismiss_failures(); // its box is read
    focus(app, "d");
    press(app, KeyCode::F(8));
    let Some((_, PendingAction::Trash { paths: asked })) = app.dialog.as_mut() else {
        panic!("no trash question");
    };
    *asked = paths.to_vec();
    press(app, KeyCode::Enter);
}

#[cfg(unix)]
#[test]
fn a_delete_stopped_at_a_link_is_answered_once_the_next_time() {
    let (_tmp, mut app, fake, _src, link) = two_sources_and_a_link();
    failed_copy(&mut app, "a.txt"); // #1, spelled without the link
    let linked = [link.join("a.txt")];
    f8_on(&mut app, &linked); // not asked: the worker stops it (#2)
    wait_idle(&mut app);
    assert!(app.dialog.is_none());
    assert!(fake.trashed.lock().unwrap().is_empty());
    f8_on(&mut app, &linked);
    let msg = match &app.dialog {
        Some((Dialog::Choice { message, .. }, _)) => message.join("\n"),
        other => panic!("no second question: {other:?}"),
    };
    assert_eq!(listed_jobs(&msg), ["#2", "#1"], "{msg}");
    say_delete(&mut app);
    assert_eq!(*fake.trashed.lock().unwrap(), linked, "{:?}", app.status);
}

/// Written inside a listed job's folder, but a link there leads to
/// what another job holds.
#[cfg(unix)]
#[test]
fn a_link_inside_the_named_folder_does_not_lead_past_another_job() {
    let (tmp, mut app, fake) = app_with_dir_and_fake_trash();
    let src = app.panels[0].cwd.clone();
    fs::create_dir(tmp.path().join("src/elsewhere")).unwrap();
    fs::write(tmp.path().join("src/elsewhere/x's 한"), "X").unwrap();
    std::os::unix::fs::symlink(src.join("elsewhere"), src.join("d/l")).unwrap();
    app.panels[0] = Panel::new(src.join("elsewhere"));
    failed_copy(&mut app, "x's 한"); // #1
    app.panels[0] = Panel::new(src.clone());
    failed_copy(&mut app, "d"); // #2, asked about
    focus(&mut app, "d");
    press(&mut app, KeyCode::F(8));
    let Some((_, PendingAction::Trash { paths })) = app.dialog.as_mut() else {
        panic!("no trash question");
    };
    *paths = vec![src.join("d/l/x's 한")];
    press(&mut app, KeyCode::Enter);
    say_delete(&mut app);
    assert!(fake.trashed.lock().unwrap().is_empty());
    assert!(note_of(&app, 3).contains("#1"), "{}", note_of(&app, 3));
}

#[cfg(unix)]
#[test]
fn a_delete_stopped_at_a_link_does_not_lock_the_real_path() {
    let (_tmp, mut app, fake, _src, link) = two_sources_and_a_link();
    failed_copy(&mut app, "a.txt");
    app.queue_trash(vec![link.join("a.txt")], &[]);
    wait_idle(&mut app);
    assert!(fake.trashed.lock().unwrap().is_empty());
    let msg = ask_trash(&mut app, "a.txt", &[]);
    assert!(msg.contains("#2"), "{msg}");
    say_delete(&mut app);
    assert_eq!(
        fake.trashed.lock().unwrap().len(),
        1,
        "{}",
        note_of(&app, 3)
    );
}

#[test]
fn a_second_copy_waits_in_line_and_runs_after_the_first() {
    let (tmp, mut app) = fixture_job();
    hold_first(&mut app, &tmp);
    confirm(&mut app, KeyCode::F(5), "b.txt");
    let status = app.status.clone().unwrap();
    assert!(status.starts_with("대기열에 넣음: 복사"), "{status}");
    assert!(status.contains("대기 1번째"), "{status}");
    assert_eq!(app.queue.waiting(), 1);
    assert!(app.dialog.is_none(), "no prompt, no refusal");
    assert!(!tmp.path().join("dst/b.txt").exists(), "waits its turn");
    release(&mut app);
    wait_idle(&mut app);
    assert_eq!(
        fs::read_to_string(tmp.path().join("dst/b.txt")).unwrap(),
        "B"
    );
    assert_eq!(
        fs::read_to_string(tmp.path().join("dst/a.txt")).unwrap(),
        "OLD",
        "skipped as answered"
    );
    assert_eq!(state_of(&app, 1), State::Partial, "a.txt was skipped");
    assert_eq!(state_of(&app, 2), State::Done);
}

#[test]
fn three_jobs_run_one_at_a_time_in_the_order_confirmed() {
    let (tmp, mut app) = fixture_job();
    fs::write(tmp.path().join("src/c.txt"), "C").unwrap();
    app.panels[0].reload();
    hold_first(&mut app, &tmp);
    confirm(&mut app, KeyCode::F(5), "c.txt");
    confirm(&mut app, KeyCode::F(5), "b.txt");
    release(&mut app);
    let start = Instant::now();
    while app.job.is_some() {
        app.tick();
        // the line and the worker agree on who runs: never two at once
        if let Some(j) = app.job.as_ref() {
            assert_eq!(app.queue.running().map(|r| r.id), Some(j.id));
        }
        assert!(start.elapsed() < Duration::from_secs(30));
    }
    // c.txt (job 2) finished before b.txt (job 3)
    let order: Vec<JobId> = app.queue.rows().iter().map(|j| j.id).collect();
    assert_eq!(order, vec![3, 2, 1], "finished, newest first");
}

#[test]
fn a_queued_job_uses_the_paths_confirmed_not_the_panels_now() {
    let (tmp, mut app) = fixture_job();
    hold_first(&mut app, &tmp);
    confirm(&mut app, KeyCode::F(5), "b.txt");
    // the user leaves both folders meanwhile
    let elsewhere = tmp.path().join("elsewhere");
    fs::create_dir(&elsewhere).unwrap();
    app.panels[0] = Panel::new(elsewhere.clone());
    app.panels[1] = Panel::new(elsewhere);
    release(&mut app);
    wait_idle(&mut app);
    assert_eq!(
        fs::read_to_string(tmp.path().join("dst/b.txt")).unwrap(),
        "B"
    );
}

#[test]
fn a_source_that_became_a_folder_while_waiting_is_left_alone() {
    let (tmp, mut app) = fixture_job();
    hold_first(&mut app, &tmp);
    confirm(&mut app, KeyCode::F(6), "b.txt");
    let b = tmp.path().join("src/b.txt");
    fs::remove_file(&b).unwrap();
    fs::create_dir(&b).unwrap();
    fs::write(b.join("inner.txt"), "precious").unwrap();
    release(&mut app);
    wait_idle(&mut app);
    assert_eq!(fs::read_to_string(b.join("inner.txt")).unwrap(), "precious");
    assert!(!tmp.path().join("dst/b.txt").exists(), "never moved");
    assert_eq!(state_of(&app, 2), State::Failed);
    let note = note_of(&app, 2);
    assert!(
        note.contains("바뀌어서 건너뜀") && note.contains("파일 → 폴더"),
        "{note}"
    );
    assert_eq!(app.undo.len(), 0, "nothing moved, nothing to undo");
}

#[test]
fn a_source_gone_while_waiting_fails_clearly_and_the_line_goes_on() {
    let (tmp, mut app) = fixture_job();
    fs::write(tmp.path().join("src/c.txt"), "C").unwrap();
    app.panels[0].reload();
    hold_first(&mut app, &tmp);
    confirm(&mut app, KeyCode::F(6), "b.txt");
    confirm(&mut app, KeyCode::F(5), "c.txt");
    fs::remove_file(tmp.path().join("src/b.txt")).unwrap();
    release(&mut app);
    wait_idle(&mut app);
    assert_eq!(state_of(&app, 2), State::Failed);
    assert!(
        note_of(&app, 2).contains("없어져서 건너뜀"),
        "{}",
        note_of(&app, 2)
    );
    assert_eq!(
        state_of(&app, 3),
        State::Done,
        "a failure does not stop the line"
    );
    assert_eq!(
        fs::read_to_string(tmp.path().join("dst/c.txt")).unwrap(),
        "C"
    );
}

#[test]
fn a_job_that_never_waited_is_not_second_guessed() {
    // the listing is stale (b.txt is a folder now) but the user just
    // confirmed it: today's behaviour, no extra check
    let (tmp, mut app) = fixture_job();
    let b = tmp.path().join("src/b.txt");
    fs::remove_file(&b).unwrap();
    fs::create_dir(&b).unwrap();
    confirm(&mut app, KeyCode::F(6), "b.txt");
    wait_idle(&mut app);
    assert!(tmp.path().join("dst/b.txt").is_dir());
}

fn app_with_dir_and_fake_trash() -> (TempDir, App, Fake) {
    let tmp = tempfile::tempdir().unwrap();
    let (src, dst) = (tmp.path().join("src"), tmp.path().join("dst"));
    fs::create_dir_all(src.join("d")).unwrap();
    fs::create_dir(&dst).unwrap();
    fs::write(src.join("d/inner.txt"), "I").unwrap();
    fs::write(src.join("a.txt"), "A").unwrap();
    fs::write(dst.join("a.txt"), "OLD").unwrap();
    let fake: Fake = Arc::new(FakeTrash::new());
    let app = App::with_trash(src, dst, fake.clone());
    (tmp, app, fake)
}

/// Job 1: copy a.txt over the one in dst, held at the question.
fn hold_a_txt(app: &mut App) {
    app.panels[1].reload();
    confirm(app, KeyCode::F(5), "a.txt");
    wait_dialog(app);
    app.dialog = None;
}

#[test]
fn deleting_a_folder_before_a_queued_copy_of_it_gives_the_same_result_as_by_hand() {
    let (tmp, mut app, _fake) = app_with_dir_and_fake_trash();
    hold_a_txt(&mut app);
    // job 2: delete d; job 3: copy d (queued after the delete)
    focus(&mut app, "d");
    press(&mut app, KeyCode::F(8));
    press(&mut app, KeyCode::Enter);
    confirm(&mut app, KeyCode::F(5), "d");
    release(&mut app);
    wait_idle(&mut app);
    assert_eq!(state_of(&app, 2), State::Done);
    assert!(!tmp.path().join("src/d").exists(), "deleted first");
    assert_eq!(state_of(&app, 3), State::Failed);
    let note = note_of(&app, 3);
    assert!(
        note.contains("없어져서 건너뜀") && note.contains("d"),
        "{note}"
    );
    assert!(!tmp.path().join("dst/d").exists());
}

#[test]
fn a_queued_delete_leaves_alone_what_changed_and_trashes_the_rest() {
    let (tmp, mut app, fake) = app_with_dir_and_fake_trash();
    let src = tmp.path().join("src");
    for n in ["b.txt", "c.txt", "e.txt"] {
        fs::write(src.join(n), n).unwrap();
    }
    app.panels[0].reload();
    hold_a_txt(&mut app);
    for n in ["b.txt", "c.txt", "e.txt"] {
        focus(&mut app, n);
        press(&mut app, KeyCode::Char(' '));
    }
    press(&mut app, KeyCode::F(8));
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.queue.waiting(), 1);
    // b.txt turns into a folder, c.txt disappears
    fs::remove_file(src.join("b.txt")).unwrap();
    fs::create_dir(src.join("b.txt")).unwrap();
    fs::remove_file(src.join("c.txt")).unwrap();
    release(&mut app);
    wait_idle(&mut app);
    assert!(src.join("b.txt").is_dir(), "the folder is not trashed");
    assert!(!src.join("e.txt").exists(), "e.txt was trashed");
    assert_eq!(fake.trashed.lock().unwrap().len(), 1);
    let status = app.status.clone().unwrap();
    assert!(status.contains("휴지통: 1개, 실패 2개"), "{status}");
    assert_eq!(state_of(&app, 2), State::Failed);
}

#[test]
fn a_delete_is_held_when_the_copy_before_it_was_cancelled() {
    let (tmp, mut app, _fake) = app_with_dir_and_fake_trash();
    hold_a_txt(&mut app); // copies a.txt, held at the question
    focus(&mut app, "a.txt");
    press(&mut app, KeyCode::F(8));
    press(&mut app, KeyCode::Enter); // delete a.txt: waits
    assert_eq!(app.queue.waiting(), 1);
    stop_job(&mut app);
    wait_idle(&mut app);
    assert_eq!(state_of(&app, 1), State::Cancelled);
    assert_eq!(state_of(&app, 2), State::Cancelled, "the delete is held");
    assert!(
        note_of(&app, 2).contains("앞 작업(#1)이 온전히 끝나지 않아"),
        "{}",
        note_of(&app, 2)
    );
    assert!(tmp.path().join("src/a.txt").exists(), "the file is safe");
    assert!(
        app.status
            .as_deref()
            .unwrap()
            .contains("기다리던 작업 1개는"),
        "{:?}",
        app.status
    );
}

#[test]
fn overwrite_all_does_not_leak_into_the_next_job() {
    let (tmp, mut app) = fixture_job();
    fs::write(tmp.path().join("dst/b.txt"), "OLDB").unwrap();
    app.panels[1].reload();
    hold_first(&mut app, &tmp);
    confirm(&mut app, KeyCode::F(5), "b.txt");
    app.job
        .as_ref()
        .unwrap()
        .handle
        .answer(ConflictAnswer::OverwriteAll);
    wait_question(&mut app); // job 2 asks for itself
    match &app.dialog.as_ref().unwrap().0 {
        Dialog::Choice { message, .. } => {
            assert!(message[0].contains("b.txt"), "{message:?}");
            assert!(message[1].starts_with("작업 #2:"), "{message:?}");
        }
        d => panic!("{d:?}"),
    }
    assert_eq!(
        fs::read_to_string(tmp.path().join("dst/a.txt")).unwrap(),
        "A"
    );
    assert_eq!(
        fs::read_to_string(tmp.path().join("dst/b.txt")).unwrap(),
        "OLDB",
        "not overwritten without being asked"
    );
    press(&mut app, KeyCode::Char('s'));
    wait_idle(&mut app);
    assert_eq!(
        fs::read_to_string(tmp.path().join("dst/b.txt")).unwrap(),
        "OLDB"
    );
}

/// Job 1 asks about a.txt while the user is in the command line:
/// the question waits and the typed keys stay in the command line.
#[test]
fn a_question_waits_for_the_command_line_and_does_not_take_its_keys() {
    let (tmp, mut app) = fixture_job();
    fs::write(tmp.path().join("dst/a.txt"), "OLD").unwrap();
    app.panels[1].reload();
    focus(&mut app, "a.txt");
    press(&mut app, KeyCode::F(5));
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Char(':'));
    let start = Instant::now();
    while app.pending_conflict.is_none() {
        app.tick();
        assert!(start.elapsed() < Duration::from_secs(30));
    }
    app.tick();
    assert!(app.dialog.is_none(), "the prompt is not interrupted");
    for c in "os".chars() {
        press(&mut app, KeyCode::Char(c));
    }
    assert_eq!(app.cmdline.as_ref().unwrap().value, "os");
    assert_eq!(
        fs::read_to_string(tmp.path().join("dst/a.txt")).unwrap(),
        "OLD"
    );
    press(&mut app, KeyCode::Esc);
    app.tick();
    assert!(app.dialog.is_none(), "not over a plain panel by itself");
    press_mods(&mut app, KeyCode::Char('j'), KeyModifiers::ALT);
    press(&mut app, KeyCode::Enter);
    assert!(matches!(app.dialog, Some((_, PendingAction::Conflict))));
    press(&mut app, KeyCode::Enter); // the default is Skip
    wait_idle(&mut app);
    assert_eq!(
        fs::read_to_string(tmp.path().join("dst/a.txt")).unwrap(),
        "OLD"
    );
}

#[test]
fn a_question_waits_while_a_menu_or_a_page_is_open() {
    let (tmp, mut app) = fixture_job();
    fs::write(tmp.path().join("dst/a.txt"), "OLD").unwrap();
    app.panels[1].reload();
    focus(&mut app, "a.txt");
    press(&mut app, KeyCode::F(5));
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::F(9));
    let start = Instant::now();
    while app.pending_conflict.is_none() {
        app.tick();
        assert!(start.elapsed() < Duration::from_secs(30));
    }
    app.tick();
    assert!(app.dialog.is_none() && app.menu.is_some());
    press(&mut app, KeyCode::Esc);
    app.tick();
    assert!(app.dialog.is_none(), "not over a plain panel by itself");
    press_mods(&mut app, KeyCode::Char('j'), KeyModifiers::ALT);
    press(&mut app, KeyCode::Enter);
    assert!(app.dialog.is_some());
    press(&mut app, KeyCode::Char('c')); // the Cancel button
    wait_idle(&mut app);
}

#[test]
fn undo_is_refused_while_jobs_wait_and_each_job_leaves_one_entry_after() {
    let (tmp, mut app) = fixture_job();
    fs::write(tmp.path().join("src/c.txt"), "C").unwrap();
    app.panels[0].reload();
    hold_first(&mut app, &tmp);
    confirm(&mut app, KeyCode::F(6), "b.txt");
    confirm(&mut app, KeyCode::F(6), "c.txt");
    app.undo.push(UndoOp::Mkdir {
        path: tmp.path().join("nothing"),
    });
    ctrl_z(&mut app);
    assert_eq!(app.status.as_deref(), Some("작업 진행 중"));
    assert_eq!(app.undo.len(), 1, "nothing popped");
    release(&mut app);
    wait_idle(&mut app);
    assert_eq!(app.undo.len(), 3, "mkdir + one entry per finished move");
    ctrl_z(&mut app);
    wait_idle(&mut app);
    assert!(
        tmp.path().join("src/c.txt").exists(),
        "the last job is undone first"
    );
    assert!(!tmp.path().join("src/b.txt").exists());
}

#[test]
fn quit_with_jobs_asks_says_how_many_and_drops_the_waiting_ones() {
    let (tmp, mut app) = fixture_job();
    hold_first(&mut app, &tmp);
    confirm(&mut app, KeyCode::F(5), "b.txt");
    app.give_up_on_jobs();
    press(&mut app, KeyCode::F(10));
    assert!(app.running, "asks first");
    match &app.dialog.as_ref().unwrap().0 {
        Dialog::Choice { message, .. } => {
            let text = message.join(" ");
            assert!(text.contains("실행 중 1개, 대기 1개"), "{text}");
            assert!(text.contains("대기 중인 작업은"), "{text}");
        }
        d => panic!("{d:?}"),
    }
    press(&mut app, KeyCode::Esc);
    assert!(
        app.running && app.queue.waiting() == 1,
        "Esc keeps everything"
    );
    press(&mut app, KeyCode::F(10));
    end_by_force(&mut app);
    assert!(!app.running);
    assert_eq!(app.queue.waiting(), 0);
    assert!(
        app.finish_jobs(Duration::from_secs(30)),
        "the running job stopped"
    );
    assert!(
        !tmp.path().join("dst/b.txt").exists(),
        "the waiting one never ran"
    );
}

#[test]
fn quit_without_jobs_does_not_ask() {
    // HDIR-162: with nothing running it asks like everywhere (and
    // `confirm_quit = false` quits at once, see below)
    let (_t, mut app) = fixture_job();
    press(&mut app, KeyCode::F(10));
    assert!(app.running && quit_text(&app).is_some());
    press(&mut app, KeyCode::Enter);
    assert!(!app.running);
}

#[test]
fn the_list_cancels_one_waiting_job_without_touching_the_others() {
    let (tmp, mut app) = fixture_job();
    fs::write(tmp.path().join("src/c.txt"), "C").unwrap();
    app.panels[0].reload();
    hold_first(&mut app, &tmp);
    confirm(&mut app, KeyCode::F(5), "b.txt");
    confirm(&mut app, KeyCode::F(5), "c.txt");
    press_mods(&mut app, KeyCode::Char('j'), KeyModifiers::ALT);
    assert!(app.job_list.is_some());
    press(&mut app, KeyCode::Down); // job 2 (b.txt)
    press(&mut app, KeyCode::Delete);
    assert_eq!(state_of(&app, 2), State::Cancelled);
    assert_eq!(
        app.queue.running().unwrap().id,
        1,
        "the running job goes on"
    );
    press(&mut app, KeyCode::Esc);
    assert!(app.job_list.is_none());
    release(&mut app);
    wait_idle(&mut app);
    assert!(!tmp.path().join("dst/b.txt").exists());
    assert_eq!(
        fs::read_to_string(tmp.path().join("dst/c.txt")).unwrap(),
        "C"
    );
}

/// Its rows are those of a menu, but a press only goes there.
#[test]
fn the_mouse_goes_to_a_row_of_the_job_list_and_does_no_more() {
    let (tmp, mut app) = fixture_job();
    hold_first(&mut app, &tmp);
    confirm(&mut app, KeyCode::F(5), "b.txt");
    press_mods(&mut app, KeyCode::Char('j'), KeyModifiers::ALT);
    app.mono = super::job_window::fake_mono;
    let rows = draw_app(&mut app, 100, 24);
    super::job_window::advance(1000);
    let row = rows.iter().rposition(|r| r.contains("b.txt")).unwrap();
    let at = ratatui::layout::Rect::new(50, row as u16, 1, 1);
    super::mouse::double_click(&mut app, at);
    assert_eq!(app.list_row(), 1, "{}", rows.join("\n"));
    assert!(app.job_list.is_some() && app.dialog.is_none());
    super::mouse::wheel(&mut app, 50, row as u16, false);
    assert_eq!(app.list_row(), 0);
    // the second row, and Delete, are job 2
    super::job_window::advance(1000);
    super::mouse::double_click(&mut app, at);
    press(&mut app, KeyCode::Delete);
    assert_eq!(state_of(&app, 2), State::Cancelled);
    press(&mut app, KeyCode::Esc);
    release(&mut app);
    wait_idle(&mut app);
}

#[test]
fn the_list_cancels_the_running_job_and_the_next_one_starts() {
    let (tmp, mut app) = fixture_job();
    hold_first(&mut app, &tmp);
    confirm(&mut app, KeyCode::F(5), "b.txt");
    press_mods(&mut app, KeyCode::Char('j'), KeyModifiers::ALT);
    press(&mut app, KeyCode::Delete); // row 0 = the running job
    press(&mut app, KeyCode::Esc);
    wait_idle(&mut app);
    assert_eq!(state_of(&app, 1), State::Cancelled);
    assert_eq!(state_of(&app, 2), State::Done);
    assert_eq!(
        fs::read_to_string(tmp.path().join("dst/b.txt")).unwrap(),
        "B"
    );
}

#[test]
fn a_move_queued_behind_a_copy_of_the_same_file_gives_the_by_hand_result() {
    let (tmp, mut app) = fixture_job();
    let dst2 = tmp.path().join("dst2");
    fs::create_dir(&dst2).unwrap();
    hold_first(&mut app, &tmp); // job 1: copy a.txt over dst/a.txt
    focus(&mut app, "a.txt");
    press(&mut app, KeyCode::F(6));
    if let Some((Dialog::Input { value, cursor, .. }, _)) = app.dialog.as_mut() {
        *value = dst2.to_string_lossy().into_owned();
        *cursor = value.chars().count();
    }
    press(&mut app, KeyCode::Enter); // job 2: move a.txt to dst2
    assert_eq!(app.queue.waiting(), 1);
    app.job
        .as_ref()
        .unwrap()
        .handle
        .answer(ConflictAnswer::Overwrite);
    wait_idle(&mut app);
    assert_eq!(
        fs::read_to_string(tmp.path().join("dst/a.txt")).unwrap(),
        "A"
    );
    assert_eq!(fs::read_to_string(dst2.join("a.txt")).unwrap(), "A");
    assert!(
        !tmp.path().join("src/a.txt").exists(),
        "moved after the copy"
    );
    assert_eq!(
        (state_of(&app, 1), state_of(&app, 2)),
        (State::Done, State::Done)
    );
    assert_eq!(app.undo.len(), 1, "only the move can be undone");
}

#[test]
fn the_list_cursor_stays_on_its_job_when_rows_move() {
    let (tmp, mut app) = fixture_job();
    fs::write(tmp.path().join("src/c.txt"), "C").unwrap();
    fs::write(tmp.path().join("dst/b.txt"), "OLDB").unwrap();
    app.panels[0].reload();
    app.panels[1].reload();
    hold_first(&mut app, &tmp);
    confirm(&mut app, KeyCode::F(5), "b.txt"); // job 2 asks too
    confirm(&mut app, KeyCode::F(5), "c.txt"); // job 3
    press_mods(&mut app, KeyCode::Char('j'), KeyModifiers::ALT);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down); // on job 3
    release(&mut app); // job 1 ends: the rows reorder, job 2 asks
    let start = Instant::now();
    while !app.queue.running().is_some_and(|j| j.id == 2 && j.asking) {
        app.tick();
        assert!(start.elapsed() < Duration::from_secs(30));
    }
    assert!(app.dialog.is_none(), "the open list is not interrupted");
    let text = draw_text(&mut app, 80, 24);
    assert!(text.contains("Enter: 답하기"), "{text}");
    press(&mut app, KeyCode::Delete);
    assert_eq!(
        state_of(&app, 3),
        State::Cancelled,
        "the job under the cursor"
    );
    assert_eq!(state_of(&app, 2), State::Running);
    let said = app.status.clone().unwrap();
    assert!(said.contains("대기 작업을 취소함"), "{said}");
    press(&mut app, KeyCode::Esc);
    app.tick();
    assert!(app.dialog.is_none(), "not asked over the panel by itself");
    press_mods(&mut app, KeyCode::Char('j'), KeyModifiers::ALT);
    press(&mut app, KeyCode::Enter);
    assert!(app.dialog.is_some(), "asked when the user opens it");
    press(&mut app, KeyCode::Char('s'));
    wait_idle(&mut app);
    assert!(!tmp.path().join("dst/c.txt").exists());
}

#[test]
fn cancelling_a_running_delete_from_the_list_says_it_cannot_be() {
    let released = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("src");
    fs::create_dir_all(&src).unwrap();
    fs::write(src.join("f.txt"), "x").unwrap();
    let fake = Arc::new(FakeTrash::new());
    *fake.gate.lock().unwrap() = Some(Arc::clone(&released));
    let mut app = App::with_trash(src.clone(), src, fake);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::F(8));
    press(&mut app, KeyCode::Enter);
    assert!(app.task.is_some());
    // quitting says a running delete is not stopped
    app.give_up_on_jobs();
    press(&mut app, KeyCode::F(10));
    match &app.dialog.as_ref().unwrap().0 {
        Dialog::Choice { message, .. } => {
            let text = message.join(" ");
            assert!(text.contains("삭제는 중간에 멈출 수 없어"), "{message:?}");
        }
        d => panic!("{d:?}"),
    }
    press(&mut app, KeyCode::Esc);
    press_mods(&mut app, KeyCode::Char('j'), KeyModifiers::ALT);
    press(&mut app, KeyCode::Delete);
    assert_eq!(
        app.status.as_deref(),
        Some("삭제는 시작된 뒤에는 취소할 수 없음")
    );
    assert_eq!(app.queue.running().unwrap().state, State::Running);
    released.store(true, std::sync::atomic::Ordering::SeqCst);
    press(&mut app, KeyCode::Esc);
    wait_idle(&mut app);
}

#[test]
fn failed_jobs_stay_in_the_list_until_it_is_dismissed() {
    let (tmp, mut app) = fixture_job();
    hold_first(&mut app, &tmp);
    confirm(&mut app, KeyCode::F(6), "b.txt");
    fs::remove_file(tmp.path().join("src/b.txt")).unwrap();
    release(&mut app);
    wait_idle(&mut app);
    assert!(app.queue.has_problem());
    assert_eq!(
        app.with_queue_note("x".into()),
        "x · 문제 2",
        "the skip counts too"
    );
    app.dismiss_failures(); // its box is read
    // the running line says so while jobs go on; the list shows it
    press_mods(&mut app, KeyCode::Char('j'), KeyModifiers::ALT);
    press(&mut app, KeyCode::Char('j')); // not a list key: ignored
    assert!(app.job_list.is_some());
    let text = draw_text(&mut app, 80, 24);
    assert!(text.contains("#2") && text.contains("실패"), "{text}");
    press(&mut app, KeyCode::Esc);
    assert!(!app.queue.has_finished(), "dismissed with the list");
}

#[test]
fn the_status_line_shows_progress_how_many_wait_and_problems() {
    let (tmp, mut app) = fixture_job();
    hold_first(&mut app, &tmp);
    confirm(&mut app, KeyCode::F(5), "b.txt");
    confirm(&mut app, KeyCode::F(5), "b.txt");
    let line = app.job.as_ref().unwrap().view.status_line();
    assert_eq!(
        app.with_queue_note(line.clone()),
        format!("{line} · 대기 2")
    );
    crate::i18n::with_lang(crate::i18n::Lang::En, || {
        assert_eq!(
            app.with_queue_note("Copying 0/1".into()),
            "Copying 0/1 · 2 waiting"
        );
    });
    // 80 columns: the whole line fits on the status row
    app.status = Some(app.with_queue_note("복사 중 3/10 · 45% · 한글 파일 이름.txt".into()));
    let text = draw_text(&mut app, 80, 24);
    let row = text
        .lines()
        .find(|l| l.contains("복사 중 3/10"))
        .expect("status row");
    assert!(row.contains("· 대기 2"), "{row}");
    assert!(
        unicode_width::UnicodeWidthStr::width(row.trim_end()) <= 80,
        "{row}"
    );
}

#[test]
fn selection_is_cleared_for_the_queued_sources_only() {
    let (tmp, mut app) = fixture_job();
    fs::write(tmp.path().join("src/c.txt"), "C").unwrap();
    app.panels[0].reload();
    hold_first(&mut app, &tmp);
    // select b.txt, queue its copy; then select c.txt (not queued)
    focus(&mut app, "b.txt");
    press(&mut app, KeyCode::Char(' '));
    press(&mut app, KeyCode::F(5));
    press(&mut app, KeyCode::Enter);
    focus(&mut app, "c.txt");
    press(&mut app, KeyCode::Char(' '));
    let cursor = app.panels[0].cursor;
    release(&mut app);
    wait_idle(&mut app);
    // b.txt was copied (and unselected); c.txt stays selected
    let sel = &app.panels[0].selected;
    assert!(
        !sel.contains(OsStr::new("b.txt")) && sel.contains(OsStr::new("c.txt")),
        "{sel:?}"
    );
    assert_eq!(app.panels[0].cursor, cursor, "the cursor stays");
}

#[test]
fn mkdir_rename_and_config_are_still_refused_while_jobs_wait() {
    let (tmp, mut app) = fixture_job();
    hold_first(&mut app, &tmp);
    confirm(&mut app, KeyCode::F(5), "b.txt");
    press(&mut app, KeyCode::F(7));
    type_str(&mut app, "nope");
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.status.as_deref(), Some("작업 진행 중"));
    assert!(!tmp.path().join("src/nope").exists());
    stop_job(&mut app);
    wait_idle(&mut app);
}

#[test]
fn the_line_has_a_limit_and_says_so() {
    let (tmp, mut app) = fixture_job();
    hold_first(&mut app, &tmp);
    for _ in 0..tasks::WAITING_CAP {
        confirm(&mut app, KeyCode::F(5), "b.txt");
    }
    assert_eq!(app.queue.waiting(), tasks::WAITING_CAP);
    confirm(&mut app, KeyCode::F(5), "b.txt");
    assert!(
        app.status.as_deref().unwrap().contains("가득"),
        "{:?}",
        app.status
    );
    assert_eq!(app.queue.waiting(), tasks::WAITING_CAP);
    stop_job(&mut app);
    app.queue.drop_waiting();
    wait_idle(&mut app);
}

// ---- review round: data-loss sequences ----

use std::cell::Cell;

thread_local! {
    static NOW_MS: Cell<u64> = const { Cell::new(1_000_000) };
}

pub(super) fn advance(ms: u64) {
    NOW_MS.with(|n| n.set(n.get() + ms));
}

fn fake_mono() -> Instant {
    static BASE: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    // (ahead of the start of every later test's app)
    let base = BASE.get_or_init(|| Instant::now() + Duration::from_secs(36_000));
    *base + Duration::from_millis(NOW_MS.with(Cell::get))
}

/// Wait until a job's question is waiting, then open it the way a
/// user does: Alt+J (a no-op when it opened by itself).
fn open_question(app: &mut App) {
    let start = Instant::now();
    while app.dialog.is_none() && app.pending_conflict.is_none() && app.pending_large.is_none() {
        app.tick();
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "no question came"
        );
    }
    if app.dialog.is_none() {
        press_mods(app, KeyCode::Char('j'), KeyModifiers::ALT);
        press(app, KeyCode::Enter); // on the asking job's row
        app.tick();
    }
    assert!(app.dialog.is_some(), "the question did not open");
}

fn wait_pending_question(app: &mut App) {
    let start = Instant::now();
    while app.pending_conflict.is_none() && app.dialog.is_none() {
        app.tick();
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "no question came"
        );
    }
}

fn select_names(app: &mut App, names: &[&str]) {
    for n in names {
        focus(app, n);
        press(app, KeyCode::Char(' '));
    }
}

fn with_dst_dir_d(app: &mut App, tmp: &TempDir, inner: Option<&str>) {
    let d = tmp.path().join("dst/d");
    fs::create_dir(&d).unwrap();
    if let Some(text) = inner {
        fs::write(d.join("inner.txt"), text).unwrap();
    }
    app.panels[1].reload();
}

// H1: a delete is held behind any job that left a source undone

#[test]
fn one_skip_on_a_newer_file_holds_the_delete_of_the_source_folder() {
    let (tmp, mut app, fake) = app_with_dir_and_fake_trash();
    with_dst_dir_d(&mut app, &tmp, Some("NEWER"));
    hold_a_txt(&mut app);
    confirm(&mut app, KeyCode::F(5), "d"); // job 2 asks about inner.txt
    focus(&mut app, "d");
    press(&mut app, KeyCode::F(8));
    press(&mut app, KeyCode::Enter); // job 3
    release(&mut app);
    open_question(&mut app);
    press(&mut app, KeyCode::Char('s')); // Skip
    wait_idle(&mut app);
    assert_eq!(state_of(&app, 2), State::Partial);
    assert_eq!(state_of(&app, 3), State::Cancelled);
    assert!(tmp.path().join("src/d/inner.txt").exists());
    assert!(fake.trashed.lock().unwrap().is_empty());
}

#[test]
fn a_clean_copy_does_not_hold_the_delete_that_follows_it() {
    let (tmp, mut app, fake) = app_with_dir_and_fake_trash();
    hold_a_txt(&mut app);
    confirm(&mut app, KeyCode::F(5), "d");
    focus(&mut app, "d");
    press(&mut app, KeyCode::F(8));
    press(&mut app, KeyCode::Enter);
    release(&mut app);
    wait_idle(&mut app);
    assert_eq!(state_of(&app, 2), State::Done);
    assert_eq!(state_of(&app, 3), State::Done);
    assert!(tmp.path().join("dst/d/inner.txt").exists());
    assert_eq!(fake.trashed.lock().unwrap().len(), 1);
}

fn report(outcome: OpOutcome) -> OpReport {
    OpReport {
        outcome,
        ..OpReport::failed("")
    }
}

fn ends(exact: bool, paths: &[&str], r: &OpReport) -> (State, Vec<PathBuf>) {
    let paths: Vec<PathBuf> = paths.iter().map(PathBuf::from).collect();
    let e = ending(exact, exact, &paths, r);
    (e.state, e.hold)
}

#[test]
fn how_a_job_ends_decides_what_it_holds() {
    let all = vec![PathBuf::from("/s/a"), PathBuf::from("/s/b")];
    // clean: nothing held
    let mut r = report(OpOutcome::Done);
    r.done_sources = all.clone();
    assert_eq!(ends(true, &["/s/a", "/s/b"], &r), (State::Done, vec![]));
    // a source not in done_sources (a FIFO, a special file)
    r.done_sources = vec![PathBuf::from("/s/a")];
    assert_eq!(
        ends(true, &["/s/a", "/s/b"], &r),
        (State::Partial, vec![PathBuf::from("/s/b")])
    );
    // anything skipped, partial or changed: every overlap is held
    for set in [
        |r: &mut OpReport| r.skipped = 1,
        |r: &mut OpReport| r.partial = 1,
        |r: &mut OpReport| r.changed = 1,
    ] {
        let mut r = report(OpOutcome::Done);
        r.done_sources = all.clone();
        set(&mut r);
        assert_eq!(
            ends(true, &["/s/a", "/s/b"], &r),
            (State::Partial, all.clone())
        );
    }
    // a report that can be trusted source by source: a skip holds
    // the source it was in and no other
    let mut r = report(OpOutcome::Done);
    r.done_sources = vec![PathBuf::from("/s/a")];
    r.skipped = 1;
    assert_eq!(
        ends(true, &["/s/a", "/s/b"], &r),
        (State::Partial, vec![PathBuf::from("/s/b")])
    );
    // one that cannot (a transfer): everything stays held
    let paths = [PathBuf::from("/s/a"), PathBuf::from("/s/b")];
    assert_eq!(ending(true, false, &paths, &r).hold, paths.to_vec());
    // an extraction names the archive; refused entries are skipped ones
    let mut r = report(OpOutcome::Done);
    r.skipped = 2;
    assert_eq!(
        ends(false, &["/s/z.zip"], &r),
        (State::Partial, vec![PathBuf::from("/s/z.zip")])
    );
    let clean = report(OpOutcome::Done);
    assert_eq!(ends(false, &["/s/z.zip"], &clean), (State::Done, vec![]));
    // failed and cancelled hold everything
    for o in [OpOutcome::Cancelled, OpOutcome::Failed("x".into())] {
        let r = report(o);
        assert_eq!(ends(true, &["/s/a"], &r).1, vec![PathBuf::from("/s/a")]);
    }
}

// H2: a question never opens by itself over a plain panel

#[test]
fn a_question_waits_while_the_properties_popup_is_open() {
    let (tmp, mut app) = fixture_job();
    fs::write(tmp.path().join("dst/b.txt"), "OLDB").unwrap();
    app.panels[1].reload();
    hold_first(&mut app, &tmp);
    confirm(&mut app, KeyCode::F(5), "b.txt");
    release(&mut app);
    wait_pending_question(&mut app);
    press_mods(&mut app, KeyCode::Char('i'), KeyModifiers::ALT);
    assert!(app.props.open.is_some());
    app.ask_fresh = app.job.as_ref().map(|j| j.id);
    app.tick();
    assert!(app.dialog.is_none(), "opened over the popup");
    press(&mut app, KeyCode::Esc);
    assert!(app.props.open.is_none());
    app.ask_fresh = app.job.as_ref().map(|j| j.id);
    app.tick();
    assert!(app.dialog.is_some(), "asked once the popup is closed");
}

#[test]
fn a_question_that_comes_later_waits_for_alt_j_and_stray_keys_do_nothing() {
    let (tmp, mut app) = fixture_job();
    fs::write(tmp.path().join("dst/b.txt"), "OLDB").unwrap();
    app.panels[1].reload();
    hold_first(&mut app, &tmp);
    confirm(&mut app, KeyCode::F(5), "b.txt");
    release(&mut app);
    wait_pending_question(&mut app); // job 2 asks about b.txt
    app.tick();
    assert!(app.dialog.is_none(), "not opened over the panel");
    let text = draw_text(&mut app, 80, 24);
    assert!(text.contains("작업 #2") && text.contains("\\ w"), "{text}");
    // keys that would answer it do nothing to it
    for (code, mods) in [
        (KeyCode::Tab, KeyModifiers::NONE),
        (KeyCode::Right, KeyModifiers::NONE),
        (KeyCode::Enter, KeyModifiers::NONE),
        (KeyCode::Char('o'), KeyModifiers::NONE),
        (KeyCode::Char('o'), KeyModifiers::CONTROL),
        // (Esc is left out: on a plain panel it stops the running job)
    ] {
        press_mods(&mut app, code, mods);
        app.tick();
    }
    assert_eq!(
        fs::read_to_string(tmp.path().join("dst/b.txt")).unwrap(),
        "OLDB"
    );
    // progress messages do not erase the notice
    app.status = Some("복사 중 1/1".into());
    let text = draw_text(&mut app, 80, 24);
    assert!(text.contains("작업 #2") && text.contains("\\ w"), "{text}");
    // Alt+J lists the jobs; Enter on the asking one opens its question
    press_mods(&mut app, KeyCode::Char('j'), KeyModifiers::ALT);
    assert!(app.dialog.is_none() && app.job_list.is_some());
    press(&mut app, KeyCode::Enter);
    match &app.dialog.as_ref().expect("opened by Alt+J").0 {
        Dialog::Choice { message, .. } => {
            assert!(message[1].starts_with("작업 #2:"), "{message:?}")
        }
        d => panic!("{d:?}"),
    }
    press(&mut app, KeyCode::Char('s'));
    wait_idle(&mut app);
    assert_eq!(
        fs::read_to_string(tmp.path().join("dst/b.txt")).unwrap(),
        "OLDB"
    );
}

#[test]
fn a_question_right_after_confirming_opens_at_once_and_ignores_keys_in_flight() {
    let (tmp, mut app) = fixture_job();
    fs::write(tmp.path().join("dst/a.txt"), "OLD").unwrap();
    app.panels[1].reload();
    app.mono = fake_mono;
    app.ask_guard = Duration::from_millis(300);
    confirm(&mut app, KeyCode::F(5), "a.txt");
    wait_dialog(&mut app);
    // the user's next keys were already on their way
    for code in [KeyCode::Right, KeyCode::Enter, KeyCode::Char('o')] {
        press(&mut app, code);
    }
    assert!(app.dialog.is_some(), "still asking");
    assert_eq!(
        fs::read_to_string(tmp.path().join("dst/a.txt")).unwrap(),
        "OLD"
    );
    advance(301);
    press(&mut app, KeyCode::Char('o'));
    wait_idle(&mut app);
    assert_eq!(
        fs::read_to_string(tmp.path().join("dst/a.txt")).unwrap(),
        "A"
    );
}

#[test]
fn a_second_question_of_the_same_job_opens_while_the_user_answers() {
    let (tmp, mut app) = fixture_job();
    for n in ["a.txt", "b.txt"] {
        fs::write(tmp.path().join("dst").join(n), "OLD").unwrap();
    }
    app.panels[1].reload();
    select_names(&mut app, &["a.txt", "b.txt"]);
    press(&mut app, KeyCode::F(5));
    press(&mut app, KeyCode::Enter);
    wait_dialog(&mut app);
    press(&mut app, KeyCode::Char('s'));
    let start = Instant::now();
    while app.job.is_some() && app.dialog.is_none() {
        app.tick();
        assert!(start.elapsed() < Duration::from_secs(30));
    }
    assert!(app.dialog.is_some(), "the next conflict follows the answer");
    press(&mut app, KeyCode::Char('s'));
    wait_idle(&mut app);
}

#[test]
fn control_and_alt_letters_do_not_answer_a_choice() {
    let (tmp, mut app) = fixture_job();
    start_conflict(&mut app, &tmp);
    press_mods(&mut app, KeyCode::Char('o'), KeyModifiers::CONTROL);
    // not an answer: the question goes back to waiting
    assert!(app.dialog.is_none() && app.pending_conflict.is_some());
    press_mods(&mut app, KeyCode::Char('j'), KeyModifiers::ALT);
    press(&mut app, KeyCode::Enter);
    press_mods(&mut app, KeyCode::Char('o'), KeyModifiers::ALT);
    assert!(app.dialog.is_none() && app.pending_conflict.is_some());
    press_mods(&mut app, KeyCode::Char('j'), KeyModifiers::ALT);
    press(&mut app, KeyCode::Enter);
    assert!(app.dialog.is_some());
    press(&mut app, KeyCode::Char('s'));
    wait_idle(&mut app);
    assert_eq!(
        fs::read_to_string(tmp.path().join("dst/a.txt")).unwrap(),
        "OLD"
    );
}

// M1: the selection moves with the job

#[test]
fn the_selection_of_queued_items_is_cleared_when_the_job_is_confirmed() {
    let (tmp, mut app) = fixture_job();
    hold_first(&mut app, &tmp);
    select_names(&mut app, &["b.txt"]);
    press(&mut app, KeyCode::F(5));
    press(&mut app, KeyCode::Enter);
    assert!(
        app.panels[0].selected.is_empty(),
        "{:?}",
        app.panels[0].selected
    );
    assert_eq!(app.queue.waiting(), 1);
    stop_job(&mut app);
    wait_idle(&mut app);
}

fn confirm_to(app: &mut App, key: KeyCode, target: &str) {
    press(app, key);
    if let Some((Dialog::Input { value, cursor, .. }, _)) = app.dialog.as_mut() {
        *value = target.to_string();
        *cursor = value.chars().count();
    }
    press(app, KeyCode::Enter);
}

#[test]
fn items_come_back_selected_when_their_job_fails() {
    let (_tmp, mut app) = fixture_job();
    select_names(&mut app, &["a.txt", "b.txt"]);
    confirm_to(&mut app, KeyCode::F(5), "no-such-folder");
    assert!(app.panels[0].selected.is_empty(), "cleared at confirmation");
    wait_idle(&mut app);
    let sel = &app.panels[0].selected;
    assert!(
        sel.contains(OsStr::new("a.txt")) && sel.contains(OsStr::new("b.txt")),
        "{sel:?}"
    );
}

#[test]
fn they_do_not_come_back_over_a_newer_selection() {
    let (tmp, mut app) = fixture_job();
    fs::write(tmp.path().join("src/c.txt"), "C").unwrap();
    app.panels[0].reload();
    hold_first(&mut app, &tmp);
    select_names(&mut app, &["b.txt"]);
    confirm_to(&mut app, KeyCode::F(5), "no-such-folder");
    select_names(&mut app, &["c.txt"]); // something else, meanwhile
    release(&mut app);
    wait_idle(&mut app);
    let sel = &app.panels[0].selected;
    assert!(
        sel.contains(OsStr::new("c.txt")) && !sel.contains(OsStr::new("b.txt")),
        "{sel:?}"
    );
}

#[test]
fn a_cancelled_waiting_job_gives_its_selection_back() {
    let (tmp, mut app) = fixture_job();
    hold_first(&mut app, &tmp);
    select_names(&mut app, &["b.txt"]);
    press(&mut app, KeyCode::F(5));
    press(&mut app, KeyCode::Enter);
    press_mods(&mut app, KeyCode::Char('j'), KeyModifiers::ALT);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Delete);
    assert!(app.panels[0].selected.contains(OsStr::new("b.txt")));
    press(&mut app, KeyCode::Esc);
    stop_job(&mut app);
    wait_idle(&mut app);
}

// M2: a delete confirmed after an overlapping job went wrong

#[test]
fn a_delete_confirmed_after_a_failed_copy_of_it_asks_again() {
    let (tmp, mut app, fake) = app_with_dir_and_fake_trash();
    focus(&mut app, "a.txt");
    confirm_to(&mut app, KeyCode::F(5), "no-such-folder"); // copy a.txt: fails
    wait_idle(&mut app);
    app.dismiss_failures(); // its box is read
    assert_eq!(state_of(&app, 1), State::Failed);
    focus(&mut app, "a.txt");
    press(&mut app, KeyCode::F(8));
    press(&mut app, KeyCode::Enter);
    match &app.dialog.as_ref().expect("asks again").0 {
        Dialog::Choice {
            message, selected, ..
        } => {
            assert!(message.iter().any(|m| m.contains("#1")), "{message:?}");
            assert_eq!(*selected, 0, "the default is Cancel");
        }
        d => panic!("{d:?}"),
    }
    // a double Enter on F8 does not pass both questions
    press(&mut app, KeyCode::Enter);
    assert!(app.dialog.is_none() && app.queue.active() == 0);
    assert!(fake.trashed.lock().unwrap().is_empty());
    assert!(fake.trashed.lock().unwrap().is_empty());
    assert!(tmp.path().join("src/a.txt").exists());
    assert_eq!(app.queue.active(), 0, "nothing was queued");
    // on a second, deliberate yes it goes on
    focus(&mut app, "a.txt");
    press(&mut app, KeyCode::F(8));
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Enter);
    wait_idle(&mut app);
    assert!(!tmp.path().join("src/a.txt").exists());
}

#[test]
fn a_delete_of_something_else_does_not_ask() {
    let (tmp, mut app, _fake) = app_with_dir_and_fake_trash();
    focus(&mut app, "a.txt");
    confirm_to(&mut app, KeyCode::F(5), "no-such-folder");
    wait_idle(&mut app);
    app.dismiss_failures(); // its box is read
    assert_eq!(state_of(&app, 1), State::Failed);
    focus(&mut app, "d");
    press(&mut app, KeyCode::F(8));
    press(&mut app, KeyCode::Enter);
    assert!(app.dialog.is_none());
    wait_idle(&mut app);
    assert!(!tmp.path().join("src/d").exists());
}

// M4: overlap is by where the paths really are

#[cfg(unix)]
#[test]
fn a_delete_spelled_through_a_link_is_held_behind_a_stopped_copy_of_the_real_folder() {
    let (tmp, mut app, fake) = app_with_dir_and_fake_trash();
    hold_a_txt(&mut app); // job 1: copy src/a.txt, held at its question
    let link = tmp.path().join("lnk");
    std::os::unix::fs::symlink(tmp.path().join("src"), &link).unwrap();
    let paths = vec![link.join("a.txt")];
    let what = What::Trash {
        paths: paths.clone(),
        expect: Vec::new(),
        blockers: Default::default(),
    };
    app.enqueue(Plan::new(
        tasks::Kind::Trash,
        "a.txt".into(),
        "휴지통".into(),
        paths,
        what,
        JobKind::Copy,
    ));
    assert_eq!(app.queue.waiting(), 1);
    app.job.as_mut().unwrap().handle.cancel();
    wait_idle(&mut app);
    assert_eq!(state_of(&app, 1), State::Cancelled);
    assert_eq!(state_of(&app, 2), State::Cancelled, "held");
    assert!(fake.trashed.lock().unwrap().is_empty());
    assert!(tmp.path().join("src/a.txt").exists());
}

// ---- second review ----

#[test]
fn a_question_opened_from_the_list_lets_the_next_ones_of_that_job_open_at_once() {
    let (tmp, mut app) = fixture_job();
    let more = ["b.txt", "c.txt", "d.txt"];
    fs::write(tmp.path().join("src/c.txt"), "C").unwrap();
    fs::write(tmp.path().join("src/d.txt"), "D").unwrap();
    for n in ["a.txt", "b.txt", "c.txt", "d.txt"] {
        fs::write(tmp.path().join("dst").join(n), "OLD").unwrap();
    }
    app.panels[0].reload();
    app.panels[1].reload();
    hold_first(&mut app, &tmp); // job 1 holds the slot
    select_names(&mut app, &["a.txt", "b.txt", "c.txt", "d.txt"]);
    press(&mut app, KeyCode::F(5));
    press(&mut app, KeyCode::Enter); // job 2: four conflicts, waits
    release(&mut app);
    open_question(&mut app); // Alt+J, Enter: the first one
    for _ in 0..=more.len() {
        press(&mut app, KeyCode::Char('s'));
        let start = Instant::now();
        while app.job.is_some() && app.dialog.is_none() {
            app.tick();
            assert!(start.elapsed() < Duration::from_secs(30));
        }
        if app.job.is_none() {
            break;
        }
        assert!(app.dialog.is_some(), "the next one opens at once");
    }
    wait_idle(&mut app);
}

#[test]
fn a_key_pressed_in_between_stops_the_questions_opening_by_themselves() {
    let (tmp, mut app) = fixture_job();
    fs::write(tmp.path().join("src/c.txt"), "C").unwrap();
    for n in ["a.txt", "b.txt", "c.txt"] {
        fs::write(tmp.path().join("dst").join(n), "OLD").unwrap();
    }
    app.panels[0].reload();
    app.panels[1].reload();
    hold_first(&mut app, &tmp);
    select_names(&mut app, &["a.txt", "b.txt", "c.txt"]);
    press(&mut app, KeyCode::F(5));
    press(&mut app, KeyCode::Enter);
    release(&mut app);
    open_question(&mut app);
    press(&mut app, KeyCode::Char('s'));
    // the user does something else instead of waiting
    app.dialog = None;
    press(&mut app, KeyCode::Down);
    let start = Instant::now();
    while app.pending_conflict.is_none() && app.job.is_some() {
        app.tick();
        assert!(start.elapsed() < Duration::from_secs(30));
    }
    app.tick();
    assert!(app.dialog.is_none(), "waits for Alt+J again");
    press_mods(&mut app, KeyCode::Char('j'), KeyModifiers::ALT);
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Char('c')); // the Cancel button
    wait_idle(&mut app);
}

#[test]
fn a_follow_up_question_has_the_whole_guard_too() {
    let (tmp, mut app) = fixture_job();
    for n in ["a.txt", "b.txt"] {
        fs::write(tmp.path().join("dst").join(n), "OLD").unwrap();
    }
    app.panels[1].reload();
    app.mono = fake_mono;
    app.ask_guard = Duration::from_millis(400);
    select_names(&mut app, &["a.txt", "b.txt"]);
    press(&mut app, KeyCode::F(5));
    press(&mut app, KeyCode::Enter);
    wait_dialog(&mut app);
    advance(401);
    press(&mut app, KeyCode::Char('s'));
    let start = Instant::now();
    while app.job.is_some() && app.dialog.is_none() {
        app.tick();
        assert!(start.elapsed() < Duration::from_secs(30));
    }
    assert!(app.dialog.is_some());
    advance(150); // far short of the guard
    press(&mut app, KeyCode::Char('c')); // another key than the last answer
    assert!(app.dialog.is_some(), "swallowed");
    advance(401);
    press(&mut app, KeyCode::Char('c'));
    wait_idle(&mut app);
}

#[test]
fn a_question_long_after_an_answer_gets_the_full_guard_again() {
    let (tmp, mut app) = fixture_job();
    for n in ["a.txt", "b.txt"] {
        fs::write(tmp.path().join("dst").join(n), "OLD").unwrap();
    }
    app.panels[1].reload();
    app.mono = fake_mono;
    app.ask_guard = Duration::from_millis(400);
    select_names(&mut app, &["a.txt", "b.txt"]);
    press(&mut app, KeyCode::F(5));
    press(&mut app, KeyCode::Enter);
    wait_dialog(&mut app);
    advance(401);
    press(&mut app, KeyCode::Char('s'));
    advance(3000); // the next question comes a long time after the answer
    let start = Instant::now();
    while app.job.is_some() && app.dialog.is_none() {
        app.tick();
        assert!(start.elapsed() < Duration::from_secs(30));
    }
    assert!(app.dialog.is_some());
    advance(150);
    press(&mut app, KeyCode::Char('s')); // a key in flight: swallowed
    assert!(app.dialog.is_some(), "still asking");
    advance(401); // the swallowed key restarted the guard
    press(&mut app, KeyCode::Char('s'));
    wait_idle(&mut app);
}

#[test]
fn a_long_name_is_shortened_so_the_target_path_label_always_shows() {
    for lang in [crate::i18n::Lang::Ko, crate::i18n::Lang::En] {
        crate::i18n::with_lang(lang, || {
            let (tmp, mut app) = fixture_job();
            let long = "아주아주 긴 한글 파일 이름 ".repeat(5) + ".txt";
            fs::write(tmp.path().join("src").join(&long), "L").unwrap();
            app.panels[0].reload();
            for pick in [vec![long.as_str()], vec![long.as_str(), "a.txt"]] {
                select_names(&mut app, &pick);
                press(&mut app, KeyCode::F(5));
                let text = draw_text(&mut app, 80, 24);
                let label = if lang == crate::i18n::Lang::Ko {
                    "대상 경로"
                } else {
                    "target path"
                };
                assert!(text.contains(label), "{text}");
                press(&mut app, KeyCode::Esc);
                app.panels[0].selected.clear();
            }
        });
    }
}

// ---- the guard slides; keys that are no answer put the question back ----

const GUARD: u64 = 400;

/// A copy of a.txt over an existing one: the question opens by itself
/// right after the confirmation, with the real guard on the injected
/// clock.
pub(super) fn question_at_t0() -> (TempDir, App) {
    let (tmp, mut app) = fixture_job();
    fs::write(tmp.path().join("dst/a.txt"), "OLD").unwrap();
    app.panels[1].reload();
    app.mono = fake_mono;
    app.ask_guard = Duration::from_millis(GUARD);
    confirm(&mut app, KeyCode::F(5), "a.txt");
    wait_dialog(&mut app);
    assert!(matches!(app.dialog, Some((_, PendingAction::Conflict))));
    (tmp, app)
}

pub(super) fn dst_a(tmp: &TempDir) -> String {
    fs::read_to_string(tmp.path().join("dst/a.txt")).unwrap()
}

pub(super) fn finish_by_skipping(app: &mut App) {
    advance(GUARD + 1);
    if app.dialog.is_none() {
        press_mods(app, KeyCode::Char('j'), KeyModifiers::ALT);
        press(app, KeyCode::Enter);
    }
    press(app, KeyCode::Char('s'));
    wait_idle(app);
}

#[test]
fn typing_into_a_window_a_key_opened_never_answers_the_question() {
    // Alt+F7 (find files) is not an answer: wherever in the guard it
    // is pressed, the question goes back and the find prompt gets "foo"
    for after in [0u64, 150, 300, 500] {
        let (tmp, mut app) = question_at_t0();
        advance(after);
        press_mods(&mut app, KeyCode::F(7), KeyModifiers::ALT);
        for c in ['f', 'o', 'o'] {
            advance(120);
            press(&mut app, KeyCode::Char(c));
        }
        match &app.dialog.as_ref().expect("the find prompt").0 {
            Dialog::Input { value, .. } => assert_eq!(value, "foo", "after {after}"),
            d => panic!("after {after} ms: {d:?}"),
        }
        assert_eq!(dst_a(&tmp), "OLD", "after {after} ms");
        assert!(app.pending_conflict.is_some(), "waiting, not lost");
        assert!(app.job.is_some());
        press(&mut app, KeyCode::Esc); // closes the find prompt
        finish_by_skipping(&mut app);
        assert_eq!(dst_a(&tmp), "OLD");
    }
}

#[test]
fn ctrl_p_pressed_as_the_question_opens_gets_the_typing_not_the_question() {
    for after in [0u64, 150, 300, 500] {
        let (tmp, mut app) = question_at_t0();
        advance(after);
        press_mods(&mut app, KeyCode::Char('p'), KeyModifiers::CONTROL);
        for c in ['f', 'o', 'o'] {
            advance(120);
            press(&mut app, KeyCode::Char(c));
            app.tick();
        }
        let jump = app.jump.as_ref().expect("the jump popup opened");
        assert_eq!(jump.query, "foo", "after {after} ms");
        assert!(app.dialog.is_none() && app.pending_conflict.is_some());
        assert_eq!(dst_a(&tmp), "OLD", "after {after} ms");
        press(&mut app, KeyCode::Esc);
        finish_by_skipping(&mut app);
        assert_eq!(dst_a(&tmp), "OLD");
    }
}

#[test]
fn a_function_key_or_ctrl_chord_puts_the_question_back_and_does_its_own_thing() {
    for (code, mods) in [
        (KeyCode::F(3), KeyModifiers::NONE),
        (KeyCode::Char('f'), KeyModifiers::CONTROL),
        (KeyCode::F(10), KeyModifiers::NONE),
    ] {
        let (tmp, mut app) = question_at_t0();
        // the red question: only once the jobs hang (HDIR-337)
        app.give_up_on_jobs();
        assert!(app.ask_fresh.is_some());
        press_mods(&mut app, code, mods);
        assert!(
            !matches!(app.dialog, Some((_, PendingAction::Conflict))),
            "{code:?}"
        );
        assert!(app.pending_conflict.is_some(), "{code:?}: still waiting");
        assert!(app.ask_fresh.is_none() && app.ask_wanted.is_none());
        assert!(
            app.queue.running().is_some_and(|j| j.asking),
            "still listed"
        );
        assert!(
            app.ask_notice().is_some_and(|n| n.contains("\\ w")),
            "notice"
        );
        assert_eq!(dst_a(&tmp), "OLD");
        // whatever the key opened is closed again
        app.dialog = None;
        app.viewer = None;
        app.screen = None;
        app.menu = None;
        app.cmdline = None;
        app.search = None;
        app.tree = None;
        app.filter_input = None;
        app.compare = None;
        app.dircmp = None;
        app.rename = None;
        app.job_list = None;
        app.running = true;
        // the job is still blocked and can be answered from the list
        finish_by_skipping(&mut app);
    }
}

#[test]
fn letters_every_120_ms_for_two_seconds_never_answer() {
    let (tmp, mut app) = question_at_t0();
    for i in 0..17 {
        advance(120);
        press(&mut app, KeyCode::Char(['o', 's', 'c'][i % 3]));
        assert!(
            matches!(app.dialog, Some((_, PendingAction::Conflict))),
            "key {i} answered"
        );
    }
    assert_eq!(dst_a(&tmp), "OLD");
    // a pause as long as the guard, then an answer letter works
    advance(GUARD + 1);
    press(&mut app, KeyCode::Char('o'));
    wait_idle(&mut app);
    assert_eq!(dst_a(&tmp), "A");
}

#[test]
fn a_letter_that_is_no_answer_is_a_sign_of_typing_and_restarts_the_guard() {
    let (tmp, mut app) = question_at_t0();
    advance(GUARD + 1); // the guard ran out
    press(&mut app, KeyCode::Char('x')); // no answer: typing
    advance(150);
    press(&mut app, KeyCode::Char('o'));
    assert!(app.dialog.is_some(), "swallowed");
    assert_eq!(dst_a(&tmp), "OLD");
    advance(GUARD + 1);
    press(&mut app, KeyCode::Char('o'));
    wait_idle(&mut app);
    assert_eq!(dst_a(&tmp), "A");
}

#[test]
fn arrows_and_tab_after_the_guard_still_move_the_choice() {
    let (tmp, mut app) = question_at_t0();
    advance(GUARD + 1);
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Left);
    match &app.dialog.as_ref().unwrap().0 {
        Dialog::Choice { selected, .. } => assert_eq!(*selected, 0),
        d => panic!("{d:?}"),
    }
    press(&mut app, KeyCode::Enter); // the default: Skip
    wait_idle(&mut app);
    assert_eq!(dst_a(&tmp), "OLD");
}

#[test]
fn questions_answered_at_a_normal_pace_still_work() {
    let (tmp, mut app) = fixture_job();
    for n in ["a.txt", "b.txt", "c.txt"] {
        fs::write(tmp.path().join("src").join(n), "NEW").unwrap();
        fs::write(tmp.path().join("dst").join(n), "OLD").unwrap();
    }
    app.panels[0].reload();
    app.panels[1].reload();
    app.mono = fake_mono;
    app.ask_guard = Duration::from_millis(GUARD);
    select_names(&mut app, &["a.txt", "b.txt", "c.txt"]);
    press(&mut app, KeyCode::F(5));
    press(&mut app, KeyCode::Enter);
    wait_dialog(&mut app);
    for letter in ['o', 'o', 's'] {
        advance(800); // a person reading the question
        press(&mut app, KeyCode::Char(letter));
        let start = Instant::now();
        while app.job.is_some() && app.dialog.is_none() {
            app.tick();
            assert!(start.elapsed() < Duration::from_secs(30));
        }
    }
    wait_idle(&mut app);
    assert_eq!(dst_a(&tmp), "NEW");
    assert_eq!(
        fs::read_to_string(tmp.path().join("dst/b.txt")).unwrap(),
        "NEW"
    );
    assert_eq!(
        fs::read_to_string(tmp.path().join("dst/c.txt")).unwrap(),
        "OLD"
    );
}

#[test]
fn mouse_paste_and_resize_events_do_not_answer() {
    use crossterm::event::{Event, MouseButton, MouseEvent, MouseEventKind};
    let (tmp, mut app) = question_at_t0();
    advance(GUARD + 1);
    let click = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 3,
        row: 3,
        modifiers: KeyModifiers::NONE,
    };
    app.handle_event(Event::Mouse(click));
    app.handle_event(Event::Paste("o".into()));
    app.handle_event(Event::Resize(100, 30));
    assert!(matches!(app.dialog, Some((_, PendingAction::Conflict))));
    assert_eq!(dst_a(&tmp), "OLD");
    press(&mut app, KeyCode::Char('s'));
    wait_idle(&mut app);
}

#[test]
fn a_large_extraction_question_goes_back_the_same_way() {
    let (tmp, mut app) = fixture_job();
    hold_first(&mut app, &tmp);
    let id = app.job.as_ref().unwrap().id;
    app.pending_large = Some(5 << 30);
    app.ask_fresh = Some(id);
    app.open_pending_conflict();
    assert!(matches!(app.dialog, Some((_, PendingAction::ExtractLarge))));
    press_mods(&mut app, KeyCode::F(7), KeyModifiers::ALT);
    assert!(!matches!(
        app.dialog,
        Some((_, PendingAction::ExtractLarge))
    ));
    assert_eq!(app.pending_large, Some(5 << 30), "waiting, not lost");
    assert!(app.ask_fresh.is_none());
    app.dialog = None;
    app.job.as_mut().unwrap().handle.cancel();
    wait_idle(&mut app);
}

#[test]
fn a_rename_failure_notice_waits_for_a_calm_screen_and_is_not_lost() {
    let (_tmp, mut app) = fixture_job();
    press(&mut app, KeyCode::Char(':')); // the command line has the keys
    assert!(app.cmdline.is_some());
    app.notice_stranded("boom", &[("a.tmp".into(), "a.txt".into())]);
    assert!(app.dialog.is_none(), "not over the command line");
    assert!(app.status.as_deref().unwrap_or("").contains("a.tmp"));
    press(&mut app, KeyCode::Esc);
    app.tick();
    assert!(
        matches!(app.dialog, Some((_, PendingAction::Notice))),
        "shown once the screen is calm"
    );
}

// ---- third review: Tab, bound keys, a held key, a notice at quit ----

fn choice_of(app: &App) -> (Vec<String>, usize) {
    match &app.dialog.as_ref().expect("a question").0 {
        Dialog::Choice {
            options, selected, ..
        } => (options.clone(), *selected),
        d => panic!("{d:?}"),
    }
}

#[test]
fn tab_after_a_pause_goes_to_the_panel_not_to_overwrite_all() {
    for key in [KeyCode::Tab, KeyCode::BackTab] {
        let (tmp, mut app) = question_at_t0();
        advance(500);
        press(&mut app, key);
        press(&mut app, KeyCode::Enter);
        assert!(
            !matches!(app.dialog, Some((_, PendingAction::Conflict))),
            "{key:?}: the question went back to waiting"
        );
        assert!(app.pending_conflict.is_some());
        assert_eq!(dst_a(&tmp), "OLD");
        finish_by_skipping(&mut app);
        assert_eq!(dst_a(&tmp), "OLD");
    }
}

#[test]
fn a_question_opened_from_the_list_lets_tab_move_the_choice_safely() {
    let (tmp, mut app) = question_at_t0();
    press_mods(&mut app, KeyCode::F(7), KeyModifiers::ALT); // back to waiting
    app.dialog = None;
    press_mods(&mut app, KeyCode::Char('j'), KeyModifiers::ALT);
    press(&mut app, KeyCode::Enter);
    assert!(matches!(app.dialog, Some((_, PendingAction::Conflict))));
    press(&mut app, KeyCode::Tab);
    let (opts, sel) = choice_of(&app);
    assert_eq!(
        opts[sel], "모두 건너뛰기",
        "one step from the default is harmless"
    );
    press(&mut app, KeyCode::Enter);
    wait_idle(&mut app);
    assert_eq!(dst_a(&tmp), "OLD");
}

#[test]
fn one_or_two_steps_from_the_default_never_reach_an_overwrite() {
    let (_tmp, mut app) = question_at_t0();
    advance(GUARD + 1);
    let (opts, sel) = choice_of(&app);
    assert_eq!(
        opts,
        [
            "건너뛰기(s)",
            "모두 건너뛰기",
            "취소(c)",
            "덮어쓰기(o)",
            "모두 덮어쓰기"
        ]
    );
    assert_eq!(opts[sel], "건너뛰기(s)");
    // Left does not wrap round to the end
    press(&mut app, KeyCode::Left);
    press(&mut app, KeyCode::Left);
    assert_eq!(choice_of(&app).1, 0);
    for _ in 0..2 {
        press(&mut app, KeyCode::Right);
        let (o, s) = choice_of(&app);
        assert!(!o[s].contains("덮어쓰기"), "{}", o[s]);
    }
    // the letters are the same as before
    press(&mut app, KeyCode::Char('c'));
    wait_idle(&mut app);
}

#[test]
fn the_large_extraction_question_starts_on_the_harmless_answer() {
    let (tmp, mut app) = fixture_job();
    hold_first(&mut app, &tmp);
    let id = app.job.as_ref().unwrap().id;
    app.pending_large = Some(5 << 30);
    app.ask_fresh = Some(id);
    app.open_pending_conflict();
    let (opts, sel) = choice_of(&app);
    assert_eq!(opts, ["취소(c)", "계속(g)"]);
    assert_eq!(sel, 0);
    press(&mut app, KeyCode::Left);
    assert_eq!(choice_of(&app).1, 0, "no wrap onto Go on");
    press(&mut app, KeyCode::Enter);
    wait_idle(&mut app);
    assert!(app.queue.rows().iter().any(|j| j.state == State::Cancelled));
}

#[test]
fn a_key_bound_in_the_panel_is_no_typing_for_the_question() {
    // `:` opens the command line; the `o` that follows is typed there
    let (tmp, mut app) = question_at_t0();
    advance(450);
    press(&mut app, KeyCode::Char(':'));
    assert!(app.cmdline.is_some(), "the colon went to the panel");
    advance(100);
    press(&mut app, KeyCode::Char('o'));
    assert_eq!(app.cmdline.as_ref().unwrap().value, "o");
    assert_eq!(dst_a(&tmp), "OLD");
    press(&mut app, KeyCode::Esc);
    finish_by_skipping(&mut app);
    assert_eq!(dst_a(&tmp), "OLD");
}

#[test]
fn vim_letters_that_move_the_cursor_go_to_the_panel() {
    let (tmp, mut app) = fixture_job();
    let cfg = config_with("[keys]\npreset = \"vim\"\n");
    app.configure(Some(cfg.path().to_path_buf()), Some("truecolor"));
    fs::write(tmp.path().join("dst/a.txt"), "OLD").unwrap();
    app.panels[1].reload();
    app.mono = fake_mono;
    app.ask_guard = Duration::from_millis(GUARD);
    confirm(&mut app, KeyCode::F(5), "a.txt");
    wait_dialog(&mut app);
    advance(500);
    let before = app.panels[0].cursor;
    press(&mut app, KeyCode::Char('j'));
    assert!(
        !matches!(app.dialog, Some((_, PendingAction::Conflict))),
        "j went to the panel"
    );
    assert_ne!(app.panels[0].cursor, before);
    assert_eq!(dst_a(&tmp), "OLD");
    // and an answer letter still belongs to the question
    finish_by_skipping(&mut app);
    assert_eq!(dst_a(&tmp), "OLD");
}

#[test]
fn a_held_key_answers_one_question_not_the_next_ones() {
    let (tmp, mut app) = fixture_job();
    for n in ["a.txt", "b.txt", "c.txt"] {
        fs::write(tmp.path().join("src").join(n), "NEW").unwrap();
        fs::write(tmp.path().join("dst").join(n), "OLD").unwrap();
    }
    app.panels[0].reload();
    app.panels[1].reload();
    app.mono = fake_mono;
    app.ask_guard = Duration::from_millis(GUARD);
    select_names(&mut app, &["a.txt", "b.txt", "c.txt"]);
    press(&mut app, KeyCode::F(5));
    press(&mut app, KeyCode::Enter);
    wait_dialog(&mut app);
    advance(700);
    press(&mut app, KeyCode::Char('o')); // the first answer
    let start = Instant::now();
    while app.job.is_some() && app.dialog.is_none() {
        app.tick();
        assert!(start.elapsed() < Duration::from_secs(30));
    }
    // the key stays down: the first repeat after the delay, then 30 ms
    advance(300);
    press(&mut app, KeyCode::Char('o'));
    for _ in 0..40 {
        advance(30);
        press(&mut app, KeyCode::Char('o'));
    }
    assert!(app.dialog.is_some(), "still asking");
    advance(GUARD + 1);
    press(&mut app, KeyCode::Char('c'));
    wait_idle(&mut app);
    assert_eq!(dst_a(&tmp), "NEW");
    assert_eq!(
        fs::read_to_string(tmp.path().join("dst/b.txt")).unwrap(),
        "OLD"
    );
    assert_eq!(
        fs::read_to_string(tmp.path().join("dst/c.txt")).unwrap(),
        "OLD"
    );
}

#[test]
fn a_rename_notice_still_waiting_at_quit_is_not_lost() {
    let (_tmp, mut app) = fixture_job();
    press(&mut app, KeyCode::Char(':'));
    app.notice_stranded("boom", &[("a.tmp".into(), "a.txt".into())]);
    let left = app.leftover_notices();
    assert_eq!(left.len(), 1, "{left:?}");
    assert!(
        left[0].contains("a.tmp") && left[0].contains("boom"),
        "{left:?}"
    );
    press(&mut app, KeyCode::Esc);
    app.tick();
    assert!(app.leftover_notices().is_empty(), "shown: nothing is left");
}

#[test]
fn a_rename_notice_printed_at_quit_holds_no_terminal_codes() {
    let (_tmp, mut app) = fixture_job();
    press(&mut app, KeyCode::Char(':'));
    app.notice_stranded(
        "bo\nom",
        &[("\u{1b}]0;x\u{7}a".into(), "b\r\nhdir: fake".into())],
    );
    let left = app.leftover_notices();
    assert_eq!(left.len(), 1);
    assert!(!left[0].chars().any(char::is_control), "{left:?}");
}

// N5: the notice does not hide a fresh message

#[test]
fn the_waiting_question_notice_shares_the_line_with_a_message_in_both_languages() {
    for lang in [crate::i18n::Lang::Ko, crate::i18n::Lang::En] {
        crate::i18n::with_lang(lang, || {
            let (tmp, mut app) = fixture_job();
            fs::write(tmp.path().join("dst/b.txt"), "OLDB").unwrap();
            app.panels[1].reload();
            hold_first(&mut app, &tmp);
            confirm(&mut app, KeyCode::F(5), "b.txt");
            release(&mut app);
            wait_pending_question(&mut app);
            app.tick();
            let wide = "새 메시지 ".repeat(30);
            for msg in ["새 메시지", wide.as_str()] {
                app.status = Some(msg.to_string());
                let text = draw_text(&mut app, 80, 24);
                let line = text
                    .lines()
                    .find(|l| l.contains("\\ w"))
                    .unwrap_or_else(|| panic!("no notice: {text}"));
                assert!(line.contains("#2"), "{line}");
                assert!(
                    line.contains("메시지") || line.contains("새"),
                    "the message stays: {line}"
                );
                assert!(unicode_width::UnicodeWidthStr::width(line) <= 80, "{line}");
            }
            press(&mut app, KeyCode::Esc);
            app.queue.drop_waiting();
        });
    }
}

// N4: a folder is held to its kind only

#[test]
fn a_folder_that_lost_an_entry_while_its_delete_waited_is_still_deleted() {
    let (tmp, mut app, fake) = app_with_dir_and_fake_trash();
    hold_a_txt(&mut app);
    focus(&mut app, "d");
    press(&mut app, KeyCode::F(8));
    press(&mut app, KeyCode::Enter); // job 2: delete d, waits
    // something is moved out of it meanwhile: the folder's own time moves
    fs::rename(
        tmp.path().join("src/d/inner.txt"),
        tmp.path().join("moved-out.txt"),
    )
    .unwrap();
    release(&mut app);
    wait_idle(&mut app);
    assert_eq!(state_of(&app, 2), State::Done, "{}", note_of(&app, 2));
    assert_eq!(fake.trashed.lock().unwrap().len(), 1);
}

#[test]
fn a_folder_that_became_a_file_is_not_deleted() {
    let (tmp, mut app, fake) = app_with_dir_and_fake_trash();
    hold_a_txt(&mut app);
    focus(&mut app, "d");
    press(&mut app, KeyCode::F(8));
    press(&mut app, KeyCode::Enter);
    fs::remove_dir_all(tmp.path().join("src/d")).unwrap();
    fs::write(tmp.path().join("src/d"), "now a file").unwrap();
    release(&mut app);
    wait_idle(&mut app);
    assert!(fake.trashed.lock().unwrap().is_empty());
    assert_eq!(state_of(&app, 2), State::Failed);
}

// M4 leftover: spelled through a link, caught by the worker

#[cfg(unix)]
#[test]
fn a_delete_through_a_link_after_a_problem_job_is_stopped_by_the_worker() {
    let (tmp, mut app, fake) = app_with_dir_and_fake_trash();
    focus(&mut app, "a.txt");
    confirm_to(&mut app, KeyCode::F(5), "no-such-folder"); // job 1 fails
    wait_idle(&mut app);
    assert_eq!(state_of(&app, 1), State::Failed);
    let link = tmp.path().join("lnk");
    std::os::unix::fs::symlink(tmp.path().join("src"), &link).unwrap();
    app.queue_trash(vec![link.join("a.txt")], &[]);
    wait_idle(&mut app);
    assert!(tmp.path().join("src/a.txt").exists());
    assert!(fake.trashed.lock().unwrap().is_empty());
    assert_eq!(state_of(&app, 2), State::Failed);
    assert!(note_of(&app, 2).contains("#1"), "{}", note_of(&app, 2));
    // trying again asks: the stopped delete is listed
    assert!(app.earlier_problem(&[link.join("a.txt")], None).is_some());
}

/// HDIR-293: a blocker is named again only by a delete that touches
/// what it blocked, not by one that only meets the blocked job.
#[cfg(unix)]
#[test]
fn a_blocker_is_listed_only_for_what_it_blocked() {
    let (tmp, mut app, _fake) = app_with_dir_and_fake_trash();
    focus(&mut app, "a.txt");
    confirm_to(&mut app, KeyCode::F(5), "no-such-folder"); // job 1 fails
    wait_idle(&mut app);
    let link = tmp.path().join("lnk");
    std::os::unix::fs::symlink(tmp.path().join("src"), &link).unwrap();
    let linked = link.join("a.txt");
    let b = tmp.path().join("src/d");
    app.queue_trash(vec![linked.clone(), b.clone()], &[]); // job 2
    wait_idle(&mut app);
    assert_eq!(state_of(&app, 2), State::Failed);
    let ids = |app: &App, p: PathBuf| app.earlier_problem(&[p], None).map(|q| q.0);
    assert_eq!(ids(&app, tmp.path().join("src/c 'ㄱ'")), None);
    assert_eq!(ids(&app, b), Some(vec![2]), "b was not blocked");
    assert_eq!(ids(&app, linked), Some(vec![2, 1]), "as written");
    // and by the resolved path
    let real = fs::canonicalize(tmp.path().join("src")).unwrap();
    assert_eq!(ids(&app, real.join("a.txt")), Some(vec![2, 1]));
}

/// HDIR-293: what was blocked is also known by where it really is: a
/// sibling of the blocker's file inside a blocked folder, spelled by
/// its real path, meets the blocker through that alone.
#[cfg(unix)]
#[test]
fn a_blocker_is_listed_for_the_real_place_of_what_it_blocked() {
    let (tmp, mut app, fake) = app_with_dir_and_fake_trash();
    let inner = tmp.path().join("src/d/inner.txt");
    fake.fail_paths
        .lock()
        .unwrap()
        .insert(inner.clone(), "denied".into());
    app.queue_trash(vec![inner], &[]); // job 1 fails
    wait_idle(&mut app);
    fake.fail_paths.lock().unwrap().clear();
    let link = tmp.path().join("lnk");
    std::os::unix::fs::symlink(tmp.path().join("src"), &link).unwrap();
    app.queue_trash(vec![link.join("d")], &[]); // job 2: blocked
    wait_idle(&mut app);
    assert_eq!(state_of(&app, 2), State::Failed);
    let sibling = fs::canonicalize(tmp.path().join("src/d"))
        .unwrap()
        .join("형제 'b'.txt");
    let asked = app.earlier_problem(&[sibling], None).map(|q| q.0);
    assert_eq!(asked, Some(vec![2, 1]));
}

// Lows

#[test]
fn the_note_about_held_jobs_does_not_call_them_all_deletes() {
    for lang in [crate::i18n::Lang::Ko, crate::i18n::Lang::En] {
        crate::i18n::with_lang(lang, || {
            let n = held_note(2);
            assert!(
                !n.contains("삭제") && !n.to_lowercase().contains("delete"),
                "{n}"
            );
        });
    }
}

#[test]
fn the_state_column_shows_how_many_were_left_in_full() {
    let mut q: tasks::Queue<()> = tasks::Queue::new();
    let m = tasks::Meta {
        kind: tasks::Kind::Copy,
        from: "src".into(),
        to: "dst".into(),
        paths: vec![PathBuf::from("/s")],
        ..Default::default()
    };
    let id = q.enqueue(m, ()).id;
    q.next_start();
    q.finish_holding(id, State::Partial, None, &[PathBuf::from("/s")], 10);
    crate::i18n::with_lang(crate::i18n::Lang::En, || {
        let row = tasks::row_text(q.get(id).unwrap());
        assert!(row.contains("done, 10 left "), "{row}");
    });
    crate::i18n::with_lang(crate::i18n::Lang::Ko, || {
        let row = tasks::row_text(q.get(id).unwrap());
        assert!(row.contains("완료·10개 못함 "), "{row}");
    });
}

#[test]
fn what_the_user_selects_again_while_the_job_runs_stays_selected() {
    let (tmp, mut app) = fixture_job();
    hold_first(&mut app, &tmp); // job 1 copies a.txt, held
    select_names(&mut app, &["a.txt"]); // selected again while it runs
    app.job
        .as_ref()
        .unwrap()
        .handle
        .answer(ConflictAnswer::Overwrite); // so a.txt is done
    wait_idle(&mut app);
    assert!(
        app.panels[0].selected.contains(OsStr::new("a.txt")),
        "{:?}",
        app.panels[0].selected
    );
}

#[test]
fn the_question_line_shows_the_end_of_a_long_destination() {
    let (tmp, mut app) = fixture_job();
    let deep = tmp
        .path()
        .join("dst")
        .join("a-very-long-folder-name-".repeat(3));
    fs::create_dir_all(deep.join("final-end")).unwrap();
    fs::write(deep.join("final-end/a.txt"), "OLD").unwrap();
    app.panels[1].reload();
    focus(&mut app, "a.txt");
    confirm_to(
        &mut app,
        KeyCode::F(5),
        &deep.join("final-end").to_string_lossy(),
    );
    wait_dialog(&mut app);
    let text = draw_text(&mut app, 80, 24);
    assert!(text.contains("final-end"), "{text}");
    press(&mut app, KeyCode::Char('c'));
    wait_idle(&mut app);
}

#[test]
fn the_copy_prompt_names_what_it_will_copy() {
    let (_tmp, mut app) = fixture_job();
    select_names(&mut app, &["a.txt", "b.txt"]);
    press(&mut app, KeyCode::F(5));
    match &app.dialog.as_ref().unwrap().0 {
        Dialog::Input { prompt, .. } => {
            assert!(prompt.contains("a.txt") && prompt.contains('2'), "{prompt}");
        }
        d => panic!("{d:?}"),
    }
    press(&mut app, KeyCode::Esc);
    // one item: its name
    let (_tmp, mut app) = fixture_job();
    focus(&mut app, "b.txt");
    press(&mut app, KeyCode::F(6));
    match &app.dialog.as_ref().unwrap().0 {
        Dialog::Input { prompt, .. } => assert!(prompt.contains("b.txt"), "{prompt}"),
        d => panic!("{d:?}"),
    }
}

// M3: a delete that waited compares size and time too

#[test]
fn a_queued_delete_holds_when_the_file_changed_size_or_time() {
    let (tmp, mut app, fake) = app_with_dir_and_fake_trash();
    let src = tmp.path().join("src");
    fs::write(src.join("grew.txt"), "1").unwrap();
    fs::write(src.join("touched.txt"), "same").unwrap();
    app.panels[0].reload();
    hold_a_txt(&mut app);
    select_names(&mut app, &["grew.txt", "touched.txt"]);
    press(&mut app, KeyCode::F(8));
    press(&mut app, KeyCode::Enter);
    fs::write(src.join("grew.txt"), "12345").unwrap();
    let f = fs::File::options()
        .write(true)
        .open(src.join("touched.txt"))
        .unwrap();
    f.set_modified(std::time::SystemTime::now() + Duration::from_secs(3600))
        .unwrap();
    drop(f);
    release(&mut app);
    wait_idle(&mut app);
    assert!(src.join("grew.txt").exists() && src.join("touched.txt").exists());
    assert!(fake.trashed.lock().unwrap().is_empty());
    assert_eq!(state_of(&app, 2), State::Failed);
    assert!(note_of(&app, 2).contains("바뀌어"), "{}", note_of(&app, 2));
}

// M5: quit waits for a delete too

#[test]
fn quit_waits_for_a_running_delete_and_says_when_it_could_not() {
    let released = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("src");
    fs::create_dir_all(&src).unwrap();
    fs::write(src.join("f.txt"), "x").unwrap();
    let fake = Arc::new(FakeTrash::new());
    *fake.gate.lock().unwrap() = Some(Arc::clone(&released));
    let mut app = App::with_trash(src.clone(), src.clone(), fake);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::F(8));
    press(&mut app, KeyCode::Enter);
    app.give_up_on_jobs();
    press(&mut app, KeyCode::F(10));
    end_by_force(&mut app);
    assert!(!app.running);
    // the delete is stuck: the wait ends at the limit and says so
    assert!(!app.finish_jobs(Duration::from_millis(50)));
    assert!(
        app.unfinished_note().contains("삭제"),
        "{}",
        app.unfinished_note()
    );
    released.store(true, std::sync::atomic::Ordering::SeqCst);
    assert!(app.finish_jobs(Duration::from_secs(30)));
    assert!(app.task.is_none(), "its end was taken in");
}

#[test]
fn a_stopped_copy_that_did_not_end_in_time_names_the_backup_risk() {
    let (tmp, mut app) = fixture_job();
    hold_first(&mut app, &tmp);
    let note = app.unfinished_note();
    assert!(note.contains(".hdir-") && note.contains("백업"), "{note}");
    app.abort_jobs();
    assert!(app.finish_jobs(Duration::from_secs(30)));
    assert_eq!(app.unfinished_note(), "", "nothing left to say");
}

// Low

#[test]
fn the_waiting_and_failed_counts_survive_a_long_name_at_80_columns() {
    let (tmp, mut app) = fixture_job();
    let long = "아주아주 긴 한글 파일 이름 ".repeat(6) + ".txt";
    fs::write(tmp.path().join("src").join(&long), "L").unwrap();
    app.panels[0].reload();
    app.term_width = 80;
    hold_first(&mut app, &tmp);
    confirm(&mut app, KeyCode::F(5), "b.txt");
    let mut view = ProgressView::new(JobKind::Copy);
    view.files_total = 10;
    view.files_done = 3;
    view.bytes_total = 100;
    view.bytes_done = 45;
    view.current = Some(PathBuf::from("/x").join(&long));
    app.queue.set_progress(
        1,
        tasks::Progress {
            done: 3,
            total: 10,
            percent: 45,
        },
    );
    let line = app.with_queue_note(view.status_line());
    assert!(
        unicode_width::UnicodeWidthStr::width(line.as_str()) <= 80,
        "{line}"
    );
    assert!(line.contains("· 대기 1"), "{line}");
    assert!(line.contains("복사 중 3/10 · 45%"), "{line}");
    stop_job(&mut app);
    wait_idle(&mut app);
}

#[test]
fn closing_the_list_keeps_failures_that_were_never_drawn() {
    let (tmp, mut app) = fixture_job();
    hold_first(&mut app, &tmp);
    confirm(&mut app, KeyCode::F(6), "b.txt");
    press_mods(&mut app, KeyCode::Char('j'), KeyModifiers::ALT);
    // the list is open; a job fails behind the user's back
    fs::remove_file(tmp.path().join("src/b.txt")).unwrap();
    release(&mut app);
    wait_idle(&mut app);
    let b = app.fail_box.waiting().next().expect("a box waits");
    assert!(b.title.contains("실패"), "{b:?}");
    app.dismiss_failures(); // its box is read
    press(&mut app, KeyCode::Esc); // closed without ever drawing the failure
    assert!(app.queue.has_problem(), "still there to be seen");
    press_mods(&mut app, KeyCode::Char('j'), KeyModifiers::ALT);
    let text = draw_text(&mut app, 80, 24);
    assert!(text.contains("#2") && text.contains("실패"), "{text}");
    press(&mut app, KeyCode::Esc);
    assert!(!app.queue.has_problem(), "dismissed once it was shown");
}

#[test]
fn the_cursor_never_lands_on_a_live_job_when_finished_ones_go() {
    let (tmp, mut app) = fixture_job();
    hold_first(&mut app, &tmp);
    confirm(&mut app, KeyCode::F(5), "b.txt");
    // finished rows below the live ones
    for i in 0..tasks::HISTORY_CAP + 2 {
        let m = tasks::Meta {
            kind: tasks::Kind::Copy,
            from: format!("f{i}"),
            to: "t".into(),
            paths: vec![],
            destructive: false,
            ..Default::default()
        };
        let id = app.queue.enqueue(m, dummy_queued()).id;
        app.queue.finish(id, State::Failed, None);
    }
    press_mods(&mut app, KeyCode::Char('j'), KeyModifiers::ALT);
    press(&mut app, KeyCode::End); // the oldest finished row
    let on = app.job_list.unwrap().id.unwrap();
    // a newer failure evicts it
    let m = tasks::Meta {
        kind: tasks::Kind::Copy,
        ..Default::default()
    };
    let id = app.queue.enqueue(m, dummy_queued()).id;
    app.queue.finish(id, State::Failed, None);
    assert!(
        app.queue.get(on).is_none(),
        "the oldest finished row was dropped"
    );
    press(&mut app, KeyCode::Delete);
    assert_eq!(
        app.queue.running().unwrap().state,
        State::Running,
        "the live job is untouched"
    );
    assert_eq!(app.queue.waiting(), 1);
    press(&mut app, KeyCode::Esc);
    stop_job(&mut app);
    wait_idle(&mut app);
}

fn dummy_queued() -> Queued {
    Queued {
        what: What::Batches(Vec::new()),
        kind: JobKind::Copy,
        src_panel: 0,
        src_at: (None, PathBuf::new()),
    }
}

#[test]
fn a_full_line_keeps_the_folder_compare_plan() {
    let (l, r) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    fs::write(l.path().join("only left.txt"), "L").unwrap();
    let mut app = App::new(l.path().to_path_buf(), r.path().to_path_buf());
    press_mods(&mut app, KeyCode::Char('y'), KeyModifiers::CONTROL);
    let start = Instant::now();
    while app.dircmp.as_ref().is_some_and(|v| v.running()) {
        app.tick();
        assert!(start.elapsed() < Duration::from_secs(30));
    }
    for _ in 0..=tasks::WAITING_CAP {
        let id = app
            .queue
            .enqueue(
                tasks::Meta {
                    kind: tasks::Kind::Copy,
                    ..Default::default()
                },
                dummy_queued(),
            )
            .id;
        let _ = id;
    }
    press(&mut app, KeyCode::F(5));
    press(&mut app, KeyCode::Enter);
    assert!(
        app.dircmp.is_some(),
        "the page and its plan are still there"
    );
    assert!(
        app.status.as_deref().unwrap().contains("가득"),
        "{:?}",
        app.status
    );
    app.queue.drop_waiting();
}

#[test]
fn a_delete_worker_that_dies_is_reported() {
    let (_t, mut app) = fixture_job();
    let (tx, rx) = std::sync::mpsc::channel::<BgResult>();
    let id = app
        .queue
        .enqueue(
            tasks::Meta {
                kind: tasks::Kind::Trash,
                destructive: true,
                ..Default::default()
            },
            dummy_queued(),
        )
        .id;
    app.queue.next_start();
    app.task_job = Some(id);
    app.task = Some(BgTask {
        rx,
        kind: BgKind::Trash,
    });
    drop(tx);
    app.tick();
    assert!(
        app.status.as_deref().unwrap().contains("삭제"),
        "{:?}",
        app.status
    );
    assert_eq!(state_of(&app, id), State::Failed);
    assert!(note_of(&app, id).contains("중단"), "{}", note_of(&app, id));
}

#[test]
fn the_list_follows_the_menu_keys_of_the_preset() {
    let (_t, mut app) = configured("[keys]\npreset = \"vim\"\n", Some("truecolor"));
    for i in 0..3 {
        let id = app
            .queue
            .enqueue(
                tasks::Meta {
                    kind: tasks::Kind::Copy,
                    from: format!("f{i}"),
                    ..Default::default()
                },
                dummy_queued(),
            )
            .id;
        app.queue.next_start();
        app.queue.finish(id, State::Done, None);
    }
    press_mods(&mut app, KeyCode::Char('j'), KeyModifiers::ALT);
    let first = app.list_row();
    press(&mut app, KeyCode::Char('j'));
    assert_eq!(app.list_row(), first + 1);
    press(&mut app, KeyCode::Char('k'));
    assert_eq!(app.list_row(), first);
}

#[test]
fn the_key_is_configurable_and_listed() {
    assert_eq!(Action::from_name("job_list"), Some(Action::JobList));
    let (_t, mut app) = fixture();
    press(&mut app, KeyCode::F(9));
    assert!(menu_items(&app)[MENU_JOBS].contains("\\ w"));
    for _ in 0..MENU_JOBS {
        press(&mut app, KeyCode::Down);
    }
    press(&mut app, KeyCode::Enter);
    assert!(app.job_list.is_some(), "the menu entry opens the list");
    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::F(1));
    let lines = app.screen.as_ref().unwrap().lines.join("\n");
    assert!(
        lines.contains("작업 목록") && lines.contains("Alt+J"),
        "{lines}"
    );
}

// ---- HDIR-271: jobs beside the queue ----

fn beside_perm(app: &mut App) -> (mpsc::Sender<PermResult>, Arc<AtomicBool>) {
    let (tx, rx) = mpsc::channel();
    let cancel = Arc::new(AtomicBool::new(false));
    let row = app.beside_row("chmod 755 x".into());
    app.perm = Some(PermJob {
        row,
        cancel: Arc::clone(&cancel),
        rx,
    });
    (tx, cancel)
}

#[test]
fn a_permission_change_is_cancelled_in_the_list_and_the_copy_goes_on() {
    let (_tmp, mut app) = one_running_one_waiting();
    let (_tx, cancel) = beside_perm(&mut app);
    app.open_job_list();
    // running, waiting, then the one beside them
    let ids = app.list_ids();
    assert_eq!(ids.len(), 3);
    assert_eq!(ids[2].0, app.perm.as_ref().unwrap().row.id);
    press(&mut app, KeyCode::End);
    press(&mut app, KeyCode::Delete);
    assert!(cancel.load(Ordering::Relaxed));
    assert!(!app.job.as_ref().unwrap().cancelling, "the copy goes on");
    assert_eq!(app.queue.waiting(), 1);
    assert!(app.status.as_deref().unwrap().contains("권한"));
    assert!(app.beside()[0].cancelling);
}

#[test]
fn delete_on_the_first_row_still_cancels_the_copy_only() {
    let (_tmp, mut app) = one_running_one_waiting();
    let (_tx, cancel) = beside_perm(&mut app);
    app.open_job_list();
    press(&mut app, KeyCode::Delete);
    assert!(app.job.as_ref().unwrap().cancelling);
    assert!(!cancel.load(Ordering::Relaxed));
}

#[test]
fn delete_never_reaches_a_newer_change_than_the_cursor_was_on() {
    let (_tmp, mut app) = fixture_job();
    let (tx, _) = beside_perm(&mut app);
    app.open_job_list();
    tx.send(Ok(PermEnd::Done("ok".into()))).unwrap();
    app.tick_perm();
    let (_tx, newer) = beside_perm(&mut app);
    press(&mut app, KeyCode::Delete);
    assert!(!newer.load(Ordering::Relaxed));
    assert!(app.status.as_deref().unwrap().contains("이미 끝난"));
}

#[test]
fn a_change_beside_the_queue_does_not_hold_it_up_or_count_as_waiting() {
    let (_tmp, mut app) = fixture_job();
    let (_tx, _cancel) = beside_perm(&mut app);
    assert_eq!(app.queue.active(), 0);
    confirm(&mut app, KeyCode::F(5), "b.txt");
    wait_idle(&mut app);
    assert!(app.perm.is_some(), "the copy ran beside it");
    // the finished copy comes after it
    assert!(!app.list_ids()[0].1 && app.list_ids()[1].1);
}

#[test]
fn esc_stops_the_copy_first_and_says_where_the_other_is_stopped() {
    let (_tmp, mut app) = one_running_one_waiting();
    no_question(&mut app);
    let (_tx, cancel) = beside_perm(&mut app);
    app.panel_action(Action::CancelJob);
    assert!(app.job.as_ref().unwrap().cancelling);
    assert!(!cancel.load(Ordering::Relaxed));
    let told = app.status.clone().unwrap();
    assert!(
        told.contains("작업 목록") && told.contains("\\ w"),
        "{told}"
    );
    // nothing left to stop there: no hint
    cancel.store(true, Ordering::Relaxed);
    app.panel_action(Action::CancelJob);
    assert_eq!(app.status.as_deref(), Some("취소 중…"));
    // alone, Esc stops it
    let (_tmp, mut app) = fixture_job();
    let (_tx, cancel) = beside_perm(&mut app);
    app.panel_action(Action::CancelJob);
    assert!(cancel.load(Ordering::Relaxed));
}

#[test]
fn each_kind_beside_the_queue_is_cancelled_on_its_own() {
    for at in 0..3 {
        let (_tmp, mut app) = fixture_job();
        let flag = || Arc::new(AtomicBool::new(false));
        let flags = [flag(), flag(), flag()];
        let row = app.beside_row("a.zip".into());
        let (_t1, rx) = mpsc::channel();
        app.pack = Some(PackJob {
            row,
            cancel: Arc::clone(&flags[0]),
            rx,
            dest: PathBuf::from("a.zip"),
        });
        let row = app.beside_row("chmod".into());
        let (_t2, rx) = mpsc::channel();
        app.perm = Some(PermJob {
            row,
            cancel: Arc::clone(&flags[1]),
            rx,
        });
        let row = app.beside_row("big.iso".into());
        let (_t3, rx) = mpsc::channel();
        app.checksum = Some(ChecksumJob {
            row,
            cancel: Arc::clone(&flags[2]),
            rx,
        });
        app.open_job_list();
        for _ in 0..at {
            press(&mut app, KeyCode::Down);
        }
        press(&mut app, KeyCode::Delete);
        let hit: Vec<bool> = flags.iter().map(|f| f.load(Ordering::Relaxed)).collect();
        assert_eq!(hit, [at == 0, at == 1, at == 2]);
    }
}

#[test]
fn a_cancelled_server_link_says_it_may_be_there() {
    let stopped = server_link_end(Err(crate::session::cancelled_msg().into()), "l");
    assert!(matches!(&stopped, Ok(PermEnd::Cancelled(m)) if m.contains("서버")));
    assert!(matches!(server_link_end(Ok(()), "l"), Ok(PermEnd::Done(_))));
    assert!(server_link_end(Err("denied".into()), "l").is_err());
}

// ---- HDIR-272: what a job beside the queue ended with stays ----

fn ended(app: &App) -> Vec<(tasks::State, String)> {
    app.queue
        .rows()
        .iter()
        .filter(|j| j.state.finished())
        .map(|j| (j.state, j.note.clone().unwrap_or_default()))
        .collect()
}

fn end_pack(app: &mut App, res: Option<Result<Option<crate::archive_io::PackReport>, String>>) {
    let (tx, rx) = mpsc::channel();
    let row = app.beside_row("made.zip".into());
    app.pack = Some(PackJob {
        row,
        cancel: Arc::new(AtomicBool::new(false)),
        rx,
        dest: PathBuf::from("made.zip"),
    });
    if let Some(res) = res {
        tx.send(res).unwrap();
    }
    drop(tx);
    app.tick_pack();
}

fn packed(skipped: usize) -> Option<crate::archive_io::PackReport> {
    Some(crate::archive_io::PackReport {
        bytes: 1,
        entries: 1,
        skipped,
        changed: Default::default(),
        unsure: None,
    })
}

#[test]
fn how_an_archive_ended_stays_in_the_list() {
    use tasks::State;
    for (res, state, says) in [
        (Some(Ok(packed(0))), State::Done, "압축 완료"),
        (Some(Ok(packed(2))), State::Partial, "건너뜀 2"),
        (Some(Ok(None)), State::Cancelled, "취소됨"),
        (Some(Err("disk full".into())), State::Failed, "disk full"),
        (None, State::Failed, "비정상 종료"),
    ] {
        let (_tmp, mut app) = fixture_job();
        end_pack(&mut app, res);
        let got = ended(&app);
        assert_eq!(got.len(), 1, "{says}");
        assert_eq!(got[0].0, state, "{says}");
        assert!(got[0].1.contains(says), "{says}: {}", got[0].1);
        assert_eq!(app.status.as_deref(), Some(got[0].1.as_str()));
        let line = tasks::row_text(app.queue.rows()[0]);
        assert!(
            line.starts_with("-    ") && line.contains("made.zip"),
            "{line}"
        );
        assert!(!line.contains('→'), "{line}");
    }
}

#[test]
fn an_archive_names_the_files_that_changed_while_they_were_read() {
    use crate::i18n::{Lang, with_lang};
    let ended_as = |lang, skipped, count, unsure: Option<&str>| {
        with_lang(lang, || {
            let (_tmp, mut app) = fixture_job();
            let mut report = packed(skipped).unwrap();
            report.changed = crate::archive_io::ChangedFiles {
                count,
                first: "logs/a\u{1b}[31m.log".into(),
            };
            report.unsure = unsure.map(String::from);
            end_pack(&mut app, Some(Ok(Some(report))));
            let got = ended(&app);
            assert_eq!(got[0].0, tasks::State::Partial);
            assert_eq!(app.status.as_deref(), Some(got[0].1.as_str()));
            // the box says it too, and not that it failed
            let said = app.fail_box.waiting().next().unwrap();
            assert_eq!(
                said.title,
                crate::i18n::t("압축 결과 확인", "Check the archive")
            );
            assert_eq!(said.summary, got[0].1);
            got[0].1.clone()
        })
    };
    for (lang, skipped, count, unsure, says) in [
        (
            Lang::Ko,
            0,
            1,
            None,
            "1개), 읽는 동안 바뀐 파일 1개 (logs/a?[31m.log)",
        ),
        (
            Lang::Ko,
            2,
            3,
            None,
            "건너뜀 2개), 읽는 동안 바뀐 파일 3개 (logs/a?[31m.log 외)",
        ),
        (
            Lang::En,
            0,
            1,
            None,
            "1 file changed while it was read (logs/a?[31m.log)",
        ),
        (
            Lang::En,
            2,
            3,
            None,
            "skipped 2), 3 files changed while they were read (logs/a?[31m.log and others)",
        ),
        (
            Lang::Ko,
            2,
            1,
            Some("disk gone"),
            "(disk gone, 건너뜀 2개), 읽는 동안 바뀐 파일 1개 (logs/a?[31m.log)",
        ),
    ] {
        let said = ended_as(lang, skipped, count, unsure);
        assert!(said.ends_with(says), "{said}");
    }
}

#[test]
fn an_archive_not_known_to_be_on_the_disk_is_told_as_there() {
    let (_tmp, mut app) = fixture_job();
    let mut report = packed(0).unwrap();
    report.unsure = Some("disk gone".into());
    end_pack(&mut app, Some(Ok(Some(report))));
    let got = ended(&app);
    assert_eq!(got[0].0, tasks::State::Partial);
    assert!(got[0].1.contains("disk gone"), "{}", got[0].1);
    assert!(!got[0].1.contains("취소") && !got[0].1.contains("실패"));
}

#[test]
fn how_a_permission_change_ended_stays_in_the_list() {
    use tasks::State;
    let report = |changed, failed: usize, cancelled| crate::perms::BatchReport {
        changed,
        failed: vec![(PathBuf::from("x y"), "denied".into()); failed],
        cancelled,
    };
    for (res, state) in [
        (local_perm_end(report(2, 0, false), "권", "p"), State::Done),
        (
            local_perm_end(report(1, 1, false), "권", "p"),
            State::Partial,
        ),
        (
            local_perm_end(report(0, 1, false), "권", "p"),
            State::Failed,
        ),
        (
            local_perm_end(report(1, 0, true), "권", "p"),
            State::Cancelled,
        ),
        (
            local_perm_end(report(1, 1, true), "권", "p"),
            State::Partial,
        ),
        (Err("denied".into()), State::Failed),
    ] {
        let (_tmp, mut app) = fixture_job();
        let (tx, _) = beside_perm(&mut app);
        tx.send(res).unwrap();
        app.tick_perm();
        let got = ended(&app);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].0, state, "{}", got[0].1);
        assert_eq!(app.status.as_deref(), Some(got[0].1.as_str()));
    }
    let (_tmp, mut app) = fixture_job();
    let (tx, _) = beside_perm(&mut app);
    drop(tx);
    app.tick_perm();
    assert_eq!(ended(&app)[0].0, State::Failed);
}

#[test]
fn quitting_on_a_partly_failed_change_is_not_a_clean_exit() {
    let (_tmp, mut app) = fixture_job();
    let (tx, _) = beside_perm(&mut app);
    tx.send(Ok(PermEnd::Partial {
        text: "1 failed".into(),
        left: 1,
    }))
    .unwrap();
    let mut err = Vec::new();
    assert!(!app.quit_jobs(Duration::from_secs(1), &mut err));
    assert!(String::from_utf8_lossy(&err).contains("1 failed"));
}

#[test]
fn how_a_checksum_ended_stays_in_the_list() {
    use tasks::State;
    let digest = || crate::checksum::Digests {
        sha256: "a".into(),
        md5: "b".into(),
    };
    for (result, state) in [
        (Ok(Some(digest())), State::Done),
        (Ok(None), State::Cancelled),
        (Err("unreadable".into()), State::Failed),
    ] {
        let (tmp, mut app) = fixture_job();
        let source = App::checksum_source("a.txt".into(), &tmp.path().join("src/a.txt"));
        app.spawn_checksum("…".into(), "a.txt".into(), move |_| {
            ChecksumResult::Single { source, result }
        });
        wait_checksum_done(&mut app);
        let got = ended(&app);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].0, state, "{}", got[0].1);
        assert!(got[0].1.contains("체크섬"), "{}", got[0].1);
    }
}

#[test]
fn how_a_checksum_compare_ended_stays_in_the_list() {
    use tasks::State;
    let digest = || crate::checksum::Digests {
        sha256: "a".into(),
        md5: "b".into(),
    };
    for (result, state, says) in [
        (Ok(Some((digest(), digest()))), State::Done, "일치"),
        (Ok(None), State::Cancelled, "취소"),
        (Err("[L] unreadable".into()), State::Failed, "unreadable"),
    ] {
        let (_tmp, mut app) = fixture_job();
        let side = |n: &str| App::checksum_source(n.into(), Path::new(n));
        let (left, right) = (side("a"), side("b"));
        app.spawn_checksum("…".into(), "a ↔ b".into(), move |_| {
            ChecksumResult::Compare {
                left,
                right,
                result,
            }
        });
        wait_checksum_done(&mut app);
        let got = ended(&app);
        assert_eq!(got.len(), 1, "{says}");
        assert_eq!(got[0].0, state, "{says}");
        assert!(got[0].1.contains(says), "{says}: {}", got[0].1);
    }
}

#[test]
fn a_finished_change_is_listed_under_what_it_worked_on() {
    let (tmp, mut app) = fixture_job();
    let paths = vec![
        tmp.path().join("src/my file's 한글.txt"),
        tmp.path().join("src/b.txt"),
    ];
    assert_eq!(
        perm_what("chmod 0755", &paths),
        "chmod 0755 my file's 한글.txt +1"
    );
    assert_eq!(perm_what("+x", &paths[1..]), "+x b.txt");
    app.spawn_perm("busy…".into(), perm_what("+x", &paths[1..]), |_| {
        Ok(PermEnd::Done("ok".into()))
    });
    let start = std::time::Instant::now();
    while app.perm.is_some() {
        assert!(start.elapsed().as_secs() < 30, "perm worker timed out");
        app.tick_perm();
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    let line = tasks::row_text(app.queue.rows()[0]);
    assert!(line.ends_with("+x b.txt"), "{line}");
}

fn wait_checksum_done(app: &mut App) {
    let start = std::time::Instant::now();
    while app.checksum.is_some() {
        assert!(start.elapsed().as_secs() < 30, "checksum worker timed out");
        app.tick_checksum();
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
}

#[test]
fn a_checksum_replaced_by_another_is_listed_as_cancelled() {
    let (_tmp, mut app) = fixture_job();
    let (release, held) = mpsc::channel::<()>();
    app.spawn_checksum("…".into(), "first".into(), move |_| {
        let _ = held.recv();
        ChecksumResult::Single {
            source: App::checksum_source("first".into(), Path::new("first")),
            result: Ok(None),
        }
    });
    app.spawn_checksum("second…".into(), "second".into(), |_| {
        ChecksumResult::Single {
            source: App::checksum_source("second".into(), Path::new("second")),
            result: Ok(None),
        }
    });
    assert_eq!(ended(&app)[0].0, tasks::State::Cancelled);
    assert!(tasks::row_text(app.queue.rows()[0]).contains("first"));
    assert_eq!(app.status.as_deref(), Some("second…"));
    drop(release);
}

#[test]
fn delete_in_a_list_opened_empty_cancels_nothing_until_a_job_is_chosen() {
    let (_tmp, mut app) = fixture_job();
    app.open_job_list();
    let (_tx, cancel) = beside_perm(&mut app);
    press(&mut app, KeyCode::Delete);
    press(&mut app, KeyCode::Char('x'));
    assert!(!cancel.load(Ordering::Relaxed));
    assert!(app.status.as_deref().unwrap().contains("↑↓"));
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Delete);
    assert!(cancel.load(Ordering::Relaxed));
}

/// A checksum that has already sent `result` when this returns.
fn checksum_answered(app: &mut App, result: Result<Option<()>, String>) {
    let (tx, rx) = mpsc::channel();
    let result = result.map(|d| {
        d.map(|()| crate::checksum::Digests {
            sha256: "a".into(),
            md5: "b".into(),
        })
    });
    tx.send(ChecksumResult::Single {
        source: App::checksum_source("first".into(), Path::new("first")),
        result,
    })
    .unwrap();
    let row = app.beside_row("first".into());
    let cancel = Arc::new(AtomicBool::new(false));
    app.checksum = Some(ChecksumJob { row, cancel, rx });
}

fn second_checksum(app: &mut App) {
    app.spawn_checksum("second…".into(), "second".into(), |_| {
        ChecksumResult::Single {
            source: App::checksum_source("second".into(), Path::new("second")),
            result: Ok(None),
        }
    });
}

#[test]
fn a_replaced_checksum_that_had_answered_is_listed_as_it_ended() {
    use tasks::State;
    for (result, state) in [
        (Ok(Some(())), State::Done),
        (Err("unreadable".into()), State::Failed),
    ] {
        let (_tmp, mut app) = fixture_job();
        checksum_answered(&mut app, result);
        second_checksum(&mut app);
        assert_eq!(ended(&app)[0].0, state);
        assert_eq!(app.status.as_deref(), Some("second…"));
    }
}

#[test]
fn replacing_a_checksum_is_not_a_problem_but_cancelling_one_is() {
    for asked in [false, true] {
        let (_tmp, mut app) = fixture_job();
        let (release, held) = mpsc::channel::<()>();
        app.spawn_checksum("…".into(), "first".into(), move |_| {
            let _ = held.recv();
            ChecksumResult::Single {
                source: App::checksum_source("first".into(), Path::new("first")),
                result: Ok(None),
            }
        });
        if asked {
            app.panel_action(Action::CancelJob);
        }
        second_checksum(&mut app);
        assert_eq!(ended(&app)[0].0, tasks::State::Cancelled);
        assert_eq!(app.queue.problems(), usize::from(asked));
        drop(release);
    }
}

#[test]
fn the_reason_of_a_listed_job_is_cleaned_for_the_status_line() {
    let (_tmp, mut app) = fixture_job();
    let (tx, _) = beside_perm(&mut app);
    tx.send(Err("a\nb\u{1b}[31m\u{202e}c 'q' 한글".into()))
        .unwrap();
    app.tick_perm();
    app.open_job_list();
    assert_eq!(app.status.as_deref(), Some("a b?[31m?c 'q' 한글"));
}

#[test]
fn a_result_waits_in_the_list_until_it_was_shown() {
    let (_tmp, mut app) = fixture_job();
    let (tx, _) = beside_perm(&mut app);
    tx.send(Err("denied".into())).unwrap();
    app.tick_perm();
    app.status = Some("something else".into());
    assert!(!app.quit_cuts_short(), "it is not running");
    assert!(app.beside().is_empty());
    assert_eq!(app.queue.active(), 0);
    app.open_job_list();
    assert_eq!(app.status.as_deref(), Some("denied"));
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 20)).unwrap();
    terminal.draw(|f| app.draw(f)).unwrap();
    app.close_job_list();
    assert!(!app.queue.has_finished(), "dismissed once it was shown");
}

#[test]
fn the_cursor_stays_on_a_change_that_ends_and_delete_cancels_nothing_else() {
    let (_tmp, mut app) = one_running_one_waiting();
    let (tx, _) = beside_perm(&mut app);
    app.open_job_list();
    press(&mut app, KeyCode::End);
    tx.send(Ok(PermEnd::Done("ok".into()))).unwrap();
    app.tick_perm();
    press(&mut app, KeyCode::Delete);
    assert!(!app.job.as_ref().unwrap().cancelling);
    assert_eq!(app.queue.waiting(), 1);
    assert!(app.status.as_deref().unwrap().contains("이미 끝난"));
}

#[test]
fn delete_after_clearing_cancels_nothing_until_a_job_is_chosen() {
    for key in [KeyCode::Delete, KeyCode::Char('x')] {
        let (_tmp, mut app) = one_running_one_waiting();
        let (tx, _) = beside_perm(&mut app);
        tx.send(Ok(PermEnd::Done("ok".into()))).unwrap();
        app.tick_perm();
        app.open_job_list();
        press(&mut app, KeyCode::End);
        press(&mut app, KeyCode::Char('c'));
        assert!(!app.queue.has_finished());
        press(&mut app, key);
        press(&mut app, key);
        assert!(!app.job.as_ref().unwrap().cancelling);
        assert_eq!(app.queue.waiting(), 1);
        assert!(app.status.as_deref().unwrap().contains("↑↓"));
        // moving chooses a job
        press(&mut app, KeyCode::End);
        press(&mut app, key);
        assert_eq!(app.queue.waiting(), 0);
        assert!(!app.job.as_ref().unwrap().cancelling);
    }
}

#[test]
fn clearing_keeps_the_cursor_on_the_live_job_it_was_on() {
    let (_tmp, mut app) = one_running_one_waiting();
    let (tx, _) = beside_perm(&mut app);
    tx.send(Ok(PermEnd::Done("ok".into()))).unwrap();
    app.tick_perm();
    app.open_job_list();
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Char('c'));
    press(&mut app, KeyCode::Delete);
    assert_eq!(app.queue.waiting(), 0);
    assert!(!app.job.as_ref().unwrap().cancelling);
}

#[test]
fn the_list_draws_the_jobs_beside_the_queue() {
    let (_tmp, mut app) = fixture_job();
    let (_tx, _cancel) = beside_perm(&mut app);
    app.open_job_list();
    let mut t = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
    let shown = |app: &mut App, t: &mut ratatui::Terminal<_>| {
        t.draw(|f| app.draw(f)).unwrap();
        let b: &ratatui::backend::TestBackend = t.backend();
        b.buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect::<String>()
            .replace(' ', "")
    };
    let text = shown(&mut app, &mut t);
    assert!(
        text.contains("실행중") && text.contains("권한·링크"),
        "{text}"
    );
    assert!(text.contains("chmod755x"), "{text}");
    press(&mut app, KeyCode::Delete);
    assert!(shown(&mut app, &mut t).contains("취소중"));
}

// ---- HDIR-162 x HDIR-174: one quit question ----

fn quit_text(app: &App) -> Option<(bool, bool, String)> {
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

/// Job 1 running (held at its question) and job 2 waiting behind it.
fn one_running_one_waiting() -> (TempDir, App) {
    let (tmp, mut app) = fixture_job();
    hold_first(&mut app, &tmp);
    confirm(&mut app, KeyCode::F(5), "b.txt");
    assert_eq!(app.queue.waiting(), 1);
    (tmp, app)
}

#[test]
fn quitting_with_jobs_is_the_one_red_question_with_the_counts() {
    let (_tmp, mut app) = one_running_one_waiting();
    // the red question: only once the jobs hang (HDIR-337)
    app.give_up_on_jobs();
    press(&mut app, KeyCode::F(10));
    assert!(app.running, "asks first");
    let (cd, danger, text) = quit_text(&app).expect("the quit question");
    assert!(cd && danger, "{text}");
    assert!(text.contains("hdir를 강제로 끝낼까요?"), "{text}");
    assert!(text.contains("실행 중 1개, 대기 1개"), "{text}");
    assert!(text.contains("대기 중인 작업은"), "{text}");
    assert!(text.contains("5초"), "{text}");
    crate::i18n::with_lang(crate::i18n::Lang::En, || {
        app.refresh_quit_question();
        let (_, _, text) = quit_text(&app).unwrap();
        assert!(text.contains("running 1, waiting 1"), "{text}");
    });
}

#[test]
fn confirm_quit_off_still_asks_when_jobs_hang() {
    let (_tmp, mut app) = one_running_one_waiting();
    // the red question: only once the jobs hang (HDIR-337)
    app.give_up_on_jobs();
    app.settings.confirm_quit = false;
    for k in [KeyCode::F(10), KeyCode::Char('q')] {
        press(&mut app, k);
        assert!(app.running, "{k:?}");
        assert!(quit_text(&app).is_some(), "{k:?}: asks");
        press(&mut app, KeyCode::Esc);
        assert!(app.running && app.dialog.is_none());
    }
    assert_eq!(app.queue.waiting(), 1, "cancelling keeps every job");
    press(&mut app, KeyCode::F(10));
    end_by_force(&mut app);
    assert!(!app.running);
    assert_eq!(app.queue.waiting(), 0, "the waiting job is dropped");
}

// HDIR-217: the window cannot be drawn, so nothing can be asked
#[test]
fn a_close_nobody_can_be_asked_about_says_what_it_cuts_short() {
    let (tmp, mut app) = one_running_one_waiting();
    let mut out = Vec::new();
    app.quit_unasked(&mut out);
    let said = String::from_utf8(out).unwrap();
    assert!(said.contains("묻지 않고"), "{said:?}");
    assert!(said.contains("실행 중 1개, 대기 1개"), "{said:?}");
    assert!(said.contains("대기 중인 작업은"), "{said:?}");
    assert!(said.lines().all(|l| l.starts_with("hdir: ")), "{said:?}");
    // stopped like any quit: nothing more starts during the exit wait
    assert!(!app.running && app.cd_on_exit, "the shell still follows");
    assert_eq!(app.queue.waiting(), 0);
    assert!(app.finish_jobs(Duration::from_secs(30)));
    assert!(!tmp.path().join("dst/b.txt").exists());
    let mut again = Vec::new();
    app.quit_unasked(&mut again);
    assert!(again.is_empty(), "said once");
}

#[test]
fn a_close_nobody_can_be_asked_about_is_quiet_when_nothing_runs() {
    let (_tmp, mut app) = fixture_job();
    let mut out = Vec::new();
    app.quit_unasked(&mut out);
    assert!(out.is_empty() && !app.running);
}

#[test]
fn confirm_quit_off_without_jobs_quits_at_once_but_asks_with_a_task() {
    let (_tmp, mut app) = fixture_job();
    app.settings.confirm_quit = false;
    press(&mut app, KeyCode::F(10));
    assert!(!app.running && app.dialog.is_none());
    // HDIR-214 (the user's decision): a task that changes something
    // is asked about too, even when asking is off
    let (_tmp, mut app) = fixture_job();
    app.settings.confirm_quit = false;
    let (_tx, rx) = std::sync::mpsc::channel();
    app.task = Some(BgTask {
        rx,
        kind: BgKind::Undo,
    });
    app.give_up_on_jobs();
    press(&mut app, KeyCode::F(10));
    assert!(app.running);
    assert!(matches!(app.dialog, Some((_, PendingAction::Quit { .. }))));
}

#[test]
fn a_confirmed_quit_cancels_the_running_job_and_drops_the_waiting_ones() {
    let (tmp, mut app) = one_running_one_waiting();
    // the red question: only once the jobs hang (HDIR-337)
    app.give_up_on_jobs();
    press(&mut app, KeyCode::Char('q'));
    end_by_force(&mut app);
    assert!(!app.running);
    assert_eq!(app.queue.waiting(), 0);
    let mut out = Vec::new();
    assert!(app.quit_jobs(Duration::from_secs(30), &mut out));
    assert!(!tmp.path().join("dst/b.txt").exists());
}

#[test]
fn the_tick_after_a_confirmed_quit_starts_nothing_and_asks_nothing() {
    // a waiting job, a held delete and a question: none may begin
    let (tmp, mut app) = one_running_one_waiting();
    // a delete waiting behind them
    focus(&mut app, "b.txt");
    press(&mut app, KeyCode::F(8));
    press(&mut app, KeyCode::Enter);
    assert!(app.queue.waiting() >= 1);
    app.give_up_on_jobs();
    press(&mut app, KeyCode::F(10));
    end_by_force(&mut app);
    assert!(!app.running);
    let waiting_ids: Vec<_> = app.queue.rows().iter().map(|j| j.id).collect();
    release(&mut app); // the running job can end now
    for _ in 0..50 {
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(app.job.as_ref().is_some_and(|j| j.id == waiting_ids[0]));
    assert!(app.task.is_none(), "no delete started");
    assert!(app.dialog.is_none(), "no question opened");
    assert!(tmp.path().join("src/b.txt").exists());
    assert!(!tmp.path().join("dst/b.txt").exists());
    let mut out = Vec::new();
    assert!(app.quit_jobs(Duration::from_secs(30), &mut out));
}

/// A running job (held at its question) with the real guard on the
/// injected clock.
fn running_with_guard() -> (TempDir, App) {
    let (tmp, mut app) = fixture_job();
    hold_first(&mut app, &tmp);
    app.mono = fake_mono;
    app.ask_guard = Duration::from_millis(GUARD);
    (tmp, app)
}

#[test]
fn a_failed_file_job_fails_the_exit_and_says_so_once() {
    let (_tmp, mut app) = fixture_job();
    let t = tempfile::tempdir().unwrap();
    let handle = JobHandle::spawn(JobSpec {
        kind: JobKind::Copy,
        sources: vec![t.path().join("no such 한글 'file'")],
        dest_dir: t.path().to_path_buf(),
    });
    while !handle.is_finished() {
        std::thread::sleep(Duration::from_millis(2));
    }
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
    app.quit(Leaving::Cd);
    let mut out = Vec::new();
    assert!(!app.quit_jobs(Duration::from_secs(5), &mut out));
    let said = String::from_utf8(out).unwrap();
    assert_eq!(said.matches("파일 작업 오류").count(), 1, "{said}");
}

#[test]
fn a_trash_job_that_fails_during_the_exit_wait_lists_every_item_once() {
    let (_tmp, mut app) = fixture_job();
    let (tx, rx) = std::sync::mpsc::channel::<BgResult>();
    let meta = tasks::Meta {
        kind: tasks::Kind::Trash,
        destructive: true,
        ..Default::default()
    };
    let id = app.queue.enqueue(meta, dummy_queued()).id;
    app.queue.next_start();
    app.task_job = Some(id);
    app.task = Some(BgTask {
        rx,
        kind: BgKind::Trash,
    });
    app.quit(Leaving::Cd);
    tx.send(BgResult::Trash(crate::trash::TrackedDelete {
        results: vec![
            (PathBuf::from("a b"), Err("busy one".into())),
            (PathBuf::from("한"), Err("busy two".into())),
        ],
        undo: vec![],
        lost: 0,
    }))
    .unwrap();
    let mut out = Vec::new();
    assert!(!app.quit_jobs(Duration::from_secs(5), &mut out));
    let said = String::from_utf8(out).unwrap();
    for want in ["a b: busy one", "한: busy two", "실패 2개"] {
        assert_eq!(said.matches(want).count(), 1, "{want}: {said}");
    }
    assert_eq!(said.matches("busy one").count(), 1, "{said}");
    assert_eq!(said.lines().count(), 3, "{said}");
}

#[test]
fn a_delete_that_fails_during_the_exit_wait_is_reported_and_fails_the_exit() {
    let (_tmp, mut app) = fixture_job();
    let (tx, rx) = std::sync::mpsc::channel::<BgResult>();
    let id = app
        .queue
        .enqueue(
            tasks::Meta {
                kind: tasks::Kind::Trash,
                destructive: true,
                ..Default::default()
            },
            dummy_queued(),
        )
        .id;
    app.queue.next_start();
    app.task_job = Some(id);
    app.task = Some(BgTask {
        rx,
        kind: BgKind::Trash,
    });
    app.quit(Leaving::Cd);
    tx.send(BgResult::Trash(crate::trash::TrackedDelete {
        results: vec![(
            PathBuf::from("x"),
            Err("denied \u{1b}[2J 'x'\nfake line".into()),
        )],
        undo: vec![],
        lost: 0,
    }))
    .unwrap();
    let mut out = Vec::new();
    assert!(!app.quit_jobs(Duration::from_secs(5), &mut out));
    let said = String::from_utf8(out).unwrap();
    assert!(said.contains("denied"), "{said}");
    assert!(
        !said.chars().any(|c| c.is_control() && c != '\n'),
        "{said:?}"
    );
    assert_eq!(said.lines().count(), 1, "one line, no forged one: {said:?}");
    // said once: a second call has nothing to add
    let mut again = Vec::new();
    assert!(app.quit_jobs(Duration::from_millis(10), &mut again));
    assert!(again.is_empty());
}

#[test]
fn a_delete_whose_worker_dies_during_the_exit_wait_is_reported_too() {
    let (_tmp, mut app) = fixture_job();
    let (tx, rx) = std::sync::mpsc::channel::<BgResult>();
    let meta = tasks::Meta {
        kind: tasks::Kind::Trash,
        destructive: true,
        ..Default::default()
    };
    let id = app.queue.enqueue(meta, dummy_queued()).id;
    app.queue.next_start();
    app.task_job = Some(id);
    app.task = Some(BgTask {
        rx,
        kind: BgKind::Trash,
    });
    app.quit(Leaving::Cd);
    drop(tx);
    let mut out = Vec::new();
    assert!(!app.quit_jobs(Duration::from_secs(5), &mut out));
    let said = String::from_utf8(out).unwrap();
    assert_eq!(said.matches("삭제 작업이 중단됨").count(), 1, "{said}");
}

#[test]
fn the_delete_shares_the_one_exit_deadline_with_the_file_job() {
    let (_tmp, mut app) = fixture_job();
    let t = tempfile::tempdir().unwrap();
    let (src, dst) = (t.path().join("s"), t.path().join("d"));
    fs::create_dir(&src).unwrap();
    fs::create_dir(&dst).unwrap();
    fs::write(src.join("big.bin"), vec![7u8; 3 << 20]).unwrap();
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    let (reached_tx, reached_rx) = std::sync::mpsc::channel::<()>();
    let rx = std::sync::Mutex::new(rx);
    let hook: crate::job::ChunkHook = Arc::new(move |_| {
        let _ = reached_tx.send(());
        let _ = rx.lock().unwrap().recv();
    });
    let handle = JobHandle::spawn_with(
        JobSpec {
            kind: JobKind::Copy,
            sources: vec![src.join("big.bin")],
            dest_dir: dst,
        },
        Some(hook),
    );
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
    reached_rx.recv_timeout(Duration::from_secs(30)).unwrap();
    // a delete that never ends
    let (_keep, rx) = std::sync::mpsc::channel::<BgResult>();
    let id = app
        .queue
        .enqueue(
            tasks::Meta {
                kind: tasks::Kind::Trash,
                destructive: true,
                ..Default::default()
            },
            dummy_queued(),
        )
        .id;
    app.queue.next_start();
    app.task_job = Some(id);
    app.task = Some(BgTask {
        rx,
        kind: BgKind::Trash,
    });
    app.quit(Leaving::Cd);
    // the file job lets go when quitting says that it waits for it:
    // the deadline is set by then, however slow the machine is
    struct LetGo(Option<std::sync::mpsc::Sender<()>>, Option<Instant>);
    impl std::io::Write for LetGo {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            if self.0.take().is_some() {
                self.1 = Some(Instant::now());
            }
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut out = LetGo(Some(tx), None);
    let limit = Duration::from_millis(300);
    assert!(!app.quit_jobs(limit, &mut out));
    let said = out.1.expect("it waited for the file job");
    let by = app.finish_by.expect("then for the delete");
    // a limit of its own would have begun after that
    assert!(by < said + limit, "one deadline, not one per wait");
    assert!(Instant::now() >= by, "the delete got what was left");
}

#[test]
fn esc_esc_at_the_quit_question_does_not_cancel_the_running_job() {
    let (_tmp, mut app) = running_with_guard();
    no_question(&mut app);
    press(&mut app, KeyCode::F(10));
    press(&mut app, KeyCode::Esc); // cancels the quit question
    assert!(app.dialog.is_none());
    // a held Esc keeps coming: each one slides the guard
    for _ in 0..6 {
        advance(300);
        press(&mut app, KeyCode::Esc);
        assert!(!app.job.as_ref().unwrap().cancelling, "job stays");
    }
    // another key ends the guard: the next Esc is a real Esc
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Esc);
    assert!(app.job.as_ref().unwrap().cancelling);
}

#[test]
fn an_esc_after_a_pause_cancels_the_job_again_and_n_has_the_same_guard() {
    for k in [KeyCode::Esc, KeyCode::Char('n')] {
        let (_tmp, mut app) = running_with_guard();
        // the red question: only once the jobs hang (HDIR-337)
        app.give_up_on_jobs();
        no_question(&mut app);
        press(&mut app, KeyCode::F(10));
        press(&mut app, k);
        advance(GUARD + 1);
        press(&mut app, KeyCode::Esc);
        assert!(app.job.as_ref().unwrap().cancelling, "{k:?}");
        let (_tmp, mut app) = running_with_guard();
        // the red question: only once the jobs hang (HDIR-337)
        app.give_up_on_jobs();
        no_question(&mut app);
        press(&mut app, KeyCode::F(10));
        press(&mut app, k);
        advance(50);
        press(&mut app, KeyCode::Esc);
        assert!(!app.job.as_ref().unwrap().cancelling, "{k:?}");
    }
}

#[test]
fn typing_q_y_fast_with_hung_jobs_does_not_quit_nor_does_f10_f10() {
    {
        let second = 'y';
        let (_tmp, mut app) = running_with_guard();
        // the red question: only once the jobs hang (HDIR-337)
        app.give_up_on_jobs();
        press(&mut app, KeyCode::Char('q'));
        advance(100);
        press(&mut app, KeyCode::Char(second));
        assert!(app.running, "{second}: typed too fast to be an answer");
        advance(GUARD + 1);
        press(&mut app, KeyCode::Char(second));
        assert!(app.running, "{second}: it only moves to the button");
        advance(GUARD + 1);
        press(&mut app, KeyCode::Enter);
        assert!(!app.running, "{second}: after a pause it answers");
        app.quit_jobs(Duration::from_secs(30), &mut Vec::new());
    }
    let (_tmp, mut app) = running_with_guard();
    // the red question: only once the jobs hang (HDIR-337)
    app.give_up_on_jobs();
    press(&mut app, KeyCode::F(10));
    advance(10);
    press(&mut app, KeyCode::F(10));
    assert!(app.running, "nor does F10 twice");
    end_by_force(&mut app);
    app.quit_jobs(Duration::from_secs(30), &mut Vec::new());
    // nothing to lose: `q` `y` is as fast as ever
    let (_tmp, mut app) = fixture_job();
    app.mono = fake_mono;
    app.ask_guard = Duration::from_millis(GUARD);
    press(&mut app, KeyCode::Char('q'));
    press(&mut app, KeyCode::Char('y'));
    assert!(!app.running);
}

#[test]
fn a_held_y_or_enter_never_answers_the_quit_question() {
    for code in [KeyCode::Char('y'), KeyCode::Enter] {
        let (_tmp, mut app) = fixture_job();
        press(&mut app, KeyCode::F(10));
        app.handle_key(KeyEvent::new_with_kind(
            code,
            KeyModifiers::NONE,
            KeyEventKind::Repeat,
        ));
        assert!(app.running && quit_text(&app).is_some(), "{code:?}");
        press(&mut app, code);
        assert!(!app.running, "{code:?}: a real press does");
    }
}

#[test]
fn a_rename_notice_after_the_quit_is_kept_for_the_exit_not_opened() {
    let (_tmp, mut app) = fixture_job();
    app.quit(Leaving::Cd);
    app.notice_stranded("boom", &[("a.tmp".into(), "a.txt".into())]);
    assert!(app.dialog.is_none());
    assert_eq!(app.leftover_notices().len(), 1);
    // one that was already waiting does not open either
    let (_tmp, mut app) = fixture_job();
    app.stranded_waiting
        .push(("boom".into(), vec![("a.tmp".into(), "a.txt".into())]));
    app.quit(Leaving::Cd);
    app.tick();
    assert!(app.dialog.is_none());
    assert_eq!(app.leftover_notices().len(), 1);
}

#[test]
fn nothing_starts_or_opens_in_a_tick_once_the_app_is_stopping() {
    // a question waiting for its turn
    let (tmp, mut app) = fixture_job();
    hold_first(&mut app, &tmp);
    let id = app.job.as_ref().unwrap().id;
    app.pending_conflict = Some(tmp.path().join("dst/a.txt"));
    app.ask_fresh = Some(id);
    app.ask_wanted = Some(id);
    app.quit(Leaving::Cd);
    app.tick();
    assert!(app.dialog.is_none(), "{:?}", app.dialog);
    // a job that turns up in the queue after the quit never starts
    let (_t2, mut app) = fixture_job();
    app.quit(Leaving::Cd);
    let id = app.queue.enqueue(tasks::Meta::default(), dummy_queued()).id;
    app.tick();
    assert!(app.job.is_none() && app.task.is_none());
    assert_eq!(state_of(&app, id), State::Waiting);
    let mut out = Vec::new();
    app.quit_jobs(Duration::from_secs(5), &mut out);
}

#[test]
fn a_question_that_arrives_over_the_quit_question_does_not_replace_it() {
    let (tmp, mut app) = fixture_job();
    fs::write(tmp.path().join("dst/a.txt"), "OLD").unwrap();
    app.panels[1].reload();
    confirm(&mut app, KeyCode::F(5), "a.txt");
    app.give_up_on_jobs();
    press(&mut app, KeyCode::F(10)); // before the worker asks
    assert!(quit_text(&app).is_some() || app.dialog.is_some());
    if quit_text(&app).is_none() {
        // the question was faster: send it back, then ask to quit
        press(&mut app, KeyCode::F(10));
    }
    for _ in 0..100 {
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(quit_text(&app).is_some(), "{:?}", app.dialog);
    // cancelling the quit leaves the question reachable
    press(&mut app, KeyCode::Esc);
    assert!(app.running && app.dialog.is_none());
    assert!(app.pending_conflict.is_some(), "the question waits");
    assert!(!app.job.as_ref().unwrap().cancelling, "the job goes on");
    open_question(&mut app);
    assert!(matches!(app.dialog, Some((_, PendingAction::Conflict))));
    press(&mut app, KeyCode::Char('s'));
    wait_idle(&mut app);
}

#[test]
fn a_quit_key_sends_a_waiting_question_back_and_only_its_button_quits() {
    let key = KeyCode::F(10);
    let (_tmp, mut app) = question_at_t0();
    // the red question: only once the jobs hang (HDIR-337)
    app.give_up_on_jobs();
    advance(GUARD + 1);
    press(&mut app, key);
    assert!(quit_text(&app).is_some(), "the quit question is open");
    assert!(app.pending_conflict.is_some(), "the question waits");
    press(&mut app, key);
    assert!(app.running, "a second quit key does not end by force");
    end_by_force(&mut app);
    assert!(!app.running);
    let mut out = Vec::new();
    app.quit_jobs(Duration::from_secs(5), &mut out);
}

#[test]
fn typing_q_over_a_question_cannot_go_on_to_quit_by_accident() {
    // `q` is a plain letter bound in the panel: it opens the quit
    // question over a question that opened by itself. What the user
    // types next ("yes ...", Enter) must not confirm it.
    for next in [KeyCode::Char('y'), KeyCode::Enter, KeyCode::Char('q')] {
        let (_tmp, mut app) = question_at_t0();
        // the red question: only once the jobs hang (HDIR-337)
        app.give_up_on_jobs();
        advance(GUARD + 1);
        press(&mut app, KeyCode::Char('q'));
        assert!(quit_text(&app).is_some(), "{next:?}: q opens it");
        for _ in 0..8 {
            advance(120);
            press(&mut app, next);
            assert!(app.running, "{next:?}: typing never quits");
        }
        // after a real pause the user answers: y picks, Enter ends
        advance(GUARD + 1);
        press(&mut app, KeyCode::Char('y'));
        assert!(app.running, "{next:?}: y only moves to the button");
        advance(GUARD + 1);
        press(&mut app, KeyCode::Enter);
        assert!(!app.running, "{next:?}: a deliberate answer quits");
        let mut out = Vec::new();
        app.quit_jobs(Duration::from_secs(5), &mut out);
    }
}

#[test]
fn esc_and_n_cancel_the_quit_question_even_inside_the_guard() {
    for k in [KeyCode::Esc, KeyCode::Char('n')] {
        let (_tmp, mut app) = question_at_t0();
        // the red question: only once the jobs hang (HDIR-337)
        app.give_up_on_jobs();
        advance(GUARD + 1);
        press(&mut app, KeyCode::Char('q'));
        advance(50);
        press(&mut app, k);
        assert!(app.running && app.dialog.is_none(), "{k:?}");
        finish_by_skipping(&mut app);
    }
}

#[test]
fn a_double_tap_of_the_quit_key_does_not_end_by_force() {
    // not even F10, F10: ending by force takes its button
    let (_tmp, mut app) = question_at_t0();
    // the red question: only once the jobs hang (HDIR-337)
    app.give_up_on_jobs();
    advance(GUARD + 1);
    press(&mut app, KeyCode::F(10));
    advance(10);
    press(&mut app, KeyCode::F(10));
    assert!(app.running && quit_text(&app).is_some());
    end_by_force(&mut app);
    assert!(!app.running);
    let mut out = Vec::new();
    app.quit_jobs(Duration::from_secs(5), &mut out);
}

#[test]
fn leftover_rename_notices_are_safe_to_print() {
    let (_tmp, mut app) = fixture_job();
    press(&mut app, KeyCode::Char(':'));
    app.notice_stranded("boom\x1b[2J", &[("a\nb.tmp".into(), "c\x1b.txt".into())]);
    let left = app.leftover_notices();
    assert_eq!(left.len(), 1, "{left:?}");
    assert!(!left[0].chars().any(|c| c.is_control()), "{:?}", left[0]);
    assert!(left[0].contains("a?b.tmp"), "{:?}", left[0]);
}

#[test]
fn the_exit_wait_reports_each_thing_once() {
    let (_tmp, mut app) = fixture_job();
    let mut out = Vec::new();
    assert!(app.quit_jobs(Duration::from_millis(50), &mut out));
    assert!(out.is_empty(), "{}", String::from_utf8_lossy(&out));
    // a delete that cannot be stopped and does not end in time
    let (_tx, rx) = std::sync::mpsc::channel::<BgResult>();
    let id = app
        .queue
        .enqueue(
            tasks::Meta {
                kind: tasks::Kind::Trash,
                destructive: true,
                ..Default::default()
            },
            dummy_queued(),
        )
        .id;
    app.queue.next_start();
    app.task_job = Some(id);
    app.task = Some(BgTask {
        rx,
        kind: BgKind::Trash,
    });
    app.quit(Leaving::Cd);
    let started = Instant::now();
    assert!(!app.quit_jobs(Duration::from_millis(100), &mut out));
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "one bounded wait"
    );
    let text = String::from_utf8_lossy(&out).to_string();
    assert_eq!(text.matches("삭제가 일부만").count(), 1, "{text}");
    assert_eq!(text.lines().count(), 1, "{text}");
}
