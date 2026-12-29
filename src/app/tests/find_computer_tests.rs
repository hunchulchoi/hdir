//! HDIR-501: a name on the whole computer, from the index of the system.

use super::*;
use crate::find_index::{Env, Tool};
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

#[test]
fn the_results_go_to_the_panel_and_back_to_its_own_folder() {
    let far = far_away();
    let said = two_files(far.path());
    let (t, mut app, _) = with_index(move |_| ok(&said));
    let home = app.active_panel().cwd.clone();
    cursor_to(&mut app, "f.txt");
    find(&mut app, "report");
    press(&mut app, KeyCode::Tab);
    settle(&mut app);
    assert!(app.search.is_none(), "{:?}", app.status);
    let panel = app.active_panel();
    assert!(panel.is_list());
    let sizes: Vec<_> = panel.entries.iter().map(|e| (&*e.name, e.size)).collect();
    assert_eq!(sizes, [("report 1.txt", 3), ("report 2.txt", 3)]);
    // a shell, the exit and `:` are in the folder of the panel, not in `/`
    assert_eq!(panel.real_cwd(), home);
    press(&mut app, KeyCode::Backspace);
    settle(&mut app);
    let panel = app.active_panel();
    assert!(!panel.is_list());
    assert_eq!(panel.cwd, home);
    assert_eq!(panel.current().unwrap().name, "f.txt");
    drop(t);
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
