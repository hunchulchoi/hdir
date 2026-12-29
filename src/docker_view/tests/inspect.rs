use super::*;

const DOC: &str = r#"[{"Id":"aaaa","Name":"/web","Config":{"Image":"nginx","Env":["API_KEY=1"]},
    "State":{"Status":"running","Pid":7,"Running":true}}]"#;

fn answering(out: crate::session::CmdOutput) -> (Arc<Fake>, DockerPane) {
    let list = sample();
    let f = Fake::new(move |a| {
        if a[0] == "ps" {
            testutil::ok(&list)
        } else {
            out.clone()
        }
    });
    let p = pane_over(&f);
    (f, p)
}

fn opened(p: &mut DockerPane) {
    let Outcome::Inspect { id, name } = press(p, key(KeyCode::F(3))) else {
        panic!("F3 asks for the details");
    };
    p.open_inspect(&id, &name);
}

fn answer(p: &mut DockerPane) -> Result<(), String> {
    let start = Instant::now();
    loop {
        if let Some(r) = p.tick_inspect() {
            return r;
        }
        assert!(start.elapsed() < Duration::from_secs(30), "no answer");
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn f3_and_i_ask_for_the_details_of_the_row_under_the_cursor() {
    let (_f, mut p) = pane();
    let want = Outcome::Inspect {
        id: id('a'),
        name: "web".into(),
    };
    assert_eq!(press(&mut p, key(KeyCode::F(3))), want);
    assert_eq!(press(&mut p, ch('i')), want);
}

#[test]
fn with_nothing_listed_or_on_a_stack_no_details_are_asked() {
    let f = Fake::listing("");
    let mut p = pane_over(&f);
    for k in [key(KeyCode::F(3)), ch('i')] {
        assert_eq!(press(&mut p, k), Outcome::Notice("컨테이너가 없음".into()));
    }
    assert!(p.inspect.is_none() && f.actions().is_empty());
    assert!(p.why_not(Cmd::Key(3)).is_some());
    assert!(p.why_not(Cmd::Action(Action::View)).is_some());
}

#[test]
fn the_details_come_from_a_worker_and_esc_goes_back_to_the_list() {
    let (f, mut p) = answering(testutil::ok(DOC));
    opened(&mut p);
    assert!(p.inspect.as_ref().unwrap().view.is_none(), "reading");
    let (s, _) = draw(&mut p, 80, 20);
    assert!(s.contains("읽는 중") && s.contains("web"), "{s}");
    assert_eq!(answer(&mut p), Ok(()));
    assert_eq!(
        f.actions(),
        [["inspect", "--type", "container", "--", id('a').as_str()]]
    );
    let (s, _) = draw(&mut p, 80, 24);
    for want in [
        "ID: aaaa",
        "Name: web",
        "[-] Full details:",
        "[+] State: {3}",
    ] {
        assert!(s.contains(want), "{want}: {s}");
    }
    // the keys of the list do nothing to the row behind the window
    for c in ['t', 'd', 's', 'R', 'r', 'o'] {
        assert_eq!(press(&mut p, ch(c)), Outcome::None, "{c}");
    }
    assert!(matches!(press(&mut p, ch('y')), Outcome::Copy(t, true) if !t.contains("API_KEY=1")));
    press(&mut p, ch('V'));
    assert!(
        matches!(press(&mut p, ch('y')), Outcome::Copy(t, false) if t.contains("\"API_KEY=1\""))
    );
    press(&mut p, ch('/'));
    assert!(p.typing(), "the search is typed text");
    press(&mut p, key(KeyCode::Esc));
    assert!(!p.typing());
    assert_eq!(press(&mut p, key(KeyCode::Esc)), Outcome::None);
    assert!(p.inspect.is_none(), "back to the list");
    assert_eq!(p.selected().unwrap().name, "web");
}

#[test]
fn q_goes_back_to_the_list_and_f_sizes_the_window() {
    let (_f, mut p) = answering(testutil::ok(DOC));
    opened(&mut p);
    press(&mut p, ch('f'));
    assert!(p.full && p.inspect.is_some());
    assert_eq!(press(&mut p, ch('q')), Outcome::None);
    assert!(p.inspect.is_none());
}

#[test]
fn a_failed_inspect_closes_the_window_and_says_why() {
    let (_f, mut p) = answering(testutil::fail(1, "Error: No such container: x"));
    opened(&mut p);
    let why = answer(&mut p).unwrap_err();
    assert!(why.contains("No such container"), "{why}");
    assert!(p.inspect.is_none());
    let (_f, mut p) = answering(testutil::ok("not json"));
    opened(&mut p);
    assert!(answer(&mut p).is_err());
}

/// `inspect` waits to be let go, and notes whether it was told to stop.
#[derive(Default)]
struct Held {
    calls: std::sync::atomic::AtomicUsize,
    let_go: std::sync::atomic::AtomicUsize,
    told_to_stop: AtomicBool,
}

impl Transport for Held {
    fn run(&self, a: &[String], _l: Duration, cancel: &AtomicBool) -> crate::session::CmdOutput {
        use std::sync::atomic::Ordering::SeqCst;
        if a[0] == "ps" {
            return testutil::ok(&sample());
        }
        let n = self.calls.fetch_add(1, SeqCst);
        let start = Instant::now();
        while self.let_go.load(SeqCst) <= n && start.elapsed() < Duration::from_secs(30) {
            if cancel.load(SeqCst) {
                self.told_to_stop.store(true, SeqCst);
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        testutil::ok(&format!(r#"[{{"Id":"{}"}}]"#, a[a.len() - 1]))
    }
    fn stream(&self, _a: &[String]) -> Result<crate::session::Stream, String> {
        Err("no".into())
    }
    fn tty_argv(
        &self,
        _a: &[String],
    ) -> Result<Vec<std::ffi::OsString>, crate::docker::DockerError> {
        Err(crate::docker::DockerError::Missing)
    }
    fn host(&self) -> Option<String> {
        None
    }
    fn asked_program(&self) -> Option<String> {
        None
    }
}

fn until(what: &str, ok: impl Fn() -> bool) {
    let start = Instant::now();
    while !ok() {
        assert!(start.elapsed() < Duration::from_secs(30), "{what}");
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn closing_stops_the_question_and_its_answer_is_never_shown() {
    use std::sync::atomic::Ordering::SeqCst;
    let held = Arc::new(Held::default());
    let mut p = DockerPane::open_every(held.clone(), Duration::from_secs(3600));
    wait(&mut p, "the list", |p| !p.loading());
    opened(&mut p);
    until("asked", || held.calls.load(SeqCst) == 1);
    press(&mut p, key(KeyCode::Esc));
    until("told to stop", || held.told_to_stop.load(SeqCst));
    // one question at a time: the first is still finishing
    press(&mut p, key(KeyCode::Down));
    let other = p.selected().unwrap().id.clone();
    assert_ne!(other, id('a'));
    assert_eq!(press(&mut p, ch('i')), Outcome::Notice(busy().into()));
    held.let_go.store(1, SeqCst);
    until("free", || {
        matches!(p.inspect_request(), Outcome::Inspect { .. })
    });
    opened(&mut p);
    assert!(p.tick_inspect().is_none(), "nothing of the old one");
    held.let_go.store(2, SeqCst);
    assert_eq!(answer(&mut p), Ok(()));
    let lines = p.inspect.as_ref().unwrap().view.as_ref().unwrap().lines();
    assert!(lines[0].contains(&other), "{lines:#?}");
}

#[test]
fn a_docker_key_typed_into_the_search_is_text() {
    let cfg: crate::keymap::KeysConfig = toml::from_str("bind = { docker = [\"x\"] }").unwrap();
    let (km, _) = crate::keymap::build(&cfg);
    let (_f, mut p) = answering(testutil::ok(DOC));
    opened(&mut p);
    assert_eq!(answer(&mut p), Ok(()));
    p.key(ch('/'), &km);
    assert_eq!(p.key(ch('x'), &km), Outcome::None);
    assert!(p.typing());
    p.key(key(KeyCode::Esc), &km);
    assert_eq!(p.key(ch('x'), &km), Outcome::Close, "not typing: its key");
}
