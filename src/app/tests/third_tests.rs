//! HDIR-246: the info column (preview and commands) on wide terminals.

use super::*;
use crate::config::ThirdColumn;
use crate::i18n::{Lang, with_lang};
use crate::third::Place;

fn app_with_files() -> (TempDir, App) {
    let (t, mut app) = fixture();
    fs::write(t.path().join("note.txt"), "hello third\n둘째 줄\n").unwrap();
    fs::write(t.path().join("pack.zip"), "not really a zip").unwrap();
    app.preview_debounce = Duration::ZERO;
    app.panels[0].reload();
    (t, app)
}

/// Does the screen of `w` columns show the info column's commands box?
fn shows_column(app: &mut App, w: u16) -> bool {
    draw_text(app, w, 30)
        .lines()
        .any(|l| l.replace(' ', "").contains("┌명령"))
}

#[test]
fn the_column_shows_from_the_threshold_and_not_below_it() {
    let (_t, mut app) = app_with_files();
    assert!(!shows_column(&mut app, 179));
    assert!(shows_column(&mut app, 180));
    assert!(shows_column(&mut app, 200));
    assert!(!shows_column(&mut app, 100), "narrow again: gone");
}

#[test]
fn the_config_decides_auto_true_and_false() {
    let (_t, mut app) = app_with_files();
    app.settings.ui.third_column = ThirdColumn::Off;
    assert!(!shows_column(&mut app, 220), "false: never");
    app.settings.ui.third_column = ThirdColumn::On;
    assert!(shows_column(&mut app, 130), "true ignores the threshold");
    assert!(!shows_column(&mut app, 110), "but keeps a floor");
    app.settings.ui.third_column = ThirdColumn::Auto;
    app.settings.ui.third_column_min_width = 140;
    assert!(shows_column(&mut app, 140));
    assert!(!shows_column(&mut app, 139));
}

#[test]
fn ui_settings_come_from_the_config_file() {
    let (_t, app) = configured(
        "[ui]\nthird_column = false\nthird_column_min_width = 150\n",
        None,
    );
    assert_eq!(app.settings.ui.third_column, ThirdColumn::Off);
    assert_eq!(app.settings.ui.third_column_min_width, 150);
}

#[test]
fn the_toggle_action_switches_the_column_for_the_session() {
    let (_t, mut app) = app_with_files();
    assert!(shows_column(&mut app, 200));
    app.panel_action(Action::ThirdColumn);
    assert!(!shows_column(&mut app, 200), "off");
    app.panel_action(Action::ThirdColumn);
    assert!(shows_column(&mut app, 200), "on again");
    // on a window under the threshold the toggle brings it in (as `true`)
    app.third_override = None;
    assert!(!shows_column(&mut app, 150));
    app.panel_action(Action::ThirdColumn);
    assert!(shows_column(&mut app, 150));
}

#[test]
fn the_toggle_says_what_it_did_and_when_the_window_is_too_narrow() {
    let (_t, mut app) = app_with_files();
    with_lang(Lang::En, || {
        draw_text(&mut app, 200, 30);
        app.panel_action(Action::ThirdColumn);
        assert_eq!(app.status.as_deref(), Some("Info column off"));
        app.panel_action(Action::ThirdColumn);
        assert_eq!(app.status.as_deref(), Some("Info column on"));
        draw_text(&mut app, 100, 30);
        app.third_override = Some(false);
        app.panel_action(Action::ThirdColumn);
        let said = app.status.clone().unwrap();
        assert!(said.contains("on") && said.contains("hidden"), "{said}");
        // wide enough but a window covers the panels: not drawn either
        draw_text(&mut app, 200, 30);
        app.third_override = Some(false);
        app.toggle_monitor();
        press(&mut app, KeyCode::Char('f'));
        app.panel_action(Action::ThirdColumn);
        let said = app.status.clone().unwrap();
        assert!(said.contains("hidden"), "{said}");
    });
}

#[test]
fn the_leader_menu_v_t_toggles_it() {
    let (_t, mut app) = app_with_files();
    draw_text(&mut app, 200, 30);
    for c in ['\\', 'v', 't'] {
        press(&mut app, KeyCode::Char(c));
    }
    assert_eq!(app.third_override, Some(false));
}

#[test]
fn a_full_screen_view_hides_the_column() {
    let (_t, mut app) = app_with_files();
    assert!(shows_column(&mut app, 200));
    open_view(&mut app, "note.txt");
    assert!(app.viewer.is_some());
    let text = draw_text(&mut app, 200, 30).replace(' ', "");
    assert!(!text.contains("명령"), "viewer: {text}");
    press(&mut app, KeyCode::Esc);
    assert!(app.viewer.is_none());
    assert!(shows_column(&mut app, 200), "and it comes back");
    app.open_tree();
    assert!(app.tree.is_some());
    assert!(
        !draw_text(&mut app, 200, 30)
            .replace(' ', "")
            .contains("미리보기")
    );
}

#[test]
fn a_side_pane_over_a_panel_hides_the_column() {
    let (_t, mut app) = app_with_files();
    assert!(shows_column(&mut app, 200));
    app.toggle_monitor();
    assert!(app.monitor.is_some());
    assert!(!shows_column(&mut app, 200));
}

#[test]
fn dev_mode_has_no_column() {
    let (_t, mut app) = app_with_files();
    app.mode = Mode::Dev;
    assert!(!shows_column(&mut app, 200));
}

#[test]
fn the_cursor_text_file_is_previewed_through_the_worker() {
    let (_t, mut app) = app_with_files();
    cursor_to(&mut app, "note.txt");
    draw_text(&mut app, 200, 30);
    app.tick();
    assert!(app.preview_pending(), "read on a worker, not inline");
    settle_preview(&mut app);
    let text = draw_text(&mut app, 200, 30).replace(' ', "");
    assert!(text.contains("미리보기:note.txt"), "{text}");
    assert!(
        text.contains("hellothird") && text.contains("둘째줄"),
        "{text}"
    );
}

#[test]
fn the_cursor_folder_is_summed_up() {
    let (_t, mut app) = app_with_files();
    cursor_to(&mut app, "adir");
    draw_text(&mut app, 200, 30);
    settle_preview(&mut app);
    let text = draw_text(&mut app, 200, 30).replace(' ', "");
    assert!(text.contains("폴더0개,파일1개"), "{text}");
}

#[test]
fn nothing_is_read_while_the_column_is_off() {
    let (_t, mut app) = app_with_files();
    cursor_to(&mut app, "note.txt");
    draw_text(&mut app, 120, 30);
    app.tick();
    assert!(!app.preview_pending());
    assert!(app.preview_shown().is_none());
}

#[test]
fn with_quick_view_the_preview_is_not_shown_twice() {
    let (_t, mut app) = app_with_files();
    cursor_to(&mut app, "note.txt");
    draw_text(&mut app, 200, 30);
    press_mods(&mut app, KeyCode::Char('q'), KeyModifiers::CONTROL);
    settle_preview(&mut app);
    let text = draw_text(&mut app, 200, 30).replace(' ', "");
    assert_eq!(text.matches("hellothird").count(), 1, "{text}");
    assert_eq!(text.matches("미리보기:").count(), 1, "{text}");
    assert!(text.contains("명령"), "the commands stay");
}

#[test]
fn the_commands_follow_the_selection_and_the_archive_under_the_cursor() {
    let (_t, mut app) = app_with_files();
    cursor_to(&mut app, "note.txt");
    let st = app.third_situation();
    assert_eq!((st.selected, st.place), (0, Place::Plain));
    press(&mut app, KeyCode::Insert);
    let st = app.third_situation();
    assert!(st.selected >= 1, "{st:?}");
    cursor_to(&mut app, "pack.zip");
    assert_eq!(app.third_situation().place, Place::OnArchive);
    cursor_to(&mut app, "adir");
    assert_eq!(app.third_situation().place, Place::Plain);
    let rows = with_lang(Lang::En, || app.third_commands());
    assert!(
        rows.iter().any(|(_, l)| l.contains("Invert selection")),
        "{rows:?}"
    );
}

#[test]
fn the_commands_are_drawn_in_the_column() {
    let (_t, mut app) = app_with_files();
    cursor_to(&mut app, "pack.zip");
    let text = draw_text(&mut app, 200, 40).replace(' ', "");
    assert!(text.contains("압축파일열기"), "{text}");
    assert!(text.contains("\\m"), "the leader rows: {text}");
}

#[test]
fn clicks_map_to_the_panels_with_the_column_on() {
    let (_t, mut app) = app_with_files();
    draw_text(&mut app, 200, 30);
    let w = app.third_width_now();
    assert!(w > 0);
    let area = ratatui::layout::Rect::new(0, 0, 200, 30);
    let y = ui::classic_areas_with(area, w).body.y;
    assert_eq!(ui::panel_at(area, w, 140, y), Some(1));
    assert_eq!(ui::panel_at(area, w, 200 - w, y), None);
}

#[test]
fn refused_actions_follow_the_archive_and_list_rules() {
    // (archive here, archive other) / (list here, list other)
    let none = (false, false);
    assert!(!third_refused(Action::Pack, none, none));
    assert!(third_refused(Action::Pack, (true, false), none), "archive");
    assert!(third_refused(Action::Undo, (true, false), none));
    assert!(third_refused(Action::Mkdir, none, (true, false)), "list");
    // a new file needs a real folder that may change: not in either
    assert!(
        third_refused(Action::NewFile, (true, false), none),
        "archive"
    );
    assert!(third_refused(Action::NewFile, none, (true, false)), "list");
    assert!(!third_refused(
        Action::NewFile,
        (false, true),
        (false, true)
    ));
    assert!(!third_refused(Action::NewFile, none, none));
    assert!(!third_refused(Action::Copy, none, none));
    assert!(!third_refused(Action::Monitor, (true, false), none));
    // every action archive_block refuses is refused, none other (by archive)
    for a in [
        Action::Rename,
        Action::Delete,
        Action::Move,
        Action::FindFiles,
    ] {
        assert_eq!(
            third_refused(a, (true, false), none),
            archive_block(a, true, false).is_some(),
            "{a:?}"
        );
    }
}

#[test]
fn the_situation_knows_the_parent_entry_and_a_local_other_panel() {
    let (_t, mut app) = app_with_files();
    app.active_panel_mut().cursor = 0;
    assert_eq!(app.active_panel().current().unwrap().name, "..");
    assert!(app.third_situation().on_parent);
    assert!(app.third_situation().other_local);
    cursor_to(&mut app, "note.txt");
    assert!(!app.third_situation().on_parent);
}

#[test]
fn the_column_leaves_out_what_the_parent_entry_cannot_do() {
    let (_t, mut app) = app_with_files();
    app.active_panel_mut().cursor = 0;
    let rows = with_lang(Lang::En, || app.third_commands());
    assert!(
        !rows.iter().any(|(k, _)| k == "F5" || k == "F8"),
        "{rows:?}"
    );
}

#[test]
fn the_column_is_byte_for_byte_the_old_screen_when_it_is_off() {
    fn noon() -> std::time::SystemTime {
        std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000)
    }
    let (t, _) = app_with_files();
    let mut auto = App::new(t.path().to_path_buf(), t.path().to_path_buf());
    let mut off = App::new(t.path().to_path_buf(), t.path().to_path_buf());
    off.settings.ui.third_column = ThirdColumn::Off;
    for app in [&mut auto, &mut off] {
        app.clock = noon;
    }
    let draw = |app: &mut App, w: u16| {
        let mut term = Terminal::new(TestBackend::new(w, 40)).unwrap();
        term.draw(|f| app.draw(f)).unwrap();
        term.backend().buffer().clone()
    };
    // under the threshold `auto` is the same screen as `false`, cell by cell
    for w in [179, 120, 80] {
        assert_eq!(draw(&mut auto, w), draw(&mut off, w), "{w}");
    }
    // and over it they differ
    assert_ne!(draw(&mut auto, 200), draw(&mut off, 200));
}
