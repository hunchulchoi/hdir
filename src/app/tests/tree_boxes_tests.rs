//! HDIR-432: the favorites and the recent folders beside the directory tree.

use super::job_window::{advance, fake_mono};
use super::*;
use crate::i18n::{Lang, with_lang};
use crate::tree::Part;
use ratatui::crossterm::event::{Event, MouseButton, MouseEvent, MouseEventKind};

/// The tree is open on the fixture's folder, with `bdir` as the favorite and
/// `adir` as the recent folder.
fn open() -> (TempDir, App, PathBuf) {
    let (t, mut app) = fixture();
    let root = app.panels[0].cwd.clone();
    app.favorites = hot(vec![root.join("bdir")]);
    app.go_local_dir(0, root.join("adir"));
    settle(&mut app);
    app.go_local_dir(0, root.clone());
    settle(&mut app);
    tree_inside(&mut app, t.path());
    app.mono = fake_mono;
    alt_f10(&mut app);
    settle_tree(&mut app);
    draw_app(&mut app, 100, 24);
    (t, app, root)
}

fn at(app: &App) -> (Part, PathBuf) {
    let tree = app.tree.as_ref().unwrap();
    (tree.part(), tree.shown())
}

fn note(app: &App) -> &str {
    app.tree_note.as_deref().unwrap_or_default()
}

#[test]
fn tab_and_enter_go_to_a_favorite() {
    let (_t, mut app, root) = open();
    assert_eq!(at(&app), (Part::Tree, root.clone()));
    press(&mut app, KeyCode::Tab);
    assert_eq!(at(&app), (Part::Favorites, root.join("bdir")));
    press(&mut app, KeyCode::Tab);
    assert_eq!(at(&app), (Part::Recent, root.join("adir")));
    press(&mut app, KeyCode::Tab);
    assert_eq!(at(&app), (Part::Tree, root.clone()));
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::Enter);
    settle(&mut app);
    assert!(app.tree.is_none());
    assert_eq!(app.panels[0].cwd, root.join("bdir"));
}

#[test]
fn the_keys_in_the_headings_go_to_their_lists() {
    let (_t, mut app, root) = open();
    press(&mut app, KeyCode::F(12));
    assert_eq!(at(&app), (Part::Recent, root.join("adir")));
    press(&mut app, KeyCode::F(11));
    assert_eq!(at(&app), (Part::Favorites, root.join("bdir")));
    assert!(app.dialog.is_none() && app.menu.is_none(), "no other list");
}

#[test]
fn the_right_arrow_opens_a_favorite_in_the_tree() {
    let (_t, mut app, root) = open();
    fs::create_dir(root.join("bdir").join("inside")).unwrap();
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::Right);
    assert_eq!(at(&app), (Part::Tree, root.join("bdir")));
    settle_tree(&mut app);
    press(&mut app, KeyCode::Down);
    assert_eq!(at(&app), (Part::Tree, root.join("bdir").join("inside")));
}

#[test]
fn without_places_tab_and_their_keys_say_so() {
    with_lang(Lang::Ko, || {
        let (_t, mut app, root) = open();
        app.tree.as_mut().unwrap().set_places(&[], &[]);
        for (key, said) in [
            (KeyCode::Tab, "즐겨찾기도 최근 방문한 폴더도 없음"),
            (KeyCode::F(11), "즐겨찾기가 없음"),
            (KeyCode::F(12), "최근 방문한 폴더가 없음"),
        ] {
            press(&mut app, key);
            assert_eq!(note(&app), said);
            assert_eq!(at(&app), (Part::Tree, root.clone()));
        }
    });
}

#[test]
fn the_last_line_names_the_keys_of_the_list() {
    with_lang(Lang::Ko, || {
        let (_t, mut app, _) = open();
        let last = |app: &mut App, w| draw_app(app, w, 24)[23].trim_end().to_string();
        let in_tree = last(&mut app, 120);
        assert!(in_tree.starts_with(" Tab 즐겨찾기 · ←→"), "{in_tree}");
        assert!(last(&mut app, 80).contains("Tab 즐겨찾기"));
        press(&mut app, KeyCode::Tab);
        assert_eq!(
            last(&mut app, 80),
            " → 트리에서 열기 · Tab 다음 칸 · Enter 이동 · Esc 취소"
        );
    });
}

// ---- the mouse ----

fn send(app: &mut App, kind: MouseEventKind, (column, row): (u16, u16)) {
    app.handle_event(Event::Mouse(MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    }));
    draw_app(app, 100, 24);
}

fn click(app: &mut App, place: (u16, u16)) {
    send(app, MouseEventKind::Down(MouseButton::Left), place);
}

/// The first row of the favorites, of the recent folders, and the top of the
/// tree, 100 columns wide.
const FAVORITE: (u16, u16) = (5, 1);
const RECENT: (u16, u16) = (5, 4);
const TOP: (u16, u16) = (60, 1);

#[test]
fn a_press_goes_to_the_row_in_any_box_and_two_open_it() {
    let (_t, mut app, root) = open();
    advance(600);
    click(&mut app, RECENT);
    assert_eq!(at(&app), (Part::Recent, root.join("adir")));
    click(&mut app, TOP);
    assert_eq!(app.tree.as_ref().unwrap().part(), Part::Tree);
    assert_eq!(at(&app).1.parent(), None, "the root");
    // on the same line of the screen, but not the same row
    click(&mut app, FAVORITE);
    assert_eq!(at(&app), (Part::Favorites, root.join("bdir")));
    click(&mut app, FAVORITE);
    assert!(app.tree.is_none(), "the second press is Enter");
    settle(&mut app);
    assert_eq!(app.panels[0].cwd, root.join("bdir"));
}

#[test]
fn the_wheel_turns_the_box_it_is_over() {
    let (_t, mut app, root) = open();
    advance(600);
    send(&mut app, MouseEventKind::ScrollDown, FAVORITE);
    // (one row down from the only favorite)
    assert_eq!(at(&app), (Part::Recent, root.join("adir")));
    send(&mut app, MouseEventKind::ScrollUp, TOP);
    assert_eq!(app.tree.as_ref().unwrap().part(), Part::Tree);
}

#[test]
fn a_press_during_a_search_changes_nothing() {
    for w in [100, 60] {
        let (_t, mut app, _) = open();
        press(&mut app, KeyCode::Char('/'));
        press(&mut app, KeyCode::Char('d'));
        draw_app(&mut app, w, 24);
        advance(600);
        let before = at(&app);
        for row in 1..20 {
            let kind = MouseEventKind::Down(MouseButton::Left);
            app.handle_event(Event::Mouse(MouseEvent {
                kind,
                column: 5,
                row,
                modifiers: KeyModifiers::NONE,
            }));
            assert!(app.tree.as_ref().unwrap().search_active());
            assert_eq!(at(&app), before, "{w} {row}");
        }
    }
}

#[test]
fn a_press_meant_for_the_tree_does_not_reach_a_window_that_has_just_come() {
    let (_t, mut app, _) = open();
    advance(600);
    let before = at(&app);
    // (it is there, but not in the picture yet)
    app.jobwin.open = Some(1);
    let kind = MouseEventKind::Down(MouseButton::Left);
    for _ in 0..2 {
        app.handle_event(Event::Mouse(MouseEvent {
            kind,
            column: FAVORITE.0,
            row: FAVORITE.1,
            modifiers: KeyModifiers::NONE,
        }));
    }
    assert_eq!(at(&app), before);
    assert!(app.jobwin.is_open());
}
