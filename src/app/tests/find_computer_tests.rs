//! HDIR-501: a name on the whole computer, from the index of the system.

use super::*;
use crate::name_index::{Env, Tool};
use crate::session::CmdOutput;
use crate::testutil::{FakeCmd, fail, ok};

/// The app with an index that answers `answer`; the folder of the panel.
fn with_index(
    answer: impl Fn(&[String]) -> CmdOutput + Send + Sync + 'static,
) -> (TempDir, App, Arc<FakeCmd>) {
    let (t, mut app) = fixture();
    let cmd = FakeCmd::new(answer);
    app.index_env = Env {
        tool: Arc::new(|| Ok(Tool::Locate("/usr/bin/plocate".into()))),
        cmd: Arc::<FakeCmd>::clone(&cmd),
        databases: Vec::new(),
        marked: |_| false,
        everything: None,
    };
    (t, app, cmd)
}

fn type_text(app: &mut App, text: &str) {
    for c in text.chars() {
        press(app, KeyCode::Char(c));
    }
}

/// `\\ F`, the name, Enter, and the end of the search.
fn find(app: &mut App, name: &str) {
    press(app, KeyCode::Char('\\'));
    press(app, KeyCode::Char('F'));
    assert!(matches!(app.dialog, Some((_, PendingAction::FindComputer))));
    type_text(app, name);
    press(app, KeyCode::Enter);
    let start = Instant::now();
    while app.search.as_ref().is_some_and(|s| s.running()) {
        assert!(start.elapsed() < Duration::from_secs(30), "no end");
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// (The usual name of a temp folder is a hidden one.)
fn far_away() -> TempDir {
    tempfile::Builder::new().prefix("far").tempdir().unwrap()
}

/// An index that knows two files below `dir` (made here).
fn two_files(dir: &Path) -> String {
    let at = fs::canonicalize(dir).unwrap();
    fs::create_dir_all(at.join("deep/er")).unwrap();
    let files = ["deep/er/report 1.txt", "deep/report 2.txt"].map(|f| at.join(f));
    files.iter().for_each(|f| fs::write(f, "abc").unwrap());
    files.map(|f| format!("{}\0", f.display())).concat()
}

#[test]
fn a_name_is_found_far_from_the_panel_and_enter_goes_there() {
    let far = far_away();
    let said = two_files(far.path());
    let (_t, mut app, cmd) = with_index(move |_| ok(&said));
    find(&mut app, "report");
    assert_eq!(cmd.log.lock().unwrap()[0].last().unwrap(), "*report*");
    let text = draw_text(&mut app, 140, 20);
    assert!(text.contains("report @ 컴퓨터 전체 (plocate)"), "{text}");
    assert!(text.contains("2개 찾음"), "{text}");
    press(&mut app, KeyCode::Enter);
    settle(&mut app);
    assert!(app.search.is_none());
    let at = fs::canonicalize(far.path()).unwrap().join("deep/er");
    assert_eq!(app.active_panel().cwd, at);
    assert_eq!(app.active_panel().current().unwrap().name, "report 1.txt");
}

#[test]
fn without_a_name_it_asks_again_and_no_index_is_asked() {
    let (_t, mut app, cmd) = with_index(|_| ok(""));
    find(&mut app, "*");
    assert!(app.search.is_none());
    let Some((Dialog::Input { .. }, PendingAction::FindComputer)) = &app.dialog else {
        panic!("not asked again");
    };
    assert!(app.status.as_deref().unwrap().contains("이름을 적으세요"));
    // what was typed is still there
    type_text(&mut app, ".zz");
    press(&mut app, KeyCode::Enter);
    assert!(app.search.is_some());
    let start = Instant::now();
    while cmd.log.lock().unwrap().is_empty() {
        assert!(start.elapsed() < Duration::from_secs(30));
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(cmd.log.lock().unwrap()[0].last().unwrap(), "*.zz");
}

/// `\\ F report`, then Tab: the two files of `far` as a list in the panel.
fn listed(far: &Path) -> (TempDir, App, Fake) {
    let said = two_files(far);
    let (t, mut app, fake) = fixture_trash();
    // (a third one that is below the folder of the panel)
    let near = app.panels[0].cwd.join("adir/near report.txt");
    fs::write(&near, "near").unwrap();
    let said = format!("{said}{}\0", near.display());
    app.index_env = Env {
        tool: Arc::new(|| Ok(Tool::Locate("/usr/bin/plocate".into()))),
        cmd: FakeCmd::new(move |_| ok(&said)),
        databases: Vec::new(),
        marked: |_| false,
        everything: None,
    };
    app.panels[0].show_hidden = true;
    app.panels[0].reload();
    cursor_to(&mut app, "f.txt");
    find(&mut app, "report");
    press(&mut app, KeyCode::Tab);
    settle(&mut app);
    assert!(app.search.is_none(), "{:?}", app.status);
    assert!(app.active_panel().is_list());
    // (the keys of a test come as quickly as those of a paste)
    app.palette_paste_gap = std::time::Duration::ZERO;
    (t, app, fake)
}

#[test]
fn the_results_go_to_the_panel_which_stays_in_its_own_folder() {
    let far = far_away();
    let (_t, mut app, _) = listed(far.path());
    let home = app.panels[1].cwd.clone();
    let panel = app.active_panel();
    let sizes: Vec<_> = panel.entries.iter().map(|e| (&*e.name, e.size)).collect();
    let want = [
        ("near report.txt", 4),
        ("report 1.txt", 3),
        ("report 2.txt", 3),
    ];
    assert_eq!(sizes, want);
    let text = draw_text(&mut app, 160, 20);
    assert!(text.contains("report · 3개 · 컴퓨터 전체"), "{text}");
    // a shell, the exit, `:` and the visits go by the folder of the panel
    assert_eq!(app.active_panel().cwd, home);
    assert_eq!(app.exit_cwd(), Some(home.as_path()));
    // so does an ordinary search from here
    app.panel_action(Action::FindFiles);
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.search.as_ref().unwrap().root, home);
    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::Esc);
    assert!(app.search.is_none() && app.active_panel().is_list());
    press(&mut app, KeyCode::Backspace);
    settle(&mut app);
    let panel = app.active_panel();
    assert!(!panel.is_list());
    assert_eq!(panel.cwd, home);
    assert_eq!(panel.current().unwrap().name, "f.txt");
}

#[test]
fn a_far_entry_of_the_list_is_the_one_that_is_renamed_and_deleted() {
    let far = far_away();
    let (_t, mut app, fake) = listed(far.path());
    let deep = fs::canonicalize(far.path()).unwrap().join("deep");
    cursor_to(&mut app, "report 2.txt");
    press(&mut app, KeyCode::F(2));
    for _ in 0.."report 2.txt".len() {
        press(&mut app, KeyCode::Backspace);
    }
    type_text(&mut app, "new.txt");
    press(&mut app, KeyCode::Enter);
    wait_idle(&mut app);
    settle(&mut app);
    assert_eq!(fs::read_to_string(deep.join("new.txt")).unwrap(), "abc");
    assert!(!deep.join("report 2.txt").exists());
    let panel = app.active_panel();
    assert_eq!(panel.entries.len(), 3);
    assert_eq!(panel.current().unwrap().os_name, deep.join("new.txt"));
    app.active_panel_mut().selected.clear();
    for name in ["near report.txt", "new.txt"] {
        cursor_to(&mut app, name);
        press(&mut app, KeyCode::Char(' '));
    }
    let near = app.panels[1].cwd.join("adir/near report.txt");
    press(&mut app, KeyCode::F(8));
    assert!(app.dialog.is_some(), "{:?}", app.status);
    press(&mut app, KeyCode::Enter);
    wait_idle(&mut app);
    let mut trashed = fake.trashed.lock().unwrap().clone();
    trashed.sort();
    let mut want = vec![near, deep.join("new.txt")];
    want.sort();
    assert_eq!(trashed, want);
    assert!(app.active_panel().selected.is_empty());
}

#[test]
fn the_page_says_that_windows_search_knows_some_folders_only() {
    let (_t, mut app, _) = with_index(|_| ok(""));
    app.index_env.tool = Arc::new(|| Ok(Tool::WindowsSearch("ps.exe".into())));
    find(&mut app, "report");
    let text = draw_text(&mut app, 140, 20);
    assert!(text.contains("색인하는 폴더에서만"), "{text}");
}

#[test]
fn an_index_that_is_not_there_is_told_on_the_page() {
    let (_t, mut app, _) = with_index(|_| fail(1, "plocate: no database\n"));
    find(&mut app, "report");
    let text = draw_text(&mut app, 140, 20);
    assert!(text.contains("plocate: no database"), "{text}");
    press(&mut app, KeyCode::Esc);
    assert!(app.search.is_none());
    app.index_env.tool = Arc::new(|| Err("색인 프로그램이 없음".into()));
    find(&mut app, "report");
    let text = draw_text(&mut app, 140, 20);
    assert!(text.contains("색인 프로그램이 없음"), "{text}");
}

#[test]
fn it_is_refused_on_a_server_panel() {
    let (_t, mut app, _f) = super::ssh_panels::env();
    super::ssh_panels::connect_prod(&mut app);
    assert!(app.active_panel().location.is_remote());
    app.panel_action(Action::FindComputer);
    assert!(app.dialog.is_none() && app.search.is_none());
    let told = app.status.as_deref().unwrap();
    assert!(told.contains("이 컴퓨터의 색인"), "{told}");
}

#[test]
fn the_folder_of_the_panel_can_be_renamed_in_the_list() {
    let far = far_away();
    let (_t, mut app, _) = listed(far.path());
    let home = app.panels[1].cwd.clone();
    let adir = home.join("adir");
    press(&mut app, KeyCode::Backspace);
    settle(&mut app);
    // the panel stands in the folder that is found, with a file of its own
    cursor_to(&mut app, "adir");
    press(&mut app, KeyCode::Enter);
    settle(&mut app);
    let said = format!(
        "{}\0{}\0",
        adir.display(),
        adir.join("near report.txt").display()
    );
    app.index_env.cmd = FakeCmd::new(move |_| ok(&said));
    find(&mut app, "adir;near");
    press(&mut app, KeyCode::Tab);
    settle(&mut app);
    cursor_to(&mut app, "adir");
    press(&mut app, KeyCode::F(2));
    type_text(&mut app, "2");
    press(&mut app, KeyCode::Enter);
    wait_idle(&mut app);
    settle(&mut app);
    let moved = home.join("adir2");
    assert!(moved.join("near report.txt").is_file() && !adir.exists());
    let names: Vec<_> = app.panels[0]
        .entries
        .iter()
        .map(|e| e.os_name.clone())
        .collect();
    assert_eq!(names, [moved.clone(), moved.join("near report.txt")]);
    // the folder is gone: the way back leads to the one above it
    press(&mut app, KeyCode::Backspace);
    settle(&mut app);
    assert!(!app.active_panel().is_list());
    assert_eq!(
        app.active_panel().cwd,
        home,
        "{:?}",
        app.active_panel().error
    );
}
