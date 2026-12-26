//! The network interfaces of Windows (HDIR-394): `GetAdaptersAddresses`.
//! `Get-NetAdapter` takes seconds and `ipconfig` prints in the display
//! language, so neither is used. Blocks: a worker only.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use windows_sys::Win32::Foundation::{ERROR_BUFFER_OVERFLOW, ERROR_NO_DATA, ERROR_SUCCESS};
use windows_sys::Win32::NetworkManagement::IpHelper::{
    FreeMibTable, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_MULTICAST, GetAdaptersAddresses,
    GetBestRoute2, GetIfTable2, IF_TYPE_ETHERNET_CSMACD, IF_TYPE_IEEE80211, IF_TYPE_PPP,
    IF_TYPE_PROP_VIRTUAL, IF_TYPE_SOFTWARE_LOOPBACK, IF_TYPE_TUNNEL, IP_ADAPTER_ADDRESSES_LH,
    MIB_IF_ROW2, MIB_IF_TABLE2, MIB_IPFORWARD_ROW2,
};
use windows_sys::Win32::NetworkManagement::Ndis::IfOperStatusUp;
use windows_sys::Win32::Networking::WinSock::{
    AF_INET, AF_INET6, AF_UNSPEC, SOCKADDR_IN, SOCKADDR_IN6, SOCKADDR_INET, SOCKET_ADDRESS,
};

use crate::monitor::Counters;
use crate::netinfo::{Adapter, Addr, Iface, Info, Kind, WayOut, assemble, mac_text};

/// How often the buffer is made bigger when the adapters grew meanwhile.
const TRIES: usize = 5;
/// More entries than any list of a real computer has: a walk ends here.
const MOST: usize = 4096;
/// The longest name read from a pointer.
const NAME_MOST: usize = 512;

/// Addresses of documentation: the way to them is the way outside. Windows
/// only looks into its own routes, nothing is sent there.
const OUTSIDE4: Ipv4Addr = Ipv4Addr::new(203, 0, 113, 1);
const OUTSIDE6: Ipv6Addr = Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 1);

/// The adapter and the router Windows takes to `to`; `None` when there is no
/// way. Asking for it counts the metrics and what a VPN lays over the default
/// route, which the adapters do not tell.
fn way_out(to: IpAddr) -> Option<WayOut> {
    let mut dest = SOCKADDR_INET::default();
    match to {
        IpAddr::V4(a) => {
            dest.Ipv4.sin_family = AF_INET;
            dest.Ipv4.sin_addr.S_un.S_addr = u32::from_ne_bytes(a.octets());
        }
        IpAddr::V6(a) => {
            dest.Ipv6.sin6_family = AF_INET6;
            dest.Ipv6.sin6_addr.u.Byte = a.octets();
        }
    }
    let mut route = MIB_IPFORWARD_ROW2::default();
    let mut source = SOCKADDR_INET::default();
    // SAFETY: `dest` is a whole address of its family, `route` and `source`
    // are valid places for the answers, and the call allows null for the
    // interface and the source address.
    let code = unsafe {
        GetBestRoute2(
            std::ptr::null(),
            0,
            std::ptr::null(),
            &dest,
            0,
            &mut route,
            &mut source,
        )
    };
    if code != ERROR_SUCCESS {
        return None;
    }
    let hop = SOCKET_ADDRESS {
        lpSockaddr: (&raw mut route.NextHop).cast(),
        iSockaddrLength: size_of::<SOCKADDR_INET>() as i32,
    };
    // SAFETY: `hop` points at `route.NextHop`, which is as long as it says.
    let addr = unsafe { sockaddr(&hop) }.filter(|a| !a.ip.is_unspecified());
    Some((route.InterfaceIndex, addr))
}

pub fn collect() -> Result<Info, String> {
    let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST;
    let mut size: u32 = 16 * 1024;
    for _ in 0..TRIES {
        // u64 for the alignment the structures need
        let mut buf = vec![0u64; (size as usize).div_ceil(8)];
        let head = buf.as_mut_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
        // SAFETY: `head` points at `buf`, aligned to 8 and at least `size`
        // bytes long; `size` is a valid place for the needed length; the
        // reserved pointer is null as the call requires.
        let code = unsafe {
            GetAdaptersAddresses(
                u32::from(AF_UNSPEC),
                flags,
                std::ptr::null(),
                head,
                &mut size,
            )
        };
        match code {
            ERROR_SUCCESS => {
                // SAFETY: the call succeeded, so `head` is the first entry
                // of a list whose pointers lead into `buf`, which lives
                // until after the walk.
                let all = unsafe { adapters(head) };
                let mut info = assemble(all, way_out(OUTSIDE4.into()), way_out(OUTSIDE6.into()));
                totals(&mut info);
                return Ok(info);
            }
            ERROR_NO_DATA => return Ok(Info::default()),
            ERROR_BUFFER_OVERFLOW => size = size.saturating_add(4 * 1024),
            other => {
                return Err(std::io::Error::from_raw_os_error(other as i32).to_string());
            }
        }
    }
    Err(crate::i18n::t(
        "네트워크 어댑터 목록이 계속 바뀜",
        "The list of network adapters keeps changing",
    )
    .to_string())
}

/// # Safety
/// `p` is null or the head of a list filled by `GetAdaptersAddresses`, whose
/// buffer is alive.
unsafe fn adapters(mut p: *const IP_ADAPTER_ADDRESSES_LH) -> Vec<Adapter> {
    let mut out = Vec::new();
    while !p.is_null() && out.len() < MOST {
        // SAFETY: not null, and an entry of the list (the caller's promise).
        let a = unsafe { &*p };
        // SAFETY: the name is null or ends with a zero inside the buffer.
        let name = unsafe { wide(a.FriendlyName) };
        let kind = match a.IfType {
            IF_TYPE_ETHERNET_CSMACD => Kind::Ethernet,
            IF_TYPE_IEEE80211 => Kind::Wifi,
            IF_TYPE_SOFTWARE_LOOPBACK => Kind::Loopback,
            IF_TYPE_TUNNEL | IF_TYPE_PPP => Kind::Tunnel,
            IF_TYPE_PROP_VIRTUAL => Kind::Virtual,
            _ => Kind::Other,
        };
        let mac_len = (a.PhysicalAddressLength as usize).min(a.PhysicalAddress.len());
        let mut iface = Iface {
            name,
            kind,
            up: a.OperStatus == IfOperStatusUp,
            mtu: (a.Mtu != u32::MAX).then_some(a.Mtu),
            mac: mac_text(&a.PhysicalAddress[..mac_len]),
            ..Iface::default()
        };
        let mut u = a.FirstUnicastAddress;
        let mut n = 0;
        while !u.is_null() && n < MOST {
            // SAFETY: not null, an entry of this adapter's list in the buffer.
            let e = unsafe { &*u };
            // SAFETY: the socket address points into the same buffer.
            if let Some(mut addr) = unsafe { sockaddr(&e.Address) } {
                let most = if addr.ip.is_ipv4() { 32 } else { 128 };
                addr.prefix = Some(e.OnLinkPrefixLength).filter(|&p| p <= most);
                if addr.ip.is_ipv4() {
                    iface.v4.push(addr);
                } else {
                    iface.v6.push(addr);
                }
            }
            u = e.Next;
            n += 1;
        }
        let mut dns = Vec::new();
        let mut d = a.FirstDnsServerAddress;
        while !d.is_null() && dns.len() < MOST {
            // SAFETY: not null, an entry of this adapter's list in the buffer.
            let e = unsafe { &*d };
            // SAFETY: the socket address points into the same buffer.
            dns.extend(unsafe { sockaddr(&e.Address) });
            d = e.Next;
        }
        out.push(Adapter {
            iface,
            // SAFETY: both members of the union are plain numbers.
            index4: unsafe { a.Anonymous1.Anonymous.IfIndex },
            index6: a.Ipv6IfIndex,
            dns,
        });
        p = a.Next;
    }
    out
}

/// # Safety
/// `p` is null or points at UTF-16 that ends with a zero.
unsafe fn wide(p: *const u16) -> String {
    if p.is_null() {
        return String::new();
    }
    let mut len = 0;
    // SAFETY: every unit before the zero is part of the string, and the
    // reading stops at the zero.
    while len < NAME_MOST && unsafe { *p.add(len) } != 0 {
        len += 1;
    }
    // SAFETY: the `len` units counted above are readable and not zero.
    String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(p, len) })
}

/// # Safety
/// `a.lpSockaddr` is null or points at `a.iSockaddrLength` readable bytes.
unsafe fn sockaddr(a: &SOCKET_ADDRESS) -> Option<Addr> {
    let p = a.lpSockaddr;
    let len = usize::try_from(a.iSockaddrLength).ok()?;
    if p.is_null() || len < size_of::<u16>() {
        return None;
    }
    // SAFETY: at least the two bytes of the family are readable.
    let family = unsafe { p.cast::<u16>().read_unaligned() };
    if family == AF_INET && len >= size_of::<SOCKADDR_IN>() {
        // SAFETY: long enough for the whole IPv4 structure.
        let s = unsafe { p.cast::<SOCKADDR_IN>().read_unaligned() };
        // SAFETY: every view of the union is plain bytes of one size.
        let bytes = unsafe { s.sin_addr.S_un.S_addr }.to_ne_bytes();
        Some(Addr::new(IpAddr::V4(Ipv4Addr::from(bytes))))
    } else if family == AF_INET6 && len >= size_of::<SOCKADDR_IN6>() {
        // SAFETY: long enough for the whole IPv6 structure.
        let s = unsafe { p.cast::<SOCKADDR_IN6>().read_unaligned() };
        // SAFETY: every view of the union is plain bytes of one size.
        let bytes = unsafe { s.sin6_addr.u.Byte };
        let mut addr = Addr::new(IpAddr::V6(Ipv6Addr::from(bytes)));
        // SAFETY: both members of the union are a u32.
        let scope = unsafe { s.Anonymous.sin6_scope_id };
        if addr.link_local() && scope != 0 {
            addr.zone = Some(scope.to_string());
        }
        Some(addr)
    } else {
        None
    }
}

/// The bytes received and sent of every interface by its name, also of those
/// that sysinfo leaves out for having no hardware address (a VPN's). None when
/// Windows does not tell.
pub fn counters() -> Counters {
    let mut table: *mut MIB_IF_TABLE2 = std::ptr::null_mut();
    // SAFETY: `table` is a valid place for the pointer the call gives.
    if unsafe { GetIfTable2(&mut table) } != ERROR_SUCCESS || table.is_null() {
        return Counters::new();
    }
    // SAFETY: the call succeeded: `table` points at a count and as many rows,
    // which stay until `FreeMibTable`. The rows are reached from the pointer
    // to the whole table, as the type names only the first.
    let rows = unsafe {
        let first = (&raw const (*table).Table).cast::<MIB_IF_ROW2>();
        std::slice::from_raw_parts(first, (*table).NumEntries as usize)
    };
    let mut out = Counters::new();
    for row in rows {
        let end = row.Alias.iter().position(|&c| c == 0);
        let name = String::from_utf16_lossy(&row.Alias[..end.unwrap_or(row.Alias.len())]);
        if !name.is_empty() {
            out.insert(name, (row.InOctets, row.OutOctets));
        }
    }
    // SAFETY: the table came from `GetIfTable2`, and `rows` is not used below.
    unsafe { FreeMibTable(table.cast()) };
    out
}

fn totals(info: &mut Info) {
    let all = counters();
    for i in &mut info.ifaces {
        if let Some(&(rx, tx)) = all.get(&i.name) {
            (i.rx_total, i.tx_total) = (Some(rx), Some(tx));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::monitor::Sampler;

    /// The call run for real: the loopback is there with its addresses, and
    /// the names are those the monitor's samples have, by which the rates and
    /// the totals are joined.
    #[test]
    fn this_computers_adapters_are_read_and_join_the_samples_by_name() {
        let info = collect().unwrap();
        let lo = info
            .ifaces
            .iter()
            .find(|i| i.kind == Kind::Loopback)
            .unwrap_or_else(|| panic!("no loopback: {info:?}"));
        assert!(lo.up);
        assert!(
            lo.v4
                .iter()
                .any(|a| a.ip == IpAddr::V4(Ipv4Addr::LOCALHOST) && a.prefix == Some(8)),
            "{lo:?}"
        );
        assert!(info.ifaces.iter().all(|i| !i.name.is_empty()), "{info:?}");
        // (a computer that is offline has none)
        let ways = [OUTSIDE4.into(), OUTSIDE6.into()].map(way_out);
        assert_eq!(
            info.gateways.len(),
            ways.iter().flatten().count(),
            "{info:?}"
        );
        for g in &info.gateways {
            let by = info.ifaces.iter().find(|i| i.name == g.iface);
            assert!(by.is_some_and(|i| i.up), "{info:?}");
        }
        let sample = crate::monitor::SysinfoSampler::new().unwrap().sample(false);
        let sampled: Vec<_> = sample.nets.iter().chain(&sample.nets_apart).collect();
        let sampled: Vec<_> = sampled.iter().map(|n| &n.name).collect();
        let joined = |i: &Iface| sampled.contains(&&i.name);
        let with_addr = |i: &&Iface| i.up && !i.v4.is_empty();
        let missing: Vec<_> = info
            .ifaces
            .iter()
            .filter(with_addr)
            .filter(|i| !(joined(i) && i.rx_total.is_some()))
            .map(|i| &i.name)
            .collect();
        assert!(missing.is_empty(), "{missing:?} not in {sampled:?}");
    }
}
