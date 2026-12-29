use std::fs;

use super::*;
use crate::plugin::approval;
use crate::plugin::testkit::{folder, plugin};

const HDIR: Version = Version(0, 1, 48);

struct Env {
    tmp: tempfile::TempDir,
    config: PathBuf,
}

/// Plugin `a` installed, allowed and with data.
fn env() -> Env {
    let tmp = tempfile::tempdir().unwrap();
    let config = tmp.path().join("설정 folder's");
    let e = Env { tmp, config };
    let b = folder(e.tmp.path(), 5, &[plugin("a", "1")]);
    install(&e.config, &b, &b.index.entries[0], HDIR).unwrap();
    approval::remember(&e.config, &e.dir(), "print").unwrap();
    fs::create_dir_all(e.data()).unwrap();
    fs::write(e.data().join("places"), "mine").unwrap();
    e
}

impl Env {
    fn dir(&self) -> PathBuf {
        plugin_dir(&self.config, "a")
    }

    fn data(&self) -> PathBuf {
        self.config.join("plugin-data").join("a")
    }

    fn listed(&self) -> bool {
        records(&self.config).unwrap().iter().any(|r| r.name == "a")
    }

    fn allowed(&self) -> bool {
        approval::approved(&self.config, &self.dir(), "print")
    }

    fn staged(&self) -> Vec<String> {
        let Ok(dir) = fs::read_dir(staging_dir(&self.config)) else {
            return Vec::new();
        };
        dir.map(|e| e.unwrap().file_name().into_string().unwrap())
            .filter(|n| n != ".lock" && !n.starts_with(".use-"))
            .collect()
    }

    /// The one folder kept under `removed-a-*`.
    fn aside(&self) -> PathBuf {
        let staged = self.staged();
        assert!(
            staged.len() == 1 && staged[0].starts_with("removed-a-"),
            "{staged:?}"
        );
        staging_dir(&self.config).join(&staged[0]).join("a")
    }

    /// Nothing was removed.
    fn whole(&self) {
        assert!(self.dir().join("list.sh").is_file());
        assert!(self.data().join("places").is_file());
    }
}

#[test]
fn as_installed_it_is_deleted_with_record_and_approval_and_the_data_stays() {
    let e = env();
    let plan = plan_remove(&e.config, "a").unwrap();
    assert!(!plan.keeps && plan.data == Some(e.data()), "{plan:?}");
    let done = remove(&e.config, "a", false).unwrap();
    assert_eq!(done.kept, None);
    assert_eq!(done.data, DataFolder::Left(e.data()));
    assert!(done.warnings.is_empty(), "{:?}", done.warnings);
    assert!(!e.dir().exists() && !e.listed() && !e.allowed());
    assert_eq!(e.staged(), Vec::<String>::new());
    assert_eq!(fs::read_to_string(e.data().join("places")).unwrap(), "mine");
}

#[test]
fn an_edited_plugin_is_kept_aside_whole_and_stays_there() {
    let e = env();
    fs::write(e.dir().join("list.sh"), "my edit").unwrap();
    fs::create_dir(e.dir().join("더 files")).unwrap();
    fs::write(e.dir().join("더 files/a b's.txt"), "note").unwrap();
    assert!(plan_remove(&e.config, "a").unwrap().keeps);
    let done = remove(&e.config, "a", false).unwrap();
    let aside = e.aside();
    assert_eq!(done.kept, Some(aside.clone()));
    assert!(!e.dir().exists() && !e.listed() && !e.allowed());
    tidy(&e.config).unwrap();
    forget_gone(&e.config).unwrap();
    assert_eq!(
        fs::read_to_string(aside.join("list.sh")).unwrap(),
        "my edit"
    );
    let note = aside.join("더 files/a b's.txt");
    assert_eq!(fs::read_to_string(note).unwrap(), "note");
    assert!(aside.join("plugin.toml").is_file());
}

#[test]
fn one_made_by_hand_is_kept_aside() {
    let e = env();
    fs::remove_file(records_file(&e.config)).unwrap();
    assert!(plan_remove(&e.config, "a").unwrap().keeps);
    let done = remove(&e.config, "a", false).unwrap();
    assert_eq!(done.kept, Some(e.aside()));
    assert!(e.aside().join("list.sh").is_file() && !e.dir().exists());
    assert!(!records_file(&e.config).exists() && !e.allowed());
}

#[test]
fn a_file_in_its_place_is_refused() {
    let e = env();
    fs::remove_dir_all(e.dir()).unwrap();
    fs::write(e.dir(), "not a folder").unwrap();
    for why in [
        plan_remove(&e.config, "a").unwrap_err(),
        remove(&e.config, "a", true).unwrap_err(),
    ] {
        assert!(why.contains(&shown(&e.dir())), "{why}");
    }
    assert_eq!(fs::read_to_string(e.dir()).unwrap(), "not a folder");
    assert!(e.listed() && e.data().join("places").is_file());
}

#[cfg(unix)]
#[test]
fn a_link_in_its_place_is_refused_and_what_it_leads_to_is_not_touched() {
    let e = env();
    let target = e.tmp.path().join("내 work");
    fs::rename(e.dir(), &target).unwrap();
    std::os::unix::fs::symlink(&target, e.dir()).unwrap();
    let why = remove(&e.config, "a", true).unwrap_err();
    assert!(why.contains(&shown(&e.dir())), "{why}");
    assert!(plan_remove(&e.config, "a").is_err());
    assert!(fs::symlink_metadata(e.dir()).unwrap().is_symlink());
    assert!(target.join("list.sh").is_file());
    assert!(e.listed() && e.data().join("places").is_file());
}

#[test]
fn a_name_that_is_none_and_one_that_is_not_there_change_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let config = tmp.path().join("config");
    fs::create_dir_all(config.join("plugins/b")).unwrap();
    for name in ["", ".", "..", "a/b", "../plugins/b", "A", "b ", "a"] {
        assert!(remove(&config, name, true).is_err(), "{name:?}");
        assert!(plan_remove(&config, name).is_err(), "{name:?}");
    }
    assert!(config.join("plugins/b").is_dir());
    // not even the staging folder
    assert_eq!(fs::read_dir(&config).unwrap().count(), 1);
}

#[test]
fn with_data_deletes_the_data_folder_and_no_other() {
    let e = env();
    let other = e.config.join("plugin-data/ab");
    fs::create_dir_all(&other).unwrap();
    let done = remove(&e.config, "a", true).unwrap();
    assert_eq!(done.data, DataFolder::Deleted(e.data()));
    assert!(!e.data().exists() && other.is_dir() && !e.dir().exists());
}

/// Removed without its data, or the data could not be deleted that time.
#[test]
fn the_data_of_a_plugin_that_is_gone_is_told_and_can_be_deleted() {
    let e = env();
    remove(&e.config, "a", false).unwrap();
    let why = remove(&e.config, "a", false).unwrap_err();
    assert!(why.contains("설치되어 있지 않음"), "{why}");
    assert!(
        why.contains("plugin-data") && why.contains("--with-data"),
        "{why}"
    );
    assert!(e.data().join("places").is_file());
    let done = remove(&e.config, "a", true).unwrap();
    assert_eq!(done.data, DataFolder::Deleted(e.data()));
    assert!(done.kept.is_none() && !e.data().exists());
    let why = remove(&e.config, "a", true).unwrap_err();
    assert!(!why.contains("plugin-data"), "{why}");
}

#[cfg(unix)]
#[test]
fn the_data_of_a_plugin_that_is_gone_is_not_deleted_through_a_link() {
    let e = env();
    remove(&e.config, "a", false).unwrap();
    let target = e.tmp.path().join("elsewhere");
    fs::rename(e.data(), &target).unwrap();
    std::os::unix::fs::symlink(&target, e.data()).unwrap();
    let done = remove(&e.config, "a", true).unwrap();
    assert_eq!(done.data, DataFolder::Left(e.data()));
    assert_eq!(fs::read_to_string(target.join("places")).unwrap(), "mine");
}

#[cfg(unix)]
#[test]
fn a_data_folder_that_is_or_is_under_a_link_is_left() {
    for whole in [false, true] {
        let e = env();
        let target = e.tmp.path().join("elsewhere");
        let place = match whole {
            true => e.config.join("plugin-data"),
            false => e.data(),
        };
        fs::rename(&place, &target).unwrap();
        std::os::unix::fs::symlink(&target, &place).unwrap();
        let done = remove(&e.config, "a", true).unwrap();
        assert_eq!(done.data, DataFolder::Left(e.data()), "{whole}");
        assert_eq!(done.warnings.len(), 1, "{:?}", done.warnings);
        assert_eq!(fs::read_to_string(e.data().join("places")).unwrap(), "mine");
        assert!(!e.dir().exists());
    }
}

#[test]
fn a_held_lock_is_told_as_to_an_install() {
    let e = env();
    let _held = lock(&e.config).unwrap();
    let b = folder(e.tmp.path(), 6, &[plugin("b", "1")]);
    let install = install(&e.config, &b, &b.index.entries[0], HDIR).unwrap_err();
    assert_eq!(remove(&e.config, "a", true).unwrap_err(), install);
    e.whole();
    assert!(e.listed() && e.allowed());
}

#[test]
fn state_files_that_cannot_be_read_stop_it_before_anything() {
    for name in ["plugin-installs.toml", "plugin-approvals.toml"] {
        let e = env();
        fs::write(e.config.join(name), "[[plugin]\n").unwrap();
        let why = remove(&e.config, "a", true).unwrap_err();
        assert!(why.contains(name), "{why}");
        e.whole();
        let kept = fs::read_to_string(e.config.join(name)).unwrap();
        assert_eq!(kept, "[[plugin]\n");
        assert_eq!(e.staged(), Vec::<String>::new());
    }
}

#[test]
fn a_record_that_cannot_be_written_puts_the_folder_back() {
    let e = env();
    let full = |_: &Path, _: Vec<Record>| Err("disk full".to_string());
    let why = remove_with(&e.config, "a", true, full, |_| {}).unwrap_err();
    assert_eq!(why, "disk full");
    e.whole();
    assert!(e.listed());
    assert_eq!(e.staged(), Vec::<String>::new());
}

#[test]
fn a_kill_after_the_move_loses_nothing_and_the_next_run_drops_the_record() {
    let e = env();
    let killed = std::panic::catch_unwind(|| {
        remove_with(&e.config, "a", true, save_all, |_| panic!("killed"))
    });
    assert!(killed.is_err());
    assert!(!e.allowed() && !e.dir().exists());
    assert!(e.data().join("places").is_file());
    tidy(&e.config).unwrap();
    assert_eq!(forget_gone(&e.config).unwrap(), ["a"]);
    assert!(e.aside().join("list.sh").is_file());
}

#[cfg(unix)]
#[test]
fn what_an_interrupted_update_left_is_not_given_up_with_the_record() {
    use std::os::unix::fs::PermissionsExt;
    // SAFETY: a plain syscall
    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    let e = env();
    // one that cannot be looked at just now: `clean_staging` leaves it
    let old = staging_dir(&e.config).join("a.old");
    fs::create_dir(&old).unwrap();
    let file = old.join("mine");
    fs::write(&file, "edit").unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o000)).unwrap();
    let done = remove(&e.config, "a", false).unwrap();
    assert!(!done.warnings.is_empty());
    assert!(!old.exists());
    tidy(&e.config).unwrap();
    let kept = e.staged();
    let kept = kept.iter().find(|n| n.starts_with("edited-a-")).unwrap();
    let file = staging_dir(&e.config).join(kept).join("a/mine");
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(fs::read_to_string(file).unwrap(), "edit");
}

#[test]
fn what_another_hdir_uses_is_not_removed() {
    let e = env();
    let held = using(&e.config, "a").unwrap();
    for with_data in [false, true] {
        let why = remove(&e.config, "a", with_data).unwrap_err();
        assert!(why.starts_with("a: 다른 hdir에서 쓰는 중"), "{why}");
        e.whole();
        assert!(e.listed() && e.allowed());
        assert_eq!(e.staged(), Vec::<String>::new());
    }
    // nor its data, when the folder was taken away by hand
    fs::remove_dir_all(e.dir()).unwrap();
    assert!(remove(&e.config, "a", true).is_err());
    assert!(e.data().join("places").is_file());
    drop(held);
    remove(&e.config, "a", true).unwrap();
    assert!(!e.data().exists());
    assert!(using(&e.config, "a").unwrap().is_some());
}
