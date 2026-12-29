use std::fs;

use serde_json::json;

use super::*;
use crate::plugin::registry::{SOURCE, Status, status};
use crate::plugin::testkit::{Fake, folder, plugin};
use crate::plugin::{approval, find, root, run, trust};

const HDIR: Version = Version(0, 1, 48);

struct Env {
    tmp: tempfile::TempDir,
    config: PathBuf,
}

fn env() -> Env {
    let tmp = tempfile::tempdir().unwrap();
    let config = tmp.path().join("설정 folder's");
    Env { tmp, config }
}

impl Env {
    fn bundle(&self, serial: u64, plugins: &[Fake]) -> Bundle {
        folder(self.tmp.path(), serial, plugins)
    }

    fn dir(&self) -> PathBuf {
        self.config.join("plugins").join("a")
    }

    fn script(&self) -> String {
        fs::read_to_string(self.dir().join("list.sh")).unwrap()
    }

    fn put(&self, serial: u64, text: &str) -> Result<Done, String> {
        let b = self.bundle(serial, &[plugin("a", text)]);
        install(&self.config, &b, &b.index.entries[0], HDIR)
    }

    fn up(&self, serial: u64, text: &str, overwrite: bool) -> Result<Updated, String> {
        let b = self.bundle(serial, &[plugin("a", text)]);
        update(&self.config, &b, &b.index.entries[0], HDIR, overwrite)
    }

    /// Nothing of a plugin that was half done.
    fn staged(&self) -> Vec<String> {
        let Ok(dir) = fs::read_dir(staging_dir(&self.config)) else {
            return Vec::new();
        };
        dir.map(|e| e.unwrap().file_name().into_string().unwrap())
            .filter(|n| n != ".lock" && !n.starts_with(".use-"))
            .collect()
    }

    fn print(&self) -> String {
        let p = find::load(&self.dir(), "a".as_ref());
        let manifest = p.manifest.as_ref().unwrap();
        let files = trust::folder_files(&self.dir(), manifest, false).unwrap();
        trust::fingerprint(&self.dir(), &p.source, &files).unwrap()
    }
}

#[test]
fn an_install_is_a_plugin_with_a_record_and_no_approval() {
    let e = env();
    let done = e.put(5, "1").unwrap();
    assert_eq!(done.warnings, Vec::<String>::new());
    assert!(e.script().contains("echo 1"));
    let found = find::find(&e.config);
    assert_eq!(found.plugins.len(), 1);
    let r = &records(&e.config).unwrap()[0];
    assert_eq!(
        (r.name.as_str(), r.serial, r.source.as_str()),
        ("a", 5, SOURCE)
    );
    assert_eq!(r.version, "1.0.0");
    assert_eq!(r.files.len(), 2);
    assert_eq!(edited(&e.dir(), r), Ok(vec![]));
    assert_eq!(seen_serial(&e.config, SOURCE), Ok(Some(5)));
    assert!(!approval::file(&e.config).exists());
    assert_eq!(e.staged(), Vec::<String>::new());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: PathBuf| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(e.dir()), 0o755);
        assert_eq!(mode(e.dir().join("list.sh")), 0o755);
        assert_eq!(mode(e.dir().join("plugin.toml")), 0o644);
        assert_eq!(mode(records_file(&e.config)) & 0o022, 0);
    }
}

#[test]
fn what_is_there_is_not_installed_over() {
    let e = env();
    fs::create_dir_all(e.dir()).unwrap();
    fs::write(e.dir().join("mine"), "x").unwrap();
    assert!(e.put(5, "1").is_err());
    assert_eq!(fs::read_dir(e.dir()).unwrap().count(), 1);
    assert_eq!(records(&e.config).unwrap(), []);
    assert_eq!(e.staged(), Vec::<String>::new());
}

#[test]
fn a_plugin_that_cannot_be_used_or_does_not_match_leaves_nothing() {
    let e = env();
    let mut bad = plugin("a", "1");
    bad.files[0].1 = "api = 9\n".into();
    let mut nofile = plugin("a", "1");
    nofile.files[0].1 = "api = 1\ntitle = \"t\"\nlist = [\"./gone\"]\n".into();
    for (serial, p) in [(5, bad), (6, nofile)] {
        let b = e.bundle(serial, &[p]);
        assert!(install(&e.config, &b, &b.index.entries[0], HDIR).is_err());
    }
    let b = e.bundle(7, &[plugin("a", "1")]);
    fs::write(b.path.join("plugins/a/list.sh"), "other").unwrap();
    assert!(install(&e.config, &b, &b.index.entries[0], HDIR).is_err());
    assert!(!e.dir().exists());
    assert_eq!(records(&e.config).unwrap(), []);
    assert_eq!(e.staged(), Vec::<String>::new());
}

#[test]
fn withdrawn_and_newer_are_not_installed() {
    let e = env();
    for extra in [
        json!({"withdrawn": "broken"}),
        json!({"min_hdir": "9.0.0"}),
        json!({"plugin_api": 2}),
    ] {
        let mut p = plugin("a", "1");
        p.extra = extra.clone();
        let b = e.bundle(5, &[p]);
        let why = install(&e.config, &b, &b.index.entries[0], HDIR).unwrap_err();
        assert!(why.contains('a'), "{extra}: {why}");
        assert!(!e.dir().exists(), "{extra}");
    }
}

#[test]
fn an_update_replaces_the_files_and_the_question_comes_back() {
    let e = env();
    e.put(5, "1").unwrap();
    let before = e.print();
    approval::remember(&e.config, &e.dir(), &before).unwrap();
    assert!(matches!(e.up(6, "2", false), Ok(Updated::Updated(_))));
    assert!(e.script().contains("echo 2"));
    assert_ne!(e.print(), before);
    assert!(!approval::approved(&e.config, &e.dir(), &e.print()));
    assert!(!approval::approved(&e.config, &e.dir(), &before));
    assert_eq!(records(&e.config).unwrap()[0].serial, 6);
    assert_eq!(seen_serial(&e.config, SOURCE), Ok(Some(6)));
    assert_eq!(e.staged(), Vec::<String>::new());
}

/// The fingerprint does not see a file the script reads by itself.
#[test]
fn an_approval_does_not_outlive_an_update_that_keeps_the_fingerprint() {
    let e = env();
    let with = |serial, lib: &str| {
        let mut p = plugin("a", "1");
        p.files.push(("lib.sh", format!("echo {lib}\n")));
        e.bundle(serial, &[p])
    };
    let b = with(5, "old");
    install(&e.config, &b, &b.index.entries[0], HDIR).unwrap();
    let print = e.print();
    approval::remember(&e.config, &e.dir(), &print).unwrap();
    let b = with(6, "new");
    update(&e.config, &b, &b.index.entries[0], HDIR, false).unwrap();
    assert_eq!(e.print(), print);
    assert!(!approval::approved(&e.config, &e.dir(), &print));
}

#[test]
fn an_edited_plugin_is_kept_unless_told_to_overwrite() {
    for change in ["changed", "added", "removed"] {
        let e = env();
        e.put(5, "1").unwrap();
        match change {
            "changed" => fs::write(e.dir().join("list.sh"), "mine").unwrap(),
            "added" => fs::write(e.dir().join("places"), "mine").unwrap(),
            _ => fs::remove_file(e.dir().join("list.sh")).unwrap(),
        }
        let why = e.up(6, "2", false).unwrap_err();
        let file = if change == "added" {
            "places"
        } else {
            "list.sh"
        };
        assert!(
            why.contains(file) && why.contains("--overwrite-edited"),
            "{why}"
        );
        assert_eq!(records(&e.config).unwrap()[0].serial, 5);
        if change == "added" {
            assert!(e.dir().join("places").exists());
        }
        let done = e.up(6, "2", true);
        assert!(matches!(done, Ok(Updated::Updated(_))), "{change}");
        assert!(e.script().contains("echo 2"), "{change}");
        assert!(!e.dir().join("places").exists());
    }
}

#[cfg(unix)]
#[test]
fn a_link_in_the_plugin_counts_as_edited_and_is_not_followed() {
    let e = env();
    e.put(5, "1").unwrap();
    let away = e.tmp.path().join("away");
    fs::create_dir(&away).unwrap();
    fs::write(away.join("keep"), "x").unwrap();
    std::os::unix::fs::symlink(&away, e.dir().join("link")).unwrap();
    let r = records(&e.config).unwrap().remove(0);
    assert_eq!(edited(&e.dir(), &r), Ok(vec!["link".to_string()]));
    e.up(6, "2", true).unwrap();
    assert!(away.join("keep").exists());
}

#[test]
fn an_older_bundle_than_the_installed_one_does_not_update() {
    let e = env();
    e.put(6, "2").unwrap();
    assert!(e.up(5, "1", false).is_err());
    assert!(e.up(5, "1", true).is_err());
    assert!(e.script().contains("echo 2"));
    assert_eq!(seen_serial(&e.config, SOURCE), Ok(Some(6)));
}

#[test]
fn the_same_files_are_current_and_the_serial_moves_on() {
    let e = env();
    e.put(5, "1").unwrap();
    let print = e.print();
    approval::remember(&e.config, &e.dir(), &print).unwrap();
    assert!(matches!(e.up(7, "1", false), Ok(Updated::Current)));
    assert!(approval::approved(&e.config, &e.dir(), &print));
    // so a bundle from between does not take it back
    assert!(e.up(6, "0", false).is_err());
}

#[test]
fn an_update_needs_a_record_and_a_folder() {
    let e = env();
    assert!(e.up(5, "1", false).is_err(), "not installed");
    fs::create_dir_all(e.dir()).unwrap();
    assert!(e.up(5, "1", true).is_err(), "the user's own");
    assert_eq!(fs::read_dir(e.dir()).unwrap().count(), 0);
}

#[test]
fn a_bad_new_version_leaves_the_old_one() {
    let e = env();
    e.put(5, "1").unwrap();
    let mut bad = plugin("a", "2");
    bad.files[0].1 = "api = 9\n".into();
    let b = e.bundle(6, &[bad]);
    assert!(update(&e.config, &b, &b.index.entries[0], HDIR, false).is_err());
    assert!(e.script().contains("echo 1"));
    assert_eq!(records(&e.config).unwrap()[0].serial, 5);
    assert_eq!(e.staged(), Vec::<String>::new());
}

#[test]
fn a_failed_swap_puts_the_old_one_back() {
    let tmp = tempfile::tempdir().unwrap();
    let [new, dest, old] = ["new", "dest", "old"].map(|n| tmp.path().join(n));
    for (dir, text) in [(&new, "new"), (&dest, "old")] {
        fs::create_dir(dir).unwrap();
        fs::write(dir.join("f"), text).unwrap();
    }
    let failing = |from: &Path, to: &Path| match from == new {
        true => Err(io::Error::other("no")),
        false => fs::rename(from, to),
    };
    assert!(swap(&new, &dest, &old, 1, failing).is_err());
    assert_eq!(fs::read_to_string(dest.join("f")).unwrap(), "old");
    assert!(!old.exists());
    swap(&new, &dest, &old, 1, |a: &Path, b: &Path| fs::rename(a, b)).unwrap();
    assert_eq!(fs::read_to_string(dest.join("f")).unwrap(), "new");
    assert_eq!(fs::read_to_string(old.join("f")).unwrap(), "old");
}

#[test]
fn left_over_staging_is_cleared_and_a_plugin_moved_aside_comes_back() {
    let e = env();
    let staging = staging_dir(&e.config);
    let dirs = ["hdir-abc", "a.old", "b.old", "someone's"];
    for name in dirs {
        fs::create_dir_all(staging.join(name)).unwrap();
        fs::write(staging.join(name).join("f"), name).unwrap();
    }
    fs::create_dir_all(e.config.join("plugins").join("b")).unwrap();
    let mut sha = crate::checksum::Sha256::new();
    sha.update(b"a.old");
    let record = Record {
        name: "a".into(),
        source: SOURCE.into(),
        version: "1.0.0".into(),
        serial: 5,
        files: BTreeMap::from([("f".into(), sha.finalize_hex())]),
    };
    save_record(&e.config, &[], record).unwrap();
    #[cfg(unix)]
    {
        let away = e.tmp.path().join("away");
        fs::create_dir(&away).unwrap();
        fs::write(away.join("keep"), "x").unwrap();
        std::os::unix::fs::symlink(&away, staging.join("hdir-link")).unwrap();
    }
    clean_staging(&e.config);
    assert!(!staging.join("hdir-abc").exists());
    assert!(!staging.join("b.old").exists());
    assert!(staging.join("someone's").exists());
    assert_eq!(fs::read_to_string(e.dir().join("f")).unwrap(), "a.old");
    #[cfg(unix)]
    assert!(e.tmp.path().join("away/keep").exists());
}

#[cfg(unix)]
#[test]
fn files_of_records_that_others_can_write_stop_installs() {
    use std::os::unix::fs::PermissionsExt;
    let e = env();
    e.put(5, "1").unwrap();
    let all = fs::Permissions::from_mode(0o666);
    fs::set_permissions(records_file(&e.config), all.clone()).unwrap();
    assert!(records(&e.config).is_err());
    assert!(e.up(6, "2", true).is_err());
    let b = e.bundle(6, &[plugin("b", "1")]);
    assert!(install(&e.config, &b, &b.index.entries[0], HDIR).is_err());
    assert!(!e.config.join("plugins/b").exists());
    assert!(e.script().contains("echo 1"));
    let own = fs::Permissions::from_mode(0o600);
    fs::set_permissions(records_file(&e.config), own).unwrap();
    fs::set_permissions(seen_file(&e.config), all).unwrap();
    assert!(seen_serial(&e.config, SOURCE).is_err());
}

#[test]
fn a_records_file_that_is_not_understood_is_kept() {
    let e = env();
    fs::create_dir_all(&e.config).unwrap();
    crate::config::write_through(&records_file(&e.config), "[[plugin]\n").unwrap();
    assert!(e.put(5, "1").is_err());
    assert!(!e.dir().exists());
    let kept = fs::read_to_string(records_file(&e.config)).unwrap();
    assert_eq!(kept, "[[plugin]\n");
}

#[test]
fn the_status_follows_the_folder() {
    let e = env();
    let b = e.bundle(5, &[plugin("a", "1")]);
    let entry = &b.index.entries[0];
    let now = || {
        let records = records(&e.config).unwrap();
        status(entry, 5, HDIR, here(&e.config, &records, "a"))
    };
    assert_eq!(now(), Status::NotInstalled);
    fs::create_dir_all(e.dir()).unwrap();
    assert_eq!(now(), Status::Own);
    fs::remove_dir(e.dir()).unwrap();
    install(&e.config, &b, entry, HDIR).unwrap();
    assert_eq!(now(), Status::Installed);
    fs::write(e.dir().join("list.sh"), "x").unwrap();
    assert_eq!(now(), Status::Edited);
    fs::remove_dir_all(e.dir()).unwrap();
    assert_eq!(now(), Status::NotInstalled);
    // and it can be installed again
    install(&e.config, &b, entry, HDIR).unwrap();
    assert_eq!(records(&e.config).unwrap().len(), 1);
}

#[test]
fn the_new_folder_is_tried_again_before_the_old_one_goes_back() {
    let tmp = tempfile::tempdir().unwrap();
    let [new, dest, old] = ["new", "dest", "old"].map(|n| tmp.path().join(n));
    fs::create_dir(&new).unwrap();
    fs::create_dir(&dest).unwrap();
    let failures = std::cell::Cell::new(2);
    let twice = |from: &Path, to: &Path| {
        if from == new && failures.get() > 0 {
            failures.set(failures.get() - 1);
            return Err(io::Error::other("in use"));
        }
        fs::rename(from, to)
    };
    swap(&new, &dest, &old, 3, twice).unwrap();
    assert!(dest.is_dir() && old.is_dir() && !new.exists());
}

fn unsaved(_: &Path, _: &[Record], _: Record) -> Result<(), String> {
    Err("disk full".into())
}

#[test]
fn an_install_whose_record_cannot_be_written_leaves_nothing() {
    let e = env();
    let b = e.bundle(5, &[plugin("a", "1")]);
    let done = install_with(&e.config, &b, &b.index.entries[0], HDIR, unsaved);
    assert_eq!(done.unwrap_err(), "disk full");
    assert!(!e.dir().exists());
    assert_eq!(e.staged(), Vec::<String>::new());
}

#[test]
fn an_update_whose_record_cannot_be_written_puts_the_old_one_back() {
    let e = env();
    e.put(5, "1").unwrap();
    let b = e.bundle(6, &[plugin("a", "2")]);
    let entry = &b.index.entries[0];
    let done = update_with(&e.config, &b, entry, HDIR, false, unsaved, |_| {});
    assert_eq!(done.unwrap_err(), "disk full");
    assert!(e.script().contains("echo 1"));
    assert_eq!(records(&e.config).unwrap()[0].serial, 5);
    assert_eq!(e.staged(), Vec::<String>::new());
}

#[test]
fn a_second_install_waits_its_turn() {
    let e = env();
    e.put(5, "1").unwrap();
    let held = fs::File::open(staging_dir(&e.config).join(".lock")).unwrap();
    held.try_lock().unwrap();
    let b = e.bundle(6, &[plugin("b", "1")]);
    let why = install(&e.config, &b, &b.index.entries[0], HDIR).unwrap_err();
    assert!(why.contains("다른 hdir"), "{why}");
    assert!(!e.config.join("plugins/b").exists());
    assert!(e.up(6, "2", false).is_err());
    assert!(e.script().contains("echo 1"));
    held.unlock().unwrap();
}

#[test]
fn a_staging_folder_that_is_a_file_is_refused() {
    let e = env();
    fs::create_dir_all(&e.config).unwrap();
    fs::write(staging_dir(&e.config), "x").unwrap();
    assert!(e.put(5, "1").is_err());
    assert!(!e.dir().exists());
}

#[cfg(unix)]
#[test]
fn a_staging_folder_that_is_a_link_or_open_to_others_is_refused() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let e = env();
    let away = e.tmp.path().join("away");
    fs::create_dir_all(away.join("hdir-keep")).unwrap();
    fs::create_dir_all(&e.config).unwrap();
    symlink(&away, staging_dir(&e.config)).unwrap();
    assert!(e.put(5, "1").is_err());
    assert!(away.join("hdir-keep").is_dir(), "nothing was cleared there");
    fs::remove_file(staging_dir(&e.config)).unwrap();
    fs::create_dir(staging_dir(&e.config)).unwrap();
    let mode = |m| fs::Permissions::from_mode(m);
    fs::set_permissions(staging_dir(&e.config), mode(0o777)).unwrap();
    let why = e.put(5, "1").unwrap_err();
    assert!(why.contains("plugin-staging"), "{why}");
    assert!(!e.dir().exists());
}

#[cfg(unix)]
#[test]
fn the_staging_folder_is_the_user_s_alone_and_the_plugin_is_as_trust_asks() {
    use std::os::unix::fs::PermissionsExt;
    let e = env();
    fs::create_dir_all(staging_dir(&e.config)).unwrap();
    let open = fs::Permissions::from_mode(0o755);
    fs::set_permissions(staging_dir(&e.config), open).unwrap();
    e.put(5, "1").unwrap();
    let mode = |p: PathBuf| fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(staging_dir(&e.config)), 0o700);
    assert_eq!(mode(e.dir()), 0o755);
}

#[test]
fn a_folder_moved_aside_before_is_cleared_out_of_the_way() {
    let e = env();
    e.put(5, "1").unwrap();
    // as installed: nothing of the user's is in it
    let aside = staging_dir(&e.config).join("a.old");
    fs::create_dir(&aside).unwrap();
    for name in ["plugin.toml", "list.sh"] {
        fs::copy(e.dir().join(name), aside.join(name)).unwrap();
    }
    assert!(matches!(e.up(6, "2", false), Ok(Updated::Updated(_))));
    assert_eq!(e.staged(), Vec::<String>::new());
}

/// What is no folder of hdir's is neither cleared nor put back.
#[cfg(unix)]
#[test]
fn a_link_in_the_place_of_the_folder_moved_aside_stops_the_update() {
    let e = env();
    e.put(5, "1").unwrap();
    let away = e.tmp.path().join("away");
    fs::create_dir(&away).unwrap();
    let link = staging_dir(&e.config).join("a.old");
    std::os::unix::fs::symlink(&away, &link).unwrap();
    assert!(e.up(6, "2", false).is_err());
    assert!(e.script().contains("echo 1"));
    fs::remove_dir_all(e.dir()).unwrap();
    clean_staging(&e.config);
    assert!(!e.dir().exists() && away.is_dir());
}

/// A delete that fails after an update must not bring the old version back
/// when the user removes the plugin.
#[cfg(unix)]
#[test]
fn what_could_not_be_deleted_after_an_update_does_not_come_back() {
    use std::os::unix::fs::PermissionsExt;
    let e = env();
    e.put(5, "1").unwrap();
    let stuck = e.dir().join("stuck");
    fs::create_dir(&stuck).unwrap();
    fs::write(stuck.join("f"), "x").unwrap();
    fs::set_permissions(&stuck, fs::Permissions::from_mode(0o500)).unwrap();
    e.up(6, "2", true).unwrap();
    let aside = staging_dir(&e.config).join("a.old");
    let left = aside.exists();
    fs::remove_dir_all(e.dir()).unwrap();
    clean_staging(&e.config);
    let back = e.dir().exists();
    // (so that the temporary folder can be removed)
    let mut stack = vec![e.tmp.path().to_path_buf()];
    while let Some(dir) = stack.pop() {
        let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
        let inner = fs::read_dir(&dir).into_iter().flatten().flatten();
        stack.extend(
            inner
                .filter(|i| i.file_type().is_ok_and(|t| t.is_dir()))
                .map(|i| i.path()),
        );
    }
    assert!(!left && !back, "left {left}, back {back}");
}

#[test]
fn a_full_or_deep_plugin_folder_counts_as_edited() {
    for deep in [false, true] {
        let e = env();
        e.put(5, "1").unwrap();
        if deep {
            fs::create_dir_all(e.dir().join("a/b/c/d")).unwrap();
        } else {
            for i in 0..MAX_WALKED + 5 {
                fs::write(e.dir().join(format!("f{i}")), "").unwrap();
            }
        }
        assert!(e.up(6, "2", false).is_err(), "deep {deep}");
        assert!(e.script().contains("echo 1"));
    }
}

struct Nothing;

impl run::Runner for Nothing {
    fn run(
        &self,
        _: &run::Command,
        _: &std::sync::atomic::AtomicBool,
    ) -> Result<crate::preview_hook::Captured, crate::preview_hook::Failed> {
        Ok(crate::preview_hook::Captured {
            bytes: Vec::new(),
            truncated: false,
        })
    }
}

/// The yes an open window keeps is the fingerprint, which does not see a file
/// the script reads by itself.
#[test]
fn a_window_s_yes_does_not_outlive_an_update() {
    let e = env();
    let with = |serial, lib: &str| {
        let mut p = plugin("a", "1");
        p.files.push(("lib.sh", format!("echo {lib}\n")));
        e.bundle(serial, &[p])
    };
    let b = with(5, "old");
    install(&e.config, &b, &b.index.entries[0], HDIR).unwrap();
    let mut job = run::Job {
        config_dir: e.config.clone(),
        plugin_dir: e.dir(),
        ..run::Job::default()
    };
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let answer = |job: &run::Job| run::read(job, &Nothing, &cancel).answer;
    let run::Answer::Ask { print, .. } = answer(&job) else {
        panic!("not asked");
    };
    job.session = Some(print);
    assert!(!matches!(answer(&job), run::Answer::Ask { .. }));
    let b = with(6, "new");
    update(&e.config, &b, &b.index.entries[0], HDIR, false).unwrap();
    assert!(matches!(answer(&job), run::Answer::Ask { .. }));
}

#[test]
fn an_older_plugin_format_is_named_as_such() {
    let e = env();
    let mut p = plugin("a", "1");
    p.extra = json!({"plugin_api": 0});
    let b = e.bundle(5, &[p]);
    let entry = &b.index.entries[0];
    assert_eq!(status(entry, 5, HDIR, Here::Absent), Status::OldFormat);
    let why = install(&e.config, &b, entry, HDIR).unwrap_err();
    assert!(why.contains("옛 플러그인 형식"), "{why}");
}

/// A delete that failed half way leaves a `.old` that is no plugin any more.
#[test]
fn a_folder_moved_aside_that_lacks_a_file_is_not_put_back() {
    let e = env();
    e.put(5, "1").unwrap();
    let aside = staging_dir(&e.config).join("a.old");
    fs::rename(e.dir(), &aside).unwrap();
    fs::remove_file(aside.join("list.sh")).unwrap();
    let warnings = clean_staging(&e.config);
    assert!(!e.dir().exists() && !aside.exists());
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].starts_with("a: "), "{warnings:?}");
}

/// Without the records nothing says whether it is whole: left where it is.
#[test]
fn a_folder_moved_aside_is_left_while_the_records_cannot_be_read() {
    let e = env();
    e.put(5, "1").unwrap();
    let aside = staging_dir(&e.config).join("a.old");
    fs::rename(e.dir(), &aside).unwrap();
    fs::write(records_file(&e.config), "[[plugin]\n").unwrap();
    clean_staging(&e.config);
    assert!(!e.dir().exists() && aside.join("list.sh").is_file());
}

#[test]
fn a_name_that_is_taken_is_not_tried_again() {
    let tmp = tempfile::tempdir().unwrap();
    let [new, dest, old] = ["new", "dest", "old"].map(|n| tmp.path().join(n));
    fs::create_dir(&dest).unwrap();
    let calls = std::cell::Cell::new(0);
    let taken = |from: &Path, to: &Path| {
        if from == new {
            calls.set(calls.get() + 1);
            return Err(io::Error::from(io::ErrorKind::AlreadyExists));
        }
        fs::rename(from, to)
    };
    assert!(swap(&new, &dest, &old, 5, taken).is_err());
    assert_eq!(calls.get(), 1);
    assert!(dest.is_dir() && !old.exists());
}

fn edit_meanwhile(dir: &Path) {
    fs::write(dir.join("list.sh"), "mine").unwrap();
}

fn kept(e: &Env) -> Vec<PathBuf> {
    e.staged()
        .into_iter()
        .filter(|n| n.starts_with("edited-"))
        .map(|n| staging_dir(&e.config).join(n))
        .collect()
}

/// A plugin whose name starts as hdir's own leftovers do.
#[test]
fn an_edit_made_between_the_check_and_the_swap_is_kept() {
    for name in ["a", "hdir-a"] {
        let e = env();
        let with = |serial, text: &str| e.bundle(serial, &[plugin(name, text)]);
        let dest = plugin_dir(&e.config, name);
        let b = with(5, "1");
        install(&e.config, &b, &b.index.entries[0], HDIR).unwrap();
        let b = with(6, "2");
        let entry = &b.index.entries[0];
        let done = update_with(
            &e.config,
            &b,
            entry,
            HDIR,
            false,
            save_record,
            edit_meanwhile,
        );
        let Ok(Updated::Updated(done)) = done else {
            panic!("{done:?}");
        };
        let script = fs::read_to_string(dest.join("list.sh")).unwrap();
        assert!(script.contains("echo 2"), "{script}");
        let [holder] = &kept(&e)[..] else {
            panic!("not kept: {:?}", e.staged());
        };
        let at = &holder.join(name);
        assert_eq!(fs::read_to_string(at.join("list.sh")).unwrap(), "mine");
        let said = done.warnings.join("\n");
        assert!(said.contains(&shown(at)), "{said}");
        tidy(&e.config).unwrap();
        assert!(at.join("list.sh").is_file(), "cleared later");
    }
}

#[test]
fn with_overwrite_an_edit_made_meanwhile_goes_too() {
    let e = env();
    e.put(5, "1").unwrap();
    let b = e.bundle(6, &[plugin("a", "2")]);
    let entry = &b.index.entries[0];
    let done = update_with(
        &e.config,
        &b,
        entry,
        HDIR,
        true,
        save_record,
        edit_meanwhile,
    );
    assert!(matches!(done, Ok(Updated::Updated(_))));
    assert_eq!(e.staged(), Vec::<String>::new());
}

/// The yes is to the bytes on disk, also of a file that only the script reads.
#[test]
fn a_change_on_disk_of_an_installed_file_asks_again() {
    let e = env();
    let mut p = plugin("a", "1");
    p.files.push(("lib/x-lib.sh", "echo old\n".into()));
    let b = e.bundle(5, &[p]);
    install(&e.config, &b, &b.index.entries[0], HDIR).unwrap();
    let lib = e.dir().join("lib/x-lib.sh");
    let mut job = run::Job {
        config_dir: e.config.clone(),
        plugin_dir: e.dir(),
        ..run::Job::default()
    };
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let answer = |job: &run::Job| run::read(job, &Nothing, &cancel).answer;
    let asked = |job: &run::Job| match answer(job) {
        run::Answer::Ask { print, .. } => Some(print),
        _ => None,
    };
    // the window's yes, then the one that is written down
    for written in [false, true] {
        let print = asked(&job).expect("not asked");
        match written {
            true => job.approve = Some(print),
            false => job.session = Some(print),
        }
        assert_eq!(asked(&job), None);
        job.approve = None;
        for change in [Some("echo new\n"), None] {
            match change {
                Some(text) => fs::write(&lib, text).unwrap(),
                None => fs::remove_file(&lib).unwrap(),
            }
            assert!(asked(&job).is_some(), "written {written}, {change:?}");
        }
        fs::write(&lib, "echo old\n").unwrap();
        job.session = None;
        approval::forget(&e.config, &e.dir()).unwrap();
    }
}

fn gone(why: &str, text: &str) -> Fake {
    let mut p = plugin("a", text);
    p.extra = json!({"withdrawn": why});
    p
}

/// What [`install`] is told of a bundle, whether or not it installs.
fn take(e: &Env, serial: u64, p: Fake) -> Result<Done, String> {
    let b = e.bundle(serial, &[p]);
    install(&e.config, &b, &b.index.entries[0], HDIR)
}

#[test]
fn what_was_withdrawn_is_not_installed_from_an_older_bundle() {
    let e = env();
    assert!(take(&e, 10, gone("leaks keys", "2")).is_err());
    let why = e.put(9, "1").unwrap_err();
    assert!(why.contains("leaks keys") && why.contains("철회"), "{why}");
    assert!(!e.dir().exists());
    // a newer index that no longer has it withdrawn
    e.put(11, "3").unwrap();
    fs::remove_dir_all(e.dir()).unwrap();
    e.put(9, "1").unwrap();
}

#[test]
fn an_index_that_leaves_the_name_out_does_not_clear_a_withdrawal() {
    let e = env();
    assert!(take(&e, 10, gone("leaks", "2")).is_err());
    let b = e.bundle(11, &[plugin("b", "1")]);
    install(&e.config, &b, &b.index.entries[0], HDIR).unwrap();
    assert!(e.put(9, "1").unwrap_err().contains("leaks"));
}

#[test]
fn what_was_withdrawn_is_not_updated_from_an_older_bundle() {
    let e = env();
    e.put(5, "1").unwrap();
    let b = e.bundle(10, &[gone("leaks", "2")]);
    assert!(update(&e.config, &b, &b.index.entries[0], HDIR, false).is_err());
    for (serial, text) in [(7, "7"), (7, "1")] {
        let why = e.up(serial, text, true).unwrap_err();
        assert!(why.contains("leaks"), "{why}");
    }
    assert!(e.script().contains("echo 1"));
    assert_eq!(records(&e.config).unwrap()[0].serial, 5);
}

#[test]
fn a_seen_file_without_withdrawals_still_loads() {
    let e = env();
    fs::create_dir_all(&e.config).unwrap();
    let old = format!("[[registry]]\nsource = \"{SOURCE}\"\nserial = 10\n");
    crate::config::write_through(&seen_file(&e.config), &old).unwrap();
    assert_eq!(seen_serial(&e.config, SOURCE), Ok(Some(10)));
    e.put(9, "1").unwrap();
    // the same serial again fills in what was not written
    assert!(take(&e, 10, gone("leaks", "2")).is_err());
    assert!(e.put(9, "1").unwrap_err().contains("leaks"));
}

/// hdir killed after the swap, or a rollback that failed: the new version is
/// in place and the folder moved aside still has the user's edit.
#[test]
fn an_edit_left_aside_beside_the_new_version_is_kept() {
    let e = env();
    e.put(5, "1").unwrap();
    let aside = staging_dir(&e.config).join("a.old");
    fs::create_dir(&aside).unwrap();
    fs::write(aside.join("list.sh"), "mine").unwrap();
    let said = tidy(&e.config).unwrap().join("\n");
    let [holder] = &kept(&e)[..] else {
        panic!("not kept: {:?}", e.staged());
    };
    let at = holder.join("a");
    assert_eq!(fs::read_to_string(at.join("list.sh")).unwrap(), "mine");
    assert!(
        said.starts_with("a: ") && said.contains(&shown(&at)),
        "{said}"
    );
    assert!(!aside.exists());
    assert!(e.script().contains("echo 1"));
}

#[test]
fn a_folder_left_aside_is_not_deleted_while_the_records_cannot_be_read() {
    let e = env();
    e.put(5, "1").unwrap();
    let aside = staging_dir(&e.config).join("a.old");
    fs::create_dir(&aside).unwrap();
    fs::write(aside.join("list.sh"), "mine").unwrap();
    fs::write(records_file(&e.config), "[[plugin]\n").unwrap();
    clean_staging(&e.config);
    assert!(aside.join("list.sh").is_file());
}

#[test]
fn a_save_that_fails_after_an_edit_leaves_no_empty_holder() {
    let e = env();
    e.put(5, "1").unwrap();
    let b = e.bundle(6, &[plugin("a", "2")]);
    let entry = &b.index.entries[0];
    let done = update_with(&e.config, &b, entry, HDIR, false, unsaved, edit_meanwhile);
    assert_eq!(done.unwrap_err(), "disk full");
    assert_eq!(e.script(), "mine");
    assert_eq!(e.staged(), Vec::<String>::new());
}

#[test]
fn an_index_read_before_another_was_remembered_does_not_take_it_back() {
    let e = env();
    let seen = |serial, p| e.bundle(serial, &[p]).index;
    remember(&e.config, SOURCE, &seen(5, plugin("a", "1"))).unwrap();
    let older = seen(8, plugin("a", "1"));
    let newer = seen(9, gone("leaks", "2"));
    remember_with(&e.config, SOURCE, &older, || {
        remember(&e.config, SOURCE, &newer).unwrap();
    })
    .unwrap();
    assert_eq!(seen_serial(&e.config, SOURCE), Ok(Some(9)));
    let since = withdrawn_since(&e.config, SOURCE, 8).unwrap();
    assert_eq!(since.get("a").map(String::as_str), Some("leaks"));
}

#[test]
fn what_is_remembered_is_written_under_the_lock() {
    let e = env();
    let five = e.bundle(5, &[plugin("a", "1")]).index;
    remember(&e.config, SOURCE, &five).unwrap();
    let held = fs::File::open(staging_dir(&e.config).join(".lock")).unwrap();
    held.try_lock().unwrap();
    // nothing to write: nothing to wait for
    remember(&e.config, SOURCE, &five).unwrap();
    let six = e.bundle(6, &[plugin("a", "1")]).index;
    let why = remember(&e.config, SOURCE, &six).unwrap_err();
    assert!(why.contains("다른 hdir"), "{why}");
    assert_eq!(seen_serial(&e.config, SOURCE), Ok(Some(5)));
    held.unlock().unwrap();
}

#[test]
fn nothing_to_remember_makes_no_folder() {
    let e = env();
    fs::create_dir_all(&e.config).unwrap();
    let row = format!("[[registry]]\nsource = \"{SOURCE}\"\nserial = 10\n");
    crate::config::write_through(&seen_file(&e.config), &row).unwrap();
    for serial in [9, 10] {
        let index = e.bundle(serial, &[plugin("a", "1")]).index;
        remember(&e.config, SOURCE, &index).unwrap();
    }
    assert!(!staging_dir(&e.config).exists());
}

#[test]
fn the_same_serial_again_does_not_clear_a_withdrawal() {
    let e = env();
    assert!(take(&e, 10, gone("leaks", "2")).is_err());
    let again = e.bundle(10, &[plugin("a", "1")]).index;
    remember(&e.config, SOURCE, &again).unwrap();
    assert!(e.put(9, "1").unwrap_err().contains("leaks"));
}

/// An entry this hdir cannot read still withdraws its name.
#[test]
fn a_withdrawal_in_an_entry_that_cannot_be_used_is_remembered() {
    for extra in [
        json!({"plugin_api": "2"}),
        json!({"files": []}),
        json!({"os": {"any": true}}),
        json!({"version": "2.0", "withdrawn": {"why": "later form"}}),
    ] {
        let e = env();
        let mut p = gone("leaks", "2");
        for (k, v) in extra.as_object().unwrap() {
            p.extra[k] = v.clone();
        }
        let b = e.bundle(10, &[p, plugin("b", "1")]);
        let other = b.index.entries.iter().find(|x| x.name == "b").unwrap();
        install(&e.config, &b, other, HDIR).unwrap();
        let why = e.put(9, "1").unwrap_err();
        assert!(why.contains("철회"), "{extra}: {why}");
        assert!(!e.dir().exists(), "{extra}");
    }
}

/// Only what is for this system, and under a name that could be installed.
#[test]
fn a_withdrawal_for_another_system_or_no_name_is_not_taken() {
    let e = env();
    let mut other = gone("leaks", "2");
    other.extra = json!({"withdrawn": "leaks", "os": ["plan9"], "plugin_api": "2"});
    let mut unnamed = plugin("A", "2");
    unnamed.extra = json!({"withdrawn": "leaks"});
    let index = e.bundle(10, &[other]).index;
    remember(&e.config, SOURCE, &index).unwrap();
    let index = e.bundle(11, &[unnamed]).index;
    remember(&e.config, SOURCE, &index).unwrap();
    assert_eq!(
        withdrawn_since(&e.config, SOURCE, 9).unwrap(),
        BTreeMap::new()
    );
}

/// A record file that the fingerprint cannot take stops the run.
#[test]
fn a_record_file_that_is_no_small_file_stops_the_run() {
    let e = env();
    let mut p = plugin("a", "1");
    p.files.push(("lib/x-lib.sh", "echo old\n".into()));
    let b = e.bundle(5, &[p]);
    install(&e.config, &b, &b.index.entries[0], HDIR).unwrap();
    let lib = e.dir().join("lib/x-lib.sh");
    let job = run::Job {
        config_dir: e.config.clone(),
        plugin_dir: e.dir(),
        ..run::Job::default()
    };
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let answer = || run::read(&job, &Nothing, &cancel).answer;
    for folder in [true, false] {
        fs::remove_file(&lib).unwrap();
        if folder {
            fs::create_dir(&lib).unwrap();
        } else {
            let file = fs::File::create(&lib).unwrap();
            file.set_len(64 * 1024 * 1024 + 1).unwrap();
        }
        let got = answer();
        assert!(
            matches!(&got, run::Answer::Failed(why) if why.contains("x-lib.sh")),
            "folder {folder}: {got:?}"
        );
        if folder {
            fs::remove_dir(&lib).unwrap();
            fs::write(&lib, "echo old\n").unwrap();
        }
    }
}

/// The same name as an entry that can be used and as one that cannot, which
/// withdraws it.
#[test]
fn a_name_the_index_also_withdraws_is_not_taken_from_that_index() {
    let unread = |os: &str| {
        let mut p = gone("leaks", "2");
        p.extra = json!({"withdrawn": "leaks", "plugin_api": "2", "os": [os]});
        p
    };
    for updating in [false, true] {
        let e = env();
        if updating {
            e.put(5, "1").unwrap();
        }
        let b = e.bundle(10, &[plugin("a", "2"), unread(std::env::consts::OS)]);
        let (found, _) = b.index.for_os(std::env::consts::OS);
        let entry = found[0];
        let why = match updating {
            true => update(&e.config, &b, entry, HDIR, false).unwrap_err(),
            false => install(&e.config, &b, entry, HDIR).unwrap_err(),
        };
        assert!(why.contains("leaks"), "updating {updating}: {why}");
        assert_eq!(e.dir().exists(), updating);
        // as `search` shows it
        assert_eq!(status(entry, 10, HDIR, Here::Absent), Status::Withdrawn);
    }
    // one for another system says nothing of this one
    let e = env();
    let b = e.bundle(10, &[plugin("a", "2"), unread("plan9")]);
    install(&e.config, &b, &b.index.entries[0], HDIR).unwrap();
}

/// The yes covers what was shown: a later edit, made while the new version was
/// being put there, is kept.
#[test]
fn an_edit_that_the_yes_did_not_cover_is_kept_aside() {
    let e = env();
    let a = folder(e.tmp.path(), 5, &[plugin("a", "1")]);
    install(&e.config, &a, &a.index.entries[0], HDIR).unwrap();
    let script = e.config.join("plugins/a/list.sh");
    fs::write(&script, "mine").unwrap();
    let record = &records(&e.config).unwrap()[0];
    let shown = edits(&plugin_dir(&e.config, "a"), record).unwrap();
    let b = folder(e.tmp.path(), 6, &[plugin("a", "2")]);
    let entry = &b.index.entries[0];
    let only = Overwrite::Only(shown);
    let done = update_with(&e.config, &b, entry, HDIR, only, save_record, |dir| {
        fs::write(dir.join("list.sh"), "later").unwrap();
    })
    .unwrap();
    let Updated::Updated(done) = done else {
        panic!("not updated");
    };
    let told = done.warnings.join("\n");
    assert!(told.contains("남김"), "{told}");
    let kept = fs::read_dir(staging_dir(&e.config))
        .unwrap()
        .map(|f| f.unwrap().path())
        .find(|p| p.to_string_lossy().contains("edited-a-"))
        .expect("kept");
    assert_eq!(fs::read_to_string(kept.join("a/list.sh")).unwrap(), "later");
}

/// The new one is put in, or not at all: nothing is left of it otherwise.
#[test]
fn what_another_hdir_uses_is_not_updated() {
    let e = env();
    e.put(5, "1").unwrap();
    approval::remember(&e.config, &e.dir(), "print").unwrap();
    let held = using(&e.config, "a").unwrap();
    let why = e.up(6, "2", false).unwrap_err();
    assert!(why.starts_with("a: 다른 hdir에서 쓰는 중"), "{why}");
    assert!(e.script().contains("echo 1"));
    assert_eq!(records(&e.config).unwrap()[0].serial, 5);
    assert!(approval::approved(&e.config, &e.dir(), "print"));
    assert_eq!(e.staged(), Vec::<String>::new());
    drop(held);
    assert!(matches!(e.up(6, "2", false), Ok(Updated::Updated(_))));
    // held to the end only
    assert!(using(&e.config, "a").unwrap().is_some());
}

/// What a kill at this point leaves: `stop` panics where it is called.
fn killed(run: impl FnOnce() -> Result<(), String>) {
    let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(run));
    assert!(ran.is_err(), "not stopped: {ran:?}");
}

fn note(e: &Env) -> PathBuf {
    staging_dir(&e.config).join("a.new.toml")
}

fn killed_install(e: &Env, save: Save) {
    let b = e.bundle(5, &[plugin("a", "1")]);
    killed(|| install_with(&e.config, &b, &b.index.entries[0], HDIR, save).map(drop));
}

fn killed_update(e: &Env, save: Save, before_swap: fn(&Path)) {
    let b = e.bundle(6, &[plugin("a", "2")]);
    let entry = &b.index.entries[0];
    killed(|| update_with(&e.config, &b, entry, HDIR, false, save, before_swap).map(drop));
}

/// The plugin is as its record has it, with the text and serial given.
fn whole(e: &Env, serial: u64, text: &str) {
    let records = records(&e.config).unwrap();
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0].serial, serial);
    assert!(e.script().contains(&format!("echo {text}")));
    assert_eq!(edited(&e.dir(), &records[0]), Ok(vec![]));
    assert_eq!(e.staged(), Vec::<String>::new());
}

#[test]
fn a_first_install_killed_before_its_record_gets_it() {
    let e = env();
    killed_install(&e, |_, _, _| panic!("killed"));
    assert!(e.dir().is_dir() && records(&e.config).unwrap().is_empty());
    assert_eq!(tidy(&e.config).unwrap(), Vec::<String>::new());
    whole(&e, 5, "1");
}

#[test]
fn an_update_killed_after_the_swap_gets_its_record() {
    let e = env();
    e.put(5, "1").unwrap();
    killed_update(&e, |_, _, _| panic!("killed"), |_| {});
    assert_eq!(records(&e.config).unwrap()[0].serial, 5);
    tidy(&e.config).unwrap();
    whole(&e, 6, "2");
}

#[test]
fn an_update_killed_after_its_record_leaves_no_note() {
    let e = env();
    e.put(5, "1").unwrap();
    let save: Save = |config, records, record| {
        save_record(config, records, record).unwrap();
        panic!("killed")
    };
    killed_update(&e, save, |_| {});
    assert!(note(&e).is_file());
    tidy(&e.config).unwrap();
    assert!(!note(&e).exists());
    assert_eq!(records(&e.config).unwrap()[0].serial, 6);
}

#[test]
fn an_update_killed_before_or_in_the_swap_keeps_the_old_one() {
    let before: fn(&Path) = |_| panic!("killed");
    // between the two renames
    let between: fn(&Path) = |dest| {
        let config = dest.parent().unwrap().parent().unwrap();
        fs::rename(dest, staging_dir(config).join("a.old")).unwrap();
        panic!("killed")
    };
    for stop in [before, between] {
        let e = env();
        e.put(5, "1").unwrap();
        killed_update(&e, save_record, stop);
        assert!(note(&e).is_file());
        tidy(&e.config).unwrap();
        whole(&e, 5, "1");
    }
}

#[test]
fn an_edit_made_after_a_kill_is_still_an_edit() {
    let e = env();
    e.put(5, "1").unwrap();
    killed_update(&e, |_, _, _| panic!("killed"), |_| {});
    fs::write(e.dir().join("list.sh"), "my edit").unwrap();
    tidy(&e.config).unwrap();
    assert_eq!(
        e.staged()
            .iter()
            .filter(|n| n.ends_with(".new.toml"))
            .count(),
        0
    );
    let why = e.up(7, "3", false).unwrap_err();
    assert!(why.contains("list.sh"), "{why}");
    assert_eq!(e.script(), "my edit");

    // a first install: without a record it is the user's own
    let e = env();
    killed_install(&e, |_, _, _| panic!("killed"));
    fs::write(e.dir().join("list.sh"), "my edit").unwrap();
    tidy(&e.config).unwrap();
    assert!(records(&e.config).unwrap().is_empty() && !note(&e).exists());
    assert_eq!(e.script(), "my edit");
}

#[test]
fn a_note_that_is_not_of_the_folder_is_dropped() {
    let e = env();
    e.put(5, "1").unwrap();
    let as_installed = records(&e.config).unwrap().remove(0);
    let file = note(&e);
    let write = |record: Record| {
        let plugin = vec![record];
        save_state(&e.config, &file, &Installs { plugin }).unwrap();
    };
    // an older one, and one of another name
    for (serial, name) in [(4, "a"), (9, "b")] {
        let mut record = as_installed.clone();
        (record.serial, record.name) = (serial, name.into());
        write(record);
        tidy(&e.config).unwrap();
        assert_eq!(
            records(&e.config).unwrap(),
            std::slice::from_ref(&as_installed)
        );
        assert!(!file.exists(), "{serial} {name}");
    }
    fs::write(&file, "not [toml").unwrap();
    tidy(&e.config).unwrap();
    assert!(!file.exists());
    // the same serial is taken: the record that was not written yet
    let mut record = as_installed.clone();
    record.version = "9.9.9".into();
    write(record.clone());
    tidy(&e.config).unwrap();
    assert_eq!(records(&e.config).unwrap(), [record]);
}

#[test]
fn a_note_waits_for_records_that_cannot_be_read() {
    let e = env();
    killed_install(&e, |_, _, _| panic!("killed"));
    fs::write(records_file(&e.config), "not [toml").unwrap();
    tidy(&e.config).unwrap();
    assert!(note(&e).is_file());
    fs::remove_file(records_file(&e.config)).unwrap();
    tidy(&e.config).unwrap();
    whole(&e, 5, "1");
}

#[test]
fn a_record_that_was_not_written_and_put_back_leaves_no_note() {
    let e = env();
    let fail: Save = |_, _, _| Err("full".into());
    let b = e.bundle(5, &[plugin("a", "1")]);
    install_with(&e.config, &b, &b.index.entries[0], HDIR, fail).unwrap_err();
    assert!(!e.dir().exists());
    assert_eq!(e.staged(), Vec::<String>::new());
    e.put(5, "1").unwrap();
    let b = e.bundle(6, &[plugin("a", "2")]);
    let entry = &b.index.entries[0];
    update_with(&e.config, &b, entry, HDIR, false, fail, |_| {}).unwrap_err();
    whole(&e, 5, "1");
}

/// A folder with more in it than is looked at.
fn crowd(dir: &Path) {
    for i in 0..MAX_WALKED + 5 {
        fs::write(dir.join(format!("x{i:03}")), "x").unwrap();
    }
}

#[test]
fn a_list_that_is_cut_is_said_to_have_more() {
    let e = env();
    e.put(5, "1").unwrap();
    assert!(!cut(&e.dir()));
    let why = e.up(6, "2", false);
    assert!(why.is_ok());
    crowd(&e.dir());
    assert!(cut(&e.dir()));
    let why = e.up(7, "3", false).unwrap_err();
    assert!(why.contains("더 있음"), "{why}");
}

/// What was not looked at is not called gone.
#[test]
fn a_file_that_the_cut_list_did_not_reach_is_not_gone() {
    let e = env();
    e.put(5, "1").unwrap();
    let mut record = records(&e.config).unwrap().remove(0);
    crowd(&e.dir());
    // (whatever order the folder is read in, most of these are not reached)
    let hash = record.files["list.sh"].clone();
    for i in 0..30 {
        let name = format!("r{i:02}");
        fs::copy(e.dir().join("list.sh"), e.dir().join(&name)).unwrap();
        record.files.insert(name, hash.clone());
    }
    let changed = edited(&e.dir(), &record).unwrap();
    let wrong: Vec<_> = changed.iter().filter(|n| !n.starts_with('x')).collect();
    assert!(wrong.is_empty(), "{wrong:?}");
}

#[test]
fn a_record_key_that_is_no_path_is_not_opened() {
    let e = env();
    e.put(5, "1").unwrap();
    let mut record = records(&e.config).unwrap().remove(0);
    fs::write(e.config.join("plugins/secret"), "secret").unwrap();
    // one that leads out, and one that is there with the very same bytes
    fs::write(e.dir().join("my file"), "note").unwrap();
    let mut sha = Sha256::new();
    sha.update(b"note");
    record.files.insert("../secret".into(), "0".repeat(64));
    record.files.insert("my file".into(), sha.finalize_hex());
    let changed = edited(&e.dir(), &record).unwrap();
    assert_eq!(changed, ["../secret", "my file"]);
    let now = edits(&e.dir(), &record).unwrap();
    assert_eq!(now["../secret"], "?");
    assert_eq!(now["my file"], "?");
    assert!(!Overwrite::No.covers(&e.dir(), &record).unwrap());
}

#[cfg(unix)]
#[test]
fn a_note_waits_for_a_folder_that_cannot_be_read() {
    use std::os::unix::fs::PermissionsExt;
    let e = env();
    killed_install(&e, |_, _, _| panic!("killed"));
    let script = e.dir().join("list.sh");
    let mode = |m| fs::set_permissions(&script, fs::Permissions::from_mode(m)).unwrap();
    mode(0o000);
    // (root reads it all the same)
    if fs::read(&script).is_ok() {
        return;
    }
    let warnings = tidy(&e.config).unwrap();
    assert!(note(&e).is_file(), "{warnings:?}");
    assert!(
        warnings.iter().any(|w| w.contains("list.sh")),
        "{warnings:?}"
    );
    mode(0o755);
    tidy(&e.config).unwrap();
    whole(&e, 5, "1");
}

/// The folder above it cannot be entered: whether the plugin is there is not
/// known, and that is not the same as gone.
#[cfg(unix)]
#[test]
fn a_note_waits_for_a_folder_that_cannot_be_reached() {
    use std::os::unix::fs::PermissionsExt;
    let e = env();
    killed_install(&e, |_, _, _| panic!("killed"));
    let plugins = e.config.join("plugins");
    let mode = |m| fs::set_permissions(&plugins, fs::Permissions::from_mode(m)).unwrap();
    mode(0o000);
    // (root gets there all the same)
    let reached = fs::symlink_metadata(e.dir()).is_ok();
    let warnings = tidy(&e.config);
    let kept = note(&e).is_file();
    mode(0o755);
    if reached {
        return;
    }
    let warnings = warnings.unwrap();
    assert!(kept, "{warnings:?}");
    assert!(!warnings.is_empty());
    tidy(&e.config).unwrap();
    whole(&e, 5, "1");
}

/// Every file and folder under `dir`, with what is in the files.
fn everything(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut all = BTreeMap::new();
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            all.extend(everything(&path));
            all.insert(path, Vec::new());
        } else {
            all.insert(path.clone(), fs::read(path).unwrap());
        }
    }
    all
}

#[test]
fn root_in_a_users_folder_makes_nothing_there() {
    let e = env();
    let _root = root::pretend(&e.config);
    let why = e.put(5, "1").unwrap_err();
    assert!(why.contains("sudo 없이"), "{why}");
    let b = e.bundle(6, &[plugin("a", "2")]);
    assert_eq!(remember(&e.config, SOURCE, &b.index), Ok(()));
    assert_eq!(using(&e.config, "a"), Ok(None));
    assert!(alone(&e.config, "a").unwrap().is_none());
    assert_eq!(mend(&e.config), Vec::<String>::new());
    assert!(!e.config.exists(), "{:?}", everything(&e.config));
}

#[test]
fn root_in_a_users_folder_changes_nothing_that_is_there() {
    let e = env();
    e.put(5, "1").unwrap();
    killed_update(&e, |_, _, _| panic!("killed"), |_| {});
    let before = everything(&e.config);
    let _root = root::pretend(&e.config);
    for why in [
        e.up(7, "3", false).map(drop),
        remove(&e.config, "a", false).map(drop),
        remove(&e.config, "a", true).map(drop),
        remove(&e.config, "none", false).map(drop),
        plan_remove(&e.config, "a").map(drop),
        tidy(&e.config).map(drop),
    ] {
        let why = why.unwrap_err();
        assert!(why.contains("sudo 없이"), "{why}");
    }
    let b = e.bundle(9, &[plugin("a", "3")]);
    remember(&e.config, SOURCE, &b.index).unwrap();
    assert_eq!(mend(&e.config), Vec::<String>::new());
    assert_eq!(everything(&e.config), before);
}

#[cfg(unix)]
#[test]
fn a_staging_folder_of_another_says_how_to_mend_it() {
    use std::os::unix::fs::MetadataExt;
    let e = env();
    e.put(5, "1").unwrap();
    let staging = staging_dir(&e.config);
    let other = fs::metadata(&staging).unwrap().uid() + 1;
    let before = everything(&e.config);
    let why = own_staging_as(&staging, other).unwrap_err();
    let folder = e.tmp.path().join("설정 folder'\\''s/plugin-staging");
    let command = format!("sudo chown -R {other} '{}'", folder.display());
    assert!(why.contains(&command), "{why}\n{command}");
    assert!(why.starts_with(&shown(&staging)), "{why}");
    assert_eq!(everything(&e.config), before);
}
