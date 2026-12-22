//! The log follow of a container (HDIR-197): `docker logs -f --tail 500` run
//! through a [`Transport`] and fed to the follow pane as a
//! [`Follower`], like the file follow of HDIR-184.
//!
//! docker writes the container's stdout and stderr to its own, so both are
//! read; each is cut at line ends before it is handed over, so two streams
//! cannot mix halves of lines. Dropping the follower kills the child (never
//! waiting); the worker reaps it.

use std::io::Read;
use std::sync::mpsc::{self, SyncSender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::docker::logs_args;
use crate::docker_run::Transport;
use crate::follow_src::{CHUNK, Event, Follower, Kill, QUEUE, State};
use crate::session::Stream;

/// How long the child may take to exit once its output has ended.
const END_WAIT: Duration = Duration::from_secs(5);
/// A line longer than this is handed over cut.
pub const LINE_CAP: usize = 64 * 1024;

/// Holds the bytes of a line that has not ended yet.
#[derive(Default)]
pub struct Lines {
    buf: Vec<u8>,
}

impl Lines {
    /// Take `bytes`; what comes back is every whole line so far (or, for a
    /// line that passed [`LINE_CAP`] without ending, what there is).
    pub fn push(&mut self, bytes: &[u8]) -> Option<Vec<u8>> {
        self.buf.extend_from_slice(bytes);
        if let Some(end) = self.buf.iter().rposition(|b| *b == b'\n') {
            let rest = self.buf.split_off(end + 1);
            return Some(std::mem::replace(&mut self.buf, rest));
        }
        (self.buf.len() > LINE_CAP).then(|| std::mem::take(&mut self.buf))
    }

    /// The end of the stream: the line that never ended.
    pub fn finish(&mut self) -> Option<Vec<u8>> {
        (!self.buf.is_empty()).then(|| std::mem::take(&mut self.buf))
    }
}

/// Follow the logs of container `id` on a worker thread. An id that is not
/// valid is refused before anything starts.
pub fn spawn(t: Arc<dyn Transport>, id: &str) -> Result<Follower, String> {
    let args = logs_args(id)?;
    let (tx, rx) = mpsc::sync_channel(QUEUE);
    let (exit_tx, exit_rx) = mpsc::channel::<()>();
    let kill = Arc::new(Kill::default());
    let worker_kill = Arc::clone(&kill);
    std::thread::Builder::new()
        .name("hdir-docker-logs".into())
        .spawn(move || {
            run(&*t, &args, &tx, &worker_kill);
            drop(exit_tx);
        })
        .map_err(|e| e.to_string())?;
    Ok(Follower::with_worker(rx, kill, exit_rx))
}

/// Read one stream of the child to its end, a line at a time. `last` keeps
/// the last line that was not empty (what docker says when it fails).
pub(crate) fn pump(mut from: impl Read, tx: &SyncSender<Event>, last: Option<&Mutex<String>>) {
    let mut lines = Lines::default();
    let mut buf = vec![0u8; CHUNK];
    loop {
        let n = match from.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        if let Some(part) = lines.push(&buf[..n]) {
            remember(last, &part);
            if tx.send(Event::Data(part)).is_err() {
                return;
            }
        }
    }
    if let Some(part) = lines.finish() {
        remember(last, &part);
        let _ = tx.send(Event::Data(part));
    }
}

fn remember(last: Option<&Mutex<String>>, part: &[u8]) {
    let Some(last) = last else {
        return;
    };
    let text = String::from_utf8_lossy(part);
    if let Some(line) = text.lines().map(str::trim).rfind(|l| !l.is_empty())
        && let Ok(mut slot) = last.lock()
    {
        *slot = line.chars().take(300).collect();
    }
}

fn run(t: &dyn Transport, args: &[String], tx: &SyncSender<Event>, kill: &Arc<Kill>) {
    let stopped = crate::i18n::t(
        "로그가 끝남 (컨테이너가 멈춤)",
        "The log ended (the container stopped)",
    );
    drive(&|| t.stream(args), "docker", stopped, tx, kill);
}

/// Follow one child that `open` starts: its output goes to `tx` line by
/// line, and how it ended is the last state sent. `who` names the program
/// for the messages, `stopped` is what a clean end of the output says.
/// Shared by every follower of a command's output (docker, journalctl).
pub(crate) fn drive(
    open: &dyn Fn() -> Result<Stream, String>,
    who: &str,
    stopped: &str,
    tx: &SyncSender<Event>,
    kill: &Arc<Kill>,
) {
    if tx.send(Event::State(State::Connecting)).is_err() {
        return;
    }
    let stream = match open() {
        Ok(s) => s,
        Err(why) => {
            let _ = tx.send(Event::State(State::Refused(why)));
            return;
        }
    };
    let Stream {
        stdout,
        stderr,
        handle,
    } = stream;
    // closed while it started: it must not run on
    if !kill.register(Arc::clone(&handle)) {
        handle.kill();
        handle.wait();
        return;
    }
    if tx.send(Event::State(State::Following)).is_err() {
        handle.kill();
        return;
    }
    let last = Arc::new(Mutex::new(String::new()));
    let (err_done, err_end) = mpsc::channel::<()>();
    {
        let (tx, last) = (tx.clone(), Arc::clone(&last));
        // if it cannot start, the sender is dropped: nothing to wait for
        let _ = std::thread::Builder::new()
            .name("hdir-logs-err".into())
            .spawn(move || {
                pump(stderr, &tx, Some(&last));
                drop(err_done);
            });
    }
    pump(stdout, tx, None);
    // the reader stopped: the child is over, or is to be stopped
    if kill.is_closed() {
        handle.kill();
    }
    let code = handle.wait_for(END_WAIT).unwrap_or_else(|| {
        handle.kill();
        handle.wait_for(END_WAIT);
        None
    });
    let _ = err_end.recv_timeout(END_WAIT);
    if kill.is_closed() {
        return; // our own kill shows nothing
    }
    let end = match code {
        Some(0) => State::Lost(Some(stopped.to_string())),
        other => {
            let said = last.lock().map(|l| l.clone()).unwrap_or_default();
            State::Refused(if said.is_empty() {
                match other {
                    Some(c) => crate::tr!(
                        "{who}가 종료 코드 {c}로 끝남",
                        "{who} ended with exit code {c}"
                    ),
                    None => crate::tr!("{who}가 끝남", "{who} ended"),
                }
            } else {
                said
            })
        }
    };
    let _ = tx.send(Event::State(end));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::docker_run::fake::Fake;
    use crate::testutil;
    use std::time::Instant;

    const ID: &str = "3f2a1b0c9d8e7f6a5b4c3d2e1f0a9b8c7d6e5f4a3b2c1d0e9f8a7b6c5d4e3f2a";
    const LONG: Duration = Duration::from_secs(30);

    fn next(f: &Follower) -> Event {
        f.rx.recv_timeout(LONG).expect("an event")
    }

    /// Events up to and including the first one `stop` accepts.
    fn until(f: &Follower, stop: impl Fn(&Event) -> bool) -> Vec<Event> {
        let mut out = Vec::new();
        let start = Instant::now();
        loop {
            let e = next(f);
            let done = stop(&e);
            out.push(e);
            if done {
                return out;
            }
            assert!(start.elapsed() < LONG);
        }
    }

    fn data(events: &[Event]) -> String {
        let mut bytes = Vec::new();
        for e in events {
            if let Event::Data(d) = e {
                bytes.extend_from_slice(d);
            }
        }
        String::from_utf8_lossy(&bytes).into_owned()
    }

    fn started() -> (Arc<Fake>, testutil::FakeChild, Follower) {
        let fake = Fake::new(|_| testutil::ok(""));
        let child = fake.streams.child();
        let f = spawn(fake.clone(), ID).unwrap();
        (fake, child, f)
    }

    // ---- line pieces

    #[test]
    fn lines_are_handed_over_whole_and_the_rest_waits() {
        let mut l = Lines::default();
        assert_eq!(l.push(b"ab"), None);
        assert_eq!(l.push(b"c\nde"), Some(b"abc\n".to_vec()));
        assert_eq!(l.push(b"f\ng\n"), Some(b"def\ng\n".to_vec()));
        assert_eq!(l.finish(), None);
        l.push(b"tail");
        assert_eq!(l.finish(), Some(b"tail".to_vec()));
        assert_eq!(l.finish(), None);
        assert_eq!(l.push(b""), None);
    }

    #[test]
    fn a_line_that_never_ends_is_cut_at_the_cap() {
        let mut l = Lines::default();
        let big = vec![b'x'; LINE_CAP + 5];
        let got = l.push(&big).expect("handed over");
        assert_eq!(got.len(), LINE_CAP + 5);
        assert_eq!(l.finish(), None);
    }

    // ---- the follower

    #[test]
    fn a_bad_id_is_refused_and_nothing_is_started() {
        let fake = Fake::new(|_| testutil::ok(""));
        let _child = fake.streams.child();
        for bad in ["--follow", "web", ""] {
            assert!(spawn(fake.clone(), bad).is_err(), "{bad}");
        }
        assert!(fake.streams.argvs.lock().unwrap().is_empty());
    }

    #[test]
    fn it_follows_the_last_500_lines_and_shows_both_streams() {
        let (fake, child, f) = started();
        let ev = until(&f, |e| *e == Event::State(State::Following));
        assert_eq!(ev[0], Event::State(State::Connecting));
        assert_eq!(
            fake.streams.argvs.lock().unwrap()[0],
            vec!["logs", "-f", "--tail", "500", "--", ID]
        );
        child.stdout("한글 로그 1\npart".as_bytes());
        child.stderr(b"error line\n");
        child.stdout(b"ial\n");
        child.end(Some(0));
        let ev = until(&f, |e| matches!(e, Event::State(State::Lost(_))));
        let text = data(&ev);
        assert!(text.contains("한글 로그 1\n"), "{text:?}");
        assert!(text.contains("error line\n"), "{text:?}");
        assert!(text.contains("partial\n"), "{text:?}");
    }

    #[test]
    fn a_container_that_stopped_ends_the_follow_cleanly() {
        let (_fake, child, f) = started();
        child.end(Some(0));
        let ev = until(&f, |e| matches!(e, Event::State(State::Lost(_))));
        match ev.last() {
            Some(Event::State(State::Lost(Some(m)))) => assert!(!m.is_empty()),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn docker_failing_says_why_in_the_last_stderr_line() {
        let (_fake, child, f) = started();
        child.stderr(b"Error response from daemon: No such container: web\n");
        child.end(Some(1));
        let ev = until(&f, |e| matches!(e, Event::State(State::Refused(_))));
        assert_eq!(
            ev.last(),
            Some(&Event::State(State::Refused(
                "Error response from daemon: No such container: web".into()
            )))
        );
    }

    #[test]
    fn a_stream_that_cannot_start_is_a_refusal() {
        let fake = Fake::new(|_| testutil::ok(""));
        // no child queued: the transport says so
        let f = spawn(fake, ID).unwrap();
        let ev = until(&f, |e| matches!(e, Event::State(State::Refused(_))));
        assert_eq!(ev[0], Event::State(State::Connecting));
    }

    #[test]
    fn dropping_the_follower_kills_the_child() {
        let (_fake, child, f) = started();
        until(&f, |e| *e == Event::State(State::Following));
        drop(f);
        child.wait_killed();
    }
}
