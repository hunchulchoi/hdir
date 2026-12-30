//! HDIR-494: the topics of the help box, the cursor on its entries, and Tab
//! between the plain keys and those of the leader key.

use super::job_window::{advance, fake_mono};
use super::*;
use crate::i18n::{Lang, with_lang};
use ratatui::crossterm::event::{Event, MouseButton, MouseEvent, MouseEventKind};

fn help(app: &mut App) {
    press(app, KeyCode::F(1));
    draw_text(app, 120, 40);
}

/// Press a key and draw what it makes.
fn go(app: &mut App, code: KeyCode) -> String {
    press(app, code);
    draw_text(app, 120, 40)
}

fn page(app: &App) -> &TextScreen {
    app.screen.as_ref().expect("the help is open")
}

fn topic(app: &App) -> String {
    page(app).topic_shown()
}

/// Key and meaning of the entry under the cursor.
fn entry(app: &App) -> Option<(String, String)> {
    page(app).entry()
}

#[test]
fn the_help_opens_on_all_topics_with_the_list_on_the_left() {
    with_lang(Lang::Ko, || {
        let (_t, mut app) = fixture();
        help(&mut app);
        assert_eq!(topic(&app), "전체");
        assert_eq!(entry(&app), None, "the arrows are in the list");
        let text = draw_text(&mut app, 120, 40);
        // the list stands before the table, on the same line
        let line = text
            .lines()
            .find(|l| l.contains("▸ 전체"))
            .expect("the list");
        let at = |what: &str| line.find(what).unwrap_or_else(|| panic!("{what}: {line}"));
        assert!(at("▸ 전체") < at("┌─ 패널 · 파일 작업"), "{text}");
        assert!(text.contains("[일반 단축키]"), "{text}");
        assert!(text.contains("\\ 단축키"), "{text}");
    });
}

#[test]
fn up_and_down_choose_a_topic_and_only_that_is_shown() {
    with_lang(Lang::Ko, || {
        let (_t, mut app) = fixture();
        help(&mut app);
        let text = go(&mut app, KeyCode::Down);
        assert_eq!(topic(&app), "패널 · 파일 작업");
        assert!(text.contains("┌─ 패널 · 파일 작업"), "{text}");
        assert!(!text.contains("─ 패널 · 이동 ─"), "{text}");
        let text = go(&mut app, KeyCode::Down);
        assert_eq!(topic(&app), "패널 · 이동");
        assert!(text.contains("┌─ 패널 · 이동"), "{text}");
        go(&mut app, KeyCode::Up);
        go(&mut app, KeyCode::Up);
        go(&mut app, KeyCode::Up);
        assert_eq!(topic(&app), "전체", "it stops at the first");
        // the last one is in view, however long the list is
        press(&mut app, KeyCode::End);
        let text = draw_text(&mut app, 120, 16);
        let last = topic(&app);
        assert!(text.contains(&format!("▸ {last}")), "{last}: {text}");
        assert_eq!(app.panels[0].cursor, 0, "the panel does not move");
    });
}

#[test]
fn right_goes_into_the_table_and_left_comes_back() {
    with_lang(Lang::Ko, || {
        let (_t, mut app) = fixture();
        help(&mut app);
        go(&mut app, KeyCode::Down);
        go(&mut app, KeyCode::Right);
        let first = entry(&app).expect("on an entry");
        go(&mut app, KeyCode::Down);
        let second = entry(&app).unwrap();
        assert_ne!(first, second);
        go(&mut app, KeyCode::Up);
        assert_eq!(entry(&app).unwrap(), first);
        go(&mut app, KeyCode::Left);
        assert_eq!(entry(&app), None, "back in the list");
        assert_eq!(topic(&app), "패널 · 파일 작업", "of the same topic");
        // Enter goes in too, and there it closes the help
        go(&mut app, KeyCode::Enter);
        assert_eq!(entry(&app).unwrap(), first);
        press(&mut app, KeyCode::Enter);
        assert!(app.screen.is_none());
    });
}

/// Down from the first entry comes to every entry of a table one pair wide.
#[test]
fn down_goes_through_every_entry_and_keeps_it_in_view() {
    with_lang(Lang::Ko, || {
        let (_t, mut app) = fixture();
        press(&mut app, KeyCode::F(1));
        draw_text(&mut app, 80, 24);
        press(&mut app, KeyCode::Right);
        draw_text(&mut app, 80, 24);
        let want: Vec<(String, String)> = app
            .page_tables_for_tests()
            .into_iter()
            .take_while(|s| !s.title.starts_with('\\'))
            .flat_map(|s| s.rows)
            .filter_map(|r| match r {
                crate::help_table::Row::Pair { key, text, .. } => Some((key, text)),
                _ => None,
            })
            .collect();
        assert!(want.len() > 200, "{}", want.len());
        for (n, want) in want.iter().enumerate() {
            assert_eq!(entry(&app).as_ref(), Some(want), "{n}");
            assert!(page(&app).cursor_in_view(), "{n} {want:?}");
            press(&mut app, KeyCode::Down);
        }
        // past the last entry the page still turns to its end
        press(&mut app, KeyCode::Down);
        let text = draw_text(&mut app, 80, 24);
        assert!(text.contains('└'), "{text}");
        press(&mut app, KeyCode::Home);
        assert_eq!(entry(&app).as_ref(), want.first());
        press(&mut app, KeyCode::End);
        assert_eq!(entry(&app).as_ref(), want.last());
    });
}

#[test]
fn a_wide_table_is_walked_sideways_and_every_entry_can_be_reached() {
    with_lang(Lang::En, || {
        let (_t, mut app) = fixture();
        press(&mut app, KeyCode::F(1));
        draw_text(&mut app, 200, 50);
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Right);
        draw_text(&mut app, 200, 50);
        // everywhere the arrows lead to, from anywhere
        let first = page(&app).cursor_at().expect("on an entry");
        let mut seen = std::collections::BTreeSet::from([first]);
        let mut todo = vec![first];
        while let Some(from) = todo.pop() {
            for code in [KeyCode::Down, KeyCode::Up, KeyCode::Right, KeyCode::Left] {
                app.screen.as_mut().unwrap().put_cursor(from);
                press(&mut app, code);
                if let Some(to) = page(&app).cursor_at()
                    && seen.insert(to)
                {
                    todo.push(to);
                }
            }
        }
        let all = page(&app).entries();
        assert!(all.len() > 10, "{all:?}");
        let first = &page(&app).entry_places()[0];
        assert!(first.len() > 1, "side by side: {first:?}");
        assert_eq!(Vec::from_iter(seen), all, "an entry no arrow leads to");
    });
}

#[test]
fn tab_shows_the_leader_keys_by_sub_menu_and_comes_back() {
    with_lang(Lang::Ko, || {
        let (_t, mut app) = fixture();
        help(&mut app);
        let text = go(&mut app, KeyCode::Tab);
        assert!(text.contains("[\\ 단축키]"), "{text}");
        assert!(text.contains("┌─ \\ 메뉴"), "{text}");
        assert!(!text.contains("파일 작업"), "{text}");
        let names = page(&app).topic_names();
        assert_eq!(names[0], "전체");
        assert_eq!(names[1], "\\ 메뉴");
        for want in ["\\ s 정렬", "\\ x 도구", "Docker", "Git", "뷰어", "휴지통"] {
            assert!(names.iter().any(|n| n == want), "{want}: {names:?}");
        }
        for back in [KeyCode::Tab, KeyCode::BackTab, KeyCode::BackTab] {
            go(&mut app, back);
        }
        assert!(
            page(&app)
                .topic_names()
                .iter()
                .any(|n| n == "뷰어 / 도움말")
        );
        assert!(!page(&app).topic_names().iter().any(|n| n == "\\ 메뉴"));
    });
}

#[test]
fn a_search_leaves_its_topics_counts_both_sets_and_stands_on_the_first_match() {
    with_lang(Lang::Ko, || {
        let (_t, mut app) = fixture();
        help(&mut app);
        go(&mut app, KeyCode::Down);
        let all = page(&app).topic_names().len();
        type_text(&mut app, "docker");
        let text = draw_text(&mut app, 120, 40);
        assert_eq!(topic(&app), "전체", "all that match, not one topic's");
        let left = page(&app).topic_names().len();
        assert!((2..all).contains(&left), "{left} of {all}");
        let (key, what) = entry(&app).expect("on a match");
        assert!(format!("{key} {what}").to_lowercase().contains("docker"));
        // how many the other set has is said before going there
        let tabs = text.lines().find(|l| l.contains("일반 단축키")).unwrap();
        let counts: Vec<usize> = (app.help_sets_for_tests().iter())
            .map(|set| crate::help_table::filter(&set.sections, "docker").1)
            .collect();
        assert!(
            tabs.contains(&format!("[일반 단축키 {}]", counts[0])),
            "{tabs}"
        );
        assert!(tabs.contains(&format!("\\ 단축키 {}", counts[1])), "{tabs}");
        // Tab keeps the search
        go(&mut app, KeyCode::Tab);
        assert_eq!(page(&app).query, "docker");
        assert_eq!(page(&app).match_count(), Some(counts[1]));
        assert!(entry(&app).is_some());
        // and without one the arrows are in the list again
        press(&mut app, KeyCode::Esc);
        assert_eq!((entry(&app), topic(&app)), (None, "전체".to_string()));
    });
}

#[test]
fn no_match_here_says_that_the_other_set_has_some() {
    with_lang(Lang::Ko, || {
        let (_t, mut app) = fixture();
        help(&mut app);
        // (sorting by name is a line of the leader's menu only)
        type_text(&mut app, "\\ s n");
        let text = draw_text(&mut app, 120, 40);
        assert_eq!(page(&app).match_count(), Some(0));
        assert!(text.contains("일치하는 항목 없음"), "{text}");
        assert!(text.contains("Tab: \\ 단축키에 "), "{text}");
        for code in [
            KeyCode::Down,
            KeyCode::Up,
            KeyCode::Right,
            KeyCode::Left,
            KeyCode::PageDown,
            KeyCode::End,
        ] {
            go(&mut app, code);
        }
        go(&mut app, KeyCode::Tab);
        assert!(page(&app).match_count() > Some(0));
    });
}

#[test]
fn without_a_leader_key_there_is_one_set_and_no_tabs() {
    with_lang(Lang::Ko, || {
        let (_t, mut app) = configured("[keys]\nleader_key = []\n", None);
        help(&mut app);
        let text = go(&mut app, KeyCode::Tab);
        assert!(!text.contains("일반 단축키"), "{text}");
        assert!(text.contains("┌─ 패널 · 파일 작업"), "{text}");
    });
}

#[test]
fn a_narrow_box_has_no_list_and_the_arrows_walk_the_table() {
    with_lang(Lang::Ko, || {
        let (_t, mut app) = fixture();
        press(&mut app, KeyCode::F(1));
        let text = draw_text(&mut app, 50, 24);
        assert!(!text.contains("▸ 전체"), "{text}");
        let first = entry(&app).expect("a cursor from the start");
        press(&mut app, KeyCode::Down);
        assert_ne!(entry(&app).unwrap(), first);
        press(&mut app, KeyCode::Left);
        assert!(entry(&app).is_some(), "no list to go to");
        // wider again: the list is there, the cursor stays where it was
        let at = entry(&app);
        let text = draw_text(&mut app, 120, 40);
        assert!(text.contains("▸ 전체"), "{text}");
        assert_eq!(entry(&app), at);
        for (w, h) in [(1, 1), (3, 2), (20, 3), (30, 8), (80, 5), (80, 6), (80, 7)] {
            draw_text(&mut app, w, h);
            press(&mut app, KeyCode::Down);
            press(&mut app, KeyCode::Tab);
            press(&mut app, KeyCode::PageDown);
            draw_text(&mut app, w, h);
            let s = page(&app);
            assert!(
                s.cursor_at().is_none() || s.cursor_touches_view() || h < 6,
                "{w}x{h}"
            );
        }
    });
}

#[test]
fn page_keys_turn_the_table_from_the_list_and_take_the_cursor_along_in_it() {
    with_lang(Lang::Ko, || {
        let (_t, mut app) = fixture();
        press(&mut app, KeyCode::F(1));
        draw_text(&mut app, 100, 24);
        press(&mut app, KeyCode::PageDown);
        assert!(page(&app).scroll > 5);
        assert_eq!((topic(&app).as_str(), entry(&app)), ("전체", None));
        press(&mut app, KeyCode::Right);
        let was = entry(&app).expect("the first in view");
        assert!(page(&app).cursor_in_view());
        press(&mut app, KeyCode::PageDown);
        assert_ne!(entry(&app).unwrap(), was);
        assert!(page(&app).cursor_in_view());
        for _ in 0..200 {
            press(&mut app, KeyCode::PageDown);
        }
        let last = entry(&app);
        press(&mut app, KeyCode::End);
        assert_eq!(entry(&app), last);
        for _ in 0..200 {
            press(&mut app, KeyCode::PageUp);
        }
        let first = entry(&app);
        press(&mut app, KeyCode::Home);
        assert_eq!(entry(&app), first);
        assert_eq!(page(&app).scroll, 0);
    });
}

#[test]
fn the_names_of_the_topics_are_told_apart() {
    for lang in [Lang::Ko, Lang::En] {
        with_lang(lang, || {
            let (_t, app) = fixture();
            for set in app.help_sets_for_tests() {
                let mut names: Vec<&str> = set.sections.iter().map(|s| s.title.as_str()).collect();
                assert!(names.iter().all(|n| !n.is_empty()), "{names:?}");
                names.sort_unstable();
                let all = names.len();
                names.dedup();
                assert_eq!(names.len(), all, "{names:?}");
            }
        });
    }
}

#[test]
fn the_viewers_help_has_both_sets_too() {
    with_lang(Lang::Ko, || {
        let (_t, mut app) = fixture();
        cursor_to(&mut app, "f.txt");
        press(&mut app, KeyCode::F(3));
        help(&mut app);
        assert!(
            page(&app)
                .topic_names()
                .iter()
                .any(|n| n == "뷰어 / 도움말")
        );
        go(&mut app, KeyCode::Tab);
        assert_eq!(page(&app).topic_names()[1], "\\ 메뉴");
        press(&mut app, KeyCode::Esc);
        assert!(app.screen.is_none() && app.viewer.is_some());
    });
}

/// A config read again under the open help leaves topic, set and cursor.
#[test]
fn a_reload_keeps_the_topic_the_set_and_the_entry() {
    with_lang(Lang::Ko, || {
        let (_t, mut app) = fixture();
        help(&mut app);
        go(&mut app, KeyCode::Tab);
        while topic(&app) != "\\ x 도구" {
            go(&mut app, KeyCode::Down);
        }
        go(&mut app, KeyCode::Right);
        go(&mut app, KeyCode::Down);
        let was = (topic(&app), entry(&app), page(&app).scroll);
        app.renew_key_texts();
        draw_text(&mut app, 120, 40);
        assert_eq!((topic(&app), entry(&app), page(&app).scroll), was);
        // the leader key taken away: the plain keys, from their start
        app.settings.leader.keys.clear();
        app.renew_key_texts();
        let text = draw_text(&mut app, 120, 40);
        assert_eq!(topic(&app), "전체");
        assert!(text.contains("파일 작업"), "{text}");
    });
}

// ---- the mouse ----

fn mouse(app: &mut App, kind: MouseEventKind, what: &str) {
    let text = draw_text(app, 120, 40);
    let (row, line) = (text.lines().enumerate())
        .find(|(_, l)| l.contains(what))
        .unwrap_or_else(|| panic!("{what}: {text}"));
    let before = &line[..line.find(what).unwrap()];
    app.handle_event(Event::Mouse(MouseEvent {
        kind,
        column: unicode_width::UnicodeWidthStr::width(before) as u16,
        row: row as u16,
        modifiers: KeyModifiers::NONE,
    }));
    draw_text(app, 120, 40);
}

#[test]
fn a_press_picks_a_topic_or_the_other_tab() {
    with_lang(Lang::Ko, || {
        let (_t, mut app) = fixture();
        app.mono = fake_mono;
        let left = MouseEventKind::Down(MouseButton::Left);
        help(&mut app);
        mouse(&mut app, left, "디렉터리 트리");
        assert_eq!(topic(&app), "전체", "too soon after the box came");
        advance(600);
        mouse(&mut app, left, "디렉터리 트리");
        assert_eq!(topic(&app), "디렉터리 트리");
        assert_eq!(entry(&app), None, "the list has the arrows");
        advance(600);
        mouse(&mut app, left, "\\ 단축키 ");
        assert_eq!(page(&app).topic_names()[1], "\\ 메뉴");
        advance(600);
        // the one that is shown already is no button
        mouse(&mut app, left, "[\\ 단축키]");
        assert_eq!(page(&app).topic_names()[1], "\\ 메뉴");
        assert!(app.dialog.is_none() && app.leader.is_none());
    });
}

#[test]
fn the_wheel_turns_the_table_and_in_the_list_the_topics() {
    with_lang(Lang::Ko, || {
        let (_t, mut app) = fixture();
        app.mono = fake_mono;
        help(&mut app);
        let (up, down) = (MouseEventKind::ScrollUp, MouseEventKind::ScrollDown);
        mouse(&mut app, down, "(빈 파일)");
        mouse(&mut app, down, "(빈 파일)");
        assert_eq!((page(&app).scroll, topic(&app).as_str()), (2, "전체"));
        mouse(&mut app, up, "(빈 파일)");
        assert_eq!(page(&app).scroll, 1);
        for want in ["패널 · 파일 작업", "패널 · 이동", "패널 · 선택·화면"] {
            mouse(&mut app, down, "디렉터리 트리");
            assert_eq!(topic(&app), want);
        }
        mouse(&mut app, up, "디렉터리 트리");
        assert_eq!(topic(&app), "패널 · 이동");
        // with the cursor in the table it stays in view
        go(&mut app, KeyCode::Home);
        go(&mut app, KeyCode::Right);
        for _ in 0..60 {
            app.screen.as_mut().unwrap().roll(true);
            assert!(page(&app).cursor_in_view(), "{}", page(&app).scroll);
        }
        for _ in 0..60 {
            app.screen.as_mut().unwrap().roll(false);
            assert!(page(&app).cursor_in_view(), "{}", page(&app).scroll);
        }
    });
}

// ---- the cursor where the table changes under it ----

fn pair(key: String, text: String) -> crate::help_table::Row {
    let off = false;
    crate::help_table::Row::Pair { key, text, off }
}

/// The help box with one topic of `rows`, the arrows in its table.
fn with_rows(app: &mut App, rows: Vec<crate::help_table::Row>, w: u16, h: u16) {
    let title = "T".to_string();
    let whole_by = None;
    let sections = vec![crate::help_table::Section {
        title,
        whole_by,
        rows,
    }];
    let name = "keys".to_string();
    app.screen = Some(TextScreen::help(
        "Help",
        vec![screen::Set { name, sections }],
    ));
    // (a single topic needs no list)
    draw_text(app, w, h);
}

fn key(app: &App) -> String {
    entry(app).expect("on an entry").0
}

#[test]
fn after_a_new_width_down_goes_on_in_the_column_of_the_cursor() {
    let (_t, mut app) = fixture();
    let rows = (0..30).map(|i| pair(format!("k{i:02}"), "a meaning".into()));
    with_rows(&mut app, rows.collect(), 200, 40);
    press(&mut app, KeyCode::Right);
    // (three columns of ten: the top of the second)
    assert_eq!(key(&app), "k10");
    // narrower: one of fewer and longer columns
    for w in [110, 200, 90, 160] {
        draw_text(&mut app, w, 40);
        assert_eq!(key(&app), "k10", "{w}");
        press(&mut app, KeyCode::Down);
        assert_eq!(key(&app), "k11", "{w}");
        press(&mut app, KeyCode::Up);
    }
}

#[test]
fn right_from_the_last_line_goes_to_the_end_of_a_shorter_column() {
    let (_t, mut app) = fixture();
    let rows = (0..7).map(|i| pair(format!("k{i}"), "a meaning".into()));
    with_rows(&mut app, rows.collect(), 200, 40);
    // three columns: 0 1 2, 3 4, 5 6
    for (code, want) in [
        (KeyCode::Down, "k1"),
        (KeyCode::Down, "k2"),
        (KeyCode::Right, "k4"),
        (KeyCode::Right, "k6"),
        (KeyCode::Right, "k6"),
        (KeyCode::Down, "k2"),
        (KeyCode::Up, "k6"),
        (KeyCode::Left, "k4"),
        (KeyCode::Left, "k1"),
    ] {
        press(&mut app, code);
        assert_eq!(key(&app), want, "{code:?}");
    }
}

#[test]
fn an_entry_taller_than_the_box_keeps_the_cursor_on_the_screen() {
    let (_t, mut app) = fixture();
    let long = "many words ".repeat(120);
    let rows = vec![
        pair("a".into(), "short".into()),
        pair("b".into(), long),
        pair("c".into(), "short".into()),
    ];
    // (narrow: one entry a line)
    with_rows(&mut app, rows, 50, 16);
    press(&mut app, KeyCode::Down);
    assert_eq!(key(&app), "b");
    for down in [true, false] {
        for _ in 0..60 {
            app.screen.as_mut().unwrap().roll(down);
            assert!(page(&app).cursor_touches_view(), "{}", page(&app).scroll);
        }
    }
    // and the keys come past it, both ways
    for _ in 0..9 {
        press(&mut app, KeyCode::PageDown);
    }
    assert_eq!(key(&app), "c");
    for _ in 0..9 {
        press(&mut app, KeyCode::PageUp);
    }
    assert_eq!((key(&app).as_str(), page(&app).scroll), ("a", 0));
}

#[test]
fn a_page_up_over_long_notes_leaves_the_entry() {
    let (_t, mut app) = fixture();
    let note = |i: usize| crate::help_table::Row::Note(format!("note {i}"));
    let mut rows = vec![pair("a".into(), "first".into())];
    rows.extend((0..40).map(note));
    rows.push(pair("b".into(), "last".into()));
    with_rows(&mut app, rows, 80, 16);
    press(&mut app, KeyCode::End);
    assert_eq!(key(&app), "b");
    // the notes go by, page by page, without a cursor
    let mut was = page(&app).scroll;
    while page(&app).scroll > 0 {
        press(&mut app, KeyCode::PageUp);
        draw_text(&mut app, 80, 16);
        assert!(page(&app).scroll < was, "stuck at {was}");
        was = page(&app).scroll;
    }
    assert_eq!(key(&app), "a");
    // among them an arrow goes on to the entry before or after them
    for (code, want) in [(KeyCode::Up, "a"), (KeyCode::Down, "b")] {
        press(&mut app, KeyCode::Home);
        press(&mut app, KeyCode::PageDown);
        press(&mut app, KeyCode::PageDown);
        draw_text(&mut app, 80, 16);
        assert_eq!(entry(&app), None);
        press(&mut app, code);
        assert_eq!(key(&app), want);
        assert!(page(&app).cursor_in_view());
    }
}

#[test]
fn enter_closes_a_box_without_a_list_at_once() {
    let (_t, mut app) = fixture();
    press(&mut app, KeyCode::F(1));
    draw_text(&mut app, 50, 24);
    press(&mut app, KeyCode::Enter);
    assert!(app.screen.is_none());
}

#[test]
fn the_cursor_is_drawn_and_the_match_in_it_can_be_seen() {
    with_lang(Lang::En, || {
        let (_t, mut app) = fixture();
        press(&mut app, KeyCode::F(1));
        type_text(&mut app, "terminal");
        let mut t = Terminal::new(TestBackend::new(120, 40)).unwrap();
        t.draw(|f| app.draw(f)).unwrap();
        let buf = t.backend().buffer().clone();
        let (fg, bg) = (app.theme.cursor_fg, app.theme.cursor_bg);
        let (mut on, mut hit) = (String::new(), String::new());
        let place = screen::help_rect(buf.area);
        for y in place.top()..place.bottom() {
            for x in place.left()..place.right() {
                let cell = &buf[(x, y)];
                match (cell.fg, cell.bg) {
                    (f, b) if (f, b) == (bg, fg) => hit.push_str(cell.symbol()),
                    (f, b) if (f, b) == (fg, bg) => on.push_str(cell.symbol()),
                    _ => {}
                }
            }
        }
        let (keys, _) = entry(&app).expect("on a match");
        assert!(on.contains(keys.split(',').next().unwrap()), "{on}");
        assert_eq!(hit.to_lowercase(), "terminal");
        // in the list the topic is what is coloured
        press(&mut app, KeyCode::Esc);
        t.draw(|f| app.draw(f)).unwrap();
        let buf = t.backend().buffer();
        let row = |y: u16| (place.left() + 1..place.left() + 12).map(move |x| (x, y));
        let cells = (place.top()..place.bottom()).flat_map(row);
        let on: String = cells
            .filter(|&at| buf[at].bg == bg)
            .map(|at| buf[at].symbol())
            .collect();
        assert_eq!(on.trim(), "▸ All");
    });
}
