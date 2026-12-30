//! HDIR-442: `u` in the `.env` window puts a profile into the place of `.env`.
//!
//! Temporary folders and made-up values only.

use std::sync::{Mutex, mpsc};

use super::job_window::{advance, fake_mono};
use super::*;
use crate::env_profile::BACKUP;
use crate::env_run::{
    Added, ContentHash, EnvDisk, EnvFileEntry, EnvRunner, EnvSnapshot, LocalEnvRunner, WriteError,
    Written,
};
use crate::leader::Cmd;

const PROD: &str = "A=hush_prod\nOLD=hush_old\n";
const DEV: &str = "A=hush_dev\nNEW=hush_new\n";

fn settle_env(app: &mut App) {
    let start = Instant::now();
    loop {
        app.tick();
        let busy = app
            .env
            .as_ref()
            .is_some_and(|p| p.loading() || p.asking_git() || p.asking_switch() || p.busy())
            || app.env_writing();
        if !busy {
            return;
        }
        assert!(start.elapsed() < Duration::from_secs(30), "timed out");
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn disk(files: &[(&str, &str)]) -> (TempDir, App) {
    let t = tempfile::tempdir().unwrap();
    for &(name, body) in files {
        fs::write(t.path().join(name), body).unwrap();
    }
    let mut app = App::new(t.path().to_path_buf(), t.path().to_path_buf());
    for i in 0..2 {
        app.panels[i].show_hidden = true;
        app.reload_panel(i, None);
    }
    settle(&mut app);
    app.mono = fake_mono;
    (t, app)
}

fn open_window(app: &mut App) {
    draw_text(app, 80, 24);
    app.panel_action(Action::Env);
    settle_env(app);
}

fn go_to(app: &mut App, name: &str) {
    for _ in 0..8 {
        if app.env.as_ref().unwrap().current_file_name() == name {
            return;
        }
        press(app, KeyCode::Char(']'));
        settle_env(app);
    }
    panic!("no tab {name}");
}

/// The window on the tab `name`.
fn on(files: &[(&str, &str)], name: &str) -> (TempDir, App) {
    let (t, mut app) = disk(files);
    open_window(&mut app);
    go_to(&mut app, name);
    (t, app)
}

fn standard() -> (TempDir, App) {
    on(&[(".env", PROD), (".env.dev", DEV)], ".env.dev")
}

fn ch(app: &mut App, c: char) {
    press(app, KeyCode::Char(c));
}

fn ask(app: &mut App) {
    ch(app, 'u');
    settle_env(app);
    assert!(app.dialog.is_some(), "no question: {:?}", app.status);
}

fn yes(app: &mut App) {
    advance(400);
    ch(app, 'y');
    settle_env(app);
}

fn read(t: &TempDir, name: &str) -> Option<String> {
    fs::read_to_string(t.path().join(name)).ok()
}

fn said(app: &App) -> String {
    app.status.clone().unwrap_or_default()
}

fn untouched(t: &TempDir) {
    assert_eq!(read(t, ".env").unwrap(), PROD);
    assert_eq!(read(t, BACKUP), None);
}

#[test]
fn u_asks_and_writes_only_on_y() {
    let (t, mut app) = standard();
    // Enter, Esc and `n` are no
    for no in [KeyCode::Enter, KeyCode::Esc, KeyCode::Char('n')] {
        ask(&mut app);
        advance(400);
        press(&mut app, no);
        assert!(app.dialog.is_none());
        settle_env(&mut app);
        untouched(&t);
    }
    ask(&mut app);
    let s = draw_text(&mut app, 80, 24);
    for want in [
        "프로필 전환",
        ".env.dev → .env",
        "추가 1: NEW",
        "빠짐 1: OLD",
        "값이 바뀜 1: A",
        BACKUP,
    ] {
        assert!(s.contains(want), "{want}\n{s}");
    }
    assert!(!s.contains("hush"), "{s}");
    // too soon
    ch(&mut app, 'y');
    settle_env(&mut app);
    untouched(&t);
    yes(&mut app);
    assert_eq!(read(&t, ".env").unwrap(), DEV);
    assert_eq!(read(&t, ".env.dev").unwrap(), DEV);
    assert_eq!(read(&t, BACKUP).unwrap(), PROD);
    let status = said(&app);
    for want in [".env.dev", BACKUP, "u"] {
        assert!(status.contains(want), "{want}: {status}");
    }
    assert!(!status.contains("hush"), "{status}");
    let pane = app.env.as_ref().unwrap();
    assert_eq!(pane.current_file_name(), ".env.dev");
    settle(&mut app);
    assert!(app.panels[0].entries.iter().any(|e| e.name == BACKUP));
}

#[test]
fn the_backups_own_tab_brings_the_kept_file_back() {
    let (t, mut app) = on(&[(".env", PROD), (BACKUP, DEV)], BACKUP);
    ask(&mut app);
    assert!(draw_text(&mut app, 80, 24).contains("자리를 바꿈"));
    yes(&mut app);
    assert_eq!(read(&t, ".env").unwrap(), DEV);
    assert_eq!(read(&t, BACKUP).unwrap(), PROD);
    ask(&mut app);
    yes(&mut app);
    assert_eq!(read(&t, ".env").unwrap(), PROD);
    assert_eq!(read(&t, BACKUP).unwrap(), DEV);
}

#[test]
fn keys_that_come_in_a_burst_write_nothing() {
    let (t, mut app) = standard();
    app.burst = true;
    for c in "uyxy".chars() {
        ch(&mut app, c);
    }
    settle_env(&mut app);
    for c in "yy".chars() {
        advance(400);
        ch(&mut app, c);
    }
    app.burst = false;
    settle_env(&mut app);
    untouched(&t);
}

/// What the menu says of `u`, and what the key says.
fn refusals(app: &mut App) -> (Option<String>, String) {
    let menu = app.why_not_cmd(Context::Env, Cmd::Letter('u'));
    app.status = None;
    ch(app, 'u');
    let key = said(app);
    settle_env(app);
    assert!(app.dialog.is_none());
    (menu, key)
}

#[test]
fn the_menu_dims_u_with_the_reason_of_the_key() {
    let files = [
        (".env", PROD),
        (".env.dev", DEV),
        (".env.example", "A=\n"),
        (".envrc", "export A=1\n"),
    ];
    for (tab, want) in [
        (".env", "[ ]"),
        (".env.example", "템플릿"),
        (".envrc", "스크립트"),
    ] {
        let (_t, mut app) = on(&files, tab);
        let (menu, key) = refusals(&mut app);
        assert!(key.contains(want), "{tab}: {key}");
        assert_eq!(menu.as_deref(), Some(key.as_str()), "{tab}");
    }
    // the file went away after the folder was read, and the window has no list yet
    let (t, mut app) = disk(&[(".env", "")]);
    fs::remove_file(t.path().join(".env")).unwrap();
    open_window(&mut app);
    let (menu, key) = refusals(&mut app);
    assert_eq!(menu.as_deref(), Some(key.as_str()));
    assert!(key.contains("없음"), "{key}");
    let (_t, mut app) = standard();
    ch(&mut app, 'r');
    let menu = app.why_not_cmd(Context::Env, Cmd::Letter('u'));
    ch(&mut app, 'u');
    assert_eq!(menu.as_deref(), Some(said(&app).as_str()));
}

#[test]
fn the_menu_asks_too() {
    let (t, mut app) = standard();
    assert_eq!(app.why_not_cmd(Context::Env, Cmd::Letter('u')), None);
    ch(&mut app, '\\');
    let s = draw_text(&mut app, 80, 24);
    assert!(s.contains("이 파일을 .env로"), "{s}");
    ch(&mut app, 'u');
    settle_env(&mut app);
    assert!(app.dialog.is_some(), "{:?}", app.status);
    yes(&mut app);
    assert_eq!(read(&t, ".env").unwrap(), DEV);
}

#[test]
fn an_answer_that_comes_too_late_opens_nothing() {
    // the tab has changed, also when it is back again
    for back in [false, true] {
        let (t, mut app) = standard();
        ch(&mut app, 'u');
        ch(&mut app, '[');
        if back {
            ch(&mut app, ']');
        }
        settle_env(&mut app);
        assert!(app.dialog.is_none(), "{back}");
        assert!(said(&app).contains("u"), "{:?}", app.status);
        untouched(&t);
    }
    // the file has changed
    let (t, mut app) = standard();
    ch(&mut app, 'u');
    fs::write(t.path().join(".env.dev"), "A=hush_later\n").unwrap();
    ch(&mut app, 'r');
    settle_env(&mut app);
    assert!(app.dialog.is_none());
    // a box or a menu is open, or the files have the keys
    for key in [
        KeyCode::Char('a'),
        KeyCode::Char('\\'),
        KeyCode::Char('/'),
        KeyCode::Tab,
    ] {
        let (t, mut app) = standard();
        ch(&mut app, 'u');
        press(&mut app, key);
        settle_env(&mut app);
        assert!(app.dialog.is_none(), "{key:?}");
        assert!(said(&app).contains("u"), "{key:?}: {:?}", app.status);
        untouched(&t);
    }
    // the window is closed
    let (t, mut app) = standard();
    ch(&mut app, 'u');
    press(&mut app, KeyCode::Esc);
    assert!(app.env.is_none());
    std::thread::sleep(Duration::from_millis(100));
    app.tick();
    assert!(app.dialog.is_none());
    untouched(&t);
}

#[test]
fn a_question_closes_when_the_profile_under_it_is_another() {
    let (t, mut app) = standard();
    ask(&mut app);
    fs::write(t.path().join(".env.dev"), "A=hush_later\n").unwrap();
    app.env.as_mut().unwrap().refresh();
    settle_env(&mut app);
    assert!(app.dialog.is_none());
}

#[test]
fn an_env_changed_behind_the_question_is_not_written_over() {
    let (t, mut app) = standard();
    ask(&mut app);
    fs::write(t.path().join(".env"), "A=hush_theirs\n").unwrap();
    yes(&mut app);
    assert_eq!(read(&t, ".env").unwrap(), "A=hush_theirs\n");
    assert_eq!(read(&t, BACKUP), None);
    assert!(said(&app).contains("바뀜"), "{:?}", app.status);
}

/// The local disk, where the write of `.env` waits until it is told to go, or
/// fails.
struct Slow {
    go: Mutex<mpsc::Receiver<bool>>,
}

impl EnvRunner for Slow {
    fn discover(&self, dir: &Path) -> Result<Vec<EnvFileEntry>, String> {
        LocalEnvRunner.discover(dir)
    }
    fn read(&self, path: &Path) -> Result<EnvSnapshot, String> {
        LocalEnvRunner.read(path)
    }
    fn write(
        &self,
        path: &Path,
        expected: Option<ContentHash>,
        bytes: &[u8],
    ) -> Result<Written, WriteError> {
        LocalEnvRunner.write(path, expected, bytes)
    }
    fn set_private(&self, path: &Path, mode: u32) -> Result<Option<u32>, String> {
        LocalEnvRunner.set_private(path, mode)
    }
    fn add_ignore_rule(&self, top: &Path, rel: &Path) -> Result<Added, String> {
        LocalEnvRunner.add_ignore_rule(top, rel)
    }
    fn disk(&self) -> &dyn EnvDisk {
        self
    }
}

impl EnvDisk for Slow {
    fn look_at(&self, path: &Path) -> Result<crate::env_run::At, String> {
        LocalEnvRunner.look_at(path)
    }
    fn read_through(&self, path: &Path) -> Result<Option<Vec<u8>>, String> {
        LocalEnvRunner.read_through(path)
    }
    fn same_file(&self, a: &Path, b: &Path) -> bool {
        LocalEnvRunner.same_file(a, b)
    }
    fn keep_private(
        &self,
        path: &Path,
        expected: Option<ContentHash>,
        bytes: &[u8],
        also: &dyn Fn() -> bool,
    ) -> Result<(), WriteError> {
        LocalEnvRunner.keep_private(path, expected, bytes, also)
    }
    fn put_in_place(
        &self,
        path: &Path,
        expected: Option<ContentHash>,
        bytes: &[u8],
        also: &dyn Fn() -> bool,
    ) -> Result<(), WriteError> {
        let go = self
            .go
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(30));
        if !go.expect("never let go") {
            return Err(WriteError::Io("cannot write".into()));
        }
        LocalEnvRunner.put_in_place(path, expected, bytes, also)
    }
    fn set_aside(&self, dir: &Path, bytes: &[u8]) -> Result<PathBuf, String> {
        LocalEnvRunner.set_aside(dir, bytes)
    }
    fn discard(&self, path: &Path) -> Result<(), String> {
        LocalEnvRunner.discard(path)
    }
}

fn slow() -> (TempDir, App, mpsc::Sender<bool>) {
    let (t, mut app) = disk(&[(".env", PROD), (".env.dev", DEV)]);
    let (go, gate) = mpsc::channel();
    app.env_local = Some(Arc::new(Slow {
        go: Mutex::new(gate),
    }));
    open_window(&mut app);
    go_to(&mut app, ".env.dev");
    ask(&mut app);
    advance(400);
    ch(&mut app, 'y');
    assert!(app.env_writing());
    (t, app, go)
}

#[test]
fn closing_during_the_write_lets_it_end_and_quitting_is_warned() {
    let (t, mut app, go) = slow();
    assert!(app.cut_short_lines().iter().any(|l| l.contains(".env")));
    ch(&mut app, 'u');
    assert!(said(&app).contains("저장 중"), "{:?}", app.status);
    press(&mut app, KeyCode::Esc);
    assert!(app.env.is_none() && app.env_writing());
    // the window opened anew asks no second switch meanwhile
    app.panel_action(Action::Env);
    let start = Instant::now();
    while app.env.as_ref().is_some_and(|p| p.loading()) {
        assert!(start.elapsed() < Duration::from_secs(30), "timed out");
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
    press(&mut app, KeyCode::Char(']'));
    let menu = app.why_not_cmd(Context::Env, Cmd::Letter('u'));
    ch(&mut app, 'u');
    assert!(app.dialog.is_none());
    assert_eq!(menu.as_deref(), Some(said(&app).as_str()));
    press(&mut app, KeyCode::Esc);
    app.status = None;
    go.send(true).unwrap();
    settle_env(&mut app);
    assert_eq!(read(&t, ".env").unwrap(), DEV);
    assert_eq!(read(&t, BACKUP).unwrap(), PROD);
    let status = said(&app);
    assert!(status.contains(".env.dev"), "{status}");
    assert!(!status.contains("hush"), "{status}");
    settle(&mut app);
    assert!(app.panels[0].entries.iter().any(|e| e.name == BACKUP));
}

#[test]
fn a_failure_is_told_and_logged_with_names_only() {
    let cfg = tempfile::tempdir().unwrap();
    let (t, mut app, go) = slow();
    app.configure(Some(cfg.path().to_path_buf()), None);
    app.mono = fake_mono;
    go.send(false).unwrap();
    settle_env(&mut app);
    assert_eq!(read(&t, ".env").unwrap(), PROD);
    let status = said(&app);
    assert!(status.contains("cannot write"), "{status}");
    assert!(!status.contains("hush"), "{status}");
    std::thread::sleep(Duration::from_millis(200));
    app.tick();
    for entry in fs::read_dir(cfg.path()).unwrap() {
        let bytes = fs::read(entry.unwrap().path()).unwrap_or_default();
        assert!(!String::from_utf8_lossy(&bytes).contains("hush"));
    }
}

#[test]
fn the_box_fits_80x24_and_40_columns_and_speaks_english() {
    use crate::i18n::{Lang, with_lang};
    for (w, lang, yes_button) in [
        (80, Lang::Ko, "전환(y)"),
        (40, Lang::Ko, "전환(y)"),
        (80, Lang::En, "Switch(y)"),
        (40, Lang::En, "Switch(y)"),
    ] {
        with_lang(lang, || {
            let many: String = (1..=12).map(|n| format!("NAME_{n}=hush\n")).collect();
            let (_t, mut app) = on(
                &[(".env", PROD), (".env.dev", &many), (BACKUP, DEV)],
                ".env.dev",
            );
            ask(&mut app);
            let s = draw_text(&mut app, w, 24);
            assert!(s.contains(yes_button) && s.contains("NAME_8"), "{w}:\n{s}");
            assert!(!s.contains("hush"), "{s}");
            if lang == Lang::En {
                assert!(
                    s.contains("Switch profile") && s.contains("4 more"),
                    "{w}:\n{s}"
                );
                assert!(!s.chars().any(|c| ('가'..='힣').contains(&c)), "{s}");
                yes(&mut app);
                assert!(said(&app).contains("kept"), "{:?}", app.status);
                ch(&mut app, '\\');
                let menu = draw_text(&mut app, 80, 24);
                assert!(menu.contains("Use as .env"), "{menu}");
            }
        });
    }
}
