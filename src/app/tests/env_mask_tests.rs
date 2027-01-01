//! HDIR-438: masking secret `.env` values in preview (Quick View, Dev, third
//! column, remote, archive, read-ahead) and the F3 viewer (`v` toggle, search
//! isolation, `mask_env` config).

use super::*;
use crate::envfile::MASK;
use std::io::Write;

const FAKE_ENV: &str = "\
# Fake app config
API_KEY=fake_super_secret_token_123
# OLD_KEY=fake_old_secret_456
PRIVATE_KEY=\"-----BEGIN FAKE KEY-----
FAKE_PEM_BODY_LINE_789
-----END FAKE KEY-----\"
EMPTY_VAR=
UNPARSEABLE_RAW_SECRET_999
";

fn setup_env_dir() -> (TempDir, App) {
    let t = tempfile::tempdir().unwrap();
    fs::write(t.path().join(".env"), FAKE_ENV).unwrap();
    fs::write(
        t.path().join(".env.example"),
        "API_KEY=example_placeholder_visible\n",
    )
    .unwrap();
    fs::write(t.path().join("notes.txt"), "API_KEY=plain_note_visible\n").unwrap();
    let mut app = App::new(t.path().to_path_buf(), t.path().to_path_buf());
    app.preview_debounce = Duration::ZERO;
    app.panels[0].show_hidden = true;
    app.reload_panel(0, None);
    settle(&mut app);
    (t, app)
}

fn settle_preview_here(app: &mut App) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        app.tick();
        if app.preview_shown().is_some() {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("preview did not settle");
}

fn settle_viewer_here(app: &mut App) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        app.tick();
        if app
            .viewer
            .as_ref()
            .is_some_and(|v| v.content != crate::viewer::Content::Loading)
        {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("viewer did not settle");
}

fn cursor_to_name(app: &mut App, name: &str) {
    let idx = app.panels[0]
        .entries
        .iter()
        .position(|e| e.name == name)
        .unwrap_or_else(|| panic!("{name} not in {:?}", app.panels[0].entries));
    app.panels[0].cursor = idx;
}

#[test]
fn preview_masks_secret_env_but_leaves_example_and_plain_files_visible() {
    let (_t, mut app) = setup_env_dir();
    app.set_mode(Mode::Dev);

    // .env is masked in Dev preview
    cursor_to_name(&mut app, ".env");
    settle_preview_here(&mut app);
    let text = draw_text(&mut app, 100, 30);
    assert!(text.contains(&format!("API_KEY={MASK}")), "{text}");
    assert!(text.contains(&format!("# OLD_KEY={MASK}")), "{text}");
    assert!(!text.contains("fake_super_secret_token_123"), "{text}");
    assert!(!text.contains("fake_old_secret_456"), "{text}");
    assert!(!text.contains("FAKE_PEM_BODY_LINE_789"), "{text}");
    assert!(!text.contains("UNPARSEABLE_RAW_SECRET_999"), "{text}");

    // .env.example is NOT masked
    cursor_to_name(&mut app, ".env.example");
    settle_preview_here(&mut app);
    let text = draw_text(&mut app, 100, 30);
    assert!(text.contains("example_placeholder_visible"), "{text}");

    // Plain file is NOT masked
    cursor_to_name(&mut app, "notes.txt");
    settle_preview_here(&mut app);
    let text = draw_text(&mut app, 100, 30);
    assert!(text.contains("plain_note_visible"), "{text}");
}

#[test]
fn quick_view_and_third_column_mask_secret_env() {
    let (_t, mut app) = setup_env_dir();
    // Quick View in Classic mode
    cursor_to_name(&mut app, ".env");
    app.panel_action(Action::QuickView);
    settle_preview_here(&mut app);
    let qv = draw_text(&mut app, 100, 30);
    assert!(qv.contains(&format!("API_KEY={MASK}")), "{qv}");
    assert!(!qv.contains("fake_super_secret_token_123"), "{qv}");
    app.panel_action(Action::QuickView);

    // Third column on a wide screen (draw once so App learns the 160-col width)
    app.settings.ui.third_column = crate::config::ThirdColumn::On;
    let _ = draw_text(&mut app, 160, 30);
    app.preview_refresh();
    settle_preview_here(&mut app);
    let wide = draw_text(&mut app, 160, 30);
    assert!(wide.contains(&format!("API_KEY={MASK}")), "{wide}");
    assert!(!wide.contains("fake_super_secret_token_123"), "{wide}");
}

#[test]
fn preview_hook_is_bypassed_for_secret_env_when_mask_env_is_on() {
    let cfg = config_with("[[preview]]\nglob = \".env*\"\ncmd = \"echo HOOK_LEAKED_SECRET\"\n");
    let (t, mut app) = setup_env_dir();
    app.configure(Some(cfg.path().to_path_buf()), Some("truecolor"));
    app.panels[0].show_hidden = true;
    app.reload_panel(0, None);
    settle(&mut app);
    app.set_mode(Mode::Dev);

    cursor_to_name(&mut app, ".env");
    settle_preview_here(&mut app);
    let text = draw_text(&mut app, 100, 30);
    assert!(!text.contains("HOOK_LEAKED_SECRET"), "{text}");
    assert!(!text.contains("fake_super_secret_token_123"), "{text}");
    assert!(text.contains(&format!("API_KEY={MASK}")), "{text}");

    // Turning mask_env = false via reload clears cache and reveals raw preview
    fs::write(cfg.path().join("config.toml"), "mask_env = false\n").unwrap();
    app.reload_config();
    let deadline = Instant::now() + Duration::from_secs(30);
    while app.task.is_some() && Instant::now() < deadline {
        app.tick();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(!app.settings.mask_env);
    settle_preview_here(&mut app);
    let plain = draw_text(&mut app, 100, 30);
    assert!(plain.contains("fake_super_secret_token_123"), "{plain}");
    drop(t);
}

#[test]
fn viewer_masks_env_by_default_toggles_with_v_in_mdir_and_vim_and_blocks_leaks() {
    for preset in ["mdir", "vim"] {
        let cfg = config_with(&format!("[keys]\npreset = \"{preset}\"\n"));
        let (_t, mut app) = setup_env_dir();
        app.configure(Some(cfg.path().to_path_buf()), Some("truecolor"));
        app.panels[0].show_hidden = true;
        app.reload_panel(0, None);
        settle(&mut app);

        cursor_to_name(&mut app, ".env");
        press(&mut app, KeyCode::F(3));
        settle_viewer_here(&mut app);

        let masked = draw_text(&mut app, 100, 30);
        assert!(
            masked.contains(&format!("API_KEY={MASK}")),
            "{preset}: {masked}"
        );
        assert!(
            !masked.contains("fake_super_secret_token_123"),
            "{preset}: {masked}"
        );
        assert!(
            !masked.contains("FAKE_PEM_BODY_LINE_789"),
            "{preset}: {masked}"
        );
        assert!(masked.contains("가려짐"), "{preset}: {masked}");

        // Search while masked must NOT match secret values, only key names
        press(&mut app, KeyCode::Char('/'));
        type_text(&mut app, "fake_super_secret");
        press(&mut app, KeyCode::Enter);
        assert!(
            app.viewer.as_ref().unwrap().match_line.is_none(),
            "{preset}: secret value must not be searchable while masked"
        );
        press(&mut app, KeyCode::Char('/'));
        type_text(&mut app, "API_KEY");
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.viewer.as_ref().unwrap().match_line, Some(1), "{preset}");

        // NDJSON toggle (J) and field filter (&) are blocked while masked
        assert!(
            app.viewer
                .as_ref()
                .unwrap()
                .why_not(Action::ToggleJson)
                .is_some()
        );
        press(&mut app, KeyCode::Char('J'));
        assert!(app.viewer.as_ref().unwrap().json_mode().is_none());
        let still_masked = draw_text(&mut app, 100, 30);
        assert!(!still_masked.contains("fake_super_secret_token_123"));

        // Pressing `v` reveals plain text; pressing `v` again hides it
        press(&mut app, KeyCode::Char('v'));
        let revealed = draw_text(&mut app, 100, 30);
        assert!(
            revealed.contains("fake_super_secret_token_123"),
            "{preset}: {revealed}"
        );
        assert!(revealed.contains("원문"), "{preset}: {revealed}");

        press(&mut app, KeyCode::Char('v'));
        let hidden_again = draw_text(&mut app, 100, 30);
        assert!(
            !hidden_again.contains("fake_super_secret_token_123"),
            "{preset}: {hidden_again}"
        );
    }
}

#[test]
fn viewer_leader_menu_v_toggles_env_mask_and_non_env_explains_why_not() {
    let (_t, mut app) = setup_env_dir();
    cursor_to_name(&mut app, ".env");
    press(&mut app, KeyCode::F(3));
    settle_viewer_here(&mut app);
    assert!(app.viewer.as_ref().unwrap().env_masked());

    // Leader menu `\ v` reveals values
    press(&mut app, KeyCode::Char('\\'));
    press(&mut app, KeyCode::Char('v'));
    assert!(!app.viewer.as_ref().unwrap().env_masked());
    press(&mut app, KeyCode::Esc);

    // Non-env file reports why_not for ToggleEnvMask
    cursor_to_name(&mut app, "notes.txt");
    press(&mut app, KeyCode::F(3));
    settle_viewer_here(&mut app);
    assert!(
        app.viewer
            .as_ref()
            .unwrap()
            .why_not(Action::ToggleEnvMask)
            .is_some()
    );
}

#[test]
fn archive_env_is_masked_in_preview_and_f3_viewer() {
    let t = tempfile::tempdir().unwrap();
    let zip_path = t.path().join("bundle.zip");
    {
        let file = fs::File::create(&zip_path).unwrap();
        let mut zw = zip::ZipWriter::new(file);
        let opts = zip::write::SimpleFileOptions::default();
        zw.start_file(".env", opts).unwrap();
        zw.write_all(b"ARCH_SECRET=zip_secret_value_777\n").unwrap();
        zw.finish().unwrap();
    }
    let mut app = App::new(t.path().to_path_buf(), t.path().to_path_buf());
    app.preview_debounce = Duration::ZERO;
    cursor_to_name(&mut app, "bundle.zip");
    press(&mut app, KeyCode::Enter);
    settle(&mut app);
    app.panels[0].show_hidden = true;
    app.reload_panel(0, None);
    settle(&mut app);

    cursor_to_name(&mut app, ".env");
    app.panel_action(Action::QuickView);
    settle_preview_here(&mut app);
    let qv = draw_text(&mut app, 100, 30);
    assert!(qv.contains(&format!("ARCH_SECRET={MASK}")), "{qv}");
    assert!(!qv.contains("zip_secret_value_777"), "{qv}");

    press(&mut app, KeyCode::F(3));
    settle_viewer_here(&mut app);
    let vw = draw_text(&mut app, 100, 30);
    assert!(vw.contains(&format!("ARCH_SECRET={MASK}")), "{vw}");
    assert!(!vw.contains("zip_secret_value_777"), "{vw}");
}

#[test]
fn remote_env_is_masked_in_preview_and_f3_viewer() {
    struct FakeEnvSsh;
    impl crate::session::Cmd for FakeEnvSsh {
        fn run(&self, _argv: &[OsString]) -> crate::session::CmdOutput {
            let body = b"REMOTE_KEY=remote_secret_value_888\n";
            let mut stdout = format!("{}\n", body.len()).into_bytes();
            stdout.extend_from_slice(body);
            crate::session::CmdOutput {
                code: Some(0),
                stdout,
                stderr: Vec::new(),
            }
        }
        fn run_interactive(&self, argv: &[OsString]) -> crate::session::CmdOutput {
            self.run(argv)
        }
    }

    let t = tempfile::tempdir().unwrap();
    let mut app = App::new(t.path().to_path_buf(), t.path().to_path_buf());
    app.preview_debounce = Duration::ZERO;
    let sess = Arc::new(crate::session::RemoteSession::new(
        "srv".into(),
        crate::remote::SshTarget {
            host: "example".into(),
            port: None,
            control_path: PathBuf::new(),
        },
        crate::remote::RemoteOs::Linux,
        crate::remote::ScpMode::Sftp,
        Arc::new(FakeEnvSsh),
    ));
    app.panels[0].location = crate::vfs::Location::Remote(Arc::clone(&sess));
    app.panels[0].cwd = PathBuf::from("/srv/app");
    app.panels[0].entries = vec![crate::panel::Entry {
        name: ".env".into(),
        os_name: OsString::from(".env"),
        kind: crate::panel::EntryKind::File,
        size: 35,
        modified: None,
        mode: 0o600,
        hidden: true,
        extra: Default::default(),
    }];
    app.panels[0].cursor = 0;

    app.panel_action(Action::QuickView);
    settle_preview_here(&mut app);
    let qv = draw_text(&mut app, 100, 30);
    assert!(qv.contains(&format!("REMOTE_KEY={MASK}")), "{qv}");
    assert!(!qv.contains("remote_secret_value_888"), "{qv}");

    press(&mut app, KeyCode::F(3));
    settle_viewer_here(&mut app);
    let vw = draw_text(&mut app, 100, 30);
    assert!(vw.contains(&format!("REMOTE_KEY={MASK}")), "{vw}");
    assert!(!vw.contains("remote_secret_value_888"), "{vw}");
}

#[test]
fn viewer_mid_file_window_masks_env_fail_closed() {
    let mut v =
        crate::viewer::Viewer::loading_at(PathBuf::from("/tmp/.env"), 102, Some("DB_HOST".into()))
            .expecting(Some("DB_HOST=mid_secret".into()));
    v.set_preview_at(
        crate::preview::Preview::Text {
            lines: vec![
                "MIIEowIBAAK_PEM_MIDDLE".into(),
                "# possibly inside multiline".into(),
                "DB_HOST=mid_secret".into(),
            ],
            truncated: true,
        },
        100,
    );
    assert!(v.env_masked());
    let mut term = Terminal::new(TestBackend::new(80, 10)).unwrap();
    let th = crate::theme::builtin("mdir").unwrap();
    term.draw(|f| crate::viewer::render(f, &mut v, &th, "Esc"))
        .unwrap();
    let buf = term.backend().buffer();
    let text: String = (0..10)
        .map(|y| (0..80).map(|x| buf[(x, y)].symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(!text.contains("MIIEowIBAAK_PEM_MIDDLE"), "{text}");
    assert!(!text.contains("possibly inside multiline"), "{text}");
    assert!(!text.contains("mid_secret"), "{text}");
    assert!(text.contains(&format!("DB_HOST={MASK}")), "{text}");
}

#[test]
fn config_mask_env_setting_defaults_true_and_warns_on_bad_type() {
    let s = config::load_settings(None);
    assert!(s.mask_env);

    let cfg = config_with("mask_env = false\n");
    let s = config::load_settings(Some(cfg.path()));
    assert!(!s.mask_env && s.warnings.is_empty(), "{:?}", s.warnings);

    let bad = config_with("mask_env = \"yes\"\n");
    let s = config::load_settings(Some(bad.path()));
    assert!(s.mask_env);
    assert!(
        s.warnings.iter().any(|w| w.contains("mask_env")),
        "{:?}",
        s.warnings
    );
}

#[test]
fn envrc_is_masked_and_revealing_one_file_does_not_leak_the_next() {
    let (t, mut app) = setup_env_dir();
    fs::write(
        t.path().join(".envrc"),
        "export DIRENV_SECRET=direnv_tok_555\n",
    )
    .unwrap();
    app.panels[0].show_hidden = true;
    app.reload_panel(0, None);
    settle(&mut app);

    // Open `.env` and reveal with `v`
    cursor_to_name(&mut app, ".env");
    press(&mut app, KeyCode::F(3));
    settle_viewer_here(&mut app);
    press(&mut app, KeyCode::Char('v'));
    assert!(!app.viewer.as_ref().unwrap().env_masked());
    press(&mut app, KeyCode::Esc);

    // Opening the next secret file (`.envrc`) must start masked again
    cursor_to_name(&mut app, ".envrc");
    app.set_mode(Mode::Dev);
    settle_preview_here(&mut app);
    let pv = draw_text(&mut app, 100, 30);
    assert!(pv.contains(&format!("export DIRENV_SECRET={MASK}")), "{pv}");
    assert!(!pv.contains("direnv_tok_555"), "{pv}");

    press(&mut app, KeyCode::F(3));
    settle_viewer_here(&mut app);
    assert!(app.viewer.as_ref().unwrap().env_masked());
    let vw = draw_text(&mut app, 100, 30);
    assert!(vw.contains(&format!("export DIRENV_SECRET={MASK}")), "{vw}");
    assert!(!vw.contains("direnv_tok_555"), "{vw}");
}

#[cfg(unix)]
#[test]
fn symlink_to_secret_env_is_masked_in_preview_hooks_and_f3_viewer() {
    let cfg = config_with("[[preview]]\nglob = \"*.conf\"\ncmd = \"echo SYMLINK_HOOK_LEAK\"\n");
    let (t, mut app) = setup_env_dir();
    std::os::unix::fs::symlink(t.path().join(".env"), t.path().join("app.conf")).unwrap();
    app.configure(Some(cfg.path().to_path_buf()), Some("truecolor"));
    app.panels[0].show_hidden = true;
    app.reload_panel(0, None);
    settle(&mut app);
    app.set_mode(Mode::Dev);

    // Preview of `app.conf -> .env` skips the `*.conf` hook and masks values
    cursor_to_name(&mut app, "app.conf");
    settle_preview_here(&mut app);
    let pv = draw_text(&mut app, 100, 30);
    assert!(!pv.contains("SYMLINK_HOOK_LEAK"), "{pv}");
    assert!(!pv.contains("fake_super_secret_token_123"), "{pv}");
    assert!(pv.contains(&format!("API_KEY={MASK}")), "{pv}");

    // F3 viewer of `app.conf -> .env` also opens masked and supports `v` toggle
    press(&mut app, KeyCode::F(3));
    settle_viewer_here(&mut app);
    assert!(app.viewer.as_ref().unwrap().env_masked());
    let vw = draw_text(&mut app, 100, 30);
    assert!(!vw.contains("fake_super_secret_token_123"), "{vw}");
    assert!(vw.contains(&format!("API_KEY={MASK}")), "{vw}");
    press(&mut app, KeyCode::Char('v'));
    assert!(!app.viewer.as_ref().unwrap().env_masked());
}

#[test]
fn config_reload_clears_visible_preview_and_remasks_open_viewer_immediately() {
    let cfg = config_with("mask_env = false\n");
    let (_t, mut app) = setup_env_dir();
    app.configure(Some(cfg.path().to_path_buf()), Some("truecolor"));
    app.panels[0].show_hidden = true;
    app.reload_panel(0, None);
    settle(&mut app);
    app.set_mode(Mode::Dev);

    // With mask_env = false, preview and open F3 viewer both show raw secret
    cursor_to_name(&mut app, ".env");
    settle_preview_here(&mut app);
    let raw_pv = draw_text(&mut app, 100, 30);
    assert!(raw_pv.contains("fake_super_secret_token_123"), "{raw_pv}");

    press(&mut app, KeyCode::F(3));
    settle_viewer_here(&mut app);
    assert!(!app.viewer.as_ref().unwrap().env_masked());
    let raw_vw = draw_text(&mut app, 100, 30);
    assert!(raw_vw.contains("fake_super_secret_token_123"), "{raw_vw}");

    // Flip mask_env = true and reload config while viewer is still open
    fs::write(cfg.path().join("config.toml"), "mask_env = true\n").unwrap();
    app.reload_config();
    let deadline = Instant::now() + Duration::from_secs(30);
    while app.task.is_some() && Instant::now() < deadline {
        app.tick();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(app.settings.mask_env);
    // M7: previously shown raw preview is cleared immediately at reload time
    // (before any new preview read completes)
    assert!(app.preview.shown.is_none());
    assert!(app.preview_shown().is_none());
    // M8: already-open F3 viewer is masked immediately without reopening
    assert!(app.viewer.as_ref().unwrap().env_masked());
    let masked_vw = draw_text(&mut app, 100, 30);
    assert!(
        !masked_vw.contains("fake_super_secret_token_123"),
        "{masked_vw}"
    );
    assert!(
        masked_vw.contains(&format!("API_KEY={MASK}")),
        "{masked_vw}"
    );

    // Close viewer: fresh preview settles masked (never hits stale unmasked cache)
    press(&mut app, KeyCode::Esc);
    settle_preview_here(&mut app);
    let masked_pv = draw_text(&mut app, 100, 30);
    assert!(
        !masked_pv.contains("fake_super_secret_token_123"),
        "{masked_pv}"
    );
    assert!(
        masked_pv.contains(&format!("API_KEY={MASK}")),
        "{masked_pv}"
    );
}

#[test]
fn late_unmasked_preview_read_does_not_poison_cache_after_mask_env_enabled() {
    use std::sync::{Condvar, Mutex};

    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let gate_worker = Arc::clone(&gate);
    let cfg = config_with("mask_env = false\n");
    let (_t, mut app) = setup_env_dir();
    app.configure(Some(cfg.path().to_path_buf()), Some("truecolor"));
    app.panels[0].show_hidden = true;
    app.reload_panel(0, None);
    settle(&mut app);
    app.set_mode(Mode::Dev);

    let first_started = Arc::new((Mutex::new(false), Condvar::new()));
    let first_started_w = Arc::clone(&first_started);
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let calls_w = Arc::clone(&calls);
    app.preview_runner = Arc::new(move |path| {
        let n = calls_w.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if n == 0 {
            {
                let (m, cv) = &*first_started_w;
                *m.lock().unwrap() = true;
                cv.notify_all();
            }
            let (m, cv) = &*gate_worker;
            let mut open = m.lock().unwrap();
            while !*open {
                open = cv.wait(open).unwrap();
            }
        }
        crate::preview::preview_path(path)
    });

    // Start first read while mask_env = false (it pauses inside the worker)
    cursor_to_name(&mut app, ".env");
    app.tick();
    {
        let (m, cv) = &*first_started;
        let mut s = m.lock().unwrap();
        while !*s {
            s = cv.wait(s).unwrap();
        }
    }

    // Reload config to mask_env = true while the unmasked worker is still paused
    fs::write(cfg.path().join("config.toml"), "mask_env = true\n").unwrap();
    app.reload_config();
    let deadline = Instant::now() + Duration::from_secs(30);
    while app.task.is_some() && Instant::now() < deadline {
        app.tick();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(app.settings.mask_env);

    // Release the stale unmasked worker and let ticks settle
    {
        let (m, cv) = &*gate;
        *m.lock().unwrap() = true;
        cv.notify_all();
    }
    settle_preview_here(&mut app);
    // M6: directly inspect the cache to prove the late unmasked read was NOT cached
    let env_path = app.panels[0].cwd.join(".env");
    let meta = fs::metadata(&env_path).unwrap();
    let unmasked_key =
        crate::preview_sched::CacheKey::new(env_path.clone(), meta.len(), meta.modified().ok())
            .unwrap()
            .with_mask_env(false);
    let masked_key =
        crate::preview_sched::CacheKey::new(env_path, meta.len(), meta.modified().ok())
            .unwrap()
            .with_mask_env(true);
    assert!(
        !app.preview.cache.contains(&unmasked_key),
        "stale unmasked read must not be stored in cache after mask_env turned on"
    );
    assert!(
        app.preview.cache.contains(&masked_key),
        "fresh masked read must be cached under mask_env = true"
    );
    let pv = draw_text(&mut app, 100, 30);
    assert!(!pv.contains("fake_super_secret_token_123"), "{pv}");
    assert!(pv.contains(&format!("API_KEY={MASK}")), "{pv}");

    // Moving away and back must STILL hit masked preview (stale unmasked read never poisoned cache)
    cursor_to_name(&mut app, "notes.txt");
    settle_preview_here(&mut app);
    cursor_to_name(&mut app, ".env");
    settle_preview_here(&mut app);
    let pv2 = draw_text(&mut app, 100, 30);
    assert!(!pv2.contains("fake_super_secret_token_123"), "{pv2}");
    assert!(pv2.contains(&format!("API_KEY={MASK}")), "{pv2}");
}

#[test]
fn remote_symlink_to_secret_env_and_unresolved_link_are_masked() {
    struct FakeLinkSsh {
        resolve_code: i32,
        resolve_stdout: &'static str,
    }
    impl crate::session::Cmd for FakeLinkSsh {
        fn run(&self, argv: &[OsString]) -> crate::session::CmdOutput {
            let raw = argv.last().map(|s| s.to_string_lossy()).unwrap_or_default();
            let cmd = crate::testutil::unwrap_login(&raw);
            if cmd.starts_with("if [ -L ") {
                return crate::session::CmdOutput {
                    code: Some(self.resolve_code),
                    stdout: self.resolve_stdout.as_bytes().to_vec(),
                    stderr: Vec::new(),
                };
            }
            let body = b"LINK_SECRET=remote_symlink_secret_42\n";
            let mut stdout = format!("{}\n", body.len()).into_bytes();
            stdout.extend_from_slice(body);
            crate::session::CmdOutput {
                code: Some(0),
                stdout,
                stderr: Vec::new(),
            }
        }
        fn run_interactive(&self, argv: &[OsString]) -> crate::session::CmdOutput {
            self.run(argv)
        }
    }

    for (code, target, label) in [
        (0, "/srv/app/.env\n", "resolved to .env"),
        (
            crate::remote::LINK_UNRESOLVED,
            "",
            "unresolved symlink fails closed",
        ),
        (1, "", "link check command failure fails closed"),
    ] {
        let t = tempfile::tempdir().unwrap();
        let mut app = App::new(t.path().to_path_buf(), t.path().to_path_buf());
        app.preview_debounce = Duration::ZERO;
        let sess = Arc::new(crate::session::RemoteSession::new(
            "srv".into(),
            crate::remote::SshTarget {
                host: "example".into(),
                port: None,
                control_path: PathBuf::new(),
            },
            crate::remote::RemoteOs::Linux,
            crate::remote::ScpMode::Sftp,
            Arc::new(FakeLinkSsh {
                resolve_code: code,
                resolve_stdout: target,
            }),
        ));
        app.panels[0].location = crate::vfs::Location::Remote(Arc::clone(&sess));
        app.panels[0].cwd = PathBuf::from("/srv/app");
        app.panels[0].entries = vec![crate::panel::Entry {
            name: "app.conf".into(),
            os_name: OsString::from("app.conf"),
            kind: crate::panel::EntryKind::Symlink {
                target_is_dir: false,
            },
            size: 37,
            modified: None,
            mode: 0o600,
            hidden: false,
            extra: Default::default(),
        }];
        app.panels[0].cursor = 0;

        app.panel_action(Action::QuickView);
        settle_preview_here(&mut app);
        let qv = draw_text(&mut app, 100, 30);
        assert!(qv.contains(&format!("LINK_SECRET={MASK}")), "{label}: {qv}");
        assert!(!qv.contains("remote_symlink_secret_42"), "{label}: {qv}");

        press(&mut app, KeyCode::F(3));
        settle_viewer_here(&mut app);
        let vw = draw_text(&mut app, 100, 30);
        assert!(vw.contains(&format!("LINK_SECRET={MASK}")), "{label}: {vw}");
        assert!(!vw.contains("remote_symlink_secret_42"), "{label}: {vw}");
    }
}

#[test]
fn opening_and_closing_readme_over_masked_env_viewer_restores_masked_view() {
    let (_t, mut app) = setup_env_dir();
    cursor_to_name(&mut app, ".env");
    press(&mut app, KeyCode::F(3));
    settle_viewer_here(&mut app);
    assert!(app.viewer.as_ref().unwrap().env_masked());

    // Open bundled README over the masked `.env` viewer, then close README
    app.open_bundled_readme();
    assert!(!app.viewer.as_ref().unwrap().env_masked());
    press(&mut app, KeyCode::Esc);

    // Original `.env` viewer returns still masked
    assert!(app.viewer.as_ref().unwrap().env_masked());
    let text = draw_text(&mut app, 100, 30);
    assert!(!text.contains("fake_super_secret_token_123"), "{text}");
    assert!(text.contains(&format!("API_KEY={MASK}")), "{text}");
}

#[test]
fn remote_symlink_opened_via_view_remote_and_search_hit_is_masked() {
    struct FakeProbeSsh {
        resolve_code: i32,
        resolve_stdout: &'static str,
    }
    impl crate::session::Cmd for FakeProbeSsh {
        fn run(&self, argv: &[OsString]) -> crate::session::CmdOutput {
            let raw = argv.last().map(|s| s.to_string_lossy()).unwrap_or_default();
            let cmd = crate::testutil::unwrap_login(&raw);
            if cmd.starts_with("if [ -L ") {
                return crate::session::CmdOutput {
                    code: Some(self.resolve_code),
                    stdout: self.resolve_stdout.as_bytes().to_vec(),
                    stderr: Vec::new(),
                };
            }
            let body = b"ENTER_SECRET=remote_enter_secret_99\n";
            let mut stdout = format!("{}\n", body.len()).into_bytes();
            stdout.extend_from_slice(body);
            crate::session::CmdOutput {
                code: Some(0),
                stdout,
                stderr: Vec::new(),
            }
        }
        fn run_interactive(&self, argv: &[OsString]) -> crate::session::CmdOutput {
            self.run(argv)
        }
    }

    for (code, target, label) in [
        (0, "/srv/app/.env\n", "resolved to .env"),
        (1, "", "probe command failure fails closed"),
        (
            crate::remote::LINK_UNRESOLVED,
            "",
            "no readlink -f fails closed",
        ),
    ] {
        let t = tempfile::tempdir().unwrap();
        let mut app = App::new(t.path().to_path_buf(), t.path().to_path_buf());
        let sess = Arc::new(crate::session::RemoteSession::new(
            "srv".into(),
            crate::remote::SshTarget {
                host: "example".into(),
                port: None,
                control_path: PathBuf::new(),
            },
            crate::remote::RemoteOs::Linux,
            crate::remote::ScpMode::Sftp,
            Arc::new(FakeProbeSsh {
                resolve_code: code,
                resolve_stdout: target,
            }),
        ));

        // 1. Direct view_remote (Enter / Open-with path, no EntryKind passed)
        app.view_remote(Arc::clone(&sess), PathBuf::from("/srv/app/app.conf"));
        settle_viewer_here(&mut app);
        let vw = draw_text(&mut app, 100, 30);
        assert!(
            vw.contains(&format!("ENTER_SECRET={MASK}")),
            "{label}: {vw}"
        );
        assert!(!vw.contains("remote_enter_secret_99"), "{label}: {vw}");
        press(&mut app, KeyCode::Esc);

        // 2. Remote search hit path (view_remote_at)
        app.view_remote_at(
            Arc::clone(&sess),
            PathBuf::from("/srv/app/app.conf"),
            1,
            Some("ENTER_SECRET".into()),
            Some("ENTER_SECRET=remote_enter_secret_99".into()),
        );
        settle_viewer_here(&mut app);
        let vw2 = draw_text(&mut app, 100, 30);
        assert!(
            vw2.contains(&format!("ENTER_SECRET={MASK}")),
            "{label}: {vw2}"
        );
        assert!(!vw2.contains("remote_enter_secret_99"), "{label}: {vw2}");
    }
}

#[cfg(unix)]
#[test]
fn two_hop_symlink_and_reloading_mask_env_on_open_symlink_viewer_mask_values() {
    let cfg = config_with("mask_env = false\n");
    let (t, mut app) = setup_env_dir();
    // Two-hop symlink: link1.conf -> link2.conf -> .env
    std::os::unix::fs::symlink(t.path().join(".env"), t.path().join("link2.conf")).unwrap();
    std::os::unix::fs::symlink(t.path().join("link2.conf"), t.path().join("link1.conf")).unwrap();
    app.configure(Some(cfg.path().to_path_buf()), Some("truecolor"));
    app.panels[0].show_hidden = true;
    app.reload_panel(0, None);
    settle(&mut app);

    // Open two-hop symlink while mask_env = false (no canonicalize yet; raw text shown)
    cursor_to_name(&mut app, "link1.conf");
    press(&mut app, KeyCode::F(3));
    settle_viewer_here(&mut app);
    assert!(!app.viewer.as_ref().unwrap().env_masked());
    let raw = draw_text(&mut app, 100, 30);
    assert!(raw.contains("fake_super_secret_token_123"), "{raw}");

    // Enable mask_env = true and reload: viewer clears raw text immediately,
    // reloads on worker, resolves 2-hop symlink -> .env, and opens masked!
    fs::write(cfg.path().join("config.toml"), "mask_env = true\n").unwrap();
    app.reload_config();
    let deadline = Instant::now() + Duration::from_secs(30);
    while app.task.is_some() && Instant::now() < deadline {
        app.tick();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(app.settings.mask_env);
    settle_viewer_here(&mut app);
    assert!(app.viewer.as_ref().unwrap().env_masked());
    let masked = draw_text(&mut app, 100, 30);
    assert!(!masked.contains("fake_super_secret_token_123"), "{masked}");
    assert!(masked.contains(&format!("API_KEY={MASK}")), "{masked}");
}

fn settle_search_here(app: &mut App) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        app.tick();
        if app.search.as_ref().is_some_and(|s| !s.running()) {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("search did not finish");
}

fn settle_search_preview(app: &mut App) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        app.tick();
        if app.search.as_ref().and_then(|s| s.preview()).is_some() {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("search preview did not settle");
}

/// `app.conf -> .env`, where links can be made.
fn link_to_env(t: &TempDir) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(t.path().join(".env"), t.path().join("app.conf")).unwrap();
    #[cfg(windows)]
    let _ = t;
}

fn reload_with(app: &mut App, cfg: &TempDir, text: &str) {
    fs::write(cfg.path().join("config.toml"), text).unwrap();
    app.reload_config();
    let start = Instant::now();
    while app.task.is_some() {
        assert!(start.elapsed() < Duration::from_secs(30), "no settings");
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn found(app: &App) -> Vec<String> {
    let hits = &app.search.as_ref().unwrap().hits;
    let mut names: Vec<_> = hits.iter().map(|h| h.rel.display().to_string()).collect();
    names.sort();
    names
}

/// Neither a link nor a line that matched by its value stays on the page.
#[test]
fn content_search_starts_again_when_masking_is_switched() {
    let cfg = config_with("mask_env = false\n");
    let (t, mut app) = setup_env_dir();
    link_to_env(&t);
    app.configure(Some(cfg.path().to_path_buf()), Some("truecolor"));
    app.panels[0].show_hidden = true;
    app.reload_panel(0, None);
    settle(&mut app);
    let secret = "fake_super_secret_token_123";
    app.start_search(String::new(), secret.into());
    settle_search_here(&mut app);
    let plain = found(&app);
    assert_eq!(plain.contains(&"app.conf".into()), cfg!(unix), "{plain:?}");
    assert!(plain.contains(&".env".into()), "{plain:?}");

    reload_with(&mut app, &cfg, "mask_env = true\n");
    let at_once = draw_text(&mut app, 140, 30);
    settle_search_here(&mut app);
    assert!(found(&app).is_empty(), "{:?}", found(&app));
    // (the text looked for is in the title)
    assert!(!at_once.contains(&format!("API_KEY={secret}")), "{at_once}");

    // while the search still runs: what comes later is masked as well
    reload_with(&mut app, &cfg, "mask_env = false\n");
    app.start_search(String::new(), "API_KEY".into());
    reload_with(&mut app, &cfg, "mask_env = true\n");
    settle_search_here(&mut app);
    let hits = &app.search.as_ref().unwrap().hits;
    let lines: Vec<_> = hits.iter().filter_map(|h| h.line.as_ref()).collect();
    assert!(lines.len() >= 2 && !lines.iter().any(|l| l.1.contains(secret)));

    // names alone: nothing is hidden there, the page stays as it is
    app.start_search("*.txt".into(), String::new());
    settle_search_here(&mut app);
    let names = found(&app);
    reload_with(&mut app, &cfg, "mask_env = false\n");
    assert_eq!(found(&app), names);
    assert!(!app.search.as_ref().unwrap().running());
}

/// Values that go on over lines and chunks are no text to find.
#[test]
fn content_search_finds_nothing_inside_a_long_value() {
    let (t, mut app) = setup_env_dir();
    let long = "x".repeat(70 * 1024);
    let text = format!(
        "FIRST=1\nNOTE=\"one\nneedle_in_quotes=2\nend\"\nLONG={long}needle_far_out\nLAST=needle_plain\nneedle_name=3\n"
    );
    fs::write(t.path().join("deep.env"), text).unwrap();
    app.panels[0].show_hidden = true;
    app.start_search("deep.env".into(), "needle_".into());
    settle_search_here(&mut app);
    let hits = &app.search.as_ref().unwrap().hits;
    let lines: Vec<_> = hits.iter().filter_map(|h| h.line.clone()).collect();
    assert_eq!(lines, [(7, format!("needle_name={MASK}"))]);
    // not masked: all of them
    app.settings.mask_env = false;
    app.start_search("deep.env".into(), "needle_".into());
    settle_search_here(&mut app);
    assert_eq!(app.search.as_ref().unwrap().hits.len(), 4);
}

/// The server stops after so many lines of a file, by values too.
#[test]
fn remote_grep_says_when_a_masked_file_was_cut_by_its_values() {
    use crate::grep_remote::{Builder, Rec};
    let needle = crate::search::Needle::compile("db", false, false).unwrap();
    let mut b = Builder::new(crate::pattern::Matcher::new(""), true, Some(needle));
    let most = crate::search::PER_FILE + 1;
    for n in 1..=most {
        assert_eq!(b.trimmed, 0, "{n}");
        let hit = b.hit(Rec {
            path: b"app/.env".to_vec(),
            line: Some(n),
            text: format!("PW_{n}=dbpass").into_bytes(),
            is_dir: false,
            cut: false,
        });
        assert!(hit.is_none());
    }
    assert_eq!(b.trimmed, 1);
}

#[test]
fn content_search_hides_secret_env_values_in_hits_symlinks_and_preview() {
    let (t, mut app) = setup_env_dir();
    link_to_env(&t);
    app.panels[0].show_hidden = true;
    app.reload_panel(0, None);
    settle(&mut app);

    // 1. Searching for a secret value must NOT match `.env` (or symlink `app.conf -> .env`)
    app.start_search(String::new(), "fake_super_secret_token_123".into());
    settle_search_here(&mut app);
    assert!(
        app.search.as_ref().unwrap().hits.is_empty(),
        "secret value must not be searchable: {:?}",
        app.search.as_ref().unwrap().hits
    );
    press(&mut app, KeyCode::Esc);

    // 2. Searching for PEM body or unparseable secret must also yield 0 hits
    app.start_search(String::new(), "FAKE_PEM_BODY_LINE_789".into());
    settle_search_here(&mut app);
    assert!(app.search.as_ref().unwrap().hits.is_empty());
    press(&mut app, KeyCode::Esc);

    // 3. Searching for `API_KEY` finds `.env`, `.env.example`, `notes.txt` (and symlink on unix)
    //    with `.env` snippet AND preview masked while `.env.example` / `notes.txt` stay plain
    app.start_search(String::new(), "API_KEY".into());
    settle_search_here(&mut app);
    let hits = &app.search.as_ref().unwrap().hits;
    let env_idx = hits
        .iter()
        .position(|h| h.rel == Path::new(".env"))
        .expect(".env hit");
    assert_eq!(
        hits[env_idx].line.as_ref().map(|(_, s)| s.as_str()),
        Some(format!("API_KEY={MASK}").as_str())
    );
    let ex_idx = hits
        .iter()
        .position(|h| h.rel == Path::new(".env.example"))
        .expect(".env.example hit");
    assert!(
        hits[ex_idx]
            .line
            .as_ref()
            .unwrap()
            .1
            .contains("example_placeholder_visible")
    );
    #[cfg(unix)]
    {
        let link_idx = hits
            .iter()
            .position(|h| h.rel == Path::new("app.conf"))
            .expect("app.conf symlink hit");
        assert_eq!(
            hits[link_idx].line.as_ref().map(|(_, s)| s.as_str()),
            Some(format!("API_KEY={MASK}").as_str())
        );
    }

    // Move cursor to `.env` hit and inspect the rendered hit list + search preview pane
    app.search.as_mut().unwrap().cursor = env_idx;
    settle_search_preview(&mut app);
    let screen = draw_text(&mut app, 140, 30);
    assert!(screen.contains(&format!("API_KEY={MASK}")), "{screen}");
    assert!(!screen.contains("fake_super_secret_token_123"), "{screen}");
    assert!(!screen.contains("fake_old_secret_456"), "{screen}");
    assert!(!screen.contains("FAKE_PEM_BODY_LINE_789"), "{screen}");
    assert!(!screen.contains("UNPARSEABLE_RAW_SECRET_999"), "{screen}");
}

#[test]
fn content_search_reload_mask_env_hides_open_hits_and_preview_immediately() {
    let cfg = config_with("mask_env = false\n");
    let (_t, mut app) = setup_env_dir();
    app.configure(Some(cfg.path().to_path_buf()), Some("truecolor"));
    app.panels[0].show_hidden = true;
    app.reload_panel(0, None);
    settle(&mut app);

    // With mask_env = false, search finds and previews raw `.env` values
    app.start_search(String::new(), "API_KEY".into());
    settle_search_here(&mut app);
    let env_idx = app
        .search
        .as_ref()
        .unwrap()
        .hits
        .iter()
        .position(|h| h.rel == Path::new(".env"))
        .unwrap();
    app.search.as_mut().unwrap().cursor = env_idx;
    settle_search_preview(&mut app);
    let raw = draw_text(&mut app, 140, 30);
    assert!(raw.contains("fake_super_secret_token_123"), "{raw}");

    // Enable mask_env = true and reload while search results stay open
    fs::write(cfg.path().join("config.toml"), "mask_env = true\n").unwrap();
    app.reload_config();
    let deadline = Instant::now() + Duration::from_secs(30);
    while app.task.is_some() && Instant::now() < deadline {
        app.tick();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(app.settings.mask_env);
    // The old preview is gone at once and the open hit is masked right away.
    // (On a slow machine the new search has one of its own by now.)
    if let Some(w) = app.search.as_ref().unwrap().preview() {
        let text = w.lines.join("\n");
        assert!(!text.contains("fake_super_secret_token_123"), "{text}");
    }
    let immediate = draw_text(&mut app, 140, 30);
    assert!(
        !immediate.contains("fake_super_secret_token_123"),
        "{immediate}"
    );

    // Settled preview is masked too
    settle_search_preview(&mut app);
    let masked = draw_text(&mut app, 140, 30);
    assert!(masked.contains(&format!("API_KEY={MASK}")), "{masked}");
    assert!(!masked.contains("fake_super_secret_token_123"), "{masked}");
}

#[test]
fn remote_grep_builder_masks_secret_env_hits_and_drops_value_only_matches() {
    use crate::grep_remote::{Builder, Rec};
    use crate::pattern::Matcher;
    use crate::search::Needle;

    // 1. Needle matching ONLY a secret value drops `.env` and `.envrc`, keeps `.env.example`
    let needle = Needle::compile("secret_tok", false, false).unwrap();
    let mut b = Builder::new(Matcher::new(""), true, Some(needle)).with_mask_env(true);
    let rec = |path: &[u8], text: &[u8]| Rec {
        path: path.to_vec(),
        line: Some(3),
        text: text.to_vec(),
        is_dir: false,
        cut: false,
    };
    assert!(b.hit(rec(b"app/.env", b"API_KEY=secret_tok_123")).is_none());
    assert!(
        b.hit(rec(b".envrc", b"export TOK=secret_tok_456"))
            .is_none()
    );
    let ex = b
        .hit(rec(b"app/.env.example", b"API_KEY=secret_tok_placeholder"))
        .expect(".env.example stays searchable");
    assert!(ex.line.unwrap().1.contains("secret_tok_placeholder"));

    // 2. Needle matching key name keeps `.env` hit with masked snippet
    let key_needle = Needle::compile("API_KEY", false, false).unwrap();
    let mut b2 = Builder::new(Matcher::new(""), true, Some(key_needle)).with_mask_env(true);
    let hit = b2
        .hit(rec(b"app/.env", b"API_KEY=secret_tok_123"))
        .expect("key name matches");
    assert_eq!(hit.line.unwrap().1, format!("API_KEY={MASK}"));

    // 3. With mask_env = false, raw match is returned
    let raw_needle = Needle::compile("secret_tok", false, false).unwrap();
    let mut b3 = Builder::new(Matcher::new(""), true, Some(raw_needle)).with_mask_env(false);
    let raw_hit = b3
        .hit(rec(b"app/.env", b"API_KEY=secret_tok_123"))
        .expect("raw match when mask_env = false");
    assert!(raw_hit.line.unwrap().1.contains("secret_tok_123"));
}
