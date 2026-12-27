//! HDIR-441: comparing two `.env` files by variable, from the panels.

use super::*;
use crate::clipboard::{ClipEnv, ClipRunner, Encoding, OsCommand};
use crate::envfile::MASK;

#[derive(Default)]
struct Clip(Mutex<usize>);

impl ClipRunner for Clip {
    fn run(&self, _: &OsCommand, _: Vec<u8>) -> Result<(), String> {
        *self.0.lock().unwrap() += 1;
        Ok(())
    }
}

fn settle_env(app: &mut App) {
    let start = Instant::now();
    while app.env_compare.as_ref().is_some_and(|c| c.running()) {
        assert!(start.elapsed() < Duration::from_secs(30), "timed out");
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Two folders with these files, hidden files shown.
fn pair(left: &[(&str, &str)], right: &[(&str, &str)]) -> (TempDir, TempDir, App) {
    let (l, r) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    for (dir, files) in [(&l, left), (&r, right)] {
        for (name, body) in files {
            fs::write(dir.path().join(name), body).unwrap();
        }
    }
    let mut app = App::new(l.path().to_path_buf(), r.path().to_path_buf());
    for i in 0..2 {
        app.panels[i].show_hidden = true;
        app.reload_panel(i, None);
    }
    settle(&mut app);
    (l, r, app)
}

fn point(app: &mut App, left: &str, right: &str) {
    cursor_to(app, left);
    press(app, KeyCode::Tab);
    cursor_to(app, right);
    press(app, KeyCode::Tab);
}

fn ctrl_k(app: &mut App) {
    press_mods(app, KeyCode::Char('k'), KeyModifiers::CONTROL);
    settle_env(app);
}

const LEFT: &str = "PORT=hush_left\nA=hush_a\n";
const RIGHT: &str = "PORT=hush_right\n";

fn opened() -> (TempDir, TempDir, App) {
    let (l, r, mut app) = pair(&[(".env", LEFT)], &[(".env.example", RIGHT)]);
    point(&mut app, ".env", ".env.example");
    ctrl_k(&mut app);
    (l, r, app)
}

#[test]
fn two_env_files_open_by_variable_and_never_as_lines() {
    let (_l, _r, mut app) = opened();
    assert!(app.env_compare.is_some(), "{:?}", app.status);
    assert!(app.compare.is_none());
    let s = draw_text(&mut app, 80, 24);
    assert!(s.contains("PORT") && s.contains(MASK), "{s}");
    assert!(!s.contains("hush"), "{s}");
    press(&mut app, KeyCode::Char('q'));
    assert!(app.env_compare.is_none());
}

#[test]
fn a_marked_pair_with_odd_folder_names_opens_too() {
    // (no `"` in a name on Windows)
    let odd = if cfg!(windows) {
        "내 설정's x.env"
    } else {
        "내 설정's \"x\".env"
    };
    let (_l, _r, mut app) = pair(&[("a.env", LEFT), (odd, RIGHT)], &[]);
    for name in ["a.env", odd] {
        cursor_to(&mut app, name);
        press(&mut app, KeyCode::Char(' '));
    }
    ctrl_k(&mut app);
    let s = draw_text(&mut app, 100, 24);
    assert!(app.env_compare.is_some() && s.contains("PORT"), "{s}");
}

fn settle_lines(app: &mut App) {
    let start = Instant::now();
    while app.compare.as_ref().is_some_and(|c| c.running()) {
        assert!(start.elapsed() < Duration::from_secs(30), "timed out");
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn an_env_file_against_another_file_is_a_line_diff_with_its_values_masked() {
    let other = "PORT=plain_text\n";
    for mask in [true, false] {
        let (_l, _r, mut app) = pair(&[(".env", LEFT)], &[("a.txt", other)]);
        app.settings.mask_env = mask;
        point(&mut app, ".env", "a.txt");
        ctrl_k(&mut app);
        settle_lines(&mut app);
        assert!(app.compare.is_some() && app.env_compare.is_none());
        let s = draw_text(&mut app, 100, 24);
        assert!(s.contains("plain_text") && s.contains("PORT="), "{s}");
        assert_eq!(s.contains("hush"), !mask, "{s}");
        assert_eq!(s.contains(MASK), mask, "{s}");
        // the lines are still told apart
        assert!(s.contains("~1 PORT"), "{s}");
    }
}

#[cfg(unix)]
#[test]
fn a_link_to_an_env_file_is_masked_in_the_line_diff() {
    let (l, _r, mut app) = pair(&[(".env", LEFT)], &[("a.txt", "x\n")]);
    std::os::unix::fs::symlink(l.path().join(".env"), l.path().join("notes.txt")).unwrap();
    app.reload_panel(0, None);
    settle(&mut app);
    point(&mut app, "notes.txt", "a.txt");
    ctrl_k(&mut app);
    settle_lines(&mut app);
    let s = draw_text(&mut app, 100, 24);
    assert!(app.compare.is_some() && s.contains(MASK), "{s}");
    assert!(!s.contains("hush"), "{s}");
}

#[test]
fn a_folder_named_env_is_not_compared() {
    let (l, _r, mut app) = pair(&[], &[(".env", RIGHT)]);
    fs::create_dir(l.path().join(".env")).unwrap();
    app.reload_panel(0, None);
    settle(&mut app);
    point(&mut app, ".env", ".env");
    ctrl_k(&mut app);
    assert!(app.env_compare.is_none() && app.compare.is_none());
    assert!(
        app.status
            .as_deref()
            .is_some_and(|s| s.contains("일반 파일"))
    );
}

/// The view alone: what the worker says of a file the panels would not offer.
#[cfg(unix)]
fn refused(path: &std::path::Path) -> String {
    use crate::env_compare_view::{EnvCompareView, Source, render};
    let source = || Source {
        path: path.to_path_buf(),
        session: None,
    };
    let mut view = EnvCompareView::open(source(), source(), true);
    let start = Instant::now();
    while view.running() {
        assert!(start.elapsed() < Duration::from_secs(30), "the read hangs");
        view.poll();
        std::thread::sleep(Duration::from_millis(2));
    }
    let mut t = Terminal::new(TestBackend::new(100, 20)).unwrap();
    let theme = crate::theme::resolve("mdir", &[]).0;
    t.draw(|f| render(f, &mut view, &theme, None)).unwrap();
    t.backend().to_string()
}

#[cfg(unix)]
#[test]
fn a_pipe_or_an_unreadable_file_is_refused_without_waiting() {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let pipe = dir.path().join(".env");
    let c = std::ffi::CString::new(pipe.as_os_str().as_bytes()).unwrap();
    // SAFETY: a valid C string and a mode.
    assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
    let s = refused(&pipe);
    assert!(s.contains("일반 파일이 아님"), "{s}");
    // SAFETY: geteuid has no preconditions.
    if unsafe { libc::geteuid() } != 0 {
        let secret = dir.path().join("x.env");
        fs::write(&secret, LEFT).unwrap();
        fs::set_permissions(&secret, fs::Permissions::from_mode(0o000)).unwrap();
        let s = refused(&secret);
        assert!(s.contains("비교할 수 없음") && !s.contains("PORT"), "{s}");
    }
}

#[test]
fn mask_env_off_shows_the_values_from_the_start() {
    let (_l, _r, mut app) = pair(&[(".env", LEFT)], &[(".env", RIGHT)]);
    app.settings.mask_env = false;
    point(&mut app, ".env", ".env");
    ctrl_k(&mut app);
    let s = draw_text(&mut app, 100, 24);
    assert!(s.contains("hush_left") && s.contains("hush_right"), "{s}");
}

#[test]
fn reading_again_shows_the_loading_page_and_then_the_new_file() {
    let (l, _r, mut app) = pair(&[(".env", LEFT)], &[(".env", RIGHT)]);
    point(&mut app, ".env", ".env");
    ctrl_k(&mut app);
    fs::write(l.path().join(".env"), "NEWER=1\n").unwrap();
    press(&mut app, KeyCode::Char('r'));
    let s = draw_text(&mut app, 80, 24);
    assert!(s.contains("읽는 중") && !s.contains("PORT"), "{s}");
    settle_env(&mut app);
    let s = draw_text(&mut app, 80, 24);
    assert!(s.contains("NEWER"), "{s}");
}

#[test]
fn too_big_and_not_text_are_refused() {
    let big = "A=1\n".repeat(300_000);
    for (body, want) in [(big.as_str(), "1 MiB"), ("A=\0\n", "텍스트")] {
        let (_l, _r, mut app) = pair(&[(".env", body)], &[(".env", RIGHT)]);
        point(&mut app, ".env", ".env");
        ctrl_k(&mut app);
        let s = draw_text(&mut app, 100, 24);
        assert!(s.contains(want) && !s.contains("PORT"), "{s}");
    }
}

#[test]
fn no_value_reaches_the_status_the_logs_debug_or_the_clipboard() {
    let (_l, _r, mut app) = pair(&[(".env", LEFT)], &[(".env", RIGHT)]);
    let cfg = tempfile::tempdir().unwrap();
    app.configure(Some(cfg.path().to_path_buf()), None);
    let clip = Arc::new(Clip::default());
    app.clip_runner = clip.clone();
    app.clip_env = ClipEnv {
        ssh: false,
        tmux: false,
        os: Some(OsCommand {
            program: "fakeclip",
            args: &[],
            encoding: Encoding::Utf8,
            env: &[],
            unset: &[],
        }),
    };
    point(&mut app, ".env", ".env");
    ctrl_k(&mut app);
    for c in ['v', 'V', 'y', 'Y', 'c', 'r'] {
        press(&mut app, KeyCode::Char(c));
        settle_env(&mut app);
        assert!(!format!("{:?}", app.status).contains("hush"));
        assert!(!format!("{:?}", app.env_compare).contains("hush"));
    }
    press_mods(&mut app, KeyCode::Char('c'), KeyModifiers::ALT);
    assert!(!format!("{:?}", app.status).contains("hush"));
    assert!(!app.clip_busy.load(Ordering::SeqCst));
    assert_eq!(*clip.0.lock().unwrap(), 0, "nothing went to the clipboard");
    assert!(app.launch_failures.lock().unwrap().is_empty());
    for entry in fs::read_dir(cfg.path()).unwrap() {
        let bytes = fs::read(entry.unwrap().path()).unwrap_or_default();
        assert!(!String::from_utf8_lossy(&bytes).contains("hush"));
    }
}

#[test]
fn question_mark_opens_help_and_esc_returns() {
    let (_l, _r, mut app) = opened();
    press(&mut app, KeyCode::Char('?'));
    assert!(app.screen.is_some());
    press(&mut app, KeyCode::Esc);
    assert!(app.screen.is_none() && app.env_compare.is_some());
}

#[cfg(unix)]
mod on_a_server {
    use super::super::ssh_panels::{FakeSsh, env, out, script, wait_remote};
    use super::*;
    use crate::session::{Cmd, CmdOutput};
    use std::ffi::OsString;
    use std::sync::atomic::{AtomicBool, AtomicUsize};

    /// Holds the answer to the first read of a file until it is let go; that
    /// one says `OLD`, the later ones `NEW`.
    struct Held {
        inner: Arc<FakeSsh>,
        reads: AtomicUsize,
        go: AtomicBool,
        answered: AtomicBool,
    }

    impl Cmd for Held {
        fn run(&self, argv: &[OsString]) -> CmdOutput {
            let read = crate::testutil::strs(argv)
                .iter()
                .any(|a| a.contains("head -c"));
            if !read {
                return self.inner.run(argv);
            }
            let first = self.reads.fetch_add(1, Ordering::SeqCst) == 0;
            let start = Instant::now();
            while first && !self.go.load(Ordering::SeqCst) {
                assert!(start.elapsed() < Duration::from_secs(30), "never let go");
                std::thread::sleep(Duration::from_millis(1));
            }
            let body = if first { "OLD=1\n" } else { "NEW=1\n" };
            let answer = out(0, &format!("{}\n{body}", body.len()));
            if first {
                self.answered.store(true, Ordering::SeqCst);
            }
            answer
        }
        fn run_interactive(&self, argv: &[OsString]) -> CmdOutput {
            self.inner.run_interactive(argv)
        }
        fn run_pipe(
            &self,
            from: &[OsString],
            to: &[OsString],
            cancel: &AtomicBool,
        ) -> (CmdOutput, CmdOutput) {
            self.inner.run_pipe(from, to, cancel)
        }
    }

    fn remote_app() -> (TempDir, App) {
        remote_app_through(|_, _| {})
    }

    fn remote_app_through(wrap: impl FnOnce(&mut App, Arc<FakeSsh>)) -> (TempDir, App) {
        let (t, mut app, f) = env();
        fs::write(t.path().join(".env"), LEFT).unwrap();
        fs::write(t.path().join("a.txt"), "x").unwrap();
        script(&f, |a| {
            let cmd = crate::testutil::remote_cmd(a)?;
            if cmd.starts_with("cd -- ") && !cmd.contains("$PWD") {
                let recs: String = [".env", "a.txt"]
                    .iter()
                    .map(|n| format!("f\t5\t1700000000.0\t644\t\t{n}\0"))
                    .collect();
                return Some(out(0, &recs));
            }
            cmd.contains("head -c")
                .then(|| out(0, &format!("{}\n{RIGHT}", RIGHT.len())))
        });
        for panel in &mut app.panels {
            panel.show_hidden = true;
        }
        app.reload_panel(0, None);
        settle(&mut app);
        wrap(&mut app, f);
        app.connect_by_name(1, "prod", None);
        wait_remote(&mut app);
        (t, app)
    }

    #[test]
    fn a_file_on_a_server_is_compared_and_named_by_the_server() {
        let (_t, mut app) = remote_app();
        point(&mut app, ".env", ".env");
        assert_eq!(app.why_not(Context::Panel, Action::CompareFiles), None);
        ctrl_k(&mut app);
        assert!(app.env_compare.is_some(), "{:?}", app.status);
        let s = draw_text(&mut app, 100, 24);
        assert!(s.contains("prod:/srv/data/.env"), "{s}");
        assert!(s.contains("PORT") && !s.contains("hush"), "{s}");
    }

    #[test]
    fn other_files_on_a_server_are_refused_as_before() {
        let (_t, mut app) = remote_app();
        for (l, r) in [("a.txt", "a.txt"), (".env", "a.txt"), ("a.txt", ".env")] {
            point(&mut app, l, r);
            ctrl_k(&mut app);
            assert!(app.env_compare.is_none() && app.compare.is_none());
            let said = app.status.clone().unwrap_or_default();
            assert!(said.contains("원격 패널"), "{l} {r}: {said}");
        }
    }

    #[test]
    fn a_late_answer_is_not_shown_after_reading_again_or_opening_again() {
        for again in [false, true] {
            let mut held = None;
            let (_t, mut app) = remote_app_through(|app, inner| {
                let h = Arc::new(Held {
                    inner,
                    reads: AtomicUsize::new(0),
                    go: AtomicBool::new(false),
                    answered: AtomicBool::new(false),
                });
                app.cmd = h.clone();
                held = Some(h);
            });
            let held = held.unwrap();
            point(&mut app, ".env", ".env");
            press_mods(&mut app, KeyCode::Char('k'), KeyModifiers::CONTROL);
            let start = Instant::now();
            while held.reads.load(Ordering::SeqCst) == 0 {
                assert!(start.elapsed() < Duration::from_secs(30), "no read");
                std::thread::sleep(Duration::from_millis(1));
            }
            if again {
                press(&mut app, KeyCode::Esc);
                assert!(app.env_compare.is_none());
                ctrl_k(&mut app);
            } else {
                press(&mut app, KeyCode::Char('r'));
                settle_env(&mut app);
            }
            assert!(draw_text(&mut app, 100, 24).contains("NEW"));
            held.go.store(true, Ordering::SeqCst);
            while !held.answered.load(Ordering::SeqCst) {
                assert!(start.elapsed() < Duration::from_secs(30), "no answer");
                std::thread::sleep(Duration::from_millis(1));
            }
            for _ in 0..50 {
                app.tick();
                std::thread::sleep(Duration::from_millis(2));
            }
            let s = draw_text(&mut app, 100, 24);
            assert!(s.contains("NEW") && !s.contains("OLD"), "{s}");
        }
    }

    #[test]
    fn a_trash_view_is_told_before_the_server() {
        let (_t, mut app) = remote_app();
        app.trash = Arc::new(FakeTrash::new());
        app.active = 0;
        enter_trash(&mut app);
        assert!(app.trash_views[0].is_some(), "{:?}", app.status);
        // (Ctrl+K does nothing there: this is what a dimmed entry says)
        let said = app.compare_targets().err().unwrap_or_default();
        assert!(said.contains("일반 파일끼리만"), "{said}");
    }
}
