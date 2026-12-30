//! The system monitor of a Windows server (HDIR-541), which has no `sh`: one
//! PowerShell that stays and prints a sample every two seconds
//! (`monitor_windows.ps1`), the parser of what it prints ([`parse`]) and the
//! sampler over the ssh session ([`WindowsSampler`]).
//!
//! It stays because its first look at the performance counters costs seconds
//! and each start another login. It ends when its stdin closes, which is what
//! killing the `ssh` on this side does, or after a time ([`LIFE`]): before
//! that the sampler starts the next one, which takes over with its first
//! sample. It only reads.

use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::i18n::t;
use crate::monitor::{DiskSnap, ProcSnap, Sampler, Snapshot, UNKNOWN};
use crate::monitor_remote::{CpuTimes, NetCount, OUTPUT_CAP, Raw, note_missing, sections};
use crate::ports_windows::{List, Listed, SharedList};
use crate::session::{RemoteSession, Stream, StreamHandle};

/// In the language of Windows PowerShell 5.1, which Windows has since 10 and
/// Server 2016. It holds nothing of the caller's.
///
/// It ends when its stdin does. The pipe that sshd on Windows gives is an
/// overlapped one, on which a plain read that has to wait never comes back:
/// so `FileStream` reads it as such, and where the handle is a plain one the
/// console's own stream does. (With a `SafeFileHandle` of its own: .NET closes
/// that of a stream it could not make when it clears it away, and the script
/// would take it for the end of its stdin.) It ends by itself after [`LIFE`] in
/// any case.
pub(crate) const SCRIPT: &str = include_str!("monitor_windows.ps1");

/// The line that ends a sample.
const END: &[u8] = b"@@hdir:end";

/// The first sample waits for PowerShell to start and to load the names of
/// the counters.
pub const FIRST_TIMEOUT: Duration = Duration::from_secs(40);
/// The ones after it come every two seconds.
pub const NEXT_TIMEOUT: Duration = Duration::from_secs(15);
/// How long after a failure another PowerShell is started.
pub const TRY_AGAIN: Duration = Duration::from_secs(10);
/// How long a PowerShell lives at most: one that is left over on a server
/// is seen by nobody.
#[cfg_attr(not(test), allow(dead_code))]
const LIFE: Duration = Duration::from_secs(15 * 60);
/// When the next one is started, to take over with its first sample.
const RENEW: Duration = Duration::from_secs(13 * 60);
/// So many samples that nobody takes (a minute of them: an editor covers the
/// screen) end the PowerShell; the next one asked for starts another.
const LEFT_ALONE: u32 = 30;
/// How long the end of the ssh is waited for once its output has ended.
const END_GRACE: Duration = Duration::from_secs(2);

/// How the scripts end where the server lets PowerShell run only a part of its
/// language (AppLocker, WDAC): nothing of them would work.
pub(crate) const LIMITED: i32 = 77;

/// Why a script of ours did not run.
pub(crate) fn not_run(code: Option<i32>) -> String {
    match code {
        Some(LIMITED) => t(
            "서버의 보안 정책이 PowerShell을 제한해서 쓸 수 없음 (제한된 언어 모드)",
            "Not available: the server's policy limits PowerShell (constrained language mode)",
        )
        .into(),
        // (what it wrote is in an encoding of its own)
        code => crate::tr!(
            "서버에서 PowerShell을 실행하지 못함 (종료 코드 {})",
            "PowerShell did not run on the server (exit code {})",
            code.unwrap_or(-1)
        ),
    }
}

/// The command for the server. The login shell may be cmd or either
/// PowerShell: it holds nothing that one of them reads in its own way.
pub fn sample_cmd() -> String {
    encoded(SCRIPT)
}

pub(crate) fn encoded(script: &str) -> String {
    // (a checkout on Windows may have put CRs in)
    let utf16: Vec<u8> = script
        .replace('\r', "")
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();
    format!(
        "powershell -NoProfile -NonInteractive -EncodedCommand {}",
        crate::clipboard::base64(&utf16)
    )
}

/// What one sample said. The CPU time of the processes is apart: a percentage
/// needs two samples.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Sample {
    pub raw: Raw,
    /// For each of `raw.procs`, in units of 100 ns; `None`: the login may not
    /// read it.
    pub ticks: Vec<Option<u64>>,
    /// When each of them started; `None`: the login may not read it.
    pub starts: Vec<Option<u64>>,
    /// The PowerShell itself, and what started it.
    pub own: Vec<u32>,
}

impl Sample {
    /// What ending a process compares with.
    fn list(&self) -> List {
        let procs = (self.raw.procs.iter())
            .zip(&self.starts)
            .map(|(p, start)| {
                let (name, start) = (p.name.clone(), *start);
                (p.pid, Listed { name, start })
            })
            .collect();
        List {
            procs,
            own: self.own.clone(),
        }
    }
}

pub fn parse(out: &[u8]) -> Result<Sample, String> {
    let text = String::from_utf8_lossy(out);
    let sec = sections(&text);
    let rows = |name: &str| -> Vec<Vec<&str>> {
        sec.get(name)
            .into_iter()
            .flatten()
            .map(|l| l.trim_end_matches('\r').split('\t').collect())
            .collect()
    };
    let num = |row: &[&str], i: usize| -> Option<u64> { row.get(i)?.trim().parse().ok() };
    let mut raw = Raw::default();
    if let Some(at) = rows("clock")
        .first()
        .and_then(|r| r[0].trim().parse::<f64>().ok())
        .filter(|at| at.is_finite() && *at >= 0.0)
    {
        raw.clock = Some(at);
        raw.uptime = at as u64;
    }
    // processor group and core, idle time, the time it was read (both in
    // units of 100 ns)
    let mut cores: Vec<((u64, u64), u64, u64)> = rows("cpu")
        .iter()
        .filter_map(|r| {
            let (group, core) = r[0].split_once(',')?;
            let core = (group.trim().parse().ok()?, core.trim().parse().ok()?);
            Some((core, num(r, 1)?, num(r, 2)?))
        })
        .collect();
    cores.sort_unstable();
    if !cores.is_empty() {
        let all: Vec<(u64, u64)> = cores.iter().map(|c| (c.1, c.2)).collect();
        let mean = |of: fn(&(u64, u64)) -> u64| {
            (all.iter().map(|c| u128::from(of(c))).sum::<u128>() / all.len() as u128) as u64
        };
        let times = |idle: u64, total: u64| CpuTimes {
            busy: total.saturating_sub(idle),
            total,
        };
        raw.cpu.push(times(mean(|c| c.0), mean(|c| c.1)));
        raw.cpu
            .extend(all.iter().map(|&(idle, total)| times(idle, total)));
    }
    if let Some((total, free)) = rows("mem")
        .first()
        .and_then(|r| Some((num(r, 0)?, num(r, 1)?)))
    {
        raw.mem_total = total;
        raw.mem_used = total.saturating_sub(free);
    }
    // pages used, pages in all, bytes in a page (none: no page file)
    if let Some((used, all, page)) = rows("swap")
        .first()
        .and_then(|r| Some((num(r, 0)?, num(r, 1)?, num(r, 2)?)))
    {
        raw.swap_total = all.saturating_mul(page);
        raw.swap_used = used.saturating_mul(page).min(raw.swap_total);
    }
    for r in rows("disk") {
        let (Some(total), Some(free)) = (num(&r, 1), num(&r, 2)) else {
            continue;
        };
        if total > 0 {
            raw.disks.push(DiskSnap {
                name: r.get(3).copied().unwrap_or_default().to_string(),
                mount: r[0].to_string(),
                used: total.saturating_sub(free),
                total,
            });
        }
    }
    for r in rows("net") {
        if let (Some(rx), Some(tx), Some(name)) = (num(&r, 0), num(&r, 1), r.get(2)) {
            let name = name.to_string();
            raw.nets.push(NetCount { name, rx, tx });
        }
    }
    let (mut ticks, mut starts) = (Vec::new(), Vec::new());
    for r in rows("ps") {
        let pid = r[0].trim().parse::<u32>().ok();
        if let (Some(pid), Some(mem), Some(name)) = (pid, num(&r, 2), r.get(3)) {
            let name = name.to_string();
            raw.procs.push(ProcSnap::new(
                pid,
                String::new(),
                0.0,
                mem,
                name,
                String::new(),
            ));
            ticks.push(num(&r, 1));
            starts.push(num(&r, 4));
        }
    }
    if raw.clock.is_none() && raw.mem_total == 0 && raw.procs.is_empty() {
        return Err(t(
            "서버의 PowerShell이 준 답을 읽을 수 없음",
            "Cannot read what the server's PowerShell answered",
        )
        .into());
    }
    for (section, missing, ko, en) in [
        ("cpu", raw.cpu.is_empty(), "CPU", "CPU"),
        ("mem", raw.mem_total == 0, "메모리", "memory"),
        // (no page file is no fault)
        ("swap", false, "페이지 파일", "page file"),
        ("disk", raw.disks.is_empty(), "디스크", "disks"),
        ("net", raw.nets.is_empty(), "네트워크", "network"),
        ("ps", raw.procs.is_empty(), "프로세스", "processes"),
    ] {
        // (a section that failed may have a part of its lines)
        if missing || sec.contains_key(format!("failed-{section}").as_str()) {
            raw.notes.push(note_missing(ko, en));
        }
    }
    let unknown = ticks.iter().filter(|t| t.is_none()).count();
    if unknown > 0 {
        raw.notes.push(crate::tr!(
            "프로세스 {unknown}개의 CPU: 이 로그인으로는 읽을 수 없음",
            "CPU of {unknown} processes: this login may not read it"
        ));
    }
    let own = (rows("own").iter())
        .filter_map(|r| r[0].trim().parse().ok())
        .collect();
    Ok(Sample {
        raw,
        ticks,
        starts,
        own,
    })
}

/// The screen's numbers of `cur`; `prev` is the sample before it and the
/// seconds between the two.
pub fn to_snapshot(cur: &Sample, prev: Option<(&Sample, f64)>) -> Snapshot {
    let mut snap =
        crate::monitor_remote::to_snapshot(&cur.raw, prev.map(|(p, s)| (&p.raw, s)), true);
    if cur.raw.cpu.is_empty() {
        snap.cpu_total = UNKNOWN;
    }
    for (p, _) in (snap.procs.iter_mut().zip(&cur.ticks)).filter(|(_, t)| t.is_none()) {
        p.cpu = UNKNOWN;
    }
    if let Some((prev, secs)) = prev {
        // (a number may be another process by now: its name goes with it)
        let before: std::collections::HashMap<(u32, &str), u64> = (prev.raw.procs.iter())
            .zip(&prev.ticks)
            .filter_map(|(p, t)| Some(((p.pid, p.name.as_str()), (*t)?)))
            .collect();
        for (p, t) in snap.procs.iter_mut().zip(&cur.ticks) {
            if let (Some(now), Some(was)) = (t, before.get(&(p.pid, p.name.as_str())))
                && secs > 0.0
            {
                p.cpu = (now.saturating_sub(*was) as f64 / 1e7 / secs * 100.0) as f32;
            }
        }
    }
    snap
}

/// The newest whole sample, and how its stream ended.
#[derive(Default)]
struct Inbox {
    newest: Option<Vec<u8>>,
    /// How many gave way to it.
    passed_over: u32,
    /// Told with the reason, when it is not the end of the command.
    ended: Option<Option<String>>,
}

type Shared = Arc<(Mutex<Inbox>, Condvar)>;

fn lock(shared: &Shared) -> MutexGuard<'_, Inbox> {
    shared.0.lock().unwrap_or_else(|e| e.into_inner())
}

/// Read samples of at most `cap` bytes until the stream ends; one that nobody
/// has taken gives way to the next. `false`: it was left alone and is to end.
fn read_samples(mut from: impl Read, shared: &Shared, cap: usize) -> bool {
    let mut have: Vec<u8> = Vec::new();
    let mut line_at = 0;
    let mut buf = [0u8; 8192];
    let why = loop {
        let n = match from.read(&mut buf) {
            Ok(0) | Err(_) => break None,
            Ok(n) => n,
        };
        have.extend_from_slice(&buf[..n]);
        while let Some(len) = have[line_at..].iter().position(|&b| b == b'\n') {
            let line = have[line_at..line_at + len].trim_ascii_end();
            line_at += len + 1;
            if line == END {
                let rest = have.split_off(line_at);
                let sample = std::mem::replace(&mut have, rest);
                line_at = 0;
                let mut inbox = lock(shared);
                let unread = inbox.newest.replace(sample).is_some();
                inbox.passed_over = if unread { inbox.passed_over + 1 } else { 0 };
                shared.1.notify_all();
                if inbox.passed_over >= LEFT_ALONE {
                    return false;
                }
            }
        }
        if have.len() > cap {
            break Some(crate::monitor_remote::cut_note());
        }
    };
    lock(shared).ended = Some(why);
    shared.1.notify_all();
    true
}

/// A PowerShell on the server; dropping it ends it.
struct Running {
    handle: Arc<dyn StreamHandle>,
    shared: Shared,
    answered: bool,
}

impl Running {
    fn start(stream: Stream) -> Self {
        let Stream {
            stdout,
            mut stderr,
            handle,
        } = stream;
        let shared = Shared::default();
        let inbox = Arc::clone(&shared);
        let own = Arc::clone(&handle);
        std::thread::spawn(move || {
            let ends = read_samples(stdout, &inbox, OUTPUT_CAP);
            // (its own exit code tells why it ended)
            if !ends || own.wait_for(END_GRACE).is_none() {
                own.kill();
            }
            // on unix an ended child stays until it is waited for
            own.wait();
        });
        // read so that it cannot fill up, and not shown: Windows writes it in
        // an encoding of its own
        std::thread::spawn(move || std::io::copy(&mut stderr, &mut std::io::sink()));
        Self {
            handle,
            shared,
            answered: false,
        }
    }

    /// Whether a sample waits; `None`: it has ended without one.
    fn has_sample(&self) -> Option<bool> {
        let inbox = lock(&self.shared);
        let has = inbox.newest.is_some();
        (has || inbox.ended.is_none()).then_some(has)
    }

    fn left_alone(&self) -> bool {
        lock(&self.shared).passed_over >= LEFT_ALONE
    }

    /// The newest sample that was not taken yet.
    fn newest(&mut self, closed: &AtomicBool, timeout: Duration) -> Result<Vec<u8>, String> {
        let deadline = Instant::now() + timeout;
        let mut inbox = lock(&self.shared);
        loop {
            if closed.load(Ordering::SeqCst) {
                return Err(crate::session::cancelled_msg().into());
            }
            if let Some(sample) = inbox.newest.take() {
                self.answered = true;
                return Ok(sample);
            }
            if let Some(why) = inbox.ended.take() {
                drop(inbox);
                return Err(why.unwrap_or_else(|| self.why_ended()));
            }
            if Instant::now() >= deadline {
                return Err(crate::session::timeout_msg().into());
            }
            inbox = (self.shared.1.wait_timeout(inbox, Duration::from_millis(20)))
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    fn why_ended(&self) -> String {
        match self.handle.wait_for(END_GRACE) {
            // ssh's own failure
            Some(Some(255)) => crate::session::disconnected_msg().into(),
            Some(Some(LIMITED)) => not_run(Some(LIMITED)),
            _ if self.answered => t(
                "서버의 PowerShell이 끝남: 다시 시작함",
                "The server's PowerShell ended: it is started again",
            )
            .into(),
            code => not_run(code.flatten()),
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.handle.kill();
    }
}

/// Samples a Windows server over its ssh session.
pub struct WindowsSampler {
    session: Arc<RemoteSession>,
    closed: Arc<AtomicBool>,
    first: Duration,
    next: Duration,
    again: Duration,
    renew: Duration,
    running: Option<Running>,
    /// When the next one is started beside it.
    renew_at: Instant,
    /// That one, until its first sample; and since when.
    coming: Option<(Running, Instant)>,
    prev: Option<(Sample, Instant)>,
    /// Why the last one failed, and until when no other is started.
    failed: Option<(String, Instant)>,
    /// Where the newest list of processes goes.
    list: SharedList,
    /// Held as long as the worker that owns the sampler lives.
    _reader: Arc<()>,
}

impl WindowsSampler {
    pub fn new(
        session: Arc<RemoteSession>,
        closed: Arc<AtomicBool>,
        readers: &Arc<()>,
        list: &SharedList,
    ) -> Self {
        Self {
            session,
            closed,
            first: FIRST_TIMEOUT,
            next: NEXT_TIMEOUT,
            again: TRY_AGAIN,
            renew: RENEW,
            running: None,
            renew_at: Instant::now(),
            coming: None,
            prev: None,
            failed: None,
            list: Arc::clone(list),
            _reader: Arc::clone(readers),
        }
    }

    /// With other limits: for the first sample, for each after it, and until
    /// another start.
    pub fn with_limits(mut self, first: Duration, next: Duration, again: Duration) -> Self {
        (self.first, self.next, self.again) = (first, next, again);
        self
    }

    /// The PowerShell ends by itself some day: in time before that another
    /// one starts, and takes its place once it has a sample. Where it cannot,
    /// nothing is told as long as the old one answers.
    fn take_over(&mut self) {
        let now = Instant::now();
        if let Some((coming, since)) = self.coming.take() {
            match coming.has_sample() {
                Some(true) => {
                    self.running = Some(coming);
                    self.renew_at = since + self.renew;
                }
                Some(false) if since.elapsed() < self.first => {
                    self.coming = Some((coming, since));
                }
                _ => self.renew_at = now + self.again,
            }
        } else if self.running.is_some() && now >= self.renew_at {
            match self.session.windows_stream(&sample_cmd()) {
                Ok(stream) => self.coming = Some((Running::start(stream), now)),
                Err(_) => self.renew_at = now + self.again,
            }
        }
    }

    /// The newest sample of the one that runs, or of the next one where that
    /// has failed.
    fn newest(&mut self) -> Result<Vec<u8>, String> {
        loop {
            let Some(running) = &mut self.running else {
                return Err(crate::session::cancelled_msg().into());
            };
            let limit = match running.answered {
                true => self.next,
                false => self.first,
            };
            let why = match running.newest(&self.closed, limit) {
                Err(why) if !self.closed.load(Ordering::SeqCst) => why,
                got => return got,
            };
            match self.coming.take() {
                Some((coming, since)) if coming.has_sample().is_some() => {
                    self.running = Some(coming);
                    self.renew_at = since + self.renew;
                }
                _ => return Err(why),
            }
        }
    }

    fn run(&mut self, procs: bool) -> Result<Snapshot, String> {
        if self.closed.load(Ordering::SeqCst) {
            return Err(crate::session::cancelled_msg().into());
        }
        self.take_over();
        if self.running.as_ref().is_some_and(Running::left_alone) {
            self.running = None;
            self.coming = None;
            self.prev = None;
        }
        let running = match self.running.take() {
            Some(running) => running,
            None => {
                let stream = self.session.windows_stream(&sample_cmd());
                self.renew_at = Instant::now() + self.renew;
                Running::start(stream.map_err(|e| e.message())?)
            }
        };
        self.running = Some(running);
        let mut sample = parse(&self.newest()?)?;
        // the first one after a change may be older than the last one before
        if let Some((prev, _)) = &self.prev
            && let (Some(a), Some(b)) = (prev.raw.clock, sample.raw.clock)
            && b <= a
        {
            sample = parse(&self.newest()?)?;
        }
        // (without `procs` the rows on screen stay older ones)
        crate::ports_windows::keep_sample(&self.list, sample.list(), procs);
        let now = Instant::now();
        let snap = match &self.prev {
            Some((p, at)) => {
                // the server's clock, ours where it gave none
                let secs = match (p.raw.clock, sample.raw.clock) {
                    (Some(a), Some(b)) if b > a => b - a,
                    _ => now.duration_since(*at).as_secs_f64(),
                };
                to_snapshot(&sample, Some((p, secs.max(0.2))))
            }
            None => to_snapshot(&sample, None),
        };
        self.prev = Some((sample, now));
        Ok(snap)
    }
}

impl Sampler for WindowsSampler {
    fn sample(&mut self, procs: bool) -> Snapshot {
        let error = |why: String| Snapshot {
            error: Some(why),
            ..Snapshot::default()
        };
        if let Some((why, until)) = &self.failed
            && Instant::now() < *until
        {
            return error(why.clone());
        }
        self.failed = None;
        match self.run(procs) {
            Ok(mut snap) => {
                if !procs {
                    snap.procs.clear();
                    snap.procs_skipped = true;
                }
                snap
            }
            Err(why) => {
                self.running = None;
                self.coming = None;
                self.prev = None;
                self.failed = Some((why.clone(), Instant::now() + self.again));
                error(why)
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests;
