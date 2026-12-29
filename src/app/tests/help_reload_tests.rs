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
    let result = match config::reload_settings(Some(cfg.path())) {
        Ok(settings) => BgResult::Settings(Box::new(settings), false),
        Err(why) => {
            let offline = config::offline_in_broken(cfg.path()) == Some(true);
            BgResult::SettingsKept(why, offline)
        }
    };
    tx.send(result).ok().unwrap();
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
    for _ in 0..12 {
        press(&mut app, KeyCode::Down);
    }
    let before = shot(&mut app, 80, 14);
    assert!(page(&app).scroll > 0);
    let below = table_line(&mut app, 3);
    assert!(!before.contains("Ctrl+J"));
    let (at, matches) = (page(&app).entry(), page(&app).match_count());
    land(&mut app, &cfg, tx, REBOUND);
    assert_eq!(page(&app).query, "복사");
    assert_eq!(page(&app).match_count(), matches);
    assert_eq!(page(&app).entry(), at, "the same entry has the cursor");
    // the rows under the rebound one stay where they were on the screen
    assert_eq!(table_line(&mut app, 3), below);
    // and the box draws the new key where the action is listed now
    press(&mut app, KeyCode::Home);
    assert!((0..200).any(|_| {
        press(&mut app, KeyCode::Down);
        shot(&mut app, 80, 14).contains("Ctrl+J")
    }));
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

/// A config that can not be parsed leaves the settings in force, so the help
/// goes on showing them.
#[test]
fn hreload_a_broken_config_leaves_the_keys_in_the_help() {
    let (_t, cfg, mut app) = app_with_dir(REBOUND);
    let tx = start_reload(&mut app);
    press(&mut app, KeyCode::F(1));
    assert!(page(&app).lines.join("\n").contains("Ctrl+J"));
    land(&mut app, &cfg, tx, "[keys\n");
    assert!(page(&app).lines.join("\n").contains("Ctrl+J"));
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

/// HDIR-366: what the favorites window says itself follows the language.
#[test]
fn hreload_a_new_language_reaches_the_open_favorites() {
    crate::i18n::with_lang(crate::i18n::Lang::Ko, || {
        let (_t, cfg, mut app) = app_with_dir("");
        app.favorites.add(Path::new("/one"), Some("first"));
        app.favorites.add(Path::new("/two"), None);
        let tx = start_reload(&mut app);
        app.open_favorites(0);
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Down);
        let before = app.menu.as_ref().unwrap().menu.clone();
        assert_eq!(before.title, "즐겨찾기");
        assert_eq!(before.items[0], "+ 현재 폴더 추가");
        assert!(before.items.len() == 3 && before.cursor == 2, "{before:?}");
        land(&mut app, &cfg, tx, "lang = \"en\"\n");
        let after = &app.menu.as_ref().expect("still open").menu;
        assert_eq!(after.title, "Favorites");
        assert_eq!(after.items[0], "+ Add current folder");
        // nothing else about the window changes
        assert_eq!(after.items[1..], before.items[1..]);
        assert_eq!(after.cursor, before.cursor);
        assert_eq!(after.notes, before.notes);
        assert_eq!(after.rules, before.rules);
        assert_eq!((after.keep_end, after.lead), (before.keep_end, before.lead));
        let hint = after.hint.as_deref().expect("the leader hint");
        assert_eq!(hint, "\\ menu");
    });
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

#[test]
fn hreload_turning_the_leader_key_off_closes_the_open_menu() {
    let (_t, cfg, mut app) = app_with_dir("");
    let tx = start_reload(&mut app);
    press(&mut app, KeyCode::Char('\\'));
    assert!(app.leader.is_some());
    land(&mut app, &cfg, tx, "[keys]\nleader_key = \"none\"\n");
    assert!(app.leader.is_none(), "an unseen menu takes no keys");
    // `p` in that menu is the command palette
    press(&mut app, KeyCode::Char('p'));
    assert!(app.palette.is_none(), "nothing ran");
}

#[test]
fn hreload_a_new_language_reaches_the_whole_main_menu() {
    crate::i18n::with_lang(crate::i18n::Lang::Ko, || {
        let (_t, cfg, mut app) = app_with_dir("");
        let tx = start_reload(&mut app);
        app.open_main_menu();
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Down);
        land(&mut app, &cfg, tx, "lang = \"en\"\n");
        let open = app.menu.as_ref().expect("still open");
        assert_eq!(open.menu.title, "Menu");
        assert_eq!(open.menu.items[MENU_THEME], "Choose theme");
        assert_eq!(open.menu.cursor, 2);
        assert!(app.status.is_some(), "the reload still says so");
    });
}

#[test]
fn hreload_a_new_language_reaches_the_palette_labels() {
    crate::i18n::with_lang(crate::i18n::Lang::Ko, || {
        let (_t, cfg, mut app) = app_with_dir("");
        app.palette_paste_gap = Duration::ZERO;
        let tx = start_reload(&mut app);
        press_mods(&mut app, KeyCode::Char('e'), KeyModifiers::CONTROL);
        for c in "copy".chars() {
            press(&mut app, KeyCode::Char(c));
        }
        press(&mut app, KeyCode::Down);
        land(&mut app, &cfg, tx, "lang = \"en\"\n");
        let palette = app.palette.as_ref().expect("still open");
        assert_eq!((palette.query.as_str(), palette.cursor), ("copy", 1));
        let copy = palette
            .rows_shown()
            .into_iter()
            .find(|e| e.action == Action::Copy)
            .expect("listed");
        assert_eq!(copy.label, "Copy");
    });
}

/// Line `n` of the table in the help box: right of the list of topics and
/// under the tabs.
fn table_line(app: &mut App, n: usize) -> String {
    let seen = shot(app, 80, 14);
    let line = seen.lines().nth(2 + n).expect("a body line");
    let inside = line.strip_prefix('│').expect("the box's border");
    let table = inside.find(['│', '┌', '├', '└']).expect("a table");
    inside[table..].to_string()
}

/// The first line of it, its words only.
fn top_line(app: &mut App) -> String {
    let line = table_line(app, 0);
    line.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Page down `pages` times in the help, then rebind copy to so many keys that
/// its row takes many lines: the top line and the scroll, before and after.
fn wrap_more_after(pages: usize) -> [(String, usize); 2] {
    let (_t, cfg, mut app) = app_with_dir("");
    let tx = start_reload(&mut app);
    press(&mut app, KeyCode::F(1));
    shot(&mut app, 80, 14);
    for _ in 0..pages {
        press(&mut app, KeyCode::PageDown);
    }
    let before = (top_line(&mut app), page(&app).scroll);
    let keys: Vec<String> = (1..=12)
        .map(|n| format!("\"Ctrl+Alt+Shift+F{n}\""))
        .collect();
    let text = format!("[keys.bind]\ncopy = [{}]\n", keys.join(", "));
    land(&mut app, &cfg, tx, &text);
    [before, (top_line(&mut app), page(&app).scroll)]
}

#[test]
fn hreload_rows_that_wrap_more_leave_the_same_row_on_top() {
    // just under the place copy had
    let [before, after] = wrap_more_after(5);
    assert_eq!(after.0, before.0);
    // in a later section, with all of copy's new lines above
    let [before, after] = wrap_more_after(35);
    assert_eq!(after.0, before.0);
    assert!(after.1 > before.1 + 5, "{} {}", after.1, before.1);
}

#[test]
fn hreload_a_shorter_page_clamps_the_scroll() {
    let (_t, cfg, mut app) = app_with_dir("");
    let tx = start_reload(&mut app);
    press(&mut app, KeyCode::F(1));
    shot(&mut app, 80, 14);
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::End);
    let end = page(&app).scroll;
    // the longest of the sub-menus is gone
    land(&mut app, &cfg, tx, "[keys.leader]\nx = \"none\"\n");
    let at = page(&app).scroll;
    assert!(at < end, "{at} {end}");
    press(&mut app, KeyCode::Down);
    assert_eq!(page(&app).scroll, at, "at the end of the new page");
}

#[test]
fn hreload_a_search_that_finds_nothing_any_more_says_so() {
    let (_t, cfg, mut app) = app_with_dir(REBOUND);
    let tx = start_reload(&mut app);
    press(&mut app, KeyCode::F(1));
    for c in "Ctrl+J".chars() {
        press(&mut app, KeyCode::Char(c));
    }
    shot(&mut app, 80, 14);
    assert_ne!(page(&app).match_count(), Some(0));
    land(&mut app, &cfg, tx, "");
    assert_eq!(page(&app).match_count(), Some(0));
    assert_eq!(
        (page(&app).query.as_str(), page(&app).scroll),
        ("Ctrl+J", 0)
    );
    let seen = shot(&mut app, 80, 14);
    assert!(seen.contains("일치하는 항목 없음"), "{seen}");
}

#[test]
fn hreload_a_key_pressed_before_the_first_draw_still_counts() {
    let (_t, cfg, mut app) = app_with_dir("");
    let tx = start_reload(&mut app);
    press(&mut app, KeyCode::F(1));
    press(&mut app, KeyCode::PageDown);
    land(&mut app, &cfg, tx, REBOUND);
    assert_eq!(page(&app).scroll, 0, "no size yet");
    shot(&mut app, 80, 14);
    assert!(page(&app).scroll > 0);
}

/// A rebound action moves to another place in the help: the view does not go
/// with it.
#[test]
fn hreload_the_rebound_row_on_top_does_not_drag_the_view_along() {
    let (_t, cfg, mut app) = app_with_dir("");
    let tx = start_reload(&mut app);
    press(&mut app, KeyCode::F(1));
    shot(&mut app, 80, 14);
    for _ in 0..200 {
        if top_line(&mut app).contains("F5, Alt+5") {
            break;
        }
        // (as the wheel does)
        app.screen.as_mut().unwrap().roll(true);
    }
    assert!(top_line(&mut app).contains("F5, Alt+5"));
    let second = table_line(&mut app, 1);
    land(&mut app, &cfg, tx, REBOUND);
    assert_eq!(table_line(&mut app, 1), second);
}

/// HDIR-365: the F9 lines that name a key, each with its action.
const MENU_KEYED: [(usize, &str); 21] = [
    (MENU_FAVORITES, "favorites"),
    (MENU_HISTORY, "history"),
    (MENU_TREE, "tree"),
    (MENU_SORT, "sort"),
    (MENU_FIND, "find_files"),
    (MENU_RENAME, "multi_rename"),
    (MENU_COMPARE, "compare_files"),
    (MENU_DIRCMP, "compare_dirs"),
    (MENU_QUICK, "quick_view"),
    (MENU_FOLLOW, "follow_log"),
    (MENU_COLUMNS, "cycle_columns"),
    (MENU_JUMP, "file_jump"),
    (MENU_DIRJUMP, "dir_jump"),
    (MENU_JOBS, "job_list"),
    (MENU_FAILURES, "failure_log"),
    (MENU_ALIASES, "aliases"),
    (MENU_PALETTE, "command_palette"),
    (MENU_PURGE, "delete_permanent"),
    (MENU_PLACES, "locations"),
    (MENU_SUBSHELL, "subshell"),
    (MENU_REFRESH, "reload"),
];

/// Every action of [`MENU_KEYED`] bound to what `keys` says, and no leader
/// key, so that no line has a leader path to name.
fn menu_binds(keys: impl Fn(usize) -> String) -> String {
    let mut text = "[keys]\nleader_key = \"none\"\n[keys.bind]\n".to_string();
    for (n, (_, name)) in MENU_KEYED.iter().enumerate() {
        text.push_str(&format!("{name} = {}\n", keys(n)));
    }
    text
}

#[test]
fn menukeys_every_f9_line_names_the_rebound_key() {
    let key = |n: usize| format!("Ctrl+Alt+{}", char::from(b'A' + n as u8));
    let (_t, _cfg, mut app) = app_with_dir(&menu_binds(|n| format!("[\"{}\"]", key(n))));
    app.open_main_menu();
    let items = menu_items(&app);
    let wrong: Vec<&String> = MENU_KEYED
        .iter()
        .enumerate()
        .filter(|(n, (i, _))| !items[*i].ends_with(&format!("({})", key(*n))))
        .map(|(_, (i, _))| &items[*i])
        .collect();
    assert!(wrong.is_empty(), "{wrong:?}");
}

#[test]
fn menukeys_an_action_without_a_key_shows_no_label() {
    let (_t, _cfg, mut app) = app_with_dir(&menu_binds(|_| "[]".to_string()));
    app.open_main_menu();
    let items = menu_items(&app);
    let wrong: Vec<&String> = MENU_KEYED
        .iter()
        .filter(|(i, _)| items[*i].contains('('))
        .map(|(i, _)| &items[*i])
        .collect();
    assert!(wrong.is_empty(), "{wrong:?}");
}

#[test]
fn menukeys_a_line_with_two_keys_names_the_first() {
    let (_t, _cfg, mut app) = app_with_dir(
        "[keys]\nleader_key = \"none\"\n[keys.bind]\njob_list = [\"Alt+J\", \"Ctrl+B\"]\n",
    );
    app.open_main_menu();
    let jobs = menu_items(&app)
        .into_iter()
        .find(|i| i.starts_with("작업 목록"))
        .unwrap();
    assert_eq!(jobs, "작업 목록 (Alt+J)");
}

#[test]
fn menukeys_the_shell_line_follows_the_leader_key() {
    let (_t, _cfg, mut app) = app_with_dir("[keys]\nleader_key = \";\"\n");
    app.open_main_menu();
    let shell = &menu_items(&app)[MENU_SUBSHELL];
    assert!(shell.ends_with("(; !)"), "{shell}");
}

#[test]
fn menukeys_a_reload_updates_the_keys_of_the_open_menu() {
    let (_t, cfg, mut app) = app_with_dir("");
    let tx = start_reload(&mut app);
    app.open_main_menu();
    press(&mut app, KeyCode::Down);
    land(&mut app, &cfg, tx, "[keys.bind]\nsort = [\"F13\"]\n");
    let sort = &menu_items(&app)[MENU_SORT];
    assert!(sort.ends_with("(F13)"), "{sort}");
    assert_eq!(app.menu.as_ref().unwrap().menu.cursor, 1);
}

#[test]
fn menukeys_the_choose_program_menu_names_the_view_key_and_follows() {
    crate::i18n::with_lang(crate::i18n::Lang::Ko, || {
        let (_t, cfg, mut app) = app_with_dir("[keys.bind]\nview = [\"Ctrl+J\"]\n");
        press(&mut app, KeyCode::End);
        let tx = start_reload(&mut app);
        app.open_with_menu();
        assert_eq!(menu_items(&app).last().unwrap(), "뷰어(\\ 3)");
        press(&mut app, KeyCode::Down);
        land(
            &mut app,
            &cfg,
            tx,
            "lang = \"en\"\n[keys.bind]\nview = []\n",
        );
        let open = app.menu.as_ref().expect("still open");
        assert_eq!(open.menu.title, "Choose program");
        assert_eq!(open.menu.items, ["System default program", "Viewer (\\ 3)"]);
        assert_eq!(open.menu.cursor, 1);
    });
}

/// HDIR-375: the F9 lines a label rule has something to say about, as they
/// are with the leader key `lead`, and the jump windows' help titles.
fn assert_leader_labels(app: &mut App, lead: char) {
    app.open_main_menu();
    let items = menu_items(app);
    for (at, want) in [
        (MENU_TREE, "디렉터리 트리 (L g t)"),
        (MENU_FOLLOW, "로그 따라가기 (L x l)"),
        (MENU_PURGE, "영구 삭제 (L D)"),
        (MENU_PLACES, "드라이브·서버 (L g d)"),
        // plain F keys reach every terminal
        (MENU_FAVORITES, "즐겨찾기 (F11)"),
        (MENU_HISTORY, "최근 경로 (F12)"),
        // no entry runs it, but a submenu sorts
        (MENU_SORT, "정렬 (L s)"),
    ] {
        assert_eq!(items[at], want.replace('L', &lead.to_string()));
    }
    app.menu = None;
    app.open_help();
    let help = page_text(app);
    for want in ["[파일 점프 (L j)]", "[폴더 점프 (L g z)]"] {
        let want = want.replace('L', &lead.to_string());
        assert!(help.contains(&want), "{want}\n{help}");
    }
}

#[test]
fn leaderlabels_a_modifier_key_gives_way_to_the_leader_path() {
    let (_t, _cfg, mut app) = app_with_dir("");
    assert_leader_labels(&mut app, '\\');
}

#[test]
fn leaderlabels_the_paths_follow_a_rebound_leader_key() {
    let (_t, _cfg, mut app) = app_with_dir("[keys]\nleader_key = \";\"\n");
    assert_leader_labels(&mut app, ';');
}

#[test]
fn leaderlabels_with_the_leader_off_the_labels_are_keys() {
    let (_t, _cfg, mut app) = app_with_dir("[keys]\nleader_key = \"none\"\n");
    app.open_main_menu();
    let items = menu_items(&app);
    assert_eq!(items[MENU_TREE], "디렉터리 트리 (Alt+F10)");
    assert_eq!(items[MENU_FOLLOW], "로그 따라가기 (Shift+F3)");
    assert_eq!(items[MENU_PURGE], "영구 삭제 (Shift+F8)");
    assert_eq!(items[MENU_PLACES], "드라이브·서버");
    app.menu = None;
    app.open_help();
    let help = page_text(&app);
    for want in ["[파일 점프 (Ctrl+P)]", "[폴더 점프 (Alt+Z)]"] {
        assert!(help.contains(want), "{want}\n{help}");
    }
}

#[test]
fn leaderlabels_a_plain_f_key_stays_beside_a_leader_path() {
    let (_t, _cfg, mut app) = app_with_dir("[keys.bind]\nfollow_log = [\"F13\"]\n");
    app.open_main_menu();
    assert_eq!(menu_items(&app)[MENU_FOLLOW], "로그 따라가기 (F13)");
}

#[test]
fn leaderlabels_a_plain_key_after_a_modifier_one_is_named() {
    let (_t, _cfg, mut app) = app_with_dir("[keys.bind]\nsort = [\"Ctrl+Alt+Q\", \"F13\"]\n");
    app.open_main_menu();
    assert_eq!(menu_items(&app)[MENU_SORT], "정렬 (F13)");
}

#[test]
fn leaderlabels_sort_names_the_submenu_only_while_it_sorts() {
    for (config, want) in [
        ("", "정렬 (\\ s)"),
        // gone, or something else under `s`
        ("[keys.leader]\ns = \"none\"\n", "정렬 (Ctrl+S)"),
        ("[keys.leader]\ns = \"view\"\n", "정렬 (Ctrl+S)"),
        // a mixed submenu is not the sorting one
        ("[keys.leader.s]\nv = \"view\"\n", "정렬 (Ctrl+S)"),
        // moved elsewhere
        (
            "[keys.leader]\ns = \"none\"\n[keys.leader.o]\nn = \"sort_name\"\n",
            "정렬 (\\ o)",
        ),
        ("[keys]\nleader_key = \"none\"\n", "정렬 (Ctrl+S)"),
    ] {
        let (_t, _cfg, mut app) = app_with_dir(config);
        app.open_main_menu();
        assert_eq!(menu_items(&app)[MENU_SORT], want, "{config}");
    }
}

/// The headings above the open tree (not the empty gap).
fn headings(app: &App) -> Vec<String> {
    let rows = app.tree.as_ref().expect("the tree is open").rows();
    rows.iter()
        .filter_map(|r| match &r.kind {
            crate::tree::RowKind::Heading(t) if !t.is_empty() => Some(t.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn leaderlabels_the_tree_headings_follow_a_rebound_key() {
    let (t, cfg, mut app) = app_with_dir("[keys.bind]\nfavorites = [\"F13\"]\n");
    app.favorites = hot(vec![t.path().join("bdir")]);
    tree_inside(&mut app, t.path());
    alt_f10(&mut app);
    settle_tree(&mut app);
    assert_eq!(headings(&app), ["★ 즐겨찾기 (F13)"]);
    // and under the open tree, when the config is read again
    let tx = start_reload(&mut app);
    land(&mut app, &cfg, tx, "[keys.bind]\nfavorites = [\"F14\"]\n");
    assert_eq!(headings(&app), ["★ 즐겨찾기 (F14)"]);
}

#[test]
fn hreload_the_leader_menu_is_rebuilt_and_the_same_in_either_preset() {
    let (_t, cfg, mut app) = app_with_dir("");
    let tx = start_reload(&mut app);
    land(
        &mut app,
        &cfg,
        tx,
        "[keys]\npreset = \"vim\"\n[keys.leader]\nk = \"undo\"\n",
    );
    assert!(app.settings.leader.panel.get('k').is_some());
    let tx = start_reload(&mut app);
    land(&mut app, &cfg, tx, "[keys]\npreset = \"mdir\"\n");
    assert_eq!(app.settings.leader, crate::leader::Leader::default());
}
