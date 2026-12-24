use super::*;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{KeyCode, KeyModifiers};
use std::fs;
use tempfile::TempDir;

fn press(app: &mut App, code: KeyCode) {
    app.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
}

fn type_str(app: &mut App, s: &str) {
    for c in s.chars() {
        press(app, KeyCode::Char(c));
    }
}

/// `bin` is the only PATH folder; `work` is what both panels show.
struct Env {
    tmp: TempDir,
    app: App,
}

fn env() -> Env {
    let tmp = tempfile::tempdir().unwrap();
    let root = crate::platform::canonicalize(tmp.path()).unwrap();
    for d in [
        "bin",
        "work",
        "work/My Docs",
        "work/adir",
        "home",
        "home/inhome",
    ] {
        fs::create_dir_all(root.join(d)).unwrap();
    }
    for f in [
        "work/alpha.txt",
        "work/alps.txt",
        "work/beta",
        "work/.hidden",
        "work/-rf",
        "work/$x",
        "work/한글 파일",
        "work/My Docs/in.txt",
    ] {
        fs::write(root.join(f), "").unwrap();
    }
    for f in ["hdirtool", "hdirtwo", "solo"] {
        program(&root.join("bin").join(f));
    }
    // no program: not offered
    fs::write(root.join("bin/hdirdata"), "").unwrap();
    let mut app = App::new(root.join("work"), root.join("work"));
    app.shell_path = "/bin/sh".into();
    app.home_dir = Some(root.join("home"));
    app.complete.path_var = Some(root.join("bin").into_os_string());
    app.complete.path_wait = Duration::from_secs(60);
    Env { tmp, app }
}

fn program(path: &Path) {
    // (Windows goes by the extension)
    let path = if cfg!(windows) {
        path.with_extension("exe")
    } else {
        path.to_path_buf()
    };
    fs::write(&path, "").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }
}

fn line(app: &App) -> String {
    app.cmdline
        .as_ref()
        .map(|c| c.value.clone())
        .unwrap_or_default()
}

fn settle(app: &mut App) {
    let start = Instant::now();
    loop {
        app.tick();
        if !app.completion_waiting() {
            return;
        }
        assert!(start.elapsed() < Duration::from_secs(60), "completion");
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn tab(app: &mut App) {
    press(app, KeyCode::Tab);
    settle(app);
}

/// Open the line with `text` in it and press Tab.
fn complete(app: &mut App, text: &str) -> String {
    app.cmdline = None;
    press(app, KeyCode::Char(':'));
    type_str(app, text);
    tab(app);
    line(app)
}

fn screen(app: &mut App, w: u16, h: u16) -> Vec<String> {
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
        .collect()
}

fn shows(app: &mut App, text: &str) -> bool {
    screen(app, 80, 24).iter().any(|r| r.contains(text))
}

#[test]
fn one_file_is_put_in_with_a_blank() {
    let mut e = env();
    assert_eq!(complete(&mut e.app, "cat be"), "cat beta ");
    assert_eq!(e.app.cmdline.as_ref().unwrap().cursor, 9);
    assert!(!e.app.has_pending_shell());
}

#[test]
fn a_folder_gets_a_slash_and_no_blank() {
    let mut e = env();
    assert_eq!(complete(&mut e.app, "ls ad"), "ls adir/");
    assert_eq!(complete(&mut e.app, "cat My"), "cat 'My Docs/'");
    tab(&mut e.app);
    assert_eq!(line(&e.app), "cat 'My Docs/in.txt' ");
    assert_eq!(complete(&mut e.app, "cat \"My"), "cat \"My Docs/\"");
}

#[test]
fn odd_names_are_quoted() {
    let mut e = env();
    assert_eq!(complete(&mut e.app, "cat 한"), "cat '한글 파일' ");
    assert_eq!(complete(&mut e.app, "rm -- -"), "rm -- ./-rf ");
    assert_eq!(complete(&mut e.app, "cat \\$"), "cat '$x' ");
}

#[test]
fn hidden_names_only_after_a_dot_and_variables_get_nothing() {
    let mut e = env();
    assert_eq!(complete(&mut e.app, "cat .h"), "cat .hidden ");
    complete(&mut e.app, "cat ");
    assert!(!e.app.completion_names().iter().any(|n| n == ".hidden"));
    assert_eq!(complete(&mut e.app, "cat $HOME/in"), "cat $HOME/in");
    assert!(e.app.completion_names().is_empty());
}

#[test]
fn tilde_is_the_home_folder() {
    let mut e = env();
    assert_eq!(complete(&mut e.app, "ls ~"), "ls ~/");
    tab(&mut e.app);
    assert_eq!(line(&e.app), "ls ~/inhome/");
}

#[test]
fn cd_is_offered_folders_only() {
    let mut e = env();
    complete(&mut e.app, "cd ");
    assert_eq!(e.app.completion_names(), ["adir/", "My Docs/"]);
}

#[test]
fn several_show_a_list_that_tab_walks_and_esc_gives_back() {
    let mut e = env();
    assert_eq!(complete(&mut e.app, "cat al"), "cat alp");
    assert!(shows(&mut e.app, "alpha.txt") && shows(&mut e.app, "alps.txt"));
    tab(&mut e.app);
    assert_eq!(line(&e.app), "cat alpha.txt");
    tab(&mut e.app);
    assert_eq!(line(&e.app), "cat alps.txt");
    tab(&mut e.app);
    assert_eq!(line(&e.app), "cat alpha.txt");
    press(&mut e.app, KeyCode::BackTab);
    assert_eq!(line(&e.app), "cat alps.txt");
    e.app
        .handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::SHIFT));
    assert_eq!(line(&e.app), "cat alpha.txt");
    press(&mut e.app, KeyCode::Esc);
    assert_eq!(line(&e.app), "cat al");
    assert!(!shows(&mut e.app, "alps.txt"));
    press(&mut e.app, KeyCode::Esc);
    assert!(e.app.cmdline.is_none());
}

#[test]
fn enter_takes_the_choice_without_running_and_other_keys_go_on() {
    let mut e = env();
    e.app.mono = clock;
    complete(&mut e.app, "cat al");
    tab(&mut e.app);
    press(&mut e.app, KeyCode::Enter);
    assert_eq!(line(&e.app), "cat alpha.txt ");
    assert!(!e.app.has_pending_shell());
    assert!(!shows(&mut e.app, "alps.txt"));
    LATER.set(1000);
    press(&mut e.app, KeyCode::Enter);
    assert!(e.app.has_pending_shell());

    let mut e = env();
    complete(&mut e.app, "cat al");
    tab(&mut e.app);
    type_str(&mut e.app, ".bak");
    assert_eq!(line(&e.app), "cat alpha.txt.bak");
    assert!(!shows(&mut e.app, "alps.txt"));
}

#[test]
fn enter_before_a_choice_only_closes_the_list() {
    let mut e = env();
    complete(&mut e.app, "cat al");
    press(&mut e.app, KeyCode::Enter);
    assert_eq!(line(&e.app), "cat alp");
    assert!(!e.app.has_pending_shell());
}

#[test]
fn the_first_word_offers_programs_aliases_and_own_commands() {
    let mut e = env();
    e.app.aliases.add("hdiralias", "ls").unwrap();
    assert_eq!(complete(&mut e.app, "hdir"), "hdir");
    assert_eq!(
        e.app.completion_names(),
        ["hdiralias", "hdirtool", "hdirtwo"]
    );
    assert_eq!(complete(&mut e.app, "so"), "solo ");
    assert_eq!(complete(&mut e.app, "loc"), "local ");
    // after a pipe hdir reads no alias
    complete(&mut e.app, "ls | hdir");
    assert_eq!(e.app.completion_names(), ["hdirtool", "hdirtwo"]);
    // a path in the first word
    assert_eq!(complete(&mut e.app, "./be"), "./beta ");
}

#[test]
fn an_answer_for_a_changed_line_is_dropped() {
    let mut e = env();
    press(&mut e.app, KeyCode::Char(':'));
    type_str(&mut e.app, "cat be");
    press(&mut e.app, KeyCode::Tab);
    type_str(&mut e.app, "x");
    let start = Instant::now();
    while e.app.completion_busy() {
        assert!(start.elapsed() < Duration::from_secs(60));
        e.app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
    e.app.tick();
    assert_eq!(line(&e.app), "cat bex");
    assert!(!e.app.completion_waiting());
}

#[test]
fn a_server_panel_reads_paths_on_the_server_and_offers_no_commands() {
    use crate::testutil::{FakeCmd, session};
    let mut e = env();
    let fake = FakeCmd::new(|_| crate::session::CmdOutput {
        code: Some(0),
        stdout: b"d\t1\t0.0\t755\td\tsite\0f\t1\t0.0\t644\tf\tsize.log\0".to_vec(),
        stderr: Vec::new(),
    });
    e.app.panels[0].location = crate::vfs::Location::Remote(session(fake.clone()));
    e.app.panels[0].cwd = PathBuf::from("/srv/it's");
    assert_eq!(complete(&mut e.app, "so"), "so");
    assert!(e.app.completion_names().is_empty());
    assert!(shows(&mut e.app, "completed") || shows(&mut e.app, "완성"));
    assert!(fake.remote_cmds().is_empty(), "nothing asked");
    assert_eq!(complete(&mut e.app, "cat si"), "cat si");
    assert_eq!(e.app.completion_names(), ["site/", "size.log"]);
    assert_eq!(complete(&mut e.app, "cd si"), "cd site/");
    assert!(
        fake.remote_cmds()[0].contains("cd -- '/srv/it'\\''s'"),
        "{:?}",
        fake.remote_cmds()
    );
}

#[test]
fn the_list_fits_small_screens_and_counts_the_rest() {
    let mut e = env();
    let work = e.app.panels[0].cwd.clone();
    for i in 0..40 {
        fs::write(work.join(format!("긴이름{i:02}")), "").unwrap();
    }
    complete(&mut e.app, "cat 긴");
    for (w, h) in [(80, 24), (40, 15)] {
        let rows = screen(&mut e.app, w, h);
        let text = rows.join("\n");
        assert!(text.contains("긴이름00"), "{text}");
        assert!(text.contains("more") || text.contains("개"), "{text}");
        // the line stays readable under the list
        assert!(text.contains(": cat 긴이름"), "{text}");
    }
    for _ in 0..20 {
        tab(&mut e.app);
    }
    assert!(screen(&mut e.app, 40, 15).join("\n").contains("긴이름19"));
}

#[test]
fn control_characters_in_names_are_not_shown_raw() {
    if cfg!(windows) {
        return;
    }
    let mut e = env();
    e.app.shell_path = "/bin/bash".into();
    let work = e.app.panels[0].cwd.clone();
    fs::write(work.join("zz\u{1b}a"), "").unwrap();
    fs::write(work.join("zz\u{1b}b"), "").unwrap();
    complete(&mut e.app, "cat z");
    let text = screen(&mut e.app, 80, 24).join("\n");
    assert!(!text.contains('\u{1b}') && text.contains("zz?a"), "{text}");
}

/// Open the line with `marked` in it, the cursor at the mark, and press Tab.
fn complete_at(app: &mut App, marked: &str) -> (String, usize) {
    let cursor = marked.chars().position(|c| c == '\u{2038}').unwrap();
    app.cmdline = None;
    press(app, KeyCode::Char(':'));
    let line = marked.replace('\u{2038}', "");
    app.cmdline.as_mut().unwrap().set(line, cursor);
    tab(app);
    let c = app.cmdline.as_ref().unwrap();
    (c.value.clone(), c.cursor)
}

#[test]
fn the_cursor_inside_a_quoted_word_keeps_the_rest_whole() {
    let mut e = env();
    assert_eq!(
        complete_at(&mut e.app, "cat \"be\u{2038}cd\""),
        ("cat \"betacd\"".into(), 9)
    );
    assert_eq!(
        complete_at(&mut e.app, "cat \"al\u{2038}cd\""),
        ("cat \"alpcd\"".into(), 8)
    );
    tab(&mut e.app);
    assert_eq!(line(&e.app), "cat \"alpha.txtcd\"");
}

#[test]
fn a_shared_beginning_before_more_text_closes_its_quote() {
    let mut e = env();
    let work = e.app.panels[0].cwd.clone();
    fs::write(work.join("sp ace1"), "").unwrap();
    fs::write(work.join("sp ace2"), "").unwrap();
    assert_eq!(
        complete_at(&mut e.app, "cat sp\u{2038} ';x'").0,
        "cat 'sp ace' ';x'"
    );
}

#[test]
fn a_folder_that_does_not_answer_blocks_only_itself() {
    let mut e = env();
    let work = e.app.panels[0].cwd.clone();
    for i in 0..8 {
        e.app.completion_hang(PathBuf::from(format!("/hung{i}")));
    }
    assert_eq!(complete(&mut e.app, "cat be"), "cat beta ");
    e.app.completion_hang(work);
    assert_eq!(complete(&mut e.app, "cat be"), "cat be");
    assert!(shows(&mut e.app, "answer") || shows(&mut e.app, "응답"));
    // many at once are refused, but not for ever
    let mut e = env();
    e.app.mono = clock;
    for i in 0..32 {
        e.app.completion_hang(PathBuf::from(format!("/hung{i}")));
    }
    assert_eq!(complete(&mut e.app, "cat be"), "cat be");
    LATER.set(10_000);
    assert_eq!(complete(&mut e.app, "cat be"), "cat beta ");
    // and the threads have an end
    for i in 32..64 {
        e.app.completion_hang(PathBuf::from(format!("/hung{i}")));
    }
    LATER.set(20_000);
    assert_eq!(complete(&mut e.app, "cat be"), "cat be");
}

#[test]
fn a_path_folder_that_does_not_answer_makes_the_answer_partial() {
    let mut e = env();
    let hung = e.tmp.path().join("hung");
    let bin = e.app.complete.path_var.clone().unwrap();
    let both = std::env::join_paths([PathBuf::from(bin), hung.clone()]).unwrap();
    // the folder that answers has been read before
    complete(&mut e.app, "so");
    e.app.complete.path_var = Some(both);
    e.app.complete.hold_path_folder(hung);
    e.app.complete.path_wait = Duration::ZERO;
    assert_eq!(complete(&mut e.app, "hdirtoo"), "hdirtool");
    assert!(shows(&mut e.app, "PATH"));
    assert_eq!(complete(&mut e.app, "hdirt"), "hdirt");
    // no second wait for the same folder
    e.app.complete.path_wait = Duration::from_secs(3600);
    assert_eq!(complete(&mut e.app, "so"), "solo");
    assert!(!e.app.completion_waiting());
}

thread_local! {
    static LATER: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

fn clock() -> Instant {
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    *START.get_or_init(Instant::now) + Duration::from_millis(LATER.get())
}

#[test]
fn an_enter_right_after_taking_a_choice_does_not_run() {
    let mut e = env();
    e.app.mono = clock;
    complete(&mut e.app, "cat al");
    tab(&mut e.app);
    press(&mut e.app, KeyCode::Enter);
    for ms in [100, 250] {
        LATER.set(ms);
        press(&mut e.app, KeyCode::Enter);
        assert!(!e.app.has_pending_shell(), "{ms}");
        assert!(shows(&mut e.app, "Enter"), "told why");
    }
    // the time counts from the choice, not from the Enters swallowed since
    LATER.set(350);
    press(&mut e.app, KeyCode::Enter);
    assert!(e.app.has_pending_shell());
}

#[test]
fn a_screen_of_no_width_draws_no_list() {
    let mut e = env();
    complete(&mut e.app, "cat al");
    for (w, h) in [(0, 24), (1, 24), (2, 3), (80, 2)] {
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| e.app.draw_completion(f)).unwrap();
    }
}

#[test]
fn under_a_tool_window_tab_does_nothing() {
    let mut e = env();
    e.app.panel_action(Action::DiskUsage);
    assert!(e.app.tool_window().is_some());
    // the window lists the files itself once its scan ends
    let start = Instant::now();
    while e.app.du.as_ref().is_some_and(|d| d.running()) {
        assert!(start.elapsed() < Duration::from_secs(60), "scan");
        e.app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
    e.app.tick();
    e.app.cmdline = Some(CmdLine::with_text("cat al".into()));
    let before = screen(&mut e.app, 80, 24);
    tab(&mut e.app);
    assert_eq!(line(&e.app), "cat al");
    assert!(e.app.completion_names().is_empty());
    // no list is drawn over the window
    assert_eq!(screen(&mut e.app, 80, 24), before);
}

/// A cmdlet reads `\` as a separator everywhere: `a\b` would name `a/b`.
#[cfg(unix)]
#[test]
fn powershell_is_not_offered_a_name_with_a_backslash() {
    let mut e = env();
    let work = e.app.panels[0].cwd.clone();
    fs::write(work.join("back\\slash"), "").unwrap();
    e.app.shell_path = "pwsh".into();
    assert_eq!(complete(&mut e.app, "cat back"), "cat back");
    e.app.shell_path = "/bin/sh".into();
    assert_eq!(complete(&mut e.app, "cat back"), "cat 'back\\slash' ");
}

#[test]
fn powershell_leaves_the_cursor_inside_a_quoted_folder() {
    let mut e = env();
    e.app.shell_path = "pwsh".into();
    assert_eq!(complete(&mut e.app, "cat My"), "cat 'My Docs/'");
    assert_eq!(e.app.cmdline.as_ref().unwrap().cursor, 13);
    tab(&mut e.app);
    assert_eq!(line(&e.app), "cat 'My Docs/in.txt' ");
    // and typed names go on in it
    complete(&mut e.app, "cat My");
    type_str(&mut e.app, "in");
    assert_eq!(line(&e.app), "cat 'My Docs/in'");
    e.app.shell_path = "/bin/sh".into();
    complete(&mut e.app, "cat My");
    assert_eq!(e.app.cmdline.as_ref().unwrap().cursor, 14);
}
