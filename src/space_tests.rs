use super::*;
use std::sync::Mutex;

const NOW: u64 = 1_800_000_000;

fn whole(bytes: u64) -> Option<Size> {
    Some(Size { bytes, whole: true })
}

/// An hdir whose Downloads, trash and disk are made up. What was asked is
/// in the list.
struct Fake {
    dir: tempfile::TempDir,
    env: Env,
    asked: Arc<Mutex<Vec<&'static str>>>,
}

fn fake(downloads: u64, trash: Option<u64>, disk: (u64, u64)) -> Fake {
    let dir = tempfile::tempdir().unwrap();
    let asked = Arc::new(Mutex::new(Vec::new()));
    let note = |what: &'static str| {
        let asked = Arc::clone(&asked);
        move || asked.lock().unwrap().push(what)
    };
    let (size, bin, room) = (note("downloads"), note("trash"), note("disk"));
    let folder = dir.path().join("받은 파일");
    let env = Env {
        file: dir.path().join("캐시 'x'").join("space-notice"),
        asks_about: None,
        downloads: Arc::new(move || Some(folder.clone())),
        size: Arc::new(move |_, _| {
            size();
            Some(downloads)
        }),
        trash: Arc::new(move |_| {
            bin();
            trash
        }),
        disk: Arc::new(move || {
            room();
            Some(disk)
        }),
    };
    Fake { dir, env, asked }
}

const ROOMY: (u64, u64) = (500 * GIB, 1000 * GIB);

impl Fake {
    fn look(&self, why: Why, now: u64) -> Report {
        self.asked.lock().unwrap().clear();
        let config = SpaceConfig::default();
        look(&self.env, &config, why, now, &AtomicBool::new(false))
    }

    fn asked(&self) -> Vec<&'static str> {
        let mut asked = self.asked.lock().unwrap().clone();
        asked.sort_unstable();
        asked
    }
}

#[test]
fn the_table_has_defaults_and_warns_about_odd_values() {
    let read = |text: &str| {
        let t: toml::Table = text.parse().unwrap();
        resolve_space(t.get("space_notice"))
    };
    let default = SpaceConfig {
        downloads: true,
        downloads_gb: 10,
        trash: true,
        trash_gb: 10,
        disk: true,
        disk_free_percent: 10,
    };
    assert_eq!(read(""), (default, Vec::new()));
    let (c, w) = read(
        "[space_notice]\ndownloads = false\ndownloads_gb = 3\ntrash = false\n\
         trash_gb = 100000\ndisk = false\ndisk_free_percent = 90\n",
    );
    let want = SpaceConfig {
        downloads: false,
        downloads_gb: 3,
        trash: false,
        trash_gb: 100_000,
        disk: false,
        disk_free_percent: 90,
    };
    assert_eq!((c, w.len()), (want, 0));
    assert!(!c.any() && default.any());
    for bad in [
        "space_notice = 10",
        "[space_notice]\ndownloads = 10",
        "[space_notice]\ndownloads_gb = 0",
        "[space_notice]\ndownloads_gb = 100001",
        "[space_notice]\ntrash_gb = 1.5",
        "[space_notice]\ntrash_gb = -1",
        "[space_notice]\ndisk_free_percent = 91",
        "[space_notice]\ndisk = \"off\"",
        "[space_notice]\ndownload = false",
    ] {
        let (c, w) = read(bad);
        assert_eq!((c, w.len()), (default, 1), "{bad}: {w:?}");
    }
}

#[test]
fn what_is_over_is_told_from_the_limit_on() {
    let config = SpaceConfig::default();
    let found = |downloads, trash, disk| Found {
        downloads: whole(downloads),
        trash: whole(trash),
        disk: Some(disk),
    };
    let whats = |f: Found, c: &SpaceConfig| -> Vec<What> {
        over(&f, c).iter().map(Over::what).collect::<Vec<_>>()
    };
    let ten = 10 * GIB;
    assert_eq!(whats(found(ten - 1, ten - 1, ROOMY), &config), []);
    assert_eq!(whats(found(ten, 0, ROOMY), &config), [What::Downloads]);
    assert_eq!(whats(found(0, ten, ROOMY), &config), [What::Trash]);
    // a tenth of 250 GB
    let disk = |free| found(0, 0, (free, 250 * GIB));
    assert_eq!(whats(disk(25 * GIB), &config), []);
    assert_eq!(whats(disk(25 * GIB - 1), &config), [What::Disk]);
    // a small share of a big disk is much all the same
    let big = |free| found(0, 0, (free, 8000 * GIB));
    assert_eq!(whats(big(100 * GIB), &config), []);
    assert_eq!(whats(big(100 * GIB - 1), &config), [What::Disk]);
    // no disk, or one that says nothing of itself
    assert_eq!(whats(found(0, 0, (0, 0)), &config), []);
    assert_eq!(whats(Found::default(), &config), []);
    // the settings decide
    let all = found(ten, ten, (0, 250 * GIB));
    let three = [What::Downloads, What::Trash, What::Disk];
    assert_eq!(whats(all, &config), three);
    for (i, what) in three.iter().enumerate() {
        let mut less = config;
        less.turn_off(*what);
        let mut left = three.to_vec();
        left.remove(i);
        assert_eq!(whats(all, &less), left);
    }
    let bigger = SpaceConfig {
        downloads_gb: 11,
        trash_gb: 11,
        ..config
    };
    assert_eq!(whats(all, &bigger), [What::Disk]);
    // no overflow
    let most = found(u64::MAX, u64::MAX, (u64::MAX, u64::MAX));
    let max = SpaceConfig {
        downloads_gb: MAX_GB,
        trash_gb: MAX_GB,
        ..config
    };
    assert_eq!(whats(most, &max), [What::Downloads, What::Trash]);
}

#[test]
fn settings_that_ask_for_more_are_told_from_those_that_ask_for_less() {
    let base = SpaceConfig::default();
    let with = |change: &dyn Fn(&mut SpaceConfig)| {
        let mut c = base;
        change(&mut c);
        c
    };
    let less = [
        with(&|_| {}),
        with(&|c| c.downloads = false),
        with(&|c| c.downloads_gb = 20),
        with(&|c| c.trash_gb = 20),
        with(&|c| c.disk_free_percent = 5),
    ];
    for c in less {
        assert!(!c.asks_more(&base), "{c:?}");
    }
    let more = [
        with(&|c| c.downloads_gb = 5),
        with(&|c| c.trash_gb = 5),
        with(&|c| c.disk_free_percent = 20),
    ];
    for c in more {
        assert!(c.asks_more(&base), "{c:?}");
    }
    assert!(base.asks_more(&SpaceConfig::off()));
    // the limit of what is off counts for nothing
    let mut off = SpaceConfig::off();
    off.downloads_gb = 1;
    assert!(!off.asks_more(&SpaceConfig::off()));
}

#[test]
fn a_look_with_nothing_to_say_is_kept_for_a_day_and_for_every_hdir() {
    let f = fake(GIB, Some(0), ROOMY);
    let report = f.look(Why::Due, NOW);
    let found = report.found.unwrap();
    assert_eq!((found.downloads, found.trash), (whole(GIB), whole(0)));
    assert_eq!(report.next, NOW + DAY);
    assert_eq!(f.asked(), ["disk", "downloads", "trash"]);
    let again = f.look(Why::Due, NOW + DAY - 1);
    assert_eq!((again.found, again.next), (None, NOW + DAY));
    assert!(f.asked().is_empty());
    assert!(f.look(Why::Due, NOW + DAY).found.is_some());
    // a clock that went back does not keep it quiet
    assert!(f.look(Why::Due, NOW - 5 * DAY).found.is_some());
}

#[test]
fn a_clock_set_back_a_little_keeps_the_week() {
    let f = fake(20 * GIB, None, ROOMY);
    told(&f.env.file, NOW);
    for back in [1, 3600, DAY] {
        assert_eq!(f.look(Why::Due, NOW - back).next, NOW + WEEK, "{back}");
        assert!(!claim(&f.env.file, NOW - back, Why::Due), "{back}");
    }
    assert!(f.look(Why::Due, NOW - DAY - 1).found.is_some());
}

#[test]
fn one_with_something_to_say_is_looked_at_again_until_it_was_told() {
    let f = fake(20 * GIB, None, ROOMY);
    for _ in 0..2 {
        let found = f.look(Why::Due, NOW).found.unwrap();
        assert_eq!((found.downloads, found.trash), (whole(20 * GIB), None));
    }
    let file = &f.env.file;
    assert!(claim(file, NOW, Why::Due));
    assert!(!claim(file, NOW, Why::Due), "one tells it");
    assert!(claim(file, NOW + CLAIM_SECS, Why::Due), "it never did");
    told(file, NOW + CLAIM_SECS);
    let until = NOW + CLAIM_SECS + WEEK;
    let quiet = f.look(Why::Due, until - 1);
    assert_eq!((quiet.found, quiet.next), (None, until));
    assert!(!claim(file, until - 1, Why::Due));
    assert!(f.look(Why::Due, until).found.is_some());
    // limits that ask for more are looked at now, whatever was told
    assert!(f.look(Why::Changed, NOW + CLAIM_SECS + 1).found.is_some());
    assert!(claim(file, NOW + CLAIM_SECS + 1, Why::Changed));
}

#[test]
fn what_is_off_is_not_even_looked_at() {
    let f = fake(20 * GIB, Some(20 * GIB), (0, GIB));
    let config = SpaceConfig {
        trash: true,
        ..SpaceConfig::off()
    };
    let cancel = AtomicBool::new(false);
    let report = look(&f.env, &config, Why::Due, NOW, &cancel);
    let want = Found {
        trash: whole(20 * GIB),
        ..Found::default()
    };
    assert_eq!(report.found, Some(want));
    assert_eq!(f.asked(), ["trash"]);
}

/// macOS asks the person as a program reads Downloads: not before they went
/// there themselves, from the same terminal.
#[test]
fn downloads_that_the_system_asks_about_is_read_once_it_was_opened() {
    let mut f = fake(20 * GIB, None, ROOMY);
    f.env.asks_about = Some("com.example.term".into());
    let report = f.look(Why::Due, NOW);
    assert!(report.downloads && report.unopened.len() == 1);
    assert_eq!(report.found.unwrap().downloads, None);
    assert_eq!(f.asked(), ["disk", "trash"]);
    // (that it looked today does not keep it waiting)
    let report = f.look(Why::Opened, NOW + 1);
    assert!(report.unopened.is_empty());
    assert_eq!(report.found.unwrap().downloads, whole(20 * GIB));
    assert!(f.look(Why::Due, NOW + 2).unopened.is_empty(), "it is kept");
    f.env.asks_about = Some("com.example.other".into());
    assert!(!f.look(Why::Changed, NOW + 3).unopened.is_empty());
    assert_eq!(f.asked(), ["disk", "trash"]);
    // no folder, nothing to open
    f.env.downloads = Arc::new(|| None);
    let report = f.look(Why::Changed, NOW + 3);
    assert!(!report.downloads && report.unopened.is_empty());
}

/// Which program it is cannot be told from another one: what is opened in the
/// one says nothing about the other.
#[test]
fn what_a_nameless_program_opened_is_not_kept() {
    let mut f = fake(20 * GIB, None, ROOMY);
    f.env.asks_about = Some(UNKNOWN.into());
    let found = f.look(Why::Opened, NOW).found.unwrap();
    assert_eq!(found.downloads, whole(20 * GIB), "it is open now");
    let report = f.look(Why::Due, NOW + DAY);
    assert_eq!(report.unopened.len(), 1);
    assert_eq!(report.found.unwrap().downloads, None);
}

/// `.Trash/<uid>` where `.Trash` is a real folder with the sticky bit, and
/// `.Trash-<uid>`; no folder twice, nothing is made.
#[cfg(unix)]
#[test]
fn the_trash_folders_are_those_of_the_home_and_of_each_disk() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let at = |p: &str| dir.path().join(p);
    for made in [
        "home",
        "a/.Trash/7",
        "a/.Trash-7",
        "b/.Trash/7",
        "c",
        "d",
        "real/7",
    ] {
        std::fs::create_dir_all(at(made)).unwrap();
    }
    let sticky = std::fs::Permissions::from_mode(0o1777);
    std::fs::set_permissions(at("a/.Trash"), sticky.clone()).unwrap();
    std::fs::set_permissions(at("real"), sticky).unwrap();
    std::os::unix::fs::symlink(at("real"), at("d/.Trash")).unwrap();
    std::os::unix::fs::symlink(at("a"), at("again")).unwrap();
    let disks = ["a", "b", "c", "d", "again", "none"].map(at);
    let got = trash_folders(Some(at("home")), &disks, 7);
    assert_eq!(got, ["home", "a/.Trash/7", "a/.Trash-7"].map(at));
    assert!(trash_folders(Some(at("none")), &[], 7).is_empty());
    // the person may have put their own elsewhere
    std::os::unix::fs::symlink(at("c"), at("moved")).unwrap();
    assert_eq!(trash_folders(Some(at("moved")), &[], 7), [at("moved")]);
    assert!(!at("c/.Trash-7").exists());
}

#[test]
fn a_look_that_was_stopped_says_so_and_is_no_look() {
    let mut f = fake(0, Some(0), ROOMY);
    f.env.size = Arc::new(|_, cancel| {
        cancel.store(true, Ordering::Relaxed);
        Some(GIB)
    });
    let report = f.look(Why::Due, NOW);
    let part = Size {
        bytes: GIB,
        whole: false,
    };
    assert_eq!(report.found.unwrap().downloads, Some(part));
    assert!(f.look(Why::Due, NOW + 1).found.is_some());
}

#[test]
fn a_file_that_is_no_such_file_is_as_none() {
    let f = fake(GIB, None, ROOMY);
    std::fs::create_dir(f.env.file.parent().unwrap()).unwrap();
    for text in [
        "",
        "checked\nquiet x\n",
        "checked 99999999999999999999999\n\u{0}",
    ] {
        std::fs::write(&f.env.file, text).unwrap();
        assert!(f.look(Why::Due, NOW).found.is_some(), "{text:?}");
    }
    std::fs::write(&f.env.file, [0xff; 20]).unwrap();
    assert!(f.look(Why::Due, NOW).found.is_some());
    let kept = Kept {
        checked: 5,
        quiet: 7,
        opened: vec!["a".into(), "b c".into()],
    };
    assert_eq!(Kept::parse(&kept.text()), kept);
    // where nothing can be kept, it is told all the same
    std::fs::write(f.dir.path().join("file"), "").unwrap();
    let nowhere = f.dir.path().join("file").join("space-notice");
    assert!(claim(&nowhere, NOW, Why::Due));
}

#[test]
fn the_program_with_the_window_is_the_one_macos_asks_about() {
    let app = |vars: &[(&str, &str)]| {
        let var = |key: &str| (vars.iter().find(|(k, _)| *k == key)).map(|(_, v)| v.to_string());
        this_app(var)
    };
    let bundle = ("__CFBundleIdentifier", "com.example.term");
    let term = ("TERM_PROGRAM", "내 term");
    let ssh = ("SSH_CONNECTION", "192.0.2.1 1 192.0.2.2 22");
    assert_eq!(app(&[]), UNKNOWN);
    assert_eq!(app(&[term, bundle]), "com.example.term");
    assert_eq!(app(&[term]), "__term");
    assert_eq!(app(&[term, bundle, ssh]), "ssh");
}

#[test]
fn the_size_of_a_folder_is_all_that_is_below_it() {
    let dir = tempfile::tempdir().unwrap();
    let deep = dir.path().join("하위 폴더").join("b");
    std::fs::create_dir_all(&deep).unwrap();
    std::fs::write(deep.join("x"), vec![1; 300_000]).unwrap();
    std::fs::write(dir.path().join("y"), vec![1; 200_000]).unwrap();
    let go = AtomicBool::new(false);
    let size = folder_size(dir.path(), &go).unwrap();
    assert!((500_000..1_000_000).contains(&size), "{size}");
    assert_eq!(folder_size(&dir.path().join("none"), &go), None);
}

/// By hand: the real sizes, only read.
#[test]
#[ignore = "reads the real trash and disk of this computer"]
fn the_real_trash_and_disk_answer() {
    let env = Env::real().unwrap();
    let start = std::time::Instant::now();
    println!("trash {:?}", (env.trash)(&AtomicBool::new(false)));
    println!("disk {:?} in {:?}", (env.disk)(), start.elapsed());
}
