use super::*;
use crate::recipe_plan::Values;
use crate::recipe_run::{Server, State, preview};
use crate::services_run::fake::Fake;
use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

const LINUX: Server = Server {
    linux: true,
    sh: true,
    prod: false,
};

/// A job of `steps` in `dir/here`; its server is a stand-in that answers
/// nothing, `services` stands for `systemctl`.
fn job_with(dir: &Path, steps: &str, services: Arc<Fake>) -> Job {
    let base = dir.join("here");
    fs::create_dir_all(&base).unwrap();
    let steps: String = (steps.split("--\n"))
        .map(|s| format!("[[recipes.steps]]\n{s}\n"))
        .collect();
    let text = format!("[[recipes]]\nname = \"a\"\nserver = \"s\"\n{steps}");
    let mut all = crate::recipes::parse(&text, &base, None).unwrap();
    let recipe = Arc::new(all.remove(0).recipe.unwrap());
    let values = Values {
        file: None,
        date: "20270101-000000".into(),
        ask: Vec::new(),
    };
    let plan = preview(&recipe, &values, LINUX, &AtomicBool::new(false));
    let session = crate::testutil::session(crate::testutil::FakeCmd::new(|_| {
        crate::testutil::fail(1, "not here")
    }));
    let hands = Hands {
        session,
        services,
        base,
        shell: crate::recipe_exec::local_shell(),
        address: String::new(),
    };
    Job::new(
        "a".into(),
        "s".into(),
        Run::new(recipe, values, &plan),
        hands,
    )
}

fn job(dir: &Path, steps: &str) -> Job {
    job_with(dir, steps, Fake::new(|_| crate::testutil::ok("")))
}

/// The next thing the app is to do.
fn want(job: &mut Job) -> Want {
    let until = Instant::now() + Duration::from_secs(if cfg!(windows) { 60 } else { 30 });
    loop {
        if let Some(want) = job.tick() {
            return want;
        }
        assert!(Instant::now() < until, "nothing came: {:?}", job.run);
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn file(dir: &Path, name: &str) {
    let to = dir.join("here").join(name);
    fs::create_dir_all(to.parent().unwrap()).unwrap();
    fs::write(to, name).unwrap();
}

fn local(command: &str) -> String {
    format!("run = '{command}'\nwhere = \"local\"\ntimeout = \"60s\"\n")
}

const COPY: &str = "copy = \"*.jar\"\nto = \"/opt/app\"\n";
const RESTART: &str = "service = \"app\"\naction = \"restart\"\n";
const LOG: &str = "log = { unit = \"app\" }\n";

fn joined(steps: &[&str]) -> String {
    steps.join("--\n")
}

fn why(job: &Job) -> String {
    match &job.run.states()[job.run.at()] {
        State::Failed(why) => why.clone(),
        other => panic!("{other:?}"),
    }
}

#[test]
fn the_steps_follow_each_other_and_the_app_does_its_own() {
    let t = tempfile::tempdir().unwrap();
    file(t.path(), "a.jar");
    let services = Fake::new(|_| crate::testutil::ok(""));
    let steps = joined(&[&local("echo hello"), COPY, RESTART, LOG]);
    let mut job = job_with(t.path(), &steps, services);
    let batch = Batch {
        dir: t.path().join("here"),
        names: vec!["a.jar".into()],
        to: "/opt/app".into(),
    };
    assert_eq!(want(&mut job), Want::Copy(batch));
    assert_eq!(job.run.states()[1], State::Running);
    assert_eq!(job.tick(), None, "it waits for the copy");
    job.copied(Ok(()));
    // not root: systemctl is for the terminal
    let Want::Terminal(argv) = want(&mut job) else {
        panic!()
    };
    assert!(argv.iter().any(|a| a == "restart"), "{argv:?}");
    assert_eq!(job.tick(), None, "it waits for the terminal");
    job.ran(Ok(0));
    let Want::Follow(Do::LogUnit { unit, .. }) = want(&mut job) else {
        panic!()
    };
    assert_eq!(unit, "app.service");
    assert_eq!(job.tick(), None, "it waits for the log to open");
    job.ran(Ok(0));
    assert_eq!(want(&mut job), Want::Over(End::Done));
    assert!(job.run.states().iter().all(|s| *s == State::Done));
}

#[test]
fn the_output_is_that_of_the_step_under_way() {
    let t = tempfile::tempdir().unwrap();
    let steps = joined(&[&local("echo one"), &local("echo two; exit 3")]);
    let mut job = job(t.path(), &steps);
    assert_eq!(want(&mut job), Want::Asks);
    assert_eq!(job.output().lines(), ["two"]);
    assert!(why(&job).contains('3'));
}

#[test]
fn a_failed_step_is_asked_about_once_and_done_again_or_passed_over() {
    let t = tempfile::tempdir().unwrap();
    // it fails until the file is there
    let steps = joined(&[&local("cat ready"), &local("echo end")]);
    let mut first = job(t.path(), &steps);
    assert_eq!(want(&mut first), Want::Asks);
    assert_eq!(first.tick(), None, "asked once");
    first.retry();
    assert_eq!(want(&mut first), Want::Asks, "it failed again");
    file(t.path(), "ready");
    first.retry();
    assert_eq!(want(&mut first), Want::Over(End::Done));
    fs::remove_file(t.path().join("here/ready")).unwrap();
    let mut second = job(t.path(), &steps);
    assert_eq!(want(&mut second), Want::Asks);
    second.skip();
    assert_eq!(want(&mut second), Want::Over(End::Done));
    assert_eq!(second.run.states(), [State::Skipped, State::Done]);
    let mut third = job(t.path(), &steps);
    assert_eq!(want(&mut third), Want::Asks);
    third.give_up();
    assert_eq!(want(&mut third), Want::Over(End::Stopped(0)));
}

#[test]
fn a_copy_or_a_password_that_failed_fails_the_step() {
    let t = tempfile::tempdir().unwrap();
    file(t.path(), "a.jar");
    let mut job = job(t.path(), &joined(&[COPY, RESTART]));
    assert!(matches!(want(&mut job), Want::Copy(_)));
    job.copied(Err("full".into()));
    assert_eq!(want(&mut job), Want::Asks);
    assert_eq!(why(&job), "full");
    job.retry();
    assert!(matches!(want(&mut job), Want::Copy(_)), "sent once more");
    job.copied(Ok(()));
    assert!(matches!(want(&mut job), Want::Terminal(_)));
    job.ran(Ok(1));
    assert_eq!(want(&mut job), Want::Asks);
    assert!(why(&job).contains('1'));
    job.retry();
    assert!(matches!(want(&mut job), Want::Terminal(_)));
    job.ran(Err("no terminal".into()));
    assert_eq!(want(&mut job), Want::Asks);
    assert_eq!(why(&job), "no terminal");
    // an answer that nobody waits for
    job.ran(Ok(0));
    job.copied(Ok(()));
    assert_eq!(job.tick(), None);
    assert_eq!(why(&job), "no terminal");
}

/// Ended when the worker had just found that it takes `sudo`.
#[test]
fn a_step_that_was_ended_does_not_go_on_to_the_terminal() {
    let t = tempfile::tempdir().unwrap();
    let mut job = job(t.path(), RESTART);
    assert_eq!(job.tick(), None, "the worker has begun");
    std::thread::sleep(Duration::from_millis(200));
    job.cancel_step();
    assert_eq!(want(&mut job), Want::Asks);
    assert_eq!(why(&job), crate::session::cancelled_msg());
}

#[test]
fn a_log_that_does_not_open_is_a_failed_step() {
    let t = tempfile::tempdir().unwrap();
    let mut job = job(t.path(), LOG);
    assert!(matches!(want(&mut job), Want::Follow(_)));
    job.ran(Err("no thread".into()));
    assert_eq!(want(&mut job), Want::Asks);
    assert_eq!(why(&job), "no thread");
}

#[test]
fn what_changed_since_it_was_shown_is_not_sent() {
    let t = tempfile::tempdir().unwrap();
    file(t.path(), "a.jar");
    let mut job = job(t.path(), COPY);
    fs::write(t.path().join("here/a.jar"), "another one").unwrap();
    assert_eq!(want(&mut job), Want::Asks);
    assert!(why(&job).contains("a.jar"));
}

#[test]
fn files_of_several_folders_go_folder_by_folder() {
    let t = tempfile::tempdir().unwrap();
    for f in ["x/a.jar", "x/b.jar", "y/c.jar"] {
        file(t.path(), f);
    }
    let many = "copy = \"*/*.jar\"\nto = \"/opt/app\"\nmany = true\n";
    let mut one = job(t.path(), many);
    let mut sent = Vec::new();
    let mut next = Some(want(&mut one));
    while let Some(Want::Copy(b)) = next {
        let dir = b.dir.file_name().unwrap().to_owned();
        sent.push((dir, b.names));
        assert_eq!(one.run.states(), [State::Running]);
        next = one.copied(Ok(()));
    }
    assert_eq!(next, None);
    assert_eq!(want(&mut one), Want::Over(End::Done));
    let of = |dir: &str, names: &[&str]| {
        let names: Vec<OsString> = names.iter().map(Into::into).collect();
        (OsString::from(dir), names)
    };
    assert_eq!(sent, [of("x", &["a.jar", "b.jar"]), of("y", &["c.jar"])]);
    // one would take the place of the other on the server
    file(t.path(), "y/a.jar");
    let mut two = job(t.path(), many);
    assert_eq!(want(&mut two), Want::Asks);
    assert!(why(&two).contains("a.jar"));
}

#[test]
fn a_cancel_ends_the_step_and_a_stop_what_follows() {
    let t = tempfile::tempdir().unwrap();
    let sleep = match cfg!(windows) {
        true => "Start-Sleep 60",
        false => "sleep 60",
    };
    let steps = joined(&[&local(sleep), &local("echo end")]);
    let mut one = job(t.path(), &steps);
    assert_eq!(one.tick(), None);
    one.stop_after();
    let start = Instant::now();
    one.cancel_step();
    assert_eq!(want(&mut one), Want::Over(End::Stopped(0)));
    assert!(start.elapsed() < Duration::from_secs(50));
    // cancelled only: the step can be done again
    let mut two = job(t.path(), &steps);
    assert_eq!(two.tick(), None);
    two.cancel_step();
    assert_eq!(want(&mut two), Want::Asks);
    assert_eq!(why(&two), crate::session::cancelled_msg());
    two.retry();
    assert_eq!(two.tick(), None, "the old cancel does not count for it");
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(two.tick(), None);
    // stopped only: the step under way is done to its end
    let mut three = job(t.path(), &joined(&[&local("echo a"), &local("echo end")]));
    assert_eq!(three.tick(), None);
    three.stop_after();
    assert_eq!(want(&mut three), Want::Over(End::Stopped(1)));
}
