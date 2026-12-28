//! HDIR-347: favorites follow hdir's own renames and moves, and what another
//! hdir writes is read and kept.

use super::*;
use crate::places::{HotEntry, Hotlist};

const LONG: Duration = Duration::from_secs(30);

fn with_config(app: &mut App, cfg: &TempDir) {
    app.configure(Some(cfg.path().to_path_buf()), None);
}

/// The folder of the left panel, as favorites are written.
fn here(app: &App) -> PathBuf {
    crate::platform::shown_path(&app.panels[0].cwd)
}

fn add(app: &mut App, path: &Path, label: Option<&str>) {
    assert!(app.favorites.add(path, label));
    app.save_favorites();
    assert!(app.flush_favorites(LONG));
}

fn on_disk(cfg: &TempDir) -> Vec<PathBuf> {
    let list = crate::places::load_favorites(Some(cfg.path())).0;
    list.places().into_iter().map(|(p, _)| p).collect()
}

fn tick_until(app: &mut App, what: &str, ok: impl Fn(&App) -> bool) {
    let start = Instant::now();
    while !ok(app) {
        assert!(
            start.elapsed() < LONG,
            "{what} timed out: {:?}",
            app.favorites
        );
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn rename_cursor(app: &mut App, to: &str) {
    press(app, KeyCode::F(2));
    for _ in 0..20 {
        press(app, KeyCode::Backspace);
    }
    type_str(app, to);
    press(app, KeyCode::Enter);
    wait_idle(app);
    settle(app);
}

fn undo(app: &mut App) {
    press_mods(app, KeyCode::Char('z'), KeyModifiers::CONTROL);
    wait_idle(app);
    settle(app);
}

#[test]
fn a_renamed_folder_keeps_its_favorites_and_undo_takes_them_back() {
    let (t, mut app) = fixture();
    let _keep = t;
    let cfg = tempfile::tempdir().unwrap();
    with_config(&mut app, &cfg);
    let root = here(&app);
    let old = [
        root.join("adir"),
        root.join("adir").join("in it"),
        root.join("adir-2"),
    ];
    for p in &old {
        add(&mut app, p, None);
    }
    press(&mut app, KeyCode::Down); // adir
    rename_cursor(&mut app, "새 '폴더'");
    let moved = root.join("새 '폴더'");
    assert!(moved.is_dir(), "{:?}", app.status);
    let new = [moved.clone(), moved.join("in it"), root.join("adir-2")];
    assert_eq!(fav_paths(&app), new);
    assert!(app.flush_favorites(LONG));
    assert_eq!(on_disk(&cfg), new);
    undo(&mut app);
    assert!(root.join("adir").is_dir(), "{:?}", app.status);
    assert_eq!(fav_paths(&app), old);
    assert!(app.flush_favorites(LONG));
    assert_eq!(on_disk(&cfg), old);
}

#[test]
fn a_rename_that_fails_leaves_the_favorites() {
    let (t, mut app) = fixture();
    let _keep = t;
    let cfg = tempfile::tempdir().unwrap();
    with_config(&mut app, &cfg);
    let adir = here(&app).join("adir");
    add(&mut app, &adir, None);
    press(&mut app, KeyCode::Down); // adir
    rename_cursor(&mut app, "bdir"); // taken
    assert_eq!(fav_paths(&app), std::slice::from_ref(&adir));
    assert_eq!(on_disk(&cfg), [adir]);
}

#[test]
fn a_moved_folder_keeps_its_favorite_and_undo_takes_it_back() {
    let (tmp, mut app) = fixture_job();
    fs::create_dir(tmp.path().join("src").join("폴 더")).unwrap();
    app.panels[0].reload();
    settle(&mut app);
    let cfg = tempfile::tempdir().unwrap();
    with_config(&mut app, &cfg);
    let old = here(&app).join("폴 더");
    let new = crate::platform::shown_path(&app.panels[1].cwd).join("폴 더");
    add(&mut app, &old, Some("F"));
    press(&mut app, KeyCode::Down); // the folder
    press(&mut app, KeyCode::F(6));
    press(&mut app, KeyCode::Enter);
    wait_job(&mut app);
    assert!(new.is_dir(), "{:?}", app.status);
    assert_eq!(app.favorites.entries(), [HotEntry::dir(&new, Some("F"))]);
    assert!(app.flush_favorites(LONG));
    assert_eq!(on_disk(&cfg), [new]);
    undo(&mut app);
    assert_eq!(app.favorites.entries(), [HotEntry::dir(&old, Some("F"))]);
    assert!(app.flush_favorites(LONG));
    assert_eq!(on_disk(&cfg), [old]);
}

/// The next undo stops half way: the folder stays under a temporary name. The
/// one after it is a real one again. (A folder at the old name is what has the
/// undo ask about a change of case.) `change` renames or moves `old` to `new`.
fn undo_stranded_then_again(change: fn(&mut App), new: fn(&App) -> PathBuf) {
    use std::sync::Arc;
    fn half_way(from: &Path, _to: &Path) -> Option<std::io::Result<()>> {
        fs::rename(from, crate::fs_ops::temp_sibling(from)).unwrap();
        Some(Err(std::io::Error::other("no")))
    }
    let (tmp, mut app) = fixture_job();
    let name = "폴 더 'a'";
    fs::create_dir(tmp.path().join("src").join(name)).unwrap();
    app.panels[0].reload();
    settle(&mut app);
    let cfg = tempfile::tempdir().unwrap();
    with_config(&mut app, &cfg);
    let old = here(&app).join(name);
    let new = new(&app);
    let label = Some("별 '라벨'");
    add(&mut app, &old, label);
    press(&mut app, KeyCode::Down); // the folder
    change(&mut app);
    assert!(new.is_dir() && !old.exists(), "{:?}", app.status);
    assert_eq!(app.favorites.entries(), [HotEntry::dir(&new, label)]);

    fs::create_dir(&old).unwrap();
    let real = Arc::clone(&app.undo_runner);
    app.undo_runner = Arc::new(|op| crate::undo::apply_with_recase(op, &half_way));
    undo(&mut app);
    let places = app.favorites.places();
    let stuck = places[0].0.clone();
    let stuck_name = stuck.file_name().unwrap().to_string_lossy();
    assert!(stuck_name.starts_with(".hdir-tmp-"), "{stuck:?}");
    assert!(stuck.is_dir() && !new.exists(), "{:?}", app.status);
    assert_eq!(app.favorites.entries(), [HotEntry::dir(&stuck, label)]);
    tick_until(&mut app, "the names left behind", |a| a.dialog.is_some());
    press(&mut app, KeyCode::Esc);
    assert!(app.dialog.is_none());

    fs::remove_dir(&old).unwrap();
    app.undo_runner = real;
    undo(&mut app);
    assert!(old.is_dir() && !stuck.exists(), "{:?}", app.status);
    assert_eq!(app.favorites.entries(), [HotEntry::dir(&old, label)]);
    assert!(app.flush_favorites(LONG));
    let disk = crate::places::load_favorites(Some(cfg.path())).0;
    assert_eq!(disk.entries(), [HotEntry::dir(&old, label)]);
}

#[test]
fn a_favorite_comes_back_after_a_rename_undone_in_two_steps() {
    undo_stranded_then_again(
        |app| rename_cursor(app, "새 '폴더'"),
        |app| here(app).join("새 '폴더'"),
    );
}

#[test]
fn a_favorite_comes_back_after_a_move_undone_in_two_steps() {
    undo_stranded_then_again(
        |app| {
            press(app, KeyCode::F(6));
            press(app, KeyCode::Enter);
            wait_job(app);
        },
        |app| crate::platform::shown_path(&app.panels[1].cwd).join("폴 더 'a'"),
    );
}

#[test]
fn what_another_hdir_added_is_seen_when_the_window_is_back_or_the_list_opens() {
    let (t, mut one) = fixture();
    let _keep = t;
    let (t2, mut two) = fixture();
    let _keep2 = t2;
    let cfg = tempfile::tempdir().unwrap();
    with_config(&mut one, &cfg);
    with_config(&mut two, &cfg);
    let first = here(&two).join("adir");
    add(&mut two, &first, None);
    assert!(!one.handle_event(Event::FocusGained));
    tick_until(&mut one, "focus", |a| a.favorites.contains(&first));
    let second = here(&two).join("bdir");
    add(&mut two, &second, Some("둘째"));
    press(&mut one, KeyCode::F(11));
    tick_until(&mut one, "open list", |a| a.favorites.contains(&second));
    let menu = &one.menu.as_ref().expect("the list stays open").menu;
    assert_eq!(menu.items.len(), 3, "{:?}", menu.items);
    assert_eq!(menu.items[2], "2 둘째");
}

#[test]
fn two_hdir_change_the_list_and_nothing_is_lost_or_brought_back() {
    let (t, mut one) = fixture();
    let _keep = t;
    let (t2, mut two) = fixture();
    let _keep2 = t2;
    let cfg = tempfile::tempdir().unwrap();
    let root = here(&one);
    let at = |n: &str| root.join(n);
    let start = Hotlist::from_entries(vec![
        HotEntry::dir(at("a"), Some("A")),
        HotEntry::Separator,
        HotEntry::dir(at("b"), None),
    ]);
    crate::places::save_favorites(cfg.path(), &start).unwrap();
    with_config(&mut one, &cfg);
    with_config(&mut two, &cfg);
    add(&mut one, &at("one"), Some("1"));
    add(&mut two, &at("two"), None);
    let list = || crate::places::load_favorites(Some(cfg.path())).0;
    let mut want = start.entries().to_vec();
    want.push(HotEntry::dir(at("one"), Some("1")));
    want.push(HotEntry::dir(at("two"), None));
    let got = list();
    assert_eq!(got.len(), want.len(), "{got:?}");
    assert_eq!(got.entries()[..3], want[..3], "order, label, separator");
    for e in &want {
        assert!(e.is_separator() || got.entries().contains(e), "{got:?}");
    }
    // one removes `a`; two, which still shows it, saves afterwards
    one.open_favorites(1);
    one.delete_favorite(1);
    one.menu = None;
    assert!(one.flush_favorites(LONG));
    assert!(!list().contains(&at("a")), "{:?}", list());
    add(&mut two, &at("late"), None);
    let got = on_disk(&cfg);
    assert!(!got.contains(&at("a")), "{got:?}");
    for n in ["b", "one", "two", "late"] {
        assert!(got.contains(&at(n)), "{n}: {got:?}");
    }
}

#[test]
fn a_save_that_cannot_lock_is_said_and_done_by_the_next_one() {
    let (t, mut app) = fixture();
    let _keep = t;
    let cfg = tempfile::tempdir().unwrap();
    with_config(&mut app, &cfg);
    let root = here(&app);
    let held = crate::favsync::lock(cfg.path(), Duration::ZERO, &mut || {}).unwrap();
    assert!(app.favorites.add(&root.join("adir"), None));
    app.save_favorites();
    // (short: the lock stays held through the last try too)
    let short = Duration::from_secs(1);
    assert!(!app.flush_favorites(short), "quitting now says so");
    assert!(on_disk(&cfg).is_empty());
    tick_until(&mut app, "the message", |a| {
        a.status.as_deref().is_some_and(|s| s.contains("저장 실패"))
    });
    drop(held);
    add(&mut app, &root.join("bdir"), None);
    assert_eq!(on_disk(&cfg), [root.join("adir"), root.join("bdir")]);
}

/// A change whose save gave up at the lock, which the caller still holds.
fn save_behind_a_lock(app: &mut App, cfg: &TempDir, path: &Path) -> crate::file_lock::FileLock {
    let held = crate::favsync::lock(cfg.path(), Duration::ZERO, &mut || {}).unwrap();
    assert!(app.favorites.add(path, None));
    app.save_favorites();
    let start = Instant::now();
    while app.favorites_saving() {
        assert!(start.elapsed() < LONG, "the save did not give up");
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(app.favorites_unsaved());
    held
}

#[test]
fn the_last_flush_tries_a_failed_save_again_and_waits_longer_for_the_lock() {
    use std::sync::{Arc, atomic::Ordering, mpsc};
    let (t, mut app) = fixture();
    let _keep = t;
    let cfg = tempfile::tempdir().unwrap();
    with_config(&mut app, &cfg);
    let path = here(&app).join("adir");
    let held = save_behind_a_lock(&mut app, &cfg, &path);
    let pending = Arc::clone(&app.fav_pending);
    let (done, stop) = mpsc::channel::<()>();
    // lets go once the flush has sent its try, later than a normal save waits
    let other = std::thread::spawn(move || {
        while pending.load(Ordering::SeqCst) == 0 {
            if stop.recv_timeout(Duration::from_millis(1)) != Err(mpsc::RecvTimeoutError::Timeout) {
                break;
            }
        }
        std::thread::sleep(2 * crate::favsync::LOCK_WAIT);
        drop(held);
    });
    let saved = app.flush_favorites(LONG);
    drop(done);
    other.join().unwrap();
    assert!(saved);
    assert_eq!(on_disk(&cfg), [path]);
}

#[test]
fn the_last_flush_gives_up_in_time_on_a_lock_that_stays_held() {
    let (t, mut app) = fixture();
    let _keep = t;
    let cfg = tempfile::tempdir().unwrap();
    with_config(&mut app, &cfg);
    let path = here(&app).join("adir");
    let held = save_behind_a_lock(&mut app, &cfg, &path);
    let max = Duration::from_secs(1);
    let start = Instant::now();
    assert!(!app.flush_favorites(max));
    let took = start.elapsed();
    assert!(took < max + Duration::from_secs(5), "{took:?}");
    // (it did try again: a try waits at least as long as a save)
    assert!(took >= crate::favsync::LOCK_WAIT, "{took:?}");
    assert!(!crate::places::favorites_file(cfg.path()).exists());
    drop(held);
}

/// The end waits for favorites twice (before and after the jobs): the one
/// more try with a long wait is made once, not at each.
#[test]
fn the_end_tries_again_once_for_all_its_waits() {
    let (t, mut app) = fixture();
    let _keep = t;
    let cfg = tempfile::tempdir().unwrap();
    with_config(&mut app, &cfg);
    let path = here(&app).join("adir");
    let held = save_behind_a_lock(&mut app, &cfg, &path);
    assert!(!app.flush_favorites(Duration::from_secs(1)));
    // a second try would wait for the lock about as long as LONG
    let start = Instant::now();
    assert!(!app.flush_favorites(LONG));
    let took = start.elapsed();
    assert!(took < LONG / 2, "{took:?}");
    assert!(!crate::places::favorites_file(cfg.path()).exists());
    drop(held);
}

#[test]
fn a_move_under_a_dialog_redraws_the_list_once_the_dialog_is_gone() {
    let (t, mut app) = fixture();
    let _keep = t;
    let cfg = tempfile::tempdir().unwrap();
    with_config(&mut app, &cfg);
    let root = here(&app);
    let old = root.join("adir");
    add(&mut app, &old, None);
    press(&mut app, KeyCode::F(11));
    let items = |a: &App| a.menu.as_ref().expect("the list").menu.items.clone();
    let before = items(&app);
    app.dialog = Some((
        Dialog::input_optional("t", "l", ""),
        PendingAction::FavoriteLabel {
            target: HotEntry::dir(&old, None),
            row: 1,
        },
    ));
    app.follow_favorites(vec![(old, root.join("moved"))]);
    assert_eq!(items(&app), before);
    app.dialog = None;
    assert!(app.tick(), "to be drawn");
    assert!(items(&app)[1].contains("moved"), "{:?}", items(&app));
    assert!(app.flush_favorites(LONG));
}

/// F11, the first favorite, F2, and the label typed but not yet entered.
fn type_label(app: &mut App, label: &str) {
    press(app, KeyCode::F(11));
    press(app, KeyCode::Down);
    press(app, KeyCode::F(2));
    assert!(matches!(
        app.dialog,
        Some((_, PendingAction::FavoriteLabel { .. }))
    ));
    type_str(app, label);
}

#[test]
fn a_label_typed_while_its_folder_moved_goes_to_the_moved_one() {
    let (t, mut app) = fixture();
    let _keep = t;
    let cfg = tempfile::tempdir().unwrap();
    with_config(&mut app, &cfg);
    let root = here(&app);
    let (old, moved) = (root.join("adir"), root.join("옮긴 '곳'"));
    add(&mut app, &old, None);
    type_label(&mut app, "이름 '하나'");
    app.follow_favorites(vec![(old, moved.clone())]);
    press(&mut app, KeyCode::Enter);
    let want = [HotEntry::dir(&moved, Some("이름 '하나'"))];
    assert_eq!(app.favorites.entries(), want, "{:?}", app.status);
    assert!(app.flush_favorites(LONG));
    let disk = crate::places::load_favorites(Some(cfg.path())).0;
    assert_eq!(disk.entries(), want);
}

#[test]
fn a_label_for_a_favorite_that_is_gone_is_said_not_saved() {
    let (t, mut app) = fixture();
    let _keep = t;
    let cfg = tempfile::tempdir().unwrap();
    with_config(&mut app, &cfg);
    let adir = here(&app).join("adir");
    add(&mut app, &adir, None);
    type_label(&mut app, "x");
    app.favorites = Hotlist::default();
    press(&mut app, KeyCode::Enter);
    assert!(
        app.status
            .as_deref()
            .is_some_and(|s| s.contains("저장하지 않음")),
        "{:?}",
        app.status
    );
    assert!(app.menu.is_some(), "back to the list");
}

/// The quit question parks the dialog that was open.
#[test]
fn what_a_parked_favorites_dialog_is_to_add_follows_a_move() {
    let (t, mut app) = fixture();
    let _keep = t;
    let root = here(&app);
    let (old, moved) = (root.join("adir"), root.join("moved"));
    let parked = |a: &App| {
        let under = a.under_quit.as_ref().expect("covered");
        under.dialog.as_ref().expect("the dialog").1.clone()
    };
    let ask = |a: &mut App, action: PendingAction| {
        a.dialog = Some((Dialog::input_optional("t", "l", ""), action));
        a.cover_input();
    };
    ask(
        &mut app,
        PendingAction::FavoriteAdd {
            path: old.join("한 글"),
            row: 0,
        },
    );
    app.follow_favorites(vec![(old.clone(), moved.clone())]);
    assert_eq!(
        parked(&app),
        PendingAction::FavoriteAdd {
            path: moved.join("한 글"),
            row: 0,
        }
    );
    ask(
        &mut app,
        PendingAction::FavoritePairAdd {
            left: old.clone(),
            right: root.join("adir-2"),
            row: 0,
        },
    );
    app.follow_favorites(vec![(old, moved.clone())]);
    assert_eq!(
        parked(&app),
        PendingAction::FavoritePairAdd {
            left: moved,
            right: root.join("adir-2"),
            row: 0,
        }
    );
}
