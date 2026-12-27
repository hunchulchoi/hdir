//! HDIR-148: find files

use super::*;

/// `.., adir, bdir, f.txt, .h`; adir holds inner.txt, 한글 폴더 and
/// sub folders hold files with text.
fn find_app() -> (TempDir, App) {
    let (t, mut app) = fixture();
    let r = t.path();
    fs::write(r.join("adir/inner.txt"), "first\nthe Needle is here\n").unwrap();
    fs::create_dir(r.join("bdir/한글 폴더")).unwrap();
    fs::write(r.join("bdir/한글 폴더/내 파일.md"), "찾을 글자\n").unwrap();
    fs::write(r.join("bdir/it's q.rs"), "fn needle() {}\n").unwrap();
    fs::write(r.join(".h"), "needle").unwrap();
    app.panels[0].reload();
    (t, app)
}

fn alt_f7(app: &mut App) {
    press_mods(app, KeyCode::F(7), KeyModifiers::ALT);
}

fn type_text(app: &mut App, text: &str) {
    for c in text.chars() {
        press(app, KeyCode::Char(c));
    }
}

/// Tick until the search is no longer running.
fn settle_search(app: &mut App) {
    let start = Instant::now();
    while app.search.as_ref().is_some_and(|s| s.running()) {
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "search timed out"
        );
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn find(app: &mut App, pattern: &str, text: &str) {
    alt_f7(app);
    type_text(app, pattern);
    press(app, KeyCode::Enter);
    type_text(app, text);
    press(app, KeyCode::Enter);
    settle_search(app);
}

fn rels(app: &App) -> Vec<String> {
    app.search
        .as_ref()
        .expect("results open")
        .hits
        .iter()
        .map(|h| h.rel.to_string_lossy().replace('\\', "/"))
        .collect()
}

#[test]
fn alt_f7_asks_the_name_then_the_text_which_may_stay_empty() {
    let (_t, mut app) = find_app();
    alt_f7(&mut app);
    assert!(matches!(
        app.dialog,
        Some((Dialog::Input { .. }, PendingAction::FindName))
    ));
    type_text(&mut app, "*.txt");
    press(&mut app, KeyCode::Enter);
    assert!(matches!(
        &app.dialog,
        Some((Dialog::Input { .. }, PendingAction::FindText { pattern })) if pattern == "*.txt"
    ));
    press(&mut app, KeyCode::Enter); // empty: names only
    assert!(app.dialog.is_none());
    settle_search(&mut app);
    assert_eq!(rels(&app), ["adir/inner.txt", "f.txt"]);
}

#[test]
fn the_letter_key_and_the_menu_open_it_too() {
    let (_t, mut app) = find_app();
    press_mods(&mut app, KeyCode::Char('g'), KeyModifiers::ALT);
    assert!(matches!(app.dialog, Some((_, PendingAction::FindName))));
    press(&mut app, KeyCode::Esc);
    assert!(
        app.dialog.is_none() && app.search.is_none(),
        "Esc asks nothing"
    );
    app.open_main_menu();
    assert!(menu_items(&app)[MENU_FIND].contains("\\ /"));
    for _ in 0..MENU_FIND {
        press(&mut app, KeyCode::Down);
    }
    press(&mut app, KeyCode::Enter);
    assert!(matches!(app.dialog, Some((_, PendingAction::FindName))));
}

#[test]
fn esc_in_the_second_question_starts_nothing() {
    let (_t, mut app) = find_app();
    alt_f7(&mut app);
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Esc);
    assert!(app.dialog.is_none() && app.search.is_none());
}

#[test]
fn an_empty_name_finds_everything_below_and_hidden_follows_the_panel() {
    let (_t, mut app) = find_app();
    find(&mut app, "", "needle");
    assert_eq!(
        rels(&app),
        ["adir/inner.txt", "bdir/it's q.rs"],
        "the hidden .h is left out"
    );
    app.search = None;
    press(&mut app, KeyCode::Char('.')); // show hidden
    find(&mut app, "", "needle");
    assert_eq!(rels(&app), [".h", "adir/inner.txt", "bdir/it's q.rs"]);
}

#[test]
fn alt_r_and_alt_c_search_again_as_regex_and_by_case() {
    let (t, mut app) = find_app();
    fs::write(
        t.path().join("adir/more.txt"),
        "Needle 1\nneedle 2\nneed1e\n",
    )
    .unwrap();
    find(&mut app, "more.txt", "need.e");
    assert!(rels(&app).is_empty(), "a literal dot");
    press_mods(&mut app, KeyCode::Char('r'), KeyModifiers::ALT);
    settle_search(&mut app);
    let v = app.search.as_ref().unwrap();
    assert!(v.flags.regex);
    assert_eq!(v.hits.len(), 3, "Needle, needle, need1e");
    press_mods(&mut app, KeyCode::Char('c'), KeyModifiers::ALT);
    settle_search(&mut app);
    let v = app.search.as_ref().unwrap();
    assert!(v.flags.regex && v.flags.case);
    let lines: Vec<usize> = v.hits.iter().map(|h| h.line.as_ref().unwrap().0).collect();
    assert_eq!(lines, [2, 3]);
    // the next search starts the same way
    app.search = None;
    find(&mut app, "more.txt", "^N");
    let v = app.search.as_ref().unwrap();
    assert!(v.flags.regex && v.flags.case);
    assert_eq!(v.hits.len(), 1);
}

#[test]
fn a_bad_regex_keeps_the_results_and_says_why() {
    let (_t, mut app) = find_app();
    find(&mut app, "*.txt", "needle (");
    let before = rels(&app);
    press_mods(&mut app, KeyCode::Char('r'), KeyModifiers::ALT);
    let v = app.search.as_ref().unwrap();
    assert!(!v.flags.regex, "still literal");
    assert_eq!(rels(&app), before);
    assert!(
        app.status.as_deref().is_some_and(|s| s.contains("정규식")),
        "{:?}",
        app.status
    );
}

#[test]
fn a_kept_regex_flag_with_a_text_that_is_no_regex_searches_it_as_text() {
    let (t, mut app) = find_app();
    fs::write(t.path().join("adir/p.txt"), "call a(b here\n").unwrap();
    find(&mut app, "p.txt", "a.b");
    press_mods(&mut app, KeyCode::Char('r'), KeyModifiers::ALT);
    settle_search(&mut app);
    assert!(app.search.as_ref().unwrap().flags.regex);
    app.search = None;
    // regex is kept for the next search, and `a(b` is no regex
    find(&mut app, "p.txt", "a(b");
    let v = app.search.as_ref().expect("the results page opens");
    assert!(!v.flags.regex, "searched as text");
    assert_eq!(v.hits.len(), 1);
    assert!(
        app.status.as_deref().is_some_and(|s| s.contains("정규식")),
        "{:?}",
        app.status
    );
}

fn viewer_loaded(app: &mut App) {
    let start = Instant::now();
    while matches!(
        app.viewer.as_ref().map(|v| &v.content),
        Some(viewer::Content::Loading)
    ) {
        assert!(start.elapsed() < Duration::from_secs(30), "viewer timeout");
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn enter_and_f3_on_a_content_hit_open_the_viewer_at_its_line() {
    for key in [KeyCode::Enter, KeyCode::F(3)] {
        let (_t, mut app) = find_app();
        find(&mut app, "*.txt", "NEEDLE");
        press(&mut app, key);
        viewer_loaded(&mut app);
        let v = app.viewer.as_ref().expect("viewer open");
        assert!(v.path.ends_with("inner.txt"));
        assert_eq!(v.match_line, Some(1), "{key:?}");
        assert!(app.search.is_some(), "Esc comes back to the results");
    }
}

#[test]
fn a_hit_past_what_the_viewer_reads_at_once_still_opens_at_its_line() {
    let (t, mut app) = find_app();
    // past 100,000 lines
    let mut body: String = (1..=150_000).map(|i| format!("l{i}\n")).collect();
    body.push_str("far needle\n");
    fs::write(t.path().join("adir/many.log"), body).unwrap();
    // past 4 MiB in few lines
    let mut wide: String = (1..=1000)
        .map(|i| format!("{i}{}\n", "w".repeat(5000)))
        .collect();
    wide.push_str("wide needle\n");
    fs::write(t.path().join("adir/wide.log"), wide).unwrap();
    for (name, want) in [("many.log", "far needle"), ("wide.log", "wide needle")] {
        app.search = None;
        app.viewer = None;
        find(&mut app, name, "needle");
        press(&mut app, KeyCode::Enter);
        viewer_loaded(&mut app);
        let v = app.viewer.as_ref().unwrap();
        assert_eq!(v.marked_line(), Some(want), "{name}: {:?}", v.notice);
    }
}

#[test]
fn a_file_changed_since_the_search_says_so_at_the_line() {
    let (t, mut app) = find_app();
    find(&mut app, "*.txt", "needle");
    fs::write(
        t.path().join("adir/inner.txt"),
        "new first\nsomething else\n",
    )
    .unwrap();
    press(&mut app, KeyCode::Enter);
    viewer_loaded(&mut app);
    let v = app.viewer.as_ref().unwrap();
    assert_eq!(v.match_line, Some(1), "still the line asked for");
    assert!(
        v.notice.as_deref().is_some_and(|n| n.contains("바뀜")),
        "{:?}",
        v.notice
    );
}

#[test]
fn f4_with_an_editor_that_takes_no_line_says_so() {
    let (_t, mut app) = find_app();
    app.editor_vars = (None, Some("notepad".into()));
    find(&mut app, "*.txt", "needle");
    press(&mut app, KeyCode::F(4));
    assert!(app.pending_edit.is_some());
    assert!(
        app.status.as_deref().is_some_and(|s| s.contains("줄")),
        "{:?}",
        app.status
    );
}

#[test]
fn enter_on_a_name_hit_and_alt_o_on_any_go_to_its_folder() {
    let arrive = |app: &mut App, dir: &Path| {
        // canonical on both sides: a macOS temp folder is a link
        // (/var -> /private/var) and the panel holds the real path
        let want = dir.canonicalize().unwrap();
        let start = Instant::now();
        while app.active_panel().cwd.canonicalize().ok().as_ref() != Some(&want) {
            assert!(start.elapsed() < Duration::from_secs(30), "never went");
            app.tick();
            std::thread::sleep(Duration::from_millis(2));
        }
    };
    let (t, mut app) = find_app();
    find(&mut app, "inner.txt", "");
    press(&mut app, KeyCode::Enter);
    assert!(app.search.is_none() && app.viewer.is_none());
    arrive(&mut app, &t.path().join("adir"));
    let (t, mut app) = find_app();
    find(&mut app, "*.txt", "needle");
    press_mods(&mut app, KeyCode::Char('o'), KeyModifiers::ALT);
    assert!(app.search.is_none() && app.viewer.is_none());
    arrive(&mut app, &t.path().join("adir"));
}

#[cfg(unix)]
#[test]
fn f4_on_a_hit_in_a_file_that_is_not_writable_asks_about_sudoedit() {
    use std::os::unix::fs::PermissionsExt;
    // SAFETY: geteuid has no preconditions.
    if unsafe { libc::geteuid() } == 0 {
        eprintln!("skipped: root");
        return;
    }
    let (t, mut app) = find_app();
    let f = t.path().join("adir/inner.txt");
    fs::set_permissions(&f, fs::Permissions::from_mode(0o444)).unwrap();
    find(&mut app, "inner.txt", "");
    press(&mut app, KeyCode::F(4));
    assert!(app.pending_edit.is_none());
    assert!(matches!(
        app.dialog,
        Some((Dialog::Choice { .. }, PendingAction::SudoEdit { .. }))
    ));
}

#[test]
fn f4_on_a_content_hit_gives_the_editor_its_line() {
    let (_t, mut app) = find_app();
    app.editor_vars = (None, Some("vim".into()));
    find(&mut app, "*.txt", "needle");
    press(&mut app, KeyCode::F(4));
    let argv: Vec<String> = app
        .pending_edit
        .as_ref()
        .expect("edit queued")
        .argv
        .iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    assert_eq!(argv[0], "vim");
    assert_eq!(argv[1], "+2");
    assert!(argv[2].ends_with("inner.txt"), "{argv:?}");
}

#[test]
fn alt_q_puts_the_preview_on_the_whole_page_and_back() {
    let (_t, mut app) = find_app();
    find(&mut app, "*.txt", "needle");
    assert!(app.search.as_ref().unwrap().preview_on);
    press_mods(&mut app, KeyCode::Char('q'), KeyModifiers::ALT);
    assert!(app.search.as_ref().unwrap().preview_full);
    press_mods(&mut app, KeyCode::Char('q'), KeyModifiers::ALT);
    assert!(!app.search.as_ref().unwrap().preview_full);
}

#[test]
fn the_results_sit_where_the_active_panel_is() {
    let (_t, mut app) = find_app();
    find(&mut app, "*.txt", "needle");
    assert!(app.search.as_ref().unwrap().results_left);
    app.search = None;
    app.active = 1;
    let cwd = app.panels[0].cwd.clone();
    app.panels[1].cwd = cwd;
    app.panels[1].reload();
    find(&mut app, "*.txt", "needle");
    assert!(!app.search.as_ref().unwrap().results_left);
}

/// The active panel on a (fake) server; the search's child queued.
fn remote_find(
    text: &str,
) -> (
    TempDir,
    App,
    Arc<crate::testutil::FakeStreamCmd>,
    crate::testutil::FakeChild,
) {
    let (t, mut app) = find_app();
    let cmd = crate::testutil::FakeStreamCmd::new();
    let child = cmd.child();
    app.panels[0].location = Location::Remote(cmd.session());
    alt_f7(&mut app);
    type_text(&mut app, "*.txt");
    press(&mut app, KeyCode::Enter);
    type_text(&mut app, text);
    press(&mut app, KeyCode::Enter);
    (t, app, cmd, child)
}

#[test]
fn a_remote_panel_searches_on_its_server() {
    let (_t, mut app, cmd, child) = remote_find("needle");
    child.stdout(b"hdir-grep:rg\n./a.txt\x003:a needle\n./b.rs\x001:needle\n");
    child.end(Some(0));
    settle_search(&mut app);
    let v = app.search.as_ref().expect("results open");
    assert!(v.session.is_some());
    assert_eq!(rels(&app), ["a.txt"]);
    let dir = crate::platform::remote_bytes(app.panels[0].cwd.as_os_str()).into_owned();
    assert_eq!(
        cmd.remote_cmds()[0].as_bytes(),
        crate::grep_remote::grep_cmd(&dir, Some("needle"), crate::search::Flags::default(), false)
    );
}

#[test]
fn alt_r_on_remote_results_searches_the_server_again() {
    let (_t, mut app, cmd, child) = remote_find("need.e");
    child.stdout(b"hdir-grep:rg\n");
    child.end(Some(1));
    settle_search(&mut app);
    let again = cmd.child();
    press_mods(&mut app, KeyCode::Char('r'), KeyModifiers::ALT);
    again.stdout(b"hdir-grep:rg\n./a.txt\x001:needle\n");
    again.end(Some(0));
    settle_search(&mut app);
    let v = app.search.as_ref().unwrap();
    assert!(v.session.is_some() && v.flags.regex);
    assert_eq!(v.hits.len(), 1);
    let sent = cmd.remote_cmds();
    assert_eq!(sent.len(), 2);
    assert!(!sent[1].contains(" -F"), "a regex this time: {}", sent[1]);
}

#[test]
fn enter_on_a_remote_hit_lands_on_its_line() {
    let (_t, mut app, cmd, child) = remote_find("needle");
    child.stdout(b"hdir-grep:rg\n./a.txt\x003:a needle\n");
    child.end(Some(0));
    settle_search(&mut app);
    // what the server's viewer read gives: the size, then the head
    *cmd.run_out.lock().unwrap() = b"19\nx\ny\na needle\nz\n".to_vec();
    press(&mut app, KeyCode::Enter);
    viewer_loaded(&mut app);
    let v = app.viewer.as_ref().unwrap();
    assert_eq!(v.marked_line(), Some("a needle"), "{:?}", v.notice);
}

#[test]
fn remote_results_open_over_the_session_and_say_what_they_cannot_do() {
    let (_t, mut app, _cmd, child) = remote_find("needle");
    child.stdout(b"hdir-grep:nul\n./a.txt\x003:a needle\n");
    child.end(Some(0));
    settle_search(&mut app);
    press(&mut app, KeyCode::F(4));
    assert!(app.pending_edit.is_none());
    assert!(
        app.status.as_deref().is_some_and(|s| s.contains("Alt+O")),
        "{:?}",
        app.status
    );
    press(&mut app, KeyCode::Tab);
    assert!(
        app.status.as_deref().is_some_and(|s| s.contains("서버")),
        "{:?}",
        app.status
    );
    press(&mut app, KeyCode::Enter);
    assert!(app.viewer_session.is_some(), "read over the session");
    let v = app.viewer.as_ref().expect("viewer open");
    assert!(v.path.ends_with("a.txt"));
    app.viewer = None;
    app.viewer_session = None;
    press_mods(&mut app, KeyCode::Char('o'), KeyModifiers::ALT);
    assert!(app.search.is_none(), "went to the folder");
    assert!(
        app.active_panel().location.is_remote(),
        "on the server still"
    );
}

#[test]
fn a_name_search_has_nothing_to_toggle() {
    let (_t, mut app) = find_app();
    find(&mut app, "*.txt", "");
    press_mods(&mut app, KeyCode::Char('r'), KeyModifiers::ALT);
    assert!(!app.search.as_ref().unwrap().flags.regex);
    assert!(app.status.is_some(), "says why");
}

#[test]
fn content_hits_carry_the_line_and_a_snippet() {
    let (_t, mut app) = find_app();
    find(&mut app, "*.txt", "NEEDLE");
    let v = app.search.as_ref().unwrap();
    assert_eq!(v.hits.len(), 1);
    assert_eq!(v.hits[0].line, Some((2, "the Needle is here".to_string())));
    assert!(v.status().contains('1'), "{}", v.status());
    let text = draw_text(&mut app, 80, 12);
    let at = format!("adir{}inner.txt", std::path::MAIN_SEPARATOR);
    assert!(
        text.contains(&format!("{at}:2  the Needle is here")),
        "{text}"
    );
    assert!(
        text.contains("1개 찾음") || text.contains("1 found"),
        "{text}"
    );
}

#[test]
fn korean_names_and_text_are_found() {
    let (_t, mut app) = find_app();
    find(&mut app, "한글", "");
    assert_eq!(rels(&app), ["bdir/한글 폴더"]);
    app.search = None;
    find(&mut app, "*.md", "찾을");
    assert_eq!(rels(&app), ["bdir/한글 폴더/내 파일.md"]);
}

#[test]
fn the_page_shows_a_name_hit_and_a_content_hit() {
    let (_t, mut app) = find_app();
    find(&mut app, "*", "needle");
    let text = draw_text(&mut app, 80, 12);
    let at = format!("adir{}inner.txt:2", std::path::MAIN_SEPARATOR);
    assert!(text.contains(&at), "{text}");
    assert!(text.contains("needle()"), "{text}");
    app.search = None;
    find(&mut app, "bdir", "");
    let text = draw_text(&mut app, 80, 12);
    assert!(text.contains("bdir"), "{text}");
    // (the time column has a colon of its own)
    for name in ["bdir:", "bdir/:", "bdir\\:"] {
        assert!(!text.contains(name), "no line for a name hit: {text}");
    }
}

#[test]
fn enter_goes_to_the_folder_with_the_cursor_on_the_file() {
    let (_t, mut app) = find_app();
    find(&mut app, "*.rs", "");
    assert_eq!(rels(&app), ["bdir/it's q.rs"]);
    press(&mut app, KeyCode::Enter);
    assert!(app.search.is_none());
    settle(&mut app);
    assert!(
        app.panels[0].cwd.ends_with("bdir"),
        "{:?}",
        app.panels[0].cwd
    );
    assert_eq!(name_at(&app, 0), "it's q.rs");
}

#[test]
fn enter_on_a_folder_hit_lands_on_that_folder_in_its_parent() {
    let (_t, mut app) = find_app();
    find(&mut app, "한글", "");
    press(&mut app, KeyCode::Enter);
    settle(&mut app);
    assert!(
        app.panels[0].cwd.ends_with("bdir"),
        "{:?}",
        app.panels[0].cwd
    );
    assert_eq!(name_at(&app, 0), "한글 폴더");
}

#[test]
fn keys_move_the_cursor_through_the_hits() {
    let (_t, mut app) = find_app();
    find(&mut app, "*", "needle");
    // the cursor keeps the hit it was on while the list is sorted at
    // the end, so where that is depends on the arrival order
    press(&mut app, KeyCode::Home);
    assert_eq!(app.search.as_ref().unwrap().cursor, 0);
    press(&mut app, KeyCode::Down);
    assert_eq!(app.search.as_ref().unwrap().cursor, 1);
    press(&mut app, KeyCode::Down);
    assert_eq!(app.search.as_ref().unwrap().cursor, 1, "last hit");
    press(&mut app, KeyCode::Home);
    assert_eq!(app.search.as_ref().unwrap().cursor, 0);
    press(&mut app, KeyCode::End);
    assert_eq!(app.search.as_ref().unwrap().cursor, 1);
    press(&mut app, KeyCode::PageUp);
    assert_eq!(app.search.as_ref().unwrap().cursor, 0);
    press(&mut app, KeyCode::PageDown);
    assert_eq!(app.search.as_ref().unwrap().cursor, 1);
    press(&mut app, KeyCode::Up);
    assert_eq!(app.search.as_ref().unwrap().cursor, 0);
}

#[test]
fn f3_views_the_hit_and_esc_returns_to_the_results() {
    let (_t, mut app) = find_app();
    // the search root is the panel's folder, however it is spelled
    let root = app.panels[0].cwd.clone();
    find(&mut app, "*.txt", "needle");
    press(&mut app, KeyCode::F(3));
    let v = app.viewer.as_ref().expect("viewer open");
    assert_eq!(v.path, root.join("adir").join("inner.txt"));
    press(&mut app, KeyCode::Esc);
    assert!(app.viewer.is_none());
    assert!(app.search.is_some(), "back on the results");
}

#[test]
fn f3_on_a_folder_hit_does_nothing_and_f4_queues_the_editor() {
    let (_t, mut app) = find_app();
    let root = app.panels[0].cwd.clone();
    find(&mut app, "한글", "");
    press(&mut app, KeyCode::F(3));
    assert!(app.viewer.is_none());
    app.search = None;
    app.editor_vars = (None, Some("ed".into()));
    find(&mut app, "*.rs", "");
    press(&mut app, KeyCode::F(4));
    let job = app.pending_edit.as_ref().expect("edit queued");
    let want = root.join("bdir").join("it's q.rs");
    assert_eq!(job.argv.last(), Some(&want.into_os_string()));
}

#[test]
fn a_message_set_on_the_results_page_is_shown_there() {
    let (_t, mut app) = find_app();
    find(&mut app, "*.rs", "");
    app.editor_vars = (None, Some("ed \"unclosed".into()));
    press(&mut app, KeyCode::F(4));
    assert!(app.pending_edit.is_none());
    let msg = app.status.clone().expect("the editor error is set");
    let text = draw_text(&mut app, 120, 12);
    assert!(text.contains(&msg), "{msg} not in {text}");
}

#[test]
fn a_mac_calls_the_keys_of_the_results_opt() {
    crate::keymap::with_mac_names(|| {
        let (_t, mut app) = find_app();
        find(&mut app, "*.rs", "");
        let text = draw_text(&mut app, 160, 12);
        assert!(text.contains("Opt+O") && !text.contains("Alt"), "{text}");
    });
}

#[test]
fn the_title_names_the_folder_searched() {
    let (_t, mut app) = find_app();
    find(&mut app, "*.rs", "");
    let want = ui::tilde_path(&app.panels[0].cwd);
    let text = draw_text(&mut app, 160, 12);
    assert!(text.contains(&want), "{want} not in {text}");
}

#[test]
fn esc_stops_a_running_search_keeping_hits_then_closes() {
    let (_t, mut app) = find_app();
    find(&mut app, "*", "needle");
    // as if the worker were still going
    app.search.as_mut().unwrap().state = crate::search_view::State::Running;
    press(&mut app, KeyCode::Esc);
    let v = app.search.as_ref().expect("results stay");
    assert_eq!(v.state, crate::search_view::State::Cancelled);
    assert_eq!(v.hits.len(), 2);
    press(&mut app, KeyCode::Esc);
    assert!(app.search.is_none());
}

#[test]
fn a_search_waits_while_the_walkers_are_taken_and_says_so() {
    use std::sync::atomic::Ordering::SeqCst;
    crate::i18n::set_lang(crate::i18n::Lang::En);
    let (_t, mut app) = find_app();
    // walkers stuck on a dead mount hold every slot
    app.walkers_live.store(TREE_WALKERS, SeqCst);
    alt_f7(&mut app);
    type_text(&mut app, "*.txt");
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Enter);
    let v = app.search.as_ref().expect("the page opens");
    assert_eq!(v.state, crate::search_view::State::Waiting);
    app.tick();
    assert!(app.search.as_ref().unwrap().running(), "still waiting");
    let text = draw_text(&mut app, 80, 8);
    assert!(text.contains("Waiting"), "{text}");
    assert_eq!(app.walkers_live.load(SeqCst), TREE_WALKERS, "none started");
    // one is gone: it starts by itself
    app.walkers_live.store(0, SeqCst);
    settle_search(&mut app);
    assert_eq!(rels(&app), ["adir/inner.txt", "f.txt"]);
    let start = Instant::now();
    while app.walkers_live.load(SeqCst) != 0 {
        assert!(start.elapsed() < Duration::from_secs(30));
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// A search still running, with hits that arrive out of order.
fn running_search(app: &mut App) -> std::sync::mpsc::SyncSender<crate::search_view::Msg> {
    use crate::search_view::{Msg, SearchView, State};
    let root = app.panels[0].cwd.clone();
    let (mut v, tx) = SearchView::fed(root, State::Running);
    for rel in ["f.txt", "adir/inner.txt"] {
        let hit = crate::search::Hit {
            rel: rel.into(),
            is_dir: false,
            line: None,
            ..Default::default()
        };
        tx.send(Msg::Hit(hit)).unwrap();
    }
    v.poll();
    app.search = Some(v);
    tx
}

fn finish_search(app: &mut App, tx: &std::sync::mpsc::SyncSender<crate::search_view::Msg>) {
    let sum = crate::search::Summary::default();
    tx.send(crate::search_view::Msg::Done(sum)).unwrap();
    app.tick();
    assert!(!app.search.as_ref().unwrap().running());
}

#[test]
fn the_hit_viewed_while_the_search_ends_is_the_one_edited_after() {
    let (_t, mut app) = find_app();
    let root = app.panels[0].cwd.clone();
    let tx = running_search(&mut app);
    press(&mut app, KeyCode::F(3)); // the first row: f.txt
    assert_eq!(app.viewer.as_ref().unwrap().path, root.join("f.txt"));
    finish_search(&mut app, &tx); // sorted while the viewer is open
    press(&mut app, KeyCode::Esc);
    assert!(app.viewer.is_none() && app.search.is_some());
    app.editor_vars = (None, Some("ed".into()));
    press(&mut app, KeyCode::F(4));
    let job = app.pending_edit.as_ref().expect("edit queued");
    assert_eq!(job.argv.last(), Some(&root.join("f.txt").into_os_string()));
}

#[test]
fn enter_after_the_search_ended_goes_to_the_hit_that_was_shown() {
    let (_t, mut app) = find_app();
    let tx = running_search(&mut app);
    finish_search(&mut app, &tx);
    press(&mut app, KeyCode::Enter);
    settle(&mut app);
    assert_eq!(name_at(&app, 0), "f.txt");
}

#[test]
fn esc_on_a_finished_search_closes_at_once() {
    let (_t, mut app) = find_app();
    find(&mut app, "*", "");
    press(&mut app, KeyCode::Esc);
    assert!(app.search.is_none());
}

#[test]
fn enter_on_a_hit_that_has_vanished_says_so_too() {
    crate::i18n::with_lang(crate::i18n::Lang::En, || {
        let (_t, mut app) = find_app();
        find(&mut app, "inner*", "");
        fs::remove_file(app.panels[0].cwd.join("adir/inner.txt")).unwrap();
        press(&mut app, KeyCode::Enter);
        settle(&mut app);
        assert_eq!(app.status.as_deref(), Some("Not in the list: inner.txt"));
    });
}

#[test]
fn find_files_is_in_the_help() {
    let (_t, mut app) = find_app();
    app.open_help();
    let help = page_text(&app);
    assert!(
        help.contains("Alt+F7") && help.contains("파일 찾기"),
        "{help}"
    );
}

// ---- what does not work now is dim, and says why (HDIR-431)

const WHY_ACTIONS: [Action; 8] = [
    Action::View,
    Action::Edit,
    Action::ShowFolder,
    Action::SearchRegex,
    Action::SearchCase,
    Action::QuickView,
    Action::FeedPanel,
    Action::Cancel,
];

#[test]
fn why_not_the_search_menu_table() {
    use crate::leader::Cmd;
    let check = |app: &App, state: &str, want: [Option<&str>; 8]| {
        for (a, want) in WHY_ACTIONS.iter().zip(want) {
            let got = app.why_not_cmd(Context::Search, Cmd::Action(*a));
            assert_eq!(got.as_deref(), want, "{state}: {a:?}");
        }
    };
    const NAMES: &str = "이름만 찾은 결과: 정규식·대소문자는 글자 찾기에만 씀";
    const NO_PREVIEW: &str = "이름만 찾은 결과: 미리보기 없음";
    let (n, p) = (Some(NAMES), Some(NO_PREVIEW));

    let (_t, mut app) = find_app();
    find(&mut app, "*.txt", "");
    check(&app, "names", [None, None, None, n, n, p, None, None]);

    let (_t, mut app) = find_app();
    find(&mut app, "adir", "");
    let d = Some("폴더에는 못 씀: o로 그 자리에 가기");
    check(&app, "a folder", [d, d, None, n, n, p, None, None]);

    let (_t, mut app) = find_app();
    find(&mut app, "no-such*", "");
    let e = Some("찾은 결과가 없음");
    let send = Some("보낼 결과가 없음");
    check(&app, "empty", [e, e, e, n, n, p, send, None]);

    let (_t, mut app) = find_app();
    find(&mut app, "*.txt", "Needle");
    check(&app, "text", [None; 8]);

    // still searching: nothing is taken without a tick
    let (_t, mut app) = find_app();
    alt_f7(&mut app);
    type_text(&mut app, "*.txt");
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Enter);
    let w = Some("검색 중: 결과가 나온 뒤에");
    let send = Some("검색이 끝난 뒤에 보낼 수 있음 (Esc로 멈춤)");
    check(&app, "running", [w, w, w, n, n, p, send, None]);
}

#[test]
fn why_not_the_search_menu_on_a_result_of_a_server() {
    use crate::leader::Cmd;
    let (_t, mut app, _cmd, child) = remote_find("needle");
    child.stdout(b"hdir-grep:rg\n./a.txt\x003:a needle\n");
    child.end(Some(0));
    settle_search(&mut app);
    let edit = crate::keymap::with_key_names("서버의 파일: Alt+O로 그 폴더에 가서 F4");
    let send = "서버에서 찾은 결과는 패널 목록으로 보낼 수 없음";
    let preview = "서버에서 찾은 결과: 미리보기 없음";
    let want = [
        None,
        Some(&*edit),
        None,
        None,
        None,
        Some(preview),
        Some(send),
        None,
    ];
    for (a, want) in WHY_ACTIONS.iter().zip(want) {
        let got = app.why_not_cmd(Context::Search, Cmd::Action(*a));
        assert_eq!(got.as_deref(), want, "{a:?}");
    }
}

#[test]
fn why_not_a_dim_search_entry_only_says_why_and_a_bright_one_works() {
    use crate::leader::Cmd;
    let (_t, mut app) = find_app();
    find(&mut app, "no-such*", "");
    for (key, a) in [
        ('v', Action::View),
        ('e', Action::Edit),
        ('o', Action::ShowFolder),
        ('r', Action::SearchRegex),
        ('c', Action::SearchCase),
        ('q', Action::QuickView),
        ('p', Action::FeedPanel),
    ] {
        let why = app.why_not_cmd(Context::Search, Cmd::Action(a));
        assert!(why.is_some(), "{key}");
        app.status = None;
        press(&mut app, KeyCode::Char('\\'));
        press(&mut app, KeyCode::Char(key));
        assert_eq!(app.status, why, "{key}");
        assert!(app.search.is_some() && app.viewer.is_none(), "{key}");
    }
    let (_t, mut app) = find_app();
    find(&mut app, "*.txt", "");
    press(&mut app, KeyCode::Char('\\'));
    press(&mut app, KeyCode::Char('o'));
    assert!(app.search.is_none(), "went to the folder");
}
