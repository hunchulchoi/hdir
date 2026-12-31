//! HDIR-16/24: the F9 menu, choosing a theme, icons, and reading the settings again
//! on a worker.

use super::*;

#[test]
fn f9_opens_the_menu_with_the_listed_items_and_esc_or_f9_closes() {
    let (_t, mut app) = fixture();
    press(&mut app, KeyCode::F(9));
    assert_eq!(
        menu_items(&app),
        [
            "테마 선택",
            "숨김 파일 보기 토글",
            "키 설정 보기",
            "설정 다시 읽기",
            "설정 파일 편집",
            "설정 경고 보기",
            "연결 프로그램 선택",
            "즐겨찾기 (F11)",
            "최근 경로 (F12)",
            "디렉터리 트리 (\\ g t)",
            "정렬 (\\ s)",
            "파일 찾기 (\\ /)",
            "이름 일괄 변경 (\\ n)",
            "파일 내용 비교 (\\ x c)",
            "폴더 비교 (\\ x r)",
            "빠른 보기 (\\ z q)",
            "로그 따라가기 (\\ x l)",
            "열 구성 전환 (\\ z c)",
            "파일 점프 (\\ j)",
            "폴더 점프 (\\ g z)",
            "작업 목록 (\\ w)",
            "실패 기록 (\\ x h)",
            "별칭 관리 (\\ A)",
            "명령 팔레트 (\\ p)",
            "영구 삭제 (\\ D)",
            "동반 도구 (\\ x z)",
            "플러그인 (\\ x +)",
            "드라이브·서버 (\\ g d)",
            "셸 열기 (\\ !)",
            "패널 새로 고침 (\\ z r)",
            "서버에서 나오기 (\\ R x)",
            "배포 레시피 (\\ x D)",
            "작업 저널 (\\ x J)",
            "설정 (\\ z o)",
        ]
    );
    let text = draw_text(&mut app, 80, 24);
    assert!(
        text.contains("테마 선택") && text.contains("설정 경고 보기"),
        "{text}"
    );
    press(&mut app, KeyCode::Esc);
    assert!(app.menu.is_none());
    press(&mut app, KeyCode::F(9));
    press(&mut app, KeyCode::F(9));
    assert!(app.menu.is_none(), "F9 toggles the menu");
}

#[test]
fn menu_captures_navigation_keys() {
    let (_t, mut app) = fixture();
    press(&mut app, KeyCode::F(9));
    press(&mut app, KeyCode::Down);
    assert_eq!(app.menu.as_ref().unwrap().menu.cursor, 1);
    assert_eq!(app.panels[0].cursor, 0);
    press(&mut app, KeyCode::F(5));
    assert!(app.dialog.is_none());
    assert!(app.menu.is_some());
}

#[test]
fn menu_warning_item_shows_count() {
    let (_t, _c, mut app) = app_with_dir("[theme]\nclassic = \"nope\"\n");
    press(&mut app, KeyCode::F(9));
    assert_eq!(menu_items(&app)[5], "설정 경고 보기 (1)");
}

#[test]
fn menu_toggle_hidden_item_toggles_and_closes() {
    let (_t, mut app) = fixture();
    press(&mut app, KeyCode::F(9));
    pick(&mut app, "숨김 파일");
    assert!(app.menu.is_none());
    settle(&mut app);
    assert!(app.panels[0].entries.iter().any(|e| e.name == ".h"));
}

#[test]
fn menu_key_settings_and_warnings_open_pages() {
    let (_t, _c, mut app) = app_with_dir("[theme]\nclassic = \"nope\"\n");
    press(&mut app, KeyCode::F(9));
    pick(&mut app, "키 설정 보기");
    assert!(app.menu.is_none());
    assert!(page_text(&app).contains("설정 파일:"));
    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::F(9));
    pick(&mut app, "설정 경고 보기");
    assert!(page_text(&app).contains("nope"));
}

#[test]
fn menu_reload_item_reloads_and_closes() {
    let (_t, cfg, mut app) = app_with_dir("");
    fs::write(
        cfg.path().join("config.toml"),
        "[theme]\nclassic = \"dark\"\n",
    )
    .unwrap();
    press(&mut app, KeyCode::F(9));
    pick(&mut app, "설정 다시 읽기");
    settle_task(&mut app);
    assert!(app.menu.is_none());
    assert_eq!(app.theme.name, "dark");
    assert_eq!(app.status.as_deref(), Some("설정을 다시 읽었음"));
}

fn open_theme_menu(app: &mut App) {
    press(app, KeyCode::F(9));
    pick(app, "테마 선택");
}

#[test]
fn theme_menu_lists_builtin_then_user_themes_with_cursor_on_current() {
    let (_t, cfg, mut app) = app_with_dir("[theme]\nclassic = \"dark\"\n");
    fs::create_dir(cfg.path().join("themes")).unwrap();
    fs::write(cfg.path().join("themes/mine.toml"), "base = \"dark\"\n").unwrap();
    fs::write(
        cfg.path().join("themes/dark.toml"),
        "[colors]\nbg = \"#010203\"\n",
    )
    .unwrap();
    app.reload_config();
    settle_task(&mut app);
    open_theme_menu(&mut app);
    let items = menu_items(&app);
    assert_eq!(
        items,
        [
            "mdir",
            "mdir-red",
            "mdir-green",
            "mdir-blue",
            "dark",
            "light",
            "dracula",
            "night-owl",
            "nord",
            "tokyo-night",
            "gruvbox-dark",
            "mine",
            "+ 클립보드에서 테마 가져오기",
        ],
        "built-ins first, user themes after; same name is listed once"
    );
    assert_eq!(app.menu.as_ref().unwrap().menu.cursor, 4, "current theme");
}

#[test]
fn user_windows_terminal_json_themes_load_and_clipboard_import_applies_and_persists() {
    let (_t, cfg, mut app) = app_with_dir("");
    fs::create_dir_all(cfg.path().join("themes")).unwrap();
    fs::write(
        cfg.path().join("themes/custom-wt.json"),
        r##"{
            "name": "One Half Dark",
            "background": "#282C34",
            "foreground": "#DCDFE4",
            "blue": "#61AFEF",
            "green": "#98C379",
            "red": "#E06C75",
            "yellow": "#E5C07B"
        }"##,
    )
    .unwrap();
    app.reload_config();
    settle_task(&mut app);

    open_theme_menu(&mut app);
    let items = menu_items(&app);
    assert!(items.contains(&"One Half Dark".to_string()), "{items:?}");
    press(&mut app, KeyCode::Esc);

    // Import a Windows Terminal JSON scheme from the clipboard via the theme menu
    app.clipboard_read = |_| {
        Ok(r##"{
            "name": "SynthWave 84",
            "background": "#262335",
            "foreground": "#FFFFFF",
            "selectionBackground": "#463465",
            "blue": "#36F9F6",
            "red": "#FE4450",
            "green": "#72F1B8",
            "yellow": "#FEDE5D"
        }"##
        .into())
    };
    open_theme_menu(&mut app);
    pick(&mut app, "+ 클립보드에서 테마 가져오기");
    settle_task(&mut app);

    assert_eq!(app.theme.name, "SynthWave 84");
    assert_eq!(app.settings.config.theme.classic, "SynthWave 84");
    assert!(cfg.path().join("themes/synthwave-84.json").exists());
    // Survives reload from disk
    app.reload_config();
    settle_task(&mut app);
    assert_eq!(app.theme.name, "SynthWave 84");
}

#[test]
fn clipboard_theme_import_rejects_empty_invalid_and_oversized_without_changing_theme() {
    let (_t, cfg, mut app) = app_with_dir("");
    assert_eq!(app.theme.name, "mdir");

    // 1. Empty clipboard
    app.clipboard_read = |_| Ok("   \n".into());
    open_theme_menu(&mut app);
    pick(&mut app, "+ 클립보드에서 테마 가져오기");
    settle_task(&mut app);
    assert_eq!(app.theme.name, "mdir");
    let why = |app: &mut App| {
        let text = draw_text(app, 100, 30);
        press(app, KeyCode::Esc);
        text
    };
    let text = why(&mut app);
    assert!(text.contains("비어"), "{text}");

    // 2. Plain text that is not a theme JSON
    app.clipboard_read = |_| Ok("not a theme at all".into());
    open_theme_menu(&mut app);
    pick(&mut app, "+ 클립보드에서 테마 가져오기");
    settle_task(&mut app);
    assert_eq!(app.theme.name, "mdir");
    let text = why(&mut app);
    assert!(text.contains("테마 JSON이 아님"), "{text}");

    // 3. Oversized (> 1 MiB) payload
    app.clipboard_read = |_| Ok("x".repeat(crate::clipboard::MAX_READ + 1));
    open_theme_menu(&mut app);
    pick(&mut app, "+ 클립보드에서 테마 가져오기");
    settle_task(&mut app);
    assert_eq!(app.theme.name, "mdir");
    let text = why(&mut app);
    assert!(text.contains("1 MiB"), "{text}");
    assert!(
        !cfg.path().join("themes").exists()
            || fs::read_dir(cfg.path().join("themes")).unwrap().count() == 0
    );
}

#[test]
fn clipboard_theme_import_never_overwrites_different_scheme_sharing_slug() {
    let (_t, cfg, mut app) = app_with_dir("");
    fs::create_dir_all(cfg.path().join("themes")).unwrap();
    // Pre-existing user file with the fallback slug must NOT be clobbered
    fs::write(
        cfg.path().join("themes/imported-theme.json"),
        "{ \"note\": 1 }",
    )
    .unwrap();

    // Two distinct all-Hangul theme names both slug to `imported-theme`
    app.clipboard_read =
        |_| Ok(r##"{"name":"내테마하나","background":"#101010","foreground":"#EEEEEE"}"##.into());
    open_theme_menu(&mut app);
    pick(&mut app, "+ 클립보드에서 테마 가져오기");
    settle_task(&mut app);
    assert_eq!(app.theme.name, "내테마하나");
    assert!(cfg.path().join("themes/imported-theme-2.json").exists());
    assert_eq!(
        fs::read_to_string(cfg.path().join("themes/imported-theme.json")).unwrap(),
        "{ \"note\": 1 }"
    );

    app.clipboard_read =
        |_| Ok(r##"{"name":"내테마둘","background":"#202020","foreground":"#DDDDDD"}"##.into());
    open_theme_menu(&mut app);
    pick(&mut app, "+ 클립보드에서 테마 가져오기");
    settle_task(&mut app);
    assert_eq!(app.theme.name, "내테마둘");
    assert!(cfg.path().join("themes/imported-theme-3.json").exists());

    // `Night Owl` vs `night-owl` share slug `night-owl` -> both preserved!
    app.clipboard_read =
        |_| Ok(r##"{"name":"Night Owl","background":"#011627","foreground":"#D6DEEB"}"##.into());
    open_theme_menu(&mut app);
    pick(&mut app, "+ 클립보드에서 테마 가져오기");
    settle_task(&mut app);
    assert!(cfg.path().join("themes/night-owl.json").exists());

    app.clipboard_read =
        |_| Ok(r##"{"name":"night-owl","background":"#022030","foreground":"#FFFFFF"}"##.into());
    open_theme_menu(&mut app);
    pick(&mut app, "+ 클립보드에서 테마 가져오기");
    settle_task(&mut app);
    assert!(cfg.path().join("themes/night-owl-2.json").exists());

    // All 4 imported themes reload cleanly from disk
    app.reload_config();
    settle_task(&mut app);
    let loaded: Vec<&str> = app
        .settings
        .user_themes
        .iter()
        .map(|t| t.name.as_str())
        .collect();
    for expected in ["내테마하나", "내테마둘", "Night Owl", "night-owl"] {
        assert!(
            loaded.contains(&expected),
            "missing {expected} in {loaded:?}"
        );
    }
}

#[test]
fn clipboard_theme_import_refuses_to_overwrite_edited_same_name_and_keeps_symlink_and_dedupes_identical()
 {
    let (_t, cfg, mut app) = app_with_dir("");
    let themes_dir = cfg.path().join("themes");
    fs::create_dir_all(&themes_dir).unwrap();

    // 1. Same bytes imported twice -> only one file (0600 on Unix), no -2.json
    const SAME_JSON: &str = r##"{"name":"Oceanic","background":"#1B2B34","foreground":"#D8DEE9"}"##;
    app.clipboard_read = |_| Ok(SAME_JSON.into());
    open_theme_menu(&mut app);
    pick(&mut app, "+ 클립보드에서 테마 가져오기");
    settle_task(&mut app);
    assert_eq!(app.theme.name, "Oceanic");
    let oceanic = themes_dir.join("oceanic.json");
    assert!(oceanic.exists());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&oceanic).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "imported theme file must be 0600");
    }

    open_theme_menu(&mut app);
    pick(&mut app, "+ 클립보드에서 테마 가져오기");
    settle_task(&mut app);
    assert!(oceanic.exists());
    assert!(
        !themes_dir.join("oceanic-2.json").exists(),
        "identical re-import must not create a duplicate file"
    );

    // 2. Edited file with same scheme name -> kept byte-for-byte, error names themes/oceanic.json
    let edited =
        r##"{"name":"Oceanic","background":"#101820","foreground":"#FFFFFF","customKey":true}"##;
    fs::write(&oceanic, edited).unwrap();
    app.clipboard_read = |_| Ok(SAME_JSON.into());
    open_theme_menu(&mut app);
    pick(&mut app, "+ 클립보드에서 테마 가져오기");
    settle_task(&mut app);
    assert_eq!(
        fs::read_to_string(&oceanic).unwrap(),
        edited,
        "edited file must be kept byte-for-byte"
    );
    assert!(!themes_dir.join("oceanic-2.json").exists());
    let status = app.status.clone().unwrap_or_default();
    assert!(
        status.contains("themes/oceanic.json"),
        "error should name existing file: {status}"
    );

    // 3. Symlink at themes/<slug>.json counts as taken -> target untouched, creates <slug>-2.json
    #[cfg(unix)]
    {
        let outside = cfg.path().join("outside.txt");
        fs::write(&outside, "DO NOT TOUCH").unwrap();
        let link = themes_dir.join("linked-theme.json");
        std::os::unix::fs::symlink(&outside, &link).unwrap();

        app.clipboard_read = |_| {
            Ok(r##"{"name":"Linked Theme","background":"#111111","foreground":"#EEEEEE"}"##.into())
        };
        open_theme_menu(&mut app);
        pick(&mut app, "+ 클립보드에서 테마 가져오기");
        settle_task(&mut app);
        assert_eq!(fs::read_to_string(&outside).unwrap(), "DO NOT TOUCH");
        assert!(
            fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert!(themes_dir.join("linked-theme-2.json").exists());
    }
}

#[test]
fn theme_cursor_move_previews_and_esc_restores() {
    let (_t, cfg, mut app) = app_with_dir("");
    let before = fs::read_to_string(cfg.path().join("config.toml")).unwrap();
    open_theme_menu(&mut app);
    assert_eq!(app.theme.name, "mdir");
    press(&mut app, KeyCode::Down);
    assert_eq!(app.theme.name, "mdir-red");
    press(&mut app, KeyCode::Down);
    assert_eq!(app.theme.name, "mdir-green");
    press(&mut app, KeyCode::Esc);
    assert!(app.menu.is_none());
    assert_eq!(app.theme.name, "mdir", "Esc restores the previous theme");
    assert_eq!(app.settings.config.theme.classic, "mdir");
    assert_eq!(
        fs::read_to_string(cfg.path().join("config.toml")).unwrap(),
        before
    );
}

#[test]
fn theme_enter_saves_for_the_current_mode_preserving_the_file() {
    let (_t, cfg, mut app) = app_with_dir("# mine\n[keys]\npreset = \"mdir\"\n");
    open_theme_menu(&mut app);
    for _ in 0..4 {
        press(&mut app, KeyCode::Down); // the last one: dark
    }
    press(&mut app, KeyCode::Enter);
    settle_task(&mut app);
    assert!(app.menu.is_none());
    assert_eq!(app.theme.name, "dark");
    assert_eq!(app.settings.config.theme.classic, "dark");
    assert_eq!(app.settings.config.theme.dev, "mdir");
    let saved = fs::read_to_string(cfg.path().join("config.toml")).unwrap();
    assert!(
        saved.starts_with("# mine\n[keys]\npreset = \"mdir\"\n"),
        "{saved}"
    );
    assert!(saved.contains("[theme]\nclassic = \"dark\""), "{saved}");
    assert!(app.status.as_deref().unwrap().contains("dark"));
    // survives a reload from disk
    app.reload_config();
    settle_task(&mut app);
    assert_eq!(app.theme.name, "dark");
}

#[test]
fn theme_save_targets_dev_key_in_dev_mode_and_keeps_classic() {
    let (_t, cfg, mut app) = app_with_dir("[theme]\nclassic = \"light\"\n");
    app.set_mode(Mode::Dev);
    open_theme_menu(&mut app);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter); // mdir-red
    settle_task(&mut app);
    assert_eq!(app.theme.name, "mdir-red");
    app.set_mode(Mode::Classic);
    assert_eq!(app.theme.name, "light", "classic untouched");
    let (c, w) = config::load_config(Some(cfg.path()));
    assert!(w.is_empty());
    assert_eq!(
        (c.theme.classic.as_str(), c.theme.dev.as_str()),
        ("light", "mdir-red")
    );
}

#[test]
fn theme_preview_honors_256_color_fallback() {
    let (_t, mut app) = fixture();
    app.configure(None, Some("256color"));
    open_theme_menu(&mut app);
    press(&mut app, KeyCode::Down);
    assert_eq!(app.theme, theme::builtin("mdir-red").unwrap().to_256());
}

#[test]
fn icons_follow_the_setting_at_startup_and_on_reload() {
    let cfg = config_with("icons = \"nerd\"\n");
    let (_t, mut app) = fixture();
    assert!(!app.icons_on);
    app.configure(Some(cfg.path().to_path_buf()), Some("truecolor"));
    assert!(app.icons_on);
    fs::write(cfg.path().join("config.toml"), "icons = \"none\"\n").unwrap();
    app.reload_config();
    settle_task(&mut app);
    assert!(!app.icons_on);
    // the resolver gets the parsed setting, so `auto` can say yes
    app.icons_resolve = |m| m == crate::icons::IconMode::Auto;
    fs::write(cfg.path().join("config.toml"), "").unwrap();
    app.reload_config();
    settle_task(&mut app);
    assert!(app.icons_on);
}

#[test]
fn the_front_end_decides_what_auto_icons_means() {
    let (_t, mut app) = fixture();
    app.set_auto_icons(Some(true));
    let cfg = config_with("");
    app.configure(Some(cfg.path().to_path_buf()), Some("truecolor"));
    assert!(app.icons_on, "auto follows the front end");
    // an explicit setting still wins
    fs::write(cfg.path().join("config.toml"), "icons = \"none\"\n").unwrap();
    app.reload_config();
    settle_task(&mut app);
    assert!(!app.icons_on);
    // and so does `auto` on a reload, resolved on the worker
    fs::write(cfg.path().join("config.toml"), "icons = \"auto\"\n").unwrap();
    app.reload_config();
    settle_task(&mut app);
    assert!(app.icons_on);
    app.set_auto_icons(Some(false));
    app.reload_config();
    settle_task(&mut app);
    assert!(!app.icons_on);
}

#[test]
fn without_a_front_end_decision_auto_asks_the_terminal_check() {
    let (_t, mut app) = fixture();
    app.icons_resolve = |m| m == crate::icons::IconMode::Auto;
    let cfg = config_with("");
    app.configure(Some(cfg.path().to_path_buf()), None);
    assert!(app.icons_on);
}

#[test]
fn only_a_copy_by_the_terminal_is_dropped_and_the_rest_waits_for_a_box() {
    let (_t, mut app) = fixture();
    queue_every_pending_action(&mut app);
    assert!(!app.drop_osc52("no terminal"));
    assert_eq!(app.status, None);
    app.osc_out.push_back(b"\x1b]52;c;QQ==\x07".to_vec());
    assert!(app.drop_osc52("no terminal"));
    assert!(app.osc_out.is_empty() && app.has_pending_edit());
    assert!(app.has_pending_shell());
    assert!(app.has_pending_run());
    assert!(app.has_pending_master());
    assert_eq!(app.status.as_deref(), Some("no terminal"));
}

#[test]
fn dropping_no_copy_leaves_the_status() {
    let (_t, mut app) = fixture();
    app.status = Some("keep".into());
    assert!(!app.drop_osc52("x"));
    assert_eq!(app.status.as_deref(), Some("keep"));
}

#[test]
fn the_reload_result_carries_icons_resolved_off_the_ui_thread() {
    static RESOLVED_ON: std::sync::Mutex<Option<std::thread::ThreadId>> =
        std::sync::Mutex::new(None);
    let cfg = config_with("");
    let (_t, mut app) = fixture();
    app.configure(Some(cfg.path().to_path_buf()), None);
    app.icons_resolve = |_| {
        *RESOLVED_ON.lock().unwrap() = Some(std::thread::current().id());
        true
    };
    assert!(!app.icons_on);
    app.reload_config();
    settle_task(&mut app);
    assert!(app.icons_on);
    let on = RESOLVED_ON.lock().unwrap().expect("resolver ran");
    assert_ne!(on, std::thread::current().id());
}

#[test]
fn startup_configure_within_resolves_auto_icons_off_the_ui_thread() {
    static STARTUP_THREAD: std::sync::Mutex<Option<std::thread::ThreadId>> =
        std::sync::Mutex::new(None);
    static STARTUP_GATE: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
    let gate = STARTUP_GATE.get_or_init(|| std::sync::Mutex::new(()));
    *STARTUP_THREAD.lock().unwrap() = None;

    let cfg = config_with("icons = \"auto\"\n");
    let cfg_path = cfg.path().to_path_buf();
    let (configured_tx, configured_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let (done_tx, done_rx) = std::sync::mpsc::channel();

    // Hold the resolver behind a gate (like a slow/dead PrefsCustomFolder) and
    // run `configure_within` on a worker thread with `recv_timeout` so a
    // regression fails instead of hanging.
    let held = gate.lock().unwrap();
    std::thread::spawn(move || {
        let (_t, mut app) = fixture();
        app.icons_resolve = |_| {
            let _g = STARTUP_GATE.get().unwrap().lock().unwrap();
            *STARTUP_THREAD.lock().unwrap() = Some(std::thread::current().id());
            true
        };
        let caller = std::thread::current().id();
        app.configure_within(Some(cfg_path), None, std::time::Duration::from_millis(30));
        // (a) All config files arrived, only icons are slow: no false config
        // warning, no status notice, and no waiting on `start.config` at exit.
        let _ = configured_tx.send((
            app.icons_on,
            app.status.clone(),
            app.settings.warnings.clone(),
            app.start.config.is_some(),
            caller,
        ));
        let _ = release_rx.recv();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !app.icons_on && std::time::Instant::now() < deadline {
            let _ = app.tick();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let _ = done_tx.send(app.icons_on);
    });

    let (icons_at_start, status, warnings, waits_config, caller) = configured_rx
        .recv_timeout(std::time::Duration::from_secs(10))
        .expect("configure_within hung on slow icons_resolve");
    assert!(
        !icons_at_start,
        "auto icons must stay off while the startup worker is still reading"
    );
    assert!(
        status.is_none(),
        "slow terminal icons must not show a config-folder notice: {status:?}"
    );
    assert!(
        warnings.is_empty(),
        "slow terminal icons must not add a config warning: {warnings:?}"
    );
    assert!(
        !waits_config,
        "slow terminal icons must not keep start.config open for end-of-run waits"
    );
    drop(held);
    let _ = release_tx.send(());

    let icons_after = done_rx
        .recv_timeout(std::time::Duration::from_secs(10))
        .expect("startup worker test thread hung");
    assert!(icons_after, "late start.icons answer never arrived");
    let on = STARTUP_THREAD.lock().unwrap().expect("resolver ran");
    assert_ne!(
        on, caller,
        "startup auto icons must resolve off the UI thread"
    );
}

#[test]
fn startup_auto_icons_turn_on_even_when_config_folder_does_not_answer() {
    let (_t, mut app) = fixture();
    let cfg = config_with("");
    let cfg_path = cfg.path().to_path_buf();
    // Simulate a hanging config folder (channel stays open with no parts sent).
    let (_hold_cfg, cfg_rx) = std::sync::mpsc::channel();
    let (_hold_home, home_rx) = std::sync::mpsc::channel();
    app.reads_began(
        Some(cfg_path.clone()),
        crate::start_files::Reads {
            config: cfg_rx,
            home: home_rx,
        },
    );
    app.icons_resolve = |_| true;
    app.configure_within(Some(cfg_path), None, std::time::Duration::from_millis(50));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !app.icons_on {
        assert!(
            std::time::Instant::now() < deadline,
            "auto icons must turn on when terminal has Nerd Font even if config folder hangs"
        );
        let _ = app.tick();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

#[test]
fn startup_icons_none_never_calls_resolver_and_reload_beats_late_startup_icons() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static CALLS: AtomicUsize = AtomicUsize::new(0);
    CALLS.store(0, Ordering::SeqCst);

    // (c) `icons = "none"` never calls the resolver at startup.
    let (_t, mut app) = fixture();
    let cfg = config_with("icons = \"none\"\n");
    app.icons_resolve = |_| {
        CALLS.fetch_add(1, Ordering::SeqCst);
        true
    };
    app.configure_within(
        Some(cfg.path().to_path_buf()),
        None,
        std::time::Duration::from_millis(50),
    );
    assert!(!app.icons_on);
    assert_eq!(
        CALLS.load(Ordering::SeqCst),
        0,
        "icons = \"none\" must not call icons_resolve"
    );

    // Late startup answer must not overwrite a reloaded config.
    static LATE_GATE: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
    let gate = LATE_GATE.get_or_init(|| std::sync::Mutex::new(()));
    let cfg2 = config_with("icons = \"auto\"\n");
    let (_t2, mut app2) = fixture();
    app2.icons_resolve = |_| {
        let _g = LATE_GATE.get().unwrap().lock().unwrap();
        true
    };
    let held = gate.lock().unwrap();
    app2.configure_within(
        Some(cfg2.path().to_path_buf()),
        None,
        std::time::Duration::from_millis(20),
    );
    assert!(!app2.icons_on);
    // Reload config to resolve `auto` -> `false` before the startup worker finishes.
    app2.icons_resolve = |_| false;
    app2.reload_config();
    settle_task(&mut app2);
    assert!(!app2.icons_on);
    // Release startup worker (which returns `true`): reload must win!
    drop(held);
    std::thread::sleep(std::time::Duration::from_millis(30));
    let _ = app2.tick();
    assert!(
        !app2.icons_on,
        "late startup icons answer must not override a reloaded config"
    );
}

#[test]
fn reload_config_runs_on_the_background_runner() {
    let (_t, cfg, mut app) = app_with_dir("");
    fs::write(
        cfg.path().join("config.toml"),
        "[theme]\nclassic = \"dark\"\n",
    )
    .unwrap();
    app.reload_config();
    assert!(app.task.is_some(), "IO runs on a worker");
    assert_eq!(app.status.as_deref(), Some("설정 읽는 중…"));
    assert_eq!(app.theme.name, "mdir", "applied only from tick()");
    settle_task(&mut app);
    assert_eq!(app.theme.name, "dark");
    assert_eq!(app.status.as_deref(), Some("설정을 다시 읽었음"));
}

#[test]
fn theme_commit_saves_on_the_background_runner() {
    let (_t, cfg, mut app) = app_with_dir("");
    open_theme_menu(&mut app);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    assert!(app.task.is_some(), "save runs on a worker");
    assert_eq!(app.status.as_deref(), Some("테마 저장 중…"));
    assert_eq!(app.theme.name, "mdir-red", "applied in memory at once");
    settle_task(&mut app);
    assert_eq!(app.status.as_deref(), Some("테마 저장: mdir-red (classic)"));
    let (c, _) = config::load_config(Some(cfg.path()));
    assert_eq!(c.theme.classic, "mdir-red");
}

#[test]
fn theme_preview_does_no_io_and_starts_no_task() {
    let (_t, _cfg, mut app) = app_with_dir("");
    open_theme_menu(&mut app);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    assert!(app.task.is_none());
    assert_eq!(app.theme.name, "mdir-green");
}

#[test]
fn config_io_is_refused_while_another_task_runs() {
    let (_t, cfg, mut app) = app_with_dir("");
    let (_tx, rx) = std::sync::mpsc::channel();
    app.task = Some(BgTask {
        rx,
        kind: BgKind::Undo,
    });
    fs::write(
        cfg.path().join("config.toml"),
        "[theme]\nclassic = \"dark\"\n",
    )
    .unwrap();
    app.reload_config();
    assert_eq!(app.status.as_deref(), Some("작업 진행 중"));
    assert_eq!(app.theme.name, "mdir");
    open_theme_menu(&mut app);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.status.as_deref(), Some("작업 진행 중"));
    assert_eq!(app.theme.name, "mdir", "nothing half-applied");
    assert_eq!(app.settings.config.theme.classic, "mdir");
}

#[test]
fn theme_save_failure_is_reported_and_theme_stays_for_the_session() {
    let (_t, mut app) = fixture(); // no config dir
    open_theme_menu(&mut app);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    settle_task(&mut app);
    assert!(
        app.status.as_deref().unwrap().contains("저장 실패"),
        "{:?}",
        app.status
    );
    assert_eq!(app.theme.name, "mdir-red");
}

#[test]
fn menu_keys_are_remappable() {
    let (_t, _c, mut app) = app_with_dir("[keys.menu]\ncancel = [\"x\"]\n");
    press(&mut app, KeyCode::F(9));
    press(&mut app, KeyCode::Esc);
    assert!(app.menu.is_some(), "Esc was rebound away");
    press(&mut app, KeyCode::Char('x'));
    assert!(app.menu.is_none());
}
