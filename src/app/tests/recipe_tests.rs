//! The deploy recipes in the app (HDIR-571): from the window to the end of a
//! run. The server is a stand-in or this computer, in folders of the test's
//! own; no real `systemctl`, no `recipes.toml` of a person.

use super::super::recipe_glue::Running;
use super::*;
use crate::i18n::Lang;
use crate::remote::RemoteOs;
use crate::testutil::{FakeCmd, fail, ok, session};
use crate::toolwin::Kind;
use std::sync::atomic::AtomicBool;

struct Env {
    _tmp: TempDir,
    cfg: TempDir,
    app: App,
}

fn later(app: &mut App) {
    later_by(app, 1000);
}

fn later_by(app: &mut App, ms: u64) {
    thread_local! {
        static BASE: Instant = Instant::now();
        static MS: std::cell::Cell<u64> = const { std::cell::Cell::new(36_000_000) };
    }
    fn mono() -> Instant {
        BASE.with(|b| *b) + Duration::from_millis(MS.with(|m| m.get()))
    }
    app.mono = mono;
    app.mono_epoch = BASE.with(|b| *b);
    MS.with(|m| m.set(m.get() + ms));
}

/// `recipes` in the config folder, and no server beside the files.
fn alone(config: &str, recipes: &str) -> Env {
    let (tmp, cfg, mut app) = app_with_dir(config);
    if !recipes.is_empty() {
        fs::write(cfg.path().join("recipes.toml"), recipes).unwrap();
    }
    app.palette_settle = Duration::ZERO;
    later(&mut app);
    draw_text(&mut app, 120, 30);
    let _tmp = tmp;
    Env { _tmp, cfg, app }
}

/// The same with `session` in the other panel.
fn with(session: Arc<RemoteSession>, config: &str, recipes: &str) -> Env {
    let mut e = alone(config, recipes);
    e.app.panels[1].location = Location::Remote(session);
    e.app.panels[1].cwd = PathBuf::from("/srv");
    e
}

/// A server that answers `systemctl` with `code`, to a user who is `uid`.
fn server(uid: &'static str, code: i32) -> Arc<FakeCmd> {
    FakeCmd::new(move |a| {
        if a.get(1).is_some_and(|a| a == "-G") {
            return ok("user deploy\nhostname web.example.com\nport 22\n");
        }
        let cmd = crate::testutil::remote_cmd(a).unwrap_or("");
        if cmd.contains("'id' '-u'") {
            ok(&format!("{uid}\n"))
        } else if code != 0 && cmd.contains("'restart'") {
            fail(code, "Job for app.service failed\n")
        } else {
            ok("")
        }
    })
}

fn until(app: &mut App, what: &str, ok: impl Fn(&mut App) -> bool) {
    let start = Instant::now();
    while !ok(app) {
        if start.elapsed() > Duration::from_secs(60) {
            let screen = draw_text(app, 120, 30);
            panic!("{what}: {:?}\n{screen}", app.status);
        }
        app.tick();
        std::thread::sleep(Duration::from_millis(3));
    }
}

fn until_shown(app: &mut App, text: &str) {
    until(app, text, |a| draw_text(a, 120, 30).contains(text));
}

/// The window, on the preview of its first recipe.
fn preview(app: &mut App) {
    app.panel_action(Action::Recipes);
    until(app, "the list", |a| {
        a.recipes.as_ref().is_some_and(|p| !p.loading())
    });
    press(app, KeyCode::Enter);
    planned(app);
}

fn planned(app: &mut App) {
    until(app, "the plan", |a| {
        let shown = a.recipes.as_ref().and_then(|p| p.preview());
        shown.is_some_and(|p| p.plan().is_some())
    });
}

/// Whether a bare Enter cancels the open question.
#[track_caller]
fn red(app: &App) -> bool {
    match &app.dialog {
        Some((Dialog::Choice { selected, .. }, _)) => *selected == 1,
        other => panic!("no question: {other:?}"),
    }
}

/// Enter in the preview and "run" to the question.
fn run(app: &mut App) {
    later(app);
    press(app, KeyCode::Enter);
    assert!(app.dialog.is_some(), "{:?}", app.status);
    later(app);
    if red(app) {
        press(app, KeyCode::Left);
        later(app);
    }
    press(app, KeyCode::Enter);
    assert!(app.dialog.is_none());
    assert!(app.recipe_blocker().is_some(), "{:?}", app.status);
}

fn over(app: &mut App) {
    until(app, "the run is over", |a| a.recipe_blocker().is_none());
}

fn asks(app: &mut App) {
    until(app, "a step has failed", |a| {
        a.recipe_blocker().is_some_and(|(_, _, asking)| asking)
    });
}

fn recipe(steps: &[&str]) -> String {
    let steps: String = (steps.iter())
        .map(|s| format!("[[recipes.steps]]\n{s}\n"))
        .collect();
    format!("[[recipes]]\nname = \"app\"\nserver = \"prod-web\"\n{steps}")
}

const RESTART: &str = "service = \"app\"\naction = \"restart\"";
const SAYS: &str = "run = \"echo built\"\nwhere = \"local\"\ntimeout = \"60s\"";
const FAILS: &str = "run = \"echo secret-output; exit 3\"\nwhere = \"local\"\ntimeout = \"60s\"";

fn long() -> String {
    let sleep = if cfg!(windows) {
        "Start-Sleep 60"
    } else {
        "sleep 60"
    };
    format!("run = \"{sleep}\"\nwhere = \"local\"\ntimeout = \"90s\"")
}

fn restarts(cmd: &FakeCmd) -> usize {
    let sent = cmd.remote_cmds();
    sent.iter().filter(|c| c.contains("'restart'")).count()
}

#[test]
fn the_leader_the_palette_and_f9_open_the_window_and_its_key_closes_it() {
    let mut e = alone("", &recipe(&[SAYS]));
    for c in ['\\', 'x', 'D'] {
        press(&mut e.app, KeyCode::Char(c));
    }
    assert_eq!(e.app.tool_window(), Some(Kind::Recipes));
    until_shown(&mut e.app, "prod-web");
    press(&mut e.app, KeyCode::Esc);
    assert!(e.app.recipes.is_none() && e.app.running);
    press(&mut e.app, KeyCode::F(9));
    pick(&mut e.app, "배포 레시피");
    assert_eq!(e.app.tool_window(), Some(Kind::Recipes));
    e.app.panel_action(Action::Recipes);
    assert!(e.app.recipes.is_none());
    assert!(crate::palette::ORDER.contains(&Action::Recipes));
}

/// What the stand-in editor was called with.
type Opened = Arc<Mutex<Vec<Vec<String>>>>;

fn editor(app: &mut App, writes: Option<String>) -> Opened {
    let opened = Opened::default();
    let o = Arc::clone(&opened);
    app.editor_vars = (None, Some("vi".into()));
    app.editor_runner = Arc::new(move |argv: &[OsString]| {
        let argv: Vec<String> = argv.iter().map(|a| a.to_string_lossy().into()).collect();
        let file = argv.last().unwrap().clone();
        o.lock().unwrap().push(argv);
        if let Some(text) = &writes {
            fs::write(file, text).unwrap();
        }
        Ok(())
    });
    opened
}

#[test]
fn e_opens_the_file_at_the_recipe_and_reads_it_again() {
    let mut e = alone("", &format!("# mine\n{}", recipe(&[SAYS])));
    let now = recipe(&[SAYS]).replace("\"app\"", "\"other\"");
    let opened = editor(&mut e.app, Some(now));
    e.app.panel_action(Action::Recipes);
    until_shown(&mut e.app, "prod-web");
    press(&mut e.app, KeyCode::Char('e'));
    assert!(e.app.has_pending_edit(), "{:?}", e.app.status);
    e.app.run_edit(|f| Ok(f()));
    let argv = opened.lock().unwrap()[0].clone();
    assert!(argv.contains(&"+2".to_string()), "{argv:?}");
    assert!(argv.last().unwrap().ends_with("recipes.toml"), "{argv:?}");
    until_shown(&mut e.app, "other");
    assert_eq!(e.app.tool_window(), Some(Kind::Recipes));
}

#[test]
fn without_a_file_enter_makes_one_that_is_all_comments() {
    let mut e = alone("", "");
    let opened = editor(&mut e.app, None);
    e.app.panel_action(Action::Recipes);
    until_shown(&mut e.app, "아직 없음");
    let file = e.cfg.path().join("recipes.toml");
    press(&mut e.app, KeyCode::Enter);
    assert!(!file.exists(), "made as the editor starts");
    e.app.run_edit(|f| Ok(f()));
    assert_eq!(opened.lock().unwrap().len(), 1);
    let text = fs::read_to_string(&file).unwrap();
    assert_eq!(text, crate::recipe_text::starter());
    until_shown(&mut e.app, "레시피가 없음");
    // the settings were not touched
    assert_eq!(
        fs::read_to_string(e.cfg.path().join("config.toml")).unwrap(),
        ""
    );
}

#[test]
fn a_recipe_runs_to_its_end_after_a_yes() {
    let cmd = server("0", 0);
    let mut e = with(session(Arc::clone(&cmd)), "", &recipe(&[SAYS, RESTART]));
    preview(&mut e.app);
    let s = draw_text(&mut e.app, 120, 30);
    assert!(s.contains("deploy@web.example.com:22"), "{s}");
    later(&mut e.app);
    press(&mut e.app, KeyCode::Enter);
    let text = format!("{:?}", e.app.dialog);
    assert!(text.contains("deploy@web.example.com:22"), "{text}");
    // no is no
    later(&mut e.app);
    press(&mut e.app, KeyCode::Esc);
    assert!(e.app.dialog.is_none() && e.app.recipe_blocker().is_none());
    assert_eq!(restarts(&cmd), 0);
    run(&mut e.app);
    over(&mut e.app);
    assert_eq!(restarts(&cmd), 1);
    let s = draw_text(&mut e.app, 120, 30);
    assert!(s.contains("완료") && !s.contains("실패"), "{s}");
    assert!(e.app.fail_box.is_empty());
    // back to the list, where it can be run again
    press(&mut e.app, KeyCode::Esc);
    // the run that is over is not shown once more
    press(&mut e.app, KeyCode::Esc);
    e.app.panel_action(Action::Recipes);
    until(&mut e.app, "the list", |a| {
        a.recipes.as_ref().is_some_and(|p| !p.loading())
    });
    press(&mut e.app, KeyCode::Enter);
    planned(&mut e.app);
}

/// The records of the journal, newest first.
fn journal(e: &mut Env) -> Vec<crate::journal::Entry> {
    assert!(e.app.flush_journal(Duration::from_secs(600)));
    let now = crate::clock::unix_secs(std::time::SystemTime::now());
    crate::journal::read_report(e.cfg.path(), 30, now).entries
}

/// Each step of a record: its number and kind, what became of it, why.
fn steps(of: &crate::journal::Entry) -> Vec<(String, &str, &str)> {
    (of.items.iter().zip(ends(of)))
        .map(|(i, (end, why))| {
            let n = i.step.unwrap_or_default();
            (format!("{n} {}", i.name.shown()), end, why)
        })
        .collect()
}

/// The only record of the journal.
#[track_caller]
fn the_record(e: &mut Env) -> crate::journal::Entry {
    let mut got = journal(e);
    assert_eq!(got.len(), 1, "{got:#?}");
    got.remove(0)
}

fn ends(of: &crate::journal::Entry) -> Vec<(&str, &str)> {
    (of.items.iter())
        .map(|i| (i.result.as_str(), i.reason.as_deref().unwrap_or_default()))
        .collect()
}

#[test]
fn journal_a_recipe_is_one_record_with_its_steps() {
    let cmd = server("0", 0);
    let mut e = with(session(Arc::clone(&cmd)), "", &recipe(&[SAYS, RESTART]));
    preview(&mut e.app);
    run(&mut e.app);
    over(&mut e.app);
    let got = the_record(&mut e);
    assert_eq!(got.op, crate::journal::Op::Recipe);
    assert_eq!(got.title.as_ref().unwrap().shown(), "app");
    let to = got.dst.as_ref().and_then(|p| p.host.as_deref());
    assert_eq!(to, Some("prod-web"));
    let want = [("1 run_here", "ok", ""), ("2 service", "ok", "")];
    assert_eq!(steps(&got), want.map(|(n, r, w)| (n.to_string(), r, w)));
    assert!(got.items.iter().all(|i| i.no_undo), "{got:#?}");
    // neither the command nor what it said
    let text = fs::read_to_string(crate::journal::file(e.cfg.path())).unwrap();
    assert!(!text.contains("echo") && !text.contains("built"), "{text}");
    // once, however often it is looked at
    for _ in 0..3 {
        e.app.tick();
    }
    press(&mut e.app, KeyCode::Esc);
    e.app.quit_jobs(Duration::from_millis(50), &mut Vec::new());
    the_record(&mut e);
}

/// The record of a run whose second step failed, and `key` was the answer.
fn answered(key: char) -> crate::journal::Entry {
    let steps = recipe(&[SAYS, FAILS, RESTART]);
    let mut e = with(session(server("0", 0)), "", &steps);
    preview(&mut e.app);
    run(&mut e.app);
    asks(&mut e.app);
    press(&mut e.app, KeyCode::Char(key));
    over(&mut e.app);
    e.app.tick();
    the_record(&mut e)
}

/// A command that failed may have done half of its work.
#[test]
fn journal_a_recipe_that_was_stopped_tells_how_far_it_came() {
    let got = answered('x');
    let want = [
        ("ok", ""),
        ("partial", "종료 코드 3"),
        ("failed", "시작하지 않음"),
    ];
    assert_eq!(ends(&got), want);
    let no_undo: Vec<_> = got.items.iter().map(|i| i.no_undo).collect();
    assert_eq!(no_undo, [true, true, false]);
}

#[test]
fn journal_a_step_that_was_passed_over_says_why() {
    let want = [("ok", ""), ("partial", "종료 코드 3 (건너뜀)"), ("ok", "")];
    assert_eq!(ends(&answered('n')), want);
}

/// Nothing of it was done: only the failure log has it.
#[test]
fn journal_a_recipe_that_never_got_to_do_anything_is_not_in_it() {
    let (cmd, moved) = moving("0");
    let mut e = with(session(cmd), "", &recipe(&[RESTART]));
    preview(&mut e.app);
    moved.store(true, std::sync::atomic::Ordering::Relaxed);
    run(&mut e.app);
    asks(&mut e.app);
    press(&mut e.app, KeyCode::Char('x'));
    over(&mut e.app);
    e.app.tick();
    let got = journal(&mut e);
    assert!(got.is_empty(), "{got:#?}");
}

#[test]
fn journal_a_recipe_still_running_as_hdir_ends_is_recorded() {
    let steps = recipe(&[SAYS, &long(), RESTART]);
    let mut e = with(session(server("0", 0)), "", &steps);
    preview(&mut e.app);
    run(&mut e.app);
    until(&mut e.app, "the second step", |a| {
        let r = a.recipe.running.as_ref().unwrap();
        r.job.run().at() == 1 && r.job.run().states()[1] == crate::recipe_run::State::Running
    });
    e.app.quit_jobs(Duration::from_millis(50), &mut Vec::new());
    let want = [
        ("ok", ""),
        ("partial", "끝나기 전에 hdir을 끝냄"),
        ("failed", "시작하지 않음"),
    ];
    assert_eq!(ends(&the_record(&mut e)), want);
}

/// Nobody was there to take in the answer before hdir ended.
#[test]
fn journal_a_recipe_stopped_right_before_the_end_is_recorded() {
    let mut e = with(session(server("0", 0)), "", &recipe(&[SAYS, FAILS]));
    preview(&mut e.app);
    run(&mut e.app);
    asks(&mut e.app);
    press(&mut e.app, KeyCode::Char('x'));
    press(&mut e.app, KeyCode::Esc);
    e.app.quit_jobs(Duration::from_millis(50), &mut Vec::new());
    let want = [("ok", ""), ("partial", "종료 코드 3")];
    assert_eq!(ends(&the_record(&mut e)), want);
}

#[test]
fn journal_a_service_that_never_got_the_terminal_was_not_touched() {
    let mut e = with(session(server("1000", 1)), "", &recipe(&[SAYS, RESTART]));
    preview(&mut e.app);
    run(&mut e.app);
    until(&mut e.app, "the terminal", |a| a.pending_monitor.is_some());
    e.app.pending_monitor = None;
    asks(&mut e.app);
    press(&mut e.app, KeyCode::Char('x'));
    over(&mut e.app);
    e.app.tick();
    let got = the_record(&mut e);
    assert_eq!(ends(&got)[1], ("failed", "터미널에서 실행되지 않음"));
    assert!(!got.items[1].no_undo);
}

#[test]
fn a_production_server_is_asked_about_in_red_with_cancel_first() {
    let cmd = server("0", 0);
    let config = "[[servers]]\nname = \"live\"\nhost = \"prod-web\"\nprod = true\n";
    let text = recipe(&[RESTART]).replace("server =", "confirm = \"prod\"\nserver =");
    let mut e = with(session(Arc::clone(&cmd)), config, &text);
    preview(&mut e.app);
    later(&mut e.app);
    press(&mut e.app, KeyCode::Enter);
    assert!(red(&e.app));
    later(&mut e.app);
    press(&mut e.app, KeyCode::Enter);
    assert!(e.app.recipe_blocker().is_none());
    assert_eq!(restarts(&cmd), 0);
    // the same recipe on a server that is none: no question
    let mut e = with(session(Arc::clone(&cmd)), "", &text);
    preview(&mut e.app);
    later(&mut e.app);
    press(&mut e.app, KeyCode::Enter);
    assert!(e.app.dialog.is_none() && e.app.recipe_blocker().is_some());
    over(&mut e.app);
    assert_eq!(restarts(&cmd), 1);
}

#[test]
fn a_key_out_of_a_paste_starts_nothing() {
    let cmd = server("0", 0);
    let text = recipe(&[RESTART]).replace("server =", "confirm = \"prod\"\nserver =");
    let mut e = with(session(Arc::clone(&cmd)), "", &text);
    preview(&mut e.app);
    later(&mut e.app);
    e.app.burst = true;
    press(&mut e.app, KeyCode::Enter);
    e.app.burst = false;
    assert!(e.app.recipe_blocker().is_none() && e.app.dialog.is_none());
}

#[test]
fn only_a_panel_on_the_very_server_will_do() {
    for (name, port, there) in [
        ("prod-web", None, true),
        ("prod-web", Some(2222), false),
        ("root@prod-web", None, false),
        ("prod-web2", None, false),
    ] {
        let mut s = RemoteSession::new(
            "prod-web".into(),
            session(server("0", 0)).target.clone(),
            RemoteOs::Linux,
            crate::remote::ScpMode::Sftp,
            server("0", 0),
        );
        (s.target.host, s.target.port) = (name.into(), port);
        let mut e = with(Arc::new(s), "", &recipe(&[RESTART]));
        preview(&mut e.app);
        let shown = e.app.recipes.as_ref().and_then(|p| p.preview()).unwrap();
        assert_eq!(shown.server.is_some(), there, "{name} {port:?}");
    }
}

#[test]
fn the_preview_goes_on_by_itself_when_the_server_is_there() {
    let mut e = alone("", &recipe(&[RESTART]));
    preview(&mut e.app);
    let s = draw_text(&mut e.app, 120, 30);
    assert!(s.contains("연결되어 있지 않음"), "{s}");
    // (what Enter would start is a real ssh: only the panel it is for)
    e.app.panels[1].location = Location::Remote(session(server("0", 0)));
    until_shown(&mut e.app, "deploy@web.example.com:22");
    let shown = e.app.recipes.as_ref().and_then(|p| p.preview()).unwrap();
    assert!(shown.server.is_some());
}

#[test]
fn the_values_are_asked_for_first_and_a_bad_one_again() {
    let cmd = server("0", 0);
    let step = "run = 'echo \"$HDIR_VERSION\"'\nwhere = \"local\"\ntimeout = \"60s\"";
    let text = recipe(&[step]).replace("server =", "ask = { version = \"버전\" }\nserver =");
    let mut e = with(session(cmd), "", &text);
    e.app.panel_action(Action::Recipes);
    until_shown(&mut e.app, "prod-web");
    press(&mut e.app, KeyCode::Enter);
    until_shown(&mut e.app, "버전");
    assert!(e.app.plugin_acts.form.is_some());
    // it leads to the preview, and runs nothing
    let s = draw_text(&mut e.app, 120, 30);
    assert!(s.contains("[ 미리보기 ]") && !s.contains("[ 실행 ]"), "{s}");
    assert!(s.contains("Enter 미리보기 버튼으로"), "{s}");
    // nothing typed: the form stays
    press(&mut e.app, KeyCode::Enter);
    later(&mut e.app);
    press(&mut e.app, KeyCode::Enter);
    assert!(e.app.plugin_acts.form.is_some());
    type_str(&mut e.app, "1.2.3");
    for _ in 0..3 {
        if e.app.plugin_acts.form.is_some() {
            later(&mut e.app);
            press(&mut e.app, KeyCode::Enter);
        }
    }
    assert!(e.app.plugin_acts.form.is_none());
    planned(&mut e.app);
    let s = draw_text(&mut e.app, 120, 30);
    assert!(s.contains("1.2.3"), "{s}");
    run(&mut e.app);
    until_shown(&mut e.app, "1.2.3");
    over(&mut e.app);
    // the next time they are there already
    press(&mut e.app, KeyCode::Esc);
    press(&mut e.app, KeyCode::Enter);
    until_shown(&mut e.app, "1.2.3");
    assert!(e.app.plugin_acts.form.is_some());
}

#[test]
fn a_form_goes_with_its_window() {
    let text = recipe(&[SAYS]).replace("server =", "ask = { version = \"버전\" }\nserver =");
    let mut e = alone("", &text);
    e.app.panel_action(Action::Recipes);
    until_shown(&mut e.app, "prod-web");
    press(&mut e.app, KeyCode::Enter);
    assert!(e.app.plugin_acts.form.is_some());
    e.app.recipes = None;
    e.app.tick();
    assert!(e.app.plugin_acts.form.is_none());
}

fn logged(e: &mut Env) -> String {
    let file = crate::failure_log::file(e.cfg.path());
    let start = Instant::now();
    loop {
        match fs::read_to_string(&file) {
            Ok(text) if text.contains("배포 레시피") => return text,
            other => assert!(start.elapsed() < Duration::from_secs(30), "{other:?}"),
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn times_logged(e: &mut Env) -> usize {
    assert!(e.app.failure_log.flush(Duration::from_secs(30)));
    logged(e).matches("배포 레시피 실패").count()
}

#[test]
fn a_failed_step_waits_for_an_answer_and_is_written_down_without_its_output() {
    let cmd = server("0", 0);
    let mut e = with(session(Arc::clone(&cmd)), "", &recipe(&[FAILS, RESTART]));
    preview(&mut e.app);
    run(&mut e.app);
    asks(&mut e.app);
    let s = draw_text(&mut e.app, 120, 30);
    assert!(
        s.contains("secret-output") && s.contains("종료 코드 3"),
        "{s}"
    );
    assert_eq!(restarts(&cmd), 0);
    // the window says it: no box over it
    assert!(e.app.fail_box.is_empty());
    let text = logged(&mut e);
    assert!(text.contains("prod-web"), "{text}");
    for no in ["secret-output", "exit 3", "echo"] {
        assert!(!text.contains(no), "{no}: {text}");
    }
    // once more, then past it
    press(&mut e.app, KeyCode::Char('r'));
    asks(&mut e.app);
    press(&mut e.app, KeyCode::Char('n'));
    over(&mut e.app);
    assert_eq!(restarts(&cmd), 1);
    // not everything was done, and the line says so
    until(&mut e.app, "it is said", |a| a.status.is_some());
    let said = e.app.status.clone().unwrap();
    assert!(said.contains("건너뜀 1"), "{said}");
}

/// Enter held since the list would run the recipe unseen, `n` held would go
/// past every step that fails at once.
#[test]
fn a_held_key_neither_starts_a_run_nor_goes_past_a_failure() {
    let cmd = server("0", 0);
    let text = recipe(&[FAILS, FAILS, RESTART]);
    let text = text.replace("server =", "confirm = \"prod\"\nserver =");
    let mut e = with(session(Arc::clone(&cmd)), "", &text);
    e.app.palette_settle = Duration::from_millis(700);
    preview(&mut e.app);
    let held = |app: &mut App, key: KeyCode| {
        // the first repeat comes late, the others close together
        later_by(app, 500);
        press(app, key);
        for _ in 0..20 {
            later_by(app, 40);
            press(app, key);
            app.tick();
        }
    };
    held(&mut e.app, KeyCode::Enter);
    assert!(e.app.recipe_blocker().is_none(), "nobody has read it yet");
    assert!(e.app.status.is_some(), "it is said");
    // a terminal that tells repeats apart
    later(&mut e.app);
    let mut repeat = KeyEvent::from(KeyCode::Enter);
    repeat.kind = KeyEventKind::Repeat;
    e.app.handle_recipes_key(repeat);
    assert!(e.app.recipe_blocker().is_none());
    later(&mut e.app);
    press(&mut e.app, KeyCode::Enter);
    asks(&mut e.app);
    held(&mut e.app, KeyCode::Char('r'));
    assert!(e.app.recipe_blocker().is_some_and(|(_, _, asking)| asking));
    assert_eq!(times_logged(&mut e), 1, "not tried once more");
    later(&mut e.app);
    press(&mut e.app, KeyCode::Char('r'));
    asks(&mut e.app);
    assert_eq!(times_logged(&mut e), 2);
    held(&mut e.app, KeyCode::Char('n'));
    let run = e.app.recipe.running.as_ref().unwrap().job.run();
    assert_eq!(run.at(), 0);
    later(&mut e.app);
    press(&mut e.app, KeyCode::Char('n'));
    until(&mut e.app, "the second fails", |a| {
        a.recipe.running.as_ref().unwrap().job.run().at() == 1
            && a.recipe_blocker().is_some_and(|(_, _, asking)| asking)
    });
    held(&mut e.app, KeyCode::Char('n'));
    let run = e.app.recipe.running.as_ref().unwrap().job.run();
    assert_eq!(run.at(), 1);
    assert_eq!(restarts(&cmd), 0);
}

#[test]
fn stopping_at_a_failed_step_does_nothing_of_the_rest() {
    let cmd = server("0", 0);
    let mut e = with(session(Arc::clone(&cmd)), "", &recipe(&[FAILS, RESTART]));
    preview(&mut e.app);
    run(&mut e.app);
    asks(&mut e.app);
    press(&mut e.app, KeyCode::Char('x'));
    over(&mut e.app);
    until(&mut e.app, "it is said", |a| a.status.is_some());
    assert_eq!(restarts(&cmd), 0);
    let said = e.app.status.clone().unwrap();
    assert!(said.contains("1단계 실패"), "{said}");
    assert_eq!(times_logged(&mut e), 1);
}

#[test]
fn a_run_goes_on_without_its_window_and_a_failure_gets_a_box() {
    let cmd = server("0", 1);
    let mut e = with(session(Arc::clone(&cmd)), "", &recipe(&[SAYS, RESTART]));
    preview(&mut e.app);
    run(&mut e.app);
    press(&mut e.app, KeyCode::Esc);
    assert!(e.app.recipes.is_none());
    asks(&mut e.app);
    assert_eq!(restarts(&cmd), 1);
    assert!(!e.app.fail_box.is_empty());
    until_shown(&mut e.app, "배포 레시피 실패");
    later(&mut e.app);
    press(&mut e.app, KeyCode::Esc);
    assert!(e.app.fail_box.is_empty());
    // the window shows it again, not the list
    e.app.panel_action(Action::Recipes);
    until_shown(&mut e.app, "app.service");
    press(&mut e.app, KeyCode::Char('n'));
    over(&mut e.app);
}

#[test]
fn a_run_that_ends_with_nobody_looking_leaves_the_list_behind() {
    let cmd = server("0", 0);
    let mut e = with(session(Arc::clone(&cmd)), "", &recipe(&[SAYS, RESTART]));
    preview(&mut e.app);
    run(&mut e.app);
    press(&mut e.app, KeyCode::Esc);
    over(&mut e.app);
    let said = e.app.status.clone().unwrap();
    assert!(
        said.contains("app") && said.contains("2단계 모두 완료"),
        "{said}"
    );
    e.app.panel_action(Action::Recipes);
    until(&mut e.app, "the list", |a| {
        a.recipes.as_ref().is_some_and(|p| !p.loading())
    });
    press(&mut e.app, KeyCode::Enter);
    planned(&mut e.app);
}

#[test]
fn s_stops_after_the_step_and_once_more_asks_to_end_it() {
    let cmd = server("0", 0);
    let steps = [long(), RESTART.into()];
    let steps: Vec<&str> = steps.iter().map(String::as_str).collect();
    let mut e = with(session(Arc::clone(&cmd)), "", &recipe(&steps));
    preview(&mut e.app);
    run(&mut e.app);
    e.app.tick();
    press(&mut e.app, KeyCode::Char('s'));
    assert!(e.app.dialog.is_none());
    later(&mut e.app);
    press(&mut e.app, KeyCode::Char('s'));
    assert!(red(&e.app));
    later(&mut e.app);
    press(&mut e.app, KeyCode::Left);
    later(&mut e.app);
    let began = Instant::now();
    press(&mut e.app, KeyCode::Enter);
    over(&mut e.app);
    assert!(began.elapsed() < Duration::from_secs(30), "it was ended");
    assert_eq!(restarts(&cmd), 0);
    assert!(e.app.fail_box.is_empty(), "the person ended it");
}

/// Stopping was asked for, failing was not.
#[test]
fn a_step_that_fails_after_s_is_written_down_all_the_same() {
    let mut e = with(session(server("0", 0)), "", &recipe(&[FAILS, RESTART]));
    preview(&mut e.app);
    run(&mut e.app);
    // (the step has begun; how it went is read by the next tick)
    e.app.tick();
    press(&mut e.app, KeyCode::Char('s'));
    over(&mut e.app);
    assert!(logged(&mut e).contains("종료 코드 3"));
    assert!(e.app.fail_box.is_empty(), "the window says it");
    // and so is one that was tried once more
    let mut e = with(session(server("0", 0)), "", &recipe(&[FAILS, RESTART]));
    preview(&mut e.app);
    run(&mut e.app);
    asks(&mut e.app);
    press(&mut e.app, KeyCode::Char('r'));
    e.app.tick();
    press(&mut e.app, KeyCode::Char('s'));
    over(&mut e.app);
    assert_eq!(times_logged(&mut e), 2);
}

#[test]
fn a_step_that_was_ended_is_no_failure() {
    let mut e = with(session(server("0", 0)), "", &recipe(&[&long()]));
    preview(&mut e.app);
    run(&mut e.app);
    e.app.tick();
    press(&mut e.app, KeyCode::Esc);
    e.app.end_recipe();
    over(&mut e.app);
    assert!(e.app.fail_box.is_empty());
    assert!(e.app.failure_log.flush(Duration::from_secs(30)));
    let text = fs::read_to_string(crate::failure_log::file(e.cfg.path()));
    assert!(!text.unwrap_or_default().contains("배포 레시피"));
}

#[test]
fn the_status_line_tells_of_a_run_without_its_window() {
    let steps = [SAYS.to_string(), long()];
    let steps: Vec<&str> = steps.iter().map(String::as_str).collect();
    let mut e = with(session(server("0", 0)), "", &recipe(&steps));
    preview(&mut e.app);
    run(&mut e.app);
    press(&mut e.app, KeyCode::Esc);
    until(&mut e.app, "the status", |a| {
        let said = a.status.as_deref().unwrap_or_default();
        said.starts_with("app → prod-web: ")
    });
    e.app.end_recipe();
    over(&mut e.app);
}

/// It comes between two ticks, from a thread of its own.
#[test]
fn what_a_step_writes_is_drawn_while_it_runs() {
    // it writes only when the test says so
    let cmd = if cfg!(windows) {
        "while (!(Test-Path go)) { Start-Sleep -Milliseconds 50 }; echo so-far; Start-Sleep 60"
    } else {
        "while [ ! -e go ]; do sleep 0.05; done; echo so-far; sleep 60"
    };
    let step = format!("run = \"{cmd}\"\nwhere = \"local\"\ntimeout = \"120s\"");
    let mut e = with(session(server("0", 0)), "", &recipe(&[&step]));
    preview(&mut e.app);
    run(&mut e.app);
    e.app.tick_recipes();
    while e.app.tick_recipes() {}
    fs::write(e.cfg.path().join("go"), "").unwrap();
    let start = Instant::now();
    let running = e.app.recipe.running.as_ref().unwrap();
    while running.job.output().count() == 0 {
        assert!(start.elapsed() < Duration::from_secs(60));
        std::thread::sleep(Duration::from_millis(3));
    }
    assert!(e.app.tick_recipes(), "there is something new to draw");
    assert!(!e.app.tick_recipes(), "and now there is not");
    assert!(draw_text(&mut e.app, 120, 30).contains("so-far"));
    e.app.end_recipe();
    over(&mut e.app);
}

#[test]
fn a_connection_that_dropped_after_the_preview_runs_nothing() {
    let cmd = server("0", 0);
    let mut e = with(session(Arc::clone(&cmd)), "", &recipe(&[SAYS, RESTART]));
    preview(&mut e.app);
    later(&mut e.app);
    e.app.panels[1].location.session().unwrap().set_alive(false);
    press(&mut e.app, KeyCode::Enter);
    assert!(e.app.dialog.is_none() && e.app.recipe_blocker().is_none());
    let said = e.app.status.clone().unwrap();
    assert!(said.contains("연결되어 있지 않음"), "{said}");
}

/// The panel beside is on `host` now, and that is what `prod-web` means.
fn moves_to(e: &mut Env, host: &str) -> Arc<FakeCmd> {
    let other = server("0", 0);
    let mut s = Arc::into_inner(session(Arc::clone(&other))).unwrap();
    s.target.host = host.into();
    e.app.panels[1].location = Location::Remote(Arc::new(s));
    let config = format!("[[servers]]\nname = \"prod-web\"\nhost = \"{host}\"\n");
    fs::write(e.cfg.path().join("config.toml"), config).unwrap();
    e.app.settings.config = crate::config::load_config(Some(e.cfg.path())).0;
    other
}

#[test]
fn a_name_that_means_another_server_since_the_preview_runs_nothing() {
    // before the question, and while it is open
    for asked in [false, true] {
        let cmd = server("0", 0);
        let mut e = with(session(Arc::clone(&cmd)), "", &recipe(&[RESTART]));
        preview(&mut e.app);
        later(&mut e.app);
        if asked {
            press(&mut e.app, KeyCode::Enter);
            assert!(e.app.dialog.is_some());
            later(&mut e.app);
        }
        let other = moves_to(&mut e, "elsewhere");
        press(&mut e.app, KeyCode::Enter);
        assert!(e.app.dialog.is_none(), "{asked}");
        assert!(e.app.recipe_blocker().is_none(), "{asked}");
        assert!(e.app.status.is_some(), "it is said");
        // it is shown anew, and that can be run
        planned(&mut e.app);
        run(&mut e.app);
        over(&mut e.app);
        assert_eq!((restarts(&cmd), restarts(&other)), (0, 1), "{asked}");
    }
}

/// A server for `uid` that is at another address once it is told so.
fn moving(uid: &'static str) -> (Arc<FakeCmd>, Arc<AtomicBool>) {
    let moved = Arc::new(AtomicBool::new(false));
    let m = Arc::clone(&moved);
    let cmd = FakeCmd::new(move |a| {
        if a.get(1).is_some_and(|a| a == "-G") {
            let host = match m.load(Ordering::Relaxed) {
                true => "other.example.com",
                false => "web.example.com",
            };
            return ok(&format!("user deploy\nhostname {host}\nport 22\n"));
        }
        ok(&format!("{uid}\n"))
    });
    (cmd, moved)
}

/// The alias of `~/.ssh/config` was turned to another host: the session is
/// the same, its next command would go there.
#[test]
fn an_alias_that_leads_elsewhere_since_the_question_gets_nothing() {
    let (cmd, moved) = moving("0");
    let mut e = with(session(Arc::clone(&cmd)), "", &recipe(&[SAYS, RESTART]));
    preview(&mut e.app);
    later(&mut e.app);
    press(&mut e.app, KeyCode::Enter);
    moved.store(true, Ordering::Relaxed);
    later(&mut e.app);
    press(&mut e.app, KeyCode::Enter);
    asks(&mut e.app);
    let run = e.app.recipe.running.as_ref().unwrap().job.run();
    assert_eq!(run.at(), 1, "what is done here needs no server");
    let s = draw_text(&mut e.app, 120, 30);
    assert!(
        s.contains("other.example.com") && s.contains("web.example.com"),
        "{s}"
    );
    assert_eq!(restarts(&cmd), 0);
    // turned back
    moved.store(false, Ordering::Relaxed);
    later(&mut e.app);
    press(&mut e.app, KeyCode::Char('r'));
    over(&mut e.app);
    assert_eq!(restarts(&cmd), 1);
}

#[test]
fn a_value_that_cannot_be_one_is_asked_for_again() {
    let text = recipe(&[SAYS]).replace("server =", "ask = { version = \"버전\" }\nserver =");
    let mut e = alone("", &text);
    e.app.panel_action(Action::Recipes);
    until_shown(&mut e.app, "prod-web");
    press(&mut e.app, KeyCode::Enter);
    let open = e.app.plugin_acts.form.take().unwrap();
    let super::super::plugin_form_glue::For::Recipe(name, recipe) = open.of else {
        panic!("not the form of a recipe")
    };
    let typed = vec![("version".into(), "1\0".into())];
    e.app.recipe_values(name, recipe, typed);
    assert!(e.app.plugin_acts.form.is_some());
    assert!(e.app.recipes.as_ref().unwrap().preview().is_none());
}

#[test]
fn quitting_waits_for_a_recipe_and_can_end_it() {
    let cmd = server("0", 0);
    let mut e = with(session(cmd), "", &recipe(&[&long()]));
    preview(&mut e.app);
    run(&mut e.app);
    press(&mut e.app, KeyCode::Esc);
    press(&mut e.app, KeyCode::F(10));
    assert!(e.app.running && e.app.quit_block.is_open());
    until_shown(&mut e.app, "배포 레시피");
    e.app.cancel_all_and_quit(Leaving::Cd, Context::Panel);
    until(&mut e.app, "hdir ends", |a| !a.running);
}

#[test]
fn quitting_does_not_wait_for_an_answer_once_all_is_to_end() {
    let mut e = with(session(server("0", 0)), "", &recipe(&[FAILS, RESTART]));
    preview(&mut e.app);
    run(&mut e.app);
    asks(&mut e.app);
    e.app.cancel_all_and_quit(Leaving::Cd, Context::Panel);
    until(&mut e.app, "hdir ends", |a| !a.running);
}

/// The name may lead to another server by now; the question was about this one.
#[test]
fn a_recipe_goes_on_only_where_it_began() {
    let cmd = server("0", 0);
    let mut e = with(session(Arc::clone(&cmd)), "", &recipe(&[FAILS, RESTART]));
    preview(&mut e.app);
    run(&mut e.app);
    asks(&mut e.app);
    e.app.panels[1].location.session().unwrap().set_alive(false);
    let other = server("0", 0);
    let mut s = Arc::into_inner(session(Arc::clone(&other))).unwrap();
    s.target.host = "elsewhere".into();
    e.app.panels[1].location = Location::Remote(Arc::new(s));
    let config = "[[servers]]\nname = \"prod-web\"\nhost = \"elsewhere\"\n";
    fs::write(e.cfg.path().join("config.toml"), config).unwrap();
    e.app.settings.config = crate::config::load_config(Some(e.cfg.path())).0;
    press(&mut e.app, KeyCode::Char('n'));
    assert!(e.app.recipe_blocker().is_some_and(|(_, _, asking)| asking));
    assert_eq!(restarts(&other), 0);
    // the one it began on
    e.app.panels[1].location = Location::Remote(session(Arc::clone(&cmd)));
    press(&mut e.app, KeyCode::Char('n'));
    over(&mut e.app);
    assert_eq!((restarts(&cmd), restarts(&other)), (1, 0));
}

/// The terminal: takes what it is to run and answers with a code.
struct Tty(Mutex<Vec<String>>, Result<i32, String>);

impl crate::launcher::Launcher for Tty {
    fn run(&self, _: &[OsString], _: &Path) -> Result<(), String> {
        unreachable!("the terminal job uses run_shell")
    }
    fn spawn_detached(&self, _: &[OsString], _: &Path) -> Result<(), String> {
        unreachable!("sudo owns the terminal")
    }
    fn wait_key(&self) {}
    fn run_shell(&self, argv: &[OsString], _: &Path) -> Result<i32, String> {
        let argv: Vec<_> = argv.iter().map(|a| a.to_string_lossy()).collect();
        self.0.lock().unwrap().push(argv.join(" "));
        self.1.clone()
    }
    fn wait_key_after(&self, _: i32) {}
}

#[test]
fn a_service_of_the_system_asks_for_the_password_on_the_terminal() {
    for (code, good) in [(0, true), (1, false)] {
        let cmd = server("1000", 0);
        let mut e = with(session(Arc::clone(&cmd)), "", &recipe(&[RESTART, SAYS]));
        let tty = Arc::new(Tty(Mutex::default(), Ok(code)));
        e.app.launcher = tty.clone();
        preview(&mut e.app);
        run(&mut e.app);
        until(&mut e.app, "sudo", |a| a.has_pending_monitor());
        e.app.run_monitor(|f| Ok(f()));
        let ran = tty.0.lock().unwrap().clone();
        assert_eq!(ran.len(), 1);
        // on the server, never on this computer
        assert!(
            ran[0].starts_with("ssh ") && ran[0].contains(" -t ") && ran[0].contains("prod-web"),
            "{ran:?}"
        );
        assert!(
            ran[0].contains("sudo") && ran[0].contains("restart"),
            "{ran:?}"
        );
        if good {
            over(&mut e.app);
        } else {
            asks(&mut e.app);
        }
        assert!(e.app.fail_box.is_empty(), "the window says it");
    }
}

#[test]
fn a_terminal_job_that_is_thrown_away_fails_the_step() {
    let mut e = with(session(server("1000", 0)), "", &recipe(&[RESTART]));
    preview(&mut e.app);
    run(&mut e.app);
    until(&mut e.app, "sudo", |a| a.pending_monitor.is_some());
    e.app.pending_monitor = None;
    asks(&mut e.app);
}

#[test]
fn the_password_waits_for_what_has_the_terminal() {
    let mut e = with(session(server("1000", 0)), "", &recipe(&[RESTART]));
    preview(&mut e.app);
    run(&mut e.app);
    e.app.pending_monitor = Some(MonitorJob {
        label: "another".into(),
        ..Default::default()
    });
    let began = Instant::now();
    while began.elapsed() < Duration::from_millis(500) {
        e.app.tick();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(e.app.pending_monitor.as_ref().unwrap().label, "another");
    e.app.pending_monitor = None;
    until(&mut e.app, "sudo", |a| {
        let job = a.pending_monitor.as_ref();
        job.is_some_and(|j| j.label.contains("prod-web"))
    });
}

#[test]
fn what_still_waits_for_the_terminal_can_be_ended() {
    let mut e = with(session(server("1000", 0)), "", &recipe(&[RESTART]));
    preview(&mut e.app);
    run(&mut e.app);
    until(&mut e.app, "sudo", |a| a.pending_monitor.is_some());
    e.app.cancel_all_and_quit(Leaving::Cd, Context::Panel);
    until(&mut e.app, "hdir ends", |a| !a.running);
    assert!(e.app.pending_monitor.is_none(), "it never runs");
    // behind that of another: only its own is taken back
    let mut e = with(session(server("1000", 0)), "", &recipe(&[RESTART]));
    preview(&mut e.app);
    run(&mut e.app);
    e.app.pending_monitor = Some(MonitorJob {
        label: "another".into(),
        ..Default::default()
    });
    until(&mut e.app, "its turn", |a| {
        a.recipe
            .running
            .as_ref()
            .is_some_and(Running::waits_in_line)
    });
    e.app.end_recipe();
    over(&mut e.app);
    assert_eq!(e.app.pending_monitor.as_ref().unwrap().label, "another");
}

/// Ended while the server is asked who the user is: "not known" must not lead
/// to `sudo` on the terminal afterwards.
#[test]
fn a_service_that_was_ended_early_never_gets_the_terminal() {
    for quit in [false, true] {
        let gate = Arc::new((AtomicBool::new(false), AtomicBool::new(false)));
        let g = Arc::clone(&gate);
        let cmd = FakeCmd::new(move |a| {
            if crate::testutil::remote_cmd(a).is_some_and(|c| c.contains("'id' '-u'")) {
                g.0.store(true, Ordering::Relaxed);
                let start = Instant::now();
                while !g.1.load(Ordering::Relaxed) && start.elapsed().as_secs() < 60 {
                    std::thread::sleep(Duration::from_millis(2));
                }
                let mut ended = fail(1, "");
                ended.code = None;
                return ended;
            }
            ok("user deploy\nhostname web.example.com\nport 22\n")
        });
        let mut e = with(session(cmd), "", &recipe(&[RESTART]));
        preview(&mut e.app);
        run(&mut e.app);
        until(&mut e.app, "id", |_| gate.0.load(Ordering::Relaxed));
        if quit {
            e.app.cancel_all_and_quit(Leaving::Cd, Context::Panel);
        } else {
            e.app.end_recipe();
        }
        gate.1.store(true, Ordering::Relaxed);
        until(&mut e.app, "the end", |a| {
            assert!(a.pending_monitor.is_none(), "sudo would run now");
            a.recipe_blocker().is_none() && (!quit || !a.running)
        });
    }
}

/// What is being typed elsewhere would go into the box for the password.
#[test]
fn sudo_takes_the_terminal_from_someone_at_work_only_after_a_yes() {
    for (leave, yes) in [
        (KeyCode::Esc, true),
        (KeyCode::Esc, false),
        (KeyCode::Tab, true),
    ] {
        let cmd = server("1000", 0);
        let steps = recipe(&[SAYS, RESTART, RESTART]);
        let mut e = with(session(Arc::clone(&cmd)), "", &steps);
        e.app.launcher = Arc::new(Tty(Mutex::default(), Ok(0)));
        e.app.ask_idle = Some(Duration::from_secs(1));
        preview(&mut e.app);
        run(&mut e.app);
        press(&mut e.app, leave);
        // not over something else that has the keys
        e.app.cmdline = Some(CmdLine::default());
        until(&mut e.app, "its turn", |a| {
            let r = a.recipe.running.as_ref();
            r.is_some_and(Running::waits_in_line)
        });
        let said = e.app.status.clone().unwrap_or_default();
        assert!(said.contains("sudo"), "{said}");
        later(&mut e.app);
        for _ in 0..10 {
            e.app.tick();
        }
        assert!(e.app.dialog.is_none() && e.app.pending_monitor.is_none());
        e.app.cmdline = None;
        // nor while keys are coming
        press(&mut e.app, KeyCode::Down);
        for _ in 0..10 {
            e.app.tick();
        }
        assert!(e.app.dialog.is_none());
        later(&mut e.app);
        until(&mut e.app, "the question", |a| a.dialog.is_some());
        assert!(e.app.pending_monitor.is_none());
        assert!(draw_text(&mut e.app, 120, 30).contains("sudo"));
        later(&mut e.app);
        if yes {
            press(&mut e.app, KeyCode::Enter);
            until(&mut e.app, "sudo", |a| a.pending_monitor.is_some());
            assert!(e.app.dialog.is_none());
            // a yes is for one step
            e.app.run_monitor(|f| Ok(f()));
            later(&mut e.app);
            until(&mut e.app, "the next question", |a| a.dialog.is_some());
            assert!(e.app.pending_monitor.is_none());
        } else {
            press(&mut e.app, KeyCode::Esc);
            asks(&mut e.app);
            assert!(e.app.pending_monitor.is_none());
        }
    }
}

/// The answer may come long after the server was looked at.
#[test]
fn sudo_that_waited_for_a_yes_goes_only_to_the_server_of_the_question() {
    let (cmd, moved) = moving("1000");
    let mut e = with(session(cmd), "", &recipe(&[RESTART]));
    e.app.ask_idle = Some(Duration::from_secs(1));
    preview(&mut e.app);
    run(&mut e.app);
    press(&mut e.app, KeyCode::Esc);
    until(&mut e.app, "its turn", |a| {
        let r = a.recipe.running.as_ref();
        r.is_some_and(Running::waits_in_line)
    });
    // who quits now is told what it waits for
    let (what, _, asking) = e.app.recipe_blocker().unwrap();
    assert!(what.contains("sudo") && !asking, "{what}");
    later(&mut e.app);
    until(&mut e.app, "the question", |a| a.dialog.is_some());
    moved.store(true, Ordering::Relaxed);
    later(&mut e.app);
    press(&mut e.app, KeyCode::Enter);
    until(&mut e.app, "the step fails", |a| {
        assert!(a.pending_monitor.is_none(), "sudo on another server");
        a.recipe_blocker().is_some_and(|(_, _, asking)| asking)
    });
    let said = e.app.status.clone().unwrap();
    assert!(said.contains("other.example.com"), "{said}");
}

#[test]
fn a_job_that_runs_comes_first() {
    let mut e = with(session(server("0", 0)), "", &recipe(&[RESTART]));
    preview(&mut e.app);
    let from = e.app.panels[0].cwd.join("f.txt");
    let to = e.app.panels[0].cwd.join("adir");
    let expect = vec![(from.clone(), SrcKind::File)];
    e.app.put_local(JobKind::Copy, vec![from], to, expect);
    assert!(e.app.job.is_some());
    later(&mut e.app);
    press(&mut e.app, KeyCode::Enter);
    assert!(e.app.dialog.is_none() && e.app.recipe_blocker().is_none());
    wait_job(&mut e.app);
    run(&mut e.app);
    over(&mut e.app);
}

#[test]
fn the_last_step_opens_the_log_beside_the_files() {
    let log = "log = { path = \"/var/log/app.log\" }";
    let mut e = with(session(server("0", 0)), "", &recipe(&[SAYS, log]));
    preview(&mut e.app);
    run(&mut e.app);
    until(&mut e.app, "the log", |a| a.follow.is_some());
    over(&mut e.app);
    assert!(e.app.recipes.is_none());
    let f = e.app.follow.as_ref().unwrap();
    assert!(f.focused && f.path == Path::new("/var/log/app.log"));
    // the keys stay where they are
    let mut e = with(session(server("0", 0)), "", &recipe(&[SAYS, log]));
    preview(&mut e.app);
    run(&mut e.app);
    press(&mut e.app, KeyCode::Tab);
    until(&mut e.app, "the log", |a| a.follow.is_some());
    assert!(!e.app.follow.as_ref().unwrap().focused);
    // with the window closed nothing takes the place of what is there
    let mut e = with(session(server("0", 0)), "", &recipe(&[SAYS, log]));
    preview(&mut e.app);
    run(&mut e.app);
    press(&mut e.app, KeyCode::Esc);
    over(&mut e.app);
    assert!(e.app.follow.is_none());
}

/// Real `sh`, tar and files; the server is a folder of this computer.
/// The value of a secret is on no screen and in no file.
#[cfg(unix)]
mod secrets {
    use super::*;

    const VALUE: &str = "q7-secret-value";

    fn start(steps: &[&str]) -> (Env, TempDir) {
        let there = tempfile::tempdir().unwrap();
        let session = crate::testutil::local_session(there.path());
        let mut e = with(session, "", &recipe(steps));
        e.app.recipe.env = Some(|name| (name == "TOKEN").then(|| VALUE.into()));
        (e, there)
    }

    fn nowhere(e: &mut Env) {
        let s = draw_text(&mut e.app, 120, 30);
        assert!(!s.contains("q7-"), "{s}");
        let mut left = vec![e.cfg.path().to_path_buf()];
        let mut files = 0;
        while let Some(at) = left.pop() {
            if at.is_dir() {
                left.extend(fs::read_dir(at).unwrap().map(|f| f.unwrap().path()));
            } else {
                files += 1;
                let has = String::from_utf8_lossy(&fs::read(&at).unwrap()).into_owned();
                assert!(!has.contains("q7-"), "{at:?} {has}");
            }
        }
        assert!(files > 0);
    }

    #[test]
    fn a_secret_reaches_the_command_and_nothing_else() {
        let run = |place: &str, end: &str| {
            format!(
                "run = 'echo \"got $TOKEN\"; test \"${{#TOKEN}}\" = 15 || exit 9; echo \"$TOKEN\" >&2; {end}'\nwhere = \"{place}\"\ntimeout = \"60s\"\nsecret = [\"TOKEN\"]"
            )
        };
        for place in ["local", "remote"] {
            let (fine, fails) = (run(place, "true"), run(place, "exit 7"));
            let (mut e, _t) = start(&[&fine, &fails]);
            preview(&mut e.app);
            nowhere(&mut e);
            run_it(&mut e);
            let s = draw_text(&mut e.app, 120, 30);
            assert!(s.contains("got ***") && s.contains('7'), "{place}\n{s}");
            nowhere(&mut e);
            press(&mut e.app, KeyCode::Char('x'));
            over(&mut e.app);
            e.app.tick();
            nowhere(&mut e);
        }
    }

    /// The window that the last step opens is of the run too.
    #[test]
    fn a_secret_in_the_log_that_is_followed_is_blotted_out() {
        let t = tempfile::tempdir().unwrap();
        let at = t.path().join("app.log");
        let at = at.display();
        let first = format!(
            "run = 'echo \"got $TOKEN\" > {at}'\nwhere = \"local\"\ntimeout = \"60s\"\nsecret = [\"TOKEN\"]"
        );
        let (mut e, _t) = start(&[&first, &format!("log = {{ path = \"{at}\" }}")]);
        preview(&mut e.app);
        super::run(&mut e.app);
        until(&mut e.app, "the log", |app| {
            let lines = app.follow.as_ref().map(|f| f.core.texts());
            lines.is_some_and(|l| l.iter().any(|l| l.contains("got")))
        });
        let f = e.app.follow.as_ref().unwrap();
        assert!(
            f.core.texts().contains(&"got ***".to_string()),
            "{:?}",
            f.core.texts()
        );
        nowhere(&mut e);
    }

    fn run_it(e: &mut Env) {
        super::run(&mut e.app);
        asks(&mut e.app);
    }

    #[test]
    fn without_its_value_nothing_is_started() {
        let first = "run = 'touch made'\nwhere = \"local\"\ntimeout = \"60s\"";
        let then = "run = 'x'\nwhere = \"remote\"\ntimeout = \"60s\"\nsecret = [\"NOT_SET\"]";
        let (mut e, _t) = start(&[first, then]);
        preview(&mut e.app);
        let s = draw_text(&mut e.app, 120, 30);
        assert!(s.contains("NOT_SET"), "{s}");
        later(&mut e.app);
        press(&mut e.app, KeyCode::Enter);
        assert!(e.app.dialog.is_none() && e.app.recipe_blocker().is_none());
        let said = e.app.status.as_deref().unwrap_or("");
        assert!(said.contains("NOT_SET"), "{said}");
        assert!(!e.cfg.path().join("made").exists());
    }
}

/// A folder that is brought into line with one of the server: both in folders
/// of the test's own, with a program of its own in the place of rsync.
#[cfg(unix)]
mod syncs {
    use super::*;
    use crate::testutil::program;

    /// The program counts what stands in `gone`, and deletes nothing: it
    /// writes into `ran` what it was told.
    fn start(recipes: impl Fn(&str) -> String) -> (Env, TempDir) {
        let t = tempfile::tempdir().unwrap();
        let at = |name: &str| t.path().join(name);
        fs::create_dir_all(at("server/www")).unwrap();
        let text = format!(
            "cd '{}' || exit 9\ncase \"$*\" in\n--version) echo 'rsync  version 3.2.7';;\n\
*' -n '*) while read -r n; do [ ! -e \"server/www/$n\" ] || echo \"@@*deleting  |0|$n\"; done < gone;;\n\
*) echo \"$*\" >> ran; [ ! -e late ] || {{ echo late.jpg >> gone; cp late server/www/late.jpg; }};;\nesac\n",
            t.path().display()
        );
        program(&at("rsync"), &text);
        let version = "echo 'rsync  version 3.2.7'";
        crate::testutil::server_program(&at("server"), "rsync", version);
        gone(&t, &["one", "two"]);
        let session = crate::testutil::local_session(&at("server"));
        let to = at("server/www");
        let mut e = with(session, "", &recipes(&to.to_string_lossy()));
        fs::create_dir(e.cfg.path().join("dist")).unwrap();
        fs::write(e.cfg.path().join("dist/a"), "a").unwrap();
        e.app.recipe.rsync = Some(at("rsync").into());
        (e, t)
    }

    fn step(to: &str) -> String {
        format!("sync = \"dist\"\nto = \"{to}\"\ndelete = true")
    }

    fn quiet(to: &str) -> String {
        recipe(&[&step(to)]).replacen("server =", "confirm = \"prod\"\nserver =", 1)
    }

    fn gone(t: &TempDir, names: &[&str]) {
        fs::write(t.path().join("gone"), names.join("\n") + "\n").unwrap();
        for name in names {
            fs::write(t.path().join("server/www").join(name), "").unwrap();
        }
    }

    fn left(t: &TempDir) -> usize {
        fs::read_dir(t.path().join("server/www")).unwrap().count()
    }

    fn ran(t: &TempDir) -> String {
        fs::read_to_string(t.path().join("ran")).unwrap_or_default()
    }

    #[test]
    fn what_is_deleted_is_asked_about_in_red_also_where_nothing_else_is() {
        let (mut e, t) = start(quiet);
        preview(&mut e.app);
        let s = draw_text(&mut e.app, 120, 30);
        assert!(s.contains("서버에서 지움: 2개") && s.contains("two"), "{s}");
        later(&mut e.app);
        press(&mut e.app, KeyCode::Enter);
        assert!(red(&e.app));
        let s = draw_text(&mut e.app, 120, 30);
        assert!(s.contains("서버에서 2개를 지움"), "{s}");
        later(&mut e.app);
        press(&mut e.app, KeyCode::Enter);
        assert!(e.app.dialog.is_none() && e.app.recipe_blocker().is_none());
        assert_eq!(ran(&t), "");
        run(&mut e.app);
        over(&mut e.app);
        assert_eq!((ran(&t).lines().count(), left(&t)), (1, 0));
        let of = the_record(&mut e);
        assert_eq!(steps(&of)[0].0, "1 sync");
        assert!(of.items[0].no_undo);
        // with nothing to delete there is nothing to ask
        let (mut e, t) = start(quiet);
        fs::write(t.path().join("gone"), "").unwrap();
        preview(&mut e.app);
        later(&mut e.app);
        press(&mut e.app, KeyCode::Enter);
        assert!(e.app.dialog.is_none());
        over(&mut e.app);
        assert!(
            !ran(&t).is_empty() && !ran(&t).contains("delete"),
            "{}",
            ran(&t)
        );
    }

    #[test]
    fn something_new_to_delete_is_asked_about_on_the_way() {
        for yes in [true, false] {
            let (mut e, t) = start(|to| recipe(&[&step(to)]));
            preview(&mut e.app);
            gone(&t, &["one", "two", "late.txt"]);
            run(&mut e.app);
            until(&mut e.app, "the question", |a| a.dialog.is_some());
            assert!(red(&e.app));
            let dialog = e.app.dialog.as_ref().map(|(d, _)| d);
            assert!(matches!(dialog, Some(Dialog::Choice { danger: true, .. })));
            let s = draw_text(&mut e.app, 120, 30);
            assert!(s.contains("late.txt") && s.contains("3개"), "{s}");
            assert!(!s.contains("  one"), "{s}");
            // put off, and asked again
            later(&mut e.app);
            press(&mut e.app, KeyCode::Esc);
            assert!(e.app.dialog.is_none() && e.app.recipe_blocker().is_some());
            for _ in 0..5 {
                e.app.tick();
            }
            assert!(e.app.dialog.is_none());
            later(&mut e.app);
            press(&mut e.app, KeyCode::Enter);
            assert!(red(&e.app));
            assert_eq!(ran(&t), "");
            later(&mut e.app);
            if yes {
                press(&mut e.app, KeyCode::Left);
                later(&mut e.app);
            }
            press(&mut e.app, KeyCode::Enter);
            over(&mut e.app);
            assert_eq!(
                (ran(&t).is_empty(), left(&t)),
                if yes { (false, 0) } else { (true, 3) }
            );
        }
    }

    #[test]
    fn what_came_while_it_was_sent_is_said_to_be_there_still() {
        let (mut e, t) = start(quiet);
        fs::write(t.path().join("late"), "").unwrap();
        preview(&mut e.app);
        run(&mut e.app);
        over(&mut e.app);
        assert_eq!(left(&t), 1);
        let s = draw_text(&mut e.app, 120, 30);
        assert!(
            s.contains("서버에 남김 1개") && s.contains("late.jpg"),
            "{s}"
        );
    }

    /// The plan was made anew while the question stood there.
    #[test]
    fn a_yes_is_for_what_the_question_was_about() {
        let (mut e, t) = start(quiet);
        preview(&mut e.app);
        later(&mut e.app);
        press(&mut e.app, KeyCode::Enter);
        assert!(red(&e.app));
        gone(&t, &["one", "two", "late.txt"]);
        let asked = e.app.dialog.take();
        e.app.show_recipe_again();
        planned(&mut e.app);
        e.app.dialog = asked;
        later(&mut e.app);
        press(&mut e.app, KeyCode::Left);
        later(&mut e.app);
        press(&mut e.app, KeyCode::Enter);
        for _ in 0..50 {
            e.app.tick();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!((ran(&t).len(), left(&t)), (0, 3));
        assert!(e.app.recipe_blocker().is_none(), "{:?}", e.app.status);
    }
}

#[cfg(unix)]
mod copies {
    use super::*;

    /// The app, and the folder that a copy goes to.
    fn here(steps: impl Fn(&str) -> Vec<String>) -> (Env, TempDir, PathBuf) {
        let there = tempfile::tempdir().unwrap();
        let to = there.path().join("releases");
        fs::create_dir(&to).unwrap();
        let steps = steps(to.to_str().unwrap());
        let steps: Vec<&str> = steps.iter().map(String::as_str).collect();
        let session = crate::testutil::local_session(there.path());
        let mut e = with(session, "", &recipe(&steps));
        e.app.panels[1].cwd = to.clone();
        fs::write(e.cfg.path().join("app-1.jar"), "new").unwrap();
        (e, there, to)
    }

    fn copy(to: &str) -> String {
        format!("copy = \"app-*.jar\"\nto = \"{to}\"")
    }

    fn link(to: &str) -> String {
        let command = format!("cd \"{to}\" && ln -s \"$HDIR_FILE\" app.jar");
        format!("run = '{command}'\nwhere = \"remote\"\ntimeout = \"60s\"")
    }

    #[test]
    fn the_file_is_sent_and_the_next_step_knows_its_name() {
        let (mut e, _t, to) = here(|to| vec![copy(to), link(to)]);
        preview(&mut e.app);
        run(&mut e.app);
        over(&mut e.app);
        assert_eq!(fs::read_to_string(to.join("app.jar")).unwrap(), "new");
        assert!(e.app.fail_box.is_empty(), "{:?}", e.app.status);
        // the files have a record of their own, with what an undo needs
        let got = journal(&mut e);
        let ops: Vec<_> = got.iter().map(|e| e.op).collect();
        assert_eq!(ops, [crate::journal::Op::Recipe, crate::journal::Op::Copy]);
        let want = [("1 copy", "ok", ""), ("2 run", "ok", "")];
        assert_eq!(steps(&got[0]), want.map(|(n, r, w)| (n.to_string(), r, w)));
        assert!(!got[0].items[0].no_undo && got[0].items[1].no_undo);
    }

    /// (HDIR-585) An uploaded file is known as any upload is: what replaced
    /// another stays.
    #[test]
    fn the_record_of_a_sent_file_can_be_undone_like_any_upload() {
        for replaces in [false, true] {
            let (mut e, _t, to) = here(|to| vec![copy(to)]);
            if replaces {
                fs::write(to.join("app-1.jar"), "old").unwrap();
            }
            preview(&mut e.app);
            run(&mut e.app);
            if replaces {
                wait_dialog(&mut e.app);
                press(&mut e.app, KeyCode::Char('o'));
            }
            over(&mut e.app);
            let got = journal(&mut e);
            let sent = got.iter().find(|e| e.op == crate::journal::Op::Copy);
            let sent = sent.expect("a copy record");
            assert!(sent.items[0].ino.is_some(), "{sent:?}");
            assert_eq!(sent.items[0].overwritten, replaces);
            use crate::journal_undo::{State, state};
            let want = if replaces {
                State::Cannot
            } else {
                State::CanUndo
            };
            assert_eq!(state(sent, true), want);
        }
    }

    #[test]
    fn a_file_that_is_skipped_stops_the_recipe() {
        let (mut e, _t, to) = here(|to| vec![copy(to), link(to)]);
        fs::write(to.join("app-1.jar"), "old").unwrap();
        preview(&mut e.app);
        run(&mut e.app);
        wait_dialog(&mut e.app);
        press(&mut e.app, KeyCode::Char('s'));
        asks(&mut e.app);
        assert_eq!(fs::read_to_string(to.join("app-1.jar")).unwrap(), "old");
        assert!(!to.join("app.jar").exists(), "the next step did not run");
        // the second time it is overwritten, and the recipe goes on
        press(&mut e.app, KeyCode::Char('r'));
        wait_dialog(&mut e.app);
        press(&mut e.app, KeyCode::Char('o'));
        over(&mut e.app);
        assert_eq!(fs::read_to_string(to.join("app.jar")).unwrap(), "new");
    }

    #[test]
    fn a_copy_that_is_cancelled_in_the_job_list_fails_the_step() {
        let (mut e, _t, to) = here(|to| vec![copy(to), link(to)]);
        fs::write(to.join("app-1.jar"), "old").unwrap();
        preview(&mut e.app);
        run(&mut e.app);
        wait_dialog(&mut e.app);
        e.app.dialog = None;
        let id = e.app.job.as_ref().unwrap().id;
        e.app.cancel_job_by_id(id);
        asks(&mut e.app);
        assert!(!to.join("app.jar").exists());
    }

    /// `to` has the second of two files already.
    fn half_there() -> (Env, TempDir, PathBuf) {
        let (e, t, to) = here(|to| vec![format!("{}\nmany = true", copy(to))]);
        fs::write(e.cfg.path().join("app-2.jar"), "new").unwrap();
        fs::write(to.join("app-2.jar"), "old").unwrap();
        (e, t, to)
    }

    #[test]
    fn journal_a_copy_that_sent_a_part_is_partly_done() {
        let (mut e, _t, to) = half_there();
        preview(&mut e.app);
        run(&mut e.app);
        wait_dialog(&mut e.app);
        press(&mut e.app, KeyCode::Char('s'));
        asks(&mut e.app);
        assert_eq!(fs::read_to_string(to.join("app-1.jar")).unwrap(), "new");
        assert_eq!(fs::read_to_string(to.join("app-2.jar")).unwrap(), "old");
        press(&mut e.app, KeyCode::Char('x'));
        e.app.tick();
        let got = journal(&mut e);
        let ops: Vec<_> = got.iter().map(|e| e.op).collect();
        assert_eq!(ops, [crate::journal::Op::Recipe, crate::journal::Op::Copy]);
        assert_eq!(ends(&got[0])[0].0, "partial");
    }

    #[test]
    fn journal_a_copy_that_sent_nothing_did_nothing() {
        let (mut e, _t, to) = here(|to| vec![copy(to)]);
        fs::write(to.join("app-1.jar"), "old").unwrap();
        preview(&mut e.app);
        run(&mut e.app);
        wait_dialog(&mut e.app);
        press(&mut e.app, KeyCode::Char('s'));
        asks(&mut e.app);
        press(&mut e.app, KeyCode::Char('x'));
        e.app.tick();
        assert!(e.app.recipe_blocker().is_none());
        assert!(journal(&mut e).is_empty());
    }

    /// hdir ends while the copy is under way: the run is there if the copy is.
    #[test]
    fn journal_a_copy_cut_short_by_the_end_of_hdir_is_in_both_records_or_none() {
        for wait in [Duration::ZERO, Duration::from_secs(60)] {
            let (mut e, _t, _to) = half_there();
            preview(&mut e.app);
            run(&mut e.app);
            wait_dialog(&mut e.app);
            e.app.dialog = None;
            e.app.quit_jobs(wait, &mut Vec::new());
            let got = journal(&mut e);
            let of = |op| got.iter().find(|e| e.op == op);
            let run = of(crate::journal::Op::Recipe);
            let copied = of(crate::journal::Op::Copy).is_some();
            assert_eq!(run.is_some(), copied, "{wait:?}: {got:#?}");
            assert!(run.is_none_or(|r| ends(r)[0].0 == "partial"));
        }
    }

    #[test]
    fn ending_the_step_ends_its_copy() {
        let (mut e, _t, to) = here(|to| vec![copy(to), link(to)]);
        fs::write(to.join("app-1.jar"), "old").unwrap();
        preview(&mut e.app);
        run(&mut e.app);
        wait_dialog(&mut e.app);
        e.app.dialog = None;
        e.app.end_recipe();
        over(&mut e.app);
        assert!(e.app.job.is_none(), "the copy is over too");
        assert_eq!(fs::read_to_string(to.join("app-1.jar")).unwrap(), "old");
        assert!(!to.join("app.jar").exists());
    }

    #[test]
    fn a_file_that_is_no_more_what_was_shown_is_not_sent() {
        let (mut e, _t, to) = here(|to| vec![copy(to)]);
        preview(&mut e.app);
        fs::write(e.cfg.path().join("app-1.jar"), "another one").unwrap();
        run(&mut e.app);
        asks(&mut e.app);
        assert!(!to.join("app-1.jar").exists());
    }

    #[test]
    fn a_dropped_connection_is_taken_up_again_for_the_next_try() {
        let (mut e, t, to) = here(|to| {
            let once = "run = 'test -e there || { touch there; exit 1; }'";
            vec![
                format!("{once}\nwhere = \"remote\"\ntimeout = \"60s\""),
                copy(to),
            ]
        });
        preview(&mut e.app);
        run(&mut e.app);
        asks(&mut e.app);
        let old = e.app.panels[1].location.session().unwrap().clone();
        old.set_alive(false);
        press(&mut e.app, KeyCode::Char('r'));
        assert!(e.app.recipe_blocker().unwrap().2, "it still waits");
        let said = e.app.status.clone().unwrap_or_default();
        assert!(said.contains("연결"), "{said}");
        let new = crate::testutil::local_session(t.path());
        e.app.panels[1].location = Location::Remote(new);
        press(&mut e.app, KeyCode::Char('r'));
        over(&mut e.app);
        assert_eq!(fs::read_to_string(to.join("app-1.jar")).unwrap(), "new");
    }
}

const ASKS: &str = "confirm = \"DB를 옮겼나요?\"";

/// Up to the question of a step.
fn to_the_question(app: &mut App) {
    until(app, "the question", |a| a.dialog.is_some());
    let s = draw_text(app, 120, 30);
    assert!(s.contains("DB를 옮겼나요?"), "{s}");
    assert!(red(app), "a bare Enter does not go on");
}

fn waiting(app: &App) -> bool {
    app.recipe_blocker().is_some_and(|(_, _, asking)| asking)
}

#[test]
fn a_question_between_two_steps_waits_for_a_yes() {
    let cmd = server("0", 0);
    let mut e = with(session(Arc::clone(&cmd)), "", &recipe(&[ASKS, RESTART]));
    preview(&mut e.app);
    run(&mut e.app);
    to_the_question(&mut e.app);
    assert!(waiting(&e.app));
    for _ in 0..10 {
        e.app.tick();
    }
    assert_eq!(restarts(&cmd), 0);
    later(&mut e.app);
    press(&mut e.app, KeyCode::Char('y'));
    assert_eq!(restarts(&cmd), 0, "y only moves");
    later(&mut e.app);
    press(&mut e.app, KeyCode::Enter);
    assert!(e.app.dialog.is_none());
    over(&mut e.app);
    assert_eq!(restarts(&cmd), 1);
    let got = the_record(&mut e);
    let want = [("1 confirm", "ok", ""), ("2 service", "ok", "")];
    assert_eq!(steps(&got), want.map(|(n, r, w)| (n.to_string(), r, w)));
    let no_undo: Vec<bool> = got.items.iter().map(|i| i.no_undo).collect();
    assert_eq!(no_undo, [false, true]);
    // what was asked may have a value in it
    let text = fs::read_to_string(crate::journal::file(e.cfg.path())).unwrap();
    assert!(!text.contains("DB"), "{text}");
}

#[test]
fn a_no_to_the_question_ends_the_run_and_is_no_failure() {
    let cmd = server("0", 0);
    let steps = recipe(&[SAYS, ASKS, RESTART]);
    let mut e = with(session(Arc::clone(&cmd)), "", &steps);
    preview(&mut e.app);
    run(&mut e.app);
    to_the_question(&mut e.app);
    later(&mut e.app);
    press(&mut e.app, KeyCode::Enter);
    over(&mut e.app);
    assert_eq!(restarts(&cmd), 0);
    assert!(e.app.dialog.is_none() && e.app.fail_box.is_empty());
    let log = fs::read_to_string(e.cfg.path().join("failures.jsonl")).unwrap_or_default();
    assert_eq!(log, "");
    let s = draw_text(&mut e.app, 120, 30);
    assert!(!s.contains("실패"), "{s}");
    let got = the_record(&mut e);
    let ends: Vec<_> = steps_of(&got);
    assert_eq!(ends, ["ok", "failed", "failed"]);
}

fn steps_of(of: &crate::journal::Entry) -> Vec<&str> {
    ends(of).into_iter().map(|(end, _)| end).collect()
}

#[test]
fn a_question_can_be_put_off_and_asked_again() {
    let cmd = server("0", 0);
    let mut e = with(session(Arc::clone(&cmd)), "", &recipe(&[ASKS, RESTART]));
    preview(&mut e.app);
    run(&mut e.app);
    to_the_question(&mut e.app);
    later(&mut e.app);
    press(&mut e.app, KeyCode::Esc);
    assert!(e.app.dialog.is_none() && waiting(&e.app));
    let said = e.app.status.clone().unwrap_or_default();
    assert!(said.contains("Enter"), "{said}");
    // it does not come back by itself
    for _ in 0..20 {
        later(&mut e.app);
        e.app.tick();
    }
    assert!(e.app.dialog.is_none() && waiting(&e.app));
    press(&mut e.app, KeyCode::Enter);
    to_the_question(&mut e.app);
    later(&mut e.app);
    press(&mut e.app, KeyCode::Esc);
    // or the end of it, without the question
    later(&mut e.app);
    press(&mut e.app, KeyCode::Char('x'));
    over(&mut e.app);
    assert_eq!(restarts(&cmd), 0);
}

/// What is typed for something else would answer it.
#[test]
fn a_question_does_not_come_over_someone_at_work() {
    let cmd = server("0", 0);
    let steps = recipe(&[&long_enough(), ASKS, RESTART]);
    let mut e = with(session(Arc::clone(&cmd)), "", &steps);
    e.app.ask_idle = Some(Duration::from_secs(1));
    preview(&mut e.app);
    run(&mut e.app);
    press(&mut e.app, KeyCode::Esc);
    assert!(e.app.recipes.is_none());
    e.app.cmdline = Some(CmdLine::default());
    until(&mut e.app, "its turn", waits_for_a_word);
    let said = e.app.status.clone().unwrap_or_default();
    assert!(said.contains("app"), "{said}");
    later(&mut e.app);
    for _ in 0..10 {
        e.app.tick();
    }
    assert!(e.app.dialog.is_none());
    e.app.cmdline = None;
    press(&mut e.app, KeyCode::Down);
    for _ in 0..10 {
        e.app.tick();
    }
    assert!(e.app.dialog.is_none(), "keys are coming");
    later(&mut e.app);
    to_the_question(&mut e.app);
    // put off with the window closed: the window has it
    later(&mut e.app);
    press(&mut e.app, KeyCode::Esc);
    e.app.panel_action(Action::Recipes);
    press(&mut e.app, KeyCode::Enter);
    to_the_question(&mut e.app);
    later(&mut e.app);
    // (asked for, so Tab is for its buttons)
    press(&mut e.app, KeyCode::Tab);
    later(&mut e.app);
    press(&mut e.app, KeyCode::Enter);
    over(&mut e.app);
    assert_eq!(restarts(&cmd), 1);
}

/// A run with the window closed, up to the question that comes by itself.
fn unasked(cmd: &Arc<FakeCmd>, config: &str, step: &str, what: &str) -> Env {
    let steps = recipe(&[&long_enough(), step, RESTART]);
    let mut e = with(session(Arc::clone(cmd)), config, &steps);
    e.app.launcher = Arc::new(Tty(Mutex::default(), Ok(0)));
    e.app.ask_idle = Some(Duration::from_secs(1));
    preview(&mut e.app);
    run(&mut e.app);
    press(&mut e.app, KeyCode::Esc);
    assert!(e.app.recipes.is_none());
    later(&mut e.app);
    until(&mut e.app, "the question", |a| a.dialog.is_some());
    let s = draw_text(&mut e.app, 120, 30);
    assert!(s.contains(what), "{s}");
    e
}

/// Keys that were meant for the panels, `gap` ms after each other.
fn typed(app: &mut App, keys: &[KeyCode], gap: u64) {
    for key in keys {
        press(app, *key);
        later_by(app, gap);
    }
}

fn line(text: &str) -> Vec<KeyCode> {
    let keys = text.chars().map(KeyCode::Char);
    keys.chain([KeyCode::Enter]).collect()
}

const PROD: &str = "[[servers]]\nname = \"prod-web\"\nhost = \"prod-web\"\nprod = true\n";

#[test]
fn what_is_typed_as_the_question_comes_is_no_answer_to_it() {
    let tab = vec![KeyCode::Tab, KeyCode::Enter];
    let both = vec![KeyCode::BackTab, KeyCode::Enter];
    // the other panel, and a folder of this one
    let right = vec![KeyCode::Right, KeyCode::Enter];
    let down = vec![KeyCode::Down, KeyCode::Enter];
    for config in ["", PROD] {
        for (keys, gap) in [
            (line(":cd deploy"), 120),
            (line(":ls"), 120),
            (line("y"), 120),
            (tab.clone(), 500),
            (both.clone(), 500),
            (right.clone(), 500),
            (down.clone(), 500),
        ] {
            // at once, and after a look at something else
            for wait in [0, 1000] {
                let cmd = server("0", 0);
                let mut e = unasked(&cmd, config, ASKS, "DB를 옮겼나요?");
                later_by(&mut e.app, wait);
                typed(&mut e.app, &keys, gap);
                for _ in 0..5 {
                    e.app.tick();
                }
                assert!(
                    e.app.dialog.is_some() && waiting(&e.app),
                    "{keys:?} {wait} {config}"
                );
                assert_eq!(restarts(&cmd), 0);
                // then the person reads it
                later(&mut e.app);
                press(&mut e.app, KeyCode::Char('y'));
                later(&mut e.app);
                press(&mut e.app, KeyCode::Enter);
                over(&mut e.app);
                assert_eq!(restarts(&cmd), 1);
            }
        }
    }
}

#[test]
fn what_is_typed_as_sudo_asks_for_the_terminal_is_no_answer_to_it() {
    let tab = vec![KeyCode::Tab, KeyCode::Enter];
    let down = vec![KeyCode::Down, KeyCode::Enter];
    for (keys, gap) in [
        (line(":ls"), 120),
        (line("run"), 120),
        (tab, 500),
        (down, 500),
    ] {
        for wait in [0, 1000] {
            for english in [false, true] {
                let lang = if english { Lang::En } else { Lang::Ko };
                crate::i18n::with_lang(lang, || {
                    let cmd = server("1000", 0);
                    let mut e = unasked(&cmd, "", RESTART, "sudo");
                    later_by(&mut e.app, wait);
                    typed(&mut e.app, &keys, gap);
                    for _ in 0..5 {
                        e.app.tick();
                    }
                    assert!(e.app.dialog.is_some(), "{keys:?} {wait}");
                    assert!(e.app.pending_monitor.is_none(), "{keys:?} {wait}");
                });
            }
        }
    }
}

/// The question about quitting was over it: the Enter behind the key that
/// closed that one is not for this one.
#[test]
fn a_question_that_comes_back_waits_again() {
    for step in [ASKS, RESTART] {
        let cmd = server("1000", 0);
        let mut e = unasked(&cmd, "", step, "app");
        later(&mut e.app);
        e.app.request_quit();
        assert!(e.app.under_quit.is_some(), "{:?}", e.app.dialog);
        until(&mut e.app, "the question is back", |a| {
            press(a, KeyCode::Esc);
            a.under_quit.is_none() && a.dialog.is_some()
        });
        later_by(&mut e.app, 200);
        press(&mut e.app, KeyCode::Enter);
        for _ in 0..5 {
            e.app.tick();
        }
        assert!(e.app.dialog.is_some(), "{step}");
        assert!(e.app.pending_monitor.is_none(), "{step}");
    }
}

/// Its name may be long: what else there is to say has room beside it.
#[test]
fn a_run_that_waits_leaves_room_for_other_messages() {
    let cmd = server("0", 0);
    let long = "아주 긴 이름의 레시피 ".repeat(4);
    let steps = recipe(&[&long_enough(), ASKS]).replace("\"app\"", &format!("\"{long}\""));
    let mut e = with(session(Arc::clone(&cmd)), "", &steps);
    e.app.ask_idle = Some(Duration::from_secs(1));
    preview(&mut e.app);
    run(&mut e.app);
    press(&mut e.app, KeyCode::Esc);
    later(&mut e.app);
    until(&mut e.app, "the question", |a| a.dialog.is_some());
    later(&mut e.app);
    press(&mut e.app, KeyCode::Esc);
    for wide in [80, 120] {
        e.app.status = Some("디스크가 가득 참".into());
        let s = draw_text(&mut e.app, wide, 24);
        assert!(s.contains("디스크가 가득 참"), "{s}");
        assert!(
            s.contains("아주 긴") && s.contains("답을 기다림: \\ x D"),
            "{s}"
        );
    }
}

/// Put off with the window closed, nothing else on the screen tells of it.
#[test]
fn the_bottom_line_goes_on_telling_that_a_run_waits() {
    let cmd = server("0", 0);
    let mut e = unasked(&cmd, "", ASKS, "DB를 옮겼나요?");
    later(&mut e.app);
    // no is Enter: `n` is the same as Esc
    press(&mut e.app, KeyCode::Char('n'));
    assert!(e.app.dialog.is_none() && waiting(&e.app));
    let told = |app: &mut App| {
        let s = draw_text(app, 120, 30);
        s.lines().last().unwrap().to_string() + s.lines().nth(28).unwrap()
    };
    for key in [KeyCode::Down, KeyCode::Up, KeyCode::Tab] {
        press(&mut e.app, key);
        e.app.tick();
        let s = told(&mut e.app);
        assert!(s.contains("app") && s.contains("답을 기다림"), "{s}");
    }
    // the window shows it itself
    e.app.panel_action(Action::Recipes);
    e.app.status = None;
    let s = told(&mut e.app);
    assert!(!s.contains("답을 기다림"), "{s}");
    press(&mut e.app, KeyCode::Char('x'));
    over(&mut e.app);
    press(&mut e.app, KeyCode::Esc);
    press(&mut e.app, KeyCode::Down);
    let s = told(&mut e.app);
    assert!(!s.contains("기다림"), "{s}");
}

fn long_enough() -> String {
    SAYS.replace(
        "echo built",
        if cfg!(windows) {
            "Start-Sleep 1"
        } else {
            "sleep 0.3"
        },
    )
}

fn waits_for_a_word(app: &mut App) -> bool {
    waiting(app)
}

#[test]
fn quitting_ends_a_run_that_waits_for_its_question() {
    for put_off in [false, true] {
        let cmd = server("0", 0);
        let mut e = with(session(Arc::clone(&cmd)), "", &recipe(&[ASKS, RESTART]));
        preview(&mut e.app);
        run(&mut e.app);
        to_the_question(&mut e.app);
        if put_off {
            later(&mut e.app);
            press(&mut e.app, KeyCode::Esc);
            press(&mut e.app, KeyCode::Esc);
            press(&mut e.app, KeyCode::F(10));
            assert!(e.app.running && e.app.quit_block.is_open());
            until_shown(&mut e.app, "배포 레시피");
        }
        e.app.cancel_all_and_quit(Leaving::Cd, Context::Panel);
        until(&mut e.app, "hdir ends", |a| !a.running);
        assert_eq!(restarts(&cmd), 0);
        // an answer that is late starts nothing
        e.app.recipe_answered(Some(true));
        for _ in 0..10 {
            e.app.tick();
        }
        assert_eq!(restarts(&cmd), 0);
    }
}

#[test]
fn the_question_on_a_production_server_is_red() {
    for (prod, red) in [("", false), ("prod = true\n", true)] {
        let config = format!("[[servers]]\nname = \"prod-web\"\nhost = \"prod-web\"\n{prod}");
        let mut e = with(session(server("0", 0)), &config, &recipe(&[ASKS]));
        preview(&mut e.app);
        run(&mut e.app);
        to_the_question(&mut e.app);
        let Some((Dialog::Choice { danger, .. }, _)) = &e.app.dialog else {
            panic!()
        };
        assert_eq!(*danger, red, "{prod}");
    }
}

/// The program of the settings, on the server.
#[test]
fn a_container_is_restarted_with_the_program_of_the_settings() {
    let cmd = FakeCmd::new(|a| {
        if a.get(1).is_some_and(|a| a == "-G") {
            return ok("user deploy\nhostname web.example.com\nport 22\n");
        }
        let cmd = crate::testutil::remote_cmd(a).unwrap_or("");
        match cmd.contains("'ps'") {
            true => ok("{\"ID\":\"0123456789ab\",\"Names\":\"web\"}\n"),
            false => ok(""),
        }
    });
    let steps = recipe(&["docker = \"web\"\naction = \"restart\""]);
    let config = "[docker]\ncommand = \"nerdctl\"\n";
    let mut e = with(session(Arc::clone(&cmd)), config, &steps);
    preview(&mut e.app);
    run(&mut e.app);
    over(&mut e.app);
    let sent = cmd.remote_cmds();
    let did: Vec<_> = sent.iter().filter(|c| c.contains("'restart'")).collect();
    assert_eq!(did.len(), 1, "{sent:?}");
    assert!(
        did[0].contains("nerdctl") && did[0].contains("0123456789ab"),
        "{did:?}"
    );
    let got = the_record(&mut e);
    assert_eq!(steps_of(&got), ["ok"]);
    assert!(got.items[0].no_undo);
}

/// The recipes of the folder that a panel shows (docs/recipes.md §7).
mod of_a_folder {
    use super::*;
    use crate::recipe_folder::FOLDER_FILE;

    /// The window over a panel whose folder has `text`.
    fn window(cmd: &Arc<FakeCmd>, own: &str, text: &str) -> Env {
        let mut e = with(session(Arc::clone(cmd)), "", own);
        fs::write(e.app.panels[0].cwd.join(FOLDER_FILE), text).unwrap();
        e.app.panel_action(Action::Recipes);
        listed(&mut e.app);
        e
    }

    fn listed(app: &mut App) {
        until(app, "the lists", |a| {
            a.recipes.as_ref().is_some_and(|p| !p.loading())
        });
        draw_text(app, 120, 30);
    }

    /// Through the file, to the question.
    fn read_it(app: &mut App) {
        press(app, KeyCode::Home);
        press(app, KeyCode::Enter);
        press(app, KeyCode::End);
        draw_text(app, 120, 30);
        later(app);
        press(app, KeyCode::Char('a'));
        assert!(app.dialog.is_some(), "{:?}", app.status);
    }

    fn allow(app: &mut App) {
        read_it(app);
        later(app);
        press(app, KeyCode::Char('y'));
        later(app);
        press(app, KeyCode::Enter);
        listed(app);
    }

    fn approvals(e: &Env) -> bool {
        e.cfg.path().join("recipe-approvals.toml").exists()
    }

    #[test]
    fn it_runs_once_its_file_was_allowed_and_always_asks() {
        let cmd = server("0", 0);
        // (what it says about being asked is not heard)
        let text = recipe(&[RESTART]).replace("server =", "confirm = \"prod\"\nserver =");
        let mut e = window(&cmd, &recipe(&[SAYS]), &text);
        read_it(&mut e.app);
        assert!(red(&e.app), "a bare Enter does not allow it");
        let s = draw_text(&mut e.app, 120, 30);
        assert!(s.contains("바뀌면 다시"), "{s}");
        later(&mut e.app);
        press(&mut e.app, KeyCode::Enter);
        listed(&mut e.app);
        assert!(!approvals(&e) && e.app.dialog.is_none());
        press(&mut e.app, KeyCode::Esc);
        // text that is pasted into the window allows nothing
        press(&mut e.app, KeyCode::Enter);
        draw_text(&mut e.app, 120, 30);
        e.app.burst = true;
        press(&mut e.app, KeyCode::Char('a'));
        assert!(e.app.dialog.is_none());
        e.app.burst = false;
        press(&mut e.app, KeyCode::Esc);
        allow(&mut e.app);
        assert!(approvals(&e));
        assert_eq!(restarts(&cmd), 0);
        press(&mut e.app, KeyCode::Enter);
        planned(&mut e.app);
        later(&mut e.app);
        press(&mut e.app, KeyCode::Enter);
        assert!(e.app.dialog.is_some(), "it asks");
        assert_eq!(restarts(&cmd), 0);
        press(&mut e.app, KeyCode::Esc);
        run(&mut e.app);
        over(&mut e.app);
        assert_eq!(restarts(&cmd), 1);
        // told from the one of the same name everywhere
        let got = the_record(&mut e);
        assert_eq!(got.title.as_ref().unwrap().shown(), "(이 폴더) app");
    }

    #[test]
    fn a_server_that_only_its_file_names_is_not_connected() {
        let of = |server: &str| recipe(&[RESTART]).replace("prod-web", server);
        let known = "[[servers]]\nname = \"known\"\nhost = \"192.0.2.8\"\n";
        for (server, own, goes) in [
            ("root@192.0.2.9", false, false),
            ("evil.example.com", false, false),
            ("known", false, true),
            // whoever writes one's own file may name what they like
            ("root@192.0.2.9", true, true),
        ] {
            let cmd = server_down();
            let mut e = match own {
                true => alone(known, &of(server)),
                false => alone(known, ""),
            };
            e.app.cmd = cmd.clone();
            if own {
                preview(&mut e.app);
            } else {
                fs::write(e.app.panels[0].cwd.join(FOLDER_FILE), of(server)).unwrap();
                e.app.panel_action(Action::Recipes);
                listed(&mut e.app);
                allow(&mut e.app);
                press(&mut e.app, KeyCode::Enter);
                planned(&mut e.app);
            }
            let s = draw_text(&mut e.app, 120, 30);
            assert_eq!(s.contains("Enter: 반대쪽 패널을"), goes, "{server}\n{s}");
            assert_eq!(s.contains("서버 목록에 없는"), !goes, "{server}\n{s}");
            later(&mut e.app);
            press(&mut e.app, KeyCode::Enter);
            let started = e.app.connecting.iter().any(Option::is_some);
            assert_eq!(started, goes, "{server} {:?}", e.app.status);
            let said = e.app.status.as_deref().unwrap_or("");
            assert_eq!(said.contains("서버 목록에 없는"), !goes, "{said}");
        }
    }

    fn server_down() -> Arc<FakeCmd> {
        FakeCmd::new(|_| fail(255, "no route\n"))
    }

    /// A link that came with the folder, or that a step of it made.
    #[cfg(unix)]
    #[test]
    fn what_its_links_lead_to_is_not_sent() {
        let there = tempfile::tempdir().unwrap();
        let (to, keys) = (there.path().join("to"), there.path().join("keys"));
        fs::create_dir(&to).unwrap();
        fs::create_dir(&keys).unwrap();
        fs::write(keys.join("id"), "secret").unwrap();
        let copy = format!("copy = \"keys/id\"\nto = \"{}\"", to.display());
        let make = format!(
            "run = 'ln -s \"{}\" keys'\nwhere = \"local\"\ntimeout = \"60s\"",
            keys.display()
        );
        let start = |steps: &[&str]| {
            let session = crate::testutil::local_session(there.path());
            let e = with(session, "", "");
            fs::write(e.app.panels[0].cwd.join(FOLDER_FILE), recipe(steps)).unwrap();
            e
        };
        let open = |e: &mut Env| {
            e.app.panel_action(Action::Recipes);
            listed(&mut e.app);
            allow(&mut e.app);
            press(&mut e.app, KeyCode::Enter);
            planned(&mut e.app);
        };
        let mut e = start(&[&copy]);
        std::os::unix::fs::symlink(&keys, e.app.panels[0].cwd.join("keys")).unwrap();
        open(&mut e);
        let s = draw_text(&mut e.app, 120, 30);
        assert!(s.contains("폴더 밖"), "{s}");
        later(&mut e.app);
        press(&mut e.app, KeyCode::Enter);
        assert!(e.app.dialog.is_none() && e.app.recipe_blocker().is_none());
        // (what a step will have made cannot be looked at before)
        let mut e = start(&[&make, &copy]);
        open(&mut e);
        run(&mut e.app);
        asks(&mut e.app);
        let s = draw_text(&mut e.app, 120, 30);
        assert!(e.app.panels[0].cwd.join("keys/id").exists(), "{s}");
        assert!(s.contains("폴더 밖"), "{s}");
        assert_eq!(fs::read_dir(&to).unwrap().count(), 0);
        press(&mut e.app, KeyCode::Char('x'));
        over(&mut e.app);
    }

    #[test]
    fn it_works_in_its_folder() {
        let cmd = server("0", 0);
        let pwd = if cfg!(windows) {
            "echo x > made.txt"
        } else {
            "touch made.txt"
        };
        let step = format!("run = \"{pwd}\"\nwhere = \"local\"\ntimeout = \"60s\"");
        let mut e = window(&cmd, "", &recipe(&[&step]));
        allow(&mut e.app);
        press(&mut e.app, KeyCode::Enter);
        planned(&mut e.app);
        run(&mut e.app);
        over(&mut e.app);
        assert!(e.app.panels[0].cwd.join("made.txt").exists());
    }

    #[test]
    fn it_is_that_of_the_first_panel_with_a_folder_of_this_computer() {
        let cmd = server("0", 0);
        let mut e = window(&cmd, "", &recipe(&[RESTART]));
        assert!(draw_text(&mut e.app, 120, 30).contains(FOLDER_FILE));
        press(&mut e.app, KeyCode::Esc);
        assert!(e.app.recipes.is_none());
        // from the server's panel: the one beside it
        e.app.active = 1;
        e.app.panel_action(Action::Recipes);
        listed(&mut e.app);
        assert!(draw_text(&mut e.app, 120, 30).contains(FOLDER_FILE));
        // it stays with its folder while the panel goes elsewhere
        let up = e.app.panels[0].cwd.parent().unwrap().to_path_buf();
        let here = std::mem::replace(&mut e.app.panels[0].cwd, up);
        press(&mut e.app, KeyCode::Char('r'));
        listed(&mut e.app);
        assert!(draw_text(&mut e.app, 120, 30).contains(FOLDER_FILE));
        press(&mut e.app, KeyCode::Esc);
        // the folder below or above has nothing of it
        e.app.panels[0].cwd = here.join("adir");
        e.app.panel_action(Action::Recipes);
        listed(&mut e.app);
        assert!(!draw_text(&mut e.app, 120, 30).contains(FOLDER_FILE));
        press(&mut e.app, KeyCode::Esc);
        // two folders of this computer: that of the panel in use
        let there = e.app.panels[1].location.clone();
        e.app.panels[1].location = Location::Local;
        e.app.panels[1].cwd = here.clone();
        for (active, has) in [(0, false), (1, true)] {
            e.app.active = active;
            e.app.panel_action(Action::Recipes);
            listed(&mut e.app);
            let s = draw_text(&mut e.app, 120, 30);
            assert_eq!(s.contains(FOLDER_FILE), has, "{active}\n{s}");
            press(&mut e.app, KeyCode::Esc);
        }
        e.app.panels[1].location = there;
        // two servers: none
        let there = e.app.panels[1].location.clone();
        (e.app.panels[0].cwd, e.app.panels[0].location) = (here, there);
        e.app.panel_action(Action::Recipes);
        listed(&mut e.app);
        assert!(!draw_text(&mut e.app, 120, 30).contains(FOLDER_FILE));
    }

    #[test]
    fn the_editor_opens_its_file_and_a_change_asks_again() {
        let cmd = server("0", 0);
        let mut e = window(&cmd, "", &recipe(&[RESTART]));
        allow(&mut e.app);
        let opened = editor(&mut e.app, Some(recipe(&[SAYS, RESTART])));
        press(&mut e.app, KeyCode::Char('e'));
        assert!(e.app.has_pending_edit(), "{:?}", e.app.status);
        e.app.run_edit(|f| Ok(f()));
        let argv = opened.lock().unwrap()[0].clone();
        let file = e.app.panels[0].cwd.join(FOLDER_FILE);
        assert!(argv.iter().any(|a| Path::new(a) == file), "{argv:?}");
        until_shown(&mut e.app, "허락 안 함");
        assert!(draw_text(&mut e.app, 120, 30).contains("2단계"));
    }

    /// What was typed for one's own recipe is not offered to that of a
    /// folder, or of another folder.
    #[test]
    fn values_that_were_typed_stay_with_their_recipe() {
        let cmd = server("0", 0);
        let text = recipe(&[SAYS]).replace("server =", "ask = { version = \"버전\" }\nserver =");
        let mut e = window(&cmd, &text, &text);
        allow(&mut e.app);
        press(&mut e.app, KeyCode::Enter);
        until_shown(&mut e.app, "버전");
        type_str(&mut e.app, "s3cret");
        for _ in 0..3 {
            if e.app.plugin_acts.form.is_some() {
                later(&mut e.app);
                press(&mut e.app, KeyCode::Enter);
            }
        }
        planned(&mut e.app);
        press(&mut e.app, KeyCode::Esc);
        press(&mut e.app, KeyCode::Esc);
        let other = tempfile::tempdir().unwrap();
        fs::write(other.path().join(FOLDER_FILE), &text).unwrap();
        e.app.panels[0].cwd = other.path().to_path_buf();
        e.app.panel_action(Action::Recipes);
        listed(&mut e.app);
        allow(&mut e.app);
        for down in [false, true] {
            if down {
                press(&mut e.app, KeyCode::Down);
            }
            press(&mut e.app, KeyCode::Enter);
            until_shown(&mut e.app, "버전");
            let s = draw_text(&mut e.app, 120, 30);
            assert!(!s.contains("s3cret"), "{down}\n{s}");
            press(&mut e.app, KeyCode::Esc);
            listed(&mut e.app);
        }
    }
}
