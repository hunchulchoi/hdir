use super::*;

fn wait_perm(app: &mut App) {
    let start = std::time::Instant::now();
    while app.perm.is_some() {
        assert!(start.elapsed().as_secs() < 30, "perm worker timed out");
        app.tick_perm();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

fn submit_input(app: &mut App, text: &str) {
    if let Some((Dialog::Input { value, cursor, .. }, _)) = app.dialog.as_mut() {
        *value = text.to_string();
        *cursor = value.chars().count();
    } else {
        panic!("expected input dialog, got {:?}", app.dialog);
    }
    press(app, KeyCode::Enter);
}

#[cfg(unix)]
#[test]
fn local_toggle_exec_chmod_and_symlink_work() {
    use std::os::unix::fs::MetadataExt;
    let (t, mut app) = fixture();
    let other = tempfile::tempdir().unwrap();
    let f = t.path().join("run.sh");
    fs::write(&f, "#!/bin/sh\n").unwrap();
    app.panels[0].reload();
    app.panels[1].cwd = other.path().to_path_buf();
    app.panels[1].reload();
    app.panels[0].cursor = app.panels[0]
        .entries
        .iter()
        .position(|e| e.name == "run.sh")
        .unwrap();

    // Chmod 0644 -> ToggleExec -> 0755
    app.panel_action(Action::Chmod);
    submit_input(&mut app, "0644");
    wait_perm(&mut app);
    assert_eq!(fs::metadata(&f).unwrap().mode() & 0o777, 0o644);

    app.panel_action(Action::ToggleExec);
    wait_perm(&mut app);
    assert_eq!(fs::metadata(&f).unwrap().mode() & 0o777, 0o755);

    // MakeSymlink creates symlink in opposite panel
    app.panel_action(Action::MakeSymlink);
    submit_input(&mut app, "run-link.sh");
    wait_perm(&mut app);
    assert_eq!(
        fs::canonicalize(fs::read_link(other.path().join("run-link.sh")).unwrap()).unwrap(),
        fs::canonicalize(&f).unwrap()
    );
}

#[test]
fn remote_chmod_chown_toggle_exec_and_symlink_run_on_all_platforms() {
    let (_t, mut app) = fixture();
    let seen = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let seen_bg = Arc::clone(&seen);
    let sess = crate::testutil::session(crate::testutil::FakeCmd::new(move |argv| {
        if let Some(last) = argv.last() {
            seen_bg.lock().unwrap().push(last.clone());
        }
        crate::testutil::ok("")
    }));
    app.panels[0].location = Location::Remote(Arc::clone(&sess));
    app.panels[0].cwd = PathBuf::from("/srv/app");
    app.panels[0].entries = vec![crate::panel::Entry {
        name: "a b.sh".into(),
        os_name: "a b.sh".into(),
        kind: EntryKind::File,
        size: 0,
        modified: None,
        mode: 0o644,
        hidden: false,
        extra: Default::default(),
    }];
    app.panels[0].cursor = 0;

    app.panel_action(Action::ToggleExec);
    wait_perm(&mut app);
    app.panel_action(Action::Chmod);
    submit_input(&mut app, "755 -R");
    wait_perm(&mut app);
    app.panel_action(Action::Chown);
    submit_input(&mut app, "www:www");
    wait_perm(&mut app);
    app.panel_action(Action::MakeSymlink);
    submit_input(&mut app, "link.sh");
    wait_perm(&mut app);

    let cmds = seen.lock().unwrap();
    assert!(cmds.iter().any(|c| c.contains("chmod -- a+x")), "{cmds:?}");
    assert!(
        cmds.iter()
            .any(|c| c.contains("chmod -R -- 0755 \"$p\"") && c.contains("'/srv/app/a b.sh'")),
        "{cmds:?}"
    );
    assert!(
        cmds.iter()
            .any(|c| c.contains("chown -h -- 'www:www' \"$p\"") && c.contains("'/srv/app/a b.sh'")),
        "{cmds:?}"
    );
    assert!(
        cmds.iter()
            .any(|c| c.contains("ln -s -- '/srv/app/a b.sh' '/srv/app/link.sh'")),
        "{cmds:?}"
    );

    // Refusal paths: invalid chown, recursive special bits, invalid link name
    let before = cmds.len();
    drop(cmds);

    app.panel_action(Action::Chown);
    submit_input(&mut app, "bad;user");
    assert!(app.perm.is_none());
    assert!(app.status.is_some());

    app.panel_action(Action::Chmod);
    submit_input(&mut app, "4755 -R");
    assert!(app.perm.is_none());
    assert!(app.status.is_some());

    app.panel_action(Action::MakeSymlink);
    submit_input(&mut app, "../escape");
    assert!(app.perm.is_none());
    assert!(app.status.is_some());

    assert_eq!(seen.lock().unwrap().len(), before);
}
