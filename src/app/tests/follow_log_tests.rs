//! HDIR-184: the log follow pane (`tail -f`).

use super::*;
use crate::follow_src::{Event as FEvent, Follower};
const ALT: KeyModifiers = KeyModifiers::ALT;
const SHIFT: KeyModifiers = KeyModifiers::SHIFT;

/// The usual folder plus `a.log` and a log with a hard name.
fn env() -> (TempDir, App) {
    let (t, mut app) = fixture();
    fs::write(t.path().join("a.log"), "from the file\n").unwrap();
    fs::write(t.path().join("it's 한글 로그.log"), "x\n").unwrap();
    app.panels[0].reload();
    (t, app)
}

/// A pane on `name` fed by the returned sender instead of a worker.
fn attach(app: &mut App, name: &str) -> mpsc::Sender<FEvent> {
    let (tx, rx) = mpsc::channel();
    let path = app.panels[0].cwd.join(name);
    app.follow = Some(FollowPane::with_follower(path, Follower::detached(rx)));
    tx
}

fn send(app: &mut App, tx: &mpsc::Sender<FEvent>, text: &str) {
    tx.send(FEvent::Data(text.as_bytes().to_vec())).unwrap();
    app.tick();
}

fn key_mods(app: &mut App, code: KeyCode, mods: KeyModifiers) {
    press_mods(app, code, mods);
}

fn open_key(app: &mut App) {
    key_mods(app, KeyCode::F(3), SHIFT);
}

fn cols(app: &mut App, w: u16, h: u16, from: u16, to: u16) -> String {
    use unicode_width::UnicodeWidthStr;
    let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
    t.draw(|f| app.draw(f)).unwrap();
    let buf = t.backend().buffer().clone();
    (0..h)
        .map(|y| {
            let mut row = String::new();
            let mut x = from;
            while x < to {
                let sym = buf[(x, y)].symbol();
                row.push_str(sym);
                x += sym.width().max(1) as u16;
            }
            row
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The end of the open pane's worker; waiting on it blocks, no polling.
fn worker_exit(app: &mut App) -> mpsc::Receiver<()> {
    app.follow.as_mut().unwrap().take_worker_exit().unwrap()
}

fn wait_exited(gone: &mpsc::Receiver<()>) {
    assert_eq!(
        gone.recv_timeout(Duration::from_secs(30)),
        Err(mpsc::RecvTimeoutError::Disconnected),
        "the worker did not stop"
    );
}

#[test]
fn the_key_closes_an_open_pane_when_the_cursor_is_not_on_a_file() {
    let (_t, mut app) = env();
    let _tx = attach(&mut app, "a.log");
    app.panels[0].cursor = 0;
    assert!(app.current_file().is_none(), "on `..`");
    open_key(&mut app);
    assert!(app.follow.is_none());
    // nothing open: it only says what it needs
    open_key(&mut app);
    assert!(app.follow.is_none());
    assert!(app.status.is_some());
}

#[test]
fn shift_f3_and_alt_v_open_the_pane_on_the_cursor_file_and_the_panel_keeps_the_keys() {
    for (code, mods) in [(KeyCode::F(3), SHIFT), (KeyCode::Char('v'), ALT)] {
        let (_t, mut app) = env();
        cursor_to(&mut app, "it's 한글 로그.log");
        key_mods(&mut app, code, mods);
        let pane = app.follow.as_ref().expect("opened");
        assert_eq!(pane.path, app.panels[0].cwd.join("it's 한글 로그.log"));
        assert!(!pane.focused && !pane.full);
        let before = app.panels[0].cursor;
        press(&mut app, KeyCode::Up);
        assert_ne!(app.panels[0].cursor, before, "the panel still takes keys");
        assert!(app.follow.is_some());
    }
}

#[test]
fn the_same_file_closes_another_file_switches_and_the_old_worker_stops() {
    let (_t, mut app) = env();
    cursor_to(&mut app, "a.log");
    open_key(&mut app);
    let first = worker_exit(&mut app);
    key_mods(&mut app, KeyCode::Char('v'), ALT);
    assert!(app.follow.is_none(), "the same file closes it");
    wait_exited(&first);
    open_key(&mut app);
    let second = worker_exit(&mut app);
    cursor_to(&mut app, "f.txt");
    open_key(&mut app);
    assert_eq!(
        app.follow.as_ref().unwrap().path,
        app.panels[0].cwd.join("f.txt")
    );
    wait_exited(&second);
    let third = worker_exit(&mut app);
    assert_eq!(
        third.try_recv(),
        Err(mpsc::TryRecvError::Empty),
        "the new worker runs"
    );
    drop(app);
    wait_exited(&third);
}

#[test]
fn a_folder_the_parent_entry_and_the_trash_view_open_nothing() {
    let (_t, mut app) = env();
    for name in ["adir", ".."] {
        cursor_to(&mut app, name);
        open_key(&mut app);
        assert!(app.follow.is_none(), "{name}");
        assert!(app.status.is_some(), "{name}: says why");
    }
    app.status = None;
    app.trash_views[0] = Some(TrashView::new(app.panels[0].cwd.clone()));
    open_key(&mut app);
    assert!(app.follow.is_none());
    let status = app.status.clone().unwrap_or_default();
    assert!(
        status.contains(crate::i18n::t("휴지통에서는 로그를", "in the trash view")),
        "the trash message: {status}"
    );
}

#[test]
fn the_follow_keys_in_the_trash_view_close_an_open_pane_or_say_why_not() {
    for (code, mods) in [(KeyCode::F(3), SHIFT), (KeyCode::Char('v'), ALT)] {
        let (_t, mut app) = env();
        attach(&mut app, "a.log");
        app.trash_views[0] = Some(TrashView::new(app.panels[0].cwd.clone()));
        key_mods(&mut app, code, mods);
        // with the pane beside it the keys went to the pane (closed it)
        // or, when the pane has no focus, the trash view closes it
        assert!(app.follow.is_none(), "{code:?}: closed");
        app.status = None;
        key_mods(&mut app, code, mods);
        assert!(app.follow.is_none());
        let status = app.status.clone().unwrap_or_default();
        assert!(
            status.contains(crate::i18n::t("휴지통에서는 로그를", "in the trash view")),
            "{code:?}: {status}"
        );
        assert!(
            !status.contains(crate::i18n::t("사용할 수 없음", "Not available")),
            "{code:?}: {status}"
        );
    }
}

#[test]
fn a_job_waiting_for_an_answer_shows_in_the_full_screen_pane() {
    let (_tmp, mut app) = super::queue::question_at_t0();
    press(&mut app, KeyCode::F(3)); // the question goes back to the list
    app.dialog = None;
    app.viewer = None;
    assert!(app.ask_notice().is_some());
    let tx = attach(&mut app, "a.log");
    app.follow.as_mut().unwrap().full = true;
    send(&mut app, &tx, "log line\n");
    let text = cols(&mut app, 100, 12, 0, 100);
    assert!(text.contains("log line"), "{text}");
    assert!(
        text.contains(crate::i18n::t("묻고 있음", "asks whether")),
        "{text}"
    );
}

#[test]
fn the_pane_filter_input_keeps_a_question_from_taking_the_keys() {
    for full in [false, true] {
        let (_t, mut app) = env();
        attach(&mut app, "a.log");
        {
            let f = app.follow.as_mut().unwrap();
            f.full = full;
            f.focused = true;
        }
        assert_eq!(app.calm(), !full, "full {full}");
        press(&mut app, KeyCode::Char('&'));
        assert!(app.follow.as_ref().unwrap().core.input.is_some());
        assert!(!app.calm(), "typing a filter: full {full}");
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.calm(), !full, "full {full}");
    }
}

#[test]
fn a_narrow_window_shows_the_panels_while_the_command_line_or_filter_is_open() {
    for open in ["cmdline", "filter"] {
        let (_t, mut app) = env();
        let tx = attach(&mut app, "a.log");
        send(&mut app, &tx, "pane text here\n");
        let narrow = cols(&mut app, 50, 12, 0, 50);
        assert!(narrow.contains("pane text here"), "full when narrow");
        match open {
            "cmdline" => {
                app.cmdline = Some(CmdLine::default());
            }
            _ => {
                app.filter_input = Some(FilterInput::default());
            }
        }
        assert!(!app.follow_takes_keys(), "{open}: the input has the keys");
        let text = cols(&mut app, 50, 12, 0, 50);
        assert!(!text.contains("pane text here"), "{open}: {text}");
        assert!(text.contains("adir"), "{open}: panels shown: {text}");
        app.cmdline = None;
        app.filter_input = None;
        let text = cols(&mut app, 50, 12, 0, 50);
        assert!(text.contains("pane text here"), "{open}: back");
    }
}

/// The active panel shows a (fake) server; `a.log` is its cursor file.
fn on_server(app: &mut App) -> (Arc<crate::testutil::FakeStreamCmd>, Arc<RemoteSession>) {
    let cmd = crate::testutil::FakeStreamCmd::new();
    let sess = cmd.session();
    app.panels[0].location = Location::Remote(Arc::clone(&sess));
    cursor_to(app, "a.log");
    (cmd, sess)
}

fn remote_path(app: &App, name: &str) -> Vec<u8> {
    crate::platform::remote_bytes(app.panels[0].cwd.join(name).as_os_str()).into_owned()
}

#[test]
fn a_remote_file_opens_a_pane_that_follows_it_over_ssh() {
    let (_t, mut app) = env();
    let (cmd, sess) = on_server(&mut app);
    let child = cmd.child();
    let entered = cmd.entered();
    open_key(&mut app);
    entered.recv_timeout(Duration::from_secs(30)).unwrap();
    let pane = app.follow.as_ref().unwrap();
    assert!(pane.session.as_ref().is_some_and(|s| Arc::ptr_eq(s, &sess)));
    assert_eq!(pane.state, crate::follow_src::State::Connecting);
    assert_eq!(
        cmd.remote_cmds()[0].as_bytes(),
        crate::remote::follow_cmd(&remote_path(&app, "a.log"))
    );
    child.stdout("한글 원격 줄\n".as_bytes());
    let text = loop {
        app.tick();
        let t = cols(&mut app, 100, 12, 50, 100);
        if t.contains("원격 줄") {
            break t;
        }
        // the worker thread is real: give it the processor
        std::thread::yield_now();
    };
    assert!(
        text.contains("prod:a.log"),
        "the host is in the title: {text}"
    );
    // the same key closes it, and the child is killed at once
    open_key(&mut app);
    assert!(app.follow.is_none());
    child.wait_killed();
}

#[test]
fn the_same_path_on_another_server_or_here_switches_instead_of_closing() {
    let (_t, mut app) = env();
    let (cmd, sess) = on_server(&mut app);
    let first = cmd.child();
    let entered = cmd.entered();
    open_key(&mut app);
    entered.recv_timeout(Duration::from_secs(30)).unwrap();
    // the same file again closes it
    let second_cmd = crate::testutil::FakeStreamCmd::new();
    let second = second_cmd.child();
    let other = second_cmd.session_at("choi@other.example.com");
    app.panels[0].location = Location::Remote(Arc::clone(&other));
    let entered = second_cmd.entered();
    open_key(&mut app);
    entered.recv_timeout(Duration::from_secs(30)).unwrap();
    let pane = app.follow.as_ref().expect("switched, not closed");
    assert!(
        pane.session
            .as_ref()
            .is_some_and(|s| Arc::ptr_eq(s, &other))
    );
    first.wait_killed(); // the old pane's child is gone
    // and local with the same path is a third file
    app.panels[0].location = Location::Local;
    open_key(&mut app);
    let pane = app.follow.as_ref().expect("switched to the local file");
    assert!(pane.session.is_none());
    second.wait_killed();
    drop(sess);
}

#[test]
fn a_follow_that_ended_is_opened_again_by_the_same_key() {
    let (_t, mut app) = env();
    let (cmd, sess) = on_server(&mut app);
    for full in [false, true] {
        let first = cmd.child();
        open_key(&mut app);
        first.stdout(b"last words\n");
        first.end(Some(255));
        let gone = worker_exit(&mut app);
        wait_exited(&gone);
        app.tick();
        let pane = app.follow.as_mut().unwrap();
        assert_eq!(pane.state, crate::follow_src::State::Lost(None));
        // in the full screen the pane itself takes the key
        pane.full = full;
        let again = cmd.child();
        let entered = cmd.entered();
        open_key(&mut app);
        entered.recv_timeout(Duration::from_secs(30)).unwrap();
        let pane = app.follow.as_ref().expect("opened again, not closed");
        assert_eq!(pane.state, crate::follow_src::State::Connecting);
        assert_eq!(pane.full, full, "shown as it was");
        let text = cols(&mut app, 100, 12, 0, 100);
        assert!(text.contains("last words"), "the old lines stay: {text}");
        open_key(&mut app);
        assert!(app.follow.is_none(), "now it runs: the key closes it");
        again.wait_killed();
    }
    assert!(sess.is_alive());
}

/// The file menu says what the key would do now, also when the log ends
/// while the menu is open.
#[test]
fn the_file_menu_offers_a_log_that_ended_again() {
    let (_t, mut app) = env();
    let (cmd, _sess) = on_server(&mut app);
    let child = cmd.child();
    open_key(&mut app);
    press(&mut app, KeyCode::Char('|'));
    let line = |app: &mut App| {
        cols(app, 100, 24, 0, 100);
        let items = &app.menu.as_ref().expect("a menu").menu.items;
        let mut lines = items.iter().filter(|l| l.starts_with("로그 따라가기"));
        let line = lines.next().expect("the line").clone();
        assert_eq!(lines.next(), None);
        line
    };
    assert!(line(&mut app).starts_with("로그 따라가기 끝내기"));
    child.end(Some(255));
    let gone = worker_exit(&mut app);
    wait_exited(&gone);
    app.tick();
    assert!(app.follow.as_ref().unwrap().can_reopen());
    let now = line(&mut app);
    assert!(!now.contains("끝내기"), "{now}");
}

#[test]
fn a_lost_follow_is_closed_by_the_key_while_the_panel_is_disconnected() {
    let (_t, mut app) = env();
    let (cmd, sess) = on_server(&mut app);
    for full in [false, true] {
        let child = cmd.child();
        open_key(&mut app);
        child.end(Some(255));
        let gone = worker_exit(&mut app);
        wait_exited(&gone);
        app.tick();
        app.follow.as_mut().unwrap().full = full;
        sess.set_alive(false); // what the panel found out
        open_key(&mut app);
        assert!(app.follow.is_none(), "nothing to open it with");
        sess.set_alive(true);
    }
}

#[test]
fn a_lost_follow_takes_the_session_of_a_panel_that_connected_again() {
    let (_t, mut app) = env();
    let (cmd, sess) = on_server(&mut app);
    let child = cmd.child();
    open_key(&mut app);
    child.end(Some(255));
    let gone = worker_exit(&mut app);
    wait_exited(&gone);
    sess.set_alive(false);
    app.tick();
    assert!(!app.follow.as_ref().unwrap().can_reopen());
    let other = cmd.session_at("choi@other.example.com");
    app.panels[0].location = Location::Remote(other);
    app.tick();
    assert!(!app.follow.as_ref().unwrap().can_reopen(), "not its server");
    app.panels[0].location = Location::Remote(cmd.session());
    assert!(app.tick(), "the hint changes");
    assert!(app.follow.as_ref().unwrap().can_reopen());
}

#[test]
fn leaving_the_server_panel_does_not_stop_a_running_follow() {
    let (_t, mut app) = env();
    let (cmd, _sess) = on_server(&mut app);
    let child = cmd.child();
    let entered = cmd.entered();
    open_key(&mut app);
    entered.recv_timeout(Duration::from_secs(30)).unwrap();
    app.panels[0].location = Location::Local;
    app.tick();
    assert!(app.follow.is_some());
    assert!(!child.killed());
    drop(app);
    child.wait_killed();
}

#[test]
fn a_remote_pane_never_makes_quitting_ask() {
    let (_t, mut app) = configured("confirm_quit = false\n", Some("truecolor"));
    fs::write(app.panels[0].cwd.join("a.log"), "x\n").unwrap();
    app.panels[0].reload();
    let (cmd, _sess) = on_server(&mut app);
    let child = cmd.child();
    let entered = cmd.entered();
    open_key(&mut app);
    entered.recv_timeout(Duration::from_secs(30)).unwrap();
    app.follow.as_mut().unwrap().focused = false;
    app.request_quit();
    assert!(app.dialog.is_none() && !app.running, "no question");
    drop(app);
    child.wait_killed();
}

#[test]
fn a_file_inside_an_archive_says_it_cannot_be_followed() {
    let (_t, mut app) = env();
    app.status = None;
    let want = crate::i18n::t("압축 파일 안", "inside an archive");
    // an archive
    let zip = app.panels[0].cwd.join("z.zip");
    {
        let f = fs::File::create(&zip).unwrap();
        let mut w = zip::ZipWriter::new(f);
        w.start_file("in.log", zip::write::SimpleFileOptions::default())
            .unwrap();
        std::io::Write::write_all(&mut w, b"inside\n").unwrap();
        w.finish().unwrap();
    }
    app.panels[0].reload();
    cursor_to(&mut app, "z.zip");
    press(&mut app, KeyCode::Enter);
    settle(&mut app);
    assert!(app.panels[0].location.is_archive());
    cursor_to(&mut app, "in.log");
    open_key(&mut app);
    assert!(app.follow.is_none());
    let status = app.status.clone().unwrap_or_default();
    assert!(status.contains(want), "{status}");
}

#[test]
fn the_pane_covers_the_inactive_half_and_the_panel_keeps_its_half() {
    let (_t, mut app) = env();
    let tx = attach(&mut app, "a.log");
    send(&mut app, &tx, "one\ntwo 한글\n");
    let left = cols(&mut app, 100, 20, 0, 50);
    let right = cols(&mut app, 100, 20, 50, 100);
    assert!(left.contains("bdir") && left.contains("adir"), "{left}");
    assert!(
        right.contains("two 한글") && right.contains("a.log"),
        "{right}"
    );
    assert!(!right.contains("bdir"), "{right}");
}

#[test]
fn the_covered_halfs_path_row_names_the_followed_file() {
    let (_t, mut app) = env();
    let tx = attach(&mut app, "it's 한글 로그.log");
    send(&mut app, &tx, "x\n");
    let left = cols(&mut app, 100, 20, 0, 50)
        .lines()
        .nth(1)
        .unwrap()
        .to_string();
    let right = cols(&mut app, 100, 20, 50, 100)
        .lines()
        .nth(1)
        .unwrap()
        .to_string();
    assert!(left.contains(crate::i18n::t("경로", "Path")), "{left}");
    assert!(
        right.contains(crate::i18n::t("로그 따라가기", "Log follow"))
            && right.contains("it's 한글 로그.log"),
        "{right}"
    );
    assert!(!right.contains(crate::i18n::t("경로", "Path")), "{right}");
}

#[test]
fn dev_mode_covers_the_inactive_panels_area() {
    let (_t, mut app) = env();
    app.set_mode(Mode::Dev);
    let tx = attach(&mut app, "a.log");
    send(&mut app, &tx, "dev line\n");
    let left = cols(&mut app, 100, 30, 0, 50);
    let right = cols(&mut app, 100, 30, 50, 100);
    assert!(right.contains("dev line"), "{right}");
    assert!(
        left.contains("adir") && !left.contains("dev line"),
        "{left}"
    );
    // the preview area below is the preview's, not the pane's
    let all = cols(&mut app, 100, 30, 0, 100);
    assert!(all.contains(crate::i18n::t("미리보기", "Preview")), "{all}");
}

#[test]
fn the_pane_wins_over_quick_view_and_quick_view_returns_when_it_closes() {
    let (_t, mut app) = env();
    app.preview_debounce = Duration::ZERO;
    cursor_to(&mut app, "f.txt");
    press_mods(&mut app, KeyCode::Char('q'), KeyModifiers::CONTROL);
    settle_preview(&mut app);
    assert!(cols(&mut app, 100, 20, 50, 100).contains("미리보기"));
    let tx = attach(&mut app, "f.txt");
    send(&mut app, &tx, "follow wins\n");
    let right = cols(&mut app, 100, 20, 50, 100);
    assert!(
        right.contains("follow wins") && !right.contains("미리보기"),
        "{right}"
    );
    assert!(app.quick_view, "still on, only covered");
    // the same file again: closes
    open_key(&mut app);
    assert!(app.follow.is_none());
    settle_preview(&mut app);
    let right = cols(&mut app, 100, 20, 50, 100);
    assert!(right.contains("미리보기"), "{right}");
}

#[test]
fn tab_and_the_arrow_towards_the_pane_move_the_focus_and_tab_comes_back() {
    let (_t, mut app) = env();
    attach(&mut app, "a.log");
    assert!(!app.follow.as_ref().unwrap().focused);
    press(&mut app, KeyCode::Tab);
    assert!(app.follow.as_ref().unwrap().focused);
    assert_eq!(app.active, 0, "the active panel did not change");
    // the arrows scroll sideways in the pane: the focus stays
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Left);
    assert!(app.follow.as_ref().unwrap().focused);
    press(&mut app, KeyCode::Tab);
    assert!(!app.follow.as_ref().unwrap().focused);
    // Left is away from the pane (the active panel is the left one)
    press(&mut app, KeyCode::Left);
    assert!(!app.follow.as_ref().unwrap().focused);
    press(&mut app, KeyCode::Right);
    assert!(app.follow.as_ref().unwrap().focused);
}

#[test]
fn with_the_right_panel_active_left_goes_to_the_pane() {
    let (_t, mut app) = env();
    press(&mut app, KeyCode::Tab);
    assert_eq!(app.active, 1);
    let (tx, rx) = mpsc::channel::<FEvent>();
    app.follow = Some(FollowPane::with_follower(
        app.panels[1].cwd.join("a.log"),
        Follower::detached(rx),
    ));
    send(&mut app, &tx, "text fed into the pane\n");
    let left = cols(&mut app, 100, 20, 0, 50);
    assert!(
        left.contains("text fed into the pane"),
        "the pane covers the left half: {left}"
    );
    let right = cols(&mut app, 100, 20, 50, 100);
    assert!(!right.contains("text fed into the pane"), "{right}");
    press(&mut app, KeyCode::Right);
    assert!(!app.follow.as_ref().unwrap().focused);
    press(&mut app, KeyCode::Left);
    assert!(app.follow.as_ref().unwrap().focused);
}

#[test]
fn the_focused_pane_takes_the_keys_and_q_f10_esc_close_it() {
    for close in [KeyCode::Char('q'), KeyCode::F(10), KeyCode::Esc] {
        let (_t, mut app) = env();
        attach(&mut app, "a.log");
        press(&mut app, KeyCode::Tab);
        let cursor = app.panels[0].cursor;
        press(&mut app, KeyCode::Down); // scrolls the pane, not the panel
        assert_eq!(app.panels[0].cursor, cursor);
        press(&mut app, close);
        assert!(app.follow.is_none() && app.running, "{close:?}");
    }
    for (code, mods) in [(KeyCode::F(3), SHIFT), (KeyCode::Char('v'), ALT)] {
        let (_t, mut app) = env();
        attach(&mut app, "a.log");
        press(&mut app, KeyCode::Tab);
        key_mods(&mut app, code, mods);
        assert!(app.follow.is_none() && app.running);
    }
}

/// HDIR-411: the pane said `q` closes it while `q` went to the files
/// and asked whether to quit hdir.
#[test]
fn q_on_the_files_closes_the_log_beside_them_first() {
    let (_t, mut app) = env();
    attach(&mut app, "a.log");
    press(&mut app, KeyCode::Char('q'));
    assert!(app.follow.is_none() && app.dialog.is_none() && app.running);
    press(&mut app, KeyCode::Char('q'));
    assert!(app.dialog.is_some(), "with no log it is the quit key");
    // F10 is hdir's own from the files
    let (_t, mut app) = env();
    attach(&mut app, "a.log");
    press(&mut app, KeyCode::F(10));
    assert!(app.follow.is_some() && app.dialog.is_some());
}

#[test]
fn the_q_that_closed_the_log_does_not_go_on_to_quit() {
    use std::cell::Cell;
    thread_local! {
        static NOW_MS: Cell<u64> = const { Cell::new(0) };
    }
    fn advance(ms: u64) {
        NOW_MS.with(|n| n.set(n.get() + ms));
    }
    fn fake_mono() -> Instant {
        static BASE: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
        *BASE.get_or_init(Instant::now) + Duration::from_millis(NOW_MS.with(Cell::get))
    }
    let (_t, mut app) = env();
    app.mono = fake_mono;
    app.ask_guard = Duration::from_millis(500);
    attach(&mut app, "a.log");
    // held, on a terminal that sends a repeat as one more press
    press(&mut app, KeyCode::Char('q'));
    assert!(app.follow.is_none());
    for gap in [600, 40, 40, 40] {
        advance(gap);
        press(&mut app, KeyCode::Char('q'));
        assert!(app.dialog.is_none() && app.running, "{gap}");
    }
    // on one that says so
    let mut repeat = KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE);
    repeat.kind = KeyEventKind::Repeat;
    app.handle_key(repeat);
    assert!(app.dialog.is_none());
    // let go, and pressed again
    advance(1000);
    press(&mut app, KeyCode::Char('q'));
    assert!(app.dialog.is_some());
    // another key in between: it was let go
    let (_t, mut app) = env();
    app.mono = fake_mono;
    app.ask_guard = Duration::from_millis(500);
    attach(&mut app, "a.log");
    press(&mut app, KeyCode::Char('q'));
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Char('q'));
    assert!(app.dialog.is_some());
}

#[test]
fn the_pane_names_no_key_while_something_else_has_them() {
    let (_t, mut app) = env();
    attach(&mut app, "a.log");
    app.panel_action(Action::Filter);
    let shot = cols(&mut app, 100, 20, 50, 100);
    assert!(!shot.contains("q 닫기"), "the filter's: {shot}");
    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::F(10));
    assert!(app.dialog.is_some());
    let shot = cols(&mut app, 100, 20, 50, 100);
    assert!(!shot.contains("q 닫기"), "the question's: {shot}");
}

#[test]
fn a_letter_typed_into_a_filter_closes_no_log() {
    let (_t, mut app) = env();
    attach(&mut app, "a.log");
    app.panel_action(Action::Filter);
    press(&mut app, KeyCode::Char('q'));
    assert!(app.follow.is_some() && app.dialog.is_none());
}

#[test]
fn a_q_bound_to_something_else_on_the_files_stays_that() {
    let (_t, mut app) = env();
    let toml = "[keys.bind]\nquit = [\"F10\"]\nhelp = [\"q\"]\n";
    let cfg: crate::config::Config = toml::from_str(toml).unwrap();
    app.settings.keymap = crate::keymap::build(&cfg.keys).0;
    attach(&mut app, "a.log");
    let shot = cols(&mut app, 100, 20, 50, 100);
    // (Shift+F3 closes it only with the cursor on the same file)
    assert!(
        !shot.contains("닫기") && shot.contains("Tab 로그로"),
        "{shot}"
    );
    press(&mut app, KeyCode::Char('q'));
    assert!(app.follow.is_some());
}

#[test]
fn the_hint_names_the_keys_that_work_where_the_focus_is() {
    let (_t, mut app) = env();
    attach(&mut app, "a.log");
    let shot = cols(&mut app, 100, 20, 50, 100);
    assert!(
        shot.contains("Tab 로그로") && shot.contains("q 닫기"),
        "{shot}"
    );
    assert!(!shot.contains("멈춤"), "Space is the files' now: {shot}");
    press(&mut app, KeyCode::Tab);
    let shot = cols(&mut app, 100, 20, 50, 100);
    assert!(shot.contains("멈춤") && !shot.contains("로그로"), "{shot}");
}

#[test]
fn a_focused_pane_looks_focused_and_an_unfocused_one_does_not() {
    let (_t, mut app) = env();
    attach(&mut app, "a.log");
    let corner = |app: &mut App| {
        let mut t = Terminal::new(TestBackend::new(100, 20)).unwrap();
        t.draw(|f| app.draw(f)).unwrap();
        let buf = t.backend().buffer().clone();
        let y = (0..20)
            .find(|y| buf[(50, *y)].symbol() == "┌")
            .expect("the pane's corner");
        buf[(50, y)].fg
    };
    let off = corner(&mut app);
    press(&mut app, KeyCode::Tab);
    assert_ne!(corner(&mut app), off);
}

#[test]
fn enter_and_f3_toggle_full_screen_and_esc_goes_back_to_half() {
    for toggle in [KeyCode::Enter, KeyCode::F(3)] {
        let (_t, mut app) = env();
        let tx = attach(&mut app, "a.log");
        send(&mut app, &tx, "whole screen\n");
        assert!(app.calm(), "a half pane is calm");
        press(&mut app, KeyCode::Tab);
        press(&mut app, toggle);
        assert!(app.follow.as_ref().unwrap().full);
        assert!(!app.calm(), "full screen is not calm");
        let all = cols(&mut app, 100, 20, 0, 100);
        assert!(
            all.contains("whole screen") && !all.contains("bdir"),
            "{all}"
        );
        press(&mut app, KeyCode::Esc);
        assert!(app.follow.is_some() && !app.follow.as_ref().unwrap().full);
        assert!(app.calm());
        assert!(cols(&mut app, 100, 20, 0, 50).contains("bdir"));
        press(&mut app, toggle);
        press(&mut app, toggle);
        assert!(!app.follow.as_ref().unwrap().full);
    }
}

#[test]
fn full_screen_takes_every_key_like_the_viewer() {
    let (_t, mut app) = env();
    attach(&mut app, "a.log");
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::Enter);
    let cursor = app.panels[0].cursor;
    for code in [
        KeyCode::Down,
        KeyCode::F(8),
        KeyCode::F(5),
        KeyCode::Char('x'),
    ] {
        press(&mut app, code);
    }
    assert_eq!(app.panels[0].cursor, cursor);
    assert!(app.dialog.is_none() && app.follow.is_some());
}

#[test]
fn a_narrow_window_shows_the_pane_full_screen_and_esc_closes_it() {
    let (_t, mut app) = env();
    let tx = attach(&mut app, "a.log");
    send(&mut app, &tx, "narrow log\n");
    let all = cols(&mut app, 50, 20, 0, 50);
    assert!(all.contains("narrow log") && !all.contains("bdir"), "{all}");
    assert!(!app.calm());
    press(&mut app, KeyCode::Esc);
    assert!(app.follow.is_none());
    assert!(app.calm());
}

#[test]
fn text_typed_into_the_filter_or_search_never_reaches_the_panel() {
    let (_t, mut app) = env();
    attach(&mut app, "a.log");
    press(&mut app, KeyCode::Tab);
    let cursor = app.panels[0].cursor;
    press(&mut app, KeyCode::Char('&'));
    for code in [
        KeyCode::Char('q'),
        KeyCode::Char('j'),
        KeyCode::Char(' '),
        KeyCode::Char('.'),
        KeyCode::F(8),
        KeyCode::F(10),
        KeyCode::Tab,
        KeyCode::Down,
        KeyCode::Char(':'),
    ] {
        press(&mut app, code);
    }
    let pane = app.follow.as_ref().unwrap();
    assert_eq!(pane.core.input.as_ref().unwrap().text, "qj .:");
    assert!(app.running && app.dialog.is_none() && app.cmdline.is_none());
    assert_eq!(app.panels[0].cursor, cursor);
    assert!(!app.panels[0].show_hidden);
    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::Char('/'));
    press(&mut app, KeyCode::Char('q'));
    assert!(app.running && app.follow.is_some());
}

#[test]
fn a_dialog_and_the_menu_take_keys_before_the_pane() {
    let (_t, mut app) = env();
    attach(&mut app, "a.log");
    press(&mut app, KeyCode::F(9));
    assert!(app.menu.is_some(), "the panel's F9 works beside the pane");
    press(&mut app, KeyCode::Esc);
    assert!(app.menu.is_none() && app.follow.is_some());
    // the pane has the focus and a dialog opens over it
    press(&mut app, KeyCode::Tab);
    app.panel_action(Action::Mkdir);
    assert!(app.dialog.is_some());
    press(&mut app, KeyCode::Char('q'));
    assert!(app.running && app.follow.is_some(), "q went to the dialog");
    press(&mut app, KeyCode::Esc);
    assert!(app.dialog.is_none(), "Esc closed the dialog only");
    assert!(app.follow.is_some());
    press(&mut app, KeyCode::Esc);
    assert!(app.follow.is_none(), "now the pane");
}

#[test]
fn tick_is_quiet_for_an_idle_log_and_for_lines_the_filter_hides() {
    let (_t, mut app) = env();
    let tx = attach(&mut app, "a.log");
    settle(&mut app);
    for _ in 0..100 {
        if !app.tick() {
            break;
        }
    }
    assert!(!app.tick(), "idle");
    app.follow
        .as_mut()
        .unwrap()
        .core
        .set_filter("keep")
        .unwrap();
    while app.tick() {}
    tx.send(FEvent::Data(b"drop this\nand this\n".to_vec()))
        .unwrap();
    assert!(!app.tick(), "all filtered out: nothing to redraw");
    tx.send(FEvent::Data(b"keep this\n".to_vec())).unwrap();
    assert!(app.tick());
}

#[test]
fn an_open_pane_is_read_only_so_quitting_never_asks_because_of_it() {
    let (_t, mut app) = configured("confirm_quit = false\n", Some("truecolor"));
    let (tx, rx) = mpsc::channel::<FEvent>();
    tx.send(FEvent::Data(b"busy log\n".to_vec())).unwrap();
    app.follow = Some(FollowPane::with_follower(
        app.panels[0].cwd.join("a.log"),
        Follower::detached(rx),
    ));
    app.tick();
    press(&mut app, KeyCode::F(10));
    assert!(app.dialog.is_none());
    assert!(!app.running, "quit at once");
    // and with the pane full screen, the close request does the same
    let (_t, mut app) = configured("confirm_quit = false\n", Some("truecolor"));
    let (_tx, rx) = mpsc::channel::<FEvent>();
    app.follow = Some(FollowPane::with_follower(
        app.panels[0].cwd.join("a.log"),
        Follower::detached(rx),
    ));
    app.follow.as_mut().unwrap().full = true;
    app.request_quit();
    assert!(app.dialog.is_none() && !app.running);
}

#[test]
fn the_worker_stops_when_the_pane_closes_and_when_the_app_ends() {
    let (_t, mut app) = env();
    cursor_to(&mut app, "a.log");
    open_key(&mut app);
    let w = worker_exit(&mut app);
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::Char('q'));
    assert!(app.follow.is_none());
    wait_exited(&w);
}

#[test]
fn the_keys_are_in_the_help_the_menu_and_the_follow_section_can_be_remapped() {
    let (_t, mut app) = env();
    app.open_help();
    // (the whole help at once: 500 lines, in 85% of the height)
    let help = draw_text(&mut app, 100, 1000);
    assert!(help.contains("Shift+F3, Alt+V"), "{help}");
    let (_t, mut app) = configured("[keys.follow]\nfollow_pause = [\"p\"]\n", Some("truecolor"));
    let tx = attach_in(&mut app);
    tx.send(FEvent::Data(lines(30).into_bytes())).unwrap();
    app.tick();
    draw_text(&mut app, 100, 10);
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::Char(' '));
    assert!(
        app.follow.as_ref().unwrap().core.following(),
        "Space is not pause now"
    );
    press(&mut app, KeyCode::Char('p'));
    assert!(!app.follow.as_ref().unwrap().core.following());
}

fn lines(n: usize) -> String {
    (0..n).map(|i| format!("line {i}\n")).collect()
}

fn attach_in(app: &mut App) -> mpsc::Sender<FEvent> {
    let (tx, rx) = mpsc::channel();
    let path = app.panels[0].cwd.join("a.log");
    app.follow = Some(FollowPane::with_follower(path, Follower::detached(rx)));
    tx
}

#[test]
fn the_pane_in_the_key_bar_text_does_not_break_tiny_windows() {
    let (_t, mut app) = env();
    let tx = attach(&mut app, "a.log");
    send(&mut app, &tx, "한글 줄\n");
    for (w, h) in [(1, 1), (5, 3), (30, 4), (59, 10), (60, 6), (100, 3)] {
        let _ = draw_text(&mut app, w, h);
    }
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::Enter);
    for (w, h) in [(1, 1), (5, 3), (30, 4)] {
        let _ = draw_text(&mut app, w, h);
    }
}
