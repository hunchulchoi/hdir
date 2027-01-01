use super::*;
use std::ffi::OsStr;
use std::fs;
use std::path::Path;

const LINUX: Server = Server {
    linux: true,
    sh: true,
    prod: false,
};

fn recipe(base: &Path, steps: &str) -> Recipe {
    let text = format!(
        "[[recipes]]\nname = \"a\"\nserver = \"s\"\nask = {{ v = \"V\" }}\n{}",
        steps
            .split("--\n")
            .map(|s| format!("[[recipes.steps]]\n{s}\n"))
            .collect::<String>()
    );
    let mut all = crate::recipes::parse(&text, base, None).unwrap();
    all.remove(0).recipe.unwrap()
}

fn values() -> Values {
    Values {
        file: None,
        date: "20270101-000000".into(),
        ask: vec![("v".into(), "1".into())],
        secrets: Default::default(),
    }
}

fn plan(r: &Recipe, server: Server) -> Vec<Planned> {
    preview(r, &values(), server, None, &AtomicBool::new(false))
}

const COPY: &str = "copy = \"app-*.jar\"\nto = \"/opt/{v}\"\n";
const LINK: &str = "run = 'ln -s \"$HDIR_FILE\" x'\nwhere = \"remote\"\ntimeout = \"5s\"\n";
const BUILD: &str = "run = \"make\"\nwhere = \"local\"\ntimeout = \"5s\"\n";
const RESTART: &str = "service = \"app\"\naction = \"restart\"\n";
const HEALTH: &str = "check = { url = \"http://a/{file}\" }\ntimeout = \"9s\"\nevery = \"3s\"\n";
const LOG: &str = "log = { unit = \"app\" }\n";
const ASKS: &str = "confirm = \"{v} 올릴까요?\"\n";
const DOCKER: &str = "docker = \"web-{v}\"\naction = \"restart\"\n";

fn joined(steps: &[&str]) -> String {
    steps.join("--\n")
}

fn folder(files: &[&str]) -> tempfile::TempDir {
    let t = tempfile::tempdir().unwrap();
    for f in files {
        fs::write(t.path().join(f), f).unwrap();
    }
    t
}

fn stops(p: &[Planned]) -> Vec<bool> {
    p.iter().map(|p| p.stop.is_some()).collect()
}

#[test]
fn the_preview_has_the_file_and_the_values_in_every_step() {
    let t = folder(&["app-1.jar"]);
    let r = recipe(t.path(), &joined(&[COPY, LINK, RESTART, HEALTH, LOG]));
    let p = plan(&r, LINUX);
    assert_eq!(stops(&p), [false; 5]);
    let Ok(Do::Copy {
        to, many, shown, ..
    }) = &p[0].what
    else {
        panic!("{:?}", p[0])
    };
    assert!(to == "/opt/1" && !many);
    let found = &p[0].found.as_ref().unwrap().files;
    assert_eq!(found[0].path, t.path().join("app-1.jar"));
    assert_eq!(shown.as_ref(), Some(found));
    let Ok(Do::Run { command, env, .. }) = &p[1].what else {
        panic!("{:?}", p[1])
    };
    assert_eq!(command, "ln -s \"$HDIR_FILE\" x");
    assert!(
        env.contains(&("HDIR_FILE".into(), "app-1.jar".into())),
        "{env:?}"
    );
    let restart = Do::Service {
        unit: "app.service".into(),
        op: Op::Restart,
        scope: Scope::System,
    };
    assert_eq!(p[2].what, Ok(restart));
    let health = Do::CheckUrl {
        url: "http://a/app-1.jar".into(),
        timeout: Duration::from_secs(9),
        every: Duration::from_secs(3),
    };
    assert_eq!(p[3].what, Ok(health));
}

#[test]
fn no_file_or_two_stop_the_recipe_before_it_begins() {
    for files in [&[][..], &["app-1.jar", "app-2.jar"]] {
        let t = folder(files);
        let r = recipe(t.path(), &joined(&[COPY, LINK]));
        let p = plan(&r, LINUX);
        assert_eq!(stops(&p), [true, false], "{files:?}");
        assert_eq!(p[0].found.as_ref().unwrap().files.len(), files.len());
    }
    let t = folder(&["app-1.jar", "app-2.jar"]);
    let r = recipe(t.path(), &format!("{COPY}many = true\n"));
    assert_eq!(stops(&plan(&r, LINUX)), [false]);
    // a folder that cannot be read
    let r = recipe(&t.path().join("gone"), COPY);
    assert_eq!(stops(&plan(&r, LINUX)), [true]);
}

/// `make` may build the file, or another one than is there now.
#[test]
fn after_a_local_command_the_file_is_looked_for_when_it_is_needed() {
    for files in [&[][..], &["app-1.jar"], &["app-1.jar", "app-2.jar"]] {
        let t = folder(files);
        let r = recipe(t.path(), &joined(&[BUILD, COPY, LINK, HEALTH]));
        let p = plan(&r, LINUX);
        assert_eq!(stops(&p), [false; 4], "{files:?}");
        assert!(matches!(&p[1].what, Ok(Do::Copy { shown: None, .. })));
        assert_eq!(p[1].found.as_ref().unwrap().files.len(), files.len());
        assert_eq!(p[3].what, Err(No::Later));
    }
    // one on the server makes nothing here
    let t = folder(&[]);
    let r = recipe(t.path(), &joined(&[&LINK.replace("$HDIR_FILE", "a"), COPY]));
    assert_eq!(stops(&plan(&r, LINUX)), [false, true]);
}

#[test]
fn what_the_server_cannot_do_is_said_before_the_run() {
    let t = folder(&["app-1.jar"]);
    let r = recipe(
        t.path(),
        &joined(&[BUILD, COPY, LINK, RESTART, HEALTH, LOG]),
    );
    let mac = Server {
        linux: false,
        ..LINUX
    };
    assert_eq!(
        stops(&plan(&r, mac)),
        [false, false, false, true, false, true]
    );
    let files_only = Server {
        linux: false,
        sh: false,
        prod: false,
    };
    assert_eq!(
        stops(&plan(&r, files_only)),
        [false, false, true, true, true, true]
    );
    // a value that does not fit where it goes
    let bad = Values {
        ask: vec![("v".into(), "../etc".into())],
        ..values()
    };
    let p = preview(&r, &bad, LINUX, None, &AtomicBool::new(false));
    assert_eq!(stops(&p), [false, true, false, false, false, false]);
}

#[test]
fn a_production_server_always_asks() {
    let r = |confirm: &str| {
        let text = format!(
            "[[recipes]]\nname = \"a\"\nserver = \"s\"\n{confirm}\n[[recipes.steps]]\n{RESTART}"
        );
        let mut all = crate::recipes::parse(&text, Path::new("/"), None).unwrap();
        all.remove(0).recipe.unwrap()
    };
    let prod = Server {
        prod: true,
        ..LINUX
    };
    for (confirm, here, there) in [
        ("", true, true),
        ("confirm = \"always\"", true, true),
        ("confirm = \"prod\"", false, true),
    ] {
        let r = r(confirm);
        assert_eq!(
            (asks(&r, LINUX), asks(&r, prod)),
            (here, there),
            "{confirm}"
        );
    }
}

/// A run of `steps` with `app-1.jar` there.
fn started(steps: &[&str]) -> (tempfile::TempDir, Run) {
    let t = folder(&["app-1.jar"]);
    let r = recipe(t.path(), &joined(steps));
    let p = plan(&r, LINUX);
    (t, Run::new(Arc::new(r), values(), &p))
}

fn doing(run: &mut Run) -> (usize, Do) {
    match run.advance() {
        Next::Do(i, what) => (i, what),
        other => panic!("{other:?}"),
    }
}

fn ok() -> Came {
    Came::Done { file: None }
}

fn sent(name: &str) -> Came {
    Came::Done {
        file: Some(name.into()),
    }
}

#[test]
fn one_step_after_the_other_and_the_file_goes_on_to_the_next() {
    let (_t, mut run) = started(&[BUILD, COPY, LINK, LOG]);
    assert_eq!(run.states(), [const { State::Waiting }; 4]);
    let (i, what) = doing(&mut run);
    assert!(i == 0 && matches!(&what, Do::Run { env, .. } if env.len() == 2));
    assert_eq!(run.advance(), Next::Busy, "not twice");
    assert_eq!(run.states()[0], State::Running);
    run.came(0, ok());
    assert_eq!(doing(&mut run).0, 1);
    run.came(1, sent("app-9.jar"));
    let (_, what) = doing(&mut run);
    let Do::Run { env, .. } = what else {
        panic!("{what:?}")
    };
    assert_eq!(env[0], ("HDIR_FILE".into(), "app-9.jar".into()));
    run.came(2, ok());
    assert!(matches!(doing(&mut run), (3, Do::LogUnit { .. })));
    run.came(3, ok());
    assert_eq!(run.advance(), Next::Over(End::Done));
    assert_eq!(run.states(), [const { State::Done }; 4]);
    // the end stays the end
    run.came(3, Came::Failed("late".into()));
    run.retry();
    run.skip();
    assert_eq!(run.advance(), Next::Over(End::Done));
}

#[test]
fn a_failure_stops_there_and_the_same_step_is_done_again() {
    let (_t, mut run) = started(&[COPY, RESTART, LOG]);
    doing(&mut run);
    run.came(0, sent("app-1.jar"));
    doing(&mut run);
    run.came(1, Came::Failed("code 1".into()));
    assert_eq!(run.advance(), Next::Asks);
    assert_eq!(run.advance(), Next::Asks, "nothing goes on by itself");
    let said = run.summary();
    assert!(
        said.contains('1') && said.contains('2') && said.contains("code 1"),
        "{said}"
    );
    run.retry();
    let (i, what) = doing(&mut run);
    assert!(i == 1 && matches!(what, Do::Service { .. }));
    assert_eq!(run.states()[0], State::Done, "not from the beginning");
    run.came(1, ok());
    assert_eq!(doing(&mut run).0, 2);
}

#[test]
fn a_question_that_is_refused_ends_the_run_before_it() {
    let (_t, mut run) = started(&[RESTART, ASKS, LOG]);
    run.refuse();
    assert_eq!(run.states()[0], State::Waiting, "nothing is under way");
    doing(&mut run);
    run.came(0, ok());
    let (i, what) = doing(&mut run);
    assert_eq!((i, what), (1, Do::Confirm("1 올릴까요?".into())));
    run.refuse();
    assert_eq!(run.advance(), Next::Over(End::Stopped(1)));
    let states = [State::Done, State::Waiting, State::Waiting];
    assert_eq!(run.states(), states, "it is no failure");
    assert_eq!(run.advance(), Next::Over(End::Stopped(1)));
}

#[test]
fn a_question_needs_no_server_and_a_container_no_systemd() {
    let t = folder(&[]);
    let r = recipe(t.path(), &joined(&[ASKS, DOCKER, RESTART]));
    let mac = Server {
        linux: false,
        ..LINUX
    };
    assert_eq!(stops(&plan(&r, mac)), [false, false, true]);
    let sftp = Server { sh: false, ..mac };
    assert_eq!(stops(&plan(&r, sftp)), [false, true, true]);
    let what = plan(&r, LINUX)[1].what.clone();
    let op = crate::docker::Op::Restart;
    let name = "web-1".into();
    assert_eq!(what, Ok(Do::Docker { name, op }));
}

#[test]
fn a_value_that_makes_no_name_of_a_container_stops_the_recipe() {
    let t = folder(&[]);
    let r = recipe(t.path(), DOCKER);
    let mut values = values();
    for bad in ["1 -f", "a/b", "$(x)"] {
        values.ask = vec![("v".into(), bad.into())];
        let p = preview(&r, &values, LINUX, None, &AtomicBool::new(false));
        let why = p[0].stop.clone().expect(bad);
        // (it goes into the record of failures)
        assert!(!why.contains(bad), "{why}");
    }
}

#[test]
fn a_step_can_be_passed_over_or_be_the_last() {
    let (_t, mut run) = started(&[BUILD, RESTART, LOG]);
    doing(&mut run);
    run.came(0, Came::Failed("x".into()));
    run.skip();
    assert_eq!(doing(&mut run).0, 1);
    assert_eq!(run.states()[0], State::Skipped);
    run.came(1, Came::Failed("y".into()));
    run.give_up();
    assert_eq!(run.advance(), Next::Over(End::Stopped(1)));
    assert_eq!(run.states()[1], State::Failed("y".into()));
    assert_eq!(run.states()[2], State::Waiting);
    // only a failed step can be
    let (_t, mut run) = started(&[BUILD, RESTART]);
    run.skip();
    run.give_up();
    assert_eq!(doing(&mut run).0, 0);
    run.skip();
    run.retry();
    run.give_up();
    assert_eq!(run.advance(), Next::Busy);
}

/// It would link to nothing, or to what an earlier run left.
#[test]
fn what_needs_the_file_of_a_step_passed_over_fails() {
    let (_t, mut run) = started(&[BUILD, COPY, LINK, HEALTH, RESTART]);
    doing(&mut run);
    run.came(0, ok());
    doing(&mut run);
    run.came(1, Came::Failed("no".into()));
    run.skip();
    for step in [2, 3] {
        assert_eq!(run.advance(), Next::Asks);
        assert!(
            matches!(&run.states()[step], State::Failed(why) if why.contains("copy")),
            "{:?}",
            run.states()
        );
        run.skip();
    }
    assert_eq!(doing(&mut run).0, 4);
}

#[test]
fn many_files_leave_no_file_for_the_next() {
    let t = folder(&["app-1.jar"]);
    let r = recipe(
        t.path(),
        &joined(&[COPY, &format!("{COPY}many = true\n"), BUILD]),
    );
    let p = plan(&r, LINUX);
    let mut run = Run::new(Arc::new(r), values(), &p);
    doing(&mut run);
    run.came(0, sent("app-1.jar"));
    doing(&mut run);
    run.came(1, ok());
    let (_, what) = doing(&mut run);
    assert!(matches!(&what, Do::Run { env, .. } if env.iter().all(|(n, _)| n != "HDIR_FILE")));
}

#[test]
fn a_stop_waits_for_the_step_under_way() {
    let (_t, mut run) = started(&[BUILD, RESTART, LOG]);
    doing(&mut run);
    run.stop_after();
    assert!(run.is_stopping());
    assert_eq!(run.advance(), Next::Busy);
    run.came(0, ok());
    assert_eq!(run.advance(), Next::Over(End::Stopped(1)));
    assert_eq!(run.states(), [State::Done, State::Waiting, State::Waiting]);
    let said = run.summary();
    assert!(said.contains('1') && !said.contains('2'), "{said}");
    // a failure of the last step before the stop is still a failure
    let (_t, mut run) = started(&[BUILD, RESTART]);
    doing(&mut run);
    run.stop_after();
    run.came(0, Came::Failed("x".into()));
    assert_eq!(run.advance(), Next::Over(End::Stopped(0)));
    assert_eq!(run.states()[0], State::Failed("x".into()));
    // after the last step there is nothing to stop
    let (_t, mut run) = started(&[BUILD]);
    doing(&mut run);
    run.stop_after();
    run.came(0, ok());
    assert_eq!(run.advance(), Next::Over(End::Done));
}

#[test]
fn an_answer_of_another_step_changes_nothing() {
    let (_t, mut run) = started(&[BUILD, RESTART]);
    run.came(0, ok());
    assert_eq!(run.states()[0], State::Waiting);
    doing(&mut run);
    run.came(1, ok());
    assert_eq!(run.advance(), Next::Busy);
    run.came(0, Came::Failed("x".into()));
    run.came(0, ok());
    assert_eq!(run.advance(), Next::Asks);
}

const SYNC: &str = "sync = \"dist\"\nto = \"/srv/{v}/www\"\ndelete = true\n";

fn gone(names: &[&str]) -> Counts {
    Counts {
        new: 2,
        gone: names.iter().map(|n| n.as_bytes().to_vec()).collect(),
        ..Counts::default()
    }
}

#[test]
fn what_a_sync_would_delete_is_known_before_the_run() {
    let r = recipe(Path::new("/"), &joined(&[SYNC, RESTART]));
    let count = |s: &Sync, _: &AtomicBool| {
        assert_eq!(
            (&*s.from, &*s.to),
            (OsStr::new("dist"), OsStr::new("/srv/1/www"))
        );
        Ok(gone(&["a", "b"]))
    };
    let cancel = AtomicBool::new(false);
    let p = preview(&r, &values(), LINUX, Some(&count), &cancel);
    assert_eq!(p[0].counted, Some(Ok(gone(&["a", "b"]))));
    assert_eq!((stops(&p), deletes(&p)), (vec![false, false], 2));
    let mut run = Run::new(Arc::new(r.clone()), values(), &p);
    let known = |run: &mut Run| match doing(run) {
        (0, Do::Sync { known, .. }) => known,
        other => panic!("{other:?}"),
    };
    assert_eq!(known(&mut run), gone(&["a", "b"]).gone);
    // what was agreed to while it ran holds for another try as well
    run.agree(gone(&["c"]).gone);
    run.came(0, Came::Failed("x".into()));
    run.retry();
    assert_eq!(known(&mut run), gone(&["c"]).gone);
    // what gives way to another kind is deleted as well
    let count = |_: &Sync, _: &AtomicBool| {
        Ok(Counts {
            replaced: vec![b"link".to_vec()],
            ..gone(&["a"])
        })
    };
    let p = preview(&r, &values(), LINUX, Some(&count), &cancel);
    assert_eq!(deletes(&p), 2);
    let mut run = Run::new(Arc::new(r.clone()), values(), &p);
    assert_eq!(known(&mut run), gone(&["a", "link"]).gone);
    // not connected: nothing is counted, and nothing is known
    let p = preview(&r, &values(), LINUX, None, &cancel);
    assert_eq!((&p[0].counted, deletes(&p)), (&None, 0));
    let mut run = Run::new(Arc::new(r.clone()), values(), &p);
    assert!(known(&mut run).is_empty());
    // no shell, no rsync
    let server = Server { sh: false, ..LINUX };
    let count = |_: &Sync, _: &AtomicBool| panic!("asked");
    let p = preview(&r, &values(), server, Some(&count), &cancel);
    assert_eq!(stops(&p), [true, true]);
}

/// A step before it may still make what is missing.
#[test]
fn what_cannot_be_counted_yet_stops_only_when_nothing_can_change_it() {
    let t = folder(&["app-1.jar"]);
    const HERE: &str = "run = \"make\"\nwhere = \"local\"\ntimeout = \"5s\"\n";
    const THERE: &str = "run = \"mkdir x\"\nwhere = \"remote\"\ntimeout = \"5s\"\n";
    let here: fn() -> sync::No = || sync::No::Here("h".into());
    let there: fn() -> sync::No = || sync::No::There("t".into());
    let never: fn() -> sync::No = || sync::No::Never("n".into());
    for (before, no, stops) in [
        (&[][..], here, true),
        (&[], there, true),
        (&[], never, true),
        (&[ASKS], here, true),
        (&[ASKS], there, true),
        (&[HERE], here, false),
        (&[HERE], there, false),
        (&[HERE], never, true),
        (&[THERE], here, true),
        (&[THERE], there, false),
        (&[THERE], never, true),
        (&[COPY], there, false),
        (&[COPY], here, true),
        (&[DOCKER], there, false),
        (&[RESTART], there, false),
    ] {
        let r = recipe(t.path(), &joined(&[before, &[SYNC]].concat()));
        let count = |_: &Sync, _: &AtomicBool| Err(no());
        let p = preview(&r, &values(), LINUX, Some(&count), &AtomicBool::new(false));
        let last = p.last().unwrap();
        assert_eq!(last.stop.is_some(), stops, "{before:?} {:?}", no());
        assert_eq!(last.counted.is_some(), !stops, "{before:?} {:?}", no());
        assert_eq!(deletes(&p), 0);
    }
    // a sync before it may make the folder as well
    let two = SYNC.replace("/www", "/www/sub");
    let r = recipe(t.path(), &joined(&[SYNC, &two]));
    let count = |s: &Sync, _: &AtomicBool| match s.to.to_string_lossy().ends_with("sub") {
        true => Err(there()),
        false => Ok(Counts::default()),
    };
    let p = preview(&r, &values(), LINUX, Some(&count), &AtomicBool::new(false));
    assert_eq!(stops(&p), [false, false]);
}
