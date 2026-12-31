//! How busy a server is, beside its name in front of the Classic F-key bar
//! (HDIR-563). Every look is a command on the server, so there is one a
//! minute, and only while its panel is the active one and on the screen.
//!
//! The numbers stand without the dots: something that turns would look as if
//! it was measured now.

use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use crate::monitor_remote::{self, CloseGuard, Raw};
use crate::session::RemoteSession;
use crate::top_load::{Load, LoadStyle, TopLoad};

/// How often a server is asked.
pub const EVERY: Duration = Duration::from_secs(60);
/// The use of a processor is what lies between two answers: the second one
/// comes soon, so that the first number does not take a minute.
const SECOND: Duration = Duration::from_secs(3);
/// How long one answer may take.
const LIMIT: Duration = Duration::from_secs(10);

/// What came of asking.
enum Answer {
    Numbers(Box<Raw>),
    /// Not this time: the next look tries again.
    Later,
    /// This server does not tell.
    Never,
}

/// The load of one server while it is connected.
pub struct ServerLoad {
    session: Weak<RemoteSession>,
    top: TopLoad,
    /// Not: this server does not say, and nothing is shown.
    tells: bool,
    asked: Option<Receiver<Answer>>,
    last: Option<(Raw, Instant)>,
    /// The second answer was asked for soon; not again before a number came.
    hurried: bool,
    /// It has answered with numbers.
    told: bool,
    /// When it is asked next; none: at once.
    due: Option<Instant>,
    /// Stops what runs when this goes.
    closed: CloseGuard,
}

impl ServerLoad {
    /// `None` for a server that is not asked: one without a shell, and one
    /// where every command would be a login of its own (hdir on Windows,
    /// where ssh shares no connection).
    pub fn of(session: &Arc<RemoteSession>) -> Option<ServerLoad> {
        if session.is_sftp() || !crate::remote::uses_master(&session.target) {
            return None;
        }
        let mut top = TopLoad::default();
        // (asked only once its cell has found room in a picture)
        top.end_picture();
        Some(ServerLoad {
            session: Arc::downgrade(session),
            top,
            tells: true,
            asked: None,
            last: None,
            hurried: false,
            told: false,
            due: None,
            closed: CloseGuard::new(),
        })
    }

    pub fn is_of(&self, session: &Arc<RemoteSession>) -> bool {
        std::ptr::eq(self.session.as_ptr(), Arc::as_ptr(session))
    }

    /// Its connection is still somebody's.
    pub fn is_needed(&self) -> bool {
        self.session.strong_count() > 0
    }

    /// An answer is under way.
    #[cfg(all(test, unix))]
    pub(crate) fn waits(&self) -> bool {
        self.asked.is_some()
    }

    /// The cell, if there is something to show.
    pub fn cell(&self, style: LoadStyle) -> Option<(&TopLoad, LoadStyle)> {
        (self.tells && style != LoadStyle::Off).then_some((&self.top, LoadStyle::Numbers))
    }

    pub(crate) fn rest(&mut self, rests: bool) {
        self.top.rest(rests);
    }

    pub(crate) fn end_picture(&mut self) {
        self.top.end_picture();
    }

    /// Take an answer that came and ask again when it is time; true when the
    /// picture has to be drawn again (`still`: [`TopLoad::tick`]). `alive` is
    /// held by the thread that asks.
    pub(crate) fn tick(
        &mut self,
        now: Instant,
        style: LoadStyle,
        still: bool,
        alive: &Arc<()>,
    ) -> bool {
        let before = (self.top.numbers(), self.tells);
        let connected = self.session.upgrade().is_some_and(|s| s.is_alive());
        match self.asked.as_ref().map(Receiver::try_recv) {
            Some(Err(TryRecvError::Empty)) | None => {}
            Some(answer) => {
                self.asked = None;
                self.take(answer.unwrap_or(Answer::Later), now);
            }
        }
        let shown = style != LoadStyle::Off && self.top.pictured();
        // (after a look at another panel the last answer counts for two rounds)
        let old = |(_, at): &(Raw, Instant)| now.saturating_duration_since(*at) > EVERY * 2;
        if !connected {
            // (asked at once when it is back, whatever it said before)
            (self.due, self.tells, self.told) = (None, true, false);
            self.start_over();
        } else if self.top.rests() {
            // (asked at once when somebody is back)
            self.due = None;
            self.start_over();
        } else if self.last.as_ref().is_some_and(old) {
            self.start_over();
        }
        let measures = shown && self.top.measures();
        let wanted = connected && measures && self.tells && self.asked.is_none();
        if wanted && self.due.is_none_or(|due| now >= due) {
            self.ask(now, alive);
        }
        shown && !still && before != (self.top.numbers(), self.tells)
    }

    fn start_over(&mut self) {
        (self.last, self.hurried) = (None, false);
        self.top.forget();
    }

    fn take(&mut self, answer: Answer, now: Instant) {
        self.due = Some(now + EVERY);
        let raw = match answer {
            Answer::Numbers(raw) => *raw,
            // (one that told before has too much to do now)
            Answer::Never if !self.told => {
                self.tells = false;
                return;
            }
            Answer::Later | Answer::Never => return self.start_over(),
        };
        self.told = true;
        match monitor_remote::cpu_between(&raw, self.last.as_ref().map(|(raw, _)| raw)) {
            Some(cpu) => {
                self.hurried = false;
                let mem = (raw.mem_used as f64 * 100.0 / raw.mem_total.max(1) as f64) as f32;
                self.top.take(Load { cpu, mem });
            }
            None if !self.hurried => {
                self.hurried = true;
                self.due = Some(now + SECOND);
            }
            None => {}
        }
        self.last = Some((raw, now));
    }

    fn ask(&mut self, now: Instant, alive: &Arc<()>) {
        let Some(session) = self.session.upgrade() else {
            return;
        };
        // (whatever comes of it, not again before that)
        self.due = Some(now + EVERY);
        let (tx, rx) = channel();
        let (closed, alive) = (self.closed.flag(), Arc::clone(alive));
        let spawned = std::thread::Builder::new()
            .name("hdir-server-load".into())
            .spawn(move || {
                let _alive = alive;
                let _ = tx.send(look(&session, &closed));
            });
        self.asked = spawned.is_ok().then_some(rx);
    }
}

/// Ask once. Blocks: a worker only.
fn look(session: &Arc<RemoteSession>, closed: &AtomicBool) -> Answer {
    // (without it ssh would log in: once a minute, and where a password is
    // asked for in vain. What ends in the moment after this is one try.)
    if !session.is_shared_now() {
        return Answer::Later;
    }
    let cmd = monitor_remote::load_cmd(&session.os);
    let out = match monitor_remote::run_bounded(session, &cmd, closed, LIMIT) {
        Ok(out) => out,
        Err(_) => return Answer::Later,
    };
    match monitor_remote::parse_sample(&out.stdout, false) {
        Ok(raw) if raw.mem_total > 0 && (!raw.cpu.is_empty() || raw.cpu_hint.is_some()) => {
            Answer::Numbers(Box::new(raw))
        }
        _ => Answer::Never,
    }
}

#[cfg(test)]
mod tests;
