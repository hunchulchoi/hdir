//! The network and system tabs of a Windows server's monitor (HDIR-548),
//! beside [`crate::monitor_windows`]: one PowerShell for each look, which only
//! reads. It ends with its answer, with its stdin (the tab was left, the
//! window closed, hdir is gone) or after [`LIFE`].

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use crate::i18n::t;
use crate::monitor_remote::sections;
use crate::netinfo::{Adapter, Collected, Iface, Info, WayOut, addr_of, assemble, mac_of};
use crate::session::RemoteSession;
use crate::sysinfo_tab::{
    DiskEntry, DiskStatus, MachineClock, Section, SysInfo, SysInfoMsg, SysInfoRow, clean_mount,
    clean_value, format_uptime, unknown,
};
use crate::ui::human_size;

const NET: &str = include_str!("net_info_windows.ps1");
const SYS: &str = include_str!("sys_info_windows.ps1");

/// How long a PowerShell lives at most, by itself: longer than its answer is
/// waited for.
#[cfg_attr(not(test), allow(dead_code))]
const LIFE: Duration = Duration::from_secs(40);

/// More adapters than any real computer has, and the longest name of one.
const MOST_ADAPTERS: usize = 1024;
const MOST_NAME: usize = 1024;
const MOST_DISKS: usize = 256;

/// Stops the look that runs. Its drop does too: the window closed.
#[derive(Default)]
pub struct Looks(Arc<Running>);

type Running = Mutex<Arc<AtomicBool>>;

fn lock(running: &Running) -> MutexGuard<'_, Arc<AtomicBool>> {
    running.lock().unwrap_or_else(|e| e.into_inner())
}

impl Looks {
    pub fn stop(&self) {
        lock(&self.0).store(true, Ordering::SeqCst);
    }
}

impl Drop for Looks {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Runs `script` on a worker for each call; `read` makes of its answer what
/// the tab takes. `readers` counts the workers.
fn source<T: Send + 'static>(
    session: &Arc<RemoteSession>,
    looks: &Looks,
    readers: &Arc<()>,
    script: &'static str,
    read: fn(Result<Vec<u8>, String>) -> T,
) -> impl Fn() -> Receiver<T> + Send + 'static {
    let session = Arc::clone(session);
    let (running, readers) = (Arc::clone(&looks.0), Arc::clone(readers));
    move || {
        let (tx, rx) = std::sync::mpsc::channel();
        let closed = Arc::new(AtomicBool::new(false));
        *lock(&running) = Arc::clone(&closed);
        let session = Arc::clone(&session);
        // counted before the thread starts
        let alive = Arc::clone(&readers);
        std::thread::spawn(move || {
            let _alive = alive;
            let out = crate::ports_windows::look(&session, script, &closed);
            let _ = tx.send(read(out.map(|out| out.stdout)));
        });
        rx
    }
}

/// The collection of the network tab.
pub fn net_source(
    session: &Arc<RemoteSession>,
    looks: &Looks,
    readers: &Arc<()>,
) -> crate::netinfo::Source {
    Box::new(source(session, looks, readers, NET, |out| -> Collected {
        parse_net(&out?)
    }))
}

/// The collection of the system tab: the disks come with the rest.
pub fn sys_source(
    session: &Arc<RemoteSession>,
    looks: &Looks,
    readers: &Arc<()>,
) -> crate::sysinfo_tab::Source {
    Box::new(source(session, looks, readers, SYS, |out| {
        SysInfoMsg::Base(out.and_then(|out| parse_sys(&out)))
    }))
}

fn unreadable() -> String {
    t(
        "서버의 PowerShell이 준 답을 읽을 수 없음",
        "Cannot read what the server's PowerShell answered",
    )
    .into()
}

/// Whether the answer has its last line (a name on the server may be the same
/// as that line, somewhere before).
fn whole(text: &str) -> bool {
    let last = text.lines().rev().map(str::trim).find(|l| !l.is_empty());
    last == Some("@@hdir:end")
}

/// The adapters, each followed by what belongs to it, and the addresses this
/// server would go outside with. An answer that was cut is none.
fn parse_net(out: &[u8]) -> Result<Info, String> {
    let text = String::from_utf8_lossy(out);
    let sec = sections(&text);
    let (Some(lines), true) = (sec.get("net"), whole(&text)) else {
        return Err(unreadable());
    };
    let mut all: Vec<Adapter> = Vec::new();
    // the first router of each family, beside its adapter
    let mut routers = Vec::new();
    let mut ways = Vec::new();
    // what follows an adapter that is not taken belongs to none
    let mut taken = false;
    for line in lines {
        let Some((what, rest)) = line.split_once('\t') else {
            continue;
        };
        if what == "a" {
            let f: Vec<&str> = rest.splitn(7, '\t').collect();
            taken = false;
            let [kind, up, mtu, mac, rx, tx, name] = f[..] else {
                continue;
            };
            if name.is_empty() || name.len() > MOST_NAME || all.len() >= MOST_ADAPTERS {
                continue;
            }
            taken = true;
            // the place in the list serves as the index of both families
            let at = all.len() as u32;
            all.push(Adapter {
                iface: Iface {
                    name: name.to_string(),
                    kind: crate::netinfo::windows_kind(kind.parse().unwrap_or(0)),
                    up: up == "1",
                    // (-1: without one)
                    mtu: mtu.parse().ok().filter(|&m| m != u32::MAX),
                    mac: mac_of(mac),
                    rx_total: rx.parse().ok(),
                    tx_total: tx.parse().ok(),
                    ..Iface::default()
                },
                index4: at,
                index6: at,
                dns: Vec::new(),
            });
            routers.push([None, None]);
            continue;
        }
        let Some(addr) = addr_of(rest) else {
            continue;
        };
        if what == "w" {
            ways.push(addr.ip);
        } else if let (true, Some(a), Some(r)) = (taken, all.last_mut(), routers.last_mut()) {
            match what {
                "u" => a.iface.add(addr),
                "g" if !addr.ip.is_unspecified() => {
                    r[usize::from(addr.ip.is_ipv6())].get_or_insert(addr);
                }
                "d" if a.dns.len() < MOST_ADAPTERS => a.dns.push(addr),
                _ => {}
            }
        }
    }
    let way = |v6: bool| -> Option<WayOut> {
        let from = ways.iter().find(|ip| ip.is_ipv6() == v6)?;
        // (one that is off keeps its addresses)
        let at = (all.iter()).position(|a| a.iface.up && a.iface.addrs().any(|u| u.ip == *from))?;
        Some((at as u32, routers[at][usize::from(v6)].clone()))
    };
    let (way4, way6) = (way(false), way(true));
    Ok(assemble(all, way4, way6))
}

/// The newest Windows whose name in the registry is still that of 10.
fn windows_name(product: &str, build: u32) -> String {
    match product.strip_prefix("Windows 10") {
        Some(edition) if build >= 22000 => format!("Windows 11{edition}"),
        _ => product.to_string(),
    }
}

fn parse_sys(out: &[u8]) -> Result<SysInfo, String> {
    let text = String::from_utf8_lossy(out);
    let sec = sections(&text);
    let answers = ["host", "os", "mem"].iter().any(|n| sec.contains_key(n));
    if !whole(&text) || !answers {
        return Err(unreadable());
    }
    let first = |name: &str| -> Option<&str> {
        let line = sec.get(name)?.first()?.trim();
        (!line.is_empty()).then_some(line)
    };
    let fields = |name: &str| -> Vec<&str> {
        first(name).map_or_else(Vec::new, |l| l.split('\t').map(str::trim).collect())
    };
    let num = |f: &[&str], i: usize| -> Option<u64> { f.get(i)?.parse().ok() };
    let of_os = |key: &str| -> Option<&str> {
        (sec.get("os")?.iter())
            .find_map(|l| l.strip_prefix(key)?.strip_prefix('='))
            .map(str::trim)
            .filter(|v| !v.is_empty())
    };
    let known = |v: Option<&str>| v.map_or_else(unknown, str::to_string);

    let build = of_os("CurrentBuild");
    let os = of_os("ProductName").map(|p| {
        let name = windows_name(p, build.and_then(|b| b.parse().ok()).unwrap_or(0));
        // (Server 2016 has no such version; most are not a Server Core)
        let version = of_os("DisplayVersion").map(|v| format!(" {v}"));
        let core = of_os("InstallationType").filter(|i| *i == "Server Core");
        let core = core.map(|c| format!(" ({c})"));
        [name, version.unwrap_or_default(), core.unwrap_or_default()].concat()
    });
    let kernel = build.map(|b| match of_os("UBR") {
        Some(ubr) => format!("Windows NT 10.0.{b}.{ubr}"),
        None => format!("Windows NT 10.0.{b}"),
    });
    let zone = fields("zone");
    let zone = (zone.first().and_then(|m| m.parse::<i32>().ok()))
        .filter(|m| m.unsigned_abs() < 24 * 60)
        .map(|m| {
            let sign = if m < 0 { '-' } else { '+' };
            let (h, min) = (m.abs() / 60, m.abs() % 60);
            let name = zone.get(1).copied().unwrap_or_default();
            format!("{name} {sign}{h:02}{min:02}")
        });
    let cpu = fields("cpu");
    let cores = num(&cpu, 0).filter(|&n| n > 0);
    let clock = num(&cpu, 1).filter(|&n| n > 0);
    let used_of = |used: u64, all: u64| format!("{} / {}", human_size(used), human_size(all));
    let mem = fields("mem");
    let mem = (num(&mem, 0).zip(num(&mem, 1)))
        .filter(|(all, _)| *all > 0)
        .map(|(all, free)| used_of(all.saturating_sub(free), all));
    // pages used, pages in all, bytes in a page; no pages: no page file. No
    // numbers: the counters could not be read
    let swap = fields("swap");
    let swap = match (num(&swap, 0), num(&swap, 1), num(&swap, 2)) {
        (Some(used), Some(all), Some(page)) if all > 0 => {
            let all = all.saturating_mul(page);
            used_of(used.saturating_mul(page).min(all), all)
        }
        (_, Some(0), _) => t("없음", "none").to_string(),
        _ => unknown(),
    };

    use Section::{Cpu, HostOs, Memory, Runtime};
    let or_unknown = |v: Option<String>| v.unwrap_or_else(unknown);
    let model = cpu.get(2).copied().filter(|m| !m.is_empty());
    let cores = cores.map(|n| crate::tr!("{n}코어", "{n} cores"));
    let clock = clock.map(|n| format!("{n} MHz"));
    let up = first("up").and_then(|s| s.parse().ok()).map(format_uptime);
    // without one of its own, sshd starts cmd
    let shell = match sec.contains_key("shell") {
        true => Some(first("shell").unwrap_or("cmd.exe")),
        false => None,
    };
    let now = MachineClock::now();
    let time = first("clock").and_then(|s| MachineClock::of_server(s, now));
    let rows = vec![
        SysInfoRow::new(HostOs, "호스트명", "Hostname", known(first("host"))),
        SysInfoRow::new(HostOs, "운영체제", "OS", or_unknown(os)),
        SysInfoRow::new(HostOs, "커널", "Kernel", or_unknown(kernel)),
        SysInfoRow::new(HostOs, "아키텍처", "Architecture", known(first("arch"))),
        SysInfoRow::new(HostOs, "가동 시간", "Uptime", or_unknown(up)),
        MachineClock::row(time, now),
        SysInfoRow::new(HostOs, "시간대", "Timezone", or_unknown(zone)),
        SysInfoRow::new(Cpu, "모델", "Model", known(model)),
        SysInfoRow::new(Cpu, "코어", "Cores", or_unknown(cores)),
        SysInfoRow::new(Cpu, "클럭", "Frequency", or_unknown(clock)),
        SysInfoRow::new(Memory, "메모리", "RAM", or_unknown(mem)),
        SysInfoRow::new(Memory, "스왑", "Swap", swap),
        SysInfoRow::new(Runtime, "사용자", "User", known(first("user"))),
        SysInfoRow::new(Runtime, "셸", "Shell", known(shell)),
        SysInfoRow::new(Runtime, "로캘", "Locale", known(first("locale"))),
    ];
    // the script waits a while for the disks, and leaves them out then
    let disks = match sec.get("disk") {
        Some(lines) => DiskStatus::Ready(
            (lines.iter().take(MOST_DISKS))
                .filter_map(|l| disk_of(l))
                .collect(),
        ),
        None => DiskStatus::TimedOut,
    };
    Ok(SysInfo {
        rows,
        clock: time,
        disks,
        notes: Vec::new(),
    })
}

/// Drive, size, free, file system and label.
fn disk_of(line: &str) -> Option<DiskEntry> {
    let f: Vec<&str> = line.splitn(5, '\t').collect();
    let [mount, total, free, fs, label] = f[..] else {
        return None;
    };
    let (total, free): (u64, u64) = (total.parse().ok()?, free.parse().ok()?);
    (total > 0).then(|| DiskEntry {
        mount: clean_mount(mount),
        source: clean_value(label),
        fs_type: clean_value(fs),
        used: total.saturating_sub(free),
        total,
    })
}

#[cfg(test)]
pub(crate) mod tests;
