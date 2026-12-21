//! The journal follow of a unit (HDIR-198): `journalctl -f -n 500` run
//! through a [`Transport`] and fed to the follow pane as a [`Follower`], like
//! the log follow of a container (HDIR-197, [`crate::docker_logs`], which
//! does the reading). On a server the command ends with its ssh's stdin (see
//! [`crate::services::remote_script`]); a local one is killed when the
//! follower is dropped.

use std::sync::Arc;
use std::sync::mpsc;

use crate::docker_logs::drive;
use crate::follow_src::{Follower, Kill, QUEUE};
use crate::services::{Scope, logs_args};
use crate::services_run::Transport;

/// Follow the journal of `unit` on a worker thread. A name that is not valid
/// is refused before anything starts.
pub fn spawn(t: Arc<dyn Transport>, scope: Scope, unit: &str) -> Result<Follower, String> {
    let args = logs_args(scope, unit)?;
    let (tx, rx) = mpsc::sync_channel(QUEUE);
    let (exit_tx, exit_rx) = mpsc::channel::<()>();
    let kill = Arc::new(Kill::default());
    let worker_kill = Arc::clone(&kill);
    std::thread::Builder::new()
        .name("hdir-services-logs".into())
        .spawn(move || {
            let stopped = crate::i18n::t("로그가 끝남", "The log ended");
            drive(
                &|| t.stream(&args),
                "journalctl",
                stopped,
                &tx,
                &worker_kill,
            );
            drop(exit_tx);
        })
        .map_err(|e| e.to_string())?;
    Ok(Follower::with_worker(rx, kill, exit_rx))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::follow_src::{Event, State};
    use crate::services_run::fake::Fake;
    use crate::testutil;
    use std::time::{Duration, Instant};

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

    fn started(scope: Scope) -> (Arc<Fake>, testutil::FakeChild, Follower) {
        let fake = Fake::new(|_| testutil::ok(""));
        let child = fake.streams.child();
        let f = spawn(fake.clone(), scope, "ssh.service").unwrap();
        (fake, child, f)
    }

    #[test]
    fn a_bad_name_is_refused_and_nothing_is_started() {
        let fake = Fake::new(|_| testutil::ok(""));
        let _child = fake.streams.child();
        for bad in ["--follow", "web", "", "a;b.service"] {
            assert!(spawn(fake.clone(), Scope::System, bad).is_err(), "{bad}");
        }
        assert!(fake.streams.argvs.lock().unwrap().is_empty());
    }

    #[test]
    fn it_follows_the_last_500_lines_of_the_unit_and_shows_both_streams() {
        let (fake, child, f) = started(Scope::System);
        let ev = until(&f, |e| *e == Event::State(State::Following));
        assert_eq!(ev[0], Event::State(State::Connecting));
        assert_eq!(
            fake.streams.argvs.lock().unwrap()[0],
            [
                "journalctl",
                "-f",
                "-n",
                "500",
                "--no-pager",
                "-o",
                "short-iso",
                "-u",
                "ssh.service"
            ]
        );
        child.stdout("2026-12-22T10:00:00+0900 host ssh[1]: 한글 로그\npart".as_bytes());
        child.stderr(b"journalctl: warning\n");
        child.stdout(b"ial\n");
        child.end(Some(0));
        let ev = until(&f, |e| matches!(e, Event::State(State::Lost(_))));
        let text = data(&ev);
        assert!(text.contains("한글 로그\n"), "{text:?}");
        assert!(text.contains("journalctl: warning\n"), "{text:?}");
        assert!(text.contains("partial\n"), "{text:?}");
    }

    #[test]
    fn the_user_scope_follows_the_user_unit() {
        let (fake, _child, f) = started(Scope::User);
        until(&f, |e| *e == Event::State(State::Following));
        let argv = fake.streams.argvs.lock().unwrap()[0].clone();
        assert_eq!(argv[argv.len() - 2..], ["--user-unit", "ssh.service"]);
    }

    #[test]
    fn journalctl_failing_says_why_in_the_last_stderr_line() {
        let (_fake, child, f) = started(Scope::System);
        child.stderr(b"Hint: You are currently not seeing messages from other users.\n");
        child.end(Some(1));
        let ev = until(&f, |e| matches!(e, Event::State(State::Refused(_))));
        assert_eq!(
            ev.last(),
            Some(&Event::State(State::Refused(
                "Hint: You are currently not seeing messages from other users.".into()
            )))
        );
        // without a word: the exit code, naming the program
        let (_fake, child, f) = started(Scope::System);
        child.end(Some(3));
        let ev = until(&f, |e| matches!(e, Event::State(State::Refused(_))));
        match ev.last() {
            Some(Event::State(State::Refused(m))) => {
                assert!(m.contains("journalctl") && m.contains('3'), "{m}")
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_stream_that_cannot_start_is_a_refusal() {
        let fake = Fake::new(|_| testutil::ok(""));
        // no child queued: the transport says so
        let f = spawn(fake, Scope::System, "ssh.service").unwrap();
        let ev = until(&f, |e| matches!(e, Event::State(State::Refused(_))));
        assert_eq!(ev[0], Event::State(State::Connecting));
    }

    #[test]
    fn dropping_the_follower_kills_the_child() {
        let (_fake, child, f) = started(Scope::System);
        until(&f, |e| *e == Event::State(State::Following));
        drop(f);
        child.wait_killed();
    }
}
