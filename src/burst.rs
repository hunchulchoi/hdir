//! Reading the events that are already waiting as one burst.
//!
//! Keys read together with others are not a person's own decisions (a paste,
//! a key held down), so the app is told which ones they are. The loop stops
//! as soon as an event queued work for the terminal (editor, shell, ssh) or
//! asked to quit, so that what was typed after it is not handled as panel
//! keys, and after a limit, so drawing and ticking never starve. Whatever is
//! left unread is seen by the next round as "queued before the draw".

use crossterm::event::Event;
use std::collections::VecDeque;
use std::io;
use std::time::{Duration, Instant};

/// Most events read in one burst.
pub const MAX_EVENTS: usize = 64;
/// Most events [`Filter::discard`] reads: a source that never runs dry must
/// not hold up what is about to start.
pub const MAX_DISCARD: usize = 4096;
/// Longest a burst may take.
pub const MAX_TIME: Duration = Duration::from_millis(50);

/// What handling one event led to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Step {
    /// The screen needs a redraw.
    pub dirty: bool,
    /// Work for the terminal is pending or the app is quitting: read nothing more.
    pub stop: bool,
}

/// Reads and handles the events that are ready, starting with the one the
/// caller already knows is there. `first_queued`: that one was waiting before
/// the last draw. `handle(event, burst)` gets `burst = true` for every event
/// after the first one, and for the first one when `first_queued` or when
/// others are waiting behind it (a paste into an idle screen).
/// Returns whether any event asked for a redraw.
pub fn drain<E>(
    first_queued: bool,
    now: &mut dyn FnMut() -> Instant,
    poll: &mut dyn FnMut() -> io::Result<bool>,
    read: &mut dyn FnMut() -> io::Result<E>,
    handle: &mut dyn FnMut(E, bool) -> Step,
) -> io::Result<bool> {
    let started = now();
    let mut first = true;
    let mut dirty = false;
    let mut count = 0usize;
    loop {
        let event = read()?;
        // looked at after the read: before it, the event itself is waiting
        // (before the later ones nothing is read ahead: a program that the
        // event starts may want it)
        let more = first && poll()?;
        let burst = !first || first_queued || more;
        let step = handle(event, burst);
        dirty |= step.dirty;
        first = false;
        count += 1;
        if step.stop
            || count >= MAX_EVENTS
            || now().saturating_duration_since(started) >= MAX_TIME
            || !poll()?
        {
            return Ok(dirty);
        }
    }
}

/// Whether `ev` is input someone typed, pasted or clicked.
pub fn is_typed(ev: &Event) -> bool {
    matches!(ev, Event::Key(_) | Event::Paste(_) | Event::Mouse(_))
}

/// Events that are not keys to act on (a key release, a modifier alone) are
/// set aside as they are read, so they do not make a lone key look like part
/// of a burst: with the keyboard protocol every key comes with a release.
#[derive(Debug)]
pub struct Filter<E> {
    stash: Option<E>,
    noise: Vec<E>,
    /// Events made here: they come before all that is waiting.
    front: VecDeque<E>,
    /// The last one read was of these.
    again: bool,
    /// How many of `noise` came after the event read last.
    after: usize,
}

impl<E> Default for Filter<E> {
    fn default() -> Self {
        Filter {
            stash: None,
            noise: Vec::new(),
            front: VecDeque::new(),
            again: false,
            after: 0,
        }
    }
}

impl<E> Filter<E> {
    /// Is a real event waiting? Noise read on the way is kept for
    /// [`take_noise`](Self::take_noise).
    pub fn poll(
        &mut self,
        raw_poll: &mut dyn FnMut() -> io::Result<bool>,
        raw_read: &mut dyn FnMut() -> io::Result<E>,
        is_noise: &dyn Fn(&E) -> bool,
    ) -> io::Result<bool> {
        while self.front.is_empty() && self.stash.is_none() {
            if !raw_poll()? {
                return Ok(false);
            }
            let ev = raw_read()?;
            if is_noise(&ev) {
                self.noise.push(ev);
                self.after += 1;
            } else {
                self.stash = Some(ev);
            }
        }
        Ok(true)
    }

    /// The real event `poll` found (else the next one the source gives).
    pub fn read(&mut self, raw_read: &mut dyn FnMut() -> io::Result<E>) -> io::Result<E> {
        let made = self.front.pop_front();
        self.again = made.is_some();
        // all that was set aside came before this one
        self.after = 0;
        match made.or_else(|| self.stash.take()) {
            Some(ev) => Ok(ev),
            None => raw_read(),
        }
    }

    /// Take `events` as typed now: they are read next, before what the
    /// source has.
    pub fn replay(&mut self, events: Vec<E>) {
        self.front.extend(events);
    }

    /// Did the event read last come from [`replay`](Self::replay)?
    pub fn was_replayed(&self) -> bool {
        self.again
    }

    /// The last [`poll`](Self::poll) found one more.
    pub fn has_more(&self) -> bool {
        !self.front.is_empty() || self.stash.is_some()
    }

    /// Drop what was typed and not handled yet, both what is kept here and
    /// what the source still holds (it reads ahead of its caller): a program
    /// that starts long after the key asked for it must not be followed by
    /// input meant for hdir's windows. Other events are kept, as noise.
    pub fn discard(
        &mut self,
        raw_poll: &mut dyn FnMut() -> io::Result<bool>,
        raw_read: &mut dyn FnMut() -> io::Result<E>,
        is_typed: &dyn Fn(&E) -> bool,
    ) -> io::Result<()> {
        self.noise.retain(|e| !is_typed(e));
        self.noise
            .extend(self.front.drain(..).filter(|e| !is_typed(e)));
        if let Some(ev) = self.stash.take()
            && !is_typed(&ev)
        {
            self.noise.push(ev);
        }
        for _ in 0..MAX_DISCARD {
            if !raw_poll()? {
                break;
            }
            let ev = raw_read()?;
            if !is_typed(&ev) {
                self.noise.push(ev);
            }
        }
        // (asked for while an event is handled: what is kept came after it)
        self.after = self.noise.len();
        Ok(())
    }

    /// The noise set aside so far, in the order it came.
    pub fn take_noise(&mut self) -> Vec<E> {
        self.after = 0;
        std::mem::take(&mut self.noise)
    }

    /// The noise that came before the event [`read`](Self::read) gave last,
    /// in order. What a poll set aside after it (looking for more) came
    /// after it: it stays for the next take. A key and its release that came
    /// at once (ssh into Windows gives every key so) are handled as they came.
    pub fn take_noise_before(&mut self) -> Vec<E> {
        let before = self.noise.len().saturating_sub(self.after);
        self.noise.drain(..before).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::collections::VecDeque;

    #[test]
    fn what_was_replayed_is_read_before_what_is_waiting() {
        let source = RefCell::new(VecDeque::from([1u32, 2]));
        let mut poll = || Ok(!source.borrow().is_empty());
        let mut read = || Ok(source.borrow_mut().pop_front().unwrap());
        let mut filter = Filter::<u32>::default();
        let none = |_: &u32| false;
        // 1 is read ahead already
        assert!(filter.poll(&mut poll, &mut read, &none).unwrap());
        filter.replay(vec![7, 8]);
        let mut got = Vec::new();
        while filter.poll(&mut poll, &mut read, &none).unwrap() {
            let event = filter.read(&mut read).unwrap();
            assert_eq!(filter.was_replayed(), event > 2);
            got.push(event);
        }
        assert_eq!(got, [7, 8, 1, 2]);
        // (typed ahead of a program that starts: gone with the rest)
        filter.replay(vec![9]);
        filter.discard(&mut poll, &mut read, &|_| true).unwrap();
        assert!(!filter.poll(&mut poll, &mut read, &none).unwrap());
    }

    struct Fake {
        queue: RefCell<VecDeque<u32>>,
        clock: Cell<Instant>,
        tick: Duration,
        seen: RefCell<Vec<(u32, bool)>>,
    }

    impl Fake {
        fn new(events: &[u32], tick: Duration) -> Fake {
            Fake {
                queue: RefCell::new(events.iter().copied().collect()),
                clock: Cell::new(Instant::now()),
                tick,
                seen: RefCell::new(Vec::new()),
            }
        }

        fn run(&self, first_queued: bool, stop_at: impl Fn(u32) -> bool) -> bool {
            drain(
                first_queued,
                &mut || {
                    let t = self.clock.get();
                    self.clock.set(t + self.tick);
                    t
                },
                &mut || Ok(!self.queue.borrow().is_empty()),
                &mut || Ok(self.queue.borrow_mut().pop_front().unwrap()),
                &mut |e, burst| {
                    self.seen.borrow_mut().push((e, burst));
                    Step {
                        dirty: e % 2 == 0,
                        stop: stop_at(e),
                    }
                },
            )
            .unwrap()
        }
    }

    #[test]
    fn an_event_that_comes_alone_is_no_burst() {
        let f = Fake::new(&[1], Duration::ZERO);
        f.run(false, |_| false);
        assert_eq!(*f.seen.borrow(), vec![(1, false)]);
    }

    /// A paste into an idle screen: its first key is no decision either.
    #[test]
    fn the_first_event_is_a_burst_event_when_others_came_with_it() {
        let f = Fake::new(&[1, 2, 3], Duration::ZERO);
        f.run(false, |_| false);
        assert_eq!(*f.seen.borrow(), vec![(1, true), (2, true), (3, true)]);
        assert!(f.queue.borrow().is_empty());
    }

    #[test]
    fn the_first_event_is_a_burst_event_when_it_was_queued_before_the_draw() {
        let f = Fake::new(&[1, 2], Duration::ZERO);
        f.run(true, |_| false);
        assert_eq!(*f.seen.borrow(), vec![(1, true), (2, true)]);
    }

    #[test]
    fn it_stops_at_queued_terminal_work_and_leaves_the_next_event_unread() {
        let f = Fake::new(&[1, 2, 3], Duration::ZERO);
        f.run(false, |e| e == 2);
        assert_eq!(*f.seen.borrow(), vec![(1, true), (2, true)]);
        assert_eq!(f.queue.borrow().len(), 1, "the 3 stays for the editor");
    }

    #[test]
    fn it_stops_at_quit_even_when_it_is_the_first_event() {
        let f = Fake::new(&[1, 2], Duration::ZERO);
        f.run(false, |_| true);
        assert_eq!(*f.seen.borrow(), vec![(1, true)]);
        assert_eq!(f.queue.borrow().len(), 1);
    }

    #[test]
    fn it_stops_after_the_event_limit_and_leaves_the_rest() {
        let all: Vec<u32> = (0..(MAX_EVENTS as u32 + 10)).map(|n| n * 2 + 1).collect();
        let f = Fake::new(&all, Duration::ZERO);
        f.run(false, |_| false);
        assert_eq!(f.seen.borrow().len(), MAX_EVENTS);
        assert_eq!(f.queue.borrow().len(), 10);
    }

    #[test]
    fn it_stops_after_the_time_limit_and_leaves_the_rest() {
        // every clock reading is 20 ms later than the one before
        let f = Fake::new(&[1, 3, 5, 7, 9], Duration::from_millis(20));
        f.run(false, |_| false);
        let n = f.seen.borrow().len();
        assert!(
            (1..5).contains(&n),
            "stopped part way, handled {n} events of 5"
        );
        assert_eq!(f.queue.borrow().len(), 5 - n);
    }

    #[test]
    fn it_reports_whether_any_event_wants_a_redraw() {
        let f = Fake::new(&[1, 3], Duration::ZERO);
        assert!(!f.run(false, |_| false));
        let f = Fake::new(&[1, 2, 3], Duration::ZERO);
        assert!(f.run(false, |_| false));
    }

    #[test]
    fn a_read_error_is_passed_on() {
        let r = drain(
            false,
            &mut Instant::now,
            &mut || Ok(true),
            &mut || -> io::Result<u32> { Err(io::Error::other("gone")) },
            &mut |_, _| Step::default(),
        );
        assert!(r.is_err());
    }

    /// A source of ints where odd numbers are noise.
    struct Src {
        queue: RefCell<VecDeque<u32>>,
    }

    impl Src {
        fn new(events: &[u32]) -> Src {
            Src {
                queue: RefCell::new(events.iter().copied().collect()),
            }
        }
        fn poll(&self) -> io::Result<bool> {
            Ok(!self.queue.borrow().is_empty())
        }
        fn read(&self) -> io::Result<u32> {
            Ok(self.queue.borrow_mut().pop_front().unwrap())
        }
    }

    fn noise(e: &u32) -> bool {
        e % 2 == 1
    }

    fn fpoll(f: &mut Filter<u32>, s: &Src) -> bool {
        f.poll(&mut || s.poll(), &mut || s.read(), &noise).unwrap()
    }

    #[test]
    fn filter_sets_noise_aside_and_finds_the_real_event() {
        let (mut f, s) = (Filter::default(), Src::new(&[1, 3, 4, 5]));
        assert!(fpoll(&mut f, &s));
        assert_eq!(f.read(&mut || s.read()).unwrap(), 4);
        assert_eq!(f.take_noise(), vec![1, 3]);
        assert!(!fpoll(&mut f, &s), "only noise was left");
        assert_eq!(f.take_noise(), vec![5]);
        assert!(f.take_noise().is_empty());
    }

    #[test]
    fn filter_polling_twice_keeps_the_event() {
        let (mut f, s) = (Filter::default(), Src::new(&[2, 4]));
        assert!(fpoll(&mut f, &s));
        assert!(fpoll(&mut f, &s));
        assert_eq!(f.read(&mut || s.read()).unwrap(), 2);
        assert!(fpoll(&mut f, &s));
        assert_eq!(f.read(&mut || s.read()).unwrap(), 4);
        assert!(!fpoll(&mut f, &s));
    }

    #[test]
    fn filter_with_nothing_waiting_is_false() {
        let (mut f, s) = (Filter::default(), Src::new(&[]));
        assert!(!fpoll(&mut f, &s));
        assert!(f.take_noise().is_empty());
    }

    /// The point: a key and its release, read together, are no burst.
    #[test]
    fn a_key_followed_by_its_release_is_no_burst() {
        let (f, s) = (RefCell::new(Filter::default()), Src::new(&[2, 1]));
        let mut seen = Vec::new();
        assert!(fpoll(&mut f.borrow_mut(), &s));
        drain(
            false,
            &mut Instant::now,
            &mut || Ok(fpoll(&mut f.borrow_mut(), &s)),
            &mut || f.borrow_mut().read(&mut || s.read()),
            &mut |e, burst| {
                seen.push((e, burst));
                Step::default()
            },
        )
        .unwrap();
        assert_eq!(seen, vec![(2, false)]);
        assert_eq!(f.borrow_mut().take_noise(), vec![1]);
    }

    /// HDIR-511: noise read after an event (looking ahead for more) came
    /// after it, and is not handed on before it.
    #[test]
    fn the_noise_that_came_after_an_event_is_not_taken_before_it() {
        let (f, s) = (RefCell::new(Filter::default()), Src::new(&[1, 2, 3, 4, 5]));
        let mut seen = Vec::new();
        assert!(fpoll(&mut f.borrow_mut(), &s));
        seen.extend(f.borrow_mut().take_noise());
        drain(
            false,
            &mut Instant::now,
            &mut || Ok(fpoll(&mut f.borrow_mut(), &s)),
            &mut || f.borrow_mut().read(&mut || s.read()),
            &mut |e, _| {
                seen.extend(f.borrow_mut().take_noise_before());
                seen.push(e);
                Step::default()
            },
        )
        .unwrap();
        seen.extend(f.borrow_mut().take_noise());
        assert_eq!(seen, vec![1, 2, 3, 4, 5]);
    }

    #[test]
    fn a_key_and_its_release_are_handled_in_the_order_they_came() {
        let (f, s) = (RefCell::new(Filter::default()), Src::new(&[2, 1]));
        let mut seen = Vec::new();
        assert!(fpoll(&mut f.borrow_mut(), &s));
        drain(
            false,
            &mut Instant::now,
            &mut || Ok(fpoll(&mut f.borrow_mut(), &s)),
            &mut || f.borrow_mut().read(&mut || s.read()),
            &mut |e, _| {
                seen.extend(f.borrow_mut().take_noise_before());
                seen.push(e);
                Step::default()
            },
        )
        .unwrap();
        seen.extend(f.borrow_mut().take_noise());
        assert_eq!(seen, vec![2, 1]);
    }

    #[test]
    fn two_real_keys_are_still_a_burst() {
        let (f, s) = (RefCell::new(Filter::default()), Src::new(&[1, 2, 1, 4, 3]));
        let mut seen = Vec::new();
        assert!(fpoll(&mut f.borrow_mut(), &s));
        drain(
            false,
            &mut Instant::now,
            &mut || Ok(fpoll(&mut f.borrow_mut(), &s)),
            &mut || f.borrow_mut().read(&mut || s.read()),
            &mut |e, burst| {
                seen.push((e, burst));
                Step::default()
            },
        )
        .unwrap();
        assert_eq!(seen, vec![(2, true), (4, true)]);
        assert_eq!(f.borrow_mut().take_noise(), vec![1, 1, 3]);
    }

    #[test]
    fn discard_drops_the_typed_events_read_ahead_and_still_queued() {
        // odd numbers stand for keys, even ones for resizes and the like
        let queue = RefCell::new(VecDeque::from([2, 3, 4, 5]));
        let mut filter = Filter::<u32>::default();
        let mut poll = || Ok(!queue.borrow().is_empty());
        let mut read = || Ok(queue.borrow_mut().pop_front().unwrap());
        // one key is read ahead already, with a release set aside before it
        assert!(filter.poll(&mut poll, &mut read, &|e| *e == 2).unwrap());
        filter
            .discard(&mut poll, &mut read, &|e| e % 2 == 1)
            .unwrap();
        assert!(queue.borrow().is_empty());
        assert_eq!(filter.take_noise(), [2, 4], "what was not typed is kept");
        assert!(!filter.poll(&mut poll, &mut read, &|_| false).unwrap());
    }

    #[test]
    fn discard_gives_up_on_a_source_that_never_runs_dry() {
        let mut filter = Filter::<u32>::default();
        let mut reads = 0;
        filter
            .discard(
                &mut || Ok(true),
                &mut || {
                    reads += 1;
                    Ok(1)
                },
                &|_| true,
            )
            .unwrap();
        assert_eq!(reads, MAX_DISCARD);
    }

    #[test]
    fn keys_pastes_and_clicks_are_typed_input_and_nothing_else_is() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent, MouseEventKind};
        let click = MouseEvent {
            kind: MouseEventKind::Moved,
            column: 0,
            row: 0,
            modifiers: KeyModifiers::NONE,
        };
        for ev in [
            Event::Key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE)),
            Event::Paste("y\n".into()),
            Event::Mouse(click),
        ] {
            assert!(is_typed(&ev), "{ev:?}");
        }
        for ev in [Event::Resize(80, 24), Event::FocusGained, Event::FocusLost] {
            assert!(!is_typed(&ev), "{ev:?}");
        }
    }
}
