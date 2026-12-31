//! HDIR-419: work that takes the terminal, in the window's own box. The
//! programs are stand-ins that only note what they are given, but for the
//! last tests, which run `/bin/sh` or cmd.exe in a temporary folder.

use super::super::work::Work;
use super::job_window::fake_mono;
use super::shell_tests::{FILES, Fake, Seen, until};
use super::*;
use crate::shellpane::pty::Pty;
use ratatui::crossterm::event::MouseButton;
use std::sync::atomic::{AtomicUsize, Ordering};
use unicode_width::UnicodeWidthStr;

type Starts = Arc<Mutex<Vec<(shell_glue::Start, Arc<Seen>)>>>;

/// A front end without a terminal; each program that starts is kept.
fn app_of(w: u16, h: u16) -> (TempDir, App, Starts) {
    let tmp = tempfile::tempdir().unwrap();
    let (left, right) = (tmp.path().join("left"), tmp.path().join("right"));
    fs::create_dir(&left).unwrap();
    fs::create_dir(&right).unwrap();
    fs::write(left.join("a.txt"), "A").unwrap();
    let mut app = App::with_trash(left, right, Arc::new(FakeTrash::new()));
    app.mono = fake_mono;
    app.shell_path = "/bin/zsh".into();
    app.log_in_without_a_terminal();
    let starts = fake_starts(&mut app);
    draw_text(&mut app, w, h);
    (tmp, app, starts)
}

/// The programs of the box, which are fakes from now on.
pub(super) fn fake_starts(app: &mut App) -> Starts {
    let starts: Starts = Arc::default();
    let kept = Arc::clone(&starts);
    app.shell_start = Arc::new(move |start| {
        let seen = Seen::on(Arc::clone(start.screen.as_ref().unwrap()));
        kept.lock().unwrap().push((start, Arc::clone(&seen)));
        Ok(Box::new(Fake(seen)) as Box<dyn Pty>)
    });
    starts
}

/// The real start of git, and of the shell that writes for it to a file.
pub(super) fn starts_git(app: &mut App) {
    app.shell_start = Arc::new(|s| {
        let name = Path::new(&s.argv[0]).file_stem().unwrap().to_os_string();
        let known = ["git", "sh", "cmd"]
            .iter()
            .any(|n| name.eq_ignore_ascii_case(n));
        assert!(known, "{name:?}");
        let pty = shell_glue::start_pty(&s).map_err(|e| e.to_string())?;
        Ok(Box::new(pty) as Box<dyn Pty>)
    });
}

/// Until the box has `text` on its screen, and takes the keys: a program may
/// write before the box has it, and what is typed then is for nobody.
pub(super) fn box_shows(app: &mut App, text: &str) {
    let start = Instant::now();
    loop {
        let starts = app.box_is_open() && !app.box_takes_text() && !app.box_waits_for_a_key();
        let shot = draw_text(app, 80, 24);
        if shot.contains(text) && !starts {
            return;
        }
        let late = start.elapsed().as_secs() >= 30;
        assert!(!late, "never seen: {text}\n{shot}");
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn hit_as(app: &mut App, code: KeyCode, mods: KeyModifiers, kind: KeyEventKind) {
    app.handle_event(Event::Key(KeyEvent::new_with_kind(code, mods, kind)));
}

pub(super) fn hit(app: &mut App, code: KeyCode) {
    hit_as(app, code, KeyModifiers::NONE, KeyEventKind::Press);
}

pub(super) fn types(app: &mut App, text: &str) {
    text.chars().for_each(|c| hit(app, KeyCode::Char(c)));
}

/// `line` on the command line, up to its program in the box.
fn command(app: &mut App, starts: &Starts, line: &str) -> Arc<Seen> {
    app.pending_shell = Some(ShellJob {
        cmd: Some(line.into()),
        cwd: app.panels[0].cwd.clone(),
        session: None,
    });
    let had = starts.lock().unwrap().len();
    assert!(app.work_in_a_box());
    until(app, |a| {
        starts.lock().unwrap().len() > had && a.box_takes_text()
    });
    let seen = Arc::clone(&starts.lock().unwrap()[had].1);
    draw_text(app, 80, 24);
    seen
}

#[test]
fn a_command_has_the_whole_window_and_every_key() {
    let (tmp, mut app, starts) = app_of(80, 24);
    let seen = command(&mut app, &starts, "ls -l");
    {
        let starts = starts.lock().unwrap();
        let (start, _) = &starts[0];
        // (on Windows a path without a drive is a relative one)
        let shell = Path::new(&start.argv[0]);
        assert!(
            shell.is_absolute() && shell.ends_with("bin/zsh"),
            "{shell:?}"
        );
        assert_eq!(start.argv[1..], ["-c", "ls -l"]);
        let left = tmp.path().join("left").canonicalize().unwrap();
        assert_eq!(start.cwd.canonicalize().unwrap(), left);
        assert_eq!((start.rows, start.cols), (23, 80), "all but the last row");
        assert!(start.set.iter().any(|(name, _)| name == "TERM"));
        let nested = |(name, _): &(OsString, OsString)| name == crate::subshell::ENV;
        assert!(!start.set.iter().any(nested), "it is no shell to work in");
    }
    seen.says("total 1");
    app.tick();
    let shot = draw_text(&mut app, 80, 24);
    assert!(shot.starts_with("total 1"), "{shot}");
    assert!(!shot.contains(FILES), "{shot}");
    let foot = shot.lines().last().unwrap();
    assert!(foot.contains("닫힘") && foot.contains("ls -l"), "{foot}");
    // hdir's own keys too: they are part of what is typed into an editor
    types(&mut app, "q\\:");
    hit(&mut app, KeyCode::F(10));
    hit(&mut app, KeyCode::Esc);
    assert_eq!(seen.take_sent(), "q\\:\x1b[21~\x1b");
    assert!(app.running && app.dialog.is_none() && app.leader.is_none());
}

#[test]
fn what_it_said_stays_until_a_key_and_then_the_files_are_back() {
    let (_tmp, mut app, starts) = app_of(80, 24);
    let seen = command(&mut app, &starts, "make");
    let lines: Vec<String> = (1..=40).map(|n| format!("line {n}")).collect();
    seen.says(&lines.join("\r\n"));
    seen.exits(3);
    until(&mut app, |a| a.box_waits_for_a_key());
    // (typed as the program ended)
    hit(&mut app, KeyCode::Enter);
    assert!(app.box_waits_for_a_key(), "not seen yet");
    let shot = draw_text(&mut app, 80, 24);
    assert!(
        shot.contains("line 40") && !shot.contains("line 1 "),
        "{shot}"
    );
    assert!(shot.contains("종료 코드 3"), "{shot}");
    hit(&mut app, KeyCode::Up);
    assert!(app.box_waits_for_a_key(), "that looks back");
    hit(&mut app, KeyCode::Char(' '));
    until(&mut app, |a| !a.box_is_open());
    assert_eq!(app.status.as_deref(), Some("종료 코드 3: make"));
    until(&mut app, |a| a.panels.iter().all(|p| p.loading.is_none()));
    let shot = draw_text(&mut app, 80, 24);
    assert!(shot.contains(FILES), "{shot}");
}

/// An Enter in the list must not answer the program it started, nor one held
/// in the program open the file under the cursor.
#[test]
fn a_key_from_before_or_after_is_not_the_others() {
    let (_tmp, mut app, starts) = app_of(80, 24);
    app.pending_shell = Some(ShellJob {
        cmd: Some("sudo x".into()),
        cwd: app.panels[0].cwd.clone(),
        session: None,
    });
    assert!(app.work_in_a_box());
    hit(&mut app, KeyCode::Enter);
    until(&mut app, |a| a.box_takes_text());
    hit(&mut app, KeyCode::Enter);
    let seen = Arc::clone(&starts.lock().unwrap()[0].1);
    assert_eq!(seen.take_sent(), "", "before it is on the screen");
    draw_text(&mut app, 80, 24);
    let held = |app: &mut App| {
        let none = KeyModifiers::NONE;
        hit_as(app, KeyCode::Enter, none, KeyEventKind::Repeat);
    };
    held(&mut app);
    assert_eq!(seen.take_sent(), "", "held since before");
    hit(&mut app, KeyCode::Enter);
    held(&mut app);
    assert_eq!(seen.take_sent(), "\r\r");

    seen.exits(0);
    until(&mut app, |a| a.box_waits_for_a_key());
    draw_text(&mut app, 80, 24);
    hit(&mut app, KeyCode::Enter);
    // (the lists are read again after a command)
    until(&mut app, |a| {
        !a.box_is_open() && a.panels.iter().all(|p| p.loading.is_none())
    });
    let cwd = app.panels[0].cwd.clone();
    held(&mut app); // on `..`
    app.tick();
    assert!(app.panels[0].loading.is_none() && app.panels[0].cwd == cwd);
    hit(&mut app, KeyCode::Enter);
    until(&mut app, |a| a.panels[0].cwd != cwd);
}

/// Where a repeat comes as a press (iTerm): the Esc that ended a program in
/// the box, still held, is not for the files too (HDIR-493).
#[test]
fn an_esc_for_the_program_in_the_box_is_not_for_the_files_too() {
    use super::job_window::advance;
    let (_tmp, mut app, starts) = app_of(80, 24);
    app.ask_guard = Duration::from_millis(400);
    app.panels[0].set_filter("a");
    // the last key of the box, and whether the next Esc may be that one
    for (last, spares) in [(KeyCode::Esc, true), (KeyCode::Char(' '), false)] {
        advance(5_000);
        let n = starts.lock().unwrap().len();
        let seen = command(&mut app, &starts, "less x");
        assert_eq!(starts.lock().unwrap().len(), n + 1);
        hit(&mut app, KeyCode::Esc);
        assert_eq!(seen.take_sent(), "\x1b");
        seen.exits(0);
        until(&mut app, |a| a.box_waits_for_a_key());
        draw_text(&mut app, 80, 24);
        advance(100);
        hit(&mut app, last);
        until(&mut app, |a| {
            !a.box_is_open() && a.panels.iter().all(|p| p.loading.is_none())
        });
        assert!(app.panels[0].filter().is_some());
        assert_eq!(app.key_cleared, spares, "a list is left by a new Esc only");
        advance(100);
        hit(&mut app, KeyCode::Esc);
        assert_eq!(app.panels[0].filter().is_some(), spares, "{last:?}");
    }
    // let go in between, it is a new one
    app.panels[0].set_filter("a");
    advance(100);
    hit(&mut app, KeyCode::Esc);
    let none = KeyModifiers::NONE;
    assert!(app.panels[0].filter().is_some());
    hit_as(&mut app, KeyCode::Esc, none, KeyEventKind::Release);
    hit(&mut app, KeyCode::Esc);
    assert_eq!(app.panels[0].filter(), None);
}

#[test]
fn there_is_one_box_and_what_is_queued_waits_for_it() {
    let (_tmp, mut app, starts) = app_of(80, 24);
    let seen = command(&mut app, &starts, "one");
    app.pending_edit = Some(EditJob {
        argv: vec!["ed".into(), "a.txt".into()],
        panel: 0,
        name: "a.txt".into(),
        listed: true,
        config: None,
    });
    assert!(!app.has_pending_edit() && !app.work_in_a_box());
    // a question that comes meanwhile is seen, and answered, afterwards
    app.dialog = Some((Dialog::confirm("Q?", vec![]), PendingAction::Notice));
    types(&mut app, "y");
    assert_eq!(seen.take_sent(), "y");
    assert!(!draw_text(&mut app, 80, 24).contains("Q?"));
    seen.exits(0);
    until(&mut app, |a| a.box_waits_for_a_key());
    draw_text(&mut app, 80, 24);
    hit(&mut app, KeyCode::Enter);
    until(&mut app, |a| !a.box_is_open());
    assert!(draw_text(&mut app, 80, 24).contains("Q?"));
    app.dialog = None;
    assert!(app.work_in_a_box());
    until(&mut app, |a| a.box_takes_text());
    assert_eq!(starts.lock().unwrap()[1].0.argv, ["ed", "a.txt"]);
    // an editor's end needs no key
    starts.lock().unwrap()[1].1.exits(0);
    until(&mut app, |a| !a.box_is_open());
    assert_eq!(app.status.as_deref(), Some("편집 완료: a.txt"));
}

#[test]
fn closing_the_window_asks_and_ends_the_program_alone() {
    // the first button is asked for by the arrow, or by closing once more
    for again in [false, true] {
        let (_tmp, mut app, starts) = app_of(80, 24);
        let seen = command(&mut app, &starts, "vi x");
        app.request_quit();
        assert!(draw_text(&mut app, 80, 24).contains("프로그램 끝내기"));
        assert!(!app.takes_text());
        hit(&mut app, KeyCode::Enter); // "Cancel" is chosen
        assert_eq!(seen.ended.load(Ordering::SeqCst), 0);
        types(&mut app, "x");
        assert_eq!(seen.take_sent(), "x", "it goes on");
        app.request_quit();
        if again {
            app.request_quit();
        } else {
            hit(&mut app, KeyCode::Left);
            hit(&mut app, KeyCode::Enter);
        }
        assert_eq!(seen.ended.load(Ordering::SeqCst), 1);
        until(&mut app, |a| !a.box_is_open());
        assert!(app.running && app.dialog.is_none());
    }
}

#[test]
fn a_paste_does_not_end_the_program() {
    let (_tmp, mut app, starts) = app_of(80, 24);
    let seen = command(&mut app, &starts, "vi x");
    app.request_quit();
    app.burst = true;
    hit(&mut app, KeyCode::Left);
    hit(&mut app, KeyCode::Enter);
    app.burst = false;
    assert_eq!(seen.ended.load(Ordering::SeqCst), 0);
    super::job_window::advance(100);
    // nor does its `y` leave the other button for the user's Enter
    hit(&mut app, KeyCode::Right);
    app.burst = true;
    hit(&mut app, KeyCode::Char('y'));
    app.burst = false;
    hit(&mut app, KeyCode::Enter);
    assert_eq!(seen.ended.load(Ordering::SeqCst), 0);
    app.request_quit();
    hit(&mut app, KeyCode::Left);
    hit(&mut app, KeyCode::Enter);
    assert_eq!(seen.ended.load(Ordering::SeqCst), 1);
}

#[test]
fn the_question_is_answered_with_the_mouse_as_well() {
    for (button, ended) in [("[ 프로그램 끝내기 ]", 1), ("[ 취소 ]", 0)] {
        let (_tmp, mut app, starts) = app_of(80, 24);
        let seen = command(&mut app, &starts, "vi x");
        app.request_quit();
        let press = |app: &mut App| {
            let rows = draw_app(app, 80, 24);
            let (y, x) = (rows.iter().enumerate())
                .find_map(|(y, r)| Some((y, r[..r.find(button)?].width())))
                .expect(button);
            app.handle_event(Event::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: x as u16 + 1,
                row: y as u16,
                modifiers: KeyModifiers::NONE,
            }))
        };
        assert!(!press(&mut app), "it has just come");
        super::job_window::advance(500);
        // (the question's own wait is longer here: nothing is left chosen)
        app.ask_guard = Duration::from_millis(700);
        press(&mut app);
        assert_eq!(seen.ended.load(Ordering::SeqCst), 0, "{button}");
        let ask = app.box_ask().expect("still asked");
        assert!(
            matches!(ask, Dialog::Choice { selected: 1, .. }),
            "{button}"
        );
        app.ask_guard = Duration::ZERO;
        super::job_window::advance(500);
        assert!(press(&mut app));
        assert_eq!(seen.ended.load(Ordering::SeqCst), ended, "{button}");
        let shown = draw_text(&mut app, 80, 24);
        assert!(!shown.contains("프로그램 끝내기"), "{shown}");
        assert_eq!(seen.take_sent(), "");
    }
}

#[test]
fn what_was_being_typed_does_not_answer_the_question() {
    let (_tmp, mut app, starts) = app_of(80, 24);
    app.ask_guard = Duration::from_secs(1);
    let seen = command(&mut app, &starts, "vi x");
    app.request_quit();
    hit(&mut app, KeyCode::Enter);
    assert!(draw_text(&mut app, 80, 24).contains("프로그램 끝내기"));
    super::job_window::advance(2000);
    hit(&mut app, KeyCode::Enter);
    assert!(!draw_text(&mut app, 80, 24).contains("프로그램 끝내기"));
    assert_eq!(seen.ended.load(Ordering::SeqCst), 0);
}

/// What asks `jobs_run` (an update, a change of packages) does not start
/// beside it, and a quit that cannot ask says what it cut short.
#[test]
fn it_counts_as_work_that_runs() {
    let (_tmp, mut app, starts) = app_of(80, 24);
    assert!(!app.jobs_run());
    let _seen = command(&mut app, &starts, "vi x");
    assert!(app.jobs_run());
    let mut said = Vec::new();
    app.quit_unasked(&mut said);
    assert!(String::from_utf8(said).unwrap().contains("vi x"));
}

/// The edited copy of a server's file is sent back also when hdir is ended.
#[test]
fn what_follows_the_work_is_done_when_hdir_ends() {
    let (_tmp, mut app, starts) = app_of(80, 24);
    let after = Arc::new(AtomicUsize::new(0));
    let n = Arc::clone(&after);
    app.open_box(Work::new(
        (),
        |(), hands| (hands.editor)(&["ed".into()]),
        move |_, (), came, _| {
            assert!(came.unwrap().is_err(), "it was cut off");
            n.fetch_add(1, Ordering::SeqCst);
        },
    ));
    until(&mut app, |a| a.box_takes_text());
    app.terminate();
    app.quit_jobs(Duration::from_secs(5), &mut Vec::new());
    let seen = Arc::clone(&starts.lock().unwrap()[0].1);
    assert_eq!(seen.ended.load(Ordering::SeqCst), 1);
    assert_eq!(seen.finished.load(Ordering::SeqCst), 1);
    assert_eq!(after.load(Ordering::SeqCst), 1);
}

/// One terminal for all: a later program writes below the first, also where
/// that broke off as an editor does.
#[test]
fn what_the_work_and_its_programs_say_is_on_one_screen() {
    let (_tmp, mut app, starts) = app_of(80, 24);
    app.open_box(Work::new(
        (),
        |(), hands| {
            use std::io::Write;
            write!(hands.out(), "looking\nfound\x1b[6n\r\n").unwrap();
            let _ = hands.launcher.run_shell(&["one".into()], Path::new("/"));
            hands.say("and now two");
            let _ = hands.launcher.run_shell(&["two".into()], Path::new("/"));
            hands.say("done");
            hands.launcher.wait_key_after(0);
        },
        |_, (), _, _| {},
    ));
    for (i, says) in ["first\r\n\x1b[?1h\x1b[?2004h\x1b[?1049hfull", "second"]
        .iter()
        .enumerate()
    {
        until(&mut app, |a| {
            starts.lock().unwrap().len() > i && a.box_takes_text()
        });
        draw_text(&mut app, 80, 24);
        let seen = Arc::clone(&starts.lock().unwrap()[i].1);
        seen.says(says);
        if i == 1 {
            hit(&mut app, KeyCode::Up);
            app.handle_event(Event::Paste("p".into()));
            assert_eq!(seen.take_sent(), "\x1b[Ap", "as the first left it");
        }
        seen.exits(0);
    }
    until(&mut app, |a| a.box_waits_for_a_key());
    let shot = draw_text(&mut app, 80, 24);
    let mut lines: Vec<&str> = shot.lines().map(str::trim_end).collect();
    let whole = app.box_text();
    let mut said = vec![
        "looking",
        "found?[6n",
        "first",
        "",
        "and now two",
        "second",
        "done",
    ];
    if cfg!(windows) {
        // each program begins on an empty screen
        assert_eq!(lines[0], "second", "{shot}");
        lines = whole.lines().filter(|l| !l.is_empty()).collect();
        said.remove(3);
    }
    assert_eq!(lines[..said.len()], said, "{shot}");
    assert!(!whole.contains("full"), "{whole}");
}

/// What it wrote last may come after its end.
#[test]
fn the_last_words_of_a_program_are_waited_for_a_moment() {
    let (_tmp, mut app, starts) = app_of(80, 24);
    let seen = command(&mut app, &starts, "make");
    seen.open.store(true, Ordering::SeqCst);
    seen.exits(0);
    // (the work's thread would have its time to go on)
    for _ in 0..20 {
        app.tick();
        assert!(!app.box_waits_for_a_key());
        std::thread::sleep(Duration::from_millis(2));
    }
    seen.says("last words");
    app.tick();
    assert!(draw_text(&mut app, 80, 24).contains("last words"));
    seen.open.store(false, Ordering::SeqCst);
    until(&mut app, |a| a.box_waits_for_a_key());
}

/// The copy of a server's file may hold what the user saved.
#[test]
fn what_follows_the_work_is_done_though_it_broke() {
    let (_tmp, mut app, _) = app_of(80, 24);
    app.open_box(Work::new(
        "copy",
        |_, _| panic!("(a test's panic)"),
        |app, job, came: Option<()>, _| app.status = Some(format!("{job} {came:?}")),
    ));
    until(&mut app, |a| !a.box_is_open());
    assert_eq!(app.status.as_deref(), Some("copy None"));
}

#[test]
fn a_paste_goes_to_the_program_as_it_wants_it() {
    let (_tmp, mut app, starts) = app_of(80, 24);
    let seen = command(&mut app, &starts, "vi x");
    assert!(app.wants_paste() && app.takes_clipboard());
    app.handle_event(Event::Paste("a\\b".into()));
    assert_eq!(seen.take_sent(), "a\\b");
    seen.says("\x1b[?2004h");
    app.handle_event(Event::Paste("a\\b".into()));
    assert_eq!(seen.take_sent(), "\x1b[200~a\\b\x1b[201~");
    // the window's key: the clipboard is read on a worker
    app.clip_reader = Arc::new(|| Ok("한글".into()));
    assert!(app.paste_from_clipboard());
    until(&mut app, |a| a.clip_read.is_none());
    assert_eq!(seen.take_sent(), "\x1b[200~한글\x1b[201~");
    seen.exits(0);
    until(&mut app, |a| a.box_waits_for_a_key());
    assert!(!app.wants_paste());
}

/// The copy of a server's file that a program was started with is there as
/// long as the program is.
#[test]
fn a_downloaded_copy_lives_as_long_as_its_program() {
    let (_tmp, mut app, starts) = app_of(80, 24);
    let dir = crate::temp_copy::folder("hdir-test-", &std::env::temp_dir()).unwrap();
    let path = dir.path().to_path_buf();
    app.pending_run = Some(RunJob {
        plan: assoc::Plan::from(vec![OsString::from("less")]),
        cwd: app.panels[0].cwd.clone(),
        mode: RunMode::Foreground,
        panel: 0,
        name: "한글.txt".into(),
        key: "한글.txt".into(),
        label: "less".into(),
        temp: Some(dir),
    });
    assert!(app.work_in_a_box());
    until(&mut app, |a| a.box_takes_text());
    assert!(path.exists());
    starts.lock().unwrap()[0].1.exits(0);
    until(&mut app, |a| !a.box_is_open());
    assert!(!path.exists());
    assert_eq!(app.status.as_deref(), Some("실행 완료: 한글.txt"));
}

#[test]
fn a_program_that_does_not_start_is_told_and_the_box_is_gone() {
    let (_tmp, mut app, _) = app_of(80, 24);
    app.shell_start = Arc::new(|_| Err("no such program: ed".into()));
    app.pending_edit = Some(EditJob {
        argv: vec!["ed".into()],
        panel: 0,
        name: "a.txt".into(),
        listed: true,
        config: None,
    });
    assert!(app.work_in_a_box());
    until(&mut app, |a| !a.box_is_open());
    let shot = draw_text(&mut app, 100, 24);
    assert!(shot.contains("편집기 실행 실패"), "{shot}");
}

/// For work of several programs: the next one is not started after Ctrl+C,
/// and the first may have ended well all the same.
#[test]
fn ctrl_c_is_known_to_the_work_until_the_next_program() {
    let (_tmp, mut app, starts) = app_of(80, 24);
    app.open_box(Work::new(
        Vec::new(),
        |seen, hands| {
            for _ in 0..2 {
                let _ = hands.launcher.run_shell(&["x".into()], Path::new("/"));
                seen.push(hands.launcher.interrupted());
            }
        },
        |app, seen, _, _| app.status = Some(format!("{seen:?}")),
    ));
    for i in 0..2 {
        until(&mut app, |a| {
            starts.lock().unwrap().len() > i && a.box_takes_text()
        });
        draw_text(&mut app, 80, 24);
        if i == 0 {
            let press = KeyEventKind::Press;
            hit_as(&mut app, KeyCode::Char('c'), KeyModifiers::CONTROL, press);
        }
        let seen = Arc::clone(&starts.lock().unwrap()[i].1);
        assert_eq!(seen.take_sent(), if i == 0 { "\x03" } else { "" });
        seen.exits(0);
    }
    until(&mut app, |a| !a.box_is_open());
    assert_eq!(app.status.as_deref(), Some("[true, false]"));
}

#[test]
fn the_program_is_told_the_size_the_window_has_now() {
    let (_tmp, mut app, starts) = app_of(80, 24);
    let seen = command(&mut app, &starts, "vi x");
    app.handle_event(Event::Resize(100, 40));
    draw_text(&mut app, 100, 40);
    assert_eq!(seen.size(), (39, 100));
    draw_text(&mut app, 1, 1);
}

/// The whole window is a shell on the server.
#[test]
fn a_shell_on_a_server_runs_in_the_box() {
    let (_tmp, mut app, starts) = app_of(80, 24);
    let server = crate::testutil::FakeStreamCmd::new();
    app.panels[0].location = Location::Remote(server.session());
    app.panel_action(Action::Subshell);
    assert!(app.work_in_a_box());
    until(&mut app, |a| a.box_takes_text());
    let (start, seen) = &starts.lock().unwrap()[0];
    assert_eq!(start.argv[0], "ssh");
    assert!(start.argv.iter().any(|a| a == "-t"), "{:?}", start.argv);
    // (as it is told in a terminal that is given to the shell)
    assert!(
        start
            .set
            .iter()
            .any(|(name, _)| name == crate::subshell::ENV)
    );
    let shown = draw_text(&mut app, 80, 24);
    assert!(shown.contains("셸: "), "{shown}");
    types(&mut app, "\\ls");
    assert_eq!(seen.take_sent(), "\\ls");
    seen.exits(1);
    until(&mut app, |a| !a.box_is_open());
}

/// What waits when programs are being replaced waits on, and goes on then.
#[test]
fn no_queued_job_starts_beside_an_update() {
    use crate::app::work::Work;
    for alone in [false, true] {
        let (tmp, mut app, _starts) = app_of(80, 24);
        let (go, held) = mpsc::channel::<()>();
        let work = Work::new((), move |_, _| held.recv().is_ok(), |_, _, _, _| {});
        let work = if alone { work.alone() } else { work };
        app.open_box(work);
        press(&mut app, KeyCode::Down);
        let copy = tmp.path().join("right").join("a.txt");
        press(&mut app, KeyCode::F(5));
        press(&mut app, KeyCode::Enter);
        for _ in 0..50 {
            app.tick();
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(app.box_is_open());
        assert_eq!(app.job.is_some() || copy.exists(), !alone);
        drop(go);
        until(&mut app, |a| !a.box_is_open() && a.job.is_none());
        assert_eq!(fs::read_to_string(&copy).unwrap(), "A");
    }
}

mod real {
    use super::*;

    const SHELL: &str = if cfg!(windows) { "cmd.exe" } else { "/bin/sh" };

    /// The real start, for this shell only.
    fn real(app: &mut App) {
        app.shell_path = SHELL.into();
        app.shell_start = Arc::new(|s| {
            assert_eq!(s.argv[0], SHELL);
            let pty = shell_glue::start_pty(&s).map_err(|e| e.to_string())?;
            Ok(Box::new(pty) as Box<dyn Pty>)
        });
    }

    fn runs(app: &mut App, line: &str) {
        app.pending_shell = Some(ShellJob {
            cmd: Some(line.into()),
            cwd: app.panels[0].cwd.clone(),
            session: None,
        });
        assert!(app.work_in_a_box());
    }

    /// (The line itself is on the screen too, below.)
    fn shows(app: &mut App, text: &str) {
        box_shows(app, text);
    }

    /// cmd reads its line itself, and wants its quotes as they are.
    #[cfg(windows)]
    #[test]
    fn cmd_gets_the_quotes_of_the_line() {
        let (tmp, mut app, _) = app_of(80, 24);
        real(&mut app);
        fs::write(tmp.path().join("left").join("b c.txt"), "in^side").unwrap();
        runs(&mut app, r#"type "b c.txt" & echo "x & y" & exit 3"#);
        shows(&mut app, "in^side");
        shows(&mut app, "\"x & y\"");
        shows(&mut app, "종료 코드 3");
        hit(&mut app, KeyCode::Enter);
        until(&mut app, |a| !a.box_is_open());
    }

    #[cfg(unix)]
    #[test]
    fn a_question_is_answered_and_the_exit_code_told() {
        let (_tmp, mut app, _) = app_of(80, 24);
        real(&mut app);
        runs(
            &mut app,
            r#"printf 'na''me? '; read x; echo "[$x]" "$(ls)"; exit 3"#,
        );
        shows(&mut app, "name?");
        types(&mut app, "한글 a");
        hit(&mut app, KeyCode::Enter);
        shows(&mut app, "[한글 a] a.txt");
        shows(&mut app, "종료 코드 3");
        hit(&mut app, KeyCode::Enter);
        until(&mut app, |a| !a.box_is_open());
        assert!(app.status.as_ref().unwrap().starts_with("종료 코드 3: "));
    }

    #[cfg(unix)]
    #[test]
    fn a_program_that_does_not_listen_is_ended_all_the_same() {
        let (_tmp, mut app, _) = app_of(80, 24);
        real(&mut app);
        runs(&mut app, "trap '' HUP TERM; echo p''id:$$; read x; read x");
        shows(&mut app, "pid:");
        let shot = draw_text(&mut app, 80, 24);
        let pid = shot.lines().next().unwrap().trim();
        let pid: i32 = pid.trim_start_matches("pid:").parse().unwrap();
        // SAFETY: signal 0 only asks whether it is there
        let there = || unsafe { libc::kill(pid, 0) } == 0;
        assert!(pid > 1 && there());
        app.request_quit();
        app.request_quit();
        // (the test's clock stands still: this is not the limit's doing)
        until(&mut app, |a| !a.box_is_open());
        assert!(app.running && !there());
    }

    /// An editor may have something to put by.
    #[cfg(unix)]
    #[test]
    fn a_program_is_told_before_it_is_ended() {
        let (tmp, mut app, _) = app_of(80, 24);
        real(&mut app);
        let kept = tmp.path().join("kept");
        let line = format!(
            "trap ': > \"{}\"; exit' TERM; echo re''ady; read x; read x",
            kept.display()
        );
        runs(&mut app, &line);
        shows(&mut app, "ready");
        app.request_quit();
        app.request_quit();
        until(&mut app, |a| !a.box_is_open());
        assert!(kept.exists());
    }

    /// `x &`, or an `ssh -f` that others share: it neither holds the box nor
    /// is it hung up as the terminal's first program ends.
    #[cfg(unix)]
    #[test]
    fn what_goes_on_in_the_background_outlives_the_box() {
        let (tmp, mut app, _) = app_of(80, 24);
        real(&mut app);
        let (go, there) = (tmp.path().join("go"), tmp.path().join("there"));
        // (for a minute at most, whatever becomes of the test)
        let line = format!(
            "(i=0; while [ $i -lt 600 ] && ! [ -e '{}' ]; do sleep 0.1; i=$((i+1)); done; \
             : > '{}') & echo la''st; exit 0",
            go.display(),
            there.display()
        );
        runs(&mut app, &line);
        until(&mut app, |a| a.box_waits_for_a_key());
        assert!(draw_text(&mut app, 80, 24).contains("last"));
        // (a hangup, if there is one, comes with the end of the first)
        std::thread::sleep(Duration::from_millis(300));
        hit(&mut app, KeyCode::Enter);
        until(&mut app, |a| !a.box_is_open());
        fs::write(&go, "").unwrap();
        let start = Instant::now();
        while !there.exists() {
            assert!(start.elapsed().as_secs() < 30, "it is gone");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

#[test]
fn the_wheel_looks_back_and_a_key_ends_that() {
    let (_tmp, mut app, starts) = app_of(80, 24);
    let seen = command(&mut app, &starts, "make");
    seen.says(&super::mouse::lines());
    draw_text(&mut app, 80, 24);
    for _ in 0..40 {
        super::mouse::wheel(&mut app, 40, 10, false);
    }
    let shot = draw_text(&mut app, 80, 24);
    assert!(
        shot.contains("line150") && !shot.contains("line199"),
        "{shot}"
    );
    assert_eq!(seen.take_sent(), "");
    types(&mut app, "y");
    assert_eq!(seen.take_sent(), "y");
    assert!(draw_text(&mut app, 80, 24).contains("line199"));
    // an editor gets the arrows
    seen.says("\x1b[?1049h");
    super::mouse::wheel(&mut app, 40, 10, true);
    assert_eq!(seen.take_sent(), "\x1b[B");
    // and not while the box asks something itself
    seen.says("\x1b[?1049l");
    app.request_quit();
    draw_text(&mut app, 80, 24);
    super::mouse::wheel(&mut app, 40, 10, false);
    assert_eq!(seen.take_sent(), "");
}

#[test]
fn text_in_the_box_is_chosen_and_copied() {
    let (_tmp, mut app, starts) = app_of(80, 24);
    app.clip_env.ssh = true;
    let seen = command(&mut app, &starts, "make");
    seen.says("one two\r\nthree\r\n");
    draw_text(&mut app, 80, 24);
    let mut mouse = |kind, column, row| {
        app.handle_event(Event::Mouse(MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }));
        draw_text(&mut app, 80, 24);
    };
    mouse(MouseEventKind::Down(MouseButton::Left), 4, 0);
    // (the line below the program's screen is not of it)
    mouse(MouseEventKind::Drag(MouseButton::Left), 1, 1);
    mouse(MouseEventKind::Up(MouseButton::Left), 1, 1);
    assert_eq!(app.chosen_text(), Some("two\nth"));
    assert!(app.copy_chosen());
    let plain = crate::clipboard::Wrap::Plain;
    let want = crate::clipboard::emit(b"two\nth", plain).unwrap();
    assert_eq!(app.osc_out.back(), Some(&want));
    assert_eq!(seen.take_sent(), "", "the program gets nothing of it");
    // a key is for the program, and ends it
    types(&mut app, "y");
    assert_eq!(seen.take_sent(), "y");
    assert!(!app.copy_chosen());
}
