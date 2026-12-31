//! HDIR-401..405: the shell in a panel's place. The program here is a
//! stand-in that only notes what it is given: no shell is started.

use super::job_window::{advance, fake_mono};
use super::*;
use crate::app::field_paste_glue::PasteTo;
use crate::i18n::{Lang, with_lang};
use crate::shellpane::jobs::Job;
use crate::shellpane::pty::{Front, Pty};
use crate::shellpane::screen::Screen;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

/// What the stand-in was given and what it says; shared with the test.
pub(super) struct Seen {
    sent: Mutex<Vec<u8>>,
    sizes: Mutex<Vec<(u16, u16)>>,
    screen: Arc<Mutex<Screen>>,
    changed: AtomicBool,
    pub(super) busy: AtomicBool,
    /// Something still has the terminal open.
    pub(super) open: AtomicBool,
    /// A server's shell nothing is known of, and how often it was asked.
    pub(super) unknown: AtomicBool,
    pub(super) looked: AtomicUsize,
    pub(super) program: std::sync::OnceLock<OsString>,
    /// The exit code plus one; 0 = it runs.
    code: AtomicU64,
    pub(super) ended: AtomicUsize,
    pub(super) finished: AtomicUsize,
    full: AtomicBool,
    /// The folder the shell is in.
    pub(super) folder: Mutex<Option<PathBuf>>,
    /// What it has in the background.
    pub(super) jobs: Mutex<Vec<Job>>,
}

impl Seen {
    pub(super) fn new() -> Arc<Seen> {
        Self::on(Arc::new(Mutex::new(Screen::new(10, 40))))
    }

    /// One whose program writes on that terminal.
    pub(super) fn on(screen: Arc<Mutex<Screen>>) -> Arc<Seen> {
        Arc::new(Seen {
            sent: Mutex::default(),
            sizes: Mutex::default(),
            screen,
            changed: AtomicBool::new(false),
            busy: AtomicBool::new(false),
            open: AtomicBool::new(false),
            unknown: AtomicBool::new(false),
            looked: AtomicUsize::new(0),
            program: std::sync::OnceLock::new(),
            code: AtomicU64::new(0),
            ended: AtomicUsize::new(0),
            finished: AtomicUsize::new(0),
            full: AtomicBool::new(false),
            folder: Mutex::default(),
            jobs: Mutex::default(),
        })
    }

    /// The program writes this.
    pub(super) fn says(&self, text: &str) {
        self.screen.lock().unwrap().process(text.as_bytes());
        self.changed.store(true, Ordering::SeqCst);
    }

    pub(super) fn take_sent(&self) -> String {
        String::from_utf8(std::mem::take(&mut *self.sent.lock().unwrap())).unwrap()
    }

    pub(super) fn size(&self) -> (u16, u16) {
        self.screen.lock().unwrap().size()
    }

    pub(super) fn exits(&self, code: u32) {
        self.code.store(u64::from(code) + 1, Ordering::SeqCst);
    }
}

/// On screen wherever the file panel is.
pub(super) const FILES: &str = "[ UpDir ]";

pub(super) struct Fake(pub(super) Arc<Seen>);

impl Pty for Fake {
    fn drained(&self) -> bool {
        !self.0.open.load(Ordering::SeqCst)
    }
    fn send(&mut self, bytes: &[u8]) -> bool {
        if self.0.full.load(Ordering::SeqCst) {
            return false;
        }
        self.0.sent.lock().unwrap().extend_from_slice(bytes);
        true
    }
    fn resize(&mut self, rows: u16, cols: u16) {
        self.0.sizes.lock().unwrap().push((rows, cols));
        self.0.screen.lock().unwrap().resize(rows, cols);
    }
    fn screen(&self) -> Arc<Mutex<Screen>> {
        Arc::clone(&self.0.screen)
    }
    fn take_changed(&mut self) -> bool {
        self.0.changed.swap(false, Ordering::SeqCst)
    }
    fn look(&mut self) {
        self.0.looked.fetch_add(1, Ordering::SeqCst);
    }
    fn program(&self) -> Option<&OsStr> {
        self.0.program.get().map(OsString::as_os_str)
    }
    fn front(&self) -> Front {
        if self.0.unknown.load(Ordering::SeqCst) {
            Front::Unknown
        } else if self.0.busy.load(Ordering::SeqCst) {
            Front::Program
        } else {
            Front::Shell
        }
    }
    fn jobs(&self) -> Vec<Job> {
        self.0.jobs.lock().unwrap().clone()
    }
    fn folder(&self) -> Option<PathBuf> {
        self.0.folder.lock().unwrap().clone()
    }
    fn ended(&mut self) -> Option<u32> {
        let code = self.0.code.load(Ordering::SeqCst).checked_sub(1)?;
        u32::try_from(code).ok()
    }
    fn end(&mut self) {
        self.0.ended.fetch_add(1, Ordering::SeqCst);
        self.0.exits(129);
    }
    fn finish(&mut self) {
        self.0.finished.fetch_add(1, Ordering::SeqCst);
    }
}

/// An app of `w` by `h` whose shell is `Seen`; the starts are kept.
#[allow(clippy::type_complexity)]
fn app_of(w: u16, h: u16) -> (TempDir, App, Arc<Seen>, Arc<Mutex<Vec<shell_glue::Start>>>) {
    let tmp = tempfile::tempdir().unwrap();
    let (left, right) = (tmp.path().join("left"), tmp.path().join("right"));
    fs::create_dir(&left).unwrap();
    fs::create_dir(&right).unwrap();
    fs::write(left.join("a.txt"), "A").unwrap();
    let mut app = App::with_trash(left, right, Arc::new(FakeTrash::new()));
    app.mono = fake_mono;
    app.ask_guard = Duration::ZERO;
    let (seen, starts) = fake_shell(&mut app);
    draw_text(&mut app, w, h);
    (tmp, app, seen, starts)
}

/// The shell of the app is `Seen` from now on.
#[allow(clippy::type_complexity)]
pub(super) fn fake_shell(app: &mut App) -> (Arc<Seen>, Arc<Mutex<Vec<shell_glue::Start>>>) {
    app.shell_path = "/bin/zsh".into();
    let seen = Seen::new();
    let starts = Arc::new(Mutex::new(Vec::new()));
    let (s, k) = (Arc::clone(&seen), Arc::clone(&starts));
    app.shell_start = Arc::new(move |start| {
        let screen = &mut s.screen.lock().unwrap();
        screen.resize(start.rows, start.cols);
        *s.folder.lock().unwrap() = Some(start.cwd.clone());
        k.lock().unwrap().push(start);
        Ok(Box::new(Fake(Arc::clone(&s))) as Box<dyn Pty>)
    });
    (seen, starts)
}

pub(super) fn open(app: &mut App) {
    keys(app, "\\;");
    until(app, |a| a.shell_pane_is_live());
}

pub(super) fn until(app: &mut App, ok: impl Fn(&App) -> bool) {
    let start = Instant::now();
    while !ok(app) {
        assert!(start.elapsed().as_secs() < 30, "it did not come to that");
        app.tick();
        std::thread::sleep(Duration::from_millis(1));
    }
}

pub(super) fn keys(app: &mut App, text: &str) {
    for c in text.chars() {
        press(app, KeyCode::Char(c));
    }
}

fn ctrl(app: &mut App, c: char) {
    app.handle_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL));
}

#[test]
fn it_opens_in_the_other_panels_place_with_the_panels_folder() {
    let (tmp, mut app, seen, starts) = app_of(120, 30);
    open(&mut app);
    let starts = starts.lock().unwrap();
    assert_eq!(starts.len(), 1);
    let left = tmp.path().join("left").canonicalize().unwrap();
    assert_eq!(starts[0].cwd.canonicalize().unwrap(), left);
    assert_eq!(starts[0].argv[0], "/bin/zsh");
    assert!(starts[0].set.iter().any(|(k, _)| k == "TERM"));
    seen.says("$ hello");
    app.tick();
    let shot = draw_text(&mut app, 120, 30);
    assert!(shot.contains("$ hello") && shot.contains(FILES), "{shot}");
    assert!(shot.contains("zsh"), "{shot}");
    // the half beside the active panel, inside its box
    let line = shot.lines().find(|l| l.contains("$ hello")).unwrap();
    assert!(line.contains("│$ hello"), "{line}");
    // the program is told the size it is drawn in
    let size = seen.sizes.lock().unwrap().last().copied();
    let given = size.unwrap_or((starts[0].rows, starts[0].cols));
    assert_eq!(given.1, 58);
}

#[test]
fn every_key_but_the_leader_is_the_shells() {
    let (_tmp, mut app, seen, _) = app_of(120, 30);
    open(&mut app);
    keys(&mut app, "q:d ");
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::F(10));
    press(&mut app, KeyCode::F(8));
    ctrl(&mut app, 'c');
    press(&mut app, KeyCode::Up);
    assert_eq!(
        seen.take_sent(),
        "q:d \r\x1b\t\x1b[21~\x1b[19~\x03\x1b[A",
        "in this order, and nothing else"
    );
    assert!(app.running && app.dialog.is_none() && app.cmdline.is_none());
    // the arrows as the program wants them
    seen.says("\x1b[?1h");
    press(&mut app, KeyCode::Up);
    assert_eq!(seen.take_sent(), "\x1bOA");
}

#[test]
fn the_leader_twice_types_a_backslash_and_with_tab_goes_to_the_files() {
    let (_tmp, mut app, seen, _) = app_of(120, 30);
    open(&mut app);
    keys(&mut app, "\\\\");
    assert_eq!(seen.take_sent(), "\\");
    keys(&mut app, "₩₩");
    assert_eq!(seen.take_sent(), "\\");
    assert!(app.leader.is_none());
    press(&mut app, KeyCode::Char('\\'));
    press(&mut app, KeyCode::Tab);
    assert_eq!(seen.take_sent(), "");
    // the files have the keys, the shell still stands beside them
    press(&mut app, KeyCode::Down);
    assert_eq!(seen.take_sent(), "");
    seen.says("still here");
    app.tick();
    assert!(draw_text(&mut app, 120, 30).contains("still here"));
    // and back, by the leader or by Tab alone
    press(&mut app, KeyCode::Char('\\'));
    press(&mut app, KeyCode::Tab);
    keys(&mut app, "x");
    assert_eq!(seen.take_sent(), "x");
    press(&mut app, KeyCode::Char('\\'));
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::Tab);
    keys(&mut app, "y");
    assert_eq!(seen.take_sent(), "y");
}

#[test]
fn hidden_it_lives_on_and_comes_back_as_it_was() {
    let (_tmp, mut app, seen, starts) = app_of(120, 30);
    open(&mut app);
    keys(&mut app, "\\;");
    assert!(!draw_text(&mut app, 120, 30).contains("zsh"));
    seen.says("while hidden");
    app.tick();
    press(&mut app, KeyCode::Down);
    assert_eq!(seen.take_sent(), "");
    keys(&mut app, "\\;");
    assert!(draw_text(&mut app, 120, 30).contains("while hidden"));
    keys(&mut app, "z");
    assert_eq!(seen.take_sent(), "z");
    assert_eq!(starts.lock().unwrap().len(), 1, "the same shell");
    assert_eq!(seen.ended.load(Ordering::SeqCst), 0);
}

#[test]
fn full_screen_and_back() {
    let (_tmp, mut app, seen, _) = app_of(120, 30);
    open(&mut app);
    keys(&mut app, "\\f");
    seen.says("wide");
    app.tick();
    let shot = draw_text(&mut app, 120, 30);
    assert!(shot.contains("wide") && !shot.contains(FILES), "{shot}");
    // all but the bottom row, which says how to get back
    assert_eq!(seen.sizes.lock().unwrap().last(), Some(&(29, 120)));
    assert!(shot.lines().last().unwrap().contains("\\ f"), "{shot}");
    keys(&mut app, "\\f");
    let shot = draw_text(&mut app, 120, 30);
    assert!(shot.contains(FILES), "{shot}");
    assert_eq!(seen.sizes.lock().unwrap().last().unwrap().1, 58);
    assert_eq!(seen.take_sent(), "");
}

#[test]
fn a_narrow_window_shows_the_shell_or_the_files() {
    let (_tmp, mut app, seen, _) = app_of(60, 20);
    open(&mut app);
    seen.says("narrow");
    app.tick();
    let shot = draw_text(&mut app, 60, 20);
    assert!(shot.contains("narrow") && !shot.contains(FILES), "{shot}");
    press(&mut app, KeyCode::Char('\\'));
    press(&mut app, KeyCode::Tab);
    let shot = draw_text(&mut app, 60, 20);
    assert!(!shot.contains("narrow") && shot.contains(FILES), "{shot}");
    press(&mut app, KeyCode::Char('\\'));
    press(&mut app, KeyCode::Tab);
    assert!(draw_text(&mut app, 60, 20).contains("narrow"));
}

#[test]
fn hangul_goes_to_the_shell_without_a_warning() {
    let (_tmp, mut app, seen, _) = app_of(120, 30);
    app.settings.hangul_notice = true;
    open(&mut app);
    keys(&mut app, "ㅁ한글");
    assert_eq!(seen.take_sent(), "ㅁ한글");
    assert!(app.hangul_notice.is_none());
}

#[test]
fn typed_ahead_of_the_start_is_not_lost() {
    let (_tmp, mut app, seen, _) = app_of(120, 30);
    let (go, wait) = mpsc::channel::<()>();
    let (s, wait) = (Arc::clone(&seen), Mutex::new(wait));
    app.shell_start = Arc::new(move |_| {
        wait.lock().unwrap().recv().unwrap();
        Ok(Box::new(Fake(Arc::clone(&s))) as Box<dyn Pty>)
    });
    keys(&mut app, "\\;ls");
    press(&mut app, KeyCode::Enter);
    go.send(()).unwrap();
    until(&mut app, |a| a.shell_pane_is_live());
    assert_eq!(seen.take_sent(), "ls\r");
}

#[test]
fn a_paste_is_one_piece_and_asked_for_only_while_the_shell_is_typed_into() {
    let (_tmp, mut app, seen, _) = app_of(120, 30);
    assert!(!app.wants_paste());
    // (a paste that comes all the same is nobody's)
    app.handle_event(Event::Paste("rm x\n".into()));
    open(&mut app);
    assert!(app.wants_paste() && app.takes_clipboard());
    app.handle_event(Event::Paste("a\\*.rs\nb".into()));
    assert_eq!(seen.take_sent(), "a\\*.rs\rb");
    seen.says("\x1b[?2004h");
    app.handle_event(Event::Paste("a\x1b[201~\nb".into()));
    assert_eq!(seen.take_sent(), "\x1b[200~a[201~\nb\x1b[201~");
    // not while the menu, or anything else, has the keys
    press(&mut app, KeyCode::Char('\\'));
    assert!(!app.wants_paste());
    app.handle_event(Event::Paste("x".into()));
    press(&mut app, KeyCode::Tab);
    assert!(!app.wants_paste());
    app.handle_event(Event::Paste("x".into()));
    assert_eq!(seen.take_sent(), "");
}

#[test]
fn the_shell_takes_text_until_a_window_over_it_asks_for_a_letter() {
    let (_tmp, mut app, seen, _) = app_of(120, 30);
    app.log_in_without_a_terminal();
    open(&mut app);
    assert!(app.takes_text());
    seen.busy.store(true, Ordering::SeqCst);
    app.request_quit();
    assert!(app.quit_block.is_open() && !app.takes_text());
    press(&mut app, KeyCode::Char('x'));
    assert!(app.dialog.is_some() && !app.takes_text(), "asked once more");
    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::Esc);
    assert!(!app.quit_block.is_open() && app.takes_text());
}

#[test]
fn the_window_pastes_from_the_clipboard_into_the_shell_only() {
    let (_tmp, mut app, seen, _) = app_of(120, 30);
    app.log_in_without_a_terminal();
    let reads = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&reads);
    app.clip_reader = Arc::new(move || match count.fetch_add(1, Ordering::SeqCst) {
        0 => Ok("한글\nls".into()),
        1 => Err("no text there".into()),
        2 => Ok(String::new()),
        _ => Ok("late".into()),
    });
    assert!(!app.paste_from_clipboard(), "the files take no text");
    open(&mut app);
    for _ in 0..3 {
        assert!(app.paste_from_clipboard());
        assert!(!app.paste_from_clipboard(), "one at a time");
        until(&mut app, |a| a.clip_read.is_none());
    }
    assert_eq!(seen.take_sent(), "한글\rls");
    assert_eq!(app.status.as_deref(), Some("no text there"));
    // the keys went to the files meanwhile
    assert!(app.paste_from_clipboard());
    keys(&mut app, "\\");
    press(&mut app, KeyCode::Tab);
    until(&mut app, |a| a.clip_read.is_none());
    assert_eq!(seen.take_sent(), "");
    assert_eq!(reads.load(Ordering::SeqCst), 4);
    // another shell has them by then
    press(&mut app, KeyCode::Tab);
    assert!(app.paste_from_clipboard());
    let PasteTo::Whole(began) = &mut app.clip_read.as_mut().unwrap().0 else {
        panic!("not for the shell");
    };
    *began -= Duration::from_secs(1);
    until(&mut app, |a| a.clip_read.is_none());
    assert_eq!(seen.take_sent(), "");
}

#[test]
fn a_backslash_that_came_with_many_keys_is_text() {
    // a terminal that knows no bracketed paste types it all at once
    let (_tmp, mut app, seen, _) = app_of(120, 30);
    open(&mut app);
    app.burst = true;
    keys(&mut app, "find . -name \\*.rs");
    app.burst = false;
    assert_eq!(seen.take_sent(), "find . -name \\*.rs");
    assert!(app.leader.is_none());
}

/// The Tab of a pasted table must not send the rest of it to the shell.
#[test]
fn a_pasted_tab_does_not_go_to_the_shell() {
    let (_tmp, mut app, seen, _) = app_of(120, 30);
    open(&mut app);
    // (`true`: in the menu)
    for menu in [false, true] {
        if app.shell_takes_keys() {
            keys(&mut app, "\\");
            press(&mut app, KeyCode::Tab);
        }
        assert!(!app.shell_takes_keys());
        app.burst = true;
        if menu {
            keys(&mut app, "\\");
        }
        press(&mut app, KeyCode::Tab);
        assert!(!app.shell_takes_keys(), "{menu}");
        keys(&mut app, "ls");
        app.burst = false;
        assert_eq!(seen.take_sent(), "", "{menu}");
    }
    press(&mut app, KeyCode::Tab);
    assert!(app.shell_takes_keys(), "the user's own Tab goes there");
}

#[test]
fn when_the_shell_ends_the_files_are_back() {
    let (_tmp, mut app, seen, starts) = app_of(120, 30);
    open(&mut app);
    advance(5000);
    seen.exits(3);
    app.tick();
    assert!(!draw_text(&mut app, 120, 30).contains("zsh"));
    press(&mut app, KeyCode::Down);
    assert_eq!(seen.take_sent(), "");
    // opened again it is a new one
    seen.code.store(0, Ordering::SeqCst);
    open(&mut app);
    assert_eq!(starts.lock().unwrap().len(), 2);
}

#[test]
fn a_shell_that_fails_at_once_keeps_its_last_words() {
    with_lang(Lang::Ko, || {
        let (_tmp, mut app, seen, _) = app_of(120, 30);
        open(&mut app);
        seen.says("zsh: bad option");
        seen.exits(1);
        app.tick();
        let shot = draw_text(&mut app, 120, 30);
        assert!(shot.contains("bad option"), "{shot}");
        assert_eq!(app.shells_ending.len(), 0);
        assert!(app.status.as_deref().unwrap().contains("종료 코드 1"));
        press(&mut app, KeyCode::Enter);
        assert!(!draw_text(&mut app, 120, 30).contains("bad option"));
        assert_eq!(seen.take_sent(), "");
    });
}

/// HDIR-409: another shell than the usual one, for the panel alone.
#[test]
fn the_shell_of_the_panel_can_be_another_one() {
    let (_tmp, mut app, seen, starts) = app_of(120, 30);
    app.settings.panel_shell = Some("/opt/tools/bin/nu".into());
    app.settings.panel_shell_lines = 300;
    open(&mut app);
    {
        let starts = starts.lock().unwrap();
        assert_eq!(starts[0].argv[0], "/opt/tools/bin/nu");
        assert_eq!(starts[0].lines, 300);
    }
    assert!(draw_text(&mut app, 120, 30).contains("nu"));
    // names are written for the shell that runs, also once the setting is
    // another one: how nu quotes is not known, so a name with a space is not
    app.settings.panel_shell = None;
    fs::write(app.panels[0].cwd.join("b c.txt"), "B").unwrap();
    app.panels[0].reload();
    app.panels[0].selected = [OsString::from("b c.txt")].into();
    keys(&mut app, "\\n");
    assert_eq!(seen.take_sent(), "");
    assert_eq!(app.shell_path, "/bin/zsh", "the command line keeps its own");
}

#[test]
fn a_panel_shell_that_is_not_there_is_named() {
    let (_tmp, mut app, _, _) = app_of(120, 30);
    app.settings.panel_shell = Some("no-such-shell".into());
    app.shell_start = Arc::new(|_| Err("not found".into()));
    keys(&mut app, "\\;");
    until(&mut app, |a| !a.shell_is_open());
    let status = app.status.clone().unwrap();
    assert!(status.contains("no-such-shell"), "{status}");
}

#[test]
fn a_shell_that_cannot_be_started_is_told_and_leaves_the_files() {
    let (_tmp, mut app, _, _) = app_of(120, 30);
    app.shell_start = Arc::new(|_| Err("no such shell".into()));
    keys(&mut app, "\\;");
    until(&mut app, |a| !a.shell_is_open());
    assert!(!app.fail_box.is_empty());
}

#[test]
fn quitting_asks_only_while_something_runs_in_it() {
    let (_tmp, mut app, seen, _) = app_of(120, 30);
    open(&mut app);
    press(&mut app, KeyCode::Char('\\'));
    press(&mut app, KeyCode::Tab);
    seen.busy.store(true, Ordering::SeqCst);
    app.panel_action(Action::Quit);
    assert!(app.running, "a program runs in the shell");
    let shot = draw_text(&mut app, 120, 30);
    assert!(shot.contains("셸"), "{shot}");
    app.cancel_all_and_quit(Leaving::Cd, Context::Panel);
    until(&mut app, |a| !a.running);
    assert_eq!(seen.ended.load(Ordering::SeqCst), 1);

    let (_tmp, mut app, seen, _) = app_of(120, 30);
    open(&mut app);
    press(&mut app, KeyCode::Char('\\'));
    press(&mut app, KeyCode::Tab);
    app.settings.confirm_quit = false;
    app.panel_action(Action::Quit);
    assert!(
        app.dialog.is_none() && !app.running,
        "an idle shell holds nothing up"
    );
    app.quit_jobs(Duration::from_millis(50), &mut Vec::new());
    assert!(seen.ended.load(Ordering::SeqCst) > 0);
    // the kill comes from a thread: hdir waits for it
    assert_eq!(seen.finished.load(Ordering::SeqCst), 1);
}

#[test]
fn the_end_of_the_shell_is_in_its_menu() {
    let (_tmp, mut app, seen, _) = app_of(120, 30);
    open(&mut app);
    keys(&mut app, "\\q");
    assert_eq!(seen.ended.load(Ordering::SeqCst), 1);
    assert!(!app.shell_is_open());
    // with something running it is asked first
    seen.code.store(0, Ordering::SeqCst);
    open(&mut app);
    seen.busy.store(true, Ordering::SeqCst);
    keys(&mut app, "\\q");
    assert!(app.shell_is_open() && app.dialog.is_some());
    press(&mut app, KeyCode::Esc);
    assert!(app.shell_is_open() && app.dialog.is_none());
    assert_eq!(seen.ended.load(Ordering::SeqCst), 1);
}

fn jobs(of: &[(&str, bool)]) -> Vec<Job> {
    let job = |&(name, stopped): &(&str, bool)| Job {
        name: name.into(),
        stopped,
    };
    of.iter().map(job).collect()
}

/// HDIR-558: what goes on in the background is told, and the names of it.
#[test]
fn closing_asks_about_what_is_in_the_background() {
    let (_tmp, mut app, seen, _) = app_of(120, 30);
    open(&mut app);
    *seen.jobs.lock().unwrap() = jobs(&[("node", false), ("vim", true), ("node", false)]);
    keys(&mut app, "\\q");
    assert!(app.shell_is_open() && app.dialog.is_some());
    let shot = draw_text(&mut app, 120, 30);
    for has in [
        "셸 닫기",
        "백그라운드",
        "node",
        "vim (멈춤)",
        "[ 닫기 ]",
        "[ 취소 ]",
    ] {
        assert!(shot.contains(has), "{has}\n{shot}");
    }
    assert_eq!(shot.matches("node").count(), 1, "{shot}");
    press(&mut app, KeyCode::Esc);
    assert!(app.shell_is_open() && app.dialog.is_none());
    assert_eq!(seen.ended.load(Ordering::SeqCst), 0);
    keys(&mut app, "\\q");
    press(&mut app, KeyCode::Char('y'));
    advance(1000);
    press(&mut app, KeyCode::Enter);
    assert!(!app.shell_is_open());
    assert_eq!(seen.ended.load(Ordering::SeqCst), 1);
}

/// The name of a program is text of others.
#[test]
fn many_or_strange_names_do_not_break_the_question() {
    let (_tmp, mut app, seen, _) = app_of(80, 24);
    open(&mut app);
    let long = "x".repeat(200);
    let mut many = vec![("a\u{1b}[31mb", false), (long.as_str(), false)];
    many.extend(["c1", "c2", "c3", "c4", "c5"].map(|name| (name, false)));
    *seen.jobs.lock().unwrap() = jobs(&many);
    keys(&mut app, "\\q");
    let shot = draw_text(&mut app, 80, 24);
    assert!(
        !shot.contains('\u{1b}') && !shot.contains(&"x".repeat(40)),
        "{shot}"
    );
    assert!(shot.contains("외 3") && !shot.contains("c3"), "{shot}");
    assert!(shot.contains("[ 닫기 ]"), "{shot}");
}

/// A program in front is asked about as before, with what is behind it.
#[test]
fn a_program_in_front_and_one_in_the_background_are_both_told() {
    let (_tmp, mut app, seen, _) = app_of(120, 30);
    open(&mut app);
    seen.busy.store(true, Ordering::SeqCst);
    *seen.jobs.lock().unwrap() = jobs(&[("node", false)]);
    keys(&mut app, "\\q");
    let shot = draw_text(&mut app, 120, 30);
    assert!(
        shot.contains("돌고 있습니다") && shot.contains("node"),
        "{shot}"
    );
}

/// What is in the background ends with hdir as well.
#[test]
fn quitting_asks_about_what_is_in_the_background() {
    let (_tmp, mut app, seen, _) = app_of(120, 30);
    open(&mut app);
    press(&mut app, KeyCode::Char('\\'));
    press(&mut app, KeyCode::Tab);
    app.settings.confirm_quit = false;
    *seen.jobs.lock().unwrap() = jobs(&[("node", false)]);
    app.panel_action(Action::Quit);
    assert!(app.running, "it would end with hdir");
    let shot = draw_text(&mut app, 120, 30);
    assert!(shot.contains("node"), "{shot}");
    app.cancel_all_and_quit(Leaving::Cd, Context::Panel);
    until(&mut app, |a| !a.running);
    assert_eq!(seen.ended.load(Ordering::SeqCst), 1);
}

/// It keeps nobody from typing: the prompt is free.
#[test]
fn what_is_in_the_background_does_not_keep_names_out_of_the_line() {
    let (_tmp, mut app, seen, _) = app_of(120, 30);
    open(&mut app);
    *seen.jobs.lock().unwrap() = jobs(&[("node", false)]);
    app.panels[0].selected = ["a.txt"].iter().map(|&n| n.into()).collect();
    keys(&mut app, "\\n");
    assert!(seen.take_sent().contains("a.txt"));
}

/// HDIR-558: how to close it is on the screen wherever it stands.
#[test]
fn how_to_close_it_is_on_the_screen() {
    let foot = |app: &mut App, w, h| {
        let shot = draw_text(app, w, h);
        let has = |l: &&str| l.contains("\\ Tab");
        shot.lines()
            .find(has)
            .unwrap_or_else(|| panic!("{shot}"))
            .to_string()
    };
    // beside the files, in half of the narrowest screen with two panels too
    for (w, h) in [(120, 30), (80, 24)] {
        let (_tmp, mut app, _, _) = app_of(w, h);
        open(&mut app);
        let line = foot(&mut app, w, h);
        assert!(line.contains("\\ q 닫기") && !line.contains('…'), "{line}");
        keys(&mut app, "\\f");
        let line = foot(&mut app, w, h);
        assert!(
            line.contains("\\ q 닫기") && line.contains("되돌리기"),
            "{line}"
        );
    }
    let (_tmp, mut app, _, _) = app_of(60, 20);
    open(&mut app);
    let line = foot(&mut app, 60, 20);
    assert!(
        line.contains("\\ q 닫기") && line.contains("숨기기"),
        "{line}"
    );
    // in English as well
    with_lang(Lang::En, || {
        let (_tmp, mut app, _, _) = app_of(80, 24);
        open(&mut app);
        let line = foot(&mut app, 80, 24);
        assert!(line.contains("\\ q close") && !line.contains('…'), "{line}");
    });
    // and in the menu it is called what it is called elsewhere
    let (_tmp, mut app, _, _) = app_of(120, 30);
    open(&mut app);
    press(&mut app, KeyCode::Char('\\'));
    let shot = draw_text(&mut app, 120, 30);
    assert!(
        shot.contains("닫기") && !shot.contains("셸 끝내기"),
        "{shot}"
    );
}

#[test]
fn earlier_output_is_looked_at_with_the_arrows() {
    let (_tmp, mut app, seen, _) = app_of(120, 30);
    open(&mut app);
    draw_text(&mut app, 120, 30);
    let lines: String = (0..200).map(|i| format!("line{i}\r\n")).collect();
    seen.says(&lines);
    app.tick();
    assert!(!draw_text(&mut app, 120, 30).contains("line100"));
    keys(&mut app, "\\[");
    for _ in 0..4 {
        press(&mut app, KeyCode::PageUp);
    }
    let shot = draw_text(&mut app, 120, 30);
    assert!(
        shot.contains("line100") && !shot.contains("line199"),
        "{shot}"
    );
    assert_eq!(seen.take_sent(), "");
    press(&mut app, KeyCode::Esc);
    assert!(draw_text(&mut app, 120, 30).contains("line199"));
    // any other key ends it and is typed
    keys(&mut app, "\\[");
    press(&mut app, KeyCode::Up);
    keys(&mut app, "l");
    assert_eq!(seen.take_sent(), "l");
    assert!(draw_text(&mut app, 120, 30).contains("line199"));
}

#[test]
fn a_question_waits_until_the_files_have_the_keys() {
    let (_tmp, mut app, _seen, _) = app_of(120, 30);
    open(&mut app);
    assert!(!app.calm(), "typing goes to the shell");
    press(&mut app, KeyCode::Char('\\'));
    press(&mut app, KeyCode::Tab);
    assert!(app.calm());
}

#[test]
fn a_tool_window_stands_over_it_and_gives_the_keys_back() {
    let (_tmp, mut app, seen, _) = app_of(120, 30);
    open(&mut app);
    keys(&mut app, "\\xh");
    assert!(app.faillog.is_some());
    press(&mut app, KeyCode::Down);
    assert_eq!(seen.take_sent(), "");
    press(&mut app, KeyCode::Esc);
    assert!(app.faillog.is_none());
    keys(&mut app, "k");
    assert_eq!(seen.take_sent(), "k");
}

#[test]
fn it_is_looked_at_often_only_while_something_happens() {
    let (_tmp, mut app, seen, _) = app_of(120, 30);
    let slow = app.next_look();
    open(&mut app);
    keys(&mut app, "a");
    assert!(app.next_look() < slow);
    advance(1000);
    app.tick();
    assert_eq!(app.next_look(), slow);
    seen.says("b");
    app.tick();
    assert!(app.next_look() < slow);
    press(&mut app, KeyCode::Enter);
    keys(&mut app, "\\;");
    assert_eq!(app.next_look(), slow, "hidden");
}

#[test]
fn a_shell_that_takes_no_more_input_is_said() {
    let (_tmp, mut app, seen, _) = app_of(120, 30);
    open(&mut app);
    seen.full.store(true, Ordering::SeqCst);
    keys(&mut app, "a");
    assert!(app.status.is_some());
}

#[test]
fn places_without_a_folder_of_this_computer_are_refused() {
    let (_tmp, mut app, _, starts) = app_of(120, 30);
    app.panel_action(Action::TrashView);
    until(&mut app, |a| a.trash_views[0].is_some());
    app.trash_action(Action::PanelShell);
    assert!(!app.shell_is_open());
    assert!(starts.lock().unwrap().is_empty());
}

#[test]
fn another_leader_key_is_the_one_that_is_kept() {
    let (_tmp, mut app, seen, _) = app_of(120, 30);
    app.settings.leader.keys = vec![','];
    keys(&mut app, ",;");
    until(&mut app, |a| a.shell_pane_is_live());
    keys(&mut app, "\\,,");
    assert_eq!(seen.take_sent(), "\\,");
    // with no menu at all there is still a way back
    app.settings.leader.keys.clear();
    keys(&mut app, ",");
    press(&mut app, KeyCode::Char('\\'));
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::Down);
    assert_eq!(seen.take_sent(), ",");
}

#[test]
fn the_refused_quit_leads_to_the_shell() {
    with_lang(Lang::Ko, || {
        let (_tmp, mut app, seen, _) = app_of(120, 30);
        open(&mut app);
        keys(&mut app, "\\;");
        seen.busy.store(true, Ordering::SeqCst);
        app.panel_action(Action::Quit);
        let shot = draw_text(&mut app, 120, 30);
        assert!(shot.contains("; 셸로 가기"), "{shot}");
        assert!(!shot.contains("하나씩 취소할 수 없는"), "{shot}");
        keys(&mut app, ";");
        assert!(!app.quit_block.is_open());
        keys(&mut app, "q");
        assert_eq!(seen.take_sent(), "q", "shown again, with the keys");
    });
}

#[test]
fn what_runs_in_the_shell_holds_only_a_quit_up() {
    let (_tmp, mut app, seen, _) = app_of(120, 30);
    open(&mut app);
    seen.busy.store(true, Ordering::SeqCst);
    assert!(app.quit_cuts_short());
    // an update or a package change does not end it
    assert!(!app.jobs_run());
}

#[test]
fn titles_end_with_a_space_before_the_border() {
    let (_tmp, mut app, _, _) = app_of(120, 30);
    open(&mut app);
    let shot = draw_text(&mut app, 120, 30);
    assert!(shot.contains(": zsh ─"), "{shot}");
}

#[test]
fn the_lists_are_read_again_after_something_was_typed() {
    let (tmp, mut app, seen, _) = app_of(120, 30);
    open(&mut app);
    let new = tmp.path().join("left").join("made.txt");
    let has = |app: &App| {
        let panel = &app.panels[0];
        panel.entries.iter().any(|e| e.name == "made.txt")
    };
    // nothing typed: nothing can have changed
    fs::write(&new, "").unwrap();
    press(&mut app, KeyCode::Char('\\'));
    press(&mut app, KeyCode::Tab);
    assert!(app.panels[0].loading.is_none() && !has(&app));
    // typed, and left by each of the ways
    press(&mut app, KeyCode::Tab);
    keys(&mut app, "x");
    press(&mut app, KeyCode::Enter);
    keys(&mut app, "\\;");
    until(&mut app, |a| a.panels[0].loading.is_none());
    assert!(has(&app), "hidden");
    fs::remove_file(&new).unwrap();
    keys(&mut app, "\\;x");
    press(&mut app, KeyCode::Char('\\'));
    press(&mut app, KeyCode::Tab);
    until(&mut app, |a| a.panels[0].loading.is_none());
    assert!(!has(&app), "left");
    fs::write(&new, "").unwrap();
    press(&mut app, KeyCode::Tab);
    keys(&mut app, "x");
    advance(5000);
    seen.exits(0);
    app.tick();
    until(&mut app, |a| a.panels[0].loading.is_none());
    assert!(has(&app), "ended");
}

#[test]
fn a_followed_log_has_the_place_until_it_closes() {
    let (tmp, mut app, seen, _) = app_of(120, 30);
    open(&mut app);
    seen.says("in the shell");
    app.tick();
    press(&mut app, KeyCode::Char('\\'));
    press(&mut app, KeyCode::Tab);
    let (_tx, rx) = mpsc::channel();
    let log = tmp.path().join("app.log");
    app.follow = Some(FollowPane::with_follower(
        log,
        crate::follow_src::Follower::detached(rx),
    ));
    let shot = draw_text(&mut app, 120, 30);
    assert!(
        shot.contains("app.log") && !shot.contains("in the shell"),
        "{shot}"
    );
    app.follow = None;
    assert!(draw_text(&mut app, 120, 30).contains("in the shell"));
}

#[test]
fn what_the_status_line_said_goes_with_the_next_key() {
    let (_tmp, mut app, _, _) = app_of(120, 30);
    open(&mut app);
    app.status = Some("copied".into());
    keys(&mut app, "a");
    assert_eq!(app.status, None);
}

#[test]
fn every_layout_gives_the_program_the_size_it_is_drawn_in() {
    for mode in [Mode::Classic, Mode::Dev] {
        for (w, h) in [
            (80, 24),
            (120, 30),
            (200, 50),
            (79, 24),
            (20, 6),
            (3, 2),
            (1, 1),
        ] {
            for full in [false, true] {
                let (_tmp, mut app, seen, _) = app_of(w, h);
                app.mode = mode;
                app.third_override = Some(true);
                open(&mut app);
                if full {
                    keys(&mut app, "\\f");
                }
                draw_text(&mut app, w, h);
                seen.says("\x1b[2J\x1b[H\x1b[999;999H\x1b[1D##");
                app.tick();
                let shot = draw_text(&mut app, w, h);
                if w >= 20 {
                    assert!(shot.contains("##"), "{mode:?} {w}x{h} full {full}\n{shot}");
                }
            }
        }
    }
}

#[test]
fn a_backslash_before_a_key_the_menu_has_not_is_typed_with_it() {
    let (_tmp, mut app, seen, _) = app_of(120, 30);
    open(&mut app);
    keys(&mut app, "a\\ b\\$x\\\"\\d");
    assert_eq!(seen.take_sent(), "a\\ b\\$x\\\"\\d");
    // a line that goes on
    press(&mut app, KeyCode::Char('\\'));
    press(&mut app, KeyCode::Enter);
    assert_eq!(seen.take_sent(), "\\\r");
    assert!(app.leader.is_none() && app.status.is_none());
    // the arrows are the menu's, and so is Enter on what they reached
    press(&mut app, KeyCode::Char('\\'));
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    assert_eq!(seen.take_sent(), "");
    // Esc only closes it; in a group a wrong key is a wrong key
    press(&mut app, KeyCode::Char('\\'));
    press(&mut app, KeyCode::Esc);
    keys(&mut app, "\\x$");
    assert_eq!(seen.take_sent(), "");
}

#[test]
fn in_a_command_that_is_typed_the_menus_signs_are_text() {
    let (_tmp, mut app, seen, _) = app_of(120, 30);
    open(&mut app);
    keys(&mut app, "find . -exec ls {} \\;");
    press(&mut app, KeyCode::Enter);
    keys(&mut app, "grep '\\[a\\?'");
    assert_eq!(seen.take_sent(), "find . -exec ls {} \\;\rgrep '\\[a\\?'");
    keys(&mut app, "a");
    let shot = draw_text(&mut app, 70, 24);
    assert!(!shot.contains("\\ ;"), "not offered then: {shot}");
    // a letter is the menu's all the same; Ctrl+C and Ctrl+U empty the line
    ctrl(&mut app, 'c');
    let shot = draw_text(&mut app, 70, 24);
    assert!(shot.contains("\\ ;"), "{shot}");
    keys(&mut app, "b");
    ctrl(&mut app, 'u');
    seen.take_sent();
    keys(&mut app, "\\;");
    assert!(!app.shell_shown(), "on an empty prompt it hides");
    // `\q` in a line ends no shell without a question
    keys(&mut app, "\\;grep \\q");
    assert!(app.shell_is_open() && app.dialog.is_some());
    press(&mut app, KeyCode::Esc);
    assert!(app.shell_is_open() && app.dialog.is_none());
    ctrl(&mut app, 'c');
    keys(&mut app, "\\;");
    seen.take_sent();
    // what a program is given is no command line
    keys(&mut app, "\\;");
    seen.busy.store(true, Ordering::SeqCst);
    keys(&mut app, "abc\\;");
    assert!(!app.shell_shown());
}

#[test]
fn ending_it_reads_the_lists_again_and_keeps_nothing_of_it() {
    let (tmp, mut app, _, _) = app_of(120, 30);
    open(&mut app);
    keys(&mut app, "x");
    press(&mut app, KeyCode::Enter);
    fs::write(tmp.path().join("left").join("made.txt"), "").unwrap();
    keys(&mut app, "\\q");
    until(&mut app, |a| a.panels[0].loading.is_none());
    let panel = &app.panels[0];
    assert!(panel.entries.iter().any(|e| e.name == "made.txt"));
    // kept for the kill, which is over long before this
    assert_eq!(app.shells_ending.len(), 1);
    advance(5000);
    app.tick();
    assert_eq!(app.shells_ending.len(), 0);
}

#[test]
fn a_quick_failure_out_of_sight_takes_no_keys() {
    let (_tmp, mut app, seen, _) = app_of(120, 30);
    open(&mut app);
    keys(&mut app, "\\;");
    seen.exits(1);
    app.tick();
    assert!(!app.shell_is_open() && app.status.is_some());
    press(&mut app, KeyCode::Down);
    assert_eq!(seen.take_sent(), "");
}

/// No exit code is made up for one that a signal ended.
#[cfg(unix)]
#[test]
fn a_shell_ended_by_a_signal_says_so() {
    let (_tmp, mut app, seen, _) = app_of(80, 16);
    open(&mut app);
    seen.exits(u32::MAX);
    app.tick();
    let said = app.status.clone().unwrap_or_default();
    assert!(said.contains("신호") && !said.contains('1'), "{said}");
}

#[test]
fn the_info_column_makes_way_for_it_as_for_a_log() {
    let (_tmp, mut app, seen, _) = app_of(200, 16);
    app.third_override = Some(true);
    assert!(draw_text(&mut app, 200, 16).contains("┌ 명령"));
    open(&mut app);
    let shot = draw_text(&mut app, 200, 16);
    assert!(
        shot.contains("┌ 셸: zsh") && !shot.contains("┌ 명령"),
        "{shot}"
    );
    assert_eq!(seen.screen.lock().unwrap().size().1, 98);
    // hidden, and with one panel only, where the files have the screen
    keys(&mut app, "\\;");
    assert!(draw_text(&mut app, 200, 16).contains("┌ 명령"));
    keys(&mut app, "\\;");
    app.toggle_panel_count();
    press(&mut app, KeyCode::Char('\\'));
    press(&mut app, KeyCode::Tab);
    assert!(draw_text(&mut app, 200, 16).contains("┌ 명령"));
}

#[test]
fn the_cd_to_the_panels_folder_is_typed_and_the_user_runs_it() {
    let (tmp, mut app, seen, _) = app_of(120, 30);
    let odd = tmp.path().join("left").join("it's a $(dir)");
    fs::create_dir(&odd).unwrap();
    open(&mut app);
    app.panels[0].cwd = odd.clone();
    keys(&mut app, "\\c");
    let quoted = odd.to_str().unwrap().replace('\'', "'\\''");
    // no Enter: typed while a program ran, or the end of a command of several
    // lines, there may be something before it that hdir does not know of
    assert_eq!(seen.take_sent(), format!(" cd '{quoted}'"));
    assert!(app.status.is_some(), "it says what is left to do");
    // it is a line now; not into the middle of one
    keys(&mut app, "\\c");
    assert_eq!(seen.take_sent(), "");
    ctrl(&mut app, 'c');
    seen.take_sent();
    keys(&mut app, "\\c");
    assert!(seen.take_sent().starts_with(" cd "));
    // a program runs: it would get the letters
    press(&mut app, KeyCode::Enter);
    seen.take_sent();
    seen.busy.store(true, Ordering::SeqCst);
    keys(&mut app, "\\c\\n");
    assert_eq!(seen.take_sent(), "");
}

#[test]
fn a_found_list_is_not_left_for_the_shells_folder() {
    let (_tmp, mut app, seen, _) = app_of(120, 30);
    open(&mut app);
    app.settings.panel_follows_shell = true;
    let right = app.panels[1].cwd.clone();
    let base = app.panels[0].cwd.clone();
    let list = crate::feed::ListSession::new(base, "a".into(), false, None);
    app.panels[0].location = Location::List(Arc::new(list));
    *seen.folder.lock().unwrap() = Some(right);
    keys(&mut app, "\\g\\c");
    assert!(app.place_wanted.is_none() && app.status.is_some());
    assert_eq!(seen.take_sent(), "");
}

/// The shell prints something and its folder is looked at.
fn settle(app: &mut App, seen: &Seen) {
    seen.says("$ ");
    app.tick();
    advance(1000);
    app.tick();
}

#[test]
fn following_leaves_a_found_list_and_a_panel_that_is_there() {
    let (_tmp, mut app, seen, _) = app_of(120, 30);
    open(&mut app);
    app.settings.panel_follows_shell = true;
    let left = app.panels[0].cwd.clone();
    let right = app.panels[1].cwd.clone();
    let shell_in = |dir: &Path| *seen.folder.lock().unwrap() = Some(dir.to_path_buf());
    shell_in(&right);
    settle(&mut app, &seen);
    // to where the panel is: it keeps its marks
    app.panels[0].selected = [OsString::from("a.txt")].into();
    shell_in(&left);
    settle(&mut app, &seen);
    assert!(app.place_wanted.is_none() && app.panels[0].loading.is_none());
    assert_eq!(app.panels[0].selected.len(), 1);
    let list = crate::feed::ListSession::new(left.clone(), "a".into(), false, None);
    app.panels[0].location = Location::List(Arc::new(list));
    shell_in(&right);
    settle(&mut app, &seen);
    assert!(app.place_wanted.is_none() && app.panels[0].is_list());
}

#[test]
fn a_move_while_the_panel_is_on_its_way_is_followed_afterwards() {
    let (_tmp, mut app, seen, _) = app_of(120, 30);
    open(&mut app);
    app.settings.panel_follows_shell = true;
    let left = app.panels[0].cwd.clone();
    let right = app.panels[1].cwd.clone();
    *seen.folder.lock().unwrap() = Some(left.clone());
    settle(&mut app, &seen);
    // the folder before is still being read when the shell goes on
    let _ = app.panels[0].begin_change_dir(9_999, left.clone(), None, LoadKind::Enter);
    *seen.folder.lock().unwrap() = Some(right.clone());
    settle(&mut app, &seen);
    assert!(app.place_wanted.is_none(), "one after the other");
    app.panels[0].loading = None;
    let end = Instant::now() + Duration::from_secs(10);
    while !crate::platform::same_dir(&app.panels[0].cwd, &right) {
        assert!(Instant::now() < end, "never followed");
        advance(200);
        app.tick();
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn a_folder_chosen_while_another_is_checked_wins() {
    let (_tmp, mut app, _seen, _) = app_of(120, 30);
    let left = app.panels[0].cwd.clone();
    let right = app.panels[1].cwd.clone();
    let checked = |app: &App| PlaceChoice {
        panel: 0,
        remote: false,
        generation: app.connect_gen,
        from: (left.clone(), None),
        dir: right.clone(),
    };
    // a re-read of the folder it is in is no choice
    app.place_wanted = Some(checked(&app));
    let _ = app.panels[0].begin_change_dir(9_998, left.clone(), None, LoadKind::Reload);
    app.apply_place_answer((right.clone(), true));
    assert_eq!(app.panels[0].loading.as_ref().unwrap().dir, right);
    let other = left.parent().unwrap().to_path_buf();
    app.panels[0].loading = None;
    app.place_wanted = Some(checked(&app));
    let _ = app.panels[0].begin_change_dir(9_999, other.clone(), None, LoadKind::Enter);
    app.apply_place_answer((right.clone(), true));
    assert_eq!(app.panels[0].loading.as_ref().unwrap().dir, other);
    assert!(app.place_wanted.is_none());
}

#[test]
fn going_to_the_folder_it_is_in_leaves_the_panel_alone() {
    let (_tmp, mut app, seen, _) = app_of(120, 30);
    open(&mut app);
    app.panels[0].selected = [OsString::from("a.txt")].into();
    *seen.folder.lock().unwrap() = Some(app.panels[0].cwd.clone());
    keys(&mut app, "\\g");
    assert!(app.place_wanted.is_none() && app.panels[0].loading.is_none());
    assert_eq!(app.panels[0].selected.len(), 1);
}

#[test]
fn a_shell_whose_quotes_are_not_known_gets_plain_names_only() {
    for shell in ["/bin/tcsh", "/usr/bin/nu", "/usr/bin/elvish"] {
        let (_tmp, mut app, seen, _) = app_of(120, 30);
        let left = app.panels[0].cwd.clone();
        fs::write(left.join("a!b"), "").unwrap();
        app.panels[0].reload();
        app.shell_path = shell.into();
        open(&mut app);
        app.panels[0].selected = [OsString::from("a!b")].into();
        keys(&mut app, "\\n");
        assert_eq!(seen.take_sent(), "", "{shell}");
        app.panels[0].selected = [OsString::from("a.txt")].into();
        keys(&mut app, "\\n");
        assert!(seen.take_sent().ends_with("a.txt "), "{shell}");
    }
}

#[test]
fn names_go_into_the_line_and_nothing_runs() {
    let (_tmp, mut app, seen, _) = app_of(120, 30);
    // (as hdir names it: on a Mac the temp folder is behind a link)
    let left = app.panels[0].cwd.clone();
    let names = ["-rf", "a b.txt", "a.txt", "it's"];
    for name in names {
        fs::write(left.join(name), "").unwrap();
    }
    app.panels[0].reload();
    app.panels[0].selected = names.iter().map(|&n| n.into()).collect();
    open(&mut app);
    keys(&mut app, "ls \\n");
    let sent = seen.take_sent();
    let want = "ls ./-rf 'a b.txt' a.txt 'it'\\''s' ";
    assert_eq!(words(&sent), words(want), "{sent}");
    assert!(!sent.contains('\r'));
    // the shell is somewhere else: whole paths
    *seen.folder.lock().unwrap() = Some(app.panels[1].cwd.clone());
    app.panels[0].selected = ["a.txt"].iter().map(|&n| n.into()).collect();
    keys(&mut app, "\\n");
    // (the shell of these tests is an sh: it reads a `\` of Windows as its own)
    let path = left.join("a.txt").to_str().unwrap().to_string();
    let whole = if cfg!(windows) {
        format!("'{path}' ")
    } else {
        format!("{path} ")
    };
    assert_eq!(seen.take_sent(), whole);
    // one piece for a shell that knows such
    seen.says("\x1b[?2004h");
    keys(&mut app, "\\n");
    assert_eq!(seen.take_sent(), format!("\x1b[200~{whole}\x1b[201~"));
}

/// The words of the line in one order (the selection has none of its own).
fn words(line: &str) -> Vec<String> {
    let marked = line.replace("a b.txt", "a_b.txt");
    let mut words: Vec<String> = marked.split(' ').map(String::from).collect();
    words.sort_unstable();
    words
}

#[cfg(unix)]
#[test]
fn a_name_with_a_line_break_never_ends_the_line() {
    // (a plain sh has no way to write it)
    for (shell, writes) in [("/bin/zsh", true), ("/bin/sh", false)] {
        let (tmp, mut app, seen, _) = app_of(120, 30);
        app.shell_path = shell.into();
        let name = "a\nrm -r x";
        fs::write(tmp.path().join("left").join(name), "").unwrap();
        app.panels[0].reload();
        app.panels[0].selected = [name].iter().map(|&n| n.into()).collect();
        open(&mut app);
        keys(&mut app, "\\n");
        let sent = seen.take_sent();
        assert!(!sent.contains(['\n', '\r']), "{sent}");
        assert_eq!(sent.contains("$'\\x0a'"), writes, "{sent}");
        assert_eq!(sent.is_empty(), !writes, "{sent}");
        assert_eq!(app.status.is_some(), !writes, "{:?}", app.status);
    }
}

#[test]
fn the_panel_goes_to_the_shells_folder() {
    let (tmp, mut app, seen, _) = app_of(120, 30);
    let right = tmp.path().join("right");
    open(&mut app);
    *seen.folder.lock().unwrap() = Some(right.clone());
    keys(&mut app, "\\g");
    until(&mut app, |a| {
        crate::platform::same_dir(&a.panels[0].cwd, &right)
    });
    // the keys stay where they were
    keys(&mut app, "x");
    assert_eq!(seen.take_sent(), "x");
    *seen.folder.lock().unwrap() = None;
    keys(&mut app, "\\g");
    assert!(app.status.is_some());
}

#[test]
fn the_panel_follows_a_cd_only_when_set_to() {
    let (_tmp, mut app, seen, _) = app_of(120, 30);
    let (left, right) = (app.panels[0].cwd.clone(), app.panels[1].cwd.clone());
    let sub = left.join("sub");
    fs::create_dir(&sub).unwrap();
    let at = |a: &App, dir: &Path| crate::platform::same_dir(&a.panels[0].cwd, dir);
    let prompt = |app: &mut App| {
        seen.says("$ ");
        app.tick();
        advance(1000);
        app.tick();
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(50) || app.panels[0].loading.is_some() {
            app.tick();
            std::thread::sleep(Duration::from_millis(1));
        }
    };
    open(&mut app);
    prompt(&mut app);
    *seen.folder.lock().unwrap() = Some(right.clone());
    prompt(&mut app);
    assert!(at(&app, &left), "off as it comes");
    app.settings.panel_follows_shell = true;
    prompt(&mut app);
    assert!(
        at(&app, &left),
        "where it is when first looked at is no move"
    );
    *seen.folder.lock().unwrap() = Some(sub.clone());
    seen.busy.store(true, Ordering::SeqCst);
    prompt(&mut app);
    assert!(at(&app, &left), "a program runs");
    seen.busy.store(false, Ordering::SeqCst);
    prompt(&mut app);
    until(&mut app, |a| at(a, &sub));
    // not under the hands of somebody in the files
    press(&mut app, KeyCode::Char('\\'));
    press(&mut app, KeyCode::Tab);
    *seen.folder.lock().unwrap() = Some(right.clone());
    prompt(&mut app);
    assert!(at(&app, &sub));
    press(&mut app, KeyCode::Tab);
    prompt(&mut app);
    assert!(at(&app, &sub), "nor later for it");
    // hdir's own cd moves the shell, not the panel
    keys(&mut app, "\\c");
    *seen.folder.lock().unwrap() = Some(sub.clone());
    prompt(&mut app);
    assert!(at(&app, &sub));
}

#[test]
fn esc_goes_to_the_shell_and_not_to_the_filter_of_the_files() {
    let (_t, mut app, seen, _) = app_of(120, 40);
    app.panels[0].set_filter("a");
    open(&mut app);
    assert!(app.shell_takes_keys());
    assert_eq!(app.clear_keys(), (None, None));
    seen.take_sent();
    press(&mut app, KeyCode::Esc);
    until(&mut app, |_| !seen.sent.lock().unwrap().is_empty());
    assert_eq!(app.panels[0].filter(), Some("a"));
}
