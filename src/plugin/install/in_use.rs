//! A plugin that is in use is not swapped or removed under whoever uses it:
//! `plugin-staging/.use-<name>` is locked shared by a window that has the
//! plugin open and by each of its commands, and alone by an update and a
//! removal. Only try-locks. `using` tries once, so the UI thread waits for
//! nobody; [`alone`] tries for a moment and is for workers and the command
//! line.

use std::fs::{self, TryLockError};
use std::sync::Arc;

use super::*;

/// How often [`alone`] tries, 100 ms apart: a list that was just cancelled
/// holds the plugin until its program has ended. (Once in the tests, so that
/// those of a refusal do not wait.)
const ALONE_TRIES: u32 = if cfg!(test) { 1 } else { 5 };

/// The plugin is in use for as long as this, or a clone of it, is there.
#[derive(Debug, Clone)]
pub struct InUse(Arc<FileLock>);

impl PartialEq for InUse {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for InUse {}

/// `None`: no lock to be had here, which is no reason to refuse anything: a
/// name that is no plugin's, a folder that cannot be written.
fn lock_file(config_dir: &Path, name: &str) -> Option<fs::File> {
    // (root makes nothing in a user's folder, and opens plugins as ever)
    if !registry::valid_name(name) || root::in_users_folder(config_dir) {
        return None;
    }
    crate::config::make_dir(config_dir).ok()?;
    let staging = staging_dir(config_dir);
    own_staging(&staging).ok()?;
    // (never deleted: another may just have opened it)
    fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(staging.join(format!(".use-{name}")))
        .ok()
}

/// `Ok(true)`: locked. `Err`: another has it. Any other error, as from a file
/// system without locks, is `Ok(false)`.
fn taken(tried: Result<(), TryLockError>) -> Result<bool, ()> {
    match tried {
        Ok(()) => Ok(true),
        Err(TryLockError::WouldBlock) => Err(()),
        Err(TryLockError::Error(_)) => Ok(false),
    }
}

/// To open the plugin or run one of its commands; many may at once.
pub fn using(config_dir: &Path, name: &str) -> Result<Option<InUse>, String> {
    let Some(file) = lock_file(config_dir, name) else {
        return Ok(None);
    };
    match taken(file.try_lock_shared()) {
        Ok(locked) => Ok(locked.then(|| InUse(Arc::new(FileLock::new(file))))),
        Err(()) => Err(crate::tr!(
            "{name}: 지금 업데이트하는 중: 잠시 뒤에 다시",
            "{name}: it is just being updated, try again"
        )),
    }
}

/// To update or remove the plugin: while nobody uses it. Waits up to 400 ms:
/// not for the UI thread.
pub fn alone(config_dir: &Path, name: &str) -> Result<Option<FileLock>, String> {
    alone_in(config_dir, name, ALONE_TRIES)
}

fn alone_in(config_dir: &Path, name: &str, tries: u32) -> Result<Option<FileLock>, String> {
    let Some(file) = lock_file(config_dir, name) else {
        return Ok(None);
    };
    let mut tried = file.try_lock();
    for _ in 1..tries {
        if !matches!(tried, Err(TryLockError::WouldBlock)) {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
        tried = file.try_lock();
    }
    match taken(tried) {
        Ok(locked) => Ok(locked.then(|| FileLock::new(file))),
        Err(()) => Err(crate::tr!(
            "{name}: 다른 hdir에서 쓰는 중이라 그대로 둠",
            "{name}: another hdir is using it, left alone"
        )),
    }
}

#[cfg(test)]
mod tests;
