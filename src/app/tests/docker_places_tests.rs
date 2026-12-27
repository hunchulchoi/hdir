//! `o` in the Docker window (HDIR-444): the files panel goes to where a
//! container comes from. Docker itself is never run.

use super::docker_pane::{id, open_with, screen, wait_for};
use super::*;
use crate::docker_run::fake::Fake as FakeDocker;
use crate::i18n::{Lang, with_lang};
use crate::session::CmdOutput;
use crate::testutil::{FakeCmd, fail, ok, session};
use crate::toolwin::Kind;
use std::sync::Mutex;

fn quoted(text: &str) -> String {
    serde_json::Value::from(text).to_string()
}

/// What `docker inspect` answers for one container.
fn answer(folder: &str, config: &str, mounts: &[&str]) -> String {
    let mounts: Vec<_> = mounts
        .iter()
        .map(|m| format!("{{\"Type\":\"bind\",\"Source\":{}}}", quoted(m)))
        .collect();
    format!(
        "{} {} \"\" [{}]\n",
        quoted(folder),
        quoted(config),
        mounts.join(",")
    )
}

/// web and db of the stack `shop`.
fn stack() -> String {
    let line = |c: char, name: &str| {
        format!(
            "{{\"ID\":\"{}\",\"Names\":\"{name}\",\"State\":\"running\",\"Status\":\"Up\",\
\"Labels\":\"com.docker.compose.project=shop\"}}\n",
            id(c)
        )
    };
    [line('a', "web"), line('b', "db")].concat()
}

/// A docker that answers `inspect` with what `places` holds by then.
type Places = Arc<Mutex<CmdOutput>>;

fn docker() -> (Arc<FakeDocker>, Places) {
    let places: Places = Arc::new(Mutex::new(ok("")));
    let (out, list) = (Arc::clone(&places), stack());
    let fake = FakeDocker::new(move |a| match a[0].as_str() {
        "ps" => ok(&list),
        "inspect" => out.lock().unwrap().clone(),
        _ => panic!("{a:?}"),
    });
    (fake, places)
}

struct Env {
    tmp: TempDir,
    app: App,
    fake: Arc<FakeDocker>,
    places: Places,
}

/// Beside the files, the cursor on the first container.
fn env() -> Env {
    let (fake, places) = docker();
    let (tmp, mut app) = open_with(&fake);
    screen(&mut app, 120, 30);
    assert_eq!(app.tool_beside(), Some(Kind::Docker));
    Env {
        tmp,
        app,
        fake,
        places,
    }
}

impl Env {
    fn path(&self, name: &str) -> String {
        self.tmp.path().join(name).to_string_lossy().into_owned()
    }
    fn answers(&self, text: &str) {
        *self.places.lock().unwrap() = ok(text);
    }
    /// `o`, until its answer is there.
    fn ask(&mut self) {
        press(&mut self.app, KeyCode::Char('o'));
        answered(&mut self.app);
    }
}

fn asking(app: &App) -> bool {
    app.docker.as_ref().is_some_and(|p| p.places_asked())
}

fn answered(app: &mut App) {
    wait_for(app, "the answer", |a| !asking(a));
}

/// Until the lookup and the load it began are over.
fn arrived(app: &mut App) {
    wait_for(app, "the panel", |a| {
        !a.goto_waits() && a.panels.iter().all(|p| p.loading.is_none())
    });
}

fn folder(app: &App) -> String {
    let name = app.panels[app.active].cwd.file_name();
    name.unwrap_or_default().to_string_lossy().into_owned()
}

fn under_cursor(app: &App) -> Option<String> {
    app.active_panel().current().map(|f| f.name.clone())
}

fn status(app: &App) -> String {
    app.status.clone().unwrap_or_default()
}

/// A path that this computer cannot have.
fn foreign() -> &'static str {
    if cfg!(windows) {
        "/home/x/shop"
    } else {
        r"C:\shop"
    }
}

#[test]
fn one_place_is_gone_to_at_once() {
    let mut e = env();
    e.answers(&answer(&e.path("adir"), "", &[]));
    e.ask();
    arrived(&mut e.app);
    assert_eq!(folder(&e.app), "adir");
    assert_eq!(e.app.tool_beside(), Some(Kind::Docker), "it stays");
    assert_eq!(e.app.tool_window(), None, "the files have the keys");
    // there already: only the keys change hands
    press(&mut e.app, KeyCode::Tab);
    assert_eq!(e.app.tool_window(), Some(Kind::Docker));
    e.ask();
    arrived(&mut e.app);
    assert_eq!(e.app.tool_window(), None);
    assert_eq!(folder(&e.app), "adir");
}

#[test]
fn over_the_panels_the_window_closes() {
    let mut e = env();
    screen(&mut e.app, 60, 24);
    e.answers(&answer(&e.path("adir"), "", &[]));
    e.ask();
    arrived(&mut e.app);
    assert_eq!(folder(&e.app), "adir");
    assert!(e.app.docker.is_none());
}

#[test]
fn several_places_are_a_list() {
    with_lang(Lang::Ko, || {
        let mut e = env();
        let config = format!("{},{}", e.path("g.txt"), e.path("gone.yml"));
        let all = answer(&e.path("adir"), &config, &[&e.path("f.txt")]);
        e.answers(&all);
        e.ask();
        for (w, h) in [(120, 30), (60, 24), (40, 16)] {
            let s = screen(&mut e.app, w, h);
            for part in ["설정", "연결", "g.txt", "gone.yml", "f.txt", "adir"] {
                assert!(s.contains(part), "{part} at {w}: {s}");
            }
        }
        screen(&mut e.app, 120, 30);
        // a file: its folder with the cursor on it
        press(&mut e.app, KeyCode::Down);
        press(&mut e.app, KeyCode::Enter);
        arrived(&mut e.app);
        assert_eq!(under_cursor(&e.app).as_deref(), Some("g.txt"));
        assert_eq!(e.app.tool_window(), None);
        // one that is not there: said, nothing moves and nothing is made
        press(&mut e.app, KeyCode::Tab);
        e.ask();
        press(&mut e.app, KeyCode::Down);
        press(&mut e.app, KeyCode::Down);
        press(&mut e.app, KeyCode::Enter);
        arrived(&mut e.app);
        assert!(status(&e.app).contains("gone.yml"), "{}", status(&e.app));
        assert_eq!(e.app.tool_window(), Some(Kind::Docker));
        assert_eq!(under_cursor(&e.app).as_deref(), Some("g.txt"));
        assert!(!e.tmp.path().join("gone.yml").exists());
        // Esc goes nowhere
        e.ask();
        press(&mut e.app, KeyCode::Esc);
        assert!(e.app.menu.is_none() && e.app.docker.is_some());
    });
}

#[test]
fn a_path_of_another_computer_is_not_looked_for() {
    with_lang(Lang::Ko, || {
        let mut e = env();
        let before = e.app.panels[0].cwd.clone();
        e.answers(&answer(foreign(), "", &[]));
        e.ask();
        assert!(status(&e.app).contains("이 컴퓨터의 경로가 아님"));
        // in a list it is dim and says the same
        e.answers(&answer(foreign(), "", &[&e.path("adir")]));
        e.ask();
        let off: Vec<_> = {
            let menu = &e.app.menu.as_ref().expect("a list").menu;
            menu.off.iter().map(Option::is_some).collect()
        };
        assert_eq!(off, [true, false]);
        press(&mut e.app, KeyCode::Enter);
        assert!(status(&e.app).contains("이 컴퓨터의 경로가 아님"));
        assert_eq!(e.app.panels[0].cwd, before);
    });
}

#[test]
fn a_share_is_only_gone_to_by_choice() {
    let mut e = env();
    e.answers(&answer(r"\\srv\shop", "", &[]));
    e.ask();
    assert!(e.app.menu.is_some());
    assert!(!e.app.goto_waits());
}

#[test]
fn nothing_known_and_a_failure_are_said() {
    with_lang(Lang::Ko, || {
        let mut e = env();
        e.answers("\"\" \"\" \"\" []\n");
        e.ask();
        assert!(status(&e.app).contains("알려진 폴더 없음"));
        *e.places.lock().unwrap() = fail(1, "Error: No such container: x\n");
        e.ask();
        assert!(status(&e.app).contains("No such container"));
        e.answers("something else\n");
        e.ask();
        assert!(status(&e.app).contains("읽지 못함"), "{}", status(&e.app));
        assert_eq!(e.app.tool_window(), Some(Kind::Docker));
    });
}

#[test]
fn any_key_gives_the_question_up() {
    let (open, gate) = std::sync::mpsc::channel::<()>();
    let gate = Mutex::new(gate);
    let list = stack();
    let ended = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let end = Arc::clone(&ended);
    let fake = FakeDocker::new(move |a| {
        if a[0] == "ps" {
            return ok(&list);
        }
        let _ = gate.lock().unwrap().recv();
        end.store(true, std::sync::atomic::Ordering::SeqCst);
        ok(&answer("/x", "/x/a,/x/b", &[]))
    });
    let (_t, mut app) = open_with(&fake);
    screen(&mut app, 120, 30);
    press(&mut app, KeyCode::Char('o'));
    assert!(asking(&app));
    press(&mut app, KeyCode::Down);
    assert!(!asking(&app));
    drop(open);
    wait_for(&mut app, "the worker", |_| {
        ended.load(std::sync::atomic::Ordering::SeqCst)
    });
    for _ in 0..20 {
        app.tick();
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(app.menu.is_none());
    // (the key itself was not lost)
    let at = app.docker.as_ref().and_then(|p| p.selected());
    assert_eq!(at.map(|c| c.name.as_str()), Some("web"));
}

#[test]
fn a_stack_asks_about_all_of_its_containers() {
    let mut e = env();
    press(&mut e.app, KeyCode::Home);
    assert!(e.app.docker.as_ref().unwrap().selected().is_none());
    // one of them is gone meanwhile: the other has answered
    let out = answer(&e.path("adir"), "", &[]);
    *e.places.lock().unwrap() = CmdOutput {
        code: Some(1),
        ..ok(&out)
    };
    e.ask();
    arrived(&mut e.app);
    assert_eq!(folder(&e.app), "adir");
    let asked = e.fake.actions().pop().unwrap();
    assert_eq!(asked[asked.len() - 2..], [id('b'), id('a')]);
}

#[test]
fn the_menu_has_it_and_hangul_does_not() {
    let mut e = env();
    e.answers(&answer(&e.path("adir"), "", &[]));
    press(&mut e.app, KeyCode::Char('ㅐ'));
    assert!(e.app.hangul_notice.is_some());
    press(&mut e.app, KeyCode::Esc);
    assert!(!asking(&e.app));
    press(&mut e.app, KeyCode::Char('\\'));
    press(&mut e.app, KeyCode::Char('o'));
    answered(&mut e.app);
    arrived(&mut e.app);
    assert_eq!(folder(&e.app), "adir");
}

/// A server whose docker knows /srv/shop.
fn server() -> Arc<FakeCmd> {
    let list = stack();
    FakeCmd::new(move |a| {
        let cmd = crate::testutil::remote_cmd(a).unwrap_or("");
        if cmd.contains("'ps'") {
            ok(&list)
        } else if cmd.contains("'inspect'") {
            ok(&answer("/srv/shop", "", &[]))
        } else if cmd.contains("cd -- '/srv/shop'") && !cmd.contains("find .") {
            ok("/srv/shop\0")
        } else {
            ok("")
        }
    })
}

#[test]
fn on_a_server_the_panel_goes_there_over_the_session_of_the_window() {
    let cmd = server();
    let sess = session(Arc::clone(&cmd));
    let (t, mut app, _f) = fixture_trash();
    app.panels[0].location = Location::Remote(Arc::clone(&sess));
    app.panels[0].cwd = PathBuf::from("/srv");
    app.panel_action(Action::Docker);
    wait_for(&mut app, "the list", |a| {
        a.docker.as_ref().is_some_and(|p| !p.loading())
    });
    screen(&mut app, 120, 30);
    let go = |app: &mut App| {
        press(app, KeyCode::Char('o'));
        answered(app);
        arrived(app);
        assert_eq!(app.panels[0].cwd, Path::new("/srv/shop"), "{}", status(app));
        let on = app.panels[0].location.session();
        assert!(on.is_some_and(|s| Arc::ptr_eq(s, &sess)));
        assert_eq!(app.tool_window(), None);
        press(app, KeyCode::Tab);
        assert_eq!(app.tool_window(), Some(Kind::Docker));
    };
    go(&mut app);
    // the files went back to this computer meanwhile
    app.panels[0].location = Location::Local;
    app.panels[0].cwd = t.path().to_path_buf();
    go(&mut app);
}
