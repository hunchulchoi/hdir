//! An SFTP version 3 client over the pipes of a child process (`ssh -s …
//! sftp`), for servers without `sh` (docs/sftp.md). The wire format is in
//! [`proto`].
//!
//! One thread reads and hands each answer to its request by id, so many
//! requests may be in flight and [`Sftp`] may be used from several threads.
//!
//! How writing is bounded: no caller ever writes to the pipe. A request goes
//! into a queue of at most 4 MiB that one writing thread empties; a
//! server that stops reading blocks that thread alone. A caller waits for
//! room in the queue no longer than the request limit (then
//! [`SftpError::TimedOut`]) or until it is cancelled, and [`Sftp::stop`] ends
//! the child, which frees the writing thread.
//!
//! None of this may run on the UI thread: calls wait for the server.

use std::collections::{HashMap, VecDeque};
use std::ffi::OsString;
use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::session::{KILL_FOR, cancelled_msg, kill_group, timeout_msg};

pub mod proto;
#[cfg(test)]
mod tests;

pub use proto::{Answer, Attrs, Entry, OpenFlags, Request, StatVfs};

/// Requests waiting to be written, in bytes (one more may always be added to
/// an empty queue).
const QUEUE_BYTES: usize = 4 * 1024 * 1024;
/// Read and write sizes without `limits@openssh.com`, and the most with it.
const DEFAULT_IO: usize = 32 * 1024;
const MAX_IO: usize = 255 * 1024;
/// How often a waiting request looks at its cancel flag.
const TICK: Duration = Duration::from_millis(20);
/// How long the child's last words are waited for when the pipe ends, and
/// when it goes on after an answer that made no sense.
const STDERR_WAIT: Duration = Duration::from_secs(2);
const STDERR_WAIT_ALIVE: Duration = Duration::from_millis(200);
/// How much of the child's stderr is kept.
const STDERR_KEPT: usize = 4096;
/// Text of the server or the child shown at most, in characters.
const TEXT_CHARS: usize = 300;
/// Listing batches in a row that may bring no name before it is given up.
const EMPTY_BATCHES: usize = 1000;
/// Names of one listing kept at most, in bytes.
const LIST_BYTES: usize = 64 * 1024 * 1024;
/// How long one listing goes on at most: what has come by then is shown.
const LIST_TIME: Duration = Duration::from_secs(120);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SftpError {
    NoSuchFile,
    Denied,
    /// Any other refusal: the status code and the server's own words
    /// (cleaned). The code is what tells a junction from a folder on Windows
    /// (docs/sftp.md). 0: refused here, nothing was sent.
    Failure {
        code: u32,
        why: String,
    },
    Unsupported,
    Disconnected(String),
    TimedOut,
    Cancelled,
    BadAnswer,
    /// A request that changes something was sent and no answer came (time,
    /// cancel, lost connection: the text says which). It may have been done,
    /// or be done yet: look before saying that it failed. Whether the
    /// connection is lost is for [`Sftp::is_alive`].
    Unsure(String),
}

impl SftpError {
    /// The text to show.
    pub fn message(&self) -> String {
        match self {
            SftpError::NoSuchFile => crate::tr!("파일 없음", "File not found"),
            SftpError::Denied => crate::tr!("권한 없음", "Permission denied"),
            SftpError::Failure { code: 0, why } => why.clone(),
            SftpError::Failure { why, .. } => {
                crate::tr!("서버가 거절함: {why}", "The server refused: {why}")
            }
            SftpError::Unsupported => {
                crate::tr!("서버가 지원하지 않음", "The server does not support this")
            }
            SftpError::Disconnected(why) => crate::tr!("연결 끊김: {why}", "Disconnected: {why}"),
            SftpError::TimedOut => timeout_msg().to_string(),
            SftpError::Cancelled => cancelled_msg().to_string(),
            SftpError::BadAnswer => crate::tr!(
                "원격 응답을 해석할 수 없음",
                "Cannot parse the remote response"
            ),
            SftpError::Unsure(why) => crate::tr!(
                "{why} · 서버에서 되었는지 알 수 없음",
                "{why} · it may have been done on the server"
            ),
        }
    }
}

/// A server's text made safe to show, and not too long.
fn server_text(bytes: &[u8]) -> String {
    let text = crate::search_view::clean(&String::from_utf8_lossy(bytes));
    text.chars().take(TEXT_CHARS).collect()
}

/// The last lines of the child's stderr. What is not UTF-8 (a Windows shell's
/// code page) is left out.
fn stderr_text(tail: &[u8]) -> String {
    // the kept part may start inside a character
    let start = tail.iter().take_while(|&&b| b & 0xc0 == 0x80).count();
    let lines: Vec<&str> = tail[start..]
        .split(|&b| b == b'\n')
        .filter_map(|l| std::str::from_utf8(l).ok())
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let text = crate::search_view::clean(&lines.join(" / "));
    let skip = text.chars().count().saturating_sub(TEXT_CHARS);
    text.chars().skip(skip).collect()
}

fn status_error(code: u32, message: &[u8]) -> SftpError {
    match code {
        2 => SftpError::NoSuchFile,
        3 => SftpError::Denied,
        8 => SftpError::Unsupported,
        _ => SftpError::Failure {
            code,
            why: server_text(message),
        },
    }
}

/// An answer of another kind than the request has.
fn unexpected(answer: Answer) -> SftpError {
    match answer {
        Answer::Status {
            code: proto::EOF,
            message,
        } => SftpError::Failure {
            code: proto::EOF,
            why: server_text(&message),
        },
        _ => SftpError::BadAnswer,
    }
}

/// A file or folder open on the server. Not `Clone`: the server gives the
/// number of a closed handle to the next file, which a copy would then name.
#[derive(Debug, PartialEq, Eq)]
pub struct Handle(Vec<u8>);

impl Handle {
    /// For a [`Request`] built by hand.
    pub fn bytes(&self) -> &[u8] {
        &self.0
    }
}

enum Slot {
    /// `sent`: it has left the queue, so the server may have it.
    Waiting {
        opens: bool,
        sent: bool,
    },
    /// An open nobody waits for: its handle is closed when it comes.
    Abandoned,
    Answered(Result<Answer, SftpError>),
}

#[derive(Default)]
struct State {
    queue: VecDeque<Vec<u8>>,
    queued: usize,
    slots: HashMap<u32, Slot>,
    next_id: u32,
    /// Why the connection is over, once it is.
    dead: Option<String>,
    version: Option<(u32, proto::Extensions)>,
    stderr: Vec<u8>,
    stderr_open: bool,
}

impl State {
    fn new_id(&mut self) -> u32 {
        loop {
            let id = self.next_id;
            self.next_id = id.wrapping_add(1);
            if !self.slots.contains_key(&id) {
                return id;
            }
        }
    }

    fn push(&mut self, packet: Vec<u8>) {
        self.queued += packet.len();
        self.queue.push_back(packet);
    }

    /// The next packet to write.
    fn pop(&mut self) -> Option<Vec<u8>> {
        let packet = self.queue.pop_front()?;
        self.queued -= packet.len();
        if let Some(Slot::Waiting { sent, .. }) =
            packet_id(&packet).and_then(|id| self.slots.get_mut(&id))
        {
            *sent = true;
        }
        Some(packet)
    }

    /// Take a request that was not written yet out of the queue.
    fn withdraw(&mut self, id: u32) {
        if let Some(at) = self.queue.iter().position(|p| packet_id(p) == Some(id))
            && let Some(packet) = self.queue.remove(at)
        {
            self.queued -= packet.len();
        }
    }

    /// Ask for `handle` to be closed, without waiting and whatever the queue
    /// holds: there is at most one for each open that was asked for.
    fn push_close(&mut self, handle: &[u8]) {
        if self.dead.is_none() {
            let id = self.new_id();
            self.push(proto::encode(id, &Request::Close { handle }));
        }
    }

    fn end(&mut self, why: String) {
        if self.dead.is_none() {
            self.dead = Some(why);
            self.queue.clear();
            self.queued = 0;
        }
    }
}

/// The request id in a packet with its length.
fn packet_id(packet: &[u8]) -> Option<u32> {
    // (INIT has its version there, and is written before any request)
    let id = packet.get(5..9)?.try_into().ok()?;
    Some(u32::from_be_bytes(id))
}

struct Shared {
    state: Mutex<State>,
    changed: Condvar,
    /// Held by every thread of the connection, to count them.
    token: Arc<()>,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn wait<'a>(&self, st: MutexGuard<'a, State>, limit: Duration) -> MutexGuard<'a, State> {
        self.changed
            .wait_timeout(st, limit)
            .unwrap_or_else(|e| e.into_inner())
            .0
    }

    fn running(&self) -> usize {
        Arc::strong_count(&self.token) - 1
    }

    /// The connection is given up. `culprit`: the request whose answer could
    /// not be read. `last_words`: how long the child's stderr is waited for.
    fn die(&self, why: &str, culprit: Option<u32>, last_words: Duration) {
        let mut st = self.lock();
        let end = Instant::now() + last_words;
        while st.stderr_open && st.dead.is_none() && Instant::now() < end {
            st = self.wait(st, TICK);
        }
        let said = stderr_text(&st.stderr);
        let why = if said.is_empty() {
            why.to_string()
        } else {
            format!("{why} · {said}")
        };
        st.end(why);
        if let Some(slot) = culprit.and_then(|id| st.slots.get_mut(&id))
            && matches!(slot, Slot::Waiting { .. })
        {
            *slot = Slot::Answered(Err(SftpError::BadAnswer));
        }
        drop(st);
        self.changed.notify_all();
    }

    fn deliver(&self, id: u32, answer: Answer) {
        let mut st = self.lock();
        match st.slots.get_mut(&id) {
            Some(slot @ Slot::Waiting { .. }) => *slot = Slot::Answered(Ok(answer)),
            Some(Slot::Abandoned) => {
                st.slots.remove(&id);
                if let Answer::Handle(h) = answer {
                    st.push_close(&h);
                }
            }
            // an id nothing was asked under
            _ => return,
        }
        drop(st);
        self.changed.notify_all();
    }

    fn read_answers(&self, mut from: impl Read) {
        let ended = || crate::tr!("SFTP가 끝남", "SFTP ended");
        let garbled = || crate::tr!("SFTP의 답이 아님", "Not an SFTP answer");
        let mut greeted = false;
        loop {
            let packet = match proto::read_packet(&mut from) {
                Ok(p) => p,
                Err(e) if e.kind() == std::io::ErrorKind::InvalidData => {
                    return self.die(&garbled(), None, STDERR_WAIT_ALIVE);
                }
                Err(_) => return self.die(&ended(), None, STDERR_WAIT),
            };
            if !greeted {
                let Ok(version) = proto::decode_version(&packet) else {
                    return self.die(&garbled(), None, STDERR_WAIT_ALIVE);
                };
                greeted = true;
                self.lock().version = Some(version);
                self.changed.notify_all();
                continue;
            }
            match proto::decode(&packet) {
                // NO_CONNECTION, CONNECTION_LOST
                Ok((_, Answer::Status { code: 6 | 7, .. })) => {
                    return self.die(&ended(), None, STDERR_WAIT_ALIVE);
                }
                Ok((id, answer)) => self.deliver(id, answer),
                Err(proto::BadPacket) => {
                    let id = packet.get(1..5).and_then(|b| b.try_into().ok());
                    let id = id.map(u32::from_be_bytes);
                    return self.die(&garbled(), id, STDERR_WAIT_ALIVE);
                }
            }
        }
    }

    fn write_requests(&self, mut to: impl Write) {
        loop {
            let packet = {
                let mut st = self.lock();
                loop {
                    if st.dead.is_some() {
                        return;
                    }
                    if let Some(p) = st.pop() {
                        break p;
                    }
                    st = self.changed.wait(st).unwrap_or_else(|e| e.into_inner());
                }
            };
            self.changed.notify_all(); // there is room again
            if to.write_all(&packet).and_then(|()| to.flush()).is_err() {
                let why = crate::tr!("SFTP가 끝남", "SFTP ended");
                return self.die(&why, None, STDERR_WAIT);
            }
        }
    }

    fn keep_stderr(&self, mut from: impl Read) {
        let mut buf = [0; 1024];
        loop {
            match from.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    let mut st = self.lock();
                    st.stderr.extend_from_slice(&buf[..n]);
                    let over = st.stderr.len().saturating_sub(STDERR_KEPT);
                    st.stderr.drain(..over);
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
        self.lock().stderr_open = false;
        self.changed.notify_all();
    }

    /// Run `work` on a thread of this connection.
    fn thread(self: &Arc<Self>, work: impl FnOnce(&Shared) + Send + 'static) {
        let shared = self.clone();
        let token = self.token.clone();
        std::thread::spawn(move || {
            let guard = EndOnPanic(&shared);
            work(&shared);
            drop(guard);
            drop(token);
        });
    }
}

/// A thread that panics would leave every request waiting for its limit.
struct EndOnPanic<'a>(&'a Shared);

impl Drop for EndOnPanic<'_> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let why = crate::tr!("SFTP가 끝남", "SFTP ended");
            self.0.lock().end(why);
            self.0.changed.notify_all();
        }
    }
}

/// Why a listing is not whole.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cut {
    Many,
    Time,
}

#[cfg(test)]
thread_local! {
    /// The time limit of a listing, of a test.
    pub(crate) static LIST_TIME_OF_TEST: std::cell::Cell<Option<Duration>> =
        const { std::cell::Cell::new(None) };
}

/// A request that has been asked for. Dropped before it was waited for, it is
/// taken back when it was not written yet; else its place is freed, and a
/// handle that comes for it is closed. (What the server said to it is lost
/// then: a WRITE has to be waited for.)
#[must_use]
pub struct Pending {
    shared: Arc<Shared>,
    id: u32,
    /// The bytes a READ asked for.
    asked: Option<u32>,
    changes: bool,
    taken: bool,
}

impl std::fmt::Debug for Pending {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Pending({})", self.id)
    }
}

impl Pending {
    /// The answer: a status that says "failed" comes as an error, `OK` and
    /// `EOF` as [`Answer::Status`].
    pub fn wait(self, limit: Duration, cancel: &AtomicBool) -> Result<Answer, SftpError> {
        self.wait_after(limit, cancel, Duration::ZERO)
    }

    /// [`Pending::wait`], giving the answer `grace` more once `cancel` is
    /// set: what was asked may well be done by then.
    pub fn wait_after(
        mut self,
        limit: Duration,
        cancel: &AtomicBool,
        grace: Duration,
    ) -> Result<Answer, SftpError> {
        let start = Instant::now();
        let mut cancelled = None;
        let mut st = self.shared.lock();
        let answer = loop {
            if matches!(st.slots.get(&self.id), Some(Slot::Answered(_))) {
                let Some(Slot::Answered(answer)) = st.slots.remove(&self.id) else {
                    return Err(SftpError::BadAnswer);
                };
                self.taken = true;
                break answer?;
            }
            let left = limit.saturating_sub(start.elapsed());
            let given_up = if let Some(why) = &st.dead {
                SftpError::Disconnected(why.clone())
            } else if cancel.load(Ordering::SeqCst)
                && cancelled.get_or_insert_with(Instant::now).elapsed() >= grace
            {
                SftpError::Cancelled
            } else if left.is_zero() {
                SftpError::TimedOut
            } else {
                st = self.shared.wait(st, left.min(TICK));
                continue;
            };
            let sent = matches!(
                st.slots.get(&self.id),
                Some(Slot::Waiting { sent: true, .. })
            );
            return Err(if self.changes && sent {
                SftpError::Unsure(given_up.message())
            } else {
                given_up
            });
        };
        match answer {
            Answer::Status { code, message } if code > proto::EOF => {
                Err(status_error(code, &message))
            }
            Answer::Data(d) if self.asked.is_some_and(|n| d.len() > n as usize) => {
                Err(SftpError::BadAnswer)
            }
            a => Ok(a),
        }
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        if self.taken {
            return;
        }
        let mut st = self.shared.lock();
        match st.slots.remove(&self.id) {
            Some(Slot::Waiting { sent: false, .. }) => st.withdraw(self.id),
            Some(Slot::Waiting { opens: true, .. }) if st.dead.is_none() => {
                st.slots.insert(self.id, Slot::Abandoned);
            }
            Some(Slot::Answered(Ok(Answer::Handle(h)))) => st.push_close(&h),
            _ => {}
        }
        drop(st);
        self.shared.changed.notify_all();
    }
}

/// Ends what is at the other side of the pipes, and may wait a moment for it.
pub type Stopper = Box<dyn FnOnce() + Send>;

/// One SFTP connection.
pub struct Sftp {
    shared: Arc<Shared>,
    /// For the handshake, and for each call that waits.
    limit: Duration,
    extensions: proto::Extensions,
    max_read: usize,
    max_write: usize,
    stopper: Mutex<Option<Stopper>>,
}

/// Closes a handle on every way out, without waiting for the server.
struct CloseOnDrop<'a>(&'a Sftp, Handle);

impl Drop for CloseOnDrop<'_> {
    fn drop(&mut self) {
        self.0.shared.lock().push_close(&self.1.0);
        self.0.shared.changed.notify_all();
    }
}

impl Sftp {
    /// Start `argv` (see [`crate::remote::sftp_argv`]) and greet the server
    /// within `limit`, which is also the limit of every later call. An error
    /// says what the child wrote to stderr.
    pub fn start(argv: &[OsString], limit: Duration) -> Result<Sftp, SftpError> {
        let Some((program, args)) = argv.split_first() else {
            return Err(SftpError::Disconnected("empty command".into()));
        };
        let failed = |why: String| {
            let name = program.to_string_lossy();
            SftpError::Disconnected(server_text(format!("{name}: {why}").as_bytes()))
        };
        let mut command = Command::new(program);
        command
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        crate::jump_host::nor_ask(&mut command, argv);
        #[cfg(not(windows))]
        let mut child = command.spawn().map_err(|e| failed(e.to_string()))?;
        // (`restart::begin` has done it for hdir; the tests do not go through it)
        #[cfg(windows)]
        command.env_remove(crate::restart::FD_STATE);
        // on Windows a job takes the place of the process group
        #[cfg(windows)]
        let (mut child, job) =
            crate::preview_hook::job::spawn(&mut command).map_err(|e| failed(e.to_string()))?;
        let (Some(stdin), Some(stdout), Some(stderr)) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            let _ = child.kill();
            let _ = child.wait();
            return Err(failed("no pipes".into()));
        };
        let shared = Self::shared();
        shared.lock().stderr_open = true;
        if crate::jump_host::asks_nobody(argv) {
            let stderr = crate::jump_host::WithoutOurWords::new(stderr);
            shared.thread(move |s| s.keep_stderr(stderr));
        } else {
            shared.thread(move |s| s.keep_stderr(stderr));
        }
        let watched = shared.clone();
        let stop: Stopper = Box::new(move || {
            #[cfg(windows)]
            drop(job);
            kill_group(&mut child, KILL_FOR, || watched.running() == 0);
            let end = Instant::now() + KILL_FOR;
            while matches!(child.try_wait(), Ok(None)) && Instant::now() < end {
                std::thread::sleep(Duration::from_millis(5));
            }
        });
        Self::greet(shared, stdout, stdin, stop, limit)
    }

    /// [`Sftp::start`] over pipes that are already there; `stop` must make
    /// the other side close them.
    pub fn over(
        reader: impl Read + Send + 'static,
        writer: impl Write + Send + 'static,
        stop: Stopper,
        limit: Duration,
    ) -> Result<Sftp, SftpError> {
        Self::greet(Self::shared(), reader, writer, stop, limit)
    }

    fn shared() -> Arc<Shared> {
        Arc::new(Shared {
            state: Mutex::default(),
            changed: Condvar::new(),
            token: Arc::new(()),
        })
    }

    fn greet(
        shared: Arc<Shared>,
        reader: impl Read + Send + 'static,
        writer: impl Write + Send + 'static,
        stop: Stopper,
        limit: Duration,
    ) -> Result<Sftp, SftpError> {
        shared.lock().push(proto::encode_init());
        shared.thread(move |s| s.read_answers(reader));
        shared.thread(move |s| s.write_requests(writer));
        // from here on a failure drops `sftp`, which stops everything
        let mut sftp = Sftp {
            shared,
            limit,
            extensions: Vec::new(),
            max_read: DEFAULT_IO,
            max_write: DEFAULT_IO,
            stopper: Mutex::new(Some(stop)),
        };
        sftp.extensions = sftp.wait_version()?;
        if sftp.has(proto::LIMITS) {
            let never = AtomicBool::new(false);
            match sftp.ask(Request::Limits, &never) {
                Ok(Answer::Extended(reply)) => {
                    if let Ok((read, write)) = proto::decode_limits(&reply) {
                        let fit = |n: u64| match usize::try_from(n).unwrap_or(MAX_IO) {
                            0 => DEFAULT_IO,
                            n => n.min(MAX_IO),
                        };
                        (sftp.max_read, sftp.max_write) = (fit(read), fit(write));
                    }
                }
                Err(e @ SftpError::Disconnected(_)) => return Err(e),
                // the defaults do
                _ => {}
            }
        }
        Ok(sftp)
    }

    fn wait_version(&self) -> Result<proto::Extensions, SftpError> {
        let start = Instant::now();
        let mut st = self.shared.lock();
        loop {
            if let Some((version, extensions)) = st.version.take() {
                if version == 3 {
                    return Ok(extensions);
                }
                drop(st);
                let why = crate::tr!(
                    "SFTP {version}판은 지원하지 않음",
                    "SFTP version {version} is not supported"
                );
                self.shared.die(&why, None, STDERR_WAIT_ALIVE);
                st = self.shared.lock();
            }
            if let Some(why) = &st.dead {
                return Err(SftpError::Disconnected(why.clone()));
            }
            let left = self.limit.saturating_sub(start.elapsed());
            if left.is_zero() {
                drop(st);
                self.shared.die(timeout_msg(), None, STDERR_WAIT_ALIVE);
                st = self.shared.lock();
                continue;
            }
            st = self.shared.wait(st, left.min(TICK));
        }
    }

    pub fn is_alive(&self) -> bool {
        self.shared.lock().dead.is_none()
    }

    /// Every request is over from now on.
    fn end(&self) -> Option<Stopper> {
        self.shared
            .lock()
            .end(crate::tr!("연결을 닫음", "Connection closed"));
        self.shared.changed.notify_all();
        self.stopper
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
    }

    /// End the connection, the child and what it started, and wait for them:
    /// a moment as a rule, some seconds at most. Not for the UI thread;
    /// dropping an [`Sftp`] does the same behind it. May be called more than
    /// once.
    pub fn stop(&self) {
        if let Some(stop) = self.end() {
            stop();
        }
        let end = Instant::now() + KILL_FOR;
        while self.shared.running() > 0 && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// Whether the server announced the extension `name`.
    pub fn has(&self, name: &str) -> bool {
        self.extensions.iter().any(|(n, _)| n == name.as_bytes())
    }

    /// The most bytes one READ should ask for.
    pub fn max_read(&self) -> usize {
        self.max_read
    }

    /// The most bytes one WRITE should carry.
    pub fn max_write(&self) -> usize {
        self.max_write
    }

    /// Send a request without waiting for its answer. Waits only for room in
    /// the queue. A WRITE must keep to [`Sftp::max_write`]: a server may end
    /// the connection over a longer one.
    pub fn send(&self, request: Request, cancel: &AtomicBool) -> Result<Pending, SftpError> {
        if request.extension().is_some_and(|name| !self.has(name)) {
            return Err(SftpError::Unsupported);
        }
        let mut packet = proto::encode(0, &request);
        if packet.len() - 4 > proto::MAX_PACKET {
            let why = crate::tr!("요청이 너무 김", "The request is too long");
            return Err(SftpError::Failure { code: 0, why });
        }
        let start = Instant::now();
        let mut st = self.shared.lock();
        loop {
            if let Some(why) = &st.dead {
                return Err(SftpError::Disconnected(why.clone()));
            }
            if cancel.load(Ordering::SeqCst) {
                return Err(SftpError::Cancelled);
            }
            if st.queue.is_empty() || st.queued + packet.len() <= QUEUE_BYTES {
                break;
            }
            let left = self.limit.saturating_sub(start.elapsed());
            if left.is_zero() {
                return Err(SftpError::TimedOut);
            }
            st = self.shared.wait(st, left.min(TICK));
        }
        let id = st.new_id();
        packet[5..9].copy_from_slice(&id.to_be_bytes());
        let (opens, sent) = (request.opens(), false);
        st.slots.insert(id, Slot::Waiting { opens, sent });
        st.push(packet);
        drop(st);
        self.shared.changed.notify_all();
        Ok(Pending {
            shared: self.shared.clone(),
            id,
            asked: match request {
                Request::Read { len, .. } => Some(len),
                _ => None,
            },
            changes: request.changes(),
            taken: false,
        })
    }

    fn ask(&self, request: Request, cancel: &AtomicBool) -> Result<Answer, SftpError> {
        self.send(request, cancel)?.wait(self.limit, cancel)
    }

    /// A request whose answer is a status only.
    fn done(&self, request: Request, cancel: &AtomicBool) -> Result<(), SftpError> {
        match self.ask(request, cancel)? {
            Answer::Status {
                code: proto::OK, ..
            } => Ok(()),
            other => Err(unexpected(other)),
        }
    }

    fn attrs(&self, request: Request, cancel: &AtomicBool) -> Result<Attrs, SftpError> {
        match self.ask(request, cancel)? {
            Answer::Attrs(a) => Ok(a),
            other => Err(unexpected(other)),
        }
    }

    fn handle(&self, request: Request, cancel: &AtomicBool) -> Result<Handle, SftpError> {
        match self.ask(request, cancel)? {
            Answer::Handle(h) => Ok(Handle(h)),
            other => Err(unexpected(other)),
        }
    }

    fn one_name(&self, request: Request, cancel: &AtomicBool) -> Result<Vec<u8>, SftpError> {
        match self.ask(request, cancel)? {
            Answer::Name(list) => list
                .into_iter()
                .next()
                .map(|e| e.name)
                .ok_or(SftpError::BadAnswer),
            other => Err(unexpected(other)),
        }
    }

    fn extended(&self, request: Request, cancel: &AtomicBool) -> Result<Vec<u8>, SftpError> {
        match self.ask(request, cancel)? {
            Answer::Extended(reply) => Ok(reply),
            other => Err(unexpected(other)),
        }
    }

    pub fn realpath(&self, path: &[u8], cancel: &AtomicBool) -> Result<Vec<u8>, SftpError> {
        self.one_name(Request::Realpath { path }, cancel)
    }

    pub fn lstat(&self, path: &[u8], cancel: &AtomicBool) -> Result<Attrs, SftpError> {
        self.attrs(Request::Lstat { path }, cancel)
    }

    pub fn stat(&self, path: &[u8], cancel: &AtomicBool) -> Result<Attrs, SftpError> {
        self.attrs(Request::Stat { path }, cancel)
    }

    pub fn fstat(&self, handle: &Handle, cancel: &AtomicBool) -> Result<Attrs, SftpError> {
        self.attrs(Request::Fstat { handle: &handle.0 }, cancel)
    }

    /// The names in a folder without `.` and `..`, `cap` at most (and not
    /// more than hdir can hold), and whether there were more. The names are the server's: one may hold `/`, and
    /// must be checked before it names a local file.
    pub fn read_dir(
        &self,
        path: &[u8],
        cap: usize,
        cancel: &AtomicBool,
    ) -> Result<(Vec<Entry>, bool), SftpError> {
        #[cfg(test)]
        let time = LIST_TIME_OF_TEST.get().unwrap_or(LIST_TIME);
        #[cfg(not(test))]
        let time = LIST_TIME;
        self.read_dir_within(path, cap, LIST_BYTES, time, cancel)
    }

    fn read_dir_within(
        &self,
        path: &[u8],
        cap: usize,
        bytes: usize,
        time: Duration,
        cancel: &AtomicBool,
    ) -> Result<(Vec<Entry>, bool), SftpError> {
        let (list, cut) = self.listing(path, cap, bytes, time, cancel)?;
        Ok((list, cut.is_some()))
    }

    /// [`Sftp::read_dir`] that says why names are missing.
    pub fn read_dir_told(
        &self,
        path: &[u8],
        cap: usize,
        cancel: &AtomicBool,
    ) -> Result<(Vec<Entry>, Option<Cut>), SftpError> {
        #[cfg(test)]
        let time = LIST_TIME_OF_TEST.get().unwrap_or(LIST_TIME);
        #[cfg(not(test))]
        let time = LIST_TIME;
        self.listing(path, cap, LIST_BYTES, time, cancel)
    }

    fn listing(
        &self,
        path: &[u8],
        cap: usize,
        mut bytes: usize,
        time: Duration,
        cancel: &AtomicBool,
    ) -> Result<(Vec<Entry>, Option<Cut>), SftpError> {
        let begun = Instant::now();
        let folder = CloseOnDrop(self, self.handle(Request::Opendir { path }, cancel)?);
        let mut list = Vec::new();
        let mut empty = 0;
        loop {
            let handle = &folder.1.0;
            let batch = match self.ask(Request::Readdir { handle }, cancel)? {
                Answer::Name(batch) => batch,
                Answer::Status {
                    code: proto::EOF, ..
                } => return Ok((list, None)),
                other => return Err(unexpected(other)),
            };
            if begun.elapsed() > time {
                return Ok((list, Some(Cut::Time)));
            }
            let before = list.len();
            for entry in batch {
                if entry.name == b"." || entry.name == b".." {
                    continue;
                }
                if list.len() == cap || entry.name.len() > bytes {
                    return Ok((list, Some(Cut::Many)));
                }
                bytes -= entry.name.len();
                list.push(entry);
            }
            empty = if list.len() == before { empty + 1 } else { 0 };
            if empty == EMPTY_BATCHES {
                return Err(SftpError::BadAnswer);
            }
        }
    }

    /// `mode` is what a new file gets (before the server's umask).
    pub fn open(
        &self,
        path: &[u8],
        flags: OpenFlags,
        mode: Option<u32>,
        cancel: &AtomicBool,
    ) -> Result<Handle, SftpError> {
        self.handle(Request::Open { path, flags, mode }, cancel)
    }

    /// Up to `len` bytes (no more than [`Sftp::max_read`]); fewer may come,
    /// none means the end of the file.
    pub fn read(
        &self,
        handle: &Handle,
        offset: u64,
        len: u32,
        cancel: &AtomicBool,
    ) -> Result<Vec<u8>, SftpError> {
        let len = len.min(self.max_read as u32);
        let handle = &handle.0;
        match self.ask(
            Request::Read {
                handle,
                offset,
                len,
            },
            cancel,
        )? {
            Answer::Data(d) => Ok(d),
            Answer::Status {
                code: proto::EOF, ..
            } => Ok(Vec::new()),
            other => Err(unexpected(other)),
        }
    }

    /// All of `data`, in as many requests as it takes, one at a time.
    pub fn write(
        &self,
        handle: &Handle,
        offset: u64,
        data: &[u8],
        cancel: &AtomicBool,
    ) -> Result<(), SftpError> {
        let mut at = offset;
        for part in data.chunks(self.max_write) {
            let request = Request::Write {
                handle: &handle.0,
                offset: at,
                data: part,
            };
            self.done(request, cancel)?;
            at = at.saturating_add(part.len() as u64);
        }
        Ok(())
    }

    pub fn setstat(
        &self,
        path: &[u8],
        attrs: &Attrs,
        cancel: &AtomicBool,
    ) -> Result<(), SftpError> {
        let attrs = *attrs;
        self.done(Request::Setstat { path, attrs }, cancel)
    }

    pub fn fsetstat(
        &self,
        handle: &Handle,
        attrs: &Attrs,
        cancel: &AtomicBool,
    ) -> Result<(), SftpError> {
        let (handle, attrs) = (&handle.0[..], *attrs);
        self.done(Request::Fsetstat { handle, attrs }, cancel)
    }

    /// A write may fail only here, so the answer is waited for.
    pub fn close(&self, handle: Handle, cancel: &AtomicBool) -> Result<(), SftpError> {
        self.done(Request::Close { handle: &handle.0 }, cancel)
    }

    /// [`Sftp::close`] without waiting for the server.
    pub fn close_later(&self, handle: Handle) {
        drop(CloseOnDrop(self, handle));
    }

    pub fn remove(&self, path: &[u8], cancel: &AtomicBool) -> Result<(), SftpError> {
        self.done(Request::Remove { path }, cancel)
    }

    pub fn rmdir(&self, path: &[u8], cancel: &AtomicBool) -> Result<(), SftpError> {
        self.done(Request::Rmdir { path }, cancel)
    }

    pub fn mkdir(
        &self,
        path: &[u8],
        mode: Option<u32>,
        cancel: &AtomicBool,
    ) -> Result<(), SftpError> {
        self.done(Request::Mkdir { path, mode }, cancel)
    }

    /// The plain rename of version 3: OpenSSH refuses an existing `to`.
    pub fn rename(&self, from: &[u8], to: &[u8], cancel: &AtomicBool) -> Result<(), SftpError> {
        self.done(Request::Rename { from, to }, cancel)
    }

    pub fn readlink(&self, path: &[u8], cancel: &AtomicBool) -> Result<Vec<u8>, SftpError> {
        self.one_name(Request::Readlink { path }, cancel)
    }

    /// Make `link` point at `target`, in OpenSSH's order of the two.
    pub fn symlink(
        &self,
        target: &[u8],
        link: &[u8],
        cancel: &AtomicBool,
    ) -> Result<(), SftpError> {
        self.done(Request::Symlink { target, link }, cancel)
    }

    /// Rename, replacing what has the new name.
    pub fn posix_rename(
        &self,
        from: &[u8],
        to: &[u8],
        cancel: &AtomicBool,
    ) -> Result<(), SftpError> {
        self.done(Request::PosixRename { from, to }, cancel)
    }

    pub fn fsync(&self, handle: &Handle, cancel: &AtomicBool) -> Result<(), SftpError> {
        self.done(Request::Fsync { handle: &handle.0 }, cancel)
    }

    pub fn statvfs(&self, path: &[u8], cancel: &AtomicBool) -> Result<StatVfs, SftpError> {
        let reply = self.extended(Request::Statvfs { path }, cancel)?;
        proto::decode_statvfs(&reply).map_err(|_| SftpError::BadAnswer)
    }

    /// Copy inside the server; `len` 0 is all from `from_offset` on.
    pub fn copy_data(
        &self,
        from: &Handle,
        from_offset: u64,
        len: u64,
        to: &Handle,
        to_offset: u64,
        cancel: &AtomicBool,
    ) -> Result<(), SftpError> {
        let request = Request::CopyData {
            from: &from.0,
            from_offset,
            len,
            to: &to.0,
            to_offset,
        };
        self.done(request, cancel)
    }

    /// Requests that have a place for an answer.
    #[cfg(test)]
    fn slots(&self) -> usize {
        self.shared.lock().slots.len()
    }

    /// Gone once every thread of the connection is.
    #[cfg(test)]
    fn token(&self) -> std::sync::Weak<()> {
        Arc::downgrade(&self.shared.token)
    }
}

impl Drop for Sftp {
    /// Does not wait: the last user of a connection may be the UI thread. (A
    /// child left behind when hdir ends meanwhile finds its stdin closed.)
    fn drop(&mut self) {
        if let Some(stop) = self.end() {
            std::thread::spawn(stop);
        }
    }
}
