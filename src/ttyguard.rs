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
//! "would block", crossterm returns, stdin is put back, and hdir ends the
//! ordinary way, as for a termination signal. The watchdog only ever touches the terminal
//! descriptors: no job, no file, no answer.
//!
//! A terminal that lives on but will never be hdir's again (HDIR-270, see
//! `orphan`) is treated the same way, except that its settings are left alone.
//! If the shell is back in front (see `orphan`), the escape sequences that undo hdir's screen
//! and key modes are written once; over any other program nothing is.
//!
//! Until then a frame may be refused there (`stty tostop`): [`wait_refused`]
//! waits for one or the other instead of ending on the error (HDIR-530).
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
    /// The terminal is given up at the latest so long after it refused a
    /// frame, whatever the watchdog could find out.
    const REFUSED_MAX: Duration = Duration::from_secs(10);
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
    static ABANDONED: AtomicBool = AtomicBool::new(false);
    /// Which descriptor crossterm reads and what can stand in for it. All
    /// atomics: the handler of [`KICK`] uses it.
    pub(super) struct Swap {
        /// The descriptor that is swapped (stdin).
        target: RawFd,
        stand_in: AtomicI32,
        /// The real one, to be put back.
        saved: AtomicI32,
        /// When the running crossterm call began, in ms since [`epoch`]
        /// plus one; 0 = none.
        inside: AtomicU64,
        /// The watchdog asks for the swap.
        wanted: AtomicBool,
        swapped: AtomicBool,
        /// The reading is over: nothing is asked for any more.
        closed: AtomicBool,
    }

    impl Swap {
        pub(super) const fn new(target: RawFd) -> Swap {
            Swap {
                target,
                stand_in: AtomicI32::new(-1),
                saved: AtomicI32::new(-1),
                inside: AtomicU64::new(0),
                wanted: AtomicBool::new(false),
                swapped: AtomicBool::new(false),
                closed: AtomicBool::new(false),
            }
        }

        /// Both descriptors stay open for as long as the `Swap` is used.
        pub(super) fn set(&self, stand_in: RawFd, saved: RawFd) {
            self.stand_in.store(stand_in, Ordering::SeqCst);
            self.saved.store(saved, Ordering::SeqCst);
        }

        /// A crossterm call begins.
        pub(super) fn enter(&self, now_ms: u64) {
            self.inside.store(now_ms, Ordering::SeqCst);
        }

        /// The call is back: the real descriptor too, before anything else
        /// can be started with the stand-in. In this order a kick in between
        /// still finds nothing to do.
        pub(super) fn leave(&self) {
            self.inside.store(0, Ordering::SeqCst);
            self.wanted.store(false, Ordering::SeqCst);
            self.put_back();
        }

        fn since(&self) -> Option<u64> {
            Some(self.inside.load(Ordering::SeqCst)).filter(|&t| t != 0)
        }

        /// Ask for the swap; `false` once the reading is over.
        pub(super) fn want(&self) -> bool {
            if self.closed.load(Ordering::SeqCst) {
                return false;
            }
            self.wanted.store(true, Ordering::SeqCst);
            true
        }

        /// The handler's work: only atomics and `dup2`, async-signal-safe.
        /// It runs on the reading thread, so what it sees of `inside` and
        /// `closed` cannot change under it: a kick that comes late, after
        /// the call or after [`close`](Self::close), does nothing.
        pub(super) fn kick(&self) {
            let fd = self.stand_in.load(Ordering::SeqCst);
            let asked = self.wanted.load(Ordering::SeqCst)
                && self.since().is_some()
                && !self.closed.load(Ordering::SeqCst);
            if asked && fd >= 0 {
                // SAFETY: puts the stand-in where crossterm reads
                unsafe {
                    libc::dup2(fd, self.target);
                }
                self.swapped.store(true, Ordering::SeqCst);
            }
        }

        fn put_back(&self) {
            if self.swapped.swap(false, Ordering::SeqCst) {
                // SAFETY: puts back the descriptor `kick` replaced
                unsafe {
                    libc::dup2(self.saved.load(Ordering::SeqCst), self.target);
                }
            }
        }

        /// The reading is over.
        pub(super) fn close(&self) {
            self.closed.store(true, Ordering::SeqCst);
            self.wanted.store(false, Ordering::SeqCst);
            self.put_back();
        }

        /// What a `rescue` that passed its check just before [`close`]
        /// (Self::close) goes on to do.
        #[cfg(test)]
        pub(super) fn want_late(&self) {
            self.wanted.store(true, Ordering::SeqCst);
        }
    }

    static SWAP: Swap = Swap::new(libc::STDIN_FILENO);

    extern "C" fn on_kick(_: libc::c_int) {
        SWAP.kick();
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
        SWAP.set(guard.empty.0.as_raw_fd(), guard.stdin.as_raw_fd());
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

    /// Is the terminal another program's for good?
    pub fn abandoned() -> bool {
        ABANDONED.load(Ordering::SeqCst)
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
                discard(g, fd as RawFd);
            }
        }
    }

    fn discard(g: &Guard, fd: RawFd) {
        // SAFETY: replaces a standard descriptor with /dev/null
        unsafe {
            libc::dup2(g.null.as_raw_fd(), fd);
        }
    }

    /// Give the terminal up: in this order, so that whoever sees it lost
    /// writes and sets nothing.
    ///
    /// A shell that is back in front gets hdir's modes undone first, or each
    /// key typed at it would arrive as a code, `reset` too. It is written on
    /// a descriptor of its own, after stdout is gone, so that no frame can
    /// follow it.
    fn abandon(g: &Guard) {
        if ABANDONED.swap(true, Ordering::SeqCst) {
            return;
        }
        for fd in 1..3 {
            if g.tty[fd] {
                discard(g, fd as RawFd);
            }
        }
        if crate::orphan::shell_in_front_now(g.stdin.as_raw_fd())
            && let Some(bytes) = crate::term::hand_back()
        {
            // best effort: there is no one to tell
            let _ = crate::orphan::write_once(std::path::Path::new("/dev/tty"), &bytes);
        }
        LOST.store(true, Ordering::SeqCst);
    }

    /// Was a write that failed with `error` refused because the group `own` is
    /// not the one in front of the terminal? The kernel says so only to a
    /// group that nothing brings back (another one is stopped until it is),
    /// and only under `stty tostop`.
    pub fn refused(error: Option<i32>, front: libc::pid_t, own: libc::pid_t) -> bool {
        error == Some(libc::EIO) && front > 0 && front != own
    }

    /// After a frame failed with `error`: when it was only [`refused`], this
    /// waits until hdir is in front all the same or is to end (the terminal
    /// was given up, a signal came), and says `true`: that is no error.
    pub fn wait_refused(error: &io::Error) -> bool {
        let Some(g) = GUARD.get().filter(|g| g.tty[1]) else {
            return false;
        };
        let still = || {
            // SAFETY: only ask about this process and a descriptor
            let (front, own) = unsafe { (libc::tcgetpgrp(g.stdin.as_raw_fd()), libc::getpgrp()) };
            refused(error.raw_os_error(), front, own)
        };
        if !still() {
            return false;
        }
        let since = Instant::now();
        while still() && !gone() && !crate::term::termination_requested() {
            if since.elapsed() >= REFUSED_MAX {
                abandon(g);
            }
            std::thread::sleep(TICK / 4);
        }
        true
    }

    fn rescue(g: &Guard) {
        if !SWAP.want() {
            return;
        }
        // SAFETY: the reading thread lives as long as the process
        unsafe {
            libc::pthread_kill(g.main, KICK);
        }
    }

    fn watch() {
        let mut orphan = crate::orphan::Watch::default();
        loop {
            std::thread::sleep(TICK);
            let Some(g) = GUARD.get() else { return };
            let mut gone = gone();
            if !gone && orphan.due() && orphan.saw(crate::orphan::judge_now(g.stdin.as_raw_fd())) {
                abandon(g);
                gone = true;
            }
            if gone && !abandoned() {
                silence(g);
            }
            let inside = SWAP
                .since()
                .map(|t| Duration::from_millis(now_ms().saturating_sub(t)));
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
                SWAP.leave();
            }
        }
        SWAP.enter(now_ms());
        let _left = Left;
        f()
    }

    /// The reading is over: give stdin back and swap nothing more. Call it
    /// on the reading thread, before the terminal is restored.
    ///
    /// An hdir that ends before the watchdog has made up its mind (a signal
    /// came) gives a terminal that is not its any more up here: to restore it
    /// in the ordinary way may be refused (`stty tostop`).
    pub fn close() {
        SWAP.close();
        let Some(g) = GUARD.get() else {
            return;
        };
        if gone() {
            silence(g);
        } else if crate::orphan::judge_now(g.stdin.as_raw_fd()) == crate::orphan::Verdict::Abandoned
        {
            abandon(g);
        }
    }
}

#[cfg(not(unix))]
mod imp {
    pub fn install() {}
    pub fn abandoned() -> bool {
        false
    }
    pub fn lost() -> bool {
        false
    }
    pub fn gone() -> bool {
        false
    }
    pub fn wait_refused(_: &std::io::Error) -> bool {
        false
    }
    pub fn inside<T>(f: impl FnOnce() -> T) -> T {
        f()
    }
    pub fn close() {}
}

pub use imp::{abandoned, close, gone, inside, install, lost, wait_refused};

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
    use super::imp::{Swap, line_is_dead, must_rescue, refused};
    use std::io::{self, Read, Write};
    use std::os::fd::{AsRawFd, OwnedFd};
    use std::time::Duration;

    #[test]
    fn only_an_io_error_in_the_background_is_a_refusal() {
        assert!(refused(Some(libc::EIO), 7, 8));
        assert!(!refused(Some(libc::EIO), 8, 8), "in front");
        assert!(!refused(Some(libc::EIO), -1, 8), "no terminal of its own");
        assert!(!refused(Some(libc::EAGAIN), 7, 8));
        assert!(!refused(None, 7, 8));
    }

    /// A `Swap` over a descriptor of the test's own instead of stdin: the
    /// "terminal" is a pipe with a byte in it, the stand-in an empty one.
    struct Fake {
        swap: Swap,
        target: std::fs::File,
        _real: (OwnedFd, io::PipeWriter),
        _empty: (io::PipeReader, io::PipeWriter),
    }

    impl Fake {
        fn new() -> Fake {
            let (real, mut typed) = io::pipe().unwrap();
            let (empty, held) = io::pipe().unwrap();
            typed.write_all(b"k").unwrap();
            nonblocking(&real);
            nonblocking(&empty);
            let real: OwnedFd = real.into();
            let target = std::fs::File::from(real.try_clone().unwrap());
            let swap = Swap::new(target.as_raw_fd());
            swap.set(empty.as_raw_fd(), real.as_raw_fd());
            Fake {
                swap,
                target,
                _real: (real, typed),
                _empty: (empty, held),
            }
        }

        /// Does the swapped descriptor still read the "terminal"? (Takes the
        /// byte, so ask once.)
        fn reads_the_terminal(&mut self) -> bool {
            let mut b = [0u8; 1];
            match self.target.read(&mut b) {
                Ok(1) => true,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => false,
                other => panic!("{other:?}"),
            }
        }
    }

    fn nonblocking(fd: &impl AsRawFd) {
        // SAFETY: sets a flag on a descriptor the caller owns
        unsafe {
            libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK);
        }
    }

    #[test]
    fn a_kick_inside_a_call_puts_the_stand_in_there() {
        let mut f = Fake::new();
        f.swap.enter(1);
        assert!(f.swap.want());
        f.swap.kick();
        assert!(!f.reads_the_terminal());
    }

    /// What is started after the call (an editor, a shell) gets the real one.
    #[test]
    fn the_real_descriptor_is_back_when_the_call_is() {
        let mut f = Fake::new();
        f.swap.enter(1);
        f.swap.want();
        f.swap.kick();
        f.swap.leave();
        assert!(f.reads_the_terminal());
    }

    /// The signal can arrive after the call it was meant for has returned.
    #[test]
    fn a_kick_after_the_call_ended_changes_nothing() {
        let mut f = Fake::new();
        f.swap.enter(1);
        f.swap.want();
        f.swap.leave();
        f.swap.kick();
        assert!(f.reads_the_terminal());
    }

    #[test]
    fn a_kick_after_close_changes_nothing() {
        let mut f = Fake::new();
        f.swap.close();
        assert!(!f.swap.want());
        f.swap.want_late();
        f.swap.enter(1);
        f.swap.kick();
        assert!(f.reads_the_terminal());
    }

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
