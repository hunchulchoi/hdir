//! The files hdir reads as it starts. A folder may be on a drive that does not
//! answer, so the programs read them on workers and wait only so long
//! (HDIR-290): the parts come one by one, and what is late is known to be
//! late, never taken for empty.

use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use crate::config::{self, Settings};
use crate::frecency::{self, Frecency};
use crate::restore::{self, Found, Program};
use crate::servers::SshHost;
use crate::{aliases, i18n, places};

/// How long the start waits for all of them together.
pub const START_WAIT: Duration = Duration::from_secs(2);

/// What to read.
#[derive(Clone)]
pub struct Job {
    pub config_dir: Option<PathBuf>,
    /// Asks for the last place, when the `restore` setting has it.
    pub program: Option<Program>,
    pub ssh_config: Option<PathBuf>,
    /// The note of a last place that was not saved.
    pub report: Option<PathBuf>,
    /// The language of the warnings, unless the config sets one.
    pub lang: i18n::Lang,
    /// Resolves `icons = "auto"` off the UI thread (reads terminal settings).
    pub icons_resolve: fn(crate::icons::IconMode) -> bool,
    /// Front end's own `auto` answer (e.g. `Some(true)` in `hdir-gui`), when set.
    pub icons_auto: Option<bool>,
}

impl std::fmt::Debug for Job {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Job")
            .field("config_dir", &self.config_dir)
            .field("program", &self.program)
            .field("ssh_config", &self.ssh_config)
            .field("report", &self.report)
            .field("lang", &self.lang)
            .field("icons_auto", &self.icons_auto)
            .finish()
    }
}

/// One file (or set of files) that was read. From the config folder they
/// come in this order.
pub enum Part {
    Settings(Box<Settings>),
    Place(Found),
    Favorites(places::Loaded),
    Aliases(aliases::Loaded),
    Visits(Frecency),
    /// Resolved `icons` answer (decided off the UI thread, after the config
    /// folder's own files so a dead terminal prefs mount never delays them).
    Icons(bool),
    // the home folder
    Hosts(Vec<SshHost>, Vec<String>),
    Report(Option<String>),
}

/// A folder that answers within this is read as it is.
const QUICK: Duration = Duration::from_millis(200);
/// How long until a slow one is asked again.
#[cfg(not(test))]
const RETRY: Duration = Duration::from_secs(2);
#[cfg(test)]
const RETRY: Duration = Duration::from_millis(20);
/// No file of these is larger, by far.
const MAX_BYTES: u64 = 32 << 20;

/// `load` the `file` of `dir`. A drive that is gone answers in the end, with
/// an error or with "no such file", which `load` takes for an empty file. So
/// one in `doubt` is only believed when the file is the same before and after,
/// and asked again until it is: for ever if need be.
fn surely<T>(
    doubt: &dyn Fn() -> bool,
    dir: Option<&Path>,
    file: impl Fn(&Path) -> PathBuf,
    load: impl Fn() -> T,
) -> T {
    let got = load();
    let Some(dir) = dir.filter(|_| doubt()) else {
        return got;
    };
    loop {
        match content(dir, &file(dir)) {
            Ok(before) => {
                let got = load();
                if content(dir, &file(dir)).is_ok_and(|after| after == before) {
                    return got;
                }
            }
            // it will not be another
            Err(e) if blocks(&e) => return load(),
            Err(_) => {}
        }
        std::thread::sleep(RETRY);
    }
}

/// `None`: there is no such file, nor maybe its folder (the first start).
fn content(dir: &Path, file: &Path) -> io::Result<Option<Vec<u8>>> {
    match fs::File::open(file) {
        Ok(f) => {
            let mut bytes = Vec::new();
            f.take(MAX_BYTES).read_to_end(&mut bytes)?;
            Ok(Some(bytes))
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => match way(dir) {
            Way::Open => Ok(None),
            Way::Lost => Err(e),
            // (Windows does not say it)
            Way::Blocked => Err(io::ErrorKind::NotADirectory.into()),
        },
        Err(e) => Err(e),
    }
}

/// Whether `e` says that this will never be a folder. Not so for a drive that
/// is not ready, or locked. (No permission is one on unix: that is set, and
/// waiting for it would make every start slow.)
fn blocks(e: &io::Error) -> bool {
    #[cfg(unix)]
    if e.kind() == io::ErrorKind::PermissionDenied || e.raw_os_error() == Some(libc::ELOOP) {
        return true;
    }
    matches!(
        e.kind(),
        io::ErrorKind::NotADirectory | io::ErrorKind::InvalidFilename
    )
}

#[cfg(unix)]
type Ask<T> = Box<dyn Fn(&Path) -> T>;

/// What [`Mounts::unplugged`] asks the system.
#[cfg(unix)]
struct Mounts {
    /// The device a folder is on.
    dev: Ask<Option<u64>>,
    /// Where the links lead.
    real: Ask<PathBuf>,
    /// This user can make a folder in it.
    writable: Ask<bool>,
    /// The name of this user.
    user: String,
    /// The name of whose folder it is (with sudo, not this user).
    owner: Ask<String>,
}

#[cfg(unix)]
impl Mounts {
    /// Whether `missing`, whose parent is there, is on a drive that is not:
    /// the system makes the folder when it mounts the drive.
    fn unplugged(&self, missing: &Path) -> bool {
        let (Ok(below), Some(parent)) = (missing.strip_prefix("/"), missing.parent()) else {
            return false;
        };
        let parts: Vec<_> = below.iter().map(|p| p.to_str().unwrap_or("?")).collect();
        let area = match parts[..] {
            ["Volumes", _] => "/Volumes",
            ["mnt", _] => "/mnt",
            ["media", _] => "/media",
            // `/media/<user>`, mostly root's; or a folder like any other
            ["media", user, _]
                if user == self.user
                    || !(self.writable)(parent)
                    || user == (self.owner)(parent) =>
            {
                "/media"
            }
            ["run", "media"] | ["run", "media", _] | ["run", "media", _, _] => "/run/media",
            _ => return false,
        };
        // the folder the area is in (macOS: `/Volumes` is not on the device
        // of `/`, whatever is mounted)
        let area = (self.real)(Path::new(area));
        let around = match area.parent() {
            Some(p) if area != Path::new("/Volumes") => p,
            _ => &area,
        };
        // on another device: something is mounted there, and the folder is new
        let dev = (self.dev)(parent);
        dev.is_some() && dev == (self.dev)(around)
    }
}

#[cfg(unix)]
fn on_missing_drive(missing: &Path) -> bool {
    use std::os::unix::{ffi::OsStrExt, fs::MetadataExt};
    let writable = |p: &Path| {
        // (root may write anywhere: root's folder is not one of its own there)
        // SAFETY: geteuid has no preconditions and cannot fail.
        if unsafe { libc::geteuid() } == 0 && p.metadata().is_ok_and(|m| m.uid() == 0) {
            return false;
        }
        // SAFETY: a valid C string; access only reads it.
        std::ffi::CString::new(p.as_os_str().as_bytes())
            .is_ok_and(|p| unsafe { libc::access(p.as_ptr(), libc::W_OK) } == 0)
    };
    let system = Mounts {
        dev: Box::new(|p| p.metadata().ok().map(|m| m.dev())),
        real: Box::new(|p| p.canonicalize().unwrap_or_else(|_| p.to_path_buf())),
        writable: Box::new(writable),
        user: std::env::var("USER").unwrap_or_default(),
        owner: Box::new(|p| {
            let owner = p.metadata().map(|m| crate::panel::owner_for(m.uid()));
            owner.map(|o| o.to_string()).unwrap_or_default()
        }),
    };
    system.unplugged(missing)
}

/// (A drive has a letter there, or is a link.)
#[cfg(windows)]
fn on_missing_drive(_missing: &Path) -> bool {
    false
}

/// The way to a config folder.
#[derive(Debug, PartialEq, Eq)]
enum Way {
    /// It is there, or can be made.
    Open,
    /// Its drive is gone, or a link on the way to it leads nowhere: surely not
    /// a folder that was never made, and it may come back.
    Lost,
    /// Something that is no folder is surely in the way.
    Blocked,
}

/// Whether the drive of `dir` is not there. Blocking.
pub(crate) fn is_lost(dir: &Path) -> bool {
    way(dir) == Way::Lost
}

fn way(dir: &Path) -> Way {
    let failed = |e: io::Error| match blocks(&e) {
        true => Way::Blocked,
        false => Way::Lost,
    };
    let mut missing = None;
    for above in dir.ancestors() {
        // (above a relative path is the current folder)
        if above.as_os_str().is_empty() {
            return Way::Open;
        }
        match above.symlink_metadata() {
            Err(e) if e.kind() == io::ErrorKind::NotFound => missing = Some(above),
            Err(e) => return failed(e),
            Ok(_) => {
                return match above.metadata() {
                    Ok(m) if !m.is_dir() => Way::Blocked,
                    Ok(_) if missing.is_some_and(on_missing_drive) => Way::Lost,
                    Ok(_) => Way::Open,
                    Err(e) => failed(e),
                };
            }
        }
    }
    Way::Lost
}

impl Job {
    /// Send what is in the config folder. `began` is when the reading did;
    /// `None` believes the first answer, for a thread that must go on.
    /// Blocking.
    fn config(&self, began: Option<Instant>, tx: &Sender<Part>) {
        let dir = self.config_dir.as_deref();
        let lost = began.is_some() && dir.is_some_and(|d| way(d) == Way::Lost);
        let doubt = || lost || began.is_some_and(|b| b.elapsed() >= QUICK);
        // (nobody listens any more when hdir has ended)
        let send = |part| {
            let _ = tx.send(part);
        };
        let settings = i18n::with_lang(self.lang, || {
            surely(&doubt, dir, config::config_file, || {
                config::load_settings(dir)
            })
        });
        let lang = settings.lang.unwrap_or(self.lang);
        let restores = self.program.is_some_and(|p| settings.restore.applies(p));
        let history = settings.dir_jump.history;
        let icons_mode = settings.icons;
        send(Part::Settings(Box::new(settings)));
        i18n::with_lang(lang, || {
            send(Part::Place(match dir {
                Some(d) if restores => surely(&doubt, dir, restore::file, || restore::find(d)),
                _ => Found::default(),
            }));
            send(Part::Favorites(surely(
                &doubt,
                dir,
                places::favorites_file,
                || places::load_favorites_checked(dir),
            )));
            send(Part::Aliases(surely(
                &doubt,
                dir,
                aliases::aliases_file,
                || aliases::load_aliases_checked(dir),
            )));
            send(Part::Visits(match dir {
                Some(d) if history => {
                    surely(&doubt, dir, frecency::visits_file, || frecency::load(d).db)
                }
                _ => Frecency::default(),
            }));
        });
        // If the config folder does not answer, auto icons stay off until it
        // does, because hdir does not know yet whether the user turned them off.
        let icons_on = match (icons_mode, self.icons_auto) {
            (crate::icons::IconMode::Auto, Some(on)) => on,
            _ => (self.icons_resolve)(icons_mode),
        };
        send(Part::Icons(icons_on));
    }

    /// Send what is in the home folder. Blocking.
    fn home(&self, _: Option<Instant>, tx: &Sender<Part>) {
        if let Some(path) = &self.ssh_config {
            let (hosts, warnings) =
                i18n::with_lang(self.lang, || crate::servers::load_ssh_config(path));
            let _ = tx.send(Part::Hosts(hosts, warnings));
        }
        let report = self.report.as_deref();
        let _ = tx.send(Part::Report(report.and_then(restore::take_report)));
    }
}

type SpawnThread = dyn Fn(&str, Box<dyn FnOnce() + Send>) -> io::Result<()>;

/// Where the parts come from. Two sources: a config folder that hangs does
/// not keep the servers of `~/.ssh/config` away.
pub struct Reads {
    pub config: Receiver<Part>,
    pub home: Receiver<Part>,
}

impl Reads {
    /// Read everything now, on this thread.
    pub fn here(job: &Job) -> Reads {
        let ((ctx, config), (htx, home)) = (mpsc::channel(), mpsc::channel());
        job.config(None, &ctx);
        job.home(None, &htx);
        Reads { config, home }
    }

    /// Only what is in the home folder, on a worker: the ssh config is read
    /// again each time the list of servers opens. `None`: no thread.
    /// `done` is dropped when the thread ends.
    pub fn home_on_worker(job: Job, done: impl Send + 'static) -> Option<Receiver<Part>> {
        let (tx, rx) = mpsc::channel();
        let began = Instant::now();
        let worker = std::thread::Builder::new().name("hdir-home".into());
        worker
            .spawn(move || {
                let _done = done;
                job.home(Some(began), &tx)
            })
            .ok()
            .map(|_| rx)
    }

    /// Read on workers. What one that cannot start had to read stays unread:
    /// it may hang, and this may be the UI thread.
    pub fn on_workers(job: &Job) -> Reads {
        Self::on_threads(job, &|name, work| {
            let worker = std::thread::Builder::new().name(name.into());
            worker.spawn(work).map(drop)
        })
    }

    fn on_threads(job: &Job, spawn_thread: &SpawnThread) -> Reads {
        let spawn = |name: &str, read: fn(&Job, Option<Instant>, &Sender<Part>)| {
            let (tx, rx) = mpsc::channel();
            let own = job.clone();
            let began = Instant::now();
            let _ = spawn_thread(name, Box::new(move || read(&own, Some(began), &tx)));
            rx
        };
        Reads {
            config: spawn("hdir-config", Job::config),
            home: spawn("hdir-home", Job::home),
        }
    }
}

/// What has come. `None`: not read (yet), which is not the same as empty.
#[derive(Default)]
pub struct Files {
    pub settings: Option<Box<Settings>>,
    pub place: Option<Found>,
    pub favorites: Option<places::Loaded>,
    pub aliases: Option<aliases::Loaded>,
    pub visits: Option<Frecency>,
    pub icons: Option<bool>,
    pub hosts: Option<(Vec<SshHost>, Vec<String>)>,
    pub report: Option<Option<String>>,
}

impl Files {
    fn put(&mut self, part: Part) {
        match part {
            Part::Settings(s) => self.settings = Some(s),
            Part::Place(p) => self.place = Some(p),
            Part::Favorites(l) => self.favorites = Some(l),
            Part::Aliases(l) => self.aliases = Some(l),
            Part::Visits(v) => self.visits = Some(v),
            Part::Icons(on) => self.icons = Some(on),
            Part::Hosts(h, w) => self.hosts = Some((h, w)),
            Part::Report(r) => self.report = Some(r),
        }
    }

    /// Take the parts of `rx` until it has no more, or until `until`.
    pub fn collect(&mut self, rx: &Receiver<Part>, until: Instant) {
        loop {
            // (what is there already is taken even when the time is up)
            match rx.recv_timeout(until.saturating_duration_since(Instant::now())) {
                Ok(part) => self.put(part),
                Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => return,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(dir: &std::path::Path) -> Job {
        Job {
            config_dir: Some(dir.to_path_buf()),
            program: Some(Program::Gui),
            ssh_config: None,
            report: None,
            lang: i18n::Lang::Ko,
            icons_resolve: |m| m == crate::icons::IconMode::Nerd,
            icons_auto: Some(true),
        }
    }

    /// The parts of a reader whose folder has been slow for a while.
    fn slow(dir: &std::path::Path) -> Receiver<Part> {
        let (tx, rx) = mpsc::channel();
        let job = job(dir);
        let began = Instant::now().checked_sub(Duration::from_secs(5)).unwrap();
        std::thread::spawn(move || job.config(Some(began), &tx));
        rx
    }

    fn nothing(rx: &Receiver<Part>) {
        let got = rx.recv_timeout(Duration::from_millis(200));
        assert!(
            matches!(got, Err(RecvTimeoutError::Timeout)),
            "taken for read"
        );
    }

    /// A share that is gone answers in the end: with an error, or with "no
    /// such file". Neither is what the user has.
    #[test]
    fn a_slow_folder_that_fails_is_not_read() {
        let t = tempfile::tempdir().unwrap();
        // a folder for the file: an error that may pass, for all hdir knows
        fs::create_dir(config::config_file(t.path())).unwrap();
        let rx = slow(t.path());
        nothing(&rx);
    }

    /// The drive is back at the third look: the file is read then, once more.
    #[test]
    fn a_slow_folder_is_read_when_it_is_back() {
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().to_path_buf();
        // (reading a folder fails)
        fs::create_dir(config::config_file(&dir)).unwrap();
        let looks = std::cell::Cell::new(0);
        let file = |d: &Path| {
            looks.set(looks.get() + 1);
            if looks.get() == 3 {
                fs::remove_dir(config::config_file(d)).unwrap();
                fs::write(config::config_file(d), "confirm_quit = false\n").unwrap();
            }
            config::config_file(d)
        };
        let load = || config::load_settings(Some(&dir));
        assert!(!surely(&|| true, Some(&dir), file, load).confirm_quit);
        assert_eq!(looks.get(), 4, "before and after the load that counts");
    }

    /// The folder is a link to a drive that is not there: that is no first
    /// start, however quick the answer is.
    #[cfg(unix)]
    #[test]
    fn a_link_to_a_folder_that_is_gone_is_not_an_empty_folder() {
        let t = tempfile::tempdir().unwrap();
        let (dir, drive) = (t.path().join("hdir"), t.path().join("drive"));
        std::os::unix::fs::symlink(drive.join("cfg"), &dir).unwrap();
        let reads = Reads::on_workers(&job(&dir));
        nothing(&reads.config);
        // mounted again, whole
        let back = t.path().join("back");
        fs::create_dir_all(back.join("cfg")).unwrap();
        fs::write(back.join("cfg/config.toml"), "confirm_quit = false\n").unwrap();
        fs::rename(&back, &drive).unwrap();
        let mut files = Files::default();
        files.collect(&reads.config, Instant::now() + Duration::from_secs(30));
        assert!(!files.settings.unwrap().confirm_quit);
        assert!(files.visits.is_some());
    }

    #[cfg(windows)]
    #[test]
    fn a_drive_that_is_not_there_is_not_an_empty_folder() {
        let free = ('D'..='Z')
            .map(|c| PathBuf::from(format!("{c}:\\")))
            .find(|p| fs::symlink_metadata(p).is_err_and(|e| e.kind() == io::ErrorKind::NotFound))
            .expect("a free drive letter");
        nothing(&Reads::on_workers(&job(&free.join("cfg/hdir"))).config);
    }

    /// A quick start asks no more than before.
    #[test]
    fn a_first_start_is_read_at_once() {
        let t = tempfile::tempdir().unwrap();
        for dir in [t.path().join("a/b/hdir"), t.path().to_path_buf()] {
            assert_eq!(way(&dir), Way::Open, "{dir:?}");
            let reads = Reads::on_workers(&job(&dir));
            let mut files = Files::default();
            files.collect(&reads.config, Instant::now() + Duration::from_secs(30));
            assert!(files.place.unwrap().absent && files.visits.is_some());
        }
        assert_eq!(way(Path::new("no/such")), Way::Open);
    }

    /// Nor does a slow start wait for ever for what will not change.
    #[cfg(unix)]
    #[test]
    fn a_file_without_permission_is_broken_also_on_a_slow_start() {
        use std::os::unix::fs::PermissionsExt;
        let t = tempfile::tempdir().unwrap();
        let file = places::favorites_file(t.path());
        fs::write(&file, "").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o000)).unwrap();
        // SAFETY: geteuid has no preconditions and cannot fail.
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let mut files = Files::default();
        files.collect(&slow(t.path()), Instant::now() + Duration::from_secs(30));
        let favorites = files.favorites.unwrap();
        assert!(favorites.broken && !favorites.absent && files.visits.is_some());
    }

    #[test]
    fn a_slow_start_with_a_file_for_a_folder_goes_on() {
        let t = tempfile::tempdir().unwrap();
        let file = t.path().join("file");
        fs::write(&file, "").unwrap();
        for dir in [file.clone(), file.join("hdir")] {
            let mut files = Files::default();
            files.collect(&slow(&dir), Instant::now() + Duration::from_secs(30));
            assert!(files.visits.is_some(), "{dir:?}");
        }
    }

    /// A path that will never be a folder: said at once, not waited for.
    #[test]
    fn a_config_path_that_cannot_work_is_answered_at_once() {
        let t = tempfile::tempdir().unwrap();
        let file = t.path().join("file");
        fs::write(&file, "").unwrap();
        for dir in [file.clone(), file.join("hdir")] {
            assert_eq!(way(&dir), Way::Blocked, "{dir:?}");
            // (never slow, however busy this computer is)
            let began = Instant::now() + Duration::from_secs(600);
            let (tx, rx) = mpsc::channel();
            job(&dir).config(Some(began), &tx);
            let mut files = Files::default();
            files.collect(&rx, Instant::now());
            assert!(files.visits.is_some(), "{dir:?}");
        }
    }

    /// `USER` is root there, and root may write anywhere.
    #[cfg(unix)]
    #[test]
    fn sudo_knows_the_folder_for_the_drives_of_a_user() {
        let system = Mounts {
            dev: Box::new(|_| Some(1)),
            real: Box::new(|p| p.to_path_buf()),
            writable: Box::new(|_| true),
            user: "root".into(),
            owner: Box::new(|p| {
                let theirs = p == Path::new("/media/me") || p == Path::new("/media/data");
                if theirs { "me" } else { "root" }.into()
            }),
        };
        assert!(system.unplugged(Path::new("/media/me/X")));
        assert!(!system.unplugged(Path::new("/media/data/X")));
    }

    /// A drive under a folder where drives are mounted: without it, the path
    /// is not one that was never made.
    #[cfg(unix)]
    #[test]
    fn a_place_for_a_drive_that_is_not_there_is_no_first_start() {
        // `/media/me/USB` is mounted, and `/var` is a disk of its own
        let system = |ostree: bool| Mounts {
            dev: Box::new(|p| {
                Some(match p.to_str().unwrap() {
                    p if p.starts_with("/media/me/USB") => 7,
                    p if p.starts_with("/run") => 2,
                    p if p.starts_with("/Volumes") => 3,
                    p if p.starts_with("/var") => 4,
                    _ => 1,
                })
            }),
            real: Box::new(move |p| match p.to_str().unwrap() {
                "/mnt" if ostree => "/var/mnt".into(),
                "/media" if ostree => "/run/media".into(),
                _ => p.to_path_buf(),
            }),
            writable: Box::new(|p| {
                ["/media/data", "/media/open"]
                    .iter()
                    .any(|w| p == Path::new(w))
            }),
            user: "open".into(),
            owner: Box::new(|_| "root".into()),
        };
        for p in [
            "/Volumes/X",
            "/mnt/X",
            "/media/X",
            "/media/me/X",
            "/media/open/X", // the user's, where the user may write
            "/run/media",
            "/run/media/me",
            "/run/media/me/큰 디스크",
        ] {
            assert!(system(false).unplugged(Path::new(p)), "{p}");
        }
        for p in [
            "/media/me/USB/cfg",
            "/media/data/hdir", // a folder of the user's own
            "/Volumes/X/cfg",
            "/mnt/X/cfg",
            "/home/me/.config",
            "/home/mnt/X",
            "/mnt",
            "/srv/X",
        ] {
            assert!(!system(false).unplugged(Path::new(p)), "{p}");
        }
        // Silverblue: links to folders on other devices than `/`
        let mut linked = system(true);
        linked.dev = Box::new(|p| {
            let p = p.to_str().unwrap();
            Some(match p {
                p if p.starts_with("/mnt") || p.starts_with("/var") => 4,
                p if p.starts_with("/media") || p.starts_with("/run") => 2,
                _ => 1,
            })
        });
        for p in ["/mnt/X", "/media/X", "/media/me/X"] {
            assert!(linked.unplugged(Path::new(p)), "{p}");
        }
        // a disk mounted on `/mnt` itself: a folder there is only new
        let mut whole = system(false);
        whole.dev = Box::new(|p| Some(u64::from(p.starts_with("/mnt"))));
        assert!(!whole.unplugged(Path::new("/mnt/cfg")));
        whole.dev = Box::new(|_| None);
        assert!(!whole.unplugged(Path::new("/mnt/cfg")));
    }

    /// A drive that is there but not ready, or locked, may still open.
    #[test]
    fn only_what_surely_blocks_the_way_is_answered_at_once() {
        let raw = io::Error::from_raw_os_error;
        assert!(blocks(&io::ErrorKind::NotADirectory.into()));
        assert!(!blocks(&io::ErrorKind::NotFound.into()));
        assert!(!blocks(&io::ErrorKind::TimedOut.into()));
        #[cfg(windows)]
        for code in [21, 0x8031_0000_u32 as i32, 5] {
            assert!(!blocks(&raw(code)), "{code}");
        }
        #[cfg(unix)]
        {
            // settings of the system: they do not come and go like a drive
            assert!(blocks(&raw(libc::ENAMETOOLONG)));
            assert!(blocks(&raw(libc::EACCES)) && blocks(&raw(libc::ELOOP)));
            assert!(!blocks(&raw(libc::EIO)) && !blocks(&raw(libc::ENOTCONN)));
        }
    }

    /// Only the files are links, to a drive that is gone (a dotfiles folder).
    /// Nothing in them is known, and no save replaces the links.
    #[cfg(unix)]
    #[test]
    fn links_to_files_that_are_gone_are_not_absent_files() {
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join("cfg");
        fs::create_dir(&dir).unwrap();
        let names = ["config", "favorites", "aliases", "visits", "last-place"];
        for n in names {
            let file = format!("{n}.toml");
            std::os::unix::fs::symlink(t.path().join("gone").join(&file), dir.join(file)).unwrap();
        }
        let reads = Reads::on_workers(&job(&dir));
        let mut files = Files::default();
        files.collect(&reads.config, Instant::now() + Duration::from_secs(30));
        let settings = files.settings.unwrap();
        assert!(!settings.update.check && settings.warnings.len() == 1);
        assert!(files.place.unwrap().unread);
        let favorites = files.favorites.unwrap();
        assert!(favorites.broken && !favorites.absent);
        assert!(files.aliases.unwrap().broken);
        assert!(places::keep_unknown(&dir, &mut None).is_err());
        assert!(places::backup_broken(&dir).is_err());
        assert!(aliases::keep_before_save(&dir, None, false).is_err());
        assert!(frecency::commit(&dir, &[]).is_err());
        for n in names {
            let link = dir.join(format!("{n}.toml")).symlink_metadata().unwrap();
            assert!(link.is_symlink(), "{n}");
        }
    }

    /// Without a thread nothing is read: the caller may be the UI thread.
    #[test]
    fn a_reader_that_cannot_start_reads_nothing() {
        let t = tempfile::tempdir().unwrap();
        let reads = Reads::on_threads(&job(t.path()), &|_, _| Err(io::Error::other("no")));
        for rx in [&reads.config, &reads.home] {
            assert!(matches!(
                rx.try_recv(),
                Err(mpsc::TryRecvError::Disconnected)
            ));
        }
    }

    /// The first start of all, on a slow computer: there is nothing to read,
    /// and that is an answer.
    #[test]
    fn a_slow_start_without_a_config_folder_is_no_hang() {
        let t = tempfile::tempdir().unwrap();
        for dir in [t.path().join("a/b/hdir"), t.path().to_path_buf()] {
            let mut files = Files::default();
            files.collect(&slow(&dir), Instant::now() + Duration::from_secs(30));
            assert!(
                files.settings.is_some() && files.visits.is_some(),
                "{dir:?}"
            );
        }
    }

    #[test]
    fn a_file_that_cannot_be_read_is_not_an_empty_one() {
        let t = tempfile::tempdir().unwrap();
        fs::write(t.path().join("config.toml"), "").unwrap();
        // no file, but there is something with its name
        fs::create_dir(t.path().join("favorites.toml")).unwrap();
        let rx = slow(t.path());
        let mut files = Files::default();
        files.collect(&rx, Instant::now() + Duration::from_millis(500));
        assert!(files.settings.is_some() && files.favorites.is_none());
    }

    #[test]
    fn the_warnings_are_in_the_language_of_the_config() {
        let t = tempfile::tempdir().unwrap();
        fs::write(t.path().join("config.toml"), "lang = \"en\"\n").unwrap();
        fs::write(t.path().join("favorites.toml"), "not toml").unwrap();
        let reads = Reads::on_workers(&job(t.path()));
        let mut files = Files::default();
        files.collect(&reads.config, Instant::now() + Duration::from_secs(30));
        let warnings = files.favorites.unwrap().warnings;
        assert!(warnings[0].is_ascii(), "{warnings:?}");
    }
}
