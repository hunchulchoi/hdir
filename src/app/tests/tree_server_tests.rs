//! HDIR-495: the directory tree of a server (of one without `sh`: see
//! `sftp_tests.rs`).

use super::ssh_panels::{FakeSsh, connect_prod, env, out, script};
use super::*;
use crate::session::CmdOutput;
use crate::testutil::remote_cmd;
use crate::tree::{Part, RowKind};

/// What the server lists: a folder and the records of its entries.
type Disk = &'static [(&'static str, &'static [(&'static str, &'static str)])];

const DISK: Disk = &[
    (
        "/",
        &[("d", "srv"), ("d", "proc"), ("d", ".old"), ("f", "note")],
    ),
    ("/srv", &[("d", "data"), ("d", "other"), ("f", "x.txt")]),
    (
        "/srv/data",
        &[("d", "sub"), ("f", "a.txt"), ("d", "빈 'q'")],
    ),
    ("/srv/data/sub", &[("d", "in")]),
    ("/srv/data/sub/in", &[]),
    ("/srv/data/빈 'q'", &[("d", "더 안")]),
    ("/srv/other", &[]),
    ("/proc", &[("d", "1")]),
];

/// The folder a listing command asks for.
fn listed(argv: &[String]) -> Option<String> {
    let cmd = remote_cmd(argv)?.strip_prefix("cd -- ")?;
    if cmd.contains("$PWD") {
        return None;
    }
    let dir = cmd.split(" && ").next()?;
    let dir = dir.strip_prefix('\'')?.strip_suffix('\'')?;
    Some(dir.replace("'\\''", "'"))
}

fn answer(items: &[(&str, &str)], hidden: bool) -> CmdOutput {
    let recs: String = items
        .iter()
        .filter(|(_, n)| hidden || !n.starts_with('.'))
        .map(|(k, n)| format!("{k}\t5\t1700000000.0\t644\t\t{n}\0"))
        .collect();
    out(0, &recs)
}

fn no_folder() -> CmdOutput {
    CmdOutput {
        code: Some(1),
        stdout: Vec::new(),
        stderr: b"cd: permission denied\n".to_vec(),
    }
}

/// The right panel in `/srv/data` of a server that lists `disk`. Nothing of
/// the tree may be read on this computer.
fn on_server(disk: Disk) -> (TempDir, App, Arc<FakeSsh>) {
    let (t, mut app, f) = env();
    script(&f, move |a| {
        let dir = listed(a)?;
        let at = disk.iter().find(|(d, _)| *d == dir);
        Some(at.map_or_else(no_folder, |(_, items)| answer(items, false)))
    });
    connect_prod(&mut app);
    assert_eq!(app.active_panel().cwd, Path::new("/srv/data"));
    app.tree_reader = Arc::new(|p: &Path, _| panic!("read here: {}", p.display()));
    app.tree_device = Arc::new(|p: &Path| panic!("asked here: {}", p.display()));
    (t, app, f)
}

/// The folders listed on the server since `from` commands.
fn asked(f: &FakeSsh, from: usize) -> Vec<String> {
    let mut dirs: Vec<String> = f
        .sent()
        .iter()
        .skip(from)
        .filter_map(|c| listed(&["ssh".into(), "--".into(), "h".into(), c.clone()]))
        .collect();
    dirs.sort();
    dirs
}

fn open(app: &mut App) {
    alt_f10(app);
    assert!(app.tree.is_some(), "no tree: {:?}", app.status);
    settle_tree(app);
}

fn lines(app: &App) -> Vec<String> {
    let rows = app.tree.as_ref().unwrap().rows();
    rows.iter()
        .map(|r| crate::tree::row_text(r, false).trim_end().to_string())
        .collect()
}

fn folders(app: &App) -> Vec<PathBuf> {
    let rows = app.tree.as_ref().unwrap().rows();
    let folder = |k: &RowKind| matches!(k, RowKind::Folder { .. });
    rows.iter()
        .filter(|r| folder(&r.kind))
        .map(|r| r.path.clone())
        .collect()
}

fn paths(list: &[&str]) -> Vec<PathBuf> {
    list.iter().map(PathBuf::from).collect()
}

fn note(app: &App) -> &str {
    app.tree_note.as_deref().unwrap_or_default()
}

/// Down or up to the row of `path`.
fn go(app: &mut App, path: &str) {
    press(app, KeyCode::Home);
    for _ in 0..100 {
        if app.tree.as_ref().unwrap().cursor() == Path::new(path) {
            return;
        }
        press(app, KeyCode::Down);
    }
    panic!("no row {path}: {:?}", lines(app));
}

#[test]
fn tree_of_a_server_reads_only_the_way_down_to_the_panels_folder() {
    let (_t, mut app, f) = on_server(DISK);
    // both of this computer: they are no folders of the server
    app.favorites.add(Path::new("/srv"), None);
    app.history.visit(Path::new("/srv/other"));
    assert_eq!(app.why_not(Context::Panel, Action::Tree), None);
    let from = f.sent().len();
    open(&mut app);
    assert_eq!(asked(&f, from), ["/", "/srv", "/srv/data"]);
    let want = [
        "/",
        "/proc",
        "/srv",
        "/srv/data",
        "/srv/data/sub",
        "/srv/data/빈 'q'",
        "/srv/other",
    ];
    assert_eq!(folders(&app), paths(&want), "{:?}", lines(&app));
    let tree = app.tree.as_ref().unwrap();
    assert_eq!(tree.cursor(), Path::new("/srv/data"));
    assert!(!tree.has_places());
    let text = draw_text(&mut app, 110, 24);
    assert!(text.contains("prod"), "whose tree it is: {text}");
    assert!(!text.contains('★'), "{text}");
    for key in ["드라이브", "즐겨찾기"] {
        assert!(!text.contains(key), "{key}: {text}");
    }
}

#[test]
fn tree_of_a_server_reads_what_is_opened_and_enter_goes_there() {
    let (_t, mut app, f) = on_server(DISK);
    open(&mut app);
    let from = f.sent().len();
    go(&mut app, "/srv/data/빈 'q'");
    assert_eq!(asked(&f, from), Vec::<String>::new(), "the cursor alone");
    press(&mut app, KeyCode::Right);
    settle_tree(&mut app);
    assert_eq!(asked(&f, from), ["/srv/data/빈 'q'"]);
    go(&mut app, "/srv/data/빈 'q'/더 안");
    go(&mut app, "/srv/data/빈 'q'");
    press(&mut app, KeyCode::Enter);
    assert!(app.tree.is_none());
    super::ssh_panels::wait_remote(&mut app);
    let panel = app.active_panel();
    assert!(panel.location.is_remote());
    assert_eq!(panel.cwd, Path::new("/srv/data/빈 'q'"));
    assert!(panel.entries.iter().any(|e| e.name == "더 안"));
}

#[test]
fn tree_of_a_server_says_why_a_folder_is_not_read() {
    let (_t, mut app, f) = on_server(DISK);
    open(&mut app);
    script(&f, |a| listed(a).map(|_| no_folder()));
    go(&mut app, "/srv/other");
    press(&mut app, KeyCode::Right);
    settle_tree(&mut app);
    let rows = app.tree.as_ref().unwrap().rows();
    let errors: Vec<_> = rows
        .iter()
        .filter_map(|r| match &r.kind {
            RowKind::Error(why) => Some((r.path.clone(), why.clone())),
            _ => None,
        })
        .collect();
    let [(at, why)] = &errors[..] else {
        panic!("{errors:?}");
    };
    assert_eq!(at, Path::new("/srv/other"));
    assert!(why.contains("permission denied"), "{why}");
    press(&mut app, KeyCode::Esc);
    assert!(app.tree.is_none());
    assert_eq!(app.active_panel().cwd, Path::new("/srv/data"));
}

#[test]
fn tree_of_a_server_searches_only_what_is_open() {
    let (_t, mut app, f) = on_server(DISK);
    open(&mut app);
    let from = f.sent().len();
    press(&mut app, KeyCode::Char('/'));
    let text = draw_text(&mut app, 110, 24);
    assert!(!text.contains("전체 폴더"), "{text}");
    press(&mut app, KeyCode::Tab);
    assert!(note(&app).contains("펼친 폴더에서만"), "{}", note(&app));
    type_str(&mut app, "oth");
    assert!(app.find_due.is_none() && app.tree_find.is_none());
    assert_eq!(app.tree.as_ref().unwrap().cursor(), Path::new("/srv/other"));
    let text = draw_text(&mut app, 110, 24);
    assert!(text.contains("other"), "{text}");
    type_str(&mut app, "zzz");
    let text = draw_text(&mut app, 110, 24);
    assert!(text.contains("일치 없음"), "{text}");
    assert!(!text.contains("전체 폴더"), "{text}");
    app.tick();
    assert!(app.find_due.is_none() && app.tree_find.is_none());
    assert_eq!(asked(&f, from), Vec::<String>::new());
}

#[test]
fn tree_of_a_server_has_no_drives_and_no_lists() {
    let (_t, mut app, _f) = on_server(DISK);
    open(&mut app);
    for key in [
        KeyCode::Char('u'),
        KeyCode::F(11),
        KeyCode::F(12),
        KeyCode::Tab,
    ] {
        app.tree_note = None;
        press(&mut app, key);
        assert!(note(&app).contains("서버"), "{key:?}: {}", note(&app));
        assert!(app.menu.is_none() && !app.places.tree_wanted, "{key:?}");
        assert_eq!(app.tree.as_ref().unwrap().part(), Part::Tree);
    }
    // a favorite that is added meanwhile makes no list either
    app.favorites.add(Path::new("/srv"), None);
    app.refresh_tree_places();
    assert!(!app.tree.as_ref().unwrap().has_places());
}

/// `*` stays out of what is no disk, and ends.
#[test]
fn opening_all_on_a_server_leaves_proc_alone_and_has_a_limit() {
    let (_t, mut app, f) = on_server(DISK);
    open(&mut app);
    let from = f.sent().len();
    press(&mut app, KeyCode::Home);
    press(&mut app, KeyCode::Char('*'));
    settle_walk(&mut app);
    let read = asked(&f, from);
    assert!(read.contains(&"/srv/data/sub/in".to_string()), "{read:?}");
    assert!(!read.contains(&"/proc".to_string()), "{read:?}");
    // a folder in every folder: without a limit this has no end
    script(&f, |a| listed(a).map(|_| answer(&[("d", "deep")], false)));
    let from = f.sent().len();
    go(&mut app, "/srv/other");
    press(&mut app, KeyCode::Char('*'));
    settle_walk(&mut app);
    assert_eq!(asked(&f, from).len(), 500);
    assert!(note(&app).contains("500개에서 멈춤"), "{}", note(&app));
}

/// A server that does not answer keeps no reader from the tree of a disk.
#[test]
fn a_silent_server_does_not_hold_up_the_tree_of_this_computer() {
    let (_t, mut app, f) = on_server(DISK);
    let gate = Arc::new(Mutex::new(()));
    let held = gate.lock().unwrap();
    let g = Arc::clone(&gate);
    script(&f, move |a| {
        listed(a)?;
        drop(g.lock().unwrap());
        Some(no_folder())
    });
    alt_f10(&mut app);
    app.tick();
    assert!(app.tree_running < TREE_READERS, "{}", app.tree_running);
    press(&mut app, KeyCode::Esc);
    assert!(app.tree.is_none());
    // the panel of this computer
    press(&mut app, KeyCode::Tab);
    assert!(!app.active_panel().location.is_remote());
    app.tree_reader = Arc::new(|_: &Path, _| Ok(Vec::new()));
    open(&mut app);
    assert!(!lines(&app).iter().any(|l| l.contains("denied")));
    let text = draw_text(&mut app, 110, 24);
    assert!(!text.contains("prod"), "{text}");
    drop(held);
}

/// ... nor a place among the walks of a disk (the expand-all here, the file
/// search and the file jump).
#[test]
fn opening_all_on_a_silent_server_leaves_the_searches_of_this_computer_alone() {
    use std::sync::atomic::Ordering::SeqCst;
    let (_t, mut app, f) = on_server(DISK);
    open(&mut app);
    let gate = Arc::new(Mutex::new(()));
    let held = gate.lock().unwrap();
    let g = Arc::clone(&gate);
    script(&f, move |a| {
        listed(a)?;
        drop(g.lock().unwrap());
        Some(no_folder())
    });
    go(&mut app, "/srv/other");
    let from = f.sent().len();
    for n in 1..=TREE_WALKERS {
        press(&mut app, KeyCode::Char('*'));
        assert!(app.tree_walk.is_some(), "{}", note(&app));
        // (one that is stopped before it reads just ends)
        let until = Instant::now() + Duration::from_secs(20);
        while asked(&f, from).len() < n {
            assert!(Instant::now() < until, "nothing was asked");
            std::thread::sleep(Duration::from_millis(2));
        }
        press(&mut app, KeyCode::Esc);
        assert!(app.tree_walk.is_none() && app.tree.is_some());
    }
    assert_eq!(app.walkers_live.load(SeqCst), 0);
    // no more than so many of them wait for the server
    press(&mut app, KeyCode::Char('*'));
    assert!(app.tree_walk.is_none(), "{}", note(&app));
    assert!(note(&app).contains("아직 끝나지 않음"), "{}", note(&app));
    drop(held);
}

#[test]
fn tree_of_a_server_that_is_gone_is_refused_with_the_reason() {
    let (_t, mut app, _f) = on_server(DISK);
    let session = app.active_panel().location.session().unwrap().clone();
    session.set_alive(false);
    alt_f10(&mut app);
    assert!(app.tree.is_none());
    let told = crate::session::disconnected_msg();
    assert_eq!(app.status.as_deref(), Some(told));
}
