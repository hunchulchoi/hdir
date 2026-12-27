//! HDIR-8/10: new folder, rename, trash, undo.

use super::*;

#[test]
fn f7_creates_korean_dir_and_moves_cursor() {
    let (tmp, mut app, _f) = fixture_trash();
    press(&mut app, KeyCode::F(7));
    assert!(app.dialog.is_some());
    type_str(&mut app, "새폴더");
    press(&mut app, KeyCode::Enter);
    wait_idle(&mut app);
    assert!(app.dialog.is_none());
    assert!(tmp.path().join("새폴더").is_dir());
    settle(&mut app);
    assert_eq!(name_at(&app, 0), "새폴더");
    assert_eq!(app.status.as_deref(), Some("폴더 생성: 새폴더"));
}

#[test]
fn f7_esc_cancels() {
    let (tmp, mut app, _f) = fixture_trash();
    press(&mut app, KeyCode::F(7));
    type_str(&mut app, "zz");
    press(&mut app, KeyCode::Esc);
    assert!(app.dialog.is_none());
    assert!(!tmp.path().join("zz").exists());
    assert_eq!(app.status, None);
}

#[test]
fn f7_mkdir_runs_on_worker_then_focuses_new_dir() {
    let (tmp, mut app, _f) = fixture_trash();
    press(&mut app, KeyCode::F(7));
    type_str(&mut app, "새폴더");
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.status.as_deref(), Some("폴더 생성 중…"));
    assert!(app.task.is_some());
    wait_idle(&mut app);
    settle(&mut app);
    assert!(tmp.path().join("새폴더").is_dir());
    assert_eq!(app.status.as_deref(), Some("폴더 생성: 새폴더"));
    assert_eq!(app.undo.len(), 1);
    assert_eq!(app.active_panel().current().unwrap().os_name, "새폴더");
}

fn shift_f7(app: &mut App) {
    app.handle_key(KeyEvent::new(KeyCode::F(7), KeyModifiers::SHIFT));
}

#[test]
fn shift_f7_makes_an_empty_file_puts_the_cursor_on_it_and_is_undoable() {
    let (tmp, mut app, _f) = fixture_trash();
    shift_f7(&mut app);
    assert!(draw_text(&mut app, 80, 24).contains("새 파일"));
    type_str(&mut app, "메모.txt");
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.status.as_deref(), Some("파일 생성 중…"));
    assert!(app.task.is_some(), "runs on a worker");
    wait_idle(&mut app);
    settle(&mut app);
    let p = tmp.path().join("메모.txt");
    assert_eq!(fs::read(&p).unwrap(), b"");
    assert_eq!(app.status.as_deref(), Some("파일 생성: 메모.txt"));
    assert_eq!(app.active_panel().current().unwrap().os_name, "메모.txt");
    app.handle_key(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::CONTROL));
    wait_idle(&mut app);
    assert!(!p.exists());
    assert_eq!(
        app.status.as_deref(),
        Some("되돌림: 파일 생성 취소 메모.txt")
    );
}

#[test]
fn shift_f7_never_replaces_and_esc_cancels() {
    let (tmp, mut app, _f) = fixture_trash();
    fs::write(tmp.path().join("있음.txt"), "kept").unwrap();
    shift_f7(&mut app);
    type_str(&mut app, "있음.txt");
    press(&mut app, KeyCode::Enter);
    wait_idle(&mut app);
    assert!(app.status.as_deref().unwrap().starts_with("오류"));
    assert_eq!(fs::read(tmp.path().join("있음.txt")).unwrap(), b"kept");
    assert!(app.undo.is_empty());
    shift_f7(&mut app);
    type_str(&mut app, "zz");
    press(&mut app, KeyCode::Esc);
    assert!(app.dialog.is_none());
    assert!(!tmp.path().join("zz").exists());
}

#[test]
fn f2_rename_runs_on_worker() {
    let (tmp, mut app, _f) = fixture_trash();
    press(&mut app, KeyCode::End);
    press(&mut app, KeyCode::F(2));
    for _ in 0..5 {
        press(&mut app, KeyCode::Backspace);
    }
    type_str(&mut app, "z.txt");
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.status.as_deref(), Some("이름 변경 중…"));
    assert!(app.task.is_some());
    wait_idle(&mut app);
    settle(&mut app);
    assert!(tmp.path().join("z.txt").exists());
    assert_eq!(app.undo.len(), 1);
    assert_eq!(app.status.as_deref(), Some("이름 변경: z.txt"));
}

#[test]
fn mkdir_is_refused_while_another_task_runs() {
    let (tmp, mut app, _f) = fixture_trash();
    let (_tx, rx) = std::sync::mpsc::channel();
    app.task = Some(BgTask {
        rx,
        kind: BgKind::Undo,
    });
    press(&mut app, KeyCode::F(7));
    type_str(&mut app, "nope");
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.status.as_deref(), Some("작업 진행 중"));
    assert!(!tmp.path().join("nope").exists());
}

#[test]
fn f7_invalid_name_sets_error() {
    let (_t, mut app, _f) = fixture_trash();
    press(&mut app, KeyCode::F(7));
    type_str(&mut app, "a/b");
    press(&mut app, KeyCode::Enter);
    wait_idle(&mut app);
    assert!(app.dialog.is_none());
    assert!(app.status.as_deref().unwrap().starts_with("오류:"));
}

#[test]
fn f2_renames_file() {
    let (tmp, mut app, _f) = fixture_trash();
    press(&mut app, KeyCode::End); // g.txt
    press(&mut app, KeyCode::Up); // f.txt
    press(&mut app, KeyCode::F(2));
    match &app.dialog.as_ref().unwrap().0 {
        crate::dialog::Dialog::Input { value, .. } => assert_eq!(value, "f.txt"),
        d => panic!("{d:?}"),
    }
    for _ in 0..5 {
        press(&mut app, KeyCode::Backspace);
    }
    type_str(&mut app, "h.txt");
    press(&mut app, KeyCode::Enter);
    wait_idle(&mut app);
    assert!(!tmp.path().join("f.txt").exists());
    assert!(tmp.path().join("h.txt").exists());
    settle(&mut app);
    assert_eq!(name_at(&app, 0), "h.txt");
}

#[test]
fn shift_f6_also_renames() {
    let (_t, mut app, _f) = fixture_trash();
    press(&mut app, KeyCode::Down);
    app.handle_key(KeyEvent::new_with_kind(
        KeyCode::F(6),
        KeyModifiers::SHIFT,
        KeyEventKind::Press,
    ));
    assert!(app.dialog.is_some());
}

#[test]
fn f2_on_parent_does_nothing() {
    let (_t, mut app, _f) = fixture_trash();
    press(&mut app, KeyCode::F(2));
    assert!(app.dialog.is_none());
}

#[test]
fn f2_rename_to_existing_errors() {
    let (tmp, mut app, _f) = fixture_trash();
    press(&mut app, KeyCode::End); // g.txt
    press(&mut app, KeyCode::F(2));
    for _ in 0..5 {
        press(&mut app, KeyCode::Backspace);
    }
    type_str(&mut app, "f.txt");
    press(&mut app, KeyCode::Enter);
    wait_idle(&mut app);
    assert!(app.status.as_deref().unwrap().starts_with("오류:"));
    assert!(tmp.path().join("g.txt").exists());
}

#[test]
fn f8_trashes_selection_after_confirm() {
    let (tmp, mut app, fake) = fixture_trash();
    let root = app.panels[0].cwd.clone();
    press(&mut app, KeyCode::Char(' ')); // on .. : no-op select, moves to adir
    press(&mut app, KeyCode::Char(' ')); // adir
    press(&mut app, KeyCode::Char(' ')); // f.txt
    press(&mut app, KeyCode::F(8));
    assert!(app.dialog.is_some());
    press(&mut app, KeyCode::Enter);
    assert!(app.dialog.is_none());
    wait_idle(&mut app);
    let got = fake.trashed.lock().unwrap().clone();
    assert_eq!(got, vec![root.join("adir"), root.join("f.txt")]);
    assert!(app.panels[0].selected.is_empty());
    assert_eq!(app.status.as_deref(), Some("휴지통: 2개"));
    let _ = tmp;
}

#[test]
fn an_ordinary_dialog_answers_keys_read_in_a_burst_as_before() {
    let (_t, mut app, fake) = fixture_trash();
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::F(8));
    assert!(app.dialog.is_some());
    // the Enter was read together with the F8 (type-ahead): only the red
    // question waits for a calm moment, this one answers at once
    app.burst = true;
    press(&mut app, KeyCode::Enter);
    app.burst = false;
    assert!(app.dialog.is_none());
    wait_idle(&mut app);
    assert_eq!(fake.trashed.lock().unwrap().len(), 1);
}

#[test]
fn f8_cancel_with_n() {
    let (_t, mut app, fake) = fixture_trash();
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::F(8));
    press(&mut app, KeyCode::Char('n'));
    assert!(app.dialog.is_none());
    assert!(fake.trashed.lock().unwrap().is_empty());
}

#[test]
fn f8_on_parent_no_dialog() {
    let (_t, mut app, _f) = fixture_trash();
    press(&mut app, KeyCode::F(8));
    assert!(app.dialog.is_none());
}

#[test]
fn dialog_captures_keys() {
    let (_t, mut app, _f) = fixture_trash();
    press(&mut app, KeyCode::F(7));
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Char('q'));
    assert!(app.running);
    assert_eq!(app.panels[0].cursor, 0);
    assert!(app.dialog.is_some());
}

#[test]
fn other_panel_same_cwd_reloads_after_mkdir() {
    let (_t, mut app, _f) = fixture_trash();
    press(&mut app, KeyCode::F(7));
    type_str(&mut app, "nd");
    press(&mut app, KeyCode::Enter);
    wait_idle(&mut app);
    settle(&mut app);
    assert!(app.panels[1].entries.iter().any(|e| e.name == "nd"));
}

#[test]
fn draw_with_dialog_shows_title() {
    let (_t, mut app, _f) = fixture_trash();
    press(&mut app, KeyCode::F(7));
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal.draw(|f| app.draw(f)).unwrap();
    let buf = terminal.backend().buffer();
    let mut text = String::new();
    for y in 0..buf.area.height {
        let mut x = 0;
        while x < buf.area.width {
            let sym = buf[(x, y)].symbol();
            text.push_str(sym);
            x += unicode_width::UnicodeWidthStr::width(sym).max(1) as u16;
        }
    }
    assert!(text.contains("새 폴더"));
}

#[test]
fn ctrl_z_undoes_f7_mkdir_and_reloads() {
    let (tmp, mut app, _f) = fixture_trash();
    press(&mut app, KeyCode::F(7));
    type_str(&mut app, "새폴더");
    press(&mut app, KeyCode::Enter);
    wait_idle(&mut app);
    assert!(tmp.path().join("새폴더").is_dir());
    settle(&mut app);
    assert!(app.panels[0].entries.iter().any(|e| e.name == "새폴더"));
    assert!(app.panels[1].entries.iter().any(|e| e.name == "새폴더"));
    ctrl_z(&mut app);
    wait_idle(&mut app);
    settle(&mut app);
    assert!(!tmp.path().join("새폴더").exists());
    assert!(app.panels[0].entries.iter().all(|e| e.name != "새폴더"));
    assert!(app.panels[1].entries.iter().all(|e| e.name != "새폴더"));
    assert_eq!(app.status.as_deref(), Some("되돌림: 폴더 생성 취소 새폴더"));
}

#[test]
fn ctrl_z_undoes_f2_rename() {
    let (tmp, mut app, _f) = fixture_trash();
    press(&mut app, KeyCode::End);
    press(&mut app, KeyCode::Up); // f.txt
    press(&mut app, KeyCode::F(2));
    for _ in 0..5 {
        press(&mut app, KeyCode::Backspace);
    }
    type_str(&mut app, "h.txt");
    press(&mut app, KeyCode::Enter);
    wait_idle(&mut app);
    settle(&mut app);
    for panel in &app.panels {
        assert!(panel.entries.iter().any(|e| e.name == "h.txt"));
    }
    ctrl_z(&mut app);
    wait_idle(&mut app);
    settle(&mut app);
    assert!(tmp.path().join("f.txt").exists());
    assert!(!tmp.path().join("h.txt").exists());
    for panel in &app.panels {
        assert!(panel.entries.iter().any(|e| e.name == "f.txt"));
        assert!(panel.entries.iter().all(|e| e.name != "h.txt"));
    }
}

#[test]
fn ctrl_z_after_f2_or_f6_leaves_a_file_that_took_the_name_alone() {
    for key in [KeyCode::F(2), KeyCode::F(6)] {
        let (tmp, mut app, _f) = fixture_trash();
        let new = if key == KeyCode::F(2) {
            press(&mut app, KeyCode::End);
            press(&mut app, KeyCode::Up); // f.txt
            press(&mut app, key);
            type_str(&mut app, "2");
            tmp.path().join("f.txt2")
        } else {
            let dest = tmp.path().join("adir");
            app.panels[1] = Panel::new(dest.clone());
            press(&mut app, KeyCode::End);
            press(&mut app, KeyCode::Up);
            press(&mut app, key);
            dest.join("f.txt")
        };
        press(&mut app, KeyCode::Enter);
        wait_idle(&mut app);
        fs::rename(&new, tmp.path().join("kept")).unwrap();
        fs::write(&new, "another file").unwrap();
        ctrl_z(&mut app);
        wait_idle(&mut app);
        assert_eq!(fs::read_to_string(&new).unwrap(), "another file");
        let name = new.file_name().unwrap().to_string_lossy().into_owned();
        let said = app.status.clone().unwrap();
        assert!(said.ends_with(&format!(": {name}")), "{said}");
        assert!(app.undo.is_empty(), "{key:?}: nothing to try again");
    }
}

#[test]
fn ctrl_z_empty_stack_status() {
    let (_t, mut app, _f) = fixture_trash();
    ctrl_z(&mut app);
    wait_idle(&mut app);
    assert_eq!(app.status.as_deref(), Some("되돌릴 작업 없음"));
}
