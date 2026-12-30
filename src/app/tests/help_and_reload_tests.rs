//! HDIR-20: help, the key settings page, reading the settings again.

use super::*;

#[test]
fn f1_opens_the_help_screen_and_esc_closes_it() {
    let (_t, mut app) = fixture();
    press(&mut app, KeyCode::F(1));
    assert!(app.screen.is_some());
    let text = draw_text(&mut app, 80, 24);
    assert!(text.contains("도움말"), "{text}");
    // the file work is the first group
    assert!(text.contains("F5, Alt+5"), "{text}");
    press(&mut app, KeyCode::Esc);
    assert!(app.screen.is_none());
    assert!(app.running);
}

#[test]
fn help_screen_takes_all_keys_and_scrolls() {
    let (_t, mut app) = fixture();
    press(&mut app, KeyCode::F(1));
    draw_text(&mut app, 80, 10);
    press(&mut app, KeyCode::PageDown);
    assert!(app.screen.as_ref().unwrap().scroll > 1);
    // into the table, and through it
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Down);
    assert_eq!(app.panels[0].cursor, 0, "panel must not move");
    press(&mut app, KeyCode::F(5));
    assert!(app.dialog.is_none(), "no copy dialog from help");
    press(&mut app, KeyCode::End);
    assert!(app.screen.as_ref().unwrap().scroll > 1);
    press(&mut app, KeyCode::F(1));
    assert!(app.screen.is_none());
    assert!(app.running, "F1 only closes the help");
}

#[test]
fn f1_help_is_a_modal_box_over_the_panels() {
    let (_t, mut app) = fixture();
    press(&mut app, KeyCode::F(1));
    assert!(app.screen.as_ref().unwrap().is_modal());
    let text = draw_text(&mut app, 100, 40);
    let rows: Vec<&str> = text.lines().collect();
    // the panels show above, below and beside the box
    assert!(rows[0].contains("7새폴더"), "{}", rows[0]);
    assert!(
        rows[1].contains("경로") && !rows[1].contains("도움말"),
        "{}",
        rows[1]
    );
    assert!(rows[3].contains("도움말"), "{}", rows[3]);
    assert!(rows[4].contains("[일반 단축키]"), "{}", rows[4]);
    assert!(rows[5].contains("─ 패널 · 파일 작업 ─"), "{}", rows[5]);
    // (the cursor is on `..`: copying and more do not work there)
    assert!(rows[6].contains("흐린 항목"), "{}", rows[6]);
}

#[test]
fn other_text_screens_stay_full_screen_and_unsearchable() {
    let (_t, mut app) = fixture();
    app.open_key_settings();
    assert!(!app.screen.as_ref().unwrap().is_modal());
    press(&mut app, KeyCode::Char('x'));
    assert!(app.screen.as_ref().unwrap().query.is_empty());
    assert!(app.screen.is_some());
    press(&mut app, KeyCode::Char('q'));
    assert!(app.screen.is_none(), "q still closes the key settings");
}

#[test]
fn typing_in_the_help_searches_and_does_not_close_it() {
    let (_t, mut app) = fixture();
    press(&mut app, KeyCode::F(1));
    press(&mut app, KeyCode::Char('q'));
    assert!(app.screen.is_some() && app.running);
    assert_eq!(app.screen.as_ref().unwrap().query, "q");
    assert_eq!(app.panels[0].cursor, 0, "the panel must not move");
    press(&mut app, KeyCode::Backspace);
    type_text(&mut app, "F7 j?");
    let s = app.screen.as_ref().unwrap();
    assert_eq!(s.query, "F7 j?");
    press_mods(&mut app, KeyCode::Char('u'), KeyModifiers::CONTROL);
    assert_eq!(app.screen.as_ref().unwrap().query, "");
    type_text(&mut app, "ctrl+g");
    let s = app.screen.as_ref().unwrap();
    assert!(
        s.shown().iter().any(|l| l.contains("Ctrl+G")),
        "{:?}",
        s.shown()
    );
    assert!(s.shown().len() < s.lines.len());
}

#[test]
fn esc_in_the_help_clears_the_search_first_and_then_closes() {
    let (_t, mut app) = fixture();
    press(&mut app, KeyCode::F(1));
    type_text(&mut app, "복사");
    press(&mut app, KeyCode::Esc);
    assert_eq!(app.screen.as_ref().unwrap().query, "");
    press(&mut app, KeyCode::Esc);
    assert!(app.screen.is_none());
    // Enter closes too, even with a query
    press(&mut app, KeyCode::F(1));
    type_text(&mut app, "x");
    press(&mut app, KeyCode::Enter);
    assert!(app.screen.is_none());
}

#[test]
fn the_help_scrolls_the_filtered_list_with_the_arrow_keys() {
    let (_t, mut app) = fixture();
    press(&mut app, KeyCode::F(1));
    type_text(&mut app, "a");
    draw_text(&mut app, 80, 12);
    // from match to match, and the page goes along
    let s = app.screen.as_ref().unwrap();
    let matches = s.entries();
    assert_eq!(s.cursor_at(), matches.first().copied());
    for want in &matches[1..=12] {
        press(&mut app, KeyCode::Down);
        assert_eq!(app.screen.as_ref().unwrap().cursor_at(), Some(*want));
    }
    assert!(app.screen.as_ref().unwrap().scroll > 0);
    press(&mut app, KeyCode::End);
    // by drawn lines: the box's bottom border says "last/total"
    let end = app.screen.as_ref().unwrap().scroll;
    let at = format!(" {0}/{0} ", end + 8);
    let text = draw_text(&mut app, 80, 12);
    assert!(end > 0 && text.contains(&at), "{at}: {text}");
    press(&mut app, KeyCode::Down);
    assert_eq!(app.screen.as_ref().unwrap().scroll, end);
    press(&mut app, KeyCode::Home);
    assert_eq!(app.screen.as_ref().unwrap().scroll, 0);
}

#[test]
fn the_vim_help_takes_j_k_and_question_mark_as_search() {
    let (_t, mut app) = configured("[keys]\npreset = \"vim\"\n", Some("truecolor"));
    press(&mut app, KeyCode::F(1));
    type_text(&mut app, "jk?");
    assert!(app.screen.is_some());
    assert_eq!(app.screen.as_ref().unwrap().query, "jk?");
}

#[test]
fn viewer_f1_opens_the_same_searchable_modal() {
    let (_t, mut app) = fixture();
    for _ in 0..3 {
        press(&mut app, KeyCode::Down);
    }
    press(&mut app, KeyCode::F(3));
    assert!(app.viewer.is_some());
    press(&mut app, KeyCode::F(1));
    assert!(app.screen.as_ref().unwrap().is_modal());
    press(&mut app, KeyCode::Char('q'));
    assert!(app.screen.is_some() && app.viewer.is_some());
    assert_eq!(app.screen.as_ref().unwrap().query, "q");
    press(&mut app, KeyCode::Esc);
    assert_eq!(app.screen.as_ref().unwrap().query, "");
    press(&mut app, KeyCode::Esc);
    assert!(
        app.screen.is_none() && app.viewer.is_some(),
        "back to the viewer"
    );
}

#[test]
fn help_is_generated_from_the_current_keymap() {
    let (_t, mut app) = configured("[keys.bind]\ncopy = [\"c\"]\n", Some("truecolor"));
    press(&mut app, KeyCode::F(1));
    let text = page_text(&app);
    let copy = text
        .lines()
        .find(|l| l.trim_end().ends_with("  복사"))
        .unwrap();
    assert!(copy.contains('c') && !copy.contains("F5"), "{copy}");
}

#[test]
fn the_help_finds_the_theme_and_every_row_that_only_the_menu_has() {
    let (_t, mut app) = fixture();
    press(&mut app, KeyCode::F(1));
    type_text(&mut app, "테마");
    let shown = app.screen.as_ref().unwrap().shown().join("\n");
    assert!(shown.contains("[단축키 없는 명령]"), "{shown}");
    assert!(shown.contains("테마 선택 (메뉴에서)"), "{shown}");
    let all = page_text(&app);
    for name in crate::screen::menu_only() {
        assert!(all.contains(&format!("{name} (메뉴에서)")), "{name}: {all}");
    }
    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::Esc);
    app.open_main_menu();
    let rows = &app.menu.as_ref().unwrap().menu.items;
    let own: Vec<&str> = (rows.iter().enumerate())
        // (the job list is an action, never dim)
        .filter(|(i, _)| *i != menu_glue::MENU_JOBS)
        .filter(|(i, _)| menu_glue::main_menu_action_for_tests(*i).is_none())
        .map(|(_, r)| r.as_str())
        .collect();
    assert_eq!(own, crate::screen::menu_only());
}

#[test]
fn key_settings_view_shows_path_and_bindings() {
    let cfg = config_with("[keys.bind]\ncopy = [\"c\"]\n");
    let (_t, mut app) = fixture();
    app.configure(Some(cfg.path().to_path_buf()), Some("truecolor"));
    app.open_key_settings();
    let text = page_text(&app);
    assert!(
        text.contains(&cfg.path().join("config.toml").display().to_string()),
        "{text}"
    );
    assert!(text.contains("키 프리셋: mdir"));
    assert!(text.lines().any(|l| l.contains("복사") && l.contains('c')));
    press(&mut app, KeyCode::Esc);
    assert!(app.screen.is_none());
}

#[test]
fn reload_applies_theme_keys_and_assoc_immediately() {
    let cfg = config_with("");
    let (_t, mut app) = fixture();
    app.configure(Some(cfg.path().to_path_buf()), Some("truecolor"));
    assert_eq!(app.theme.name, "mdir");
    fs::write(
        cfg.path().join("config.toml"),
        "[theme]\nclassic = \"dark\"\n[keys.bind]\ncopy = [\"c\"]\n[[assoc]]\next = [\"md\"]\ncmd = \"cat {}\"\n",
    )
    .unwrap();
    press(&mut app, KeyCode::Down);
    app.reload_config();
    settle_task(&mut app);
    assert_eq!(app.theme.name, "dark");
    assert_eq!(app.status.as_deref(), Some("설정을 다시 읽었음"));
    press(&mut app, KeyCode::F(5));
    assert!(app.dialog.is_none());
    press(&mut app, KeyCode::Char('c'));
    assert!(app.dialog.is_some());
    assert!(
        app.settings
            .assoc
            .find(std::ffi::OsStr::new("a.md"))
            .is_some()
    );
}

#[test]
fn reload_keeps_mode_and_reports_warnings() {
    let cfg = config_with("");
    let (_t, mut app) = fixture();
    app.configure(Some(cfg.path().to_path_buf()), Some("truecolor"));
    app.set_mode(Mode::Dev);
    fs::write(
        cfg.path().join("config.toml"),
        "[theme]\ndev = \"light\"\nclassic = \"nope\"\n[keys.bind]\nfrob = \"F5\"\n",
    )
    .unwrap();
    app.reload_config();
    settle_task(&mut app);
    assert_eq!(app.mode, Mode::Dev);
    assert_eq!(app.theme.name, "light");
    let st = app.status.clone().unwrap();
    assert!(
        st.starts_with("설정 경고: ") && st.contains("(외 1개)"),
        "{st}"
    );
}

/// A config that changes the keys, the leader key, the language, the
/// theme and the icons.
const OWN: &str = "lang = \"en\"\nicons = \"nerd\"\n[theme]\nclassic = \"dark\"\n\
                   [keys]\nleader_key = \",\"\n[keys.bind]\ncopy = [\"c\"]\n";

fn reload_with(app: &mut App, cfg: &TempDir, text: impl AsRef<[u8]>) {
    fs::write(cfg.path().join("config.toml"), text).unwrap();
    app.reload_config();
    settle_task(app);
}

fn assert_own_settings(app: &mut App) {
    assert_eq!(app.settings.leader.keys, [',']);
    assert_eq!(app.settings.lang, Some(crate::i18n::Lang::En));
    assert_eq!(crate::i18n::lang(), crate::i18n::Lang::En);
    assert_eq!(app.theme.name, "dark");
    assert!(app.icons_on);
    press(app, KeyCode::Down);
    press(app, KeyCode::F(5));
    assert!(app.dialog.is_none(), "F5 was rebound");
    press(app, KeyCode::Char('c'));
    assert!(app.dialog.is_some(), "the own copy key");
    press(app, KeyCode::Esc);
    press(app, KeyCode::Up);
}

#[test]
fn reload_of_a_broken_config_keeps_the_settings_in_force() {
    let (_t, cfg, mut app) = app_with_dir(OWN);
    reload_with(&mut app, &cfg, "lang = \"ko\"\n[keys\n");
    let st = app.status.clone().unwrap();
    assert!(
        st.starts_with(
            "Config warning: config: config.toml could not be parsed, keeping the current \
             settings: TOML parse error at line 2"
        ),
        "{st}"
    );
    assert_own_settings(&mut app);
}

#[test]
fn repeated_broken_reloads_leave_one_note_and_a_fixed_file_applies() {
    let (_t, cfg, mut app) = app_with_dir("[theme]\nclassic = \"dark\"\n");
    reload_with(&mut app, &cfg, "[keys\n");
    reload_with(&mut app, &cfg, "x = 1\ny =\n");
    let notes: Vec<_> = app.settings.warnings.iter().collect();
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert!(
        notes[0].starts_with(
            "config: config.toml 해석 실패, 지금 설정을 그대로 씀: TOML parse error at line 2"
        ),
        "{notes:?}"
    );
    assert_eq!(app.theme.name, "dark");
    reload_with(&mut app, &cfg, "[theme]\nclassic = \"light\"\n");
    assert_eq!(app.theme.name, "light");
    assert!(app.settings.warnings.is_empty());
    assert_eq!(app.status.as_deref(), Some("설정을 다시 읽었음"));
}

#[test]
fn reload_keeps_the_settings_for_a_wrong_type_or_text_that_is_not_utf8() {
    for (broken, said) in [
        (&b"lang = 5\n"[..], "could not be parsed"),
        (&b"# \xc7\xd1\n"[..], "could not read"),
    ] {
        let (_t, cfg, mut app) = app_with_dir(OWN);
        reload_with(&mut app, &cfg, broken);
        let st = app.status.clone().unwrap();
        assert!(
            st.contains(said) && st.contains("keeping the current settings"),
            "{st}"
        );
        assert_own_settings(&mut app);
    }
}

/// Reload with the config as it is on disk now, which can not be read.
fn assert_kept_unread(app: &mut App) {
    app.reload_config();
    settle_task(app);
    let st = app.status.clone().unwrap();
    assert!(
        st.starts_with(
            "Config warning: config: could not read config.toml, keeping the current settings: "
        ),
        "{st}"
    );
    assert_own_settings(app);
}

#[test]
fn reload_keeps_the_settings_when_the_config_is_a_folder() {
    let (_t, cfg, mut app) = app_with_dir(OWN);
    fs::remove_file(cfg.path().join("config.toml")).unwrap();
    fs::create_dir(cfg.path().join("config.toml")).unwrap();
    assert_kept_unread(&mut app);
}

#[cfg(unix)]
#[test]
fn reload_keeps_the_settings_for_a_file_without_read_permission() {
    use std::os::unix::fs::PermissionsExt;
    let (_t, cfg, mut app) = app_with_dir(OWN);
    let file = cfg.path().join("config.toml");
    fs::set_permissions(&file, fs::Permissions::from_mode(0o000)).unwrap();
    // (root reads it all the same)
    if fs::read(&file).is_ok() {
        return;
    }
    assert_kept_unread(&mut app);
}

#[cfg(unix)]
#[test]
fn reload_keeps_the_settings_for_a_link_to_a_file_that_is_gone() {
    let (_t, cfg, mut app) = app_with_dir(OWN);
    let file = cfg.path().join("config.toml");
    fs::remove_file(&file).unwrap();
    std::os::unix::fs::symlink(cfg.path().join("gone.toml"), &file).unwrap();
    assert_kept_unread(&mut app);
}

#[test]
fn a_read_error_is_said_in_korean_and_a_first_start_uses_the_defaults() {
    let cfg = tempfile::tempdir().unwrap();
    fs::create_dir(cfg.path().join("config.toml")).unwrap();
    let (_t, mut app) = fixture();
    app.configure(Some(cfg.path().to_path_buf()), Some("truecolor"));
    assert_eq!(app.theme.name, "mdir");
    let w = app.settings.warnings.join("\n");
    assert!(w.contains("읽기 실패") && !w.contains("그대로"), "{w}");
    app.reload_config();
    settle_task(&mut app);
    let note = &app.settings.warnings[0];
    assert!(
        note.starts_with("config: config.toml 읽기 실패, 지금 설정을 그대로 씀: "),
        "{note}"
    );
}

#[test]
fn a_kept_reload_leaves_the_earlier_warnings_and_one_note() {
    let (_t, cfg, mut app) = app_with_dir("");
    let file = cfg.path().join("config.toml");
    reload_with(
        &mut app,
        &cfg,
        "lang = \"xx\"\n[theme]\nclassic = \"dark\"\n",
    );
    let earlier = app.settings.warnings.clone();
    assert_eq!(earlier.len(), 1, "{earlier:?}");
    // a read failure, then a parse failure: the newer reason is said
    fs::remove_file(&file).unwrap();
    fs::create_dir(&file).unwrap();
    app.reload_config();
    settle_task(&mut app);
    assert!(app.settings.warnings[0].contains("읽기 실패"));
    assert_eq!(app.settings.warnings[1..], earlier[..]);
    fs::remove_dir(&file).unwrap();
    reload_with(&mut app, &cfg, "[keys\n");
    let w = &app.settings.warnings;
    assert!(
        w[0].starts_with("config: config.toml 해석 실패, 지금 설정을 그대로 씀: "),
        "{w:?}"
    );
    assert_eq!(w[1..], earlier[..]);
    assert_eq!(app.theme.name, "dark");
}

/// The folder, or one above it, is a link to a drive that is not there.
#[cfg(unix)]
#[test]
fn reload_keeps_the_settings_when_the_way_to_the_folder_is_gone() {
    for (link, folder) in [("hdir", "hdir"), ("dotfiles", "dotfiles/hdir")] {
        let t = tempfile::tempdir().unwrap();
        let drive = t.path().join("drive");
        let dir = t.path().join(folder);
        fs::create_dir_all(drive.join(folder.strip_prefix(link).unwrap().trim_matches('/')))
            .unwrap();
        std::os::unix::fs::symlink(&drive, t.path().join(link)).unwrap();
        fs::write(dir.join("config.toml"), OWN).unwrap();
        let (_t, mut app) = fixture();
        app.configure(Some(dir), Some("truecolor"));
        fs::rename(&drive, t.path().join("unplugged")).unwrap();
        assert_kept_unread(&mut app);
    }
}

#[test]
fn reload_without_a_config_folder_goes_back_to_the_defaults() {
    let (_t, cfg, mut app) = app_with_dir("[theme]\nclassic = \"dark\"\n");
    fs::remove_dir_all(cfg.path()).unwrap();
    app.reload_config();
    settle_task(&mut app);
    assert_eq!(app.theme.name, "mdir");
    assert_eq!(app.status.as_deref(), Some("설정을 다시 읽었음"));
}

#[test]
fn a_first_start_with_a_broken_config_uses_the_defaults() {
    let (_t, cfg, mut app) = app_with_dir("lang = \"en\"\n[keys\n");
    assert_eq!(app.theme.name, "mdir");
    assert_eq!(app.settings.lang, None);
    let w = app.settings.warnings.join("\n");
    assert!(w.contains("해석 실패, 기본값 사용"), "{w}");
    // broken still: nothing to keep but the defaults
    reload_with(&mut app, &cfg, "[keys\n");
    assert_eq!(app.theme.name, "mdir");
    reload_with(&mut app, &cfg, OWN);
    assert_own_settings(&mut app);
    assert!(app.settings.warnings.is_empty());
}

#[test]
fn reload_without_a_config_file_goes_back_to_the_defaults() {
    let (_t, cfg, mut app) = app_with_dir("[theme]\nclassic = \"dark\"\n");
    fs::remove_file(cfg.path().join("config.toml")).unwrap();
    app.reload_config();
    settle_task(&mut app);
    assert_eq!(app.theme.name, "mdir");
    assert_eq!(app.status.as_deref(), Some("설정을 다시 읽었음"));
}

#[test]
fn warnings_view_lists_every_warning() {
    let cfg = config_with("[theme]\nclassic = \"nope\"\n[keys.bind]\nfrob = \"F5\"\n");
    let (_t, mut app) = fixture();
    app.configure(Some(cfg.path().to_path_buf()), Some("truecolor"));
    app.open_warnings();
    let text = page_text(&app);
    assert!(text.contains("nope") && text.contains("frob"), "{text}");
    let (_t, mut app) = fixture();
    app.open_warnings();
    assert!(page_text(&app).contains("경고 없음"));
}

#[derive(Default)]
struct RecordingLauncher {
    spawns: Arc<Mutex<Vec<Vec<String>>>>,
}

impl crate::launcher::Launcher for RecordingLauncher {
    fn run(&self, _argv: &[OsString], _cwd: &Path) -> Result<(), String> {
        Ok(())
    }
    fn spawn_detached(&self, argv: &[OsString], _cwd: &Path) -> Result<(), String> {
        self.spawns.lock().unwrap().push(
            argv.iter()
                .map(|s| s.to_string_lossy().into_owned())
                .collect(),
        );
        Ok(())
    }
    fn wait_key(&self) {}
}

#[test]
fn help_f2_and_ctrl_r_open_bundled_readme_in_readonly_viewer() {
    for key in [
        KeyEvent::from(KeyCode::F(2)),
        KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL),
    ] {
        let (_t, mut app) = fixture();
        press(&mut app, KeyCode::F(1));
        assert!(app.screen.is_some());
        app.handle_key(key);
        assert!(app.screen.is_none(), "help closes when README opens");
        let v = app.viewer.as_ref().expect("README viewer should open");
        assert_eq!(v.path, PathBuf::from("(hdir)/README.md"));
        let raw = match &v.content {
            crate::viewer::Content::Text { lines, truncated } => {
                assert!(!truncated);
                lines.join("\n")
            }
            other => panic!("expected README text, got {other:?}"),
        };
        assert!(raw.contains("# hdir"), "bundled README loaded");
        // read-only: F4 edit must not queue an editor run
        press(&mut app, KeyCode::F(4));
        assert!(!app.has_pending_run());
        assert!(
            app.status
                .as_deref()
                .is_some_and(|s| s.contains("편집할 수 없음")),
            "{:?}",
            app.status
        );
        press(&mut app, KeyCode::Esc);
        assert!(app.viewer.is_none());
    }
}

/// Terminals that keep the F keys for themselves: the leader menu has it too.
#[test]
fn the_leader_menu_opens_the_bundled_readme() {
    let (_t, mut app) = fixture();
    for c in ['\\', 'z', '?'] {
        press(&mut app, KeyCode::Char(c));
    }
    let v = app.viewer.as_ref().expect("README viewer should open");
    assert_eq!(v.path, PathBuf::from("(hdir)/README.md"));
    // the menus dim what the viewer refuses, with the same reason
    let why = app.why_not(Context::Viewer, Action::Edit);
    assert!(why.is_some_and(|w| w.contains("내장 문서")));
    press(&mut app, KeyCode::Esc);
    assert!(app.viewer.is_none() && app.screen.is_none());
}

#[test]
fn help_f3_and_ctrl_o_open_readme_url_in_browser() {
    for key in [
        KeyEvent::from(KeyCode::F(3)),
        KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL),
    ] {
        let (_t, mut app) = fixture();
        let rec = Arc::new(RecordingLauncher::default());
        app.launcher = Arc::clone(&rec) as crate::launcher::SharedLauncher;
        press(&mut app, KeyCode::F(1));
        app.handle_key(key);
        assert!(app.screen.is_none());
        let deadline = Instant::now() + Duration::from_secs(2);
        while rec.spawns.lock().unwrap().is_empty() && Instant::now() < deadline {
            app.tick();
            std::thread::sleep(Duration::from_millis(5));
        }
        let spawns = rec.spawns.lock().unwrap().clone();
        assert_eq!(spawns.len(), 1, "{spawns:?}");
        assert!(
            spawns[0].iter().any(|a| a == crate::README_URL),
            "{spawns:?}"
        );
    }
}

#[test]
fn offline_mode_opens_the_built_in_readme_but_no_browser() {
    let (_t, mut app) = fixture();
    let rec = Arc::new(RecordingLauncher::default());
    app.launcher = Arc::clone(&rec) as crate::launcher::SharedLauncher;
    app.settings.offline = true;
    press(&mut app, KeyCode::F(1));
    press(&mut app, KeyCode::F(3));
    let said = app.status.clone().unwrap();
    assert!(said.contains("offline_mode"), "{said}");
    assert!(said.contains("F2"), "{said}");
    for _ in 0..10 {
        app.tick();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(rec.spawns.lock().unwrap().is_empty());
    press(&mut app, KeyCode::F(1));
    press(&mut app, KeyCode::F(2));
    assert!(app.viewer.is_some());
}

/// A browser that cannot be started, or one that ends with an error.
struct NoBrowser(Result<Option<i32>, String>);

impl crate::launcher::Launcher for NoBrowser {
    fn run(&self, _argv: &[OsString], _cwd: &Path) -> Result<(), String> {
        Ok(())
    }
    fn spawn_detached(&self, _argv: &[OsString], _cwd: &Path) -> Result<(), String> {
        Ok(())
    }
    fn spawn_watched(
        &self,
        _argv: &[OsString],
        _cwd: &Path,
        on_exit: Box<dyn FnOnce(Option<i32>) + Send>,
    ) -> Result<(), String> {
        on_exit(self.0.clone()?);
        Ok(())
    }
    fn wait_key(&self) {}
}

#[test]
fn a_browser_that_does_not_open_leaves_the_address_to_read() {
    let mut cases = vec![(Err("os error 2".to_string()), "os error 2")];
    if cfg!(not(windows)) {
        cases.push((Ok(Some(3)), "3"));
    }
    for (end, want) in cases {
        let (_t, mut app) = fixture();
        app.launcher = Arc::new(NoBrowser(end));
        press(&mut app, KeyCode::F(1));
        press(&mut app, KeyCode::F(3));
        let deadline = Instant::now() + Duration::from_secs(5);
        let said = |app: &App| {
            let s = app.status.clone().unwrap_or_default();
            s.contains(crate::README_URL) && s.contains(want)
        };
        while !said(&app) {
            assert!(Instant::now() < deadline, "{want}: {:?}", app.status);
            app.tick();
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

/// F1 and F2 while a file is read: it comes back where it was, also one that
/// was still loading.
#[test]
fn the_file_that_was_viewed_comes_back_after_the_readme() {
    for loaded in [true, false] {
        let (t, mut app) = fixture();
        let path = t.path().join("long.txt");
        let text: String = (0..500).map(|i| format!("line {i}\n")).collect();
        fs::write(&path, text).unwrap();
        app.view_path(path.clone());
        let load = |app: &mut App| {
            let deadline = Instant::now() + Duration::from_secs(5);
            while app.viewer_load.is_some() {
                assert!(Instant::now() < deadline);
                app.tick();
                std::thread::sleep(Duration::from_millis(2));
            }
        };
        if loaded {
            load(&mut app);
            draw_text(&mut app, 80, 24);
            press(&mut app, KeyCode::PageDown);
        }
        let before = draw_text(&mut app, 80, 24);
        press(&mut app, KeyCode::F(1));
        press(&mut app, KeyCode::F(2));
        // the README over itself is one README
        press(&mut app, KeyCode::F(1));
        press(&mut app, KeyCode::F(2));
        assert_ne!(app.viewer.as_ref().unwrap().path, path);
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.viewer.as_ref().unwrap().path, path, "{loaded}");
        assert_eq!(app.why_not(Context::Viewer, Action::Edit), None);
        if loaded {
            assert_eq!(draw_text(&mut app, 80, 24), before, "where it was");
        } else {
            load(&mut app);
            assert!(draw_text(&mut app, 80, 24).contains("line 0"));
        }
        press(&mut app, KeyCode::Esc);
        assert!(app.viewer.is_none());
    }
}

#[test]
fn clicking_help_readme_badges_opens_viewer_and_browser() {
    use ratatui::crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
    let click = |app: &mut App, x: u16, y: u16| {
        app.handle_event(Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: x,
            row: y,
            modifiers: KeyModifiers::NONE,
        }));
    };
    let find_col = |text: &str, needle: &str| -> (u16, u16) {
        for (y, row) in text.lines().enumerate() {
            if let Some(byte) = row.find(needle) {
                let col = unicode_width::UnicodeWidthStr::width(&row[..byte]);
                return (col as u16 + 1, y as u16);
            }
        }
        panic!("{needle:?} not found in:\n{text}");
    };

    thread_local! {
        static BASE: Instant = Instant::now();
        static MS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    }
    fn mono() -> Instant {
        BASE.with(|b| *b) + Duration::from_millis(MS.with(|m| m.get()))
    }

    // Click [F2 README]
    let (_t, mut app) = fixture();
    MS.with(|m| m.set(0));
    app.mono = mono;
    press(&mut app, KeyCode::F(1));
    let text = draw_text(&mut app, 100, 30);
    let (x, y) = find_col(&text, "[F2 README]");
    MS.with(|m| m.set(1000));
    click(&mut app, x, y);
    assert!(app.screen.is_none());
    assert!(app.viewer.is_some());

    // Click [F3 웹]
    let (_t, mut app) = fixture();
    let rec = Arc::new(RecordingLauncher::default());
    app.launcher = Arc::clone(&rec) as crate::launcher::SharedLauncher;
    MS.with(|m| m.set(0));
    app.mono = mono;
    press(&mut app, KeyCode::F(1));
    let text = draw_text(&mut app, 100, 30);
    let (x, y) = find_col(&text, "[F3 웹]");
    MS.with(|m| m.set(1000));
    click(&mut app, x, y);
    assert!(app.screen.is_none());
    let deadline = Instant::now() + Duration::from_secs(2);
    while rec.spawns.lock().unwrap().is_empty() && Instant::now() < deadline {
        app.tick();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(rec.spawns.lock().unwrap().len(), 1);
}

/// A Mac's keyboard has no key called Alt.
#[test]
fn a_mac_shows_opt_and_never_alt() {
    crate::keymap::with_mac_names(|| {
        let (_t, mut app) = fixture();
        press(&mut app, KeyCode::F(1));
        let mut seen = String::new();
        for _ in 0..40 {
            seen += &draw_text(&mut app, 120, 40);
            press(&mut app, KeyCode::PageDown);
        }
        assert!(seen.contains("Opt+F7"), "{seen}");
        let alt = seen.lines().find(|l| l.contains("Alt"));
        assert_eq!(alt, None, "the help");
        press(&mut app, KeyCode::Esc);

        press(&mut app, KeyCode::Down);
        press_mods(&mut app, KeyCode::Char('r'), KeyModifiers::CONTROL);
        let text = draw_text(&mut app, 120, 30);
        assert!(text.contains("F5/Opt+X") && !text.contains("Alt"), "{text}");
        press(&mut app, KeyCode::Esc);

        press_mods(&mut app, KeyCode::Char('e'), KeyModifiers::CONTROL);
        let text = draw_text(&mut app, 120, 40);
        assert!(text.contains("Opt+") && !text.contains("Alt"), "{text}");
        press(&mut app, KeyCode::Esc);

        press_mods(&mut app, KeyCode::Char('a'), KeyModifiers::ALT);
        assert!(app.alias_view.is_some());
        let text = draw_text(&mut app, 120, 30);
        assert!(!text.contains("Alt"), "{text}");
        press(&mut app, KeyCode::Esc);

        let why = app.why_not(Context::Panel, Action::EmptyTrash).unwrap();
        assert!(why.contains("Opt+F8"), "{why}");
    });
}
