//! Ctrl+G: go to a typed path, on a local panel.

use super::late_answers::{hold_lookups, run_held};
use super::*;
use crate::platform::same_dir;

const CTRL: KeyModifiers = KeyModifiers::CONTROL;

/// The usual folder (adir/inner.txt, bdir, f.txt, .h) plus a few odd names;
/// `home_dir` is `bdir`. The root is the canonical spelling.
fn env() -> (TempDir, App, PathBuf) {
    let (t, mut app) = fixture();
    let root = crate::platform::canonicalize(t.path()).unwrap();
    fs::write(root.join("adir/한글 'q' 파일.txt"), "x").unwrap();
    fs::write(root.join("bdir/in home.txt"), "x").unwrap();
    app.home_dir = Some(root.join("bdir"));
    app.panels[0].reload();
    (t, app, root)
}

fn settle(app: &mut App) {
    let start = Instant::now();
    loop {
        app.tick();
        if app.panels.iter().all(|p| p.loading.is_none()) && app.task.is_none() {
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(30), "load timed out");
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Ctrl+G, the text, Enter.
fn go(app: &mut App, text: &str) {
    press_mods(app, KeyCode::Char('g'), CTRL);
    type_str(app, text);
    press(app, KeyCode::Enter);
    settle(app);
}

fn at(app: &App, dir: &Path) -> bool {
    same_dir(&app.panels[0].cwd, dir)
}

fn on(app: &App) -> String {
    app.panels[0]
        .current()
        .map(|e| e.name.clone())
        .unwrap_or_default()
}

#[test]
fn ctrl_g_opens_an_empty_input_and_esc_leaves_everything_as_it_was() {
    for preset in ["mdir", "vim"] {
        let (_t, mut app, root) = env();
        app.settings.keymap = crate::keymap::Keymap::preset(preset).unwrap();
        let before = app.panels[0].cwd.clone();
        press_mods(&mut app, KeyCode::Char('g'), CTRL);
        match &app.dialog {
            Some((Dialog::Input { title, value, .. }, PendingAction::GoToPath)) => {
                assert!(title.contains("경로"), "{title}");
                assert_eq!(value, "", "{preset}");
            }
            other => panic!("{preset}: {:?}", other.as_ref().map(|d| &d.1)),
        }
        type_str(&mut app, "adir");
        press(&mut app, KeyCode::Esc);
        settle(&mut app);
        assert!(app.dialog.is_none());
        assert_eq!(app.panels[0].cwd, before);
        assert!(at(&app, &root));
    }
}

#[test]
fn an_empty_or_blank_path_goes_nowhere() {
    let (_t, mut app, root) = env();
    go(&mut app, "");
    assert!(app.dialog.is_some(), "an empty Enter is ignored");
    press(&mut app, KeyCode::Esc);
    go(&mut app, "   ");
    assert!(at(&app, &root));
    assert!(app.status.is_some(), "{:?}", app.status);
}

#[test]
fn a_folder_path_goes_there_and_cd_dash_comes_back() {
    let (_t, mut app, root) = env();
    let other = app.panels[1].cwd.clone();
    go(&mut app, &root.join("adir").to_string_lossy());
    assert!(at(&app, &root.join("adir")));
    assert_eq!(app.panels[1].cwd, other, "only the active panel");
    assert!(
        app.prev_dirs[0]
            .as_deref()
            .is_some_and(|p| same_dir(p, &root))
    );
    assert!(app.status.is_none(), "{:?}", app.status);
}

#[test]
fn a_file_path_goes_to_its_folder_with_the_cursor_on_it() {
    let (_t, mut app, root) = env();
    go(&mut app, &root.join("adir/inner.txt").to_string_lossy());
    assert!(at(&app, &root.join("adir")));
    assert_eq!(on(&app), "inner.txt");
    assert!(app.status.is_none(), "{:?}", app.status);
    // from where it is: the cursor moves to another file of the same folder
    go(
        &mut app,
        &root.join("adir/한글 'q' 파일.txt").to_string_lossy(),
    );
    assert!(at(&app, &root.join("adir")));
    assert_eq!(on(&app), "한글 'q' 파일.txt");
}

#[test]
fn relative_and_tilde_paths_are_taken_from_the_cwd_and_the_home_folder() {
    let (_t, mut app, root) = env();
    go(&mut app, "adir/inner.txt");
    assert!(at(&app, &root.join("adir")));
    assert_eq!(on(&app), "inner.txt");
    go(&mut app, "../bdir");
    assert!(at(&app, &root.join("bdir")));
    go(&mut app, "~");
    assert!(at(&app, &root.join("bdir")));
    go(&mut app, "~/in home.txt");
    assert!(at(&app, &root.join("bdir")));
    assert_eq!(on(&app), "in home.txt");
    go(
        &mut app,
        &format!(
            "~{}..{}adir",
            std::path::MAIN_SEPARATOR,
            std::path::MAIN_SEPARATOR
        ),
    );
    assert!(at(&app, &root.join("adir")));
}

#[test]
fn tilde_without_a_known_home_says_so_and_stays() {
    let (_t, mut app, root) = env();
    app.home_dir = None;
    go(&mut app, "~/x");
    assert_eq!(app.status.as_deref(), Some("홈 디렉터리를 알 수 없음"));
    assert!(at(&app, &root));
}

#[test]
fn quotes_and_trailing_blanks_around_the_path_are_dropped() {
    let (_t, mut app, root) = env();
    for text in [
        format!("'{}' ", root.join("adir/inner.txt").display()),
        format!("\"{}\"  ", root.join("adir/inner.txt").display()),
        format!("  {}", root.join("adir/inner.txt").display()),
    ] {
        go(&mut app, "~");
        assert!(at(&app, &root.join("bdir")), "{text}");
        go(&mut app, &text);
        assert!(at(&app, &root.join("adir")), "{text}");
    }
    go(&mut app, &format!("\"{}\"", root.join("bdir").display()));
    assert!(at(&app, &root.join("bdir")));
}

#[cfg(unix)]
#[test]
fn a_file_url_and_a_terminal_drop_are_understood() {
    let (_t, mut app, root) = env();
    go(
        &mut app,
        &format!("file://{}/adir/inner.txt", root.display()),
    );
    assert!(at(&app, &root.join("adir")));
    assert_eq!(on(&app), "inner.txt");
    go(&mut app, "~");
    go(
        &mut app,
        &format!(
            "file://{}/adir/%ED%95%9C%EA%B8%80%20'q'%20%ED%8C%8C%EC%9D%BC.txt",
            root.display()
        ),
    );
    assert!(at(&app, &root.join("adir")));
    assert_eq!(on(&app), "한글 'q' 파일.txt");
    go(&mut app, "~");
    let dropped = format!("{}/adir/한글\\ \\'q\\'\\ 파일.txt ", root.display());
    go(&mut app, &dropped);
    assert!(at(&app, &root.join("adir")));
    assert_eq!(on(&app), "한글 'q' 파일.txt");
}

#[test]
fn a_hidden_file_is_shown_and_selected_with_a_note() {
    let (_t, mut app, root) = env();
    go(&mut app, "adir");
    assert!(!app.panels[0].show_hidden);
    go(&mut app, &root.join(".h").to_string_lossy());
    assert!(at(&app, &root));
    assert!(app.panels[0].show_hidden, "turned on for the panel");
    assert_eq!(on(&app), ".h");
    let note = app.status.clone().unwrap_or_default();
    assert!(note.contains(".h"), "{note}");
    // with hidden files already shown there is nothing to say
    go(&mut app, "adir");
    go(&mut app, &root.join(".h").to_string_lossy());
    assert_eq!(on(&app), ".h");
    assert!(app.status.is_none(), "{:?}", app.status);
    assert!(app.panels[0].show_hidden);
    assert!(!app.panels[1].show_hidden, "the other panel keeps its own");
}

#[test]
fn a_missing_name_goes_to_its_folder_and_says_so() {
    let (_t, mut app, root) = env();
    go(&mut app, "adir/nope.txt");
    assert!(at(&app, &root.join("adir")));
    let note = app.status.clone().unwrap_or_default();
    assert!(note.contains("없음") && note.contains("nope.txt"), "{note}");
}

#[test]
fn a_missing_folder_is_an_error_and_nothing_moves() {
    let (_t, mut app, root) = env();
    go(&mut app, "adir");
    go(&mut app, "no/such/file.txt");
    assert!(at(&app, &root.join("adir")));
    assert!(app.status.is_some());
    assert!(app.dialog.is_none());
    go(&mut app, "f.txt/inside");
    assert!(at(&app, &root.join("adir")), "a file is no folder");
    assert!(app.status.is_some());
}

#[cfg(unix)]
#[test]
fn a_link_to_a_file_is_the_cursor_entry_and_a_link_to_a_folder_is_entered() {
    let (_t, mut app, root) = env();
    std::os::unix::fs::symlink(root.join("adir/inner.txt"), root.join("bdir/link.txt")).unwrap();
    std::os::unix::fs::symlink(root.join("adir"), root.join("bdir/dirlink")).unwrap();
    std::os::unix::fs::symlink(root.join("gone"), root.join("bdir/dangling")).unwrap();
    go(&mut app, &root.join("bdir/link.txt").to_string_lossy());
    assert!(at(&app, &root.join("bdir")));
    assert_eq!(on(&app), "link.txt");
    go(&mut app, &root.join("bdir/dirlink").to_string_lossy());
    assert!(at(&app, &root.join("adir")));
    go(&mut app, &root.join("bdir/dangling").to_string_lossy());
    assert!(at(&app, &root.join("bdir")));
    assert_eq!(on(&app), "dangling");
}

#[test]
fn it_acts_on_the_active_panel_only() {
    let (_t, mut app, root) = env();
    app.active = 1;
    go(&mut app, &root.join("adir/inner.txt").to_string_lossy());
    assert!(same_dir(&app.panels[1].cwd, &root.join("adir")));
    assert!(!same_dir(&app.panels[0].cwd, &root.join("adir")));
    assert_eq!(app.active, 1);
}

fn submit(app: &mut App, cmd: &str) {
    press(app, KeyCode::Char(':'));
    type_str(app, cmd);
    press(app, KeyCode::Enter);
    settle(app);
}

#[test]
fn cd_to_a_file_goes_to_its_folder_with_the_cursor_on_it() {
    let (_t, mut app, root) = env();
    submit(&mut app, "cd adir/inner.txt");
    assert!(at(&app, &root.join("adir")));
    assert_eq!(on(&app), "inner.txt");
    assert!(app.status.is_none(), "{:?}", app.status);
    submit(&mut app, "cd \"한글 'q' 파일.txt\"");
    assert_eq!(on(&app), "한글 'q' 파일.txt");
    assert!(!app.has_pending_shell(), "never the shell");
}

#[test]
fn cd_to_a_missing_name_is_still_an_error_and_stays() {
    let (_t, mut app, root) = env();
    submit(&mut app, "cd adir/nope.txt");
    assert!(at(&app, &root));
    assert!(app.status.is_some());
    submit(&mut app, "cd f.txt/inside");
    assert!(at(&app, &root));
    assert!(app.status.is_some());
}

#[test]
fn cd_to_a_hidden_file_shows_hidden_files_with_a_note() {
    let (_t, mut app, root) = env();
    submit(&mut app, "cd adir");
    submit(&mut app, &format!("cd {}", root.join(".h").display()));
    assert!(at(&app, &root));
    assert_eq!(on(&app), ".h");
    assert!(app.panels[0].show_hidden);
}

#[test]
fn the_lookup_runs_on_a_worker_and_the_load_follows() {
    let (_t, mut app, root) = env();
    hold_lookups(&mut app);
    press_mods(&mut app, KeyCode::Char('g'), CTRL);
    type_str(&mut app, &root.join("adir/inner.txt").to_string_lossy());
    press(&mut app, KeyCode::Enter);
    assert!(app.task.is_some(), "the disk is read off the UI thread");
    assert!(at(&app, &root), "nothing moved yet");
    run_held();
    settle(&mut app);
    assert!(at(&app, &root.join("adir")));
    assert_eq!(on(&app), "inner.txt");
}

#[test]
fn a_task_already_running_is_said_and_nothing_is_started() {
    let (_t, mut app, root) = env();
    let (tx, rx) = std::sync::mpsc::channel::<BgResult>();
    app.task = Some(BgTask {
        rx,
        kind: BgKind::OpenOsTrash,
    });
    go_no_wait(&mut app, "adir");
    assert!(app.status.is_some(), "{:?}", app.status);
    assert!(at(&app, &root));
    drop(tx);
}

fn go_no_wait(app: &mut App, text: &str) {
    press_mods(app, KeyCode::Char('g'), CTRL);
    type_str(app, text);
    press(app, KeyCode::Enter);
}

#[cfg(unix)]
#[test]
fn a_file_named_with_a_backslash_or_quotes_wins_over_the_cleaner_name() {
    let (_t, mut app, root) = env();
    for n in ["My\\ File", "'draft'"] {
        fs::write(root.join("adir").join(n), "x").unwrap();
    }
    fs::write(root.join("adir/My File"), "y").unwrap();
    fs::write(root.join("adir/draft"), "y").unwrap();
    for (typed, want) in [
        (format!("{}/adir/My\\ File", root.display()), "My\\ File"),
        (format!("{}/adir/'draft'", root.display()), "'draft'"),
    ] {
        go(&mut app, "~");
        go(&mut app, &typed);
        assert!(at(&app, &root.join("adir")), "{typed}");
        assert_eq!(on(&app), want, "{typed}");
    }
}

#[test]
fn the_cursor_goes_to_the_name_the_disk_has() {
    let (_t, mut app, root) = env();
    fs::write(root.join("adir/readme.md"), "x").unwrap();
    let blind = root.join("adir/README.MD").exists();
    go(&mut app, &root.join("adir/README.MD").to_string_lossy());
    assert!(at(&app, &root.join("adir")));
    if blind {
        assert_eq!(on(&app), "readme.md");
        assert!(app.status.is_none(), "{:?}", app.status);
    } else {
        // a disk that tells the cases apart: not there
        let note = app.status.clone().unwrap_or_default();
        assert!(note.contains("README.MD"), "{note}");
    }
}

#[cfg(unix)]
#[test]
fn hidden_files_are_not_left_on_when_the_folder_cannot_be_read() {
    use std::os::unix::fs::PermissionsExt;
    let (_t, mut app, root) = env();
    let dir = root.join("noread");
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join(".h"), "x").unwrap();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o100)).unwrap();
    if fs::read_dir(&dir).is_ok() {
        // (root reads it anyway)
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        return;
    }
    go(&mut app, &dir.join(".h").to_string_lossy());
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(!app.panels[0].show_hidden, "turned back off");
    assert!(app.status.is_some());
    assert!(at(&app, &root));
}

// ---- review: stale answers, `cd file` off the UI thread, the hidden flag ----

#[test]
fn an_answer_for_a_panel_that_moved_meanwhile_is_dropped() {
    let (_t, mut app, root) = env();
    hold_lookups(&mut app);
    press_mods(&mut app, KeyCode::Char('g'), CTRL);
    type_str(&mut app, &root.join("adir/inner.txt").to_string_lossy());
    press(&mut app, KeyCode::Enter);
    assert!(app.task.is_some());
    // the user went into bdir while the disk was read
    app.panels[0].cwd = root.join("bdir");
    run_held();
    settle(&mut app);
    assert_eq!(app.panels[0].cwd, root.join("bdir"), "not pulled back");
    let note = app.status.clone().unwrap_or_default();
    assert!(note.contains("취소"), "{note}");
}

#[test]
fn an_answer_is_dropped_while_the_user_is_on_the_way_to_another_folder() {
    let (_t, mut app, root) = env();
    hold_lookups(&mut app);
    press_mods(&mut app, KeyCode::Char('g'), CTRL);
    type_str(&mut app, &root.join("adir/inner.txt").to_string_lossy());
    press(&mut app, KeyCode::Enter);
    assert!(app.task.is_some());
    app.go_local_dir(0, root.join("bdir"));
    run_held();
    settle(&mut app);
    assert!(at(&app, &root.join("bdir")), "{:?}", app.panels[0].cwd);
}

#[test]
fn cd_to_a_file_looks_the_name_up_on_a_worker() {
    let (_t, mut app, root) = env();
    let (release, _) = hang_cd(&mut app);
    cd_no_wait(&mut app, "cd adir/inner.txt");
    assert!(app.cd_waiting(), "the folder is read off the UI thread");
    assert!(at(&app, &root), "nothing moved yet");
    answer_cd(&mut app, &release);
    assert!(at(&app, &root.join("adir")));
    assert_eq!(on(&app), "inner.txt");
}

fn hidden_in(dir: PathBuf) -> Landing {
    Landing::Entry {
        dir,
        name: OsString::from(".h"),
        hidden: true,
    }
}

use crate::goto::Landing;

#[test]
fn hidden_files_are_turned_back_off_when_the_folder_went_before_the_load() {
    // (no permissions involved: the folder is gone between lookup and load)
    let (_t, mut app, root) = env();
    let spot = app.spot(0);
    app.finish_local_goto(0, &spot, Ok(hidden_in(root.join("gone"))));
    assert!(app.panels[0].show_hidden, "on for the load");
    settle(&mut app);
    assert!(!app.panels[0].show_hidden, "turned back off");
    assert!(at(&app, &root));
}

#[test]
fn each_panel_keeps_its_own_hidden_note() {
    let (_t, mut app, root) = env();
    let spot = app.spot(0);
    app.finish_local_goto(0, &spot, Ok(hidden_in(root.join("gone0"))));
    let spot = app.spot(1);
    app.finish_local_goto(1, &spot, Ok(hidden_in(root.join("gone1"))));
    settle(&mut app);
    assert!(!app.panels[0].show_hidden, "the first panel's too");
    assert!(!app.panels[1].show_hidden);
}

#[test]
fn another_load_does_not_undo_the_hidden_files_of_a_goto_it_replaced() {
    let (_t, mut app, root) = env();
    let spot = app.spot(0);
    app.finish_local_goto(0, &spot, Ok(hidden_in(root.join("adir"))));
    // the user goes somewhere that fails before the goto's load lands
    app.go_local_dir(0, root.join("gone"));
    settle(&mut app);
    assert!(app.panels[0].show_hidden, "kept on: the safe side");
}

// ---- HDIR-279: `cd` waits only a moment for its look-up ----

/// Every `cd` look-up hangs until something is sent to the returned sender;
/// the counter is how many were started.
pub(super) fn hang_cd(app: &mut App) -> (std::sync::mpsc::Sender<()>, Arc<AtomicUsize>) {
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    let rx = std::sync::Mutex::new(rx);
    let calls = Arc::new(AtomicUsize::new(0));
    let n = Arc::clone(&calls);
    app.cd_wait = Duration::ZERO;
    app.cd_lookup = Arc::new(move |cwd, p| {
        n.fetch_add(1, Ordering::SeqCst);
        // (a failsafe: a `cd` that waits for this fails, it does not hang)
        let _ = rx.lock().unwrap().recv_timeout(Duration::from_secs(60));
        crate::cmdline::reach(cwd, p)
    });
    (tx, calls)
}

pub(super) fn cd_no_wait(app: &mut App, cmd: &str) {
    press(app, KeyCode::Char(':'));
    type_str(app, cmd);
    press(app, KeyCode::Enter);
}

/// The held look-up answers; wait until it was taken and the loads are done.
pub(super) fn answer_cd(app: &mut App, release: &std::sync::mpsc::Sender<()>) {
    release.send(()).unwrap();
    let start = Instant::now();
    while app.cd_waiting() {
        app.tick();
        assert!(start.elapsed() < Duration::from_secs(30), "no answer");
        std::thread::sleep(Duration::from_millis(2));
    }
    settle(app);
}

#[test]
fn a_cd_that_hangs_leaves_the_screen_free_and_is_applied_when_it_answers() {
    let (_t, mut app, root) = env();
    let (release, _) = hang_cd(&mut app);
    app.cd_wait = CD_WAIT;
    cd_no_wait(&mut app, "cd adir");
    assert!(app.cd_waiting(), "Enter came back before the answer");
    assert!(app.status.clone().unwrap_or_default().contains("이동 중"));
    assert!(at(&app, &root) && app.panels[0].loading.is_none());
    assert!(app.status.clone().unwrap_or_default().contains("아무 키나"));
    answer_cd(&mut app, &release);
    assert!(at(&app, &root.join("adir")), "{:?}", app.panels[0].cwd);
    assert!(app.status.is_none(), "{:?}", app.status);
    app.cd_wait = Duration::from_secs(60);
    app.cd_lookup = Arc::new(crate::cmdline::reach);
    submit(&mut app, "cd -");
    assert!(at(&app, &root));
}

#[test]
fn a_quick_cd_is_chosen_at_once() {
    let (_t, mut app, root) = env();
    cd_no_wait(&mut app, "cd adir");
    assert!(!app.cd_waiting() && app.task.is_none());
    let asked = app.panels[0].loading.as_ref().map(|r| r.dir.clone());
    assert!(
        same_dir(&asked.expect("the load has begun"), &root.join("adir")),
        "no tick was needed"
    );
}

#[test]
fn a_late_answer_keeps_what_cd_does_with_errors_files_and_hidden_files() {
    let (_t, mut app, root) = env();
    let (release, _) = hang_cd(&mut app);
    cd_no_wait(&mut app, "cd nope");
    answer_cd(&mut app, &release);
    assert!(at(&app, &root));
    let note = app.status.clone().unwrap_or_default();
    assert!(note.starts_with("nope: "), "{note}");

    cd_no_wait(&mut app, "cd \"adir/한글 'q' 파일.txt\"");
    answer_cd(&mut app, &release);
    assert!(at(&app, &root.join("adir")));
    assert_eq!(on(&app), "한글 'q' 파일.txt");

    cd_no_wait(&mut app, &format!("cd \"{}\"", root.join(".h").display()));
    answer_cd(&mut app, &release);
    assert!(at(&app, &root));
    assert_eq!(on(&app), ".h");
    assert!(app.panels[0].show_hidden);
}

#[test]
fn a_late_answer_goes_to_the_panel_that_asked() {
    let (_t, mut app, root) = env();
    let (release, _) = hang_cd(&mut app);
    cd_no_wait(&mut app, "cd adir/inner.txt");
    // (no input: the other panel going somewhere is not this one's business)
    app.active = 1;
    app.go_local_dir(1, root.join("bdir"));
    settle(&mut app);
    answer_cd(&mut app, &release);
    assert!(at(&app, &root.join("adir")), "{:?}", app.panels[0].cwd);
    assert_eq!(on(&app), "inner.txt");
    assert!(same_dir(&app.panels[1].cwd, &root.join("bdir")));
}

#[test]
fn a_late_answer_is_dropped_when_the_user_went_elsewhere() {
    let (_t, mut app, root) = env();
    let (release, _) = hang_cd(&mut app);
    cd_no_wait(&mut app, "cd adir");
    app.go_local_dir(0, root.join("bdir"));
    settle(&mut app);
    answer_cd(&mut app, &release);
    assert!(at(&app, &root.join("bdir")), "{:?}", app.panels[0].cwd);
    assert!(app.status.clone().unwrap_or_default().contains("취소"));
}

fn cancelled(app: &App) -> bool {
    app.status.as_deref() == Some("이동 취소")
}

/// A `cd adir` is waiting; `act` is one input; then the answer comes.
fn input_cancels(what: &str, act: impl FnOnce(&mut App), check: impl FnOnce(&mut App)) {
    let (_t, mut app, root) = env();
    let (release, _) = hang_cd(&mut app);
    cd_no_wait(&mut app, "cd adir");
    assert!(app.cd_waiting(), "{what}");
    act(&mut app);
    assert!(!app.cd_waiting(), "{what}: cancelled");
    check(&mut app);
    release.send(()).unwrap();
    ended(&mut app, 0);
    assert!(at(&app, &root), "{what}: {:?}", app.panels[0].cwd);
}

#[test]
fn any_key_cancels_a_waiting_cd_and_is_still_handled() {
    input_cancels(
        "Down",
        |a| press(a, KeyCode::Down),
        |a| assert!(a.panels[0].cursor == 1 && cancelled(a), "{:?}", a.status),
    );
    input_cancels(
        "a key held",
        |a| a.handle_key(key(KeyCode::Down, KeyEventKind::Repeat)),
        |a| assert!(a.panels[0].cursor == 1 && cancelled(a)),
    );
    input_cancels(
        "Tab and back",
        |a| {
            press(a, KeyCode::Tab);
            assert_eq!(a.active, 1);
            press(a, KeyCode::Tab);
        },
        |a| assert_eq!(a.active, 0),
    );
    input_cancels(
        "Esc",
        |a| press(a, KeyCode::Esc),
        |a| assert!(cancelled(a), "{:?}", a.status),
    );
    input_cancels(
        "a mark",
        |a| {
            press(a, KeyCode::Down);
            press(a, KeyCode::Char(' '));
        },
        |a| assert_eq!(a.panels[0].selected.len(), 1),
    );
    input_cancels(
        "a command line",
        |a| press(a, KeyCode::Char(':')),
        |a| assert!(a.cmdline.is_some()),
    );
    input_cancels(
        "F8",
        |a| {
            press(a, KeyCode::Down);
            press(a, KeyCode::F(8));
        },
        |a| assert!(a.dialog.is_some()),
    );
    input_cancels(
        ":local",
        |a| cd_no_wait(a, "local"),
        |a| assert!(!a.panels[0].location.is_remote()),
    );
}

#[test]
fn a_click_the_wheel_and_a_paste_cancel_too() {
    use ratatui::crossterm::event::{Event, MouseButton, MouseEvent, MouseEventKind};
    let mouse = |kind| {
        Event::Mouse(MouseEvent {
            kind,
            column: 3,
            row: 3,
            modifiers: KeyModifiers::NONE,
        })
    };
    for event in [
        mouse(MouseEventKind::Down(MouseButton::Left)),
        mouse(MouseEventKind::ScrollDown),
        mouse(MouseEventKind::ScrollUp),
        Event::Paste("x".into()),
    ] {
        let what = format!("{event:?}");
        input_cancels(
            &what,
            |a| {
                assert!(a.handle_event(event), "redrawn for the note");
            },
            |a| assert!(cancelled(a)),
        );
    }
}

#[test]
fn what_cannot_act_does_not_cancel() {
    use ratatui::crossterm::event::{Event, ModifierKeyCode, MouseEvent, MouseEventKind};
    let (_t, mut app, root) = env();
    let (release, _) = hang_cd(&mut app);
    cd_no_wait(&mut app, "cd adir");
    let shift = KeyCode::Modifier(ModifierKeyCode::LeftShift);
    for event in [
        Event::Key(key(KeyCode::Enter, KeyEventKind::Release)),
        Event::Key(key(shift, KeyEventKind::Press)),
        Event::Key(key(shift, KeyEventKind::Release)),
        Event::Mouse(MouseEvent {
            kind: MouseEventKind::Moved,
            column: 1,
            row: 1,
            modifiers: KeyModifiers::NONE,
        }),
        Event::Resize(80, 24),
        Event::FocusLost,
        Event::FocusGained,
    ] {
        app.handle_event(event.clone());
        assert!(app.cd_waiting(), "{event:?}");
    }
    answer_cd(&mut app, &release);
    assert!(at(&app, &root.join("adir")));
}

#[test]
fn an_answer_already_there_is_taken_before_the_key() {
    let (_t, mut app, root) = env();
    let (release, _) = hang_cd(&mut app);
    cd_no_wait(&mut app, "cd adir");
    release.send(()).unwrap();
    app.cd_await_answer();
    // (no tick in between)
    press(&mut app, KeyCode::Down);
    assert!(!app.cd_waiting() && !cancelled(&app), "{:?}", app.status);
    let asked = app.panels[0].loading.as_ref().map(|r| r.dir.clone());
    assert!(same_dir(&asked.expect("applied"), &root.join("adir")));
}

#[test]
fn quitting_does_not_wait_for_a_hanging_look_up() {
    let (_t, mut app, _root) = env();
    let (release, _) = hang_cd(&mut app);
    cd_no_wait(&mut app, "cd adir");
    press(&mut app, KeyCode::Char('q'));
    press(&mut app, KeyCode::Enter);
    assert!(!app.running);
    assert!(app.quit_jobs(Duration::from_secs(30), &mut Vec::new()));
    assert_eq!(app.cd_running(), 1, "still hanging");
    drop(release);
}

#[test]
fn switching_to_local_without_a_key_drops_a_waiting_cd() {
    let (_t, mut app, root) = env();
    let (release, _) = hang_cd(&mut app);
    cd_no_wait(&mut app, "cd adir");
    app.switch_local(0);
    assert!(!app.cd_waiting());
    release.send(()).unwrap();
    ended(&mut app, 0);
    assert!(at(&app, &root));
}

#[test]
fn a_cd_newer_than_a_folder_load_wins_however_long_it_takes() {
    for load_ends_first in [true, false] {
        let (_t, mut app, root) = env();
        let (release, _) = hang_cd(&mut app);
        // (begun, its result not taken yet)
        app.go_local_dir(0, root.join("adir"));
        cd_no_wait(&mut app, "cd bdir");
        assert!(app.cd_waiting());
        if load_ends_first {
            settle_loads(&mut app);
            assert!(at(&app, &root.join("adir")));
            answer_cd(&mut app, &release);
        } else {
            release.send(()).unwrap();
            app.cd_await_answer();
            app.tick_cd();
            settle_loads(&mut app);
        }
        assert!(
            at(&app, &root.join("bdir")),
            "{load_ends_first}: {:?} {:?}",
            app.panels[0].cwd,
            app.status
        );
    }
}

/// A Ctrl+G whose look-up is still running when `cd` is typed, with the answer
/// sent by the test.
fn older_goto(app: &mut App) -> std::sync::mpsc::Sender<()> {
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    let root = app.panels[0].cwd.clone();
    let wait = std::mem::replace(&mut app.cd_wait, Duration::ZERO);
    app.spawn_local_goto(move || {
        let _ = rx.recv_timeout(Duration::from_secs(60));
        Ok(Landing::Dir(root.join("bdir")))
    });
    app.cd_wait = wait;
    tx
}

#[test]
fn an_older_ctrl_g_answer_does_not_beat_a_newer_cd() {
    let (_t, mut app, root) = env();
    let goto = older_goto(&mut app);
    let (release, _) = hang_cd(&mut app);
    cd_no_wait(&mut app, "cd adir");
    goto.send(()).unwrap();
    settle(&mut app);
    assert!(at(&app, &root), "{:?}", app.panels[0].cwd);
    assert!(app.status.clone().unwrap_or_default().contains("아무 키나"));
    answer_cd(&mut app, &release);
    assert!(at(&app, &root.join("adir")), "{:?}", app.panels[0].cwd);
}

#[test]
fn a_thread_that_cannot_start_is_said() {
    let (_t, mut app, root) = env();
    app.cd_spawn = |_| Err(std::io::Error::other("no threads"));
    cd_no_wait(&mut app, "cd adir");
    assert!(
        app.status
            .clone()
            .unwrap_or_default()
            .contains("no threads")
    );
    assert!(!app.cd_waiting() && app.cd_running() == 0);
    assert!(at(&app, &root));
}

/// Like [`settle`], with a `cd` still waiting.
fn settle_loads(app: &mut App) {
    let start = Instant::now();
    while app.panels.iter().any(|p| p.loading.is_some()) {
        app.tick();
        assert!(start.elapsed() < Duration::from_secs(30), "load timed out");
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// The `cd` look-ups of the folders `d1`..`d5` (made here) hang until their
/// gate is sent `true` (`false`: the look-up panics); any other path answers.
type Gates = std::collections::HashMap<&'static str, std::sync::mpsc::Sender<bool>>;

fn hang_dead(app: &mut App, root: &Path) -> (Gates, Arc<AtomicUsize>) {
    let (mut gates, mut held) = (Gates::new(), std::collections::HashMap::new());
    for name in ["d1", "d2", "d3", "d4", "d5"] {
        fs::create_dir(root.join(name)).unwrap();
        let (tx, rx) = std::sync::mpsc::channel::<bool>();
        gates.insert(name, tx);
        held.insert(PathBuf::from(name), rx);
    }
    let held = std::sync::Mutex::new(held);
    let calls = Arc::new(AtomicUsize::new(0));
    let n = Arc::clone(&calls);
    app.cd_lookup = Arc::new(move |cwd, p| {
        n.fetch_add(1, Ordering::SeqCst);
        let gate = held.lock().unwrap().remove(p);
        if let Some(gate) = gate {
            // (a failsafe, as in `hang_cd`)
            let go = gate.recv_timeout(Duration::from_secs(60));
            assert!(go != Ok(false), "look-up blew up");
        }
        crate::cmdline::reach(cwd, p)
    });
    (gates, calls)
}

/// `cd` to a dead place: not waited for.
fn cd_dead(app: &mut App, name: &str) {
    app.cd_wait = Duration::ZERO;
    cd_no_wait(app, &format!("cd {name}"));
    app.cd_wait = Duration::from_secs(60);
}

/// All `n` look-ups asked for were made, and no more. A thread may begin
/// later than the test goes on.
fn looked_up(calls: &AtomicUsize, n: usize) {
    let start = Instant::now();
    while calls.load(Ordering::SeqCst) < n {
        assert!(start.elapsed() < Duration::from_secs(30), "not begun");
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(calls.load(Ordering::SeqCst), n);
}

/// Wait until only `left` look-ups are running, then take what came.
fn ended(app: &mut App, left: usize) {
    let start = Instant::now();
    while app.cd_running() > left {
        assert!(start.elapsed() < Duration::from_secs(30), "no end");
        std::thread::sleep(Duration::from_millis(2));
    }
    app.tick();
    // (a look-up frees its place before it sends the answer)
    while left == 0 && app.cd_waiting() {
        assert!(start.elapsed() < Duration::from_secs(30), "no answer");
        std::thread::sleep(Duration::from_millis(2));
        app.tick();
    }
    settle_loads(app);
}

#[test]
fn a_second_cd_goes_through_while_the_first_hangs_and_the_late_answer_does_nothing() {
    let (_t, mut app, root) = env();
    let (gates, calls) = hang_dead(&mut app, &root);
    cd_dead(&mut app, "d1");
    cd_no_wait(&mut app, "cd bdir");
    assert!(!app.cd_waiting(), "the first is no longer waited for");
    settle_loads(&mut app);
    assert!(at(&app, &root.join("bdir")), "{:?}", app.status);
    looked_up(&calls, 2);
    gates["d1"].send(true).unwrap();
    ended(&mut app, 0);
    assert!(at(&app, &root.join("bdir")), "{:?}", app.panels[0].cwd);
    assert!(app.status.is_none(), "without a word: {:?}", app.status);
}

#[test]
fn the_latest_of_two_hanging_cds_is_the_one_applied() {
    let (_t, mut app, root) = env();
    let (gates, _) = hang_dead(&mut app, &root);
    cd_dead(&mut app, "d1");
    cd_dead(&mut app, "d2");
    gates["d1"].send(true).unwrap();
    ended(&mut app, 1);
    assert!(at(&app, &root) && app.cd_waiting());
    assert!(app.status.clone().unwrap_or_default().contains("이동 중"));
    gates["d2"].send(true).unwrap();
    ended(&mut app, 0);
    assert!(at(&app, &root.join("d2")), "{:?}", app.panels[0].cwd);
}

#[test]
fn a_fifth_look_up_is_refused_until_one_ends() {
    let (_t, mut app, root) = env();
    let (gates, calls) = hang_dead(&mut app, &root);
    for name in ["d1", "d2", "d3", "d4"] {
        cd_dead(&mut app, name);
        assert!(app.cd_waiting(), "{name}");
    }
    cd_no_wait(&mut app, "cd bdir");
    let note = app.status.clone().unwrap_or_default();
    assert!(note.contains("응답하지 않음"), "{note}");
    assert_eq!(app.cd_running(), 4);
    assert!(at(&app, &root) && app.panels[0].loading.is_none());
    // another place was asked for: the fourth is not applied either
    gates["d4"].send(true).unwrap();
    ended(&mut app, 3);
    assert!(at(&app, &root), "{:?}", app.panels[0].cwd);
    looked_up(&calls, 4);
    // room again
    cd_no_wait(&mut app, "cd bdir");
    settle_loads(&mut app);
    assert!(at(&app, &root.join("bdir")), "{:?}", app.status);
}

#[test]
fn a_look_up_that_panics_frees_its_place() {
    let (_t, mut app, root) = env();
    let (gates, _) = hang_dead(&mut app, &root);
    for name in ["d1", "d2", "d3", "d4"] {
        cd_dead(&mut app, name);
    }
    gates["d1"].send(false).unwrap();
    ended(&mut app, 3);
    cd_no_wait(&mut app, "cd bdir");
    settle_loads(&mut app);
    assert!(at(&app, &root.join("bdir")), "{:?}", app.status);
}

#[test]
fn cd_works_while_a_file_task_runs() {
    let (_t, mut app, root) = env();
    let (tx, rx) = std::sync::mpsc::channel::<BgResult>();
    app.task = Some(BgTask {
        rx,
        kind: BgKind::OpenOsTrash,
    });
    cd_no_wait(&mut app, "cd adir");
    settle_loads(&mut app);
    assert!(at(&app, &root.join("adir")), "{:?}", app.status);
    drop(tx);
}

#[test]
fn a_look_up_that_dies_is_said_and_frees_the_slot() {
    let (_t, mut app, root) = env();
    app.cd_lookup = Arc::new(|_, _| panic!("look-up blew up"));
    cd_no_wait(&mut app, "cd adir");
    assert!(!app.cd_waiting());
    assert!(app.status.is_some());
    assert!(at(&app, &root));
}
