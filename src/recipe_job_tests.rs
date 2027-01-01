use super::*;
use crate::recipe_plan::Values;
use crate::recipe_run::{Server, State, preview};
use crate::recipe_secret::Secrets;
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
        secrets: Secrets::read(&recipe.steps, |_| Some("q7-secret".into())),
    };
    let plan = preview(&recipe, &values, LINUX, None, &AtomicBool::new(false));
    let session = crate::testutil::session(crate::testutil::FakeCmd::new(|_| {
        crate::testutil::fail(1, "not here")
    }));
    let hands = Hands {
        docker: Arc::new(crate::docker_run::Unavailable),
        session,
        services,
        base,
        of_folder: false,
        shell: crate::recipe_exec::local_shell(),
        address: String::new(),
        rsync: "rsync".into(),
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

fn fates(job: &Job) -> Vec<Fate> {
    job.fates("ended")
}

#[test]
fn a_step_that_failed_may_have_done_half_of_its_work() {
    let t = tempfile::tempdir().unwrap();
    let mut j = job(t.path(), &joined(&[&local("exit 3"), &local("exit 0")]));
    assert_eq!(want(&mut j), Want::Asks);
    let why = || crate::tr!("종료 코드 {}", "exit code {}", 3);
    let not = || Fate::Nothing(crate::i18n::t("시작하지 않음", "not started").into());
    assert_eq!(fates(&j), [Fate::Partly(why()), not()]);
    j.skip();
    assert!(matches!(want(&mut j), Want::Over(_)));
    let passed = crate::tr!("{} (건너뜀)", "{} (passed over)", why());
    assert_eq!(fates(&j), [Fate::Partly(passed), Fate::Done]);
}

/// What the first try did is not undone by a second that did not begin.
#[test]
fn a_second_try_that_does_not_begin_leaves_what_the_first_did() {
    let t = tempfile::tempdir().unwrap();
    let mut j = job(t.path(), &local("exit 3"));
    assert_eq!(want(&mut j), Want::Asks);
    j.retry();
    assert_eq!(fates(&j), [Fate::Partly("ended".into())]);
    // (the folder it runs in is gone)
    fs::remove_dir_all(t.path().join("here")).unwrap();
    assert_eq!(want(&mut j), Want::Asks);
    assert!(matches!(&fates(&j)[0], Fate::Partly(_)), "{:?}", fates(&j));
}

#[test]
fn a_step_that_could_not_begin_did_nothing() {
    let t = tempfile::tempdir().unwrap();
    let mut j = job(t.path(), &local("exit 0"));
    fs::remove_dir_all(t.path().join("here")).unwrap();
    assert_eq!(want(&mut j), Want::Asks);
    assert!(matches!(&fates(&j)[0], Fate::Nothing(_)), "{:?}", fates(&j));
}

/// A check only looks, whatever it says.
#[test]
fn a_check_that_fails_did_nothing() {
    let t = tempfile::tempdir().unwrap();
    let steps = "check = { port = 80 }\ntimeout = \"1s\"\nevery = \"1s\"";
    let mut j = job(t.path(), steps);
    assert_eq!(want(&mut j), Want::Asks);
    assert!(matches!(&fates(&j)[0], Fate::Nothing(_)), "{:?}", fates(&j));
}

/// Of the files of two folders the first went, the second did not.
#[test]
fn a_copy_that_sent_some_of_its_files_is_partly_done() {
    for sent in [false, true] {
        let t = tempfile::tempdir().unwrap();
        file(t.path(), "x/a.jar");
        file(t.path(), "y/b.jar");
        let mut j = job(t.path(), "copy = \"*/*.jar\"\nto = \"/srv\"\nmany = true");
        assert!(matches!(want(&mut j), Want::Copy(_)));
        // (as hdir ends)
        assert_eq!(fates(&j), [Fate::Nothing("ended".into())]);
        if sent {
            assert!(matches!(j.copied(Ok(())), Some(Want::Copy(_))));
        }
        j.copied(Err("no".into()));
        assert_eq!(want(&mut j), Want::Asks);
        let no = "no".to_string();
        let expected = if sent {
            Fate::Partly(no)
        } else {
            Fate::Nothing(no)
        };
        assert_eq!(fates(&j), [expected]);
    }
}

/// Whatever became of the step before it.
#[test]
fn what_one_step_did_is_not_said_of_the_next() {
    for first in [COPY, &local("exit 3")] {
        let t = tempfile::tempdir().unwrap();
        file(t.path(), "a.jar");
        let mut j = job(t.path(), &joined(&[first, &local("exit 0")]));
        match want(&mut j) {
            Want::Copy(_) => {
                j.copied(Ok(()));
            }
            _ => j.skip(),
        }
        fs::remove_dir_all(t.path().join("here")).unwrap();
        assert_eq!(want(&mut j), Want::Asks);
        assert!(matches!(&fates(&j)[1], Fate::Nothing(_)), "{:?}", fates(&j));
    }
}

#[test]
fn a_service_did_something_only_if_it_got_the_terminal() {
    let t = tempfile::tempdir().unwrap();
    let mut j = job(t.path(), RESTART);
    assert!(matches!(want(&mut j), Want::Terminal(_)));
    j.ran(Err("no terminal".into()));
    assert_eq!(fates(&j), [Fate::Nothing("no terminal".into())]);
    j.retry();
    assert!(matches!(want(&mut j), Want::Terminal(_)));
    j.ran(Ok(1));
    assert!(matches!(&fates(&j)[0], Fate::Partly(_)), "{:?}", fates(&j));
}

/// Why a step failed goes into the journal and the record of failures.
#[test]
fn a_failure_does_not_tell_a_secret_of_any_step() {
    let t = tempfile::tempdir().unwrap();
    let first = local("echo \"$TOKEN\"") + "secret = [\"TOKEN\"]\n";
    let mut j = job(t.path(), &joined(&[&first, RESTART]));
    assert!(matches!(want(&mut j), Want::Terminal(_)));
    j.ran(Err("no q7-secret here".into()));
    assert_eq!(why(&j), "no *** here");
    assert_eq!(fates(&j)[1], Fate::Nothing("no *** here".into()));
}

/// The jobs know better than their end what of a copy is on the server.
#[test]
fn a_copy_that_ended_early_did_something_if_the_jobs_say_so() {
    let t = tempfile::tempdir().unwrap();
    file(t.path(), "a.jar");
    let mut j = job(t.path(), COPY);
    j.sent_some();
    assert!(matches!(want(&mut j), Want::Copy(_)));
    // (said too early, of nothing)
    assert_eq!(fates(&j), [Fate::Nothing("ended".into())]);
    j.sent_some();
    assert_eq!(fates(&j), [Fate::Partly("ended".into())]);
    j.copied(Err("no".into()));
    assert_eq!(want(&mut j), Want::Asks);
    assert_eq!(fates(&j), [Fate::Partly("no".into())]);
}

/// Stopped after `r`, before the step began once more: hdir goes on.
#[test]
fn a_run_that_was_stopped_does_not_say_that_hdir_ended() {
    let t = tempfile::tempdir().unwrap();
    let mut j = job(t.path(), &local("exit 3"));
    assert_eq!(want(&mut j), Want::Asks);
    j.retry();
    assert_eq!(fates(&j), [Fate::Partly("ended".into())]);
    j.stop_after();
    assert_eq!(want(&mut j), Want::Over(End::Stopped(0)));
    let why = t2("여기서 멈춤", "stopped here");
    assert_eq!(fates(&j), [Fate::Partly(why)]);
}

const ASKS: &str = "confirm = \"go on?\"\n";

#[test]
fn a_question_is_asked_once_and_nothing_goes_on_without_an_answer() {
    let t = tempfile::tempdir().unwrap();
    let mut job = job(t.path(), &joined(&[ASKS, &local("echo after")]));
    assert!(!job.is_asking());
    job.answered(true);
    assert_eq!(want(&mut job), Want::Question("go on?".into()));
    assert!(job.is_asking());
    // what answers for the terminal or a copy is no answer to it
    job.ran(Ok(0));
    job.copied(Ok(()));
    job.look_again();
    for _ in 0..20 {
        assert_eq!(job.tick(), None);
    }
    assert_eq!(job.run.states()[0], State::Running);
    job.answered(true);
    assert!(!job.is_asking());
    assert_eq!(want(&mut job), Want::Over(End::Done));
    assert_eq!(job.output().lines(), ["after"]);
    assert_eq!(fates(&job), [Fate::Done, Fate::Done]);
}

#[test]
fn a_no_ends_the_run_and_is_no_failure() {
    let t = tempfile::tempdir().unwrap();
    let steps = joined(&[&local("echo one"), ASKS, &local("echo two")]);
    let mut job = job(t.path(), &steps);
    assert_eq!(want(&mut job), Want::Question("go on?".into()));
    job.answered(false);
    assert!(!job.is_asking());
    assert_eq!(want(&mut job), Want::Over(End::Stopped(1)));
    let states = [State::Done, State::Waiting, State::Waiting];
    assert_eq!(job.run.states(), states);
    let none = Fate::Nothing(t2("시작하지 않음", "not started"));
    assert_eq!(fates(&job), [Fate::Done, none.clone(), none]);
}

fn t2(ko: &'static str, en: &'static str) -> String {
    crate::i18n::t(ko, en).into()
}

/// A late answer must not end, or pass over, a command that runs.
#[test]
fn an_answer_to_no_question_changes_nothing() {
    let t = tempfile::tempdir().unwrap();
    for yes in [true, false] {
        let mut job = job(t.path(), &joined(&[&local("exit 3"), ASKS]));
        assert_eq!(job.tick(), None);
        job.answered(yes);
        assert_eq!(job.run.states()[0], State::Running);
        assert_eq!(want(&mut job), Want::Asks);
        job.answered(yes);
        assert!(why(&job).contains('3'));
    }
}

#[test]
fn a_run_that_was_to_stop_does_so_after_the_answer() {
    let t = tempfile::tempdir().unwrap();
    let mut job = job(t.path(), &joined(&[ASKS, &local("echo two")]));
    want(&mut job);
    job.stop_after();
    assert_eq!(job.tick(), None);
    job.answered(true);
    assert_eq!(want(&mut job), Want::Over(End::Stopped(1)));
}

#[test]
fn a_container_that_failed_may_have_done_something() {
    use crate::docker_run::fake::Fake as Docker;
    let t = tempfile::tempdir().unwrap();
    let list = "{\"ID\":\"0123456789ab\",\"Names\":\"web\"}\n";
    for (list, partly) in [(list, true), ("", false)] {
        let mut job = job(t.path(), "docker = \"web\"\naction = \"restart\"\n");
        job.hands.docker = Docker::new(move |a| match a[0].as_str() {
            "ps" => crate::testutil::ok(list),
            _ => crate::testutil::fail(1, "no"),
        });
        assert_eq!(want(&mut job), Want::Asks);
        let got = fates(&job);
        assert_eq!(matches!(got[0], Fate::Partly(_)), partly, "{got:?}");
    }
}

/// A `sync` with a program of the test's own in the place of rsync: it counts
/// what stands in `gone`, and writes into `ran` what it was told to do.
#[cfg(unix)]
mod syncs {
    use super::*;
    use crate::testutil::program;

    fn start(t: &Path, known: &[&str]) -> Job {
        fs::create_dir_all(t.join("server/www")).unwrap();
        file(t, "dist/a");
        let rsync = t.join("rsync");
        let text = format!(
            "cd '{}' || exit 9\ncase \"$*\" in\n--version) echo 'rsync  version 3.2.7';;\n\
*' -n '*) while read -r n; do [ ! -e \"server/www/$n\" ] || echo \"@@*deleting  |0|$n\"; done < gone;;\n\
*) echo \"$*\" >> ran; echo '@@<f+++++++++|1|a'; [ ! -e fails ] || exit 11;
[ ! -e late ] || {{ echo late >> gone; cp late server/www/late; }};;\nesac\n",
            t.display()
        );
        program(&rsync, &text);
        let version = "echo 'rsync  version 3.2.7'";
        crate::testutil::server_program(&t.join("server"), "rsync", version);
        gone(t, &["one", "two"]);
        let steps = format!(
            "sync = \"dist\"\nto = \"{}\"\ndelete = true\n",
            t.join("server/www").display()
        );
        let mut job = job(t, &format!("{steps}--\nconfirm = \"ok?\"\n"));
        job.hands.rsync = rsync.into();
        job.hands.session = crate::testutil::local_session(&t.join("server"));
        let known = known.iter().map(|k| k.as_bytes().to_vec()).collect();
        job.run.agree(known);
        job
    }

    fn gone(t: &Path, names: &[&str]) {
        fs::write(t.join("gone"), names.join("\n") + "\n").unwrap();
        for name in names {
            fs::write(t.join("server/www").join(name), "").unwrap();
        }
    }

    fn left(t: &Path) -> usize {
        fs::read_dir(t.join("server/www")).unwrap().count()
    }

    fn ran(t: &Path) -> usize {
        let text = fs::read_to_string(t.join("ran")).unwrap_or_default();
        text.lines().count()
    }

    #[test]
    fn what_was_not_shown_is_asked_about_before_anything_is_sent() {
        let t = tempfile::tempdir().unwrap();
        let mut job = start(t.path(), &["one"]);
        let Want::Deletes(ask) = want(&mut job) else {
            panic!("{:?}", job.run)
        };
        assert_eq!((ask.all, &ask.unseen[..]), (2, &["two".to_string()][..]));
        assert!(ask.to.ends_with("server/www"), "{}", ask.to);
        assert!(job.is_asking() && ran(t.path()) == 0);
        assert!(job.tick().is_none() && job.tick().is_none(), "asked once");
        // one more came while the question stood there
        gone(t.path(), &["one", "two", "three"]);
        job.answered(true);
        let Want::Deletes(ask) = want(&mut job) else {
            panic!("{:?}", job.run)
        };
        assert_eq!((ask.all, &ask.unseen[..]), (3, &["three".to_string()][..]));
        assert_eq!((ran(t.path()), left(t.path()) > 1), (0, true));
        // it fails on the way: another try does not ask for the same again
        fs::write(t.path().join("fails"), "").unwrap();
        job.answered(true);
        assert_eq!(want(&mut job), Want::Asks);
        assert!(
            matches!(fates(&job)[0], Fate::Partly(_)),
            "{:?}",
            fates(&job)
        );
        fs::remove_file(t.path().join("fails")).unwrap();
        job.retry();
        assert_eq!(want(&mut job), Want::Question("ok?".into()));
        assert_eq!((ran(t.path()), fates(&job)[0].clone()), (2, Fate::Done));
        assert_eq!(left(t.path()), 0);
        assert!(job.output().lines().is_empty(), "that of the next step");
    }

    #[test]
    fn a_no_deletes_nothing_and_sends_nothing() {
        let t = tempfile::tempdir().unwrap();
        let mut job = start(t.path(), &[]);
        assert!(matches!(want(&mut job), Want::Deletes(_)));
        job.answered(false);
        assert_eq!(want(&mut job), Want::Over(End::Stopped(0)));
        assert_eq!((ran(t.path()), left(t.path()) > 1), (0, true));
        assert!(matches!(fates(&job)[0], Fate::Nothing(_)));
    }

    /// What was shown is not asked about, also when there is less of it.
    #[test]
    fn what_was_shown_goes_without_another_question() {
        let t = tempfile::tempdir().unwrap();
        let mut job = start(t.path(), &["one", "two", "three"]);
        assert_eq!(want(&mut job), Want::Question("ok?".into()));
        assert_eq!((ran(t.path()), left(t.path())), (1, 0));
        // a yes to the next question is no yes to deleting
        job.answered(true);
        assert_eq!(want(&mut job), Want::Over(End::Done));
        assert_eq!(ran(t.path()), 1);
    }

    /// What came while it was sent stays, and that is said as long as the run
    /// is looked at.
    #[test]
    fn what_stays_on_the_server_is_told() {
        let t = tempfile::tempdir().unwrap();
        fs::write(t.path().join("late"), "").unwrap();
        let mut job = start(t.path(), &["one", "two"]);
        assert_eq!(want(&mut job), Want::Question("ok?".into()));
        assert_eq!(
            (left(t.path()), job.left(0)),
            (1, &["late".to_string()][..])
        );
        assert_eq!(fates(&job)[0], Fate::Done);
        job.answered(true);
        assert_eq!(want(&mut job), Want::Over(End::Done));
        assert_eq!((job.left(0).len(), job.left(1).len()), (1, 0));
    }

    /// The step was ended while it counted: nobody is asked.
    #[test]
    fn an_end_while_it_counts_asks_nothing() {
        let t = tempfile::tempdir().unwrap();
        let mut job = start(t.path(), &[]);
        assert!(job.tick().is_none());
        job.stop_after();
        job.cancel_step();
        assert_eq!(want(&mut job), Want::Over(End::Stopped(0)));
        assert_eq!((ran(t.path()), left(t.path()) > 1), (0, true));
        // it was counted just before the end
        let mut job = start(t.path(), &[]);
        assert!(job.tick().is_none());
        job.cancel_step();
        job.waits = Waits::Nothing;
        let counts = crate::recipe_sync::Counts::default();
        assert!(job.did(Did::Went(Went::Deletes(counts))).is_none());
        assert!(!job.is_asking());
        assert_eq!(job.tick(), Some(Want::Asks));
    }
}
