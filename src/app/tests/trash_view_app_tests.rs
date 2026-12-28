//! The trash view (Alt+F8), the Finder's trash, undo of a delete.

use super::*;

#[test]
fn alt_f8_enters_trash_view_loading_on_worker() {
    let (tmp, mut app, fake) = fixture_trash();
    let root = app.panels[0].cwd.clone();
    trash_files(&fake, &[root.join("f.txt")]);
    trash_files(&fake, &[root.join("g.txt")]);
    alt_f8(&mut app);
    let view = app.trash_views[0].as_ref().expect("view opened at once");
    assert!(view.loading);
    assert!(app.trash_views[1].is_none());
    assert_eq!(app.status.as_deref(), Some("휴지통 읽는 중…"));
    wait_idle(&mut app);
    assert!(!app.trash_views[0].as_ref().unwrap().loading);
    assert_eq!(view_names(&app, 0), ["g.txt", "f.txt"], "newest first");
    assert_eq!(app.trash_views[0].as_ref().unwrap().prev_cwd, root);
    let text = screen_text(&mut app);
    assert!(text.contains("휴지통"));
    assert!(text.contains("g.txt") && text.contains("f.txt"));
    assert!(text.contains("복원") && text.contains("삭제"));
    let _ = tmp;
}

#[test]
fn trash_view_keys_move_cursor_and_space_selects() {
    let (_t, mut app, fake) = fixture_trash();
    let root = app.panels[0].cwd.clone();
    for n in ["f.txt", "g.txt", "adir"] {
        trash_files(&fake, &[root.join(n)]);
    }
    enter_trash(&mut app);
    screen_text(&mut app); // sets the page height
    let cursor = |app: &App| app.trash_views[0].as_ref().unwrap().cursor;
    press(&mut app, KeyCode::Down);
    assert_eq!(cursor(&app), 1);
    press(&mut app, KeyCode::End);
    assert_eq!(cursor(&app), 2);
    press(&mut app, KeyCode::PageUp);
    assert_eq!(cursor(&app), 0);
    press(&mut app, KeyCode::PageDown);
    assert_eq!(cursor(&app), 2);
    press(&mut app, KeyCode::Home);
    press(&mut app, KeyCode::Char(' '));
    assert_eq!(cursor(&app), 1);
    assert_eq!(app.trash_views[0].as_ref().unwrap().selected.len(), 1);
    press(&mut app, KeyCode::Up);
    assert_eq!(cursor(&app), 0);
    assert_eq!(app.panels[0].cursor, 0, "normal panel untouched");
}

#[test]
fn enter_restores_current_entry_through_the_backend() {
    let (tmp, mut app, fake) = fixture_trash();
    let root = app.panels[0].cwd.clone();
    trash_files(&fake, &[root.join("f.txt")]);
    enter_trash(&mut app);
    app.burst = true;
    press(&mut app, KeyCode::Enter);
    app.burst = false;
    assert!(app.task.is_none(), "an Enter of a paste restores nothing");
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.status.as_deref(), Some("복원 중…"));
    wait_idle(&mut app);
    assert_eq!(
        *fake.restore_calls.lock().unwrap(),
        vec![vec![root.join("f.txt")]]
    );
    assert_eq!(fs::read_to_string(root.join("f.txt")).unwrap(), "x");
    assert_eq!(app.status.as_deref(), Some("복원: 1개"));
    assert!(view_names(&app, 0).is_empty(), "list refreshed");
    assert!(app.trash_views[0].is_some(), "still in trash view");
    // the other (normal) panel showing that directory was reloaded
    settle(&mut app);
    assert!(app.panels[1].entries.iter().any(|e| e.name == "f.txt"));
    let _ = tmp;
}

#[test]
fn f5_restores_all_selected_entries() {
    let (_t, mut app, fake) = fixture_trash();
    let root = app.panels[0].cwd.clone();
    for n in ["f.txt", "g.txt"] {
        trash_files(&fake, &[root.join(n)]);
    }
    enter_trash(&mut app);
    press(&mut app, KeyCode::Char(' '));
    press(&mut app, KeyCode::Char(' '));
    press(&mut app, KeyCode::F(5));
    wait_idle(&mut app);
    assert!(root.join("f.txt").exists() && root.join("g.txt").exists());
    assert_eq!(app.status.as_deref(), Some("복원: 2개"));
    assert!(app.trash_views[0].as_ref().unwrap().selected.is_empty());
}

#[test]
fn restore_skips_entries_changed_since_the_view_listed_them() {
    let (_t, mut app, fake) = fixture_trash();
    let root = app.panels[0].cwd.clone();
    trash_files(&fake, &[root.join("f.txt")]);
    enter_trash(&mut app);
    fake.bump_times();
    press(&mut app, KeyCode::Enter);
    wait_idle(&mut app);
    assert!(!root.join("f.txt").exists());
    assert!(fake.restore_calls.lock().unwrap().is_empty());
    let st = app.status.clone().unwrap();
    assert!(st.contains("휴지통 항목이 바뀌어 건너뜀"), "{st}");
}

#[test]
fn restore_collision_is_skipped_and_reported_without_overwriting() {
    let (_t, mut app, fake) = fixture_trash();
    let root = app.panels[0].cwd.clone();
    trash_files(&fake, &[root.join("f.txt")]);
    fs::write(root.join("f.txt"), "newer").unwrap();
    enter_trash(&mut app);
    press(&mut app, KeyCode::Enter);
    wait_idle(&mut app);
    assert!(app.dialog.is_none(), "no rename/destination prompt");
    assert_eq!(fs::read_to_string(root.join("f.txt")).unwrap(), "newer");
    assert_eq!(
        app.status.as_deref(),
        Some(
            format!(
                "원래 위치에 같은 이름이 있어 건너뜀: {}",
                root.join("f.txt").display()
            )
            .as_str()
        )
    );
    assert_eq!(view_names(&app, 0), ["f.txt"], "item stays in the trash");
}

#[test]
fn restore_of_unknown_original_location_is_refused() {
    let (_t, mut app, fake) = fixture_trash();
    fake.add_orphan("lost.txt");
    enter_trash(&mut app);
    press(&mut app, KeyCode::Enter);
    assert!(app.dialog.is_none(), "no destination prompt");
    wait_idle(&mut app);
    assert!(fake.restore_calls.lock().unwrap().is_empty());
    let s = app.status.clone().unwrap();
    assert!(s.contains("원래 위치를 알 수 없어"), "{s}");
    assert!(s.contains("lost.txt"), "{s}");
    assert_eq!(view_names(&app, 0), ["lost.txt"]);
}

#[test]
fn restore_with_unknown_items_restores_the_known_ones() {
    let (_t, mut app, fake) = fixture_trash();
    let root = app.panels[0].cwd.clone();
    trash_files(&fake, &[root.join("f.txt")]);
    fake.add_orphan("lost.txt");
    enter_trash(&mut app);
    press(&mut app, KeyCode::Char(' '));
    press(&mut app, KeyCode::Char(' '));
    press(&mut app, KeyCode::Enter);
    wait_idle(&mut app);
    assert!(root.join("f.txt").exists());
    let s = app.status.clone().unwrap();
    assert!(
        s.contains("복원: 1개") && s.contains("원래 위치를 알 수 없어"),
        "{s}"
    );
}

#[test]
fn f8_in_trash_view_purges_after_danger_confirm() {
    let (_t, mut app, fake) = fixture_trash();
    let root = app.panels[0].cwd.clone();
    for n in ["f.txt", "g.txt"] {
        trash_files(&fake, &[root.join(n)]);
    }
    enter_trash(&mut app);
    press(&mut app, KeyCode::F(8));
    assert_eq!(dialog_title(&app), "영구 삭제");
    assert_eq!(
        red_question(&app),
        (1, vec![permanent_head(1), "g.txt".to_string()])
    );
    press(&mut app, KeyCode::Char('n'));
    assert!(app.dialog.is_none());
    assert_eq!(fake.count(), 2, "cancel keeps items");
    assert!(fake.purge_calls.lock().unwrap().is_empty());
    press(&mut app, KeyCode::Char(' ')); // select g.txt
    press(&mut app, KeyCode::Char(' ')); // select f.txt
    press(&mut app, KeyCode::F(8));
    assert_eq!(red_question(&app).0, 1);
    answer_delete(&mut app);
    assert_eq!(app.status.as_deref(), Some("영구 삭제 중…"));
    wait_idle(&mut app);
    assert_eq!(fake.count(), 0);
    assert!(view_names(&app, 0).is_empty());
    assert_eq!(app.status.as_deref(), Some("영구 삭제: 2개"));
    assert!(!root.join("f.txt").exists());
}

#[test]
fn f8_on_one_trash_item_defaults_to_cancel_and_y_only_moves_to_delete() {
    let (_t, mut app, fake) = fixture_trash();
    let root = app.panels[0].cwd.clone();
    let file = root.join("it's 한글 파일.txt");
    fs::write(&file, "x").unwrap();
    trash_files(&fake, &[file]);
    enter_trash(&mut app);
    perm_delete::use_fake_time(&mut app);
    press(&mut app, KeyCode::F(8));
    assert_eq!(
        red_question(&app),
        (1, vec![permanent_head(1), "it's 한글 파일.txt".to_string()])
    );
    press(&mut app, KeyCode::Enter);
    assert!(app.dialog.is_none(), "a bare Enter cancels");
    press(&mut app, KeyCode::F(8));
    press(&mut app, KeyCode::Char('y'));
    assert_eq!(red_question(&app).0, 0, "`y` only moves to Delete");
    perm_delete::later(crate::dialog::SETTLE_MS - 1);
    press(&mut app, KeyCode::Enter);
    assert_eq!(red_question(&app).0, 0, "too soon: still asking");
    assert!(fake.purge_calls.lock().unwrap().is_empty());
    perm_delete::later(crate::dialog::SETTLE_MS);
    press(&mut app, KeyCode::Enter);
    wait_idle(&mut app);
    assert_eq!(fake.count(), 0, "deleted");
    assert_eq!(fake.purge_calls.lock().unwrap().len(), 1);
}

#[test]
fn purge_only_touches_the_selected_items() {
    let (_t, mut app, fake) = fixture_trash();
    let root = app.panels[0].cwd.clone();
    for n in ["f.txt", "g.txt"] {
        trash_files(&fake, &[root.join(n)]);
    }
    enter_trash(&mut app);
    press(&mut app, KeyCode::Char(' ')); // g.txt only
    press(&mut app, KeyCode::F(8));
    answer_delete(&mut app);
    wait_idle(&mut app);
    assert_eq!(fake.names(), ["f.txt"]);
    assert_eq!(fake.purge_calls.lock().unwrap().len(), 1);
    assert_eq!(fake.purge_calls.lock().unwrap()[0].len(), 1);
}

#[test]
fn purge_matches_a_fresh_listing_and_skips_vanished_items() {
    let (_t, mut app, fake) = fixture_trash();
    let root = app.panels[0].cwd.clone();
    trash_files(&fake, &[root.join("f.txt")]);
    enter_trash(&mut app);
    let stale = app.trash_views[0].as_ref().unwrap().entries[0].clone();
    // Behind the view's back the item is purged and a new one with the
    // same name takes its place (different id).
    fake.purge(std::slice::from_ref(&stale)).unwrap();
    fake.purge_calls.lock().unwrap().clear();
    fs::write(root.join("f.txt"), "newer").unwrap();
    trash_files(&fake, &[root.join("f.txt")]);
    press(&mut app, KeyCode::F(8));
    answer_delete(&mut app);
    wait_idle(&mut app);
    assert_eq!(fake.count(), 1, "new item survives");
    assert!(
        fake.purge_calls.lock().unwrap().is_empty(),
        "nothing left to purge, so no backend call"
    );
    let s = app.status.clone().unwrap();
    assert!(s.contains("건너뜀 1개"), "{s}");
}

#[test]
fn esc_and_backspace_return_to_previous_directory() {
    for key in [KeyCode::Esc, KeyCode::Backspace] {
        let (_t, mut app, _fake) = fixture_trash();
        let root = app.panels[0].cwd.clone();
        enter_trash(&mut app);
        press(&mut app, key);
        assert!(app.trash_views[0].is_none());
        assert_eq!(app.panels[0].cwd, root, "{key:?} did not navigate up");
        assert!(!screen_text(&mut app).contains("Restore"));
    }
}

#[test]
fn other_function_keys_are_disabled_in_trash_view() {
    let (_t, mut app, fake) = fixture_trash();
    let root = app.panels[0].cwd.clone();
    trash_files(&fake, &[root.join("f.txt")]);
    enter_trash(&mut app);
    // F5 restores, F7 empties, F8 purges
    for n in [1, 2, 3, 4, 6, 9] {
        app.status = None;
        press(&mut app, KeyCode::F(n));
        assert_eq!(
            app.status.as_deref(),
            Some("휴지통에서는 사용할 수 없음"),
            "F{n}"
        );
        assert!(app.dialog.is_none());
    }
    assert!(app.job.is_none() && app.task.is_none());
    // Shift+F7 (new file) neither makes a file nor empties the trash
    app.status = None;
    app.handle_key(KeyEvent::new(KeyCode::F(7), KeyModifiers::SHIFT));
    assert!(app.dialog.is_none(), "{:?}", app.status);
    assert!(app.job.is_none() && app.task.is_none());
    assert_eq!(fake.trashed.lock().unwrap().len(), 1, "still in the trash");
    assert!(
        !crate::leader::Cmd::Action(Action::NewFile).fits(Context::Trash),
        "the trash leader menu cannot reach it"
    );
    alt_f8(&mut app); // already there: no reload, no change
    assert!(app.task.is_none());
}

#[test]
fn left_and_right_go_to_the_panel_on_that_side() {
    let (_t, mut app) = fixture();
    for (code, want) in [
        (KeyCode::Left, 0), // already there: nothing happens
        (KeyCode::Right, 1),
        (KeyCode::Right, 1),
        (KeyCode::Left, 0),
    ] {
        press(&mut app, code);
        assert_eq!(app.active, want, "{code:?}");
    }
    // the cursor and the selection of neither panel move
    assert_eq!((app.panels[0].cursor, app.panels[1].cursor), (0, 0));
    // Tab still goes to the other one
    press(&mut app, KeyCode::Tab);
    assert_eq!(app.active, 1);
}

#[test]
fn left_and_right_leave_and_reach_the_trash_view() {
    let (_t, mut app, _f) = fixture_trash();
    enter_trash(&mut app);
    assert!(app.trash_views[0].is_some());
    press(&mut app, KeyCode::Left);
    assert_eq!(app.active, 0);
    press(&mut app, KeyCode::Right);
    assert_eq!(app.active, 1);
    press(&mut app, KeyCode::Left);
    assert_eq!(app.active, 0);
    assert!(app.trash_views[0].is_some(), "the view stays open");
}

#[test]
fn left_and_right_choose_a_button_in_a_dialog_and_leave_the_panel() {
    let (tmp, mut app) = fixture_job();
    fs::write(tmp.path().join("dst/a.txt"), "OLD").unwrap();
    app.panels[1].reload();
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::F(5));
    press(&mut app, KeyCode::Enter);
    wait_dialog(&mut app);
    let chosen = |app: &App| match &app.dialog {
        Some((Dialog::Choice { selected, .. }, _)) => *selected,
        _ => panic!("not the conflict question"),
    };
    let first = chosen(&app);
    press(&mut app, KeyCode::Right);
    assert_ne!(chosen(&app), first);
    press(&mut app, KeyCode::Left);
    assert_eq!(chosen(&app), first);
    assert_eq!(app.active, 0);
    press(&mut app, KeyCode::Char('c'));
    wait_job(&mut app);
}

#[test]
fn f10_quits_from_trash_view_and_tab_switches_panels() {
    let (_t, mut app, _fake) = fixture_trash();
    enter_trash(&mut app);
    press(&mut app, KeyCode::Tab);
    assert_eq!(app.active, 1);
    press(&mut app, KeyCode::Down); // normal panel navigation again
    assert_eq!(app.panels[1].cursor, 1);
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::F(10));
    assert!(app.running, "it asks first");
    press(&mut app, KeyCode::Enter);
    assert!(!app.running);
}

#[test]
fn alt_f8_while_task_runs_reports_busy() {
    let (_t, mut app, fake) = fixture_trash();
    let released = Arc::new(std::sync::atomic::AtomicBool::new(false));
    *fake.gate.lock().unwrap() = Some(Arc::clone(&released));
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::F(8));
    press(&mut app, KeyCode::Enter);
    alt_f8(&mut app);
    assert_eq!(app.status.as_deref(), Some("작업 진행 중"));
    assert!(app.trash_views[0].is_none());
    released.store(true, Ordering::SeqCst);
    wait_idle(&mut app);
}

#[test]
fn empty_trash_view_ignores_restore_and_purge() {
    let (_t, mut app, _fake) = fixture_trash();
    enter_trash(&mut app);
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::F(8));
    assert!(app.dialog.is_none() && app.task.is_none());
}

#[test]
fn trash_list_error_is_shown() {
    let (_t, mut app, fake) = fixture_trash();
    *fake.fail_list.lock().unwrap() = Some("휴지통 접근 불가".into());
    enter_trash(&mut app);
    assert_eq!(app.status.as_deref(), Some("오류: 휴지통 접근 불가"));
    let v = app.trash_views[0].as_ref().unwrap();
    assert!(!v.loading);
    assert_eq!(v.error.as_deref(), Some("휴지통 접근 불가"));
}

#[test]
fn purge_in_one_panel_refreshes_the_other_trash_view() {
    let (_t, mut app, fake) = fixture_trash();
    let root = app.panels[0].cwd.clone();
    for n in ["f.txt", "g.txt"] {
        trash_files(&fake, &[root.join(n)]);
    }
    enter_trash(&mut app);
    press(&mut app, KeyCode::Tab);
    enter_trash(&mut app);
    press(&mut app, KeyCode::Tab);
    assert_eq!(view_names(&app, 1).len(), 2);
    press(&mut app, KeyCode::Char(' '));
    press(&mut app, KeyCode::Char(' '));
    press(&mut app, KeyCode::F(8));
    perm_delete::use_fake_time(&mut app);
    press(&mut app, KeyCode::Left);
    perm_delete::later(1000);
    press(&mut app, KeyCode::Enter);
    wait_idle(&mut app);
    assert!(view_names(&app, 0).is_empty());
    assert!(view_names(&app, 1).is_empty(), "other panel is stale");
}

#[test]
fn restore_in_one_panel_refreshes_the_other_trash_view() {
    let (_t, mut app, fake) = fixture_trash();
    let root = app.panels[0].cwd.clone();
    trash_files(&fake, &[root.join("f.txt")]);
    enter_trash(&mut app);
    press(&mut app, KeyCode::Tab);
    enter_trash(&mut app);
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::Enter);
    wait_idle(&mut app);
    assert!(view_names(&app, 1).is_empty(), "other panel is stale");
}

// ---- macOS mode: no in-panel view, Finder does the work ----

#[test]
fn mac_alt_f8_opens_the_os_trash_on_a_worker() {
    let released = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let fake = FakeTrash::mac();
    *fake.open_gate.lock().unwrap() = Some(Arc::clone(&released));
    let (_t, mut app, fake) = fixture_with(fake);
    alt_f8(&mut app);
    assert!(app.task.is_some(), "open runs as a background task");
    assert_eq!(app.status.as_deref(), Some("휴지통 여는 중…"));
    assert_eq!(fake.open_calls.load(Ordering::SeqCst), 0);
    press(&mut app, KeyCode::Down); // UI stays responsive
    released.store(true, Ordering::SeqCst);
    wait_idle(&mut app);
    assert_eq!(fake.open_calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        app.status.as_deref(),
        Some("Finder 휴지통을 열었음 · 복원은 '되돌려 놓기'")
    );
}

#[test]
fn mac_alt_f8_opens_the_os_trash_instead_of_a_view() {
    let (_t, mut app, fake) = fixture_with(FakeTrash::mac());
    alt_f8(&mut app);
    wait_idle(&mut app);
    assert_eq!(fake.open_calls.load(Ordering::SeqCst), 1);
    assert!(app.trash_views[0].is_none());
    assert!(app.task.is_none());
    assert_eq!(fake.list_calls.load(Ordering::SeqCst), 0);
    assert_eq!(
        app.status.as_deref(),
        Some("Finder 휴지통을 열었음 · 복원은 '되돌려 놓기'")
    );
}

#[test]
fn f8_then_ctrl_z_on_mac_opens_the_trash_and_consumes_the_op() {
    let (_t, mut app, fake) = fixture_with(FakeTrash::mac());
    let root = app.panels[0].cwd.clone();
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down); // f.txt
    press(&mut app, KeyCode::F(8));
    press(&mut app, KeyCode::Enter);
    wait_idle(&mut app);
    assert_eq!(app.undo.len(), 1);
    ctrl_z(&mut app);
    wait_idle(&mut app);
    assert_eq!(fake.open_calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        app.status.as_deref(),
        Some("Finder 휴지통에서 '되돌려 놓기'로 복원하세요")
    );
    assert_eq!(app.undo.len(), 0, "op consumed");
    assert!(!root.join("f.txt").exists(), "hdir restores nothing itself");
    assert!(fake.restore_calls.lock().unwrap().is_empty());
}

// ---- Linux mode: Ctrl+Z after F8 ----

#[test]
fn f8_then_ctrl_z_restores_the_trashed_items_via_the_backend() {
    let (tmp, mut app, fake) = fixture_trash();
    let root = app.panels[0].cwd.clone();
    press(&mut app, KeyCode::Down); // adir
    press(&mut app, KeyCode::Char(' ')); // select adir, cursor f.txt
    press(&mut app, KeyCode::Char(' ')); // select f.txt
    press(&mut app, KeyCode::F(8));
    press(&mut app, KeyCode::Char('y'));
    wait_idle(&mut app);
    assert!(!root.join("f.txt").exists() && !root.join("adir").exists());
    assert_eq!(app.undo.len(), 1);
    assert_eq!(fake.count(), 2);
    ctrl_z(&mut app);
    wait_idle(&mut app);
    assert!(root.join("f.txt").exists() && root.join("adir").is_dir());
    assert_eq!(app.status.as_deref(), Some("되돌림: 휴지통 복원 2개"));
    assert_eq!(fake.count(), 0);
    assert_eq!(fake.open_calls.load(Ordering::SeqCst), 0);
    settle(&mut app);
    let _ = tmp;
}

#[test]
fn f8_without_listing_warns_no_undo_info_and_pushes_no_undo_op() {
    let (_t, mut app, fake) = fixture_trash();
    let root = app.panels[0].cwd.clone();
    *fake.fail_list.lock().unwrap() = Some("busy".into());
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down); // f.txt
    press(&mut app, KeyCode::F(8));
    press(&mut app, KeyCode::Enter);
    wait_idle(&mut app);
    assert!(!root.join("f.txt").exists(), "still trashed");
    let s = app.status.clone().unwrap();
    assert!(
        s.contains("휴지통: 1개") && s.contains("되돌리기 정보 없음"),
        "{s}"
    );
    assert_eq!(app.undo.len(), 0);
}

#[test]
fn ctrl_z_after_trash_collision_reports_keeps_file_and_retry() {
    let (tmp, mut app, fake) = fixture_trash();
    let root = app.panels[0].cwd.clone();
    for _ in 0..3 {
        press(&mut app, KeyCode::Down);
    }
    press(&mut app, KeyCode::F(8)); // g.txt
    press(&mut app, KeyCode::Char('y'));
    wait_idle(&mut app);
    fs::write(root.join("g.txt"), "new").unwrap();
    ctrl_z(&mut app);
    wait_idle(&mut app);
    let s = app.status.clone().unwrap();
    assert!(
        s.contains("원래 위치에 같은 이름이 있어 건너뜀")
            && s.contains(&root.join("g.txt").to_string_lossy().into_owned()),
        "{s}"
    );
    assert_eq!(fs::read_to_string(root.join("g.txt")).unwrap(), "new");
    assert_eq!(app.undo.len(), 1, "failed item kept for retry");
    assert_eq!(fake.count(), 1);
    let _ = tmp;
}
