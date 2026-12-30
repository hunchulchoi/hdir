//! HDIR-537: leaving a server panel by a menu, a name or `exit`.

use super::why_not::server;
use super::*;
use crate::i18n::{Lang, with_lang};

/// The left panel on a server, the right one in a folder of this computer.
fn on_server(alive: bool) -> (TempDir, App) {
    let (t, mut app) = fixture();
    app.home_dir = Some(t.path().join("bdir"));
    app.local_cwds[0] = Some(t.path().join("adir"));
    server(&mut app, 0, alive);
    (t, app)
}

fn is_in(app: &App, side: usize, dir: &Path) -> bool {
    let p = &app.panels[side];
    matches!(p.location, Location::Local) && crate::platform::same_dir(&p.cwd, dir)
}

fn typed(app: &mut App, line: &str) {
    press(app, KeyCode::Char(':'));
    type_text(app, line);
    press(app, KeyCode::Enter);
}

/// What a line of the open menu does to the panel.
fn choose(app: &mut App, line: &str) {
    let items = &app.menu.as_ref().expect("a menu").menu.items;
    let at = items.iter().position(|i| i.contains(line));
    let at = at.unwrap_or_else(|| panic!("no {line} in {items:?}"));
    press(app, KeyCode::Home);
    while app.menu.as_ref().unwrap().menu.cursor != at {
        press(app, KeyCode::Down);
    }
    press(app, KeyCode::Enter);
}

#[test]
fn leaving_goes_back_to_the_folder_the_panel_showed_before() {
    for alive in [true, false] {
        let (t, mut app) = on_server(alive);
        let other = app.panels[1].cwd.clone();
        assert_eq!(app.why_not(Context::Panel, Action::LeaveServer), None);
        app.panel_action(Action::LeaveServer);
        settle(&mut app);
        assert!(is_in(&app, 0, &t.path().join("adir")), "alive: {alive}");
        assert!(is_in(&app, 1, &other), "the other panel stays");
    }
}

#[test]
fn a_panel_that_was_never_local_goes_home() {
    let (t, mut app) = on_server(true);
    app.local_cwds[0] = None;
    app.panel_action(Action::LeaveServer);
    settle(&mut app);
    assert!(is_in(&app, 0, &t.path().join("bdir")));
}

#[test]
fn the_right_panel_leaves_too_and_the_left_one_stays_on_its_server() {
    let (t, mut app) = on_server(true);
    server(&mut app, 1, true);
    app.local_cwds[1] = Some(t.path().join("bdir"));
    app.active = 1;
    app.panel_action(Action::LeaveServer);
    settle(&mut app);
    assert!(is_in(&app, 1, &t.path().join("bdir")));
    assert!(app.panels[0].location.is_remote());
}

#[test]
fn it_is_in_the_leader_menu_the_f9_menu_and_the_file_menu() {
    type Way = fn(&mut App);
    let ways: [(&str, Way); 3] = [
        ("leader", |app| {
            type_text(app, "\\Rx");
        }),
        ("F9", |app| {
            press(app, KeyCode::F(9));
            choose(app, "서버에서 나오기");
        }),
        ("file menu", |app| {
            press(app, KeyCode::Char('|'));
            choose(app, "서버에서 나오기");
        }),
    ];
    for (name, way) in ways {
        with_lang(Lang::Ko, || {
            let (t, mut app) = on_server(true);
            way(&mut app);
            settle(&mut app);
            assert!(is_in(&app, 0, &t.path().join("adir")), "{name}");
        });
    }
}

/// The file menu has it on every row, as a panel in the top folder of a server
/// has no `..` row; not in the menu for several selected files.
#[test]
fn the_file_menu_has_it_on_a_server_only() {
    with_lang(Lang::En, || {
        let has = |app: &mut App| {
            press(app, KeyCode::Char('|'));
            let items = app.menu.take().expect("a menu").menu.items;
            items
                .iter()
                .filter(|i| i.contains("Leave the server"))
                .count()
        };
        for name in ["..", "adir", "f.txt"] {
            let (_t, mut app) = on_server(true);
            cursor_to(&mut app, name);
            assert_eq!(has(&mut app), 1, "{name}");
            app.active = 1;
            cursor_to(&mut app, name);
            assert_eq!(has(&mut app), 0, "{name}, local");
        }
        let (_t, mut app) = on_server(true);
        for name in ["adir", "f.txt"] {
            app.panels[0].selected.insert(name.into());
        }
        assert_eq!(has(&mut app), 0, "it is for what is selected");
    });
}

#[test]
fn on_this_computer_it_says_why_not() {
    for (lang, want) in [
        (Lang::Ko, "서버 패널에서만"),
        (Lang::En, "Only on a server panel"),
    ] {
        with_lang(lang, || {
            let (_t, mut app) = fixture();
            let here = app.panels[0].cwd.clone();
            app.panel_action(Action::LeaveServer);
            let said = app.status.clone().unwrap_or_default();
            assert!(said.contains(want), "{said}");
            assert!(is_in(&app, 0, &here));
        });
    }
}

#[test]
fn exit_and_logout_on_the_command_line_leave_the_server() {
    for alive in [true, false] {
        for line in ["exit", "logout", " exit ", ":exit"] {
            let (t, mut app) = on_server(alive);
            typed(&mut app, line);
            settle(&mut app);
            assert!(is_in(&app, 0, &t.path().join("adir")), "{line}, {alive}");
            assert!(!app.has_pending_shell(), "{line}");
        }
    }
}

/// `exit` of this computer's shell, and a line that only begins like it, are
/// for the shell as before.
#[test]
fn other_lines_go_to_the_shell() {
    let (_t, mut app) = fixture();
    typed(&mut app, "exit");
    assert!(app.has_pending_shell());
    for line in ["exit 1", "exiting", "logout; ls"] {
        let (_t, mut app) = on_server(true);
        typed(&mut app, line);
        assert!(app.has_pending_shell(), "{line}");
        assert!(app.panels[0].location.is_remote(), "{line}");
    }
}

/// Backspace at the top of a server is where one looks for the way out.
#[test]
fn the_top_folder_of_a_server_names_the_way_out() {
    with_lang(Lang::Ko, || {
        let (_t, mut app) = on_server(true);
        app.panels[0].cwd = PathBuf::from("/");
        let why = app.why_not(Context::Panel, Action::Parent).unwrap();
        assert!(
            why.contains("맨 위 폴더") && why.contains("나오기"),
            "{why}"
        );
        assert!(why.contains("\\ R x"), "{why}");
        // on this computer there is nothing to leave
        app.active = 1;
        app.panels[1].cwd = PathBuf::from("/");
        let why = app.why_not(Context::Panel, Action::Parent).unwrap();
        assert!(!why.contains("나오기"), "{why}");
    });
}
