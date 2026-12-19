//! Is the window showing a picture? Softbuffer can fail while the window is
//! resized, hidden or the display is going away. The window code reports each
//! frame here and gets back what to do. Pure, so the policy is tested.

use std::time::Duration;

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
}
