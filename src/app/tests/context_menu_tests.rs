//! HDIR-425: the menu of the entry under the cursor (docs/mouse.md, 8).

use super::job_window::{advance, fake_mono};
use super::*;
use crate::context_menu::What;
use crate::i18n::{Lang, with_lang};
use ratatui::crossterm::event::{Event, MouseButton, MouseEvent, MouseEventKind};

const W: u16 = 100;
const H: u16 = 24;
/// The first row of the lists in the Classic screen.
const TOP: u16 = 3;
const LEFT: u16 = 5;
const RIGHT: u16 = 60;

/// Left: the fixture folder (.., adir, bdir, f.txt). Right: `adir`.
fn two_folders() -> (TempDir, App) {
    let (t, mut app) = fixture();
    app.go_local_dir(1, t.path().join("adir"));
    settle(&mut app);
    app.mono = fake_mono;
    draw_app(&mut app, W, H);
    (t, app)
}

fn open(app: &mut App) {
    press(app, KeyCode::Char('|'));
}

fn press_at(app: &mut App, button: MouseButton, col: u16, row: u16) -> bool {
    let changed = app.handle_event(Event::Mouse(MouseEvent {
        kind: MouseEventKind::Down(button),
        column: col,
        row,
        modifiers: KeyModifiers::NONE,
    }));
    draw_app(app, W, H);
    changed
}

fn right(app: &mut App, col: u16, row: u16) -> bool {
    press_at(app, MouseButton::Right, col, row)
}

fn row_of(app: &App, side: usize, name: &str) -> u16 {
    let p = &app.panels[side];
    let at = p.entries.iter().position(|e| e.name == name).unwrap();
    TOP + u16::try_from(at - p.scroll).unwrap()
}

fn select(app: &mut App, names: &[&str]) {
    let selected = &mut app.active_panel_mut().selected;
    selected.extend(names.iter().map(OsString::from));
}

fn selected(app: &App, side: usize) -> usize {
    app.panels[side].selected.len()
}

/// The title and the lines (an empty one is a rule).
fn menu(app: &App) -> (String, Vec<String>) {
    let m = &app.menu.as_ref().expect("a menu").menu;
    (m.title.clone(), m.items.clone())
}

fn title(app: &App) -> String {
    menu(app).0
}

fn has(app: &App, line: &str) -> bool {
    menu(app).1.iter().any(|l| starts(l, line))
}

/// `line` alone, or with its key behind it.
fn starts(item: &str, line: &str) -> bool {
    item == line || item.starts_with(&format!("{line} ("))
}

/// Goes down to the line with the arrow and presses Enter.
fn choose(app: &mut App, line: &str) {
    press(app, KeyCode::Home);
    let at = |app: &App| {
        let m = &app.menu.as_ref().unwrap().menu;
        m.items[m.cursor].clone()
    };
    for _ in 0..menu(app).1.len() {
        if starts(&at(app), line) {
            press(app, KeyCode::Enter);
            return;
        }
        press(app, KeyCode::Down);
    }
    panic!("no {line} in {:?}", menu(app));
}

/// What the question about the trash would take away.
fn asked(app: &App) -> Vec<String> {
    let Some((_, PendingAction::Trash { paths })) = &app.dialog else {
        panic!("no question: {:?}", app.dialog);
    };
    let name = |p: &PathBuf| p.file_name().unwrap().to_string_lossy().into_owned();
    paths.iter().map(name).collect()
}

/// The same with two logs beside `f.txt`, one of a hard name.
fn with_logs() -> (TempDir, App) {
    let (t, mut app) = two_folders();
    for name in ["a.log", ROTATED] {
        fs::write(t.path().join(name), "a line\n").unwrap();
    }
    app.panels[0].reload();
    draw_app(&mut app, W, H);
    (t, app)
}

const ROTATED: &str = "it's 한글 로그.log.1";
const FOLLOW: &str = "로그 따라가기";
const STOP: &str = "로그 따라가기 끝내기";

fn follows(app: &App, name: &str) -> bool {
    let path = app.panels[0].cwd.join(name);
    (app.follow.as_ref()).is_some_and(|f| f.same_file(None, &path))
}

/// HDIR-566
#[test]
fn a_log_is_followed_from_its_menu() {
    let (_t, mut app) = with_logs();
    for (name, log) in [("f.txt", false), ("adir", false), ("..", false)]
        .into_iter()
        .chain([("a.log", true), (ROTATED, true)])
    {
        cursor_to(&mut app, name);
        open(&mut app);
        assert_eq!(has(&app, FOLLOW), log, "{name}");
        assert!(!has(&app, STOP), "{name}");
        press(&mut app, KeyCode::Esc);
    }
    for name in ["a.log", ROTATED] {
        cursor_to(&mut app, name);
        open(&mut app);
        choose(&mut app, FOLLOW);
        assert!(follows(&app, name), "{name}");
        assert_eq!(app.status, None);
    }
    // the key of the followed one closes it, and the line says so
    open(&mut app);
    assert!(!has(&app, FOLLOW));
    choose(&mut app, STOP);
    assert!(app.follow.is_none());
}

/// It is for one file: with several selected it is not there, and the right
/// button on another one leaves what is selected.
#[test]
fn a_log_is_followed_alone() {
    let (_t, mut app) = with_logs();
    select(&mut app, &["a.log", ROTATED]);
    cursor_to(&mut app, "a.log");
    open(&mut app);
    assert!(!has(&app, FOLLOW), "{:?}", menu(&app));
    press(&mut app, KeyCode::Esc);

    app.panels[0].selected.clear();
    select(&mut app, &["f.txt", ROTATED]);
    draw_app(&mut app, W, H);
    let row = row_of(&app, 0, "a.log");
    right(&mut app, LEFT, row);
    choose(&mut app, FOLLOW);
    assert!(follows(&app, "a.log"));
    assert_eq!(selected(&app, 0), 2);
}

/// On a narrow screen the log takes the whole of it, and the keys: the Enter
/// that chose the line is not one for the log.
#[test]
fn a_log_followed_from_the_menu_of_a_narrow_screen() {
    let (_t, mut app) = with_logs();
    draw_app(&mut app, 50, H);
    app.palette_settle = Duration::from_secs(3600);
    cursor_to(&mut app, "a.log");
    open(&mut app);
    choose(&mut app, FOLLOW);
    assert!(follows(&app, "a.log") && app.follow_takes_keys());
    app.handle_key(key(KeyCode::Enter, KeyEventKind::Repeat));
    assert!(!app.follow.as_ref().unwrap().full, "held");
    press(&mut app, KeyCode::Enter);
    assert!(!app.follow.as_ref().unwrap().full, "pressed twice");
    press(&mut app, KeyCode::Esc);
    assert!(app.follow.is_none() && app.running);
}

#[test]
fn a_log_that_the_panel_cannot_follow_has_no_line_for_it() {
    let offered = |app: &mut App| {
        cursor_to(app, "a.log");
        open(app);
        let offered = has(app, FOLLOW);
        press(app, KeyCode::Esc);
        offered
    };
    let cmd = || crate::testutil::FakeCmd::new(|_| crate::testutil::ok(""));
    let (_t, mut app) = with_logs();
    app.panels[0].location = Location::Remote(crate::testutil::session(cmd()));
    assert!(offered(&mut app), "a server with a shell");

    let (t, mut app) = with_logs();
    app.panels[0].location = Location::List(Arc::new(crate::feed::ListSession::new(
        t.path().to_path_buf(),
        "q".into(),
        false,
        None,
    )));
    assert!(offered(&mut app), "a list of found files");

    let (_t, mut app) = with_logs();
    let files = crate::sftp_fake::FakeFs::new("/srv", &[]);
    let sftp = crate::testutil::sftp_session(cmd(), &files);
    app.panels[0].location = Location::Remote(sftp);
    assert!(!offered(&mut app), "a server for files only");

    let (t, mut app) = with_logs();
    let mut zip = zip::ZipWriter::new(fs::File::create(t.path().join("a.zip")).unwrap());
    zip.start_file("a.log", zip::write::SimpleFileOptions::default())
        .unwrap();
    zip.finish().unwrap();
    app.panels[0].reload();
    cursor_to(&mut app, "a.zip");
    press(&mut app, KeyCode::Enter);
    settle(&mut app);
    assert!(app.panels[0].location.is_archive());
    assert!(!offered(&mut app), "in an archive");
}

#[test]
fn the_bar_key_opens_it_in_every_preset_for_panel_and_trash() {
    for preset in ["mdir", "vim"] {
        let km = crate::keymap::Keymap::preset(preset).unwrap();
        let bar = key(KeyCode::Char('|'), KeyEventKind::Press);
        for ctx in [Context::Panel, Context::Trash] {
            assert_eq!(km.lookup(ctx, &bar), Some(Action::ContextMenu), "{preset}");
        }
    }
    // a keyboard without that sign has the menu of all keys
    let (_t, mut app) = two_folders();
    for c in ['\\', 'z', 'b'] {
        press(&mut app, KeyCode::Char(c));
    }
    assert!(matches!(
        app.menu.as_ref().map(|m| &m.kind),
        Some(MenuKind::Context(_))
    ));
}

#[test]
fn it_lists_what_can_be_done_with_the_entry_under_the_cursor() {
    let (_t, mut app) = two_folders();
    cursor_to(&mut app, "f.txt");
    open(&mut app);
    assert_eq!(title(&app), "f.txt");
    for line in [
        "열기",
        "연결 프로그램",
        "보기",
        "편집",
        "복사",
        "이동",
        "이름 변경",
        "삭제",
        "압축",
        "경로 복사",
        "속성",
    ] {
        assert!(has(&app, line), "{line}: {:?}", menu(&app));
    }
    assert!(!has(&app, "들어 있는 폴더로"), "not a list of found files");
    // the key that does the same is told
    assert!(menu(&app).1.contains(&"삭제 (F8)".to_string()));
    press(&mut app, KeyCode::Esc);
    assert!(app.menu.is_none() && app.running);

    cursor_to(&mut app, "adir");
    open(&mut app);
    for line in [
        "들어가기",
        "반대쪽 패널에 열기",
        "터미널 열기",
        "속성과 크기",
    ] {
        assert!(has(&app, line), "{line}");
    }
    assert!(!has(&app, "편집") && !has(&app, "보기"));
    press(&mut app, KeyCode::Esc);

    cursor_to(&mut app, "..");
    open(&mut app);
    assert_eq!(title(&app), "이 폴더", "new files come here, not above");
    for line in ["상위 폴더로", "새 파일", "새 폴더", "새로고침"] {
        assert!(has(&app, line), "{line}");
    }
    assert!(!has(&app, "삭제") && !has(&app, "복사"));
}

#[test]
fn it_is_in_english_too() {
    with_lang(Lang::En, || {
        let (_t, mut app) = with_logs();
        for name in ["f.txt", "adir", "..", "a.log"] {
            cursor_to(&mut app, name);
            open(&mut app);
            let (title, lines) = menu(&app);
            let hangul = |s: &String| s.chars().any(|c| ('가'..='힣').contains(&c));
            assert!(!lines.iter().chain([&title]).any(hangul), "{lines:?}");
            press(&mut app, KeyCode::Esc);
        }
        open(&mut app);
        choose(&mut app, "Follow log");
        open(&mut app);
        assert!(has(&app, "Stop following the log"), "{:?}", menu(&app));
    });
}

/// The arrows pass over the rules, up as well as down.
#[test]
fn the_cursor_never_rests_on_a_rule() {
    let (_t, mut app) = two_folders();
    cursor_to(&mut app, "f.txt");
    open(&mut app);
    let count = menu(&app).1.len();
    assert!(menu(&app).1.contains(&String::new()), "it has rules");
    for code in [KeyCode::Down, KeyCode::Up] {
        for _ in 0..count {
            press(&mut app, code);
            let m = &app.menu.as_ref().unwrap().menu;
            assert!(!m.items[m.cursor].is_empty());
        }
    }
}

#[test]
fn a_chosen_line_is_the_same_as_its_key() {
    let (_t, mut app) = two_folders();
    cursor_to(&mut app, "f.txt");
    open(&mut app);
    choose(&mut app, "삭제");
    assert!(app.menu.is_none());
    assert_eq!(asked(&app), ["f.txt"], "it asks first, as F8 does");
    press(&mut app, KeyCode::Esc);

    cursor_to(&mut app, "adir");
    open(&mut app);
    choose(&mut app, "들어가기");
    settle(&mut app);
    assert!(app.panels[0].cwd.ends_with("adir"));
}

/// A held Enter, or a second one at once, does not answer the question.
#[test]
fn the_enter_that_chose_a_line_does_nothing_more() {
    for line in ["삭제", "이동", "복사", "압축"] {
        let (_t, mut app) = two_folders();
        app.palette_settle = Duration::from_secs(3600);
        cursor_to(&mut app, "f.txt");
        open(&mut app);
        choose(&mut app, line);
        assert!(app.dialog.is_some(), "{line}");
        app.handle_key(key(KeyCode::Enter, KeyEventKind::Repeat));
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Enter);
        assert!(app.dialog.is_some(), "{line}");
        assert!(app.job.is_none() && app.task.is_none(), "{line}");
    }
    // a press of the button holds no key: the answer after it counts
    let (_t, mut app) = two_folders();
    app.palette_settle = Duration::from_secs(3600);
    app.palette_paste_gap = Duration::ZERO;
    let row = row_of(&app, 0, "f.txt");
    right(&mut app, LEFT, row);
    advance(600);
    let lines = menu(&app).1;
    let at = lines.iter().position(|l| starts(l, "삭제")).unwrap();
    press_at(&mut app, MouseButton::Left, LEFT + 4, row + at as u16);
    assert_eq!(asked(&app), ["f.txt"]);
    press(&mut app, KeyCode::Enter);
    assert!(app.dialog.is_none());
}

/// The same in the trash, and what was selected there stays so when
/// another entry is restored.
#[test]
fn in_the_trash_one_enter_does_one_thing() {
    let (_t, mut app, fake) = fixture_trash();
    let root = app.panels[0].cwd.clone();
    for name in ["one", "two"] {
        fs::write(root.join(name), "x").unwrap();
        trash_files(&fake, &[root.join(name)]);
    }
    enter_trash(&mut app);
    app.mono = fake_mono;
    app.palette_settle = Duration::from_secs(3600);
    draw_app(&mut app, W, H);
    let names = view_names(&app, 0);
    open(&mut app);
    choose(&mut app, "영구 삭제");
    app.handle_key(key(KeyCode::Enter, KeyEventKind::Repeat));
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Enter);
    assert!(app.dialog.is_some());
    press(&mut app, KeyCode::Esc);
    assert_eq!(view_names(&app, 0), names);
    press(&mut app, KeyCode::Home);
    press(&mut app, KeyCode::Char(' '));
    draw_app(&mut app, W, H);
    right(&mut app, LEFT, TOP + 1);
    assert_eq!(title(&app), names[1]);
    choose(&mut app, "복원");
    wait_idle(&mut app);
    assert!(root.join(&names[1]).exists() && !root.join(&names[0]).exists());
    assert_eq!(view_names(&app, 0), names[..1]);
    assert_eq!(app.trash_views[0].as_ref().unwrap().selected.len(), 1);
}

#[test]
fn a_folder_opened_in_a_panel_that_is_not_shown_is_told() {
    let (_t, mut app) = two_folders();
    draw_app(&mut app, 60, H);
    cursor_to(&mut app, "bdir");
    open(&mut app);
    choose(&mut app, "반대쪽 패널에 열기");
    assert!(app.status.as_deref().is_some_and(|s| s.contains("bdir")));
    settle(&mut app);
    assert!(app.panels[1].cwd.ends_with("bdir"));
}

/// Why a line does nothing now, as it was last drawn.
fn why(app: &App, line: &str) -> Option<String> {
    let m = &app.menu.as_ref().unwrap().menu;
    let i = m.items.iter().position(|l| starts(l, line)).unwrap();
    m.off.get(i).cloned().flatten()
}

/// A line that cannot run is dim, tells why under the cursor, and says the
/// same when it is chosen.
#[test]
fn a_line_that_cannot_run_now_says_why() {
    let (t, mut app) = two_folders();
    cursor_to(&mut app, "f.txt");
    open(&mut app);
    draw_app(&mut app, W, H);
    assert_eq!(why(&app, "복사"), None);
    let narrow = app.menu.as_ref().unwrap().menu.size().0;
    // it is looked up at every drawing
    app.panels[1].location = Location::List(Arc::new(crate::feed::ListSession::new(
        t.path().to_path_buf(),
        "q".into(),
        false,
        None,
    )));
    press(&mut app, KeyCode::Home);
    draw_app(&mut app, W, H);
    let told = why(&app, "복사").expect("copying into a list");
    assert_eq!(why(&app, "이동"), Some(told.clone()));
    assert_eq!((why(&app, "삭제"), why(&app, "보기")), (None, None));
    let wide = app.menu.as_ref().unwrap().menu.size().0;
    assert!(wide > narrow && wide <= 50, "{narrow} {wide}");
    let m = &app.menu.as_ref().unwrap().menu;
    let at = m.items.iter().position(|l| starts(l, "복사")).unwrap();
    app.menu.as_mut().unwrap().menu.cursor = at;
    let screen = draw_app(&mut app, W, H).join("\n");
    let start: String = told.chars().take(14).collect();
    assert!(screen.contains(&start), "{screen}");
    press(&mut app, KeyCode::Enter);
    assert!(app.menu.is_none() && app.dialog.is_none());
    assert_eq!(app.status, Some(told));
}

/// The lines are judged as they would run: for the menu's own entry, wherever
/// the cursor has been put, and for that one alone.
#[test]
fn what_is_dim_is_what_would_be_refused() {
    let (t, mut app) = two_folders();
    select(&mut app, &["adir", "bdir"]);
    let row = row_of(&app, 0, "f.txt");
    right(&mut app, LEFT, row);
    // a finished job puts the cursor on a folder
    app.panels[0].cursor = 0;
    draw_app(&mut app, W, H);
    assert_eq!(name_at(&app, 0), "f.txt");
    assert_eq!((why(&app, "보기"), why(&app, "삭제")), (None, None));
    assert_eq!(selected(&app, 0), 2, "drawing costs no selection");
    // the pressed one is gone, what is selected is not
    fs::remove_file(t.path().join("f.txt")).unwrap();
    app.panels[0].reload();
    draw_app(&mut app, W, H);
    for line in ["보기", "삭제", "속성"] {
        assert!(why(&app, line).is_some_and(|w| w.contains("바뀌어")));
    }
    assert_eq!(selected(&app, 0), 2);
    press(&mut app, KeyCode::Esc);
    // the menu of all selected, and one of them is let go
    open(&mut app);
    draw_app(&mut app, W, H);
    assert_eq!(why(&app, "삭제"), None);
    app.panels[0].selected.remove(OsStr::new("adir"));
    draw_app(&mut app, W, H);
    assert!(why(&app, "삭제").is_some_and(|w| w.contains("바뀌어")));
    // an empty trash
    let (_t, mut app, _fake) = fixture_trash();
    enter_trash(&mut app);
    open(&mut app);
    draw_app(&mut app, W, H);
    let told = why(&app, "휴지통 비우기");
    assert!(told.is_some() && why(&app, "휴지통 닫기").is_none());
    choose(&mut app, "휴지통 비우기");
    assert_eq!(app.status, told);
}

/// What was selected is let go only when the pressed one is acted on.
#[test]
fn a_refused_line_does_not_cost_the_selection() {
    let (t, mut app) = two_folders();
    app.panels[1].location = Location::List(Arc::new(crate::feed::ListSession::new(
        t.path().to_path_buf(),
        "q".into(),
        false,
        None,
    )));
    select(&mut app, &["adir", "bdir"]);
    let row = row_of(&app, 0, "f.txt");
    right(&mut app, LEFT, row);
    choose(&mut app, "복사");
    assert!(app.dialog.is_none() && app.status.is_some());
    assert_eq!(selected(&app, 0), 2);
}

#[test]
fn a_folder_opens_in_the_other_panel() {
    let (_t, mut app) = two_folders();
    cursor_to(&mut app, "bdir");
    let before = app.panels[0].cwd.clone();
    open(&mut app);
    choose(&mut app, "반대쪽 패널에 열기");
    settle(&mut app);
    assert!(app.panels[1].cwd.ends_with("bdir"));
    assert_eq!((app.active, &app.panels[0].cwd), (0, &before));
}

struct Terminals(Mutex<Vec<PathBuf>>);

impl crate::launcher::Launcher for Terminals {
    fn run(&self, _: &[OsString], _: &Path) -> Result<(), String> {
        Ok(())
    }
    fn spawn_detached(&self, _: &[OsString], cwd: &Path) -> Result<(), String> {
        self.0.lock().unwrap().push(cwd.to_path_buf());
        Ok(())
    }
    fn wait_key(&self) {}
}

#[test]
fn a_terminal_opens_in_the_folder_under_the_cursor() {
    let (_t, mut app) = configured("terminal = \"kitty\"\n", Some("truecolor"));
    let started = Arc::new(Terminals(Mutex::default()));
    app.launcher = started.clone();
    cursor_to(&mut app, "adir");
    open(&mut app);
    choose(&mut app, "터미널 열기");
    let started = started.0.lock().unwrap();
    assert_eq!(started.len(), 1);
    assert!(started[0].ends_with("adir"), "{started:?}");
}

#[test]
fn reload_shows_what_came_meanwhile() {
    let (t, mut app) = two_folders();
    fs::write(t.path().join("new.txt"), "x").unwrap();
    open(&mut app);
    choose(&mut app, "새로고침");
    settle(&mut app);
    assert!(app.panels[0].entries.iter().any(|e| e.name == "new.txt"));
}

/// The key does what F8 does: the selected entries, wherever the cursor is.
#[test]
fn with_several_selected_the_key_is_for_all_of_them() {
    let (_t, mut app) = two_folders();
    select(&mut app, &["f.txt", "adir"]);
    cursor_to(&mut app, "bdir");
    open(&mut app);
    assert_eq!(title(&app), "2개 선택");
    // what is done with the entry under the cursor only is not here
    for line in ["열기", "보기", "편집", "이름 변경", "속성"] {
        assert!(!has(&app, line), "{line}");
    }
    choose(&mut app, "삭제");
    assert_eq!(asked(&app), ["adir", "f.txt"]);
    press(&mut app, KeyCode::Esc);
    assert_eq!(selected(&app, 0), 2, "still selected");
}

#[test]
fn one_selected_entry_away_from_the_cursor_is_named() {
    let (_t, mut app) = two_folders();
    select(&mut app, &["f.txt"]);
    cursor_to(&mut app, "bdir");
    open(&mut app);
    assert_eq!(title(&app), "선택: f.txt");
    choose(&mut app, "삭제");
    assert_eq!(asked(&app), ["f.txt"]);
    // under the cursor, it is an entry as any other
    let (_t, mut app) = two_folders();
    select(&mut app, &["f.txt"]);
    cursor_to(&mut app, "f.txt");
    open(&mut app);
    assert_eq!(title(&app), "f.txt");
    assert!(has(&app, "편집"));
}

/// The worst it could do is to delete another file than the pressed one.
#[test]
fn the_right_button_off_the_selection_is_for_the_pressed_entry_alone() {
    let (_t, mut app) = two_folders();
    select(&mut app, &["adir", "bdir"]);
    let row = row_of(&app, 0, "f.txt");
    assert!(right(&mut app, LEFT, row));
    assert_eq!(title(&app), "f.txt");
    // to look does not cost the selection
    press(&mut app, KeyCode::Esc);
    assert_eq!(selected(&app, 0), 2);
    draw_app(&mut app, W, H);
    right(&mut app, LEFT, row);
    choose(&mut app, "속성");
    assert!(app.props.open.is_some());
    assert_eq!(selected(&app, 0), 2);
    press(&mut app, KeyCode::Esc);
    draw_app(&mut app, W, H);
    for line in ["삭제", "압축", "복사"] {
        select(&mut app, &["adir", "bdir"]);
        right(&mut app, LEFT, row);
        choose(&mut app, line);
        assert_eq!(app.selected_or_current(), [OsString::from("f.txt")]);
        match &app.dialog {
            Some((_, PendingAction::Pack { sources: paths, .. }))
            | Some((_, PendingAction::Trash { paths })) => {
                assert_eq!(paths.len(), 1, "{line}");
                assert!(paths[0].ends_with("f.txt"), "{line}");
            }
            other => assert!(other.is_some(), "{line}"),
        }
        press(&mut app, KeyCode::Esc);
        assert!(app.dialog.is_none(), "{line}");
        draw_app(&mut app, W, H);
    }
}

#[test]
fn the_right_button_on_a_selected_entry_is_for_all_selected() {
    let (_t, mut app) = two_folders();
    select(&mut app, &["adir", "f.txt"]);
    let row = row_of(&app, 0, "f.txt");
    right(&mut app, LEFT, row);
    assert_eq!(title(&app), "2개 선택");
    choose(&mut app, "삭제");
    assert_eq!(asked(&app), ["adir", "f.txt"]);
}

#[test]
fn the_right_button_goes_to_the_row_and_its_panel_first() {
    let (_t, mut app) = two_folders();
    let row = row_of(&app, 1, "inner.txt");
    right(&mut app, RIGHT, row);
    assert_eq!((app.active, name_at(&app, 1)), (1, "inner.txt".into()));
    assert_eq!(title(&app), "inner.txt");
    choose(&mut app, "삭제");
    assert_eq!(asked(&app), ["inner.txt"]);
    press(&mut app, KeyCode::Esc);
    draw_app(&mut app, W, H);
    // `..`, and below the last entry: nothing to delete there
    right(&mut app, LEFT, TOP);
    assert_eq!((app.active, name_at(&app, 0)), (0, "..".into()));
    assert!(has(&app, "상위 폴더로") && !has(&app, "삭제"));
    press(&mut app, KeyCode::Esc);
    draw_app(&mut app, W, H);
    cursor_to(&mut app, "f.txt");
    right(&mut app, LEFT, TOP + 12);
    assert_eq!(title(&app), "이 폴더");
    assert!(has(&app, "새 폴더") && !has(&app, "삭제"));
    assert_eq!(name_at(&app, 0), "f.txt", "the cursor stays");
}

#[test]
fn a_press_on_a_line_runs_it_and_one_outside_only_closes() {
    let (_t, mut app) = two_folders();
    let row = row_of(&app, 0, "f.txt");
    let at_line = |app: &App, line: &str| {
        let m = app.menu.as_ref().unwrap();
        let MenuKind::Context(_) = &m.kind else {
            panic!("another menu");
        };
        let i = m.menu.items.iter().position(|l| starts(l, line)).unwrap();
        // the title is level with the row above the pressed one
        (LEFT + 4, row + i as u16)
    };
    right(&mut app, LEFT, row);
    let (x, y) = at_line(&app, "삭제");
    // it has just come up under the pointer
    press_at(&mut app, MouseButton::Left, x, y);
    assert!(app.menu.is_some() && app.dialog.is_none());
    advance(600);
    // its border and its rules are no lines
    press_at(&mut app, MouseButton::Left, x, row - 1);
    assert!(app.menu.is_some());
    press_at(&mut app, MouseButton::Left, x, y);
    assert_eq!(asked(&app), ["f.txt"]);
    press(&mut app, KeyCode::Esc);
    draw_app(&mut app, W, H);
    // outside, with either button: it closes, and nothing else is pressed
    for button in [MouseButton::Left, MouseButton::Right] {
        right(&mut app, LEFT, row);
        advance(600);
        assert!(press_at(&mut app, button, RIGHT + 30, TOP));
        assert!(app.menu.is_none() && app.dialog.is_none());
        assert_eq!((app.active, name_at(&app, 0)), (0, "f.txt".into()));
    }
}

/// The list may change under the open menu (another program, a job's end).
#[test]
fn it_acts_on_what_it_was_opened_for_or_not_at_all() {
    // the entry has moved: the menu still means that one
    let (t, mut app) = two_folders();
    cursor_to(&mut app, "f.txt");
    open(&mut app);
    fs::write(t.path().join("a.txt"), "x").unwrap();
    fs::write(t.path().join("z.txt"), "x").unwrap();
    app.panels[0].reload();
    app.panels[0].cursor = app.panels[0].entries.len() - 1;
    choose(&mut app, "삭제");
    assert_eq!(asked(&app), ["f.txt"]);
    press(&mut app, KeyCode::Esc);
    // it is gone
    open(&mut app);
    fs::remove_file(t.path().join("f.txt")).unwrap();
    app.panels[0].reload();
    choose(&mut app, "삭제");
    assert!(app.dialog.is_none());
    assert!(app.status.as_deref().is_some_and(|s| s.contains("바뀌어")));
    // the selection is another one
    select(&mut app, &["a.txt", "z.txt"]);
    open(&mut app);
    select(&mut app, &["adir"]);
    choose(&mut app, "삭제");
    assert!(app.dialog.is_none());
    // the panel is in another folder, with an entry of the same name
    let (t, mut app) = two_folders();
    fs::write(t.path().join("adir/f.txt"), "x").unwrap();
    cursor_to(&mut app, "f.txt");
    open(&mut app);
    app.go_local_dir(0, t.path().join("adir"));
    settle(&mut app);
    assert!(app.menu.is_some());
    choose(&mut app, "삭제");
    assert!(app.dialog.is_none());
}

/// A bar is text wherever something is typed.
#[test]
fn where_text_is_typed_the_key_is_text() {
    let opens: [&[KeyCode]; 3] = [
        &[KeyCode::Char(':')],
        &[KeyCode::F(7)],
        &[KeyCode::Char('\\'), KeyCode::Char('f')],
    ];
    for keys in opens {
        let (_t, mut app) = two_folders();
        for key in keys {
            press(&mut app, *key);
        }
        open(&mut app);
        assert!(app.menu.is_none(), "{keys:?}");
        let shown = draw_app(&mut app, W, H).join("\n");
        assert!(shown.contains('|'), "{keys:?}\n{shown}");
    }
}

/// In the trash view F8 deletes for good and the folder below is not touched.
#[test]
fn in_the_trash_it_has_the_commands_of_the_trash() {
    let (_t, mut app, fake) = fixture_trash();
    let root = app.panels[0].cwd.clone();
    for name in ["one", "two"] {
        fs::write(root.join(name), "x").unwrap();
        trash_files(&fake, &[root.join(name)]);
    }
    enter_trash(&mut app);
    app.mono = fake_mono;
    draw_app(&mut app, W, H);
    let first = view_names(&app, 0)[0].clone();
    let purges = |app: &App| -> Vec<String> {
        let Some((_, PendingAction::TrashPurge { entries, .. })) = &app.dialog else {
            panic!("no question of the trash: {:?}", app.dialog);
        };
        entries.iter().map(TrashEntry::name).collect()
    };
    open(&mut app);
    assert_eq!(title(&app), first);
    assert!(has(&app, "복원") && has(&app, "휴지통 비우기"));
    assert!(!has(&app, "이동") && !has(&app, "새 폴더"));
    choose(&mut app, "영구 삭제");
    assert_eq!(purges(&app), [first]);
    press(&mut app, KeyCode::Esc);
    // the right button on the second, the first being selected
    press(&mut app, KeyCode::Home);
    press(&mut app, KeyCode::Char(' '));
    draw_app(&mut app, W, H);
    let second = view_names(&app, 0)[1].clone();
    right(&mut app, LEFT, TOP + 1);
    assert_eq!(title(&app), second);
    choose(&mut app, "영구 삭제");
    assert_eq!(purges(&app), [second]);
    press(&mut app, KeyCode::Esc);
    draw_app(&mut app, W, H);
    // below the last one
    right(&mut app, LEFT, TOP + 10);
    assert_eq!(title(&app), "휴지통");
    assert!(!has(&app, "영구 삭제") && !has(&app, "복원"));
    choose(&mut app, "휴지통 닫기");
    assert!(app.trash_views[0].is_none());
}

/// Nothing is offered that the panel refuses whatever the other one shows.
#[test]
fn a_panel_that_cannot_do_it_does_not_list_it() {
    let offers = |app: &mut App, name: &str| {
        cursor_to(app, name);
        open(app);
        let lines = menu(app).1;
        press(app, KeyCode::Esc);
        move |line: &str| lines.iter().any(|l| starts(l, line))
    };
    let (_t, mut app) = two_folders();
    let cmd = crate::testutil::FakeCmd::new(|_| crate::testutil::ok(""));
    app.panels[0].location = Location::Remote(crate::testutil::session(cmd));
    let file = offers(&mut app, "f.txt");
    assert!(file("삭제") && file("편집") && !file("압축"));
    select(&mut app, &["adir", "bdir"]);
    let many = offers(&mut app, "f.txt");
    assert!(many("복사") && !many("일괄 이름 변경"));
    app.panels[0].selected.clear();
    let folder = offers(&mut app, "adir");
    assert!(folder("들어가기") && !folder("터미널 열기") && !folder("반대쪽 패널에 열기"));

    let (t, mut app) = two_folders();
    app.panels[0].location = Location::List(Arc::new(crate::feed::ListSession::new(
        t.path().to_path_buf(),
        "q".into(),
        false,
        None,
    )));
    let file = offers(&mut app, "f.txt");
    assert!(file("들어 있는 폴더로") && file("삭제") && !file("압축"));
    let up = offers(&mut app, "..");
    assert!(!up("새 파일") && !up("새 폴더") && !up("터미널 열기"));

    let (t, mut app) = two_folders();
    super::archive_app::make_zip(&t.path().join("a.zip"));
    app.panels[0].reload();
    cursor_to(&mut app, "a.zip");
    press(&mut app, KeyCode::Enter);
    settle(&mut app);
    assert!(app.panels[0].location.is_archive());
    let file = offers(&mut app, "readme.txt");
    assert!(file("보기") && file("밖으로 풀기"));
    for line in ["이동", "이름 변경", "삭제", "편집", "압축", "경로 복사"] {
        assert!(!file(line), "{line}");
    }
}

/// Beside the entry, whose name stays in sight, on every size of screen.
#[test]
fn it_is_drawn_beside_the_entry_and_the_name_stays_in_sight() {
    let (t, mut app) = two_folders();
    for i in 0..30 {
        fs::write(t.path().join(format!("one{i:02}.txt")), "").unwrap();
        fs::write(t.path().join(format!("adir/two{i:02}.txt")), "").unwrap();
    }
    app.panels[0].reload();
    app.panels[1].reload();
    for (w, h) in [(120, 40), (100, 24), (80, 24), (60, 24), (60, 12), (40, 10)] {
        for side in [0, 1] {
            app.active = side;
            for i in ["00", "07", "29"] {
                // (the columns set the extension apart)
                let stem = format!("{}{i}", ["one", "two"][side]);
                let name = format!("{stem}.txt");
                cursor_to(&mut app, &name);
                draw_app(&mut app, w, h);
                let plain = draw_app(&mut app, w, h);
                open(&mut app);
                let shown = draw_app(&mut app, w, h);
                let what = format!("{w}x{h} {side} {name}\n{}", shown.join("\n"));
                let MenuKind::Context(m) = &app.menu.as_ref().unwrap().kind else {
                    panic!("another menu");
                };
                assert_eq!(m.what_for_tests(), What::File);
                // the title, and the row of the entry
                let count = |rows: &[String]| {
                    let all = rows.join("\n");
                    all.matches(&stem).count()
                };
                assert!(count(&shown) >= 2, "{what}");
                assert!(count(&plain) >= 1);
                assert!(shown.iter().any(|r| r.contains("열기")), "{what}");
                press(&mut app, KeyCode::Esc);
            }
        }
    }
}
