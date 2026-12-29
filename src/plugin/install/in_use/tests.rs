use std::fs::{self, TryLockError};
use std::io;
use std::time::{Duration, Instant};

use super::*;

fn config() -> (tempfile::TempDir, std::path::PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let config = tmp.path().join("설정 folder's");
    (tmp, config)
}

#[test]
fn what_is_used_is_not_taken_alone_and_the_other_way_round() {
    let (_tmp, config) = config();
    let first = using(&config, "a").unwrap();
    // (shared: many may use it)
    let second = using(&config, "a").unwrap();
    assert!(first.is_some() && second.is_some());
    let why = alone(&config, "a").unwrap_err();
    assert!(why.starts_with("a: 다른 hdir에서 쓰는 중"), "{why}");
    drop(first);
    assert!(alone(&config, "a").is_err(), "the other still uses it");
    // another plugin is not held
    assert!(alone(&config, "b").is_ok());
    let copy = second.clone();
    drop(second);
    assert!(alone(&config, "a").is_err(), "a copy is out");
    drop(copy);
    let held = alone(&config, "a").unwrap();
    assert!(held.is_some());
    let why = using(&config, "a").unwrap_err();
    assert!(why.contains("업데이트하는 중"), "{why}");
    drop(held);
    assert!(using(&config, "a").unwrap().is_some());
    // never deleted
    assert!(config.join("plugin-staging/.use-a").is_file());
}

#[test]
fn what_cannot_be_locked_goes_without() {
    let (tmp, config) = config();
    // a name that no plugin of the registry has makes no file
    for name in ["A b", "../a", "a.old"] {
        assert!(using(&config, name).unwrap().is_none(), "{name}");
        assert!(alone(&config, name).unwrap().is_none(), "{name}");
    }
    assert!(!config.exists());
    // a config folder that cannot be written
    let file = tmp.path().join("file");
    fs::write(&file, "x").unwrap();
    assert!(using(&file, "a").unwrap().is_none());
    assert!(alone(&file, "a").unwrap().is_none());
}

#[test]
fn only_a_lock_that_is_taken_refuses() {
    assert_eq!(taken(Ok(())), Ok(true));
    assert_eq!(taken(Err(TryLockError::WouldBlock)), Err(()));
    let none = io::Error::from(io::ErrorKind::Unsupported);
    assert_eq!(taken(Err(TryLockError::Error(none))), Ok(false));
}

/// A list that was just cancelled holds it until its program has ended.
#[test]
fn a_use_that_ends_soon_is_waited_for() {
    let (_tmp, config) = config();
    let held = using(&config, "a").unwrap();
    let ends = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(150));
        drop(held);
    });
    assert!(alone_in(&config, "a", 50).unwrap().is_some());
    ends.join().unwrap();
}

#[test]
fn a_use_that_stays_is_refused_after_the_tries() {
    let (_tmp, config) = config();
    let _held = using(&config, "a").unwrap();
    let from = Instant::now();
    assert!(alone_in(&config, "a", 3).is_err());
    assert!(from.elapsed() >= Duration::from_millis(200));
}
