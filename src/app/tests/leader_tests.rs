//! HDIR-247: the leader key (`\`) menu.

use super::*;
use crate::i18n::{Lang, with_lang};
use crate::leader_table::squeeze;
use crate::panel::{Sort, SortKey};
use std::time::Duration;

fn leader(app: &mut App) {
    press(app, KeyCode::Char('\\'));
}

fn keys(app: &mut App, s: &str) {
    for c in s.chars() {
        press(app, KeyCode::Char(c));
    }
}

fn open(app: &App) -> bool {
    app.leader.is_some()
}

#[test]
fn backslash_opens_the_menu_and_x_m_runs_the_monitor() {
    let (_t, mut app) = fixture();
    leader(&mut app);
    assert!(open(&app));
    assert!(app.monitor.is_none());
    keys(&mut app, "xm");
    assert!(app.monitor.is_some(), "the action ran");
    assert!(!open(&app), "and the menu closed");
}

#[test]
fn the_won_sign_opens_it_too() {
    let (_t, mut app) = fixture();
    press(&mut app, KeyCode::Char('₩'));
    assert!(open(&app));
    keys(&mut app, "xm");
    assert!(app.monitor.is_some());
}

#[test]
fn backslash_s_n_sorts_by_name_and_s_s_by_size() {
    let (_t, mut app) = fixture();
    app.panels[0].set_sort(Sort {
        key: SortKey::Time,
        reverse: false,
    });
    leader(&mut app);
    keys(&mut app, "s");
    assert!(open(&app), "a group keeps the menu open");
    keys(&mut app, "n");
    assert!(!open(&app));
    assert_eq!(app.panels[0].sort.key, SortKey::Name);
    leader(&mut app);
    keys(&mut app, "ss");
    assert_eq!(app.panels[0].sort.key, SortKey::Size);
    assert!(!app.panels[0].sort.reverse);
}

#[test]
fn backslash_s_r_reverses_the_order() {
    let (_t, mut app) = fixture();
    let before = app.panels[0].sort;
    leader(&mut app);
    keys(&mut app, "sr");
    assert_eq!(app.panels[0].sort.key, before.key);
    assert_eq!(app.panels[0].sort.reverse, !before.reverse);
}

#[test]
fn esc_closes_without_doing_anything() {
    let (_t, mut app) = fixture();
    let at = name_at(&app, 0);
    leader(&mut app);
    press(&mut app, KeyCode::Esc);
    assert!(!open(&app));
    assert_eq!(name_at(&app, 0), at);
    assert!(app.monitor.is_none() && app.dialog.is_none());
    assert!(app.running, "Esc was not a quit");
}

/// A German layout types `\` with Option+Shift+7 (the GUI's right Option).
#[test]
fn a_leader_symbol_typed_with_shift_opens_the_menu_and_a_chord_does_not() {
    for c in ['\\', '₩'] {
        let (_t, mut app) = fixture();
        press_mods(&mut app, KeyCode::Char(c), KeyModifiers::SHIFT);
        assert!(open(&app), "{c}");
    }
    for mods in [
        KeyModifiers::CONTROL,
        KeyModifiers::ALT,
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
        KeyModifiers::ALT | KeyModifiers::SHIFT,
    ] {
        let (_t, mut app) = fixture();
        press_mods(&mut app, KeyCode::Char('\\'), mods);
        assert!(!open(&app), "{mods:?}");
    }
}

#[test]
fn a_letter_set_as_the_leader_does_not_open_with_shift() {
    let (_t, mut app) = fixture();
    app.settings.leader.keys = vec!['j', 'J'];
    press_mods(&mut app, KeyCode::Char('J'), KeyModifiers::SHIFT);
    assert!(!open(&app));
    press(&mut app, KeyCode::Char('j'));
    assert!(open(&app));
}

/// A terminal may send `1` with Shift for `!`.
#[test]
fn a_digit_set_as_the_leader_does_not_open_with_shift() {
    let (_t, mut app) = fixture();
    app.settings.leader.keys = vec!['1'];
    press_mods(&mut app, KeyCode::Char('1'), KeyModifiers::SHIFT);
    assert!(!open(&app));
    press(&mut app, KeyCode::Char('1'));
    assert!(open(&app));
}

#[test]
fn the_leader_key_again_closes_it() {
    let (_t, mut app) = fixture();
    leader(&mut app);
    press(&mut app, KeyCode::Char('₩'));
    assert!(!open(&app));
    assert!(app.status.is_none());
}

#[test]
fn backspace_goes_up_one_level_then_closes() {
    let (_t, mut app) = fixture();
    leader(&mut app);
    keys(&mut app, "s");
    assert_eq!(app.leader.as_ref().unwrap().1.path, vec!['s']);
    press(&mut app, KeyCode::Backspace);
    assert!(open(&app));
    assert!(app.leader.as_ref().unwrap().1.path.is_empty());
    press(&mut app, KeyCode::Backspace);
    assert!(!open(&app));
}

#[test]
fn esc_and_the_left_arrow_go_back_from_a_submenu() {
    for back in [KeyCode::Esc, KeyCode::Left] {
        let (_t, mut app) = fixture();
        leader(&mut app);
        keys(&mut app, "s");
        press(&mut app, back);
        assert!(open(&app), "{back:?}");
        assert!(app.leader.as_ref().unwrap().1.path.is_empty(), "{back:?}");
        assert!(app.status.is_none(), "{:?}", app.status);
    }
}

#[test]
fn arrows_keep_the_menu_open_and_move_nothing() {
    let (_t, mut app) = fixture();
    let at = name_at(&app, 0);
    leader(&mut app);
    for code in [KeyCode::Left, KeyCode::Right, KeyCode::Up, KeyCode::Down] {
        press(&mut app, code);
        assert!(open(&app), "{code:?}");
        assert!(app.status.is_none(), "{:?}", app.status);
    }
    assert_eq!(name_at(&app, 0), at, "the cursor did not move");
}

#[test]
fn arrows_act_the_same_with_shift_ctrl_or_alt() {
    for held in [
        KeyModifiers::SHIFT,
        KeyModifiers::CONTROL,
        KeyModifiers::ALT,
    ] {
        let (_t, mut app) = fixture();
        leader(&mut app);
        keys(&mut app, "s");
        app.handle_key(KeyEvent::new(KeyCode::Left, held));
        assert!(open(&app), "{held:?}");
        assert!(app.leader.as_ref().unwrap().1.path.is_empty(), "{held:?}");
        for code in [KeyCode::Left, KeyCode::Right, KeyCode::Up, KeyCode::Down] {
            app.handle_key(KeyEvent::new(code, held));
            assert!(open(&app), "{held:?} {code:?}");
            assert!(app.status.is_none(), "{:?}", app.status);
        }
    }
}

#[test]
fn an_unknown_key_closes_says_so_and_is_not_handled_as_a_key() {
    with_lang(Lang::Ko, || {
        let (_t, mut app) = fixture();
        let at = name_at(&app, 0);
        leader(&mut app);
        press(&mut app, KeyCode::Tab);
        assert!(!open(&app));
        assert_eq!(name_at(&app, 0), at, "the cursor did not move");
        assert!(
            app.status.as_deref().is_some_and(|s| s.contains("없는 키")),
            "{:?}",
            app.status
        );
        leader(&mut app);
        press(&mut app, KeyCode::F(5));
        assert!(app.dialog.is_none(), "F5 did not start a copy");
        assert!(!open(&app));
    });
}

#[test]
fn a_key_with_ctrl_is_not_a_menu_key() {
    let (_t, mut app) = fixture();
    leader(&mut app);
    app.handle_key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::CONTROL));
    assert!(!open(&app));
    assert!(app.rename.is_none());
    // Ctrl+M is Enter to a terminal: nothing is highlighted, nothing runs
    leader(&mut app);
    app.handle_key(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::CONTROL));
    assert!(open(&app));
    assert!(app.monitor.is_none());
}

#[test]
fn backslash_in_the_command_line_is_text() {
    let (_t, mut app) = fixture();
    app.set_mode(Mode::Dev);
    press(&mut app, KeyCode::Char(':'));
    assert!(app.cmdline.is_some());
    keys(&mut app, "a\\b");
    assert!(!open(&app));
    assert_eq!(app.cmdline.as_ref().unwrap().value, "a\\b");
}

#[test]
fn backslash_in_the_filter_input_is_text() {
    let (_t, mut app) = fixture();
    app.handle_key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL));
    assert!(app.filter_input.is_some());
    leader(&mut app);
    assert!(!open(&app));
    assert_eq!(app.filter_input.as_ref().unwrap().value, "\\");
}

#[test]
fn backslash_in_a_dialog_input_is_text() {
    let (_t, mut app) = fixture();
    press(&mut app, KeyCode::F(7));
    assert!(app.dialog.is_some());
    leader(&mut app);
    assert!(!open(&app));
    match &app.dialog {
        Some((Dialog::Input { value, .. }, _)) => assert!(value.ends_with('\\'), "{value}"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn backslash_in_the_help_search_is_text_and_in_the_tree_it_goes_home() {
    let (_t, mut app) = fixture();
    app.open_help();
    leader(&mut app);
    assert!(!open(&app));
    assert_eq!(app.screen.as_ref().unwrap().query, "\\");
    app.screen = None;
    alt_f10(&mut app);
    settle_tree(&mut app);
    assert!(app.tree.is_some());
    leader(&mut app);
    assert!(!open(&app), "no leader in the tree");
    assert!(app.tree.is_some());
}

#[test]
fn the_trash_menu_works() {
    let (_t, mut app, _f) = fixture_trash();
    enter_trash(&mut app);
    assert!(app.trash_views[0].is_some());
    leader(&mut app);
    assert!(open(&app));
    assert_eq!(app.leader.as_ref().unwrap().0, Context::Trash);
    keys(&mut app, "x");
    assert!(app.trash_views[0].is_none(), "left the trash view");
    assert!(!open(&app));
}

#[test]
fn the_viewer_menu_works() {
    let (_t, mut app) = fixture();
    open_view(&mut app, "f.txt");
    settle_view(&mut app);
    leader(&mut app);
    assert_eq!(app.leader.as_ref().unwrap().0, Context::Viewer);
    keys(&mut app, "?");
    assert!(app.screen.is_some(), "the viewer help opened");
    app.screen = None;
    leader(&mut app);
    keys(&mut app, "x");
    assert!(app.viewer.is_none(), "closed");
}

#[test]
fn backslash_in_the_viewer_search_box_is_text() {
    let (_t, mut app) = fixture();
    open_view(&mut app, "f.txt");
    settle_view(&mut app);
    press(&mut app, KeyCode::Char('/'));
    leader(&mut app);
    assert!(!open(&app));
    assert_eq!(app.viewer.as_ref().unwrap().input.as_deref(), Some("\\"));
}

#[test]
fn a_leader_key_set_off_disables_the_menu() {
    let (_t, mut app) = configured("[keys]\nleader_key = []\n", None);
    leader(&mut app);
    assert!(!open(&app));
    press(&mut app, KeyCode::Char('₩'));
    assert!(!open(&app));
}

#[test]
fn another_leader_key_replaces_the_backslash() {
    let (_t, mut app) = configured("[keys]\nleader_key = \",\"\n", None);
    leader(&mut app);
    assert!(!open(&app));
    press(&mut app, KeyCode::Char(','));
    assert!(open(&app));
}

#[test]
fn a_config_entry_runs_and_a_removed_one_is_unknown() {
    let (_t, mut app) = configured("[keys.leader]\nm = \"disk_usage\"\nt = \"none\"\n", None);
    leader(&mut app);
    keys(&mut app, "m");
    assert!(app.du.is_some() && app.monitor.is_none());
    leader(&mut app);
    keys(&mut app, "t");
    assert!(app.trash_views[0].is_none() && app.task.is_none());
    assert!(!open(&app));
}

#[test]
fn a_bad_config_entry_is_a_config_warning() {
    let (_t, app) = configured("[keys.leader]\nm = \"no_such\"\n", None);
    assert!(
        app.settings
            .warnings
            .iter()
            .any(|w| w.contains("keys.leader")),
        "{:?}",
        app.settings.warnings
    );
}

#[test]
fn a_user_binding_of_the_key_wins_over_the_menu() {
    let (_t, mut app) = configured("[keys.bind]\nhelp = [\"\\\\\"]\n", None);
    leader(&mut app);
    assert!(!open(&app));
    assert!(app.screen.is_some(), "the bound action ran");
}

#[test]
fn the_popup_is_drawn_for_the_top_level_and_for_a_group() {
    with_lang(Lang::Ko, || {
        let (_t, mut app) = fixture();
        leader(&mut app);
        let text = squeeze(&draw_text(&mut app, 100, 30));
        assert!(text.contains("\\ 메뉴"), "{text}");
        assert!(text.contains("m 이동"), "{text}");
        assert!(text.contains("s 정렬"), "{text}");
        keys(&mut app, "s");
        let text = squeeze(&draw_text(&mut app, 100, 30));
        assert!(text.contains("\\ s 정렬"), "{text}");
        assert!(text.contains("n 이름"), "{text}");
        assert!(!text.contains("m 이동"), "{text}");
        press(&mut app, KeyCode::Esc);
        assert!(!draw_text(&mut app, 100, 30).contains("\\ s 정렬"));
    });
}

#[test]
fn the_status_line_shows_where_the_menu_is() {
    with_lang(Lang::Ko, || {
        let (_t, mut app) = fixture();
        let text = draw_text(&mut app, 100, 30);
        assert!(text.contains("\\ 메뉴"), "{text}");
        let (_t, mut off) = configured("[keys]\nleader_key = []\n", None);
        assert!(!draw_text(&mut off, 100, 30).contains("\\ 메뉴"));
        let (_t, mut dev) = fixture();
        dev.set_mode(Mode::Dev);
        assert!(draw_text(&mut dev, 100, 30).contains("\\ 메뉴"));
    });
}

#[test]
fn help_has_a_leader_section() {
    with_lang(Lang::Ko, || {
        let (_t, mut app) = fixture();
        app.open_help();
        press(&mut app, KeyCode::Tab);
        let lines = app.screen.as_ref().unwrap().lines.join("\n");
        assert!(lines.contains("리더 키"), "{lines}");
        assert!(lines.contains("\\ s n"), "{lines}");
    });
}

#[test]
fn the_hangul_note_of_the_help_stands_by_itself() {
    with_lang(Lang::Ko, || {
        for config in ["", "[keys]\nleader_key = []\n"] {
            let (_t, mut app) = configured(config, None);
            app.open_help();
            let lines = app.screen.as_ref().unwrap().lines.clone();
            let at = lines
                .iter()
                .position(|l| l.contains("hangul_notice"))
                .unwrap();
            // a section of its own: it is not about the one before it
            assert_eq!(lines[at - 1], "[한글 입력]", "{config:?}");
            assert!(
                lines.get(at + 1).is_none_or(String::is_empty),
                "{config:?}: {:?}",
                &lines[at..]
            );
        }
    });
}

#[test]
fn a_users_emptied_menu_is_on_the_help_as_its_notes_alone() {
    use crate::leader::{Leader, help_sections};
    with_lang(Lang::En, || {
        let empty = |ctx: Context| {
            let mut l = Leader::default();
            match ctx {
                Context::Panel => l.panel.items.clear(),
                _ => l.viewer.items.clear(),
            }
            l
        };
        for ctx in [Context::Panel, Context::Viewer] {
            let l = empty(ctx);
            let sections = help_sections(&l, ctx, &|_| false);
            let [section] = &sections[..] else {
                panic!("{sections:?}");
            };
            assert!(
                section
                    .rows
                    .iter()
                    .all(|r| matches!(r, crate::help_table::Row::Note(_))),
                "{section:?}"
            );
            assert_eq!(section.rows.len(), 2, "no F keys to speak of");
            let (_t, mut app) = fixture();
            app.settings.leader = l;
            if ctx == Context::Viewer {
                cursor_to(&mut app, "f.txt");
                press(&mut app, KeyCode::F(3));
                press(&mut app, KeyCode::F(1));
            } else {
                app.open_help();
            }
            press(&mut app, KeyCode::Tab);
            let text = draw_text(&mut app, 100, 40);
            assert!(text.contains("┌─ \\ menu"), "{text}");
        }
    });
}

#[test]
fn the_unbound_ctrl_popup_points_to_the_menu() {
    with_lang(Lang::Ko, || {
        let (_t, mut app) = fixture();
        app.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::CONTROL));
        let text = draw_text(&mut app, 100, 30);
        assert!(text.contains("\\ 로 메뉴"), "{text}");
    });
}

fn alt_a(app: &mut App) {
    app.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::ALT));
}

#[test]
fn backslash_capital_a_opens_the_alias_manager() {
    let (_t, mut app) = configured("", None);
    leader(&mut app);
    keys(&mut app, "A");
    assert!(app.alias_view.is_some());
    assert!(!open(&app));
}

#[test]
fn backslash_in_the_alias_form_is_text_and_opens_no_menu() {
    let (_t, mut app) = configured("", None);
    alt_a(&mut app);
    assert!(app.alias_view.is_some());
    // a new alias: the name field takes the backslash as text
    keys(&mut app, "a");
    assert!(app.alias_view.as_ref().unwrap().form.is_some());
    leader(&mut app);
    press(&mut app, KeyCode::Char('₩'));
    assert!(!open(&app));
    let form = app.alias_view.as_ref().unwrap().form.as_ref().unwrap();
    assert!(
        form.name.contains('\\') && form.name.contains('₩'),
        "{:?}",
        form.name
    );
}

/// The three questions "is something else taking the keys?" (the key list,
/// the leader menu, the text check) must agree for every overlay.
#[test]
fn the_overlay_predicates_agree_for_every_state() {
    type Setup = fn(&mut App);
    let cases: Vec<(&str, Setup)> = vec![
        ("plain panel", |_| {}),
        ("filter", |a| {
            a.handle_key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL))
        }),
        ("mkdir dialog", |a| press(a, KeyCode::F(7))),
        ("main menu", |a| press(a, KeyCode::F(9))),
        ("help", |a| a.open_help()),
        ("job list", |a| {
            a.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::ALT))
        }),
        ("alias list", alt_a),
        ("alias form", |a| {
            alt_a(a);
            press(a, KeyCode::Char('a'));
        }),
        ("viewer", |a| {
            cursor_to(a, "f.txt");
            press(a, KeyCode::F(3));
        }),
        ("viewer search", |a| {
            open_view(a, "f.txt");
            settle_view(a);
            press(a, KeyCode::Char('/'));
        }),
        ("tree", |a| {
            alt_f10(a);
            settle_tree(a);
        }),
    ];
    for (name, setup) in cases {
        let (_t, mut app) = configured("", None);
        setup(&mut app);
        let ctx = app.hint_context();
        let view = app.leader_view();
        // the menu opens where the key list may show, and in the lists that
        // have a menu of their own
        match ctx {
            Some(Context::Panel) => assert!(!app.takes_keys(), "{name}"),
            Some(Context::Trash | Context::Viewer) => assert!(app.takes_keys(), "{name}"),
            _ => {}
        }
        // text being typed is never a place for the menu
        if app.typing_text() {
            assert_eq!(ctx, None, "{name}");
            assert_eq!(view, None, "{name}");
        }
        // and the key really is text there: no menu, whatever the key does
        let before = app.leader.is_some();
        leader(&mut app);
        assert_eq!(
            app.leader.is_some(),
            view.is_some(),
            "{name}: opened = leader_view allows it ({before})"
        );
    }
}

// ---- review fixes ----

fn ctrl(app: &mut App, c: char) {
    app.handle_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL));
}

#[test]
fn trash_menu_d_asks_before_purging_and_r_restores() {
    let (t, mut app, fake) = fixture_trash();
    trash_files(&fake, &[t.path().join("f.txt")]);
    enter_trash(&mut app);
    assert!(!view_names(&app, 0).is_empty());
    leader(&mut app);
    keys(&mut app, "d");
    assert!(app.dialog.is_some(), "a purge is asked first");
    assert!(!open(&app));
    press(&mut app, KeyCode::Esc);
    assert!(app.dialog.is_none());
    assert!(!view_names(&app, 0).is_empty(), "nothing was purged");
    leader(&mut app);
    keys(&mut app, "r");
    assert!(
        app.dialog.is_some() || app.job.is_some() || app.task.is_some(),
        "the restore started"
    );
}

#[test]
fn trash_menu_e_asks_and_says_so_when_the_trash_is_empty() {
    with_lang(Lang::Ko, || {
        let (_t, mut app, _f) = fixture_trash();
        enter_trash(&mut app);
        leader(&mut app);
        keys(&mut app, "e");
        assert!(app.dialog.is_none());
        assert!(
            app.status.as_deref().is_some_and(|s| s.contains("비어")),
            "{:?}",
            app.status
        );
        let (t, mut app, fake) = fixture_trash();
        trash_files(&fake, &[t.path().join("f.txt")]);
        enter_trash(&mut app);
        leader(&mut app);
        keys(&mut app, "e");
        assert!(app.dialog.is_some(), "emptying is asked first");
    });
}

#[test]
fn a_panel_action_the_archive_refuses_is_refused_through_the_menu_too() {
    with_lang(Lang::Ko, || {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("src");
        fs::create_dir(&src).unwrap();
        super::archive_app::make_zip(&src.join("a.zip"));
        let mut app = App::new(src.clone(), src);
        settle(&mut app);
        cursor_to(&mut app, "a.zip");
        press(&mut app, KeyCode::Enter);
        settle(&mut app);
        assert!(app.panels[0].location.is_archive());
        leader(&mut app);
        keys(&mut app, "n");
        assert!(app.rename.is_none(), "no rename form");
        assert!(
            app.status.as_deref().is_some_and(|s| s.contains("읽기만")),
            "{:?}",
            app.status
        );
    });
}

#[test]
fn backslash_is_text_in_the_palette_the_jump_and_the_monitor_filter() {
    let (_t, mut app) = fixture();
    ctrl(&mut app, 'e');
    assert!(app.palette.is_some());
    leader(&mut app);
    assert!(!open(&app));
    assert!(app.palette.is_some());
    press(&mut app, KeyCode::Esc);

    let (_t, mut app) = fixture();
    ctrl(&mut app, 'p');
    assert!(app.jump.is_some());
    leader(&mut app);
    assert!(!open(&app));
    assert!(app.jump.is_some());

    let (_t, mut app) = fixture();
    press_mods(&mut app, KeyCode::Char('m'), KeyModifiers::ALT);
    assert!(app.monitor.is_some());
    press(&mut app, KeyCode::Char('/'));
    leader(&mut app);
    assert!(!open(&app));
    assert!(app.monitor.is_some());
}

#[test]
fn backslash_opens_no_menu_in_the_compare_and_folder_compare_views() {
    let (_t, mut app) = fixture();
    cursor_to(&mut app, "f.txt");
    let i = app.panels[0].cursor;
    app.panels[1].cursor = i;
    app.open_compare();
    assert!(app.compare.is_some());
    leader(&mut app);
    assert!(!open(&app));
    app.compare = None;

    app.open_dircmp();
    assert!(app.dircmp.is_some());
    leader(&mut app);
    assert!(!open(&app));
}

#[test]
fn a_dialog_that_comes_up_under_the_menu_closes_it() {
    let (_t, mut app) = fixture();
    leader(&mut app);
    assert!(open(&app));
    app.open_mkdir();
    assert!(app.dialog.is_some());
    let text = draw_text(&mut app, 100, 30);
    assert!(
        !text.contains("Esc 닫기"),
        "no stale menu over the dialog: {text}"
    );
    app.tick();
    assert!(!open(&app), "the clock saw it");
    // the dialog got its keys
    leader(&mut app);
    assert!(!open(&app));
}

#[test]
fn leaving_the_trash_view_under_the_menu_closes_it() {
    let (_t, mut app, _f) = fixture_trash();
    enter_trash(&mut app);
    leader(&mut app);
    assert_eq!(app.leader.as_ref().unwrap().0, Context::Trash);
    app.close_trash_view(0);
    app.tick();
    assert!(!open(&app), "a trash menu does not outlive the trash view");
}

#[test]
fn a_command_the_screen_cannot_use_says_so() {
    with_lang(Lang::Ko, || {
        let (_t, mut app, _f) = fixture_trash();
        enter_trash(&mut app);
        app.run_leader(Context::Trash, crate::leader::Cmd::Sort(SortKey::Name));
        assert!(
            app.status.as_deref().is_some_and(|s| s.contains("못 씀")),
            "{:?}",
            app.status
        );
    });
}

#[test]
fn the_menu_draws_on_a_tiny_terminal_without_panic() {
    let (_t, mut app) = fixture();
    leader(&mut app);
    for (w, h) in [(10, 4), (1, 1), (3, 2), (20, 5)] {
        let _ = draw_text(&mut app, w, h);
    }
    keys(&mut app, "s");
    for (w, h) in [(10, 4), (20, 5)] {
        let _ = draw_text(&mut app, w, h);
    }
}

#[test]
fn backslash_x_n_asks_for_a_new_file_name() {
    let (_t, mut app) = fixture();
    leader(&mut app);
    keys(&mut app, "xn");
    assert!(!open(&app));
    assert!(
        matches!(app.dialog, Some((_, PendingAction::NewFile { .. }))),
        "{:?}",
        app.status
    );
}

// ---- F keys in the menu ----

#[test]
fn menu_digits_do_what_the_f_keys_do() {
    let (_t, mut app) = fixture();
    cursor_to(&mut app, "f.txt");
    leader(&mut app);
    keys(&mut app, "5");
    assert!(matches!(
        app.dialog,
        Some((_, PendingAction::Transfer { .. }))
    ));
    press(&mut app, KeyCode::Esc);
    leader(&mut app);
    keys(&mut app, "7");
    assert!(matches!(app.dialog, Some((_, PendingAction::Mkdir { .. }))));
}

#[test]
fn a_repeat_of_the_menu_key_does_not_type_into_the_box_it_opened() {
    let (_t, mut app) = fixture();
    // the screens compared below show the time: no minute may pass
    app.clock = || std::time::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
    leader(&mut app);
    keys(&mut app, "7");
    let before = draw_text(&mut app, 80, 24);
    app.handle_key(KeyEvent::new_with_kind(
        KeyCode::Char('7'),
        KeyModifiers::NONE,
        KeyEventKind::Repeat,
    ));
    assert_eq!(draw_text(&mut app, 80, 24), before);
}

#[test]
fn shift_d_reported_as_a_small_letter_with_shift_is_the_capital_entry() {
    let (_t, mut app) = fixture();
    cursor_to(&mut app, "f.txt");
    leader(&mut app);
    app.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::SHIFT));
    assert!(matches!(
        app.dialog,
        Some((_, PendingAction::DeletePermanent { .. }))
    ));
}

#[test]
fn delete_for_good_from_the_menu_is_refused_in_an_archive() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("src");
    fs::create_dir(&src).unwrap();
    super::archive_app::make_zip(&src.join("a.zip"));
    let mut app = App::new(src.clone(), src);
    settle(&mut app);
    cursor_to(&mut app, "a.zip");
    press(&mut app, KeyCode::Enter);
    settle(&mut app);
    for k in ["D", "8", "xo"] {
        app.status = None;
        leader(&mut app);
        keys(&mut app, k);
        assert!(app.dialog.is_none() && app.status.is_some(), "{k}");
    }
}

// ---- the arrows (the highlight) ----

fn enter(app: &mut App, kind: KeyEventKind) {
    app.handle_key(KeyEvent::new_with_kind(
        KeyCode::Enter,
        KeyModifiers::NONE,
        kind,
    ));
}

fn highlighted(app: &App) -> Option<char> {
    app.leader.as_ref().unwrap().1.at
}

/// The highlight as the arrows would leave it on `key` (the movement itself
/// is tested in `leader`).
fn highlight(app: &mut App, key: char) {
    app.leader.as_mut().unwrap().1.at = Some(key);
}

#[test]
fn down_then_enter_runs_the_highlighted_entry() {
    let (_t, mut app) = fixture();
    draw_text(&mut app, 80, 24);
    leader(&mut app);
    // three columns: 1, then 4, then 7
    for _ in 0..3 {
        press(&mut app, KeyCode::Down);
    }
    assert_eq!(highlighted(&app), Some('7'));
    enter(&mut app, KeyEventKind::Press);
    assert!(!open(&app));
    assert!(matches!(app.dialog, Some((_, PendingAction::Mkdir { .. }))));
}

#[test]
fn keys_typed_before_the_first_draw_of_the_menu_still_move() {
    let (_t, mut app) = fixture();
    leader(&mut app);
    press(&mut app, KeyCode::Down);
    assert_eq!(highlighted(&app), Some('1'));
}

#[test]
fn enter_alone_keeps_the_menu_and_runs_nothing() {
    let (_t, mut app) = fixture();
    leader(&mut app);
    enter(&mut app, KeyEventKind::Press);
    enter(&mut app, KeyEventKind::Press);
    assert!(open(&app));
    assert!(app.status.is_none() && app.dialog.is_none());
}

#[test]
fn left_goes_back_to_the_submenu_that_was_entered() {
    let (_t, mut app) = fixture();
    leader(&mut app);
    highlight(&mut app, 's');
    enter(&mut app, KeyEventKind::Press);
    assert_eq!(app.leader.as_ref().unwrap().1.path, vec!['s']);
    press(&mut app, KeyCode::Left);
    assert!(app.leader.as_ref().unwrap().1.path.is_empty());
    assert_eq!(highlighted(&app), Some('s'));
}

#[test]
fn a_held_enter_does_not_answer_the_question_it_opened() {
    let (tmp, mut app) = fixture();
    app.palette_paste_gap = Duration::ZERO;
    app.palette_settle = Duration::from_secs(3600);
    cursor_to(&mut app, "f.txt");
    leader(&mut app);
    highlight(&mut app, '8');
    enter(&mut app, KeyEventKind::Press);
    assert!(app.dialog.is_some(), "the delete question");
    // where repeats are reported, and where they come as presses
    for kind in [KeyEventKind::Repeat, KeyEventKind::Press] {
        enter(&mut app, kind);
        assert!(app.dialog.is_some() && app.task.is_none(), "{kind:?}");
    }
    assert!(tmp.path().join("f.txt").exists());
}

#[test]
fn a_held_enter_that_opened_a_submenu_runs_nothing_in_it() {
    for kind in [KeyEventKind::Repeat, KeyEventKind::Press] {
        let (_t, mut app) = fixture();
        app.palette_settle = Duration::from_secs(3600);
        leader(&mut app);
        highlight(&mut app, 'x');
        enter(&mut app, KeyEventKind::Press);
        enter(&mut app, kind);
        assert!(open(&app), "{kind:?}");
        assert!(app.monitor.is_none());
        // another key ends the guard: Enter was let go
        press(&mut app, KeyCode::Home);
        enter(&mut app, KeyEventKind::Press);
        assert!(app.monitor.is_some(), "{kind:?}");
    }
}

#[test]
fn enter_pressed_again_and_again_in_a_submenu_is_not_dropped_for_ever() {
    let (_t, mut app) = fixture();
    app.palette_paste_gap = Duration::ZERO;
    app.palette_settle = Duration::from_secs(3600);
    leader(&mut app);
    highlight(&mut app, 'x');
    enter(&mut app, KeyEventKind::Press);
    // the time is nearly over: a dropped Enter adds the gap of a held key,
    // not the whole time again
    app.palette_guard_until = Some(Instant::now() + Duration::from_secs(60));
    enter(&mut app, KeyEventKind::Press);
    assert!(app.monitor.is_none(), "dropped");
    let until = app.palette_guard_until.expect("still armed");
    assert!(until < Instant::now() + Duration::from_secs(120));
    // just before the end a held key still keeps it shut
    app.palette_settle = Duration::ZERO;
    let end = Instant::now() + Duration::from_secs(60);
    app.palette_guard_until = Some(end);
    enter(&mut app, KeyEventKind::Press);
    assert!(app.palette_guard_until >= Some(end), "never shorter");
}

#[test]
fn a_held_enter_does_not_press_enter_in_what_the_command_opened() {
    for kind in [KeyEventKind::Repeat, KeyEventKind::Press] {
        let (_t, mut app) = fixture();
        app.palette_settle = Duration::from_secs(3600);
        cursor_to(&mut app, "adir");
        let before = app.panels[0].location.clone();
        leader(&mut app);
        keys(&mut app, "z");
        highlight(&mut app, 'h');
        enter(&mut app, KeyEventKind::Press);
        assert!(!open(&app));
        enter(&mut app, kind);
        settle(&mut app);
        assert_eq!(app.panels[0].location, before, "{kind:?}: did not go in");
    }
}

#[test]
fn backslash_d_asks_what_f8_asks_and_cancel_deletes_nothing() {
    for preset in PRESETS {
        backslash_d_is_f8(preset);
    }
}

fn backslash_d_is_f8(preset: &str) {
    let (tmp, mut app) = configured(&format!("[keys]\npreset = \"{preset}\"\n"), None);
    cursor_to(&mut app, "f.txt");
    press(&mut app, KeyCode::F(8));
    let by_f8 = app.dialog.as_ref().map(|(d, _)| d.clone());
    assert!(by_f8.is_some(), "F8 asks");
    press(&mut app, KeyCode::Esc);
    assert!(app.dialog.is_none());
    leader(&mut app);
    keys(&mut app, "d");
    assert_eq!(app.dialog.as_ref().map(|(d, _)| d.clone()), by_f8);
    press(&mut app, KeyCode::Esc);
    assert!(app.dialog.is_none() && app.task.is_none() && app.job.is_none());
    assert!(tmp.path().join("f.txt").exists());
}

#[test]
fn the_labels_name_the_menus_paths_in_both_presets() {
    for preset in PRESETS {
        let (_t, app) = configured(&format!("[keys]\npreset = \"{preset}\"\n"), None);
        let path = |a| app.settings.leader.path_text(Context::Panel, a);
        assert_eq!(path(Action::QuickView).as_deref(), Some("\\ z q"));
        assert_eq!(path(Action::Reload).as_deref(), Some("\\ z r"));
        assert_eq!(path(Action::Aliases).as_deref(), Some("\\ A"));
        assert_eq!(path(Action::Monitor).as_deref(), Some("\\ x m"));
    }
}

#[test]
fn the_help_names_the_menus_paths_as_they_are_now() {
    with_lang(Lang::En, || {
        let (_t, app) = configured(
            "[keys]\nleader_key = \",\"\n[keys.leader]\nU = \"none\"\nW = \"update\"\n\
             Z = \"clean_downloads\"\nL = \"locations\"\n[keys.leader.x]\nj = \"none\"\n\
             [keys.leader.g]\nd = \"none\"\n[keys.leader_locations]\na = \"none\"\nk = \"add_labeled\"\n",
            None,
        );
        assert!(
            app.settings.warnings.is_empty(),
            "{:?}",
            app.settings.warnings
        );
        let l = &app.settings.leader;
        let text = |s| crate::help_table::to_lines(&[s]).join("\n");
        let help = text(crate::screen::update_section(l));
        assert!(help.contains(", W"), "{help}");
        let help = text(crate::screen::cleanup_section(l));
        assert!(help.contains(", Z"), "{help}");
        let help = text(crate::screen::location_section(l));
        assert!(help.contains(", L"), "{help}");
        assert!(help.contains(", e d o k"), "{help}");
        let help = text(crate::screen::pane_section(l));
        assert!(help.contains("&, , f"), "{help}");
        assert!(!help.contains('\\'), "{help}");
    });
}

// ---- HDIR-469: one panel menu for both presets ----

const PRESETS: [&str; 2] = ["mdir", "vim"];

/// Starts nothing: what it was asked for is written down.
#[derive(Default)]
struct NoStart(std::sync::Mutex<Vec<String>>);

impl NoStart {
    fn note(&self, argv: &[OsString]) {
        self.0.lock().unwrap().push(format!("{argv:?}"));
    }
}

impl crate::launcher::Launcher for NoStart {
    fn run(&self, argv: &[OsString], _: &std::path::Path) -> Result<(), String> {
        self.note(argv);
        Ok(())
    }
    fn spawn_detached(&self, argv: &[OsString], _: &std::path::Path) -> Result<(), String> {
        self.note(argv);
        Ok(())
    }
    fn wait_key(&self) {}
}

/// The file under the cursor: Hangul, blanks and the quotes the system has
/// in names (Windows has no `"`).
const QUOTED: &str = if cfg!(windows) {
    "한글 'q' d.txt"
} else {
    "한글 'q' \"d\".txt"
};

struct TwoFolders {
    tmp: TempDir,
    app: App,
    started: Arc<NoStart>,
}

/// `left` (the cursor on a file, a folder beside it) and `right`, another
/// folder, in the other panel. No file of the two is a real trash or program.
fn two_folders(preset: &str) -> TwoFolders {
    let tmp = tempfile::tempdir().unwrap();
    let (left, right) = (tmp.path().join("left"), tmp.path().join("right"));
    fs::create_dir_all(left.join("sub")).unwrap();
    fs::create_dir(&right).unwrap();
    fs::write(left.join("sub/inner.txt"), "in").unwrap();
    fs::write(left.join(QUOTED), "f").unwrap();
    fs::write(right.join("other.txt"), "o").unwrap();
    let mut app = App::new(left, right);
    let cfg = config_with(&format!("[keys]\npreset = \"{preset}\"\n"));
    app.configure(Some(cfg.path().to_path_buf()), None);
    app.trash = Arc::new(FakeTrash::new());
    let started = Arc::new(NoStart::default());
    app.launcher = started.clone();
    cursor_to(&mut app, QUOTED);
    TwoFolders { tmp, app, started }
}

/// Every file and folder below `dir` with what is in it.
fn tree_of(dir: &std::path::Path) -> Vec<(std::path::PathBuf, Option<Vec<u8>>)> {
    let mut out = Vec::new();
    let mut left = vec![dir.to_path_buf()];
    while let Some(d) = left.pop() {
        for e in fs::read_dir(&d).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                out.push((p.clone(), None));
                left.push(p);
            } else {
                out.push((p.clone(), Some(fs::read(&p).unwrap())));
            }
        }
    }
    out.sort();
    out
}

fn settle_all(app: &mut App) {
    for _ in 0..3 {
        settle(app);
        settle_task(app);
        app.tick();
    }
}

fn press_path(app: &mut App, path: &[KeyCode]) {
    leader(app);
    for &code in path {
        press(app, code);
    }
}

fn chars(s: &str) -> Vec<KeyCode> {
    s.split(' ')
        .flat_map(|k| k.chars().map(KeyCode::Char))
        .collect()
}

/// What `mdir` users have in their fingers, written out by hand: none of it
/// may start a job or change a file under the new letters.
fn old_paths() -> Vec<(String, Vec<KeyCode>)> {
    let mut paths: Vec<(String, Vec<KeyCode>)> = [
        "c", "t", "m", "y", "a", "e", "v", "r", "e a", "e +", "e -", "e *", "e x", "e u", "v q",
        "v f", "v t", "v p", "v b", "v c", "v h", "v m", "v e", "v ?", "r l", "r r", "m j", "m k",
        "m /", "m q",
    ]
    .map(|p| (p.to_string(), chars(p)))
    .into();
    // the keys of the copy-path menu `y` had; Enter is a test of its own
    for key in [
        KeyCode::Up,
        KeyCode::Down,
        KeyCode::Home,
        KeyCode::End,
        KeyCode::Delete,
        KeyCode::F(8),
        KeyCode::Char('j'),
        KeyCode::Char('k'),
        KeyCode::Char('g'),
        KeyCode::Char('G'),
        KeyCode::Esc,
    ] {
        paths.push((format!("y {key:?}"), vec![KeyCode::Char('y'), key]));
    }
    paths
}

#[test]
fn an_old_mdir_path_typed_from_habit_starts_no_job_and_changes_nothing() {
    for preset in PRESETS {
        let mut edits = Vec::new();
        for (name, path) in old_paths() {
            let mut t = two_folders(preset);
            let before = tree_of(t.tmp.path());
            press_path(&mut t.app, &path);
            assert!(!t.app.jobs_run(), "{preset} {name}");
            settle_all(&mut t.app);
            assert!(!t.app.jobs_run() && t.app.job.is_none(), "{preset} {name}");
            assert_eq!(tree_of(t.tmp.path()), before, "{preset} {name}");
            assert_eq!(*t.started.0.lock().unwrap(), [""; 0], "{preset} {name}");
            assert!(!t.app.has_pending_run(), "{preset} {name}");
            if t.app.has_pending_edit() {
                edits.push(name);
            }
        }
        // `\ e` is the editor now: these ask for it (the main loop, not run
        // here, starts it), and the key after goes to it
        assert_eq!(
            edits,
            ["e", "e a", "e +", "e -", "e *", "e x", "e u"],
            "{preset}"
        );
    }
}

/// Later, for the guards of a question that has just opened.
fn time_goes_by(app: &mut App) {
    app.burst = false;
    app.palette_guard_until = None;
    app.palette_ran_at = None;
    app.filled_input_at = None;
}

/// `\ y` and `\ m` ask for the target with the other panel's folder filled in:
/// Enter takes it, but not the Enter that came along with the letter.
#[test]
fn enter_after_backslash_y_copies_and_after_backslash_m_moves() {
    for preset in PRESETS {
        for (letter, stays) in [('y', true), ('m', false)] {
            let mut t = two_folders(preset);
            press_path(&mut t.app, &[KeyCode::Char(letter)]);
            assert!(t.app.dialog.is_some() && !t.app.jobs_run(), "it asks first");
            // held, pressed at once or pasted: it answers nothing
            for _ in 0..3 {
                press(&mut t.app, KeyCode::Enter);
                assert!(t.app.dialog.is_some(), "{letter}: answered at once");
            }
            assert!(!t.app.jobs_run(), "{letter}");
            time_goes_by(&mut t.app);
            press(&mut t.app, KeyCode::Enter);
            wait_job(&mut t.app);
            settle_all(&mut t.app);
            assert!(t.tmp.path().join("right").join(QUOTED).exists(), "{letter}");
            assert_eq!(t.tmp.path().join("left").join(QUOTED).exists(), stays);
        }
    }
}

/// Pasted, or queued up behind a slow draw: a key before the Enter does not
/// make it an answer.
#[test]
fn a_pasted_letter_key_and_enter_start_nothing() {
    for letter in ['y', 'm'] {
        for between in ["x", "", "xyz"] {
            let mut t = two_folders("mdir");
            t.app.palette_settle = Duration::from_secs(3600);
            t.app.burst = true;
            press_path(&mut t.app, &chars(&format!("{letter}{between}")));
            press(&mut t.app, KeyCode::Enter);
            assert!(t.app.dialog.is_some(), "{letter}{between}: answered");
            assert!(!t.app.jobs_run(), "{letter}{between}");
            // what was typed is there, and an Enter of its own is taken
            let Some((Dialog::Input { value, .. }, _)) = &t.app.dialog else {
                panic!("{:?}", t.app.dialog.as_ref().map(|d| &d.0));
            };
            assert!(value.ends_with(between), "{value}");
            time_goes_by(&mut t.app);
            press(&mut t.app, KeyCode::Enter);
            assert!(t.app.dialog.is_none(), "{letter}{between}");
            wait_job(&mut t.app);
        }
    }
}

#[test]
fn a_moved_letter_that_is_free_says_where_it_went() {
    for preset in PRESETS {
        for (letter, lang, want) in [
            ('t', Lang::Ko, "`\\ t`: 휴지통은 `\\ T`"),
            ('t', Lang::En, "`\\ t`: trash is at `\\ T`"),
            ('c', Lang::Ko, "`\\ c`: 명령줄은 `\\ :`"),
            ('c', Lang::En, "`\\ c`: command line is at `\\ :`"),
        ] {
            // (configuring sets the language: build first)
            let mut t = two_folders(preset);
            with_lang(lang, || {
                press_path(&mut t.app, &[KeyCode::Char(letter)]);
                assert_eq!(t.app.status.as_deref(), Some(want), "{preset}");
                assert!(!open(&t.app));
            });
        }
    }
}

/// The hint is read from the menu in force, under the user's leader key.
#[test]
fn the_hint_of_a_moved_letter_follows_the_config() {
    for (config, keys_typed, want) in [
        // moved by the config
        (
            "[keys.leader]\nT = \"none\"\nK = \"trash_view\"\n",
            "t",
            "`\\ t`: trash is at `\\ K`",
        ),
        // removed: a letter of the menu that is gone
        (
            "[keys.leader]\nV = \"none\"\ne = \"none\"\n",
            "e",
            "No such key",
        ),
        (
            "[keys.leader]\ne = \"none\"\n",
            "e",
            "`\\ e`: select group is at `\\ V`",
        ),
        (
            "[keys.leader]\nm = \"none\"\n",
            "m",
            "`\\ m`: monitor is at `\\ x m`",
        ),
        // nowhere
        ("[keys.leader]\nT = \"none\"\n", "t", "No such key"),
        (
            "[keys]\nleader_key = \",\"\n",
            "t",
            "`, t`: trash is at `, T`",
        ),
        // not a moved letter, and not at the top
        ("", "k", "No such key"),
        ("", "st", "No such key"),
    ] {
        let (_t, mut app) = configured(config, None);
        with_lang(Lang::En, || {
            let lead = app.settings.leader.keys[0];
            press(&mut app, KeyCode::Char(lead));
            keys(&mut app, keys_typed);
            assert_eq!(app.status.as_deref(), Some(want), "{config} {keys_typed}");
        });
    }
}

#[test]
fn a_moved_letter_the_config_uses_runs_what_it_says() {
    let (_t, mut app) = configured("[keys.leader]\nt = \"monitor\"\n", None);
    leader(&mut app);
    keys(&mut app, "t");
    assert!(app.monitor.is_some() && app.status.is_none());
}
