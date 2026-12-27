//! HDIR-14: the F4 editor.

use super::*;

#[cfg(unix)]
/// Fake editor that logs its argv and creates `new.txt` next to the file.
fn fake_editor(app: &mut App, log: &Log, result: EditResult) {
    let log = Arc::clone(log);
    app.editor_runner = Arc::new(move |argv: &[OsString]| {
        let path = std::path::PathBuf::from(argv.last().unwrap());
        log.lock().unwrap().push(format!(
            "edit {}",
            argv.iter()
                .map(|a| a.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("|")
        ));
        fs::write(path.with_file_name("new.txt"), "n").unwrap();
        result.clone()
    });
}

#[cfg(unix)]
#[test]
fn f4_only_queues_the_edit_without_running_the_editor() {
    let (_t, mut app) = fixture();
    let log = Log::default();
    fake_editor(&mut app, &log, Ok(()));
    app.editor_vars = (None, Some("vim".into()));
    cursor_to(&mut app, "f.txt");
    press(&mut app, KeyCode::F(4));
    assert!(app.has_pending_edit());
    assert!(log.lock().unwrap().is_empty());
}

#[cfg(unix)]
#[test]
fn run_edit_suspends_runs_editor_inside_then_reloads_keeping_the_cursor() {
    let (t, mut app) = fixture();
    let log = Log::default();
    fake_editor(&mut app, &log, Ok(()));
    app.editor_vars = (Some("code -w".into()), Some("ignored".into()));
    cursor_to(&mut app, "f.txt");
    press(&mut app, KeyCode::F(4));
    run_logged(&mut app, &log);
    let got = log.lock().unwrap().clone();
    assert_eq!(got.len(), 3, "{got:?}");
    assert_eq!(got[0], "suspend");
    assert!(
        got[1].starts_with("edit code|-w|") && got[1].ends_with("/f.txt"),
        "{got:?}"
    );
    assert_eq!(got[2], "resume");
    assert!(!app.has_pending_edit());
    settle(&mut app);
    for (i, panel) in app.panels.iter().enumerate() {
        let names: Vec<_> = panel.entries.iter().map(|e| e.name.clone()).collect();
        assert!(
            names.contains(&"new.txt".to_string()),
            "panel {i} reloaded: {names:?}"
        );
    }
    assert_eq!(name_at(&app, 0), "f.txt", "cursor stays on the edited file");
    assert_eq!(app.status.as_deref(), Some("편집 완료: f.txt"));
    drop(t);
}

#[cfg(unix)]
#[test]
fn failed_editor_reports_error_and_still_reloads() {
    let (_t, mut app) = fixture();
    let log = Log::default();
    fake_editor(
        &mut app,
        &log,
        Err("편집기가 오류로 종료됨 (종료 코드 1)".into()),
    );
    cursor_to(&mut app, "f.txt");
    press(&mut app, KeyCode::F(4));
    run_logged(&mut app, &log);
    settle(&mut app);
    assert!(app.status.as_deref().unwrap().contains("종료 코드 1"));
    assert!(app.panels[0].entries.iter().any(|e| e.name == "new.txt"));
    assert_eq!(name_at(&app, 0), "f.txt");
}

#[cfg(unix)]
#[test]
fn terminal_suspend_failure_is_reported() {
    let (_t, mut app) = fixture();
    cursor_to(&mut app, "f.txt");
    press(&mut app, KeyCode::F(4));
    app.run_edit(|_| Err(std::io::Error::other("tty gone")));
    assert!(app.status.as_deref().unwrap().contains("tty gone"));
    assert!(!app.has_pending_edit());
}

#[test]
fn f4_on_dir_or_parent_queues_nothing() {
    let (_t, mut app) = fixture();
    for name in ["..", "adir"] {
        app.status = None;
        cursor_to(&mut app, name);
        press(&mut app, KeyCode::F(4));
        assert!(!app.has_pending_edit(), "{name}");
        let said = app.status.clone().unwrap_or_default();
        assert!(said.starts_with("파일에 커서를"), "{name}: {said}");
    }
}

#[cfg(unix)]
#[test]
fn unparsable_editor_variable_is_a_status_error() {
    let (_t, mut app) = fixture();
    app.editor_vars = (Some("vim 'x".into()), None);
    cursor_to(&mut app, "f.txt");
    press(&mut app, KeyCode::F(4));
    assert!(!app.has_pending_edit());
    assert!(app.status.as_deref().unwrap().contains("VISUAL"));
}

#[cfg(windows)]
#[test]
fn f4_on_windows_queues_an_edit() {
    let (_t, mut app) = fixture();
    cursor_to(&mut app, "f.txt");
    press(&mut app, KeyCode::F(4));
    assert!(app.has_pending_edit(), "{:?}", app.status);
}
