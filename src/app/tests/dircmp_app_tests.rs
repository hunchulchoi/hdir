use super::*;
use crate::dircmp::{Plan, State as St};
use std::time::UNIX_EPOCH;

fn set_mtime(p: &Path, secs: u64) {
    let f = fs::File::options().write(true).open(p).unwrap();
    f.set_modified(UNIX_EPOCH + Duration::from_secs(secs))
        .unwrap();
}

fn put(root: &Path, rel: &str, text: &str, secs: u64) {
    let p = root.join(rel);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(&p, text).unwrap();
    set_mtime(&p, secs);
}

/// Left and right folders:
/// - `only left.txt`, `newdir/deep 한글.txt`: left only
/// - `only-right.txt`: right only
/// - `newer.txt`: left newer (NEW / OLD)
/// - `same.txt`: same
/// - `differs.txt`: one byte against two, same time
fn dc_app() -> (TempDir, TempDir, App) {
    let (l, r) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let t0 = 5_000_000;
    put(l.path(), "only left.txt", "L1", t0);
    put(l.path(), "newdir/deep 한글.txt", "deep", t0);
    put(l.path(), "newer.txt", "NEW", t0 + 100);
    put(r.path(), "newer.txt", "OLD", t0);
    put(l.path(), "same.txt", "S", t0);
    put(r.path(), "same.txt", "S", t0);
    put(l.path(), "differs.txt", "a", t0);
    put(r.path(), "differs.txt", "bb", t0);
    put(r.path(), "only-right.txt", "R1", t0);
    let app = App::new(l.path().to_path_buf(), r.path().to_path_buf());
    (l, r, app)
}

fn ctrl_y(app: &mut App) {
    press_mods(app, KeyCode::Char('y'), KeyModifiers::CONTROL);
}

fn settle(app: &mut App) {
    let start = Instant::now();
    while app.dircmp.as_ref().is_some_and(|v| v.running()) {
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "compare timed out"
        );
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn open(app: &mut App) {
    ctrl_y(app);
    settle(app);
    assert!(app.dircmp.is_some(), "opened: {:?}", app.status);
}

fn state_of(app: &App, name: &str) -> St {
    let v = app.dircmp.as_ref().unwrap();
    v.rows
        .iter()
        .find(|r| r.rel() == Path::new(name))
        .unwrap_or_else(|| panic!("no row {name}"))
        .state
}

fn plan_of(app: &App, name: &str) -> Plan {
    let v = app.dircmp.as_ref().unwrap();
    v.rows
        .iter()
        .find(|r| r.rel() == Path::new(name))
        .unwrap()
        .plan
}

fn at(app: &mut App, name: &str) {
    let v = app.dircmp.as_mut().unwrap();
    let vis = v.visible();
    v.cursor = vis
        .iter()
        .position(|&i| v.rows[i].rel() == Path::new(name))
        .unwrap_or_else(|| panic!("{name} not shown"));
}

fn wait_entry(app: &mut App, panel: usize, name: &str) {
    let start = Instant::now();
    while !app.panels[panel].entries.iter().any(|e| e.name == name) {
        app.tick();
        assert!(start.elapsed() < Duration::from_secs(30), "no {name}");
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn ctrl_y_and_alt_y_open_it_with_the_states_of_the_folders() {
    let (_l, _r, mut app) = dc_app();
    open(&mut app);
    assert_eq!(state_of(&app, "only left.txt"), St::OnlyLeft);
    assert_eq!(state_of(&app, "newdir"), St::OnlyLeft);
    assert_eq!(state_of(&app, "only-right.txt"), St::OnlyRight);
    assert_eq!(state_of(&app, "newer.txt"), St::LeftNewer);
    assert_eq!(state_of(&app, "same.txt"), St::Same);
    assert_eq!(state_of(&app, "differs.txt"), St::Differs);
    let v = app.dircmp.as_ref().unwrap();
    // the folders as the panels hold them
    assert_eq!(v.left, app.panels[0].cwd);
    assert_eq!(v.right, app.panels[1].cwd);
    assert_eq!(v.rows.len(), 6, "a one-sided folder is one row");
    press(&mut app, KeyCode::Esc);
    assert!(app.dircmp.is_none());
    press_mods(&mut app, KeyCode::Char('y'), KeyModifiers::ALT);
    assert!(app.dircmp.is_some(), "Alt+Y opens it too");
}

#[test]
fn the_f9_menu_and_help_list_it() {
    crate::i18n::set_lang(crate::i18n::Lang::En);
    let (_l, _r, mut app) = dc_app();
    app.open_main_menu();
    assert_eq!(menu_items(&app).len(), MENU_SETTINGS + 1);
    assert!(menu_items(&app)[MENU_DIRCMP].contains("\\ x r"));
    for _ in 0..MENU_DIRCMP {
        press(&mut app, KeyCode::Down);
    }
    press(&mut app, KeyCode::Enter);
    assert!(app.dircmp.is_some(), "the F9 menu item opens it");
    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::Esc);
    let help =
        crate::help_table::to_lines(&crate::screen::help_sections(&app.settings.keymap)).join("\n");
    assert!(
        help.contains("Ctrl+Y") && help.contains("Compare folders"),
        "{help}"
    );
    assert!(help.contains("Copy as planned"), "{help}");
}

#[test]
fn arrows_set_the_direction_space_skips_and_equals_clears() {
    crate::i18n::set_lang(crate::i18n::Lang::En);
    let (_l, _r, mut app) = dc_app();
    open(&mut app);
    at(&mut app, "differs.txt");
    assert_eq!(plan_of(&app, "differs.txt"), Plan::Skip);
    press(&mut app, KeyCode::Right);
    assert_eq!(plan_of(&app, "differs.txt"), Plan::ToRight);
    press(&mut app, KeyCode::Left);
    assert_eq!(plan_of(&app, "differs.txt"), Plan::ToLeft);
    press(&mut app, KeyCode::Char(' '));
    assert_eq!(plan_of(&app, "differs.txt"), Plan::Skip);
    at(&mut app, "only left.txt");
    assert_eq!(plan_of(&app, "only left.txt"), Plan::ToRight);
    press(&mut app, KeyCode::Left);
    assert_eq!(plan_of(&app, "only left.txt"), Plan::ToRight, "no source");
    assert!(app.status.is_some(), "it says why");
    press(&mut app, KeyCode::Char(' '));
    assert_eq!(plan_of(&app, "only left.txt"), Plan::Skip);
    press(&mut app, KeyCode::Char(' '));
    assert_eq!(plan_of(&app, "only left.txt"), Plan::ToRight);
    press(&mut app, KeyCode::Char('='));
    assert_eq!(plan_of(&app, "only left.txt"), Plan::Skip);
    press(&mut app, KeyCode::Char(' '));
    press(&mut app, KeyCode::Delete);
    assert_eq!(plan_of(&app, "only left.txt"), Plan::Skip);
    // the same file: no direction
    at(&mut app, "same.txt");
    press(&mut app, KeyCode::Right);
    assert_eq!(plan_of(&app, "same.txt"), Plan::Skip);
}

#[test]
fn filter_keys_hide_and_show_groups() {
    let (_l, _r, mut app) = dc_app();
    open(&mut app);
    let shown = |a: &App| a.dircmp.as_ref().unwrap().visible().len();
    assert_eq!(shown(&app), 6);
    press(&mut app, KeyCode::Char('3'));
    assert_eq!(shown(&app), 5);
    press(&mut app, KeyCode::Char('1'));
    assert_eq!(shown(&app), 3, "only left: 2 rows");
    press(&mut app, KeyCode::Char('2'));
    press(&mut app, KeyCode::Char('4'));
    press(&mut app, KeyCode::Char('5'));
    assert_eq!(shown(&app), 0);
    press(&mut app, KeyCode::Char('3'));
    assert_eq!(shown(&app), 1);
}

#[test]
fn f5_asks_first_and_apply_copies_both_ways_and_deletes_nothing() {
    let (l, r, mut app) = dc_app();
    open(&mut app);
    press(&mut app, KeyCode::F(5));
    assert!(
        matches!(app.dialog, Some((_, PendingAction::DirApply { .. }))),
        "confirmation first"
    );
    press(&mut app, KeyCode::Esc);
    assert!(app.dialog.is_none() && app.dircmp.is_some());
    assert!(!r.path().join("only left.txt").exists(), "nothing yet");
    press(&mut app, KeyCode::Enter); // Enter applies too
    assert!(matches!(
        app.dialog,
        Some((_, PendingAction::DirApply { .. }))
    ));
    press(&mut app, KeyCode::Enter);
    assert!(app.dircmp.is_none(), "the page closes while it copies");
    assert!(app.job.is_some());
    // newer.txt exists on the right: the normal overwrite question
    wait_dialog(&mut app);
    match &app.dialog.as_ref().unwrap().0 {
        Dialog::Choice { message, .. } => {
            assert!(message[0].contains("newer.txt"), "{message:?}");
        }
        d => panic!("{d:?}"),
    }
    press(&mut app, KeyCode::Char('o'));
    wait_job(&mut app);
    let read = |p: PathBuf| fs::read_to_string(p).unwrap();
    assert_eq!(read(r.path().join("only left.txt")), "L1");
    assert_eq!(read(r.path().join("newdir/deep 한글.txt")), "deep");
    assert_eq!(read(r.path().join("newer.txt")), "NEW", "overwritten");
    assert_eq!(read(l.path().join("only-right.txt")), "R1", "right to left");
    // no deletes: every original is still there, differs.txt untouched
    for (root, name, text) in [
        (l.path(), "only left.txt", "L1"),
        (r.path(), "only-right.txt", "R1"),
        (l.path(), "same.txt", "S"),
        (r.path(), "same.txt", "S"),
        (l.path(), "differs.txt", "a"),
        (r.path(), "differs.txt", "bb"),
        (l.path(), "newer.txt", "NEW"),
    ] {
        assert_eq!(read(root.join(name)), text, "{name}");
    }
    // both panels show the new files
    wait_entry(&mut app, 1, "only left.txt");
    wait_entry(&mut app, 0, "only-right.txt");
    // copies keep the times: compared again, what was copied is the same
    open(&mut app);
    for name in [
        "only left.txt",
        "only-right.txt",
        "newer.txt",
        "newdir/deep 한글.txt",
    ] {
        assert_eq!(state_of(&app, name), St::Same, "{name}");
    }
    assert_eq!(state_of(&app, "differs.txt"), St::Differs, "left alone");
}

#[test]
fn the_footer_fits_80_columns_with_a_message_in_both_languages() {
    use crate::i18n::{Lang, with_lang};
    for lang in [Lang::Ko, Lang::En] {
        with_lang(lang, || {
            let (_l, _r, mut app) = dc_app();
            open(&mut app);
            at(&mut app, "only left.txt");
            press(&mut app, KeyCode::Left); // refused: a message shows
            assert!(app.status.is_some());
            let text = draw_text(&mut app, 80, 14);
            let last = text.lines().last().unwrap();
            assert!(
                last.contains("F5") && last.contains("Esc"),
                "{lang:?}: {last}"
            );
        });
    }
}

#[test]
fn a_skipped_row_is_not_copied_and_the_overwrite_can_be_refused() {
    let (_l, r, mut app) = dc_app();
    open(&mut app);
    at(&mut app, "newdir");
    press(&mut app, KeyCode::Char(' '));
    press(&mut app, KeyCode::F(5));
    press(&mut app, KeyCode::Enter);
    wait_dialog(&mut app);
    press(&mut app, KeyCode::Char('s')); // skip the overwrite
    wait_job(&mut app);
    assert!(!r.path().join("newdir").exists(), "skipped by the user");
    assert_eq!(
        fs::read_to_string(r.path().join("newer.txt")).unwrap(),
        "OLD",
        "the refusal holds"
    );
    assert!(r.path().join("only left.txt").exists());
}

#[test]
fn nothing_planned_says_so_instead_of_asking() {
    crate::i18n::set_lang(crate::i18n::Lang::En);
    let (_l, _r, mut app) = dc_app();
    open(&mut app);
    let n = app.dircmp.as_ref().unwrap().rows.len();
    for i in 0..n {
        app.dircmp.as_mut().unwrap().cursor = i;
        press(&mut app, KeyCode::Char('='));
    }
    press(&mut app, KeyCode::F(5));
    assert!(app.dialog.is_none());
    assert!(app.dircmp.is_some());
    assert!(app.status.as_deref().is_some_and(|s| s.contains("Nothing")));
}

#[test]
fn a_running_job_does_not_block_the_apply_it_waits_in_line() {
    let (_l, r, mut app) = dc_app();
    open(&mut app);
    let (_t, h) = {
        let t = tempfile::tempdir().unwrap();
        let h = JobHandle::spawn(JobSpec {
            kind: JobKind::Copy,
            sources: vec![],
            dest_dir: t.path().to_path_buf(),
        });
        (t, h)
    };
    app.job = Some(RunningJob {
        finder: finder_glue::FinderWait::new(Default::default()),
        handle: h,
        view: ProgressView::new(JobKind::Copy),
        kind: JobKind::Copy,
        id: 0,
        cancelling: false,
        src_panel: 0,
        src_cwd: PathBuf::new(),
        src_server: None,
    });
    press(&mut app, KeyCode::F(5));
    assert!(matches!(
        app.dialog,
        Some((_, PendingAction::DirApply { .. }))
    ));
    press(&mut app, KeyCode::Enter);
    assert!(app.dircmp.is_none(), "the page closes");
    assert_eq!(app.queue.waiting(), 1, "it waits for the running job");
    assert!(!r.path().join("only left.txt").exists(), "not started yet");
    // when the running job is over the plan runs
    app.job = None;
    app.tick();
    assert!(app.job.is_some());
    assert_eq!(app.queue.waiting(), 0);
    wait_question(&mut app); // newer.txt exists on the right
    press(&mut app, KeyCode::Char('o'));
    wait_job(&mut app);
    assert!(r.path().join("only left.txt").exists());
}

#[test]
fn esc_stops_a_running_compare_then_closes() {
    let (_l, _r, mut app) = dc_app();
    ctrl_y(&mut app);
    app.dircmp.as_mut().unwrap().state = crate::dircmp_view::State::Running;
    let flag = app.dircmp.as_ref().unwrap().cancel_flag();
    press(&mut app, KeyCode::Esc);
    let v = app.dircmp.as_ref().expect("stays for a second Esc");
    assert_eq!(v.state, crate::dircmp_view::State::Cancelled);
    assert!(flag.load(std::sync::atomic::Ordering::Relaxed));
    press(&mut app, KeyCode::Esc);
    assert!(app.dircmp.is_none());
    // q closes a finished one at once, F10 does not quit the app
    open(&mut app);
    press(&mut app, KeyCode::Char('q'));
    assert!(app.dircmp.is_none() && app.running);
    open(&mut app);
    press(&mut app, KeyCode::F(10));
    assert!(app.dircmp.is_none() && app.running);
}

#[test]
fn the_option_keys_compare_again() {
    let (l, r, mut app) = dc_app();
    put(l.path(), "same-size.txt", "aaaa", 5_000_000);
    put(r.path(), "same-size.txt", "aaab", 5_000_000);
    put(l.path(), ".dot", "x", 5_000_000);
    open(&mut app);
    assert_eq!(state_of(&app, "same-size.txt"), St::Same);
    assert!(!app.dircmp.as_ref().unwrap().opts.hidden);
    press(&mut app, KeyCode::Char('c'));
    assert!(app.dircmp.as_ref().unwrap().running(), "compares again");
    settle(&mut app);
    assert_eq!(state_of(&app, "same-size.txt"), St::Differs);
    press(&mut app, KeyCode::Char('.'));
    settle(&mut app);
    assert_eq!(state_of(&app, ".dot"), St::OnlyLeft);
    press(&mut app, KeyCode::Char('s'));
    settle(&mut app);
    let v = app.dircmp.as_ref().unwrap();
    assert!(!v.opts.subdirs);
    assert!(
        v.rows.iter().all(|r| r.rel() != Path::new("newdir")),
        "folders are left out"
    );
}

#[test]
fn it_follows_the_panels_hidden_setting_at_the_start() {
    let (_l, _r, mut app) = dc_app();
    app.panels[app.active].show_hidden = true;
    open(&mut app);
    assert!(app.dircmp.as_ref().unwrap().opts.hidden);
}

#[test]
fn it_draws_full_screen_with_the_hint_and_other_keys_stay_inside() {
    crate::i18n::set_lang(crate::i18n::Lang::En);
    let (_l, _r, mut app) = dc_app();
    open(&mut app);
    let text = draw_text(&mut app, 120, 16);
    assert!(text.contains("Compare folders"), "{text}");
    assert!(
        text.contains("only left.txt") && text.contains("only-right.txt"),
        "{text}"
    );
    assert!(text.contains("never deletes"), "{text}");
    assert!(text.contains("F5"), "the hint names the apply key: {text}");
    press(&mut app, KeyCode::Char('z'));
    press(&mut app, KeyCode::Tab);
    assert!(app.dircmp.is_some());
    assert_eq!(app.active, 0, "the panels behind get no keys");
}

#[test]
fn page_keys_and_home_end_move_the_cursor() {
    let (l, _r, mut app) = dc_app();
    for i in 0..40 {
        put(l.path(), &format!("f{i:02}.txt"), "x", 5_000_000);
    }
    open(&mut app);
    let _ = draw_text(&mut app, 100, 14);
    press(&mut app, KeyCode::PageDown);
    assert!(app.dircmp.as_ref().unwrap().cursor > 1);
    press(&mut app, KeyCode::End);
    let last = app.dircmp.as_ref().unwrap().visible().len() - 1;
    assert_eq!(app.dircmp.as_ref().unwrap().cursor, last);
    press(&mut app, KeyCode::Home);
    assert_eq!(app.dircmp.as_ref().unwrap().cursor, 0);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Up);
    assert_eq!(app.dircmp.as_ref().unwrap().cursor, 0);
}

fn confirm_text(app: &App) -> String {
    match &app.dialog.as_ref().expect("a dialog").0 {
        Dialog::Confirm { message, .. } => message.join("\n"),
        d => panic!("{d:?}"),
    }
}

#[test]
fn a_hidden_group_is_not_copied_and_the_dialog_says_so() {
    crate::i18n::set_lang(crate::i18n::Lang::En);
    let (_l, r, mut app) = dc_app();
    open(&mut app);
    press(&mut app, KeyCode::Char('1')); // hide "left only"
    press(&mut app, KeyCode::F(5));
    let text = confirm_text(&app);
    assert!(text.contains("hidden") && text.contains("2"), "{text}");
    assert!(text.contains("grow"), "the size may be more: {text}");
    press(&mut app, KeyCode::Enter);
    wait_dialog(&mut app);
    press(&mut app, KeyCode::Char('o'));
    wait_job(&mut app);
    assert!(
        !r.path().join("only left.txt").exists(),
        "hidden: not copied"
    );
    assert!(!r.path().join("newdir").exists());
    assert_eq!(
        fs::read_to_string(r.path().join("newer.txt")).unwrap(),
        "NEW",
        "what shows is copied"
    );
}

#[test]
fn a_file_changed_after_the_compare_is_skipped_and_the_result_says_so() {
    crate::i18n::set_lang(crate::i18n::Lang::En);
    let (l, r, mut app) = dc_app();
    open(&mut app);
    put(l.path(), "newer.txt", "NEWER STILL", 5_000_300);
    fs::remove_file(l.path().join("only left.txt")).unwrap();
    press(&mut app, KeyCode::F(5));
    press(&mut app, KeyCode::Enter);
    wait_job(&mut app);
    assert!(
        app.dialog.is_none(),
        "no overwrite question for a skipped row"
    );
    let st = app.status.clone().unwrap();
    assert!(
        st.contains("2") && st.contains("changed since the compare"),
        "{st}"
    );
    assert_eq!(
        fs::read_to_string(r.path().join("newer.txt")).unwrap(),
        "OLD"
    );
    assert_eq!(
        fs::read_to_string(r.path().join("newdir/deep 한글.txt")).unwrap(),
        "deep",
        "the other rows went on"
    );
}

#[test]
fn apply_leaves_the_users_selection_alone() {
    let (_l, _r, mut app) = dc_app();
    app.panels[0].selected.insert("only left.txt".into());
    open(&mut app);
    press(&mut app, KeyCode::F(5));
    press(&mut app, KeyCode::Enter);
    wait_dialog(&mut app);
    press(&mut app, KeyCode::Char('o'));
    wait_job(&mut app);
    assert!(app.panels[0].selected.contains(OsStr::new("only left.txt")));
}

#[test]
fn the_same_folder_on_both_panels_is_a_message_not_a_compare() {
    crate::i18n::set_lang(crate::i18n::Lang::En);
    let t = tempfile::tempdir().unwrap();
    let mut app = App::new(t.path().to_path_buf(), t.path().to_path_buf());
    ctrl_y(&mut app);
    settle(&mut app);
    let v = app.dircmp.as_ref().unwrap();
    assert!(
        matches!(v.state, crate::dircmp_view::State::Failed(_)),
        "{:?}",
        v.state
    );
    assert!(v.rows.is_empty());
    press(&mut app, KeyCode::F(5));
    assert!(app.dialog.is_none());
}

#[test]
fn a_failed_job_never_shows_an_empty_error() {
    let r = OpReport::failed("");
    for lang in [crate::i18n::Lang::Ko, crate::i18n::Lang::En] {
        let s = crate::i18n::with_lang(lang, || job_summary(JobKind::Copy, &r));
        assert!(!s.contains(":  ") && !s.contains(": ("), "{s}");
    }
    let mut ok = OpReport::failed("");
    ok.outcome = OpOutcome::Done;
    ok.changed = 3;
    let s = crate::i18n::with_lang(crate::i18n::Lang::En, || job_summary(JobKind::Copy, &ok));
    assert!(s.contains("3 changed since the compare"), "{s}");
}

#[test]
fn closing_stops_the_worker() {
    let (_l, _r, mut app) = dc_app();
    ctrl_y(&mut app);
    let flag = app.dircmp.as_ref().unwrap().cancel_flag();
    app.dircmp = None;
    assert!(flag.load(std::sync::atomic::Ordering::Relaxed));
    app.tick();
}
