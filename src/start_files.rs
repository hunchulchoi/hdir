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
use crate::restore::{self, Program, Saved};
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
    Place(Option<Saved>),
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
/// a slow one is only believed when the file is the same before and after,
/// and asked again until it is: for ever if need be. `began` is when the
/// reading did; `None` believes the first answer, for a thread that must go on.
fn surely<T>(
    began: Option<Instant>,
    dir: Option<&Path>,
    file: impl Fn(&Path) -> PathBuf,
    load: impl Fn() -> T,
) -> T {
    let got = load();
    let slow = began.is_some_and(|b| b.elapsed() >= QUICK);
    let Some(dir) = dir.filter(|_| slow) else {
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

/// `None`: there is no such file, nor maybe its folder (the first start). A
/// folder above it can be listed then: with none, the drive itself is gone.
fn content(dir: &Path, file: &Path) -> io::Result<Option<Vec<u8>>> {
    let none = match fs::File::open(file) {
        Ok(f) => {
            let mut bytes = Vec::new();
            f.take(MAX_BYTES).read_to_end(&mut bytes)?;
            return Ok(Some(bytes));
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => e,
        Err(e) => return Err(e),
    };
    for above in dir.ancestors() {
        match fs::read_dir(above) {
            Ok(_) => return Ok(None),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    Err(none)
}

impl Job {
    /// Send what is in the config folder. Blocking.
    fn config(&self, began: Option<Instant>, tx: &Sender<Part>) {
        let dir = self.config_dir.as_deref();
        // (nobody listens any more when hdir has ended)
        let send = |part| {
            let _ = tx.send(part);
        };
        let settings = i18n::with_lang(self.lang, || {
            surely(began, dir, config::config_file, || {
                config::load_settings(dir)
            })
        });
        let lang = settings.lang.unwrap_or(self.lang);
        let restores = self.program.is_some_and(|p| settings.restore.applies(p));
        let history = settings.dir_jump.history;
        send(Part::Settings(Box::new(settings)));
        i18n::with_lang(lang, || {
            send(Part::Place(match dir {
                Some(d) if restores => surely(began, dir, restore::file, || restore::load(d)),
                _ => None,
            }));
            send(Part::Favorites(surely(
                began,
                dir,
                places::favorites_file,
                || places::load_favorites_checked(dir),
            )));
            send(Part::Aliases(surely(
                began,
                dir,
                aliases::aliases_file,
                || aliases::load_aliases_checked(dir),
            )));
            send(Part::Visits(match dir {
                Some(d) if history => {
                    surely(began, dir, frecency::visits_file, || frecency::load(d).db)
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

    /// Read on workers. One that cannot start reads here instead.
    pub fn on_workers(job: &Job) -> Reads {
        let spawn = |name: &str, read: fn(&Job, Option<Instant>, &Sender<Part>)| {
            let (tx, rx) = mpsc::channel();
            let (own, sender) = (job.clone(), tx.clone());
            let began = Instant::now();
            let worker = std::thread::Builder::new().name(name.into());
            if worker
                .spawn(move || read(&own, Some(began), &sender))
                .is_err()
            {
                read(job, None, &tx);
            }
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
    pub place: Option<Option<Saved>>,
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
        let began = Instant::now().checked_sub(Duration::from_secs(5));
        let load = || config::load_settings(Some(&dir));
        assert!(!surely(began, Some(&dir), file, load).confirm_quit);
        assert_eq!(looks.get(), 4, "before and after the load that counts");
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
