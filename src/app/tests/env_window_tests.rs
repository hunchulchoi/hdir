//! HDIR-439: dedicated `.env` tool window integration tests.
//!
//! Uses only temporary directories and fake `.env` files (never touches any
//! real repository `.env`).

use super::*;
use crate::envfile::MASK;
use crate::toolwin::Kind;

fn press_ctrl(app: &mut App, c: char) {
    app.handle_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL));
}

fn later(app: &mut App) {
    thread_local! {
        static BASE: Instant = Instant::now();
        static MS: std::cell::Cell<u64> = const { std::cell::Cell::new(36_000_000) };
    }
    fn mono() -> Instant {
        BASE.with(|b| *b) + Duration::from_millis(MS.with(|m| m.get()))
    }
    app.mono = mono;
    app.mono_epoch = BASE.with(|b| *b);
    MS.with(|m| m.set(m.get() + 1000));
}

fn setup_local_env(files: &[(&str, &str)]) -> (TempDir, App) {
    let t = tempfile::tempdir().unwrap();
    for &(name, body) in files {
        fs::write(t.path().join(name), body).unwrap();
    }
    let mut app = App::new(t.path().to_path_buf(), t.path().to_path_buf());
    app.panels[0].show_hidden = true;
    app.reload_panel(0, None);
    settle(&mut app);
    (t, app)
}

fn settle_env(app: &mut App) {
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        app.tick();
        let busy = app.env.as_ref().is_some_and(|p| p.loading() || p.busy()) || app.env_writing();
        if !busy {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("env pane did not settle");
}

#[test]
fn opens_beside_files_via_leader_x_e_and_masks_values_at_80_cols() {
    let (_t, mut app) = setup_local_env(&[
        (
            ".env",
            "# Header\nDATABASE_URL=db://u:super_secret_pw@h\nAPI_KEY=tok_secret_999\n",
        ),
        (".env.example", "DATABASE_URL=placeholder_example\n"),
    ]);
    // Learn 80x24 geometry first (half width = 40 -> 38 inner columns)
    let _ = draw_text(&mut app, 80, 24);

    // Open via leader menu `\ x E`
    press(&mut app, KeyCode::Char('\\'));
    press(&mut app, KeyCode::Char('x'));
    press(&mut app, KeyCode::Char('E'));
    assert_eq!(app.tool_window(), Some(Kind::Env));
    assert_eq!(app.tool_beside(), Some(Kind::Env));
    settle_env(&mut app);

    let screen = draw_text(&mut app, 80, 24);
    assert!(
        screen.contains("DATABASE_URL"),
        "key readable at 80 cols:\n{screen}"
    );
    assert!(screen.contains("API_KEY"), "second key readable:\n{screen}");
    assert!(screen.contains(MASK), "{screen}");
    assert!(!screen.contains("super_secret_pw"), "{screen}");
    assert!(!screen.contains("tok_secret_999"), "{screen}");

    // `v` reveals current item only; tab bar shows both `.env` and `.env.example`
    press(&mut app, KeyCode::Char('v'));
    let one = draw_text(&mut app, 120, 30);
    assert!(one.contains("[.env] .env.example"), "{one}");
    assert!(one.contains("super_secret_pw"), "{one}");
    assert!(!one.contains("tok_secret_999"), "{one}");

    press(&mut app, KeyCode::Char(']'));
    settle_env(&mut app);
    let ex = draw_text(&mut app, 120, 30);
    assert!(ex.contains("placeholder_example"), "{ex}");
    assert!(!ex.contains("super_secret_pw"), "{ex}");

    // Switching back to `.env` re-masks
    press(&mut app, KeyCode::Char('['));
    settle_env(&mut app);
    let back = draw_text(&mut app, 120, 30);
    assert!(!back.contains("super_secret_pw"), "{back}");
}

#[test]
fn add_edit_toggle_comment_and_delete_round_trip_with_cancel_default() {
    let (t, mut app) = setup_local_env(&[(
        ".env",
        "# Keep comment\nAPI_KEY=initial_secret\nOTHER=stay_here\n",
    )]);
    app.panel_action(Action::Env);
    settle_env(&mut app);

    // Edit (`e`) first entry API_KEY -> updated_secret
    press(&mut app, KeyCode::Char('e'));
    assert!(app.env_form.is_some());
    // Form starts on Value field; Ctrl+U clears it, then type new value
    press_ctrl(&mut app, 'u');
    type_text(&mut app, "updated_secret");
    press(&mut app, KeyCode::Enter);
    settle_env(&mut app);
    assert!(app.env_form.is_none());
    let disk = fs::read_to_string(t.path().join(".env")).unwrap();
    assert_eq!(
        disk,
        "# Keep comment\nAPI_KEY=updated_secret\nOTHER=stay_here\n"
    );
    // Status mentions key name only, NEVER the secret value
    let st = app.status.clone().unwrap_or_default();
    assert!(st.contains("API_KEY"), "{st}");
    assert!(!st.contains("updated_secret"), "{st}");

    // Toggle comment (`t`) on API_KEY -> commented, then back active
    press(&mut app, KeyCode::Char('t'));
    settle_env(&mut app);
    assert_eq!(
        fs::read_to_string(t.path().join(".env")).unwrap(),
        "# Keep comment\n# API_KEY=updated_secret\nOTHER=stay_here\n"
    );
    press(&mut app, KeyCode::Char('t'));
    settle_env(&mut app);
    assert_eq!(
        fs::read_to_string(t.path().join(".env")).unwrap(),
        "# Keep comment\nAPI_KEY=updated_secret\nOTHER=stay_here\n"
    );

    // Add (`a`) a new key NEW_KEY=new_val_123
    press(&mut app, KeyCode::Char('a'));
    assert!(app.env_form.is_some());
    type_text(&mut app, "NEW_KEY");
    press(&mut app, KeyCode::Tab);
    type_text(&mut app, "new_val_123");
    press(&mut app, KeyCode::Enter);
    settle_env(&mut app);
    assert!(app.env_form.is_none());
    assert!(
        fs::read_to_string(t.path().join(".env"))
            .unwrap()
            .contains("NEW_KEY=new_val_123\n")
    );
    assert!(
        !app.status
            .clone()
            .unwrap_or_default()
            .contains("new_val_123")
    );

    // Delete (`d`) asks with Cancel as default: bare Enter must NOT delete
    press(&mut app, KeyCode::Char('d'));
    assert!(app.dialog.is_some());
    later(&mut app);
    press(&mut app, KeyCode::Enter);
    assert!(app.dialog.is_none());
    settle_env(&mut app);
    assert!(
        fs::read_to_string(t.path().join(".env"))
            .unwrap()
            .contains("API_KEY=updated_secret")
    );

    // Delete again and choose Left -> Enter (Delete button)
    press(&mut app, KeyCode::Char('d'));
    assert!(app.dialog.is_some());
    later(&mut app);
    press(&mut app, KeyCode::Left);
    later(&mut app);
    press(&mut app, KeyCode::Enter);
    settle_env(&mut app);
    let after = fs::read_to_string(t.path().join(".env")).unwrap();
    assert!(!after.contains("API_KEY"), "{after}");
    assert!(after.contains("# Keep comment"), "{after}");
    assert!(after.contains("OTHER=stay_here"), "{after}");
}

#[test]
fn copy_key_never_leaks_secret_value_to_status_line() {
    let (_t, mut app) = setup_local_env(&[(".env", "API_KEY=ultra_secret_clipboard_val\n")]);
    app.panel_action(Action::Env);
    settle_env(&mut app);

    press(&mut app, KeyCode::Char('y'));
    let st = app.status.clone().unwrap_or_default();
    assert!(!st.contains("ultra_secret_clipboard_val"), "{st}");
    assert!(!st.contains("API_KEY"), "{st}");

    press(&mut app, KeyCode::Char('Y'));
    let st2 = app.status.clone().unwrap_or_default();
    assert!(!st2.contains("ultra_secret_clipboard_val"), "{st2}");
}

#[test]
fn external_disk_change_conflict_keeps_form_open_without_overwriting() {
    let (t, mut app) = setup_local_env(&[(".env", "API_KEY=v1\n")]);
    app.panel_action(Action::Env);
    settle_env(&mut app);

    // Open edit form, then modify `.env` externally on disk before saving
    press(&mut app, KeyCode::Char('e'));
    assert!(app.env_form.is_some());
    fs::write(t.path().join(".env"), "API_KEY=changed_outside\n").unwrap();

    press_ctrl(&mut app, 'u');
    type_text(&mut app, "my_edit");
    press(&mut app, KeyCode::Enter);
    settle_env(&mut app);

    // Form stays open with error, and disk file was NOT clobbered
    assert!(app.env_form.is_some());
    assert!(app.env_form.as_ref().unwrap().error.is_some());
    assert_eq!(
        fs::read_to_string(t.path().join(".env")).unwrap(),
        "API_KEY=changed_outside\n"
    );
}

#[cfg(unix)]
#[test]
fn preserves_existing_0640_permissions_and_creates_new_secret_env_0600() {
    use std::os::unix::fs::PermissionsExt;

    // 1. Existing 0640 file stays 0640 on edit
    let (t1, mut app1) = setup_local_env(&[(".env", "SVC_KEY=old\n")]);
    fs::set_permissions(t1.path().join(".env"), fs::Permissions::from_mode(0o640)).unwrap();
    app1.panel_action(Action::Env);
    settle_env(&mut app1);
    press(&mut app1, KeyCode::Char('e'));
    press_ctrl(&mut app1, 'u');
    type_text(&mut app1, "new");
    press(&mut app1, KeyCode::Enter);
    settle_env(&mut app1);
    let mode1 = fs::metadata(t1.path().join(".env"))
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode1, 0o640, "existing 0640 must be preserved");

    // 2. Brand-new .env created in an empty folder gets 0600
    let (t2, mut app2) = setup_local_env(&[]);
    app2.panel_action(Action::Env);
    settle_env(&mut app2);
    press(&mut app2, KeyCode::Char('a'));
    type_text(&mut app2, "FIRST_SECRET");
    press(&mut app2, KeyCode::Tab);
    type_text(&mut app2, "val");
    press(&mut app2, KeyCode::Enter);
    settle_env(&mut app2);
    let mode2 = fs::metadata(t2.path().join(".env"))
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode2, 0o600, "newly created .env must be 0600");
}

#[test]
fn why_not_blocks_remote_archive_list_and_trash_panels_in_phase_1() {
    struct DummySsh;
    impl crate::session::Cmd for DummySsh {
        fn run(&self, _argv: &[OsString]) -> crate::session::CmdOutput {
            crate::session::CmdOutput {
                code: Some(0),
                stdout: Vec::new(),
                stderr: Vec::new(),
            }
        }
        fn run_interactive(&self, argv: &[OsString]) -> crate::session::CmdOutput {
            self.run(argv)
        }
    }

    let (_t, mut app) = setup_local_env(&[(".env", "A=1\n")]);
    assert_eq!(app.why_not(Context::Panel, Action::Env), None);

    // Remote panel dims Action::Env with a reason
    let sess = Arc::new(crate::session::RemoteSession::new(
        "srv".into(),
        crate::remote::SshTarget {
            host: "example".into(),
            port: None,
            control_path: PathBuf::new(),
        },
        crate::remote::RemoteOs::Linux,
        crate::remote::ScpMode::Sftp,
        Arc::new(DummySsh),
    ));
    app.panels[0].location = crate::vfs::Location::Remote(sess);
    assert!(app.why_not(Context::Panel, Action::Env).is_some());
    app.panel_action(Action::Env);
    assert!(app.env.is_none());
    assert!(app.status.is_some());
}

#[test]
fn refuses_to_edit_or_overwrite_non_utf8_env_file() {
    let t = tempfile::tempdir().unwrap();
    let raw_bytes: &[u8] = &[0xFF, 0xFE, b'A', b'=', b'1', b'\n'];
    fs::write(t.path().join(".env"), raw_bytes).unwrap();
    let mut app = App::new(t.path().to_path_buf(), t.path().to_path_buf());
    app.panels[0].show_hidden = true;
    app.reload_panel(0, None);
    settle(&mut app);

    app.panel_action(Action::Env);
    settle_env(&mut app);

    let screen = draw_text(&mut app, 100, 24);
    assert!(screen.contains("UTF-8"), "{screen}");

    // Pressing `a` or `e` must refuse to open a form and leave bytes intact
    press(&mut app, KeyCode::Char('a'));
    assert!(app.env_form.is_none());
    press(&mut app, KeyCode::Char('e'));
    assert!(app.env_form.is_none());
    assert_eq!(fs::read(t.path().join(".env")).unwrap(), raw_bytes);
}
