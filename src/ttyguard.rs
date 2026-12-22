//! The terminal going away (HDIR-264).
//!
//! crossterm 0.29 (`event/source/unix/mio.rs`, `try_read`) reads the tty in a
//! loop that a read of 0 bytes (the line is gone) or an error other than
//! "would block" never leaves, whatever the timeout: hdir spun at 100% CPU,
//! deaf to the flag a signal sets.
//!
//! Two things answer it. Every call into crossterm that can read goes through
//! [`poll`], which does not enter crossterm once the terminal is gone. It can
//! go while crossterm is inside, so a watchdog thread looks too: for a call
//! that does not come back it signals the reading thread, whose handler puts
//! an empty non-blocking pipe in the place of stdin. The next read says
//! "would block", crossterm returns, and hdir ends the ordinary way, as for a
//! termination signal. The watchdog only ever touches the terminal
//! descriptors: no job, no file, no answer.
//!
//! The swap is made by the reading thread itself because macOS holds a
//! `dup2` over a descriptor back for as long as another thread reads it.

#[cfg(unix)]
mod imp {
    use std::fs::File;
    use std::io::{self, IsTerminal};
    use std::os::fd::{AsFd, AsRawFd, OwnedFd, RawFd};
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
    use std::time::{Duration, Instant};

    /// How often the watchdog looks.
    const TICK: Duration = Duration::from_millis(200);
    /// A call still inside crossterm this long after the terminal is gone
    /// will not come back by itself.
    const STUCK_DEAD: Duration = Duration::from_millis(300);
    /// The same after a termination signal: longer than any wait crossterm
    /// is asked for (the keyboard question takes up to 2 s).
    const STUCK_STOP: Duration = Duration::from_secs(3);
    /// Sent to the reading thread to have it swap stdin. Ignored by default,
    /// so a stray one, or one that reaches a child, does nothing.
    const KICK: libc::c_int = libc::SIGURG;

    /// Is the line behind a descriptor that was a terminal at start gone?
    /// `revents` is what `poll(2)` says, `attr_error` what `tcgetattr` fails
    /// with.
    ///
    /// A hang up is only ever reported for a line that is gone. `tcgetattr`
    /// cannot fail this way on a living terminal; it covers macOS after the
    /// session leader died, where the revoked descriptor says `POLLNVAL`.
    /// `POLLNVAL` alone says nothing: macOS gives it for a living `/dev/tty`.
    pub fn line_is_dead(revents: libc::c_short, attr_error: Option<i32>) -> bool {
        revents & libc::POLLHUP != 0
            || matches!(attr_error, Some(libc::ENOTTY | libc::ENXIO | libc::EIO))
    }

    /// Must a call that has been inside crossterm for `inside` be ended?
    pub fn must_rescue(gone: bool, stop: bool, inside: Option<Duration>) -> bool {
        inside.is_some_and(|t| (gone && t >= STUCK_DEAD) || (stop && t >= STUCK_STOP))
    }

    /// Looks without reading: no input is taken.
    fn probe(fd: RawFd) -> bool {
        let mut p = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one pollfd, no wait
        let n = unsafe { libc::poll(&mut p, 1, 0) };
        let revents = if n > 0 { p.revents } else { 0 };
        // SAFETY: an out parameter of the right type
        let mut attr: libc::termios = unsafe { std::mem::zeroed() };
        // SAFETY: only reads the settings
        let error = (unsafe { libc::tcgetattr(fd, &mut attr) } != 0)
            .then(|| io::Error::last_os_error().raw_os_error())
            .flatten();
        line_is_dead(revents, error)
    }

    struct Guard {
        /// Which of the standard descriptors were terminals at start.
        tty: [bool; 3],
        /// The stand-in for stdin: a read end that has nothing and says so,
        /// and its write end, held so that it never ends.
        empty: (io::PipeReader, io::PipeWriter),
        /// The real stdin, to be put back.
        stdin: OwnedFd,
        null: File,
        main: libc::pthread_t,
    }

    static GUARD: OnceLock<Guard> = OnceLock::new();
    static LOST: AtomicBool = AtomicBool::new(false);
    /// When the running crossterm call began, in ms since [`epoch`] plus
    /// one; 0 = none.
    static INSIDE: AtomicU64 = AtomicU64::new(0);
    /// The stand-in's descriptor, for the handler.
    static STAND_IN: AtomicI32 = AtomicI32::new(-1);
    /// The watchdog asks for the swap; over once the reading is.
    static SWAP_WANTED: AtomicBool = AtomicBool::new(false);
    static SWAPPED: AtomicBool = AtomicBool::new(false);
    /// The reading is over: nothing is asked for any more.
    static CLOSED: AtomicBool = AtomicBool::new(false);

    extern "C" fn on_kick(_: libc::c_int) {
        // only atomics and dup2: async-signal-safe
        let fd = STAND_IN.load(Ordering::SeqCst);
        if SWAP_WANTED.load(Ordering::SeqCst) && fd >= 0 {
            // SAFETY: puts the stand-in where crossterm reads
            unsafe {
                libc::dup2(fd, libc::STDIN_FILENO);
            }
            SWAPPED.store(true, Ordering::SeqCst);
        }
    }

    /// A read that is blocked goes on (`SA_RESTART`), on the new descriptor.
    fn catch_kick() -> io::Result<()> {
        // SAFETY: a zeroed sigaction with a handler that is signal-safe
        let rc = unsafe {
            let mut act: libc::sigaction = std::mem::zeroed();
            act.sa_sigaction = on_kick as extern "C" fn(libc::c_int) as usize;
            libc::sigemptyset(&mut act.sa_mask);
            act.sa_flags = libc::SA_RESTART;
            libc::sigaction(KICK, &act, std::ptr::null_mut())
        };
        if rc != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    fn epoch() -> Instant {
        static EPOCH: OnceLock<Instant> = OnceLock::new();
        *EPOCH.get_or_init(Instant::now)
    }

    fn now_ms() -> u64 {
        u64::try_from(epoch().elapsed().as_millis()).unwrap_or(u64::MAX - 1) + 1
    }

    fn start() -> io::Result<()> {
        let (read, write) = io::pipe()?;
        // SAFETY: sets a flag on a descriptor held here
        if unsafe { libc::fcntl(read.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let guard = Guard {
            tty: [
                io::stdin().is_terminal(),
                io::stdout().is_terminal(),
                io::stderr().is_terminal(),
            ],
            empty: (read, write),
            stdin: io::stdin().as_fd().try_clone_to_owned()?,
            null: File::options().write(true).open("/dev/null")?,
            // SAFETY: this thread's own id
            main: unsafe { libc::pthread_self() },
        };
        catch_kick()?;
        STAND_IN.store(guard.empty.0.as_raw_fd(), Ordering::SeqCst);
        if GUARD.set(guard).is_ok() {
            std::thread::Builder::new()
                .name("tty-watch".into())
                .spawn(watch)?;
        }
        Ok(())
    }

    /// Start watching. Call on the thread that reads the terminal, before it
    /// is set up. Without it (no descriptor left) hdir runs as before.
    pub fn install() {
        let _ = start();
    }

    pub fn lost() -> bool {
        LOST.load(Ordering::SeqCst)
    }

    /// Is the terminal gone? Once it was, it stays so.
    pub fn gone() -> bool {
        if lost() {
            return true;
        }
        let Some(g) = GUARD.get() else {
            return false;
        };
        // stdin and stdout: without either there is no one to talk to. The
        // saved stdin, not descriptor 0, which may hold the stand-in.
        let dead =
            (g.tty[0] && probe(g.stdin.as_raw_fd())) || (g.tty[1] && probe(libc::STDOUT_FILENO));
        if dead {
            LOST.store(true, Ordering::SeqCst);
        }
        dead
    }

    /// What is written to a terminal that is gone goes nowhere, instead of
    /// failing: `println!` and `eprintln!` panic on an error, and a panic
    /// would cut the end of hdir short. A redirected descriptor is kept.
    fn silence(g: &Guard) {
        for fd in 1..3 {
            if g.tty[fd] && probe(fd as RawFd) {
                // SAFETY: replaces a standard descriptor with /dev/null
                unsafe {
                    libc::dup2(g.null.as_raw_fd(), fd as RawFd);
                }
            }
        }
    }

    fn rescue(g: &Guard) {
        if CLOSED.load(Ordering::SeqCst) {
            return;
        }
        SWAP_WANTED.store(true, Ordering::SeqCst);
        // SAFETY: the reading thread lives as long as the process
        unsafe {
            libc::pthread_kill(g.main, KICK);
        }
    }

    fn watch() {
        loop {
            std::thread::sleep(TICK);
            let Some(g) = GUARD.get() else { return };
            let gone = gone();
            if gone {
                silence(g);
            }
            let inside = match INSIDE.load(Ordering::SeqCst) {
                0 => None,
                since => Some(Duration::from_millis(now_ms().saturating_sub(since))),
            };
            if must_rescue(gone, crate::term::terminate_signalled(), inside) {
                rescue(g);
            }
        }
    }

    /// Run a call into crossterm that reads the terminal, for the watchdog to
    /// see.
    pub fn inside<T>(f: impl FnOnce() -> T) -> T {
        struct Left;
        impl Drop for Left {
            fn drop(&mut self) {
                INSIDE.store(0, Ordering::SeqCst);
            }
        }
        INSIDE.store(now_ms(), Ordering::SeqCst);
        let _left = Left;
        f()
    }

    /// The reading is over: give stdin back and swap nothing more. Call it
    /// on the reading thread.
    pub fn close() {
        CLOSED.store(true, Ordering::SeqCst);
        SWAP_WANTED.store(false, Ordering::SeqCst);
        let gone = gone();
        let Some(g) = GUARD.get() else {
            return;
        };
        if SWAPPED.swap(false, Ordering::SeqCst) {
            // SAFETY: puts back the descriptor the handler replaced
            unsafe {
                libc::dup2(g.stdin.as_raw_fd(), libc::STDIN_FILENO);
            }
        }
        if gone {
            silence(g);
        }
    }
}

#[cfg(not(unix))]
mod imp {
    pub fn install() {}
    pub fn lost() -> bool {
        false
    }
    pub fn gone() -> bool {
        false
    }
    pub fn inside<T>(f: impl FnOnce() -> T) -> T {
        f()
    }
    pub fn close() {}
}

pub use imp::{close, gone, inside, install, lost};

/// `event::poll` of crossterm (in `f`), which a terminal that is gone never
/// enters: then there is nothing to read, and no error either.
pub fn poll(f: impl FnOnce() -> std::io::Result<bool>) -> std::io::Result<bool> {
    if gone() {
        return Ok(false);
    }
    let found = inside(f);
    if gone() { Ok(false) } else { found }
}

#[cfg(all(test, unix))]
mod tests {
    use super::imp::{line_is_dead, must_rescue};
    use std::time::Duration;

    fn ms(n: u64) -> Option<Duration> {
        Some(Duration::from_millis(n))
    }

    #[test]
    fn a_hung_up_line_is_dead() {
        assert!(line_is_dead(libc::POLLHUP, None));
        assert!(line_is_dead(libc::POLLIN | libc::POLLHUP, None));
    }

    /// macOS after the session leader died: the descriptor is revoked.
    #[test]
    fn a_descriptor_that_is_no_terminal_any_more_is_dead() {
        for e in [libc::ENOTTY, libc::ENXIO, libc::EIO] {
            assert!(line_is_dead(libc::POLLNVAL, Some(e)), "{e}");
            assert!(line_is_dead(0, Some(e)), "{e}");
        }
    }

    #[test]
    fn a_living_terminal_is_never_dead() {
        assert!(!line_is_dead(0, None), "idle");
        assert!(!line_is_dead(libc::POLLIN, None), "input waiting");
        // macOS poll(2) on /dev/tty, alive or not
        assert!(!line_is_dead(libc::POLLNVAL, None));
        assert!(!line_is_dead(libc::POLLERR, None));
        for e in [libc::EINTR, libc::EAGAIN, libc::EBADF, libc::ENOMEM] {
            assert!(!line_is_dead(0, Some(e)), "{e}");
        }
    }

    #[test]
    fn a_wait_that_returns_in_time_is_not_disturbed() {
        assert!(!must_rescue(false, false, ms(60_000)), "nothing happened");
        assert!(!must_rescue(true, true, None), "not inside crossterm");
        assert!(!must_rescue(true, false, ms(50)), "a normal poll");
        assert!(
            !must_rescue(false, true, ms(2_100)),
            "the keyboard question"
        );
    }

    #[test]
    fn a_wait_stuck_on_a_dead_terminal_or_after_a_signal_is_ended() {
        assert!(must_rescue(true, false, ms(400)));
        assert!(must_rescue(false, true, ms(3_500)));
    }
}
