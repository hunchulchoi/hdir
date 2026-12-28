//! Keys in the panels: cursor, choosing, hidden files, quitting.

use super::*;

#[test]
fn release_events_are_ignored() {
    let (_t, mut app) = fixture();
    app.handle_key(key(KeyCode::Char('q'), KeyEventKind::Release));
    app.handle_key(key(KeyCode::F(10), KeyEventKind::Release));
    app.handle_key(key(KeyCode::Down, KeyEventKind::Release));
    app.handle_key(key(KeyCode::Tab, KeyEventKind::Release));
    assert!(app.running);
    assert_eq!(app.panels[0].cursor, 0);
    assert_eq!(app.active, 0);
}

#[test]
fn tab_toggles_active_and_keys_affect_only_active() {
    let (_t, mut app) = fixture();
    press(&mut app, KeyCode::Tab);
    assert_eq!(app.active, 1);
    press(&mut app, KeyCode::Down);
    assert_eq!(app.panels[1].cursor, 1);
    assert_eq!(app.panels[0].cursor, 0);
    press(&mut app, KeyCode::Tab);
    assert_eq!(app.active, 0);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    assert_eq!(app.panels[0].cursor, 2);
    assert_eq!(app.panels[1].cursor, 1);
}

#[test]
fn active_and_other_panel_accessors() {
    let (_t, mut app) = fixture();
    app.panels[1].cursor = 2;
    assert_eq!(app.active_panel().cursor, 0);
    assert_eq!(app.other_panel().cursor, 2);
    app.active_panel_mut().cursor = 1;
    assert_eq!(app.panels[0].cursor, 1);
}

#[test]
fn navigation_keys_move_cursor() {
    let (_t, mut app) = fixture();
    press(&mut app, KeyCode::Down);
    assert_eq!(name_at(&app, 0), "adir");
    press(&mut app, KeyCode::Up);
    assert_eq!(name_at(&app, 0), "..");
    press(&mut app, KeyCode::End);
    assert_eq!(name_at(&app, 0), "f.txt");
    press(&mut app, KeyCode::Home);
    assert_eq!(app.panels[0].cursor, 0);
    app.page_height = 2;
    press(&mut app, KeyCode::PageDown);
    assert_eq!(app.panels[0].cursor, 2);
    press(&mut app, KeyCode::PageUp);
    assert_eq!(app.panels[0].cursor, 0);
}

#[test]
fn enter_dir_and_backspace_returns_to_it() {
    let (tmp, mut app) = fixture();
    let root = crate::platform::canonicalize(tmp.path()).unwrap();
    press(&mut app, KeyCode::Down); // adir
    press(&mut app, KeyCode::Enter);
    settle(&mut app);
    assert_eq!(app.panels[0].cwd, root.join("adir"));
    assert_eq!(app.panels[1].cwd, root);
    press(&mut app, KeyCode::Backspace);
    settle(&mut app);
    assert_eq!(app.panels[0].cwd, root);
    assert_eq!(name_at(&app, 0), "adir");
}

#[test]
fn navigation_clears_status() {
    let (_t, mut app) = fixture();
    app.status = Some("old".into());
    press(&mut app, KeyCode::Down);
    assert_eq!(app.status, None);
}

#[test]
fn space_toggles_selection_and_advances() {
    let (_t, mut app) = fixture();
    press(&mut app, KeyCode::Down); // adir
    press(&mut app, KeyCode::Char(' '));
    assert!(app.panels[0].selected.contains(OsStr::new("adir")));
    assert_eq!(name_at(&app, 0), "bdir");
    press(&mut app, KeyCode::Up);
    press(&mut app, KeyCode::Char(' '));
    assert!(!app.panels[0].selected.contains(OsStr::new("adir")));
}

#[test]
fn space_on_parent_does_not_select() {
    let (_t, mut app) = fixture();
    press(&mut app, KeyCode::Char(' '));
    assert!(app.panels[0].selected.is_empty());
}

#[test]
fn insert_selects_like_space() {
    let (_t, mut app) = fixture();
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Insert);
    assert!(app.panels[0].selected.contains(OsStr::new("adir")));
    assert_eq!(name_at(&app, 0), "bdir");
    let (_t2, mut app2) = fixture();
    press(&mut app2, KeyCode::Insert);
    assert!(app2.panels[0].selected.is_empty());
}

#[test]
fn a_drive_picked_in_the_location_menu_opens_its_root() {
    let (t, mut app) = fixture();
    let (c, d) = (t.path().join("adir"), t.path().join("bdir"));
    app.drives = [&c, &d]
        .map(|root| crate::drives::Drive {
            name: String::new(),
            root: root.clone(),
        })
        .into();
    press_mods(&mut app, KeyCode::F(2), KeyModifiers::ALT);
    let items = app.menu.as_ref().expect("location menu").menu.items.clone();
    assert_eq!(items[0], "로컬");
    assert!(items[2].starts_with(&d.display().to_string()), "{items:?}");
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    settle(&mut app);
    assert!(app.menu.is_none());
    assert_eq!(app.panels[1].cwd, d);
    assert_ne!(app.panels[0].cwd, d, "the other panel stays");
}

#[test]
fn selected_or_current_variants() {
    let (_t, mut app) = fixture();
    assert!(app.selected_or_current().is_empty()); // on ..
    press(&mut app, KeyCode::End);
    assert_eq!(app.selected_or_current(), vec![OsString::from("f.txt")]);
    press(&mut app, KeyCode::Home);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Char(' ')); // adir
    press(&mut app, KeyCode::Down); // skip bdir
    press(&mut app, KeyCode::Char(' ')); // f.txt
    press(&mut app, KeyCode::Home);
    assert_eq!(
        app.selected_or_current(),
        vec![OsString::from("adir"), OsString::from("f.txt")]
    );
}

#[test]
fn vim_gg_and_shift_g_and_remote_panel_use_three_step_home_end() {
    let t = tempfile::tempdir().unwrap();
    fs::create_dir(t.path().join("d1")).unwrap();
    fs::create_dir(t.path().join("d2")).unwrap();
    fs::write(t.path().join("f1.txt"), b"1").unwrap();
    fs::write(t.path().join("f2.txt"), b"2").unwrap();
    let mut app = App::new(t.path().to_path_buf(), t.path().to_path_buf());
    app.settings.keymap = crate::keymap::Keymap::preset("vim").unwrap();

    // G (End): .. -> f1.txt -> f2.txt
    press(&mut app, KeyCode::Char('G'));
    assert_eq!(name_at(&app, 0), "f1.txt");
    press(&mut app, KeyCode::Char('G'));
    assert_eq!(name_at(&app, 0), "f2.txt");
    // g (Home): f2.txt -> f1.txt -> ..
    press(&mut app, KeyCode::Char('g'));
    assert_eq!(name_at(&app, 0), "f1.txt");
    press(&mut app, KeyCode::Char('g'));
    assert_eq!(name_at(&app, 0), "..");

    // Remote panel with folders and files uses the same 3-step stops
    struct NoSsh;
    impl crate::session::Cmd for NoSsh {
        fn run(&self, _: &[OsString]) -> crate::session::CmdOutput {
            panic!("home/end must not call ssh");
        }
        fn run_interactive(&self, _: &[OsString]) -> crate::session::CmdOutput {
            panic!("home/end must not call ssh");
        }
    }
    let sess = std::sync::Arc::new(crate::session::RemoteSession::new(
        "srv".into(),
        crate::remote::SshTarget {
            host: "example".into(),
            port: None,
            control_path: PathBuf::new(),
        },
        crate::remote::RemoteOs::Linux,
        crate::remote::ScpMode::Sftp,
        std::sync::Arc::new(NoSsh),
    ));
    let mk = |name: &str, kind: EntryKind| crate::panel::Entry {
        name: name.into(),
        os_name: name.into(),
        kind,
        size: 1,
        modified: None,
        mode: 0o644,
        hidden: false,
        extra: Default::default(),
    };
    app.panels[0].location = Location::Remote(sess);
    app.panels[0].entries = vec![
        mk("..", EntryKind::Parent),
        mk("rdir", EntryKind::Dir),
        mk("r1.txt", EntryKind::File),
        mk("r2.txt", EntryKind::File),
    ];
    app.panels[0].cursor = 0;

    press(&mut app, KeyCode::End);
    assert_eq!(name_at(&app, 0), "r1.txt");
    press(&mut app, KeyCode::End);
    assert_eq!(name_at(&app, 0), "r2.txt");
    press(&mut app, KeyCode::Home);
    assert_eq!(name_at(&app, 0), "r1.txt");
    press(&mut app, KeyCode::Home);
    assert_eq!(name_at(&app, 0), "..");
}

#[test]
fn hidden_toggle_drops_hidden_selection_from_selected_or_current() {
    let (_t, mut app) = fixture();
    press(&mut app, KeyCode::Char('.')); // show hidden: .., adir, bdir, .h, f.txt
    settle(&mut app);
    for _ in 0..3 {
        press(&mut app, KeyCode::Down); // .h
    }
    press(&mut app, KeyCode::Char(' '));
    assert_eq!(app.selected_or_current(), vec![OsString::from(".h")]);
    press(&mut app, KeyCode::Char('.')); // hide again
    settle(&mut app);
    assert!(app.active_panel().selected.is_empty());
    let cur = app.active_panel().current().unwrap().os_name.clone();
    assert_eq!(app.selected_or_current(), vec![cur]);
}

#[test]
fn handle_event_reports_whether_redraw_needed() {
    let (_t, mut app) = fixture();
    assert!(app.handle_event(Event::Key(key(KeyCode::Down, KeyEventKind::Press))));
    assert!(app.handle_event(Event::Resize(80, 24)));
    assert!(!app.handle_event(Event::Key(key(KeyCode::Down, KeyEventKind::Release))));
    assert!(!app.handle_event(Event::FocusGained));
    assert_eq!(app.panels[0].cursor, 1);
}

#[test]
fn dot_toggles_hidden_on_active_only() {
    let (_t, mut app) = fixture();
    let before = app.panels[0].show_hidden;
    press(&mut app, KeyCode::Char('.'));
    assert_ne!(app.panels[0].show_hidden, before);
    assert_eq!(app.panels[1].show_hidden, before);
}

#[test]
fn draw_renders_both_panels_and_stores_page_height() {
    let (_t, mut app) = fixture();
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal.draw(|f| app.draw(f)).unwrap();
    assert_eq!(app.page_height, 18);
    let text: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(text.contains("[ UpDir ]"));
    let dir_name = app.panels[0]
        .cwd
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    assert!(text.matches(dir_name.as_str()).count() >= 2);
}

#[test]
fn ctrl_s_picks_how_the_panel_is_sorted_and_again_reverses() {
    use crate::panel::{Sort, SortKey};
    let (t, mut app) = fixture();
    fs::write(t.path().join("big.bin"), "x".repeat(100)).unwrap();
    fs::write(t.path().join("mid.txt"), "x".repeat(10)).unwrap();
    app.panels[0].reload();
    let files = |app: &App| -> Vec<String> {
        app.panels[0]
            .entries
            .iter()
            .filter(|e| e.kind == EntryKind::File)
            .map(|e| e.name.clone())
            .collect()
    };
    assert_eq!(files(&app), ["big.bin", "f.txt", "mid.txt"]);
    press_mods(&mut app, KeyCode::Char('s'), KeyModifiers::CONTROL);
    let text = draw_text(&mut app, 80, 24);
    assert!(text.contains("크기") || text.contains("Size"), "{text}");
    // items: name, extension, size, time
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    assert!(app.menu.is_none());
    assert_eq!(
        app.panels[0].sort,
        Sort {
            key: SortKey::Size,
            reverse: false
        }
    );
    assert_eq!(files(&app), ["big.bin", "mid.txt", "f.txt"]);
    let title = draw_text(&mut app, 80, 24);
    assert!(
        title.contains("크기↓") || title.contains("Size↓"),
        "{title}"
    );
    // the same choice again turns it round; the menu opens on it
    press_mods(&mut app, KeyCode::Char('s'), KeyModifiers::CONTROL);
    press(&mut app, KeyCode::Enter);
    assert_eq!(
        app.panels[0].sort,
        Sort {
            key: SortKey::Size,
            reverse: true
        }
    );
    assert_eq!(files(&app), ["f.txt", "mid.txt", "big.bin"]);
    // the other panel keeps its own order
    assert_eq!(app.panels[1].sort, Sort::default());
    // and a new folder comes in that order (sorted on the loader)
    fs::write(t.path().join("adir/a.big"), "x".repeat(50)).unwrap();
    cursor_to(&mut app, "adir");
    press(&mut app, KeyCode::Enter);
    settle(&mut app);
    assert_eq!(
        app.panels[0].sort,
        Sort {
            key: SortKey::Size,
            reverse: true
        }
    );
    assert_eq!(files(&app), ["inner.txt", "a.big"], "smallest first");
}

#[test]
fn new_app_is_running() {
    let (_t, app) = fixture();
    assert!(app.running);
    assert_eq!(app.active, 0);
    assert!(!app.shell.is_empty());
}

#[test]
fn f10_quits() {
    let (_t, mut app) = fixture();
    press(&mut app, KeyCode::F(10));
    assert!(app.running, "it asks first");
    press(&mut app, KeyCode::Enter);
    assert!(!app.running);
}

#[test]
fn q_quits() {
    let (_t, mut app) = fixture();
    press(&mut app, KeyCode::Char('q'));
    press(&mut app, KeyCode::Char('y'));
    assert!(!app.running);
}

#[test]
fn repeat_is_handled() {
    let (_t, mut app) = configured("confirm_quit = false\n", Some("truecolor"));
    app.handle_key(key(KeyCode::Char('q'), KeyEventKind::Repeat));
    assert!(!app.running);
    // with the question on, a Repeat opens it like a press does
    let (_t, mut app) = fixture();
    app.handle_key(key(KeyCode::Char('q'), KeyEventKind::Repeat));
    assert!(app.running && app.dialog.is_some());
}

#[test]
fn other_keys_do_not_quit() {
    let (_t, mut app) = fixture();
    press(&mut app, KeyCode::Char('x'));
    press(&mut app, KeyCode::F(1));
    press(&mut app, KeyCode::Enter);
    assert!(app.running);
}
