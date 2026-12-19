//! The local source of the log follow pane: a worker thread that reads what
//! a file grows by and sends it to the UI. [`FollowSource::poll_once`] does
//! one look at the file (tests call it by hand, nothing sleeps); the thread
//! is a thin loop around it.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender, TrySendError};
use std::time::Duration;

/// Where a new follow starts: this much before the end of the file.
pub const START_TAIL: u64 = 256 * 1024;
/// More than this waiting at one look: skip to the last [`START_TAIL`].
pub const SKIP_OVER: u64 = 4 * 1024 * 1024;
/// Bytes per chunk.
pub const CHUNK: usize = 64 * 1024;
/// Chunks waiting for the UI at most.
pub const QUEUE: usize = 32;
/// Time between two looks at the file.
pub const POLL_MS: u64 = 200;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Marker {
    /// Another file (or the same name made again) was started from its start.
    Replaced,
    /// The file became shorter than what was read.
    Truncated,
    /// This many bytes were not shown (too much came at once).
    Skipped(u64),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    Following,
    /// The file is gone; it is taken up when it returns.
    Waiting,
    /// A problem that may pass (permissions, a read error).
    Error(String),
    /// Not a file that can be followed; nothing more comes.
    Refused(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    Data(Vec<u8>),
    Marker(Marker),
    State(State),
}

/// What looking at the path found.
enum Opened {
    File(File, (u64, u64)),
    Missing,
    Refused(String),
    Failed(String),
}

fn open(path: &std::path::Path) -> Opened {
    let file = match crate::platform::open_follow(path) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Opened::Missing,
        Err(e) => return Opened::Failed(e.to_string()),
    };
    let meta = match file.metadata() {
        Ok(m) => m,
        Err(e) => return Opened::Failed(e.to_string()),
    };
    if !meta.is_file() {
        return Opened::Refused(
            crate::i18n::t(
                "일반 파일만 따라갈 수 있음 (폴더·FIFO·장치는 안 됨)",
                "Only regular files can be followed (not folders, FIFOs or devices)",
            )
            .into(),
        );
    }
    match crate::platform::handle_key(&file) {
        Ok(id) => Opened::File(file, id),
        Err(e) => Opened::Failed(e.to_string()),
    }
}

pub struct FollowSource {
    path: PathBuf,
    file: Option<File>,
    /// Which file `file` is.
    id: (u64, u64),
    /// Bytes of `file` taken so far (also where its cursor stands).
    offset: u64,
    /// The next bytes start inside a line: drop up to the first newline.
    drop_partial: bool,
    /// A file was followed before: the next one is "replaced".
    followed: bool,
    /// The last state sent.
    state: Option<State>,
}

impl FollowSource {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            file: None,
            id: (0, 0),
            offset: 0,
            drop_partial: false,
            followed: false,
            state: None,
        }
    }

    fn say_state(&mut self, state: State, sink: &mut dyn FnMut(Event) -> bool) -> bool {
        if self.state.as_ref() == Some(&state) {
            return true;
        }
        self.state = Some(state.clone());
        sink(Event::State(state))
    }

    /// One look at the file; events go to `sink`, which says whether to go
    /// on (false: stop looking, the UI is gone). Returns false when nothing
    /// more can come from this source.
    pub fn poll_once(&mut self, sink: &mut dyn FnMut(Event) -> bool) -> bool {
        // a rotation takes two rounds: the old file, then the new one
        for _ in 0..2 {
            if self.file.is_none() {
                match self.start(sink) {
                    Start::Going => {}
                    Start::Waiting => return true,
                    Start::Done => return false,
                }
            }
            match self.drain(sink) {
                Drain::Stop => return false,
                Drain::Failed => return true,
                Drain::Ok => {}
            }
            // the path again: is it still the file we hold?
            let there = crate::permdel::file_id(&self.path, true);
            let moved = match &there {
                Ok(id) => (id.0, id.1) != self.id,
                Err(e) => e.kind() == io::ErrorKind::NotFound,
            };
            if !moved {
                return true;
            }
            // what the old file got before it was moved, then let go of it:
            // a handle kept on a deleted file may hold its name on Windows
            match self.drain(sink) {
                Drain::Stop => return false,
                Drain::Failed | Drain::Ok => {}
            }
            self.file = None;
            if there.is_err() && !self.say_state(State::Waiting, sink) {
                return false;
            }
            if there.is_err() {
                return true;
            }
        }
        true
    }

    fn start(&mut self, sink: &mut dyn FnMut(Event) -> bool) -> Start {
        let (mut file, id) = match open(&self.path) {
            Opened::File(f, id) => (f, id),
            Opened::Missing => {
                return if self.say_state(State::Waiting, sink) {
                    Start::Waiting
                } else {
                    Start::Done
                };
            }
            Opened::Failed(e) => {
                return if self.say_state(State::Error(e), sink) {
                    Start::Waiting
                } else {
                    Start::Done
                };
            }
            Opened::Refused(e) => {
                self.say_state(State::Refused(e), sink);
                return Start::Done;
            }
        };
        let len = file.metadata().map_or(0, |m| m.len());
        if self.followed {
            self.offset = 0;
            self.drop_partial = false;
            if !sink(Event::Marker(Marker::Replaced)) {
                return Start::Done;
            }
        } else {
            self.offset = len.saturating_sub(START_TAIL);
            self.drop_partial = self.offset > 0;
        }
        if self.offset > 0 && file.seek(SeekFrom::Start(self.offset)).is_err() {
            return if self.say_state(
                State::Error(
                    crate::i18n::t("파일 위치를 옮기지 못함", "Could not seek in the file").into(),
                ),
                sink,
            ) {
                Start::Waiting
            } else {
                Start::Done
            };
        }
        self.followed = true;
        self.id = id;
        self.file = Some(file);
        if self.say_state(State::Following, sink) {
            Start::Going
        } else {
            Start::Done
        }
    }

    /// Read what the held file has beyond `offset`, as it was when this
    /// began.
    fn drain(&mut self, sink: &mut dyn FnMut(Event) -> bool) -> Drain {
        let Some(file) = self.file.as_mut() else {
            return Drain::Ok;
        };
        let len = match file.metadata() {
            Ok(m) => m.len(),
            Err(e) => {
                let ok = self.say_state(State::Error(e.to_string()), sink);
                return if ok { Drain::Failed } else { Drain::Stop };
            }
        };
        if len < self.offset {
            // shorter than what was read: truncated, start again
            if file.seek(SeekFrom::Start(0)).is_err() {
                return Drain::Failed;
            }
            self.offset = 0;
            self.drop_partial = false;
            if !sink(Event::Marker(Marker::Truncated)) {
                return Drain::Stop;
            }
        }
        if len - self.offset > SKIP_OVER {
            let to = len - START_TAIL;
            if file.seek(SeekFrom::Start(to)).is_err() {
                return Drain::Failed;
            }
            let skipped = to - self.offset;
            self.offset = to;
            self.drop_partial = true;
            if !sink(Event::Marker(Marker::Skipped(skipped))) {
                return Drain::Stop;
            }
        }
        let mut buf = vec![0u8; CHUNK];
        while self.offset < len {
            let want = usize::try_from(len - self.offset).map_or(CHUNK, |n| n.min(CHUNK));
            let n = match file.read(&mut buf[..want]) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    let ok = self.say_state(State::Error(e.to_string()), sink);
                    return if ok { Drain::Failed } else { Drain::Stop };
                }
            };
            self.offset += n as u64;
            let mut chunk = &buf[..n];
            if self.drop_partial {
                match chunk.iter().position(|b| *b == b'\n') {
                    Some(i) => {
                        chunk = &chunk[i + 1..];
                        self.drop_partial = false;
                    }
                    None => continue,
                }
            }
            if !chunk.is_empty() && !sink(Event::Data(chunk.to_vec())) {
                return Drain::Stop;
            }
        }
        // reading works again: a read error shown before is over
        if matches!(self.state, Some(State::Error(_))) && !self.say_state(State::Following, sink) {
            return Drain::Stop;
        }
        Drain::Ok
    }
}

enum Start {
    Going,
    Waiting,
    Done,
}

enum Drain {
    Ok,
    /// Could not read now; the next look tries again.
    Failed,
    /// The sink wants no more.
    Stop,
}

/// The running worker: events arrive on `rx`. Dropping it stops the thread
/// (it is never waited for).
pub struct Follower {
    pub rx: Receiver<Event>,
    /// Dropping this is the stop signal: the worker's waits end at once.
    _stop: Sender<()>,
    /// Disconnects when the worker has ended (tests wait on it).
    #[cfg_attr(not(test), allow(dead_code))]
    exit: Option<Receiver<()>>,
}

impl Follower {
    pub fn spawn(path: PathBuf) -> Follower {
        let (tx, rx) = mpsc::sync_channel(QUEUE);
        let (stop_tx, stop_rx) = mpsc::channel::<()>();
        let (exit_tx, exit_rx) = mpsc::channel::<()>();
        // a thread that cannot start drops the closure, so `exit` disconnects
        let _ = std::thread::Builder::new()
            .name("hdir-follow".into())
            .spawn(move || {
                let _exit = exit_tx;
                let mut src = FollowSource::new(path);
                loop {
                    if !src.poll_once(&mut |ev| send_or_stop(&tx, &stop_rx, ev)) {
                        break;
                    }
                    match stop_rx.recv_timeout(Duration::from_millis(POLL_MS)) {
                        Err(RecvTimeoutError::Timeout) => {}
                        _ => break,
                    }
                }
            });
        Follower {
            rx,
            _stop: stop_tx,
            exit: Some(exit_rx),
        }
    }

    /// No worker: only the receiving end, for tests that send the events.
    #[cfg(test)]
    pub fn detached(rx: Receiver<Event>) -> Follower {
        Follower {
            rx,
            _stop: mpsc::channel().0,
            exit: None,
        }
    }

    /// The end of the worker: `recv_timeout` on it gives `Disconnected` once
    /// the thread is gone (tests).
    #[cfg(test)]
    pub fn take_exit(&mut self) -> Option<Receiver<()>> {
        self.exit.take()
    }
}

/// Queue `ev`; a full queue makes the worker wait for the UI (a flooding log
/// cannot grow memory) until the stop signal comes. False: stop.
fn send_or_stop(tx: &SyncSender<Event>, stop: &Receiver<()>, mut ev: Event) -> bool {
    loop {
        match tx.try_send(ev) {
            Ok(()) => return true,
            Err(TrySendError::Disconnected(_)) => return false,
            Err(TrySendError::Full(back)) => {
                ev = back;
                match stop.recv_timeout(Duration::from_millis(10)) {
                    Err(RecvTimeoutError::Timeout) => {}
                    _ => return false,
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::io::Write;
    use std::path::Path;

    fn poll(src: &mut FollowSource) -> Vec<Event> {
        let mut out = Vec::new();
        src.poll_once(&mut |e| {
            out.push(e);
            true
        });
        out
    }

    /// The bytes of the Data events, the markers and states in order.
    fn flat(events: &[Event]) -> (String, Vec<Event>) {
        let mut data = Vec::new();
        let mut rest = Vec::new();
        for e in events {
            match e {
                Event::Data(d) => data.extend_from_slice(d),
                other => rest.push(other.clone()),
            }
        }
        (String::from_utf8_lossy(&data).into_owned(), rest)
    }

    fn append(p: &Path, s: &str) {
        let mut f = fs::OpenOptions::new().append(true).open(p).unwrap();
        f.write_all(s.as_bytes()).unwrap();
    }

    fn big(lines: usize) -> String {
        (0..lines).map(|i| format!("line {i:07}\n")).collect()
    }

    #[test]
    fn follow_src_a_small_file_is_read_from_its_start() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("한글 log's.txt");
        fs::write(&p, "one\ntwo\n").unwrap();
        let mut s = FollowSource::new(p);
        let (data, rest) = flat(&poll(&mut s));
        assert_eq!(data, "one\ntwo\n");
        assert_eq!(rest, [Event::State(State::Following)]);
    }

    #[test]
    fn follow_src_a_big_file_starts_256_kib_before_the_end_at_a_line_start() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("a.log");
        let text = big(60_000); // 12 bytes a line: 720000 bytes
        fs::write(&p, &text).unwrap();
        let mut s = FollowSource::new(p);
        let (data, _) = flat(&poll(&mut s));
        assert!(data.len() <= START_TAIL as usize);
        assert!(data.len() > START_TAIL as usize - 20, "{}", data.len());
        assert!(
            data.starts_with("line "),
            "the cut line is dropped: {:?}",
            &data[..20]
        );
        assert!(data.ends_with("line 0059999\n"));
    }

    #[test]
    fn follow_src_what_is_appended_comes_next_and_an_idle_look_says_nothing() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("a.log");
        fs::write(&p, "first\n").unwrap();
        let mut s = FollowSource::new(p.clone());
        poll(&mut s);
        assert!(poll(&mut s).is_empty(), "idle");
        append(&p, "second\npart");
        assert_eq!(flat(&poll(&mut s)), ("second\npart".into(), vec![]));
        append(&p, "ial\n");
        assert_eq!(flat(&poll(&mut s)).0, "ial\n");
        assert!(poll(&mut s).is_empty());
    }

    #[test]
    fn follow_src_a_shorter_file_is_a_truncation_and_is_read_from_the_start() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("a.log");
        fs::write(&p, "a long first line\nanother one\n").unwrap();
        let mut s = FollowSource::new(p.clone());
        poll(&mut s);
        fs::write(&p, "new\n").unwrap();
        let ev = poll(&mut s);
        assert_eq!(ev[0], Event::Marker(Marker::Truncated));
        assert_eq!(flat(&ev).0, "new\n");
        append(&p, "more\n");
        assert_eq!(flat(&poll(&mut s)), ("more\n".into(), vec![]));
    }

    #[test]
    fn follow_src_a_rotated_file_gives_its_rest_then_a_marker_then_the_new_file() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("a.log");
        fs::write(&p, "old 1\n").unwrap();
        let mut s = FollowSource::new(p.clone());
        poll(&mut s);
        append(&p, "old 2 written before the move\n");
        fs::rename(&p, t.path().join("a.log.1")).unwrap();
        fs::write(&p, "new 1\n").unwrap();
        let ev = poll(&mut s);
        let kinds: Vec<String> = ev
            .iter()
            .map(|e| match e {
                Event::Data(d) => String::from_utf8_lossy(d).into_owned(),
                Event::Marker(m) => format!("{m:?}"),
                Event::State(st) => format!("{st:?}"),
            })
            .collect();
        assert_eq!(
            kinds,
            ["old 2 written before the move\n", "Replaced", "new 1\n"],
            "{ev:?}"
        );
        append(&p, "new 2\n");
        assert_eq!(flat(&poll(&mut s)), ("new 2\n".into(), vec![]));
    }

    #[test]
    fn follow_src_a_deleted_file_is_waited_for_and_taken_up_when_it_returns() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("a.log");
        fs::write(&p, "old\n").unwrap();
        let mut s = FollowSource::new(p.clone());
        poll(&mut s);
        append(&p, "last words\n");
        fs::remove_file(&p).unwrap();
        let ev = poll(&mut s);
        assert_eq!(
            flat(&ev),
            ("last words\n".into(), vec![Event::State(State::Waiting)])
        );
        assert!(poll(&mut s).is_empty(), "still waiting, nothing new to say");
        // the name can be made again while we wait: nothing holds it
        fs::write(&p, "back\n").unwrap();
        let ev = poll(&mut s);
        assert_eq!(ev[0], Event::Marker(Marker::Replaced));
        assert_eq!(flat(&ev).0, "back\n");
        assert!(ev.contains(&Event::State(State::Following)));
    }

    #[test]
    fn follow_src_a_file_that_is_not_there_yet_is_waited_for() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("later.log");
        let mut s = FollowSource::new(p.clone());
        assert_eq!(poll(&mut s), [Event::State(State::Waiting)]);
        assert!(poll(&mut s).is_empty());
        fs::write(&p, "hello\n").unwrap();
        let (data, rest) = flat(&poll(&mut s));
        assert_eq!(data, "hello\n");
        assert!(rest.contains(&Event::State(State::Following)));
    }

    #[test]
    fn follow_src_the_followed_file_can_be_appended_renamed_and_deleted() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("held.log");
        fs::write(&p, "x\n").unwrap();
        let mut s = FollowSource::new(p.clone());
        poll(&mut s);
        // the source holds an open handle now; none of this may be refused
        append(&p, "y\n");
        let q = t.path().join("moved.log");
        fs::rename(&p, &q).unwrap();
        fs::remove_file(&q).unwrap();
        fs::write(&p, "again\n").unwrap();
        fs::remove_file(&p).unwrap();
        let _ = poll(&mut s);
    }

    #[test]
    fn follow_src_more_than_4_mib_waiting_skips_to_the_last_256_kib() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("a.log");
        fs::write(&p, "start\n").unwrap();
        let mut s = FollowSource::new(p.clone());
        poll(&mut s);
        let text = big(450_000); // 5.4 MB
        append(&p, &text);
        let ev = poll(&mut s);
        let Event::Marker(Marker::Skipped(n)) = &ev[0] else {
            panic!("{:?}", &ev[..1]);
        };
        let total = text.len() as u64;
        assert!(*n > total - START_TAIL - 20 && *n < total, "{n}");
        let (data, _) = flat(&ev);
        assert!(data.starts_with("line "), "the cut line is dropped");
        assert!(data.len() as u64 <= START_TAIL);
        assert!(data.ends_with("line 0449999\n"));
    }

    #[test]
    fn follow_src_a_folder_is_refused_without_a_stream_of_events() {
        let t = tempfile::tempdir().unwrap();
        let mut s = FollowSource::new(t.path().to_path_buf());
        let mut events = Vec::new();
        let keep = s.poll_once(&mut |e| {
            events.push(e);
            true
        });
        assert!(
            events
                .iter()
                .all(|e| matches!(e, Event::State(State::Refused(_) | State::Error(_)))),
            "{events:?}"
        );
        assert!(!events.is_empty());
        let _ = keep;
    }

    #[cfg(unix)]
    #[test]
    fn follow_src_a_fifo_is_refused_without_blocking() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("pipe");
        let c = std::ffi::CString::new(p.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        let mut s = FollowSource::new(p);
        let mut events = Vec::new();
        let keep = s.poll_once(&mut |e| {
            events.push(e);
            true
        });
        assert!(!keep, "nothing more can come");
        assert!(
            matches!(events.as_slice(), [Event::State(State::Refused(_))]),
            "{events:?}"
        );
    }

    #[test]
    fn follow_src_a_read_error_state_clears_when_reading_works_again() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("a.log");
        fs::write(&p, "x\n").unwrap();
        let mut s = FollowSource::new(p.clone());
        poll(&mut s);
        s.state = Some(State::Error("boom".into()));
        append(&p, "y\n");
        let ev = poll(&mut s);
        assert_eq!(
            flat(&ev),
            ("y\n".into(), vec![Event::State(State::Following)])
        );
        assert!(poll(&mut s).is_empty());
    }

    #[test]
    fn follow_src_a_sink_that_stops_ends_the_look() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("a.log");
        fs::write(&p, big(40_000)).unwrap(); // more than one chunk
        let mut s = FollowSource::new(p);
        let mut n = 0;
        s.poll_once(&mut |_| {
            n += 1;
            false
        });
        assert_eq!(n, 1);
    }

    // ---- the thread

    #[test]
    fn follow_src_the_worker_sends_what_the_file_holds_and_stops_when_dropped() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("a.log");
        fs::write(&p, "hello\n").unwrap();
        let f = Follower::spawn(p.clone());
        let mut got = String::new();
        while !got.contains("hello") {
            let ev =
                f.rx.recv_timeout(std::time::Duration::from_secs(30))
                    .unwrap();
            if let Event::Data(d) = ev {
                got.push_str(&String::from_utf8_lossy(&d));
            }
        }
        append(&p, "world\n");
        while !got.contains("world") {
            if let Event::Data(d) =
                f.rx.recv_timeout(std::time::Duration::from_secs(30))
                    .unwrap()
            {
                got.push_str(&String::from_utf8_lossy(&d));
            }
        }
        let mut f = f;
        let gone = f.take_exit().unwrap();
        drop(f);
        assert_eq!(
            gone.recv_timeout(std::time::Duration::from_secs(30)),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected),
            "the worker stopped"
        );
    }

    #[test]
    fn follow_src_a_full_queue_makes_the_worker_wait_and_a_drop_frees_it() {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let (stop_tx, stop_rx) = std::sync::mpsc::channel::<()>();
        assert!(send_or_stop(&tx, &stop_rx, Event::Data(vec![1])));
        drop(stop_tx);
        assert!(
            !send_or_stop(&tx, &stop_rx, Event::Data(vec![2])),
            "full and told to stop"
        );
        assert_eq!(rx.try_recv().unwrap(), Event::Data(vec![1]));
        assert!(rx.try_recv().is_err(), "the second was not queued");
    }
}
