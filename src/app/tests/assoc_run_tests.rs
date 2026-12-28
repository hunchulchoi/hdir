//! HDIR-26/27/28/29: extension associations

use super::*;
use crate::launcher::Launcher;
use std::path::Path;

#[derive(Default)]
struct Fake {
    log: Arc<Mutex<Vec<String>>>,
    fail_run: Mutex<Option<String>>,
    fail_spawn: Mutex<Option<String>>,
    spawn_delay: Mutex<Option<Duration>>,
    exit: Mutex<Option<i32>>,
}

fn line(kind: &str, argv: &[OsString], cwd: &Path) -> String {
    let a: Vec<_> = argv.iter().map(|a| a.to_string_lossy()).collect();
    format!("{kind} {} @{}", a.join("|"), cwd.display())
}

impl Launcher for Fake {
    fn run(&self, argv: &[OsString], cwd: &Path) -> Result<(), String> {
        self.log.lock().unwrap().push(line("run", argv, cwd));
        self.fail_run.lock().unwrap().clone().map_or(Ok(()), Err)
    }
    fn spawn_detached(&self, argv: &[OsString], cwd: &Path) -> Result<(), String> {
        let delay = *self.spawn_delay.lock().unwrap();
        if let Some(d) = delay {
            std::thread::sleep(d);
        }
        self.log.lock().unwrap().push(line("spawn", argv, cwd));
        self.fail_spawn.lock().unwrap().clone().map_or(Ok(()), Err)
    }
    fn spawn_watched(
        &self,
        argv: &[OsString],
        cwd: &Path,
        on_exit: Box<dyn FnOnce(Option<i32>) + Send>,
    ) -> Result<(), String> {
        self.spawn_detached(argv, cwd)?;
        let code = *self.exit.lock().unwrap();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            on_exit(code);
        });
        Ok(())
    }
    fn wait_key(&self) {
        self.log.lock().unwrap().push("wait_key".into());
    }
}

#[cfg_attr(windows, allow(dead_code))]
struct Env {
    _t: TempDir,
    _cfg: TempDir,
    app: App,
    log: Arc<Mutex<Vec<String>>>,
    fake: Arc<Fake>,
}

fn env(rules: &str) -> Env {
    let (t, mut app) = fixture();
    let cfg = config_with(rules);
    app.configure(Some(cfg.path().to_path_buf()), Some("truecolor"));
    let fake = Arc::new(Fake::default());
    let log = Arc::clone(&fake.log);
    app.launcher = fake.clone();
    cursor_to(&mut app, "f.txt");
    Env {
        _t: t,
        _cfg: cfg,
        app,
        log,
        fake,
    }
}

const CAT: &str = "[[assoc]]\next = [\"txt\"]\ncmd = \"cat {}\"\n";

#[cfg_attr(windows, allow(dead_code))]
fn run_pending_logged(e: &mut Env) {
    let l = Arc::clone(&e.log);
    e.app.run_pending(move |f| {
        l.lock().unwrap().push("suspend".into());
        let r = f();
        l.lock().unwrap().push("resume".into());
        Ok(r)
    });
}

fn log(e: &Env) -> Vec<String> {
    e.log.lock().unwrap().clone()
}

fn tick_until(app: &mut App, what: &str, done: impl Fn(&App) -> bool) {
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

#[test]
fn a_pasted_enter_runs_no_rule() {
    let mut e = env(CAT);
    e.app.burst = true;
    press(&mut e.app, KeyCode::Enter);
    e.app.burst = false;
    assert!(!e.app.has_pending_run());
    assert!(log(&e).is_empty());
    press(&mut e.app, KeyCode::Enter);
    assert!(e.app.has_pending_run());
}

#[cfg(unix)]
#[test]
fn enter_runs_a_foreground_rule_suspended_in_the_panel_cwd() {
    let mut e = env(CAT);
    press(&mut e.app, KeyCode::Enter);
    assert!(e.app.has_pending_run(), "queued for the main loop");
    assert!(log(&e).is_empty(), "nothing runs before the suspend");
    run_pending_logged(&mut e);
    let got = log(&e);
    assert_eq!(got.len(), 3, "{got:?}");
    assert_eq!(got[0], "suspend");
    let cwd = e.app.panels[0].cwd.display().to_string();
    assert!(
        got[1].starts_with("run ")
            && got[1].contains("|-c|cat \"$1\"|hdir|")
            && got[1].contains(&format!("{cwd}/f.txt|{cwd}|f @{cwd}")),
        "{got:?}"
    );
    assert_eq!(got[2], "resume");
    assert!(!e.app.has_pending_run());
    assert_eq!(e.app.status.as_deref(), Some("실행 완료: f.txt"));
}

#[cfg(unix)]
#[test]
fn wait_rule_reads_a_key_inside_the_suspension() {
    let mut e = env(&format!("{CAT}wait = true\n"));
    press(&mut e.app, KeyCode::Enter);
    run_pending_logged(&mut e);
    let got = log(&e);
    assert_eq!(got.len(), 4, "{got:?}");
    assert_eq!(got[0], "suspend");
    assert!(got[1].starts_with("run "));
    assert_eq!(got[2], "wait_key");
    assert_eq!(got[3], "resume");
}

#[cfg(unix)]
#[test]
fn background_rule_spawns_at_once_and_never_suspends() {
    let mut e = env(&format!("{CAT}background = true\n"));
    press(&mut e.app, KeyCode::Enter);
    assert!(!e.app.has_pending_run());
    tick_until(&mut e.app, "status", |a| {
        a.status.as_deref() == Some("실행: f.txt")
    });
    let got = log(&e);
    assert_eq!(got.len(), 1, "{got:?}");
    assert!(got[0].starts_with("spawn ") && got[0].contains("cat \"$1\""));
}

#[cfg(unix)]
#[test]
fn foreground_failure_and_spawn_failure_report_cmd_and_reason() {
    let mut e = env(CAT);
    *e.fake.fail_run.lock().unwrap() = Some("종료 코드 1".into());
    press(&mut e.app, KeyCode::Enter);
    run_pending_logged(&mut e);
    assert_eq!(e.app.status.as_deref(), Some("오류: cat {}: 종료 코드 1"));
    let mut e = env(&format!("{CAT}background = true\n"));
    *e.fake.fail_spawn.lock().unwrap() = Some("boom".into());
    press(&mut e.app, KeyCode::Enter);
    tick_until(&mut e.app, "error", |a| {
        a.status.as_deref() == Some("오류: cat {}: boom")
    });
}

#[cfg(unix)]
#[test]
fn terminal_failure_on_resume_is_reported() {
    let mut e = env(CAT);
    press(&mut e.app, KeyCode::Enter);
    e.app
        .run_pending(|_| Err(std::io::Error::other("tty gone")));
    assert!(e.app.status.as_deref().unwrap().contains("tty gone"));
}

#[test]
fn no_rule_text_opens_the_viewer_without_launching() {
    let mut e = env("");
    e.app.text_probe = Arc::new(|_| Ok(true));
    press(&mut e.app, KeyCode::Enter);
    tick_until(&mut e.app, "viewer", |a| a.viewer.is_some());
    assert!(log(&e).is_empty() && !e.app.has_pending_run());
}

#[test]
fn real_probe_treats_utf8_as_text_and_nul_bytes_as_binary() {
    let mut e = env("");
    press(&mut e.app, KeyCode::Enter); // f.txt = "x"
    tick_until(&mut e.app, "viewer", |a| a.viewer.is_some());

    let mut e = env("");
    let root = e.app.panels[0].cwd.clone();
    fs::write(root.join("blob.bin"), [0u8, 159, 146, 150, 0, 1, 2]).unwrap();
    e.app.reload_panel(0, None);
    settle(&mut e.app);
    cursor_to(&mut e.app, "blob.bin");
    press(&mut e.app, KeyCode::Enter);
    let l = Arc::clone(&e.log);
    tick_until(&mut e.app, "spawn", move |a| {
        !l.lock().unwrap().is_empty() && a.status.is_some()
    });
    assert!(e.app.viewer.is_none());
}

#[cfg(unix)]
#[test]
fn no_rule_binary_goes_to_the_system_opener_in_the_background() {
    let mut e = env("");
    e.app.text_probe = Arc::new(|_| Ok(false));
    press(&mut e.app, KeyCode::Enter);
    let l = Arc::clone(&e.log);
    tick_until(&mut e.app, "spawn", move |a| {
        !l.lock().unwrap().is_empty() && a.status.is_some()
    });
    let got = log(&e);
    let cwd = e.app.panels[0].cwd.display().to_string();
    assert_eq!(
        got,
        vec![format!(
            "spawn {}|{cwd}/f.txt @{cwd}",
            crate::assoc::system_opener()
        )]
    );
    assert!(e.app.viewer.is_none() && !e.app.has_pending_run());
    assert_eq!(e.app.status.as_deref(), Some("실행: f.txt"));
}

#[cfg(unix)]
#[test]
fn system_opener_spawn_failure_reports_error() {
    let mut e = env("");
    e.app.text_probe = Arc::new(|_| Ok(false));
    *e.fake.fail_spawn.lock().unwrap() = Some("no such file".into());
    press(&mut e.app, KeyCode::Enter);
    let want = format!("오류: {}: no such file", crate::assoc::system_opener());
    tick_until(&mut e.app, "error", |a| a.status.as_deref() == Some(&want));
}

#[test]
fn text_probe_does_not_block_the_ui_thread() {
    let mut e = env("");
    let (tx, rx) = mpsc::channel::<()>();
    let rx = Mutex::new(rx);
    e.app.text_probe = Arc::new(move |_| {
        let _ = rx.lock().unwrap().recv();
        Ok(true)
    });
    press(&mut e.app, KeyCode::Enter); // returns while the probe waits
    assert!(e.app.viewer.is_none());
    tx.send(()).unwrap();
    tick_until(&mut e.app, "viewer", |a| a.viewer.is_some());
}

#[test]
fn enter_on_directories_never_launches() {
    let mut e = env(CAT);
    cursor_to(&mut e.app, "adir");
    press(&mut e.app, KeyCode::Enter);
    settle(&mut e.app);
    assert!(log(&e).is_empty() && !e.app.has_pending_run());
}

#[cfg(windows)]
#[test]
fn windows_rule_runs_through_powershell() {
    let mut e = env(CAT);
    press(&mut e.app, KeyCode::Enter);
    assert!(e.app.has_pending_run(), "{:?}", e.app.status);
}

#[cfg(windows)]
#[test]
fn windows_system_opener_is_explorer() {
    let mut e = env("");
    e.app.text_probe = Arc::new(|_| Ok(false));
    press(&mut e.app, KeyCode::Enter);
    let l = Arc::clone(&e.log);
    tick_until(&mut e.app, "spawn", move |a| {
        !l.lock().unwrap().is_empty() && a.status.is_some()
    });
    assert!(
        log(&e)[0].starts_with("spawn explorer.exe|"),
        "{:?}",
        log(&e)
    );
}

// ---- review fixes: stale probes, probe errors, special files, bg spawn ----

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering as AO};

#[cfg(unix)]
fn add_file(e: &mut Env, name: &str) {
    let root = e.app.panels[0].cwd.clone();
    fs::write(root.join(name), "y").unwrap();
    e.app.reload_panel(0, None);
    settle(&mut e.app);
}

const BG: &str = "[[assoc]]\next = [\"txt\"]\ncmd = \"cat {}\"\nbackground = true\n";

#[test]
fn a_refused_background_rule_says_why() {
    let mut e = env(BG);
    *e.fake.exit.lock().unwrap() = Some(assoc::GUARD_BATCH);
    press(&mut e.app, KeyCode::Enter);
    let why = assoc::guard_msg(assoc::GUARD_BATCH).unwrap();
    tick_until(&mut e.app, "the reason", |a| {
        a.status.as_deref().is_some_and(|s| s.contains(why))
    });
}

/// The fake never runs the script, so nothing but the app removes it.
#[cfg(windows)]
#[test]
fn a_script_that_did_not_run_is_removed() {
    let script = |e: &Env| {
        let l = log(e).into_iter().find(|l| l.contains(".ps1")).unwrap();
        let p = l.split('|').find(|p| p.ends_with(".ps1")).unwrap();
        PathBuf::from(p)
    };
    let gone = |p: PathBuf| {
        let end = Instant::now() + Duration::from_secs(30);
        while p.exists() {
            assert!(Instant::now() < end, "{p:?} is left");
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    let mut e = env(CAT);
    press(&mut e.app, KeyCode::Enter);
    run_pending_logged(&mut e);
    gone(script(&e));
    for fail in [None, Some("no program".to_string())] {
        let mut e = env(BG);
        *e.fake.fail_spawn.lock().unwrap() = fail;
        press(&mut e.app, KeyCode::Enter);
        tick_until(&mut e.app, "spawn", |a| a.status.is_some());
        gone(script(&e));
    }
}

fn quiet_ticks(app: &mut App) {
    for _ in 0..40 {
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// A probe that blocks for `f.txt` until `open` is set (text), and
/// answers `Ok(false)` at once for any other file.
fn gated_probe(open: &Arc<AtomicBool>, calls: &Arc<std::sync::atomic::AtomicUsize>) -> TextProbe {
    let (open, calls) = (Arc::clone(open), Arc::clone(calls));
    Arc::new(move |p| {
        calls.fetch_add(1, AO::SeqCst);
        if p.file_name().is_some_and(|n| n == "f.txt") {
            while !open.load(AO::SeqCst) {
                std::thread::sleep(Duration::from_millis(2));
            }
            return Ok(true);
        }
        Ok(false)
    })
}

#[cfg(unix)]
#[test]
fn stale_probe_is_ignored_after_a_newer_enter() {
    let mut e = env("");
    add_file(&mut e, "g.txt");
    let (open, calls) = (
        Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicUsize::new(0)),
    );
    e.app.text_probe = gated_probe(&open, &calls);
    cursor_to(&mut e.app, "f.txt");
    press(&mut e.app, KeyCode::Enter); // A pending
    cursor_to(&mut e.app, "g.txt");
    press(&mut e.app, KeyCode::Enter); // B supersedes A
    open.store(true, AO::SeqCst); // release A
    let l = Arc::clone(&e.log);
    tick_until(&mut e.app, "B spawn", move |_| {
        !l.lock().unwrap().is_empty()
    });
    quiet_ticks(&mut e.app);
    assert!(e.app.viewer.is_none(), "A's text result must be dropped");
    let got = log(&e);
    assert_eq!(got.len(), 1, "{got:?}");
    assert!(got[0].contains("g.txt"), "{got:?}");
}

#[test]
fn stale_probe_is_ignored_after_a_screen_opened_and_closed() {
    let mut e = env("");
    let (open, calls) = (
        Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicUsize::new(0)),
    );
    e.app.text_probe = gated_probe(&open, &calls);
    press(&mut e.app, KeyCode::Enter); // A pending
    press(&mut e.app, KeyCode::F(1));
    assert!(e.app.screen.is_some());
    press(&mut e.app, KeyCode::Esc);
    assert!(e.app.screen.is_none());
    open.store(true, AO::SeqCst);
    quiet_ticks(&mut e.app);
    assert!(e.app.viewer.is_none() && log(&e).is_empty());
}

#[test]
fn stale_probe_is_ignored_after_tab() {
    let mut e = env("");
    let (open, calls) = (
        Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicUsize::new(0)),
    );
    e.app.text_probe = gated_probe(&open, &calls);
    press(&mut e.app, KeyCode::Enter);
    press(&mut e.app, KeyCode::Tab);
    press(&mut e.app, KeyCode::Tab);
    open.store(true, AO::SeqCst);
    quiet_ticks(&mut e.app);
    assert!(e.app.viewer.is_none() && log(&e).is_empty());
}

fn status_starts(e: &mut Env, prefix: &str) {
    let prefix = prefix.to_string();
    tick_until(&mut e.app, "probe error", move |a| {
        a.status.as_deref().is_some_and(|s| s.starts_with(&prefix))
    });
    assert!(e.app.viewer.is_none() && log(e).is_empty());
    assert!(!e.app.has_pending_run());
}

#[test]
fn vanished_file_reports_an_error_instead_of_opening() {
    let mut e = env("");
    let root = e.app.panels[0].cwd.clone();
    fs::remove_file(root.join("f.txt")).unwrap();
    press(&mut e.app, KeyCode::Enter);
    status_starts(&mut e, "오류: f.txt: ");
}

#[cfg(unix)]
#[test]
fn unreadable_file_reports_an_error_instead_of_opening() {
    use std::os::unix::fs::PermissionsExt;
    let mut e = env("");
    let root = e.app.panels[0].cwd.clone();
    let f = root.join("f.txt");
    fs::set_permissions(&f, fs::Permissions::from_mode(0o000)).unwrap();
    if fs::File::open(&f).is_ok() {
        return; // running as root: cannot make it unreadable
    }
    press(&mut e.app, KeyCode::Enter);
    status_starts(&mut e, "오류: f.txt: ");
}

#[cfg(unix)]
#[test]
fn broken_symlink_reports_an_error_instead_of_opening() {
    let mut e = env("");
    let root = e.app.panels[0].cwd.clone();
    std::os::unix::fs::symlink(root.join("nowhere"), root.join("dangling.txt")).unwrap();
    e.app.reload_panel(0, None);
    settle(&mut e.app);
    cursor_to(&mut e.app, "dangling.txt");
    press(&mut e.app, KeyCode::Enter);
    status_starts(&mut e, "오류: dangling.txt: ");
}

#[cfg(unix)]
#[test]
fn fifo_is_rejected_without_a_blocking_read() {
    let mut e = env("");
    let root = e.app.panels[0].cwd.clone();
    let fifo = root.join("pipe");
    let c = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
    e.app.reload_panel(0, None);
    settle(&mut e.app);
    cursor_to(&mut e.app, "pipe");
    press(&mut e.app, KeyCode::Enter);
    tick_until(&mut e.app, "special", |a| {
        a.status.as_deref() == Some("특수 파일은 열 수 없음")
    });
    assert!(e.app.viewer.is_none() && log(&e).is_empty());
}

#[test]
fn probe_spam_keeps_one_in_flight_and_at_most_two_runs() {
    let mut e = env("");
    let (open, calls) = (
        Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicUsize::new(0)),
    );
    e.app.text_probe = gated_probe(&open, &calls);
    for _ in 0..10 {
        press(&mut e.app, KeyCode::Enter);
    }
    // on a busy machine the worker may take a while to start
    tick_until(&mut e.app, "the probe", |_| calls.load(AO::SeqCst) > 0);
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(calls.load(AO::SeqCst), 1, "one probe in flight");
    open.store(true, AO::SeqCst);
    tick_until(&mut e.app, "viewer", |a| a.viewer.is_some());
    quiet_ticks(&mut e.app);
    assert!(calls.load(AO::SeqCst) <= 2, "{}", calls.load(AO::SeqCst));
}

#[cfg(unix)]
#[test]
fn background_spawn_does_not_block_the_ui_thread() {
    let mut e = env(&format!("{CAT}background = true\n"));
    *e.fake.spawn_delay.lock().unwrap() = Some(Duration::from_millis(600));
    let t0 = Instant::now();
    press(&mut e.app, KeyCode::Enter);
    press(&mut e.app, KeyCode::Down);
    assert!(t0.elapsed() < Duration::from_millis(300), "UI blocked");
    tick_until(&mut e.app, "status", |a| {
        a.status.as_deref() == Some("실행: f.txt")
    });
}

// ---- open-with menu ----

const TWO: &str = "[[assoc]]\next = [\"txt\"]\ncmd = \"cat {}\"\nname = \"Cat\"\n[[assoc]]\nglob = \"f.*\"\ncmd = \"less {}\"\n";

#[test]
fn ctrl_o_and_shift_enter_open_the_open_with_menu() {
    for (code, mods) in [
        (KeyCode::Char('o'), KeyModifiers::CONTROL),
        (KeyCode::Enter, KeyModifiers::SHIFT),
    ] {
        let mut e = env(TWO);
        press_mods(&mut e.app, code, mods);
        let open = e.app.menu.as_ref().expect("menu open");
        assert_eq!(
            open.menu.items,
            ["less {}", "Cat", "시스템 기본 프로그램", "뷰어(F3)"]
        );
    }
}

#[test]
fn open_with_without_rules_lists_system_and_viewer_only() {
    let mut e = env("");
    press_mods(&mut e.app, KeyCode::Char('o'), KeyModifiers::CONTROL);
    assert_eq!(
        e.app.menu.as_ref().unwrap().menu.items,
        ["시스템 기본 프로그램", "뷰어(F3)"]
    );
}

#[cfg(unix)]
#[test]
fn open_with_runs_the_chosen_rule() {
    let mut e = env(TWO);
    press_mods(&mut e.app, KeyCode::Char('o'), KeyModifiers::CONTROL);
    press(&mut e.app, KeyCode::Down); // "Cat"
    press(&mut e.app, KeyCode::Enter);
    assert!(e.app.menu.is_none());
    run_pending_logged(&mut e);
    let got = log(&e);
    assert!(got[1].contains("|-c|cat \"$1\"|"), "{got:?}");
}

#[cfg(unix)]
#[test]
fn open_with_system_and_viewer_choices() {
    let mut e = env(TWO);
    press_mods(&mut e.app, KeyCode::Char('o'), KeyModifiers::CONTROL);
    press(&mut e.app, KeyCode::Down);
    press(&mut e.app, KeyCode::Down); // system
    press(&mut e.app, KeyCode::Enter);
    let l = Arc::clone(&e.log);
    tick_until(&mut e.app, "spawn", move |_| !l.lock().unwrap().is_empty());
    let got = log(&e);
    assert_eq!(got.len(), 1, "{got:?}");
    assert!(got[0].starts_with(&format!("spawn {}|", crate::assoc::system_opener())));

    let mut e = env(TWO);
    press_mods(&mut e.app, KeyCode::Char('o'), KeyModifiers::CONTROL);
    for _ in 0..3 {
        press(&mut e.app, KeyCode::Down); // viewer
    }
    press(&mut e.app, KeyCode::Enter);
    assert!(e.app.viewer.is_some() && log(&e).is_empty());
}

#[test]
fn open_with_esc_cancels_and_dirs_are_refused() {
    let mut e = env(TWO);
    press_mods(&mut e.app, KeyCode::Char('o'), KeyModifiers::CONTROL);
    press(&mut e.app, KeyCode::Esc);
    assert!(e.app.menu.is_none() && !e.app.has_pending_run());
    cursor_to(&mut e.app, "adir");
    press_mods(&mut e.app, KeyCode::Char('o'), KeyModifiers::CONTROL);
    assert!(e.app.menu.is_none());
    let said = e.app.status.unwrap_or_default();
    assert!(said.starts_with("파일에 커서를"), "{said}");
}

#[test]
fn f9_menu_has_the_open_with_item() {
    let mut e = env(TWO);
    e.app.open_main_menu();
    pick(&mut e.app, "연결 프로그램 선택");
    assert_eq!(e.app.menu.as_ref().unwrap().menu.items.len(), 4);
}
