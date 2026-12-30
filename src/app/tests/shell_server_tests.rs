//! HDIR-406: the shell of a server's panel, beside that of this computer.
//! The programs are stand-ins: no shell and no `ssh` is started.

use super::job_window::{advance, fake_mono};
use super::shell_tests::{Fake, Seen, keys, until};
use super::*;
use crate::i18n::{Lang, with_lang};
use crate::testutil::{FakeCmd, ok, session};
use std::sync::atomic::Ordering;

struct Shells {
    /// In the order they were started, with what they were started with.
    started: Mutex<Vec<(shell_glue::Start, Arc<Seen>)>>,
}

impl Shells {
    fn seen(&self, i: usize) -> Arc<Seen> {
        Arc::clone(&self.started.lock().unwrap()[i].1)
    }
    fn count(&self) -> usize {
        self.started.lock().unwrap().len()
    }
}

/// The left panel on this computer, the right one on the server `prod`.
fn app_of() -> (TempDir, App, Arc<Shells>) {
    let tmp = tempfile::tempdir().unwrap();
    fs::write(tmp.path().join("a.txt"), "A").unwrap();
    let here = tmp.path().to_path_buf();
    let mut app = App::with_trash(here.clone(), here, Arc::new(FakeTrash::new()));
    app.mono = fake_mono;
    app.ask_guard = Duration::ZERO;
    app.shell_path = "/bin/zsh".into();
    let shells = Arc::new(Shells {
        started: Mutex::default(),
    });
    let to = Arc::clone(&shells);
    app.shell_start = Arc::new(move |start| {
        let seen = Seen::new();
        if start.server.is_some() {
            seen.program.set("/usr/bin/bash".into()).unwrap();
            *seen.folder.lock().unwrap() = Some("/srv/my app".into());
        } else {
            *seen.folder.lock().unwrap() = Some(start.cwd.clone());
        }
        let pty = Fake(Arc::clone(&seen));
        to.started.lock().unwrap().push((start, seen));
        Ok(Box::new(pty))
    });
    let cmd = FakeCmd::new(|_| ok(""));
    app.panels[1].location = Location::Remote(session(cmd));
    app.panels[1].cwd = "/srv/my app".into();
    draw_text(&mut app, 120, 30);
    (tmp, app, shells)
}

/// `\ ;` on that panel, until the shell runs.
fn open_on(app: &mut App, panel: usize) {
    app.active = panel;
    keys(app, "\\;");
    until(app, |a| a.shell_pane_is_live());
}

fn to_files(app: &mut App) {
    keys(app, "\\");
    press(app, KeyCode::Tab);
    assert!(!app.shell_takes_keys());
}

fn ctrl_r(app: &mut App) {
    app.handle_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL));
}

fn said(app: &App) -> &str {
    app.status.as_deref().unwrap_or_default()
}

#[test]
fn a_server_panel_gets_a_shell_on_the_server_in_its_folder() {
    let (_tmp, mut app, shells) = app_of();
    app.truecolor = true;
    open_on(&mut app, 1);
    {
        let started = shells.started.lock().unwrap();
        let start = &started[0].0;
        let on = app.panels[1].location.session().unwrap();
        let argv = crate::remote::remote_panel_shell_argv(&on.target, b"/srv/my app", true);
        assert_eq!(start.argv, argv);
        assert_eq!(start.cwd, PathBuf::from("/"));
        assert!(Arc::ptr_eq(start.server.as_ref().unwrap(), on));
    }
    let shot = draw_text(&mut app, 120, 30);
    assert!(shot.contains("prod · bash"), "{shot}");
    keys(&mut app, "ls");
    assert_eq!(shells.seen(0).take_sent(), "ls");
}

#[test]
fn every_place_has_its_own_shell_and_one_is_on_screen() {
    let (_tmp, mut app, shells) = app_of();
    open_on(&mut app, 0);
    keys(&mut app, "here");
    to_files(&mut app);
    open_on(&mut app, 1);
    assert_eq!(shells.count(), 2);
    keys(&mut app, "there");
    to_files(&mut app);
    // Tab goes to the one on screen, whatever the panel
    app.active = 0;
    keys(&mut app, "\\");
    press(&mut app, KeyCode::Tab);
    keys(&mut app, "!");
    to_files(&mut app);
    open_on(&mut app, 0);
    keys(&mut app, "again");
    press(&mut app, KeyCode::Enter);
    // from it the same keys hide it; the server's goes on too
    keys(&mut app, "\\;");
    assert!(!app.shell_shown());
    open_on(&mut app, 1);
    keys(&mut app, "too");
    assert_eq!(shells.count(), 2, "none was started twice");
    assert_eq!(shells.seen(0).take_sent(), "hereagain\r");
    assert_eq!(shells.seen(1).take_sent(), "there!too");
    assert_eq!(shells.seen(0).ended.load(Ordering::SeqCst), 0);
}

#[test]
fn a_hidden_shell_that_ends_makes_room_for_a_new_one() {
    let (_tmp, mut app, shells) = app_of();
    open_on(&mut app, 1);
    to_files(&mut app);
    open_on(&mut app, 0);
    advance(5000);
    shells.seen(0).exits(0);
    app.tick();
    assert_eq!(app.status, None);
    assert!(app.shell_takes_keys(), "the other one is left alone");
    keys(&mut app, "x");
    assert_eq!(shells.seen(1).take_sent(), "x");
    to_files(&mut app);
    open_on(&mut app, 1);
    assert_eq!(shells.count(), 3);
}

#[test]
fn a_connection_that_breaks_is_told() {
    with_lang(Lang::Ko, || {
        let (_tmp, mut app, shells) = app_of();
        open_on(&mut app, 1);
        shells.seen(0).says("last words");
        advance(60_000);
        shells.seen(0).exits(255);
        app.tick();
        assert_eq!(
            said(&app),
            "셸이 끝남, 서버와 끊긴 것으로 보임: prod · 아무 키나 누르면 닫힘"
        );
        assert!(draw_text(&mut app, 120, 30).contains("last words"));
        press(&mut app, KeyCode::Enter);
        assert!(!app.shell_is_open());
        // out of sight
        open_on(&mut app, 1);
        to_files(&mut app);
        open_on(&mut app, 0);
        advance(60_000);
        shells.seen(1).exits(255);
        app.tick();
        assert_eq!(said(&app), "셸이 끝남, 서버와 끊긴 것으로 보임: prod");
        assert!(app.shell_takes_keys());
        // 255 of a shell here is its own
        to_files(&mut app);
        app.status = None;
        shells.seen(2).exits(255);
        app.tick();
        assert_eq!(app.status, None);
    });
}

#[test]
fn a_dead_connection_opens_nothing_and_leaves_the_shell_there_is() {
    let (_tmp, mut app, shells) = app_of();
    open_on(&mut app, 0);
    to_files(&mut app);
    app.active = 1;
    let on = Arc::clone(app.panels[1].location.session().unwrap());
    on.set_alive(false);
    keys(&mut app, "\\;");
    assert_eq!(said(&app), disconnected_msg());
    assert!(app.shell_shown() && app.shell_pane_is_live());
    assert_eq!(shells.count(), 1);
}

#[test]
fn quitting_names_the_servers_and_ends_every_shell() {
    with_lang(Lang::Ko, || {
        let (_tmp, mut app, shells) = app_of();
        open_on(&mut app, 1);
        to_files(&mut app);
        open_on(&mut app, 0);
        to_files(&mut app);
        shells.seen(0).busy.store(true, Ordering::SeqCst);
        app.panel_action(Action::Quit);
        assert!(app.running);
        let shot = draw_text(&mut app, 120, 30);
        assert!(shot.contains("패널 셸에서 도는 프로그램 (prod)"), "{shot}");
        // to the one that holds it up, not to the one on screen
        keys(&mut app, ";q");
        assert_eq!(shells.seen(0).take_sent(), "q");
        assert_eq!(shells.seen(1).take_sent(), "");
        app.cancel_all_and_quit(Leaving::Cd, Context::Panel);
        until(&mut app, |a| !a.running);
        app.quit_jobs(Duration::from_millis(50), &mut Vec::new());
        for i in 0..2 {
            let seen = shells.seen(i);
            assert_eq!(seen.ended.load(Ordering::SeqCst), 1, "{i}");
            assert_eq!(seen.finished.load(Ordering::SeqCst), 1, "{i}");
        }
    });
}

#[test]
fn a_shell_nothing_is_known_of_holds_a_quit_up_once_it_was_used() {
    let (_tmp, mut app, shells) = app_of();
    open_on(&mut app, 1);
    shells.seen(0).unknown.store(true, Ordering::SeqCst);
    assert!(app.busy_shells().is_empty(), "nothing was typed yet");
    keys(&mut app, "x");
    to_files(&mut app);
    assert_eq!(app.busy_shells(), ["prod"]);
    shells.seen(0).unknown.store(false, Ordering::SeqCst);
    assert!(app.busy_shells().is_empty());
}

#[test]
fn names_and_folders_go_between_a_server_panel_and_its_shell() {
    let (_tmp, mut app, shells) = app_of();
    open_on(&mut app, 1);
    let seen = shells.seen(0);
    keys(&mut app, "\\c");
    assert_eq!(seen.take_sent(), " cd '/srv/my app'");
    press(&mut app, KeyCode::Enter);
    seen.take_sent();
    *seen.folder.lock().unwrap() = Some("/var/log".into());
    keys(&mut app, "\\g");
    let load = app.panels[1].loading.as_ref().map(|l| l.dir.clone());
    assert_eq!(load, Some("/var/log".into()));
    assert!(app.place_wanted.is_none(), "no folder of this computer");
}

#[test]
fn another_computers_files_are_not_for_this_shell() {
    let (_tmp, mut app, shells) = app_of();
    open_on(&mut app, 1);
    let of_here = app.panels[0].cwd.clone();
    for on_another in [false, true] {
        app.active = 0;
        if on_another {
            let cmd = FakeCmd::new(|_| ok(""));
            let mut other = session(cmd);
            Arc::get_mut(&mut other).unwrap().target.host = "other".into();
            app.panels[0].location = Location::Remote(other);
        }
        for letter in ["n", "c", "g"] {
            app.status = None;
            keys(&mut app, &format!("\\{letter}"));
            assert!(app.status.is_some(), "{letter}");
            assert_eq!(shells.seen(0).take_sent(), "", "{letter}");
        }
        assert_eq!(app.panels[0].cwd, of_here);
        assert!(app.panels[0].loading.is_none());
    }
    // the same server over a connection made again is the same place
    let cmd = FakeCmd::new(|_| ok(""));
    app.panels[0].location = Location::Remote(session(cmd));
    app.panels[0].cwd = "/srv".into();
    keys(&mut app, "\\c");
    assert_eq!(shells.seen(0).take_sent(), " cd /srv");
}

#[test]
fn a_command_waits_for_the_servers_word() {
    let (_tmp, mut app, shells) = app_of();
    open_on(&mut app, 1);
    let seen = shells.seen(0);
    seen.unknown.store(true, Ordering::SeqCst);
    keys(&mut app, "\\c");
    assert_eq!(seen.looked.load(Ordering::SeqCst), 1);
    advance(1000);
    app.tick();
    assert_eq!(seen.take_sent(), "");
    seen.unknown.store(false, Ordering::SeqCst);
    app.tick();
    assert_eq!(seen.take_sent(), " cd '/srv/my app'");
    press(&mut app, KeyCode::Enter);
    seen.take_sent();
    // a program is in front: told, nothing typed
    seen.unknown.store(true, Ordering::SeqCst);
    keys(&mut app, "\\c");
    seen.unknown.store(false, Ordering::SeqCst);
    seen.busy.store(true, Ordering::SeqCst);
    app.tick();
    assert_eq!(seen.take_sent(), "");
    assert!(app.status.is_some());
    seen.busy.store(false, Ordering::SeqCst);
    // a search in the history was begun: its line is not the prompt's
    ctrl_r(&mut app);
    seen.take_sent();
    keys(&mut app, "\\c");
    assert_eq!(seen.take_sent(), "");
    app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
    seen.take_sent();
    // a key typed meanwhile, or the files, end the wait
    for ends in [KeyCode::Char('x'), KeyCode::Tab] {
        seen.unknown.store(true, Ordering::SeqCst);
        keys(&mut app, "\\c");
        if ends == KeyCode::Tab {
            keys(&mut app, "\\");
        }
        press(&mut app, ends);
        seen.take_sent();
        seen.unknown.store(false, Ordering::SeqCst);
        app.tick();
        assert_eq!(seen.take_sent(), "", "{ends:?}");
    }
    // no word at all
    keys(&mut app, "\\");
    press(&mut app, KeyCode::Tab);
    seen.unknown.store(true, Ordering::SeqCst);
    keys(&mut app, "\\c");
    advance(6000);
    app.tick();
    assert!(app.status.is_some());
    seen.unknown.store(false, Ordering::SeqCst);
    app.tick();
    assert_eq!(seen.take_sent(), "");
}

#[test]
fn what_a_program_on_the_server_is_given_is_no_text_on_the_prompt() {
    let (_tmp, mut app, shells) = app_of();
    open_on(&mut app, 1);
    let seen = shells.seen(0);
    // Enter was typed and the server has not said yet that `vi` runs
    seen.unknown.store(true, Ordering::SeqCst);
    keys(&mut app, "jj");
    seen.unknown.store(false, Ordering::SeqCst);
    seen.busy.store(true, Ordering::SeqCst);
    app.tick();
    seen.busy.store(false, Ordering::SeqCst);
    seen.take_sent();
    keys(&mut app, "\\c");
    assert_eq!(seen.take_sent(), " cd '/srv/my app'");
}

#[test]
fn remote_panel_shell_colours_frame_only_and_keeps_inner_pty_cells_default() {
    use ratatui::style::Color;
    let (_tmp, mut app, _shells) = app_of();
    open_on(&mut app, 1);
    assert_eq!(app.shell_theme().name, "night-owl");
    let night_owl = crate::theme::builtin("night-owl").unwrap();
    let local = app.theme.clone();
    assert_ne!(night_owl.border_active, local.border_active);
    assert_ne!(night_owl.status_bg, local.status_bg);

    let mut term = Terminal::new(TestBackend::new(120, 30)).unwrap();
    term.draw(|f| app.draw(f)).unwrap();
    let buf = term.backend().buffer().clone();

    // Shell pane opens beside panel 1 (on the left half, x in 0..60).
    // Pin exact side path row cell (row 1, left half) -> remote theme bg/title, NOT local bg.
    assert_eq!(
        buf[(50, 1)].bg,
        night_owl.status_bg,
        "side path row of remote panel shell must use remote theme bg"
    );
    // Pin exact border corner cell (0, 3), below the rule -> remote border_active.
    assert_eq!(
        buf[(0, 3)].fg,
        night_owl.border_active,
        "remote panel shell border corner must use remote border_active"
    );

    // Inner PTY cells keep default background (Color::Reset), not painted with remote bg.
    assert_eq!(
        buf[(10, 10)].bg,
        Color::Reset,
        "inner PTY cells must keep their own default background"
    );

    // Top F-key bar stays local.
    assert!(
        (0..120).all(|x| buf[(x, 0)].bg != night_owl.fkey_label_bg),
        "F-key bar stays local"
    );

    // Full-screen shell (\ f): its bottom status row keeps local status colours,
    // while inner PTY cells still keep Color::Reset.
    keys(&mut app, "\\f");
    term.draw(|f| app.draw(f)).unwrap();
    let buf = term.backend().buffer().clone();
    assert_eq!(
        buf[(10, 29)].bg,
        local.status_bg,
        "full-screen shell status row must keep local status_bg"
    );
    assert_eq!(
        buf[(10, 29)].fg,
        local.status_fg,
        "full-screen shell status row must keep local status_fg"
    );
    assert_eq!(
        buf[(10, 10)].bg,
        Color::Reset,
        "full-screen inner PTY cells must keep Color::Reset"
    );
}

/// HDIR-538: a program that prints 24-bit colours whatever `COLORTERM` says.
#[test]
fn rgb_of_a_program_in_the_shell_is_mapped_to_256_colours() {
    use ratatui::style::Color;
    let (_tmp, mut app, shells) = app_of();
    open_on(&mut app, 1);
    shells.seen(0).says("\x1b[38;2;250;128;10mRGBSHELL");
    let rgb = Color::Rgb(250, 128, 10);
    for (color, want) in [
        (config::ColorMode::Truecolor, rgb),
        (config::ColorMode::Color256, crate::theme::to_256(rgb)),
    ] {
        app.settings.color = color;
        app.sync_truecolor();
        app.tick();
        let mut term = Terminal::new(TestBackend::new(120, 30)).unwrap();
        term.draw(|f| app.draw(f)).unwrap();
        let cells = &term.backend().buffer().content;
        let at = cells
            .windows(8)
            .position(|w| {
                w.iter()
                    .map(|c| c.symbol())
                    .eq("RGBSHELL".split("").filter(|s| !s.is_empty()))
            })
            .expect("the text is on screen");
        assert_eq!(cells[at].fg, want, "{color:?}");
    }
}
