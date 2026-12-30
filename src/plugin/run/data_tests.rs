//! HDIR-519: the folder a plugin keeps its own data in. Everything is under a
//! temporary folder. The plugin's commands are started by the fake only; the
//! junction test of Windows runs `mklink`.

use std::fs;
use std::sync::atomic::AtomicBool;

use super::fake::Fake;
use super::*;

const TOML: &str = r#"api = 1
title = "p"
list = ["./list.sh", "{at}"]
places = true
[[actions]]
title = "quiet"
run = ["./list.sh", "{id}"]
show = "quiet"
[[actions]]
title = "view"
run = ["./list.sh", "{id}"]
show = "view"
[[actions]]
title = "screen"
run = ["./list.sh", "{id}"]
show = "screen"
[[actions]]
title = "gone"
run = ["no-such-tool-hdir-519", "{id}"]
show = "view"
"#;

const VAR: &str = "HDIR_PLUGIN_DATA";

struct Setup {
    tmp: tempfile::TempDir,
    job: Job,
}

impl Setup {
    fn parent(&self) -> PathBuf {
        self.job.config_dir.join("plugin-data")
    }

    fn data(&self) -> PathBuf {
        self.parent().join("p")
    }
}

/// A plugin that has been allowed and has not run yet.
fn setup_named(name: &str) -> Setup {
    let tmp = tempfile::tempdir().unwrap();
    let config_dir = tmp.path().join("설 정 'q'");
    let plugin_dir = config_dir.join("plugins").join(name);
    fs::create_dir_all(&plugin_dir).unwrap();
    fs::write(plugin_dir.join("plugin.toml"), TOML).unwrap();
    fs::write(plugin_dir.join("list.sh"), "one").unwrap();
    let mut job = Job {
        config_dir,
        plugin_dir,
        env: Env {
            dir: tmp.path().join("here"),
            lang: "en",
            ..Env::default()
        },
        ..Job::default()
    };
    let fake = Fake::default();
    let Answer::Ask { print, .. } = list(&job, &fake) else {
        panic!("not asked");
    };
    job.session = Some(print);
    Setup { tmp, job }
}

fn setup() -> Setup {
    setup_named("p")
}

fn list(job: &Job, runner: &dyn Runner) -> Answer {
    read(job, runner, &AtomicBool::new(false)).answer
}

fn order(s: &Setup, n: usize) -> Order {
    let plugin = find::load(&s.job.plugin_dir, "p".as_ref());
    Order {
        action: plugin.manifest.unwrap().actions[n].clone(),
        id: Some("a".into()),
        cells: Vec::new(),
        at: String::new(),
        files: Vec::new(),
        path: None,
        confirmed: None,
        answers: Vec::new(),
    }
}

fn go(s: &Setup, order: &Order, fake: &Fake) -> Acted {
    act(&s.job, order, fake, &AtomicBool::new(false))
}

/// The order with the yes to its command.
fn confirmed(s: &Setup, n: usize) -> Order {
    let mut order = order(s, n);
    if let Acted::Confirm(argv) = go(s, &order, &Fake::default()) {
        order.confirmed = Some(argv);
    }
    order
}

fn given(command: &Command) -> Option<Option<OsString>> {
    let found = command.env.iter().find(|(name, _)| name == VAR);
    found.map(|(_, value)| value.clone())
}

#[cfg(unix)]
fn mode_of(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

/// Says whether the folder was there when the command was started.
struct Looks(PathBuf, AtomicBool);

impl crate::plugin::run::Runner for Looks {
    fn run(&self, _: &Command, _: &AtomicBool) -> Result<Captured, Failed> {
        self.1.store(self.0.is_dir(), Ordering::SeqCst);
        Ok(Captured {
            bytes: b"a\n".to_vec(),
            truncated: false,
        })
    }
}

#[test]
fn the_data_folder_is_made_only_when_a_command_is_about_to_run() {
    let s = setup();
    // asked about, to be confirmed, and no longer what was seen
    let job = Job {
        session: None,
        ..s.job.clone()
    };
    list(&job, &Fake::default());
    let quiet = order(&s, 0);
    assert!(matches!(
        go(&s, &quiet, &Fake::default()),
        Acted::Confirm(_)
    ));
    let other = Order {
        confirmed: Some(vec!["no".into()]),
        ..quiet
    };
    assert!(matches!(go(&s, &other, &Fake::default()), Acted::Changed));
    // looked for, and a window that has gone before the command started
    find::find(&s.job.config_dir);
    read(&s.job, &Fake::default(), &AtomicBool::new(true));
    assert!(!s.parent().exists());

    let looks = Looks(s.data(), AtomicBool::new(false));
    assert!(matches!(list(&s.job, &looks), Answer::Listed(_)));
    assert!(looks.1.load(Ordering::SeqCst));
    #[cfg(unix)]
    assert_eq!((mode_of(&s.parent()), mode_of(&s.data())), (0o700, 0o700));
}

#[test]
fn every_kind_of_command_is_told_the_data_folder() {
    let s = setup();
    let want = Some(Some(s.data().into_os_string()));
    let fake = Fake::answering("a\n");
    list(&s.job, &*fake);
    assert_eq!(given(&fake.last()), want, "list");
    // a place inside
    let job = Job {
        at: "a/".into(),
        ..s.job.clone()
    };
    list(&job, &*fake);
    assert_eq!(given(&fake.last()), want, "place");
    for n in [0, 1] {
        fs::remove_dir_all(s.parent()).ok();
        let order = confirmed(&s, n);
        let got = go(&s, &order, &fake);
        assert!(matches!(got, Acted::Ran(_)), "{got:?}");
        assert_eq!(given(&fake.last()), want, "{n}");
        assert!(s.data().is_dir(), "{n}");
    }
    fs::remove_dir_all(s.parent()).unwrap();
    let got = go(&s, &confirmed(&s, 2), &fake);
    let Acted::Screen(command) = got else {
        panic!("{got:?}");
    };
    assert_eq!(given(&command), want, "screen");
    assert!(s.data().is_dir());
}

#[test]
fn a_folder_that_is_not_a_plugin_name_gets_no_variable() {
    for name in ["My_p", "p 한글", "-p"] {
        let s = setup_named(name);
        let fake = Fake::answering("a\n");
        assert!(matches!(list(&s.job, &*fake), Answer::Listed(_)), "{name}");
        // (an inherited one is taken out)
        assert_eq!(given(&fake.last()), Some(None), "{name}");
        assert!(!s.parent().exists(), "{name}");
    }
}

#[test]
fn what_is_written_into_the_data_folder_is_not_asked_about() {
    let mut s = setup();
    s.job.approve = s.job.session.take();
    let fake = Fake::answering("a\n");
    list(&s.job, &*fake);
    s.job.approve = None;
    fs::write(s.data().join("list.sh"), "two").unwrap();
    fs::write(s.data().join("플러그인 'x'"), "three").unwrap();
    assert!(matches!(list(&s.job, &*fake), Answer::Listed(_)));
}

#[test]
fn a_question_on_the_way_of_an_action_makes_no_folder() {
    let mut s = setup();
    s.job.session = None;
    let got = go(&s, &order(&s, 1), &Fake::default());
    assert!(matches!(got, Acted::Ask { .. }), "{got:?}");
    assert!(!s.parent().exists());
}

#[test]
fn a_command_that_cannot_be_made_makes_no_folder() {
    let s = setup();
    let got = go(&s, &order(&s, 3), &Fake::default());
    let Acted::Failed(why) = got else {
        panic!("{got:?}");
    };
    assert!(why.contains("no-such-tool-hdir-519"), "{why}");
    assert!(!s.parent().exists());
}

/// Neither the list nor an action starts; the reason names `folder`.
fn refused(s: &Setup, folder: &Path) {
    // (up to the colon after it: the one inside has the outer's path too)
    let named = format!("{}: ", drawable(&folder.to_string_lossy()));
    let fake = Fake::answering("a\n");
    for got in [
        match list(&s.job, &*fake) {
            Answer::Failed(why) => why,
            other => panic!("{other:?}"),
        },
        match go(s, &order(s, 1), &fake) {
            Acted::Failed(why) => why,
            other => panic!("{other:?}"),
        },
        match go(s, &confirmed(s, 2), &fake) {
            Acted::Failed(why) => why,
            other => panic!("{other:?}"),
        },
    ] {
        assert!(got.contains(&named), "{got}");
    }
    assert_eq!(fake.count(), 0);
}

#[test]
fn a_file_in_the_folder_s_place_runs_nothing() {
    let s = setup();
    fs::write(s.parent(), "x").unwrap();
    refused(&s, &s.parent());
    fs::remove_file(s.parent()).unwrap();
    fs::create_dir(s.parent()).unwrap();
    fs::write(s.data(), "x").unwrap();
    refused(&s, &s.data());
}

#[cfg(unix)]
#[test]
fn a_link_in_the_folder_s_place_runs_nothing_and_is_not_followed() {
    use std::os::unix::fs::symlink;
    for whole in [true, false] {
        let s = setup();
        let elsewhere = s.tmp.path().join("elsewhere");
        fs::create_dir(&elsewhere).unwrap();
        set_mode(&elsewhere, 0o755);
        if whole {
            symlink(&elsewhere, s.parent()).unwrap();
        } else {
            fs::create_dir(s.parent()).unwrap();
            symlink(&elsewhere, s.data()).unwrap();
        }
        refused(&s, &if whole { s.parent() } else { s.data() });
        assert_eq!(mode_of(&elsewhere), 0o755);
        assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 0);
    }
}

#[cfg(unix)]
#[test]
fn a_folder_of_one_s_own_is_closed_to_the_others() {
    let s = setup();
    fs::create_dir_all(s.data()).unwrap();
    set_mode(&s.parent(), 0o755);
    set_mode(&s.data(), 0o755);
    let got = list(&s.job, &*Fake::answering("a\n"));
    assert!(matches!(got, Answer::Listed(_)), "{got:?}");
    assert_eq!((mode_of(&s.parent()), mode_of(&s.data())), (0o700, 0o700));
}

#[cfg(unix)]
#[test]
fn a_folder_that_others_can_write_runs_nothing_and_is_left_so() {
    for whole in [true, false] {
        let s = setup();
        fs::create_dir_all(s.data()).unwrap();
        let open = if whole { s.parent() } else { s.data() };
        set_mode(&open, 0o777);
        refused(&s, &open);
        assert_eq!(mode_of(&open), 0o777);
    }
}

#[cfg(windows)]
#[test]
fn a_junction_in_the_folder_s_place_runs_nothing() {
    let s = setup();
    let elsewhere = s.tmp.path().join("elsewhere");
    fs::create_dir(&elsewhere).unwrap();
    let made = std::process::Command::new("cmd")
        .args(["/c", "mklink", "/J"])
        .arg(s.parent())
        .arg(&elsewhere)
        .output()
        .unwrap();
    assert!(made.status.success(), "{made:?}");
    refused(&s, &s.parent());
    assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 0);
}

/// The folder can be made by nobody: a full disk, a read-only one.
#[cfg(unix)]
#[test]
fn where_no_folder_can_be_made_the_commands_run_without_the_variable() {
    let s = setup();
    let fake = Fake::answering("a\n");
    /// (else the temporary folder cannot be removed)
    struct Open(PathBuf);
    impl Drop for Open {
        fn drop(&mut self) {
            set_mode(&self.0, 0o700);
        }
    }
    let open = Open(s.job.config_dir.clone());
    set_mode(&open.0, 0o500);
    let reply = read(&s.job, &*fake, &AtomicBool::new(false));
    let kept = given(&fake.last());
    let got = go(&s, &order(&s, 1), &fake);
    let screen = go(&s, &confirmed(&s, 2), &fake);
    drop(open);
    assert!(matches!(reply.answer, Answer::Listed(_)), "{reply:?}");
    let why = reply.no_data.expect("it is said");
    assert!(
        why.contains(&*drawable(&s.parent().to_string_lossy())),
        "{why}"
    );
    assert_eq!(kept, Some(None), "list");
    assert!(matches!(got, Acted::Ran(_)), "{got:?}");
    assert_eq!(given(&fake.last()), Some(None), "action");
    let Acted::Screen(command) = screen else {
        panic!("{screen:?}");
    };
    assert_eq!(given(&command), Some(None), "screen");
    assert!(!s.parent().exists());
    // and with it once it can
    let reply = read(&s.job, &*fake, &AtomicBool::new(false));
    assert_eq!(reply.no_data, None);
    assert_eq!(given(&fake.last()), Some(Some(s.data().into())));
}
