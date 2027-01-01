use super::*;
use std::fs;
use std::time::Duration;
use tempfile::tempdir;

/// 2026-12-31T12:00:00+00:00
const NOW: i64 = 1_798_718_400;

fn at(ts: i64) -> String {
    crate::failure_log::stamp(ts, None)
}

fn sample(n: usize, ts: i64) -> Entry {
    let mut e = Entry::new(Op::Copy);
    e.id = format!("id{n}");
    e.ts = at(ts);
    e.src = Some(Place::new(None, Path::new("/a b")));
    e.dst = Some(Place::new(Some("서버"), Path::new("/한 글")));
    e.items.push(Item::new("it's \"q\" 한.txt", None));
    e
}

fn ids(r: &Report) -> Vec<&str> {
    r.entries.iter().map(|e| e.id.as_str()).collect()
}

fn read(dir: &Path) -> Report {
    read_report(dir, KEEP_DAYS, NOW)
}

#[test]
fn journal_round_trip_keeps_names_exactly() {
    let t = tempdir().unwrap();
    let cfg = t.path().join("설정 's'");
    assert_eq!(read(&cfg), Report::default());
    let mut a = sample(1, NOW - 5);
    a.items.push(Item::new("token=abc.txt", Some("권한 없음")));
    append(&cfg, &a, KEEP_DAYS, NOW).unwrap();
    append(&cfg, &sample(2, NOW), KEEP_DAYS, NOW).unwrap();
    let r = read(&cfg);
    assert_eq!(ids(&r), ["id2", "id1"]);
    assert_eq!(r.entries[1], a);
    assert_eq!(r.entries[1].items[1].name.os(), "token=abc.txt");
    let text = fs::read_to_string(file(&cfg)).unwrap();
    assert_eq!(text.lines().count(), 2);
}

#[cfg(unix)]
#[test]
fn journal_a_name_that_is_no_text_comes_back() {
    use std::os::unix::ffi::OsStrExt;
    let raw = OsStr::from_bytes(b"a\xff b");
    let stored = Stored::of(raw);
    let back: Stored = serde_json::from_str(&serde_json::to_string(&stored).unwrap()).unwrap();
    assert_eq!(back.os(), raw);
    assert!(stored.shown().contains(" b"));
}

#[test]
fn journal_broken_lines_unknown_ops_and_fields_are_tolerated() {
    let t = tempdir().unwrap();
    append(t.path(), &sample(1, NOW - 9), KEEP_DAYS, NOW).unwrap();
    let mut text = fs::read_to_string(file(t.path())).unwrap();
    text.push_str("not json\n{}\n\n");
    text.push_str(&format!(
        "{{\"op\":\"later\",\"ts\":\"{}\",\"undoes\":\"id1\"}}\n",
        at(NOW)
    ));
    text.push_str(&format!(
        "{{\"id\":\"new\",\"ts\":\"{}\",\"op\":\"mkdir\",\"later\":[1],\"items\":[{{\"name\":\"d\",\"result\":\"ok\",\"x\":1}}]}}\n",
        at(NOW)
    ));
    text.push_str("{\"id\":\"cut\",\"ts");
    fs::write(file(t.path()), text).unwrap();
    let r = read(t.path());
    assert_eq!(ids(&r), ["new", "id1"]);
    assert_eq!(r.damaged, 3);
    // a cut back keeps the line of an operation it does not know
    let kept = trimmed(&fs::read(file(t.path())).unwrap(), 0, 100, 1 << 20);
    let kept = String::from_utf8(kept).unwrap();
    assert!(
        kept.contains("\"later\"") && !kept.contains("not json"),
        "{kept}"
    );
}

#[test]
fn journal_items_are_capped_and_the_failed_ones_stay() {
    let mut e = sample(1, NOW);
    e.items = (0..MAX_ITEMS + 7)
        .map(|n| Item::new(format!("{n}"), (n > MAX_ITEMS + 4).then_some("no")))
        .collect();
    e.cap();
    assert_eq!((e.items.len(), e.items_truncated), (MAX_ITEMS, 7));
    assert_eq!(e.count(), MAX_ITEMS + 7);
    assert!(e.failed_some());
}

#[test]
fn journal_stamps_are_read_with_their_offset() {
    assert_eq!(parse_stamp("2026-12-31T21:00:00+09:00"), Some(NOW));
    assert_eq!(parse_stamp("2026-12-31T08:30:00-03:30"), Some(NOW));
    assert_eq!(parse_stamp("2026-12-31T12:00:00+00:00"), Some(NOW));
    assert_eq!(parse_stamp("어제"), None);
    // exactly as it is written, or a line could bring anything to the screen
    for odd in [
        "2026-12-31T21:00:00+09:00\u{1b}[2J",
        "2026\u{1b}12-31T21:00:00+09:00",
        "2026-12-31 21:00:00+09:00",
        "2026-12-31T21:00:00+09.00",
        "2026-12-31T21:+1:00+09:00",
    ] {
        assert_eq!(parse_stamp(odd), None, "{odd:?}");
    }
    assert_eq!(parse_stamp(""), None);
}

#[test]
fn journal_old_records_are_not_shown_and_are_cut() {
    let t = tempdir().unwrap();
    fs::create_dir(record_file::folder(t.path())).unwrap();
    let old = line(&sample(1, NOW - 31 * DAY));
    let young = line(&sample(2, NOW - 29 * DAY));
    fs::write(file(t.path()), format!("{old}{young}")).unwrap();
    assert_eq!(ids(&read(t.path())), ["id2"]);
    assert_eq!(ids(&read_report(t.path(), 40, NOW)), ["id2", "id1"]);
    append(t.path(), &sample(3, NOW), 40, NOW).unwrap();
    assert_eq!(
        fs::read_to_string(file(t.path())).unwrap().lines().count(),
        3
    );
    // (a day of slack, so that not every append rewrites the file)
    append(t.path(), &sample(4, NOW), 29, NOW + DAY / 2).unwrap();
    let text = fs::read_to_string(file(t.path())).unwrap();
    assert!(
        !text.contains("\"id1\"") && text.contains("\"id4\""),
        "{text}"
    );
}

#[test]
fn journal_is_cut_by_count() {
    let t = tempdir().unwrap();
    fs::create_dir(record_file::folder(t.path())).unwrap();
    let old: String = (0..MAX_ENTRIES + SLACK)
        .map(|n| line(&sample(n, NOW)))
        .collect();
    fs::write(file(t.path()), old).unwrap();
    assert_eq!(read(t.path()).entries.len(), MAX_ENTRIES);
    append(t.path(), &sample(99_999, NOW), KEEP_DAYS, NOW).unwrap();
    let text = fs::read_to_string(file(t.path())).unwrap();
    assert_eq!(text.lines().count(), MAX_ENTRIES);
    assert_eq!(read(t.path()).entries[0].id, "id99999");
}

#[test]
fn journal_is_cut_by_size() {
    let t = tempdir().unwrap();
    fs::create_dir(record_file::folder(t.path())).unwrap();
    let mut big = sample(1, NOW);
    big.items = (0..MAX_ITEMS)
        .map(|n| Item::new(format!("{n:0>100}"), None))
        .collect();
    let one = line(&big);
    let many = MAX_BYTES as usize / one.len() + 1;
    fs::write(file(t.path()), one.repeat(many)).unwrap();
    append(t.path(), &sample(2, NOW), KEEP_DAYS, NOW).unwrap();
    let size = fs::metadata(file(t.path())).unwrap().len() as usize;
    assert!(size <= TRIM_TO && size > TRIM_TO - one.len(), "{size}");
    assert_eq!(read(t.path()).entries[0].id, "id2");
}

#[test]
fn journal_writers_at_once_lose_and_tear_nothing() {
    let t = tempdir().unwrap();
    std::thread::scope(|s| {
        for w in 0..4 {
            let dir = t.path();
            s.spawn(move || {
                let mut counted = Counted::default();
                for n in 0..50 {
                    let e = sample(w * 1000 + n, NOW);
                    // (no limit on the turn: a busy machine only takes longer)
                    let wait = Duration::from_secs(600);
                    append_with(dir, &e, KEEP_DAYS, NOW, wait, &mut counted).unwrap();
                }
            });
        }
    });
    let r = read(t.path());
    assert_eq!((r.entries.len(), r.damaged), (200, 0));
}

#[test]
fn journal_one_record_is_removed_or_all_that_was_seen() {
    let t = tempdir().unwrap();
    for n in 1..=3 {
        append(t.path(), &sample(n, NOW), KEEP_DAYS, NOW).unwrap();
    }
    assert!(remove(t.path(), "id2").unwrap());
    assert!(!remove(t.path(), "id2").unwrap());
    assert_eq!(ids(&read(t.path())), ["id3", "id1"]);
    let seen = read(t.path()).seen;
    append(t.path(), &sample(4, NOW), KEEP_DAYS, NOW).unwrap();
    assert!(clear_seen(t.path(), &seen).unwrap());
    assert_eq!(ids(&read(t.path())), ["id4"]);
}

#[cfg(unix)]
#[test]
fn journal_only_the_user_can_read_it_and_no_link_is_followed() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let t = tempdir().unwrap();
    let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
    let cfg = t.path().join("cfg");
    append(&cfg, &sample(1, NOW), KEEP_DAYS, NOW).unwrap();
    assert_eq!(
        (mode(&record_file::folder(&cfg)), mode(&file(&cfg))),
        (0o700, 0o600)
    );
    let other = t.path().join("남의 것");
    fs::write(&other, "x").unwrap();
    fs::remove_file(file(&cfg)).unwrap();
    symlink(&other, file(&cfg)).unwrap();
    assert!(append(&cfg, &sample(2, NOW), KEEP_DAYS, NOW).is_err());
    assert_eq!(fs::read_to_string(&other).unwrap(), "x");
}

#[test]
fn journal_root_does_not_write_in_another_users_folder() {
    // (the pure form; the write path asks it: `record_file::append`)
    assert!(!record_file::may_record(0, [(0, 0o40755), (501, 0o40700)]));
    assert!(record_file::may_record(501, [(501, 0o40700)]));
}

#[test]
fn journal_the_writer_looks_at_the_files_and_drops_what_did_nothing() {
    let t = tempdir().unwrap();
    let file_at = t.path().join("a b.txt");
    fs::write(&file_at, "12345").unwrap();
    let dir_at = t.path().join("d");
    fs::create_dir(&dir_at).unwrap();
    let mut draft = Draft {
        entry: sample(1, NOW),
        look: Vec::new(),
    };
    draft.entry.items.clear();
    draft.add(Item::new("a b.txt", None), Look::At(file_at.clone()));
    draft.add(Item::new("d", None), Look::At(dir_at));
    draft.add(Item::new("gone", None), Look::Gone(t.path().join("gone")));
    draft.add(Item::new("stays", None), Look::Gone(file_at.clone()));
    let e = draft.finish(&AtomicBool::new(false)).unwrap();
    assert_eq!(e.items[0].size, Some(5));
    assert!(e.items[0].ino.is_some() && e.items[0].dev.is_some());
    assert!(e.items[0].mtime.is_some());
    assert_eq!(e.items[1].size, None);
    assert!(e.items[2].ok() && !e.items[3].ok());

    let mut draft = Draft {
        entry: sample(2, NOW),
        look: Vec::new(),
    };
    draft.entry.items.clear();
    draft.add(Item::new("stays", None), Look::Gone(file_at));
    assert_eq!(draft.finish(&AtomicBool::new(false)), None);

    let mut w = Writer::default();
    let mut draft = Draft {
        entry: Entry::new(Op::Mkdir),
        look: Vec::new(),
    };
    draft.add(Item::new("d", None), Look::No);
    w.record(t.path(), draft, KEEP_DAYS);
    assert!(w.flush(Duration::from_secs(600)));
    let real_now = crate::clock::unix_secs(SystemTime::now());
    assert_eq!(read_report(t.path(), KEEP_DAYS, real_now).entries.len(), 1);
}

#[test]
fn journal_a_file_keeps_no_folder_counts() {
    let t = tempfile::tempdir().unwrap();
    let file = t.path().join("한 it's.txt");
    std::fs::write(&file, "abc").unwrap();
    let mut item = Item::new("한 it's.txt", None);
    (item.files, item.bytes) = (Some(1), Some(3));
    look_at(&mut item, &file);
    assert_eq!((item.files, item.bytes, item.size), (None, None, Some(3)));
    let mut folder = Item::new("d", None);
    (folder.files, folder.bytes) = (Some(1), Some(3));
    look_at(&mut folder, t.path());
    assert_eq!((folder.files, folder.bytes), (Some(1), Some(3)));
}

#[test]
fn journal_a_first_line_without_a_time_does_not_stop_the_age_cut() {
    let t = tempdir().unwrap();
    fs::create_dir(record_file::folder(t.path())).unwrap();
    let old = line(&sample(1, NOW - 40 * DAY));
    fs::write(file(t.path()), format!("{{\"op\":\"later\"}}\n{old}")).unwrap();
    append(t.path(), &sample(2, NOW), KEEP_DAYS, NOW).unwrap();
    let text = fs::read_to_string(file(t.path())).unwrap();
    assert!(!text.contains("id1") && text.contains("id2"), "{text}");
}

#[test]
fn journal_clearing_keeps_the_ops_it_does_not_know() {
    let t = tempdir().unwrap();
    append(t.path(), &sample(1, NOW - 9), KEEP_DAYS, NOW).unwrap();
    let mut text = fs::read_to_string(file(t.path())).unwrap();
    text.push_str("{\"op\":\"later\",\"undoes\":\"id1\"}\nbroken\n");
    fs::write(file(t.path()), text).unwrap();
    let seen = read(t.path()).seen;
    assert!(clear_seen(t.path(), &seen).unwrap());
    let left = fs::read_to_string(file(t.path())).unwrap();
    assert_eq!(left, "{\"op\":\"later\",\"undoes\":\"id1\"}\n");
}

#[cfg(unix)]
#[test]
fn journal_a_linked_log_folder_is_not_followed() {
    let t = tempdir().unwrap();
    let elsewhere = tempdir().unwrap();
    std::os::unix::fs::symlink(elsewhere.path(), record_file::folder(t.path())).unwrap();
    assert!(append(t.path(), &sample(1, NOW), KEEP_DAYS, NOW).is_err());
    assert_eq!(fs::read_dir(elsewhere.path()).unwrap().count(), 0);
}

#[cfg(unix)]
#[test]
fn journal_a_trimmed_file_is_still_the_users_alone() {
    use std::os::unix::fs::PermissionsExt;
    let t = tempdir().unwrap();
    fs::create_dir(record_file::folder(t.path())).unwrap();
    fs::write(file(t.path()), line(&sample(1, NOW - 40 * DAY))).unwrap();
    fs::set_permissions(file(t.path()), fs::Permissions::from_mode(0o644)).unwrap();
    append(t.path(), &sample(2, NOW), KEEP_DAYS, NOW).unwrap();
    assert!(!fs::read_to_string(file(t.path())).unwrap().contains("id1"));
    let mode = fs::metadata(file(t.path())).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
}

#[test]
fn journal_removing_one_keeps_what_is_written_meanwhile() {
    let t = tempdir().unwrap();
    append(t.path(), &sample(0, NOW), KEEP_DAYS, NOW).unwrap();
    let dir = t.path().to_path_buf();
    let writer = std::thread::spawn(move || {
        for n in 1..=50 {
            append(&dir, &sample(n, NOW), KEEP_DAYS, NOW).unwrap();
        }
    });
    while !remove(t.path(), "id0").unwrap() {}
    writer.join().unwrap();
    let report = read(t.path());
    assert_eq!((report.entries.len(), report.damaged), (50, 0));
}

// ---- HDIR-569: undo lines ----

fn moved_record(names: &[&str]) -> Entry {
    let mut e = Entry::new(Op::Move);
    e.src = Some(Place::new(None, Path::new("/from")));
    e.dst = Some(Place::new(None, Path::new("/to")));
    e.items = names.iter().map(|n| Item::new(n, None)).collect();
    e
}

fn undo_item(path: &str, result: &str) -> UndoItem {
    UndoItem {
        path: Stored::of(path),
        result: result.to_string(),
        reason: None,
        at: None,
    }
}

fn read_now(dir: &Path) -> Report {
    read_report(dir, 30, crate::clock::unix_secs(SystemTime::now()))
}

fn add(dir: &Path, e: &Entry) {
    append(dir, e, 30, crate::clock::unix_secs(SystemTime::now())).unwrap();
}

fn add_undo(dir: &Path, l: &UndoLine) {
    append_undo(dir, l, 30, crate::clock::unix_secs(SystemTime::now())).unwrap();
}

#[test]
fn journal_the_places_of_an_item_before_and_after() {
    let mut e = moved_record(&["a b"]);
    assert_eq!(e.original(&e.items[0]), Path::new("/from").join("a b"));
    assert_eq!(e.current(&e.items[0]), Some(Path::new("/to").join("a b")));
    e.op = Op::Rename;
    e.dst = None;
    e.items[0].to = Some(Stored::of("새 '이름'"));
    assert_eq!(
        e.current(&e.items[0]),
        Some(Path::new("/from").join("새 '이름'"))
    );
    e.op = Op::Mkdir;
    e.src = None;
    e.dst = Some(Place::new(None, Path::new("/to")));
    assert_eq!(e.original(&e.items[0]), Path::new("/to").join("a b"));
    assert_eq!(e.current(&e.items[0]), Some(Path::new("/to").join("a b")));
}

#[test]
fn journal_undo_lines_join_their_record_and_leave_its_line_alone() {
    let dir = tempfile::tempdir().unwrap();
    let e = moved_record(&["a", "b"]);
    add(dir.path(), &e);
    let before = std::fs::read(file(dir.path())).unwrap();
    add_undo(
        dir.path(),
        &UndoLine::new(&e.id, vec![undo_item("/from/a", OK)], false),
    );
    let after = std::fs::read(file(dir.path())).unwrap();
    assert!(after.starts_with(&before) && after.len() > before.len());
    let got = read_now(dir.path());
    assert_eq!((got.entries.len(), got.damaged), (1, 0));
    let got = &got.entries[0];
    assert_eq!(got.item_back(&got.items[0]), Back::Yes);
    assert_eq!(got.item_back(&got.items[1]), Back::No);
    assert_eq!(got.back(), Back::Partly);
    // a second line for the same record adds to it
    add_undo(
        dir.path(),
        &UndoLine::new(&e.id, vec![undo_item("/from/b", OK)], false),
    );
    assert_eq!(read_now(dir.path()).entries[0].back(), Back::Yes);
}

#[test]
fn journal_undo_lines_that_failed_or_name_nothing_known_count_for_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let e = moved_record(&["a"]);
    add(dir.path(), &e);
    add_undo(
        dir.path(),
        &UndoLine::new(&e.id, vec![undo_item("/from/a", FAILED)], false),
    );
    add_undo(dir.path(), &UndoLine::new("gone", Vec::new(), true));
    let got = read_now(dir.path());
    assert_eq!((got.entries.len(), got.damaged), (1, 0));
    assert_eq!(got.entries[0].back(), Back::No);
}

#[test]
fn journal_a_merged_folder_is_back_when_all_is_and_partly_when_some_of_it_is() {
    let mut e = moved_record(&["d"]);
    e.items[0].merged = true;
    e.undone.add(Path::new("/from/d/x").to_path_buf());
    assert_eq!(e.item_back(&e.items[0]), Back::Partly);
    e.undone.all = true;
    assert_eq!(e.item_back(&e.items[0]), Back::Yes);
    assert_eq!(e.back(), Back::Yes);
    // what did nothing is not waited for
    e.undone = Undone::default();
    e.items.push(Item::new("bad", Some("no")));
    e.undone.add(Path::new("/from/d").to_path_buf());
    assert_eq!(e.back(), Back::Yes);
    // (the rest are not named: not surely all)
    e.items_truncated = 3;
    assert_eq!(e.back(), Back::Partly);
}

#[test]
fn journal_removing_a_record_takes_its_undo_lines_and_clear_takes_all() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (moved_record(&["a"]), moved_record(&["b"]));
    add(dir.path(), &a);
    add(dir.path(), &b);
    add_undo(dir.path(), &UndoLine::new(&a.id, Vec::new(), true));
    add_undo(dir.path(), &UndoLine::new(&a.id, Vec::new(), true));
    assert!(remove(dir.path(), &a.id).unwrap());
    let text = std::fs::read_to_string(file(dir.path())).unwrap();
    assert!(!text.contains(&a.id) && text.contains(&b.id), "{text}");
    add_undo(dir.path(), &UndoLine::new(&b.id, Vec::new(), true));
    let seen = read_now(dir.path()).seen;
    assert!(clear_seen(dir.path(), &seen).unwrap());
    assert_eq!(std::fs::read_to_string(file(dir.path())).unwrap(), "");
}

/// A retry of Ctrl+Z is whole for what it had, not for what was left alone
/// before it: only a merged folder, whose files the line cannot name, goes by
/// `all`.
#[test]
fn journal_all_of_a_line_does_not_speak_for_an_item_it_does_not_name() {
    let mut e = moved_record(&["a", "b"]);
    e.undone.all = true;
    e.undone.add(Path::new("/from/b").to_path_buf());
    assert_eq!(e.item_back(&e.items[0]), Back::No);
    assert_eq!(e.back(), Back::Partly);
}

#[test]
fn journal_an_undo_line_of_another_shape_is_passed_over_and_kept() {
    let dir = tempfile::tempdir().unwrap();
    add(dir.path(), &moved_record(&["a"]));
    let path = file(dir.path());
    let mut text = std::fs::read_to_string(&path).unwrap();
    let odd = "{\"op\":\"undo\",\"undoes\":7}\n";
    text.push_str(odd);
    std::fs::write(&path, text).unwrap();
    let got = read_now(dir.path());
    assert_eq!((got.entries.len(), got.damaged), (1, 0));
    assert!(clear_seen(dir.path(), &got.seen).unwrap());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), odd);
}

#[test]
fn journal_a_line_without_a_sound_time_is_damaged_and_goes_with_the_next_cut() {
    let t = tempdir().unwrap();
    append(t.path(), &sample(1, NOW), KEEP_DAYS, NOW).unwrap();
    let mut odd = sample(2, NOW);
    odd.ts = "2026-12-31T21:00:00+09:00\u{1b}[2J".into();
    let mut text = fs::read_to_string(file(t.path())).unwrap();
    text.push_str(&line(&odd));
    fs::write(file(t.path()), &text).unwrap();
    let got = read(t.path());
    assert_eq!((got.entries.len(), got.damaged), (1, 1));
    let kept = trimmed(text.as_bytes(), 0, MAX_ENTRIES, TRIM_TO);
    assert_eq!(kept, line(&sample(1, NOW)).into_bytes());
}

#[test]
fn journal_the_done_ones_stay_beside_many_failures() {
    let mut e = sample(1, NOW);
    e.items = (0..MAX_ITEMS + 50)
        .map(|n| Item::new(format!("{n}"), (n >= 20).then_some("no")))
        .collect();
    e.cap();
    assert_eq!((e.items.len(), e.items_truncated), (MAX_ITEMS, 50));
    assert_eq!(e.items.iter().filter(|i| i.ok()).count(), 20);
    assert!(e.wrote() && e.failed_some());
}

/// As hdir ends the record matters more than what its files look like; what
/// decides whether something went is looked at all the same.
#[test]
fn journal_in_a_hurry_the_files_are_not_looked_at() {
    let t = tempdir().unwrap();
    let there = t.path().join("there");
    fs::write(&there, "x").unwrap();
    let mut draft = Draft {
        entry: Entry::new(Op::Copy),
        look: Vec::new(),
    };
    draft.add(Item::new("there", None), Look::At(there.clone()));
    draft.add(Item::new("there", None), Look::Gone(there));
    let e = draft.finish(&AtomicBool::new(true)).unwrap();
    assert_eq!((e.items[0].size, e.items[0].ino), (None, None));
    assert!(e.items[0].ok() && !e.items[1].ok());
}

#[test]
fn journal_the_end_of_hdir_hurries_the_writer() {
    let cfg = tempdir().unwrap();
    let record = |w: &mut Writer| {
        let there = cfg.path().join("there");
        fs::write(&there, "x").unwrap();
        let mut draft = Draft {
            entry: Entry::new(Op::Copy),
            look: Vec::new(),
        };
        draft.add(Item::new("there", None), Look::At(there));
        w.record(cfg.path(), draft, KEEP_DAYS);
    };
    const LONG: Duration = Duration::from_secs(600);
    let size = || {
        let now = crate::clock::unix_secs(SystemTime::now());
        read_report(cfg.path(), KEEP_DAYS, now).entries[0].items[0].size
    };
    let mut w = Writer::default();
    record(&mut w);
    assert!(w.flush_last(LONG));
    assert_eq!(size(), Some(1));
    // half of the time is over and something still waits
    w.pending.fetch_add(1, Ordering::SeqCst);
    assert!(!w.flush_last(Duration::from_millis(20)));
    w.pending.fetch_sub(1, Ordering::SeqCst);
    record(&mut w);
    assert!(w.flush(LONG));
    assert_eq!(size(), None);
}

/// A line without a sound time goes with the next cut: an undo line has one,
/// else its record could be undone again.
#[test]
fn journal_an_undo_line_stays_when_the_file_is_cut_back() {
    let t = tempdir().unwrap();
    let e = moved_record(&["a"]);
    add(t.path(), &e);
    add_undo(t.path(), &UndoLine::new(&e.id, Vec::new(), true));
    let text = fs::read(file(t.path())).unwrap();
    assert_eq!(trimmed(&text, 0, MAX_ENTRIES, TRIM_TO), text);
}

/// The lines are joined whatever their order, and both go with a clear.
#[test]
fn journal_clear_takes_an_undo_line_that_stands_before_its_record() {
    let t = tempdir().unwrap();
    let e = moved_record(&["a"]);
    add_undo(
        t.path(),
        &UndoLine::new(&e.id, vec![undo_item("/from/a", OK)], false),
    );
    add(t.path(), &e);
    let got = read_now(t.path());
    assert_eq!(got.entries[0].back(), Back::Yes);
    assert!(clear_seen(t.path(), &got.seen).unwrap());
    assert_eq!(fs::read_to_string(file(t.path())).unwrap(), "");
}

/// An undo that left an item under another name says where it is.
#[test]
fn journal_an_undo_line_says_where_an_item_was_left() {
    let t = tempdir().unwrap();
    let mut e = moved_record(&["a"]);
    e.op = Op::Rename;
    e.dst = None;
    e.items[0].to = Some(Stored::of("b"));
    add(t.path(), &e);
    let mut item = undo_item("/from/a", FAILED);
    item.at = Some(Stored::of("/from/.hdir-tmp-1-0-a"));
    add_undo(t.path(), &UndoLine::new(&e.id, vec![item], false));
    let got = &read_now(t.path()).entries[0];
    assert_eq!(
        got.current(&got.items[0]),
        Some(Path::new("/from/.hdir-tmp-1-0-a").to_path_buf())
    );
    assert_eq!(got.back(), Back::No);
}
