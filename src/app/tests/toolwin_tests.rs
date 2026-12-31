//! HDIR-335, HDIR-430: the tool windows. One table of them, and what each
//! must do that has the keys; `beside`: next to files that can have them.

use super::job_window::{Gate, advance, fake_mono, tick_until, wait_reached};
use super::*;
use crate::cron_run::fake::Fake as FakeCron;
use crate::docker_run::fake::Fake as FakeDocker;
use crate::git_run::testrepo::{commit_all, reader, repo, write};
use crate::i18n::{Lang, with_lang};
use crate::monitor_view::Tab as MonitorTab;
use crate::packages_run::fake::Fake as FakeBrew;
use crate::platform::same_dir;
use crate::services_run::fake::Fake as FakeSystemd;
use crate::toolwin::Kind;

use std::sync::atomic::{AtomicBool, Ordering};

const AFTER: u64 = 500;

#[path = "tool_beside_tests.rs"]
mod beside;

/// Both panels in temporary folders (the left one a repository with history
/// and a folder to descend into), and fakes for everything else.
struct Env {
    src: TempDir,
    _dst: TempDir,
    _backups: TempDir,
    /// The config folder, with a failure log in it.
    _cfg: TempDir,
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
    // (the window reads the fake, but opens only where a panel saw a file)
    write(d, ".env", "");
    commit_all(d, "one");
    write(d, "a.txt", "AA");
    let dst = tempfile::tempdir().unwrap();
    fs::write(dst.path().join("b.txt"), "OLD").unwrap();
    fs::write(dst.path().join(".env"), "").unwrap();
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
    let env_dir = app.panels[0].cwd.clone();
    app.env_local = Some(crate::env_run::fake::Fake::with(
        &env_dir,
        &[(".env", "API_KEY=fake_secret_val\nDB_HOST=localhost\n")],
    ));
    app.docker_local = Some(docker.clone());
    app.services_local = Some(services.clone());
    app.packages_local = Some(FakeBrew::brew(
        &[("wget", "1.0"), ("zsh", "5.9")],
        &[("wget", "1.1")],
    ));
    let cfg = tempfile::tempdir().unwrap();
    for title in ["copy a", "delete b"] {
        let failure = crate::fail_box::Failure::new(title, "s", vec!["why".into()]);
        let entry = crate::failure_log::entry(&failure, "hdir", "2026-12-24T10:20:30+09:00".into());
        crate::failure_log::append(cfg.path(), &entry).unwrap();
    }
    for name in ["copy y", "delete b"] {
        use crate::journal;
        let mut record = journal::Entry::new(journal::Op::Copy);
        record.items.push(journal::Item::new(name, None));
        let now = crate::clock::unix_secs(std::time::SystemTime::now());
        journal::append(cfg.path(), &record, 30, now).unwrap();
    }
    super::plugin_tests::allowed(
        cfg.path(),
        "p",
        "api = 1\ntitle = \"plug-title\"\nlist = [\"./list.sh\"]\n",
    );
    app.plugin_runner = Some(crate::plugin::run::fake::Fake::answering("plug-row\n"));
    app.config_dir = Some(cfg.path().to_path_buf());
    app.monitor_tab = MonitorTab::Processes;
    app.mono = fake_mono;
    // keys pressed here come closer together than a person's: no paste
    app.palette_paste_gap = Duration::ZERO;
    app.ask_guard = Duration::from_millis(400);
    app.ask_idle = Some(Duration::from_secs(1));
    app.job_window_after = Some(Duration::from_millis(AFTER));
    Env {
        src,
        _dst: dst,
        _backups: backups,
        _cfg: cfg,
        docker,
        services,
        app,
    }
}

fn action(kind: Kind) -> Action {
    match kind {
        Kind::Git => Action::Git,
        Kind::Cron => Action::Cron,
        Kind::Env => Action::Env,
        Kind::Companion => Action::CompanionTools,
        Kind::Docker => Action::Docker,
        Kind::Services => Action::Services,
        Kind::Packages => Action::Packages,
        Kind::Monitor => Action::Monitor,
        Kind::DiskUsage => Action::DiskUsage,
        Kind::FailureLog => Action::FailureLog,
        Kind::Journal => Action::Journal,
        Kind::Settings => Action::Settings,
        Kind::Plugin => Action::Plugins,
        Kind::Wiki => Action::Wiki,
        Kind::Recipes => Action::Recipes,
    }
}

fn loading(app: &App) -> bool {
    app.docker.as_ref().is_some_and(|p| p.loading())
        || app.services.as_ref().is_some_and(|p| p.loading())
        || app.packages.as_ref().is_some_and(|p| p.loading())
        || app.cron.as_ref().is_some_and(|p| p.loading())
        || app.env.as_ref().is_some_and(|p| p.loading())
        || app.companion.as_ref().is_some_and(|p| p.loading())
        || app.git.as_ref().is_some_and(|p| p.loading())
        || app.du.as_ref().is_some_and(DuPane::running)
        || app.faillog.as_ref().is_some_and(|p| p.loading())
        || app.journal_win.as_ref().is_some_and(|p| p.loading())
        || app.setting_win.as_ref().is_some_and(|p| p.loading())
        || app.plugin.as_ref().is_some_and(|p| p.busy())
        || app.recipes.as_ref().is_some_and(|p| p.loading())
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

/// The windows with a filter. Cron and disk usage have none.
fn has_filter(kind: Kind) -> bool {
    !matches!(
        kind,
        Kind::Cron | Kind::DiskUsage | Kind::Companion | Kind::Plugin | Kind::Wiki | Kind::Recipes
    )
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
        Kind::Env => press(&mut e.app, KeyCode::Char('a')),
        Kind::FailureLog | Kind::Journal | Kind::Packages => press(&mut e.app, KeyCode::Enter),
        // the table of a plugin
        Kind::Plugin => {
            press(&mut e.app, KeyCode::Enter);
            settle(&mut e.app);
        }
        Kind::Monitor | Kind::Companion | Kind::Settings | Kind::Wiki | Kind::Recipes => {
            return false;
        }
    }
    assert!(inside(e, kind), "{kind:?}: no inner view");
    true
}

fn inside(e: &mut Env, kind: Kind) -> bool {
    match kind {
        Kind::Docker | Kind::Services => e.app.tool_log().is_some(),
        Kind::Git => draw_text(&mut e.app, 120, 40).contains("Esc 위로"),
        Kind::DiskUsage => {
            let top = src_dir(e);
            e.app.du.as_ref().is_some_and(|p| !same_dir(&p.root, &top))
        }
        Kind::Cron => e.app.cron_form.is_some(),
        Kind::Env => e.app.env_form.is_some(),
        Kind::FailureLog => e.app.faillog.as_ref().is_some_and(|p| p.inside()),
        Kind::Journal => e.app.journal_win.as_ref().is_some_and(|p| p.inside()),
        Kind::Packages => e.app.packages.as_ref().is_some_and(|p| p.details()),
        Kind::Plugin => e.app.plugin.as_ref().is_some_and(|p| p.title().is_some()),
        Kind::Monitor | Kind::Companion | Kind::Settings | Kind::Wiki | Kind::Recipes => false,
    }
}

fn filter_of(app: &App, kind: Kind) -> String {
    match kind {
        Kind::Docker => app.docker.as_ref().unwrap().filter().to_string(),
        Kind::Services => app.services.as_ref().unwrap().filter().to_string(),
        Kind::Packages => app.packages.as_ref().unwrap().filter().to_string(),
        Kind::Monitor => app.monitor.as_ref().unwrap().filter().to_string(),
        Kind::Git => app.git.as_ref().unwrap().filter().to_string(),
        Kind::Env => app.env.as_ref().unwrap().filter.clone(),
        Kind::FailureLog => app.faillog.as_ref().unwrap().filter().to_string(),
        Kind::Journal => app.journal_win.as_ref().unwrap().filter().to_string(),
        Kind::Settings => app.setting_win.as_ref().unwrap().filter().to_string(),
        Kind::Cron
        | Kind::DiskUsage
        | Kind::Companion
        | Kind::Plugin
        | Kind::Wiki
        | Kind::Recipes => String::new(),
    }
}

#[test]
fn toolwin_table_default_size_at_120x40_and_79x30() {
    with_lang(Lang::Ko, || {
        for kind in Kind::ALL {
            let e = open_at(kind, 120, 40);
            assert!(!e.app.tool_full(), "{kind:?} at 120");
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
            assert!(!e.app.tool_full(), "{kind:?} widened");
        }
    });
}

#[test]
fn toolwin_table_esc_goes_filter_inner_view_its_place_close() {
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
                if toggled {
                    // out of full screen first, to its place beside the files
                    assert_eq!(e.app.tool_window(), Some(kind), "{kind:?}: open");
                    assert_eq!(e.app.tool_beside(), Some(kind), "{kind:?}");
                    press(&mut e.app, KeyCode::Esc);
                }
                assert_eq!(e.app.tool_window(), None, "{kind:?}: closed");
                assert!(e.app.follow.is_none(), "{kind:?}");
            }
        }
    });
}

/// docs/keys.md: `q` closes and `x` does not, `?` and F1 show the help over
/// the pane, `r` never leaves it.
#[test]
fn the_common_keys_are_the_same_in_every_pane() {
    with_lang(Lang::Ko, || {
        for kind in Kind::ALL {
            let mut e = open_at(kind, 120, 40);
            for c in ['x', 'r'] {
                press(&mut e.app, KeyCode::Char(c));
                settle(&mut e.app);
                assert_eq!(e.app.tool_window(), Some(kind), "{kind:?} {c}");
                assert!(e.app.dialog.is_none(), "{kind:?} {c}");
            }
            for help in [KeyCode::Char('?'), KeyCode::F(1)] {
                press(&mut e.app, help);
                assert!(e.app.screen.is_some(), "{kind:?} {help:?}");
                let text = draw_text(&mut e.app, 120, 40);
                assert!(text.contains("도움말"), "{kind:?}\n{text}");
                press(&mut e.app, KeyCode::Esc);
                assert!(e.app.screen.is_none());
                assert_eq!(e.app.tool_window(), Some(kind), "{kind:?}: still there");
            }
            if has_filter(kind) {
                type_text(&mut e.app, "/q?");
                assert_eq!(filter_of(&e.app, kind), "q?", "{kind:?}: text");
                press(&mut e.app, KeyCode::Esc);
            }
            press(&mut e.app, KeyCode::Char('q'));
            assert_eq!(e.app.tool_window(), None, "{kind:?}");
            assert!(e.app.dialog.is_none() && e.app.running, "{kind:?}");
        }
    });
}

#[test]
fn a_question_mark_the_config_gave_to_something_else_is_no_help_key() {
    let cfg = tempfile::tempdir().unwrap();
    fs::write(
        cfg.path().join("config.toml"),
        "[keys.bind]\nselect_pattern = \"?\"\n",
    )
    .unwrap();
    let mut e = env();
    e.app.configure(Some(cfg.path().to_path_buf()), None);
    assert_eq!(e.app.settings.warnings, Vec::<String>::new());
    draw_text(&mut e.app, 120, 40);
    e.app.panel_action(action(Kind::DiskUsage));
    settle(&mut e.app);
    press(&mut e.app, KeyCode::Char('?'));
    assert!(e.app.screen.is_none());
    press(&mut e.app, KeyCode::F(1));
    assert!(e.app.screen.is_some(), "F1 still is");
}

#[test]
fn toolwin_table_no_key_goes_to_the_panels_from_full_screen() {
    with_lang(Lang::Ko, || {
        for kind in Kind::ALL {
            let mut e = open_at(kind, 120, 40);
            press(&mut e.app, KeyCode::Char('f'));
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
                assert!(e.app.tool_full(), "{kind:?} {key:?}");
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
            assert!(e.app.env_form.is_none(), "{kind:?}");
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
        // one panel: no place beside it
        let mut e = env();
        draw_text(&mut e.app, 120, 40);
        e.app.toggle_panel_count();
        e.app.panel_action(action(Kind::Services));
        settle(&mut e.app);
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
        press(&mut e.app, KeyCode::Char('f'));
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
            assert!(!e.app.tool_full(), "{kind:?}");
        }
    });
}

fn alt_j(app: &mut App) {
    app.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::ALT));
}

fn leader_w(app: &mut App) {
    press(app, KeyCode::Char('\\'));
    press(app, KeyCode::Char('w'));
}

type Way = (&'static str, fn(&mut App));

const WAYS: [Way; 2] = [("\\ w", leader_w), ("Alt+J", alt_j)];

#[test]
fn toolwin_table_the_job_list_opens_over_it_and_esc_returns() {
    with_lang(Lang::Ko, || {
        for kind in Kind::ALL {
            for (name, way) in WAYS {
                let mut e = open_at(kind, 120, 40);
                press(&mut e.app, KeyCode::Char('f'));
                let full = e.app.tool_full();
                assert!(full, "{kind:?}");
                way(&mut e.app);
                assert!(e.app.job_list.is_some(), "{kind:?} {name}");
                let text = draw_text(&mut e.app, 120, 40);
                assert!(text.contains("작업 목록"), "{kind:?} {name}\n{text}");
                press(&mut e.app, KeyCode::Esc);
                assert!(e.app.job_list.is_none(), "{kind:?} {name}");
                assert_eq!(e.app.tool_window(), Some(kind), "{kind:?} {name}");
                assert_eq!(e.app.tool_full(), full, "{kind:?} {name}");
            }
        }
    });
}

#[test]
fn toolwin_table_the_keys_bring_a_hidden_job_window_back() {
    with_lang(Lang::Ko, || {
        for kind in Kind::ALL {
            for (name, way) in WAYS {
                let (mut e, gate) = over_a_job(kind);
                advance(AFTER);
                e.app.tick();
                advance(401);
                press(&mut e.app, KeyCode::Esc);
                assert_eq!(e.app.job_window(), None, "{kind:?} {name}");
                way(&mut e.app);
                assert!(e.app.job_window().is_some(), "{kind:?} {name}");
                advance(401);
                press(&mut e.app, KeyCode::Esc);
                assert_eq!(e.app.job_window(), None, "{kind:?} {name}");
                assert_eq!(e.app.tool_window(), Some(kind), "{kind:?} {name}");
                drop(gate);
            }
        }
    });
}

#[test]
fn toolwin_table_messages_name_the_job_keys_without_closing_first() {
    with_lang(Lang::Ko, || {
        for kind in Kind::ALL {
            let mut e = open_at(kind, 120, 40);
            assert_eq!(e.app.answer_keys(), "\\ w", "{kind:?}");
            if has_filter(kind) {
                type_text(&mut e.app, "/s");
                let keys = e.app.answer_keys();
                assert!(
                    keys.contains("Alt+J") && !keys.contains("Esc"),
                    "{kind:?} {keys}"
                );
            }
        }
    });
}

/// Disk usage and the monitor have no leader menu: `\` waits for its `w`,
/// and another key does nothing in the window.
#[test]
fn toolwin_backslash_without_a_menu_takes_the_next_key() {
    with_lang(Lang::Ko, || {
        for kind in [Kind::DiskUsage, Kind::Monitor] {
            for other in [KeyCode::Char('f'), KeyCode::Esc, KeyCode::F(8)] {
                let mut e = open_at(kind, 120, 40);
                press(&mut e.app, KeyCode::Char('\\'));
                let text = draw_text(&mut e.app, 120, 40);
                assert!(text.contains("작업 목록"), "{kind:?}\n{text}");
                press(&mut e.app, other);
                assert_eq!(e.app.tool_window(), Some(kind), "{kind:?} {other:?}");
                assert!(!e.app.tool_full(), "{kind:?} {other:?}");
                assert!(e.app.dialog.is_none(), "{kind:?} {other:?}");
                // and the way is over
                press(&mut e.app, KeyCode::Char('w'));
                assert!(e.app.job_list.is_none(), "{kind:?} {other:?}");
            }
        }
    });
}

/// The repository as the panels hold it: canonical, which on Windows is the
/// long name of a temp folder given by its short one.
fn src_dir(e: &Env) -> PathBuf {
    crate::platform::canonicalize(e.src.path()).unwrap()
}

/// Disk usage in `sub`, its rows read. The row is found by its name: the
/// order by size is the file system's.
fn du_in_sub() -> Env {
    let mut e = open_at(Kind::DiskUsage, 120, 40);
    let sub = src_dir(&e).join("sub");
    let on_sub = |e: &Env| {
        let at = e.app.du.as_ref().and_then(DuPane::selected_path);
        at.is_some_and(|p| same_dir(&p, &sub))
    };
    let rows = e.app.du.as_ref().map_or(0, |p| p.rows().len());
    press(&mut e.app, KeyCode::Home);
    for _ in 1..rows {
        if on_sub(&e) {
            break;
        }
        press(&mut e.app, KeyCode::Down);
    }
    assert!(on_sub(&e), "no row for sub");
    press(&mut e.app, KeyCode::Enter);
    settle(&mut e.app);
    assert!(e.app.du.as_ref().is_some_and(|p| same_dir(&p.root, &sub)));
    e
}

fn panel_loaded(app: &mut App) {
    tick_until(app, "the panel has read", |a| a.panels[0].loading.is_none());
}

#[test]
fn toolwin_disk_usage_closes_once_the_panel_has_moved() {
    with_lang(Lang::Ko, || {
        let mut e = du_in_sub();
        press(&mut e.app, KeyCode::Char('o'));
        panel_loaded(&mut e.app);
        assert!(same_dir(&e.app.panels[0].cwd, &src_dir(&e).join("sub")));
        assert_eq!(e.app.tool_window(), None);
    });
}

#[test]
fn toolwin_disk_usage_stays_and_says_why_when_the_move_is_refused() {
    with_lang(Lang::Ko, || {
        let mut e = du_in_sub();
        fs::remove_dir_all(e.src.path().join("sub")).unwrap();
        press(&mut e.app, KeyCode::Char('o'));
        panel_loaded(&mut e.app);
        assert!(same_dir(&e.app.panels[0].cwd, &src_dir(&e)));
        assert_eq!(e.app.tool_window(), Some(Kind::DiskUsage));
        let why = e.app.status.clone().expect("a reason");
        let text = draw_text(&mut e.app, 120, 40);
        let start: String = why.chars().take(8).collect();
        assert!(text.contains(&start), "{why}\n{text}");
    });
}

/// Presses every old way to the size; none may change it.
fn old_size_keys_do_nothing(app: &mut App, kind: Kind, extra: &[(KeyCode, KeyModifiers)]) {
    let full = app.tool_full();
    let check = |app: &mut App, what: &str| {
        assert_eq!(app.tool_window(), Some(kind), "{kind:?} {what}");
        assert_eq!(app.tool_full(), full, "{kind:?} {what}");
    };
    press(app, KeyCode::F(3));
    check(app, "F3");
    for c in ['3', 'f'] {
        press(app, KeyCode::Char('\\'));
        press(app, KeyCode::Char(c));
        check(app, &format!("\\ {c}"));
        assert!(app.leader.is_none(), "{kind:?} \\ {c}");
    }
    for &(code, mods) in extra {
        app.handle_key(KeyEvent::new(code, mods));
        check(app, "a bound key");
    }
    // last: where letters are a filter, `+` is one of them
    press(app, KeyCode::Char('+'));
    check(app, "+");
}

#[test]
fn toolwin_table_only_f_changes_the_size() {
    with_lang(Lang::Ko, || {
        for kind in Kind::ALL {
            let mut e = open_at(kind, 120, 40);
            old_size_keys_do_nothing(&mut e.app, kind, &[]);
        }
        for tab in [MonitorTab::Overview, MonitorTab::Ports] {
            let mut e = env();
            draw_text(&mut e.app, 120, 40);
            e.app.monitor_tab = tab;
            e.app.panel_action(Action::Monitor);
            old_size_keys_do_nothing(&mut e.app, Kind::Monitor, &[]);
        }
    });
}

#[test]
fn toolwin_a_config_that_binds_the_old_size_keys_loads_and_they_do_nothing() {
    with_lang(Lang::Ko, || {
        let cfg = tempfile::tempdir().unwrap();
        let menus: String = ["docker", "services", "packages", "cron", "git"]
            .iter()
            .map(|m| format!("[keys.leader_{m}]\n3 = \"view\"\nf = \"view\"\n"))
            .collect();
        fs::write(
            cfg.path().join("config.toml"),
            format!("[keys.bind]\nview = [\"f3\", \"Ctrl+F12\"]\n{menus}"),
        )
        .unwrap();
        for kind in Kind::ALL {
            let mut e = env();
            e.app.configure(Some(cfg.path().to_path_buf()), None);
            assert_eq!(e.app.settings.warnings, Vec::<String>::new());
            draw_text(&mut e.app, 120, 40);
            e.app.panel_action(action(kind));
            settle(&mut e.app);
            let bound = (KeyCode::F(12), KeyModifiers::CONTROL);
            old_size_keys_do_nothing(&mut e.app, kind, &[bound]);
        }
    });
}

#[test]
fn toolwin_table_the_hint_says_slash_filters() {
    for (lang, want) in [(Lang::Ko, "거르기"), (Lang::En, "filter")] {
        with_lang(lang, || {
            for (kind, tab) in [
                (Kind::Docker, MonitorTab::Processes),
                (Kind::Services, MonitorTab::Processes),
                (Kind::Packages, MonitorTab::Processes),
                (Kind::Monitor, MonitorTab::Processes),
                (Kind::Monitor, MonitorTab::Ports),
                (Kind::FailureLog, MonitorTab::Processes),
                (Kind::Journal, MonitorTab::Processes),
                (Kind::Settings, MonitorTab::Processes),
            ] {
                for (w, h) in [(120, 40), (79, 30)] {
                    let mut e = env();
                    draw_text(&mut e.app, w, h);
                    e.app.monitor_tab = tab;
                    e.app.panel_action(action(kind));
                    settle(&mut e.app);
                    let text = draw_text(&mut e.app, w, h);
                    assert!(
                        text.contains(&format!("/ {want}")) || text.contains(&format!("/:{want}")),
                        "{kind:?} {tab:?} {w}\n{text}"
                    );
                }
            }
        });
    }
}

/// Many terminals keep the F keys: the menu's way is named instead.
#[test]
fn toolwin_the_hint_names_the_menu_s_way_for_the_f_keys() {
    for (lang, turn, shell) in [
        (Lang::Ko, "시작/중지", "셸"),
        (Lang::En, "start/stop", "shell"),
    ] {
        with_lang(lang, || {
            for kind in [Kind::Docker, Kind::Services] {
                for w in [60, 80, 160] {
                    let mut e = open_at(kind, w, 24);
                    // (its whole width)
                    press(&mut e.app, KeyCode::Char('f'));
                    let text = draw_text(&mut e.app, w, 24);
                    assert!(says(&text, "t", turn), "{kind:?} {w}\n{text}");
                    if w > 60 {
                        let logs = crate::i18n::t("로그", "logs");
                        assert!(says(&text, "Enter", logs), "{kind:?} {w}\n{text}");
                    }
                    if w < 160 || kind != Kind::Docker {
                        continue;
                    }
                    assert!(says(&text, "\\6", shell), "{kind:?} {w}\n{text}");
                    // no menu: the F key
                    e.app.settings.leader.keys.clear();
                    let text = draw_text(&mut e.app, w, 24);
                    assert!(says(&text, "F6", shell), "{kind:?} {w}\n{text}");
                }
            }
        });
    }
}

fn says(text: &str, key: &str, what: &str) -> bool {
    text.contains(&format!("{key} {what}")) || text.contains(&format!("{key}:{what}"))
}

#[test]
fn toolwin_table_the_esc_hint_says_up_inside_and_close_at_the_top() {
    for (lang, up, close) in [(Lang::Ko, "위로", "닫기"), (Lang::En, "up", "close")] {
        with_lang(lang, || {
            for kind in Kind::ALL {
                let mut e = open_at(kind, 120, 40);
                let text = draw_text(&mut e.app, 120, 40);
                assert!(says(&text, "Esc", close), "{kind:?}\n{text}");
                // the form is typed in, and the monitor has nothing inside;
                // the git list's `inside` is read off the Korean hint
                if matches!(
                    kind,
                    Kind::Cron
                        | Kind::Env
                        | Kind::Companion
                        | Kind::Monitor
                        | Kind::Settings
                        | Kind::Wiki
                        | Kind::Recipes
                ) {
                    continue;
                }
                if kind == Kind::Git {
                    press(&mut e.app, KeyCode::Char('h'));
                    settle(&mut e.app);
                    press(&mut e.app, KeyCode::Enter);
                    settle(&mut e.app);
                } else {
                    enter_inner(&mut e, kind);
                }
                let text = draw_text(&mut e.app, 120, 40);
                assert!(says(&text, "Esc", up), "{kind:?}\n{text}");
                press(&mut e.app, KeyCode::Esc);
                settle(&mut e.app);
                assert_eq!(e.app.tool_window(), Some(kind), "{kind:?}");
                let text = draw_text(&mut e.app, 120, 40);
                assert!(!says(&text, "Esc", up), "{kind:?}\n{text}");
            }
        });
    }
}

#[test]
fn toolwin_the_git_diff_says_esc_goes_up() {
    with_lang(Lang::Ko, || {
        let mut e = open_at(Kind::Git, 120, 40);
        press(&mut e.app, KeyCode::Enter);
        tick_until(&mut e.app, "the diff is up", |a| a.compare.is_some());
        let text = draw_text(&mut e.app, 120, 40);
        assert!(says(&text, "Esc", "위로"), "{text}");
        press(&mut e.app, KeyCode::Esc);
        assert!(e.app.compare.is_none());
        assert_eq!(e.app.tool_window(), Some(Kind::Git));
    });
}

/// An editor, a command line, a program and an ssh login that wait for the
/// terminal.
fn queue_terminal_work(app: &mut App) {
    let cwd = app.panels[0].cwd.clone();
    app.pending_edit = Some(EditJob {
        argv: vec!["vim".into(), "a b.txt".into()],
        panel: 0,
        name: "a b.txt".into(),
        listed: true,
        config: None,
    });
    app.pending_shell = Some(ShellJob {
        cmd: Some("ls".into()),
        cwd: cwd.clone(),
        session: None,
    });
    app.pending_run = Some(RunJob {
        plan: assoc::Plan::from(vec![OsString::from("open")]),
        cwd,
        mode: assoc::RunMode::Wait,
        panel: 0,
        name: "한글's.txt".into(),
        key: "한글's.txt".into(),
        label: "open".into(),
        temp: None,
    });
    app.connecting[1] = Some(7);
    app.pending_master.push_back(ConnectJob {
        cancel: Default::default(),
        unshared: None,
        socket: None,
        idx: 1,
        attempt: 7,
        kind: ConnectKind::New {
            server: Server {
                name: "prod".into(),
                host: "prod".into(),
                port: None,
                start_path: None,
                theme: None,
                from_ssh_config: false,
            },
            path: None,
        },
        target: SshTarget {
            host: "prod".into(),
            port: None,
            control_path: PathBuf::new(),
        },
    });
}

fn takes_the_terminal(app: &App) -> [bool; 4] {
    [
        app.has_pending_edit(),
        app.has_pending_shell(),
        app.has_pending_run(),
        app.has_pending_master(),
    ]
}

#[test]
fn toolwin_terminal_work_waits_while_something_is_typed_or_asked_in_it() {
    with_lang(Lang::Ko, || {
        let cases: [(Kind, &str, KeyCode); 18] = [
            (Kind::Settings, "filter", KeyCode::Char('/')),
            (Kind::FailureLog, "filter", KeyCode::Char('/')),
            (Kind::FailureLog, "confirm", KeyCode::Char('c')),
            (Kind::Journal, "filter", KeyCode::Char('/')),
            (Kind::Journal, "confirm", KeyCode::Char('c')),
            (Kind::Docker, "filter", KeyCode::Char('/')),
            (Kind::Services, "filter", KeyCode::Char('/')),
            (Kind::Packages, "filter", KeyCode::Char('/')),
            (Kind::Monitor, "filter", KeyCode::Char('/')),
            (Kind::Git, "filter", KeyCode::Char('/')),
            (Kind::Cron, "form", KeyCode::Char('a')),
            (Kind::Cron, "confirm", KeyCode::F(8)),
            (Kind::Env, "filter", KeyCode::Char('/')),
            (Kind::Env, "form", KeyCode::Char('a')),
            (Kind::Env, "confirm", KeyCode::F(8)),
            (Kind::Docker, "confirm", KeyCode::F(8)),
            (Kind::Docker, "log filter", KeyCode::Enter),
            (Kind::Services, "confirm", KeyCode::F(4)),
        ];
        for (kind, what, key) in cases {
            let mut e = open_at(kind, 120, 40);
            queue_terminal_work(&mut e.app);
            assert_eq!(
                takes_the_terminal(&e.app),
                [true; 4],
                "{kind:?}: an idle window holds nothing back"
            );
            if what == "log filter" {
                assert!(enter_inner(&mut e, kind));
                press_ctrl(&mut e.app, 'f');
                assert!(e.app.tool_log().is_some_and(|f| f.typing()), "{kind:?}");
            } else {
                press(&mut e.app, key);
            }
            if what == "confirm" {
                assert!(e.app.dialog.is_some(), "{kind:?}");
            }
            assert_eq!(takes_the_terminal(&e.app), [false; 4], "{kind:?} {what}");
            press(&mut e.app, KeyCode::Esc);
            assert_eq!(
                takes_the_terminal(&e.app),
                [true; 4],
                "{kind:?} {what} closed"
            );
        }
    });
}

/// The Git window with something staged and the commit form open in it.
fn commit_form() -> Env {
    let mut e = env();
    for args in [
        &["config", "user.name", "t"][..],
        &["config", "user.email", "t@t"],
        &["add", "a.txt"],
    ] {
        crate::gitstat::testgit::git(e.src.path(), args);
    }
    e.app.git_writer = Some(Arc::new(crate::git_do::Writer::alone(Duration::from_secs(
        3600,
    ))));
    draw_text(&mut e.app, 120, 40);
    e.app.panel_action(Action::Git);
    settle(&mut e.app);
    press(&mut e.app, KeyCode::Char('c'));
    tick_until(&mut e.app, "the form", |a| a.git_write.form.is_some());
    e
}

#[test]
fn toolwin_the_commit_form_takes_every_key_and_esc_closes_it_first() {
    with_lang(Lang::Ko, || {
        let mut e = commit_form();
        let full = e.app.tool_full();
        for key in [
            KeyCode::Char('f'),
            KeyCode::Char('\\'),
            KeyCode::Char('w'),
            KeyCode::Char('/'),
            KeyCode::Left,
            KeyCode::Right,
            KeyCode::Tab,
            KeyCode::BackTab,
            KeyCode::F(3),
        ] {
            press(&mut e.app, key);
            assert!(e.app.git_write.form.is_some(), "{key:?}");
            assert!(
                e.app.leader.is_none() && e.app.job_list.is_none(),
                "{key:?}"
            );
            assert_eq!(e.app.tool_full(), full, "{key:?}");
            assert_eq!(e.app.active, 0, "{key:?}");
        }
        e.app
            .handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::ALT));
        assert!(e.app.job_list.is_none(), "Alt+J");
        let title = &e.app.git_write.form.as_ref().unwrap().form.draft().title;
        assert!(title.starts_with("f\\w/"), "{title}");
        press(&mut e.app, KeyCode::Esc);
        assert!(e.app.git_write.form.is_none() && e.app.dialog.is_none());
        assert_eq!(e.app.tool_window(), Some(Kind::Git));
        assert_eq!(e.app.tool_full(), full);
        press(&mut e.app, KeyCode::Esc);
        assert_eq!(e.app.tool_window(), None);
    });
}

#[test]
fn toolwin_terminal_work_waits_while_the_commit_form_is_open() {
    with_lang(Lang::Ko, || {
        let mut e = commit_form();
        queue_terminal_work(&mut e.app);
        assert_eq!(takes_the_terminal(&e.app), [false; 4]);
        press(&mut e.app, KeyCode::Esc);
        assert!(e.app.git_write.form.is_none());
        assert_eq!(takes_the_terminal(&e.app), [true; 4]);
    });
}

const REFUSED: &str = "작업이 끝나면 hdir를 끝낼 수 있습니다";

#[test]
fn toolwin_the_quit_windows_lie_over_a_modal_and_take_the_keys_first() {
    with_lang(Lang::Ko, || {
        for kind in [
            Kind::Services,
            Kind::Packages,
            Kind::Monitor,
            Kind::DiskUsage,
        ] {
            let (mut e, gate) = over_a_job(kind);
            assert!(!e.app.tool_full(), "{kind:?}");
            e.app.request_quit();
            let text = draw_text(&mut e.app, 120, 40);
            assert!(text.contains(REFUSED), "{kind:?}\n{text}");
            queue_terminal_work(&mut e.app);
            assert_eq!(takes_the_terminal(&e.app), [false; 4], "{kind:?}");
            for c in ['f', '/', 'q', '\\'] {
                press(&mut e.app, KeyCode::Char(c));
                assert_eq!(e.app.tool_window(), Some(kind), "{kind:?} {c}");
                assert!(!e.app.tool_full(), "{kind:?} {c}");
                assert_eq!(filter_of(&e.app, kind), "", "{kind:?} {c}");
                assert!(e.app.job_list.is_none(), "{kind:?} {c}");
            }
            // the red question
            advance(1000);
            press(&mut e.app, KeyCode::Char('X'));
            assert!(e.app.dialog.is_some(), "{kind:?}");
            let text = draw_text(&mut e.app, 120, 40);
            assert!(text.contains("모든 작업을 취소하고"), "{kind:?}\n{text}");
            assert_eq!(takes_the_terminal(&e.app), [false; 4], "{kind:?}");
            press(&mut e.app, KeyCode::Char('f'));
            assert!(!e.app.tool_full() && e.app.dialog.is_some(), "{kind:?}");
            press(&mut e.app, KeyCode::Esc);
            assert!(e.app.dialog.is_none(), "{kind:?}");
            assert_eq!(e.app.tool_window(), Some(kind), "{kind:?}");
            // the job keys are the refusal window's own
            assert!(draw_text(&mut e.app, 120, 40).contains(REFUSED), "{kind:?}");
            alt_j(&mut e.app);
            assert!(e.app.job_list.is_some(), "{kind:?}");
            assert!(
                !draw_text(&mut e.app, 120, 40).contains(REFUSED),
                "{kind:?}"
            );
            press(&mut e.app, KeyCode::Esc);
            e.app.request_quit();
            alt_j(&mut e.app);
            assert!(e.app.job_list.is_some(), "{kind:?}");
            assert!(
                !draw_text(&mut e.app, 120, 40).contains(REFUSED),
                "{kind:?}"
            );
            drop(gate);
        }
    });
}

#[test]
fn toolwin_the_job_keys_work_in_the_git_diff_and_say_so() {
    with_lang(Lang::Ko, || {
        let mut e = open_at(Kind::Git, 120, 40);
        press(&mut e.app, KeyCode::Enter);
        tick_until(&mut e.app, "the diff is up", |a| a.compare.is_some());
        for (name, way) in WAYS {
            way(&mut e.app);
            assert!(e.app.job_list.is_some(), "{name}");
            press(&mut e.app, KeyCode::Esc);
            assert!(e.app.job_list.is_none(), "{name}");
            assert!(e.app.compare.is_some(), "{name}");
        }
        // half way: the bottom line says what is waited for, Esc drops it
        press(&mut e.app, KeyCode::Char('\\'));
        let text = draw_text(&mut e.app, 120, 40);
        assert!(text.contains("작업 목록"), "{text}");
        press(&mut e.app, KeyCode::Esc);
        assert!(e.app.compare.is_some());
        let text = draw_text(&mut e.app, 120, 40);
        assert!(says(&text, "Esc", "위로"), "{text}");
        press(&mut e.app, KeyCode::Esc);
        assert!(e.app.compare.is_none());
        assert_eq!(e.app.tool_window(), Some(Kind::Git));
    });
}

#[test]
fn toolwin_a_password_is_not_asked_for_over_the_trust_screen() {
    with_lang(Lang::Ko, || {
        let mut e = env();
        crate::gitstat::testgit::git(e.src.path(), &["config", "strange.key", "1"]);
        draw_text(&mut e.app, 120, 40);
        e.app.panel_action(Action::Git);
        settle(&mut e.app);
        assert!(e.app.git.as_ref().unwrap().asks());
        queue_terminal_work(&mut e.app);
        // the login comes by itself, the others from a key just now
        assert_eq!(takes_the_terminal(&e.app), [true, true, true, false]);
        e.app.tick();
        let said = e.app.status.clone().unwrap_or_default();
        assert!(said.contains("prod") && said.contains("닫으면"), "{said}");
        press(&mut e.app, KeyCode::Esc);
        assert!(!e.app.git.as_ref().is_some_and(GitPane::asks));
        assert_eq!(takes_the_terminal(&e.app), [true; 4]);
    });
}

/// The windows with a filter, and what to type so that rows stay.
const FILTERS: [(Kind, MonitorTab, &str); 9] = [
    (Kind::Docker, MonitorTab::Processes, "w"),
    (Kind::Services, MonitorTab::Processes, "s"),
    (Kind::Packages, MonitorTab::Processes, "w"),
    (Kind::Monitor, MonitorTab::Processes, "a"),
    (Kind::Monitor, MonitorTab::Ports, "1"),
    (Kind::Git, MonitorTab::Processes, "a"),
    (Kind::FailureLog, MonitorTab::Processes, "y"),
    (Kind::Journal, MonitorTab::Processes, "y"),
    (Kind::Settings, MonitorTab::Processes, "o"),
];

fn filtering(kind: Kind, tab: MonitorTab, text: &str) -> Env {
    let mut e = env();
    draw_text(&mut e.app, 120, 40);
    e.app.monitor_tab = tab;
    e.app.panel_action(action(kind));
    settle(&mut e.app);
    type_text(&mut e.app, &format!("/{text}"));
    assert!(e.app.pane_typing(), "{kind:?} {tab:?}");
    e
}

#[test]
fn toolwin_table_a_key_that_is_no_text_ends_the_typing_and_keeps_the_filter() {
    with_lang(Lang::Ko, || {
        for (kind, tab, text) in FILTERS {
            for key in [
                KeyCode::Up,
                KeyCode::Down,
                KeyCode::Left,
                KeyCode::Right,
                KeyCode::PageUp,
                KeyCode::PageDown,
                KeyCode::Home,
                KeyCode::End,
                KeyCode::Delete,
                KeyCode::F(8),
                KeyCode::Tab,
            ] {
                let mut e = filtering(kind, tab, text);
                press(&mut e.app, key);
                assert!(!e.app.pane_typing(), "{kind:?} {tab:?} {key:?}");
                let kept = match (kind, tab) {
                    (Kind::Monitor, MonitorTab::Ports) => e
                        .app
                        .monitor
                        .as_ref()
                        .map(|p| p.ports_filter().to_string())
                        .unwrap_or_default(),
                    _ => filter_of(&e.app, kind),
                };
                assert_eq!(kept, text, "{kind:?} {tab:?} {key:?}");
            }
            // letters and Backspace are the filter's still
            let mut e = filtering(kind, tab, text);
            press(&mut e.app, KeyCode::Char('z'));
            press(&mut e.app, KeyCode::Backspace);
            assert!(e.app.pane_typing(), "{kind:?} {tab:?}");
        }
    });
}

#[test]
fn toolwin_the_waiting_note_says_how_a_filter_lets_go() {
    with_lang(Lang::Ko, || {
        let mut e = filtering(Kind::Docker, MonitorTab::Processes, "w");
        queue_terminal_work(&mut e.app);
        e.app.tick();
        let said = e.app.status.clone().unwrap_or_default();
        assert!(said.contains("필터 입력을 끝내면"), "{said}");
        assert!(said.contains("Enter") && said.contains("Esc"), "{said}");
    });
}

#[test]
fn toolwin_the_help_names_f_for_the_size() {
    with_lang(Lang::Ko, || {
        let rows = crate::screen::common_section().rows;
        let keys: Vec<(String, String)> = rows
            .iter()
            .filter_map(|r| match r {
                crate::help_table::Row::Pair { key, text, .. } => Some((key.clone(), text.clone())),
                _ => None,
            })
            .collect();
        assert!(
            keys.iter()
                .any(|(k, t)| k == "f, q" && t.contains("전체 화면")),
            "{keys:?}"
        );
        assert!(
            !keys.iter().any(|(k, t)| k == "+" || t.contains("F3")),
            "{keys:?}"
        );
    });
}

#[test]
fn toolwin_table_the_panels_key_list_is_not_shown_over_it() {
    with_lang(Lang::Ko, || {
        for kind in Kind::ALL {
            let e = open_at(kind, 120, 40);
            assert_eq!(e.app.hint_context(), None, "{kind:?}");
            assert_eq!(e.app.dispatch_context(), None, "{kind:?}");
        }
        // the control chords for Enter still reach the window
        for (kind, tab, text) in FILTERS {
            let mut e = filtering(kind, tab, text);
            e.app
                .handle_key(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::CONTROL));
            assert!(!e.app.pane_typing(), "{kind:?} {tab:?}");
        }
    });
}

#[test]
fn toolwin_nothing_pops_up_half_way_to_the_jobs() {
    with_lang(Lang::Ko, || {
        for kind in [Kind::DiskUsage, Kind::Monitor] {
            let (mut e, gate) = over_a_job(kind);
            press(&mut e.app, KeyCode::Char('\\'));
            advance(AFTER * 4);
            e.app.tick();
            assert_eq!(e.app.job_window(), None, "{kind:?}");
            gate.release();
            tick_until(&mut e.app, "asks or waits", |a| {
                a.pending_conflict.is_some() || asks(a)
            });
            advance(1001);
            e.app.tick();
            assert!(!asks(&e.app), "{kind:?}");
            press(&mut e.app, KeyCode::Esc);
            advance(1001);
            e.app.tick();
            assert!(asks(&e.app), "{kind:?}");
        }
    });
}

#[test]
fn toolwin_a_menu_with_no_way_to_the_jobs_leaves_backslash_alone() {
    with_lang(Lang::Ko, || {
        let cfg = tempfile::tempdir().unwrap();
        fs::write(
            cfg.path().join("config.toml"),
            "[keys.leader]\nw = \"none\"\n",
        )
        .unwrap();
        for kind in [Kind::DiskUsage, Kind::Monitor] {
            let mut e = env();
            e.app.configure(Some(cfg.path().to_path_buf()), None);
            draw_text(&mut e.app, 120, 40);
            e.app.panel_action(action(kind));
            settle(&mut e.app);
            press(&mut e.app, KeyCode::Char('\\'));
            press(&mut e.app, KeyCode::Char('f'));
            assert!(e.app.tool_full(), "{kind:?}: `f` was eaten");
        }
    });
}

#[test]
fn toolwin_a_question_and_the_job_window_open_over_the_git_diff() {
    with_lang(Lang::Ko, || {
        let diff = |e: &mut Env| {
            press(&mut e.app, KeyCode::Enter);
            tick_until(&mut e.app, "the diff is up", |a| a.compare.is_some());
        };
        let (mut e, gate) = over_a_job(Kind::Git);
        diff(&mut e);
        advance(AFTER);
        e.app.tick();
        assert!(e.app.job_window().is_some());
        drop(gate);

        let (mut e, gate) = over_a_job(Kind::Git);
        diff(&mut e);
        press(&mut e.app, KeyCode::Down);
        gate.release();
        tick_until(&mut e.app, "asks or waits", |a| {
            a.pending_conflict.is_some() || asks(a)
        });
        // the user was just there: it waits, and the diff says so
        assert!(!asks(&e.app));
        let text = draw_text(&mut e.app, 120, 40);
        assert!(text.contains("덮어쓸지"), "{text}");
        advance(1001);
        e.app.tick();
        assert!(asks(&e.app));
        advance(401);
        press(&mut e.app, KeyCode::Esc);
        assert!(!asks(&e.app), "the question has the keys");
        assert!(e.app.compare.is_some(), "the diff stays under it");
    });
}

#[test]
fn toolwin_an_f_key_that_ends_the_typing_does_nothing_else() {
    with_lang(Lang::Ko, || {
        // Git: F2 stages the file under the cursor
        let mut e = filtering(Kind::Git, MonitorTab::Processes, "a");
        e.app.git_writer = Some(Arc::new(crate::git_do::Writer::alone(Duration::from_secs(
            3600,
        ))));
        let dir = e.src.path().to_path_buf();
        let staged = || {
            let out = std::process::Command::new("git")
                .envs(crate::gitstat::testgit::alone())
                .arg("-C")
                .arg(&dir)
                .args(["diff", "--cached", "--name-only"])
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout).into_owned()
        };
        press(&mut e.app, KeyCode::F(2));
        assert!(!e.app.pane_typing());
        // a write is under way from the press that starts it, so nothing has
        // to be waited for to see that none was
        assert!(
            !e.app.git_write.running(),
            "the press that ended the typing staged"
        );
        assert_eq!(staged(), "");
        press(&mut e.app, KeyCode::F(2));
        // what the check above looks at does show a write that was started
        assert!(e.app.git_write.running());
        tick_until(&mut e.app, "staged", |_| staged().contains("a.txt"));

        // Docker: F8 asks about removing the container under the cursor
        let mut e = filtering(Kind::Docker, MonitorTab::Processes, "w");
        press(&mut e.app, KeyCode::F(8));
        assert!(!e.app.pane_typing());
        assert!(
            e.app.dialog.is_none(),
            "the press that ended the typing acted"
        );
        press(&mut e.app, KeyCode::F(8));
        assert!(e.app.dialog.is_some());
    });
}

/// HDIR-359: the shell's keys, a bound one and `\ !`, are the window's.
#[test]
fn toolwin_keeps_the_keys_of_the_shell() {
    with_lang(Lang::Ko, || {
        for kind in Kind::ALL {
            let mut e = open_at(kind, 120, 40);
            let cfg: crate::keymap::KeysConfig =
                toml::from_str("[bind]\nsubshell = \"Ctrl+F9\"").unwrap();
            e.app.settings.keymap = crate::keymap::build(&cfg).0;
            press_mods(&mut e.app, KeyCode::F(9), KeyModifiers::CONTROL);
            assert_eq!(e.app.tool_window(), Some(kind));
            assert!(e.app.pending_shell.is_none(), "{kind:?}: the bound key");
            press(&mut e.app, KeyCode::Char('\\'));
            press(&mut e.app, KeyCode::Char('!'));
            assert!(e.app.pending_shell.is_none(), "{kind:?}: the leader");
        }
    });
}

#[test]
fn toolwin_disk_usage_closed_by_hand_forgets_the_jump() {
    with_lang(Lang::Ko, || {
        let mut e = open_at(Kind::DiskUsage, 120, 40);
        press(&mut e.app, KeyCode::Char('o'));
        assert!(e.app.window_jump.is_some(), "the panel is reading");
        press(&mut e.app, KeyCode::Esc);
        assert_eq!(e.app.tool_window(), None);
        assert!(e.app.window_jump.is_none());
    });
}

#[test]
fn toolwin_nothing_opens_over_the_trust_screen() {
    with_lang(Lang::Ko, || {
        let mut e = env();
        draw_text(&mut e.app, 120, 40);
        let gate = copying(&mut e);
        crate::gitstat::testgit::git(e.src.path(), &["config", "strange.key", "1"]);
        e.app.panel_action(Action::Git);
        settle(&mut e.app);
        assert!(e.app.git.as_ref().is_some_and(GitPane::asks));
        advance(AFTER * 4);
        e.app.tick();
        assert_eq!(e.app.job_window(), None);
        press(&mut e.app, KeyCode::Down);
        gate.release();
        tick_until(&mut e.app, "asks or waits", |a| {
            a.pending_conflict.is_some() || asks(a)
        });
        advance(1001);
        e.app.tick();
        assert!(!asks(&e.app));
        let text = draw_text(&mut e.app, 120, 40);
        assert!(text.contains("덮어쓸지"), "{text}");
        press(&mut e.app, KeyCode::Esc);
        advance(1001);
        e.app.tick();
        assert!(asks(&e.app), "it opens once the screen is closed");
    });
}

#[test]
fn toolwin_a_small_screen_gives_it_the_whole() {
    with_lang(Lang::Ko, || {
        for kind in Kind::ALL {
            for (w, h) in [(40, 15), (20, 5), (120, 8), (120, 19)] {
                let mut e = open_at(kind, w, h);
                assert!(e.app.tool_full(), "{kind:?} {w}x{h}");
                let open = draw_text(&mut e.app, w, h);
                press(&mut e.app, KeyCode::Esc);
                assert_eq!(e.app.tool_window(), None, "{kind:?} {w}x{h}");
                assert_ne!(open, draw_text(&mut e.app, w, h), "{kind:?} {w}x{h}");
            }
        }
    });
}

#[test]
fn toolwin_a_resize_changes_the_size_shown_and_not_the_one_kept() {
    with_lang(Lang::Ko, || {
        for kind in [
            Kind::DiskUsage,
            Kind::Monitor,
            Kind::Services,
            Kind::Packages,
        ] {
            let mut e = open_at(kind, 120, 40);
            assert!(!e.app.tool_full(), "{kind:?}");
            draw_text(&mut e.app, 120, 8);
            assert!(e.app.tool_full(), "{kind:?}: too low for a window");
            press(&mut e.app, KeyCode::Char('f'));
            draw_text(&mut e.app, 120, 40);
            assert!(!e.app.tool_full(), "{kind:?}: the size stays");
        }
    });
}

#[test]
fn toolwin_the_commit_form_gets_its_own_editor_and_nothing_else_does() {
    with_lang(Lang::Ko, || {
        let mut e = commit_form();
        queue_terminal_work(&mut e.app);
        assert_eq!(takes_the_terminal(&e.app), [false; 4]);
        // as the form's editor button leaves it
        e.app.git_write.editing =
            crate::temp_copy::folder("hdir-test-", &std::env::temp_dir()).ok();
        assert_eq!(takes_the_terminal(&e.app), [true, false, false, false]);
    });
}

// --- HDIR-335 part 2: the logs of a row, followed inside the window ---

use crate::testutil::FakeChild;

const LOG_KINDS: [Kind; 2] = [Kind::Docker, Kind::Services];

fn press_ctrl(app: &mut App, c: char) {
    app.handle_key(KeyEvent::new_with_kind(
        KeyCode::Char(c),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
    ));
}

fn queue_child(e: &Env, kind: Kind) -> FakeChild {
    match kind {
        Kind::Docker => e.docker.streams.child(),
        _ => e.services.streams.child(),
    }
}

fn log(app: &App) -> &FollowPane {
    app.tool_log().expect("a log inside the window")
}

/// Enter on the row under the cursor, and `lines` lines of its log read.
fn open_log(e: &mut Env, kind: Kind, lines: usize) -> FakeChild {
    let child = queue_child(e, kind);
    press(&mut e.app, KeyCode::Enter);
    assert!(e.app.tool_log().is_some(), "{kind:?}: no log in the window");
    for n in 0..lines {
        child.stdout(format!("line-{n:03}\n").as_bytes());
    }
    tick_until(&mut e.app, "the lines are read", |a| {
        let log = log(a);
        log.state == crate::follow_src::State::Following && log.core.total() >= lines
    });
    child
}

fn log_at(kind: Kind, w: u16, h: u16, lines: usize) -> (Env, FakeChild) {
    let mut e = open_at(kind, w, h);
    let child = open_log(&mut e, kind, lines);
    (e, child)
}

/// The colour of the first letter of `piece` on the screen.
fn colour_on_screen(app: &mut App, piece: &str) -> ratatui::style::Color {
    let mut t = Terminal::new(TestBackend::new(120, 40)).unwrap();
    t.draw(|f| app.draw(f)).unwrap();
    let buf = t.backend().buffer();
    let letters: Vec<String> = piece.chars().map(String::from).collect();
    let (x, y) = (0..40)
        .flat_map(|y| (0..120).map(move |x| (x, y)))
        .find(|&(x, y)| {
            (letters.iter().zip(x..)).all(|(c, x)| x < 120 && buf[(x, y)].symbol() == c)
        })
        .unwrap_or_else(|| panic!("{piece} is not on the screen"));
    buf[(x, y)].fg
}

#[test]
fn toollog_the_setting_switches_the_colours_of_every_log() {
    for kind in LOG_KINDS {
        let mut e = open_at(kind, 120, 40);
        let child = open_log(&mut e, kind, 1);
        child.stdout(b"FATAL no answer\n");
        tick_until(&mut e.app, "the line is read", |a| log(a).core.total() >= 2);
        let plain = e.app.theme.fg;
        assert_ne!(colour_on_screen(&mut e.app, "FATAL"), plain, "{kind:?}");
        e.app.settings.log_colors = false;
        assert_eq!(colour_on_screen(&mut e.app, "FATAL"), plain, "{kind:?}");
    }
    let (t, mut app, _f) = fixture_trash();
    let path = t.path().join("app.log");
    fs::write(&path, "FATAL no answer\n").unwrap();
    let plain = app.theme.fg;
    // beside the files and full
    for full in [false, true] {
        app.settings.log_colors = true;
        let mut pane = FollowPane::detached(path.clone());
        pane.ingest(crate::follow_src::Event::Data(
            b"FATAL no answer\n".to_vec(),
        ));
        pane.full = full;
        app.follow = Some(pane);
        assert_ne!(colour_on_screen(&mut app, "FATAL"), plain, "full: {full}");
        app.settings.log_colors = false;
        assert_eq!(colour_on_screen(&mut app, "FATAL"), plain, "full: {full}");
    }
    app.follow = None;
    // F3
    app.settings.log_colors = true;
    let mut v = crate::viewer::Viewer::loading(path);
    v.set_preview(crate::preview::Preview::Text {
        lines: vec!["FATAL no answer".into()],
        truncated: false,
    });
    app.viewer = Some(v);
    assert_ne!(colour_on_screen(&mut app, "FATAL"), plain);
    app.settings.log_colors = false;
    assert_eq!(colour_on_screen(&mut app, "FATAL"), plain);
}

#[test]
fn toollog_enter_opens_it_inside_the_same_window_at_its_size() {
    with_lang(Lang::Ko, || {
        for kind in LOG_KINDS {
            for toggled in [false, true] {
                let mut e = open_at(kind, 120, 40);
                if toggled {
                    press(&mut e.app, KeyCode::Char('f'));
                }
                let full = e.app.tool_full();
                let _child = open_log(&mut e, kind, 3);
                assert!(e.app.follow.is_none(), "{kind:?}: not beside the panel");
                assert_eq!(e.app.tool_window(), Some(kind));
                assert_eq!(e.app.tool_full(), full, "{kind:?}");
                let text = draw_text(&mut e.app, 120, 40);
                assert!(text.contains("line-002"), "{kind:?}\n{text}");
                assert!(!text.contains("nginx") && !text.contains("ssh.service loaded"));
            }
        }
    });
}

#[test]
fn toollog_snapshot_modal_and_full_screen_at_120x40() {
    with_lang(Lang::Ko, || {
        for (kind, title) in [
            (Kind::Services, "journalctl ssh.service"),
            (Kind::Docker, "docker logs web"),
        ] {
            let mut e = env();
            draw_text(&mut e.app, 120, 40);
            if kind == Kind::Services {
                e.app.toggle_panel_count();
            }
            e.app.panel_action(action(kind));
            settle(&mut e.app);
            if kind == Kind::Docker {
                press(&mut e.app, KeyCode::Char('f'));
            }
            let _child = open_log(&mut e, kind, 50);
            let text = draw_text(&mut e.app, 120, 40);
            let r = rows(&text);
            let (left, top, right, bottom) = match kind {
                Kind::Services => (6, 2, 113, 37),
                _ => (0, 0, 119, 39),
            };
            assert_eq!(
                (
                    r[top][left],
                    r[top][right],
                    r[bottom][left],
                    r[bottom][right]
                ),
                ('┌', '┐', '└', '┘'),
                "\n{text}"
            );
            let head: String = r[top].iter().filter(|c| **c != '\0').collect();
            assert!(
                head.contains("따라가는 중") && head.contains(title),
                "{head}"
            );
            // the newest is at the bottom, over the keys
            let last: String = r[bottom - 2].iter().collect();
            assert!(last.contains("line-049"), "\n{text}");
            let keys: String = r[bottom - 1].iter().filter(|c| **c != '\0').collect();
            for want in ["&/\\ f 필터", "f 전체", "Esc 위로"] {
                assert!(keys.contains(want), "{want}: {keys}");
            }
            assert!(!keys.contains("패널"), "{keys}");
            if kind == Kind::Services {
                let beside: String = r[5][..6].iter().collect();
                assert!(!beside.trim().is_empty(), "the panel beside it\n{text}");
            }
        }
    });
}

#[test]
fn toollog_f_toggles_the_size_and_it_is_kept() {
    with_lang(Lang::Ko, || {
        for kind in LOG_KINDS {
            let (mut e, _child) = log_at(kind, 120, 40, 1);
            let first = e.app.tool_full();
            press(&mut e.app, KeyCode::Char('f'));
            assert_eq!(e.app.tool_full(), !first, "{kind:?}");
            assert!(e.app.tool_log().is_some_and(|l| !l.typing()), "{kind:?}");
            // the list has the size the log was left in
            press(&mut e.app, KeyCode::Esc);
            assert!(e.app.tool_log().is_none(), "{kind:?}");
            assert_eq!(e.app.tool_full(), !first, "{kind:?}");

            let (mut e, _child) = log_at(kind, 79, 30, 1);
            press(&mut e.app, KeyCode::Char('f'));
            assert!(e.app.tool_full(), "{kind:?}");
            draw_text(&mut e.app, 120, 40);
            assert!(!e.app.tool_full(), "{kind:?}");
        }
    });
}

#[test]
fn toollog_esc_clears_the_filter_and_the_search_then_leaves() {
    with_lang(Lang::Ko, || {
        for kind in LOG_KINDS {
            let mut e = open_at(kind, 120, 40);
            let full = e.app.tool_full();
            // the list's filter stays through the log
            type_text(&mut e.app, if kind == Kind::Docker { "/w" } else { "/s" });
            press(&mut e.app, KeyCode::Enter);
            let kept = filter_of(&e.app, kind);
            assert!(!kept.is_empty(), "{kind:?}");
            let _child = open_log(&mut e, kind, 5);
            for (start, keep) in [("filter", false), ("filter", true), ("search", true)] {
                if start == "filter" {
                    press_ctrl(&mut e.app, 'f');
                } else {
                    press(&mut e.app, KeyCode::Char('/'));
                }
                type_text(&mut e.app, "line");
                assert!(log(&e.app).typing(), "{kind:?} {start}");
                if keep {
                    press(&mut e.app, KeyCode::Enter);
                }
                press(&mut e.app, KeyCode::Esc);
                let l = log(&e.app);
                assert!(!l.typing(), "{kind:?} {start} {keep}");
                assert_eq!(l.core.filter(), None, "{kind:?} {start} {keep}");
                assert_eq!(l.core.query(), None, "{kind:?} {start} {keep}");
            }
            press(&mut e.app, KeyCode::Esc);
            assert!(e.app.tool_log().is_none(), "{kind:?}");
            assert_eq!(e.app.tool_window(), Some(kind));
            assert_eq!(e.app.tool_full(), full);
            assert_eq!(filter_of(&e.app, kind), kept, "{kind:?}");
            press(&mut e.app, KeyCode::Esc);
            assert_eq!(filter_of(&e.app, kind), "", "{kind:?}");
            press(&mut e.app, KeyCode::Esc);
            assert_eq!(e.app.tool_window(), None, "{kind:?}");
        }
    });
}

#[test]
fn toollog_it_follows_pauses_when_scrolled_up_and_resumes() {
    with_lang(Lang::Ko, || {
        for kind in LOG_KINDS {
            let (mut e, child) = log_at(kind, 120, 40, 100);
            assert!(draw_text(&mut e.app, 120, 40).contains("line-099"));
            for (up, back) in [
                (KeyCode::Up, KeyCode::Char('G')),
                (KeyCode::PageUp, KeyCode::End),
            ] {
                press(&mut e.app, up);
                assert!(!log(&e.app).core.following(), "{kind:?} {up:?}");
                press(&mut e.app, back);
                assert!(log(&e.app).core.following(), "{kind:?} {back:?}");
            }
            press(&mut e.app, KeyCode::PageUp);
            let top = log(&e.app).core.top();
            child.stdout(b"later \x1b[31mred\x1b[0m\x07\n");
            tick_until(&mut e.app, "the line is read", |a| {
                log(a).core.new_count() == 1
            });
            assert_eq!(log(&e.app).core.top(), top, "{kind:?}: paused");
            press(&mut e.app, KeyCode::End);
            let text = draw_text(&mut e.app, 120, 40);
            assert!(text.contains("later red"), "{kind:?}\n{text}");
        }
    });
}

#[test]
fn toollog_the_end_of_it_is_told_inside_the_window() {
    with_lang(Lang::Ko, || {
        for kind in LOG_KINDS {
            for code in [0, 1] {
                let (mut e, child) = log_at(kind, 120, 40, 1);
                child.stderr(b"No such container: web\n");
                child.end(Some(code));
                tick_until(&mut e.app, "it has ended", |a| {
                    log(a).state != crate::follow_src::State::Following
                });
                let text = draw_text(&mut e.app, 120, 40);
                let told = match code {
                    0 => "로그가 끝남",
                    _ => "No such container",
                };
                assert!(text.contains(told), "{kind:?} {code}\n{text}");
                press(&mut e.app, KeyCode::Esc);
                assert!(e.app.tool_log().is_none());
                assert_eq!(e.app.tool_window(), Some(kind));
            }
        }
    });
}

/// The row under the list's cursor, its scope, and how often it was asked.
fn list_state(e: &Env, kind: Kind) -> (Option<String>, String, usize) {
    if kind == Kind::Docker {
        let row = e.app.docker.as_ref().and_then(|p| p.selected());
        let asked = e.docker.calls.lock().unwrap().len();
        (row.map(|c| c.name.clone()), String::new(), asked)
    } else {
        let p = e.app.services.as_ref().unwrap();
        let asked = e.services.calls.lock().unwrap().len();
        (
            p.selected().map(|u| u.name.clone()),
            format!("{:?}", p.scope()),
            asked,
        )
    }
}

#[test]
fn toollog_no_key_reaches_the_panel_or_the_list() {
    with_lang(Lang::Ko, || {
        let keys = [
            KeyCode::Tab,
            KeyCode::BackTab,
            KeyCode::F(2),
            KeyCode::F(3),
            KeyCode::F(4),
            KeyCode::F(5),
            KeyCode::F(6),
            KeyCode::F(8),
            KeyCode::Delete,
            KeyCode::Enter,
            KeyCode::Char('r'),
            KeyCode::Char('d'),
            KeyCode::Down,
            KeyCode::Home,
            KeyCode::Char('\\'),
            KeyCode::Char('d'),
        ];
        for kind in LOG_KINDS {
            for ending in ["live", "ended", "gone"] {
                let gone = Arc::new(AtomicBool::new(false));
                let mut e = env();
                let there = Arc::clone(&gone);
                e.docker = FakeDocker::new(move |a| {
                    let ps = a.first().is_some_and(|a| a == "ps");
                    crate::testutil::ok(&if ps && !there.load(Ordering::SeqCst) {
                        format!(
                            "{{\"ID\":\"{}\",\"Names\":\"api\",\"State\":\"running\"}}\n\
                             {{\"ID\":\"{}\",\"Names\":\"web\",\"State\":\"running\"}}\n",
                            "a".repeat(12),
                            "b".repeat(12)
                        )
                    } else {
                        String::new()
                    })
                });
                e.app.docker_local = Some(e.docker.clone());
                e.services = FakeSystemd::listing(
                    "cron.service loaded active running Cron\n\
                     ssh.service loaded active running Secure Shell\n",
                );
                e.app.services_local = Some(e.services.clone());
                draw_text(&mut e.app, 120, 40);
                let at = e.app.panels[0]
                    .entries
                    .iter()
                    .position(|x| x.name == "a.txt")
                    .unwrap();
                e.app.panels[0].cursor = at;
                e.app.panel_action(action(kind));
                settle(&mut e.app);
                press(&mut e.app, KeyCode::Down);
                // (beside the files Tab goes to them: `beside`)
                press(&mut e.app, KeyCode::Char('f'));
                let child = open_log(&mut e, kind, 1);
                if ending != "live" {
                    gone.store(ending == "gone", Ordering::SeqCst);
                    child.end(Some(i32::from(ending == "gone")));
                    tick_until(&mut e.app, "it has ended", |a| {
                        log(a).state != crate::follow_src::State::Following
                    });
                }
                let here = (
                    e.app.active,
                    e.app.panels[0].cursor,
                    e.app.panels[0].cwd.clone(),
                );
                let list = list_state(&e, kind);
                for key in keys {
                    // Enter in an ended log follows it again
                    if ending != "live" && key == KeyCode::Enter {
                        continue;
                    }
                    press(&mut e.app, key);
                    e.app.tick();
                    let what = format!("{kind:?} {ending} {key:?}");
                    assert!(e.app.tool_log().is_some(), "{what}");
                    assert!(e.app.dialog.is_none(), "{what}");
                    let menu = e.app.leader.as_ref().map(|(c, _)| *c);
                    assert!(menu.is_none_or(|c| c == Context::Follow), "{what}");
                    assert!(e.app.pending_monitor.is_none(), "{what}");
                    let now = (
                        e.app.active,
                        e.app.panels[0].cursor,
                        e.app.panels[0].cwd.clone(),
                    );
                    assert_eq!(now, here, "{what}");
                    assert_eq!(list_state(&e, kind), list, "{what}");
                }
                assert!(e.src.path().join("a.txt").exists());
                press(&mut e.app, KeyCode::Esc);
                assert!(e.app.tool_log().is_none(), "{kind:?} {ending}");
                assert_eq!(e.app.tool_window(), Some(kind), "{ending}");
            }
        }
    });
}

#[test]
fn toollog_the_job_keys_open_over_it_and_it_stays_where_it_was() {
    with_lang(Lang::Ko, || {
        for kind in LOG_KINDS {
            for (name, way) in WAYS {
                let (mut e, _child) = log_at(kind, 120, 40, 100);
                press(&mut e.app, KeyCode::PageUp);
                let top = log(&e.app).core.top();
                way(&mut e.app);
                assert!(e.app.job_list.is_some(), "{kind:?} {name}");
                press(&mut e.app, KeyCode::Esc);
                assert!(e.app.job_list.is_none(), "{kind:?} {name}");
                let core = &log(&e.app).core;
                assert_eq!((core.top(), core.following()), (top, false), "{name}");

                // and a job window that was hidden
                let mut e = env();
                draw_text(&mut e.app, 120, 40);
                let gate = copying(&mut e);
                e.app.panel_action(action(kind));
                settle(&mut e.app);
                let _child = open_log(&mut e, kind, 1);
                advance(AFTER);
                e.app.tick();
                assert!(e.app.job_window().is_some(), "{kind:?}: over the log");
                advance(401);
                press(&mut e.app, KeyCode::Esc);
                assert_eq!(e.app.job_window(), None);
                way(&mut e.app);
                assert!(e.app.job_window().is_some(), "{kind:?} {name}");
                advance(401);
                press(&mut e.app, KeyCode::Esc);
                assert!(e.app.tool_log().is_some(), "{kind:?} {name}");
                drop(gate);
            }
        }
    });
}

#[test]
fn toollog_a_question_and_the_job_window_open_over_an_idle_one() {
    with_lang(Lang::Ko, || {
        for kind in LOG_KINDS {
            // keys the question has no use for: the log would pause, scroll
            // or close on them
            for key in [KeyCode::Char(' '), KeyCode::Up, KeyCode::Char('q')] {
                let (mut e, gate) = over_a_job(kind);
                let _child = open_log(&mut e, kind, 100);
                draw_text(&mut e.app, 120, 40);
                assert!(e.app.calm(), "{kind:?}: an idle log is in nothing's way");
                gate.release();
                tick_until(&mut e.app, "asks or waits", |a| {
                    a.pending_conflict.is_some() || asks(a)
                });
                advance(1001);
                e.app.tick();
                assert!(asks(&e.app), "{kind:?}");
                let top = log(&e.app).core.top();
                advance(401);
                press(&mut e.app, key);
                let what = format!("{kind:?} {key:?}");
                assert!(e.app.dialog.is_none(), "{what}");
                assert!(e.app.tool_log().is_some(), "{what}");
                let core = &log(&e.app).core;
                assert_eq!((core.top(), core.following()), (top, true), "{what}");
                e.app.job.as_ref().unwrap().handle.cancel();
                wait_idle(&mut e.app);
            }
        }
    });
}

#[test]
fn toollog_nothing_opens_while_a_search_or_filter_is_typed() {
    with_lang(Lang::Ko, || {
        for kind in LOG_KINDS {
            for search in [false, true] {
                let (mut e, gate) = over_a_job(kind);
                let _child = open_log(&mut e, kind, 1);
                if search {
                    press(&mut e.app, KeyCode::Char('/'));
                } else {
                    press_ctrl(&mut e.app, 'f');
                }
                assert!(log(&e.app).typing());
                advance(AFTER * 4);
                e.app.tick();
                assert_eq!(e.app.job_window(), None, "{kind:?}");
                gate.release();
                tick_until(&mut e.app, "the question waits", |a| {
                    a.pending_conflict.is_some() || asks(a)
                });
                advance(5000);
                e.app.tick();
                assert!(!asks(&e.app), "{kind:?}");
                press(&mut e.app, KeyCode::Esc);
                advance(1001);
                e.app.tick();
                assert!(asks(&e.app), "{kind:?}: once the input is done");
            }
        }
    });
}

#[test]
fn toollog_an_idle_one_holds_no_terminal_work() {
    with_lang(Lang::Ko, || {
        for kind in LOG_KINDS {
            for w in [120, 79] {
                let (mut e, _child) = log_at(kind, w, 30, 1);
                queue_terminal_work(&mut e.app);
                assert_eq!(takes_the_terminal(&e.app), [true; 4], "{kind:?} {w}");
                press(&mut e.app, KeyCode::Char('/'));
                assert_eq!(takes_the_terminal(&e.app), [false; 4], "{kind:?} {w}");
                press(&mut e.app, KeyCode::Esc);
                assert_eq!(takes_the_terminal(&e.app), [true; 4], "{kind:?} {w}");
            }
        }
    });
}

#[test]
fn toollog_the_process_ends_with_the_log_the_window_and_the_app() {
    with_lang(Lang::Ko, || {
        for kind in LOG_KINDS {
            for how in ["Esc", "q", "window", "other window", "quit"] {
                let (mut e, child) = log_at(kind, 120, 40, 1);
                assert!(!child.killed(), "{kind:?}");
                match how {
                    "Esc" => press(&mut e.app, KeyCode::Esc),
                    "q" => press(&mut e.app, KeyCode::Char('q')),
                    "window" => e.app.panel_action(action(kind)),
                    "other window" => e.app.panel_action(Action::Monitor),
                    _ => e.app.terminate(),
                }
                // the app is still there: the log let go of it, not the drop
                child.wait_killed();
                assert!(e.app.tool_log().is_none(), "{kind:?} {how}");
                if matches!(how, "Esc" | "q") {
                    assert_eq!(e.app.tool_window(), Some(kind), "{kind:?} {how}");
                }
            }
        }
    });
}

#[test]
fn toollog_the_f_key_in_korean_is_no_text() {
    with_lang(Lang::Ko, || {
        for kind in LOG_KINDS {
            let (mut e, _child) = log_at(kind, 120, 40, 1);
            let full = e.app.tool_full();
            press(&mut e.app, KeyCode::Char('ㄹ'));
            assert!(e.app.hangul_notice.is_some(), "{kind:?}");
            // later than the rest of a paste would come
            advance(2000);
            press(&mut e.app, KeyCode::Esc);
            assert!(e.app.hangul_notice.is_none(), "{kind:?}");
            assert!(e.app.tool_log().is_some(), "{kind:?}: only the box closed");
            assert_eq!(e.app.tool_full(), full, "{kind:?}");
            press(&mut e.app, KeyCode::Char('/'));
            press(&mut e.app, KeyCode::Char('ㄹ'));
            assert!(e.app.hangul_notice.is_none(), "{kind:?}: text here");
        }
    });
}

#[test]
fn toollog_the_help_tells_of_it() {
    for (lang, log) in [(Lang::Ko, "로그"), (Lang::En, "log")] {
        with_lang(lang, || {
            let rows = crate::screen::pane_section(&crate::leader::Leader::default()).rows;
            assert!(
                rows.iter().any(
                    |r| matches!(r, crate::help_table::Row::Pair { key, text, .. }
                    if key == "Enter" && text.contains(log) && text.contains("&, \\ f"))
                ),
                "{lang:?}: {rows:?}"
            );
        });
    }
}

/// Regression guard: the list under a log keeps its cursor.
#[test]
fn toollog_the_list_keeps_its_cursor() {
    with_lang(Lang::Ko, || {
        for kind in LOG_KINDS {
            let mut e = env();
            e.app.docker_local = Some(FakeDocker::listing(&format!(
                "{{\"ID\":\"{}\",\"Names\":\"api\",\"State\":\"running\"}}\n\
                 {{\"ID\":\"{}\",\"Names\":\"web\",\"State\":\"running\"}}\n",
                "a".repeat(12),
                "b".repeat(12)
            )));
            e.app.services_local = Some(FakeSystemd::listing(
                "cron.service loaded active running Cron\n\
                 ssh.service loaded active running Secure Shell\n",
            ));
            draw_text(&mut e.app, 120, 40);
            e.app.panel_action(action(kind));
            settle(&mut e.app);
            let selected = |app: &App| match kind {
                Kind::Docker => app
                    .docker
                    .as_ref()
                    .and_then(|p| p.selected())
                    .map(|c| c.name.clone()),
                _ => app
                    .services
                    .as_ref()
                    .and_then(|p| p.selected())
                    .map(|u| u.name.clone()),
            };
            press(&mut e.app, KeyCode::Down);
            let second = selected(&e.app).expect("a row");
            press(&mut e.app, KeyCode::Enter);
            assert!(e.app.tool_log().is_some(), "{kind:?}");
            press(&mut e.app, KeyCode::Esc);
            assert!(e.app.tool_log().is_none(), "{kind:?}");
            assert_eq!(selected(&e.app), Some(second), "{kind:?}");
        }
    });
}

/// The log goes on under the job list.
#[test]
fn toollog_lines_keep_coming_under_the_job_list() {
    with_lang(Lang::Ko, || {
        for kind in LOG_KINDS {
            let (mut e, child) = log_at(kind, 120, 40, 1);
            leader_w(&mut e.app);
            assert!(e.app.job_list.is_some(), "{kind:?}");
            child.stdout(b"under the list\n");
            tick_until(&mut e.app, "the line is read", |a| log(a).core.total() == 2);
            assert!(e.app.job_list.is_some(), "{kind:?}");
        }
    });
}

#[test]
fn toollog_cancel_all_and_quit_ends_the_process() {
    with_lang(Lang::Ko, || {
        for kind in LOG_KINDS {
            let (mut e, gate) = over_a_job(kind);
            // the red question times its guard from here: the fake clock's
            // start is shared, and may be long before this app's
            e.app.mono_epoch = fake_mono();
            let child = open_log(&mut e, kind, 1);
            e.app.request_quit();
            // past the guard of the window that just opened
            advance(1000);
            press(&mut e.app, KeyCode::Char('X'));
            press(&mut e.app, KeyCode::Left);
            advance(1000);
            press(&mut e.app, KeyCode::Enter);
            assert!(!child.killed(), "{kind:?}: not while the job stops");
            drop(gate);
            tick_until(&mut e.app, "it quits", |a| !a.running);
            child.wait_killed();
            assert!(e.app.tool_log().is_none(), "{kind:?}");
        }
    });
}

/// F10 is `q`: in a log, back to the list.
#[test]
fn toollog_f10_does_what_q_does() {
    with_lang(Lang::Ko, || {
        for kind in LOG_KINDS {
            for key in [KeyCode::Char('q'), KeyCode::F(10)] {
                let (mut e, child) = log_at(kind, 120, 40, 1);
                press(&mut e.app, key);
                assert!(e.app.tool_log().is_none(), "{kind:?} {key:?}");
                assert_eq!(e.app.tool_window(), Some(kind), "{kind:?} {key:?}");
                assert!(e.app.running);
                child.wait_killed();
            }
        }
    });
}

#[test]
fn toollog_an_ended_log_says_how_to_go_on_and_enter_follows_it_again() {
    with_lang(Lang::Ko, || {
        for kind in LOG_KINDS {
            for code in [0, 1] {
                let (mut e, child) = log_at(kind, 120, 40, 1);
                child.end(Some(code));
                tick_until(&mut e.app, "it has ended", |a| {
                    log(a).state != crate::follow_src::State::Following
                });
                let text = draw_text(&mut e.app, 120, 40);
                let what = format!("{kind:?} {code}\n{text}");
                for want in ["Esc 목록", "Enter 다시"] {
                    assert!(text.contains(want), "{want}: {what}");
                }
                for not in ["같은 키", "패널에서", "연결"] {
                    assert!(!text.contains(not), "{not}: {what}");
                }
                if code == 0 {
                    assert!(text.contains("로그 끝남 · "), "the title: {what}");
                }
                let again = queue_child(&e, kind);
                press(&mut e.app, KeyCode::Enter);
                again.stdout(b"once more\n");
                tick_until(&mut e.app, "it follows again", |a| {
                    let l = log(a);
                    l.state == crate::follow_src::State::Following && l.core.total() == 1
                });
                assert!(draw_text(&mut e.app, 120, 40).contains("once more"));
                // a live one is not started anew
                press(&mut e.app, KeyCode::Enter);
                assert!(!again.killed(), "{what}");
                press(&mut e.app, KeyCode::Esc);
                again.wait_killed();
            }
        }
    });
}

#[test]
fn toollog_the_footer_keeps_the_keys_beside_what_it_says() {
    with_lang(Lang::Ko, || {
        for (kind, full) in LOG_KINDS.into_iter().flat_map(|k| [(k, false), (k, true)]) {
            let (mut e, child) = log_at(kind, 120, 40, 1);
            if full {
                press(&mut e.app, KeyCode::Char('f'));
            }
            let check = |app: &mut App, said: &str| {
                let text = draw_text(app, 120, 40);
                assert!(text.contains(said), "{kind:?} {said}\n{text}");
                assert!(says(&text, "Esc", "위로"), "{kind:?} {said}\n{text}");
            };
            press(&mut e.app, KeyCode::Char('/'));
            press(&mut e.app, KeyCode::Char('x'));
            check(&mut e.app, "/x_");
            press(&mut e.app, KeyCode::Esc);
            press(&mut e.app, KeyCode::Char('n'));
            check(&mut e.app, "먼저 /로");
            child.stderr(b"boom\n");
            child.end(Some(1));
            tick_until(&mut e.app, "it has ended", |a| {
                log(a).state != crate::follow_src::State::Following
            });
            check(&mut e.app, "boom");
        }
    });
}

#[test]
fn toollog_what_waits_for_a_typed_search_is_told_in_the_log() {
    with_lang(Lang::Ko, || {
        for kind in LOG_KINDS {
            let (mut e, _child) = log_at(kind, 120, 40, 1);
            press(&mut e.app, KeyCode::Char('/'));
            queue_terminal_work(&mut e.app);
            e.app.tick();
            let text = draw_text(&mut e.app, 120, 40);
            assert!(text.contains("검색·필터 입력을 끝내면"), "{kind:?}\n{text}");
        }
    });
}

fn with_keys(e: &mut Env, table: &str) -> TempDir {
    let cfg = tempfile::tempdir().unwrap();
    fs::write(cfg.path().join("config.toml"), table).unwrap();
    e.app.configure(Some(cfg.path().to_path_buf()), None);
    cfg
}

/// `f` is the window's size there: bound to the filter alone, `&` still opens
/// it and is the key the hint names.
#[test]
fn toollog_a_filter_bound_to_f_alone_still_has_ampersand() {
    with_lang(Lang::Ko, || {
        for kind in LOG_KINDS {
            let mut e = env();
            let _cfg = with_keys(&mut e, "[keys.follow]\nfollow_filter = \"f\"\n");
            draw_text(&mut e.app, 120, 40);
            e.app.panel_action(action(kind));
            settle(&mut e.app);
            press(&mut e.app, KeyCode::Char('f'));
            let _child = open_log(&mut e, kind, 1);
            let text = draw_text(&mut e.app, 120, 40);
            assert!(text.contains("f 전체"), "{kind:?}\n{text}");
            assert!(text.contains("&/\\ f 필터"), "{kind:?}\n{text}");
            press(&mut e.app, KeyCode::Char('&'));
            assert!(e.app.tool_log().is_some_and(|l| l.typing()), "{kind:?}");
        }
    });
}

#[test]
fn toollog_ctrl_m_i_and_bracket_bindings_work_in_it() {
    with_lang(Lang::Ko, || {
        for kind in LOG_KINDS {
            let mut e = env();
            let _cfg = with_keys(
                &mut e,
                "[keys.follow]\nfollow_filter = \"Ctrl+M\"\nsearch = \"Ctrl+I\"\nfollow_pause = \"Ctrl+[\"\n",
            );
            draw_text(&mut e.app, 120, 40);
            e.app.panel_action(action(kind));
            settle(&mut e.app);
            let _child = open_log(&mut e, kind, 1);
            for c in ['m', 'i'] {
                press_ctrl(&mut e.app, c);
                assert!(e.app.tool_log().is_some_and(|l| l.typing()), "{kind:?} {c}");
                press(&mut e.app, KeyCode::Esc);
            }
            press_ctrl(&mut e.app, '[');
            assert!(e.app.tool_log().is_some(), "{kind:?}: not Esc");
            assert!(!log(&e.app).core.following(), "{kind:?}");
        }
    });
}

/// Terminals that pass few chords: plain keys and the leader menu.
#[test]
fn toollog_ampersand_and_the_menu_open_the_filter() {
    with_lang(Lang::Ko, || {
        for kind in LOG_KINDS {
            let (mut e, _child) = log_at(kind, 120, 40, 1);
            let full = e.app.tool_full();
            press(&mut e.app, KeyCode::Char('&'));
            type_text(&mut e.app, "line");
            press(&mut e.app, KeyCode::Enter);
            assert_eq!(log(&e.app).core.filter(), Some("line"), "{kind:?}");
            press(&mut e.app, KeyCode::Esc);
            for lead in ['\\', '₩'] {
                press(&mut e.app, KeyCode::Char(lead));
                let text = draw_text(&mut e.app, 120, 40);
                assert!(e.app.leader.is_some(), "{kind:?} {lead}");
                assert!(text.contains("로그 필터"), "{kind:?} {lead}\n{text}");
                press(&mut e.app, KeyCode::Char('f'));
                assert!(log(&e.app).typing(), "{kind:?} {lead}");
                assert_eq!(e.app.tool_full(), full, "{kind:?}: not the size");
                press(&mut e.app, KeyCode::Esc);
            }
            // Esc closes the menu and nothing else
            press(&mut e.app, KeyCode::Char('\\'));
            press(&mut e.app, KeyCode::Esc);
            assert!(e.app.leader.is_none() && e.app.tool_log().is_some());
            // and it is plain text in the input line
            press(&mut e.app, KeyCode::Char('/'));
            press(&mut e.app, KeyCode::Char('\\'));
            assert!(e.app.leader.is_none(), "{kind:?}");
        }
    });
}

/// Regression guard: the shell's keys (`\ !`, HDIR-349) and the branch key of
/// the Git window (`u`) are no keys of a log, and none of them gets past it.
#[test]
fn toollog_the_shell_and_branch_keys_do_nothing_in_a_log() {
    with_lang(Lang::Ko, || {
        for kind in LOG_KINDS {
            let (mut e, _child) = log_at(kind, 120, 40, 1);
            for key in ['!', 'u', '\\', '!'] {
                press(&mut e.app, KeyCode::Char(key));
                let what = format!("{kind:?} {key}");
                assert!(!e.app.has_pending_subshell(), "{what}");
                assert!(e.app.tool_log().is_some_and(|l| !l.typing()), "{what}");
                assert!(e.app.dialog.is_none(), "{what}");
                assert_eq!(filter_of(&e.app, kind), "", "{what}");
            }
            assert!(e.app.leader.is_none(), "{kind:?}: an unknown key closed it");
        }
    });
}

/// A held Enter on a log that fails at once must not start one stream after
/// another.
#[test]
fn toollog_a_held_enter_does_not_follow_an_ended_log_again() {
    with_lang(Lang::Ko, || {
        for kind in LOG_KINDS {
            let (mut e, child) = log_at(kind, 120, 40, 1);
            child.end(Some(1));
            tick_until(&mut e.app, "it has ended", |a| log(a).ended());
            e.app.handle_key(KeyEvent::new_with_kind(
                KeyCode::Enter,
                KeyModifiers::NONE,
                KeyEventKind::Repeat,
            ));
            assert!(log(&e.app).ended(), "{kind:?}: still the ended one");
        }
    });
}

thread_local! {
    /// (far from the real clock's start, whichever of them began first)
    static ENTER_MS: std::cell::Cell<u64> = const { std::cell::Cell::new(36_000_000) };
}

fn enter_clock() -> std::time::Instant {
    static BASE: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    *BASE.get_or_init(std::time::Instant::now)
        + std::time::Duration::from_millis(ENTER_MS.with(std::cell::Cell::get))
}

/// Most terminals send the repeats of a held key as presses.
#[test]
fn toollog_a_held_enter_sent_as_presses_does_not_start_stream_after_stream() {
    with_lang(Lang::Ko, || {
        for kind in LOG_KINDS {
            let (mut e, child) = log_at(kind, 120, 40, 1);
            e.app.mono = enter_clock;
            e.app.mono_epoch = enter_clock();
            child.end(Some(1));
            tick_until(&mut e.app, "it has ended", |a| log(a).ended());
            let second = queue_child(&e, kind);
            press(&mut e.app, KeyCode::Enter);
            assert!(!log(&e.app).ended(), "{kind:?}: started again");
            second.end(Some(1));
            tick_until(&mut e.app, "it has ended again", |a| log(a).ended());
            let third = queue_child(&e, kind);
            for _ in 0..10 {
                ENTER_MS.with(|c| c.set(c.get() + 50));
                press(&mut e.app, KeyCode::Enter);
                assert!(log(&e.app).ended(), "{kind:?}: the key is held");
            }
            ENTER_MS.with(|c| c.set(c.get() + 250));
            press(&mut e.app, KeyCode::Enter);
            assert!(!log(&e.app).ended(), "{kind:?}: pressed once more");
            // (closed before it has begun, it would not begin at all)
            third.stdout(b"begun\n");
            tick_until(&mut e.app, "it has begun", |a| log(a).core.total() == 1);
            press(&mut e.app, KeyCode::Esc);
            third.wait_killed();
        }
    });
}

/// Esc is for the window that has the keys, also held on as it closes.
#[test]
fn toolwin_table_esc_never_clears_the_filter_of_the_files() {
    for kind in Kind::ALL {
        let mut e = open_at(kind, 120, 40);
        e.app.panels[0].set_filter("a");
        for _ in 0..5 {
            if e.app.tool_window().is_none() {
                break;
            }
            press(&mut e.app, KeyCode::Esc);
        }
        assert_eq!(e.app.tool_window(), None, "{kind:?}");
        let held = KeyEvent::new_with_kind(KeyCode::Esc, KeyModifiers::NONE, KeyEventKind::Repeat);
        e.app.handle_key(held);
        assert_eq!(e.app.panels[0].filter(), Some("a"), "{kind:?}");
    }
}
