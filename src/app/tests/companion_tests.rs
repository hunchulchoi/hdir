//! HDIR-456: Companion tools window integration tests.
//!
//! Uses only fake `packages_run::Runner` and fake/temp git repos (never invokes
//! real `lazygit`, `lazydocker`, `brew`, `apt`, `dnf`, or `winget`).

use super::*;
use crate::packages::Manager;
use crate::packages_run::fake::{Fake, out};
use crate::toolwin::Kind;

fn settle_companion(app: &mut App) {
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        app.tick();
        let busy = app
            .companion
            .as_ref()
            .is_some_and(|p| p.loading() || p.busy());
        if !busy {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("companion pane did not settle");
}

#[test]
fn opens_via_leader_x_z_shows_fdfind_and_checks_repo_before_install() {
    let (_t, mut app) = fixture();
    let fake = Fake::brew(&[], &[]);
    *fake.managers.lock().unwrap() = Ok(vec![Manager::Apt]);
    fake.set_program("fdfind", "/usr/bin/fdfind");
    *fake.found.lock().unwrap() = out(0, "", "");
    app.companion_local = Some(fake.clone());

    let _ = draw_text(&mut app, 80, 24);
    press(&mut app, KeyCode::Char('\\'));
    press(&mut app, KeyCode::Char('x'));
    press(&mut app, KeyCode::Char('z'));
    assert_eq!(app.tool_window(), Some(Kind::Companion));
    assert_eq!(app.tool_beside(), Some(Kind::Companion));
    settle_companion(&mut app);

    let screen = draw_text(&mut app, 80, 24);
    assert!(screen.contains("lazygit"), "{screen}");
    assert!(screen.contains("fdfind"), "must detect fdfind:\n{screen}");

    // Cursor 0 = lazygit (missing in apt repo) -> Enter queries repo -> official guide notice (no dialog)
    press(&mut app, KeyCode::Enter);
    settle_companion(&mut app);
    assert!(app.dialog.is_none());
    let status = app.status.clone().unwrap_or_default();
    assert!(
        status.contains("https://github.com/jesseduffield/lazygit"),
        "expected official guide URL: {status}"
    );

    // Repo query failure (exit 1 with error) -> says could not query, NOT "not in repo"
    *fake.found.lock().unwrap() = out(1, "", "E: Unable to fetch");
    press(&mut app, KeyCode::Char('i'));
    settle_companion(&mut app);
    assert!(app.dialog.is_none());
    let status = app.status.clone().unwrap_or_default();
    assert!(
        status.contains("물어보지 못함") || status.contains("could not query"),
        "expected query failure message: {status}"
    );
}

#[test]
fn brew_install_opens_cancel_default_packages_dialog_and_offline_blocks_install() {
    let (_t, mut app) = fixture();
    let fake = Fake::brew(&[], &[]);
    *fake.found.lock().unwrap() = out(0, "lazygit\n", "");
    app.companion_local = Some(fake.clone());

    app.panel_action(Action::CompanionTools);
    settle_companion(&mut app);

    // Enter on missing lazygit queries brew -> opens PendingAction::Packages dialog (Cancel default)
    press(&mut app, KeyCode::Enter);
    settle_companion(&mut app);
    assert!(
        matches!(app.dialog, Some((_, PendingAction::Packages(_)))),
        "expected Packages install confirmation dialog"
    );
    // Bare Enter cancels once the settle guard elapses
    app.palette_guard_until = None;
    if let Some((dlg, _)) = app.dialog.as_mut() {
        dlg.note_key(0);
    }
    app.mono = || Instant::now() + Duration::from_secs(60);
    press(&mut app, KeyCode::Enter);
    assert!(app.dialog.is_none());
    assert!(app.pending_packages.is_none());

    // Offline mode blocks install cleanly
    app.settings.offline = true;
    app.companion.as_mut().unwrap().set_offline(true);
    let before = fake.asked();
    press(&mut app, KeyCode::Char('i'));
    settle_companion(&mut app);
    assert!(app.dialog.is_none());
    assert_eq!(fake.asked(), before, "offline must not query repo");
}

fn fake_git_reader(
    f: impl Fn(&[&str]) -> Result<crate::gitstat::Done, crate::gitstat::RunError>
    + Send
    + Sync
    + 'static,
) -> std::sync::Arc<crate::git_run::Reader> {
    let run: crate::git_run::Run = std::sync::Arc::new(move |args, _, _| {
        let owned: Vec<String> = args
            .iter()
            .map(|s| s.to_string_lossy().into_owned())
            .collect();
        let refs: Vec<&str> = owned.iter().map(String::as_str).collect();
        f(&refs)
    });
    std::sync::Arc::new(crate::git_run::Reader::new(run, None))
}

#[test]
fn lazygit_checks_repo_not_repo_and_settings_with_fake_git_reader() {
    use crate::gitstat::Done as GitOut;

    let (dir, mut app) = fixture();
    let fake = Fake::brew(&[], &[]);
    fake.set_program("lazygit", "/opt/homebrew/bin/lazygit");
    fake.set_program("lazydocker", "/opt/homebrew/bin/lazydocker");
    app.companion_local = Some(fake.clone());

    // 1. Not a Git repo -> refused
    app.git_reader = Some(fake_git_reader(|_| {
        Ok(GitOut {
            code: Some(128),
            out: Vec::new(),
            err: b"fatal: not a git repository".to_vec(),
            truncated: false,
        })
    }));
    app.panel_action(Action::CompanionTools);
    settle_companion(&mut app);
    // an Enter of a paste does not even ask: the program would start later
    app.burst = true;
    press(&mut app, KeyCode::Enter);
    app.burst = false;
    settle_companion(&mut app);
    assert!(app.status.as_ref().unwrap().contains("한꺼번에"));
    press(&mut app, KeyCode::Enter);
    settle_companion(&mut app);
    assert!(app.pending_run.is_none());
    let status = app.status.clone().unwrap_or_default();
    assert!(
        status.contains("Git 저장소") || status.contains("Not a Git repository"),
        "{status}"
    );

    // Cursor 1 = lazydocker -> launches with full path and cwd
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    settle_companion(&mut app);
    let job = app.pending_run.take().expect("lazydocker RunJob");
    assert_eq!(job.label, "lazydocker");
    assert_eq!(
        job.plan,
        crate::assoc::Plan::from(vec![std::ffi::OsString::from(
            "/opt/homebrew/bin/lazydocker"
        )])
    );

    // 2. Existing pending_run must NOT be overwritten
    app.pending_run = Some(job);
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.pending_run.as_ref().unwrap().label, "lazydocker");
    assert!(app.status.is_some());
    app.pending_run = None;
    press(&mut app, KeyCode::Esc);

    // 3. Untrusted repo settings -> refused with Git window guidance
    let top = dir.path().to_string_lossy().into_owned();
    let gd = dir.path().join(".git").to_string_lossy().into_owned();
    let (top_s, gd_s) = (top.clone(), gd.clone());
    let dangerous = b"local\0core.fsmonitor\n/tmp/evil.sh\0";
    app.git_reader = Some(fake_git_reader(move |args| {
        if args.contains(&"--show-toplevel") {
            return Ok(GitOut {
                code: Some(0),
                out: format!("true\n{top_s}\n{gd_s}\n").into_bytes(),
                err: Vec::new(),
                truncated: false,
            });
        }
        if args.contains(&"--show-scope") {
            return Ok(GitOut {
                code: Some(0),
                out: dangerous.to_vec(),
                err: Vec::new(),
                truncated: false,
            });
        }
        Ok(GitOut {
            code: Some(0),
            out: Vec::new(),
            err: Vec::new(),
            truncated: false,
        })
    }));
    app.panel_action(Action::CompanionTools);
    settle_companion(&mut app);
    press(&mut app, KeyCode::Enter);
    settle_companion(&mut app);
    assert!(app.pending_run.is_none());
    let status = app.status.clone().unwrap_or_default();
    assert!(status.contains("\\ x g"), "{status}");
    press(&mut app, KeyCode::Esc);

    // 4. Clean Git repo -> lazygit launches with full path + cwd
    app.git_reader = Some(fake_git_reader(move |args| {
        if args.contains(&"--show-toplevel") {
            return Ok(GitOut {
                code: Some(0),
                out: format!("true\n{top}\n{gd}\n").into_bytes(),
                err: Vec::new(),
                truncated: false,
            });
        }
        Ok(GitOut {
            code: Some(0),
            out: Vec::new(),
            err: Vec::new(),
            truncated: false,
        })
    }));
    app.panel_action(Action::CompanionTools);
    settle_companion(&mut app);
    press(&mut app, KeyCode::Enter);
    settle_companion(&mut app);
    let job2 = app.pending_run.take().expect("lazygit RunJob");
    assert_eq!(job2.label, "lazygit");
    assert_eq!(
        job2.plan,
        crate::assoc::Plan::from(vec![std::ffi::OsString::from("/opt/homebrew/bin/lazygit")])
    );
    assert_eq!(job2.cwd, app.panels[0].cwd);
}

#[test]
fn pending_install_does_not_clobber_other_dialog_and_r_does_not_cancel_check_and_stale_serial_ignored()
 {
    use std::sync::{Arc, Condvar, Mutex};

    struct GatedRunner {
        inner: Arc<Fake>,
        gate: Arc<(Mutex<bool>, Condvar)>,
        entered: Arc<std::sync::atomic::AtomicBool>,
    }

    impl crate::packages_run::Runner for GatedRunner {
        fn run(
            &self,
            argv: &[String],
            limit: Duration,
            cancel: &std::sync::atomic::AtomicBool,
        ) -> crate::session::CmdOutput {
            if argv.iter().any(|a| a == "search") {
                self.entered
                    .store(true, std::sync::atomic::Ordering::SeqCst);
                let (lock, cv) = &*self.gate;
                let mut open = lock.lock().unwrap();
                while !*open && !cancel.load(std::sync::atomic::Ordering::SeqCst) {
                    let (g, _) = cv.wait_timeout(open, Duration::from_millis(10)).unwrap();
                    open = g;
                }
                if cancel.load(std::sync::atomic::Ordering::SeqCst) {
                    return out(1, "", "cancelled");
                }
            }
            self.inner.run(argv, limit, cancel)
        }
        fn managers(
            &self,
            cancel: &std::sync::atomic::AtomicBool,
        ) -> Result<Vec<Manager>, crate::packages::PackagesError> {
            self.inner.managers(cancel)
        }
        fn find_program(&self, program: &str) -> Option<PathBuf> {
            self.inner.find_program(program)
        }
        fn on_terminal(&self, command: &[String]) -> Option<Vec<std::ffi::OsString>> {
            self.inner.on_terminal(command)
        }
        fn host(&self) -> Option<String> {
            None
        }
    }

    let (_t, mut app) = fixture();
    let fake = Fake::brew(&[], &[]);
    *fake.found.lock().unwrap() = out(0, "lazygit\n", "");
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let entered = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let runner = Arc::new(GatedRunner {
        inner: fake,
        gate: Arc::clone(&gate),
        entered: Arc::clone(&entered),
    });
    app.companion_local = Some(runner.clone());

    // Open companion window and start install repo check
    let _ = draw_text(&mut app, 80, 24);
    app.panel_action(Action::CompanionTools);
    settle_companion(&mut app);
    press(&mut app, KeyCode::Enter);
    let deadline = Instant::now() + Duration::from_secs(2);
    while !entered.load(std::sync::atomic::Ordering::SeqCst) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(entered.load(std::sync::atomic::Ordering::SeqCst));

    // Pressing `r` while repo check is in flight must NOT cancel the repo check!
    press(&mut app, KeyCode::Char('r'));

    // Switch to file panel and open F8 delete confirmation dialog while repo check finishes
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::F(8));
    assert!(
        app.dialog.is_some() && !matches!(app.dialog, Some((_, PendingAction::Packages(_)))),
        "expected Delete dialog"
    );

    // Release repo check worker -> tick -> Delete dialog must NOT be clobbered!
    {
        let (lock, cv) = &*gate;
        *lock.lock().unwrap() = true;
        cv.notify_all();
    }
    let deadline = Instant::now() + Duration::from_secs(2);
    while app.companion.as_ref().is_some_and(|p| p.busy()) && Instant::now() < deadline {
        app.tick();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        app.dialog.is_some() && !matches!(app.dialog, Some((_, PendingAction::Packages(_)))),
        "install prompt must not clobber Delete dialog"
    );

    // Cancel Delete dialog and return focus to companion pane -> deferred install dialog opens!
    press(&mut app, KeyCode::Esc);
    assert!(app.dialog.is_none());
    press(&mut app, KeyCode::Tab);
    app.tick();
    assert!(
        matches!(app.dialog, Some((_, PendingAction::Packages(_)))),
        "deferred install dialog should open once companion pane has keys; status={:?}, tool_window={:?}, has_pending={:?}",
        app.status,
        app.tool_window(),
        app.companion.as_ref().map(|p| p.has_pending())
    );
    press(&mut app, KeyCode::Esc);
    // the look for the tools that `r` began: until it ends Enter only says so
    settle_companion(&mut app);

    // Open install dialog, then reopen companion pane with a new serial -> keep_packages_question closes stale dialog
    press(&mut app, KeyCode::Enter);
    settle_companion(&mut app);
    assert!(matches!(app.dialog, Some((_, PendingAction::Packages(_)))));
    let old_serial = app.companion.as_ref().unwrap().serial;
    let new_runner = app.companion.as_ref().unwrap().runner();
    let git_reader = std::sync::Arc::new(crate::git_run::Reader::system());
    app.companion_serial = app.companion_serial.wrapping_add(1).max(1);
    let new_serial = app.companion_serial;
    assert_ne!(old_serial, new_serial);
    app.companion = Some(crate::companion_view::CompanionPane::open(
        new_serial,
        new_runner,
        git_reader,
        None,
        false,
        Vec::new(),
    ));
    app.tick();
    assert!(
        app.dialog.is_none(),
        "stale Packages dialog for old serial must be closed"
    );
    settle_companion(&mut app);

    // Closing the pane while a slow check is in flight drops its receiver cleanly
    *gate.0.lock().unwrap() = false;
    entered.store(false, std::sync::atomic::Ordering::SeqCst);
    press(&mut app, KeyCode::Enter);
    let deadline = Instant::now() + Duration::from_secs(2);
    while !entered.load(std::sync::atomic::Ordering::SeqCst) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    press(&mut app, KeyCode::Esc);
    assert!(app.companion.is_none());
    app.panel_action(Action::CompanionTools);
    {
        let (lock, cv) = &*gate;
        *lock.lock().unwrap() = true;
        cv.notify_all();
    }
    settle_companion(&mut app);
    assert!(
        app.dialog.is_none(),
        "worker from closed pane must not open a dialog"
    );

    // `r` clears a held pending_ask so returning to the pane does not open it
    *gate.0.lock().unwrap() = false;
    entered.store(false, std::sync::atomic::Ordering::SeqCst);
    press(&mut app, KeyCode::Enter);
    let deadline = Instant::now() + Duration::from_secs(2);
    while !entered.load(std::sync::atomic::Ordering::SeqCst) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    press(&mut app, KeyCode::Tab);
    {
        let (lock, cv) = &*gate;
        *lock.lock().unwrap() = true;
        cv.notify_all();
    }
    let deadline = Instant::now() + Duration::from_secs(2);
    while app.companion.as_ref().is_some_and(|p| p.busy()) && Instant::now() < deadline {
        app.tick();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(app.companion.as_ref().unwrap().has_pending());
    app.companion.as_mut().unwrap().reload();
    assert!(!app.companion.as_ref().unwrap().has_pending());
    press(&mut app, KeyCode::Tab);
    settle_companion(&mut app);
    assert!(app.dialog.is_none(), "reload must discard held pending_ask");

    // Leader menu `\ x` closes the companion pane cleanly
    press(&mut app, KeyCode::Char('\\'));
    press(&mut app, KeyCode::Char('x'));
    assert!(app.companion.is_none());
}

#[test]
fn pending_lazygit_launch_waits_while_user_left_companion_pane() {
    use crate::gitstat::Done as GitOut;
    use std::sync::{Arc, Condvar, Mutex};

    let (dir, mut app) = fixture();
    let fake = Fake::brew(&[], &[]);
    fake.set_program("lazygit", "/opt/homebrew/bin/lazygit");
    app.companion_local = Some(fake);

    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let entered = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let top = dir.path().to_string_lossy().into_owned();
    let gd = dir.path().join(".git").to_string_lossy().into_owned();
    let gate_c = Arc::clone(&gate);
    let entered_c = Arc::clone(&entered);
    app.git_reader = Some(fake_git_reader(move |args| {
        if args.contains(&"--show-toplevel") {
            entered_c.store(true, std::sync::atomic::Ordering::SeqCst);
            let (lock, cv) = &*gate_c;
            let mut open = lock.lock().unwrap();
            while !*open {
                let (g, _) = cv.wait_timeout(open, Duration::from_millis(10)).unwrap();
                open = g;
            }
            return Ok(GitOut {
                code: Some(0),
                out: format!("true\n{top}\n{gd}\n").into_bytes(),
                err: Vec::new(),
                truncated: false,
            });
        }
        Ok(GitOut {
            code: Some(0),
            out: Vec::new(),
            err: Vec::new(),
            truncated: false,
        })
    }));

    let _ = draw_text(&mut app, 80, 24);
    app.panel_action(Action::CompanionTools);
    settle_companion(&mut app);

    // Start lazygit git-repo check, then Tab away to the file panel before it finishes
    press(&mut app, KeyCode::Enter);
    let deadline = Instant::now() + Duration::from_secs(2);
    while !entered.load(std::sync::atomic::Ordering::SeqCst) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    press(&mut app, KeyCode::Tab);

    // Release git check -> tick while on file panel -> must NOT launch yet!
    {
        let (lock, cv) = &*gate;
        *lock.lock().unwrap() = true;
        cv.notify_all();
    }
    let deadline = Instant::now() + Duration::from_secs(2);
    while app.companion.as_ref().is_some_and(|p| p.busy()) && Instant::now() < deadline {
        app.tick();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        app.pending_run.is_none(),
        "lazygit must not hijack screen while user is on the file panel"
    );

    // Return focus to companion pane -> deferred launch now fires
    press(&mut app, KeyCode::Tab);
    app.tick();
    assert_eq!(
        app.pending_run.as_ref().map(|j| j.label.as_str()),
        Some("lazygit")
    );
    app.pending_run = None;

    // Now test changing folder while git check is in flight -> refuses with "폴더가 바뀌어 열지 않음: 다시 Enter"
    let sub = dir.path().join("sub");
    fs::create_dir_all(&sub).unwrap();
    *gate.0.lock().unwrap() = false;
    entered.store(false, std::sync::atomic::Ordering::SeqCst);
    press(&mut app, KeyCode::Enter);
    let deadline = Instant::now() + Duration::from_secs(2);
    while !entered.load(std::sync::atomic::Ordering::SeqCst) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    press(&mut app, KeyCode::Tab);
    app.panels[app.active].cwd = sub;
    {
        let (lock, cv) = &*gate;
        *lock.lock().unwrap() = true;
        cv.notify_all();
    }
    let deadline = Instant::now() + Duration::from_secs(2);
    while app.companion.as_ref().is_some_and(|p| p.busy()) && Instant::now() < deadline {
        app.tick();
        std::thread::sleep(Duration::from_millis(5));
    }
    press(&mut app, KeyCode::Tab);
    app.tick();
    assert!(
        app.pending_run.is_none(),
        "must not launch lazygit for stale cwd"
    );
    let status = app.status.clone().unwrap_or_default();
    assert!(
        status.contains("폴더가 바뀌어 열지 않음") || status.contains("Folder changed"),
        "{status}"
    );
}

#[test]
fn user_programs_launch_with_placeholders_modes_reload_cursor_and_recheck() {
    let (dir, mut app) = fixture();
    let sample = dir.path().join("report.txt");
    fs::write(&sample, b"hello").unwrap();
    let other = dir.path().join("other.txt");
    fs::write(&other, b"world").unwrap();
    app.panels[0].reload();

    // Parse [[programs]] via resolve_programs
    let raw: toml::Value = toml::from_str(
        r#"
        [[programs]]
        name = "Edit\u0007Me"
        program = "myedit"
        args = ["--dir", "{dir}", "{file}", "{name}"]
        desc = "Fast\tEditor"

        [[programs]]
        name = "WaitApp"
        program = "mywait"
        wait = true
        "#,
    )
    .unwrap();
    let (progs, warnings) = crate::companion::resolve_programs(raw.get("programs"));
    assert!(warnings.is_empty(), "{warnings:?}");
    app.settings.programs = progs;

    let fake = Fake::brew(&[], &[]);
    fake.set_program("myedit", "/opt/tools/myedit");
    fake.set_program("mywait", "/opt/tools/mywait");
    app.companion_local = Some(fake.clone());

    // Position file panel cursor on `report.txt`
    let idx = app.panels[0]
        .entries
        .iter()
        .position(|e| e.name == "report.txt")
        .unwrap();
    app.panels[0].cursor = idx;

    app.panel_action(Action::CompanionTools);
    settle_companion(&mut app);

    // User programs appear above built-ins and strip control chars even at 38 inner cols
    let narrow = draw_text(&mut app, 80, 24);
    assert!(narrow.contains("EditMe"), "{narrow}");
    assert!(!narrow.contains('\x07'), "control chars must be stripped");

    // `i` on user program does NOT query package manager
    let before = fake.asked();
    press(&mut app, KeyCode::Char('i'));
    assert_eq!(fake.asked(), before);
    assert!(app.dialog.is_none());
    assert!(app.status.is_some());

    // `Enter` on EditMe queues Foreground RunJob with resolved full path and expanded args
    press(&mut app, KeyCode::Enter);
    assert!(
        app.has_pending_run(),
        "must be runnable by TUI and hdir-gui"
    );
    let job = app.pending_run.take().expect("user program RunJob");
    assert_eq!(job.mode, crate::assoc::RunMode::Foreground);
    assert_eq!(
        job.plan,
        crate::assoc::Plan::from(vec![
            std::ffi::OsString::from("/opt/tools/myedit"),
            std::ffi::OsString::from("--dir"),
            app.panels[0].cwd.as_os_str().to_os_string(),
            app.panels[0].cwd.join("report.txt").into_os_string(),
            std::ffi::OsString::from("report"),
        ])
    );

    // Move to WaitApp -> Enter queues RunMode::Wait
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    let wait_job = app.pending_run.take().expect("wait RunJob");
    assert_eq!(wait_job.mode, crate::assoc::RunMode::Wait);

    // Cursor on `..` refuses `{file}` / `{name}` with exact message
    app.panels[0].cursor = 0;
    assert_eq!(
        app.panels[0].entries[0].kind,
        crate::panel::EntryKind::Parent
    );
    press(&mut app, KeyCode::Up); // back to EditMe
    press(&mut app, KeyCode::Enter);
    assert!(app.pending_run.is_none());
    let dotdot_status = app.status.clone().unwrap_or_default();
    assert!(
        dotdot_status.contains("커서에 파일이나 폴더가 없어")
            || dotdot_status.contains("No file or folder at the cursor"),
        "{dotdot_status}"
    );

    // Duplicate names preserve cursor on the 2nd occurrence across `r` and config reload
    let dup_raw: toml::Value = toml::from_str(
        r#"
        [[programs]]
        name = "Same"
        program = "myedit"

        [[programs]]
        name = "Same"
        program = "mywait"
        wait = true
        "#,
    )
    .unwrap();
    let (dup_progs, _) = crate::companion::resolve_programs(dup_raw.get("programs"));
    app.settings.programs = dup_progs;
    app.sync_companion_settings();
    settle_companion(&mut app);
    app.companion.as_mut().unwrap().cursor = 1; // 2nd "Same" (mywait)
    press(&mut app, KeyCode::Char('r'));
    settle_companion(&mut app);
    assert_eq!(
        app.companion.as_ref().unwrap().cursor,
        1,
        "reload must keep cursor on 2nd duplicate-named item"
    );
    press(&mut app, KeyCode::Enter);
    let second_job = app.pending_run.take().expect("2nd Same RunJob");
    assert_eq!(
        second_job.plan,
        crate::assoc::Plan::from(vec![std::ffi::OsString::from("/opt/tools/mywait")])
    );

    // Config reload preserves cursor on 2nd "Same" even when a new item is inserted above
    let raw2: toml::Value = toml::from_str(
        r#"
        [[programs]]
        name = "NewFirst"
        program = "myedit"

        [[programs]]
        name = "Same"
        program = "myedit"

        [[programs]]
        name = "Same"
        program = "mywait"
        wait = true
        "#,
    )
    .unwrap();
    let (progs2, _) = crate::companion::resolve_programs(raw2.get("programs"));
    app.settings.programs = progs2;
    app.sync_companion_settings();
    settle_companion(&mut app);
    assert_eq!(
        app.companion.as_ref().unwrap().cursor,
        2,
        "cursor must follow 2nd Same after NewFirst is inserted above"
    );

    // Re-check right before execution: cursor changed, folder changed, and busy job all refuse
    let expected = app.panels[0].cwd.join("report.txt");
    let other_idx = app.panels[0]
        .entries
        .iter()
        .position(|e| e.name == "other.txt")
        .unwrap();
    app.panels[0].cursor = other_idx;
    app.companion_outcome(crate::companion_view::Outcome::Launch(
        crate::companion_view::PendingLaunch {
            label: "EditMe".into(),
            argv: vec![std::ffi::OsString::from("/opt/tools/myedit")],
            cwd: app.panels[0].cwd.clone(),
            mode: crate::assoc::RunMode::Foreground,
            expected_cursor: Some(expected),
        },
    ));
    assert!(app.pending_run.is_none(), "stale cursor must refuse launch");
    let status = app.status.clone().unwrap_or_default();
    assert!(
        status.contains("선택한 항목이 바뀌어") || status.contains("Selected item changed"),
        "{status}"
    );

    // Folder changed right before launch -> refused
    let other_dir = dir.path().join("sub_468");
    fs::create_dir_all(&other_dir).unwrap();
    app.companion_outcome(crate::companion_view::Outcome::Launch(
        crate::companion_view::PendingLaunch {
            label: "EditMe".into(),
            argv: vec![std::ffi::OsString::from("/opt/tools/myedit")],
            cwd: other_dir,
            mode: crate::assoc::RunMode::Foreground,
            expected_cursor: None,
        },
    ));
    assert!(app.pending_run.is_none(), "stale cwd must refuse launch");
    let status = app.status.clone().unwrap_or_default();
    assert!(
        status.contains("폴더가 바뀌어 열지 않음") || status.contains("Folder changed"),
        "{status}"
    );

    // Existing pending_run (busy) -> refused without overwriting
    app.pending_run = Some(second_job);
    app.companion_outcome(crate::companion_view::Outcome::Launch(
        crate::companion_view::PendingLaunch {
            label: "EditMe".into(),
            argv: vec![std::ffi::OsString::from("/opt/tools/myedit")],
            cwd: app.panels[0].cwd.clone(),
            mode: crate::assoc::RunMode::Foreground,
            expected_cursor: None,
        },
    ));
    assert_eq!(app.pending_run.as_ref().unwrap().label, "Same");
    app.pending_run = None;
}

#[test]
fn user_program_is_refused_in_archive_trash_search_list_and_remote_panel() {
    struct DummySsh;
    impl crate::session::Cmd for DummySsh {
        fn run(&self, _: &[std::ffi::OsString]) -> crate::session::CmdOutput {
            crate::session::CmdOutput {
                code: Some(1),
                stdout: Vec::new(),
                stderr: Vec::new(),
            }
        }
        fn run_interactive(&self, _: &[std::ffi::OsString]) -> crate::session::CmdOutput {
            crate::session::CmdOutput {
                code: Some(1),
                stdout: Vec::new(),
                stderr: Vec::new(),
            }
        }
    }

    let (t, mut app) = fixture();
    let raw: toml::Value = toml::from_str(
        r#"
        [[programs]]
        name = "MyTool"
        program = "mytool"
        "#,
    )
    .unwrap();
    app.settings.programs = crate::companion::resolve_programs(raw.get("programs")).0;
    let fake = Fake::brew(&[], &[]);
    fake.set_program("mytool", "/opt/tools/mytool");
    app.companion_local = Some(fake);

    // 1. Archive panel
    let zip_path = t.path().join("a.zip");
    fs::write(&zip_path, b"").unwrap();
    let arch = std::sync::Arc::new(crate::archive_io::ArchiveSession::new(
        zip_path,
        crate::archive::Kind::Zip,
    ));
    app.panels[0].location = Location::Archive(arch);
    app.panel_action(Action::CompanionTools);
    settle_companion(&mut app);
    press(&mut app, KeyCode::Enter);
    assert!(app.pending_run.is_none());
    assert!(
        app.status
            .as_deref()
            .is_some_and(|s| s.contains("압축") || s.contains("archive")),
        "{:?}",
        app.status
    );
    press(&mut app, KeyCode::Esc);

    // 2. Trash view
    app.panels[0].location = Location::Local;
    app.trash_views[0] = Some(crate::trash::TrashView::new(t.path().to_path_buf()));
    app.panel_action(Action::CompanionTools);
    settle_companion(&mut app);
    press(&mut app, KeyCode::Enter);
    assert!(app.pending_run.is_none());
    assert!(
        app.status
            .as_deref()
            .is_some_and(|s| s.contains("휴지통") || s.contains("trash")),
        "{:?}",
        app.status
    );
    press(&mut app, KeyCode::Esc);
    app.trash_views[0] = None;

    // 3. Search list panel
    app.panels[0].feed_list(
        std::sync::Arc::new(crate::feed::ListSession {
            id: 1,
            root: t.path().to_path_buf(),
            query: "f".into(),
            capped: false,
            back_focus: None,
        }),
        Vec::new(),
    );
    app.panel_action(Action::CompanionTools);
    settle_companion(&mut app);
    press(&mut app, KeyCode::Enter);
    assert!(app.pending_run.is_none());
    assert!(
        app.status
            .as_deref()
            .is_some_and(|s| s.contains("찾은 목록") || s.contains("search results")),
        "{:?}",
        app.status
    );
    press(&mut app, KeyCode::Esc);

    // 4. Remote panel
    let sess = std::sync::Arc::new(crate::session::RemoteSession::new(
        "srv".into(),
        crate::remote::SshTarget {
            host: "example".into(),
            port: None,
            control_path: PathBuf::new(),
        },
        crate::remote::RemoteOs::Linux,
        crate::remote::ScpMode::Sftp,
        std::sync::Arc::new(DummySsh),
    ));
    app.panels[0].location = Location::Remote(sess);
    assert!(
        app.why_not(Context::Panel, Action::CompanionTools)
            .is_some()
    );
    app.panel_action(Action::CompanionTools);
    assert!(app.companion.is_none());
}

#[cfg(unix)]
#[test]
fn background_user_program_runs_temp_script_and_logs_failures() {
    let (dir, mut app) = fixture();
    let tmp_file = dir.path().join("ran.tmp");
    let out_file = dir.path().join("ran.txt");
    let script = dir.path().join("bg-script.sh");
    crate::testutil::write_script(
        &script,
        &format!(
            "#!/bin/sh\nprintf '%s' \"$1\" > \"{}\" && mv \"{}\" \"{}\"\n",
            tmp_file.display(),
            tmp_file.display(),
            out_file.display()
        ),
    );
    let sample = dir.path().join("doc.md");
    fs::write(&sample, b"hi").unwrap();
    app.panels[0].reload();
    let idx = app.panels[0]
        .entries
        .iter()
        .position(|e| e.name == "doc.md")
        .unwrap();
    app.panels[0].cursor = idx;

    // Name containing `/` checks that background notice shows registered name ("a/b"), not "b" or "doc.md"
    let raw: toml::Value = toml::from_str(&format!(
        r#"
        [[programs]]
        name = "a/b"
        program = "{}"
        args = ["{{name}}"]
        background = true
        "#,
        script.display()
    ))
    .unwrap();
    let (progs, warnings) = crate::companion::resolve_programs(raw.get("programs"));
    assert!(warnings.is_empty(), "{warnings:?}");
    app.settings.programs = progs;

    let fake = Fake::brew(&[], &[]);
    fake.set_program(&script.to_string_lossy(), &script);
    app.companion_local = Some(fake);

    app.panel_action(Action::CompanionTools);
    settle_companion(&mut app);
    press(&mut app, KeyCode::Enter);
    assert!(
        app.pending_run.is_none(),
        "background must not queue pending_run"
    );

    let deadline = Instant::now() + Duration::from_secs(20);
    while (fs::read_to_string(&out_file).ok().as_deref() != Some("doc") || app.status.is_none())
        && Instant::now() < deadline
    {
        app.tick();
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(fs::read_to_string(&out_file).unwrap(), "doc");
    let status = app.status.clone().unwrap_or_default();
    assert!(
        status.contains("a/b"),
        "background notice must show registered program name, not file name: {status}"
    );

    // Failing background launch (non-existent binary) reports status AND records in failure log
    let missing_bin = dir.path().join("does-not-exist-bin");
    app.companion_outcome(crate::companion_view::Outcome::Launch(
        crate::companion_view::PendingLaunch {
            label: "MissingBg".into(),
            argv: vec![missing_bin.into_os_string()],
            cwd: app.panels[0].cwd.clone(),
            mode: crate::assoc::RunMode::Background,
            expected_cursor: None,
        },
    ));
    let deadline = Instant::now() + Duration::from_secs(20);
    while app.launch_failures.lock().unwrap().is_empty() && Instant::now() < deadline {
        app.tick();
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        !app.launch_failures.lock().unwrap().is_empty(),
        "failed background launch must be recorded in failure log"
    );
}

#[test]
fn why_not_blocks_remote_panel_and_refuses_launch_in_archive_and_trash() {
    struct DummySsh;
    impl crate::session::Cmd for DummySsh {
        fn run(&self, _: &[std::ffi::OsString]) -> crate::session::CmdOutput {
            crate::session::CmdOutput {
                code: Some(1),
                stdout: Vec::new(),
                stderr: Vec::new(),
            }
        }
        fn run_interactive(&self, _: &[std::ffi::OsString]) -> crate::session::CmdOutput {
            crate::session::CmdOutput {
                code: Some(1),
                stdout: Vec::new(),
                stderr: Vec::new(),
            }
        }
    }

    let (t, mut app) = fixture();
    let fake = Fake::brew(&[], &[]);
    fake.set_program("lazydocker", "/opt/homebrew/bin/lazydocker");
    app.companion_local = Some(fake);

    // Local panel: allowed
    assert_eq!(app.why_not(Context::Panel, Action::CompanionTools), None);

    // Archive panel: window opens, but launching lazydocker is refused with clear reason
    let zip_path = t.path().join("a.zip");
    fs::write(&zip_path, b"").unwrap();
    let arch = std::sync::Arc::new(crate::archive_io::ArchiveSession::new(
        zip_path,
        crate::archive::Kind::Zip,
    ));
    app.panels[0].location = Location::Archive(arch);
    app.panel_action(Action::CompanionTools);
    settle_companion(&mut app);
    assert_eq!(app.tool_window(), Some(Kind::Companion));
    press(&mut app, KeyCode::Down); // lazydocker
    press(&mut app, KeyCode::Enter);
    settle_companion(&mut app);
    assert!(app.pending_run.is_none());
    assert!(app.status.is_some());
    press(&mut app, KeyCode::Esc);

    // Remote panel: blocked via why_not
    let sess = std::sync::Arc::new(crate::session::RemoteSession::new(
        "srv".into(),
        crate::remote::SshTarget {
            host: "example".into(),
            port: None,
            control_path: PathBuf::new(),
        },
        crate::remote::RemoteOs::Linux,
        crate::remote::ScpMode::Sftp,
        std::sync::Arc::new(DummySsh),
    ));
    app.panels[0].location = Location::Remote(sess);
    assert!(
        app.why_not(Context::Panel, Action::CompanionTools)
            .is_some()
    );
    app.panel_action(Action::CompanionTools);
    assert!(app.companion.is_none());
}
