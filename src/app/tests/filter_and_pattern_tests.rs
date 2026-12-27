use super::*;

/// `.., adir, bdir, a.rs, B.RS, c.md, f.txt, 한글 파일.rs`
fn files_app() -> (TempDir, App) {
    let (t, mut app) = fixture();
    for n in ["a.rs", "B.RS", "c.md", "한글 파일.rs"] {
        fs::write(t.path().join(n), "x").unwrap();
    }
    app.panels[0].reload();
    (t, app)
}

fn shown(app: &App) -> Vec<String> {
    app.panels[0]
        .entries
        .iter()
        .map(|e| e.name.clone())
        .collect()
}

fn ctrl_f(app: &mut App) {
    press_mods(app, KeyCode::Char('f'), KeyModifiers::CONTROL);
}

fn type_text(app: &mut App, text: &str) {
    for c in text.chars() {
        press(app, KeyCode::Char(c));
    }
}

#[test]
fn typing_narrows_the_list_live_and_enter_keeps_it() {
    let (_t, mut app) = files_app();
    ctrl_f(&mut app);
    assert!(app.filter_input.is_some());
    type_text(&mut app, "rs");
    assert_eq!(
        shown(&app),
        ["..", "a.rs", "B.RS", "한글 파일.rs"],
        "folders without rs are gone too"
    );
    press(&mut app, KeyCode::Backspace);
    // `r` alone: adir, bdir and the three .rs files
    assert_eq!(
        shown(&app),
        ["..", "adir", "bdir", "a.rs", "B.RS", "한글 파일.rs"]
    );
}

#[test]
fn enter_closes_the_input_and_keeps_the_filter() {
    let (_t, mut app) = files_app();
    ctrl_f(&mut app);
    type_text(&mut app, "*.md");
    assert_eq!(shown(&app), ["..", "c.md"]);
    press(&mut app, KeyCode::Enter);
    assert!(app.filter_input.is_none());
    assert_eq!(shown(&app), ["..", "c.md"]);
    // keys act on the list again
    press(&mut app, KeyCode::Down);
    assert_eq!(name_at(&app, 0), "c.md");
}

#[test]
fn esc_clears_the_filter_and_restores_the_list() {
    let (_t, mut app) = files_app();
    let full = shown(&app);
    ctrl_f(&mut app);
    type_text(&mut app, "md");
    press(&mut app, KeyCode::Esc);
    assert!(app.filter_input.is_none());
    assert_eq!(app.panels[0].filter(), None);
    assert_eq!(shown(&app), full);
}

#[test]
fn the_filter_key_again_reopens_with_the_current_text() {
    let (_t, mut app) = files_app();
    ctrl_f(&mut app);
    type_text(&mut app, "md");
    press(&mut app, KeyCode::Enter);
    press_mods(&mut app, KeyCode::Char('f'), KeyModifiers::ALT);
    assert_eq!(app.filter_input.as_ref().unwrap().value, "md");
    press(&mut app, KeyCode::Backspace);
    press(&mut app, KeyCode::Backspace);
    assert_eq!(app.panels[0].filter(), None, "empty text = no filter");
    press(&mut app, KeyCode::Enter);
    assert_eq!(shown(&app).len(), 8);
}

#[test]
fn the_title_and_the_input_line_show_the_filter() {
    let (_t, mut app) = files_app();
    ctrl_f(&mut app);
    type_text(&mut app, "rs");
    let text = draw_text(&mut app, 100, 24);
    assert!(
        text.contains("필터: rs") || text.contains("Filter: rs"),
        "input line: {text}"
    );
    assert!(
        text.contains("[필터: rs]") || text.contains("[filter: rs]"),
        "title: {text}"
    );
    press(&mut app, KeyCode::Enter);
    let text = draw_text(&mut app, 100, 24);
    assert!(!text.contains("Filter: rs") && !text.contains("필터: rs "));
    assert!(text.contains("[필터: rs]") || text.contains("[filter: rs]"));
}

#[test]
fn arrow_keys_move_the_cursor_while_typing() {
    let (_t, mut app) = files_app();
    ctrl_f(&mut app);
    type_text(&mut app, "rs");
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    assert_eq!(name_at(&app, 0), "B.RS");
    assert!(app.filter_input.is_some());
}

#[test]
fn entering_a_folder_clears_the_filter_and_a_reload_keeps_it() {
    let (t, mut app) = files_app();
    ctrl_f(&mut app);
    type_text(&mut app, "d");
    press(&mut app, KeyCode::Enter);
    assert_eq!(shown(&app), ["..", "adir", "bdir", "c.md"]);
    fs::create_dir(t.path().join("ddir")).unwrap();
    fs::write(t.path().join("zz.rs"), "x").unwrap();
    app.reload_both();
    settle(&mut app);
    assert_eq!(shown(&app), ["..", "adir", "bdir", "ddir", "c.md"]);
    cursor_to(&mut app, "adir");
    press(&mut app, KeyCode::Enter);
    settle(&mut app);
    assert_eq!(app.panels[0].filter(), None);
    assert_eq!(shown(&app), ["..", "inner.txt"]);
}

fn selected(app: &App) -> Vec<String> {
    let mut v: Vec<String> = app.panels[0]
        .selected
        .iter()
        .map(|n| n.to_string_lossy().into_owned())
        .collect();
    v.sort();
    v
}

#[test]
fn typing_a_glob_does_not_lose_the_selection_on_the_way() {
    let (t, mut app) = files_app();
    fs::write(t.path().join("d.md"), "x").unwrap();
    app.panels[0].reload();
    for n in ["c.md", "d.md"] {
        cursor_to(&mut app, n);
        press(&mut app, KeyCode::Char(' '));
    }
    ctrl_f(&mut app);
    for (i, c) in "*.md".chars().enumerate() {
        press(&mut app, KeyCode::Char(c));
        assert_eq!(selected(&app), ["c.md", "d.md"], "after {i} chars");
    }
    press(&mut app, KeyCode::Enter);
    assert_eq!(selected(&app), ["c.md", "d.md"]);
}

#[test]
fn esc_keeps_the_selection_and_enter_drops_what_is_hidden() {
    let (_t, mut app) = files_app();
    cursor_to(&mut app, "a.rs");
    press(&mut app, KeyCode::Char(' '));
    ctrl_f(&mut app);
    type_text(&mut app, "md");
    assert_eq!(selected(&app), ["a.rs"], "untouched while typing");
    press(&mut app, KeyCode::Esc);
    assert_eq!(selected(&app), ["a.rs"]);
    assert_eq!(shown(&app).len(), 8);
    ctrl_f(&mut app);
    type_text(&mut app, "md");
    press(&mut app, KeyCode::Enter);
    assert!(selected(&app).is_empty(), "a.rs is not shown: dropped");
}

#[test]
fn a_reload_while_typing_keeps_the_hidden_selection_and_after_enter_prunes() {
    let (_t, mut app) = files_app();
    cursor_to(&mut app, "a.rs");
    press(&mut app, KeyCode::Char(' '));
    ctrl_f(&mut app);
    type_text(&mut app, "md");
    app.panels[0].reload();
    assert_eq!(selected(&app), ["a.rs"]);
    press(&mut app, KeyCode::Enter);
    app.panels[0].selected.insert("a.rs".into());
    app.panels[0].reload();
    assert!(
        selected(&app).is_empty(),
        "a committed filter prunes on reload"
    );
}

#[test]
fn switching_the_active_panel_ends_typing_and_prunes_the_old_panel() {
    let (_t, mut app) = files_app();
    cursor_to(&mut app, "a.rs");
    press(&mut app, KeyCode::Char(' '));
    ctrl_f(&mut app);
    type_text(&mut app, "md");
    assert_eq!(selected(&app), ["a.rs"]);
    // what a finished connect does to the active panel
    app.active = 1;
    app.tick();
    assert!(app.filter_input.is_none());
    assert!(!app.panels[0].editing);
    assert!(selected(&app).is_empty(), "hidden items left the selection");
    app.panels[0].reload();
    assert!(selected(&app).is_empty());
    assert_eq!(
        app.panels[0].filter(),
        Some("md"),
        "the filter itself stays"
    );
}

#[test]
fn the_input_closes_when_its_panel_lands_in_another_folder() {
    let (t, mut app) = files_app();
    ctrl_f(&mut app);
    type_text(&mut app, "md");
    // a load started before Ctrl+F lands on the same panel
    let sub = t.path().join("sub");
    fs::create_dir(&sub).unwrap();
    let to = app.panels[0].cwd.join("sub");
    app.panels[0].set_location(crate::vfs::Location::Local, to);
    app.panels[0].reload();
    app.tick();
    assert!(
        app.filter_input.is_none(),
        "no stale text over the new folder"
    );
    assert_eq!(app.panels[0].filter(), None);
    press(&mut app, KeyCode::Char('x'));
    assert_eq!(app.panels[0].filter(), None, "keys are panel keys again");
}

#[test]
fn a_blank_filter_does_not_wipe_the_selection_on_reload() {
    let (_t, mut app) = files_app();
    cursor_to(&mut app, "a.rs");
    press(&mut app, KeyCode::Char(' '));
    ctrl_f(&mut app);
    press(&mut app, KeyCode::Char(' '));
    app.panels[0].reload();
    assert_eq!(selected(&app), ["a.rs"]);
    press(&mut app, KeyCode::Esc);
    app.panels[0].reload();
    assert_eq!(selected(&app), ["a.rs"]);
}

#[test]
fn a_window_that_opens_meanwhile_gets_the_keys_and_closes_the_input() {
    let (_t, mut app) = files_app();
    cursor_to(&mut app, "a.rs");
    press(&mut app, KeyCode::Char(' '));
    ctrl_f(&mut app);
    type_text(&mut app, "md");
    // e.g. an overwrite question from a running copy
    app.dialog = Some((
        Dialog::input("t", "p", ""),
        PendingAction::SelectPattern { select: true },
    ));
    press(&mut app, KeyCode::Char('x'));
    assert!(app.filter_input.is_none());
    assert_eq!(app.panels[0].filter(), Some("md"), "not edited by the key");
    assert!(matches!(
        app.dialog,
        Some((Dialog::Input { ref value, .. }, _)) if value == "x"
    ));
    assert!(!app.panels[0].editing);
    assert!(selected(&app).is_empty());
}

#[test]
fn ctrl_a_selects_everything_in_the_panel_and_again_clears_it() {
    let (_t, mut app) = files_app();
    press_mods(&mut app, KeyCode::Char('a'), KeyModifiers::CONTROL);
    let shown = app.panels[0]
        .entries
        .iter()
        .filter(|e| e.name != "..")
        .count();
    assert!(shown > 0);
    assert_eq!(app.panels[0].selected.len(), shown);
    assert!(app.status.is_some(), "the count is said");
    press_mods(&mut app, KeyCode::Char('a'), KeyModifiers::CONTROL);
    assert!(app.panels[0].selected.is_empty());
}

#[test]
fn plus_selects_by_pattern_minus_unselects_star_inverts() {
    let (_t, mut app) = files_app();
    press(&mut app, KeyCode::Char('+'));
    assert!(matches!(
        app.dialog,
        Some((Dialog::Input { ref value, .. }, PendingAction::SelectPattern { select: true }))
            if value == "*"
    ));
    // replace the initial `*`
    press(&mut app, KeyCode::Backspace);
    type_text(&mut app, "*.rs");
    press(&mut app, KeyCode::Enter);
    let mut sel: Vec<String> = app.panels[0]
        .selected
        .iter()
        .map(|n| n.to_string_lossy().into_owned())
        .collect();
    sel.sort();
    assert_eq!(sel, ["B.RS", "a.rs", "한글 파일.rs"]);
    let text = draw_text(&mut app, 100, 24);
    assert!(
        text.contains("3개 선택") || text.contains("3 selected"),
        "{text}"
    );
    // unselect one with `-`
    press(&mut app, KeyCode::Char('-'));
    press(&mut app, KeyCode::Backspace);
    type_text(&mut app, "b.rs");
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.panels[0].selected.len(), 2);
    // `*` swaps files: c.md and f.txt come in, the two others go
    press(&mut app, KeyCode::Char('*'));
    let mut sel: Vec<String> = app.panels[0]
        .selected
        .iter()
        .map(|n| n.to_string_lossy().into_owned())
        .collect();
    sel.sort();
    assert_eq!(sel, ["B.RS", "c.md", "f.txt"]);
}

#[test]
fn pattern_dialog_escape_changes_nothing_and_folders_need_a_slash() {
    let (_t, mut app) = files_app();
    press(&mut app, KeyCode::Char('+'));
    press(&mut app, KeyCode::Esc);
    assert!(app.dialog.is_none() && app.panels[0].selected.is_empty());
    press(&mut app, KeyCode::Char('+'));
    press(&mut app, KeyCode::Enter); // `*`
    assert!(
        !app.panels[0]
            .selected
            .contains(std::ffi::OsStr::new("adir"))
    );
    press(&mut app, KeyCode::Char('+'));
    press(&mut app, KeyCode::Backspace);
    type_text(&mut app, "a*/");
    press(&mut app, KeyCode::Enter);
    assert!(
        app.panels[0]
            .selected
            .contains(std::ffi::OsStr::new("adir"))
    );
}

#[test]
fn delete_after_filtering_leaves_out_what_is_hidden() {
    let (t, mut app) = files_app();
    press(&mut app, KeyCode::Char('+'));
    press(&mut app, KeyCode::Enter); // every file
    assert_eq!(app.panels[0].selected.len(), 5);
    ctrl_f(&mut app);
    type_text(&mut app, "*.md");
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.panels[0].selected.len(), 1);
    press(&mut app, KeyCode::F(8));
    let Some((_, PendingAction::Trash { paths })) = &app.dialog else {
        panic!("no trash dialog: {:?}", app.dialog);
    };
    assert_eq!(paths, &[app.panels[0].cwd.join("c.md")]);
    drop(t);
}

/// `big.log` 20 MiB, `small.log`, `old.tmp` (10 days old), `new.tmp`
/// on top of [`files_app`]; sizes by `set_len`, no data written.
fn rules_app() -> (TempDir, App) {
    let (t, mut app) = files_app();
    let now = std::time::SystemTime::now();
    for (n, size, age) in [
        ("big.log", 20u64 << 20, 60u64),
        ("small.log", 5, 60),
        ("old.tmp", 5, 10 * 86_400),
        ("new.tmp", 5, 60),
    ] {
        let f = fs::File::create(t.path().join(n)).unwrap();
        f.set_len(size).unwrap();
        f.set_modified(now - Duration::from_secs(age)).unwrap();
    }
    app.panels[0].reload();
    (t, app)
}

fn run_select(app: &mut App, key: char, rule: &str) {
    press(app, KeyCode::Char(key));
    press(app, KeyCode::Backspace);
    type_text(app, rule);
    press(app, KeyCode::Enter);
}

#[test]
fn plus_with_conditions_selects_by_size_and_age() {
    let (_t, mut app) = rules_app();
    run_select(&mut app, '+', "*.log >10M; *.tmp older:7d");
    assert_eq!(selected(&app), ["big.log", "old.tmp"]);
    let text = draw_text(&mut app, 100, 24);
    assert!(
        text.contains("2개 선택") || text.contains("2 selected"),
        "{text}"
    );
}

#[test]
fn minus_with_conditions_unselects_only_what_matches() {
    let (_t, mut app) = rules_app();
    run_select(&mut app, '+', "*.log;*.tmp");
    assert_eq!(selected(&app).len(), 4);
    run_select(&mut app, '-', ">10M; older:7d");
    assert_eq!(selected(&app), ["new.tmp", "small.log"]);
}

#[test]
fn a_bad_rule_shows_a_message_keeps_the_selection_and_reopens_the_text() {
    let (_t, mut app) = rules_app();
    run_select(&mut app, '+', "c.md");
    run_select(&mut app, '+', "*.log >10Q");
    assert_eq!(selected(&app), ["c.md"]);
    // the dialog is back with what was typed, ready to fix
    assert!(matches!(
        app.dialog,
        Some((Dialog::Input { ref value, .. }, PendingAction::SelectPattern { select: true }))
            if value == "*.log >10Q"
    ));
    let text = draw_text(&mut app, 100, 24);
    // the status line names the bad word, not just the reopened input
    assert!(
        text.contains("알 수 없음: >10Q") || text.contains("Unknown condition: >10Q"),
        "{text}"
    );
    assert!(
        !text.contains("개 선택") && !text.contains(" selected"),
        "{text}"
    );
    press(&mut app, KeyCode::Backspace);
    type_text(&mut app, "M");
    press(&mut app, KeyCode::Enter);
    assert!(app.dialog.is_none());
    assert_eq!(selected(&app), ["big.log", "c.md"]);
    // `-` keeps its direction when reopened
    run_select(&mut app, '-', "newer:xx");
    assert!(matches!(
        app.dialog,
        Some((_, PendingAction::SelectPattern { select: false }))
    ));
    press(&mut app, KeyCode::Esc);
    assert_eq!(selected(&app), ["big.log", "c.md"]);
}

#[test]
fn the_select_prompt_fits_80_columns() {
    use crate::i18n::{Lang, with_lang};
    for lang in [Lang::Ko, Lang::En] {
        with_lang(lang, || {
            let (_t, mut app) = rules_app();
            press(&mut app, KeyCode::Char('+'));
            let Some((Dialog::Input { prompt, .. }, _)) = &app.dialog else {
                panic!("no dialog");
            };
            let prompt = prompt.clone();
            let text = draw_text(&mut app, 80, 24);
            assert!(text.contains(&prompt), "{lang:?} cut: {prompt:?}\n{text}");
        });
    }
}

#[test]
fn enter_on_an_invalid_filter_repeats_the_error_in_the_status() {
    let (_t, mut app) = rules_app();
    ctrl_f(&mut app);
    type_text(&mut app, ">10Q");
    assert!(app.status.is_none(), "no error while typing");
    press(&mut app, KeyCode::Enter);
    let st = app.status.clone().unwrap();
    assert!(st.contains(">10Q"), "{st}");
    // a valid one leaves no message
    ctrl_f(&mut app);
    press(&mut app, KeyCode::Backspace);
    press(&mut app, KeyCode::Char('M'));
    press(&mut app, KeyCode::Enter);
    assert!(app.status.is_none(), "{:?}", app.status);
}

#[test]
fn the_quick_filter_uses_the_apps_clock_for_time_rules() {
    let (_t, mut app) = rules_app();
    // every file is minutes old; as of 3 days from now they are
    // older than 2 days
    app.clock = || std::time::SystemTime::now() + Duration::from_secs(3 * 86_400);
    ctrl_f(&mut app);
    type_text(&mut app, "older:2d");
    assert!(shown(&app).contains(&"new.tmp".to_string()));
    press(&mut app, KeyCode::Enter);
    app.panels[0].reload();
    assert!(
        shown(&app).contains(&"new.tmp".to_string()),
        "a reload keeps the moment the filter was typed"
    );
}

#[test]
fn the_cursor_extension_of_a_dot_name_means_files_without_one() {
    let (t, mut app) = rules_app();
    fs::write(t.path().join(".gitignore"), "x").unwrap();
    fs::write(t.path().join("x.tar.gz"), "x").unwrap();
    fs::write(t.path().join("y.gz"), "x").unwrap();
    press(&mut app, KeyCode::Char('.')); // show hidden
    app.panels[0].reload();
    cursor_to(&mut app, ".gitignore");
    press_mods(&mut app, KeyCode::Char('='), KeyModifiers::ALT);
    assert_eq!(selected(&app), [".gitignore", ".h"]);
    cursor_to(&mut app, "x.tar.gz");
    press_mods(&mut app, KeyCode::Char('='), KeyModifiers::ALT);
    assert_eq!(
        selected(&app),
        [".gitignore", ".h", "x.tar.gz", "y.gz"],
        "the extension is the last one"
    );
}

#[test]
fn alt_equals_and_alt_minus_select_and_unselect_the_cursor_extension() {
    let (_t, mut app) = rules_app();
    cursor_to(&mut app, "a.rs");
    press_mods(&mut app, KeyCode::Char('='), KeyModifiers::ALT);
    assert_eq!(selected(&app), ["B.RS", "a.rs", "한글 파일.rs"]);
    let text = draw_text(&mut app, 100, 24);
    assert!(
        text.contains("3개 선택") || text.contains("3 selected"),
        "{text}"
    );
    cursor_to(&mut app, "B.RS");
    press_mods(&mut app, KeyCode::Char('-'), KeyModifiers::ALT);
    assert!(selected(&app).is_empty());
    // a folder is ignored, with a hint
    cursor_to(&mut app, "adir");
    press_mods(&mut app, KeyCode::Char('='), KeyModifiers::ALT);
    assert!(selected(&app).is_empty());
    assert!(app.status.is_some());
}

#[test]
fn the_quick_filter_takes_conditions_and_ignores_a_half_typed_one() {
    let (_t, mut app) = rules_app();
    ctrl_f(&mut app);
    type_text(&mut app, ">");
    assert!(app.filter_input.is_some());
    assert!(
        shown(&app).contains(&"small.log".to_string()),
        "no filter yet"
    );
    assert!(app.panels[0].filter_invalid());
    type_text(&mut app, "10M");
    assert_eq!(shown(&app), ["..", "big.log"]);
    assert!(!app.panels[0].filter_invalid());
    press(&mut app, KeyCode::Enter);
    assert_eq!(shown(&app), ["..", "big.log"]);
    let text = draw_text(&mut app, 100, 24);
    assert!(text.contains(">10M"), "{text}");
}

#[test]
fn the_help_lists_the_extension_keys_and_the_rule_syntax() {
    let (_t, app) = rules_app();
    let help =
        crate::help_table::to_lines(&crate::screen::help_sections(&app.settings.keymap)).join("\n");
    assert!(help.contains("Alt+=") && help.contains("Alt+-"), "{help}");
    for needle in [">10M", "newer:7d", "ext:rs,toml", "kind:dir", "\\>"] {
        assert!(help.contains(needle), "{needle}");
    }
}

#[test]
fn pattern_select_only_reaches_what_the_filter_shows() {
    let (_t, mut app) = files_app();
    ctrl_f(&mut app);
    type_text(&mut app, "md");
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Char('+'));
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.panels[0].selected.len(), 1);
    press(&mut app, KeyCode::Esc); // nothing open: harmless
    assert_eq!(app.panels[0].filter(), Some("md"));
}
