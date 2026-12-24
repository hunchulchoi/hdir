//! HDIR-323: a narrow screen shows one panel.

use super::docker_pane::later;
use super::*;
use crate::fail_box::Failure;
use crate::i18n::{Lang, with_lang};
use crate::panels_layout::Override;

/// Left: the fixture folder (.., adir, bdir, f.txt), cursor on `f.txt`.
/// Right: `adir` (inner.txt), cursor on it.
fn two_folders() -> (TempDir, App) {
    let (t, mut app) = fixture();
    let inner = t.path().join("adir");
    app.go_local_dir(1, inner);
    settle(&mut app);
    point(&mut app, 0, "f.txt");
    point(&mut app, 1, "inner.txt");
    (t, app)
}

fn point(app: &mut App, side: usize, name: &str) {
    let at = app.panels[side]
        .entries
        .iter()
        .position(|e| e.name == name)
        .unwrap_or_else(|| panic!("no {name}"));
    app.panels[side].cursor = at;
}

fn rows(app: &mut App, w: u16, h: u16) -> Vec<String> {
    draw_app(app, w, h)
}

fn screen(app: &mut App, w: u16, h: u16) -> String {
    rows(app, w, h).join("\n")
}

/// Which folders' lists are on screen: (left, right).
fn lists(text: &str) -> (bool, bool) {
    (text.contains("bdir"), text.contains("inner"))
}

/// The path line of the Classic screen.
fn path_line(app: &mut App, w: u16) -> String {
    rows(app, w, 20)[1].clone()
}

#[test]
fn seventy_nine_columns_show_the_active_panel_alone_with_its_side() {
    let (_t, mut app) = two_folders();
    let text = screen(&mut app, 79, 20);
    assert_eq!(lists(&text), (true, false), "{text}");
    assert!(path_line(&mut app, 79).starts_with(" 1/2 "), "{text}");
    press(&mut app, KeyCode::Tab);
    let text = screen(&mut app, 79, 20);
    assert_eq!(lists(&text), (false, true), "{text}");
    assert!(path_line(&mut app, 79).starts_with(" 2/2 "), "{text}");
}

#[test]
fn eighty_columns_show_both_panels_and_no_side_number() {
    let (_t, mut app) = two_folders();
    let text = screen(&mut app, 80, 20);
    assert_eq!(lists(&text), (true, true), "{text}");
    assert!(!text.contains("1/2"), "{text}");
}

#[test]
fn tab_at_60_columns_switches_the_panel_and_the_info_line_follows() {
    let (_t, mut app) = two_folders();
    // a folder on the left, a text file on the right: the line differs
    point(&mut app, 0, "adir");
    let info = |app: &mut App| rows(app, 60, 20)[19].clone();
    let left = info(&mut app);
    press(&mut app, KeyCode::Tab);
    let shown = screen(&mut app, 60, 20);
    let right = info(&mut app);
    assert_eq!(lists(&shown), (false, true), "{shown}");
    assert_ne!(left, right);
    point(&mut app, 1, "..");
    assert_ne!(info(&mut app), right, "the cursor of the panel shown");
}

#[test]
fn widening_brings_both_panels_back_as_they_were() {
    let (_t, mut app) = two_folders();
    app.panels[0]
        .selected
        .insert(std::ffi::OsString::from("adir"));
    let wide = screen(&mut app, 120, 20);
    let state = |app: &App| {
        app.panels
            .iter()
            .map(|p| (p.cwd.clone(), p.cursor, p.scroll, p.selected.clone()))
            .collect::<Vec<_>>()
    };
    let before = state(&app);
    screen(&mut app, 60, 20);
    assert_eq!(state(&app), before);
    assert_eq!(screen(&mut app, 120, 20), wide);
}

#[test]
fn quick_view_sits_beside_the_one_panel_at_70_columns() {
    let (_t, mut app) = two_folders();
    app.preview_debounce = Duration::ZERO;
    press_mods(&mut app, KeyCode::Char('q'), KeyModifiers::CONTROL);
    let text = screen(&mut app, 70, 20);
    assert_eq!(lists(&text), (true, false), "{text}");
    let path = path_line(&mut app, 70);
    assert!(path.starts_with(" 1/2 "), "{path}");
    assert!(
        path.contains("빠른 보기") || path.contains("Quick view"),
        "{path}"
    );
    // the right panel is active: the preview moves to the left half
    press(&mut app, KeyCode::Tab);
    let path = path_line(&mut app, 70);
    assert!(path.find("2/2").unwrap() > 30, "{path}");
    // under 60 there is no room for it
    let path = path_line(&mut app, 59);
    assert!(
        !path.contains("빠른 보기") && !path.contains("Quick view"),
        "{path}"
    );
}

#[test]
fn a_dev_screen_numbers_the_side_in_the_box_title() {
    let (_t, mut app) = two_folders();
    app.set_mode(crate::config::Mode::Dev);
    let shown = rows(&mut app, 70, 24);
    assert!(shown[1].starts_with("┌ 1/2 "), "{}", shown[1]);
    assert!(shown[1].ends_with('┐'), "one box, full width: {}", shown[1]);
    assert_eq!(shown[1].matches('┌').count(), 1);
    let shown = rows(&mut app, 80, 24);
    assert!(!shown[1].contains("1/2"), "{}", shown[1]);
}

#[test]
fn the_trash_view_is_numbered_too() {
    let (t, mut app) = fixture();
    let _ = t;
    app.trash_views[0] = Some(TrashView::new(app.panels[0].cwd.clone()));
    assert!(path_line(&mut app, 70).starts_with(" 1/2 "));
}

#[test]
fn the_leader_menu_shows_one_panel_on_a_wide_screen_and_two_again() {
    let (_t, mut app) = two_folders();
    screen(&mut app, 120, 20);
    type_text(&mut app, "\\vp");
    assert_eq!(app.panel_count, Override::One);
    assert_eq!(lists(&screen(&mut app, 120, 20)), (true, false));
    type_text(&mut app, "\\vp");
    assert_eq!(app.panel_count, Override::Auto);
    assert_eq!(lists(&screen(&mut app, 120, 20)), (true, true));
}

#[test]
fn the_leader_menu_shows_two_panels_on_a_narrow_screen() {
    let (_t, mut app) = two_folders();
    screen(&mut app, 60, 20);
    type_text(&mut app, "\\vp");
    assert_eq!(app.panel_count, Override::Two);
    assert_eq!(lists(&screen(&mut app, 60, 20)), (true, true));
}

#[test]
fn the_trash_menu_has_the_toggle() {
    let (_t, mut app) = fixture();
    screen(&mut app, 120, 20);
    app.trash_views[0] = Some(TrashView::new(app.panels[0].cwd.clone()));
    type_text(&mut app, "\\p");
    assert_eq!(app.panel_count, Override::One);
}

#[test]
fn threshold_zero_keeps_two_panels() {
    let (_t, mut app) = two_folders();
    app.settings.ui.single_panel_width = 0;
    assert_eq!(lists(&screen(&mut app, 60, 20)), (true, true));
}

#[test]
fn the_config_file_sets_the_width() {
    let (_t, mut app) = configured("[ui]\nsingle_panel_width = 100\n", None);
    assert!(path_line(&mut app, 99).starts_with(" 1/2 "));
    assert!(!path_line(&mut app, 100).contains("1/2"));
}

#[test]
fn connecting_a_side_that_is_not_shown_shows_it_first() {
    let (_t, mut app) = two_folders();
    screen(&mut app, 60, 20);
    app.panel_action(Action::ConnectRight);
    assert_eq!(app.active, 1);
    assert!(app.menu.is_some());
    press(&mut app, KeyCode::Esc);
    app.panel_action(Action::ConnectLeft);
    assert_eq!(app.active, 0);
    // both on screen: the focus stays
    press(&mut app, KeyCode::Esc);
    screen(&mut app, 100, 20);
    app.panel_action(Action::ConnectRight);
    assert_eq!(app.active, 0);
}

#[test]
fn side_panes_take_the_whole_screen_below_the_width() {
    for action in [Action::Monitor, Action::DiskUsage, Action::FollowLog] {
        let (_t, mut app) = two_folders();
        screen(&mut app, 70, 20);
        app.panel_action(action);
        let text = screen(&mut app, 70, 20);
        let full = app.monitor_full() || app.du_full() || app.follow_full();
        assert!(full, "{action:?}: {text}");
        assert!(
            !text.contains("bdir") || action == Action::DiskUsage,
            "{action:?}: {text}"
        );
        // beside the panel from the threshold up
        screen(&mut app, 80, 20);
        let full = app.monitor_full() || app.du_full() || app.follow_full();
        assert!(!full, "{action:?}");
    }
}

#[test]
fn a_pane_makes_way_for_the_command_line_in_one_panel_mode() {
    let (_t, mut app) = two_folders();
    screen(&mut app, 70, 20);
    app.panel_action(Action::Monitor);
    press(&mut app, KeyCode::Tab);
    assert!(app.monitor_full(), "the whole screen without an input line");
    app.cmdline = Some(CmdLine::with_text("ls".into()));
    assert!(!app.monitor_full());
    let text = screen(&mut app, 70, 20);
    assert_eq!(lists(&text), (true, false), "{text}");
}

#[test]
fn file_compare_names_both_files_on_a_narrow_screen() {
    let (t, mut app) = two_folders();
    fs::write(t.path().join("adir/theirs.txt"), "y\n").unwrap();
    app.panels[1].reload();
    settle(&mut app);
    point(&mut app, 1, "theirs.txt");
    screen(&mut app, 60, 20);
    app.panel_action(Action::CompareFiles);
    let text = screen(&mut app, 60, 20);
    assert!(
        text.contains("f.txt") && text.contains("theirs.txt"),
        "{text}"
    );
}

#[test]
fn checksum_compare_says_which_files_before_it_is_done_in_one_panel_mode() {
    for (w, named) in [(60, true), (100, false)] {
        let (_t, mut app) = two_folders();
        screen(&mut app, w, 20);
        app.panel_action(Action::CompareChecksum);
        let status = app.status.clone().unwrap_or_default();
        assert_eq!(status.contains("f.txt ↔ inner.txt"), named, "{w}: {status}");
    }
}

#[test]
fn a_view_over_the_other_panel_puts_the_names_in_the_checksum_status() {
    let (_t, mut app) = two_folders();
    screen(&mut app, 100, 20);
    press_mods(&mut app, KeyCode::Char('q'), KeyModifiers::CONTROL);
    screen(&mut app, 100, 20);
    app.panel_action(Action::CompareChecksum);
    let status = app.status.clone().unwrap_or_default();
    assert!(status.contains("f.txt ↔ inner.txt"), "{status}");
}

#[test]
fn a_pair_applied_under_a_quick_view_names_both_folders() {
    let (_t, _cfg, mut app, l, r) = pair_app();
    let root = app.panels[0].cwd.parent().unwrap().to_path_buf();
    app.favorites =
        crate::places::Hotlist::from_entries(vec![crate::places::HotEntry::pair(&l, &r, None)]);
    app.go_local_dir(0, root.clone());
    app.go_local_dir(1, root);
    settle(&mut app);
    screen(&mut app, 100, 20);
    press_mods(&mut app, KeyCode::Char('q'), KeyModifiers::CONTROL);
    screen(&mut app, 100, 20);
    press(&mut app, KeyCode::F(11));
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    settle_pair(&mut app);
    let status = app.status.clone().unwrap_or_default();
    assert!(status.contains('⇄'), "{status}");
}

#[test]
fn long_names_in_the_checksum_status_leave_the_hidden_one_on_screen() {
    let (t, mut app) = two_folders();
    let mine = format!("{}.txt", "a".repeat(80));
    let theirs = format!("{}-theirs.txt", "b".repeat(80));
    fs::write(t.path().join(&mine), "x").unwrap();
    fs::write(t.path().join("adir").join(&theirs), "y").unwrap();
    for p in &mut app.panels {
        p.reload();
    }
    settle(&mut app);
    point(&mut app, 0, &mine);
    point(&mut app, 1, &theirs);
    screen(&mut app, 60, 20);
    app.panel_action(Action::CompareChecksum);
    let status = rows(&mut app, 60, 20)[18].clone();
    assert!(status.contains("-theirs.txt"), "{status}");
}

#[test]
fn a_pair_applied_in_one_panel_mode_names_both_folders() {
    for (w, named) in [(60, true), (100, false)] {
        let (_t, _cfg, mut app, l, r) = pair_app();
        let root = app.panels[0].cwd.parent().unwrap().to_path_buf();
        app.favorites =
            crate::places::Hotlist::from_entries(vec![crate::places::HotEntry::pair(&l, &r, None)]);
        app.go_local_dir(0, root.clone());
        app.go_local_dir(1, root);
        settle(&mut app);
        screen(&mut app, w, 20);
        press(&mut app, KeyCode::F(11));
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Enter);
        settle_pair(&mut app);
        let status = app.status.clone().unwrap_or_default();
        assert_eq!(status.contains('⇄'), named, "{w}: {status}");
        if named {
            assert!(status.contains("a dir") && status.contains("한글 it's"));
        }
    }
}

// ---- questions that name the hidden folder ----

/// The text inside the box's side borders.
fn box_text(app: &mut App, w: u16, h: u16) -> String {
    rows(app, w, h)
        .iter()
        .filter_map(|r| r.split('│').nth(1).map(str::to_string))
        .collect()
}

/// The right panel in a folder whose path never fits the input line of a
/// 60 column box.
fn long_folder(t: &TempDir, app: &mut App) -> PathBuf {
    let long = t.path().join(format!("긴 folder {}", "x".repeat(60)));
    fs::create_dir(&long).unwrap();
    app.go_local_dir(1, long.clone());
    settle(app);
    app.panels[1].cwd.clone()
}

#[test]
fn the_copy_and_move_questions_name_the_hidden_folder_from_its_start() {
    for code in [KeyCode::F(5), KeyCode::F(6)] {
        let (t, mut app) = two_folders();
        let target = long_folder(&t, &mut app);
        screen(&mut app, 60, 20);
        press(&mut app, code);
        let inside = squeezed(&box_text(&mut app, 60, 20));
        let whole = squeezed(&crate::platform::shown(&target));
        assert!(inside.contains(&whole), "{code:?}: {inside}");
    }
}

#[test]
fn with_the_other_panel_on_screen_the_copy_question_is_as_before() {
    let (t, mut app) = two_folders();
    let target = long_folder(&t, &mut app);
    screen(&mut app, 120, 20);
    // (after `two_folders`, which reads no config: the language is pinned)
    with_lang(Lang::En, || press(&mut app, KeyCode::F(5)));
    let Some((Dialog::Input { prompt, value, .. }, _)) = &app.dialog else {
        panic!("no question: {:?}", app.status);
    };
    assert_eq!(prompt, "f.txt → target path:");
    assert_eq!(value, &crate::platform::shown(&target));
}

// (Windows local panels make no links)
#[cfg(unix)]
#[test]
fn the_symlink_question_names_the_hidden_folder_at_60_columns() {
    let (_t, mut app) = two_folders();
    screen(&mut app, 60, 20);
    app.panel_action(Action::MakeSymlink);
    let inside = squeezed(&box_text(&mut app, 60, 20));
    assert!(inside.contains("/adir)"), "{inside}");
}

// ---- alias `{other}` ----

const ODD: &str = "빈 칸 it's";

/// The shell, and a copy and a listing it takes placeholders in.
const SHELL: &str = if cfg!(windows) { "pwsh" } else { "/bin/sh" };
const COPY: &str = if cfg!(windows) {
    "Copy-Item {file} {other}"
} else {
    "cp {file} {other}"
};
const LIST: &str = if cfg!(windows) {
    "Get-ChildItem {dir}"
} else {
    "ls {dir}"
};

/// Two folders, the right one with a space, 한글 and a quote in its name, and
/// the alias `send` that uses it.
fn alias_setup() -> (TempDir, TempDir, App, PathBuf) {
    let (t, mut app) = fixture();
    let cfg = tempfile::tempdir().unwrap();
    app.configure(Some(cfg.path().to_path_buf()), None);
    app.palette_paste_gap = Duration::ZERO;
    let other = app.panels[0].cwd.join(ODD);
    fs::create_dir(&other).unwrap();
    app.go_local_dir(1, other.clone());
    settle(&mut app);
    point(&mut app, 0, "f.txt");
    app.shell_path = OsString::from(SHELL);
    app.aliases.add("send", COPY).unwrap();
    app.aliases.add("here", LIST).unwrap();
    (t, cfg, app, other)
}

fn run_line(app: &mut App, line: &str) {
    // the question's wait counts from the test's clock, not from how long
    // the setup took
    later(app);
    press(app, KeyCode::Char(':'));
    type_text(app, line);
    press(app, KeyCode::Enter);
}

fn job(app: &mut App) -> Option<String> {
    app.pending_shell.take().and_then(|j| j.cmd)
}

/// What `send -v` stands for now, quoted as the product quotes for this
/// platform's shell. Taken while the cursor is on `f.txt`.
fn expected(app: &App) -> String {
    let line = crate::aliases::expand_template(COPY, &app.alias_context()).unwrap();
    assert!(line.contains("f.txt") && line.contains("빈 칸"), "{line}");
    format!("{line} -v")
}

/// The text without borders and blanks: a wrapped command reads as one.
fn squeezed(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_whitespace() && !"│║╔╗╚╝═─┌┐└┘".contains(*c))
        .collect()
}

#[test]
fn an_alias_with_other_shows_the_command_first_in_one_panel_mode() {
    let (_t, _cfg, mut app, _other) = alias_setup();
    screen(&mut app, 60, 30);
    run_line(&mut app, "send -v");
    assert_eq!(job(&mut app), None, "not yet");
    let Some((Dialog::Choice { selected, .. }, PendingAction::RunAlias { .. })) = &app.dialog
    else {
        panic!("no question: {:?}", app.status);
    };
    assert_eq!(*selected, 0, "Run is highlighted");
    let text = screen(&mut app, 60, 30);
    let line = expected(&app);
    let want = squeezed(&line);
    // the box's text stands between its borders, panel cells around it
    let inside: String = rows(&mut app, 60, 30)
        .iter()
        .filter_map(|r| r.split('│').nth(1).map(str::to_string))
        .collect();
    assert!(squeezed(&inside).contains(&want), "{want}\n{text}");
    later(&mut app);
    press(&mut app, KeyCode::Enter);
    assert_eq!(job(&mut app), Some(line));
}

#[test]
fn a_held_or_hasty_enter_does_not_run_the_command() {
    let (_t, _cfg, mut app, _other) = alias_setup();
    screen(&mut app, 60, 30);
    later(&mut app);
    let line = expected(&app);
    run_line(&mut app, "send -v");
    // the Enter that opened the question, again at once
    press(&mut app, KeyCode::Enter);
    assert_eq!(job(&mut app), None);
    assert!(app.dialog.is_some());
    assert!(app.status.is_some(), "says why");
    later(&mut app);
    app.handle_key(key(KeyCode::Enter, KeyEventKind::Repeat));
    assert_eq!(job(&mut app), None);
    later(&mut app);
    press(&mut app, KeyCode::Enter);
    assert_eq!(job(&mut app), Some(line));
}

/// A clock the test sets, in milliseconds.
fn at(app: &mut App, ms: u64) {
    thread_local! {
        static BASE: Instant = Instant::now();
        static MS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    }
    fn mono() -> Instant {
        BASE.with(|b| *b) + Duration::from_millis(MS.with(|m| m.get()))
    }
    app.mono = mono;
    app.mono_epoch = BASE.with(|b| *b);
    MS.with(|m| m.set(ms));
}

/// macOS does not tell iTerm's repeats apart from presses, and the first one
/// comes later than a red question's wait.
#[test]
fn a_held_enter_keeps_putting_the_alias_off() {
    let (_t, _cfg, mut app, _other) = alias_setup();
    screen(&mut app, 60, 30);
    let line = expected(&app);
    let opened = 10_000;
    at(&mut app, opened);
    press(&mut app, KeyCode::Char(':'));
    type_text(&mut app, "send -v");
    press(&mut app, KeyCode::Enter);
    assert!(app.dialog.is_some(), "asked: {:?}", app.status);
    let mut now = opened + 375;
    for gap in [0, 30, 80, 33, 70, 45].iter().cycle().take(60) {
        now += gap;
        at(&mut app, now);
        app.status = None;
        press(&mut app, KeyCode::Enter);
        assert_eq!(job(&mut app), None, "{} ms after it opened", now - opened);
        assert!(app.status.is_some(), "says why");
    }
    // let go: the wait counts from the last one
    at(&mut app, now + 699);
    press(&mut app, KeyCode::Enter);
    assert_eq!(job(&mut app), None);
    at(&mut app, now + 699 + 700);
    press(&mut app, KeyCode::Enter);
    assert_eq!(job(&mut app), Some(line));
}

#[test]
fn cancelling_runs_nothing() {
    let (_t, _cfg, mut app, _other) = alias_setup();
    screen(&mut app, 60, 30);
    run_line(&mut app, "send");
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Enter);
    assert!(app.dialog.is_none());
    assert_eq!(job(&mut app), None);
}

#[test]
fn the_confirmed_text_runs_as_shown_and_is_not_expanded_again() {
    let (_t, _cfg, mut app, _other) = alias_setup();
    screen(&mut app, 60, 30);
    let line = expected(&app);
    run_line(&mut app, "send -v");
    assert!(app.dialog.is_some(), "asked: {:?}", app.status);
    // the cursor moves under the question: what was shown is what runs
    point(&mut app, 0, "adir");
    let history = format!("{:?}", app.cmd_history);
    later(&mut app);
    press(&mut app, KeyCode::Enter);
    assert_eq!(job(&mut app), Some(line));
    // nothing typed it again
    assert_eq!(format!("{:?}", app.cmd_history), history);
}

#[test]
fn no_question_with_both_panels_on_screen_or_without_other() {
    let (_t, _cfg, mut app, _other) = alias_setup();
    screen(&mut app, 100, 30);
    let line = expected(&app);
    run_line(&mut app, "send -v");
    assert!(app.dialog.is_none());
    assert_eq!(job(&mut app), Some(line));
    screen(&mut app, 60, 30);
    run_line(&mut app, "here");
    assert!(app.dialog.is_none());
    assert!(job(&mut app).is_some());
    // typed by hand, not an alias
    run_line(&mut app, "echo {other}");
    assert_eq!(job(&mut app), Some("echo {other}".to_string()));
}

#[test]
fn a_quick_view_over_the_other_panel_asks_too() {
    let (_t, _cfg, mut app, _other) = alias_setup();
    screen(&mut app, 100, 30);
    press_mods(&mut app, KeyCode::Char('q'), KeyModifiers::CONTROL);
    screen(&mut app, 100, 30);
    run_line(&mut app, "send");
    assert!(app.dialog.is_some(), "asked");
    assert_eq!(job(&mut app), None);
}

#[test]
fn a_side_pane_over_the_other_panel_asks_too() {
    for action in [Action::Monitor, Action::DiskUsage, Action::FollowLog] {
        let (_t, _cfg, mut app, _other) = alias_setup();
        screen(&mut app, 100, 30);
        app.panel_action(action);
        screen(&mut app, 100, 30);
        // the pane stays beside the panel; the keys go back to the panel
        // (a log follow leaves them there)
        if action != Action::FollowLog {
            press(&mut app, KeyCode::Tab);
        }
        run_line(&mut app, "send");
        assert!(app.dialog.is_some(), "{action:?}: {:?}", app.status);
        assert_eq!(job(&mut app), None, "{action:?}");
    }
}

#[test]
fn a_trash_list_over_the_other_panel_asks_too() {
    let (_t, _cfg, mut app, other) = alias_setup();
    screen(&mut app, 120, 30);
    app.trash_views[1] = Some(TrashView::new(other));
    screen(&mut app, 120, 30);
    run_line(&mut app, "send");
    assert!(app.dialog.is_some(), "asked");
    assert_eq!(job(&mut app), None);
}

/// A name may hold what a box cannot show (Windows allows no control
/// characters in names).
#[cfg(unix)]
#[test]
fn the_question_writes_out_what_would_not_show_and_runs_the_name_as_it_is() {
    let (t, _cfg, mut app, _other) = alias_setup();
    let name = "a\nb\tc\u{202e}d  e";
    fs::write(t.path().join(name), "x").unwrap();
    app.panels[0].reload();
    settle(&mut app);
    point(&mut app, 0, name);
    screen(&mut app, 60, 30);
    let line = crate::aliases::expand_template(COPY, &app.alias_context()).unwrap();
    run_line(&mut app, "send");
    let Some((Dialog::Choice { message, .. }, _)) = &app.dialog else {
        panic!("no question: {:?}", app.status);
    };
    assert!(message[1].contains(r"a\nb\tc\u{202e}d  e"), "{message:?}");
    assert!(!message[1].contains('?'), "{message:?}");
    later(&mut app);
    press(&mut app, KeyCode::Enter);
    assert_eq!(job(&mut app), Some(line));
}

#[test]
fn an_alias_that_cannot_be_expanded_only_says_why() {
    let (_t, _cfg, mut app, _other) = alias_setup();
    screen(&mut app, 60, 30);
    app.shell_path = OsString::from("cmd.exe");
    run_line(&mut app, "send");
    assert!(app.dialog.is_none() && app.status.is_some());
    assert_eq!(job(&mut app), None);
}

#[test]
fn a_panel_that_changed_under_the_question_runs_nothing() {
    with_lang(Lang::En, || {
        let (t, _cfg, mut app, _other) = alias_setup();
        screen(&mut app, 60, 30);
        run_line(&mut app, "send");
        app.go_local_dir(1, t.path().join("bdir"));
        settle(&mut app);
        later(&mut app);
        press(&mut app, KeyCode::Enter);
        assert_eq!(job(&mut app), None);
        assert_eq!(app.status.as_deref(), Some(panels_changed_msg()));
    });
}

#[test]
fn a_command_that_does_not_fit_the_screen_is_not_run() {
    let (_t, _cfg, mut app, other) = alias_setup();
    // too long wherever the temp folder is
    let long = other.join("long-".repeat(24));
    fs::create_dir(&long).unwrap();
    app.go_local_dir(1, long);
    settle(&mut app);
    screen(&mut app, 30, 7);
    run_line(&mut app, "send");
    screen(&mut app, 30, 7);
    later(&mut app);
    // (set after `configure`, which picks the language of the system)
    with_lang(Lang::En, || {
        press(&mut app, KeyCode::Enter);
        assert_eq!(job(&mut app), None);
        assert_eq!(
            app.status.as_deref(),
            Some("Terminal too small to confirm: make the window bigger")
        );
    });
    assert!(app.dialog.is_some(), "still asking");
    press(&mut app, KeyCode::Esc);
    assert!(app.dialog.is_none());
}

// ---- with the failure box and the host name ----

#[test]
fn the_failure_box_is_whole_on_a_one_panel_screen() {
    with_lang(Lang::En, || {
        let (_t, mut app) = two_folders();
        screen(&mut app, 50, 20);
        let now = (app.mono)();
        app.fail_box.push(
            Failure::new("Copy failed", "1 item", vec!["a dir: denied".into()]),
            now,
        );
        let shown = rows(&mut app, 50, 20);
        let text = shown.join("\n");
        assert!(text.contains("Copy failed"), "{text}");
        assert!(text.contains("a dir: denied"), "{text}");
        assert!(shown[1].starts_with(" 1/2 "), "{text}");
        // the box spans the whole screen, over the one panel
        let top = shown.iter().find(|r| r.contains("Copy failed")).unwrap();
        assert!(top.starts_with('┌') && top.ends_with('┐'), "{top}");
    });
}

#[test]
fn the_host_name_still_gives_way_to_the_keys() {
    let (_t, mut app) = two_folders();
    app.set_host(crate::host_name::Host::new("macOS", "mybox"));
    let top = rows(&mut app, 79, 20)[0].clone();
    assert!(top.contains("mybox"), "{top}");
    let top = rows(&mut app, 30, 20)[0].clone();
    assert!(!top.contains("mybox"), "{top}");
}
