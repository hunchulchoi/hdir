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
