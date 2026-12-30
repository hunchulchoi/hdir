//! HDIR-528: the window about Downloads, the trash and the disk. The sizes
//! and the clocks are made up, the folders temporary.

use super::*;
use crate::i18n::{Lang, with_lang};
use crate::space::{DAY, Env, GIB, WEEK};
use std::cell::Cell;
use std::sync::atomic::AtomicU64;
use std::time::SystemTime;

thread_local! {
    static NOW: Cell<u64> = const { Cell::new(1_800_000_000) };
    static MS: Cell<u64> = const { Cell::new(1_000_000) };
    static BASE: Instant = Instant::now();
}

fn clock() -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(NOW.get())
}

fn mono() -> Instant {
    BASE.with(|b| *b) + Duration::from_millis(MS.get())
}

/// Both clocks go on.
fn pass(secs: u64) {
    NOW.set(NOW.get() + secs);
    MS.set(MS.get() + secs * 1000);
}

/// What the system would say, and how often it was asked.
#[derive(Default)]
struct Sizes {
    downloads: AtomicU64,
    trash: AtomicU64,
    free: AtomicU64,
    looks: AtomicU64,
}

const ALL: u64 = 1000 * GIB;

struct T {
    dir: TempDir,
    cfg: TempDir,
    app: App,
    sizes: Arc<Sizes>,
}

fn env(dir: &Path, sizes: &Arc<Sizes>) -> Env {
    let folder = dir.join("받은 파일");
    let (a, b, c) = (Arc::clone(sizes), Arc::clone(sizes), Arc::clone(sizes));
    let at = Ordering::SeqCst;
    Env {
        file: dir.join("캐시").join("space-notice"),
        asks_about: None,
        downloads: Arc::new(move || folder.is_dir().then(|| folder.clone())),
        size: Arc::new(move |_, _| Some(a.downloads.load(at))),
        trash: Arc::new(move |_| Some(b.trash.load(at))),
        disk: Arc::new(move || {
            c.looks.fetch_add(1, at);
            Some((c.free.load(at), ALL))
        }),
    }
}

/// hdir over `dir`, whose sizes are `sizes`; begun, and nothing pressed yet.
fn start_in(dir: TempDir, sizes: Arc<Sizes>, config: &str, change: impl FnOnce(&mut Env)) -> T {
    let cfg = tempfile::tempdir().unwrap();
    fs::write(cfg.path().join("config.toml"), config).unwrap();
    let mut app = App::new(dir.path().to_path_buf(), dir.path().to_path_buf());
    app.configure(Some(cfg.path().to_path_buf()), None);
    app.palette_paste_gap = Duration::ZERO;
    app.clock = clock;
    app.mono = mono;
    app.mono_epoch = mono();
    let mut env = env(dir.path(), &sizes);
    change(&mut env);
    app.enable_space_notice(env);
    T {
        dir,
        cfg,
        app,
        sizes,
    }
}

fn start(downloads: u64, trash: u64, free: u64, config: &str) -> T {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("받은 파일")).unwrap();
    let sizes = Arc::new(Sizes {
        downloads: AtomicU64::new(downloads * GIB),
        trash: AtomicU64::new(trash * GIB),
        free: AtomicU64::new(free * GIB),
        looks: AtomicU64::new(0),
    });
    start_in(dir, sizes, config, |_| {})
}

fn at_work(app: &App) -> bool {
    app.space_waits() || app.task.is_some() || app.panels.iter().any(|p| p.loading.is_some())
}

/// Tick until no worker is at it.
fn settle(app: &mut App) {
    let start = Instant::now();
    loop {
        app.tick();
        if !at_work(app) {
            app.tick();
            if !at_work(app) {
                return;
            }
        }
        assert!(start.elapsed() < Duration::from_secs(30), "not done");
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// `secs` go by without a key.
fn after(t: &mut T, secs: u64) {
    pass(secs);
    settle(&mut t.app);
}

/// Its lines, its buttons and the chosen one.
fn window(app: &App) -> Option<(String, Vec<String>, usize)> {
    match &app.dialog {
        Some((
            Dialog::Choice {
                message,
                options,
                selected,
                ..
            },
            PendingAction::Space(_),
        )) => Some((message.join("\n"), options.clone(), *selected)),
        _ => None,
    }
}

fn hit(t: &mut T, c: char) {
    pass(1);
    t.app
        .handle_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
}

fn status(app: &App) -> String {
    app.status.clone().unwrap_or_default()
}

fn looks(t: &T) -> u64 {
    t.sizes.looks.load(Ordering::SeqCst)
}

fn config_text(t: &T) -> String {
    fs::read_to_string(t.cfg.path().join("config.toml")).unwrap()
}

#[test]
fn an_app_looks_at_nothing_unless_start_up_turns_it_on() {
    let (_t, mut app) = fixture();
    app.tick();
    assert!(app.space.is_none() && app.dialog.is_none());
}

#[test]
fn what_is_over_is_told_with_its_limits_and_later_is_chosen() {
    with_lang(Lang::Ko, || {
        let mut t = start(14, 3, 500, "");
        settle(&mut t.app);
        assert_eq!((looks(&t), window(&t.app)), (0, None), "just started");
        after(&mut t, 10);
        let (text, options, chosen) = window(&t.app).unwrap();
        assert!(text.contains("다운로드 폴더: 14.0G (기준 10G)"), "{text}");
        assert!(!text.contains("휴지통:") && !text.contains("디스크:"));
        assert!(text.contains("용량 알림 (\\ z o)"), "{text}");
        let buttons = "다운로드 정리(d)|나중에(l)|다시 알리지 않기(n)";
        assert_eq!((options.join("|").as_str(), chosen), (buttons, 1));
        for (w, h) in [(100, 30), (80, 24), (48, 24)] {
            let text = draw_text(&mut t.app, w, h);
            for part in ["다운로드 정리(d)", "나중에(l)", "다시 알리지 않기(n)"] {
                assert!(text.contains(part), "{w}: {part}\n{text}");
            }
        }
    });
}

#[test]
fn a_full_disk_offers_both_and_nothing_over_is_silent() {
    with_lang(Lang::Ko, || {
        let mut t = start(1, 1, 50, "");
        after(&mut t, 10);
        let (text, options, chosen) = window(&t.app).unwrap();
        assert!(
            text.contains("디스크: 1000.0G 중 50.0G 남음 (기준 10%)"),
            "{text}"
        );
        assert_eq!((options.len(), chosen), (4, 2));
        assert!(options[1].contains("휴지통 열기"));
        // a server without a Downloads folder
        let mut t = start(1, 1, 50, "");
        fs::remove_dir(t.dir.path().join("받은 파일")).unwrap();
        after(&mut t, 10);
        assert_eq!(window(&t.app).unwrap().1.len(), 3);
        let mut t = start(9, 9, 500, "");
        after(&mut t, 10);
        assert_eq!((looks(&t), window(&t.app)), (1, None));
        // once a day
        after(&mut t, DAY - 60);
        assert_eq!(looks(&t), 1);
        t.sizes.trash.store(10 * GIB, Ordering::SeqCst);
        after(&mut t, 60);
        assert_eq!(looks(&t), 2);
        let (text, ..) = window(&t.app).unwrap();
        assert!(text.contains("휴지통: 10.0G (기준 10G)"), "{text}");
    });
}

#[test]
fn later_is_a_week_for_every_hdir_also_after_a_new_start() {
    let mut t = start(20, 0, 500, "");
    after(&mut t, 10);
    assert!(window(&t.app).is_some());
    hit(&mut t, 'l');
    assert!(t.app.dialog.is_none() && status(&t.app).contains('7'));
    settle(&mut t.app);
    let mut other = start_in(t.dir, t.sizes, "", |_| {});
    after(&mut other, 10);
    assert_eq!((looks(&other), window(&other.app)), (1, None));
    after(&mut other, WEEK - 100);
    assert_eq!(window(&other.app), None);
    after(&mut other, 200);
    assert!(window(&other.app).is_some());
    // Esc is later too
    pass(1);
    press(&mut other.app, KeyCode::Esc);
    settle(&mut other.app);
    assert!(other.app.dialog.is_none() && other.app.settings.space.downloads);
}

#[test]
fn it_waits_for_a_quiet_moment_and_takes_no_key_that_was_on_its_way() {
    let mut t = start(20, 0, 500, "");
    settle(&mut t.app);
    pass(9);
    press(&mut t.app, KeyCode::Char(':'));
    after(&mut t, 1);
    after(&mut t, 60);
    assert!(window(&t.app).is_none() && t.app.cmdline.is_some());
    press(&mut t.app, KeyCode::Esc);
    settle(&mut t.app);
    assert_eq!(window(&t.app), None, "a key just now");
    after(&mut t, 2);
    assert!(window(&t.app).is_some());
    // what was being typed as it came
    for c in ['n', 'd', 't'] {
        press(&mut t.app, KeyCode::Char(c));
    }
    assert!(window(&t.app).is_some() && t.app.settings.space.downloads);
}

#[test]
fn the_buttons_open_the_cleanup_and_the_trash() {
    let mut t = start(20, 20, 500, "");
    after(&mut t, 10);
    hit(&mut t, 'd');
    assert!(t.app.dialog.is_none() && t.app.cleanup.is_some());
    let mut t = start(20, 20, 500, "");
    after(&mut t, 10);
    hit(&mut t, 't');
    let opens = t.app.trash_views[0].is_some() || t.app.task.is_some();
    assert!(t.app.dialog.is_none() && opens, "{}", status(&t.app));
}

#[test]
fn never_turns_off_what_was_told_in_the_config_and_keeps_the_rest() {
    let mine = "# 내 설정\n[space_notice]\ntrash_gb = 30 # 많이\n";
    let mut t = start(20, 20, 500, mine);
    after(&mut t, 10);
    hit(&mut t, 'n');
    assert!(!t.app.settings.space.downloads && t.app.settings.space.trash);
    settle(&mut t.app);
    let text = config_text(&t);
    assert!(text.starts_with(mine) && text.contains("downloads = false"));
    assert!(!text.contains("trash = false"), "{text}");
    after(&mut t, WEEK + 10);
    assert_eq!(window(&t.app), None);
}

#[test]
fn a_config_that_cannot_be_written_is_told_and_it_is_off_for_this_run() {
    let mut t = start(20, 0, 500, "");
    after(&mut t, 10);
    fs::write(t.cfg.path().join("config.toml"), "a = \n").unwrap();
    hit(&mut t, 'n');
    settle(&mut t.app);
    assert_eq!(config_text(&t), "a = \n");
    assert!(!t.app.fail_box.is_empty() && !t.app.settings.space.downloads);
    press(&mut t.app, KeyCode::Esc);
    // mended, it is off all the same in this run
    fs::write(t.cfg.path().join("config.toml"), "# 고침\n").unwrap();
    t.app.reload_config();
    settle(&mut t.app);
    after(&mut t, 5);
    assert!(!t.app.settings.space.downloads);
    assert_eq!((looks(&t), window(&t.app)), (1, None));
    // until it is picked in the settings; another row is not it
    t.app.space_as_set("trash_gb");
    t.app.reload_config();
    settle(&mut t.app);
    assert!(!t.app.settings.space.downloads);
    t.app.space_as_set("downloads_gb");
    t.app.reload_config();
    settle(&mut t.app);
    assert!(t.app.settings.space.downloads);
}

/// The program ended before anyone looked how the write went.
#[test]
fn an_answer_that_was_not_written_is_told_at_the_end_of_the_program() {
    for (config, fails) in [("", false), ("a = \n", true)] {
        let mut t = start(20, 0, 500, "");
        after(&mut t, 10);
        fs::write(t.cfg.path().join("config.toml"), config).unwrap();
        hit(&mut t, 'n');
        assert!(t.app.flush_offline_mode(Duration::from_secs(30)));
        assert_eq!(t.app.space_unsaved().is_some(), fails, "{config:?}");
    }
}

/// Whoever sets another limit wants to know now, whatever was told before.
#[test]
fn a_lower_limit_is_looked_at_now_and_a_higher_one_is_not() {
    let mut t = start(20, 5, 500, "");
    after(&mut t, 10);
    hit(&mut t, 'l');
    settle(&mut t.app);
    let mut change = |config: &str| {
        fs::write(t.cfg.path().join("config.toml"), config).unwrap();
        t.app.reload_config();
        settle(&mut t.app);
        after(&mut t, 5);
        let told = window(&t.app).map(|(text, ..)| text);
        if told.is_some() {
            hit(&mut t, 'l');
            settle(&mut t.app);
        }
        (told, looks(&t))
    };
    with_lang(Lang::Ko, || {
        let (told, n) = change("lang = \"ko\"\n[space_notice]\ndownloads_gb = 30\n");
        assert_eq!((told, n), (None, 1));
        let (told, n) = change("lang = \"ko\"\n[space_notice]\ndownloads_gb = 30\ntrash_gb = 4\n");
        let told = told.unwrap();
        assert!(
            told.contains("휴지통") && !told.contains("다운로드 폴더"),
            "{told}"
        );
        assert_eq!(n, 2);
        let off = "[space_notice]\ndownloads = false\ntrash = false\ndisk = false\n";
        assert_eq!(change(off), (None, 2));
    });
}

#[test]
fn a_limit_raised_while_it_waits_takes_the_window_back() {
    let mut t = start(20, 0, 500, "");
    settle(&mut t.app);
    pass(9);
    press(&mut t.app, KeyCode::Char(':'));
    after(&mut t, 1);
    t.app.settings.space.downloads_gb = 21;
    press(&mut t.app, KeyCode::Esc);
    after(&mut t, 5);
    assert_eq!((looks(&t), window(&t.app)), (1, None));
}

/// Another hdir tells it: this one does not.
#[test]
fn only_one_hdir_tells_it() {
    let mut t = start(20, 0, 500, "");
    let file = t.dir.path().join("캐시").join("space-notice");
    settle(&mut t.app);
    pass(9);
    press(&mut t.app, KeyCode::Char(':'));
    after(&mut t, 1);
    assert!(crate::space::claim(
        &file,
        NOW.get(),
        crate::space::Why::Due
    ));
    press(&mut t.app, KeyCode::Esc);
    after(&mut t, 5);
    assert_eq!(window(&t.app), None);
    // it ended before it could
    after(&mut t, 200);
    assert!(window(&t.app).is_some());
}

/// On macOS the system would ask the person: Downloads is counted once they
/// opened it themselves.
#[test]
fn downloads_that_the_system_asks_about_waits_until_it_is_opened() {
    let t = start(20, 0, 500, "");
    let asks = |e: &mut Env| e.asks_about = Some("com.example.term".into());
    let mut t = start_in(t.dir, t.sizes, "", asks);
    after(&mut t, 10);
    assert_eq!((looks(&t), window(&t.app)), (1, None));
    after(&mut t, 60);
    assert_eq!(looks(&t), 1, "the folder beside it opens nothing");
    cursor_to(&mut t.app, "받은 파일");
    press(&mut t.app, KeyCode::Enter);
    settle(&mut t.app);
    after(&mut t, 5);
    assert_eq!(looks(&t), 2);
    assert!(window(&t.app).is_some());
}

/// One look at a time: a disk that never answers holds one thread, not one
/// more each day.
#[test]
fn a_trash_that_does_not_answer_is_given_up_and_holds_one_thread() {
    let t = start(20, 0, 500, "");
    let (go, held) = mpsc::channel::<()>();
    let held = std::sync::Mutex::new(held);
    let hangs = move |e: &mut Env| {
        e.trash = Arc::new(move |_| {
            let _ = held.lock().unwrap().recv();
            None
        });
    };
    let mut t = start_in(t.dir, t.sizes, "", hangs);
    pass(10);
    t.app.tick();
    assert!(t.app.space_waits());
    pass(149);
    t.app.tick();
    assert!(t.app.space_waits());
    pass(1);
    t.app.tick();
    assert!(!t.app.space_waits(), "given up until tomorrow");
    for _ in 0..3 {
        pass(DAY);
        t.app.tick();
        assert!(!t.app.space_waits(), "the first one still hangs");
    }
    drop(go);
    let start = Instant::now();
    while window(&t.app).is_none() {
        assert!(start.elapsed() < Duration::from_secs(30), "no look again");
        std::thread::sleep(Duration::from_millis(2));
        t.app.tick();
    }
    assert_eq!(looks(&t), 2);
}

/// The clock is set right all the time, by a second or by an hour.
#[test]
fn a_clock_that_goes_back_does_not_bring_it_again() {
    let mut t = start(20, 0, 500, "");
    after(&mut t, 10);
    hit(&mut t, 'l');
    settle(&mut t.app);
    NOW.set(NOW.get() - 3600);
    after(&mut t, 5);
    assert_eq!((looks(&t), window(&t.app)), (1, None));
    let mut other = start_in(t.dir, t.sizes, "", |_| {});
    after(&mut other, 10);
    assert_eq!((looks(&other), window(&other.app)), (1, None));
    // (one that was wrong by weeks keeps nothing quiet for weeks)
    NOW.set(NOW.get() - 30 * DAY);
    after(&mut other, 5);
    assert!(window(&other.app).is_some());
}

/// hdir started with a file it could not take, which says nothing of what is
/// wanted; mended, the week goes on.
#[test]
fn a_config_that_was_broken_for_a_while_asks_nothing_again() {
    let mut t = start(20, 0, 500, "");
    after(&mut t, 10);
    hit(&mut t, 'l');
    settle(&mut t.app);
    let mut t = start_in(t.dir, t.sizes, "a = \n", |_| {});
    after(&mut t, 10);
    assert_eq!((looks(&t), window(&t.app)), (1, None));
    fs::write(t.cfg.path().join("config.toml"), "").unwrap();
    t.app.reload_config();
    settle(&mut t.app);
    assert!(t.app.settings.space.downloads);
    after(&mut t, 5);
    assert_eq!((looks(&t), window(&t.app)), (1, None));
}

/// The settings were being read while the answer was written: what was read
/// is older than the answer.
#[test]
fn a_reload_under_way_does_not_bring_back_what_was_turned_off() {
    let mut t = start(20, 0, 500, "");
    after(&mut t, 10);
    let old = config::reload_settings(Some(t.cfg.path())).ok().unwrap();
    let (go, held) = mpsc::channel::<()>();
    t.app.task = Some(BgTask::spawn(BgKind::ConfigReload, move || {
        let _ = held.recv();
        BgResult::Settings(Box::new(old), false)
    }));
    hit(&mut t, 'n');
    assert!(t.app.flush_offline_mode(Duration::from_secs(30)));
    drop(go);
    std::thread::sleep(Duration::from_millis(50));
    settle(&mut t.app);
    assert!(!t.app.settings.space.downloads);
    after(&mut t, 5);
    assert_eq!((looks(&t), window(&t.app)), (1, None));
    // from then on the file says it, also that it is wanted again
    fs::write(t.cfg.path().join("config.toml"), "").unwrap();
    t.app.reload_config();
    settle(&mut t.app);
    assert!(t.app.settings.space.downloads);
    after(&mut t, 5);
    assert!(window(&t.app).is_some());
}

/// It waited behind a job for hours: the size is looked at again first.
#[test]
fn a_size_that_waited_for_long_is_looked_at_again() {
    let mut t = start(20, 20, 500, "");
    settle(&mut t.app);
    pass(9);
    press(&mut t.app, KeyCode::Char(':'));
    after(&mut t, 1);
    after(&mut t, 3600);
    t.sizes.trash.store(0, Ordering::SeqCst);
    press(&mut t.app, KeyCode::Esc);
    after(&mut t, 5);
    let (text, ..) = window(&t.app).unwrap();
    assert!(
        !text.contains("휴지통:") && !text.contains("Trash:"),
        "{text}"
    );
    assert_eq!(looks(&t), 2);
}

/// Nothing can be kept: it is told once in each run.
#[test]
fn without_a_cache_folder_it_is_told_once_in_a_run() {
    let t = start(20, 0, 500, "");
    let nowhere = |e: &mut Env| {
        let file = e.file.parent().unwrap().to_path_buf();
        fs::write(&file, "").unwrap();
    };
    let mut t = start_in(t.dir, t.sizes, "", nowhere);
    after(&mut t, 10);
    hit(&mut t, 'l');
    after(&mut t, DAY);
    assert_eq!((looks(&t), window(&t.app)), (1, None));
}
