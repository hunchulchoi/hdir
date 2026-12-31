//! Which failed work opens the box, from what was asked to the box. Temporary
//! folders, a fake trash, fake ssh and fake programs.

use super::*;
use crate::fail_box::Failure;
use crate::launcher::Launcher;
use std::sync::Mutex;

fn wait(app: &mut App) {
    let start = Instant::now();
    while app.job.is_some() || app.task.is_some() || app.pack.is_some() || app.perm.is_some() {
        app.tick();
        assert!(start.elapsed() < Duration::from_secs(30), "timeout");
        std::thread::sleep(Duration::from_millis(2));
    }
    app.tick();
}

fn failure(app: &App) -> Failure {
    app.fail_box
        .waiting()
        .next()
        .cloned()
        .unwrap_or_else(|| panic!("no box: {:?}", app.status))
}

fn none(app: &App) {
    assert!(
        app.fail_box.is_empty(),
        "{:?}",
        app.fail_box.waiting().next()
    );
}

fn text(app: &mut App) -> String {
    let mut term = Terminal::new(TestBackend::new(120, 30)).unwrap();
    term.draw(|f| app.draw(f)).unwrap();
    let buf = term.backend().buffer();
    (0..30)
        .map(|y| {
            (0..120)
                .map(|x| buf[(x, y)].symbol())
                .collect::<String>()
                .replace(' ', "")
                + "\n"
        })
        .collect()
}

#[cfg(unix)]
fn mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

/// Takes write permission away and gives it back, also when the test fails.
#[cfg(unix)]
struct Locked(PathBuf);

#[cfg(unix)]
impl Locked {
    fn new(path: PathBuf) -> Self {
        mode(&path, 0o555);
        Locked(path)
    }
}

#[cfg(unix)]
impl Drop for Locked {
    fn drop(&mut self) {
        mode(&self.0, 0o755);
    }
}

#[cfg(unix)]
fn is_root() -> bool {
    // SAFETY: no arguments, cannot fail
    unsafe { libc::geteuid() == 0 }
}

#[cfg(unix)]
#[test]
fn a_permanent_delete_stopped_inside_a_folder_names_the_item_in_it() {
    if is_root() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::create_dir_all(root.join("project/locked")).unwrap();
    fs::write(root.join("project/locked/g1"), "x").unwrap();
    let _locked = Locked::new(root.join("project/locked"));
    let mut app = App::new(root.to_path_buf(), root.to_path_buf());
    app.home_dir = Some(home.path().to_path_buf());
    // no question about sudo in place of the box
    app.sudo_gate.root = true;
    perm_delete::use_fake_time(&mut app);
    cursor_to(&mut app, "project");
    press_mods(&mut app, KeyCode::F(8), KeyModifiers::SHIFT);
    let start = Instant::now();
    while !app.perm_ready() {
        assert!(start.elapsed() < Duration::from_secs(30), "records");
        app.tick();
    }
    perm_delete::later(1000);
    press(&mut app, KeyCode::Left);
    perm_delete::later(1000);
    press(&mut app, KeyCode::Enter);
    wait(&mut app);
    let b = failure(&app);
    assert!(
        b.details.iter().all(|d| !d.contains("지워졌")),
        "said once, below the list: {b:?}"
    );
    assert!(b.note.is_some(), "{b:?}");
    let shown = text(&mut app);
    assert!(
        shown.contains("project/locked/g1:Permissiondenied"),
        "{shown}"
    );
    assert!(root.join("project/locked/g1").exists());
}

#[test]
fn a_failed_pack_opens_the_box() {
    let (_t, mut app) = fixture();
    cursor_to(&mut app, "f.txt");
    app.panel_action(Action::Pack);
    let Some((Dialog::Input { value, cursor, .. }, _)) = app.dialog.as_mut() else {
        panic!("no pack question");
    };
    *value = "no-such-folder/a.zip".into();
    *cursor = value.chars().count();
    press(&mut app, KeyCode::Enter);
    wait(&mut app);
    assert_eq!(failure(&app).title, "압축 실패");
}

#[cfg(unix)]
#[test]
fn a_failed_bulk_rename_opens_the_box() {
    if is_root() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path().join("d");
    fs::create_dir(&d).unwrap();
    fs::write(d.join("a b.txt"), "x").unwrap();
    fs::write(d.join("한.txt"), "x").unwrap();
    let mut app = App::new(d.clone(), d.clone());
    for n in ["a b.txt", "한.txt"] {
        cursor_to(&mut app, n);
        press(&mut app, KeyCode::Char(' '));
    }
    let _locked = Locked::new(d);
    app.panel_action(Action::MultiRename);
    app.rename.as_mut().expect("form").focus = 0;
    press_mods(&mut app, KeyCode::Char('u'), KeyModifiers::CONTROL);
    type_str(&mut app, "n[C].[E]");
    press(&mut app, KeyCode::Enter);
    wait(&mut app);
    assert_eq!(failure(&app).title, "이름 변경 실패");
}

#[test]
fn a_failed_undo_opens_the_box() {
    let (_t, mut app, _f) = fixture_trash();
    let root = app.panels[0].cwd.clone();
    cursor_to(&mut app, "g.txt");
    press(&mut app, KeyCode::F(8));
    press(&mut app, KeyCode::Char('y'));
    wait(&mut app);
    none(&app);
    fs::write(root.join("g.txt"), "new").unwrap();
    press_mods(&mut app, KeyCode::Char('z'), KeyModifiers::CONTROL);
    wait(&mut app);
    assert_eq!(failure(&app).title, "되돌리기 실패");
}

#[test]
fn a_failed_permanent_delete_in_the_trash_view_opens_the_box() {
    let (_t, mut app, fake) = fixture_trash();
    cursor_to(&mut app, "f.txt");
    press(&mut app, KeyCode::F(8));
    press(&mut app, KeyCode::Char('y'));
    wait(&mut app);
    app.panel_action(Action::TrashView);
    wait(&mut app);
    perm_delete::use_fake_time(&mut app);
    *fake.fail_list.lock().unwrap() = Some("trash is locked".into());
    press(&mut app, KeyCode::F(8));
    perm_delete::later(1000);
    press(&mut app, KeyCode::Left);
    perm_delete::later(1000);
    press(&mut app, KeyCode::Enter);
    wait(&mut app);
    let b = failure(&app);
    assert_eq!(b.title, "휴지통에서 영구 삭제 실패");
    assert!(b.details[0].contains("trash is locked"), "{b:?}");
}

#[test]
fn an_editor_that_could_not_be_started_opens_the_box_and_one_that_failed_does_not() {
    let (_t, mut app) = fixture();
    app.editor_vars = (None, Some("ed".into()));
    cursor_to(&mut app, "f.txt");
    for (error, boxed) in [
        ("편집기가 오류로 종료됨 (종료 코드 1)".to_string(), false),
        (crate::editor::not_started_msg("ed", "not found"), true),
    ] {
        app.editor_runner = Arc::new(move |_: &[OsString]| Err(error.clone()));
        press(&mut app, KeyCode::F(4));
        wait(&mut app);
        app.run_edit(|f| Ok(f()));
        assert_eq!(!app.fail_box.is_empty(), boxed);
    }
    assert_eq!(failure(&app).title, "편집기 실행 실패");
}

/// Answers every run and start with what it was made with.
struct Programs {
    run: Result<(), String>,
    spawn: Result<(), String>,
    exit: Option<i32>,
    ran: Mutex<usize>,
}

impl Launcher for Programs {
    fn run(&self, _: &[OsString], _: &Path) -> Result<(), String> {
        *self.ran.lock().unwrap() += 1;
        self.run.clone()
    }
    fn spawn_detached(&self, _: &[OsString], _: &Path) -> Result<(), String> {
        self.spawn.clone()
    }
    fn spawn_watched(
        &self,
        argv: &[OsString],
        cwd: &Path,
        on_exit: Box<dyn FnOnce(Option<i32>) + Send>,
    ) -> Result<(), String> {
        self.spawn_detached(argv, cwd)?;
        on_exit(self.exit);
        Ok(())
    }
    fn wait_key(&self) {}
}

fn programs(
    run: Result<(), String>,
    spawn: Result<(), String>,
    exit: Option<i32>,
) -> Arc<Programs> {
    Arc::new(Programs {
        run,
        spawn,
        exit,
        ran: Mutex::new(0),
    })
}

fn rule(mode: &str) -> crate::assoc::AssocRule {
    toml::from_str(&format!(
        "ext = [\"txt\"]\ncmd = \"cat {{}}\"\n{mode} = true\n"
    ))
    .unwrap()
}

/// Runs `result` as a program that has the terminal; was it boxed?
fn terminal_boxed(result: Result<(), String>) -> bool {
    let (_t, mut app) = fixture();
    let path = app.panels[0].cwd.join("f.txt");
    app.launcher = programs(result, Ok(()), None);
    app.run_rule(&rule("wait"), path);
    app.run_pending(|f| Ok(f()));
    !app.fail_box.is_empty()
}

/// Starts a program in the background; was it boxed?
fn background_boxed(spawn: Result<(), String>, exit: Option<i32>) -> bool {
    let (_t, mut app) = fixture();
    let path = app.panels[0].cwd.join("f.txt");
    app.launcher = programs(Ok(()), spawn, exit);
    app.run_rule(&rule("background"), path);
    let start = Instant::now();
    // the worker says it started (or why not) once it is done
    while app.status.is_none() {
        assert!(start.elapsed() < Duration::from_secs(30), "no word");
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
    app.tick();
    !app.fail_box.is_empty()
}

#[test]
fn a_program_in_the_terminal_that_could_not_be_started_opens_the_box() {
    assert!(!terminal_boxed(Ok(())));
    assert!(!terminal_boxed(Err("종료 코드 3".into())));
    assert!(!terminal_boxed(Err("신호로 종료됨".into())));
    assert!(terminal_boxed(Err("No such file or directory".into())));
}

#[cfg(unix)]
#[test]
fn a_shell_that_did_not_find_the_program_in_the_terminal_opens_the_box() {
    assert!(terminal_boxed(Err("종료 코드 127".into())));
}

#[cfg(windows)]
#[test]
fn exit_127_in_the_terminal_is_the_programs_own_on_windows() {
    assert!(!terminal_boxed(Err("종료 코드 127".into())));
}

#[test]
fn a_background_program_that_could_not_be_started_opens_the_box() {
    assert!(!background_boxed(Ok(()), Some(0)));
    assert!(!background_boxed(Ok(()), Some(1)));
    assert!(background_boxed(Err("No such file".into()), None));
}

#[cfg(unix)]
#[test]
fn a_shell_that_did_not_find_the_program_in_the_background_opens_the_box() {
    assert!(background_boxed(Ok(()), Some(127)));
}

#[cfg(windows)]
#[test]
fn exit_127_in_the_background_is_the_programs_own_on_windows() {
    assert!(!background_boxed(Ok(()), Some(127)));
}

#[test]
fn an_ide_that_could_not_be_started_opens_the_box() {
    let (_t, mut app) = fixture();
    app.settings.ide = Some("my-ide".into());
    app.launcher = programs(Ok(()), Err("No such file".into()), None);
    app.panel_action(Action::OpenIde);
    assert!(failure(&app).details[0].contains("No such file"));
}

/// A box pushed by hand, drawn and settled.
fn shown_box(app: &mut App, title: &str) {
    app.tell_failure(Failure::new(title, "요약", vec!["a '1': no".into()]));
}

#[test]
fn a_key_the_box_takes_does_not_cancel_a_pending_cd() {
    let (_t, mut app) = fixture();
    super::late_answers::hold_lookups(&mut app);
    press(&mut app, KeyCode::Char(':'));
    type_str(&mut app, "cd adir");
    press(&mut app, KeyCode::Enter);
    assert!(app.cd_waiting());
    perm_delete::use_fake_time(&mut app);
    shown_box(&mut app, "실패함");
    assert!(text(&mut app).contains("실패함"));
    press(&mut app, KeyCode::Down);
    perm_delete::later(1000);
    press(&mut app, KeyCode::Esc);
    assert!(app.fail_box.is_empty());
    assert!(app.cd_waiting(), "{:?}", app.status);
}

#[test]
fn the_box_shows_over_screens_that_only_list_and_waits_while_one_is_typed_in() {
    for action in [
        Action::JobList,
        Action::Aliases,
        Action::Tree,
        Action::DiskUsage,
    ] {
        let (_t, mut app) = fixture();
        app.panel_action(action);
        shown_box(&mut app, "실패함");
        assert!(text(&mut app).contains("실패함"), "{action:?}");
    }
    let (_t, mut app) = fixture();
    app.panel_action(Action::Tree);
    press(&mut app, KeyCode::Char('/'));
    assert!(app.tree.as_ref().unwrap().search_active());
    shown_box(&mut app, "실패함");
    assert!(!text(&mut app).contains("실패함"), "typing");

    let (_t, mut app) = fixture();
    app.panel_action(Action::Aliases);
    press(&mut app, KeyCode::Enter);
    assert!(app.alias_view.as_ref().unwrap().form.is_some());
    shown_box(&mut app, "실패함");
    assert!(!text(&mut app).contains("실패함"), "a form");
}

#[test]
fn quitting_prints_the_boxes_left_once() {
    let (_t, mut app) = fixture();
    let items: Vec<String> = (0..60).map(|i| format!("item {i}\x1b[2J")).collect();
    app.tell_failure(Failure::new("첫 실패", "요약 하나", items).note("일부만"));
    app.tell_failure(Failure::new("둘째 실패", "요약 둘", vec!["x\ny".into()]));
    let mut printed = Failure::new("업로드 실패", "a.txt", vec![]);
    printed.said_at_exit = true;
    app.tell_failure(printed);
    let mut out = Vec::new();
    app.quit_jobs(Duration::from_secs(1), &mut out);
    let out = String::from_utf8(out).unwrap();
    // two boxes of the three, each with one heading
    assert_eq!(out.matches("hdir: ").count(), 2, "{out}");
    for want in [
        "첫 실패: 요약 하나",
        "item 0",
        "일부만",
        "둘째 실패: 요약 둘",
        "  x\n  y",
    ] {
        assert_eq!(out.matches(want).count(), 1, "{want}: {out}");
    }
    assert!(!out.contains('\x1b') && !out.contains("item 59"), "{out}");
    assert!(
        !out.contains("업로드 실패"),
        "the upload report says it: {out}"
    );
    let mut again = Vec::new();
    app.quit_jobs(Duration::from_secs(1), &mut again);
    assert!(again.is_empty());
}

/// A remote delete still running when hdir quits, answered by `answer`.
fn quit_during_a_remote_delete(answer: Option<Result<(), String>>) -> (bool, String) {
    let (_t, mut app) = fixture();
    let (tx, rx) = mpsc::channel::<BgResult>();
    app.task = Some(BgTask {
        rx,
        kind: BgKind::RemoteDelete {
            stop: Default::default(),
            panel: 0,
            cwd: PathBuf::from("/srv"),
            paths: vec![PathBuf::from("/srv/a b"), PathBuf::from("/srv/한")],
        },
    });
    app.quit(Leaving::Cd);
    if let Some(a) = answer {
        tx.send(BgResult::RemoteDelete(a)).unwrap();
    }
    let mut out = Vec::new();
    let clean = app.quit_jobs(Duration::from_millis(60), &mut out);
    (clean, String::from_utf8(out).unwrap())
}

#[test]
fn a_remote_delete_that_ends_badly_while_quitting_is_told_once() {
    let (clean, said) = quit_during_a_remote_delete(Some(Err("rm: denied".into())));
    assert!(!clean);
    assert_eq!(said.matches("rm: denied").count(), 1, "{said}");
    assert!(said.contains("이미 지워졌을 수 있음"), "{said}");
    let (clean, said) = quit_during_a_remote_delete(None);
    assert!(!clean);
    assert!(said.contains("일부만 끝났을 수 있음"), "{said}");
    let (clean, said) = quit_during_a_remote_delete(Some(Ok(())));
    assert!(clean && said.is_empty(), "{said}");
}

#[test]
fn quitting_prints_the_items_of_a_permission_change_one_per_line() {
    let (_t, mut app) = fixture();
    let many: String = (0..40).map(|i| format!("\nf '{i}': no")).collect();
    app.spawn_perm("…".into(), "chmod".into(), move |_| {
        Err(format!("머리{many}"))
    });
    // quit only once the result is there (no "waiting" line comes first);
    // a tick would take it and open the box instead
    let pm = app.perm.as_mut().unwrap();
    let end = pm.rx.recv_timeout(Duration::from_secs(30)).unwrap();
    let (tx, rx) = mpsc::channel();
    tx.send(end).unwrap();
    pm.rx = rx;
    app.quit(Leaving::Cd);
    let mut out = Vec::new();
    assert!(!app.quit_jobs(Duration::from_secs(5), &mut out));
    let out = String::from_utf8(out).unwrap();
    assert!(
        out.starts_with("hdir: 머리\n  f '0': no\n  f '1': no\n"),
        "{out}"
    );
    assert!(!out.contains("f '39'") && out.contains("외 "), "{out}");
}

#[test]
fn a_paste_or_a_click_while_the_box_is_up_does_not_cancel_a_pending_cd() {
    let (_t, mut app) = fixture();
    super::late_answers::hold_lookups(&mut app);
    press(&mut app, KeyCode::Char(':'));
    type_str(&mut app, "cd adir");
    press(&mut app, KeyCode::Enter);
    shown_box(&mut app, "실패함");
    app.handle_event(Event::Paste("x".into()));
    app.handle_event(Event::Mouse(ratatui::crossterm::event::MouseEvent {
        kind: ratatui::crossterm::event::MouseEventKind::ScrollDown,
        column: 0,
        row: 0,
        modifiers: KeyModifiers::NONE,
    }));
    assert!(app.cd_waiting(), "{:?}", app.status);
}

#[cfg(unix)]
mod over_ssh {
    use super::super::ssh_panels::{
        connect_prod, edit_env, edit_with, env as ssh_env, env_with, out, run_master_ok, scp_hook,
        script, wait_remote, wait_uploads,
    };
    use super::*;
    use crate::session::CmdOutput;
    use crate::testutil::FakeCmd;

    #[test]
    fn a_failed_upload_opens_the_box() {
        let (_t, mut app, f) = edit_env();
        scp_hook(&f, "orig", out(0, ""));
        edit_with(&mut app, Some("edited"));
        app.uploader =
            Arc::new(|_: &RemoteSession, _: &Path, _: &Path, _: &[u8]| Err("no space left".into()));
        press(&mut app, KeyCode::F(4));
        wait(&mut app);
        app.run_edit(|f| Ok(f()));
        wait_uploads(&mut app);
        let b = failure(&app);
        assert_eq!(b.title, "업로드 실패");
        assert!(b.said_at_exit, "printed with the kept copy at exit");
        assert_eq!(b.server.as_deref(), Some("prod"));
        assert!(b.details.iter().any(|d| d == "no space left"), "{b:?}");
        let kept = b
            .details
            .iter()
            .find_map(|d| d.strip_prefix("편집한 복사본: "))
            .expect("names the copy");
        let _ = fs::remove_dir_all(Path::new(kept).parent().unwrap());
    }

    #[test]
    fn a_failed_download_names_the_server() {
        let (_t, mut app, f) = ssh_env();
        connect_prod(&mut app);
        script(&f, |a| (a[0] == "scp").then(|| out(1, "")));
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::F(5));
        press(&mut app, KeyCode::Enter);
        wait(&mut app);
        let b = failure(&app);
        assert_eq!(b.server.as_deref(), Some("prod"), "{b:?}");
    }

    #[test]
    fn a_failed_remote_delete_opens_the_box() {
        let (_t, mut app, f) = ssh_env();
        script(&f, |a| {
            crate::testutil::remote_cmd(a)
                .filter(|c| c.contains("rm -rf"))
                .map(|_| CmdOutput {
                    code: Some(1),
                    stdout: Vec::new(),
                    stderr: b"rm: Permission denied\n".to_vec(),
                })
        });
        connect_prod(&mut app);
        perm_delete::use_fake_time(&mut app);
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::F(8));
        perm_delete::later(1000);
        press(&mut app, KeyCode::Left);
        perm_delete::later(1000);
        press(&mut app, KeyCode::Enter);
        wait(&mut app);
        let b = failure(&app);
        assert_eq!(b.title, "원격 영구 삭제 실패");
        assert_eq!(b.server.as_deref(), Some("prod"));
        assert!(b.details[0].contains("Permission denied"), "{b:?}");
        assert!(b.note.is_some());
    }

    #[test]
    fn a_failed_login_opens_the_box_once_no_prompt_is_due() {
        let (_t, mut app, f) = env_with(false);
        f.auth_ok.store(false, std::sync::atomic::Ordering::SeqCst);
        connect_prod(&mut app);
        assert!(app.has_pending_master());
        app.tell_failure(Failure::new("먼저 실패", "x", vec![]));
        assert!(!text(&mut app).contains("먼저실패"), "a prompt is due");
        run_master_ok(&mut app);
        wait_remote(&mut app);
        app.dismiss_failures();
        connect_prod(&mut app);
        run_master_ok(&mut app);
        let b = failure(&app);
        assert_eq!(app.fail_box.waiting().count(), 1);
        assert_eq!(b.title, "서버 연결 실패");
        assert!(b.details[0].contains("255"), "{b:?}");
        assert!(text(&mut app).contains("서버연결실패"));
    }

    #[test]
    fn a_login_the_user_broke_off_opens_no_box() {
        let (_t, mut app, _f) = env_with(false);
        // ssh ended by a signal (Ctrl+C at the prompt): no exit code, no words
        app.cmd = FakeCmd::new(|_| CmdOutput::default());
        connect_prod(&mut app);
        assert!(app.has_pending_master());
        run_master_ok(&mut app);
        assert!(
            app.status.as_deref().unwrap().contains("취소"),
            "{:?}",
            app.status
        );
        none(&app);
    }
}
