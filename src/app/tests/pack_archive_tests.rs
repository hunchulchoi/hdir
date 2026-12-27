use super::*;

/// Alt+F5 on f.txt with the name of an archive that exists, accepted.
fn over_an_existing_archive() -> (TempDir, App, PathBuf) {
    let (t, mut app) = fixture();
    let dest = t.path().join("old.zip");
    fs::write(&dest, "OLD").unwrap();
    app.dialog = Some((
        Dialog::input("pack", "to", &dest.to_string_lossy()),
        PendingAction::Pack {
            sources: vec![t.path().join("f.txt")],
            dest_dir: t.path().to_path_buf(),
        },
    ));
    perm_delete::use_fake_time(&mut app);
    press(&mut app, KeyCode::Enter);
    (t, app, dest)
}

fn highlighted(app: &App) -> usize {
    match &app.dialog {
        Some((
            Dialog::Choice {
                danger: true,
                selected,
                options,
                message,
                ..
            },
            PendingAction::PackOverwrite { .. },
        )) => {
            assert_eq!(options, &["덮어쓰기", "취소"]);
            assert!(message[0].contains("old.zip"), "{message:?}");
            *selected
        }
        d => panic!("expected the red overwrite question: {d:?}"),
    }
}

#[test]
fn enter_alone_never_overwrites_an_archive() {
    for keys in [
        vec![KeyCode::Enter],
        vec![KeyCode::Esc],
        vec![KeyCode::Char('n')],
        // too quick: a paste, not a decision
        vec![KeyCode::Char('y'), KeyCode::Enter, KeyCode::Esc],
    ] {
        let (_t, mut app, dest) = over_an_existing_archive();
        assert_eq!(highlighted(&app), 1, "Cancel");
        for k in &keys {
            press(&mut app, *k);
        }
        assert!(app.dialog.is_none() && app.pack.is_none(), "{keys:?}");
        assert_eq!(fs::read_to_string(&dest).unwrap(), "OLD", "{keys:?}");
    }
}

#[test]
fn choosing_overwrite_replaces_the_archive() {
    for choose in [KeyCode::Char('y'), KeyCode::Left] {
        let (_t, mut app, dest) = over_an_existing_archive();
        press(&mut app, choose);
        assert_eq!(highlighted(&app), 0, "{choose:?} only moves there");
        assert!(app.pack.is_none());
        perm_delete::later(crate::dialog::SETTLE_MS);
        press(&mut app, KeyCode::Enter);
        let start = Instant::now();
        while app.pack.is_some() {
            app.tick_pack();
            assert!(start.elapsed() < Duration::from_secs(30));
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(fs::read(&dest).unwrap().starts_with(b"PK"), "{choose:?}");
    }
}

#[test]
fn pack_creates_zip_in_other_panel_and_refuses_remote() {
    let (t, mut app) = fixture();
    let out_dir = tempfile::tempdir().unwrap();
    fs::write(t.path().join("hello.txt"), "hello pack").unwrap();
    app.panels[0].reload();
    app.panels[1].cwd = out_dir.path().to_path_buf();
    app.panels[1].reload();
    let idx = app.panels[0]
        .entries
        .iter()
        .position(|e| e.name == "hello.txt")
        .unwrap();
    app.panels[0].cursor = idx;

    app.panel_action(Action::Pack);
    let (sources, dest) = match app.dialog.take() {
        Some((Dialog::Input { value, .. }, PendingAction::Pack { sources, .. })) => {
            (sources, PathBuf::from(value))
        }
        other => panic!("unexpected dialog: {other:?}"),
    };
    assert!(dest.starts_with(out_dir.path()));
    assert!(dest.to_string_lossy().ends_with(".zip"));

    app.start_pack(sources, dest.clone(), crate::archive::Kind::Zip, false);
    let start = std::time::Instant::now();
    while app.pack.is_some() {
        assert!(start.elapsed().as_secs() < 30, "pack worker timed out");
        app.tick_pack();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(dest.exists());
    assert!(app.status.as_deref().is_some_and(|s| s.contains("완료")));

    // Remote panel refused
    let sess = crate::testutil::session(crate::testutil::FakeCmd::new(|_| crate::testutil::ok("")));
    app.panels[0].location = Location::Remote(sess);
    app.panel_action(Action::Pack);
    assert!(app.dialog.is_none());
    assert!(app.status.as_deref().is_some_and(|s| s.contains("원격")));
}
