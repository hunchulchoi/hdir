//! New version check and update commands (HDIR-268). The app glue is
//! `app/update_glue.rs`. Nothing here runs on the UI thread except
//! [`System::stop`]; command building ([`plan`], [`curl_argv`]) is separate
//! from running ([`System`]).
//!
//! What a server answers is untrusted: only the three numbers of a strict
//! `N.N.N` ([`Version`]) ever leave the parsers.

use crate::changes::Release;
use crate::net_fails::{Failure, NetFails};
use crate::portable::NewCopy;
use std::ffi::OsString;
use std::fmt;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The newest released version, one line.
pub const SITE_URL: &str = "https://hunchulchoi.github.io/hdir/latest.txt";
/// The Homebrew formula: updated a little after the release.
pub const FORMULA_URL: &str =
    "https://raw.githubusercontent.com/hunchulchoi/homebrew-tap/HEAD/Formula/hdir.rb";
/// The formula that installs only `hdir-gui`, with its own version.
pub const GUI_FORMULA_URL: &str =
    "https://raw.githubusercontent.com/hunchulchoi/homebrew-tap/HEAD/Formula/hdir-gui.rb";
/// The versions of the package in winget: a new one is let in some days after
/// the release.
pub const WINGET_URL: &str =
    "https://api.github.com/repos/microsoft/winget-pkgs/contents/manifests/h/hunchulchoi/hdir";
pub const WINGET_ID: &str = "hunchulchoi.hdir";
/// Where to get hdir when there is no command for it.
pub const RELEASES_URL: &str = "https://github.com/hunchulchoi/hdir/releases";
const REPO_URL: &str = "https://github.com/hunchulchoi/hdir";

/// A start this soon after a check uses the kept answer.
pub const FRESH_SECS: u64 = 10 * 60;
/// The next try after a failed check (offline at start, say).
pub const RETRY_SECS: u64 = 15 * 60;
/// "Later" in the window about a new version: it is shown again after this.
pub const LATER_SECS: u64 = 24 * 60 * 60;
/// The most read from a server or a package database.
const LIMIT: usize = 64 * 1024;
/// A program that has not ended by then is killed (curl has its own, shorter
/// limit).
const DEADLINE: Duration = Duration::from_secs(15);

/// `[update]` of `config.toml`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UpdateConfig {
    /// Check by itself (at start and every `interval_hours`).
    pub check: bool,
    pub interval_hours: u64,
    pub notify: Notify,
}

/// How a check that hdir made by itself tells of a new version.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Notify {
    /// A window with the question.
    #[default]
    Window,
    /// Once on the status line.
    Status,
}

impl Default for UpdateConfig {
    fn default() -> Self {
        UpdateConfig {
            check: true,
            interval_hours: 6,
            notify: Notify::Window,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version(pub u32, pub u32, pub u32);

impl Version {
    /// Exactly `N.N.N`, each one to six ASCII digits; nothing around it.
    pub fn parse(s: &str) -> Option<Version> {
        let mut parts = s.split('.').map(|p| {
            ((1..=6).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_digit()))
                .then(|| p.parse::<u32>().ok())
                .flatten()
        });
        let v = Version(parts.next()??, parts.next()??, parts.next()??);
        parts.next().is_none().then_some(v)
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.0, self.1, self.2)
    }
}

/// Where the newest version is read from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Site,
    Formula,
    GuiFormula,
    Winget,
}

impl Source {
    pub fn url(self) -> &'static str {
        match self {
            Source::Site => SITE_URL,
            Source::Formula => FORMULA_URL,
            Source::GuiFormula => GUI_FORMULA_URL,
            Source::Winget => WINGET_URL,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Source::Site => "site",
            Source::Formula => "formula",
            Source::GuiFormula => "gui-formula",
            Source::Winget => "winget",
        }
    }

    /// The most to read of the answer.
    fn limit(self) -> usize {
        match self {
            // near 1 KB for each version, and at most 1000 of them
            Source::Winget => 1024 * 1024,
            _ => LIMIT,
        }
    }

    pub fn parse(self, body: &[u8]) -> Option<Version> {
        let text = std::str::from_utf8(body).ok()?;
        match self {
            Source::Site => {
                let line = text.strip_suffix('\n').unwrap_or(text);
                Version::parse(line.strip_suffix('\r').unwrap_or(line))
            }
            Source::Winget => {
                let list: serde_json::Value = serde_json::from_str(text).ok()?;
                let folders = list.as_array()?.iter().filter(|e| e["type"] == "dir");
                folders
                    .filter_map(|e| Version::parse(e["name"].as_str()?))
                    .max()
            }
            Source::Formula | Source::GuiFormula => text.lines().find_map(|l| {
                let url = l.trim().strip_prefix("url \"")?.strip_suffix('"')?;
                let tag = url.rsplit_once("/tags/v")?.1;
                Version::parse(tag.strip_suffix(".tar.gz")?)
            }),
        }
    }
}

/// The request: https only (also after a redirect), bounded in time and size,
/// no user config (`-q` must come first) and nothing about this computer.
pub fn curl_argv(source: Source) -> Vec<OsString> {
    argv_of(source.url(), source.limit())
}

/// The request for what is new, as strict as the one for the version.
fn changes_argv() -> Vec<OsString> {
    argv_of(crate::changes::URL, LIMIT)
}

fn argv_of(url: &str, limit: usize) -> Vec<OsString> {
    let size = limit.to_string();
    [
        "curl",
        "-q",
        "--silent",
        "--fail",
        "--location",
        "--proto",
        "=https",
        "--proto-redir",
        "=https",
        "--max-redirs",
        "3",
        "--connect-timeout",
        "5",
        "--max-time",
        "10",
        "--max-filesize",
        &size,
        "--user-agent",
        "hdir",
        "--",
        url,
    ]
    .map(OsString::from)
    .to_vec()
}

/// How the running program got onto this computer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Installed {
    /// `gui`: by the `hdir-gui` formula, not the `hdir` one.
    Brew {
        gui: bool,
    },
    Deb,
    Rpm,
    /// `gui`: `hdir-gui` is installed beside it.
    Cargo {
        gui: bool,
    },
    /// The running program is cargo's `hdir-gui`.
    CargoGui,
    Winget,
    /// A build in a `target` folder.
    Dev,
    /// An `hdir.app` outside Homebrew's folder: a copy, or built by hand.
    AppCopy,
    Other,
}

/// Where Homebrew installs by default: `HOMEBREW_PREFIX` is only set in a
/// shell that has run `brew shellenv`.
pub(crate) const BREW_PREFIXES: [&str; 3] =
    ["/opt/homebrew", "/usr/local", "/home/linuxbrew/.linuxbrew"];

/// The Homebrew formula, which is also the name of its program.
fn brew_name(gui: bool) -> &'static str {
    if gui { "hdir-gui" } else { "hdir" }
}

/// What the path and the files beside it say. `None`: ask the package
/// database. Blocking.
pub fn installed_by_path(exe: &Path, cargo_bin: Option<&Path>) -> Option<Installed> {
    let parts: Vec<_> = exe.components().map(|c| c.as_os_str()).collect();
    // whole path parts: `hdir-gui` is not `hdir` with something after it
    let formula = |p: &std::ffi::OsStr| [false, true].into_iter().find(|g| p == brew_name(*g));
    let in_cellar = |w: &[&std::ffi::OsStr]| formula(w[1]).filter(|_| w[0] == "Cellar");
    // `Cellar` may be a link to a folder of any name: `resolved` has followed
    // it. brew leaves a receipt in `<formula>/<version>`.
    let received = || {
        let version = exe.parent()?.parent()?;
        let gui = formula(version.parent()?.file_name()?)?;
        let receipt = version.join("INSTALL_RECEIPT.json");
        receipt.is_file().then_some(gui)
    };
    let formula = parts.windows(2).find_map(in_cellar).or_else(received);
    if let Some(gui) = formula {
        return Some(Installed::Brew { gui });
    }
    // `WinGet\Packages\hunchulchoi.hdir_<source>`, or in another folder of the
    // winget settings; `resolved` has followed the link in `WinGet\Links`
    let folder = exe.parent().and_then(Path::file_name);
    let folder = folder.map(|f| f.to_string_lossy().to_lowercase());
    if folder.is_some_and(|f| f.starts_with(&format!("{WINGET_ID}_"))) {
        return Some(Installed::Winget);
    }
    let built = |p: &std::ffi::OsStr| p == "debug" || p == "release";
    // `target/debug`, `target/<triple>/release`
    let in_target = parts
        .iter()
        .enumerate()
        .any(|(i, p)| *p == "target" && parts.iter().skip(i + 1).take(2).any(|q| built(q)));
    if in_target {
        return Some(Installed::Dev);
    }
    if crate::gui::bundle::exe_in_bundle(exe) {
        return Some(Installed::AppCopy);
    }
    (cargo_bin.is_some() && exe.parent() == cargo_bin).then(|| {
        if exe.file_stem().is_some_and(|n| n == "hdir-gui") {
            return Installed::CargoGui;
        }
        Installed::Cargo {
            gui: exe
                .with_file_name(format!("hdir-gui{}", std::env::consts::EXE_SUFFIX))
                .is_file(),
        }
    })
}

/// Which package database says `exe` is the `hdir` package's (Linux).
pub fn installed_by_package(exe: &Path, system: &dyn System) -> Installed {
    let argv = |a: &[&str]| -> Vec<OsString> {
        a.iter()
            .map(OsString::from)
            .chain([exe.as_os_str().to_owned()])
            .collect()
    };
    // `hdir: /usr/bin/hdir`, `hdir:amd64: /usr/bin/hdir`
    let deb = system
        .output(&argv(&["dpkg-query", "-S"]), LIMIT)
        .is_some_and(|out| {
            String::from_utf8_lossy(&out).lines().any(|l| {
                l.split_once(": ").is_some_and(|(pkg, path)| {
                    pkg.split(':').next() == Some("hdir") && Path::new(path) == exe
                })
            })
        });
    if deb {
        return Installed::Deb;
    }
    let rpm = system
        .output(&argv(&["rpm", "-qf", "--queryformat", "%{NAME}"]), LIMIT)
        .is_some_and(|out| out == b"hdir");
    if rpm {
        Installed::Rpm
    } else {
        Installed::Other
    }
}

/// What updating means for one installation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Plan {
    /// Run these in the terminal, one after the other.
    Run(Vec<Vec<OsString>>),
    /// They cannot run while hdir does: show them.
    AfterQuit(Vec<Vec<OsString>>),
    /// No command: the release page.
    Page,
    /// The app is not on the release page: [`recopy_lines`].
    Recopy,
    /// The zip of the release, unpacked in the Downloads folder.
    Download(NewCopy),
}

/// How to renew an `hdir.app` that is not Homebrew's own.
pub fn recopy_lines() -> Vec<String> {
    let text = [
        crate::tr!(
            "Homebrew 폴더 밖의 앱은 직접 바꿔야 합니다. 먼저:",
            "An app outside Homebrew's folder is renewed by hand. First:"
        ),
        "  brew update && brew upgrade hunchulchoi/tap/hdir-gui".into(),
        crate::tr!(
            "그다음 이 앱이 있는 곳에 다시 복사:",
            "Then copy it again to where this app is:"
        ),
        "  $(brew --prefix hdir-gui)/hdir.app".into(),
        crate::tr!(
            "직접 만든 앱은 scripts/build-app.sh로 다시 만드세요.",
            "An app you built: build it again with scripts/build-app.sh."
        ),
    ];
    text.into()
}

pub fn plan(how: Installed, version: Version, windows: bool, root: bool) -> Plan {
    let argv = |a: &[&str]| -> Vec<OsString> { a.iter().map(OsString::from).collect() };
    let admin = |a: &[&str]| -> Vec<OsString> {
        let sudo = (!root).then_some("sudo");
        sudo.iter().chain(a).map(OsString::from).collect()
    };
    match how {
        Installed::Brew { gui } => {
            let formula = format!("hunchulchoi/tap/{}", brew_name(gui));
            Plan::Run(vec![
                argv(&["brew", "update"]),
                argv(&["brew", "upgrade", &formula]),
            ])
        }
        Installed::Deb => Plan::Run(vec![
            admin(&["apt-get", "update"]),
            admin(&["apt-get", "install", "--only-upgrade", "hdir"]),
        ]),
        Installed::Rpm => Plan::Run(vec![admin(&["dnf", "upgrade", "--refresh", "hdir"])]),
        Installed::Cargo { .. } | Installed::CargoGui => {
            let tag = format!("v{version}");
            let mut c = argv(&["cargo", "install", "--locked", "--git", REPO_URL, "--tag"]);
            c.push(tag.into());
            match how {
                Installed::Cargo { gui: true } => c.extend(argv(&["--features", "gui"])),
                // no `hdir` with it: it could shadow a package's on PATH
                Installed::CargoGui => c.extend(argv(&["--features", "gui", "--bin", "hdir-gui"])),
                _ => {}
            }
            // Windows does not let the running exe be replaced: cargo builds
            // for minutes and then fails to move the new one in
            if windows {
                Plan::AfterQuit(vec![c])
            } else {
                Plan::Run(vec![c])
            }
        }
        // Windows does not let the running exe be replaced
        Installed::Winget => {
            let mut c = argv(&["winget", "upgrade", "--id", WINGET_ID]);
            c.extend(argv(&["--exact", "--source", "winget"]));
            Plan::AfterQuit(vec![c])
        }
        Installed::Dev | Installed::Other => Plan::Page,
        Installed::AppCopy => Plan::Recopy,
    }
}

/// Where to ask for the installed version after the commands.
/// `exe` is the resolved path of the running program. Homebrew puts the new
/// version in another Cellar folder (and may remove the old one), so there it
/// is the formula's link in the `bin` of the prefix.
pub fn installed_program(exe: &Path, how: Installed) -> PathBuf {
    let prefix = || {
        exe.ancestors()
            .find(|a| a.file_name().is_some_and(|n| n == "Cellar"))?
            .parent()
    };
    match how {
        Installed::Brew { gui } => prefix().map(|p| p.join("bin").join(brew_name(gui))),
        _ => None,
    }
    .unwrap_or_else(|| exe.to_path_buf())
}

/// [`installed_program`] for Homebrew, whose links may be elsewhere than beside
/// the `Cellar`: the link that leads to `exe` now leads to the new version
/// after an upgrade. Blocking.
fn brew_link(env: &Env, exe: &Path, gui: bool) -> Option<PathBuf> {
    let name = brew_name(gui);
    let beside = installed_program(exe, Installed::Brew { gui });
    // macOS says how it was started: maybe by a link of brew's, but one that
    // the user made may lead to this version for ever
    let started = env.exe.iter().cloned();
    std::iter::once(beside)
        .chain(env.brew_prefixes.iter().map(|p| p.join("bin").join(name)))
        .chain(started)
        .find(|p| p.is_symlink() && resolved(p) == exe)
}

/// The version in what `hdir --version` (and `hdir-gui --version`) prints.
pub fn printed_version(out: &[u8]) -> Option<Version> {
    let text = std::str::from_utf8(out).ok()?;
    Version::parse(text.trim_end_matches(['\r', '\n']).strip_prefix("hdir ")?)
}

/// A command as shown to the person (no argument here needs quoting).
pub fn shown(argv: &[OsString]) -> String {
    let words: Vec<_> = argv.iter().map(|a| a.to_string_lossy()).collect();
    words.join(" ")
}

/// Why a program of a check gave nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ended {
    NotStarted,
    /// By [`System::stop`], which may also have kept it from starting.
    Stopped,
    /// Killed at the deadline.
    Late,
    /// Not well; `None`: by a signal.
    Code(Option<i32>),
    /// It wrote more than was wanted.
    TooLong,
    Unread,
}

/// Runs the programs of a check.
pub trait System: Send + Sync {
    /// The stdout of a program that ended well and wrote at most `limit`
    /// bytes. Blocks: worker threads only.
    fn run(&self, argv: &[OsString], limit: usize) -> Result<Vec<u8>, Ended>;
    /// [`run`](System::run) where it does not matter why there is nothing.
    fn output(&self, argv: &[OsString], limit: usize) -> Option<Vec<u8>> {
        self.run(argv, limit).ok()
    }
    /// Give the stdout of a program to `take` as it comes, for `most` at the
    /// longest. An empty piece comes now and then while there is nothing;
    /// `false` ends the program, which is then [`Ended::Stopped`]. Blocks.
    fn stream(
        &self,
        argv: &[OsString],
        most: Duration,
        take: &mut dyn FnMut(&[u8]) -> bool,
    ) -> Result<(), Ended>;
    /// Kill what runs and start nothing any more (hdir is quitting).
    fn stop(&self) {}
    /// Start programs again after a `stop`.
    fn resume(&self) {}
}

#[derive(Default)]
struct Children {
    stopped: bool,
    next: u64,
    live: Vec<(u64, std::process::Child)>,
}

/// The real [`System`].
pub struct Processes {
    children: Mutex<Children>,
    deadline: Duration,
    /// Not the folder hdir was started in: a `.` in PATH must not choose
    /// what runs.
    dir: PathBuf,
}

impl Default for Processes {
    fn default() -> Self {
        Processes {
            children: Mutex::default(),
            deadline: DEADLINE,
            dir: dirs::home_dir()
                .filter(|h| h.is_dir())
                .unwrap_or_else(std::env::temp_dir),
        }
    }
}

impl Processes {
    /// One whose programs may take `deadline` instead.
    pub fn lasting(deadline: Duration) -> Self {
        Processes {
            deadline,
            ..Processes::default()
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Children> {
        self.children.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Its number in the list, and what it writes.
    fn start(&self, argv: &[OsString]) -> Result<(u64, std::process::ChildStdout), Ended> {
        use std::process::{Command, Stdio};
        let (program, args) = argv.split_first().ok_or(Ended::NotStarted)?;
        let mut command = Command::new(program);
        command
            .args(args)
            .current_dir(&self.dir)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
        }
        // spawned under the lock: `stop` cannot miss it
        let mut c = self.lock();
        if c.stopped {
            return Err(Ended::Stopped);
        }
        let mut child = command.spawn().map_err(|_| Ended::NotStarted)?;
        let stdout = child.stdout.take().ok_or(Ended::NotStarted)?;
        c.next += 1;
        let id = c.next;
        c.live.push((id, child));
        Ok((id, stdout))
    }

    /// Until it has ended, or is killed at `end`.
    fn wait(&self, id: u64, end: Instant) -> Result<(), Ended> {
        let mut late = false;
        loop {
            {
                let mut c = self.lock();
                // (`stop` takes them all)
                let at = (c.live.iter().position(|(i, _)| *i == id)).ok_or(Ended::Stopped)?;
                if Instant::now() >= end {
                    late = true;
                    let _ = c.live[at].1.kill();
                }
                match c.live[at].1.try_wait() {
                    Ok(None) => {}
                    done => {
                        c.live.swap_remove(at);
                        return match done {
                            Ok(Some(s)) if s.success() => Ok(()),
                            _ if late => Err(Ended::Late),
                            Ok(Some(s)) => Err(Ended::Code(s.code())),
                            _ => Err(Ended::Unread),
                        };
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn kill(&self, id: u64) {
        let mut c = self.lock();
        if let Some(at) = c.live.iter().position(|(i, _)| *i == id) {
            let (_, mut child) = c.live.swap_remove(at);
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl System for Processes {
    fn run(&self, argv: &[OsString], limit: usize) -> Result<Vec<u8>, Ended> {
        let (id, stdout) = self.start(argv)?;
        // read on a thread, so a program that never closes its output cannot
        // hold the caller past the deadline
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("hdir-read".into())
            .spawn(move || {
                let mut out = Vec::new();
                // the pipe is closed after `limit`: a longer answer cannot go on
                let read = stdout.take(limit as u64 + 1).read_to_end(&mut out);
                let _ = tx.send(read.map(|_| out));
            })
            .ok();
        self.wait(id, Instant::now() + self.deadline)?;
        let out = (rx.recv_timeout(Duration::from_secs(1)).ok())
            .and_then(Result::ok)
            .ok_or(Ended::Unread)?;
        if out.len() > limit {
            return Err(Ended::TooLong);
        }
        Ok(out)
    }

    fn stream(
        &self,
        argv: &[OsString],
        most: Duration,
        take: &mut dyn FnMut(&[u8]) -> bool,
    ) -> Result<(), Ended> {
        use std::sync::mpsc::RecvTimeoutError;
        let (id, mut stdout) = self.start(argv)?;
        let end = Instant::now() + most;
        // (a few pieces: a slow disk holds the program back, not the memory)
        let (tx, rx) = std::sync::mpsc::sync_channel::<std::io::Result<Vec<u8>>>(4);
        // without a thread the pipe closes, and the program fails
        std::thread::Builder::new()
            .name("hdir-read".into())
            .spawn(move || {
                loop {
                    let mut piece = vec![0; 64 * 1024];
                    let read = match stdout.read(&mut piece) {
                        Ok(0) => return,
                        Ok(n) => {
                            piece.truncate(n);
                            Ok(piece)
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(e) => Err(e),
                    };
                    let over = read.is_err();
                    if tx.send(read).is_err() || over {
                        return;
                    }
                }
            })
            .ok();
        let broke = loop {
            let piece = match rx.recv_timeout(Duration::from_millis(50)) {
                Ok(Ok(piece)) => piece,
                Ok(Err(_)) => break Some(Ended::Unread),
                Err(RecvTimeoutError::Timeout) => Vec::new(),
                Err(RecvTimeoutError::Disconnected) => break None,
            };
            if !take(&piece) {
                break Some(Ended::Stopped);
            }
            if Instant::now() >= end {
                break Some(Ended::Late);
            }
        };
        match broke {
            Some(ended) => {
                self.kill(id);
                Err(ended)
            }
            None => self.wait(id, end),
        }
    }

    fn stop(&self) {
        let mut c = self.lock();
        c.stopped = true;
        for (_, mut child) in c.live.drain(..) {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    fn resume(&self) {
        self.lock().stopped = false;
    }
}

/// Everything a check needs to know, so tests can give their own.
pub struct Env {
    pub system: Arc<dyn System>,
    pub exe: Option<PathBuf>,
    pub cargo_bin: Option<PathBuf>,
    /// Where Homebrew may keep its links (`bin/hdir`).
    pub brew_prefixes: Vec<PathBuf>,
    /// The kept answer; `None` keeps nothing.
    pub state: Option<PathBuf>,
    pub current: Version,
    pub windows: bool,
    pub linux: bool,
    pub root: bool,
    /// `HDIR_NO_UPDATE_CHECK`: nothing by itself.
    pub off: bool,
    /// Where the update commands run.
    pub home: PathBuf,
    /// The Downloads folder, where a new version can be unpacked: on a
    /// Windows that a release has a zip for. Blocking.
    pub downloads: Option<FindFolder>,
    /// What is new in this version and those before it.
    pub own_changes: &'static str,
}

pub type FindFolder = Arc<dyn Fn() -> Option<PathBuf> + Send + Sync>;

/// The value of `HDIR_NO_UPDATE_CHECK` turns the automatic check off.
pub fn env_off(value: Option<&std::ffi::OsStr>) -> bool {
    value.is_some_and(|v| !v.is_empty() && v != "0")
}

impl Env {
    /// The running program on this computer.
    pub fn real() -> Env {
        let home = dirs::home_dir();
        let cargo = std::env::var_os("CARGO_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| home.as_ref().map(|h| h.join(".cargo")));
        #[cfg(unix)]
        // SAFETY: geteuid has no preconditions and cannot fail.
        let root = unsafe { libc::geteuid() } == 0;
        #[cfg(not(unix))]
        let root = false;
        Env {
            system: Arc::new(Processes::default()),
            exe: std::env::current_exe().ok(),
            cargo_bin: cargo.map(|c| c.join("bin")),
            brew_prefixes: std::env::var_os("HOMEBREW_PREFIX")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .into_iter()
                .chain(BREW_PREFIXES.map(PathBuf::from))
                .collect(),
            state: dirs::cache_dir().map(|d| d.join(crate::APP_NAME).join("update-check")),
            current: Version::parse(crate::VERSION).unwrap_or(Version(u32::MAX, 0, 0)),
            windows: cfg!(windows),
            linux: cfg!(target_os = "linux"),
            root,
            off: env_off(std::env::var_os("HDIR_NO_UPDATE_CHECK").as_deref()),
            home: home.unwrap_or_else(std::env::temp_dir),
            // (a program with more rights starts none from there)
            downloads: (cfg!(all(windows, target_arch = "x86_64"))
                && !crate::platform::with_raised_rights())
            .then(|| Arc::new(crate::cleanup::downloads_dir) as FindFolder),
            own_changes: crate::changes::OWN,
        }
    }

    /// What updating means for the running program. `downloads` is what
    /// [`check`] found.
    pub fn plan(&self, how: Installed, version: Version, downloads: Option<&Path>) -> Plan {
        match (plan(how, version, self.windows, self.root), downloads) {
            (Plan::Page, Some(downloads)) if how == Installed::Other => Plan::Download(NewCopy {
                version,
                downloads: downloads.to_path_buf(),
                record: self.state.as_deref().map(crate::portable::record_beside),
            }),
            (plan, _) => plan,
        }
    }
}

/// The kept answer of the last check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Kept {
    checked: u64,
    latest: Option<Version>,
}

/// Each source has its own file beside `state`: `hdir` and `hdir-gui` run
/// side by side and must not replace each other's answer.
fn kept_path(state: &Path, source: Source) -> PathBuf {
    let mut name = state.file_name().unwrap_or_default().to_owned();
    name.push("-");
    name.push(source.name());
    state.with_file_name(name)
}

fn read_kept(path: &Path, source: Source) -> Option<Kept> {
    let mut text = String::new();
    std::fs::File::open(path)
        .ok()?
        .take(200)
        .read_to_string(&mut text)
        .ok()?;
    let mut words = text.split_ascii_whitespace();
    let checked = words.next()?.parse().ok()?;
    (words.next()? == source.name()).then_some(())?;
    let latest = Version::parse(words.next()?);
    Some(Kept { checked, latest })
}

/// Whether an hdir of any installation checked before `began` (unix seconds):
/// so one was here before the program that began then.
pub(crate) fn checked_before(state: &Path, began: u64) -> bool {
    let all = [
        Source::Site,
        Source::Formula,
        Source::GuiFormula,
        Source::Winget,
    ];
    (all.into_iter()).any(|s| read_kept(&kept_path(state, s), s).is_some_and(|k| k.checked < began))
}

/// Whether the running program is a build of a developer.
pub(crate) fn is_dev(env: &Env) -> bool {
    let by_path = |e: &Path| installed_by_path(&resolved(e), env.cargo_bin.as_deref());
    env.exe.as_deref().and_then(by_path) == Some(Installed::Dev)
}

/// Best effort: a check that cannot be kept is made again next time.
fn write_kept(path: &Path, source: Source, kept: Kept) -> std::io::Result<()> {
    let latest = kept.latest.map_or_else(|| "-".into(), |v| v.to_string());
    write_line(
        path,
        &format!("{} {} {latest}", kept.checked, source.name()),
    )
}

/// No window about `version` before `until` (unix seconds; `u64::MAX`: never).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Quiet {
    pub version: Version,
    pub until: u64,
}

impl Quiet {
    pub fn holds(&self, version: Version, now: u64) -> bool {
        let left = self.until.saturating_sub(now);
        // further off than one "later": the clock went back
        self.version == version && (self.until == u64::MAX || (1..=LATER_SECS).contains(&left))
    }
}

/// Beside the kept answer of the same source.
fn quiet_path(state: &Path, source: Source) -> PathBuf {
    let name = format!("update-quiet-{}", source.name());
    state.with_file_name(name)
}

fn read_quiet(path: &Path) -> Option<Quiet> {
    let mut text = String::new();
    std::fs::File::open(path)
        .ok()?
        .take(200)
        .read_to_string(&mut text)
        .ok()?;
    let mut words = text.split_ascii_whitespace();
    let until = words.next()?.parse().ok()?;
    let version = Version::parse(words.next()?)?;
    Some(Quiet { version, until })
}

fn write_quiet(path: &Path, quiet: Quiet) -> std::io::Result<()> {
    write_line(path, &format!("{} {}", quiet.until, quiet.version))
}

/// So long is a claim good. The window opens right after it or, when
/// something comes in between, maybe never: then another hdir may tell.
pub const CLAIM_SECS: u64 = 120;

/// Just before the window about `version` opens: says in the file that this
/// hdir is the one that tells of it, until [`CLAIM_SECS`] later; that it was
/// told is written when the window is there ([`keep_quiet`]). `Some`: another
/// one tells it, or it is not to be told at all, until then. Blocks.
pub fn claim(path: &Path, version: Version, now: u64) -> Option<u64> {
    alone(path, || {
        match read_quiet(path) {
            Some(q) if q.holds(version, now) => return Some(q.until),
            // the other one knows a newer version already
            Some(q) if q.version > version => return Some(now.saturating_add(LATER_SECS)),
            _ => {}
        }
        let until = now.saturating_add(CLAIM_SECS);
        // (where it cannot be kept, each start and each hdir tells it)
        let _ = write_quiet(path, Quiet { version, until });
        None
    })
}

/// Keep an answer. One about a newer version, or a "never" of another hdir
/// about this one, stays. Blocks.
pub fn keep_quiet(path: &Path, quiet: Quiet) {
    alone(path, || {
        let stays = read_quiet(path).is_some_and(|q| {
            q.version > quiet.version || (q.version == quiet.version && q.until == u64::MAX)
        });
        if !stays {
            let _ = write_quiet(path, quiet);
        }
    });
}

/// `work` on the file at `path`, no other hdir at the same time: between
/// reading and writing it could write too. Without the lock (a folder that
/// has none, or one that is held for long) it goes on all the same.
pub(crate) fn alone<T>(path: &Path, work: impl FnOnce() -> T) -> T {
    let mut name = path.as_os_str().to_owned();
    name.push(".lock");
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let folder = path.parent().map(crate::config::make_cache_dir);
    let file = (folder.is_some_and(|made| made.is_ok()))
        .then(|| options.open(name).ok())
        .flatten()
        .map(crate::file_lock::FileLock::new);
    if let Some(file) = &file {
        // (made by root in the folder of the user, it is the user's)
        let folder = path.parent().and_then(|d| crate::config::real_dir(d).ok());
        if let Some(folder) = folder {
            crate::platform::Heir::of(&folder).give_if_new(file);
        }
        for _ in 0..50 {
            match file.try_lock() {
                Err(std::fs::TryLockError::WouldBlock) => {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                _ => break,
            }
        }
    }
    work()
}

/// Put `line` in the place of the file at `path`, in the cache folder.
pub(crate) fn write_line(path: &Path, line: &str) -> std::io::Result<()> {
    use std::io::Write;
    let dir = path.parent().unwrap_or(Path::new("."));
    crate::config::make_cache_dir(dir).map_err(std::io::Error::other)?;
    // (for root, where its links were seen to lead)
    let dir = crate::config::real_dir(dir).map_err(std::io::Error::other)?;
    let heir = crate::platform::Heir::of(&dir);
    let mut file = tempfile::NamedTempFile::new_in(&dir)?;
    writeln!(file, "{line}")?;
    heir.give(file.as_file());
    // (closed; and Windows replaces no file that another hdir just reads)
    let written = file.into_temp_path();
    crate::platform::rename_saved(&written, &dir.join(path.file_name().unwrap_or_default()))
}

/// Keep an answer in the cache folder `dir`, as a first start does.
#[cfg(all(test, unix))]
pub fn keep_answer_in(dir: &Path) {
    let kept = Kept {
        checked: 1,
        latest: None,
    };
    write_kept(&dir.join("update-check-site"), Source::Site, kept).unwrap();
}

/// What a check found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    /// A newer version than the running one, and how to get it.
    pub newer: Option<(Version, Installed)>,
    /// `false`: the request failed (`newer` may still be an older answer).
    pub ok: bool,
    /// When the server was last asked.
    pub checked: u64,
    /// A build in a `target` folder is not checked by itself.
    pub skipped: bool,
    /// Where a newer version will be once installed ([`installed_program`]).
    pub program: Option<PathBuf>,
    /// What the person last said to the window about a new version, in this
    /// or another hdir of the same installation, and the file that keeps it.
    pub quiet: Option<Quiet>,
    pub quiet_file: Option<PathBuf>,
    /// Where the newer version can be unpacked ([`Env::downloads`]).
    pub downloads: Option<PathBuf>,
    /// The internet was not reached again: see [`NetFails::should_offer`].
    pub offer_offline: bool,
    /// What is new in the newer version; empty when that could not be read.
    pub changes: Vec<Release>,
}

/// One check at `now` (unix seconds). `force`: the person asked, so neither
/// the kept answer nor the `target` rule applies. Blocks: worker threads.
pub fn check(env: &Env, now: u64, force: bool) -> Report {
    let exe = env.exe.as_deref().map(resolved);
    let cargo_bin = env.cargo_bin.as_deref().map(resolved);
    let by_path = exe
        .as_deref()
        .and_then(|e| installed_by_path(e, cargo_bin.as_deref()));
    if !force && by_path == Some(Installed::Dev) {
        return Report {
            newer: None,
            ok: true,
            checked: now,
            skipped: true,
            program: None,
            quiet: None,
            quiet_file: None,
            downloads: None,
            offer_offline: false,
            changes: Vec::new(),
        };
    }
    let source = match by_path {
        Some(Installed::Brew { gui: false }) => Source::Formula,
        // a copy of the formula's app is renewed from the formula
        Some(Installed::Brew { gui: true } | Installed::AppCopy) => Source::GuiFormula,
        Some(Installed::Winget) => Source::Winget,
        _ => Source::Site,
    };
    let state = env.state.as_deref().map(|p| kept_path(p, source));
    let kept = state.as_deref().and_then(|p| read_kept(p, source));
    // a time ahead of the clock (it went back) is not fresh
    let fresh = kept.filter(|k| now.checked_sub(k.checked).is_some_and(|d| d < FRESH_SECS));
    let mut offer_offline = false;
    let (latest, checked, ok) = match fresh {
        Some(k) if !force => (k.latest, k.checked, true),
        _ => {
            // (in the offline mode there is no check)
            let fails = NetFails::new(env.state.as_deref().map(NetFails::file_beside), false);
            let answer = match env.system.run(&curl_argv(source), source.limit()) {
                Ok(body) => source.parse(&body).ok_or(Failure::Answered),
                Err(ended) => Err(Failure::of_curl(ended)),
            };
            match answer {
                Ok(_) => fails.succeeded(),
                Err(why) => {
                    fails.failed(why, now);
                    offer_offline = fails.should_offer(now);
                }
            }
            let answer = answer.ok();
            // a failure is not kept: the next start asks again
            if let (Some(path), Some(_)) = (state.as_deref(), answer) {
                let kept = Kept {
                    checked: now,
                    latest: answer,
                };
                // hdir 0.1.9 and older kept every answer in `state`
                if write_kept(path, source, kept).is_ok()
                    && let Some(old) = &env.state
                {
                    let _ = std::fs::remove_file(old);
                }
            }
            let latest = answer.or(kept.and_then(|k| k.latest));
            (latest, now, answer.is_some())
        }
    };
    let newer = latest.filter(|v| *v > env.current).map(|v| {
        let how = by_path.unwrap_or_else(|| match &exe {
            Some(e) if env.linux => installed_by_package(e, &*env.system),
            _ => Installed::Other,
        });
        (v, how)
    });
    let program = newer.zip(exe.as_deref()).map(|((_, how), e)| {
        let link = match how {
            Installed::Brew { gui } => brew_link(env, e, gui),
            _ => None,
        };
        link.unwrap_or_else(|| installed_program(e, how))
    });
    // (a version is told all the same without it: neither a failure of the
    // check nor of the internet)
    let changes = (newer.is_some())
        .then(|| env.system.run(&changes_argv(), LIMIT).ok())
        .flatten()
        .map(|body| crate::changes::parse(&String::from_utf8_lossy(&body)))
        .unwrap_or_default();
    let quiet_file = env.state.as_deref().map(|p| quiet_path(p, source));
    let downloads = (env.downloads.as_ref())
        .filter(|_| newer.is_some_and(|(_, how)| how == Installed::Other))
        .and_then(|find| find());
    Report {
        newer,
        ok,
        checked,
        skipped: false,
        program,
        quiet: quiet_file.as_deref().and_then(read_quiet),
        quiet_file,
        downloads,
        offer_offline,
        changes,
    }
}

/// Links followed; an exe replaced while it runs is named `... (deleted)` on
/// Linux.
fn resolved(path: &Path) -> PathBuf {
    let path = match path.to_str().and_then(|s| s.strip_suffix(" (deleted)")) {
        Some(s) => Path::new(s),
        None => path,
    };
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

#[cfg(test)]
#[path = "update_tests.rs"]
pub mod tests;
