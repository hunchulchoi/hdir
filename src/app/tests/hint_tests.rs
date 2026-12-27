//! HDIR-244: the key list of a held Alt/Ctrl, and the list after an unbound
//! Alt/Ctrl key. The events are made by hand: no real terminal reports them
//! here.

use super::*;
use crate::key_hints::{HOLD_DELAY, Mod};
use ratatui::crossterm::event::ModifierKeyCode;
use std::cell::Cell;

const ALT: KeyModifiers = KeyModifiers::ALT;
const CTRL: KeyModifiers = KeyModifiers::CONTROL;

thread_local! {
    static MS: Cell<u64> = const { Cell::new(1_000_000) };
    static BASE: Instant = Instant::now();
}

fn fake_mono() -> Instant {
    BASE.with(|b| *b) + Duration::from_millis(MS.with(Cell::get))
}

fn later(ms: u64) {
    MS.with(|c| c.set(c.get() + ms));
}

fn app() -> (TempDir, App) {
    let (t, mut app) = fixture();
    app.mono = fake_mono;
    app.mono_epoch = BASE.with(|b| *b);
    // (a new minute between a draw and a tick is a redraw of its own)
    app.clock = || std::time::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
    (t, app)
}

fn modifier(app: &mut App, code: ModifierKeyCode, mods: KeyModifiers, kind: KeyEventKind) -> bool {
    app.handle_event(Event::Key(KeyEvent::new_with_kind(
        KeyCode::Modifier(code),
        mods,
        kind,
    )))
}

fn alt_down(app: &mut App) -> bool {
    modifier(app, ModifierKeyCode::LeftAlt, ALT, KeyEventKind::Press)
}

fn alt_up(app: &mut App) -> bool {
    modifier(
        app,
        ModifierKeyCode::LeftAlt,
        KeyModifiers::NONE,
        KeyEventKind::Release,
    )
}

fn ctrl_down(app: &mut App) -> bool {
    modifier(app, ModifierKeyCode::LeftControl, CTRL, KeyEventKind::Press)
}

fn chord(app: &mut App, c: char, mods: KeyModifiers) {
    assert!(app.handle_event(Event::Key(KeyEvent::new_with_kind(
        KeyCode::Char(c),
        mods,
        KeyEventKind::Press
    ))));
}

/// Ctrl+J has no binding on the panel in the mdir preset.
fn unbound_ctrl(app: &App) -> char {
    let km = &app.settings.keymap;
    let c = 'j';
    let ev = KeyEvent::new(KeyCode::Char(c), CTRL);
    assert_eq!(km.lookup(Context::Panel, &ev), None, "pick another key");
    c
}

fn unbound_alt(app: &App) -> char {
    ('a'..='z')
        .find(|c| {
            let ev = KeyEvent::new(KeyCode::Char(*c), ALT);
            app.settings.keymap.lookup(Context::Panel, &ev).is_none()
        })
        .expect("some Alt letter is free")
}

fn shown(app: &App) -> Option<Mod> {
    app.hints.visible()
}

fn hold_alt(app: &mut App) {
    alt_down(app);
    later(HOLD_DELAY.as_millis() as u64);
    assert!(app.tick(), "the list is due: redraw");
}

#[test]
fn holding_alt_opens_the_list_after_the_delay_and_releasing_closes_it() {
    let (_t, mut app) = app();
    assert!(alt_down(&mut app));
    assert_eq!(shown(&app), None);
    later(499);
    app.tick();
    assert_eq!(shown(&app), None, "not yet");
    later(1);
    assert!(app.tick());
    assert_eq!(shown(&app), Some(Mod::Alt));
    let text = draw_text(&mut app, 100, 30);
    assert!(text.contains("Alt+M"), "{text}");
    assert!(alt_up(&mut app), "the screen changes");
    assert_eq!(shown(&app), None);
    assert!(!draw_text(&mut app, 100, 30).contains("Alt+M "));
}

#[test]
fn a_mac_calls_it_opt_in_the_list_of_the_held_key() {
    crate::keymap::with_mac_names(|| {
        let (_t, mut app) = app();
        hold_alt(&mut app);
        let text = draw_text(&mut app, 100, 30);
        assert!(text.contains("Opt+M") && !text.contains("Alt"), "{text}");
    });
}

#[test]
fn a_modifier_let_go_early_never_shows() {
    let (_t, mut app) = app();
    alt_down(&mut app);
    later(200);
    app.tick();
    alt_up(&mut app);
    later(1000);
    app.tick();
    assert_eq!(shown(&app), None);
}

#[test]
fn shift_and_the_lock_keys_have_no_list_and_change_nothing() {
    let (_t, mut app) = app();
    let before = name_at(&app, 0);
    modifier(
        &mut app,
        ModifierKeyCode::LeftShift,
        KeyModifiers::SHIFT,
        KeyEventKind::Press,
    );
    app.handle_event(Event::Key(KeyEvent::new_with_kind(
        KeyCode::CapsLock,
        KeyModifiers::NONE,
        KeyEventKind::Press,
    )));
    later(2000);
    app.tick();
    assert_eq!(shown(&app), None);
    assert_eq!(name_at(&app, 0), before);
    assert!(app.status.is_none());
}

#[test]
fn alt_m_still_opens_the_monitor_and_closes_the_list() {
    let (_t, mut app) = app();
    hold_alt(&mut app);
    assert_eq!(shown(&app), Some(Mod::Alt));
    chord(&mut app, 'm', ALT);
    assert!(app.monitor.is_some(), "the key did its action");
    assert_eq!(shown(&app), None);
    // still holding Alt: the list does not come back until it is let go
    later(2000);
    app.tick();
    assert_eq!(shown(&app), None);
}

#[test]
fn the_list_comes_back_when_alt_is_pressed_again() {
    let (_t, mut app) = app();
    hold_alt(&mut app);
    press(&mut app, KeyCode::Down);
    alt_up(&mut app);
    hold_alt(&mut app);
    assert_eq!(shown(&app), Some(Mod::Alt));
}

#[test]
fn the_release_of_an_ordinary_key_does_not_close_the_list() {
    let (_t, mut app) = app();
    hold_alt(&mut app);
    app.handle_event(Event::Key(KeyEvent::new_with_kind(
        KeyCode::Char('x'),
        ALT,
        KeyEventKind::Release,
    )));
    assert_eq!(shown(&app), Some(Mod::Alt));
}

/// The row of the function-key bar: the top one in Classic, the last in Dev.
fn bar_row(text: &str, mode: Mode) -> String {
    match mode {
        Mode::Classic => text.lines().next().unwrap().to_string(),
        Mode::Dev => text.lines().last().unwrap().to_string(),
    }
}

#[test]
fn the_function_key_bar_shows_the_alt_labels_while_alt_is_held() {
    for mode in [Mode::Classic, Mode::Dev] {
        let (_t, mut app) = app();
        app.set_mode(mode);
        // the start of the label: Classic's slots are narrow
        let label = crate::screen::action_label(Action::TrashView);
        let head: String = label.chars().take(2).collect();
        let plain = draw_text(&mut app, 160, 30);
        assert!(!bar_row(&plain, mode).contains(&head), "{mode:?}");
        hold_alt(&mut app);
        let held = draw_text(&mut app, 160, 30);
        let row = bar_row(&held, mode);
        assert!(row.contains(&head), "{mode:?}: {row}");
        alt_up(&mut app);
        let after = draw_text(&mut app, 160, 30);
        assert!(!bar_row(&after, mode).contains(&head), "{mode:?}");
    }
}

#[test]
fn the_function_key_bar_shows_the_ctrl_labels_for_ctrl() {
    let (_t, mut app) = app();
    ctrl_down(&mut app);
    later(600);
    app.tick();
    assert_eq!(shown(&app), Some(Mod::Ctrl));
    let text = draw_text(&mut app, 100, 30);
    assert!(text.contains("Ctrl+Z"), "{text}");
}

#[test]
fn an_unbound_ctrl_key_opens_the_list_and_the_next_key_closes_it_and_works() {
    let (_t, mut app) = app();
    let c = unbound_ctrl(&app);
    chord(&mut app, c, CTRL);
    assert_eq!(shown(&app), Some(Mod::Ctrl));
    assert!(draw_text(&mut app, 100, 30).contains("Ctrl+Z"));
    // stays open while time passes
    later(5000);
    app.tick();
    assert_eq!(shown(&app), Some(Mod::Ctrl));
    let before = name_at(&app, 0);
    press(&mut app, KeyCode::Down);
    assert_eq!(shown(&app), None);
    assert_ne!(name_at(&app, 0), before, "the key was handled");
}

#[test]
fn esc_closes_the_list_and_does_nothing_else() {
    let (_t, mut app) = app();
    let c = unbound_ctrl(&app);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter); // into adir
    let at = app.active_panel().location.clone();
    chord(&mut app, c, CTRL);
    assert_eq!(shown(&app), Some(Mod::Ctrl));
    press(&mut app, KeyCode::Esc);
    assert_eq!(shown(&app), None);
    assert_eq!(app.active_panel().location, at);
}

#[test]
fn a_bound_key_opens_no_list() {
    let (_t, mut app) = app();
    chord(&mut app, 'z', CTRL); // undo
    assert_eq!(shown(&app), None);
}

#[test]
fn an_unbound_plain_key_opens_no_list() {
    let (_t, mut app) = app();
    chord(&mut app, 'j', KeyModifiers::NONE);
    assert_eq!(shown(&app), None);
}

#[test]
fn an_unbound_alt_key_opens_the_alt_list() {
    let (_t, mut app) = app();
    let c = ('a'..='z')
        .find(|c| {
            let ev = KeyEvent::new(KeyCode::Char(*c), ALT);
            app.settings.keymap.lookup(Context::Panel, &ev).is_none()
        })
        .expect("some Alt letter is free");
    chord(&mut app, c, ALT);
    assert_eq!(shown(&app), Some(Mod::Alt));
}

#[test]
fn typing_in_the_command_line_or_filter_never_opens_the_list() {
    let (_t, mut app) = app();
    app.cmdline = Some(CmdLine::default());
    chord(&mut app, 'j', CTRL);
    chord(&mut app, 'j', ALT);
    assert_eq!(shown(&app), None);
    app.cmdline = None;
    chord(&mut app, 'f', ALT); // the filter
    assert!(app.filter_input.is_some());
    chord(&mut app, 'j', CTRL);
    chord(&mut app, 'j', ALT);
    assert_eq!(shown(&app), None);
    assert!(app.filter_input.is_some(), "still typing");
}

#[test]
fn a_dialog_and_the_palette_open_no_list() {
    let (_t, mut app) = app();
    press(&mut app, KeyCode::F(7)); // the new folder name
    assert!(app.dialog.is_some());
    chord(&mut app, 'j', CTRL);
    chord(&mut app, 'j', ALT);
    assert_eq!(shown(&app), None);
    press(&mut app, KeyCode::Esc);
    assert!(app.dialog.is_none());
    chord(&mut app, 'x', ALT); // the palette
    assert!(app.palette.is_some());
    chord(&mut app, 'j', CTRL);
    assert_eq!(shown(&app), None);
}

#[test]
fn holding_alt_while_typing_shows_nothing() {
    let (_t, mut app) = app();
    app.cmdline = Some(CmdLine::default());
    alt_down(&mut app);
    later(2000);
    app.tick();
    assert_eq!(shown(&app), None);
    assert!(app.cmdline.is_some());
    let text = draw_text(&mut app, 100, 30);
    assert!(!text.contains("Alt+M"), "{text}");
}

#[test]
fn a_modifier_alone_does_not_touch_what_is_being_typed() {
    let (_t, mut app) = app();
    press(&mut app, KeyCode::F(7));
    chord(&mut app, 'a', KeyModifiers::NONE);
    alt_down(&mut app);
    ctrl_down(&mut app);
    app.handle_event(Event::Key(KeyEvent::new_with_kind(
        KeyCode::CapsLock,
        KeyModifiers::NONE,
        KeyEventKind::Press,
    )));
    assert!(app.dialog.is_some(), "no key was an answer");
    let text = draw_text(&mut app, 100, 30);
    assert!(text.contains('a'), "{text}");
}

#[test]
fn the_viewer_has_its_own_list_and_esc_only_closes_the_list() {
    let (_t, mut app) = app();
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down); // f.txt
    press(&mut app, KeyCode::F(3));
    assert!(app.viewer.is_some());
    assert_eq!(app.hint_context(), Some(Context::Viewer));
    let ev = KeyEvent::new(KeyCode::Char('j'), CTRL);
    assert_eq!(app.settings.keymap.lookup(Context::Viewer, &ev), None);
    chord(&mut app, 'j', CTRL);
    assert_eq!(shown(&app), Some(Mod::Ctrl));
    press(&mut app, KeyCode::Esc);
    assert_eq!(shown(&app), None);
    assert!(app.viewer.is_some(), "Esc only closed the list");
    press(&mut app, KeyCode::Esc);
    assert!(app.viewer.is_none());
}

#[test]
fn the_context_follows_the_view() {
    let (_t, mut app) = app();
    assert_eq!(app.hint_context(), Some(Context::Panel));
    app.cmdline = Some(CmdLine::default());
    assert_eq!(app.hint_context(), None);
    app.cmdline = None;
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::F(8)); // the delete question
    assert!(app.dialog.is_some());
    assert_eq!(app.hint_context(), None);
}

#[test]
fn the_function_key_bar_and_the_list_fit_a_tiny_terminal() {
    let (_t, mut app) = app();
    hold_alt(&mut app);
    for (w, h) in [(1, 1), (10, 3), (20, 6), (40, 10)] {
        draw_text(&mut app, w, h);
    }
}

#[test]
fn the_list_is_drawn_above_the_function_key_bar_with_wide_labels() {
    let (_t, mut app) = app();
    crate::i18n::with_lang(crate::i18n::Lang::Ko, || {
        hold_alt(&mut app);
        let text = draw_text(&mut app, 100, 30);
        let rows: Vec<&str> = text.lines().collect();
        // long labels end in `…`: the start of the label is what shows
        let monitor: String = crate::screen::action_label(Action::Monitor)
            .chars()
            .take(4)
            .collect();
        let at = rows
            .iter()
            .position(|r| r.contains("Alt+M") && r.contains(&monitor))
            .unwrap_or_else(|| panic!("{text}"));
        assert!(at < rows.len() - 1, "not on the function-key bar row");
        assert!(rows.len() - at <= 12, "anchored at the bottom: {text}");
    });
}

#[test]
fn a_shifted_letter_reported_as_the_key_types_the_capital() {
    let (_t, mut app) = app();
    press(&mut app, KeyCode::F(7)); // the new folder name
    app.handle_event(Event::Key(KeyEvent::new_with_kind(
        KeyCode::Char('q'),
        KeyModifiers::SHIFT,
        KeyEventKind::Press,
    )));
    let text = draw_text(&mut app, 100, 30);
    assert!(text.contains("│ Q "), "{text}");
    assert!(!text.contains("│ q "), "{text}");
}

fn key_in(app: &mut App, code: KeyCode, mods: KeyModifiers) {
    app.handle_event(Event::Key(KeyEvent::new_with_kind(
        code,
        mods,
        KeyEventKind::Press,
    )));
}

fn input_text(app: &mut App) -> String {
    match &app.dialog {
        Some((Dialog::Input { value, .. }, _)) => value.clone(),
        other => panic!("no input dialog: {:?}", other.is_some()),
    }
}

#[test]
fn ctrl_m_ctrl_i_and_ctrl_bracket_work_as_enter_tab_and_esc() {
    // Ctrl+M submits a dialog, Ctrl+[ cancels it
    let (_t, mut app) = app();
    press(&mut app, KeyCode::F(7));
    key_in(&mut app, KeyCode::Char('x'), KeyModifiers::NONE);
    key_in(&mut app, KeyCode::Char('m'), CTRL);
    assert!(app.dialog.is_none(), "submitted");
    press(&mut app, KeyCode::F(7));
    assert!(app.dialog.is_some());
    key_in(&mut app, KeyCode::Char('['), CTRL);
    assert!(app.dialog.is_none(), "cancelled");
    // Ctrl+I is Tab: it switches the panel
    let was = app.active;
    key_in(&mut app, KeyCode::Char('i'), CTRL);
    assert_ne!(app.active, was);
    assert_eq!(shown(&app), None, "no key list for these");
}

#[test]
fn ctrl_h_stays_ctrl_h_as_it_always_was() {
    let (_t, mut app) = app();
    press(&mut app, KeyCode::F(7));
    key_in(&mut app, KeyCode::Char('a'), KeyModifiers::NONE);
    key_in(&mut app, KeyCode::Char('h'), CTRL);
    assert_eq!(input_text(&mut app), "a", "not a Backspace");
    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter); // into adir
    let at = app.active_panel().cwd.clone();
    key_in(&mut app, KeyCode::Char('h'), CTRL);
    assert_eq!(app.active_panel().cwd, at, "not the parent folder");
}

#[test]
fn a_symbol_the_terminal_shifted_is_typed_and_one_it_did_not_is_not_guessed() {
    let (_t, mut app) = app();
    press(&mut app, KeyCode::F(7));
    // the terminal sent the alternate key: crossterm gives `!`, no Shift
    key_in(&mut app, KeyCode::Char('!'), KeyModifiers::NONE);
    // no alternate: `1` with Shift, which no layout is assumed for
    key_in(&mut app, KeyCode::Char('1'), KeyModifiers::SHIFT);
    assert_eq!(input_text(&mut app), "!1");
}

#[test]
fn altgr_text_is_typed_into_a_text_field_but_stays_a_chord_elsewhere() {
    let (_t, mut app) = app();
    let altgr = KeyModifiers::ALT | KeyModifiers::SHIFT;
    press(&mut app, KeyCode::F(7));
    key_in(&mut app, KeyCode::Char('€'), altgr);
    key_in(&mut app, KeyCode::Char('@'), altgr);
    assert_eq!(input_text(&mut app), "€@");
    press(&mut app, KeyCode::Esc);
    // on the panel it is no text: an unbound chord shows the key list
    key_in(&mut app, KeyCode::Char('€'), altgr);
    assert_eq!(shown(&app), Some(Mod::Alt));
}

#[test]
fn a_dialog_that_opened_under_the_key_list_gets_the_esc() {
    let (_t, mut app) = app();
    let c = unbound_ctrl(&app);
    chord(&mut app, c, CTRL);
    assert_eq!(shown(&app), Some(Mod::Ctrl));
    app.dialog = Some((
        Dialog::danger_choice("t", vec!["m".into()], "Delete", "Cancel"),
        PendingAction::Notice,
    ));
    press(&mut app, KeyCode::Esc);
    assert!(app.dialog.is_none(), "the dialog took the Esc");
    assert_eq!(shown(&app), None);
}

/// Holding a key down, then letting go, is activity: an Enter soon after is
/// not a decision on a red question.
#[test]
fn a_release_restarts_the_settle_time_of_a_red_question() {
    let (_t, mut app) = app();
    app.dialog = Some((
        Dialog::danger_choice("t", vec!["m".into()], "Delete", "Cancel"),
        PendingAction::Notice,
    ));
    later(1000);
    key_in(&mut app, KeyCode::Char('y'), KeyModifiers::NONE); // on Delete
    later(1000);
    key_in(&mut app, KeyCode::Down, KeyModifiers::NONE);
    later(500);
    app.handle_event(Event::Key(KeyEvent::new_with_kind(
        KeyCode::Down,
        KeyModifiers::NONE,
        KeyEventKind::Repeat,
    )));
    later(500);
    app.handle_event(Event::Key(KeyEvent::new_with_kind(
        KeyCode::Down,
        KeyModifiers::NONE,
        KeyEventKind::Release,
    )));
    later(100);
    key_in(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(
        app.dialog.is_some(),
        "100 ms after the release: not a decision"
    );
    later(400);
    key_in(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(app.dialog.is_none(), "after the settle time it is");
}

#[test]
fn a_signal_stops_the_app_without_a_question() {
    let (_t, mut app) = app();
    app.terminate();
    assert!(!app.running);
}

#[test]
fn a_plain_key_while_the_list_is_held_proves_the_release_was_lost() {
    let (_t, mut app) = app();
    hold_alt(&mut app);
    assert_eq!(shown(&app), Some(Mod::Alt));
    // no Release came, but a key without Alt did
    press(&mut app, KeyCode::Down);
    assert_eq!(shown(&app), None);
    later(5000);
    app.tick();
    assert_eq!(shown(&app), None, "not held any more");
    hold_alt(&mut app);
    assert_eq!(shown(&app), Some(Mod::Alt), "a new press works");
}

#[test]
fn a_list_held_open_for_a_long_time_stays() {
    let (_t, mut app) = app();
    hold_alt(&mut app);
    later(120_000);
    app.tick();
    assert_eq!(shown(&app), Some(Mod::Alt));
}

#[test]
fn a_user_binding_on_ctrl_i_is_not_turned_into_tab() {
    let (_t, mut app) = configured("[keys.bind]\nmonitor = [\"Ctrl+I\"]\n", Some("truecolor"));
    let was = app.active;
    key_in(&mut app, KeyCode::Char('i'), CTRL);
    assert!(app.monitor.is_some(), "the user's key ran");
    assert_eq!(app.active, was, "and was not a Tab");
}

#[test]
fn a_user_binding_on_ctrl_m_or_ctrl_bracket_works_on_the_panel_but_types_in_a_field() {
    let (_t, mut app) = configured(
        "[keys.bind]\nmonitor = [\"Ctrl+M\"]\nhelp = [\"Ctrl+[\"]\n",
        Some("truecolor"),
    );
    key_in(&mut app, KeyCode::Char('['), CTRL);
    assert!(app.screen.is_some(), "the user's help key ran, not an Esc");
    press(&mut app, KeyCode::Esc);
    app.screen = None;
    key_in(&mut app, KeyCode::Char('m'), CTRL);
    assert!(app.monitor.is_some());
    app.monitor = None;
    // in a text field they are still Enter and Esc
    press(&mut app, KeyCode::F(7));
    key_in(&mut app, KeyCode::Char('x'), KeyModifiers::NONE);
    key_in(&mut app, KeyCode::Char('m'), CTRL);
    assert!(app.dialog.is_none(), "submitted like an Enter");
    assert!(app.monitor.is_none());
}

#[test]
fn a_binding_in_another_context_does_not_stop_the_enter_tab_esc_mapping() {
    let (_t, mut app) = configured(
        "[keys.tree]\ncursor_up = [\"Ctrl+I\"]\n[keys.viewer]\ncursor_up = [\"Ctrl+M\"]\n",
        Some("truecolor"),
    );
    let ev = KeyEvent::new(KeyCode::Char('i'), CTRL);
    assert!(app.settings.keymap.lookup(Context::Tree, &ev).is_some());
    let was = app.active;
    key_in(&mut app, KeyCode::Char('i'), CTRL);
    assert_ne!(app.active, was, "on the panel Ctrl+I is still a Tab");
    // and a dialog still takes Ctrl+M as Enter
    press(&mut app, KeyCode::F(7));
    key_in(&mut app, KeyCode::Char('x'), KeyModifiers::NONE);
    key_in(&mut app, KeyCode::Char('m'), CTRL);
    assert!(app.dialog.is_none());
}

#[test]
fn a_trash_binding_does_not_reach_the_panel() {
    let (_t, mut app) = configured("[keys.trash]\nhelp = [\"Ctrl+I\"]\n", Some("truecolor"));
    let ev = KeyEvent::new(KeyCode::Char('i'), CTRL);
    assert!(app.settings.keymap.lookup(Context::Trash, &ev).is_some());
    // on the panel (not the trash view) that binding is not in play
    let was = app.active;
    key_in(&mut app, KeyCode::Char('i'), CTRL);
    assert_ne!(app.active, was);
}

#[test]
fn the_alias_popup_has_no_key_list_and_its_form_takes_text() {
    let (_t, mut app) = app();
    chord(&mut app, 'a', ALT);
    assert!(app.alias_view.is_some());
    assert!(!app.typing_text(), "the table takes commands, not text");
    alt_down(&mut app);
    later(HOLD_DELAY.as_millis() as u64);
    app.tick();
    assert_eq!(shown(&app), None);
    assert!(app.hint_context().is_none());
    assert!(app.dispatch_context().is_none());
    alt_up(&mut app);

    key_in(&mut app, KeyCode::Char('a'), KeyModifiers::NONE);
    assert!(app.alias_view.as_ref().is_some_and(|v| v.form.is_some()));
    assert!(app.typing_text(), "AltGr characters are text in the form");
    alt_down(&mut app);
    later(HOLD_DELAY.as_millis() as u64);
    app.tick();
    assert_eq!(shown(&app), None);
}

// --- the function-key bar follows a held modifier at once (HDIR-200) ---

const SHIFT: KeyModifiers = KeyModifiers::SHIFT;

fn shift_down(app: &mut App) -> bool {
    modifier(app, ModifierKeyCode::LeftShift, SHIFT, KeyEventKind::Press)
}

fn shift_up(app: &mut App) -> bool {
    modifier(
        app,
        ModifierKeyCode::LeftShift,
        KeyModifiers::NONE,
        KeyEventKind::Release,
    )
}

fn head_of(a: Action) -> String {
    crate::screen::action_label(a).chars().take(2).collect()
}

fn bar_has(app: &mut App, mode: Mode, head: &str) -> bool {
    let text = draw_text(app, 160, 30);
    bar_row(&text, mode).contains(head)
}

fn bind(app: &mut App, src: &str) {
    let cfg: crate::keymap::KeysConfig = toml::from_str(src).unwrap();
    app.settings.keymap = crate::keymap::build(&cfg).0;
}

#[test]
fn the_bar_shows_the_shift_labels_the_moment_shift_goes_down() {
    for mode in [Mode::Classic, Mode::Dev] {
        let (_t, mut app) = app();
        app.set_mode(mode);
        let head = head_of(Action::NewFile);
        assert!(!bar_has(&mut app, mode, &head), "{mode:?} plain");
        shift_down(&mut app);
        // no delay: the clock has not moved
        assert!(bar_has(&mut app, mode, &head), "{mode:?} shift");
        shift_up(&mut app);
        assert!(!bar_has(&mut app, mode, &head), "{mode:?} released");
    }
}

#[test]
fn shift_alone_opens_no_popup() {
    let (_t, mut app) = app();
    shift_down(&mut app);
    later(2 * HOLD_DELAY.as_millis() as u64);
    app.tick();
    assert_eq!(shown(&app), None);
}

#[test]
fn the_bar_shows_the_ctrl_labels_of_the_user_keymap_at_once() {
    for mode in [Mode::Classic, Mode::Dev] {
        let (_t, mut app) = app();
        app.set_mode(mode);
        bind(&mut app, "[bind]\nnew_file = [\"Ctrl+F7\"]\n");
        let head = head_of(Action::NewFile);
        assert!(!bar_has(&mut app, mode, &head));
        ctrl_down(&mut app);
        assert!(bar_has(&mut app, mode, &head), "{mode:?}");
        modifier(
            &mut app,
            ModifierKeyCode::LeftControl,
            KeyModifiers::NONE,
            KeyEventKind::Release,
        );
        assert!(!bar_has(&mut app, mode, &head), "{mode:?} released");
    }
}

#[test]
fn the_bar_shows_the_alt_labels_at_once_too() {
    let (_t, mut app) = app();
    let head = head_of(Action::TrashView);
    alt_down(&mut app);
    assert!(bar_has(&mut app, Mode::Classic, &head));
    alt_up(&mut app);
    assert!(!bar_has(&mut app, Mode::Classic, &head));
}

#[test]
fn two_held_modifiers_show_their_combination() {
    let (_t, mut app) = app();
    bind(&mut app, "[bind]\ncopy = [\"Ctrl+Shift+F5\"]\n");
    let mode = Mode::Classic;
    let head = head_of(Action::Copy);
    ctrl_down(&mut app);
    assert!(!bar_has(&mut app, mode, &head), "Ctrl alone");
    shift_down(&mut app);
    assert!(bar_has(&mut app, mode, &head), "Ctrl+Shift");
    shift_up(&mut app);
    assert!(!bar_has(&mut app, mode, &head), "back to Ctrl");
}

#[test]
fn without_release_events_the_bar_never_switches() {
    // a terminal without the keyboard protocol sends no modifier events
    let (_t, mut app) = app();
    let head = head_of(Action::NewFile);
    later(5_000);
    app.tick();
    assert!(!bar_has(&mut app, Mode::Classic, &head));
}

#[test]
fn a_key_without_shift_restores_the_bar_when_the_release_was_lost() {
    let (_t, mut app) = app();
    let head = head_of(Action::NewFile);
    shift_down(&mut app);
    assert!(bar_has(&mut app, Mode::Classic, &head));
    chord(&mut app, 'z', KeyModifiers::NONE);
    assert!(!bar_has(&mut app, Mode::Classic, &head));
}

#[test]
fn a_key_with_shift_keeps_the_bar_while_shift_is_held() {
    let (_t, mut app) = app();
    let head = head_of(Action::NewFile);
    shift_down(&mut app);
    app.handle_event(Event::Key(KeyEvent::new_with_kind(
        KeyCode::Down,
        SHIFT,
        KeyEventKind::Press,
    )));
    assert!(bar_has(&mut app, Mode::Classic, &head));
}

#[test]
fn the_bar_is_plain_while_a_dialog_has_the_keys() {
    let (_t, mut app) = app();
    let head = head_of(Action::NewFile);
    shift_down(&mut app);
    app.dialog = Some((
        Dialog::danger_choice("t", vec!["m".into()], "Delete", "Cancel"),
        PendingAction::Notice,
    ));
    assert!(!bar_has(&mut app, Mode::Classic, &head));
}

fn modifier_code(app: &mut App, code: ModifierKeyCode, down: bool) {
    let (mods, kind) = if down {
        (SHIFT, KeyEventKind::Press)
    } else {
        (KeyModifiers::NONE, KeyEventKind::Release)
    };
    modifier(app, code, mods, kind);
}

#[test]
fn releasing_one_shift_while_the_other_is_down_keeps_the_bar() {
    let (_t, mut app) = app();
    let head = head_of(Action::NewFile);
    modifier_code(&mut app, ModifierKeyCode::LeftShift, true);
    modifier_code(&mut app, ModifierKeyCode::RightShift, true);
    modifier_code(&mut app, ModifierKeyCode::LeftShift, false);
    assert!(bar_has(&mut app, Mode::Classic, &head));
    modifier_code(&mut app, ModifierKeyCode::RightShift, false);
    assert!(!bar_has(&mut app, Mode::Classic, &head));
}

#[test]
fn holding_shift_over_a_sticky_alt_list_shows_alt_shift() {
    let (_t, mut app) = app();
    bind(&mut app, "[bind]\ncopy = [\"Alt+Shift+F5\"]\n");
    let c = unbound_alt(&app);
    chord(&mut app, c, ALT);
    assert_eq!(shown(&app), Some(Mod::Alt));
    let head = head_of(Action::Copy);
    assert!(!bar_has(&mut app, Mode::Classic, &head));
    shift_down(&mut app);
    assert!(bar_has(&mut app, Mode::Classic, &head));
}

#[test]
fn an_unbound_legacy_ctrl_key_does_not_drop_the_held_ctrl() {
    // Ctrl+[ is turned into Esc before the list sees it; Ctrl is still down
    let (_t, mut app) = app();
    bind(&mut app, "[bind]\nnew_file = [\"Ctrl+F7\"]\n");
    let head = head_of(Action::NewFile);
    ctrl_down(&mut app);
    chord(&mut app, '[', CTRL);
    assert!(bar_has(&mut app, Mode::Classic, &head));
}

#[test]
fn focus_lost_restores_the_bar_and_the_held_state() {
    let (_t, mut app) = app();
    let head = head_of(Action::NewFile);
    shift_down(&mut app);
    alt_down(&mut app);
    later(HOLD_DELAY.as_millis() as u64);
    app.tick();
    assert!(app.handle_event(Event::FocusLost), "redraw");
    assert!(!bar_has(&mut app, Mode::Classic, &head));
    assert_eq!(shown(&app), None);
    later(5_000);
    assert!(!app.tick(), "no hold left to show");
}

#[test]
fn releasing_the_modifiers_after_a_suspend_clears_the_bar() {
    let (_t, mut app) = app();
    let head = head_of(Action::NewFile);
    shift_down(&mut app);
    app.release_modifiers();
    assert!(!bar_has(&mut app, Mode::Classic, &head));
}

/// The bar row at 100 columns in Korean, whole: slot positions, cell widths
/// (Hangul takes two) and the blank slots are all part of what is compared.
fn bar_snapshot(app: &mut App, mode: Mode) -> String {
    crate::i18n::with_lang(crate::i18n::Lang::Ko, || {
        app.set_mode(mode);
        bar_row(&draw_text(app, 100, 30), mode)
    })
}

#[test]
fn snapshot_the_plain_bar() {
    let (_t, mut app) = app();
    assert_eq!(
        bar_snapshot(&mut app, Mode::Classic),
        "2이름      │3보기      │4편집      │5복사      │6이동      │7새폴더    │8삭제      │9메뉴           "
    );
    assert_eq!(
        bar_snapshot(&mut app, Mode::Dev),
        "1도움     2이름     3보기     4편집     5복사     6이동     7새폴더   8삭제     9메뉴     10종료    "
    );
}

#[test]
fn snapshot_the_bar_with_shift_held() {
    let (_t, mut app) = app();
    shift_down(&mut app);
    assert_eq!(
        bar_snapshot(&mut app, Mode::Classic),
        "2          │3로그 따라…│4          │5          │6이름 변경 │7새 파일 (…│8영구 삭제…│9               "
    );
    assert_eq!(
        bar_snapshot(&mut app, Mode::Dev),
        "1         2         3로그 따… 4         5         6이름 변경7새 파일 …8영구 삭… 9         10종료 (c…"
    );
    shift_up(&mut app);
    assert_eq!(
        bar_snapshot(&mut app, Mode::Dev),
        "1도움     2이름     3보기     4편집     5복사     6이동     7새폴더   8삭제     9메뉴     10종료    "
    );
}

#[test]
fn snapshot_the_bar_with_ctrl_held_and_a_user_override() {
    let (_t, mut app) = app();
    bind(&mut app, "[bind]\nnew_file = [\"Ctrl+F7\"]\n");
    ctrl_down(&mut app);
    assert_eq!(
        bar_snapshot(&mut app, Mode::Classic),
        "2          │3          │4          │5          │6          │7새 파일 (…│8          │9               "
    );
    assert_eq!(
        bar_snapshot(&mut app, Mode::Dev),
        "1         2         3         4         5         6         7새 파일 …8         9         10        "
    );
}

#[test]
fn snapshot_the_bar_with_alt_and_shift_held() {
    let (_t, mut app) = app();
    bind(&mut app, "[bind]\ncopy = [\"Alt+Shift+F5\"]\n");
    alt_down(&mut app);
    shift_down(&mut app);
    assert_eq!(
        bar_snapshot(&mut app, Mode::Classic),
        "2          │3          │4          │5복사      │6          │7          │8          │9               "
    );
    assert_eq!(
        bar_snapshot(&mut app, Mode::Dev),
        "1         2         3         4         5복사     6         7         8         9         10        "
    );
}
