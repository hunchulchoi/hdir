//! HDIR-424: what does not work where the panels are is drawn dim in the
//! menus, the help and the key bars, and its key says why.
//!
//! Every folder is a temporary one, the trash, the launcher and the servers
//! are fakes: were a refusal to fail, nothing real would be touched.

use super::*;
use crate::i18n::{Lang, with_lang};
use crate::testutil::{FakeCmd, session};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Color;

struct NoLauncher;

impl crate::launcher::Launcher for NoLauncher {
    fn run(&self, _: &[OsString], _: &Path) -> Result<(), String> {
        panic!("a refused action ran a program")
    }
    fn spawn_detached(&self, _: &[OsString], _: &Path) -> Result<(), String> {
        panic!("a refused action started a program")
    }
    fn wait_key(&self) {}
}

/// Left and right: `..`, adir, f.txt, g.txt. The cursor is on `..`.
fn here() -> (TempDir, App) {
    let (t, mut app, _fake) = fixture_trash();
    app.launcher = Arc::new(NoLauncher);
    app.downloads_dir = Arc::new(|| None);
    (t, app)
}

pub(super) fn server(app: &mut App, side: usize, alive: bool) {
    let s = session(FakeCmd::new(|_| Default::default()));
    s.set_alive(alive);
    app.panels[side].location = Location::Remote(s);
    app.panels[side].cwd = PathBuf::from("/srv/data");
}

fn in_archive(app: &mut App, t: &TempDir) {
    super::archive_app::make_zip(&t.path().join("a.zip"));
    app.panels[0].reload();
    cursor_to(app, "a.zip");
    press(app, KeyCode::Enter);
    settle(app);
    assert!(app.active_panel().location.is_archive());
}

fn as_list(app: &mut App) {
    let root = app.panels[0].cwd.clone();
    let list = crate::feed::ListSession::new(root, "*.txt".into(), false, None);
    app.panels[0].location = Location::List(Arc::new(list));
}

type Place = (&'static str, TempDir, App);

/// The panels in every situation the reasons know of.
fn places() -> Vec<Place> {
    let mut out: Vec<Place> = Vec::new();
    let mut add = |name, set: &dyn Fn(&mut App, &TempDir)| {
        let (t, mut app) = here();
        set(&mut app, &t);
        out.push((name, t, app));
    };
    add("on ..", &|_, _| {});
    add("on a folder", &|a, _| cursor_to(a, "adir"));
    add("on a file", &|a, _| cursor_to(a, "f.txt"));
    add("a server", &|a, _| {
        server(a, 0, true);
        cursor_to(a, "f.txt");
    });
    add("a server, on ..", &|a, _| server(a, 0, true));
    add("a lost server", &|a, _| {
        server(a, 0, false);
        cursor_to(a, "f.txt");
    });
    add("beside a server", &|a, _| {
        server(a, 1, true);
        cursor_to(a, "f.txt");
    });
    add("beside a lost server", &|a, _| {
        server(a, 1, false);
        cursor_to(a, "f.txt");
    });
    add("in an archive", &|a, t| in_archive(a, t));
    add("on a file in an archive", &|a, t| {
        in_archive(a, t);
        cursor_to(a, "readme.txt");
    });
    add("beside an archive", &|a, t| {
        in_archive(a, t);
        a.active = 1;
        cursor_to(a, "f.txt");
    });
    add("a found-files list", &|a, _| {
        as_list(a);
        cursor_to(a, "f.txt");
    });
    add("a list beside a server", &|a, _| {
        as_list(a);
        server(a, 1, true);
        cursor_to(a, "f.txt");
    });
    add("Dev", &|a, _| {
        a.set_mode(Mode::Dev);
        cursor_to(a, "f.txt");
    });
    out
}

/// What the palette lists, and what only a key or the config can name.
fn actions() -> Vec<Action> {
    let mut all = crate::palette::ORDER.to_vec();
    all.extend([
        Action::EmptyTrash,
        Action::SelectOlder,
        Action::Expand,
        Action::NextHunk,
        Action::FeedPanel,
    ]);
    all
}

fn windows_open(app: &App) -> (u32, bool) {
    let waits = app.pending_edit.is_some()
        || app.pending_shell.is_some()
        || app.pending_monitor.is_some()
        || app.task.is_some()
        || app.job.is_some()
        || app.tool_window().is_some();
    (app.windows_in_the_way(), waits)
}

#[test]
fn an_action_with_a_reason_against_it_says_the_reason_and_does_nothing_else() {
    for (place, _t, mut app) in places() {
        let mut refused = 0;
        for action in actions() {
            let Some(why) = app.why_not(Context::Panel, action) else {
                continue;
            };
            refused += 1;
            let before = (windows_open(&app), app.active, app.undo.len());
            let cwd = app.active_panel().cwd.clone();
            app.status = None;
            app.panel_action(action);
            assert_eq!(app.status.as_ref(), Some(&why), "{place}: {action:?}");
            assert!(!why.trim().is_empty(), "{place}: {action:?}");
            let after = (windows_open(&app), app.active, app.undo.len());
            assert_eq!(before, after, "{place}: {action:?}");
            assert_eq!(app.active_panel().cwd, cwd, "{place}: {action:?}");
        }
        assert!(refused > 5, "{place}: {refused}");
    }
}

#[test]
fn every_reason_is_given_in_both_languages() {
    for (place, _t, app) in places() {
        for action in actions() {
            let ko = with_lang(Lang::Ko, || app.why_not(Context::Panel, action));
            let en = with_lang(Lang::En, || app.why_not(Context::Panel, action));
            assert_eq!(ko.is_some(), en.is_some(), "{place}: {action:?}");
            if let (Some(ko), Some(en)) = (ko, en) {
                assert_ne!(ko, en, "{place}: {action:?}");
                let hangul = |c| ('가'..='힣').contains(&c);
                assert!(!en.contains(hangul), "{place}: {action:?}: {en}");
            }
        }
    }
}

/// These did nothing at all, without a word.
#[test]
fn keys_that_were_silent_on_the_parent_row_say_what_they_need() {
    with_lang(Lang::Ko, || {
        use Action as A;
        let (_t, mut app) = here();
        for (action, says) in [
            (A::Copy, "고른 항목이 없음"),
            (A::Move, "고른 항목이 없음"),
            (A::Delete, "고른 항목이 없음"),
            (A::DeletePermanent, "고른 항목이 없음"),
            (A::Pack, "고른 항목이 없음"),
            (A::CopyPath, "고른 항목이 없음"),
            (A::CopyPathMenu, "고른 항목이 없음"),
            (A::MultiRename, "고른 항목이 없음"),
            (A::Rename, "파일이나 폴더에 커서를"),
            (A::Properties, "파일이나 폴더에 커서를"),
            (A::View, "파일에 커서를"),
            (A::Edit, "파일에 커서를"),
            (A::OpenWith, "파일에 커서를"),
        ] {
            app.status = None;
            app.panel_action(action);
            let status = app.status.clone().unwrap_or_default();
            assert!(status.starts_with(says), "{action:?}: {status:?}");
            assert!(app.dialog.is_none() && app.menu.is_none(), "{action:?}");
        }
    });
}

#[test]
fn a_folder_can_be_copied_but_not_viewed_or_edited() {
    let (_t, mut app) = here();
    cursor_to(&mut app, "adir");
    let off = |app: &App, a| app.why_not(Context::Panel, a).is_some();
    for a in [Action::Copy, Action::Move, Action::Delete, Action::Rename] {
        assert!(!off(&app, a), "{a:?}");
    }
    for a in [Action::View, Action::Edit, Action::Checksum] {
        assert!(off(&app, a), "{a:?}");
    }
    // a selection is what they take, wherever the cursor is
    press(&mut app, KeyCode::Char(' '));
    press(&mut app, KeyCode::Home);
    assert_eq!(app.active_panel().selected.len(), 1);
    assert!(!off(&app, Action::Copy) && !off(&app, Action::Delete));
    assert!(off(&app, Action::Rename), "it is about the cursor's entry");
}

#[test]
fn a_selection_that_can_be_copied_is_not_refused() {
    let (_t, mut app) = here();
    cursor_to(&mut app, "f.txt");
    app.panel_action(Action::Copy);
    assert!(app.dialog.is_some(), "{:?}", app.status);
}

#[test]
fn the_key_that_opened_a_window_closes_it_where_it_could_not_be_opened() {
    let (_t, mut app) = here();
    app.panel_action(Action::DiskUsage);
    assert!(app.du.is_some(), "{:?}", app.status);
    let _archive = in_archive_behind(&mut app);
    assert_eq!(app.why_not(Context::Panel, Action::DiskUsage), None);
    app.panel_action(Action::DiskUsage);
    assert!(app.du.is_none());
    assert!(app.why_not(Context::Panel, Action::DiskUsage).is_some());
}

/// The left panel moves into an archive while a window is open over it. The
/// archive's folder must outlive the panel.
fn in_archive_behind(app: &mut App) -> (TempDir, App) {
    let (t, mut other) = here();
    in_archive(&mut other, &t);
    std::mem::swap(&mut app.panels[0], &mut other.panels[0]);
    (t, other)
}

#[test]
fn a_refusal_is_not_hidden_by_the_failure_log() {
    for covers in [false, true] {
        let (t, mut app) = here();
        in_archive(&mut app, &t);
        if covers {
            app.toggle_panel_count();
        }
        app.panel_action(Action::FailureLog);
        assert!(app.faillog.is_some());
        app.panel_action(Action::Git);
        // beside the files the status line is there to read
        assert_eq!(app.faillog.is_none(), covers, "it would hide the reason");
        assert_eq!(app.status, app.why_not(Context::Panel, Action::Git));
        assert!(app.status.is_some() && app.git.is_none());
    }
}

#[test]
fn a_command_of_the_palette_that_was_refused_is_not_a_recent_one() {
    let (_t, mut app) = here();
    for (at, recent) in [("..", 0), ("f.txt", 1)] {
        app.dialog = None;
        cursor_to(&mut app, at);
        app.panel_action(Action::CommandPalette);
        app.palette = None;
        app.run_from_palette(Action::Copy);
        assert_eq!(app.palette_recent.len(), recent, "{at}");
    }
}

/// Windows reads `foo.` as `foo`: a program would start somewhere else.
#[cfg(windows)]
#[test]
fn a_folder_that_windows_misreads_starts_no_program() {
    let (_t, mut app) = here();
    cursor_to(&mut app, "f.txt");
    let starts = [
        Action::Subshell,
        Action::PanelShell,
        Action::OpenIde,
        Action::OpenTerminal,
        Action::Edit,
    ];
    let why = |app: &App, a| app.why_not(Context::Panel, a);
    for a in starts {
        assert_eq!(why(&app, a), None, "{a:?}");
    }
    app.panels[0].cwd = PathBuf::from(r"\\?\C:\nowhere\foo.");
    for a in starts {
        let said = why(&app, a).unwrap_or_default();
        assert!(said.contains("foo."), "{a:?}: {said}");
    }
}

#[test]
fn a_number_without_a_favorite_and_an_empty_undo_are_off() {
    let (_t, app) = here();
    let off = |a| app.why_not(Context::Panel, a).is_some();
    assert!(off(Action::Hotlist1) && off(Action::Undo) && off(Action::ShowFolder));
    assert!(!off(Action::Favorites) && !off(Action::Help) && !off(Action::Mkdir));
}

#[test]
fn enter_and_f3_on_a_link_in_an_archive_open_nothing_and_say_why() {
    with_lang(Lang::Ko, || {
        let (t, mut app) = here();
        let mut w = zip::ZipWriter::new(fs::File::create(t.path().join("a.zip")).unwrap());
        let o = zip::write::SimpleFileOptions::default();
        w.start_file("real.txt", o).unwrap();
        w.add_symlink("link", "real.txt", o).unwrap();
        w.finish().unwrap();
        app.panels[0].reload();
        cursor_to(&mut app, "a.zip");
        press(&mut app, KeyCode::Enter);
        settle(&mut app);
        cursor_to(&mut app, "link");
        for key in [KeyCode::Enter, KeyCode::F(3)] {
            app.status = None;
            press(&mut app, key);
            assert_eq!(app.status.as_deref(), Some("링크는 열지 않음"), "{key:?}");
            assert!(app.viewer.is_none(), "{key:?}");
        }
    });
}

// ---- something else than files on the other side (HDIR-559)

/// What takes the files of both panels.
const BOTH: [Action; 5] = [
    Action::Copy,
    Action::Move,
    Action::CompareFiles,
    Action::CompareDirs,
    Action::CompareChecksum,
];

/// Two folders with a file of the same name, both cursors on it.
fn two_folders() -> (TempDir, App) {
    let (t, mut app) = here();
    let other = t.path().join("adir").canonicalize().unwrap();
    fs::write(other.join("f.txt"), "x").unwrap();
    app.panels[1].cwd = other;
    app.panels[1].reload();
    for side in [1, 0] {
        app.active = side;
        cursor_to(&mut app, "f.txt");
    }
    draw_text(&mut app, 120, 30);
    (t, app)
}

fn off(app: &mut App, name: &str) {
    for action in BOTH {
        let why = app.why_not(Context::Panel, action).unwrap_or_default();
        assert!(
            why.contains("파일 패널이 아님") && why.contains(name),
            "{name} {action:?}: {why}"
        );
        app.status = None;
        app.panel_action(action);
        assert_eq!(app.status.as_ref(), Some(&why), "{action:?}");
        assert!(
            app.dialog.is_none() && app.compare.is_none(),
            "{name} {action:?}"
        );
    }
    // what needs this panel alone
    for action in [Action::Rename, Action::Delete, Action::Mkdir, Action::Pack] {
        assert_eq!(
            app.why_not(Context::Panel, action),
            None,
            "{name} {action:?}"
        );
    }
}

fn on(app: &App) {
    for action in BOTH {
        assert_eq!(app.why_not(Context::Panel, action), None, "{action:?}");
    }
}

#[test]
fn what_takes_both_panels_is_off_while_something_else_stands_there() {
    with_lang(Lang::Ko, || {
        let (_t, mut app) = two_folders();
        on(&app);
        app.panel_action(Action::QuickView);
        off(&mut app, "빠른 보기");
        app.panel_action(Action::QuickView);
        on(&app);

        let (_tx, rx) = std::sync::mpsc::channel();
        let log = app.panels[0].cwd.join("f.txt");
        let follower = crate::follow_src::Follower::detached(rx);
        app.follow = Some(crate::follow_view::FollowPane::with_follower(log, follower));
        off(&mut app, "로그");
        app.follow = None;
        on(&app);

        app.active = 1;
        enter_trash(&mut app);
        app.active = 0;
        off(&mut app, "휴지통");
    });
}

#[test]
fn the_shell_on_the_other_side_puts_them_off_until_it_is_hidden() {
    with_lang(Lang::Ko, || {
        let (_t, mut app) = two_folders();
        let (_seen, _) = super::shell_tests::fake_shell(&mut app);
        super::shell_tests::open(&mut app);
        // (its own menu has the panel's commands too)
        assert!(app.why_not(Context::Shell, Action::Copy).is_some());
        press(&mut app, KeyCode::Char('\\'));
        press(&mut app, KeyCode::Tab);
        off(&mut app, "셸 숨기고 하세요 (\\ ; 두 번)");
        // as it says
        super::shell_tests::keys(&mut app, "\\;");
        super::shell_tests::keys(&mut app, "\\;");
        assert!(app.shell_is_open(), "hidden, not ended");
        on(&app);
    });
}

/// Two files of this panel are compared without the other one.
#[test]
fn two_selected_files_are_compared_beside_a_quick_view() {
    let (_t, mut app) = two_folders();
    app.panel_action(Action::QuickView);
    app.panels[0].selected = ["f.txt", "g.txt"].iter().map(|&n| n.into()).collect();
    assert_eq!(app.why_not(Context::Panel, Action::CompareFiles), None);
}

/// With one panel on the screen the other is still where files go.
#[test]
fn one_panel_alone_still_copies_to_the_other() {
    let (_t, mut app) = two_folders();
    draw_text(&mut app, 60, 20);
    assert!(app.one_panel());
    on(&app);
    // a trash list there is as much out of sight as the files behind it, and
    // the question names the folder
    app.active = 1;
    enter_trash(&mut app);
    app.active = 0;
    draw_text(&mut app, 60, 20);
    for action in [Action::Copy, Action::Move] {
        assert_eq!(app.why_not(Context::Panel, action), None, "{action:?}");
    }
    // (there is no file of it to compare with)
    assert!(app.why_not(Context::Panel, Action::CompareFiles).is_some());
}

/// The info column offers what can be done, no more and no less.
#[test]
fn the_info_column_leaves_out_what_takes_both_panels() {
    with_lang(Lang::Ko, || {
        let (_t, mut app) = two_folders();
        draw_text(&mut app, 200, 60);
        let has = |app: &App, action| {
            let label = crate::leader::short_label(action);
            app.third_commands().iter().any(|(_, l)| *l == label)
        };
        for (quick, offered) in [(false, true), (true, false)] {
            app.quick_view = quick;
            for action in [Action::Copy, Action::Move] {
                assert_eq!(has(&app, action), offered, "{action:?}");
            }
            assert!(has(&app, Action::Rename));
        }
        // restoring from the trash needs nothing of the other side
        app.quick_view = false;
        enter_trash(&mut app);
        let before = app.third_commands();
        app.quick_view = true;
        assert_eq!(app.third_commands(), before);
        let restore = before.iter().any(|(_, l)| l == "복원");
        assert!(restore, "{before:?}");
    });
}

/// The key bar shows it before the key is pressed.
#[test]
fn copy_is_dim_beside_a_quick_view() {
    with_lang(Lang::En, || {
        let (_t, mut app) = two_folders();
        let theme = app.theme.clone();
        let dim = theme.faded(theme.fkey_label_fg, theme.fkey_label_bg);
        for (quick, faded) in [(false, false), (true, true)] {
            app.quick_view = quick;
            let buf = drawn(&mut app, 120, 30);
            for name in ["Copy", "Move"] {
                let inks = inks(&buf, find_text(&buf, name));
                assert_eq!(inks == [dim], faded, "{name} {quick}");
            }
        }
    });
}

/// A folder nobody sees is not what is suggested.
#[test]
fn archives_and_links_are_suggested_here_while_the_other_folder_is_covered() {
    let (_t, mut app) = two_folders();
    let (here, other) = (app.panels[0].cwd.clone(), app.panels[1].cwd.clone());
    let suggested = |app: &mut App, action| {
        app.panel_action(action);
        match app.dialog.take() {
            Some((_, PendingAction::Pack { dest_dir, .. })) => dest_dir,
            Some((_, PendingAction::MakeSymlink { dest_dir, .. })) => dest_dir,
            _ => panic!("{action:?}"),
        }
    };
    super::archive_app::make_zip(&here.join("a.zip"));
    app.panels[0].reload();
    for (quick, base_of) in [(false, &other), (true, &here)] {
        app.quick_view = quick;
        cursor_to(&mut app, "a.zip");
        app.panel_action(Action::Unpack);
        match app.dialog.take() {
            Some((_, PendingAction::Unpack { base, .. })) => assert_eq!(&base, base_of),
            _ => panic!("{:?}", app.status),
        }
    }
    cursor_to(&mut app, "f.txt");
    // (a panel makes no links on Windows)
    let link = cfg!(unix).then_some(Action::MakeSymlink);
    for action in [Action::Pack].into_iter().chain(link) {
        app.quick_view = false;
        assert_eq!(suggested(&mut app, action), other, "{action:?}");
        app.quick_view = true;
        assert_eq!(suggested(&mut app, action), here, "{action:?}");
    }
}

// ---- the trash view and the viewer

#[test]
fn the_trash_view_says_why_its_keys_do_nothing() {
    with_lang(Lang::Ko, || {
        let (_t, mut app) = here();
        enter_trash(&mut app);
        for a in [
            Action::Copy,
            Action::Delete,
            Action::EmptyTrash,
            Action::SelectAll,
            Action::ToggleSelect,
            Action::SelectOlder,
        ] {
            app.status = None;
            app.trash_action(a);
            assert_eq!(app.status.as_deref(), Some("휴지통이 비어 있음"), "{a:?}");
            assert!(app.dialog.is_none(), "{a:?}");
        }
        app.trash_action(Action::Mkdir);
        assert_eq!(app.status.as_deref(), Some("휴지통에서는 사용할 수 없음"));
        // read again, or that failed: not the same as empty
        app.trash_views[0].as_mut().unwrap().loading = true;
        for a in [Action::Copy, Action::Delete, Action::EmptyTrash] {
            let why = app.why_not(Context::Trash, a);
            assert_eq!(why.as_deref(), Some("휴지통 읽는 중…"), "{a:?}");
        }
        assert_eq!(app.why_not(Context::Trash, Action::Cancel), None);
    });
}

#[test]
fn what_the_trash_listed_can_be_taken_while_it_is_read_again() {
    let (_t, mut app, fake) = fixture_trash();
    let file = app.panels[0].cwd.join("f.txt");
    trash_files(&fake, &[file]);
    enter_trash(&mut app);
    let view = app.trash_views[0].as_mut().unwrap();
    assert_eq!(view.entries.len(), 1);
    let off = |app: &App, a| app.why_not(Context::Trash, a).is_some();
    let states: [(bool, Option<&str>); 2] = [(true, None), (false, Some("unreadable"))];
    for (loading, error) in states {
        let view = app.trash_views[0].as_mut().unwrap();
        view.loading = loading;
        view.error = error.map(String::from);
        for a in [Action::Copy, Action::Delete, Action::ToggleSelect] {
            assert!(!off(&app, a), "{a:?} {error:?}");
        }
        // these take all there is, or judge all
        assert!(off(&app, Action::EmptyTrash) && off(&app, Action::SelectOlder));
    }
}

#[test]
fn the_viewer_says_why_its_keys_do_nothing() {
    let (_t, mut app) = here();
    open_view(&mut app, "f.txt");
    settle_view(&mut app);
    let off = |app: &App, a| app.why_not(Context::Viewer, a).is_some();
    let read = std::mem::replace(
        &mut app.viewer.as_mut().unwrap().content,
        crate::viewer::Content::Loading,
    );
    let loading = crate::i18n::t("아직 읽는 중", "Still being read");
    for a in [Action::Search, Action::ToggleJson, Action::FollowFilter] {
        let why = app.why_not(Context::Viewer, a);
        assert_eq!(why.as_deref(), Some(loading), "{a:?}");
    }
    app.viewer.as_mut().unwrap().content = read;
    assert!(off(&app, Action::SearchNext) && off(&app, Action::ToggleMarkdown));
    assert!(!off(&app, Action::Search) && !off(&app, Action::Edit));
    assert!(!off(&app, Action::ToggleJson) && !off(&app, Action::FollowFilter));
    app.status = None;
    app.viewer_action(Action::ToggleMarkdown);
    assert_eq!(
        app.status,
        app.why_not(Context::Viewer, Action::ToggleMarkdown)
    );
    assert!(app.viewer.is_some());
}

// ---- how it looks

fn drawn(app: &mut App, w: u16, h: u16) -> Buffer {
    let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
    t.draw(|f| app.draw(f)).unwrap();
    t.backend().buffer().clone()
}

/// The colours of the letters at `place`.
fn inks(buf: &Buffer, place: Rect) -> Vec<Color> {
    let mut out: Vec<Color> = place
        .positions()
        .filter(|&p| buf[p].symbol().trim() != "")
        .map(|p| buf[p].fg)
        .collect();
    out.dedup();
    out
}

fn line(buf: &Buffer, y: u16) -> String {
    let w = buf.area.width;
    crate::leader_table::squeeze(&(0..w).map(|x| buf[(x, y)].symbol()).collect::<String>())
}

/// Where `text` stands on the screen.
fn find_text(buf: &Buffer, text: &str) -> Rect {
    let (w, h) = (buf.area.width, buf.area.height);
    let n = text.chars().count() as u16;
    for y in 0..h {
        for x in 0..w.saturating_sub(n) {
            let here: String = (x..x + n).map(|x| buf[(x, y)].symbol()).collect();
            if here == text {
                return Rect::new(x, y, n, 1);
            }
        }
    }
    panic!("{text:?} is not on the screen");
}

fn faded(app: &App) -> Color {
    app.theme.faded(app.theme.dialog_fg, app.theme.dialog_bg)
}

#[test]
fn the_leader_menu_dims_what_does_nothing_and_says_why_under_the_cursor() {
    with_lang(Lang::En, || {
        // the table, and the compact list of a small screen (the key bar has
        // `4Edit`, without a blank)
        for (w, h) in [(100, 40), (60, 14)] {
            let (_t, mut app) = here();
            press(&mut app, KeyCode::Char('\\'));
            let buf = drawn(&mut app, w, h);
            let dim = faded(&app);
            assert_eq!(inks(&buf, find_text(&buf, " Edit")), [dim], "{w}x{h}");
            assert_ne!(inks(&buf, find_text(&buf, " Mkdir")), [dim], "{w}x{h}");
            let menu_at = find_text(&buf, " Edit");
            // F1, F2 and so on: the second entry is `Rename`
            press(&mut app, KeyCode::Down);
            press(&mut app, KeyCode::Home);
            press(&mut app, KeyCode::Right);
            let buf = drawn(&mut app, w, h);
            let text: Vec<String> = (0..h).map(|y| line(&buf, y)).collect();
            assert!(
                text.iter()
                    .any(|l| l.contains("Put the cursor on a file or folder")),
                "{w}x{h}: {text:#?}"
            );
            assert_eq!(find_text(&buf, " Edit"), menu_at, "the box stays");
            // on a file all of them work
            press(&mut app, KeyCode::Esc);
            cursor_to(&mut app, "f.txt");
            press(&mut app, KeyCode::Char('\\'));
            let buf = drawn(&mut app, w, h);
            assert_ne!(inks(&buf, find_text(&buf, " Edit")), [dim], "{w}x{h}");
        }
    });
}

#[test]
fn a_dim_leader_entry_says_why_when_it_is_pressed() {
    let (_t, mut app) = here();
    for path in ["5", "xs", "g1"] {
        app.status = None;
        press(&mut app, KeyCode::Char('\\'));
        type_str(&mut app, path);
        assert!(app.status.is_some(), "{path}");
        assert!(app.leader.is_none() && app.dialog.is_none(), "{path}");
    }
}

#[test]
fn the_f9_menu_dims_and_says_why() {
    with_lang(Lang::En, || {
        let (_t, mut app) = here();
        app.panel_action(Action::Menu);
        let buf = drawn(&mut app, 80, 40);
        let dim = faded(&app);
        assert_eq!(inks(&buf, find_text(&buf, "Compare files")), [dim]);
        assert_ne!(inks(&buf, find_text(&buf, "Compare folders")), [dim]);
        let row = app.menu.as_ref().unwrap().menu.items.iter();
        let row = row
            .clone()
            .position(|i| i.starts_with("Rename many"))
            .unwrap();
        app.menu.as_mut().unwrap().menu.cursor = row;
        let buf = drawn(&mut app, 80, 40);
        let shown = (0..40).any(|y| line(&buf, y).contains("Nothing chosen"));
        assert!(shown);
        press(&mut app, KeyCode::Enter);
        assert!(app.menu.is_none() && app.rename.is_none());
        assert_eq!(app.status, app.why_not(Context::Panel, Action::MultiRename));
    });
}

#[test]
fn the_palette_dims_and_says_why() {
    with_lang(Lang::En, || {
        let (_t, mut app) = here();
        app.panel_action(Action::CommandPalette);
        type_str(&mut app, "multi_rename");
        let buf = drawn(&mut app, 100, 30);
        assert!((0..30).any(|y| line(&buf, y).contains("Nothing chosen")));
        press(&mut app, KeyCode::Enter);
        assert!(app.rename.is_none());
        assert!(app.status.as_ref().unwrap().starts_with("Nothing chosen"));
        app.panel_action(Action::CommandPalette);
        type_str(&mut app, "re");
        press(&mut app, KeyCode::Down);
        let off: Vec<Action> = {
            drawn(&mut app, 100, 30);
            let p = app.palette.as_ref().unwrap();
            p.off.iter().map(|(a, _)| *a).collect()
        };
        assert!(off.contains(&Action::Rename) && !off.contains(&Action::Mkdir));
    });
}

#[test]
fn the_key_bar_dims_what_does_nothing() {
    with_lang(Lang::En, || {
        for mode in [Mode::Classic, Mode::Dev] {
            let (_t, mut app) = here();
            app.set_mode(mode);
            let theme = app.theme.clone();
            let dim = theme.faded(theme.fkey_label_fg, theme.fkey_label_bg);
            let buf = drawn(&mut app, 100, 30);
            let bar = |buf: &Buffer, name: &str| inks(buf, find_text(buf, name));
            assert_eq!(bar(&buf, "Edit"), [dim], "{mode:?}");
            assert_ne!(bar(&buf, "Mkdir"), [dim], "{mode:?}");
            cursor_to(&mut app, "f.txt");
            let buf = drawn(&mut app, 100, 30);
            assert_ne!(bar(&buf, "Edit"), [dim], "{mode:?}");
        }
    });
}

#[test]
fn the_list_of_a_held_key_dims_what_does_nothing() {
    with_lang(Lang::En, || {
        let (_t, mut app) = here();
        // a chord nothing is bound to shows the list
        press_mods(&mut app, KeyCode::Char('\u{b5}'), KeyModifiers::CONTROL);
        let buf = drawn(&mut app, 120, 40);
        let label = crate::screen::action_label(Action::MultiRename);
        let label: String = label.chars().take(8).collect();
        assert_eq!(inks(&buf, find_text(&buf, &label)), [faded(&app)]);
    });
}

#[test]
fn the_help_page_dims_what_does_nothing_and_says_what_dim_means() {
    with_lang(Lang::Ko, || {
        let (_t, mut app) = here();
        app.panel_action(Action::Help);
        let rows = |app: &App| -> Vec<(String, bool)> {
            let sections = app.page_tables_for_tests();
            sections
                .into_iter()
                .flat_map(|s| s.rows)
                .filter_map(|r| match r {
                    crate::help_table::Row::Pair { key, off, .. } => Some((key, off)),
                    _ => None,
                })
                .collect()
        };
        let all = rows(&app);
        let of = |all: &[(String, bool)], key: &str| {
            all.iter()
                .find(|(k, _)| k == key)
                .unwrap_or_else(|| panic!("{key}"))
                .1
        };
        assert!(of(&all, "\\ 5") && of(&all, "\\ x s") && !of(&all, "\\ 7"));
        assert!(page_text(&app).contains("흐린 항목"));
        press(&mut app, KeyCode::Esc);
        // the keys of other screens are not about the panels
        cursor_to(&mut app, "f.txt");
        let all = rows(&app);
        assert!(!of(&all, "\\ 5") && !of(&all, "\\ 4"));
    });
}

#[test]
fn the_faded_colour_is_readable_and_weaker_in_every_theme() {
    use crate::compare_view::contrast;
    for name in crate::theme::builtin_names() {
        let theme = crate::theme::builtin(name).unwrap();
        for theme in [theme.clone(), theme.to_256()] {
            for (fg, bg) in [
                (theme.dialog_fg, theme.dialog_bg),
                (theme.fg, theme.bg),
                (theme.fkey_label_fg, theme.fkey_label_bg),
                // (Classic mode, as it is drawn there)
                (theme.key_fg_on(theme.fkey_label_bg), theme.fkey_label_bg),
                (theme.fkey_num_fg, theme.fkey_num_bg),
            ] {
                let off = theme.faded(fg, bg);
                let on = |a, b| contrast(a, b).unwrap();
                let (full, dim) = (on(fg, bg), on(off, bg));
                let what = format!("{name}: {fg:?} on {bg:?}: {off:?} {dim:.1} of {full:.1}");
                assert!((1.8..=3.2).contains(&dim), "{what}");
                // and no one takes it for the text beside it
                assert!(on(off, fg) >= 1.8, "{what}: {:.1}", on(off, fg));
            }
        }
    }
}
