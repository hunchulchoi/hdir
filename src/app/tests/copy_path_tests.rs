use super::*;
use crate::clipboard::{ClipEnv, ClipRunner, Encoding, OsCommand};

#[derive(Default)]
struct FakeRunner {
    calls: Mutex<Vec<(String, Vec<u8>)>>,
    fail: bool,
}
impl ClipRunner for FakeRunner {
    fn run(&self, cmd: &OsCommand, stdin: Vec<u8>) -> Result<(), String> {
        self.calls
            .lock()
            .unwrap()
            .push((cmd.program.to_string(), stdin));
        if self.fail {
            Err("boom".into())
        } else {
            Ok(())
        }
    }
}

fn env(ssh: bool, os: bool, toml: &str) -> (TempDir, TempDir, App, Arc<FakeRunner>) {
    let (t, mut app) = fixture();
    let cfg = config_with(toml);
    app.configure(Some(cfg.path().to_path_buf()), Some("truecolor"));
    app.clip_env = ClipEnv {
        ssh,
        os: os
            .then_some(OsCommand {
                program: "fakeclip",
                args: &[],
                encoding: Encoding::Utf8,
                env: &[],
                unset: &[],
            })
            .into_iter()
            .collect(),
        ..Default::default()
    };
    let fake = Arc::new(FakeRunner::default());
    app.clip_runner = fake.clone();
    (t, cfg, app, fake)
}

fn alt_c(app: &mut App) {
    app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::ALT));
}

fn wait_calls(f: &FakeRunner) -> Vec<(String, Vec<u8>)> {
    let start = Instant::now();
    loop {
        let c = f.calls.lock().unwrap().clone();
        if !c.is_empty() || start.elapsed() > Duration::from_secs(30) {
            return c;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Blocks in `run` until told to go on.
struct SlowRunner {
    calls: Mutex<usize>,
    go: Mutex<Receiver<()>>,
}
impl ClipRunner for SlowRunner {
    fn run(&self, _: &OsCommand, _: Vec<u8>) -> Result<(), String> {
        *self.calls.lock().unwrap() += 1;
        let _ = self.go.lock().unwrap().recv();
        Ok(())
    }
}

#[test]
fn a_second_copy_waits_for_the_running_command() {
    let (_t, _c, mut app, _f) = env(false, true, "");
    let (go, rx) = mpsc::channel();
    let slow = Arc::new(SlowRunner {
        calls: Mutex::new(0),
        go: Mutex::new(rx),
    });
    app.clip_runner = slow.clone();
    cursor_to(&mut app, "f.txt");
    alt_c(&mut app);
    let start = Instant::now();
    while *slow.calls.lock().unwrap() == 0 {
        assert!(start.elapsed() < Duration::from_secs(30));
        std::thread::sleep(Duration::from_millis(2));
    }
    // held down: no second process while the first still runs
    alt_c(&mut app);
    alt_c(&mut app);
    assert!(
        app.status.as_deref().unwrap().contains("진행 중"),
        "{:?}",
        app.status
    );
    go.send(()).unwrap();
    let start = Instant::now();
    while app.clip_busy.load(Ordering::SeqCst) {
        assert!(start.elapsed() < Duration::from_secs(30));
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(*slow.calls.lock().unwrap(), 1);
    // free again
    alt_c(&mut app);
    go.send(()).unwrap();
    let start = Instant::now();
    while *slow.calls.lock().unwrap() < 2 {
        assert!(start.elapsed() < Duration::from_secs(30));
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn inside_an_archive_there_is_no_real_path_to_copy() {
    assert_eq!(
        archive_block(Action::CopyPath, true, false),
        Some(ArchiveBlock::Unsupported)
    );
    assert_eq!(archive_block(Action::CopyPath, false, true), None);
}

fn osc_text(bytes: &[u8]) -> String {
    let s = String::from_utf8(bytes.to_vec()).unwrap();
    let b = s
        .strip_prefix("\x1b]52;c;")
        .unwrap()
        .strip_suffix('\x07')
        .unwrap();
    b.to_string()
}

#[test]
fn the_cursor_entry_goes_to_the_os_command_through_a_worker() {
    let (_t, _c, mut app, fake) = env(false, true, "");
    cursor_to(&mut app, "f.txt");
    alt_c(&mut app);
    let want = format!("{}", app.active_panel().cwd.join("f.txt").display());
    let calls = wait_calls(&fake);
    assert_eq!(calls, vec![("fakeclip".to_string(), want.into_bytes())]);
    assert!(app.take_osc52().is_none());
    assert!(
        app.status.as_deref().unwrap().contains('1'),
        "{:?}",
        app.status
    );
}

#[test]
fn selected_entries_are_joined_by_newlines_and_win_over_the_cursor() {
    let (_t, _c, mut app, fake) = env(false, true, "");
    cursor_to(&mut app, "adir");
    press(&mut app, KeyCode::Char(' '));
    cursor_to(&mut app, "f.txt");
    press(&mut app, KeyCode::Char(' '));
    cursor_to(&mut app, "bdir");
    app.handle_key(KeyEvent::new(KeyCode::Insert, KeyModifiers::CONTROL));
    let calls = wait_calls(&fake);
    let r = app.active_panel().cwd.clone();
    let want = format!(
        "{}\n{}",
        r.join("adir").display(),
        r.join("f.txt").display()
    );
    assert_eq!(calls[0].1, want.into_bytes());
    assert!(
        app.status.as_deref().unwrap().contains('2'),
        "{:?}",
        app.status
    );
}

/// An old Windows console shows `·` as `|` (HDIR-378), in every frame;
/// the copy has the real name.
#[test]
fn a_name_shown_with_plain_symbols_is_copied_as_it_is() {
    let (t, _c, mut app, _fake) = env(true, true, "");
    fs::write(t.path().join("a·b.txt"), "").unwrap();
    app.active_panel_mut().reload();
    cursor_to(&mut app, "a·b.txt");
    let backend = ratatui::backend::TestBackend::new(100, 24);
    let mut terminal = ratatui::Terminal::new(backend).unwrap();
    // the second one is drawn anew, as after an editor
    for _ in 0..2 {
        terminal
            .draw(|f| {
                let wide = crate::console_symbols::PLAIN;
                crate::console_symbols::draw(&mut app, f, &wide);
            })
            .unwrap();
        let shown: String = (terminal.backend().buffer().content.iter())
            .map(|c| c.symbol())
            .collect();
        assert!(shown.contains("a|b") && !shown.contains('·'), "{shown}");
        terminal.clear().unwrap();
    }
    alt_c(&mut app);
    let bytes = app.take_osc52().expect("queued");
    let real = app.active_panel().cwd.join("a·b.txt");
    let want = crate::clipboard::base64(real.display().to_string().as_bytes());
    assert_eq!(osc_text(&bytes), want);
}

#[test]
fn the_parent_entry_alone_copies_nothing() {
    let (_t, _c, mut app, fake) = env(false, true, "");
    app.active_panel_mut().cursor = 0;
    app.status = None;
    alt_c(&mut app);
    std::thread::sleep(Duration::from_millis(50));
    assert!(fake.calls.lock().unwrap().is_empty());
    assert!(app.take_osc52().is_none());
    let said = app.status.unwrap_or_default();
    assert!(said.starts_with("고른 항목이 없음"), "{said}");
}

#[test]
fn over_ssh_the_bytes_are_queued_for_the_main_loop_not_run() {
    let (_t, _c, mut app, fake) = env(true, true, "");
    cursor_to(&mut app, "f.txt");
    alt_c(&mut app);
    let bytes = app.take_osc52().expect("queued");
    let want = crate::clipboard::base64(
        app.active_panel()
            .cwd
            .join("f.txt")
            .display()
            .to_string()
            .as_bytes(),
    );
    assert_eq!(osc_text(&bytes), want);
    assert!(app.take_osc52().is_none(), "taken once");
    std::thread::sleep(Duration::from_millis(30));
    assert!(fake.calls.lock().unwrap().is_empty());
    assert!(
        app.status.as_deref().unwrap().contains("OSC 52"),
        "{:?}",
        app.status
    );
}

#[test]
fn the_clipboard_setting_picks_the_method() {
    let (_t, _c, mut app, fake) = env(false, true, "clipboard = \"osc52\"\n");
    cursor_to(&mut app, "f.txt");
    alt_c(&mut app);
    assert!(app.take_osc52().is_some());
    assert!(fake.calls.lock().unwrap().is_empty());

    let (_t, _c, mut app, fake) = env(true, true, "clipboard = \"off\"\n");
    cursor_to(&mut app, "f.txt");
    alt_c(&mut app);
    assert!(app.take_osc52().is_none());
    assert_eq!(wait_calls(&fake).len(), 1);
}

#[test]
fn off_without_an_os_command_says_so_and_copies_nothing() {
    let (_t, _c, mut app, fake) = env(false, false, "clipboard = \"off\"\n");
    cursor_to(&mut app, "f.txt");
    alt_c(&mut app);
    assert!(app.take_osc52().is_none());
    std::thread::sleep(Duration::from_millis(30));
    assert!(fake.calls.lock().unwrap().is_empty());
    assert!(
        app.status.as_deref().unwrap().contains("클립보드"),
        "{:?}",
        app.status
    );
}

#[test]
fn a_failing_command_is_reported_on_the_status_line() {
    let (_t, _c, mut app, _f) = env(false, true, "");
    let fake = Arc::new(FakeRunner {
        fail: true,
        ..Default::default()
    });
    app.clip_runner = fake.clone();
    cursor_to(&mut app, "f.txt");
    alt_c(&mut app);
    wait_calls(&fake);
    let start = Instant::now();
    while !app.status.as_deref().is_some_and(|s| s.contains("boom")) {
        app.tick();
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "{:?}",
            app.status
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// GNOME gives `wl-copy` no focus, and it waits for that for good.
struct NoAnswer {
    from: Vec<&'static str>,
    calls: Mutex<Vec<&'static str>>,
}

impl ClipRunner for NoAnswer {
    fn run(&self, cmd: &OsCommand, _: Vec<u8>) -> Result<(), String> {
        self.calls.lock().unwrap().push(cmd.program);
        match self.from.contains(&cmd.program) {
            true => Err(format!("{}: timeout", cmd.program)),
            false => Ok(()),
        }
    }
}

/// A Linux desktop with `tools`, of which `from` do not answer.
fn desktop(
    tools: &[&str],
    from: &[&'static str],
    toml: &str,
) -> (TempDir, TempDir, App, Arc<NoAnswer>) {
    use crate::clipboard::{Platform, misses_xclip, os_commands};
    let (t, c, mut app, _) = env(false, false, toml);
    app.clip_env.os = os_commands(Platform::Linux, true, true, |p| tools.contains(&p));
    app.clip_env.misses_xclip = misses_xclip(&app.clip_env.os, true);
    let runner = Arc::new(NoAnswer {
        from: from.to_vec(),
        calls: Mutex::default(),
    });
    app.clip_runner = runner.clone();
    cursor_to(&mut app, "f.txt");
    (t, c, app, runner)
}

fn until_copied(app: &mut App) {
    let start = Instant::now();
    while app.clip_busy.load(Ordering::SeqCst) {
        assert!(start.elapsed() < Duration::from_secs(30));
        std::thread::sleep(Duration::from_millis(2));
    }
    app.tick();
}

#[test]
fn xclip_copies_where_wl_copy_does_not_answer() {
    let (_t, _c, mut app, runner) = desktop(&["wl-copy", "xclip"], &["wl-copy"], "");
    for asked in [&["wl-copy", "xclip"][..], &["xclip"]] {
        alt_c(&mut app);
        until_copied(&mut app);
        assert_eq!(std::mem::take(&mut *runner.calls.lock().unwrap()), asked);
        let said = app.status.clone().unwrap();
        assert!(!said.contains("실패"), "{said}");
        assert!(app.take_osc52().is_none());
    }
    // the way through a worker (a relative path) as well
    app.copy_paths_as(
        crate::clipboard::PathFormat::Relative,
        crate::clipboard::JoinSep::Newline,
    );
    assert!(says(&app).contains("복사 중"), "{}", says(&app));
    until_copied(&mut app);
    assert_eq!(*runner.calls.lock().unwrap(), ["xclip"]);
    assert_eq!(says(&app), "1개 경로 복사");
}

fn says(app: &App) -> &str {
    app.status.as_deref().unwrap_or_default()
}

/// The window has no terminal to send it to: what went wrong stays on the
/// status line.
#[test]
fn a_failure_in_the_window_is_not_sent_to_a_terminal() {
    let (_t, _c, mut app, _) = desktop(&["wl-copy"], &["wl-copy"], "");
    app.show_in_window();
    alt_c(&mut app);
    until_copied(&mut app);
    assert!(app.take_osc52().is_none());
    let said = says(&app);
    assert!(said.contains("wl-copy: timeout"), "{said}");
    assert!(!said.contains("OSC 52"), "{said}");
}

#[test]
fn with_no_program_that_answers_the_terminal_gets_it_and_the_user_is_told_what_helps() {
    let (_t, _c, mut app, _) = desktop(&["wl-copy"], &["wl-copy"], "");
    alt_c(&mut app);
    until_copied(&mut app);
    let said = app.status.clone().unwrap();
    for text in ["wl-copy: timeout", "apt/dnf install xclip", "OSC 52"] {
        assert!(said.contains(text), "{said}");
    }
    assert!(app.take_osc52().is_some());
    // both are there: it is not told to install what is
    let all = ["wl-copy", "xclip"];
    let (_t, _c, mut app, _) = desktop(&all, &all, "");
    alt_c(&mut app);
    until_copied(&mut app);
    let said = app.status.clone().unwrap();
    assert!(
        !said.contains("install") && said.contains("OSC 52"),
        "{said}"
    );
    // `off`: only programs
    let off = "clipboard = \"off\"\n";
    let (_t, _c, mut app, _) = desktop(&["wl-copy"], &["wl-copy"], off);
    alt_c(&mut app);
    until_copied(&mut app);
    let said = app.status.clone().unwrap();
    assert!(
        said.contains("install xclip") && !said.contains("OSC 52"),
        "{said}"
    );
    assert!(app.take_osc52().is_none());
}

#[test]
fn names_with_control_characters_refuse_the_whole_copy() {
    #[cfg(unix)]
    {
        let (t, _c, mut app, fake) = env(false, true, "");
        fs::write(t.path().join("a\nb"), "x").unwrap();
        app.active_panel_mut().reload();
        cursor_to(&mut app, "adir");
        press(&mut app, KeyCode::Char(' '));
        cursor_to(&mut app, "a\nb");
        press(&mut app, KeyCode::Char(' '));
        alt_c(&mut app);
        std::thread::sleep(Duration::from_millis(30));
        assert!(fake.calls.lock().unwrap().is_empty());
        assert!(app.take_osc52().is_none());
        assert!(
            app.status.as_deref().unwrap().contains("제어"),
            "{:?}",
            app.status
        );
    }
}

#[test]
fn too_much_text_for_osc52_is_refused_not_cut() {
    let (t, _c, mut app, _f) = env(true, false, "");
    let long = "x".repeat(200);
    for i in 0..300 {
        fs::write(t.path().join(format!("{long}{i:04}")), "").unwrap();
    }
    app.active_panel_mut().reload();
    for e in app.active_panel().entries.clone() {
        if e.kind != EntryKind::Parent {
            app.active_panel_mut().selected.insert(e.os_name.clone());
        }
    }
    app.status = None;
    alt_c(&mut app);
    assert!(app.take_osc52().is_none());
    assert!(
        app.status.as_deref().unwrap().contains("너무"),
        "{:?}",
        app.status
    );
}

#[test]
fn a_remote_panel_copies_the_remote_path_string() {
    let (_t, _c, mut app, _f) = env(true, false, "");
    let sess = crate::testutil::session(crate::testutil::FakeCmd::new(|_| crate::testutil::ok("")));
    app.panels[0].location = Location::Remote(sess);
    app.panels[0].cwd = PathBuf::from("/srv/한 글");
    app.panels[0].entries = vec![crate::panel::Entry {
        name: "it's.txt".into(),
        os_name: "it's.txt".into(),
        kind: EntryKind::File,
        size: 0,
        modified: None,
        mode: 0,
        hidden: false,
        extra: Default::default(),
    }];
    app.panels[0].cursor = 0;
    alt_c(&mut app);
    let bytes = app.take_osc52().expect("queued");
    assert_eq!(
        osc_text(&bytes),
        crate::clipboard::base64("/srv/한 글/it's.txt".as_bytes())
    );
}

#[test]
fn copy_path_menu_local_copies_relative_name_and_space_sep() {
    let (t, _c, mut app, _f) = env(true, false, "");
    fs::create_dir(t.path().join(".git")).unwrap();
    let sub = t.path().join("src");
    fs::create_dir(&sub).unwrap();
    fs::write(sub.join("a.rs"), "1").unwrap();
    fs::write(sub.join("b.rs"), "2").unwrap();
    app.panels[0].cwd = sub;
    app.panels[0].reload();
    app.panels[0].selected.insert("a.rs".into());
    app.panels[0].selected.insert("b.rs".into());

    // Alt+W opens the menu with 6 local options
    app.panel_action(Action::CopyPathMenu);
    let menu = app.menu.as_ref().expect("copy path menu open");
    assert_eq!(menu.menu.items.len(), 6);

    // Option 3: Relative path (space)
    let (fmt, sep) = match &menu.kind {
        MenuKind::CopyPath(v) => v[3],
        other => panic!("unexpected menu kind: {other:?}"),
    };
    assert_eq!(
        (fmt, sep),
        (
            crate::clipboard::PathFormat::Relative,
            crate::clipboard::JoinSep::Space
        )
    );
    app.menu = None;
    app.copy_paths_as(fmt, sep);
    let start = std::time::Instant::now();
    let got = loop {
        app.tick_spawn();
        if let Some(bytes) = app.take_osc52() {
            break bytes;
        }
        assert!(start.elapsed().as_secs() < 30, "osc52 worker timed out");
        std::thread::sleep(std::time::Duration::from_millis(5));
    };
    let want = format!(
        "{} {}",
        Path::new("src").join("a.rs").to_string_lossy(),
        Path::new("src").join("b.rs").to_string_lossy()
    );
    assert_eq!(osc_text(&got), crate::clipboard::base64(want.as_bytes()));

    // Name only (newline)
    app.copy_paths_as(
        crate::clipboard::PathFormat::Name,
        crate::clipboard::JoinSep::Newline,
    );
    let got = app.take_osc52().expect("osc52 queued");
    assert_eq!(osc_text(&got), crate::clipboard::base64(b"a.rs\nb.rs"));
    assert!(app.status.as_deref().is_some_and(|s| s.contains("2")));
}

#[test]
fn copy_path_menu_remote_adds_host_prefix_options() {
    let (_t, _c, mut app, _f) = env(true, false, "");
    let sess = crate::testutil::session(crate::testutil::FakeCmd::new(|_| crate::testutil::ok("")));
    let host = sess.name.clone();
    app.panels[0].location = Location::Remote(sess);
    app.panels[0].cwd = PathBuf::from("/srv/app");
    app.panels[0].entries = vec![crate::panel::Entry {
        name: "a.log".into(),
        os_name: "a.log".into(),
        kind: EntryKind::File,
        size: 0,
        modified: None,
        mode: 0,
        hidden: false,
        extra: Default::default(),
    }];
    app.panels[0].cursor = 0;

    app.panel_action(Action::CopyPathMenu);
    let menu = app.menu.as_ref().expect("copy path menu open");
    assert_eq!(menu.menu.items.len(), 8);

    // Option 6: Remote host:/path (newline)
    let (fmt, sep) = match &menu.kind {
        MenuKind::CopyPath(v) => v[6],
        other => panic!("unexpected menu kind: {other:?}"),
    };
    app.menu = None;
    app.copy_paths_as(fmt, sep);
    let got = app.take_osc52().expect("osc52 queued");
    let want = format!("{host}:/srv/app/a.log");
    assert_eq!(osc_text(&got), crate::clipboard::base64(want.as_bytes()));
}

#[cfg(windows)]
#[test]
fn windows_alias_name_is_refused_for_copy_path_and_menu() {
    let (_t, _c, mut app, _f) = env(true, false, "");
    app.panels[0].entries = vec![crate::panel::Entry {
        name: "foo.".into(),
        os_name: "foo.".into(),
        kind: EntryKind::File,
        size: 0,
        modified: None,
        mode: 0,
        hidden: false,
        extra: Default::default(),
    }];
    app.panels[0].cursor = 0;
    alt_c(&mut app);
    assert!(app.take_osc52().is_none());
    assert!(app.status.as_deref().is_some_and(|s| s.contains("Windows")));
    app.copy_paths_as(
        crate::clipboard::PathFormat::Name,
        crate::clipboard::JoinSep::Newline,
    );
    assert!(app.take_osc52().is_none());
    assert!(app.status.as_deref().is_some_and(|s| s.contains("Windows")));
}
