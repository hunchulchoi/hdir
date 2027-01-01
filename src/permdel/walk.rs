//! The walk inside a folder being deleted: what is counted, how it is
//! cancelled, and the few threads that take a batch of files on a network
//! drive (Windows). No system calls here: the callers give the work.

#[cfg(any(windows, test))]
use std::io;
#[cfg(any(windows, test))]
use std::sync::Mutex;
#[cfg(any(windows, test))]
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::sync::atomic::{AtomicU64, Ordering};

/// How many deletes are in flight at once on a network drive (Windows): each
/// file is a few round trips to the server.
#[cfg(windows)]
pub(crate) const THREADS: usize = 8;

/// Run `op` on every item with up to `threads` at a time, the calling thread
/// being one of them. Every thread looks at `cancel` before it takes an item;
/// `between` runs on the calling thread before each it takes. Nothing more is
/// taken once `stop` is set (a cancel, a failed or a panicking `op`; those
/// running finish). The first failure is returned with the item's index.
#[cfg(any(windows, test))]
pub(crate) fn split<T: Sync, E: Send>(
    items: &[T],
    threads: usize,
    stop: &AtomicBool,
    cancel: &(dyn Fn() -> bool + Sync),
    between: &mut dyn FnMut(),
    op: &(dyn Fn(&T) -> Result<(), E> + Sync),
) -> Result<(), (usize, E)> {
    let next = AtomicUsize::new(0);
    let first: Mutex<Option<(usize, E)>> = Mutex::new(None);
    let run = |between: &mut dyn FnMut()| {
        let _guard = StopOnPanic(stop);
        while next.load(Ordering::Relaxed) < items.len() {
            between();
            if cancel() {
                stop.store(true, Ordering::Relaxed);
            }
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

/// A thread of [`split`] that unwinds stops the others: its own panic is
/// passed on once they are done.
#[cfg(any(windows, test))]
struct StopOnPanic<'a>(&'a AtomicBool);

#[cfg(any(windows, test))]
impl Drop for StopOnPanic<'_> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.0.store(true, Ordering::Relaxed);
        }
    }
}

/// What the walk inside one target tells and is told.
pub(crate) struct Watch<'a> {
    cancel: &'a (dyn Fn() -> bool + Sync),
    tick: &'a mut dyn FnMut(u64),
    /// Entries removed inside the target (not the target itself).
    removed: AtomicU64,
    /// Instead of asking whether the drive is remote (tests).
    #[cfg(windows)]
    pub(crate) threads: Option<usize>,
    /// As on a file system without POSIX delete (tests).
    #[cfg(windows)]
    pub(crate) old_disposition: bool,
}

impl<'a> Watch<'a> {
    pub(crate) fn new(cancel: &'a (dyn Fn() -> bool + Sync), tick: &'a mut dyn FnMut(u64)) -> Self {
        Watch {
            cancel,
            tick,
            removed: AtomicU64::new(0),
            #[cfg(windows)]
            threads: None,
            #[cfg(windows)]
            old_disposition: false,
        }
    }

    pub(crate) fn cancel_fn(&self) -> &'a (dyn Fn() -> bool + Sync) {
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

    /// [`split`] that stops on the cancel and tells the count as it goes;
    /// `op` adds what it removed to the counter. `Ok(true)`: cancelled.
    #[cfg(any(windows, test))]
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
            *cancel,
            &mut || tick(removed.load(Ordering::Relaxed)),
            &|item| op(item, removed),
        );
        tick(removed.load(Ordering::Relaxed));
        result.map(|()| stop.load(Ordering::Relaxed))
    }
}

#[cfg(any(windows, test))]
const REPARSE_POINT: u32 = 0x400;

/// Windows: whether an entry with these attributes and reparse tag stands for
/// something else (a symlink, junction or mount point): a reparse point whose
/// tag is a name surrogate (`IsReparseTagNameSurrogate`), as std's
/// `is_symlink` and so [`super::Kind::of_meta`] tell it. Other reparse points
/// (cloud placeholders, deduplication) are what they look like.
#[cfg(any(windows, test))]
pub(crate) fn is_link(attributes: u32, tag: u32) -> bool {
    const NAME_SURROGATE: u32 = 0x2000_0000;
    attributes & REPARSE_POINT != 0 && tag & NAME_SURROGATE != 0
}

/// The attributes and reparse tag of an open folder: `query` asks for both,
/// `plain` for the attributes alone, which will do when there is no reparse
/// point. Once the query was `unsupported`, `refused` keeps plain folders
/// from making it again.
#[cfg(any(windows, test))]
pub(crate) fn attributes_and_tag(
    refused: &AtomicBool,
    query: &dyn Fn() -> io::Result<(u32, u32)>,
    plain: &dyn Fn() -> io::Result<u32>,
    unsupported: &dyn Fn(&io::Error) -> bool,
) -> io::Result<(u32, u32)> {
    // `refused` comes from any volume, so it only decides what is asked
    // first: a reparse point is still asked for its tag
    if refused.load(Ordering::Relaxed) {
        let attributes = plain()?;
        return if attributes & REPARSE_POINT == 0 {
            Ok((attributes, 0))
        } else {
            query()
        };
    }
    match query() {
        Ok(both) => Ok(both),
        Err(e) => {
            if unsupported(&e) {
                refused.store(true, Ordering::Relaxed);
            }
            let attributes = plain()?;
            if attributes & REPARSE_POINT != 0 {
                return Err(e);
            }
            Ok((attributes, 0))
        }
    }
}

/// Whether the Win32 error `code` of opening an entry says that it is gone
/// (or about to be). A share that is not reached any more is no such answer:
/// what is on it is still there.
#[cfg(any(windows, test))]
pub(super) fn means_gone(code: u32) -> bool {
    const FILE_NOT_FOUND: u32 = 2;
    const PATH_NOT_FOUND: u32 = 3;
    const DELETE_PENDING: u32 = 303;
    matches!(code, FILE_NOT_FOUND | PATH_NOT_FOUND | DELETE_PENDING)
}

/// Whether the folder that is emptied is gone, after opening it once more
/// said so: `state` is what the handle held on it tells (marked for deletion,
/// number of names). A server may look the folder up by its path: moved by
/// somebody else it is "not found" there, with all that is in it.
#[cfg(any(windows, test))]
pub(super) fn folder_gone(state: io::Result<(bool, u32)>) -> io::Result<()> {
    match state {
        Ok((true, _)) => Ok(()),
        Err(e) if e.raw_os_error().is_some_and(|c| means_gone(c as u32)) => Ok(()),
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::NotFound,
            crate::tr!(
                "지우는 동안 폴더가 옮겨짐",
                "the folder was moved while it was deleted"
            ),
        )),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::Ordering::SeqCst;

    #[test]
    fn every_item_is_done_once() {
        for threads in [1, 8] {
            let items: Vec<usize> = (0..100).collect();
            let done: Vec<AtomicUsize> = (0..100).map(|_| AtomicUsize::new(0)).collect();
            let stop = AtomicBool::new(false);
            let r: Result<(), (usize, ())> =
                split(&items, threads, &stop, &|| false, &mut || {}, &|&i| {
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
            let r = split(&items, threads, &stop, &|| false, &mut || {}, &|&i| {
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
            let r: Result<(), (usize, ())> =
                split(&items, threads, &stop, &|| false, &mut || {}, &|_| {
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
    fn a_cancel_is_seen_by_every_thread_while_the_caller_is_busy() {
        let caller = std::thread::current().id();
        let items: Vec<usize> = (0..200).collect();
        let (stop, cancel) = (AtomicBool::new(false), AtomicBool::new(false));
        let taken = AtomicUsize::new(0);
        // all four hold their first item here, twice: before and after the
        // cancel is set
        let gate = std::sync::Barrier::new(4);
        let seen_while_busy = Mutex::new(0);
        let r: Result<(), (usize, ())> = split(
            &items,
            4,
            &stop,
            &|| cancel.load(SeqCst),
            &mut || {},
            &|&i| {
                taken.fetch_add(1, SeqCst);
                if i < 4 {
                    gate.wait();
                    let mine = std::thread::current().id() == caller;
                    if mine {
                        cancel.store(true, SeqCst);
                    }
                    gate.wait();
                    if mine {
                        // busy: nothing of the calling thread looks
                        std::thread::sleep(std::time::Duration::from_millis(200));
                        *seen_while_busy.lock().unwrap() = taken.load(SeqCst);
                    }
                }
                Ok(())
            },
        );
        assert_eq!(r, Ok(()));
        assert_eq!(*seen_while_busy.lock().unwrap(), 4);
        assert_eq!(taken.load(SeqCst), 4);
    }

    #[test]
    fn a_thread_that_panics_stops_the_others() {
        // (a busy computer takes its time to unwind the one that panics: the
        // others, a millisecond an item, have work for more than a second)
        let items: Vec<usize> = (0..4000).collect();
        let done = AtomicUsize::new(0);
        let stop = AtomicBool::new(false);
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            split(&items, 4, &stop, &|| false, &mut || {}, &|&i| {
                assert!(i != 3, "made to panic");
                std::thread::sleep(std::time::Duration::from_millis(1));
                done.fetch_add(1, SeqCst);
                Ok::<(), ()>(())
            })
        }));
        assert!(r.is_err());
        assert!(done.load(SeqCst) < 3000, "{}", done.load(SeqCst));
    }

    #[test]
    fn a_batch_is_cancelled_between_items_and_tells_the_count() {
        let stop = AtomicBool::new(false);
        let mut seen = Vec::new();
        let cancel = || stop.load(SeqCst);
        let mut tick = |n: u64| {
            seen.push(n);
            if n >= 3 {
                stop.store(true, SeqCst);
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
    fn a_share_that_is_not_reached_does_not_make_an_entry_gone() {
        for code in [2, 3, 303] {
            assert!(means_gone(code), "{code}");
        }
        // bad path, unexpected network error, name deleted, bad net name,
        // connection aborted, no rights
        for code in [53, 59, 64, 67, 1236, 5] {
            assert!(!means_gone(code), "{code}");
        }
    }

    #[test]
    fn a_folder_that_is_not_found_is_gone_only_when_its_handle_says_so() {
        assert!(folder_gone(Ok((true, 1))).is_ok(), "marked for deletion");
        // (a folder somebody else deleted is marked too, by either way)
        assert!(folder_gone(Ok((true, 0))).is_ok(), "gone");
        // a server that counts no names of folders
        assert!(folder_gone(Ok((false, 0))).is_err());
        let answer = |code| Err(io::Error::from_raw_os_error(code));
        assert!(folder_gone(answer(303)).is_ok(), "delete pending");
        // moved by somebody else on the server: it is there under another name
        let e = folder_gone(Ok((false, 1))).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::NotFound);
        // the share is not reached
        assert_eq!(
            folder_gone(answer(64)).unwrap_err().raw_os_error(),
            Some(64)
        );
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

    /// A volume asked once: what it answers, and how often each way was taken.
    struct Volume {
        refused: AtomicBool,
        queries: std::cell::Cell<u32>,
        plain: std::cell::Cell<u32>,
    }

    impl Volume {
        fn new(refused: bool) -> Self {
            Volume {
                refused: AtomicBool::new(refused),
                queries: Default::default(),
                plain: Default::default(),
            }
        }

        /// `tag`: the tag query answers, or fails with this error.
        fn ask(&self, attributes: u32, tag: Result<u32, i32>) -> io::Result<(u32, u32)> {
            attributes_and_tag(
                &self.refused,
                &|| {
                    self.queries.set(self.queries.get() + 1);
                    tag.map(|tag| (attributes, tag))
                        .map_err(io::Error::from_raw_os_error)
                },
                &|| {
                    self.plain.set(self.plain.get() + 1);
                    Ok(attributes)
                },
                // ERROR_INVALID_PARAMETER
                &|e| e.raw_os_error() == Some(87),
            )
        }
    }

    const DIRECTORY: u32 = 0x10;

    #[test]
    fn an_unsupported_tag_query_is_not_made_again_for_a_plain_folder() {
        let v = Volume::new(false);
        for _ in 0..3 {
            assert_eq!(v.ask(DIRECTORY, Err(87)).unwrap(), (DIRECTORY, 0));
        }
        assert_eq!((v.queries.get(), v.plain.get()), (1, 3));
    }

    #[test]
    fn a_reparse_point_is_always_asked_for_its_tag() {
        let reparse = DIRECTORY | REPARSE_POINT;
        // another volume refused before: this one may answer
        let v = Volume::new(true);
        assert_eq!(v.ask(reparse, Ok(7)).unwrap(), (reparse, 7));
        assert_eq!(v.queries.get(), 1);
        // and with no tag to be had it fails, the first time and after
        for refused in [false, true] {
            let v = Volume::new(refused);
            for _ in 0..2 {
                let e = v.ask(reparse, Err(87)).unwrap_err();
                assert_eq!(e.raw_os_error(), Some(87));
            }
            assert_eq!(v.queries.get(), 2);
        }
    }

    #[test]
    fn only_an_unsupported_answer_is_remembered() {
        let v = Volume::new(false);
        // ERROR_ACCESS_DENIED
        assert_eq!(v.ask(DIRECTORY, Err(5)).unwrap(), (DIRECTORY, 0));
        assert_eq!(v.ask(DIRECTORY, Err(5)).unwrap(), (DIRECTORY, 0));
        assert_eq!(v.queries.get(), 2);
    }
}
