//! HDIR-176: jump to a favorite or often-visited folder

use super::*;
use crate::zoxide::{Failure, Fake, Row};

const ALT: KeyModifiers = KeyModifiers::ALT;

thread_local! {
    static NOW: std::cell::Cell<u64> = const { std::cell::Cell::new(1_700_000_000) };
}

fn fake_clock() -> std::time::SystemTime {
    std::time::UNIX_EPOCH + Duration::from_secs(NOW.with(std::cell::Cell::get))
}

fn at(secs: u64) {
    NOW.with(|n| n.set(1_700_000_000 + secs));
}

fn alt_z(app: &mut App) {
    press_mods(app, KeyCode::Char('z'), ALT);
}

/// An app on the fixture folder with its own config folder, a clock
/// the test sets, and a zoxide that is the given fake (never real).
fn dj_app(config: &str, zox: Option<std::sync::Arc<Fake>>) -> (TempDir, TempDir, App) {
    let (t, mut app) = fixture();
    let cfg = tempfile::tempdir().unwrap();
    fs::write(cfg.path().join("config.toml"), config).unwrap();
    // what `configure` reads, without its language and colour changes
    app.config_dir = Some(cfg.path().to_path_buf());
    app.settings = crate::config::load_settings(Some(cfg.path()));
    app.visits = crate::frecency::load(cfg.path()).db;
    app.clock = fake_clock;
    at(0);
    if let Some(z) = zox {
        app.zoxide = z;
    }
    (t, cfg, app)
}

fn tick_for(app: &mut App, what: &str, done: impl Fn(&App) -> bool) {
    let start = Instant::now();
    while !done(app) {
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "timed out: {what}"
        );
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn settle_panel(app: &mut App) {
    tick_for(app, "load", |a| a.panels[a.active].loading.is_none());
}

fn rows(app: &App) -> Vec<String> {
    app.dir_jump
        .as_ref()
        .expect("the popup is open")
        .rows()
        .iter()
        .map(|c| c.path.display().to_string())
        .collect()
}

fn visited(app: &App, p: &Path) -> Option<f64> {
    app.visits
        .entries()
        .iter()
        .find(|e| e.path == p)
        .map(|e| e.count)
}

#[test]
fn alt_z_opens_with_favorites_and_history_and_works_without_zoxide() {
    let (t, _c, mut app) = dj_app("", None);
    let (a, b) = (t.path().join("adir"), t.path().join("bdir"));
    app.favorites = crate::places::Hotlist::from_entries(vec![crate::places::HotEntry::dir(
        &a,
        Some("라벨 폴더"),
    )]);
    app.visits.visit(&b, 1_700_000_000);
    alt_z(&mut app);
    assert!(app.dir_jump.is_some());
    assert_eq!(rows(&app).len(), 2);
    // the default runner is the disabled one: not found, quietly
    tick_for(&mut app, "zoxide answer", |a| {
        a.dir_jump.as_ref().unwrap().zox != crate::dirjump_view::Zox::Loading
    });
    assert_eq!(
        app.dir_jump.as_ref().unwrap().zox,
        crate::dirjump_view::Zox::Missing
    );
    assert_eq!(rows(&app).len(), 2, "own candidates stay");
    press(&mut app, KeyCode::Esc);
    assert!(app.dir_jump.is_none());
}

#[test]
fn ctrl_n_opens_it_too_and_the_menu_and_the_help_list_it() {
    let (_t, _c, mut app) = dj_app("", None);
    press_mods(&mut app, KeyCode::Char('n'), KeyModifiers::CONTROL);
    assert!(app.dir_jump.is_some());
    app.dir_jump = None;
    app.open_main_menu();
    let items = menu_items(&app);
    assert!(items[MENU_DIRJUMP].contains("\\ g z"), "{items:?}");
    assert!(items[MENU_JOBS].contains("\\ w"), "{items:?}");
    for _ in 0..MENU_DIRJUMP {
        press(&mut app, KeyCode::Down);
    }
    press(&mut app, KeyCode::Enter);
    assert!(app.dir_jump.is_some());
    app.dir_jump = None;
    app.open_help();
    let help = page_text(&app);
    assert!(
        help.contains("Alt+Z, Ctrl+N") && help.contains("자주 가는 폴더로 점프"),
        "{help}"
    );
    assert!(help.contains("[폴더 점프 (\\ g z)]"), "{help}");
}

#[test]
fn enter_takes_the_active_panel_there_and_counts_the_visit_at_once() {
    let (t, _c, mut app) = dj_app("", None);
    let b = t.path().join("bdir");
    app.favorites =
        crate::places::Hotlist::from_entries(vec![crate::places::HotEntry::dir(&b, None)]);
    alt_z(&mut app);
    type_str(&mut app, "bdir");
    press(&mut app, KeyCode::Enter);
    assert!(app.dir_jump.is_none());
    settle_panel(&mut app);
    app.tick();
    assert_eq!(app.panels[0].cwd, b);
    assert_eq!(visited(&app, &b), Some(1.0), "no dwell for a chosen folder");
    at(1);
    app.tick();
    assert_eq!(visited(&app, &b), Some(1.0), "and not counted twice");
}

#[test]
fn a_missing_folder_is_reported_the_panel_stays_and_it_is_not_counted() {
    let (t, _c, mut app) = dj_app("", None);
    let gone = t.path().join("gone");
    let before = app.panels[0].cwd.clone();
    app.visits.visit(&gone, 1_700_000_000);
    alt_z(&mut app);
    press(&mut app, KeyCode::Enter);
    settle_panel(&mut app);
    app.tick();
    assert_eq!(app.panels[0].cwd, before);
    assert!(app.status.is_some(), "the load path says why");
    assert_eq!(
        visited(&app, &gone),
        Some(1.0),
        "still only the first visit"
    );
    // F8 in the popup takes it out of hdir's history, and the file
    alt_z(&mut app);
    assert_eq!(rows(&app), [gone.display().to_string()]);
    press(&mut app, KeyCode::F(8));
    assert!(rows(&app).is_empty());
    assert!(visited(&app, &gone).is_none());
}

#[test]
fn a_choice_that_did_not_open_is_forgotten() {
    let (t, _c, mut app) = dj_app("", None);
    let late = t.path().join("late");
    app.visits.visit(&late, 1_700_000_000);
    alt_z(&mut app);
    press(&mut app, KeyCode::Enter);
    assert!(app.visit_now.is_some());
    settle_panel(&mut app);
    app.tick();
    assert!(app.visit_now.is_none());
    // it is there now, and only passed through: not a chosen folder
    fs::create_dir(&late).unwrap();
    app.go_to_place(late.clone());
    settle_panel(&mut app);
    app.tick();
    assert_eq!(app.panels[0].cwd, late);
    assert_eq!(visited(&app, &late), Some(1.0));
}

#[test]
fn the_folder_of_a_found_files_list_is_offered() {
    let (_t, _c, mut app) = dj_app("", None);
    let root = app.panels[0].cwd.clone();
    app.visits.visit(&root, 1_700_000_000);
    alt_z(&mut app);
    assert!(rows(&app).is_empty(), "the panel is in it");
    press(&mut app, KeyCode::Esc);
    let session = crate::feed::ListSession::new(root.clone(), "*.txt".into(), false, None);
    app.panels[0].feed_list(Arc::new(session), Vec::new());
    alt_z(&mut app);
    assert_eq!(rows(&app), [root.display().to_string()]);
}

#[test]
fn visits_are_saved_in_their_own_file_and_forgetting_is_saved_too() {
    let (t, cfg, mut app) = dj_app("", None);
    let a = t.path().join("adir");
    std::fs::write(cfg.path().join("favorites.toml"), "paths = [\"/fav\"]\n").unwrap();
    app.count_visit(&a, 1_700_000_000);
    assert!(app.flush_visits(Duration::from_secs(30)));
    let on_disk = crate::frecency::load(cfg.path()).db;
    assert_eq!(on_disk.len(), 1);
    alt_z(&mut app);
    press(&mut app, KeyCode::F(8));
    assert!(app.flush_visits(Duration::from_secs(30)));
    assert!(crate::frecency::load(cfg.path()).db.is_empty());
    assert_eq!(
        fs::read_to_string(cfg.path().join("favorites.toml")).unwrap(),
        "paths = [\"/fav\"]\n"
    );
}

#[test]
fn staying_counts_a_visit_but_a_reload_or_passing_through_does_not() {
    let (t, cfg, mut app) = dj_app("", None);
    let root = app.panels[0].cwd.clone();
    app.tick(); // the stay begins
    at(2);
    app.tick();
    assert!(visited(&app, &root).is_none(), "not yet");
    at(3);
    app.tick();
    assert_eq!(visited(&app, &root), Some(1.0));
    // a reload of the same folder is no new visit
    app.panels[0].reload();
    at(100);
    app.tick();
    assert_eq!(visited(&app, &root), Some(1.0));
    // into a folder and straight back: the folder passed is not counted
    cursor_to(&mut app, "adir");
    press(&mut app, KeyCode::Enter);
    settle_panel(&mut app);
    at(101);
    app.tick();
    press(&mut app, KeyCode::Backspace);
    settle_panel(&mut app);
    at(102);
    app.tick();
    assert_eq!(app.panels[0].cwd, root);
    assert!(visited(&app, &t.path().join("adir")).is_none());
    // a second stay in the folder counts again
    at(105);
    app.tick();
    assert_eq!(visited(&app, &root), Some(2.0));
    assert!(app.flush_visits(Duration::from_secs(30)));
    assert_eq!(crate::frecency::load(cfg.path()).db.len(), 1);
}

#[test]
fn leaving_counts_the_folder_even_after_a_short_stay() {
    let (_t, cfg, mut app) = dj_app("", None);
    let root = app.panels[0].cwd.clone();
    app.tick();
    at(1);
    app.finish_visits();
    assert_eq!(visited(&app, &root), Some(1.0));
    app.finish_visits();
    assert_eq!(visited(&app, &root), Some(1.0), "once");
    assert!(app.flush_visits(Duration::from_secs(30)));
    assert_eq!(crate::frecency::load(cfg.path()).db.len(), 1);
}

#[test]
fn no_config_folder_means_visits_stay_in_memory_without_failing() {
    let (_t, mut app) = fixture();
    app.clock = fake_clock;
    at(0);
    app.tick();
    at(5);
    app.tick();
    assert_eq!(app.visits.len(), 1);
    assert!(app.flush_visits(Duration::from_secs(30)));
}

#[test]
fn zoxide_rows_arrive_later_and_the_cursor_stays_on_its_row() {
    let mut fake = Fake::new(Ok(vec![
        Row {
            path: PathBuf::from("/z/hot"),
            score: 900.0,
        },
        Row {
            path: PathBuf::from("/z/other"),
            score: 10.0,
        },
    ]));
    std::sync::Arc::get_mut(&mut fake).unwrap().delay = Duration::from_millis(150);
    let (t, _c, mut app) = dj_app("", Some(fake.clone()));
    let (a, b) = (t.path().join("adir"), t.path().join("bdir"));
    app.visits.visit(&a, 1_700_000_000);
    app.visits.visit(&a, 1_700_000_000);
    app.visits.visit(&b, 1_700_000_000);
    alt_z(&mut app);
    assert_eq!(
        rows(&app),
        [a.display().to_string(), b.display().to_string()]
    );
    press(&mut app, KeyCode::Down);
    tick_for(&mut app, "zoxide", |a| {
        a.dir_jump.as_ref().unwrap().zox != crate::dirjump_view::Zox::Loading
    });
    let v = app.dir_jump.as_ref().unwrap();
    assert_eq!(v.len(), 4);
    assert_eq!(v.current().unwrap().path, b, "the chosen row did not move");
    assert_eq!(*fake.listed.lock().unwrap(), 1);
    press(&mut app, KeyCode::Enter);
    settle_panel(&mut app);
    assert_eq!(app.panels[0].cwd, b);
}

#[test]
fn a_failing_or_missing_zoxide_is_a_note_in_the_popup_only() {
    crate::i18n::with_lang(crate::i18n::Lang::En, || {
        for (answer, note) in [
            (Err(Failure::Missing), "zoxide not found"),
            (
                Err(Failure::Failed("database locked".into())),
                "database locked",
            ),
        ] {
            let (_t, _c, mut app) = dj_app("", Some(Fake::new(answer)));
            alt_z(&mut app);
            tick_for(&mut app, "zoxide", |a| {
                a.dir_jump.as_ref().unwrap().zox != crate::dirjump_view::Zox::Loading
            });
            let text = draw_text(&mut app, 100, 24);
            assert!(text.contains(note), "{text}");
            assert_eq!(app.status, None, "nothing outside the popup");
        }
    });
}

#[test]
fn turning_zoxide_off_in_the_config_never_runs_it() {
    let fake = Fake::new(Ok(vec![]));
    let (t, _c, mut app) = dj_app(
        "[dir_jump]\nzoxide = false\nupdate_zoxide = true\n",
        Some(fake.clone()),
    );
    alt_z(&mut app);
    assert_eq!(
        app.dir_jump.as_ref().unwrap().zox,
        crate::dirjump_view::Zox::Off
    );
    app.tick();
    at(5);
    app.tick();
    assert_eq!(app.visits.len(), 1, "hdir's own history still counts");
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(*fake.listed.lock().unwrap(), 0);
    assert!(fake.added.lock().unwrap().is_empty());
    drop(t);
}

#[test]
fn zoxide_is_only_written_to_when_the_option_is_on_and_one_path_per_visit() {
    // default: never
    let fake = Fake::new(Ok(vec![]));
    let (_t, _c, mut app) = dj_app("", Some(fake.clone()));
    app.tick();
    at(5);
    app.tick();
    assert_eq!(app.visits.len(), 1);
    std::thread::sleep(Duration::from_millis(50));
    assert!(fake.added.lock().unwrap().is_empty(), "off by default");
    // on: the stayed folder, once, as one path
    let fake = Fake::new(Ok(vec![]));
    let (t, _c, mut app) = dj_app("[dir_jump]\nupdate_zoxide = true\n", Some(fake.clone()));
    let root = app.panels[0].cwd.clone();
    app.tick();
    at(5);
    app.tick();
    app.tick();
    let start = Instant::now();
    while fake.added.lock().unwrap().is_empty() {
        assert!(start.elapsed() < Duration::from_secs(30));
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(*fake.added.lock().unwrap(), [root]);
    drop(t);
}

#[cfg(windows)]
#[test]
fn zoxide_is_not_told_a_path_windows_would_read_as_another_folder() {
    let fake = Fake::new(Ok(vec![]));
    let (t, _c, mut app) = dj_app("[dir_jump]\nupdate_zoxide = true\n", Some(fake.clone()));
    // `foo.` without `\\?\` is read as `foo` by zoxide and the shell
    app.count_visit(Path::new(r"C:\hdir-test\foo."), 5);
    app.count_visit(Path::new(r"C:\hdir-test\bar"), 5);
    let start = Instant::now();
    while fake.added.lock().unwrap().is_empty() {
        assert!(start.elapsed() < Duration::from_secs(30));
        std::thread::sleep(Duration::from_millis(2));
    }
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(
        *fake.added.lock().unwrap(),
        [PathBuf::from(r"C:\hdir-test\bar")]
    );
    drop(t);
}

#[test]
fn a_job_question_does_not_open_over_the_dir_jump_popup_and_waits_for_alt_j() {
    crate::i18n::with_lang(crate::i18n::Lang::En, || {
        let (tmp, mut app) = fixture_job();
        fs::write(tmp.path().join("dst/a.txt"), "OLD").unwrap();
        app.panels[1].reload();
        select_down(&mut app);
        press(&mut app, KeyCode::F(5));
        press(&mut app, KeyCode::Enter);
        alt_z(&mut app);
        assert!(app.dir_jump.is_some());
        // every answer letter is query text
        let typed = "oOsSaAkKcC o";
        type_str(&mut app, typed);
        let start = Instant::now();
        while app.pending_conflict.is_none() {
            assert!(start.elapsed() < Duration::from_secs(30), "no question");
            app.ask_fresh = app.job.as_ref().map(|j| j.id);
            app.tick();
            std::thread::sleep(Duration::from_millis(2));
        }
        app.ask_fresh = app.job.as_ref().map(|j| j.id);
        app.tick();
        assert!(app.dialog.is_none(), "the question opened over the popup");
        assert_eq!(app.dir_jump.as_ref().expect("still open").query, typed);
        assert_eq!(
            fs::read_to_string(tmp.path().join("dst/a.txt")).unwrap(),
            "OLD"
        );
        let text = draw_text(&mut app, 100, 24);
        assert!(text.contains("asks whether"), "{text}");
        assert!(text.contains("Esc, then \\ w"), "{text}");
        assert!(!text.contains("F9 menu"), "{text}");
        let bottom = text.lines().find(|l| l.contains("asks whether")).unwrap();
        assert!(
            bottom.contains("Enter") && bottom.contains("Esc close"),
            "{bottom}"
        );
        press(&mut app, KeyCode::Esc);
        assert!(app.dir_jump.is_none());
        press_mods(&mut app, KeyCode::Char('j'), KeyModifiers::ALT);
        press(&mut app, KeyCode::Enter);
        assert!(app.dialog.is_some(), "reachable with the job list");
        press(&mut app, KeyCode::Enter); // Skip
        wait_job(&mut app);
    });
}

#[test]
fn the_active_panels_own_folder_is_left_out_until_something_is_typed() {
    let (t, _c, mut app) = dj_app("", None);
    let root = app.panels[0].cwd.clone();
    let a = t.path().join("adir");
    app.visits.visit(&root, 1_700_000_000);
    app.visits.visit(&root, 1_700_000_000);
    app.visits.visit(&a, 1_700_000_000);
    alt_z(&mut app);
    assert_eq!(
        rows(&app),
        [a.display().to_string()],
        "Enter goes somewhere"
    );
    let name = root.file_name().unwrap().to_string_lossy().into_owned();
    type_str(&mut app, &name);
    assert!(rows(&app).contains(&root.display().to_string()));
}

#[test]
fn a_failed_save_is_reported_once_kept_and_tried_again_and_flush_says_so() {
    use std::sync::Mutex;
    let (_t, _c, mut app) = dj_app("", None);
    let calls: Arc<Mutex<Vec<usize>>> = Arc::default();
    let fail = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let (c2, f2) = (Arc::clone(&calls), Arc::clone(&fail));
    app.visit_commit = Arc::new(move |_, changes| {
        c2.lock().unwrap().push(changes.len());
        if f2.load(Ordering::SeqCst) {
            Err("disk full".into())
        } else {
            Ok(())
        }
    });
    for n in ["one", "two", "three"] {
        app.count_visit(Path::new(&format!("/{n}")), 1_700_000_000);
        std::thread::sleep(Duration::from_millis(30));
    }
    assert!(!app.flush_visits(Duration::from_millis(300)) || !calls.lock().unwrap().is_empty());
    assert!(
        !app.flush_visits(Duration::from_millis(100)),
        "a failed write is not a saved one"
    );
    let reports = app.spawn_rx.try_iter().count();
    assert_eq!(reports, 1, "the error is said once, not at every try");
    fail.store(false, Ordering::SeqCst);
    app.count_visit(Path::new("/four"), 1_700_000_000);
    let start = Instant::now();
    while !app.flush_visits(Duration::from_millis(10)) {
        assert!(start.elapsed() < Duration::from_secs(30), "never saved");
    }
    let last = *calls.lock().unwrap().last().unwrap();
    assert_eq!(last, 4, "everything that waited went with the next try");
}

#[test]
fn letters_typed_in_the_popup_never_open_the_quit_question_or_answer_one() {
    let (_t, _c, mut app) = dj_app("", None);
    alt_z(&mut app);
    type_str(&mut app, "qy");
    assert!(app.dialog.is_none() && !app.quit_asking());
    assert_eq!(app.dir_jump.as_ref().unwrap().query, "qy");
    assert!(app.running);
}

#[test]
fn a_trash_view_panel_is_not_counted() {
    let (_t, _c, mut app) = dj_app("", None);
    app.trash_views[0] = Some(TrashView::new(app.panels[0].cwd.clone()));
    app.trash_views[1] = Some(TrashView::new(app.panels[1].cwd.clone()));
    app.tick();
    at(10);
    app.tick();
    app.finish_visits();
    assert!(app.visits.is_empty());
}

#[cfg(unix)]
#[test]
fn a_folder_that_is_not_utf8_is_not_recorded() {
    use std::os::unix::ffi::OsStrExt;
    let (_t, _c, mut app) = dj_app("", None);
    app.count_visit(Path::new(std::ffi::OsStr::from_bytes(b"/bad\xff")), 1);
    assert!(app.visits.is_empty());
    app.count_visit(Path::new("/ok"), 1);
    assert_eq!(app.visits.len(), 1);
}

#[test]
fn configure_loads_the_saved_visits_unless_history_is_off() {
    let cfg = tempfile::tempdir().unwrap();
    let mut db = crate::frecency::Frecency::default();
    db.visit(Path::new("/saved"), 1_700_000_000);
    crate::frecency::save(cfg.path(), &db).unwrap();
    let (_t, mut app) = fixture();
    app.configure(Some(cfg.path().to_path_buf()), None);
    assert_eq!(app.visits.len(), 1);
    fs::write(
        cfg.path().join("config.toml"),
        "[dir_jump]\nhistory = false\n",
    )
    .unwrap();
    let (_t, mut app) = fixture();
    app.configure(Some(cfg.path().to_path_buf()), None);
    assert!(app.visits.is_empty(), "not read");
}

#[test]
fn history_off_neither_records_nor_reads_nor_writes() {
    let (_t, cfg, mut app) = dj_app("[dir_jump]\nhistory = false\n", None);
    let a = app.panels[0].cwd.join("adir");
    let mut db = crate::frecency::Frecency::default();
    db.visit(&a, 1_700_000_000);
    app.visits = db;
    app.tick();
    at(10);
    app.tick();
    app.finish_visits();
    assert_eq!(app.visits.len(), 1, "nothing was added");
    assert!(app.flush_visits(Duration::from_secs(30)));
    assert!(!cfg.path().join("visits.toml").exists());
    alt_z(&mut app);
    assert!(rows(&app).is_empty(), "the old record is not listed");
    press(&mut app, KeyCode::Esc);
    alt_z(&mut app);
    press(&mut app, KeyCode::F(8));
    assert!(app.flush_visits(Duration::from_secs(30)));
    assert!(!cfg.path().join("visits.toml").exists());
}

#[test]
fn only_one_zoxide_query_runs_at_a_time_and_the_second_popup_gets_the_answer() {
    let mut fake = Fake::new(Ok(vec![Row {
        path: PathBuf::from("/z/a"),
        score: 5.0,
    }]));
    std::sync::Arc::get_mut(&mut fake).unwrap().delay = Duration::from_millis(200);
    let (_t, _c, mut app) = dj_app("", Some(fake.clone()));
    alt_z(&mut app);
    press(&mut app, KeyCode::Esc);
    alt_z(&mut app);
    tick_for(&mut app, "zoxide", |a| {
        a.dir_jump.as_ref().unwrap().zox != crate::dirjump_view::Zox::Loading
    });
    assert_eq!(*fake.listed.lock().unwrap(), 1);
    assert_eq!(rows(&app), ["/z/a"]);
}

#[test]
fn a_thread_that_cannot_start_ends_the_loading_note() {
    let (_t, _c, mut app) = dj_app("", Some(Fake::new(Ok(vec![]))));
    app.zox_spawn = |_| Err(std::io::Error::other("no threads"));
    alt_z(&mut app);
    let v = app.dir_jump.as_ref().unwrap();
    assert!(
        matches!(&v.zox, crate::dirjump_view::Zox::Failed(m) if m.contains("no threads")),
        "{:?}",
        v.zox
    );
    assert!(!app.zox_inflight);
}

#[test]
fn an_archive_panel_does_not_open_it_like_favorites_and_history() {
    for a in [Action::Favorites, Action::History, Action::DirJump] {
        assert!(
            matches!(
                archive_block(a, true, false),
                Some(ArchiveBlock::Unsupported)
            ),
            "{a:?}"
        );
    }
    assert!(archive_block(Action::DirJump, false, true).is_none());
}

#[test]
fn the_popup_is_drawn_over_the_panels_in_both_languages_and_in_a_small_window() {
    for (lang, title, hint) in [
        (crate::i18n::Lang::En, "Jump to folder", "Enter go"),
        (crate::i18n::Lang::Ko, "폴더 점프", "Enter 이동"),
    ] {
        crate::i18n::with_lang(lang, || {
            let (t, _c, mut app) = dj_app("", None);
            app.visits.visit(&t.path().join("adir"), 1_700_000_000);
            alt_z(&mut app);
            let rows = draw_app(&mut app, 80, 24);
            assert!(rows[0].contains(title), "{}", rows[0]);
            assert!(rows[1].starts_with("│> "), "{}", rows[1]);
            assert!(rows.iter().any(|r| r.contains("adir") && r.contains("·H·")));
            assert!(rows[23].contains(hint), "{}", rows[23]);
            // wider than the popup: the panels show on both sides
            let wide = draw_app(&mut app, 140, 30);
            assert!(wide.iter().any(|r| r.contains(title)), "{wide:?}");
            assert!(!wide[0].contains(title), "the panels show around it");
            let small = draw_app(&mut app, 30, 6);
            assert!(small[5].contains("Esc"), "{}", small[5]);
            let tiny = draw_app(&mut app, 8, 2);
            assert_eq!(tiny.len(), 2);
        });
    }
}
