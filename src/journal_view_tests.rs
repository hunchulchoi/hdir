use super::*;
use crate::i18n::{Lang, with_lang};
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
    assert!(at("── 오늘 ──") < at("10:20 복사 a b.txt 외 1개"));
    assert!(at("10:20") < at("── 어제 ──"));
    assert!(at("── 2026-12-28 ──") < at("08:00 휴지통 한's.txt"));
    assert!(at("── 2026-12-20 ──") < at("07:00 이동 x → prod:/srv/to"));
    let copy = line(&screen, "10:20");
    assert!(
        copy.contains("외 1개 → prod:/srv/to") && copy.contains("[되돌릴 수 없음 · 일부 실패]"),
        "{copy}"
    );
    let gone = line(&screen, "09:00 삭제 old.log · /home/me/from");
    assert!(gone.contains("[영구 삭제 · 되돌릴 수 없음]"), "{gone}");
    assert!(
        line(&screen, "08:00").contains("[Finder에서 되돌리기]"),
        "no trash view here"
    );
}

#[test]
fn journal_view_narrow_keeps_the_state_and_does_not_panic() {
    let screen = draw(&mut pane(), 44, 14);
    let copy = line(&screen, "10:20");
    // (no room for the folder; the name gives a column to the state)
    assert!(
        copy.contains('…') && copy.contains("외 1개  [되돌릴 수 없음]"),
        "{copy}"
    );
    // the name is what one looks for: of a long one both ends are kept, and
    // the folder gives way
    let mut p = pane();
    let long = format!("{}끝.txt", "아주 긴 이름 ".repeat(9));
    let mut e = record(9, "2026-12-31T11:00:00+09:00", Op::Move, &[(&long, true)]);
    e.dst = Some(Place::new(
        None,
        Path::new("/a/very/long/way/to/the/folder"),
    ));
    p.show(Report {
        entries: vec![e],
        ..Report::default()
    });
    let screen = draw(&mut p, 64, 8);
    let moved = line(&screen, "11:00 이동 아주");
    assert!(moved.contains("끝.txt → /"), "{moved}");
    assert!(moved.contains("folder  [되돌릴 수 없음]"), "{moved}");
    assert!(moved.width() <= 64, "{moved}");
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
        one.starts_with(
            "2026-12-31 10:20:30+09:00 복사 a b.txt 외 1개 /home/me/from → prod:/srv/to"
        ),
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

/// [`super::row`] with the state the record has.
fn row(e: &Entry, width: usize, trash_view: bool) -> String {
    super::row(e, width, crate::journal_undo::state(e, trash_view))
}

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
    done.undone.add(done.original(&done.items[0]));
    let mut some = known(record(4, &at(4), Op::Rename, &[("a", true), ("b", true)]));
    some.undone.add(some.original(&some.items[0]));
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

#[test]
fn journal_view_each_kind_of_record_names_its_item() {
    let row_of = |op: Op, items: &[(&str, bool)], to: Option<&str>| {
        let mut e = record(1, "2026-12-31T10:20:30+09:00", op, items);
        if matches!(op, Op::Mkdir | Op::NewFile) {
            e.dst = e.src.take();
        }
        if let (Some(to), Some(i)) = (to, e.items.first_mut()) {
            i.to = Some(crate::journal::Stored::of(to));
        }
        // (the words of the state are told by another test)
        let line = row(&e, 90, false);
        line.split("  [")
            .next()
            .unwrap_or_default()
            .trim()
            .to_string()
    };
    let one = &[("a", true)][..];
    let two = &[("a", true), ("b", true)][..];
    assert_eq!(row_of(Op::Rename, one, Some("z")), "10:20 이름 변경 a → z");
    assert_eq!(
        row_of(Op::BatchRename, two, Some("z")),
        "10:20 일괄 이름 변경 a → z 외 1개"
    );
    let made = "10:20 새 폴더 a · /home/me/from";
    assert_eq!(row_of(Op::Mkdir, one, None), made);
    assert_eq!(
        row_of(Op::Trash, two, None),
        "10:20 휴지통 a 외 1개 · /home/me/from"
    );
    // a line of the file that names nothing
    assert_eq!(row_of(Op::Copy, &[], None), "10:20 복사 0개 → prod:/srv/to");
}

#[test]
fn journal_view_the_detail_says_what_was_replaced_or_merged() {
    let mut e = record(
        1,
        "2026-12-31T10:20:30+09:00",
        Op::Copy,
        &[("a", true), ("b", true), ("c", true)],
    );
    e.items[0].overwritten = true;
    e.items[1].merged = true;
    let lines: Vec<String> = e.items.iter().map(|i| item_line(&e, i)).collect();
    assert_eq!(lines[0], "됨    a  있던 파일을 덮어씀");
    assert_eq!(lines[1], "됨    b  있던 폴더에 합침");
    assert_eq!(lines[2], "됨    c");
}

#[test]
fn journal_view_a_record_that_names_no_folder_leads_nowhere() {
    let e = Entry {
        items: vec![Item::new("x", None)],
        ..Entry::default()
    };
    assert_eq!(goto_of(&e, &e.items[0]), Goto::Unknown);
    // (a folder without a name is that of hdir itself)
    let mut e = e;
    e.src = Some(Place::new(None, Path::new("")));
    assert_eq!(goto_of(&e, &e.items[0]), Goto::Unknown);
}

#[test]
fn journal_view_a_file_left_half_renamed_is_found_under_the_name_it_has() {
    let mut e = record(
        1,
        "2026-12-31T10:20:30+09:00",
        Op::BatchRename,
        &[("a", false)],
    );
    e.items[0].result = crate::journal::PARTIAL.into();
    e.items[0].to = Some(crate::journal::Stored::of(".hdir-rename-a.tmp"));
    let Goto::Folder { dir, name, .. } = goto_of(&e, &e.items[0]) else {
        panic!("nowhere")
    };
    assert_eq!(dir, Path::new("/home/me/from"));
    assert_eq!(name, ".hdir-rename-a.tmp");
}

#[test]
fn journal_view_paths_are_written_as_their_computer_writes_them() {
    let mut e = record(1, "2026-12-31T10:20:30+09:00", Op::Trash, &[("a", true)]);
    let other = Path::new("/home/me").join("other");
    e.items[0].dir = Some(crate::journal::Stored::of(&other));
    let here = other.join("a").display().to_string();
    assert_eq!(item_line(&e, &e.items[0]), format!("됨    {here}"));
    e.src = Some(Place::new(Some("prod"), Path::new("/srv")));
    e.items[0].dir = Some(crate::journal::Stored::of("/srv/other"));
    assert_eq!(item_line(&e, &e.items[0]), "됨    /srv/other/a");
}

/// The name is what a line is for: the words of the state and the folder give
/// way to it.
#[test]
fn journal_view_a_narrow_line_keeps_the_name() {
    let mut e = record(
        1,
        "2026-12-31T10:20:30+09:00",
        Op::Delete,
        &[("gone", false), ("half", false), ("c", false)],
    );
    for i in &mut e.items {
        i.result = crate::journal::PARTIAL.into();
    }
    e.src = Some(Place::new(Some("web-1"), Path::new("/srv/t")));
    with_lang(Lang::En, || {
        let wide = row(&e, 100, false);
        assert!(wide.contains("gone and 2 more · web-1:/srv/t"), "{wide}");
        assert!(
            wide.contains("[deleted for good · cannot undo · partly failed]"),
            "{wide}"
        );
        for width in [58, 50, 46] {
            let line = row(&e, width, false);
            assert!(line.contains("gone and 2 more"), "{width}: {line}");
            assert!(line.contains("[cannot undo]"), "{width}: {line}");
            assert!(line.width() <= width, "{width}: {line}");
        }
        // no folder that is nothing but a `…`
        for width in 20..100 {
            let line = row(&e, width, false);
            assert!(!line.contains("· …"), "{width}: {line}");
        }
    });
}

#[test]
fn journal_view_a_narrow_row_keeps_the_undo_word() {
    let at = "2026-12-31T11:00:00+09:00";
    let can = known(record(1, at, Op::Rename, &[("a.txt", true), ("b", false)]));
    let cannot = record(2, at, Op::Copy, &[("a.txt", false)]);
    let gone = record(3, at, Op::Delete, &[("a.txt", true)]);
    for (e, word) in [
        (&can, "[되돌리기 가능]"),
        (&cannot, "[되돌릴 수 없음]"),
        (&gone, "[되돌릴 수 없음]"),
    ] {
        // the narrowest line that holds the head and the word
        let line = row(e, 36, false);
        assert!(line.contains(word), "{line}");
        assert!(
            !line.contains("일부 실패") && !line.contains("영구"),
            "{line}"
        );
    }
}

#[test]
fn journal_view_the_states_are_worked_out_once_when_read() {
    let names: Vec<String> = (0..1000).map(|n| format!("f{n}")).collect();
    let items: Vec<(&str, bool)> = names.iter().map(|n| (n.as_str(), true)).collect();
    let mut e = known(record(1, "2026-12-31T11:00:00+09:00", Op::Rename, &items));
    for i in 0..999 {
        e.undone.add(e.original(&e.items[i]));
    }
    let mut p = JournalPane::new(None, Arc::default());
    p.set_today(today_is());
    p.show(Report {
        entries: vec![e],
        ..Report::default()
    });
    let count = || crate::journal_undo::STATES.with(std::cell::Cell::get);
    draw(&mut p, 100, 10);
    let before = count();
    for _ in 0..3 {
        let screen = draw(&mut p, 100, 10);
        assert!(
            line(&screen, "11:00").contains("[일부 되돌림]"),
            "{screen:#?}"
        );
    }
    assert_eq!(count(), before, "worked out again while drawing");
}

/// No list of the trash on macOS: the record can still be put back, there.
#[test]
fn journal_view_a_trash_record_without_a_trash_view_points_to_finder() {
    let e = record(1, "2026-12-31T11:00:00+09:00", Op::Trash, &[("a", true)]);
    let mut p = JournalPane::new(None, Arc::default());
    p.set_today(today_is());
    p.show(Report {
        entries: vec![e],
        ..Report::default()
    });
    let screen = draw(&mut p, 100, 10);
    assert!(
        line(&screen, "11:00").contains("[Finder에서 되돌리기]"),
        "{screen:#?}"
    );
}

/// Two steps, the second failed.
fn recipe() -> Entry {
    let mut e = record(
        1,
        "2026-12-31T10:20:30+09:00",
        Op::Recipe,
        &[("run_here", true), ("check", false)],
    );
    e.title = Some(journal::Stored::of("배포\u{1b}[31m"));
    e.src = None;
    e.dst = Some(Place::new(Some("web-1"), Path::new("")));
    for (n, i) in e.items.iter_mut().enumerate() {
        i.step = Some(n + 1);
    }
    e.items[0].no_undo = true;
    e
}

#[test]
fn journal_view_a_recipe_shows_its_name_its_server_and_its_steps() {
    let e = recipe();
    assert_eq!(
        row(&e, 100, false).trim(),
        "10:20 레시피 배포?[31m · 단계 2개 → web-1  [되돌릴 수 없음 · 일부 실패]"
    );
    assert_eq!(
        one_line(&e, false),
        "2026-12-31 10:20:30+09:00 레시피 배포?[31m · 단계 2개 → web-1 [되돌릴 수 없음 · 일부 실패]"
    );
    let first = item_line(&e, &e.items[0]);
    assert_eq!(first, "됨    1단계 이 컴퓨터에서 실행  되돌릴 수 없음");
    assert_eq!(item_line(&e, &e.items[1]), "실패  2단계 확인  권한 없음");
    let head = head(&e, today_is(), crate::journal_undo::state(&e, false));
    assert!(
        head[0].ends_with("레시피 · 배포?[31m · 단계 2개"),
        "{head:?}"
    );
    assert_eq!(head[1], "대상: web-1");
    for i in &e.items {
        assert_eq!(goto_of(&e, i), Goto::Unknown);
    }
    with_lang(Lang::En, || {
        assert_eq!(
            row(&e, 100, false).trim(),
            "10:20 Recipe 배포?[31m · 2 steps → web-1  [cannot undo · partly failed]"
        );
        let first = item_line(&e, &e.items[0]);
        assert_eq!(first, "ok      step 1, run here  cannot undo");
    });
}

#[test]
fn journal_view_a_recipe_is_found_by_its_name_and_its_steps() {
    let mut p = pane();
    let mut entries = four();
    entries.push(recipe());
    p.show(Report {
        entries,
        ..Report::default()
    });
    for word in ["배포", "확인", "레시피", "web-1"] {
        press(&mut p, KeyCode::Char('/'));
        for c in word.chars() {
            press(&mut p, KeyCode::Char(c));
        }
        press(&mut p, KeyCode::Enter);
        let screen = draw(&mut p, 100, 20).join("\n");
        assert!(
            screen.contains("단계 2개") && !screen.contains("old.log"),
            "{word}: {screen}"
        );
        press(&mut p, KeyCode::Esc);
    }
}

/// Where there is no room for all, that it cannot be undone goes first, then
/// how many steps it has.
#[test]
fn journal_view_a_recipe_in_a_narrow_window_keeps_its_name() {
    let mut e = recipe();
    e.title = Some(journal::Stored::of("nightly-build"));
    let of = |width| row(&e, width, false).trim().to_string();
    assert_eq!(
        of(70),
        "10:20 레시피 nightly-build → web-1  [되돌릴 수 없음 · 일부 실패]"
    );
    assert_eq!(
        of(60),
        "10:20 레시피 nightly-build → web-1  [되돌릴 수 없음]"
    );
    let narrow = of(48);
    assert!(
        narrow.contains('…') && narrow.ends_with("→ web-1  [되돌릴 수 없음]"),
        "{narrow}"
    );
}

#[test]
fn journal_view_the_new_records_say_what_and_whether_they_go_back() {
    let mut chmod = known(record(
        1,
        "2026-12-31T11:00:00+09:00",
        Op::Chmod,
        &[("a b", true)],
    ));
    (chmod.items[0].mode_was, chmod.items[0].mode_now) = (Some(0o644), Some(0o600));
    let mut below = known(record(
        2,
        "2026-12-31T12:00:00+09:00",
        Op::Chown,
        &[("dir", true)],
    ));
    (below.items[0].owner_was, below.items[0].owner_now) = (Some((1, 2)), Some((3, 4)));
    below.items[0].recursive = true;
    let restore = known(record(
        3,
        "2026-12-31T13:00:00+09:00",
        Op::Restore,
        &[("r", true)],
    ));
    let mut restore = restore;
    restore.items[0].size = Some(1); // a file: a folder would need counts
    let purge = record(4, "2026-12-31T14:00:00+09:00", Op::Purge, &[("p", true)]);
    assert_eq!(item_line(&chmod, &chmod.items[0]), "됨    a b  0644 → 0600");
    assert_eq!(
        item_line(&below, &below.items[0]),
        "됨    dir  1:2 → 3:4  하위 폴더까지"
    );
    let mut p = JournalPane::new(None, Arc::default());
    p.set_today(today_is());
    p.show(Report {
        entries: vec![purge, restore, below, chmod],
        ..Report::default()
    });
    let screen = draw(&mut p, 100, 16);
    for (time, op, word) in [
        ("14:00", "휴지통에서 삭제", "[영구 삭제 · 되돌릴 수 없음]"),
        ("13:00", "복원", "[되돌리기 가능]"),
        ("12:00", "소유자 변경", "[되돌릴 수 없음]"),
        ("11:00", "권한 변경", "[되돌리기 가능]"),
    ] {
        let line = line(&screen, time);
        assert!(line.contains(op) && line.contains(word), "{screen:#?}");
    }
}

/// A plugin may move a file and rename it at once.
#[test]
fn goto_a_moved_item_by_the_name_it_got() {
    let mut e = Entry::new(Op::Move);
    e.src = Some(Place::new(None, Path::new("/home/me/from")));
    e.dst = Some(Place::new(None, Path::new("/home/me/to")));
    let mut item = Item::new("old", None);
    item.to = Some(journal::Stored::of("new"));
    e.items.push(item);
    let want = Goto::Folder {
        host: None,
        dir: "/home/me/to".into(),
        name: "new".into(),
    };
    assert_eq!(goto_of(&e, &e.items[0]), want);
}
