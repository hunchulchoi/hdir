//! HDIR-539: System Info tab data model, local collector (with separate
//! timeout-guarded disk worker), and remote POSIX `sh -c` collector/parser.
//!
//! Invariants:
//! - Never runs on the UI thread.
//! - Local disk collection (`sysinfo::Disks::new_with_refreshed_list`) runs on
//!   its own worker thread with a bounded timeout and concurrency cap so a dead
//!   network mount never blocks OS/CPU/RAM/Runtime information.
//! - Remote collection splits base info and `df` into two commands with their
//!   own timeouts so a hung NFS mount on a server never empties the whole page.
//! - Remote script uses `LC_ALL=C`, POSIX `df -P` (compatible with BusyBox and
//!   macOS), 256 KiB output cap, and `CloseGuard` cancellation.
//! - Missing `/proc` or `sysctl` sections produce "not known" rather than
//!   failing the whole page.
//! - No secrets or environment dumps: only user, shell, locale, and timezone.
//! - All untrusted text is length-capped and stripped of control/BiDi chars.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

use crate::clock;
use crate::compare_view::sanitize;
use crate::i18n::t;
use crate::monitor_remote::{SCRIPT_HEAD, cut_note, run_bounded, sections};
use crate::remote::RemoteOs;
use crate::session::RemoteSession;
use crate::ui::human_size;

/// Maximum characters kept for any single untrusted field from a machine.
const MAX_VALUE_CHARS: usize = 200;
/// Maximum bytes read from a remote sysinfo command (256 KiB).
pub const SYSINFO_OUTPUT_CAP: usize = 256 * 1024;
/// Maximum time local disk enumeration may take before showing "no answer".
pub const LOCAL_DISK_TIMEOUT: Duration = Duration::from_secs(3);
/// Maximum time a remote base sysinfo script may run.
const REMOTE_BASE_TIMEOUT: Duration = Duration::from_secs(10);
/// Maximum time a remote disk (`df`) script may run before showing "no answer".
const REMOTE_DISK_TIMEOUT: Duration = Duration::from_secs(5);

/// Logical section in the System Info tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Section {
    HostOs,
    Cpu,
    Memory,
    Disks,
    Runtime,
}

impl Section {
    pub fn title(self) -> &'static str {
        match self {
            Section::HostOs => t("호스트 · OS", "Host & OS"),
            Section::Cpu => "CPU",
            Section::Memory => t("메모리", "Memory"),
            Section::Disks => t("디스크", "Disks"),
            Section::Runtime => t("실행 환경", "Runtime"),
        }
    }
}

/// One key-value row displayed under a [`Section`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SysInfoRow {
    pub section: Section,
    pub label_ko: &'static str,
    pub label_en: &'static str,
    pub value: String,
}

impl SysInfoRow {
    pub fn new(
        section: Section,
        label_ko: &'static str,
        label_en: &'static str,
        value: impl Into<String>,
    ) -> Self {
        Self {
            section,
            label_ko,
            label_en,
            value: clean_value(&value.into()),
        }
    }

    pub fn label(&self) -> &'static str {
        t(self.label_ko, self.label_en)
    }
}

/// One static filesystem/mount entry shown in the Disks section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskEntry {
    pub mount: String,
    pub source: String,
    pub fs_type: String,
    pub used: u64,
    pub total: u64,
}

/// Async state of the Disks section (populated separately so a dead network
/// mount never stalls the rest of the tab).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum DiskStatus {
    #[default]
    Loading,
    Ready(Vec<DiskEntry>),
    TimedOut,
    Failed(String),
}

/// The clock of the machine the rows are of: the time shown goes on, while
/// the rest is read once.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MachineClock {
    /// This computer's.
    Here,
    /// A server's: how far its wall clock is ahead of the unix time here, in
    /// seconds.
    Ahead(i64),
}

/// The label of the row the clock is in.
const CLOCK: (&str, &str) = ("시스템 시간", "System time");

impl MachineClock {
    /// From what a server said at `now` (unix seconds here):
    /// `2026-12-30T23:41:07`.
    pub(crate) fn of_server(said: &str, now: i64) -> Option<Self> {
        let shape = |(i, b): (usize, u8)| match i {
            4 | 7 => b == b'-',
            10 => b == b'T',
            13 | 16 => b == b':',
            _ => b.is_ascii_digit(),
        };
        if said.len() != 19 || !said.bytes().enumerate().all(shape) {
            return None;
        }
        let part = |from, to| said[from..to].parse::<i64>().ok();
        let (year, month, day) = (part(0, 4)?, part(5, 7)?, part(8, 10)?);
        let (hour, min, sec) = (part(11, 13)?, part(14, 16)?, part(17, 19)?);
        let real = (1..=12).contains(&month)
            && (1..=31).contains(&day)
            && hour < 24
            && min < 60
            // (a leap second)
            && sec <= 60;
        real.then(|| Self::Ahead(clock::civil_to_unix(year, month, day, hour, min, sec) - now))
    }

    /// Date, time and weekday at `now`.
    pub fn text(self, now: i64) -> Option<String> {
        let (time, sec) = match self {
            Self::Here => (clock::local(now)?, now),
            Self::Ahead(by) => (crate::cron_schedule::fixed_local(now, by)?, now + by),
        };
        let (day, sec) = (time.weekday_name(), sec.rem_euclid(60));
        Some(format!("{}:{sec:02} ({day})", time.long()))
    }

    /// Unix seconds of this computer.
    pub(crate) fn now() -> i64 {
        clock::unix_secs(std::time::SystemTime::now())
    }

    /// The row with the time of `clock` at `now`.
    pub(crate) fn row(clock: Option<Self>, now: i64) -> SysInfoRow {
        let text = clock.and_then(|c| c.text(now)).unwrap_or_else(unknown);
        SysInfoRow::new(Section::HostOs, CLOCK.0, CLOCK.1, text)
    }
}

impl SysInfoRow {
    /// The one that [`MachineClock::row`] made.
    pub(crate) fn is_clock(&self) -> bool {
        self.label_en == CLOCK.1
    }
}

/// Collected snapshot for the System Info tab.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SysInfo {
    pub rows: Vec<SysInfoRow>,
    pub clock: Option<MachineClock>,
    pub disks: DiskStatus,
    pub notes: Vec<String>,
}

/// Streaming message from a background sysinfo worker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SysInfoMsg {
    Base(Result<SysInfo, String>),
    Disks(DiskStatus),
}

pub type Source = Box<dyn FnMut() -> Receiver<SysInfoMsg> + Send>;

/// Clean untrusted text: strip control/BiDi/ANSI sequences and cap length.
pub(crate) fn clean_value(raw: &str) -> String {
    let cleaned = sanitize(raw);
    let trimmed = cleaned.trim();
    let mut out = String::new();
    for (i, ch) in trimmed.chars().enumerate() {
        if i >= MAX_VALUE_CHARS {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    out
}

/// Clean a mount path while preserving consecutive internal spaces.
pub(crate) fn clean_mount(raw: &str) -> String {
    let cleaned = sanitize(raw);
    let trimmed = cleaned.trim_end_matches(['\r', '\n']);
    let mut out = String::new();
    for (i, ch) in trimmed.chars().enumerate() {
        if i >= MAX_VALUE_CHARS {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    out
}

pub(crate) fn unknown() -> String {
    t("알 수 없음", "not known").to_string()
}

/// Human-readable uptime (`3d 04:12` / `04:12:05`).
pub fn format_uptime(secs: u64) -> String {
    let days = secs / 86_400;
    let hours = (secs % 86_400) / 3_600;
    let mins = (secs % 3_600) / 60;
    let rem = secs % 60;
    if days > 0 {
        crate::tr!(
            "{days}일 {hours:02}:{mins:02}",
            "{days}d {hours:02}:{mins:02}"
        )
    } else {
        format!("{hours:02}:{mins:02}:{rem:02}")
    }
}

/// Maximum live local `statvfs` disk workers allowed concurrently so repeated
/// refreshes on a dead network mount cannot leak unbounded threads.
pub(crate) const MAX_LOCAL_DISK_WORKERS: usize = 2;
static LIVE_DISK_WORKERS: AtomicUsize = AtomicUsize::new(0);

struct DiskWorkerGuard {
    counter: Option<Arc<AtomicUsize>>,
}

impl Drop for DiskWorkerGuard {
    fn drop(&mut self) {
        match &self.counter {
            Some(c) => {
                c.fetch_sub(1, Ordering::AcqRel);
            }
            None => {
                LIVE_DISK_WORKERS.fetch_sub(1, Ordering::AcqRel);
            }
        }
    }
}

fn try_acquire_disk_slot(counter: Option<Arc<AtomicUsize>>) -> Option<DiskWorkerGuard> {
    let target: &AtomicUsize = counter.as_deref().unwrap_or(&LIVE_DISK_WORKERS);
    let mut cur = target.load(Ordering::Acquire);
    loop {
        if cur >= MAX_LOCAL_DISK_WORKERS {
            return None;
        }
        match target.compare_exchange(cur, cur + 1, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => return Some(DiskWorkerGuard { counter }),
            Err(actual) => cur = actual,
        }
    }
}

/// Spawn local system info collection on background workers:
/// - Worker 1 gathers OS/CPU/Memory/Runtime immediately without calling `statvfs`.
/// - Worker 2 gathers disks on its own thread with [`LOCAL_DISK_TIMEOUT`] so a
///   dead network drive cannot block the tab.
pub fn spawn_collect() -> Receiver<SysInfoMsg> {
    spawn_collect_with_disks_counter(LOCAL_DISK_TIMEOUT, None, collect_local_disks)
}

pub(crate) fn spawn_collect_with_disks_counter<F>(
    disk_timeout: Duration,
    counter: Option<Arc<AtomicUsize>>,
    disk_fn: F,
) -> Receiver<SysInfoMsg>
where
    F: FnOnce() -> Vec<DiskEntry> + Send + 'static,
{
    let (tx, rx) = mpsc::channel();
    let tx_disks = tx.clone();

    let _ = std::thread::Builder::new()
        .name("hdir-sysinfo".into())
        .spawn(move || {
            let info = collect_local_base();
            let _ = tx.send(SysInfoMsg::Base(Ok(info)));
        });

    let _ = std::thread::Builder::new()
        .name("hdir-sysinfo-disks".into())
        .spawn(move || {
            let Some(guard) = try_acquire_disk_slot(counter) else {
                let _ = tx_disks.send(SysInfoMsg::Disks(DiskStatus::TimedOut));
                return;
            };
            let (dtx, drx) = mpsc::channel();
            let _ = std::thread::Builder::new()
                .name("hdir-sysinfo-statvfs".into())
                .spawn(move || {
                    let _guard = guard;
                    let _ = dtx.send(disk_fn());
                });
            let status = match drx.recv_timeout(disk_timeout) {
                Ok(disks) => DiskStatus::Ready(disks),
                Err(_) => DiskStatus::TimedOut,
            };
            let _ = tx_disks.send(SysInfoMsg::Disks(status));
        });

    rx
}

#[cfg(unix)]
fn local_timezone() -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as libc::time_t)
        .unwrap_or(0);
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let ok = unsafe { !libc::localtime_r(&now, &mut tm).is_null() };
    if ok {
        let offset = tm.tm_gmtoff;
        let sign = if offset >= 0 { '+' } else { '-' };
        let abs = offset.unsigned_abs();
        let hh = abs / 3600;
        let mm = (abs % 3600) / 60;
        let abbr = if !tm.tm_zone.is_null() {
            unsafe { std::ffi::CStr::from_ptr(tm.tm_zone) }
                .to_string_lossy()
                .trim()
                .to_string()
        } else {
            String::new()
        };
        if abbr.is_empty() {
            return format!("{sign}{hh:02}{mm:02}");
        }
        return format!("{abbr} {sign}{hh:02}{mm:02}");
    }
    std::env::var("TZ")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(unknown)
}

#[cfg(windows)]
fn local_timezone() -> String {
    use windows_sys::Win32::System::Time::{GetTimeZoneInformation, TIME_ZONE_INFORMATION};
    let mut tzi: TIME_ZONE_INFORMATION = unsafe { std::mem::zeroed() };
    let state = unsafe { GetTimeZoneInformation(&mut tzi) };
    if state == u32::MAX {
        return unknown();
    }
    let (extra, raw_name) = if state == 2 {
        (tzi.DaylightBias, &tzi.DaylightName[..])
    } else {
        (tzi.StandardBias, &tzi.StandardName[..])
    };
    let total_min = -(tzi.Bias + extra);
    let sign = if total_min >= 0 { '+' } else { '-' };
    let abs = total_min.unsigned_abs();
    let hh = abs / 60;
    let mm = abs % 60;
    let end = raw_name
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(raw_name.len());
    let name = String::from_utf16_lossy(&raw_name[..end])
        .trim()
        .to_string();
    if name.is_empty() {
        format!("{sign}{hh:02}{mm:02}")
    } else {
        format!("{name} {sign}{hh:02}{mm:02}")
    }
}

#[cfg(not(any(unix, windows)))]
fn local_timezone() -> String {
    unknown()
}

fn collect_local_base() -> SysInfo {
    use sysinfo::{CpuRefreshKind, MemoryRefreshKind, RefreshKind, System};

    let mut sys = System::new_with_specifics(
        RefreshKind::nothing()
            .with_cpu(CpuRefreshKind::nothing().with_frequency())
            .with_memory(MemoryRefreshKind::everything()),
    )
    .ok();
    if let Some(s) = sys.as_mut() {
        s.refresh_memory();
    }

    let host = System::host_name().ok().unwrap_or_else(unknown);
    let os_name = System::long_os_version()
        .ok()
        .or_else(|| System::name().ok())
        .unwrap_or_else(unknown);
    let kernel = System::kernel_version().ok().unwrap_or_else(unknown);
    let arch = std::env::consts::ARCH.to_string();
    let uptime = System::uptime()
        .ok()
        .map(format_uptime)
        .unwrap_or_else(unknown);
    let tz = local_timezone();

    let cpus = sys.as_ref().map(|s| s.cpus()).unwrap_or(&[]);
    let cpu_brand = cpus
        .first()
        .map(|c| c.brand().trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(unknown);
    let logical = cpus.len();
    let physical = System::physical_core_count().ok();
    let cores_text = match physical {
        Some(phys) if logical > 0 => crate::tr!(
            "논리 {logical}코어 (물리 {phys}코어)",
            "{logical} logical ({phys} physical)"
        ),
        _ if logical > 0 => crate::tr!("{logical}코어", "{logical} cores"),
        _ => unknown(),
    };
    let freq_mhz = cpus.first().map(|c| c.frequency()).unwrap_or(0);
    let freq_text = if freq_mhz > 0 {
        format!("{freq_mhz} MHz")
    } else {
        unknown()
    };

    let mem_total = sys.as_ref().map_or(0, System::total_memory);
    let mem_used = sys.as_ref().map_or(0, System::used_memory);
    let swap_total = sys.as_ref().map_or(0, System::total_swap);
    let swap_used = sys.as_ref().map_or(0, System::used_swap);

    let mem_text = if mem_total > 0 {
        format!("{} / {}", human_size(mem_used), human_size(mem_total))
    } else {
        unknown()
    };
    let swap_text = if swap_total > 0 {
        format!("{} / {}", human_size(swap_used), human_size(swap_total))
    } else {
        t("없음", "none").to_string()
    };

    let user = std::env::var("USER")
        .or_else(|_| std::env::var("USERNAME"))
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(unknown);
    let shell = std::env::var("SHELL")
        .or_else(|_| std::env::var("COMSPEC"))
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(unknown);
    let locale = std::env::var("LC_ALL")
        .or_else(|_| std::env::var("LANG"))
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(unknown);

    let clock = Some(MachineClock::Here);
    let rows = vec![
        SysInfoRow::new(Section::HostOs, "호스트명", "Hostname", host),
        SysInfoRow::new(Section::HostOs, "운영체제", "OS", os_name),
        SysInfoRow::new(Section::HostOs, "커널", "Kernel", kernel),
        SysInfoRow::new(Section::HostOs, "아키텍처", "Architecture", arch),
        SysInfoRow::new(Section::HostOs, "가동 시간", "Uptime", uptime),
        MachineClock::row(clock, MachineClock::now()),
        SysInfoRow::new(Section::HostOs, "시간대", "Timezone", tz),
        SysInfoRow::new(Section::Cpu, "모델", "Model", cpu_brand),
        SysInfoRow::new(Section::Cpu, "코어", "Cores", cores_text),
        SysInfoRow::new(Section::Cpu, "클럭", "Frequency", freq_text),
        SysInfoRow::new(Section::Memory, "메모리", "RAM", mem_text),
        SysInfoRow::new(Section::Memory, "스왑", "Swap", swap_text),
        SysInfoRow::new(Section::Runtime, "사용자", "User", user),
        SysInfoRow::new(Section::Runtime, "셸", "Shell", shell),
        SysInfoRow::new(Section::Runtime, "로캘", "Locale", locale),
    ];

    SysInfo {
        rows,
        clock,
        disks: DiskStatus::Loading,
        notes: Vec::new(),
    }
}

fn collect_local_disks() -> Vec<DiskEntry> {
    let Ok(disks) = sysinfo::Disks::new_with_refreshed_list() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for d in &disks {
        let total = d.total_space();
        if total == 0 {
            continue;
        }
        let used = total.saturating_sub(d.available_space());
        out.push(DiskEntry {
            mount: clean_mount(&d.mount_point().display().to_string()),
            source: clean_value(&d.name().to_string_lossy()),
            fs_type: clean_value(&d.file_system().to_string_lossy()),
            used,
            total,
        });
    }
    out.sort_by(|a, b| a.mount.cmp(&b.mount));
    out
}

// ---- Remote POSIX `sh -c` collector & pure parser ----

const REMOTE_COMMON_BASE: &str = "\
echo '@@hdir:uname'; \
printf 's=%s\\n' \"$(uname -s 2>/dev/null)\"; \
printf 'n=%s\\n' \"$(uname -n 2>/dev/null)\"; \
printf 'r=%s\\n' \"$(uname -r 2>/dev/null)\"; \
printf 'm=%s\\n' \"$(uname -m 2>/dev/null)\"; \
echo '@@hdir:env'; \
printf 'u=%s\\n' \"$(id -un 2>/dev/null)\"; \
printf 'sh=%s\\n' \"${SHELL:-}\"; \
printf 'loc=%s\\n' \"${ORIG_LOCALE:-}\"; \
printf 'tz=%s\\n' \"$(date '+%Z %z' 2>/dev/null)\"; ";

const REMOTE_LINUX: &str = "\
echo '@@hdir:os'; head -n 32 /etc/os-release 2>/dev/null; \
echo '@@hdir:model'; awk -F: '/^(model name|Hardware|Processor)[[:space:]]*:/{print $2; exit}' /proc/cpuinfo 2>/dev/null; \
echo '@@hdir:ncpu'; { nproc 2>/dev/null || grep -c '^processor' /proc/cpuinfo 2>/dev/null; }; \
echo '@@hdir:freq'; { cat /sys/devices/system/cpu/cpu0/cpufreq/scaling_cur_freq 2>/dev/null || awk -F: '/^cpu MHz[[:space:]]*:/{print $2; exit}' /proc/cpuinfo 2>/dev/null; }; \
echo '@@hdir:mem'; awk '/^(MemTotal|MemAvailable|MemFree|Buffers|Cached|SwapTotal|SwapFree):/' /proc/meminfo 2>/dev/null; \
echo '@@hdir:up'; cat /proc/uptime 2>/dev/null; ";

const REMOTE_BSD: &str = "\
echo '@@hdir:swvers'; sw_vers 2>/dev/null; \
echo '@@hdir:model'; { sysctl -n machdep.cpu.brand_string || sysctl -n hw.model; } 2>/dev/null; \
echo '@@hdir:ncpu'; sysctl -n hw.ncpu 2>/dev/null; \
echo '@@hdir:pcpu'; sysctl -n hw.physicalcpu 2>/dev/null; \
echo '@@hdir:freq'; sysctl -n hw.cpufrequency 2>/dev/null; \
echo '@@hdir:memsize'; { sysctl -n hw.memsize || sysctl -n hw.physmem; } 2>/dev/null; \
echo '@@hdir:swap'; sysctl -n vm.swapusage 2>/dev/null; \
echo '@@hdir:boot'; sysctl -n kern.boottime 2>/dev/null; \
echo '@@hdir:now'; date +%s 2>/dev/null; ";

/// Build the POSIX `sh -c` script body for base system info (without `df`).
pub(crate) fn remote_base_script(os: &RemoteOs) -> String {
    let body = match os {
        RemoteOs::Linux => format!("{REMOTE_COMMON_BASE}{REMOTE_LINUX}"),
        RemoteOs::Bsd => format!("{REMOTE_COMMON_BASE}{REMOTE_BSD}"),
        RemoteOs::Other(_) => {
            format!(
                "{REMOTE_COMMON_BASE}if [ -r /proc/meminfo ]; then {REMOTE_LINUX}else {REMOTE_BSD}fi; "
            )
        }
    };
    // (the time last: what is told of it goes on from when the answer is here)
    let time = "echo '@@hdir:clock'; date '+%Y-%m-%dT%H:%M:%S' 2>/dev/null; ";
    format!(
        "ORIG_LOCALE=\"${{LC_ALL:-${{LANG:-}}}}\"; {SCRIPT_HEAD}{{ {body}{time}}} | head -c {SYSINFO_OUTPUT_CAP}; true"
    )
}

/// Build the POSIX `sh -c` script body for disks (`df -P -k` without doubling
/// output when `df` exits non-zero after printing valid rows, plus
/// `/proc/self/mounts` on Linux for filesystem types).
pub(crate) fn remote_disk_script(os: &RemoteOs) -> String {
    let mounts = match os {
        RemoteOs::Linux => "echo '@@hdir:mounts'; cat /proc/self/mounts 2>/dev/null; ",
        RemoteOs::Other(_) => {
            "if [ -r /proc/self/mounts ]; then echo '@@hdir:mounts'; cat /proc/self/mounts 2>/dev/null; fi; "
        }
        RemoteOs::Bsd => "",
    };
    // Only fall back to `df -P` when `df -P -k` printed nothing at all.
    let df_part = "echo '@@hdir:disk'; dfo=$(df -P -k 2>/dev/null); if [ -n \"$dfo\" ]; then printf '%s\\n' \"$dfo\"; else df -P 2>/dev/null; fi; ";
    format!("{SCRIPT_HEAD}{{ {mounts}{df_part}}} | head -c {SYSINFO_OUTPUT_CAP}; true")
}

/// Build the `sh -c` command that gathers base system info (without `df`).
pub fn remote_cmd(os: &RemoteOs) -> Vec<u8> {
    let script = remote_base_script(os);
    let mut cmd = b"sh -c ".to_vec();
    cmd.extend(crate::remote::sh_quote(script.as_bytes()));
    cmd
}

/// Build the `sh -c` command that gathers remote disk usage (`df -P`).
pub fn remote_disk_cmd(os: &RemoteOs) -> Vec<u8> {
    let script = remote_disk_script(os);
    let mut cmd = b"sh -c ".to_vec();
    cmd.extend(crate::remote::sh_quote(script.as_bytes()));
    cmd
}

/// Spawn remote system info collection on two worker threads (base + disks),
/// cancellable via `cancel`.
pub fn spawn_collect_remote(
    session: Arc<RemoteSession>,
    cancel: Arc<AtomicBool>,
) -> Receiver<SysInfoMsg> {
    spawn_collect_remote_counted(
        session,
        cancel,
        Arc::new(()),
        Arc::new(AtomicBool::new(false)),
    )
}

/// Remote [`Source`] whose workers hold a clone of `readers` until they exit,
/// matching [`crate::netinfo::remote_source_counted`]. At most one remote `df`
/// runs at a time per pane so repeated `r` presses cannot pile up stuck `df`
/// processes on a server.
pub fn remote_source_counted(
    session: Arc<RemoteSession>,
    cancel: Arc<AtomicBool>,
    readers: &Arc<()>,
) -> Source {
    let readers = Arc::clone(readers);
    let disk_busy = Arc::new(AtomicBool::new(false));
    Box::new(move || {
        spawn_collect_remote_counted(
            Arc::clone(&session),
            Arc::clone(&cancel),
            Arc::clone(&readers),
            Arc::clone(&disk_busy),
        )
    })
}

struct BusyFlagGuard(Arc<AtomicBool>);
impl Drop for BusyFlagGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

fn spawn_collect_remote_counted(
    session: Arc<RemoteSession>,
    cancel: Arc<AtomicBool>,
    alive: Arc<()>,
    disk_busy: Arc<AtomicBool>,
) -> Receiver<SysInfoMsg> {
    let (tx, rx) = mpsc::channel();
    let tx_disks = tx.clone();

    let sess_base = Arc::clone(&session);
    let cancel_base = Arc::clone(&cancel);
    let alive_base = Arc::clone(&alive);
    let _ = std::thread::Builder::new()
        .name("hdir-sysinfo-remote".into())
        .spawn(move || {
            let _alive = alive_base;
            let cmd = remote_cmd(&sess_base.os);
            let res =
                run_bounded(&sess_base, &cmd, &cancel_base, REMOTE_BASE_TIMEOUT).and_then(|out| {
                    if out.code != Some(0) {
                        return Err(crate::monitor_remote::failure_text(&out));
                    }
                    let cut = out.stdout.len() >= SYSINFO_OUTPUT_CAP;
                    let text = String::from_utf8_lossy(&out.stdout);
                    let mut info = parse_remote_base(&text);
                    if cut {
                        info.notes.push(cut_note());
                    }
                    Ok(info)
                });
            if !cancel_base.load(Ordering::Relaxed) {
                let _ = tx.send(SysInfoMsg::Base(res));
            }
        });

    if disk_busy
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        if !cancel.load(Ordering::Relaxed) {
            let _ = tx_disks.send(SysInfoMsg::Disks(DiskStatus::TimedOut));
        }
        return rx;
    }

    let _ = std::thread::Builder::new()
        .name("hdir-sysinfo-remote-disks".into())
        .spawn(move || {
            let _alive = alive;
            let _busy = BusyFlagGuard(disk_busy);
            let cmd = remote_disk_cmd(&session.os);
            let status = match run_bounded(&session, &cmd, &cancel, REMOTE_DISK_TIMEOUT) {
                Ok(out) => {
                    if out.code != Some(0) && out.stdout.is_empty() {
                        DiskStatus::Failed(clean_value(&crate::monitor_remote::failure_text(&out)))
                    } else {
                        let text = String::from_utf8_lossy(&out.stdout);
                        DiskStatus::Ready(parse_remote_disks(&text))
                    }
                }
                Err(why) => {
                    if why == crate::session::timeout_msg() {
                        DiskStatus::TimedOut
                    } else {
                        DiskStatus::Failed(clean_value(&why))
                    }
                }
            };
            if !cancel.load(Ordering::Relaxed) {
                let _ = tx_disks.send(SysInfoMsg::Disks(status));
            }
        });

    rx
}

/// Parse the `@@hdir:` sectioned output of [`remote_cmd`] (base info; disks
/// stay [`DiskStatus::Loading`] unless a `@@hdir:disk` section is also present).
pub fn parse_remote_base(out: &str) -> SysInfo {
    let sec = sections(out);
    let first_non_empty = |name: &str| -> Option<String> {
        sec.get(name)?
            .iter()
            .map(|l| l.trim())
            .find(|l| !l.is_empty())
            .map(clean_value)
    };
    let kv = |name: &str, key: &str| -> Option<String> {
        let prefix = format!("{key}=");
        sec.get(name)?
            .iter()
            .find_map(|l| l.strip_prefix(&prefix))
            .map(clean_value)
            .filter(|s| !s.is_empty())
    };

    let uname_s = kv("uname", "s").unwrap_or_default();
    let host = kv("uname", "n").unwrap_or_else(unknown);
    let kernel_rel = kv("uname", "r").unwrap_or_default();
    let kernel = match (uname_s.is_empty(), kernel_rel.is_empty()) {
        (false, false) => clean_value(&format!("{uname_s} {kernel_rel}")),
        (false, true) => clean_value(&uname_s),
        (true, false) => clean_value(&kernel_rel),
        (true, true) => unknown(),
    };
    let arch = kv("uname", "m").unwrap_or_else(unknown);

    let os_name = parse_os_release(sec.get("os").map(Vec::as_slice).unwrap_or(&[]))
        .or_else(|| parse_sw_vers(sec.get("swvers").map(Vec::as_slice).unwrap_or(&[])))
        .or_else(|| (!uname_s.is_empty()).then(|| clean_value(&uname_s)))
        .unwrap_or_else(unknown);

    let uptime = parse_uptime_linux(sec.get("up").map(Vec::as_slice).unwrap_or(&[]))
        .or_else(|| {
            parse_uptime_bsd(
                sec.get("boot").map(Vec::as_slice).unwrap_or(&[]),
                sec.get("now").map(Vec::as_slice).unwrap_or(&[]),
            )
        })
        .map(format_uptime)
        .unwrap_or_else(unknown);

    let cpu_brand = first_non_empty("model").unwrap_or_else(unknown);
    let logical: Option<u64> = first_non_empty("ncpu").and_then(|s| s.parse().ok());
    let physical: Option<u64> = first_non_empty("pcpu").and_then(|s| s.parse().ok());
    let cores_text = match (logical, physical) {
        (Some(l), Some(p)) if l > 0 && p > 0 => {
            crate::tr!("논리 {l}코어 (물리 {p}코어)", "{l} logical ({p} physical)")
        }
        (Some(l), _) if l > 0 => crate::tr!("{l}코어", "{l} cores"),
        _ => unknown(),
    };
    let freq_text = first_non_empty("freq").and_then(|s| parse_freq_mhz(&s));

    let (mem_text, swap_text) = parse_mem_linux(sec.get("mem").map(Vec::as_slice).unwrap_or(&[]))
        .or_else(|| {
            parse_mem_bsd(
                sec.get("memsize").map(Vec::as_slice).unwrap_or(&[]),
                sec.get("swap").map(Vec::as_slice).unwrap_or(&[]),
            )
        })
        .unwrap_or_else(|| (unknown(), unknown()));

    let user = kv("env", "u").unwrap_or_else(unknown);
    let shell = kv("env", "sh").unwrap_or_else(unknown);
    let locale = kv("env", "loc").unwrap_or_else(unknown);
    let tz = kv("env", "tz").unwrap_or_else(unknown);

    let now = MachineClock::now();
    let clock = first_non_empty("clock").and_then(|s| MachineClock::of_server(&s, now));

    let mut rows = vec![
        SysInfoRow::new(Section::HostOs, "호스트명", "Hostname", host),
        SysInfoRow::new(Section::HostOs, "운영체제", "OS", os_name),
        SysInfoRow::new(Section::HostOs, "커널", "Kernel", kernel),
        SysInfoRow::new(Section::HostOs, "아키텍처", "Architecture", arch),
        SysInfoRow::new(Section::HostOs, "가동 시간", "Uptime", uptime),
        MachineClock::row(clock, now),
        SysInfoRow::new(Section::HostOs, "시간대", "Timezone", tz),
        SysInfoRow::new(Section::Cpu, "모델", "Model", cpu_brand),
        SysInfoRow::new(Section::Cpu, "코어", "Cores", cores_text),
    ];
    if let Some(freq) = freq_text {
        rows.push(SysInfoRow::new(Section::Cpu, "클럭", "Frequency", freq));
    }
    rows.extend([
        SysInfoRow::new(Section::Memory, "메모리", "RAM", mem_text),
        SysInfoRow::new(Section::Memory, "스왑", "Swap", swap_text),
        SysInfoRow::new(Section::Runtime, "사용자", "User", user),
        SysInfoRow::new(Section::Runtime, "셸", "Shell", shell),
        SysInfoRow::new(Section::Runtime, "로캘", "Locale", locale),
    ]);

    let disks = if sec.contains_key("disk") {
        DiskStatus::Ready(parse_remote_disks(out))
    } else {
        DiskStatus::Loading
    };

    SysInfo {
        rows,
        clock,
        disks,
        notes: Vec::new(),
    }
}

/// Parse the `@@hdir:` sectioned output of [`remote_disk_cmd`].
pub fn parse_remote_disks(out: &str) -> Vec<DiskEntry> {
    let sec = sections(out);
    let mounts = parse_proc_mounts(sec.get("mounts").map(Vec::as_slice).unwrap_or(&[]));
    let mut disks = parse_df_p(sec.get("disk").map(Vec::as_slice).unwrap_or(&[]));
    for d in &mut disks {
        if d.fs_type.is_empty()
            && let Some(ft) = mounts.get(&d.mount)
        {
            d.fs_type = clean_value(ft);
        }
    }
    disks
}

/// Parse CPU frequency from Linux `scaling_cur_freq` (kHz), `/proc/cpuinfo`
/// `cpu MHz` (float MHz), or BSD `hw.cpufrequency` (Hz).
fn parse_freq_mhz(raw: &str) -> Option<String> {
    let val: f64 = raw.trim().parse().ok()?;
    if !val.is_finite() || val <= 0.0 {
        return None;
    }
    let mhz = if val >= 100_000_000.0 {
        // Hz (e.g. 2_400_000_000)
        (val / 1_000_000.0).round() as u64
    } else if val >= 100_000.0 {
        // kHz (e.g. 2_400_000)
        (val / 1_000.0).round() as u64
    } else {
        // MHz (e.g. 2499.998)
        val.round() as u64
    };
    (mhz > 0).then(|| format!("{mhz} MHz"))
}

fn parse_os_release(lines: &[&str]) -> Option<String> {
    let mut pretty = None;
    let mut name = None;
    for line in lines {
        let line = line.trim();
        if let Some(val) = line.strip_prefix("PRETTY_NAME=") {
            pretty = Some(unquote(val));
        } else if let Some(val) = line.strip_prefix("NAME=") {
            name = Some(unquote(val));
        }
    }
    pretty
        .or(name)
        .map(|s| clean_value(&s))
        .filter(|s| !s.is_empty())
}

fn parse_sw_vers(lines: &[&str]) -> Option<String> {
    let mut name = None;
    let mut ver = None;
    for line in lines {
        if let Some(v) = line.strip_prefix("ProductName:") {
            name = Some(v.trim().to_string());
        } else if let Some(v) = line.strip_prefix("ProductVersion:") {
            ver = Some(v.trim().to_string());
        }
    }
    match (name, ver) {
        (Some(n), Some(v)) => Some(clean_value(&format!("{n} {v}"))),
        (Some(n), None) => Some(clean_value(&n)),
        _ => None,
    }
}

fn unquote(s: &str) -> String {
    let s = s.trim();
    if s.len() >= 2
        && ((s.starts_with('"') && s.ends_with('"')) || (s.starts_with('\'') && s.ends_with('\'')))
    {
        return s[1..s.len() - 1].to_string();
    }
    s.to_string()
}

fn parse_uptime_linux(lines: &[&str]) -> Option<u64> {
    let first = lines.first()?.split_whitespace().next()?;
    let secs: f64 = first.parse().ok()?;
    (secs >= 0.0).then_some(secs as u64)
}

fn parse_uptime_bsd(boot_lines: &[&str], now_lines: &[&str]) -> Option<u64> {
    let now: u64 = now_lines.first()?.trim().parse().ok()?;
    let boot_line = boot_lines.first()?;
    let idx = boot_line.find("sec = ")?;
    let rest = &boot_line[idx + 6..];
    let sec_str = rest.split(|c: char| !c.is_ascii_digit()).next()?;
    let boot: u64 = sec_str.parse().ok()?;
    Some(now.saturating_sub(boot))
}

fn parse_mem_linux(lines: &[&str]) -> Option<(String, String)> {
    let mut total_kb = None;
    let mut avail_kb = None;
    let mut free_kb = None;
    let mut swap_total_kb = None;
    let mut swap_free_kb = None;
    for line in lines {
        let mut it = line.split_whitespace();
        let key = it.next()?;
        let val: u64 = it.next()?.parse().ok()?;
        match key {
            "MemTotal:" => total_kb = Some(val),
            "MemAvailable:" => avail_kb = Some(val),
            "MemFree:" => free_kb = Some(val),
            "SwapTotal:" => swap_total_kb = Some(val),
            "SwapFree:" => swap_free_kb = Some(val),
            _ => {}
        }
    }
    let total = total_kb? * 1024;
    let mem_text = match avail_kb.or(free_kb) {
        Some(avail) => {
            let used = total.saturating_sub(avail * 1024);
            format!("{} / {}", human_size(used), human_size(total))
        }
        None => human_size(total),
    };
    let swap_text = match swap_total_kb {
        Some(0) => t("없음", "none").to_string(),
        Some(st) => {
            let st_b = st * 1024;
            let sf_b = swap_free_kb.unwrap_or(st) * 1024;
            format!(
                "{} / {}",
                human_size(st_b.saturating_sub(sf_b)),
                human_size(st_b)
            )
        }
        None => unknown(),
    };
    Some((mem_text, swap_text))
}

/// Parse a `sysctl vm.swapusage` size token like `2048.00M`, `1.50G`, `512.00K`.
fn parse_bsd_size(token: &str) -> Option<u64> {
    let token = token.trim().trim_end_matches(',');
    let unit = token.chars().last()?;
    let (num_str, mult): (&str, f64) = match unit {
        'K' | 'k' => (&token[..token.len() - 1], 1024.0),
        'M' | 'm' => (&token[..token.len() - 1], 1024.0 * 1024.0),
        'G' | 'g' => (&token[..token.len() - 1], 1024.0 * 1024.0 * 1024.0),
        'T' | 't' => (&token[..token.len() - 1], 1024.0 * 1024.0 * 1024.0 * 1024.0),
        'B' | 'b' => (&token[..token.len() - 1], 1.0),
        _ => (token, 1.0),
    };
    let val: f64 = num_str.parse().ok()?;
    (val.is_finite() && val >= 0.0).then_some((val * mult).round() as u64)
}

fn parse_bsd_swap_line(line: &str) -> Option<String> {
    let find_val = |key: &str| -> Option<u64> {
        let idx = line.find(key)?;
        let rest = line[idx + key.len()..].trim_start();
        let rest = rest.strip_prefix('=')?.trim_start();
        let tok = rest.split_whitespace().next()?;
        parse_bsd_size(tok)
    };
    let total = find_val("total")?;
    if total == 0 {
        return Some(t("없음", "none").to_string());
    }
    let used = find_val("used").unwrap_or(0);
    Some(format!("{} / {}", human_size(used), human_size(total)))
}

fn parse_mem_bsd(memsize_lines: &[&str], swap_lines: &[&str]) -> Option<(String, String)> {
    let bytes: u64 = memsize_lines.first()?.trim().parse().ok()?;
    let mem_text = human_size(bytes);
    let swap_text = swap_lines
        .first()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .and_then(parse_bsd_swap_line)
        .unwrap_or_else(unknown);
    Some((mem_text, swap_text))
}

/// Unescape `/proc/self/mounts` octal escapes (`\040`, `\011`, `\012`, `\134`).
fn unescape_mount_field(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\'
            && i + 3 < bytes.len()
            && bytes[i + 1..i + 4]
                .iter()
                .all(|b| (b'0'..=b'7').contains(b))
        {
            let v =
                ((bytes[i + 1] - b'0') << 6) | ((bytes[i + 2] - b'0') << 3) | (bytes[i + 3] - b'0');
            out.push(v);
            i += 4;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn parse_proc_mounts(lines: &[&str]) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for line in lines {
        let mut it = line.split_whitespace();
        let Some(_dev) = it.next() else { continue };
        let Some(mp) = it.next() else { continue };
        let Some(fstype) = it.next() else { continue };
        map.insert(clean_mount(&unescape_mount_field(mp)), fstype.to_string());
    }
    map
}

/// Parse POSIX `df -P -k` output.
///
/// Locates the numeric `<total> <used> <avail> <cap%>` window in each row so
/// sources containing spaces (`//host/my share`, `map auto_home`) and mount
/// points containing Hangul or consecutive spaces are preserved intact.
pub(crate) fn parse_df_p(lines: &[&str]) -> Vec<DiskEntry> {
    let mut out = Vec::new();
    for (idx, raw_line) in lines.iter().enumerate() {
        let line = raw_line.trim_end_matches(['\r', '\n']);
        if idx == 0 && line.trim_start().starts_with("Filesystem") {
            continue;
        }
        // Collect (start_byte, end_byte, slice) for each whitespace-delimited token.
        let mut toks: Vec<(usize, usize, &str)> = Vec::new();
        let mut in_tok = false;
        let mut start = 0;
        for (i, ch) in line.char_indices() {
            if ch.is_whitespace() {
                if in_tok {
                    toks.push((start, i, &line[start..i]));
                    in_tok = false;
                }
            } else if !in_tok {
                start = i;
                in_tok = true;
            }
        }
        if in_tok {
            toks.push((start, line.len(), &line[start..]));
        }
        if toks.len() < 6 {
            continue;
        }
        // Find `<u64> <u64> <u64> <pct%>` preceded by >= 1 source token and
        // followed by >= 1 mount token.
        let mut found = None;
        for i in 1..=toks.len() - 5 {
            let Ok(blocks_k) = toks[i].2.parse::<u64>() else {
                continue;
            };
            let Ok(used_k) = toks[i + 1].2.parse::<u64>() else {
                continue;
            };
            // Available blocks can be negative on nearly full filesystems (reserved blocks).
            if toks[i + 2].2.parse::<i64>().is_err() {
                continue;
            }
            let cap = toks[i + 3].2;
            let cap_ok = cap == "-"
                || cap.strip_suffix('%').is_some_and(|p| {
                    p == "-" || (!p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
                });
            if !cap_ok {
                continue;
            }
            let mount_start = toks[i + 4].0;
            if blocks_k == 0 {
                found = None;
                break;
            }
            let source = line[..toks[i].0].trim();
            let mount = &line[mount_start..];
            found = Some((source, mount, used_k, blocks_k));
            break;
        }
        if let Some((source, mount, used_k, blocks_k)) = found {
            out.push(DiskEntry {
                mount: clean_mount(mount),
                source: clean_value(source),
                fs_type: String::new(),
                used: used_k.saturating_mul(1024),
                total: blocks_k.saturating_mul(1024),
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_remote_linux_extracts_all_sections_and_sanitizes_untrusted_text() {
        let out = "\
@@hdir:uname
s=Linux
n=app-01\x1b[31m\u{202e}evil
r=6.8.0-45-generic
m=x86_64
@@hdir:os
NAME=\"ExampleOS\"
PRETTY_NAME=\"ExampleOS 24.04 LTS\"
@@hdir:model
 Intel(R) Xeon(R) Test CPU @ 2.50GHz
@@hdir:ncpu
8
@@hdir:freq
2500000
@@hdir:mem
MemTotal:       16384000 kB
MemAvailable:    8192000 kB
SwapTotal:       2097152 kB
SwapFree:        1048576 kB
@@hdir:up
90061.50 12345.00
@@hdir:env
u=ops
sh=/bin/bash
loc=en_US.UTF-8
tz=UTC +0000
@@hdir:clock
2026-12-30T23:59:58
";
        let info = parse_remote_base(out);
        let get = |en: &str| {
            info.rows
                .iter()
                .find(|r| r.label_en == en)
                .map(|r| r.value.as_str())
                .unwrap()
        };
        assert!(!get("Hostname").contains('\x1b'));
        assert!(!get("Hostname").contains('\u{202e}'));
        assert_eq!(get("OS"), "ExampleOS 24.04 LTS");
        assert_eq!(get("Kernel"), "Linux 6.8.0-45-generic");
        assert_eq!(get("Architecture"), "x86_64");
        assert!(get("Model").contains("Xeon"));
        assert!(get("Cores").contains('8'));
        assert_eq!(get("Frequency"), "2500 MHz");
        assert_eq!(get("User"), "ops");
        assert_eq!(get("Shell"), "/bin/bash");
        assert_eq!(get("Locale"), "en_US.UTF-8");
        assert_eq!(get("Timezone"), "UTC +0000");
        assert!(get("System time").starts_with("2026-12-30 23:59:58 ("));
        assert!(matches!(info.clock, Some(MachineClock::Ahead(_))));
        assert_eq!(info.disks, DiskStatus::Loading);
    }

    #[test]
    fn the_clock_of_a_server_runs_on_from_what_it_said() {
        use crate::i18n::{Lang, with_lang};
        // (whatever the clock of this computer says)
        for now in [1_700_000_000, 0] {
            let clock = MachineClock::of_server("2026-12-30T23:59:58", now).unwrap();
            let at = |by| with_lang(Lang::Ko, || clock.text(now + by).unwrap());
            assert_eq!(at(0), "2026-12-30 23:59:58 (수)");
            assert_eq!(at(1), "2026-12-30 23:59:59 (수)");
            assert_eq!(at(2 + 86_400), "2027-01-01 00:00:00 (금)");
        }
        let here = with_lang(Lang::En, || MachineClock::Here.text(1_700_000_005)).unwrap();
        let local = crate::clock::local(1_700_000_005).unwrap();
        assert!(
            here.starts_with(&format!("{}:25 (", local.long())),
            "{here}"
        );
        for wrong in [
            "",
            "2026-12-30",
            "2026-13-30T23:59:58",
            "2026-00-30T23:59:58",
            "2026-12-32T23:59:58",
            "2026-12-30T24:59:58",
            "2026-12-30T23:60:58",
            "2026-12-30T23:59:61",
            "2026-12-30T23:59:5",
            "+026-12-30T23:59:58",
            "2026-12-30T23:59:58Z",
            "２026-12-30T23:59",
        ] {
            assert_eq!(MachineClock::of_server(wrong, 0), None, "{wrong}");
        }
    }

    #[test]
    fn this_computer_has_the_time_beside_its_zone() {
        let info = collect_local_base();
        let at = |en: &str| info.rows.iter().position(|r| r.label_en == en).unwrap();
        assert_eq!(at("System time") + 1, at("Timezone"));
        assert_eq!(info.clock, Some(MachineClock::Here));
        assert!(info.rows[at("System time")].value.ends_with(')'));
    }

    #[test]
    fn parse_remote_uname_empty_field_does_not_shift_later_fields() {
        let out = "@@hdir:uname\ns=Linux\nn=\nr=6.8.0\nm=aarch64\n";
        let info = parse_remote_base(out);
        let get = |en: &str| {
            info.rows
                .iter()
                .find(|r| r.label_en == en)
                .map(|r| r.value.as_str())
                .unwrap()
        };
        assert!(get("Hostname") == "알 수 없음" || get("Hostname") == "not known");
        assert_eq!(get("Kernel"), "Linux 6.8.0");
        assert_eq!(get("Architecture"), "aarch64");
    }

    #[test]
    fn parse_remote_missing_proc_and_sysctl_never_fails_whole_page() {
        let out = "@@hdir:uname\ns=Linux\nn=test-host\nr=\nm=x86_64\n";
        let info = parse_remote_base(out);
        assert!(!info.rows.is_empty());
        let get = |en: &str| {
            info.rows
                .iter()
                .find(|r| r.label_en == en)
                .map(|r| r.value.as_str())
                .unwrap()
        };
        assert_eq!(get("Hostname"), "test-host");
        assert_eq!((get("System time"), info.clock), (&*unknown(), None));
        assert!(get("Model") == "알 수 없음" || get("Model") == "not known");
        assert!(get("RAM") == "알 수 없음" || get("RAM") == "not known");
    }

    #[test]
    fn parse_remote_bsd_handles_sw_vers_sysctl_and_formatted_swap() {
        let out = "\
@@hdir:uname
s=Darwin
n=mac-test
r=24.1.0
m=arm64
@@hdir:swvers
ProductName: macOS
ProductVersion: 15.1
@@hdir:model
Apple Test Silicon
@@hdir:ncpu
12
@@hdir:pcpu
6
@@hdir:freq
3200000000
@@hdir:memsize
34359738368
@@hdir:swap
total = 2048.00M used = 512.00M free = 1536.00M
@@hdir:boot
{ sec = 1700000000, usec = 0 }
@@hdir:now
1700003660
@@hdir:env
u=dev
sh=/bin/zsh
loc=ko_KR.UTF-8
tz=KST +0900
";
        let info = parse_remote_base(out);
        let get = |en: &str| {
            info.rows
                .iter()
                .find(|r| r.label_en == en)
                .map(|r| r.value.as_str())
                .unwrap()
        };
        assert_eq!(get("OS"), "macOS 15.1");
        assert_eq!(get("Model"), "Apple Test Silicon");
        assert_eq!(get("Frequency"), "3200 MHz");
        assert!(get("Cores").contains("12") && get("Cores").contains('6'));
        assert!(get("RAM").contains("32"));
        assert!(
            get("Swap").contains('/') && !get("Swap").contains("total ="),
            "BSD swap must be formatted, got: {}",
            get("Swap")
        );
    }

    #[test]
    fn parse_df_p_handles_spaces_in_source_and_consecutive_spaces_and_hangul_in_mount() {
        let disk_out = "\
@@hdir:mounts
/dev/vda1 / ext4 rw 0 0
//host/my\\040share /mnt/한글\\040\\040폴더 cifs rw 0 0
@@hdir:disk
Filesystem 1024-blocks Used Available Capacity Mounted on
/dev/vda1 104857600 41943040 62914560 40% /
//host/my share 209715200 104857600 104857600 50% /mnt/한글  폴더
map auto_home 1024 512 512 50% /System/Volumes/Data/home
";
        let disks = parse_remote_disks(disk_out);
        assert_eq!(disks.len(), 3, "{disks:?}");
        assert_eq!(disks[0].mount, "/");
        assert_eq!(disks[0].fs_type, "ext4");
        assert_eq!(disks[1].source, "//host/my share");
        assert_eq!(disks[1].mount, "/mnt/한글  폴더");
        assert_eq!(disks[1].fs_type, "cifs");
        assert_eq!(disks[2].source, "map auto_home");
        assert_eq!(disks[2].mount, "/System/Volumes/Data/home");
    }

    #[test]
    fn parse_df_p_keeps_nearly_full_disk_with_negative_available_blocks() {
        let lines = [
            "Filesystem 1024-blocks Used Available Capacity Mounted on",
            "/dev/vda1 104857600 104960000 -102400 101% /var",
        ];
        let disks = parse_df_p(&lines);
        assert_eq!(disks.len(), 1, "{disks:?}");
        assert_eq!(disks[0].mount, "/var");
        assert_eq!(disks[0].used, 104_960_000 * 1024);
        assert_eq!(disks[0].total, 104_857_600 * 1024);
    }

    #[test]
    fn local_disk_worker_timeout_and_slot_cap_use_isolated_counter() {
        let counter = Arc::new(AtomicUsize::new(0));
        let (r1_tx, r1_rx) = mpsc::channel::<()>();
        let (r2_tx, r2_rx) = mpsc::channel::<()>();

        let rx1 = spawn_collect_with_disks_counter(
            Duration::from_millis(40),
            Some(Arc::clone(&counter)),
            move || {
                let _ = r1_rx.recv_timeout(Duration::from_secs(5));
                Vec::new()
            },
        );
        let rx2 = spawn_collect_with_disks_counter(
            Duration::from_millis(40),
            Some(Arc::clone(&counter)),
            move || {
                let _ = r2_rx.recv_timeout(Duration::from_secs(5));
                Vec::new()
            },
        );

        let wait_both = |rx: &Receiver<SysInfoMsg>| {
            let mut got_base = false;
            let mut got_timeout = false;
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            while std::time::Instant::now() < deadline && !(got_base && got_timeout) {
                if let Ok(msg) = rx.recv_timeout(Duration::from_millis(50)) {
                    match msg {
                        SysInfoMsg::Base(Ok(info)) => {
                            assert!(!info.rows.is_empty());
                            assert!(
                                info.rows.iter().any(|r| r.label_en == "Timezone"),
                                "local base must include Timezone"
                            );
                            got_base = true;
                        }
                        SysInfoMsg::Disks(DiskStatus::TimedOut) => got_timeout = true,
                        _ => {}
                    }
                }
            }
            assert!(got_base && got_timeout);
        };
        wait_both(&rx1);
        wait_both(&rx2);

        // Both slots are still held: a 3rd call must immediately report TimedOut
        // without spawning another statvfs thread.
        let ran_third = Arc::new(AtomicBool::new(false));
        let ran_third_c = Arc::clone(&ran_third);
        let rx3 = spawn_collect_with_disks_counter(
            Duration::from_secs(5),
            Some(Arc::clone(&counter)),
            move || {
                ran_third_c.store(true, Ordering::SeqCst);
                Vec::new()
            },
        );
        wait_both(&rx3);
        assert!(
            !ran_third.load(Ordering::SeqCst),
            "3rd disk worker must be refused while 2 slots are stuck"
        );

        let _ = r1_tx.send(());
        let _ = r2_tx.send(());
    }

    #[test]
    fn remote_cmds_split_base_and_disk_and_never_double_df_output() {
        let base = remote_base_script(&RemoteOs::Linux);
        assert!(base.contains("LC_ALL=C"));
        assert!(
            !base.contains("df -P"),
            "df must not run inside base script"
        );

        let disk = remote_disk_script(&RemoteOs::Linux);
        assert!(disk.contains("LC_ALL=C"));
        assert!(disk.contains("df -P -k"));
        assert!(!disk.contains("df -PT"), "must not use non-POSIX df -PT");
        assert!(
            !disk.contains("|| df -P"),
            "must not double output when df -P -k exits 1 after printing"
        );
    }

    #[cfg(unix)]
    #[test]
    fn remote_scripts_actually_run_under_bin_sh_and_parse_cleanly() {
        use std::os::unix::fs::PermissionsExt;
        use std::process::Command;
        let os = if cfg!(target_os = "linux") {
            RemoteOs::Linux
        } else {
            RemoteOs::Bsd
        };
        let base_out = Command::new("/bin/sh")
            .arg("-c")
            .arg(remote_base_script(&os))
            .output()
            .expect("run /bin/sh base script");
        assert!(base_out.status.success(), "{base_out:?}");
        let base_text = String::from_utf8_lossy(&base_out.stdout);
        let info = parse_remote_base(&base_text);
        let host = info
            .rows
            .iter()
            .find(|r| r.label_en == "Hostname")
            .map(|r| r.value.as_str())
            .unwrap();
        assert!(
            !host.is_empty() && host != "not known" && host != "알 수 없음",
            "{info:?}"
        );
        // its clock is the one of this computer
        let now = crate::clock::unix_secs(std::time::SystemTime::now());
        let ran = |at| info.clock.unwrap().text(at);
        assert!(
            (-3..=3).any(|by| ran(now + by) == MachineClock::Here.text(now)),
            "{info:?}"
        );

        // Use a fake `df` in PATH so a dead network drive on a developer's Mac
        // can never hang this test.
        let tmp = tempfile::tempdir().unwrap();
        let fake_df = tmp.path().join("df");
        std::fs::write(
            &fake_df,
            "#!/bin/sh\necho 'Filesystem 1024-blocks Used Available Capacity Mounted on'\necho '/dev/vda1 104857600 41943040 62914560 40% /'\n",
        )
        .unwrap();
        std::fs::set_permissions(&fake_df, std::fs::Permissions::from_mode(0o755)).unwrap();
        let orig_path = std::env::var("PATH").unwrap_or_default();
        let safe_path = format!("{}:{orig_path}", tmp.path().display());

        let disk_out = Command::new("/bin/sh")
            .arg("-c")
            .arg(remote_disk_script(&os))
            .env("PATH", &safe_path)
            .output()
            .expect("run /bin/sh disk script");
        assert!(disk_out.status.success(), "{disk_out:?}");
        let disk_text = String::from_utf8_lossy(&disk_out.stdout);
        let disks = parse_remote_disks(&disk_text);
        assert_eq!(disks.len(), 1, "expected fake root mount in {disk_text}");
        assert_eq!(disks[0].mount, "/");
    }

    #[cfg(unix)]
    #[test]
    fn hanging_fake_df_in_path_does_not_block_base_script() {
        use std::os::unix::fs::PermissionsExt;
        use std::os::unix::process::CommandExt;
        use std::process::{Command, Stdio};

        let tmp = tempfile::tempdir().unwrap();
        let marker = tmp.path().join("df-started");
        let fake_df = tmp.path().join("df");
        std::fs::write(
            &fake_df,
            format!(
                "#!/bin/sh\necho ran > '{}'\nexec sleep 30\n",
                marker.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&fake_df, std::fs::Permissions::from_mode(0o755)).unwrap();
        let orig_path = std::env::var("PATH").unwrap_or_default();
        let poisoned_path = format!("{}:{orig_path}", tmp.path().display());

        // Base script completes immediately even when `df` hangs for 30s.
        let t0 = std::time::Instant::now();
        let base_out = Command::new("/bin/sh")
            .arg("-c")
            .arg(remote_base_script(&RemoteOs::Bsd))
            .env("PATH", &poisoned_path)
            .output()
            .expect("run base script with hanging df");
        assert!(base_out.status.success());
        assert!(
            t0.elapsed() < Duration::from_secs(5),
            "base script must not be blocked by hanging df"
        );
        assert!(!marker.exists(), "base script must never invoke df");

        // Disk script actually invokes the fake `df` (verified via marker file)
        // and runs in its own process group so we kill the whole group cleanly.
        let mut child = Command::new("/bin/sh")
            .arg("-c")
            .arg(remote_disk_script(&RemoteOs::Bsd))
            .env("PATH", &poisoned_path)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
            .expect("spawn disk script");

        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !marker.exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        let ran = marker.exists();
        let still_running = child.try_wait().unwrap().is_none();
        let pgid = -(child.id() as libc::pid_t);
        unsafe {
            libc::kill(pgid, libc::SIGKILL);
        }
        let _ = child.wait();
        assert!(ran, "disk script did not invoke the fake df");
        assert!(
            still_running,
            "disk script should be waiting on the fake df"
        );
    }

    #[test]
    fn remote_source_limits_concurrent_df_to_one_in_flight() {
        use crate::session::{Cmd, CmdOutput};
        use std::ffi::OsString;

        struct HoldDisk {
            disk_calls: AtomicUsize,
            release: std::sync::Mutex<Option<mpsc::Receiver<()>>>,
        }
        impl Cmd for HoldDisk {
            fn run(&self, _: &[OsString]) -> CmdOutput {
                CmdOutput {
                    code: Some(0),
                    stdout: Vec::new(),
                    stderr: Vec::new(),
                }
            }
            fn run_interactive(&self, argv: &[OsString]) -> CmdOutput {
                self.run(argv)
            }
            fn run_cancellable(&self, argv: &[OsString], cancel: &AtomicBool) -> CmdOutput {
                let is_disk = argv
                    .iter()
                    .any(|a| a.to_string_lossy().contains("@@hdir:disk"));
                if is_disk {
                    self.disk_calls.fetch_add(1, Ordering::SeqCst);
                    if let Some(rx) = self.release.lock().unwrap().take() {
                        let deadline = std::time::Instant::now() + Duration::from_secs(5);
                        while !cancel.load(Ordering::Relaxed)
                            && std::time::Instant::now() < deadline
                        {
                            if rx.recv_timeout(Duration::from_millis(20)).is_ok() {
                                break;
                            }
                        }
                    }
                    return CmdOutput {
                        code: Some(0),
                        stdout: b"@@hdir:disk\nFilesystem 1024-blocks Used Available Capacity Mounted on\n/dev/vda1 100 50 50 50% /\n".to_vec(),
                        stderr: Vec::new(),
                    };
                }
                CmdOutput {
                    code: Some(0),
                    stdout: b"@@hdir:uname\ns=Linux\nn=srv-demo\nr=6.8\nm=x86_64\n".to_vec(),
                    stderr: Vec::new(),
                }
            }
        }

        let (rel_tx, rel_rx) = mpsc::channel();
        let cmd = Arc::new(HoldDisk {
            disk_calls: AtomicUsize::new(0),
            release: std::sync::Mutex::new(Some(rel_rx)),
        });
        let session = Arc::new(RemoteSession::new(
            "demo".into(),
            crate::remote::SshTarget {
                host: "demo".into(),
                port: None,
                control_path: std::path::PathBuf::from("/tmp/none"),
            },
            RemoteOs::Linux,
            crate::remote::ScpMode::Sftp,
            cmd.clone(),
        ));
        let cancel = Arc::new(AtomicBool::new(false));
        let readers = Arc::new(());
        let mut src = remote_source_counted(session, Arc::clone(&cancel), &readers);

        let _rx1 = src();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while cmd.disk_calls.load(Ordering::SeqCst) == 0 && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(cmd.disk_calls.load(Ordering::SeqCst), 1);

        // Second call while first df is still in flight must NOT spawn a 2nd df
        // and must immediately report TimedOut.
        let rx2 = src();
        let mut got_timeout = false;
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while std::time::Instant::now() < deadline && !got_timeout {
            if let Ok(SysInfoMsg::Disks(DiskStatus::TimedOut)) =
                rx2.recv_timeout(Duration::from_millis(50))
            {
                got_timeout = true;
            }
        }
        assert!(got_timeout);
        assert_eq!(cmd.disk_calls.load(Ordering::SeqCst), 1);

        let _ = rel_tx.send(());
        cancel.store(true, Ordering::SeqCst);
    }
}
