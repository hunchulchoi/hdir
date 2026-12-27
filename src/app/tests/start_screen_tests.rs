//! HDIR-170: the start screen.

use super::*;
use crate::i18n::{Lang, with_lang};
use crate::splash;
use ratatui::crossterm::event::ModifierKeyCode;
use std::cell::Cell;
use std::time::SystemTime;

thread_local! {
    static NOW: Cell<u64> = const { Cell::new(0) };
}

fn fake_now() -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000 + NOW.get())
}

fn at(secs: u64) {
    NOW.set(secs);
}

/// The fixture with the cursor on `adir`, the start screen up and a
/// clock the test sets.
fn shown() -> (TempDir, App) {
    let (t, mut app) = fixture();
    press(&mut app, KeyCode::Down);
    assert_eq!(name_at(&app, 0), "adir");
    app.clock = fake_now;
    at(0);
    app.show_splash(splash::SHOW_FOR);
    assert!(app.splash_active());
    (t, app)
}

/// Whether the left panel went into a folder (entering loads on a worker).
fn went_in(app: &mut App, from: &Path) -> bool {
    let start = Instant::now();
    while app.panels[0].loading.is_some() {
        assert!(start.elapsed() < Duration::from_secs(30), "load timed out");
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
    app.panels[0].cwd != from
}

fn empty_cfg() -> TempDir {
    tempfile::tempdir().unwrap()
}

fn flat(rows: &[String]) -> String {
    rows.join("\n").replace(' ', "")
}

// ---- when it is on ----

#[test]
fn a_new_app_has_none_and_draws_none() {
    let (_t, mut app) = fixture();
    assert!(!app.splash_active());
    assert!(!flat(&draw_app(&mut app, 100, 30)).contains('╔'));
    // asking for it is not enough: the setting is read by `configure`
    let (_t, mut app) = fixture();
    app.want_splash();
    assert!(!app.splash_active(), "before configure it is not decided");
}

#[test]
fn configure_turns_it_on_when_it_was_asked_for() {
    let (_t, mut app) = fixture();
    app.want_splash();
    let cfg = empty_cfg();
    app.configure(Some(cfg.path().to_path_buf()), Some("truecolor"));
    assert!(app.splash_active());
    // without the ask (every test that builds an App) it stays off
    let (_t, mut app) = fixture();
    app.configure(Some(cfg.path().to_path_buf()), Some("truecolor"));
    assert!(!app.splash_active());
}

#[test]
fn splash_false_turns_it_off() {
    let (_t, mut app) = fixture();
    app.want_splash();
    let cfg = config_with("splash = false\n");
    app.configure(Some(cfg.path().to_path_buf()), Some("truecolor"));
    assert!(!app.splash_active());
    assert!(!app.settings.splash);
    assert!(app.status.is_none(), "no warning for a plain false");
}

#[test]
fn config_warnings_win_over_it() {
    for text in [
        "[theme]\nclassic = \"nope\"\n",
        "splash = \"yes\"\n",
        "[keys.bind]\nfrob = \"F5\"\n",
    ] {
        let (_t, mut app) = fixture();
        app.want_splash();
        let cfg = config_with(text);
        app.configure(Some(cfg.path().to_path_buf()), Some("truecolor"));
        assert!(!app.settings.warnings.is_empty(), "{text}");
        assert!(!app.splash_active(), "{text}");
        let st = app.status.clone().unwrap_or_default();
        assert!(st.starts_with("설정 경고"), "{text}: {st}");
    }
}

#[test]
fn a_reload_does_not_bring_it_back() {
    let (_t, mut app) = shown();
    press(&mut app, KeyCode::Down);
    assert!(!app.splash_active());
    app.reload_config();
    settle_task(&mut app);
    assert!(!app.splash_active());
}

// ---- the picture ----

#[test]
fn it_is_drawn_over_the_panels_in_both_languages() {
    for (lang, want) in [
        (
            Lang::Ko,
            vec!["Mdir과함께했던시간들을추억하며", "최정한님께바칩니다"],
        ),
        (
            Lang::En,
            vec![
                "RememberingthedaysspentwithMdir,",
                "dedicatedtoChoiJung-han(최정한)",
            ],
        ),
    ] {
        with_lang(lang, || {
            let (_t, mut app) = shown();
            let rows = draw_app(&mut app, 100, 30);
            let all = flat(&rows);
            for w in &want {
                assert!(all.contains(w), "{lang:?}: {w}\n{}", rows.join("\n"));
            }
            assert!(all.contains(&format!("Ver{}", crate::VERSION)));
            assert!(all.contains(env!("CARGO_PKG_REPOSITORY")));
            // the panels are still there around it
            let left: String = rows
                .iter()
                .map(|r| r.chars().take(20).collect::<String>())
                .collect();
            assert!(left.contains("adir"), "{left}");
        });
    }
}

#[test]
fn loading_is_not_held_up_by_it() {
    let (_t, mut app) = shown();
    app.reload_both();
    let mut guard = 0;
    while app.panels.iter().any(|p| p.loading.is_some()) {
        guard += 1;
        assert!(guard < 2000, "panels never finished loading behind it");
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(app.splash_active(), "loading did not close it");
    assert!(app.panels[0].entries.iter().any(|e| e.name == "f.txt"));
    // and it draws while the panels were loading
    app.reload_both();
    assert!(flat(&draw_app(&mut app, 100, 30)).contains('╔'));
}

// ---- keys ----

#[test]
fn a_key_closes_it_and_does_its_work() {
    // Down moves the cursor
    let (_t, mut app) = shown();
    press(&mut app, KeyCode::Down);
    assert!(!app.splash_active());
    assert_eq!(name_at(&app, 0), "bdir");
    // F8 opens its usual dialog
    let (_t, mut app) = shown();
    press(&mut app, KeyCode::F(8));
    assert!(!app.splash_active());
    assert!(app.dialog.is_some(), "the delete question");
    // F10 asks to quit
    let (_t, mut app) = shown();
    press(&mut app, KeyCode::F(10));
    assert!(!app.splash_active());
    assert!(app.running);
    assert!(matches!(&app.dialog, Some((_, PendingAction::Quit { .. }))));
    // a letter is handled too (q asks to quit)
    let (_t, mut app) = shown();
    press(&mut app, KeyCode::Char('q'));
    assert!(matches!(&app.dialog, Some((_, PendingAction::Quit { .. }))));
}

#[test]
fn a_key_with_a_modifier_closes_it_and_works_as_always() {
    let (_t, mut app) = shown();
    press_mods(&mut app, KeyCode::F(10), KeyModifiers::SHIFT);
    assert!(!app.splash_active());
    assert!(matches!(
        &app.dialog,
        Some((
            _,
            PendingAction::Quit {
                cd: Leaving::NoCd,
                ..
            }
        ))
    ));
}

#[test]
fn esc_enter_and_space_only_close_it() {
    for code in [KeyCode::Esc, KeyCode::Enter, KeyCode::Char(' ')] {
        let (_t, mut app) = shown();
        // the panel's own spelling: the temp folder may be behind a link
        let from = app.panels[0].cwd.clone();
        press(&mut app, code);
        assert!(!app.splash_active(), "{code:?}");
        assert!(!went_in(&mut app, &from), "{code:?} did not enter adir");
        assert_eq!(name_at(&app, 0), "adir", "{code:?}");
        assert!(
            app.panels[0].selected.is_empty(),
            "{code:?} selected nothing"
        );
        assert!(app.dialog.is_none() && app.running, "{code:?}");
    }
    // the same keys do their work once it is gone
    let (_t, mut app) = shown();
    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::Char(' '));
    assert!(!app.panels[0].selected.is_empty());
    let from = app.panels[0].cwd.clone();
    press(&mut app, KeyCode::Enter);
    assert!(went_in(&mut app, &from), "Enter entered adir this time");
}

#[test]
fn a_release_and_a_lone_modifier_do_not_close_it() {
    let (_t, mut app) = shown();
    let up = KeyEvent::new_with_kind(KeyCode::Down, KeyModifiers::NONE, KeyEventKind::Release);
    assert!(!app.handle_event(Event::Key(up)), "nothing to redraw");
    assert!(app.splash_active());
    let shift = KeyEvent::new_with_kind(
        KeyCode::Modifier(ModifierKeyCode::LeftShift),
        KeyModifiers::NONE,
        KeyEventKind::Press,
    );
    app.handle_event(Event::Key(shift));
    assert!(app.splash_active());
    assert_eq!(name_at(&app, 0), "adir", "no key was acted on");
    // a press through handle_event closes it and asks for a redraw
    let down = KeyEvent::new_with_kind(KeyCode::Down, KeyModifiers::NONE, KeyEventKind::Press);
    assert!(app.handle_event(Event::Key(down)));
    assert!(!app.splash_active());
    assert_eq!(name_at(&app, 0), "bdir");
}

#[test]
fn a_resize_redraws_it_and_keeps_it() {
    let (_t, mut app) = shown();
    assert!(app.handle_event(Event::Resize(70, 20)));
    assert!(app.splash_active());
    assert!(flat(&draw_app(&mut app, 70, 20)).contains('╔'));
    assert!(flat(&draw_app(&mut app, 120, 40)).contains('╔'));
}

// ---- the close button ----

#[test]
fn the_close_button_closes_it_and_asks_as_usual() {
    let (_t, mut app) = shown();
    app.request_quit();
    assert!(!app.splash_active());
    assert!(app.running);
    assert!(matches!(&app.dialog, Some((_, PendingAction::Quit { .. }))));
    app.request_quit();
    assert!(!app.running, "a second one answers the question");
}

#[test]
fn the_close_button_with_confirm_quit_off_quits_at_once() {
    let (_t, mut app) = configured("confirm_quit = false\n", Some("truecolor"));
    app.show_splash(splash::SHOW_FOR);
    app.request_quit();
    assert!(!app.running && !app.splash_active());
}

// ---- time ----

#[test]
fn it_closes_by_itself_after_four_seconds_and_tick_says_to_redraw() {
    let (_t, mut app) = shown();
    // before the first draw the clock has not started
    at(100);
    app.tick();
    assert!(app.splash_active(), "never drawn, never timed out");
    at(0);
    draw_app(&mut app, 100, 30);
    while app.tick() {}
    at(3);
    assert!(!app.tick(), "nothing to show yet");
    assert!(app.splash_active());
    at(4);
    assert!(app.tick(), "closing is a redraw");
    assert!(!app.splash_active());
    assert!(!app.tick(), "and only once");
    assert!(!flat(&draw_app(&mut app, 100, 30)).contains('╔'));
}

#[test]
fn the_time_counts_from_the_first_draw() {
    let (_t, mut app) = shown();
    at(10);
    draw_app(&mut app, 100, 30);
    at(13);
    draw_app(&mut app, 100, 30); // a redraw does not restart it
    assert!(!app.tick() || app.splash_active());
    at(14);
    app.tick();
    assert!(!app.splash_active());
}

#[test]
fn a_custom_time_is_used() {
    let (_t, mut app) = fixture();
    app.clock = fake_now;
    at(0);
    app.show_splash(Duration::from_secs(1));
    draw_app(&mut app, 100, 30);
    at(1);
    assert!(app.tick());
    assert!(!app.splash_active());
}

// ---- other screens win ----

#[test]
fn a_dialog_that_opens_meanwhile_wins() {
    let (_t, mut app) = shown();
    app.dialog = Some((
        Dialog::confirm("t", vec!["m".into()]),
        PendingAction::Notice,
    ));
    assert!(app.tick(), "redraw: the box must go");
    assert!(!app.splash_active());
    assert!(app.dialog.is_some(), "the dialog is untouched");
    let all = flat(&draw_app(&mut app, 100, 30));
    assert!(!all.contains("최정한"), "{all}");
}

#[test]
fn a_page_that_opens_meanwhile_wins_and_a_key_goes_to_it() {
    let (_t, mut app) = shown();
    app.open_help();
    // no tick between: the key must still go to the help page
    press(&mut app, KeyCode::Esc);
    assert!(!app.splash_active());
    assert!(
        app.screen.is_none(),
        "Esc closed the help, it was not eaten"
    );
    // drawing alone also settles it
    let (_t, mut app) = shown();
    app.open_help();
    let all = flat(&draw_app(&mut app, 100, 30));
    assert!(!app.splash_active());
    assert!(!all.contains("최정한"), "{all}");
}

#[test]
fn a_dialog_open_at_a_key_gets_the_key() {
    let (_t, mut app) = shown();
    app.dialog = Some((
        Dialog::confirm("t", vec!["m".into()]),
        PendingAction::Notice,
    ));
    press(&mut app, KeyCode::Enter);
    assert!(app.dialog.is_none(), "Enter answered the dialog");
    assert!(!app.splash_active());
}

// ---- small terminals ----

#[test]
fn every_size_down_to_1x1_is_safe() {
    for lang in [Lang::Ko, Lang::En] {
        with_lang(lang, || {
            for (w, h) in [
                (1, 1),
                (2, 1),
                (1, 2),
                (3, 3),
                (10, 3),
                (18, 3),
                (20, 5),
                (30, 8),
                (40, 12),
                (52, 15),
                (80, 24),
                (200, 60),
            ] {
                let (_t, mut app) = shown();
                draw_app(&mut app, w, h);
            }
        });
    }
}

#[test]
fn a_terminal_too_small_for_it_skips_it_and_eats_no_key() {
    let (_t, mut app) = shown();
    draw_app(&mut app, 10, 2);
    assert!(!app.splash_active(), "nothing to see, so nothing to close");
    let from = app.panels[0].cwd.clone();
    press(&mut app, KeyCode::Enter);
    assert!(went_in(&mut app, &from), "Enter was not eaten");
    // a size that fits keeps it
    let (_t, mut app) = shown();
    draw_app(&mut app, 80, 24);
    assert!(app.splash_active());
}

#[test]
fn it_uses_the_dos_palette_with_the_default_theme() {
    let (_t, mut app) = shown();
    assert_eq!(app.theme.name, "mdir");
    let mut t = Terminal::new(TestBackend::new(80, 24)).unwrap();
    t.draw(|f| app.draw(f)).unwrap();
    let buf = t.backend().buffer();
    let r = splash::layout(
        buf.area,
        Lang::Ko,
        crate::VERSION,
        env!("CARGO_PKG_REPOSITORY"),
    )
    .unwrap()
    .rect;
    let c = &buf[(r.x, r.y)];
    assert_eq!(c.symbol(), "╔");
    assert_eq!(c.fg, ratatui::style::Color::Rgb(0xFF, 0xFF, 0xFF));
    assert_eq!(c.bg, ratatui::style::Color::Rgb(0x00, 0x00, 0xAA));
}

#[test]
fn without_truecolor_the_palette_is_mapped_to_256() {
    let (_t, mut app) = fixture();
    app.want_splash();
    let cfg = empty_cfg();
    app.configure(Some(cfg.path().to_path_buf()), Some("256color"));
    assert!(app.splash_active());
    let mut t = Terminal::new(TestBackend::new(80, 24)).unwrap();
    t.draw(|f| app.draw(f)).unwrap();
    let buf = t.backend().buffer();
    let r = splash::layout(
        buf.area,
        Lang::Ko,
        crate::VERSION,
        env!("CARGO_PKG_REPOSITORY"),
    )
    .unwrap()
    .rect;
    assert!(matches!(
        buf[(r.x, r.y)].bg,
        ratatui::style::Color::Indexed(_)
    ));
}
