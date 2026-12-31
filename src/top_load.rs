//! How busy the computer is, beside its name in front of the Classic F-key
//! bar: dots that turn the faster the busier the processor is and stand while
//! it has little to do, and the use of processor and memory in numbers.

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

/// What `[ui] show_load` asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LoadStyle {
    #[default]
    Spinner,
    /// Without the dots: nothing moves.
    Numbers,
    Off,
}

/// How much is in use, in percent.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Load {
    pub cpu: f32,
    pub mem: f32,
}

/// One cell of braille with a gap that goes round.
const TURN: [char; 8] = ['⣷', '⣯', '⣟', '⡿', '⢿', '⣻', '⣽', '⣾'];

/// The dots start to turn at the first and stop below the second.
const STARTS: f32 = 10.0;
const STOPS: f32 = 6.0;
/// From the first on the use is shown as an alarm, until it is below the
/// second. Memory is well filled on a healthy computer.
const CPU_HOT: (f32, f32) = (85.0, 75.0);
const MEM_HOT: (f32, f32) = (90.0, 85.0);

/// How often the use is measured.
const EVERY: Duration = Duration::from_secs(2);

fn percent(value: f32) -> f32 {
    if value.is_finite() {
        value.clamp(0.0, 100.0)
    } else {
        0.0
    }
}

/// `was`, turned on from `limits.0` and off below `limits.1`: a use around
/// one limit does not flicker.
fn latch(was: bool, value: f32, limits: (f32, f32)) -> bool {
    value >= if was { limits.1 } else { limits.0 }
}

/// How long one step takes: 2 a second when the dots just started, 10 a
/// second when the processor has all it can do.
fn step(cpu: f32) -> Duration {
    let busy = ((cpu - STARTS) / (100.0 - STARTS)).clamp(0.0, 1.0);
    Duration::from_secs_f32(1.0 / (2.0 + 8.0 * busy))
}

/// How much room the cell takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Form {
    /// The dots and named numbers.
    Full,
    /// The dots alone, or the two numbers without them.
    Small,
}

/// A piece of the cell, and whether it is shown as an alarm.
pub type Piece = (String, bool);

/// The cell beside the name and what moves it.
pub struct TopLoad {
    news: Option<Receiver<Load>>,
    load: Option<Load>,
    cpu_hot: bool,
    mem_hot: bool,
    turns: bool,
    frame: usize,
    stepped: Option<Instant>,
    /// The cell is in the last picture and does not rest. Nothing is measured
    /// without.
    seen: Arc<AtomicBool>,
    /// The cell is in the last picture.
    pictured: bool,
    /// Nobody has touched hdir for a while: see [`crate::idle`].
    rests: bool,
    /// It is in the picture that is being drawn.
    drawn: Cell<bool>,
}

impl Default for TopLoad {
    /// Measures nothing and is not shown.
    fn default() -> Self {
        TopLoad {
            news: None,
            load: None,
            cpu_hot: false,
            mem_hot: false,
            turns: false,
            frame: 0,
            stepped: None,
            seen: Arc::new(AtomicBool::new(true)),
            pictured: true,
            rests: false,
            drawn: Cell::new(false),
        }
    }
}

impl TopLoad {
    /// This computer, measured on a thread of its own.
    pub fn this_computer() -> TopLoad {
        let mut top = TopLoad::default();
        let (tx, rx) = channel();
        let seen = Arc::downgrade(&top.seen);
        let spawned = std::thread::Builder::new()
            .name("hdir-load".into())
            .spawn(move || {
                let Ok(mut sys) = sysinfo::System::new() else {
                    return;
                };
                let measure = move || {
                    sys.refresh_cpu_usage();
                    sys.refresh_memory();
                    let total = sys.total_memory().max(1) as f64;
                    Load {
                        cpu: percent(sys.global_cpu_usage()),
                        mem: percent((sys.used_memory() as f64 * 100.0 / total) as f32),
                    }
                };
                keep_measuring(measure, &seen, EVERY, |load| tx.send(load).is_ok());
            });
        top.news = spawned.is_ok().then_some(rx);
        top
    }

    /// Fed by a test.
    #[cfg(test)]
    pub(crate) fn fed(news: Receiver<Load>) -> TopLoad {
        TopLoad {
            news: Some(news),
            ..TopLoad::default()
        }
    }

    pub(crate) fn runs(&self) -> bool {
        self.news.is_some()
    }

    /// The cell is drawn.
    pub(crate) fn note_seen(&self) {
        self.drawn.set(true);
    }

    /// A picture is finished. (Only now, so that the measuring never takes a
    /// half finished one for one without the cell.)
    pub(crate) fn end_picture(&mut self) {
        self.pictured = self.drawn.take();
        self.rest(self.rests);
    }

    /// While it rests nothing is measured and nothing moves, also when the
    /// picture is drawn for something else, and no number is shown: one from
    /// a busy minute would stand there for hours. After it, all goes on
    /// without waiting for a picture: the input may have changed nothing on
    /// the screen.
    pub(crate) fn rest(&mut self, rests: bool) {
        self.rests = rests;
        self.seen.store(self.pictured && !rests, Ordering::Relaxed);
    }

    pub(crate) fn rests(&self) -> bool {
        self.rests
    }

    /// The cell is in the last picture.
    pub(crate) fn pictured(&self) -> bool {
        self.pictured
    }

    /// Somebody sees the cell: what it shows is to be measured.
    pub(crate) fn measures(&self) -> bool {
        self.seen.load(Ordering::Relaxed)
    }

    /// What was measured.
    pub(crate) fn take(&mut self, load: Load) {
        self.cpu_hot = latch(self.cpu_hot, load.cpu, CPU_HOT);
        self.mem_hot = latch(self.mem_hot, load.mem, MEM_HOT);
        self.turns = latch(self.turns, load.cpu, (STARTS, STOPS));
        self.load = Some(load);
    }

    /// What was measured is not of now any more.
    pub(crate) fn forget(&mut self) {
        (self.cpu_hot, self.mem_hot, self.turns) = (false, false, false);
        self.load = None;
    }

    /// Take what was measured and turn the dots; true when the picture has to
    /// be drawn again. `still`: something is over the files, which must not
    /// be drawn again without need (a key that comes meanwhile would not
    /// count as an answer to it).
    pub(crate) fn tick(&mut self, now: Instant, style: LoadStyle, still: bool) -> bool {
        let before = self.numbers();
        let mut gone = false;
        while let Some(news) = &self.news {
            let load = match news.try_recv() {
                Ok(load) => load,
                Err(TryRecvError::Empty) => break,
                // it could not be measured: the cell goes
                Err(TryRecvError::Disconnected) => {
                    self.news = None;
                    gone = true;
                    break;
                }
            };
            self.take(load);
        }
        if gone {
            return true;
        }
        if self.rests {
            // (with what was being measured when it began)
            self.forget();
        }
        if still || style == LoadStyle::Off || !self.pictured {
            return false;
        }
        let mut changed = self.numbers() != before;
        if style == LoadStyle::Spinner
            && self.turns
            && let Some(load) = self.load
            && self
                .stepped
                .is_none_or(|at| now.saturating_duration_since(at) >= step(load.cpu))
        {
            self.frame = (self.frame + 1) % TURN.len();
            self.stepped = Some(now);
            changed = true;
        }
        changed
    }

    /// All of the cell but the dots: the numbers and which are an alarm.
    pub(crate) fn numbers(&self) -> ([String; 2], bool, bool) {
        let of = |v: Option<f32>| v.map_or_else(|| " --%".into(), |v| format!("{v:>3.0}%"));
        let both = [self.load.map(|l| l.cpu), self.load.map(|l| l.mem)].map(of);
        (both, self.cpu_hot, self.mem_hot)
    }

    /// The cell, always as wide in one style and form, whatever is measured.
    pub fn pieces(&self, style: LoadStyle, form: Form) -> Vec<Piece> {
        let ([cpu, mem], cpu_hot, mem_hot) = self.numbers();
        let dots = TURN[self.frame];
        match (style, form) {
            (LoadStyle::Off, _) => Vec::new(),
            (LoadStyle::Spinner, Form::Full) => vec![
                (format!(" [ {dots} ] CPU {cpu} "), cpu_hot),
                (format!("RAM {mem} "), mem_hot),
            ],
            (LoadStyle::Spinner, Form::Small) => {
                vec![(format!(" [ {dots} ] "), cpu_hot || mem_hot)]
            }
            (LoadStyle::Numbers, Form::Full) => vec![
                (format!(" CPU {cpu} "), cpu_hot),
                (format!("RAM {mem} "), mem_hot),
            ],
            (LoadStyle::Numbers, Form::Small) => {
                vec![(format!(" {cpu} "), cpu_hot), (format!("{mem} "), mem_hot)]
            }
        }
    }
}

/// Whether what is measured now is told, and the time to the next look. The
/// use of a processor is what lies between two looks, so the first after a
/// time out of sight (as behind the start screen) only begins it.
fn plan(seen: bool, begun: bool, every: Duration) -> (bool, Duration) {
    match (seen, begun) {
        (_, false) | (false, _) => (false, every / 4),
        (true, true) => (true, every),
    }
}

/// Measure while the cell is seen, until nobody has it or wants the answers.
fn keep_measuring(
    mut measure: impl FnMut() -> Load,
    seen: &Weak<AtomicBool>,
    every: Duration,
    mut tell: impl FnMut(Load) -> bool,
) {
    let mut begun = false;
    while let Some(seen) = seen.upgrade() {
        let look = seen.load(Ordering::Relaxed);
        let (tells, wait) = plan(look, begun, every);
        if look {
            let load = measure();
            if tells && !tell(load) {
                return;
            }
        }
        begun = look;
        drop(seen);
        std::thread::sleep(wait);
    }
}

#[cfg(test)]
mod tests;
