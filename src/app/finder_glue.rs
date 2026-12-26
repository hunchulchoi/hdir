//! HDIR-399: a move to the trash that waits long for the Finder says so, and
//! can then be cancelled.

use super::*;
use crate::job_window::Face;
use crate::trash::Watch;

/// How long the Finder may take before it is said.
const SLOW: Duration = Duration::from_secs(4);

pub(super) struct FinderRun {
    id: JobId,
    watch: Arc<Watch>,
    /// The call that waits, and when it was first seen.
    since: Option<(usize, Instant)>,
    /// That call has waited long.
    slow: bool,
    /// One call has: the cancel stays, for what would be asked next.
    offered: bool,
}

impl App {
    /// Job `id` moves to the trash, telling and asked through `watch`.
    pub(super) fn watch_finder(&mut self, id: JobId, watch: Arc<Watch>) {
        self.finder = Some(FinderRun {
            id,
            watch,
            since: None,
            slow: false,
            offered: false,
        });
    }

    /// Time the call that waits; true when the screen changed.
    pub(super) fn tick_finder(&mut self) -> bool {
        let now = (self.mono)();
        let Some(run) = self.finder.as_mut() else {
            return false;
        };
        let call = run.watch.unanswered();
        if call != run.since.map(|(call, _)| call) {
            run.since = call.map(|call| (call, now));
        }
        let slow = run
            .since
            .is_some_and(|(_, at)| now.saturating_duration_since(at) >= SLOW);
        run.offered |= slow;
        std::mem::replace(&mut run.slow, slow) != slow
    }

    /// The run of job `id`, once its cancel is offered.
    fn offered_run(&self, id: JobId) -> Option<&FinderRun> {
        self.finder.as_ref().filter(|r| r.offered && r.id == id)
    }

    pub(super) fn finder_offered(&self, id: JobId) -> bool {
        self.offered_run(id).is_some()
    }

    /// For the quit window: may job `id` be cancelled, and has it been?
    pub(super) fn finder_blocker(&self, id: JobId) -> Option<bool> {
        self.offered_run(id).map(|r| r.watch.cancelled())
    }

    pub(super) fn finder_face(&self, id: JobId, face: &mut Face) {
        let Some(run) = self.finder.as_ref().filter(|r| r.id == id) else {
            return;
        };
        if run.offered && run.watch.cancelled() {
            face.cancelling = true;
        } else if run.slow {
            let note = crate::i18n::t(
                "Finder의 답을 기다리는 중 · Finder가 띄운 창(암호·오류)이 가려져 있을 수 있음",
                "Waiting for the Finder · a box of its own (password, error) may be hidden behind this window",
            );
            face.note = Some(note.to_string());
        }
    }

    /// Cancel the move when `id` is its job and it is offered; false when not.
    pub(super) fn cancel_finder(&mut self, id: JobId) -> bool {
        let Some(run) = self.offered_run(id) else {
            return false;
        };
        run.watch.cancel();
        self.status = Some(crate::i18n::t("취소 중…", "Cancelling…").into());
        true
    }

    /// Cancel all: the move too, if it may be.
    pub(super) fn stop_finder(&self) {
        if let Some(run) = self.finder.as_ref().filter(|r| r.offered) {
            run.watch.cancel();
        }
    }

    /// The move is over; true when the Finder was cut off.
    pub(super) fn end_finder(&mut self) -> bool {
        (self.finder.take()).is_some_and(|r| r.offered && r.watch.cancelled())
    }
}
