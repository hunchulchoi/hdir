//! Telling the person that Downloads or the trash has grown, or that the disk
//! is nearly full (HDIR-528): what is wanted (`[space_notice]`), what is too
//! much, and the look itself, which runs on a worker once a day. Nothing is
//! deleted here; the window that tells it is `app/space_glue`.
//!
//! macOS asks the person before a program may read Downloads, and lets it
//! read the trash only with full disk access. So Downloads is counted there
//! only once the person has opened it in hdir (from the same terminal, which
//! is whom macOS asks about), and a trash that cannot be read is not spoken
//! of.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

pub const GIB: u64 = 1 << 30;
/// Between two looks.
pub const DAY: u64 = 24 * 3600;
/// So long is nothing said after the window was there.
pub const WEEK: u64 = 7 * DAY;
/// So long is a claim good: see [`claim`].
pub const CLAIM_SECS: u64 = 120;
/// With this much free no share of a disk is little.
pub const PLENTY: u64 = 100 * GIB;
/// What the settings take.
pub const MAX_GB: u64 = 100_000;
pub const MAX_PERCENT: u64 = 90;

/// `[space_notice]` of `config.toml`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpaceConfig {
    pub downloads: bool,
    pub downloads_gb: u64,
    pub trash: bool,
    pub trash_gb: u64,
    pub disk: bool,
    pub disk_free_percent: u64,
}

impl Default for SpaceConfig {
    fn default() -> Self {
        SpaceConfig {
            downloads: true,
            downloads_gb: 10,
            trash: true,
            trash_gb: 10,
            disk: true,
            disk_free_percent: 10,
        }
    }
}

impl SpaceConfig {
    /// Nothing is told.
    pub fn off() -> Self {
        SpaceConfig {
            downloads: false,
            trash: false,
            disk: false,
            ..Self::default()
        }
    }

    pub fn any(&self) -> bool {
        self.downloads || self.trash || self.disk
    }

    /// Whether this tells of something that `old` did not.
    pub fn asks_more(&self, old: &SpaceConfig) -> bool {
        self.downloads && (!old.downloads || self.downloads_gb < old.downloads_gb)
            || self.trash && (!old.trash || self.trash_gb < old.trash_gb)
            || self.disk && (!old.disk || self.disk_free_percent > old.disk_free_percent)
    }

    pub fn turn_off(&mut self, what: What) {
        match what {
            What::Downloads => self.downloads = false,
            What::Trash => self.trash = false,
            What::Disk => self.disk = false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum What {
    Downloads,
    Trash,
    Disk,
}

impl What {
    /// Its switch in `[space_notice]`.
    pub fn key(self) -> &'static str {
        match self {
            What::Downloads => "downloads",
            What::Trash => "trash",
            What::Disk => "disk",
        }
    }
}

/// Read `[space_notice]`; a wrong value or an unknown key is a warning and
/// the default stays.
pub fn resolve_space(v: Option<&toml::Value>) -> (SpaceConfig, Vec<String>) {
    let mut out = SpaceConfig::default();
    let mut warnings = Vec::new();
    let Some(v) = v else {
        return (out, warnings);
    };
    let Some(table) = v.as_table() else {
        warnings.push(crate::tr!(
            "config: space_notice는 [space_notice] 표여야 함, 무시",
            "config: space_notice must be a [space_notice] table, ignored"
        ));
        return (out, warnings);
    };
    for (key, val) in table {
        let mut switch = |to: &mut bool| match val.as_bool() {
            Some(b) => *to = b,
            None => warnings.push(crate::tr!(
                "config: [space_notice] {key}는 true/false여야 함, 무시",
                "config: [space_notice] {key} must be true or false, ignored"
            )),
        };
        match key.as_str() {
            "downloads" => switch(&mut out.downloads),
            "trash" => switch(&mut out.trash),
            "disk" => switch(&mut out.disk),
            "downloads_gb" | "trash_gb" | "disk_free_percent" => {
                let (to, max) = match key.as_str() {
                    "downloads_gb" => (&mut out.downloads_gb, MAX_GB),
                    "trash_gb" => (&mut out.trash_gb, MAX_GB),
                    _ => (&mut out.disk_free_percent, MAX_PERCENT),
                };
                match val.as_integer().map(u64::try_from) {
                    Some(Ok(n)) if (1..=max).contains(&n) => *to = n,
                    _ => warnings.push(crate::tr!(
                        "config: [space_notice] {key}는 1~{max}의 정수여야 함, 무시",
                        "config: [space_notice] {key} must be an integer from 1 to {max}, ignored"
                    )),
                }
            }
            other => warnings.push(crate::tr!(
                "config: [space_notice]의 알 수 없는 키 '{other}' 무시",
                "config: ignoring unknown [space_notice] key '{other}'"
            )),
        }
    }
    (out, warnings)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Size {
    pub bytes: u64,
    /// `false`: it was stopped, there is more.
    pub whole: bool,
}

/// What a look saw; `None`: not wanted, or it cannot be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Found {
    pub downloads: Option<Size>,
    pub trash: Option<Size>,
    /// `(free, all)` bytes of the disk with the home folder.
    pub disk: Option<(u64, u64)>,
}

/// One thing there is to say.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Over {
    Downloads(Size),
    Trash(Size),
    Disk { free: u64, all: u64 },
}

impl Over {
    pub fn what(&self) -> What {
        match self {
            Over::Downloads(_) => What::Downloads,
            Over::Trash(_) => What::Trash,
            Over::Disk { .. } => What::Disk,
        }
    }
}

pub fn over(found: &Found, config: &SpaceConfig) -> Vec<Over> {
    let much = |size: &Size, gb: u64| size.bytes >= gb.saturating_mul(GIB);
    let little = |&(free, all): &(u64, u64)| {
        let share = u128::from(all) * u128::from(config.disk_free_percent);
        all > 0 && free < PLENTY && u128::from(free) * 100 < share
    };
    let downloads = found.downloads.filter(|_| config.downloads);
    let trash = found.trash.filter(|_| config.trash);
    let disk = found.disk.filter(|_| config.disk);
    [
        (downloads.filter(|s| much(s, config.downloads_gb))).map(Over::Downloads),
        (trash.filter(|s| much(s, config.trash_gb))).map(Over::Trash),
        (disk.filter(little)).map(|(free, all)| Over::Disk { free, all }),
    ]
    .into_iter()
    .flatten()
    .collect()
}

pub type Folder = Arc<dyn Fn() -> Option<PathBuf> + Send + Sync>;
/// Bytes so far when the flag was set meanwhile; `None`: it cannot be read.
pub type SizeOf = Arc<dyn Fn(&Path, &AtomicBool) -> Option<u64> + Send + Sync>;
pub type TrashSize = Arc<dyn Fn(&AtomicBool) -> Option<u64> + Send + Sync>;
pub type Room = Arc<dyn Fn() -> Option<(u64, u64)> + Send + Sync>;

/// What a look asks. All of it may block: a worker's.
pub struct Env {
    /// Shared by all hdir of the person: when they looked and told.
    pub file: PathBuf,
    /// The system asks the person before this program may read Downloads, and
    /// this is who it asks about (macOS).
    pub asks_about: Option<String>,
    pub downloads: Folder,
    pub size: SizeOf,
    pub trash: TrashSize,
    pub disk: Room,
}

impl Env {
    /// `None`: there is no folder to keep in when it was told.
    pub fn real() -> Option<Env> {
        let cache = dirs::cache_dir()?.join(crate::APP_NAME);
        Some(Env {
            file: cache.join("space-notice"),
            asks_about: cfg!(target_os = "macos").then(|| this_app(|k| std::env::var(k).ok())),
            downloads: Arc::new(crate::cleanup::downloads_dir),
            size: Arc::new(folder_size),
            trash: Arc::new(trash_size),
            disk: Arc::new(|| crate::platform::disk_space(&dirs::home_dir()?)),
        })
    }
}

/// A program that does not say its name: any other may be it too.
const UNKNOWN: &str = "unknown";

/// Whom macOS asks about: the program with the window, not hdir in it.
fn this_app(var: impl Fn(&str) -> Option<String>) -> String {
    let set = |key| var(key).filter(|v| !v.trim().is_empty());
    let name = match set("SSH_CONNECTION") {
        Some(_) => "ssh".into(),
        None => (set("__CFBundleIdentifier").or_else(|| set("TERM_PROGRAM")))
            .unwrap_or_else(|| UNKNOWN.into()),
    };
    let plain = |c: char| if c.is_ascii_graphic() { c } else { '_' };
    name.chars().take(100).map(plain).collect()
}

/// What `folder` takes on the disk. Not one on the network: every file there
/// is a question to the server.
fn folder_size(folder: &Path, cancel: &AtomicBool) -> Option<u64> {
    if crate::watch::is_network_path(folder) {
        return None;
    }
    let totals = crate::du::Totals::default();
    // (one thread: nobody waits for it)
    crate::du::count(folder, cancel, 1, &totals).ok()?;
    Some(totals.disk.load(Ordering::Relaxed))
}

#[cfg(target_os = "linux")]
fn trash_size(cancel: &AtomicBool) -> Option<u64> {
    let folders = own_trash_folders();
    let sizes = (folders.iter()).filter_map(|f| folder_size(&f.join("files"), cancel));
    Some(sizes.fold(0, u64::saturating_add))
}

/// The user's trash folders that are there, at home and on local disks.
#[cfg(target_os = "linux")]
pub(crate) fn own_trash_folders() -> Vec<PathBuf> {
    // SAFETY: getuid has no preconditions and cannot fail.
    let uid = unsafe { libc::getuid() };
    let table = std::fs::read("/proc/self/mountinfo").unwrap_or_default();
    let disks = crate::drives::linux_local_disks(&table);
    trash_folders(dirs::data_dir().map(|d| d.join("Trash")), &disks, uid)
}

/// The trash folders that are there: `home`, and on each of `disks` those of
/// the user `uid`. (The list of the trash crate looks at every mount, also at
/// shares and what is mounted by looking at it.)
#[cfg(any(target_os = "linux", all(test, unix)))]
fn trash_folders(home: Option<PathBuf>, disks: &[PathBuf], uid: u32) -> Vec<PathBuf> {
    use std::os::unix::fs::MetadataExt;
    let real = |path: &Path| path.symlink_metadata().ok().filter(|m| m.is_dir());
    let on_disks = disks.iter().flat_map(|disk| {
        // one for all users counts only as the specification wants it
        let shared = disk.join(".Trash");
        let sticky = real(&shared).is_some_and(|m| m.mode() & 0o1000 != 0);
        let own = disk.join(format!(".Trash-{uid}"));
        [sticky.then(|| shared.join(uid.to_string())), Some(own)]
    });
    let mut seen = std::collections::HashSet::new();
    // (the one at home may be a link to where there is room)
    let home = home.and_then(|f| Some((f.metadata().ok().filter(|m| m.is_dir())?, f)));
    let on_disks = on_disks.flatten().filter_map(|f| Some((real(&f)?, f)));
    (home.into_iter().chain(on_disks))
        // (a disk may be mounted twice)
        .filter(|(m, _)| seen.insert((m.dev(), m.ino())))
        .map(|(_, f)| f)
        .collect()
}

/// Only with full disk access; without it macOS refuses and asks nobody.
#[cfg(target_os = "macos")]
fn trash_size(cancel: &AtomicBool) -> Option<u64> {
    folder_size(&dirs::home_dir()?.join(".Trash"), cancel)
}

/// The bins of all drives together, as Windows counts them.
#[cfg(windows)]
fn trash_size(_: &AtomicBool) -> Option<u64> {
    let (got, bytes, _) = recycle_bin();
    (got == 0).then(|| u64::try_from(bytes).ok())?
}

/// `SHQueryRecycleBinW` of all drives: its result, the bytes and the items.
#[cfg(windows)]
pub(crate) fn recycle_bin() -> (i32, i64, i64) {
    use windows_sys::Win32::UI::Shell::{SHQUERYRBINFO, SHQueryRecycleBinW};
    let mut info = SHQUERYRBINFO {
        cbSize: size_of::<SHQUERYRBINFO>() as u32,
        i64Size: 0,
        i64NumItems: 0,
    };
    // SAFETY: no path is asked for (all drives), and `info` says its size.
    let got = unsafe { SHQueryRecycleBinW(std::ptr::null(), &mut info) };
    (got, info.i64Size, info.i64NumItems)
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn trash_size(_: &AtomicBool) -> Option<u64> {
    None
}

/// What the file keeps.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct Kept {
    /// The last look that found nothing to say.
    checked: u64,
    /// Nothing is said before this.
    quiet: u64,
    /// Whose Downloads was opened in hdir: see [`Env::asks_about`].
    opened: Vec<String>,
}

impl Kept {
    fn parse(text: &str) -> Kept {
        let mut kept = Kept::default();
        for line in text.lines() {
            let Some((name, value)) = line.split_once(' ') else {
                continue;
            };
            match name {
                "checked" => kept.checked = value.parse().unwrap_or(0),
                "quiet" => kept.quiet = value.parse().unwrap_or(0),
                "opened" => kept.opened.push(value.into()),
                _ => {}
            }
        }
        kept
    }

    fn text(&self) -> String {
        let mut text = format!("checked {}\nquiet {}", self.checked, self.quiet);
        for app in &self.opened {
            text.push_str("\nopened ");
            text.push_str(app);
        }
        text
    }

    fn read(file: &Path) -> Kept {
        use std::io::Read;
        let mut text = String::new();
        let read = std::fs::File::open(file)
            .and_then(|f| f.take(8 * 1024).read_to_string(&mut text).map(drop));
        read.map_or_else(|_| Kept::default(), |()| Kept::parse(&text))
    }

    fn quiet_until(&self, now: u64) -> Option<u64> {
        (self.quiet > now && !clock_went_back(now, self.quiet)).then_some(self.quiet)
    }

    fn checked_until(&self, now: u64) -> Option<u64> {
        let ago = now.checked_sub(self.checked)?;
        (ago < DAY).then(|| self.checked.saturating_add(DAY))
    }
}

/// Whether `until`, at most a week off when it was set, says that the clock
/// has gone back since. By less than a day it is only set right.
pub fn clock_went_back(now: u64, until: u64) -> bool {
    until.saturating_sub(now) > WEEK + DAY
}

/// Change what is kept, no other hdir at the same time. (Where it cannot be
/// kept, each start looks and tells.)
fn change<T>(file: &Path, with: impl FnOnce(&mut Kept) -> T) -> T {
    crate::update::alone(file, || {
        let before = Kept::read(file);
        let mut kept = before.clone();
        let out = with(&mut kept);
        if kept != before {
            let _ = crate::update::write_line(file, &kept.text());
        }
        out
    })
}

/// Why there is a look.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    /// A day is over, or hdir started.
    Due,
    /// Downloads was opened in hdir, so it may be read.
    Opened,
    /// The settings ask for more than before: what was told or looked at
    /// under the old ones does not count.
    Changed,
}

/// What a look brought.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    /// `None`: there was no look, it is not time.
    pub found: Option<Found>,
    /// Unix seconds of the next one.
    pub next: u64,
    /// There is a Downloads folder.
    pub downloads: bool,
    /// It is not to be read before the person opens it: its path, and where
    /// that leads (a panel may show either). Else none.
    pub unopened: Vec<PathBuf>,
}

/// Look, if it is time. `cancel` ends the counting; what was counted until
/// then is reported. Blocks.
pub fn look(env: &Env, config: &SpaceConfig, why: Why, now: u64, cancel: &AtomicBool) -> Report {
    let kept = change(&env.file, |kept| {
        if let Some(app) = env.asks_about.as_ref().filter(|_| why == Why::Opened)
            && app != UNKNOWN
            && !kept.opened.contains(app)
        {
            kept.opened.push(app.clone());
        }
        kept.clone()
    });
    let downloads = (env.downloads)();
    let closed = why != Why::Opened
        && (env.asks_about.as_ref()).is_some_and(|app| !kept.opened.contains(app));
    let unopened = (downloads.iter()).filter(|_| closed).flat_map(|folder| {
        let real = crate::platform::canonicalize(folder).ok();
        [Some(folder.clone()), real.filter(|r| r != folder)]
    });
    let mut report = Report {
        found: None,
        next: now.saturating_add(DAY),
        downloads: downloads.is_some(),
        unopened: unopened.flatten().collect(),
    };
    let quiet = kept.quiet_until(now).filter(|_| why != Why::Changed);
    let checked = kept.checked_until(now).filter(|_| why == Why::Due);
    if let Some(until) = quiet.or(checked) {
        report.next = until;
        return report;
    }
    let size = |bytes| Size {
        bytes,
        whole: !cancel.load(Ordering::Relaxed),
    };
    let folder = downloads.filter(|_| config.downloads && !closed);
    let found = Found {
        disk: config.disk.then(|| (env.disk)()).flatten(),
        trash: (config.trash.then(|| (env.trash)(cancel)).flatten()).map(size),
        downloads: folder.and_then(|f| (env.size)(&f, cancel)).map(size),
    };
    // (one that has something to say is told, and that is kept then; one that
    // was stopped knows nothing)
    if over(&found, config).is_empty() && !cancel.load(Ordering::Relaxed) {
        change(&env.file, |kept| kept.checked = now);
    }
    report.found = Some(found);
    report
}

/// Just before the window opens: says in the file that this hdir is the one
/// that tells, until [`CLAIM_SECS`] later; that it was told is written when
/// the window is there ([`told`]). `false`: another one tells it, or it was
/// told. Blocks.
pub fn claim(file: &Path, now: u64, why: Why) -> bool {
    change(file, |kept| {
        if why != Why::Changed && kept.quiet_until(now).is_some() {
            return false;
        }
        kept.quiet = now.saturating_add(CLAIM_SECS);
        true
    })
}

/// The window was there: nothing for a week. Blocks.
pub fn told(file: &Path, now: u64) {
    change(file, |kept| {
        kept.checked = now;
        kept.quiet = now.saturating_add(WEEK);
    });
}

#[cfg(test)]
#[path = "space_tests.rs"]
mod tests;
