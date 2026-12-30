//! The walk inside a folder being deleted: what is counted, how it is
//! cancelled, and the few threads that take a batch of files on a network
//! drive. No system calls here: the callers give the work.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

/// How many deletes are in flight at once on a network drive: each file is a
/// few round trips to the server.
pub(crate) const THREADS: usize = 8;

/// Run `op` on every item with up to `threads` at a time, the calling thread
/// being one of them. `between` runs on the calling thread before each item it
/// takes. Nothing more is taken once `stop` is set or an `op` failed (those
/// running finish). The first failure is returned with the item's index.
pub(crate) fn split<T: Sync, E: Send>(
    items: &[T],
    threads: usize,
    stop: &AtomicBool,
    between: &mut dyn FnMut(),
    op: &(dyn Fn(&T) -> Result<(), E> + Sync),
) -> Result<(), (usize, E)> {
    let next = AtomicUsize::new(0);
    let first: Mutex<Option<(usize, E)>> = Mutex::new(None);
    let run = |between: &mut dyn FnMut()| {
        while next.load(Ordering::Relaxed) < items.len() {
            between();
            if stop.load(Ordering::Relaxed) {
                break;
            }
            let i = next.fetch_add(1, Ordering::Relaxed);
            let Some(item) = items.get(i) else {
                break;
            };
            if let Err(e) = op(item) {
                let mut first = first.lock().unwrap_or_else(|p| p.into_inner());
                first.get_or_insert((i, e));
                stop.store(true, Ordering::Relaxed);
            }
        }
    };
    std::thread::scope(|s| {
        for _ in 1..threads.min(items.len()) {
            // a thread that cannot be had leaves the work to the others
            let _ = std::thread::Builder::new().spawn_scoped(s, || run(&mut || {}));
        }
        run(between);
    });
    match first.into_inner().unwrap_or_else(|p| p.into_inner()) {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

/// What the walk inside one target tells and is told.
pub(crate) struct Watch<'a> {
    cancel: &'a dyn Fn() -> bool,
    tick: &'a mut dyn FnMut(u64),
    /// Entries removed inside the target (not the target itself).
    removed: AtomicU64,
    /// Instead of asking whether the drive is remote (tests).
    pub(crate) threads: Option<usize>,
    /// As on a file system without POSIX delete (tests).
    #[cfg(windows)]
    pub(crate) old_disposition: bool,
}

impl<'a> Watch<'a> {
    pub(crate) fn new(cancel: &'a dyn Fn() -> bool, tick: &'a mut dyn FnMut(u64)) -> Self {
        Watch {
            cancel,
            tick,
            removed: AtomicU64::new(0),
            threads: None,
            #[cfg(windows)]
            old_disposition: false,
        }
    }

    pub(crate) fn cancel_fn(&self) -> &'a dyn Fn() -> bool {
        self.cancel
    }

    pub(crate) fn cancelled(&self) -> bool {
        (self.cancel)()
    }

    pub(crate) fn count(&self) -> u64 {
        self.removed.load(Ordering::Relaxed)
    }

    /// One more entry is gone.
    pub(crate) fn one_gone(&mut self) {
        let n = self.removed.fetch_add(1, Ordering::Relaxed) + 1;
        (self.tick)(n);
    }

    /// [`split`] that looks at the cancel and tells the count as it goes;
    /// `op` adds what it removed to the counter. `Ok(true)`: cancelled.
    pub(crate) fn batch<T: Sync, E: Send>(
        &mut self,
        items: &[T],
        threads: usize,
        op: &(dyn Fn(&T, &AtomicU64) -> Result<(), E> + Sync),
    ) -> Result<bool, (usize, E)> {
        // already cancelled: no thread takes even one
        if !items.is_empty() && self.cancelled() {
            return Ok(true);
        }
        let stop = AtomicBool::new(false);
        let Watch {
            cancel,
            tick,
            removed,
            ..
        } = self;
        let removed: &AtomicU64 = removed;
        let result = split(
            items,
            threads,
            &stop,
            &mut || {
                tick(removed.load(Ordering::Relaxed));
                if cancel() {
                    stop.store(true, Ordering::Relaxed);
                }
            },
            &|item| op(item, removed),
        );
        tick(removed.load(Ordering::Relaxed));
        result.map(|()| stop.load(Ordering::Relaxed))
    }
}

/// Whether several deletes are sent at once on a Linux file system of this
/// `statfs` type: a network one, or FUSE (sshfs and the like).
#[cfg(any(target_os = "linux", test))]
pub(crate) fn fans_out_magic(magic: u32) -> bool {
    const FUSE: u32 = 0x6573_5546;
    crate::watch::network_fs_magic(magic) || magic == FUSE
}

/// As [`fans_out_magic`], by the `f_fstypename` of macOS.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn fans_out_name(name: &[u8]) -> bool {
    crate::watch::network_fs_name(name) || matches!(name, b"macfuse" | b"osxfuse")
}

/// Windows: whether an entry with these attributes and reparse tag stands for
/// something else (a symlink, junction or mount point): a reparse point whose
/// tag is a name surrogate (`IsReparseTagNameSurrogate`), as std's
/// `is_symlink` and so [`super::Kind::of_meta`] tell it. Other reparse points
/// (cloud placeholders, deduplication) are what they look like.
#[cfg(any(windows, test))]
pub(crate) fn is_link(attributes: u32, tag: u32) -> bool {
    const REPARSE_POINT: u32 = 0x400;
    const NAME_SURROGATE: u32 = 0x2000_0000;
    attributes & REPARSE_POINT != 0 && tag & NAME_SURROGATE != 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::sync::atomic::Ordering::SeqCst;

    #[test]
    fn every_item_is_done_once() {
        for threads in [1, 8] {
            let items: Vec<usize> = (0..100).collect();
            let done: Vec<AtomicUsize> = (0..100).map(|_| AtomicUsize::new(0)).collect();
            let stop = AtomicBool::new(false);
            let r: Result<(), (usize, ())> = split(&items, threads, &stop, &mut || {}, &|&i| {
                done[i].fetch_add(1, SeqCst);
                Ok(())
            });
            assert_eq!(r, Ok(()));
            assert!(done.iter().all(|d| d.load(SeqCst) == 1), "{threads}");
        }
    }

    #[test]
    fn the_first_error_comes_back_with_its_item_and_the_rest_is_left() {
        for threads in [1, 8] {
            let items: Vec<usize> = (0..1000).collect();
            let done = AtomicUsize::new(0);
            let stop = AtomicBool::new(false);
            let r = split(&items, threads, &stop, &mut || {}, &|&i| {
                if i == 3 {
                    return Err("no");
                }
                std::thread::sleep(std::time::Duration::from_millis(1));
                done.fetch_add(1, SeqCst);
                Ok(())
            });
            assert_eq!(r, Err((3, "no")), "{threads}");
            assert!(done.load(SeqCst) < 999, "{threads}");
        }
    }

    #[test]
    fn a_stop_leaves_what_was_not_taken() {
        for threads in [1, 8] {
            let items: Vec<usize> = (0..1000).collect();
            let done = AtomicUsize::new(0);
            let stop = AtomicBool::new(false);
            let r: Result<(), (usize, ())> = split(&items, threads, &stop, &mut || {}, &|_| {
                if done.fetch_add(1, SeqCst) == 9 {
                    stop.store(true, SeqCst);
                }
                std::thread::sleep(std::time::Duration::from_millis(1));
                Ok(())
            });
            assert_eq!(r, Ok(()));
            let done = done.load(SeqCst);
            assert!((10..100).contains(&done), "{threads}: {done}");
        }
    }

    #[test]
    fn a_batch_is_cancelled_between_items_and_tells_the_count() {
        let stop = Cell::new(false);
        let mut seen = Vec::new();
        let cancel = || stop.get();
        let mut tick = |n: u64| {
            seen.push(n);
            if n >= 3 {
                stop.set(true);
            }
        };
        let mut watch = Watch::new(&cancel, &mut tick);
        let items = [0u8; 10];
        let r: Result<bool, (usize, ())> = watch.batch(&items, 1, &|_, removed| {
            removed.fetch_add(1, SeqCst);
            Ok(())
        });
        assert_eq!(r, Ok(true));
        assert_eq!(watch.count(), 3);
        assert_eq!(seen.last(), Some(&3));
    }

    #[test]
    fn only_a_name_surrogate_reparse_point_is_a_link() {
        const DIRECTORY: u32 = 0x10;
        const REPARSE: u32 = 0x400;
        // a symlink, a junction or mount point
        for tag in [0xA000_000C, 0xA000_0003] {
            assert!(is_link(DIRECTORY | REPARSE, tag), "{tag:#x}");
            assert!(is_link(REPARSE, tag), "{tag:#x}");
        }
        // OneDrive and other cloud folders, deduplication
        for tag in [0x9000_001A, 0x9000_601A, 0x8000_0013] {
            assert!(!is_link(DIRECTORY | REPARSE, tag), "{tag:#x}");
            assert!(!is_link(REPARSE, tag), "{tag:#x}");
        }
        // no reparse point: what is in the tag's place is something else
        for tag in [0, 0xA000_000C] {
            assert!(!is_link(DIRECTORY, tag), "{tag:#x}");
        }
    }

    #[test]
    fn several_deletes_at_once_on_network_and_fuse_file_systems() {
        // NFS, SMB, CIFS, SMB2, FUSE, 9p
        for yes in [
            0x6969,
            0x517B,
            0xFF53_4D42,
            0xFE53_4D42,
            0x6573_5546,
            0x0102_1997,
        ] {
            assert!(fans_out_magic(yes), "{yes:#x}");
        }
        // ext4, btrfs, xfs, tmpfs, overlay
        for no in [0xEF53, 0x9123_683E, 0x5846_5342, 0x0102_1994, 0x794C_7630] {
            assert!(!fans_out_magic(no), "{no:#x}");
        }
        for yes in ["smbfs", "nfs", "afpfs", "webdav", "macfuse", "osxfuse"] {
            assert!(fans_out_name(yes.as_bytes()), "{yes}");
        }
        for no in ["apfs", "hfs", "exfat", "msdos", "devfs", ""] {
            assert!(!fans_out_name(no.as_bytes()), "{no}");
        }
    }
}
