//! The system monitor's data: what one sample of the machine looks like
//! (CPU, memory, disks, network, processes), the trait that takes a sample,
//! the real sampler (sysinfo) and the worker thread that samples every
//! second while the pane is open.

use crate::coalesce;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};

use crate::i18n::t;
use std::time::Duration;

/// Disk (volume) usage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskSnap {
    pub name: String,
    pub mount: String,
    pub used: u64,
    pub total: u64,
}

/// One network interface: bytes per second since the last sample.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetSnap {
    pub name: String,
    pub rx: u64,
    pub tx: u64,
}

/// In place of a CPU percentage that the system does not tell (sorted below
/// every real one).
pub const UNKNOWN: f32 = -1.0;

#[derive(Debug, Clone, PartialEq)]
pub struct ProcSnap {
    pub pid: u32,
    pub user: String,
    /// Percent of one core (above 100 with several busy threads), or
    /// [`UNKNOWN`].
    pub cpu: f32,
    /// Resident memory, bytes.
    pub mem: u64,
    pub name: String,
    /// `name` in lower case, made once with the sample (sorting and
    /// filtering compare it).
    pub lname: String,
    /// The command line (empty when the system does not tell).
    pub cmd: String,
}

impl ProcSnap {
    pub fn new(pid: u32, user: String, cpu: f32, mem: u64, name: String, cmd: String) -> Self {
        Self {
            pid,
            user,
            cpu,
            mem,
            lname: name.to_lowercase(),
            name,
            cmd,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    /// CPU and rates need two samples: false for the first.
    pub measured: bool,
    /// Or [`UNKNOWN`].
    pub cpu_total: f32,
    pub cpu_cores: Vec<f32>,
    /// Load average (1, 5, 15 minutes); unix only.
    pub load: Option<(f64, f64, f64)>,
    pub mem_used: u64,
    pub mem_total: u64,
    pub swap_used: u64,
    pub swap_total: u64,
    pub disks: Vec<DiskSnap>,
    pub nets: Vec<NetSnap>,
    /// Interfaces that `nets` leaves out, so no total counts them: on Windows
    /// those without a hardware address, such as a VPN's.
    pub nets_apart: Vec<NetSnap>,
    pub uptime: u64,
    pub procs: Vec<ProcSnap>,
    /// The sampler could not start or stopped (the text says why).
    pub error: Option<String>,
    /// The processes were not asked for this time: `procs` is empty and the
    /// pane keeps the ones it had.
    pub procs_skipped: bool,
    /// What this machine could not tell (a server without some tool).
    pub notes: Vec<String>,
}

impl Snapshot {
    /// Bytes per second received and sent, summed over the interfaces
    /// that go outside (not the loopback).
    pub fn net_total(&self) -> (u64, u64) {
        let outside = self.nets.iter().filter(|n| !is_loopback(&n.name));
        outside.fold((0, 0), |(r, t), n| (r + n.rx, t + n.tx))
    }
}

/// The byte counters of interfaces by name: received, sent.
pub type Counters = std::collections::HashMap<String, (u64, u64)>;

/// The rates of the interfaces in `now` that `listed` does not have. One that
/// `last` does not know yet, or whose counter went back, has none.
pub fn rates_apart(now: &Counters, last: &Counters, listed: &[NetSnap], secs: f64) -> Vec<NetSnap> {
    let mut out: Vec<NetSnap> = now
        .iter()
        .filter(|(name, _)| !listed.iter().any(|n| &n.name == *name))
        .map(|(name, &(rx, tx))| {
            let (rx0, tx0) = last.get(name).copied().unwrap_or((rx, tx));
            let per_sec = |now: u64, then: u64| (now.saturating_sub(then) as f64 / secs) as u64;
            NetSnap {
                name: name.clone(),
                rx: per_sec(rx, rx0),
                tx: per_sec(tx, tx0),
            }
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

pub fn is_loopback(name: &str) -> bool {
    name == "lo" || name == "lo0" || name.starts_with("Loopback")
}

/// Takes samples. It runs on the worker thread only.
pub trait Sampler: Send {
    /// `procs`: the processes are wanted (the screen shows them); when not,
    /// the sampler leaves their costly refresh out.
    fn sample(&mut self, procs: bool) -> Snapshot;
}

/// The worker that samples every `every` while it is alive. Dropping it
/// tells the thread to end; the thread ends when its sample in hand is done.
pub struct Worker {
    rx: coalesce::Receiver<Snapshot>,
    _stop: Sender<()>,
    want_procs: Arc<AtomicBool>,
    /// The end of the thread has been told (an error snapshot came).
    ended: AtomicBool,
}

/// The text of a panic.
fn panic_text(p: &(dyn std::any::Any + Send)) -> String {
    p.downcast_ref::<&str>()
        .map(|s| (*s).to_string())
        .or_else(|| p.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "?".into())
}

fn error_snapshot(why: String) -> Snapshot {
    Snapshot {
        error: Some(why),
        ..Snapshot::default()
    }
}

/// The channel samples come on. Every one is kept: the worker takes no new
/// sample while one is unread.
pub(crate) fn channel() -> (coalesce::Sender<Snapshot>, coalesce::Receiver<Snapshot>) {
    coalesce::channel(|_| None)
}

impl Worker {
    /// `make` runs on the new thread: starting a sampler asks the system
    /// for lists, and the screen does not wait for that. `want_procs`:
    /// whether the processes are on the screen at the start.
    pub fn spawn(
        make: impl FnOnce() -> Box<dyn Sampler> + Send + 'static,
        every: Duration,
        want_procs: bool,
    ) -> Self {
        let (tx, rx) = channel();
        let (stop, stopped) = mpsc::channel::<()>();
        let want = Arc::new(AtomicBool::new(want_procs));
        let wanted = Arc::clone(&want);
        std::thread::spawn(move || {
            let made = catch_unwind(AssertUnwindSafe(make));
            let mut sampler = match made {
                Ok(s) => s,
                Err(p) => {
                    let _ = tx.send(error_snapshot(panic_text(p.as_ref())));
                    return;
                }
            };
            // the pane may have been closed while the sampler started
            if matches!(stopped.try_recv(), Err(mpsc::TryRecvError::Disconnected)) {
                return;
            }
            // ends when the pane is gone
            while tx.wait_read() {
                let procs = wanted.load(Ordering::Relaxed);
                let (snap, dead) = match catch_unwind(AssertUnwindSafe(|| sampler.sample(procs))) {
                    Ok(s) => (s, false),
                    // the sampler's state cannot be trusted after a panic
                    Err(p) => (error_snapshot(panic_text(p.as_ref())), true),
                };
                if tx.send(snap).is_err() || dead {
                    break;
                }
                // the wait ends at once when the worker is dropped
                match stopped.recv_timeout(every) {
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    _ => break,
                }
            }
        });
        Self {
            rx,
            _stop: stop,
            want_procs: want,
            ended: AtomicBool::new(false),
        }
    }

    /// Tell the worker whether the next samples need the processes.
    pub fn want_procs(&self, yes: bool) {
        self.want_procs.store(yes, Ordering::Relaxed);
    }

    /// A worker fed by the test, not by a thread.
    #[cfg(test)]
    pub fn detached(rx: coalesce::Receiver<Snapshot>) -> Self {
        let (stop, _) = mpsc::channel();
        Self {
            rx,
            _stop: stop,
            want_procs: Arc::new(AtomicBool::new(true)),
            ended: AtomicBool::new(false),
        }
    }

    /// The newest sample that came since the last call. A worker that is
    /// gone is told once, as an error snapshot.
    pub fn latest(&self) -> Option<Snapshot> {
        let mut last = None;
        loop {
            match self.rx.try_recv() {
                Ok(s) => last = Some(s),
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    if last.is_none() && !self.ended.swap(true, Ordering::Relaxed) {
                        return Some(error_snapshot(
                            t("샘플링이 멈춤", "sampling stopped").into(),
                        ));
                    }
                    break;
                }
            }
        }
        // an error is the last word: the end is not told again after it
        if last.as_ref().is_some_and(|s| s.error.is_some()) {
            self.ended.store(true, Ordering::Relaxed);
        }
        last
    }
}

/// The real sampler: sysinfo.
pub struct SysinfoSampler {
    sys: sysinfo::System,
    disks: sysinfo::Disks,
    nets: sysinfo::Networks,
    users: sysinfo::Users,
    last_net: Option<std::time::Instant>,
    #[cfg(windows)]
    counters: Counters,
    samples: u32,
}

impl SysinfoSampler {
    pub fn new() -> Result<Self, String> {
        let err = |e: sysinfo::Error| e.to_string();
        Ok(Self {
            sys: sysinfo::System::new().map_err(err)?,
            disks: sysinfo::Disks::new_with_refreshed_list().map_err(err)?,
            nets: sysinfo::Networks::new_with_refreshed_list().map_err(err)?,
            users: sysinfo::Users::new_with_refreshed_list().map_err(err)?,
            last_net: None,
            #[cfg(windows)]
            counters: Counters::new(),
            samples: 0,
        })
    }
}

impl Sampler for SysinfoSampler {
    fn sample(&mut self, procs: bool) -> Snapshot {
        use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, UpdateKind};
        self.samples += 1;
        let measured = self.samples > 1;
        self.sys.refresh_cpu_all();
        self.sys.refresh_memory();
        if procs {
            let kind = ProcessRefreshKind::nothing()
                .without_tasks()
                .with_cpu()
                .with_memory()
                .with_user(UpdateKind::OnlyIfNotSet)
                .with_cmd(UpdateKind::OnlyIfNotSet);
            self.sys
                .refresh_processes_specifics(ProcessesToUpdate::All, true, kind);
        }
        // the list of volumes changes rarely; the numbers now and then
        if self.samples.is_multiple_of(5) {
            self.disks.refresh(true);
        }
        self.nets.refresh(true);
        let now = std::time::Instant::now();
        let secs = self
            .last_net
            .replace(now)
            .map_or(1.0, |t| t.elapsed().as_secs_f64().max(0.2));
        let per_sec = |n: u64| (n as f64 / secs) as u64;
        let mut nets: Vec<NetSnap> = self
            .nets
            .iter()
            .map(|(name, d)| NetSnap {
                name: name.to_string_lossy().into_owned(),
                rx: if measured { per_sec(d.received()) } else { 0 },
                tx: if measured {
                    per_sec(d.transmitted())
                } else {
                    0
                },
            })
            .collect();
        nets.sort_by(|a, b| a.name.cmp(&b.name));
        #[cfg(windows)]
        let nets_apart = {
            let now = crate::netinfo_win::counters();
            let apart = rates_apart(&now, &self.counters, &nets, secs);
            self.counters = now;
            apart
        };
        #[cfg(not(windows))]
        let nets_apart = Vec::new();
        let mut disks: Vec<DiskSnap> = Vec::new();
        for d in &self.disks {
            let total = d.total_space();
            let used = total.saturating_sub(d.available_space());
            // volumes of one container report the same numbers
            if total == 0 || disks.iter().any(|x| x.total == total && x.used == used) {
                continue;
            }
            disks.push(DiskSnap {
                name: d.name().to_string_lossy().into_owned(),
                mount: d.mount_point().to_string_lossy().into_owned(),
                used,
                total,
            });
        }
        let procs_list: Vec<ProcSnap> = if !procs {
            Vec::new()
        } else {
            self.sys
                .processes()
                .iter()
                .map(|(pid, p)| {
                    ProcSnap::new(
                        pid.as_u32(),
                        p.user_id()
                            .map(|uid| {
                                self.users
                                    .get_user_by_id(uid)
                                    .map_or_else(|| uid.to_string(), |u| u.name().to_string())
                            })
                            .unwrap_or_default(),
                        if measured { p.cpu_usage() } else { 0.0 },
                        p.memory(),
                        p.name().to_string_lossy().into_owned(),
                        p.cmd()
                            .iter()
                            .map(|a| a.to_string_lossy())
                            .collect::<Vec<_>>()
                            .join(" ")
                            .chars()
                            .take(300)
                            .collect(),
                    )
                })
                .collect()
        };
        Snapshot {
            measured,
            cpu_total: self.sys.global_cpu_usage(),
            cpu_cores: self.sys.cpus().iter().map(|c| c.usage()).collect(),
            load: load_average(),
            mem_used: self.sys.used_memory(),
            mem_total: self.sys.total_memory(),
            swap_used: self.sys.used_swap(),
            swap_total: self.sys.total_swap(),
            disks,
            nets,
            nets_apart,
            uptime: sysinfo::System::uptime().unwrap_or(0),
            procs: procs_list,
            error: None,
            procs_skipped: !procs,
            notes: Vec::new(),
        }
    }
}

#[cfg(unix)]
fn load_average() -> Option<(f64, f64, f64)> {
    sysinfo::System::load_average()
        .ok()
        .map(|l| (l.one, l.five, l.fifteen))
}

#[cfg(not(unix))]
fn load_average() -> Option<(f64, f64, f64)> {
    None
}

/// What the pane uses when sampling cannot start: a snapshot that says why.
struct Failed(String);

impl Sampler for Failed {
    fn sample(&mut self, _procs: bool) -> Snapshot {
        Snapshot {
            error: Some(self.0.clone()),
            ..Snapshot::default()
        }
    }
}

/// The sampler of this computer, made on the worker thread.
pub fn system_sampler() -> Box<dyn Sampler> {
    match SysinfoSampler::new() {
        Ok(s) => Box::new(s),
        Err(e) => Box::new(Failed(e)),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortKey {
    Cpu,
    Mem,
    Pid,
    Name,
}

/// Indexes of `procs` in the order of `key` (biggest first for CPU and
/// memory, smallest first for PID and name), reversed when asked.
pub fn sort_order(procs: &[ProcSnap], key: SortKey, reverse: bool) -> Vec<usize> {
    use std::cmp::Ordering;
    let mut order: Vec<usize> = (0..procs.len()).collect();
    order.sort_by(|&a, &b| {
        let (x, y) = (&procs[a], &procs[b]);
        let by = match key {
            SortKey::Cpu => y.cpu.total_cmp(&x.cpu),
            SortKey::Mem => y.mem.cmp(&x.mem),
            SortKey::Pid => Ordering::Equal,
            SortKey::Name => x.lname.cmp(&y.lname),
        };
        by.then(x.pid.cmp(&y.pid))
    });
    if reverse {
        order.reverse();
    }
    order
}

/// Whether the process shows for the filter (`needle` lowercase): its name
/// or its PID contains it.
pub fn matches(p: &ProcSnap, needle: &str) -> bool {
    needle.is_empty() || p.pid.to_string().contains(needle) || p.lname.contains(needle)
}

/// The `n` busiest processes, busiest first. One pass over the list: no
/// sort of thousands of processes for five of them.
pub fn top_by_cpu(procs: &[ProcSnap], n: usize) -> Vec<&ProcSnap> {
    use std::cmp::Ordering;
    // busier first, the lower pid first among equals (as `sort_order`)
    let before = |a: &ProcSnap, b: &ProcSnap| match b.cpu.total_cmp(&a.cpu) {
        Ordering::Equal => a.pid.cmp(&b.pid) == Ordering::Less,
        o => o == Ordering::Less,
    };
    let mut top: Vec<&ProcSnap> = Vec::with_capacity(n + 1);
    for p in procs {
        if n == 0 || (top.len() == n && !before(p, top[n - 1])) {
            continue;
        }
        let at = top.iter().position(|q| before(p, q)).unwrap_or(top.len());
        top.insert(at, p);
        top.truncate(n);
    }
    top
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Instant;

    fn proc(pid: u32, name: &str, cpu: f32, mem: u64) -> ProcSnap {
        ProcSnap::new(pid, "u".into(), cpu, mem, name.into(), String::new())
    }

    fn procs() -> Vec<ProcSnap> {
        vec![
            proc(30, "zsh", 1.0, 500),
            proc(10, "Node 서버", 80.5, 9000),
            proc(20, "alpha", 80.5, 100),
            proc(5, "Beta", 0.0, 7000),
        ]
    }

    fn pids(p: &[ProcSnap], order: &[usize]) -> Vec<u32> {
        order.iter().map(|&i| p[i].pid).collect()
    }

    /// Counts its samples; the live count goes down when the thread lets it go.
    struct Fake {
        n: u32,
        live: Arc<AtomicUsize>,
    }

    impl Fake {
        fn new(live: &Arc<AtomicUsize>) -> Box<Self> {
            live.fetch_add(1, Ordering::SeqCst);
            Box::new(Self {
                n: 0,
                live: Arc::clone(live),
            })
        }
    }

    impl Drop for Fake {
        fn drop(&mut self) {
            self.live.fetch_sub(1, Ordering::SeqCst);
        }
    }

    impl Sampler for Fake {
        fn sample(&mut self, _procs: bool) -> Snapshot {
            self.n += 1;
            Snapshot {
                measured: self.n > 1,
                uptime: u64::from(self.n),
                ..Snapshot::default()
            }
        }
    }

    fn wait_for(what: &str, mut ok: impl FnMut() -> bool) {
        let start = Instant::now();
        while !ok() {
            assert!(start.elapsed() < Duration::from_secs(30), "{what}");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn the_worker_samples_at_once_and_then_every_interval() {
        let live = Arc::new(AtomicUsize::new(0));
        let w = Worker::spawn(
            {
                let live = Arc::clone(&live);
                move || Fake::new(&live)
            },
            Duration::from_millis(20),
            true,
        );
        let mut seen = Vec::new();
        wait_for("three samples", || {
            seen.extend(w.latest().map(|s| s.uptime));
            seen.len() >= 3
        });
        assert!(seen.windows(2).all(|p| p[0] < p[1]), "{seen:?}");
    }

    #[test]
    fn the_first_sample_is_not_measured_and_the_next_is() {
        let live = Arc::new(AtomicUsize::new(0));
        let w = Worker::spawn(
            {
                let live = Arc::clone(&live);
                move || Fake::new(&live)
            },
            Duration::from_millis(5),
            true,
        );
        // straight from the channel: `latest` skips the first sample when
        // this thread is held up for longer than the interval
        let next = || w.rx.recv_timeout(Duration::from_secs(30)).unwrap();
        let (first, second) = (next(), next());
        assert_eq!((first.uptime, first.measured), (1, false));
        assert_eq!((second.uptime, second.measured), (2, true));
    }

    #[test]
    fn dropping_the_worker_ends_its_thread_and_lets_the_sampler_go() {
        let live = Arc::new(AtomicUsize::new(0));
        // an interval that would sleep for an hour: the stop must wake it
        let w = Worker::spawn(
            {
                let live = Arc::clone(&live);
                move || Fake::new(&live)
            },
            Duration::from_secs(3600),
            true,
        );
        wait_for("a sample", || w.latest().is_some());
        assert_eq!(live.load(Ordering::SeqCst), 1);
        drop(w);
        wait_for("the thread is gone", || live.load(Ordering::SeqCst) == 0);
    }

    struct Boom(u32);

    impl Sampler for Boom {
        fn sample(&mut self, _procs: bool) -> Snapshot {
            self.0 += 1;
            if self.0 == 2 {
                panic!("boom 한글");
            }
            Snapshot::default()
        }
    }

    #[test]
    fn a_panicking_sampler_gives_an_error_snapshot_and_not_silence() {
        let w = Worker::spawn(|| Box::new(Boom(0)), Duration::from_millis(5), true);
        let mut error = None;
        wait_for("the error", || {
            error = w.latest().and_then(|s| s.error);
            error.is_some()
        });
        let text = error.unwrap();
        assert!(text.contains("boom 한글"), "{text}");
        // the thread ended: nothing more comes, and the end is not said twice
        std::thread::sleep(Duration::from_millis(60));
        assert!(w.latest().is_none());
        assert!(w.latest().is_none());
    }

    #[test]
    fn a_worker_that_ended_without_a_word_is_reported_once() {
        let (tx, rx) = channel();
        let w = Worker::detached(rx);
        tx.send(Snapshot::default()).unwrap();
        assert!(w.latest().is_some_and(|s| s.error.is_none()));
        assert!(w.latest().is_none(), "still alive: nothing new");
        drop(tx);
        let s = w.latest().expect("the end is said");
        assert!(s.error.is_some_and(|e| !e.is_empty()));
        assert!(w.latest().is_none(), "once");
    }

    #[test]
    fn a_pane_closed_during_a_slow_start_never_samples() {
        let samples = Arc::new(AtomicUsize::new(0));
        let s = Arc::clone(&samples);
        let w = Worker::spawn(
            move || {
                std::thread::sleep(Duration::from_millis(150));
                Box::new(Count(s))
            },
            Duration::from_millis(5),
            true,
        );
        drop(w);
        std::thread::sleep(Duration::from_millis(400));
        assert_eq!(samples.load(Ordering::SeqCst), 0);
    }

    struct Count(Arc<AtomicUsize>);

    impl Sampler for Count {
        fn sample(&mut self, _procs: bool) -> Snapshot {
            self.0.fetch_add(1, Ordering::SeqCst);
            Snapshot::default()
        }
    }

    /// Remembers what each sample was asked for.
    struct Rec(Arc<std::sync::Mutex<Vec<bool>>>);

    impl Sampler for Rec {
        fn sample(&mut self, procs: bool) -> Snapshot {
            self.0.lock().unwrap().push(procs);
            Snapshot::default()
        }
    }

    #[test]
    fn the_sampler_is_asked_for_processes_only_while_they_are_wanted() {
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let s = Arc::clone(&seen);
        let w = Worker::spawn(move || Box::new(Rec(s)), Duration::from_millis(5), false);
        // a sample is taken only when the one before has been read
        let read_until = |what: &str, done: &dyn Fn(&[bool]) -> bool| {
            wait_for(what, || {
                w.latest();
                done(&seen.lock().unwrap())
            });
        };
        read_until("three samples", &|all| all.len() >= 3);
        assert!(seen.lock().unwrap().iter().all(|&p| !p), "not wanted");
        w.want_procs(true);
        read_until("a wanting sample", &|all| all.contains(&true));
        // and not wanted again
        w.want_procs(false);
        // (one may be in the making: it is left out)
        let n = seen.lock().unwrap().len() + 1;
        read_until("more samples", &|all| all.len() >= n + 3);
        let all = seen.lock().unwrap().clone();
        assert!(all[n..].iter().all(|&p| !p), "{all:?}");
    }

    #[test]
    fn processes_sort_by_each_key_and_reverse() {
        let p = procs();
        // CPU: busiest first, ties by pid
        assert_eq!(
            pids(&p, &sort_order(&p, SortKey::Cpu, false)),
            [10, 20, 30, 5]
        );
        assert_eq!(
            pids(&p, &sort_order(&p, SortKey::Cpu, true)),
            [5, 30, 20, 10]
        );
        // memory: biggest first
        assert_eq!(
            pids(&p, &sort_order(&p, SortKey::Mem, false)),
            [10, 5, 30, 20]
        );
        assert_eq!(
            pids(&p, &sort_order(&p, SortKey::Mem, true)),
            [20, 30, 5, 10]
        );
        // PID: smallest first
        assert_eq!(
            pids(&p, &sort_order(&p, SortKey::Pid, false)),
            [5, 10, 20, 30]
        );
        assert_eq!(
            pids(&p, &sort_order(&p, SortKey::Pid, true)),
            [30, 20, 10, 5]
        );
        // name: a to z without regard to case
        assert_eq!(
            pids(&p, &sort_order(&p, SortKey::Name, false)),
            [20, 5, 10, 30]
        );
        assert_eq!(
            pids(&p, &sort_order(&p, SortKey::Name, true)),
            [30, 10, 5, 20]
        );
        assert!(sort_order(&[], SortKey::Cpu, false).is_empty());
    }

    #[test]
    fn a_process_carries_its_lowercase_name_made_once() {
        let p = ProcSnap::new(
            1,
            "u".into(),
            0.0,
            0,
            "Node 서버 HDIR".into(),
            String::new(),
        );
        assert_eq!(p.lname, "node 서버 hdir");
    }

    #[test]
    fn the_filter_matches_a_name_in_any_case_or_a_pid() {
        let p = procs();
        assert!(matches(&p[1], "node"));
        assert!(matches(&p[1], "서버"));
        assert!(matches(&p[1], "10"));
        assert!(matches(&p[3], "beta"));
        assert!(!matches(&p[3], "zsh"));
        assert!(matches(&p[0], ""));
    }

    #[test]
    fn the_top_processes_are_the_busiest_ones() {
        let p = procs();
        let top: Vec<u32> = top_by_cpu(&p, 3).iter().map(|x| x.pid).collect();
        assert_eq!(top, [10, 20, 30]);
        assert_eq!(top_by_cpu(&p, 10).len(), 4);
        assert!(top_by_cpu(&[], 5).is_empty());
    }

    /// The real thing, once: two samples of this computer.
    #[test]
    fn the_system_sampler_sees_this_computer_and_this_process() {
        let mut s = SysinfoSampler::new().expect("sysinfo starts");
        let first = s.sample(true);
        assert!(!first.measured, "the first sample has no CPU yet");
        std::thread::sleep(sysinfo::MINIMUM_CPU_UPDATE_INTERVAL);
        let snap = s.sample(true);
        assert!(snap.measured && !snap.procs_skipped);
        assert!(snap.error.is_none());
        assert!(!snap.cpu_cores.is_empty());
        assert!(snap.cpu_total >= 0.0);
        assert!(snap.mem_total > 0 && snap.mem_used <= snap.mem_total);
        assert!(snap.swap_used <= snap.swap_total);
        assert!(snap.uptime > 0);
        assert_eq!(snap.load.is_some(), cfg!(unix));
        assert!(snap.disks.iter().all(|d| d.total > 0 && d.used <= d.total));
        let me = snap
            .procs
            .iter()
            .find(|p| p.pid == std::process::id())
            .expect("this process is listed");
        assert!(!me.name.is_empty() && me.mem > 0);
        assert!(!me.user.is_empty());
    }

    #[test]
    fn the_system_sampler_leaves_the_processes_out_when_they_are_not_wanted() {
        let mut s = SysinfoSampler::new().expect("sysinfo starts");
        s.sample(true);
        std::thread::sleep(sysinfo::MINIMUM_CPU_UPDATE_INTERVAL);
        let snap = s.sample(false);
        assert!(snap.procs.is_empty() && snap.procs_skipped);
        // the rest is there
        assert!(snap.mem_total > 0 && !snap.cpu_cores.is_empty());
    }

    #[test]
    fn a_sampler_that_cannot_start_says_why_in_its_snapshot() {
        let snap = Failed("no access".into()).sample(true);
        assert_eq!(snap.error.as_deref(), Some("no access"));
        assert!(!snap.measured);
    }

    #[test]
    fn interfaces_that_the_samples_leave_out_get_their_rates_apart() {
        let counters = |list: &[(&str, u64, u64)]| -> Counters {
            list.iter()
                .map(|&(n, rx, tx)| (n.to_string(), (rx, tx)))
                .collect()
        };
        let listed = [NetSnap {
            name: "Wi-Fi".into(),
            rx: 7,
            tx: 7,
        }];
        let last = counters(&[("Wi-Fi", 0, 0), ("VPN", 1_000, 500), ("Reset", 900, 900)]);
        let now = counters(&[
            ("Wi-Fi", 100, 100),
            ("VPN", 5_000, 1_500),
            ("Reset", 10, 10),
            ("New", 1 << 40, 1 << 40),
        ]);
        let apart = rates_apart(&now, &last, &listed, 2.0);
        assert_eq!(
            apart
                .iter()
                .map(|n| (n.name.as_str(), n.rx, n.tx))
                .collect::<Vec<_>>(),
            [("New", 0, 0), ("Reset", 0, 0), ("VPN", 2_000, 500)]
        );
        // the total is of the others
        let s = Snapshot {
            nets: listed.to_vec(),
            nets_apart: apart,
            ..Snapshot::default()
        };
        assert_eq!(s.net_total(), (7, 7));
    }

    #[test]
    fn the_net_total_sums_the_interfaces_except_the_loopback() {
        let net = |name: &str, rx, tx| NetSnap {
            name: name.into(),
            rx,
            tx,
        };
        let s = Snapshot {
            nets: vec![
                net("a", 1, 2),
                net("b", 10, 20),
                net("lo", 1000, 1000),
                net("lo0", 5, 5),
            ],
            ..Snapshot::default()
        };
        assert_eq!(s.net_total(), (11, 22));
    }

    #[test]
    fn no_sample_is_taken_while_one_is_unread_so_an_error_is_never_replaced() {
        /// Numbered samples; the first one is an error.
        struct FailsOnce(Arc<AtomicUsize>);
        impl Sampler for FailsOnce {
            fn sample(&mut self, _procs: bool) -> Snapshot {
                let n = self.0.fetch_add(1, Ordering::SeqCst);
                Snapshot {
                    uptime: n as _,
                    error: (n == 0).then(|| "boom".into()),
                    ..Snapshot::default()
                }
            }
        }
        let samples = Arc::new(AtomicUsize::new(0));
        let w = Worker::spawn(
            {
                let samples = Arc::clone(&samples);
                move || Box::new(FailsOnce(samples))
            },
            Duration::from_millis(1),
            true,
        );
        wait_for("a sample", || w.rx.waiting() > 0);
        // long enough for many intervals: a worker that waits samples in none
        std::thread::sleep(Duration::from_millis(100));
        let (taken, queued) = (samples.load(Ordering::SeqCst), w.rx.waiting());
        eprintln!("HDIR-356 samples unread after 100ms: {taken} taken, {queued} waiting");
        assert_eq!((taken, queued), (1, 1));
        let next = || w.rx.recv_timeout(Duration::from_secs(30)).unwrap();
        assert_eq!(next().error.as_deref(), Some("boom"));
        // every sample taken arrives; reading lets the next one be taken
        for n in 1..5 {
            let s = next();
            assert_eq!((s.uptime, s.error), (n, None));
        }
    }
}
