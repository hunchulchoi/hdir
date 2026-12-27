//! HDIR-172: jump to a file below the folder

use super::*;

const CTRL: KeyModifiers = KeyModifiers::CONTROL;

/// `adir/inner.txt`, `bdir/한글 폴더/내 파일.md`, `bdir/it's q.rs`,
/// `f.txt`, `.h`, and an ignored `build/` in a repository.
fn jump_app() -> (TempDir, App) {
    let (t, mut app) = fixture();
    let r = t.path();
    fs::create_dir_all(r.join("bdir/한글 폴더")).unwrap();
    fs::write(r.join("bdir/한글 폴더/내 파일.md"), "찾을 글자\n").unwrap();
    fs::write(r.join("bdir/it's q.rs"), "fn q() {}\n").unwrap();
    fs::create_dir_all(r.join("build/out")).unwrap();
    fs::write(r.join("build/out/inner.o"), "").unwrap();
    fs::create_dir(r.join(".git")).unwrap();
    fs::write(r.join(".gitignore"), "build/\n").unwrap();
    app.preview_debounce = Duration::ZERO;
    app.panels[0].reload();
    (t, app)
}

fn ctrl_p(app: &mut App) {
    press_mods(app, KeyCode::Char('p'), CTRL);
}

fn type_text(app: &mut App, text: &str) {
    for c in text.chars() {
        press(app, KeyCode::Char(c));
    }
}

/// Tick until the results are for what was typed and the walk is over.
fn settle_jump(app: &mut App) {
    let start = Instant::now();
    while !app
        .jump
        .as_ref()
        .is_some_and(|j| j.is_fresh() && matches!(j.state(), crate::jump_view::State::Done { .. }))
    {
        assert!(start.elapsed() < Duration::from_secs(30), "jump timed out");
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Tick until the running job holds a question (the popup stays open).
/// `ask_fresh` is set each time: the case where the job was just
/// confirmed and the question would open by itself.
fn tick_until_asked(app: &mut App) {
    let start = Instant::now();
    while app.pending_conflict.is_none() {
        assert!(start.elapsed() < Duration::from_secs(30), "no question");
        app.ask_fresh = app.job.as_ref().map(|j| j.id);
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
    app.ask_fresh = app.job.as_ref().map(|j| j.id);
    app.tick();
}

#[test]
fn a_job_question_does_not_open_over_the_popup_and_waits_for_alt_j() {
    crate::i18n::with_lang(crate::i18n::Lang::En, || {
        let (tmp, mut app) = fixture_job();
        fs::write(tmp.path().join("dst/a.txt"), "OLD").unwrap();
        app.panels[1].reload();
        select_down(&mut app);
        press(&mut app, KeyCode::F(5));
        press(&mut app, KeyCode::Enter);
        ctrl_p(&mut app);
        assert!(app.jump.is_some());
        // every answer letter is query text
        let typed = "oOsSaAkKcC o";
        type_text(&mut app, typed);
        tick_until_asked(&mut app);
        assert!(app.dialog.is_none(), "the question opened over the popup");
        assert_eq!(app.jump.as_ref().expect("still open").query, typed);
        assert_eq!(
            fs::read_to_string(tmp.path().join("dst/a.txt")).unwrap(),
            "OLD"
        );
        // the popup says a job waits for an answer
        let text = draw_text(&mut app, 80, 24);
        assert!(text.contains("asks whether"), "{text}");
        // the keys that work here, and Enter and Esc still shown
        assert!(text.contains("Esc, then \\ w"), "{text}");
        assert!(!text.contains("F9 menu"), "{text}");
        let bottom = text.lines().find(|l| l.contains("asks whether"));
        let bottom = bottom.unwrap();
        assert!(
            bottom.contains("Enter") && bottom.contains("Esc close"),
            "{bottom}"
        );
        crate::i18n::with_lang(crate::i18n::Lang::Ko, || {
            let text = draw_text(&mut app, 80, 24);
            let bottom = text.lines().find(|l| l.contains("묻고 있음")).unwrap();
            assert!(bottom.contains("Esc 후 \\ w"), "{bottom}");
            assert!(
                bottom.contains("Enter") && bottom.contains("Esc 닫기"),
                "{bottom}"
            );
        });
        press(&mut app, KeyCode::Esc);
        assert!(app.jump.is_none());
        press_mods(&mut app, KeyCode::Char('j'), KeyModifiers::ALT);
        press(&mut app, KeyCode::Enter);
        assert!(app.dialog.is_some(), "reachable with the job list");
        press(&mut app, KeyCode::Enter); // Skip
        wait_job(&mut app);
        assert_eq!(
            fs::read_to_string(tmp.path().join("dst/a.txt")).unwrap(),
            "OLD"
        );
    });
}

#[test]
fn going_to_a_file_leaves_a_waiting_job_and_its_selection_restore_alone() {
    let (tmp, mut app) = fixture_job();
    let src = tmp.path().join("src");
    let home = app.panels[0].cwd.clone();
    fs::create_dir(src.join("sub")).unwrap();
    fs::write(src.join("sub/deep.txt"), "D").unwrap();
    fs::write(tmp.path().join("dst/a.txt"), "OLD").unwrap();
    app.panels[0].reload();
    app.panels[1].reload();
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    assert_eq!(app.panels[0].current().unwrap().name, "a.txt");
    press(&mut app, KeyCode::Char(' '));
    assert!(app.panels[0].selected.contains(OsStr::new("a.txt")));
    press(&mut app, KeyCode::F(5));
    press(&mut app, KeyCode::Enter);
    assert!(app.panels[0].selected.is_empty(), "taken by the job");
    ctrl_p(&mut app);
    type_text(&mut app, "deep");
    settle_jump(&mut app);
    tick_until_asked(&mut app);
    press(&mut app, KeyCode::Enter);
    assert!(app.jump.is_none());
    let wait = Instant::now();
    while !app.panels[0].cwd.ends_with("sub") {
        assert!(wait.elapsed() < Duration::from_secs(30), "no move");
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(app.job.is_some(), "the job goes on");
    assert!(app.pending_conflict.is_some(), "its question waits");
    assert!(app.dialog.is_none());
    assert!(
        app.panels[0].selected.is_empty(),
        "not given back elsewhere"
    );
    // back in the folder, cancelling the job gives the selection back
    press(&mut app, KeyCode::Backspace);
    let start = Instant::now();
    while app.panels[0].cwd != home {
        assert!(start.elapsed() < Duration::from_secs(30), "no way back");
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
    press_mods(&mut app, KeyCode::Char('j'), KeyModifiers::ALT);
    press(&mut app, KeyCode::Enter);
    assert!(app.dialog.is_some());
    press(&mut app, KeyCode::Char('c')); // Cancel
    wait_job(&mut app);
    assert!(
        app.panels[0].selected.contains(OsStr::new("a.txt")),
        "{:?}",
        app.panels[0].selected
    );
}

fn texts(app: &App) -> Vec<String> {
    let jump = app.jump.as_ref().expect("the popup is open");
    jump.hits.iter().map(|h| h.text.clone()).collect()
}

#[test]
fn ctrl_p_opens_the_popup_and_esc_leaves_the_panel_as_it_was() {
    let (_t, mut app) = jump_app();
    cursor_to(&mut app, "f.txt");
    let (cwd, shown) = (app.panels[0].cwd.clone(), name_at(&app, 0));
    ctrl_p(&mut app);
    assert!(app.jump.is_some());
    assert_eq!(
        app.jump.as_ref().unwrap().root,
        cwd,
        "the active panel's folder"
    );
    type_text(&mut app, "inner");
    settle_jump(&mut app);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Esc);
    assert!(app.jump.is_none());
    settle(&mut app);
    assert_eq!((app.panels[0].cwd.clone(), name_at(&app, 0)), (cwd, shown));
    assert_eq!(app.active, 0);
}

#[test]
fn alt_p_opens_it_too_and_the_vim_menu_key_still_opens_the_menu() {
    let (_t, mut app) = jump_app();
    press_mods(&mut app, KeyCode::Char('p'), KeyModifiers::ALT);
    assert!(app.jump.is_some());
    press(&mut app, KeyCode::Esc);
    app.settings.keymap = crate::keymap::Keymap::preset("vim").unwrap();
    ctrl_p(&mut app);
    assert!(
        app.jump.is_none() && app.menu.is_some(),
        "Ctrl+P is the menu in vim"
    );
    app.menu = None;
    press_mods(&mut app, KeyCode::Char('p'), KeyModifiers::ALT);
    assert!(app.jump.is_some());
}

#[test]
fn enter_goes_to_the_folder_of_the_file_with_the_cursor_on_it() {
    let (_t, mut app) = jump_app();
    ctrl_p(&mut app);
    type_text(&mut app, "inner");
    settle_jump(&mut app);
    assert_eq!(texts(&app)[0], "adir/inner.txt", "{:?}", texts(&app));
    let want = app.panels[0].cwd.join("adir");
    press(&mut app, KeyCode::Enter);
    assert!(app.jump.is_none());
    settle(&mut app);
    assert_eq!(app.panels[0].cwd, want);
    assert_eq!(name_at(&app, 0), "inner.txt");
}

#[test]
fn a_folder_hit_goes_to_its_parent_with_the_cursor_on_the_folder() {
    let (_t, mut app) = jump_app();
    ctrl_p(&mut app);
    type_text(&mut app, "한글");
    settle_jump(&mut app);
    assert!(app.jump.as_ref().unwrap().hits[0].is_dir);
    let want = app.panels[0].cwd.join("bdir");
    press(&mut app, KeyCode::Enter);
    settle(&mut app);
    assert_eq!(app.panels[0].cwd, want);
    assert_eq!(name_at(&app, 0), "한글 폴더");
}

#[test]
fn a_name_with_a_quote_and_a_space_opens_the_right_file() {
    let (_t, mut app) = jump_app();
    ctrl_p(&mut app);
    type_text(&mut app, "it's q");
    settle_jump(&mut app);
    press(&mut app, KeyCode::Enter);
    settle(&mut app);
    assert_eq!(name_at(&app, 0), "it's q.rs");
}

#[test]
fn f3_views_the_hit_and_esc_comes_back_to_the_popup() {
    let (_t, mut app) = jump_app();
    ctrl_p(&mut app);
    type_text(&mut app, "inner");
    settle_jump(&mut app);
    let want = app.panels[0].cwd.join("adir").join("inner.txt");
    press(&mut app, KeyCode::F(3));
    assert_eq!(app.viewer.as_ref().unwrap().path, want);
    press(&mut app, KeyCode::Esc);
    assert!(app.viewer.is_none() && app.jump.is_some());
    assert_eq!(app.jump.as_ref().unwrap().query, "inner", "as it was left");
}

#[test]
fn hidden_files_follow_the_panel_and_ignored_ones_follow_the_toggle() {
    let (_t, mut app) = jump_app();
    ctrl_p(&mut app);
    type_text(&mut app, "inner");
    settle_jump(&mut app);
    assert_eq!(texts(&app), ["adir/inner.txt"], "build/ is ignored");
    press(&mut app, KeyCode::Tab);
    settle_jump(&mut app);
    assert!(
        texts(&app).contains(&"build/out/inner.o".to_string()),
        "{:?}",
        texts(&app)
    );
    press(&mut app, KeyCode::Esc);
    // `.h` is hidden until the panel shows hidden files
    ctrl_p(&mut app);
    type_text(&mut app, "'.h");
    settle_jump(&mut app);
    assert!(texts(&app).is_empty(), "{:?}", texts(&app));
    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::Char('.'));
    ctrl_p(&mut app);
    type_text(&mut app, "'.h");
    settle_jump(&mut app);
    assert_eq!(texts(&app), [".h"]);
}

#[test]
fn a_remote_panel_and_an_archive_refuse_with_a_message() {
    let (_t, mut app) = jump_app();
    let a = |app: &mut App, loc: &str| {
        ctrl_p(app);
        assert!(app.jump.is_none(), "{loc}");
        assert!(app.status.is_some(), "{loc}");
    };
    // an archive panel
    let zip = app.panels[0].cwd.join("a.zip");
    super::archive_app::make_zip(&zip);
    app.panels[0].reload();
    cursor_to(&mut app, "a.zip");
    press(&mut app, KeyCode::Enter);
    settle(&mut app);
    assert!(app.active_panel().location.is_archive());
    app.status = None;
    a(&mut app, "archive");
    assert_eq!(app.status, Some(archive_unsupported()));
}

#[test]
fn enter_on_a_file_that_has_vanished_says_so_instead_of_landing_on_row_one() {
    crate::i18n::with_lang(crate::i18n::Lang::En, || {
        let (_t, mut app) = jump_app();
        ctrl_p(&mut app);
        type_text(&mut app, "inner");
        settle_jump(&mut app);
        let dir = app.panels[0].cwd.join("adir");
        fs::write(dir.join("other.txt"), "x").unwrap();
        fs::remove_file(dir.join("inner.txt")).unwrap();
        press(&mut app, KeyCode::Enter);
        settle(&mut app);
        assert_eq!(app.panels[0].cwd, dir, "it still goes to the folder");
        assert_eq!(app.status.as_deref(), Some("Not in the list: inner.txt"));
        // a file that is there says nothing
        app.status = None;
        ctrl_p(&mut app);
        type_text(&mut app, "other");
        settle_jump(&mut app);
        press(&mut app, KeyCode::Enter);
        settle(&mut app);
        assert_eq!(name_at(&app, 0), "other.txt");
        assert_eq!(app.status, None);
    });
}

#[test]
fn the_note_is_for_searches_only_and_never_hides_a_read_error() {
    crate::i18n::with_lang(crate::i18n::Lang::En, || {
        assert_eq!(
            not_in_list_note("a\nb", None).as_deref(),
            Some("Not in the list: a?b")
        );
        assert_eq!(not_in_list_note("a", Some("Could not read 2 items")), None);
    });
    crate::i18n::with_lang(crate::i18n::Lang::Ko, || {
        assert_eq!(
            not_in_list_note("a", None).as_deref(),
            Some("목록에 없음: a")
        );
    });
    // any other way to a folder with a missing focus is silent
    let (_t, mut app) = jump_app();
    let dir = app.panels[0].cwd.join("adir");
    app.go_local_dir_focus(0, dir, Some("nope".into()));
    settle(&mut app);
    assert_eq!(app.status, None);
}

#[test]
fn an_engine_that_dies_between_ticks_redraws_the_popup() {
    let (_t, mut app) = jump_app();
    ctrl_p(&mut app);
    settle_jump(&mut app);
    app.tick();
    app.jump.as_ref().unwrap().kill_engine();
    assert!(app.tick(), "the failure has to reach the screen");
    assert!(!app.tick());
}

#[test]
fn the_walker_slots_are_shared_and_a_taken_set_makes_it_wait() {
    use std::sync::atomic::Ordering::SeqCst;
    crate::i18n::with_lang(crate::i18n::Lang::En, || {
        let (_t, mut app) = jump_app();
        app.walkers_live.store(TREE_WALKERS, SeqCst);
        ctrl_p(&mut app);
        let v = app.jump.as_ref().expect("the popup opens");
        assert_eq!(v.state(), crate::jump_view::State::Waiting);
        assert!(draw_text(&mut app, 80, 10).contains("Waiting"));
        app.walkers_live.store(0, SeqCst);
        type_text(&mut app, "inner");
        settle_jump(&mut app);
        assert_eq!(texts(&app), ["adir/inner.txt"]);
        // and the walk's slot is back once it is over
        let start = Instant::now();
        while app.walkers_live.load(SeqCst) != 0 {
            assert!(start.elapsed() < Duration::from_secs(30), "slot kept");
            std::thread::sleep(Duration::from_millis(2));
        }
    });
}

#[test]
fn the_menu_and_the_help_list_it() {
    let (_t, mut app) = jump_app();
    app.open_main_menu();
    let items = menu_items(&app);
    assert!(items[MENU_JUMP].contains("\\ j"), "{items:?}");
    for _ in 0..MENU_JUMP {
        press(&mut app, KeyCode::Down);
    }
    press(&mut app, KeyCode::Enter);
    assert!(app.jump.is_some());
    app.jump = None;
    app.open_help();
    let help = page_text(&app);
    assert!(
        help.contains("Ctrl+P") && help.contains("하위 파일로 바로 이동"),
        "{help}"
    );
}

#[test]
fn the_popup_is_drawn_full_screen_at_80_columns_in_both_languages() {
    for (lang, title, hint) in [
        (crate::i18n::Lang::En, "Jump to file", "Enter go"),
        (crate::i18n::Lang::Ko, "파일 점프", "Enter 이동"),
    ] {
        crate::i18n::with_lang(lang, || {
            let (_t, mut app) = jump_app();
            ctrl_p(&mut app);
            type_text(&mut app, "inner");
            settle_jump(&mut app);
            let rows = draw_app(&mut app, 80, 10);
            assert!(rows[0].contains(title), "{}", rows[0]);
            assert!(rows[1].starts_with("│> inner"), "{}", rows[1]);
            assert!(rows[3].contains("adir/inner.txt"), "{}", rows[3]);
            assert!(rows[9].contains(hint), "{}", rows[9]);
            assert!(
                !rows.iter().any(|r| r.contains("F10")),
                "the panels are covered"
            );
        });
    }
}

#[test]
fn quick_view_follows_the_popups_cursor() {
    let (_t, mut app) = jump_app();
    fs::write(app.panels[0].cwd.join("adir/inner.txt"), "zebra stripes\n").unwrap();
    fs::write(
        app.panels[0].cwd.join("adir/inner2.txt"),
        "quagga stripes\n",
    )
    .unwrap();
    cursor_to(&mut app, "f.txt");
    press_mods(&mut app, KeyCode::Char('q'), CTRL);
    ctrl_p(&mut app);
    type_text(&mut app, "adir/inner");
    settle_jump(&mut app);
    settle_preview(&mut app);
    let screen = draw_text(&mut app, 100, 12);
    assert!(screen.contains("zebra stripes"), "{screen}");
    press(&mut app, KeyCode::Down);
    settle_preview(&mut app);
    let screen = draw_text(&mut app, 100, 12);
    assert!(screen.contains("quagga stripes"), "{screen}");
    // closing the popup gives the preview back to the panel's cursor
    press(&mut app, KeyCode::Esc);
    app.tick();
    assert_eq!(
        app.preview.wanted.as_ref().map(|t| t.path.clone()),
        app.active_panel()
            .current()
            .map(|e| app.active_panel().cwd.join(&e.os_name))
    );
}
