//! The packages window in the app (HDIR-340): the ways in, the panel's host,
//! the copy and the menu. No package manager is run: a test build starts with
//! one that reaches nothing, and these tests put fakes in its place.

use super::*;
use crate::i18n::{Lang, with_lang};
use crate::packages_run::fake::Fake as FakeBrew;
use crate::testutil::FakeStreamCmd;

fn wait_for(app: &mut App, what: &str, ok: impl Fn(&App) -> bool) {
    let start = Instant::now();
    while !ok(app) {
        assert!(start.elapsed() < Duration::from_secs(30), "{what}");
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn read(app: &mut App) {
    wait_for(app, "the list", |a| {
        a.packages.as_ref().is_some_and(|p| !p.loading())
    });
}

fn env() -> (Arc<FakeBrew>, TempDir, App) {
    let fake = FakeBrew::brew(&[("wget", "1.0"), ("zsh", "5.9")], &[("zsh", "6.0")]);
    let (t, mut app, _f) = fixture_trash();
    app.packages_local = Some(fake.clone());
    (fake, t, app)
}

fn open() -> (Arc<FakeBrew>, TempDir, App) {
    let (fake, t, mut app) = env();
    app.panel_action(Action::Packages);
    read(&mut app);
    (fake, t, app)
}

fn keys(app: &mut App, text: &str) {
    for c in text.chars() {
        press(app, KeyCode::Char(c));
    }
}

#[test]
fn packages_a_test_build_reaches_no_package_manager() {
    with_lang(Lang::Ko, || {
        let (_t, mut app, _f) = fixture_trash();
        assert!(app.packages_local.is_some(), "never the real one in a test");
        app.panel_action(Action::Packages);
        read(&mut app);
        let text = draw_text(&mut app, 120, 30);
        assert!(text.contains("패키지 관리자를 찾을 수 없음"), "{text}");
    });
}

#[test]
fn packages_open_from_the_menu_the_palette_and_a_bound_key() {
    let (_fake, _t, mut app) = env();
    keys(&mut app, "\\xa");
    read(&mut app);
    assert_eq!(app.packages.as_ref().unwrap().shown().len(), 2);
    app.panel_action(Action::Packages);
    assert!(app.packages.is_none());
    assert_eq!(
        crate::palette::offer(Action::Packages),
        crate::palette::Offer::Yes
    );
    assert!(crate::palette::ORDER.contains(&Action::Packages));
    assert_eq!(Action::from_name("packages"), Some(Action::Packages));
    let cfg = tempfile::tempdir().unwrap();
    fs::write(
        cfg.path().join("config.toml"),
        "[keys.bind]\npackages = \"Ctrl+F11\"\n",
    )
    .unwrap();
    app.configure(Some(cfg.path().to_path_buf()), None);
    assert_eq!(app.settings.warnings, Vec::<String>::new());
    app.handle_key(KeyEvent::new(KeyCode::F(11), KeyModifiers::CONTROL));
    assert!(app.packages.is_some());
    // the same key closes it
    app.handle_key(KeyEvent::new(KeyCode::F(11), KeyModifiers::CONTROL));
    assert!(app.packages.is_none());
}

#[test]
fn packages_one_tool_window_at_a_time() {
    let (_fake, _t, mut app) = open();
    app.panel_action(Action::Monitor);
    assert!(app.monitor.is_some() && app.packages.is_none());
    app.panel_action(Action::Packages);
    assert!(app.monitor.is_none() && app.packages.is_some());
    for other in [
        Action::Docker,
        Action::Services,
        Action::Cron,
        Action::Git,
        Action::DiskUsage,
        Action::FailureLog,
    ] {
        app.panel_action(Action::Packages);
        if app.packages.is_none() {
            app.panel_action(Action::Packages);
        }
        app.panel_action(other);
        assert!(app.packages.is_none(), "{other:?}");
    }
}

#[test]
fn packages_the_menu_over_the_window_runs_its_letters() {
    let (fake, _t, mut app) = open();
    let asked = fake.asked();
    keys(&mut app, "\\r");
    read(&mut app);
    assert!(fake.asked() > asked, "read again");
    keys(&mut app, "\\/");
    assert!(app.packages.as_ref().unwrap().typing());
    keys(&mut app, "\\");
    assert_eq!(app.packages.as_ref().unwrap().filter(), "\\");
    press(&mut app, KeyCode::Esc);
    keys(&mut app, "\\l");
    assert!(app.packages.as_ref().unwrap().details());
    keys(&mut app, "\\x");
    assert!(app.packages.is_none());
}

#[test]
fn packages_y_copies_the_name_and_says_so() {
    with_lang(Lang::En, || {
        let (_fake, _t, mut app) = open();
        app.clip_env = crate::clipboard::ClipEnv {
            ssh: true,
            tmux: false,
            os: None,
        };
        keys(&mut app, "y");
        let said = app.status.clone().unwrap_or_default();
        assert!(said.contains("zsh"), "{said}");
        assert!(!app.osc_out.is_empty());
    });
}

#[test]
fn packages_on_a_server_panel_are_that_servers_over_its_session() {
    let (fake, _t, mut app) = env();
    let streams = FakeStreamCmd::new();
    let child = streams.child();
    app.panels[0].location = Location::Remote(streams.session());
    app.panel_action(Action::Packages);
    child.stderr(b"ssh: connection reset\n");
    child.end(Some(255));
    read(&mut app);
    let pane = app.packages.as_ref().unwrap();
    assert_eq!(pane.host(), Some("prod"));
    assert!(
        pane.error().is_some_and(|e| e.contains("connection reset")),
        "{:?}",
        pane.error()
    );
    assert!(streams.remote_cmds()[0].contains("command -v"));
    assert_eq!(fake.asked(), 0, "nothing on this computer");
}

#[test]
fn packages_a_dead_server_session_does_not_open_the_window() {
    let (fake, _t, mut app) = env();
    let session = FakeStreamCmd::new().session();
    session.set_alive(false);
    app.panels[0].location = Location::Remote(session);
    app.panel_action(Action::Packages);
    assert!(app.packages.is_none());
    assert!(app.status.is_some());
    assert_eq!(fake.asked(), 0);
}

#[test]
fn packages_korean_letters_are_no_keys_but_are_text_in_the_filter() {
    let (_fake, _t, mut app) = open();
    press(&mut app, KeyCode::Char('ㅊ'));
    assert!(app.hangul_notice.is_some());
    let (_fake, _t, mut app) = open();
    keys(&mut app, "/ㅊ");
    assert_eq!(app.packages.as_ref().unwrap().filter(), "ㅊ");
}

/// As the services window: the list of found files is this computer.
#[test]
fn packages_a_found_files_list_does_not_block_the_window() {
    for other in [false, true] {
        let block = crate::feed::list_block(Action::Packages, !other, other);
        assert!(block.is_none(), "{other}");
    }
}
