use super::*;
use crate::i18n::{Lang, with_lang};

const CTRL: KeyModifiers = KeyModifiers::CONTROL;
const ALT: KeyModifiers = KeyModifiers::ALT;

fn type_text(app: &mut App, text: &str) {
    for c in text.chars() {
        press(app, KeyCode::Char(c));
    }
}

fn open(app: &mut App) {
    press_mods(app, KeyCode::Char('e'), CTRL);
    assert!(app.palette.is_some(), "Ctrl+E opens the palette");
}

/// Open, type `query`, Enter.
fn run(app: &mut App, query: &str) {
    open(app);
    type_text(app, query);
    press(app, KeyCode::Enter);
}

fn listed(app: &App) -> Vec<Action> {
    let p = app.palette.as_ref().expect("the palette is open");
    p.rows_shown().iter().map(|e| e.action).collect()
}

#[test]
fn ctrl_e_and_alt_x_open_it_and_esc_changes_nothing() {
    let (_t, mut app, fake) = fixture_trash();
    press(&mut app, KeyCode::Down);
    let (cwd, shown, hidden) = (
        app.panels[0].cwd.clone(),
        name_at(&app, 0),
        app.panels[0].show_hidden,
    );
    open(&mut app);
    type_text(&mut app, "delete");
    press(&mut app, KeyCode::Esc);
    assert!(app.palette.is_none());
    assert!(app.dialog.is_none() && app.menu.is_none());
    assert_eq!((app.panels[0].cwd.clone(), name_at(&app, 0)), (cwd, shown));
    assert_eq!(app.panels[0].show_hidden, hidden);
    assert!(fake.trashed.lock().unwrap().is_empty());
    assert_eq!(app.status, None);
    press_mods(&mut app, KeyCode::Char('x'), ALT);
    assert!(app.palette.is_some(), "Alt+X too");
    // Esc leaves nothing to remember
    press(&mut app, KeyCode::Esc);
    assert!(app.palette_recent.is_empty());
}

#[test]
fn the_open_key_is_set_in_keys_bind() {
    let (_t, _c, mut app) = app_with_dir("[keys.bind]\ncommand_palette = [\"Ctrl+B\"]\n");
    press_mods(&mut app, KeyCode::Char('e'), CTRL);
    assert!(app.palette.is_none(), "Ctrl+E is replaced");
    press_mods(&mut app, KeyCode::Char('b'), CTRL);
    assert!(app.palette.is_some());
}

#[test]
fn enter_closes_it_and_runs_the_action_without_the_enter_reaching_the_panel() {
    let (_t, mut app) = fixture();
    press(&mut app, KeyCode::Down); // on adir: a plain Enter would go into it
    let cwd = app.panels[0].cwd.clone();
    assert!(!app.panels[0].show_hidden);
    run(&mut app, "toggle_hidden");
    assert!(app.palette.is_none());
    settle(&mut app);
    assert!(app.panels[0].show_hidden, "ran");
    assert_eq!(app.panels[0].cwd, cwd, "the Enter was the palette's");
}

#[test]
fn keys_typed_in_it_never_reach_the_panel() {
    let (_t, mut app) = fixture();
    open(&mut app);
    for code in [
        KeyCode::Char('q'),
        KeyCode::F(8),
        KeyCode::F(10),
        KeyCode::Tab,
    ] {
        press(&mut app, code);
    }
    assert!(app.running && app.dialog.is_none());
    assert_eq!(app.active, 0);
    assert_eq!(app.palette.as_ref().unwrap().query, "q");
}

#[test]
fn a_korean_or_english_word_runs_the_same_action_in_either_language() {
    for lang in [Lang::Ko, Lang::En] {
        with_lang(lang, || {
            for q in ["mkdir", "새 폴더"] {
                let (_t, mut app) = fixture();
                run(&mut app, q);
                assert!(
                    matches!(&app.dialog, Some((_, PendingAction::Mkdir { .. }))),
                    "{lang:?} {q}: {:?}",
                    app.dialog
                );
            }
        });
    }
}

#[test]
fn delete_asks_as_f8_does_and_repeated_enters_cannot_answer() {
    let (_t, mut app, fake) = fixture_trash();
    app.palette_settle = Duration::from_secs(3600);
    press(&mut app, KeyCode::Down); // adir
    run(&mut app, "delete");
    assert!(
        matches!(&app.dialog, Some((_, PendingAction::Trash { .. }))),
        "{:?}",
        app.dialog
    );
    for kind in [
        KeyEventKind::Press,
        KeyEventKind::Repeat,
        KeyEventKind::Press,
    ] {
        app.handle_key(KeyEvent::new_with_kind(
            KeyCode::Enter,
            KeyModifiers::NONE,
            kind,
        ));
    }
    assert!(app.dialog.is_some(), "still asking");
    wait_idle(&mut app);
    assert!(fake.trashed.lock().unwrap().is_empty(), "nothing deleted");
    press(&mut app, KeyCode::Esc);
    assert!(app.dialog.is_none());
    assert!(fake.trashed.lock().unwrap().is_empty());
}

#[test]
fn keys_read_in_a_burst_after_the_run_count_as_pasted() {
    // events carry no time: a `y` read together with the Enter that
    // ran the command is a paste (or typing that queued up behind a
    // slow draw: the safe side, it is pressed again)
    let (_t, mut app, fake) = fixture_trash();
    app.palette_paste_gap = Duration::ZERO;
    app.palette_settle = Duration::from_secs(3600);
    press(&mut app, KeyCode::Down);
    run(&mut app, "delete");
    assert!(matches!(
        app.dialog,
        Some((Dialog::Confirm { .. }, PendingAction::Trash { .. }))
    ));
    app.burst = true;
    press(&mut app, KeyCode::Char('y'));
    app.burst = false;
    assert!(app.dialog.is_some(), "dropped: read in a burst");
    assert!(fake.trashed.lock().unwrap().is_empty());
    // the same key on its own is an answer
    press(&mut app, KeyCode::Char('y'));
    assert!(app.dialog.is_none());
    wait_idle(&mut app);
    assert_eq!(fake.trashed.lock().unwrap().len(), 1);
    // once the settle time is over the question itself passes it over
    let (_t, mut app, fake) = fixture_trash();
    app.palette_paste_gap = Duration::ZERO;
    app.palette_settle = Duration::ZERO;
    press(&mut app, KeyCode::Down);
    run(&mut app, "delete");
    app.burst = true;
    press(&mut app, KeyCode::Char('y'));
    app.burst = false;
    assert!(app.dialog.is_some());
    press(&mut app, KeyCode::Char('y'));
    assert!(app.dialog.is_none());
    wait_idle(&mut app);
    assert_eq!(fake.trashed.lock().unwrap().len(), 1);
}

#[test]
fn every_dropped_enter_pushes_the_end_of_the_window_out() {
    let (_t, mut app, _f) = fixture_trash();
    app.palette_paste_gap = Duration::ZERO;
    app.palette_settle = Duration::from_secs(3600);
    press(&mut app, KeyCode::Down);
    run(&mut app, "delete");
    let first = app.palette_guard_until.expect("armed");
    app.palette_settle = Duration::from_secs(7200);
    press(&mut app, KeyCode::Enter);
    let second = app.palette_guard_until.expect("still armed");
    assert!(second > first, "a held Enter keeps it shut");
}

#[test]
fn letters_typed_at_once_reach_the_dialog_and_then_enter_confirms() {
    let (tmp, mut app, _f) = fixture_trash();
    app.palette_settle = Duration::from_secs(3600);
    run(&mut app, "mkdir");
    type_text(&mut app, "새 dir");
    match &app.dialog {
        Some((Dialog::Input { value, .. }, _)) => assert_eq!(value, "새 dir"),
        other => panic!("{other:?}"),
    }
    assert!(
        app.palette_guard_until.is_none(),
        "a letter ends the window"
    );
    press(&mut app, KeyCode::Enter);
    wait_idle(&mut app);
    assert!(tmp.path().join("새 dir").is_dir());
}

#[test]
fn after_the_quiet_the_enter_answers_as_usual() {
    let (_t, mut app, fake) = fixture_trash();
    app.palette_paste_gap = Duration::ZERO;
    app.palette_settle = Duration::from_secs(3600);
    press(&mut app, KeyCode::Down);
    run(&mut app, "delete");
    press(&mut app, KeyCode::Enter);
    assert!(app.dialog.is_some());
    // the quiet is over now (no sleeping)
    app.palette_guard_until = Some(std::time::Instant::now());
    press(&mut app, KeyCode::Enter);
    assert!(app.dialog.is_none(), "answered");
    wait_idle(&mut app);
    assert_eq!(fake.trashed.lock().unwrap().len(), 1);
    assert!(app.palette_guard_until.is_none());
}

#[test]
fn with_no_window_the_dialog_answers_at_once() {
    let (_t, mut app, fake) = fixture_trash();
    app.palette_paste_gap = Duration::ZERO;
    app.palette_settle = Duration::ZERO;
    press(&mut app, KeyCode::Down);
    run(&mut app, "delete");
    press(&mut app, KeyCode::Enter);
    assert!(app.dialog.is_none());
    wait_idle(&mut app);
    assert_eq!(fake.trashed.lock().unwrap().len(), 1);
}

#[test]
fn a_dialog_that_opens_ticks_after_the_command_is_guarded_too() {
    let (_t, mut app) = fixture();
    app.palette_settle = Duration::from_secs(3600);
    run(&mut app, "toggle_hidden"); // nothing opened yet
    assert!(app.dialog.is_none());
    // what a worker's result opens later (a stand-in question)
    app.dialog = Some((
        Dialog::confirm("t", vec!["m".into()]),
        PendingAction::Trash { paths: Vec::new() },
    ));
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Enter);
    assert!(app.dialog.is_some(), "the held Enters did not answer");
}

#[test]
fn another_key_after_a_command_that_opened_nothing_is_not_eaten() {
    let (_t, mut app) = fixture();
    app.palette_settle = Duration::from_secs(3600);
    run(&mut app, "toggle_hidden");
    settle(&mut app);
    let before = app.panels[0].cursor;
    press(&mut app, KeyCode::Down);
    assert_eq!(app.panels[0].cursor, before + 1, "not eaten");
    assert!(app.palette_guard_until.is_none());
}

#[test]
fn a_running_job_lists_cancel_job_and_it_cancels() {
    let (_t, mut app) = fixture();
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
    open(&mut app);
    assert!(listed(&app).contains(&Action::CancelJob));
    type_text(&mut app, "cancel_job");
    assert_eq!(listed(&app)[0], Action::CancelJob);
    press(&mut app, KeyCode::Enter);
    assert!(app.job.as_ref().unwrap().cancelling);
}

#[test]
fn a_dialog_that_comes_up_over_the_open_palette_gets_the_keys() {
    let (_t, mut app) = fixture();
    open(&mut app);
    type_text(&mut app, "hidden");
    let dialog = || {
        Some((
            Dialog::confirm("t", vec!["m".into()]),
            PendingAction::Trash { paths: Vec::new() },
        ))
    };
    app.dialog = dialog();
    press(&mut app, KeyCode::Char('n'));
    assert!(app.dialog.is_none(), "answered");
    assert_eq!(app.palette.as_ref().unwrap().query, "hidden", "not typed");
    app.dialog = dialog();
    press(&mut app, KeyCode::Enter);
    assert!(app.dialog.is_none(), "answered, not run");
    assert!(!app.panels[0].show_hidden);
    assert!(app.palette.is_some());
    assert!(app.palette_recent.is_empty());
}

#[test]
fn a_window_that_came_up_under_it_stops_the_run() {
    let (_t, mut app) = fixture();
    open(&mut app);
    type_text(&mut app, "hidden");
    app.screen = Some(TextScreen::new("t", vec!["x".into()], String::new()));
    press(&mut app, KeyCode::Enter);
    assert!(app.palette.is_none());
    assert!(app.screen.is_some());
    assert!(app.status.is_some(), "it says why nothing ran");
    settle(&mut app);
    assert!(!app.panels[0].show_hidden, "the key could not have run it");
    assert!(app.palette_recent.is_empty());
}

#[test]
fn windows_the_merge_added_count_as_taking_keys() {
    let (_t, mut app) = fixture();
    press(&mut app, KeyCode::Down);
    assert!(!app.takes_keys());
    app.panel_action(Action::Properties);
    assert!(app.props.open.is_some() && app.takes_keys(), "properties");
    app.props.open = None;
    app.panel_action(Action::JobList);
    assert!(app.job_list.is_some() && app.takes_keys(), "job list");
    app.job_list = None;
    press_mods(&mut app, KeyCode::Char('p'), CTRL);
    assert!(app.jump.is_some() && app.takes_keys(), "jump popup");
}

#[test]
fn properties_and_the_job_list_run_from_it() {
    let (_t, mut app) = fixture();
    press(&mut app, KeyCode::Down);
    run(&mut app, "properties");
    assert!(app.props.open.is_some());
    app.props.open = None;
    app.palette_guard_until = None;
    run(&mut app, "job list");
    assert!(app.job_list.is_some());
}

#[test]
fn a_job_question_does_not_open_over_the_palette_and_waits_for_alt_j() {
    with_lang(Lang::En, || {
        let (tmp, mut app) = fixture_job();
        fs::write(tmp.path().join("dst/a.txt"), "OLD").unwrap();
        app.panels[1].reload();
        select_down(&mut app);
        press(&mut app, KeyCode::F(5));
        press(&mut app, KeyCode::Enter);
        open(&mut app);
        let typed = "oOsSaAkKcC o";
        type_text(&mut app, typed);
        let start = Instant::now();
        while app.pending_conflict.is_none() {
            assert!(start.elapsed() < Duration::from_secs(30), "no question");
            app.ask_fresh = app.job.as_ref().map(|j| j.id);
            app.tick();
            std::thread::sleep(Duration::from_millis(2));
        }
        app.ask_fresh = app.job.as_ref().map(|j| j.id);
        app.tick();
        assert!(app.dialog.is_none(), "the question opened over the palette");
        assert_eq!(app.palette.as_ref().expect("still open").query, typed);
        assert_eq!(
            fs::read_to_string(tmp.path().join("dst/a.txt")).unwrap(),
            "OLD"
        );
        let text = draw_text(&mut app, 80, 24);
        assert!(text.contains("asks whether"), "{text}");
        assert!(text.contains("Esc, then \\ w"), "{text}");
        let bottom = text.lines().find(|l| l.contains("asks whether"));
        let bottom = bottom.unwrap();
        assert!(
            bottom.contains("Enter") && bottom.contains("Esc close"),
            "{bottom}"
        );
        with_lang(Lang::Ko, || {
            let text = draw_text(&mut app, 80, 24);
            let bottom = text.lines().find(|l| l.contains("묻고 있음")).unwrap();
            assert!(bottom.contains("Esc 후 \\ w"), "{bottom}");
        });
        press(&mut app, KeyCode::Esc);
        assert!(app.palette.is_none());
        press_mods(&mut app, KeyCode::Char('j'), ALT);
        press(&mut app, KeyCode::Enter);
        assert!(app.dialog.is_some(), "reachable with the job list");
        press(&mut app, KeyCode::Char('s'));
        wait_job(&mut app);
        assert_eq!(
            fs::read_to_string(tmp.path().join("dst/a.txt")).unwrap(),
            "OLD"
        );
    });
}

#[test]
fn ctrl_e_pressed_as_the_question_opens_gets_the_typing_not_the_question() {
    use super::queue::{advance, dst_a, finish_by_skipping, question_at_t0};
    for after in [0u64, 150, 300, 500] {
        let (tmp, mut app) = question_at_t0();
        advance(after);
        press_mods(&mut app, KeyCode::Char('e'), CTRL);
        for c in ['f', 'o', 'o'] {
            advance(120);
            press(&mut app, KeyCode::Char(c));
            app.tick();
        }
        let p = app.palette.as_ref().expect("the palette opened");
        assert_eq!(p.query, "foo", "after {after} ms");
        assert!(app.dialog.is_none() && app.pending_conflict.is_some());
        assert_eq!(dst_a(&tmp), "OLD", "after {after} ms");
        press(&mut app, KeyCode::Esc);
        finish_by_skipping(&mut app);
        assert_eq!(dst_a(&tmp), "OLD");
    }
}

#[test]
fn a_held_enter_that_chose_it_in_the_f9_menu_does_not_run_the_first_row() {
    let (_t, mut app) = fixture();
    app.palette_settle = Duration::from_secs(3600);
    press(&mut app, KeyCode::F(9));
    for _ in 0..MENU_PALETTE {
        press(&mut app, KeyCode::Down);
    }
    press(&mut app, KeyCode::Enter);
    assert!(app.palette.is_some());
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Enter);
    assert!(app.palette.is_some(), "the repeats ran nothing");
    assert!(app.dialog.is_none() && app.palette_recent.is_empty());
    // typing starts at once, and then Enter works
    type_text(&mut app, "hidden");
    assert_eq!(app.palette.as_ref().unwrap().query, "hidden");
    press(&mut app, KeyCode::Enter);
    assert!(app.palette.is_none());
}

#[test]
fn opened_with_its_own_key_the_first_enter_is_not_held_back() {
    let (_t, mut app) = fixture();
    app.palette_settle = Duration::from_secs(3600);
    open(&mut app);
    assert!(app.palette_guard_until.is_none());
    press(&mut app, KeyCode::Enter);
    assert!(app.palette.is_none(), "ran the first row");
}

#[test]
fn it_runs_nothing_when_the_panels_changed_under_it() {
    let (t, mut app) = fixture();
    open(&mut app);
    type_text(&mut app, "hidden");
    app.panels[0].cwd = t.path().join("adir"); // a load landed
    press(&mut app, KeyCode::Enter);
    assert!(app.palette.is_none());
    assert!(!app.panels[0].show_hidden, "nothing ran");
    assert_eq!(app.status.as_deref(), Some(panels_changed_msg()));
    assert!(app.palette_recent.is_empty());
}

#[test]
fn the_settle_default_is_700_ms_and_the_paste_gap_30_ms() {
    let (_t, app) = fixture();
    assert_eq!(app.palette_settle, Duration::from_millis(700));
    assert_eq!(app.palette_paste_gap, Duration::from_millis(30));
}

#[test]
fn a_y_pasted_right_after_the_run_does_not_answer_a_confirmation() {
    let (_t, mut app, fake) = fixture_trash();
    app.palette_paste_gap = Duration::from_secs(3600);
    press(&mut app, KeyCode::Down);
    run(&mut app, "delete");
    assert!(matches!(&app.dialog, Some((Dialog::Confirm { .. }, _))));
    // whatever the paste holds between the two
    press(&mut app, KeyCode::Char(' '));
    press_mods(&mut app, KeyCode::Char('j'), KeyModifiers::CONTROL);
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Char('y'));
    assert!(app.dialog.is_some(), "pasted, not typed");
    wait_idle(&mut app);
    assert!(fake.trashed.lock().unwrap().is_empty());
    // after the gap a typed y answers
    app.palette_paste_gap = Duration::ZERO;
    press(&mut app, KeyCode::Char('y'));
    assert!(app.dialog.is_none());
    wait_idle(&mut app);
    assert_eq!(fake.trashed.lock().unwrap().len(), 1);
}

#[test]
fn a_pasted_letter_still_goes_into_a_text_dialog() {
    let (_t, mut app) = fixture();
    app.palette_paste_gap = Duration::from_secs(3600);
    run(&mut app, "mkdir");
    type_text(&mut app, "ab");
    match &app.dialog {
        Some((Dialog::Input { value, .. }, _)) => assert_eq!(value, "ab"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn opening_it_clears_the_status() {
    let (_t, mut app) = fixture();
    app.status = Some("old message".into());
    open(&mut app);
    assert_eq!(app.status, None);
}

#[test]
fn the_actions_guards_apply_as_for_the_key() {
    let (t, mut app) = fixture();
    let src = t.path().join("zsrc");
    fs::create_dir(&src).unwrap();
    super::archive_app::make_zip(&src.join("a.zip"));
    app.panels[0].cwd = src;
    app.panels[0].reload();
    settle(&mut app);
    cursor_to(&mut app, "a.zip");
    press(&mut app, KeyCode::Enter);
    settle(&mut app);
    assert!(app.panels[0].location.is_archive());
    press(&mut app, KeyCode::F(8));
    let by_key = app.status.clone();
    assert_eq!(by_key.as_deref(), Some("압축 파일 안에서는 읽기만 가능"));
    app.status = None;
    run(&mut app, "delete");
    assert_eq!(app.status, by_key, "the very message of the key");
    assert!(app.dialog.is_none());
    app.status = None;
    run(&mut app, "undo");
    assert_eq!(app.status, by_key);
}

#[test]
fn what_it_ran_comes_first_next_time() {
    let (_t, mut app) = fixture();
    assert_eq!(app.palette_recent, []);
    run(&mut app, "toggle_hidden");
    settle(&mut app);
    assert_eq!(app.palette_recent, [Action::ToggleHidden]);
    open(&mut app);
    assert_eq!(listed(&app)[0], Action::ToggleHidden);
    press(&mut app, KeyCode::Esc);
    run(&mut app, "sort");
    assert_eq!(app.palette_recent, [Action::Sort, Action::ToggleHidden]);
}

#[test]
fn the_trash_view_refuses_with_a_message() {
    let (_t, mut app) = fixture();
    app.trash_views[0] = Some(TrashView::new(app.panels[0].cwd.clone()));
    press_mods(&mut app, KeyCode::Char('e'), CTRL);
    assert!(app.palette.is_none());
    assert!(
        app.status.as_deref().unwrap().contains("휴지통"),
        "{:?}",
        app.status
    );
    with_lang(Lang::En, || {
        app.status = None;
        press_mods(&mut app, KeyCode::Char('x'), ALT);
        assert!(app.palette.is_none());
        assert!(app.status.as_deref().unwrap().contains("trash"));
    });
}

#[test]
fn the_f9_menu_lists_it_with_its_key_and_opens_it() {
    let (_t, mut app) = fixture();
    press(&mut app, KeyCode::F(9));
    let items = menu_items(&app);
    assert_eq!(items.len(), MENU_SETTINGS + 1);
    assert!(items[MENU_PALETTE].contains("\\ p"), "{items:?}");
    for _ in 0..MENU_PALETTE {
        press(&mut app, KeyCode::Down);
    }
    press(&mut app, KeyCode::Enter);
    assert!(app.menu.is_none());
    assert!(app.palette.is_some());
}

#[test]
fn the_help_page_names_the_key() {
    let (_t, mut app) = fixture();
    app.open_help();
    let text = page_text(&app);
    let row = text
        .lines()
        .find(|l| l.contains("명령 팔레트"))
        .unwrap_or_else(|| panic!("{text}"));
    assert!(row.contains("Ctrl+E") && row.contains("Alt+X"), "{row}");
}

#[test]
fn it_draws_over_the_panels_at_80_columns_and_in_a_low_window() {
    for lang in [Lang::Ko, Lang::En] {
        with_lang(lang, || {
            let (_t, mut app) = fixture();
            open(&mut app);
            type_text(&mut app, "hidden");
            let title = crate::i18n::t("명령 팔레트", "Command palette");
            for (w, h) in [(80, 24), (60, 12)] {
                let text = draw_text(&mut app, w, h);
                assert!(text.contains(title), "{lang:?} {w}x{h}\n{text}");
                assert!(text.contains("> hidden"), "{text}");
                let want = crate::i18n::t("숨김 파일 토글", "Toggle hidden files");
                assert!(text.contains(want), "{lang:?} {w}x{h}\n{text}");
            }
            press(&mut app, KeyCode::Esc);
            let text = draw_text(&mut app, 80, 24);
            assert!(!text.contains(title));
        });
    }
}

#[test]
fn it_lists_no_cancel_job_without_a_job_and_never_itself_or_a_cursor_move() {
    let (_t, mut app) = fixture();
    open(&mut app);
    assert!(!listed(&app).contains(&Action::CancelJob));
    assert!(!listed(&app).contains(&Action::CommandPalette));
    assert!(!listed(&app).contains(&Action::CursorUp));
}
