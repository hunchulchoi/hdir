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
#[derive(Debug, Clone)]
pub struct Job {
    pub config_dir: Option<PathBuf>,
    /// Asks for the last place, when the `restore` setting has it.
    pub program: Option<Program>,
    pub ssh_config: Option<PathBuf>,
    /// The note of a last place that was not saved.
    pub report: Option<PathBuf>,
    /// The language of the warnings, unless the config sets one.
    pub lang: i18n::Lang,
}

/// One file (or set of files) that was read. From the config folder they
/// come in this order.
pub enum Part {
    Settings(Box<Settings>),
    Place(Found),
    Favorites(places::Loaded),
    Aliases(aliases::Loaded),
    Visits(Frecency),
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
        if let Ok(before) = content(dir, &file(dir)) {
            let got = load();
            if content(dir, &file(dir)).is_ok_and(|after| after == before) {
                return got;
            }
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
        Err(e) if e.kind() == io::ErrorKind::NotFound && way(dir) == Way::Open => Ok(None),
        Err(e) => Err(e),
    }
}

/// The way to a config folder.
#[derive(Debug, PartialEq, Eq)]
enum Way {
    /// It is there, or can be made.
    Open,
    /// Its drive is gone, or a link on the way to it leads nowhere: surely not
    /// a folder that was never made, and it may come back.
    Lost,
    /// Something else is in the way.
    Blocked,
}

fn way(dir: &Path) -> Way {
    for above in dir.ancestors() {
        // (above a relative path is the current folder)
        if above.as_os_str().is_empty() {
            return Way::Open;
        }
        let gone = |e: &io::Error| e.kind() == io::ErrorKind::NotFound;
        match above.symlink_metadata() {
            Err(e) if gone(&e) => {}
            Err(_) => return Way::Blocked,
            Ok(_) => {
                return match above.metadata() {
                    Ok(m) if m.is_dir() => Way::Open,
                    Err(e) if gone(&e) => Way::Lost,
                    _ => Way::Blocked,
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
        // no folder can be here: every way to it fails
        let dir = t.path().join("cfg");
        fs::write(&dir, "").unwrap();
        let rx = slow(&dir);
        nothing(&rx);
    }

    /// The drive is back at the third look: the file is read then, once more.
    #[test]
    fn a_slow_folder_is_read_when_it_is_back() {
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join("cfg");
        fs::write(&dir, "").unwrap();
        let looks = std::cell::Cell::new(0);
        let file = |d: &Path| {
            looks.set(looks.get() + 1);
            if looks.get() == 3 {
                fs::remove_file(d).unwrap();
                fs::create_dir(d).unwrap();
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

    #[cfg(unix)]
    #[test]
    fn files_without_permission_stay_unread() {
        use std::os::unix::fs::PermissionsExt;
        let t = tempfile::tempdir().unwrap();
        let file = places::favorites_file(t.path());
        fs::write(&file, "").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o000)).unwrap();
        let mut files = Files::default();
        let rx = slow(t.path());
        for _ in ["settings", "place"] {
            files.put(rx.recv_timeout(Duration::from_secs(30)).unwrap());
        }
        nothing(&rx);
        assert!(files.settings.is_some() && files.place.is_some());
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
