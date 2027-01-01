//! HDIR-569: `u` in the journal undoes a whole record. Temporary folders only.

use super::*;
use crate::journal::Back;
use crate::trash::TrashBackend;
use std::sync::atomic::{AtomicBool, Ordering};

/// `u` on the record under the cursor; the box it opens.
fn ask(e: &mut Env) -> String {
    if e.app.journal_win.is_none() {
        assert!(e.app.flush_journal(LONG));
        open_window(e);
    }
    later(1000);
    press(&mut e.app, KeyCode::Char('u'));
    let start = Instant::now();
    while e.app.journal_preview.is_some() {
        assert!(start.elapsed() < Duration::from_secs(30), "preview");
        e.app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
    screen(e, 120, 40)
}

/// Choose the first button.
fn yes(e: &mut Env) {
    assert!(e.app.dialog.is_some(), "{:?}", e.app.status);
    later(1000);
    e.app.palette_guard_until = None;
    press(&mut e.app, KeyCode::Left);
    later(1000);
    press(&mut e.app, KeyCode::Enter);
}

fn run(e: &mut Env) {
    yes(e);
    wait_idle(&mut e.app);
    settle(&mut e.app);
}

/// Wait for the window to have read the file again.
fn load(e: &mut Env) {
    let start = Instant::now();
    while e.app.journal_win.as_ref().is_some_and(|p| p.loading()) {
        assert!(start.elapsed() < Duration::from_secs(30), "read");
        e.app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
    e.app.tick();
}

fn back_of(e: &mut Env) -> Vec<Back> {
    recorded(e).iter().map(Entry::back).collect()
}

fn ctrl_undo(e: &mut Env) {
    if e.app.journal_win.is_some() {
        press(&mut e.app, KeyCode::Esc);
    }
    press_mods(&mut e.app, KeyCode::Char('z'), KeyModifiers::CONTROL);
    wait_idle(&mut e.app);
    settle(&mut e.app);
}

fn new_folder(e: &mut Env, name: &str) {
    press(&mut e.app, KeyCode::F(7));
    type_str(&mut e.app, name);
    press(&mut e.app, KeyCode::Enter);
    wait_idle(&mut e.app);
    settle(&mut e.app);
}

fn new_file(e: &mut Env, name: &str) {
    e.app.panel_action(Action::NewFile);
    type_str(&mut e.app, name);
    press(&mut e.app, KeyCode::Enter);
    wait_idle(&mut e.app);
    settle(&mut e.app);
}

fn move_these(e: &mut Env, names: &[&str]) {
    select(&mut e.app, names);
    press(&mut e.app, KeyCode::F(6));
    press(&mut e.app, KeyCode::Enter);
    wait_idle(&mut e.app);
    settle(&mut e.app);
}

fn trash_these(e: &mut Env, names: &[&str]) {
    select(&mut e.app, names);
    press(&mut e.app, KeyCode::F(8));
    press(&mut e.app, KeyCode::Enter);
    wait_idle(&mut e.app);
    settle(&mut e.app);
}

fn rename_to(e: &mut Env, from: &str, to: &str) {
    cursor_to(&mut e.app, from);
    e.app.panel_action(Action::Rename);
    for _ in 0..40 {
        press(&mut e.app, KeyCode::Delete);
        press(&mut e.app, KeyCode::Backspace);
    }
    type_str(&mut e.app, to);
    press(&mut e.app, KeyCode::Enter);
    wait_idle(&mut e.app);
    settle(&mut e.app);
}

fn read(p: std::path::PathBuf) -> String {
    fs::read_to_string(p).unwrap()
}

#[test]
fn journal_undo_a_move_puts_each_item_back() {
    let mut e = env();
    use_fake_time(&mut e.app);
    move_these(&mut e, &["a b.txt", "한's.txt", "폴더"]);
    let shown = ask(&mut e);
    assert!(
        shown.contains("3개 중 3개 되돌릴 수 있음, 0개 건너뜀"),
        "{shown}"
    );
    run(&mut e);
    assert_eq!(e.app.status.as_deref(), Some("되돌림: 3개"));
    assert_eq!(read(e.src.path().join("a b.txt")), "12345");
    assert_eq!(read(e.src.path().join("폴더/inner.txt")), "abc");
    assert!(e.src.path().join("한's.txt").exists());
    assert_eq!(fs::read_dir(e.dst.path()).unwrap().count(), 0);
    assert_eq!(back_of(&mut e), [Back::Yes]);
    assert!(e.app.undo.is_empty(), "the op is gone from the stack");
    // never twice
    let shown = ask(&mut e);
    assert!(e.app.dialog.is_none(), "{shown}");
    assert!(
        e.app.status.as_deref().unwrap().contains("이미 되돌린"),
        "{:?}",
        e.app.status
    );
}

#[test]
fn journal_undo_then_ctrl_z_takes_the_older_one() {
    let mut e = env();
    use_fake_time(&mut e.app);
    new_folder(&mut e, "먼저");
    move_these(&mut e, &["a b.txt"]);
    ask(&mut e);
    run(&mut e);
    assert_eq!(e.app.undo.len(), 1);
    ctrl_undo(&mut e);
    assert!(!e.src.path().join("먼저").exists());
    assert!(e.src.path().join("a b.txt").exists());
}

#[test]
fn journal_undo_after_ctrl_z_there_is_nothing_left() {
    let mut e = env();
    use_fake_time(&mut e.app);
    move_these(&mut e, &["a b.txt"]);
    ctrl_undo(&mut e);
    assert_eq!(back_of(&mut e), [Back::Yes]);
    open_window(&mut e);
    let text = screen(&mut e, 120, 30);
    assert!(text.contains("되돌림 완료"), "{text}");
    ask(&mut e);
    assert!(e.app.dialog.is_none());
    assert!(
        e.app.status.as_deref().unwrap().contains("이미 되돌린"),
        "{:?}",
        e.app.status
    );
    assert!(e.src.path().join("a b.txt").exists());
}

#[test]
fn journal_undo_a_rename_and_a_batch_rename() {
    let mut e = env();
    use_fake_time(&mut e.app);
    rename_to(&mut e, "a b.txt", "새 '이름'.txt");
    ask(&mut e);
    run(&mut e);
    assert_eq!(read(e.src.path().join("a b.txt")), "12345");
    assert!(!e.src.path().join("새 '이름'.txt").exists());
    press(&mut e.app, KeyCode::Esc);
    select(&mut e.app, &["a b.txt", "한's.txt"]);
    press_mods(&mut e.app, KeyCode::Char('r'), KeyModifiers::CONTROL);
    press_mods(&mut e.app, KeyCode::Char('u'), KeyModifiers::CONTROL);
    type_str(&mut e.app, "n[N].[E]");
    press(&mut e.app, KeyCode::Enter);
    wait_idle(&mut e.app);
    settle(&mut e.app);
    let shown = ask(&mut e);
    assert!(shown.contains("2개 중 2개"), "{shown}");
    run(&mut e);
    assert!(e.src.path().join("a b.txt").exists());
    assert!(e.src.path().join("한's.txt").exists());
    assert!(!e.src.path().join("na b.txt").exists());
    assert_eq!(back_of(&mut e), [Back::Yes, Back::Yes]);
    assert!(e.app.undo.is_empty());
}

#[test]
fn journal_undo_new_things_go_to_the_trash_only_while_empty() {
    let mut e = env();
    use_fake_time(&mut e.app);
    new_folder(&mut e, "빈 '폴더'");
    new_file(&mut e, "새 파일");
    let shown = ask(&mut e);
    assert!(shown.contains("휴지통으로"), "{shown}");
    run(&mut e);
    assert!(!e.src.path().join("새 파일").exists());
    assert_eq!(e.fake.trashed.lock().unwrap().len(), 1);
    // the folder has something in it now
    fs::write(e.src.path().join("빈 '폴더'/x"), "x").unwrap();
    press(&mut e.app, KeyCode::Down);
    let shown = ask(&mut e);
    assert!(
        shown.contains("1개 중 0개") && shown.contains("비어 있지 않음"),
        "{shown}"
    );
    later(1000);
    e.app.palette_guard_until = None;
    press(&mut e.app, KeyCode::Enter);
    assert!(e.app.dialog.is_none());
    assert!(e.src.path().join("빈 '폴더'/x").exists());
    assert_eq!(e.fake.trashed.lock().unwrap().len(), 1);
}

#[test]
fn journal_undo_an_empty_new_folder() {
    let mut e = env();
    use_fake_time(&mut e.app);
    new_folder(&mut e, "빈 '폴더'");
    ask(&mut e);
    run(&mut e);
    assert!(!e.src.path().join("빈 '폴더'").exists());
    assert_eq!(back_of(&mut e), [Back::Yes]);
}

#[test]
fn journal_undo_a_trash_restores_the_recorded_entries() {
    let mut e = env();
    use_fake_time(&mut e.app);
    trash_these(&mut e, &["a b.txt", "한's.txt"]);
    let shown = ask(&mut e);
    assert!(shown.contains("2개 중 2개"), "{shown}");
    run(&mut e);
    assert_eq!(read(e.src.path().join("a b.txt")), "12345");
    assert!(e.src.path().join("한's.txt").exists());
    assert_eq!(back_of(&mut e), [Back::Yes]);
    assert!(e.app.undo.is_empty());
}

#[test]
fn journal_undo_after_the_trash_was_emptied_cannot() {
    let mut e = env();
    use_fake_time(&mut e.app);
    trash_these(&mut e, &["a b.txt"]);
    let all = e.fake.list().unwrap();
    e.fake.purge(&all).unwrap();
    let shown = ask(&mut e);
    assert!(
        shown.contains("1개 중 0개") && shown.contains("휴지통에 없음"),
        "{shown}"
    );
    assert!(!e.src.path().join("a b.txt").exists());
}

#[test]
fn journal_undo_without_a_trash_view_points_to_finder() {
    let mut e = env();
    let fake: Fake = Arc::new(FakeTrash::mac());
    e.app = App::with_trash(e.src.path().into(), e.dst.path().into(), fake.clone());
    e.app.config_dir = Some(e.cfg.path().to_path_buf());
    e.fake = fake;
    use_fake_time(&mut e.app);
    trash_these(&mut e, &["a b.txt"]);
    let shown = ask(&mut e);
    assert!(shown.contains("Finder"), "{shown}");
    yes(&mut e);
    wait_idle(&mut e.app);
    assert_eq!(e.fake.open_calls.load(Ordering::SeqCst), 1);
    assert_eq!(back_of(&mut e), [Back::No]);
    // and Ctrl+Z, which only opens it too, marks nothing undone
    ctrl_undo(&mut e);
    assert_eq!(back_of(&mut e), [Back::No]);
}

#[test]
fn journal_undo_never_overwrites_and_skips_another_file() {
    let mut e = env();
    use_fake_time(&mut e.app);
    move_these(&mut e, &["a b.txt", "한's.txt", "폴더"]);
    // the old name is taken again
    fs::write(e.src.path().join("a b.txt"), "newer").unwrap();
    // another file of the same name, whatever number it gets
    fs::remove_file(e.dst.path().join("한's.txt")).unwrap();
    fs::write(e.dst.path().join("한's.txt"), "another one").unwrap();
    let shown = ask(&mut e);
    assert!(
        shown.contains("3개 중 1개 되돌릴 수 있음, 2개 건너뜀"),
        "{shown}"
    );
    assert!(shown.contains("원래 자리에 다른 것이 있음"), "{shown}");
    run(&mut e);
    assert_eq!(e.app.status.as_deref(), Some("되돌림: 1개"));
    assert_eq!(read(e.src.path().join("a b.txt")), "newer");
    assert_eq!(read(e.dst.path().join("a b.txt")), "12345");
    assert_eq!(read(e.dst.path().join("한's.txt")), "another one");
    assert!(e.src.path().join("폴더").exists());
    assert_eq!(back_of(&mut e), [Back::Partly]);
    load(&mut e);
    let text = screen(&mut e, 120, 30);
    assert!(text.contains("일부 되돌림"), "{text}");
}

#[test]
fn journal_undo_leaves_what_changed_since_the_preview() {
    let mut e = env();
    use_fake_time(&mut e.app);
    move_these(&mut e, &["a b.txt", "한's.txt"]);
    let shown = ask(&mut e);
    assert!(shown.contains("2개 중 2개"), "{shown}");
    fs::write(e.dst.path().join("a b.txt"), "changed meanwhile").unwrap();
    run(&mut e);
    assert_eq!(read(e.dst.path().join("a b.txt")), "changed meanwhile");
    assert!(e.src.path().join("한's.txt").exists());
    let status = e.app.status.clone().unwrap();
    assert!(
        status.contains("1/2") && status.contains("바뀜"),
        "{status}"
    );
    assert_eq!(back_of(&mut e), [Back::Partly]);
}

/// An item left under a third name is neither undone nor as it was.
#[test]
fn journal_undo_a_half_done_rename_is_told_as_partly() {
    for (stuck, said) in [
        (true, "일부만 되돌림 (0/1)"),
        (false, "되돌리지 못함 (0/1)"),
    ] {
        let mut e = env();
        let (was, at) = (e.src.path().join("a"), e.src.path().join(".hdir-a"));
        let ran = crate::journal_undo::Ran {
            stuck: stuck.then_some((was, at)).into_iter().collect(),
            skipped: vec![("a".into(), "stopped".into())],
            ..Default::default()
        };
        e.app
            .record_undone(Some(crate::app::journal_undo_glue::Done { asked: 1, ran }));
        let told = e.app.status.clone().unwrap_or_default();
        assert!(told.starts_with(said), "{told}");
    }
}

#[test]
fn journal_undo_says_a_later_operation_moved_the_file_again() {
    let mut e = env();
    use_fake_time(&mut e.app);
    rename_to(&mut e, "a b.txt", "둘.txt");
    move_these(&mut e, &["둘.txt"]);
    assert!(e.app.flush_journal(LONG));
    open_window(&mut e);
    press(&mut e.app, KeyCode::Down);
    let shown = ask(&mut e);
    assert!(
        shown.contains("이후 작업이 이 파일을 다시 옮겼습니다"),
        "{shown}"
    );
    assert!(shown.contains("1개 중 0개"), "{shown}");
    // the later one is not undone for the user
    assert!(e.dst.path().join("둘.txt").exists());
}

#[test]
fn journal_undo_permanent_deletes_are_refused_at_once() {
    let mut e = env();
    use_fake_time(&mut e.app);
    cursor_to(&mut e.app, "a b.txt");
    e.app.panel_action(Action::DeletePermanent);
    wait_idle(&mut e.app);
    settle(&mut e.app);
    press(&mut e.app, KeyCode::Char('y'));
    let start = Instant::now();
    while e.app.dialog.is_some() && !e.app.perm_ready() {
        assert!(start.elapsed() < Duration::from_secs(30), "scan");
        e.app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
    later(1000);
    e.app.palette_guard_until = None;
    press(&mut e.app, KeyCode::Enter);
    wait_idle(&mut e.app);
    ask(&mut e);
    assert!(e.app.dialog.is_none());
    assert!(
        e.app.status.as_deref().unwrap().contains("영구 삭제"),
        "{:?}",
        e.app.status
    );
}

#[test]
fn journal_undo_a_bare_enter_changes_nothing() {
    let mut e = env();
    use_fake_time(&mut e.app);
    move_these(&mut e, &["a b.txt"]);
    ask(&mut e);
    assert!(e.app.dialog.is_some());
    later(1000);
    e.app.palette_guard_until = None;
    press(&mut e.app, KeyCode::Enter);
    assert!(e.app.dialog.is_none() && e.app.task.is_none());
    assert!(e.dst.path().join("a b.txt").exists());
}

/// An undo of a new folder, held in the trash's `delete`.
fn held_undo(e: &mut Env) -> Arc<AtomicBool> {
    use_fake_time(&mut e.app);
    new_folder(e, "붙잡힘");
    ask(e);
    let gate = Arc::new(AtomicBool::new(false));
    *e.fake.gate.lock().unwrap() = Some(Arc::clone(&gate));
    yes(e);
    // the worker holds it too once it is inside `delete`
    let start = Instant::now();
    while Arc::strong_count(&gate) < 3 {
        assert!(start.elapsed() < Duration::from_secs(30), "delete");
        std::thread::sleep(Duration::from_millis(2));
    }
    gate
}

#[test]
fn journal_undo_is_a_job_in_the_list_and_in_the_way_of_quitting() {
    let mut e = env();
    let gate = held_undo(&mut e);
    assert!(e.app.task.is_some());
    assert_eq!(e.app.beside().len(), 1);
    press(&mut e.app, KeyCode::Esc);
    later(1000);
    e.app.request_quit();
    let held = e.app.blocker_names();
    assert!(held.iter().any(|n| n == "되돌리기"), "{held:?}");
    assert!(e.app.running);
    gate.store(true, Ordering::SeqCst);
    wait_idle(&mut e.app);
    assert!(e.app.beside().is_empty());
    assert!(e.app.blocker_names().is_empty());
}

/// The Finder that does not answer: it is said, and a cancel does not wait
/// for it.
#[test]
fn journal_undo_a_finder_that_does_not_answer_can_be_left() {
    let mut e = env();
    e.fake.cuts.store(true, Ordering::SeqCst);
    let _gate = held_undo(&mut e);
    e.app.tick();
    later(4000);
    e.app.tick();
    let said = e.app.status.clone().unwrap();
    assert!(said.contains("Finder의 답을 기다리는 중"), "{said}");
    assert!(screen(&mut e, 120, 40).contains("Finder의 답을"));
    let id = e.app.beside()[0].id;
    assert!(e.app.cancel_beside(id));
    assert!(e.app.beside()[0].cancelling);
    wait_idle(&mut e.app);
    settle(&mut e.app);
    let said = e.app.status.clone().unwrap();
    assert!(said.starts_with("취소함: 되돌림 0/1"), "{said}");
    assert!(said.contains("Finder가 띄운 창"), "{said}");
    assert!(e.src.path().join("붙잡힘").is_dir());
    assert!(e.app.dialog.is_none());
}

#[test]
fn journal_undo_quitting_waits_and_the_undo_is_written() {
    let mut e = env();
    let gate = held_undo(&mut e);
    e.app.terminate();
    let open = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(200));
        gate.store(true, Ordering::SeqCst);
    });
    assert!(e.app.quit_jobs(LONG, &mut Vec::new()));
    open.join().unwrap();
    assert!(!e.src.path().join("붙잡힘").exists());
    assert_eq!(back_of(&mut e), [Back::Yes]);
}

/// The box at a wide and a narrow screen.
#[test]
fn journal_undo_the_box_fits_wide_and_narrow() {
    let mut e = env();
    use_fake_time(&mut e.app);
    move_these(&mut e, &["a b.txt", "한's.txt", "폴더"]);
    fs::write(e.src.path().join("a b.txt"), "newer").unwrap();
    ask(&mut e);
    for (w, h) in [(120, 40), (60, 20)] {
        let shown = screen(&mut e, w, h);
        for part in [
            "작업 되돌리기",
            "3개 중 2개 되돌릴 수 있음, 1개 건너뜀",
            "옮길 것: 2개",
            "a b.txt",
            "되돌리기",
            "취소",
        ] {
            assert!(shown.contains(part), "{w}x{h} {part}: {shown}");
        }
    }
    for (w, h) in [(1, 1), (10, 5), (30, 8), (44, 12)] {
        screen(&mut e, w, h);
    }
}

/// More skipped items than fit: the arrows go through them.
#[test]
fn journal_undo_a_long_list_of_skipped_items_scrolls() {
    let mut e = env();
    use_fake_time(&mut e.app);
    let names: Vec<String> = (0..40).map(|n| format!("f{n:02}")).collect();
    for n in &names {
        fs::write(e.src.path().join(n), "x").unwrap();
    }
    e.app.reload_both();
    settle(&mut e.app);
    move_these(
        &mut e,
        &names.iter().map(String::as_str).collect::<Vec<_>>(),
    );
    for n in &names {
        fs::remove_file(e.dst.path().join(n)).unwrap();
    }
    let shown = ask(&mut e);
    assert!(
        shown.contains("40개 중 0개") && shown.contains("f00"),
        "{shown}"
    );
    assert!(!shown.contains("f39"), "{shown}");
    press(&mut e.app, KeyCode::End);
    assert!(screen(&mut e, 120, 40).contains("f39"));
    assert!(e.app.dialog.is_some());
}

#[test]
fn journal_undo_no_box_after_the_keys_went_back_to_the_files() {
    let mut e = env();
    use_fake_time(&mut e.app);
    move_these(&mut e, &["a b.txt"]);
    assert!(e.app.flush_journal(LONG));
    open_window(&mut e);
    later(1000);
    press(&mut e.app, KeyCode::Char('u'));
    press(&mut e.app, KeyCode::Tab);
    assert!(!e.app.journal_takes_keys());
    let start = Instant::now();
    while e.app.journal_preview.is_some() {
        assert!(start.elapsed() < Duration::from_secs(30), "preview");
        e.app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(e.app.dialog.is_none());
}

#[test]
fn journal_undo_what_ctrl_z_left_can_be_undone_once_and_leaves_the_stack() {
    let mut e = env();
    use_fake_time(&mut e.app);
    move_these(&mut e, &["a b.txt", "한's.txt"]);
    // one can not go back at first
    fs::write(e.src.path().join("a b.txt"), "newer").unwrap();
    ctrl_undo(&mut e);
    assert_eq!(e.app.undo.len(), 1, "kept for a retry");
    assert_eq!(back_of(&mut e), [Back::Partly]);
    // the notice of the failure goes (once it has been on screen)
    screen(&mut e, 120, 40);
    later(1000);
    press(&mut e.app, KeyCode::Esc);
    fs::remove_file(e.src.path().join("a b.txt")).unwrap();
    let shown = ask(&mut e);
    assert!(
        shown.contains("2개 중 1개") && shown.contains("이미 되돌림"),
        "{shown}"
    );
    run(&mut e);
    assert_eq!(read(e.src.path().join("a b.txt")), "12345");
    assert!(e.app.undo.is_empty());
    assert_eq!(back_of(&mut e), [Back::Yes]);
}

#[test]
fn journal_undo_the_box_is_red_only_when_something_goes_to_the_trash() {
    let red = |e: &Env| {
        matches!(
            &e.app.dialog,
            Some((Dialog::Choice { danger: true, .. }, _))
        )
    };
    let mut e = env();
    use_fake_time(&mut e.app);
    new_folder(&mut e, "새");
    ask(&mut e);
    assert!(red(&e));
    assert!(red_on_screen(&mut e));
    press(&mut e.app, KeyCode::Esc);
    press(&mut e.app, KeyCode::Esc);
    move_these(&mut e, &["a b.txt"]);
    ask(&mut e);
    assert!(e.app.dialog.is_some() && !red(&e));
    assert!(!red_on_screen(&mut e));
}

/// Is the title of the box drawn on the red of a danger box?
fn red_on_screen(e: &mut Env) -> bool {
    let mut term = Terminal::new(TestBackend::new(120, 40)).unwrap();
    term.draw(|f| e.app.draw(f)).unwrap();
    let buf = term.backend().buffer();
    let title = (0..40)
        .flat_map(|y| (0..120).map(move |x| (x, y)))
        .find(|&at| buf[at].symbol() == "┌" && buf[(at.0 + 7, at.1)].symbol() == "되")
        .expect("the box");
    let inside = buf[(title.0 + 1, title.1 + 1)].bg;
    let theme = crate::theme::builtin("mdir").unwrap();
    assert_ne!(theme.danger_bg, theme.dialog_bg);
    inside == theme.danger_bg
}

/// A swap and a chain, on real files.
#[test]
fn journal_undo_run_puts_swapped_names_back_and_stops_when_cancelled() {
    use crate::journal::{Item, Place};
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let store = FakeTrash::new();
    let mut entry = Entry::new(Op::BatchRename);
    entry.src = Some(Place::new(None, d));
    // was `a` and `b`, renamed to each other
    fs::write(d.join("b"), "was a").unwrap();
    fs::write(d.join("a"), "was b").unwrap();
    for (old, new) in [("a", "b"), ("b", "a")] {
        let mut item = Item::new(old, None);
        item.to = Some(journal::Stored::of(new));
        journal::look_at(&mut item, &d.join(new));
        entry.items.push(item);
    }
    let go = std::collections::HashSet::from([0, 1]);
    let stopped = crate::trash::Watch::default();
    stopped.cancel();
    let run = |watch| crate::journal_undo::run(&entry, &go, &store, watch, Default::default());
    let ran = run(&stopped);
    assert_eq!((ran.done.len(), ran.cancelled), (0, 2));
    assert_eq!(read(d.join("a")), "was b");
    let ran = run(&Default::default());
    assert_eq!(ran.done.len(), 2, "{ran:?}");
    assert_eq!(read(d.join("a")), "was a");
    assert_eq!(read(d.join("b")), "was b");
}

/// A red box has no list of its own: its notes are in the message.
#[test]
fn journal_undo_the_red_box_still_says_what_a_later_operation_did() {
    let mut e = env();
    use_fake_time(&mut e.app);
    new_folder(&mut e, "새");
    rename_to(&mut e, "새", "옮김");
    rename_to(&mut e, "옮김", "새");
    assert!(e.app.flush_journal(LONG));
    open_window(&mut e);
    press(&mut e.app, KeyCode::End);
    let shown = ask(&mut e);
    assert!(shown.contains("1개 중 1개"), "{shown}");
    assert!(
        shown.contains("이후 작업이 이 파일을 다시 옮겼습니다"),
        "{shown}"
    );
}

/// `폴더` on both sides, so that moving the left one merges it.
fn there_already(e: &mut Env) {
    fs::create_dir(e.dst.path().join("폴더")).unwrap();
    fs::write(e.dst.path().join("폴더/keep"), "keep").unwrap();
    e.app.reload_both();
    settle(&mut e.app);
}

/// F6 of `names`, saying yes to merge.
fn merge_move(e: &mut Env, names: &[&str]) {
    use_fake_time(&mut e.app);
    select(&mut e.app, names);
    press(&mut e.app, KeyCode::F(6));
    press(&mut e.app, KeyCode::Enter);
    answer(&mut e.app, "o");
    wait_idle(&mut e.app);
    settle(&mut e.app);
}

/// The notice of a failure goes, once it has been on screen.
fn dismiss(e: &mut Env) {
    screen(e, 120, 40);
    later(1000);
    press(&mut e.app, KeyCode::Esc);
}

#[test]
fn journal_undo_a_part_leaves_the_rest_to_ctrl_z() {
    let mut e = env();
    there_already(&mut e);
    merge_move(&mut e, &["a b.txt", "폴더"]);
    let shown = ask(&mut e);
    assert!(
        shown.contains("2개 중 1개") && shown.contains("Ctrl+Z로만 되돌릴 수 있음"),
        "{shown}"
    );
    run(&mut e);
    assert!(e.src.path().join("a b.txt").exists());
    assert_eq!(e.app.undo.len(), 1, "the merged folder is still to undo");
    ctrl_undo(&mut e);
    let status = e.app.status.clone().unwrap_or_default();
    assert!(e.app.dialog.is_none(), "no failure box: {status}");
    // (the file that was merged, and the folder it was in, made again)
    assert_eq!(status, "되돌림: 이동 2개");
    assert_eq!(read(e.src.path().join("폴더/inner.txt")), "abc");
    assert!(e.app.undo.is_empty());
    assert_eq!(back_of(&mut e), [Back::Yes]);
}

/// What a first Ctrl+Z gave up on never comes back: the retry that works does
/// not make the record whole.
#[test]
fn journal_undo_a_retry_of_ctrl_z_does_not_speak_for_what_was_given_up() {
    let mut e = env();
    fs::write(e.src.path().join("폴더/more.txt"), "more").unwrap();
    there_already(&mut e);
    merge_move(&mut e, &["폴더"]);
    // one is another file by now, the other one's old place is taken
    let other = e.dst.path().join("폴더/new");
    fs::write(&other, "theirs").unwrap();
    fs::rename(&other, e.dst.path().join("폴더/inner.txt")).unwrap();
    let blocker = e.src.path().join("폴더/more.txt");
    fs::create_dir_all(blocker.parent().unwrap()).unwrap();
    fs::write(&blocker, "block").unwrap();
    ctrl_undo(&mut e);
    assert_eq!(e.app.undo.len(), 1, "kept for a retry");
    dismiss(&mut e);
    fs::remove_file(&blocker).unwrap();
    ctrl_undo(&mut e);
    assert_eq!(read(blocker), "more");
    assert_eq!(back_of(&mut e), [Back::Partly]);
}

#[test]
fn journal_undo_ctrl_z_writes_its_line_after_what_still_waits() {
    let mut e = env();
    use_fake_time(&mut e.app);
    move_these(&mut e, &["a b.txt"]);
    assert!(e.app.flush_journal(LONG));
    let pending = e.app.journal_log.pending_for_test();
    pending.fetch_add(1, Ordering::SeqCst);
    press_mods(&mut e.app, KeyCode::Char('z'), KeyModifiers::CONTROL);
    std::thread::sleep(Duration::from_millis(500));
    let text = read(e.cfg.path().join("log/journal.jsonl"));
    pending.fetch_sub(1, Ordering::SeqCst);
    assert!(
        !text.contains("\"op\":\"undo\""),
        "written too soon: {text}"
    );
    wait_idle(&mut e.app);
    let text = read(e.cfg.path().join("log/journal.jsonl"));
    assert!(text.contains("\"op\":\"undo\""), "{text}");
}

#[test]
fn journal_undo_a_cancelled_move_opens_no_failure_box() {
    let mut e = env();
    use_fake_time(&mut e.app);
    move_these(&mut e, &["a b.txt"]);
    ask(&mut e);
    let pending = e.app.journal_log.pending_for_test();
    pending.fetch_add(1, Ordering::SeqCst);
    yes(&mut e);
    let row = e.app.journal_run.as_ref().unwrap();
    row.1.watch().cancel();
    pending.fetch_sub(1, Ordering::SeqCst);
    wait_idle(&mut e.app);
    settle(&mut e.app);
    assert!(e.app.dialog.is_none(), "{:?}", e.app.status);
    assert_eq!(e.app.status.as_deref(), Some("취소함: 되돌림 0/1"));
    assert!(e.dst.path().join("a b.txt").exists());
    assert_eq!(e.app.undo.len(), 1);
}

#[test]
fn journal_undo_the_preview_lists_the_folders_to_make() {
    let mut e = env();
    use_fake_time(&mut e.app);
    cursor_to(&mut e.app, "폴더");
    press(&mut e.app, KeyCode::Enter);
    settle(&mut e.app);
    move_these(&mut e, &["inner.txt"]);
    fs::remove_dir(e.src.path().join("폴더")).unwrap();
    let shown = ask(&mut e);
    assert!(
        shown.contains("만들 폴더(기본 권한)") && shown.contains("1개 중 1개"),
        "{shown}"
    );
    run(&mut e);
    assert_eq!(read(e.src.path().join("폴더/inner.txt")), "abc");
}

fn copy_these(e: &mut Env, names: &[&str]) {
    select(&mut e.app, names);
    press(&mut e.app, KeyCode::F(5));
    press(&mut e.app, KeyCode::Enter);
    wait_idle(&mut e.app);
    settle(&mut e.app);
}

fn sent(e: &Env) -> usize {
    e.fake.trashed.lock().unwrap().len()
}

#[test]
fn journal_undo_a_copy_of_files_goes_to_the_trash() {
    let mut e = env();
    use_fake_time(&mut e.app);
    copy_these(&mut e, &["a b.txt", "한's.txt"]);
    let shown = ask(&mut e);
    assert!(
        shown.contains("2개 중 2개 되돌릴 수 있음, 0개 건너뜀"),
        "{shown}"
    );
    assert!(shown.contains("휴지통으로 보낼 것: 2개"), "{shown}");
    assert!(shown.contains("파일 6B"), "the size: {shown}");
    assert_eq!(sent(&e), 0, "not before the answer");
    run(&mut e);
    assert_eq!(e.app.status.as_deref(), Some("되돌림: 2개"));
    assert_eq!(sent(&e), 2);
    assert_eq!(fs::read_dir(e.dst.path()).unwrap().count(), 0);
    assert_eq!(read(e.src.path().join("a b.txt")), "12345");
    assert_eq!(back_of(&mut e), [Back::Yes]);
}

#[test]
fn journal_undo_a_copied_folder_goes_only_while_it_holds_the_same() {
    let mut e = env();
    use_fake_time(&mut e.app);
    fs::create_dir_all(e.src.path().join("폴더/sub")).unwrap();
    copy_these(&mut e, &["폴더"]);
    let file = e.dst.path().join("폴더/sub/new");
    // deep inside: the folder's own time says nothing of it
    fs::write(&file, "n").unwrap();
    let shown = ask(&mut e);
    assert!(shown.contains("1개 중 0개"), "{shown}");
    assert!(shown.contains("그 뒤에 바뀌었을 수 있음"), "{shown}");
    later(1000);
    e.app.palette_guard_until = None;
    press(&mut e.app, KeyCode::Enter);
    assert!(e.dst.path().join("폴더/inner.txt").exists());
    assert_eq!(sent(&e), 0);
    fs::remove_file(&file).unwrap();
    let shown = ask(&mut e);
    assert!(shown.contains("1개 중 1개"), "{shown}");
    assert!(shown.contains("파일 3B"), "{shown}");
    run(&mut e);
    assert!(!e.dst.path().join("폴더").exists());
    assert!(e.src.path().join("폴더/inner.txt").exists());
}

#[test]
fn journal_undo_a_copy_skips_what_changed_and_what_it_replaced() {
    let mut e = env();
    use_fake_time(&mut e.app);
    fs::write(e.dst.path().join("한's.txt"), "older").unwrap();
    select(&mut e.app, &["a b.txt", "한's.txt"]);
    press(&mut e.app, KeyCode::F(5));
    press(&mut e.app, KeyCode::Enter);
    let start = Instant::now();
    while !matches!(e.app.dialog, Some((_, PendingAction::Conflict))) {
        assert!(start.elapsed() < Duration::from_secs(30), "conflict");
        e.app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
    later(1000);
    press(&mut e.app, KeyCode::Char('o'));
    wait_idle(&mut e.app);
    settle(&mut e.app);
    assert_eq!(read(e.dst.path().join("한's.txt")), "x");
    fs::write(e.dst.path().join("a b.txt"), "edited since").unwrap();
    let shown = ask(&mut e);
    assert!(shown.contains("2개 중 0개"), "{shown}");
    assert!(shown.contains("덮어쓴 파일은 되돌릴 수 없음"), "{shown}");
    assert!(shown.contains("그 뒤에 바뀜"), "{shown}");
    assert_eq!(sent(&e), 0);
}

#[test]
fn journal_undo_a_copy_where_there_is_no_trash_keeps_it() {
    let mut e = env();
    use_fake_time(&mut e.app);
    copy_these(&mut e, &["a b.txt"]);
    let at = e.app.panels[1].cwd.join("a b.txt");
    let why = crate::recycle::may_have_no_trash().to_string();
    e.fake.fail_paths.lock().unwrap().insert(at, why);
    ask(&mut e);
    run(&mut e);
    assert_eq!(
        read(e.dst.path().join("a b.txt")),
        "12345",
        "never for good"
    );
    let status = e.app.status.clone().unwrap();
    assert!(status.contains("휴지통이 없는 곳"), "{status}");
    assert_eq!(back_of(&mut e), [Back::No]);
}

/// The red box of a copy gives every skipped item its reason, in a list that
/// scrolls, and keeps its answer on a narrow screen.
#[test]
fn journal_undo_the_red_box_of_a_copy_lists_the_skipped() {
    let mut e = env();
    use_fake_time(&mut e.app);
    let names: Vec<String> = (0..30).map(|n| format!("긴 이름 '{n:02}'.txt")).collect();
    for name in &names {
        fs::write(e.src.path().join(name), "x").unwrap();
    }
    e.app.reload_both();
    settle(&mut e.app);
    press_mods(&mut e.app, KeyCode::Char('a'), KeyModifiers::CONTROL);
    press(&mut e.app, KeyCode::F(5));
    press(&mut e.app, KeyCode::Enter);
    wait_idle(&mut e.app);
    settle(&mut e.app);
    for name in &names[1..] {
        fs::write(e.dst.path().join(name), "edited").unwrap();
    }
    let shown = ask(&mut e);
    assert!(shown.contains("그 뒤에 바뀜"), "{shown}");
    assert!(shown.contains("↑↓ 1–"), "{shown}");
    for (w, h) in [(100, 30), (44, 16)] {
        let shown = screen(&mut e, w, h);
        assert!(shown.contains("되돌리기 ]"), "{w}x{h}: {shown}");
        assert!(shown.contains("취소 ]"), "{w}x{h}: {shown}");
    }
    press(&mut e.app, KeyCode::End);
    assert!(e.app.dialog.is_some(), "the list takes the key");
}

// ---- permissions and owners ----

#[cfg(unix)]
mod perms {
    use super::*;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    fn mode(p: &std::path::Path) -> u32 {
        fs::metadata(p).unwrap().permissions().mode() & 0o7777
    }

    fn set_mode(p: &std::path::Path, mode: u32) {
        fs::set_permissions(p, fs::Permissions::from_mode(mode)).unwrap();
    }

    /// Answer the dialog `action` opens with `text`, and wait for the change.
    fn change(e: &mut Env, action: Action, names: &[&str], text: &str) {
        select(&mut e.app, names);
        e.app.panel_action(action);
        for _ in 0..40 {
            press(&mut e.app, KeyCode::Delete);
            press(&mut e.app, KeyCode::Backspace);
        }
        type_str(&mut e.app, text);
        press(&mut e.app, KeyCode::Enter);
        let start = Instant::now();
        while e.app.perm.is_some() {
            assert!(start.elapsed() < Duration::from_secs(30), "perm");
            e.app.tick();
            std::thread::sleep(Duration::from_millis(2));
        }
        settle(&mut e.app);
    }

    #[test]
    fn journal_undo_a_chmod_puts_the_old_modes_back() {
        let mut e = env();
        use_fake_time(&mut e.app);
        let (a, b) = (e.src.path().join("a b.txt"), e.src.path().join("한's.txt"));
        set_mode(&a, 0o644);
        set_mode(&b, 0o640);
        change(&mut e, Action::Chmod, &["a b.txt", "한's.txt"], "600");
        let got = one(&mut e);
        assert_eq!(got.op, Op::Chmod);
        let mut modes: Vec<_> = got.items.iter().map(|i| (i.mode_was, i.mode_now)).collect();
        modes.sort();
        assert_eq!(
            modes,
            [(Some(0o640), Some(0o600)), (Some(0o644), Some(0o600))]
        );
        let shown = ask(&mut e);
        assert!(shown.contains("2개 중 2개"), "{shown}");
        assert!(shown.contains("권한을 되돌릴 것: 2개"), "{shown}");
        // what each has, and what it gets back
        assert!(shown.contains("- a b.txt: 0600 → 0644"), "{shown}");
        assert!(shown.contains("- 한's.txt: 0600 → 0640"), "{shown}");
        run(&mut e);
        assert_eq!((mode(&a), mode(&b)), (0o644, 0o640));
        assert_eq!(back_of(&mut e), [Back::Yes]);
    }

    #[test]
    fn journal_undo_a_chmod_that_was_changed_again_is_left() {
        let mut e = env();
        use_fake_time(&mut e.app);
        let a = e.src.path().join("a b.txt");
        set_mode(&a, 0o644);
        change(&mut e, Action::Chmod, &["a b.txt"], "600");
        set_mode(&a, 0o666);
        let shown = ask(&mut e);
        assert!(shown.contains("1개 중 0개"), "{shown}");
        assert!(shown.contains("그 뒤에 바뀜"), "{shown}");
        assert_eq!(mode(&a), 0o666);
    }

    #[test]
    fn journal_undo_a_recursive_chmod_is_recorded_and_cannot_be_undone() {
        let mut e = env();
        use_fake_time(&mut e.app);
        change(&mut e, Action::Chmod, &["폴더"], "700 -R");
        let got = one(&mut e);
        assert_eq!(names(&got), ["폴더"]);
        assert!(got.items[0].recursive && got.items[0].ok());
        ask(&mut e);
        assert!(e.app.dialog.is_none());
        let said = e.app.status.clone().unwrap();
        assert!(said.contains("하위 항목의 이전 값을 모름"), "{said}");
    }

    #[test]
    fn journal_undo_the_execute_toggle_is_a_permission_change() {
        let mut e = env();
        use_fake_time(&mut e.app);
        let a = e.src.path().join("a b.txt");
        set_mode(&a, 0o644);
        cursor_to(&mut e.app, "a b.txt");
        e.app.panel_action(Action::ToggleExec);
        let start = Instant::now();
        while e.app.perm.is_some() {
            assert!(start.elapsed() < Duration::from_secs(30), "perm");
            e.app.tick();
            std::thread::sleep(Duration::from_millis(2));
        }
        settle(&mut e.app);
        assert_eq!(mode(&a), 0o755);
        ask(&mut e);
        run(&mut e);
        assert_eq!(mode(&a), 0o644);
    }

    /// Needs a second group the test user is in; without one there is nothing
    /// it may chown to.
    #[test]
    fn journal_undo_a_chown_gives_the_old_group_back() {
        let mut groups = vec![0 as libc::gid_t; 256];
        // SAFETY: the buffer holds as many as it is said to
        let n = unsafe { libc::getgroups(groups.len() as libc::c_int, groups.as_mut_ptr()) };
        groups.truncate(n.max(0) as usize);
        let mut e = env();
        use_fake_time(&mut e.app);
        let a = e.src.path().join("a b.txt");
        let was = fs::metadata(&a).unwrap().gid();
        let Some(other) = groups.into_iter().find(|&g| g != was) else {
            eprintln!("skipped: the test user is in one group only");
            return;
        };
        change(&mut e, Action::Chown, &["a b.txt"], &format!(":{other}"));
        assert_eq!(fs::metadata(&a).unwrap().gid(), other);
        let got = one(&mut e);
        assert_eq!(got.op, Op::Chown);
        assert_eq!(got.items[0].owner_was.map(|o| o.1), Some(was));
        assert_eq!(got.items[0].owner_now.map(|o| o.1), Some(other));
        let shown = ask(&mut e);
        let user = crate::panel::owner_for(fs::metadata(&a).unwrap().uid());
        let value = format!("- a b.txt: {user}:{other} → {user}:{was}");
        assert!(shown.contains(&value), "{value}: {shown}");
        run(&mut e);
        assert_eq!(fs::metadata(&a).unwrap().gid(), was);
    }
}

// ---- the trash view ----

/// Trash `a b.txt` unrecorded, then open the trash view on it.
fn in_the_trash_view(e: &mut Env) {
    e.app.settings.journal = false;
    trash_these(e, &["a b.txt"]);
    e.app.settings.journal = true;
    e.app.open_trash_view();
    wait_idle(&mut e.app);
    settle(&mut e.app);
}

fn leave_trash_view(e: &mut Env) {
    press(&mut e.app, KeyCode::Esc);
    settle(&mut e.app);
}

#[test]
fn journal_undo_a_restore_from_the_trash_view_goes_back() {
    let mut e = env();
    use_fake_time(&mut e.app);
    in_the_trash_view(&mut e);
    press(&mut e.app, KeyCode::Enter);
    wait_idle(&mut e.app);
    settle(&mut e.app);
    assert!(e.src.path().join("a b.txt").exists());
    let got = one(&mut e);
    assert_eq!((got.op, names(&got)), (Op::Restore, vec!["a b.txt".into()]));
    assert!(got.items[0].ino.is_some());
    leave_trash_view(&mut e);
    let before = sent(&e);
    let shown = ask(&mut e);
    assert!(shown.contains("휴지통으로 보낼 것: 1개"), "{shown}");
    run(&mut e);
    assert!(!e.src.path().join("a b.txt").exists());
    assert_eq!(sent(&e), before + 1);
    assert_eq!(e.fake.count(), 1);
}

#[test]
fn journal_undo_a_purge_of_the_trash_is_recorded_and_cannot() {
    let mut e = env();
    use_fake_time(&mut e.app);
    in_the_trash_view(&mut e);
    press(&mut e.app, KeyCode::F(8));
    press(&mut e.app, KeyCode::Char('y'));
    later(1000);
    e.app.palette_guard_until = None;
    press(&mut e.app, KeyCode::Enter);
    wait_idle(&mut e.app);
    settle(&mut e.app);
    assert_eq!(e.fake.count(), 0);
    let got = one(&mut e);
    assert_eq!((got.op, names(&got)), (Op::Purge, vec!["a b.txt".into()]));
    assert!(got.items[0].ok());
    leave_trash_view(&mut e);
    ask(&mut e);
    assert!(e.app.dialog.is_none());
    let said = e.app.status.clone().unwrap();
    assert!(said.contains("영구 삭제"), "{said}");
}

#[test]
fn journal_undo_a_copy_does_as_many_as_the_preview_said() {
    let mut e = env();
    use_fake_time(&mut e.app);
    copy_these(&mut e, &["a b.txt", "한's.txt"]);
    fs::write(e.dst.path().join("a b.txt"), "edited since").unwrap();
    let shown = ask(&mut e);
    assert!(
        shown.contains("2개 중 1개 되돌릴 수 있음, 1개 건너뜀"),
        "{shown}"
    );
    run(&mut e);
    assert_eq!(e.app.status.as_deref(), Some("되돌림: 1개"));
    assert_eq!(sent(&e), 1);
    assert_eq!(read(e.dst.path().join("a b.txt")), "edited since");
    assert_eq!(back_of(&mut e), [Back::Partly]);
}

/// An item of a copy is known by what landed, not by what is there when the
/// job ends.
#[test]
fn journal_undo_a_copy_replaced_while_the_job_still_ran_is_left() {
    let mut e = env();
    use_fake_time(&mut e.app);
    fs::write(e.dst.path().join("한's.txt"), "older").unwrap();
    select(&mut e.app, &["a b.txt", "한's.txt"]);
    press(&mut e.app, KeyCode::F(5));
    press(&mut e.app, KeyCode::Enter);
    let start = Instant::now();
    while !matches!(e.app.dialog, Some((_, PendingAction::Conflict))) {
        assert!(start.elapsed() < Duration::from_secs(30), "conflict");
        e.app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
    // saved as an editor saves: another file under the name
    let new = e.dst.path().join("new");
    fs::write(&new, "edits").unwrap();
    fs::rename(&new, e.dst.path().join("a b.txt")).unwrap();
    later(1000);
    press(&mut e.app, KeyCode::Char('o'));
    wait_idle(&mut e.app);
    settle(&mut e.app);
    let shown = ask(&mut e);
    assert!(shown.contains("2개 중 0개"), "{shown}");
    assert_eq!(sent(&e), 0);
    assert_eq!(read(e.dst.path().join("a b.txt")), "edits");
}

/// What is put into a restored folder before its record is written is not
/// taken for a part of it.
#[test]
fn journal_undo_a_restored_folder_is_counted_by_who_restored_it() {
    let mut e = env();
    use_fake_time(&mut e.app);
    e.app.settings.journal = false;
    trash_these(&mut e, &["폴더"]);
    e.app.settings.journal = true;
    e.app.open_trash_view();
    wait_idle(&mut e.app);
    settle(&mut e.app);
    press(&mut e.app, KeyCode::Enter);
    let start = Instant::now();
    let dir = e.src.path().join("폴더");
    // (the worker is through; the app has not heard of it yet)
    let task = e.app.task.take().unwrap();
    let result = task.rx.recv_timeout(Duration::from_secs(30)).unwrap();
    assert!(start.elapsed() < Duration::from_secs(30));
    fs::write(dir.join("mine.txt"), "work").unwrap();
    let (tx, rx) = mpsc::channel();
    tx.send(result).unwrap();
    e.app.task = Some(BgTask {
        rx,
        kind: task.kind,
    });
    wait_idle(&mut e.app);
    settle(&mut e.app);
    let got = one(&mut e);
    assert_eq!((got.items[0].files, got.items[0].bytes), (Some(1), Some(3)));
    leave_trash_view(&mut e);
    let shown = ask(&mut e);
    assert!(shown.contains("1개 중 0개"), "{shown}");
    assert!(dir.join("mine.txt").exists());
}

/// Too many to count in time: known as what it is, and not counted.
#[test]
fn journal_undo_a_restored_folder_may_go_uncounted() {
    let t = tempfile::tempdir().unwrap();
    fs::write(t.path().join("a"), "x").unwrap();
    let paths = [t.path().to_path_buf()];
    let look = super::super::journal_glue::look_at_restored_until;
    let got = look(&paths, &|| true).remove(0);
    assert!(got.ino.is_some());
    assert_eq!((got.files, got.bytes), (None, None));
    let got = look(&paths, &|| false).remove(0);
    assert_eq!((got.files, got.bytes), (Some(1), Some(1)));
}

#[test]
fn journal_undo_a_restored_folder_with_more_in_it_since_is_left() {
    let mut e = env();
    use_fake_time(&mut e.app);
    fs::create_dir(e.src.path().join("폴더/깊이")).unwrap();
    e.app.settings.journal = false;
    trash_these(&mut e, &["폴더"]);
    e.app.settings.journal = true;
    e.app.open_trash_view();
    wait_idle(&mut e.app);
    settle(&mut e.app);
    press(&mut e.app, KeyCode::Enter);
    wait_idle(&mut e.app);
    settle(&mut e.app);
    let got = one(&mut e);
    assert_eq!((got.items[0].files, got.items[0].bytes), (Some(1), Some(3)));
    leave_trash_view(&mut e);
    fs::write(e.src.path().join("폴더/깊이/new"), "work").unwrap();
    let before = sent(&e);
    let shown = ask(&mut e);
    assert!(shown.contains("1개 중 0개"), "{shown}");
    assert!(shown.contains("그 뒤에 바뀌었을 수 있음"), "{shown}");
    assert_eq!(sent(&e), before);
}

/// The red box names what goes to the trash.
#[test]
fn journal_undo_the_red_box_lists_what_goes_to_the_trash() {
    let mut e = env();
    use_fake_time(&mut e.app);
    let names: Vec<String> = (0..30).map(|n| format!("긴 이름 '{n:02}'.txt")).collect();
    for name in &names {
        fs::write(e.src.path().join(name), "x").unwrap();
    }
    e.app.reload_both();
    settle(&mut e.app);
    copy_these(
        &mut e,
        &names.iter().map(String::as_str).collect::<Vec<_>>(),
    );
    let shown = ask(&mut e);
    assert!(shown.contains("긴 이름 '00'.txt"), "{shown}");
    assert!(shown.contains("↑↓ 1–"), "{shown}");
    // (nothing was, and the record knows)
    assert!(!shown.contains("덮어써서"), "{shown}");
    press(&mut e.app, KeyCode::End);
    assert!(screen(&mut e, 120, 40).contains("긴 이름 '29'.txt"));
    // on a short screen the count stays
    for h in 7..16 {
        let shown = screen(&mut e, 80, h);
        if shown.contains("되돌리기 ]") {
            assert!(shown.contains("휴지통으로 보낼 것: 30개"), "{h}: {shown}");
        }
    }
}

/// The box for `entry`, as its lines and its list.
fn lines_of(entry: &Entry) -> (Vec<String>, Vec<String>) {
    let store = FakeTrash::new();
    let disk = crate::journal_undo::RealDisk;
    let plan = crate::journal_undo::plan_now(entry, &[], &disk, &store, None);
    super::super::journal_undo_glue::preview_lines(entry, &plan, None)
}

#[test]
fn journal_undo_the_red_box_says_when_the_copy_may_be_the_last() {
    let mut e = env();
    use_fake_time(&mut e.app);
    copy_these(&mut e, &["a b.txt", "한's.txt"]);
    fs::remove_file(e.src.path().join("한's.txt")).unwrap();
    let shown = ask(&mut e);
    for line in [
        "휴지통으로 보낼 것: 2개",
        "원본 없음 1개",
        "원본이 이제 없음: 1개 (복사본이 마지막일 수 있음)",
        "- 한's.txt — 원본이 이제 없음",
    ] {
        assert!(shown.contains(line), "{line}: {shown}");
    }
    assert!(!shown.contains("서버"), "{shown}");
    // the other source goes while the question is up
    fs::remove_file(e.src.path().join("a b.txt")).unwrap();
    run(&mut e);
    assert_eq!(read(e.dst.path().join("a b.txt")), "12345");
    assert!(!e.dst.path().join("한's.txt").exists());
    let said = e.app.status.clone().unwrap();
    assert!(said.contains("a b.txt: 바뀜: 원본이 이제 없음"), "{said}");
}

#[test]
fn journal_undo_the_box_of_a_copy_says_only_what_is_not_known() {
    use crate::journal::{Item, Place};
    let t = tempfile::tempdir().unwrap();
    let dir = crate::platform::canonicalize(t.path()).unwrap();
    fs::write(dir.join("a"), "x").unwrap();
    let mut item = Item::new("a", None);
    journal::look_at(&mut item, &dir.join("a"));
    let mut entry = Entry::new(Op::Copy);
    entry.src = Some(Place::new(Some("서버"), std::path::Path::new("/srv")));
    entry.dst = Some(Place::new(None, &dir));
    entry.items = vec![item];
    let said = lines_of(&entry).0.join("\n");
    assert!(
        said.contains("서버의 원본이 남아 있는지는 확인하지 않음"),
        "{said}"
    );
    assert!(!said.contains("원본이 이제 없음"), "{said}");
    assert!(!said.contains("덮어써서"), "{said}");
    // a version before, of a copy on this computer
    fs::create_dir(dir.join("from")).unwrap();
    fs::write(dir.join("from/a"), "x").unwrap();
    entry.src = Some(Place::new(None, &dir.join("from")));
    entry.knows_replaced = false;
    let said = lines_of(&entry).0.join("\n");
    assert!(
        said.contains("덮어써서 없어진 파일은 돌아오지 않음"),
        "{said}"
    );
    assert!(!said.contains("서버"), "{said}");
}

/// `u` again while the record is still being looked at does nothing.
#[test]
fn journal_undo_one_preview_at_a_time() {
    let mut e = env();
    use_fake_time(&mut e.app);
    copy_these(&mut e, &["a b.txt"]);
    assert!(e.app.flush_journal(LONG));
    open_window(&mut e);
    later(1000);
    press(&mut e.app, KeyCode::Char('u'));
    assert!(e.app.busy(), "a preview counts");
    press(&mut e.app, KeyCode::Char('u'));
    assert_eq!(e.app.status.as_deref(), Some("작업 진행 중"));
    let start = Instant::now();
    while e.app.journal_preview.is_some() {
        assert!(start.elapsed() < Duration::from_secs(30), "preview");
        e.app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(!e.app.busy());
    assert!(e.app.dialog.is_some());
}

#[cfg(unix)]
#[path = "journal_undo_server_tests.rs"]
mod server;
