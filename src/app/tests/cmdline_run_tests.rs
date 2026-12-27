//! HDIR-31/32: command line, cwd on exit

use super::*;
use crate::launcher::Launcher;
use std::sync::Mutex;

struct ShellFake {
    log: Mutex<Vec<String>>,
    result: Mutex<Result<i32, String>>,
}

impl Launcher for ShellFake {
    fn run(&self, _: &[OsString], _: &Path) -> Result<(), String> {
        unreachable!("command line uses run_shell")
    }
    fn spawn_detached(&self, _: &[OsString], _: &Path) -> Result<(), String> {
        Ok(())
    }
    fn wait_key(&self) {
        self.log.lock().unwrap().push("wait_key".into());
    }
    fn run_shell(&self, argv: &[OsString], cwd: &Path) -> Result<i32, String> {
        let a: Vec<_> = argv.iter().map(|a| a.to_string_lossy()).collect();
        self.log
            .lock()
            .unwrap()
            .push(format!("shell {} @{}", a.join("|"), cwd.display()));
        self.result.lock().unwrap().clone()
    }
    fn wait_key_after(&self, code: i32) {
        self.log.lock().unwrap().push(format!("wait_key {code}"));
    }
}

fn env() -> (TempDir, App, Arc<ShellFake>) {
    let (t, mut app) = fixture();
    fs::create_dir(t.path().join("한글 dir")).unwrap();
    fs::create_dir(t.path().join("adir/sub")).unwrap();
    let fake = Arc::new(ShellFake {
        log: Mutex::new(Vec::new()),
        result: Mutex::new(Ok(0)),
    });
    app.launcher = fake.clone();
    app.shell_path = OsString::from("/bin/zsh");
    app.home_dir = Some(app.panels[0].cwd.join("bdir"));
    (t, app, fake)
}

fn submit(app: &mut App, cmd: &str) {
    press(app, KeyCode::Char(':'));
    type_str(app, cmd);
    press(app, KeyCode::Enter);
}

fn log(f: &ShellFake) -> Vec<String> {
    f.log.lock().unwrap().clone()
}

fn run_logged(app: &mut App, f: &Arc<ShellFake>) {
    let f = Arc::clone(f);
    app.run_shell(move |run| {
        f.log.lock().unwrap().push("suspend".into());
        let r = run();
        f.log.lock().unwrap().push("resume".into());
        Ok(r)
    });
}

#[test]
fn colon_opens_and_esc_closes_without_side_effects() {
    let (_t, mut app, _f) = env();
    press(&mut app, KeyCode::Char(':'));
    assert!(app.cmdline.is_some());
    type_str(&mut app, "q");
    assert!(app.running, "keys are text while the line is open");
    assert_eq!(app.cmdline.as_ref().unwrap().value, "q");
    press(&mut app, KeyCode::Esc);
    assert!(app.cmdline.is_none() && !app.has_pending_shell());
    assert!(app.running);
}

#[test]
fn cd_relative_is_internal_and_async() {
    let (_t, mut app, f) = env();
    let root = app.panels[0].cwd.clone();
    submit(&mut app, "cd adir");
    assert!(app.cmdline.is_none() && !app.has_pending_shell());
    assert!(app.panels[0].loading.is_some());
    settle(&mut app);
    assert_eq!(app.panels[0].cwd, root.join("adir"));
    assert!(log(&f).is_empty());
}

#[test]
fn cd_dash_goes_back_and_dotdot_works() {
    let (_t, mut app, _f) = env();
    let root = app.panels[0].cwd.clone();
    submit(&mut app, "cd adir/sub");
    settle(&mut app);
    submit(&mut app, "cd ../..");
    settle(&mut app);
    assert_eq!(app.panels[0].cwd, root.as_path());
    submit(&mut app, "cd -");
    settle(&mut app);
    assert_eq!(app.panels[0].cwd, root.join("adir/sub"));
    submit(&mut app, "cd -");
    settle(&mut app);
    assert_eq!(app.panels[0].cwd, root.as_path(), "toggles");
}

#[test]
fn cd_dash_without_previous_reports() {
    let (_t, mut app, _f) = env();
    let root = app.panels[0].cwd.clone();
    submit(&mut app, "cd -");
    assert_eq!(app.status.as_deref(), Some("이전 디렉터리 없음"));
    assert_eq!(app.panels[0].cwd, root.as_path());
}

#[test]
fn cd_home_and_tilde_use_home_dir() {
    let (_t, mut app, _f) = env();
    let root = app.panels[0].cwd.clone();
    submit(&mut app, "cd");
    settle(&mut app);
    assert_eq!(app.panels[0].cwd, root.join("bdir"));
    submit(&mut app, "cd ~/../adir");
    settle(&mut app);
    assert_eq!(app.panels[0].cwd, root.join("adir"));
    app.home_dir = None;
    submit(&mut app, "cd");
    assert_eq!(app.status.as_deref(), Some("홈 디렉터리를 알 수 없음"));
}

#[test]
fn tilde_goes_to_the_home_folder_and_cd_dash_comes_back() {
    for preset in ["mdir", "vim"] {
        let (_t, mut app, _f) = env();
        app.settings.keymap = crate::keymap::Keymap::preset(preset).unwrap();
        let root = app.panels[0].cwd.clone();
        press(&mut app, KeyCode::Char('~'));
        settle(&mut app);
        assert_eq!(app.panels[0].cwd, root.join("bdir"), "{preset}");
        assert_eq!(app.panels[1].cwd, root, "{preset}: only this panel");
        submit(&mut app, "cd -");
        settle(&mut app);
        assert_eq!(app.panels[0].cwd, root, "{preset}");
        // Windows reports the Shift that typed it
        press_mods(&mut app, KeyCode::Char('~'), KeyModifiers::SHIFT);
        settle(&mut app);
        assert_eq!(app.panels[0].cwd, root.join("bdir"), "{preset}");
    }
}

#[test]
fn tilde_at_home_keeps_the_selection_and_the_cursor() {
    let (_t, mut app, _f) = env();
    let home = app.home_dir.clone().unwrap();
    fs::write(home.join("a.txt"), "a").unwrap();
    fs::write(home.join("b.txt"), "b").unwrap();
    press(&mut app, KeyCode::Char('~'));
    settle(&mut app);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Char(' '));
    let (cursor, selected) = (app.panels[0].cursor, app.panels[0].selected.clone());
    assert_eq!(selected.len(), 1);
    press(&mut app, KeyCode::Char('~'));
    settle(&mut app);
    assert_eq!(app.panels[0].cwd, home);
    assert_eq!(app.panels[0].cursor, cursor);
    assert_eq!(app.panels[0].selected, selected);
}

#[test]
fn tilde_without_a_known_home_says_so_and_stays() {
    let (_t, mut app, _f) = env();
    let root = app.panels[0].cwd.clone();
    app.home_dir = None;
    press(&mut app, KeyCode::Char('~'));
    settle(&mut app);
    assert_eq!(app.status.as_deref(), Some("홈 디렉터리를 알 수 없음"));
    assert_eq!(app.panels[0].cwd, root);
}

#[test]
fn tilde_is_a_letter_on_the_command_line_and_in_the_filter() {
    let (_t, mut app, _f) = env();
    let root = app.panels[0].cwd.clone();
    press(&mut app, KeyCode::Char(':'));
    press(&mut app, KeyCode::Char('~'));
    assert!(app.cmdline.is_some());
    press(&mut app, KeyCode::Esc);
    press_mods(&mut app, KeyCode::Char('f'), KeyModifiers::CONTROL);
    press(&mut app, KeyCode::Char('~'));
    settle(&mut app);
    assert_eq!(app.filter_input.as_ref().unwrap().value, "~");
    assert_eq!(app.panels[0].cwd, root);
}

#[test]
fn cd_quoted_korean_name_with_space() {
    let (_t, mut app, _f) = env();
    let root = app.panels[0].cwd.clone();
    submit(&mut app, "cd \"한글 dir\"");
    settle(&mut app);
    assert_eq!(app.panels[0].cwd, root.join("한글 dir"));
}

#[test]
fn cd_to_missing_dir_shows_error_and_stays() {
    let (_t, mut app, _f) = env();
    let root = app.panels[0].cwd.clone();
    submit(&mut app, "cd nope");
    settle(&mut app);
    assert_eq!(app.panels[0].cwd, root.as_path());
    assert!(app.status.is_some(), "error surfaced");
}

#[test]
fn cd_acts_on_the_active_panel_only() {
    let (_t, mut app, _f) = env();
    let root = app.panels[0].cwd.clone();
    press(&mut app, KeyCode::Tab);
    submit(&mut app, "cd adir");
    settle(&mut app);
    assert_eq!(app.panels[1].cwd, root.join("adir"));
    assert_eq!(app.panels[0].cwd, root.as_path());
}

#[cfg(unix)]
#[test]
fn other_commands_suspend_run_in_the_shell_and_reload() {
    let (_t, mut app, f) = env();
    let root = app.panels[0].cwd.clone();
    submit(&mut app, "ls -la && echo 한글");
    assert!(app.has_pending_shell());
    assert!(log(&f).is_empty(), "nothing runs before the suspend");
    run_logged(&mut app, &f);
    let cwd = root.display();
    assert_eq!(
        log(&f),
        [
            "suspend".to_string(),
            format!("shell /bin/zsh|-c|ls -la && echo 한글 @{cwd}"),
            "wait_key 0".to_string(),
            "resume".to_string(),
        ]
    );
    assert!(!app.has_pending_shell());
    assert!(app.panels.iter().all(|p| p.loading.is_some()), "reloaded");
    assert_eq!(
        app.status.as_deref(),
        Some("종료 코드 0: ls -la && echo 한글")
    );
}

#[cfg(unix)]
#[test]
fn exit_code_and_launch_failure_show_in_status() {
    let (_t, mut app, f) = env();
    *f.result.lock().unwrap() = Ok(3);
    submit(&mut app, "false");
    run_logged(&mut app, &f);
    assert_eq!(app.status.as_deref(), Some("종료 코드 3: false"));
    *f.result.lock().unwrap() = Err("no such shell".into());
    submit(&mut app, "x");
    run_logged(&mut app, &f);
    assert_eq!(app.status.as_deref(), Some("오류: x: no such shell"));
    assert!(!log(&f).iter().any(|l| l == "wait_key -1"));
}

#[cfg(unix)]
#[test]
fn command_runs_in_the_active_panels_cwd() {
    let (_t, mut app, f) = env();
    let root = app.panels[0].cwd.clone();
    press(&mut app, KeyCode::Tab);
    submit(&mut app, "cd adir");
    settle(&mut app);
    submit(&mut app, "pwd");
    run_logged(&mut app, &f);
    let want = format!("shell /bin/zsh|-c|pwd @{}", root.join("adir").display());
    assert!(log(&f).contains(&want), "{:?}", log(&f));
}

#[test]
fn a_powershell_command_line_runs_with_dash_command() {
    let (_t, mut app, f) = env();
    app.shell_path = OsString::from("pwsh");
    submit(&mut app, "Get-ChildItem");
    assert!(app.has_pending_shell());
    run_logged(&mut app, &f);
    let got = log(&f);
    assert!(
        got.iter()
            .any(|l| l.starts_with("shell pwsh|-NoProfile|-Command|Get-ChildItem @")),
        "{got:?}"
    );
}

#[test]
fn history_up_down_dedup() {
    let (_t, mut app, _f) = env();
    submit(&mut app, "cd adir");
    settle(&mut app);
    submit(&mut app, "cd adir");
    settle(&mut app);
    submit(&mut app, "cd -");
    settle(&mut app);
    press(&mut app, KeyCode::Char(':'));
    press(&mut app, KeyCode::Up);
    assert_eq!(app.cmdline.as_ref().unwrap().value, "cd -");
    press(&mut app, KeyCode::Up);
    assert_eq!(app.cmdline.as_ref().unwrap().value, "cd adir");
    press(&mut app, KeyCode::Up);
    assert_eq!(app.cmdline.as_ref().unwrap().value, "cd adir");
    press(&mut app, KeyCode::Down);
    assert_eq!(app.cmdline.as_ref().unwrap().value, "cd -");
}

#[test]
fn blank_line_just_closes() {
    let (_t, mut app, _f) = env();
    submit(&mut app, "   ");
    assert!(app.cmdline.is_none() && !app.has_pending_shell());
    assert!(app.panels[0].loading.is_none());
}

#[test]
fn dev_mode_shows_the_line_in_the_command_row() {
    let (_t, mut app, _f) = env();
    app.set_mode(Mode::Dev);
    press(&mut app, KeyCode::Char(':'));
    type_str(&mut app, "ls 한");
    let rows = draw_app(&mut app, 100, 30);
    assert!(rows[27].starts_with("> ls 한"), "{:?}", rows[27]);
    let mut t = Terminal::new(TestBackend::new(100, 30)).unwrap();
    t.draw(|f| app.draw(f)).unwrap();
    let pos = t.get_cursor_position().unwrap();
    assert_eq!((pos.x, pos.y), (2 + 3 + 2, 27), "wide char counts 2 cells");
}

#[test]
fn classic_mode_shows_the_line_on_the_status_row() {
    let (_t, mut app, _f) = env();
    press(&mut app, KeyCode::Char(':'));
    type_str(&mut app, "ls");
    let rows = draw_app(&mut app, 100, 30);
    assert!(rows[28].trim_start().starts_with(": ls"), "{:?}", rows[28]);
}

#[test]
fn quit_keys_decide_whether_the_cwd_is_written() {
    for (code, mods, cd) in [
        (KeyCode::F(10), KeyModifiers::NONE, true),
        (KeyCode::Char('q'), KeyModifiers::NONE, true),
        (KeyCode::F(10), KeyModifiers::SHIFT, false),
        (KeyCode::Char('x'), KeyModifiers::CONTROL, false),
    ] {
        let (_t, mut app, _f) = env();
        press_mods(&mut app, code, mods);
        assert!(app.running, "{code:?}: asks first");
        press(&mut app, KeyCode::Enter);
        assert!(!app.running, "{code:?}");
        assert_eq!(app.cd_on_exit, cd, "{code:?} {mods:?}");
    }
}

#[test]
fn quit_from_the_trash_view_keeps_the_same_rules() {
    let (_t, mut app, _f) = env();
    app.trash_views[0] = Some(TrashView::new(app.panels[0].cwd.clone()));
    press_mods(&mut app, KeyCode::F(10), KeyModifiers::SHIFT);
    assert!(app.running, "asks first");
    press(&mut app, KeyCode::Enter);
    assert!(!app.running && !app.cd_on_exit);
}
