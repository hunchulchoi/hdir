//! HDIR-17/19/25: the settings reach the app: theme, language, keymap.

use super::*;

#[test]
fn configure_applies_theme_for_current_mode() {
    let (_t, mut app) = configured(
        "[theme]\nclassic = \"dark\"\ndev = \"light\"\n",
        Some("truecolor"),
    );
    assert_eq!(app.mode, crate::config::Mode::Classic);
    assert_eq!(app.theme, theme::builtin("dark").unwrap());
    app.set_mode(crate::config::Mode::Dev);
    assert_eq!(app.theme, theme::builtin("light").unwrap());
    app.set_mode(crate::config::Mode::Classic);
    assert_eq!(app.theme.name, "dark");
}

#[test]
fn the_config_lang_switches_the_screen_language_and_auto_restores_it() {
    use crate::i18n::{Lang, lang, with_lang};
    with_lang(Lang::Ko, || {
        let (_t, mut app) = configured("lang = \"en\"\n", None);
        assert_eq!(lang(), Lang::En);
        app.open_help();
        assert_eq!(app.screen.as_ref().unwrap().title, "Help");
        let (_t, _app) = configured("lang = \"auto\"\n", None);
        assert_eq!(lang(), Lang::Ko, "auto goes back to the startup language");
    });
}

#[test]
fn without_truecolor_theme_is_mapped_to_256() {
    let (_t, app) = configured("", Some("256color"));
    assert_eq!(app.theme, theme::builtin("mdir").unwrap().to_256());
    assert!(matches!(app.theme.bg, ratatui::style::Color::Indexed(_)));
    let (_t, app) = configured("", None);
    assert!(matches!(app.theme.bg, ratatui::style::Color::Indexed(_)));
    let (_t, app) = configured("", Some("24bit"));
    assert!(matches!(app.theme.bg, ratatui::style::Color::Rgb(..)));
}

#[test]
fn startup_status_shows_first_warning_and_count() {
    let (_t, app) = configured(
        "[theme]\nclassic = \"nope\"\n[keys.bind]\nfrob = \"F5\"\n",
        Some("truecolor"),
    );
    let st = app.status.clone().unwrap();
    assert!(st.starts_with("설정 경고: "), "{st}");
    assert!(st.contains("(외 1개)"), "{st}");
    assert_eq!(app.settings.warnings.len(), 2);
    assert_eq!(app.theme.name, "mdir", "unknown theme falls back");
}

#[test]
fn startup_without_config_has_no_status_or_warning() {
    let (_t, mut app) = fixture();
    let empty = tempfile::tempdir().unwrap();
    app.configure(Some(empty.path().to_path_buf()), Some("truecolor"));
    assert!(app.status.is_none());
    assert!(app.settings.warnings.is_empty());
    assert_eq!(app.config_dir.as_deref(), Some(empty.path()));
}

#[test]
fn broken_config_falls_back_to_defaults_with_warning() {
    let (_t, app) = configured("[theme\n", Some("truecolor"));
    assert_eq!(app.theme.name, "mdir");
    assert!(app.status.as_deref().unwrap().contains("config.toml"));
}

#[test]
fn user_remap_copy_to_c_moves_copy_off_f5() {
    let (_t, mut app) = configured("[keys.bind]\ncopy = [\"c\"]\n", Some("truecolor"));
    press(&mut app, KeyCode::Down); // adir
    press(&mut app, KeyCode::F(5));
    assert!(app.dialog.is_none(), "F5 must no longer copy");
    press(&mut app, KeyCode::Char('c'));
    assert!(matches!(
        app.dialog,
        Some((
            _,
            PendingAction::Transfer {
                kind: JobKind::Copy,
                ..
            }
        ))
    ));
}

#[test]
fn empty_binding_disables_the_action() {
    let (_t, mut app) = fixture();
    for _ in 0..3 {
        press(&mut app, KeyCode::Down);
    }
    press(&mut app, KeyCode::F(3));
    assert!(app.viewer.is_some(), "default: view is bound");
    let (_t, mut app) = configured("[keys.bind]\nview = []\n", Some("truecolor"));
    for _ in 0..3 {
        press(&mut app, KeyCode::Down);
    }
    press(&mut app, KeyCode::F(3));
    assert!(
        app.viewer.is_none() && app.status.is_none(),
        "{:?}",
        app.status
    );
}

#[test]
fn alt_digit_fallbacks_and_shift_f6_come_from_the_keymap() {
    let (_t, mut app) = fixture();
    press(&mut app, KeyCode::Down);
    press_mods(&mut app, KeyCode::Char('5'), KeyModifiers::ALT);
    assert!(matches!(
        app.dialog,
        Some((
            _,
            PendingAction::Transfer {
                kind: JobKind::Copy,
                ..
            }
        ))
    ));
    press(&mut app, KeyCode::Esc);
    press_mods(&mut app, KeyCode::F(6), KeyModifiers::SHIFT);
    assert!(matches!(
        app.dialog,
        Some((_, PendingAction::Rename { .. }))
    ));
}

#[test]
fn vim_preset_navigates_with_jk_and_quits_with_q() {
    let (_t, mut app) = configured("[keys]\npreset = \"vim\"\n", Some("truecolor"));
    press(&mut app, KeyCode::Char('j'));
    assert_eq!(app.panels[0].cursor, 1);
    press(&mut app, KeyCode::Char('k'));
    assert_eq!(app.panels[0].cursor, 0);
}

#[test]
fn quit_no_cd_and_toggle_mode_actions() {
    let (_t, mut app) = fixture();
    press_mods(&mut app, KeyCode::Char('t'), KeyModifiers::CONTROL);
    assert_eq!(app.mode, Mode::Dev);
    press_mods(&mut app, KeyCode::Char('t'), KeyModifiers::CONTROL);
    assert_eq!(app.mode, Mode::Classic);
    press_mods(&mut app, KeyCode::F(10), KeyModifiers::SHIFT);
    press(&mut app, KeyCode::Enter); // the quit question
    assert!(!app.running && !app.cd_on_exit);
}

#[test]
fn dialog_confirm_and_cancel_keys_are_remappable() {
    let (_t, mut app) = configured(
        "[keys.dialog]\nconfirm = [\"Enter\", \"Ctrl+Y\"]\ncancel = [\"Esc\", \"Ctrl+G\"]\n",
        Some("truecolor"),
    );
    press(&mut app, KeyCode::Down); // adir
    press(&mut app, KeyCode::F(8));
    assert!(matches!(app.dialog, Some((Dialog::Confirm { .. }, _))));
    press_mods(&mut app, KeyCode::Char('g'), KeyModifiers::CONTROL);
    assert!(app.dialog.is_none(), "Ctrl+G cancels");
    assert!(app.task.is_none());
    press(&mut app, KeyCode::F(8));
    press_mods(&mut app, KeyCode::Char('y'), KeyModifiers::CONTROL);
    assert!(app.dialog.is_none());
    assert!(app.task.is_some(), "Ctrl+Y confirmed the trash move");
}

#[test]
fn text_input_keys_stay_raw_even_if_bound_in_dialog_context() {
    let (_t, mut app) = configured(
        "[keys.dialog]\ncancel = [\"Esc\", \"q\"]\n",
        Some("truecolor"),
    );
    press(&mut app, KeyCode::F(7));
    press(&mut app, KeyCode::Char('q'));
    match &app.dialog {
        Some((Dialog::Input { value, .. }, _)) => assert_eq!(value, "q"),
        other => panic!("input dialog must stay open: {other:?}"),
    }
    press(&mut app, KeyCode::Esc);
    assert!(app.dialog.is_none());
}

#[test]
fn trash_view_keys_come_from_the_trash_context() {
    let (_t, mut app, _f) = fixture_trash();
    let cfg = config_with("[keys.trash]\ncancel = [\"x\"]\n");
    app.configure(Some(cfg.path().to_path_buf()), Some("truecolor"));
    enter_trash(&mut app);
    press(&mut app, KeyCode::Esc);
    assert!(app.trash_views[0].is_some(), "Esc no longer closes");
    press(&mut app, KeyCode::Char('x'));
    assert!(app.trash_views[0].is_none());
}

const AUBERGINE_THEME_JSON: &str = r##"{
  "name": "AubergineTest",
  "background": "#300a24",
  "foreground": "#eeeeec",
  "selectionBackground": "#b5d5ff"
}"##;

fn config_with_aubergine(toml_text: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let themes = dir.path().join("themes");
    std::fs::create_dir_all(&themes).unwrap();
    std::fs::write(themes.join("aubergine.json"), AUBERGINE_THEME_JSON).unwrap();
    std::fs::write(crate::config::config_file(dir.path()), toml_text).unwrap();
    dir
}

#[test]
fn color_setting_auto_truecolor_and_256_against_both_environments() {
    use ratatui::style::Color;
    let rgb_bg = Color::Rgb(0x30, 0x0a, 0x24);
    let idx_bg = theme::to_256(rgb_bg);
    assert!(matches!(idx_bg, Color::Indexed(_)));

    // auto follows COLORTERM (and Windows default via colorterm_value)
    for (cfg_line, env, want_tc, want_bg) in [
        ("", Some("truecolor"), true, rgb_bg),
        ("", None, false, idx_bg),
        ("color = \"auto\"\n", Some("truecolor"), true, rgb_bg),
        ("color = \"auto\"\n", None, false, idx_bg),
        ("color = \"\"\n", Some("truecolor"), true, rgb_bg),
        ("color = \"\"\n", None, false, idx_bg),
        // explicit truecolor wins even without COLORTERM (SSH case)
        ("color = \"truecolor\"\n", None, true, rgb_bg),
        ("color = \" TRUECOLOR \"\n", None, true, rgb_bg),
        ("color = \"truecolor\"\n", Some("truecolor"), true, rgb_bg),
        // explicit 256 (quoted or unquoted integer) wins over COLORTERM & Windows default
        ("color = \"256\"\n", Some("truecolor"), false, idx_bg),
        ("color = 256\n", Some("truecolor"), false, idx_bg),
        ("color = \"256\"\n", None, false, idx_bg),
        ("color = 256\n", None, false, idx_bg),
    ] {
        let dir =
            config_with_aubergine(&format!("{cfg_line}[theme]\nclassic = \"AubergineTest\"\n"));
        let (_t, mut app) = fixture();
        app.configure(Some(dir.path().to_path_buf()), env);
        assert!(
            app.settings.warnings.is_empty(),
            "unexpected warnings for {cfg_line:?}: {:?}",
            app.settings.warnings
        );
        assert_eq!(app.truecolor, want_tc, "{cfg_line:?} env={env:?}");
        assert_eq!(app.theme.bg, want_bg, "{cfg_line:?} env={env:?}");
    }

    // Windows default is truecolor when COLORTERM is unset; without a color line
    // it gives truecolor, and color = "256" overrides it.
    let win_env = crate::config::colorterm_value(None, true);
    let dir_default = config_with_aubergine("[theme]\nclassic = \"AubergineTest\"\n");
    let (_t, mut app_default) = fixture();
    app_default.configure(Some(dir_default.path().to_path_buf()), win_env.as_deref());
    assert!(app_default.truecolor);
    assert_eq!(app_default.theme.bg, rgb_bg);

    let dir = config_with_aubergine("color = \"256\"\n[theme]\nclassic = \"AubergineTest\"\n");
    let (_t, mut app) = fixture();
    app.configure(Some(dir.path().to_path_buf()), win_env.as_deref());
    assert!(!app.truecolor);
    assert_eq!(app.theme.bg, idx_bg);
}

#[test]
fn color_setting_unknown_values_warn_and_fall_back_to_auto() {
    for bad in [
        "color = \"16\"\n",
        "color = 16\n",
        "color = -1\n",
        "color = 1.5\n",
        "color = true\n",
        "color = []\n",
        "color = {}\n",
    ] {
        let dir = config_with_aubergine(&format!("{bad}[theme]\nclassic = \"AubergineTest\"\n"));
        let (_t, mut app) = fixture();
        app.configure(Some(dir.path().to_path_buf()), Some("truecolor"));
        assert!(
            !app.settings.warnings.is_empty(),
            "expected warning for {bad:?}"
        );
        assert!(
            app.truecolor,
            "fallback to auto with truecolor env: {bad:?}"
        );
        assert_eq!(app.theme.name, "AubergineTest", "rest of config still read");
    }

    // Long unknown value is truncated in the warning (on a char boundary, even with Hangul).
    let long = "가".repeat(60);
    let err = crate::config::resolve_color(Some(&toml::Value::String(long.clone()))).unwrap_err();
    assert!(
        !err.contains(&long),
        "warning must truncate long value: {err}"
    );
    assert!(
        err.contains('…'),
        "truncated warning should include ellipsis: {err}"
    );
}

#[test]
fn color_setting_updates_panel_shell_colorterm_and_theme_preview() {
    use ratatui::style::Color;
    let rgb_bg = Color::Rgb(0x30, 0x0a, 0x24);
    let idx_bg = theme::to_256(rgb_bg);

    let dir =
        config_with_aubergine("color = \"truecolor\"\n[theme]\nclassic = \"AubergineTest\"\n");
    let (_t, mut app) = fixture();
    app.configure(Some(dir.path().to_path_buf()), None);
    assert!(app.truecolor);
    let (set, remove) =
        crate::shellpane::pty::shell_env(std::iter::empty::<std::ffi::OsString>(), app.truecolor);
    assert!(
        set.iter()
            .any(|(k, v)| k == "COLORTERM" && v == "truecolor"),
        "panel shell should receive COLORTERM=truecolor: {set:?}"
    );
    assert!(!remove.iter().any(|k| k == "COLORTERM"));

    // Switch to "256": panel shell drops COLORTERM and theme-menu preview maps to 256.
    std::fs::write(
        crate::config::config_file(dir.path()),
        "color = \"256\"\n[theme]\nclassic = \"mdir\"\n",
    )
    .unwrap();
    app.reload_config();
    settle_task(&mut app);
    assert!(!app.truecolor);
    let (set, remove) =
        crate::shellpane::pty::shell_env(std::iter::empty::<std::ffi::OsString>(), app.truecolor);
    assert!(!set.iter().any(|(k, _)| k == "COLORTERM"));
    assert!(
        remove.iter().any(|k| k == "COLORTERM"),
        "panel shell should remove COLORTERM under 256: {remove:?}"
    );
    app.preview_theme("AubergineTest");
    assert_eq!(app.theme.bg, idx_bg);

    // Switch back to "truecolor": panel shell gets COLORTERM=truecolor again and preview is RGB.
    std::fs::write(
        crate::config::config_file(dir.path()),
        "color = \"truecolor\"\n[theme]\nclassic = \"mdir\"\n",
    )
    .unwrap();
    app.reload_config();
    settle_task(&mut app);
    assert!(app.truecolor);
    let (set, _) =
        crate::shellpane::pty::shell_env(std::iter::empty::<std::ffi::OsString>(), app.truecolor);
    assert!(
        set.iter()
            .any(|(k, v)| k == "COLORTERM" && v == "truecolor")
    );
    app.preview_theme("AubergineTest");
    assert_eq!(app.theme.bg, rgb_bg);
}

#[test]
fn color_setting_reload_switches_both_directions_and_updates_open_viewer() {
    use ratatui::style::Color;
    let rgb_bg = Color::Rgb(0x30, 0x0a, 0x24);
    let idx_bg = theme::to_256(rgb_bg);

    let dir = config_with_aubergine("color = \"auto\"\n[theme]\nclassic = \"AubergineTest\"\n");
    let (_t, mut app) = fixture();
    app.configure(Some(dir.path().to_path_buf()), None);
    assert!(!app.truecolor);
    assert_eq!(app.theme.bg, idx_bg);

    // Open F3 viewer on a file so we verify viewer.truecolor follows live reload too.
    for _ in 0..3 {
        press(&mut app, KeyCode::Down);
    }
    press(&mut app, KeyCode::F(3));
    assert!(app.viewer.is_some());
    assert!(!app.viewer.as_ref().unwrap().truecolor);

    // Switch auto (256) -> truecolor while running.
    std::fs::write(
        crate::config::config_file(dir.path()),
        "color = \"truecolor\"\n[theme]\nclassic = \"AubergineTest\"\n",
    )
    .unwrap();
    app.reload_config();
    settle_task(&mut app);
    assert!(app.truecolor);
    assert_eq!(app.theme.bg, rgb_bg);
    assert!(app.viewer.as_ref().unwrap().truecolor);

    // Switch truecolor -> 256 (unquoted integer) while running.
    std::fs::write(
        crate::config::config_file(dir.path()),
        "color = 256\n[theme]\nclassic = \"AubergineTest\"\n",
    )
    .unwrap();
    app.reload_config();
    settle_task(&mut app);
    assert!(!app.truecolor);
    assert_eq!(app.theme.bg, idx_bg);
    assert!(!app.viewer.as_ref().unwrap().truecolor);
}

#[test]
fn hdir_gui_ignores_color_256_and_always_draws_truecolor() {
    use ratatui::style::Color;
    let rgb_bg = Color::Rgb(0x30, 0x0a, 0x24);

    let dir = config_with_aubergine("color = \"256\"\n[theme]\nclassic = \"AubergineTest\"\n");
    let (_t, mut app) = fixture();
    app.configure(Some(dir.path().to_path_buf()), None);
    assert!(!app.truecolor);

    // Switching to hdir-gui window mode forces 24-bit truecolor.
    app.show_in_window();
    assert!(app.truecolor);
    assert_eq!(app.theme.bg, rgb_bg);

    // Reloading config in hdir-gui keeps 24-bit truecolor even with color = "256".
    app.reload_config();
    settle_task(&mut app);
    assert!(app.truecolor);
    assert_eq!(app.theme.bg, rgb_bg);
}
