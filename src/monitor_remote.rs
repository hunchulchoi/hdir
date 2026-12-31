//! The system monitor of a server (HDIR-187 part 2): the one `sh -c` script
//! that prints every number the pane needs ([`sample_cmd`]), the parsers of
//! what it prints ([`parse_sample`]), the rates and percentages between two
//! samples ([`to_snapshot`]) and the sampler that runs the script over the
//! ssh session on a worker ([`RemoteSampler`]).
//!
//! Building and parsing are pure; only [`run_bounded`] and the sampler touch
//! ssh, and only on the worker thread.

use crate::monitor::{DiskSnap, NetSnap, ProcSnap, Snapshot};
use crate::remote::RemoteOs;

/// Starts the line that names the section that follows.
pub const SECTION: &str = "@@hdir:";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CpuTimes {
    pub busy: u64,
    pub total: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetCount {
    pub name: String,
    pub rx: u64,
    pub tx: u64,
}

/// What one run of the script said, before any difference between two runs
/// is taken.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Raw {
    /// The `cpu` line first, then one per core (empty: the server does not
    /// tell).
    pub cpu: Vec<CpuTimes>,
    /// A percentage the server gave without needing two samples (BSD).
    pub cpu_hint: Option<f32>,
    pub load: Option<(f64, f64, f64)>,
    pub mem_used: u64,
    pub mem_total: u64,
    pub swap_used: u64,
    pub swap_total: u64,
    pub uptime: u64,
    /// The server's own clock in seconds (`/proc/uptime`), for rates.
    pub clock: Option<f64>,
    pub disks: Vec<DiskSnap>,
    pub nets: Vec<NetCount>,
    pub procs: Vec<ProcSnap>,
    pub notes: Vec<String>,
}

const LINUX_PART: &str = "\
echo '@@hdir:cpu'; awk '/^cpu/' /proc/stat 2>/dev/null; \
echo '@@hdir:mem'; awk '/^(MemTotal|MemAvailable|MemFree|Buffers|Cached|SwapTotal|SwapFree):/' /proc/meminfo 2>/dev/null; \
echo '@@hdir:load'; cat /proc/loadavg 2>/dev/null; \
echo '@@hdir:up'; cat /proc/uptime 2>/dev/null; \
echo '@@hdir:net'; cat /proc/net/dev 2>/dev/null; \
echo '@@hdir:disk'; df -P 2>/dev/null; ";

const LINUX_PS: &str = "\
echo '@@hdir:ps'; { ps -eo 'pid=,pcpu=,rss=,user:32=,comm=' || ps -eo 'pid=,pcpu=,rss=,user=,comm='; } 2>/dev/null \
| sort -k2,2nr -k3,3nr | head -n 500; ";

const BSD_PART: &str = "\
echo '@@hdir:os'; uname -s 2>/dev/null; \
echo '@@hdir:ncpu'; sysctl -n hw.ncpu 2>/dev/null; \
echo '@@hdir:load'; sysctl -n vm.loadavg 2>/dev/null; \
echo '@@hdir:memsize'; { sysctl -n hw.memsize || sysctl -n hw.physmem; } 2>/dev/null; \
echo '@@hdir:vmstat'; vm_stat 2>/dev/null; \
echo '@@hdir:swap'; sysctl -n vm.swapusage 2>/dev/null; \
echo '@@hdir:boot'; sysctl -n kern.boottime 2>/dev/null; \
echo '@@hdir:now'; date +%s 2>/dev/null; \
echo '@@hdir:net'; netstat -ibn 2>/dev/null; \
echo '@@hdir:disk'; df -P -k 2>/dev/null; ";

const BSD_PS: &str = "\
echo '@@hdir:ps'; ps -axo 'pid=,pcpu=,rss=,user=,comm=' 2>/dev/null \
| sort -k2,2nr -k3,3nr | head -n 500; ";

const LINUX_LOAD: &str = "\
echo '@@hdir:cpu'; awk '/^cpu /' /proc/stat 2>/dev/null; \
echo '@@hdir:mem'; awk '/^(MemTotal|MemAvailable|MemFree|Buffers|Cached):/' /proc/meminfo 2>/dev/null; ";

/// (all the processes as one line of `ps`)
const BSD_LOAD: &str = "\
echo '@@hdir:ncpu'; sysctl -n hw.ncpu 2>/dev/null; \
echo '@@hdir:memsize'; { sysctl -n hw.memsize || sysctl -n hw.physmem; } 2>/dev/null; \
echo '@@hdir:vmstat'; vm_stat 2>/dev/null; \
echo '@@hdir:ps'; ps -axo 'pcpu=' 2>/dev/null | awk '{ s += $1 } END { if (NR) print 1, s + 0, 0, \"all\", \"all\" }'; ";

/// `ss`, `lsof` and `sysctl` live in `/usr/sbin` or `/sbin`, which a user's
/// PATH on RHEL-family servers often lacks.
pub const SCRIPT_HEAD: &str =
    "LC_ALL=C; export LC_ALL; PATH=/usr/sbin:/sbin${PATH:+:$PATH}; export PATH; ";

/// What a script may print at most: the session reads all of it, so the
/// server's side stops a runaway tool.
pub const OUTPUT_CAP: usize = 4 * 1024 * 1024;

/// The note for an output that reached [`OUTPUT_CAP`] and was cut there.
pub fn cut_note() -> String {
    crate::i18n::t("서버 출력이 4 MiB에서 잘림", "server output cut at 4 MiB").to_string()
}

/// The remote command that prints every section.
///
/// It is `sh -c '<script>'` (a fish or csh login shell does not read POSIX
/// syntax); the script has no value from the caller, so only the wrapper
/// quotes. Each section starts with a `@@hdir:<name>` line.
pub fn sample_cmd(os: &RemoteOs, procs: bool) -> Vec<u8> {
    let linux = format!("{LINUX_PART}{}", if procs { LINUX_PS } else { "" });
    let bsd = format!("{BSD_PART}{}", if procs { BSD_PS } else { "" });
    let body = match os {
        RemoteOs::Linux => linux,
        RemoteOs::Bsd => bsd,
        RemoteOs::Other(_) => format!("if [ -r /proc/stat ]; then {linux}else {bsd}fi; "),
    };
    as_command(&body, OUTPUT_CAP)
}

fn as_command(body: &str, cap: usize) -> Vec<u8> {
    let script = format!("{SCRIPT_HEAD}{{ {body}}} | head -c {cap}; true");
    let mut cmd = b"sh -c ".to_vec();
    cmd.extend(crate::remote::sh_quote(script.as_bytes()));
    cmd
}

/// The processor and the memory alone, for the top line
/// ([`crate::server_load`]): nothing that can hang (`df`) and nothing long.
/// The answer is one of [`sample_cmd`]'s with most sections left out.
pub fn load_cmd(os: &RemoteOs) -> Vec<u8> {
    let body = match os {
        RemoteOs::Linux => LINUX_LOAD.to_string(),
        RemoteOs::Bsd => BSD_LOAD.to_string(),
        RemoteOs::Other(_) => {
            format!("if [ -r /proc/stat ]; then {LINUX_LOAD}else {BSD_LOAD}fi; ")
        }
    };
    as_command(&body, 64 * 1024)
}

/// The use of the processor between two answers, or the one the server gave
/// by itself. `None`: another answer is needed (the first one, or a server
/// that was started anew counts from nothing).
pub fn cpu_between(cur: &Raw, prev: Option<&Raw>) -> Option<f32> {
    let Some(&now) = cur.cpu.first() else {
        return cur.cpu_hint;
    };
    let was = *prev?.cpu.first()?;
    (now.total > was.total).then(|| percent(now, was))
}

/// The lines of each section, by name.
pub(crate) fn sections(out: &str) -> std::collections::HashMap<&str, Vec<&str>> {
    let mut map: std::collections::HashMap<&str, Vec<&str>> = std::collections::HashMap::new();
    let mut cur: Option<&str> = None;
    for line in out.lines() {
        if let Some(name) = line.strip_prefix(SECTION) {
            cur = Some(name.trim());
            map.entry(name.trim()).or_default();
        } else if let Some(c) = cur {
            map.entry(c).or_default().push(line);
        }
    }
    map
}

fn num(s: &str) -> Option<u64> {
    s.trim().parse().ok()
}

fn parse_cpu(lines: &[&str]) -> Vec<CpuTimes> {
    lines
        .iter()
        .filter_map(|l| {
            let mut it = l.split_whitespace();
            let name = it.next()?;
            if !name.starts_with("cpu") {
                return None;
            }
            let v: Vec<u64> = it.take(8).filter_map(num).collect();
            if v.len() < 4 {
                return None;
            }
            let total = v.iter().fold(0u64, |a, &x| a.saturating_add(x));
            let idle = v[3].saturating_add(v.get(4).copied().unwrap_or(0));
            Some(CpuTimes {
                busy: total.saturating_sub(idle),
                total,
            })
        })
        .collect()
}

/// `(mem_total, mem_used, swap_total, swap_used)` in bytes.
fn parse_meminfo(lines: &[&str]) -> (u64, u64, u64, u64) {
    let get = |key: &str| -> Option<u64> {
        lines.iter().find_map(|l| {
            let rest = l.strip_prefix(key)?.strip_prefix(':')?;
            Some(num(rest.split_whitespace().next()?)?.saturating_mul(1024))
        })
    };
    let total = get("MemTotal").unwrap_or(0);
    let used = match get("MemAvailable") {
        Some(a) => total.saturating_sub(a),
        None => total.saturating_sub(
            get("MemFree")
                .unwrap_or(0)
                .saturating_add(get("Buffers").unwrap_or(0))
                .saturating_add(get("Cached").unwrap_or(0)),
        ),
    };
    let st = get("SwapTotal").unwrap_or(0);
    let su = st.saturating_sub(get("SwapFree").unwrap_or(0));
    (total, used, st, su)
}

fn parse_load(lines: &[&str]) -> Option<(f64, f64, f64)> {
    let l = lines.first()?.replace(['{', '}'], " ");
    let mut it = l.split_whitespace().map(|x| x.parse::<f64>());
    Some((it.next()?.ok()?, it.next()?.ok()?, it.next()?.ok()?))
}

pub(crate) fn parse_proc_net(lines: &[&str]) -> Vec<NetCount> {
    lines
        .iter()
        .filter_map(|l| {
            let (name, rest) = l.split_once(':')?;
            let f: Vec<&str> = rest.split_whitespace().collect();
            Some(NetCount {
                name: name.trim().to_string(),
                rx: num(f.first()?)?,
                tx: num(f.get(8)?)?,
            })
        })
        .collect()
}

/// BSD `netstat -ibn`: the `<Link#>` row of each interface; the columns are
/// counted from the right (a row may lack the address).
pub(crate) fn parse_bsd_net(lines: &[&str]) -> Vec<NetCount> {
    let Some(head) = lines
        .first()
        .map(|l| l.split_whitespace().collect::<Vec<_>>())
    else {
        return Vec::new();
    };
    let from_right = |name: &str| head.iter().position(|h| *h == name).map(|i| head.len() - i);
    let (Some(ri), Some(ro)) = (from_right("Ibytes"), from_right("Obytes")) else {
        return Vec::new();
    };
    let mut seen = std::collections::HashSet::new();
    lines
        .iter()
        .skip(1)
        .filter_map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            if f.len() < 4 || !f[2].starts_with("<Link#") || !seen.insert(f[0].to_string()) {
                return None;
            }
            Some(NetCount {
                name: f[0].to_string(),
                rx: num(f.get(f.len().checked_sub(ri)?)?)?,
                tx: num(f.get(f.len().checked_sub(ro)?)?)?,
            })
        })
        .collect()
}

fn parse_df(lines: &[&str]) -> Vec<DiskSnap> {
    let mut disks: Vec<DiskSnap> = Vec::new();
    for l in lines.iter().skip(1) {
        let f: Vec<&str> = l.split_whitespace().collect();
        // the capacity column ends in `%` and the three before it are numbers
        let Some(i) = (3..f.len())
            .find(|&i| f[i].ends_with('%') && f[i - 3..i].iter().all(|x| x.parse::<u64>().is_ok()))
        else {
            continue;
        };
        let (Some(total), Some(used)) = (num(f[i - 3]), num(f[i - 2])) else {
            continue;
        };
        let (total, used) = (total.saturating_mul(1024), used.saturating_mul(1024));
        let name = f[..i - 3].join(" ");
        let pseudo = matches!(
            name.as_str(),
            "tmpfs" | "devtmpfs" | "udev" | "devfs" | "none" | "shm" | "efivarfs"
        );
        if total == 0 || pseudo || name.starts_with("/dev/loop") {
            continue;
        }
        // volumes of one container report the same numbers
        if disks.iter().any(|d| d.total == total && d.used == used) {
            continue;
        }
        disks.push(DiskSnap {
            name,
            mount: f[i + 1..].join(" "),
            used,
            total,
        });
    }
    disks
}

fn parse_ps(lines: &[&str]) -> Vec<ProcSnap> {
    lines
        .iter()
        .filter_map(|l| {
            let mut rest = l.trim_start();
            let mut tok = [""; 4];
            for t in &mut tok {
                let end = rest.find(char::is_whitespace)?;
                *t = &rest[..end];
                rest = rest[end..].trim_start();
            }
            let comm = rest.trim_end();
            if comm.is_empty() {
                return None;
            }
            let pid: u32 = tok[0].parse().ok()?;
            let cpu: f32 = tok[1].parse().ok()?;
            let rss: u64 = tok[2].parse().ok()?;
            // a path shows by its last part; the whole is the command
            let name = if comm.starts_with('/') {
                comm.rsplit('/')
                    .next()
                    .filter(|n| !n.is_empty())
                    .unwrap_or(comm)
            } else {
                comm
            };
            let cmd = if name == comm {
                String::new()
            } else {
                comm.to_string()
            };
            Some(ProcSnap::new(
                pid,
                tok[3].to_string(),
                cpu,
                rss.saturating_mul(1024),
                name.to_string(),
                cmd,
            ))
        })
        .collect()
}

/// Bytes of `2048.00M`, `1.5G`.
fn parse_size(s: &str) -> Option<u64> {
    let s = s.trim();
    let (digits, mult) = [
        ("K", 1024.0),
        ("M", 1048576.0),
        ("G", 1073741824.0),
        ("T", 1099511627776.0),
    ]
    .into_iter()
    .find_map(|(unit, mult)| s.strip_suffix(unit).map(|d| (d, mult)))?;
    Some((digits.parse::<f64>().ok()? * mult) as u64)
}

/// `(total, used)` of `vm.swapusage`.
fn parse_swap(lines: &[&str]) -> (u64, u64) {
    let text = lines.join(" ");
    let get = |key: &str| {
        let i = text.find(&format!("{key} = "))? + key.len() + 3;
        parse_size(text[i..].split_whitespace().next()?)
    };
    (get("total").unwrap_or(0), get("used").unwrap_or(0))
}

/// `(used)` from `vm_stat`: active, wired and compressor pages.
fn parse_vm_stat(lines: &[&str]) -> Option<u64> {
    let size: u64 = lines
        .first()?
        .split("page size of ")
        .nth(1)?
        .split_whitespace()
        .next()?
        .parse()
        .ok()?;
    let pages = |key: &str| -> u64 {
        lines
            .iter()
            .find_map(|l| {
                let rest = l.strip_prefix(key)?.strip_prefix(':')?;
                num(rest.trim().trim_end_matches('.'))
            })
            .unwrap_or(0)
    };
    let pages_used = pages("Pages active")
        .saturating_add(pages("Pages wired down"))
        .saturating_add(pages("Pages occupied by compressor"));
    Some(pages_used.saturating_mul(size))
}

pub(crate) fn note_missing(what_ko: &str, what_en: &str) -> String {
    crate::tr!(
        "{what_ko}: 이 서버에서 알 수 없음",
        "{what_en}: not available on this server"
    )
}

pub fn parse_sample(out: &[u8], procs: bool) -> Result<Raw, String> {
    let text = String::from_utf8_lossy(out);
    let sec = sections(&text);
    if sec.is_empty() {
        return Err(crate::session::first_line(
            out,
            &crate::tr!("서버가 빈 응답을 보냄", "The server sent nothing"),
        ));
    }
    let get = |n: &str| sec.get(n).map(Vec::as_slice).unwrap_or(&[]);
    let mut raw = Raw {
        cpu: parse_cpu(get("cpu")),
        load: parse_load(get("load")),
        ..Raw::default()
    };
    let mut notes = Vec::new();
    // memory: /proc/meminfo, or sysctl + vm_stat
    if !get("mem").is_empty() {
        (raw.mem_total, raw.mem_used, raw.swap_total, raw.swap_used) = parse_meminfo(get("mem"));
    } else if let Some(total) = get("memsize").first().and_then(|l| num(l)) {
        match parse_vm_stat(get("vmstat")) {
            Some(used) => {
                raw.mem_total = total;
                raw.mem_used = used;
            }
            None => notes.push(note_missing("메모리 사용량", "memory use")),
        }
        (raw.swap_total, raw.swap_used) = parse_swap(get("swap"));
    } else {
        notes.push(note_missing("메모리", "memory"));
    }
    if let Some(l) = get("up").first() {
        let mut it = l.split_whitespace();
        if let Some(c) = it.next().and_then(|x| x.parse::<f64>().ok()) {
            raw.clock = Some(c);
            raw.uptime = c as u64;
        }
    } else if let (Some(boot), Some(now)) = (
        get("boot").first().and_then(|l| {
            let i = l.find("sec = ")? + 6;
            num(l[i..].split(',').next()?)
        }),
        get("now").first().and_then(|l| num(l)),
    ) {
        raw.uptime = now.saturating_sub(boot);
    }
    raw.nets = if sec.contains_key("os") || sec.contains_key("memsize") {
        parse_bsd_net(get("net"))
    } else {
        parse_proc_net(get("net"))
    };
    raw.disks = parse_df(get("disk"));
    raw.procs = parse_ps(get("ps"));
    let ncpu: usize = get("ncpu")
        .first()
        .and_then(|l| l.trim().parse().ok())
        .unwrap_or(0);
    if raw.cpu.is_empty() && ncpu > 0 && !raw.procs.is_empty() {
        let sum: f32 = raw.procs.iter().map(|p| p.cpu).sum();
        raw.cpu_hint = Some((sum / ncpu as f32).clamp(0.0, 100.0));
    }
    if raw.cpu.is_empty() && raw.cpu_hint.is_none() {
        notes.push(note_missing("CPU", "CPU"));
    }
    if raw.nets.is_empty() {
        notes.push(note_missing("네트워크", "network"));
    }
    if raw.disks.is_empty() {
        notes.push(note_missing("디스크", "disks"));
    }
    if procs && raw.procs.is_empty() {
        notes.push(note_missing("프로세스", "processes"));
    }
    if out.len() >= OUTPUT_CAP {
        notes.push(cut_note());
    }
    raw.notes = notes;
    Ok(raw)
}

fn percent(cur: CpuTimes, prev: CpuTimes) -> f32 {
    let dt = cur.total.saturating_sub(prev.total);
    let db = cur.busy.saturating_sub(prev.busy);
    if dt == 0 {
        0.0
    } else {
        (db as f32 / dt as f32 * 100.0).clamp(0.0, 100.0)
    }
}

/// The snapshot of `cur`; `prev` is the run before it and the seconds
/// between the two.
pub fn to_snapshot(cur: &Raw, prev: Option<(&Raw, f64)>, procs: bool) -> Snapshot {
    let mut cpu_total = cur.cpu_hint.unwrap_or(0.0);
    let mut cpu_cores = Vec::new();
    if let Some((p, _)) = prev {
        if let (Some(&c), Some(&b)) = (cur.cpu.first(), p.cpu.first()) {
            cpu_total = percent(c, b);
        }
        if cur.cpu.len() == p.cpu.len() {
            cpu_cores = cur
                .cpu
                .iter()
                .zip(&p.cpu)
                .skip(1)
                .map(|(c, b)| percent(*c, *b))
                .collect();
        }
    } else {
        cpu_cores = vec![0.0; cur.cpu.len().saturating_sub(1)];
    }
    let nets =
        cur.nets
            .iter()
            .map(|n| {
                let (rx, tx) = match prev {
                    Some((p, secs)) if secs > 0.0 => p
                        .nets
                        .iter()
                        .find(|o| o.name == n.name)
                        .map_or((0, 0), |o| {
                            let per = |a: u64, b: u64| (a.saturating_sub(b) as f64 / secs) as u64;
                            (per(n.rx, o.rx), per(n.tx, o.tx))
                        }),
                    _ => (0, 0),
                };
                NetSnap {
                    name: n.name.clone(),
                    rx,
                    tx,
                }
            })
            .collect();
    Snapshot {
        nets_apart: Vec::new(),
        measured: prev.is_some(),
        cpu_total,
        cpu_cores,
        load: cur.load,
        mem_used: cur.mem_used,
        mem_total: cur.mem_total,
        swap_used: cur.swap_used,
        swap_total: cur.swap_total,
        disks: cur.disks.clone(),
        nets,
        uptime: cur.uptime,
        procs: if procs { cur.procs.clone() } else { Vec::new() },
        error: None,
        procs_skipped: !procs,
        notes: cur.notes.clone(),
    }
}

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::monitor::Sampler;
use crate::session::{CmdOutput, RemoteSession};

/// The pane's end: dropping it tells the sampler's commands to stop.
pub struct CloseGuard(Arc<AtomicBool>);

impl CloseGuard {
    pub fn new() -> Self {
        Self(Arc::new(AtomicBool::new(false)))
    }

    pub fn flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.0)
    }
}

impl Default for CloseGuard {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for CloseGuard {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

/// How long one run of the sampling script may take.
pub const SAMPLE_TIMEOUT: Duration = Duration::from_secs(10);
/// How often a server is sampled.
pub const REMOTE_EVERY: Duration = Duration::from_secs(2);

/// Run `cmd` over the session, stopped when `closed` is set or `timeout`
/// passes. Blocks: a worker only.
pub fn run_bounded(
    session: &Arc<RemoteSession>,
    cmd: &[u8],
    closed: &AtomicBool,
    timeout: Duration,
) -> Result<CmdOutput, String> {
    if closed.load(Ordering::SeqCst) {
        return Err(crate::session::cancelled_msg().to_string());
    }
    // the command runs on a helper so that a server (or a Cmd) that does
    // not answer cannot keep this thread past the timeout
    let stop = Arc::new(AtomicBool::new(false));
    let (tx, rx) = std::sync::mpsc::channel();
    {
        let (session, cmd, stop) = (Arc::clone(session), cmd.to_vec(), Arc::clone(&stop));
        std::thread::spawn(move || {
            let _ = tx.send(session.exec_cancellable_quiet(&cmd, &stop));
        });
    }
    let deadline = Instant::now() + timeout;
    loop {
        match rx.recv_timeout(Duration::from_millis(20)) {
            Ok(r) => return r.map_err(|e| e.message()),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                return Err(crate::session::cancelled_msg().to_string());
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
        }
        let why = if closed.load(Ordering::SeqCst) {
            Some(crate::session::cancelled_msg())
        } else if Instant::now() >= deadline {
            Some(crate::session::timeout_msg())
        } else {
            None
        };
        if let Some(why) = why {
            stop.store(true, Ordering::SeqCst);
            // a closed pane may be hdir quitting: the helper is what kills
            // the ssh, so it is let finish (it says so at once)
            if closed.load(Ordering::SeqCst) {
                let _ = rx.recv_timeout(session.stop_grace());
            }
            return Err(why.to_string());
        }
    }
}

/// Run `script` (one that ends when its stdin closes:
/// [`crate::remote::until_stdin_closes`]) over the session with stdin held
/// open, stopped when `closed` is set or `timeout` passes. Stopping it
/// kills the local `ssh`, which closes the stdin and so stops the program
/// on the server too (unlike [`run_bounded`], where the server goes on).
/// Up to `cap` bytes of each output are kept; once it has ended, its
/// outputs are read for [`READ_GRACE`] at most (something it started may
/// hold them open). Blocks: a worker only.
pub fn run_streamed(
    session: &Arc<RemoteSession>,
    script: &[u8],
    closed: &AtomicBool,
    timeout: Duration,
    cap: usize,
) -> Result<CmdOutput, String> {
    run_streamed_tail(session, script, closed, timeout, cap, 0)
}

/// [`run_streamed`], where a stderr over the cap keeps its last `tail` bytes
/// in place of the last ones under it (a script's own last line).
pub fn run_streamed_tail(
    session: &Arc<RemoteSession>,
    script: &[u8],
    closed: &AtomicBool,
    timeout: Duration,
    cap: usize,
    tail: usize,
) -> Result<CmdOutput, String> {
    if closed.load(Ordering::SeqCst) {
        return Err(crate::session::cancelled_msg().to_string());
    }
    let stream = session.follow_stream(script).map_err(|e| e.message())?;
    collect(stream, closed, timeout, cap, tail)
}

/// Wait for the end of `stream` as [`run_streamed_tail`] does.
pub(crate) fn collect(
    stream: crate::session::Stream,
    closed: &AtomicBool,
    timeout: Duration,
    cap: usize,
    tail: usize,
) -> Result<CmdOutput, String> {
    collect_to(stream, closed, timeout, cap, tail, "")
}

/// Whether the last line of `out` is `last`, and is here as a whole.
fn ends_with_line(out: &[u8], last: &str) -> bool {
    let Some(out) = out.strip_suffix(b"\n") else {
        return false;
    };
    let out = out.strip_suffix(b"\r").unwrap_or(out);
    out.strip_suffix(last.as_bytes())
        .is_some_and(|before| before.is_empty() || before.ends_with(b"\n"))
}

/// The same, but an output whose last line is `last` is whole and a success:
/// the end of the session is not waited for. Empty: there is no such line.
pub(crate) fn collect_to(
    stream: crate::session::Stream,
    closed: &AtomicBool,
    timeout: Duration,
    cap: usize,
    tail: usize,
    last: &str,
) -> Result<CmdOutput, String> {
    use std::io::Read;
    // each reader hands over what it has read so far as it goes, so a
    // pipe held open after the end costs at most the grace
    let read = |mut r: Box<dyn Read + Send>, tail: usize| {
        let got = Arc::new(std::sync::Mutex::new(Vec::new()));
        let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
        let keep = Arc::clone(&got);
        std::thread::spawn(move || {
            let mut buf = [0u8; 8192];
            while let Ok(n) = r.read(&mut buf) {
                if n == 0 {
                    break;
                }
                let mut out = keep.lock().unwrap_or_else(|e| e.into_inner());
                out.extend_from_slice(&buf[..n]);
                let over = out.len().saturating_sub(cap);
                if over > 0 {
                    let from = cap - tail.min(cap);
                    out.drain(from..from + over);
                }
            }
            let _ = done_tx.send(());
        });
        (got, done_rx)
    };
    let (out, err) = (read(stream.stdout, 0), read(stream.stderr, tail));
    let deadline = Instant::now() + timeout;
    let whole = || {
        !last.is_empty() && ends_with_line(&out.0.lock().unwrap_or_else(|e| e.into_inner()), last)
    };
    let (code, grace) = loop {
        if let Some(code) = stream.handle.wait_for(Duration::from_millis(20)) {
            break (code, READ_GRACE);
        }
        if whole() {
            // (the last line is printed by a script that got to its end)
            stream.handle.kill();
            let _ = stream.handle.wait_for(READ_GRACE);
            // (a shared connection holds the pipes until the session ends)
            break (Some(0), Duration::ZERO);
        }
        let why = if closed.load(Ordering::SeqCst) {
            Some(crate::session::cancelled_msg().to_string())
        } else if Instant::now() >= deadline {
            // the systemd job or the docker daemon may still finish it
            Some(crate::tr!(
                "시간 초과: 서버에서는 끝났을 수도 있음 (목록을 확인하세요)",
                "Timed out; the server may still have finished it (check the list)"
            ))
        } else {
            None
        };
        if let Some(why) = why {
            stream.handle.kill();
            let _ = stream.handle.wait_for(READ_GRACE);
            return Err(why);
        }
    };
    let until = Instant::now() + grace;
    let take = |(got, done): (
        Arc<std::sync::Mutex<Vec<u8>>>,
        std::sync::mpsc::Receiver<()>,
    )| {
        let _ = done.recv_timeout(until.saturating_duration_since(Instant::now()));
        std::mem::take(&mut *got.lock().unwrap_or_else(|e| e.into_inner()))
    };
    Ok(CmdOutput {
        code,
        stdout: take(out),
        stderr: take(err),
    })
}

/// How long [`run_streamed`] reads the outputs of a run that has ended.
pub const READ_GRACE: Duration = Duration::from_secs(2);

/// The text of a script that ended with a failure.
pub fn failure_text(out: &CmdOutput) -> String {
    crate::session::first_line(
        &out.stderr,
        &crate::tr!("종료 코드 {}", "exit code {}", out.code.unwrap_or(-1)),
    )
}

/// Samples a server over its ssh session.
pub struct RemoteSampler {
    session: Arc<RemoteSession>,
    closed: Arc<AtomicBool>,
    timeout: Duration,
    prev: Option<(Raw, Instant)>,
    /// Held as long as the worker that owns the sampler lives.
    _reader: Arc<()>,
}

impl RemoteSampler {
    pub fn new(session: Arc<RemoteSession>, closed: Arc<AtomicBool>) -> Self {
        Self {
            session,
            closed,
            timeout: SAMPLE_TIMEOUT,
            prev: None,
            _reader: Arc::default(),
        }
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Count the worker in `readers` until it has ended: quitting waits for
    /// it.
    pub fn counted(mut self, readers: &Arc<()>) -> Self {
        self._reader = Arc::clone(readers);
        self
    }
}

fn error_snapshot(why: String) -> Snapshot {
    Snapshot {
        error: Some(why),
        ..Snapshot::default()
    }
}

impl RemoteSampler {
    fn run(&mut self, procs: bool) -> Result<Snapshot, String> {
        let cmd = sample_cmd(&self.session.os, procs);
        let out = run_bounded(&self.session, &cmd, &self.closed, self.timeout)?;
        if out.code != Some(0) {
            return Err(failure_text(&out));
        }
        let raw = parse_sample(&out.stdout, procs)?;
        let now = Instant::now();
        let snap = match &self.prev {
            Some((p, at)) => {
                // the server's clock when it gave one, ours otherwise
                let dt = match (p.clock, raw.clock) {
                    (Some(a), Some(b)) if b > a => b - a,
                    _ => now.duration_since(*at).as_secs_f64(),
                };
                to_snapshot(&raw, Some((p, dt.max(0.2))), procs)
            }
            None => to_snapshot(&raw, None, procs),
        };
        self.prev = Some((raw, now));
        Ok(snap)
    }
}

impl Sampler for RemoteSampler {
    fn sample(&mut self, procs: bool) -> Snapshot {
        self.run(procs).unwrap_or_else(error_snapshot)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_last_line_that_is_here_as_a_whole_ends_an_answer() {
        for whole in ["@@end\n", "a\n@@end\n", "a\r\n@@end\r\n"] {
            assert!(ends_with_line(whole.as_bytes(), "@@end"), "{whole:?}");
        }
        for not in [
            "",
            "\n",
            "@@end",
            "a@@end\n",
            "@@end\nb\n",
            "@@end\n\n",
            "@@en\n",
        ] {
            assert!(!ends_with_line(not.as_bytes(), "@@end"), "{not:?}");
        }
    }

    #[test]
    fn a_streamed_run_gives_the_output_and_a_late_one_is_stopped_on_the_server() {
        use crate::testutil::FakeStreamCmd;
        let cmd = FakeStreamCmd::new();
        let child = cmd.child();
        child.stdout(b"done\n");
        child.stderr(b"note\n");
        child.end(Some(0));
        let s = cmd.session();
        let never = AtomicBool::new(false);
        let out = run_streamed(&s, b"x", &never, Duration::from_secs(5), 3).unwrap();
        assert_eq!(
            (out.code, out.stdout, out.stderr),
            (Some(0), b"don".to_vec(), b"not".to_vec())
        );
        // the time is up: the ssh child is killed (its stdin closes, which
        // ends the program on the server)
        let late = cmd.child();
        let t = Instant::now();
        crate::i18n::set_lang(crate::i18n::Lang::En);
        let r = run_streamed(&s, b"x", &never, Duration::from_millis(100), 64);
        assert!(r.unwrap_err().contains("may still have finished"));
        late.wait_killed();
        assert!(t.elapsed() < Duration::from_secs(5));
        // closed: the same
        let held = cmd.child();
        let closed = Arc::new(AtomicBool::new(false));
        let c2 = Arc::clone(&closed);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            c2.store(true, Ordering::SeqCst);
        });
        assert!(run_streamed(&s, b"x", &closed, Duration::from_secs(30), 64).is_err());
        held.wait_killed();
    }

    #[test]
    fn a_pipe_held_open_after_the_end_costs_the_grace_at_most() {
        use crate::testutil::FakeStreamCmd;
        let cmd = FakeStreamCmd::new();
        let child = cmd.child();
        // something it started keeps stderr open
        child.hold_stderr();
        child.stdout(b"ok\n");
        child.stderr(b"partial");
        child.end(Some(0));
        let t = Instant::now();
        let never = AtomicBool::new(false);
        let out = run_streamed(&cmd.session(), b"x", &never, Duration::from_secs(30), 64).unwrap();
        assert!(
            t.elapsed() < READ_GRACE + Duration::from_secs(2),
            "{:?}",
            t.elapsed()
        );
        assert_eq!((out.code, out.stdout), (Some(0), b"ok\n".to_vec()));
        assert_eq!(out.stderr, b"partial", "what came before the grace ran out");
    }

    fn cmd_text(os: &RemoteOs, procs: bool) -> String {
        String::from_utf8(sample_cmd(os, procs)).unwrap()
    }

    /// The script inside `sh -c '...'`, as the server's shell reads it.
    #[cfg(unix)]
    fn script_of(cmd: &str) -> String {
        let quoted = cmd.strip_prefix("sh -c ").expect("sh -c wrapper");
        let out = std::process::Command::new("sh")
            .arg("-c")
            .arg(format!("printf %s {quoted}"))
            .output()
            .unwrap();
        String::from_utf8(out.stdout).unwrap()
    }

    #[test]
    fn the_command_is_one_sh_c_so_fish_and_csh_login_shells_do_not_read_it() {
        for os in [
            RemoteOs::Linux,
            RemoteOs::Bsd,
            RemoteOs::Other("SunOS".into()),
        ] {
            let c = cmd_text(&os, true);
            assert!(c.starts_with("sh -c '"), "{c}");
            assert!(c.ends_with('\''), "{c}");
        }
    }

    #[test]
    fn linux_reads_proc_with_sh_and_awk_only_in_named_sections() {
        let c = cmd_text(&RemoteOs::Linux, true);
        for s in ["cpu", "mem", "load", "up", "net", "disk", "ps"] {
            assert!(c.contains(&format!("{SECTION}{s}")), "{s}: {c}");
        }
        for needle in [
            "/proc/stat",
            "/proc/meminfo",
            "/proc/loadavg",
            "/proc/net/dev",
            "df -P",
            "ps -eo",
        ] {
            assert!(c.contains(needle), "{needle}: {c}");
        }
        assert!(!c.contains("sysctl") && !c.contains("vm_stat"), "{c}");
        assert!(c.contains("head -n 500"), "the process list is capped");
    }

    #[test]
    fn without_processes_the_ps_section_is_left_out() {
        let c = cmd_text(&RemoteOs::Linux, false);
        assert!(!c.contains("ps -eo") && !c.contains("@@hdir:ps"), "{c}");
        let b = cmd_text(&RemoteOs::Bsd, false);
        assert!(!b.contains("ps -axo") && !b.contains("@@hdir:ps"), "{b}");
    }

    #[test]
    fn bsd_asks_sysctl_vm_stat_and_netstat() {
        let c = cmd_text(&RemoteOs::Bsd, true);
        for needle in [
            "sysctl -n hw.ncpu",
            "vm.loadavg",
            "hw.memsize",
            "vm_stat",
            "ps -axo",
            "df -P",
            "netstat -ibn",
        ] {
            assert!(c.contains(needle), "{needle}: {c}");
        }
        assert!(!c.contains("/proc/stat"), "{c}");
    }

    #[test]
    fn an_unknown_os_picks_by_proc_stat_on_the_server() {
        let c = cmd_text(&RemoteOs::Other("SunOS".into()), true);
        assert!(c.contains("/proc/stat") && c.contains("sysctl"), "{c}");
        assert!(c.contains("[ -r /proc/stat ]"), "{c}");
    }

    #[test]
    fn the_script_finds_sbin_tools_and_caps_what_it_prints() {
        for os in [RemoteOs::Linux, RemoteOs::Bsd, RemoteOs::Other("x".into())] {
            let c = cmd_text(&os, true);
            assert!(c.contains("PATH=/usr/sbin:/sbin"), "{c}");
            assert!(c.find("PATH=").unwrap() < c.find("@@hdir").unwrap());
            assert!(c.contains("head -c 4194304"), "{c}");
        }
    }

    #[test]
    fn the_top_line_asks_for_nothing_that_is_long_or_can_hang() {
        for os in [RemoteOs::Linux, RemoteOs::Bsd, RemoteOs::Other("x".into())] {
            let c = String::from_utf8(load_cmd(&os)).unwrap();
            assert!(c.starts_with("sh -c '") && c.contains("PATH=/usr/sbin:/sbin"));
            assert!(c.contains("| head -c 65536;"), "{c}");
            for no in [
                "df",
                "netstat",
                "/proc/net",
                "sleep",
                "comm=",
                "swap",
                "Swap",
            ] {
                assert!(!c.contains(no), "{no}: {c}");
            }
        }
    }

    /// What the script prints on this computer is understood.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn the_answer_for_the_top_line_has_a_processor_and_a_memory() {
        let own = if cfg!(target_os = "linux") {
            RemoteOs::Linux
        } else {
            RemoteOs::Bsd
        };
        for os in [own, RemoteOs::Other("x".into())] {
            let out = std::process::Command::new("sh")
                .arg("-c")
                .arg(String::from_utf8(load_cmd(&os)).unwrap())
                .output()
                .unwrap();
            assert!(out.status.success() && out.stdout.len() < 4096, "{out:?}");
            let raw = parse_sample(&out.stdout, false).unwrap();
            assert!(raw.mem_total > raw.mem_used && raw.mem_used > 0, "{raw:?}");
            match cfg!(target_os = "linux") {
                true => assert!(raw.cpu.len() == 1 && raw.cpu[0].total > 0, "{raw:?}"),
                false => assert!(raw.cpu_hint.is_some_and(|c| c <= 100.0), "{raw:?}"),
            }
        }
    }

    /// Without `ps` the use is not known, which is not the same as none.
    #[cfg(unix)]
    #[test]
    fn a_server_without_ps_does_not_say_that_nothing_is_used() {
        let script = script_of(&String::from_utf8(load_cmd(&RemoteOs::Bsd)).unwrap());
        for (ps, some) in [
            ("ps() { echo 150.0; echo 50.0; }", true),
            ("ps() { :; }", false),
        ] {
            let out = std::process::Command::new("sh")
                .args(["-c", &format!("sysctl() {{ echo 4; }}; {ps}; {script}")])
                .output()
                .unwrap();
            let raw = parse_sample(&out.stdout, false).unwrap();
            assert_eq!(raw.cpu_hint, some.then_some(50.0), "{out:?}");
        }
    }

    #[test]
    fn the_use_of_a_processor_needs_two_answers_that_go_on() {
        let at = |busy, total| raw_cpu(vec![times(busy, total)]);
        assert_eq!(cpu_between(&at(10, 100), None), None);
        assert_eq!(cpu_between(&at(20, 140), Some(&at(10, 100))), Some(25.0));
        assert_eq!(cpu_between(&at(20, 100), Some(&at(10, 100))), None);
        assert_eq!(cpu_between(&at(1, 10), Some(&at(10, 100))), None);
        assert_eq!(cpu_between(&at(1, 10), Some(&raw_cpu(Vec::new()))), None);
        let mut told = raw_cpu(Vec::new());
        told.cpu_hint = Some(7.0);
        assert_eq!(cpu_between(&told, None), Some(7.0));
    }

    #[test]
    fn output_cut_at_the_cap_gets_a_note_and_a_shorter_one_does_not() {
        let mut out = LINUX.as_bytes().to_vec();
        let raw = parse_sample(&out, true).unwrap();
        assert!(raw.notes.is_empty(), "{:?}", raw.notes);
        out.resize(OUTPUT_CAP, b'\n');
        let raw = parse_sample(&out, true).unwrap();
        assert!(
            raw.notes.iter().any(|n| n.contains("4 MiB")),
            "{:?}",
            raw.notes
        );
        assert_eq!(raw.mem_total, 8024692 * 1024, "the rest still parses");
    }

    #[test]
    fn a_unit_that_is_not_ascii_is_no_panic() {
        assert_eq!(parse_size("2048.00가"), None);
        assert_eq!(parse_size("가"), None);
        assert_eq!(parse_size(""), None);
        assert_eq!(parse_size("1.5G"), Some((1.5 * 1073741824.0) as u64));
        let out = "@@hdir:memsize\n1000\n@@hdir:vmstat\nMach (page size of 16 bytes)\n@@hdir:swap\ntotal = 2048.00가  used = 1.00M  free = 1.00M\n";
        let raw = parse_sample(out.as_bytes(), false).unwrap();
        assert_eq!(raw.swap_total, 0);
    }

    #[test]
    fn absurd_numbers_saturate_instead_of_overflowing() {
        let big = u64::MAX;
        let out = format!(
            "@@hdir:mem\nMemTotal: {big} kB\nMemFree: {big} kB\nBuffers: {big} kB\nCached: {big} kB\n\
@@hdir:cpu\ncpu  {big} {big} {big} {big} {big} {big} {big} {big}\n\
@@hdir:disk\nFilesystem 1024-blocks Used Available Capacity Mounted on\n/dev/x {big} {big} 0 100% /\n\
@@hdir:ps\n 5 1.0 {big} u cmd\n"
        );
        let raw = parse_sample(out.as_bytes(), true).unwrap();
        assert_eq!(raw.mem_total, u64::MAX);
        assert_eq!(raw.cpu[0].total, u64::MAX);
        assert_eq!(raw.procs[0].mem, u64::MAX);
    }

    #[cfg(unix)]
    #[test]
    fn every_variant_is_valid_sh_syntax() {
        use std::io::Write;
        let mut shells = vec!["sh"];
        shells.extend(
            ["/bin/dash", "/usr/bin/dash"]
                .into_iter()
                .find(|d| std::path::Path::new(d).exists()),
        );
        for shell in shells {
            for os in [RemoteOs::Linux, RemoteOs::Bsd, RemoteOs::Other("x".into())] {
                for procs in [true, false] {
                    let script = script_of(&cmd_text(&os, procs));
                    let mut sh = std::process::Command::new(shell)
                        .arg("-n")
                        .stdin(std::process::Stdio::piped())
                        .stderr(std::process::Stdio::piped())
                        .spawn()
                        .unwrap();
                    sh.stdin
                        .take()
                        .unwrap()
                        .write_all(script.as_bytes())
                        .unwrap();
                    let out = sh.wait_with_output().unwrap();
                    assert!(
                        out.status.success(),
                        "{shell} {os:?} {procs}: {}",
                        String::from_utf8_lossy(&out.stderr)
                    );
                }
            }
        }
    }

    const LINUX: &str = "\
@@hdir:cpu
cpu  10132153 290696 3084719 46828483 16683 0 25195 0 175628 0
cpu0 1393280 32966 572056 13343292 6130 0 17875 0 23933 0
cpu1 1335332 28910 573301 13427203 3920 0 4290 0 13902 0
@@hdir:mem
MemTotal:        8024692 kB
MemFree:          812340 kB
MemAvailable:    5120000 kB
Buffers:          200000 kB
Cached:          3000000 kB
SwapTotal:       2097148 kB
SwapFree:        2000000 kB
@@hdir:load
0.52 0.58 0.59 1/467 12345
@@hdir:up
351735.47 1759106.31
@@hdir:net
Inter-|   Receive                                                |  Transmit
 face |bytes    packets errs drop fifo frame compressed multicast|bytes    packets errs drop fifo colls carrier compressed
    lo: 5758728    4954    0    0    0     0          0         0  5758728    4954    0    0    0     0       0          0
  eth0:123456789  987654    0    0    0     0          0         0 98765432  456789    0    0    0     0       0          0
docker0:       0       0    0    0    0     0          0         0        0       0    0    0    0     0       0          0
@@hdir:disk
Filesystem     1024-blocks      Used Available Capacity Mounted on
udev               3977592         0   3977592       0% /dev
tmpfs               805308      1480    803828       1% /run
/dev/sda1         61255492  20000000  38112000      35% /
/dev/sda15          106858      6186    100673       6% /boot/efi
/dev/sdb1         10000000   5000000   5000000      50% /mnt/my data
/dev/loop3            65536     65536         0     100% /snap/core/1
@@hdir:ps
    1  0.0 11420 root             systemd
  612  1.5  2200 systemd+         systemd-resolve
 4242 12.5 524288 최훈철          Web Content
 4243  0.0  1000 www-data        it's a \"quote\"
 9999  3.0  4000 hun             (sd-pam)
";

    #[test]
    fn a_linux_sample_gives_every_section() {
        let raw = parse_sample(LINUX.as_bytes(), true).unwrap();
        assert_eq!(raw.cpu.len(), 3, "total and two cores");
        // user nice system idle iowait irq softirq steal
        let total = 10132153 + 290696 + 3084719 + 46828483 + 16683 + 25195;
        assert_eq!(raw.cpu[0].total, total);
        assert_eq!(raw.cpu[0].busy, total - 46828483 - 16683);
        assert_eq!(raw.mem_total, 8024692 * 1024);
        assert_eq!(
            raw.mem_used,
            (8024692 - 5120000) * 1024,
            "available is free"
        );
        assert_eq!(
            (raw.swap_total, raw.swap_used),
            (2097148 * 1024, 97148 * 1024)
        );
        assert_eq!(raw.load, Some((0.52, 0.58, 0.59)));
        assert_eq!(raw.uptime, 351735);
        assert_eq!(raw.clock, Some(351735.47));
        assert_eq!(raw.nets.len(), 3);
        assert_eq!(
            raw.nets[1],
            NetCount {
                name: "eth0".into(),
                rx: 123456789,
                tx: 98765432
            }
        );
        assert!(raw.notes.is_empty(), "{:?}", raw.notes);
    }

    #[test]
    fn disks_skip_pseudo_volumes_and_keep_mounts_with_spaces() {
        let raw = parse_sample(LINUX.as_bytes(), true).unwrap();
        let mounts: Vec<&str> = raw.disks.iter().map(|d| d.mount.as_str()).collect();
        assert_eq!(mounts, ["/", "/boot/efi", "/mnt/my data"], "{mounts:?}");
        assert_eq!(raw.disks[0].total, 61255492 * 1024);
        assert_eq!(raw.disks[0].used, 20000000 * 1024);
        assert_eq!(raw.disks[0].name, "/dev/sda1");
    }

    #[test]
    fn process_names_keep_spaces_hangul_and_quotes() {
        let raw = parse_sample(LINUX.as_bytes(), true).unwrap();
        let by = |pid| raw.procs.iter().find(|p| p.pid == pid).unwrap();
        assert_eq!(raw.procs.len(), 5);
        assert_eq!(by(4242).name, "Web Content");
        assert_eq!(by(4242).user, "최훈철");
        assert_eq!(by(4242).mem, 524288 * 1024);
        assert!((by(4242).cpu - 12.5).abs() < 1e-6);
        assert_eq!(by(4243).name, "it's a \"quote\"");
        assert_eq!(by(9999).name, "(sd-pam)");
        assert_eq!(by(1).user, "root");
    }

    #[test]
    fn a_broken_process_line_is_skipped_not_fatal() {
        let out = "@@hdir:ps\nnot a line\n  7  1.0 100 u cmd\n 8 x y z w\n\n";
        let raw = parse_sample(out.as_bytes(), true).unwrap();
        assert_eq!(raw.procs.len(), 1);
        assert_eq!(raw.procs[0].pid, 7);
    }

    #[test]
    fn without_memavailable_free_buffers_and_cached_are_free() {
        let out = "@@hdir:mem\nMemTotal: 1000 kB\nMemFree: 100 kB\nBuffers: 50 kB\nCached: 150 kB\nSwapTotal: 0 kB\nSwapFree: 0 kB\n";
        let raw = parse_sample(out.as_bytes(), false).unwrap();
        assert_eq!(raw.mem_used, 700 * 1024);
        assert_eq!(raw.swap_total, 0);
    }

    #[test]
    fn a_missing_section_is_left_out_with_a_note() {
        let out = "@@hdir:cpu\n@@hdir:mem\nMemTotal: 1000 kB\nMemAvailable: 500 kB\n@@hdir:ps\n";
        let raw = parse_sample(out.as_bytes(), true).unwrap();
        assert_eq!(raw.mem_total, 1000 * 1024);
        assert!(raw.cpu.is_empty());
        // cpu, net, disks and processes are what is missing; mem is there
        assert!(raw.notes.len() >= 3, "{:?}", raw.notes);
        assert!(
            !raw.notes
                .iter()
                .any(|n| n.contains("mem") || n.contains("메모리"))
        );
    }

    #[test]
    fn output_without_any_section_is_an_error_with_its_first_line() {
        let err = parse_sample(b"sh: 1: awk: not found\n", true).unwrap_err();
        assert!(err.contains("awk"), "{err}");
        assert!(parse_sample(b"", true).is_err());
    }

    const MAC: &str = "\
@@hdir:os
Darwin
@@hdir:ncpu
10
@@hdir:load
{ 58.02 38.05 38.85 }
@@hdir:memsize
68719476736
@@hdir:vmstat
Mach Virtual Memory Statistics: (page size of 16384 bytes)
Pages free:                                    24429.
Pages active:                                1293304.
Pages inactive:                              1289660.
Pages speculative:                              2748.
Pages throttled:                                   0.
Pages wired down:                             333211.
Pages occupied by compressor:                1196263.
@@hdir:swap
total = 2048.00M  used = 1098.44M  free = 949.56M  (encrypted)
@@hdir:boot
{ sec = 1796951012, usec = 469771 } Fri Dec 11 10:03:32 2026
@@hdir:now
1797865093
@@hdir:net
Name       Mtu   Network       Address            Ipkts Ierrs     Ibytes    Opkts Oerrs     Obytes  Coll
lo0        16384 <Link#1>                       4954932     0 5758728327  4954932     0 5758728327     0
lo0        16384 127           127.0.0.1        4954932     - 5758728327  4954932     - 5758728327     -
gif0*      1280  <Link#2>                             0     0          0        0     0          0     0
en0        1500  <Link#4>    de:c1:f2:9d:bd:36  1000     0     123456     2000     0      654321     0
en0        1500  192.168.0     192.168.0.105     1000     -     123456     2000     -      654321     -
@@hdir:disk
Filesystem     1024-blocks      Used Available Capacity  Mounted on
/dev/disk3s1s1   971350180  13335808  29174128    32%    /
devfs                  228       228         0   100%    /dev
/dev/disk3s6     971350180   2097232  29174128     7%    /System/Volumes/VM
@@hdir:ps
    1   0.9  29728 root             /sbin/launchd
  191   1.3 140464 hunchulchoi      Aside Daemon
  363   0.7  18864 root             /System/Library/Frameworks/CoreServices.framework/Versions/A/Frameworks/FSEvents.framework/Versions/A/Support/fseventsd
";

    #[test]
    fn a_macos_sample_has_no_per_core_cpu_and_notes_nothing_missing_but_cores() {
        let raw = parse_sample(MAC.as_bytes(), true).unwrap();
        assert!(raw.cpu.is_empty(), "no per-core CPU on a Mac");
        assert_eq!(raw.load, Some((58.02, 38.05, 38.85)));
        assert_eq!(raw.mem_total, 68719476736);
        // active + wired + compressor, in pages of 16384
        assert_eq!(raw.mem_used, (1293304 + 333211 + 1196263) * 16384);
        assert_eq!(raw.swap_total, (2048.0 * 1048576.0) as u64);
        assert_eq!(raw.swap_used, (1098.44 * 1048576.0) as u64);
        assert_eq!(raw.uptime, 1797865093 - 1796951012);
        assert_eq!(raw.clock, None);
        // the <Link#> rows only, once per interface
        let names: Vec<&str> = raw.nets.iter().map(|n| n.name.as_str()).collect();
        assert_eq!(names, ["lo0", "gif0*", "en0"], "{names:?}");
        let en0 = &raw.nets[2];
        assert_eq!((en0.rx, en0.tx), (123456, 654321));
        assert_eq!(raw.disks.len(), 2, "devfs is left out");
        assert_eq!(raw.procs.len(), 3);
        let aside = raw.procs.iter().find(|p| p.pid == 191).unwrap();
        assert_eq!(aside.name, "Aside Daemon");
        let launchd = raw.procs.iter().find(|p| p.pid == 1).unwrap();
        assert_eq!(launchd.name, "launchd", "the path's last part shows");
        assert_eq!(launchd.cmd, "/sbin/launchd");
        // the load of the CPU is the busy part of the cores
        let sum = 0.9 + 1.3 + 0.7;
        assert!((raw.cpu_hint.unwrap() - (sum / 10.0) as f32).abs() < 1e-4);
    }

    #[test]
    fn a_bsd_without_vm_stat_has_no_memory_use_and_says_so() {
        let out = "@@hdir:ncpu\n4\n@@hdir:memsize\n1000000\n@@hdir:vmstat\n";
        let raw = parse_sample(out.as_bytes(), false).unwrap();
        assert_eq!(raw.mem_total, 0, "an unknown use shows nothing");
        assert!(!raw.notes.is_empty());
    }

    fn times(busy: u64, total: u64) -> CpuTimes {
        CpuTimes { busy, total }
    }

    fn raw_cpu(cpu: Vec<CpuTimes>) -> Raw {
        Raw {
            cpu,
            ..Raw::default()
        }
    }

    #[test]
    fn the_first_sample_is_not_measured_and_the_second_gives_cpu_from_the_deltas() {
        let a = raw_cpu(vec![times(100, 1000), times(50, 500), times(50, 500)]);
        let first = to_snapshot(&a, None, true);
        assert!(!first.measured);
        assert_eq!(first.cpu_cores.len(), 2);
        let b = raw_cpu(vec![times(150, 1200), times(80, 600), times(70, 600)]);
        let s = to_snapshot(&b, Some((&a, 2.0)), true);
        assert!(s.measured);
        assert!((s.cpu_total - 25.0).abs() < 1e-3, "{}", s.cpu_total);
        assert!((s.cpu_cores[0] - 30.0).abs() < 1e-3);
        assert!((s.cpu_cores[1] - 20.0).abs() < 1e-3);
    }

    #[test]
    fn no_time_passed_or_a_counter_that_went_back_is_zero_not_a_panic() {
        let a = raw_cpu(vec![times(100, 1000)]);
        let same = to_snapshot(&a, Some((&a, 2.0)), true);
        assert_eq!(same.cpu_total, 0.0);
        let back = raw_cpu(vec![times(10, 100)]);
        let s = to_snapshot(&back, Some((&a, 2.0)), true);
        assert_eq!(s.cpu_total, 0.0);
        // another number of cores than before: the cores are not compared
        let two = raw_cpu(vec![times(200, 2000), times(1, 1), times(1, 1)]);
        let s = to_snapshot(&two, Some((&a, 2.0)), true);
        assert!(s.cpu_cores.is_empty(), "{:?}", s.cpu_cores);
    }

    #[test]
    fn a_bsd_takes_its_cpu_from_the_hint_with_no_cores() {
        let a = Raw {
            cpu_hint: Some(12.5),
            ..Raw::default()
        };
        let s = to_snapshot(&a, None, true);
        assert!((s.cpu_total - 12.5).abs() < 1e-6);
        assert!(s.cpu_cores.is_empty());
    }

    fn raw_net(rx: u64, tx: u64) -> Raw {
        Raw {
            nets: vec![
                NetCount {
                    name: "lo".into(),
                    rx: 5,
                    tx: 5,
                },
                NetCount {
                    name: "eth0".into(),
                    rx,
                    tx,
                },
            ],
            ..Raw::default()
        }
    }

    #[test]
    fn net_rates_are_the_byte_deltas_per_second() {
        let a = raw_net(1000, 500);
        let first = to_snapshot(&a, None, true);
        assert_eq!(first.nets.iter().map(|n| (n.rx, n.tx)).max(), Some((0, 0)));
        let b = raw_net(3000, 1500);
        let s = to_snapshot(&b, Some((&a, 2.0)), true);
        let eth = s.nets.iter().find(|n| n.name == "eth0").unwrap();
        assert_eq!((eth.rx, eth.tx), (1000, 500));
        assert_eq!(s.net_total(), (1000, 500), "the loopback is left out");
        // a counter that was reset is not a huge number
        let c = raw_net(10, 10);
        let s = to_snapshot(&c, Some((&b, 2.0)), true);
        assert_eq!(s.net_total(), (0, 0));
    }

    #[test]
    fn the_snapshot_carries_memory_load_disks_procs_and_notes() {
        let raw = parse_sample(LINUX.as_bytes(), true).unwrap();
        let s = to_snapshot(&raw, None, true);
        assert_eq!(s.mem_total, raw.mem_total);
        assert_eq!(s.load, raw.load);
        assert_eq!(s.uptime, 351735);
        assert_eq!(s.disks.len(), 3);
        assert_eq!(s.procs.len(), 5);
        assert!(!s.procs_skipped && s.error.is_none());
        let s = to_snapshot(&raw, None, false);
        assert!(s.procs_skipped && s.procs.is_empty());
    }

    // ------------------------------------------------------------ sampler

    use crate::testutil::{FakeCmd, fail, ok, session};
    use std::sync::atomic::AtomicUsize;

    fn closed() -> Arc<AtomicBool> {
        Arc::new(AtomicBool::new(false))
    }

    /// A server whose second answer has more counters than its first.
    fn ticking() -> Arc<FakeCmd> {
        let n = AtomicUsize::new(0);
        FakeCmd::new(move |_| {
            let i = n.fetch_add(1, Ordering::SeqCst);
            let out = LINUX
                .replace(
                    "10132153 290696",
                    &format!("{} 290696", 10132153 + i * 1000),
                )
                .replace("123456789", &format!("{}", 123456789 + i * 4000));
            ok(&out)
        })
    }

    #[test]
    fn one_script_runs_per_sample_and_the_second_sample_is_measured() {
        let cmd = ticking();
        let mut s = RemoteSampler::new(session(cmd.clone()), closed());
        let first = s.sample(true);
        assert!(first.error.is_none() && !first.measured, "{first:?}");
        assert_eq!(first.procs.len(), 5);
        let second = s.sample(true);
        assert!(second.measured, "{second:?}");
        assert!(second.cpu_total > 0.0 && second.cpu_total <= 100.0);
        assert_eq!(cmd.remote_cmds().len(), 2, "one exec per sample");
        let sent = cmd.remote_cmds();
        assert_eq!(sent[0], cmd_text(&RemoteOs::Linux, true));
        // 4000 bytes in a fake that does not move the server's clock: the
        // 0.2 s floor of the interval gives 20000 a second at most
        let rx = second.net_total().0;
        assert!(rx > 0 && rx <= 20_000, "{rx}");
    }

    #[test]
    fn without_the_process_tab_the_script_leaves_ps_out_and_says_so() {
        let cmd = ticking();
        let mut s = RemoteSampler::new(session(cmd.clone()), closed());
        let snap = s.sample(false);
        assert!(snap.procs_skipped && snap.procs.is_empty());
        assert!(!cmd.remote_cmds()[0].contains("ps -eo"));
    }

    #[test]
    fn a_failing_script_is_an_error_snapshot_and_the_sampler_recovers() {
        let n = AtomicUsize::new(0);
        let cmd = FakeCmd::new(move |_| match n.fetch_add(1, Ordering::SeqCst) {
            0 => ok(LINUX),
            1 => fail(2, "sh: 1: boom\n"),
            2 => fail(255, "ssh: connect to host prod-web: Connection refused\n"),
            _ => ok(LINUX),
        });
        let mut s = RemoteSampler::new(session(cmd), closed());
        assert!(s.sample(true).error.is_none());
        let e = s.sample(true).error.expect("an error");
        assert!(e.contains("boom"), "{e}");
        let e = s.sample(true);
        assert!(e.error.is_some() && e.procs.is_empty());
        let back = s.sample(true);
        assert!(back.error.is_none());
        assert!(back.measured, "the last good sample is still the base");
    }

    #[test]
    fn garbage_output_is_an_error_not_a_panic() {
        let cmd = FakeCmd::new(|_| ok("Welcome to prod!\n"));
        let mut s = RemoteSampler::new(session(cmd), closed());
        assert!(s.sample(true).error.is_some());
    }

    #[test]
    fn a_hung_server_is_bounded_by_the_timeout() {
        let cmd = FakeCmd::new(|_| {
            std::thread::sleep(Duration::from_millis(600));
            ok(LINUX)
        });
        let mut s =
            RemoteSampler::new(session(cmd), closed()).with_timeout(Duration::from_millis(60));
        let t = Instant::now();
        let snap = s.sample(true);
        assert!(
            t.elapsed() < Duration::from_millis(450),
            "{:?}",
            t.elapsed()
        );
        assert!(snap.error.is_some());
    }

    #[test]
    fn closing_the_pane_stops_a_running_script_at_once() {
        let cmd = FakeCmd::new(|_| {
            std::thread::sleep(Duration::from_millis(600));
            ok(LINUX)
        });
        let guard = CloseGuard::new();
        let flag = guard.flag();
        let mut s = RemoteSampler::new(session(cmd), flag);
        let h = std::thread::spawn(move || {
            let t = Instant::now();
            let snap = s.sample(true);
            (t.elapsed(), snap)
        });
        std::thread::sleep(Duration::from_millis(50));
        drop(guard);
        let (took, snap) = h.join().unwrap();
        assert!(took < Duration::from_millis(450), "{took:?}");
        assert!(snap.error.is_some());
    }

    /// The real script, run by this machine's `sh`.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_linux_script_runs_for_real_and_every_section_parses() {
        let cmd = String::from_utf8(sample_cmd(&RemoteOs::Linux, true)).unwrap();
        let run = || {
            let o = std::process::Command::new("sh")
                .arg("-c")
                .arg(&cmd)
                .output()
                .unwrap();
            assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
            parse_sample(&o.stdout, true).unwrap()
        };
        let a = run();
        assert!(a.cpu.len() >= 2, "total and a core: {:?}", a.cpu);
        assert!(a.mem_total > 0 && a.mem_used <= a.mem_total);
        assert!(a.load.is_some() && a.uptime > 0 && a.clock.is_some());
        assert!(!a.nets.is_empty() && !a.disks.is_empty());
        // which processes the first 500 by CPU hold depends on the host
        assert!(a.procs.iter().all(|p| !p.name.is_empty()) && !a.procs.is_empty());
        assert!(a.procs.len() <= 500);
        assert!(a.notes.is_empty(), "{:?}", a.notes);
        let s = to_snapshot(&run(), Some((&a, 1.0)), true);
        assert!(s.measured && s.cpu_total <= 100.0);
    }

    /// The same script on a Mac: what it prints parses (best effort).
    #[cfg(target_os = "macos")]
    #[test]
    fn the_bsd_script_runs_for_real_on_a_mac() {
        let cmd = String::from_utf8(sample_cmd(&RemoteOs::Bsd, true)).unwrap();
        let o = std::process::Command::new("sh")
            .arg("-c")
            .arg(&cmd)
            .output()
            .unwrap();
        let raw = parse_sample(&o.stdout, true).unwrap();
        assert!(raw.mem_total > 0 && raw.mem_used > 0 && raw.load.is_some());
        assert!(!raw.procs.is_empty() && !raw.disks.is_empty() && !raw.nets.is_empty());
        assert!(raw.cpu.is_empty() && raw.cpu_hint.is_some());
    }
}
