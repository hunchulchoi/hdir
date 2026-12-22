//! The local source of the log follow pane: a worker thread that reads what
//! a file grows by and sends it to the UI. [`FollowSource::poll_once`] does
//! one look at the file (tests call it by hand, nothing sleeps); the thread
//! is a thin loop around it.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender, TrySendError};
use std::time::{Duration, Instant};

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
/// How many of the last bytes read are remembered to tell, at the next look,
/// whether the file was cut and grown again (see `FollowSource::anchor`).
const ANCHOR: usize = 256;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Marker {
    /// A follow that had ended was started again.
    Reopened,
    /// Another file (or the same name made again) was started from its start.
    Replaced,
    /// The file became shorter than what was read.
    Truncated,
    /// This many bytes were not shown (too much came at once).
    Skipped(u64),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    /// A remote follow started and has not answered yet.
    Connecting,
    Following,
    /// The file is gone; it is taken up when it returns.
    Waiting,
    /// A problem that may pass (permissions, a read error).
    Error(String),
    /// Not a file that can be followed; nothing more comes.
    Refused(String),
    /// The connection to the server went away (what ssh said about it, if
    /// anything); nothing more comes.
    Lost(Option<String>),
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

fn refused() -> Opened {
    Opened::Refused(
        crate::i18n::t(
            "일반 파일만 따라갈 수 있음 (폴더·FIFO·장치는 안 됨)",
            "Only regular files can be followed (not folders, FIFOs or devices)",
        )
        .into(),
    )
}

fn open(path: &std::path::Path) -> Opened {
    // the type first, so a FIFO or a device is never opened (and a folder is
    // refused on Windows too, where opening it only fails)
    match std::fs::metadata(path) {
        Ok(m) if !m.is_file() => return refused(),
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Opened::Missing,
        Err(e) => return Opened::Failed(e.to_string()),
    }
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
        return refused();
    }
    match crate::platform::handle_key(&file) {
        Ok(id) => Opened::File(file, id),
        Err(e) => Opened::Failed(e.to_string()),
    }
}

/// How the bytes of a file are to be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Enc {
    Utf8,
    Utf16Le,
    Utf16Be,
}

/// The start of a file: its encoding and the length of its BOM. Reads from
/// the current position (the start) and leaves the position anywhere.
fn sniff(file: &mut File) -> (Enc, u64) {
    let mut b = [0u8; 3];
    let mut n = 0;
    while n < b.len() {
        match file.read(&mut b[n..]) {
            Ok(0) | Err(_) => break,
            Ok(k) => n += k,
        }
    }
    match &b[..n] {
        [0xff, 0xfe, ..] => (Enc::Utf16Le, 2),
        [0xfe, 0xff, ..] => (Enc::Utf16Be, 2),
        [0xef, 0xbb, 0xbf] => (Enc::Utf8, 3),
        _ => (Enc::Utf8, 0),
    }
}

/// Turns the bytes read into UTF-8; UTF-16 is decoded across reads (an odd
/// byte or half a surrogate pair waits for the next one). UTF-8 passes
/// through: the core copes with a split character.
#[derive(Debug)]
struct Decode {
    enc: Enc,
    carry: Vec<u8>,
}

impl Decode {
    fn new(enc: Enc) -> Self {
        Self {
            enc,
            carry: Vec::new(),
        }
    }

    fn push(&mut self, bytes: &[u8]) -> Vec<u8> {
        if self.enc == Enc::Utf8 {
            return bytes.to_vec();
        }
        self.carry.extend_from_slice(bytes);
        let le = self.enc == Enc::Utf16Le;
        let mut end = self.carry.len() & !1;
        let unit = |c: &[u8]| {
            if le {
                u16::from_le_bytes([c[0], c[1]])
            } else {
                u16::from_be_bytes([c[0], c[1]])
            }
        };
        // a high surrogate at the end waits for its partner
        if end >= 2 && (0xD800..0xDC00).contains(&unit(&self.carry[end - 2..end])) {
            end -= 2;
        }
        let units: Vec<u16> = self.carry[..end]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| unit(c))
            .collect();
        let text: String = char::decode_utf16(units)
            .map(|r| r.unwrap_or('\u{fffd}'))
            .collect();
        self.carry.drain(..end);
        text.into_bytes()
    }
}

/// How much of a line that was cut at the start is shown.
const LINE_TAIL: usize = 4096;

pub struct FollowSource {
    path: PathBuf,
    file: Option<File>,
    /// Which file `file` is (or was, when it was let go after an error).
    id: (u64, u64),
    /// Bytes of `file` taken so far (also where its cursor stands).
    offset: u64,
    /// The last (up to [`ANCHOR`]) bytes read, which end at `offset`. An
    /// append-only file never changes them; when they differ at the next look
    /// the file was cut and grown again (copytruncate), or the name was made
    /// again with the same inode, even though it is not shorter.
    anchor: Vec<u8>,
    /// The path could not be checked (an error shown for that).
    path_err: bool,
    /// The next bytes start inside a line: drop up to the first newline.
    drop_partial: bool,
    dec: Decode,
    /// The handle was let go after an error: the same file, as long as it
    /// has not got shorter, goes on from `offset` with no marker.
    resume: bool,
    /// A file was followed before: the next one is "replaced".
    followed: bool,
    /// The last state sent.
    state: Option<State>,
    /// Tests: the next look at the held file fails.
    #[cfg(test)]
    fault: bool,
    /// Tests: the next look at the last bytes read fails.
    #[cfg(test)]
    anchor_fault: bool,
}

/// Where the path leads now, compared with the file held.
enum Path {
    Same,
    /// Another file.
    Moved,
    Gone,
    /// Windows: a file deleted while open answers "access denied".
    Denied,
    /// The check itself failed (what the system said).
    Unknown(String),
}

impl FollowSource {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            file: None,
            id: (0, 0),
            offset: 0,
            anchor: Vec::new(),
            path_err: false,
            drop_partial: false,
            dec: Decode::new(Enc::Utf8),
            resume: false,
            followed: false,
            state: None,
            #[cfg(test)]
            fault: false,
            #[cfg(test)]
            anchor_fault: false,
        }
    }

    fn say_state(&mut self, state: State, sink: &mut dyn FnMut(Event) -> bool) -> bool {
        if self.state.as_ref() == Some(&state) {
            return true;
        }
        self.state = Some(state.clone());
        sink(Event::State(state))
    }

    /// Let go of the handle but remember where it was.
    fn release(&mut self) {
        self.resume = self.file.take().is_some();
    }

    fn where_is_path(&self) -> Path {
        match crate::permdel::file_id(&self.path, true) {
            Ok(id) if (id.0, id.1) == self.id => Path::Same,
            Ok(_) => Path::Moved,
            Err(e) => match e.kind() {
                io::ErrorKind::NotFound => Path::Gone,
                io::ErrorKind::PermissionDenied => Path::Denied,
                _ => Path::Unknown(e.to_string()),
            },
        }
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
                Drain::Failed => {
                    // a handle that cannot be read is not kept: it may hold
                    // the name of a deleted file
                    self.release();
                    return true;
                }
                Drain::Ok => {}
            }
            let there = self.where_is_path();
            match &there {
                Path::Same => {
                    // the check works again: its error is over
                    if std::mem::take(&mut self.path_err)
                        && matches!(self.state, Some(State::Error(_)))
                    {
                        return self.say_state(State::Following, sink);
                    }
                    return true;
                }
                Path::Unknown(e) => {
                    // keep the handle and say so: nothing else tells the user
                    self.path_err = true;
                    return self.say_state(State::Error(e.clone()), sink);
                }
                _ => {}
            }
            // what the old file got before it was moved, then let go of it:
            // a handle kept on a deleted file may hold its name on Windows
            if matches!(self.drain(sink), Drain::Stop) {
                return false;
            }
            match there {
                Path::Moved => self.file = None,
                Path::Denied => self.release(),
                _ => self.file = None,
            }
            if matches!(there, Path::Moved) {
                continue;
            }
            return self.say_state(State::Waiting, sink);
        }
        true
    }

    fn start(&mut self, sink: &mut dyn FnMut(Event) -> bool) -> Start {
        let (mut file, id) = match open(&self.path) {
            Opened::File(f, id) => (f, id),
            Opened::Missing => {
                self.resume = false;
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
        // the same inode that is not shorter may still be new content
        let resumed = std::mem::take(&mut self.resume)
            && id == self.id
            && len >= self.offset
            // a check that cannot read says nothing: go on, and the read
            // that follows reports the error (showing it all again would not)
            && self.anchor_holds(&mut file).unwrap_or(true);
        let to = if resumed {
            self.offset
        } else {
            self.anchor.clear();
            let (enc, bom) = sniff(&mut file);
            self.dec = Decode::new(enc);
            if self.followed {
                self.begin(bom);
                if !sink(Event::Marker(Marker::Replaced)) {
                    return Start::Done;
                }
            } else {
                // a new follow starts near the end, at an even offset
                let tail = len.saturating_sub(START_TAIL) & !1;
                if tail > bom {
                    self.offset = tail;
                    self.drop_partial = true;
                } else {
                    self.begin(bom);
                }
            }
            self.offset
        };
        if file.seek(SeekFrom::Start(to)).is_err() {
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

    /// From the start of a file, after its `bom` bytes.
    fn begin(&mut self, bom: u64) {
        self.offset = bom;
        self.anchor.clear();
        self.drop_partial = false;
    }

    /// Whether the bytes of `anchor` are still where they were read. Leaves
    /// the cursor at `offset`. A file that ends too soon does not hold them.
    fn anchor_holds(&mut self, file: &mut File) -> io::Result<bool> {
        if self.anchor.is_empty() {
            return Ok(true);
        }
        #[cfg(test)]
        if std::mem::take(&mut self.anchor_fault) {
            return Err(io::Error::other("injected"));
        }
        let from = self.offset.saturating_sub(self.anchor.len() as u64);
        file.seek(SeekFrom::Start(from))?;
        let mut now = vec![0u8; self.anchor.len()];
        let same = match file.read_exact(&mut now) {
            Ok(()) => now == self.anchor,
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => false,
            Err(e) => return Err(e),
        };
        file.seek(SeekFrom::Start(self.offset))?;
        Ok(same)
    }

    fn drain(&mut self, sink: &mut dyn FnMut(Event) -> bool) -> Drain {
        let Some(mut file) = self.file.take() else {
            return Drain::Ok;
        };
        let r = self.drain_file(&mut file, sink);
        self.file = Some(file);
        r
    }

    /// Read what `file` has beyond `offset`, as it was when this began.
    fn drain_file(&mut self, file: &mut File, sink: &mut dyn FnMut(Event) -> bool) -> Drain {
        #[cfg(test)]
        let meta = if std::mem::take(&mut self.fault) {
            Err(io::Error::other("injected"))
        } else {
            file.metadata()
        };
        #[cfg(not(test))]
        let meta = file.metadata();
        let len = match meta {
            Ok(m) => m.len(),
            Err(e) => {
                let ok = self.say_state(State::Error(e.to_string()), sink);
                return if ok { Drain::Failed } else { Drain::Stop };
            }
        };
        // shorter than what was read, or what was read last has changed
        let cut = if len < self.offset {
            true
        } else {
            match self.anchor_holds(file) {
                Ok(same) => !same,
                Err(e) => {
                    let ok = self.say_state(State::Error(e.to_string()), sink);
                    return if ok { Drain::Failed } else { Drain::Stop };
                }
            }
        };
        if cut {
            // truncated, start again
            if file.seek(SeekFrom::Start(0)).is_err() {
                return Drain::Failed;
            }
            let (enc, bom) = sniff(file);
            self.dec = Decode::new(enc);
            self.begin(bom);
            if file.seek(SeekFrom::Start(self.offset)).is_err() {
                return Drain::Failed;
            }
            if !sink(Event::Marker(Marker::Truncated)) {
                return Drain::Stop;
            }
        }
        if self.offset == 0 && len > 0 {
            // nothing taken yet: the file may have been empty until now
            let (enc, bom) = sniff(file);
            self.dec = Decode::new(enc);
            self.begin(bom);
            if file.seek(SeekFrom::Start(bom)).is_err() {
                return Drain::Failed;
            }
        }
        // a BOM may have been written after `len` was asked for: then the
        // offset is already past it, and there is nothing to read yet
        if len.saturating_sub(self.offset) > SKIP_OVER {
            let to = (len - START_TAIL) & !1;
            if file.seek(SeekFrom::Start(to)).is_err() {
                return Drain::Failed;
            }
            let skipped = to - self.offset;
            self.offset = to;
            self.drop_partial = true;
            self.dec.carry.clear();
            self.anchor.clear();
            if !sink(Event::Marker(Marker::Skipped(skipped))) {
                return Drain::Stop;
            }
        }
        let mut buf = vec![0u8; CHUNK];
        // while a cut line's start is dropped: the end of it so far
        let mut tail: Vec<u8> = Vec::new();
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
            self.anchor.extend_from_slice(&buf[..n]);
            if self.anchor.len() > ANCHOR {
                self.anchor.drain(..self.anchor.len() - ANCHOR);
            }
            let decoded = self.dec.push(&buf[..n]);
            let mut chunk = decoded.as_slice();
            if self.drop_partial {
                match chunk.iter().position(|b| *b == b'\n') {
                    Some(i) => {
                        chunk = &chunk[i + 1..];
                        self.drop_partial = false;
                        tail.clear();
                    }
                    None => {
                        tail.extend_from_slice(chunk);
                        if tail.len() > 2 * LINE_TAIL {
                            tail.drain(..tail.len() - LINE_TAIL);
                        }
                        continue;
                    }
                }
            }
            if !chunk.is_empty() && !sink(Event::Data(chunk.to_vec())) {
                return Drain::Stop;
            }
        }
        if self.drop_partial && !tail.is_empty() {
            // no newline up to the end: show the end of that line, cut on a
            // character boundary and marked as cut, and go on from there
            let from = tail.len().saturating_sub(LINE_TAIL);
            let from = (from..tail.len())
                .find(|i| (tail[*i] & 0xC0) != 0x80)
                .unwrap_or(tail.len());
            let mut shown = "…".as_bytes().to_vec();
            shown.extend_from_slice(&tail[from..]);
            self.drop_partial = false;
            if !sink(Event::Data(shown)) {
                return Drain::Stop;
            }
        }
        // reading works again: a read error shown before is over
        if !self.path_err
            && matches!(self.state, Some(State::Error(_)))
            && !self.say_state(State::Following, sink)
        {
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

/// A stopped local follow whose thread still runs after this long is stuck
/// (a hung mount); a thread just told to stop needs a moment to wind down.
pub const STUCK_AFTER: Duration = Duration::from_secs(2);
/// This many stuck local workers: no new local follow starts.
pub const MAX_STUCK: usize = 2;

/// The local workers that were stopped, kept while their threads run.
#[derive(Default)]
pub struct Gate {
    stopped: std::sync::Mutex<Vec<(std::sync::Weak<()>, Instant)>>,
}

impl Gate {
    pub fn message() -> (&'static str, &'static str) {
        (
            "이전 로그 따라가기가 멈춰 있음 (응답 없는 파일?)",
            "Earlier log follows are stuck (a file that does not answer?)",
        )
    }

    pub fn refuses(&self, now: Instant) -> bool {
        self.stuck(now) >= MAX_STUCK
    }

    fn note_stopped(&self, w: std::sync::Weak<()>, at: Instant) {
        if w.strong_count() == 0 {
            return;
        }
        let mut l = self.stopped.lock().unwrap_or_else(|e| e.into_inner());
        l.retain(|(w, _)| w.strong_count() > 0);
        l.push((w, at));
    }

    /// Stopped workers still alive [`STUCK_AFTER`] after the stop.
    pub fn stuck(&self, now: Instant) -> usize {
        let mut l = self.stopped.lock().unwrap_or_else(|e| e.into_inner());
        l.retain(|(w, _)| w.strong_count() > 0);
        l.iter()
            .filter(|(_, at)| now.saturating_duration_since(*at) >= STUCK_AFTER)
            .count()
    }
}

/// The gate of this process.
fn global_gate() -> &'static Arc<Gate> {
    static G: std::sync::OnceLock<Arc<Gate>> = std::sync::OnceLock::new();
    G.get_or_init(|| Arc::new(Gate::default()))
}

/// A new local follow may not start: say why.
pub fn local_blocked() -> Option<&'static str> {
    if global_gate().refuses(Instant::now()) {
        let (ko, en) = Gate::message();
        Some(crate::i18n::t(ko, en))
    } else {
        None
    }
}

/// The running worker: events arrive on `rx`. Dropping it stops the thread
/// (it is never waited for).
pub struct Follower {
    pub rx: Receiver<Event>,
    /// A remote follow: dropping the follower stops its child at once.
    kill: Option<Arc<Kill>>,
    /// Dropping this is the stop signal: the worker's waits end at once.
    _stop: Sender<()>,
    /// Disconnects when the worker has ended (tests wait on it).
    #[cfg_attr(not(test), allow(dead_code))]
    exit: Option<Receiver<()>>,
    /// A local worker: alive while its thread runs, and the gate told when
    /// it was stopped.
    local: Option<(std::sync::Weak<()>, Arc<Gate>)>,
}

impl Follower {
    pub fn spawn(path: PathBuf) -> Follower {
        Self::spawn_in(global_gate(), path, || {})
    }

    /// `before` runs on the worker first (tests block it there).
    pub fn spawn_in(
        gate: &Arc<Gate>,
        path: PathBuf,
        before: impl FnOnce() + Send + 'static,
    ) -> Follower {
        // the worker holds the token; it is released however the thread ends
        // (done, panic, or a thread that never started)
        let token = Arc::new(());
        let alive = Arc::downgrade(&token);
        let (tx, rx) = mpsc::sync_channel(QUEUE);
        let (stop_tx, stop_rx) = mpsc::channel::<()>();
        let (exit_tx, exit_rx) = mpsc::channel::<()>();
        let failed = tx.clone();
        // a thread that cannot start drops the closure, so `exit` disconnects
        let started = std::thread::Builder::new()
            .name("hdir-follow".into())
            .spawn(move || {
                let _exit = exit_tx;
                let _token = token;
                before();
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
        if let Err(e) = started {
            // the queue is empty: this one always fits
            let _ = failed.try_send(Event::State(State::Refused(e.to_string())));
        }
        Follower {
            rx,
            kill: None,
            _stop: stop_tx,
            exit: Some(exit_rx),
            local: Some((alive, Arc::clone(gate))),
        }
    }

    /// A follower whose worker is run by the caller (the remote one).
    pub fn with_worker(rx: Receiver<Event>, kill: Arc<Kill>, exit: Receiver<()>) -> Follower {
        Follower {
            rx,
            kill: Some(kill),
            _stop: mpsc::channel().0,
            exit: Some(exit),
            local: None,
        }
    }

    /// No worker: only the receiving end, for tests that send the events.
    #[cfg(test)]
    pub fn detached(rx: Receiver<Event>) -> Follower {
        Follower {
            rx,
            kill: None,
            _stop: mpsc::channel().0,
            exit: None,
            local: None,
        }
    }

    /// The kill switch of a remote follow (tests).
    #[cfg(test)]
    pub fn kill_handle(&self) -> Arc<Kill> {
        Arc::clone(self.kill.as_ref().unwrap())
    }

    /// The end of the worker: `recv_timeout` on it gives `Disconnected` once
    /// the thread is gone (tests).
    #[cfg(test)]
    pub fn take_exit(&mut self) -> Option<Receiver<()>> {
        self.exit.take()
    }
}

impl Drop for Follower {
    /// Kill only: the worker reaps the child, the UI thread never waits.
    fn drop(&mut self) {
        if let Some(k) = &self.kill {
            k.close();
        }
        if let Some((alive, gate)) = self.local.take() {
            gate.note_stopped(alive, Instant::now());
        }
    }
}

/// Stops the child of a remote follow from any thread: shared by the
/// follower (which closes it as it is dropped) and the worker (which
/// registers the child once it has started, or finds it already closed).
#[derive(Default)]
pub struct Kill {
    state: std::sync::Mutex<KillState>,
}

#[derive(Default)]
struct KillState {
    closed: bool,
    handle: Option<Arc<dyn crate::session::StreamHandle>>,
}

impl Kill {
    /// Closed: kill the child if there is one, and let no later one run.
    pub fn close(&self) {
        let handle = {
            let Ok(mut st) = self.state.lock() else {
                return;
            };
            st.closed = true;
            st.handle.clone()
        };
        if let Some(h) = handle {
            h.kill();
        }
    }

    pub fn is_closed(&self) -> bool {
        self.state.lock().is_ok_and(|s| s.closed)
    }

    /// The child has started. False: closed meanwhile, the caller must kill
    /// it itself.
    pub fn register(&self, handle: Arc<dyn crate::session::StreamHandle>) -> bool {
        let Ok(mut st) = self.state.lock() else {
            return false;
        };
        if st.closed {
            return false;
        }
        st.handle = Some(handle);
        true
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
    fn follow_src_a_folder_is_refused_and_polling_ends() {
        let t = tempfile::tempdir().unwrap();
        let mut s = FollowSource::new(t.path().to_path_buf());
        let mut events = Vec::new();
        let keep = s.poll_once(&mut |e| {
            events.push(e);
            true
        });
        assert!(
            matches!(events.as_slice(), [Event::State(State::Refused(_))]),
            "{events:?}"
        );
        assert!(!keep, "nothing more can come");
    }

    #[cfg(unix)]
    #[test]
    fn follow_src_a_fifo_is_refused_without_blocking() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("pipe");
        let c = std::ffi::CString::new(p.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        // a FIFO opened for reading would block for good: the look runs in a
        // thread so that a regression fails here instead of hanging the suite
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut s = FollowSource::new(p);
            let mut events = Vec::new();
            let keep = s.poll_once(&mut |e| {
                events.push(e);
                true
            });
            let _ = tx.send((keep, events));
        });
        let (keep, events) = rx
            .recv_timeout(Duration::from_secs(30))
            .expect("the look at a FIFO must not block");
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

    // ---- the cap on stuck workers

    fn blocked_worker(gate: &Arc<Gate>) -> (Follower, std::sync::mpsc::Sender<()>, Receiver<()>) {
        let (open_tx, open_rx) = mpsc::channel::<()>();
        let mut f = Follower::spawn_in(gate, PathBuf::from("/none"), move || {
            let _ = open_rx.recv();
        });
        let exit = f.take_exit().unwrap();
        (f, open_tx, exit)
    }

    fn wait_gone(exit: &Receiver<()>) {
        assert_eq!(
            exit.recv_timeout(Duration::from_secs(30)),
            Err(RecvTimeoutError::Disconnected)
        );
    }

    #[test]
    fn follow_src_quick_cycles_on_a_healthy_disk_are_never_refused() {
        let gate = Arc::new(Gate::default());
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("a.log");
        fs::write(&p, "x\n").unwrap();
        for _ in 0..10 {
            let mut f = Follower::spawn_in(&gate, p.clone(), || {});
            let exit = f.take_exit().unwrap();
            drop(f);
            wait_gone(&exit);
            assert_eq!(gate.stuck(Instant::now() + STUCK_AFTER * 2), 0);
        }
    }

    #[test]
    fn follow_src_workers_blocked_past_the_grace_count_as_stuck() {
        let gate = Arc::new(Gate::default());
        let (a, a_open, a_exit) = blocked_worker(&gate);
        let (b, b_open, b_exit) = blocked_worker(&gate);
        let (c, c_open, c_exit) = blocked_worker(&gate);
        let now = Instant::now();
        // still running: not stopped yet, so not counted
        assert_eq!(gate.stuck(now + STUCK_AFTER * 2), 0);
        drop((a, b));
        assert_eq!(gate.stuck(now), 0, "inside the grace");
        let later = now + STUCK_AFTER + Duration::from_millis(500);
        assert_eq!(gate.stuck(later), 2);
        assert!(gate.refuses(later), "the cap is reached");
        assert_eq!(MAX_STUCK, 2);
        // one wakes up and exits: room again
        drop(a_open);
        wait_gone(&a_exit);
        assert_eq!(gate.stuck(later), 1);
        assert!(!gate.refuses(later));
        drop(b_open);
        wait_gone(&b_exit);
        assert_eq!(gate.stuck(later), 0);
        drop(c);
        drop(c_open);
        wait_gone(&c_exit);
    }

    #[test]
    fn follow_src_a_panicking_worker_releases_its_token() {
        let gate = Arc::new(Gate::default());
        let mut f = Follower::spawn_in(&gate, PathBuf::from("/none"), || panic!("boom"));
        let exit = f.take_exit().unwrap();
        wait_gone(&exit);
        drop(f);
        assert_eq!(gate.stuck(Instant::now() + STUCK_AFTER * 2), 0);
    }

    #[test]
    fn follow_src_the_refusal_is_said_in_both_languages() {
        let (ko, en) = Gate::message();
        assert!(ko.contains("로그 따라가기"));
        assert!(en.contains("follow"));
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

    // ---- review fixes

    fn utf16(s: &str, be: bool, bom: bool) -> Vec<u8> {
        let mut out = Vec::new();
        if bom {
            out.extend(if be { [0xfe, 0xff] } else { [0xff, 0xfe] });
        }
        for u in s.encode_utf16() {
            out.extend(if be { u.to_be_bytes() } else { u.to_le_bytes() });
        }
        out
    }

    fn append_bytes(p: &Path, b: &[u8]) {
        let mut f = fs::OpenOptions::new().append(true).open(p).unwrap();
        f.write_all(b).unwrap();
    }

    #[test]
    fn follow_src_a_failed_read_lets_go_of_the_handle_and_resumes_without_a_marker() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("a.log");
        fs::write(&p, "a\n").unwrap();
        let mut s = FollowSource::new(p.clone());
        poll(&mut s);
        s.fault = true;
        append(&p, "b\n");
        let ev = poll(&mut s);
        assert!(matches!(ev[..], [Event::State(State::Error(_))]), "{ev:?}");
        assert!(s.file.is_none(), "the handle is let go");
        let ev = poll(&mut s);
        assert_eq!(
            flat(&ev),
            ("b\n".into(), vec![Event::State(State::Following)])
        );
        assert!(poll(&mut s).is_empty());
    }

    #[test]
    fn follow_src_a_failed_look_at_the_last_bytes_resumes_without_replaying() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("a.log");
        fs::write(&p, "a\n").unwrap();
        let mut s = FollowSource::new(p.clone());
        poll(&mut s);
        s.fault = true;
        append(&p, "b\n");
        let ev = poll(&mut s);
        assert!(matches!(ev[..], [Event::State(State::Error(_))]), "{ev:?}");
        // the same file again, but the check of what was read cannot read
        s.anchor_fault = true;
        let ev = poll(&mut s);
        assert_eq!(
            flat(&ev),
            ("b\n".into(), vec![Event::State(State::Following)]),
            "an unknown answer is no reason to show the file again"
        );
    }

    #[test]
    fn follow_src_after_a_failed_read_another_file_or_a_shorter_one_is_replaced() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("a.log");
        fs::write(&p, "one\ntwo\n").unwrap();
        let mut s = FollowSource::new(p.clone());
        poll(&mut s);
        s.fault = true;
        poll(&mut s);
        fs::rename(&p, t.path().join("a.log.1")).unwrap();
        fs::write(&p, "new file that is longer than before\n").unwrap();
        let ev = poll(&mut s);
        assert!(ev.contains(&Event::Marker(Marker::Replaced)), "{ev:?}");
        assert_eq!(flat(&ev).0, "new file that is longer than before\n");
        // the same file, cut shorter while it was let go
        s.fault = true;
        poll(&mut s);
        fs::write(&p, "x\n").unwrap();
        let ev = poll(&mut s);
        assert!(ev.contains(&Event::Marker(Marker::Replaced)), "{ev:?}");
        assert_eq!(flat(&ev).0, "x\n");
    }

    #[cfg(windows)]
    #[test]
    fn follow_src_a_delete_pending_file_is_let_go_so_the_name_can_be_made_again() {
        use std::os::windows::fs::OpenOptionsExt;
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("a.log");
        fs::write(&p, "old\n").unwrap();
        let mut s = FollowSource::new(p.clone());
        poll(&mut s);
        // delete it the classic way: it stays, delete pending, while we hold it
        drop(
            fs::OpenOptions::new()
                .access_mode(0x0001_0000) // DELETE
                .share_mode(7)
                .custom_flags(0x0400_0000) // FILE_FLAG_DELETE_ON_CLOSE
                .open(&p)
                .unwrap(),
        );
        assert!(fs::write(&p, "too early\n").is_err(), "the name is held");
        let ev = poll(&mut s);
        assert!(ev.contains(&Event::State(State::Waiting)), "{ev:?}");
        assert!(s.file.is_none(), "our handle is let go");
        fs::write(&p, "new\n").expect("the name can be made again");
        let ev = poll(&mut s);
        assert!(ev.contains(&Event::Marker(Marker::Replaced)), "{ev:?}");
        assert_eq!(flat(&ev).0, "new\n");
    }

    #[test]
    fn follow_src_utf16_with_a_bom_is_sent_as_utf8_and_the_bom_is_dropped() {
        for be in [false, true] {
            let t = tempfile::tempdir().unwrap();
            let p = t.path().join("a.log");
            fs::write(&p, utf16("한글 줄\r\nline 😀\n", be, true)).unwrap();
            let mut s = FollowSource::new(p);
            assert_eq!(flat(&poll(&mut s)).0, "한글 줄\r\nline 😀\n", "be={be}");
        }
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("a.log");
        fs::write(&p, b"\xef\xbb\xbfplain\n").unwrap();
        let mut s = FollowSource::new(p);
        assert_eq!(flat(&poll(&mut s)).0, "plain\n");
    }

    #[test]
    fn follow_src_a_file_that_was_empty_gets_its_encoding_from_what_comes_first() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("a.log");
        fs::write(&p, b"").unwrap();
        let mut s = FollowSource::new(p.clone());
        poll(&mut s);
        append_bytes(&p, &utf16("한글\n", false, true));
        assert_eq!(flat(&poll(&mut s)).0, "한글\n");
        // emptied, then written again in another encoding
        fs::write(&p, b"").unwrap();
        poll(&mut s);
        append_bytes(&p, b"plain\n");
        assert_eq!(flat(&poll(&mut s)).0, "plain\n");
    }

    #[test]
    fn follow_src_utf16_split_at_odd_bytes_and_inside_a_surrogate_pair_is_put_together() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("a.log");
        fs::write(&p, utf16("", false, true)).unwrap();
        let mut s = FollowSource::new(p.clone());
        poll(&mut s);
        let bytes = utf16("a😀한\n", false, false);
        let mut got = String::new();
        for b in &bytes {
            append_bytes(&p, &[*b]);
            got.push_str(&flat(&poll(&mut s)).0);
        }
        assert_eq!(got, "a😀한\n");
    }

    #[test]
    fn follow_src_a_big_utf16_file_starts_aligned_at_a_line_start() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("a.log");
        fs::write(&p, utf16(&big(60_000), false, true)).unwrap();
        let mut s = FollowSource::new(p);
        let (data, _) = flat(&poll(&mut s));
        assert!(data.starts_with("line "), "{:?}", &data[..20]);
        assert!(data.ends_with("line 0059999\n"));
        assert!(!data.contains('\u{fffd}'));
    }

    #[test]
    fn follow_src_a_cut_start_without_a_newline_shows_the_end_of_that_line() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("a.log");
        // one line of 400 KiB, no newline: the tail start finds none
        let line = "한".repeat(140_000);
        fs::write(&p, &line).unwrap();
        let mut s = FollowSource::new(p.clone());
        let (data, _) = flat(&poll(&mut s));
        assert!(data.starts_with('…'), "cut visibly at the front");
        assert!(data.len() <= 4096 + 3, "{}", data.len());
        assert!(data.len() > 4000);
        assert!(data.chars().skip(1).all(|c| c == '한'), "a char boundary");
        // and it carries on normally
        append(&p, "end\nnext\n");
        assert_eq!(flat(&poll(&mut s)).0, "end\nnext\n");
    }

    #[test]
    fn follow_src_a_skip_without_a_newline_also_shows_the_line_end() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("a.log");
        fs::write(&p, "start\n").unwrap();
        let mut s = FollowSource::new(p.clone());
        poll(&mut s);
        append(&p, &"x".repeat(5 * 1024 * 1024));
        let ev = poll(&mut s);
        assert!(matches!(ev[0], Event::Marker(Marker::Skipped(_))));
        let (data, _) = flat(&ev);
        assert!(
            data.starts_with('…') && data.len() <= 4096 + 3,
            "{}",
            data.len()
        );
    }

    #[test]
    fn follow_src_a_copytruncate_that_grows_past_the_old_size_is_a_truncation() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("a.log");
        fs::write(&p, "2024-01-01 first line\n2024-01-01 second line\n").unwrap();
        let mut s = FollowSource::new(p.clone());
        poll(&mut s);
        // same file (same inode), cut and grown past the old size in one look
        let fresh = "2025-12-31 brand new first line\n2025-12-31 brand new second line\n";
        fs::write(&p, fresh).unwrap();
        let ev = poll(&mut s);
        assert_eq!(ev[0], Event::Marker(Marker::Truncated), "{ev:?}");
        assert_eq!(flat(&ev).0, fresh);
        append(&p, "more\n");
        assert_eq!(flat(&poll(&mut s)), ("more\n".into(), vec![]));
    }

    #[test]
    fn follow_src_a_copytruncate_check_also_holds_for_a_file_started_mid_way() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("a.log");
        fs::write(&p, big(60_000)).unwrap();
        let mut s = FollowSource::new(p.clone());
        poll(&mut s);
        let fresh: String = (0..80_000).map(|i| format!("NEW  {i:07}\n")).collect();
        fs::write(&p, &fresh).unwrap();
        let ev = poll(&mut s);
        assert!(
            ev.contains(&Event::Marker(Marker::Truncated)),
            "{:?}",
            &ev[..2]
        );
        assert!(flat(&ev).0.starts_with("NEW  0000000\n"));
    }

    #[test]
    fn follow_src_an_append_only_file_never_looks_truncated() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("a.log");
        fs::write(&p, "x\n").unwrap();
        let mut s = FollowSource::new(p.clone());
        poll(&mut s);
        for i in 0..5 {
            append(&p, &format!("line {i}\n"));
            let ev = poll(&mut s);
            assert_eq!(flat(&ev), (format!("line {i}\n"), vec![]));
        }
    }

    #[test]
    fn follow_src_after_a_failed_read_the_same_inode_made_again_and_longer_is_replaced() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("a.log");
        fs::write(&p, "one\ntwo\n").unwrap();
        let mut s = FollowSource::new(p.clone());
        poll(&mut s);
        s.fault = true;
        poll(&mut s);
        // the inode is kept, the content is new and longer than before
        let fresh = "zzz\nyyy\nxxx\n";
        fs::write(&p, fresh).unwrap();
        let ev = poll(&mut s);
        assert!(ev.contains(&Event::Marker(Marker::Replaced)), "{ev:?}");
        assert_eq!(flat(&ev).0, fresh);
    }

    #[cfg(unix)]
    #[test]
    fn follow_src_a_path_that_cannot_be_checked_is_shown_as_an_error_and_clears() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("a.log");
        fs::write(&p, "x\n").unwrap();
        let mut s = FollowSource::new(p.clone());
        poll(&mut s);
        // the name now loops on itself: stat fails with something unknown
        fs::rename(&p, t.path().join("a.log.1")).unwrap();
        std::os::unix::fs::symlink(&p, &p).unwrap();
        let ev = poll(&mut s);
        assert!(matches!(ev[..], [Event::State(State::Error(_))]), "{ev:?}");
        assert!(poll(&mut s).is_empty(), "said once");
        fs::remove_file(&p).unwrap();
        fs::rename(t.path().join("a.log.1"), &p).unwrap();
        let ev = poll(&mut s);
        assert_eq!(ev, [Event::State(State::Following)], "{ev:?}");
    }

    #[test]
    fn follow_src_a_character_split_at_the_64_kib_chunk_boundary_is_put_together() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("a.log");
        // "한" (3 bytes) starts one byte before the end of the first chunk
        let text = format!("{}한글\n", "a".repeat(CHUNK - 1));
        fs::write(&p, &text).unwrap();
        let mut s = FollowSource::new(p);
        let ev = poll(&mut s);
        let datas: Vec<&Vec<u8>> = ev
            .iter()
            .filter_map(|e| {
                if let Event::Data(d) = e {
                    Some(d)
                } else {
                    None
                }
            })
            .collect();
        assert!(datas.len() >= 2, "the file is read in two chunks");
        assert_eq!(datas[0].len(), CHUNK, "the first chunk ends inside 한");
        let all: Vec<u8> = datas.iter().flat_map(|d| d.iter().copied()).collect();
        assert_eq!(String::from_utf8(all).unwrap(), text);
    }
}
