//! HDIR-502: deleting a folder that is, or holds, a favorite warns in the
//! question and takes those favorites out once the folder is really gone.

use super::*;
use crate::places::HotEntry;

const LONG: Duration = Duration::from_secs(30);
/// What the trash question says about the way back.
const NO_WAY_BACK: &str = "휴지통에서 되살려도 즐겨찾기는 돌아오지 않음";

struct Env {
    app: App,
    root: PathBuf,
    cfg: TempDir,
    fake: Fake,
    _t: TempDir,
    _home: TempDir,
}

/// Root: adir/{sub, deep/er}, adir-2, bdir, f.txt.
fn env() -> Env {
    let (t, mut app, fake) = fixture_trash();
    for d in ["adir/sub", "adir/deep/er", "adir-2", "bdir"] {
        fs::create_dir_all(t.path().join(d)).unwrap();
    }
    app.panels[0].reload();
    let cfg = tempfile::tempdir().unwrap();
    app.configure(Some(cfg.path().to_path_buf()), None);
    let home = tempfile::tempdir().unwrap();
    app.home_dir = Some(home.path().to_path_buf());
    let root = crate::platform::shown_path(&app.panels[0].cwd);
    Env {
        app,
        root,
        cfg,
        fake,
        _t: t,
        _home: home,
    }
}

impl Env {
    fn favorite(&mut self, rel: &str, label: Option<&str>) {
        assert!(self.app.favorites.add(&self.root.join(rel), label));
    }

    /// The favorites as they are, written out.
    fn save(&mut self) -> String {
        self.app.save_favorites();
        assert!(self.app.flush_favorites(LONG));
        self.file()
    }

    fn file(&self) -> String {
        fs::read_to_string(self.cfg.path().join("favorites.toml")).unwrap()
    }

    fn on_disk(&mut self) -> Vec<PathBuf> {
        let list = saved(&mut self.app, &self.cfg);
        list.places().into_iter().map(|(p, _)| p).collect()
    }

    fn at(&self, rels: &[&str]) -> Vec<PathBuf> {
        rels.iter().map(|r| self.root.join(r)).collect()
    }

    /// Favorites in adir (three) and beside it (two).
    fn with_favorites(mut self) -> Self {
        self.favorite("adir", Some("프로젝트"));
        self.favorite("adir/sub", None);
        let (l, r) = (self.root.join("bdir"), self.root.join("adir/deep/er"));
        assert!(self.app.favorites.add_pair(&l, &r, Some("logs")));
        self.favorite("adir-2", None);
        self.favorite("bdir", None);
        self.save();
        self
    }
}

/// Ticks until the favorites are `want`.
fn until(app: &mut App, want: &[PathBuf]) {
    let start = Instant::now();
    while fav_paths(app) != want {
        assert!(start.elapsed() < LONG, "{:?}", app.favorites);
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// The delete is over and whatever it asked of the disk has answered.
fn done(app: &mut App) {
    wait_idle(app);
    let start = Instant::now();
    while !app.fav_gone.is_empty() {
        assert!(start.elapsed() < LONG, "the look at the favorites hangs");
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn message(app: &App) -> Vec<String> {
    match &app.dialog {
        Some((Dialog::Confirm { message, .. } | Dialog::Choice { message, .. }, _)) => {
            message.clone()
        }
        other => panic!("no question: {other:?}"),
    }
}

/// The highlighted button, the message and the buttons of the red question.
fn asked(app: &App) -> (usize, Vec<String>, Vec<String>) {
    match &app.dialog {
        Some((
            Dialog::Choice {
                danger: true,
                selected,
                message,
                options,
                ..
            },
            _,
        )) => (*selected, message.clone(), options.clone()),
        other => panic!("no red question: {other:?}"),
    }
}

/// Yes to a question about a delete, red or not.
fn agree(app: &mut App) {
    if matches!(app.dialog, Some((Dialog::Choice { .. }, _))) {
        perm_delete::use_fake_time(app);
        press(app, KeyCode::Char('y'));
        perm_delete::later(1000);
    }
    press(app, KeyCode::Enter);
}

const WARNING: &str = "즐겨찾기 3개가 이 안에 있음: 프로젝트, sub, logs — 지우면 즐겨찾기에서도 뺌";

#[test]
fn f8_warns_in_red_and_yes_takes_the_favorites_out_and_saves_once() {
    let mut e = env().with_favorites();
    cursor_to(&mut e.app, "adir");
    press(&mut e.app, KeyCode::F(8));
    let (selected, message, buttons) = asked(&e.app);
    assert_eq!(selected, 1, "Cancel is highlighted");
    assert_eq!(message, [WARNING, NO_WAY_BACK, "adir"]);
    assert_eq!(buttons, ["휴지통으로", "취소"]);
    let seq = e.app.fav_seq;
    agree(&mut e.app);
    let left = e.at(&["adir-2", "bdir"]);
    until(&mut e.app, &left);
    done(&mut e.app);
    assert_eq!(e.app.fav_seq, seq + 1, "one save");
    assert_eq!(e.on_disk(), left);
    assert_eq!(e.app.status.as_deref(), Some("휴지통: 1개"), "the report");
}

#[test]
fn no_keeps_every_favorite_and_the_file() {
    let mut e = env().with_favorites();
    let before = e.file();
    let all = fav_paths(&e.app);
    cursor_to(&mut e.app, "adir");
    press(&mut e.app, KeyCode::F(8));
    press(&mut e.app, KeyCode::Char('n'));
    assert!(e.app.dialog.is_none() && e.app.task.is_none());
    done(&mut e.app);
    assert_eq!(fav_paths(&e.app), all);
    assert_eq!(e.file(), before);
}

#[test]
fn shift_f8_warns_keeps_cancel_as_default_and_yes_takes_them_out() {
    let mut e = env().with_favorites();
    let all = fav_paths(&e.app);
    cursor_to(&mut e.app, "adir");
    perm_delete::use_fake_time(&mut e.app);
    shift(&mut e.app, KeyCode::F(8));
    let (selected, message) = red_question(&e.app);
    assert_eq!(selected, 1, "Cancel is highlighted");
    assert_eq!(message[1], WARNING);
    assert_eq!(message[2], "adir/");
    assert!(!message.iter().any(|l| l == NO_WAY_BACK));
    press(&mut e.app, KeyCode::Enter);
    assert!(e.app.dialog.is_none());
    done(&mut e.app);
    assert_eq!(fav_paths(&e.app), all);
    assert!(e.root.join("adir").is_dir());

    shift(&mut e.app, KeyCode::F(8));
    wait_until("the records", || {
        e.app.tick();
        e.app.perm_ready()
    });
    answer_delete(&mut e.app);
    let left = e.at(&["adir-2", "bdir"]);
    until(&mut e.app, &left);
    done(&mut e.app);
    assert!(!e.root.join("adir").exists());
    assert_eq!(e.on_disk(), left);
    let status = e.app.status.clone().unwrap();
    assert!(status.contains("삭제"), "{status}");
}

#[test]
fn what_the_trash_refused_keeps_its_favorites() {
    let mut e = env();
    e.favorite("adir/sub", None);
    e.favorite("bdir", None);
    e.save();
    e.fake
        .fail_paths
        .lock()
        .unwrap()
        .insert(e.app.panels[0].cwd.join("bdir"), "거절".into());
    cursor_to(&mut e.app, "adir");
    press(&mut e.app, KeyCode::Char(' '));
    cursor_to(&mut e.app, "bdir");
    press(&mut e.app, KeyCode::Char(' '));
    press(&mut e.app, KeyCode::F(8));
    assert!(message(&e.app)[0].starts_with("즐겨찾기 2개"));
    agree(&mut e.app);
    let left = e.at(&["bdir"]);
    until(&mut e.app, &left);
    done(&mut e.app);
    assert!(e.root.join("bdir").is_dir());
    assert_eq!(e.on_disk(), left);
    let status = e.app.status.clone().unwrap();
    assert!(status.starts_with("휴지통: 1개, 실패 1개"), "{status}");
}

#[cfg(unix)]
#[test]
fn a_folder_that_went_only_in_part_keeps_the_favorites_of_what_is_left() {
    use std::os::unix::fs::PermissionsExt;
    // SAFETY: geteuid has no preconditions.
    if unsafe { libc::geteuid() } == 0 {
        return; // root deletes it all
    }
    let mut e = env();
    let locked = e.root.join("adir/deep");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o555)).unwrap();
    e.favorite("adir-2", None);
    e.favorite("adir/deep/er", None);
    e.save();
    cursor_to(&mut e.app, "adir");
    press(&mut e.app, KeyCode::Char(' '));
    cursor_to(&mut e.app, "adir-2");
    press(&mut e.app, KeyCode::Char(' '));
    shift(&mut e.app, KeyCode::F(8));
    wait_until("the records", || {
        e.app.tick();
        e.app.perm_ready()
    });
    answer_delete(&mut e.app);
    let left = e.at(&["adir/deep/er"]);
    until(&mut e.app, &left);
    done(&mut e.app);
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(e.root.join("adir/deep/er").is_dir());
    assert_eq!(e.on_disk(), left);
}

#[test]
fn a_delete_with_no_favorite_in_it_asks_as_before() {
    for keys in [KeyModifiers::NONE, KeyModifiers::SHIFT] {
        let ask = |e: &mut Env| {
            cursor_to(&mut e.app, "adir");
            press_mods(&mut e.app, KeyCode::F(8), keys);
            e.app.dialog.as_ref().map(|d| d.0.clone()).unwrap()
        };
        let plain = ask(&mut env());
        let mut e = env();
        e.favorite("adir-2", None);
        e.favorite("bdir", None);
        e.save();
        assert_eq!(ask(&mut e), plain);
        assert!(!format!("{plain:?}").contains("즐겨찾기"));
    }
    let mut e = env();
    e.favorite("bdir", None);
    let before = e.save();
    let seq = e.app.fav_seq;
    cursor_to(&mut e.app, "adir");
    press(&mut e.app, KeyCode::F(8));
    press(&mut e.app, KeyCode::Enter);
    done(&mut e.app);
    assert_eq!(e.app.status.as_deref(), Some("휴지통: 1개"));
    assert_eq!((e.app.fav_seq, e.file()), (seq, before));
}

#[test]
fn three_names_are_shown_and_a_label_cannot_reach_the_screen_raw() {
    let mut e = env();
    let odd = HotEntry::Dir {
        path: e.root.join("adir"),
        label: Some("a\x1b[2Jb\nc\u{202e}d".into()),
    };
    let rest = ["adir/sub", "adir/deep", "adir/deep/er"];
    let rest = rest.map(|r| HotEntry::dir(e.root.join(r), None));
    let entries = std::iter::once(odd).chain(rest).collect();
    e.app.favorites = Hotlist::from_entries(entries);
    cursor_to(&mut e.app, "adir");
    press(&mut e.app, KeyCode::F(8));
    let line = message(&e.app)[0].clone();
    assert_eq!(
        line,
        "즐겨찾기 4개가 이 안에 있음: a?[2Jb?c?d, sub, deep, … — 지우면 즐겨찾기에서도 뺌"
    );
    let mut term = Terminal::new(TestBackend::new(100, 30)).unwrap();
    term.draw(|f| e.app.draw(f)).unwrap();
    let cells = term.backend().buffer().content.iter();
    let screen: String = cells.map(|c| c.symbol()).collect();
    assert!(screen.contains("a?[2Jb?c?d"), "{screen}");
    assert!(!screen.contains(['\x1b', '\n', '\u{202e}']));
}

#[test]
fn the_question_is_in_english_too() {
    let mut e = env();
    e.favorite("adir/sub", None);
    e.save();
    crate::i18n::with_lang(crate::i18n::Lang::En, || {
        cursor_to(&mut e.app, "adir");
        press(&mut e.app, KeyCode::F(8));
        assert_eq!(
            message(&e.app)[0],
            "1 favorite is in it: sub — it is removed from the favorites too"
        );
        let sentence = "restoring from the trash does not bring them back";
        assert_eq!(message(&e.app)[1], sentence);
        assert_eq!(asked(&e.app).2, ["To trash", "Cancel"]);
        agree(&mut e.app);
        until(&mut e.app, &[]);
        done(&mut e.app);
        assert_eq!(e.app.status.as_deref(), Some("Trash: 1 items"));
    });
}

#[test]
fn an_open_tree_lists_the_favorites_again() {
    let mut e = env();
    e.favorite("adir", Some("프로젝트"));
    e.favorite("bdir", None);
    e.save();
    cursor_to(&mut e.app, "adir");
    press(&mut e.app, KeyCode::F(8));
    agree(&mut e.app);
    e.app.open_tree();
    let places = |app: &App| {
        let rows = app.tree.as_ref().unwrap().rows();
        let places = rows.iter().filter(|r| r.name.contains("프로젝트"));
        places.count()
    };
    assert_eq!(places(&e.app), 1);
    let left = e.at(&["bdir"]);
    until(&mut e.app, &left);
    assert_eq!(places(&e.app), 0);
}

/// A Downloads folder with one unfinished download that is a folder.
fn downloads() -> (TempDir, PathBuf) {
    let downloads = tempfile::tempdir().unwrap();
    let part = downloads.path().join("old.zip.download");
    fs::create_dir_all(part.join("keep")).unwrap();
    let old = std::time::SystemTime::now() - Duration::from_secs(3 * 24 * 3600);
    for d in [part.join("keep"), part.clone()] {
        crate::platform::set_dir_modified(&d, old).unwrap();
    }
    (downloads, part)
}

/// The cleanup window of `downloads`, with its one item marked.
fn open_cleanup(app: &mut App, downloads: &TempDir) {
    let dir = downloads.path().to_path_buf();
    app.downloads_dir = Arc::new(move || Some(dir.clone()));
    app.panel_action(Action::CleanDownloads);
    wait_until("the scan", || {
        app.tick();
        !app.cleanup.as_ref().unwrap().scanning()
    });
    press(app, KeyCode::Down);
    press(app, KeyCode::Char(' '));
}

#[test]
fn the_cleanup_window_warns_and_takes_them_out() {
    // what the window says after a delete with no favorite in it
    let usual = {
        let (downloads, _part) = downloads();
        let mut e = env();
        open_cleanup(&mut e.app, &downloads);
        press(&mut e.app, KeyCode::F(8));
        agree(&mut e.app);
        wait_until("the cleanup is told", || {
            e.app.tick();
            !e.app.cleanup_deleting()
        });
        e.app.status.clone()
    };
    let (downloads, part) = downloads();
    let mut e = env();
    assert!(e.app.favorites.add(&part.join("keep"), None));
    e.save();
    open_cleanup(&mut e.app, &downloads);
    press(&mut e.app, KeyCode::F(8));
    let (selected, message, buttons) = asked(&e.app);
    assert_eq!(selected, 1);
    assert!(message[1].contains("keep"), "{message:?}");
    assert_eq!(message[2], NO_WAY_BACK);
    assert_eq!(buttons, ["휴지통으로", "취소"]);
    let seq = e.app.fav_seq;
    agree(&mut e.app);
    until(&mut e.app, &[]);
    wait_until("the cleanup is told", || {
        e.app.tick();
        !e.app.cleanup_deleting() && e.app.fav_gone.is_empty()
    });
    assert!(!part.exists());
    assert_eq!(e.app.fav_seq, seq + 1, "one save");
    assert_eq!(e.on_disk(), Vec::<PathBuf>::new());
    assert_eq!(e.app.status, usual, "the report");
}

#[test]
fn shift_f8_in_the_cleanup_window_warns_and_takes_them_out() {
    let (downloads, part) = downloads();
    let mut e = env();
    assert!(e.app.favorites.add(&part.join("keep"), None));
    e.save();
    open_cleanup(&mut e.app, &downloads);
    shift(&mut e.app, KeyCode::F(8));
    let (selected, message) = red_question(&e.app);
    assert_eq!(selected, 1);
    assert!(message[1].contains("keep"), "{message:?}");
    wait_until("the records", || {
        e.app.tick();
        e.app.perm_ready()
    });
    agree(&mut e.app);
    until(&mut e.app, &[]);
    done(&mut e.app);
    assert!(!part.exists());
    assert_eq!(e.on_disk(), Vec::<PathBuf>::new());
}

#[test]
fn the_cleanup_question_is_as_before_without_a_favorite_in_it() {
    let (downloads, _part) = downloads();
    let ask = |e: &mut Env| {
        open_cleanup(&mut e.app, &downloads);
        press(&mut e.app, KeyCode::F(8));
        e.app.dialog.as_ref().map(|d| d.0.clone()).unwrap()
    };
    let plain = ask(&mut env());
    let mut e = env();
    e.favorite("bdir", None);
    assert_eq!(ask(&mut e), plain);
    assert!(matches!(plain, Dialog::Confirm { danger: false, .. }));
}

#[cfg(unix)]
#[test]
fn the_sudo_question_is_as_before_without_a_favorite_in_it() {
    let mut plain = env();
    offer_sudo(&mut plain);
    let mut e = env();
    e.favorite("adir-2", None);
    offer_sudo(&mut e);
    let lines = |e: &Env| {
        let root = e.root.display().to_string();
        let lines = message(&e.app).into_iter();
        lines.map(|l| l.replace(&root, "")).collect::<Vec<_>>()
    };
    assert_eq!(lines(&e), lines(&plain));
}

#[test]
fn a_bare_or_hasty_enter_on_the_red_trash_question_deletes_nothing() {
    let mut e = env().with_favorites();
    cursor_to(&mut e.app, "adir");
    perm_delete::use_fake_time(&mut e.app);
    press(&mut e.app, KeyCode::F(8));
    press(&mut e.app, KeyCode::Enter);
    assert!(e.app.dialog.is_none() && e.app.task.is_none(), "cancelled");

    press(&mut e.app, KeyCode::F(8));
    press(&mut e.app, KeyCode::Char('y'));
    press(&mut e.app, KeyCode::Enter);
    assert!(e.app.dialog.is_some() && e.app.task.is_none(), "too soon");
    assert!(e.fake.trashed.lock().unwrap().is_empty());
    assert!(e.root.join("adir").is_dir());
}

#[test]
fn a_disk_that_is_gone_keeps_its_favorites() {
    let mut e = env();
    fs::create_dir_all(e.root.join("vol/adir/sub")).unwrap();
    e.favorite("vol/adir", None);
    e.favorite("vol/adir/sub", None);
    let all = fav_paths(&e.app);
    // the volume left while the delete ran
    fs::remove_dir_all(e.root.join("vol")).unwrap();
    let target = e.at(&["vol/adir"]);
    e.app.look_for_gone_favorites(&target);
    done(&mut e.app);
    assert_eq!(fav_paths(&e.app), all);
}

/// Linux keeps the folder of a mount when the disk goes: it is then of
/// another device.
#[cfg(unix)]
#[test]
fn a_folder_that_is_now_of_another_disk_takes_nothing_out() {
    let mut e = env();
    e.favorite("adir/sub", None);
    e.save();
    let all = fav_paths(&e.app);
    cursor_to(&mut e.app, "adir");
    press(&mut e.app, KeyCode::F(8));
    // (the panel's spelling of the folder around the target)
    let around = e.app.panels[0].cwd.clone();
    let devices = e.app.fav_devices.clone();
    wait_until("the device is noted", || {
        devices.lock().unwrap().contains_key(&around)
    });
    *devices.lock().unwrap().get_mut(&around).unwrap() += 1;
    agree(&mut e.app);
    done(&mut e.app);
    assert!(!e.root.join("adir").exists());
    assert_eq!(fav_paths(&e.app), all);
}

#[test]
fn a_missing_favorite_in_a_folder_the_trash_refused_stays() {
    let mut e = env();
    e.favorite("adir/gone already", None);
    e.save();
    let all = fav_paths(&e.app);
    e.fake
        .fail_paths
        .lock()
        .unwrap()
        .insert(e.app.panels[0].cwd.join("adir"), "거절".into());
    cursor_to(&mut e.app, "adir");
    press(&mut e.app, KeyCode::F(8));
    agree(&mut e.app);
    done(&mut e.app);
    assert_eq!(fav_paths(&e.app), all);
}

#[test]
fn a_folder_cancelled_part_way_loses_the_favorites_that_went() {
    use crate::fs_ops::{OpOutcome, OpReport};
    use std::sync::atomic::AtomicBool;
    let mut e = env();
    e.favorite("adir/sub", None);
    e.favorite("adir/deep/er", None);
    e.save();
    // the job is held, and its end is told by hand: a cancel cannot be
    // timed to land inside a folder from here
    let entered = Arc::new(AtomicBool::new(false));
    let release = Arc::new(AtomicBool::new(false));
    let (at, go) = (entered.clone(), release.clone());
    e.app.perm_delete_hook = Some(Arc::new(move |_: &Path| {
        at.store(true, Ordering::SeqCst);
        while !go.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(2));
        }
    }));
    cursor_to(&mut e.app, "adir");
    shift(&mut e.app, KeyCode::F(8));
    wait_until("the records", || {
        e.app.tick();
        e.app.perm_ready()
    });
    agree(&mut e.app);
    wait_until("the folder", || entered.load(Ordering::SeqCst));
    press(&mut e.app, KeyCode::Esc);
    fs::remove_dir_all(e.root.join("adir/sub")).unwrap();
    let mut report = OpReport::failed("");
    report.outcome = OpOutcome::Cancelled;
    report.partial = 1;
    report.warnings = vec!["adir: 취소함".into()];
    e.app.finish_job(report);
    release.store(true, Ordering::SeqCst);
    let left = e.at(&["adir/deep/er"]);
    until(&mut e.app, &left);
    done(&mut e.app);
    assert_eq!(e.on_disk(), left);
}

#[test]
fn a_cancelled_delete_takes_out_only_what_it_had_done() {
    use std::sync::atomic::AtomicBool;
    // Cancelled while adir-2 is at hand: Windows removes a folder in one
    // call, so that one may still go. bdir is never started on any system.
    let mut e = env();
    e.favorite("adir/sub", None);
    e.favorite("bdir/gone already", None);
    e.save();
    let entered = Arc::new(AtomicBool::new(false));
    let release = Arc::new(AtomicBool::new(false));
    let (at, go) = (entered.clone(), release.clone());
    e.app.perm_delete_hook = Some(Arc::new(move |p: &Path| {
        if p.ends_with("adir-2") {
            at.store(true, Ordering::SeqCst);
            while !go.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(2));
            }
        }
    }));
    for name in ["adir", "adir-2", "bdir"] {
        cursor_to(&mut e.app, name);
        press(&mut e.app, KeyCode::Char(' '));
    }
    shift(&mut e.app, KeyCode::F(8));
    wait_until("the records", || {
        e.app.tick();
        e.app.perm_ready()
    });
    agree(&mut e.app);
    wait_until("the second item", || entered.load(Ordering::SeqCst));
    press(&mut e.app, KeyCode::Esc);
    release.store(true, Ordering::SeqCst);
    let left = e.at(&["bdir/gone already"]);
    until(&mut e.app, &left);
    done(&mut e.app);
    assert!(e.root.join("bdir").is_dir(), "never started");
    assert_eq!(e.on_disk(), left);
}

#[test]
fn the_question_after_no_trash_warns_and_takes_them_out() {
    let mut e = env();
    e.favorite("adir/sub", None);
    e.save();
    let all = fav_paths(&e.app);
    e.fake.fail_paths.lock().unwrap().insert(
        e.app.panels[0].cwd.join("adir"),
        crate::recycle::no_trash_on_network(),
    );
    cursor_to(&mut e.app, "adir");
    press(&mut e.app, KeyCode::F(8));
    agree(&mut e.app);
    wait_until("the second question", || {
        e.app.tick();
        matches!(
            e.app.dialog,
            Some((_, PendingAction::DeletePermanent { .. }))
        ) && e.app.perm_ready()
    });
    assert_eq!(fav_paths(&e.app), all, "the trash took nothing");
    assert!(message(&e.app)[1].starts_with("즐겨찾기 1개"));
    perm_delete::later(1000);
    agree(&mut e.app);
    until(&mut e.app, &[]);
    done(&mut e.app);
    assert_eq!(e.on_disk(), Vec::<PathBuf>::new());
}

#[test]
fn the_end_of_the_run_waits_for_a_look_that_is_under_way() {
    let mut e = env();
    e.favorite("adir/sub", None);
    e.favorite("bdir", None);
    e.save();
    fs::remove_dir_all(e.root.join("adir")).unwrap();
    let target = e.at(&["adir"]);
    e.app.look_for_gone_favorites(&target);
    // no tick: hdir ends
    assert!(e.app.flush_favorites(LONG));
    let list = crate::places::load_favorites(Some(e.cfg.path())).0;
    assert_eq!(list.places()[0].0, e.root.join("bdir"));
    assert_eq!(list.places().len(), 1);
}

#[test]
fn an_answer_under_a_dialog_redraws_the_list_afterwards() {
    let mut e = env();
    e.favorite("adir/sub", Some("프로젝트"));
    e.save();
    e.app.open_favorites(0);
    e.app.dialog = Some((Dialog::confirm("?", Vec::new()), PendingAction::Notice));
    let listed = |app: &App| {
        let open = app.menu.as_ref().unwrap();
        format!("{:?}", open.menu).contains("프로젝트")
    };
    fs::remove_dir_all(e.root.join("adir")).unwrap();
    let target = e.at(&["adir"]);
    e.app.look_for_gone_favorites(&target);
    until(&mut e.app, &[]);
    assert!(e.app.fav_stale.is_some() && listed(&e.app));
    e.app.dialog = None;
    e.app.tick();
    assert!(e.app.fav_stale.is_none() && !listed(&e.app));
}

/// A terminal whose command ends with this code.
#[cfg(unix)]
struct SudoRan(i32);

#[cfg(unix)]
impl crate::launcher::Launcher for SudoRan {
    fn run(&self, _: &[OsString], _: &Path) -> Result<(), String> {
        unreachable!("it uses run_shell_env")
    }
    fn spawn_detached(&self, _: &[OsString], _: &Path) -> Result<(), String> {
        unreachable!("sudo owns the terminal")
    }
    fn wait_key(&self) {}
    fn wait_key_after(&self, _: i32) {}
    fn run_shell_env(
        &self,
        _: &[OsString],
        _: &Path,
        _: &[(OsString, OsString)],
    ) -> Result<i32, String> {
        Ok(self.0)
    }
}

/// The question of a sudo delete of adir and bdir.
#[cfg(unix)]
fn offer_sudo(e: &mut Env) {
    use crate::fs_ops::{OpOutcome, OpReport};
    use crate::permdel::{FileId, Kind, Record, Target};
    e.app.sudo_gate = crate::app::sudo_delete_glue::SudoGate {
        windows: false,
        root: false,
        shared: |_| false,
    };
    // (the command ends with a failure: not all of it is gone)
    e.app.launcher = Arc::new(SudoRan(4));
    let target = |path: PathBuf| Target {
        record: Ok(Record {
            id: FileId(1, 2),
            parent: path.parent().unwrap().to_path_buf(),
            created: Some(std::time::UNIX_EPOCH),
        }),
        path,
        kind: Kind::Dir,
        listing_stale: false,
    };
    let mut report = OpReport::failed("");
    report.outcome = OpOutcome::Done;
    report.denied = Some(Box::new(crate::sudo_delete::Denied {
        targets: e.at(&["adir", "bdir"]).into_iter().map(target).collect(),
        partly: false,
        sudo: true,
        exe: Some(e.root.join("hdir")),
        shared: false,
    }));
    assert_eq!(e.app.offer_sudo_delete(&report, true), None);
    e.app.tick();
}

// (Windows has no sudo delete)
#[cfg(unix)]
#[test]
fn a_sudo_delete_warns_and_takes_out_only_what_it_deleted() {
    let mut e = env();
    e.favorite("adir/sub", None);
    e.favorite("bdir", None);
    e.save();
    offer_sudo(&mut e);
    let message = message(&e.app);
    assert!(message[2].starts_with("즐겨찾기 2개"), "{message:?}");
    press(&mut e.app, KeyCode::Char('y'));
    std::thread::sleep(Duration::from_millis(crate::dialog::SETTLE_MS + 50));
    press(&mut e.app, KeyCode::Enter);
    // what sudo did: one of the two
    fs::remove_dir_all(e.root.join("adir")).unwrap();
    e.app.run_monitor(|go| Ok(go()));
    let left = e.at(&["bdir"]);
    until(&mut e.app, &left);
    done(&mut e.app);
    assert_eq!(e.on_disk(), left);
}

// (the fake ssh of these tests is Unix only)
#[cfg(unix)]
#[test]
fn a_delete_on_a_server_leaves_the_local_favorites_alone() {
    let (_t, mut app, _f) = ssh_panels::env();
    let cfg = tempfile::tempdir().unwrap();
    app.configure(Some(cfg.path().to_path_buf()), None);
    ssh_panels::connect_prod(&mut app);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::F(8));
    let asked = app.panels[1].cwd.join(name_at(&app, 1));
    let (_, plain) = red_question(&app);
    press(&mut app, KeyCode::Esc);
    assert!(app.favorites.add(&asked, None));
    press(&mut app, KeyCode::F(8));
    assert_eq!(red_question(&app).1, plain, "no warning for a server");
    answer_delete(&mut app);
    wait_idle(&mut app);
    ssh_panels::wait_remote(&mut app);
    assert!(app.fav_gone.is_empty());
    assert_eq!(fav_paths(&app), [asked]);
}
