//! HDIR-306: the location list (drives and servers). Fake drives and a
//! temporary ssh config only.

use std::sync::Mutex;
use std::sync::atomic::AtomicUsize;

use super::*;
use crate::drives::{Drive, Info, Source};

fn drive(name: &str, root: &Path) -> Drive {
    Drive {
        name: name.into(),
        root: root.to_path_buf(),
    }
}

fn source(
    list: impl Fn() -> Vec<Drive> + Send + Sync + 'static,
    info: impl Fn(&Path) -> Info + Send + Sync + 'static,
) -> Source {
    Source {
        list: Arc::new(move || Some(list())),
        info: Arc::new(info),
    }
}

fn space() -> Info {
    Info {
        space: Some((1 << 30, 4 << 30)),
        name: None,
    }
}

fn items(app: &App) -> Vec<String> {
    app.menu
        .as_ref()
        .expect("the list is open")
        .menu
        .items
        .clone()
}

fn all_text(app: &App) -> String {
    let m = &app.menu.as_ref().expect("the list is open").menu;
    let notes = |i: usize| m.notes.get(i).cloned().unwrap_or_default();
    let rows: Vec<String> = m
        .items
        .iter()
        .enumerate()
        .map(|(i, t)| format!("{t} | {}", notes(i)))
        .collect();
    rows.join("\n")
}

#[track_caller]
fn tick_until(app: &mut App, done: impl Fn(&App) -> bool) {
    let start = Instant::now();
    while !done(app) {
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "timed out: {:?}",
            app.menu.as_ref().map(|m| &m.menu.items)
        );
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn keys(app: &mut App, s: &str) {
    for c in s.chars() {
        press(app, KeyCode::Char(c));
    }
}

fn open(app: &mut App) {
    keys(app, "\\gd");
}

fn title(app: &App) -> &str {
    &app.menu.as_ref().expect("the list is open").menu.title
}

#[test]
fn the_leader_opens_the_list_for_the_active_panel() {
    let (_t, mut app) = fixture();
    open(&mut app);
    assert!(title(&app).starts_with("왼쪽"), "{}", title(&app));
    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::Tab);
    open(&mut app);
    assert!(title(&app).starts_with("오른쪽"), "{}", title(&app));
}

#[test]
fn the_f9_menu_and_the_palette_open_it_too() {
    let (_t, mut app) = fixture();
    press(&mut app, KeyCode::F(9));
    // the sixth from the end: "open a shell here", "reload", "leave the
    // server", the recipes and the settings are below it
    press(&mut app, KeyCode::End);
    press(&mut app, KeyCode::Up);
    press(&mut app, KeyCode::Up);
    press(&mut app, KeyCode::Up);
    press(&mut app, KeyCode::Up);
    press(&mut app, KeyCode::Up);
    assert!(
        items(&app)
            .iter()
            .rev()
            .nth(5)
            .unwrap()
            .contains("드라이브·서버")
    );
    press(&mut app, KeyCode::Enter);
    assert!(title(&app).starts_with("왼쪽"));
    press(&mut app, KeyCode::Esc);
    assert!(crate::palette::ORDER.contains(&Action::Locations));
    app.panel_action(Action::Locations);
    assert!(title(&app).starts_with("왼쪽"));
}

#[test]
fn the_drives_are_read_again_each_time_it_opens() {
    let (t, mut app) = fixture();
    let now = Arc::new(Mutex::new(vec![drive("one", &t.path().join("adir"))]));
    let seen = Arc::clone(&now);
    app.drive_source = source(move || seen.lock().unwrap().clone(), |_| space());
    open(&mut app);
    tick_until(&mut app, |a| all_text(a).contains("4.0G"));
    assert!(items(&app)[1].starts_with("one"), "{:?}", items(&app));
    press(&mut app, KeyCode::Esc);
    *now.lock().unwrap() = vec![drive("two", &t.path().join("bdir"))];
    open(&mut app);
    tick_until(&mut app, |a| items(a)[1].starts_with("two"));
    assert_eq!(items(&app).len(), 2);
}

#[test]
fn the_ssh_config_is_read_again_each_time_it_opens() {
    let (t, mut app) = fixture();
    let cfg = t.path().join("ssh 설정 '1'");
    fs::write(&cfg, "Host first\n").unwrap();
    app.ssh_config_path = Some(cfg.clone());
    open(&mut app);
    tick_until(&mut app, |a| all_text(a).contains("first"));
    press(&mut app, KeyCode::Esc);
    fs::write(&cfg, "Host second\n").unwrap();
    open(&mut app);
    tick_until(&mut app, |a| all_text(a).contains("second"));
    assert!(!all_text(&app).contains("first"));
}

#[test]
fn a_hung_drive_is_shown_at_once_and_asked_only_once() {
    let (t, mut app) = fixture();
    let (dead, live) = (t.path().join("adir"), t.path().join("bdir"));
    let (release, hold) = std::sync::mpsc::channel::<()>();
    let hold = Mutex::new(hold);
    let asked = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&asked);
    let (d, l) = (dead.clone(), live.clone());
    let stuck = dead.clone();
    app.drive_source = source(
        move || vec![drive("dead", &d), drive("live", &l)],
        move |root| {
            if root == stuck {
                count.fetch_add(1, Ordering::SeqCst);
                let _ = hold.lock().unwrap().recv();
            }
            space()
        },
    );
    app.drive_slow_after = Duration::from_secs(600);
    open(&mut app);
    assert_eq!(items(&app)[0], "로컬", "shown before any answer");
    tick_until(&mut app, |a| {
        all_text(a).contains("4.0G") && asked.load(Ordering::SeqCst) == 1
    });
    let row = |a: &App, i: usize| a.menu.as_ref().unwrap().menu.notes[i].trim().to_string();
    assert_eq!(row(&app, 1), "…");
    assert!(row(&app, 2).contains("4.0G"));
    // too slow: blank
    app.drive_slow_after = Duration::ZERO;
    tick_until(&mut app, |a| row(a, 1).is_empty());
    for _ in 0..5 {
        press(&mut app, KeyCode::Esc);
        open(&mut app);
        tick_until(&mut app, |a| row(a, 2).contains("4.0G"));
    }
    assert_eq!(asked.load(Ordering::SeqCst), 1, "no thread piles up");
    // it answers after all
    release.send(()).unwrap();
    tick_until(&mut app, |a| row(a, 1).contains("4.0G"));
}

#[test]
fn a_line_parts_drives_from_servers_and_the_cursor_steps_over_it() {
    let (t, mut app) = fixture();
    let cfg = t.path().join("sshc");
    fs::write(&cfg, "Host web\n").unwrap();
    app.ssh_config_path = Some(cfg);
    let a = t.path().join("adir");
    app.drive_source = source(move || vec![drive("a", &a)], |_| space());
    open(&mut app);
    tick_until(&mut app, |a| items(a).len() == 4);
    let menu = |a: &App| a.menu.as_ref().unwrap().menu.clone();
    assert_eq!(menu(&app).rules, [false, false, true, false]);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    assert_eq!(menu(&app).cursor, 3);
    press(&mut app, KeyCode::Up);
    assert_eq!(menu(&app).cursor, 1);
}

#[test]
fn typing_narrows_the_list_and_enter_takes_the_match() {
    let (t, mut app) = fixture();
    let (a, b) = (t.path().join("adir"), t.path().join("bdir"));
    let b2 = b.clone();
    app.drive_source = source(
        move || vec![drive("사진 'x'", &a), drive("music", &b2)],
        |_| Info::default(),
    );
    open(&mut app);
    tick_until(&mut app, |a| items(a).len() == 3);
    keys(&mut app, "사진");
    assert_eq!(items(&app).len(), 1);
    assert!(title(&app).contains("사진"), "{}", title(&app));
    press(&mut app, KeyCode::Backspace);
    press(&mut app, KeyCode::Backspace);
    assert_eq!(items(&app).len(), 3);
    keys(&mut app, "mus");
    press(&mut app, KeyCode::Enter);
    settle(&mut app);
    assert!(app.menu.is_none());
    assert_eq!(app.panels[0].cwd, b);
}

#[test]
fn a_drive_that_is_slow_to_open_does_not_hold_the_panel() {
    let (t, mut app) = fixture();
    let a = t.path().join("adir");
    let a2 = a.clone();
    app.drive_source = source(move || vec![drive("a", &a2)], |_| Info::default());
    let (release, hold) = std::sync::mpsc::channel::<()>();
    let hold = Mutex::new(hold);
    app.place_check = Arc::new(move |_| hold.lock().unwrap().recv().is_ok());
    app.cd_wait = Duration::ZERO;
    let from = app.panels[0].cwd.clone();
    open(&mut app);
    tick_until(&mut app, |a| items(a).len() == 2);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    app.tick();
    assert_eq!(app.panels[0].cwd, from);
    assert!(app.panels[0].loading.is_none(), "the panel stays usable");
    assert!(app.status.is_some(), "it says it waits");
    release.send(()).unwrap();
    tick_until(&mut app, |x| x.panels[0].cwd == a);
}

fn drawn(app: &App, w: u16, h: u16) -> String {
    let menu = &app.menu.as_ref().unwrap().menu;
    let theme = crate::theme::builtin("mdir").unwrap();
    let mut t = ratatui::Terminal::new(ratatui::backend::TestBackend::new(w, h)).unwrap();
    t.draw(|f| crate::menu::render(f, f.area(), menu, &theme))
        .unwrap();
    let buf = t.backend().buffer();
    let mut out = String::new();
    for y in 0..h {
        let mut x = 0;
        while x < w {
            let s = buf[(x, y)].symbol();
            out.push_str(s);
            x += if unicode_width::UnicodeWidthStr::width(s) > 1 {
                2
            } else {
                1
            };
        }
        out.push('\n');
    }
    out
}

#[test]
fn the_list_is_drawn_with_names_paths_space_and_a_divider_and_scrolls() {
    let (t, mut app) = fixture();
    let cfg = t.path().join("sshc");
    fs::write(&cfg, "Host web\n").unwrap();
    app.ssh_config_path = Some(cfg);
    app.drive_source = source(
        || {
            vec![
                drive("Root", Path::new("/")),
                drive("내 디스크", Path::new("/Volumes/내 디스크")),
            ]
        },
        |_| space(),
    );
    open(&mut app);
    tick_until(&mut app, |a| {
        items(a).len() == 5 && all_text(a).matches("4.0G").count() == 2
    });
    let shown = drawn(&app, 80, 12);
    let lines: Vec<&str> = shown.lines().filter(|l| l.contains('│')).collect();
    assert!(lines[0].contains("로컬"), "{shown}");
    assert!(
        lines[1].contains("Root") && lines[1].contains("1.0G"),
        "{shown}"
    );
    assert!(lines[2].contains("/Volumes/내 디스크"), "{shown}");
    assert!(lines[3].contains("───"), "{shown}");
    assert!(lines[4].contains("web"), "{shown}");
    // the space column lines up
    let at = |l: &str| unicode_width::UnicodeWidthStr::width(&l[..l.find("1.0G").unwrap()]);
    assert_eq!(at(lines[1]), at(lines[2]), "{shown}");
    press(&mut app, KeyCode::End);
    let small = drawn(&app, 80, 5);
    assert!(small.contains("web") && !small.contains("로컬"), "{small}");
}

#[test]
fn a_reopened_list_waits_again_for_the_space_and_keeps_no_old_number() {
    let (t, mut app) = fixture();
    let a = t.path().join("adir");
    let calls = Arc::new(AtomicUsize::new(0));
    let (release, hold) = std::sync::mpsc::channel::<()>();
    let hold = Mutex::new(hold);
    app.drive_source = source(
        move || vec![drive("a", &a)],
        // the first answer comes at once, the next one waits
        move |_| {
            if calls.fetch_add(1, Ordering::SeqCst) > 0 {
                let _ = hold.lock().unwrap().recv();
            }
            space()
        },
    );
    app.drive_slow_after = Duration::from_secs(600);
    open(&mut app);
    tick_until(&mut app, |a| all_text(a).contains("4.0G"));
    press(&mut app, KeyCode::Esc);
    open(&mut app);
    let note = |a: &App| a.menu.as_ref().unwrap().menu.notes[1].trim().to_string();
    assert_eq!(note(&app), "…");
    release.send(()).unwrap();
    tick_until(&mut app, |a| note(a).contains("4.0G"));
}

#[test]
fn the_help_page_names_the_key_of_the_list() {
    let km = crate::keymap::Keymap::preset("mdir").unwrap();
    let help = crate::help_table::to_lines(&crate::screen::help_sections(&km)).join("\n");
    assert!(help.contains("\\ g d"), "{help}");
    assert!(help.contains("드라이브·서버"), "{help}");
}

#[test]
fn releases_and_command_chords_are_not_typed() {
    let (_t, mut app) = fixture();
    open(&mut app);
    for (mods, kind) in [
        (KeyModifiers::NONE, KeyEventKind::Release),
        (KeyModifiers::SUPER, KeyEventKind::Press),
        (KeyModifiers::CONTROL, KeyEventKind::Press),
    ] {
        app.handle_key(KeyEvent::new_with_kind(KeyCode::Char('z'), mods, kind));
    }
    assert!(!title(&app).contains('/'), "{}", title(&app));
    assert_eq!(items(&app), ["로컬"]);
}

#[test]
fn the_action_has_a_config_name() {
    assert_eq!(Action::from_name("locations"), Some(Action::Locations));
    assert_eq!(Action::Locations.name(), "locations");
}

#[test]
fn an_app_starts_without_the_drives_of_this_machine() {
    // (on Windows the drive letters would otherwise be rows in every test)
    let (_t, app) = fixture();
    assert!(app.drives.is_empty(), "{:?}", app.drives);
}

#[test]
fn a_reread_that_only_warns_keeps_the_servers() {
    let (t, mut app) = fixture();
    let cfg = t.path().join("sshc");
    fs::write(&cfg, "Host kept\n").unwrap();
    app.ssh_config_path = Some(cfg.clone());
    open(&mut app);
    tick_until(&mut app, |a| all_text(a).contains("kept"));
    press(&mut app, KeyCode::Esc);
    // a folder where the file was: it cannot be read
    fs::remove_file(&cfg).unwrap();
    fs::create_dir(&cfg).unwrap();
    let before = app.settings.warnings.len();
    open(&mut app);
    tick_until(&mut app, |a| a.settings.warnings.len() > before);
    assert!(all_text(&app).contains("kept"), "{}", all_text(&app));
    assert_eq!(app.ssh_hosts.len(), 1);
}

/// An app with a drive check that waits to be released.
fn slow_check() -> (TempDir, App, PathBuf, std::sync::mpsc::Sender<()>) {
    let (t, mut app) = fixture();
    let a = t.path().join("adir");
    let (release, hold) = std::sync::mpsc::channel::<()>();
    let hold = Mutex::new(hold);
    app.place_check = Arc::new(move |_| hold.lock().unwrap().recv().is_ok());
    app.cd_wait = Duration::ZERO;
    (t, app, a, release)
}

#[track_caller]
fn stays(app: &mut App, release: std::sync::mpsc::Sender<()>) {
    let from = app.panels[0].cwd.clone();
    release.send(()).unwrap();
    tick_until(app, |a| a.place_asked.is_empty());
    settle(app);
    assert_eq!(app.panels[0].cwd, from, "the old check moved the panel");
}

#[test]
fn local_picked_after_a_slow_drive_cancels_it() {
    let (_t, mut app, a, release) = slow_check();
    let shown = a.clone();
    app.drive_source = source(move || vec![drive("a", &shown)], |_| Info::default());
    open(&mut app);
    tick_until(&mut app, |a| items(a).len() == 2);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    open(&mut app);
    press(&mut app, KeyCode::Enter);
    stays(&mut app, release);
}

#[test]
fn every_newer_pick_cancels_the_older_check() {
    // without a key in between, as nothing else would cancel it
    let (_t, mut app, a, release) = slow_check();
    app.go_to_drive(0, a.clone());
    app.switch_local(0);
    stays(&mut app, release);
    let (_t, mut app, a, release) = slow_check();
    app.go_to_drive(0, a.clone());
    app.go_to_place_on(0, app.panels[0].cwd.clone(), false);
    stays(&mut app, release);
    let (_t, mut app, a, release) = slow_check();
    app.cmd = crate::testutil::FakeCmd::new(|_| crate::testutil::ok(""));
    app.go_to_drive(0, a);
    app.connect_by_name(0, "somewhere", None);
    assert!(app.place_wanted.is_none());
    drop(release);
}

#[test]
fn a_mount_list_that_never_returns_leaves_the_space_blank() {
    let (t, mut app) = fixture();
    let a = t.path().join("adir");
    let calls = AtomicUsize::new(0);
    let (_release, hold) = std::sync::mpsc::channel::<()>();
    let hold = Mutex::new(hold);
    app.drive_source = source(
        move || {
            if calls.fetch_add(1, Ordering::SeqCst) > 0 {
                let _ = hold.lock().unwrap().recv();
            }
            vec![drive("a", &a)]
        },
        |_| space(),
    );
    app.drive_slow_after = Duration::from_secs(600);
    open(&mut app);
    tick_until(&mut app, |a| all_text(a).contains("4.0G"));
    press(&mut app, KeyCode::Esc);
    open(&mut app);
    let note = |a: &App| a.menu.as_ref().unwrap().menu.notes[1].trim().to_string();
    assert_eq!(note(&app), "…");
    app.drive_slow_after = Duration::ZERO;
    for _ in 0..50 {
        app.tick();
    }
    assert_eq!(note(&app), "");
}

#[test]
fn a_drive_that_went_and_came_back_is_asked_again() {
    let (t, mut app) = fixture();
    let a = t.path().join("adir");
    let there = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let calls = Arc::new(AtomicUsize::new(0));
    let (release, hold) = std::sync::mpsc::channel::<()>();
    let hold = Mutex::new(hold);
    let (seen, count) = (Arc::clone(&there), Arc::clone(&calls));
    app.drive_source = source(
        move || match seen.load(Ordering::SeqCst) {
            true => vec![drive("a", &a)],
            false => Vec::new(),
        },
        // the first one hangs, and answers late with another size
        move |_| {
            if count.fetch_add(1, Ordering::SeqCst) == 0 {
                let _ = hold.lock().unwrap().recv();
                return Info {
                    space: Some((7 << 30, 9 << 30)),
                    name: None,
                };
            }
            space()
        },
    );
    open(&mut app);
    tick_until(&mut app, |_| calls.load(Ordering::SeqCst) == 1);
    press(&mut app, KeyCode::Esc);
    there.store(false, Ordering::SeqCst);
    open(&mut app);
    tick_until(&mut app, |a| items(a).len() == 1);
    press(&mut app, KeyCode::Esc);
    there.store(true, Ordering::SeqCst);
    open(&mut app);
    tick_until(&mut app, |a| items(a).len() == 2 && a.places.list.is_none());
    assert_eq!(calls.load(Ordering::SeqCst), 1, "its thread still lives");
    // its answer is not taken, and the drive that is there now is asked
    release.send(()).unwrap();
    tick_until(&mut app, |a| all_text(a).contains("4.0G"));
    assert!(!all_text(&app).contains("9.0G"), "{}", all_text(&app));
}

#[test]
fn hung_drives_hold_no_more_than_the_cap_of_threads() {
    let (t, mut app) = fixture();
    let root = t.path().to_path_buf();
    let calls = Arc::new(AtomicUsize::new(0));
    let (release, hold) = std::sync::mpsc::channel::<()>();
    let hold = Mutex::new(hold);
    let count = Arc::clone(&calls);
    let reads = Arc::new(AtomicUsize::new(0));
    let read = Arc::clone(&reads);
    let cfg = t.path().join("sshc");
    fs::write(&cfg, "Host first\n").unwrap();
    app.ssh_config_path = Some(cfg.clone());
    app.drive_source = source(
        move || {
            read.fetch_add(1, Ordering::SeqCst);
            (0..20)
                .map(|i| drive("d", &root.join(format!("{i:02}"))))
                .collect()
        },
        move |_| {
            count.fetch_add(1, Ordering::SeqCst);
            let _ = hold.lock().unwrap().recv();
            space()
        },
    );
    app.drive_slow_after = Duration::from_secs(600);
    for n in 1..=4 {
        open(&mut app);
        // (a read of the ssh config left over would stand in for a later one)
        tick_until(&mut app, |a| {
            reads.load(Ordering::SeqCst) == n && a.places.list.is_none() && a.places.hosts.is_none()
        });
        press(&mut app, KeyCode::Esc);
    }
    // six ask drives at most; the mounts and the ssh config count apart
    tick_until(&mut app, |_| calls.load(Ordering::SeqCst) >= 6);
    assert_eq!(calls.load(Ordering::SeqCst), 6);
    assert_eq!(reads.load(Ordering::SeqCst), 4, "the mounts are still read");
    fs::write(&cfg, "Host second\n").unwrap();
    open(&mut app);
    tick_until(&mut app, |a| all_text(a).contains("second"));
    // those not asked yet say that they will be
    tick_until(&mut app, |a| a.places.list.is_none());
    assert_eq!(app.menu.as_ref().unwrap().menu.notes[20].trim(), "…");
    // when they answer, the rest are asked
    drop(release);
    tick_until(&mut app, |a| all_text(a).matches("4.0G").count() == 20);
}

/// The writing end of `fifo`, once a read waits on it.
#[cfg(unix)]
#[track_caller]
fn writer_of(fifo: &Path) -> fs::File {
    use std::os::unix::fs::OpenOptionsExt;
    let start = Instant::now();
    loop {
        let mut options = fs::OpenOptions::new();
        options.write(true).custom_flags(libc::O_NONBLOCK);
        match options.open(fifo) {
            Ok(file) => return file,
            Err(e) => assert!(start.elapsed() < Duration::from_secs(30), "no reader: {e}"),
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[cfg(unix)]
#[test]
fn a_hung_ssh_config_read_is_given_up_for_a_new_one() {
    let (t, mut app) = fixture();
    let cfg = t.path().join("sshc");
    let fifo = std::ffi::CString::new(cfg.to_str().unwrap()).unwrap();
    // SAFETY: a NUL-terminated path in the test's own folder.
    assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
    app.ssh_config_path = Some(cfg.clone());
    app.drive_slow_after = Duration::ZERO;
    open(&mut app);
    let mut old_read = writer_of(&cfg);
    press(&mut app, KeyCode::Esc);
    let old = t.path().join("sshc.old");
    fs::rename(&cfg, &old).unwrap();
    fs::write(&cfg, "Host fresh\n").unwrap();
    open(&mut app);
    tick_until(&mut app, |a| all_text(a).contains("fresh"));
    // the old read answers at last: it is not taken
    std::io::Write::write_all(&mut old_read, b"Host stale\n").unwrap();
    drop(old_read);
    tick_until(&mut app, |a| a.places.live_reads().1 == 0);
    app.tick();
    assert!(!all_text(&app).contains("stale"), "{}", all_text(&app));
}

/// The place of `~/.ssh/config` hangs: its reads must not use up the threads
/// the mount list is read with.
#[cfg(unix)]
#[test]
fn a_hung_ssh_config_takes_two_threads_and_leaves_the_drives_their_own() {
    let (t, mut app) = fixture();
    let cfg = t.path().join("sshc");
    let fifo = std::ffi::CString::new(cfg.to_str().unwrap()).unwrap();
    // SAFETY: a NUL-terminated path in the test's own folder.
    assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
    app.ssh_config_path = Some(cfg.clone());
    app.drive_slow_after = Duration::ZERO;
    let root = t.path().join("adir");
    let name = Arc::new(Mutex::new("one"));
    let now = Arc::clone(&name);
    app.drive_source = source(
        move || vec![drive(*now.lock().unwrap(), &root)],
        |_| space(),
    );
    for _ in 0..10 {
        open(&mut app);
        tick_until(&mut app, |a| {
            a.places.live_reads().0 == 0 && a.places.list.is_none()
        });
        press(&mut app, KeyCode::Esc);
    }
    *name.lock().unwrap() = "two";
    open(&mut app);
    tick_until(&mut app, |a| all_text(a).contains("two"));
    assert_eq!(app.places.live_reads(), (0, 2));
    // end the waiting reads: one may still be on its way to the open, so
    // write ends are opened until none is left
    let start = Instant::now();
    while app.places.live_reads().1 != 0 {
        assert!(start.elapsed() < Duration::from_secs(30), "a read hangs");
        use std::os::unix::fs::OpenOptionsExt;
        let mut options = fs::OpenOptions::new();
        // (no reader at this moment: the open fails, try again)
        let _ = options
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&cfg);
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn a_volume_without_a_name_any_more_loses_the_old_one() {
    let (t, mut app) = fixture();
    let root = t.path().join("adir");
    let card = Arc::new(Mutex::new(Some("CARD")));
    let now = Arc::clone(&card);
    app.drive_source = source(
        move || vec![drive("", &root)],
        move |_| Info {
            space: Some((1 << 30, 4 << 30)),
            name: now.lock().unwrap().map(String::from),
        },
    );
    open(&mut app);
    tick_until(&mut app, |a| all_text(a).contains("CARD"));
    press(&mut app, KeyCode::Esc);
    // the card is out
    *card.lock().unwrap() = None;
    open(&mut app);
    tick_until(&mut app, |a| !all_text(a).contains("CARD"));
}

thread_local! {
    static CLOCK: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static BASE: Instant = Instant::now();
}

/// A clock that only `later` moves.
fn mono() -> Instant {
    BASE.with(|b| *b) + Duration::from_millis(CLOCK.with(std::cell::Cell::get))
}

fn later(by: Duration) {
    CLOCK.with(|c| c.set(c.get() + by.as_millis() as u64));
}

/// Checks of a folder named `dead…` hang until the sender is dropped; the
/// count is of those that began.
fn dead_checks() -> (TempDir, App, Arc<AtomicUsize>, std::sync::mpsc::Sender<()>) {
    let (t, mut app) = fixture();
    let (release, hold) = std::sync::mpsc::channel::<()>();
    let hold = Mutex::new(hold);
    let began = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&began);
    app.place_check = Arc::new(move |dir| {
        let name = dir.file_name().unwrap_or_default().to_string_lossy();
        if !name.starts_with("dead") {
            return true;
        }
        count.fetch_add(1, Ordering::SeqCst);
        let _ = hold.lock().unwrap().recv();
        false
    });
    app.cd_wait = Duration::ZERO;
    app.mono = mono;
    app.drive_slow_after = Duration::from_secs(2);
    (t, app, began, release)
}

fn pick_dead(t: &TempDir, app: &mut App, n: usize) {
    for i in 0..n {
        app.go_to_drive(0, t.path().join(format!("dead {i} '죽음'")));
    }
}

#[test]
fn checks_stuck_for_long_do_not_hold_up_a_healthy_drive() {
    let (t, mut app, _, release) = dead_checks();
    pick_dead(&t, &mut app, 4);
    later(Duration::from_secs(2));
    let live = t.path().join("adir");
    app.go_to_drive(0, live.clone());
    tick_until(&mut app, |a| a.panels[0].cwd == live);
    drop(release);
}

#[test]
fn a_drive_queued_behind_fresh_checks_starts_when_they_grow_old() {
    let (t, mut app, _, release) = dead_checks();
    pick_dead(&t, &mut app, 4);
    let live = t.path().join("adir");
    app.go_to_drive(0, live.clone());
    app.tick();
    assert_eq!(app.status.as_deref(), Some(place_wait_msg()), "queued");
    later(Duration::from_millis(1999));
    app.tick();
    assert_eq!(app.status.as_deref(), Some(place_wait_msg()), "still young");
    later(Duration::from_millis(1));
    assert!(app.tick(), "the note changes");
    assert_ne!(app.status.as_deref(), Some(place_wait_msg()));
    tick_until(&mut app, |a| a.panels[0].cwd == live);
    assert_eq!(app.status, None);
    drop(release);
}

#[test]
fn old_stuck_checks_still_have_a_hard_limit() {
    let (t, mut app, began, release) = dead_checks();
    for i in 0..12 {
        app.go_to_drive(0, t.path().join(format!("dead{i}")));
        later(Duration::from_secs(2));
        app.tick();
    }
    tick_until(&mut app, |_| began.load(Ordering::SeqCst) >= 8);
    assert_eq!(app.place_asked.len(), 8);
    assert_eq!(app.status.as_deref(), Some(place_wait_msg()));
    // they answer: nothing stays counted
    drop(release);
    tick_until(&mut app, |a| a.place_asked.is_empty());
}

#[test]
fn a_pending_list_is_built_again_only_when_a_row_changes() {
    let (t, mut app) = fixture();
    let (dead, live) = (t.path().join("adir"), t.path().join("bdir"));
    let (release, hold) = std::sync::mpsc::channel::<()>();
    let hold = Mutex::new(hold);
    let stuck = dead.clone();
    app.drive_source = source(
        move || vec![drive("dead", &dead), drive("live", &live)],
        move |root| {
            if root == stuck {
                let _ = hold.lock().unwrap().recv();
            }
            space()
        },
    );
    app.drive_slow_after = Duration::from_secs(600);
    open(&mut app);
    tick_until(&mut app, |a| all_text(a).contains("4.0G"));
    app.tick();
    let builds = app.places.builds.get();
    for _ in 0..20 {
        assert!(!app.tick_locations());
    }
    assert_eq!(app.places.builds.get(), builds, "nothing changed");
    // the row turns slow: once
    app.drive_slow_after = Duration::ZERO;
    assert!(app.tick_locations());
    for _ in 0..20 {
        assert!(!app.tick_locations());
    }
    assert_eq!(app.places.builds.get(), builds + 1);
    release.send(()).unwrap();
    tick_until(&mut app, |a| all_text(a).matches("4.0G").count() == 2);
}

/// Drives named `dead…` never answer (until the sender is dropped); the
/// count is of those asked.
fn dead_drives(dead: usize) -> (TempDir, App, Arc<AtomicUsize>, std::sync::mpsc::Sender<()>) {
    let (t, mut app) = fixture();
    let root = t.path().to_path_buf();
    let (release, hold) = std::sync::mpsc::channel::<()>();
    let hold = Mutex::new(hold);
    let asked = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&asked);
    app.drive_source = source(
        move || {
            let mut drives: Vec<Drive> = (0..dead)
                .map(|i| drive("d", &root.join(format!("dead{i:02}"))))
                .collect();
            drives.push(drive("live '산'", &root.join("live")));
            drives
        },
        move |root| {
            if root.ends_with("live") {
                return space();
            }
            count.fetch_add(1, Ordering::SeqCst);
            let _ = hold.lock().unwrap().recv();
            Info::default()
        },
    );
    (t, app, asked, release)
}

#[test]
fn six_drives_stuck_for_long_do_not_blank_the_seventh() {
    let (_t, mut app, asked, release) = dead_drives(6);
    app.drive_slow_after = Duration::from_secs(600);
    open(&mut app);
    tick_until(&mut app, |a| {
        asked.load(Ordering::SeqCst) == 6 && a.places.list.is_none()
    });
    app.tick();
    assert!(!all_text(&app).contains("4.0G"), "still young");
    // they grow old, with the list open and no answer
    app.drive_slow_after = Duration::ZERO;
    tick_until(&mut app, |a| all_text(a).contains("4.0G"));
    drop(release);
}

#[test]
fn old_stuck_drives_still_have_a_hard_limit_of_threads() {
    let (_t, mut app, asked, release) = dead_drives(20);
    app.drive_slow_after = Duration::ZERO;
    open(&mut app);
    tick_until(&mut app, |_| asked.load(Ordering::SeqCst) >= 12);
    for _ in 0..20 {
        app.tick();
    }
    assert_eq!(app.places.asking.len(), 12);
    // they answer: the rest are asked
    drop(release);
    tick_until(&mut app, |a| all_text(a).contains("4.0G"));
}

#[test]
fn a_panicking_folder_check_still_answers_and_frees_its_slot() {
    let (t, mut app) = fixture();
    let calls = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&calls);
    app.place_check = Arc::new(move |_| {
        count.fetch_add(1, Ordering::SeqCst);
        panic!("check blew up")
    });
    app.cd_wait = Duration::ZERO;
    let from = app.panels[0].cwd.clone();
    let dir = t.path().join("망가진 '드라이브'");
    for n in 1..=2 {
        app.go_to_drive(0, dir.clone());
        tick_until(&mut app, |a| a.place_asked.is_empty());
        assert_eq!(calls.load(Ordering::SeqCst), n, "asked again");
        assert_eq!(app.place_wanted, None);
        assert_eq!(app.panels[0].cwd, from);
    }
}

#[test]
fn replugging_a_hung_drive_never_starts_a_second_thread_for_it() {
    let (t, mut app) = fixture();
    let root = t.path().to_path_buf();
    let dead = root.join("dead '뽑힘'");
    let plugged = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let calls = Arc::new(AtomicUsize::new(0));
    let (release, hold) = std::sync::mpsc::channel::<()>();
    let hold = Mutex::new(hold);
    let (there, count, stuck) = (Arc::clone(&plugged), Arc::clone(&calls), dead.clone());
    app.drive_source = source(
        move || {
            let mut drives = vec![drive("live", &root.join("live"))];
            if there.load(Ordering::SeqCst) {
                drives.push(drive("dead", &dead));
            }
            drives
        },
        move |asked| {
            if asked == stuck {
                count.fetch_add(1, Ordering::SeqCst);
                let _ = hold.lock().unwrap().recv();
            }
            space()
        },
    );
    app.drive_slow_after = Duration::from_secs(600);
    for i in 0..30 {
        plugged.store(i % 2 == 0, Ordering::SeqCst);
        open(&mut app);
        tick_until(&mut app, |a| {
            a.places.list.is_none() && all_text(a).contains("4.0G")
        });
        press(&mut app, KeyCode::Esc);
    }
    assert_eq!(app.places.live_drive_threads(), 1, "one for the dead one");
    plugged.store(true, Ordering::SeqCst);
    open(&mut app);
    tick_until(&mut app, |a| a.places.list.is_none() && items(a).len() == 3);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    // once it returns, the drive that is there now is asked
    release.send(()).unwrap();
    tick_until(&mut app, |_| calls.load(Ordering::SeqCst) == 2);
    drop(release);
    tick_until(&mut app, |a| all_text(a).matches("4.0G").count() == 2);
}

#[test]
fn folders_of_a_dead_mount_leave_room_for_other_mounts() {
    let (t, mut app, began, release) = dead_checks();
    let mount = t.path().join("dead mount");
    let nested = mount.join("disk");
    fs::create_dir_all(&nested).unwrap();
    app.drives = vec![
        drive("root", Path::new("/")),
        drive("dead", &mount),
        drive("disk", &nested),
    ];
    for i in 0..8 {
        app.go_to_drive(0, mount.join(format!("dead{i}")));
    }
    tick_until(&mut app, |_| began.load(Ordering::SeqCst) >= 2);
    assert_eq!(app.place_asked.len(), 2);
    assert_eq!(app.status.as_deref(), Some(place_wait_msg()));
    // a mount inside it is another one
    app.go_to_drive(0, nested.clone());
    tick_until(&mut app, |a| a.panels[0].cwd == nested);
    // (folders of no listed mount but `/` are not held to the mount limit)
    pick_dead(&t, &mut app, 2);
    assert_eq!(app.place_asked.len(), 4);
    drop(release);
}

#[test]
fn a_late_answer_serves_the_folder_picked_again() {
    let (t, mut app) = fixture();
    let (x, y) = (t.path().join("adir"), t.path().join("bdir"));
    let (release, hold) = std::sync::mpsc::channel::<()>();
    let hold = Mutex::new(hold);
    let calls = Arc::new(AtomicUsize::new(0));
    let (count, stuck) = (Arc::clone(&calls), x.clone());
    app.place_check = Arc::new(move |dir| {
        if dir == stuck {
            count.fetch_add(1, Ordering::SeqCst);
            let _ = hold.lock().unwrap().recv();
        }
        true
    });
    app.cd_wait = Duration::ZERO;
    app.go_to_drive(0, x.clone());
    app.go_to_drive(0, y.clone());
    tick_until(&mut app, |a| a.panels[0].cwd == y);
    app.go_to_drive(0, x.clone());
    release.send(()).unwrap();
    tick_until(&mut app, |a| a.panels[0].cwd == x);
    assert_eq!(calls.load(Ordering::SeqCst), 1, "asked once");
}

#[test]
fn a_panicking_drive_still_answers() {
    let (t, mut app) = fixture();
    let a = t.path().join("adir");
    let calls = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&calls);
    app.drive_source = source(
        move || vec![drive("a", &a)],
        move |_| {
            count.fetch_add(1, Ordering::SeqCst);
            panic!("drive blew up")
        },
    );
    app.drive_slow_after = Duration::from_secs(600);
    for n in 1..=2 {
        open(&mut app);
        tick_until(&mut app, |a| {
            calls.load(Ordering::SeqCst) == n && a.places.asking.is_empty()
        });
        assert_eq!(app.menu.as_ref().unwrap().menu.notes[1].trim(), "");
        press(&mut app, KeyCode::Esc);
    }
}

#[test]
fn a_drive_that_waits_its_turn_shows_that_it_will_be_asked() {
    let (_t, mut app, asked, release) = dead_drives(6);
    app.drive_slow_after = Duration::from_secs(600);
    open(&mut app);
    tick_until(&mut app, |a| {
        asked.load(Ordering::SeqCst) == 6 && a.places.list.is_none()
    });
    app.tick();
    assert_eq!(app.menu.as_ref().unwrap().menu.notes[7].trim(), "…");
    drop(release);
}
