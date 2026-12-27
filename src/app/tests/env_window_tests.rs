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

/// A fake whose writes wait until they are let go.
struct Gated {
    fake: std::sync::Arc<crate::env_run::fake::Fake>,
    go: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
}

impl crate::env_run::EnvRunner for Gated {
    fn discover(&self, dir: &Path) -> Result<Vec<crate::env_run::EnvFileEntry>, String> {
        self.fake.discover(dir)
    }
    fn read(&self, path: &Path) -> Result<crate::env_run::EnvSnapshot, String> {
        self.fake.read(path)
    }
    fn write(
        &self,
        path: &Path,
        expected: Option<crate::env_run::ContentHash>,
        bytes: &[u8],
    ) -> Result<crate::env_run::Written, crate::env_run::WriteError> {
        let _ = self
            .go
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(20));
        self.fake.write(path, expected, bytes)
    }
    fn tighten_permissions(&self, path: &Path) -> Result<u32, String> {
        self.fake.tighten_permissions(path)
    }
    fn append_gitignore(&self, repo_top: &Path, pattern: &str) -> Result<bool, String> {
        self.fake.append_gitignore(repo_top, pattern)
    }
}

/// An app over a fake disk with one `.env`, its window open.
fn fake_env(text: &str) -> (TempDir, App, std::sync::Arc<crate::env_run::fake::Fake>) {
    let (t, mut app) = setup_local_env(&[]);
    let fake = crate::env_run::fake::Fake::with(&app.panels[0].cwd, &[(".env", text)]);
    app.env_local = Some(fake.clone());
    app.panel_action(Action::Env);
    settle_env(&mut app);
    (t, app, fake)
}

#[test]
fn a_form_left_open_over_an_old_document_closes_when_the_old_save_arrives() {
    let (_t, mut app) = setup_local_env(&[]);
    let fake = crate::env_run::fake::Fake::with(&app.panels[0].cwd, &[(".env", "A=1\nB=2\n")]);
    let (go, gate) = std::sync::mpsc::channel();
    app.env_local = Some(std::sync::Arc::new(Gated {
        fake: fake.clone(),
        go: std::sync::Mutex::new(gate),
    }));
    app.panel_action(Action::Env);
    settle_env(&mut app);
    press(&mut app, KeyCode::Char('d'));
    later(&mut app);
    press(&mut app, KeyCode::Left);
    later(&mut app);
    press(&mut app, KeyCode::Enter);
    // the delete is under way: close the window and open it anew
    app.panel_action(Action::Env);
    assert!(app.env.is_none() && app.env_writing());
    app.panel_action(Action::Env);
    let end = Instant::now() + Duration::from_secs(5);
    while app.env.as_ref().is_some_and(|p| p.loading()) && Instant::now() < end {
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
    press(&mut app, KeyCode::Char('e'));
    assert!(app.env_form.is_some());
    go.send(()).unwrap();
    settle_env(&mut app);
    assert!(app.env_form.is_none(), "the form is for a line that moved");
    assert!(app.status.is_some());
    assert_eq!(fake.text(&app.panels[0].cwd.join(".env")).unwrap(), "B=2\n");
}

#[test]
fn a_save_that_ends_over_another_folder_names_its_file() {
    let (t, mut app) = setup_local_env(&[]);
    fs::create_dir(t.path().join("sub")).unwrap();
    let fake = crate::env_run::fake::Fake::with(&app.panels[0].cwd, &[(".env", "A=1\n")]);
    let (go, gate) = std::sync::mpsc::channel();
    app.env_local = Some(std::sync::Arc::new(Gated {
        fake,
        go: std::sync::Mutex::new(gate),
    }));
    app.panel_action(Action::Env);
    settle_env(&mut app);
    press(&mut app, KeyCode::Char('t'));
    app.panel_action(Action::Env);
    let file = app.panels[0].cwd.join(".env").display().to_string();
    app.panels[0].cwd = app.panels[0].cwd.join("sub");
    app.panel_action(Action::Env);
    go.send(()).unwrap();
    settle_env(&mut app);
    let said = app.status.clone().unwrap_or_default();
    assert!(said.contains(&file), "{said}");
}

#[test]
fn a_delete_question_closes_when_the_file_under_it_is_another() {
    let (_t, mut app, fake) = fake_env("A=1\nB=2\n");
    let other = crate::env_run::EnvRunner::write(
        &*fake,
        &app.panels[0].cwd.join(".env"),
        Some(crate::env_run::ContentHash::of(b"A=1\nB=2\n")),
        b"B=2\n",
    );
    other.unwrap();
    // (asked over the old rows, before the new ones of a refresh arrive)
    app.env.as_mut().unwrap().refresh();
    press(&mut app, KeyCode::Char('d'));
    assert!(app.dialog.is_some());
    settle_env(&mut app);
    assert!(app.dialog.is_none());
}

#[test]
fn a_pasted_enter_saves_from_no_field_of_the_form() {
    let (_t, mut app, fake) = fake_env("A=1\n");
    press(&mut app, KeyCode::Char('a'));
    type_text(&mut app, "NEW_KEY");
    app.burst = true;
    press(&mut app, KeyCode::Enter);
    app.burst = false;
    settle_env(&mut app);
    assert!(app.env_form.is_some());
    assert_eq!(fake.text(&app.panels[0].cwd.join(".env")).unwrap(), "A=1\n");
}

#[test]
fn an_edit_that_changes_nothing_writes_nothing() {
    let (_t, mut app, fake) = fake_env("A=a;b\n");
    // (a write would be told)
    *fake.write_error.lock().unwrap() = Some(crate::env_run::WriteError::ChangedOnDisk);
    press(&mut app, KeyCode::Char('e'));
    press(&mut app, KeyCode::Enter);
    settle_env(&mut app);
    assert!(app.env_form.is_none());
    let said = app.status.clone().unwrap_or_default();
    assert!(!said.is_empty() && !said.contains("a;b"), "{said}");
}

#[test]
fn a_continued_line_opens_neither_form_nor_question() {
    let text = "DIR=C:\\foo\\\nB=sec1\n";
    let (_t, mut app, fake) = fake_env(text);
    for c in ['e', 'd', 't', 'a'] {
        app.status = None;
        press(&mut app, KeyCode::Char(c));
        assert!(app.env_form.is_none() && app.dialog.is_none(), "{c}");
        let said = app.status.clone().unwrap_or_default();
        assert!(said.contains("F4") && said.contains('q'), "{c}: {said}");
        assert!(!said.contains("sec1"), "{said}");
    }
    settle_env(&mut app);
    assert_eq!(fake.text(&app.panels[0].cwd.join(".env")).unwrap(), text);
}

#[test]
fn a_line_that_cannot_be_read_names_a_way_that_works() {
    let (_t, mut app, _) = fake_env("no assignment here\n");
    press(&mut app, KeyCode::Char('e'));
    let said = app.status.clone().unwrap_or_default();
    // F4 inside the window is no editor: the window is left first
    assert!(said.contains('q') && said.contains("F4"), "{said}");
}

#[test]
fn no_form_opens_on_a_screen_too_small_to_draw_it() {
    let (_t, mut app, _) = fake_env("A=1\n");
    for (w, h) in [(18, 24), (80, 6)] {
        let _ = draw_text(&mut app, w, h);
        for c in ['a', 'e'] {
            app.status = None;
            press(&mut app, KeyCode::Char(c));
            assert!(app.env_form.is_none(), "{w}x{h} {c}");
            assert!(app.status.is_some(), "{w}x{h} {c}");
        }
    }
    // and the smallest one that has it shows its fields
    let _ = draw_text(&mut app, 20, 7);
    press(&mut app, KeyCode::Char('a'));
    press(&mut app, KeyCode::Enter);
    let shown = draw_text(&mut app, 20, 7);
    assert!(shown.contains("KEY") && shown.contains("VALUE"), "{shown}");
}

#[test]
fn a_form_that_no_longer_fits_saves_nothing_and_can_be_left() {
    let (_t, mut app, fake) = fake_env("A=1\n");
    let _ = draw_text(&mut app, 80, 24);
    press(&mut app, KeyCode::Char('e'));
    type_text(&mut app, "2");
    let _ = draw_text(&mut app, 80, 6);
    type_text(&mut app, "3");
    press(&mut app, KeyCode::Enter);
    settle_env(&mut app);
    assert_eq!(fake.text(&app.panels[0].cwd.join(".env")).unwrap(), "A=1\n");
    assert!(app.status.is_some() && app.env_form.is_some());
    // what was typed is there again with the room for it
    let _ = draw_text(&mut app, 80, 24);
    press(&mut app, KeyCode::Enter);
    settle_env(&mut app);
    assert_eq!(
        fake.text(&app.panels[0].cwd.join(".env")).unwrap(),
        "A=12\n"
    );
    press(&mut app, KeyCode::Char('e'));
    let _ = draw_text(&mut app, 80, 6);
    press(&mut app, KeyCode::Esc);
    assert!(app.env_form.is_none());
}

#[test]
fn a_form_saves_nothing_while_the_file_is_read_anew() {
    let (_t, mut app, fake) = fake_env("A=1\n");
    press(&mut app, KeyCode::Char('e'));
    type_text(&mut app, "2");
    app.env.as_mut().unwrap().start_load(None);
    press(&mut app, KeyCode::Enter);
    let form = app.env_form.as_ref().unwrap();
    assert!(form.error.is_some() && !form.saving);
    settle_env(&mut app);
    assert_eq!(fake.text(&app.panels[0].cwd.join(".env")).unwrap(), "A=1\n");
    // the same content came: the form goes on
    press(&mut app, KeyCode::Enter);
    settle_env(&mut app);
    assert_eq!(
        fake.text(&app.panels[0].cwd.join(".env")).unwrap(),
        "A=12\n"
    );
}

#[test]
fn a_writer_that_dies_leaves_the_form_with_an_error() {
    struct Dies(std::sync::Arc<crate::env_run::fake::Fake>);
    impl crate::env_run::EnvRunner for Dies {
        fn discover(&self, dir: &Path) -> Result<Vec<crate::env_run::EnvFileEntry>, String> {
            self.0.discover(dir)
        }
        fn read(&self, path: &Path) -> Result<crate::env_run::EnvSnapshot, String> {
            self.0.read(path)
        }
        fn write(
            &self,
            _: &Path,
            _: Option<crate::env_run::ContentHash>,
            _: &[u8],
        ) -> Result<crate::env_run::Written, crate::env_run::WriteError> {
            panic!("the writer dies (on purpose)")
        }
        fn tighten_permissions(&self, path: &Path) -> Result<u32, String> {
            self.0.tighten_permissions(path)
        }
        fn append_gitignore(&self, repo_top: &Path, pattern: &str) -> Result<bool, String> {
            self.0.append_gitignore(repo_top, pattern)
        }
    }
    let (_t, mut app) = setup_local_env(&[]);
    let fake = crate::env_run::fake::Fake::with(&app.panels[0].cwd, &[(".env", "A=1\n")]);
    app.env_local = Some(std::sync::Arc::new(Dies(fake)));
    app.panel_action(Action::Env);
    settle_env(&mut app);
    press(&mut app, KeyCode::Char('e'));
    type_text(&mut app, "2");
    press(&mut app, KeyCode::Enter);
    settle_env(&mut app);
    let form = app.env_form.as_ref().expect("form");
    assert!(!form.saving && form.error.is_some());
}

#[test]
fn env_rows_take_the_mouse() {
    let (_t, mut app, _) = fake_env("A=1\nB=2\nC=3\nD=4\n");
    super::mouse::rows_take_the_cursor(&mut app, 3);
}

#[test]
fn sync_s_cancels_on_bare_enter_and_syncs_both_directions_without_leaking_secrets() {
    let (t, mut app) = setup_local_env(&[
        (
            ".env",
            "# secret note: hunter2\nAPI_KEY=super_secret_123\nexport EXTRA_KEY=top_secret_456 # secret inline\n",
        ),
        (
            ".env.example",
            "# Example template\nAPI_KEY=example_api\nMISSING_KEY=default_val # note\n",
        ),
    ]);
    app.panel_action(Action::Env);
    settle_env(&mut app);

    let screen = draw_text(&mut app, 100, 24);
    assert!(screen.contains("S:-1/+1"), "shows sync diff:\n{screen}");

    // Press S -> asks confirmation with Cancel default; bare Enter cancels
    press(&mut app, KeyCode::Char('S'));
    assert!(matches!(app.dialog, Some((_, PendingAction::EnvSync(_)))));
    press(&mut app, KeyCode::Enter);
    assert!(app.dialog.is_none());
    settle_env(&mut app);
    assert!(
        !fs::read_to_string(t.path().join(".env"))
            .unwrap()
            .contains("MISSING_KEY"),
        "bare Enter must cancel sync"
    );

    // Confirm S (Left -> Enter): copies MISSING_KEY line from .env.example into .env
    press(&mut app, KeyCode::Char('S'));
    press(&mut app, KeyCode::Left);
    press(&mut app, KeyCode::Enter);
    settle_env(&mut app);
    let env_after = fs::read_to_string(t.path().join(".env")).unwrap();
    assert!(
        env_after.contains("MISSING_KEY=default_val # note"),
        "{env_after}"
    );
    assert!(env_after.contains("API_KEY=super_secret_123"));

    // Press S again: now pushes EXTRA_KEY to .env.example as `export EXTRA_KEY=` (no values/comments!)
    press(&mut app, KeyCode::Char('S'));
    let Some((dlg, PendingAction::EnvSync(_))) = &app.dialog else {
        panic!("expected second EnvSync dialog");
    };
    let dlg_debug = format!("{dlg:?}");
    assert!(!dlg_debug.contains("top_secret_456"), "{dlg_debug}");
    assert!(!dlg_debug.contains("hunter2"), "{dlg_debug}");
    press(&mut app, KeyCode::Left);
    press(&mut app, KeyCode::Enter);
    settle_env(&mut app);

    let ex_after = fs::read_to_string(t.path().join(".env.example")).unwrap();
    assert!(ex_after.contains("export EXTRA_KEY=\n"), "{ex_after}");
    assert!(!ex_after.contains("top_secret_456"), "{ex_after}");
    assert!(!ex_after.contains("hunter2"), "{ex_after}");
    assert!(!ex_after.contains("secret inline"), "{ex_after}");

    // Already in sync -> S shows notice and opens no dialog
    press(&mut app, KeyCode::Char('S'));
    assert!(app.dialog.is_none());
    assert!(app.status.is_some());
}

#[test]
fn sync_s_creates_missing_env_example_with_only_key_names_and_0644_mode() {
    let (t, mut app) = setup_local_env(&[(
        ".env",
        "# private comment: db_pass\nDB_URL=postgres://secret\nTOKEN=tok_999\n",
    )]);
    app.panel_action(Action::Env);
    settle_env(&mut app);

    press(&mut app, KeyCode::Char('S'));
    assert!(matches!(app.dialog, Some((_, PendingAction::EnvSync(_)))));
    press(&mut app, KeyCode::Left);
    press(&mut app, KeyCode::Enter);
    settle_env(&mut app);

    let ex_path = t.path().join(".env.example");
    let ex = fs::read_to_string(&ex_path).unwrap();
    assert_eq!(ex, "DB_URL=\nTOKEN=\n");
    assert!(!ex.contains("db_pass") && !ex.contains("secret") && !ex.contains("tok_999"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&ex_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o644, "new .env.example should be 0644");
    }
}

#[test]
fn gitignore_guard_detects_unignored_tracked_and_skips_untrusted_repos() {
    let Some(repo) = crate::git_run::testrepo::repo() else {
        return;
    };
    let sub = repo.path().join("services/api");
    fs::create_dir_all(&sub).unwrap();
    fs::write(sub.join(".env.local"), "SECRET=val_123\n").unwrap();

    let mut app = App::new(sub.clone(), sub.clone());
    app.git_reader = Some(std::sync::Arc::new(crate::git_run::testrepo::reader()));
    app.panel_action(Action::Env);
    settle_env(&mut app);

    let screen = draw_text(&mut app, 100, 24);
    assert!(
        screen.contains("G:gitignore!"),
        "expected gitignore warning:\n{screen}"
    );

    // Bare Enter cancels without creating .gitignore
    press(&mut app, KeyCode::Char('G'));
    assert!(matches!(
        app.dialog,
        Some((_, PendingAction::EnvGitignore { .. }))
    ));
    press(&mut app, KeyCode::Enter);
    assert!(app.dialog.is_none());
    assert!(!repo.path().join(".gitignore").exists());

    // Confirm adds `/services/api/.env.local` to repo root .gitignore and clears warning
    press(&mut app, KeyCode::Char('G'));
    press(&mut app, KeyCode::Left);
    press(&mut app, KeyCode::Enter);
    settle_env(&mut app);

    let gi = fs::read_to_string(repo.path().join(".gitignore")).unwrap();
    assert_eq!(gi, "/services/api/.env.local\n");
    let after = draw_text(&mut app, 100, 24);
    assert!(
        !after.contains("G:gitignore!"),
        "warning should clear:\n{after}"
    );

    // Pressing G again reports already ignored (no dialog)
    press(&mut app, KeyCode::Char('G'));
    assert!(app.dialog.is_none());

    // Tracked .env shows tracked warning and warns about `git rm --cached`
    fs::write(repo.path().join(".env"), "KEY=val\n").unwrap();
    crate::git_run::testrepo::commit_all(repo.path(), "track env");
    let mut app2 = App::new(repo.path().to_path_buf(), repo.path().to_path_buf());
    app2.git_reader = Some(std::sync::Arc::new(crate::git_run::testrepo::reader()));
    app2.panel_action(Action::Env);
    settle_env(&mut app2);
    let tracked_screen = draw_text(&mut app2, 100, 24);
    assert!(
        tracked_screen.contains("git추적!") || tracked_screen.contains("tracked!"),
        "{tracked_screen}"
    );
    press(&mut app2, KeyCode::Char('G'));
    assert!(matches!(
        app2.dialog,
        Some((_, PendingAction::EnvGitignore { .. }))
    ));
    let dlg_text = draw_text(&mut app2, 100, 24);
    assert!(dlg_text.contains("git rm --cached"), "{dlg_text}");
    press(&mut app2, KeyCode::Esc);

    // Untrusted repo config (fsmonitor) must NOT execute programs and must skip cleanly
    let Some(bad) = crate::git_run::testrepo::repo() else {
        return;
    };
    let marker = bad.path().join("pwned");
    fs::write(bad.path().join(".env"), "A=1\n").unwrap();
    let cfg_path = bad.path().join(".git/config");
    let mut cfg = fs::read_to_string(&cfg_path).unwrap();
    cfg.push_str(&format!(
        "\n[core]\n\tfsmonitor = touch {}\n",
        marker.display()
    ));
    fs::write(&cfg_path, cfg).unwrap();

    let mut app3 = App::new(bad.path().to_path_buf(), bad.path().to_path_buf());
    app3.git_reader = Some(std::sync::Arc::new(crate::git_run::testrepo::reader()));
    app3.panel_action(Action::Env);
    settle_env(&mut app3);
    assert!(
        !marker.exists(),
        "fsmonitor must never execute in untrusted repo"
    );
    press(&mut app3, KeyCode::Char('G'));
    assert!(app3.dialog.is_none(), "must refuse G in untrusted repo");
}

#[cfg(unix)]
#[test]
fn permissions_guard_warns_cancels_on_enter_and_tightens_0640_to_0600() {
    use std::os::unix::fs::PermissionsExt;
    let (t, mut app) = setup_local_env(&[(".env", "API_KEY=secret_perm\n")]);
    let env_path = t.path().join(".env");
    fs::set_permissions(&env_path, fs::Permissions::from_mode(0o640)).unwrap();

    app.panel_action(Action::Env);
    settle_env(&mut app);

    let screen = draw_text(&mut app, 100, 24);
    assert!(screen.contains("P:0640!"), "shows loose mode:\n{screen}");

    // Press P -> warns about group read (0640) and defaults to Cancel
    press(&mut app, KeyCode::Char('P'));
    assert!(matches!(
        app.dialog,
        Some((_, PendingAction::EnvPermissions(_)))
    ));
    let dlg = draw_text(&mut app, 100, 24);
    assert!(
        dlg.contains("그룹") || dlg.contains("group"),
        "0640 dialog should mention group access:\n{dlg}"
    );
    assert!(!dlg.contains("secret_perm"), "{dlg}");

    // Bare Enter cancels and leaves 0640 untouched
    press(&mut app, KeyCode::Enter);
    assert!(app.dialog.is_none());
    let still = fs::metadata(&env_path).unwrap().permissions().mode() & 0o777;
    assert_eq!(still, 0o640);

    // Confirm (Left -> Enter) tightens to 0600 and clears warning
    press(&mut app, KeyCode::Char('P'));
    press(&mut app, KeyCode::Left);
    press(&mut app, KeyCode::Enter);
    settle_env(&mut app);

    let tightened = fs::metadata(&env_path).unwrap().permissions().mode() & 0o777;
    assert_eq!(tightened, 0o600);
    let after = draw_text(&mut app, 100, 24);
    assert!(!after.contains("P:0640!"), "{after}");

    // Pressing P when already 0600 shows notice without dialog
    press(&mut app, KeyCode::Char('P'));
    assert!(app.dialog.is_none());
    assert!(app.status.is_some());
}
