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
        id: Some(id.into()),
        cells: Vec::new(),
        at: String::new(),
        files: Vec::new(),
        path: Some(s.job.config_dir.join("a 'b'")),
        confirmed: None,
        answers: Vec::new(),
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
    order.id = Some("b".into());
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

/// Real scripts in the temporary folder: they print, and write one file there.
#[cfg(unix)]
mod real {
    use super::*;

    const SCRIPT: &str = "#!/bin/sh\nbig() { head -c 3000000 /dev/zero | tr '\\0' a; }\n\
        case \"$1\" in\nbig) big; : > made ;;\nfail) big; exit 3 ;;\nslow) exec sleep 5 ;;\nesac\n";

    const TOML: &str = r#"api = 1
title = "p"
list = ["./list.sh"]
[[actions]]
title = "big"
run = ["./list.sh", "big"]
show = "quiet"
ask = false
[[actions]]
title = "fail"
run = ["./list.sh", "fail"]
show = "quiet"
ask = false
[[actions]]
title = "slow"
run = ["./list.sh", "slow"]
show = "quiet"
ask = false
timeout_ms = 200
[[actions]]
title = "view"
run = ["./list.sh", "big"]
show = "view"
"#;

    fn scripted() -> Setup {
        let s = setup();
        fs::write(s.job.plugin_dir.join("plugin.toml"), TOML).unwrap();
        crate::testutil::write_script(&s.job.plugin_dir.join("list.sh"), SCRIPT);
        allow(&s);
        s
    }

    fn done(s: &Setup, n: usize) -> Acted {
        act(&s.job, &order(s, n, "a"), &System, &AtomicBool::new(false))
    }

    #[test]
    fn a_quiet_command_that_prints_more_than_is_kept_runs_to_its_end() {
        let s = scripted();
        let got = done(&s, 0);
        let Acted::Ran(out) = got else {
            panic!("{got:?}");
        };
        assert!(out.truncated);
        assert!(s.job.plugin_dir.join("made").exists(), "cut short");
    }

    #[test]
    fn a_quiet_command_that_prints_much_and_fails_is_a_failure() {
        let s = scripted();
        let got = done(&s, 1);
        assert!(
            matches!(&got, Acted::Failed(w) if w.contains("exit 3")),
            "{got:?}"
        );
    }

    #[test]
    fn a_view_is_still_ended_where_the_output_is_cut() {
        let s = scripted();
        let got = done(&s, 3);
        assert!(matches!(&got, Acted::Ran(o) if o.truncated), "{got:?}");
    }

    #[test]
    fn a_quiet_command_out_of_time_may_have_stopped_part_way() {
        let s = scripted();
        let got = done(&s, 2);
        assert!(
            matches!(&got, Acted::Failed(w) if w.contains("중간에 멈췄을 수 있음")),
            "{got:?}"
        );
    }
}

#[test]
fn a_quiet_action_has_its_own_time_and_a_view_the_plugin_s() {
    let s = setup();
    let toml = TOML
        .replace(
            "list = [\"./list.sh\"]",
            "list = [\"./list.sh\"]\ntimeout_ms = 7000",
        )
        .replace("show = \"quiet\"", "show = \"quiet\"\nask = false");
    let longer = format!(
        "{toml}[[actions]]\ntitle = \"long\"\nrun = [\"./list.sh\"]\nshow = \"quiet\"\n\
         ask = false\ntimeout_ms = 120000\n"
    );
    fs::write(s.job.plugin_dir.join("plugin.toml"), longer).unwrap();
    allow(&s);
    let fake = Fake::default();
    let time = |n: usize| {
        go(&s, &order(&s, n, "a"), &fake);
        fake.last().timeout.as_secs()
    };
    assert_eq!([time(0), time(1), time(3)], [600, 7, 120]);
}

#[cfg(unix)]
#[test]
fn with_an_approval_file_others_can_write_nothing_runs() {
    use std::os::unix::fs::PermissionsExt;
    let s = setup();
    allow(&s);
    let file = crate::plugin::approval::file(&s.job.config_dir);
    fs::set_permissions(&file, fs::Permissions::from_mode(0o666)).unwrap();
    let fake = Fake::default();
    let got = go(&s, &order(&s, 1, "a"), &fake);
    assert!(
        matches!(&got, Acted::Failed(w) if w.contains("plugin-approvals.toml")),
        "{got:?}"
    );
    let cancel = AtomicBool::new(false);
    let got = read(&s.job, &fake, &cancel).answer;
    assert!(matches!(got, Answer::Failed(_)), "{got:?}");
    // nor with the yes just given
    let job = Job {
        approve: Some("x".into()),
        session: Some("x".into()),
        ..s.job.clone()
    };
    let got = read(&job, &fake, &cancel).answer;
    assert!(matches!(got, Answer::Failed(_)), "{got:?}");
    assert_eq!(fake.count(), 0);
}

const PLACES: &str = r#"api = 1
title = "p"
places = true
list = ["./list.sh", "ls", "{at}"]
[[actions]]
title = "up"
run = ["./list.sh", "put", "--", "{at}", "{files}"]
show = "quiet"
[[actions]]
title = "rm"
run = ["./list.sh", "rm", "--", "{at}{id}"]
show = "quiet"
"#;

fn places() -> Setup {
    let s = setup();
    fs::write(s.job.plugin_dir.join("plugin.toml"), PLACES).unwrap();
    allow(&s);
    s
}

#[test]
fn the_list_is_told_the_place() {
    let s = places();
    let job = Job {
        at: "b/한 글/".into(),
        ..s.job.clone()
    };
    let fake = Fake::default();
    read(&job, &fake, &AtomicBool::new(false));
    assert_eq!(fake.last().argv[1..], ["ls", "b/한 글/"]);
}

#[test]
fn an_action_gets_the_place_and_the_files_of_its_order() {
    let s = places();
    let files = vec![s.job.config_dir.join("a b"), s.job.config_dir.join("'한'")];
    let mut order = order(&s, 0, "x");
    order.id = None;
    order.at = "b/".into();
    order.files = files.clone();
    let argv = confirm(&s, &order, &Fake::default());
    assert_eq!(argv[1..4], ["put", "--", "b/"]);
    let paths: Vec<OsString> = files.into_iter().map(Into::into).collect();
    assert_eq!(argv[4..], paths);
}

#[test]
fn a_place_means_nothing_to_a_plugin_that_has_none_any_more() {
    let s = places();
    let order = Order {
        at: "b/".into(),
        ..order(&s, 1, "x")
    };
    let off = PLACES.replace("places = true", "places = false");
    let off = off.replace(", \"{at}\"]", "]").replace("{at}", "");
    fs::write(s.job.plugin_dir.join("plugin.toml"), off).unwrap();
    allow(&s);
    let plugin = find::load(&s.job.plugin_dir, "p".as_ref());
    let order = Order {
        action: plugin.manifest.unwrap().actions[1].clone(),
        ..order
    };
    let fake = Fake::default();
    assert!(matches!(go(&s, &order, &fake), Acted::Changed));
    assert_eq!(fake.count(), 0);
}

/// HDIR-550: what the fields of an action are filled in with.
#[test]
fn an_action_with_fields_runs_with_all_of_its_answers_or_not_at_all() {
    let s = setup();
    let form = r#"
[[actions]]
title = "form"
run = ["./list.sh"]
show = "view"
[[actions.fields]]
name = "how"
label = "How"
choices = ["a", "b"]
[[actions.fields]]
name = "text"
label = "Text"
lines = 3
"#;
    fs::write(
        s.job.plugin_dir.join("plugin.toml"),
        format!("{TOML}{form}"),
    )
    .unwrap();
    allow(&s);
    let fake = Fake::answering("done");
    let mut order = order(&s, 3, "a");
    let texts = |all: &[&str]| all.iter().map(|a| a.to_string()).collect::<Vec<_>>();
    for bad in [&[][..], &["a"], &["c", ""], &["a", "\0"], &["a", "", ""]] {
        order.answers = texts(bad);
        let got = go(&s, &order, &fake);
        assert!(matches!(got, Acted::Failed(_)), "{bad:?}: {got:?}");
    }
    assert_eq!(fake.count(), 0);
    order.answers = texts(&["b", "-x\n$(y)"]);
    assert!(matches!(go(&s, &order, &fake), Acted::Ran(_)));
    let ran = fake.last();
    assert_eq!(ran.argv.len(), 1, "nothing of it is on the command line");
    let value = |name: &str| {
        let mut all = ran.env.iter().filter(|(n, _)| n == name);
        let (_, value) = all.next().unwrap();
        assert!(all.next().is_none());
        value.clone().unwrap()
    };
    assert_eq!(value("HDIR_FIELD_HOW"), "b");
    assert_eq!(value("HDIR_FIELD_TEXT"), "-x\n$(y)");
    // the same action, but other fields than the form had
    let other = form.replace("Text", "Other");
    fs::write(
        s.job.plugin_dir.join("plugin.toml"),
        format!("{TOML}{other}"),
    )
    .unwrap();
    assert!(matches!(go(&s, &order, &fake), Acted::Ask { .. }));
    allow(&s);
    assert!(matches!(go(&s, &order, &fake), Acted::Changed));
    assert_eq!(fake.count(), 1);
}
