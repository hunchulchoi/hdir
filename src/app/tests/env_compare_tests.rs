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

pub(super) fn opened() -> (TempDir, TempDir, App) {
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

/// Part 2: one variable into the other file, after a question.
mod moving {
    use super::super::job_window::{advance, fake_mono};
    use super::*;
    use crate::env_run::{
        Added, ContentHash, EnvFileEntry, EnvRunner, EnvSnapshot, LocalEnvRunner, WriteError,
        Written,
    };
    use std::path::Path;
    use std::sync::mpsc;

    /// Two folders with one file each, the cursor on it, compared.
    fn two(left: (&str, &str), right: (&str, &str)) -> (TempDir, TempDir, App) {
        let (l, r, mut app) = pair(&[left], &[right]);
        point(&mut app, left.0, right.0);
        ctrl_k(&mut app);
        assert!(app.env_compare.is_some(), "{:?}", app.status);
        draw_text(&mut app, 80, 24);
        app.mono = fake_mono;
        (l, r, app)
    }

    fn read(dir: &TempDir, name: &str) -> String {
        String::from_utf8(fs::read(dir.path().join(name)).unwrap()).unwrap()
    }

    fn ch(app: &mut App, c: char) {
        press(app, KeyCode::Char(c));
    }

    fn done(app: &mut App) {
        let start = Instant::now();
        while app.env_writing() || app.env_compare.as_ref().is_some_and(|c| c.running()) {
            assert!(start.elapsed() < Duration::from_secs(30), "timed out");
            app.tick();
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn yes(app: &mut App) {
        advance(400);
        ch(app, 'y');
        done(app);
    }

    fn said(app: &App) -> String {
        app.status.clone().unwrap_or_default()
    }

    /// What the box says, on a screen wide enough that no line is cut.
    fn boxed(app: &mut App) -> String {
        assert!(app.dialog.is_some(), "no question: {:?}", app.status);
        draw_text(app, 200, 24)
    }

    fn refused(app: &mut App, c: char, want: &str) {
        ch(app, c);
        assert!(app.dialog.is_none(), "asked anyway: {want}");
        assert!(said(app).contains(want), "{want}: {:?}", app.status);
    }

    #[test]
    fn keys_that_come_in_a_burst_write_nothing() {
        let (_l, r, mut app) = two((".env", "A=2\n"), (".env", "A=1\n"));
        for c in ">yyxy".chars() {
            ch(&mut app, c);
        }
        assert!(app.dialog.is_some() && !app.env_writing());
        done(&mut app);
        assert_eq!(read(&r, ".env"), "A=1\n");
        yes(&mut app);
        assert_eq!(read(&r, ".env"), "A=2\n");
    }

    #[test]
    fn replace_to_the_right_asks_and_keeps_export_comment_and_line_ends() {
        let right = "X=1\r\nexport A=hush_old # keep\r\nZ=2\r\n";
        let (l, r, mut app) = two((".env", "A=hush_new # mine\nX=1\nZ=2\n"), (".env", right));
        ch(&mut app, '>');
        let s = boxed(&mut app);
        let [from, to] = [0, 1].map(|i| app.panels[i].cwd.join(".env"));
        for want in [
            "변수: A".to_string(),
            format!("원본: {}", crate::ui::tilde_path(&from)),
            format!("대상: {}", crate::ui::tilde_path(&to)),
            "지금 있는 값을 바꿈".into(),
        ] {
            assert!(s.contains(&want), "{want}:\n{s}");
        }
        assert!(!s.contains("hush") && !s.contains("마지막"), "{s}");
        assert_eq!(read(&r, ".env"), right, "asked first");
        yes(&mut app);
        assert!(app.dialog.is_none());
        assert_eq!(
            read(&r, ".env"),
            "X=1\r\nexport A=hush_new # keep\r\nZ=2\r\n"
        );
        assert_eq!(read(&l, ".env"), "A=hush_new # mine\nX=1\nZ=2\n");
        let status = said(&app);
        assert!(status.contains('A') && status.contains(".env"), "{status}");
        assert!(!status.contains("hush"), "{status}");
        // both are read again: the row is the same now, and it stays in view
        let s = draw_text(&mut app, 80, 24);
        assert!(
            s.lines().any(|l| l.contains("= 같음") && l.contains(" A ")),
            "{s}"
        );
        assert!(!s.contains("hush"), "{s}");
    }

    #[test]
    fn add_to_the_left_takes_the_line_with_the_targets_line_ends() {
        // the target has CRLF and no last line end
        let (l, r, mut app) = two(
            (".env", "X=1\r\nY=2"),
            (".env", "X=1\nexport NEW=\"a b\" # why\nY=2\n"),
        );
        ch(&mut app, '<');
        let s = boxed(&mut app);
        assert!(s.contains("맨 끝에 추가"), "{s}");
        yes(&mut app);
        assert_eq!(
            read(&l, ".env"),
            "X=1\r\nY=2\r\nexport NEW=\"a b\" # why\r\n"
        );
        assert_eq!(read(&r, ".env"), "X=1\nexport NEW=\"a b\" # why\nY=2\n");
    }

    #[test]
    fn the_cursor_stays_on_the_name_and_the_filter_and_the_mask_stay() {
        let (_l, r, mut app) = two(
            (".env", "K_ONE=hush1\nK_TWO=hush2\nOTHER=hush3\n"),
            (".env", "K_ONE=no1\nK_TWO=no2\n"),
        );
        ch(&mut app, '/');
        for c in "k_".chars() {
            ch(&mut app, c);
        }
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Down);
        ch(&mut app, 'V');
        ch(&mut app, '>');
        yes(&mut app);
        assert_eq!(read(&r, ".env"), "K_ONE=no1\nK_TWO=hush2\n");
        let s = draw_text(&mut app, 80, 24);
        assert!(s.contains("/k_") && !s.contains("OTHER"), "{s}");
        assert!(s.contains("K_TWO") && !s.contains("hush"), "{s}");
        // still on K_TWO: it is the same now, so nothing is to be moved
        refused(&mut app, '>', "이미 같음");
        ch(&mut app, 'a');
        ch(&mut app, 'a');
        let s = draw_text(&mut app, 80, 24);
        assert!(!s.contains("K_TWO"), "a hides it again:\n{s}");
    }

    #[test]
    fn nothing_but_y_writes() {
        let (_l, r, mut app) = two((".env", "A=hush_new\n"), (".env", "A=hush_old\n"));
        let answers: [&[KeyCode]; 6] = [
            &[KeyCode::Enter],
            &[KeyCode::Esc],
            &[KeyCode::Char('n')],
            &[KeyCode::Left, KeyCode::Enter],
            &[KeyCode::Tab, KeyCode::Enter],
            &[KeyCode::Char('x'), KeyCode::Char('>'), KeyCode::Enter],
        ];
        for keys in answers {
            ch(&mut app, '>');
            assert!(app.dialog.is_some(), "{keys:?} {:?}", app.status);
            for &k in keys {
                press(&mut app, k);
            }
            done(&mut app);
            assert!(app.dialog.is_none(), "{keys:?}");
            assert_eq!(read(&r, ".env"), "A=hush_old\n", "{keys:?}");
        }
        // unanswered, and a chord is no answer
        ch(&mut app, '>');
        press_mods(&mut app, KeyCode::Char('y'), KeyModifiers::CONTROL);
        app.tick();
        assert!(app.dialog.is_some());
        // a jamo where y would stand: the box for it, no answer
        ch(&mut app, 'ㅛ');
        assert!(app.hangul_notice.is_some());
        press(&mut app, KeyCode::Esc);
        assert!(app.dialog.is_some());
        assert_eq!(read(&r, ".env"), "A=hush_old\n");
    }

    #[test]
    fn a_target_changed_since_the_compare_is_not_written() {
        let (_l, r, mut app) = two((".env", "A=hush_new\n"), (".env", "A=hush_old\n"));
        fs::write(r.path().join(".env"), "A=hush_theirs\n").unwrap();
        ch(&mut app, '>');
        yes(&mut app);
        assert_eq!(read(&r, ".env"), "A=hush_theirs\n");
        let status = said(&app);
        assert!(status.contains("외부에서 파일이 바뀜") && status.contains("r로"));
        assert!(!status.contains("hush"), "{status}");
        // the usual failure box; once it is closed: r, then it works
        assert!(!app.fail_box.is_empty());
        app.fail_box.clear();
        ch(&mut app, 'r');
        done(&mut app);
        draw_text(&mut app, 80, 24);
        ch(&mut app, '>');
        yes(&mut app);
        assert_eq!(read(&r, ".env"), "A=hush_new\n");
    }

    #[test]
    fn a_template_gets_the_name_and_never_a_value() {
        let (_l, r, mut app) = two(
            (".env", "A=hush_a\nexport NEW=hush_new # hush_c\n"),
            (".env.example", "A=sample\n"),
        );
        // A differs and is there
        refused(&mut app, '>', "템플릿");
        press(&mut app, KeyCode::Down);
        ch(&mut app, '>');
        let s = boxed(&mut app);
        assert!(s.contains("KEY=") && !s.contains("hush"), "{s}");
        yes(&mut app);
        assert_eq!(read(&r, ".env.example"), "A=sample\nexport NEW=\n");
        assert!(!said(&app).contains("hush"));
    }

    #[cfg(unix)]
    #[test]
    fn a_link_to_a_template_is_a_template_too() {
        let (l, r, mut app) = pair(&[(".env", "NEW=hush\n")], &[(".env.example", "A=1\n")]);
        std::os::unix::fs::symlink(r.path().join(".env.example"), r.path().join(".env")).unwrap();
        app.reload_panel(1, None);
        settle(&mut app);
        point(&mut app, ".env", ".env");
        ctrl_k(&mut app);
        app.mono = fake_mono;
        draw_text(&mut app, 80, 24);
        ch(&mut app, '>');
        yes(&mut app);
        drop(l);
        assert_eq!(read(&r, ".env.example"), "A=1\nNEW=\n");
    }

    #[test]
    fn commented_and_twice_are_said_and_only_the_last_active_one_changes() {
        let (_l, r, mut app) = two((".env", "A=new\nB=b\n"), (".env", "A=1\nA=2\n# B=old\n"));
        ch(&mut app, '>');
        let s = boxed(&mut app);
        assert!(s.contains("대상에 2번 있음: 마지막 것만 바뀜"), "{s}");
        yes(&mut app);
        assert_eq!(read(&r, ".env"), "A=1\nA=new\n# B=old\n");
        draw_text(&mut app, 80, 24);
        press(&mut app, KeyCode::Home);
        ch(&mut app, '>');
        let s = boxed(&mut app);
        assert!(
            s.contains("주석 줄은 그대로") && s.contains("맨 끝에 추가"),
            "{s}"
        );
        yes(&mut app);
        assert_eq!(read(&r, ".env"), "A=1\nA=new\n# B=old\nB=b\n");
    }

    #[test]
    fn a_value_that_needs_quotes_reads_the_same_in_the_target() {
        use crate::envfile::{EnvDoc, LineKind};
        for source in [
            "A='a b'\n",
            "A='x # y'\n",
            "A='p$HOME'\n",
            "A=\"q'\\\"r\"\n",
            "A='한글 값 $(x)'\n",
        ] {
            let (_l, r, mut app) = two((".env", source), (".env", "A=plain\n"));
            ch(&mut app, '>');
            yes(&mut app);
            let value = |text: &str| match EnvDoc::parse(text).items.remove(0) {
                LineKind::Entry { value, .. } => value,
                _ => panic!("{text:?}"),
            };
            let written = read(&r, ".env");
            assert_eq!(value(&written), value(source), "{source:?} {written:?}");
            assert!(written.starts_with("A='") || written.starts_with("A=\""));
        }
    }

    #[test]
    fn what_cannot_be_moved_is_refused_before_asking() {
        // not there on the giving side, and the same already
        let (_l, _r, mut app) = two((".env", "A=1\n# C=1\n"), (".env", "B=1\nC=2\n"));
        refused(&mut app, '<', "주는 쪽에 값이 없음");
        ch(&mut app, 'a');
        press(&mut app, KeyCode::End);
        // (C is commented out on the left)
        refused(&mut app, '>', "주는 쪽에 값이 없음");
        let (_l, _r, mut app) = two((".env", "A=1\n"), (".env", "A=\"1\"\n"));
        refused(&mut app, '>', "이미 같음");
        // nothing under the cursor
        let (_l, _r, mut app) = two((".env", ""), (".env", ""));
        refused(&mut app, '>', "옮길 변수가 없음");
        // over several lines, in either file
        for (l, r) in [("A=\"1\n2\"\n", "A=3\n"), ("A=3\n", "A=\"1\n2\"\n")] {
            let (_l, right, mut app) = two((".env", l), (".env", r));
            refused(&mut app, '>', "여러 줄 값");
            assert_eq!(read(&right, ".env"), r);
        }
        // a new line would go into the open one at the end
        let (_l, _r, mut app) = two((".env", "A=3\n"), (".env", "B=\"open\n"));
        refused(&mut app, '>', "닫히지 않은");
        // while the files are read
        let (_l, _r, mut app) = two((".env", "A=1\n"), (".env", "A=2\n"));
        ch(&mut app, 'r');
        refused(&mut app, '>', "읽는 중");
    }

    #[cfg(unix)]
    fn root() -> bool {
        // SAFETY: geteuid has no preconditions.
        unsafe { libc::geteuid() == 0 }
    }

    #[cfg(unix)]
    #[test]
    fn a_read_only_folder_fails_with_a_message_and_a_log_entry_without_values() {
        use std::os::unix::fs::PermissionsExt;
        if root() {
            return;
        }
        let (_l, r, mut app) = two((".env", "A=hush_new\n"), (".env", "A=hush_old\n"));
        let cfg = tempfile::tempdir().unwrap();
        app.configure(Some(cfg.path().to_path_buf()), None);
        fs::set_permissions(r.path(), fs::Permissions::from_mode(0o500)).unwrap();
        ch(&mut app, '>');
        yes(&mut app);
        fs::set_permissions(r.path(), fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(read(&r, ".env"), "A=hush_old\n");
        assert_eq!(fs::read_dir(r.path()).unwrap().count(), 1, "no temp left");
        let status = said(&app);
        assert!(status.contains("저장 실패"), "{status}");
        assert!(!status.contains("hush"), "{status}");
        assert!(app.flush_failure_log(Duration::from_secs(30)));
        let log = fs::read_to_string(crate::failure_log::file(cfg.path())).unwrap();
        assert!(log.contains(".env"), "{log}");
        assert!(log.contains('A') && !log.contains("hush"), "{log}");
    }

    /// The writer replaces the file: its rights stay, read-only or not (as a
    /// save in the `.env` window).
    #[cfg(unix)]
    #[test]
    fn the_rights_of_the_target_stay() {
        use std::os::unix::fs::PermissionsExt;
        for mode in [0o400, 0o640] {
            let (_l, r, mut app) = two((".env", "A=new\n"), (".env", "A=old\n"));
            let file = r.path().join(".env");
            fs::set_permissions(&file, fs::Permissions::from_mode(mode)).unwrap();
            ch(&mut app, '>');
            yes(&mut app);
            assert_eq!(read(&r, ".env"), "A=new\n");
            let now = fs::metadata(&file).unwrap().permissions().mode() & 0o777;
            assert_eq!(now, mode);
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_link_as_target_writes_the_file_it_points_to() {
        let (_l, r, mut app) = pair(&[(".env", "A=new\n")], &[("real.env", "A=old\n")]);
        std::os::unix::fs::symlink(r.path().join("real.env"), r.path().join(".env")).unwrap();
        app.reload_panel(1, None);
        settle(&mut app);
        point(&mut app, ".env", ".env");
        ctrl_k(&mut app);
        app.mono = fake_mono;
        draw_text(&mut app, 80, 24);
        ch(&mut app, '>');
        yes(&mut app);
        assert_eq!(read(&r, "real.env"), "A=new\n");
        let link = fs::symlink_metadata(r.path().join(".env")).unwrap();
        assert!(link.file_type().is_symlink());
    }

    #[test]
    #[cfg(unix)]
    fn one_file_under_two_names_is_not_written_into_itself() {
        let (l, r, mut app) = pair(&[(".env", "A=new\n")], &[("other.env", "A=old\n")]);
        std::os::unix::fs::symlink(l.path().join(".env"), r.path().join(".env")).unwrap();
        app.reload_panel(1, None);
        settle(&mut app);
        point(&mut app, ".env", ".env");
        ctrl_k(&mut app);
        app.mono = fake_mono;
        draw_text(&mut app, 80, 24);
        refused(&mut app, '>', "같은 파일");
        refused(&mut app, '<', "같은 파일");
        assert_eq!(read(&l, ".env"), "A=new\n");
    }

    /// A write that waits until it is told to go.
    struct Gated(Mutex<mpsc::Receiver<()>>);

    impl EnvRunner for Gated {
        fn discover(&self, dir: &Path) -> Result<Vec<EnvFileEntry>, String> {
            LocalEnvRunner.discover(dir)
        }
        fn read(&self, path: &Path) -> Result<EnvSnapshot, String> {
            LocalEnvRunner.read(path)
        }
        fn write(
            &self,
            path: &Path,
            expected: Option<ContentHash>,
            bytes: &[u8],
        ) -> Result<Written, WriteError> {
            let go = self.0.lock().unwrap().recv_timeout(Duration::from_secs(30));
            go.expect("never let go");
            LocalEnvRunner.write(path, expected, bytes)
        }
        fn set_private(&self, path: &Path, expected: u32) -> Result<Option<u32>, String> {
            LocalEnvRunner.set_private(path, expected)
        }
        fn add_ignore_rule(&self, top: &Path, rel: &Path) -> Result<Added, String> {
            LocalEnvRunner.add_ignore_rule(top, rel)
        }
        fn disk(&self) -> &dyn crate::env_run::EnvDisk {
            &LocalEnvRunner
        }
    }

    fn gated(app: &mut App) -> mpsc::Sender<()> {
        let (go, gate) = mpsc::channel();
        app.env_local = Some(Arc::new(Gated(Mutex::new(gate))));
        go
    }

    #[test]
    fn keys_say_busy_while_it_writes_and_quitting_is_warned() {
        let (_l, r, mut app) = two((".env", "A=new\nB=new\n"), (".env", "A=old\nB=old\n"));
        let go = gated(&mut app);
        ch(&mut app, '>');
        advance(400);
        ch(&mut app, 'y');
        assert!(app.env_writing());
        assert!(said(&app).contains("저장 중"), "{:?}", app.status);
        for c in ['>', '<', 'r'] {
            app.status = None;
            refused(&mut app, c, "저장 중");
            assert!(app.env_compare.as_ref().is_some_and(|v| !v.running()));
        }
        assert!(app.cut_short_lines().iter().any(|l| l.contains(".env")));
        go.send(()).unwrap();
        done(&mut app);
        assert_eq!(read(&r, ".env"), "A=new\nB=old\n");
    }

    #[test]
    fn closing_during_the_write_lets_it_end_and_tells_the_status_line() {
        let (_l, r, mut app) = two((".env", "A=hush_new\n"), (".env", "A=hush_old\n"));
        let go = gated(&mut app);
        ch(&mut app, '>');
        advance(400);
        ch(&mut app, 'y');
        press(&mut app, KeyCode::Esc);
        assert!(app.env_compare.is_none() && app.env_writing());
        app.status = None;
        go.send(()).unwrap();
        done(&mut app);
        assert_eq!(read(&r, ".env"), "A=hush_new\n");
        let status = said(&app);
        assert!(status.contains('A') && status.contains(".env"), "{status}");
        assert!(!status.contains("hush"), "{status}");
    }

    #[test]
    fn no_value_in_the_box_the_status_the_logs_or_debug() {
        let (_l, _r, mut app) = two((".env", "A=hush_new\n"), (".env", "A=hush_old\n"));
        let cfg = tempfile::tempdir().unwrap();
        app.configure(Some(cfg.path().to_path_buf()), None);
        ch(&mut app, 'V');
        ch(&mut app, '>');
        let Some((dialog, action)) = &app.dialog else {
            panic!("{:?}", app.status);
        };
        assert!(!format!("{dialog:?}").contains("hush"));
        let PendingAction::EnvMove(change) = action else {
            panic!("another question");
        };
        assert!(!format!("{change:?}").contains("hush"));
        assert!(!format!("{:?}", app.env_compare).contains("hush"));
        yes(&mut app);
        assert!(!format!("{:?}", app.status).contains("hush"));
        assert!(app.launch_failures.lock().unwrap().is_empty());
        for entry in fs::read_dir(cfg.path()).unwrap() {
            let bytes = fs::read(entry.unwrap().path()).unwrap_or_default();
            assert!(!String::from_utf8_lossy(&bytes).contains("hush"));
        }
    }

    #[test]
    fn the_box_fits_80x24_and_40_columns_and_speaks_english() {
        use crate::i18n::{Lang, with_lang};
        let long = "A_VERY_LONG_NAME_OF_A_VARIABLE_THAT_GOES_ON_AND_ON_END";
        for (w, lang, keys) in [
            (80, Lang::Ko, "쓰기(y)"),
            (40, Lang::Ko, "쓰기(y)"),
            (80, Lang::En, "Write(y)"),
            (40, Lang::En, "Write(y)"),
        ] {
            with_lang(lang, || {
                let body = format!("{long}=1\n{long}=2\n");
                let (_l, _r, mut app) = two((".env", &format!("{long}=hush\n")), (".env", &body));
                ch(&mut app, '>');
                let s = draw_text(&mut app, w, 24);
                assert!(s.contains(keys), "{w}:\n{s}");
                // cut in the middle: both ends of the name, the end of a path
                assert!(s.contains("ON_END") && s.contains('…'), "{w}:\n{s}");
                assert!(s.contains(".env"), "{w}:\n{s}");
                assert!(!s.contains("hush"), "{s}");
                if lang == Lang::En {
                    assert!(s.contains("replaces the value"), "{w}:\n{s}");
                    assert!(s.contains("last one changes"), "{w}:\n{s}");
                }
            });
        }
    }

    #[test]
    fn help_and_the_hint_line_name_the_two_keys() {
        let (_l, _r, mut app) = two((".env", "A=1\n"), (".env", "A=2\n"));
        let s = draw_text(&mut app, 80, 24);
        assert!(s.contains("> < 옮기기") && s.contains("? 도움말"), "{s}");
        let section = format!("{:?}", crate::screen::env_compare_section().rows);
        assert!(section.contains("> / <"), "{section}");
        crate::i18n::with_lang(crate::i18n::Lang::En, || {
            let s = draw_text(&mut app, 80, 24);
            assert!(s.contains("> < copy") && s.contains("? help"), "{s}");
        });
    }

    #[cfg(unix)]
    mod server {
        use super::super::super::ssh_panels::{env, out, script, wait_remote};
        use super::*;

        #[test]
        fn a_server_gives_but_does_not_take_yet() {
            let (t, mut app, f) = env();
            fs::write(t.path().join(".env"), "A=hush_here\n").unwrap();
            script(&f, |a| {
                let cmd = crate::testutil::remote_cmd(a)?;
                if cmd.starts_with("cd -- ") && !cmd.contains("$PWD") {
                    return Some(out(0, "f\t5\t1700000000.0\t644\t\t.env\0"));
                }
                let body = "A=hush_there\n";
                cmd.contains("head -c")
                    .then(|| out(0, &format!("{}\n{body}", body.len())))
            });
            for panel in &mut app.panels {
                panel.show_hidden = true;
            }
            app.reload_panel(0, None);
            settle(&mut app);
            app.connect_by_name(1, "prod", None);
            wait_remote(&mut app);
            point(&mut app, ".env", ".env");
            ctrl_k(&mut app);
            app.mono = fake_mono;
            draw_text(&mut app, 80, 24);
            refused(&mut app, '>', "서버의 파일에는 아직 쓰지 못함");
            ch(&mut app, '<');
            let s = boxed(&mut app);
            assert!(s.contains("prod:/srv/data/.env"), "{s}");
            yes(&mut app);
            assert_eq!(
                fs::read_to_string(t.path().join(".env")).unwrap(),
                "A=hush_there\n"
            );
        }
    }
}
