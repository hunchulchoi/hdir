use super::*;

struct RecordLauncher {
    calls: std::sync::Mutex<Vec<(Vec<OsString>, PathBuf)>>,
}

impl crate::launcher::Launcher for RecordLauncher {
    fn run(&self, _: &[OsString], _: &Path) -> Result<(), String> {
        Ok(())
    }
    fn spawn_detached(&self, argv: &[OsString], cwd: &Path) -> Result<(), String> {
        self.calls
            .lock()
            .unwrap()
            .push((argv.to_vec(), cwd.to_path_buf()));
        Ok(())
    }
    fn wait_key(&self) {}
}

#[test]
fn open_ide_and_terminal_spawn_detached_in_panel_cwd() {
    let (_t, mut app) = configured(
        "ide = \"cursor --reuse-window\"\nterminal = \"kitty --single-instance\"\n",
        Some("truecolor"),
    );
    let rec = Arc::new(RecordLauncher {
        calls: std::sync::Mutex::new(Vec::new()),
    });
    app.launcher = rec.clone();
    let cwd = app.panels[0].cwd.clone();

    app.panel_action(Action::OpenIde);
    app.panel_action(Action::OpenTerminal);

    let calls = rec.calls.lock().unwrap();
    assert_eq!(calls.len(), 2);
    assert_eq!(
        calls[0],
        (
            vec![
                OsString::from("cursor"),
                OsString::from("--reuse-window"),
                cwd.as_os_str().to_owned()
            ],
            cwd.clone()
        )
    );
    assert_eq!(
        calls[1],
        (
            vec![
                OsString::from("kitty"),
                OsString::from("--single-instance"),
                cwd.as_os_str().to_owned()
            ],
            cwd
        )
    );
}

#[test]
fn open_ide_and_terminal_refuse_remote_panel() {
    let (_t, mut app) = configured("ide = \"code\"\nterminal = \"kitty\"\n", Some("truecolor"));
    let rec = Arc::new(RecordLauncher {
        calls: std::sync::Mutex::new(Vec::new()),
    });
    app.launcher = rec.clone();
    let sess = crate::testutil::session(crate::testutil::FakeCmd::new(|_| crate::testutil::ok("")));
    app.panels[0].location = Location::Remote(sess);

    app.panel_action(Action::OpenIde);
    assert!(app.status.as_deref().is_some_and(|s| s.contains("IDE")));
    app.panel_action(Action::OpenTerminal);
    assert!(app.status.as_deref().is_some_and(|s| s.contains("터미널")));
    assert!(rec.calls.lock().unwrap().is_empty());
}

#[test]
fn open_ide_and_terminal_refuse_list_panel() {
    let (t, mut app) = configured("ide = \"code\"\nterminal = \"kitty\"\n", Some("truecolor"));
    let rec = Arc::new(RecordLauncher {
        calls: std::sync::Mutex::new(Vec::new()),
    });
    app.launcher = rec.clone();
    app.panels[0].location = Location::List(Arc::new(crate::feed::ListSession {
        id: 1,
        root: t.path().to_path_buf(),
        query: "find".into(),
        capped: false,
        back_focus: None,
    }));

    app.panel_action(Action::OpenIde);
    assert!(rec.calls.lock().unwrap().is_empty());
    assert!(app.status.as_deref().is_some_and(|s| s.contains("목록")));
    app.panel_action(Action::OpenTerminal);
    assert!(rec.calls.lock().unwrap().is_empty());
    assert!(app.status.as_deref().is_some_and(|s| s.contains("목록")));
}

#[cfg(windows)]
#[test]
fn open_ide_and_terminal_refuse_windows_alias_folder() {
    let (_t, mut app) = configured("ide = \"code\"\nterminal = \"wt.exe\"\n", Some("truecolor"));
    let rec = Arc::new(RecordLauncher {
        calls: std::sync::Mutex::new(Vec::new()),
    });
    app.launcher = rec.clone();
    app.panels[0].cwd = PathBuf::from(r"\\?\C:\x\foo.");

    app.panel_action(Action::OpenIde);
    assert!(rec.calls.lock().unwrap().is_empty());
    assert!(app.status.as_deref().is_some_and(|s| s.contains("Windows")));
    app.panel_action(Action::OpenTerminal);
    assert!(rec.calls.lock().unwrap().is_empty());
    assert!(app.status.as_deref().is_some_and(|s| s.contains("Windows")));
}
