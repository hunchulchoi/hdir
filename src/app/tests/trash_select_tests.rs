//! HDIR-255: the trash view selects old items, sorts by size and sums up.

use super::*;
use crate::i18n::{Lang, with_lang};
use crate::trash::TrashSort;

const DAY: i64 = 86_400;

fn day_1000() -> std::time::SystemTime {
    std::time::UNIX_EPOCH + std::time::Duration::from_secs(1000 * DAY as u64)
}

const OLD: &str = "오래 된 \'문서\'.txt";
const MID: &str = "say \"hi\".log";
const NEW: &str = "new file.txt";

/// Three items deleted 90, 30 and 1 days before "now", the view open.
fn aged_trash() -> (TempDir, App, Fake) {
    let (t, mut app, fake) = fixture_trash();
    app.clock = day_1000;
    let root = app.panels[0].cwd.clone();
    for (name, days) in [(OLD, 90), (MID, 30), (NEW, 1)] {
        // a quote is no file name on Windows
        let name = if cfg!(windows) {
            name.replace('"', "_")
        } else {
            name.to_string()
        };
        let path = root.join(name);
        fs::write(&path, "x").unwrap();
        *fake.fixed_time.lock().unwrap() = Some((1000 - days) * DAY);
        trash_files(&fake, &[path]);
    }
    enter_trash(&mut app);
    (t, app, fake)
}

fn view(app: &App) -> &TrashView {
    app.trash_views[0].as_ref().unwrap()
}

fn selected_names(app: &App) -> Vec<String> {
    view(app)
        .entries
        .iter()
        .filter(|e| view(app).selected.contains(e.id()))
        .map(TrashEntry::name)
        .collect()
}

fn prompt_value(app: &App) -> String {
    match &app.dialog {
        Some((Dialog::Input { value, .. }, _)) => value.clone(),
        _ => panic!("no number prompt"),
    }
}

fn answer(app: &mut App, text: &str) {
    press(app, KeyCode::Char('+'));
    for _ in 0..prompt_value(app).chars().count() {
        press(app, KeyCode::Backspace);
    }
    type_str(app, text);
    press(app, KeyCode::Enter);
}

fn nothing_deleted(app: &App, fake: &Fake) {
    assert_eq!(fake.count(), 3);
    assert!(fake.purge_calls.lock().unwrap().is_empty());
    assert!(app.task.is_none());
}

#[test]
fn plus_asks_for_days_with_30_filled_in_and_enter_selects_the_older_items() {
    let (_t, mut app, fake) = aged_trash();
    press(&mut app, KeyCode::Char(' ')); // the new one, to be replaced
    assert_eq!(selected_names(&app), [NEW]);
    press(&mut app, KeyCode::Char('+'));
    assert_eq!(prompt_value(&app), "30");
    press(&mut app, KeyCode::Enter);
    assert!(app.dialog.is_none());
    let names = selected_names(&app);
    assert_eq!(names.len(), 2, "{names:?}");
    assert!(names[1].contains("문서"), "{names:?}");
    assert!(!names.iter().any(|n| n == NEW), "{names:?}");
    let status = app.status.clone().unwrap();
    assert!(status.contains("2개 선택"), "{status}");
    nothing_deleted(&app, &fake);
    // F8 then asks, as ever
    press(&mut app, KeyCode::F(8));
    assert!(matches!(
        &app.dialog,
        Some((
            Dialog::Choice {
                danger: true,
                selected: 1,
                ..
            },
            PendingAction::TrashPurge { entries, .. }
        )) if entries.len() == 2
    ));
}

#[test]
fn esc_on_the_days_prompt_changes_nothing() {
    let (_t, mut app, fake) = aged_trash();
    press(&mut app, KeyCode::Char(' '));
    let before = selected_names(&app);
    press(&mut app, KeyCode::Char('+'));
    press(&mut app, KeyCode::Esc);
    assert!(app.dialog.is_none());
    assert_eq!(selected_names(&app), before);
    assert!(app.trash_views[0].is_some(), "still in the trash");
    nothing_deleted(&app, &fake);
}

#[test]
fn a_bad_number_of_days_is_an_error_and_selects_nothing() {
    let (_t, mut app, fake) = aged_trash();
    for bad in ["0", "36501", "-3", "1.5", "삼십"] {
        answer(&mut app, bad);
        let status = app.status.clone().unwrap_or_default();
        assert!(status.contains("36500"), "{bad}: {status}");
        assert_eq!(prompt_value(&app), bad, "back to the prompt");
        assert!(selected_names(&app).is_empty(), "{bad}");
        press(&mut app, KeyCode::Esc);
    }
    nothing_deleted(&app, &fake);
}

#[test]
fn no_item_that_old_is_said_and_the_selection_stays() {
    let (_t, mut app, fake) = aged_trash();
    press(&mut app, KeyCode::Char(' '));
    let before = selected_names(&app);
    answer(&mut app, "365");
    assert!(app.dialog.is_none());
    // F8 would still act on the old selection, so it is named too
    assert_eq!(
        app.status.as_deref(),
        Some("365일 이상 지난 항목이 없음 · 기존 선택 유지: 1개 선택 · 1B")
    );
    assert_eq!(selected_names(&app), before);
    with_lang(Lang::En, || {
        answer(&mut app, "365");
        assert_eq!(
            app.status.as_deref(),
            Some("No item was deleted 365 or more days ago · selection kept: 1 selected · 1B")
        );
    });
    nothing_deleted(&app, &fake);
}

#[test]
fn no_item_that_old_and_no_selection_says_only_that() {
    let (_t, mut app, _fake) = aged_trash();
    answer(&mut app, "365");
    assert_eq!(app.status.as_deref(), Some("365일 이상 지난 항목이 없음"));
}

#[test]
fn ctrl_s_switches_the_order_keeps_the_cursor_and_survives_a_reload() {
    let (_t, mut app, fake) = aged_trash();
    fake.set_size(OLD, Some(5_000));
    fake.set_size(NEW, Some(10));
    fake.set_size(MID, None);
    app.close_trash_view(0);
    settle(&mut app);
    enter_trash(&mut app);
    let newest = view_names(&app, 0);
    assert_eq!(newest[0], NEW);
    press_mods(&mut app, KeyCode::Char('s'), KeyModifiers::CONTROL);
    assert_eq!(view(&app).sort, TrashSort::Largest);
    assert_eq!(view_names(&app, 0)[..2], [OLD.to_string(), NEW.to_string()]);
    assert_eq!(view(&app).current().unwrap().name(), NEW, "same item");
    let status = app.status.clone().unwrap_or_default();
    assert!(status.contains("크기순"), "{status}");
    // restoring reloads the listing
    press(&mut app, KeyCode::F(5));
    wait_idle(&mut app);
    assert_eq!(view(&app).sort, TrashSort::Largest);
    assert_eq!(view_names(&app, 0)[0], OLD);
    press_mods(&mut app, KeyCode::Char('s'), KeyModifiers::ALT);
    assert_eq!(view(&app).sort, TrashSort::Newest);
    assert!(app.status.clone().unwrap().contains("최신순"));
}

#[test]
fn restoring_two_of_the_same_path_takes_the_newest_in_either_order() {
    for order in [TrashSort::Newest, TrashSort::Largest] {
        let (_t, mut app, fake) = fixture_trash();
        let path = app.panels[0].cwd.join("같은 이름.txt");
        for body in ["older", "newer"] {
            fs::write(&path, body).unwrap();
            trash_files(&fake, std::slice::from_ref(&path));
        }
        enter_trash(&mut app);
        let older = view(&app).entries[1].id().to_os_string();
        let mut entries = view(&app).entries.clone();
        for e in &mut entries {
            e.size = Some(if e.id() == older { 100 } else { 1 });
        }
        app.trash_views[0].as_mut().unwrap().set_entries(entries);
        if order == TrashSort::Largest {
            press_mods(&mut app, KeyCode::Char('s'), KeyModifiers::CONTROL);
            assert_eq!(view(&app).entries[0].id(), older);
        }
        assert_eq!(view(&app).sort, order);
        press_mods(&mut app, KeyCode::Char('a'), KeyModifiers::CONTROL);
        press(&mut app, KeyCode::F(5));
        wait_idle(&mut app);
        assert_eq!(fs::read_to_string(&path).unwrap(), "newer", "{order:?}");
    }
}

#[test]
fn select_all_and_toggling_show_the_count_and_size() {
    let (_t, mut app, _fake) = aged_trash();
    press_mods(&mut app, KeyCode::Char('a'), KeyModifiers::CONTROL);
    let status = app.status.clone().unwrap();
    assert!(status.contains("3개 선택 · 3B"), "{status}");
    press_mods(&mut app, KeyCode::Char('a'), KeyModifiers::CONTROL);
    assert!(app.status.clone().unwrap().contains("0개 선택"));
    press(&mut app, KeyCode::Char(' '));
    let screen = screen_text(&mut app);
    assert!(screen.contains("1개 선택 · 1B"), "{screen}");
}

#[test]
fn the_trash_leader_menu_opens_the_prompt_and_changes_the_order() {
    let (_t, mut app, _fake) = aged_trash();
    press(&mut app, KeyCode::Char('\\'));
    press(&mut app, KeyCode::Char('+'));
    assert_eq!(prompt_value(&app), "30");
    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::Char('\\'));
    press(&mut app, KeyCode::Char('o'));
    assert_eq!(view(&app).sort, TrashSort::Largest);
}

#[test]
fn an_empty_trash_has_no_days_prompt() {
    let (_t, mut app, _fake) = fixture_trash();
    enter_trash(&mut app);
    press(&mut app, KeyCode::Char('+'));
    assert!(app.dialog.is_none());
    assert!(app.status.clone().unwrap().contains("비어"));
}

#[test]
fn the_help_lists_both_trash_actions_in_both_languages() {
    let km = crate::keymap::Keymap::preset("mdir").unwrap();
    let trash = [Context::Trash];
    with_lang(Lang::Ko, || {
        let text =
            crate::help_table::to_lines(&crate::screen::keymap_sections(&km, &trash, &|_, _| {
                false
            }))
            .join("\n");
        assert!(text.contains("오래된 항목 선택"), "{text}");
        assert!(text.contains("Ctrl+S"), "{text}");
    });
    with_lang(Lang::En, || {
        let text =
            crate::help_table::to_lines(&crate::screen::keymap_sections(&km, &trash, &|_, _| {
                false
            }))
            .join("\n");
        assert!(text.contains("older than N days"), "{text}");
    });
}
