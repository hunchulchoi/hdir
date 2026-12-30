//! The network interfaces of a machine (HDIR-394): their state, addresses,
//! default gateway and DNS servers. macOS and Linux (this computer and a
//! server) are asked by one `sh` script whose sections are read by pure
//! parsers; Windows is asked by `netinfo_win`.
//!
//! What a server prints is not trusted: an address is kept only when it
//! parses as an [`IpAddr`], a MAC only as six hex pairs, a count only as a
//! number.

use std::cmp::Ordering;
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{self, Receiver};

use crate::i18n::t;
use crate::monitor_remote::{OUTPUT_CAP, sections};
use crate::session::RemoteSession;

/// What an interface is, as far as the system tells.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Kind {
    Ethernet,
    Wifi,
    Loopback,
    Tunnel,
    Bridge,
    Virtual,
    #[default]
    Other,
}

/// An address, with the prefix length and the zone when they are known.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Addr {
    pub ip: IpAddr,
    pub prefix: Option<u8>,
    pub zone: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Iface {
    pub name: String,
    pub kind: Kind,
    pub up: bool,
    pub mtu: Option<u32>,
    pub mac: Option<String>,
    pub v4: Vec<Addr>,
    pub v6: Vec<Addr>,
    /// Bytes since the interface came up.
    pub rx_total: Option<u64>,
    pub tx_total: Option<u64>,
}

/// A default route: the interface it leaves by and, unless it is a
/// point-to-point one, the router.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Gateway {
    pub addr: Option<Addr>,
    pub iface: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Info {
    pub ifaces: Vec<Iface>,
    /// The IPv4 one first.
    pub gateways: Vec<Gateway>,
    pub dns: Vec<Addr>,
    pub notes: Vec<String>,
    /// Nothing could say the IPv4 addresses (no `ip`, no `ifconfig`).
    pub v4_unknown: bool,
}

impl Addr {
    pub fn new(ip: IpAddr) -> Self {
        Self {
            ip,
            prefix: None,
            zone: None,
        }
    }

    /// The address with its prefix length, as an interface's is shown.
    pub fn cidr(&self) -> String {
        match self.prefix {
            Some(p) => format!("{}/{p}", self.ip),
            None => self.ip.to_string(),
        }
    }

    /// The address with its zone, as a router's or a DNS server's is shown.
    pub fn zoned(&self) -> String {
        match &self.zone {
            Some(z) => format!("{}%{z}", self.ip),
            None => self.ip.to_string(),
        }
    }

    pub fn link_local(&self) -> bool {
        match self.ip {
            IpAddr::V4(a) => a.is_link_local(),
            IpAddr::V6(a) => a.segments()[0] & 0xffc0 == 0xfe80,
        }
    }
}

impl Iface {
    /// The one address of the list: the first IPv4, else the first IPv6
    /// that is not link-local, else a link-local one.
    pub fn main_addr(&self) -> Option<&Addr> {
        self.v4
            .first()
            .or_else(|| self.v6.iter().find(|a| !a.link_local()))
            .or_else(|| self.v6.first())
    }

    pub fn addrs(&self) -> impl Iterator<Item = &Addr> {
        self.v4.iter().chain(&self.v6)
    }

    pub(crate) fn add(&mut self, addr: Addr) {
        let list = if addr.ip.is_ipv4() {
            &mut self.v4
        } else {
            &mut self.v6
        };
        if list.len() < MOST_ADDRS && !list.iter().any(|a| a.ip == addr.ip) {
            list.push(addr);
        }
    }
}

/// `route get` only looks into this machine's own table: it says the way to an
/// address outside (one of documentation), so a VPN that covers the default
/// route with two halves is seen. Nothing is sent there.
const SCRIPT_BODY: &str = "\
echo '@@hdir:os'; uname -s 2>/dev/null; \
if [ -d /sys/class/net ]; then echo '@@hdir:sys'; \
for d in /sys/class/net/*; do [ -d \"$d\" ] || continue; \
ty=; fl=; st=; mt=; mc=; \
read -r ty 2>/dev/null <\"$d/type\"; read -r fl 2>/dev/null <\"$d/flags\"; \
read -r st 2>/dev/null <\"$d/operstate\"; read -r mt 2>/dev/null <\"$d/mtu\"; \
read -r mc 2>/dev/null <\"$d/address\"; \
w=0; b=0; t=0; h=0; \
if [ -d \"$d/wireless\" ] || [ -e \"$d/phy80211\" ]; then w=1; fi; \
[ -d \"$d/bridge\" ] && b=1; [ -e \"$d/tun_flags\" ] && t=1; [ -e \"$d/device\" ] && h=1; \
printf '%s\\n' \"${d##*/} ${ty:--} ${fl:--} ${st:--} ${mt:--} ${mc:--} $w $b $t $h\"; done; \
if command -v ip >/dev/null 2>&1; then echo '@@hdir:ipo'; ip -o addr 2>/dev/null; \
elif command -v ifconfig >/dev/null 2>&1; then echo '@@hdir:ifconfig'; ifconfig -a 2>/dev/null; fi; \
echo '@@hdir:inet6'; cat /proc/net/if_inet6 2>/dev/null; \
echo '@@hdir:route'; cat /proc/net/route 2>/dev/null; \
echo '@@hdir:route6'; cat /proc/net/ipv6_route 2>/dev/null; \
echo '@@hdir:resolv'; cat /etc/resolv.conf 2>/dev/null; \
echo '@@hdir:resolved'; cat /run/systemd/resolve/resolv.conf 2>/dev/null; \
echo '@@hdir:netdev'; cat /proc/net/dev 2>/dev/null; \
else echo '@@hdir:ifconfig'; ifconfig -a 2>/dev/null; \
if command -v networksetup >/dev/null 2>&1; then echo '@@hdir:ports'; networksetup -listallhardwareports 2>/dev/null; fi; \
echo '@@hdir:gw4'; route -n get 203.0.113.1 2>/dev/null; \
echo '@@hdir:gw6'; route -n get -inet6 2001:db8::1 2>/dev/null; \
if command -v scutil >/dev/null 2>&1; then echo '@@hdir:scutil'; scutil --dns 2>/dev/null; fi; \
echo '@@hdir:resolv'; cat /etc/resolv.conf 2>/dev/null; \
echo '@@hdir:netstat'; netstat -ibn 2>/dev/null; fi; ";

/// What is kept of a server that answers without end: more than any real
/// machine has, few enough to sort and draw at once.
const MOST_IFACES: usize = 1024;
const MOST_ADDRS: usize = 256;
const MOST_DNS: usize = 64;
/// Longer than an interface's name can be (16 bytes on Linux and BSD).
const MOST_NAME: usize = 64;

/// The script that prints every section. It holds no value of the caller.
pub fn script() -> String {
    format!(
        "{}{{ {SCRIPT_BODY}}} | head -c {OUTPUT_CAP}; true",
        crate::monitor_remote::SCRIPT_HEAD
    )
}

/// The script run on this computer.
pub fn local_argv() -> Vec<String> {
    vec!["sh".into(), "-c".into(), script()]
}

/// The script run on a server.
pub fn remote_cmd() -> Vec<u8> {
    let mut cmd = b"sh -c ".to_vec();
    cmd.extend(crate::remote::sh_quote(script().as_bytes()));
    cmd
}

pub(crate) fn mac_of(s: &str) -> Option<String> {
    let parts: Vec<&str> = s.split([':', '-']).collect();
    if parts.len() != 6 {
        return None;
    }
    let mut bytes = [0u8; 6];
    for (b, p) in bytes.iter_mut().zip(parts) {
        if p.is_empty() || p.len() > 2 || !p.bytes().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        *b = u8::from_str_radix(p, 16).ok()?;
    }
    mac_text(&bytes)
}

/// Six bytes as a MAC; all zeros is none.
pub fn mac_text(bytes: &[u8]) -> Option<String> {
    if bytes.len() != 6 || bytes.iter().all(|&b| b == 0) {
        return None;
    }
    Some(
        bytes
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<Vec<_>>()
            .join(":"),
    )
}

/// `a`, `a/24`, `a%en0`, `a%en0/64`.
pub(crate) fn addr_of(s: &str) -> Option<Addr> {
    let (s, prefix) = match s.split_once('/') {
        Some((a, p)) => (a, p.parse::<u8>().ok()),
        None => (s, None),
    };
    let (s, zone) = match s.split_once('%') {
        Some((a, z)) => (a, Some(z)),
        None => (s, None),
    };
    let ip: IpAddr = s.parse().ok()?;
    Some(Addr {
        ip,
        prefix: prefix.filter(|&p| p <= if ip.is_ipv4() { 32 } else { 128 }),
        zone: zone.and_then(zone_of),
    })
}

/// A zone is drawn and copied as it is: only a plain interface name or
/// number is one.
fn zone_of(z: &str) -> Option<String> {
    let plain = !z.is_empty()
        && z.len() <= 32
        && z.chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_.:".contains(c));
    plain.then(|| z.to_string())
}

/// The prefix length of `255.255.255.0` or `0xffffff00`.
fn mask_len(s: &str) -> Option<u8> {
    let bits = match s.strip_prefix("0x") {
        Some(hex) => u32::from_str_radix(hex, 16).ok()?,
        None => u32::from(s.parse::<Ipv4Addr>().ok()?),
    };
    Some(bits.count_ones() as u8)
}

/// The interface called `name`, made when there is none yet; `None` when
/// there are too many already or the name is none.
fn entry<'a>(list: &'a mut Vec<Iface>, name: &str) -> Option<&'a mut Iface> {
    let at = match list.iter().position(|i| i.name == name) {
        Some(at) => at,
        None if list.len() >= MOST_IFACES || name.len() > MOST_NAME => return None,
        None => {
            list.push(Iface {
                name: name.to_string(),
                ..Iface::default()
            });
            list.len() - 1
        }
    };
    list.get_mut(at)
}

/// `/sys/class/net`, one line each: name, type, flags, operstate, MTU, MAC,
/// then whether it is wireless, a bridge, a tun device and a real device.
fn parse_sys(lines: &[&str]) -> Vec<Iface> {
    lines
        .iter()
        .filter_map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            let [name, ty, flags, state, mtu, mac, wl, br, tun, dev] = f[..] else {
                return None;
            };
            if name.len() > MOST_NAME {
                return None;
            }
            let ty: u32 = ty.parse().unwrap_or(0);
            let flags = flags
                .strip_prefix("0x")
                .and_then(|h| u32::from_str_radix(h, 16).ok())
                .unwrap_or(0);
            let kind = if ty == 772 {
                Kind::Loopback
            } else if wl == "1" {
                Kind::Wifi
            } else if br == "1" {
                Kind::Bridge
            } else if tun == "1" || matches!(ty, 768 | 769 | 776 | 778 | 823 | 65534) {
                Kind::Tunnel
            } else if ty == 1 && dev == "1" {
                Kind::Ethernet
            } else if ty == 1 {
                Kind::Virtual
            } else {
                Kind::Other
            };
            Some(Iface {
                name: name.to_string(),
                kind,
                up: state == "up" || (state == "unknown" && flags & 1 != 0),
                mtu: mtu.parse().ok(),
                mac: mac_of(mac),
                ..Iface::default()
            })
        })
        .collect()
}

/// `ip -o addr`.
fn parse_ipo(lines: &[&str], list: &mut Vec<Iface>) {
    for l in lines {
        let f: Vec<&str> = l.split_whitespace().collect();
        if f.len() < 4 || !matches!(f[2], "inet" | "inet6") {
            continue;
        }
        let name = f[1].split('@').next().unwrap_or("").trim_end_matches(':');
        let Some(mut addr) = addr_of(f[3]) else {
            continue;
        };
        // a point-to-point address has its length on the peer
        if f.get(4) == Some(&"peer") {
            addr.prefix = f.get(5).and_then(|p| addr_of(p)).and_then(|p| p.prefix);
        }
        if !name.is_empty()
            && let Some(i) = entry(list, name)
        {
            i.add(addr);
        }
    }
}

struct IfconfigPart {
    name: String,
    up: bool,
    loopback: bool,
    inactive: bool,
    mtu: Option<u32>,
    mac: Option<String>,
    addrs: Vec<Addr>,
}

/// `ifconfig -a` of macOS and BSD, of net-tools and of busybox.
fn parse_ifconfig(lines: &[&str]) -> Vec<IfconfigPart> {
    let mut out: Vec<IfconfigPart> = Vec::new();
    let mut open = false;
    for line in lines {
        let f: Vec<&str> = line.split_whitespace().collect();
        if f.is_empty() {
            continue;
        }
        if !line.starts_with([' ', '\t']) {
            open = line.contains("flags=") || line.contains("Link encap");
            // `eth0:1` is another address of eth0
            let name = f[0].split(':').next().unwrap_or("");
            open &= !name.is_empty();
            if !open {
                continue;
            }
            out.push(IfconfigPart {
                name: name.to_string(),
                up: false,
                loopback: false,
                inactive: false,
                mtu: None,
                mac: None,
                addrs: Vec::new(),
            });
        }
        let Some(part) = out.last_mut().filter(|_| open) else {
            continue;
        };
        let after = |key: &str| {
            f.iter()
                .position(|&w| w == key)
                .and_then(|i| f.get(i + 1))
                .copied()
        };
        let labelled = |label: &str| f.iter().find_map(|w| w.strip_prefix(label));
        // the flags: `<UP,LOOPBACK>`, or busybox's own line of words
        let flags: Vec<&str> = if let Some((_, rest)) = line.split_once('<') {
            if line.starts_with([' ', '\t']) {
                Vec::new()
            } else {
                rest.split('>').next().unwrap_or("").split(',').collect()
            }
        } else if labelled("MTU:").is_some() {
            f.clone()
        } else {
            Vec::new()
        };
        part.up |= flags.contains(&"UP");
        part.loopback |= flags.contains(&"LOOPBACK");
        if let Some(m) = after("mtu").or_else(|| labelled("MTU:")) {
            part.mtu = m.parse().ok().or(part.mtu);
        }
        if let Some(m) = after("ether").or_else(|| after("HWaddr")) {
            part.mac = mac_of(m).or(part.mac.take());
        }
        match f[0] {
            "status:" => {
                part.inactive = matches!(&f[1..], ["inactive"] | ["no", "carrier"]);
            }
            "inet" | "inet6" => {
                let Some(mut at) = f.get(1).copied() else {
                    continue;
                };
                at = at.strip_prefix("addr:").unwrap_or(at);
                if at.is_empty() {
                    at = f.get(2).copied().unwrap_or("");
                }
                let Some(mut addr) = addr_of(at) else {
                    continue;
                };
                if addr.prefix.is_none() {
                    addr.prefix = if addr.ip.is_ipv4() {
                        after("netmask")
                            .or_else(|| labelled("Mask:"))
                            .and_then(mask_len)
                    } else {
                        after("prefixlen")
                            .and_then(|p| p.parse().ok())
                            .filter(|&p| p <= 128)
                    };
                }
                part.addrs.push(addr);
            }
            _ => {}
        }
    }
    out
}

/// The device of each hardware port of `networksetup`.
fn parse_hardware_ports<'a>(lines: &[&'a str]) -> HashMap<&'a str, &'a str> {
    let mut map = HashMap::new();
    let mut port = None;
    for line in lines {
        if let Some(p) = line.strip_prefix("Hardware Port:") {
            port = Some(p.trim());
        } else if let (Some(d), Some(p)) = (line.strip_prefix("Device:"), port.take()) {
            map.insert(d.trim(), p);
        }
    }
    map
}

fn bsd_kind(name: &str, loopback: bool, port: Option<&str>, mac: bool) -> Kind {
    let stem = name.trim_end_matches(|c: char| c.is_ascii_digit());
    let says = |w: &str| port.is_some_and(|p| p.contains(w));
    if loopback || stem == "lo" {
        Kind::Loopback
    } else if says("Wi-Fi") || says("AirPort") {
        Kind::Wifi
    } else if says("Bridge") || stem == "bridge" {
        Kind::Bridge
    } else if matches!(
        stem,
        "utun" | "tun" | "tap" | "gif" | "stf" | "ipsec" | "ppp" | "wg"
    ) {
        Kind::Tunnel
    } else if matches!(
        stem,
        "awdl"
            | "llw"
            | "anpi"
            | "ap"
            | "p2p"
            | "nan"
            | "vmnet"
            | "vmenet"
            | "veth"
            | "vlan"
            | "feth"
            | "vboxnet"
    ) {
        Kind::Virtual
    } else if port.is_some() || mac {
        Kind::Ethernet
    } else {
        Kind::Other
    }
}

/// Linux `/proc/net/if_inet6`.
fn parse_if_inet6(lines: &[&str], list: &mut Vec<Iface>) {
    for l in lines {
        let f: Vec<&str> = l.split_whitespace().collect();
        let [hex, _, prefix, _, _, name] = f[..] else {
            continue;
        };
        let Some(ip) = v6_of_hex(hex) else { continue };
        if let Some(i) = entry(list, name) {
            i.add(Addr {
                ip: ip.into(),
                prefix: u8::from_str_radix(prefix, 16).ok().filter(|&p| p <= 128),
                zone: None,
            });
        }
    }
}

fn v6_of_hex(hex: &str) -> Option<Ipv6Addr> {
    if hex.len() != 32 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u128::from_str_radix(hex, 16).ok().map(Ipv6Addr::from)
}

/// The default route of `/proc/net/route`: up, of the lowest metric; the two
/// halves a VPN lays over it (`0.0.0.0/1` with `128.0.0.0/1`) go before. The
/// addresses are the bytes of the network read as a little-endian number.
fn route4(lines: &[&str]) -> Option<Gateway> {
    let up = |flags: &str| u32::from_str_radix(flags, 16).is_ok_and(|f| f & 1 != 0);
    // the interfaces with the upper half
    let upper: Vec<&str> = lines
        .iter()
        .filter_map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            (f.len() >= 8 && f[1] == "00000080" && f[7] == "00000080" && up(f[3])).then(|| f[0])
        })
        .collect();
    lines
        .iter()
        .filter_map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            if f.len() < 8 || f[1] != "00000000" {
                return None;
            }
            let whole = match f[7] {
                "00000000" => true,
                "00000080" if upper.contains(&f[0]) => false,
                _ => return None,
            };
            if !up(f[3]) {
                return None;
            }
            let metric: u64 = f[6].parse().ok()?;
            let via = Ipv4Addr::from(u32::from_str_radix(f[2], 16).ok()?.to_le_bytes());
            let addr = (!via.is_unspecified()).then(|| Addr::new(via.into()));
            Some((
                (whole, metric),
                Gateway {
                    addr,
                    iface: f[0].to_string(),
                },
            ))
        })
        .min_by_key(|(k, _)| *k)
        .map(|(_, g)| g)
}

/// The default route of `/proc/net/ipv6_route`, without the reject route
/// that `lo` has. As in [`route4`] a VPN's go before: `::/1` (with `8000::/1`)
/// or `2000::/3`, all global addresses.
fn route6(lines: &[&str]) -> Option<Gateway> {
    let up =
        |flags: &str| u32::from_str_radix(flags, 16).is_ok_and(|f| f & 1 != 0 && f & 0x200 == 0);
    // the interfaces with the upper half
    let upper: Vec<&str> = lines
        .iter()
        .filter_map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            let [dest, "01", _, _, _, _, _, _, flags, iface] = f[..] else {
                return None;
            };
            (v6_of_hex(dest)?.segments() == [0x8000, 0, 0, 0, 0, 0, 0, 0] && up(flags))
                .then_some(iface)
        })
        .collect();
    lines
        .iter()
        .filter_map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            let [dest, plen, _, _, via, metric, _, _, flags, iface] = f[..] else {
                return None;
            };
            let whole = match (v6_of_hex(dest)?.segments(), plen) {
                ([0, 0, 0, 0, 0, 0, 0, 0], "00") => true,
                ([0, 0, 0, 0, 0, 0, 0, 0], "01") if upper.contains(&iface) => false,
                ([0x2000, 0, 0, 0, 0, 0, 0, 0], "03") => false,
                _ => return None,
            };
            if iface == "lo" {
                return None;
            }
            let metric = u32::from_str_radix(metric, 16).ok()?;
            if !up(flags) || metric == u32::MAX {
                return None;
            }
            let via = v6_of_hex(via)?;
            let addr = (!via.is_unspecified()).then(|| {
                let mut a = Addr::new(via.into());
                if a.link_local() {
                    a.zone = zone_of(iface);
                }
                a
            });
            Some((
                (whole, metric),
                Gateway {
                    addr,
                    iface: iface.to_string(),
                },
            ))
        })
        .min_by_key(|(k, _)| *k)
        .map(|(_, g)| g)
}

/// `route -n get default`.
fn route_get(lines: &[&str]) -> Option<Gateway> {
    let get = |key: &str| {
        lines
            .iter()
            .find_map(|l| l.trim().strip_prefix(key))
            .map(str::trim)
            .filter(|v| !v.is_empty())
    };
    Some(Gateway {
        iface: get("interface:")?.to_string(),
        addr: get("gateway:").and_then(addr_of),
    })
}

fn push_dns(list: &mut Vec<Addr>, addr: Addr) {
    if list.len() < MOST_DNS && !list.contains(&addr) {
        list.push(addr);
    }
}

fn parse_resolv(lines: &[&str]) -> Vec<Addr> {
    let mut out = Vec::new();
    for l in lines {
        let mut f = l.split_whitespace();
        if f.next() == Some("nameserver")
            && let Some(a) = f.next().and_then(addr_of)
        {
            push_dns(&mut out, a);
        }
    }
    out
}

/// The first part of `scutil --dns`, without the resolvers of one domain.
fn parse_scutil(lines: &[&str]) -> Vec<Addr> {
    let mut out = Vec::new();
    let mut block: Vec<Addr> = Vec::new();
    let mut of_domain = false;
    let mut end = |block: &mut Vec<Addr>, of_domain: &mut bool| {
        for a in block.drain(..) {
            if !*of_domain {
                push_dns(&mut out, a);
            }
        }
        *of_domain = false;
    };
    for l in lines {
        if l.contains("(for scoped queries)") {
            break;
        }
        if l.starts_with("resolver #") {
            end(&mut block, &mut of_domain);
            continue;
        }
        let Some((key, value)) = l.trim().split_once(" : ") else {
            continue;
        };
        let key = key.trim();
        if key == "domain" {
            of_domain = true;
        } else if key.starts_with("nameserver[")
            && let Some(a) = addr_of(value.trim())
        {
            block.push(a);
        }
    }
    end(&mut block, &mut of_domain);
    out
}

fn unknown_v4_note() -> String {
    t(
        "IPv4를 알 수 없음 (ip, ifconfig 없음)",
        "IPv4 is not known (no ip, no ifconfig)",
    )
    .to_string()
}

pub fn parse(out: &[u8]) -> Result<Info, String> {
    let cut = out.len() >= OUTPUT_CAP;
    // the last line of a cut output may be half of one
    let whole = if cut {
        &out[..out.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1)]
    } else {
        out
    };
    let text = String::from_utf8_lossy(whole);
    let sec = sections(&text);
    if sec.is_empty() {
        return Err(crate::session::first_line(
            out,
            t("빈 응답", "Nothing was answered"),
        ));
    }
    let get = |n: &str| sec.get(n).map(Vec::as_slice).unwrap_or(&[]);
    let linux = sec.contains_key("sys") || get("os").first() == Some(&"Linux");
    let mut info = Info::default();
    if linux {
        info.ifaces = parse_sys(get("sys"));
        info.ifaces.truncate(MOST_IFACES);
        parse_ipo(get("ipo"), &mut info.ifaces);
        for part in parse_ifconfig(get("ifconfig")) {
            if let Some(iface) = entry(&mut info.ifaces, &part.name) {
                part.addrs.into_iter().for_each(|a| iface.add(a));
            }
        }
        parse_if_inet6(get("inet6"), &mut info.ifaces);
        info.gateways = route4(get("route"))
            .into_iter()
            .chain(route6(get("route6")))
            .collect();
        info.dns = parse_resolv(get("resolv"));
        // systemd's local stub says nothing: the servers behind it
        let stub = IpAddr::from(Ipv4Addr::new(127, 0, 0, 53));
        let real = parse_resolv(get("resolved"));
        if !info.dns.is_empty() && info.dns.iter().all(|a| a.ip == stub) && !real.is_empty() {
            info.dns = real;
        }
        for c in crate::monitor_remote::parse_proc_net(get("netdev")) {
            if let Some(i) = info.ifaces.iter_mut().find(|i| i.name == c.name) {
                (i.rx_total, i.tx_total) = (Some(c.rx), Some(c.tx));
            }
        }
        info.v4_unknown = !sec.contains_key("ipo") && !sec.contains_key("ifconfig");
        if info.v4_unknown {
            info.notes.push(unknown_v4_note());
        }
    } else {
        let ports = parse_hardware_ports(get("ports"));
        for part in parse_ifconfig(get("ifconfig")) {
            let kind = bsd_kind(
                &part.name,
                part.loopback,
                ports.get(part.name.as_str()).copied(),
                part.mac.is_some(),
            );
            let Some(iface) = entry(&mut info.ifaces, &part.name) else {
                continue;
            };
            iface.kind = kind;
            iface.up |= part.up && !part.inactive;
            iface.mtu = part.mtu.or(iface.mtu);
            iface.mac = part.mac.or(iface.mac.take());
            part.addrs.into_iter().for_each(|a| iface.add(a));
        }
        info.gateways = route_get(get("gw4"))
            .into_iter()
            .chain(route_get(get("gw6")))
            .collect();
        info.dns = parse_scutil(get("scutil"));
        if info.dns.is_empty() {
            info.dns = parse_resolv(get("resolv"));
        }
        for c in crate::monitor_remote::parse_bsd_net(get("netstat")) {
            // an interface that is off has a `*` after its name
            let name = c.name.trim_end_matches('*');
            if let Some(i) = info.ifaces.iter_mut().find(|i| i.name == name) {
                (i.rx_total, i.tx_total) = (Some(c.rx), Some(c.tx));
            }
        }
    }
    if cut {
        info.notes.push(crate::monitor_remote::cut_note());
    }
    order(&mut info);
    Ok(info)
}

/// Names by their parts, digits as numbers (`en9` before `en10`).
fn natural(a: &str, b: &str) -> Ordering {
    fn parts(s: &str) -> impl Iterator<Item = (usize, String)> + '_ {
        let mut rest = s;
        std::iter::from_fn(move || {
            let digit = rest.chars().next()?.is_ascii_digit();
            let end = rest
                .find(|c: char| c.is_ascii_digit() != digit)
                .unwrap_or(rest.len());
            let (head, tail) = rest.split_at(end);
            rest = tail;
            Some(if digit {
                let n = head.trim_start_matches('0');
                (n.len(), n.to_string())
            } else {
                (0, head.to_lowercase())
            })
        })
    }
    parts(a).cmp(parts(b)).then_with(|| a.cmp(b))
}

/// The interfaces in the order the list shows them: those of a default
/// route, those that are up with an address, up without one, off.
pub fn order(info: &mut Info) {
    let gateways = &info.gateways;
    let group = |i: &Iface| {
        if gateways.iter().any(|g| g.iface == i.name) {
            0
        } else if i.up && i.main_addr().is_some() {
            1
        } else if i.up {
            2
        } else {
            3
        }
    };
    info.ifaces.sort_by(|a, b| {
        group(a)
            .cmp(&group(b))
            .then_with(|| natural(&a.name, &b.name))
    });
}

/// Fill the IPv4 addresses the script could not say from `known`
/// (interface name, address, prefix length).
pub fn fill_v4(info: &mut Info, known: &[(String, IpAddr, u8)]) {
    let mut filled = false;
    for (name, ip, prefix) in known.iter().filter(|k| k.1.is_ipv4()) {
        if let Some(i) = info.ifaces.iter_mut().find(|i| &i.name == name) {
            i.add(Addr {
                ip: *ip,
                prefix: Some(*prefix),
                zone: None,
            });
            filled = true;
        }
    }
    if filled {
        info.v4_unknown = false;
        let note = unknown_v4_note();
        info.notes.retain(|n| *n != note);
        order(info);
    }
}

/// One adapter as the Windows call gives it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Adapter {
    pub iface: Iface,
    /// The index the routes name it by, for each family.
    pub index4: u32,
    pub index6: u32,
    pub dns: Vec<Addr>,
}

/// What an adapter of Windows is, by the `IfType` it says.
pub fn windows_kind(if_type: u32) -> Kind {
    match if_type {
        6 => Kind::Ethernet,
        71 => Kind::Wifi,
        24 => Kind::Loopback,
        // a tunnel, PPP
        131 | 23 => Kind::Tunnel,
        53 => Kind::Virtual,
        _ => Kind::Other,
    }
}

/// The index of the adapter a route goes by, and its router.
pub type WayOut = (u32, Option<Addr>);

/// The adapters as one [`Info`]: `way4` and `way6` are the ways to a place
/// outside; the DNS servers are those of the adapters that are up (Windows
/// asks them all), the first way's first.
pub fn assemble(adapters: Vec<Adapter>, way4: Option<WayOut>, way6: Option<WayOut>) -> Info {
    let by = |way: Option<WayOut>, index: fn(&Adapter) -> u32| {
        let (at, addr) = way?;
        let a = adapters.iter().find(|a| index(a) == at)?;
        Some(Gateway {
            addr,
            iface: a.iface.name.clone(),
        })
    };
    let gateways: Vec<Gateway> = by(way4, |a| a.index4)
        .into_iter()
        .chain(by(way6, |a| a.index6))
        .collect();
    let first = gateways.first().map(|g| g.iface.clone());
    let mut up: Vec<&Adapter> = adapters.iter().filter(|a| a.iface.up).collect();
    up.sort_by_key(|a| Some(&a.iface.name) != first.as_ref());
    let mut dns = Vec::new();
    for a in up {
        for d in &a.dns {
            // the site-local ones Windows puts where none is configured
            if !matches!(d.ip, IpAddr::V6(v) if v.segments()[0] & 0xffc0 == 0xfec0) {
                push_dns(&mut dns, d.clone());
            }
        }
    }
    let mut info = Info {
        ifaces: adapters.into_iter().map(|a| a.iface).collect(),
        gateways,
        dns,
        ..Info::default()
    };
    order(&mut info);
    info
}

/// Ask this computer. Blocks: a worker only.
#[cfg(not(windows))]
pub fn collect_local() -> Result<Info, String> {
    use crate::ports::{RunError, Runner, SystemRunner};
    let out = SystemRunner::default()
        .run(&local_argv())
        .map_err(|e| match e {
            RunError::Missing => t("sh가 없음", "There is no sh").to_string(),
            RunError::Failed(why) => why,
        })?;
    let mut info = parse(out.as_bytes())?;
    if info.v4_unknown {
        let known: Vec<(String, IpAddr, u8)> = sysinfo::Networks::new_with_refreshed_list()
            .map(|nets| {
                nets.iter()
                    .flat_map(|(name, d)| {
                        let name = name.to_string_lossy().into_owned();
                        d.ip_networks()
                            .iter()
                            .map(move |n| (name.clone(), n.addr, n.prefix))
                    })
                    .collect()
            })
            .unwrap_or_default();
        fill_v4(&mut info, &known);
    }
    Ok(info)
}

#[cfg(windows)]
pub fn collect_local() -> Result<Info, String> {
    crate::netinfo_win::collect()
}

/// What a collection gives.
pub type Collected = Result<Info, String>;
/// One call starts one collection on a worker.
pub type Source = Box<dyn Fn() -> Receiver<Collected> + Send>;

/// This computer's collection.
pub fn spawn_collect() -> Receiver<Collected> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(collect_local());
    });
    rx
}

/// A server's collection over its ssh session, stopped when `closed` is set;
/// `readers` counts the workers still alive (quitting waits for them).
pub fn remote_source_counted(
    session: Arc<RemoteSession>,
    closed: Arc<AtomicBool>,
    readers: &Arc<()>,
) -> Source {
    let readers = Arc::clone(readers);
    Box::new(move || {
        let (tx, rx) = mpsc::channel();
        let (session, closed) = (Arc::clone(&session), Arc::clone(&closed));
        // counted before the thread starts
        let alive = Arc::clone(&readers);
        std::thread::spawn(move || {
            let _alive = alive;
            let got = crate::monitor_remote::run_bounded(
                &session,
                &remote_cmd(),
                &closed,
                crate::monitor_remote::SAMPLE_TIMEOUT,
            )
            .and_then(|out| {
                if out.code == Some(0) {
                    parse(&out.stdout)
                } else {
                    Err(crate::monitor_remote::failure_text(&out))
                }
            });
            let _ = tx.send(got);
        });
        rx
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // Only documentation addresses and locally administered MACs here.

    const LINUX: &str = "\
@@hdir:os
Linux
@@hdir:sys
bonding
br-0a1b 1 0x1003 up 1500 02:00:00:00:00:05 0 1 0 0
docker0 1 0x1003 down 1500 02:00:00:00:00:04 0 1 0 0
eth0 1 0x1003 up 1500 02:00:00:00:00:01 0 0 0 1
eth10 1 0x1002 down 1500 02:00:00:00:00:10 0 0 0 1
eth2 1 0x1003 up 9000 02:00:00:00:00:02 0 0 0 1
lo 772 0x9 unknown 65536 00:00:00:00:00:00 0 0 0 0
tun0 65534 0x1091 unknown 1420 - 0 0 1 0
veth9a 1 0x1003 up 1500 02:00:00:00:00:09 0 0 0 0
wlan0 1 0x1003 up 1500 02:00:00:00:00:03 1 0 0 1
@@hdir:ipo
1: lo    inet 127.0.0.1/8 scope host lo\\       valid_lft forever preferred_lft forever
1: lo    inet6 ::1/128 scope host \\       valid_lft forever preferred_lft forever
2: eth0    inet 192.0.2.23/24 brd 192.0.2.255 scope global eth0\\       valid_lft forever preferred_lft forever
2: eth0    inet6 fe80::1/64 scope link \\       valid_lft forever preferred_lft forever
2: eth0    inet6 2001:db8::23/64 scope global \\       valid_lft forever preferred_lft forever
7: tun0    inet 198.51.100.7 peer 198.51.100.1/32 scope global tun0\\       valid_lft forever preferred_lft forever
8: veth9a@if7    inet6 fe80::9/64 scope link \\       valid_lft forever preferred_lft forever
9: wlan0    inet garbage/99 scope global wlan0\\       valid_lft forever preferred_lft forever
@@hdir:inet6
fe800000000000000000000000000001 02 40 20 80     eth0
@@hdir:route
Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\t\tMTU\tWindow\tIRTT
wlan0\t00000000\t016433C6\t0003\t0\t0\t600\t00000000\t0\t0\t0
eth0\t00000000\t010200C0\t0003\t0\t0\t100\t00000000\t0\t0\t0
eth2\t00000000\t020200C0\t0002\t0\t0\t0\t00000000\t0\t0\t0
eth0\t000200C0\t00000000\t0001\t0\t0\t100\t00FFFFFF\t0\t0\t0
@@hdir:route6
00000000000000000000000000000000 00 00000000000000000000000000000000 00 fe800000000000000000000000000001 00000400 00000001 00000000 00000003     eth0
00000000000000000000000000000000 00 00000000000000000000000000000000 00 00000000000000000000000000000000 ffffffff 00000001 00000000 00200200       lo
@@hdir:resolv
# a comment
nameserver 127.0.0.53
search example.test
@@hdir:resolved
nameserver 192.0.2.1
nameserver 198.51.100.53
nameserver not-an-address
@@hdir:netdev
Inter-|   Receive                                                |  Transmit
 face |bytes    packets errs drop fifo frame compressed multicast|bytes    packets errs drop fifo colls carrier compressed
    lo:     100       1    0    0    0     0          0         0      100       1    0    0    0     0       0          0
  eth0: 12000000       9    0    0    0     0          0         0  1100000       8    0    0    0     0       0          0
";

    const BSD: &str = "\
@@hdir:os
Darwin
@@hdir:ifconfig
lo0: flags=8049<UP,LOOPBACK,RUNNING,MULTICAST> mtu 16384
\toptions=1203<RXCSUM,TXCSUM>
\tinet 127.0.0.1 netmask 0xff000000
\tinet6 ::1 prefixlen 128 
\tinet6 fe80::1%lo0 prefixlen 64 scopeid 0x1 
en0: flags=8863<UP,BROADCAST,SMART,RUNNING,SIMPLEX,MULTICAST> mtu 1500
\tether 02:00:00:00:00:01
\tinet 192.0.2.23 netmask 0xffffff00 broadcast 192.0.2.255
\tinet6 fe80::2%en0 prefixlen 64 secured scopeid 0xf 
\tinet6 2001:db8::23 prefixlen 64 autoconf 
\tstatus: active
en5: flags=8863<UP,BROADCAST,SMART,RUNNING,SIMPLEX,MULTICAST> mtu 1500
\tether 02:00:00:00:00:05
\tmedia: autoselect (none)
\tstatus: inactive
utun4: flags=8051<UP,POINTOPOINT,RUNNING,MULTICAST> mtu 1380
\tinet 198.51.100.7 --> 198.51.100.7 netmask 0xffffffff
bridge0: flags=8863<UP,BROADCAST,SMART,RUNNING,SIMPLEX,MULTICAST> mtu 1500
\tether 02:00:00:00:00:0b
awdl0: flags=8943<UP,BROADCAST,RUNNING,PROMISC,SIMPLEX,MULTICAST> mtu 1500
\tether 02:00:00:00:00:0a
\tstatus: active
@@hdir:ports

Hardware Port: Ethernet Adapter (en5)
Device: en5
Ethernet Address: 02:00:00:00:00:05

Hardware Port: Wi-Fi
Device: en0
Ethernet Address: 02:00:00:00:00:01

VLAN Configurations
===================
@@hdir:gw4
   route to: default
destination: default
       mask: default
    gateway: 192.0.2.1
  interface: en0
@@hdir:gw6
   route to: ::
destination: ::
    gateway: fe80::1%en0
  interface: en0
@@hdir:scutil
DNS configuration

resolver #1
  search domain[0] : example.test
  flags    : Supplemental, Request A records
  nameserver[0] : 192.0.2.1
  nameserver[1] : 198.51.100.53
  if_index : 15 (en0)

resolver #2
  domain   : local
  nameserver[0] : 198.51.100.99
  options  : mdns

DNS configuration (for scoped queries)

resolver #1
  nameserver[0] : 198.51.100.200
@@hdir:resolv
nameserver 198.51.100.201
@@hdir:netstat
Name       Mtu   Network       Address            Ipkts Ierrs     Ibytes    Opkts Oerrs     Obytes  Coll
lo0        16384 <Link#1>                          1000     0       5000     1000     0       5000     0
en0        1500  <Link#15>   02:00:00:00:00:01     2000     0   12000000     1500     0    1100000     0
en5*       1500  <Link#8>    02:00:00:00:00:05        0     0          0        0     0          0     0
";

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    fn iface<'a>(info: &'a Info, name: &str) -> &'a Iface {
        info.ifaces
            .iter()
            .find(|i| i.name == name)
            .unwrap_or_else(|| panic!("no {name}: {:?}", names(info)))
    }

    fn names(info: &Info) -> Vec<&str> {
        info.ifaces.iter().map(|i| i.name.as_str()).collect()
    }

    fn addrs(a: &[Addr]) -> Vec<(IpAddr, Option<u8>)> {
        a.iter().map(|a| (a.ip, a.prefix)).collect()
    }

    fn lin() -> Info {
        parse(LINUX.as_bytes()).unwrap()
    }

    fn bsd() -> Info {
        parse(BSD.as_bytes()).unwrap()
    }

    #[test]
    fn linux_interfaces_have_state_kind_mtu_mac_and_totals() {
        let i = lin();
        let e = iface(&i, "eth0");
        assert_eq!(
            (e.kind, e.up, e.mtu, e.mac.as_deref()),
            (Kind::Ethernet, true, Some(1500), Some("02:00:00:00:00:01"))
        );
        assert_eq!((e.rx_total, e.tx_total), (Some(12000000), Some(1100000)));
        assert_eq!(iface(&i, "wlan0").kind, Kind::Wifi);
        assert_eq!(iface(&i, "br-0a1b").kind, Kind::Bridge);
        assert_eq!(iface(&i, "tun0").kind, Kind::Tunnel);
        assert_eq!(iface(&i, "veth9a").kind, Kind::Virtual);
        let lo = iface(&i, "lo");
        // `unknown` is decided by the UP flag, and a MAC of zeros is none
        assert_eq!(
            (lo.kind, lo.up, lo.mac.as_deref()),
            (Kind::Loopback, true, None)
        );
        assert!(iface(&i, "tun0").up && iface(&i, "tun0").mac.is_none());
        assert!(!iface(&i, "docker0").up && !iface(&i, "eth10").up);
        assert!(!names(&i).contains(&"bonding"), "a short line is skipped");
        assert_eq!(iface(&i, "eth2").rx_total, None);
    }

    #[test]
    fn linux_addresses_come_from_ip_and_only_what_parses_is_kept() {
        let i = lin();
        let e = iface(&i, "eth0");
        assert_eq!(addrs(&e.v4), [(ip("192.0.2.23"), Some(24))]);
        assert_eq!(
            addrs(&e.v6),
            [(ip("fe80::1"), Some(64)), (ip("2001:db8::23"), Some(64))],
            "the same address of if_inet6 is not added again"
        );
        assert_eq!(
            addrs(&iface(&i, "tun0").v4),
            [(ip("198.51.100.7"), Some(32))]
        );
        assert_eq!(addrs(&iface(&i, "veth9a").v6), [(ip("fe80::9"), Some(64))]);
        assert!(iface(&i, "wlan0").v4.is_empty());
        assert!(!i.v4_unknown);
    }

    #[test]
    fn linux_takes_the_default_route_of_the_lowest_metric_and_no_reject_route() {
        let i = lin();
        let got: Vec<(Option<IpAddr>, &str)> = i
            .gateways
            .iter()
            .map(|g| (g.addr.as_ref().map(|a| a.ip), g.iface.as_str()))
            .collect();
        assert_eq!(
            got,
            [
                (Some(ip("192.0.2.1")), "eth0"),
                (Some(ip("fe80::1")), "eth0")
            ]
        );
    }

    #[test]
    fn the_local_stub_resolver_is_replaced_by_the_real_servers() {
        let dns: Vec<IpAddr> = lin().dns.iter().map(|a| a.ip).collect();
        assert_eq!(dns, [ip("192.0.2.1"), ip("198.51.100.53")]);
        let kept = parse(
            b"@@hdir:os\nLinux\n@@hdir:resolv\nnameserver 127.0.0.53\nnameserver 192.0.2.9\n\
              @@hdir:resolved\nnameserver 192.0.2.1\n",
        )
        .unwrap();
        let dns: Vec<IpAddr> = kept.dns.iter().map(|a| a.ip).collect();
        assert_eq!(dns, [ip("127.0.0.53"), ip("192.0.2.9")]);
    }

    #[test]
    fn the_order_is_gateway_then_up_with_addresses_then_up_then_down() {
        assert_eq!(
            names(&lin()),
            [
                "eth0", "lo", "tun0", "veth9a", // up with addresses
                "br-0a1b", "eth2", "wlan0", // up without
                "docker0", "eth10", // down
            ]
        );
    }

    #[test]
    fn numbers_in_names_order_as_numbers() {
        let mut info = Info {
            ifaces: ["en10", "en9", "en1", "bridge100", "bridge2", "en01"]
                .iter()
                .map(|n| Iface {
                    name: (*n).into(),
                    ..Iface::default()
                })
                .collect(),
            ..Info::default()
        };
        order(&mut info);
        assert_eq!(
            names(&info),
            ["bridge2", "bridge100", "en01", "en1", "en9", "en10"]
        );
    }

    #[test]
    fn without_ip_the_ifconfig_and_if_inet6_are_read() {
        let out = "\
@@hdir:os
Linux
@@hdir:sys
eth0 1 0x1003 up 1500 02:00:00:00:00:01 0 0 0 1
eth1 1 0x1003 up 1500 02:00:00:00:00:02 0 0 0 1
@@hdir:ifconfig
eth0: flags=4163<UP,BROADCAST,RUNNING,MULTICAST>  mtu 1500
        inet 192.0.2.23  netmask 255.255.255.0  broadcast 192.0.2.255
        inet6 fe80::1  prefixlen 64  scopeid 0x20<link>
        ether 02:00:00:00:00:01  txqueuelen 1000  (Ethernet)

eth1      Link encap:Ethernet  HWaddr 02:00:00:00:00:02
          inet addr:198.51.100.5  Bcast:198.51.100.255  Mask:255.255.255.128
          inet6 addr: 2001:db8::5/64 Scope:Global
@@hdir:inet6
fe800000000000000000000000000001 02 40 20 80     eth0
20010db8000000000000000000000006 03 40 00 80     eth1
";
        let i = parse(out.as_bytes()).unwrap();
        assert_eq!(addrs(&iface(&i, "eth0").v4), [(ip("192.0.2.23"), Some(24))]);
        assert_eq!(addrs(&iface(&i, "eth0").v6), [(ip("fe80::1"), Some(64))]);
        assert_eq!(
            addrs(&iface(&i, "eth1").v4),
            [(ip("198.51.100.5"), Some(25))]
        );
        assert_eq!(
            addrs(&iface(&i, "eth1").v6),
            [(ip("2001:db8::5"), Some(64)), (ip("2001:db8::6"), Some(64))]
        );
        assert!(!i.v4_unknown);
    }

    #[test]
    fn without_ip_and_ifconfig_the_ipv4_is_said_to_be_unknown_and_can_be_filled() {
        let out = "\
@@hdir:os
Linux
@@hdir:sys
eth0 1 0x1003 up 1500 02:00:00:00:00:01 0 0 0 1
@@hdir:inet6
20010db8000000000000000000000006 03 40 00 80     eth0
";
        let mut i = parse(out.as_bytes()).unwrap();
        assert!(i.v4_unknown);
        assert!(i.notes.iter().any(|n| n.contains("IPv4")), "{:?}", i.notes);
        assert_eq!(
            addrs(&iface(&i, "eth0").v6),
            [(ip("2001:db8::6"), Some(64))]
        );
        fill_v4(&mut i, &[("eth0".into(), ip("192.0.2.23"), 24)]);
        assert_eq!(addrs(&iface(&i, "eth0").v4), [(ip("192.0.2.23"), Some(24))]);
        assert!(!i.v4_unknown);
        assert!(!i.notes.iter().any(|n| n.contains("IPv4")), "{:?}", i.notes);
    }

    #[test]
    fn mac_interfaces_read_ifconfig_the_hardware_ports_and_netstat() {
        let i = bsd();
        let en0 = iface(&i, "en0");
        assert_eq!(
            (en0.kind, en0.up, en0.mtu, en0.mac.as_deref()),
            (Kind::Wifi, true, Some(1500), Some("02:00:00:00:00:01"))
        );
        assert_eq!(addrs(&en0.v4), [(ip("192.0.2.23"), Some(24))]);
        assert_eq!(
            addrs(&en0.v6),
            [(ip("fe80::2"), Some(64)), (ip("2001:db8::23"), Some(64))]
        );
        assert_eq!(en0.v6[0].zone.as_deref(), Some("en0"));
        assert_eq!(
            (en0.rx_total, en0.tx_total),
            (Some(12000000), Some(1100000))
        );
        let en5 = iface(&i, "en5");
        assert_eq!(
            (en5.kind, en5.up),
            (Kind::Ethernet, false),
            "inactive is off"
        );
        assert_eq!(en5.rx_total, Some(0), "netstat marks it `en5*`");
        assert_eq!(iface(&i, "lo0").kind, Kind::Loopback);
        assert_eq!(addrs(&iface(&i, "lo0").v4), [(ip("127.0.0.1"), Some(8))]);
        let tun = iface(&i, "utun4");
        assert_eq!((tun.kind, tun.up), (Kind::Tunnel, true));
        assert_eq!(addrs(&tun.v4), [(ip("198.51.100.7"), Some(32))]);
        assert_eq!(iface(&i, "bridge0").kind, Kind::Bridge);
        assert_eq!(iface(&i, "awdl0").kind, Kind::Virtual);
        assert_eq!(
            names(&i),
            ["en0", "lo0", "utun4", "awdl0", "bridge0", "en5"]
        );
    }

    #[test]
    fn mac_gateways_and_the_dns_of_the_default_resolvers_only() {
        let i = bsd();
        assert_eq!(i.gateways.len(), 2);
        assert_eq!(i.gateways[0].iface, "en0");
        assert_eq!(i.gateways[0].addr.as_ref().unwrap().ip, ip("192.0.2.1"));
        let six = i.gateways[1].addr.as_ref().unwrap();
        assert_eq!((six.ip, six.zone.as_deref()), (ip("fe80::1"), Some("en0")));
        let dns: Vec<IpAddr> = i.dns.iter().map(|a| a.ip).collect();
        assert_eq!(dns, [ip("192.0.2.1"), ip("198.51.100.53")]);
    }

    #[test]
    fn a_bsd_without_scutil_reads_resolv_conf() {
        let i =
            parse(b"@@hdir:os\nFreeBSD\n@@hdir:ifconfig\n@@hdir:resolv\nnameserver 192.0.2.7\n")
                .unwrap();
        assert_eq!(i.dns.len(), 1);
    }

    #[test]
    fn an_interface_with_ten_addresses_and_forty_interfaces_are_all_kept() {
        let mut out = String::from("@@hdir:os\nLinux\n@@hdir:sys\n");
        for n in 0..40 {
            out += &format!("veth{n} 1 0x1003 up 1500 02:00:00:00:01:{n:02x} 0 0 0 0\n");
        }
        out += "@@hdir:ipo\n";
        for n in 1..=10 {
            out += &format!("2: veth0    inet 192.0.2.{n}/24 scope global veth0\n");
        }
        let i = parse(out.as_bytes()).unwrap();
        assert_eq!(i.ifaces.len(), 40);
        assert_eq!(iface(&i, "veth0").v4.len(), 10);
    }

    #[test]
    fn empty_and_garbage_output_say_why_and_never_panic() {
        assert!(parse(b"").is_err());
        let e = parse(b"sh: command not found\n").unwrap_err();
        assert!(e.contains("not found"), "{e}");
        // nothing but section names
        let i = parse(b"@@hdir:os\n@@hdir:sys\n@@hdir:ifconfig\n@@hdir:route\n").unwrap();
        assert!(i.ifaces.is_empty());
        let junk = "@@hdir:os\nLinux\n@@hdir:sys\n\u{1b}[2J x y\neth0 z z z z z z z z z\n\
                    @@hdir:ipo\n: inet\n1: eth0 inet\n@@hdir:inet6\nzz 0 0 0 0 eth0\n\
                    ffff 1 1 1 1 eth0\n@@hdir:route\nx\neth0 00000000 zzz 0001 0 0 a 00000000\n\
                    @@hdir:route6\n1 2 3\n@@hdir:netdev\neth0: a b\n@@hdir:netstat\n\n\
                    @@hdir:gw4\ngateway:\ninterface:\n@@hdir:scutil\nnameserver[0] :\n";
        parse(junk.as_bytes()).unwrap();
        // bytes that are not text
        parse(b"@@hdir:os\nDarwin\n@@hdir:ifconfig\n\xff\xfe: flags=<\ninet \xff\n").unwrap();
    }

    #[test]
    fn output_cut_at_the_cap_drops_the_half_line_and_says_so() {
        let cap = crate::monitor_remote::OUTPUT_CAP;
        let mut out = String::from(
            "@@hdir:os\nLinux\n@@hdir:sys\neth0 1 0x1003 up 1500 - 0 0 0 1\n@@hdir:ipo\n",
        );
        let tail = "2: eth0    inet 192.0.2.2";
        while out.len() < cap - tail.len() {
            out.push('\n');
        }
        out += tail;
        let i = parse(out.as_bytes()).unwrap();
        assert!(iface(&i, "eth0").v4.is_empty(), "the address may be cut");
        assert!(i.notes.contains(&crate::monitor_remote::cut_note()));
    }

    /// Windows says which adapter the way out is by; its DNS servers go first.
    #[test]
    fn adapters_give_the_way_out_that_windows_takes_and_their_dns() {
        let a = |s: &str| Addr::new(ip(s));
        let adapter = |name: &str, up: bool, index: u32, dns: &[&str]| Adapter {
            iface: Iface {
                name: name.into(),
                up,
                ..Iface::default()
            },
            index4: index,
            index6: index + 100,
            dns: dns.iter().map(|d| a(d)).collect(),
        };
        let adapters = || {
            vec![
                adapter("off", false, 1, &["192.0.2.99"]),
                adapter("이더넷 2", true, 2, &["192.0.2.53", "fec0:0:0:ffff::1"]),
                adapter("VPN", true, 3, &["198.51.100.53", "192.0.2.53"]),
            ]
        };
        // the VPN takes IPv4 without a router of its own
        let i = assemble(adapters(), Some((3, None)), Some((102, Some(a("fe80::1")))));
        let got: Vec<_> = i
            .gateways
            .iter()
            .map(|g| (g.iface.as_str(), g.addr.clone()))
            .collect();
        assert_eq!(got, [("VPN", None), ("이더넷 2", Some(a("fe80::1")))]);
        // the first way's servers first, none twice, none of an adapter that
        // is off, not the placeholders Windows puts on an unconfigured one
        let dns: Vec<IpAddr> = i.dns.iter().map(|d| d.ip).collect();
        assert_eq!(dns, [ip("198.51.100.53"), ip("192.0.2.53")]);
        assert_eq!(names(&i), ["VPN", "이더넷 2", "off"]);
        // no way out, or one by an adapter that is not listed
        assert_eq!(assemble(adapters(), None, Some((7, None))).gateways, []);
    }

    /// A VPN that takes the default route over leaves the old one and adds two
    /// halves (OpenVPN's `def1`), or all global IPv6 addresses.
    #[test]
    fn two_halves_of_a_vpn_go_before_the_default_route() {
        let zero = "0".repeat(32);
        let out = format!(
            "@@hdir:os\nLinux\n@@hdir:route\n\
             eth0\t00000000\t010200C0\t0003\t0\t0\t0\t00000000\t0\t0\t0\n\
             tun9\t00000000\t016433C6\t0003\t0\t0\t50\t00000080\t0\t0\t0\n\
             tun9\t00000080\t016433C6\t0003\t0\t0\t50\t00000080\t0\t0\t0\n\
             @@hdir:route6\n\
             {zero} 00 {zero} 00 fe800000000000000000000000000001 00000001 00000001 00000000 00000003 eth0\n\
             2{} 03 {zero} 00 {zero} 00000400 00000001 00000000 00000001 tun9\n",
            "0".repeat(31)
        );
        let i = parse(out.as_bytes()).unwrap();
        let got: Vec<_> = i
            .gateways
            .iter()
            .map(|g| (g.iface.as_str(), g.addr.as_ref().map(|a| a.ip)))
            .collect();
        assert_eq!(got, [("tun9", Some(ip("198.51.100.1"))), ("tun9", None)]);
        // one half alone, or the other one of another interface or down, is
        // no way to everywhere: the default route stays
        let v4 = |other: &str| {
            format!(
                "@@hdir:os\nLinux\n@@hdir:route\n\
                 eth0\t00000000\t010200C0\t0003\t0\t0\t0\t00000000\t0\t0\t0\n\
                 tun9\t00000000\t016433C6\t0003\t0\t0\t50\t00000080\t0\t0\t0\n{other}"
            )
        };
        let v6 = |other: &str| {
            format!(
                "@@hdir:os\nLinux\n@@hdir:route6\n\
                 {zero} 00 {zero} 00 fe800000000000000000000000000001 00000001 00000001 00000000 00000003 eth0\n\
                 {zero} 01 {zero} 00 {zero} 00000400 00000001 00000000 00000001 tun9\n{other}"
            )
        };
        let half6 = |flags: &str, iface: &str| {
            format!(
                "8{} 01 {zero} 00 {zero} 00000400 00000001 00000000 {flags} {iface}\n",
                "0".repeat(31)
            )
        };
        for (out, by) in [
            (v4(""), "eth0"),
            (
                v4("tun8\t00000080\t0\t0001\t0\t0\t50\t00000080\t0\t0\t0\n"),
                "eth0",
            ),
            (
                v4("tun9\t00000080\t0\t0000\t0\t0\t50\t00000080\t0\t0\t0\n"),
                "eth0",
            ),
            (
                v4("tun9\t00000080\t0\t0001\t0\t0\t50\t00000080\t0\t0\t0\n"),
                "tun9",
            ),
            (v6(""), "eth0"),
            (v6(&half6("00000001", "tun8")), "eth0"),
            (v6(&half6("00000200", "tun9")), "eth0"),
            (v6(&half6("00000001", "tun9")), "tun9"),
        ] {
            let i = parse(out.as_bytes()).unwrap();
            let got: Vec<&str> = i.gateways.iter().map(|g| g.iface.as_str()).collect();
            assert_eq!(got, [by], "{out}");
        }
        // a Mac is asked for the way to an address, which tells the same
        assert!(script().contains("route -n get 203.0.113.1 "));
        assert!(script().contains("route -n get -inet6 2001:db8::1 "));
    }

    #[test]
    fn aliases_and_vlans_belong_to_their_interface_and_ipv6_may_be_alone() {
        let zero = "0".repeat(32);
        let out = format!(
            "@@hdir:os\nLinux\n@@hdir:sys\n\
             eth0 1 0x1003 up 1500 02:00:00:00:00:01 0 0 0 1\n\
             eth0.10 1 0x1003 up 1500 02:00:00:00:00:01 0 0 0 0\n\
             ip6_vti0 769 0x80 down 1428 - 0 0 0 0\n\
             @@hdir:ipo\n\
             2: eth0    inet6 2001:db8::23/64 scope global eth0\n\
             3: eth0.10@eth0    inet 192.0.2.9/24 scope global eth0.10\n\
             @@hdir:route6\n\
             {zero} 00 {zero} 00 fe800000000000000000000000000001 00000400 00000001 00000000 00000003 eth0\n"
        );
        let i = parse(out.as_bytes()).unwrap();
        assert_eq!(names(&i), ["eth0", "eth0.10", "ip6_vti0"]);
        assert_eq!(i.ifaces[0].main_addr().unwrap().cidr(), "2001:db8::23/64");
        assert_eq!(i.ifaces[1].main_addr().unwrap().cidr(), "192.0.2.9/24");
        assert_eq!(i.ifaces[2].kind, Kind::Tunnel);
        assert_eq!(i.gateways.len(), 1);
        assert_eq!(i.gateways[0].addr.as_ref().unwrap().zoned(), "fe80::1%eth0");

        let out = "@@hdir:os\nLinux\n@@hdir:ifconfig\n\
                   eth0      Link encap:Ethernet  HWaddr 02:00:00:00:00:01\n\
                   \x20         inet addr:192.0.2.23  Bcast:192.0.2.255  Mask:255.255.255.0\n\
                   \n\
                   eth0:1    Link encap:Ethernet  HWaddr 02:00:00:00:00:01\n\
                   \x20         inet addr:192.0.2.24  Bcast:192.0.2.255  Mask:255.255.255.0\n";
        let i = parse(out.as_bytes()).unwrap();
        assert_eq!(names(&i), ["eth0"]);
        let all: Vec<String> = i.ifaces[0].addrs().map(Addr::cidr).collect();
        assert_eq!(all, ["192.0.2.23/24", "192.0.2.24/24"]);

        for (name, kind) in [("vmenet0", Kind::Virtual), ("nan0", Kind::Virtual)] {
            assert_eq!(bsd_kind(name, false, None, true), kind, "{name}");
        }
    }

    /// No system has such names; drawing one would take time at every frame.
    #[test]
    fn an_endless_name_is_no_interface() {
        let long = "x".repeat(65);
        let out = format!(
            "@@hdir:os\nLinux\n@@hdir:sys\n{long} 1 0x1003 up 1500 - 0 0 0 0\n\
             eth0 1 0x1003 up 1500 - 0 0 0 0\n@@hdir:ipo\n1: {long} inet 192.0.2.1/32\n"
        );
        assert_eq!(names(&parse(out.as_bytes()).unwrap()), ["eth0"]);
    }

    #[test]
    fn a_zone_that_is_not_a_plain_name_is_left_out() {
        let zero = "0".repeat(32);
        let out = format!(
            "@@hdir:os\nLinux\n@@hdir:route6\n{zero} 00 {zero} 00 \
             fe800000000000000000000000000001 00000400 00000001 00000000 00000003 \
             e\u{1b}]0;x\u{7}\n@@hdir:resolv\nnameserver fe80::1%a;\u{1b}b\n"
        );
        let i = parse(out.as_bytes()).unwrap();
        assert_eq!(i.gateways[0].addr.as_ref().unwrap().zone, None);
        assert_eq!(i.dns[0].zone, None);
    }

    #[test]
    fn a_server_that_answers_endless_entries_is_cut_off() {
        let mut out = String::from("@@hdir:os\nLinux\n@@hdir:sys\n");
        for n in 0..5000 {
            out += &format!("x{n} 1 0x1003 up 1500 - 0 0 0 0\n");
        }
        out += "@@hdir:ipo\n";
        for n in 0..2000u32 {
            out += &format!("1: x0    inet 10.0.{}.{}/32\n", n / 256, n % 256);
            out += &format!("1: y{n}    inet 192.0.2.1/32\n");
        }
        out += "@@hdir:resolv\n";
        for n in 0..2000u32 {
            out += &format!("nameserver 10.1.{}.{}\n", n / 256, n % 256);
        }
        let i = parse(out.as_bytes()).unwrap();
        assert_eq!(
            (i.ifaces.len(), iface(&i, "x0").v4.len(), i.dns.len()),
            (MOST_IFACES, MOST_ADDRS, MOST_DNS)
        );
    }

    #[test]
    fn the_command_is_one_quoted_script_with_no_value_of_the_caller() {
        let s = script();
        for part in [
            "@@hdir:sys",
            "@@hdir:ifconfig",
            "@@hdir:netstat",
            "@@hdir:netdev",
            "ip -o addr",
            "head -c",
        ] {
            assert!(s.contains(part), "{part}");
        }
        assert!(s.starts_with(crate::monitor_remote::SCRIPT_HEAD));
        assert_eq!(local_argv(), ["sh".to_string(), "-c".into(), s.clone()]);
        let mut want = b"sh -c ".to_vec();
        want.extend(crate::remote::sh_quote(s.as_bytes()));
        assert_eq!(remote_cmd(), want);
    }

    /// The real script, run here: only that it runs and is read.
    #[cfg(unix)]
    #[test]
    fn the_script_runs_on_this_computer_and_finds_a_loopback() {
        use crate::ports::{Runner, SystemRunner};
        let out = SystemRunner::default().run(&local_argv()).unwrap();
        for name in ["os", "resolv"] {
            assert!(out.contains(&format!("@@hdir:{name}\n")), "no {name}");
        }
        let info = parse(out.as_bytes()).unwrap();
        assert!(
            info.ifaces.iter().any(|i| i.kind == Kind::Loopback),
            "no loopback among {} interfaces",
            info.ifaces.len()
        );
    }
}
