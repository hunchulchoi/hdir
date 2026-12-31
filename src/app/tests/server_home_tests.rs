//! HDIR-500: favorites, recent folders and the theme kept on a server, in its
//! panel only. The server is a fake one.

use super::ssh_panels::{FakeSsh, connect_prod, env, out, script, wait_remote};
use super::*;
use crate::config::Mode;
use crate::i18n::{Lang, with_lang};

const FAVORITES: &str = "[[entries]]\npath = \"~/일감\"\nlabel = \"일 \\u001b[2J\"\n\
    [[entries]]\npath = \"me@other:/x\"\n\
    [[entries]]\nleft = \"/a\"\nright = \"/b\"\n\
    [[entries]]\npath = \"/srv/www\"\n";
const VISITS: &str = "[[dirs]]\npath = \"/old\"\nlast = 1\n[[dirs]]\npath = \"/new\"\nlast = 2\n";
const CONFIG: &str = "[theme]\nclassic = \"nord\"\ndev = \"nord\"\n";

/// The question of the top row (the monitor asks for more).
fn is_look(cmd: &str) -> bool {
    cmd.contains("/proc/stat") && !cmd.contains("/proc/loadavg")
}

/// The server has these files of hdir, and every folder that is asked for
/// (nothing is in it). Its processor is half busy, from one look at it to the
/// next.
fn has(fake: &FakeSsh, files: &'static [(&'static str, &'static str)]) {
    let looks = std::sync::atomic::AtomicU64::new(0);
    script(fake, move |a| {
        let cmd = crate::testutil::remote_cmd(a)?;
        if is_look(cmd) {
            let n = 50 * looks.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            return Some(out(
                0,
                &format!(
                    "@@hdir:cpu\ncpu  {n} 0 0 {n}\n\
                     @@hdir:mem\nMemTotal: 1000 kB\nMemAvailable: 600 kB\n"
                ),
            ));
        }
        if cmd.contains("visits.toml") {
            let mut text = "/home/choi\0".to_string();
            for (name, body) in files {
                text += &format!("{name}\0{body}\0");
            }
            return Some(out(0, &text));
        }
        let last = cmd.strip_prefix("cd -- ")?.rsplit("cd -- ").next()?;
        let dir = last.split(" && ").next()?.trim_matches('\'');
        if dir == "/srv/data" {
            return None;
        }
        let listing = !cmd.contains("$PWD");
        Some(out(
            0,
            &if listing {
                String::new()
            } else {
                format!("{dir}\0")
            },
        ))
    });
}

fn all(fake: &FakeSsh) {
    has(
        fake,
        &[
            ("config.toml", CONFIG),
            ("favorites.toml", FAVORITES),
            ("visits.toml", VISITS),
        ],
    );
}

/// The right panel is on the server and its files are read.
fn on_server(app: &mut App) {
    app.reads_server_home = true;
    connect_prod(app);
    let start = Instant::now();
    while !app.server_home_seen[1] {
        app.tick();
        assert!(start.elapsed() < Duration::from_secs(30), "not read");
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// The folder is looked up on the server, then listed.
fn arrive(app: &mut App) {
    wait_idle(app);
    wait_remote(app);
}

fn rows(app: &App) -> Vec<String> {
    app.menu
        .as_ref()
        .map_or(Vec::new(), |m| m.menu.items.clone())
}

fn at(app: &App) -> String {
    app.panels[1].cwd.to_string_lossy().into_owned()
}

/// Nothing was written: neither here nor there.
fn untouched(app: &App, cfg: &TempDir, fake: &FakeSsh) {
    assert!(app.favorites.is_empty());
    assert_eq!(fs::read_dir(cfg.path()).unwrap().count(), 0);
    for call in fake.sent() {
        let reads = call.starts_with("cd -- ") || call.contains("visits.toml");
        let writes = ["mv ", "rm ", "tee ", "mkdir ", "cat >"];
        assert!(reads && !writes.iter().any(|w| call.contains(w)), "{call}");
    }
}

#[test]
fn the_favorites_of_the_server_open_on_it() {
    with_lang(Lang::Ko, || {
        let (_t, mut app, fake) = env();
        all(&fake);
        on_server(&mut app);
        let status = app.status.clone().unwrap_or_default();
        assert!(status.contains("prod 연결됨"), "{status}");
        assert!(status.contains("즐겨찾기 4") && status.contains("최근 폴더 2"));
        assert!(!status.contains("테마"), "`[[servers]]` has one: {status}");
        press(&mut app, KeyCode::F(11));
        assert_eq!(
            rows(&app),
            [
                "1 일  [2J",
                "  me@other:/x",
                "  /a ⇄ /b",
                "2 /srv/www",
                "",
                "내 즐겨찾기…"
            ]
        );
        let menu = &app.menu.as_ref().unwrap().menu;
        assert_eq!(menu.notes[0], "/home/choi/일감", "the path beside a label");
        // another server and a pair do not open, and say why
        for _ in 0..2 {
            press(&mut app, KeyCode::Down);
            press(&mut app, KeyCode::Enter);
            assert!(app.menu.is_some() && app.status.is_some());
            assert_eq!(at(&app), "/srv/data");
        }
        press(&mut app, KeyCode::Char('2'));
        arrive(&mut app);
        assert_eq!(at(&app), "/srv/www");
        assert!(app.panels[1].location.is_remote());
        press(&mut app, KeyCode::F(11));
        press(&mut app, KeyCode::Enter);
        arrive(&mut app);
        assert_eq!(at(&app), "/home/choi/일감");
    });
}

#[test]
fn the_recent_folders_of_the_server_open_on_it() {
    let (_t, mut app, fake) = env();
    all(&fake);
    on_server(&mut app);
    press(&mut app, KeyCode::F(12));
    assert_eq!(rows(&app)[..2], ["/new", "/old"]);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    arrive(&mut app);
    assert_eq!(at(&app), "/old");
    assert!(app.panels[1].location.is_remote());
}

/// The last row leads to the person's own, which is also what the other
/// panel shows at once.
#[test]
fn the_own_lists_are_one_step_away_and_the_other_panel_has_only_those() {
    for (key, own) in [(11, favorites_title()), (12, "History")] {
        with_lang(Lang::En, || {
            let (_t, mut app, fake) = env();
            all(&fake);
            on_server(&mut app);
            press(&mut app, KeyCode::F(key));
            press(&mut app, KeyCode::End);
            press(&mut app, KeyCode::Enter);
            let kind = |app: &App| {
                let open = app.menu.as_ref().expect("a list");
                matches!(open.kind, MenuKind::Favorites | MenuKind::History(_))
            };
            assert!(kind(&app), "{own}");
            press(&mut app, KeyCode::Esc);
            press(&mut app, KeyCode::Tab);
            press(&mut app, KeyCode::F(key));
            assert!(kind(&app), "{own} of the local panel");
        });
    }
}

#[test]
fn no_key_in_the_list_of_the_server_changes_a_favorite() {
    let (_t, mut app, fake) = env();
    let cfg = tempfile::tempdir().unwrap();
    app.config_dir = Some(cfg.path().to_path_buf());
    all(&fake);
    on_server(&mut app);
    let none = KeyModifiers::NONE;
    let (shift, ctrl, alt) = (
        KeyModifiers::SHIFT,
        KeyModifiers::CONTROL,
        KeyModifiers::ALT,
    );
    let mut keys = vec![
        (KeyCode::Delete, none),
        (KeyCode::F(8), none),
        (KeyCode::F(2), none),
        (KeyCode::Enter, shift),
        (KeyCode::Insert, none),
    ];
    for code in [KeyCode::Up, KeyCode::Down] {
        keys.extend([(code, shift), (code, ctrl), (code, alt)]);
    }
    keys.extend("adeprsx-+\\\\".chars().map(|c| (KeyCode::Char(c), none)));
    for (code, mods) in keys {
        press(&mut app, KeyCode::F(11));
        let before = rows(&app);
        press_mods(&mut app, code, mods);
        assert!(app.dialog.is_none(), "{code:?} {mods:?}");
        assert!(rows(&app).is_empty() || rows(&app) == before, "{code:?}");
        app.menu = None;
        app.leader = None;
        untouched(&app, &cfg, &fake);
    }
}

#[test]
fn the_theme_of_the_server_is_for_its_panel_unless_the_person_set_one() {
    let (_t, mut app, fake) = env();
    all(&fake);
    on_server(&mut app);
    // `[[servers]]` names a theme for it
    assert_eq!(app.panel_theme(1).name, "mdir-red");
    app.settings.config.servers[0].theme = None;
    assert_eq!(app.panel_theme(1).name, "nord");
    assert_eq!(app.panel_theme(0).name, app.theme.name, "the local panel");
    assert_ne!(app.theme.name, "nord");
    // a terminal with 256 colours gets it in those
    let theirs = crate::theme::builtin("nord").unwrap();
    assert_eq!(app.panel_theme(1), theirs);
    app.truecolor = false;
    assert_eq!(app.panel_theme(1), theirs.to_256());
    assert_ne!(theirs, theirs.to_256());
    app.truecolor = true;
    // turned off: server's own theme ignored, OS default applies (Linux -> night-owl)
    app.settings.server_config = false;
    assert_eq!(app.panel_theme(1).name, "night-owl");
    // `[theme] remote = "same"` keeps this computer's theme
    app.settings.remote_theme = crate::theme::RemoteThemePolicy::all_same();
    app.apply_theme();
    assert_eq!(app.panel_theme(1).name, app.theme.name);
    press(&mut app, KeyCode::F(11));
    let open = app.menu.as_ref().unwrap();
    assert!(matches!(open.kind, MenuKind::Favorites));
}

#[test]
fn remote_os_default_waits_for_server_home_without_flicker_and_respects_256_color() {
    let (_t, mut app, fake) = env();
    has(&fake, &[]);
    app.settings.config.servers[0].theme = None;
    // Connect without starting server_home read yet
    app.reads_server_home = false;
    connect_prod(&mut app);
    let sess = app.panels[1].location.session().unwrap().clone();
    assert!(sess.server_home().is_none());

    // When no background read is actually running, do not wait forever: OS default applies
    assert!(!sess.server_home_reading());
    assert_eq!(app.panel_theme(1).name, "night-owl");

    // While a background read IS actually running, stay on local theme to avoid flicker
    assert!(sess.start_server_home_read());
    app.settings.server_config = true;
    assert_eq!(
        app.panel_theme(1).name,
        app.theme.name,
        "no flicker while reading"
    );

    // Late answer arrives with no theme -> now switches to Linux OS default (night-owl)
    sess.keep_server_home(crate::server_home::ServerHome::default());
    sess.finish_server_home_read();
    let expected = crate::theme::builtin("night-owl").unwrap();
    assert_eq!(app.panel_theme(1), expected);

    // Under 256-color mode (color = "256"), remote OS default goes through to_256()
    app.truecolor = false;
    app.apply_theme();
    assert_eq!(app.panel_theme(1), expected.to_256());
    app.truecolor = true;
    app.apply_theme();

    // If local theme has the same background as night-owl, falls back to mdir first
    app.settings.classic = expected.clone();
    app.apply_theme();
    assert_eq!(app.panel_theme(1).name, "mdir");
}

#[test]
fn os_default_theme_colours_only_the_remote_panel_not_status_or_fkey_bar() {
    let (_t, mut app, fake) = env();
    has(&fake, &[]);
    app.settings.config.servers[0].theme = None;
    on_server(&mut app);
    app.active = 1;
    assert_eq!(app.panel_theme(1).name, "night-owl");

    let mut term = Terminal::new(TestBackend::new(100, 30)).unwrap();
    term.draw(|f| app.draw(f)).unwrap();
    let buf = term.backend().buffer().clone();
    let night_owl = crate::theme::builtin("night-owl").unwrap();
    let local = app.theme.clone();

    // Active remote panel list (right side) has night-owl background
    assert_eq!(buf[(75, 8)].bg, night_owl.bg, "remote panel list");
    // Local panel list (left side) keeps local background
    assert_eq!(buf[(10, 8)].bg, local.bg, "local panel list");
    // Top F-key bar keeps local theme, NOT night-owl
    assert_ne!(local.fkey_label_bg, night_owl.fkey_label_bg);
    assert!(
        (0..100).any(|x| buf[(x, 0)].bg == local.fkey_label_bg),
        "F-key bar has local label bg"
    );
    assert!(
        (0..100).all(|x| buf[(x, 0)].bg != night_owl.fkey_label_bg),
        "F-key bar must not use remote OS theme"
    );
    // Bottom status bar (h-2..h) keeps local theme, NOT night-owl
    assert_ne!(local.status_bg, night_owl.status_bg);
    assert!(
        (28..30).any(|y| (0..100).any(|x| buf[(x, y)].bg == local.status_bg)),
        "status bar has local bg"
    );
    assert!(
        (28..30).all(|y| (0..100).all(|x| buf[(x, y)].bg != night_owl.status_bg)),
        "status bar must not use remote OS theme"
    );
}

#[test]
fn os_theme_key_covers_linux_windows_mingw_macos_bsd_and_other() {
    use crate::remote::{RemoteOs, ScpMode, SshTarget};
    use crate::session::{Cmd, CmdOutput, RemoteSession};
    use crate::theme::RemoteOsThemeKey;
    use std::ffi::OsString;

    struct DummyCmd;
    impl Cmd for DummyCmd {
        fn run(&self, _: &[OsString]) -> CmdOutput {
            CmdOutput {
                code: Some(0),
                stdout: Vec::new(),
                stderr: Vec::new(),
            }
        }
        fn run_interactive(&self, argv: &[OsString]) -> CmdOutput {
            self.run(argv)
        }
    }
    let mk = |os: RemoteOs| {
        RemoteSession::new(
            "srv".into(),
            SshTarget {
                host: "srv".into(),
                port: None,
                control_path: PathBuf::from("/tmp/none"),
            },
            os,
            ScpMode::Sftp,
            Arc::new(DummyCmd),
        )
    };
    assert_eq!(mk(RemoteOs::Linux).os_theme_key(), RemoteOsThemeKey::Linux);
    assert_eq!(mk(RemoteOs::Bsd).os_theme_key(), RemoteOsThemeKey::Bsd);
    let mac = mk(RemoteOs::Bsd);
    mac.mac(|| true);
    assert_eq!(mac.os_theme_key(), RemoteOsThemeKey::MacOs);
    for uname in [
        "MINGW64_NT-10.0-22631",
        "MINGW32_NT-10.0",
        "MSYS_NT-10.0",
        "CYGWIN_NT-10.0",
    ] {
        assert_eq!(
            mk(RemoteOs::Other(uname.into())).os_theme_key(),
            RemoteOsThemeKey::Windows,
            "{uname}"
        );
    }
    assert_eq!(
        mk(RemoteOs::Other("SunOS".into())).os_theme_key(),
        RemoteOsThemeKey::Other
    );
}

#[test]
fn theme_menu_preview_updates_remote_panel_with_same_policy_and_esc_restores_both() {
    let (_t, mut app, fake) = env();
    has(&fake, &[]);
    app.settings.config.servers[0].theme = None;
    app.settings.remote_theme = crate::theme::RemoteThemePolicy::all_same();
    app.apply_theme();
    on_server(&mut app);

    let initial = app.theme.name.clone();
    assert_eq!(app.panel_theme(1).name, initial);

    // Open the theme picker and move the cursor down to preview another theme.
    app.open_theme_menu();
    press(&mut app, KeyCode::Down);
    let previewed = app.theme.name.clone();
    assert_ne!(previewed, initial, "cursor move previews a different theme");
    assert_eq!(
        app.panel_theme(1).name,
        previewed,
        "remote panel with 'same' must follow live preview"
    );

    // Esc cancels the preview and restores both local and remote panel themes.
    press(&mut app, KeyCode::Esc);
    assert_eq!(app.theme.name, initial);
    assert_eq!(app.panel_theme(1).name, initial);
}

#[test]
fn remote_tool_windows_follow_their_server_theme_and_keep_it_across_focus_and_disconnect() {
    use crate::toolwin::Kind;
    let (_t, mut app, fake) = env();
    all(&fake);
    on_server(&mut app);
    // Panel 1 is on remote server with `[[servers]]` theme = mdir-red
    assert_eq!(app.panel_theme(1).name, "mdir-red");
    assert_eq!(app.panel_theme(0).name, app.theme.name);

    // Open Monitor from remote panel 1
    app.active = 1;
    let sess = app.panels[1].location.session().unwrap().clone();
    app.tool_opened_for(Kind::Monitor, Some(Arc::clone(&sess)));
    assert_eq!(app.tool_theme(Kind::Monitor).name, "mdir-red");

    // Moving focus to local panel 0 keeps the remote monitor's theme unchanged
    app.active = 0;
    assert_eq!(app.tool_theme(Kind::Monitor).name, "mdir-red");

    // Even if panel 1 leaves the server (connection gone), the open window keeps its theme
    app.panels[1].set_location(Location::Local, PathBuf::from("/tmp"));
    assert_eq!(app.tool_theme(Kind::Monitor).name, "mdir-red");

    // Local/global tool windows always keep this computer's theme even when remote panel is active
    app.panels[1].set_location(
        Location::Remote(Arc::clone(&sess)),
        PathBuf::from("/home/u"),
    );
    app.active = 1;
    assert_eq!(app.tool_theme(Kind::Settings).name, app.theme.name);
    assert_eq!(app.tool_theme(Kind::FailureLog).name, app.theme.name);
    assert_eq!(app.tool_theme(Kind::Companion).name, app.theme.name);
    assert_eq!(app.tool_theme(Kind::Plugin).name, app.theme.name);

    // FollowLog opened on a remote session follows that server's theme
    app.follow = Some(crate::follow_view::FollowPane::open_on(
        Some(Arc::clone(&sess)),
        PathBuf::from("/var/log/app.log"),
    ));
    assert_eq!(app.follow_theme().name, "mdir-red");
    app.active = 0;
    assert_eq!(app.follow_theme().name, "mdir-red");
    app.follow = None;
    assert_eq!(app.follow_theme().name, app.theme.name);
}

/// Whether a cell of `area` that a terminal draws has the background `bg`.
/// The second cell of a wide letter is not drawn: ratatui leaves it without a
/// style.
fn shows(
    buf: &ratatui::buffer::Buffer,
    area: ratatui::layout::Rect,
    bg: ratatui::style::Color,
) -> bool {
    use unicode_width::UnicodeWidthStr;
    (area.top()..area.bottom()).any(|y| {
        let mut x = area.left();
        while x < area.right() {
            let cell = &buf[(x, y)];
            if cell.bg == bg {
                return true;
            }
            x += (cell.symbol().width() as u16).max(1);
        }
        false
    })
}

#[test]
fn remote_monitor_beside_and_fullscreen_use_remote_theme_while_chrome_stays_local() {
    let (_t, mut app, fake) = env();
    has(&fake, &[]);
    app.settings.config.servers[0].theme = None;
    on_server(&mut app);
    app.active = 1;
    assert_eq!(app.panel_theme(1).name, "night-owl");
    let mut term = Terminal::new(TestBackend::new(120, 30)).unwrap();
    term.draw(|f| app.draw(f)).unwrap();
    app.toggle_monitor();
    assert!(app.monitor.is_some());
    assert_eq!(
        app.tool_theme(crate::toolwin::Kind::Monitor).name,
        "night-owl"
    );

    let night_owl = crate::theme::builtin("night-owl").unwrap();
    let local = app.theme.clone();
    assert_ne!(local.fkey_label_bg, night_owl.fkey_label_bg);
    assert_ne!(local.status_bg, night_owl.status_bg);
    assert_ne!(local.bg, night_owl.bg);
    assert_ne!(local.bg, night_owl.preview_bg);

    // Beside-panel mode: monitor occupies `follow_area` (left half beside panel 1)
    term.draw(|f| app.draw(f)).unwrap();
    let area = crate::ui::follow_area(app.mode, ratatui::layout::Rect::new(0, 0, 120, 30), 1);
    let buf = term.backend().buffer().clone();
    // Exact cells: side path row (row 1, behind its text: the second cell of a
    // wide letter has no colour), title row (area.y), and body cell use night-owl,
    // and local.bg never appears anywhere inside `area`.
    assert_eq!(
        buf[(area.x + 40, 1)].bg,
        night_owl.status_bg,
        "beside monitor side path row uses remote theme"
    );
    assert_eq!(
        buf[(area.x + 10, area.y)].bg,
        night_owl.preview_bg,
        "beside monitor title/border row uses remote theme"
    );
    assert!(
        buf[(area.x + 10, area.y + 5)].bg == night_owl.preview_bg
            || buf[(area.x + 10, area.y + 5)].bg == night_owl.bg,
        "beside monitor body cell uses remote theme"
    );
    assert!(
        !shows(&buf, area, local.bg),
        "local.bg must not appear inside the remote monitor pane"
    );
    assert!(
        (0..120).all(|x| buf[(x, 0)].bg != night_owl.fkey_label_bg),
        "F-key bar stays local in beside mode"
    );
    assert!(
        (28..30).all(|y| (0..120).all(|x| buf[(x, y)].bg != night_owl.status_bg)),
        "status bar stays local in beside mode"
    );

    // Connection lost while the panel stays on the server: monitor keeps its remote theme.
    app.panels[1].error = Some(crate::session::disconnected_msg().into());
    term.draw(|f| app.draw(f)).unwrap();
    let buf = term.backend().buffer().clone();
    assert_eq!(buf[(area.x + 10, area.y)].bg, night_owl.preview_bg);
    assert!(
        !shows(&buf, area, local.bg),
        "local.bg must not appear after connection is lost"
    );

    // Full-screen mode: monitor covers the whole screen with the same remote theme
    app.monitor.as_mut().unwrap().full = true;
    term.draw(|f| app.draw(f)).unwrap();
    let buf = term.backend().buffer().clone();
    assert!(
        buf[(10, 10)].bg == night_owl.preview_bg || buf[(10, 10)].bg == night_owl.bg,
        "full-screen remote monitor left body cell uses remote theme"
    );
    assert!(
        buf[(100, 10)].bg == night_owl.preview_bg || buf[(100, 10)].bg == night_owl.bg,
        "full-screen remote monitor right body cell uses remote theme"
    );
    assert!(
        !shows(&buf, buf.area, local.bg),
        "local.bg must not appear inside full-screen remote monitor"
    );
}

#[test]
fn tool_session_is_released_on_every_close_path() {
    use crate::toolwin::Kind;

    let wait_released = |weak: &std::sync::Weak<crate::session::RemoteSession>, why: &str| {
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while weak.upgrade().is_some() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(weak.upgrade().is_none(), "{why}");
    };

    let open_and_weak = || {
        let (t, mut app, fake) = env();
        has(&fake, &[]);
        app.settings.config.servers[0].theme = None;
        on_server(&mut app);
        app.active = 1;
        app.toggle_monitor();
        assert!(app.monitor.is_some());
        let weak = Arc::downgrade(app.panels[1].location.session().unwrap());
        (t, app, weak)
    };

    // 1. Toggle key closes it
    {
        let (_t, mut app, weak) = open_and_weak();
        app.toggle_monitor();
        assert!(app.monitor.is_none());
        assert!(app.tool_session.is_none());
        app.panels[1].set_location(Location::Local, PathBuf::from("/tmp"));
        wait_released(&weak, "toggle key must release session");
    }

    // 2. Esc closes it
    {
        let (_t, mut app, weak) = open_and_weak();
        press(&mut app, KeyCode::Esc);
        assert!(app.monitor.is_none());
        assert!(app.tool_session.is_none());
        app.panels[1].set_location(Location::Local, PathBuf::from("/tmp"));
        wait_released(&weak, "Esc must release session");
    }

    // 3. Closing from files side (leave_tool + close_tool)
    {
        let (_t, mut app, weak) = open_and_weak();
        app.leave_tool();
        app.close_tool(Kind::Monitor);
        assert!(app.monitor.is_none());
        assert!(app.tool_session.is_none());
        app.panels[1].set_location(Location::Local, PathBuf::from("/tmp"));
        wait_released(&weak, "close_tool must release session");
    }

    // 4. Opening another (local) tool window via close_tools + tool_opened
    {
        let (_t, mut app, weak) = open_and_weak();
        app.close_tools();
        app.tool_opened(Kind::Settings);
        assert!(app.tool_session.is_none());
        app.panels[1].set_location(Location::Local, PathBuf::from("/tmp"));
        wait_released(
            &weak,
            "opening a local window must release previous tool_session",
        );
    }

    // 5. Hand-over to the other panel closes the window and releases session
    {
        let (_t, mut app, weak) = open_and_weak();
        app.tool_hands_over(Kind::Monitor, 0);
        assert!(app.monitor.is_none());
        assert!(app.tool_session.is_none());
        app.panels[1].set_location(Location::Local, PathBuf::from("/tmp"));
        wait_released(&weak, "tool_hands_over closing window must release session");
    }

    // 6. Panel leaves server first (window keeps theme while open), then window closes -> released
    {
        let (_t, mut app, weak) = open_and_weak();
        app.panels[1].set_location(Location::Local, PathBuf::from("/tmp"));
        assert_eq!(app.tool_theme(Kind::Monitor).name, "night-owl");
        app.close_tool(Kind::Monitor);
        assert!(app.tool_session.is_none());
        wait_released(
            &weak,
            "closing after panel left server must release session",
        );
    }
}

#[test]
fn closing_a_window_that_is_not_open_leaves_the_open_one_its_theme() {
    use crate::toolwin::Kind;
    let (_t, mut app, fake) = env();
    has(&fake, &[]);
    app.settings.config.servers[0].theme = None;
    on_server(&mut app);
    app.active = 1;
    app.toggle_monitor();
    // the files beside it have the keys
    app.leave_tool();
    app.close_tool(Kind::Docker);
    assert!(app.monitor.is_some());
    assert_eq!(app.tool_theme(Kind::Monitor).name, "night-owl");
}

#[test]
fn pinned_remote_wiki_keeps_last_theme_after_disconnect_without_holding_session() {
    use crate::toolwin::Kind;
    let (_t, mut app, fake) = env();
    has(&fake, &[]);
    app.settings.config.servers[0].theme = None;
    connect_prod(&mut app);
    app.active = 1;
    let sess = app.panels[1].location.session().unwrap().clone();
    let weak = Arc::downgrade(&sess);

    // A pinned page of that server holds the theme only, not the session
    let mut pane = crate::wiki_view::WikiPane::new("prod".into());
    pane.pinned = Some(crate::wiki::WikiEntry {
        folder: "/srv".into(),
        rel_file: PathBuf::from("pages/srv.md"),
    });
    app.wiki_win = Some(pane);
    app.wiki.pinned_scope = Some(wiki_glue::PinnedScope::new_for_test(
        wiki_glue::WikiScopeKey::Remote {
            session_id: sess.id,
            server_name: sess.name.clone(),
            wiki_dir: "/srv/wiki".into(),
        },
        "prod".into(),
    ));
    let kept = |app: &App| {
        let pin = app.wiki.pinned_scope.as_ref().unwrap();
        pin.theme.as_ref().map(|t| t.name.clone())
    };
    // while the server's own theme is being read, this computer's stands in
    // for it: that one is not kept
    assert!(sess.start_server_home_read());
    assert_eq!(app.tool_theme(Kind::Wiki).name, app.theme.name);
    draw_text(&mut app, 120, 30);
    assert_eq!(kept(&app), None);
    sess.keep_server_home(Default::default());
    sess.finish_server_home_read();
    draw_text(&mut app, 120, 30);
    assert_eq!(kept(&app).as_deref(), Some("night-owl"));
    drop(sess);

    // Panel leaves the server: session is fully dropped, yet pinned wiki keeps night-owl
    app.panels[1].set_location(Location::Local, PathBuf::from("/tmp"));
    assert!(
        weak.upgrade().is_none(),
        "pinned wiki must not keep the remote session alive"
    );
    assert_eq!(
        app.tool_theme(Kind::Wiki).name,
        "night-owl",
        "pinned wiki must keep its last remote theme after disconnect"
    );
}

#[test]
fn remote_follow_log_docker_and_disk_usage_render_with_remote_theme_and_no_local_bg() {
    use crate::toolwin::Kind;
    let (_t, mut app, fake) = env();
    has(&fake, &[]);
    app.settings.config.servers[0].theme = None;
    on_server(&mut app);
    app.active = 1;
    let sess = app.panels[1].location.session().unwrap().clone();
    let night_owl = crate::theme::builtin("night-owl").unwrap();
    let local = app.theme.clone();
    assert_ne!(local.bg, night_owl.bg);
    assert_ne!(local.bg, night_owl.preview_bg);
    let mut term = Terminal::new(TestBackend::new(120, 30)).unwrap();
    let area = crate::ui::follow_area(app.mode, ratatui::layout::Rect::new(0, 0, 120, 30), 1);

    // 1. FollowLog on remote session
    app.follow = Some(crate::follow_view::FollowPane::open_on(
        Some(Arc::clone(&sess)),
        PathBuf::from("/var/log/app.log"),
    ));
    term.draw(|f| app.draw(f)).unwrap();
    let buf = term.backend().buffer().clone();
    assert_eq!(
        buf[(area.x + 10, area.y)].bg,
        night_owl.preview_bg,
        "FollowLog border"
    );
    assert_eq!(
        buf[(area.x + 10, area.y + 5)].bg,
        night_owl.preview_bg,
        "FollowLog body"
    );
    assert!(
        !shows(&buf, area, local.bg),
        "FollowLog must not contain local.bg"
    );
    app.follow = None;

    // 2. Docker on remote session
    app.toggle_docker();
    assert!(app.docker.is_some());
    assert_eq!(app.tool_theme(Kind::Docker).name, "night-owl");
    term.draw(|f| app.draw(f)).unwrap();
    let buf = term.backend().buffer().clone();
    assert_eq!(
        buf[(area.x + 10, area.y)].bg,
        night_owl.preview_bg,
        "Docker border"
    );
    assert!(
        buf[(area.x + 10, area.y + 5)].bg == night_owl.preview_bg
            || buf[(area.x + 10, area.y + 5)].bg == night_owl.bg,
        "Docker body"
    );
    assert!(
        !shows(&buf, area, local.bg),
        "Docker must not contain local.bg"
    );
    app.close_tool(Kind::Docker);

    // 3. DiskUsage on remote session (uses du.session() directly, not tool_session)
    app.toggle_du();
    assert!(app.du.is_some());
    assert_eq!(app.tool_theme(Kind::DiskUsage).name, "night-owl");
    term.draw(|f| app.draw(f)).unwrap();
    let buf = term.backend().buffer().clone();
    assert_eq!(
        buf[(area.x + 10, area.y)].bg,
        night_owl.preview_bg,
        "DiskUsage border"
    );
    assert!(
        buf[(area.x + 10, area.y + 5)].bg == night_owl.preview_bg
            || buf[(area.x + 10, area.y + 5)].bg == night_owl.bg,
        "DiskUsage body"
    );
    assert!(
        !shows(&buf, area, local.bg),
        "DiskUsage must not contain local.bg"
    );
    app.close_tool(Kind::DiskUsage);

    // Local DiskUsage ignores any unrelated tool_session
    app.active = 0;
    app.toggle_du();
    app.tool_session = Some(sess);
    assert_eq!(
        app.tool_theme(Kind::DiskUsage).name,
        local.name,
        "local DiskUsage must ignore tool_session"
    );
    app.close_tool(Kind::DiskUsage);
}

/// Its colours may make text unreadable: that must end at its panel.
#[test]
fn the_theme_of_the_server_colours_nothing_but_its_panel() {
    use ratatui::style::Color;
    const ONE: &str = "base = \"mdir\"\n[colors]\nbg = \"#010203\"\nfg = \"#010203\"\n\
        title = \"#010203\"\nborder = \"#010203\"\nborder_active = \"#010203\"\n\
        status_bg = \"#010203\"\nstatus_fg = \"#010203\"\nfkey_num_fg = \"#010203\"\n\
        fkey_num_bg = \"#010203\"\nfkey_label_fg = \"#010203\"\nfkey_label_bg = \"#010203\"\n\
        cursor_bg = \"#010203\"\npreview_bg = \"#010203\"\n";
    const NAMED: &str = "[theme]\nclassic = \"one\"\ndev = \"one\"\n";
    for mode in [Mode::Classic, Mode::Dev] {
        let (_t, mut app, fake) = env();
        app.mode = mode;
        app.settings.config.servers[0].theme = None;
        has(&fake, &[("config.toml", NAMED), ("themes/one.toml", ONE)]);
        on_server(&mut app);
        let status = app.status.clone().unwrap_or_default();
        assert!(status.contains(" one"), "{status}");
        for active in [1, 0] {
            app.active = active;
            let (w, h) = (120, 30);
            let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
            t.draw(|f| app.draw(f)).unwrap();
            let buf = t.backend().buffer();
            let theirs = |x, y| {
                let cell = &buf[(x, y)];
                [cell.fg, cell.bg].contains(&Color::Rgb(1, 2, 3))
            };
            assert!((60..w).any(|x| theirs(x, 5)), "its panel has them");
            for (x, y) in (0..h).flat_map(|y| (0..w).map(move |x| (x, y))) {
                let outside = x < 60 || y == 0 || y >= h - 2;
                assert!(!outside || !theirs(x, y), "{mode:?} {active}: {x},{y}");
            }
        }
    }
}

/// A server that cannot be asked is no news at every connection.
#[test]
fn a_server_that_refuses_the_question_is_only_in_the_record() {
    let (_t, mut app, fake) = env();
    let cfg = tempfile::tempdir().unwrap();
    app.config_dir = Some(cfg.path().to_path_buf());
    script(&fake, |a| {
        let cmd = crate::testutil::remote_cmd(a)?;
        cmd.contains("visits.toml")
            .then(|| crate::session::CmdOutput {
                code: Some(1),
                stdout: Vec::new(),
                stderr: "This login is for files only\n".into(),
            })
    });
    on_server(&mut app);
    let status = app.status.clone().unwrap_or_default();
    assert!(
        !status.contains("hdir") && !status.contains("files only"),
        "{status}"
    );
    press(&mut app, KeyCode::F(11));
    let status = app.status.clone().unwrap_or_default();
    assert!(!status.contains("files only"), "{status}");
    // and there once
    app.server_home_seen[1] = false;
    app.tick();
    assert!(app.flush_failure_log(Duration::from_secs(60)));
    let kept = crate::failure_log::read(cfg.path());
    assert_eq!(kept.len(), 1, "{kept:?}");
    assert_eq!(kept[0].summary, "This login is for files only");
    assert_eq!(kept[0].server.as_deref(), Some("prod"));
}

#[test]
fn a_folder_with_a_newline_in_its_name_opens() {
    let (_t, mut app, fake) = env();
    has(&fake, &[("favorites.toml", "paths = [\"/a\\nb\"]\n")]);
    on_server(&mut app);
    press(&mut app, KeyCode::F(11));
    assert_eq!(rows(&app)[0], "1 /a?b");
    press(&mut app, KeyCode::Enter);
    arrive(&mut app);
    assert_eq!(at(&app), "/a\nb");
}

#[test]
fn a_server_with_nothing_of_hdir_is_as_before() {
    let (_t, mut app, fake) = env();
    has(&fake, &[]);
    on_server(&mut app);
    // (nothing about settings of hdir on it)
    assert_eq!(app.status.as_deref(), Some("prod 연결됨 · 나오기 \\ R x"));
    press(&mut app, KeyCode::F(11));
    assert!(matches!(
        app.menu.as_ref().unwrap().kind,
        MenuKind::Favorites
    ));
}

#[test]
fn turned_off_the_server_is_not_asked() {
    let (_t, mut app, fake) = env();
    all(&fake);
    app.reads_server_home = true;
    app.settings.server_config = false;
    connect_prod(&mut app);
    let session = app.panels[1].location.session().cloned().unwrap();
    assert!(!app.read_server_home(&session), "nothing was started");
    assert!(fake.sent().iter().all(|c| !c.contains("visits.toml")));
    app.settings.server_config = true;
    assert!(app.read_server_home(&session));
}

/// A slow answer is for the connection it was asked over, not for what the
/// panel shows by then.
#[test]
fn a_late_answer_stays_with_its_connection() {
    let (_t, mut app, _fake) = env();
    connect_prod(&mut app);
    let session = app.panels[1].location.session().cloned().unwrap();
    app.switch_local(1);
    settle(&mut app);
    let text = format!("/home/choi\0favorites.toml\0{FAVORITES}\0");
    session.keep_server_home(crate::server_home::parse(text.as_bytes()));
    app.tick();
    assert!(app.server_home(0).is_none() && app.server_home(1).is_none());
    // nor is it for a new connection with the same server
    let new = crate::testutil::session(crate::testutil::FakeCmd::new(|_| out(0, "")));
    app.panels[1].set_location(Location::Remote(new), "/srv/data".into());
    app.tick();
    assert!(app.server_home(1).is_none());
    app.active = 1;
    press(&mut app, KeyCode::F(11));
    assert!(matches!(
        app.menu.as_ref().unwrap().kind,
        MenuKind::Favorites
    ));
}

#[test]
fn a_broken_file_is_told_once_and_the_connection_stays() {
    with_lang(Lang::Ko, || {
        let (_t, mut app, fake) = env();
        has(
            &fake,
            &[("favorites.toml", "[[entries"), ("visits.toml", VISITS)],
        );
        on_server(&mut app);
        let status = app.status.clone().unwrap_or_default();
        assert!(status.contains("prod 연결됨"), "{status}");
        assert!(status.contains("favorites.toml"), "{status}");
        assert!(
            status.contains("최근 폴더 2"),
            "what there is too: {status}"
        );
        assert!(app.panels[1].location.is_remote());
        press(&mut app, KeyCode::F(12));
        assert_eq!(rows(&app)[0], "/new");
        press(&mut app, KeyCode::Esc);
        // and again where the list would be
        app.status = None;
        press(&mut app, KeyCode::F(11));
        assert!(matches!(
            app.menu.as_ref().unwrap().kind,
            MenuKind::Favorites
        ));
        let status = app.status.clone().unwrap_or_default();
        assert!(status.contains("favorites.toml"), "{status}");
        // a key pressed before the answer, or more said beside it
        press(&mut app, KeyCode::Esc);
        for (before, starts) in [
            (None, "prod: "),
            (
                Some("prod 연결됨 · 연결 공유 안 함: x"),
                "prod 연결됨 · 연결 공유",
            ),
        ] {
            app.server_home_seen[1] = false;
            app.status = before.map(String::from);
            app.tick();
            let status = app.status.clone().unwrap_or_default();
            assert!(status.starts_with(starts), "{status}");
            assert!(status.contains("favorites.toml"), "{status}");
        }
        app.server_home_seen[1] = false;
        app.status = Some("다른 말".into());
        app.tick();
        assert_eq!(app.status.as_deref(), Some("다른 말"));
    });
}

/// A label as wide as the screen would hide which folder it opens.
#[test]
fn a_long_label_leaves_room_for_the_path() {
    let (_t, mut app, fake) = env();
    has(
        &fake,
        &[(
            "favorites.toml",
            "[[entries]]\npath = \"/other\"\nlabel = \"/srv/www                                                                                x\"\n",
        )],
    );
    on_server(&mut app);
    press(&mut app, KeyCode::F(11));
    for width in [50, 80] {
        let shot = draw_text(&mut app, width, 24);
        assert!(shot.contains("/other"), "{shot}");
    }
}

/// What the shell of the server says of a folder that is not there has the
/// name in it.
#[test]
fn the_name_of_a_folder_that_is_gone_is_made_harmless() {
    let (_t, mut app, fake) = env();
    script(&fake, |a| {
        let cmd = crate::testutil::remote_cmd(a)?;
        if cmd.contains("visits.toml") {
            let list = "[[dirs]]\npath = \"/gone\u{202e}x\"\nlast = 1\n";
            return Some(out(0, &format!("/home/choi\0visits.toml\0{list}\0")));
        }
        cmd.contains("gone").then(|| crate::session::CmdOutput {
            code: Some(1),
            stdout: Vec::new(),
            stderr: "sh: cd: /gone\u{202e}x: not there\n".into(),
        })
    });
    on_server(&mut app);
    press(&mut app, KeyCode::F(12));
    press(&mut app, KeyCode::Enter);
    arrive(&mut app);
    let status = app.status.clone().unwrap_or_default();
    assert!(status.contains("/gone"), "{status}");
    assert!(!status.contains('\u{202e}'), "{status}");
    let said = goto_glue::one_line("cd: /gone\u{202e}x:\r\nnot there\n");
    assert_eq!(said, "cd: /gone?x: not there");
}

/// Marks have no width: a label of nothing else is not drawn whole.
#[test]
fn a_label_without_a_width_is_cut_too() {
    let marks: &'static str = "\u{301}".repeat(50_000).leak();
    let list = format!("[[entries]]\npath = \"/a\"\nlabel = \"{marks}\"\n");
    let (_t, mut app, fake) = env();
    has(&fake, vec![("favorites.toml", &*list.leak())].leak());
    on_server(&mut app);
    press(&mut app, KeyCode::F(11));
    assert!(rows(&app)[0].chars().count() <= 100);
}

/// HDIR-549: the cell in front of the F-key bar names the computer that the
/// active panel shows.
#[test]
fn the_top_row_names_the_computer_of_the_active_panel() {
    let (_t, mut app, fake) = env();
    has(
        &fake,
        &[("os-release", "NAME=\"Rocky Linux\"\nID=\"rocky\"\n")],
    );
    app.set_host(crate::host_name::Host::new("macOS", "macbook.local"));
    on_server(&mut app);
    let top = |app: &mut App| draw_app(app, 120, 30).remove(0);
    app.active = 0;
    assert!(top(&mut app).starts_with(" macOS macbook │"));
    app.active = 1;
    let row = top(&mut app);
    assert!(row.starts_with(" Rocky Linux prod │"), "{row}");
    app.panels[1].set_location(Location::Local, PathBuf::from("/tmp"));
    assert!(top(&mut app).starts_with(" macOS macbook │"));
}

/// HDIR-549: a server's name has the colour of its system; the load of this
/// computer stands beside this computer's name only.
#[test]
fn the_top_row_has_the_colours_of_the_servers_system_and_not_this_load() {
    use ratatui::style::Color::{Black, Rgb, White};
    let (_t, mut app, fake) = env();
    has(&fake, &[("os-release", "NAME=Ubuntu\nID=ubuntu\n")]);
    app.set_host(crate::host_name::Host::new("macOS", "macbook"));
    let (tx, rx) = std::sync::mpsc::channel();
    app.top_load = crate::top_load::TopLoad::fed(rx);
    let here = crate::top_load::Load {
        cpu: 11.0,
        mem: 22.0,
    };
    tx.send(here).unwrap();
    app.settings.ui.host_fg = Some(White);
    app.settings.ui.host_bg = Some(Black);
    on_server(&mut app);
    let look = |app: &mut App, active: usize| {
        app.active = active;
        let mut term = Terminal::new(TestBackend::new(160, 30)).unwrap();
        term.draw(|f| app.draw(f)).unwrap();
        let buf = term.backend().buffer().clone();
        let row: String = (0..160).map(|x| buf[(x, 0)].symbol()).collect();
        (row, buf[(1, 0)].fg, buf[(1, 0)].bg)
    };
    let (row, fg, bg) = look(&mut app, 0);
    assert!(row.contains("CPU  11% RAM  22%"), "{row}");
    assert_eq!((fg, bg), (White, Black));
    let (row, fg, bg) = look(&mut app, 1);
    assert!(row.starts_with(" Ubuntu prod │"), "{row}");
    assert!(!row.contains("11%") && !row.contains("⣷"), "{row}");
    assert_eq!((fg, bg), (Rgb(0, 0, 0), Rgb(0xF5, 0xC0, 0x4A)));
    // nothing is measured or drawn for a load that is not there
    assert!(!app.top_load.measures());
    // as this computer's, if the config says so
    app.settings.ui.host_remote = crate::host_name::ServerColors::all(None);
    let (_, fg, bg) = look(&mut app, 1);
    assert_eq!((fg, bg), (White, Black));
    // a dropped connection is still that server's panel
    let sess = app.panels[1].location.session().unwrap();
    sess.set_alive(false);
    assert!(look(&mut app, 1).0.starts_with(" Ubuntu prod │"));
    app.settings.ui.show_host = false;
    let (row, ..) = look(&mut app, 1);
    assert!(!row.contains("prod") && !row.contains("CPU"), "{row}");
    assert!(look(&mut app, 0).0.contains("CPU"));
    assert!(app.top_load.measures(), "at once on the way back");
    // where this computer has no name to show, there is no load either
    app.set_host(None);
    let (row, ..) = look(&mut app, 1);
    assert!(!row.contains("CPU"), "{row}");
}

/// What the server was asked for the top row.
fn looks(fake: &FakeSsh) -> usize {
    let calls = fake.calls.lock().unwrap();
    let asked = calls.iter().filter_map(|a| crate::testutil::remote_cmd(a));
    asked.filter(|c| is_look(c)).count()
}

/// Ticks and pictures until the server was asked `n` times and the answer of
/// the last is taken; the top row then.
fn top_after(app: &mut App, fake: &FakeSsh, n: usize) -> String {
    let start = Instant::now();
    loop {
        app.tick();
        let row = draw_app(app, 160, 30).remove(0);
        if looks(fake) == n && app.server_loads.iter().all(|l| !l.waits()) {
            return row;
        }
        assert!(looks(fake) <= n, "asked too often");
        assert!(start.elapsed() < Duration::from_secs(30), "{row}");
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// An app whose right panel is on a server, the active one.
fn shows_a_server() -> (tempfile::TempDir, App, std::sync::Arc<FakeSsh>) {
    let (t, mut app, fake) = env();
    has(&fake, &[("os-release", "NAME=Ubuntu\nID=ubuntu\n")]);
    app.mono = super::job_window::fake_mono;
    app.mono_epoch = super::job_window::fake_mono();
    // (no name, nothing asked)
    on_server(&mut app);
    app.set_host(crate::host_name::Host::new("macOS", "macbook"));
    app.active = 0;
    app.tick();
    assert!(looks(&fake) == 0 && app.server_loads.is_empty());
    app.active = 1;
    (t, app, fake)
}

/// HDIR-563: the load of the server whose name stands there, asked seldom.
#[test]
fn the_top_row_shows_the_servers_own_load_once_a_minute() {
    use super::job_window::advance;
    let (_t, mut app, fake) = shows_a_server();
    let row = top_after(&mut app, &fake, 1);
    assert!(
        row.starts_with(" Ubuntu prod │ CPU  --% RAM  --% │"),
        "{row}"
    );
    advance(3_000);
    let row = top_after(&mut app, &fake, 2);
    assert!(
        row.starts_with(" Ubuntu prod │ CPU  50% RAM  40% │"),
        "{row}"
    );
    for _ in 0..59 {
        advance(1_000);
        app.tick();
        draw_app(&mut app, 160, 30);
    }
    assert_eq!(looks(&fake), 2);
    advance(1_000);
    top_after(&mut app, &fake, 3);
    // the other panel shows this computer: nobody looks at the server's
    app.active = 0;
    draw_app(&mut app, 160, 30);
    advance(600_000);
    app.tick();
    let row = top_after(&mut app, &fake, 3);
    assert!(row.starts_with(" macOS macbook │"), "{row}");
}

#[test]
fn a_server_is_not_asked_for_a_load_that_is_not_shown() {
    use super::job_window::advance;
    type Set = fn(&mut App);
    let ways: [(&str, Set); 5] = [
        ("off", |a| {
            a.settings.ui.show_load = crate::top_load::LoadStyle::Off
        }),
        ("no name", |a| a.settings.ui.show_host = false),
        ("tests and hosts without a name", |a| a.set_host(None)),
        ("no such row", |a| a.mode = Mode::Dev),
        ("nobody there", |a| {
            a.settings.ui.idle_rest_minutes = 1;
            a.note_input();
            advance(61_000);
        }),
    ];
    for (why, set) in ways {
        let (_t, mut app, fake) = shows_a_server();
        set(&mut app);
        for _ in 0..5 {
            app.tick();
            let row = draw_app(&mut app, 160, 30).remove(0);
            assert!(
                why == "nobody there" || !row.contains("CPU"),
                "{why}: {row}"
            );
        }
        assert!(app.server_loads.iter().all(|l| !l.waits()), "{why}");
        assert_eq!(looks(&fake), 0, "{why}");
    }
}

/// Quitting waits for the thread that asks, and it is told to stop.
#[test]
fn quitting_ends_the_question_to_a_server() {
    let (_t, mut app, fake) = shows_a_server();
    let gate = std::sync::Arc::new(std::sync::Mutex::new(()));
    let (held, g) = (gate.lock().unwrap(), std::sync::Arc::clone(&gate));
    script(&fake, move |a| {
        if crate::testutil::remote_cmd(a).is_some_and(is_look) {
            drop(g.lock());
        }
        None
    });
    let start = Instant::now();
    while looks(&fake) == 0 {
        app.tick();
        draw_app(&mut app, 160, 30);
        assert!(start.elapsed() < Duration::from_secs(30), "not asked");
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(app.server_loads[0].waits());
    app.reader_stop = Duration::from_secs(8);
    app.quit_jobs(Duration::from_secs(8), &mut Vec::new());
    assert!(app.server_loads.is_empty());
    let left = std::sync::Arc::strong_count(&app.list_readers) - 1;
    assert_eq!(left, 0, "the thread was told to stop");
    drop(held);
}

/// The numbers are the server's, and so is the monitor behind them.
#[test]
fn a_press_on_a_servers_load_opens_the_monitor_of_the_server() {
    use crossterm::event::{Event, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    let (_t, mut app, fake) = shows_a_server();
    let row = top_after(&mut app, &fake, 1);
    let press = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: row.chars().take_while(|c| *c != 'C').count() as u16,
        row: 0,
        modifiers: KeyModifiers::NONE,
    };
    app.handle_event(Event::Mouse(press));
    assert!(app.monitor.is_some());
    let server = app.panels[1].location.session().unwrap();
    let of = app.tool_session.as_ref().expect("not this computer's");
    assert!(std::sync::Arc::ptr_eq(of, server));
}
