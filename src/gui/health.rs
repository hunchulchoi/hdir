//! Is the window showing a picture? The renderer reports a lost GPU device or
//! a frame it could not get as plain `Ok`, so the window code feeds what it
//! saw here and gets back what to do. Pure, so the policy is tested.

use std::time::Duration;

/// Consecutive frames that did not reach the screen before the renderer is
/// rebuilt (one or two happen while a window is occluded or being resized).
pub const MISSED_BEFORE_REBUILD: u32 = 3;
/// Rebuilds in a row after a lost device or a failed rebuild (with no good
/// frame between) before giving up. Missed frames alone never give up.
pub const MAX_REBUILDS: u32 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Nothing to do.
    Nothing,
    /// Draw everything again (after [`Health::retry_delay`]).
    Redraw,
    /// Throw the renderer away and build a new one.
    Rebuild,
    /// Stop with an error.
    GiveUp,
}

#[derive(Debug, Default)]
pub struct Health {
    missed: u32,
    rebuilds: u32,
    broken: bool,
}

impl Health {
    /// One draw finished: `presented` = a frame reached the screen,
    /// `device_lost` = the GPU device was reported lost.
    pub fn frame(&mut self, presented: bool, device_lost: bool) -> Action {
        if presented && !device_lost {
            *self = Self::default();
            return Action::Nothing;
        }
        self.broken = true;
        if device_lost {
            return self.rebuild();
        }
        // Missing frames is normal while the window is covered or the screen is
        // locked: rebuild once in case the surface is stale, then keep trying.
        // Only a lost device or a failed rebuild uses up the rebuild budget.
        self.missed = self.missed.saturating_add(1);
        if self.missed == MISSED_BEFORE_REBUILD {
            Action::Rebuild
        } else {
            Action::Redraw
        }
    }

    /// Building a new renderer failed; what next?
    pub fn rebuild_failed(&mut self) -> Action {
        self.broken = true;
        self.rebuild()
    }

    fn rebuild(&mut self) -> Action {
        self.missed = 0;
        if self.rebuilds >= MAX_REBUILDS {
            return Action::GiveUp;
        }
        self.rebuilds += 1;
        Action::Rebuild
    }

    /// Whether the window shows a working picture: keys only reach the app
    /// then, so nothing happens to files that the user cannot see.
    pub fn accepts_input(&self) -> bool {
        !self.broken
    }

    /// How long to wait before the next try: doubles from 100 ms, at most 2 s.
    pub fn retry_delay(&self) -> Duration {
        let tries = self.missed.saturating_add(self.rebuilds);
        if tries == 0 {
            return Duration::ZERO;
        }
        Duration::from_millis(100u64 << (tries - 1).min(5)).min(Duration::from_secs(2))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_good_frame_changes_nothing() {
        let mut h = Health::default();
        assert!(h.accepts_input(), "fresh window: the first draw is coming");
        assert_eq!(h.frame(true, false), Action::Nothing);
        assert!(h.accepts_input());
    }

    #[test]
    fn a_missed_frame_redraws_and_blocks_input_until_one_gets_through() {
        let mut h = Health::default();
        assert_eq!(h.frame(false, false), Action::Redraw);
        assert!(!h.accepts_input());
        assert_eq!(h.frame(false, false), Action::Redraw);
        assert!(!h.accepts_input());
        assert_eq!(h.frame(true, false), Action::Nothing);
        assert!(h.accepts_input());
    }

    #[test]
    fn repeated_misses_rebuild() {
        let mut h = Health::default();
        for _ in 1..MISSED_BEFORE_REBUILD {
            assert_eq!(h.frame(false, false), Action::Redraw);
        }
        assert_eq!(h.frame(false, false), Action::Rebuild);
        assert!(!h.accepts_input());
    }

    #[test]
    fn a_lost_device_rebuilds_at_once() {
        let mut h = Health::default();
        assert_eq!(h.frame(false, true), Action::Rebuild);
        assert!(!h.accepts_input());
        // even if a frame seemed to arrive, a lost device is not a picture
        let mut h = Health::default();
        assert_eq!(h.frame(true, true), Action::Rebuild);
        assert!(!h.accepts_input());
    }

    #[test]
    fn a_good_frame_after_a_rebuild_resets_the_counts() {
        let mut h = Health::default();
        for _ in 0..MAX_REBUILDS - 1 {
            assert_eq!(h.frame(false, true), Action::Rebuild);
        }
        assert_eq!(h.frame(true, false), Action::Nothing);
        // the budget is whole again
        for _ in 0..MAX_REBUILDS {
            assert_eq!(h.frame(false, true), Action::Rebuild);
        }
        assert_eq!(h.frame(false, true), Action::GiveUp);
    }

    #[test]
    fn rebuilds_are_limited() {
        let mut h = Health::default();
        for _ in 0..MAX_REBUILDS {
            assert_eq!(h.frame(false, true), Action::Rebuild);
        }
        assert_eq!(h.frame(false, true), Action::GiveUp);
        assert!(!h.accepts_input());
    }

    #[test]
    fn failed_rebuilds_count_against_the_same_limit() {
        let mut h = Health::default();
        assert_eq!(h.frame(false, true), Action::Rebuild);
        assert_eq!(h.rebuild_failed(), Action::Rebuild);
        assert_eq!(h.rebuild_failed(), Action::Rebuild);
        assert_eq!(h.rebuild_failed(), Action::GiveUp);
    }

    /// A covered window or a locked screen gives no frames for hours (macOS
    /// says `Occluded`): that must never end the app, a copy may be running.
    #[test]
    fn missed_frames_alone_rebuild_once_and_never_give_up() {
        let mut h = Health::default();
        let actions: Vec<Action> = (0..200).map(|_| h.frame(false, false)).collect();
        assert!(!actions.contains(&Action::GiveUp));
        let rebuilds = actions.iter().filter(|a| **a == Action::Rebuild).count();
        assert_eq!(rebuilds, 1);
        assert_eq!(h.retry_delay(), Duration::from_secs(2));
        assert!(!h.accepts_input());
        assert_eq!(h.frame(true, false), Action::Nothing);
        assert!(h.accepts_input());
    }

    #[test]
    fn a_device_lost_after_many_misses_has_the_whole_rebuild_budget() {
        let mut h = Health::default();
        for _ in 0..50 {
            h.frame(false, false);
        }
        for _ in 0..MAX_REBUILDS {
            assert_eq!(h.frame(false, true), Action::Rebuild);
        }
        assert_eq!(h.frame(false, true), Action::GiveUp);
    }

    #[test]
    fn retries_back_off_up_to_a_cap() {
        let mut h = Health::default();
        assert_eq!(h.retry_delay(), Duration::ZERO);
        h.frame(false, false);
        let a = h.retry_delay();
        h.frame(false, false);
        let b = h.retry_delay();
        assert!(a > Duration::ZERO && b > a, "{a:?} {b:?}");
        for _ in 0..30 {
            h.frame(false, true);
        }
        assert!(h.retry_delay() <= Duration::from_secs(2));
    }
}
