//! HDIR-335: the six tool windows are windows over both panels. One table of
//! them, and what each must do.

use super::job_window::{Gate, advance, fake_mono, tick_until, wait_reached};
use super::*;
use crate::cron_run::fake::Fake as FakeCron;
use crate::docker_run::fake::Fake as FakeDocker;
use crate::git_run::testrepo::{commit_all, reader, repo, write};
use crate::i18n::{Lang, with_lang};
use crate::monitor_view::Tab as MonitorTab;
use crate::services_run::fake::Fake as FakeSystemd;
use crate::toolwin::Kind;

const AFTER: u64 = 500;

/// Both panels in temporary folders (the left one a repository with history
/// and a folder to descend into), and fakes for everything else.
struct Env {
    src: TempDir,
    _dst: TempDir,
    _backups: TempDir,
    docker: Arc<FakeDocker>,
    services: Arc<FakeSystemd>,
    app: App,
}

fn env() -> Env {
    let src = repo().expect("git is needed");
    let d = src.path();
    write(d, "a.txt", "A");
    write(d, "b.txt", "B");
    write(d, "sub/deep.txt", "deep");
    commit_all(d, "one");
    write(d, "a.txt", "AA");
    let dst = tempfile::tempdir().unwrap();
    fs::write(dst.path().join("b.txt"), "OLD").unwrap();
    let backups = tempfile::tempdir().unwrap();
    let docker = FakeDocker::listing(&format!(
        "{{\"ID\":\"{}\",\"Names\":\"web\",\"Image\":\"nginx\",\"State\":\"running\",\"Status\":\"Up\"}}\n",
        "a".repeat(12)
    ));
    let services = FakeSystemd::listing("ssh.service loaded active running Secure Shell\n");
    let mut app = App::new(d.to_path_buf(), dst.path().to_path_buf());
    app.git_reader = Some(Arc::new(reader()));
    app.cron_local = Some(FakeCron::with("1 * * * * a\n"));
    app.cron_backups = Some(backups.path().to_path_buf());
    app.docker_local = Some(docker.clone());
    app.services_local = Some(services.clone());
    app.monitor_tab = MonitorTab::Processes;
    app.mono = fake_mono;
    app.ask_guard = Duration::from_millis(400);
    app.ask_idle = Some(Duration::from_secs(1));
    app.job_window_after = Some(Duration::from_millis(AFTER));
    Env {
        src,
        _dst: dst,
        _backups: backups,
        docker,
        services,
        app,
    }
}

fn action(kind: Kind) -> Action {
    match kind {
        Kind::Git => Action::Git,
        Kind::Cron => Action::Cron,
        Kind::Docker => Action::Docker,
        Kind::Services => Action::Services,
        Kind::Monitor => Action::Monitor,
        Kind::DiskUsage => Action::DiskUsage,
    }
}

fn loading(app: &App) -> bool {
    app.docker.as_ref().is_some_and(|p| p.loading())
        || app.services.as_ref().is_some_and(|p| p.loading())
        || app.cron.as_ref().is_some_and(|p| p.loading())
        || app.git.as_ref().is_some_and(|p| p.loading())
        || app.du.as_ref().is_some_and(DuPane::running)
}

fn settle(app: &mut App) {
    tick_until(app, "the window has read", |a| !loading(a));
}

/// A screen of `w` x `h` with the window of `kind` on it.
fn open_at(kind: Kind, w: u16, h: u16) -> Env {
    let mut e = env();
    draw_text(&mut e.app, w, h);
    e.app.panel_action(action(kind));
    settle(&mut e.app);
    assert_eq!(e.app.tool_window(), Some(kind));
    e
}

fn full_by_default(kind: Kind) -> bool {
    matches!(kind, Kind::Git | Kind::Cron | Kind::Docker)
}

/// The windows with a filter. Cron and disk usage have none.
fn has_filter(kind: Kind) -> bool {
    !matches!(kind, Kind::Cron | Kind::DiskUsage)
}

/// Goes into the window's inner view; false: it has none. Docker and
/// services: the logs. Git: a commit. Disk usage: a folder. Cron: the form.
fn enter_inner(e: &mut Env, kind: Kind) -> bool {
    match kind {
        Kind::Docker | Kind::Services => {
            let child = match kind {
                Kind::Docker => e.docker.streams.child(),
                _ => e.services.streams.child(),
            };
            std::mem::forget(child);
            press(&mut e.app, KeyCode::Enter);
        }
        Kind::Git => {
            press(&mut e.app, KeyCode::Char('h'));
            settle(&mut e.app);
            press(&mut e.app, KeyCode::Enter);
            settle(&mut e.app);
        }
        Kind::DiskUsage => {
            // the biggest comes first: `.git`, a folder
            press(&mut e.app, KeyCode::Home);
            press(&mut e.app, KeyCode::Enter);
            settle(&mut e.app);
        }
        Kind::Cron => press(&mut e.app, KeyCode::Char('a')),
        Kind::Monitor => return false,
    }
    assert!(inside(e, kind), "{kind:?}: no inner view");
    true
}

fn inside(e: &mut Env, kind: Kind) -> bool {
    match kind {
        Kind::Docker | Kind::Services => e.app.follow.is_some(),
        Kind::Git => draw_text(&mut e.app, 120, 40).contains("Esc 뒤로"),
        Kind::DiskUsage => e.app.du.as_ref().is_some_and(|p| p.root != e.src.path()),
        Kind::Cron => e.app.cron_form.is_some(),
        Kind::Monitor => false,
    }
}

fn filter_of(app: &App, kind: Kind) -> String {
    match kind {
        Kind::Docker => app.docker.as_ref().unwrap().filter().to_string(),
        Kind::Services => app.services.as_ref().unwrap().filter().to_string(),
        Kind::Monitor => app.monitor.as_ref().unwrap().filter().to_string(),
        Kind::Git => app.git.as_ref().unwrap().filter().to_string(),
        Kind::Cron | Kind::DiskUsage => String::new(),
    }
}

#[test]
fn toolwin_table_default_size_at_120x40_and_79x30() {
    with_lang(Lang::Ko, || {
        for kind in Kind::ALL {
            let e = open_at(kind, 120, 40);
            assert_eq!(e.app.tool_full(), full_by_default(kind), "{kind:?} at 120");
            let e = open_at(kind, 79, 30);
            assert!(e.app.tool_full(), "{kind:?} at 79");
        }
    });
}

#[test]
fn toolwin_table_f_toggles_and_the_size_is_remembered() {
    with_lang(Lang::Ko, || {
        for kind in Kind::ALL {
            let mut e = open_at(kind, 120, 40);
            let first = e.app.tool_full();
            press(&mut e.app, KeyCode::Char('f'));
            assert_eq!(e.app.tool_full(), !first, "{kind:?}: f");
            press(&mut e.app, KeyCode::Char('f'));
            assert_eq!(e.app.tool_full(), first, "{kind:?}: f again");
            press(&mut e.app, KeyCode::Char('f'));
            e.app.panel_action(action(kind));
            assert_eq!(e.app.tool_window(), None, "{kind:?}: closed");
            e.app.panel_action(action(kind));
            settle(&mut e.app);
            assert_eq!(e.app.tool_full(), !first, "{kind:?}: reopened");
        }
    });
}

#[test]
fn toolwin_table_f_under_80_columns_changes_nothing() {
    with_lang(Lang::Ko, || {
        for kind in Kind::ALL {
            let mut e = open_at(kind, 79, 30);
            press(&mut e.app, KeyCode::Char('f'));
            assert!(e.app.tool_full(), "{kind:?}");
            draw_text(&mut e.app, 120, 40);
            assert_eq!(e.app.tool_full(), full_by_default(kind), "{kind:?} widened");
        }
    });
}

#[test]
fn toolwin_table_esc_goes_filter_inner_view_close_and_never_resizes() {
    with_lang(Lang::Ko, || {
        for kind in Kind::ALL {
            for toggled in [false, true] {
                let mut e = open_at(kind, 120, 40);
                if toggled {
                    press(&mut e.app, KeyCode::Char('f'));
                }
                let full = e.app.tool_full();
                let same = |app: &App, when: &str| {
                    assert_eq!(app.tool_window(), Some(kind), "{kind:?}: {when}");
                    assert_eq!(app.tool_full(), full, "{kind:?}: {when}");
                };
                if has_filter(kind) {
                    // typed, and kept with Enter: Esc clears either first
                    for keep in [false, true] {
                        type_text(&mut e.app, "/s");
                        if keep {
                            press(&mut e.app, KeyCode::Enter);
                        }
                        assert_eq!(filter_of(&e.app, kind), "s", "{kind:?}");
                        press(&mut e.app, KeyCode::Esc);
                        same(&e.app, "filter cleared");
                        assert_eq!(filter_of(&e.app, kind), "", "{kind:?}");
                    }
                }
                if enter_inner(&mut e, kind) {
                    press(&mut e.app, KeyCode::Esc);
                    settle(&mut e.app);
                    assert!(!inside(&mut e, kind), "{kind:?}: left the inner view");
                    same(&e.app, "inner view left");
                }
                press(&mut e.app, KeyCode::Esc);
                assert_eq!(e.app.tool_window(), None, "{kind:?}: closed");
                assert!(e.app.follow.is_none(), "{kind:?}");
            }
        }
    });
}

#[test]
fn toolwin_table_has_no_panel_focus_keys() {
    with_lang(Lang::Ko, || {
        for kind in Kind::ALL {
            let mut e = open_at(kind, 120, 40);
            let before = (e.app.active, e.app.panels[0].cursor, e.app.panels[1].cursor);
            for key in [
                KeyCode::Tab,
                KeyCode::Left,
                KeyCode::Right,
                KeyCode::BackTab,
            ] {
                press(&mut e.app, key);
                assert_eq!(e.app.tool_window(), Some(kind), "{kind:?} {key:?}");
                assert!(e.app.dialog.is_none(), "{kind:?} {key:?}");
                assert_eq!(e.app.tool_full(), full_by_default(kind), "{kind:?} {key:?}");
                // the next key is still the window's
                press(&mut e.app, KeyCode::Down);
                let now = (e.app.active, e.app.panels[0].cursor, e.app.panels[1].cursor);
                assert_eq!(now, before, "{kind:?} {key:?}");
            }
            let text = draw_text(&mut e.app, 120, 40);
            assert!(!text.contains("Tab 패널"), "{kind:?}\n{text}");
            assert!(
                text.contains("f 전체") || text.contains("f:전체"),
                "{kind:?}\n{text}"
            );
        }
    });
}

/// A copy of a.txt and b.txt held in a.txt; b.txt will ask.
fn copying(e: &mut Env) -> Gate {
    let gate = Gate::hook(&mut e.app);
    for name in ["a.txt", "b.txt"] {
        let i = e.app.panels[0]
            .entries
            .iter()
            .position(|x| x.name == name)
            .unwrap();
        e.app.panels[0].cursor = i;
        press(&mut e.app, KeyCode::Char(' '));
    }
    press(&mut e.app, KeyCode::F(5));
    press(&mut e.app, KeyCode::Enter);
    wait_reached(&mut e.app, &gate.reached);
    gate
}

fn asks(app: &App) -> bool {
    matches!(app.dialog, Some((_, PendingAction::Conflict)))
}

/// The window of `kind` opened over a job that is under way.
fn over_a_job(kind: Kind) -> (Env, Gate) {
    let mut e = env();
    draw_text(&mut e.app, 120, 40);
    let gate = copying(&mut e);
    e.app.panel_action(action(kind));
    settle(&mut e.app);
    (e, gate)
}

#[test]
fn toolwin_table_the_job_window_opens_over_it() {
    with_lang(Lang::Ko, || {
        for kind in Kind::ALL {
            let (mut e, gate) = over_a_job(kind);
            advance(AFTER);
            e.app.tick();
            assert!(e.app.job_window().is_some(), "{kind:?}");
            let text = draw_text(&mut e.app, 120, 40);
            assert!(text.contains("x·Del"), "{kind:?}\n{text}");
            // its keys are the topmost one's
            advance(401);
            press(&mut e.app, KeyCode::Esc);
            assert_eq!(e.app.job_window(), None, "{kind:?}");
            assert_eq!(e.app.tool_window(), Some(kind), "{kind:?}");
            drop(gate);
        }
    });
}

#[test]
fn toolwin_table_no_job_window_while_typing() {
    with_lang(Lang::Ko, || {
        for kind in Kind::ALL {
            let (mut e, gate) = over_a_job(kind);
            if has_filter(kind) {
                type_text(&mut e.app, "/s");
            } else if kind == Kind::Cron {
                press(&mut e.app, KeyCode::Char('a'));
            } else {
                continue;
            }
            advance(AFTER * 4);
            e.app.tick();
            assert_eq!(e.app.job_window(), None, "{kind:?}");
            drop(gate);
        }
    });
}

#[test]
fn toolwin_table_a_question_opens_over_it_while_idle() {
    with_lang(Lang::Ko, || {
        for kind in Kind::ALL {
            let (mut e, gate) = over_a_job(kind);
            // a key in the window: the question is no longer the fresh one
            press(&mut e.app, KeyCode::Down);
            gate.release();
            tick_until(&mut e.app, "asks or waits", |a| {
                a.pending_conflict.is_some() || asks(a)
            });
            advance(1001);
            e.app.tick();
            assert!(asks(&e.app), "{kind:?}");
            assert_eq!(e.app.tool_window(), Some(kind), "{kind:?}");
        }
    });
}

#[test]
fn toolwin_table_no_question_while_typing() {
    with_lang(Lang::Ko, || {
        for kind in Kind::ALL {
            let (mut e, gate) = over_a_job(kind);
            let done = if has_filter(kind) {
                type_text(&mut e.app, "/s");
                vec![KeyCode::Esc]
            } else if kind == Kind::Cron {
                press(&mut e.app, KeyCode::Char('a'));
                vec![KeyCode::Esc]
            } else {
                continue;
            };
            gate.release();
            tick_until(&mut e.app, "the question waits", |a| {
                a.pending_conflict.is_some() || asks(a)
            });
            advance(5000);
            e.app.tick();
            assert!(!asks(&e.app), "{kind:?}");
            for key in done {
                press(&mut e.app, key);
            }
            advance(1001);
            e.app.tick();
            assert!(asks(&e.app), "{kind:?}: asked once the input is done");
        }
    });
}

#[test]
fn toolwin_table_keys_under_a_question_never_reach_the_window() {
    with_lang(Lang::Ko, || {
        for kind in Kind::ALL {
            let (mut e, gate) = over_a_job(kind);
            press(&mut e.app, KeyCode::Down);
            gate.release();
            tick_until(&mut e.app, "asks or waits", |a| {
                a.pending_conflict.is_some() || asks(a)
            });
            advance(1001);
            e.app.tick();
            assert!(asks(&e.app), "{kind:?}");
            advance(401);
            // Delete would remove a container or end a process
            press(&mut e.app, KeyCode::F(8));
            assert!(e.app.dialog.is_none(), "{kind:?}: {:?}", e.app.dialog);
            assert_eq!(e.app.tool_window(), Some(kind), "{kind:?}");
            assert!(e.app.cron_form.is_none(), "{kind:?}");
            e.app.job.as_ref().unwrap().handle.cancel();
            wait_idle(&mut e.app);
        }
    });
}

fn rows(text: &str) -> Vec<Vec<char>> {
    // one char per cell: wide glyphs take their filler back
    text.lines()
        .map(|l| {
            l.chars()
                .flat_map(|c| {
                    let wide = unicode_width::UnicodeWidthChar::width(c) == Some(2);
                    std::iter::once(c).chain(wide.then_some('\0'))
                })
                .collect()
        })
        .collect()
}

#[test]
fn toolwin_snapshot_modal_at_120x40() {
    with_lang(Lang::Ko, || {
        let mut e = open_at(Kind::Services, 120, 40);
        let text = draw_text(&mut e.app, 120, 40);
        let r = rows(&text);
        // 108 x 36 in the middle
        assert_eq!(
            (r[2][6], r[2][113], r[37][6], r[37][113]),
            ('┌', '┐', '└', '┘'),
            "\n{text}"
        );
        let title: String = r[2][6..114].iter().filter(|c| **c != '\0').collect();
        assert!(
            title.contains("Services") || title.contains("서비스"),
            "{title}"
        );
        assert!(text.contains("ssh.service"), "{text}");
        // the panels show beside it
        let left: String = r[5][..6].iter().collect();
        assert!(!left.trim().is_empty(), "the panel beside it\n{text}");
    });
}

#[test]
fn toolwin_snapshot_full_screen_at_120x40() {
    with_lang(Lang::Ko, || {
        let mut e = open_at(Kind::Docker, 120, 40);
        let text = draw_text(&mut e.app, 120, 40);
        let r = rows(&text);
        assert_eq!(
            (r[0][0], r[0][119], r[39][0], r[39][119]),
            ('┌', '┐', '└', '┘'),
            "\n{text}"
        );
        assert!(text.contains("web") && !text.contains("sub"), "{text}");
    });
}

#[test]
fn toolwin_table_the_f_key_in_korean_is_no_filter() {
    with_lang(Lang::Ko, || {
        for kind in Kind::ALL {
            let mut e = open_at(kind, 120, 40);
            press(&mut e.app, KeyCode::Char('ㄹ'));
            assert!(e.app.hangul_notice.is_some(), "{kind:?}");
            assert_eq!(filter_of(&e.app, kind), "", "{kind:?}");
            assert_eq!(e.app.tool_full(), full_by_default(kind), "{kind:?}");
        }
    });
}
