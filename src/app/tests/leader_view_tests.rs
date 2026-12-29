//! HDIR-266: what only F, Alt, Ctrl, Delete or Insert did in the views and
//! popups other than the panel, the trash and the viewer: a leader menu, a
//! plain key, or a Tab stop. Docker, systemd and the trash are fakes, every
//! folder a temporary one.

use super::*;
use crate::docker_run::fake::Fake as FakeDocker;
use crate::i18n::{Lang, with_lang};
use crate::leader_table::squeeze;
use crate::services::Scope;
use crate::services_run::fake::Fake as FakeSystemd;

fn keys(app: &mut App, s: &str) {
    for c in s.chars() {
        press(app, KeyCode::Char(c));
    }
}

fn menu(app: &mut App, s: &str) {
    press(app, KeyCode::Char('\\'));
    keys(app, s);
}

fn wait(app: &mut App, what: &str, ok: impl Fn(&mut App) -> bool) {
    let start = Instant::now();
    while !ok(app) {
        assert!(start.elapsed() < Duration::from_secs(30), "{what}");
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn screen(app: &mut App, w: u16, h: u16) -> String {
    use unicode_width::UnicodeWidthStr;
    let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
    t.draw(|f| app.draw(f)).unwrap();
    let buf = t.backend().buffer().clone();
    (0..h)
        .map(|y| {
            let mut row = String::new();
            let mut x = 0;
            while x < w {
                let sym = buf[(x, y)].symbol();
                row.push_str(sym);
                x += sym.width().max(1) as u16;
            }
            row
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The question was opened by a menu or a new key: keys typed behind it do
/// not answer it.
fn typed_ahead_does_not_answer(app: &mut App) {
    assert!(app.dialog.is_some(), "{:?}", app.status);
    app.burst = true;
    press(app, KeyCode::Char('y'));
    press(app, KeyCode::Enter);
    app.burst = false;
    assert!(app.dialog.is_some(), "pasted keys are dropped");
    assert!(app.job.is_none());
}

/// No timing guard in the way (for keys that answer on purpose).
fn slow(app: &mut App) {
    app.palette_settle = Duration::from_secs(3600);
}

// ---- search results

fn found(text: &str) -> (TempDir, App) {
    let (t, mut app) = fixture();
    fs::write(
        t.path().join("adir/it's 한 글.txt"),
        "first\nthe needle is here\n",
    )
    .unwrap();
    app.panels[0].reload();
    app.panel_action(Action::FindFiles);
    keys(&mut app, "*.txt");
    press(&mut app, KeyCode::Enter);
    keys(&mut app, text);
    press(&mut app, KeyCode::Enter);
    wait(&mut app, "the search", |a| {
        a.search.as_ref().is_some_and(|s| !s.running())
    });
    (t, app)
}

#[test]
fn search_menu_views_edits_and_toggles() {
    let (_t, mut app) = found("needle");
    menu(&mut app, "3");
    assert!(app.viewer.is_some(), "3 = F3: view");
    press(&mut app, KeyCode::Esc);
    assert!(app.viewer.is_none() && app.search.is_some());
    menu(&mut app, "4");
    assert!(app.pending_edit.is_some(), "4 = F4: edit");
    app.pending_edit = None;
    menu(&mut app, "c");
    wait(&mut app, "the case search", |a| {
        a.search.as_ref().is_some_and(|s| !s.running())
    });
    assert!(app.search.as_ref().unwrap().flags.case);
    menu(&mut app, "r");
    wait(&mut app, "the regex search", |a| {
        a.search.as_ref().is_some_and(|s| !s.running())
    });
    assert!(app.search.as_ref().unwrap().flags.regex);
    menu(&mut app, "o");
    assert!(app.search.is_none(), "o: go to its folder");
}

#[test]
fn the_search_results_show_the_way_into_the_menu_at_80_columns() {
    with_lang(Lang::Ko, || {
        let (_t, mut app) = found("");
        let s = screen(&mut app, 80, 24);
        assert!(s.contains("\\ 메뉴"), "{s}");
        press(&mut app, KeyCode::Char('\\'));
        let s = squeeze(&screen(&mut app, 80, 24));
        assert!(s.contains("3 보기") && s.contains("r 정규식"), "{s}");
    });
}

// ---- cleanup view

fn cleanup() -> (TempDir, TempDir, App, Fake) {
    let (t, mut app, fake) = fixture_trash();
    let d = tempfile::tempdir().unwrap();
    let part = d.path().join("영상 it's.mp4.part");
    fs::write(&part, "half").unwrap();
    // old enough: a file written just now may still be downloading
    fs::File::options()
        .write(true)
        .open(&part)
        .unwrap()
        .set_modified(std::time::SystemTime::now() - Duration::from_secs(3 * 24 * 60 * 60))
        .unwrap();
    let dir = d.path().to_path_buf();
    app.downloads_dir = Arc::new(move || Some(dir.clone()));
    app.panel_action(Action::CleanDownloads);
    wait(&mut app, "the scan", |a| {
        a.cleanup.as_ref().is_some_and(|v| !v.scanning())
    });
    (t, d, app, fake)
}

#[test]
fn cleanup_menu_trashes_with_the_question_and_its_guard() {
    with_lang(Lang::Ko, || {
        let (_t, d, mut app, _f) = cleanup();
        let s = screen(&mut app, 80, 24);
        assert!(s.contains("\\ 메뉴"), "{s}");
        menu(&mut app, "8");
        assert!(app.dialog.is_none(), "nothing selected yet");
        assert!(app.status.as_deref().is_some_and(|s| s.contains("Space")));
        press(&mut app, KeyCode::Char(' '));
        slow(&mut app);
        menu(&mut app, "8");
        typed_ahead_does_not_answer(&mut app);
        press(&mut app, KeyCode::Esc);
        assert!(d.path().join("영상 it's.mp4.part").exists());
        app.palette_settle = Duration::ZERO;
        app.palette_paste_gap = Duration::ZERO;
        menu(&mut app, "d");
        assert!(app.dialog.is_some(), "d is the same question");
        press(&mut app, KeyCode::Esc);
        menu(&mut app, "?");
        assert!(app.screen.is_some(), "? = help");
        app.screen = None;
        menu(&mut app, "x");
        assert!(app.cleanup.is_none());
    });
}

// ---- Docker and services

fn docker() -> (TempDir, App) {
    let id = "a".repeat(64);
    let line = format!(
        "{{\"ID\":\"{id}\",\"Names\":\"web\",\"Image\":\"nginx\",\"State\":\"running\",\
\"Status\":\"Up 2 hours\",\"Ports\":\"\",\"CreatedAt\":\"2024-05-01 10:00:00 +0900 KST\"}}\n"
    );
    let (t, mut app, _f) = fixture_trash();
    app.docker_local = Some(FakeDocker::listing(&line));
    app.panel_action(Action::Docker);
    wait(&mut app, "the list", |a| {
        a.docker.as_ref().is_some_and(|p| !p.loading())
    });
    (t, app)
}

fn services() -> (TempDir, App) {
    let (t, mut app, _f) = fixture_trash();
    app.services_local = Some(FakeSystemd::listing(
        "ssh.service loaded active running OpenBSD Secure Shell server\n",
    ));
    app.panel_action(Action::Services);
    wait(&mut app, "the list", |a| {
        a.services.as_ref().is_some_and(|p| !p.loading())
    });
    (t, app)
}

#[test]
fn docker_menu_asks_like_its_f_keys_and_guards_the_question() {
    let (_t, mut app) = docker();
    slow(&mut app);
    for path in ["4", "s", "5", "R", "8", "d"] {
        menu(&mut app, path);
        typed_ahead_does_not_answer(&mut app);
        press(&mut app, KeyCode::Esc);
        assert!(app.dialog.is_none(), "{path}");
    }
    // the same letters without the menu
    for c in ['t', ' ', 'R', 'd'] {
        press(&mut app, KeyCode::Char(c));
        typed_ahead_does_not_answer(&mut app);
        press(&mut app, KeyCode::Esc);
        assert!(app.dialog.is_none(), "{c}");
    }
    // the size is `f` alone: the menu has neither of its old entries
    let full = app.docker.as_ref().unwrap().full;
    menu(&mut app, "f");
    assert_eq!(app.docker.as_ref().unwrap().full, full);
    // 3 is F3 and `i` the same: the details of the row
    for path in ["3", "i"] {
        // one question at a time: the one before has to be over
        let start = std::time::Instant::now();
        let key = crate::leader::Cmd::Key(3);
        while app.docker.as_ref().unwrap().why_not(key).is_some() {
            assert!(start.elapsed().as_secs() < 30, "still asking");
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        menu(&mut app, path);
        assert!(app.docker.as_ref().unwrap().inspect.is_some(), "{path}");
        press(&mut app, KeyCode::Esc);
        assert!(app.docker.as_ref().unwrap().inspect.is_none(), "{path}");
    }
    menu(&mut app, "0");
    assert!(app.docker.is_none(), "0 = F10: close the pane");
}

#[test]
fn an_enter_typed_ahead_starts_and_trashes_nothing() {
    // (no trash of its own is touched: the question is never answered)
    let line = format!(
        "{{\"ID\":\"{}\",\"Names\":\"db\",\"Image\":\"x\",\"State\":\"exited\",\
\"Status\":\"Exited\",\"Ports\":\"\",\"CreatedAt\":\"2024-05-01 10:00:00 +0900 KST\"}}\n",
        "b".repeat(64)
    );
    let (_t, mut stopped, _f) = fixture_trash();
    stopped.docker_local = Some(FakeDocker::listing(&line));
    stopped.panel_action(Action::Docker);
    wait(&mut stopped, "the list", |a| {
        a.docker.as_ref().is_some_and(|p| !p.loading())
    });
    let (_t, unit) = {
        let (t, mut app, _f) = fixture_trash();
        app.services_local = Some(FakeSystemd::listing(
            "ssh.service loaded inactive dead OpenBSD Secure Shell server\n",
        ));
        app.panel_action(Action::Services);
        wait(&mut app, "the list", |a| {
            a.services.as_ref().is_some_and(|p| !p.loading())
        });
        (t, app)
    };
    let (_t, disk) = du();
    for (mut app, key) in [(stopped, 't'), (unit, 't'), (disk, 'd')] {
        app.palette_settle = Duration::from_secs(3600);
        press(&mut app, KeyCode::Char(key));
        assert!(app.dialog.is_some(), "{key}: {:?}", app.status);
        // the held Enter repeats
        for _ in 0..3 {
            press(&mut app, KeyCode::Enter);
            assert!(
                app.dialog.is_some(),
                "{key}: answered by an Enter behind it"
            );
        }
        assert!(app.job.is_none());
        press(&mut app, KeyCode::Esc);
        assert!(app.dialog.is_none(), "{key}");
    }
}

#[test]
fn services_menu_runs_its_f_keys() {
    let (_t, mut app) = services();
    slow(&mut app);
    for path in ["4", "s", "5", "R"] {
        menu(&mut app, path);
        typed_ahead_does_not_answer(&mut app);
        press(&mut app, KeyCode::Esc);
        assert!(app.dialog.is_none(), "{path}");
    }
    for c in ['t', ' ', 'R'] {
        press(&mut app, KeyCode::Char(c));
        typed_ahead_does_not_answer(&mut app);
        press(&mut app, KeyCode::Esc);
        assert!(app.dialog.is_none(), "{c}");
    }
    menu(&mut app, "6");
    assert_eq!(app.services.as_ref().unwrap().scope(), Scope::User);
    let full = app.services.as_ref().unwrap().full;
    menu(&mut app, "3");
    assert_eq!(app.services.as_ref().unwrap().full, full);
}

#[test]
fn backslash_is_text_while_a_pane_filter_is_typed() {
    for (_t, mut app) in [docker(), services()] {
        keys(&mut app, "/a\\b");
        assert!(app.leader.is_none());
        let typed = app
            .docker
            .as_ref()
            .map(|p| p.typing())
            .or_else(|| app.services.as_ref().map(|p| p.typing()));
        assert_eq!(typed, Some(true));
        // the filter keeps the backslash: the list is empty under it
        let s = screen(&mut app, 120, 20);
        assert!(s.contains("a\\b"), "{s}");
        // after Enter the list has plain keys again, and the menu
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Char('\\'));
        assert!(app.leader.is_some());
    }
}

#[test]
fn a_pane_footer_and_popup_show_the_menu_at_80_columns() {
    with_lang(Lang::Ko, || {
        for (_t, mut app) in [docker(), services()] {
            let s = screen(&mut app, 80, 24);
            assert!(s.contains("\\ 메뉴") || s.contains("\\:메뉴"), "{s}");
            press(&mut app, KeyCode::Char('\\'));
            let s = squeeze(&screen(&mut app, 80, 24));
            assert!(s.contains("F키") && s.contains("4 중지"), "{s}");
        }
    });
}

// ---- disk usage and the system monitor: two plain keys

fn du() -> (TempDir, App) {
    let (t, mut app, _f) = fixture_trash();
    app.panel_action(Action::DiskUsage);
    wait(&mut app, "the count", |a| {
        a.du.as_ref().is_some_and(|d| !d.running())
    });
    (t, app)
}

#[test]
fn disk_usage_has_plain_keys_for_delete_and_full_screen() {
    let (t, mut app) = du();
    press(&mut app, KeyCode::Char('f'));
    assert!(app.du.as_ref().unwrap().full);
    press(&mut app, KeyCode::Char('f'));
    assert!(!app.du.as_ref().unwrap().full);
    slow(&mut app);
    press(&mut app, KeyCode::Char('!'));
    typed_ahead_does_not_answer(&mut app);
    press(&mut app, KeyCode::Esc);
    assert!(t.path().join("adir").exists() && t.path().join("f.txt").exists());
}

#[test]
fn the_monitor_has_a_plain_key_for_full_screen() {
    with_lang(Lang::Ko, || {
        let (_t, mut app, _f) = fixture_trash();
        app.panel_action(Action::Monitor);
        press(&mut app, KeyCode::Char('f'));
        assert!(app.monitor.as_ref().unwrap().full);
        let s = screen(&mut app, 80, 24);
        assert!(s.contains("f 전체"), "{s}");
    });
}

// ---- favorites and aliases

fn favorites() -> (TempDir, App) {
    let (t, mut app) = fixture();
    app.panel_action(Action::Favorites);
    press(&mut app, KeyCode::Enter);
    cursor_to(&mut app, "adir");
    press(&mut app, KeyCode::Enter);
    settle(&mut app);
    app.panel_action(Action::Favorites);
    press(&mut app, KeyCode::Enter);
    app.panel_action(Action::Favorites);
    press(&mut app, KeyCode::End);
    assert_eq!(app.favorites.len(), 2);
    (t, app)
}

fn fav_names(app: &App) -> Vec<String> {
    app.favorites
        .entries()
        .iter()
        .map(|e| match e {
            crate::places::HotEntry::Dir { path, .. } => {
                path.file_name().unwrap().to_string_lossy().into_owned()
            }
            _ => "-".into(),
        })
        .collect()
}

#[test]
fn favorites_menu_moves_renames_and_deletes() {
    with_lang(Lang::Ko, || {
        let (_t, mut app) = favorites();
        let s = screen(&mut app, 80, 24);
        assert!(s.contains("\\ 메뉴"), "{s}");
        let before = fav_names(&app);
        menu(&mut app, "u");
        let after = fav_names(&app);
        assert_eq!(after, vec![before[1].clone(), before[0].clone()]);
        menu(&mut app, "n");
        assert_eq!(fav_names(&app), before);
        menu(&mut app, "2");
        assert!(app.dialog.is_some(), "2 = F2: rename asks a label");
        press(&mut app, KeyCode::Esc);
        app.panel_action(Action::Favorites);
        press(&mut app, KeyCode::End);
        menu(&mut app, "d");
        assert_eq!(app.favorites.len(), 1);
        assert!(app.menu.is_some(), "the list stays open");
        menu(&mut app, "x");
        assert!(app.menu.is_none());
    });
}

#[test]
fn backslash_in_another_menu_popup_opens_nothing() {
    let (_t, mut app) = fixture();
    app.panel_action(Action::Menu);
    press(&mut app, KeyCode::Char('\\'));
    assert!(app.leader.is_none() && app.menu.is_some());
}

fn aliases() -> (TempDir, App) {
    let (t, mut app) = configured("", None);
    app.config_dir = None;
    app.panel_action(Action::Aliases);
    for name in ["g1", "g2"] {
        keys(&mut app, "a");
        keys(&mut app, name);
        press(&mut app, KeyCode::Tab);
        keys(&mut app, "echo 'x y'");
        press(&mut app, KeyCode::Enter);
        app.alias_saved_at = None;
    }
    assert_eq!(app.aliases.entries().len(), 2);
    (t, app)
}

fn alias_names(app: &App) -> Vec<String> {
    app.aliases
        .entries()
        .iter()
        .map(|e| e.name.clone())
        .collect()
}

#[test]
fn alias_menu_moves_edits_and_asks_before_deleting() {
    with_lang(Lang::Ko, || {
        let (_t, mut app) = aliases();
        let s = screen(&mut app, 80, 24);
        assert!(s.contains("\\ 메뉴"), "{s}");
        menu(&mut app, "u");
        assert_eq!(alias_names(&app), ["g2", "g1"]);
        menu(&mut app, "n");
        assert_eq!(alias_names(&app), ["g1", "g2"]);
        menu(&mut app, "2");
        assert!(app.alias_view.as_ref().unwrap().form.is_some());
        // a text field again: no menu
        press(&mut app, KeyCode::Char('\\'));
        assert!(app.leader.is_none());
        press(&mut app, KeyCode::Esc);
        slow(&mut app);
        menu(&mut app, "8");
        typed_ahead_does_not_answer(&mut app);
        press(&mut app, KeyCode::Esc);
        assert_eq!(alias_names(&app), ["g1", "g2"]);
    });
}

#[test]
fn the_rename_form_footer_names_space_and_fits_80_columns() {
    for lang in [Lang::Ko, Lang::En] {
        with_lang(lang, || {
            let (_t, mut app) = fixture();
            cursor_to(&mut app, "f.txt");
            app.panel_action(Action::MultiRename);
            let s = screen(&mut app, 80, 24);
            let foot = s.lines().last().unwrap();
            assert!(foot.contains("Space") && foot.contains("F6/Alt+I"), "{s}");
            assert!(foot.ends_with(" ┘") || foot.ends_with("─┘"), "{s}");
        });
    }
}

// ---- popups where text is typed: Shift+Tab or a Tab stop

fn back_tab(app: &mut App) {
    app.handle_key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT));
}

#[test]
fn shift_tab_views_the_file_in_the_file_jump() {
    let (_t, mut app) = fixture();
    app.preview_debounce = Duration::ZERO;
    app.panel_action(Action::FileJump);
    keys(&mut app, "f.txt");
    wait(&mut app, "the jump", |a| {
        a.jump.as_ref().is_some_and(|j| {
            j.is_fresh() && matches!(j.state(), crate::jump_view::State::Done { .. })
        })
    });
    back_tab(&mut app);
    assert!(app.viewer.is_some(), "as F3");
    assert!(app.jump.is_some(), "Esc comes back to it");
}

#[test]
fn shift_tab_toggles_fuzzy_in_the_tree_search() {
    let (_t, mut app) = fixture();
    alt_f10(&mut app);
    settle_tree(&mut app);
    press(&mut app, KeyCode::Char('/'));
    assert!(!app.tree.as_ref().unwrap().search_fuzzy());
    back_tab(&mut app);
    assert!(app.tree.as_ref().unwrap().search_fuzzy(), "as Ctrl+G");
    back_tab(&mut app);
    assert!(!app.tree.as_ref().unwrap().search_fuzzy());
    assert_eq!(app.tree.as_ref().unwrap().search_query(), "");
}

#[test]
fn tab_in_the_folder_jump_goes_to_the_list_where_8_forgets() {
    with_lang(Lang::Ko, || {
        let (t, mut app) = fixture();
        app.settings.dir_jump.zoxide = false;
        let visited = t.path().join("adir");
        app.visits.visit(&visited, app.now_secs());
        app.panel_action(Action::DirJump);
        let n = app.dir_jump.as_ref().unwrap().len();
        assert_eq!(n, 1);
        // typed: a digit is text
        keys(&mut app, "8");
        assert_eq!(app.dir_jump.as_ref().unwrap().query, "8");
        press(&mut app, KeyCode::Backspace);
        press(&mut app, KeyCode::Tab);
        let s = screen(&mut app, 80, 24);
        assert!(s.contains("8 기록에서 지움"), "{s}");
        press(&mut app, KeyCode::Char('8'));
        assert_eq!(app.dir_jump.as_ref().unwrap().len(), 0, "forgotten");
        assert!(app.visits.is_empty());
        // Tab again: back to typing
        press(&mut app, KeyCode::Tab);
        keys(&mut app, "8");
        assert_eq!(app.dir_jump.as_ref().unwrap().query, "8");
    });
}

#[test]
fn tab_reaches_the_regex_and_case_boxes_of_the_rename_form() {
    let (_t, mut app) = fixture();
    cursor_to(&mut app, "f.txt");
    app.panel_action(Action::MultiRename);
    for _ in 0..6 {
        press(&mut app, KeyCode::Tab);
    }
    press(&mut app, KeyCode::Char(' '));
    assert!(app.rename.as_ref().unwrap().regex, "as F5");
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::Char(' '));
    assert!(app.rename.as_ref().unwrap().ignore_case, "as F6");
    // other keys on a box change nothing
    keys(&mut app, "zz\\");
    press(&mut app, KeyCode::Tab);
    let form = app.rename.as_ref().unwrap();
    assert_eq!(form.focus, crate::rename_view::TEMPLATE, "round again");
    assert_eq!(form.fields[crate::rename_view::TEMPLATE].value, "[N].[E]");
}

// ---- config and help

#[test]
fn the_new_menus_are_configurable() {
    let (_t, app) = configured("[keys.leader_docker]\nz = \"f4\"\n8 = \"none\"\n", None);
    assert!(
        app.settings.warnings.is_empty(),
        "{:?}",
        app.settings.warnings
    );
    let (_t2, mut d) = docker();
    d.settings = app.settings.clone();
    menu(&mut d, "z");
    assert!(d.dialog.is_some(), "z = stop");
    press(&mut d, KeyCode::Esc);
    menu(&mut d, "8");
    assert!(d.dialog.is_none(), "removed");
}

#[test]
fn help_lists_the_other_screens_menus() {
    with_lang(Lang::Ko, || {
        let (_t, mut app) = fixture();
        app.open_help();
        press(&mut app, KeyCode::Tab);
        let lines = app.screen.as_ref().unwrap().lines.join("\n");
        for title in [
            "검색 결과",
            "다운로드 정리",
            "Docker",
            "서비스",
            "즐겨찾기",
            "별칭",
        ] {
            assert!(lines.contains(&format!("[{title}]")), "{title}");
        }
        assert!(lines.contains("[Docker]"), "{lines}");
        let lines = page_text(&app);
        for plain in [
            "F키 대신",
            "패널·도구 창 공통",
            "삭제·종료 (물음), 켜고 끄기, 재시작",
            "Shift+Tab",
            "F8, Tab 8",
        ] {
            assert!(lines.contains(plain), "{plain}");
        }
    });
}
