//! Where a failed SSH connection is stuck (HDIR-396, `docs/network.md` 3):
//! the settings, the name, the port and the server's first line, one after the
//! other. Run by the failure box, on a worker.

use crate::compare_view::sanitize;
use crate::i18n::t;
use crate::remote::{SshTarget, config_argv};
use crate::session::{Cmd, QUICK_CHECK};
use std::io::{self, Read};
use std::net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::time::{Duration, Instant};

/// Addresses of one name that are tried.
const MAX_ADDRS: usize = 4;
/// What is read of the server before giving up on its `SSH-` line.
const BANNER_CAP: usize = 8 * 1024;
/// Characters of the server's line that are shown.
const LINE_CHARS: usize = 120;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Family {
    Any,
    Inet,
    Inet6,
}

/// How ssh would get to a server, as `ssh -G` says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Route {
    pub host: String,
    pub port: u16,
    pub family: Family,
    /// Through a jump host or a command: not to be tried directly.
    pub via: bool,
}

pub fn parse_config(stdout: &[u8]) -> Option<Route> {
    let text = String::from_utf8_lossy(stdout);
    let (mut host, mut port) = (None, None);
    let mut family = Family::Any;
    let mut via = false;
    for line in text.lines() {
        let (key, value) = line.split_once(' ').unwrap_or((line, ""));
        let value = value.trim();
        match key {
            "hostname" if !value.is_empty() => host = Some(value.to_string()),
            "port" => port = value.parse().ok(),
            "addressfamily" => {
                family = match value {
                    "inet" => Family::Inet,
                    "inet6" => Family::Inet6,
                    _ => Family::Any,
                }
            }
            // (the value is not kept: a command may hold a secret)
            "proxyjump" | "proxycommand" => via |= !matches!(value, "" | "none"),
            _ => {}
        }
    }
    Some(Route {
        host: host?,
        port: port?,
        family,
        via,
    })
}

/// Why a port did not open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PortFail {
    Refused,
    Silent,
    NoWay,
    Other(String),
}

pub fn classify(e: &io::Error) -> PortFail {
    use io::ErrorKind as K;
    // a sleeping machine of the same network: std has no kind for it
    #[cfg(unix)]
    if e.raw_os_error() == Some(libc::EHOSTDOWN) {
        return PortFail::NoWay;
    }
    match e.kind() {
        K::ConnectionRefused => PortFail::Refused,
        // (`WouldBlock` is how a time limit ends on unix)
        K::TimedOut | K::WouldBlock => PortFail::Silent,
        K::HostUnreachable | K::NetworkUnreachable | K::NetworkDown | K::AddrNotAvailable => {
            PortFail::NoWay
        }
        _ => PortFail::Other(shown(&e.to_string())),
    }
}

/// Is `ip` of a network at hand (where macOS asks for "Local Network")?
pub fn is_private(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(a) => a.is_private() || a.is_link_local(),
        IpAddr::V6(a) => a.is_unique_local() || a.is_unicast_link_local(),
    }
}

/// What the server said first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Banner {
    Ssh(String),
    /// Hung up without a word.
    Closed,
    Silent,
    /// Something else, with its first line.
    Other(String),
}

/// Text of the server or the system, safe and short enough for a line.
fn shown(text: &str) -> String {
    let text = text.trim_end_matches(['\r', '\n']);
    match text.char_indices().nth(LINE_CHARS) {
        Some((at, _)) => format!("{}…", sanitize(&text[..at])),
        None => sanitize(text),
    }
}

/// The first line of what ssh said: a later one only says that it ends.
fn first_words(stderr: &[u8]) -> String {
    let text = String::from_utf8_lossy(stderr);
    let line = text.lines().map(str::trim).find(|l| !l.is_empty());
    shown(&crate::failure_log::mask(line.unwrap_or_default()))
}

/// Reads up to the `SSH-` line; other lines may come before it.
pub fn read_banner(r: &mut dyn Read, deadline: Instant, cancel: &AtomicBool) -> Banner {
    let ssh = |line: &[u8]| {
        line.starts_with(b"SSH-")
            .then(|| Banner::Ssh(shown(&String::from_utf8_lossy(line))))
    };
    let mut got = Vec::new();
    let mut buf = [0; 512];
    // how it ended without a whole `SSH-` line
    let mut hung_up = false;
    while got.len() < BANNER_CAP && !cancel.load(Ordering::Relaxed) {
        let room = buf.len().min(BANNER_CAP - got.len());
        match r.read(&mut buf[..room]) {
            Ok(0) => {
                hung_up = true;
                break;
            }
            Ok(n) => got.extend_from_slice(&buf[..n]),
            Err(e) => match e.kind() {
                io::ErrorKind::Interrupted
                | io::ErrorKind::WouldBlock
                | io::ErrorKind::TimedOut => {}
                _ => {
                    hung_up = true;
                    break;
                }
            },
        }
        let whole = got.iter().rposition(|&b| b == b'\n').map_or(0, |at| at + 1);
        if let Some(found) = got[..whole].split(|&b| b == b'\n').find_map(ssh) {
            return found;
        }
        if Instant::now() >= deadline {
            break;
        }
    }
    // (a last line may have no end)
    if let Some(found) = got.split(|&b| b == b'\n').find_map(ssh) {
        return found;
    }
    match got
        .split(|&b| b == b'\n')
        .find(|l| !l.trim_ascii().is_empty())
    {
        Some(line) => Banner::Other(shown(&String::from_utf8_lossy(line))),
        None if hung_up => Banner::Closed,
        None => Banner::Silent,
    }
}

/// One line of the check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    Route {
        host: String,
        port: u16,
    },
    Via,
    /// With what ssh said.
    NoConfig(String),
    Resolved(Vec<IpAddr>),
    NotResolved,
    /// There are addresses, but none that `AddressFamily` allows.
    WrongFamily,
    LookupTimedOut(Duration),
    Open {
        port: u16,
        ip: IpAddr,
    },
    Shut {
        port: u16,
        ip: IpAddr,
        why: PortFail,
    },
    LocalNetworkHint,
    Banner(Banner),
    NetworkFine,
    /// The login went through; the server could not give a panel.
    ServerSide,
}

impl Step {
    pub fn text(&self) -> String {
        match self {
            Step::Route { host, port } => {
                let host = shown(host);
                // 영, 삼, 육 (and 십, 백) end in a consonant other than ㄹ
                let ro = match port % 10 {
                    0 | 3 | 6 => "으로",
                    _ => "로",
                };
                crate::tr!(
                    "설정: {host} 포트 {port}{ro} 접속",
                    "Settings: connects to {host} port {port}",
                )
            }
            Step::Via => t(
                "설정: 중간 서버를 거치는 설정(ProxyJump/ProxyCommand)이라 직접 확인할 수 없음",
                "Settings: goes through a jump host (ProxyJump/ProxyCommand), cannot be tried directly",
            )
            .into(),
            Step::NoConfig(said) => {
                let head = t(
                    "설정: ssh 설정을 읽지 못함",
                    "Settings: ssh did not give them",
                );
                match said.as_str() {
                    "" => head.into(),
                    said => format!("{head} · {said}"),
                }
            }
            Step::Resolved(ips) => {
                let more = ips.len().saturating_sub(MAX_ADDRS);
                let mut ips: Vec<String> =
                    ips.iter().take(MAX_ADDRS).map(IpAddr::to_string).collect();
                if more > 0 {
                    ips.push(crate::tr!("외 {more}개", "and {more} more"));
                }
                let ips = ips.join(", ");
                crate::tr!("이름 찾기: 됨 ({ips})", "Name lookup: ok ({ips})")
            }
            Step::NotResolved => t(
                "이름 찾기: 실패 · 서버 이름의 철자, DNS, VPN을 확인",
                "Name lookup: failed · check the spelling, DNS and VPN",
            )
            .into(),
            Step::WrongFamily => t(
                "설정: AddressFamily 설정에 맞는 주소가 없음 · ssh 설정을 확인",
                "Settings: no address that AddressFamily allows · check the ssh settings",
            )
            .into(),
            Step::LookupTimedOut(limit) => {
                let secs = limit.as_secs();
                crate::tr!(
                    "이름 찾기: {secs}초 동안 답이 없음 · DNS나 VPN을 확인",
                    "Name lookup: no answer in {secs}s · check DNS or VPN",
                )
            }
            Step::Open { port, ip } => {
                crate::tr!("포트 {port}: 열림 ({ip})", "Port {port}: open ({ip})")
            }
            Step::Shut { port, ip, why } => match why {
                PortFail::Refused => crate::tr!(
                    "포트 {port}: 거절됨 ({ip}) · 컴퓨터는 켜져 있지만 SSH 서버가 꺼졌거나 포트가 다름",
                    "Port {port}: refused ({ip}) · the computer is up, but sshd is off or on another port",
                ),
                PortFail::Silent => crate::tr!(
                    "포트 {port}: 응답 없음 ({ip}) · 서버가 꺼졌거나 방화벽이 막음",
                    "Port {port}: no response ({ip}) · the server is off or a firewall blocks it",
                ),
                PortFail::NoWay => crate::tr!(
                    "포트 {port}: 갈 길이 없음 ({ip}) · 네트워크나 VPN을 확인",
                    "Port {port}: no route ({ip}) · check the network or VPN",
                ),
                PortFail::Other(e) => crate::tr!(
                    "포트 {port}: 연결 실패 ({ip}) · {e}",
                    "Port {port}: failed ({ip}) · {e}",
                ),
            },
            Step::LocalNetworkHint => t(
                "macOS: 시스템 설정의 로컬 네트워크 권한도 확인",
                "macOS: check the Local Network permission in System Settings too",
            )
            .into(),
            Step::Banner(Banner::Ssh(line)) => {
                crate::tr!("SSH 응답: {line}", "SSH answer: {line}")
            }
            Step::Banner(Banner::Closed) => t(
                "SSH 응답: 연결하자마자 끊김 · 서버가 이 컴퓨터를 막았을 수 있음",
                "SSH answer: hung up at once · the server may be blocking this computer",
            )
            .into(),
            Step::Banner(Banner::Silent) => t(
                "SSH 응답: 없음 · 서버가 바쁘거나 SSH 포트가 아님",
                "SSH answer: none · the server is busy or this is not its SSH port",
            )
            .into(),
            Step::Banner(Banner::Other(line)) => crate::tr!(
                "SSH 응답: SSH 서버가 아님 ({line})",
                "SSH answer: not an SSH server ({line})",
            ),
            Step::ServerSide => t(
                "네트워크는 정상. 로그인은 됨. 서버에서 패널을 열지 못함: 위의 메시지를 확인",
                "The network is fine. The login works; the server gave no panel: see the message above",
            )
            .into(),
            Step::NetworkFine => t(
                "네트워크는 정상. 로그인 단계에서 막힘: 위의 ssh 메시지를 확인",
                "The network is fine. It stops at the login: see the ssh message above",
            )
            .into(),
        }
    }
}

/// What the check needs of the network; tests have their own.
pub trait Net: Send + Sync {
    fn lookup(&self, host: &str, port: u16) -> io::Result<Vec<SocketAddr>>;
    /// A connection whose reads give up after `read`. Only read from.
    fn connect(
        &self,
        addr: &SocketAddr,
        limit: Duration,
        read: Duration,
    ) -> io::Result<Box<dyn Read + Send>>;
}

pub struct SystemNet;

impl Net for SystemNet {
    fn lookup(&self, host: &str, port: u16) -> io::Result<Vec<SocketAddr>> {
        Ok((host, port).to_socket_addrs()?.collect())
    }

    fn connect(
        &self,
        addr: &SocketAddr,
        limit: Duration,
        read: Duration,
    ) -> io::Result<Box<dyn Read + Send>> {
        let stream = TcpStream::connect_timeout(addr, limit)?;
        stream.set_read_timeout(Some(read))?;
        Ok(Box::new(stream))
    }
}

/// How long each step may take.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub config: Duration,
    pub lookup: Duration,
    pub connect: Duration,
    pub banner: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        let five = Duration::from_secs(5);
        Limits {
            config: QUICK_CHECK,
            lookup: five,
            connect: five,
            banner: five,
        }
    }
}

/// A check that runs; dropping it gives it up.
pub struct Check {
    rx: Receiver<Step>,
    cancel: Arc<AtomicBool>,
    logged_in: bool,
}

impl Check {
    /// For a connection that failed after its login: a fine network does not
    /// point at the login then.
    pub fn after_login(self, logged_in: bool) -> Check {
        let mut check = self;
        check.logged_in = logged_in;
        check
    }

    /// The next line; `Disconnected` = that was all.
    pub fn try_next(&self) -> Result<Step, TryRecvError> {
        self.rx.try_recv().map(|step| match step {
            Step::NetworkFine if self.logged_in => Step::ServerSide,
            step => step,
        })
    }
}

impl Drop for Check {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

pub fn spawn(cmd: Arc<dyn Cmd>, target: SshTarget, net: Arc<dyn Net>, limits: Limits) -> Check {
    let (tx, rx) = mpsc::channel();
    let cancel = Arc::new(AtomicBool::new(false));
    let worker = Worker {
        tx,
        cancel: Arc::clone(&cancel),
        net,
        limits,
    };
    // nothing joins it: hdir can end while it waits
    std::thread::spawn(move || worker.run(&*cmd, &target));
    Check {
        rx,
        cancel,
        logged_in: false,
    }
}

struct Worker {
    tx: Sender<Step>,
    cancel: Arc<AtomicBool>,
    net: Arc<dyn Net>,
    limits: Limits,
}

impl Worker {
    fn given_up(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    fn say(&self, step: Step) {
        // (nobody listens to a check that was given up)
        let _ = self.tx.send(step);
    }

    fn run(&self, cmd: &dyn Cmd, target: &SshTarget) {
        let out = cmd.run_within(&config_argv(target), self.limits.config);
        if self.given_up() {
            return;
        }
        let Some(route) = parse_config(&out.stdout).filter(|_| out.code == Some(0)) else {
            return self.say(Step::NoConfig(first_words(&out.stderr)));
        };
        if route.via {
            return self.say(Step::Via);
        }
        self.say(Step::Route {
            host: route.host.clone(),
            port: route.port,
        });
        let Some(addrs) = self.addresses(&route) else {
            return;
        };
        let Some(mut stream) = self.open(&addrs) else {
            return;
        };
        let deadline = Instant::now() + self.limits.banner;
        let said = read_banner(&mut *stream, deadline, &self.cancel);
        if self.given_up() {
            return;
        }
        let ssh = matches!(said, Banner::Ssh(_));
        self.say(Step::Banner(said));
        if ssh {
            self.say(Step::NetworkFine);
        }
    }

    /// Where to connect to; `None` = there is nowhere (said), or given up.
    fn addresses(&self, route: &Route) -> Option<Vec<SocketAddr>> {
        let wanted = |ip: IpAddr| match route.family {
            Family::Any => true,
            Family::Inet => ip.is_ipv4(),
            Family::Inet6 => ip.is_ipv6(),
        };
        if let Ok(ip) = route.host.parse::<IpAddr>() {
            if !wanted(ip) {
                self.say(Step::WrongFamily);
                return None;
            }
            return Some(vec![SocketAddr::new(ip, route.port)]);
        }
        // the lookup cannot be stopped: it gets a thread of its own, which is
        // left behind when it takes too long
        let (tx, rx) = mpsc::channel();
        let (net, host, port) = (Arc::clone(&self.net), route.host.clone(), route.port);
        std::thread::spawn(move || {
            let _ = tx.send(net.lookup(&host, port));
        });
        let deadline = Instant::now() + self.limits.lookup;
        let found = loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let got = rx.recv_timeout(left.min(Duration::from_millis(50)));
            if self.given_up() {
                return None;
            }
            match got {
                Ok(found) => break found,
                Err(RecvTimeoutError::Timeout) if !left.is_zero() => {}
                Err(RecvTimeoutError::Timeout) => {
                    self.say(Step::LookupTimedOut(self.limits.lookup));
                    return None;
                }
                Err(RecvTimeoutError::Disconnected) => break Ok(Vec::new()),
            }
        };
        let found = found.unwrap_or_default();
        let mut addrs: Vec<SocketAddr> = Vec::new();
        for a in &found {
            if wanted(a.ip()) && !addrs.contains(a) {
                addrs.push(*a);
            }
        }
        if addrs.is_empty() {
            self.say(match found.is_empty() {
                true => Step::NotResolved,
                false => Step::WrongFamily,
            });
            return None;
        }
        self.say(Step::Resolved(addrs.iter().map(SocketAddr::ip).collect()));
        Some(addrs)
    }

    /// The first address that opens. Why the others did not is only said when
    /// none does: beside an open port it would send the user looking.
    fn open(&self, addrs: &[SocketAddr]) -> Option<Box<dyn Read + Send>> {
        let mut shut = Vec::new();
        let mut local = false;
        for a in addrs.iter().take(MAX_ADDRS) {
            if self.given_up() {
                return None;
            }
            match self.net.connect(a, self.limits.connect, self.limits.banner) {
                Ok(stream) => {
                    self.say(Step::Open {
                        port: a.port(),
                        ip: a.ip(),
                    });
                    return Some(stream);
                }
                Err(e) => {
                    let why = classify(&e);
                    local |= why == PortFail::NoWay && is_private(a.ip());
                    shut.push(Step::Shut {
                        port: a.port(),
                        ip: a.ip(),
                        why,
                    });
                }
            }
        }
        shut.into_iter().for_each(|s| self.say(s));
        // macOS refuses with the same error when the permission is missing
        if local && cfg!(target_os = "macos") {
            self.say(Step::LocalNetworkHint);
        }
        None
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::i18n::{Lang, with_lang};
    use crate::session::CmdOutput;
    use crate::testutil::FakeCmd;
    use std::collections::VecDeque;
    use std::net::TcpListener;
    use std::sync::Mutex;

    impl FakeNet {
        /// The next lookup answers only once `hold` is sent to or dropped.
        pub(crate) fn hold_lookup(&self, hold: Receiver<()>) {
            *self.hold.lock().unwrap() = Some(hold);
        }
    }

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    fn output(code: i32, stdout: &str, stderr: &str) -> CmdOutput {
        CmdOutput {
            code: Some(code),
            stdout: stdout.into(),
            stderr: stderr.into(),
        }
    }

    fn settings(host: &str, port: u16, more: &str) -> Arc<FakeCmd> {
        let out = format!("user me\nhostname {host}\nport {port}\naddressfamily any\n{more}");
        FakeCmd::new(move |_| output(0, &out, ""))
    }

    fn target() -> SshTarget {
        SshTarget {
            host: "box.example".into(),
            port: Some(2222),
            control_path: "/tmp/it's 한 %C".into(),
        }
    }

    fn quick() -> Limits {
        let t = Duration::from_millis(300);
        Limits {
            config: t,
            lookup: t,
            connect: t,
            banner: t,
        }
    }

    #[derive(Default)]
    pub(crate) struct FakeNet {
        /// `None`: the lookup never answers until the fake is dropped.
        names: Option<Vec<IpAddr>>,
        /// Answers of the connects, in order: an error, or what is read.
        answers: Mutex<VecDeque<Result<Vec<u8>, io::ErrorKind>>>,
        tried: Mutex<Vec<SocketAddr>>,
        looked: Mutex<Vec<String>>,
        hold: Mutex<Option<Receiver<()>>>,
    }

    impl Net for FakeNet {
        fn lookup(&self, host: &str, port: u16) -> io::Result<Vec<SocketAddr>> {
            self.looked.lock().unwrap().push(host.into());
            if let Some(hold) = self.hold.lock().unwrap().take() {
                let _ = hold.recv();
            }
            match &self.names {
                Some(ips) => Ok(ips.iter().map(|&i| SocketAddr::new(i, port)).collect()),
                None => Err(io::Error::other("no such name")),
            }
        }

        fn connect(
            &self,
            addr: &SocketAddr,
            _limit: Duration,
            _read: Duration,
        ) -> io::Result<Box<dyn Read + Send>> {
            self.tried.lock().unwrap().push(*addr);
            match self.answers.lock().unwrap().pop_front() {
                Some(Ok(said)) => Ok(Box::new(io::Cursor::new(said))),
                Some(Err(kind)) => Err(kind.into()),
                None => Err(io::ErrorKind::ConnectionRefused.into()),
            }
        }
    }

    pub(crate) fn fake(names: &[&str], answers: Vec<Result<&str, io::ErrorKind>>) -> Arc<FakeNet> {
        Arc::new(FakeNet {
            names: Some(names.iter().map(|s| ip(s)).collect()),
            answers: Mutex::new(
                answers
                    .into_iter()
                    .map(|a| a.map(|s| s.as_bytes().to_vec()))
                    .collect(),
            ),
            ..FakeNet::default()
        })
    }

    fn all(check: &Check) -> Vec<Step> {
        let mut got = Vec::new();
        loop {
            match check.rx.recv_timeout(Duration::from_secs(30)) {
                Ok(step) => got.push(step),
                Err(RecvTimeoutError::Disconnected) => return got,
                Err(RecvTimeoutError::Timeout) => panic!("stuck after {got:?}"),
            }
        }
    }

    fn run(cmd: Arc<FakeCmd>, net: Arc<dyn Net>) -> Vec<Step> {
        all(&spawn(cmd, target(), net, quick()))
    }

    #[test]
    fn netcheck_reads_the_route_from_the_ssh_settings() {
        let route = |s: &str| parse_config(s.as_bytes());
        let got = route("hostname 192.0.2.9\nport 2222\naddressfamily inet6\nproxyjump none\n");
        assert_eq!(
            got,
            Some(Route {
                host: "192.0.2.9".into(),
                port: 2222,
                family: Family::Inet6,
                via: false,
            })
        );
        let base = "hostname box.example\r\nport 22\r\n";
        assert_eq!(route(base).unwrap().family, Family::Any);
        assert_eq!(route(base).unwrap().host, "box.example");
        for (more, via) in [
            ("proxyjump jump.example\n", true),
            ("proxycommand nc -X 5 'a b' %h %p\n", true),
            ("proxyjump none\nproxycommand none\n", false),
            ("proxyjump \nproxycommand\n", false),
            ("addressfamily inet\n", false),
        ] {
            assert_eq!(route(&format!("{base}{more}")).unwrap().via, via, "{more}");
        }
        for broken in [
            "",
            "hostname a.example\n",
            "port 22\n",
            "hostname a\nport x\n",
        ] {
            assert_eq!(route(broken), None, "{broken:?}");
        }
    }

    #[test]
    fn netcheck_tells_refused_silent_and_no_way_apart() {
        use io::ErrorKind as K;
        for (kind, want) in [
            (K::ConnectionRefused, PortFail::Refused),
            (K::TimedOut, PortFail::Silent),
            (K::WouldBlock, PortFail::Silent),
            (K::HostUnreachable, PortFail::NoWay),
            (K::NetworkUnreachable, PortFail::NoWay),
            (K::NetworkDown, PortFail::NoWay),
            (K::AddrNotAvailable, PortFail::NoWay),
        ] {
            assert_eq!(classify(&kind.into()), want, "{kind:?}");
        }
        let other = classify(&io::Error::other("odd\u{1b}"));
        assert_eq!(other, PortFail::Other("odd?".into()));
        #[cfg(unix)]
        assert_eq!(
            classify(&io::Error::from_raw_os_error(libc::EHOSTDOWN)),
            PortFail::NoWay
        );
    }

    #[test]
    fn netcheck_knows_the_addresses_of_a_network_at_hand() {
        // (the bases of the private ranges, not anyone's computer)
        for a in [
            "10.0.0.1",
            "172.16.0.1",
            "192.168.0.1",
            "169.254.0.1",
            "fd00::1",
            "fe80::1",
        ] {
            assert!(is_private(ip(a)), "{a}");
        }
        for a in ["192.0.2.9", "2001:db8::9", "127.0.0.1"] {
            assert!(!is_private(ip(a)), "{a}");
        }
    }

    /// Gives its pieces one by one, then `end`.
    struct Pieces(VecDeque<Vec<u8>>, Option<io::ErrorKind>);

    impl Read for Pieces {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            match self.0.pop_front() {
                Some(p) => {
                    let n = p.len().min(buf.len());
                    buf[..n].copy_from_slice(&p[..n]);
                    Ok(n)
                }
                None => match self.1 {
                    Some(kind) => Err(kind.into()),
                    None => Ok(0),
                },
            }
        }
    }

    fn banner(pieces: &[&str], end: Option<io::ErrorKind>) -> Banner {
        let mut r = Pieces(pieces.iter().map(|p| p.as_bytes().to_vec()).collect(), end);
        let deadline = Instant::now() + Duration::from_millis(100);
        read_banner(&mut r, deadline, &AtomicBool::new(false))
    }

    #[test]
    fn netcheck_waits_for_the_ssh_line_of_a_server() {
        use io::ErrorKind as K;
        let ssh = || Banner::Ssh("SSH-2.0-OpenSSH_9.6".into());
        assert_eq!(banner(&["SSH-2.0-OpenSSH_9.6\r\n"], None), ssh());
        // other lines first, in pieces; nothing after it is waited for
        let split = ["hello\r\nSS", "H-2.0-OpenSSH_9.6\r", "\n"];
        assert_eq!(banner(&split, Some(K::TimedOut)), ssh());
        assert_eq!(banner(&["SSH-2.0-OpenSSH_9.6"], None), ssh());
        assert_eq!(banner(&[], None), Banner::Closed);
        assert_eq!(banner(&[], Some(K::ConnectionReset)), Banner::Closed);
        assert_eq!(banner(&[], Some(K::WouldBlock)), Banner::Silent);
        assert_eq!(banner(&[], Some(K::TimedOut)), Banner::Silent);
        assert_eq!(
            banner(&["HTTP/1.1 400\u{1b}[2J\r\nx\r\n"], None),
            Banner::Other("HTTP/1.1 400?[2J".into())
        );
        // empty lines say nothing
        assert_eq!(banner(&["\r\n\n"], None), Banner::Closed);
        assert_eq!(banner(&["\r\n"], Some(K::TimedOut)), Banner::Silent);
        assert_eq!(banner(&["\r\nhi\n"], None), Banner::Other("hi".into()));
        assert_eq!(
            banner(&["220 mail.example"], Some(K::TimedOut)),
            Banner::Other("220 mail.example".into())
        );
        let Banner::Ssh(long) = banner(&[&format!("SSH-{}\n", "a".repeat(500))], None) else {
            panic!("not ssh");
        };
        assert_eq!(long.chars().count(), LINE_CHARS + 1, "{long}");
    }

    #[test]
    fn netcheck_stops_reading_a_server_that_never_stops() {
        struct Endless(usize);
        impl Read for Endless {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                buf.fill(b'x');
                self.0 += buf.len();
                Ok(buf.len())
            }
        }
        let mut r = Endless(0);
        let deadline = Instant::now() + Duration::from_secs(30);
        let got = read_banner(&mut r, deadline, &AtomicBool::new(false));
        assert!(matches!(got, Banner::Other(_)), "{got:?}");
        assert_eq!(r.0, BANNER_CAP);
        // nor past its time, or once given up
        let mut slow = Pieces(VecDeque::new(), Some(io::ErrorKind::Interrupted));
        let got = read_banner(&mut slow, Instant::now(), &AtomicBool::new(false));
        assert_eq!(got, Banner::Silent);
        let got = read_banner(&mut Endless(0), deadline, &AtomicBool::new(true));
        assert_eq!(got, Banner::Silent);
    }

    #[test]
    fn netcheck_goes_through_every_step_of_a_server_that_answers() {
        let cmd = settings("box.example", 2222, "");
        let net = fake(
            &["192.0.2.9", "2001:db8::9"],
            vec![Ok("SSH-2.0-OpenSSH_9.6\r\n")],
        );
        let got = run(cmd.clone(), net.clone());
        assert_eq!(
            got,
            [
                Step::Route {
                    host: "box.example".into(),
                    port: 2222
                },
                Step::Resolved(vec![ip("192.0.2.9"), ip("2001:db8::9")]),
                Step::Open {
                    port: 2222,
                    ip: ip("192.0.2.9")
                },
                Step::Banner(Banner::Ssh("SSH-2.0-OpenSSH_9.6".into())),
                Step::NetworkFine,
            ]
        );
        // one successful connection, and ssh was only asked for its settings
        assert_eq!(net.tried.lock().unwrap().len(), 1);
        let log = cmd.log.lock().unwrap();
        assert_eq!(log.len(), 1);
        assert_eq!(log[0], crate::testutil::strs(&config_argv(&target())));
    }

    #[test]
    fn netcheck_does_not_look_past_a_jump_host_or_show_its_command() {
        let cmd = settings("box.example", 22, "proxycommand nc -P s3cret %h %p\n");
        let net = fake(&["192.0.2.9"], vec![]);
        let got = run(cmd, net.clone());
        assert_eq!(got, [Step::Via]);
        assert!(net.looked.lock().unwrap().is_empty() && net.tried.lock().unwrap().is_empty());
        for lang in [Lang::Ko, Lang::En] {
            with_lang(lang, || assert!(!got[0].text().contains("s3cret")));
        }
    }

    #[test]
    fn netcheck_says_when_ssh_gives_no_settings() {
        let said = |stderr: &'static str| {
            let got = run(
                FakeCmd::new(move |_| output(255, "", stderr)),
                fake(&[], vec![]),
            );
            assert_eq!(got.len(), 1, "{got:?}");
            crate::i18n::with_lang(crate::i18n::Lang::Ko, || got[0].text())
        };
        // the first line says what it is, a later one only that it ends
        assert_eq!(
            said("\r\nconfig: line 3: Bad configuration option: foo\r\nconfig: terminating\r\n"),
            "설정: ssh 설정을 읽지 못함 · config: line 3: Bad configuration option: foo"
        );
        assert_eq!(said(" \n"), "설정: ssh 설정을 읽지 못함");
        let hidden = said("bad argument password=s3cret\x1b[31m\n");
        assert!(
            !hidden.contains("s3cret") && !hidden.contains('\x1b'),
            "{hidden}"
        );
    }

    #[test]
    fn netcheck_skips_the_lookup_of_an_address() {
        let net = fake(&[], vec![Ok("SSH-2.0-x\n")]);
        let got = run(settings("2001:db8::9", 22, ""), net.clone());
        assert!(net.looked.lock().unwrap().is_empty());
        assert_eq!(
            got[1],
            Step::Open {
                port: 22,
                ip: ip("2001:db8::9")
            }
        );
    }

    /// ssh does not connect then either, and the network has no part in it.
    #[test]
    fn netcheck_says_when_the_settings_allow_no_address_there_is() {
        for (host, family) in [
            ("192.0.2.9", "inet6"),
            ("2001:db8::9", "inet"),
            ("box.example", "inet6"),
        ] {
            let net = fake(&["192.0.2.9"], vec![Ok("SSH-2.0-x\n")]);
            let more = format!("addressfamily {family}\n");
            let got = run(settings(host, 22, &more), net.clone());
            assert_eq!(got[1..], [Step::WrongFamily], "{host}");
            assert!(net.tried.lock().unwrap().is_empty());
        }
    }

    #[test]
    fn netcheck_tries_four_addresses_of_the_family_and_says_why_each_failed() {
        use io::ErrorKind as K;
        let names = [
            "2001:db8::1",
            "192.0.2.1",
            "192.0.2.2",
            "192.0.2.2",
            "192.0.2.3",
            "192.0.2.4",
            "192.0.2.5",
        ];
        let net = fake(
            &names,
            vec![
                Err(K::ConnectionRefused),
                Err(K::TimedOut),
                Err(K::NetworkUnreachable),
                Err(K::ConnectionRefused),
            ],
        );
        let got = run(
            settings("box.example", 22, "addressfamily inet\n"),
            net.clone(),
        );
        assert_eq!(net.tried.lock().unwrap().len(), 4);
        // the one that is not tried is counted
        assert_eq!(
            crate::i18n::with_lang(crate::i18n::Lang::Ko, || got[1].text()),
            "이름 찾기: 됨 (192.0.2.1, 192.0.2.2, 192.0.2.3, 192.0.2.4, 외 1개)"
        );
        let shut = |a: &str, why| Step::Shut {
            port: 22,
            ip: ip(a),
            why,
        };
        assert_eq!(
            got[2..],
            [
                shut("192.0.2.1", PortFail::Refused),
                shut("192.0.2.2", PortFail::Silent),
                shut("192.0.2.3", PortFail::NoWay),
                shut("192.0.2.4", PortFail::Refused),
            ]
        );
    }

    #[test]
    fn netcheck_keeps_quiet_about_addresses_that_failed_before_one_that_opened() {
        let net = fake(
            &["2001:db8::9", "192.0.2.9"],
            vec![Err(io::ErrorKind::NetworkUnreachable), Ok("")],
        );
        let got = run(settings("box.example", 22, ""), net);
        assert_eq!(
            got[2..],
            [
                Step::Open {
                    port: 22,
                    ip: ip("192.0.2.9")
                },
                Step::Banner(Banner::Closed),
            ]
        );
    }

    #[test]
    fn netcheck_points_to_local_network_on_a_mac_for_an_address_at_hand() {
        let net = fake(&[], vec![Err(io::ErrorKind::HostUnreachable)]);
        let got = run(settings("10.0.0.1", 22, ""), net);
        assert_eq!(
            got.contains(&Step::LocalNetworkHint),
            cfg!(target_os = "macos"),
            "{got:?}"
        );
        let net = fake(&[], vec![Err(io::ErrorKind::HostUnreachable)]);
        let got = run(settings("192.0.2.9", 22, ""), net);
        assert!(!got.contains(&Step::LocalNetworkHint), "{got:?}");
    }

    #[test]
    fn netcheck_says_a_name_is_not_found_or_takes_too_long() {
        let net = Arc::new(FakeNet::default());
        let got = run(settings("box.example", 22, ""), net);
        assert_eq!(got[1..], [Step::NotResolved]);
        let (release, hold) = mpsc::channel();
        let net = fake(&["192.0.2.9"], vec![]);
        *net.hold.lock().unwrap() = Some(hold);
        let got = run(settings("box.example", 22, ""), net);
        assert_eq!(got[1..], [Step::LookupTimedOut(quick().lookup)]);
        drop(release);
    }

    #[test]
    fn netcheck_dropped_check_stops_without_connecting() {
        let (release, hold) = mpsc::channel();
        let net = fake(&["192.0.2.9"], vec![]);
        *net.hold.lock().unwrap() = Some(hold);
        let mut limits = quick();
        limits.lookup = Duration::from_secs(60);
        let check = spawn(
            settings("box.example", 22, ""),
            target(),
            net.clone(),
            limits,
        );
        let first = check.rx.recv_timeout(Duration::from_secs(30)).unwrap();
        assert!(matches!(first, Step::Route { .. }));
        let start = Instant::now();
        while net.looked.lock().unwrap().is_empty() {
            assert!(start.elapsed() < Duration::from_secs(30), "no lookup");
            std::thread::yield_now();
        }
        let cancel = Arc::clone(&check.cancel);
        drop(check);
        assert!(cancel.load(Ordering::Relaxed));
        // the worker lets go of the network while the lookup still hangs; the
        // lookup thread is the other holder
        while Arc::strong_count(&net) > 2 {
            assert!(start.elapsed() < Duration::from_secs(30), "still waiting");
            std::thread::yield_now();
        }
        drop(release);
        assert!(net.tried.lock().unwrap().is_empty());
    }

    #[test]
    fn netcheck_only_reads_from_one_real_connection() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            use std::io::Write;
            let (mut s, _) = listener.accept().unwrap();
            s.write_all(b"SSH-2.0-test\r\n").unwrap();
            s.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
            let mut got = Vec::new();
            let _ = s.read_to_end(&mut got);
            listener.set_nonblocking(true).unwrap();
            (got, listener.accept().is_ok())
        });
        let got = all(&spawn(
            settings("127.0.0.1", port, ""),
            target(),
            Arc::new(SystemNet),
            Limits::default(),
        ));
        assert_eq!(got[2], Step::Banner(Banner::Ssh("SSH-2.0-test".into())));
        assert_eq!(server.join().unwrap(), (Vec::new(), false));
    }

    #[test]
    fn netcheck_real_network_refuses_and_stays_silent() {
        // (another test may take the port that was just let go: a few tries)
        let refused = (0..5).any(|_| {
            let port = {
                let l = TcpListener::bind("127.0.0.1:0").unwrap();
                l.local_addr().unwrap().port()
            };
            let limits = Limits {
                banner: Duration::from_millis(100),
                ..Limits::default()
            };
            let got = all(&spawn(
                settings("127.0.0.1", port, ""),
                target(),
                Arc::new(SystemNet),
                limits,
            ));
            got[1..]
                == [Step::Shut {
                    port,
                    ip: ip("127.0.0.1"),
                    why: PortFail::Refused,
                }]
        });
        assert!(refused);
        // never accepted: connected, and not a word
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let limits = Limits {
            banner: Duration::from_millis(100),
            ..Limits::default()
        };
        let got = all(&spawn(
            settings("127.0.0.1", port, ""),
            target(),
            Arc::new(SystemNet),
            limits,
        ));
        assert_eq!(got[2..], [Step::Banner(Banner::Silent)]);
        let addrs = SystemNet.lookup("127.0.0.1", 22).unwrap();
        assert_eq!(addrs, [SocketAddr::new(ip("127.0.0.1"), 22)]);
    }

    #[test]
    fn netcheck_lines_in_both_languages() {
        let shut = |why| Step::Shut {
            port: 22,
            ip: ip("192.0.2.9"),
            why,
        };
        let steps = [
            Step::Route {
                host: "192.0.2.9".into(),
                port: 22,
            },
            Step::Via,
            Step::NoConfig("odd".into()),
            Step::Resolved(vec![ip("192.0.2.9"), ip("2001:db8::9")]),
            Step::NotResolved,
            Step::WrongFamily,
            Step::LookupTimedOut(Duration::from_secs(7)),
            Step::Open {
                port: 22,
                ip: ip("192.0.2.9"),
            },
            shut(PortFail::Refused),
            shut(PortFail::Silent),
            shut(PortFail::NoWay),
            shut(PortFail::Other("odd".into())),
            Step::LocalNetworkHint,
            Step::Banner(Banner::Ssh("SSH-2.0-OpenSSH_9.6".into())),
            Step::Banner(Banner::Closed),
            Step::Banner(Banner::Silent),
            Step::Banner(Banner::Other("220 hi".into())),
            Step::NetworkFine,
        ];
        let ko = [
            "설정: 192.0.2.9 포트 22로 접속",
            "설정: 중간 서버를 거치는 설정(ProxyJump/ProxyCommand)이라 직접 확인할 수 없음",
            "설정: ssh 설정을 읽지 못함 · odd",
            "이름 찾기: 됨 (192.0.2.9, 2001:db8::9)",
            "이름 찾기: 실패 · 서버 이름의 철자, DNS, VPN을 확인",
            "설정: AddressFamily 설정에 맞는 주소가 없음 · ssh 설정을 확인",
            "이름 찾기: 7초 동안 답이 없음 · DNS나 VPN을 확인",
            "포트 22: 열림 (192.0.2.9)",
            "포트 22: 거절됨 (192.0.2.9) · 컴퓨터는 켜져 있지만 SSH 서버가 꺼졌거나 포트가 다름",
            "포트 22: 응답 없음 (192.0.2.9) · 서버가 꺼졌거나 방화벽이 막음",
            "포트 22: 갈 길이 없음 (192.0.2.9) · 네트워크나 VPN을 확인",
            "포트 22: 연결 실패 (192.0.2.9) · odd",
            "macOS: 시스템 설정의 로컬 네트워크 권한도 확인",
            "SSH 응답: SSH-2.0-OpenSSH_9.6",
            "SSH 응답: 연결하자마자 끊김 · 서버가 이 컴퓨터를 막았을 수 있음",
            "SSH 응답: 없음 · 서버가 바쁘거나 SSH 포트가 아님",
            "SSH 응답: SSH 서버가 아님 (220 hi)",
            "네트워크는 정상. 로그인 단계에서 막힘: 위의 ssh 메시지를 확인",
        ];
        with_lang(Lang::Ko, || {
            assert_eq!(steps.iter().map(Step::text).collect::<Vec<_>>(), ko);
            for (port, with) in [(23, "23으로"), (80, "80으로"), (2222, "2222로")] {
                let step = Step::Route {
                    host: "a".into(),
                    port,
                };
                assert!(step.text().contains(with), "{}", step.text());
            }
        });
        with_lang(Lang::En, || {
            for s in &steps {
                let text = s.text();
                assert!(
                    !text.chars().any(crate::hangul::is_hangul) && !text.contains('\n'),
                    "{text}"
                );
            }
        });
    }
}
