//! The lock by which two hdir take turns with a file.

use std::fs::File;
use std::ops::Deref;

/// A locked file, unlocked and then closed when dropped.
///
/// The close alone is not enough on Unix: the lock belongs to the open file,
/// and a program that another thread starts just then has a copy of it until
/// its own `exec`. The next to ask would find it locked for that long.
#[derive(Debug)]
pub struct FileLock(File);

impl FileLock {
    /// `file` is locked already, or is locked through this.
    pub fn new(file: File) -> Self {
        Self(file)
    }
}

impl Deref for FileLock {
    type Target = File;
    fn deref(&self) -> &File {
        &self.0
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        // (a file that was not locked, or a network drive that is gone: the
        // close that follows is all that can be done)
        let _ = self.0.unlock();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open(path: &std::path::Path) -> File {
        File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)
            .unwrap()
    }

    #[test]
    fn a_dropped_lock_is_free_and_an_unlock_that_was_not_needed_is_no_matter() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lock");
        let held = FileLock::new(open(&path));
        held.try_lock().unwrap();
        assert!(open(&path).try_lock().is_err());
        // by hand first: no error, and the drop has nothing left to do
        held.unlock().unwrap();
        drop(held);
        // never locked
        drop(FileLock::new(open(&path)));
        let held = FileLock::new(open(&path));
        held.try_lock().unwrap();
        drop(held);
        open(&path).try_lock().unwrap();
    }

    /// The lock of `kept` shows that the program in between does hold a copy.
    #[cfg(unix)]
    #[test]
    fn a_program_that_is_just_starting_does_not_keep_the_lock() {
        let dir = tempfile::tempdir().unwrap();
        let (path, other) = (dir.path().join("lock"), dir.path().join("kept"));
        let held = FileLock::new(open(&path));
        held.try_lock().unwrap();
        let kept = open(&other);
        kept.try_lock().unwrap();
        let start = crate::testutil::HeldStart::new();
        drop(held);
        drop(kept);
        let (free, still) = (open(&path).try_lock(), open(&other).try_lock());
        drop(start);
        assert!(free.is_ok(), "{free:?}");
        assert!(
            matches!(still, Err(std::fs::TryLockError::WouldBlock)),
            "{still:?}"
        );
    }
}
