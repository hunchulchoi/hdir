//! HDIR-253: F4 on a file the person may not write offers `sudo -e`.

use super::*;
#[cfg(unix)]
use crate::launcher::Launcher;
#[cfg(unix)]
use std::sync::Mutex;

#[cfg(unix)]
struct Fake {
    log: Mutex<Vec<String>>,
    result: Mutex<Result<i32, String>>,
}

#[cfg(unix)]
impl Launcher for Fake {
    fn run(&self, _: &[OsString], _: &Path) -> Result<(), String> {
        unreachable!("sudoedit uses run_shell_env")
    }
    fn spawn_detached(&self, _: &[OsString], _: &Path) -> Result<(), String> {
        unreachable!("sudoedit owns the terminal")
    }
    fn wait_key(&self) {
        self.log.lock().unwrap().push("wait_key".into());
    }
    fn run_shell_env(
        &self,
        argv: &[OsString],
        _: &Path,
        env: &[(OsString, OsString)],
    ) -> Result<i32, String> {
        let a: Vec<_> = argv.iter().map(|a| a.to_string_lossy()).collect();
        let e: Vec<_> = env
            .iter()
            .map(|(k, v)| format!("{}={}", k.to_string_lossy(), v.to_string_lossy()))
            .collect();
        self.log
            .lock()
            .unwrap()
            .push(format!("run {} env {}", a.join("|"), e.join(",")));
        self.result.lock().unwrap().clone()
    }
    fn wait_key_after(&self, _: i32) {
        self.log.lock().unwrap().push("wait_key".into());
    }
}

#[cfg(unix)]
fn root() -> bool {
    // SAFETY: geteuid has no preconditions.
    unsafe { libc::geteuid() == 0 }
}

fn at(app: &mut App, name: &str) {
    app.panels[0].reload();
    let i = app.panels[0]
        .entries
        .iter()
        .position(|e| e.name == name)
        .unwrap();
    app.panels[0].cursor = i;
}

/// The cursor on `한글 f.txt` (read only) with a fake terminal.
#[cfg(unix)]
fn locked() -> Option<(TempDir, App, Arc<Fake>, PathBuf)> {
    use std::os::unix::fs::PermissionsExt;
    if root() {
        eprintln!("skipped: root");
        return None;
    }
    let (t, mut app) = fixture();
    let f = t.path().join("한글 f.txt");
    fs::write(&f, "x").unwrap();
    fs::set_permissions(&f, fs::Permissions::from_mode(0o444)).unwrap();
    // the panel holds the real path (a macOS temp folder is a link)
    let f = f.canonicalize().unwrap();
    app.editor_vars = (None, Some("vim -u NONE".into()));
    let fake = Arc::new(Fake {
        log: Mutex::new(Vec::new()),
        result: Mutex::new(Ok(0)),
    });
    app.launcher = fake.clone();
    at(&mut app, "한글 f.txt");
    Some((t, app, fake, f))
}

/// `y` moves to Yes; Enter right after is not yet a decision.
#[cfg(unix)]
fn yes(app: &mut App) {
    press(app, KeyCode::Char('y'));
    std::thread::sleep(Duration::from_millis(crate::dialog::SETTLE_MS + 50));
    press(app, KeyCode::Enter);
}

#[cfg(unix)]
fn run(app: &mut App) {
    app.run_monitor(|go| Ok(go()));
}

#[cfg(unix)]
#[test]
fn f4_on_a_read_only_file_asks_with_cancel_as_the_default() {
    let Some((_t, mut app, _f, p)) = locked() else {
        return;
    };
    press(&mut app, KeyCode::F(4));
    assert!(app.pending_edit.is_none(), "not opened read only");
    let (
        Dialog::Choice {
            message, selected, ..
        },
        PendingAction::SudoEdit { path, session },
    ) = app.dialog.as_ref().expect("a question")
    else {
        panic!("{:?}", app.dialog.as_ref().map(|d| &d.1));
    };
    assert_eq!(*selected, 1, "Cancel");
    assert!(message.join(" ").contains("한글 f.txt"), "{message:?}");
    assert_eq!((path, session.is_none()), (&p, true));
}

#[cfg(unix)]
#[test]
fn yes_queues_sudo_dash_e_on_the_terminal_with_the_users_editor() {
    let Some((_t, mut app, fake, p)) = locked() else {
        return;
    };
    press(&mut app, KeyCode::F(4));
    yes(&mut app);
    assert!(app.dialog.is_none());
    assert!(app.pending_edit.is_none(), "$EDITOR never runs as root");
    assert!(app.has_pending_monitor());
    run(&mut app);
    assert_eq!(
        fake.log.lock().unwrap().clone(),
        vec![format!(
            "run sudo|-e|--|{} env SUDO_EDITOR=vim -u NONE",
            p.display()
        )]
    );
    let st = app.status.clone().unwrap();
    assert!(
        st.contains("한글 f.txt") && !st.contains("종료 코드"),
        "{st}"
    );
}

#[cfg(unix)]
#[test]
fn a_failed_sudo_is_reported_and_waits_for_a_key() {
    let Some((_t, mut app, fake, _p)) = locked() else {
        return;
    };
    *fake.result.lock().unwrap() = Ok(1);
    press(&mut app, KeyCode::F(4));
    yes(&mut app);
    run(&mut app);
    assert!(app.status.as_deref().unwrap().contains("종료 코드 1"));
    assert_eq!(fake.log.lock().unwrap().last().unwrap(), "wait_key");
}

#[cfg(unix)]
#[test]
fn no_and_esc_do_nothing() {
    for cancel in [KeyCode::Enter, KeyCode::Esc, KeyCode::Char('n')] {
        let Some((_t, mut app, fake, _p)) = locked() else {
            return;
        };
        press(&mut app, KeyCode::F(4));
        press(&mut app, cancel);
        assert!(app.dialog.is_none());
        assert!(app.pending_edit.is_none() && !app.has_pending_monitor());
        assert!(fake.log.lock().unwrap().is_empty());
    }
}

#[cfg(unix)]
#[test]
fn the_target_is_fixed_when_the_question_opens() {
    let Some((_t, mut app, fake, p)) = locked() else {
        return;
    };
    press(&mut app, KeyCode::F(4));
    at(&mut app, "f.txt");
    yes(&mut app);
    run(&mut app);
    let log = fake.log.lock().unwrap().clone();
    assert!(log[0].contains(&p.display().to_string()), "{log:?}");
}

#[cfg(unix)]
#[test]
fn f4_on_a_writable_file_is_unchanged() {
    let (_t, mut app) = fixture();
    app.editor_vars = (None, Some("vim".into()));
    at(&mut app, "f.txt");
    press(&mut app, KeyCode::F(4));
    assert!(app.dialog.is_none());
    assert!(app.pending_edit.is_some() && !app.has_pending_monitor());
}

#[cfg(windows)]
#[test]
fn windows_opens_the_editor_for_a_read_only_file_with_a_hint() {
    let (t, mut app) = fixture();
    app.editor_vars = (None, Some("notepad".into()));
    let f = t.path().join("f.txt");
    let original = fs::metadata(&f).unwrap().permissions();
    let mut perm = original.clone();
    perm.set_readonly(true);
    fs::set_permissions(&f, perm).unwrap();
    at(&mut app, "f.txt");
    press(&mut app, KeyCode::F(4));
    assert!(app.dialog.is_none());
    assert!(app.pending_edit.is_some(), "opens as before");
    assert!(app.status.as_deref().unwrap().contains("읽기 전용"));
    // put the original permissions back (never `set_readonly(false)`)
    fs::set_permissions(&f, original).unwrap();
}

#[cfg(unix)]
#[test]
fn a_denied_symlink_opens_the_editor_with_a_hint() {
    let Some((t, mut app, _f, p)) = locked() else {
        return;
    };
    let l = t.path().join("link.txt");
    std::os::unix::fs::symlink(&p, &l).unwrap();
    at(&mut app, "link.txt");
    press(&mut app, KeyCode::F(4));
    assert!(app.dialog.is_none(), "sudo refuses a link");
    assert!(app.pending_edit.is_some());
    assert!(app.status.as_deref().unwrap().contains("링크"));
}

#[cfg(unix)]
#[test]
fn the_question_draws_with_the_name_and_both_answers() {
    let Some((_t, mut app, _f, _p)) = locked() else {
        return;
    };
    press(&mut app, KeyCode::F(4));
    let text = draw_text(&mut app, 100, 30);
    assert!(text.contains("sudoedit"), "{text}");
    assert!(text.contains("한글 f.txt"), "{text}");
}
