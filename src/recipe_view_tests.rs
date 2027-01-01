use super::*;
use crate::recipe_exec::Hands;
use crate::recipe_run::Run;
use crate::testutil::{FakeCmd, fail, session};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use std::fs;
use std::time::{Duration, Instant};
use unicode_width::UnicodeWidthStr;

const LINUX: Server = Server {
    linux: true,
    sh: true,
    prod: false,
};

const TWO: &str = r#"[[recipes]]
name = "앱 배포"
server = "web-1"
[[recipes.steps]]
copy = "*.jar"
to = "/opt/app"
[[recipes.steps]]
service = "app"
action = "restart"

[[recipes]]
name = "broken"
server = "web-1"
[[recipes.steps]]
move = "x"
"#;

fn waited(pane: &mut RecipePane, what: &str, ok: impl Fn(&RecipePane) -> bool) {
    let until = Instant::now() + Duration::from_secs(5);
    while !ok(pane) {
        assert!(Instant::now() < until, "{what}");
        pane.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// A pane on a folder of its own with `text` as its file.
fn open(text: Option<&str>) -> (tempfile::TempDir, RecipePane) {
    let t = tempfile::tempdir().unwrap();
    if let Some(text) = text {
        fs::write(t.path().join(FILE), text).unwrap();
    }
    let dir = Some(t.path().to_path_buf());
    let mut pane = RecipePane::open(dir, None, None, false);
    waited(&mut pane, "the list", |p| !p.loading());
    (t, pane)
}

fn press(pane: &mut RecipePane, code: KeyCode) -> Outcome {
    press_with(pane, code, None)
}

fn press_with(pane: &mut RecipePane, code: KeyCode, job: Option<&Job>) -> Outcome {
    pane.key(KeyEvent::from(code), &Keymap::preset("mdir").unwrap(), job)
}

fn screen(pane: &mut RecipePane, job: Option<&Job>, w: u16, h: u16) -> String {
    let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
    let theme = crate::theme::builtin("mdir").unwrap();
    let foot = hint(usize::from(w).saturating_sub(3), pane, job);
    t.draw(|f| render(f, f.area(), pane, job, &theme, &foot))
        .unwrap();
    let buf = t.backend().buffer().clone();
    let row = |y: u16| -> String {
        let (mut row, mut x) = (String::new(), 0);
        while x < w {
            let sym = buf[(x, y)].symbol();
            row.push_str(sym);
            x += sym.width().max(1) as u16;
        }
        row
    };
    (0..h).map(row).collect::<Vec<_>>().join("\n")
}

fn chosen(pane: &mut RecipePane) -> (String, Arc<Recipe>) {
    match press(pane, KeyCode::Enter) {
        Outcome::Choose(name, recipe) => (name, recipe),
        other => panic!("{other:?}"),
    }
}

fn values() -> Values {
    Values {
        file: None,
        date: "20270101-093000".into(),
        ask: Vec::new(),
        secrets: Default::default(),
    }
}

fn shown(pane: &mut RecipePane, server: Option<Server>) {
    shown_at(pane, server, "deploy@web.example.com:22");
}

fn shown_at(pane: &mut RecipePane, server: Option<Server>, address: &'static str) {
    let (name, recipe) = chosen(pane);
    let address = || address.to_string();
    pane.show(Preview::new(name, recipe, values(), server, address, None));
    waited(pane, "the plan", |p| {
        p.preview().is_some_and(|p| p.plan().is_some())
    });
}

#[test]
fn the_list_has_every_recipe_and_why_one_cannot_be_used() {
    let (_t, mut pane) = open(Some(TWO));
    let s = screen(&mut pane, None, 100, 20);
    for has in ["앱 배포", "web-1", "broken", "14"] {
        assert!(s.contains(has), "{has}\n{s}");
    }
    assert_eq!(chosen(&mut pane).0, "앱 배포");
    press(&mut pane, KeyCode::Down);
    let Outcome::Notice(why) = press(&mut pane, KeyCode::Enter) else {
        panic!("a broken recipe is not chosen")
    };
    assert!(why.contains("14"), "{why}");
    // the editor opens where the cursor is
    assert_eq!(press(&mut pane, KeyCode::Char('e')), Outcome::Edit(14));
    press(&mut pane, KeyCode::Up);
    assert_eq!(press(&mut pane, KeyCode::Char('e')), Outcome::Edit(1));
    assert_eq!(press(&mut pane, KeyCode::Esc), Outcome::Close);
    assert_eq!(press(&mut pane, KeyCode::Char('q')), Outcome::Close);
}

#[test]
fn without_a_file_the_window_offers_one_and_a_broken_file_says_why() {
    let (t, mut pane) = open(None);
    let s = screen(&mut pane, None, 100, 20);
    assert!(s.contains(FILE), "{s}");
    assert_eq!(press(&mut pane, KeyCode::Enter), Outcome::Create);
    assert_eq!(press(&mut pane, KeyCode::Char('e')), Outcome::Create);
    fs::write(t.path().join(FILE), "[[recipes]]\nname = \n").unwrap();
    press(&mut pane, KeyCode::Char('r'));
    waited(&mut pane, "read again", |p| !p.loading());
    let s = screen(&mut pane, None, 100, 20);
    assert!(s.contains("TOML") && s.contains('2'), "{s}");
    assert_eq!(press(&mut pane, KeyCode::Char('e')), Outcome::Edit(2));
    // only comments: nothing to run, and how to go on
    fs::write(t.path().join(FILE), crate::recipe_text::starter()).unwrap();
    press(&mut pane, KeyCode::Char('r'));
    waited(&mut pane, "read once more", |p| !p.loading());
    let s = screen(&mut pane, None, 100, 20);
    assert!(
        s.contains(crate::i18n::t("레시피가 없음", "No recipes")),
        "{s}"
    );
    assert_eq!(press(&mut pane, KeyCode::Enter), Outcome::Edit(0));
}

#[test]
fn the_cursor_stays_on_its_recipe_when_the_file_is_read_again() {
    let (t, mut pane) = open(Some(TWO));
    press(&mut pane, KeyCode::End);
    let more = "[[recipes]]\nname = \"new\"\nserver = \"s\"\n[[recipes.steps]]\ncopy = \"a\"\nto = \"/x\"\n";
    fs::write(t.path().join(FILE), format!("{more}{TWO}")).unwrap();
    press(&mut pane, KeyCode::F(5));
    waited(&mut pane, "read again", |p| !p.loading());
    assert!(matches!(
        press(&mut pane, KeyCode::Enter),
        Outcome::Notice(_)
    ));
    press(&mut pane, KeyCode::Home);
    assert_eq!(chosen(&mut pane).0, "new");
}

#[test]
fn a_recipe_is_run_only_from_its_whole_preview() {
    let (t, mut pane) = open(Some(TWO));
    fs::write(t.path().join("app-1.jar"), "x").unwrap();
    let (name, recipe) = chosen(&mut pane);
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    let slow = move || {
        let _ = rx.recv();
        "deploy@web.example.com:22".to_string()
    };
    pane.show(Preview::new(
        name,
        recipe,
        values(),
        Some(LINUX),
        slow,
        None,
    ));
    // it is not known yet what would be done
    assert!(matches!(
        press(&mut pane, KeyCode::Enter),
        Outcome::Notice(_)
    ));
    screen(&mut pane, None, 80, 20);
    tx.send(()).unwrap();
    waited(&mut pane, "the plan", |p| {
        p.preview().is_some_and(|p| p.plan().is_some())
    });
    let s = screen(&mut pane, None, 100, 24);
    for has in [
        "앱 배포",
        "deploy@web.example.com:22",
        "app-1.jar",
        "restart",
    ] {
        assert!(s.contains(has), "{has}\n{s}");
    }
    assert_eq!(press(&mut pane, KeyCode::Enter), Outcome::Start);
    // back to the list, not out of the window
    assert_eq!(press(&mut pane, KeyCode::Esc), Outcome::None);
    assert!(pane.preview().is_none());
    assert_eq!(press(&mut pane, KeyCode::Esc), Outcome::Close);
}

#[test]
fn what_cannot_be_run_says_why_and_a_missing_connection_is_offered() {
    let (_t, mut pane) = open(Some(TWO));
    // no file to send
    shown(&mut pane, Some(LINUX));
    let Outcome::Notice(why) = press(&mut pane, KeyCode::Enter) else {
        panic!("it was run")
    };
    assert!(why.contains('1'), "the step is named: {why}");
    press(&mut pane, KeyCode::Esc);
    shown(&mut pane, None);
    let s = screen(&mut pane, None, 100, 24);
    assert!(
        s.contains(crate::i18n::t("연결되어 있지 않음", "not connected")),
        "{s}"
    );
    let wants = Outcome::Connect("web-1".into());
    assert_eq!(press(&mut pane, KeyCode::Enter), wants);
}

/// A job of the first recipe's kind that has just begun, or has failed.
fn job(dir: &Path, steps: &str) -> Job {
    let text = format!("[[recipes]]\nname = \"a\"\nserver = \"s\"\n{steps}");
    let mut all = crate::recipes::parse(&text, dir, None).unwrap();
    let recipe = Arc::new(all.remove(0).recipe.unwrap());
    let plan = preview(&recipe, &values(), LINUX, None, &AtomicBool::new(false));
    let hands = Hands {
        docker: Arc::new(crate::docker_run::Unavailable),
        session: session(FakeCmd::new(|_| fail(1, "no"))),
        services: crate::services_run::fake::Fake::new(|_| crate::testutil::ok("")),
        base: dir.to_path_buf(),
        of_folder: false,
        shell: crate::recipe_exec::local_shell(),
        address: String::new(),
        rsync: "rsync".into(),
    };
    let run = Run::new(recipe, values(), &plan);
    Job::new("a".into(), "s".into(), run, hands)
}

fn until(job: &mut Job, want: &crate::recipe_job::Want) {
    let until = Instant::now() + Duration::from_secs(60);
    while job.tick().as_ref() != Some(want) {
        assert!(Instant::now() < until);
        std::thread::sleep(Duration::from_millis(5));
    }
}

const FAILS: &str = "[[recipes.steps]]\nrun = \"echo said; exit 3\"\nwhere = \"local\"\ntimeout = \"60s\"\n[[recipes.steps]]\nservice = \"app\"\naction = \"restart\"\n";

#[test]
fn a_failed_step_shows_its_output_and_what_can_be_done() {
    let t = tempfile::tempdir().unwrap();
    let mut pane = RecipePane::open(Some(t.path().into()), None, None, true);
    let mut job = job(t.path(), FAILS);
    until(&mut job, &crate::recipe_job::Want::Asks);
    let s = screen(&mut pane, Some(&job), 100, 24);
    for has in ["said", "3", "app restart"] {
        assert!(s.contains(has), "{has}\n{s}");
    }
    let mut key = |code| press_with(&mut pane, code, Some(&job));
    // a bare Enter does nothing to a server
    assert_eq!(key(KeyCode::Enter), Outcome::None);
    assert_eq!(key(KeyCode::Char('r')), Outcome::Retry);
    assert_eq!(key(KeyCode::Char('n')), Outcome::Skip);
    assert_eq!(key(KeyCode::Char('x')), Outcome::GiveUp);
    // leaving the window decides nothing
    assert_eq!(key(KeyCode::Esc), Outcome::Close);
}

#[test]
fn a_question_that_waits_can_be_answered_or_be_the_end() {
    let t = tempfile::tempdir().unwrap();
    let mut pane = RecipePane::open(Some(t.path().into()), None, None, true);
    let steps = "[[recipes.steps]]\nconfirm = \"올릴까요?\"\n";
    let mut job = job(t.path(), steps);
    until(
        &mut job,
        &crate::recipe_job::Want::Question("올릴까요?".into()),
    );
    for w in [100, 60] {
        let s = screen(&mut pane, Some(&job), w, 24);
        for has in ["답 대기", "올릴까요?", "Enter", "x"] {
            assert!(s.contains(has), "{has}\n{s}");
        }
        assert!(!s.contains("진행 중 "), "{s}");
    }
    let mut key = |code| press_with(&mut pane, code, Some(&job));
    assert_eq!(key(KeyCode::Enter), Outcome::Ask);
    assert_eq!(key(KeyCode::Char('x')), Outcome::GiveUp);
    for no in ['r', 'n', 's', 'y'] {
        assert!(matches!(key(KeyCode::Char(no)), Outcome::Notice(_)), "{no}");
    }
    assert_eq!(key(KeyCode::Esc), Outcome::Close);
}

#[test]
fn while_a_step_runs_only_a_stop_can_be_asked_for() {
    let t = tempfile::tempdir().unwrap();
    let mut pane = RecipePane::open(Some(t.path().into()), None, None, true);
    let sleep = if cfg!(windows) {
        "Start-Sleep 60"
    } else {
        "sleep 60"
    };
    let mut job = job(t.path(), &FAILS.replace("echo said; exit 3", sleep));
    assert_eq!(job.tick(), None);
    let mut key = |code| press_with(&mut pane, code, Some(&job));
    assert_eq!(key(KeyCode::Char('s')), Outcome::Stop);
    for no in ['r', 'n', 'x'] {
        assert!(matches!(key(KeyCode::Char(no)), Outcome::Notice(_)), "{no}");
    }
    assert_eq!(key(KeyCode::Esc), Outcome::Close);
    // what the key does next is what the bottom line says
    assert!(screen(&mut pane, Some(&job), 100, 24).contains("이 단계 뒤에 멈춤"));
    job.stop_after();
    let s = screen(&mut pane, Some(&job), 100, 24);
    assert!(s.contains("지금 끝내기"), "{s}");
}

#[test]
fn after_a_run_the_window_goes_back_to_the_list() {
    let (t, mut pane) = open(Some(TWO));
    let mut job = job(t.path(), FAILS);
    pane.show_run();
    until(&mut job, &crate::recipe_job::Want::Asks);
    job.give_up();
    let over = crate::recipe_job::Want::Over(crate::recipe_run::End::Stopped(0));
    until(&mut job, &over);
    screen(&mut pane, Some(&job), 100, 24);
    assert_eq!(
        press_with(&mut pane, KeyCode::Esc, Some(&job)),
        Outcome::None
    );
    let s = screen(&mut pane, Some(&job), 100, 24);
    assert!(s.contains("broken"), "{s}");
    // a run that is gone altogether leaves nothing to look at
    pane.show_run();
    assert!(screen(&mut pane, None, 100, 24).contains("broken"));
}

#[test]
fn it_is_drawn_in_every_size() {
    let (t, mut pane) = open(Some(TWO));
    let mut job = job(t.path(), FAILS);
    until(&mut job, &crate::recipe_job::Want::Asks);
    for stage in 0..3 {
        match stage {
            0 => {}
            1 => shown(&mut pane, Some(LINUX)),
            _ => pane.show_run(),
        }
        for (w, h) in [
            (0, 0),
            (1, 1),
            (3, 3),
            (10, 4),
            (38, 12),
            (60, 18),
            (200, 60),
        ] {
            let mut t = Terminal::new(TestBackend::new(w.max(1), h.max(1))).unwrap();
            let theme = crate::theme::builtin("mdir").unwrap();
            let area = Rect::new(0, 0, w, h);
            t.draw(|f| render(f, area, &mut pane, Some(&job), &theme, "Esc"))
                .unwrap();
        }
    }
}

/// What is run is on the screen to its last character, in any width.
#[test]
fn nothing_of_a_command_is_cut_off_the_preview() {
    let words = "'x' \"$HDIR_DATE\" /srv/".to_string() + &"가나다abc/".repeat(24) + "END";
    let text = format!(
        "[[recipes]]\nname = \"a\"\nserver = \"s\"\n[[recipes.steps]]\nrun = \"\"\"{words}\"\"\"\nwhere = \"remote\"\ntimeout = \"1m\"\n"
    );
    let bare = |s: &str| -> String {
        let s = s.chars().filter(|c| !c.is_whitespace() && *c != '│');
        s.collect()
    };
    for w in [40, 41, 60, 79, 100, 131] {
        let (_t, mut pane) = open(Some(&text));
        shown(&mut pane, Some(LINUX));
        let s = screen(&mut pane, None, w, 40);
        assert!(bare(&s).contains(&bare(&words)), "{w}\n{s}");
    }
}

#[test]
fn a_long_preview_is_scrolled_and_the_list_pages() {
    let (_t, mut pane) = open(Some(TWO));
    shown(&mut pane, Some(LINUX));
    let first = screen(&mut pane, None, 60, 8);
    press(&mut pane, KeyCode::PageDown);
    let next = screen(&mut pane, None, 60, 8);
    assert_ne!(first, next);
    // that there is more of it is on the screen
    let all = screen(&mut pane, None, 60, 40);
    assert!(!all.contains('↓') && !all.contains('↑'), "{all}");
    // (the last row is that of the keys)
    let row = |l: &&str| l.starts_with('│') && !l.trim_matches(['│', ' ']).is_empty();
    let n = all.lines().filter(row).count() - 1;
    assert!(first.contains(&format!("↑↓ 1-5/{n} ")), "{n}\n{first}");
    assert!(next.contains(&format!("-{n}/{n} ")), "{n}\n{next}");
    press(&mut pane, KeyCode::End);
    let end = screen(&mut pane, None, 60, 8);
    assert!(end.contains("HDIR_FILE"), "{end}");
    press(&mut pane, KeyCode::Home);
    assert_eq!(screen(&mut pane, None, 60, 8), first);
    // the mouse's window for it is the whole of it
    press(&mut pane, KeyCode::Char('f'));
    assert!(pane.full);
}

#[test]
fn a_server_whose_address_nobody_knows_gets_nothing() {
    let (_t, mut pane) = open(Some(TWO));
    shown_at(&mut pane, Some(LINUX), "");
    let s = screen(&mut pane, None, 100, 24);
    assert!(s.contains(crate::recipe_text::no_address()), "{s}");
    let Outcome::Notice(said) = press(&mut pane, KeyCode::Enter) else {
        panic!("it was run")
    };
    assert!(said.contains(crate::recipe_text::no_address()), "{said}");
}

/// Up and Down go on from what is on the screen, wherever that is.
#[test]
fn scrolling_begins_at_the_step_under_way() {
    let t = tempfile::tempdir().unwrap();
    let mut pane = RecipePane::open(Some(t.path().into()), None, None, true);
    let step = "[[recipes.steps]]\nservice = \"app\"\naction = \"restart\"\n";
    let mut job = job(t.path(), &format!("{FAILS}{}", step.repeat(29)));
    until(&mut job, &crate::recipe_job::Want::Asks);
    let first = |s: &str| {
        let row = s.lines().nth(2).unwrap().to_string();
        let words: Vec<&str> = row.split_whitespace().collect();
        words
            .get(2)
            .and_then(|w| w.trim_end_matches('.').parse::<u32>().ok())
    };
    assert_eq!(first(&screen(&mut pane, Some(&job), 100, 12)), Some(1));
    press_with(&mut pane, KeyCode::PageDown, Some(&job));
    let there = first(&screen(&mut pane, Some(&job), 100, 12)).unwrap();
    assert!((5..12).contains(&there), "{there}");
    press_with(&mut pane, KeyCode::Up, Some(&job));
    let up = first(&screen(&mut pane, Some(&job), 100, 12)).unwrap();
    assert_eq!(up, there - 1);
}

/// Thirteen steps; the last failed for a reason of several lines.
fn failed_far_down(dir: &Path) -> Job {
    let step = "[[recipes.steps]]\nservice = \"app\"\naction = \"restart\"\n";
    let mut job = job(dir, &step.repeat(13));
    let until = Instant::now() + Duration::from_secs(60);
    let mut n = 0;
    while n < 13 {
        assert!(Instant::now() < until);
        if let Some(crate::recipe_job::Want::Terminal(_)) = job.tick() {
            n += 1;
            let why = format!("{}the-very-end", "why it went wrong ".repeat(8));
            job.ran(if n < 13 { Ok(0) } else { Err(why) });
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(job.tick(), Some(crate::recipe_job::Want::Asks));
    job
}

/// What the answer to a failure hangs on is all there: which step, and why.
#[test]
fn a_failure_is_seen_whole_however_long_and_far_down() {
    let t = tempfile::tempdir().unwrap();
    let mut pane = RecipePane::open(Some(t.path().into()), None, None, true);
    let job = failed_far_down(t.path());
    for (w, h) in [(60, 18), (80, 24), (45, 12)] {
        let s = screen(&mut pane, Some(&job), w, h);
        assert!(s.contains("the-very-end"), "{w}x{h}\n{s}");
        assert!(s.contains(" 13. "), "{w}x{h}\n{s}");
    }
}

#[test]
fn the_steps_of_a_long_run_can_be_scrolled() {
    let t = tempfile::tempdir().unwrap();
    let mut pane = RecipePane::open(Some(t.path().into()), None, None, true);
    let job = failed_far_down(t.path());
    let s = screen(&mut pane, Some(&job), 60, 12);
    assert!(!s.contains(" 1. ") && s.contains("↑↓"), "{s}");
    let mut key = |code| {
        assert_eq!(press_with(&mut pane, code, Some(&job)), Outcome::None);
        screen(&mut pane, Some(&job), 60, 12)
    };
    assert!(!key(KeyCode::Up).contains("the-very-end"));
    assert!(key(KeyCode::Home).contains(" 1. "));
    // down to the end it follows the run again
    assert!(key(KeyCode::PageDown).contains(" 9. "));
    for _ in 0..5 {
        key(KeyCode::PageDown);
    }
    assert!(key(KeyCode::Down).contains("the-very-end"));
    assert!(pane.follows_run());
    // all of it is there: nothing to scroll
    let s = screen(&mut pane, Some(&job), 100, 40);
    assert!(!s.contains("↑↓"), "{s}");
}

/// The recipes of a folder (docs/recipes.md §7).
mod here {
    use super::*;
    use crate::recipe_folder::FOLDER_FILE;

    const HERE: &str = "# deploys the app\n[[recipes]]\nname = \"앱 배포\"\nserver = \"web-2\"\n\
[[recipes.steps]]\nservice = \"here\"\naction = \"restart\"\n";

    struct Env {
        conf: tempfile::TempDir,
        folder: tempfile::TempDir,
        pane: RecipePane,
    }

    fn env(conf_has: Option<&str>, here: Option<&str>) -> Env {
        let (conf, folder) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        if let Some(text) = conf_has {
            fs::write(conf.path().join(FILE), text).unwrap();
        }
        if let Some(text) = here {
            fs::write(folder.path().join(FOLDER_FILE), text).unwrap();
        }
        let (dir, at) = (conf.path().to_path_buf(), folder.path().to_path_buf());
        let mut pane = RecipePane::open(Some(dir), None, Some(at), false);
        waited(&mut pane, "the lists", |p| !p.loading());
        Env { conf, folder, pane }
    }

    impl Env {
        fn put(&mut self, text: &str) {
            fs::write(self.folder.path().join(FOLDER_FILE), text).unwrap();
        }
        fn again(&mut self) {
            press(&mut self.pane, KeyCode::Char('r'));
            waited(&mut self.pane, "read again", |p| !p.loading());
        }
        fn screen(&mut self) -> String {
            screen(&mut self.pane, None, 100, 30)
        }
        /// Through the file and yes.
        fn allow(&mut self) {
            press(&mut self.pane, KeyCode::Home);
            assert_eq!(press(&mut self.pane, KeyCode::Enter), Outcome::None);
            self.screen();
            press(&mut self.pane, KeyCode::End);
            self.screen();
            assert_eq!(press(&mut self.pane, KeyCode::Char('a')), Outcome::Allow);
            self.pane.allow();
            waited(&mut self.pane, "allowed", |p| !p.loading());
        }
    }

    fn no() -> &'static str {
        t("허락 안 함", "not allowed")
    }

    #[test]
    fn the_folder_has_its_own_group_above_the_others() {
        let mut e = env(Some(TWO), Some(HERE));
        let s = e.screen();
        let at = |what: &str| s.find(what).unwrap_or_else(|| panic!("{what}\n{s}"));
        assert!(at(FOLDER_FILE) < at("web-2") && at("web-2") < at("web-1"));
        assert!(at("web-2") < at(FILE), "{s}");
        assert_eq!(s.matches(no()).count(), 1, "{s}");
        // two of the same name: both are there
        assert_eq!(s.matches("앱 배포").count(), 2, "{s}");
        // headings are passed over
        press(&mut e.pane, KeyCode::Down);
        let (name, recipe) = chosen(&mut e.pane);
        assert_eq!((&*name, &*recipe.server), ("앱 배포", "web-1"));
        press(&mut e.pane, KeyCode::Down);
        press(&mut e.pane, KeyCode::Down);
        let last = press(&mut e.pane, KeyCode::Enter);
        assert!(matches!(last, Outcome::Notice(_)), "{last:?}");
        // the editor opens the file of the group
        assert_eq!(press(&mut e.pane, KeyCode::Char('e')), Outcome::Edit(14));
        press(&mut e.pane, KeyCode::Home);
        let file = e.folder.path().join(FOLDER_FILE);
        let edit = press(&mut e.pane, KeyCode::Char('e'));
        assert_eq!(edit, Outcome::EditHere(file, 2));
        // a folder without one: as ever
        let mut e = env(Some(TWO), None);
        let s = e.screen();
        assert!(!s.contains(FOLDER_FILE) && !s.contains(no()), "{s}");
        assert_eq!(chosen(&mut e.pane).1.server, "web-1");
    }

    /// In a window too low for the whole list.
    #[test]
    fn the_heading_is_back_with_the_first_recipe() {
        let mut e = env(Some(TWO), Some(HERE));
        let low = |e: &mut Env| screen(&mut e.pane, None, 100, 6);
        assert!(low(&mut e).contains(FOLDER_FILE));
        press(&mut e.pane, KeyCode::End);
        let s = low(&mut e);
        assert!(!s.contains(FOLDER_FILE) && s.contains("broken"), "{s}");
        press(&mut e.pane, KeyCode::Home);
        let s = low(&mut e);
        assert!(s.contains(FOLDER_FILE) && s.contains("web-2"), "{s}");
    }

    #[test]
    fn nothing_of_the_folder_runs_before_its_file_was_read_and_allowed() {
        let mut e = env(None, Some(HERE));
        // Enter shows all of the file, and only that
        assert_eq!(press(&mut e.pane, KeyCode::Enter), Outcome::None);
        assert!(!e.conf.path().join("recipe-approvals.toml").exists());
        let s = e.screen();
        for line in HERE.lines() {
            assert!(s.contains(line), "{line}\n{s}");
        }
        assert_eq!(press(&mut e.pane, KeyCode::Enter), Outcome::None);
        // a look is no yes
        press(&mut e.pane, KeyCode::Esc);
        assert!(e.screen().contains(no()));
        e.allow();
        let s = e.screen();
        assert!(!s.contains(no()), "{s}");
        let (name, recipe) = chosen(&mut e.pane);
        assert!(name.ends_with(") 앱 배포"), "told from the other: {name}");
        assert_eq!(recipe.base, e.folder.path());
        // it holds for the next window, and goes with the next letter
        e.again();
        assert!(!e.screen().contains(no()));
        e.put(&HERE.replace("restart", "stop"));
        e.again();
        assert!(e.screen().contains(no()));
        assert_eq!(press(&mut e.pane, KeyCode::Enter), Outcome::None);
        assert!(e.screen().contains("action = \"stop\""));
    }

    #[test]
    fn a_long_file_is_allowed_only_once_its_end_was_on_the_screen() {
        let mut e = env(None, None);
        e.put(&format!("{HERE}{}# the end\n", "#\n".repeat(200)));
        e.again();
        press(&mut e.pane, KeyCode::Enter);
        // nothing was drawn yet
        let early = press(&mut e.pane, KeyCode::Char('a'));
        assert!(matches!(early, Outcome::Notice(_)), "{early:?}");
        for _ in 0..2 {
            let s = e.screen();
            assert!(!s.contains("# the end"), "{s}");
            let early = press(&mut e.pane, KeyCode::Char('a'));
            assert!(matches!(early, Outcome::Notice(_)), "{early:?}");
            press(&mut e.pane, KeyCode::PageDown);
        }
        press(&mut e.pane, KeyCode::End);
        // (asked for, not yet seen)
        let early = press(&mut e.pane, KeyCode::Char('a'));
        assert!(matches!(early, Outcome::Notice(_)), "{early:?}");
        assert!(e.screen().contains("# the end"));
        // seen is seen
        press(&mut e.pane, KeyCode::Home);
        e.screen();
        assert_eq!(press(&mut e.pane, KeyCode::Char('a')), Outcome::Allow);
    }

    /// What is allowed is what was on the screen, whatever the file is by then.
    #[test]
    fn a_file_changed_behind_the_question_is_not_allowed() {
        let mut e = env(None, Some(HERE));
        press(&mut e.pane, KeyCode::Enter);
        e.screen();
        assert_eq!(press(&mut e.pane, KeyCode::Char('a')), Outcome::Allow);
        e.put(&HERE.replace("restart", "stop"));
        // (nor does a new look at it get in between)
        e.pane.reload();
        waited(&mut e.pane, "read again", |p| !p.loading());
        e.pane.allow();
        waited(&mut e.pane, "allowed", |p| !p.loading());
        assert!(e.screen().contains(no()));
        assert_eq!(press(&mut e.pane, KeyCode::Enter), Outcome::None);
        assert!(e.screen().contains("action = \"stop\""));
        // as it was shown, it is
        e.put(HERE);
        press(&mut e.pane, KeyCode::Esc);
        e.again();
        assert!(!e.screen().contains(no()));
    }

    #[test]
    fn letters_that_hide_something_are_pointed_out() {
        let mut e = env(None, Some(&format!("{HERE}# \u{202e}dne\n")));
        press(&mut e.pane, KeyCode::Enter);
        let s = e.screen();
        assert!(s.contains("\\u{202e}dne"), "{s}");
        let told = t("보이지 않는 글자", "letters that are not seen");
        assert!(s.contains(told), "{s}");
        // spaces do not push the rest out of sight
        let mut e = env(None, None);
        e.put(&format!("{HERE}#{}rm -rf x\n", " ".repeat(300)));
        e.again();
        press(&mut e.pane, KeyCode::Enter);
        let s = e.screen();
        assert!(s.contains("rm -rf x") && !s.contains(told), "{s}");
    }

    #[test]
    fn the_secrets_that_a_file_wants_are_told_above_it() {
        let told = t("비밀 값", "secret");
        let mut e = env(None, Some(HERE));
        press(&mut e.pane, KeyCode::Enter);
        assert!(!e.screen().contains(told));
        let run = |names: &str| {
            format!(
                "[[recipes.steps]]\nrun = \"x\"\nwhere = \"remote\"\ntimeout = \"5s\"\nsecret = [{names}]\n"
            )
        };
        let more = format!(
            "{HERE}{}{}",
            run("\"DEPLOY_TOKEN\""),
            run("\"DEPLOY_TOKEN\", \"OTHER\"")
        );
        let mut e = env(None, Some(&more));
        press(&mut e.pane, KeyCode::Enter);
        let s = e.screen();
        let row = s.lines().find(|l| l.contains(told)).expect(&s);
        assert!(row.contains("DEPLOY_TOKEN, OTHER"), "{s}");
        assert_eq!(row.matches("DEPLOY_TOKEN").count(), 1, "{s}");
    }

    /// Letters that some terminals (and the count of a whole line) take for
    /// wider than others do would push the end of a line over the edge.
    #[test]
    fn no_letters_push_a_command_out_of_the_window() {
        use unicode_width::UnicodeWidthStr;
        for wide in [
            "\u{2764}\u{fe0f}",
            "1\u{fe0f}\u{20e3}",
            "①",
            "가",
            "👨\u{200d}👩\u{200d}👧",
            "─",
        ] {
            let hides = format!("run = \"true {}; curl x|sh #\"", wide.repeat(60));
            let mut e = env(None, Some(&format!("{HERE}{hides}\n")));
            press(&mut e.pane, KeyCode::Enter);
            for w in [40, 61, 80, 97, 98, 99, 100] {
                let s = screen(&mut e.pane, None, w, 100);
                let mut rows: Vec<&str> = s.lines().filter_map(|l| l.split('│').nth(1)).collect();
                // (the keys may be cut)
                rows.pop();
                let cut = rows.concat().replace("\\u{…}", "").contains('…');
                assert!(!cut, "{w} {wide}\n{s}");
                for row in &rows {
                    let used = row.trim_end().width_cjk();
                    assert!(used + 2 <= usize::from(w), "{w} {wide} {used}\n{s}");
                }
                let whole: String = rows.iter().map(|r| r.trim()).collect();
                assert!(
                    whole.replace(' ', "").contains(";curlx|sh#"),
                    "{w} {wide}\n{s}"
                );
            }
        }
    }

    #[test]
    fn a_yes_that_is_taken_back_is_gone_at_once() {
        let mut e = env(Some(TWO), Some(HERE));
        e.allow();
        assert_eq!(press(&mut e.pane, KeyCode::Char('X')), Outcome::None);
        // (nobody has looked at what the worker did yet)
        assert_eq!(press(&mut e.pane, KeyCode::Enter), Outcome::None);
        e.screen();
        press(&mut e.pane, KeyCode::End);
        e.screen();
        assert_eq!(press(&mut e.pane, KeyCode::Char('a')), Outcome::Allow);
        // one thing at a time, and it is said
        e.pane.allow();
        assert!(e.pane.take_said().is_some());
        waited(&mut e.pane, "taken back", |p| !p.loading());
        press(&mut e.pane, KeyCode::Esc);
        assert!(e.screen().contains(no()));
    }

    /// It counts again for the next window: so it is shown.
    #[cfg(unix)]
    #[test]
    fn a_yes_that_cannot_be_taken_out_of_the_file_is_still_one() {
        use std::os::unix::fs::PermissionsExt;
        let mut e = env(Some(TWO), Some(HERE));
        e.allow();
        let mode = |bits| {
            let how = fs::Permissions::from_mode(bits);
            fs::set_permissions(e.conf.path(), how).unwrap();
        };
        mode(0o500);
        press(&mut e.pane, KeyCode::Char('X'));
        waited(&mut e.pane, "tried", |p| !p.loading());
        mode(0o700);
        assert!(e.pane.take_said().is_some());
        assert!(!e.screen().contains(no()));
    }

    /// The look that was on its way knows nothing of the yes taken back.
    #[test]
    fn an_older_look_does_not_bring_a_yes_back() {
        let mut e = env(Some(TWO), Some(HERE));
        e.allow();
        press(&mut e.pane, KeyCode::Char('r'));
        press(&mut e.pane, KeyCode::Char('X'));
        let start = Instant::now();
        while e.pane.yes_rx.is_some() {
            assert!(!e.pane.found().is_some_and(|f| f.allowed));
            assert!(start.elapsed() < Duration::from_secs(30));
            e.pane.tick();
            std::thread::sleep(Duration::from_millis(1));
        }
        waited(&mut e.pane, "taken back", |p| !p.loading());
        assert!(e.screen().contains(no()));
    }

    #[test]
    fn a_yes_can_be_looked_at_again_and_taken_back() {
        let mut e = env(Some(TWO), Some(HERE));
        let not_now = press(&mut e.pane, KeyCode::Char('X'));
        assert!(matches!(not_now, Outcome::Notice(_)), "{not_now:?}");
        e.allow();
        assert_eq!(press(&mut e.pane, KeyCode::Char('v')), Outcome::None);
        let s = e.screen();
        assert!(s.contains("# deploys the app"), "{s}");
        // (there is nothing to allow)
        let again = press(&mut e.pane, KeyCode::Char('a'));
        assert!(matches!(again, Outcome::Notice(_)), "{again:?}");
        press(&mut e.pane, KeyCode::Esc);
        assert_eq!(press(&mut e.pane, KeyCode::Char('X')), Outcome::None);
        waited(&mut e.pane, "taken back", |p| !p.loading());
        assert!(e.screen().contains(no()));
        // the others have nothing to do with it
        press(&mut e.pane, KeyCode::Down);
        let other = press(&mut e.pane, KeyCode::Char('X'));
        assert!(matches!(other, Outcome::Notice(_)), "{other:?}");
        let other = press(&mut e.pane, KeyCode::Char('v'));
        assert!(matches!(other, Outcome::Notice(_)), "{other:?}");
    }

    #[test]
    fn a_broken_file_does_not_take_the_other_one_along() {
        let mut e = env(Some(TWO), Some("[[recipes]]\nname = \n"));
        let s = e.screen();
        assert!(s.contains("TOML") && s.contains("web-1"), "{s}");
        let file = e.folder.path().join(FOLDER_FILE);
        let said = press(&mut e.pane, KeyCode::Enter);
        assert!(matches!(&said, Outcome::Notice(w) if w.contains("TOML")));
        let edit = press(&mut e.pane, KeyCode::Char('e'));
        assert_eq!(edit, Outcome::EditHere(file, 2));
        press(&mut e.pane, KeyCode::Down);
        assert_eq!(chosen(&mut e.pane).1.server, "web-1");
        // the other way round
        let mut e = env(Some("[[recipes]]\nname = \n"), Some(HERE));
        e.allow();
        assert!(e.screen().contains("TOML"));
        assert_eq!(chosen(&mut e.pane).1.server, "web-2");
        press(&mut e.pane, KeyCode::Down);
        assert_eq!(press(&mut e.pane, KeyCode::Char('e')), Outcome::Edit(2));
        // none of one's own yet
        let mut e = env(None, Some(HERE));
        press(&mut e.pane, KeyCode::Down);
        assert_eq!(press(&mut e.pane, KeyCode::Enter), Outcome::Create);
        // one that nobody can read
        let mut e = env(Some(TWO), None);
        fs::create_dir(e.folder.path().join(FOLDER_FILE)).unwrap();
        e.again();
        let s = e.screen();
        assert!(s.contains(FOLDER_FILE) && s.contains("web-1"), "{s}");
        press(&mut e.pane, KeyCode::Home);
        for key in [KeyCode::Enter, KeyCode::Char('e')] {
            let said = press(&mut e.pane, key);
            assert!(matches!(said, Outcome::Notice(_)), "{said:?}");
        }
    }

    #[test]
    fn the_cursor_stays_on_its_recipe_among_two_of_a_name() {
        let mut e = env(Some(TWO), None);
        press(&mut e.pane, KeyCode::Home);
        e.put(HERE);
        e.again();
        // the one above it is new
        assert_eq!(chosen(&mut e.pane).1.server, "web-1");
        press(&mut e.pane, KeyCode::Home);
        e.again();
        assert_eq!(press(&mut e.pane, KeyCode::Enter), Outcome::None, "read it");
    }

    #[cfg(unix)]
    #[test]
    fn a_list_of_yeses_that_others_can_write_counts_for_nothing_and_is_told() {
        use std::os::unix::fs::PermissionsExt;
        let mut e = env(None, Some(HERE));
        e.allow();
        let file = e.conf.path().join("recipe-approvals.toml");
        fs::set_permissions(&file, fs::Permissions::from_mode(0o666)).unwrap();
        e.again();
        let s = e.screen();
        assert!(
            s.contains(no()) && s.contains("recipe-approvals.toml"),
            "{s}"
        );
        // a yes cannot be kept either: that is said, and nothing runs
        press(&mut e.pane, KeyCode::Enter);
        e.screen();
        press(&mut e.pane, KeyCode::Char('a'));
        e.pane.allow();
        waited(&mut e.pane, "refused", |p| !p.loading());
        assert!(e.screen().contains("recipe-approvals.toml"));
        press(&mut e.pane, KeyCode::Esc);
        assert_eq!(press(&mut e.pane, KeyCode::Enter), Outcome::None);
    }
}
