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
    assert!(app.filter_input.is_none() && !text.contains("Filter: rs"));
    // with the key that clears it now, where there is room for it
    assert!(text.contains("[필터: rs") || text.contains("[filter: rs"));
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
    // nothing open: the filter goes, what was chosen stays
    press(&mut app, KeyCode::Esc);
    assert_eq!(app.panels[0].filter(), None);
    assert_eq!(app.panels[0].selected.len(), 1);
}

#[test]
fn filter_tab_cycles_all_unfiltered_entries_restores_on_esc_and_guards_enter() {
    let t = tempfile::tempdir().unwrap();
    for name in ["alpha_1.txt", "alpha_2.txt", "alpha_3.txt", ".alpha_hidden"] {
        fs::write(t.path().join(name), b"x").unwrap();
    }
    let mut app = App::new(t.path().to_path_buf(), t.path().to_path_buf());
    app.term_width = 180;
    app.term_height = 40;
    app.panels[0].show_hidden = false;
    app.panels[0].reload();

    // Open Ctrl+F and type "al"
    ctrl_f(&mut app);
    type_text(&mut app, "al");
    assert_eq!(app.panels[0].filter(), Some("al"));

    // Shift+Tab without an open list does nothing and does not change panel/input
    press(&mut app, KeyCode::BackTab);
    assert_eq!(app.filter_input.as_ref().unwrap().value, "al");
    assert!(app.filter_complete.is_none());

    // Tab 1: expands common beginning "alpha_" and opens candidate list
    press(&mut app, KeyCode::Tab);
    assert_eq!(app.filter_input.as_ref().unwrap().value, "alpha_");
    assert!(app.filter_complete.is_some());
    // Hidden file must NOT be offered when show_hidden == false
    let items = &app.filter_completion_view(false).unwrap().0;
    assert_eq!(items.len(), 3, "only 3 visible alpha files: {items:?}");

    // Tab 2, 3, 4, 5: cycles alpha_1 -> alpha_2 -> alpha_3 -> alpha_1 (proving
    // completion reads the whole unfiltered listing, not what preview narrowed!)
    press(&mut app, KeyCode::Tab);
    assert_eq!(app.filter_input.as_ref().unwrap().value, "alpha_1.txt");
    press(&mut app, KeyCode::Tab);
    assert_eq!(app.filter_input.as_ref().unwrap().value, "alpha_2.txt");
    press(&mut app, KeyCode::Tab);
    assert_eq!(app.filter_input.as_ref().unwrap().value, "alpha_3.txt");
    press(&mut app, KeyCode::Tab);
    assert_eq!(app.filter_input.as_ref().unwrap().value, "alpha_1.txt");

    // Shift+Tab goes backward -> alpha_3.txt
    press(&mut app, KeyCode::BackTab);
    assert_eq!(app.filter_input.as_ref().unwrap().value, "alpha_3.txt");

    // First Esc closes the candidate list AND restores both input AND panel listing
    press(&mut app, KeyCode::Esc);
    assert!(app.filter_complete.is_none());
    assert_eq!(app.filter_input.as_ref().unwrap().value, "al");
    assert_eq!(app.panels[0].filter(), Some("al"));
    assert_eq!(
        app.panels[0]
            .entries
            .iter()
            .filter(|e| e.kind != EntryKind::Parent)
            .count(),
        3
    );

    // Tab again -> Enter accepts choice & closes list WITHOUT committing filter!
    press(&mut app, KeyCode::Tab); // alpha_
    press(&mut app, KeyCode::Tab); // alpha_1.txt
    assert!(app.filter_complete.is_some());
    press(&mut app, KeyCode::Enter);
    assert!(app.filter_complete.is_none());
    assert!(
        app.filter_input.is_some(),
        "Enter with open list must not commit filter yet"
    );
    assert_eq!(app.filter_input.as_ref().unwrap().value, "alpha_1.txt");

    // Immediate repeat Enter within TOOK_GUARD is swallowed with a note
    press(&mut app, KeyCode::Enter);
    assert!(app.filter_input.is_some(), "held Enter must be swallowed");
    assert!(app.status.is_some());

    // After TOOK_GUARD elapses, Enter commits the filter
    app.mono = || Instant::now() + Duration::from_secs(1);
    press(&mut app, KeyCode::Enter);
    assert!(app.filter_input.is_none());
    assert_eq!(app.panels[0].filter(), Some("alpha_1.txt"));
}

#[test]
fn filter_info_column_shows_help_and_candidates_and_returns_to_normal_commands() {
    let (_t, mut app) = files_app();
    app.term_width = 180;
    app.term_height = 40;

    // Normal state: info column has usual file commands & leader entries
    let normal = app.third_commands();
    assert!(
        normal.iter().any(|(k, _)| k.starts_with('\\')),
        "normal info column has leader rows: {normal:?}"
    );

    // During Ctrl+F: usual commands and leader rows are gone; filter help shown
    ctrl_f(&mut app);
    let during = app.third_commands();
    assert!(
        !during.iter().any(|(k, _)| k.starts_with('\\')),
        "no leader rows while typing filter: {during:?}"
    );
    assert!(during.iter().any(|(k, _)| k == "ext:"), "{during:?}");
    assert!(during.iter().any(|(k, _)| k == "Tab"), "{during:?}");

    // With candidates open, candidate rows appear at the top of the info column
    type_text(&mut app, "ext:");
    press(&mut app, KeyCode::Tab);
    let with_cands = app.third_commands();
    assert!(
        with_cands.iter().any(|(k, _)| k == "▸"),
        "selected candidate marker must appear in info column: {with_cands:?}"
    );

    // Narrow screen (< 180 cols, info column hidden): inline hint on status line
    app.term_width = 80;
    press(&mut app, KeyCode::Tab);
    assert!(
        app.status.as_deref().is_some_and(|s| s.contains('[')),
        "narrow screen must show inline candidate hint: {:?}",
        app.status
    );

    // Closing filter restores normal info column commands
    press(&mut app, KeyCode::Esc); // close candidates
    press(&mut app, KeyCode::Esc); // clear filter
    assert!(app.filter_input.is_none());
    let after = app.third_commands();
    assert!(
        after.iter().any(|(k, _)| k.starts_with('\\')),
        "normal commands restored: {after:?}"
    );
}

#[test]
fn select_pattern_dialog_tab_replaces_initial_star_and_other_dialogs_are_untouched() {
    let (_t, mut app) = files_app();
    app.term_width = 180;
    app.term_height = 40;

    // `+` opens with `*`, info column switches to filter help
    press(&mut app, KeyCode::Char('+'));
    let rows = app.third_commands();
    assert!(rows.iter().any(|(k, _)| k == "ext:"), "{rows:?}");
    assert!(!rows.iter().any(|(k, _)| k == "↑↓"));

    // Tab right after opening replaces `*` with first candidate (`ext:`)
    press(&mut app, KeyCode::Tab);
    assert!(app.filter_complete.is_some());
    assert!(matches!(
        app.dialog,
        Some((Dialog::Input { ref value, .. }, PendingAction::SelectPattern { select: true }))
            if value == "ext:"
    ));

    // Enter accepts choice without submitting `+` dialog
    press(&mut app, KeyCode::Enter);
    assert!(app.dialog.is_some());
    assert!(app.filter_complete.is_none());

    // Esc closes `+` dialog
    press(&mut app, KeyCode::Esc);
    assert!(app.dialog.is_none());

    // Other input dialogs (e.g. F7 Mkdir) are NOT intercepted by filter completion
    press(&mut app, KeyCode::F(7));
    press(&mut app, KeyCode::Tab);
    assert!(app.filter_complete.is_none());
}

#[test]
fn refresh_removing_file_closes_open_completion_and_works_on_remote_archive_list_and_two_panels() {
    let t = tempfile::tempdir().unwrap();
    fs::write(t.path().join("foo_a.txt"), b"1").unwrap();
    fs::write(t.path().join("foo_b.txt"), b"2").unwrap();
    let other_dir = tempfile::tempdir().unwrap();
    fs::write(other_dir.path().join("bar.txt"), b"3").unwrap();
    let mut app = App::new(t.path().to_path_buf(), other_dir.path().to_path_buf());

    // 1. Refresh removing chosen file while list is open closes completion via sync_filter
    ctrl_f(&mut app);
    type_text(&mut app, "foo_");
    press(&mut app, KeyCode::Tab);
    assert!(app.filter_complete.is_some());
    fs::remove_file(t.path().join("foo_a.txt")).unwrap();
    app.panels[0].reload();
    app.sync_filter();
    assert!(
        app.filter_complete.is_none(),
        "listing change must close open completion list"
    );

    // 2. Switching focus to the other panel closes filter input & completion (filter belongs to panel 0)
    press(&mut app, KeyCode::Esc);
    ctrl_f(&mut app);
    type_text(&mut app, "foo");
    app.active = 1;
    app.sync_filter();
    assert!(app.filter_input.is_none());
    assert!(app.filter_complete.is_none());
    app.active = 0;

    // 3. Archive, search list, and remote panels complete from their in-memory entries
    app.panels[0].clear_filter();
    app.panels[0].feed_list(
        std::sync::Arc::new(crate::feed::ListSession {
            id: 1,
            root: t.path().to_path_buf(),
            query: "foo".into(),
            capped: false,
            back_focus: None,
            whole: false,
        }),
        vec![crate::panel::Entry {
            name: "sub/list_hit.rs".into(),
            os_name: "sub/list_hit.rs".into(),
            kind: crate::panel::EntryKind::File,
            size: 10,
            modified: None,
            mode: 0o644,
            hidden: false,
            extra: Default::default(),
        }],
    );
    ctrl_f(&mut app);
    type_text(&mut app, "ext:");
    press(&mut app, KeyCode::Tab);
    assert_eq!(app.filter_input.as_ref().unwrap().value, "ext:rs");
    press(&mut app, KeyCode::Esc);

    // Archive panel (in-memory entries)
    let zip_path = t.path().join("arc.zip");
    fs::write(&zip_path, b"").unwrap();
    let arch = std::sync::Arc::new(crate::archive_io::ArchiveSession::new(
        zip_path,
        crate::archive::Kind::Zip,
    ));
    app.panels[0].location = Location::Archive(arch);
    app.panels[0].entries = vec![crate::panel::Entry {
        name: "inside.toml".into(),
        os_name: "inside.toml".into(),
        kind: crate::panel::EntryKind::File,
        size: 5,
        modified: None,
        mode: 0o644,
        hidden: false,
        extra: Default::default(),
    }];
    ctrl_f(&mut app);
    type_text(&mut app, "ins");
    press(&mut app, KeyCode::Tab);
    assert_eq!(app.filter_input.as_ref().unwrap().value, "inside.toml");
    press(&mut app, KeyCode::Esc);

    // Remote panel (in-memory entries, zero SSH calls)
    struct DummySsh;
    impl crate::session::Cmd for DummySsh {
        fn run(&self, _: &[std::ffi::OsString]) -> crate::session::CmdOutput {
            panic!("completion must not call ssh");
        }
        fn run_interactive(&self, _: &[std::ffi::OsString]) -> crate::session::CmdOutput {
            panic!("completion must not call ssh");
        }
    }
    let sess = std::sync::Arc::new(crate::session::RemoteSession::new(
        "srv".into(),
        crate::remote::SshTarget {
            host: "example".into(),
            port: None,
            control_path: PathBuf::new(),
        },
        crate::remote::RemoteOs::Linux,
        crate::remote::ScpMode::Sftp,
        std::sync::Arc::new(DummySsh),
    ));
    app.panels[0].location = Location::Remote(sess);
    app.panels[0].entries = vec![crate::panel::Entry {
        name: "remote_cfg.yaml".into(),
        os_name: "remote_cfg.yaml".into(),
        kind: crate::panel::EntryKind::File,
        size: 5,
        modified: None,
        mode: 0o644,
        hidden: false,
        extra: Default::default(),
    }];
    ctrl_f(&mut app);
    type_text(&mut app, "rem");
    press(&mut app, KeyCode::Tab);
    assert_eq!(app.filter_input.as_ref().unwrap().value, "remote_cfg.yaml");
}

#[test]
fn middle_file_replacement_closes_completion_and_hangul_mid_cursor_keeps_tail() {
    let t = tempfile::tempdir().unwrap();
    fs::write(t.path().join("a.txt"), b"1").unwrap();
    fs::write(t.path().join("b.txt"), b"2").unwrap();
    fs::write(t.path().join("c.txt"), b"3").unwrap();
    fs::write(t.path().join("한글파일.txt"), b"4").unwrap();
    let mut app = App::new(t.path().to_path_buf(), t.path().to_path_buf());

    // Middle file replaced (same count, same first & last) -> listing_gen changes -> closes list
    ctrl_f(&mut app);
    press(&mut app, KeyCode::Tab);
    assert!(app.filter_complete.is_some());
    fs::remove_file(t.path().join("b.txt")).unwrap();
    fs::write(t.path().join("b2.txt"), b"2").unwrap();
    app.panels[0].reload();
    app.sync_filter();
    assert!(
        app.filter_complete.is_none(),
        "replacing a middle file with same count must close completion"
    );
    press(&mut app, KeyCode::Esc);

    // Hangul before cursor keeps the tail after cursor
    ctrl_f(&mut app);
    type_text(&mut app, "한글꼬리");
    press(&mut app, KeyCode::Left);
    press(&mut app, KeyCode::Left);
    press(&mut app, KeyCode::Tab);
    assert_eq!(app.filter_input.as_ref().unwrap().value, "한글파일.txt꼬리");
    press(&mut app, KeyCode::Esc);

    // Tail deduplication holds through Tab cycling and Esc restores original
    fs::write(t.path().join("fo_1.txt"), b"1").unwrap();
    fs::write(t.path().join("fo_2.txt"), b"2").unwrap();
    app.panels[0].reload();
    ctrl_f(&mut app);
    type_text(&mut app, "fo_1.txt");
    for _ in 0..6 {
        press(&mut app, KeyCode::Left); // fo‸_1.txt
    }
    press(&mut app, KeyCode::Tab); // common "fo_" does not duplicate "_"
    assert_eq!(app.filter_input.as_ref().unwrap().value, "fo_1.txt");
    assert_eq!(app.filter_input.as_ref().unwrap().cursor, 3);
    press(&mut app, KeyCode::Tab); // "fo_1.txt" does not duplicate "_1.txt"
    assert_eq!(app.filter_input.as_ref().unwrap().value, "fo_1.txt");
    assert_eq!(app.filter_input.as_ref().unwrap().cursor, 8);
    press(&mut app, KeyCode::Tab); // "fo_2.txt" keeps non-matching "_1.txt"
    assert_eq!(app.filter_input.as_ref().unwrap().value, "fo_2.txt_1.txt");
    press(&mut app, KeyCode::Esc); // Esc restores original text and cursor
    assert_eq!(app.filter_input.as_ref().unwrap().value, "fo_1.txt");
    assert_eq!(app.filter_input.as_ref().unwrap().cursor, 2);
}

/// HDIR-526: Delete deletes a file in the panel, and only text while there is
/// a field for text, also at the end of it and when it is empty.
#[test]
fn delete_asks_for_the_file_only_when_no_field_has_the_keys() {
    let (tmp, mut app, _fake) = fixture_trash();
    cursor_to(&mut app, "f.txt");
    for filter in [false, true] {
        match filter {
            true => ctrl_f(&mut app),
            false => press(&mut app, KeyCode::Char(':')),
        }
        type_str(&mut app, "f.");
        press(&mut app, KeyCode::Home);
        for _ in 0..4 {
            press(&mut app, KeyCode::Delete);
        }
        let line = app.cmdline.as_ref().map(|l| &l.value);
        let text = line.or(app.filter_input.as_ref().map(|f| &f.value));
        assert_eq!(text.map(String::as_str), Some(""), "{filter}");
        assert!(app.dialog.is_none(), "{filter}");
        press(&mut app, KeyCode::Esc);
        assert!(app.cmdline.is_none() && app.filter_input.is_none());
    }
    cursor_to(&mut app, "f.txt");
    press(&mut app, KeyCode::Delete);
    let Some((_, PendingAction::Trash { paths })) = &app.dialog else {
        panic!("no question: {:?}", app.status);
    };
    assert_eq!(paths.len(), 1);
    assert!(paths[0].ends_with("f.txt"));
    // held, it is no answer
    press(&mut app, KeyCode::Delete);
    assert!(app.dialog.is_some());
    press(&mut app, KeyCode::Esc);
    assert!(app.dialog.is_none() && tmp.path().join("f.txt").exists());
}
