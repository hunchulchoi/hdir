//! The workers a window of a record (the failure log, the journal) reads and
//! changes its file with: a read and a change at most are awaited, a slow one
//! is said so, and hung ones never pile up.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

/// A read that takes this long is said to be slow, and `r` starts another.
pub const SLOW_AFTER: Duration = Duration::from_secs(3);
/// Workers on the file at once, hung ones included.
pub const MAX_THREADS: usize = 3;

pub struct Reads<D> {
    /// Workers alive, of all panes.
    threads: Arc<AtomicUsize>,
    /// The read awaited, and when it was started.
    rx: Option<(Receiver<D>, Instant)>,
    /// The change awaited: no other until it is done or slow.
    write: Option<(Receiver<D>, Instant)>,
    /// Nothing was read yet: no worker was free.
    refused: bool,
    /// More was written while reading.
    stale: bool,
    told_slow: bool,
}

impl<D> Default for Reads<D> {
    fn default() -> Self {
        Reads::new(Arc::default())
    }
}

impl<D> Reads<D> {
    pub fn new(threads: Arc<AtomicUsize>) -> Self {
        Reads {
            threads,
            rx: None,
            write: None,
            refused: false,
            stale: false,
            told_slow: false,
        }
    }
}

impl<D: Send + 'static> Reads<D> {
    /// Do `work` on a worker; `writes`: it changes the file. `read`: the file
    /// was read before. `Ok(false)`: not started, another one is at it.
    /// `Err`: no thread could be made.
    pub fn start(
        &mut self,
        name: &str,
        writes: bool,
        read: bool,
        now: Instant,
        work: impl FnOnce() -> D + Send + 'static,
    ) -> Result<bool, String> {
        let slow = self.slow(now);
        if self.write.is_some() && !slow {
            self.stale = true;
            return Ok(!writes);
        }
        if self.rx.is_some() && !writes && !slow {
            self.stale = true;
            return Ok(true);
        }
        if self.threads.load(Ordering::SeqCst) >= MAX_THREADS {
            self.refused = !read;
            return Ok(false);
        }
        let (send, receive) = mpsc::channel();
        let alive = Alive::new(&self.threads);
        std::thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                let _alive = alive;
                let _ = send.send(work());
            })
            .map_err(|e| e.to_string())?;
        if writes {
            // (a read under way would tell of what was before)
            self.write = Some((receive, now));
            self.rx = None;
        } else {
            self.rx = Some((receive, now));
        }
        self.refused = false;
        self.told_slow = false;
        Ok(true)
    }

    pub fn loading(&self) -> bool {
        self.rx.is_some() || self.write.is_some()
    }

    /// Is a worker awaited for longer than it should take?
    pub fn slow(&self, now: Instant) -> bool {
        [&self.rx, &self.write]
            .into_iter()
            .flatten()
            .any(|(_, since)| now.saturating_duration_since(*since) >= SLOW_AFTER)
    }

    /// Nothing was read yet for want of a worker, and one is free now.
    pub fn waits_for_a_worker(&self) -> bool {
        self.refused && self.threads.load(Ordering::SeqCst) < MAX_THREADS
    }

    /// `true` once, when a worker becomes slow: the screen changes.
    pub fn turned_slow(&mut self, now: Instant) -> bool {
        let turned = self.slow(now) && !self.told_slow;
        self.told_slow |= turned;
        turned
    }

    /// Something was written since the last read began.
    pub fn take_stale(&mut self) -> bool {
        !self.loading() && std::mem::take(&mut self.stale)
    }

    /// What a worker sent: `None` nothing yet, `Some(None)` it died.
    pub fn take(&mut self) -> Option<Option<D>> {
        if let Some(done) = received(&mut self.write) {
            // (begun before the write ended)
            self.rx = None;
            return Some(done);
        }
        received(&mut self.rx)
    }
}

/// What the worker in `slot` sent, if it did: the slot is free then.
fn received<D>(slot: &mut Option<(Receiver<D>, Instant)>) -> Option<Option<D>> {
    let done = match slot.as_ref()?.0.try_recv() {
        Ok(done) => Some(done),
        Err(TryRecvError::Empty) => return None,
        Err(TryRecvError::Disconnected) => None,
    };
    *slot = None;
    Some(done)
}

/// Ends the count of a worker however it ends.
struct Alive(Arc<AtomicUsize>);

impl Alive {
    fn new(count: &Arc<AtomicUsize>) -> Self {
        count.fetch_add(1, Ordering::SeqCst);
        Alive(Arc::clone(count))
    }
}

impl Drop for Alive {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}
