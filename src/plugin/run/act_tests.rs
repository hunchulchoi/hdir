//! HDIR-482: the worker's side of an action. Nothing is started but by the
//! fake, which keeps what it was asked.

use std::fs;
use std::sync::atomic::AtomicBool;

use super::fake::Fake;
use super::*;

/// The name of an action stands for its `show`.
const TOML: &str = r#"api = 1
title = "p"
list = ["./list.sh"]
[[actions]]
title = "quiet"
run = ["./list.sh", "a b", "--", "{id}", "{path}", "{dir}"]
show = "quiet"
[[actions]]
title = "view"
run = ["./list.sh", "{id}"]
show = "view"
[[actions]]
title = "screen"
run = ["./list.sh", "--", "{id}"]
ask = false
"#;

const ID: &str = "-x 'a' \"한글\"";

struct Setup {
    _tmp: tempfile::TempDir,
    job: Job,
}

fn setup() -> Setup {
    let tmp = tempfile::tempdir().unwrap();
    let plugin_dir = tmp.path().join("plugins/p");
    fs::create_dir_all(&plugin_dir).unwrap();
    fs::write(plugin_dir.join("plugin.toml"), TOML).unwrap();
    fs::write(plugin_dir.join("list.sh"), "one").unwrap();
    let job = Job {
        config_dir: tmp.path().to_path_buf(),
        plugin_dir,
        env: Env {
            dir: tmp.path().join("here"),
            file: None,
            offline: false,
            lang: "en",
        },
        ..Job::default()
    };
    Setup { _tmp: tmp, job }
}

/// Allow the plugin, as the first question does.
fn allow(s: &Setup) {
    let fake = Fake::default();
    let cancel = AtomicBool::new(false);
    let Answer::Ask { print, .. } = read(&s.job, &fake, &cancel).answer else {
        panic!("not asked");
    };
    let job = Job {
        approve: Some(print),
        ..s.job.clone()
    };
    read(&job, &fake, &cancel);
}

fn order(s: &Setup, n: usize, id: &str) -> Order {
    let plugin = find::load(&s.job.plugin_dir, "p".as_ref());
    Order {
        action: plugin.manifest.unwrap().actions[n].clone(),
        id: id.into(),
        path: Some(s.job.config_dir.join("a 'b'")),
        confirmed: None,
    }
}

fn go(s: &Setup, order: &Order, fake: &Fake) -> Acted {
    act(&s.job, order, fake, &AtomicBool::new(false))
}

fn confirm(s: &Setup, order: &Order, fake: &Fake) -> Vec<OsString> {
    match go(s, order, fake) {
        Acted::Confirm(argv) => argv,
        other => panic!("not to be confirmed: {other:?}"),
    }
}

#[test]
fn an_action_of_a_plugin_that_is_not_allowed_starts_nothing() {
    let s = setup();
    let fake = Fake::default();
    let got = go(&s, &order(&s, 1, "a"), &fake);
    assert!(matches!(got, Acted::Ask { .. }), "{got:?}");
    assert_eq!(fake.count(), 0);
}

#[test]
fn a_file_changed_after_the_yes_asks_again_and_the_action_does_not_run() {
    let s = setup();
    allow(&s);
    fs::write(s.job.plugin_dir.join("list.sh"), "two").unwrap();
    let fake = Fake::default();
    let got = go(&s, &order(&s, 1, "a"), &fake);
    assert!(matches!(got, Acted::Ask { .. }), "{got:?}");
    assert_eq!(fake.count(), 0);
}

#[test]
fn a_command_that_is_asked_about_is_handed_back_and_only_the_confirmed_one_runs() {
    let s = setup();
    allow(&s);
    let fake = Fake::answering("done");
    let mut order = order(&s, 0, ID);
    let argv = confirm(&s, &order, &fake);
    assert_eq!(fake.count(), 0);
    let expected: [OsString; 6] = [
        s.job.plugin_dir.join("list.sh").into(),
        "a b".into(),
        "--".into(),
        ID.into(),
        order.path.clone().unwrap().into(),
        s.job.env.dir.clone().into(),
    ];
    assert_eq!(argv, expected);
    order.confirmed = Some(argv);
    let got = go(&s, &order, &fake);
    assert!(
        matches!(&got, Acted::Ran(c) if c.bytes == b"done"),
        "{got:?}"
    );
    assert_eq!(fake.last().argv, expected);
    assert_eq!(fake.last().cwd, s.job.plugin_dir);
}

#[test]
fn a_confirmed_command_that_is_no_longer_the_same_does_not_run() {
    let s = setup();
    allow(&s);
    let fake = Fake::default();
    let mut order = order(&s, 0, "a");
    order.confirmed = Some(confirm(&s, &order, &fake));
    order.id = "b".into();
    let got = go(&s, &order, &fake);
    assert!(matches!(got, Acted::Changed), "{got:?}");
    assert_eq!(fake.count(), 0);
}

#[test]
fn an_action_that_is_not_in_the_plugin_as_it_is_now_does_not_run() {
    let s = setup();
    allow(&s);
    let fake = Fake::default();
    let mut order = order(&s, 1, "a");
    order.action.title = "gone".into();
    let got = go(&s, &order, &fake);
    assert!(matches!(got, Acted::Changed), "{got:?}");
    assert_eq!(fake.count(), 0);
}

#[test]
fn a_view_action_runs_without_a_question() {
    let s = setup();
    allow(&s);
    let fake = Fake::answering("out");
    let got = go(&s, &order(&s, 1, "a"), &fake);
    assert!(matches!(got, Acted::Ran(_)), "{got:?}");
    assert_eq!(fake.count(), 1);
}

#[test]
fn a_screen_action_is_handed_back_and_not_run_by_the_worker() {
    let s = setup();
    allow(&s);
    let fake = Fake::default();
    let got = go(&s, &order(&s, 2, "a b"), &fake);
    let Acted::Screen(command) = got else {
        panic!("{got:?}");
    };
    assert_eq!(command.argv[2], "a b");
    assert_eq!(command.cwd, s.job.plugin_dir);
    assert_eq!(fake.count(), 0);
}

#[test]
fn an_id_that_would_be_read_as_an_option_is_refused() {
    let s = setup();
    allow(&s);
    let fake = Fake::default();
    let got = go(&s, &order(&s, 1, "-rf"), &fake);
    assert!(
        matches!(&got, Acted::Failed(w) if w.contains("{id}")),
        "{got:?}"
    );
    assert_eq!(fake.count(), 0);
}

#[test]
fn a_failure_says_that_the_action_failed_and_the_first_line() {
    let s = setup();
    allow(&s);
    let fake = Fake::default();
    fake.say(Err("boom\u{1b}[31m 한글"));
    let got = go(&s, &order(&s, 1, "a"), &fake);
    let Acted::Failed(why) = got else {
        panic!("{got:?}");
    };
    assert!(why.ends_with(": boom 한글"), "{why}");
    assert!(!why.contains("목록") && !why.contains("list"), "{why}");
}

#[test]
fn the_command_shown_keeps_every_word_whole() {
    let long = "긴".repeat(300);
    let argv: Vec<OsString> = ["/p/x", "a b", "he's", "", "\u{202e}", &long]
        .iter()
        .map(Into::into)
        .collect();
    assert_eq!(
        command_line(&argv),
        format!("/p/x \"a b\" \"he's\" \"\" \\u{{202e}} {long}")
    );
}
