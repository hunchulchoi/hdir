//! HDIR-166: delete without the trash (Shift+F8)

use super::*;
use std::sync::atomic::AtomicBool;

/// The `삭제` answer of the delete question: `y` picks the button, Enter
/// confirms.
fn yes(app: &mut App) {
    press(app, KeyCode::Char('y'));
    calm(app);
    press(app, KeyCode::Enter);
}

thread_local! {
    static CLOCK_MS: std::cell::Cell<u64> = const { std::cell::Cell::new(1_000_000) };
}

thread_local! {
    static BASE: Instant = Instant::now();
}

/// The app's monotonic clock in these tests: moves only by `later`.
fn fake_mono() -> Instant {
    BASE.with(|b| *b) + Duration::from_millis(CLOCK_MS.with(|c| c.get()))
}

pub(super) fn use_fake_time(app: &mut App) {
    app.mono = fake_mono;
    app.mono_epoch = BASE.with(|b| *b);
}

pub(super) fn later(ms: u64) {
    CLOCK_MS.with(|c| c.set(c.get() + ms));
}

/// Wait for the identity records of the open dialog and let the
/// settle time pass: what a person who looked at the dialog did.
fn calm(app: &mut App) {
    use_fake_time(app);
    let start = Instant::now();
    while app.dialog.is_some() && !app.perm_ready() {
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "records timed out"
        );
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
    later(1000);
}

fn shift(app: &mut App, code: KeyCode) {
    press_mods(app, code, KeyModifiers::SHIFT);
}

/// Root: adir/{inner.txt, deep/x.txt}, bdir, f.txt, g.txt, `한글 파일.txt`,
/// `it's.txt`. The home folder is another temp folder, so nothing here
/// is protected unless a test says so. The fake trash records any F8.
fn env() -> (TempDir, TempDir, App, Fake) {
    let (t, mut app, fake) = fixture_trash();
    let root = t.path().to_path_buf();
    fs::create_dir_all(root.join("adir").join("deep")).unwrap();
    fs::write(root.join("adir").join("inner.txt"), "x").unwrap();
    fs::write(root.join("adir").join("deep").join("x.txt"), "x").unwrap();
    fs::create_dir(root.join("bdir")).unwrap();
    fs::write(root.join("한글 파일.txt"), "x").unwrap();
    fs::write(root.join("it's.txt"), "x").unwrap();
    app.panels[0].reload();
    let home = tempfile::tempdir().unwrap();
    app.home_dir = Some(home.path().to_path_buf());
    (t, home, app, fake)
}

fn confirm_parts(app: &App) -> (String, Vec<String>, bool) {
    match &app.dialog {
        Some((
            Dialog::Choice {
                title,
                message,
                danger,
                ..
            },
            PendingAction::DeletePermanent { .. },
        )) => (title.clone(), message.clone(), *danger),
        _ => panic!("expected the permanent-delete dialog"),
    }
}

fn targets(app: &App) -> Vec<crate::permdel::Target> {
    match &app.dialog {
        Some((_, PendingAction::DeletePermanent { targets, .. })) => targets.clone(),
        _ => panic!("no permanent-delete dialog"),
    }
}

fn select_names(app: &mut App, names: &[&str]) {
    for n in names {
        cursor_to(app, n);
        press(app, KeyCode::Char(' '));
    }
}

#[test]
fn shift_f8_and_shift_delete_open_the_red_dialog_for_the_cursor_item() {
    for code in [KeyCode::F(8), KeyCode::Delete] {
        let (_t, _h, mut app, fake) = env();
        cursor_to(&mut app, "f.txt");
        shift(&mut app, code);
        let (title, message, danger) = confirm_parts(&app);
        assert!(danger, "red like the other permanent deletes");
        assert_eq!(title, "영구 삭제 (휴지통 안 거침)");
        assert!(message[0].contains("되돌릴 수 없"));
        assert_eq!(message[1], "f.txt");
        assert!(
            message.first().unwrap().contains("되돌릴 수 없"),
            "{message:?}"
        );
        assert!(fake.trashed.lock().unwrap().is_empty());
    }
}

/// Job 1: a copy of `name` to a folder that is not there.
fn failed_copy_of(app: &mut App, name: &str) {
    cursor_to(app, name);
    press(app, KeyCode::F(5));
    if let Some((Dialog::Input { value, cursor, .. }, _)) = app.dialog.as_mut() {
        *value = "no-such-folder".to_string();
        *cursor = value.chars().count();
    }
    press(app, KeyCode::Enter);
    wait_idle(app);
    app.dismiss_failures(); // its box is read
    assert_eq!(app.queue.get(1).unwrap().state, crate::tasks::State::Failed);
}

#[test]
fn a_permanent_delete_after_a_failed_copy_asks_again_with_cancel_as_default() {
    for lang in [crate::i18n::Lang::Ko, crate::i18n::Lang::En] {
        crate::i18n::with_lang(lang, || {
            let (t, _h, mut app, _f) = env();
            failed_copy_of(&mut app, "한글 파일.txt");
            shift(&mut app, KeyCode::F(8));
            yes(&mut app);
            let want = crate::i18n::t("앞 작업이 끝나지 않음", "An earlier job did not finish");
            match &app.dialog {
                Some((
                    Dialog::Choice {
                        title,
                        selected: 0,
                        message,
                        ..
                    },
                    _,
                )) => {
                    assert_eq!(title, want);
                    assert!(message[0].contains("#1"), "{message:?}");
                }
                other => panic!("no second question: {other:?}"),
            }
            assert!(app.job.is_none());
            press(&mut app, KeyCode::Enter); // the default: Cancel
            wait_idle(&mut app);
            assert!(app.dialog.is_none());
            assert!(t.path().join("한글 파일.txt").exists());
        });
    }
}

#[test]
fn confirming_the_second_question_deletes_for_good() {
    let (t, _h, mut app, _f) = env();
    failed_copy_of(&mut app, "it's.txt");
    shift(&mut app, KeyCode::F(8));
    yes(&mut app);
    assert!(matches!(
        &app.dialog,
        Some((
            Dialog::Choice { selected: 0, .. },
            PendingAction::DeletePermanentAfterProblem { .. }
        ))
    ));
    assert!(app.job.is_none(), "asked first");
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Enter);
    wait_idle(&mut app);
    assert!(!t.path().join("it's.txt").exists());
}

#[test]
fn an_unrelated_permanent_delete_is_not_asked_again() {
    let (t, _h, mut app, _f) = env();
    failed_copy_of(&mut app, "f.txt");
    cursor_to(&mut app, "it's.txt");
    shift(&mut app, KeyCode::F(8));
    yes(&mut app);
    assert!(app.dialog.is_none(), "{:?}", app.dialog);
    wait_idle(&mut app);
    assert!(!t.path().join("it's.txt").exists());
    assert!(t.path().join("f.txt").exists());
}

#[cfg(unix)]
#[test]
fn a_permanent_delete_through_a_link_after_a_problem_job_is_stopped_by_the_worker() {
    let (t, _h, mut app, _f) = env();
    failed_copy_of(&mut app, "f.txt");
    let other = tempfile::tempdir().unwrap();
    let link = other.path().join("lnk");
    std::os::unix::fs::symlink(t.path(), &link).unwrap();
    let target = |name: &str| {
        let path = link.join(name);
        let record = crate::permdel::record_of(&path, &crate::permdel::Probe::real())
            .map_err(|e| Some(e.to_string()));
        assert!(record.is_ok());
        crate::permdel::Target {
            path,
            kind: crate::permdel::Kind::File,
            record,
            listing_stale: false,
        }
    };
    app.run_permanent_delete(vec![target("f.txt"), target("it's.txt")], &[]);
    wait_idle(&mut app);
    assert!(t.path().join("f.txt").exists(), "stopped");
    assert!(!t.path().join("it's.txt").exists(), "the rest goes on");
    let job = app.queue.get(2).unwrap();
    assert!(job.state.problem(), "{:?}", job.state);
    let note = job.note.clone().unwrap_or_default();
    assert!(note.contains("#1"), "{note}");
    // trying again asks: the stopped delete is listed
    assert!(app.earlier_problem(&[link.join("f.txt")], None).is_some());
    // and a confirmed second question goes through
    let linked = [link.join("f.txt")];
    let asked = app.earlier_problem(&linked, None).unwrap().0;
    app.run_permanent_delete(vec![target("f.txt")], &asked);
    wait_idle(&mut app);
    assert!(!t.path().join("f.txt").exists());
}

/// A blocked item still counts when the batch is judged as a whole.
#[cfg(unix)]
#[test]
fn a_blocked_item_that_is_also_protected_still_refuses_the_whole_batch() {
    let (t, _h, mut app, _f) = env();
    let root = app.panels[0].cwd.clone();
    app.system_dirs = vec![root.join("adir")];
    failed_copy_of(&mut app, "adir");
    let other = tempfile::tempdir().unwrap();
    let link = other.path().join("lnk");
    std::os::unix::fs::symlink(t.path(), &link).unwrap();
    let targets = [("adir", PermKind::Dir), ("f.txt", PermKind::File)]
        .map(|(name, kind)| {
            let path = link.join(name);
            let record = crate::permdel::record_of(&path, &crate::permdel::Probe::real())
                .map_err(|e| Some(e.to_string()));
            assert!(record.is_ok());
            crate::permdel::Target {
                path,
                kind,
                record,
                listing_stale: false,
            }
        })
        .to_vec();
    app.run_permanent_delete(targets, &[]);
    wait_idle(&mut app);
    assert!(root.join("adir").join("inner.txt").exists());
    assert!(root.join("f.txt").exists(), "the whole batch is refused");
}

/// Shift+F8 on `cursor`, `more` added to the targets as if selected
/// with it, then yes to both questions.
#[cfg(unix)]
fn purge_with(app: &mut App, cursor: &str, more: &[(PathBuf, PermKind)]) {
    app.dismiss_failures(); // its box is read
    cursor_to(app, cursor);
    shift(app, KeyCode::F(8));
    calm(app);
    let Some((_, PendingAction::DeletePermanent { targets, .. })) = app.dialog.as_mut() else {
        panic!("no permanent-delete dialog");
    };
    for (path, kind) in more {
        let record = crate::permdel::record_of(path, &crate::permdel::Probe::real())
            .map_err(|e| Some(e.to_string()));
        assert!(record.is_ok());
        targets.push(crate::permdel::Target {
            path: path.clone(),
            kind: *kind,
            record,
            listing_stale: false,
        });
    }
    yes(app);
    match &app.dialog {
        Some((
            Dialog::Choice { message, .. },
            PendingAction::DeletePermanentAfterProblem { .. },
        )) => assert!(message[0].contains("#2"), "{message:?}"),
        other => panic!("no second question: {other:?}"),
    }
    press(app, KeyCode::Right);
    press(app, KeyCode::Enter);
    wait_idle(app);
}

/// #1 a failed copy of `first`, #2 of it's.txt; then it's.txt and
/// `reach` through a link are deleted for good.
#[cfg(unix)]
fn purge_past_a_problem(first: &str, reach: &str) {
    let (t, _h, mut app, _f) = env();
    failed_copy_of(&mut app, first);
    cursor_to(&mut app, "it's.txt");
    press(&mut app, KeyCode::F(5));
    if let Some((Dialog::Input { value, cursor, .. }, _)) = app.dialog.as_mut() {
        *value = "no-such-folder".to_string();
        *cursor = value.chars().count();
    }
    press(&mut app, KeyCode::Enter);
    wait_idle(&mut app);
    let other = tempfile::tempdir().unwrap();
    let link = other.path().join("lnk");
    std::os::unix::fs::symlink(t.path(), &link).unwrap();
    purge_with(&mut app, "it's.txt", &[(link.join(reach), PermKind::File)]);
    assert!(!t.path().join("it's.txt").exists(), "asked about, deleted");
    assert!(t.path().join(reach).exists(), "never asked about");
    let note = app.queue.get(3).unwrap().note.clone().unwrap_or_default();
    assert!(note.contains("#1"), "{note}");
}

#[cfg(unix)]
#[test]
fn confirming_a_permanent_delete_for_one_job_does_not_unblock_another() {
    purge_past_a_problem("f.txt", "f.txt");
}

#[cfg(unix)]
#[test]
fn a_permanent_delete_asked_for_a_job_still_being_checked_keeps_anothers_block() {
    let (t, _h, mut app, _f) = env();
    failed_copy_of(&mut app, "f.txt"); // #1
    cursor_to(&mut app, "g.txt");
    press(&mut app, KeyCode::F(5));
    if let Some((Dialog::Input { value, cursor, .. }, _)) = app.dialog.as_mut() {
        *value = "no-such-folder".to_string();
        *cursor = value.chars().count();
    }
    press(&mut app, KeyCode::Enter);
    wait_idle(&mut app);
    app.queue.set_real(2, crate::tasks::Real::Pending);
    let other = tempfile::tempdir().unwrap();
    let link = other.path().join("lnk");
    std::os::unix::fs::symlink(t.path(), &link).unwrap();
    purge_with(
        &mut app,
        "it's.txt",
        &[(link.join("f.txt"), PermKind::File)],
    );
    assert!(!t.path().join("it's.txt").exists());
    assert!(t.path().join("f.txt").exists());
}

#[cfg(unix)]
#[test]
fn another_jobs_folder_still_blocks_what_is_inside_it() {
    purge_past_a_problem("adir", "adir/inner.txt");
}

/// Shift+F8 on `cursor` (with `targets` instead, when given), yes: the
/// job lines of the second question.
fn ask_purge(app: &mut App, cursor: &str, instead: &[PathBuf]) -> Vec<String> {
    app.dismiss_failures(); // its box is read
    cursor_to(app, cursor);
    shift(app, KeyCode::F(8));
    calm(app);
    if !instead.is_empty() {
        let Some((_, PendingAction::DeletePermanent { targets, .. })) = app.dialog.as_mut() else {
            panic!("no permanent-delete dialog");
        };
        *targets = instead
            .iter()
            .map(|path| crate::permdel::Target {
                path: path.clone(),
                kind: PermKind::File,
                record: crate::permdel::record_of(path, &crate::permdel::Probe::real())
                    .map_err(|e| Some(e.to_string())),
                listing_stale: false,
            })
            .collect();
    }
    yes(app);
    match &app.dialog {
        Some((
            Dialog::Choice { message, .. },
            PendingAction::DeletePermanentAfterProblem { .. },
        )) => message
            .iter()
            .filter(|l| l.starts_with("작업 #"))
            .map(|l| l.chars().skip(3).take_while(|c| *c != '(').collect())
            .collect(),
        _ => Vec::new(),
    }
}

fn say_delete(app: &mut App) {
    press(app, KeyCode::Right);
    press(app, KeyCode::Enter);
    wait_idle(app);
}

/// F5 on `name` in `dir` fails; the panel goes back where it was.
fn failed_copy_in(app: &mut App, dir: &Path, name: &str) {
    let back = app.panels[0].cwd.clone();
    app.panels[0] = Panel::new(dir.to_path_buf());
    cursor_to(app, name);
    press(app, KeyCode::F(5));
    if let Some((Dialog::Input { value, cursor, .. }, _)) = app.dialog.as_mut() {
        *value = "no-such-folder".to_string();
        *cursor = value.chars().count();
    }
    press(app, KeyCode::Enter);
    wait_idle(app);
    app.dismiss_failures(); // its box is read
    app.panels[0] = Panel::new(back);
}

#[test]
fn a_permanent_delete_over_a_folder_job_and_a_file_job_is_answered_once() {
    for folder_first in [false, true] {
        let (_t, _h, mut app, _f) = env();
        let root = app.panels[0].cwd.clone();
        let adir = root.join("adir");
        if folder_first {
            failed_copy_in(&mut app, &root, "adir");
            failed_copy_in(&mut app, &adir, "inner.txt");
        } else {
            failed_copy_in(&mut app, &adir, "inner.txt");
            failed_copy_in(&mut app, &root, "adir");
        }
        assert_eq!(ask_purge(&mut app, "adir", &[]), ["#2", "#1"]);
        say_delete(&mut app);
        assert!(app.dialog.is_none(), "asked once");
        assert!(!adir.exists(), "{folder_first} {:?}", app.status);
    }
}

#[test]
fn a_permanent_delete_after_the_same_copy_failed_twice_is_answered_once() {
    let (_t, _h, mut app, _f) = env();
    let root = app.panels[0].cwd.clone();
    failed_copy_in(&mut app, &root, "f.txt");
    failed_copy_in(&mut app, &root, "f.txt");
    assert_eq!(ask_purge(&mut app, "f.txt", &[]), ["#2", "#1"]);
    say_delete(&mut app);
    assert!(!root.join("f.txt").exists(), "{:?}", app.status);
}

#[cfg(unix)]
#[test]
fn a_permanent_delete_stopped_at_a_link_is_answered_once_the_next_time() {
    let (t, _h, mut app, _f) = env();
    let root = app.panels[0].cwd.clone();
    failed_copy_in(&mut app, &root, "f.txt"); // #1
    let other = tempfile::tempdir().unwrap();
    let link = other.path().join("lnk");
    std::os::unix::fs::symlink(t.path(), &link).unwrap();
    let linked = [link.join("f.txt")];
    assert!(ask_purge(&mut app, "g.txt", &linked).is_empty());
    wait_idle(&mut app); // the worker stopped it (#2)
    assert!(root.join("f.txt").exists());
    assert_eq!(ask_purge(&mut app, "g.txt", &linked), ["#2", "#1"]);
    say_delete(&mut app);
    assert!(!root.join("f.txt").exists(), "{:?}", app.status);
}

#[test]
fn f8_still_moves_to_the_trash() {
    let (t, _h, mut app, fake) = env();
    cursor_to(&mut app, "f.txt");
    press(&mut app, KeyCode::F(8));
    assert!(matches!(
        &app.dialog,
        Some((
            Dialog::Confirm { danger: false, .. },
            PendingAction::Trash { .. }
        ))
    ));
    yes(&mut app);
    wait_idle(&mut app);
    assert_eq!(fake.trashed.lock().unwrap().len(), 1);
    assert!(app.job.is_none());
    let _ = t;
}

#[test]
fn the_dialog_names_five_items_counts_the_rest_and_flags_folders() {
    let (t, _h, mut app, _f) = env();
    for i in 1..=7 {
        fs::write(t.path().join(format!("n{i}.txt")), "x").unwrap();
    }
    fs::create_dir(t.path().join("zdir")).unwrap(); // sorts after the files
    app.panels[0].reload();
    settle(&mut app);
    select_names(
        &mut app,
        &[
            "n1.txt", "n2.txt", "n3.txt", "n4.txt", "n5.txt", "n6.txt", "n7.txt", "zdir",
        ],
    );
    shift(&mut app, KeyCode::F(8));
    let (_, message, _) = confirm_parts(&app);
    // the warning with the total, the names, the rest, the folder note
    assert!(message[0].contains("8개를 영구 삭제"), "{message:?}");
    assert_eq!(
        &message[1..6],
        ["n1.txt", "n2.txt", "n3.txt", "n4.txt", "n5.txt"]
    );
    assert_eq!(message[6], "외 3개");
    assert!(
        message.iter().any(|l| l.contains("폴더 1개")),
        "the folder is out of the first five but still announced: {message:?}"
    );
    assert!(message.first().unwrap().contains("되돌릴 수 없"));
}

#[test]
fn folders_are_marked_and_a_plain_file_gets_no_folder_note() {
    let (_t, _h, mut app, _f) = env();
    select_names(&mut app, &["adir", "f.txt"]);
    shift(&mut app, KeyCode::F(8));
    let (_, message, _) = confirm_parts(&app);
    assert!(
        message[1].starts_with("adir") && message[1].ends_with('/'),
        "{message:?}"
    );
    assert_eq!(message[2], "f.txt");
    assert!(message[0].contains("2개를 영구 삭제"), "{message:?}");
    assert!(
        message.iter().any(|l| l.contains("폴더 1개")),
        "{message:?}"
    );
    press(&mut app, KeyCode::Esc);
    select_names(&mut app, &["adir"]); // unselect
    shift(&mut app, KeyCode::F(8));
    let (_, message, _) = confirm_parts(&app);
    assert!(!message.iter().any(|l| l.contains("폴더")), "{message:?}");
}

#[test]
fn nothing_opens_on_the_parent_entry() {
    let (_t, _h, mut app, _f) = env();
    assert_eq!(name_at(&app, 0), "..");
    shift(&mut app, KeyCode::F(8));
    assert!(app.dialog.is_none() && app.job.is_none());
}

#[test]
fn esc_and_n_delete_nothing() {
    for key in [KeyCode::Esc, KeyCode::Char('n')] {
        let (t, _h, mut app, _f) = env();
        cursor_to(&mut app, "f.txt");
        shift(&mut app, KeyCode::F(8));
        press(&mut app, key);
        assert!(app.dialog.is_none() && app.job.is_none() && app.task.is_none());
        assert!(t.path().join("f.txt").exists());
    }
}

#[test]
fn confirming_deletes_on_a_worker_and_reports() {
    let (t, _h, mut app, fake) = env();
    let root = t.path().to_path_buf();
    select_names(&mut app, &["adir", "한글 파일.txt"]);
    shift(&mut app, KeyCode::F(8));
    yes(&mut app);
    assert!(app.dialog.is_none());
    assert!(app.job.is_some(), "a job on a worker, not inline");
    assert!(app.task.is_none());
    assert!(
        app.status.as_deref().unwrap().starts_with("영구 삭제 중"),
        "{:?}",
        app.status
    );
    wait_job(&mut app);
    assert!(!root.join("adir").exists() && !root.join("한글 파일.txt").exists());
    assert!(root.join("f.txt").exists() && root.join("bdir").exists());
    assert!(
        fake.trashed.lock().unwrap().is_empty(),
        "the trash is not used"
    );
    assert_eq!(
        app.status.as_deref(),
        Some("영구 삭제: 2개 (되돌릴 수 없음)")
    );
    assert!(app.panels[0].selected.is_empty());
    settle(&mut app);
    let names: Vec<&str> = app.panels[0]
        .entries
        .iter()
        .map(|e| e.name.as_str())
        .collect();
    assert!(
        !names.contains(&"adir") && !names.contains(&"한글 파일.txt"),
        "{names:?}"
    );
    // the other panel shows the same folder: reloaded too
    let other: Vec<&str> = app.panels[1]
        .entries
        .iter()
        .map(|e| e.name.as_str())
        .collect();
    assert_eq!(names, other);
}

#[test]
fn the_keys_still_work_while_it_runs() {
    let (t, _h, mut app, _f) = env();
    let (entered, release) = (
        Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicBool::new(false)),
    );
    hooked_job(
        &mut app,
        t.path(),
        &["f.txt", "g.txt"],
        &entered,
        &release,
        "f.txt",
    );
    wait_flag(&entered);
    let before = app.panels[0].cursor;
    press(&mut app, KeyCode::Down);
    assert_eq!(
        app.panels[0].cursor,
        before + 1,
        "the UI thread is not blocked"
    );
    release.store(true, Ordering::SeqCst);
    wait_job(&mut app);
}

#[test]
fn the_cursor_lands_where_f8_leaves_it() {
    let (_t, _h, mut app, _f) = env();
    cursor_to(&mut app, "f.txt");
    shift(&mut app, KeyCode::F(8));
    yes(&mut app);
    wait_job(&mut app);
    settle(&mut app);
    let after_perm = name_at(&app, 0);
    let (_t2, mut app2, _f2) = {
        let (t, mut a, f) = fixture_trash();
        fs::create_dir_all(t.path().join("adir").join("deep")).unwrap();
        fs::create_dir(t.path().join("bdir")).unwrap();
        fs::write(t.path().join("한글 파일.txt"), "x").unwrap();
        fs::write(t.path().join("it's.txt"), "x").unwrap();
        a.panels[0].reload();
        (t, a, f)
    };
    cursor_to(&mut app2, "f.txt");
    press(&mut app2, KeyCode::F(8));
    press(&mut app2, KeyCode::Enter);
    wait_idle(&mut app2);
    settle(&mut app2);
    assert_ne!(after_perm, "f.txt");
    assert_eq!(after_perm, name_at(&app2, 0));
}

#[test]
fn the_paths_are_the_ones_when_the_dialog_opened() {
    let (_t, _h, mut app, _f) = env();
    // as the panel spells it: macOS has its temp dir behind a link
    let root = app.panels[0].cwd.clone();
    cursor_to(&mut app, "f.txt");
    shift(&mut app, KeyCode::F(8));
    assert_eq!(
        targets(&app),
        vec![crate::permdel::Target {
            path: root.join("f.txt"),
            kind: crate::permdel::Kind::File,
            record: Err(None),
            listing_stale: false,
        }]
    );
    // the world moves on while the dialog is up
    app.panels[0].cursor = 0;
    app.panels[0].selected.insert(OsString::from("g.txt"));
    app.active = 1;
    app.panels[1].cursor = 0;
    yes(&mut app);
    wait_job(&mut app);
    assert!(!root.join("f.txt").exists());
    assert!(
        root.join("g.txt").exists(),
        "what was selected later is not deleted"
    );
}

#[test]
fn what_changed_kind_after_the_dialog_is_not_deleted() {
    let (t, _h, mut app, _f) = env();
    let root = t.path().to_path_buf();
    cursor_to(&mut app, "f.txt");
    shift(&mut app, KeyCode::F(8));
    calm(&mut app); // the records are taken of the file, then it changes
    fs::remove_file(root.join("f.txt")).unwrap();
    fs::create_dir(root.join("f.txt")).unwrap();
    fs::write(root.join("f.txt").join("precious"), "x").unwrap();
    yes(&mut app);
    wait_job(&mut app);
    assert!(root.join("f.txt").join("precious").exists());
    let st = app.status.clone().unwrap();
    assert!(
        st.contains("실패 1개") && st.contains("파일") && st.contains("폴더"),
        "{st}"
    );
}

#[test]
fn a_failure_is_counted_with_its_reason_and_the_rest_goes_on() {
    let (t, _h, mut app, _f) = env();
    let root = t.path().to_path_buf();
    select_names(&mut app, &["f.txt", "g.txt", "it's.txt"]);
    shift(&mut app, KeyCode::F(8));
    fs::remove_file(root.join("g.txt")).unwrap(); // gone before its turn
    yes(&mut app);
    wait_job(&mut app);
    assert!(!root.join("f.txt").exists() && !root.join("it's.txt").exists());
    let st = app.status.clone().unwrap();
    assert!(st.starts_with("영구 삭제: 2개, 실패 1개: "), "{st}");
    assert!(st.contains("g.txt"), "names what failed: {st}");
    // the failed one stays selected for another try; the deleted ones do not
    assert!(app.panels[0].selected.contains(OsStr::new("g.txt")));
    assert!(!app.panels[0].selected.contains(OsStr::new("f.txt")));
}

/// The test names its own folder as the system's: nothing here ever
/// tries to delete a real one.
#[test]
fn a_system_folder_is_refused_and_what_is_in_it_is_not() {
    let (_t, _h, mut app, _f) = env();
    let root = app.panels[0].cwd.clone();
    app.system_dirs = vec![root.join("adir")];
    select_names(&mut app, &["adir", "f.txt"]);
    shift(&mut app, KeyCode::F(8));
    yes(&mut app);
    wait_job(&mut app);
    assert!(root.join("adir").join("inner.txt").exists());
    assert!(root.join("f.txt").exists(), "the whole batch is refused");
    app.dismiss_failures(); // its box is read
    let st = app.status.clone().unwrap();
    assert!(
        st.contains("시스템 폴더는 영구 삭제할 수 없음: ") && st.contains("adir"),
        "{st}"
    );
    // inside it is allowed
    settle(&mut app);
    cursor_to(&mut app, "adir");
    press(&mut app, KeyCode::Enter);
    settle(&mut app);
    cursor_to(&mut app, "inner.txt");
    shift(&mut app, KeyCode::F(8));
    yes(&mut app);
    // the refused job is listed and covers it: asked once more
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Enter);
    wait_job(&mut app);
    assert!(!root.join("adir").join("inner.txt").exists());
}

#[test]
fn the_home_folder_and_what_holds_it_are_refused() {
    let (t, _h, mut app, _f) = env();
    let root = t.path().to_path_buf();
    // adir holds the home folder: adir/deep
    app.home_dir = Some(root.join("adir").join("deep"));
    cursor_to(&mut app, "adir");
    shift(&mut app, KeyCode::F(8));
    yes(&mut app);
    wait_job(&mut app);
    assert!(root.join("adir").join("deep").join("x.txt").exists());
    let st = app.status.clone().unwrap();
    assert!(st.contains("삭제 거부") && st.contains("실패 1개"), "{st}");
    // and the home folder itself
    app.home_dir = Some(root.join("bdir"));
    cursor_to(&mut app, "bdir");
    shift(&mut app, KeyCode::F(8));
    yes(&mut app);
    wait_job(&mut app);
    assert!(root.join("bdir").exists());
    // (no home at all is refused in permdel's tests: here the real
    // account home would still be known and protect on its own)
}

#[test]
fn another_job_running_blocks_it_and_nothing_is_deleted() {
    let (t, _h, mut app, _f) = env();
    cursor_to(&mut app, "f.txt");
    shift(&mut app, KeyCode::F(8));
    calm(&mut app); // the records are in before the other job starts
    let dest = tempfile::tempdir().unwrap();
    app.job = Some(RunningJob {
        finder: finder_glue::FinderWait::new(Default::default()),
        handle: JobHandle::spawn(JobSpec {
            kind: JobKind::Copy,
            sources: vec![],
            dest_dir: dest.path().to_path_buf(),
        }),
        view: ProgressView::new(JobKind::Copy),
        kind: JobKind::Copy,
        id: 0,
        cancelling: false,
        src_panel: 0,
        src_cwd: PathBuf::new(),
        src_server: None,
    });
    press(&mut app, KeyCode::Char('y'));
    later(1000);
    press(&mut app, KeyCode::Enter);
    let st = app.status.clone().unwrap();
    assert!(
        st.contains("다른 작업") && st.contains("영구 삭제를 하지 않음"),
        "{st}"
    );
    assert!(app.queue.active() == 0 && app.dialog.is_none());
    assert!(t.path().join("f.txt").exists());
}

fn wait_flag(f: &AtomicBool) {
    let start = Instant::now();
    while !f.load(Ordering::SeqCst) {
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "worker never got there"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// A delete job over `names` (files in `root`) that waits in the hook
/// for `block_on` until `release` is set.
fn hooked_job(
    app: &mut App,
    root: &Path,
    names: &[&str],
    entered: &Arc<AtomicBool>,
    release: &Arc<AtomicBool>,
    block_on: &str,
) {
    // spelled as the panel does: the temp folder may be behind a link
    let root = crate::platform::canonicalize(root).unwrap();
    let targets = names
        .iter()
        .map(|n| crate::permdel::Target {
            path: root.join(n),
            kind: crate::permdel::Kind::File,
            record: crate::permdel::record_of(&root.join(n), &crate::permdel::Probe::real())
                .map_err(|e| Some(e.to_string())),
            listing_stale: false,
        })
        .collect();
    let (e, r) = (Arc::clone(entered), Arc::clone(release));
    let wait_at = root.join(block_on);
    let hook: crate::job::ChunkHook = Arc::new(move |p| {
        if p == wait_at {
            e.store(true, Ordering::SeqCst);
            let start = Instant::now();
            while !r.load(Ordering::SeqCst) && start.elapsed() < Duration::from_secs(60) {
                std::thread::sleep(Duration::from_millis(2));
            }
        }
    });
    app.perm_delete_hook = Some(hook);
    app.run_permanent_delete(targets, &[]);
    assert!(app.job.is_some(), "it started at once, through the line");
}

#[test]
fn esc_stops_it_between_items_and_reports_what_was_done() {
    let (t, _h, mut app, _f) = env();
    let root = t.path().to_path_buf();
    let (entered, release) = (
        Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicBool::new(false)),
    );
    hooked_job(
        &mut app,
        &root,
        &["f.txt", "g.txt", "it's.txt"],
        &entered,
        &release,
        "g.txt",
    );
    wait_flag(&entered);
    press(&mut app, KeyCode::Esc);
    assert_eq!(app.status.as_deref(), Some("취소 중…"));
    assert!(app.job.as_ref().unwrap().cancelling);
    release.store(true, Ordering::SeqCst);
    wait_job(&mut app);
    assert!(!root.join("f.txt").exists() && !root.join("g.txt").exists());
    assert!(
        root.join("it's.txt").exists(),
        "the third item never started"
    );
    assert_eq!(
        app.status.as_deref(),
        Some("취소됨: 2개 삭제, 남은 1개 (되돌릴 수 없음)")
    );
    // the done ones are undo-proof, the cancelled run still left its barrier
    assert_eq!(app.undo.len(), 1);
}

// ---- undo ----

#[test]
fn undo_after_it_says_it_cannot_and_does_not_undo_older_work() {
    let (t, _h, mut app, _f) = env();
    let made = t.path().join("made");
    fs::create_dir(&made).unwrap();
    app.undo.push(UndoOp::Mkdir { path: made.clone() });
    cursor_to(&mut app, "f.txt");
    shift(&mut app, KeyCode::F(8));
    yes(&mut app);
    wait_job(&mut app);
    assert_eq!(app.undo.len(), 2);
    ctrl_z(&mut app);
    wait_idle(&mut app);
    let st = app.status.clone().unwrap();
    assert!(
        st.contains("영구 삭제 1개") && st.contains("되돌릴 수 없음"),
        "{st}"
    );
    assert!(!t.path().join("f.txt").exists(), "nothing came back");
    assert!(
        made.exists(),
        "the older operation was not undone by surprise"
    );
    ctrl_z(&mut app);
    wait_idle(&mut app);
    assert!(
        !made.exists(),
        "the next press undoes the older one on purpose"
    );
}

#[test]
fn with_nothing_older_undo_still_says_it_cannot() {
    let (_t, _h, mut app, _f) = env();
    cursor_to(&mut app, "f.txt");
    shift(&mut app, KeyCode::F(8));
    yes(&mut app);
    wait_job(&mut app);
    ctrl_z(&mut app);
    wait_idle(&mut app);
    assert!(app.status.as_deref().unwrap().contains("되돌릴 수 없음"));
    ctrl_z(&mut app);
    wait_idle(&mut app);
    assert_eq!(app.status.as_deref(), Some("되돌릴 작업 없음"));
}

#[test]
fn a_delete_that_removed_nothing_leaves_the_undo_stack_alone() {
    let (t, _h, mut app, _f) = env();
    cursor_to(&mut app, "f.txt");
    shift(&mut app, KeyCode::F(8));
    fs::remove_file(t.path().join("f.txt")).unwrap();
    yes(&mut app);
    wait_job(&mut app);
    assert_eq!(app.undo.len(), 0);
}

// ---- the same key elsewhere ----

#[test]
fn the_f9_menu_lists_it_and_runs_it() {
    let (t, _h, mut app, _f) = env();
    app.open_main_menu();
    let items = menu_items(&app);
    assert_eq!(items.len(), MENU_SETTINGS + 1);
    assert!(items[MENU_PURGE].contains("\\ D"), "{items:?}");
    assert!(items[MENU_PURGE].contains("영구 삭제"), "{items:?}");
    press(&mut app, KeyCode::Esc);
    cursor_to(&mut app, "f.txt");
    app.open_main_menu();
    for _ in 0..MENU_PURGE {
        press(&mut app, KeyCode::Down);
    }
    press(&mut app, KeyCode::Enter);
    let (_, message, danger) = confirm_parts(&app);
    assert!(danger);
    assert_eq!(message[1], "f.txt");
    assert!(t.path().join("f.txt").exists(), "only asked");
}

#[test]
fn help_lists_the_keys_and_the_action_can_be_remapped() {
    let (_t, app, _f) = fixture_trash();
    let help =
        crate::help_table::to_lines(&crate::screen::help_sections(&app.settings.keymap)).join("\n");
    assert!(help.contains("Shift+F8, Shift+Delete"), "{help}");
    assert!(help.contains("영구 삭제 (휴지통 안 거침)"), "{help}");
    let (_t2, mut remapped) = configured(
        "[keys.bind]\ndelete_permanent = \"Alt+X\"\n",
        Some("truecolor"),
    );
    cursor_to(&mut remapped, "f.txt");
    shift(&mut remapped, KeyCode::F(8));
    assert!(remapped.dialog.is_none(), "the old key is free");
    press_mods(&mut remapped, KeyCode::Char('x'), KeyModifiers::ALT);
    assert!(matches!(
        remapped.dialog,
        Some((_, PendingAction::DeletePermanent { .. }))
    ));
}

#[test]
fn the_dialog_and_the_result_come_in_english() {
    crate::i18n::with_lang(crate::i18n::Lang::En, || {
        let (_t, _h, mut app, _f) = env();
        select_names(&mut app, &["adir", "f.txt"]);
        shift(&mut app, KeyCode::F(8));
        let (title, message, _) = confirm_parts(&app);
        assert_eq!(title, "Delete permanently (skips the trash)");
        assert!(
            message.iter().any(|l| l.contains("1 folder")),
            "{message:?}"
        );
        assert!(
            message.first().unwrap().contains("cannot be undone"),
            "{message:?}"
        );
        yes(&mut app);
        assert!(
            app.status
                .as_deref()
                .unwrap()
                .starts_with("Deleting permanently")
        );
        wait_job(&mut app);
        assert_eq!(
            app.status.as_deref(),
            Some("Deleted permanently: 2 items (cannot be undone)")
        );
    });
}

#[test]
fn the_summary_covers_every_ending() {
    let report = |copied, warnings: &[&str], skipped, cancelled| {
        let mut r = OpReport::failed("");
        r.outcome = if cancelled {
            OpOutcome::Cancelled
        } else {
            OpOutcome::Done
        };
        r.copied = copied;
        r.skipped = skipped;
        r.warnings = warnings.iter().map(|w| (*w).to_string()).collect();
        r
    };
    assert_eq!(
        delete_summary(&report(3, &[], 0, false)),
        "영구 삭제: 3개 (되돌릴 수 없음)"
    );
    assert_eq!(
        delete_summary(&report(2, &["a: 액세스 거부", "b: x"], 0, false)),
        "영구 삭제: 2개, 실패 2개: a: 액세스 거부"
    );
    assert_eq!(
        delete_summary(&report(0, &["a: 액세스 거부"], 0, false)),
        "영구 삭제 실패 1개: a: 액세스 거부"
    );
    assert_eq!(
        delete_summary(&report(1, &[], 4, true)),
        "취소됨: 1개 삭제, 남은 4개 (되돌릴 수 없음)"
    );
    assert_eq!(
        delete_summary(&report(1, &["a: x"], 2, true)),
        "취소됨: 1개 삭제, 실패 1개, 남은 2개 (되돌릴 수 없음): a: x"
    );
    assert_eq!(
        delete_summary(&report(0, &[], 3, true)),
        "취소됨: 삭제 0개, 남은 3개"
    );
    let why = format!("d: boom{}", crate::permdel::partly_note());
    let mut part = report(1, &[&why], 0, false);
    part.partial = 1;
    let s = delete_summary(&part);
    assert!(s.contains("일부만 지워진 폴더 1개"), "{s}");
    // a folder cancelled part way is left, partly gone for good, and no failure
    let mut part = report(0, &[], 1, true);
    part.partial = 1;
    assert_eq!(
        delete_summary(&part),
        "취소됨: 삭제 0개, 남은 1개 (되돌릴 수 없음) · 일부만 지워진 폴더 1개"
    );
    crate::i18n::with_lang(crate::i18n::Lang::En, || {
        assert_eq!(
            delete_summary(&part),
            "Cancelled: 0 deleted, 1 left (cannot be undone) · 1 folders partly deleted"
        );
    });
    // beside one that did fail
    let why = format!("d: boom{}", crate::permdel::partly_note());
    let mut both = report(0, &[&why], 1, true);
    both.partial = 2;
    assert_eq!(
        delete_summary(&both),
        format!(
            "취소됨: 삭제 0개, 실패 1개, 남은 1개 (되돌릴 수 없음): {why} · 일부만 지워진 폴더 2개"
        )
    );
    // a long reason is cut
    let long = "x".repeat(300);
    assert!(
        delete_summary(&report(0, &[&long], 0, false))
            .chars()
            .count()
            < 120
    );
}

#[test]
fn a_bare_enter_cancels_and_the_cancel_button_is_the_one_lit() {
    let (t, _h, mut app, _f) = env();
    cursor_to(&mut app, "f.txt");
    shift(&mut app, KeyCode::F(8));
    let Some((
        Dialog::Choice {
            selected,
            options,
            danger,
            ..
        },
        _,
    )) = &app.dialog
    else {
        panic!("expected the two-button question");
    };
    assert_eq!(
        (options.as_slice(), *selected, *danger),
        (&["삭제".to_string(), "취소".to_string()][..], 1, true)
    );
    let shown = screen_text(&mut app);
    assert!(
        shown.contains("[ 삭제 ]") && shown.contains("[ 취소 ]"),
        "{shown}"
    );
    press(&mut app, KeyCode::Enter);
    assert!(app.dialog.is_none() && app.job.is_none() && app.task.is_none());
    assert!(t.path().join("f.txt").exists());
}

#[test]
fn y_alone_does_not_delete_and_y_then_enter_does() {
    let (t, _h, mut app, _f) = env();
    cursor_to(&mut app, "f.txt");
    shift(&mut app, KeyCode::F(8));
    press(&mut app, KeyCode::Char('y'));
    assert!(app.dialog.is_some() && app.job.is_none(), "y only picks");
    assert!(t.path().join("f.txt").exists());
    calm(&mut app);
    press(&mut app, KeyCode::Enter);
    wait_job(&mut app);
    assert!(!t.path().join("f.txt").exists());
}

#[test]
fn ctrl_or_alt_y_in_the_dialog_is_not_an_answer() {
    let (t, _h, mut app, _f) = env();
    cursor_to(&mut app, "f.txt");
    shift(&mut app, KeyCode::F(8));
    for m in [KeyModifiers::CONTROL, KeyModifiers::ALT] {
        press_mods(&mut app, KeyCode::Char('y'), m);
        assert!(app.dialog.is_some() && app.job.is_none(), "{m:?}");
    }
    press(&mut app, KeyCode::Enter); // still on Cancel
    assert!(app.dialog.is_none() && app.job.is_none());
    assert!(t.path().join("f.txt").exists());
}

fn draw_at(app: &mut App, w: u16, h: u16) {
    let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
    term.draw(|f| app.draw(f)).unwrap();
}

#[test]
fn a_terminal_too_small_for_the_dialog_does_not_let_it_confirm() {
    let (t, _h, mut app, _f) = env();
    cursor_to(&mut app, "f.txt");
    shift(&mut app, KeyCode::F(8));
    draw_at(&mut app, 80, 6);
    press(&mut app, KeyCode::Char('y'));
    calm(&mut app);
    press(&mut app, KeyCode::Enter);
    assert!(app.dialog.is_some() && app.job.is_none());
    assert!(
        app.status
            .as_deref()
            .unwrap()
            .contains("터미널이 너무 작아")
    );
    assert!(t.path().join("f.txt").exists());
    // Esc still cancels, and a bigger window lets it confirm
    draw_at(&mut app, 80, 24);
    calm(&mut app);
    press(&mut app, KeyCode::Enter);
    wait_job(&mut app);
    assert!(!t.path().join("f.txt").exists());
    shift(&mut app, KeyCode::F(8));
    draw_at(&mut app, 80, 6);
    press(&mut app, KeyCode::Esc);
    assert!(app.dialog.is_none());
}

#[test]
fn a_worker_that_died_is_not_reported_as_zero_deleted_and_leaves_a_barrier() {
    let (_t, _h, mut app, _f) = env();
    app.run_permanent_delete(vec![], &[]);
    assert!(app.job.is_some());
    let before = app.undo.len();
    app.finish_job(OpReport::failed("worker panicked"));
    let st = app.status.clone().unwrap();
    assert!(
        !st.contains("0개") && st.contains("일부 항목은 이미 지워졌을 수"),
        "{st}"
    );
    assert_eq!(app.undo.len(), before + 1, "the undo barrier");
    crate::i18n::with_lang(crate::i18n::Lang::En, || {
        let st = delete_summary(&OpReport::failed("worker panicked"));
        assert!(st.starts_with("Permanent delete stopped") && st.contains("may already"));
    });
}

/// Windows reads `foo ` and `foo.` in a plain path as `foo`. Enter the
/// folder, try to delete `both.txt` there, and report which of the two
/// folders still has it.
#[cfg(windows)]
fn delete_in_look_alike(suffix: &str) -> (bool, bool) {
    let (t, _h, mut app, _f) = env();
    let exact = |name: &str| crate::platform::verbatim_form(&t.path().join(name)).unwrap();
    let odd_name = format!("foo{suffix}");
    let (plain, odd) = (exact("foo"), exact(&odd_name));
    fs::create_dir(&plain).unwrap();
    fs::create_dir(&odd).unwrap();
    fs::write(plain.join("plain-only.txt"), "p").unwrap();
    fs::write(plain.join("both.txt"), "plain").unwrap();
    fs::write(odd.join("odd-only.txt"), "o").unwrap();
    fs::write(odd.join("both.txt"), "odd").unwrap();
    app.panels[0].reload();
    settle(&mut app);
    cursor_to(&mut app, &odd_name);
    press(&mut app, KeyCode::Enter);
    settle(&mut app);
    cursor_to(&mut app, "both.txt");
    shift(&mut app, KeyCode::F(8));
    yes(&mut app);
    wait_job(&mut app);
    (
        plain.join("both.txt").exists(),
        odd.join("both.txt").exists(),
    )
}

/// Entering `foo.` lists that very folder (HDIR-202): the file shown
/// there is deleted and the one in `foo` stays.
#[cfg(windows)]
#[test]
fn a_delete_in_a_folder_with_a_trailing_space_or_dot_stays_in_that_folder() {
    for suffix in [" ", "."] {
        let (plain_kept, odd_kept) = delete_in_look_alike(suffix);
        assert!(plain_kept, "{suffix:?}: the sibling lost its file");
        assert!(
            !odd_kept,
            "{suffix:?}: the file that was shown is still there"
        );
    }
}

#[cfg(windows)]
#[test]
fn read_only_files_nested_in_read_only_folders_several_levels_down_are_deleted() {
    let (t, _h, mut app, _f) = env();
    let deep = t.path().join("ro1").join("ro2").join("ro3");
    fs::create_dir_all(&deep).unwrap();
    for (i, f) in [
        t.path().join("ro1").join("a.txt"),
        t.path().join("ro1").join("ro2").join("b.txt"),
        deep.join("c.txt"),
    ]
    .iter()
    .enumerate()
    {
        fs::write(f, i.to_string()).unwrap();
        let mut perm = fs::metadata(f).unwrap().permissions();
        perm.set_readonly(true);
        fs::set_permissions(f, perm).unwrap();
    }
    for d in [&deep, &deep.parent().unwrap().to_path_buf()] {
        let mut perm = fs::metadata(d).unwrap().permissions();
        perm.set_readonly(true);
        fs::set_permissions(d, perm).unwrap();
    }
    app.panels[0].reload();
    settle(&mut app);
    cursor_to(&mut app, "ro1");
    shift(&mut app, KeyCode::F(8));
    yes(&mut app);
    wait_job(&mut app);
    assert!(!t.path().join("ro1").exists(), "{:?}", app.status);
}

// ---- the identity record is taken off the UI thread ----

fn hold_records(app: &mut App) -> Arc<AtomicBool> {
    let release = Arc::new(AtomicBool::new(false));
    let r = Arc::clone(&release);
    app.perm_record_hook = Some(Arc::new(move || {
        let start = Instant::now();
        while !r.load(Ordering::SeqCst) && start.elapsed() < Duration::from_secs(60) {
            std::thread::sleep(Duration::from_millis(2));
        }
    }));
    release
}

#[test]
fn delete_cannot_be_confirmed_before_the_records_are_in_and_esc_cancels_at_once() {
    let (t, _h, mut app, _f) = env();
    let release = hold_records(&mut app);
    cursor_to(&mut app, "f.txt");
    shift(&mut app, KeyCode::F(8));
    use_fake_time(&mut app);
    press(&mut app, KeyCode::Left);
    later(1000);
    press(&mut app, KeyCode::Enter);
    assert!(app.dialog.is_some() && app.job.is_none(), "not yet");
    assert!(
        app.status.as_deref().unwrap().contains("확인 중"),
        "{:?}",
        app.status
    );
    assert!(t.path().join("f.txt").exists());
    // Esc and n do not wait for it
    press(&mut app, KeyCode::Esc);
    assert!(app.dialog.is_none());
    release.store(true, Ordering::SeqCst);
}

#[test]
fn once_the_records_are_in_delete_goes_through() {
    let (t, _h, mut app, _f) = env();
    let release = hold_records(&mut app);
    cursor_to(&mut app, "f.txt");
    shift(&mut app, KeyCode::F(8));
    use_fake_time(&mut app);
    press(&mut app, KeyCode::Left);
    later(1000);
    press(&mut app, KeyCode::Enter);
    assert!(app.job.is_none());
    release.store(true, Ordering::SeqCst);
    calm(&mut app);
    press(&mut app, KeyCode::Enter);
    wait_job(&mut app);
    assert!(!t.path().join("f.txt").exists());
}

#[test]
fn a_late_record_never_attaches_to_a_later_dialog() {
    let (t, _h, mut app, _f) = env();
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let release = Arc::new(AtomicBool::new(false));
    let (c, r) = (Arc::clone(&calls), Arc::clone(&release));
    app.perm_record_hook = Some(Arc::new(move || {
        if c.fetch_add(1, Ordering::SeqCst) == 0 {
            let start = Instant::now();
            while !r.load(Ordering::SeqCst) && start.elapsed() < Duration::from_secs(60) {
                std::thread::sleep(Duration::from_millis(2));
            }
        }
    }));
    cursor_to(&mut app, "f.txt");
    shift(&mut app, KeyCode::F(8));
    press(&mut app, KeyCode::Esc); // closed before the records came
    cursor_to(&mut app, "g.txt");
    shift(&mut app, KeyCode::F(8));
    release.store(true, Ordering::SeqCst); // the first one finishes now
    calm(&mut app);
    let tg = targets(&app);
    assert_eq!(tg.len(), 1);
    assert_eq!(tg[0].path.file_name().unwrap(), "g.txt");
    let want = crate::permdel::record_of(&tg[0].path, &crate::permdel::Probe::real())
        .map_err(|e| Some(e.to_string()));
    assert!(want.is_ok() && tg[0].record == want, "{:?}", tg[0].record);
    assert!(t.path().join("f.txt").exists());
}

#[test]
fn many_selected_items_each_get_a_record() {
    let (_t, _h, mut app, _f) = env();
    select_names(&mut app, &["adir", "bdir", "f.txt", "g.txt", "it's.txt"]);
    shift(&mut app, KeyCode::F(8));
    calm(&mut app);
    let tg = targets(&app);
    assert_eq!(tg.len(), 5);
    assert!(tg.iter().all(|t| t.record.is_ok()), "{tg:?}");
}

#[test]
fn an_item_whose_record_failed_is_refused_and_the_others_still_go() {
    let (t, _h, mut app, _f) = env();
    let release = hold_records(&mut app);
    select_names(&mut app, &["f.txt", "g.txt"]);
    shift(&mut app, KeyCode::F(8));
    fs::remove_file(t.path().join("f.txt")).unwrap(); // gone before it is looked at
    release.store(true, Ordering::SeqCst);
    calm(&mut app);
    assert!(targets(&app).iter().any(|t| t.record.is_err()));
    press(&mut app, KeyCode::Char('y'));
    calm(&mut app);
    press(&mut app, KeyCode::Enter);
    wait_job(&mut app);
    assert!(!t.path().join("g.txt").exists());
    // why it could not be looked at is told, not thrown away
    assert!(
        app.status
            .as_deref()
            .unwrap()
            .contains("항목을 확인하지 못함"),
        "{:?}",
        app.status
    );
    assert!(
        app.status.as_deref().unwrap().contains("실패 1개"),
        "{:?}",
        app.status
    );
}

fn dir_link(link: &Path, target: &Path) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).unwrap();
    #[cfg(windows)]
    {
        let o = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
            .unwrap();
        assert!(o.status.success(), "{o:?}");
    }
}

#[test]
fn a_link_switched_after_the_dialog_opened_deletes_nothing_in_the_new_target() {
    let (t, _h, mut app, _f) = env();
    let root = t.path().to_path_buf();
    let (r41, r42) = (root.join("r41"), root.join("r42"));
    for r in [&r41, &r42] {
        fs::create_dir(r).unwrap();
        fs::write(r.join("data"), "x").unwrap();
    }
    dir_link(&root.join("current"), &r41);
    app.panels[0].reload();
    settle(&mut app);
    cursor_to(&mut app, "current");
    press(&mut app, KeyCode::Enter);
    settle(&mut app);
    cursor_to(&mut app, "data");
    shift(&mut app, KeyCode::F(8));
    calm(&mut app);
    // switched while the dialog is up
    crate::platform::remove_link(&root.join("current")).unwrap();
    dir_link(&root.join("current"), &r42);
    press(&mut app, KeyCode::Char('y'));
    calm(&mut app);
    press(&mut app, KeyCode::Enter);
    wait_job(&mut app);
    assert!(r41.join("data").exists() && r42.join("data").exists());
    assert!(
        app.status.as_deref().unwrap().contains("실패"),
        "{:?}",
        app.status
    );
}

// ---- Enter right after other keys is not a decision ----

#[test]
fn pasted_text_through_the_app_cannot_delete() {
    for text in ["foo\t\n", "\t\n", "copy\n"] {
        let (t, _h, mut app, _f) = env();
        cursor_to(&mut app, "f.txt");
        shift(&mut app, KeyCode::F(8));
        calm(&mut app);
        for c in text.chars() {
            later(4);
            let code = match c {
                '\n' => KeyCode::Enter,
                '\t' => KeyCode::Tab,
                c => KeyCode::Char(c),
            };
            press(&mut app, code);
        }
        assert!(app.job.is_none(), "{text:?}");
        assert!(t.path().join("f.txt").exists(), "{text:?}");
    }
}

#[test]
fn a_remapped_confirm_key_waits_too_and_an_ignored_one_changes_nothing() {
    let (_t, mut app) = configured("[keys.dialog]\nconfirm = \"Alt+C\"\n", Some("truecolor"));
    use_fake_time(&mut app);
    let f = app.panels[0].cwd.join("f.txt");
    cursor_to(&mut app, "f.txt");
    shift(&mut app, KeyCode::F(8));
    calm(&mut app);
    press(&mut app, KeyCode::Left);
    later(100);
    press_mods(&mut app, KeyCode::Char('c'), KeyModifiers::ALT);
    assert!(app.dialog.is_some() && app.job.is_none() && f.exists());
    later(1000);
    press_mods(&mut app, KeyCode::Char('c'), KeyModifiers::ALT);
    assert!(app.job.is_some(), "after the quiet time it deletes");
    wait_job(&mut app);
    assert!(!f.exists());
}

// ---- the total on the first line ----

fn box_rows(app: &mut App, w: u16, h: u16) -> Vec<String> {
    let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
    term.draw(|f| app.draw(f)).unwrap();
    let buf = term.backend().buffer().clone();
    (0..h)
        .map(|y| (0..w).map(|x| buf[(x, y)].symbol().to_string()).collect())
        .collect()
}

#[test]
fn the_total_starts_the_dialog_and_is_whole_in_both_languages_on_a_small_terminal() {
    for (lang, head) in [
        (crate::i18n::Lang::Ko, "347개를 영구 삭제합니다"),
        (
            crate::i18n::Lang::En,
            "347 item(s) will be permanently deleted",
        ),
    ] {
        crate::i18n::with_lang(lang, || {
            let (t, _h, mut app, _f) = env();
            for i in 0..347 {
                fs::write(t.path().join(format!("n{i:03}.dat")), "x").unwrap();
            }
            app.panels[0].reload();
            settle(&mut app);
            app.panels[0].selected = app.panels[0]
                .entries
                .iter()
                .filter(|e| e.name.ends_with(".dat"))
                .map(|e| e.os_name.clone())
                .collect();
            shift(&mut app, KeyCode::F(8));
            assert_eq!(targets(&app).len(), 347);
            for (w, h) in [(60u16, 10u16), (50, 12), (80, 24), (45, 20)] {
                let rows: Vec<Vec<char>> = box_rows(&mut app, w, h)
                    .iter()
                    .map(|r| r.chars().collect())
                    .collect();
                // the row with the total (a wide character of the panel
                // underneath may hide the box's left border, so the
                // border is not looked for)
                let (y, x) = rows
                    .iter()
                    .enumerate()
                    .find_map(|(y, r)| {
                        let text: String = r.iter().collect();
                        let at = text.find("347")?;
                        Some((y, text[..at].chars().count()))
                    })
                    .unwrap_or_else(|| panic!("{lang:?} {w}x{h}: no total"));
                // the warning: the rows from there to the blank row
                let mut warning = String::new();
                for r in &rows[y..] {
                    let cell: String = r[x..].iter().take_while(|&&c| c != '│').collect();
                    if cell.trim().is_empty() || cell.trim_start().starts_with("name") {
                        break;
                    }
                    warning.push_str(&cell.replace(' ', ""));
                }
                assert!(
                    warning.starts_with(&head.replace(' ', "")),
                    "{lang:?} {w}x{h}: {warning}"
                );
            }
        });
    }
}

// ---- Shift+F8 on the trash view uses the same safe question ----

#[test]
fn in_the_trash_view_f8_and_shift_f8_both_default_to_cancel() {
    let (_t, mut app, fake) = fixture_trash();
    let root = app.panels[0].cwd.clone();
    trash_files(&fake, &[root.join("f.txt")]);
    enter_trash(&mut app);
    press(&mut app, KeyCode::F(8));
    let f8 = app.dialog.as_ref().map(|d| d.0.clone());
    press(&mut app, KeyCode::Esc);
    shift(&mut app, KeyCode::F(8));
    assert!(matches!(
        &app.dialog,
        Some((
            Dialog::Choice {
                danger: true,
                selected: 1,
                ..
            },
            PendingAction::TrashPurge { .. }
        ))
    ));
    assert_eq!(app.dialog.as_ref().map(|d| d.0.clone()), f8);
    press(&mut app, KeyCode::Enter);
    assert!(app.dialog.is_none());
    wait_idle(&mut app);
    assert_eq!(fake.count(), 1, "a bare Enter deleted nothing");
    shift(&mut app, KeyCode::Delete);
    use_fake_time(&mut app);
    press(&mut app, KeyCode::Left);
    later(1000);
    press(&mut app, KeyCode::Enter);
    wait_idle(&mut app);
    assert_eq!(fake.count(), 0);
}

// ---- F7 in the trash view empties it, behind the safe question ----

#[test]
fn f7_in_the_trash_view_empties_all_of_it_after_the_safe_question() {
    let (_t, mut app, fake) = fixture_trash();
    let root = app.panels[0].cwd.clone();
    let files: Vec<PathBuf> = ["a.txt", "b.txt", "c.txt"]
        .iter()
        .map(|n| root.join(n))
        .collect();
    for f in &files {
        std::fs::write(f, "x").unwrap();
    }
    trash_files(&fake, &files);
    enter_trash(&mut app);
    // one row selected: emptying still takes all of them
    press(&mut app, KeyCode::Char(' '));
    press(&mut app, KeyCode::F(7));
    match &app.dialog {
        Some((
            Dialog::Choice {
                danger: true,
                selected: 1,
                ..
            },
            PendingAction::TrashPurge { entries, .. },
        )) => assert_eq!(entries.len(), 3, "every item"),
        other => panic!("the two-button question: {:?}", other.is_some()),
    }
    press(&mut app, KeyCode::Enter);
    assert!(app.dialog.is_none());
    wait_idle(&mut app);
    assert_eq!(fake.count(), 3, "a bare Enter deleted nothing");
    press(&mut app, KeyCode::F(7));
    use_fake_time(&mut app);
    press(&mut app, KeyCode::Left);
    later(1000);
    press(&mut app, KeyCode::Enter);
    wait_idle(&mut app);
    assert_eq!(fake.count(), 0, "emptied");
}

#[test]
fn f8_on_several_trash_items_asks_with_two_buttons_and_enter_cancels() {
    let (_t, mut app, fake) = fixture_trash();
    let root = app.panels[0].cwd.clone();
    let files: Vec<PathBuf> = ["a.txt", "b.txt"].iter().map(|n| root.join(n)).collect();
    for f in &files {
        std::fs::write(f, "x").unwrap();
    }
    trash_files(&fake, &files);
    enter_trash(&mut app);
    press_mods(&mut app, KeyCode::Char('a'), KeyModifiers::CONTROL);
    press(&mut app, KeyCode::F(8));
    assert!(
        matches!(
            &app.dialog,
            Some((
                Dialog::Choice {
                    danger: true,
                    selected: 1,
                    ..
                },
                PendingAction::TrashPurge { .. }
            ))
        ),
        "several items: the two-button question"
    );
    press(&mut app, KeyCode::Enter);
    wait_idle(&mut app);
    assert_eq!(fake.count(), 2, "a bare Enter deleted nothing");
}

#[test]
fn ctrl_a_while_typing_a_command_or_a_filter_selects_nothing() {
    let (_t, mut app, _fake) = fixture_trash();
    app.trash_views = [None, None];
    press(&mut app, KeyCode::Char(':'));
    press_mods(&mut app, KeyCode::Char('a'), KeyModifiers::CONTROL);
    assert!(app.panels[0].selected.is_empty(), "command line");
    press(&mut app, KeyCode::Esc);
    press_mods(&mut app, KeyCode::Char('f'), KeyModifiers::CONTROL);
    press_mods(&mut app, KeyCode::Char('a'), KeyModifiers::CONTROL);
    assert!(app.panels[0].selected.is_empty(), "filter input");
}

#[test]
fn ctrl_a_in_the_trash_view_selects_every_item_for_f8() {
    let (_t, mut app, fake) = fixture_trash();
    let root = app.panels[0].cwd.clone();
    let files: Vec<PathBuf> = ["a.txt", "b.txt"].iter().map(|n| root.join(n)).collect();
    for f in &files {
        std::fs::write(f, "x").unwrap();
    }
    trash_files(&fake, &files);
    enter_trash(&mut app);
    press_mods(&mut app, KeyCode::Char('a'), KeyModifiers::CONTROL);
    assert_eq!(app.trash_targets(0).len(), 2);
}

#[test]
fn f7_while_the_trash_is_still_read_or_failed_does_not_say_empty() {
    let (_t, mut app, _fake) = fixture_trash();
    enter_trash(&mut app);
    let v = app.trash_views[0].as_mut().unwrap();
    v.loading = true;
    press(&mut app, KeyCode::F(7));
    assert!(app.dialog.is_none());
    let status = app.status.clone().unwrap_or_default();
    assert!(status.contains("읽는 중"), "{status}");
    let v = app.trash_views[0].as_mut().unwrap();
    v.loading = false;
    v.error = Some("권한 없음".into());
    press(&mut app, KeyCode::F(7));
    assert!(app.dialog.is_none());
    let status = app.status.clone().unwrap_or_default();
    assert!(status.contains("권한 없음"), "{status}");
}

#[test]
fn f7_on_an_empty_trash_says_so_and_asks_nothing() {
    let (_t, mut app, _fake) = fixture_trash();
    enter_trash(&mut app);
    press(&mut app, KeyCode::F(7));
    assert!(app.dialog.is_none());
    let status = app.status.clone().unwrap_or_default();
    assert!(
        status.contains("비어") || status.contains("empty"),
        "{status}"
    );
}

// ---- round 3: monotonic time, bursts, stale listings ----

#[test]
fn the_settle_time_is_measured_on_the_monotonic_clock_not_the_wall_clock() {
    let (t, _h, mut app, _f) = env();
    use_fake_time(&mut app);
    cursor_to(&mut app, "f.txt");
    shift(&mut app, KeyCode::F(8));
    calm(&mut app);
    press(&mut app, KeyCode::Left);
    later(100);
    // the wall clock jumps back an hour: that is not "time passed"
    app.clock = || std::time::UNIX_EPOCH;
    press(&mut app, KeyCode::Enter);
    assert!(app.dialog.is_some() && app.job.is_none());
    assert!(t.path().join("f.txt").exists());
    // and a wall clock that jumps ahead is not either
    app.clock = || std::time::UNIX_EPOCH + Duration::from_secs(4_000_000_000);
    press(&mut app, KeyCode::Enter);
    assert!(app.job.is_none());
    later(400);
    press(&mut app, KeyCode::Enter);
    wait_job(&mut app);
    assert!(!t.path().join("f.txt").exists());
}

#[test]
fn an_enter_read_together_with_other_keys_does_not_confirm() {
    let (t, _h, mut app, _f) = env();
    use_fake_time(&mut app);
    cursor_to(&mut app, "f.txt");
    shift(&mut app, KeyCode::F(8));
    calm(&mut app);
    press(&mut app, KeyCode::Left);
    later(1000);
    app.burst = true; // the key was in the same read as others
    press(&mut app, KeyCode::Enter);
    assert!(app.dialog.is_some() && app.job.is_none());
    app.burst = false;
    later(1000);
    press(&mut app, KeyCode::Enter);
    wait_job(&mut app);
    assert!(!t.path().join("f.txt").exists());
}

#[test]
fn an_ignored_enter_says_so_in_the_status_line() {
    let (_t, _h, mut app, _f) = env();
    use_fake_time(&mut app);
    cursor_to(&mut app, "f.txt");
    shift(&mut app, KeyCode::F(8));
    calm(&mut app);
    press(&mut app, KeyCode::Left);
    later(50);
    press(&mut app, KeyCode::Enter);
    let st = app.status.clone().unwrap_or_default();
    assert!(st.contains("Enter") && st.contains("무시"), "{st:?}");
}

#[test]
fn cancelling_clears_the_checking_message() {
    let (_t, _h, mut app, _f) = env();
    let release = hold_records(&mut app);
    cursor_to(&mut app, "f.txt");
    shift(&mut app, KeyCode::F(8));
    assert!(app.status.as_deref().unwrap().contains("확인 중"));
    press(&mut app, KeyCode::Esc);
    assert!(app.dialog.is_none());
    assert_eq!(
        app.status, None,
        "the checking message went with the dialog"
    );
    release.store(true, Ordering::SeqCst);
}

#[test]
fn a_file_that_changed_after_the_listing_is_refused_with_a_refresh_request() {
    let (t, _h, mut app, _f) = env();
    // the panel listed f.txt (1 byte); it is another file by now
    fs::write(t.path().join("f.txt"), "five!").unwrap();
    select_names(&mut app, &["f.txt", "g.txt"]);
    shift(&mut app, KeyCode::F(8));
    press(&mut app, KeyCode::Char('y'));
    calm(&mut app);
    press(&mut app, KeyCode::Enter);
    wait_job(&mut app);
    assert!(t.path().join("f.txt").exists(), "it is not the listed file");
    assert!(!t.path().join("g.txt").exists(), "the others go");
    let st = app.status.clone().unwrap();
    assert!(
        st.contains("실패 1개") && st.contains("목록이 오래됨"),
        "{st}"
    );
}

#[test]
fn a_link_re_pointed_after_the_listing_does_not_delete_the_new_targets_files() {
    let (t, _h, mut app, _f) = env();
    let root = t.path().to_path_buf();
    let (r41, r42) = (root.join("r41"), root.join("r42"));
    fs::create_dir(&r41).unwrap();
    fs::create_dir(&r42).unwrap();
    fs::write(r41.join("data"), "old").unwrap();
    fs::write(r42.join("data"), "the other one, longer").unwrap();
    dir_link(&root.join("current"), &r41);
    app.panels[0].reload();
    settle(&mut app);
    cursor_to(&mut app, "current");
    press(&mut app, KeyCode::Enter);
    settle(&mut app);
    // listed: current/data is r41's. Switched before the dialog opens.
    crate::platform::remove_link(&root.join("current")).unwrap();
    dir_link(&root.join("current"), &r42);
    cursor_to(&mut app, "data");
    shift(&mut app, KeyCode::F(8));
    press(&mut app, KeyCode::Char('y'));
    calm(&mut app);
    press(&mut app, KeyCode::Enter);
    wait_job(&mut app);
    assert!(r41.join("data").exists() && r42.join("data").exists());
    assert!(
        app.status.as_deref().unwrap().contains("목록이 오래됨"),
        "{:?}",
        app.status
    );
}

#[test]
fn an_unchanged_listing_deletes_files_and_folders_as_before() {
    let (t, _h, mut app, _f) = env();
    select_names(&mut app, &["f.txt", "adir", "한글 파일.txt"]);
    shift(&mut app, KeyCode::F(8));
    press(&mut app, KeyCode::Char('y'));
    calm(&mut app);
    press(&mut app, KeyCode::Enter);
    wait_job(&mut app);
    assert!(!t.path().join("f.txt").exists() && !t.path().join("adir").exists());
    assert!(
        app.status.as_deref().unwrap().starts_with("영구 삭제: 3개"),
        "{:?}",
        app.status
    );
}

#[test]
fn left_then_enter_deletes() {
    let (t, _h, mut app, _f) = env();
    cursor_to(&mut app, "f.txt");
    shift(&mut app, KeyCode::F(8));
    press(&mut app, KeyCode::Left);
    assert!(app.dialog.is_some());
    calm(&mut app);
    press(&mut app, KeyCode::Enter);
    wait_job(&mut app);
    assert!(!t.path().join("f.txt").exists());
}

#[test]
fn n_and_esc_cancel_and_a_held_key_never_confirms() {
    let held = |code| KeyEvent::new_with_kind(code, KeyModifiers::NONE, KeyEventKind::Repeat);
    let (t, _h, mut app, _f) = env();
    cursor_to(&mut app, "f.txt");
    shift(&mut app, KeyCode::F(8));
    press(&mut app, KeyCode::Left); // on Delete
    for code in [KeyCode::Enter, KeyCode::Char('y')] {
        app.handle_key(held(code));
        assert!(app.dialog.is_some() && app.job.is_none(), "{code:?}");
    }
    press(&mut app, KeyCode::Char('n'));
    assert!(app.dialog.is_none() && app.job.is_none());
    assert!(t.path().join("f.txt").exists());
}

#[test]
fn a_remapped_confirm_key_acts_like_enter() {
    let (_t, mut app) = configured("[keys.dialog]\nconfirm = \"Alt+C\"\n", Some("truecolor"));
    let f = app.panels[0].cwd.join("f.txt");
    cursor_to(&mut app, "f.txt");
    shift(&mut app, KeyCode::F(8));
    press_mods(&mut app, KeyCode::Char('c'), KeyModifiers::ALT);
    assert!(
        app.dialog.is_none() && app.job.is_none(),
        "the highlighted button is Cancel"
    );
    assert!(f.exists());
    shift(&mut app, KeyCode::F(8));
    press(&mut app, KeyCode::Left);
    calm(&mut app);
    press_mods(&mut app, KeyCode::Char('c'), KeyModifiers::ALT);
    assert!(app.job.is_some(), "with Delete highlighted it deletes");
    wait_job(&mut app);
    assert!(!f.exists());
}

#[cfg(windows)]
#[test]
fn a_folder_that_fails_part_way_says_so_and_leaves_an_undo_barrier() {
    use std::os::windows::fs::OpenOptionsExt;
    let (t, _h, mut app, _f) = env();
    let locked = t.path().join("adir").join("deep").join("x.txt");
    let held = fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&locked)
        .unwrap();
    cursor_to(&mut app, "adir");
    shift(&mut app, KeyCode::F(8));
    yes(&mut app);
    wait_job(&mut app);
    drop(held);
    let st = app.status.clone().unwrap();
    assert!(st.contains("실패 1개") || st.contains("실패"), "{st}");
    assert!(st.contains("일부"), "{st}");
    assert!(locked.exists());
    assert_eq!(app.undo.len(), 1, "something may be gone for good");
    ctrl_z(&mut app);
    wait_idle(&mut app);
    assert!(
        app.status
            .as_deref()
            .unwrap()
            .contains("일부만 지워진 폴더 1개")
    );
}

#[test]
fn the_readme_documents_it() {
    let readme = include_str!("../../../README.md");
    for want in [
        "delete_permanent",
        "Shift+F8",
        "Shift+Delete",
        "영구 삭제",
        "되돌릴 수 없",
    ] {
        assert!(readme.contains(want), "README lacks {want}");
    }
}

// ---- the job line (round 4) ----

/// A permanent delete of `names` held in its worker at `block_on`.
/// Returns the flags and the held job's folder.
fn held(
    app: &mut App,
    root: &Path,
    names: &[&str],
    block_on: &str,
) -> (Arc<AtomicBool>, Arc<AtomicBool>) {
    let (entered, release) = (
        Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicBool::new(false)),
    );
    hooked_job(app, root, names, &entered, &release, block_on);
    wait_flag(&entered);
    (entered, release)
}

/// The right panel on an empty folder, so a copy has somewhere to go.
fn copy_target(app: &mut App) -> TempDir {
    let dst = tempfile::tempdir().unwrap();
    app.panels[1].cwd = dst.path().to_path_buf();
    app.panels[1].reload();
    settle(app);
    dst
}

#[test]
fn it_is_not_opened_while_a_job_runs_waits_or_a_task_runs() {
    let (t, _h, mut app, _f) = env();
    let root = t.path().to_path_buf();
    let (_e, release) = held(&mut app, &root, &["f.txt", "g.txt"], "g.txt");
    cursor_to(&mut app, "bdir");
    shift(&mut app, KeyCode::F(8));
    assert!(app.dialog.is_none(), "no question while a job runs");
    let st = app.status.clone().unwrap();
    assert!(
        st.contains("다른 작업") && st.contains("영구 삭제를 하지 않음"),
        "{st}"
    );
    release.store(true, Ordering::SeqCst);
    wait_job(&mut app);
    // a waiting entry alone is enough
    app.status = None;
    app.queue.enqueue(
        tasks::Meta::default(),
        Queued {
            what: What::Batches(vec![]),
            kind: JobKind::Copy,
            src_panel: 0,
            src_at: (None, PathBuf::new()),
        },
    );
    shift(&mut app, KeyCode::F(8));
    assert!(app.dialog.is_none() && app.status.is_some());
    // and a background task
    app.queue.drop_waiting();
    let (_tx, rx) = std::sync::mpsc::channel();
    app.task = Some(BgTask {
        rx,
        kind: BgKind::Undo,
    });
    app.status = None;
    shift(&mut app, KeyCode::F(8));
    assert!(app.dialog.is_none() && app.status.is_some());
    assert!(root.join("bdir").exists());
}

#[test]
fn a_waiting_job_refuses_it_at_confirmation_and_nothing_waits_for_it() {
    let (t, _h, mut app, _f) = env();
    cursor_to(&mut app, "f.txt");
    shift(&mut app, KeyCode::F(8));
    calm(&mut app);
    app.queue.enqueue(
        tasks::Meta::default(),
        Queued {
            what: What::Batches(vec![]),
            kind: JobKind::Copy,
            src_panel: 0,
            src_at: (None, PathBuf::new()),
        },
    );
    press(&mut app, KeyCode::Char('y'));
    later(1000);
    press(&mut app, KeyCode::Enter);
    assert!(app.dialog.is_none() && app.job.is_none());
    assert_eq!(app.queue.waiting(), 1, "only the other job is in line");
    assert!(t.path().join("f.txt").exists());
    assert!(app.status.clone().unwrap().contains("다른 작업"));
}

#[test]
fn it_is_never_put_in_line_while_the_app_is_quitting() {
    let (t, _h, mut app, _f) = env();
    cursor_to(&mut app, "f.txt");
    shift(&mut app, KeyCode::F(8));
    calm(&mut app);
    let targets = targets(&app);
    app.quitting = true;
    app.run_permanent_delete(targets, &[]);
    assert!(app.job.is_none() && app.queue.active() == 0);
    assert!(t.path().join("f.txt").exists());
}

#[test]
fn a_copy_confirmed_meanwhile_waits_and_starts_only_after_it() {
    let (t, _h, mut app, _f) = env();
    let root = t.path().to_path_buf();
    let dst = copy_target(&mut app);
    let (_e, release) = held(&mut app, &root, &["f.txt", "g.txt"], "g.txt");
    // the purge is a job in the line, running
    let id = app.job.as_ref().unwrap().id;
    assert_eq!(app.queue.running().unwrap().id, id);
    assert_eq!(app.queue.running().unwrap().meta.kind, tasks::Kind::Purge);
    cursor_to(&mut app, "it's.txt");
    press(&mut app, KeyCode::F(5));
    press(&mut app, KeyCode::Enter);
    let st = app.status.clone().unwrap();
    assert!(st.starts_with("대기열에 넣음"), "{st}");
    assert_eq!(app.queue.waiting(), 1);
    for _ in 0..20 {
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(app.job.as_ref().unwrap().id, id, "still the delete");
    assert!(!dst.path().join("it's.txt").exists(), "not next to it");
    release.store(true, Ordering::SeqCst);
    wait_job(&mut app);
    assert!(!root.join("f.txt").exists() && !root.join("g.txt").exists());
    assert!(dst.path().join("it's.txt").exists(), "ran after it");
    assert_eq!(app.queue.get(id).unwrap().state, tasks::State::Done);
}

#[test]
fn the_job_list_shows_it_while_it_runs() {
    let (t, _h, mut app, _f) = env();
    let root = t.path().to_path_buf();
    let (_e, release) = held(&mut app, &root, &["f.txt", "g.txt"], "g.txt");
    app.panel_action(Action::JobList);
    let text = draw_text(&mut app, 100, 30);
    assert!(
        text.contains("영구 삭제") && text.contains("실행 중"),
        "{text}"
    );
    release.store(true, Ordering::SeqCst);
    press(&mut app, KeyCode::Esc);
    wait_job(&mut app);
}

#[test]
fn the_quit_question_counts_it_as_a_running_job_also_without_confirm_quit() {
    let (t, _h, mut app, _f) = env();
    let root = t.path().to_path_buf();
    app.settings.confirm_quit = false;
    let (_e, release) = held(&mut app, &root, &["f.txt", "g.txt"], "g.txt");
    app.give_up_on_jobs();
    app.quit_or_ask(Leaving::Cd, Context::Panel);
    assert!(app.running, "asked, not quit");
    let Some((d, PendingAction::Quit { .. })) = &app.dialog else {
        panic!("expected the quit question: {:?}", app.dialog);
    };
    let text = format!("{d:?}");
    assert!(
        text.contains("실행 중 1개") && text.contains("영구 삭제가 진행 중"),
        "{text}"
    );
    release.store(true, Ordering::SeqCst);
    app.dialog = None;
    wait_job(&mut app);
}

#[test]
fn quitting_before_it_stops_says_that_part_may_be_gone() {
    let (t, _h, mut app, _f) = env();
    let root = t.path().to_path_buf();
    let (_e, release) = held(&mut app, &root, &["f.txt", "g.txt"], "g.txt");
    let mut err = Vec::new();
    assert!(!app.quit_jobs(Duration::from_millis(50), &mut err));
    let text = String::from_utf8(err).unwrap();
    assert!(text.contains("영구 삭제가 아직 진행 중"), "{text}");
    assert!(text.contains("일부는 이미 지워졌"), "{text}");
    assert!(!text.contains(".hdir-"), "it makes no such files: {text}");
    release.store(true, Ordering::SeqCst);
    wait_job(&mut app);
}

/// The check against the listing looks at `foo.` itself, not at the
/// `foo` a plain path would read.
#[cfg(windows)]
#[test]
fn an_item_named_with_a_trailing_dot_is_compared_with_itself() {
    for with_sibling in [false, true] {
        let (t, _h, mut app, _f) = env();
        let exact = |n: &str| crate::platform::verbatim_form(&t.path().join(n)).unwrap();
        fs::write(exact("odd."), "odd one").unwrap();
        if with_sibling {
            fs::create_dir(exact("odd")).unwrap();
        }
        app.panels[0].reload();
        settle(&mut app);
        cursor_to(&mut app, "odd.");
        shift(&mut app, KeyCode::F(8));
        calm(&mut app);
        assert!(
            targets(&app).iter().all(|t| !t.listing_stale),
            "sibling: {with_sibling}"
        );
        // it changes after it was listed: noticed, sibling or not
        press(&mut app, KeyCode::Esc);
        fs::write(exact("odd."), "odd one, longer").unwrap();
        shift(&mut app, KeyCode::F(8));
        calm(&mut app);
        assert!(
            targets(&app).iter().all(|t| t.listing_stale),
            "sibling: {with_sibling}"
        );
        press(&mut app, KeyCode::Esc);
        // listed again, it is deleted and the sibling stays
        app.panels[0].reload();
        settle(&mut app);
        cursor_to(&mut app, "odd.");
        shift(&mut app, KeyCode::F(8));
        yes(&mut app);
        wait_job(&mut app);
        assert!(!exact("odd.").exists(), "sibling: {with_sibling}");
        assert_eq!(exact("odd").exists(), with_sibling);
    }
}

#[test]
fn the_row_that_goes_up_is_never_deleted() {
    let (t, _h, mut app, _f) = env();
    press(&mut app, KeyCode::Home);
    assert!(matches!(
        app.panels[0].current().map(|e| &e.kind),
        Some(EntryKind::Parent)
    ));
    shift(&mut app, KeyCode::F(8));
    assert!(app.dialog.is_none() && app.job.is_none());
    assert!(t.path().join("f.txt").exists());
}

#[test]
fn quitting_waits_for_it_and_says_how_it_ended() {
    let (t, _h, mut app, _f) = env();
    let root = t.path().to_path_buf();
    let (_e, release) = held(&mut app, &root, &["f.txt", "g.txt", "it's.txt"], "g.txt");
    let r = Arc::clone(&release);
    let helper = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(100));
        r.store(true, Ordering::SeqCst);
    });
    let mut err = Vec::new();
    let _clean = app.quit_jobs(Duration::from_secs(5), &mut err);
    helper.join().unwrap();
    let text = String::from_utf8(err).unwrap();
    assert!(text.contains("취소됨") && text.contains("삭제"), "{text}");
    assert!(root.join("it's.txt").exists(), "the third never started");
}

#[test]
fn a_finished_one_updates_the_row_the_selection_the_panels_and_the_undo_marker() {
    let (t, _h, mut app, _f) = env();
    let root = t.path().to_path_buf();
    select_names(&mut app, &["f.txt", "g.txt"]);
    shift(&mut app, KeyCode::F(8));
    yes(&mut app);
    let id = app.job.as_ref().expect("started through the line").id;
    assert!(app.panels[0].selected.is_empty(), "left the selection");
    wait_job(&mut app);
    settle(&mut app);
    assert_eq!(app.queue.get(id).unwrap().state, tasks::State::Done);
    let st = app.status.clone().unwrap();
    assert!(st.starts_with("영구 삭제: 2개"), "{st}");
    assert!(
        app.panels[0]
            .entries
            .iter()
            .all(|e| e.name != "f.txt" && e.name != "g.txt"),
        "both panels were reloaded"
    );
    assert!(!root.join("f.txt").exists());
    assert_eq!(app.undo.len(), 1, "the barrier");
}

#[test]
fn a_cancelled_one_gives_the_selection_of_the_rest_back() {
    let (_t, _h, mut app, _f) = env();
    let (entered, release) = (
        Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicBool::new(false)),
    );
    let (e, r) = (Arc::clone(&entered), Arc::clone(&release));
    // the panel's spelling: the temp folder is behind a link on macOS
    let wait_at = app.panels[0].cwd.join("g.txt");
    app.perm_delete_hook = Some(Arc::new(move |p| {
        if p == wait_at {
            e.store(true, Ordering::SeqCst);
            let start = Instant::now();
            while !r.load(Ordering::SeqCst) && start.elapsed() < Duration::from_secs(60) {
                std::thread::sleep(Duration::from_millis(2));
            }
        }
    }));
    select_names(&mut app, &["f.txt", "g.txt", "it's.txt"]);
    shift(&mut app, KeyCode::F(8));
    yes(&mut app);
    wait_flag(&entered);
    let id = app.job.as_ref().unwrap().id;
    press(&mut app, KeyCode::Esc);
    release.store(true, Ordering::SeqCst);
    wait_job(&mut app);
    assert_eq!(app.queue.get(id).unwrap().state, tasks::State::Cancelled);
    let left: Vec<_> = app.panels[0].selected.iter().cloned().collect();
    assert_eq!(left, [OsString::from("it's.txt")], "what was not done");
}

#[test]
fn the_palette_opens_its_dialog_and_keys_read_in_a_burst_do_not_confirm_it() {
    let (t, _h, mut app, _f) = env();
    app.palette_settle = Duration::ZERO;
    app.palette_paste_gap = Duration::ZERO;
    cursor_to(&mut app, "f.txt");
    press_mods(&mut app, KeyCode::Char('e'), KeyModifiers::CONTROL);
    for c in "영구 삭제".chars() {
        press(&mut app, KeyCode::Char(c));
    }
    press(&mut app, KeyCode::Enter);
    let (_, _, danger) = confirm_parts(&app);
    assert!(danger, "the red question, not a deletion");
    assert!(app.job.is_none() && t.path().join("f.txt").exists());
    // "y" and Enter pasted together with the Enter that ran it
    calm(&mut app);
    app.burst = true;
    press(&mut app, KeyCode::Char('y'));
    press(&mut app, KeyCode::Enter);
    app.burst = false;
    assert!(app.dialog.is_some() && app.job.is_none());
    assert!(t.path().join("f.txt").exists());
    // typed one by one, with a quiet moment: it deletes
    later(1000);
    press(&mut app, KeyCode::Char('y'));
    later(1000);
    press(&mut app, KeyCode::Enter);
    wait_job(&mut app);
    assert!(!t.path().join("f.txt").exists());
}

#[test]
fn keys_typed_ahead_or_held_do_not_answer_the_delete_question_of_8() {
    let (t, _h, mut app, _f) = env();
    app.palette_settle = Duration::from_secs(3600);
    cursor_to(&mut app, "f.txt");
    press(&mut app, KeyCode::Char('\\'));
    press(&mut app, KeyCode::Char('8'));
    assert!(app.dialog.is_some(), "{:?}", app.status);
    app.burst = true;
    press(&mut app, KeyCode::Char('y'));
    press(&mut app, KeyCode::Enter);
    app.burst = false;
    assert!(
        app.dialog.is_some() && app.job.is_none(),
        "pasted keys are dropped"
    );
    for _ in 0..3 {
        press(&mut app, KeyCode::Char('8'));
    }
    app.handle_key(KeyEvent::new_with_kind(
        KeyCode::Char('8'),
        KeyModifiers::NONE,
        KeyEventKind::Repeat,
    ));
    assert!(app.dialog.is_some() && app.job.is_none(), "8 is no answer");
    assert!(t.path().join("f.txt").exists());
}

#[test]
fn keys_typed_ahead_or_held_do_not_answer_the_red_question_of_shift_d() {
    let (t, _h, mut app, _f) = env();
    app.palette_settle = Duration::ZERO;
    app.palette_paste_gap = Duration::ZERO;
    cursor_to(&mut app, "f.txt");
    press(&mut app, KeyCode::Char('\\'));
    press(&mut app, KeyCode::Char('D'));
    let (_, _, danger) = confirm_parts(&app);
    assert!(danger, "the red question");
    for _ in 0..3 {
        press(&mut app, KeyCode::Char('D'));
    }
    press(&mut app, KeyCode::Enter);
    assert!(
        app.dialog.is_none() && app.job.is_none(),
        "Cancel is the default"
    );
    press(&mut app, KeyCode::Char('\\'));
    press(&mut app, KeyCode::Char('D'));
    calm(&mut app);
    app.burst = true;
    press(&mut app, KeyCode::Char('y'));
    press(&mut app, KeyCode::Enter);
    app.burst = false;
    assert!(app.dialog.is_some() && app.job.is_none());
    assert!(t.path().join("f.txt").exists());
}

#[test]
fn a_reload_under_the_open_question_does_not_change_what_is_deleted() {
    let (t, _h, mut app, _f) = env();
    let root = t.path().to_path_buf();
    cursor_to(&mut app, "f.txt");
    shift(&mut app, KeyCode::F(8));
    assert!(app.watch_deferred(), "auto refresh waits for the answer");
    calm(&mut app);
    // a reload that was already on its way lands under the dialog
    fs::write(root.join("new.txt"), "n").unwrap();
    app.reload_both();
    settle(&mut app);
    assert!(app.panels[0].entries.iter().any(|e| e.name == "new.txt"));
    yes(&mut app);
    wait_job(&mut app);
    assert!(!root.join("f.txt").exists());
    assert!(root.join("new.txt").exists(), "never confirmed");
    assert!(root.join("g.txt").exists());
}

// ---- HDIR-459: no trash there, so ask ----

/// F8 on `names`, where the trash answers `why` for those of `refused`.
fn f8_refused(app: &mut App, fake: &Fake, names: &[&str], refused: &[(&str, String)]) {
    let cwd = app.panels[0].cwd.clone();
    for (name, why) in refused {
        fake.fail_paths
            .lock()
            .unwrap()
            .insert(cwd.join(name), why.clone());
    }
    select_names(app, names);
    use_fake_time(app);
    press(app, KeyCode::F(8));
    press(app, KeyCode::Enter);
    wait_idle(app);
    app.tick();
}

fn no_bin() -> String {
    crate::recycle::no_trash_on_network()
}

const THREE: [&str; 3] = ["f.txt", "g.txt", "한글 파일.txt"];

fn refused_two() -> [(&'static str, String); 3] {
    [
        ("f.txt", no_bin()),
        ("g.txt", "in use".to_string()),
        ("한글 파일.txt", no_bin()),
    ]
}

fn target_names(app: &App) -> Vec<String> {
    let mut names: Vec<String> = targets(app)
        .iter()
        .map(|t| t.path.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[test]
fn what_has_no_trash_is_asked_about_and_nothing_else() {
    let (_t, _h, mut app, fake) = env();
    f8_refused(&mut app, &fake, &THREE, &refused_two());
    let (_, message, danger) = confirm_parts(&app);
    assert!(danger);
    assert!(matches!(
        app.dialog,
        Some((Dialog::Choice { selected: 1, .. }, _))
    ));
    assert!(
        message[0].contains("2개") && message[0].contains("영구 삭제할까요"),
        "{message:?}"
    );
    assert_eq!(target_names(&app), ["f.txt", "한글 파일.txt"]);
    assert!(!app.fail_box.is_empty(), "the report stays behind it");
}

#[test]
fn a_bare_enter_on_that_question_leaves_the_items() {
    let (t, _h, mut app, fake) = env();
    f8_refused(&mut app, &fake, &THREE, &refused_two());
    calm(&mut app);
    press(&mut app, KeyCode::Enter);
    wait_idle(&mut app);
    assert!(app.dialog.is_none() && app.job.is_none());
    for name in THREE {
        assert!(t.path().join(name).exists(), "{name}");
    }
    assert!(!app.fail_box.is_empty());
}

#[test]
fn saying_yes_deletes_exactly_those_with_no_second_question() {
    let (t, _h, mut app, fake) = env();
    f8_refused(&mut app, &fake, &THREE, &refused_two());
    calm(&mut app);
    press(&mut app, KeyCode::Char('y'));
    later(1000);
    press(&mut app, KeyCode::Enter);
    assert!(app.dialog.is_none(), "{:?}", app.dialog);
    wait_idle(&mut app);
    assert!(!t.path().join("f.txt").exists());
    assert!(!t.path().join("한글 파일.txt").exists());
    assert!(t.path().join("g.txt").exists());
}

#[test]
fn keys_typed_as_the_question_comes_do_not_answer_it() {
    let (t, _h, mut app, fake) = env();
    f8_refused(&mut app, &fake, &THREE, &refused_two());
    let start = Instant::now();
    while !app.perm_ready() {
        assert!(start.elapsed() < Duration::from_secs(30), "no records");
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
    press(&mut app, KeyCode::Char('y'));
    press(&mut app, KeyCode::Enter);
    wait_idle(&mut app);
    assert!(t.path().join("f.txt").exists());
    assert!(matches!(
        app.dialog,
        Some((Dialog::Choice { selected: 1, .. }, _))
    ));
}

#[test]
fn other_failures_are_only_reported() {
    let (_t, _h, mut app, fake) = env();
    f8_refused(
        &mut app,
        &fake,
        &["f.txt"],
        &[("f.txt", "in use".to_string())],
    );
    assert!(app.dialog.is_none());
}

#[test]
fn the_question_waits_for_one_that_is_already_up() {
    let (_t, _h, mut app, fake) = env();
    let release = Arc::new(AtomicBool::new(false));
    *fake.gate.lock().unwrap() = Some(Arc::clone(&release));
    let cwd = app.panels[0].cwd.clone();
    fake.fail_paths
        .lock()
        .unwrap()
        .insert(cwd.join("f.txt"), no_bin());
    select_names(&mut app, &["f.txt"]);
    press(&mut app, KeyCode::F(8));
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::F(7));
    release.store(true, Ordering::SeqCst);
    wait_idle(&mut app);
    app.tick();
    assert!(
        matches!(app.dialog, Some((Dialog::Input { .. }, _))),
        "{:?}",
        app.dialog
    );
    press(&mut app, KeyCode::Esc);
    app.tick();
    assert_eq!(target_names(&app), ["f.txt"]);
}

fn boxed(app: &App) -> String {
    app.fail_box
        .waiting()
        .flat_map(|f| std::iter::once(f.summary.clone()).chain(f.details.clone()))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn what_is_asked_about_is_not_in_the_failure_box_too() {
    let (_t, _h, mut app, fake) = env();
    f8_refused(&mut app, &fake, &THREE, &refused_two());
    let said = boxed(&app);
    assert!(
        said.contains("g.txt") && said.contains("실패 1개"),
        "{said}"
    );
    assert!(
        !said.contains("f.txt") && !said.contains("한글 파일.txt"),
        "{said}"
    );
}

#[test]
fn nothing_but_questions_makes_no_failure_box() {
    let (_t, _h, mut app, fake) = env();
    f8_refused(&mut app, &fake, &["f.txt"], &[("f.txt", no_bin())]);
    assert!(app.fail_box.is_empty(), "{}", boxed(&app));
    assert_eq!(target_names(&app), ["f.txt"]);
}

#[test]
fn saying_no_tells_that_the_items_stay() {
    for code in [KeyCode::Enter, KeyCode::Esc] {
        let (t, _h, mut app, fake) = env();
        f8_refused(&mut app, &fake, &THREE, &refused_two());
        calm(&mut app);
        press(&mut app, code);
        assert!(app.dialog.is_none());
        let status = app.status.clone().unwrap();
        assert!(
            status.contains("2개") && status.contains("그대로 두었"),
            "{status}"
        );
        assert!(t.path().join("f.txt").exists());
    }
}

#[test]
fn the_question_speaks_of_windows_only_on_windows() {
    use crate::app::delete_glue::{purge_left, purge_question};
    crate::i18n::with_lang(crate::i18n::Lang::Ko, || {
        for said in [purge_question(2, true), purge_left(2, true)] {
            assert!(said.contains("Windows가 휴지통에 넣지 않는 항목"), "{said}");
        }
        let said = purge_question(2, false);
        assert!(said.contains("휴지통에 넣지 못한 항목 2개"), "{said}");
        assert!(said.contains("영구 삭제할까요"), "{said}");
    });
    crate::i18n::with_lang(crate::i18n::Lang::En, || {
        for said in [purge_question(2, true), purge_left(2, true)] {
            let want = "Windows would not put in the Recycle Bin";
            assert!(said.contains(want), "{said}");
        }
        for windows in [true, false] {
            for said in [purge_question(2, windows), purge_left(2, windows)] {
                assert!(!said.contains("no trash"), "{said}");
                assert!(!said.contains(" here"), "{said}");
                assert_eq!(said.contains("Windows"), windows, "{said}");
            }
        }
    });
}

/// F8 on `name` while its trash job is held: the question for it comes later.
fn f8_held(app: &mut App, fake: &Fake, name: &str) -> Arc<AtomicBool> {
    let release = Arc::new(AtomicBool::new(false));
    *fake.gate.lock().unwrap() = Some(Arc::clone(&release));
    let cwd = app.panels[0].cwd.clone();
    let mut fail = fake.fail_paths.lock().unwrap();
    fail.insert(cwd.join(name), no_bin());
    drop(fail);
    use_fake_time(app);
    cursor_to(app, name);
    press(app, KeyCode::F(8));
    press(app, KeyCode::Enter);
    release
}

fn finish_held(app: &mut App, release: &AtomicBool) {
    release.store(true, Ordering::SeqCst);
    wait_idle(app);
    app.tick();
}

#[test]
fn the_question_says_where_items_of_another_folder_are() {
    let (t, _h, mut app, fake) = env();
    let release = f8_held(&mut app, &fake, "한글 파일.txt");
    cursor_to(&mut app, "adir");
    press(&mut app, KeyCode::Enter);
    settle(&mut app);
    assert!(app.panels[0].cwd.ends_with("adir"));
    finish_held(&mut app, &release);
    let (_, message, _) = confirm_parts(&app);
    let folder = t.path().file_name().unwrap().to_string_lossy().into_owned();
    assert!(
        message[1].starts_with("위치: ") && message[1].ends_with(&folder),
        "{message:?}"
    );
    assert_eq!(message[2], "한글 파일.txt");
}

#[test]
fn items_of_two_jobs_are_one_question_that_says_where_each_is() {
    let (_t, _h, mut app, fake) = env();
    let release = f8_held(&mut app, &fake, "f.txt");
    cursor_to(&mut app, "adir");
    press(&mut app, KeyCode::Enter);
    settle(&mut app);
    let inner = app.panels[0].cwd.join("inner.txt");
    fake.fail_paths.lock().unwrap().insert(inner, no_bin());
    cursor_to(&mut app, "inner.txt");
    press(&mut app, KeyCode::F(8));
    press(&mut app, KeyCode::Enter);
    finish_held(&mut app, &release);
    assert_eq!(target_names(&app), ["f.txt", "inner.txt"]);
    let (_, message, _) = confirm_parts(&app);
    let inside = std::path::Path::new("adir").join("inner.txt");
    let inside = inside.display().to_string();
    assert!(message.iter().any(|l| l.ends_with(&inside)), "{message:?}");
    let root = std::path::Path::new("f.txt").display().to_string();
    assert!(
        message.iter().any(|l| l.ends_with(&root) && l != "f.txt"),
        "{message:?}"
    );
}

#[test]
fn another_file_under_the_name_of_an_offered_one_is_not_deleted() {
    let (t, _h, mut app, fake) = env();
    let release = f8_held(&mut app, &fake, "f.txt");
    press(&mut app, KeyCode::F(7));
    finish_held(&mut app, &release);
    let new = t.path().join("new");
    fs::write(&new, "another, and longer").unwrap();
    fs::rename(&new, t.path().join("f.txt")).unwrap();
    press(&mut app, KeyCode::Esc);
    app.tick();
    assert_eq!(target_names(&app), ["f.txt"]);
    calm(&mut app);
    press(&mut app, KeyCode::Char('y'));
    later(1000);
    press(&mut app, KeyCode::Enter);
    assert!(app.dialog.is_none(), "{:?}", app.dialog);
    wait_idle(&mut app);
    app.tick();
    let kept = fs::read_to_string(t.path().join("f.txt")).unwrap();
    assert_eq!(kept, "another, and longer");
    assert!(boxed(&app).contains("목록이 오래됨"), "{}", boxed(&app));
}

/// The yes to the question covers the job that refused, and no other.
#[test]
fn another_job_that_did_not_finish_still_asks_again() {
    let (t, _h, mut app, fake) = env();
    failed_copy_of(&mut app, "f.txt");
    let path = app.panels[0].cwd.join("f.txt");
    fake.fail_paths.lock().unwrap().insert(path, no_bin());
    use_fake_time(&mut app);
    cursor_to(&mut app, "f.txt");
    press(&mut app, KeyCode::F(8));
    press(&mut app, KeyCode::Enter);
    // the move to the trash asks about the failed copy itself
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Enter);
    wait_idle(&mut app);
    app.tick();
    assert_eq!(target_names(&app), ["f.txt"]);
    calm(&mut app);
    press(&mut app, KeyCode::Char('y'));
    later(1000);
    press(&mut app, KeyCode::Enter);
    assert!(
        matches!(
            app.dialog,
            Some((_, PendingAction::DeletePermanentAfterProblem { .. }))
        ),
        "{:?}",
        app.dialog
    );
    assert!(t.path().join("f.txt").exists());
}

/// What stayed is not in the failure box, so the question says why.
#[test]
fn the_question_says_what_stopped_a_network_item() {
    let (_t, _h, mut app, fake) = env();
    let cause = "final path: Access is denied. (os error 5)";
    let why = format!("{} (원인: {cause})", no_bin());
    f8_refused(&mut app, &fake, &["f.txt"], &[("f.txt", why)]);
    let (_, message, _) = confirm_parts(&app);
    assert_eq!(message[1], "f.txt");
    assert_eq!(message.last().unwrap(), &format!("원인: {cause}"));
}
