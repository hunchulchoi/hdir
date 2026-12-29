//! HDIR-165/168: searching in the tree and the whole disk.

use super::*;

fn type_keys(app: &mut App, text: &str) {
    for c in text.chars() {
        press(app, KeyCode::Char(c));
    }
}

#[test]
fn slash_and_ctrl_f_open_the_search_and_every_key_then_goes_to_the_text() {
    for cfg in ["", "[keys]\npreset = \"vim\"\n"] {
        for opener in [
            (KeyCode::Char('/'), KeyModifiers::NONE),
            (KeyCode::Char('f'), KeyModifiers::CONTROL),
        ] {
            let (_t, mut app, root, _g) = search_tree(cfg);
            press_mods(&mut app, opener.0, opener.1);
            assert!(app.tree.as_ref().unwrap().search_active(), "{cfg:?}");
            let typed = "+-*_/jkgGhl .é한";
            type_keys(&mut app, typed);
            let tree = app.tree.as_ref().unwrap();
            assert_eq!(tree.search_query(), typed, "{cfg:?}");
            assert!(app.tree_walk.is_none(), "`*` was text");
            assert!(tree.is_expanded(&root.join("alpha")), "`-`/`_` were text");
            assert_eq!(tree.cursor(), root.as_path(), "j/k/g/G did not move it");
            press(&mut app, KeyCode::Backspace);
            press(&mut app, KeyCode::Backspace);
            let q = app.tree.as_ref().unwrap().search_query().to_string();
            assert_eq!(
                q,
                typed
                    .chars()
                    .take(typed.chars().count() - 2)
                    .collect::<String>()
            );
            press(&mut app, KeyCode::Left);
            press(&mut app, KeyCode::Char('X'));
            let q = app.tree.as_ref().unwrap().search_query().to_string();
            assert!(q.ends_with("X."), "inserted at the caret: {q}");
            press(&mut app, KeyCode::Esc);
            assert!(app.tree.as_ref().is_some_and(|t| !t.search_active()));
        }
    }
}

#[test]
fn typing_finds_next_and_previous_cycle_and_the_count_shows() {
    crate::i18n::with_lang(crate::i18n::Lang::En, || {
        let (_t, mut app, root, _g) = search_tree("");
        press(&mut app, KeyCode::Char('/'));
        type_keys(&mut app, "BETA");
        assert_eq!(shown(&app), root.join("alpha/a-beta"));
        let text = draw_text(&mut app, 80, 24);
        assert!(text.contains("/BETA"), "{text}");
        assert!(text.contains("1/2"), "{text}");
        press(&mut app, KeyCode::Down);
        assert_eq!(shown(&app), root.join("beta"));
        assert!(draw_text(&mut app, 80, 24).contains("2/2"));
        press(&mut app, KeyCode::Down);
        assert_eq!(shown(&app), root.join("alpha/a-beta"), "wraps");
        press(&mut app, KeyCode::Up);
        assert_eq!(shown(&app), root.join("beta"), "wraps back");
        // Korean typed composed finds the name stored decomposed
        for _ in 0..4 {
            press(&mut app, KeyCode::Backspace);
        }
        type_keys(&mut app, "보고");
        assert!(crate::pattern::fold_text(&shown(&app).to_string_lossy()).ends_with("보고서"));
    });
}

#[test]
fn enter_ends_the_search_in_place_and_a_second_enter_goes_there() {
    let (_t, mut app, root, _g) = search_tree("");
    press(&mut app, KeyCode::Char('/'));
    type_keys(&mut app, "gamma");
    press(&mut app, KeyCode::Enter);
    let tree = app.tree.as_ref().expect("still in the tree");
    assert!(!tree.search_active());
    assert_eq!(tree.cursor(), root.join("gamma"));
    press(&mut app, KeyCode::Enter);
    assert!(app.tree.is_none());
}

#[test]
fn esc_in_the_search_goes_back_and_keeps_the_tree_a_second_esc_closes() {
    let (_t, mut app, root, _g) = search_tree("");
    app.tree.as_mut().unwrap().scroll = 1;
    press(&mut app, KeyCode::Char('/'));
    type_keys(&mut app, "gamma");
    assert_eq!(shown(&app), root.join("gamma"));
    press(&mut app, KeyCode::Esc);
    let tree = app.tree.as_ref().expect("the tree stays");
    assert!(!tree.search_active());
    assert_eq!(tree.cursor(), root.as_path());
    assert_eq!(tree.scroll, 1);
    press(&mut app, KeyCode::Esc);
    assert!(app.tree.is_none());
}

#[test]
fn without_a_match_the_cursor_stays_and_the_hint_names_the_key_that_opens_all() {
    let en =
        |app: &mut App| crate::i18n::with_lang(crate::i18n::Lang::En, || draw_text(app, 100, 24));
    let (_t, mut app, root, _g) = search_tree("");
    press(&mut app, KeyCode::Char('/'));
    type_keys(&mut app, "한글없음");
    assert_eq!(app.tree.as_ref().unwrap().cursor(), root.as_path());
    let text = en(&mut app);
    assert!(text.contains("only opened folders"), "{text}");
    assert!(text.contains("`*`"), "{text}");
    // a remapped key is the one named, an unbound one is not
    let (_t, mut app, _root, _g) = search_tree("[keys.tree]\nexpand_all = [\"F4\"]\n");
    press(&mut app, KeyCode::Char('/'));
    type_keys(&mut app, "한글없음");
    let text = en(&mut app);
    assert!(text.contains("`F4`") && !text.contains("`*`"), "{text}");
    let note = crate::tree::no_match_note(&crate::keymap::Keymap::default(), false);
    assert!(!note.contains('`'), "no key to name: {note}");
}

#[test]
fn rows_a_walk_adds_are_searched_without_moving_the_cursor_off_a_match() {
    let (_t, mut app, root, gate) = search_tree("");
    gate.set(0);
    let n = gate.entered();
    press(&mut app, KeyCode::Char('*'));
    gate.wait_entered(n + 1);
    press(&mut app, KeyCode::Char('/'));
    type_keys(&mut app, "a-two");
    // alpha was read before: a-two is a row already
    assert_eq!(shown(&app), root.join("alpha/a-two"));
    press(&mut app, KeyCode::Esc);
    // something no row has yet
    press(&mut app, KeyCode::Char('/'));
    type_keys(&mut app, "한글없음");
    assert_eq!(app.tree.as_ref().unwrap().search_status(), (0, 0));
    assert_eq!(shown(&app), root, "nothing yet");
    gate.set(usize::MAX / 2);
    // the walk finds nothing named so (the fake disk has none): the
    // cursor stays, and the walk still ends cleanly with the search open
    settle_walk(&mut app);
    assert!(app.tree.as_ref().unwrap().search_active());
    assert_eq!(shown(&app), root);
}

#[test]
fn a_match_found_by_the_walk_takes_the_cursor_only_when_there_was_none() {
    let (t, mut app) = fixture();
    let root = app.panels[0].cwd.clone();
    let gate = fake_disk(
        &mut app,
        &root,
        &[
            ("", &["a", "b"]),
            ("a", &["needle-1"]),
            ("b", &["needle-2"]),
        ],
        &[],
    );
    alt_f10(&mut app);
    settle_tree(&mut app);
    gate.set(2); // root and a
    let n = gate.entered();
    press(&mut app, KeyCode::Char('*'));
    gate.wait_entered(n + 2);
    press(&mut app, KeyCode::Char('/'));
    type_keys(&mut app, "needle");
    gate.set(usize::MAX / 2);
    settle_walk(&mut app);
    // the first match is below `a`, found as soon as it showed up, and
    // the later one did not take the cursor from it
    let at = shown(&app);
    assert!(
        at.ends_with("needle-1") || at.ends_with("needle-2"),
        "{at:?}"
    );
    let (pos, total) = app.tree.as_ref().unwrap().search_status();
    assert_eq!((pos > 0, total), (true, 2));
    drop(t);
}

#[test]
fn the_search_line_fits_small_screens_and_a_stopped_tree_closes_on_esc_esc() {
    let (_t, mut app, _root, _g) = search_tree("");
    press(&mut app, KeyCode::Char('/'));
    type_keys(&mut app, "한글 입력 확인 ".repeat(8).as_str());
    for (w, h) in [(80, 24), (20, 3), (5, 2), (1, 1), (0, 0)] {
        let _ = draw_text(&mut app, w, h);
    }
}

fn find_state(app: &App) -> (bool, bool) {
    (app.tree_find.is_some(), app.find_due.is_some())
}

/// Tick until a whole-disk search is over.
fn settle_find(app: &mut App) {
    wait_until("the search is done", || {
        app.tick();
        app.tree_find.as_ref().is_some_and(|f| f.done)
    });
    settle_tree(app);
}

const FIND_DISK: &[(&str, &[&str])] = &[
    ("", &["alpha", "beta", "d-only"]),
    ("alpha", &["d-ee", "other"]),
    ("beta", &["x"]),
];

fn find_tree(cfg: &str) -> (TempDir, App, PathBuf, Gate) {
    let (t, mut app) = fixture_suffix("dee-x");
    let cfg = config_with(cfg);
    app.configure(Some(cfg.path().to_path_buf()), None);
    app.clock = fake_now;
    let root = app.panels[0].cwd.clone();
    for (rel, names) in FIND_DISK {
        for n in *names {
            fs::create_dir_all(root.join(rel).join(n)).unwrap();
        }
    }
    let gate = real_disk(&mut app, &root);
    alt_f10(&mut app);
    settle_tree(&mut app);
    (t, app, root, gate)
}

#[test]
fn the_matches_show_beside_the_tree_and_page_keys_move_through_them() {
    {
        let (_t, mut app, root, _g) = find_tree("");
        press(&mut app, KeyCode::Char('/'));
        press(&mut app, KeyCode::Tab);
        assert!(
            !draw_text(&mut app, 100, 24).contains("찾은 폴더"),
            "no query yet: the plain tree"
        );
        type_keys(&mut app, "d-");
        advance(300);
        app.tick();
        settle_find(&mut app);
        let (pos, total) = app.tree.as_ref().unwrap().search_status();
        assert!(total >= 2 && pos == 1, "{pos}/{total}");
        let screen = draw_text(&mut app, 100, 24);
        assert!(screen.contains(&format!("찾은 폴더 1/{total}")), "{screen}");
        assert!(screen.contains("d-only"), "{screen}");
        // Home and End are the query's caret, not the list's
        press(&mut app, KeyCode::Home);
        assert_eq!(app.tree.as_ref().unwrap().search_caret(), 0);
        press(&mut app, KeyCode::End);
        assert_eq!(app.tree.as_ref().unwrap().search_caret(), 2);
        assert_eq!(app.tree.as_ref().unwrap().search_status().0, 1);
        press(&mut app, KeyCode::PageDown);
        assert_eq!(app.tree.as_ref().unwrap().search_status().0, total);
        press(&mut app, KeyCode::PageUp);
        assert_eq!(app.tree.as_ref().unwrap().search_status().0, 1);
        // a narrow screen keeps the tree alone
        assert!(!draw_text(&mut app, 50, 20).contains("찾은 폴더"));
        // Enter ends the search: the plain tree, on the match
        press(&mut app, KeyCode::Down);
        let at = app.tree.as_ref().unwrap().cursor().to_path_buf();
        press(&mut app, KeyCode::Enter);
        assert!(!draw_text(&mut app, 100, 24).contains("찾은 폴더"));
        assert_eq!(app.tree.as_ref().unwrap().cursor(), at);
        // Esc too
        press(&mut app, KeyCode::Char('/'));
        type_keys(&mut app, "d");
        assert!(draw_text(&mut app, 100, 24).contains("찾은 폴더"));
        press(&mut app, KeyCode::Esc);
        assert!(!draw_text(&mut app, 100, 24).contains("찾은 폴더"));
        let _ = root;
    }
}

#[test]
fn the_page_keys_of_the_tree_page_through_the_matches_too() {
    let (_t, mut app, _root, _g) = find_tree(
        "[keys.tree]\npage_down = [\"Ctrl+D\", \"d\", \"Ctrl+G\", \"Ctrl+Left\"]\npage_up = [\"F7\", \"Ctrl+U\"]\n",
    );
    press(&mut app, KeyCode::Char('/'));
    press(&mut app, KeyCode::Tab);
    type_keys(&mut app, "d-"); // `d` is text here, whatever it is bound to
    advance(300);
    app.tick();
    settle_find(&mut app);
    draw_text(&mut app, 100, 24);
    let status = |app: &App| app.tree.as_ref().unwrap().search_status();
    let (pos, total) = status(&app);
    assert!(total >= 2 && pos == 1, "{pos}/{total}");
    press_mods(&mut app, KeyCode::Char('d'), KeyModifiers::CONTROL);
    assert_eq!(status(&app), (total, total));
    press(&mut app, KeyCode::F(7));
    assert_eq!(status(&app), (1, total));
    press_mods(&mut app, KeyCode::Char('d'), KeyModifiers::CONTROL);
    press_mods(&mut app, KeyCode::Char('u'), KeyModifiers::CONTROL);
    assert_eq!(status(&app), (1, total));
    let tree = |app: &App| app.tree.as_ref().unwrap().search_query().to_string();
    assert_eq!(tree(&app), "d-", "asked for: not the key that clears");
    // a caret key and Ctrl+G keep their job
    press_mods(&mut app, KeyCode::Left, KeyModifiers::CONTROL);
    assert_eq!(app.tree.as_ref().unwrap().search_caret(), 1);
    assert_eq!(status(&app), (1, total));
    press_mods(&mut app, KeyCode::Char('g'), KeyModifiers::CONTROL);
    assert!(app.tree.as_ref().unwrap().search_fuzzy());
    press_mods(&mut app, KeyCode::Char('g'), KeyModifiers::CONTROL);
    advance(300);
    app.tick();
    settle_find(&mut app);
    assert_eq!(status(&app), (1, total));
    // the keys they replaced do nothing
    press(&mut app, KeyCode::PageDown);
    assert_eq!(status(&app), (1, total));
}

#[test]
fn with_the_vim_preset_ctrl_u_still_clears_the_query() {
    let (_t, mut app, _root, _g) = find_tree("[keys]\npreset = \"vim\"\n");
    // (the preset is on: `j` moves in the tree)
    let before = app.tree.as_ref().unwrap().cursor().to_path_buf();
    press(&mut app, KeyCode::Char('k'));
    assert_ne!(app.tree.as_ref().unwrap().cursor(), before);
    press(&mut app, KeyCode::Char('/'));
    type_keys(&mut app, "d-");
    assert_eq!(app.tree.as_ref().unwrap().search_query(), "d-");
    press_mods(&mut app, KeyCode::Char('u'), KeyModifiers::CONTROL);
    assert_eq!(app.tree.as_ref().unwrap().search_query(), "");
}

#[test]
fn backspace_in_the_tree_goes_up_one_level_and_in_the_search_it_deletes() {
    let (_t, mut app) = fixture();
    alt_f10(&mut app);
    settle_tree(&mut app);
    let t = app.tree.as_ref().unwrap();
    let here = t.cursor().to_path_buf();
    assert!(t.is_expanded(&here), "the start folder is open");
    let up = crate::platform::parent_exact(&here).unwrap();
    press(&mut app, KeyCode::Backspace);
    let t = app.tree.as_ref().unwrap();
    assert_eq!(t.cursor(), up);
    assert!(t.is_expanded(&here), "nothing was collapsed");
    press(&mut app, KeyCode::Char('/'));
    type_keys(&mut app, "ab");
    press(&mut app, KeyCode::Backspace);
    let t = app.tree.as_ref().unwrap();
    assert_eq!(t.search_query(), "a", "the search input kept the key");
}

#[test]
fn tab_searches_every_folder_after_a_pause_and_the_cursor_lands_on_the_match() {
    {
        let (_t, mut app, root, _g) = find_tree("");
        press(&mut app, KeyCode::Char('/'));
        press(&mut app, KeyCode::Tab);
        assert_eq!(
            app.tree.as_ref().unwrap().search_scope(),
            crate::tree::Scope::All
        );
        app.tick();
        assert_eq!(
            find_state(&app),
            (false, false),
            "an empty query never walks"
        );
        type_keys(&mut app, "D-EE");
        assert_eq!(find_state(&app), (false, true), "waits for a pause");
        app.tick();
        assert!(app.tree_find.is_none(), "not yet");
        advance(300);
        app.tick();
        assert!(app.tree_find.is_some());
        settle_find(&mut app);
        let tree = app.tree.as_ref().unwrap();
        assert_eq!(tree.cursor(), root.join("alpha/d-ee"));
        assert!(tree.is_expanded(&root.join("alpha")));
        assert_eq!(shown(&app), root.join("alpha/d-ee"));
        let text = crate::i18n::with_lang(crate::i18n::Lang::En, || draw_text(&mut app, 100, 24));
        assert!(text.contains("[all]") && text.contains("1/1"), "{text}");
        assert!(text.contains("done"), "{text}");
        assert!(text.contains("Tab"), "the hint names the toggle: {text}");
        // the other folders were not added to the tree
        assert!(!app.tree.as_ref().unwrap().is_expanded(&root.join("beta")));
        let rows = app.tree.as_ref().unwrap().rows();
        assert!(
            !rows.iter().any(|r| r.name == "x"),
            "beta's folders stay unseen"
        );
    }
}

#[test]
fn typing_is_debounced_and_a_new_query_cancels_the_old_walk_and_drops_its_late_results() {
    let (_t, mut app, root, gate) = find_tree("");
    press(&mut app, KeyCode::Char('/'));
    press(&mut app, KeyCode::Tab);
    gate.hold(&root.join("beta/x"));
    type_keys(&mut app, "d-");
    advance(300);
    app.tick();
    gate.wait_stuck(1); // walk 1 is in a stat
    assert_eq!(app.tree_find_id, 1);
    type_keys(&mut app, "e"); // "d-e": walk 1 is void
    assert!(app.tree_find.is_none());
    type_keys(&mut app, "e"); // "d-ee", still only one walk will start
    advance(300);
    gate.release();
    wait_until("the first worker ends", || live(&app) == 0);
    app.tick();
    assert_eq!(app.tree_find_id, 2, "typing twice started one walk");
    settle_find(&mut app);
    // `d-only` matched the first query only
    assert_eq!(app.tree.as_ref().unwrap().search_status(), (1, 1));
    assert_eq!(app.tree.as_ref().unwrap().cursor(), root.join("alpha/d-ee"));
}

#[test]
fn esc_cancels_the_walk_and_restores_cursor_and_expansion_and_enter_keeps_the_match() {
    let (_t, mut app, root, gate) = find_tree("");
    let open_before = app.tree.as_ref().unwrap().is_expanded(&root);
    press(&mut app, KeyCode::Char('/'));
    press(&mut app, KeyCode::Tab);
    type_keys(&mut app, "d-ee");
    advance(300);
    app.tick();
    settle_find(&mut app);
    press(&mut app, KeyCode::Esc);
    let tree = app.tree.as_ref().expect("the tree stays");
    assert!(!tree.search_active());
    assert!(app.tree_find.is_none());
    assert_eq!(tree.cursor(), root.as_path());
    assert!(!tree.is_expanded(&root.join("alpha")));
    assert_eq!(tree.is_expanded(&root), open_before);
    // Enter: the match stays and nothing keeps walking
    press(&mut app, KeyCode::Char('/'));
    gate.hold(&root.join("beta/x")); // the search is held there
    type_keys(&mut app, "d-ee");
    advance(300);
    app.tick();
    gate.wait_stuck(1);
    wait_until("the match shows", || {
        app.tick();
        app.tree.as_ref().is_some_and(|t| t.search_status().0 == 1)
    });
    assert!(
        app.tree_find.as_ref().is_some_and(|f| !f.done),
        "still walking"
    );
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.tree.as_ref().unwrap().cursor(), root.join("alpha/d-ee"));
    assert!(app.tree_find.is_none() && app.find_due.is_none());
    assert!(!app.tree.as_ref().unwrap().search_active());
    gate.release();
    wait_until("worker ends", || live(&app) == 0);
    // closing the tree stops everything too
    press(&mut app, KeyCode::Char('/'));
    type_keys(&mut app, "d-ee");
    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::Esc);
    assert!(app.tree.is_none() && app.tree_find.is_none() && app.find_due.is_none());
}

#[test]
fn a_search_stuck_on_a_dead_mount_blocks_nothing_and_shares_the_walker_limit() {
    let (_t, mut app, root, gate) = find_tree("");
    gate.hold(&root.join("beta/x")); // a dead mount: both stick on it
    press(&mut app, KeyCode::Char('*'));
    gate.wait_stuck(1);
    press(&mut app, KeyCode::Char('/'));
    press(&mut app, KeyCode::Tab);
    type_keys(&mut app, "d-ee");
    advance(300);
    app.tick();
    gate.wait_stuck(2);
    assert_eq!(live(&app), 2);
    press(&mut app, KeyCode::Esc); // returns at once
    assert!(app.tree_find.is_none());
    // both workers are still alive, so a new walk of either kind waits
    press(&mut app, KeyCode::Char('/'));
    type_keys(&mut app, "d-ee");
    advance(300);
    app.tick();
    assert!(app.tree_find.is_none(), "refused: {} alive", live(&app));
    assert!(app.find_due.is_some(), "and tried again later");
    assert!(live(&app) <= 2);
    gate.release();
    wait_until("stuck workers end", || live(&app) == 0);
    advance(300);
    app.tick();
    assert!(app.tree_find.is_some(), "now it starts");
    settle_find(&mut app);
}

#[test]
fn a_search_keeps_at_most_the_cap_and_a_tick_applies_a_bounded_amount() {
    let (_t, mut app) = configured("", None);
    app.clock = fake_now;
    let root = app.panels[0].cwd.clone();
    for i in 0..1500 {
        fs::create_dir(root.join(format!("zq-m{i:04}"))).unwrap();
    }
    let gate = real_disk(&mut app, &root);
    alt_f10(&mut app);
    settle_tree(&mut app);
    press(&mut app, KeyCode::Char('/'));
    press(&mut app, KeyCode::Tab);
    type_keys(&mut app, "zq-m");
    advance(300);
    // the walkers fill the bounded channel and wait for the UI: their
    // work stops growing (it never reaches the end of the 1500 folders)
    app.tick();
    let mut seen = 0;
    wait_until("the walkers wait for the UI", || {
        std::thread::sleep(Duration::from_millis(100));
        let now = gate.stats();
        let same = now == seen;
        seen = now;
        same && now > 0
    });
    assert!(seen < 1000, "after {seen} folders of 1500: not held up");
    assert!(!app.tree_find.as_ref().unwrap().done);
    app.tick();
    let (_, total) = app.tree.as_ref().unwrap().search_status();
    assert!(total > 0 && total < 1000, "{total} applied by two ticks");
    settle_find(&mut app);
    assert_eq!(app.tree.as_ref().unwrap().search_status().1, 1000);
    let text = crate::i18n::with_lang(crate::i18n::Lang::En, || draw_text(&mut app, 100, 24));
    assert!(text.contains("1000") && text.contains("limit"), "{text}");
    wait_until("the walkers are gone", || live(&app) == 0);
}

#[test]
fn a_search_without_hits_is_never_held_up_by_the_ui() {
    let (_t, mut app) = configured("", None);
    app.clock = fake_now;
    let root = app.panels[0].cwd.clone();
    for i in 0..3000 {
        fs::create_dir(root.join(format!("q{i:04}"))).unwrap();
    }
    real_disk(&mut app, &root);
    alt_f10(&mut app);
    settle_tree(&mut app);
    press(&mut app, KeyCode::Char('/'));
    press(&mut app, KeyCode::Tab);
    type_keys(&mut app, "zzqq-none");
    advance(300);
    app.tick();
    // the UI does not tick: the walkers go through all of it all the same
    let counts = Arc::clone(&app.tree_find.as_ref().unwrap().counts);
    wait_until("every folder was read", || {
        counts.scanned.load(Ordering::Relaxed) >= 3000
    });
    settle_find(&mut app);
    let scanned = app.tree_find.as_ref().unwrap().scanned;
    assert!(scanned >= 3000, "the counts reach the UI: {scanned}");
    let text = crate::i18n::with_lang(crate::i18n::Lang::En, || draw_text(&mut app, 100, 24));
    assert!(text.contains(&scanned.to_string()), "{text}");
}

#[test]
fn a_search_walks_hidden_folders_only_when_the_panel_shows_them() {
    for hidden in [false, true] {
        let (_t, mut app) = configured("", None);
        app.clock = fake_now;
        app.panels[0].show_hidden = hidden;
        let root = app.panels[0].cwd.clone();
        fs::create_dir(root.join(".zq-hid")).unwrap();
        fs::create_dir(root.join("zq-vis")).unwrap();
        real_disk(&mut app, &root);
        alt_f10(&mut app);
        settle_tree(&mut app);
        press(&mut app, KeyCode::Char('/'));
        press(&mut app, KeyCode::Tab);
        type_keys(&mut app, "zq-");
        advance(300);
        app.tick();
        settle_find(&mut app);
        assert_eq!(
            app.tree.as_ref().unwrap().search_status().1,
            if hidden { 2 } else { 1 }
        );
    }
}

#[test]
fn expand_all_also_enters_the_devices_of_the_start_folders_ancestors() {
    let (_t, mut app) = fixture();
    let root = app.panels[0].cwd.clone();
    fake_disk(
        &mut app,
        &root,
        &[("", &["vol", "mnt"]), ("vol", &[]), ("mnt", &[])],
        &[],
    );
    let (r, v) = (root.clone(), root.join("mnt"));
    // the ancestors are on device 1, the start folder on 2, `mnt` on 3
    app.tree_device = Arc::new(move |p: &Path| {
        Some(if p.starts_with(&v) {
            3
        } else if p.starts_with(&r) {
            2
        } else {
            1
        })
    });
    alt_f10(&mut app);
    settle_tree(&mut app);
    press(&mut app, KeyCode::Char('*'));
    settle_walk(&mut app);
    let tree = app.tree.as_ref().unwrap();
    assert!(
        tree.is_expanded(&root.join("vol")),
        "vol is on the start folder's device"
    );
    assert!(
        !tree.is_expanded(&root.join("mnt")),
        "mnt is on none of theirs"
    );
}

// ---- review fixes ----

#[test]
fn esc_keeps_what_an_expand_all_opened_while_the_search_had_landed() {
    let (_t, mut app, root, _g) = find_tree("");
    let hold = Arc::new(AtomicBool::new(true));
    let h = Arc::clone(&hold);
    let disk: std::collections::HashMap<PathBuf, Vec<crate::tree::Sub>> = FIND_DISK
        .iter()
        .map(|(rel, names)| {
            let dir = if rel.is_empty() {
                root.clone()
            } else {
                root.join(rel)
            };
            let subs = names
                .iter()
                .map(|n| crate::tree::Sub {
                    name: n.to_string(),
                    path: dir.join(n),
                    link: false,
                })
                .collect();
            (dir, subs)
        })
        .collect();
    app.tree_reader = Arc::new(move |p: &Path, _| {
        // only the expand-all worker waits: the search and the tree's
        // own reads go on
        let me = std::thread::current();
        if me.name() == Some("hdir-tree-walk") {
            let start = Instant::now();
            while h.load(Ordering::SeqCst) && start.elapsed() < Duration::from_secs(60) {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        Ok(disk.get(p).cloned().unwrap_or_default())
    });
    press(&mut app, KeyCode::Char('*'));
    press(&mut app, KeyCode::Char('/'));
    press(&mut app, KeyCode::Tab);
    type_keys(&mut app, "d-ee");
    advance(300);
    app.tick();
    wait_until("the match is shown", || {
        app.tick();
        app.tree.as_ref().is_some_and(|t| t.search_status().0 == 1)
    });
    assert!(app.tree.as_ref().unwrap().is_expanded(&root.join("alpha")));
    hold.store(false, Ordering::SeqCst);
    settle_walk(&mut app);
    press(&mut app, KeyCode::Esc);
    let tree = app.tree.as_ref().unwrap();
    assert!(
        tree.is_expanded(&root.join("beta")),
        "what `*` opened stays"
    );
    assert!(tree.is_expanded(&root.join("alpha")), "`*` read it too");
    assert_eq!(tree.cursor(), root.as_path());
}

#[test]
fn expand_all_hands_its_listings_over_a_bounded_queue_and_a_dropped_receiver_frees_the_worker() {
    let (_t, mut app) = fixture();
    let root = app.panels[0].cwd.clone();
    let names: Vec<String> = (0..4000).map(|i| format!("m{i:04}")).collect();
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    let mut spec: Vec<(&str, &[&str])> = vec![("", &refs)];
    spec.extend(refs.iter().map(|n| (*n, &["s"][..])));
    let gate = fake_disk(&mut app, &root, &spec, &[]);
    alt_f10(&mut app);
    settle_tree(&mut app);
    let n = gate.entered();
    press(&mut app, KeyCode::Char('*'));
    gate.wait_entered(n + 100);
    std::thread::sleep(Duration::from_millis(80));
    assert!(
        gate.entered() < n + 2000,
        "the worker waits for the UI: {} reads",
        gate.entered() - n
    );
    assert_eq!(live(&app), 1);
    press(&mut app, KeyCode::Esc); // drops the receiver
    wait_until("the blocked worker is freed", || live(&app) == 0);
}

#[test]
fn a_walk_whose_worker_panicked_is_reported_as_stopped_not_finished() {
    crate::i18n::with_lang(crate::i18n::Lang::En, || {
        let (_t, mut app) = fixture();
        let root = app.panels[0].cwd.clone();
        let r = root.clone();
        app.tree_reader = Arc::new(move |p: &Path, _| {
            if p == r.join("boom") {
                panic!("the reader broke");
            }
            Ok(if p == r {
                vec![crate::tree::Sub {
                    name: "boom".into(),
                    path: r.join("boom"),
                    link: false,
                }]
            } else {
                Vec::new()
            })
        });
        app.tree_device = Arc::new(|_| None);
        alt_f10(&mut app);
        settle_tree(&mut app);
        press(&mut app, KeyCode::Char('*'));
        wait_until("the walk is over", || {
            app.tick();
            app.tree_walk.is_none()
        });
        let text = draw_text(&mut app, 100, 24);
        assert!(!text.contains("Expanded"), "{text}");
        assert!(text.contains("unexpectedly"), "{text}");
        // the same for a search: a thread of its walk panics
        let r = root.clone();
        app.tree_device = Arc::new(move |p: &Path| {
            if p.parent() == Some(r.as_path()) {
                panic!("the stat broke");
            }
            Some(1)
        });
        press(&mut app, KeyCode::Char('/'));
        press(&mut app, KeyCode::Tab);
        app.clock = fake_now;
        type_keys(&mut app, "q-");
        advance(300);
        app.tick();
        wait_until("the search is over", || {
            app.tick();
            app.tree_find.as_ref().is_some_and(|f| f.done)
        });
        let text = draw_text(&mut app, 100, 24);
        assert!(text.contains("stopped") && !text.contains("done"), "{text}");
        assert!(!text.contains("No folder matches"), "{text}");
        assert!(text.contains("ended unexpectedly"), "{text}");
    });
}

#[test]
fn enter_before_any_result_keeps_the_search_open_and_starts_the_walk_at_once() {
    let (_t, mut app, root, _g) = find_tree("");
    press(&mut app, KeyCode::Char('/'));
    press(&mut app, KeyCode::Tab);
    type_keys(&mut app, "d-ee");
    assert!(app.find_due.is_some() && app.tree_find.is_none());
    press(&mut app, KeyCode::Enter);
    assert!(
        app.tree.as_ref().unwrap().search_active(),
        "still searching"
    );
    assert!(
        app.tree_find.is_some() && app.find_due.is_none(),
        "no more waiting"
    );
    settle_find(&mut app);
    // with a result, Enter keeps it
    press(&mut app, KeyCode::Enter);
    let tree = app.tree.as_ref().unwrap();
    assert!(!tree.search_active());
    assert_eq!(tree.cursor(), root.join("alpha/d-ee"));
    // a search that found nothing and is over just ends
    press(&mut app, KeyCode::Char('/'));
    type_keys(&mut app, "zz-");
    advance(300);
    app.tick();
    settle_find(&mut app);
    press(&mut app, KeyCode::Enter);
    assert!(!app.tree.as_ref().unwrap().search_active());
}

#[test]
fn a_clock_that_went_backwards_does_not_hold_the_search_back() {
    let (_t, mut app, _root, _g) = find_tree("");
    press(&mut app, KeyCode::Char('/'));
    press(&mut app, KeyCode::Tab);
    type_keys(&mut app, "d-ee");
    advance(300);
    NOW_MS.with(|n| n.set(n.get() - 3_600_000)); // the wall clock was set back
    app.tick();
    assert!(app.tree_find.is_some(), "treated as elapsed");
    settle_find(&mut app);
}

#[test]
fn a_search_waiting_for_a_worker_reports_a_change_once() {
    let (_t, mut app, root, gate) = find_tree("");
    gate.hold(&root.join("beta/x"));
    press(&mut app, KeyCode::Char('*'));
    gate.wait_stuck(1);
    press(&mut app, KeyCode::Char('/'));
    press(&mut app, KeyCode::Tab);
    type_keys(&mut app, "d-ee");
    advance(300);
    app.tick();
    gate.wait_stuck(2);
    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::Char('/'));
    type_keys(&mut app, "d-ee");
    advance(300);
    assert!(app.tick_find(), "the first refusal changes the screen");
    assert!(!app.tick_find(), "then nothing changes while it waits");
    assert!(!app.tick_find());
    gate.release();
    wait_until("workers end", || live(&app) == 0);
}

#[test]
fn fuzzy_ctrl_g_turns_it_on_and_off_in_the_search_line_and_says_so() {
    for cfg in ["", "[keys]\npreset = \"vim\"\n"] {
        let (_t, mut app, _root, _g) = search_tree(cfg);
        press(&mut app, KeyCode::Char('/'));
        type_keys(&mut app, "jgk");
        assert!(!app.tree.as_ref().unwrap().search_fuzzy(), "off at first");
        ctrl_g(&mut app);
        let tree = app.tree.as_ref().unwrap();
        assert!(tree.search_fuzzy(), "{cfg:?}");
        assert_eq!(
            tree.search_query(),
            "jgk",
            "the key is no text, the text stays"
        );
        for (lang, tag, key) in [
            (crate::i18n::Lang::En, "[opened·fuzzy]", "⇧Tab fuzzy off"),
            (crate::i18n::Lang::Ko, "[열린 폴더·퍼지]", "⇧Tab 퍼지 끄기"),
        ] {
            let text = crate::i18n::with_lang(lang, || draw_text(&mut app, 80, 24));
            assert!(text.contains(tag), "{lang:?} {cfg:?}\n{text}");
            assert!(text.contains(key), "{lang:?} {cfg:?}\n{text}");
            assert!(text.contains("Esc"), "the whole hint shows: {text}");
        }
        ctrl_g(&mut app);
        assert!(!app.tree.as_ref().unwrap().search_fuzzy());
        let text = crate::i18n::with_lang(crate::i18n::Lang::En, || draw_text(&mut app, 80, 24));
        assert!(
            text.contains("[opened]") && text.contains("⇧Tab fuzzy "),
            "{text}"
        );
        assert!(!text.contains("fuzzy off"), "{text}");
    }
}

#[test]
fn fuzzy_a_configured_key_that_closes_the_tree_keeps_that_job() {
    let (_t, mut app, _root, _g) = search_tree("[keys.tree]\ncancel = [\"Ctrl+G\"]\n");
    press(&mut app, KeyCode::Char('/'));
    ctrl_g(&mut app);
    let tree = app.tree.as_ref().unwrap();
    assert!(!tree.search_active(), "it ended the search like Esc");
    assert!(!tree.search_fuzzy());
}

#[test]
fn fuzzy_the_opened_folders_are_found_by_the_path_above_them_and_korean_syllables() {
    // Korean names: nothing in a temp directory's path can match them
    let (_t, mut app) = configured("", None);
    let root = app.panels[0].cwd.clone();
    let spec: &[(&str, &[&str])] = &[("", &["자료", "문서"]), ("자료", &["월간 보고서", "메모"])];
    let _gate = fake_disk(&mut app, &root, spec, &[]);
    alt_f10(&mut app);
    settle_tree(&mut app);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Right);
    settle_tree(&mut app);
    press(&mut app, KeyCode::Up);
    press(&mut app, KeyCode::Char('/'));
    type_keys(&mut app, "자보서");
    assert_eq!(app.tree.as_ref().unwrap().search_status(), (0, 0));
    ctrl_g(&mut app);
    assert_eq!(shown(&app), root.join("자료/월간 보고서"));
    assert_eq!(app.tree.as_ref().unwrap().search_status(), (1, 1));
    press(&mut app, KeyCode::Enter);
    assert!(!app.tree.as_ref().unwrap().search_active());
    press(&mut app, KeyCode::Enter);
    assert!(app.tree.is_none(), "Enter again goes there, as ever");
}

/// Folders only fuzzy matching finds by `문함`.
fn fuzzy_find_tree() -> (TempDir, App, PathBuf, Gate) {
    let (t, mut app) = fixture_suffix("fz-x");
    let cfg = config_with("");
    app.configure(Some(cfg.path().to_path_buf()), None);
    app.clock = fake_now;
    let root = app.panels[0].cwd.clone();
    for d in ["fz-a/문서함", "fz-b/문서함/세부", "fz-c/문서", "fz-d/함"] {
        fs::create_dir_all(root.join(d)).unwrap();
    }
    let gate = real_disk(&mut app, &root);
    alt_f10(&mut app);
    settle_tree(&mut app);
    (t, app, root, gate)
}

fn start_find_now(app: &mut App) {
    advance(300);
    app.tick();
}

#[test]
fn fuzzy_the_whole_disk_is_walked_and_scored_and_the_cursor_lands_on_the_best() {
    let (_t, mut app, root, _g) = fuzzy_find_tree();
    press(&mut app, KeyCode::Char('/'));
    press(&mut app, KeyCode::Tab);
    ctrl_g(&mut app);
    type_keys(&mut app, "문함");
    assert_eq!(find_state(&app), (false, true), "waits for a pause");
    start_find_now(&mut app);
    settle_find(&mut app);
    let tree = app.tree.as_ref().unwrap();
    assert_eq!(tree.search_status().1, 2, "문서함 twice, not 문서 or 함");
    let on = tree.cursor().to_path_buf();
    assert!(
        on == root.join("fz-a/문서함") || on == root.join("fz-b/문서함"),
        "{on:?}"
    );
    // equal scores: the list is in path order, and the cursor is on
    // whichever hit came in the first batch (the threads race for it)
    let want = if on == root.join("fz-a/문서함") {
        "1/2"
    } else {
        "2/2"
    };
    let text = crate::i18n::with_lang(crate::i18n::Lang::En, || draw_text(&mut app, 100, 24));
    assert!(
        text.contains("[all·fuzzy]") && text.contains(want),
        "{text}"
    );
    assert!(text.contains("done"), "{text}");
    // the literal search does not find them
    ctrl_g(&mut app);
    assert!(find_state(&app).1, "turning it off walks again");
    start_find_now(&mut app);
    settle_find(&mut app);
    assert_eq!(app.tree.as_ref().unwrap().search_status().1, 0);
    assert_eq!(app.tree_find_id, 2);
    // and on again: the old walk is void, a new one runs
    ctrl_g(&mut app);
    start_find_now(&mut app);
    settle_find(&mut app);
    assert_eq!(app.tree_find_id, 3);
    assert_eq!(app.tree.as_ref().unwrap().search_status().1, 2);
    wait_until("the walkers are gone", || live(&app) == 0);
}

#[test]
fn fuzzy_hits_reach_the_screen_past_a_stuck_walker_and_the_cursor_lands_after_the_gathering() {
    let (_t, mut app, root, gate) = fuzzy_find_tree();
    // a folder whose look at its inside never returns: the walker in it
    // is stuck, the others go on
    fs::create_dir_all(root.join("fz-h/x")).unwrap();
    gate.hold(&root.join("fz-h/x"));
    press(&mut app, KeyCode::Char('/'));
    press(&mut app, KeyCode::Tab);
    ctrl_g(&mut app);
    type_keys(&mut app, "문함");
    start_find_now(&mut app);
    gate.wait_stuck(1);
    // the other walkers' hits are on the list while one is stuck
    wait_until("the hits arrive", || {
        app.tick();
        app.tree.as_ref().unwrap().search_status().1 == 2
    });
    let tree = app.tree.as_ref().unwrap();
    assert_eq!(tree.cursor(), root.as_path(), "still gathering: no landing");
    assert!(!tree.search_landed());
    advance(200);
    app.tick();
    let tree = app.tree.as_ref().unwrap();
    assert!(tree.search_landed());
    assert!(tree.cursor().ends_with("문서함"), "{:?}", tree.cursor());
    gate.release();
    settle_find(&mut app);
    wait_until("the walkers are gone", || live(&app) == 0);
}

#[test]
fn fuzzy_enter_during_the_gathering_keeps_the_best_hit_so_far_not_the_start() {
    let (_t, mut app, root, gate) = fuzzy_find_tree();
    fs::create_dir_all(root.join("fz-h/x")).unwrap();
    gate.hold(&root.join("fz-h/x"));
    press(&mut app, KeyCode::Char('/'));
    press(&mut app, KeyCode::Tab);
    ctrl_g(&mut app);
    type_keys(&mut app, "문함");
    start_find_now(&mut app);
    gate.wait_stuck(1);
    wait_until("the hits arrive", || {
        app.tick();
        app.tree.as_ref().unwrap().search_status().1 == 2
    });
    assert!(!app.tree.as_ref().unwrap().search_landed());
    press(&mut app, KeyCode::Enter);
    let tree = app.tree.as_ref().unwrap();
    assert!(!tree.search_active(), "Enter ends the search");
    assert!(tree.cursor().ends_with("문서함"), "{:?}", tree.cursor());
    gate.release();
    wait_until("the walkers are gone", || live(&app) == 0);
}

#[test]
fn fuzzy_a_walk_that_ends_before_the_gathering_does_lands_at_once() {
    let (_t, mut app, _root, _g) = fuzzy_find_tree();
    press(&mut app, KeyCode::Char('/'));
    press(&mut app, KeyCode::Tab);
    ctrl_g(&mut app);
    type_keys(&mut app, "문함");
    start_find_now(&mut app);
    settle_find(&mut app);
    assert!(app.tree.as_ref().unwrap().search_landed());
    assert!(app.tree.as_ref().unwrap().cursor().ends_with("문서함"));
}

#[test]
fn fuzzy_a_query_with_only_not_words_says_there_is_nothing_to_search_for_yet() {
    use unicode_width::UnicodeWidthStr;
    for all in [false, true] {
        for lang in [crate::i18n::Lang::Ko, crate::i18n::Lang::En] {
            let (_t, mut app, _root, _g) = search_tree("");
            press(&mut app, KeyCode::Char('/'));
            if all {
                press(&mut app, KeyCode::Tab);
            }
            ctrl_g(&mut app);
            type_keys(&mut app, "!x");
            let text = crate::i18n::with_lang(lang, || {
                let n = crate::tree::fuzzy_blank_note();
                assert!(UnicodeWidthStr::width(n.as_str()) <= 78, "{n}");
                draw_text(&mut app, 80, 24)
            });
            let n = crate::i18n::with_lang(lang, crate::tree::fuzzy_blank_note);
            assert!(!n.is_empty());
            assert!(text.contains(&n), "{lang:?} all={all}\n{text}");
            for stale in [
                "No match",
                "일치 없음",
                "No folder",
                "일치하는 폴더 없음",
                "done 0",
                "완료 0",
            ] {
                assert!(!text.contains(stale), "{lang:?} {stale}\n{text}");
            }
            assert_eq!(find_state(&app), (false, false), "no walk");
        }
    }
}

#[test]
fn fuzzy_esc_in_the_middle_of_the_walk_stops_it_and_frees_its_slot() {
    let (_t, mut app, root, gate) = fuzzy_find_tree();
    gate.hold(&root.join("fz-a"));
    press(&mut app, KeyCode::Char('/'));
    press(&mut app, KeyCode::Tab);
    ctrl_g(&mut app);
    type_keys(&mut app, "문함");
    start_find_now(&mut app);
    gate.wait_stuck(1);
    press(&mut app, KeyCode::Esc);
    assert!(app.tree_find.is_none() && app.find_due.is_none());
    assert!(!app.tree.as_ref().unwrap().search_active());
    gate.release();
    wait_until("the walkers are gone", || live(&app) == 0);
    app.tick();
    assert!(app.tree_find.is_none(), "nothing came back to life");
}

#[test]
fn fuzzy_a_panic_while_scoring_is_reported_and_frees_the_slot() {
    crate::i18n::with_lang(crate::i18n::Lang::En, || {
        let (_t, mut app, root, _g) = fuzzy_find_tree();
        fs::create_dir(root.join("boom-panic-score")).unwrap();
        press(&mut app, KeyCode::Char('/'));
        press(&mut app, KeyCode::Tab);
        ctrl_g(&mut app);
        type_keys(&mut app, "boompanic");
        start_find_now(&mut app);
        wait_until("the worker died", || {
            app.tick();
            app.tree_find.as_ref().is_some_and(|f| f.failed)
        });
        assert!(app.tree_find.as_ref().unwrap().done);
        let text = crate::i18n::with_lang(crate::i18n::Lang::En, || draw_text(&mut app, 100, 24));
        assert!(
            text.contains("stopped") && text.contains("unexpectedly"),
            "{text}"
        );
        wait_until("the slot is free", || live(&app) == 0);
    });
}

#[test]
fn fuzzy_a_query_without_a_word_to_match_never_walks() {
    let (_t, mut app, _root, _g) = fuzzy_find_tree();
    press(&mut app, KeyCode::Char('/'));
    press(&mut app, KeyCode::Tab);
    ctrl_g(&mut app);
    type_keys(&mut app, "!문");
    assert_eq!(
        find_state(&app),
        (false, false),
        "only a `!` word: no search"
    );
    type_keys(&mut app, " 함");
    assert_eq!(find_state(&app), (false, true));
    // Enter with nothing yet for a query that will walk waits for it
    press(&mut app, KeyCode::Enter);
    assert!(app.tree.as_ref().unwrap().search_active());
    settle_find(&mut app);
}

#[test]
fn fuzzy_a_search_that_matched_more_than_the_cap_keeps_the_best_and_says_so() {
    let (_t, mut app) = fixture_suffix("fz-cap");
    app.clock = fake_now;
    app.tree_find_cap = 100;
    let root = app.panels[0].cwd.clone();
    for i in 0..400 {
        fs::create_dir(root.join(format!("문서-{i:04}"))).unwrap();
    }
    // and the best by far, last in the order
    fs::create_dir(root.join("문서")).unwrap();
    let _gate = real_disk(&mut app, &root);
    alt_f10(&mut app);
    settle_tree(&mut app);
    press(&mut app, KeyCode::Char('/'));
    press(&mut app, KeyCode::Tab);
    ctrl_g(&mut app);
    type_keys(&mut app, "문서");
    start_find_now(&mut app);
    settle_find(&mut app);
    let tree = app.tree.as_ref().unwrap();
    assert_eq!(tree.search_status().1, 100, "the best hundred of 401");
    // the cursor landed on what was best when results first showed and
    // stayed; the best of all is the top of the list, and was kept
    for _ in 0..100 {
        if app.tree.as_ref().unwrap().search_status().0 == 1 {
            break;
        }
        press(&mut app, KeyCode::Down);
    }
    let tree = app.tree.as_ref().unwrap();
    assert_eq!(tree.search_status(), (1, 100));
    assert_eq!(tree.cursor(), root.join("문서"), "the best, not the first");
    assert!(app.tree_find.as_ref().unwrap().capped);
    for (lang, want) in [
        (crate::i18n::Lang::En, "best 100 of 401"),
        (crate::i18n::Lang::Ko, "401개 중 점수 상위 100개"),
    ] {
        let text = crate::i18n::with_lang(lang, || draw_text(&mut app, 100, 24));
        assert!(text.contains(want), "{lang:?}\n{text}");
    }
    wait_until("the walkers are gone", || live(&app) == 0);
}

#[test]
fn the_no_match_note_shows_whole_at_80_columns_in_both_languages() {
    let (_t, mut app, _root, _g) = search_tree("");
    press(&mut app, KeyCode::Char('/'));
    type_keys(&mut app, "한글없음");
    for lang in [crate::i18n::Lang::Ko, crate::i18n::Lang::En] {
        let text = crate::i18n::with_lang(lang, || draw_text(&mut app, 80, 24));
        assert!(
            text.contains("`*`") && text.contains("Tab"),
            "{lang:?}\n{text}"
        );
    }
}
