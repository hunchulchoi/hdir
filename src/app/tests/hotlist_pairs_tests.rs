//! HDIR-161: left + right folder pairs in the hotlist.

use super::*;

#[test]
fn p_in_the_list_adds_the_current_pair_and_saves_it() {
    let (_t, cfg, mut app, l, r) = pair_app();
    press(&mut app, KeyCode::F(11));
    press(&mut app, KeyCode::Char('p'));
    assert_eq!(app.favorites.entries(), [HotEntry::pair(&l, &r, None)]);
    assert!(
        app.status.as_deref().unwrap().contains("추가"),
        "{:?}",
        app.status
    );
    assert_eq!(saved(&mut app, &cfg), app.favorites);
    // the same pair twice: said, not added
    press(&mut app, KeyCode::F(11));
    press(&mut app, KeyCode::Char('p'));
    assert!(app.status.as_deref().unwrap().contains("이미"));
    assert_eq!(app.favorites.len(), 1);
    // the plain add is another thing: a pair does not block the folder
    press(&mut app, KeyCode::F(11));
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.favorites.len(), 2);
    // swapped sides are another pair (the sides are left and right, not
    // active and other)
    app.go_local_dir(0, r.clone());
    app.go_local_dir(1, l.clone());
    settle(&mut app);
    press(&mut app, KeyCode::F(11));
    press(&mut app, KeyCode::Char('p'));
    assert_eq!(app.favorites.len(), 3);
}

#[test]
fn shift_p_asks_for_a_label_first() {
    let (_t, cfg, mut app, l, r) = pair_app();
    press(&mut app, KeyCode::F(11));
    shift(&mut app, KeyCode::Char('P'));
    assert!(app.menu.is_none());
    assert!(matches!(
        &app.dialog,
        Some((Dialog::Input { .. }, PendingAction::FavoritePairAdd { left, right, .. }))
            if *left == l && *right == r
    ));
    assert!(app.favorites.is_empty(), "nothing before the answer");
    type_str(&mut app, "웹 \"작업\"");
    press(&mut app, KeyCode::Enter);
    assert_eq!(
        app.favorites.entries(),
        [HotEntry::pair(&l, &r, Some("웹 \"작업\""))]
    );
    assert!(app.menu.is_some(), "back on the list");
    assert_eq!(app.menu.as_ref().unwrap().menu.cursor, 1, "on the new row");
    assert_eq!(saved(&mut app, &cfg), app.favorites);
    // the pair is there now: said before any question
    press(&mut app, KeyCode::Char('P'));
    assert!(app.dialog.is_none(), "already there: said before asking");
    assert!(app.status.as_deref().unwrap().contains("이미"));
}

#[test]
fn a_pair_is_refused_when_a_side_is_not_a_plain_local_folder() {
    let (_t, _cfg, mut app, _l, _r) = pair_app();
    app.trash_views[1] = Some(TrashView::new(app.panels[1].cwd.clone()));
    press(&mut app, KeyCode::F(11));
    press(&mut app, KeyCode::Char('p'));
    assert!(app.favorites.is_empty());
    assert!(
        app.status
            .as_deref()
            .unwrap()
            .contains("아직 지원하지 않음"),
        "{:?}",
        app.status
    );
    press(&mut app, KeyCode::F(11));
    press(&mut app, KeyCode::Char('P'));
    assert!(app.dialog.is_none() && app.favorites.is_empty());
}

#[test]
fn the_list_tells_pairs_from_folders() {
    let (_t, mut app) = fixture();
    app.favorites = Hotlist::from_entries(vec![
        HotEntry::dir("/srv/web", None),
        HotEntry::pair("/srv/a", "/srv/b", None),
        HotEntry::pair("/srv/c", "/srv/d", Some("작업\n쌍")),
    ]);
    press(&mut app, KeyCode::F(11));
    let m = &app.menu.as_ref().unwrap().menu;
    assert_eq!(m.items[1], "1 /srv/web");
    assert_eq!(m.items[2], "2 /srv/a ⇄ /srv/b");
    assert_eq!(m.items[3], "3 ⇄ 작업 쌍");
    assert_eq!(m.notes[3], "/srv/c ⇄ /srv/d");
    // long sides are cut at the front so that both stay visible
    let long = format!("/very/long/{}/left", "x".repeat(80));
    app.favorites = Hotlist::from_entries(vec![HotEntry::pair(&long, "/r/ight\n", None)]);
    app.open_favorites(0);
    let item = &app.menu.as_ref().unwrap().menu.items[1];
    assert!(
        item.contains("…") && item.contains("left ⇄ /r/ight "),
        "{item}"
    );
    assert!(!item.contains('\n'));
    assert!(
        unicode_width::UnicodeWidthStr::width(item.as_str()) < 80,
        "{item}"
    );
}

#[test]
fn the_list_with_a_pair_looks_like_this() {
    let (_t, mut app) = fixture();
    app.favorites = Hotlist::from_entries(vec![
        HotEntry::dir("/srv/web", None),
        HotEntry::pair("/srv/a", "/srv/b", None),
        HotEntry::pair("/srv/c", "/srv/d", Some("작업")),
    ]);
    crate::i18n::with_lang(crate::i18n::Lang::En, || {
        app.open_favorites(2);
        let text = draw_text(&mut app, 60, 14);
        for want in [
            "│ + Add current folder",
            "│ 1 /srv/web",
            "│ 2 /srv/a ⇄ /srv/b",
            "│ 3 ⇄ 작업  /srv/c ⇄ /srv/d",
        ] {
            assert!(text.contains(want), "{want}\n{text}");
        }
    });
}

#[test]
fn choosing_a_pair_moves_both_panels_and_keeps_the_active_side() {
    let (_t, _cfg, mut app, l, r) = pair_app();
    let root = app.panels[0].cwd.parent().unwrap().to_path_buf();
    app.favorites = Hotlist::from_entries(vec![HotEntry::pair(&l, &r, None)]);
    // both panels somewhere else, the right one active
    app.go_local_dir(0, root.clone());
    app.go_local_dir(1, root.join("adir"));
    settle(&mut app);
    app.active = 1;
    press(&mut app, KeyCode::F(11));
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    assert!(app.menu.is_none());
    settle_pair(&mut app);
    assert_eq!(
        (app.panels[0].cwd.clone(), app.panels[1].cwd.clone()),
        (l.clone(), r.clone())
    );
    assert_eq!(app.active, 1, "the active side stays");
    // both visits are in the history
    press(&mut app, KeyCode::F(12));
    let items = menu_items(&app);
    assert!(
        items.iter().any(|i| i.ends_with("a dir"))
            && items.iter().any(|i| i.ends_with("한글 it's")),
        "{items:?}"
    );
}

#[test]
fn a_pair_has_a_quick_number_and_a_hotlist_key() {
    let (_t, _cfg, mut app, l, r) = pair_app();
    let root = app.panels[0].cwd.parent().unwrap().to_path_buf();
    app.favorites = Hotlist::from_entries(vec![
        HotEntry::dir(root.join("adir"), None),
        HotEntry::Separator,
        HotEntry::pair(&l, &r, None),
    ]);
    let start = |app: &mut App| {
        app.go_local_dir(0, root.clone());
        app.go_local_dir(1, root.clone());
        settle(app);
    };
    start(&mut app);
    press(&mut app, KeyCode::F(11));
    press(&mut app, KeyCode::Char('2'));
    settle_pair(&mut app);
    assert_eq!((&app.panels[0].cwd, &app.panels[1].cwd), (&l, &r));
    start(&mut app);
    app.panel_action(Action::Hotlist2);
    settle_pair(&mut app);
    assert_eq!((&app.panels[0].cwd, &app.panels[1].cwd), (&l, &r));
}

#[test]
fn a_pair_with_a_missing_folder_moves_neither_panel() {
    for gone_left in [true, false] {
        let (_t, _cfg, mut app, l, r) = pair_app();
        let root = app.panels[0].cwd.parent().unwrap().to_path_buf();
        app.favorites = Hotlist::from_entries(vec![HotEntry::pair(&l, &r, None)]);
        app.go_local_dir(0, root.clone());
        app.go_local_dir(1, root.join("bdir"));
        settle(&mut app);
        fs::remove_dir(if gone_left { &l } else { &r }).unwrap();
        press(&mut app, KeyCode::F(11));
        press(&mut app, KeyCode::Char('1'));
        settle_pair(&mut app);
        assert_eq!(app.panels[0].cwd, root, "left stays");
        assert_eq!(app.panels[1].cwd, root.join("bdir"), "right stays");
        let said = app.status.clone().unwrap();
        assert!(said.contains("열 수 없음"), "{said}");
        let shown = ui::tilde_path(if gone_left { &l } else { &r });
        assert!(said.contains(&shown), "names the folder: {said}");
        assert_eq!(app.favorites.len(), 1, "the entry stays");
    }
}

#[test]
fn the_pair_check_runs_off_the_ui_thread_and_only_the_latest_counts() {
    let (_t, _cfg, mut app, l, r) = pair_app();
    let root = app.panels[0].cwd.parent().unwrap().to_path_buf();
    app.favorites = Hotlist::from_entries(vec![HotEntry::pair(&l, &r, None)]);
    app.go_local_dir(0, root.clone());
    app.go_local_dir(1, root.clone());
    settle(&mut app);
    let gate = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
    let g = Arc::clone(&gate);
    app.cd_wait = Duration::ZERO;
    app.place_check = Arc::new(move |_| {
        let open = g.0.lock().unwrap();
        drop(g.1.wait_timeout_while(open, Duration::from_secs(60), |o| !*o));
        true
    });
    app.go_to_entry(app.favorites.entries()[0].clone());
    assert_eq!(app.panels[0].cwd, root, "not decided on the UI thread");
    assert!(app.pair_wanted.is_some());
    *gate.0.lock().unwrap() = true;
    gate.1.notify_all();
    settle_pair(&mut app);
    assert_eq!(app.panels[0].cwd, l);
    assert_eq!(app.panels[1].cwd, r);
}

#[test]
fn labels_move_and_delete_work_on_pairs_too() {
    let (_t, cfg, mut app, l, r) = pair_app();
    app.favorites = Hotlist::from_entries(vec![
        HotEntry::dir(&l, None),
        HotEntry::pair(&l, &r, None),
        HotEntry::pair(&r, &l, Some("뒤집음")),
    ]);
    press(&mut app, KeyCode::F(11));
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::F(2));
    assert!(matches!(
        &app.dialog,
        Some((Dialog::Input { .. }, PendingAction::FavoriteLabel { .. }))
    ));
    type_str(&mut app, "쌍");
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.favorites.entries()[1].label(), Some("쌍"));
    assert_eq!(
        app.favorites.entries()[2],
        HotEntry::pair(&r, &l, Some("뒤집음")),
        "the other pair is not touched"
    );
    assert_eq!(app.menu.as_ref().unwrap().menu.cursor, 2);
    shift(&mut app, KeyCode::Up);
    assert_eq!(
        app.favorites.entries()[0].pair_paths(),
        Some((l.as_path(), r.as_path()))
    );
    press(&mut app, KeyCode::Char('-'));
    assert!(app.favorites.entries()[1].is_separator());
    assert_eq!(saved(&mut app, &cfg), app.favorites);
    press(&mut app, KeyCode::Up);
    press(&mut app, KeyCode::Delete);
    assert!(
        app.favorites
            .entries()
            .iter()
            .all(|e| e.pair_paths() != Some((l.as_path(), r.as_path())))
    );
    assert!(app.status.as_deref().unwrap().contains("지움"));
    assert_eq!(saved(&mut app, &cfg), app.favorites);
}

#[test]
fn the_tree_leaves_pairs_out() {
    let (t, mut app) = fixture();
    let root = app.panels[0].cwd.clone();
    app.favorites = Hotlist::from_entries(vec![
        HotEntry::pair(root.join("adir"), root.join("bdir"), None),
        HotEntry::dir(root.join("adir"), None),
    ]);
    tree_inside(&mut app, t.path());
    alt_f10(&mut app);
    settle_tree(&mut app);
    let n = app
        .tree
        .as_ref()
        .unwrap()
        .rows()
        .iter()
        .filter(|r| r.kind == crate::tree::RowKind::Place && r.path == root.join("adir"))
        .count();
    assert_eq!(n, 1, "the folder, not the pair");
}

#[test]
fn the_readme_describes_pairs() {
    let readme = include_str!("../../../README.md");
    for want in ["left = ", "right = ", "add_pair", "add_pair_labeled", "⇄"] {
        assert!(readme.contains(want), "README lacks {want}");
    }
}

/// Both panels in the start folder, `pair_app`'s pair in the list.
fn pair_ready() -> (TempDir, App, PathBuf, PathBuf, PathBuf) {
    let (t, cfg, mut app, l, r) = pair_app();
    let root = app.panels[0].cwd.parent().unwrap().to_path_buf();
    app.favorites = Hotlist::from_entries(vec![HotEntry::pair(&l, &r, None)]);
    app.go_local_dir(0, root.clone());
    app.go_local_dir(1, root.clone());
    settle(&mut app);
    drop(cfg);
    (t, app, root, l, r)
}

#[test]
fn a_pair_is_dropped_when_a_panel_moved_while_it_was_checked() {
    let (_t, mut app, root, _l, _r) = pair_ready();
    let (open, _) = hold_checks(&mut app);
    app.go_to_entry(app.favorites.entries()[0].clone());
    assert!(app.pair_wanted.is_some());
    app.go_local_dir(1, root.join("bdir"));
    settle(&mut app);
    open();
    let start = Instant::now();
    while app.pair_wanted.is_some() {
        assert!(start.elapsed() < Duration::from_secs(30));
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
    settle(&mut app);
    assert_eq!(app.panels[0].cwd, root, "left did not move");
    assert_eq!(app.panels[1].cwd, root.join("bdir"));
}

#[test]
fn choosing_a_folder_cancels_a_pending_pair_and_a_pair_cancels_a_pending_folder() {
    let (_t, mut app, root, _l, _r) = pair_ready();
    let (open, _) = hold_checks(&mut app);
    app.go_to_entry(app.favorites.entries()[0].clone());
    app.go_to_place(root.join("adir"));
    assert!(app.pair_wanted.is_none(), "the later choice wins");
    settle(&mut app);
    open();
    for _ in 0..30 {
        app.tick();
        std::thread::sleep(Duration::from_millis(5));
    }
    settle(&mut app);
    assert_eq!(app.panels[0].cwd, root.join("adir"));
    assert_eq!(app.panels[1].cwd, root, "the pair never landed");
    // and the other way round
    app.place_wanted = Some(PlaceChoice {
        remote: true,
        panel: 0,
        generation: app.connect_gen,
        from: (app.panels[0].cwd.clone(), None),
        dir: root.clone(),
    });
    app.go_to_entry(app.favorites.entries()[0].clone());
    assert!(app.place_wanted.is_none());
}

#[test]
fn only_a_queued_pair_says_it_waits() {
    let (_t, mut app, _root, _l, _r) = pair_ready();
    let (open, started) = hold_checks(&mut app);
    // (none of them grows old meanwhile)
    app.drive_slow_after = Duration::from_secs(600);
    app.go_to_entry(app.favorites.entries()[0].clone());
    assert_ne!(app.status.as_deref(), Some(place_wait_msg()), "started");
    for _ in 1..PLACE_CHECKS {
        app.go_to_entry(app.favorites.entries()[0].clone());
    }
    wait_for("checks start", || {
        started.load(Ordering::SeqCst) >= PLACE_CHECKS
    });
    assert_ne!(app.status.as_deref(), Some(place_wait_msg()));
    // every slot taken: this one queues
    app.go_to_entry(app.favorites.entries()[0].clone());
    assert_eq!(app.status.as_deref(), Some(place_wait_msg()));
    // a late answer for a folder choice that was dropped says nothing
    app.place_tx.send((PathBuf::from("/gone"), true)).unwrap();
    app.tick();
    assert_eq!(app.status.as_deref(), Some(place_wait_msg()));
    open();
    settle_pair(&mut app);
    assert_ne!(app.status.as_deref(), Some(place_wait_msg()));
}

#[test]
fn old_pair_checks_make_room_up_to_a_hard_limit() {
    let (_t, mut app, _root, _l, _r) = pair_ready();
    let (open, started) = hold_checks(&mut app);
    app.drive_slow_after = Duration::from_secs(600);
    let pick = |app: &mut App| app.go_to_entry(app.favorites.entries()[0].clone());
    for _ in 0..=PLACE_CHECKS {
        pick(&mut app);
    }
    app.tick();
    assert_eq!(app.status.as_deref(), Some(place_wait_msg()), "still young");
    app.drive_slow_after = Duration::ZERO;
    app.tick();
    assert_ne!(app.status.as_deref(), Some(place_wait_msg()), "started");
    for _ in 0..PLACE_CHECKS_MAX {
        pick(&mut app);
    }
    wait_for("checks start", || {
        started.load(Ordering::SeqCst) >= PLACE_CHECKS_MAX
    });
    app.tick();
    assert_eq!(app.status.as_deref(), Some(place_wait_msg()), "hard limit");
    assert_eq!(started.load(Ordering::SeqCst), PLACE_CHECKS_MAX);
    open();
    settle_pair(&mut app);
}

#[test]
fn pairs_on_a_dead_mount_stop_at_its_limit() {
    let (_t, mut app, _root, l, _r) = pair_ready();
    let (open, started) = hold_checks(&mut app);
    app.drive_slow_after = Duration::from_secs(600);
    app.drives = vec![crate::drives::Drive {
        name: "dead".into(),
        root: l,
    }];
    for _ in 0..PLACE_CHECKS + 1 {
        app.go_to_entry(app.favorites.entries()[0].clone());
    }
    wait_for("checks start", || started.load(Ordering::SeqCst) >= 2);
    app.tick();
    assert_eq!(app.status.as_deref(), Some(place_wait_msg()));
    assert_eq!(app.pair_running.len(), 2);
    open();
    settle_pair(&mut app);
}

#[test]
fn a_panicking_pair_check_still_answers_and_frees_its_slot() {
    let (_t, mut app, root, _l, _r) = pair_ready();
    app.cd_wait = Duration::ZERO;
    app.place_check = Arc::new(|_| panic!("check blew up"));
    app.go_to_entry(app.favorites.entries()[0].clone());
    settle_pair(&mut app);
    assert!(app.pair_running.is_empty());
    assert_eq!((&app.panels[0].cwd, &app.panels[1].cwd), (&root, &root));
    assert!(app.status.as_deref().unwrap().contains("열 수 없음"));
}

#[test]
fn a_trash_view_opened_while_the_pair_was_checked_drops_it() {
    let (_t, mut app, root, _l, _r) = pair_ready();
    let (open, _) = hold_checks(&mut app);
    app.go_to_entry(app.favorites.entries()[0].clone());
    app.trash_views[0] = Some(TrashView::new(root.clone()));
    open();
    let start = Instant::now();
    while app.pair_wanted.is_some() {
        assert!(start.elapsed() < Duration::from_secs(30));
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
    settle(&mut app);
    assert_eq!((&app.panels[0].cwd, &app.panels[1].cwd), (&root, &root));
}

#[test]
fn pair_checks_never_pile_up_threads() {
    let (_t, mut app, _root, l, r) = pair_ready();
    let (open, started) = hold_checks(&mut app);
    for _ in 0..PLACE_CHECKS + 3 {
        app.go_to_entry(app.favorites.entries()[0].clone());
    }
    wait_for("checks start", || {
        started.load(Ordering::SeqCst) >= PLACE_CHECKS
    });
    std::thread::sleep(Duration::from_millis(80));
    assert_eq!(started.load(Ordering::SeqCst), PLACE_CHECKS, "capped");
    open();
    settle_pair(&mut app);
    assert_eq!((&app.panels[0].cwd, &app.panels[1].cwd), (&l, &r));
}

#[test]
fn a_pair_with_both_folders_missing_names_both() {
    let (_t, mut app, _root, l, r) = pair_ready();
    fs::remove_dir(&l).unwrap();
    fs::remove_dir(&r).unwrap();
    app.go_to_entry(app.favorites.entries()[0].clone());
    settle_pair(&mut app);
    let said = app.status.clone().unwrap();
    for p in [&l, &r] {
        assert!(said.contains(&ui::tilde_path(p)), "{said}");
    }
}

#[test]
fn a_pair_replaces_an_archive_panel_like_a_normal_jump() {
    let (_t, mut app, root, l, r) = pair_ready();
    let zip = root.join("z.zip");
    archive_app::make_zip(&zip);
    app.go_local_dir(0, root.clone());
    settle(&mut app);
    cursor_to(&mut app, "z.zip");
    press(&mut app, KeyCode::Enter);
    settle(&mut app);
    assert!(app.panels[0].location.is_archive());
    app.active = 1;
    app.go_to_entry(app.favorites.entries()[0].clone());
    settle_pair(&mut app);
    assert!(!app.panels[0].location.is_archive());
    assert_eq!((&app.panels[0].cwd, &app.panels[1].cwd), (&l, &r));
}

#[test]
fn an_add_that_finds_the_pair_already_there_returns_to_the_list() {
    let (_t, _cfg, mut app, l, r) = pair_app();
    press(&mut app, KeyCode::F(11));
    press(&mut app, KeyCode::Char('P'));
    assert!(app.dialog.is_some());
    app.favorites.add_pair(&l, &r, None);
    type_str(&mut app, "x");
    press(&mut app, KeyCode::Enter);
    assert!(app.dialog.is_none());
    assert!(app.menu.is_some(), "the list is back");
    assert!(app.status.as_deref().unwrap().contains("이미"));
}

#[cfg(unix)]
#[test]
fn a_non_utf8_pair_path_is_shown_on_one_line_when_refused() {
    use std::os::unix::ffi::OsStrExt;
    let (_t, _cfg, mut app, _l, _r) = pair_app();
    let bad = PathBuf::from(std::ffi::OsStr::from_bytes(b"/x\n\xff"));
    app.panels[1].cwd = bad;
    press(&mut app, KeyCode::F(11));
    press(&mut app, KeyCode::Char('p'));
    let said = app.status.clone().unwrap();
    assert!(said.contains("UTF-8") && !said.contains('\n'), "{said:?}");
    assert!(app.favorites.is_empty());
}
