//! The remote source of the log follow pane: one long-lived `ssh` child
//! running [`crate::remote::follow_cmd`]. Its stdout is the log text; its
//! stderr carries what `tail -F` says about the file (gone, back, replaced,
//! truncated) and the sign that it started.
//!
//! Dropping the [`Follower`] kills the child from the drop itself (never
//! waiting); the worker thread reaps it.

use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::follow_src::{CHUNK, Event, Follower, Kill, Marker, QUEUE, State};
use crate::remote::{
    FOLLOW_MISSING, FOLLOW_NOT_FILE, FOLLOW_NOT_READABLE, FOLLOW_READY, follow_cmd,
};
use crate::session::{RemoteSession, SessionError, Stream};

/// The longest stderr line kept, in characters.
pub const LINE_MAX: usize = 512;
/// Stderr lines kept for the error text.
const KEEP_LINES: usize = 8;
/// How long ssh may take to exit once its output has ended; then it is killed.
const END_WAIT: Duration = Duration::from_secs(5);
/// How long what is left on stderr is waited for after the exit: another
/// process may hold it open.
const ERR_WAIT: Duration = Duration::from_secs(3);

/// What a line of stderr means.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Note {
    /// The follow started (also for an empty file, which prints nothing).
    Ready,
    /// The file is gone.
    Waiting,
    /// It is not there, said by our own script: this `tail` may never say
    /// that it came.
    Missing,
    /// The file is there but cannot be read.
    Denied,
    /// Another file (or the same name made again) is followed from its start.
    Replaced,
    Truncated,
    /// The shell's noise as the wrapper ends.
    Noise,
    Other,
}

pub fn classify(line: &str) -> Note {
    // by the end of the line: the file name in it may hold any words
    let closed = line.contains("has become inaccessible") || line.contains("cannot open");
    if line == FOLLOW_READY {
        Note::Ready
    } else if line == FOLLOW_MISSING
        || (line.starts_with("tail: can't open") && line.ends_with("No such file or directory"))
    {
        // the second is BusyBox
        Note::Missing
    } else if closed && line.ends_with("No such file or directory") {
        Note::Waiting
    } else if closed && line.ends_with("Permission denied") {
        Note::Denied
    } else if line.ends_with("following new file")
        || line.ends_with("following end of new file")
        || line.ends_with("has become accessible")
    {
        Note::Replaced
    } else if line.ends_with(": file truncated") {
        Note::Truncated
    } else if !line.starts_with("tail") && line.contains("Terminated") {
        Note::Noise
    } else {
        Note::Other
    }
}

/// Joins what stderr gives in pieces into lines: one message can arrive in
/// several reads. Never holds more than [`LINE_MAX`] characters of a line.
#[derive(Default)]
pub struct Lines {
    buf: Vec<u8>,
}

impl Lines {
    pub fn push(&mut self, bytes: &[u8]) -> Vec<String> {
        let mut out = Vec::new();
        for &b in bytes {
            if b == b'\n' {
                out.push(self.take());
            } else {
                self.buf.push(b);
                if self.buf.len() >= LINE_MAX {
                    // no end in sight: what there is counts as a line
                    out.push(self.take());
                }
            }
        }
        out
    }

    fn take(&mut self) -> String {
        let line = String::from_utf8_lossy(&self.buf).into_owned();
        self.buf.clear();
        line.trim_end_matches('\r').to_string()
    }

    pub fn buffered(&self) -> usize {
        self.buf.len()
    }
}

/// The last state said, shared by the two reader threads.
struct Shared {
    /// Taken at the end of the worker, so that the queue closes even if the
    /// stderr thread is still held.
    tx: Mutex<Option<SyncSender<Event>>>,
    kill: Arc<Kill>,
    state: Mutex<State>,
    /// Waiting for a file whose coming only its first bytes may tell.
    silent: AtomicBool,
    /// The last useful stderr lines, for an error text.
    kept: Mutex<Vec<String>>,
}

impl Shared {
    fn new(tx: SyncSender<Event>, kill: Arc<Kill>) -> Self {
        Shared {
            tx: Mutex::new(Some(tx)),
            kill,
            state: Mutex::new(State::Connecting),
            silent: AtomicBool::new(false),
            kept: Mutex::new(Vec::new()),
        }
    }

    /// The last word: nothing can be queued after it.
    fn finish(&self, state: State) {
        // with the sender gone the stderr thread can send no more
        let tx = self.tx.lock().ok().and_then(|mut tx| tx.take());
        let mut ev = Event::State(state);
        while let Some(tx) = &tx
            && !self.kill.is_closed()
        {
            match tx.try_send(ev) {
                Err(TrySendError::Full(back)) => ev = back,
                _ => return,
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Queue `ev`; a full queue makes this wait for the UI until the follow
    /// is closed. False: stop.
    fn send(&self, mut ev: Event) -> bool {
        loop {
            if self.kill.is_closed() {
                return false;
            }
            let sent = match self.tx.lock().as_deref() {
                Ok(Some(tx)) => tx.try_send(ev),
                _ => return false,
            };
            match sent {
                Ok(()) => return true,
                Err(TrySendError::Disconnected(_)) => return false,
                Err(TrySendError::Full(back)) => {
                    ev = back;
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
        }
    }

    /// Say `state` unless it is the one already shown.
    fn say(&self, state: State) -> bool {
        // held while it is queued: both threads say states, and the queue must
        // have them in this order
        let Ok(mut cur) = self.state.lock() else {
            return false;
        };
        if *cur == state {
            return true;
        }
        *cur = state.clone();
        self.send(Event::State(state))
    }

    /// Data arriving while still connecting, or while waiting for a file that
    /// comes without a word: it is following.
    fn first_data(&self) -> bool {
        let Ok(mut cur) = self.state.lock() else {
            return false;
        };
        let silent = *cur == State::Waiting && self.silent.load(Ordering::SeqCst);
        if *cur != State::Connecting && !silent {
            return true;
        }
        *cur = State::Following;
        self.send(Event::State(State::Following))
    }

    /// The last line kept from stderr that is not empty and that `useful`
    /// takes.
    fn last_line(&self, useful: impl Fn(&str) -> bool) -> Option<String> {
        let kept = self.kept.lock().ok()?;
        kept.iter()
            .rfind(|l| !l.trim().is_empty() && useful(l))
            .cloned()
    }

    fn note(&self, line: &str) -> bool {
        match classify(line) {
            Note::Ready => {
                // what came before is a login banner, not an error of tail
                if let Ok(mut kept) = self.kept.lock() {
                    kept.clear();
                }
                self.say(State::Following)
            }
            Note::Missing => {
                self.silent.store(true, Ordering::SeqCst);
                self.say(State::Waiting)
            }
            Note::Waiting => {
                // a tail that says this also says when the file is back
                self.silent.store(false, Ordering::SeqCst);
                self.say(State::Waiting)
            }
            Note::Denied => self.say(State::Error(line.to_string())),
            Note::Replaced => {
                self.send(Event::Marker(Marker::Replaced)) && self.say(State::Following)
            }
            Note::Truncated => self.send(Event::Marker(Marker::Truncated)),
            Note::Noise => true,
            Note::Other => {
                if let Ok(mut kept) = self.kept.lock() {
                    if kept.len() >= KEEP_LINES {
                        kept.remove(0);
                    }
                    kept.push(line.to_string());
                }
                true
            }
        }
    }
}

/// Follow `path` on the server of `session` on a worker thread.
pub fn spawn(session: Arc<RemoteSession>, path: Vec<u8>) -> Follower {
    let (tx, rx) = mpsc::sync_channel(QUEUE);
    let (exit_tx, exit_rx) = mpsc::channel::<()>();
    let kill = Arc::new(Kill::default());
    let shared = Arc::new(Shared::new(tx.clone(), Arc::clone(&kill)));
    let worker = Arc::clone(&shared);
    let started = std::thread::Builder::new()
        .name("hdir-follow-ssh".into())
        .spawn(move || {
            run(&session, &path, &worker);
            // the queue closes before the end of the worker is told
            if let Ok(mut tx) = worker.tx.lock() {
                tx.take();
            }
            drop(exit_tx);
        });
    if let Err(e) = started {
        let _ = tx.try_send(Event::State(State::Error(e.to_string())));
    }
    Follower::with_worker(rx, kill, exit_rx)
}

fn run(session: &RemoteSession, path: &[u8], shared: &Arc<Shared>) {
    // closed before it began: nothing to start
    if !shared.send(Event::State(State::Connecting)) {
        return;
    }
    let stream = match session.follow_stream(&follow_cmd(path)) {
        Ok(s) => s,
        Err(SessionError::Disconnected) => {
            shared.finish(State::Lost(None));
            return;
        }
        Err(e) => {
            shared.finish(State::Error(e.message()));
            return;
        }
    };
    let Stream {
        mut stdout,
        stderr,
        handle,
    } = stream;
    // closed while it started: it must not run on
    if !shared.kill.register(Arc::clone(&handle)) {
        handle.kill();
        handle.wait();
        return;
    }
    let (errs_tx, errs_end) = mpsc::channel::<()>();
    {
        let shared = Arc::clone(shared);
        // if it cannot start, the sender is dropped: nothing to wait for
        let _ = std::thread::Builder::new()
            .name("hdir-follow-err".into())
            .spawn(move || {
                read_stderr(stderr, &shared);
                drop(errs_tx);
            });
    }
    let mut buf = vec![0u8; CHUNK];
    loop {
        let n = match stdout.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        if !shared.first_data() || !shared.send(Event::Data(buf[..n].to_vec())) {
            break;
        }
    }
    // the reader stopped: the child is over, or is to be stopped
    if shared.kill.is_closed() {
        handle.kill();
    }
    let code = handle.wait_for(END_WAIT).unwrap_or_else(|| {
        // it stays although its output is over: the code says nothing then
        handle.kill();
        handle.wait_for(END_WAIT);
        None
    });
    let _ = errs_end.recv_timeout(ERR_WAIT);
    if shared.kill.is_closed() {
        return; // our own kill shows nothing
    }
    end_state(shared, code);
}

fn read_stderr(mut stderr: Box<dyn Read + Send>, shared: &Shared) {
    let mut lines = Lines::default();
    let mut buf = [0u8; 1024];
    loop {
        let n = match stderr.read(&mut buf) {
            Ok(0) | Err(_) => return,
            Ok(n) => n,
        };
        for line in lines.push(&buf[..n]) {
            if !shared.note(&line) {
                return;
            }
        }
    }
}

/// The child ended by itself with `code`.
fn end_state(shared: &Shared, code: Option<i32>) {
    let why = match code {
        Some(255) => {
            // ssh's own failure code. The session is not marked: this may have
            // been a connection of its own, or one from before a reconnect;
            // the panel finds out by itself
            State::Lost(shared.last_line(|l| !l.starts_with("tail:")))
        }
        Some(c) if c == FOLLOW_NOT_FILE || c == FOLLOW_NOT_READABLE => {
            State::Refused(refusal(c).into())
        }
        other => {
            let line = shared.last_line(|l| !l.ends_with("no files remaining"));
            State::Error(line.unwrap_or_else(|| match other {
                Some(c) => crate::tr!("tail이 끝남 (종료 코드 {c})", "tail ended (exit code {c})"),
                None => crate::i18n::t("tail이 끝남", "tail ended").into(),
            }))
        }
    };
    shared.finish(why);
}

fn refusal(code: i32) -> &'static str {
    if code == FOLLOW_NOT_FILE {
        crate::i18n::t(
            "일반 파일만 따라갈 수 있음 (폴더·FIFO·장치는 안 됨)",
            "Only regular files can be followed (not folders, FIFOs or devices)",
        )
    } else {
        crate::i18n::t(
            "서버에서 이 파일을 읽을 수 없음 (권한)",
            "This file cannot be read on the server (permissions)",
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::follow_src::{Event, Marker, State};
    use crate::remote::{
        FOLLOW_MISSING, FOLLOW_NOT_FILE, FOLLOW_NOT_READABLE, FOLLOW_READY, follow_cmd,
    };
    use crate::testutil::{FakeChild, FakeStreamCmd};
    use std::time::Duration;

    const LONG: Duration = Duration::from_secs(30);

    /// A follower whose child has been asked for (the worker has called
    /// `spawn_stream`): a drop from here on has a child to kill.
    fn start(path: &[u8]) -> (Arc<FakeStreamCmd>, Arc<RemoteSession>, FakeChild, Follower) {
        let cmd = FakeStreamCmd::new();
        let child = cmd.child();
        let session = cmd.session();
        let entered = cmd.entered();
        let f = spawn(Arc::clone(&session), path.to_vec());
        entered.recv_timeout(LONG).expect("the child is started");
        (cmd, session, child, f)
    }

    fn next(f: &Follower) -> Event {
        f.rx.recv_timeout(LONG).expect("an event")
    }

    /// Events up to and including the first one `stop` accepts.
    fn until(f: &Follower, stop: impl Fn(&Event) -> bool) -> Vec<Event> {
        let mut all = Vec::new();
        loop {
            let ev = next(f);
            let done = stop(&ev);
            all.push(ev);
            if done {
                return all;
            }
        }
    }

    /// The worker has ended: nothing more can come.
    fn ended(f: &mut Follower) -> Vec<Event> {
        let gone = f.take_exit().unwrap();
        assert_eq!(
            gone.recv_timeout(LONG),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected),
            "the worker did not end"
        );
        f.rx.try_iter().collect()
    }

    #[test]
    fn classify_maps_the_messages_of_gnu_and_uutils_tail() {
        for (line, want) in [
            (
                "tail: 'a.log' has become inaccessible: No such file or directory",
                Note::Waiting,
            ),
            (
                "tail: cannot open 'a.log' for reading: No such file or directory",
                Note::Waiting,
            ),
            (
                "tail: 'a.log' has appeared;  following new file",
                Note::Replaced,
            ),
            (
                "tail: 'a.log' has been replaced;  following new file",
                Note::Replaced,
            ),
            ("tail: 'a.log' has become accessible", Note::Replaced),
            ("tail: a.log: file truncated", Note::Truncated),
            (FOLLOW_READY, Note::Ready),
            // BusyBox
            (
                "tail: can't open 'a.log': No such file or directory",
                Note::Missing,
            ),
            (
                "tail: a.log has appeared; following end of new file",
                Note::Replaced,
            ),
            ("Terminated", Note::Noise),
            ("sh: line 1:  1234 Terminated   tail -n 200 -F", Note::Noise),
            ("tail: something else", Note::Other),
            // back, but not readable: not "gone"
            (
                "tail: 'a.log' has become inaccessible: Permission denied",
                Note::Denied,
            ),
            (
                "tail: cannot open 'a.log' for reading: Permission denied",
                Note::Denied,
            ),
            // the words of a message inside a file name
            (
                "tail: 'file truncated.log' has become inaccessible: No such file or directory",
                Note::Waiting,
            ),
            (
                "tail: 'Terminated.log' has appeared;  following new file",
                Note::Replaced,
            ),
            ("tail: error reading 'file truncated.log': x", Note::Other),
        ] {
            assert_eq!(classify(line), want, "{line}");
        }
    }

    #[test]
    fn a_message_split_over_reads_is_joined_and_the_kept_text_is_capped() {
        let mut s = Lines::default();
        assert!(s.push(b"tail: 'a.log' has appe").is_empty());
        assert!(s.push(b"ared;  following ne").is_empty());
        let lines = s.push(b"w file\ntail: next\r\npart");
        assert_eq!(
            lines,
            [
                "tail: 'a.log' has appeared;  following new file",
                "tail: next"
            ]
        );
        assert_eq!(s.push(b"ial\n"), ["partial"]);
        // no newline for ever: cut, not kept without end
        let long = vec![b'x'; 3 * LINE_MAX];
        let lines = s.push(&long);
        assert!(!lines.is_empty());
        assert!(lines.iter().all(|l| l.chars().count() <= LINE_MAX));
        assert!(s.buffered() <= LINE_MAX, "{}", s.buffered());
        // non-UTF-8 bytes do not break it
        assert_eq!(s.push(b"a\xff\xfeb\n"), ["a\u{fffd}\u{fffd}b"]);
    }

    #[test]
    fn the_worker_starts_the_follow_command_for_the_path_and_says_connecting() {
        let cmd = FakeStreamCmd::new();
        let _child = cmd.child();
        let entered = cmd.entered();
        let f = spawn(
            cmd.session(),
            "/srv/log dir/한글 it's.log".as_bytes().to_vec(),
        );
        entered.recv_timeout(LONG).expect("the child is started");
        assert_eq!(next(&f), Event::State(State::Connecting));
        drop(f);
        let cmds = cmd.remote_cmds();
        assert_eq!(cmds.len(), 1, "{cmds:?}");
        assert_eq!(
            cmds[0].as_bytes(),
            follow_cmd("/srv/log dir/한글 it's.log".as_bytes())
        );
    }

    #[test]
    fn stdout_is_data_and_the_first_bytes_end_connecting() {
        let (_c, _s, child, f) = start(b"/a.log");
        assert_eq!(next(&f), Event::State(State::Connecting));
        child.stdout(b"one\ntwo\n");
        assert_eq!(next(&f), Event::State(State::Following));
        assert_eq!(next(&f), Event::Data(b"one\ntwo\n".to_vec()));
        child.stdout(b"three\n");
        assert_eq!(next(&f), Event::Data(b"three\n".to_vec()));
    }

    #[test]
    fn the_ready_sign_of_an_empty_file_means_following() {
        let (_c, _s, child, f) = start(b"/empty.log");
        assert_eq!(next(&f), Event::State(State::Connecting));
        child.stderr(format!("{FOLLOW_READY}\n").as_bytes());
        assert_eq!(next(&f), Event::State(State::Following));
    }

    #[test]
    fn what_tail_says_on_stderr_becomes_states_and_markers() {
        let (_c, _s, child, f) = start(b"/a.log");
        child.stderr(format!("{FOLLOW_READY}\n").as_bytes());
        until(&f, |e| *e == Event::State(State::Following));
        child.stderr(b"tail: '/a.log' has become inacc");
        child.stderr(b"essible: No such file or directory\n");
        assert_eq!(next(&f), Event::State(State::Waiting));
        child.stderr(b"tail: '/a.log' has appeared;  following new file\n");
        assert_eq!(next(&f), Event::Marker(Marker::Replaced));
        assert_eq!(next(&f), Event::State(State::Following));
        child.stderr(b"tail: /a.log: file truncated\nTerminated\n");
        assert_eq!(next(&f), Event::Marker(Marker::Truncated));
        child.stderr(b"tail: '/a.log' has been replaced;  following new file\n");
        assert_eq!(next(&f), Event::Marker(Marker::Replaced));
        child.stderr(b"tail: '/a.log' has become inaccessible: Permission denied\n");
        assert!(matches!(next(&f), Event::State(State::Error(m)) if m.contains("denied")));
        child.stderr(b"tail: '/a.log' has become accessible\n");
        assert_eq!(next(&f), Event::Marker(Marker::Replaced));
        assert_eq!(next(&f), Event::State(State::Following));
        // "Terminated" and the repeated Following made nothing
        assert_eq!(f.rx.try_recv().ok(), None);
    }

    #[test]
    fn dropping_the_follower_kills_the_child_and_the_worker_ends() {
        let (_c, _s, child, mut f) = start(b"/a.log");
        child.stdout(b"x\n");
        until(&f, |e| matches!(e, Event::Data(_)));
        let gone = f.take_exit().unwrap();
        drop(f);
        assert!(child.killed(), "killed by the drop itself");
        assert_eq!(
            gone.recv_timeout(LONG),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected)
        );
    }

    #[test]
    fn dropping_while_the_child_is_still_being_started_kills_it_when_it_is_there() {
        let cmd = FakeStreamCmd::new();
        let child = cmd.child();
        let session = cmd.session();
        let entered = cmd.entered();
        let gate = cmd.gate.lock().unwrap();
        let mut f = spawn(session, b"/a.log".to_vec());
        entered.recv_timeout(LONG).expect("the worker is starting");
        let gone = f.take_exit().unwrap();
        drop(f);
        drop(gate);
        child.wait_killed();
        assert_eq!(
            gone.recv_timeout(LONG),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected)
        );
    }

    #[test]
    fn dropping_while_the_worker_waits_on_a_full_queue_stops_it_too() {
        let (_c, _s, child, mut f) = start(b"/a.log");
        let sent = QUEUE + 8;
        for _ in 0..sent {
            child.stdout(&[b'x'; 100]);
        }
        // nothing is taken: the worker ends up blocked on the full queue.
        // Proof: what it reads stops short of what was sent, and stays there
        let mut last = usize::MAX;
        let mut steady = 0;
        let end = std::time::Instant::now() + Duration::from_secs(20);
        while steady < 10 && std::time::Instant::now() < end {
            std::thread::sleep(Duration::from_millis(20));
            let now = child.stdout_taken();
            // a reader that has not started yet is not a full queue
            steady = if now == last && now > 0 {
                steady + 1
            } else {
                0
            };
            last = now;
        }
        assert!(steady >= 10, "the reader never settled: {last}");
        assert!(last < sent, "the queue is full: {last} of {sent} read");
        // (state events take some of the queue too)
        assert!(
            last >= QUEUE / 2,
            "it read until the queue was full: {last}"
        );
        let gone = f.take_exit().unwrap();
        drop(f);
        child.wait_killed();
        assert_eq!(
            gone.recv_timeout(LONG),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected)
        );
    }

    #[test]
    fn exit_255_says_the_connection_is_lost_and_leaves_the_panels_session_alone() {
        let (_c, s, child, mut f) = start(b"/a.log");
        child.end(Some(255));
        let rest = ended(&mut f);
        // this child may have had a connection of its own, and the panel may
        // have reconnected (the same session) before it gave up
        assert!(s.is_alive());
        assert!(rest.contains(&Event::State(State::Lost(None))), "{rest:?}");
    }

    #[test]
    fn a_lost_connection_tells_what_ssh_said() {
        for (said, want) in [
            (
                "Welcome to prod\nchoi@prod: Permission denied (publickey).\n",
                "choi@prod: Permission denied (publickey).",
            ),
            // not tail's own words
            (
                "hdir-follow-ready\ntail: inotify cannot be used\n\
                 client_loop: send disconnect: Broken pipe\ntail: x\n",
                "client_loop: send disconnect: Broken pipe",
            ),
        ] {
            let (_c, _s, child, mut f) = start(b"/a.log");
            child.stderr(said.as_bytes());
            child.end(Some(255));
            let all = ended(&mut f);
            let want = Event::State(State::Lost(Some(want.into())));
            assert!(all.contains(&want), "{all:?}");
        }
    }

    #[test]
    fn an_ssh_that_stays_after_its_output_ended_is_killed_and_the_end_is_shown() {
        let (_c, _s, child, mut f) = start(b"/a.log");
        child.stderr(b"tail: boom\n");
        child.close_stdout();
        let all = ended(&mut f);
        assert!(child.killed());
        assert!(
            all.iter()
                .any(|e| matches!(e, Event::State(State::Error(m)) if m.contains("boom"))),
            "{all:?}"
        );
    }

    #[test]
    fn a_stderr_held_open_by_another_process_does_not_hide_the_end() {
        let (_c, _s, child, mut f) = start(b"/a.log");
        child.hold_stderr();
        child.end(Some(255));
        let all = ended(&mut f);
        assert!(all.contains(&Event::State(State::Lost(None))), "{all:?}");
        // the pane learns the end of the worker from the closed queue
        assert_eq!(
            f.rx.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Disconnected)
        );
    }

    #[test]
    fn nothing_is_said_after_the_end() {
        let (tx, rx) = mpsc::sync_channel(QUEUE);
        let shared = Shared::new(tx, Arc::default());
        shared.finish(State::Lost(None));
        // the stderr thread may still be reading
        assert!(!shared.note("tail: 'a' has become inaccessible: No such file or directory"));
        assert!(!shared.note("tail: a: file truncated"));
        let all: Vec<Event> = rx.iter().collect(); // ends: the queue is closed
        assert_eq!(all, [Event::State(State::Lost(None))]);
    }

    #[test]
    fn a_missing_file_is_waited_for_also_when_tail_says_nothing() {
        let signs = format!("{FOLLOW_READY}\n{FOLLOW_MISSING}\n");
        // BSD tail: the first lines are the only sign that it came
        let (_c, _s, child, f) = start(b"/a.log");
        child.stderr(signs.as_bytes());
        until(&f, |e| *e == Event::State(State::Waiting));
        child.stdout(b"x\n");
        assert_eq!(next(&f), Event::State(State::Following));
        assert_eq!(next(&f), Event::Data(b"x\n".to_vec()));

        // GNU tail tells it itself: late lines of the old file change nothing
        let (_c, _s, child, f) = start(b"/a.log");
        child.stderr(signs.as_bytes());
        child.stderr(b"tail: cannot open '/a.log' for reading: No such file or directory\n");
        child.stderr(b"tail: /a.log: file truncated\n"); // seen: the line before was read
        until(&f, |e| *e == Event::Marker(Marker::Truncated));
        child.stdout(b"x\n");
        assert_eq!(next(&f), Event::Data(b"x\n".to_vec()));
    }

    #[test]
    fn our_own_exit_codes_are_a_refusal_and_other_exits_an_error_with_the_stderr_line() {
        let (_c, s, child, mut f) = start(b"/dir");
        child.end(Some(FOLLOW_NOT_FILE));
        let all = ended(&mut f);
        let refused = all
            .iter()
            .any(|e| matches!(e, Event::State(State::Refused(m)) if !m.is_empty()));
        assert!(refused, "{all:?}");
        assert!(s.is_alive(), "not a connection problem");

        let (_c, _s, child, mut f) = start(b"/secret");
        child.end(Some(FOLLOW_NOT_READABLE));
        let all = ended(&mut f);
        assert!(
            all.iter()
                .any(|e| matches!(e, Event::State(State::Refused(_)))),
            "{all:?}"
        );

        let (_c, s, child, mut f) = start(b"/a.log");
        child.stderr(b"Terminated\ntail: unrecognized option\n");
        child.end(Some(1));
        let all = ended(&mut f);
        assert!(
            all.iter().any(|e| matches!(
                e, Event::State(State::Error(m)) if m.contains("unrecognized option")
            )),
            "{all:?}"
        );
        assert!(s.is_alive());

        // a login banner comes before the follow starts: it is not the error
        let (_c, _s, child, mut f) = start(b"/a.log");
        child.stderr(b"Welcome to prod\n");
        child.stderr(format!("{FOLLOW_READY}\ntail: inotify cannot be used\n").as_bytes());
        child.stderr(b"tail: read error\ntail: no files remaining\n");
        child.end(Some(1));
        let all = ended(&mut f);
        assert!(
            all.iter().any(|e| matches!(
                e, Event::State(State::Error(m)) if m.contains("read error")
            )),
            "{all:?}"
        );

        // no stderr at all: the code is named
        let (_c, _s, child, mut f) = start(b"/a.log");
        child.end(Some(3));
        let all = ended(&mut f);
        assert!(
            all.iter().any(|e| matches!(
                e, Event::State(State::Error(m)) if m.contains('3')
            )),
            "{all:?}"
        );
    }

    #[test]
    fn a_session_that_is_dead_or_cannot_start_says_so_and_the_worker_ends() {
        let cmd = FakeStreamCmd::new();
        let session = cmd.session();
        session.set_alive(false);
        let mut f = spawn(session, b"/a.log".to_vec());
        let all = ended(&mut f);
        assert!(all.contains(&Event::State(State::Lost(None))), "{all:?}");
        assert!(cmd.remote_cmds().is_empty(), "nothing was started");

        // nothing queued: the runner refuses
        let cmd = FakeStreamCmd::new();
        let mut f = spawn(cmd.session(), b"/a.log".to_vec());
        let all = ended(&mut f);
        assert!(
            all.iter().any(|e| matches!(
                e, Event::State(State::Error(m)) if m.contains("no child")
            )),
            "{all:?}"
        );
    }

    #[test]
    fn a_kill_of_our_own_shows_nothing() {
        let (_c, _s, child, mut f) = start(b"/a.log");
        until(&f, |e| *e == Event::State(State::Connecting));
        let kill = f.kill_handle();
        kill.close();
        child.wait_killed();
        let rest = ended(&mut f);
        assert!(rest.is_empty(), "{rest:?}");
    }
}
