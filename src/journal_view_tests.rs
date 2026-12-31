use super::*;
use crate::journal::{Entry, Item, Op, Place, Report};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::style::Modifier;
use std::path::Path;

/// 2026-12-31 (a Thursday).
fn today_is() -> i64 {
    day_of("2026-12-31T00:00:00+09:00").unwrap()
}

fn record(n: usize, ts: &str, op: Op, items: &[(&str, bool)]) -> Entry {
    let mut e = Entry {
        id: format!("id{n}"),
        ts: ts.to_string(),
        op,
        ..Entry::default()
    };
    e.src = Some(Place::new(None, Path::new("/home/me/from")));
    if matches!(op, Op::Copy | Op::Move) {
        e.dst = Some(Place::new(Some("prod"), Path::new("/srv/to")));
    }
    e.items = items
        .iter()
        .map(|(name, ok)| Item::new(name, (!ok).then_some("권한 없음")))
        .collect();
    e
}

/// Today, yesterday, last Monday of the same week, and the week before.
fn four() -> Vec<Entry> {
    vec![
        record(
            4,
            "2026-12-31T10:20:30+09:00",
            Op::Copy,
            &[("a b.txt", true), ("c", false)],
        ),
        record(
            3,
            "2026-12-30T09:00:00+09:00",
            Op::Delete,
            &[("old.log", true)],
        ),
        record(
            2,
            "2026-12-28T08:00:00+09:00",
            Op::Trash,
            &[("한's.txt", true)],
        ),
        record(1, "2026-12-20T07:00:00+09:00", Op::Move, &[("x", true)]),
    ]
}

fn pane() -> JournalPane {
    let mut p = JournalPane::new(None, Arc::default());
    p.set_today(today_is());
    p.show(Report {
        entries: four(),
        ..Report::default()
    });
    p
}

fn draw(p: &mut JournalPane, w: u16, h: u16) -> Vec<String> {
    let theme = crate::theme::builtin("mdir").unwrap();
    let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
    term.draw(|f| {
        let area = f.area();
        let hint = hint(usize::from(w).saturating_sub(3), p.inside());
        render(f, area, p, &theme, &hint, false, Instant::now(), today_is());
    })
    .unwrap();
    let buf = term.backend().buffer().clone();
    (0..h)
        .map(|y| {
            let mut row = String::new();
            let mut x = 0;
            while x < w {
                let symbol = buf[(x, y)].symbol();
                row.push_str(symbol);
                x += (symbol.width() as u16).max(1);
            }
            row.trim_end_matches([' ', '│']).to_string()
        })
        .collect()
}

fn press(p: &mut JournalPane, code: KeyCode) -> Outcome {
    let settings = crate::config::load_settings(None);
    p.key(KeyEvent::new(code, KeyModifiers::NONE), &settings.keymap)
}

fn line<'a>(screen: &'a [String], what: &str) -> &'a str {
    screen
        .iter()
        .find(|l| l.contains(what))
        .unwrap_or_else(|| panic!("no {what}: {screen:#?}"))
}

#[test]
fn journal_view_wide_has_day_headings_states_and_counts() {
    let screen = draw(&mut pane(), 100, 16);
    assert!(screen[0].contains("작업 저널 1/4"), "{screen:#?}");
    assert!(screen[1].contains("오늘 1건 · 이번 주 3건"), "{screen:#?}");
    let at = |what: &str| screen.iter().position(|l| l.contains(what)).unwrap();
    assert!(at("── 오늘 ──") < at("10:20 복사 2개"));
    assert!(at("10:20") < at("── 어제 ──"));
    assert!(at("── 2026-12-28 ──") < at("08:00 휴지통 1개"));
    assert!(at("── 2026-12-20 ──") < at("07:00 이동 1개"));
    let copy = line(&screen, "10:20");
    assert!(
        copy.contains("/home/me/from → prod:/srv/to")
            && copy.contains("[되돌릴 수 없음 · 일부 실패]"),
        "{copy}"
    );
    assert!(line(&screen, "09:00").contains("[영구 삭제 · 되돌릴 수 없음]"));
    assert!(
        line(&screen, "08:00").contains("[되돌릴 수 없음]"),
        "no trash view here"
    );
}

#[test]
fn journal_view_narrow_keeps_the_state_and_does_not_panic() {
    let screen = draw(&mut pane(), 44, 14);
    let copy = line(&screen, "10:20");
    assert!(copy.contains("일부 실패]") && copy.contains('…'), "{copy}");
    for w in 0..40 {
        for h in 0..8 {
            draw(&mut pane(), w.max(1), h.max(1));
        }
    }
}

#[test]
fn journal_view_the_cursor_stays_in_sight_below_the_headings() {
    let mut p = pane();
    for step in 0..4 {
        let screen = draw(&mut p, 80, 6);
        let time = ["10:20", "09:00", "08:00", "07:00"][step];
        assert!(
            screen.iter().any(|l| l.contains(time)),
            "{step}: {screen:#?}"
        );
        press(&mut p, KeyCode::Down);
    }
    press(&mut p, KeyCode::Home);
    let screen = draw(&mut p, 80, 6);
    assert!(
        screen.iter().any(|l| l.contains("── 오늘 ──")),
        "{screen:#?}"
    );
}

#[test]
fn journal_view_the_detail_lists_each_item_and_its_end() {
    let mut p = pane();
    press(&mut p, KeyCode::Enter);
    let screen = draw(&mut p, 90, 16);
    assert!(line(&screen, "원래").contains("/home/me/from"));
    assert!(line(&screen, "대상").contains("prod:/srv/to"));
    assert!(line(&screen, "a b.txt").contains('됨'));
    let bad = line(&screen, "실패  c");
    assert!(bad.contains("권한 없음"), "{bad}");
    // `o` goes by the item under the cursor: the failed one is still here
    let Outcome::Go(Goto::Folder { host, dir, name }) = press(&mut p, KeyCode::Char('o')) else {
        panic!("o")
    };
    assert_eq!(
        (host.as_deref(), name.to_str()),
        (Some("prod"), Some("a b.txt"))
    );
    assert_eq!(dir, Path::new("/srv/to"));
    press(&mut p, KeyCode::Down);
    let Outcome::Go(Goto::Folder { host, dir, .. }) = press(&mut p, KeyCode::Char('o')) else {
        panic!("o")
    };
    assert_eq!((host, dir), (None, "/home/me/from".into()));
    assert!(matches!(press(&mut p, KeyCode::Esc), Outcome::None));
    assert!(!p.inside());
}

#[test]
fn journal_view_slash_filters_by_name_folder_server_and_op() {
    for (typed, left) in [
        ("A B", 1),
        ("srv", 2),
        ("prod", 2),
        ("휴지통", 1),
        ("from", 4),
        ("zzz", 0),
    ] {
        let mut p = pane();
        press(&mut p, KeyCode::Char('/'));
        for c in typed.chars() {
            press(&mut p, KeyCode::Char(c));
        }
        assert_eq!(p.shown.len(), left, "{typed}");
        draw(&mut p, 80, 12);
        press(&mut p, KeyCode::Enter);
        press(&mut p, KeyCode::Esc);
        assert_eq!(p.shown.len(), 4);
    }
}

#[test]
fn journal_view_brackets_go_through_today_this_week_and_all() {
    let mut p = pane();
    let mut got = Vec::new();
    for key in [']', ']', ']', '[', '[', '['] {
        press(&mut p, KeyCode::Char(key));
        got.push(p.shown.len());
    }
    assert_eq!(got, [1, 3, 4, 3, 1, 4]);
    press(&mut p, KeyCode::Char('t'));
    assert_eq!(p.shown.len(), 4, "t does nothing");
    press(&mut p, KeyCode::Char(']'));
    let screen = draw(&mut p, 80, 12);
    assert!(screen[1].contains("[오늘만]"), "{screen:#?}");
}

#[test]
fn journal_view_copy_remove_and_clear() {
    let mut p = pane();
    let Outcome::Copy(one) = press(&mut p, KeyCode::Char('y')) else {
        panic!("y")
    };
    assert!(
        one.starts_with("2026-12-31 10:20:30+09:00 복사 2개 "),
        "{one}"
    );
    assert_eq!(one.lines().count(), 1);
    press(&mut p, KeyCode::Char(']'));
    let Outcome::Copy(all) = press(&mut p, KeyCode::Char('Y')) else {
        panic!("Y")
    };
    assert_eq!(all.lines().count(), 1, "what is shown");
    assert!(matches!(
        press(&mut p, KeyCode::Char('d')),
        Outcome::AskRemove(e) if e.id == "id4"
    ));
    assert!(matches!(
        press(&mut p, KeyCode::Char('c')),
        Outcome::AskClear {
            total: 4,
            filtered: true,
            ..
        }
    ));
}

#[test]
fn journal_view_where_o_leads() {
    let mut e = record(1, "2026-12-31T00:00:00+09:00", Op::Rename, &[("old", true)]);
    e.items[0].to = Some(crate::journal::Stored::of("new"));
    assert_eq!(
        goto_of(&e, &e.items[0]),
        Goto::Folder {
            host: None,
            dir: "/home/me/from".into(),
            name: "new".into()
        }
    );
    e.op = Op::Trash;
    assert_eq!(goto_of(&e, &e.items[0]), Goto::Trash);
    e.op = Op::Delete;
    assert_eq!(goto_of(&e, &e.items[0]), Goto::Deleted);
}

#[test]
fn journal_view_a_partial_item_is_said_to_be_partial() {
    let mut e = record(1, "2026-12-31T00:00:00+09:00", Op::Move, &[("half", true)]);
    e.items[0].result = crate::journal::PARTIAL.to_string();
    let text = detail(&e, today_is(), true).join("\n");
    assert!(text.contains("일부  half"), "{text}");
}

#[test]
fn journal_view_o_goes_where_each_item_is() {
    let folder = |host: Option<&str>, dir: &str, name: &str| Goto::Folder {
        host: host.map(str::to_string),
        dir: dir.into(),
        name: name.into(),
    };
    // what was not deleted is where it was
    for result in [crate::journal::FAILED, crate::journal::PARTIAL] {
        let mut e = record(1, "2026-12-31T00:00:00+09:00", Op::Delete, &[("d", true)]);
        e.items[0].result = result.to_string();
        assert_eq!(goto_of(&e, &e.items[0]), folder(None, "/home/me/from", "d"));
    }
    // a rename goes to the folder it went to
    let mut e = record(
        1,
        "2026-12-31T00:00:00+09:00",
        Op::BatchRename,
        &[("old", true)],
    );
    e.items[0].to = Some(crate::journal::Stored::of("new"));
    e.items[0].to_dir = Some(crate::journal::Stored::of("/home/me/other"));
    assert_eq!(
        goto_of(&e, &e.items[0]),
        folder(None, "/home/me/other", "new")
    );
    // a partial move is at the destination
    let mut e = record(1, "2026-12-31T00:00:00+09:00", Op::Move, &[("x", true)]);
    e.items[0].result = crate::journal::PARTIAL.to_string();
    assert_eq!(
        goto_of(&e, &e.items[0]),
        folder(Some("prod"), "/srv/to", "x")
    );
    // a server's place without its name is not this computer's
    e.dst.as_mut().unwrap().host = None;
    assert_eq!(goto_of(&e, &e.items[0]), Goto::Unknown);
}

// ---- HDIR-569: what can be undone ----

fn known(mut e: Entry) -> Entry {
    for i in &mut e.items {
        (i.dev, i.ino, i.mtime) = (Some(1), Some(2), Some(3));
    }
    e
}

#[test]
fn journal_view_every_record_says_in_words_whether_it_can_be_undone() {
    let at = |n: usize| format!("2026-12-31T1{n}:00:00+09:00");
    let can = known(record(1, &at(1), Op::Rename, &[("a", true)]));
    let mut partly = known(record(2, &at(2), Op::Rename, &[("a", true), ("m", true)]));
    partly.items[1].merged = true;
    let mut done = known(record(3, &at(3), Op::Rename, &[("a", true)]));
    done.undone.done = vec![done.original(&done.items[0])];
    let mut some = known(record(4, &at(4), Op::Rename, &[("a", true), ("b", true)]));
    some.undone.done = vec![some.original(&some.items[0])];
    let cannot = record(5, &at(5), Op::Copy, &[("a", true)]);
    let mut p = JournalPane::new(None, Arc::default());
    p.set_today(today_is());
    p.show(Report {
        entries: vec![cannot, some, done, partly, can],
        ..Report::default()
    });
    let words = [
        ("15:00", "[되돌릴 수 없음]"),
        ("14:00", "[일부 되돌림]"),
        ("13:00", "[되돌림 완료]"),
        ("12:00", "[일부만 가능]"),
        ("11:00", "[되돌리기 가능]"),
    ];
    for width in [100, 44] {
        let screen = draw(&mut p, width, 16);
        for (time, word) in words {
            assert!(line(&screen, time).contains(word), "{width}: {screen:#?}");
        }
    }
    crate::i18n::with_lang(crate::i18n::Lang::En, || {
        let screen = draw(&mut p, 100, 16);
        for (time, word) in [
            ("15:00", "[cannot undo]"),
            ("14:00", "[partly undone]"),
            ("13:00", "[undone]"),
            ("12:00", "[partly]"),
            ("11:00", "[can undo]"),
        ] {
            assert!(line(&screen, time).contains(word), "{screen:#?}");
        }
    });
}

#[test]
fn journal_view_u_asks_to_undo_the_record_and_the_hint_says_so() {
    let mut p = pane();
    assert!(hint(100, false).contains("u:되돌리기"));
    assert!(hint(100, true).contains("u 되돌리기"));
    for _ in 0..2 {
        assert!(matches!(press(&mut p, KeyCode::Char('u')), Outcome::Undo(id) if id == "id4"));
        press(&mut p, KeyCode::Enter);
    }
}

#[test]
fn journal_view_what_cannot_be_undone_is_greyed() {
    let can = known(record(
        1,
        "2026-12-31T11:00:00+09:00",
        Op::Rename,
        &[("a", true)],
    ));
    let cannot = record(2, "2026-12-31T12:00:00+09:00", Op::Copy, &[("a", true)]);
    let third = known(record(
        3,
        "2026-12-31T13:00:00+09:00",
        Op::Rename,
        &[("a", true)],
    ));
    let mut p = JournalPane::new(None, Arc::default());
    p.set_today(today_is());
    p.show(Report {
        entries: vec![third, cannot, can],
        ..Report::default()
    });
    let theme = crate::theme::builtin("mdir").unwrap();
    let mut term = Terminal::new(TestBackend::new(100, 10)).unwrap();
    term.draw(|f| {
        let area = f.area();
        render(
            f,
            area,
            &mut p,
            &theme,
            "",
            false,
            Instant::now(),
            today_is(),
        );
    })
    .unwrap();
    let buf = term.backend().buffer();
    let dim = |time: &str| {
        let y = (0..10)
            .find(|&y| {
                let row: String = (0..100).map(|x| buf[(x, y)].symbol()).collect();
                row.contains(time)
            })
            .unwrap();
        buf[(3, y)].modifier.contains(Modifier::DIM)
    };
    assert!(dim("12:00"), "the copy");
    assert!(!dim("11:00") && !dim("13:00"));
}
