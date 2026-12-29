//! HDIR-493: what narrows or orders a panel is highlighted on its path line
//! with the key that undoes it, and a capital sorts the other way round.

use super::*;
use crate::i18n::{Lang, with_lang};
use crate::panel::{Sort, SortKey};

fn order(app: &App) -> (SortKey, bool) {
    let Sort { key, reverse } = app.active_panel().sort;
    (key, reverse)
}

fn keys(app: &mut App, text: &str) {
    for c in text.chars() {
        press(app, KeyCode::Char(c));
    }
}

fn filter_for(app: &mut App, text: &str) {
    press_mods(app, KeyCode::Char('f'), KeyModifiers::CONTROL);
    type_text(app, text);
    press(app, KeyCode::Enter);
    assert_eq!(app.active_panel().filter(), Some(text));
}

/// Room for the whole path, which is long in a temporary folder of macOS, and
/// the marks with their keys, in each of three columns.
const WIDE: u16 = 420;

/// The text on the path lines that is highlighted.
fn highlighted(app: &mut App, w: u16, rows: std::ops::Range<u16>) -> String {
    let mut terminal = Terminal::new(TestBackend::new(w, 24)).unwrap();
    terminal.draw(|f| app.draw(f)).unwrap();
    let buf = terminal.backend().buffer().clone();
    let hot = app.theme.selected;
    let mut out = String::new();
    for y in rows {
        let mut skip = 0;
        for x in 0..w {
            let cell = &buf[(x, y)];
            if skip > 0 {
                skip -= 1;
            } else if cell.bg == hot {
                skip = unicode_width::UnicodeWidthStr::width(cell.symbol()).saturating_sub(1);
                out.push_str(cell.symbol());
            }
        }
    }
    out
}

#[test]
fn a_capital_in_the_sort_menu_is_the_other_way_round() {
    use SortKey::*;
    let (_t, mut app) = fixture();
    for (c, key) in [('N', Name), ('S', Size), ('D', Time), ('E', Ext)] {
        // from the leader's menu, and it stays so when pressed again
        for _ in 0..2 {
            keys(&mut app, "\\s");
            keys(&mut app, &c.to_string());
            assert_eq!(order(&app), (key, true), "{c}");
        }
        // the small letter: the usual way, and again turned round as ever
        let small = c.to_ascii_lowercase();
        for reverse in [false, true] {
            keys(&mut app, "\\s");
            keys(&mut app, &small.to_string());
            assert_eq!(order(&app), (key, reverse), "{small}");
        }
        keys(&mut app, "\\sx");
        assert_eq!(order(&app), (Name, false));
        // Ctrl+S has the same letters
        for (letter, want) in [
            (small, (key, small == 'n')),
            (c, (key, true)),
            ('x', (Name, false)),
            (c, (key, true)),
            ('X', (Name, false)),
        ] {
            press_mods(&mut app, KeyCode::Char('s'), KeyModifiers::CONTROL);
            press(&mut app, KeyCode::Char(letter));
            assert!(app.menu.is_none(), "{letter}");
            assert_eq!(order(&app), want, "Ctrl+S {letter}");
        }
    }
}

#[test]
fn the_sort_menu_names_its_letters_and_the_way_back() {
    with_lang(Lang::Ko, || {
        let (_t, mut app) = fixture();
        press_mods(&mut app, KeyCode::Char('s'), KeyModifiers::CONTROL);
        assert_eq!(menu_items(&app).len(), 4);
        assert!(menu_items(&app)[2].contains("크기 (s, 반대로 S)"));
        press(&mut app, KeyCode::Char('S'));
        press_mods(&mut app, KeyCode::Char('s'), KeyModifiers::CONTROL);
        assert_eq!(menu_items(&app).len(), 5);
        press(&mut app, KeyCode::End);
        press(&mut app, KeyCode::Enter);
        assert_eq!(order(&app), (SortKey::Name, false));
    });
}

#[test]
fn a_filter_and_an_order_are_highlighted_with_the_key_that_clears_them() {
    with_lang(Lang::Ko, || {
        let (_t, mut app) = fixture();
        // Classic: the path line is the second row
        assert_eq!(highlighted(&mut app, WIDE, 0..3), "");
        keys(&mut app, "\\sS");
        assert_eq!(highlighted(&mut app, WIDE, 0..3), "[크기↑ · \\ s x 해제]");
        filter_for(&mut app, "f");
        assert_eq!(
            highlighted(&mut app, WIDE, 0..3),
            "[크기↑ · \\ s x 해제][필터: f · Esc 해제]"
        );
        // half of 80 columns: the path has its room before the keys have
        assert_eq!(highlighted(&mut app, 80, 0..3), "[크기↑][필터: f Esc]");
        // one panel on a narrow screen
        assert!(highlighted(&mut app, 60, 0..3).contains("필터: f"));
        // the keys work for the panel that has them: the other one names none
        press(&mut app, KeyCode::Tab);
        assert_eq!(highlighted(&mut app, WIDE, 0..3), "[크기↑][필터: f]");
        press(&mut app, KeyCode::Tab);
        app.set_mode(Mode::Dev);
        assert!(highlighted(&mut app, WIDE, 0..2).contains("[필터: f · Esc 해제]"));
        // as named: Esc and \ s x
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.active_panel().filter(), None);
        assert_eq!(order(&app), (SortKey::Size, true), "one thing at a time");
        keys(&mut app, "\\sx");
        assert_eq!(highlighted(&mut app, WIDE, 0..2), "");
    });
}

#[test]
fn a_key_is_named_only_where_it_clears_now() {
    with_lang(Lang::Ko, || {
        let (_t, mut app) = fixture();
        filter_for(&mut app, "f");
        // while it is typed the line below says how
        press_mods(&mut app, KeyCode::Char('f'), KeyModifiers::CONTROL);
        assert_eq!(highlighted(&mut app, WIDE, 0..3), "[필터: f]");
        press(&mut app, KeyCode::Enter);
        assert!(highlighted(&mut app, WIDE, 0..3).contains("Esc"));
    });
}

#[test]
fn esc_is_for_the_job_while_one_runs() {
    let (t, mut app) = fixture_job();
    start_conflict(&mut app, &t);
    app.dialog = None;
    app.panels[0].set_filter("a");
    let mark = highlighted(&mut app, WIDE, 0..3);
    assert!(mark.ends_with(": a]"), "{mark}");
    press(&mut app, KeyCode::Esc);
    assert_eq!(app.active_panel().filter(), Some("a"));
    stop_job(&mut app);
    wait_idle(&mut app);
    assert!(highlighted(&mut app, WIDE, 0..3).contains("Esc"));
}

#[test]
fn hangul_in_the_sort_menu_says_so_and_sorts_nothing() {
    let (_t, mut app) = fixture();
    press_mods(&mut app, KeyCode::Char('s'), KeyModifiers::CONTROL);
    press(&mut app, KeyCode::Char('ㄴ'));
    assert!(app.hangul_notice.is_some());
    assert!(app.menu.is_some());
    assert_eq!(order(&app), (SortKey::Name, false));
}

/// What Esc is not for stays as it is, and what it is for goes first.
#[test]
fn esc_clears_the_filter_only_where_it_is_for_nothing_else() {
    let (t, mut app) = fixture();
    let filter = |app: &App| app.active_panel().filter().map(str::to_string);
    filter_for(&mut app, "f");
    cursor_to(&mut app, "f.txt");
    // a move that is waited for is given up, and only that
    let (_hold, rx) = std::sync::mpsc::channel();
    let kind = BgKind::LocalGoto {
        panel: 0,
        spot: app.spot(0),
    };
    app.task = Some(BgTask { rx, kind });
    press(&mut app, KeyCode::Esc);
    assert!(app.task.is_none());
    assert_eq!(filter(&app).as_deref(), Some("f"));
    // a question over the panel
    app.panel_action(Action::Delete);
    assert!(app.dialog.is_some());
    press(&mut app, KeyCode::Esc);
    assert!(app.dialog.is_none());
    assert_eq!(filter(&app).as_deref(), Some("f"));
    // the chosen entries stay chosen
    app.panel_action(Action::ToggleSelect);
    let chosen = app.active_panel().selected.clone();
    assert!(!chosen.is_empty());
    press(&mut app, KeyCode::Esc);
    assert_eq!(filter(&app), None);
    assert_eq!(app.active_panel().selected, chosen);
    assert!(t.path().join("f.txt").exists());
}

/// Held on (not every terminal says so), Esc does one thing.
#[test]
fn an_esc_held_on_does_not_clear_the_filter_too() {
    use super::job_window::{advance, fake_mono};
    let (_t, mut app) = fixture();
    app.mono = fake_mono;
    app.ask_guard = Duration::from_millis(400);
    app.panels[0].set_filter("f");
    app.panel_action(Action::Mkdir);
    assert!(app.dialog.is_some());
    press(&mut app, KeyCode::Esc);
    assert!(app.dialog.is_none());
    for after in [500, 30, 30, 30] {
        advance(after);
        press(&mut app, KeyCode::Esc);
        assert!(app.panels[0].filter().is_some());
    }
    assert!(app.status.is_some(), "a quick second one is told");
    // where nothing says that it was let go: after a rest
    advance(300);
    press(&mut app, KeyCode::Esc);
    assert_eq!(app.panels[0].filter(), None);
    // let go, and pressed again at once
    app.panels[0].set_filter("f");
    app.panel_action(Action::Mkdir);
    press(&mut app, KeyCode::Esc);
    advance(100);
    app.handle_event(Event::Key(key(KeyCode::Esc, KeyEventKind::Release)));
    press(&mut app, KeyCode::Esc);
    assert_eq!(app.panels[0].filter(), None);
    // the window tells a repeat by itself, so nothing is guessed there
    app.in_window = true;
    app.panels[0].set_filter("f");
    app.panel_action(Action::Mkdir);
    press(&mut app, KeyCode::Esc);
    advance(100);
    app.handle_key(key(KeyCode::Esc, KeyEventKind::Repeat));
    assert!(app.panels[0].filter().is_some());
    press(&mut app, KeyCode::Esc);
    assert_eq!(app.panels[0].filter(), None);
}

/// "Press any key" of a program that ran is read before hdir reads keys, and
/// Ctrl+[ is Esc too.
#[test]
fn an_esc_that_went_to_a_program_or_came_as_ctrl_bracket_is_held_on_too() {
    use super::job_window::{advance, fake_mono};
    let (_t, mut app) = fixture();
    app.mono = fake_mono;
    app.ask_guard = Duration::from_millis(400);
    advance(5_000);
    app.panels[0].set_filter("f");
    app.terminal_returned();
    advance(100);
    press(&mut app, KeyCode::Esc);
    assert!(app.panels[0].filter().is_some());
    advance(5_000);
    app.panel_action(Action::Mkdir);
    for _ in 0..3 {
        press_mods(&mut app, KeyCode::Char('['), KeyModifiers::CONTROL);
        assert!(app.dialog.is_none() && app.panels[0].filter().is_some());
        advance(100);
    }
    advance(5_000);
    press_mods(&mut app, KeyCode::Char('['), KeyModifiers::CONTROL);
    assert_eq!(app.panels[0].filter(), None);
}

#[test]
fn a_letter_the_config_gave_to_the_menus_does_not_sort() {
    let (_t, mut app) = configured("[keys.menu]\ncursor_down = [\"s\"]\n", None);
    press_mods(&mut app, KeyCode::Char('s'), KeyModifiers::CONTROL);
    // the menu names no letter that does something else
    let rows = menu_items(&app);
    assert!(!rows[2].contains("(s") && rows[2].contains('S'), "{rows:?}");
    assert!(rows[3].contains("(d"), "{rows:?}");
    press(&mut app, KeyCode::Char('s'));
    assert_eq!(app.menu.as_ref().unwrap().menu.cursor, 1);
    press(&mut app, KeyCode::Char('d'));
    assert_eq!(order(&app), (SortKey::Time, false));
}

#[test]
fn without_a_leader_menu_no_key_is_named_for_the_order() {
    with_lang(Lang::Ko, || {
        for text in [
            "[keys]\nleader_key = []\n",
            "[keys.bind]\nselect_pattern = [\"\\\\\"]\n",
        ] {
            let (_t, mut app) = configured(text, None);
            app.panels[0].set_sort(Sort {
                key: SortKey::Size,
                reverse: false,
            });
            assert_eq!(highlighted(&mut app, WIDE, 0..3), "[크기↓]", "{text}");
        }
        let (_t, mut app) = configured("[keys]\nleader_key = \",\"\n", None);
        app.panels[0].set_sort(Sort {
            key: SortKey::Size,
            reverse: false,
        });
        let marks = highlighted(&mut app, WIDE, 0..3);
        assert_eq!(marks, "[크기↓ · , s x 해제]");
    });
}

/// The rows of the menu stand in the order the cursor is put by.
#[test]
fn the_sort_menu_opens_on_the_order_of_now() {
    for (c, key) in [
        ('n', SortKey::Name),
        ('e', SortKey::Ext),
        ('s', SortKey::Size),
        ('d', SortKey::Time),
    ] {
        let (_t, mut app) = fixture();
        app.panels[0].set_sort(Sort {
            key,
            reverse: false,
        });
        press_mods(&mut app, KeyCode::Char('s'), KeyModifiers::CONTROL);
        let row = app.menu.as_ref().unwrap().menu.cursor;
        let text = menu_items(&app)[row].clone();
        assert!(
            text.contains('✓') && text.contains(&format!("({c},")),
            "{text}"
        );
    }
}

/// Whatever had the first Esc, what is held on of it is not for the filter.
#[test]
fn an_esc_that_closed_a_window_and_is_held_on_leaves_the_filter() {
    use super::job_window::{advance, fake_mono, tick_until};
    let open = |app: &App| !app.calm() || app.tool_window().is_some() || app.leader.is_some();
    let ctrl_s = |app: &mut App| {
        press_mods(app, KeyCode::Char('s'), KeyModifiers::CONTROL);
    };
    type Opens = Box<dyn Fn(&mut App)>;
    let action = |a: Action| -> Opens { Box::new(move |app| app.panel_action(a)) };
    let windows: [(&str, Opens); 10] = [
        ("dialog", action(Action::Mkdir)),
        ("sort menu", Box::new(ctrl_s)),
        ("leader menu", Box::new(|app| keys(app, "\\"))),
        ("its sub-menu", Box::new(|app| keys(app, "\\s"))),
        ("command line", action(Action::CommandLine)),
        ("viewer", action(Action::View)),
        ("help", action(Action::Help)),
        ("properties", action(Action::Properties)),
        ("palette", action(Action::CommandPalette)),
        ("tool window", action(Action::FailureLog)),
    ];
    for (what, opens) in windows {
        let (_t, mut app) = fixture();
        let cfg = tempfile::tempdir().unwrap();
        app.config_dir = Some(cfg.path().to_path_buf());
        app.mono = fake_mono;
        app.ask_guard = Duration::from_millis(400);
        advance(5_000);
        app.panels[0].set_filter("f");
        cursor_to(&mut app, "f.txt");
        opens(&mut app);
        tick_until(&mut app, what, open);
        advance(5_000);
        for (n, after) in [0, 500, 30, 30, 30].into_iter().enumerate() {
            advance(after);
            press(&mut app, KeyCode::Esc);
            assert_eq!(app.panels[0].filter(), Some("f"), "{what}, Esc {n}");
        }
        assert!(!open(&app), "{what} is closed");
        advance(1_000);
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.panels[0].filter(), None, "{what}");
    }
}

/// The path line names no key that is not for the panel, or not yet.
#[test]
fn no_key_is_named_while_the_keys_are_for_something_else() {
    let named = |app: &App| {
        let (filter, sort) = app.clear_keys();
        (filter.is_some(), sort.is_some())
    };
    let (_t, mut app) = fixture();
    let cfg = tempfile::tempdir().unwrap();
    app.config_dir = Some(cfg.path().to_path_buf());
    assert_eq!(named(&app), (false, false), "nothing to clear");
    app.panels[0].set_filter("f");
    assert_eq!(named(&app), (true, true));
    cursor_to(&mut app, "f.txt");
    // a move that is waited for: Esc gives that up
    let (_hold, rx) = std::sync::mpsc::channel();
    let kind = BgKind::LocalGoto {
        panel: 0,
        spot: app.spot(0),
    };
    app.task = Some(BgTask { rx, kind });
    assert_eq!(named(&app), (false, false), "a move is waited for");
    app.task = None;
    assert_eq!(named(&app), (true, true));
    // so it is for what runs beside the queue
    let (_tx, rx) = std::sync::mpsc::channel();
    app.checksum = Some(ChecksumJob {
        row: BesideRow::default(),
        cancel: Arc::new(AtomicBool::new(false)),
        rx,
    });
    assert_eq!(named(&app), (false, true), "a checksum runs");
    app.checksum = None;
    // something over the panels
    app.panel_action(Action::CommandLine);
    assert_eq!(named(&app), (false, false), "the command line");
    press(&mut app, KeyCode::Esc);
    app.panel_action(Action::Mkdir);
    assert_eq!(named(&app), (false, false), "a dialog");
    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::Char('\\'));
    assert_eq!(named(&app), (false, true), "the leader menu");
    press(&mut app, KeyCode::Esc);
    assert_eq!(named(&app), (true, true));
    // the log beside the panels has the keys
    app.panel_action(Action::FollowLog);
    if !app.follow_takes_keys() {
        press(&mut app, KeyCode::Tab);
    }
    assert!(app.follow_takes_keys(), "no focus");
    assert_eq!(named(&app), (false, false), "a log is followed");
    app.follow = None;
    assert_eq!(named(&app), (true, true));
    app.panel_action(Action::FailureLog);
    assert!(app.faillog_takes_keys());
    assert_eq!(named(&app), (false, false), "the failure log");
    app.faillog = None;
    assert_eq!(named(&app), (true, true));
    // the boxes over the panels, which Esc closes first
    app.tell_failure(crate::fail_box::Failure::new("a", "b", Vec::new()));
    assert!(app.fail_box_visible());
    assert_eq!(named(&app), (false, false), "a failure is told");
    app.fail_box.clear();
    assert_eq!(named(&app), (true, true));
    app.refuse_update();
    assert_eq!(named(&app), (false, false), "what the update waits for");
    app.quit_block = Default::default();
    assert_eq!(named(&app), (true, true));
}
