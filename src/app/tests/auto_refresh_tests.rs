//! HDIR-181: automatic refresh

use super::*;
use crate::watch::{FailKind, WatchMsg, WatchState, fake::FakeWatcher};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

struct Clock(Mutex<Instant>);

struct Env {
    _tmp: TempDir,
    app: App,
    fake: FakeWatcher,
    clock: Arc<Clock>,
    left: PathBuf,
    right: PathBuf,
}

/// Left: a.txt b.txt c.txt; right: x.txt. A fake watcher and clock.
fn env() -> Env {
    let tmp = tempfile::tempdir().unwrap();
    let left = tmp.path().join("left dir '한글'");
    let right = tmp.path().join("right");
    fs::create_dir(&left).unwrap();
    fs::create_dir(&right).unwrap();
    for n in ["a.txt", "b.txt", "c.txt"] {
        fs::write(left.join(n), "x").unwrap();
    }
    fs::write(right.join("x.txt"), "x").unwrap();
    let mut app = App::new(left, right);
    let left = app.panels[0].cwd.clone();
    let right = app.panels[1].cwd.clone();
    let fake = FakeWatcher::default();
    let clock = Arc::new(Clock(Mutex::new(Instant::now())));
    let c = Arc::clone(&clock);
    app.watch = WatchState::with_watcher(
        Box::new(fake.clone()),
        Arc::new(move || *c.0.lock().unwrap()),
    );
    Env {
        _tmp: tmp,
        app,
        fake,
        clock,
        left,
        right,
    }
}

impl Env {
    fn advance(&mut self, ms: u64) {
        *self.clock.0.lock().unwrap() += Duration::from_millis(ms);
    }
    /// Tick, then wait for loads to land (ticking at the same time).
    fn settle(&mut self) {
        self.app.tick();
        settle(&mut self.app);
        self.app.tick();
    }
    /// An outside change in the left folder, then `ms` of quiet.
    fn change_left(&mut self, ms: u64) {
        self.app.tick();
        self.fake.changed_in(&self.left);
        self.app.tick();
        self.advance(ms);
    }
    fn loads(&self) -> u64 {
        self.app.next_load_id
    }
}

#[test]
fn watch_app_registers_both_local_panels() {
    let mut e = env();
    e.app.tick();
    let mut paths: Vec<_> = e.fake.active().into_iter().map(|(_, p)| p).collect();
    paths.sort();
    let mut want = vec![e.left.clone(), e.right.clone()];
    want.sort();
    assert_eq!(paths, want);
}

#[test]
fn watch_app_same_folder_in_both_panels_is_one_watch() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf(), tmp.path().to_path_buf());
    let fake = FakeWatcher::default();
    app.watch = WatchState::with_watcher(Box::new(fake.clone()), Arc::new(Instant::now));
    app.tick();
    assert_eq!(fake.active().len(), 1);
}

#[test]
fn watch_app_a_folder_change_moves_the_watch() {
    let mut e = env();
    let sub = e.left.join("sub");
    fs::create_dir(&sub).unwrap();
    e.app.reload_panel(0, None);
    e.settle();
    e.fake.clear_calls();
    cursor_to(&mut e.app, "sub");
    press(&mut e.app, KeyCode::Enter);
    e.settle();
    assert_eq!(e.app.panels[0].cwd, sub);
    assert!(e.fake.active().iter().any(|(_, p)| *p == sub));
    assert!(!e.fake.active().iter().any(|(_, p)| *p == e.left));
    assert!(e.fake.active().iter().any(|(_, p)| *p == e.right));
}

#[test]
fn watch_app_remote_archive_and_trash_panels_are_not_watched() {
    let mut e = env();
    let sess = crate::testutil::session(crate::testutil::FakeCmd::new(|_| crate::testutil::ok("")));
    e.app.panels[0].location = Location::Remote(sess);
    e.app.panels[0].cwd = PathBuf::from("/srv");
    e.app.trash_views[1] = Some(TrashView::new(e.right.clone()));
    e.app.tick();
    assert!(e.fake.active().is_empty(), "{:?}", e.fake.active());
}

#[test]
fn watch_app_inside_an_archive_is_not_watched() {
    let mut e = env();
    archive_app::make_zip(&e.left.join("a.zip"));
    e.app.reload_panel(0, None);
    e.settle();
    cursor_to(&mut e.app, "a.zip");
    press(&mut e.app, KeyCode::Enter);
    e.settle();
    assert!(e.app.panels[0].location.is_archive());
    assert!(!e.fake.active().iter().any(|(_, p)| p.starts_with(&e.left)));
    assert!(e.fake.active().iter().any(|(_, p)| *p == e.right));
}

#[test]
fn watch_app_auto_refresh_false_registers_nothing() {
    let cfg = config_with("auto_refresh = false\n");
    let mut e = env();
    e.app.configure(Some(cfg.path().to_path_buf()), None);
    e.app.tick();
    assert!(e.fake.active().is_empty());
    assert!(e.fake.calls().is_empty());
}

#[test]
fn watch_app_turning_it_off_in_the_config_drops_the_watches() {
    let cfg = config_with("auto_refresh = true\n");
    let mut e = env();
    e.app.configure(Some(cfg.path().to_path_buf()), None);
    e.app.tick();
    assert_eq!(e.fake.active().len(), 2);
    fs::write(cfg.path().join("config.toml"), "auto_refresh = false\n").unwrap();
    e.app.reload_config();
    let start = Instant::now();
    while e.app.task.is_some() {
        e.app.tick();
        assert!(start.elapsed() < Duration::from_secs(30));
        std::thread::sleep(Duration::from_millis(2));
    }
    e.app.tick();
    assert!(e.fake.active().is_empty());
}

#[test]
fn watch_app_an_event_reloads_the_panel_once_after_the_quiet_time() {
    let mut e = env();
    e.app.tick();
    let before = e.loads();
    e.change_left(100);
    e.app.tick();
    assert_eq!(e.loads(), before, "too early");
    fs::write(e.left.join("new.txt"), "n").unwrap();
    e.advance(150);
    e.settle();
    assert_eq!(e.loads(), before + 1);
    assert!(e.app.panels[0].entries.iter().any(|x| x.name == "new.txt"));
    e.advance(5000);
    e.settle();
    assert_eq!(e.loads(), before + 1, "no more reloads");
}

#[test]
fn watch_app_idle_means_no_reloads_at_all() {
    let mut e = env();
    e.app.tick();
    let before = e.loads();
    for _ in 0..20 {
        e.advance(1000);
        e.app.tick();
    }
    assert_eq!(e.loads(), before);
}

#[test]
fn watch_app_cursor_selection_and_filter_survive_a_refresh() {
    let mut e = env();
    e.app.tick();
    cursor_to(&mut e.app, "b.txt");
    e.app.panels[0].selected.insert("a.txt".into());
    e.app.panels[0].selected.insert("c.txt".into());
    e.app.panels[0].scroll = 1;
    // a file appears before the cursor
    fs::write(e.left.join("0first.txt"), "n").unwrap();
    e.change_left(250);
    e.settle();
    assert!(
        e.app.panels[0]
            .entries
            .iter()
            .any(|x| x.name == "0first.txt")
    );
    assert_eq!(name_at(&e.app, 0), "b.txt");
    assert!(e.app.panels[0].scroll <= e.app.panels[0].cursor);
    let mut sel: Vec<_> = e.app.panels[0].selected.iter().cloned().collect();
    sel.sort();
    assert_eq!(sel, vec![OsString::from("a.txt"), OsString::from("c.txt")]);
}

#[test]
fn watch_app_the_quick_filter_survives_a_refresh() {
    let mut e = env();
    e.app.tick();
    e.app.panels[0].set_filter("txt");
    fs::write(e.left.join("n.txt"), "n").unwrap();
    fs::write(e.left.join("n.dat"), "n").unwrap();
    e.change_left(250);
    e.settle();
    let names: Vec<_> = e.app.panels[0]
        .entries
        .iter()
        .map(|x| x.name.clone())
        .collect();
    assert!(names.contains(&"n.txt".to_string()), "{names:?}");
    assert!(!names.contains(&"n.dat".to_string()), "{names:?}");
    assert_eq!(e.app.panels[0].filter(), Some("txt"));
}

#[test]
fn watch_app_a_load_in_progress_is_not_overlapped_and_one_follows() {
    let mut e = env();
    e.app.tick();
    let gate = gate_loader(&mut e.app);
    let held = gate.lock().unwrap();
    e.app.reload_panel(0, None); // in flight, held back
    let before = e.loads();
    e.change_left(250);
    e.app.tick();
    e.advance(3000);
    e.app.tick();
    assert!(e.app.panels[0].loading.is_some());
    assert_eq!(e.loads(), before, "no second load while one runs");
    drop(held);
    e.settle();
    assert_eq!(e.loads(), before + 1, "one follows");
    e.advance(3000);
    e.settle();
    assert_eq!(e.loads(), before + 1);
}

#[test]
fn watch_app_a_burst_of_events_is_capped() {
    let mut e = env();
    e.app.tick();
    let before = e.loads();
    // 10 s of events every 20 ms
    for _ in 0..500 {
        e.fake.changed_in(&e.left);
        e.app.tick();
        e.advance(20);
        if e.app.panels[0].loading.is_some() {
            settle(&mut e.app);
        }
    }
    settle(&mut e.app);
    let n = e.loads() - before;
    assert!(n >= 1, "never reloaded");
    assert!(n <= 10, "{n} reloads in 10 s");
}

/// A copy of a.txt held at its overwrite question, with a fake
/// watcher and clock: (app, watcher, clock, the left folder).
fn held_job() -> (TempDir, App, FakeWatcher, Arc<Clock>, PathBuf) {
    let (t, mut app) = fixture_job();
    let fake = FakeWatcher::default();
    let clock = Arc::new(Clock(Mutex::new(Instant::now())));
    let c = Arc::clone(&clock);
    app.watch = WatchState::with_watcher(
        Box::new(fake.clone()),
        Arc::new(move || *c.0.lock().unwrap()),
    );
    app.tick();
    start_conflict(&mut app, &t);
    app.dialog = None;
    assert!(app.job.is_some());
    let src = app.panels[0].cwd.clone();
    (t, app, fake, clock, src)
}

/// One change in `src`, then enough time for a reload even while busy.
fn change_and_wait(app: &mut App, fake: &FakeWatcher, clock: &Clock, src: &Path) {
    fake.changed_in(src);
    app.tick();
    *clock.0.lock().unwrap() += Duration::from_millis(2500);
    app.tick();
}

fn finish_held(app: &mut App) {
    app.job_list = None;
    app.dialog = None;
    if let Some(j) = app.job.as_ref() {
        j.handle.answer(ConflictAnswer::Skip);
    }
    wait_idle(app);
}

#[test]
fn watch_app_waits_while_the_job_list_is_open() {
    let (_t, mut app, fake, clock, src) = held_job();
    press_mods(&mut app, KeyCode::Char('j'), KeyModifiers::ALT);
    assert!(app.job_list.is_some());
    let before = app.next_load_id;
    change_and_wait(&mut app, &fake, &clock, &src);
    assert_eq!(app.next_load_id, before, "reloaded under the job list");
    app.job_list = None;
    app.tick();
    assert_eq!(app.next_load_id, before + 1, "caught up once closed");
    finish_held(&mut app);
}

/// A queued job takes the selection with it and gives it back when
/// it is cancelled: an auto reload in between must not lose it.
#[test]
fn watch_app_an_auto_reload_between_queueing_and_giving_back_keeps_the_selection() {
    let (_t, mut app, fake, clock, src) = held_job();
    cursor_to(&mut app, "b.txt");
    press(&mut app, KeyCode::Char(' '));
    press(&mut app, KeyCode::F(5));
    press(&mut app, KeyCode::Enter);
    assert!(app.panels[0].selected.is_empty(), "the job has it now");
    // something outside hdir changes the folder while the job waits
    fs::write(src.join("outside.txt"), "x").unwrap();
    let before = app.next_load_id;
    change_and_wait(&mut app, &fake, &clock, &src);
    assert_eq!(app.next_load_id, before + 1, "the auto reload ran");
    settle(&mut app);
    assert!(
        app.panels[0]
            .entries
            .iter()
            .any(|x| x.name == "outside.txt")
    );
    // cancel the waiting job from the list: its selection comes back
    press_mods(&mut app, KeyCode::Char('j'), KeyModifiers::ALT);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Delete);
    press(&mut app, KeyCode::Esc);
    assert!(app.panels[0].selected.contains(OsStr::new("b.txt")));
    // and a later auto reload keeps it, without a "disappeared" notice
    app.status = None;
    change_and_wait(&mut app, &fake, &clock, &src);
    settle(&mut app);
    assert!(app.panels[0].selected.contains(OsStr::new("b.txt")));
    finish_held(&mut app);
    // the job is over: nothing keeps the notice back any more
    assert!(!app.busy());
    settle(&mut app);
    app.status = None;
    *clock.0.lock().unwrap() += Duration::from_millis(3000);
    change_and_wait(&mut app, &fake, &clock, &src);
    settle(&mut app);
    assert!(app.panels[0].selected.contains(OsStr::new("b.txt")));
    assert_eq!(app.status, None);
}

/// The selection comes back while an auto reload is still reading:
/// the result that lands afterwards must not drop it.
#[test]
fn watch_app_a_selection_given_back_during_an_auto_reload_survives_it() {
    let (_t, mut app, fake, clock, src) = held_job();
    cursor_to(&mut app, "b.txt");
    press(&mut app, KeyCode::Char(' '));
    press(&mut app, KeyCode::F(5));
    press(&mut app, KeyCode::Enter);
    assert!(app.panels[0].selected.is_empty(), "the job has it now");
    let gate = gate_loader(&mut app);
    let held = gate.lock().unwrap();
    fs::write(src.join("outside.txt"), "x").unwrap();
    change_and_wait(&mut app, &fake, &clock, &src);
    assert!(app.panels[0].loading.is_some(), "the reload is running");
    press_mods(&mut app, KeyCode::Char('j'), KeyModifiers::ALT);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Delete);
    press(&mut app, KeyCode::Esc);
    assert!(app.panels[0].selected.contains(OsStr::new("b.txt")));
    drop(held);
    settle(&mut app);
    assert!(
        app.panels[0]
            .entries
            .iter()
            .any(|x| x.name == "outside.txt")
    );
    assert!(app.panels[0].selected.contains(OsStr::new("b.txt")));
    finish_held(&mut app);
}
#[test]
fn watch_app_a_running_job_stretches_the_gap() {
    let (_t, mut app) = fixture_job();
    let fake = FakeWatcher::default();
    let clock = Arc::new(Clock(Mutex::new(Instant::now())));
    let c = Arc::clone(&clock);
    app.watch = WatchState::with_watcher(
        Box::new(fake.clone()),
        Arc::new(move || *c.0.lock().unwrap()),
    );
    app.tick();
    let src = app.panels[0].cwd.clone();
    // the first event reloads the panel after the quiet time
    fake.changed_in(&src);
    app.tick();
    *clock.0.lock().unwrap() += Duration::from_millis(250);
    app.tick();
    settle(&mut app);
    let after_first = app.next_load_id;
    // a background task keeps the app busy until it is released
    let (release, hold) = std::sync::mpsc::channel::<()>();
    app.task = Some(BgTask::spawn(BgKind::ConfigReload, move || {
        let _ = hold.recv();
        BgResult::Settings(Box::new(config::load_settings(None)), false)
    }));
    fake.changed_in(&src);
    app.tick();
    *clock.0.lock().unwrap() += Duration::from_millis(700);
    app.tick();
    assert_eq!(app.next_load_id, after_first, "busy: wait longer");
    *clock.0.lock().unwrap() += Duration::from_millis(1500);
    app.tick();
    assert_eq!(app.next_load_id, after_first + 1);
    drop(release); // the worker ends
    app.task = None;
}

#[test]
fn watch_app_a_failure_is_shown_once() {
    let mut e = env();
    e.app.tick();
    e.fake.fail_in(&e.left, FailKind::Limit);
    e.app.tick();
    let first = e.app.status.clone().expect("a message");
    assert!(first.contains("inotify"), "{first}");
    e.app.status = None;
    e.fake.fail_in(&e.right, FailKind::Limit);
    e.app.tick();
    assert_eq!(e.app.status, None, "same kind: not repeated");
}

#[test]
fn watch_app_unknown_watch_ids_are_ignored() {
    let mut e = env();
    e.app.tick();
    let before = e.loads();
    e.fake.push(WatchMsg::Changed(9999));
    e.app.tick();
    e.advance(2000);
    e.app.tick();
    assert_eq!(e.loads(), before);
}

// ---- an automatic reload is quiet

fn shows_loading(app: &mut App) -> bool {
    let rows = draw_app(app, 100, 20).join("\n");
    rows.contains("읽는 중") || rows.contains("Loading")
}

#[test]
fn watch_app_an_auto_reload_in_flight_shows_no_loading_text() {
    let mut e = env();
    e.app.tick();
    let gate = gate_loader(&mut e.app);
    let held = gate.lock().unwrap();
    e.change_left(250);
    e.app.tick();
    assert!(e.app.panels[0].loading.is_some(), "the reload is running");
    assert!(!shows_loading(&mut e.app), "auto reload must be quiet");
    drop(held);
    e.settle();
    // the user's own reload still shows it
    let held = gate.lock().unwrap();
    e.app.reload_panel(0, None);
    assert!(shows_loading(&mut e.app));
    drop(held);
    e.settle();
}

fn dev_env() -> Env {
    let mut e = env();
    e.app.set_mode(Mode::Dev);
    e.app.preview_debounce = Duration::ZERO;
    e.app.tick();
    cursor_to(&mut e.app, "a.txt");
    settle_preview(&mut e.app);
    e
}

#[test]
fn watch_app_an_auto_reload_keeps_the_preview_when_the_cursor_file_is_unchanged() {
    let mut e = dev_env();
    let id = e.app.preview.latest_id;
    fs::write(e.left.join("new.txt"), "n").unwrap();
    e.change_left(250);
    e.settle();
    settle_preview(&mut e.app);
    assert!(e.app.panels[0].entries.iter().any(|x| x.name == "new.txt"));
    assert_eq!(e.app.preview.latest_id, id, "preview was asked again");
}

#[test]
fn watch_app_an_auto_reload_refreshes_the_preview_when_the_cursor_file_changed() {
    let mut e = dev_env();
    let id = e.app.preview.latest_id;
    fs::write(e.left.join("a.txt"), "now it is longer").unwrap();
    e.change_left(250);
    e.settle();
    assert!(e.app.preview.latest_id > id);
}

#[test]
fn watch_app_the_other_panels_auto_reload_leaves_the_preview_alone() {
    let mut e = dev_env();
    let id = e.app.preview.latest_id;
    fs::write(e.right.join("y.txt"), "y").unwrap();
    e.app.tick();
    e.fake.changed_in(&e.right);
    e.app.tick();
    e.advance(250);
    e.settle();
    assert!(e.app.panels[1].entries.iter().any(|x| x.name == "y.txt"));
    assert_eq!(e.app.preview.latest_id, id);
}

#[test]
fn watch_app_a_selection_lost_to_an_auto_reload_is_reported() {
    let mut e = env();
    e.app.tick();
    e.app.panels[0].selected.insert("a.txt".into());
    e.app.panels[0].selected.insert("b.txt".into());
    fs::remove_file(e.left.join("a.txt")).unwrap();
    e.app.status = None;
    e.change_left(250);
    e.settle();
    let st = e.app.status.clone().expect("a message");
    assert!(
        st.contains("1") && (st.contains("사라짐") || st.contains("disappeared")),
        "{st}"
    );
    let sel: Vec<_> = e.app.panels[0].selected.iter().cloned().collect();
    assert_eq!(sel, vec![OsString::from("b.txt")]);
    // nothing lost, nothing said
    e.app.status = None;
    e.advance(3000);
    e.change_left(250);
    e.settle();
    assert_eq!(e.app.status, None);
}

/// While hdir's own job or task runs, files leaving the selection
/// are its own work (a delete, a move), not news.
#[test]
fn watch_app_a_selection_lost_while_hdir_itself_works_is_not_reported() {
    let mut e = env();
    e.app.tick();
    e.app.panels[0].selected.insert("a.txt".into());
    fs::remove_file(e.left.join("a.txt")).unwrap();
    let (release, hold) = std::sync::mpsc::channel::<()>();
    e.app.task = Some(BgTask::spawn(BgKind::ConfigReload, move || {
        let _ = hold.recv();
        BgResult::Settings(Box::new(config::load_settings(None)), false)
    }));
    e.app.status = None;
    e.change_left(2000);
    let start = Instant::now();
    while e.app.panels[0].entries.iter().any(|x| x.name == "a.txt") {
        e.app.tick();
        assert!(start.elapsed() < Duration::from_secs(30), "no reload");
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(e.app.panels[0].selected.is_empty());
    assert_eq!(e.app.status, None);
    release.send(()).unwrap();
}

#[test]
fn watch_app_an_auto_reload_in_flight_keeps_quick_view_quiet() {
    let mut e = env();
    e.app.preview_debounce = Duration::ZERO;
    e.app.tick();
    cursor_to(&mut e.app, "a.txt");
    e.app.toggle_quick_view();
    settle_preview(&mut e.app);
    assert!(e.app.quick_view);
    assert!(!shows_loading(&mut e.app), "settled");
    let gate = gate_loader(&mut e.app);
    let held = gate.lock().unwrap();
    e.change_left(250);
    e.app.tick();
    assert!(e.app.panels[0].loading.is_some(), "the reload is running");
    assert!(!shows_loading(&mut e.app), "quick view must stay as it was");
    drop(held);
    e.settle();
}

#[test]
fn watch_app_a_selection_lost_to_the_users_reload_is_not_reported() {
    let mut e = env();
    e.app.tick();
    e.app.panels[0].selected.insert("a.txt".into());
    fs::remove_file(e.left.join("a.txt")).unwrap();
    e.app.status = None;
    e.app.reload_panel(0, None);
    settle(&mut e.app);
    assert!(e.app.panels[0].selected.is_empty());
    assert_eq!(e.app.status, None);
}

// ---- deferral while the user is in the middle of something

/// An event arrives and quiet passes while `open` holds; nothing
/// reloads until `close`, then exactly one.
fn defers(open: impl Fn(&mut App), close: impl Fn(&mut App)) {
    let mut e = env();
    e.app.tick();
    open(&mut e.app);
    let before = e.loads();
    fs::write(e.left.join("late.txt"), "n").unwrap();
    e.change_left(300);
    e.app.tick();
    e.advance(3000);
    e.app.tick();
    assert_eq!(e.loads(), before, "reloaded under an open window");
    close(&mut e.app);
    e.settle();
    assert_eq!(e.loads(), before + 1);
    assert!(e.app.panels[0].entries.iter().any(|x| x.name == "late.txt"));
    e.advance(3000);
    e.settle();
    assert_eq!(e.loads(), before + 1);
}

#[test]
fn watch_app_waits_while_a_dialog_is_open() {
    defers(
        |app| {
            app.panels[0].cursor = 1;
            press(app, KeyCode::F(8));
            assert!(app.dialog.is_some());
        },
        |app| {
            press(app, KeyCode::Esc);
            assert!(app.dialog.is_none());
        },
    );
}

#[test]
fn watch_app_waits_while_the_multi_rename_form_is_open() {
    defers(
        |app| {
            app.panels[0].selected.insert("a.txt".into());
            app.panels[0].selected.insert("b.txt".into());
            press_mods(app, KeyCode::Char('r'), KeyModifiers::CONTROL);
            assert!(app.rename.is_some());
        },
        |app| {
            press(app, KeyCode::Esc);
            assert!(app.rename.is_none());
        },
    );
}

#[test]
fn watch_app_waits_while_the_quick_filter_is_typed() {
    defers(
        |app| {
            app.filter_input = Some(FilterInput::default());
        },
        |app| {
            app.filter_input = None;
        },
    );
}

#[test]
fn watch_app_waits_while_the_command_line_is_open() {
    defers(
        |app| {
            press(app, KeyCode::Char(':'));
            assert!(app.cmdline.is_some());
        },
        |app| {
            press(app, KeyCode::Esc);
            assert!(app.cmdline.is_none());
        },
    );
}

#[test]
fn watch_app_waits_while_a_menu_is_open() {
    defers(
        |app| {
            press(app, KeyCode::F(9));
            assert!(app.menu.is_some());
        },
        |app| {
            press(app, KeyCode::Esc);
            assert!(app.menu.is_none());
        },
    );
}

#[test]
fn watch_app_waits_while_the_viewer_is_open() {
    defers(
        |app| {
            cursor_to(app, "a.txt");
            press(app, KeyCode::F(3));
            assert!(app.viewer.is_some() || app.viewer_load.is_some());
        },
        |app| {
            app.viewer = None;
            app.viewer_load = None;
        },
    );
}

/// A job's question that nobody has opened can wait for hours while
/// the user works in the panels: the panels still follow the disk.
#[test]
fn watch_app_does_not_wait_for_a_question_nobody_opened() {
    for large in [false, true] {
        let mut e = env();
        e.app.tick();
        if large {
            e.app.pending_large = Some(5 << 30);
        } else {
            e.app.pending_conflict = Some(PathBuf::from("x"));
        }
        let before = e.loads();
        fs::write(e.left.join("late.txt"), "n").unwrap();
        e.change_left(300);
        e.settle();
        assert_eq!(e.loads(), before + 1, "large={large}");
        assert!(e.app.panels[0].entries.iter().any(|x| x.name == "late.txt"));
    }
}

/// The properties popup names one entry: the list under it stays put.
#[test]
fn watch_app_waits_while_the_properties_popup_is_open() {
    defers(
        |app| {
            cursor_to(app, "a.txt");
            press_mods(app, KeyCode::Char('i'), KeyModifiers::ALT);
            assert!(app.props.open.is_some());
        },
        |app| app.props.close(),
    );
}

#[test]
fn watch_app_waits_while_the_tree_is_open() {
    defers(
        |app| {
            app.open_tree();
            assert!(app.tree.is_some());
        },
        |app| app.tree = None,
    );
}

#[test]
fn watch_app_waits_while_search_results_are_open() {
    defers(
        |app| {
            press_mods(app, KeyCode::F(7), KeyModifiers::ALT);
            press(app, KeyCode::Enter);
            press(app, KeyCode::Enter);
            assert!(app.search.is_some(), "{:?}", app.dialog.is_some());
        },
        |app| app.search = None,
    );
}

#[test]
fn watch_app_waits_while_a_file_compare_is_open() {
    defers(
        |app| {
            cursor_to(app, "a.txt");
            app.active = 1;
            cursor_to(app, "x.txt");
            app.active = 0;
            app.open_compare();
            assert!(app.compare.is_some());
        },
        |app| app.compare = None,
    );
}

#[test]
fn watch_app_waits_while_a_folder_compare_is_open() {
    defers(
        |app| {
            app.open_dircmp();
            assert!(app.dircmp.is_some());
        },
        |app| app.dircmp = None,
    );
}

#[test]
fn watch_app_waits_while_the_viewer_is_still_loading() {
    let held = Arc::new(Mutex::new(None));
    let held2 = Arc::clone(&held);
    defers(
        {
            let held = Arc::clone(&held);
            move |app: &mut App| {
                let (tx, rx) = std::sync::mpsc::channel();
                *held.lock().unwrap() = Some(tx); // the load stays "running"
                app.viewer_load = Some(ViewerLoad::new(rx));
            }
        },
        |app| {
            app.viewer_load = None;
            *held2.lock().unwrap() = None;
        },
    );
}

#[test]
fn watch_app_waits_while_a_full_screen_page_is_open() {
    defers(
        |app| {
            press(app, KeyCode::F(1));
            assert!(app.screen.is_some());
        },
        |app| {
            app.screen = None;
        },
    );
}

// ---- HDIR-471: the reload command and the network setting

const RELOAD_KEY: &str = "[keys.bind]\nreload = [\"Ctrl+B\"]\n";

/// `env` set up from `cfg`, without watching, the cursor on b.txt,
/// a.txt selected and a file made behind hdir's back.
fn stale_env(cfg: &TempDir) -> Env {
    let mut e = env();
    e.app.configure(Some(cfg.path().to_path_buf()), None);
    cursor_to(&mut e.app, "b.txt");
    e.app.panels[0].selected.insert("a.txt".into());
    fs::write(e.left.join("new 한글 '.txt"), "n").unwrap();
    e
}

fn assert_reloaded(e: &Env) {
    let p = &e.app.panels[0];
    assert!(p.entries.iter().any(|x| x.name == "new 한글 '.txt"));
    assert_eq!(p.current().unwrap().name, "b.txt");
    assert!(p.selected.contains(std::ffi::OsStr::new("a.txt")));
}

#[test]
fn reload_key_reads_the_active_panel_again_and_keeps_cursor_and_selection() {
    let cfg = config_with(RELOAD_KEY);
    let mut e = stale_env(&cfg);
    let before = e.loads();
    press_mods(&mut e.app, KeyCode::Char('b'), KeyModifiers::CONTROL);
    e.settle();
    assert_eq!(e.loads(), before + 1, "the active panel only");
    assert_reloaded(&e);
}

#[test]
fn reload_is_on_ctrl_f5_without_any_setting() {
    let cfg = config_with("");
    let mut e = stale_env(&cfg);
    press_mods(&mut e.app, KeyCode::F(5), KeyModifiers::CONTROL);
    assert!(e.app.dialog.is_none(), "not the copy of F5");
    e.settle();
    assert_reloaded(&e);
}

#[test]
fn reload_keeps_the_quick_filter() {
    let cfg = config_with(RELOAD_KEY);
    let mut e = env();
    e.app.configure(Some(cfg.path().to_path_buf()), None);
    e.app.panels[0].set_filter("txt");
    fs::write(e.left.join("new.txt"), "n").unwrap();
    fs::write(e.left.join("other.md"), "n").unwrap();
    press_mods(&mut e.app, KeyCode::Char('b'), KeyModifiers::CONTROL);
    e.settle();
    let names: Vec<_> = e.app.panels[0].entries.iter().map(|x| &x.name).collect();
    assert!(names.iter().any(|n| *n == "new.txt"), "{names:?}");
    assert!(!names.iter().any(|n| *n == "other.md"), "{names:?}");
}

#[test]
fn reload_is_in_the_palette() {
    let cfg = config_with("");
    let mut e = stale_env(&cfg);
    press_mods(&mut e.app, KeyCode::Char('e'), KeyModifiers::CONTROL);
    for c in "reload".chars() {
        press(&mut e.app, KeyCode::Char(c));
    }
    let shown = e.app.palette.as_ref().expect("open").rows_shown();
    assert_eq!(shown[0].action, Action::Reload);
    press(&mut e.app, KeyCode::Enter);
    e.settle();
    assert_reloaded(&e);
}

#[test]
fn reload_is_in_the_f9_menu() {
    let cfg = config_with("");
    let mut e = stale_env(&cfg);
    press(&mut e.app, KeyCode::F(9));
    for _ in 0..MENU_REFRESH {
        press(&mut e.app, KeyCode::Down);
    }
    press(&mut e.app, KeyCode::Enter);
    e.settle();
    assert_reloaded(&e);
}

#[test]
fn reload_does_not_replace_a_folder_change_in_flight() {
    let cfg = config_with(RELOAD_KEY);
    let mut e = env();
    let sub = e.left.join("sub");
    fs::create_dir(&sub).unwrap();
    e.app.reload_panel(0, None);
    e.settle();
    e.app.configure(Some(cfg.path().to_path_buf()), None);
    cursor_to(&mut e.app, "sub");
    let gate = gate_loader(&mut e.app);
    let held = gate.lock().unwrap();
    press(&mut e.app, KeyCode::Enter);
    press_mods(&mut e.app, KeyCode::Char('b'), KeyModifiers::CONTROL);
    drop(held);
    e.settle();
    assert_eq!(e.app.panels[0].cwd, sub);
}

#[test]
fn watch_app_the_network_settings_reach_the_watcher() {
    let cfg = config_with("auto_refresh_network_seconds = 30\n");
    let mut e = env();
    e.app.tick();
    let shared = e.fake.interval().expect("handed to the watcher");
    assert_eq!(shared.base(), Duration::from_secs(5));
    e.fake.clear_calls();
    e.app.configure(Some(cfg.path().to_path_buf()), None);
    e.app.tick();
    assert_eq!(shared.base(), Duration::from_secs(30));
    let calls = e.fake.calls();
    assert!(
        !calls.iter().any(|c| c.starts_with("unwatch")),
        "no watch is made again: {calls:?}"
    );
}

#[test]
fn watch_app_network_folders_rest_until_the_first_input() {
    use crossterm::event::Event;
    let cfg = config_with("auto_refresh_network_seconds = 30\n");
    let mut e = env();
    e.app.tick();
    let shared = e.fake.interval().expect("handed to the watcher");
    let looks = |e: &Env| e.fake.calls().iter().filter(|c| *c == "look now").count();
    assert_eq!(shared.base(), Duration::from_secs(5));
    // five minutes later
    e.app.mono = || Instant::now() + Duration::from_secs(301);
    e.app.tick();
    assert_eq!(shared.base(), crate::watch::NET_REST);
    e.app.configure(Some(cfg.path().to_path_buf()), None);
    e.app.handle_event(Event::FocusGained);
    e.app.tick();
    assert_eq!(shared.base(), crate::watch::NET_REST);
    assert_eq!(looks(&e), 0);
    e.app.handle_event(Event::Key(KeyCode::Down.into()));
    e.app.tick();
    e.app.tick();
    assert_eq!(shared.base(), Duration::from_secs(30));
    assert_eq!(looks(&e), 1);
    let calls = e.fake.calls();
    let again = |c: &String| c.starts_with("unwatch");
    assert!(
        !calls.iter().any(again),
        "no watch is made again: {calls:?}"
    );
}

#[test]
fn reload_is_refused_in_the_trash_view() {
    let mut e = env();
    e.app.trash_views[0] = Some(TrashView::new(e.left.clone()));
    let before = e.loads();
    press_mods(&mut e.app, KeyCode::F(5), KeyModifiers::CONTROL);
    assert_eq!(e.loads(), before, "the key reads nothing there");
    // the F9 menu runs the panel's action
    e.app.panel_action(Action::Reload);
    assert_eq!(e.loads(), before);
    assert!(e.app.status.is_some(), "and says why");
}
