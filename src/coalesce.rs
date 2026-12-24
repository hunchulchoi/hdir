//! An mpsc-like channel whose queue does not grow with stale progress.
//!
//! A worker goes on while nobody reads (a shell or an editor has the
//! terminal for hours), so a plain channel fills with progress nobody will
//! see. Here a message that has a key takes the place of the queued one with
//! the same key; a message without one is always kept. Order is that of the
//! newest sends. Sending never waits for the reader, and the lock is held
//! for the queue alone.

use std::collections::{BTreeMap, HashMap};
use std::sync::mpsc::{RecvTimeoutError, SendError, TryRecvError};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// Which messages replace each other; `None`: this one is never dropped.
pub type KeyOf<T> = fn(&T) -> Option<u64>;

/// What is kept of the older message (first) and the newer one of a key. It
/// runs under the lock, so it is only for messages that are cheap to drop.
pub type Merge<T> = fn(T, T) -> T;

struct State<T> {
    /// The queue, by the turn each message was put in.
    queue: BTreeMap<u64, (Option<u64>, T)>,
    /// Where the message of each key is.
    at: HashMap<u64, u64>,
    next: u64,
    senders: usize,
    heard: bool,
}

struct Shared<T> {
    state: Mutex<State<T>>,
    came: Condvar,
    /// The queue became empty, or the receiver went.
    read: Condvar,
    key: KeyOf<T>,
    merge: Option<Merge<T>>,
}

impl<T> Shared<T> {
    fn lock(&self) -> MutexGuard<'_, State<T>> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

pub struct Sender<T>(Arc<Shared<T>>);

pub struct Receiver<T>(Arc<Shared<T>>);

/// A channel where the newest message of a key replaces the queued one.
pub fn channel<T>(key: KeyOf<T>) -> (Sender<T>, Receiver<T>) {
    with(key, None)
}

/// [`channel`] that makes one message of the two instead.
pub fn merging<T>(key: KeyOf<T>, merge: Merge<T>) -> (Sender<T>, Receiver<T>) {
    with(key, Some(merge))
}

fn with<T>(key: KeyOf<T>, merge: Option<Merge<T>>) -> (Sender<T>, Receiver<T>) {
    let shared = Arc::new(Shared {
        state: Mutex::new(State {
            queue: BTreeMap::new(),
            at: HashMap::new(),
            next: 0,
            senders: 1,
            heard: true,
        }),
        came: Condvar::new(),
        read: Condvar::new(),
        key,
        merge,
    });
    (Sender(Arc::clone(&shared)), Receiver(shared))
}

impl<T> Sender<T> {
    /// Fails when the receiver is gone. A message it replaces is dropped after
    /// the lock is released (it may be a long list).
    pub fn send(&self, msg: T) -> Result<(), SendError<T>> {
        let key = (self.0.key)(&msg);
        let mut s = self.0.lock();
        if !s.heard {
            return Err(SendError(msg));
        }
        let old = key
            .and_then(|k| s.at.get(&k).copied())
            .and_then(|turn| s.queue.remove(&turn));
        let (msg, replaced) = match (old, self.0.merge) {
            (Some((_, old)), Some(merge)) => (merge(old, msg), None),
            (old, _) => (msg, old),
        };
        let turn = s.next;
        s.next += 1;
        if let Some(k) = key {
            s.at.insert(k, turn);
        }
        s.queue.insert(turn, (key, msg));
        drop(s);
        drop(replaced);
        self.0.came.notify_one();
        Ok(())
    }
}

impl<T> Sender<T> {
    /// Waits until nothing is queued; `false` when nobody will read. For a
    /// periodic reader, which makes no new answer while one is unread.
    pub fn wait_read(&self) -> bool {
        let mut s = self.0.lock();
        while s.heard && !s.queue.is_empty() {
            s = self.0.read.wait(s).unwrap_or_else(|e| e.into_inner());
        }
        s.heard
    }
}

impl<T> Clone for Sender<T> {
    fn clone(&self) -> Self {
        self.0.lock().senders += 1;
        Sender(Arc::clone(&self.0))
    }
}

impl<T> Drop for Sender<T> {
    fn drop(&mut self) {
        self.0.lock().senders -= 1;
        self.0.came.notify_one();
    }
}

impl<T> State<T> {
    fn pop(&mut self) -> Option<T> {
        let (_, (key, msg)) = self.queue.pop_first()?;
        if let Some(k) = key {
            self.at.remove(&k);
        }
        Some(msg)
    }
}

impl<T> Receiver<T> {
    pub fn try_recv(&self) -> Result<T, TryRecvError> {
        let mut s = self.0.lock();
        match s.pop() {
            Some(m) => {
                self.0.read.notify_all();
                Ok(m)
            }
            None if s.senders == 0 => Err(TryRecvError::Disconnected),
            None => Err(TryRecvError::Empty),
        }
    }

    pub fn recv_timeout(&self, wait: Duration) -> Result<T, RecvTimeoutError> {
        let end = Instant::now() + wait;
        let mut s = self.0.lock();
        loop {
            if let Some(m) = s.pop() {
                self.0.read.notify_all();
                return Ok(m);
            }
            if s.senders == 0 {
                return Err(RecvTimeoutError::Disconnected);
            }
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(RecvTimeoutError::Timeout);
            }
            s = self
                .0
                .came
                .wait_timeout(s, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    /// Takes all that is queued now (not what comes while it is read).
    pub fn try_iter(&self) -> impl Iterator<Item = T> {
        let mut s = self.0.lock();
        s.at.clear();
        let queue = std::mem::take(&mut s.queue);
        drop(s);
        self.0.read.notify_all();
        queue.into_values().map(|(_, m)| m)
    }

    /// How many messages wait.
    #[cfg(test)]
    pub fn waiting(&self) -> usize {
        self.0.lock().queue.len()
    }

    /// Whether a waiting message is like this; none is taken.
    #[cfg(test)]
    pub fn any(&self, like: impl Fn(&T) -> bool) -> bool {
        self.0.lock().queue.values().any(|(_, m)| like(m))
    }
}

impl<T> Drop for Receiver<T> {
    fn drop(&mut self) {
        let mut s = self.0.lock();
        s.heard = false;
        s.at.clear();
        let queue = std::mem::take(&mut s.queue);
        drop(s);
        self.0.read.notify_all();
        drop(queue);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Odd numbers replace each other; even ones are all kept.
    fn odd(n: &u32) -> Option<u64> {
        (n % 2 == 1).then_some(0)
    }

    #[test]
    fn the_newest_of_a_key_replaces_the_queued_one_and_the_rest_keep_their_order() {
        let (tx, rx) = channel(odd);
        for n in [1, 2, 3, 4, 5] {
            tx.send(n).unwrap();
        }
        assert_eq!(rx.waiting(), 3);
        assert_eq!(rx.try_iter().collect::<Vec<_>>(), [2, 4, 5]);
        // what was taken is not replaced again
        tx.send(7).unwrap();
        assert_eq!(rx.try_recv(), Ok(7));
        tx.send(9).unwrap();
        assert_eq!(rx.try_recv(), Ok(9));
    }

    #[test]
    fn a_sender_waits_until_the_queue_is_read_or_nobody_will() {
        let (tx, rx) = channel(odd);
        assert!(tx.wait_read(), "nothing queued");
        let waiting = || {
            tx.send(2).unwrap();
            let tx = tx.clone();
            let t = std::thread::spawn(move || tx.wait_read());
            std::thread::sleep(Duration::from_millis(100));
            assert!(!t.is_finished(), "went on while unread");
            t
        };
        let t = waiting();
        assert_eq!(rx.try_recv(), Ok(2));
        assert!(t.join().unwrap());
        let t = waiting();
        drop(rx);
        assert!(!t.join().unwrap());
    }

    /// Says on drop whether the channel's lock was free.
    struct Probe(
        Arc<std::sync::OnceLock<Sender<Probe>>>,
        Arc<Mutex<Vec<bool>>>,
    );

    impl Drop for Probe {
        fn drop(&mut self) {
            if let Some(tx) = self.0.get() {
                let free = tx.0.state.try_lock().is_ok();
                self.1.lock().unwrap_or_else(|e| e.into_inner()).push(free);
            }
        }
    }

    #[test]
    fn a_replaced_message_is_dropped_after_the_lock_is_released() {
        let (tx, rx) = channel(|_: &Probe| Some(0));
        let own = Arc::new(std::sync::OnceLock::new());
        let drops = Arc::new(Mutex::new(Vec::new()));
        let probe = || Probe(Arc::clone(&own), Arc::clone(&drops));
        tx.send(probe()).unwrap();
        assert!(own.set(tx.clone()).is_ok());
        tx.send(probe()).unwrap();
        assert_eq!(*drops.lock().unwrap(), [true]);
        drop(rx);
    }

    #[test]
    fn a_merge_makes_one_of_the_two() {
        let (tx, rx) = merging(odd, |old, new| old.max(new));
        tx.send(9).unwrap();
        tx.send(3).unwrap();
        assert_eq!(rx.try_iter().collect::<Vec<_>>(), [9]);
    }

    #[test]
    fn a_gone_end_is_told_like_a_channel_does() {
        let (tx, rx) = channel(odd);
        let other = tx.clone();
        tx.send(2).unwrap();
        drop(tx);
        assert_eq!(rx.try_recv(), Ok(2));
        assert_eq!(rx.try_recv(), Err(TryRecvError::Empty));
        assert_eq!(
            rx.recv_timeout(Duration::ZERO),
            Err(RecvTimeoutError::Timeout)
        );
        drop(other);
        assert_eq!(rx.try_recv(), Err(TryRecvError::Disconnected));
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(20)),
            Err(RecvTimeoutError::Disconnected)
        );
        let (tx, rx) = channel(odd);
        drop(rx);
        assert!(tx.send(1).is_err());
    }
}
