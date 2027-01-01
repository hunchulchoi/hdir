//! HDIR-568: what is recorded from the real operations, and the journal's
//! window. Only temporary folders are read or written.

use super::perm_delete::{later, use_fake_time};
use super::*;
use crate::journal::{self, Entry, Op};
use crate::toolwin::Kind;

const LONG: Duration = Duration::from_secs(600);

struct Env {
    src: TempDir,
    dst: TempDir,
    cfg: TempDir,
    app: App,
    fake: Fake,
}

/// Left: `a b.txt`, `한's.txt`, `폴더/inner.txt`; right: an empty folder.
fn env() -> Env {
    let src = tempfile::tempdir().unwrap();
    fs::write(src.path().join("a b.txt"), "12345").unwrap();
    fs::write(src.path().join("한's.txt"), "x").unwrap();
    fs::create_dir(src.path().join("폴더")).unwrap();
    fs::write(src.path().join("폴더/inner.txt"), "abc").unwrap();
    let dst = tempfile::tempdir().unwrap();
    let cfg = tempfile::tempdir().unwrap();
    let fake: Fake = Arc::new(FakeTrash::new());
    let mut app = App::with_trash(
        src.path().to_path_buf(),
        dst.path().to_path_buf(),
        fake.clone(),
    );
    app.config_dir = Some(cfg.path().to_path_buf());
    Env {
        src,
        dst,
        cfg,
        app,
        fake,
    }
}

/// Wait for what runs, then for the journal; its records, the newest first.
fn recorded(e: &mut Env) -> Vec<Entry> {
    wait_idle(&mut e.app);
    assert!(e.app.flush_journal(LONG));
    let now = crate::clock::unix_secs(std::time::SystemTime::now());
    journal::read_report(e.cfg.path(), 30, now).entries
}

fn one(e: &mut Env) -> Entry {
    let mut got = recorded(e);
    assert_eq!(got.len(), 1, "{got:#?}");
    got.remove(0)
}

fn select(app: &mut App, names: &[&str]) {
    for n in names {
        cursor_to(app, n);
        press(app, KeyCode::Char(' '));
    }
}

fn names(e: &Entry) -> Vec<String> {
    let mut names: Vec<String> = e.items.iter().map(|i| i.name.shown()).collect();
    names.sort();
    names
}

fn dir_of(place: &Option<journal::Place>) -> std::path::PathBuf {
    place.as_ref().expect("a place").dir.os().into()
}

fn same_dir(a: &Path, b: &Path) -> bool {
    fs::canonicalize(a).unwrap() == fs::canonicalize(b).unwrap()
}

#[test]
fn journal_a_copy_is_recorded_once_with_its_items() {
    let mut e = env();
    select(&mut e.app, &["a b.txt", "한's.txt"]);
    press(&mut e.app, KeyCode::F(5));
    press(&mut e.app, KeyCode::Enter);
    let got = one(&mut e);
    assert_eq!(got.op, Op::Copy);
    assert_eq!(names(&got), ["a b.txt", "한's.txt"]);
    assert!(got.items.iter().all(|i| i.ok() && i.ino.is_some()));
    assert!(got.items.iter().any(|i| i.size == Some(5)));
    assert!(same_dir(&dir_of(&got.src), e.src.path()));
    assert!(same_dir(&dir_of(&got.dst), e.dst.path()));
    assert_eq!(got.src.as_ref().unwrap().kind, "local");
    assert_eq!(got.undo_id, None);
}

#[test]
fn journal_a_copied_folder_has_the_counts_of_the_copy() {
    let mut e = env();
    cursor_to(&mut e.app, "폴더");
    press(&mut e.app, KeyCode::F(5));
    press(&mut e.app, KeyCode::Enter);
    let got = one(&mut e);
    assert_eq!(names(&got), ["폴더"], "not what is inside it");
    assert_eq!((got.items[0].files, got.items[0].bytes), (Some(1), Some(3)));
}

#[test]
fn journal_a_move_is_recorded_once_and_matches_its_undo() {
    let mut e = env();
    cursor_to(&mut e.app, "a b.txt");
    press(&mut e.app, KeyCode::F(6));
    press(&mut e.app, KeyCode::Enter);
    let got = one(&mut e);
    assert_eq!(got.op, Op::Move);
    assert_eq!(names(&got), ["a b.txt"]);
    assert_eq!(e.app.undo.len(), 1);
    assert_eq!(e.app.undo.last_id(), Some(got.id.as_str()));
    assert_eq!(got.undo_id.as_deref(), Some(got.id.as_str()));
}

#[test]
fn journal_a_trash_has_the_trash_entry_and_what_the_file_was() {
    let mut e = env();
    select(&mut e.app, &["a b.txt", "한's.txt"]);
    press(&mut e.app, KeyCode::F(8));
    press(&mut e.app, KeyCode::Enter);
    let got = one(&mut e);
    assert_eq!(got.op, Op::Trash);
    assert_eq!(names(&got), ["a b.txt", "한's.txt"]);
    assert!(got.dst.is_none());
    let a = got
        .items
        .iter()
        .find(|i| i.name.shown() == "a b.txt")
        .unwrap();
    assert!(a.trash_id.is_some() && a.trashed_at.is_some(), "{a:?}");
    assert_eq!(a.size, Some(5));
    assert!(a.ino.is_some() && a.mtime.is_some());
    assert_eq!(e.app.undo.last_id(), Some(got.id.as_str()));
    assert!(!e.fake.trashed.lock().unwrap().is_empty());
}

#[test]
fn journal_a_rename_has_both_names() {
    let mut e = env();
    cursor_to(&mut e.app, "a b.txt");
    e.app.panel_action(Action::Rename);
    for _ in 0..20 {
        press(&mut e.app, KeyCode::Delete);
        press(&mut e.app, KeyCode::Backspace);
    }
    type_str(&mut e.app, "새 '이름'.txt");
    press(&mut e.app, KeyCode::Enter);
    let got = one(&mut e);
    assert_eq!(got.op, Op::Rename);
    assert_eq!(got.items[0].name.shown(), "a b.txt");
    assert_eq!(got.items[0].to.as_ref().unwrap().shown(), "새 '이름'.txt");
    assert_eq!(got.items[0].size, Some(5));
    assert!(same_dir(&dir_of(&got.src), e.src.path()));
    assert_eq!(e.app.undo.last_id(), Some(got.id.as_str()));
}

#[test]
fn journal_a_batch_rename_is_one_record() {
    let mut e = env();
    select(&mut e.app, &["a b.txt", "한's.txt"]);
    press_mods(&mut e.app, KeyCode::Char('r'), KeyModifiers::CONTROL);
    press_mods(&mut e.app, KeyCode::Char('u'), KeyModifiers::CONTROL);
    type_str(&mut e.app, "n[N].[E]");
    press(&mut e.app, KeyCode::Enter);
    let got = one(&mut e);
    assert_eq!(got.op, Op::BatchRename);
    assert_eq!(names(&got), ["a b.txt", "한's.txt"]);
    let mut to: Vec<String> = got
        .items
        .iter()
        .map(|i| i.to.as_ref().unwrap().shown())
        .collect();
    to.sort();
    assert_eq!(to, ["na b.txt", "n한's.txt"]);
    assert_eq!(e.app.undo.last_id(), Some(got.id.as_str()));
}

#[test]
fn journal_a_new_folder_and_a_new_file() {
    let mut e = env();
    press(&mut e.app, KeyCode::F(7));
    type_str(&mut e.app, "새 폴더");
    press(&mut e.app, KeyCode::Enter);
    wait_idle(&mut e.app);
    e.app.panel_action(Action::NewFile);
    type_str(&mut e.app, "it's new");
    press(&mut e.app, KeyCode::Enter);
    let got = recorded(&mut e);
    let ops: Vec<Op> = got.iter().map(|g| g.op).collect();
    assert_eq!(ops, [Op::NewFile, Op::Mkdir]);
    assert_eq!(got[0].items[0].name.shown(), "it's new");
    assert_eq!(got[1].items[0].name.shown(), "새 폴더");
    assert!(same_dir(&dir_of(&got[1].dst), e.src.path()));
    assert_eq!(e.app.undo.last_id(), Some(got[0].id.as_str()));
}

#[test]
fn journal_a_permanent_delete_cannot_be_undone() {
    let mut e = env();
    let home = tempfile::tempdir().unwrap();
    e.app.home_dir = Some(home.path().to_path_buf());
    cursor_to(&mut e.app, "a b.txt");
    press_mods(&mut e.app, KeyCode::F(8), KeyModifiers::SHIFT);
    press(&mut e.app, KeyCode::Char('y'));
    use_fake_time(&mut e.app);
    let start = Instant::now();
    while e.app.dialog.is_some() && !e.app.perm_ready() {
        assert!(start.elapsed() < Duration::from_secs(30), "records");
        e.app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
    later(1000);
    press(&mut e.app, KeyCode::Enter);
    let got = one(&mut e);
    assert_eq!(got.op, Op::Delete);
    assert_eq!(names(&got), ["a b.txt"]);
    assert!(!e.src.path().join("a b.txt").exists());
}

#[test]
fn journal_sudo_delete_records_what_is_gone() {
    let mut e = env();
    let gone = e.src.path().join("이미 없음");
    let stays = e.src.path().join("a b.txt");
    e.app.sudo_deleting = vec![gone, stays];
    assert!(e.app.sudo_delete_ran(2, 0));
    let got = one(&mut e);
    assert_eq!(got.op, Op::Delete);
    assert!(got.items[0].ok() && !got.items[1].ok());
}

#[cfg(unix)]
#[test]
fn journal_a_partial_failure_is_in_both_records() {
    use std::os::unix::fs::PermissionsExt;
    let mut e = env();
    let locked = e.src.path().join("한's.txt");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    // (root reads it all the same)
    if fs::read(&locked).is_ok() {
        return;
    }
    select(&mut e.app, &["a b.txt", "한's.txt"]);
    press(&mut e.app, KeyCode::F(5));
    press(&mut e.app, KeyCode::Enter);
    let got = one(&mut e);
    assert!(got.failed_some());
    let bad = got.items.iter().find(|i| !i.ok()).unwrap();
    assert_eq!(bad.name.shown(), "한's.txt");
    assert!(bad.reason.is_some());
    assert!(e.app.flush_failure_log(LONG));
    assert_eq!(crate::failure_log::read(e.cfg.path()).len(), 1);
}

#[test]
fn journal_what_failed_as_a_whole_is_in_the_failure_log_alone() {
    let mut e = env();
    cursor_to(&mut e.app, "a b.txt");
    press(&mut e.app, KeyCode::F(5));
    if let Some((Dialog::Input { value, cursor, .. }, _)) = e.app.dialog.as_mut() {
        *value = "no-such-folder".to_string();
        *cursor = value.chars().count();
    }
    press(&mut e.app, KeyCode::Enter);
    assert_eq!(recorded(&mut e), []);
    assert!(e.app.flush_failure_log(LONG));
    assert_eq!(crate::failure_log::read(e.cfg.path()).len(), 1);
}

#[test]
fn journal_off_writes_nothing() {
    let mut e = env();
    e.app.settings.journal = false;
    cursor_to(&mut e.app, "a b.txt");
    press(&mut e.app, KeyCode::F(5));
    press(&mut e.app, KeyCode::Enter);
    wait_idle(&mut e.app);
    press(&mut e.app, KeyCode::F(7));
    type_str(&mut e.app, "d");
    press(&mut e.app, KeyCode::Enter);
    assert_eq!(recorded(&mut e), []);
    assert!(!journal::file(e.cfg.path()).exists());
}

#[test]
fn journal_off_still_shows_what_is_there() {
    let mut e = env();
    moved(&mut e);
    assert_eq!(recorded(&mut e).len(), 1);
    e.app.settings.journal = false;
    press(&mut e.app, KeyCode::F(7));
    type_str(&mut e.app, "d");
    press(&mut e.app, KeyCode::Enter);
    assert_eq!(recorded(&mut e).len(), 1);
    open_window(&mut e);
    let text = screen(&mut e, 120, 30);
    assert!(text.contains("오늘 1건") && text.contains("이동"), "{text}");
}

#[test]
fn journal_ctrl_z_marks_its_record_and_leaves_the_line_alone() {
    let mut e = env();
    cursor_to(&mut e.app, "한's.txt");
    press(&mut e.app, KeyCode::F(8));
    press(&mut e.app, KeyCode::Enter);
    wait_idle(&mut e.app);
    moved(&mut e);
    press(&mut e.app, KeyCode::F(7));
    type_str(&mut e.app, "새 폴더");
    press(&mut e.app, KeyCode::Enter);
    wait_idle(&mut e.app);
    settle(&mut e.app);
    cursor_to(&mut e.app, "폴더");
    e.app.panel_action(Action::Rename);
    type_str(&mut e.app, "2");
    press(&mut e.app, KeyCode::Enter);
    wait_idle(&mut e.app);
    let before = recorded(&mut e);
    assert_eq!(before.len(), 4, "{before:#?}");
    for left in (0..4).rev() {
        press_mods(&mut e.app, KeyCode::Char('z'), KeyModifiers::CONTROL);
        wait_idle(&mut e.app);
        settle(&mut e.app);
        assert_eq!(e.app.undo.len(), left, "{:?}", e.app.status);
    }
    assert!(e.src.path().join("a b.txt").exists(), "moved back");
    assert!(e.src.path().join("폴더").exists(), "named back");
    // no new record, the lines as they were, each marked undone
    let mut after = recorded(&mut e);
    for got in &mut after {
        assert_eq!(got.back(), crate::journal::Back::Yes, "{got:?}");
        got.undone = Default::default();
    }
    assert_eq!(after, before);
}

#[test]
fn journal_a_job_that_ends_as_hdir_quits_is_recorded() {
    let mut e = env();
    cursor_to(&mut e.app, "a b.txt");
    press(&mut e.app, KeyCode::F(5));
    press(&mut e.app, KeyCode::Enter);
    let start = Instant::now();
    while !e.app.job.as_ref().is_some_and(|j| j.handle.is_finished()) {
        assert!(start.elapsed() < Duration::from_secs(30));
        std::thread::sleep(Duration::from_millis(2));
    }
    e.app.terminate();
    e.app.quit_jobs(LONG, &mut Vec::new());
    assert!(e.app.flush_journal(LONG));
    let now = crate::clock::unix_secs(std::time::SystemTime::now());
    let got = journal::read_report(e.cfg.path(), 30, now).entries;
    assert_eq!(got.len(), 1, "{got:?}");
}

#[test]
fn journal_what_an_undo_puts_back_to_retry_keeps_its_id() {
    let mut stack = crate::undo::UndoStack::default();
    let op = crate::undo::UndoOp::Mkdir { path: "/a".into() };
    stack.push_with_id(op.clone(), Some("j1".into()));
    stack.push(op.clone());
    assert_eq!(stack.last_id(), None);
    stack.pop();
    let (_, id) = stack.pop_with_id().unwrap();
    assert_eq!(id.as_deref(), Some("j1"));
    let mut newer = crate::undo::UndoStack::default();
    newer.push_with_id(op, Some("j2".into()));
    stack.extend(newer);
    assert_eq!(stack.last_id(), Some("j2"));
}

// ---- the window ----

fn open_window(e: &mut Env) {
    e.app.panel_action(Action::Journal);
    let start = Instant::now();
    while e.app.journal_win.as_ref().is_some_and(|p| p.loading()) {
        assert!(start.elapsed() < Duration::from_secs(30), "read");
        e.app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
    e.app.tick();
}

fn screen(e: &mut Env, w: u16, h: u16) -> String {
    draw_text(&mut e.app, w, h)
}

fn moved(e: &mut Env) {
    cursor_to(&mut e.app, "a b.txt");
    press(&mut e.app, KeyCode::F(6));
    press(&mut e.app, KeyCode::Enter);
    wait_idle(&mut e.app);
    settle(&mut e.app);
}

#[test]
fn journal_the_window_lists_what_was_done_and_o_goes_there() {
    let mut e = env();
    moved(&mut e);
    open_window(&mut e);
    assert_eq!(e.app.tool_window(), Some(Kind::Journal));
    let text = screen(&mut e, 120, 30);
    assert!(
        text.contains("작업 저널") && text.contains("이동"),
        "{text}"
    );
    assert!(text.contains("오늘 1건"), "{text}");
    press(&mut e.app, KeyCode::Char('o'));
    assert!(e.app.journal_win.is_none());
    wait_idle(&mut e.app);
    settle(&mut e.app);
    assert!(same_dir(&e.app.active_panel().cwd, e.dst.path()));
    assert_eq!(name_at(&e.app, e.app.active), "a b.txt");
}

#[test]
fn journal_o_on_an_item_that_is_gone_says_so() {
    let mut e = env();
    moved(&mut e);
    fs::remove_file(e.dst.path().join("a b.txt")).unwrap();
    open_window(&mut e);
    press(&mut e.app, KeyCode::Char('o'));
    wait_idle(&mut e.app);
    settle(&mut e.app);
    let said = e.app.status.clone().unwrap_or_default();
    assert!(said.contains("a b.txt"), "{said}");
    assert!(same_dir(&e.app.active_panel().cwd, e.dst.path()));
}

#[test]
fn journal_d_and_c_ask_first_and_touch_no_file() {
    let mut e = env();
    use_fake_time(&mut e.app);
    moved(&mut e);
    for key in ['d', 'c'] {
        press(&mut e.app, KeyCode::F(7));
        type_str(&mut e.app, &format!("새{key}"));
        press(&mut e.app, KeyCode::Enter);
        wait_idle(&mut e.app);
    }
    open_window(&mut e);
    let before = recorded(&mut e).len();
    for (key, left) in [('d', before - 1), ('c', 0)] {
        later(1000);
        press(&mut e.app, KeyCode::Char(key));
        let shown = screen(&mut e, 100, 30);
        assert!(shown.contains("파일은 건드리지 않음"), "{shown}");
        // a bare Enter cancels
        later(1000);
        e.app.palette_guard_until = None;
        press(&mut e.app, KeyCode::Enter);
        assert!(e.app.dialog.is_none());
        press(&mut e.app, KeyCode::Char(key));
        later(1000);
        e.app.palette_guard_until = None;
        press(&mut e.app, KeyCode::Char('y'));
        later(1000);
        press(&mut e.app, KeyCode::Enter);
        let start = Instant::now();
        while e.app.journal_win.as_ref().is_some_and(|p| p.loading()) {
            assert!(start.elapsed() < Duration::from_secs(30));
            e.app.tick();
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(recorded(&mut e).len(), left, "{key}");
    }
    assert!(e.dst.path().join("a b.txt").exists());
}

#[test]
fn journal_the_jamo_of_its_leader_key_runs_nothing_and_says_korean_is_on() {
    let mut e = env();
    use_fake_time(&mut e.app);
    // (ㅓ is what a Korean keyboard gives for J, with Shift or without)
    for mods in [KeyModifiers::NONE, KeyModifiers::SHIFT] {
        press(&mut e.app, KeyCode::Char('\\'));
        press(&mut e.app, KeyCode::Char('x'));
        press_mods(&mut e.app, KeyCode::Char('ㅓ'), mods);
        assert!(e.app.hangul_notice.is_some(), "{mods:?}");
        assert_eq!(e.app.tool_window(), None, "{mods:?}");
        assert!(e.app.cleanup.is_none(), "{mods:?}");
        // the box goes, and the menu is still there for the Latin letter
        later(1000);
        press(&mut e.app, KeyCode::Esc);
        assert!(e.app.hangul_notice.is_none(), "{mods:?}");
        press(&mut e.app, KeyCode::Char('J'));
        assert_eq!(e.app.tool_window(), Some(Kind::Journal), "{mods:?}");
        press(&mut e.app, KeyCode::Esc);
        assert!(e.app.journal_win.is_none(), "{mods:?}");
    }
}

#[test]
fn journal_the_window_never_panics_in_a_small_screen() {
    let mut e = env();
    moved(&mut e);
    open_window(&mut e);
    for (w, h) in [
        (1, 1),
        (4, 3),
        (10, 5),
        (20, 6),
        (40, 8),
        (79, 24),
        (200, 60),
    ] {
        screen(&mut e, w, h);
        press(&mut e.app, KeyCode::Enter);
        screen(&mut e, w, h);
        press(&mut e.app, KeyCode::Esc);
    }
}

// ---- review: partly done, identity, reasons, undo ids ----

use crate::app::journal_glue::{LOOKS, Reasons, made_of};
use crate::journal::PARTIAL;

/// Answer the overwrite questions of the running job in turn.
fn answer(app: &mut App, keys: &str) {
    use_fake_time(app);
    for key in keys.chars() {
        let start = Instant::now();
        while !matches!(app.dialog, Some((_, PendingAction::Conflict))) {
            assert!(start.elapsed() < Duration::from_secs(30), "no question");
            app.tick();
            std::thread::sleep(Duration::from_millis(2));
        }
        later(1000);
        press(app, KeyCode::Char(key));
    }
}

/// `폴더` on both sides, the left one with `inner.txt` and `more.txt`.
fn two_folders(e: &Env) {
    fs::write(e.src.path().join("폴더/more.txt"), "m").unwrap();
    fs::create_dir(e.dst.path().join("폴더")).unwrap();
    fs::write(e.dst.path().join("폴더/inner.txt"), "theirs").unwrap();
}

#[test]
fn journal_a_partial_move_is_recorded_as_partial() {
    let mut e = env();
    two_folders(&e);
    cursor_to(&mut e.app, "폴더");
    press(&mut e.app, KeyCode::F(6));
    press(&mut e.app, KeyCode::Enter);
    answer(&mut e.app, "os");
    let got = one(&mut e);
    assert_eq!(got.op, Op::Move);
    let item = &got.items[0];
    assert_eq!(item.result, PARTIAL, "{item:?}");
    assert!(item.merged && item.ino.is_none(), "{item:?}");
    assert!(item.reason.is_some(), "{item:?}");
    assert_eq!(got.undo_id.as_deref(), Some(got.id.as_str()));
    assert_eq!(e.app.undo.last_id(), Some(got.id.as_str()));
}

#[cfg(unix)]
#[test]
fn journal_a_partial_copy_is_recorded_as_partial() {
    use std::os::unix::ffi::OsStrExt;
    let mut e = env();
    let pipe = e.src.path().join("폴더/pipe");
    let c = std::ffi::CString::new(pipe.as_os_str().as_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
    cursor_to(&mut e.app, "폴더");
    press(&mut e.app, KeyCode::F(5));
    press(&mut e.app, KeyCode::Enter);
    let got = one(&mut e);
    assert_eq!(got.items[0].result, PARTIAL, "{got:?}");
    assert!(!got.items[0].merged && !got.items[0].overwritten);
    let why = got.items[0].reason.as_deref().unwrap_or_default();
    assert!(why.contains("특수 파일"), "{why}");
    assert!(got.failed_some());
}

#[cfg(unix)]
#[test]
fn journal_a_partial_permanent_delete_is_recorded_as_partial() {
    use std::os::unix::fs::PermissionsExt;
    let mut e = env();
    let home = tempfile::tempdir().unwrap();
    e.app.home_dir = Some(home.path().to_path_buf());
    let locked = e.src.path().join("폴더/locked");
    fs::create_dir(&locked).unwrap();
    fs::write(locked.join("x"), "x").unwrap();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o500)).unwrap();
    // (root writes there all the same)
    if fs::write(locked.join("probe"), "").is_ok() {
        return;
    }
    // (the listing from before the folder changed is refused)
    e.app.reload_both();
    settle(&mut e.app);
    cursor_to(&mut e.app, "폴더");
    press_mods(&mut e.app, KeyCode::F(8), KeyModifiers::SHIFT);
    press(&mut e.app, KeyCode::Char('y'));
    use_fake_time(&mut e.app);
    let start = Instant::now();
    while e.app.dialog.is_some() && !e.app.perm_ready() {
        assert!(start.elapsed() < Duration::from_secs(30), "records");
        e.app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
    later(1000);
    press(&mut e.app, KeyCode::Enter);
    let got = recorded(&mut e);
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(locked.join("x").exists());
    assert_eq!(got.len(), 1, "{got:#?}");
    assert_eq!(got[0].items[0].result, PARTIAL, "{got:?}");
    assert_eq!(got[0].undo_id.as_deref(), Some(got[0].id.as_str()));
}

#[test]
fn journal_a_merge_is_marked_and_has_no_identity() {
    let mut e = env();
    fs::create_dir(e.dst.path().join("폴더")).unwrap();
    cursor_to(&mut e.app, "폴더");
    press(&mut e.app, KeyCode::F(5));
    press(&mut e.app, KeyCode::Enter);
    answer(&mut e.app, "o");
    let got = one(&mut e);
    let item = &got.items[0];
    assert!(item.ok() && item.merged && !item.overwritten, "{item:?}");
    assert_eq!((item.dev, item.ino, item.mtime), (None, None, None));
}

#[test]
fn journal_an_overwrite_is_marked() {
    let mut e = env();
    fs::write(e.dst.path().join("a b.txt"), "theirs").unwrap();
    select(&mut e.app, &["a b.txt", "한's.txt"]);
    press(&mut e.app, KeyCode::F(5));
    press(&mut e.app, KeyCode::Enter);
    answer(&mut e.app, "o");
    let got = one(&mut e);
    for item in &got.items {
        let replaced = item.name.shown() == "a b.txt";
        assert_eq!(
            (item.overwritten, item.merged),
            (replaced, false),
            "{item:?}"
        );
        assert!(item.ok() && item.ino.is_some(), "{item:?}");
    }
}

/// The end of a job from `e.src` to `e.dst` over `names`, without a worker.
fn end_of(
    e: &mut Env,
    kind: crate::job::JobKind,
    names: &[&str],
    report: &crate::fs_ops::OpReport,
) {
    let spec = crate::transfer::TransferSpec {
        kind,
        src: crate::transfer::Side::Local,
        src_dir: e.src.path().to_path_buf(),
        names: names.iter().map(Into::into).collect(),
        dst: crate::transfer::Side::Local,
        dest_dir: e.dst.path().to_path_buf(),
        trash: Arc::new(FakeTrash::new()),
        rsync: Default::default(),
    };
    let expect = Vec::new();
    e.app.journal_job = App::journal_plan(7, &What::Transfer { spec, expect });
    e.app.journal_job_end(7, report, (0, 0), true);
}

fn done(sources: &[std::path::PathBuf]) -> crate::fs_ops::OpReport {
    let mut report = crate::fs_ops::OpReport::failed("");
    report.outcome = OpOutcome::Done;
    report.done_sources = sources.to_vec();
    report
}

#[test]
fn journal_a_move_takes_identity_from_the_marks() {
    let mut e = env();
    let (from, to) = (e.src.path().join("m"), e.dst.path().join("m"));
    fs::write(&to, "abc").unwrap();
    let mut report = done(std::slice::from_ref(&from));
    report.marks.note(&to);
    report.moved = vec![(from, to.clone())];
    // changed before the record is written
    fs::write(&to, "something longer").unwrap();
    end_of(&mut e, crate::job::JobKind::Move, &["m"], &report);
    let got = one(&mut e);
    assert_eq!(got.items[0].size, Some(3), "{got:?}");
    assert!(got.items[0].ino.is_some() && got.items[0].mtime.is_some());
}

#[test]
fn journal_what_did_not_arrive_replaced_nothing() {
    let mut e = env();
    let (ok, lost) = (e.src.path().join("ok"), e.src.path().join("lost"));
    let half = e.src.path().join("half");
    let mut report = done(std::slice::from_ref(&ok));
    report.tops.replaced = vec![lost];
    report.tops.partly = vec![half];
    end_of(
        &mut e,
        crate::job::JobKind::Copy,
        &["ok", "lost", "half"],
        &report,
    );
    let got = one(&mut e);
    assert!(!got.items[1].overwritten, "{got:?}");
    assert_eq!(got.items[1].reason.as_deref(), Some("건너뜀"));
    assert_eq!(got.items[2].reason.as_deref(), Some("일부만 처리됨"));
}

#[test]
fn journal_a_reason_is_the_items_own() {
    let mut e = env();
    let mut report = done(&[e.src.path().join("ok")]);
    report.warnings = vec!["data.txt: 권한 없음".into()];
    end_of(
        &mut e,
        crate::job::JobKind::Copy,
        &["a", "data.txt", "ok"],
        &report,
    );
    let got = one(&mut e);
    let reason = |name: &str| {
        let item = got.items.iter().find(|i| i.name.shown() == name).unwrap();
        item.reason.clone().unwrap_or_default()
    };
    assert_eq!(reason("a"), "건너뜀");
    assert!(reason("data.txt").contains("권한"));
}

/// Where the rest of a source is that was being deleted on its server.
#[test]
fn journal_a_reason_keeps_the_place_that_it_names() {
    let mut report = done(&[]);
    for line in [
        "a: 취소함 · 남은 원본: /srv/.hdir-del.Q1/a",
        "a: 원본을 지우지 못함 (ssh: read: reset) · 원본이 격리 폴더에 남음: /srv/.hdir-del.Q1/a",
    ] {
        report.warnings = vec![line.into()];
        assert_eq!(Reasons::new(&report, []).of(0, Path::new("/srv/a")), line);
    }
    // a name with a `: ` in it, and a path in full at the end
    for (line, path) in [
        ("취소되어 원본을 지우지 않음: Re: a.txt", "/srv/Re: a.txt"),
        (
            "원본을 지우지 못함: Re: a.txt (ssh: reset)",
            "/srv/Re: a.txt",
        ),
        ("링크는 받지 않음: /srv/a", "/srv/a"),
    ] {
        report.warnings = vec![line.into()];
        assert_eq!(Reasons::new(&report, []).of(0, Path::new(path)), line);
    }
    // the line that is about just this name comes first
    for (other, own, path) in [
        (
            "지우지 않음: 보고서 (1)",
            "지우지 못함: 보고서",
            "/srv/보고서",
        ),
        ("지우지 않음: Re: a.txt", "지우지 못함: a.txt", "/srv/a.txt"),
        (
            "지우지 않음: Re: 보고서",
            "지우지 못함: 보고서 (busy)",
            "/srv/보고서",
        ),
    ] {
        report.warnings = vec![other.into(), own.into()];
        assert_eq!(Reasons::new(&report, []).of(0, Path::new(path)), own);
    }
}

#[test]
fn journal_reasons_are_found_in_one_pass() {
    const N: usize = 20_000;
    let mut report = done(&[]);
    report.warnings = (0..N).map(|i| format!("f{i}: no {i}")).collect();
    LOOKS.set(0);
    let reasons = Reasons::new(&report, []);
    for i in (0..N).rev() {
        let why = reasons.of(i, &Path::new("/s").join(format!("f{i}")));
        assert!(why.ends_with(&format!("no {i}")), "{i}: {why}");
        assert!(LOOKS.get() <= 3 * N, "{} looks", LOOKS.get());
    }
}

#[test]
fn journal_trash_entries_are_paired_in_one_pass() {
    const N: usize = 5_000;
    let path = |i: usize| std::path::PathBuf::from(format!("/s/f{i}"));
    let results: Vec<_> = (0..N).map(|i| (path(i), Ok(()))).collect();
    let made: Vec<_> = (0..N)
        .rev()
        .map(|i| crate::trash::TrashedItem {
            path: path(i),
            id: format!("t{i}").into(),
            time_deleted: 1,
        })
        .collect();
    LOOKS.set(0);
    let paired = made_of(&results, &made);
    assert!(LOOKS.get() <= 3 * N, "{} looks", LOOKS.get());
    for (i, m) in paired.iter().enumerate() {
        assert_eq!(m.unwrap().path, path(i));
    }
}

#[test]
fn journal_an_undo_id_is_only_there_with_an_undo() {
    // sudo, with a permanent delete on top already: nothing is pushed
    let mut e = env();
    e.app.undo.push(UndoOp::PermanentDelete {
        count: 1,
        partial: 0,
    });
    e.app.sudo_deleting = vec![e.src.path().join("gone")];
    assert!(e.app.sudo_delete_ran(1, 0));
    assert_eq!(one(&mut e).undo_id, None, "no push");
    // sudo that did not delete all: the writer may drop it
    let mut e = env();
    e.app.sudo_deleting = vec![e.src.path().join("gone"), e.src.path().join("a b.txt")];
    assert!(e.app.sudo_delete_ran(2, 3));
    assert_eq!(one(&mut e).undo_id, None, "not all");
    assert_eq!(e.app.undo.last_id(), None);
    // a batch rename that stopped: no undo op
    let mut e = env();
    let pair = |a: &str, b: &str| (e.src.path().join(a), e.src.path().join(b));
    let planned = [pair("x", "y"), pair("z", "w")];
    let failed = crate::rename::BatchError {
        message: "stopped".into(),
        cause: "stopped".into(),
        rolled_back: false,
        stranded: Vec::new(),
        moved: vec![planned[0].clone()],
    };
    e.app.journal_batch_failed(&failed, &planned);
    assert_eq!(one(&mut e).undo_id, None, "batch");
}

#[test]
fn journal_a_move_that_only_removes_a_folder_has_its_undo_id() {
    let mut e = env();
    fs::create_dir(e.src.path().join("빈")).unwrap();
    fs::create_dir(e.dst.path().join("빈")).unwrap();
    e.app.reload_both();
    settle(&mut e.app);
    cursor_to(&mut e.app, "빈");
    press(&mut e.app, KeyCode::F(6));
    press(&mut e.app, KeyCode::Enter);
    answer(&mut e.app, "o");
    let got = one(&mut e);
    assert_eq!(e.app.undo.len(), 1);
    assert_eq!(e.app.undo.last_id(), Some(got.id.as_str()));
    assert_eq!(got.undo_id.as_deref(), Some(got.id.as_str()));
}

#[test]
fn journal_a_retried_undo_keeps_its_id() {
    let mut e = env();
    select(&mut e.app, &["a b.txt", "한's.txt"]);
    press(&mut e.app, KeyCode::F(6));
    press(&mut e.app, KeyCode::Enter);
    let got = one(&mut e);
    // one of them can not go back
    fs::write(e.src.path().join("a b.txt"), "new").unwrap();
    press_mods(&mut e.app, KeyCode::Char('z'), KeyModifiers::CONTROL);
    wait_idle(&mut e.app);
    settle(&mut e.app);
    assert_eq!(e.app.undo.len(), 1, "{:?}", e.app.status);
    assert_eq!(e.app.undo.last_id(), Some(got.id.as_str()));
}

// ---- second review ----

#[test]
fn journal_a_file_left_under_a_temporary_name_is_partial_and_says_where() {
    // a and b change names by way of a third: the batch stopped half way
    let mut e = env();
    let at = |n: &str| e.src.path().join(n);
    let planned = [(at("a"), at("b")), (at("b"), at("a")), (at("c"), at("d"))];
    let failed = crate::rename::BatchError {
        message: "stopped".into(),
        cause: "stopped".into(),
        rolled_back: false,
        stranded: Vec::new(),
        moved: vec![(at("a"), at(".hdir-rename-a.tmp"))],
    };
    e.app.journal_batch_failed(&failed, &planned);
    let got = one(&mut e);
    let told: Vec<_> = (got.items.iter())
        .map(|i| (i.result.as_str(), i.to.as_ref().unwrap().shown()))
        .collect();
    assert_eq!(
        told,
        [
            (PARTIAL, ".hdir-rename-a.tmp".to_string()),
            (journal::FAILED, "a".to_string()),
            (journal::FAILED, "d".to_string())
        ]
    );
    assert_eq!(got.items[0].reason.as_deref(), Some("stopped"));
}

/// A worker that stands still until the sender is dropped, and whether it
/// has begun.
type Held = (
    Arc<dyn Fn(&Path) + Send + Sync>,
    mpsc::Sender<()>,
    Arc<AtomicBool>,
);

fn held() -> Held {
    let (release, wait) = mpsc::channel::<()>();
    let (wait, begun) = (
        std::sync::Mutex::new(wait),
        Arc::new(AtomicBool::new(false)),
    );
    let inside = Arc::clone(&begun);
    let hook = move |_: &Path| {
        inside.store(true, Ordering::SeqCst);
        let _ = wait.lock().unwrap().recv_timeout(LONG);
    };
    (Arc::new(hook), release, begun)
}

fn quit_at_once(e: &mut Env) -> Vec<Entry> {
    e.app.terminate();
    e.app.quit_jobs(Duration::from_millis(50), &mut Vec::new());
    assert!(e.app.flush_journal(LONG));
    let now = crate::clock::unix_secs(std::time::SystemTime::now());
    journal::read_report(e.cfg.path(), 30, now).entries
}

#[test]
fn journal_a_copy_still_running_as_hdir_ends_is_recorded_as_partial() {
    let mut e = env();
    let (hook, release, begun) = held();
    e.app.copy_hook = Some(hook);
    cursor_to(&mut e.app, "a b.txt");
    press(&mut e.app, KeyCode::F(5));
    press(&mut e.app, KeyCode::Enter);
    let start = Instant::now();
    while !begun.load(Ordering::SeqCst) {
        assert!(start.elapsed() < LONG, "never began");
        std::thread::sleep(Duration::from_millis(1));
    }
    let got = quit_at_once(&mut e);
    drop(release);
    assert_eq!(got.len(), 1, "{got:?}");
    assert_eq!((got[0].op, got[0].items.len()), (Op::Copy, 1));
    let item = &got[0].items[0];
    assert_eq!((item.result.as_str(), item.ino), (PARTIAL, None));
    let why = item.reason.as_deref().unwrap_or_default();
    assert!(why.contains("hdir을 끝냄"), "{why}");
}

#[test]
fn journal_a_trash_still_running_as_hdir_ends_is_recorded_as_partial() {
    let mut e = env();
    cursor_to(&mut e.app, "a b.txt");
    press(&mut e.app, KeyCode::F(8));
    press(&mut e.app, KeyCode::Enter);
    assert!(e.app.task_job.is_some(), "{:?}", e.app.dialog);
    // (its end is never heard of, however long this takes)
    let (_never, rx) = mpsc::channel();
    e.app.task.as_mut().expect("the delete runs").rx = rx;
    let got = quit_at_once(&mut e);
    assert_eq!(got.len(), 1, "{got:?}");
    assert_eq!(
        (got[0].op, names(&got[0])),
        (Op::Trash, vec!["a b.txt".into()])
    );
    assert_eq!(got[0].items[0].result, PARTIAL);
}

#[test]
fn journal_of_a_worker_that_died_all_may_be_partly_done() {
    for kind in [crate::job::JobKind::Copy, crate::job::JobKind::Move] {
        let mut e = env();
        end_of(
            &mut e,
            kind,
            &["x", "y"],
            &OpReport::failed("worker panicked"),
        );
        let got = one(&mut e);
        assert!(got.items.iter().all(|i| i.result == PARTIAL), "{got:?}");
    }
    // one that was refused before it began did nothing
    let mut e = env();
    let kind = crate::job::JobKind::Copy;
    end_of(&mut e, kind, &["x"], &OpReport::failed("대상 폴더 없음"));
    assert_eq!(recorded(&mut e), []);
}

#[test]
fn journal_what_was_not_begun_does_not_take_the_reason_of_another() {
    let mut e = env();
    let mut report = done(&[e.src.path().join("a")]);
    report.outcome = OpOutcome::Failed("b: 권한 없음".into());
    let kind = crate::job::JobKind::Copy;
    end_of(&mut e, kind, &["a", "b", "c"], &report);
    let got = one(&mut e);
    let why: Vec<_> = got.items.iter().map(|i| i.reason.as_deref()).collect();
    assert_eq!(why, [None, Some("b: 권한 없음"), Some("시작하지 않음")]);
    // a reason that names none of them is that of all
    let mut e = env();
    let mut report = done(&[e.src.path().join("a")]);
    report.outcome = OpOutcome::Failed("디스크가 가득 참".into());
    end_of(&mut e, kind, &["a", "b"], &report);
    let why = one(&mut e).items[1].reason.clone();
    assert_eq!(why.as_deref(), Some("디스크가 가득 참"));
}

/// The UI thread makes the record: it must not go through every item in
/// detail, and what was done stays in it beside many failures.
#[test]
fn journal_a_huge_operation_is_cut_before_it_is_worked_out() {
    const N: usize = 50_000;
    let mut e = env();
    let names: Vec<String> = (0..N).map(|i| format!("f{i}")).collect();
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    let mut report = done(&[e.src.path().join("f49999"), e.src.path().join("f7")]);
    report.outcome = OpOutcome::Cancelled;
    LOOKS.set(0);
    end_of(&mut e, crate::job::JobKind::Move, &names, &report);
    assert!(LOOKS.get() <= 2 * journal::MAX_ITEMS, "{}", LOOKS.get());
    let got = one(&mut e);
    assert_eq!((got.items.len(), got.count()), (journal::MAX_ITEMS, N));
    let ok: Vec<String> = (got.items.iter().filter(|i| i.ok()))
        .map(|i| i.name.shown())
        .collect();
    assert_eq!(ok, ["f7", "f49999"]);
}

#[test]
fn journal_is_written_before_hdir_ends() {
    let mut e = env();
    press(&mut e.app, KeyCode::F(7));
    type_str(&mut e.app, "d");
    press(&mut e.app, KeyCode::Enter);
    wait_idle(&mut e.app);
    e.app.terminate();
    crate::startup::finish(&mut e.app, None, Ok(()));
    let now = crate::clock::unix_secs(std::time::SystemTime::now());
    assert_eq!(journal::read_report(e.cfg.path(), 30, now).entries.len(), 1);
}

/// The text to filter by is made by the worker that reads the file.
#[test]
fn journal_the_window_works_out_nothing_on_the_ui_thread() {
    let mut e = env();
    let now = crate::clock::unix_secs(std::time::SystemTime::now());
    for i in 0..20 {
        let mut entry = Entry::new(Op::Copy);
        entry
            .items
            .push(journal::Item::new(format!("name{i}"), None));
        journal::append(e.cfg.path(), &entry, 30, now).unwrap();
    }
    crate::journal_view::TEXTS.set(0);
    e.app.panel_action(Action::Journal);
    let start = Instant::now();
    while e.app.journal_win.as_ref().unwrap().loading() {
        assert!(start.elapsed() < LONG);
        e.app.tick();
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(crate::journal_view::TEXTS.get(), 0);
    press(&mut e.app, KeyCode::Char('/'));
    type_str(&mut e.app, "복사");
    let pane = e.app.journal_win.as_ref().unwrap();
    assert!(pane.current().is_some(), "found by the word for copy");
}

#[test]
fn journal_of_a_delete_whose_worker_died_all_may_be_partly_done() {
    let dead = || mpsc::channel().1;
    // to the trash
    let mut e = env();
    cursor_to(&mut e.app, "a b.txt");
    press(&mut e.app, KeyCode::F(8));
    press(&mut e.app, KeyCode::Enter);
    e.app.task.as_mut().expect("the delete runs").rx = dead();
    e.app.tick();
    let got = one(&mut e);
    assert_eq!((got.op, names(&got)), (Op::Trash, vec!["a b.txt".into()]));
    assert_eq!(got.items[0].result, PARTIAL);
    assert_eq!(got.items[0].reason.as_deref(), Some("작업이 중단됨"));
    // on a server
    let mut e = env();
    let paths = vec!["/srv/x".into(), "/srv/y".into()];
    let ends = Default::default();
    e.app.journal_deleting("prod", &paths, &ends, false);
    e.app.task = Some(BgTask {
        rx: dead(),
        kind: BgKind::RemoteDelete {
            panel: 0,
            cwd: "/srv".into(),
            paths,
            stop: Default::default(),
        },
    });
    e.app.tick();
    let got = one(&mut e);
    assert_eq!(
        (got.op, names(&got)),
        (Op::Delete, vec!["x".into(), "y".into()])
    );
    assert!(got.items.iter().all(|i| i.result == PARTIAL), "{got:?}");
}

/// Which of them went is known only once the writer has looked: none is left
/// out before.
#[test]
fn journal_sudo_delete_looks_at_all_of_many() {
    let mut e = env();
    let mut targets: Vec<_> = (0..=journal::MAX_ITEMS)
        .map(|i| e.src.path().join(format!("gone{i}")))
        .collect();
    targets.push(e.src.path().join("a b.txt"));
    let n = targets.len();
    e.app.sudo_deleting = targets;
    assert!(e.app.sudo_delete_ran(n, 4));
    let got = one(&mut e);
    assert_eq!((got.items.len(), got.count()), (journal::MAX_ITEMS, n));
    assert!(got.failed_some());
    let last = got.items.last().unwrap();
    assert!(last.name.shown() == "a b.txt" && !last.ok(), "{last:?}");
}

/// A failure shortens a long name; the item is found by it all the same.
#[test]
fn journal_the_job_stopped_at_an_item_with_a_long_name() {
    let long = "긴 이름 ".repeat(12);
    let long = long.trim();
    let mut e = env();
    let mut report = done(&[]);
    let top = e.src.path().join(long);
    let denied = std::io::Error::other("권한 없음");
    let why = crate::fs_ops::failed_why(&denied, None, &top);
    assert!(!why.contains(long), "{why}");
    report.outcome = OpOutcome::Failed(why.clone());
    report.done_sources = vec![e.src.path().join("a")];
    end_of(
        &mut e,
        crate::job::JobKind::Copy,
        &["a", long, "c"],
        &report,
    );
    let got = one(&mut e);
    let whys: Vec<_> = got.items.iter().map(|i| i.reason.as_deref()).collect();
    assert_eq!(whys, [None, Some(&*why), Some("시작하지 않음")]);
}

/// A failure shows a line break as `?`; the item is found all the same.
#[cfg(unix)]
#[test]
fn journal_the_job_stopped_at_an_item_with_an_odd_name() {
    let mut e = env();
    let mut report = done(&[]);
    let denied = std::io::Error::other("권한 없음");
    let why = crate::fs_ops::failed_why(&denied, None, &e.src.path().join("a\nb"));
    report.outcome = OpOutcome::Failed(why.clone());
    report.done_sources = vec![e.src.path().join("a")];
    let kind = crate::job::JobKind::Copy;
    end_of(&mut e, kind, &["a", "a\nb", "c"], &report);
    let got = one(&mut e);
    let whys: Vec<_> = got.items.iter().map(|i| i.reason.as_deref()).collect();
    assert_eq!(whys, [None, Some(&*why), Some("시작하지 않음")]);
}

#[path = "journal_undo_tests.rs"]
mod undo;
