//! HDIR-461: `f` shows the preview on the whole screen.

use super::*;
use crate::i18n::{Lang, with_lang};
use ratatui::crossterm::event::{Event, MouseButton, MouseEvent, MouseEventKind};

const CTRL: KeyModifiers = KeyModifiers::CONTROL;
const SHIFT: KeyModifiers = KeyModifiers::SHIFT;
const NAMED: &str = "my 'q' 파일.txt";

/// Layout: .., adir, bdir, f.txt, my 'q' 파일.txt, with a fake reader.
fn previewing() -> (TempDir, App, Log2) {
    let (t, mut app) = fixture();
    fs::write(t.path().join(NAMED), "x").unwrap();
    app.active_panel_mut().reload();
    app.preview_debounce = Duration::ZERO;
    let log = counting_runner(&mut app);
    cursor_to(&mut app, "f.txt");
    (t, app, log)
}

/// Quick View on at 100 columns, with its answer in.
fn quick() -> (TempDir, App) {
    let (t, mut app, _log) = previewing();
    screen(&mut app, 100, 30);
    press_mods(&mut app, KeyCode::Char('q'), CTRL);
    settle_preview(&mut app);
    (t, app)
}

fn screen(app: &mut App, w: u16, h: u16) -> String {
    draw_text(app, w, h)
}

fn f(app: &mut App) {
    press(app, KeyCode::Char('f'));
    settle_preview(app);
}

/// The preview is all there is: its box starts at the top left corner and
/// ends at the top right one.
fn is_full_at(app: &mut App, w: u16, h: u16) -> bool {
    let text = screen(app, w, h);
    let top = text.lines().next().unwrap().trim_end();
    // (a panel's screen begins with the key bar or the header)
    top.starts_with('┌') && top.ends_with('┐')
}

fn has_panels(text: &str) -> bool {
    text.contains("adir")
}

fn is_full(app: &mut App) -> bool {
    is_full_at(app, 100, 30)
}

fn full() -> (TempDir, App) {
    let (t, mut app) = quick();
    f(&mut app);
    assert!(is_full(&mut app), "{}", screen(&mut app, 100, 30));
    (t, app)
}

fn title(app: &mut App, w: u16, h: u16) -> String {
    let text = screen(app, w, h);
    text.lines().next().unwrap().to_string()
}

#[test]
fn f_gives_quick_view_the_whole_screen_and_names_the_place() {
    let (_t, mut app) = quick();
    f(&mut app);
    assert!(is_full(&mut app), "{}", screen(&mut app, 100, 30));
    let top = with_lang(Lang::Ko, || title(&mut app, 100, 30));
    assert!(top.contains(" 미리보기: f.txt (3/4) "), "{top}");
    let top = with_lang(Lang::En, || title(&mut app, 100, 30));
    assert!(top.contains(" Preview: f.txt (3/4) "), "{top}");
    // the content starts at the left edge
    let text = screen(&mut app, 100, 30);
    let row = text.lines().nth(1).unwrap();
    assert!(row.starts_with("│content of f.txt"), "{row}");
    for (lang, want) in [(Lang::Ko, "f/Esc: 돌아가기"), (Lang::En, "f/Esc: back")] {
        let text = with_lang(lang, || screen(&mut app, 100, 30));
        let last = text.lines().last().unwrap().replace(' ', "");
        assert!(last.contains(&want.replace(' ', "")), "{last}");
    }
}

#[test]
fn f_again_and_esc_give_the_screen_from_before_back() {
    for back in [KeyCode::Char('f'), KeyCode::Esc] {
        let (_t, mut app) = quick();
        // the screens compared below show the time: no minute may pass
        app.clock = || std::time::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        // (the message of Quick View would have gone with any command)
        app.status = None;
        let before = screen(&mut app, 100, 30);
        f(&mut app);
        assert!(is_full(&mut app));
        press(&mut app, back);
        settle_preview(&mut app);
        assert!(app.quick_view, "{back:?}");
        assert_eq!(screen(&mut app, 100, 30), before, "{back:?}");
    }
}

#[test]
fn a_narrow_window_that_hides_quick_view_shows_it_full() {
    let (_t, mut app) = quick();
    let narrow = screen(&mut app, 50, 20);
    assert!(!narrow.contains("content of"), "{narrow}");
    f(&mut app);
    assert!(is_full_at(&mut app, 50, 20));
    let text = screen(&mut app, 50, 20);
    assert!(text.contains("content of f.txt"), "{text}");
    press(&mut app, KeyCode::Esc);
    let back = screen(&mut app, 50, 20);
    assert!(has_panels(&back) && !back.contains("content of"), "{back}");
}

#[test]
fn the_dev_preview_goes_full_in_both_sizes() {
    for (w, h) in [(100, 30), (50, 20)] {
        let (_t, mut app, _log) = previewing();
        app.set_mode(Mode::Dev);
        screen(&mut app, w, h);
        settle_preview(&mut app);
        f(&mut app);
        assert!(is_full_at(&mut app, w, h), "{}", screen(&mut app, w, h));
        assert!(screen(&mut app, w, h).contains("content of f.txt"));
        press(&mut app, KeyCode::Char('f'));
        assert!(has_panels(&screen(&mut app, w, h)));
    }
}

fn info_column() -> (TempDir, App) {
    let (t, mut app) = configured("[ui]\nthird_column = true\n", None);
    app.preview_debounce = Duration::ZERO;
    counting_runner(&mut app);
    cursor_to(&mut app, "f.txt");
    screen(&mut app, 160, 30);
    settle_preview(&mut app);
    (t, app)
}

#[test]
fn the_preview_of_the_info_column_goes_full() {
    let (_t, mut app) = info_column();
    f(&mut app);
    assert!(is_full_at(&mut app, 160, 30));
    assert!(screen(&mut app, 160, 30).contains("content of f.txt"));
}

#[test]
fn a_full_view_whose_preview_goes_is_left_for_good() {
    let (_t, mut app) = info_column();
    f(&mut app);
    assert!(is_full_at(&mut app, 160, 30));
    // too narrow for the info column: there is no preview any more
    assert!(has_panels(&screen(&mut app, 100, 30)));
    assert!(has_panels(&screen(&mut app, 160, 30)));
}

#[test]
fn without_a_preview_f_says_why_and_changes_nothing() {
    for (lang, want) in [
        (Lang::Ko, "미리보기가 꺼져 있음 (Ctrl+Q로 켬)"),
        (Lang::En, "No preview is shown (Ctrl+Q turns it on)"),
    ] {
        let (_t, mut app, log) = previewing();
        with_lang(lang, || {
            screen(&mut app, 100, 30);
            press(&mut app, KeyCode::Char('f'));
            app.tick();
            assert_eq!(app.status.as_deref(), Some(want));
            assert!(has_panels(&screen(&mut app, 100, 30)));
        });
        assert!(!app.quick_view);
        assert!(log.lock().unwrap().is_empty(), "nothing was read");
    }
}

#[test]
fn the_reason_names_the_key_that_is_bound() {
    let (_t, mut app) = configured("[keys.bind]\nquick_view = [\"Ctrl+W\"]\n", None);
    screen(&mut app, 100, 30);
    with_lang(Lang::En, || press(&mut app, KeyCode::Char('f')));
    assert_eq!(
        app.status.as_deref(),
        Some("No preview is shown (Ctrl+W turns it on)")
    );
}

#[test]
fn a_log_in_the_place_of_quick_view_is_the_reason_not_the_setting() {
    for (lang, want) in [
        (
            Lang::Ko,
            "로그·셸·도구 창이 미리보기 자리를 쓰는 중 (닫으면 보임)",
        ),
        (
            Lang::En,
            "A log, shell or tool window has the place of the preview (close it first)",
        ),
    ] {
        let (_t, mut app) = quick();
        press_mods(&mut app, KeyCode::F(3), SHIFT);
        assert!(app.follow.is_some(), "{:?}", app.status);
        // the keys are the files' again
        app.follow.as_mut().unwrap().focused = false;
        assert!(app.quick_view);
        with_lang(lang, || f(&mut app));
        assert_eq!(app.status.as_deref(), Some(want));
        assert!(!is_full(&mut app));
    }
}

#[test]
fn a_name_that_turns_the_text_around_is_shown_harmless_in_the_title() {
    let (t, mut app, _log) = previewing();
    fs::write(t.path().join("a\u{202e}gpj.exe"), "x").unwrap();
    app.active_panel_mut().reload();
    cursor_to(&mut app, "a\u{202e}gpj.exe");
    screen(&mut app, 100, 30);
    press_mods(&mut app, KeyCode::Char('q'), CTRL);
    f(&mut app);
    assert!(is_full(&mut app));
    let top = title(&mut app, 100, 30);
    assert!(top.contains("a?gpj.exe ("), "{top:?}");
    assert!(!top.contains('\u{202e}'), "{top:?}");
}

#[test]
fn movement_keys_move_the_cursor_and_the_preview_follows() {
    let (_t, mut app) = full();
    for (key, name) in [
        (KeyCode::Down, NAMED),
        (KeyCode::Up, "f.txt"),
        (KeyCode::End, NAMED),
        (KeyCode::PageUp, ".."),
        (KeyCode::PageDown, NAMED),
        (KeyCode::Home, "f.txt"),
        (KeyCode::Home, ".."),
    ] {
        press(&mut app, key);
        settle_preview(&mut app);
        assert!(is_full(&mut app), "{key:?}");
        assert_eq!(name_at(&app, 0), name, "{key:?}");
        let text = screen(&mut app, 100, 30);
        if name != ".." {
            // (a wide character takes two cells)
            let flat = text.replace(' ', "");
            let want = format!("contentof{}", name.replace(' ', ""));
            assert!(flat.contains(&want), "{key:?}: {text}");
        }
    }
}

#[test]
fn the_vim_movement_letters_work_in_the_full_view() {
    let (_t, mut app) = configured("[keys]\npreset = \"vim\"\n", None);
    counting_runner(&mut app);
    app.preview_debounce = Duration::ZERO;
    cursor_to(&mut app, "bdir");
    screen(&mut app, 100, 30);
    press_mods(&mut app, KeyCode::Char('q'), CTRL);
    f(&mut app);
    assert!(is_full(&mut app));
    for (c, name) in [('j', "f.txt"), ('k', "bdir"), ('G', "f.txt"), ('g', "..")] {
        press(&mut app, KeyCode::Char(c));
        assert!(is_full(&mut app), "{c}");
        assert_eq!(name_at(&app, 0), name, "{c}");
    }
}

#[test]
fn the_viewer_help_menu_and_palette_come_back_to_the_full_view() {
    let (_t, mut app) = full();
    press(&mut app, KeyCode::F(3));
    assert!(app.viewer.is_some());
    settle_view(&mut app);
    press(&mut app, KeyCode::Esc);
    assert!(app.viewer.is_none() && is_full(&mut app), "viewer");

    press(&mut app, KeyCode::F(1));
    assert!(app.screen.is_some());
    press(&mut app, KeyCode::Esc);
    assert!(app.screen.is_none() && is_full(&mut app), "help");

    press(&mut app, KeyCode::Char('\\'));
    assert!(app.leader.is_some());
    press(&mut app, KeyCode::Esc);
    assert!(app.leader.is_none() && is_full(&mut app), "menu");

    press_mods(&mut app, KeyCode::Char('e'), CTRL);
    assert!(app.palette.is_some());
    press(&mut app, KeyCode::Esc);
    assert!(app.palette.is_none() && is_full(&mut app), "palette");
}

#[test]
fn a_settings_reload_keeps_the_full_view() {
    let cfg = config_with("");
    let (_t, mut app, _log) = previewing();
    app.configure(Some(cfg.path().to_path_buf()), None);
    screen(&mut app, 100, 30);
    press_mods(&mut app, KeyCode::Char('q'), CTRL);
    f(&mut app);
    app.reload_config();
    settle_task(&mut app);
    assert!(is_full(&mut app));
}

#[test]
fn a_panel_reload_keeps_the_full_view() {
    let (t, mut app) = full();
    fs::remove_file(t.path().join("f.txt")).unwrap();
    app.reload_panel(0, None);
    settle(&mut app);
    settle_preview(&mut app);
    assert!(is_full(&mut app));
}

#[test]
fn any_other_command_goes_back_first_and_is_then_done() {
    type Check = fn(&App) -> bool;
    let cases: [(&str, KeyCode, KeyModifiers, &str, Check); 7] = [
        ("delete", KeyCode::F(8), KeyModifiers::NONE, "f.txt", |a| {
            a.dialog.is_some()
        }),
        ("delete for good", KeyCode::F(8), SHIFT, "f.txt", |a| {
            a.dialog.is_some()
        }),
        (
            "select",
            KeyCode::Char(' '),
            KeyModifiers::NONE,
            "f.txt",
            |a| a.active_panel().selected.len() == 1,
        ),
        ("rename", KeyCode::F(2), KeyModifiers::NONE, "f.txt", |a| {
            a.dialog.is_some()
        }),
        // (the quick view stands where the files would go)
        ("copy", KeyCode::F(5), KeyModifiers::NONE, "f.txt", |a| {
            let said = a.status.as_deref().unwrap_or_default();
            a.dialog.is_none() && said.contains("빠른 보기 닫고")
        }),
        // (a folder: nothing is started by a program)
        ("open", KeyCode::Enter, KeyModifiers::NONE, "adir", |a| {
            a.active_panel().cwd.ends_with("adir") || a.active_panel().loading.is_some()
        }),
        (
            "switch panel",
            KeyCode::Tab,
            KeyModifiers::NONE,
            "f.txt",
            |a| a.active == 1,
        ),
    ];
    for (what, code, mods, on, done) in cases {
        let (_t, mut app) = quick();
        cursor_to(&mut app, on);
        f(&mut app);
        assert!(is_full(&mut app), "{what}");
        press_mods(&mut app, code, mods);
        assert!(done(&app), "{what}: {:?}", app.status);
        settle(&mut app);
        assert!(!is_full(&mut app), "{what}");
    }
}

#[test]
fn the_keys_of_a_log_beside_the_files_go_back_first_too() {
    for code in [KeyCode::Tab, KeyCode::Right] {
        let (_t, mut app, _log) = previewing();
        app.set_mode(Mode::Dev);
        screen(&mut app, 100, 30);
        press_mods(&mut app, KeyCode::F(3), SHIFT);
        assert!(app.follow.is_some(), "{:?}", app.status);
        // the keys are the files' again
        app.follow.as_mut().unwrap().focused = false;
        f(&mut app);
        assert!(is_full(&mut app), "{:?}", app.status);
        press(&mut app, code);
        assert!(!is_full(&mut app), "{code:?}");
        assert!(app.follow.as_ref().unwrap().focused, "{code:?}");
    }
}

#[test]
fn edit_leaves_the_full_view() {
    let (_t, mut app) = quick();
    // (a folder: no editor is started)
    cursor_to(&mut app, "adir");
    f(&mut app);
    assert!(is_full(&mut app));
    press(&mut app, KeyCode::F(4));
    assert!(!is_full(&mut app));
}

#[test]
fn the_question_of_delete_names_the_entry() {
    let (_t, mut app) = full();
    press(&mut app, KeyCode::F(8));
    assert!(app.dialog.is_some());
    let text = screen(&mut app, 100, 30);
    assert!(text.contains("f.txt") && has_panels(&text), "{text}");
}

#[test]
fn a_command_of_the_leader_menu_or_the_palette_goes_back_first() {
    for keys in ["ea", "sn", "sr"] {
        let (_t, mut app) = full();
        press(&mut app, KeyCode::Char('\\'));
        for c in keys.chars() {
            press(&mut app, KeyCode::Char(c));
        }
        assert!(app.leader.is_none(), "{keys}");
        assert!(!is_full(&mut app), "{keys}");
    }
    let (_t, mut app) = full();
    app.run_from_palette(Action::SelectAll);
    assert!(!is_full(&mut app));
    assert_eq!(app.active_panel().selected.len(), 4);
}

#[test]
fn the_leader_menu_and_the_palette_turn_the_full_view_on() {
    let (_t, mut app) = quick();
    for c in ['\\', 'z', 'f'] {
        press(&mut app, KeyCode::Char(c));
    }
    assert!(is_full(&mut app), "{:?}", app.status);
    let (_t, mut app) = quick();
    let row = crate::palette::Palette::open_for(&app.settings.keymap, false, true, &[])
        .actions()
        .into_iter()
        .find(|a| crate::screen::action_label(*a).contains("전체 화면"))
        .expect("offered in the palette");
    app.run_from_palette(row);
    assert!(is_full(&mut app));
}

#[test]
fn quick_view_off_ends_the_full_view() {
    let (_t, mut app) = full();
    press_mods(&mut app, KeyCode::Char('q'), CTRL);
    assert!(!app.quick_view && !is_full(&mut app));
    // and it does not come back by itself
    press_mods(&mut app, KeyCode::Char('q'), CTRL);
    assert!(!is_full(&mut app));
}

#[test]
fn a_question_over_the_full_view_closes_before_it() {
    let (_t, mut app) = full();
    app.open_trash();
    assert!(app.dialog.is_some());
    press(&mut app, KeyCode::Esc);
    assert!(app.dialog.is_none() && is_full(&mut app));
    press(&mut app, KeyCode::Esc);
    assert!(!is_full(&mut app));
}

#[test]
fn a_held_esc_or_f_does_nothing_more() {
    let (_t, mut app) = full();
    press(&mut app, KeyCode::Esc);
    app.handle_key(key(KeyCode::Esc, KeyEventKind::Repeat));
    assert!(!is_full(&mut app));
    press(&mut app, KeyCode::Char('f'));
    app.handle_key(key(KeyCode::Char('f'), KeyEventKind::Repeat));
    assert!(is_full(&mut app));
}

#[test]
fn a_key_the_user_bound_to_f_wins() {
    let (_t, mut app) = configured("[keys.bind]\nview = [\"f\"]\n", None);
    counting_runner(&mut app);
    cursor_to(&mut app, "f.txt");
    screen(&mut app, 100, 30);
    press_mods(&mut app, KeyCode::Char('q'), CTRL);
    press(&mut app, KeyCode::Char('f'));
    assert!(app.viewer.is_some());
}

#[test]
fn the_action_is_bound_under_its_name() {
    let (_t, mut app) = configured("[keys.bind]\npreview_full = [\"Ctrl+B\"]\n", None);
    counting_runner(&mut app);
    cursor_to(&mut app, "f.txt");
    screen(&mut app, 100, 30);
    press_mods(&mut app, KeyCode::Char('q'), CTRL);
    press(&mut app, KeyCode::Char('f'));
    assert!(!is_full(&mut app));
    press_mods(&mut app, KeyCode::Char('b'), CTRL);
    assert!(is_full(&mut app), "{:?}", app.status);
}

#[test]
fn a_message_is_seen_in_the_full_view() {
    let (_t, mut app) = full();
    press(&mut app, KeyCode::Char('\\'));
    press(&mut app, KeyCode::Char('~'));
    assert!(is_full(&mut app));
    let said = app.status.clone().expect("no such key");
    let text = screen(&mut app, 100, 30);
    let last = text.lines().last().unwrap().replace(' ', "");
    assert!(last.contains(&said.replace(' ', "")), "{last}");
}

#[test]
fn jamo_for_f_brings_the_box_only_where_f_would_do_something() {
    let (_t, mut app, _log) = previewing();
    screen(&mut app, 100, 30);
    press(&mut app, KeyCode::Char('ㄹ'));
    assert!(app.hangul_notice.is_none());
    press_mods(&mut app, KeyCode::Char('q'), CTRL);
    press(&mut app, KeyCode::Char('ㄹ'));
    assert!(app.hangul_notice.is_some());
}

fn mouse(app: &mut App, kind: MouseEventKind, column: u16, row: u16) {
    app.handle_event(Event::Mouse(MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    }));
}

#[test]
fn no_press_reaches_a_list_that_is_not_drawn() {
    for drawn_again in [true, false] {
        let (_t, mut app) = quick();
        screen(&mut app, 100, 30);
        press(&mut app, KeyCode::Char('f'));
        if drawn_again {
            screen(&mut app, 100, 30);
        }
        for button in [MouseButton::Left, MouseButton::Right] {
            for row in 0..30 {
                mouse(&mut app, MouseEventKind::Down(button), 10, row);
                mouse(&mut app, MouseEventKind::Down(button), 70, row);
            }
        }
        assert_eq!((app.active, name_at(&app, 0).as_str()), (0, "f.txt"));
        assert!(app.menu.is_none() && app.dialog.is_none(), "{drawn_again}");
        assert!(app.viewer.is_none() && app.panels[0].selected.is_empty());
        assert!(is_full(&mut app));
    }
}

#[test]
fn the_wheel_over_the_full_view_moves_one_entry() {
    let (_t, mut app) = full();
    screen(&mut app, 100, 30);
    mouse(&mut app, MouseEventKind::ScrollDown, 70, 10);
    assert_eq!(name_at(&app, 0), NAMED);
    screen(&mut app, 100, 30);
    mouse(&mut app, MouseEventKind::ScrollUp, 10, 10);
    assert_eq!(name_at(&app, 0), "f.txt");
    assert!(is_full(&mut app));
}

#[test]
fn a_picture_has_the_whole_area() {
    let t = tempfile::tempdir().unwrap();
    let img = image::RgbaImage::from_pixel(400, 200, image::Rgba([255, 0, 0, 255]));
    img.save(t.path().join("그림 it's.png")).unwrap();
    let mut app = App::new(t.path().to_path_buf(), t.path().to_path_buf());
    app.configure(
        Some(config_with("").path().to_path_buf()),
        Some("truecolor"),
    );
    app.preview_debounce = Duration::ZERO;
    cursor_to(&mut app, "그림 it's.png");
    screen(&mut app, 100, 30);
    press_mods(&mut app, KeyCode::Char('q'), CTRL);
    settle_preview(&mut app);
    let widest = |text: String| {
        let cells = |l: &str| l.chars().filter(|c| *c == '▀').count();
        text.lines().map(cells).max().unwrap()
    };
    let half = widest(screen(&mut app, 100, 30));
    let half_area = app.picture_shown().map(|s| s.area);
    f(&mut app);
    let whole = widest(screen(&mut app, 100, 30));
    assert!(half <= 48 && whole > 60, "{half} {whole}");
    let area = app.picture_shown().map(|s| s.area);
    if let (Some(half), Some(area)) = (half_area, area) {
        assert!(
            area.width > half.width && area.x < half.x,
            "{half:?} {area:?}"
        );
    } else {
        panic!("the real picture was not placed: {half_area:?} {area:?}");
    }
}
