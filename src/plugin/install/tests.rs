use std::fs;

use serde_json::json;

use super::*;
use crate::plugin::registry::{SOURCE, Status, status};
use crate::plugin::testkit::{Fake, folder, plugin};
use crate::plugin::{approval, find, trust};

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
            .filter(|n| n != ".lock")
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
    assert!(swap(&new, &dest, &old, failing).is_err());
    assert_eq!(fs::read_to_string(dest.join("f")).unwrap(), "old");
    assert!(!old.exists());
    swap(&new, &dest, &old, |a: &Path, b: &Path| fs::rename(a, b)).unwrap();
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
