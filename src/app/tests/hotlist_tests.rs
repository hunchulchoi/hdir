//! HDIR-96/155: favorites and history.

use super::*;

#[test]
fn f11_adds_the_current_folder_and_keeps_it_for_the_next_run() {
    let (t, mut app) = fixture();
    let cfg = tempfile::tempdir().unwrap();
    app.configure(Some(cfg.path().to_path_buf()), None);
    let root = app.panels[0].cwd.clone();
    press(&mut app, KeyCode::F(11));
    assert_eq!(menu_items(&app), ["+ 현재 폴더 추가"]);
    press(&mut app, KeyCode::Enter);
    assert!(app.menu.is_none());
    assert_eq!(fav_paths(&app), std::slice::from_ref(&root));
    assert!(
        app.status.as_deref().unwrap().contains("즐겨찾기에 추가"),
        "{:?}",
        app.status
    );
    let file = crate::places::favorites_file(cfg.path());
    wait_for("save", || {
        fs::read_to_string(&file).is_ok_and(|t| t.contains("paths"))
    });
    // adding it again says so
    press(&mut app, KeyCode::F(11));
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.favorites.len(), 1);
    assert!(
        app.status.as_deref().unwrap().contains("이미"),
        "{:?}",
        app.status
    );
    // a new run reads them back
    let (_t2, mut again) = fixture();
    again.configure(Some(cfg.path().to_path_buf()), None);
    assert_eq!(fav_paths(&again), [root]);
    drop(t);
}

#[test]
fn quick_favorite_changes_end_with_the_latest_list_on_disk() {
    let (t, mut app) = fixture();
    let cfg = tempfile::tempdir().unwrap();
    app.configure(Some(cfg.path().to_path_buf()), None);
    let mut dirs = Vec::new();
    for i in 0..20 {
        let d = t.path().join(format!("d{i:02}"));
        fs::create_dir(&d).unwrap();
        dirs.push(crate::platform::canonicalize(&d).unwrap());
    }
    for d in &dirs {
        app.panels[0].cwd = d.clone();
        app.add_favorite();
    }
    for i in (0..20).step_by(2) {
        app.open_favorites(0);
        let at = fav_paths(&app).iter().position(|p| *p == dirs[i]).unwrap();
        app.delete_favorite(1 + at);
    }
    app.menu = None;
    let want = app.favorites.clone();
    assert_eq!(want.len(), 10);
    let file = crate::places::favorites_file(cfg.path());
    let on_disk = || crate::places::load_favorites(Some(cfg.path())).0;
    wait_for("latest list saved", || on_disk() == want);
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(on_disk(), want, "an older save never lands last");
    assert!(file.exists());
}

#[test]
fn quitting_right_after_a_change_waits_for_the_save() {
    let (_t, mut app) = fixture();
    let cfg = tempfile::tempdir().unwrap();
    app.configure(Some(cfg.path().to_path_buf()), None);
    app.add_favorite();
    assert!(app.flush_favorites(Duration::from_secs(30)));
    assert_eq!(
        crate::places::load_favorites(Some(cfg.path())).0,
        app.favorites,
        "written by the time flush returns"
    );
    assert!(app.flush_favorites(Duration::ZERO), "nothing pending");
}

#[test]
fn a_favorite_takes_the_active_panel_there_and_can_be_deleted() {
    let (t, mut app) = fixture();
    let target = t.path().join("한글 폴더 a");
    fs::create_dir(&target).unwrap();
    let target = crate::platform::canonicalize(&target).unwrap();
    app.favorites = hot(vec![target.clone(), t.path().join("gone")]);
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::F(11));
    let items = menu_items(&app);
    assert_eq!(items.len(), 3, "{items:?}");
    assert!(items[1].contains("한글 폴더 a"), "{items:?}");
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    settle(&mut app);
    assert_eq!(app.panels[1].cwd, target, "the active (right) panel moved");
    // a missing favorite: a message, the folder stays
    press(&mut app, KeyCode::F(11));
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    settle(&mut app);
    assert_eq!(app.panels[1].cwd, target);
    assert!(app.panels[1].error.is_some() || app.status.is_some());
    // Delete removes the entry under the cursor and keeps the list open
    press(&mut app, KeyCode::F(11));
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Delete);
    assert_eq!(fav_paths(&app), std::slice::from_ref(&target));
    assert_eq!(menu_items(&app).len(), 2);
    // the "add" row cannot be deleted
    press(&mut app, KeyCode::Home);
    press(&mut app, KeyCode::Delete);
    assert_eq!(fav_paths(&app), [target]);
}

// ---- HDIR-155: the hotlist (labels, order, separators, numbers) ----

fn labeled(p: &Path, l: &str) -> HotEntry {
    HotEntry::dir(p, Some(l))
}

/// An app with a config dir and folders `names` (hard ones: a space,
/// Korean, an apostrophe) under the panel's folder, all in the list.
fn hot_app(names: &[&str]) -> (TempDir, TempDir, App, Vec<PathBuf>) {
    let (t, mut app) = fixture();
    let cfg = tempfile::tempdir().unwrap();
    app.configure(Some(cfg.path().to_path_buf()), None);
    let root = app.panels[0].cwd.clone();
    let dirs: Vec<PathBuf> = names
        .iter()
        .map(|n| {
            let d = root.join(n);
            fs::create_dir(&d).unwrap();
            d
        })
        .collect();
    app.favorites = hot(dirs.clone());
    (t, cfg, app, dirs)
}

#[test]
fn the_list_shows_numbers_labels_notes_and_a_rule() {
    let (_t, mut app) = fixture();
    app.favorites = Hotlist::from_entries(vec![
        labeled(Path::new("/srv/web"), "웹 \"서버\""),
        HotEntry::Separator,
        HotEntry::dir("/srv/docs", None),
    ]);
    press(&mut app, KeyCode::F(11));
    let m = &app.menu.as_ref().unwrap().menu;
    assert_eq!(
        m.items,
        ["+ 현재 폴더 추가", "1 웹 \"서버\"", "", "2 /srv/docs"]
    );
    assert_eq!(m.notes[1], "/srv/web", "the label's path, dimmed");
    assert_eq!(m.rules, [false, false, true, false]);
    crate::i18n::with_lang(crate::i18n::Lang::En, || {
        app.open_favorites(1);
        let text = draw_text(&mut app, 60, 14);
        for want in [
            " Favorites ",
            "│ + Add current folder",
            "│ 1 웹 \"서버\"  /srv/web",
            "│──────",
            "│ 2 /srv/docs",
        ] {
            assert!(text.contains(want), "{want}\n{text}");
        }
        let rows: Vec<&str> = text.lines().collect();
        let top = rows.iter().position(|r| r.contains("Favorites")).unwrap();
        let box_rows: Vec<String> = rows[top..top + 6]
            .iter()
            .map(|r| {
                let from = r.find(['┌', '│', '└']).unwrap();
                let rest = &r[from..];
                let skip = rest.chars().next().unwrap().len_utf8();
                let end = rest[skip..].find(['┐', '│', '┘']).unwrap() + skip;
                rest[..end + 3].to_string()
            })
            .collect();
        assert_eq!(
            box_rows,
            [
                "┌ Favorites ─────────────────┐",
                "│ + Add current folder       │",
                "│ 1 웹 \"서버\"  /srv/web      │",
                "│────────────────────────────│",
                "│ 2 /srv/docs                │",
                "└ \\ menu ────────────────────┘",
            ]
        );
    });
}

#[test]
fn only_the_first_nine_folders_get_numbers() {
    let (_t, mut app) = fixture();
    let mut l = Vec::new();
    for i in 0..11 {
        l.push(HotEntry::dir(format!("/d{i}"), None));
        if i == 3 {
            l.push(HotEntry::Separator);
        }
    }
    app.favorites = Hotlist::from_entries(l);
    press(&mut app, KeyCode::F(11));
    let items = menu_items(&app);
    assert_eq!(items[4], "4 /d3");
    assert_eq!(items[5], "", "the separator has no number");
    assert_eq!(items[6], "5 /d4");
    assert_eq!(items[10], "9 /d8");
    assert_eq!(items[11], "  /d9", "no digit past nine");
}

#[test]
fn f2_and_r_label_a_folder_and_an_empty_label_clears_it() {
    let (_t, cfg, mut app, dirs) = hot_app(&["한글 폴더", "it's b"]);
    press(&mut app, KeyCode::F(11));
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::F(2));
    assert!(app.menu.is_none());
    assert!(matches!(
        &app.dialog,
        Some((Dialog::Input { value, .. }, PendingAction::FavoriteLabel { .. })) if value.is_empty()
    ));
    type_str(&mut app, "내 \"작업\"");
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.favorites.entries()[0], labeled(&dirs[0], "내 \"작업\""));
    let m = &app.menu.as_ref().unwrap().menu;
    assert_eq!(m.items[1], "1 내 \"작업\"", "the list is back");
    assert_eq!(m.cursor, 1, "on the same row");
    assert_eq!(saved(&mut app, &cfg), app.favorites);
    // `r` on the second one, then clear the first with an empty answer
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Char('r'));
    type_str(&mut app, "b");
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.favorites.entries()[1].label(), Some("b"));
    press(&mut app, KeyCode::Up);
    press(&mut app, KeyCode::Char('r'));
    let Some((Dialog::Input { value, .. }, _)) = &app.dialog else {
        panic!("{:?}", app.dialog);
    };
    assert_eq!(value, "내 \"작업\"", "starts from the label");
    for _ in 0..value.chars().count() {
        press(&mut app, KeyCode::Backspace);
    }
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.favorites.entries()[0], HotEntry::dir(&dirs[0], None));
    assert!(menu_items(&app)[1].contains("한글 폴더"), "the path again");
    assert_eq!(saved(&mut app, &cfg), app.favorites);
    // Esc leaves the label alone
    press(&mut app, KeyCode::F(2));
    type_str(&mut app, "x");
    press(&mut app, KeyCode::Esc);
    assert_eq!(app.favorites.entries()[0], HotEntry::dir(&dirs[0], None));
}

#[test]
fn labels_are_not_asked_for_on_the_add_row_or_a_separator() {
    let (_t, _cfg, mut app, _d) = hot_app(&["a"]);
    app.favorites = Hotlist::from_entries(vec![HotEntry::Separator]);
    press(&mut app, KeyCode::F(11));
    press(&mut app, KeyCode::F(2));
    assert!(app.dialog.is_none() && app.menu.is_some(), "add row");
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Char('r'));
    assert!(app.dialog.is_none() && app.menu.is_some(), "separator");
}

#[test]
fn shift_and_alt_arrows_move_an_entry_and_the_order_is_saved() {
    let (_t, cfg, mut app, dirs) = hot_app(&["a", "b", "c"]);
    press(&mut app, KeyCode::F(11));
    press(&mut app, KeyCode::Down);
    // the first one cannot go up
    shift(&mut app, KeyCode::Up);
    assert_eq!(fav_paths(&app), dirs);
    assert_eq!(app.menu.as_ref().unwrap().menu.cursor, 1);
    shift(&mut app, KeyCode::Down);
    assert_eq!(
        fav_paths(&app),
        [dirs[1].clone(), dirs[0].clone(), dirs[2].clone()]
    );
    assert_eq!(
        app.menu.as_ref().unwrap().menu.cursor,
        2,
        "the cursor follows"
    );
    press_mods(&mut app, KeyCode::Down, KeyModifiers::ALT);
    assert_eq!(
        fav_paths(&app),
        [dirs[1].clone(), dirs[2].clone(), dirs[0].clone()]
    );
    // the last one cannot go down
    shift(&mut app, KeyCode::Down);
    assert_eq!(
        fav_paths(&app),
        [dirs[1].clone(), dirs[2].clone(), dirs[0].clone()]
    );
    assert_eq!(app.menu.as_ref().unwrap().menu.cursor, 3);
    press_mods(&mut app, KeyCode::Up, KeyModifiers::ALT);
    assert_eq!(
        fav_paths(&app),
        [dirs[1].clone(), dirs[0].clone(), dirs[2].clone()]
    );
    assert_eq!(saved(&mut app, &cfg), app.favorites, "the order is on disk");
    // on the add row nothing moves
    press(&mut app, KeyCode::Home);
    shift(&mut app, KeyCode::Down);
    assert_eq!(
        fav_paths(&app),
        [dirs[1].clone(), dirs[0].clone(), dirs[2].clone()]
    );
}

#[test]
fn a_separator_goes_below_the_cursor_and_delete_removes_it() {
    let (_t, cfg, mut app, dirs) = hot_app(&["a", "b"]);
    press(&mut app, KeyCode::F(11));
    // not on the add row
    press(&mut app, KeyCode::Char('-'));
    assert_eq!(app.favorites.len(), 2);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Char('-'));
    assert_eq!(app.favorites.entries()[1], HotEntry::Separator);
    let m = &app.menu.as_ref().unwrap().menu;
    assert_eq!(
        (m.cursor, m.rules.clone()),
        (2, vec![false, false, true, false])
    );
    assert_eq!(saved(&mut app, &cfg), app.favorites);
    // `-` again below a separator does nothing
    press(&mut app, KeyCode::Char('-'));
    assert_eq!(app.favorites.len(), 3);
    // Enter on it neither closes the list nor moves a panel
    let here = app.panels[0].cwd.clone();
    press(&mut app, KeyCode::Enter);
    assert!(app.menu.is_some(), "still open");
    assert_eq!(app.panels[0].cwd, here);
    // the numbers skip it: b is 2
    assert_eq!(
        menu_items(&app)[3],
        format!("2 {}", ui::tilde_path(&dirs[1]))
    );
    press(&mut app, KeyCode::Delete);
    assert_eq!(fav_paths(&app), dirs);
    assert_eq!(app.favorites.len(), 2, "the separator is gone");
    assert!(app.menu.is_some());
    assert_eq!(saved(&mut app, &cfg), app.favorites);
}

#[test]
fn a_digit_in_the_list_goes_straight_to_that_folder() {
    let (_t, _cfg, mut app, dirs) = hot_app(&["a b", "한글", "it's"]);
    app.favorites = Hotlist::from_entries(vec![
        HotEntry::dir(&dirs[0], None),
        HotEntry::Separator,
        labeled(&dirs[1], "둘"),
        HotEntry::dir(&dirs[2], None),
    ]);
    press(&mut app, KeyCode::F(11));
    press(&mut app, KeyCode::Char('9'));
    assert!(app.menu.is_some(), "no ninth: the list stays");
    press(&mut app, KeyCode::Char('3'));
    settle(&mut app);
    assert!(app.menu.is_none());
    assert_eq!(app.panels[0].cwd, dirs[2], "3 skips the separator");
    press(&mut app, KeyCode::F(11));
    press(&mut app, KeyCode::Char('2'));
    settle(&mut app);
    assert_eq!(app.panels[0].cwd, dirs[1]);
    press(&mut app, KeyCode::F(11));
    press(&mut app, KeyCode::Char('1'));
    settle(&mut app);
    assert_eq!(app.panels[0].cwd, dirs[0]);
}

#[test]
fn a_folder_that_is_gone_is_reported_not_fatal() {
    let (_t, _cfg, mut app, dirs) = hot_app(&["a", "b"]);
    let here = app.panels[0].cwd.clone();
    fs::remove_dir(&dirs[0]).unwrap();
    press(&mut app, KeyCode::F(11));
    press(&mut app, KeyCode::Char('1'));
    settle(&mut app);
    assert_eq!(app.panels[0].cwd, here);
    assert!(app.panels[0].error.is_some() || app.status.is_some());
    // the entry stays: it may be a drive that is not mounted right now
    assert_eq!(app.favorites.len(), 2);
}

#[test]
fn a_and_shift_enter_add_the_current_folder_under_a_label() {
    let (_t, cfg, mut app) = {
        let (t, mut app) = fixture();
        let cfg = tempfile::tempdir().unwrap();
        app.configure(Some(cfg.path().to_path_buf()), None);
        (t, cfg, app)
    };
    let root = app.panels[0].cwd.clone();
    press(&mut app, KeyCode::F(11));
    press(&mut app, KeyCode::Char('a'));
    assert!(app.menu.is_none());
    assert!(matches!(
        &app.dialog,
        Some((Dialog::Input { .. }, PendingAction::FavoriteAdd { path, .. })) if *path == root
    ));
    assert!(
        app.favorites.is_empty(),
        "nothing is added before the answer"
    );
    type_str(&mut app, "프로젝트 루트");
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.favorites.entries(), [labeled(&root, "프로젝트 루트")]);
    assert!(app.status.as_deref().unwrap().contains("즐겨찾기에 추가"));
    assert_eq!(saved(&mut app, &cfg), app.favorites);
    // already there: said before any question
    press(&mut app, KeyCode::F(11));
    shift(&mut app, KeyCode::Enter);
    assert!(app.dialog.is_none());
    assert!(
        app.status.as_deref().unwrap().contains("이미"),
        "{:?}",
        app.status
    );
    assert_eq!(app.favorites.len(), 1);
    // an empty answer adds it without a label
    app.favorites = Hotlist::default();
    press(&mut app, KeyCode::F(11));
    shift(&mut app, KeyCode::Enter);
    assert!(app.dialog.is_some(), "Shift+Enter asks too");
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.favorites.entries(), [HotEntry::dir(&root, None)]);
    // Esc adds nothing
    app.favorites = Hotlist::default();
    press(&mut app, KeyCode::F(11));
    press(&mut app, KeyCode::Char('a'));
    press(&mut app, KeyCode::Esc);
    assert!(app.favorites.is_empty() && app.dialog.is_none());
}

#[test]
fn a_remote_folder_is_refused_before_the_label_is_asked() {
    let (_t, mut app) = fixture();
    let sess = crate::testutil::session(crate::testutil::FakeCmd::new(|_| crate::testutil::ok("")));
    app.panels[0].location = Location::Remote(sess);
    app.panels[0].cwd = PathBuf::from("/srv");
    press(&mut app, KeyCode::F(11));
    press(&mut app, KeyCode::Char('a'));
    assert!(app.dialog.is_none() && app.menu.is_none());
    assert!(
        app.status.as_deref().unwrap().contains("원격"),
        "{:?}",
        app.status
    );
    assert!(app.favorites.is_empty());
    press(&mut app, KeyCode::F(11));
    press(&mut app, KeyCode::Enter);
    assert!(app.favorites.is_empty(), "the plain add is refused too");
}

#[test]
fn an_archive_panel_does_not_use_the_hotlist() {
    for a in [Action::Favorites, Action::Hotlist1, Action::Hotlist9] {
        assert_eq!(
            archive_block(a, true, false),
            Some(ArchiveBlock::Unsupported),
            "{a:?}"
        );
    }
}

#[test]
fn bound_keys_go_to_a_numbered_favorite_from_the_panel() {
    let (_t, mut app) = configured(
        "[keys.bind]\nhotlist1 = [\"Ctrl+1\"]\nhotlist2 = [\"Alt+@\"]\n",
        None,
    );
    let root = app.panels[0].cwd.clone();
    let dirs: Vec<PathBuf> = ["a b", "한글"]
        .iter()
        .map(|n| {
            let d = root.join(n);
            fs::create_dir(&d).unwrap();
            d
        })
        .collect();
    app.favorites = Hotlist::from_entries(vec![
        HotEntry::Separator,
        HotEntry::dir(&dirs[0], None),
        HotEntry::dir(&dirs[1], None),
    ]);
    press_mods(&mut app, KeyCode::Char('@'), KeyModifiers::ALT);
    settle(&mut app);
    assert!(app.menu.is_none(), "the list never opened");
    assert_eq!(app.panels[0].cwd, dirs[1]);
    press_mods(&mut app, KeyCode::Char('1'), KeyModifiers::CONTROL);
    settle(&mut app);
    assert_eq!(app.panels[0].cwd, dirs[0]);
    // an unbound number: the reason, and the panel stays
    let mut keys = crate::keymap::KeysConfig::default();
    keys.bind.insert(
        "hotlist7".into(),
        crate::keymap::StringOrVec::One("Alt+&".into()),
    );
    app.settings.keymap = crate::keymap::build(&keys).0;
    press_mods(&mut app, KeyCode::Char('&'), KeyModifiers::ALT);
    assert!(
        app.status.as_deref().unwrap().contains('7'),
        "{:?}",
        app.status
    );
    assert_eq!(app.panels[0].cwd, dirs[0]);
    // by default nothing is bound: plain and Ctrl digits are not jumps
    app.settings.keymap = crate::keymap::Keymap::preset("mdir").unwrap();
    app.status = None;
    press_mods(&mut app, KeyCode::Char('2'), KeyModifiers::CONTROL);
    press(&mut app, KeyCode::Char('2'));
    assert_eq!(app.panels[0].cwd, dirs[0]);
    assert_eq!(app.status, None);
}

#[test]
fn an_old_favorites_file_loads_and_is_rewritten_in_the_new_form() {
    let (_t, mut app) = fixture();
    let cfg = tempfile::tempdir().unwrap();
    fs::write(
        crate::places::favorites_file(cfg.path()),
        "# hdir favorites (F11)\npaths = [\n  \"/srv/a b\",\n  \"/홈/c\",\n]\n",
    )
    .unwrap();
    app.configure(Some(cfg.path().to_path_buf()), None);
    assert_eq!(app.settings.warnings, Vec::<String>::new());
    assert_eq!(
        fav_paths(&app),
        [PathBuf::from("/srv/a b"), PathBuf::from("/홈/c")]
    );
    press(&mut app, KeyCode::F(11));
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::F(2));
    type_str(&mut app, "A");
    press(&mut app, KeyCode::Enter);
    let back = saved(&mut app, &cfg);
    assert_eq!(back.entries()[0].label(), Some("A"));
    assert_eq!(back.entries()[1], HotEntry::dir("/홈/c", None));
}

#[test]
fn the_tree_shows_the_labels_of_favorites() {
    let (t, mut app) = fixture();
    let root = app.panels[0].cwd.clone();
    app.favorites = Hotlist::from_entries(vec![
        labeled(&root.join("bdir"), "비 폴더"),
        HotEntry::Separator,
        HotEntry::dir(root.join("adir"), None),
    ]);
    tree_inside(&mut app, t.path());
    alt_f10(&mut app);
    settle_tree(&mut app);
    let rows = app.tree.as_ref().unwrap().rows();
    let places: Vec<&crate::tree::Row> = rows
        .iter()
        .filter(|r| r.kind == crate::tree::RowKind::Place)
        .collect();
    assert_eq!(places[0].path, root.join("bdir"));
    assert!(
        places[0].name.starts_with("비 폴더  "),
        "{:?}",
        places[0].name
    );
    assert_eq!(places[1].name, ui::tilde_path(&root.join("adir")));
    let text = draw_text(&mut app, 80, 24);
    assert!(text.contains("비 폴더"), "{text}");
    // Enter on the labeled one goes there
    press(&mut app, KeyCode::Home);
    for _ in 0..places.len() + 2 {
        press(&mut app, KeyCode::Up);
    }
    assert_eq!(app.tree.as_ref().unwrap().cursor(), root.join("bdir"));
    press(&mut app, KeyCode::Enter);
    settle(&mut app);
    assert_eq!(app.panels[0].cwd, root.join("bdir"));
}

#[test]
fn a_and_shift_enter_work_from_any_row_and_esc_returns_to_the_list() {
    let (_t, _cfg, mut app, dirs) = hot_app(&["a", "b"]);
    let root = app.panels[0].cwd.clone();
    press(&mut app, KeyCode::F(11));
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Char('a'));
    assert!(matches!(
        &app.dialog,
        Some((_, PendingAction::FavoriteAdd { path, .. })) if *path == root
    ));
    // Esc: the list is back, the cursor on the same row, nothing added
    press(&mut app, KeyCode::Esc);
    assert!(app.dialog.is_none());
    assert_eq!(app.menu.as_ref().unwrap().menu.cursor, 2);
    assert_eq!(app.favorites.len(), 2);
    shift(&mut app, KeyCode::Enter);
    type_str(&mut app, "루트");
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.favorites.len(), 3);
    assert_eq!(app.favorites.entries()[2], labeled(&root, "루트"));
    assert_eq!(fav_paths(&app)[..2], dirs[..]);
}

#[test]
fn esc_in_the_label_dialog_returns_to_the_list_where_it_was() {
    let (_t, _cfg, mut app, _d) = hot_app(&["a", "b"]);
    press(&mut app, KeyCode::F(11));
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::F(2));
    type_str(&mut app, "x");
    press(&mut app, KeyCode::Esc);
    assert!(app.dialog.is_none());
    assert_eq!(app.menu.as_ref().unwrap().menu.cursor, 2);
    assert_eq!(app.favorites.entries()[1].label(), None);
}

#[test]
fn deleting_the_folder_between_separators_leaves_one_separator() {
    let (_t, _cfg, mut app, _d) = hot_app(&["a", "b", "c"]);
    let e = app.favorites.entries().to_vec();
    app.favorites = Hotlist::from_entries(vec![
        e[0].clone(),
        HotEntry::Separator,
        e[1].clone(),
        HotEntry::Separator,
        e[2].clone(),
    ]);
    press(&mut app, KeyCode::F(11));
    for _ in 0..3 {
        press(&mut app, KeyCode::Down);
    }
    press(&mut app, KeyCode::Delete);
    assert_eq!(
        app.menu.as_ref().unwrap().menu.rules,
        [false, false, true, false]
    );
    assert_eq!(app.favorites.len(), 3);
}

#[cfg(unix)]
#[test]
fn a_folder_with_a_non_utf8_name_is_refused_and_never_blocks_saves() {
    use std::os::unix::ffi::OsStrExt;
    let (_t, cfg, mut app, dirs) = hot_app(&["ok"]);
    let bad = PathBuf::from(std::ffi::OsStr::from_bytes(b"/srv/x\xff"));
    app.panels[0].cwd = bad.clone();
    press(&mut app, KeyCode::F(11));
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.favorites.len(), 1, "refused");
    assert!(
        app.status.is_some() && app.dialog.is_none(),
        "{:?}",
        app.status
    );
    press(&mut app, KeyCode::F(11));
    press(&mut app, KeyCode::Char('a'));
    assert!(app.dialog.is_none(), "no label is asked for it either");
    assert_eq!(app.favorites.len(), 1);
    // a list that somehow holds one: the others are still saved, and said
    app.favorites.add(&bad, None);
    app.save_favorites();
    assert!(app.flush_favorites(Duration::from_secs(30)));
    let (back, w) = crate::places::load_favorites(Some(cfg.path()));
    assert!(w.is_empty(), "{w:?}");
    assert_eq!(
        back.places()
            .into_iter()
            .map(|(p, _)| p)
            .collect::<Vec<_>>(),
        dirs
    );
    app.tick();
    assert!(
        app.status.as_deref().is_some_and(|s| s.contains("UTF-8")),
        "{:?}",
        app.status
    );
}

#[test]
fn a_broken_favorites_file_is_kept_aside_before_it_is_overwritten() {
    let (_t, mut app) = fixture();
    let cfg = tempfile::tempdir().unwrap();
    let broken = "paths = [\"/srv/내 폴더\",\n# hand edit gone wrong\n";
    fs::write(crate::places::favorites_file(cfg.path()), broken).unwrap();
    app.configure(Some(cfg.path().to_path_buf()), None);
    assert!(app.favorites.is_empty());
    let root = app.panels[0].cwd.clone();
    press(&mut app, KeyCode::F(11));
    press(&mut app, KeyCode::Enter);
    assert!(app.flush_favorites(Duration::from_secs(30)));
    let bak = cfg.path().join("favorites.toml.bak");
    assert_eq!(
        fs::read_to_string(&bak).unwrap(),
        broken,
        "the bytes survive"
    );
    assert_eq!(
        crate::places::load_favorites(Some(cfg.path())).0.places(),
        [(root, None)],
        "the new file holds the new list"
    );
    app.tick();
    assert!(
        app.status
            .as_deref()
            .is_some_and(|s| s.contains("favorites.toml.bak")),
        "{:?}",
        app.status
    );
    // only the first save keeps a copy
    press(&mut app, KeyCode::F(11));
    press(&mut app, KeyCode::Char('-'));
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Char('r'));
    type_str(&mut app, "x");
    press(&mut app, KeyCode::Enter);
    assert!(app.flush_favorites(Duration::from_secs(30)));
    assert!(!cfg.path().join("favorites.toml.bak.1").exists());
    assert_eq!(fs::read_to_string(&bak).unwrap(), broken);
}

#[test]
fn adding_with_a_label_returns_to_the_list_on_the_new_entry() {
    let (_t, _cfg, mut app, _d) = hot_app(&["a", "b"]);
    press(&mut app, KeyCode::F(11));
    press(&mut app, KeyCode::Char('a'));
    type_str(&mut app, "새");
    press(&mut app, KeyCode::Enter);
    let m = &app.menu.as_ref().expect("the list is open again").menu;
    assert_eq!(m.cursor, 3, "on the new entry");
    assert!(m.items[3].contains('새'));
    assert!(app.status.as_deref().unwrap().contains("즐겨찾기에 추가"));
    // "already there" leaves nothing to show: the list stays closed
    press(&mut app, KeyCode::Char('a'));
    assert!(app.dialog.is_none());
}

#[test]
fn the_readme_describes_the_hotlist() {
    let readme = include_str!("../../../README.md");
    for want in [
        "hotlist1",
        "F2",
        "Shift+↑",
        "구분선",
        "[[entries]]",
        "favorites.toml",
    ] {
        assert!(readme.contains(want), "README lacks {want}");
    }
}

#[test]
fn f12_lists_visited_folders_newest_first_and_goes_back() {
    let (_t, mut app) = fixture();
    let root = app.panels[0].cwd.clone();
    press(&mut app, KeyCode::F(12));
    assert_eq!(menu_items(&app).len(), 1, "only the starting folder");
    press(&mut app, KeyCode::Esc);
    cursor_to(&mut app, "adir");
    press(&mut app, KeyCode::Enter);
    settle(&mut app);
    press(&mut app, KeyCode::Backspace);
    settle(&mut app);
    cursor_to(&mut app, "bdir");
    press(&mut app, KeyCode::Enter);
    settle(&mut app);
    press(&mut app, KeyCode::F(12));
    let items = menu_items(&app);
    assert_eq!(items.len(), 3, "{items:?}");
    assert!(
        items[0].ends_with("bdir") && items[2].ends_with("adir"),
        "{items:?}"
    );
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    settle(&mut app);
    assert_eq!(app.panels[0].cwd, root);
}

#[test]
fn the_main_menu_and_help_show_the_new_lists() {
    let (_t, mut app) = fixture();
    app.open_main_menu();
    let items = menu_items(&app).join("\n");
    assert!(
        items.contains("즐겨찾기") && items.contains("최근 경로"),
        "{items}"
    );
    app.menu = None;
    app.open_help();
    let help = page_text(&app);
    assert!(help.contains("F11") && help.contains("즐겨찾기"), "{help}");
    assert!(help.contains("F12") && help.contains("최근 경로"), "{help}");
}
