use super::*;
use crate::rename_view::{FIND, REPLACE};

/// `.., adir, bdir, a.txt, b c.txt, 한글 파일.txt`
fn rename_app() -> (TempDir, App) {
    let (t, mut app) = fixture();
    for (n, body) in [("a.txt", "A"), ("b c.txt", "B"), ("한글 파일.txt", "K")] {
        fs::write(t.path().join(n), body).unwrap();
    }
    app.panels[0].reload();
    (t, app)
}

fn ctrl_r(app: &mut App) {
    press_mods(app, KeyCode::Char('r'), KeyModifiers::CONTROL);
}

fn select(app: &mut App, names: &[&str]) {
    for n in names {
        cursor_to(app, n);
        press(app, KeyCode::Char(' '));
    }
}

fn set_field(app: &mut App, i: usize, text: &str) {
    app.rename.as_mut().unwrap().focus = i;
    press_mods(app, KeyCode::Char('u'), KeyModifiers::CONTROL);
    type_str(app, text);
}

fn shown(app: &App) -> Vec<String> {
    app.panels[0]
        .entries
        .iter()
        .map(|e| e.name.clone())
        .collect()
}

/// Ctrl+R, a template, Enter, and wait until the panel shows the result.
fn rename_all(app: &mut App, template: &str) {
    ctrl_r(app);
    set_field(app, 0, template);
    press(app, KeyCode::Enter);
    settle_task(app);
    settle(app);
}

#[test]
fn it_opens_on_the_selection_in_panel_order() {
    let (_t, mut app) = rename_app();
    // selected in the opposite order of the panel
    select(&mut app, &["한글 파일.txt", "a.txt", "adir"]);
    ctrl_r(&mut app);
    let f = app.rename.as_ref().expect("form");
    let olds: Vec<&str> = f.plan.rows.iter().map(|r| r.old.as_str()).collect();
    assert_eq!(olds, ["adir", "a.txt", "한글 파일.txt"]);
    assert_eq!(f.panel, 0);
}

#[test]
fn without_a_selection_it_takes_the_cursor_entry_and_never_the_parent_row() {
    let (_t, mut app) = rename_app();
    ctrl_r(&mut app);
    assert!(app.rename.is_none(), "the cursor is on ..");
    assert!(app.status.is_some());
    cursor_to(&mut app, "b c.txt");
    press_mods(&mut app, KeyCode::Char('r'), KeyModifiers::ALT);
    let f = app.rename.as_ref().expect("Alt+R opens it too");
    assert_eq!(f.plan.rows.len(), 1);
    assert_eq!(f.plan.rows[0].old, "b c.txt");
}

#[test]
fn the_preview_shows_old_arrow_new_on_every_keystroke() {
    let (_t, mut app) = rename_app();
    select(&mut app, &["a.txt", "b c.txt", "한글 파일.txt"]);
    ctrl_r(&mut app);
    set_field(&mut app, 0, "pic_[C].[E]");
    let text = draw_text(&mut app, 80, 20);
    assert!(text.contains("a.txt → pic_1.txt"), "{text}");
    assert!(text.contains("b c.txt → pic_2.txt"), "{text}");
    assert!(text.contains("한글 파일.txt → pic_3.txt"), "{text}");
    press(&mut app, KeyCode::Backspace);
    let text = draw_text(&mut app, 80, 20);
    assert!(text.contains("a.txt → pic_1.[E"), "{text}");
}

#[test]
fn find_and_replace_fields_change_the_preview() {
    let (_t, mut app) = rename_app();
    select(&mut app, &["b c.txt"]);
    ctrl_r(&mut app);
    set_field(&mut app, FIND, " ");
    set_field(&mut app, REPLACE, "_");
    let text = draw_text(&mut app, 80, 20);
    assert!(text.contains("b c.txt → b_c.txt"), "{text}");
}

#[test]
fn a_conflict_blocks_enter() {
    let (t, mut app) = rename_app();
    select(&mut app, &["a.txt", "b c.txt"]);
    ctrl_r(&mut app);
    set_field(&mut app, 0, "same.[E]");
    press(&mut app, KeyCode::Enter);
    assert!(app.rename.is_some(), "still open");
    assert!(app.task.is_none());
    assert!(t.path().join("a.txt").exists() && t.path().join("b c.txt").exists());
    let text = draw_text(&mut app, 80, 20);
    assert!(text.contains("✗"), "{text}");
}

#[test]
fn a_name_taken_by_an_entry_outside_the_selection_blocks_enter() {
    let (t, mut app) = rename_app();
    select(&mut app, &["a.txt"]);
    ctrl_r(&mut app);
    set_field(&mut app, 0, "b c.txt");
    press(&mut app, KeyCode::Enter);
    assert!(app.rename.is_some() && app.task.is_none());
    assert_eq!(fs::read_to_string(t.path().join("b c.txt")).unwrap(), "B");
}

#[test]
fn enter_applies_off_the_ui_thread_and_the_panel_shows_the_new_names() {
    let (t, mut app) = rename_app();
    select(&mut app, &["a.txt", "b c.txt"]);
    cursor_to(&mut app, "b c.txt");
    ctrl_r(&mut app);
    set_field(&mut app, 0, "n[C].[E]");
    press(&mut app, KeyCode::Enter);
    assert!(app.rename.is_none(), "the form closed");
    assert!(app.task.is_some(), "a worker runs it");
    settle_task(&mut app);
    settle(&mut app);
    assert_eq!(
        shown(&app),
        [
            "..",
            "adir",
            "bdir",
            "f.txt",
            "n1.txt",
            "n2.txt",
            "한글 파일.txt"
        ]
    );
    assert_eq!(fs::read_to_string(t.path().join("n1.txt")).unwrap(), "A");
    assert_eq!(fs::read_to_string(t.path().join("n2.txt")).unwrap(), "B");
    assert!(!t.path().join("a.txt").exists());
    // the cursor follows the renamed current item
    assert_eq!(name_at(&app, 0), "n2.txt");
    // the selection follows too
    let mut sel: Vec<String> = app.panels[0]
        .selected
        .iter()
        .map(|n| n.to_string_lossy().into_owned())
        .collect();
    sel.sort();
    assert_eq!(sel, ["n1.txt", "n2.txt"]);
    assert!(app.status.as_deref().is_some_and(|s| s.contains('2')));
}

#[test]
fn folders_are_renamed_too_and_one_ctrl_z_undoes_the_whole_batch() {
    let (t, mut app) = rename_app();
    select(&mut app, &["adir", "a.txt", "bdir"]);
    rename_all(&mut app, "x[C]");
    assert_eq!(
        shown(&app),
        ["..", "x1", "x2", "b c.txt", "f.txt", "x3", "한글 파일.txt"]
    );
    assert!(t.path().join("x1/inner.txt").exists());
    assert_eq!(app.undo.len(), 1, "one undo step");
    press_mods(&mut app, KeyCode::Char('z'), KeyModifiers::CONTROL);
    settle_task(&mut app);
    settle(&mut app);
    assert_eq!(
        shown(&app),
        [
            "..",
            "adir",
            "bdir",
            "a.txt",
            "b c.txt",
            "f.txt",
            "한글 파일.txt"
        ]
    );
    assert!(t.path().join("adir/inner.txt").exists());
    assert!(app.undo.is_empty());
}

#[test]
fn a_chain_of_names_is_applied_in_a_safe_order() {
    // 1 -> 2 while 2 -> 3: the end has to move first
    let (t, mut app) = rename_app();
    fs::write(t.path().join("1"), "one").unwrap();
    fs::write(t.path().join("2"), "two").unwrap();
    app.panels[0].reload();
    select(&mut app, &["1", "2"]);
    ctrl_r(&mut app);
    set_field(&mut app, 0, "[C]");
    // start at 2: 1 -> 2 and 2 -> 3 (a chain)
    app.rename.as_mut().unwrap().focus = crate::rename_view::START;
    press_mods(&mut app, KeyCode::Char('u'), KeyModifiers::CONTROL);
    type_str(&mut app, "2");
    press(&mut app, KeyCode::Enter);
    settle_task(&mut app);
    settle(&mut app);
    assert_eq!(fs::read_to_string(t.path().join("2")).unwrap(), "one");
    assert_eq!(fs::read_to_string(t.path().join("3")).unwrap(), "two");
    assert!(!t.path().join("1").exists());
    let mut sel: Vec<String> = app.panels[0]
        .selected
        .iter()
        .map(|n| n.to_string_lossy().into_owned())
        .collect();
    sel.sort();
    assert_eq!(sel, ["2", "3"], "the selection follows the chain");
}

#[test]
fn a_failing_rename_rolls_back_and_says_so() {
    let (t, mut app) = rename_app();
    // a hidden file the listing does not show is in the way of the second
    fs::write(t.path().join(".2"), "H").unwrap();
    app.panels[0].reload();
    select(&mut app, &["a.txt", "b c.txt"]);
    ctrl_r(&mut app);
    set_field(&mut app, 0, ".[C]");
    assert!(
        app.rename.as_ref().unwrap().plan.ready(),
        "the form cannot see .2"
    );
    press(&mut app, KeyCode::Enter);
    settle_task(&mut app);
    settle(&mut app);
    assert!(app.status.as_deref().is_some_and(|s| s.contains("오류")));
    assert!(
        t.path().join("a.txt").exists(),
        "the first rename was put back"
    );
    assert!(t.path().join("b c.txt").exists());
    assert!(!t.path().join(".1").exists());
    assert_eq!(fs::read_to_string(t.path().join(".2")).unwrap(), "H");
    assert!(app.undo.is_empty(), "nothing to undo");
}

#[test]
fn a_failed_rollback_opens_a_dialog_listing_what_is_left() {
    use crate::rename::BatchError;
    let (_t, mut app) = rename_app();
    let e = BatchError {
        message: "boom · left: x (y)".into(),
        cause: "boom".into(),
        rolled_back: false,
        stranded: vec![
            (".hdir-rename-a 한글.1.tmp".into(), "a 한글".into()),
            ("x".into(), "y".into()),
        ],
        moved: Vec::new(),
    };
    app.task = Some(BgTask {
        rx: {
            let (tx, rx) = std::sync::mpsc::channel();
            tx.send(BgResult::MultiRename(Err(e))).unwrap();
            rx
        },
        kind: BgKind::MultiRename {
            panel: 0,
            dir: app.panels[0].cwd.clone(),
            pairs: vec![("a".into(), "b".into())],
            focus: None,
        },
    });
    settle_task(&mut app);
    let (dlg, _) = app.dialog.as_ref().expect("a dialog that cannot be missed");
    let Dialog::Confirm { message, .. } = dlg else {
        panic!("{dlg:?}");
    };
    let all = message.join("\n");
    assert!(
        all.contains(".hdir-rename-a 한글.1.tmp") && all.contains("a 한글"),
        "{all}"
    );
    assert!(all.contains("x") && all.contains("boom"), "{all}");
    assert_eq!(all.matches("boom").count(), 1, "the bare error: {all}");
    assert!(app.undo.is_empty());
    press(&mut app, KeyCode::Enter);
    assert!(app.dialog.is_none());
}

fn failed_batch_task(app: &mut App) {
    use crate::rename::BatchError;
    let e = BatchError {
        message: "boom · left".into(),
        cause: "boom".into(),
        rolled_back: false,
        stranded: vec![("t".into(), "o".into())],
        moved: Vec::new(),
    };
    let (tx, rx) = std::sync::mpsc::channel();
    tx.send(BgResult::MultiRename(Err(e))).unwrap();
    app.task = Some(BgTask {
        rx,
        kind: BgKind::MultiRename {
            panel: 0,
            dir: app.panels[0].cwd.clone(),
            pairs: vec![],
            focus: None,
        },
    });
}

#[test]
fn an_open_dialog_is_not_replaced_by_the_failure_notice() {
    let (_t, mut app) = rename_app();
    app.dialog = Some((
        Dialog::confirm("other", vec!["keep me".into()]),
        PendingAction::Notice,
    ));
    failed_batch_task(&mut app);
    settle_task(&mut app);
    let (Dialog::Confirm { title, .. }, _) = app.dialog.as_ref().unwrap() else {
        panic!()
    };
    assert_eq!(title, "other");
    let status = app.status.as_deref().unwrap();
    assert!(status.contains("o") && status.contains("t"), "{status}");
}

#[test]
fn a_stranded_undo_opens_the_same_dialog() {
    let (_t, mut app) = rename_app();
    app.undo_runner = Arc::new(|_| crate::undo::UndoApplied {
        anew: Vec::new(),
        message: Err("Cannot undo: boom".into()),
        retry: None,
        stranded: vec![(".hdir-rename-a.1.tmp".into(), "a".into())],
        moved: Vec::new(),
        back: Vec::new(),
    });
    app.undo.push(UndoOp::BatchRename {
        dir: app.panels[0].cwd.clone(),
        pairs: vec![("a".into(), "b".into())],
        marks: Default::default(),
    });
    press_mods(&mut app, KeyCode::Char('z'), KeyModifiers::CONTROL);
    settle_task(&mut app);
    let (Dialog::Confirm { message, .. }, PendingAction::Notice) =
        app.dialog.as_ref().expect("dialog")
    else {
        panic!()
    };
    let all = message.join("\n");
    assert!(
        all.contains(".hdir-rename-a.1.tmp → a") && all.contains("boom"),
        "{all}"
    );
    assert!(app.undo.is_empty());
}

#[test]
fn a_clean_rollback_needs_no_dialog() {
    use crate::rename::BatchError;
    let (_t, mut app) = rename_app();
    let e = BatchError {
        message: "boom".into(),
        cause: "boom".into(),
        rolled_back: true,
        stranded: Vec::new(),
        moved: Vec::new(),
    };
    app.task = Some(BgTask {
        rx: {
            let (tx, rx) = std::sync::mpsc::channel();
            tx.send(BgResult::MultiRename(Err(e))).unwrap();
            rx
        },
        kind: BgKind::MultiRename {
            panel: 0,
            dir: app.panels[0].cwd.clone(),
            pairs: vec![],
            focus: None,
        },
    });
    settle_task(&mut app);
    assert!(app.dialog.is_none());
    assert!(app.status.as_deref().is_some_and(|s| s.contains("boom")));
}

#[test]
fn esc_closes_without_touching_anything() {
    let (t, mut app) = rename_app();
    select(&mut app, &["a.txt"]);
    ctrl_r(&mut app);
    set_field(&mut app, 0, "zzz");
    press(&mut app, KeyCode::Esc);
    assert!(app.rename.is_none() && app.task.is_none());
    assert!(t.path().join("a.txt").exists());
    assert!(
        app.panels[0]
            .selected
            .contains(std::ffi::OsStr::new("a.txt"))
    );
    assert!(app.undo.is_empty());
}

#[test]
fn keys_do_not_reach_the_panel_while_the_form_is_open() {
    let (_t, mut app) = rename_app();
    select(&mut app, &["a.txt"]);
    let before = app.panels[0].cursor;
    ctrl_r(&mut app);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::F(8));
    press(&mut app, KeyCode::Char('q'));
    assert!(app.running && app.dialog.is_none());
    assert_eq!(app.panels[0].cursor, before);
    assert_eq!(app.rename.as_ref().unwrap().fields[0].value, "[N].[E]q");
}

#[test]
fn it_waits_while_another_operation_runs() {
    let (_t, mut app) = rename_app();
    select(&mut app, &["a.txt"]);
    ctrl_r(&mut app);
    set_field(&mut app, 0, "z.[E]");
    let (_tx, rx) = std::sync::mpsc::channel();
    app.task = Some(BgTask {
        rx,
        kind: BgKind::OpenOsTrash,
    });
    press(&mut app, KeyCode::Enter);
    assert!(app.rename.is_some(), "the form stays so nothing is lost");
    assert!(app.status.is_some());
}

#[test]
fn it_is_in_the_menu_and_the_help() {
    let (_t, mut app) = rename_app();
    app.open_main_menu();
    let items = menu_items(&app);
    assert_eq!(items.len(), MENU_SETTINGS + 1);
    assert!(items[MENU_RENAME].contains("\\ n"), "{items:?}");
    select(&mut app, &["a.txt"]);
    app.open_main_menu();
    for _ in 0..MENU_RENAME {
        press(&mut app, KeyCode::Down);
    }
    press(&mut app, KeyCode::Enter);
    assert!(app.rename.is_some());
    press(&mut app, KeyCode::Esc);
    let help =
        crate::help_table::to_lines(&crate::screen::help_sections(&app.settings.keymap)).join("\n");
    assert!(
        help.contains("Ctrl+R") && help.contains("이름 일괄 변경"),
        "{help}"
    );
}

#[test]
fn a_trailing_name_with_a_dot_and_dotfiles_keep_their_names_under_the_default_template() {
    let (t, mut app) = rename_app();
    fs::write(t.path().join(".bashrc"), "x").unwrap();
    fs::write(t.path().join("README"), "x").unwrap();
    press(&mut app, KeyCode::Char('.'));
    settle(&mut app);
    select(&mut app, &[".bashrc", "README"]);
    ctrl_r(&mut app);
    let f = app.rename.as_ref().unwrap();
    assert_eq!(f.plan.changes(), 0);
    assert!(f.plan.rows.iter().all(|r| r.problem.is_none()));
}
