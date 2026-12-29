//! Requests to the internet that reached nobody, counted over all running
//! hdir and their restarts (HDIR-491): after [`IN_A_ROW`] of them the person
//! is asked, once, whether this computer is to be in the offline mode.
//!
//! A worker that asked a public server of the internet says how it went
//! ([`NetFails::succeeded`], [`NetFails::failed`]) and carries what
//! [`NetFails::should_offer`] says to the app, whose `offer_offline_mode`
//! opens the question. One that succeeded takes back a question that has not
//! opened yet (`App::withdraw_offline_offer`). Not to be recorded: a server that may be one of the
//! person's own network, whose answer says nothing about the internet, and an
//! answer taken from a file.
//!
//! Everything here reads or writes a small file: worker threads only.

use crate::update::Ended;
use std::path::{Path, PathBuf};

/// So many failures one after the other bring the question.
pub const IN_A_ROW: u32 = 2;
/// Failures closer together than this are one: the same moment, seen by two
/// requests or two hdir.
pub const APART_SECS: u64 = 60;
/// So long has the hdir that took the question time to open it: when something
/// comes in between, maybe never, another one may ask.
pub const TAKEN_SECS: u64 = 120;
/// So long is a "no" good, and until something was reached: a laptop is not
/// asked on every trip.
pub const NO_SECS: u64 = 30 * 24 * 60 * 60;

/// Why a request failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failure {
    /// Nobody was reached: no name, no connection, no answer in time. Counts.
    NoAnswer,
    /// The server answered, only not with what was wanted (404, too many
    /// requests, something that cannot be read): there is an internet, which
    /// ends the row as a success does.
    Answered,
    /// It says nothing about the internet: it was never asked (no curl, killed
    /// by quitting or by the offline mode), or a certificate was refused
    /// (there is a network, and the clock or the certificate is to be put
    /// right). Neither counts nor ends the row.
    Unknown,
}

impl Failure {
    /// Why this curl, run with `--fail`, brought nothing.
    pub fn of_curl(ended: Ended) -> Failure {
        match ended {
            Ended::Late => Failure::NoAnswer,
            Ended::Code(Some(code)) => match code {
                // the curl of Windows says no TLS also for a certificate it
                // cannot look up, as behind a proxy that reads along
                35 if cfg!(windows) => Failure::Unknown,
                // proxy or host not found, not connected, timed out, no TLS,
                // nothing or no more came, a proxy that refuses to connect
                5 | 6 | 7 | 28 | 35 | 52 | 55 | 56 | 97 => Failure::NoAnswer,
                // sent on to an address without TLS, an HTTP error (22, and
                // those of HTTP/2), only a part, too many redirects, too long
                1 | 16 | 18 | 22 | 47 | 63 | 92 => Failure::Answered,
                _ => Failure::Unknown,
            },
            Ended::TooLong => Failure::Answered,
            Ended::NotStarted | Ended::Stopped | Ended::Code(None) | Ended::Unread => {
                Failure::Unknown
            }
        }
    }
}

/// What the person said to the question.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    Yes,
    No,
    Never,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Said {
    #[default]
    Nothing,
    /// One hdir is about to ask, since then.
    Taken(u64),
    /// No (or yes), then (Unix seconds); nothing was reached since.
    No(u64),
    /// The same, and something was reached since.
    NoAndReached(u64),
    Never,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct State {
    /// Failures in a row, not counted further than [`IN_A_ROW`].
    count: u32,
    /// When the last one was that counted.
    last: u64,
    said: Said,
}

impl State {
    fn read(path: &Path) -> State {
        use std::io::Read;
        let mut text = String::new();
        let read = std::fs::File::open(path).and_then(|f| f.take(200).read_to_string(&mut text));
        // (nothing kept, or nothing that can be read: from the beginning)
        (read.ok())
            .and_then(|_| State::parse(&text))
            .unwrap_or_default()
    }

    fn parse(text: &str) -> Option<State> {
        let mut words = text.split_ascii_whitespace();
        let count = words.next()?.parse().ok()?;
        let last = words.next()?.parse().ok()?;
        let said = words.next()?;
        let at = words.next()?.parse().ok()?;
        let said = match said {
            "-" => Said::Nothing,
            "taken" => Said::Taken(at),
            "no" => Said::No(at),
            "reached" => Said::NoAndReached(at),
            "never" => Said::Never,
            _ => return None,
        };
        Some(State { count, last, said })
    }

    fn line(self) -> String {
        let (said, at) = match self.said {
            Said::Nothing => ("-", 0),
            Said::Taken(at) => ("taken", at),
            Said::No(at) => ("no", at),
            Said::NoAndReached(at) => ("reached", at),
            Said::Never => ("never", 0),
        };
        format!("{} {} {said} {at}", self.count, self.last)
    }

    fn failed(mut self, now: u64) -> State {
        // (either way: a request that waited for its answer may have begun
        // before the last one that failed)
        let same = now.abs_diff(self.last) < APART_SECS;
        if self.count == 0 || !same {
            self.count = self.count.saturating_add(1).min(IN_A_ROW);
            self.last = now;
        }
        self
    }

    fn reached(mut self) -> State {
        self.count = 0;
        self.last = 0;
        if let Said::No(at) = self.said {
            self.said = Said::NoAndReached(at);
        }
        self
    }

    fn offers(self, now: u64) -> bool {
        let quiet = match self.said {
            Said::Nothing => false,
            Said::No(_) | Said::Never => true,
            // (either way: a clock that was years ahead is put right)
            Said::Taken(at) => now.abs_diff(at) < TAKEN_SECS,
            Said::NoAndReached(at) => now.abs_diff(at) < NO_SECS,
        };
        self.count >= IN_A_ROW && !quiet
    }
}

/// The counter; see the [module](self).
#[derive(Debug, Clone)]
pub struct NetFails {
    file: Option<PathBuf>,
    offline: bool,
}

impl NetFails {
    /// Kept in `file`; without one nothing is counted and nothing asked. In
    /// the offline mode (`offline`) neither.
    pub fn new(file: Option<PathBuf>, offline: bool) -> NetFails {
        NetFails { file, offline }
    }

    /// The file of this counter beside `state`, another one of the cache
    /// folder.
    pub fn file_beside(state: &Path) -> PathBuf {
        state.with_file_name("net-fails")
    }

    /// The server answered as it should.
    pub fn succeeded(&self) {
        self.change(State::reached);
    }

    /// A request made at `now` (Unix seconds) failed.
    pub fn failed(&self, why: Failure, now: u64) {
        match why {
            Failure::NoAnswer => self.change(|s| s.failed(now)),
            Failure::Answered => self.change(State::reached),
            Failure::Unknown => {}
        }
    }

    /// Whether the person is to be asked.
    pub fn should_offer(&self, now: u64) -> bool {
        (self.file()).is_some_and(|f| State::read(f).offers(now))
    }

    /// Just before the question opens: `true` for one of the hdir that want
    /// to ask, for [`TAKEN_SECS`]. When it is open: [`NetFails::asked`].
    pub fn take_offer(&self, now: u64) -> bool {
        self.file().is_some_and(|file| {
            crate::update::alone(file, || {
                let s = State::read(file);
                let said = Said::Taken(now);
                // (where it cannot be kept, each hdir would ask at each check)
                s.offers(now)
                    && crate::update::write_line(file, &State { said, ..s }.line()).is_ok()
            })
        })
    }

    /// The question is open. Whatever becomes of it, it is a "no" until
    /// [`NetFails::answered`] says something else.
    pub fn asked(&self, now: u64) {
        self.answered(Answer::No, now);
    }

    pub fn answered(&self, answer: Answer, now: u64) {
        let said = match answer {
            Answer::Yes | Answer::No => Said::No(now),
            Answer::Never => Said::Never,
        };
        self.change(|s| State { said, ..s });
    }

    fn file(&self) -> Option<&Path> {
        self.file.as_deref().filter(|_| !self.offline)
    }

    /// Best effort: what cannot be kept is not counted.
    fn change(&self, change: impl Fn(State) -> State) {
        let Some(file) = self.file() else {
            return;
        };
        // (most of the time there is nothing to change, nor to lock)
        let s = State::read(file);
        if change(s) == s {
            return;
        }
        crate::update::alone(file, || {
            let s = State::read(file);
            let next = change(s);
            if next != s {
                let _ = crate::update::write_line(file, &next.line());
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: u64 = 1_000_000;
    const DAY: u64 = 86_400;

    fn counter(dir: &tempfile::TempDir) -> NetFails {
        NetFails::new(Some(dir.path().join("캐시 x").join("net-fails")), false)
    }

    /// Two failures, the second at `now`.
    fn twice(c: &NetFails, now: u64) {
        c.failed(Failure::NoAnswer, now - 900);
        c.failed(Failure::NoAnswer, now);
    }

    #[test]
    fn two_failures_in_a_row_bring_the_question() {
        let d = tempfile::tempdir().unwrap();
        let c = counter(&d);
        assert!(!c.should_offer(T));
        c.failed(Failure::NoAnswer, T);
        assert!(!c.should_offer(T));
        // (the next start, another program)
        let c = counter(&d);
        c.failed(Failure::NoAnswer, T + APART_SECS);
        assert!(c.should_offer(T + APART_SECS));
    }

    #[test]
    fn what_was_reached_ends_the_row() {
        for reached in [NetFails::succeeded as fn(&NetFails), |c: &NetFails| {
            c.failed(Failure::Answered, T + 100)
        }] {
            let d = tempfile::tempdir().unwrap();
            let c = counter(&d);
            c.failed(Failure::NoAnswer, T);
            reached(&c);
            c.failed(Failure::NoAnswer, T + 900);
            assert!(!c.should_offer(T + 900));
            c.failed(Failure::NoAnswer, T + 1_800);
            assert!(c.should_offer(T + 1_800));
        }
    }

    #[test]
    fn what_says_nothing_about_the_internet_changes_nothing() {
        let d = tempfile::tempdir().unwrap();
        let c = counter(&d);
        c.failed(Failure::NoAnswer, T);
        for i in 1..5 {
            c.failed(Failure::Unknown, T + i * 900);
        }
        assert!(!c.should_offer(T + 9_000));
        c.failed(Failure::NoAnswer, T + 9_000);
        assert!(c.should_offer(T + 9_000));
    }

    #[test]
    fn failures_of_one_minute_are_one() {
        let d = tempfile::tempdir().unwrap();
        let c = counter(&d);
        for s in [0, 1, 30, APART_SECS - 1] {
            c.failed(Failure::NoAnswer, T + s);
        }
        assert!(!c.should_offer(T + APART_SECS));
        // one that waited for its answer, begun before the others
        c.failed(Failure::NoAnswer, T - 13);
        assert!(!c.should_offer(T));
        // the clock went back: another moment
        c.failed(Failure::NoAnswer, T - DAY);
        assert!(c.should_offer(T - DAY));
    }

    #[test]
    fn in_the_offline_mode_nothing_is_counted_or_asked() {
        let d = tempfile::tempdir().unwrap();
        let (on, off) = (counter(&d), NetFails::new(counter(&d).file, true));
        twice(&off, T);
        assert!(!d.path().join("캐시 x").exists());
        twice(&on, T);
        assert!(on.should_offer(T) && !off.should_offer(T) && !off.take_offer(T));
        off.succeeded();
        assert!(on.should_offer(T));
        // and without a file
        let none = NetFails::new(None, false);
        twice(&none, T);
        assert!(!none.should_offer(T) && !none.take_offer(T));
    }

    #[test]
    fn one_of_the_hdir_that_run_asks() {
        let d = tempfile::tempdir().unwrap();
        let (a, b) = (counter(&d), counter(&d));
        assert!(!a.take_offer(T));
        twice(&a, T);
        assert!(a.should_offer(T) && b.should_offer(T));
        assert!(b.take_offer(T));
        assert!(!a.take_offer(T) && !a.should_offer(T));
        // it did not come to it: another one may
        let later = T + TAKEN_SECS;
        assert!(!a.take_offer(later - 1) && a.take_offer(later));
        a.asked(later);
        assert!(!b.take_offer(later + 9 * TAKEN_SECS));
    }

    #[test]
    fn a_no_of_a_clock_that_was_years_ahead_does_not_last_as_long() {
        let d = tempfile::tempdir().unwrap();
        let c = counter(&d);
        twice(&c, T + 9_000 * DAY);
        c.asked(T + 9_000 * DAY);
        c.succeeded();
        twice(&c, T);
        assert!(c.should_offer(T));
    }

    /// Until something is reached, and then for a month.
    #[test]
    fn a_no_is_not_asked_about_again_soon() {
        for answer in [Answer::No, Answer::Yes] {
            let d = tempfile::tempdir().unwrap();
            let c = counter(&d);
            twice(&c, T);
            c.answered(answer, T);
            twice(&c, T + 400 * DAY);
            assert!(!c.should_offer(T + 400 * DAY), "nothing was reached");
            c.answered(answer, T);
            c.succeeded();
            twice(&c, T + NO_SECS - 1);
            assert!(!c.should_offer(T + NO_SECS - 1), "the next trip");
            c.succeeded();
            assert!(!c.should_offer(T + NO_SECS));
            twice(&c, T + NO_SECS);
            assert!(c.should_offer(T + NO_SECS));
        }
    }

    #[test]
    fn never_stays() {
        let d = tempfile::tempdir().unwrap();
        let c = counter(&d);
        twice(&c, T);
        c.answered(Answer::Never, T);
        c.succeeded();
        twice(&c, T + 4_000 * DAY);
        assert!(!c.should_offer(T + 4_000 * DAY));
    }

    #[test]
    fn a_success_with_nothing_kept_writes_nothing() {
        let d = tempfile::tempdir().unwrap();
        counter(&d).succeeded();
        assert!(!d.path().join("캐시 x").exists());
    }

    #[test]
    fn a_file_that_cannot_be_read_counts_from_the_beginning() {
        let d = tempfile::tempdir().unwrap();
        let c = counter(&d);
        let file = c.file.clone().unwrap();
        std::fs::create_dir(file.parent().unwrap()).unwrap();
        for text in ["", "2", "2 1 maybe 0", "x 1 - 0", "2 1 never", "\u{0}\u{1}"] {
            std::fs::write(&file, text).unwrap();
            assert!(!c.should_offer(T), "{text:?}");
            c.failed(Failure::NoAnswer, T);
            let kept = std::fs::read_to_string(&file).unwrap();
            assert_eq!(kept.trim_end(), format!("1 {T} - 0"), "{text:?}");
        }
    }

    #[test]
    fn what_curl_says_is_sorted() {
        use Failure::*;
        for (ended, want) in [
            (Ended::Code(Some(6)), NoAnswer),
            (Ended::Code(Some(7)), NoAnswer),
            (Ended::Code(Some(28)), NoAnswer),
            (
                Ended::Code(Some(35)),
                if cfg!(windows) { Unknown } else { NoAnswer },
            ),
            // a proxy that does not let it through
            (Ended::Code(Some(56)), NoAnswer),
            (Ended::Late, NoAnswer),
            (Ended::Code(Some(22)), Answered),
            (Ended::Code(Some(63)), Answered),
            (Ended::Code(Some(1)), Answered),
            (Ended::Code(Some(18)), Answered),
            (Ended::Code(Some(92)), Answered),
            (Ended::TooLong, Answered),
            // a certificate, an option it does not know, a signal
            (Ended::Code(Some(60)), Unknown),
            (Ended::Code(Some(2)), Unknown),
            (Ended::Code(None), Unknown),
            (Ended::NotStarted, Unknown),
            (Ended::Stopped, Unknown),
            (Ended::Unread, Unknown),
        ] {
            assert_eq!(Failure::of_curl(ended), want, "{ended:?}");
        }
    }
}
