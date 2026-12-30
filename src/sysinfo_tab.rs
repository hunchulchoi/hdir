//! HDIR-539: System Info tab data model, local collector (with separate
//! timeout-guarded disk worker), and remote POSIX `sh -c` collector/parser.
//!
//! Invariants:
//! - Never runs on the UI thread.
//! - Local disk collection (`sysinfo::Disks::new_with_refreshed_list`) runs on
//!   its own worker thread with a bounded timeout so a dead network mount never
//!   blocks OS/CPU/RAM/Runtime information.
//! - Remote script uses `LC_ALL=C`, POSIX `df -P` (compatible with BusyBox and
//!   macOS), `OUTPUT_CAP`, and `CloseGuard` cancellation.
//! - Missing `/proc` or `sysctl` sections produce "not known" rather than
//!   failing the whole page.
//! - No secrets or environment dumps: only user, shell, and locale.
//! - All untrusted text is length-capped and stripped of control/BiDi chars.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

use crate::compare_view::sanitize;
use crate::i18n::t;
use crate::monitor_remote::{OUTPUT_CAP, SCRIPT_HEAD, cut_note, run_bounded, sections};
use crate::remote::RemoteOs;
use crate::session::RemoteSession;
use crate::ui::human_size;

/// Maximum characters kept for any single untrusted field from a machine.
const MAX_VALUE_CHARS: usize = 200;
/// Maximum time local disk enumeration may take before showing "no answer".
pub const LOCAL_DISK_TIMEOUT: Duration = Duration::from_secs(3);
/// Maximum time a remote sysinfo script may run.
const REMOTE_TIMEOUT: Duration = Duration::from_secs(12);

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
    pub used: u64,
    pub total: u64,
}

/// Async state of the Disks section (populated separately on local so a dead
/// network mount never stalls the rest of the tab).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum DiskStatus {
    #[default]
    Loading,
    Ready(Vec<DiskEntry>),
    TimedOut,
}

/// Collected snapshot for the System Info tab.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SysInfo {
    pub rows: Vec<SysInfoRow>,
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

fn clean_value(raw: &str) -> String {
    let cleaned = sanitize(raw);
    let trimmed = cleaned.trim();
    if trimmed.chars().count() <= MAX_VALUE_CHARS {
        trimmed.to_string()
    } else {
        let mut out: String = trimmed.chars().take(MAX_VALUE_CHARS).collect();
        out.push('…');
        out
    }
}

fn unknown() -> String {
    t("알 수 없음", "not known").to_string()
}

pub fn format_uptime(secs: u64) -> String {
    let days = secs / 86_400;
    let hours = (secs % 86_400) / 3_600;
    let mins = (secs % 3_600) / 60;
    if days > 0 {
        crate::tr!("{days}일 {hours}시간 {mins}분", "{days}d {hours}h {mins}m")
    } else if hours > 0 {
        crate::tr!("{hours}시간 {mins}분", "{hours}h {mins}m")
    } else {
        crate::tr!("{mins}분", "{mins}m")
    }
}

/// Maximum live local `statvfs` disk workers allowed concurrently so repeated
/// refreshes on a dead network mount cannot leak unbounded threads.
const MAX_LOCAL_DISK_WORKERS: usize = 2;
static LIVE_DISK_WORKERS: AtomicUsize = AtomicUsize::new(0);

struct DiskWorkerGuard;
impl Drop for DiskWorkerGuard {
    fn drop(&mut self) {
        LIVE_DISK_WORKERS.fetch_sub(1, Ordering::AcqRel);
    }
}

fn try_acquire_disk_slot() -> Option<DiskWorkerGuard> {
    let mut cur = LIVE_DISK_WORKERS.load(Ordering::Acquire);
    loop {
        if cur >= MAX_LOCAL_DISK_WORKERS {
            return None;
        }
        match LIVE_DISK_WORKERS.compare_exchange(cur, cur + 1, Ordering::AcqRel, Ordering::Acquire)
        {
            Ok(_) => return Some(DiskWorkerGuard),
            Err(actual) => cur = actual,
        }
    }
}

/// Spawn local system info collection on background workers:
/// - Worker 1 gathers OS/CPU/Memory/Runtime immediately without calling `statvfs`.
/// - Worker 2 gathers disks on its own thread with [`LOCAL_DISK_TIMEOUT`] so a
///   dead network drive cannot block the tab.
pub fn spawn_collect() -> Receiver<SysInfoMsg> {
    spawn_collect_with_disks(LOCAL_DISK_TIMEOUT, collect_local_disks)
}

pub(crate) fn spawn_collect_with_disks<F>(
    disk_timeout: Duration,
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
            let Some(guard) = try_acquire_disk_slot() else {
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

    let rows = vec![
        SysInfoRow::new(Section::HostOs, "호스트명", "Hostname", host),
        SysInfoRow::new(Section::HostOs, "운영체제", "OS", os_name),
        SysInfoRow::new(Section::HostOs, "커널", "Kernel", kernel),
        SysInfoRow::new(Section::HostOs, "아키텍처", "Architecture", arch),
        SysInfoRow::new(Section::HostOs, "가동 시간", "Uptime", uptime),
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
            mount: clean_value(&d.mount_point().display().to_string()),
            source: clean_value(&d.name().to_string_lossy()),
            used,
            total,
        });
    }
    out.sort_by(|a, b| a.mount.cmp(&b.mount));
    out
}

// ---- Remote POSIX `sh -c` collector & pure parser ----

const REMOTE_COMMON: &str = "\
echo '@@hdir:uname'; uname -s 2>/dev/null; uname -n 2>/dev/null; uname -r 2>/dev/null; uname -m 2>/dev/null; \
echo '@@hdir:disk'; df -P -k 2>/dev/null || df -P 2>/dev/null; \
echo '@@hdir:env'; id -un 2>/dev/null || echo ''; printf '%s\\n' \"${SHELL:-}\"; printf '%s\\n' \"${ORIG_LOCALE:-}\"; date '+%Z %z' 2>/dev/null || echo ''; ";

const REMOTE_LINUX: &str = "\
echo '@@hdir:os'; head -n 32 /etc/os-release 2>/dev/null; \
echo '@@hdir:model'; awk -F: '/^(model name|Hardware|Processor)[[:space:]]*:/{print $2; exit}' /proc/cpuinfo 2>/dev/null; \
echo '@@hdir:ncpu'; { nproc 2>/dev/null || grep -c '^processor' /proc/cpuinfo 2>/dev/null; }; \
echo '@@hdir:mem'; awk '/^(MemTotal|MemAvailable|MemFree|Buffers|Cached|SwapTotal|SwapFree):/' /proc/meminfo 2>/dev/null; \
echo '@@hdir:up'; cat /proc/uptime 2>/dev/null; ";

const REMOTE_BSD: &str = "\
echo '@@hdir:swvers'; sw_vers 2>/dev/null; \
echo '@@hdir:model'; { sysctl -n machdep.cpu.brand_string || sysctl -n hw.model; } 2>/dev/null; \
echo '@@hdir:ncpu'; sysctl -n hw.ncpu 2>/dev/null; \
echo '@@hdir:pcpu'; sysctl -n hw.physicalcpu 2>/dev/null; \
echo '@@hdir:memsize'; { sysctl -n hw.memsize || sysctl -n hw.physmem; } 2>/dev/null; \
echo '@@hdir:swap'; sysctl -n vm.swapusage 2>/dev/null; \
echo '@@hdir:boot'; sysctl -n kern.boottime 2>/dev/null; \
echo '@@hdir:now'; date +%s 2>/dev/null; ";

/// Build the single POSIX `sh -c` command that gathers system info on a server.
pub fn remote_cmd(os: &RemoteOs) -> Vec<u8> {
    let body = match os {
        RemoteOs::Linux => format!("{REMOTE_COMMON}{REMOTE_LINUX}"),
        RemoteOs::Bsd => format!("{REMOTE_COMMON}{REMOTE_BSD}"),
        RemoteOs::Other(_) => {
            format!(
                "{REMOTE_COMMON}if [ -r /proc/meminfo ]; then {REMOTE_LINUX}else {REMOTE_BSD}fi; "
            )
        }
    };
    // Preserve the session's original locale before forcing LC_ALL=C for parsing.
    let script = format!(
        "ORIG_LOCALE=\"${{LC_ALL:-${{LANG:-}}}}\"; {SCRIPT_HEAD}{{ {body}}} | head -c {OUTPUT_CAP}; true"
    );
    let mut cmd = b"sh -c ".to_vec();
    cmd.extend(crate::remote::sh_quote(script.as_bytes()));
    cmd
}

/// Spawn remote system info collection on a worker thread, cancellable via `cancel`.
pub fn spawn_collect_remote(
    session: Arc<RemoteSession>,
    cancel: Arc<AtomicBool>,
) -> Receiver<SysInfoMsg> {
    spawn_collect_remote_counted(session, cancel, Arc::new(()))
}

/// Remote [`Source`] whose worker holds a clone of `readers` until it exits,
/// matching [`crate::netinfo::remote_source_counted`].
pub fn remote_source_counted(
    session: Arc<RemoteSession>,
    cancel: Arc<AtomicBool>,
    readers: &Arc<()>,
) -> Source {
    let readers = Arc::clone(readers);
    Box::new(move || {
        spawn_collect_remote_counted(
            Arc::clone(&session),
            Arc::clone(&cancel),
            Arc::clone(&readers),
        )
    })
}

fn spawn_collect_remote_counted(
    session: Arc<RemoteSession>,
    cancel: Arc<AtomicBool>,
    alive: Arc<()>,
) -> Receiver<SysInfoMsg> {
    let (tx, rx) = mpsc::channel();
    let _ = std::thread::Builder::new()
        .name("hdir-sysinfo-remote".into())
        .spawn(move || {
            let _alive = alive;
            let cmd = remote_cmd(&session.os);
            let res = run_bounded(&session, &cmd, &cancel, REMOTE_TIMEOUT).and_then(|out| {
                if out.code != Some(0) {
                    return Err(crate::monitor_remote::failure_text(&out));
                }
                let cut = out.stdout.len() >= OUTPUT_CAP;
                let text = String::from_utf8_lossy(&out.stdout);
                let mut info = parse_remote(&text);
                if cut {
                    info.notes.push(cut_note());
                }
                Ok(info)
            });
            if !cancel.load(Ordering::Relaxed) {
                let _ = tx.send(SysInfoMsg::Base(res));
            }
        });
    rx
}

/// Parse the `@@hdir:` sectioned output of [`remote_cmd`]. Missing sections
/// produce "not known" rather than failing the whole page.
pub fn parse_remote(out: &str) -> SysInfo {
    let sec = sections(out);
    let first_non_empty = |name: &str| -> Option<String> {
        sec.get(name)?
            .iter()
            .map(|l| l.trim())
            .find(|l| !l.is_empty())
            .map(clean_value)
    };

    let uname_lines: Vec<&str> = sec.get("uname").cloned().unwrap_or_default();
    let uname_s = uname_lines.first().map(|s| s.trim()).unwrap_or("");
    let host = uname_lines
        .get(1)
        .map(|s| clean_value(s))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(unknown);
    let kernel_rel = uname_lines.get(2).map(|s| s.trim()).unwrap_or("");
    let kernel = match (uname_s.is_empty(), kernel_rel.is_empty()) {
        (false, false) => clean_value(&format!("{uname_s} {kernel_rel}")),
        (false, true) => clean_value(uname_s),
        (true, false) => clean_value(kernel_rel),
        (true, true) => unknown(),
    };
    let arch = uname_lines
        .get(3)
        .map(|s| clean_value(s))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(unknown);

    let os_name = parse_os_release(sec.get("os").map(Vec::as_slice).unwrap_or(&[]))
        .or_else(|| parse_sw_vers(sec.get("swvers").map(Vec::as_slice).unwrap_or(&[])))
        .or_else(|| (!uname_s.is_empty()).then(|| clean_value(uname_s)))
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

    let (mem_text, swap_text) = parse_mem_linux(sec.get("mem").map(Vec::as_slice).unwrap_or(&[]))
        .or_else(|| {
            parse_mem_bsd(
                sec.get("memsize").map(Vec::as_slice).unwrap_or(&[]),
                sec.get("swap").map(Vec::as_slice).unwrap_or(&[]),
            )
        })
        .unwrap_or_else(|| (unknown(), unknown()));

    let env_lines: Vec<&str> = sec.get("env").cloned().unwrap_or_default();
    let user = env_lines
        .first()
        .map(|s| clean_value(s))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(unknown);
    let shell = env_lines
        .get(1)
        .map(|s| clean_value(s))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(unknown);
    let locale = env_lines
        .get(2)
        .map(|s| clean_value(s))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(unknown);
    let tz = env_lines
        .get(3)
        .map(|s| clean_value(s))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(unknown);

    let disks = parse_df_p(sec.get("disk").map(Vec::as_slice).unwrap_or(&[]));

    let rows = vec![
        SysInfoRow::new(Section::HostOs, "호스트명", "Hostname", host),
        SysInfoRow::new(Section::HostOs, "운영체제", "OS", os_name),
        SysInfoRow::new(Section::HostOs, "커널", "Kernel", kernel),
        SysInfoRow::new(Section::HostOs, "아키텍처", "Architecture", arch),
        SysInfoRow::new(Section::HostOs, "가동 시간", "Uptime", uptime),
        SysInfoRow::new(Section::HostOs, "시간대", "Timezone", tz),
        SysInfoRow::new(Section::Cpu, "모델", "Model", cpu_brand),
        SysInfoRow::new(Section::Cpu, "코어", "Cores", cores_text),
        SysInfoRow::new(Section::Memory, "메모리", "RAM", mem_text),
        SysInfoRow::new(Section::Memory, "스왑", "Swap", swap_text),
        SysInfoRow::new(Section::Runtime, "사용자", "User", user),
        SysInfoRow::new(Section::Runtime, "셸", "Shell", shell),
        SysInfoRow::new(Section::Runtime, "로캘", "Locale", locale),
    ];

    SysInfo {
        rows,
        disks: DiskStatus::Ready(disks),
        notes: Vec::new(),
    }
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

fn parse_mem_bsd(memsize_lines: &[&str], swap_lines: &[&str]) -> Option<(String, String)> {
    let total: u64 = memsize_lines.first()?.trim().parse().ok()?;
    let mem_text = human_size(total);
    let swap_text = swap_lines
        .first()
        .map(|s| clean_value(s))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(unknown);
    Some((mem_text, swap_text))
}

fn parse_df_p(lines: &[&str]) -> Vec<DiskEntry> {
    let mut out = Vec::new();
    for line in lines.iter().skip(1) {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() < 6 {
            continue;
        }
        let source = parts[0];
        let Ok(blocks_k) = parts[1].parse::<u64>() else {
            continue;
        };
        let Ok(used_k) = parts[2].parse::<u64>() else {
            continue;
        };
        if blocks_k == 0 {
            continue;
        }
        let mount = parts[5..].join(" ");
        out.push(DiskEntry {
            mount: clean_value(&mount),
            source: clean_value(source),
            used: used_k.saturating_mul(1024),
            total: blocks_k.saturating_mul(1024),
        });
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
Linux
app-01\x1b[31m\u{202e}evil
6.8.0-45-generic
x86_64
@@hdir:os
NAME=\"ExampleOS\"
PRETTY_NAME=\"ExampleOS 24.04 LTS\"
@@hdir:model
 Intel(R) Xeon(R) Test CPU @ 2.50GHz
@@hdir:ncpu
8
@@hdir:mem
MemTotal:       16384000 kB
MemAvailable:    8192000 kB
SwapTotal:       2097152 kB
SwapFree:        1048576 kB
@@hdir:up
90061.50 12345.00
@@hdir:disk
Filesystem 1024-blocks Used Available Capacity Mounted on
/dev/vda1 104857600 41943040 62914560 40% /
/dev/vdb1 209715200 104857600 104857600 50% /data
@@hdir:env
ops
/bin/bash
en_US.UTF-8
UTC +0000
";
        let info = parse_remote(out);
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
        assert_eq!(get("User"), "ops");
        assert_eq!(get("Shell"), "/bin/bash");
        assert_eq!(get("Locale"), "en_US.UTF-8");
        assert_eq!(get("Timezone"), "UTC +0000");
        match &info.disks {
            DiskStatus::Ready(d) => {
                assert_eq!(d.len(), 2);
                assert_eq!(d[0].mount, "/");
                assert_eq!(d[1].mount, "/data");
            }
            other => panic!("expected Ready disks, got {other:?}"),
        }
    }

    #[test]
    fn parse_remote_missing_proc_and_sysctl_never_fails_whole_page() {
        let out = "@@hdir:uname\nLinux\ntest-host\n\nx86_64\n";
        let info = parse_remote(out);
        assert!(!info.rows.is_empty());
        let get = |en: &str| {
            info.rows
                .iter()
                .find(|r| r.label_en == en)
                .map(|r| r.value.as_str())
                .unwrap()
        };
        assert_eq!(get("Hostname"), "test-host");
        assert!(get("Model") == "알 수 없음" || get("Model") == "not known");
        assert!(get("RAM") == "알 수 없음" || get("RAM") == "not known");
    }

    #[test]
    fn parse_remote_bsd_handles_sw_vers_and_sysctl() {
        let out = "\
@@hdir:uname
Darwin
mac-test
24.1.0
arm64
@@hdir:swvers
ProductName: macOS
ProductVersion: 15.1
@@hdir:model
Apple Test Silicon
@@hdir:ncpu
12
@@hdir:pcpu
6
@@hdir:memsize
34359738368
@@hdir:swap
total = 2048.00M used = 512.00M free = 1536.00M
@@hdir:boot
{ sec = 1700000000, usec = 0 }
@@hdir:now
1700003660
@@hdir:env
dev
/bin/zsh
ko_KR.UTF-8
KST +0900
";
        let info = parse_remote(out);
        let get = |en: &str| {
            info.rows
                .iter()
                .find(|r| r.label_en == en)
                .map(|r| r.value.as_str())
                .unwrap()
        };
        assert_eq!(get("OS"), "macOS 15.1");
        assert_eq!(get("Model"), "Apple Test Silicon");
        assert!(get("Cores").contains("12") && get("Cores").contains('6'));
        assert!(get("RAM").contains("32"));
    }

    #[test]
    fn local_disk_worker_timeout_does_not_block_base_info() {
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let rx = spawn_collect_with_disks(Duration::from_millis(40), move || {
            let _ = release_rx.recv_timeout(Duration::from_secs(5));
            Vec::new()
        });
        let mut got_base = false;
        let mut got_timeout = false;
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while std::time::Instant::now() < deadline && !(got_base && got_timeout) {
            if let Ok(msg) = rx.recv_timeout(Duration::from_millis(50)) {
                match msg {
                    SysInfoMsg::Base(Ok(info)) => {
                        assert!(!info.rows.is_empty());
                        assert_eq!(info.disks, DiskStatus::Loading);
                        got_base = true;
                    }
                    SysInfoMsg::Disks(DiskStatus::TimedOut) => {
                        got_timeout = true;
                    }
                    _ => {}
                }
            }
        }
        let _ = release_tx.send(());
        assert!(got_base, "base info must arrive even while disks hang");
        assert!(got_timeout, "hung disk worker must report TimedOut");
    }

    #[test]
    fn remote_cmd_uses_lc_all_c_and_posix_df_p_without_dash_t() {
        let cmd = String::from_utf8_lossy(&remote_cmd(&RemoteOs::Linux)).into_owned();
        assert!(cmd.contains("LC_ALL=C"));
        assert!(cmd.contains("df -P"));
        assert!(!cmd.contains("df -PT"), "must not use non-POSIX df -PT");
    }
}
