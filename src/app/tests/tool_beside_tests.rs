//! HDIR-430: a tool window stands in the other panel's place, and the files
//! beside it can have the keys.

use super::*;
use ratatui::crossterm::event::{MouseButton, MouseEvent, MouseEventKind};

const W: u16 = 120;
const H: u16 = 40;

/// Every window, as a table: `kind` is open beside the left panel and has the
/// keys.
fn each(f: impl Fn(Kind, &mut Env)) {
    with_lang(Lang::Ko, || {
        for kind in Kind::ALL {
            let mut e = open_at(kind, W, H);
            draw_text(&mut e.app, W, H);
            f(kind, &mut e);
        }
    });
}

/// Columns `from..to` of the screen, a line each.
fn cols(app: &mut App, w: u16, h: u16, from: usize, to: usize) -> String {
    rows(&draw_text(app, w, h))
        .iter()
        .map(|r| {
            let part = r.iter().take(to.min(r.len())).skip(from);
            part.filter(|c| **c != '\0').collect::<String>() + "\n"
        })
        .collect()
}

fn mouse(app: &mut App, kind: MouseEventKind, column: u16, row: u16) {
    advance(1000);
    draw_text(app, W, H);
    app.handle_event(ratatui::crossterm::event::Event::Mouse(MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    }));
}

const CLICK: MouseEventKind = MouseEventKind::Down(MouseButton::Left);

#[test]
fn it_stands_in_the_other_half_on_either_side_and_gives_it_back() {
    for left_active in [true, false] {
        each(|kind, e| {
            e.app.close_tool(kind);
            e.app.active = usize::from(!left_active);
            // (a name of that folder alone)
            let files = if left_active { "SubDir" } else { "3B" };
            let before = draw_text(&mut e.app, W, H);
            e.app.panel_action(action(kind));
            settle(&mut e.app);
            let (tool, side) = if left_active {
                (60..120, 0..60)
            } else {
                (0..60, 60..120)
            };
            let there = cols(&mut e.app, W, H, tool.start, tool.end);
            let here = cols(&mut e.app, W, H, side.start, side.end);
            assert!(
                there.contains('┌') && there.contains('┘'),
                "{kind:?}\n{there}"
            );
            assert!(here.contains(files), "{kind:?}: the files\n{here}");
            assert!(!here.contains('┌'), "{kind:?}: only its half\n{here}");
            press(&mut e.app, KeyCode::Char('q'));
            // (the window may have said something on the status line)
            e.app.status = None;
            let after = draw_text(&mut e.app, W, H);
            assert_eq!(after.lines().nth(5), before.lines().nth(5), "{kind:?}");
        });
    }
}

#[test]
fn tab_and_the_arrows_go_between_the_window_and_the_files() {
    each(|kind, e| {
        for (to_files, back) in [
            (KeyCode::Tab, KeyCode::Tab),
            (KeyCode::Left, KeyCode::Right),
        ] {
            assert_eq!(e.app.tool_window(), Some(kind));
            press(&mut e.app, to_files);
            assert_eq!(e.app.tool_window(), None, "{kind:?} {to_files:?}");
            assert_eq!(e.app.tool_beside(), Some(kind), "{kind:?}: still there");
            // the files take the keys
            press(&mut e.app, KeyCode::Home);
            press(&mut e.app, KeyCode::Down);
            assert_eq!(e.app.panels[0].cursor, 1, "{kind:?}");
            let foot = cols(&mut e.app, W, H, 60, 120);
            assert!(foot.contains("창으로"), "{kind:?}: the way back\n{foot}");
            press(&mut e.app, back);
            assert_eq!(e.app.tool_window(), Some(kind), "{kind:?} {back:?}");
            press(&mut e.app, KeyCode::Down);
            assert_eq!(e.app.panels[0].cursor, 1, "{kind:?}: not the files'");
            let foot = cols(&mut e.app, W, H, 60, 120);
            assert!(foot.contains("Tab 파일"), "{kind:?}\n{foot}");
            assert!(foot.contains("닫기"), "{kind:?}\n{foot}");
        }
    });
}

/// HDIR-559: the folder behind the window is not where files go.
#[test]
fn nothing_is_copied_from_the_files_beside_a_window() {
    each(|kind, e| {
        press(&mut e.app, KeyCode::Tab);
        press(&mut e.app, KeyCode::End);
        for action in [Action::Copy, Action::Move] {
            e.app.status = None;
            e.app.panel_action(action);
            let said = e.app.status.clone().unwrap_or_default();
            assert!(
                said.contains("파일 패널이 아님"),
                "{kind:?} {action:?}: {said}"
            );
            assert!(said.contains(kind.name()), "{kind:?}: {said}");
            assert!(e.app.dialog.is_none(), "{kind:?} {action:?}");
        }
        e.app.close_tool(kind);
        assert_eq!(
            e.app.why_not(Context::Panel, Action::Copy),
            None,
            "{kind:?}"
        );
    });
}

#[test]
fn a_filter_that_is_typed_ends_with_tab_and_stays() {
    each(|kind, e| {
        if !has_filter(kind) {
            return;
        }
        type_text(&mut e.app, "/s");
        press(&mut e.app, KeyCode::Tab);
        assert_eq!(e.app.tool_window(), None, "{kind:?}");
        assert_eq!(filter_of(&e.app, kind), "s", "{kind:?}");
        press(&mut e.app, KeyCode::Down);
        press(&mut e.app, KeyCode::Tab);
        assert!(!e.app.pane_typing(), "{kind:?}");
    });
}

#[test]
fn the_frame_shows_who_has_the_keys() {
    each(|kind, e| {
        let corner = |app: &mut App| {
            let mut t = Terminal::new(TestBackend::new(W, H)).unwrap();
            t.draw(|f| app.draw(f)).unwrap();
            let buf = t.backend().buffer();
            let y = (0..H).find(|&y| buf[(119, y)].symbol() == "┐").unwrap();
            buf[(119, y)].fg
        };
        let theme = (e.app.theme.border_active, e.app.theme.border);
        assert_eq!(corner(&mut e.app), theme.0, "{kind:?}");
        press(&mut e.app, KeyCode::Tab);
        assert_eq!(corner(&mut e.app), theme.1, "{kind:?}");
    });
}

#[test]
fn q_on_the_files_closes_it_and_not_hdir() {
    each(|kind, e| {
        press(&mut e.app, KeyCode::Tab);
        press(&mut e.app, KeyCode::Char('q'));
        assert_eq!(e.app.tool_open(), None, "{kind:?}");
        assert!(e.app.running && e.app.dialog.is_none(), "{kind:?}");
    });
}

#[test]
fn its_key_goes_to_it_from_the_files_and_closes_it_from_there() {
    each(|kind, e| {
        press(&mut e.app, KeyCode::Tab);
        e.app.panel_action(action(kind));
        assert_eq!(e.app.tool_window(), Some(kind), "{kind:?}: back to it");
        e.app.panel_action(action(kind));
        assert_eq!(e.app.tool_open(), None, "{kind:?}: closed");
    });
}

#[test]
fn from_files_elsewhere_the_key_opens_it_for_that_place() {
    with_lang(Lang::Ko, || {
        let other = tempfile::tempdir().unwrap();
        let there = fs::canonicalize(other.path()).unwrap();
        let mut e = open_at(Kind::DiskUsage, W, H);
        // a folder inside what it measured: it is about that too
        e.app.panels[0].cwd.push("sub");
        press(&mut e.app, KeyCode::Tab);
        e.app.panel_action(Action::DiskUsage);
        assert_eq!(e.app.tool_window(), Some(Kind::DiskUsage));
        assert_eq!(e.app.du.as_ref().unwrap().root, src_dir(&e));
        press(&mut e.app, KeyCode::Tab);
        e.app.panels[0].cwd = there.clone();
        e.app.panel_action(Action::DiskUsage);
        assert_eq!(e.app.tool_window(), Some(Kind::DiskUsage));
        assert_eq!(e.app.du.as_ref().unwrap().root, there);

        let mut e = open_at(Kind::Git, W, H);
        press(&mut e.app, KeyCode::Tab);
        e.app.panels[0].cwd.push("sub");
        e.app.panel_action(Action::Git);
        let top = e.app.git.as_ref().unwrap().top().cloned();
        assert!(top.is_some(), "the same pane, read before");
        press(&mut e.app, KeyCode::Tab);
        e.app.panels[0].cwd = there.clone();
        e.app.panel_action(Action::Git);
        settle(&mut e.app);
        assert_eq!(e.app.git.as_ref().unwrap().top(), None, "no repository");
    });
}

#[test]
fn one_panel_and_a_small_screen_have_it_over_the_files_with_the_keys() {
    each(|kind, e| {
        press(&mut e.app, KeyCode::Tab);
        // the screen gets narrow while the files have the keys
        draw_text(&mut e.app, 79, 30);
        assert_eq!(e.app.tool_window(), Some(kind), "{kind:?}: over them");
        assert_eq!(e.app.tool_beside(), None, "{kind:?}");
        draw_text(&mut e.app, W, H);
        assert_eq!(e.app.tool_window(), Some(kind), "{kind:?}: it keeps them");
        assert_eq!(e.app.tool_beside(), Some(kind), "{kind:?}");
        press(&mut e.app, KeyCode::Tab);
        e.app.toggle_panel_count();
        let text = draw_text(&mut e.app, W, H);
        assert_eq!(e.app.tool_window(), Some(kind), "{kind:?}: one panel");
        assert!(rows(&text)[2][6] == '┌', "{kind:?}\n{text}");
    });
}

#[test]
fn what_opens_from_the_files_takes_its_place() {
    each(|kind, e| {
        for other in Kind::ALL.into_iter().filter(|k| *k != kind) {
            press(&mut e.app, KeyCode::Tab);
            e.app.panel_action(action(other));
            assert_eq!(e.app.tool_open(), Some(other), "from {kind:?}");
            assert_eq!(e.app.tool_window(), Some(other), "from {kind:?}");
            let open = [
                e.app.du.is_some(),
                e.app.faillog.is_some(),
                e.app.journal_win.is_some(),
                e.app.setting_win.is_some(),
                e.app.monitor.is_some(),
                e.app.docker.is_some(),
                e.app.services.is_some(),
                e.app.packages.is_some(),
                e.app.cron.is_some(),
                e.app.env.is_some(),
                e.app.companion.is_some(),
                e.app.git.is_some(),
                e.app.plugin.is_some(),
                e.app.wiki_win.is_some(),
                e.app.recipes.is_some(),
            ];
            assert_eq!(open.iter().filter(|o| **o).count(), 1, "{kind:?} {other:?}");
            press(&mut e.app, KeyCode::Tab);
            e.app.panel_action(action(kind));
        }
    });
}

#[test]
fn what_cannot_open_leaves_it_there_and_says_why() {
    each(|kind, e| {
        press(&mut e.app, KeyCode::Tab);
        // the cursor is on a folder
        let at = |f: &crate::panel::Entry| f.name == "sub";
        e.app.panels[0].cursor = e.app.panels[0].entries.iter().position(at).unwrap();
        e.app.panel_action(Action::FollowLog);
        assert_eq!(e.app.tool_beside(), Some(kind));
        assert!(e.app.status.is_some(), "{kind:?}");
        let text = draw_text(&mut e.app, W, H);
        let why = e.app.status.clone().unwrap();
        assert!(
            text.contains(why.split(' ').next().unwrap()),
            "{kind:?} {why}\n{text}"
        );
    });
}

/// Its key would open it anew for a server that is gone, or, for Git, for any
/// server: what is refused then leaves the window as it is, and its key still
/// closes it from there.
#[test]
fn from_files_where_it_cannot_open_its_key_says_why() {
    each(|kind, e| {
        // these are about no panel
        if matches!(
            kind,
            Kind::Monitor | Kind::FailureLog | Kind::Journal | Kind::Settings | Kind::Recipes
        ) {
            return;
        }
        for alive in [false, true] {
            if alive && kind != Kind::Git {
                continue;
            }
            press(&mut e.app, KeyCode::Tab);
            super::super::why_not::server(&mut e.app, 0, alive);
            // a folder that is there on this computer too
            e.app.panels[0].cwd = src_dir(e);
            assert!(
                e.app.why_not(Context::Panel, action(kind)).is_some(),
                "{kind:?}: dim in the menus"
            );
            e.app.panel_action(action(kind));
            assert_eq!(e.app.tool_beside(), Some(kind));
            assert_eq!(e.app.tool_window(), None, "{kind:?}: the files' keys");
            assert!(e.app.status.is_some(), "{kind:?}: why");
            press(&mut e.app, KeyCode::Tab);
        }
        assert_eq!(e.app.why_not(Context::Panel, action(kind)), None);
        e.app.panel_action(action(kind));
        assert_eq!(e.app.tool_open(), None, "{kind:?}: closed");
    });
}

#[test]
fn the_quick_view_and_the_info_column_make_way() {
    each(|kind, e| {
        assert!(e.app.other_panel_hidden(), "{kind:?}");
        press(&mut e.app, KeyCode::Tab);
        e.app.quick_view = true;
        assert!(!e.app.quick_live(), "{kind:?}");
        draw_text(&mut e.app, 200, 50);
        assert_eq!(e.app.third_width_now(), 0, "{kind:?}");
        e.app.close_tool(kind);
        assert!(e.app.quick_live(), "{kind:?}: back");
    });
}

#[test]
fn the_mouse_brings_the_keys_and_the_wheel_leaves_them() {
    each(|kind, e| {
        mouse(&mut e.app, CLICK, 10, 6);
        assert_eq!(e.app.tool_window(), None, "{kind:?}: a press on the files");
        assert_eq!(e.app.tool_beside(), Some(kind), "{kind:?}");
        mouse(&mut e.app, MouseEventKind::ScrollDown, 90, 6);
        assert_eq!(e.app.tool_window(), None, "{kind:?}: the wheel");
        mouse(&mut e.app, CLICK, 90, 30);
        assert_eq!(e.app.tool_window(), Some(kind), "{kind:?}: a press on it");
    });
}

#[test]
fn the_wheel_turns_the_list_it_is_over_and_not_the_files() {
    with_lang(Lang::Ko, || {
        let mut e = open_at(Kind::Packages, W, H);
        let name = |app: &App| {
            let p = app.packages.as_ref().unwrap();
            p.current().map(|p| p.name.clone())
        };
        press(&mut e.app, KeyCode::Tab);
        let (before, files) = (name(&e.app), e.app.panels[0].cursor);
        mouse(&mut e.app, MouseEventKind::ScrollDown, 90, 5);
        assert_ne!(name(&e.app), before, "a row further");
        assert_eq!(e.app.panels[0].cursor, files);
    });
}

#[test]
fn a_log_inside_it_keeps_the_arrows_and_gives_the_keys_with_tab() {
    with_lang(Lang::Ko, || {
        for kind in LOG_KINDS {
            let (mut e, _child) = log_at(kind, W, H, 200);
            for key in [KeyCode::Left, KeyCode::Right] {
                press(&mut e.app, key);
                assert_eq!(e.app.tool_window(), Some(kind), "{kind:?} {key:?}");
            }
            press(&mut e.app, KeyCode::Tab);
            assert_eq!(e.app.tool_window(), None, "{kind:?}");
            assert!(e.app.open_tool_log().is_some(), "{kind:?}: it goes on");
            let text = cols(&mut e.app, W, H, 60, 120);
            assert!(text.contains("line-199"), "{kind:?}\n{text}");
            // the wheel turns the log, not the list below it
            for _ in 0..3 {
                mouse(&mut e.app, MouseEventKind::ScrollUp, 90, 12);
            }
            let text = cols(&mut e.app, W, H, 60, 120);
            assert!(!text.contains("line-199"), "{kind:?}\n{text}");
            assert_eq!(e.app.tool_window(), None, "{kind:?}");
            // the leader key is the files'
            press(&mut e.app, KeyCode::Char('\\'));
            let ctx = e.app.leader.as_ref().map(|(ctx, _)| *ctx);
            assert_eq!(ctx, Some(Context::Panel), "{kind:?}");
            press(&mut e.app, KeyCode::Esc);
            press(&mut e.app, KeyCode::Tab);
            assert_eq!(e.app.tool_window(), Some(kind), "{kind:?}");
            press(&mut e.app, KeyCode::Esc);
            assert!(e.app.open_tool_log().is_none(), "{kind:?}: to the list");
        }
    });
}

#[test]
fn going_to_a_file_leaves_it_beside_the_files() {
    with_lang(Lang::Ko, || {
        let mut e = open_at(Kind::Git, W, H);
        press(&mut e.app, KeyCode::Char('o'));
        panel_loaded(&mut e.app);
        assert_eq!(e.app.tool_window(), None, "the keys are the files'");
        assert_eq!(e.app.tool_beside(), Some(Kind::Git));
        let at = e.app.panels[0].current().map(|f| f.name.clone());
        assert_eq!(at.as_deref(), Some("a.txt"));

        let mut e = du_in_sub();
        press(&mut e.app, KeyCode::Char('o'));
        panel_loaded(&mut e.app);
        assert_eq!(e.app.tool_beside(), Some(Kind::DiskUsage));
        assert_eq!(e.app.tool_window(), None);
    });
}

#[test]
fn git_sees_what_a_job_did_to_the_files_beside_it() {
    with_lang(Lang::Ko, || {
        let mut e = open_at(Kind::Git, W, H);
        press(&mut e.app, KeyCode::Tab);
        assert!(!cols(&mut e.app, W, H, 60, 120).contains("later.txt"));
        write(e.src.path(), "later.txt", "x");
        e.app.disk_changed();
        settle(&mut e.app);
        let git = cols(&mut e.app, W, H, 60, 120);
        assert!(git.contains("later.txt"), "{git}");
        assert_eq!(e.app.tool_window(), None, "the keys stay");
    });
}

#[test]
fn the_smallest_half_shows_what_each_window_is_about() {
    with_lang(Lang::Ko, || {
        for (kind, want) in [
            (Kind::Git, "a.txt"),
            (Kind::Cron, "1 * * * *"),
            (Kind::Env, "API_KEY"),
            (Kind::Companion, "lazygit"),
            (Kind::Docker, "web"),
            (Kind::Services, "ssh"),
            (Kind::Packages, "wget"),
            (Kind::DiskUsage, "sub"),
            (Kind::FailureLog, "copy a"),
            (Kind::Settings, "언어"),
            (Kind::Plugin, "plug-title"),
        ] {
            let mut e = open_at(kind, 80, 24);
            assert_eq!(e.app.tool_beside(), Some(kind));
            let half = cols(&mut e.app, 80, 24, 40, 80);
            assert!(half.contains(want), "{kind:?}\n{half}");
            assert!(half.contains("Tab 파일"), "{kind:?}\n{half}");
        }
    });
}
