//! HDIR-399, HDIR-410: a move to the trash that waits long for the Finder says
//! so, and can then be cancelled: a delete, the sources of a move to a server,
//! and what is discarded in the Git pane.

use super::*;
use crate::job_window::Face;
use crate::trash::Watch;

/// How long the Finder may take before it is said.
const SLOW: Duration = Duration::from_secs(4);

/// Times what waits for the Finder.
pub struct FinderWait {
    watch: Arc<Watch>,
    /// The call that waits, and when it was first seen.
    since: Option<(usize, Instant)>,
    /// That call has waited long.
    slow: bool,
    /// One call has: the cancel stays, for what would be asked next.
    offered: bool,
}

impl FinderWait {
    pub(super) fn new(watch: Arc<Watch>) -> Self {
        Self {
            watch,
            since: None,
            slow: false,
            offered: false,
        }
    }

    /// Time the call that waits, and end it once it is slow and cancelled;
    /// true when what is said of it changed.
    fn tick(&mut self, now: Instant) -> bool {
        let call = self.watch.unanswered();
        if call != self.since.map(|(call, _)| call) {
            self.since = call.map(|call| (call, now));
        }
        let slow = self
            .since
            .is_some_and(|(_, at)| now.saturating_duration_since(at) >= SLOW);
        self.offered |= slow;
        if slow && self.watch.cancelled() {
            self.watch.cut();
        }
        std::mem::replace(&mut self.slow, slow) != slow
    }

    /// The same for work that has a stop of its own.
    pub(super) fn tick_stoppable(&mut self, now: Instant, stopping: bool) -> bool {
        if stopping {
            self.watch.cancel();
        }
        self.tick(now)
    }

    pub(super) fn watch(&self) -> &Watch {
        &self.watch
    }

    pub(super) fn is_slow(&self) -> bool {
        self.slow && !self.watch.cancelled()
    }
}

fn waiting_note() -> &'static str {
    crate::i18n::t(
        "Finder의 답을 기다리는 중 · Finder가 띄운 창(암호·오류)이 가려져 있을 수 있음",
        "Waiting for the Finder · a box of its own (password, error) may be hidden behind this window",
    )
}

/// How a move ended.
pub(super) struct FinderEnd {
    /// Some of it may not have been started.
    pub(super) cancelled: bool,
    /// What to add when the Finder was cut off.
    pub(super) box_note: String,
}

/// A delete that runs.
pub(super) struct FinderRun {
    id: JobId,
    wait: FinderWait,
}

impl App {
    /// Job `id` moves to the trash, telling and asked through `watch`.
    pub(super) fn watch_finder(&mut self, id: JobId, watch: Arc<Watch>) {
        self.finder = Some(FinderRun {
            id,
            wait: FinderWait::new(watch),
        });
    }

    /// Time the calls that wait; true when the screen changed.
    pub(super) fn tick_finder(&mut self) -> bool {
        let now = (self.mono)();
        let run = self.finder.as_mut().is_some_and(|r| r.wait.tick(now));
        let job = self.job.as_mut();
        let job = job.is_some_and(|j| j.finder.tick_stoppable(now, j.cancelling));
        let undo = self.tick_undo_wait(now);
        job || run || undo
    }

    /// The same of the undo of a record. It has no window: the status line
    /// tells of the wait, and when it is over.
    fn tick_undo_wait(&mut self, now: Instant) -> bool {
        let Some((_, wait)) = self.journal_run.as_mut() else {
            return false;
        };
        if !wait.tick(now) || wait.watch.cancelled() {
            return false;
        }
        let note = match wait.slow {
            true => waiting_note(),
            false => journal_undo_glue::undoing(),
        };
        self.status = Some(note.into());
        true
    }

    /// The run of job `id`, once its cancel is offered.
    fn offered_run(&self, id: JobId) -> Option<&FinderRun> {
        self.finder
            .as_ref()
            .filter(|r| r.wait.offered && r.id == id)
    }

    pub(super) fn finder_offered(&self, id: JobId) -> bool {
        self.offered_run(id).is_some()
    }

    /// For the quit window: may job `id` be cancelled, and has it been?
    pub(super) fn finder_blocker(&self, id: JobId) -> Option<bool> {
        self.offered_run(id).map(|r| r.wait.watch.cancelled())
    }

    pub(super) fn finder_face(&self, id: JobId, face: &mut Face) {
        let run = self.finder.as_ref().filter(|r| r.id == id);
        let job = self.job.as_ref().filter(|j| j.id == id);
        let Some(wait) = run.map(|r| &r.wait).or(job.map(|j| &j.finder)) else {
            return;
        };
        if wait.offered && wait.watch.cancelled() {
            face.cancelling = true;
        } else if wait.slow {
            face.note = Some(waiting_note().to_string());
        }
    }

    /// Cancel the move when `id` is its job and it is offered; false when not.
    pub(super) fn cancel_finder(&mut self, id: JobId) -> bool {
        let Some(run) = self.offered_run(id) else {
            return false;
        };
        run.wait.watch.cancel();
        self.status = Some(crate::i18n::t("취소 중…", "Cancelling…").into());
        true
    }

    /// Cancel all: the move too, if it may be.
    pub(super) fn stop_finder(&self) {
        if let Some(run) = self.finder.as_ref().filter(|r| r.wait.offered) {
            run.wait.watch.cancel();
        }
    }

    /// hdir ends: nothing more is asked for, whether a cancel was offered or
    /// not.
    pub(super) fn quit_finder(&self) {
        if let Some(run) = &self.finder {
            run.wait.watch.cancel();
        }
    }

    /// The last moment before hdir is gone. Left alone, the Finder could
    /// still move what was reported as not moved.
    pub(super) fn cut_finder(&self) {
        if let Some(run) = &self.finder {
            run.wait.watch.cut();
        }
        if let Some((_, undo)) = &self.journal_run {
            undo.watch.cut();
        }
    }

    /// The move is over.
    pub(super) fn end_finder(&mut self) -> FinderEnd {
        let watch = self.finder.take().map(|r| r.wait.watch);
        FinderEnd {
            cancelled: watch.as_ref().is_some_and(|w| w.cancelled()),
            box_note: watch.map(|w| w.box_note()).unwrap_or_default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The first of many sources was slow: a stop still lets the next answer.
    #[test]
    fn a_stop_cuts_off_only_the_call_that_is_slow() {
        let watch = Arc::new(Watch::default());
        let mut wait = FinderWait::new(Arc::clone(&watch));
        let start = Instant::now();
        watch.asking(|| {
            wait.tick_stoppable(start, false);
            assert!(wait.tick_stoppable(start + SLOW, false) && wait.is_slow());
        });
        wait.tick_stoppable(start + SLOW, false);
        watch.asking(|| {
            wait.tick_stoppable(start + 2 * SLOW, true);
            assert!(watch.cancelled() && !watch.is_cut());
            wait.tick_stoppable(start + 3 * SLOW, true);
            assert!(watch.is_cut());
        });
    }
}
