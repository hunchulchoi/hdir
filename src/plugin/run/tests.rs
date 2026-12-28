use std::fs;
use std::path::Path;
use std::sync::atomic::AtomicBool;

use super::fake::Fake;
use super::*;

const TOML: &str = r#"api = 1
title = "파드"
list = ["./list 한글.sh", "-v", "{dir}"]
[[actions]]
title = "삭제"
run = ["kubectl", "delete", "a b", "he's", "{{x}}", "\u202e", "--", "{id}"]
"#;

struct Setup {
    tmp: tempfile::TempDir,
    job: Job,
}

fn setup(toml: &str) -> Setup {
    let tmp = tempfile::tempdir().unwrap();
    let plugin_dir = tmp.path().join("plugins/p");
    fs::create_dir_all(&plugin_dir).unwrap();
    fs::write(plugin_dir.join("plugin.toml"), toml).unwrap();
    fs::write(plugin_dir.join("list 한글.sh"), "one").unwrap();
    let job = Job {
        config_dir: tmp.path().to_path_buf(),
        plugin_dir,
        env: Env {
            dir: tmp.path().join("here"),
            file: Some(tmp.path().join("here/a \"q\"")),
            offline: true,
            lang: "en",
        },
        ..Job::default()
    };
    Setup { tmp, job }
}

fn go(job: &Job, fake: &Fake) -> Answer {
    read(job, fake, &AtomicBool::new(false)).answer
}

fn asked(job: &Job, fake: &Fake) -> (String, Vec<String>) {
    match go(job, fake) {
        Answer::Ask { print, commands } => (print, commands),
        other => panic!("not asked: {other:?}"),
    }
}

fn listed(job: &Job, fake: &Fake) -> Listing {
    match go(job, fake) {
        Answer::Listed(l) => l,
        other => panic!("not listed: {other:?}"),
    }
}

fn failed(job: &Job, fake: &Fake) -> String {
    match go(job, fake) {
        Answer::Failed(why) => why,
        other => panic!("not failed: {other:?}"),
    }
}

/// The job with the yes to what is there now.
fn yes(job: &Job) -> Job {
    let (print, _) = asked(job, &Fake::default());
    Job {
        approve: Some(print),
        ..job.clone()
    }
}

#[test]
fn nothing_starts_before_the_yes_and_every_command_is_named() {
    let s = setup(TOML);
    let fake = Fake::answering("a\n");
    let (print, commands) = asked(&s.job, &fake);
    assert_eq!((fake.count(), print.len()), (0, 64));
    assert_eq!(
        commands,
        [
            "list: \"./list 한글.sh\" -v {dir}",
            "삭제: kubectl delete \"a b\" \"he's\" {{x}} \\u{202e} -- {id}",
        ]
    );
    // asked again as long as there is no yes
    asked(&s.job, &fake);
    assert_eq!(fake.count(), 0);
}

#[test]
fn a_yes_runs_the_checked_program_and_is_remembered() {
    let s = setup(TOML);
    let fake = Fake::answering("a\tb\n");
    let job = yes(&s.job);
    assert_eq!(listed(&job, &fake).rows[0].cells, ["a", "b"]);
    let ran = fake.last();
    let dir = &s.job.env.dir;
    assert_eq!(
        ran.argv,
        [
            s.job.plugin_dir.join("list 한글.sh").into_os_string(),
            "-v".into(),
            dir.clone().into_os_string(),
        ]
    );
    assert_eq!(ran.cwd, s.job.plugin_dir);
    let env = |name: &str| {
        let found = ran.env.iter().find(|(n, _)| n == name);
        found.expect(name).1.clone()
    };
    assert_eq!(env("HDIR_PLUGIN_API"), Some("1".into()));
    assert_eq!(env("HDIR_DIR"), Some(dir.clone().into()));
    assert_eq!(env("HDIR_FILE"), s.job.env.file.clone().map(Into::into));
    assert_eq!(env("HDIR_LANG"), Some("en".into()));
    assert_eq!(env("HDIR_OFFLINE"), Some("1".into()));
    // the yes was written: the next reading needs none
    listed(&s.job, &fake);
    assert_eq!(fake.count(), 2);
}

#[test]
fn what_is_not_there_is_taken_out_of_the_environment() {
    let s = setup(TOML);
    let fake = Fake::answering("a\n");
    let mut job = yes(&s.job);
    job.env.file = None;
    job.env.offline = false;
    listed(&job, &fake);
    for name in ["HDIR_FILE", "HDIR_OFFLINE"] {
        assert!(fake.last().env.contains(&(name.into(), None)), "{name}");
    }
}

#[test]
fn a_changed_file_is_asked_about_again_and_not_started() {
    let s = setup(TOML);
    let fake = Fake::answering("a\n");
    listed(&yes(&s.job), &fake);
    fs::write(s.job.plugin_dir.join("list 한글.sh"), "two").unwrap();
    asked(&s.job, &fake);
    fs::write(s.job.plugin_dir.join("list 한글.sh"), "one").unwrap();
    listed(&s.job, &fake);
    let other = TOML.replace("\"-v\"", "\"-vv\"");
    fs::write(s.job.plugin_dir.join("plugin.toml"), other).unwrap();
    let (_, commands) = asked(&s.job, &fake);
    assert!(commands[0].contains("-vv"), "{commands:?}");
    assert_eq!(fake.count(), 2);
}

#[test]
fn a_yes_does_not_reach_files_changed_after_the_question() {
    let s = setup(TOML);
    let fake = Fake::answering("a\n");
    let job = yes(&s.job);
    fs::write(s.job.plugin_dir.join("list 한글.sh"), "two").unwrap();
    asked(&job, &fake);
    assert_eq!(fake.count(), 0);
}

#[test]
fn a_yes_that_cannot_be_written_holds_for_the_window() {
    let s = setup(TOML);
    let fake = Fake::answering("a\n");
    let mut job = yes(&s.job);
    fs::create_dir(crate::plugin::approval::file(&job.config_dir)).unwrap();
    let reply = read(&job, &*fake, &AtomicBool::new(false));
    assert!(reply.unsaved.is_some());
    assert_eq!(fake.count(), 1);
    job.session = job.approve.take();
    listed(&job, &fake);
}

#[test]
fn a_bare_name_is_what_the_path_gives() {
    let s = setup("api = 1\ntitle = \"t\"\nlist = [\"tool-hdir-test\"]\n");
    let fake = Fake::answering("a\n");
    let bin = s.tmp.path().join("bin");
    fs::create_dir(&bin).unwrap();
    let tool = bin.join(format!("tool-hdir-test{}", std::env::consts::EXE_SUFFIX));
    fs::write(&tool, "").unwrap();
    #[cfg(unix)]
    mode(&tool, 0o755);
    let mut job = yes(&s.job);
    job.search = Some(std::env::join_paths([&bin]).unwrap());
    listed(&job, &fake);
    assert_eq!(Path::new(&fake.last().argv[0]), tool);
    job.search = None;
    assert!(failed(&job, &fake).contains("tool-hdir-test"));
    assert_eq!(fake.count(), 1);
}

#[cfg(unix)]
fn mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

#[cfg(unix)]
#[test]
fn files_others_can_write_are_not_started_even_with_a_yes() {
    let s = setup(TOML);
    let fake = Fake::answering("a\n");
    let job = yes(&s.job);
    mode(&job.plugin_dir.join("list 한글.sh"), 0o757);
    failed(&job, &fake);
    assert_eq!(fake.count(), 0);
}

#[test]
fn a_broken_plugin_is_a_failure_and_nothing_starts() {
    let s = setup("api = 2");
    let fake = Fake::default();
    failed(&s.job, &fake);
    fs::remove_file(s.job.plugin_dir.join("plugin.toml")).unwrap();
    failed(&s.job, &fake);
    assert_eq!(fake.count(), 0);
}

#[test]
fn a_cancelled_reading_starts_nothing() {
    let s = setup(TOML);
    let fake = Fake::default();
    let job = yes(&s.job);
    read(&job, &fake, &AtomicBool::new(true));
    assert_eq!(fake.count(), 0);
}

#[test]
fn a_failure_is_the_first_stderr_line_and_no_output_is_no_rows() {
    let s = setup(TOML);
    let fake = Fake::answering("");
    let job = yes(&s.job);
    assert!(listed(&job, &fake).rows.is_empty());
    fake.say(Err("\u{1b}[31mno cluster\u{1b}[0m\u{202e}"));
    let why = failed(&job, &fake);
    assert!(why.ends_with("no cluster"), "{why:?}");
}
