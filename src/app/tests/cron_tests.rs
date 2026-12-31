//! The scheduled jobs pane in the app (HDIR-326). `crontab` itself is never
//! run: a test build starts with a runner that reaches nothing, and these
//! tests put a crontab in memory in its place.

use super::*;
use crate::cron_run::fake::Fake;
use crate::cron_sys::Read;
use crate::cron_view::{Change, Verb};
use crate::testutil::{FakeCmd, fail, ok, session};
use std::sync::atomic::{AtomicBool, Ordering};

fn later(app: &mut App) {
    thread_local! {
        static BASE: Instant = Instant::now();
        static MS: std::cell::Cell<u64> = const { std::cell::Cell::new(36_000_000) };
    }
    fn mono() -> Instant {
        BASE.with(|b| *b) + Duration::from_millis(MS.with(|m| m.get()))
    }
    app.mono = mono;
    app.mono_epoch = BASE.with(|b| *b);
    MS.with(|m| m.set(m.get() + 1000));
}

fn wait_for(app: &mut App, what: &str, ok: impl Fn(&mut App) -> bool) {
    let start = Instant::now();
    while !ok(app) {
        assert!(start.elapsed() < Duration::from_secs(30), "{what}");
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn screen(app: &mut App, w: u16, h: u16) -> String {
    use unicode_width::UnicodeWidthStr;
    let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
    t.draw(|f| app.draw(f)).unwrap();
    let buf = t.backend().buffer().clone();
    (0..h)
        .map(|y| {
            let mut row = String::new();
            let mut x = 0;
            while x < w {
                let sym = buf[(x, y)].symbol();
                row.push_str(sym);
                x += sym.width().max(1) as u16;
            }
            row
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn loaded(app: &mut App) {
    wait_for(app, "the list", |a| {
        a.cron.as_ref().is_some_and(|p| !p.loading() && !p.busy())
    });
}

fn noon() -> i64 {
    crate::clock::civil_to_unix(2025, 12, 23, 12, 0, 0)
}

fn utc(ts: i64) -> Option<crate::clock::LocalTime> {
    crate::cron_schedule::fixed_local(ts, 0)
}

/// An app whose crontab is `tab`, with the pane open and its list in.
pub(super) fn open(tab: &str) -> (Arc<Fake>, TempDir, TempDir, App) {
    let fake = Fake::with(tab);
    let (t, mut app, _f) = fixture_trash();
    let backups = tempfile::tempdir().unwrap();
    app.cron_local = Some(fake.clone());
    app.cron_backups = Some(backups.path().to_path_buf());
    app.panel_action(Action::Cron);
    if let Some(p) = app.cron.as_mut() {
        p.now = noon;
        p.zone = utc;
    }
    loaded(&mut app);
    (fake, t, backups, app)
}

fn typed(app: &mut App, s: &str) {
    for c in s.chars() {
        press(app, KeyCode::Char(c));
    }
}

#[test]
fn a_test_build_has_no_crontab_unless_a_test_brings_one() {
    let (_t, mut app, _f) = fixture_trash();
    assert!(app.cron_local.is_some() && app.cron_backups.is_none());
    app.panel_action(Action::Cron);
    loaded(&mut app);
    assert!(screen(&mut app, 120, 20).contains("crontab을 찾을 수 없음"));
}

#[test]
fn the_leader_x_e_and_the_palette_open_it_and_q_closes_it() {
    let (fake, _t, _b, mut app) = open("1 * * * * a\n");
    press(&mut app, KeyCode::Char('q'));
    assert!(app.cron.is_none());
    app.cron_local = Some(fake);
    typed(&mut app, "\\xe");
    assert!(app.cron.is_some(), "leader x e");
    loaded(&mut app);
    press(&mut app, KeyCode::Esc);
    assert!(app.cron.is_none());
    assert!(matches!(
        crate::palette::offer(Action::Cron),
        crate::palette::Offer::Yes
    ));
}

#[test]
fn the_window_keeps_the_keys_and_the_leader_menu_has_them() {
    let (_f, _t, _b, mut app) = open("# 백업\n1 * * * * a\n");
    let shown = screen(&mut app, 120, 24);
    for want in [
        "예약 작업",
        "매시 01분",
        "12-23(화) 12:01",
        "# 백업",
        "a 추가",
    ] {
        assert!(shown.contains(want), "{want}\n{shown}");
    }
    press(&mut app, KeyCode::Char('\\'));
    let menu = screen(&mut app, 120, 24);
    for want in ["추가", "편집", "켜기/끄기", "삭제", "새로고침"] {
        assert!(menu.contains(want), "{want}\n{menu}");
    }
    press(&mut app, KeyCode::Char('a'));
    assert!(app.cron_form.is_some(), "the menu adds");
    press(&mut app, KeyCode::Esc);
    // the form had the keys, then the window again
    assert!(app.cron_takes_keys());
    // a narrow window shows it alone
    app.term_width = 40;
    assert!(app.tool_full());
    assert!(screen(&mut app, 40, 20).contains("예약 작업"));
}

#[test]
fn a_job_is_typed_with_a_backslash_percent_and_saved() {
    let (fake, _t, _b, mut app) = open("A=1\n");
    press(&mut app, KeyCode::Char('a'));
    typed(&mut app, "@daily");
    press(&mut app, KeyCode::Tab);
    typed(&mut app, "date +\\%F \\ ㅇ");
    assert!(app.leader.is_none(), "a backslash is text in the form");
    press(&mut app, KeyCode::Enter);
    typed(&mut app, "날짜");
    let shown = screen(&mut app, 120, 24);
    for want in [
        "예약 작업 추가",
        "매일 00:00",
        "12-24(수) 00:00",
        "date +\\%F",
    ] {
        assert!(shown.contains(want), "{want}\n{shown}");
    }
    press(&mut app, KeyCode::Enter);
    wait_for(&mut app, "saved", |a| a.cron_form.is_none());
    loaded(&mut app);
    assert_eq!(
        fake.tab().unwrap(),
        "A=1\n# 날짜\n@daily date +\\%F \\ ㅇ\n"
    );
    assert_eq!(app.status.as_deref(), Some("예약 작업 추가함: @daily"));
}

#[test]
fn delete_asks_and_a_bare_enter_cancels() {
    let (fake, _t, _b, mut app) = open("1 * * * * secretCMD\n2 * * * * b\n");
    for key in [KeyCode::Char('d'), KeyCode::F(8), KeyCode::Delete] {
        press(&mut app, key);
        let shown = screen(&mut app, 120, 24);
        assert!(shown.contains("예약 작업 삭제"), "{key}: {shown}");
        later(&mut app);
        press(&mut app, KeyCode::Enter);
        assert!(app.dialog.is_none());
        assert!(!fake.calls().contains(&"install".to_string()));
    }
    press(&mut app, KeyCode::Char('d'));
    later(&mut app);
    press(&mut app, KeyCode::Left);
    later(&mut app);
    press(&mut app, KeyCode::Enter);
    wait_for(&mut app, "deleted", |a| a.status.is_some());
    assert_eq!(fake.tab().unwrap(), "2 * * * * b\n");
    let status = app.status.clone().unwrap();
    assert_eq!(status, "예약 작업 삭제함: 1 * * * *");
}

#[test]
fn saving_an_untouched_job_writes_nothing() {
    // no final newline: an install would add one
    let (fake, _t, _b, mut app) = open("# c\n1 * * * * a");
    let installs = || fake.calls().iter().filter(|c| *c == "install").count();
    press(&mut app, KeyCode::Char('e'));
    for _ in 0..3 {
        press(&mut app, KeyCode::Enter);
    }
    wait_for(&mut app, "closed", |a| a.cron_form.is_none());
    loaded(&mut app);
    assert_eq!(installs(), 0);
    assert_eq!(app.status.as_deref(), Some("바뀐 것이 없음"));
    assert_eq!(fake.tab().unwrap(), "# c\n1 * * * * a");
    // a change is written, with the newline cron needs
    press(&mut app, KeyCode::Char('e'));
    press(&mut app, KeyCode::Tab);
    typed(&mut app, "b");
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Enter);
    wait_for(&mut app, "saved", |a| a.cron_form.is_none());
    loaded(&mut app);
    assert_eq!(installs(), 1);
    assert_eq!(fake.tab().unwrap(), "# c\n1 * * * * ab\n");
}

#[test]
fn a_change_underneath_is_refused_and_the_form_keeps_what_was_typed() {
    let (fake, _t, _b, mut app) = open("1 * * * * a\n");
    press(&mut app, KeyCode::Char('e'));
    press(&mut app, KeyCode::Tab);
    typed(&mut app, "bc");
    fake.state.lock().unwrap().tab = Some(b"9 * * * * other\n".to_vec());
    // Enter goes to the comment, then saves
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Enter);
    wait_for(&mut app, "refused", |a| {
        a.cron_form
            .as_ref()
            .is_some_and(|f| !f.saving && f.error.is_some())
    });
    let shown = screen(&mut app, 120, 24);
    assert!(shown.contains("바뀜") && shown.contains("abc"), "{shown}");
    assert_eq!(fake.tab().unwrap(), "9 * * * * other\n");
}

#[test]
fn a_refused_empty_install_and_a_warning_are_on_the_screen() {
    let (fake, _t, _b, mut app) = open("1 * * * * a\n");
    app.run_cron_write(Change {
        base: Read::Content(b"1 * * * * a\n".to_vec()),
        new: Vec::new(),
        allow_empty: false,
        verb: Verb::Delete,
        label: "1 * * * *".into(),
    });
    wait_for(&mut app, "refused", |a| a.status.is_some());
    let shown = screen(&mut app, 120, 24);
    assert!(shown.contains("예약 작업 저장 실패"), "{shown}");
    assert!(shown.contains("빈 내용"), "{shown}");
    assert_eq!(fake.tab().unwrap(), "1 * * * * a\n");
    // the failure window takes a key only after a moment
    later(&mut app);
    press(&mut app, KeyCode::Esc);
    later(&mut app);
    assert!(app.cron.is_some(), "Esc closed the window, not the pane");

    fake.state.lock().unwrap().warn = "Warning: Step size 90".into();
    loaded(&mut app);
    let before = fake.tab();
    app.burst = true;
    press(&mut app, KeyCode::Char('t'));
    app.burst = false;
    assert!(app.status.as_ref().unwrap().contains("한꺼번에"));
    assert_eq!(fake.tab(), before, "a paste writes nothing");
    app.status = None;
    press(&mut app, KeyCode::Char('t'));
    wait_for(&mut app, "written", |a| a.status.is_some());
    let shown = screen(&mut app, 160, 24);
    assert!(shown.contains("Warning: Step size 90"), "{shown}");
}

#[test]
fn another_pane_takes_the_form_with_it() {
    for action in [
        Action::Services,
        Action::Docker,
        Action::Monitor,
        Action::DiskUsage,
    ] {
        let (_f, _t, _b, mut app) = open("");
        press(&mut app, KeyCode::Char('a'));
        assert!(app.cron_form.is_some());
        // however it is reached, no form is left to swallow keys unseen
        app.panel_action(action);
        assert!(
            app.cron.is_none() && app.cron_form.is_none(),
            "{action:?}: {:?}",
            app.status
        );
    }
}

#[test]
fn a_full_screen_pane_shows_a_failed_write_in_its_footer() {
    let (_f, _t, _b, mut app) = open("1 * * * * a\n");
    app.term_width = 40;
    assert!(app.tool_full());
    app.run_cron_write(Change {
        base: Read::Content(b"1 * * * * a\n".to_vec()),
        new: Vec::new(),
        allow_empty: false,
        verb: Verb::Delete,
        label: "1 * * * *".into(),
    });
    wait_for(&mut app, "refused", |a| a.status.is_some());
    let shown = screen(&mut app, 40, 24);
    assert!(shown.contains("빈 내용"), "{shown}");
}

#[test]
fn a_server_panel_writes_its_own_crontab_and_no_system_file() {
    let tab = Arc::new(Mutex::new(b"30 9 * * * remote-job\n".to_vec()));
    let t = Arc::clone(&tab);
    let cmd = FakeCmd::new(move |a| {
        let cmd = crate::testutil::remote_cmd(a).unwrap_or("");
        if cmd.contains("mktemp -d") {
            // the script: the server answers well and keeps the new text
            t.lock().unwrap().clear();
            ok("")
        } else if cmd.contains("'crontab'") {
            ok(&String::from_utf8_lossy(&t.lock().unwrap()))
        } else {
            ok("+0900\x00\x001000\nme\x00/etc/crontab\x0017 * * * * root run-parts\n\0")
        }
    });
    let (dir, mut app, _f) = fixture_trash();
    // the app's own ssh is the fake too: nothing real is started
    app.cmd = cmd.clone();
    app.cron_backups = Some(dir.path().join("cron-backup"));
    app.panels[0].location = Location::Remote(session(Arc::clone(&cmd)));
    app.panels[0].cwd = PathBuf::from("/srv");
    app.panel_action(Action::Cron);
    loaded(&mut app);
    let shown = screen(&mut app, 140, 24);
    assert!(
        shown.contains("prod") && shown.contains("remote-job"),
        "{shown}"
    );
    // the title says nothing of it; the system jobs head does
    assert!(!shown.contains("· 읽기 전용"), "{shown}");
    // the system's job beside it takes no change
    press(&mut app, KeyCode::Down);
    for n in [4, 2, 8] {
        let cmd = crate::leader::Cmd::Key(n);
        let got = app.why_not_cmd(Context::Cron, cmd);
        assert_eq!(got.as_deref(), Some("읽기 전용 항목"), "F{n}");
    }
    for c in ['e', 't', 'd'] {
        app.status = None;
        press(&mut app, KeyCode::Char(c));
        assert!(app.cron_form.is_none() && app.dialog.is_none(), "{c}");
        let status = app.status.clone().unwrap_or_default();
        assert!(status.contains("읽기 전용"), "{c}: {status}");
    }
    assert!(cmd.stdins.lock().unwrap().is_empty());
    press(&mut app, KeyCode::Up);
    app.status = None;
    // delete the only job: asked, then sent over stdin
    press(&mut app, KeyCode::Char('d'));
    later(&mut app);
    press(&mut app, KeyCode::Left);
    later(&mut app);
    press(&mut app, KeyCode::Enter);
    wait_for(&mut app, "written", |a| {
        !a.cron_writing() && a.status.is_some()
    });
    let stdins = cmd.stdins.lock().unwrap().clone();
    assert_eq!(stdins, [b"30 9 * * * remote-job\n".to_vec()]);
    assert!(tab.lock().unwrap().is_empty(), "{:?}", app.status);
}

/// A server panel with the cron pane on it: `install` is what the script's
/// run answers, and while `down` is set nothing gets through.
fn server_pane(
    install: impl Fn() -> crate::session::CmdOutput + Send + Sync + 'static,
    down: Arc<AtomicBool>,
) -> (Arc<FakeCmd>, TempDir, App) {
    let cmd = FakeCmd::new(move |a| {
        let cmd = crate::testutil::remote_cmd(a).unwrap_or("");
        if down.load(Ordering::SeqCst) {
            fail(255, "ssh: connect to host prod: Connection refused\n")
        } else if cmd.contains("mktemp -d") {
            install()
        } else if cmd.contains("'crontab'") {
            ok("1 * * * * curl -pSECRET\n")
        } else {
            ok("+0900\n")
        }
    });
    let (dir, mut app, _f) = fixture_trash();
    // the app's own ssh is the fake too: nothing real is started
    app.cmd = cmd.clone();
    app.cron_backups = Some(dir.path().join("cron-backup"));
    app.panels[0].location = Location::Remote(session(Arc::clone(&cmd)));
    app.panels[0].cwd = PathBuf::from("/srv");
    app.panel_action(Action::Cron);
    loaded(&mut app);
    (cmd, dir, app)
}

fn delete_the_job(app: &mut App) {
    press(app, KeyCode::Char('d'));
    later(app);
    press(app, KeyCode::Left);
    later(app);
    press(app, KeyCode::Enter);
    wait_for(app, "ended", |a| !a.cron_writing() && a.status.is_some());
    loaded(app);
}

#[test]
fn what_a_server_s_crontab_prints_does_not_reach_the_status_line() {
    for code in [
        None,
        Some(0),
        Some(1),
        Some(82),
        Some(83),
        Some(84),
        Some(255),
    ] {
        let (_cmd, _dir, mut app) = server_pane(
            move || crate::session::CmdOutput {
                code,
                ..fail(
                    0,
                    "hdir-crontab-err:\n0 1 * * * curl -pSECRET\n\
                     \"/tmp/hdir-cron.a/new\":1: curl -pSECRET\n\
                     Warning: curl -pSECRET\n",
                )
            },
            Default::default(),
        );
        delete_the_job(&mut app);
        let status = app.status.clone().unwrap();
        assert!(!status.contains("SECRET"), "{code:?}: {status}");
        // the failure box, which is also printed when hdir ends
        for f in app.fail_box.waiting() {
            let said = format!("{} {} {:?}", f.title, f.summary, f.details);
            assert!(!said.contains("SECRET"), "{code:?}: {said}");
        }
        assert_eq!(
            app.fail_box.is_empty(),
            code == Some(0) && status.contains("삭제함")
        );
    }
}

#[test]
fn a_write_that_loses_the_server_is_told_once_and_reconnects_as_usual() {
    let down = Arc::new(AtomicBool::new(false));
    let d = Arc::clone(&down);
    let (cmd, _dir, mut app) = server_pane(
        move || {
            d.store(true, Ordering::SeqCst);
            fail(255, "Connection to prod closed by remote host.\n")
        },
        Arc::clone(&down),
    );
    delete_the_job(&mut app);
    let status = app.status.clone().unwrap();
    assert!(status.contains("확인하지 못함"), "{status}");
    // told in a box, once
    app.dismiss_failures();
    // the read after it found the link gone
    let alive = |app: &App| app.panels[0].location.session().unwrap().is_alive();
    assert!(!alive(&app));
    let shown = screen(&mut app, 160, 24);
    assert!(shown.contains("Enter로 재연결"), "{shown}");
    // nothing goes on by itself, and nothing more is written
    let sent = cmd.remote_cmds().len();
    for _ in 0..50 {
        app.tick();
    }
    press(&mut app, KeyCode::Char('d'));
    assert!(app.dialog.is_none());
    assert_eq!(cmd.remote_cmds().len(), sent);
    assert_eq!(cmd.stdins.lock().unwrap().len(), 1);
    // the panel's Enter reconnects, and the window opened again reads
    down.store(false, Ordering::SeqCst);
    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::Enter);
    wait_for(&mut app, "reconnected", |a| alive(a));
    app.panel_action(Action::Cron);
    loaded(&mut app);
    assert!(screen(&mut app, 160, 24).contains("1 * * * *"));
}

#[test]
fn the_action_has_a_config_name() {
    assert_eq!(Action::from_name("cron"), Some(Action::Cron));
    assert_eq!(Action::Cron.name(), "cron");
}

#[test]
fn opening_another_pane_closes_it() {
    let (_f, _t, _b, mut app) = open("");
    app.panel_action(Action::Services);
    assert!(app.cron.is_none() && app.services.is_some());
    app.panel_action(Action::Cron);
    assert!(app.services.is_none() && app.cron.is_some());
    app.panel_action(Action::Cron);
    assert!(app.cron.is_none());
}

// ---- one panel (HDIR-323)

#[test]
fn seventy_nine_columns_give_the_window_the_whole_screen() {
    let (_f, _t, _b, mut app) = open("1 * * * * a\n");
    screen(&mut app, 120, 20);
    let text = screen(&mut app, 79, 20);
    assert!(app.tool_full(), "{text}");
    assert!(
        text.contains("예약 작업") && !text.contains("UpDir"),
        "{text}"
    );
    let text = screen(&mut app, 80, 20);
    assert!(!app.tool_full(), "{text}");
    assert!(
        text.contains("예약 작업") && text.contains("UpDir"),
        "{text}"
    );
}

#[test]
fn beside_the_files_it_hides_the_other_panel_in_full_screen_none() {
    let (_f, _t, _b, mut app) = open("");
    screen(&mut app, 120, 20);
    assert!(app.other_panel_hidden());
    // full screen it lies over both, and moves neither
    press(&mut app, KeyCode::Char('f'));
    screen(&mut app, 120, 20);
    assert!(!app.other_panel_hidden());
}

// ---- a write whose pane is gone

const JOB: &str = "# 백업\n1 * * * * secretCMD\n";

/// Switch the job off and close the pane before the result is taken.
fn close_over_a_write(app: &mut App, close: Action) -> String {
    press(app, KeyCode::Char('t'));
    app.status = None;
    app.panel_action(close);
    assert!(app.cron.is_none());
    wait_for(app, "the result", |a| a.status.is_some());
    let status = app.status.clone().unwrap();
    assert!(!status.contains("secretCMD"), "{status}");
    status
}

#[test]
fn a_write_that_ends_after_the_pane_is_closed_is_still_told() {
    let (fake, _t, _b, mut app) = open(JOB);
    let status = close_over_a_write(&mut app, Action::Cron);
    assert_eq!(status, "예약 작업 끔: 1 * * * *");
    assert!(fake.tab().unwrap().contains("#hdir-off#"));
}

#[test]
fn its_warning_is_told_when_another_pane_took_the_place() {
    let (fake, _t, _b, mut app) = open(JOB);
    fake.state.lock().unwrap().warn = "Warning: Step size 90".into();
    let status = close_over_a_write(&mut app, Action::Services);
    assert!(
        status.contains("1 * * * *") && status.contains("Warning: Step size 90"),
        "{status}"
    );
}

#[test]
fn its_failure_is_told_with_the_jobs_name() {
    let (fake, _t, _b, mut app) = open(JOB);
    fake.state.lock().unwrap().tab = Some(b"9 * * * * other\n".to_vec());
    let status = close_over_a_write(&mut app, Action::Cron);
    assert!(
        status.contains("1 * * * *") && status.contains("바뀜"),
        "{status}"
    );
    assert!(screen(&mut app, 120, 24).contains("예약 작업 저장 실패"));
}

#[test]
fn a_result_from_a_closed_pane_leaves_a_new_form_alone() {
    let (_f, _t, _b, mut app) = open(JOB);
    press(&mut app, KeyCode::Char('t'));
    app.status = None;
    app.panel_action(Action::Cron);
    app.panel_action(Action::Cron);
    // the new pane's list, without taking the old result
    while app.cron.as_mut().unwrap().loading() {
        app.cron.as_mut().unwrap().tick();
        std::thread::sleep(Duration::from_millis(2));
    }
    press(&mut app, KeyCode::Char('a'));
    assert!(app.cron_form.is_some());
    wait_for(&mut app, "the result", |a| a.status.is_some());
    assert!(app.cron_form.is_some());
    assert_eq!(app.status.as_deref(), Some("예약 작업 끔: 1 * * * *"));
}

// ---- quitting while a write runs, and the failure box

#[test]
fn quitting_during_a_write_asks_first() {
    for closed in [false, true] {
        let (_f, _t, _b, mut app) = open(JOB);
        app.settings.confirm_quit = false;
        // the result is not taken: the write is still under way to the app
        press(&mut app, KeyCode::Char('t'));
        if closed {
            app.panel_action(Action::Cron);
        }
        app.request_quit();
        assert!(app.running, "closed={closed}");
        let shown = screen(&mut app, 120, 24);
        assert!(
            shown.contains("작업이 끝나면 hdir를 끝낼 수 있습니다"),
            "{shown}"
        );
        assert!(shown.contains("crontab 쓰기"), "{shown}");
        assert!(!shown.contains("secretCMD") || !closed, "{shown}");
    }
}

#[test]
fn the_failure_box_shows_over_the_full_screen_pane() {
    let (_f, _t, _b, mut app) = open("1 * * * * a\n");
    screen(&mut app, 70, 24);
    assert!(app.tool_full());
    app.run_cron_write(Change {
        base: Read::Content(b"1 * * * * a\n".to_vec()),
        new: Vec::new(),
        allow_empty: false,
        verb: Verb::Delete,
        label: "1 * * * *".into(),
    });
    wait_for(&mut app, "refused", |a| a.status.is_some());
    let shown = screen(&mut app, 70, 24);
    assert!(shown.contains("예약 작업 저장 실패"), "{shown}");
}

/// The headings and the notes between the jobs are passed over.
#[test]
fn cron_the_mouse_goes_to_a_job() {
    let tab = "# one\n0 1 * * * a\nMAILTO=x\n0 2 * * * b\n\n0 3 * * * c\n";
    let (_fake, _t, _b, mut app) = open(tab);
    super::mouse::rows_take_the_cursor(&mut app, 3);
}

// ---- what does not work now is dim, and says why (HDIR-431)

const WHY_CMDS: [crate::leader::Cmd; 6] = [
    crate::leader::Cmd::Key(7),
    crate::leader::Cmd::Key(4),
    crate::leader::Cmd::Key(2),
    crate::leader::Cmd::Key(8),
    crate::leader::Cmd::Key(5),
    crate::leader::Cmd::Action(Action::Quit),
];

#[test]
fn why_not_the_cron_menu_table() {
    let check = |app: &App, state: &str, want: [Option<&str>; 6]| {
        for (cmd, want) in WHY_CMDS.iter().zip(want) {
            let got = app.why_not_cmd(Context::Cron, *cmd);
            assert_eq!(got.as_deref(), want, "{state}: {cmd:?}");
        }
    };
    let (_f, _t, _b, mut app) = open("1 * * * * a\n");
    check(&app, "a job", [None; 6]);
    // written on a worker whose answer is not taken yet
    press(&mut app, KeyCode::Char('t'));
    let b = Some(crate::cron_view::busy());
    check(&app, "writing", [b, b, b, b, None, None]);
    loaded(&mut app);
    app.cron.as_mut().unwrap().reload();
    let l = Some("읽는 중…");
    check(&app, "loading", [l, l, l, l, None, None]);

    let (_f, _t, _b, app) = open("");
    let n = Some("고른 작업이 없음: a로 추가");
    check(&app, "empty", [None, n, n, n, None, None]);

    let (_f, _t, _b, app) = open("not a job\n");
    let u = Some("hdir가 읽을 수 없는 줄. cron은 실행할 수 있음");
    check(&app, "unreadable", [None, u, u, u, None, None]);
}

#[test]
fn why_not_a_dim_cron_entry_only_says_why_and_a_bright_one_works() {
    use crate::leader::Cmd;
    let (fake, _t, _b, mut app) = open("");
    for (key, cmd) in [('e', Cmd::Key(4)), ('t', Cmd::Key(2)), ('d', Cmd::Key(8))] {
        let why = app.why_not_cmd(Context::Cron, cmd);
        assert!(why.is_some(), "{key}");
        app.status = None;
        press(&mut app, KeyCode::Char('\\'));
        press(&mut app, KeyCode::Char(key));
        assert_eq!(app.status, why, "{key}");
        assert!(app.dialog.is_none() && app.cron_form.is_none(), "{key}");
    }
    press(&mut app, KeyCode::Char('\\'));
    press(&mut app, KeyCode::Char('a'));
    assert!(app.cron_form.is_some(), "add opens its form");
    drop(fake);
}
