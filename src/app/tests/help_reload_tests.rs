//! HDIR-348: a config reload that lands under an open help (or another window
//! that shows keys) puts the new keys into it.

use super::*;
use ratatui::{Terminal, backend::TestBackend};

const REBOUND: &str = "[keys.bind]\ncopy = [\"Ctrl+J\"]\n";

/// A reload that has been asked for and whose worker has not answered.
fn start_reload(app: &mut App) -> std::sync::mpsc::Sender<BgResult> {
    let (tx, rx) = std::sync::mpsc::channel();
    app.task = Some(BgTask {
        rx,
        kind: BgKind::ConfigReload,
    });
    tx
}

/// The worker reads `text` as the config and the app takes the answer.
fn land(app: &mut App, cfg: &TempDir, tx: std::sync::mpsc::Sender<BgResult>, text: &str) {
    fs::write(cfg.path().join("config.toml"), text).unwrap();
    let settings = config::load_settings(Some(cfg.path()));
    tx.send(BgResult::Settings(Box::new(settings), false))
        .ok()
        .unwrap();
    app.tick();
    assert!(app.task.is_none(), "taken");
}

/// The open page as drawn: the cells of the help box, or all of a full
/// screen page. Not what is around the box, which names keys too.
fn shot(app: &mut App, width: u16, height: u16) -> String {
    let mut term = Terminal::new(TestBackend::new(width, height)).unwrap();
    term.draw(|f| app.draw(f)).unwrap();
    let buf = term.backend().buffer();
    let area = if page(app).is_modal() {
        screen::help_rect(buf.area)
    } else {
        buf.area
    };
    let mut out = String::new();
    for y in area.top()..area.bottom() {
        let mut skip = false;
        for x in area.left()..area.right() {
            // (the filler cell after a wide character)
            if std::mem::take(&mut skip) {
                continue;
            }
            let symbol = buf[(x, y)].symbol();
            out.push_str(symbol);
            skip = unicode_width::UnicodeWidthStr::width(symbol) == 2;
        }
        out.push('\n');
    }
    out
}

fn page(app: &App) -> &TextScreen {
    app.screen.as_ref().expect("a page is open")
}

#[test]
fn hreload_the_open_help_shows_the_new_key() {
    let (_t, cfg, mut app) = app_with_dir("");
    let tx = start_reload(&mut app);
    press(&mut app, KeyCode::F(1));
    // tall enough for the whole page
    assert!(!shot(&mut app, 80, 600).contains("Ctrl+J"));
    land(&mut app, &cfg, tx, REBOUND);
    assert!(shot(&mut app, 80, 600).contains("Ctrl+J"), "drawn");
    assert!(page(&app).lines.join("\n").contains("Ctrl+J"));
    assert!(page(&app).is_modal());
}

#[test]
fn hreload_the_help_keeps_its_scroll_and_search() {
    let (_t, cfg, mut app) = app_with_dir("");
    let tx = start_reload(&mut app);
    press(&mut app, KeyCode::F(1));
    for c in "복사".chars() {
        press(&mut app, KeyCode::Char(c));
    }
    shot(&mut app, 80, 14);
    press(&mut app, KeyCode::Down);
    assert!(!shot(&mut app, 80, 14).contains("Ctrl+J"));
    assert_eq!(page(&app).scroll, 1);
    let matches = page(&app).match_count();
    land(&mut app, &cfg, tx, REBOUND);
    assert_eq!(page(&app).query, "복사");
    assert_eq!(page(&app).scroll, 1);
    assert_eq!(page(&app).match_count(), matches);
    let seen = shot(&mut app, 80, 14);
    assert!(seen.contains("Ctrl+J"), "{seen}");
    // the rows left out by the search stay out, and come back when it ends
    press(&mut app, KeyCode::Esc);
    assert!(page(&app).shown().join("\n").contains("Ctrl+J"));
}

#[test]
fn hreload_a_reload_that_dies_leaves_the_help_as_it_was() {
    let (_t, _cfg, mut app) = app_with_dir("");
    let tx = start_reload(&mut app);
    press(&mut app, KeyCode::F(1));
    press(&mut app, KeyCode::Char('a'));
    shot(&mut app, 80, 14);
    press(&mut app, KeyCode::Down);
    let before = page(&app).clone();
    drop(tx);
    app.tick();
    assert!(app.task.is_none());
    assert_eq!(page(&app), &before);
}

/// A config that can not be parsed is not a failed reload: the defaults are
/// installed, so they are what the help has to show.
#[test]
fn hreload_a_broken_config_shows_the_defaults_now_in_force() {
    let (_t, cfg, mut app) = app_with_dir(REBOUND);
    let tx = start_reload(&mut app);
    press(&mut app, KeyCode::F(1));
    assert!(page(&app).lines.join("\n").contains("Ctrl+J"));
    land(&mut app, &cfg, tx, "[keys\n");
    assert!(!page(&app).lines.join("\n").contains("Ctrl+J"));
}

#[test]
fn hreload_the_viewer_help_stays_the_viewers() {
    let (_t, cfg, mut app) = app_with_dir("");
    let tx = start_reload(&mut app);
    app.open_viewer_help();
    let title = page(&app).title.clone();
    land(&mut app, &cfg, tx, "[keys.viewer]\nquit = [\"Ctrl+J\"]\n");
    assert_eq!(page(&app).title, title);
    let lines = page(&app).lines.join("\n");
    assert!(lines.contains("Ctrl+J"), "{lines}");
}

#[test]
fn hreload_the_key_settings_page_follows() {
    let (_t, cfg, mut app) = app_with_dir("");
    let tx = start_reload(&mut app);
    app.open_key_settings();
    shot(&mut app, 80, 24);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    assert_eq!(page(&app).scroll, 2);
    land(&mut app, &cfg, tx, REBOUND);
    assert_eq!(page(&app).scroll, 2);
    assert!(!page(&app).is_modal());
    assert!(shot(&mut app, 80, 600).contains("Ctrl+J"));
}

#[test]
fn hreload_the_close_key_under_a_page_follows() {
    let (_t, cfg, mut app) = app_with_dir("");
    let tx = start_reload(&mut app);
    app.open_warnings();
    land(&mut app, &cfg, tx, "[keys.viewer]\nquit = [\"Ctrl+J\"]\n");
    assert!(
        page(&app).footer.starts_with("Ctrl+J"),
        "{}",
        page(&app).footer
    );
}

#[test]
fn hreload_the_palette_shows_the_new_keys_and_keeps_its_query() {
    let (_t, cfg, mut app) = app_with_dir("");
    app.palette_paste_gap = Duration::ZERO;
    let tx = start_reload(&mut app);
    press_mods(&mut app, KeyCode::Char('e'), KeyModifiers::CONTROL);
    for c in "copy".chars() {
        press(&mut app, KeyCode::Char(c));
    }
    press(&mut app, KeyCode::Down);
    let at = app.palette.as_ref().unwrap().cursor;
    assert_eq!(at, 1);
    land(&mut app, &cfg, tx, REBOUND);
    let palette = app.palette.as_ref().expect("still open");
    assert_eq!((palette.query.as_str(), palette.cursor), ("copy", at));
    let copy = palette
        .rows_shown()
        .into_iter()
        .find(|e| e.action == Action::Copy)
        .expect("listed");
    assert_eq!(copy.keys, "Ctrl+J");
}

#[test]
fn hreload_the_main_menu_names_the_new_leader_key() {
    let (_t, cfg, mut app) = app_with_dir("");
    let tx = start_reload(&mut app);
    app.open_main_menu();
    press(&mut app, KeyCode::Down);
    land(&mut app, &cfg, tx, "[keys]\nleader_key = \";\"\n");
    let items = menu_items(&app);
    assert!(items[MENU_JOBS].contains("; w"), "{items:?}");
    assert!(items[MENU_FAILURES].contains("; x h"), "{items:?}");
    assert_eq!(app.menu.as_ref().unwrap().menu.cursor, 1);
}

#[test]
fn hreload_the_favorites_hint_names_the_new_leader_key() {
    let (_t, cfg, mut app) = app_with_dir("");
    let tx = start_reload(&mut app);
    app.open_favorites(0);
    land(&mut app, &cfg, tx, "[keys]\nleader_key = \";\"\n");
    let hint = app.menu.as_ref().unwrap().menu.hint.clone().unwrap();
    assert!(hint.starts_with(';'), "{hint}");
}

#[test]
fn hreload_an_open_leader_submenu_that_is_gone_goes_back_to_the_top() {
    let (_t, cfg, mut app) = app_with_dir("");
    let tx = start_reload(&mut app);
    press(&mut app, KeyCode::Char('\\'));
    press(&mut app, KeyCode::Char('x'));
    assert_eq!(app.leader.as_ref().unwrap().1.path, ['x']);
    // still there: the user stays in it
    land(&mut app, &cfg, tx, "");
    assert_eq!(app.leader.as_ref().unwrap().1.path, ['x']);
    let tx = start_reload(&mut app);
    land(&mut app, &cfg, tx, "[keys.leader]\nx = \"none\"\n");
    let (_, nav) = app.leader.as_ref().expect("still open");
    assert!(nav.path.is_empty(), "{:?}", nav.path);
}
