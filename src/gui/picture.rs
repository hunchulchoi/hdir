//! Is the window showing a picture? Softbuffer can fail while the window is
//! resized, hidden or the display is going away. The window code reports each
//! frame here and gets back what to do. Pure, so the policy is tested.

use std::time::{Duration, Instant};

/// Frames in a row that could not be shown before the GUI stops with an error.
pub const MAX_FAILURES: u32 = 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Nothing to do.
    Nothing,
    /// Draw again after [`Picture::retry_delay`].
    Retry,
    /// Stop with an error: the window will not come back.
    GiveUp,
}

#[derive(Debug, Default)]
pub struct Picture {
    failures: u32,
}

impl Picture {
    /// A frame reached the screen.
    pub fn shown(&mut self) {
        self.failures = 0;
    }

    /// A frame could not be shown.
    pub fn failed(&mut self) -> Action {
        self.failures = self.failures.saturating_add(1);
        if self.failures >= MAX_FAILURES {
            Action::GiveUp
        } else {
            Action::Retry
        }
    }

    /// Keys only reach the app while the window shows a working picture, so
    /// nothing happens to files that the user cannot see.
    pub fn accepts_input(&self) -> bool {
        self.failures == 0
    }

    /// How long to wait before the next try: doubles from 50 ms, at most 1 s.
    pub fn retry_delay(&self) -> Duration {
        match self.failures {
            0 => Duration::ZERO,
            n => Duration::from_millis(50u64 << (n - 1).min(5)).min(Duration::from_secs(1)),
        }
    }
}

/// What to do with a `RedrawRequested` from the window system.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Plan {
    /// Draw nothing now.
    Skip,
    /// Draw; `full` sends every pixel, otherwise only what changed.
    Draw { full: bool },
}

/// What a close request means.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Close {
    /// Ask "quit?"; `restore` when the window is minimized and must be
    /// brought back so the question can be seen.
    Ask { restore: bool },
    /// No working picture: nobody can see a question, just close.
    Exit,
}

/// When the window redraws: every decision the window code carries out.
#[derive(Debug)]
pub struct Redraws {
    picture: Picture,
    dirty: bool,
    minimized: bool,
    full: bool,
    asked: bool,
    system_try: bool,
    retry_at: Option<Instant>,
}

impl Default for Redraws {
    fn default() -> Self {
        Self::new()
    }
}

impl Redraws {
    pub fn new() -> Self {
        Self {
            picture: Picture::default(),
            dirty: true,
            minimized: false,
            full: true,
            asked: false,
            system_try: false,
            retry_at: None,
        }
    }

    /// The app has something new to show.
    pub fn changed(&mut self) {
        self.dirty = true;
    }

    /// The window size changed; `can_draw` is false while it is minimized.
    pub fn resized(&mut self, can_draw: bool) {
        self.dirty = true;
        self.minimized = !can_draw;
        self.full = true;
    }

    /// The system may have thrown the picture away (the window was uncovered).
    pub fn uncovered(&mut self) {
        self.dirty = true;
        self.full = true;
    }

    /// Whether to call `request_redraw` now (once per wake-up).
    pub fn should_request(&mut self, now: Instant) -> bool {
        let due = self.retry_at.is_none_or(|t| now >= t);
        let want = self.dirty && !self.minimized && due;
        self.asked |= want;
        want
    }

    /// A `RedrawRequested` arrived.
    pub fn begin(&mut self, now: Instant, can_draw: bool) -> Plan {
        let ours = std::mem::take(&mut self.asked);
        if !can_draw {
            // minimized: nothing to draw into; everything is drawn on restore
            self.minimized = true;
            return Plan::Skip;
        }
        if self.minimized {
            self.minimized = false;
            self.full = true;
        }
        if !ours {
            if self.retry_at.is_some_and(|t| now < t) {
                return Plan::Skip; // the retry will draw
            }
            // the system wants the picture: it may have lost it
            self.full = true;
        }
        self.system_try = !ours;
        Plan::Draw { full: self.full }
    }

    /// The frame reached the screen.
    pub fn shown(&mut self) {
        self.picture.shown();
        self.dirty = false;
        self.full = false;
        self.retry_at = None;
    }

    /// The frame could not be shown.
    pub fn failed(&mut self, now: Instant) -> Action {
        self.dirty = true;
        self.full = true;
        let action = if self.system_try {
            // the system's own repaint is not the app's fault: retry, never give up
            Action::Retry
        } else {
            self.picture.failed()
        };
        let delay = self.picture.retry_delay().max(Duration::from_millis(50));
        self.retry_at = Some(now + delay);
        action
    }

    /// When to wake up next: the tick, or an earlier retry.
    pub fn wake(&self, now: Instant, next_tick: Instant) -> Instant {
        if self.minimized {
            return next_tick; // nothing can be drawn: only the tick matters
        }
        self.retry_at
            .filter(|&t| t > now)
            .map_or(next_tick, |t| t.min(next_tick))
    }

    /// The close button was pressed; `window_minimized` is what the window
    /// system says (X11 and macOS may not send a resize when minimizing).
    pub fn close(&mut self, window_minimized: bool) -> Close {
        if !self.picture.accepts_input() {
            return Close::Exit;
        }
        self.dirty = true;
        Close::Ask {
            restore: self.minimized || window_minimized,
        }
    }

    pub fn accepts_input(&self) -> bool {
        self.picture.accepts_input()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fresh_window_takes_keys_because_the_first_draw_is_coming() {
        assert!(Picture::default().accepts_input());
    }

    #[test]
    fn a_failed_frame_blocks_keys_until_one_gets_through() {
        let mut p = Picture::default();
        assert_eq!(p.failed(), Action::Retry);
        assert!(!p.accepts_input());
        assert_eq!(p.failed(), Action::Retry);
        p.shown();
        assert!(p.accepts_input());
        assert_eq!(p.retry_delay(), Duration::ZERO);
    }

    #[test]
    fn it_gives_up_after_too_many_failures_in_a_row() {
        let mut p = Picture::default();
        for _ in 1..MAX_FAILURES {
            assert_eq!(p.failed(), Action::Retry);
        }
        assert_eq!(p.failed(), Action::GiveUp);
    }

    #[test]
    fn a_good_frame_starts_the_count_again() {
        let mut p = Picture::default();
        for _ in 1..MAX_FAILURES {
            p.failed();
        }
        p.shown();
        assert_eq!(p.failed(), Action::Retry);
    }

    #[test]
    fn the_retry_delay_doubles_up_to_a_second() {
        let mut p = Picture::default();
        let mut delays = Vec::new();
        for _ in 0..8 {
            p.failed();
            delays.push(p.retry_delay().as_millis());
        }
        assert_eq!(delays, [50, 100, 200, 400, 800, 1000, 1000, 1000]);
    }

    mod redraws {
        use super::super::*;

        fn t0() -> Instant {
            Instant::now()
        }

        fn at(base: Instant, ms: u64) -> Instant {
            base + Duration::from_millis(ms)
        }

        /// A window that has shown its first frame.
        fn shown_once(now: Instant) -> Redraws {
            let mut r = Redraws::new();
            assert!(r.should_request(now));
            assert_eq!(r.begin(now, true), Plan::Draw { full: true });
            r.shown();
            r
        }

        #[test]
        fn the_first_frame_is_full_and_then_nothing_is_asked_for() {
            let now = t0();
            let mut r = shown_once(now);
            assert!(!r.should_request(now), "nothing changed");
            r.changed();
            assert!(r.should_request(now));
            assert_eq!(r.begin(now, true), Plan::Draw { full: false });
        }

        #[test]
        fn a_minimized_dirty_window_asks_for_nothing_and_wakes_only_for_the_tick() {
            let now = t0();
            let mut r = shown_once(now);
            r.resized(false);
            r.changed();
            for i in 0..5 {
                assert!(
                    !r.should_request(at(now, i * 50)),
                    "no request while minimized"
                );
            }
            let tick = at(now, 50);
            assert_eq!(r.wake(now, tick), tick);
            // even with a retry pending, only the tick wakes it
            assert_eq!(r.begin(now, false), Plan::Skip);
            assert_eq!(r.wake(at(now, 10), tick), tick);
        }

        #[test]
        fn restoring_redraws_everything() {
            let now = t0();
            let mut r = shown_once(now);
            r.resized(false);
            r.changed();
            r.resized(true);
            assert!(r.should_request(now));
            assert_eq!(r.begin(now, true), Plan::Draw { full: true });
            r.shown();
            r.changed();
            assert!(r.should_request(now));
            assert_eq!(r.begin(now, true), Plan::Draw { full: false });
        }

        #[test]
        fn restoring_without_a_resize_event_is_noticed_too() {
            let now = t0();
            let mut r = shown_once(now);
            assert_eq!(r.begin(now, false), Plan::Skip);
            r.changed();
            assert_eq!(r.begin(now, true), Plan::Draw { full: true });
        }

        #[test]
        fn a_redraw_the_system_asked_for_is_full() {
            let now = t0();
            let mut r = shown_once(now);
            assert_eq!(
                r.begin(now, true),
                Plan::Draw { full: true },
                "nobody asked"
            );
            r.shown();
            // we asked, and the app changed: partial
            r.changed();
            assert!(r.should_request(now));
            assert_eq!(r.begin(now, true), Plan::Draw { full: false });
            r.shown();
            // the window system says the window was uncovered
            r.uncovered();
            assert!(r.should_request(now));
            assert_eq!(r.begin(now, true), Plan::Draw { full: true });
        }

        #[test]
        fn a_failed_frame_is_retried_after_a_delay_and_blocks_keys() {
            let now = t0();
            let mut r = shown_once(now);
            r.changed();
            assert!(r.should_request(now));
            r.begin(now, true);
            assert_eq!(r.failed(now), Action::Retry);
            assert!(!r.accepts_input());
            assert!(!r.should_request(at(now, 10)), "wait for the delay");
            assert_eq!(r.wake(at(now, 10), at(now, 500)), at(now, 50));
            assert!(r.should_request(at(now, 50)));
            r.begin(at(now, 50), true);
            r.shown();
            assert!(r.accepts_input());
            assert!(!r.should_request(at(now, 60)));
        }

        #[test]
        fn a_failure_of_a_redraw_the_system_asked_for_is_retried_but_not_counted() {
            let now = t0();
            let mut r = shown_once(now);
            // nobody asked: the system did
            assert_eq!(r.begin(now, true), Plan::Draw { full: true });
            assert_eq!(r.failed(now), Action::Retry);
            assert!(r.accepts_input(), "not counted: keys still work");
            assert!(!r.should_request(now), "waits");
            // a system redraw during the wait is not attempted
            assert_eq!(r.begin(at(now, 10), true), Plan::Skip);
            assert!(r.should_request(at(now, 50)), "but is retried: dirty again");
            r.begin(at(now, 50), true);
            r.shown();
            // however often it fails, it never gives up
            for i in 0..(MAX_FAILURES * 2) as u64 {
                let t = at(now, 1000 * (i + 1));
                assert_eq!(r.begin(t, true), Plan::Draw { full: true });
                assert_eq!(r.failed(t), Action::Retry);
            }
        }

        #[test]
        fn asked_for_failures_count_up_to_giving_up() {
            let now = t0();
            let mut r = shown_once(now);
            let mut last = Action::Nothing;
            for i in 0..MAX_FAILURES as u64 {
                let t = at(now, 2000 * (i + 1));
                r.changed();
                assert!(r.should_request(t), "try {i}");
                r.begin(t, true);
                last = r.failed(t);
            }
            assert_eq!(last, Action::GiveUp);
        }

        #[test]
        fn the_wake_time_is_never_in_the_past() {
            let now = t0();
            let mut r = shown_once(now);
            r.changed();
            r.begin(now, true);
            r.failed(now);
            let tick = at(now, 500);
            assert_eq!(r.wake(at(now, 20), tick), at(now, 50));
            assert_eq!(
                r.wake(at(now, 200), tick),
                tick,
                "retry time passed: the tick"
            );
        }

        #[test]
        fn closing_asks_and_brings_a_minimized_window_back() {
            let now = t0();
            let mut r = shown_once(now);
            assert_eq!(r.close(false), Close::Ask { restore: false });
            assert!(r.should_request(now), "the question needs drawing");
            r.resized(false);
            assert_eq!(r.close(false), Close::Ask { restore: true });
            // the window system knows better than our own bookkeeping
            let mut r = shown_once(now);
            assert_eq!(r.close(true), Close::Ask { restore: true });
        }

        #[test]
        fn closing_without_a_picture_just_closes() {
            let now = t0();
            let mut r2 = Redraws::new();
            r2.changed();
            r2.should_request(now);
            r2.begin(now, true);
            r2.failed(now);
            assert_eq!(r2.close(false), Close::Exit);
        }
    }
}
