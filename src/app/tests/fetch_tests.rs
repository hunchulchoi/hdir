//! HDIR-175: the viewport fetcher and the git badges in the app.

use super::*;
use crate::fetcher::{Fetched, Provider};
use crate::gitstat::Badge;
use std::ffi::OsString;

type Calls = Arc<Mutex<Vec<(PathBuf, Vec<OsString>)>>>;

fn recording(
    f: impl Fn(&Path, &[OsString]) -> Fetched<Badge> + Send + Sync + 'static,
) -> (Provider<Badge>, Calls) {
    let calls: Calls = Arc::default();
    let c = Arc::clone(&calls);
    let p: Provider<Badge> = Arc::new(move |d: &Path, n: &[OsString], _: &dyn Fn() -> bool| {
        c.lock().unwrap().push((d.to_path_buf(), n.to_vec()));
        f(d, n)
    });
    (p, calls)
}

fn modified_f_txt(_d: &Path, _n: &[OsString]) -> Fetched<Badge> {
    Fetched {
        notes: vec![("f.txt".into(), Badge::Modified)],
        complete: true,
        active: true,
        label: Some("main".into()),
        pieces: Vec::new(),
        note: None,
    }
}

fn names_for(calls: &Calls, dir: &Path) -> Vec<Vec<OsString>> {
    calls
        .lock()
        .unwrap()
        .iter()
        .filter(|c| c.0 == dir)
        .map(|c| c.1.clone())
        .collect()
}

fn tick_until(app: &mut App, mut done: impl FnMut(&App) -> bool) {
    let start = Instant::now();
    while !done(app) {
        assert!(start.elapsed() < Duration::from_secs(30), "timed out");
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// A few ticks, for the things that must not happen.
fn tick_some(app: &mut App) {
    for _ in 0..30 {
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// `a` with `f00`..`f59`, `b` empty; the panels are on them.
fn many() -> (TempDir, App, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let (a, b) = (tmp.path().join("a"), tmp.path().join("b"));
    fs::create_dir(&a).unwrap();
    fs::create_dir(&b).unwrap();
    for i in 0..60 {
        fs::write(a.join(format!("f{i:02}")), "x").unwrap();
    }
    let app = App::new(a.clone(), b);
    let a = app.panels[0].cwd.clone();
    (tmp, app, a)
}

#[test]
fn badges_arrive_on_the_tick_after_the_listing() {
    let (_t, mut app) = fixture();
    let (p, calls) = recording(modified_f_txt);
    app.set_badge_provider(Some(p));
    assert!(!app.panels[0].marks.active(), "nothing before the answer");
    tick_until(&mut app, |a| {
        a.panels[0].marks.get(OsStr::new("f.txt")) == Some(&Badge::Modified)
    });
    assert!(app.panels[0].marks.active());
    assert_eq!(app.panels[0].marks.label(), Some("main"));
    assert!(!calls.lock().unwrap().is_empty());
}

#[test]
fn only_the_visible_names_are_requested_and_scrolling_asks_for_the_new_ones() {
    let (_t, mut app, a) = many();
    app.page_height = 5;
    let (p, calls) = recording(|_, _| Fetched {
        notes: Vec::new(),
        complete: false,
        active: true,
        label: None,
        pieces: Vec::new(),
        note: None,
    });
    app.set_badge_provider(Some(p));
    tick_until(&mut app, |_| !names_for(&calls, &a).is_empty());
    let first: Vec<OsString> = names_for(&calls, &a).concat();
    assert!(first.contains(&OsString::from("f00")));
    assert!(!first.contains(&OsString::from("f59")), "{first:?}");
    assert!(first.len() <= 5 + 2 * super::super::fetch_glue::FETCH_MARGIN);
    assert!(!first.contains(&OsString::from("..")), "no parent entry");
    // scroll far down: only names not asked about before
    app.panels[0].cursor = 50;
    app.panels[0].scroll = 46;
    tick_until(&mut app, |_| names_for(&calls, &a).len() >= 2);
    let second: Vec<OsString> = names_for(&calls, &a)[1..].concat();
    assert!(second.contains(&OsString::from("f50")));
    for n in &first {
        assert!(!second.contains(n), "{n:?} asked twice");
    }
    tick_some(&mut app);
    assert_eq!(
        names_for(&calls, &a).len(),
        2,
        "standing still asks nothing"
    );
}

#[test]
fn a_reload_asks_again_and_a_complete_answer_asks_once_per_listing() {
    let (_t, mut app, a) = many();
    let (p, calls) = recording(modified_f_txt);
    app.set_badge_provider(Some(p));
    tick_until(&mut app, |a| a.panels[0].marks.active());
    tick_some(&mut app);
    assert_eq!(names_for(&calls, &a).len(), 1);
    app.reload_panel(0, None);
    settle(&mut app);
    tick_until(&mut app, |_| names_for(&calls, &a).len() == 2);
}

#[test]
fn an_answer_for_the_folder_left_behind_is_dropped() {
    let (_t, mut app) = fixture();
    let root = app.panels[0].cwd.clone();
    let (go, tokens) = std::sync::mpsc::channel::<()>();
    let tokens = Mutex::new(tokens);
    let (p, calls) = recording(move |d, _| {
        let _ = tokens.lock().unwrap().recv_timeout(Duration::from_secs(60));
        let (name, badge) = if d.ends_with("adir") {
            ("inner.txt", Badge::Staged)
        } else {
            ("f.txt", Badge::Modified)
        };
        Fetched {
            notes: vec![(name.into(), badge)],
            complete: true,
            active: true,
            label: None,
            pieces: Vec::new(),
            note: None,
        }
    });
    // the other panel has nothing to ask for
    let other = tempfile::tempdir().unwrap();
    app.panels[1] = Panel::new(other.path().to_path_buf());
    app.set_badge_provider(Some(p));
    tick_until(&mut app, |_| !names_for(&calls, &root).is_empty());
    // the root's answer is held in the worker; leave for adir meanwhile
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    settle(&mut app);
    assert_eq!(app.panels[0].cwd, root.join("adir"));
    tick_some(&mut app);
    for _ in 0..4 {
        let _ = go.send(());
    }
    tick_until(&mut app, |a| {
        a.panels[0].marks.get(OsStr::new("inner.txt")) == Some(&Badge::Staged)
    });
    assert_eq!(
        app.panels[0].marks.get(OsStr::new("f.txt")),
        None,
        "the root's answer must not paint adir"
    );
}

#[test]
fn the_setting_off_means_no_git_process_at_all() {
    let (_t, mut app) = configured("[ui]\ngit_status = false\n", None);
    let (p, calls) = recording(modified_f_txt);
    app.set_badge_provider(Some(p));
    tick_some(&mut app);
    assert!(calls.lock().unwrap().is_empty());
    assert!(!app.panels[0].marks.active());
}

#[test]
fn turning_the_setting_off_takes_the_badges_away() {
    let (_t, mut app) = fixture();
    let (p, _calls) = recording(modified_f_txt);
    app.set_badge_provider(Some(p));
    tick_until(&mut app, |a| a.panels[0].marks.active());
    app.settings.ui.git_status = false;
    app.tick();
    assert!(!app.panels[0].marks.active());
    assert_eq!(app.panels[0].marks.get(OsStr::new("f.txt")), None);
}

#[test]
fn trash_archive_remote_and_found_lists_never_run_git() {
    let tmp = tempfile::tempdir().unwrap();
    let (a, b) = (tmp.path().join("a"), tmp.path().join("b"));
    fs::create_dir(&a).unwrap();
    fs::create_dir(&b).unwrap();
    fs::write(a.join("f.txt"), "x").unwrap();
    super::archive_app::make_zip(&a.join("z.zip"));
    let mut app = App::new(a.clone(), b);
    let (p, calls) = recording(modified_f_txt);
    app.set_badge_provider(Some(p));

    // the trash view of panel 0
    app.trash_views[0] = Some(TrashView::new(app.panels[0].cwd.clone()));
    // inside the archive in panel 1's place: panel 1 opens it
    app.panels[1] = Panel::new(a.clone());
    app.active = 1;
    cursor_to(&mut app, "z.zip");
    press(&mut app, KeyCode::Enter);
    settle(&mut app);
    assert!(app.panels[1].location.is_archive());
    let archive_dir = app.panels[1].cwd.clone();
    tick_some(&mut app);
    assert!(
        names_for(&calls, &archive_dir).is_empty(),
        "an archive is no work tree"
    );
    assert!(!app.panels[1].marks.active());
    // the trash view fetched nothing either
    assert!(!app.panels[0].marks.active());

    // a remote panel
    app.trash_views[0] = None;
    let sess = crate::testutil::session(crate::testutil::FakeCmd::new(|_| crate::testutil::ok("")));
    app.panels[0].location = Location::Remote(sess);
    app.panels[0].cwd = PathBuf::from("/srv/x");
    tick_some(&mut app);
    assert!(names_for(&calls, Path::new("/srv/x")).is_empty());
    assert!(!app.panels[0].marks.active());
}

#[cfg(unix)]
#[test]
fn a_real_repository_gets_its_badges_after_the_tick() {
    use crate::gitstat::testgit;
    if !testgit::git_available() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let (a, b) = (tmp.path().join("repo"), tmp.path().join("other"));
    fs::create_dir(&a).unwrap();
    fs::create_dir(&b).unwrap();
    let git = |args: &[&str]| testgit::git(&a, args);
    git(&["init", "-q", "-b", "main"]);
    fs::write(a.join(".gitignore"), "*.log\n").unwrap();
    fs::write(a.join("tracked.txt"), "1").unwrap();
    git(&["add", "."]);
    git(&["commit", "-q", "-m", "init"]);
    fs::write(a.join("tracked.txt"), "2").unwrap();
    fs::write(a.join("new file.txt"), "x").unwrap();
    fs::write(a.join("debug.log"), "x").unwrap();
    let mut app = App::new(a, b);
    app.set_badge_provider(Some(crate::gitstat::provider()));
    tick_until(&mut app, |x| x.panels[0].marks.active());
    let m = &app.panels[0].marks;
    assert_eq!(m.get(OsStr::new("tracked.txt")), Some(&Badge::Modified));
    assert_eq!(m.get(OsStr::new("new file.txt")), Some(&Badge::Untracked));
    assert_eq!(m.get(OsStr::new("debug.log")), Some(&Badge::Ignored));
    assert_eq!(m.label(), Some("main"));
    assert!(!app.panels[1].marks.active(), "the other folder is no repo");
}

/// The provider of `a` works until it is told to stop.
#[test]
fn leaving_the_folder_or_showing_something_else_stops_the_work_for_it() {
    let up = |app: &mut App| {
        press(app, KeyCode::Enter); // on `..`
        settle(app);
    };
    let off = |app: &mut App| app.settings.ui.git_status = false;
    for leave in [up as fn(&mut App), off] {
        let (_t, mut app, a) = many();
        let (began, stopped) = (Arc::new(Mutex::new(0)), Arc::new(Mutex::new(false)));
        let (n, s) = (began.clone(), stopped.clone());
        app.set_badge_provider(Some(Arc::new(
            move |d: &Path, _: &[OsString], stop: &dyn Fn() -> bool| {
                if d == a {
                    *n.lock().unwrap() += 1;
                    let end = Instant::now() + Duration::from_secs(20);
                    while !stop() && Instant::now() < end {
                        std::thread::sleep(Duration::from_millis(2));
                    }
                    *s.lock().unwrap() = stop();
                }
                Fetched::inactive()
            },
        )));
        tick_until(&mut app, |_| *began.lock().unwrap() == 1);
        tick_some(&mut app);
        assert!(!*stopped.lock().unwrap(), "it is on screen");
        leave(&mut app);
        tick_until(&mut app, |_| *stopped.lock().unwrap());
    }
}

/// An answer of git covers the folder: moving through it asks no more.
#[test]
fn scrolling_after_a_complete_answer_asks_nothing() {
    let (_t, mut app, a) = many();
    app.page_height = 5;
    let (p, calls) = recording(|_, _| Fetched {
        note: Some("git: x".into()),
        active: true,
        ..Fetched::inactive()
    });
    app.set_badge_provider(Some(p));
    tick_until(&mut app, |a| a.panels[0].marks.active());
    tick_some(&mut app);
    let before = names_for(&calls, &a).len();
    for at in (0..55).step_by(5) {
        app.panels[0].cursor = at;
        app.panels[0].scroll = at;
        app.tick();
    }
    tick_some(&mut app);
    assert_eq!(names_for(&calls, &a).len(), before);
}

#[cfg(unix)]
#[test]
fn a_real_repository_puts_its_counts_and_upstream_in_the_title() {
    use crate::gitstat::testgit;
    if !testgit::git_available() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let (a, bare) = (tmp.path().join("repo"), tmp.path().join("up.git"));
    fs::create_dir(&a).unwrap();
    fs::create_dir(&bare).unwrap();
    testgit::git(&bare, &["init", "-q", "--bare"]);
    let git = |args: &[&str]| testgit::git(&a, args);
    let commit = |name: &str| {
        fs::write(a.join(name), "1").unwrap();
        git(&["add", "."]);
        git(&["commit", "-q", "-m", name]);
    };
    git(&["init", "-q", "-b", "main"]);
    commit("first");
    commit("tracked.txt");
    git(&["remote", "add", "origin", bare.to_str().unwrap()]);
    git(&["push", "-q", "-u", "origin", "main"]);
    git(&["reset", "-q", "--hard", "HEAD~1"]);
    commit("second");
    commit("third");
    fs::write(a.join("staged file.txt"), "x").unwrap();
    git(&["add", "staged file.txt"]);
    fs::write(a.join("second"), "2").unwrap();
    fs::write(a.join("새 파일"), "x").unwrap();
    let mut app = App::new(a, tmp.path().join("up.git"));
    app.set_badge_provider(Some(testgit::provider()));
    tick_until(&mut app, |x| x.panels[0].marks.active());
    assert_eq!(
        app.panels[0].marks.pieces(),
        ["main", "⇡2", "⇣1", "+1", "!1", "?1"]
    );
}
