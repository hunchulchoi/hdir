//! Where the cursor goes after something is deleted: through the keys, the
//! trash fake and the real job runner, in temporary folders only.

use super::*;
use std::time::{Duration, Instant};

/// Until nothing runs and both panels show what is there now.
fn settle_all(app: &mut App) {
    let start = Instant::now();
    loop {
        app.tick();
        if app.job.is_none() && app.task.is_none() && app.panels.iter().all(|p| p.loading.is_none())
        {
            return;
        }
        assert!(start.elapsed() < Duration::from_secs(10), "did not settle");
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn name_at(app: &App, idx: usize) -> String {
    app.panels[idx].current().unwrap().name.clone()
}

/// Both panels on a folder with `d/sub/`, and f01..f40 in the left one.
fn forty() -> (TempDir, App, Fake, PathBuf) {
    let (t, mut app, fake) = fixture_trash();
    let root = app.panels[0].cwd.clone();
    fs::remove_dir(root.join("adir")).unwrap();
    fs::remove_file(root.join("f.txt")).unwrap();
    fs::remove_file(root.join("g.txt")).unwrap();
    for i in 1..41 {
        fs::write(root.join(format!("f{i:02}")), "").unwrap();
    }
    app.panels[0].reload();
    app.panels[1].reload();
    (t, app, fake, root)
}

#[test]
fn f8_on_a_block_around_the_cursor_leaves_it_on_the_next_file() {
    let (_t, mut app, fake, _root) = forty();
    for i in 15..20 {
        app.panels[0].selected.insert(format!("f{i}").into());
    }
    app.panels[0].cursor = 18;
    press(&mut app, KeyCode::F(8));
    press(&mut app, KeyCode::Enter);
    settle_all(&mut app);
    assert_eq!(fake.count(), 5);
    assert_eq!(name_at(&app, 0), "f20");
    assert_eq!(app.panels[0].entries.len(), 36);
}

/// Panel 1 goes into `d/sub`, panel 0 stays on `d`'s folder, cursor on `d`.
fn other_panel_inside() -> (TempDir, App, PathBuf) {
    let (t, mut app, _fake) = fixture_trash();
    let root = app.panels[0].cwd.clone();
    fs::create_dir_all(root.join("d/sub dir")).unwrap();
    app.panels[0].reload();
    app.panels[1] = Panel::new(root.join("d/sub dir"));
    let at = app.panels[0].entries.iter().position(|e| e.name == "d");
    app.panels[0].cursor = at.unwrap();
    (t, app, root)
}

#[test]
fn a_panel_inside_a_trashed_folder_shows_the_folder_above_it() {
    let (_t, mut app, root) = other_panel_inside();
    press(&mut app, KeyCode::F(8));
    press(&mut app, KeyCode::Enter);
    settle_all(&mut app);
    assert_eq!(app.panels[1].cwd, root);
    assert!(app.panels[1].error.is_none());
    assert_ne!(name_at(&app, 1), "..");
    assert_eq!(name_at(&app, 0), "f.txt", "the next one below `d`");
}

#[test]
fn a_panel_inside_a_moved_folder_shows_the_folder_above_it() {
    let (t, mut app, root) = other_panel_inside();
    let away = t.path().join("adir");
    press(&mut app, KeyCode::F(6));
    type_over(&mut app, away.to_str().unwrap());
    press(&mut app, KeyCode::Enter);
    settle_all(&mut app);
    assert!(away.join("d").exists());
    assert_eq!(app.panels[1].cwd, root);
}

#[test]
fn a_panel_inside_a_permanently_deleted_folder_shows_the_folder_above_it() {
    let (_t, mut app, root) = other_panel_inside();
    press_mods(&mut app, KeyCode::F(8), KeyModifiers::SHIFT);
    perm_delete::use_fake_time(&mut app);
    press(&mut app, KeyCode::Char('y'));
    let start = Instant::now();
    while !app.perm_ready() {
        assert!(start.elapsed() < Duration::from_secs(10), "no records");
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
    perm_delete::later(1000);
    press(&mut app, KeyCode::Enter);
    assert!(app.dialog.is_none(), "{:?}", app.status);
    settle_all(&mut app);
    assert!(!root.join("d").exists());
    assert_eq!(app.panels[1].cwd, root);
}

/// Replace the text of the open prompt.
fn type_over(app: &mut App, s: &str) {
    press_mods(app, KeyCode::Char('u'), KeyModifiers::CONTROL);
    for _ in 0..200 {
        press(app, KeyCode::Backspace);
    }
    type_str(app, s);
}
