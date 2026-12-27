//! HDIR-154: custom columns

use super::*;

const CTRL: KeyModifiers = KeyModifiers::CONTROL;
const SETS: &str = "[columns]\nsets = [[\"name\", \"size\", \"mtime\", \"perm\"], [\"name\", \"ext\", \"size\"]]\n";

fn cycle(app: &mut App) {
    press_mods(app, KeyCode::Char('l'), CTRL);
}

fn sets(i: usize, j: usize, app: &App) -> bool {
    app.panels[0].col_set == i && app.panels[1].col_set == j
}

#[test]
fn the_key_cycles_default_two_three_default_for_the_active_panel_only() {
    let (_t, mut app) = configured(SETS, Some("truecolor"));
    assert!(sets(0, 0, &app));
    cycle(&mut app);
    assert!(sets(1, 0, &app));
    cycle(&mut app);
    assert!(sets(2, 0, &app));
    cycle(&mut app);
    assert!(sets(0, 0, &app));
    // per panel: Tab moves the key to the other one
    cycle(&mut app);
    press(&mut app, KeyCode::Tab);
    cycle(&mut app);
    cycle(&mut app);
    assert!(sets(1, 2, &app));
    // Alt+L does the same
    press_mods(&mut app, KeyCode::Char('l'), KeyModifiers::ALT);
    assert!(sets(1, 0, &app));
}

#[test]
fn the_title_shows_the_set_and_the_rows_follow_it() {
    let (_t, mut app) = configured(SETS, Some("truecolor"));
    // the screens compared below show the time: no minute may pass
    app.clock = || std::time::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
    let before = draw_text(&mut app, 100, 14);
    assert!(!before.contains("[열"), "{before}");
    cycle(&mut app);
    let after = draw_text(&mut app, 100, 14);
    assert!(after.contains("[열 2]"), "{after}");
    // unix modes, or the Windows attribute letters
    let perm = if cfg!(windows) { "---A" } else { "rw" };
    assert!(after.contains(perm), "perm cells: {after}");
    assert_eq!(after.matches("[열").count(), 1, "only the cycled panel");
    cycle(&mut app);
    assert!(draw_text(&mut app, 100, 14).contains("[열 3]"));
    cycle(&mut app);
    app.status = None;
    assert_eq!(draw_text(&mut app, 100, 14), before);
}

#[test]
fn without_extra_sets_the_key_says_so_and_changes_nothing() {
    let (_t, mut app) = fixture();
    cycle(&mut app);
    assert!(sets(0, 0, &app));
    let s = app.status.clone().unwrap();
    assert!(s.contains("sets"), "{s}");
}

#[test]
fn dev_mode_ignores_the_key_with_a_message() {
    let (_t, mut app) = configured(SETS, Some("truecolor"));
    press_mods(&mut app, KeyCode::Char('t'), CTRL);
    assert_eq!(app.mode, Mode::Dev);
    app.status = None;
    cycle(&mut app);
    assert!(sets(0, 0, &app));
    assert!(app.status.is_some());
}

#[test]
fn a_reload_that_drops_sets_puts_the_panels_back_on_the_default() {
    let cfg = config_with(SETS);
    let (_t, mut app) = fixture();
    app.configure(Some(cfg.path().to_path_buf()), Some("truecolor"));
    cycle(&mut app);
    cycle(&mut app);
    assert!(sets(2, 0, &app));
    fs::write(cfg.path().join("config.toml"), "").unwrap();
    app.reload_config();
    settle_task(&mut app);
    assert!(sets(0, 0, &app));
}

#[test]
fn the_loader_resolves_owner_names_only_while_a_set_shows_them() {
    let cfg = config_with("[columns]\nsets = [[\"name\", \"owner\"]]\n");
    let (_t, mut app) = fixture();
    assert!(!app.loader.wants_owner());
    app.configure(Some(cfg.path().to_path_buf()), Some("truecolor"));
    assert!(app.loader.wants_owner());
    fs::write(cfg.path().join("config.toml"), "").unwrap();
    app.reload_config();
    settle_task(&mut app);
    assert!(!app.loader.wants_owner());
    fs::write(
        cfg.path().join("config.toml"),
        SETS.replace("perm", "owner"),
    )
    .unwrap();
    app.reload_config();
    settle_task(&mut app);
    assert!(app.loader.wants_owner());
}

#[test]
fn owner_names_are_there_right_after_startup() {
    let cfg = config_with("[columns]\nsets = [[\"name\", \"owner\"]]\n");
    let (_t, mut app) = fixture();
    app.configure(Some(cfg.path().to_path_buf()), Some("truecolor"));
    settle(&mut app);
    for p in &app.panels {
        let e = p.entries.iter().find(|e| e.name == "f.txt").unwrap();
        // (its name may come a little later)
        #[cfg(unix)]
        assert!(e.extra.owner.is_some(), "{:?}", e.extra);
        #[cfg(not(unix))]
        let _ = e;
    }
}

#[test]
fn help_and_the_menu_list_the_key() {
    let (_t, mut app) = configured(SETS, Some("truecolor"));
    app.open_help();
    let help = page_text(&app);
    assert!(
        help.contains("열 구성") && help.contains("Ctrl+L"),
        "{help}"
    );
    app.screen = None;
    app.open_main_menu();
    let items = menu_items(&app);
    assert!(items[MENU_COLUMNS].contains("\\ v c"), "{items:?}");
    for _ in 0..MENU_COLUMNS {
        press(&mut app, KeyCode::Down);
    }
    press(&mut app, KeyCode::Enter);
    assert!(sets(1, 0, &app));
}
