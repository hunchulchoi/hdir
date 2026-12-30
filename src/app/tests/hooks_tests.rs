//! HDIR-179: preview hooks

use super::*;
use crate::preview_hook::{HookRule, PreviewHooks};

/// Hooks `*.json` files with `sh <script> {file}`; the script text
/// is `body`, kept outside the listed folder. Returns the counter
/// file the stub appends a line to on every run.
fn with_hook(app: &mut App, body: &str) -> (TempDir, PathBuf) {
    let sd = tempfile::tempdir().unwrap();
    let counter = sd.path().join("runs");
    let script = sd.path().join("stub.sh");
    fs::write(
        &script,
        format!("echo run >> '{}'\n{body}", counter.display()),
    )
    .unwrap();
    let rule = HookRule {
        ext: Some(vec!["json".into()]),
        glob: None,
        cmd: Some(format!("sh '{}' {{file}}", script.display())),
        timeout_ms: Some(3000),
    };
    let (hooks, w) = PreviewHooks::from_rules(vec![rule]);
    assert!(w.is_empty(), "{w:?}");
    app.settings.preview = Arc::new(hooks);
    (sd, counter)
}

fn runs(counter: &Path) -> usize {
    fs::read_to_string(counter).map_or(0, |t| t.lines().count())
}

fn show(app: &mut App, name: &str) {
    cursor_to(app, name);
    app.tick();
    settle_preview(app);
}

#[test]
fn dev_preview_shows_the_hook_output_for_a_matching_local_file() {
    let (t, mut app) = dev_app();
    fs::write(t.path().join("한 글 'q'.json"), "{}").unwrap();
    app.active_panel_mut().reload();
    let (_sd, counter) = with_hook(&mut app, "printf '\\033[32mHOOKED\\033[0m %s\\n' \"$1\"\n");
    show(&mut app, "한 글 'q'.json");
    let Some(Preview::Styled { lines, .. }) = app.preview_shown() else {
        panic!("{:?}", app.preview_shown());
    };
    assert_eq!(lines[0].spans[0].content, "HOOKED");
    assert!(
        lines[0].spans[1].content.contains("한 글 'q'.json"),
        "the whole name arrived as one argument: {:?}",
        lines[0]
    );
    assert_eq!(runs(&counter), 1);
    let rows = draw_app(&mut app, 120, 30);
    assert!(rows.iter().any(|r| r.contains("HOOKED")), "{rows:?}");
}

#[test]
fn classic_quick_view_shows_the_hook_output_in_colour() {
    let (t, mut app) = fixture();
    app.preview_debounce = Duration::ZERO;
    fs::write(t.path().join("q.json"), "{}").unwrap();
    app.active_panel_mut().reload();
    let (_sd, _c) = with_hook(&mut app, "printf '\\033[31mQUICKHOOK\\033[0m\\n'\n");
    cursor_to(&mut app, "q.json");
    press_mods(&mut app, KeyCode::Char('q'), KeyModifiers::CONTROL);
    app.tick();
    settle_preview(&mut app);
    let mut term = Terminal::new(TestBackend::new(100, 20)).unwrap();
    term.draw(|f| app.draw(f)).unwrap();
    let buf = term.backend().buffer().clone();
    // the whole word: the random temp folder name may hold "QU"
    let word = |x: u16, y: u16| {
        "QUICKHOOK"
            .chars()
            .zip(x..)
            .all(|(c, x)| x < 100 && buf[(x, y)].symbol() == c.to_string())
    };
    let hit = (0..20u16)
        .flat_map(|y| (0..100u16).map(move |x| (x, y)))
        .find(|&(x, y)| word(x, y));
    let (x, y) = hit.expect("the hook text is on screen");
    assert!(x >= 50, "in the covered half");
    assert_eq!(buf[(x, y)].fg, ratatui::style::Color::Red);
}

/// HDIR-538: what a command prints in 24-bit colours is drawn in the nearest
/// of the 256 where the terminal has no more, also over the whole screen.
#[test]
fn rgb_of_a_hook_is_mapped_where_the_terminal_has_256_colours() {
    use ratatui::style::Color;
    let (t, mut app) = dev_app();
    fs::write(t.path().join("a.json"), "{}").unwrap();
    app.active_panel_mut().reload();
    let (_sd, _c) = with_hook(
        &mut app,
        "printf '\\033[38;2;250;128;10;48;2;3;60;90mRGBHOOK\\033[0m\\n'\n",
    );
    show(&mut app, "a.json");
    let rgb = (Color::Rgb(250, 128, 10), Color::Rgb(3, 60, 90));
    let near = (theme::to_256(rgb.0), theme::to_256(rgb.1));
    let colours = |app: &mut App| {
        let mut term = Terminal::new(TestBackend::new(120, 30)).unwrap();
        term.draw(|f| app.draw(f)).unwrap();
        let buf = term.backend().buffer().clone();
        let at = |x: u16, y| {
            "RGBHOOK"
                .chars()
                .zip(x..)
                .all(|(c, x)| x < 120 && buf[(x, y)].symbol() == c.to_string())
        };
        let (x, y) = (0..30)
            .flat_map(|y| (0..120).map(move |x| (x, y)))
            .find(|&(x, y)| at(x, y))
            .expect("the hook text is on screen");
        let any = buf
            .content
            .iter()
            .any(|c| matches!(c.fg, Color::Rgb(..)) || matches!(c.bg, Color::Rgb(..)));
        ((buf[(x, y)].fg, buf[(x, y)].bg), any)
    };
    for full in [false, true] {
        if full {
            app.panel_action(Action::PreviewFull);
        }
        app.settings.color = config::ColorMode::Truecolor;
        app.sync_truecolor();
        assert_eq!(colours(&mut app).0, rgb, "full {full}");
        app.settings.color = config::ColorMode::Color256;
        app.sync_truecolor();
        assert_eq!(colours(&mut app), (near, false), "full {full}");
    }
}

#[test]
fn a_file_no_rule_matches_keeps_the_built_in_preview() {
    let (t, mut app) = dev_app();
    fs::write(t.path().join("f.txt"), "plain\n").unwrap();
    app.active_panel_mut().reload();
    let (_sd, counter) = with_hook(&mut app, "echo x\n");
    show(&mut app, "f.txt");
    assert!(matches!(app.preview_shown(), Some(Preview::Text { .. })));
    assert_eq!(runs(&counter), 0);
}

#[test]
fn a_failing_hook_falls_back_to_the_built_in_preview_with_a_note() {
    let (t, mut app) = dev_app();
    fs::write(t.path().join("a.json"), "{\"k\": 1}\n").unwrap();
    app.active_panel_mut().reload();
    let (_sd, _c) = with_hook(&mut app, "exit 5\n");
    show(&mut app, "a.json");
    let Some(Preview::Text { lines, .. }) = app.preview_shown() else {
        panic!("{:?}", app.preview_shown());
    };
    assert!(
        lines[0].contains("sh") && lines[0].contains('5'),
        "{lines:?}"
    );
    assert_eq!(lines[1], "{\"k\": 1}");
}

#[test]
fn the_hook_result_is_cached_by_file_and_rule() {
    let (t, mut app) = dev_app();
    fs::write(t.path().join("a.json"), "{}").unwrap();
    fs::write(t.path().join("b.txt"), "x").unwrap();
    app.active_panel_mut().reload();
    let (_sd, counter) = with_hook(&mut app, "echo out\n");
    show(&mut app, "a.json");
    show(&mut app, "b.txt");
    show(&mut app, "a.json");
    assert!(matches!(app.preview_shown(), Some(Preview::Styled { .. })));
    assert_eq!(runs(&counter), 1, "the second visit came from the cache");
    // another rule (a changed config) is another entry
    let (_sd2, counter2) = with_hook(&mut app, "echo out2\n");
    show(&mut app, "b.txt");
    show(&mut app, "a.json");
    assert_eq!(runs(&counter2), 1);
}

#[test]
fn a_failed_hook_is_not_cached_so_the_next_visit_tries_again() {
    let (t, mut app) = dev_app();
    fs::write(t.path().join("a.json"), "{}").unwrap();
    fs::write(t.path().join("b.txt"), "x").unwrap();
    app.active_panel_mut().reload();
    let (sd, counter) = with_hook(&mut app, "exit 5\n");
    show(&mut app, "a.json");
    assert!(matches!(app.preview_shown(), Some(Preview::Text { .. })));
    assert_eq!(runs(&counter), 1);
    // the tool gets fixed (installed, load gone)
    fs::write(
        sd.path().join("stub.sh"),
        format!("echo run >> '{}'\necho FIXED\n", counter.display()),
    )
    .unwrap();
    show(&mut app, "b.txt");
    show(&mut app, "a.json");
    let Some(Preview::Styled { lines, .. }) = app.preview_shown() else {
        panic!("{:?}", app.preview_shown());
    };
    assert_eq!(lines[0].spans[0].content, "FIXED");
    assert_eq!(runs(&counter), 2);
}

#[test]
fn moving_on_kills_the_slow_hooks_so_plain_previews_do_not_wait_for_them() {
    let (t, mut app) = dev_app();
    for n in ["a", "b", "c"] {
        fs::write(t.path().join(format!("{n}.json")), "{}").unwrap();
    }
    fs::write(t.path().join("z.txt"), "plain\n").unwrap();
    app.active_panel_mut().reload();
    let (_sd, counter) = with_hook(&mut app, "sleep 5\n");
    // three slow hooks, each left behind by the cursor
    for (i, n) in ["a.json", "b.json", "c.json"].iter().enumerate() {
        cursor_to(&mut app, n);
        app.tick();
        let t0 = Instant::now();
        while runs(&counter) <= i {
            app.tick();
            assert!(t0.elapsed() < Duration::from_secs(30), "hook {n} never ran");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    let t0 = Instant::now();
    cursor_to(&mut app, "z.txt");
    app.tick();
    settle_preview(&mut app);
    assert!(
        t0.elapsed() < Duration::from_secs(2),
        "the plain preview waited for a hook: {:?}",
        t0.elapsed()
    );
    assert!(matches!(app.preview_shown(), Some(Preview::Text { .. })));
}

#[test]
fn read_ahead_never_runs_a_hook() {
    let (t, mut app) = dev_app();
    fs::write(t.path().join("a.txt"), "x").unwrap();
    fs::write(t.path().join("b.json"), "{}").unwrap();
    app.active_panel_mut().reload();
    app.preview.ahead_delay = Duration::ZERO;
    let (_sd, counter) = with_hook(&mut app, "echo out\n");
    show(&mut app, "a.txt");
    for _ in 0..50 {
        app.tick();
        std::thread::sleep(Duration::from_millis(4));
    }
    assert_eq!(
        runs(&counter),
        0,
        "b.json is next, but only shown files run"
    );
}

#[test]
fn a_remote_panel_never_runs_a_local_hook() {
    let (t, mut app) = dev_app();
    fs::write(t.path().join("a.json"), "{}").unwrap();
    app.active_panel_mut().reload();
    let (_sd, counter) = with_hook(&mut app, "echo out\n");
    cursor_to(&mut app, "a.json");
    let cmd = crate::testutil::FakeCmd::new(|_| crate::testutil::fail(1, "no"));
    app.panels[0].location = Location::Remote(crate::testutil::session(cmd));
    app.tick();
    settle_preview(&mut app);
    assert_eq!(runs(&counter), 0);
    assert!(!matches!(app.preview_shown(), Some(Preview::Styled { .. })));
}

#[test]
fn hooks_apply_to_plain_local_files_only() {
    let hooks = {
        let (h, _) = PreviewHooks::from_rules(vec![HookRule {
            ext: Some(vec!["json".into()]),
            glob: None,
            cmd: Some("cat {file}".into()),
            timeout_ms: None,
        }]);
        h
    };
    let local = PreviewTarget {
        path: PathBuf::from("/p/a.json"),
        session: None,
        archive: None,
        is_symlink: false,
    };
    assert!(hook_for(&hooks, &local, true).is_some());
    let remote = PreviewTarget {
        session: Some(crate::testutil::session(crate::testutil::FakeCmd::new(
            |_| crate::testutil::fail(1, ""),
        ))),
        ..local
    };
    assert!(hook_for(&hooks, &remote, true).is_none());
}

#[test]
fn a_folder_named_like_a_match_is_not_hooked() {
    let (t, mut app) = dev_app();
    fs::create_dir(t.path().join("dir.json")).unwrap();
    app.active_panel_mut().reload();
    let (_sd, counter) = with_hook(&mut app, "echo out\n");
    show(&mut app, "dir.json");
    assert_eq!(runs(&counter), 0);
    assert!(matches!(app.preview_shown(), Some(Preview::Dir { .. })));
}
